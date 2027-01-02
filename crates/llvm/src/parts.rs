//! A release build's code, an object for each mod that has some of it: what
//! `moddil_cranelift`'s `lower/units.rs` does for a debug build, with LLVM's modules.
//!
//! - The program is lowered once as it is for one object, and nothing of that is compiled:
//!   it gives the list of the functions the program compiles to, each with the name its
//!   symbol has. Each is of a unit as `moddil_backend::parts::unit_of` says.
//! - A module is then made for each unit, of the unit's functions in the order of their
//!   names. A function of another unit is a declaration, and where it is small its body is
//!   there too, for LLVM to inline and not to emit (`available_externally`): without, no
//!   call across two mods would be inlined, which a release build is for.
//! - A module's key is a hash of its text before any pass runs, which is all its object is
//!   made from, with the machine and the options: what was copied in from other units is in
//!   the text, so a change to a function another mod's code had inlined changes the key of
//!   that mod's object too. An object kept under the key is read in place of the passes and
//!   the code generation, which are nearly all a release build takes.
//! - A site's number is a constant of the code, as in one object: a part's sites begin
//!   after the room of the parts before it ([`room`]: more than they have), so the code of
//!   a part is the same instructions as in the one object, and one more site in a part
//!   moves the others only when its room is full. Where they begin is in the module's
//!   text, so in its key.
//! - What the whole program's object has once (the tables of sites, `moddil_exit_code`, the
//!   options) is in one more module, made on every build of a changed program, with the
//!   function that registers every part's table of frames, which the entry calls.

use moddil_cast::Fit;
use moddil_mir::CompileError;
use moddil_sema::{FileId, FnId, ModId};
use std::rc::Rc;

use moddil_backend::parts::{OWN, PRELUDE, name_of, tag, unit_of};
use moddil_backend::{Build, BuiltParts, CodePart, Native};
use moddil_mir::Site;
use moddil_sema::{Database, Item, LangType, Program, Ty};
use moddil_syntax::TextRange;
use sha2::{Digest, Sha256};

use crate::emit::{Machine, Opt};
use crate::ir::Ir;
use crate::lower::shim::FRAMES;
use crate::lower::{Compiler, Link, Part};
use crate::{eh, ffi, files_of};

/// How many of the program's sites a part with `sites` of them is given: more than it
/// has, so that one more site in a part leaves the parts after it where they are.
fn room(sites: usize) -> u32 {
    (sites.fit::<u32>() + 1).next_power_of_two().max(64)
}

/// The function that registers every part's table of frames.
pub(crate) const REGISTER: &str = "moddil_register_frames_all";

/// What is kept of a program built from parts, under the key of the program whole: each
/// part's key, its name and how many functions it has, and the object of the program's
/// tables.
#[derive(serde::Serialize, serde::Deserialize)]
struct Linked {
    parts: Vec<(String, String, usize)>,
    tables: Vec<u8>,
}

/// A part's object and the object of its table of frames, as one entry of the cache.
fn packed(object: &[u8], frames: &[u8]) -> Vec<u8> {
    let mut bytes = (object.len() as u64).to_le_bytes().to_vec();
    bytes.extend_from_slice(object);
    bytes.extend_from_slice(frames);
    bytes
}

fn unpacked(bytes: &[u8]) -> Option<[Vec<u8>; 2]> {
    let (n, rest) = bytes.split_first_chunk::<8>()?;
    let (object, frames) = rest.split_at_checked(usize::try_from(u64::from_le_bytes(*n)).ok()?)?;
    Some([object.to_vec(), frames.to_vec()])
}

