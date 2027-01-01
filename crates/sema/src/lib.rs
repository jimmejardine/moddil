//! Semantic analysis: names, types, effects and error sets. Produces the typed HIR.
//!
//! Every analysis is a Salsa query over a [`Program`] input (its files and mods), so results are
//! memoised and recomputed only when what they read changes:
//!
//! - [`parse`]: the syntax tree;
//! - [`item_tree`]: the program's items with their signatures: the prelude's, the file's, and the
//!   impls the derives expand to;
//! - [`body`]: one function's or test's body in HIR;
//! - [`infer`]: the types of a body's expressions, patterns and locals, and what its calls and
//!   operators run;
//! - [`effects`]: every function's effects and errors, inferred for private functions;
//! - [`diagnostics`]: everything wrong with a file.
//!
//! Slices S0 to S7a cover `fn`, `test`, `let`, `int`, `bool`, `()`, arithmetic, comparisons,
//! logic, `if`, blocks, calls and `return`; tuples, structs, enums, patterns, `match` (with
//! exhaustiveness checking), `if let`, `let … else`, loops and `assert`; borrow types, `*`,
//! binding modes, `Copy` and `defer`; generics, traits, impls, methods, operators through traits,
//! derives, destructors and the prelude; errors, `fail`, `?`, `try` and `catch`; effects, `with`
//! and `dyn` borrows; modules, mods, `use` and visibility; closures and anonymous impls. Moves and
//! borrows are checked on MIR (`moddil-mir`).
//! Valid Moddil beyond that is reported as "not supported yet" (`I0001`). See this crate's
//! `README.md`.

mod check;
mod collect;
mod components;
mod constfold;
mod constvalue;
mod db;
mod derive;
mod diag;
mod exhaust;
mod explain;
mod held;
pub mod hir;
mod items;
mod lower;
mod modules;
mod reflect;
mod reserved;
mod resolve;
mod settings;
mod traits;
mod ty;
pub mod units;
mod validate;
mod wrap;

pub use check::contracts::{Contract, contracts};
pub use check::units::ParseAs;
pub use check::{
    ArgSlot, Callee, Capture, CaptureMode, Effects, Evidence, FnEffects, Inference, Propagated,
    RestArgs, effects, infer, tuple_positions,
};
pub use collect::implied::runs;
pub use collect::{item_tree, parse, typed_item_tree};
pub use db::{
    Database, Db, Evaluated, Evaluator, FileId, Item, Kept, KeptLater, LengthRequest, Lengths,
    ModInfo, Owner, Program, ProgramFile, SourceFile, TagAnswer, TagRequest,
};
pub use diag::{CODES, Code, Diagnostic, Severity, settle};
pub use explain::{Explained, explain};
pub use held::{Held, Part, Via};
pub use items::{
    AdtDef, Container, ContractFns, ContractPart, Control, Def, EXIT_CODES, EffectSig, Entry,
    FieldDef, FnSig, GenericParam, Generics, ImplDef, Impls, Import, ItemTree, Keep, Lang, ModDef,
    ModuleDef, Origin, PRELUDE_MOD, PRELUDE_MODULE, ParamSig, Pred, SPAWN, SUSPEND, Seen, SelfKind,
    Shape, Src, TestSig, TraitDef, VariantDef, Vis,
};
pub use lower::{Lowered, body};
pub use modules::{Member, PathError};
pub use settings::{Checks, Setting, Settings};
pub use traits::{Adjust, Answer, Lit, Pick, Solver, Source, Table, elaborate};
pub use ty::{
    AdtValue, AnonTy, AssocTy, ClosureKind, ClosureTy, ConstValue, LenOp, LenOpKind, LenSum, Num,
    OpaqueTy, TraitRef, Ty,
};

/// The prelude's source (`reference/2027/prelude/`), followed by the `core` mod's.
pub const PRELUDE: &str = collect::PRELUDE;

