//! Building MIR from the typed HIR: the `mir` query.
//!
//! [`Builder`] lowers one body. It is made of two components with their own state:
//! - [`cfg::Cfg`]: the blocks and locals under construction and the block being filled;
//! - [`scopes::Scopes`]: the open scopes and loops, and what leaving them undoes.
//!
//! The lowering itself is split by topic: [`places`] (places and operands), [`exprs`]
//! (expressions and statements), [`patterns`] and [`arith`] (operators and comparisons).

use moddil_sema::Lang;
use std::collections::{HashMap, HashSet};

use moddil_sema::hir::{self, ExprId};
use moddil_sema::{Callee, Container, Db, Inference, Item, ItemTree, Owner, Solver, Src, Ty};
use moddil_syntax::TextRange;

use crate::{
    BinOp, Body, Const, Local, Operand, Place, Projection, Rvalue, Statement, Terminator, TrapClass,
};

mod arith;
mod cfg;
mod closures;
mod errors;
mod exprs;
mod patterns;
mod places;
mod scopes;
mod select;
mod units;

use cfg::Cfg;
use errors::{OnError, Target};
use scopes::{ScopeItem, Scopes};

/// The MIR of `owner`, or `None` if its file has errors.
#[salsa::tracked(returns(ref))]
pub fn mir<'db>(db: &'db dyn Db, owner: Owner<'db>) -> Option<Body> {
    if moddil_sema::has_errors(db, owner.program(db)) {
        return None;
    }
    let items = moddil_sema::item_tree(db, owner.program(db));
    // A body of the prelude a program reaches is not among those the program's check looked
    // at: one with an error is the compiler's own, which says so before building from it.
    if let Item::Fn(f) = owner.item(db)
        && !items.fns[f as usize].src.is_file()
    {
        let found: Vec<String> = moddil_sema::body(db, owner)
            .diagnostics
            .iter()
            .chain(&moddil_sema::infer(db, owner).diagnostics)
            .filter(|d| d.severity == moddil_sema::Severity::Error)
            .map(|d| format!("{}: {}", d.code.as_str(), d.message))
            .collect();
        assert!(
            found.is_empty(),
            "the compiler's prelude has an error of its own, in `{}`: {}",
            items.fns[f as usize].name,
            found.join("; ")
        );
    }
    let mut body = build(db, owner)?;
    copy_packed_borrows(items, &mut body);
    body.fails = body.raised(items);
    crate::validate::debug_validate(db, owner.program(db), &body, crate::Phase::Built);
    Some(body)
}

/// Each shared borrow of a packed struct's field (`num.packed.1`), which is some of its bits at
/// no address of their own, made a borrow of a copy of it: `&h.len` borrows a new local holding
/// `h.len`. (A `&mut` of one is refused when checked, E0231.)
pub(crate) fn copy_packed_borrows(items: &ItemTree, body: &mut Body) {
    if items.adts.iter().all(|a| !a.packed) {
        return;
    }
    let through_packed = |body: &Body, place: &Place| {
        (0..place.projection.len()).any(|k| {
            matches!(place.projection[k], Projection::Field(_))
                && items.is_packed(&body.prefix_ty(items, place, k))
        })
    };
    for b in 0..body.blocks.len() {
        let mut i = 0;
        while i < body.blocks[b].statements.len() {
            let Statement::Assign(_, Rvalue::Ref(false, place)) = &body.blocks[b].statements[i]
            else {
                i += 1;
                continue;
            };
            if !through_packed(body, place) {
                i += 1;
                continue;
            }
            let place = place.clone();
            let ty = body.place_ty(items, &place);
            let t = Local(body.locals.len() as u32);
            body.locals.push(crate::LocalDecl::temp(ty));
            let block = &mut body.blocks[b];
            let (span, node) = (block.spans[i], block.nodes[i]);
            if let Statement::Assign(_, Rvalue::Ref(_, p)) = &mut block.statements[i] {
                *p = Place::local(t);
            }
            block.statements.insert(
                i,
                Statement::Assign(Place::local(t), Rvalue::Use(Operand::Copy(place))),
            );
            block.spans.insert(i, span);
            block.nodes.insert(i, node);
            i += 2;
        }
    }
}

/// The MIR of `owner` as a runner takes it, compiled for `target` (`comptime.target.1`): each
/// `if const` on the target decided, its branch not taken left out (its blocks emptied, never
/// reached), and its drops elaborated ([`crate::elaborate`]) for whatever its type parameters
/// are, so one body serves every instance. [`mir`] keeps both branches, so both are checked.
#[salsa::tracked(returns(ref))]
pub fn mir_for<'db>(
    db: &'db dyn Db,
    owner: Owner<'db>,
    target: moddil_syntax::target::Target,
) -> Option<Body> {
    let mut body = mir(db, owner).clone()?;
    let items = moddil_sema::item_tree(db, owner.program(db));
    decide_targets(&mut body, &target);
    // Without what a branch for another target raised.
    body.fails = body.raised(items);
    let mut solver = Solver::new(items, &[]);
    crate::elaborate::elaborate(items, &mut body, &mut |t| solver.needs_drop(t), false);
    crate::reuse::reuse(items, &mut body, &mut || {
        *moddil_sema::installs_alloc(db, owner.program(db))
    });
    crate::validate::debug_validate(db, owner.program(db), &body, crate::Phase::ForTarget);
    Some(body)
}

/// Decides `body`'s `if const` conditions for `target`, and empties the blocks no longer reached.
pub(crate) fn decide_targets(body: &mut Body, target: &moddil_syntax::target::Target) {
    if body.targets.is_empty() {
        return;
    }
    let holds: Vec<bool> = body.targets.iter().map(|p| p.eval(target)).collect();
    for block in &mut body.blocks {
        if let Terminator::SwitchBool {
            cond: Operand::Const(Const::Target(i)),
            then,
            else_,
        } = block.terminator
        {
            block.terminator = Terminator::Goto(if holds[i as usize] { then } else { else_ });
        }
    }
    empty_unreached(body);
}

/// Empties the blocks of `body` that control no longer reaches: from the entry, and the
/// cleanup blocks unwinding from a reached block runs (those of the scope nodes at its
/// statements and its terminator), so a branch not taken leaves no cleanup code behind (its
/// drops, which may reach C, `ffi.native.1`).
pub(crate) fn empty_unreached(body: &mut Body) {
    let mut seen = vec![false; body.blocks.len()];
    let mut todo: Vec<usize> = vec![0];
    while let Some(b) = todo.pop() {
        if std::mem::replace(&mut seen[b], true) {
            continue;
        }
        let block = &body.blocks[b];
        todo.extend(block.terminator.successors().iter().map(|s| s.index()));
        for &node in block.nodes.iter().chain([&block.terminator_node]) {
            if let Some(c) = body.cleanups.get(node as usize) {
                todo.push(c.index());
            }
        }
    }
    for (b, block) in body.blocks.iter_mut().enumerate() {
        if !seen[b] {
            block.statements.clear();
            block.spans.clear();
            block.nodes.clear();
            block.terminator = Terminator::Unreachable;
        }
    }
}

