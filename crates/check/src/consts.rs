//! The checks made by evaluating: what compiling computes is computed here, and what goes wrong
//! is a diagnostic. A const item or a `const { }` block is evaluated and frozen
//! (`comptime.static.1`, `comptime.block.2`: E1004, E1008, E1010); a literal taken as a refined
//! value is given to the refinement's predicate (`refine.lit.1`: E1101); a number literal made
//! by its type's `FromDecimalLiteral` is one the type holds exactly (`num.lit.3`: E0204). What is
//! in generic code is checked for each instance of it the program reaches, in one walk of them.
//! What the program's code may call is walked once more for where it asks for storage: in a
//! `#[no_alloc]` function (`alloc.none.1`: E0614), and, where the manifest has
//! `alloc = "checked"`, with a form that traps (`alloc.checked.1`: E0615).

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use moddil_mir::{FrozenValue, TrapClass};
use moddil_sema::hir::{ExprId, ExprKind, TagText};
use moddil_sema::{
    Code, Container, Db, Diagnostic, FnId, Home, Item, ModId, Owner, Program, Ty, TypeId,
};
use moddil_syntax::TextRange;

use moddil_interp::{Stop, Value, evaluate, frozen, frozen_instance, frozen_item, fuel_of};

/// Every diagnostic for `program`: the front end's and the ownership check's, then, if it has
/// no errors, those of evaluating its const items when compiling (E1004), and of a value that
/// cannot be static data (E1008).
pub(crate) fn diagnostics(db: &dyn Db, program: Program) -> Vec<Diagnostic> {
    within(db, program, LIMIT)
}

/// [`diagnostics`], with at most `limit` instances of the program's code walked.
pub(crate) fn within(db: &dyn Db, program: Program, limit: usize) -> Vec<Diagnostic> {
    let mut out = moddil_ownership::diagnostics(db, program).clone();
    if moddil_ownership::has_errors(db, program) {
        return out;
    }
    // A kernel that cannot run on a GPU (`gpu.kernel.2`).
    out.extend(moddil_gpu::check(db, program));
    let items = moddil_sema::item_tree(db, program);
    for (i, f) in items.fns.entries() {
        // A generic or trait's const is checked for each instance (`comptime.static.1`).
        if !f.is_const_item() || !items.is_frozen_const(i) {
            continue;
        }
        if !f
            .src
            .file()
            .is_some_and(|file| moddil_sema::checks_file(db, program, file))
        {
            continue;
        }
        let item = Item::Fn(i);
        let of = Evaluated {
            item,
            name: format!("`{}`", f.name),
            instance: None,
            range: f.name_range,
            tagged: None,
        };
        if let Some(d) = of.diagnostic(db, program, frozen(db, program, i)) {
            out.extend(moddil_sema::in_file(items, item, &[d]));
        }
    }
    // What generic code holds that only an instance decides.
    let mut generic = Generic::default();
    let mut sizes = Sizes::new(db, program);
    for owner in moddil_sema::reported_owners(db, program) {
        let base = owner.item(db);
        let body = &moddil_sema::body(db, owner).body;
        let types = moddil_sema::infer(db, owner);
        // Each `const { }` block computed when compiling (`comptime.block.2`): as a const's.
        for (e, x) in body.exprs.iter() {
            let ExprKind::ConstBlock(_) = x.kind else {
                continue;
            };
            // One whose type names a type parameter is checked for each instance.
            if !items.freezes_block(base, body, e, &types.expr(e)) || types.expr(e).has_param() {
                continue;
            }
            let index = e.into_raw().into_u32();
            let item = match base {
                Item::Fn(i) => Item::Closure(Home::Fn(i), index),
                Item::Test(i) => Item::Closure(Home::Test(i), index),
                Item::Closure(..) => continue,
            };
            let of = Evaluated {
                item,
                name: "this block".to_string(),
                instance: None,
                range: x.range,
                tagged: body.tagged.get(&e),
            };
            if let Some(d) = of.diagnostic(db, program, frozen_item(db, program, item)) {
                out.extend(moddil_sema::in_file(items, base, &[d]));
            }
        }
        // Each literal taken as a refined value satisfies the refinement (`refine.lit.1`); one
        // of a generic refinement whose arguments are type parameters, for each instance of the
        // code it is in (`refine.generic.1`).
        for (e, refined) in types.refined_literals() {
            if refined.has_param() {
                generic.refined.push((base, *e, refined.clone()));
                continue;
            }
            let at = Literal {
                body,
                e: *e,
                instance: None,
            };
            if let Some(d) = check_literal(db, program, &at, refined) {
                out.extend(moddil_sema::in_file(items, base, &[d]));
            }
        }
        // Each number literal made by its type's `FromDecimalLiteral` is a value the type holds
        // exactly (`num.lit.3`); one whose type names a type parameter, for each instance.
        for (e, ty, units, scale) in types.decimal_literals() {
            if ty.has_param() {
                generic
                    .decimals
                    .push((base, *e, ty.clone(), (*units, *scale)));
                continue;
            }
            let range = body.exprs[*e].range;
            if let Some(d) = check_decimal(db, program, range, ty, (*units, *scale), None) {
                out.extend(moddil_sema::in_file(items, base, &[d]));
            }
        }
        // Each value's type has a size (`type.size.1`); one that names a type parameter, for
        // each instance.
        let (open, closed): (Vec<_>, Vec<_>) = value_types(db, program, owner)
            .into_iter()
            .partition(|(_, ty)| ty.has_param());
        generic
            .sized
            .extend(open.into_iter().map(|(range, ty)| (base, range, ty)));
        out.extend(moddil_sema::in_file(
            items,
            base,
            &sizes.check(&closed, None),
        ));
    }
    let walks = Walks::new(db, program, limit);
    // A program whose instances have no end is not checked for each: that is its error.
    match walks.growth() {
        Some(grows) => out.extend(grows),
        None => {
            out.extend(check_calls(&walks));
            out.extend(check_instances(&walks, &generic, &mut sizes));
            out.extend(check_allocation(&walks));
            out.extend(check_predicates(&walks));
        }
    }
    // In order, and what a template's impls each have, once (`comptime.template.2`).
    moddil_sema::settle(&mut out);
    out
}

