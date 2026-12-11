//! The MIR interpreter: runs analysed or runtime MIR for compile-time evaluation, tests before
//! any backend, the Miri-style checker and the playground.
//!
//! It runs calls on its own stack of frames, not the host's, so deep recursion in a Moddil
//! program is a [`TrapClass::StackOverflow`] trap and never crashes the interpreter. A borrow is
//! a pointer to a frame's local and a path of fields in it; borrows cannot outlive what they
//! point to (the borrow checker sees to that), so the frame is always there. See this crate's
//! `README.md`.
//!
//! Generic code runs once for every type: each frame carries its type arguments, and a call of a
//! trait's method is resolved from them, through a **witness table** built the first time a type
//! is asked for that trait (`types.md`: Generics). Moving a value out of a place leaves the place
//! empty, which is the drop flag: dropping an empty place does nothing.

mod calls;
mod cmem;
mod dispatch;
mod frozen;
mod instances;
mod lengths;
mod machine;
mod natives;
mod num;
mod ops;
mod sched;
mod stack;
mod tags;
mod texts;

pub use frozen::{Frozen, FrozenValue};
pub use tags::{TagEvaluator, database};
mod value;

use moddil_mir::TrapClass;
use moddil_sema::{Code, Db, Diagnostic, Item, Program};
use moddil_syntax::TextRange;

pub use value::{Pointer, Value};

/// How large a value of a type is, and how it is aligned, in bytes, as native code lays it out:
/// what [`set_layout`] installs.
pub type LayoutFn = fn(&moddil_sema::ItemTree, &moddil_sema::Ty) -> Option<(u64, u64)>;

static LAYOUT: std::sync::OnceLock<LayoutFn> = std::sync::OnceLock::new();

/// Has the interpreter ask an allocator for each element of a buffer as native code lays the
/// element out (a struct's fields reordered, an enum in a niche), so both ask for the same
/// (`alloc.make.1`). The native back end depends on this crate, so whoever runs both installs
/// its layout here, once; without one, an element is as large as the checker counts it
/// (`ItemTree::size_of`).
pub fn set_layout(f: LayoutFn) {
    let _ = LAYOUT.set(f);
}

/// The size and alignment of a value of type `ty`: native code's if [`set_layout`] gave its
/// layout, else the checker's.
pub(crate) fn layout_of(items: &moddil_sema::ItemTree, ty: &moddil_sema::Ty) -> (u64, u64) {
    LAYOUT
        .get()
        .and_then(|f| f(items, ty))
        .unwrap_or_else(|| items.size_of(ty))
}

/// A trap: what kind, and the source of the check that failed (or of the call, for a stack
/// overflow).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trap {
    /// What kind of trap.
    pub class: TrapClass,
    /// The file it is in, by its index in the program.
    pub file: u32,
    /// Where.
    pub range: TextRange,
    /// For a failed `assert`: each part of the condition and its value, or `None` if it was not
    /// evaluated.
    pub parts: Vec<(TextRange, Option<Value>)>,
    /// For a failed `?!`: its reason; for `compile_error`, its message.
    pub reason: Option<String>,
    /// For `compile_error`: the bytes it names, of the text of the tagged literal being
    /// evaluated (`comptime.error.1`).
    pub at: Option<(i64, i64)>,
}

/// Why running a function or test stopped without a result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    /// A trap.
    Trap(Trap),
    /// An error escaped it (a test's, or a function asked to run that can fail): where it left
    /// the function or test, and the error.
    Failed {
        /// The file the error left from.
        file: u32,
        /// Where the error left.
        range: TextRange,
        /// The error.
        error: Value,
        /// Its trace (`err.trace.1`) and the errors suppressed with it (`err.suppressed.1`).
        trace: Box<ErrorTrace>,
    },
}

/// The trace of an error (`err.trace.1`): where it was raised, then each `?` that passed it on;
/// and the types of the errors suppressed with it (`err.suppressed.1`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ErrorTrace {
    /// Its steps, in order.
    pub steps: Vec<TraceStep>,
    /// The suppressed errors' types, by name.
    pub suppressed: Vec<String>,
}

/// A step of an error's trace (`err.trace.1`): where it was raised, or a `?` that passed it on,
/// with the note written after the `?`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceStep {
    /// The file.
    pub file: u32,
    /// The `fail` or `?`.
    pub range: TextRange,
    /// The note after the `?`.
    pub note: Option<String>,
}