/// The MIR of `owner` if its own body has no errors, whatever the rest of its program has:
/// for evaluating a tag of the mod its literal is in, whose other code may use the literal's
/// fields before they are found (`comptime.tag.fields.2`).
#[salsa::tracked(returns(ref))]
pub fn mir_of_sound_body<'db>(db: &'db dyn Db, owner: Owner<'db>) -> Option<Body> {
    let file = owner.program(db);
    let base = Owner::new(db, file, owner.item(db).owner());
    let errors = moddil_sema::body(db, base)
        .diagnostics
        .iter()
        .chain(&moddil_sema::infer(db, base).diagnostics)
        .any(|d| d.severity == moddil_sema::Severity::Error);
    if errors {
        return None;
    }
    let mut body = build(db, owner)?;
    let items = moddil_sema::item_tree(db, file);
    body.fails = body.raised(items);
    let mut solver = Solver::new(items, &[]);
    crate::elaborate::elaborate(items, &mut body, &mut |t| solver.needs_drop(t), false);
    Some(body)
}

fn build<'db>(db: &'db dyn Db, owner: Owner<'db>) -> Option<Body> {
    let file = owner.program(db);
    if let Item::Closure(_, _, expr) = owner.item(db) {
        return Some(closure_mir(db, owner, expr));
    }
    let items = moddil_sema::item_tree(db, file);
    let hir = &moddil_sema::body(db, owner).body;
    let types = revealed(db, owner);
    let fx = moddil_sema::effects(db, file);
    // The function's effects, which its callers pass as hidden parameters after the others.
    let needs: Vec<Ty> = match owner.item(db) {
        Item::Fn(i) => fx.fns[i as usize].needs.clone(),
        _ => Vec::new(),
    };
    let (name, ret, src, preds) = match owner.item(db) {
        Item::Fn(i) => {
            let sig = &items.fns[i as usize];
            (
                fn_name(items, i),
                moddil_sema::reveal(db, file, &sig.ret),
                sig.src,
                sig.generics.preds.as_slice(),
            )
        }
        Item::Test(i) | Item::Closure(i, true, _) => (
            format!("{:?}", items.tests[i as usize].name),
            Ty::Unit,
            Src::File(items.tests[i as usize].file),
            &[][..],
        ),
        Item::Closure(..) => unreachable!("built by `closure_mir`"),
    };
    // In a destructor, `self` is not dropped again at the end: only its fields are.
    let glue_only = match owner.item(db) {
        Item::Fn(i) => match items.fns[i as usize].container {
            Container::Impl(k) => {
                let drop = items.lang(Lang::Drop);
                drop.is_some()
                    && items.impls[k as usize].trait_ref.as_ref().map(|t| t.trait_) == drop
            }
            _ => false,
        },
        _ => false,
    };
    let track_caller = match owner.item(db) {
        Item::Fn(i) => items.fns[i as usize].track_caller,
        _ => false,
    };
    let mir = Body::new(name, src, track_caller, ret, hir.params.len() + needs.len());
    let mut b = Builder::new(db, owner, hir, types, preds, mir);
    b.glue_only = glue_only.then_some(Local(1));
    for &p in &hir.params {
        b.local(p);
        b.params.push(hir.locals[p].range);
    }
    // The handlers of the function's effects, each named as its signature names it, if it does.
    for (n, t) in needs.iter().enumerate() {
        let named = match owner.item(db) {
            Item::Fn(i) => hir
                .effect_locals
                .iter()
                .find(|&&(_, k)| items.fns[i as usize].effects.get(k).map(|e| &e.ty) == Some(t)),
            _ => None,
        };
        let name = named.map(|&(l, _)| hir.locals[l].name.clone());
        let local = b.cfg.new_local(Ty::reference(false, t.clone()), name);
        if let Some(&(l, _)) = named {
            b.locals[idx(l)] = Some(local);
        }
        b.evidence.insert(n, Place::local(local));
    }
    for &(local, pat) in &hir.param_pats {
        let place = Place::local(b.local(local));
        let fail = b.cfg.new_block();
        b.match_pat(pat, &place, fail);
    }
    // Contracts (`contract.1`): the preconditions, its trait's method's before its own
    // (`contract.trait.1`), then the values `old(e)` keeps.
    b.trait_requires();
    for &e in &hir.requires {
        b.contract(e, TrapClass::Precondition);
    }
    for &(local, e) in &hir.olds {
        let l = b.local(local);
        b.keep_old(l, e);
    }
    b.trait_olds();
    // The escape slot, `None` until a closure `escape`s (`expr.escape.1`). It is not dropped
    // with the scopes: unwinding reads it last.
    if let Some(slot) = hir.escape {
        let l = b.local(slot);
        b.wrap(l, Lang::Option, 0, Vec::new());
        b.cfg.set_escape(l);
    }
    // What is checked where the function returns, past everything its body holds.
    if b.checks_on_return() {
        b.scopes.push(ScopeItem::Ensures);
        b.cfg.node = b.scopes.node();
    }
    if !b.own_lent().is_empty() {
        b.scopes.push(ScopeItem::Invariants);
        b.cfg.node = b.scopes.node();
    }
    if let Some(root) = hir.root {
        if let Item::Test(_) = owner.item(db) {
            // A test's value is observed, not returned.
            let t = b.temp(types.expr(root));
            b.eval_into(t, root);
            b.cfg
                .assign(Local::RETURN, Rvalue::Use(Operand::Const(Const::Unit)));
        } else {
            b.eval_into(Local::RETURN, root);
        }
    }
    b.leave_scopes(0);
    b.cfg.terminate(Terminator::Return);
    b.cleanups();
    Some(b.cfg.finish())
}

/// Whether a function of `program` has an opaque result type (`type.impl.ret.1`).
#[salsa::tracked]
fn has_opaque(db: &dyn Db, program: moddil_sema::Program) -> bool {
    let items = moddil_sema::item_tree(db, program);
    items.fns.iter().any(|f| matches!(f.ret, Ty::Opaque(_)))
}