/// Every diagnostic for `program`, by file and then in source order. If a file has syntax errors,
/// only those are reported, since analysing a broken tree mostly produces noise. Problems in
/// derived code are reported at the `derive` attribute; the prelude has none.
#[salsa::tracked(returns(ref))]
pub fn diagnostics(db: &dyn Db, program: Program) -> Vec<Diagnostic> {
    let mut out: Vec<Diagnostic> = Vec::new();
    // The files of a mod the program trusts were read by the check that found it sound.
    let files = || {
        let files = program.files(db).iter().enumerate();
        files.filter(|(f, _)| checks_file(db, program, *f as u32))
    };
    for (f, file) in files() {
        out.extend(
            parse(db, file.source).errors().iter().map(|e| {
                Diagnostic::error(Code::E0001, e.range, e.message.clone()).in_file(f as u32)
            }),
        );
    }
    if out.is_empty() {
        for (f, file) in files() {
            let own = file.compiler_from.unwrap_or(u32::MAX);
            let found = reserved::reserved_names(db, file.source);
            let runtime = program
                .mods(db)
                .get(file.mod_ as usize)
                .is_some_and(|m| m.runtime_ok);
            let named = found.named.iter().filter(|_| !runtime);
            let found = found.always.iter().chain(named);
            let found = found.filter(|d| d.range.start < own);
            out.extend(found.map(|d| d.clone().in_file(f as u32)));
        }
        let items = item_tree(db, program);
        out.extend(items.diagnostics.iter().cloned());
        // The prelude's own items have none in a compiler that is built right: one that has
        // them says so, for an item would be missing where a program names it.
        out.extend(items.hidden.iter().map(|d| {
            let text = format!(
                "the compiler's prelude has an error of its own ({}): {}",
                d.code.as_str(),
                d.message
            );
            Diagnostic::error(d.code, moddil_syntax::TextRange::default(), text)
        }));
        out.extend(effects(db, program).diagnostics.iter().cloned());
        out.extend(check::comptime::diagnostics(db, program));
        out.extend(check::placement::diagnostics(db, program));
        out.extend(check::contracts::diagnostics(db, program));
        out.extend(check::linear::diagnostics(db, program));
        for owner in reported_owners(db, program) {
            let ds = body(db, owner)
                .diagnostics
                .iter()
                .chain(&infer(db, owner).diagnostics);
            out.extend(in_file(items, owner.item(db), ds));
            // A hidden type that is itself (`type.impl.ret.4`).
            if let Item::Fn(f) = owner.item(db)
                && matches!(&items.fns[f as usize].ret, Ty::Opaque(o) if o.func == f)
                && opaque_cycle(db, program, f)
            {
                let sig = &items.fns[f as usize];
                let d = Diagnostic::error(
                    Code::E0211,
                    sig.ret_range.unwrap_or(sig.name_range),
                    format!(
                        "`{}` gives the result of a function that gives its own: its `impl Trait` \
                         result would be a type that contains itself",
                        sig.name
                    ),
                );
                out.extend(in_file(items, owner.item(db), [&d]));
            }
        }
    }
    settle(&mut out);
    out
}