/// How deeply calls may nest before a [`TrapClass::StackOverflow`] trap.
pub const MAX_DEPTH: usize = 10_000;

/// Reports the values of observed expressions (those followed by `// =>`): their file, range and
/// value.
pub type Observer<'a> = &'a mut dyn FnMut(u32, TextRange, Value);

/// Calls function `index` of `program` with `args`.
///
/// # Panics
///
/// If the file has errors (check `moddil_mir::has_errors` first), or `args` does not match the
/// function's parameters.
///
/// # Errors
///
/// The trap, if the program traps, or the error, if one escapes.
pub fn call_fn(
    db: &dyn Db,
    program: Program,
    index: u32,
    args: &[Value],
    observer: Observer<'_>,
) -> Result<Value, Stop> {
    machine::run(db, program, Item::Fn(index), args, observer, None, None)
}

/// Runs `main`, function `index` of `program`, with its root capabilities `args`, as a program
/// runs (`os.1`): with the OS, given the program's arguments `argv`, and the wall clock's time.
///
/// # Errors
///
/// The trap, if it traps.
pub fn run_main(
    db: &dyn Db,
    program: Program,
    index: u32,
    args: &[Value],
    argv: Vec<String>,
) -> Result<Value, Stop> {
    machine::run(
        db,
        program,
        Item::Fn(index),
        args,
        &mut |_, _, _| {},
        None,
        Some(argv),
    )
}

/// The steps compile-time evaluation may take (`comptime.md`: Evaluation model).
pub const FUEL: u64 = 10_000_000;

/// Evaluates const item `index` of `program` (a function with no parameters), as compiling does:
/// with [`FUEL`] steps at most.
///
/// # Errors
///
/// The trap, if it traps or runs out of fuel.
pub fn eval_const(db: &dyn Db, program: Program, index: u32) -> Result<Value, Stop> {
    machine::run(
        db,
        program,
        Item::Fn(index),
        &[],
        &mut |_, _, _| {},
        Some(fuel_of(db, program, Item::Fn(index))),
        None,
    )
}

/// Evaluates const item `index` of `program` as compiling does (`comptime.static.1`), with
/// [`FUEL`] steps at most, and freezes its value: what it is, and what its pointers point to.
///
/// # Errors
///
/// The trap, if it traps or runs out of fuel; or, inside, what in the value cannot be static
/// data.
pub fn frozen(
    db: &dyn Db,
    program: Program,
    index: u32,
) -> Result<Result<FrozenValue, String>, Stop> {
    frozen_item(db, program, Item::Fn(index))
}

/// As [`frozen`], for a const item or a `const { }` block's item (`comptime.block.2`).
///
/// # Errors
///
/// As [`frozen`]'s.
pub fn frozen_item(
    db: &dyn Db,
    program: Program,
    item: Item,
) -> Result<Result<FrozenValue, String>, Stop> {
    machine::run_frozen(
        db,
        program,
        item,
        Vec::new(),
        Some(fuel_of(db, program, item)),
    )
}

/// As [`frozen_item`], for the instance of a generic const or of a `const { }` block in a
/// generic function with type arguments `targs` (`comptime.static.1`, `comptime.block.2`).
///
/// # Errors
///
/// As [`frozen`]'s.
pub fn frozen_instance(
    db: &dyn Db,
    program: Program,
    item: Item,
    targs: Vec<moddil_sema::Ty>,
) -> Result<Result<FrozenValue, String>, Stop> {
    machine::run_frozen(db, program, item, targs, Some(fuel_of(db, program, item)))
}

/// The steps evaluating `item` when compiling may take: [`FUEL`], or what a `#[fuel(n)]` on
/// the const or the block's statement gives (`comptime.eval.2`).
pub fn fuel_of(db: &dyn Db, program: Program, item: Item) -> u64 {
    let given = match item {
        Item::Fn(_) => {
            let b = &moddil_sema::body(db, moddil_sema::Owner::new(db, program, item)).body;
            b.root.and_then(|r| b.fuel.get(&r).copied())
        }
        Item::Closure(_, _, e) => {
            let base = moddil_sema::Owner::new(db, program, item.owner());
            let b = &moddil_sema::body(db, base).body;
            let e = moddil_sema::hir::ExprId::from_raw(la_arena::RawIdx::from_u32(e));
            b.fuel.get(&e).copied()
        }
        Item::Test(_) => None,
    };
    given.unwrap_or(FUEL)
}