/// The types of `owner`'s body (a function's or a test's) as MIR has them, if they are not
/// the types as inferred: with the opaque result types (`type.impl.ret.1`) replaced by their
/// functions' hidden types, if the program has any, and without units.
#[salsa::tracked(returns(ref))]
fn revealed_types<'db>(db: &'db dyn Db, owner: Owner<'db>) -> Option<Inference> {
    let program = owner.program(db);
    let types = moddil_sema::infer(db, owner);
    let opaque = *has_opaque(db, program);
    // Units are erased (`unit.erase.1`): MIR's types have none.
    let units = types.has_units();
    (opaque || units).then(|| {
        types.map_types(&mut |t| {
            let t = if opaque {
                moddil_sema::reveal(db, program, t)
            } else {
                t.clone()
            };
            t.erase_units()
        })
    })
}

/// The types of `owner`'s body as MIR has them ([`revealed_types`]).
fn revealed<'db>(db: &'db dyn Db, owner: Owner<'db>) -> &'db Inference {
    match revealed_types(db, owner) {
        Some(types) => types,
        None => moddil_sema::infer(db, owner),
    }
}

/// The MIR of the closure at expression `expr` of `owner`'s function's or test's body: its
/// captures and its arguments are its two parameters, both tuples.
fn closure_mir<'db>(db: &'db dyn Db, owner: Owner<'db>, expr: u32) -> Body {
    let program = owner.program(db);
    let base = Owner::new(db, program, owner.item(db).owner());
    let items = moddil_sema::item_tree(db, program);
    let hir = &moddil_sema::body(db, base).body;
    let types = revealed(db, base);
    let e = ExprId::from_raw(la_arena::RawIdx::from_u32(expr));
    // A `const { }` block computed when compiling (`comptime.block.2`): a body of no
    // parameters giving its value.
    if let hir::ExprKind::ConstBlock(inner) = hir.exprs[e].kind {
        let (src, name) = match base.item(db) {
            Item::Fn(i) => (items.fns[i as usize].src, fn_name(items, i)),
            Item::Test(i) => (
                Src::File(items.tests[i as usize].file),
                format!("{:?}", items.tests[i as usize].name),
            ),
            Item::Closure(..) => unreachable!("an owner is a function or test"),
        };
        let ret = types.expr(inner);
        let mir = Body::new(format!("{name}::{{const}}"), src, false, ret, 0);
        // In a generic function, the block may rely on its bounds (`T: Default`).
        let preds = match base.item(db) {
            Item::Fn(i) => items.fns[i as usize].generics.preds.as_slice(),
            _ => &[],
        };
        let mut b = Builder::new(db, owner, hir, types, preds, mir);
        b.eval_into(Local::RETURN, inner);
        b.leave_scopes(0);
        b.cfg.terminate(Terminator::Return);
        b.cleanups();
        return b.cfg.finish();
    }
    let Ty::Closure(c) = types.expr(e) else {
        unreachable!("a closure's type")
    };
    let hir::ExprKind::Closure { params, body, .. } = &hir.exprs[e].kind else {
        unreachable!("a closure expression")
    };
    let (src, preds, name) = match base.item(db) {
        Item::Fn(i) => {
            let sig = &items.fns[i as usize];
            (sig.src, sig.generics.preds.as_slice(), fn_name(items, i))
        }
        Item::Test(i) => (
            Src::File(items.tests[i as usize].file),
            &[][..],
            format!("{:?}", items.tests[i as usize].name),
        ),
        Item::Closure(..) => unreachable!("an owner is a function or test"),
    };
    let mir = Body::new(format!("{name}::{{closure}}"), src, false, c.ret.clone(), 2);
    let mut b = Builder::new(db, owner, hir, types, preds, mir);
    b.in_closure = true;
    let env = b.cfg.new_local(
        Ty::tuple(c.captures.to_vec()),
        Some("{captures}".to_string()),
    );
    let args = b.cfg.new_local(
        Ty::tuple(c.params.to_vec()),
        Some("{arguments}".to_string()),
    );
    // A closure that moves a capture out is called once, by value: the captures are its
    // own, and it drops those it leaves.
    if c.kind == moddil_sema::ClosureKind::FnOnce {
        b.scopes.push(ScopeItem::Local(env));
    }
    for (k, cap) in types.captures(e).iter().enumerate() {
        let field = Place::local(env).field(k as u32);
        match *cap {
            moddil_sema::Capture::Local(l, moddil_sema::CaptureMode::Move) => {
                b.captured.insert(l, field);
            }
            moddil_sema::Capture::Local(l, _) => {
                b.captured.insert(l, field.deref());
            }
            moddil_sema::Capture::Evidence(moddil_sema::Evidence::Param(i)) => {
                b.evidence.insert(i, field);
            }
            moddil_sema::Capture::Evidence(moddil_sema::Evidence::Install(w, k)) => {
                b.installed.insert((w, k), field);
            }
        }
    }
    for (i, (pat, _)) in params.iter().enumerate() {
        let place = Place::local(args).field(i as u32);
        let fail = b.cfg.new_block();
        b.match_pat(*pat, &place, fail);
    }
    b.eval_into(Local::RETURN, *body);
    b.leave_scopes(0);
    b.cfg.terminate(Terminator::Return);
    b.cleanups();
    b.cfg.finish()
}

fn idx<T>(id: la_arena::Idx<T>) -> usize {
    id.into_raw().into_u32() as usize
}