/// The diagnostics `ds` of `item`'s body, as the program's files show them: as they are for the
/// files' items, at the `derive` attribute for derived code, and not at all for the prelude.
/// One in a method made from a derive function's template names the type the impl was made
/// for (`comptime.template.2`), but for a refusal, which names what it refuses.
pub fn in_file<'a>(
    items: &ItemTree,
    item: Item,
    ds: impl IntoIterator<Item = &'a Diagnostic>,
) -> Vec<Diagnostic> {
    let (src, origin, adt, made_for) = match item.owner() {
        Item::Closure(..) => unreachable!("an owner is a function or test"),
        Item::Fn(i) => {
            let sig = &items.fns[i as usize];
            let adt = match sig.container {
                Container::Impl(k) => items.impls[k as usize].self_ty.adt(),
                _ => None,
            };
            let made_for = sig.template.as_ref().map(|t| t.ty.to_string());
            (sig.src, sig.origin, adt, made_for)
        }
        Item::Test(t) => (Src::File(items.tests[t as usize].file), None, None, None),
    };
    // A derive already reported as wrong, or for a type that is, would only report noise.
    let reported = |at: Origin| {
        let name = adt
            .map(|a| &items.adts[a as usize])
            .filter(|a| a.src == Src::File(at.file))
            .map(|a| a.name_range);
        items.diagnostics.iter().any(|d| {
            d.severity == Severity::Error
                && d.file == at.file
                && (d.range == at.range || Some(d.range) == name)
        })
    };
    match (src, origin) {
        (Src::File(f), _) => ds
            .into_iter()
            .map(|d| match &made_for {
                Some(ty) if d.code != Code::E1013 => d.clone().in_file(f).made_for(ty),
                _ => d.clone().in_file(f),
            })
            .collect(),
        (Src::Derived, Some(at)) if reported(at) => Vec::new(),
        (Src::Derived, Some(at)) => ds
            .into_iter()
            .map(|d| Diagnostic {
                range: at.range,
                labels: Vec::new(),
                file: at.file,
                ..d.clone()
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Whether attribute node `attr` (an `OUTER_ATTR` or `INNER_ATTR`) is a doc comment, `///` or
/// `//!` (`item.doc.1`): documentation, which the compiler does not read yet.
pub(crate) fn is_doc(attr: &moddil_syntax::SyntaxNode) -> bool {
    attr.child_tokens().any(|t| {
        matches!(
            t.kind(),
            moddil_syntax::SyntaxKind::DOC_OUTER | moddil_syntax::SyntaxKind::DOC_INNER
        )
    })
}

/// `t` with each opaque result type (`type.impl.ret.1`) replaced by the type its function's
/// body gives, for the MIR, which works with the types themselves.
pub fn reveal(db: &dyn Db, program: Program, t: &Ty) -> Ty {
    reveal_in(db, program, t, &mut Vec::new())
}

/// As [`reveal`], inside the opaque types of `within` being revealed: one of them again is a
/// hidden type that is itself (`type.impl.ret.4`), an error, which [`opaque_cycle`] reports.
fn reveal_in(db: &dyn Db, program: Program, t: &Ty, within: &mut Vec<u32>) -> Ty {
    match t {
        Ty::Opaque(o) if within.contains(&o.func) => Ty::Error,
        // A trait's method's: the result of the method the impl for its `Self` runs
        // (`type.impl.ret.3`), once `Self` is known.
        Ty::Opaque(o)
            if matches!(
                item_tree(db, program).fns[o.func as usize].container,
                Container::Trait(_)
            ) =>
        {
            let args: Vec<Ty> = o
                .args
                .iter()
                .map(|a| reveal_in(db, program, a, within))
                .collect();
            match impl_result(db, program, o.func, &args) {
                Some(r) => {
                    within.push(o.func);
                    let r = reveal_in(db, program, &r, within);
                    within.pop();
                    r
                }
                None => Ty::Opaque(std::sync::Arc::new(OpaqueTy {
                    args: args.into(),
                    ..(**o).clone()
                })),
            }
        }
        Ty::Opaque(o) => {
            let owner = Owner::new(db, program, Item::Fn(o.func));
            let hidden = infer(db, owner).hidden().cloned().unwrap_or(Ty::Error);
            let args: Vec<Ty> = o
                .args
                .iter()
                .map(|a| reveal_in(db, program, a, within))
                .collect();
            within.push(o.func);
            let r = reveal_in(db, program, &hidden.subst(&args), within);
            within.pop();
            r
        }
        t => t.map(&mut |x| reveal_in(db, program, x, within)),
    }
}

/// Whether function `f`'s `impl Trait` result is, through the hidden types of the functions its
/// body's gives, itself (`type.impl.ret.4`): `f` gives `g()`, and `g` gives `f()`.
pub fn opaque_cycle(db: &dyn Db, program: Program, f: u32) -> bool {
    let owner = Owner::new(db, program, Item::Fn(f));
    let Some(hidden) = infer(db, owner).hidden() else {
        return false;
    };
    fn reaches(db: &dyn Db, program: Program, t: &Ty, f: u32, seen: &mut Vec<u32>) -> bool {
        let mut found = false;
        let _ = t.map(&mut |x| {
            found = found || reaches(db, program, x, f, seen);
            x.clone()
        });
        if found {
            return true;
        }
        match t {
            Ty::Opaque(o) if o.func == f => true,
            Ty::Opaque(o) if !seen.contains(&o.func) => {
                seen.push(o.func);
                let owner = Owner::new(db, program, Item::Fn(o.func));
                infer(db, owner)
                    .hidden()
                    .is_some_and(|h| reaches(db, program, h, f, seen))
            }
            _ => false,
        }
    }
    reaches(db, program, hidden, f, &mut Vec::new())
}

/// The result of trait method `func` called with type arguments `args` (`Self`, the trait's,
/// then the method's own), as the impl for `Self` declares it; `None` while `Self` is not known,
/// or for the trait's own body, which gives its hidden type.
fn impl_result(db: &dyn Db, program: Program, func: u32, args: &[Ty]) -> Option<Ty> {
    let items = item_tree(db, program);
    let self_ty = args.first()?;
    if self_ty.has_param() || self_ty.has_infer() {
        return None;
    }
    let Container::Trait(_) = items.fns[func as usize].container else {
        return None;
    };
    let Some((f, full)) = items.impl_call(func, self_ty, args) else {
        // An anonymous impl has no impl among the items: a method with a default body (a
        // hidden function of the trait's contracts, `contract.trait.1`) is the trait's own.
        if matches!(self_ty, Ty::Anon(_)) && items.fns[func as usize].has_body {
            let owner = Owner::new(db, program, Item::Fn(func));
            let hidden = infer(db, owner).hidden().cloned().unwrap_or(Ty::Error);
            return Some(hidden.subst(args));
        }
        return None;
    };
    if f == func {
        // The trait's default body: its own hidden type.
        let owner = Owner::new(db, program, Item::Fn(func));
        let hidden = infer(db, owner).hidden().cloned().unwrap_or(Ty::Error);
        return Some(hidden.subst(&full));
    }
    Some(items.fns[f as usize].ret.subst(&full))
}

/// Whether `program` has any errors.
pub fn has_errors(db: &dyn Db, program: Program) -> bool {
    diagnostics(db, program)
        .iter()
        .any(|d| d.severity == Severity::Error)
}

/// Every function with a body and every test of the program (the prelude's, the files' and the
/// derived ones), functions first.
pub fn owners(db: &dyn Db, program: Program) -> Vec<Owner<'_>> {
    let items = item_tree(db, program);
    let fns = (0..items.fns.len() as u32)
        .filter(|&i| items.fns[i as usize].has_body)
        .map(Item::Fn);
    let tests = (0..items.tests.len() as u32).map(Item::Test);
    fns.chain(tests)
        .map(|item| Owner::new(db, program, item))
        .collect()
}

/// The owners whose diagnostics the program is shown ([`in_file`]): its files' and its derives'.
/// The prelude's bodies are the same in every program and are checked once, by the compiler's
/// own tests, so a program's diagnostics do not check them again.
///
/// But for the bodies of the mods the program trusts ([`Program::trusted`]): those were checked
/// in a program they were the same in. A method made from a derive function's template for a
/// type of another mod is checked in every program.
pub fn reported_owners(db: &dyn Db, program: Program) -> Vec<Owner<'_>> {
    let items = item_tree(db, program);
    let mut all = owners(db, program);
    all.retain(|o| {
        let file = match o.item(db) {
            Item::Fn(i) => {
                let sig = &items.fns[i as usize];
                // A method made from a derive function's template is checked for the type
                // it was made for: if that is another mod's, what it finds (a refusal of
                // that type) is not the template's mod's alone, and it is checked.
                if sig.template.is_some() {
                    let made_for = match sig.container {
                        Container::Impl(k) => items.impls[k as usize].self_ty.adt(),
                        _ => None,
                    };
                    let mod_of = |src: Src| {
                        let file = program.files(db).get(src.file()? as usize)?;
                        Some(file.mod_)
                    };
                    // The prelude's templates are the compiler's: only the type's mod
                    // counts for those.
                    let of = made_for.and_then(|a| mod_of(items.adts[a as usize].src));
                    if mod_of(sig.src).is_some_and(|m| Some(m) != of) {
                        return true;
                    }
                }
                match (sig.src, sig.origin) {
                    (Src::File(f), _) => f,
                    (Src::Derived, Some(origin)) => origin.file,
                    _ => return false,
                }
            }
            Item::Test(t) => items.tests[t as usize].file,
            Item::Closure(..) => return true,
        };
        checks_file(db, program, file)
    });
    all
}

/// Whether the bodies and consts of `file` are checked in `program`: not those of a mod it
/// trusts ([`Program::trusted`]).
pub fn checks_file(db: &dyn Db, program: Program, file: u32) -> bool {
    let trusted = program.trusted(db);
    trusted.is_empty()
        || program
            .files(db)
            .get(file as usize)
            .is_none_or(|f| !trusted.contains(&f.mod_))
}

/// Whether the program installs an allocator anywhere (`with Alloc = …`, `alloc.with.1`): if it
/// does, each allocation carries a header naming the allocator it came from, so it goes back
/// to that one (`alloc.keep.1`); if not, allocations are made as without allocators.
///
/// The prelude's own bodies install none (a test of this crate looks through them), and they
/// are the same in every program, so only the program's are looked through.
#[salsa::tracked]
pub fn installs_alloc(db: &dyn Db, program: Program) -> bool {
    // As a check of it before found ([`Kept`]).
    if let Some(kept) = program.kept_read(db) {
        return kept.installs_alloc;
    }
    // The bodies of the mods it is collected on are theirs, looked through once: then its
    // own mod's, whose functions and tests come after theirs.
    let (fns, tests) = match collect::layer(db, program) {
        Some(under) => {
            if *installs_alloc(db, under) {
                return true;
            }
            let items = item_tree(db, under);
            (items.fns.len(), items.tests.len())
        }
        None => (collect::prelude().fns.len(), 0),
    };
    owners(db, program)
        .into_iter()
        .filter(|o| match o.item(db) {
            Item::Fn(f) => f as usize >= fns,
            Item::Test(t) => t as usize >= tests,
            Item::Closure(..) => true,
        })
        .any(|o| installs_alloc_in(db, o))
}

/// Whether the body of `owner` installs an allocator.
fn installs_alloc_in(db: &dyn Db, owner: Owner<'_>) -> bool {
    let Some(alloc) = item_tree(db, owner.program(db)).lang(Lang::Alloc) else {
        return false;
    };
    body(db, owner).body.exprs.iter().any(|(_, x)| {
        matches!(&x.kind, hir::ExprKind::With { handlers, .. }
            if handlers.iter().any(|h| matches!(&h.effect, Ty::Dyn(t, _) if t.trait_ == alloc)))
    })
}

#[cfg(test)]
mod tests;