/// A const item or a `const { }` block evaluated when compiling, as its diagnostics name it.
struct Evaluated<'a> {
    /// The const, or the block's item.
    item: Item,
    /// What it is called: `` `NAME` ``, or `this block`.
    name: String,
    /// The instance of generic code it is evaluated for, as shown (`f::<Small>`).
    instance: Option<&'a str>,
    /// Where it is.
    range: TextRange,
    /// For a tagged literal's block: where the text its tag was given is in the file.
    tagged: Option<&'a TagText>,
}

impl Evaluated<'_> {
    /// The diagnostic for `result`, what evaluating it gave, unless that is a value static data
    /// holds: E1010 for its `compile_error` (`comptime.error.1`, where it says in a tagged
    /// literal's text), E1004 if it traps, runs out of fuel or fails (`comptime.eval.1`), and
    /// E1008 for a value static data cannot hold (`comptime.static.2`).
    fn diagnostic(
        &self,
        db: &dyn Db,
        program: Program,
        result: Result<Result<FrozenValue, String>, Stop>,
    ) -> Option<Diagnostic> {
        let stop = match result {
            Ok(Ok(_)) => return None,
            Ok(Err(what)) => {
                let holder = match self.item {
                    Item::Closure(..) => format!("{}'s value", self.name),
                    _ => self.name.clone(),
                };
                let within = self.instance.map(|i| format!(" (in `{i}`)"));
                let message = format!(
                    "{holder}{} holds {what}, which cannot be static data",
                    within.unwrap_or_default()
                );
                return Some(Diagnostic::error(Code::E1008, self.range, message));
            }
            Err(stop) => stop,
        };
        let within = self.instance.map(|i| format!(" (for `{i}`)"));
        let evaluating = format!(
            "evaluating {} when compiling{}",
            self.name,
            within.unwrap_or_default()
        );
        let message = match stop {
            Stop::Trap(t) if t.at.is_some() => {
                let at = match (t.at, self.tagged) {
                    (Some((start, end)), Some(text)) => TextRange::new(
                        text.file_offset(start),
                        text.file_offset(end.max(start))
                            .max(text.file_offset(start)),
                    ),
                    _ => self.range,
                };
                return Some(Diagnostic::error(
                    Code::E1010,
                    at,
                    t.reason.unwrap_or_default(),
                ));
            }
            Stop::Trap(t) if t.class == TrapClass::OutOfFuel => format!(
                "{evaluating} takes more than {} steps (`#[fuel(n)]` allows more)",
                fuel_of(db, program, self.item)
            ),
            Stop::Trap(t) => format!("{evaluating} traps: {}", t.class.name()),
            Stop::Failed { .. } => format!("{evaluating} fails"),
            Stop::PerBuild(f) => {
                let message = moddil_interp::per_build(&f);
                return Some(Diagnostic::error(Code::E1001, self.range, message));
            }
            // Compiling sets no time limit, only fuel.
            Stop::TimedOut => format!("{evaluating} runs out of time"),
        };
        Some(Diagnostic::error(Code::E1004, self.range, message))
    }
}

/// A literal taken as a refined value: its body and expression, and the instance of generic
/// code it is checked for, as shown (`f::<Small>`).
struct Literal<'a> {
    body: &'a moddil_sema::hir::Body,
    e: ExprId,
    instance: Option<String>,
}

/// Whether literal `at`, a value of refined type `refined` (its arguments known), is one: E1101
/// if the predicate does not hold for it, E1004 if checking it fails, E0402 if the arguments do
/// not meet the refinement's bounds.
fn check_literal(
    db: &dyn Db,
    program: Program,
    at: &Literal<'_>,
    refined: &Ty,
) -> Option<Diagnostic> {
    let items = moddil_sema::item_tree(db, program);
    let Ty::Refined(t, _, type_args) = refined else {
        return None;
    };
    let def = &items.types[*t];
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
    // A refinement of a refinement is one of its base too: that is asked first.
    let base = items.base(refined);
    if matches!(base, Ty::Refined(..))
        && let Some(d) = check_literal(db, program, at, &base)
    {
        return Some(d);
    }
    let v = literal_value(at.body, at.e, &items.plain(refined))?;
    match evaluate(db, program, Item::Fn(r.holds), type_args.to_vec(), &[v]) {
        Ok(Value::Tuple(xs)) if xs.first() == Some(&Value::Bool(true)) => None,
        Ok(_) => Some(Diagnostic::error(
            Code::E1101,
            range,
            format!("this is not a {shown}: `{}` does not hold for it", r.clause),
        )),
        Err(Stop::PerBuild(f)) => Some(Diagnostic::error(
            Code::E1001,
            range,
            moddil_interp::per_build(&f),
        )),
        Err(_) => Some(Diagnostic::error(
            Code::E1004,
            range,
            format!("checking this is a {shown} when compiling fails"),
        )),
    }
}

/// Whether the literal at `range`, of value `units` × 10^-`scale`, is a value of `ty` exactly
/// (`num.lit.3`), in generic code's instance `instance` if it is in one.
fn check_decimal(
    db: &dyn Db,
    program: Program,
    range: TextRange,
    ty: &Ty,
    (units, scale): (i64, i64),
    instance: Option<&str>,
) -> Option<Diagnostic> {
    let items = moddil_sema::item_tree(db, program);
    let fits = moddil_mir::Helper::DecimalFits.func(items)?;
    let shown = match instance {
        Some(i) => format!("`{ty}` (in `{i}`)"),
        None => format!("`{ty}`"),
    };
    match evaluate(
        db,
        program,
        Item::Fn(fits),
        vec![ty.clone()],
        &[Value::Int(units), Value::Int(scale)],
    ) {
        Ok(Value::Bool(true)) => None,
        Ok(_) => Some(Diagnostic::error(
            Code::E0204,
            range,
            format!("this literal is not exactly a {shown}: its `from_decimal` gives `None`"),
        )),
        Err(Stop::PerBuild(f)) => Some(Diagnostic::error(
            Code::E1001,
            range,
            moddil_interp::per_build(&f),
        )),
        Err(_) => Some(Diagnostic::error(
            Code::E1004,
            range,
            format!("checking this literal is a {shown} when compiling fails"),
        )),
    }
}