struct Builder<'a> {
    /// The function or test whose body this is, or is in.
    base: Item,
    hir: &'a hir::Body,
    types: &'a Inference,
    items: &'a ItemTree,
    /// For questions about types: which are `Copy`, which need dropping.
    solver: Solver<'a>,
    /// In a destructor: its `self`, of which only the fields are dropped.
    glue_only: Option<Local>,
    cfg: Cfg,
    scopes: Scopes,
    /// The MIR local of each HIR local, once declared.
    locals: Vec<Option<Local>>,
    /// While an `assert`'s condition is built: for each of its parts, the locals holding its
    /// value and whether it was evaluated.
    recording: HashMap<ExprId, (Local, Local)>,
    /// The parts of the `assert` being built whose values were moved away (to a call that takes
    /// them, say), so a failure cannot show them: their locals are empty then.
    moved_parts: HashSet<ExprId>,
    /// The parts of the `assert` being built that are borrowed where they live, not computed
    /// into a local of their own (a method's receiver): the place a failure shows.
    parts_in_place: HashMap<ExprId, (Place, Vec<(usize, bool)>)>,
    /// The comparison chain being built.
    compare_expr: ExprId,
    /// Where an error raised now goes, innermost last.
    targets: Vec<Target>,
    /// For a call marked with `?` or `?!`: what happens to its error.
    on_error: HashMap<ExprId, OnError>,
    /// Where each parameter a function's source names is, in order: the locals from `_1`.
    params: Vec<TextRange>,
    /// While a pattern is tested with [`Builder::match_pat`]: what to do once it matches.
    binds: Vec<patterns::Bound>,
    /// Every function's effects and errors.
    fx: &'a moddil_sema::Effects,
    /// Where the function's own handlers are, by their index in its needs: its hidden
    /// parameters, or, in a closure's body, its captures.
    evidence: HashMap<usize, Place>,
    /// Where the handlers each `with` installs are: by the `with` and the handler's index.
    installed: HashMap<(ExprId, usize), Place>,
    /// For a local holding a view a call gave: the refined values that call was lent as less
    /// than they are, which the view may still borrow (`refine.base.3`). They are asked their
    /// predicates when something is written through it.
    lent_on: HashMap<Local, Vec<(Ty, Place)>>,
    /// While an invariant's own check is built: it asks nothing of what it reads.
    asking: bool,
    /// Set for the call built next, if it gives a place that is about to be written or lent
    /// (`index_mut`, `deref_mut`): it is asked nothing itself.
    placing: bool,
    /// What each call was lent that is asked where the call is left by unwinding
    /// ([`ScopeItem::Lent`]).
    lent_asked: Vec<exprs::Asked>,
    /// In a closure's body: where each local of the enclosing body it captures is.
    captured: HashMap<hir::LocalId, Place>,
    /// Whether the body built is a closure's, whose returns check none of its function's
    /// postconditions.
    in_closure: bool,
    /// The database and program, to reveal the type of a trait's method's olds
    /// (`contract.trait.1`).
    db: &'a dyn Db,
    program: moddil_sema::Program,
    /// The values its trait's method's `ensures` name with `old`, kept on entry
    /// (`contract.trait.1`).
    trait_olds: Option<Local>,
    /// The expression being evaluated before its conversion to a `dyn` borrow, which is not
    /// converted again.
    uncoerced: Option<ExprId>,
    /// The expression being evaluated for its unit conversion (`unit.conv.1`), which it is not.
    unconverted: Option<ExprId>,
    /// For each `#[selectable]` function a `select` here waits on: the types of its two parts,
    /// the closures that give its receiver and do the rest (`task.select.4`).
    selectables: HashMap<u32, (Ty, Ty)>,
    /// The locals of an `impl Trait` result type (`type.impl.ret.1`) whose hidden type is `Copy`
    /// where no bound says so: they are moved, as the bounds allow, not copied.
    opaque_moves: HashSet<hir::LocalId>,
}

impl<'a> Builder<'a> {
    /// A builder of `body`, which has its return local and arguments, from `owner`'s `hir` and
    /// `types`, with bounds `preds` in scope.
    fn new(
        db: &'a dyn Db,
        owner: Owner<'a>,
        hir: &'a hir::Body,
        types: &'a Inference,
        preds: &'a [moddil_sema::Pred],
        body: Body,
    ) -> Builder<'a> {
        let program = owner.program(db);
        let items = moddil_sema::item_tree(db, program);
        let opaque_moves = opaque_moves(db, owner, hir, types, preds);
        Builder {
            opaque_moves,
            base: owner.item(db).owner(),
            hir,
            types,
            items,
            solver: Solver::new(items, preds),
            glue_only: None,
            cfg: Cfg::new(body),
            scopes: Scopes::new(),
            locals: vec![None; hir.locals.len()],
            recording: HashMap::new(),
            moved_parts: HashSet::new(),
            parts_in_place: HashMap::new(),
            compare_expr: ExprId::from_raw(la_arena::RawIdx::from_u32(0)),
            targets: vec![Target::Out],
            on_error: HashMap::new(),
            selectables: selectables(db, program, hir, types),
            params: Vec::new(),
            binds: Vec::new(),
            fx: moddil_sema::effects(db, program),
            evidence: HashMap::new(),
            installed: HashMap::new(),
            uncoerced: None,
            unconverted: None,
            lent_on: HashMap::new(),
            placing: false,
            asking: false,
            lent_asked: Vec::new(),
            captured: HashMap::new(),
            in_closure: false,
            db,
            program,
            trait_olds: None,
        }
    }
}

/// The locals of `hir` whose type, as written, holds an `impl Trait` result (`type.impl.ret.1`)
/// and is not `Copy`, though its hidden type, which `types` reveals, is: a caller may use a value
/// of one only as its bounds say, so it is moved.
fn opaque_moves(
    db: &dyn Db,
    owner: Owner<'_>,
    hir: &hir::Body,
    types: &Inference,
    preds: &[moddil_sema::Pred],
) -> HashSet<hir::LocalId> {
    let program = owner.program(db);
    let items = moddil_sema::item_tree(db, program);
    if !items.fns.iter().any(|f| matches!(f.ret, Ty::Opaque(_))) {
        return HashSet::new();
    }
    let base = Owner::new(db, program, owner.item(db).owner());
    let written = moddil_sema::infer(db, base);
    let mut solver = Solver::new(items, preds);
    hir.locals
        .iter()
        .map(|(l, _)| l)
        .filter(|&l| {
            let w = written.local(l);
            w.any(&|t| matches!(t, Ty::Opaque(_)))
                && !solver.is_copy(&w)
                && solver.is_copy(&types.local(l))
        })
        .collect()
}

/// The parts of each `#[selectable]` function the `select`s of `hir` wait on.
fn selectables(
    db: &dyn Db,
    program: moddil_sema::Program,
    hir: &hir::Body,
    types: &Inference,
) -> HashMap<u32, (Ty, Ty)> {
    let items = moddil_sema::item_tree(db, program);
    let mut out = HashMap::new();
    for (_, x) in hir.exprs.iter() {
        let hir::ExprKind::Select(arms) = &x.kind else {
            continue;
        };
        for arm in arms {
            let call = match hir.exprs[arm.op].kind {
                hir::ExprKind::Question(c) => c,
                _ => arm.op,
            };
            let Some(f) = types.callee(call).map(Callee::func) else {
                continue;
            };
            if !items.fns[f as usize].selectable || out.contains_key(&f) {
                continue;
            }
            let o = Owner::new(db, program, Item::Fn(f));
            if let Some(p) = moddil_sema::body(db, o).body.select {
                let inf = moddil_sema::infer(db, o);
                out.insert(f, (inf.expr(p.chan), inf.expr(p.done)));
            }
        }
    }
    out
}