/// Every diagnostic for `program`: the front end's and the ownership check's, then, if it has
/// no errors, those of evaluating its const items when compiling (E1004), and of a value that
/// cannot be static data (E1008).
pub fn diagnostics(db: &dyn Db, program: Program) -> Vec<Diagnostic> {
    let mut out = moddil_mir::diagnostics(db, program).clone();
    if moddil_mir::has_errors(db, program) {
        return out;
    }
    // A kernel that cannot run on a GPU (`gpu.kernel.2`).
    out.extend(moddil_gpu::check(db, program));
    let items = moddil_sema::item_tree(db, program);
    for (i, f) in items.fns.iter().enumerate() {
        // A generic or trait's const is checked for each instance (`comptime.static.1`).
        if !f.const_item || !f.src.is_file() || !items.is_frozen_const(i as u32) {
            continue;
        }
        let result = frozen(db, program, i as u32).map(Some);
        let why = match result {
            // `compile_error` (`comptime.error.1`), at the const.
            Err(Stop::Trap(t)) if t.at.is_some() => {
                let d = Diagnostic::error(Code::E1010, f.name_range, t.reason.unwrap_or_default());
                out.extend(moddil_sema::in_file(items, Item::Fn(i as u32), &[d]));
                continue;
            }
            Ok(Some(Err(what))) => {
                let d = Diagnostic::error(
                    Code::E1008,
                    f.name_range,
                    format!("`{}` holds {what}, which cannot be static data", f.name),
                );
                out.extend(moddil_sema::in_file(items, Item::Fn(i as u32), &[d]));
                continue;
            }
            Ok(_) => continue,
            Err(Stop::Trap(t)) if t.class == TrapClass::OutOfFuel => format!(
                "evaluating `{}` when compiling takes more than {} steps (`#[fuel(n)]` allows \
                 more)",
                f.name,
                fuel_of(db, program, Item::Fn(i as u32))
            ),
            Err(Stop::Trap(t)) => format!(
                "evaluating `{}` when compiling traps: {}",
                f.name,
                t.class.name()
            ),
            Err(Stop::Failed { .. }) => format!("evaluating `{}` when compiling fails", f.name),
        };
        let d = Diagnostic::error(Code::E1004, f.name_range, why);
        out.extend(moddil_sema::in_file(items, Item::Fn(i as u32), &[d]));
    }
    // Each `const { }` block computed when compiling (`comptime.block.2`): as a const's.
    for owner in moddil_sema::reported_owners(db, program) {
        let base = owner.item(db);
        let body = &moddil_sema::body(db, owner).body;
        if !body
            .exprs
            .iter()
            .any(|(_, x)| matches!(x.kind, moddil_sema::hir::ExprKind::ConstBlock(_)))
        {
            continue;
        }
        let types = moddil_sema::infer(db, owner);
        for (e, x) in body.exprs.iter() {
            let moddil_sema::hir::ExprKind::ConstBlock(_) = x.kind else {
                continue;
            };
            // One whose type names a type parameter is checked for each instance.
            if !items.freezes_block(base, body, e, &types.expr(e)) || types.expr(e).has_param() {
                continue;
            }
            let index = e.into_raw().into_u32();
            let item = match base {
                Item::Fn(i) => Item::Closure(i, false, index),
                Item::Test(i) => Item::Closure(i, true, index),
                Item::Closure(..) => continue,
            };
            let d = match frozen_item(db, program, item) {
                Ok(Ok(_)) => continue,
                // `compile_error` (`comptime.error.1`): where it says, in a tagged literal's text.
                Err(Stop::Trap(t)) if t.at.is_some() => {
                    let (s, end) = t.at.unwrap_or_default();
                    let at = match body.tagged.get(&e) {
                        Some(text) => TextRange::new(
                            text.file_offset(s),
                            text.file_offset(end.max(s)).max(text.file_offset(s)),
                        ),
                        None => x.range,
                    };
                    Diagnostic::error(Code::E1010, at, t.reason.unwrap_or_default())
                }
                Ok(Err(what)) => Diagnostic::error(
                    Code::E1008,
                    x.range,
                    format!("this block's value holds {what}, which cannot be static data"),
                ),
                Err(Stop::Trap(t)) if t.class == TrapClass::OutOfFuel => Diagnostic::error(
                    Code::E1004,
                    x.range,
                    format!(
                        "evaluating this block when compiling takes more than {} steps \
                         (`#[fuel(n)]` allows more)",
                        fuel_of(db, program, item)
                    ),
                ),
                Err(Stop::Trap(t)) => Diagnostic::error(
                    Code::E1004,
                    x.range,
                    format!(
                        "evaluating this block when compiling traps: {}",
                        t.class.name()
                    ),
                ),
                Err(Stop::Failed { .. }) => Diagnostic::error(
                    Code::E1004,
                    x.range,
                    "evaluating this block when compiling fails",
                ),
            };
            out.extend(moddil_sema::in_file(items, base, &[d]));
        }
    }
    // Each literal taken as a refined value satisfies the refinement (`refine.lit.1`); one of a
    // generic refinement whose arguments are type parameters, for each instance of the code it
    // is in (`refine.generic.1`).
    let mut generic = Vec::new();
    for owner in moddil_sema::reported_owners(db, program) {
        let item = owner.item(db);
        let types = moddil_sema::infer(db, owner);
        if types.refined_literals().is_empty() {
            continue;
        }
        let body = &moddil_sema::body(db, owner).body;
        for (e, refined) in types.refined_literals() {
            if refined.has_param() {
                generic.push((item, *e, refined.clone()));
                continue;
            }
            let at = Literal {
                body,
                e: *e,
                instance: None,
            };
            if let Some(d) = check_literal(db, program, &at, refined) {
                out.extend(moddil_sema::in_file(items, item, &[d]));
            }
        }
    }
    if !generic.is_empty() {
        out.extend(check_instances(db, program, &generic));
    }
    out.extend(check_decimals(db, program));
    out.extend(check_generic_values(db, program));
    out.sort_by_key(|d| (d.file, d.range.start, d.range.end, d.code));
    out
}