/// What generic code holds that only an instance decides.
#[derive(Default)]
struct Generic {
    /// The literals of generic refinements whose arguments are type parameters
    /// (`refine.generic.1`): each one's owner, expression and refined type.
    refined: Vec<(Item, ExprId, Ty)>,
    /// The number literals made by a type parameter's `FromDecimalLiteral` (`num.lit.3`): each
    /// one's owner, expression and type, and its value as units and a scale.
    decimals: Vec<(Item, ExprId, Ty, (i64, i64))>,
    /// The values whose types name a type parameter (`type.size.1`): each one's owner, where
    /// it is, and its type.
    sized: Vec<(Item, TextRange, Ty)>,
}

/// The types of the values of `owner`'s body, each with where a value of it is: a binding's
/// name before a temporary's expression.
fn value_types(db: &dyn Db, program: Program, owner: Owner<'_>) -> Vec<(TextRange, Ty)> {
    let items = moddil_sema::item_tree(db, program);
    let Some(body) = moddil_mir::mir(db, owner) else {
        return Vec::new();
    };
    let at = match owner.item(db).owner() {
        Item::Fn(f) => items.fns[f].name_range,
        Item::Test(t) => items.tests[t].name_range,
        Item::Closure(..) => TextRange::default(),
    };
    let mut seen = HashSet::new();
    let named = body.locals.iter().filter(|l| l.name.is_some());
    let temporaries = body.locals.iter().filter(|l| l.name.is_none());
    named
        .chain(temporaries)
        .filter(|l| seen.insert(l.ty.clone()))
        .map(|l| (if l.span.is_empty() { at } else { l.span }, l.ty.clone()))
        .collect()
}

/// What is asked of the types of values, once each: for `type.size.1`, the type too large that
/// it is or names, if there is one.
struct Sizes<'a> {
    items: &'a moddil_sema::ItemTree,
    layouts: std::cell::RefCell<moddil_layout::Layouts<'a>>,
    known: HashMap<Ty, Option<String>>,
}

impl<'a> Sizes<'a> {
    fn new(db: &'a dyn Db, program: Program) -> Self {
        let items = moddil_sema::item_tree(db, program);
        let word = match program.target(db).arch {
            moddil_syntax::target::Arch::Wasm32 => moddil_layout::WASM32_WORD,
            _ => moddil_layout::NATIVE_WORD,
        };
        Sizes {
            items,
            layouts: std::cell::RefCell::new(moddil_layout::Layouts::new(items, word)),
            known: HashMap::new(),
        }
    }

    /// The type too large that `ty` is, or names: one only a value behind it has (what a
    /// borrow points to, a `Vec`'s elements) too.
    fn too_large(&mut self, ty: &Ty) -> Option<String> {
        if let Some(known) = self.known.get(ty) {
            return known.clone();
        }
        let found = std::cell::RefCell::new(None);
        ty.any(&|t| {
            if !matches!(t, Ty::Slice(_) | Ty::Str | Ty::Dyn(..)) {
                *found.borrow_mut() = self.layouts.borrow_mut().too_large(t);
            }
            found.borrow().is_some()
        });
        let found = found.into_inner();
        self.known.insert(ty.clone(), found.clone());
        found
    }

    /// E0233 for each type too large among `types`, those of the values of one body
    /// (`type.size.1`), and E0230 for each that is or names a `Simd` or a `Mask` with lanes it may
    /// not have (`simd.type.1`), once each, for the instance of generic code `instance` if it is
    /// one.
    fn check(&mut self, types: &[(TextRange, Ty)], instance: Option<&str>) -> Vec<Diagnostic> {
        let mut said = HashSet::new();
        let mut out = Vec::new();
        for (range, ty) in types {
            // The lanes of a `Simd` or a `Mask`, whose count may be known here alone.
            if let Some(why) = self.items.lanes_unfit(ty)
                && said.insert(why.clone())
            {
                let within = instance.map(|i| format!(" (in `{i}`)"));
                let why = format!("{why}{}", within.unwrap_or_default());
                out.push(Diagnostic::error(Code::E0230, *range, why));
                continue;
            }
            let Some(large) = self.too_large(ty) else {
                continue;
            };
            if !said.insert(large.clone()) {
                continue;
            }
            let within = instance.map(|i| format!(" (in `{i}`)"));
            out.push(Diagnostic::error(
                Code::E0233,
                *range,
                format!(
                    "a {large} is of 4294967296 bytes or more{}: a type has fewer",
                    within.unwrap_or_default()
                ),
            ));
        }
        out
    }
}