/// As [`crate::build_object`], the code an object for each mod that has some of it (and the
/// object of its frames' table after each), each kept in the cache under the key of what it
/// is made from and read where the compiler made the same before; last, the object of the
/// program's tables. `made_as` is what the objects depend on beside the program. `None` for
/// a program built as one object: `MODDIL_CODE_PARTS=off`, or a `main` whose result has a
/// `dyn` value the program shows (what shows it reads a vtable's type by its number in the
/// program, which a part's vtable does not have).
///
/// # Errors
///
/// As [`crate::build_object`]'s.
pub fn build_parts(
    db: &Database,
    program: Program,
    index: FnId,
    how: Build,
    made_as: &str,
) -> Result<Option<BuiltParts>, Native> {
    if moddil_backend::parts::whole() || !moddil_check::cache::keeps() {
        return Ok(None);
    }
    built(db, program, index, how, made_as).map_err(Native::Unsupported)
}

fn built(
    db: &Database,
    program: Program,
    index: FnId,
    how: Build,
    made_as: &str,
) -> Result<Option<BuiltParts>, CompileError> {
    let made_as = format!("parts {made_as}");
    let keys = |whole: &[u8]| {
        let whole = postcard::from_bytes::<Linked>(whole).ok()?;
        Some(whole.parts.into_iter().map(|p| p.0).collect())
    };
    if let Some((whole, units)) = moddil_check::cache::made_of_units(db, program, &made_as, &keys)
        && let Ok(whole) = postcard::from_bytes::<Linked>(&whole)
        && let Some(units) = units
            .iter()
            .map(|u| unpacked(u))
            .collect::<Option<Vec<_>>>()
    {
        let mut objects: Vec<Vec<u8>> = units.into_iter().flatten().collect();
        objects.push(whole.tables);
        return Ok(Some(BuiltParts {
            objects,
            kept: true,
            parts: Vec::new(),
        }));
    }
    let api = ffi::api().map_err(CompileError::host)?;
    // A release build is not a debug one (`target.debug`).
    let spec = how.target.release();
    let machine = Machine::new(api, &spec, Opt::Speed)?;
    let main = Item::Fn(index);
    let compiler = |part: Option<Part>| -> Result<Compiler<'_>, CompileError> {
        let ir = Ir::new(api, "moddil");
        machine.describe(&ir);
        Compiler::new(db, program, spec, ir, Link::Object, how.threads, part)
    };
    // The program as one module, for the list of what it compiles to.
    let (names, in_slots, callbacks, ret) = {
        let mut c = compiler(None)?;
        let ret = c.build(&[main])?[0].ret.clone();
        let (names, in_slots, callbacks) = c.listed();
        (Rc::new(names), in_slots, callbacks, ret)
    };
    let items = moddil_sema::item_tree(db, program);
    let files = program.files(db);
    let units: Vec<ModId> = (names.iter())
        .map(|(code, _)| unit_of(items, files, code))
        .collect();
    let units = Rc::new(units);
    let unit_of_code = |code: &moddil_mir::Code| names.index_of(code).map_or(OWN, |i| units[i]);
    // The program's own last: a part's sites begin after the room of those before it, and
    // the program's own is the one that changes. The prelude's first, then each mod's.
    let mut order: Vec<ModId> = units.iter().copied().filter(|u| *u != OWN).collect();
    order.sort_unstable_by(|a, b| b.cmp(a));
    order.dedup();
    let prelude = order.iter().take_while(|u| **u == PRELUDE).count();
    order[prelude..].reverse();
    order.push(OWN);
    let mut lowered = Vec::new();
    let mut site_base = 0u32;
    for &me in &order {
        let name = name_of(items, me);
        let part = Part {
            names: names.clone(),
            units: units.clone(),
            me,
            tag: tag(&name),
            site_base,
        };
        let mut c = compiler(Some(part))?;
        c.begin();
        // Its functions, in the order of their names: the same module whatever order the
        // program reaches them in.
        let mut mine: Vec<usize> = (0..names.len()).filter(|&i| units[i] == me).collect();
        mine.sort_unstable_by_key(|&i| names.symbol(i));
        let mut functions = mine.len();
        for i in mine {
            c.declare_body(names.code(i))?;
        }
        for code in in_slots.iter().filter(|code| unit_of_code(code) == me) {
            c.declare_for_slot(code, true)?;
            functions += 1;
        }
        for &f in &callbacks {
            let code = moddil_mir::Code::Item(moddil_mir::Instance::new(Item::Fn(f), Vec::new()));
            if unit_of_code(&code) == me {
                c.fn_pointer(f)?;
            }
        }
        if me == OWN {
            c.build(&[main])?;
        } else {
            c.compile_queued()?;
        }
        let mut key = Sha256::new();
        key.update(format!("a part by LLVM {made_as} {spec:?}\n").as_bytes());
        key.update(c.ir.text().as_bytes());
        let key: String = (key.finalize().iter())
            .map(|b| format!("{b:02x}"))
            .collect();
        let base = site_base;
        site_base = (site_base.checked_add(room(c.sites.len())))
            .filter(|next| *next < moddil_rt::UNCONTAINED)
            .ok_or("a program with more sites than a number holds")?;
        lowered.push((key, name, functions, base, c));
    }
    let keys: Vec<String> = lowered.iter().map(|l| l.0.clone()).collect();
    let before = moddil_check::cache::made_units(&keys);
    let (mut objects, mut parts, mut linked) = (Vec::new(), Vec::new(), Vec::new());
    let (mut sites, mut dyn_types, mut tags) = (Vec::new(), Vec::new(), Vec::new());
    // A site no code has the number of, in the room a part left: of no file.
    let unused = Site::Fail(FileId::new(u32::MAX as usize), TextRange::default());
    for ((key, name, functions, base, mut c), before) in lowered.into_iter().zip(before) {
        tags.push(tag(&name));
        sites.resize(base as usize, unused.clone());
        sites.append(&mut c.sites);
        dyn_types.append(&mut c.dyn_types);
        let before = before
            .and_then(|mut parts| parts.pop())
            .and_then(|bytes| unpacked(&bytes));
        parts.push(CodePart {
            name: name.clone(),
            functions,
            kept: before.is_some(),
        });
        let [object, frames] = match before {
            Some(kept) => kept,
            None => {
                let object = machine.object(&c.ir)?;
                let frames = eh::table(&object, &format!("{FRAMES}${}", tag(&name)))
                    .map_err(CompileError::internal)?;
                moddil_check::cache::keep_unit(&key, &name, &[packed(&object, &frames)]);
                [object, frames]
            }
        };
        objects.push(object);
        objects.push(frames);
        linked.push((key, name, functions));
    }
    // What is the program's alone.
    let mut c = compiler(None)?;
    c.begin();
    let exit = c.prelude_ty(LangType::ExitCode)?;
    if ret != Ty::Unit && ret.adt() != exit.adt() && !dyn_types.is_empty() {
        let show = moddil_backend::show::Show::new(items, &dyn_types, c.layouts.word());
        if !show.table(&ret).0.dyns.is_empty() {
            return Ok(None);
        }
    }
    c.sites = sites;
    c.dyn_types = dyn_types;
    c.exit_code(&ret)?;
    c.site_tables(&files_of(db, program));
    c.run_options(how.parallel, how.workers);
    c.no_unwind_table();
    let fty = c.ir.fn_type(c.ir.void, &[]);
    let register = c.c_fn(REGISTER, fty, true);
    let one = c.ir.fn_type(c.ir.void, &[c.ir.ptr]);
    let rt = c.ir.function("moddil_rt_register_frames", one);
    c.ir.at(c.ir.block(register));
    for tag in &tags {
        let table = c.ir.extern_global(&format!("{FRAMES}${tag}"));
        c.ir.call(one, rt, &[table]);
    }
    c.ir.ret(None);
    let tables = machine.object(&c.ir)?;
    let written = postcard::to_stdvec(&Linked {
        parts: linked,
        tables: tables.clone(),
    })
    .map_err(CompileError::internal)?;
    moddil_check::cache::keep_made(db, program, &made_as, &[written]);
    objects.push(tables);
    Ok(Some(BuiltParts {
        kept: parts.iter().all(|p| p.kept),
        objects,
        parts,
    }))
}