/// A literal taken as a refined value: its body and expression, and the instance of generic
/// code it is checked for, as shown (`f::<Small>`).
struct Literal<'a> {
    body: &'a moddil_sema::hir::Body,
    e: moddil_sema::hir::ExprId,
    instance: Option<String>,
}

/// Whether literal `at`, a value of refined type `refined` (its arguments known), is one: E1101
/// if the predicate does not hold for it, E1004 if checking it fails, E0402 if the arguments do
/// not meet the refinement's bounds.
fn check_literal(
    db: &dyn Db,
    program: Program,
    at: &Literal<'_>,
    refined: &moddil_sema::Ty,
) -> Option<Diagnostic> {
    let items = moddil_sema::item_tree(db, program);
    let moddil_sema::Ty::Refined(t, _, type_args) = refined else {
        return None;
    };
    let def = &items.types[*t as usize];
    let r = def.refinement.as_ref()?;
    let range = at.body.exprs[at.e].range;
    let shown = match &at.instance {
        Some(i) => format!("`{refined}` (in `{i}`)"),
        None => format!("`{}`", def.name),
    };
    // An instance's arguments meet the refinement's bounds (`type.alias.bound.1`).
    if at.instance.is_some() {
        for p in &def.preds {
            let ty = p.ty.subst(type_args);
            let tr = p.trait_ref.subst(type_args);
            if moddil_sema::Solver::new(items, &[]).implements(&ty, &tr) == moddil_sema::Answer::No
            {
                return Some(Diagnostic::error(
                    Code::E0402,
                    range,
                    format!("{shown} needs `{ty}: {tr}`"),
                ));
            }
        }
    }
    let base = items.base(refined);
    let v = literal_value(at.body, at.e, &base)?;
    match machine::run_typed(
        db,
        program,
        (Item::Fn(r.holds), type_args.to_vec()),
        &[v],
        &mut |_, _, _| {},
        Some(FUEL),
        None,
        0,
        Some(0),
    ) {
        Ok(Value::Tuple(xs)) if xs.first() == Some(&Value::Bool(true)) => None,
        Ok(_) => Some(Diagnostic::error(
            Code::E1101,
            range,
            format!("this is not a {shown}: `{}` does not hold for it", r.clause),
        )),
        Err(_) => Some(Diagnostic::error(
            Code::E1004,
            range,
            format!("checking this is a {shown} when compiling fails"),
        )),
    }
}