/// What generic code holds, checked for every instance of the code that the program reaches,
/// in one walk of them: the literals of `generic`, each for the types it has there
/// (`refine.generic.1`, `num.lit.3`), and the consts of generic code and of traits and the
/// `const { }` blocks whose types name a type parameter, each evaluated when compiling
/// (`comptime.static.1`, `comptime.block.2`). A program of more instances than are walked has
/// one error (E1004), at the first of these.
fn check_instances(walks: &Walks<'_>, generic: &Generic, sizes: &mut Sizes<'_>) -> Vec<Diagnostic> {
    let Walks { db, program, .. } = *walks;
    let (items, mono) = (walks.items, &walks.mono);
    let values = generic_values(db, program);
    if generic.refined.is_empty()
        && generic.decimals.is_empty()
        && generic.sized.is_empty()
        && values.is_empty()
    {
        return Vec::new();
    }
    let Some(all) = &walks.reached else {
        return unchecked(walks, generic, &values);
    };
    let body_of = |item: Item| &moddil_sema::body(db, Owner::new(db, program, item)).body;
    let mut out = Vec::new();
    // A literal is checked once for each type it has, whatever instances give it that type.
    let (mut refined, mut decimals, mut sized) = (HashSet::new(), HashSet::new(), HashSet::new());
    for (moddil_mir::Instance { item, targs }, _) in all.instances.items() {
        if let Some((owner, range, name)) = generic_value(db, program, *item) {
            let instance = instance_name(items, *item, targs);
            let result = frozen_instance(db, program, *item, targs.clone());
            // A const whose value static data cannot hold is computed where it is used.
            if matches!(item, Item::Closure(..)) || !matches!(result, Ok(Err(_))) {
                let of = Evaluated {
                    item: *item,
                    name,
                    instance: Some(&instance),
                    range,
                    tagged: None,
                };
                if let Some(d) = of.diagnostic(db, program, result) {
                    out.extend(moddil_sema::in_file(items, owner, &[d]));
                }
            }
        }
        for (_, e, ty) in generic.refined.iter().filter(|l| l.0 == *item) {
            let t = mono.concrete(ty, targs);
            if t.has_param() || !refined.insert((*item, *e, t.clone())) {
                continue;
            }
            let at = Literal {
                body: body_of(*item),
                e: *e,
                instance: Some(instance_name(items, *item, targs)),
            };
            if let Some(d) = check_literal(db, program, &at, &t) {
                out.extend(moddil_sema::in_file(items, *item, &[d]));
            }
        }
        for (_, e, ty, value) in generic.decimals.iter().filter(|l| l.0 == *item) {
            let t = mono.concrete(ty, targs);
            if t.has_param() || !decimals.insert((*item, *e, t.clone())) {
                continue;
            }
            let range = body_of(*item).exprs[*e].range;
            let instance = instance_name(items, *item, targs);
            if let Some(d) = check_decimal(db, program, range, &t, *value, Some(&instance)) {
                out.extend(moddil_sema::in_file(items, *item, &[d]));
            }
        }
        let types: Vec<(TextRange, Ty)> = (generic.sized.iter())
            .filter(|l| l.0 == *item)
            .map(|(_, range, ty)| (*range, mono.concrete(ty, targs)))
            .filter(|(range, t)| !t.has_param() && sized.insert((*item, *range, t.clone())))
            .collect();
        if !types.is_empty() {
            let instance = instance_name(items, *item, targs);
            let ds = sizes.check(&types, Some(&instance));
            out.extend(moddil_sema::in_file(items, *item, &ds));
        }
    }
    out
}

/// That each method called has an impl for the type it is called for, in each instance the
/// program reaches: the checker asks it of a generic function's callers, for their type
/// arguments, so one without an impl is the checker's own fault (I0002), and no back end is
/// given the program.
fn check_calls(walks: &Walks<'_>) -> Vec<Diagnostic> {
    let Some(all) = &walks.reached else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for m in &all.missing {
        let moddil_mir::Code::Item(of) = all.instances.code(m.at) else {
            continue;
        };
        let instance = instance_name(walks.items, of.item, &of.targs);
        let name = &walks.items.fns[m.method].name;
        let why = format!("no impl has `{name}` for `{}`, in `{instance}`", m.ty);
        let d = Diagnostic::error(Code::I0002, m.range, format!("{why} (a bug in moddil)"));
        out.extend(moddil_sema::in_file(walks.items, of.item, &[d]));
    }
    out
}

/// Whether an item is code of a mod the program trusts ([`Program::trusted`]), so one whose
/// instances were checked with that mod: a function with no type parameters, and what it
/// reaches, is the same in every program the mod is the same in. Not the code
/// [`moddil_sema::reported_owners`] has of such a mod, which is checked in every program.
fn settled(db: &dyn Db, program: Program) -> impl Fn(Item) -> bool {
    let items = moddil_sema::item_tree(db, program);
    let reported: HashSet<Item> = match program.trusted(db).is_empty() {
        true => HashSet::new(),
        false => (moddil_sema::reported_owners(db, program).iter())
            .map(|o| o.item(db))
            .collect(),
    };
    let none = program.trusted(db).is_empty();
    move |item| {
        let (Item::Fn(f) | Item::Closure(Home::Fn(f), _)) = item else {
            return false;
        };
        if none || reported.contains(&Item::Fn(f)) {
            return false;
        }
        let sig = &items.fns[f];
        let file = match (sig.src, sig.origin) {
            (moddil_sema::Src::File(file), _) => file,
            (moddil_sema::Src::Derived, Some(origin)) => origin.file,
            _ => return false,
        };
        sig.generics.params.is_empty() && !moddil_sema::checks_file(db, program, file)
    }
}

/// The code of the program's files that is not generic, each function and test: what the
/// instances checked are reached from.
fn written(db: &dyn Db, program: Program) -> Vec<moddil_mir::Instance> {
    let items = moddil_sema::item_tree(db, program);
    moddil_sema::reported_owners(db, program)
        .into_iter()
        .filter_map(|owner| match owner.item(db) {
            Item::Fn(f) if items.fns[f].generics.params.is_empty() => Some(Item::Fn(f)),
            Item::Test(t) => Some(Item::Test(t)),
            Item::Fn(_) | Item::Closure(..) => None,
        })
        .map(|item| moddil_mir::Instance::new(item, Vec::new()))
        .collect()
}

/// The most instances of a program's code that are walked ([`within`]): past it, what is
/// checked for each instance cannot be, which is an error where it is (E1004). It is as many
/// as a back end lists of a program before it compiles it.
const LIMIT: usize = 100_000;

/// The walks of a program's instances that the checks here read: each is made once.
struct Walks<'a> {
    db: &'a dyn Db,
    program: Program,
    items: &'a moddil_sema::ItemTree,
    mono: moddil_mir::Mono<'a>,
    /// The most instances walked.
    limit: usize,
    /// The code the program's own reaches, but not through that of a mod checked before
    /// ([`settled`]): `None` past the limit, or where the instances have no end.
    reached: Option<moddil_mir::Reached>,
    /// Where they have no end, the one that shows it.
    grows: Option<moddil_mir::Instance>,
    /// The calls of all the program may run, made when first asked for: `None` past the limit.
    calls: std::cell::OnceCell<Option<moddil_mir::CallGraph>>,
}

