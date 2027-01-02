//! Which part of a program's code a function is compiled in, where the code is an object for each
//! mod that has some of it.

use moddil_mir::{Code, Instance};
use moddil_sema::{FileId, Item, ItemTree, ModId, ProgramFile, Src, Ty};
use sha2::{Digest, Sha256};

/// The unit of the program's own mod: the program's first.
pub const OWN: ModId = ModId::ROOT;

/// The unit of what names no mod: the prelude's functions, and the glue of types no mod
/// declares.
pub const PRELUDE: ModId = ModId::PRELUDE;

/// The mod a thing from `src` is written in, which a derived one has from where its
/// `derive` is: `None` for the prelude's.
fn mod_of(files: &[ProgramFile], src: Src, origin: Option<FileId>) -> Option<ModId> {
    let file = match src {
        Src::File(f) => Some(f),
        Src::Derived => origin,
        Src::Prelude => None,
    };
    files.get(file?.index()).map(|f| f.mod_)
}

/// The mod a function, a test or a closure is written in.
fn mod_of_item(items: &ItemTree, files: &[ProgramFile], item: Item) -> Option<ModId> {
    match item.owner() {
        Item::Fn(f) => {
            let sig = items.fns.get(f)?;
            mod_of(files, sig.src, sig.origin.map(|o| o.file))
        }
        Item::Test(t) => mod_of(files, Src::File(items.tests.get(t)?.file), None),
        Item::Closure(..) => None,
    }
}

/// The mods `ty` names, added to `mods`: those its structs, enums, refinements, traits and
/// closures are written in.
fn mods_of(items: &ItemTree, files: &[ProgramFile], ty: &Ty, mods: &mut Vec<ModId>) {
    let found = std::cell::RefCell::new(Vec::new());
    ty.any(&|t| {
        let of = match t {
            Ty::Adt(a, ..) => (items.adts.get(*a)).and_then(|d| mod_of(files, d.src, None)),
            Ty::Refined(r, ..) => (items.types.get(*r)).and_then(|d| mod_of(files, d.src, None)),
            Ty::Dyn(tr, _) => {
                (items.traits.get(tr.trait_)).and_then(|d| mod_of(files, d.src, None))
            }
            Ty::Closure(c) => mod_of_item(items, files, c.owner),
            Ty::Anon(a) => mod_of_item(items, files, a.owner),
            Ty::Opaque(o) => mod_of_item(items, files, Item::Fn(o.func)),
            _ => None,
        };
        found.borrow_mut().extend(of);
        false
    });
    mods.append(&mut found.into_inner());
}

/// The unit `code`'s function is compiled in: the program's own mod's if it names anything
/// of that mod; or else the mod its item is written in, or the last its type names; the
/// prelude's if it names none.
pub fn unit_of(items: &ItemTree, files: &[ProgramFile], code: &Code) -> ModId {
    let mut named = Vec::new();
    let mut tys = |tys: &[Ty]| {
        for ty in tys {
            mods_of(items, files, ty, &mut named);
        }
    };
    let home = match code {
        Code::Item(Instance { item, targs }) => {
            tys(targs);
            mod_of_item(items, files, *item)
        }
        Code::Drop(ty)
        | Code::Rebias(ty)
        | Code::Shared(ty)
        | Code::AnonThunk(ty, _)
        | Code::CallOnce(ty) => {
            tys(std::slice::from_ref(ty));
            None
        }
        // Compiled with the function C calls through it.
        Code::FromC(f) => mod_of_item(items, files, Item::Fn(*f)),
        Code::KeptThunk(ty, _, args) => {
            tys(std::slice::from_ref(ty));
            tys(args);
            None
        }
    };
    if home == Some(OWN) || named.contains(&OWN) {
        return OWN;
    }
    home.or_else(|| named.into_iter().max()).unwrap_or(PRELUDE)
}

/// The name of unit `unit`'s part: its mod's, or the prelude's.
pub fn name_of(items: &ItemTree, unit: ModId) -> String {
    match unit {
        PRELUDE => "the prelude".to_string(),
        m => (items.mods.get(m)).map_or_else(|| format!("mod {m}"), |d| d.name.clone()),
    }
}

/// A part's name among those linked together: the mod's, as a symbol has it.
pub fn tag(name: &str) -> String {
    let plain: String = (name.chars())
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let sum = Sha256::digest(name.as_bytes());
    format!(
        "{plain}_{:02x}{:02x}{:02x}{:02x}",
        sum[0], sum[1], sum[2], sum[3]
    )
}

/// Whether a run's code is kept as one object of the program whole, as it is for a program
/// too large to list: `MODDIL_CODE_PARTS=off` says so, for measuring one against the other.
pub fn whole() -> bool {
    static OFF: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| moddil_env::CODE_PARTS.is("off"));
    *OFF
}