impl Builder<'_> {
    /// The `dyn` borrow type `e`'s value is converted to, if it is.
    fn coercion(&self, e: ExprId) -> Option<Ty> {
        if self.uncoerced == Some(e) {
            return None;
        }
        self.types.dyn_coercion(e).cloned()
    }

    /// The type of the value `e` gives where it is used: its own, or the `dyn` borrow it is
    /// converted to.
    fn value_ty(&self, e: ExprId) -> Ty {
        if self.uncoerced != Some(e)
            && let Some((_, to)) = self.types.deref_coercion(e)
        {
            return to.clone();
        }
        self.coercion(e).unwrap_or_else(|| self.types.expr(e))
    }
}

impl Builder<'_> {
    /// A new temporary of type `ty`, dropped at the end of its statement if it needs it.
    fn temp(&mut self, ty: Ty) -> Local {
        let drop = self.needs_drop(&ty);
        let t = self.cfg.new_local(ty, None);
        if drop {
            self.scopes.push(ScopeItem::Temp(t));
            self.cfg.node = self.scopes.node();
        }
        t
    }

    fn needs_drop(&mut self, ty: &Ty) -> bool {
        self.solver.needs_drop(ty)
    }

    /// Drops the value at `place`, if its type may need it.
    fn drop_place(&mut self, place: Place, ty: &Ty, glue_only: bool) {
        if !self.needs_drop(ty) {
            return;
        }
        let next = self.cfg.new_block();
        self.cfg.terminate_into(
            Terminator::Drop {
                place,
                target: next,
                glue_only,
            },
            next,
        );
    }

    /// Drops the temporaries made since the innermost scope had `mark` items: at the end of a
    /// statement.
    fn drop_temps(&mut self, mark: usize) {
        let temps = self.scopes.take_temps(mark);
        self.cfg.node = self.scopes.node();
        for t in temps {
            let ty = self.cfg.local_ty(t);
            self.drop_place(Place::local(t), &ty, false);
        }
    }

    /// The MIR local of HIR local `l`, declared on first use in the innermost scope.
    fn local(&mut self, l: hir::LocalId) -> Local {
        if let Some(local) = self.locals[idx(l)] {
            return local;
        }
        let ty = self.types.local(l);
        let decl = &self.hir.locals[l];
        let local = self.cfg.new_binding(ty, decl.name.clone(), decl.range);
        self.locals[idx(l)] = Some(local);
        self.scopes.push(ScopeItem::Local(local));
        self.cfg.node = self.scopes.node();
        local
    }

    /// Emits the code for leaving every scope deeper than `depth` normally.
    fn leave_scopes(&mut self, depth: usize) {
        self.leave_scopes_as(depth, false);
    }

    /// Emits the code for leaving every scope deeper than `depth`: runs their `defer` blocks
    /// (and, if they are left with an error, their `errdefer` blocks), drops their values and
    /// ends their locals' storage, in the order [`Scopes::unwind`] gives.
    fn leave_scopes_as(&mut self, depth: usize, error: bool) {
        for item in self.scopes.unwind(depth) {
            match item {
                ScopeItem::Local(l) => {
                    let ty = self.cfg.local_ty(l);
                    let glue = self.glue_only == Some(l);
                    // Past the body's end there is no source: a parameter is dropped at its
                    // own name.
                    let at = match self.params.get(l.index().wrapping_sub(1)) {
                        Some(&param) if self.cfg.span() == TextRange::default() => param,
                        _ => self.cfg.span(),
                    };
                    let outer = self.cfg.set_span(at);
                    self.drop_place(Place::local(l), &ty, glue);
                    self.cfg.set_span(outer);
                    self.cfg.push(Statement::StorageDead(l));
                }
                ScopeItem::Temp(t) => {
                    let ty = self.cfg.local_ty(t);
                    self.drop_place(Place::local(t), &ty, false);
                }
                ScopeItem::Defer(body) => self.run_defer(body),
                ScopeItem::ErrDefer(body) if error => self.run_errdefer(body),
                // (A call that returned or failed asked what it was lent where it did.)
                ScopeItem::ErrDefer(_) | ScopeItem::Lent(_) => {}
                // Leaving with an error checks none (`contract.ensures.1`).
                ScopeItem::Ensures if error => {}
                ScopeItem::Ensures => self.ensures(),
                ScopeItem::Invariants => self.own_invariants(),
                ScopeItem::AllocPop => self.alloc_pop(),
                ScopeItem::LoggerPop => self.pop_prelude("__logger_pop"),
                ScopeItem::TracerPop => self.pop_prelude("__tracer_pop"),
                ScopeItem::MeterPop => self.pop_prelude("__meter_pop"),
                ScopeItem::CatchEnd => self.pop_prelude("__catch_end"),
            }
        }
    }

    fn ty(&self, e: ExprId) -> Ty {
        self.types.expr(e)
    }

    /// Pops the innermost allocator off the task's allocator stack (`alloc.with.1`).
    fn alloc_pop(&mut self) {
        self.pop_prelude("__alloc_pop");
    }

    /// Calls the prelude's intrinsic `name`, which takes nothing: a stack's push or pop.
    pub(super) fn pop_prelude(&mut self, name: &str) {
        let unit = self.temp(Ty::Unit);
        let callee = Callee::Fn {
            func: self.prelude_fn(name),
            args: Vec::new(),
        };
        self.call_into(
            None,
            callee,
            Place::local(unit),
            Vec::new(),
            TextRange::default(),
        );
    }

    fn range(&self, e: ExprId) -> TextRange {
        self.hir.exprs[e].range
    }

    fn is_copy(&mut self, ty: &Ty) -> bool {
        self.solver.is_copy(ty)
    }

    /// If `ty` is a struct with invariants, traps unless they hold of the value at `place`
    /// (`contract.invariant.1`): its derived `__Invariant::__holds`.
    pub(super) fn invariant(&mut self, place: Place, ty: &Ty, range: TextRange) {
        let Some(tr) = self.items.lang_ref(Lang::Invariant) else {
            return;
        };
        if !self.has_invariant(ty) {
            return;
        }
        let Some(func) = self.items.traits[tr.trait_ as usize]
            .methods
            .first()
            .copied()
        else {
            return;
        };
        let r = self.temp(Ty::reference(false, ty.clone()));
        self.cfg.assign(r, Rvalue::Ref(false, place));
        let ok = self.temp(Ty::Bool);
        self.call_into(
            None,
            Callee::Trait {
                func,
                args: vec![ty.clone()],
            },
            Place::local(ok),
            vec![Operand::Move(Place::local(r))],
            range,
        );
        self.cfg.push(Statement::Assert {
            cond: Operand::Copy(Place::local(ok)),
            expected: true,
            trap: TrapClass::Invariant,
            range,
            parts: Vec::new(),
        });
    }

    /// `Clone::clone`, if `ty` implements `Clone` (and is not `Copy`, which needs none).
    pub(super) fn clone_fn(&mut self, ty: &Ty) -> Option<u32> {
        if self.is_copy(ty) {
            return None;
        }
        let tr = self.items.lang_ref(Lang::Clone)?;
        if self.solver.implements(ty, &tr) == moddil_sema::Answer::No {
            return None;
        }
        self.items.traits[tr.trait_ as usize]
            .methods
            .iter()
            .copied()
            .find(|&m| self.items.fns[m as usize].name == "clone")
    }

    /// `old(e)`'s value on entry (`contract.old.1`) into `dest`: a copy of `e`, or, for a value
    /// that is `Clone` but not `Copy`, its clone, so `e` itself is left as it is.
    fn keep_old(&mut self, dest: Local, e: ExprId) {
        let t = self.ty(e);
        let clone = self.items.lang(Lang::Clone).and_then(|tr| {
            self.items.traits[tr as usize]
                .methods
                .iter()
                .copied()
                .find(|&m| self.items.fns[m as usize].name == "clone")
        });
        let Some(func) = clone.filter(|_| !self.is_copy(&t)) else {
            self.eval_into(dest, e);
            return;
        };
        let place = self.place(e);
        let r = self.temp(Ty::reference(false, t.clone()));
        self.cfg.assign(r, Rvalue::Ref(false, place));
        let callee = Callee::Trait {
            func,
            args: vec![t],
        };
        let range = self.range(e);
        self.call_into(
            None,
            callee,
            Place::local(dest),
            vec![Operand::Move(Place::local(r))],
            range,
        );
    }
}