impl<'a> Walks<'a> {
    fn new(db: &'a dyn Db, program: Program, limit: usize) -> Self {
        let mono = moddil_mir::Mono::new(db, program, *program.target(db));
        let settled = settled(db, program);
        let (reached, grows) =
            match moddil_mir::collect_above(&mono, &written(db, program), limit, &settled) {
                Ok(reached) => (Some(reached), None),
                Err(grows) => (None, grows),
            };
        Walks {
            db,
            program,
            items: moddil_sema::item_tree(db, program),
            mono,
            limit,
            reached,
            grows,
            calls: std::cell::OnceCell::new(),
        }
    }

    /// The calls of all the code the program's own reaches, with the predicates and the
    /// invariants that have no type parameters, reached or not: whatever a value in it was
    /// made as, the code that made it is there.
    fn calls(&self) -> Option<&moddil_mir::CallGraph> {
        let make = || {
            self.reached.as_ref()?;
            let mut roots = written(self.db, self.program);
            let more = Predicate::all(self.items).filter_map(|p| p.alone(self.items));
            roots.extend(more.collect::<Vec<_>>());
            moddil_mir::call_graph(&self.mono, &roots, self.limit)
        };
        self.calls.get_or_init(make).as_ref()
    }

    /// The calls of what `roots` alone reach, if that says all of what they may run: none of
    /// it calls through a value that other code may have made.
    fn calls_of(&self, roots: &[moddil_mir::Instance]) -> Option<moddil_mir::CallGraph> {
        moddil_mir::call_graph(&self.mono, roots, self.limit).filter(|g| !g.open)
    }

    /// A generic function the program reaches with type arguments that grow at each call of
    /// itself (`generic.grow.1`): its instances have no end, and no program can hold them all
    /// (E0211, at the function).
    fn growth(&self) -> Option<Vec<Diagnostic>> {
        let (Item::Fn(f) | Item::Closure(Home::Fn(f), _)) = self.grows.as_ref()?.item else {
            return None;
        };
        let sig = &self.items.fns[f];
        let message = format!(
            "`{}` is reached with type arguments that grow without end: each instance of it \
             reaches one with other, larger type arguments (`f::<T>` calling `f::<Option<T>>`), \
             and a program holds every instance it can reach",
            sig.name
        );
        let d = Diagnostic::error(Code::E0211, sig.name_range, message);
        Some(moddil_sema::in_file(self.items, Item::Fn(f), &[d]))
    }

    /// What a check that cannot be made says: that it `reaches more than n instances`.
    fn over(&self) -> String {
        format!("reaches more than {} instances of generic code", self.limit)
    }
}

/// What holds of every value of a type, which its predicate says (`refine.1`), or a struct's
/// invariants (`contract.invariant.1`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Of {
    Refinement(TypeId),
    Struct(moddil_sema::AdtId),
}

/// A function that asks it.
struct Predicate {
    f: FnId,
    of: Of,
}

impl Predicate {
    /// Each there is in the program, in the order of the types.
    fn all(items: &moddil_sema::ItemTree) -> impl Iterator<Item = Predicate> {
        let refinements = items.types.entries().filter_map(|(t, def)| {
            let r = def.refinement.as_ref()?;
            let fs = [Some(r.holds), Some(r.check), r.holds_ref];
            (items.fns[r.holds].src.is_file()).then_some((t, fs))
        });
        let refinements = refinements.flat_map(|(t, fs)| {
            fs.into_iter()
                .flatten()
                .map(move |f| (Of::Refinement(t), f))
        });
        let invariant = items.lang(moddil_sema::LangTrait::Invariant);
        let invariants = items.fns.entries().filter_map(move |(f, sig)| {
            let Container::Impl(k) = sig.container else {
                return None;
            };
            let of = &items.impls[k];
            let tr = of.trait_ref.as_ref()?;
            (Some(tr.trait_) == invariant).then_some((Of::Struct(of.self_ty.adt()?), f))
        });
        refinements
            .chain(invariants)
            .map(|(of, f)| Predicate { f, of })
    }

    /// Whether what it asks has type parameters, and so an instance for each use.
    fn generic(&self, items: &moddil_sema::ItemTree) -> bool {
        !items.fns[self.f].generics.params.is_empty()
    }

    /// Its one instance, if it is not generic.
    fn alone(&self, items: &moddil_sema::ItemTree) -> Option<moddil_mir::Instance> {
        (!self.generic(items)).then(|| moddil_mir::Instance::new(Item::Fn(self.f), Vec::new()))
    }

    /// Where its type is named, as its file's diagnostics have it.
    fn at(&self, items: &moddil_sema::ItemTree) -> TextRange {
        match self.of {
            Of::Refinement(t) => items.types[t].name_range,
            Of::Struct(a) => items.adts[a].name_range,
        }
    }

    /// What it is called, for the type arguments `targs`: `` the predicate of `Pos` ``.
    fn name(&self, items: &moddil_sema::ItemTree, targs: &[Ty]) -> String {
        let (what, name) = match self.of {
            Of::Refinement(t) => ("the predicate of", &items.types[t].name),
            Of::Struct(a) => ("an invariant of", &items.adts[a].name),
        };
        if targs.is_empty() {
            return format!("{what} `{name}`");
        }
        let args: Vec<String> = targs.iter().map(|a| a.to_string()).collect();
        format!("{what} `{name}<{}>`", args.join(", "))
    }
}

/// The steps from a call to what it leads to, as they are shown: `a → b → …`. A call is as it
/// is written, in code's letters; what is not a call, in words.
fn shown_path<'s>(first: &'s str, rest: &[&'s str]) -> String {
    let mut path = String::new();
    for (k, step) in std::iter::once(&first).chain(rest).enumerate() {
        if k == 6 && rest.len() > 6 {
            path.push_str(" → …");
            break;
        }
        if k > 0 {
            path.push_str(" → ");
        }
        match step.split_once(' ') {
            Some(("an" | "the", _)) => path.push_str(step),
            _ => {
                let _ = write!(path, "`{step}`");
            }
        }
    }
    path
}