/// Each number literal made by its type's `FromDecimalLiteral` is a value the type holds exactly
/// (`num.lit.3`): E0204 if its `from_decimal` gives `None`, E1004 if checking it fails. One whose
/// type names a type parameter is checked for each instance of the code it is in.
fn check_decimals(db: &dyn Db, program: Program) -> Vec<Diagnostic> {
    let items = moddil_sema::item_tree(db, program);
    let mut out = Vec::new();
    let mut generic = Vec::new();
    for owner in moddil_sema::reported_owners(db, program) {
        let item = owner.item(db);
        let types = moddil_sema::infer(db, owner);
        for (e, ty, units, scale) in types.decimal_literals() {
            if ty.has_param() {
                generic.push((item, *e, ty.clone(), *units, *scale));
                continue;
            }
            let range = moddil_sema::body(db, owner).body.exprs[*e].range;
            if let Some(d) = check_decimal(db, program, range, ty, (*units, *scale), None) {
                out.extend(moddil_sema::in_file(items, item, &[d]));
            }
        }
    }
    if generic.is_empty() {
        return out;
    }
    let Some(all) = instances::instances(db, program) else {
        return out;
    };
    let dispatch = dispatch::Dispatch::new(items, Some((db, program)));
    let mut done = std::collections::HashSet::new();
    for (item, targs) in &all {
        for (owner, e, ty, units, scale) in &generic {
            if owner != item {
                continue;
            }
            let t = dispatch.concrete(ty, targs);
            if t.has_param() || !done.insert((*item, *e, t.clone())) {
                continue;
            }
            let body = &moddil_sema::body(db, moddil_sema::Owner::new(db, program, *item)).body;
            let range = body.exprs[*e].range;
            let instance = instance_name(items, *item, targs);
            if let Some(d) =
                check_decimal(db, program, range, &t, (*units, *scale), Some(&instance))
            {
                out.extend(moddil_sema::in_file(items, *item, &[d]));
            }
        }
    }
    out
}

/// Whether the literal at `range`, of value `units` × 10^-`scale`, is a value of `ty` exactly
/// (`num.lit.3`), in generic code's instance `instance` if it is in one.
fn check_decimal(
    db: &dyn Db,
    program: Program,
    range: TextRange,
    ty: &moddil_sema::Ty,
    (units, scale): (i64, i64),
    instance: Option<&str>,
) -> Option<Diagnostic> {
    let items = moddil_sema::item_tree(db, program);
    let fits = items.prelude_fn("__decimal_fits")?;
    let shown = match instance {
        Some(i) => format!("`{ty}` (in `{i}`)"),
        None => format!("`{ty}`"),
    };
    match machine::run_typed(
        db,
        program,
        (Item::Fn(fits), vec![ty.clone()]),
        &[Value::Int(units), Value::Int(scale)],
        &mut |_, _, _| {},
        Some(FUEL),
        None,
        0,
        Some(0),
    ) {
        Ok(Value::Bool(true)) => None,
        Ok(_) => Some(Diagnostic::error(
            Code::E0204,
            range,
            format!("this literal is not exactly a {shown}: its `from_decimal` gives `None`"),
        )),
        Err(_) => Some(Diagnostic::error(
            Code::E1004,
            range,
            format!("checking this literal is a {shown} when compiling fails"),
        )),
    }
}

/// The literals of generic refinements in generic code, each checked for every instance of the
/// code it is in that the program reaches (`refine.generic.1`).
fn check_instances(
    db: &dyn Db,
    program: Program,
    literals: &[(Item, moddil_sema::hir::ExprId, moddil_sema::Ty)],
) -> Vec<Diagnostic> {
    let items = moddil_sema::item_tree(db, program);
    let mut out = Vec::new();
    let Some(all) = instances::instances(db, program) else {
        let (item, e, _) = &literals[0];
        let body = &moddil_sema::body(db, moddil_sema::Owner::new(db, program, *item)).body;
        let d = Diagnostic::error(
            Code::E1004,
            body.exprs[*e].range,
            format!(
                "checking this literal for each instance of the generic code it is in reaches \
                 more than {} instances",
                instances::CAP
            ),
        );
        return moddil_sema::in_file(items, *item, &[d]);
    };
    let dispatch = dispatch::Dispatch::new(items, Some((db, program)));
    let mut done = std::collections::HashSet::new();
    for (item, targs) in &all {
        for (owner, e, refined) in literals {
            if owner != item {
                continue;
            }
            let t = dispatch.concrete(refined, targs);
            if t.has_param() || !done.insert((*item, *e, t.clone())) {
                continue;
            }
            let body = &moddil_sema::body(db, moddil_sema::Owner::new(db, program, *item)).body;
            let at = Literal {
                body,
                e: *e,
                instance: Some(instance_name(items, *item, targs)),
            };
            if let Some(d) = check_literal(db, program, &at, &t) {
                out.extend(moddil_sema::in_file(items, *item, &[d]));
            }
        }
    }
    out
}