/// How function `func` is named in printed MIR: `add`, `PartialEq::eq`, `Point::new`.
fn fn_name(items: &ItemTree, func: u32) -> String {
    let sig = &items.fns[func as usize];
    match sig.container {
        Container::Free => sig.name.clone(),
        Container::Trait(t) => format!("{}::{}", items.traits[t as usize].name, sig.name),
        Container::Impl(i) => {
            let imp = &items.impls[i as usize];
            match &imp.trait_ref {
                Some(t) => format!("<{:?} as {}>::{}", imp.self_ty, t.name, sig.name),
                None => format!("{:?}::{}", imp.self_ty, sig.name),
            }
        }
    }
}

impl Builder<'_> {
    /// Traps with `trap` unless condition `e` holds.
    fn contract(&mut self, e: ExprId, trap: TrapClass) {
        let ok = self.temp(Ty::Bool);
        self.eval_into(ok, e);
        let range = self.range(e);
        self.cfg.push(Statement::Assert {
            cond: Operand::Copy(Place::local(ok)),
            expected: true,
            trap,
            range,
            parts: Vec::new(),
        });
    }

    /// Whether `ty` is a struct with invariants (`contract.invariant.1`).
    pub(super) fn has_invariant(&mut self, ty: &Ty) -> bool {
        let Some(tr) = self.items.lang_ref(Lang::Invariant) else {
            return false;
        };
        matches!(ty, Ty::Adt(..))
            && matches!(self.solver.implements(ty, &tr), moddil_sema::Answer::Yes(_))
    }

    /// The function built, if it is one of a struct's own impls that may leave the struct's
    /// invariants broken while it runs: not a closure's body, nor the invariants' own check.
    fn own_fn(&self) -> Option<u32> {
        match self.base {
            Item::Fn(f) if !self.in_closure && self.items.fns[f as usize].name != "__holds" => {
                Some(f)
            }
            _ => None,
        }
    }

    /// What a function of a struct's own impls was lent of that struct by `&mut`, a struct
    /// with invariants: each such parameter's place and type, `self` among them. They are
    /// checked however the function is left ([`ScopeItem::Invariants`]).
    fn own_lent(&mut self) -> Vec<(Place, Ty)> {
        if self.own_fn().is_none() {
            return Vec::new();
        }
        let mut lent = Vec::new();
        for p in self.hir.params.clone() {
            let l = self.local(p);
            let Ty::Ref(true, t) = self.cfg.local_ty(l) else {
                continue;
            };
            if matches!(&*t, Ty::Adt(a, ..) if self.own_method_of(*a)) && self.has_invariant(&t) {
                lent.push((Place::local(l).deref(), (*t).clone()));
            }
        }
        lent
    }

    /// Checks the invariants of what the function was lent ([`Builder::own_lent`]), at its
    /// name.
    fn own_invariants(&mut self) {
        let Some(f) = self.own_fn() else { return };
        let range = self.items.fns[f as usize].name_range;
        for (place, ty) in self.own_lent() {
            self.invariant(place, &ty, range);
        }
    }

    /// Whether `ty` is the struct whose own impl's function is being built, one with
    /// invariants that the function may break while it runs.
    fn own_struct(&mut self, ty: &Ty) -> bool {
        self.own_fn().is_some()
            && matches!(ty, Ty::Adt(a, ..) if self.own_method_of(*a))
            && self.has_invariant(ty)
    }

    /// The value at `place`, of type `ty`, is about to be moved or copied whole. In a
    /// function of its own impls a struct may be changed in place with its invariants
    /// broken, but it is handed on holding them (`contract.invariant.1`): returned, itself
    /// or in another value, failed with, given to a call, a collection or a closure.
    pub(super) fn handed_on(&mut self, place: &Place, ty: &Ty) {
        if self.asking || !self.own_struct(ty) {
            return;
        }
        let range = self.cfg.span();
        self.asking = true;
        self.invariant(place.clone(), ty, range);
        self.asking = false;
    }

    /// A call of `callee` with `args` is about to be made in a function of a struct's own
    /// impls: each borrow of such a struct given to a function that is not of its impls is
    /// of one whose invariants hold, as that function takes it to be
    /// (`contract.invariant.1`).
    pub(super) fn lent_whole(&mut self, callee: &Callee, args: &[Operand], range: TextRange) {
        if self.asking || self.own_fn().is_none() {
            return;
        }
        for arg in args {
            let (Operand::Copy(p) | Operand::Move(p)) = arg else {
                continue;
            };
            if !p.projection.is_empty() {
                continue;
            }
            // The borrows given: the argument, or the fields of the tuple a closure's call
            // gives its arguments as.
            let given: Vec<(Place, Ty)> = match self.cfg.local_ty(p.local) {
                Ty::Ref(_, to) => vec![(Place::local(p.local).deref(), (*to).clone())],
                Ty::Tuple(ts) => (ts.iter().enumerate())
                    .filter_map(|(i, t)| match t {
                        Ty::Ref(_, to) => Some((
                            Place::local(p.local).field(i as u32).deref(),
                            (**to).clone(),
                        )),
                        _ => None,
                    })
                    .collect(),
                _ => continue,
            };
            for (place, to) in given {
                self.lent_one(callee, place, &to, range);
            }
        }
    }

    /// [`Builder::lent_whole`] of one borrow given, of the `to` at `place`.
    fn lent_one(&mut self, callee: &Callee, place: Place, to: &Ty, range: TextRange) {
        if !self.own_struct(to) {
            return;
        }
        let own = match callee {
            Callee::Trait { args, .. } => args.first() == Some(to),
            other => match self.items.fns[other.func() as usize].container {
                Container::Impl(k) => self.items.impls[k as usize].self_ty.adt() == to.adt(),
                _ => false,
            },
        };
        if own {
            return;
        }
        self.asking = true;
        self.invariant(place, to, range);
        self.asking = false;
    }

    /// Whether returning checks anything ([`Builder::ensures`]): the function has an
    /// `ensures`, or its trait's method has one.
    fn checks_on_return(&mut self) -> bool {
        if self.in_closure {
            return false;
        }
        !self.hir.ensures.is_empty()
            || (self.trait_contracts()).is_some_and(|(fns, _)| fns.ensures.is_some())
    }

    /// Where the function returns ([`ScopeItem::Ensures`]): the postconditions, with `result`
    /// holding the value returned.
    fn ensures(&mut self) {
        if self.in_closure {
            return;
        }
        self.trait_ensures();
        if self.hir.ensures.is_empty() {
            return;
        }
        let result = self.hir.result.map(|r| self.local(r));
        if let Some(r) = result {
            self.cfg
                .assign(r, Rvalue::Use(Operand::Move(Place::local(Local::RETURN))));
        }
        for e in self.hir.ensures.clone() {
            self.contract(e, TrapClass::Postcondition);
        }
        if let Some(r) = result {
            self.cfg
                .assign(Local::RETURN, Rvalue::Use(Operand::Move(Place::local(r))));
        }
    }
}