/// The refinements whose predicate, and the structs whose invariants, are not a matter of the
/// value alone (`refine.pure.1`, `contract.invariant.1`: E1102, at each call in it that leads
/// to what is not, or at the struct's invariants). Such a predicate, in each instance of it the
/// program reaches, calls what reads the clock, the OS, a task or a channel, a cell, an `Rc`'s
/// counts, whether a `Weak`'s value is still there, or how much storage a buffer has
/// ([`moddil_mir::observes`], [`moddil_mir::observer`]), itself or through what it calls: what a
/// trait's method does for the type a use gives the refinement counts, as that type's impl has
/// it. In a program of more instances than are walked, one with no parameters is checked from
/// itself, where that says all it may run; any other is an error (E1004): none is left
/// unchecked without a word.
fn check_predicates(walks: &Walks<'_>) -> Vec<Diagnostic> {
    let Walks { db, program, .. } = *walks;
    let items = walks.items;
    let settled = settled(db, program);
    let of: HashMap<FnId, Predicate> = (Predicate::all(items))
        .filter(|p| !settled(Item::Fn(p.f)))
        .map(|p| (p.f, p))
        .collect();
    if of.is_empty() {
        return Vec::new();
    }
    let mut alone: Vec<moddil_mir::Instance> = of.values().filter_map(|p| p.alone(items)).collect();
    alone.sort_by_key(|r| match r.item {
        Item::Fn(f) => f,
        _ => FnId::new(0),
    });
    let mut out = lent_read(walks, &of);
    // One that cannot be checked: E1004, at its type.
    let unchecked = |out: &mut Vec<Diagnostic>, generic: bool| {
        let mut told = HashSet::new();
        let mut ps: Vec<&Predicate> = of
            .values()
            .filter(|p| p.generic(items) == generic)
            .collect();
        ps.sort_by_key(|p| p.f);
        for p in ps {
            if told.insert(p.of) {
                let message = format!(
                    "checking that {} is a matter of the value alone {}",
                    p.name(items, &[]),
                    walks.over()
                );
                let d = Diagnostic::error(Code::E1004, p.at(items), message);
                out.extend(moddil_sema::in_file(items, Item::Fn(p.f), &[d]));
            }
        }
    };
    // From the predicates alone where that is all there is to read.
    let few = match of.values().any(|p| p.generic(items)) || walks.calls.get().is_some() {
        true => None,
        false => walks.calls_of(&alone),
    };
    if let Some(graph) = few.as_ref().or_else(|| walks.calls()) {
        observing(items, graph, &of, &mut out);
        return out;
    }
    unchecked(&mut out, true);
    match walks.calls_of(&alone) {
        Some(graph) => observing(items, &graph, &of, &mut out),
        None => unchecked(&mut out, false),
    }
    out
}

/// The invariants that read a field which holds a `&mut` borrow (`contract.invariant.4`:
/// E1105): what it borrows is changed through it, or through another borrow made of it, with
/// no field of the struct changed and so nothing checked. A generic struct is asked for each
/// instance the program reaches.
fn lent_read(walks: &Walks<'_>, of: &HashMap<FnId, Predicate>) -> Vec<Diagnostic> {
    let Walks { db, program, .. } = *walks;
    let items = walks.items;
    let mut instances: Vec<moddil_mir::Instance> =
        of.values().filter_map(|p| p.alone(items)).collect();
    if let Some(all) = &walks.reached {
        let reached = all.instances.items().map(|(i, _)| i);
        instances.extend(reached.filter(|i| !i.targs.is_empty()).cloned());
    }
    let mut out = Vec::new();
    for i in &instances {
        let Item::Fn(f) = i.item else { continue };
        let (Some(p), Container::Impl(k)) = (of.get(&f), items.fns[f].container) else {
            continue;
        };
        let Of::Struct(a) = p.of else { continue };
        let ty = walks.mono.concrete(&items.impls[k].self_ty, &i.targs);
        // The invariants name the fields, each bound to a local of its name.
        let body = &moddil_sema::body(db, Owner::new(db, program, i.item)).body;
        let read: HashSet<&str> = (body.exprs.iter())
            .filter_map(|(_, x)| match x.kind {
                ExprKind::Local(l) => Some(body.locals[l].name.as_str()),
                _ => None,
            })
            .collect();
        let fields = items.adts[a]
            .variants
            .first()
            .map_or(&[][..], |v| &v.fields);
        for (field, t) in fields.iter().zip(items.field_types(&ty, 0)) {
            if !read.contains(field.name.as_str()) || !items.holds_mut_borrow(&t) {
                continue;
            }
            let message = format!(
                "{} reads `{}`, a `{t}`, which holds a `&mut` borrow: what that borrows could be \
                 changed through it with nothing to check the invariant",
                p.name(items, &i.targs),
                field.name
            );
            let d = Diagnostic::error(Code::E1105, p.at(items), message);
            out.extend(moddil_sema::in_file(items, i.item, &[d]));
        }
    }
    out
}

/// [`check_predicates`], over the calls `graph` has.
fn observing(
    items: &moddil_sema::ItemTree,
    graph: &moddil_mir::CallGraph,
    of: &HashMap<FnId, Predicate>,
    out: &mut Vec<Diagnostic>,
) {
    // The predicate an instance is code of, its closures' among it.
    let asks = |i: usize| match graph.instances.code(i) {
        moddil_mir::Code::Item(instance) => match instance.item.owner() {
            Item::Fn(f) => of.get(&f).map(|p| (p, instance)),
            _ => None,
        },
        _ => None,
    };
    let way = graph.observing();
    let calls = (graph.calls.iter())
        // Its own closures answer for what they call, and a refinement's for its base's.
        .filter(|c| way[c.to].is_some() && asks(c.to).is_none())
        .map(|c| (c.from, c.range, &c.name, graph.observed(&way, c.to)));
    let sites = (graph.observes.iter()).map(|s| (s.at, s.range, &s.name, Vec::new()));
    let mut seen = HashSet::new();
    for (from, range, name, rest) in sites.chain(calls) {
        let Some((p, instance)) = asks(from) else {
            continue;
        };
        if !seen.insert((p.of, &instance.targs, range, name)) {
            continue;
        }
        let message = format!(
            "{} is not a matter of the value alone: {} gives what can differ for the same \
             value (the time, a count of owners, a buffer's capacity, what a cell or a channel \
             holds, the run's hash seed), so a value that passed could stop meeting it with no change made to it",
            p.name(items, &instance.targs),
            shown_path(name, &rest)
        );
        // A drop has no place of its own.
        let range = if range.is_empty() { p.at(items) } else { range };
        let d = Diagnostic::error(Code::E1102, range, message);
        out.extend(moddil_sema::in_file(items, Item::Fn(p.f), &[d]));
    }
}