/// The consts of generic code and of traits, and the `const { }` blocks of generic functions
/// whose types name a type parameter, each evaluated when compiling for every instance the
/// program reaches (`comptime.static.1`, `comptime.block.2`): E1004 if it traps or runs out of
/// fuel, E1010 for its `compile_error`, E1008 for a block whose value static data cannot hold.
fn check_generic_values(db: &dyn Db, program: Program) -> Vec<Diagnostic> {
    let items = moddil_sema::item_tree(db, program);
    let consts = items
        .fns
        .iter()
        .enumerate()
        .any(|(i, f)| f.const_item && f.has_body && !items.is_frozen_const(i as u32));
    let blocks = moddil_sema::reported_owners(db, program)
        .into_iter()
        .any(|o| {
            let base = o.item(db);
            !items.freezes_blocks(base)
                && moddil_sema::body(db, o)
                    .body
                    .exprs
                    .iter()
                    .any(|(_, x)| matches!(x.kind, moddil_sema::hir::ExprKind::ConstBlock(_)))
        });
    if !consts && !blocks {
        return Vec::new();
    }
    let Some(all) = instances::instances(db, program) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut done = std::collections::HashSet::new();
    for (item, targs) in all {
        let (range, name, owner) = match item {
            Item::Fn(f)
                if items.fns[f as usize].const_item
                    && items.fns[f as usize].has_body
                    && !items.is_frozen_const(f) =>
            {
                let sig = &items.fns[f as usize];
                (sig.name_range, format!("`{}`", sig.name), item)
            }
            Item::Closure(i, test, e) => {
                let base = if test { Item::Test(i) } else { Item::Fn(i) };
                let owner = moddil_sema::Owner::new(db, program, base);
                let body = &moddil_sema::body(db, owner).body;
                let id = moddil_sema::hir::ExprId::from_raw(la_arena::RawIdx::from_u32(e));
                let Some(x) = body.exprs.iter().find(|(i, _)| *i == id).map(|(_, x)| x) else {
                    continue;
                };
                // One whose type names no type parameter has one value, checked as such.
                if !matches!(x.kind, moddil_sema::hir::ExprKind::ConstBlock(_))
                    || items.freezes_blocks(base)
                    || !moddil_sema::infer(db, owner).expr(id).has_param()
                {
                    continue;
                }
                (x.range, "this block".to_string(), base)
            }
            _ => continue,
        };
        if !done.insert((item, targs.clone())) {
            continue;
        }
        let instance = instance_name(items, item, &targs);
        let block = matches!(item, Item::Closure(..));
        let d = match frozen_instance(db, program, item, targs) {
            Ok(Ok(_)) => continue,
            Ok(Err(_)) if !block => continue,
            Ok(Err(what)) => Diagnostic::error(
                Code::E1008,
                range,
                format!(
                    "{name}'s value (in `{instance}`) holds {what}, which cannot be static data"
                ),
            ),
            Err(Stop::Trap(t)) if t.at.is_some() => {
                Diagnostic::error(Code::E1010, range, t.reason.unwrap_or_default())
            }
            Err(Stop::Trap(t)) if t.class == TrapClass::OutOfFuel => Diagnostic::error(
                Code::E1004,
                range,
                format!(
                    "evaluating {name} when compiling (for `{instance}`) takes more than {} steps \
                     (`#[fuel(n)]` allows more)",
                    fuel_of(db, program, item)
                ),
            ),
            Err(Stop::Trap(t)) => Diagnostic::error(
                Code::E1004,
                range,
                format!(
                    "evaluating {name} when compiling (for `{instance}`) traps: {}",
                    t.class.name()
                ),
            ),
            Err(Stop::Failed { .. }) => Diagnostic::error(
                Code::E1004,
                range,
                format!("evaluating {name} when compiling (for `{instance}`) fails"),
            ),
        };
        out.extend(moddil_sema::in_file(items, owner, &[d]));
    }
    out
}