impl Builder<'_> {
    /// For a method of an impl of a trait whose method has contracts (`contract.trait.1`):
    /// their hidden functions, and the type arguments to call them with (the impl's type, the
    /// trait's arguments, the method's own).
    fn trait_contracts(&self) -> Option<(moddil_sema::ContractFns, Vec<Ty>)> {
        let Item::Fn(f) = self.base else { return None };
        let sig = &self.items.fns[f as usize];
        let Container::Impl(k) = sig.container else {
            return None;
        };
        let imp = &self.items.impls[k as usize];
        let tr = imp.trait_ref.as_ref()?;
        let decl = self.items.traits[tr.trait_ as usize]
            .methods
            .iter()
            .copied()
            .find(|&m| self.items.fns[m as usize].name == sig.name)?;
        let fns = self.items.fns[decl as usize].contract_fns.clone()?;
        let mut args = vec![imp.self_ty.clone()];
        args.extend(tr.args.iter().cloned());
        let parent = sig.generics.parent as usize;
        for (i, p) in sig.generics.params.iter().enumerate().skip(parent) {
            args.push(Ty::Param(i as u32, p.name.as_str().into()));
        }
        Some((fns, args))
    }

    /// The method's parameters as hidden contract function `func` takes them: a borrow of each
    /// it takes as a borrow, and the others (borrows and scalars) as they are
    /// (`contract.trait.1`).
    fn contract_args(&mut self, func: u32, only: Option<&[usize]>) -> Vec<Operand> {
        let mut out = Vec::new();
        let wanted: Vec<Ty> = self.items.fns[func as usize]
            .params
            .iter()
            .map(|p| p.ty.clone())
            .collect();
        let params: Vec<_> = match only {
            Some(only) => only.iter().map(|&i| self.hir.params[i]).collect(),
            None => self.hir.params.clone(),
        };
        for (p, want) in params.into_iter().zip(wanted) {
            let l = self.local(p);
            match (self.cfg.local_ty(l), want) {
                (t, Ty::Ref(..)) if !matches!(t, Ty::Ref(..)) => {
                    let r = self.temp(Ty::reference(false, t));
                    self.cfg.assign(r, Rvalue::Ref(false, Place::local(l)));
                    out.push(Operand::Move(Place::local(r)));
                }
                _ => out.push(Operand::Copy(Place::local(l))),
            }
        }
        out
    }

    /// On entry: its trait's method's `requires`, broken by the caller (`contract.trait.1`).
    fn trait_requires(&mut self) {
        let Some((fns, targs)) = self.trait_contracts() else {
            return;
        };
        let Item::Fn(f) = self.base else { return };
        let range = self.items.fns[f as usize].name_range;
        let span = self.cfg.set_span(range);
        if let Some(func) = fns.requires {
            let args = self.contract_args(func, None);
            let ok = self.temp(Ty::Bool);
            let callee = Callee::Fn {
                func,
                args: targs.clone(),
            };
            self.call_into(None, callee, Place::local(ok), args, range);
            self.cfg.push(Statement::Assert {
                cond: Operand::Copy(Place::local(ok)),
                expected: true,
                trap: TrapClass::Precondition,
                range,
                parts: Vec::new(),
            });
        }
        self.cfg.set_span(span);
    }

    /// On entry, after every `requires`: the values its trait's method's `ensures` name with
    /// `old` (`contract.trait.1`).
    fn trait_olds(&mut self) {
        let Some((fns, targs)) = self.trait_contracts() else {
            return;
        };
        let Item::Fn(f) = self.base else { return };
        let range = self.items.fns[f as usize].name_range;
        let span = self.cfg.set_span(range);
        if let Some(func) = fns.olds {
            let args = self.contract_args(func, None);
            let ty = moddil_sema::reveal(
                self.db,
                self.program,
                &self.items.fns[func as usize].ret.subst(&targs),
            );
            let olds = self.cfg.new_local(ty, None);
            let callee = Callee::Fn { func, args: targs };
            self.call_into(None, callee, Place::local(olds), args, range);
            self.trait_olds = Some(olds);
        }
        self.cfg.set_span(span);
    }

    /// On return: its trait's method's `ensures`, given the result and the olds
    /// (`contract.trait.1`).
    fn trait_ensures(&mut self) {
        let Some((fns, targs)) = self.trait_contracts() else {
            return;
        };
        let Some(func) = fns.ensures else { return };
        let Item::Fn(f) = self.base else { return };
        let range = self.items.fns[f as usize].name_range;
        let span = self.cfg.set_span(range);
        let mut args = self.contract_args(func, Some(&fns.ensures_params));
        let n = fns.ensures_params.len();
        match (
            self.cfg.local_ty(Local::RETURN),
            self.items.fns[func as usize].params[n].ty.clone(),
        ) {
            (t, Ty::Ref(..)) if !matches!(t, Ty::Ref(..)) => {
                let r = self.temp(Ty::reference(false, t));
                self.cfg
                    .assign(r, Rvalue::Ref(false, Place::local(Local::RETURN)));
                args.push(Operand::Move(Place::local(r)));
            }
            _ => args.push(Operand::Copy(Place::local(Local::RETURN))),
        }
        if let Some(olds) = self.trait_olds {
            args.push(Operand::Copy(Place::local(olds)));
        }
        let done = self.temp(Ty::Unit);
        let callee = Callee::Fn { func, args: targs };
        self.call_into(None, callee, Place::local(done), args, range);
        self.cfg.set_span(span);
    }

    /// Whether a closure has `escape`d to this function: its escape slot `slot` is `Some`
    /// (`expr.escape.1`).
    fn escaped(&mut self, slot: Local) -> Local {
        let d = self.temp(Ty::Int);
        self.cfg.assign(d, Rvalue::Discriminant(Place::local(slot)));
        let escaped = self.temp(Ty::Bool);
        self.cfg.assign(
            escaped,
            Rvalue::Binary(
                BinOp::Eq,
                Operand::Copy(Place::local(d)),
                Operand::Const(Const::Int(1)),
            ),
        );
        escaped
    }

    /// The cleanup blocks (`task.cancel.1`): for each scope node, a block that undoes its item
    /// (drops a local or temporary, runs a `defer` or `errdefer`) and goes on to its parent's;
    /// node 0's resumes unwinding in the caller.
    fn cleanups(&mut self) {
        let locals = self.cfg.local_count();
        self.cfg.cleanup = true;
        let resume = self.cfg.new_block();
        self.cfg.continue_in(resume);
        // The last cleanup holds nothing: not what the body's end did.
        self.cfg.node = 0;
        match self.cfg.escape() {
            // A closure `escape`d to this function if its slot is `Some`: it returns the value
            // (`expr.escape.1`); else unwinding goes on in the caller.
            Some(slot) => {
                let escaped = self.escaped(slot);
                let on = self.cfg.new_block();
                self.cfg.branch(Operand::Copy(Place::local(escaped)), on);
                let value = Place::local(slot).downcast(1).field(0);
                self.cfg
                    .assign(Local::RETURN, Rvalue::Use(Operand::Move(value)));
                self.cfg.terminate(Terminator::Return);
                self.cfg.continue_in(on);
                self.cfg.terminate(Terminator::Resume);
            }
            None => self.cfg.terminate(Terminator::Resume),
        }
        let mut blocks = vec![resume];
        // A cleanup's own code may add nodes (a `defer`'s `let`), which get cleanups too.
        let mut n = 1;
        while n < self.scopes.node_count() {
            let (item, parent) = self.scopes.node_at(n);
            let parent = &parent;
            // Unwinding checks no postcondition unless a closure can `escape` to the
            // function: the node's cleanup is its parent's.
            if matches!(item, Some(ScopeItem::Ensures)) && self.cfg.escape().is_none() {
                blocks.push(blocks[*parent as usize]);
                n += 1;
                continue;
            }
            let start = self.cfg.new_block();
            self.cfg.continue_in(start);
            // Unwinding from inside this cleanup (a `defer` joining a cancelled task) leaves it
            // and goes on with the rest: its parent's (`task.cancel.2`).
            self.scopes.set_base(*parent);
            self.cfg.node = *parent;
            match item.expect("an item") {
                // The escape slot is read by the last cleanup, which returns what it holds
                // (`expr.escape.1`): unwinding does not drop it on the way there.
                ScopeItem::Local(l) if self.cfg.escape() == Some(l) => {}
                ScopeItem::Local(l) | ScopeItem::Temp(l) => {
                    let ty = self.cfg.local_ty(l);
                    let glue = self.glue_only == Some(l);
                    self.drop_place(Place::local(l), &ty, glue);
                }
                ScopeItem::Defer(body) => self.run_defer(body),
                // The function a closure `escape`s to returns, not fails: its own `errdefer`s
                // do not run (`expr.escape.1`).
                ScopeItem::ErrDefer(body) => match self.cfg.escape() {
                    Some(slot) => {
                        let escaped = self.escaped(slot);
                        // Escaped: past it; else (`run`) it runs.
                        let run = self.cfg.new_block();
                        self.cfg.branch(Operand::Copy(Place::local(escaped)), run);
                        let join = self.cfg.new_block();
                        self.cfg.terminate_into(Terminator::Goto(join), run);
                        self.run_errdefer(body);
                        self.cfg.terminate(Terminator::Goto(join));
                        self.cfg.continue_in(join);
                    }
                    None => self.run_errdefer(body),
                },
                // The function a closure `escape`d to returns the value in its slot
                // (`expr.escape.1`), and what it ensures is checked of it as of any value it
                // returns. Unwinding for another reason checks nothing.
                ScopeItem::Ensures => {
                    if let Some(slot) = self.cfg.escape() {
                        let escaped = self.escaped(slot);
                        let not = self.cfg.new_block();
                        self.cfg.branch(Operand::Copy(Place::local(escaped)), not);
                        let value = Place::local(slot).downcast(1).field(0);
                        self.cfg
                            .assign(Local::RETURN, Rvalue::Use(Operand::Move(value.clone())));
                        self.ensures();
                        // Back to the slot, which the last cleanup returns.
                        self.cfg.push(Statement::Assign(
                            value,
                            Rvalue::Use(Operand::Move(Place::local(Local::RETURN))),
                        ));
                        let join = self.cfg.new_block();
                        self.cfg.terminate_into(Terminator::Goto(join), not);
                        self.cfg.terminate(Terminator::Goto(join));
                        self.cfg.continue_in(join);
                    }
                }
                ScopeItem::Lent(k) => self.ask_lent(k),
                ScopeItem::Invariants => self.own_invariants(),
                ScopeItem::AllocPop => self.alloc_pop(),
                ScopeItem::LoggerPop => self.pop_prelude("__logger_pop"),
                ScopeItem::TracerPop => self.pop_prelude("__tracer_pop"),
                ScopeItem::MeterPop => self.pop_prelude("__meter_pop"),
                ScopeItem::CatchEnd => self.pop_prelude("__catch_end"),
            }
            self.scopes.end_base();
            // Parents come before their children, so the parent's block is known.
            self.cfg
                .terminate(Terminator::Goto(blocks[*parent as usize]));
            blocks.push(start);
            n += 1;
        }
        self.cfg.set_cleanups(blocks, locals);
    }
}