/// Where the program's code asks for storage and may not. A `#[no_alloc]` function, in each
/// instance of it the program reaches, neither asks an allocator for storage nor calls what
/// may (`alloc.none.1`: E0614, at each such call). In a program whose manifest has
/// `alloc = "checked"`, the code of its own mod does neither with a form that traps where
/// there is no room (`alloc.checked.1`: E0615, at each such call in that code). Each says how
/// the call leads to the storage asked for. In a program of more instances than are walked, a
/// `#[no_alloc]` function with no type parameters is checked from itself, where that says all it
/// may run; any other, and the manifest's `alloc = "checked"`, cannot be, which is an error
/// (E1004): nothing is left unchecked without a word.
fn check_allocation(walks: &Walks<'_>) -> Vec<Diagnostic> {
    let Walks { db, program, .. } = *walks;
    let items = walks.items;
    let checked = program.mods(db).first().is_some_and(|m| m.alloc_checked);
    if !checked && !items.fns.iter().any(|f| f.no_alloc) {
        return Vec::new();
    }
    if let Some(graph) = walks.calls() {
        return allocation_in(items, graph, checked);
    }
    let mut out = Vec::new();
    let over = walks.over();
    // The manifest's rule is of all the mod's code: at the first of it the walk starts from.
    if checked {
        let first = written(db, program).iter().find_map(|r| {
            let (range, module) = match r.item {
                Item::Fn(f) => (items.fns[f].name_range, items.fns[f].module),
                Item::Test(t) => (items.tests[t].name_range, items.tests[t].module),
                Item::Closure(..) => return None,
            };
            let message =
                format!("checking the manifest's `alloc = \"checked\"` for the program {over}");
            let d = Diagnostic::error(Code::E1004, range, message);
            let ds = moddil_sema::in_file(items, r.item, &[d]);
            (items.mod_of(module) == ModId::ROOT && !ds.is_empty()).then_some(ds)
        });
        out.extend(first.unwrap_or_default());
    }
    for (f, sig) in items.fns.entries() {
        if !sig.no_alloc || !sig.src.is_file() {
            continue;
        }
        let generic = !sig.generics.params.is_empty();
        let own = moddil_mir::Instance::new(Item::Fn(f), Vec::new());
        let calls = if generic {
            None
        } else {
            walks.calls_of(&[own])
        };
        if let Some(graph) = calls {
            out.extend(allocation_in(items, &graph, false));
            continue;
        }
        let each = if generic { "each instance of " } else { "" };
        let message = format!("checking `#[no_alloc]` for {each}`{}` {over}", sig.name);
        let d = Diagnostic::error(Code::E1004, sig.name_range, message);
        out.extend(moddil_sema::in_file(items, Item::Fn(f), &[d]));
    }
    out
}