/// An instance as shown: `f::<Small>`, or a closure's in one.
fn instance_name(items: &moddil_sema::ItemTree, item: Item, targs: &[moddil_sema::Ty]) -> String {
    let args = targs
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let name = match item.owner() {
        Item::Fn(f) => items.fns[f as usize].name.clone(),
        Item::Test(t) => format!("test \"{}\"", items.tests[t as usize].name),
        Item::Closure(..) => "a closure".to_string(),
    };
    let named = if args.is_empty() {
        name
    } else {
        format!("{name}::<{args}>")
    };
    match item {
        Item::Closure(..) => format!("a closure in {named}"),
        _ => named,
    }
}

/// The value of a literal expression of a body, as a value of type `base` (a refinement's
/// base): an integer as an `int` or a sized integer, a fractional number as a float.
fn literal_value(
    body: &moddil_sema::hir::Body,
    e: moddil_sema::hir::ExprId,
    base: &moddil_sema::Ty,
) -> Option<Value> {
    use moddil_sema::hir::{ExprKind, UnaryOp};
    use moddil_sema::{Num, Ty};
    let float = |x: f64| match base {
        Ty::Num(Num::F32) => Some(Value::Num(Num::F32, u128::from((x as f32).to_bits()))),
        Ty::Num(Num::F64) => Some(Value::Num(Num::F64, u128::from(x.to_bits()))),
        _ => None,
    };
    Some(match &body.exprs[e].kind {
        ExprKind::Int(v) => match base {
            Ty::Num(n) if n.is_float() => float(v.to_i128()? as f64)?,
            _ => Value::Int(i64::try_from(v.to_i128()?).ok()?),
        },
        ExprKind::Float(s) => float(s.replace('_', "").parse::<f64>().ok()?)?,
        ExprKind::Bool(b) => Value::Bool(*b),
        ExprKind::Char(c) => Value::Char(*c),
        ExprKind::Str(s) => Value::Str(s.as_str().into()),
        ExprKind::Unary(UnaryOp::Neg, x) => match literal_value(body, *x, base)? {
            Value::Int(v) => Value::Int(v.checked_neg()?),
            Value::Num(Num::F64, b) => float(-f64::from_bits(b as u64))?,
            Value::Num(Num::F32, b) => float(-f64::from(f32::from_bits(b as u32)))?,
            _ => return None,
        },
        _ => return None,
    })
}

/// Whether `program` has any errors, including those of evaluating its consts.
pub fn has_errors(db: &dyn Db, program: Program) -> bool {
    diagnostics(db, program)
        .iter()
        .any(|d| d.severity == moddil_sema::Severity::Error)
}

/// Runs test `index` of `program`.
///
/// # Panics
///
/// If the file has errors.
///
/// # Errors
///
/// The trap, if the test traps, or the error, if one escapes it (which fails it).
pub fn run_test(
    db: &dyn Db,
    program: Program,
    index: u32,
    observer: Observer<'_>,
) -> Result<(), Stop> {
    run_test_seeded(db, program, index, 0, observer)
}

/// As [`run_test`], its tasks run in the order seed `seed` picks (`task.runtime.1`): with 0,
/// first in, first out.
///
/// # Errors
///
/// As [`run_test`].
pub fn run_test_seeded(
    db: &dyn Db,
    program: Program,
    index: u32,
    seed: u64,
    observer: Observer<'_>,
) -> Result<(), Stop> {
    run_test_hashed(db, program, index, seed, 0, observer)
}

/// As [`run_test_seeded`], its maps in the order hash seed `hash_seed` gives (`coll.hash.2`):
/// with 0, the order every implementation's conformance tests see.
///
/// # Errors
///
/// As [`run_test`].
pub fn run_test_hashed(
    db: &dyn Db,
    program: Program,
    index: u32,
    seed: u64,
    hash_seed: u64,
    observer: Observer<'_>,
) -> Result<(), Stop> {
    let item = Item::Test(index);
    // A test that takes root capabilities runs with the OS, as `main` does (`test.cap.1`).
    let os = (!moddil_sema::item_tree(db, program).tests[index as usize]
        .caps
        .is_empty())
    .then(Vec::new);
    machine::run_seeded(
        db,
        program,
        item,
        &[],
        observer,
        None,
        os,
        seed,
        Some(hash_seed),
    )
    .map(|_| ())
}

/// This crate's version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests;