/// [`check_allocation`], over the calls `graph` has; `checked` says the manifest's rule is
/// checked too.
fn allocation_in(
    items: &moddil_sema::ItemTree,
    graph: &moddil_mir::CallGraph,
    checked: bool,
) -> Vec<Diagnostic> {
    // The function or test an instance is code of, if it is an item's.
    let owner = |i: usize| match graph.instances.code(i) {
        moddil_mir::Code::Item(instance) => Some(instance),
        _ => None,
    };
    let promises = |i: usize| {
        owner(i).is_some_and(|instance| match instance.item.owner() {
            Item::Fn(f) => items.fns[f].no_alloc,
            _ => false,
        })
    };
    // Whether the instance is code the program's own mod writes.
    let own = |i: usize| {
        owner(i).is_some_and(|instance| match instance.item.owner() {
            Item::Fn(f) => {
                let sig = &items.fns[f];
                sig.src.is_file() && items.mod_of(sig.module) == ModId::ROOT
            }
            Item::Test(t) => items.mod_of(items.tests[t].module) == ModId::ROOT,
            Item::Closure(..) => false,
        })
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (traps, code) in [(false, Code::E0614), (true, Code::E0615)] {
        if traps && !checked {
            continue;
        }
        let way = graph.allocating(traps);
        // Each call that leads to storage, from code that may not ask for it; a call of code
        // that is itself held to the rule is that code's to answer for.
        let held = |i: usize| if traps { own(i) } else { promises(i) };
        let calls = graph.calls.iter().map(|c| {
            let rest = way[c.to].map(|_| graph.path(&way, c.to));
            (c.from, c.range, &c.name, rest.filter(|_| !held(c.to)))
        });
        let sites = (graph.sites.iter())
            .filter(|s| s.traps || !traps)
            .map(|s| (s.at, s.range, &s.name, Some(Vec::new())));
        for (from, range, name, rest) in calls.chain(sites) {
            let (Some(rest), Some(instance)) = (rest, owner(from)) else {
                continue;
            };
            if !held(from) {
                continue;
            }
            // A drop has no place of its own: the function's name.
            let range = if range.is_empty() {
                match instance.item.owner() {
                    Item::Fn(f) => items.fns[f].name_range,
                    Item::Test(t) => items.tests[t].name_range,
                    Item::Closure(..) => range,
                }
            } else {
                range
            };
            if !seen.insert((code, instance.item.owner(), range)) {
                continue;
            }
            let path = shown_path(name, &rest);
            let within = if instance.targs.is_empty() {
                String::new()
            } else {
                let name = instance_name(items, instance.item, &instance.targs);
                format!(", in `{name}`")
            };
            let message = if traps {
                format!(
                    "this may trap where there is no room, and the manifest has \
                     `alloc = \"checked\"`: {path} asks for storage{within}; a `try_` form \
                     fails instead"
                )
            } else {
                let f = instance_name(items, instance.item.owner(), &[]);
                format!("`{f}` is `#[no_alloc]`, and {path} asks for storage{within}")
            };
            let d = Diagnostic::error(code, range, message);
            out.extend(moddil_sema::in_file(items, instance.item, &[d]));
        }
    }
    out
}

/// For a program of more instances than are walked ([`Walks::limit`]): E1004 at the first
/// thing that leaves unchecked, a literal of `generic` or one of `values`.
fn unchecked(walks: &Walks<'_>, generic: &Generic, values: &[Item]) -> Vec<Diagnostic> {
    let Walks {
        db, program, limit, ..
    } = *walks;
    let items = walks.items;
    let reaches = format!(
        "for each instance of the generic code it is in reaches more than {limit} instances"
    );
    let literals = (generic.refined.iter().map(|l| (l.0, l.1)))
        .chain(generic.decimals.iter().map(|l| (l.0, l.1)))
        .map(|(item, e)| {
            let body = &moddil_sema::body(db, Owner::new(db, program, item)).body;
            let message = format!("checking this literal {reaches}");
            (item, body.exprs[e].range, message)
        });
    let values = values
        .iter()
        .filter_map(|item| generic_value(db, program, *item))
        .map(|(owner, range, name)| {
            let message = format!("evaluating {name} when compiling {reaches}");
            (owner, range, message)
        });
    // The first that is in a file: the prelude's own are not reported.
    literals
        .chain(values)
        .map(|(owner, range, message)| {
            let d = Diagnostic::error(Code::E1004, range, message);
            moddil_sema::in_file(items, owner, &[d])
        })
        .find(|ds| !ds.is_empty())
        .unwrap_or_default()
}

/// The consts and `const { }` blocks that may be evaluated for each instance of the code they
/// are in: the consts of generic code and of traits, and the blocks of the functions that do
/// not compute theirs once.
fn generic_values(db: &dyn Db, program: Program) -> Vec<Item> {
    let items = moddil_sema::item_tree(db, program);
    let consts = items
        .fns
        .ids()
        .map(Item::Fn)
        .filter(|item| generic_value(db, program, *item).is_some());
    let blocks = moddil_sema::reported_owners(db, program)
        .into_iter()
        .filter_map(|o| match o.item(db) {
            Item::Fn(f) if !items.freezes_blocks(Item::Fn(f)) => Some((f, o)),
            _ => None,
        })
        .flat_map(|(f, o)| {
            let exprs = moddil_sema::body(db, o).body.exprs.iter();
            exprs
                .filter(|(_, x)| matches!(x.kind, ExprKind::ConstBlock(_)))
                .map(move |(e, _)| Item::Closure(Home::Fn(f), e.into_raw().into_u32()))
        });
    consts.chain(blocks).collect()
}

/// For `item` a const of generic code or of a trait, or a `const { }` block whose type names a
/// type parameter, which is evaluated when compiling for each instance (`comptime.static.1`,
/// `comptime.block.2`): the function or test its diagnostics are in, where it is, and what it
/// is called.
fn generic_value(db: &dyn Db, program: Program, item: Item) -> Option<(Item, TextRange, String)> {
    let items = moddil_sema::item_tree(db, program);
    match item {
        Item::Fn(f) => {
            let sig = &items.fns[f];
            (sig.is_const_item() && sig.has_body && !items.is_frozen_const(f))
                .then(|| (item, sig.name_range, format!("`{}`", sig.name)))
        }
        Item::Closure(home, e) => {
            let base = match home {
                Home::Fn(f) => Item::Fn(f),
                Home::Test(t) => Item::Test(t),
            };
            let owner = Owner::new(db, program, base);
            let body = &moddil_sema::body(db, owner).body;
            let id = ExprId::from_raw(la_arena::RawIdx::from_u32(e));
            let x = body.exprs.iter().find(|(i, _)| *i == id).map(|(_, x)| x)?;
            // One whose type names no type parameter has one value, checked as such.
            (matches!(x.kind, ExprKind::ConstBlock(_))
                && !items.freezes_blocks(base)
                && moddil_sema::infer(db, owner).expr(id).has_param())
            .then(|| (base, x.range, "this block".to_string()))
        }
        Item::Test(_) => None,
    }
}

/// An instance as shown: `f::<Small>`, or a closure's in one.
fn instance_name(items: &moddil_sema::ItemTree, item: Item, targs: &[Ty]) -> String {
    let args = targs
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let name = match item.owner() {
        Item::Fn(f) => items.fns[f].name.clone(),
        Item::Test(t) => format!("test \"{}\"", items.tests[t].name),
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
/// base): a number is the constant of the type that the program has for it
/// ([`moddil_mir::int_const`], [`moddil_mir::float_bits`]), so the check sees the value the
/// program computes with.
fn literal_value(body: &moddil_sema::hir::Body, e: ExprId, base: &Ty) -> Option<Value> {
    use moddil_mir::Const;
    use moddil_sema::hir::UnaryOp;
    Some(match &body.exprs[e].kind {
        ExprKind::Int(v) => match moddil_mir::int_const(base, *v) {
            Const::Num(n, bits) => Value::Num(n, bits),
            _ => Value::Int(i64::try_from(v.to_i128()?).ok()?),
        },
        ExprKind::Float(text) => match base {
            Ty::Num(n) if n.is_float() => Value::Num(*n, moddil_mir::float_bits(*n, text)),
            _ => return None,
        },
        ExprKind::Bool(b) => Value::Bool(*b),
        ExprKind::Char(c) => Value::Char(*c),
        ExprKind::Str(s) => Value::Str(s.as_str().into()),
        ExprKind::Unary(UnaryOp::Neg, x) => match literal_value(body, *x, base)? {
            Value::Int(v) => Value::Int(v.checked_neg()?),
            // A float's sign is its highest bit.
            Value::Num(n, b) if n.is_float() => Value::Num(n, b ^ (1 << (n.bits() - 1))),
            // A sized integer's negation, in its bits.
            Value::Num(n, b) => Value::Num(n, b.wrapping_neg() & (u128::MAX >> (128 - n.bits()))),
            _ => return None,
        },
        _ => return None,
    })
}
