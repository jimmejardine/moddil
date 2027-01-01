#![doc = include_str!("../README.md")]

use std::fmt;

use moddil_sema::{Callee, Src, Ty};
use moddil_syntax::TextRange;

mod build;
mod collect;
mod convert;
mod data;
mod effects;
mod elaborate;
mod error;
pub mod events;
mod frame;
mod frozen;
mod glue;
mod helper;
mod inline;
mod instance;
mod intrinsic;
mod joined;
mod lanes;
mod lengths;
mod linear;
mod marks;
mod masks;
mod ownership;
mod pretty;
mod proven;
mod reuse;
mod runtime_op;
mod shim;
mod site;
mod sized;
mod trap;
mod validate;

pub use build::{mir, mir_for, mir_of_sound_body};
pub use collect::{
    AllocSite, CallEdge, CallGraph, Instances, Lowering, Reached, Settled, Way, call_graph,
    collect, collect_above, collect_for, grows, grows_above, observer, observes, reached_c,
    reaches_c, roots, symbol,
};
pub use convert::{convert, exp_text, fixed_text, float_bits, num_code, num_text};
pub use data::DataRef;
pub use effects::Effects;
pub use error::{CompileError, Fault};
pub use frame::Variable;
pub use frozen::{Frozen, FrozenRef, FrozenValue};
pub use helper::Helper;
pub use instance::{Call, Code, FnKind, Instance, Mono, Rebias, Slot, concrete};
pub use intrinsic::{
    AtomicOp, BufOp, Builtin, CharOp, ConvertOp, FfiOp, FloatOp, Handle, IntOp, Intrinsic, LogOp,
    MemOp, PackedOp, Prim, PtrOp, SimdOp, SliceOp, StrOp, TextOp, TileOp, builtin, intrinsic,
};
pub use lanes::{LanePair, Lanewise, tree};
pub use moddil_num::half;
pub use moddil_num::{float_f32, float_f64};
pub use ownership::{borrowck, diagnostics, has_errors};
pub use proven::{Elided, Ensured, Left, Why, verifying};
pub use runtime_op::{AllocOp, CatchOp, GpuOp, OsOp, RuntimeOp, TaskOp, runtime_op};
pub use shim::{Does, OnTrap, Shim};
pub use site::{Site, tables as site_tables};
pub use trap::{TrapClass, reason as trap_reason};
pub use validate::{Phase, Rule, Violation, report, validate, validate_all};

/// For tests: the program of one file, `t.moddil`, of `text`, which checks: the front end and
/// the ownership and borrow checks find nothing wrong with it. It panics with the diagnostics
/// otherwise.
pub fn checked(db: &dyn moddil_sema::Db, text: &str) -> moddil_sema::Program {
    moddil_sema::Program::checked(db, text, diagnostics)
}

/// A local: `_0` is the return value, `_1` to `_n` the arguments, then named locals and
/// temporaries.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Local(pub u32);

/// A basic block.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlockId(pub u32);

impl Local {
    /// The return value.
    pub const RETURN: Local = Local(0);

    /// The local's index.
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

impl BlockId {
    /// The block's index.
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

impl fmt::Debug for Local {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "_{}", self.0)
    }
}

impl fmt::Debug for BlockId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "bb{}", self.0)
    }
}

/// The MIR of one function or test.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Body {
    /// The function's name, or the test's name in quotes.
    pub name: String,
    /// Which source its code is in: a trap in the prelude's or derived code is reported where
    /// the file's code called it.
    pub src: Src,
    /// Whether it is `#[track_caller]`: a trap in it is reported where its caller called it.
    pub track_caller: bool,
    /// Every local; the first is the return value, the next `arg_count` the arguments.
    pub locals: Vec<LocalDecl>,
    /// The lexical scopes its locals are declared in ([`LocalDecl::scope`]), a tree: the
    /// first is the body's own, and each other is inside one before it.
    pub scopes: Vec<Scope>,
    /// How many arguments there are.
    pub arg_count: usize,
    /// The errors the body can fail with: the types of the errors its [`Terminator::Fail`]s
    /// raise, as an error set ([`Ty::errors`]), or `!` for a body that has none, which cannot
    /// fail. (An error a call raises goes to the call's error edge, which raises it again
    /// with a `Fail` if it passes on.)
    pub fails: Ty,
    /// The blocks; `bb0` is the entry.
    pub blocks: Vec<BasicBlock>,
    /// The text of its string literals ([`Const::Str`]).
    pub strs: Vec<String>,
    /// Its `if const` conditions on the target ([`Const::Target`]), which [`mir_for`] decides.
    pub targets: Vec<moddil_syntax::target::Pred>,
    /// For each scope node (what the scopes hold at a point: see [`BasicBlock::nodes`]): the
    /// cleanup block that unwinding from there runs (`task.cancel.1`). Node 0 holds nothing.
    pub cleanups: Vec<BlockId>,
    /// The locals only cleanup code uses (marked when printed): those made while the cleanup
    /// blocks were built.
    pub cleanup_locals: std::ops::Range<usize>,
    /// The locals declared without a value (`let x;`, `stmt.let.uninit.1`), and whether each is
    /// `mut`: one that is not is assigned at most once.
    pub late: Vec<(Local, bool)>,
    /// A function's escape slot, if its closures `escape` (`expr.escape.1`): an `Option` of its
    /// result, `None` on entry. Unwinding that ends in this frame (node 0's cleanup) with it
    /// `Some` returns its value, instead of going on in the caller.
    pub escape: Option<Local>,
    /// The drop flags, once drops are elaborated ([`mir_for`]): each a `bool` local that says
    /// whether the place holds a value to drop, which the body's own statements set and its
    /// branches test. A place without one is dropped where it is known to hold a value.
    pub flags: Vec<(Local, Place)>,
    /// The calls whose callee's body stands in their place (`crate::inline`), in an
    /// instance's body alone: each with the blocks that are its callee's.
    pub inlined: Vec<Inlined>,
}

/// A call of an instance's body whose callee's body was put in its place (`crate::inline`).
/// The call is counted as any other is (`specs/compiler.md`: how deep the calls are), and a
/// trap in the callee's code is reported where the call is, as one in tracked code is: the
/// code put in is tracked code alone, and has the call's source for its own.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Inlined {
    /// The callee's name, for printing.
    pub name: String,
    /// The call's source in the body's own code: of a call in a callee put in, the source of
    /// the call that put that one in.
    pub call: TextRange,
    /// The call it is inside ([`Body::inlined`]), for a call in a callee put in.
    pub parent: Option<u32>,
    /// The blocks made for it, one after the other. The first is where the call begins: it
    /// is counted there, and its arguments given. The last is where it returns: it is taken
    /// off the count there, and its result given. Control enters the others from the first
    /// alone, and leaves them for the rest of the body through the last alone.
    pub blocks: std::ops::Range<u32>,
}

impl Inlined {
    /// The block the call begins in.
    #[must_use]
    pub fn entry(&self) -> usize {
        self.blocks.start as usize
    }

    /// The block it returns in.
    #[must_use]
    pub fn exit(&self) -> usize {
        self.blocks.end as usize - 1
    }
}

impl Body {
    /// Each operand of its statements and terminators, in the order of the blocks.
    pub(crate) fn each_operand(&self, f: &mut dyn FnMut(&Operand)) {
        for block in &self.blocks {
            block.statements.iter().for_each(|s| s.each_operand(f));
            block.terminator.each_operand(f);
        }
    }

    /// Each of its calls: what it calls, the name it is written by, and where.
    pub(crate) fn calls(&self) -> impl Iterator<Item = (&Callee, &str, TextRange)> {
        self.blocks.iter().filter_map(|b| match &b.terminator {
            Terminator::Call {
                callee,
                name,
                range,
                ..
            } => Some((callee, name.as_str(), *range)),
            _ => None,
        })
    }

    /// An empty body of `arg_count` arguments, giving a `ret`: its return local, and nothing
    /// else yet.
    pub(crate) fn new(
        name: String,
        src: Src,
        track_caller: bool,
        ret: Ty,
        arg_count: usize,
    ) -> Body {
        Body {
            name,
            src,
            track_caller,
            locals: vec![LocalDecl::temp(ret)],
            scopes: vec![Scope {
                parent: None,
                span: TextRange::default(),
            }],
            arg_count,
            fails: Ty::Never,
            blocks: Vec::new(),
            strs: Vec::new(),
            targets: Vec::new(),
            cleanups: Vec::new(),
            cleanup_locals: 0..0,
            late: Vec::new(),
            escape: None,
            flags: Vec::new(),
            inlined: Vec::new(),
        }
    }

    /// The error set of the errors the body's [`Terminator::Fail`]s raise ([`Body::fails`]),
    /// from its blocks as they are now: `!` if it has none.
    pub(crate) fn raised(&self, items: &moddil_sema::ItemTree) -> Ty {
        let mut raised = Vec::new();
        for block in &self.blocks {
            if let Terminator::Fail(Operand::Move(p) | Operand::Copy(p)) = &block.terminator {
                let ty = self.place_ty(items, p);
                if !raised.contains(&ty) {
                    raised.push(ty);
                }
            }
        }
        Ty::errors(raised)
    }

    /// For each block, the call put in place that it is of ([`Body::inlined`]), if it is of
    /// one: the innermost.
    #[must_use]
    pub fn inlined_at(&self) -> Vec<Option<u32>> {
        let mut at = vec![None; self.blocks.len()];
        for (k, call) in self.inlined.iter().enumerate() {
            for b in call.blocks.clone() {
                if let Some(of) = at.get_mut(b as usize) {
                    *of = Some(k as u32);
                }
            }
        }
        at
    }

    /// Whether the body can fail: whether a `Fail` of it raises anything ([`Body::fails`]). A
    /// call of one that cannot has no error edge in an instance, and gives no error.
    pub fn can_fail(&self) -> bool {
        self.fails != Ty::Never
    }

    /// For each local, whether its address is taken: whether something other than the
    /// body's own statements may read or write it, through a pointer. That is a local some
    /// `&` or `&mut` borrows (itself or a part of it, not what a borrow it holds points to;
    /// not the borrow a mark's predicate reads through, `crate::marks`),
    /// and one a `select` writes for an arm, which the runtime does while the task waits.
    /// A local of the others is the body's alone between its statements, so a back end may
    /// keep it in a register.
    pub fn address_taken(&self) -> Vec<bool> {
        let mut taken = vec![false; self.locals.len()];
        let mut take = |p: &Place| {
            if let Some(t) = taken.get_mut(p.local.index()) {
                *t = true;
            }
        };
        for (b, block) in self.blocks.iter().enumerate() {
            // A mark's borrow is read through by its predicate alone, which keeps none.
            let mark = self.mark_borrow(b);
            for (k, s) in block.statements.iter().enumerate() {
                if let Statement::Assign(_, Rvalue::Ref(_, p)) = s
                    && !p.is_indirect()
                    && mark != Some(k)
                {
                    take(p);
                }
            }
            if let Terminator::Select { arms, .. } = &block.terminator {
                for arm in arms {
                    [&arm.result, &arm.error, &arm.failed]
                        .into_iter()
                        .chain(&arm.send)
                        .for_each(&mut take);
                }
            }
        }
        taken
    }

    /// For each local, whether it is only ever used whole: its address is not taken
    /// ([`Body::address_taken`]), no place projects into it, it is not dropped, read for a
    /// borrow check or an allocator's taint, or looked into (its discriminant, its length, a
    /// bound), and it is assigned only by a copy or a move, or as a call's result (not a
    /// call's error). A back end may keep such a local as a value of its own kind that has
    /// no parts in memory: a `Simd`'s lanes in vector registers.
    pub fn used_whole(&self) -> Vec<bool> {
        let mut whole: Vec<bool> = self.address_taken().iter().map(|t| !t).collect();
        let mut not = |l: Local| {
            if let Some(w) = whole.get_mut(l.index()) {
                *w = false;
            }
        };
        fn part(p: &Place, not: &mut impl FnMut(Local)) {
            if !p.projection.is_empty() {
                not(p.local);
            }
        }
        fn operand(o: &Operand, not: &mut impl FnMut(Local)) {
            if let Operand::Copy(p) | Operand::Move(p) = o {
                part(p, not);
            }
        }
        for block in &self.blocks {
            for s in &block.statements {
                match s {
                    Statement::Assign(p, r) => {
                        part(p, &mut not);
                        if !matches!(r, Rvalue::Use(_)) {
                            not(p.local);
                        }
                        r.each_operand(&mut |o| operand(o, &mut not));
                        match r {
                            Rvalue::Discriminant(q)
                            | Rvalue::ErrorIs(q, _)
                            | Rvalue::Ref(_, q)
                            | Rvalue::InBounds(_, q)
                            | Rvalue::Len(q)
                            | Rvalue::SpanOk(_, _, q) => not(q.local),
                            _ => {}
                        }
                    }
                    Statement::Assert { cond, parts, .. } => {
                        operand(cond, &mut not);
                        for p in parts {
                            part(&p.value, &mut not);
                        }
                    }
                    Statement::Observe { value, .. }
                    | Statement::Suppressed(value)
                    | Statement::Assume { cond: value, .. } => {
                        operand(value, &mut not);
                    }
                    Statement::Read(p) | Statement::AllocTaint { place: p, .. } => not(p.local),
                    Statement::StorageDead(_)
                    | Statement::Destructure(_)
                    | Statement::Trace { .. } => {}
                }
            }
            match &block.terminator {
                Terminator::SwitchBool { cond, .. } => operand(cond, &mut not),
                Terminator::Fail(o) => operand(o, &mut not),
                Terminator::Call {
                    args,
                    dest,
                    on_error,
                    ..
                } => {
                    for a in args {
                        operand(a, &mut not);
                    }
                    part(dest, &mut not);
                    if let Some((p, _)) = on_error {
                        not(p.local);
                    }
                }
                Terminator::Drop { place, .. } => not(place.local),
                Terminator::Select { arms, .. } => {
                    for arm in arms {
                        operand(&arm.handle, &mut not);
                    }
                }
                _ => {}
            }
        }
        whole
    }

    /// The cleanup block that unwinding from statement `stmt` of `block` (its terminator, if
    /// `stmt` is past the statements) runs.
    pub fn cleanup_at(&self, block: usize, stmt: usize) -> BlockId {
        let b = &self.blocks[block];
        let node = b.nodes.get(stmt).copied().unwrap_or(b.terminator_node);
        self.cleanups[node as usize]
    }
}

/// A local's declaration.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LocalDecl {
    /// Its type.
    pub ty: Ty,
    /// The source name, for a parameter or a `let` binding.
    pub name: Option<String>,
    /// Where it is declared: a binding's name, or what a temporary was made for; empty for
    /// one made by no source.
    pub span: TextRange,
    /// The scope it is declared in ([`Body::scopes`]).
    pub scope: ScopeId,
    /// The allocator of the innermost `with Alloc` block it is declared in, if it is in one
    /// (`alloc.view.1`): it has no value from outside the block but one moved into it.
    pub alloc: Option<Local>,
}

impl LocalDecl {
    /// A temporary of type `ty` that no source declares: in the body's own scope, with no
    /// name and no span.
    #[must_use]
    pub fn temp(ty: Ty) -> LocalDecl {
        LocalDecl {
            ty,
            name: None,
            span: TextRange::default(),
            scope: ScopeId::BODY,
            alloc: None,
        }
    }
}

/// Which argument of a call of the prelude's `scope` is `isolate` (`task.isolate.1`). A call
/// with no error edge gives it `const false`: only an isolated scope fails, with `Trapped`.
pub const SCOPE_ISOLATE: usize = 1;

/// A lexical scope of a body, by its index in [`Body::scopes`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ScopeId(pub u32);

impl ScopeId {
    /// The body's own scope: its parameters', and that of every local no narrower scope
    /// declares.
    pub const BODY: ScopeId = ScopeId(0);

    /// As an index into [`Body::scopes`].
    #[must_use]
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// A lexical scope: a block, an arm or a loop of the source, in which locals are declared. For
/// a debugger: what is in scope at a place in the source is the locals of the scopes around it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Scope {
    /// The scope it is in: one made before it. `None` for the body's own, the first.
    pub parent: Option<ScopeId>,
    /// The source it covers, which is within its parent's.
    pub span: TextRange,
}

/// Statements run in order, then the terminator.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BasicBlock {
    /// The statements.
    pub statements: Vec<Statement>,
    /// The source each statement comes from, for diagnostics.
    pub spans: Vec<TextRange>,
    /// Where control goes next.
    pub terminator: Terminator,
    /// The source the terminator comes from.
    pub terminator_span: TextRange,
    /// For each statement: the scope node at it, which says what unwinding from it cleans up.
    pub nodes: Vec<u32>,
    /// The scope node at the terminator.
    pub terminator_node: u32,
    /// Whether it is cleanup code, run only while unwinding.
    pub cleanup: bool,
}

impl BasicBlock {
    /// Where the call that ends the block is: where a trap in tracked code it calls is
    /// reported, and a precondition it breaks (`attr.track-caller.1`). It is the call's own
    /// source (the `v[i]` of `&v[i]`, the `{v[i]}` of a `fmt"…"`), which may be a part of what
    /// the terminator comes from; a call the compiler wrote has none, and is where that is.
    /// Every runner reports there, so a trap has one place whatever runs the program.
    pub fn call_site(&self) -> TextRange {
        match &self.terminator {
            Terminator::Call { range, .. } if *range != TextRange::default() => *range,
            _ => self.terminator_span,
        }
    }
}

/// A place: a local, or a part of one reached through projections (`_1.0`, `(_2 as Circle).0`).
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Place {
    /// The local.
    pub local: Local,
    /// The projections, outermost first.
    pub projection: Vec<Projection>,
}

/// One step into a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Projection {
    /// Field `n` of a tuple, struct or (after a downcast) variant.
    Field(u32),
    /// The enum viewed as variant `n`; only valid when it holds that variant.
    Downcast(u32),
    /// What the borrow at this place points to.
    Deref,
    /// The element of an array or slice at the index in a local (an `int`, checked to be in
    /// bounds before).
    Index(Local),
    /// The part of an array or slice from the index in the first local up to, not including,
    /// the one in the second (checked before, `expr.slice.1`): a `[T]`.
    Subslice(Local, Local),
}

impl Place {
    /// The element of this array or slice at the index in `i`.
    #[must_use]
    pub fn index(&self, i: Local) -> Place {
        let mut p = self.clone();
        p.projection.push(Projection::Index(i));
        p
    }

    /// The part of this array or slice from the index in `from` up to the one in `to`.
    #[must_use]
    pub fn subslice(&self, from: Local, to: Local) -> Place {
        let mut p = self.clone();
        p.projection.push(Projection::Subslice(from, to));
        p
    }

    /// The place `local` itself.
    pub fn local(local: Local) -> Place {
        Place {
            local,
            projection: Vec::new(),
        }
    }

    /// Field `n` of this place.
    #[must_use]
    pub fn field(&self, n: u32) -> Place {
        let mut p = self.clone();
        p.projection.push(Projection::Field(n));
        p
    }

    /// What the borrow at this place points to.
    #[must_use]
    pub fn deref(&self) -> Place {
        let mut p = self.clone();
        p.projection.push(Projection::Deref);
        p
    }

    /// Whether the place is reached through a borrow.
    pub fn is_indirect(&self) -> bool {
        self.projection.contains(&Projection::Deref)
    }

    /// This place viewed as variant `n`.
    #[must_use]
    pub fn downcast(&self, n: u32) -> Place {
        let mut p = self.clone();
        p.projection.push(Projection::Downcast(n));
        p
    }
}

impl Body {
    /// Which blocks control can reach, or unwinding (cleanup code): not those an instance's
    /// body left empty (a branch for another target, the error edge of a call that cannot
    /// fail here).
    pub fn reachable(&self) -> Vec<bool> {
        let mut seen = vec![false; self.blocks.len()];
        let mut todo: Vec<usize> = (0..self.blocks.len())
            .filter(|&b| self.blocks[b].cleanup)
            .collect();
        todo.push(0);
        while let Some(b) = todo.pop() {
            if !std::mem::replace(&mut seen[b], true) {
                let next = self.blocks[b].terminator.successors();
                todo.extend(next.into_iter().map(|b| b.index()));
            }
        }
        seen
    }
}

impl Body {
    /// The type of `place` in this body (in terms of its type parameters).
    pub fn place_ty(&self, items: &moddil_sema::ItemTree, place: &Place) -> Ty {
        self.prefix_ty(items, place, place.projection.len())
    }

    /// The type of the part of `place` before its projection `upto`: what that projection is
    /// applied to.
    pub fn prefix_ty(&self, items: &moddil_sema::ItemTree, place: &Place, upto: usize) -> Ty {
        let mut ty = self.locals[place.local.index()].ty.clone();
        let mut variant = 0;
        for proj in &place.projection[..upto] {
            ty = Body::project(items, &ty, &mut variant, proj).unwrap_or(Ty::Error);
        }
        ty
    }

    /// The type `proj` gives, applied to a place of type `ty`, or `None` if it does not apply
    /// to one. `variant` is the variant the place is viewed as (0 to begin with): a downcast
    /// sets it, for the field after it.
    pub(crate) fn project(
        items: &moddil_sema::ItemTree,
        ty: &Ty,
        variant: &mut u32,
        proj: &Projection,
    ) -> Option<Ty> {
        // A refined value's parts are its base's (`refine.base.1`).
        let mut base;
        let ty = if matches!(ty, Ty::Refined(..)) && !matches!(proj, Projection::Downcast(_)) {
            base = items.base(ty);
            // A refinement of a refinement's are its base's base's.
            while matches!(base, Ty::Refined(..)) {
                base = items.base(&base);
            }
            &base
        } else {
            ty
        };
        match (proj, ty) {
            (Projection::Deref, Ty::Ref(_, t) | Ty::Ptr(_, t))
            | (Projection::Index(_), Ty::Array(t, _) | Ty::Slice(t)) => Some((**t).clone()),
            (Projection::Subslice(..), Ty::Array(t, _) | Ty::Slice(t)) => {
                Some(Ty::Slice(t.clone()))
            }
            // An error set viewed as a member is that member (`err.set.1`).
            (Projection::Downcast(v), Ty::Errors(members)) => members.get(*v as usize).cloned(),
            (Projection::Downcast(v), t) => {
                *variant = *v;
                Some(t.clone())
            }
            (Projection::Field(i), Ty::Tuple(ts)) => ts.get(*i as usize).cloned(),
            (Projection::Field(i), Ty::Adt(a, ..)) => {
                let v = std::mem::take(variant);
                items.adts.get(*a as usize)?.variants.get(v as usize)?;
                items.field_types(ty, v).get(*i as usize).cloned()
            }
            _ => None,
        }
    }
}

impl Body {
    /// Gives `f` each type the body names, to change: its locals', those its statements
    /// hold (a conversion's, a closure's, a const argument) and its callees' type arguments.
    /// What makes an instance's body of the one its item's instances share
    /// ([`Mono::code`]).
    pub(crate) fn each_type_mut(&mut self, f: &mut dyn FnMut(&mut Ty)) {
        for local in &mut self.locals {
            f(&mut local.ty);
        }
        f(&mut self.fails);
        self.fails = Ty::errors(self.fails.members());
        for block in &mut self.blocks {
            for s in &mut block.statements {
                if let Statement::Assume { ty, .. } = s {
                    f(ty);
                }
                let Statement::Assign(_, r) = s else { continue };
                match r {
                    Rvalue::Unsize(_, t)
                    | Rvalue::Widen(_, t)
                    | Rvalue::Repeat(_, t)
                    | Rvalue::ConstArg(t)
                    | Rvalue::Aggregate(AggregateKind::Closure(t), _) => f(t),
                    Rvalue::StaticRef(callee) => callee.args_mut().iter_mut().for_each(&mut *f),
                    _ => {}
                }
            }
            if let Terminator::Call { callee, .. } = &mut block.terminator {
                callee.args_mut().iter_mut().for_each(&mut *f);
            }
        }
    }
}

impl Body {
    /// Gives `f` each place the body's statements and terminators name, to change.
    pub(crate) fn each_place_mut(&mut self, f: &mut dyn FnMut(&mut Place)) {
        fn operand(o: &mut Operand, f: &mut dyn FnMut(&mut Place)) {
            match o {
                Operand::Copy(p) | Operand::Move(p) => f(p),
                Operand::Const(_) => {}
            }
        }
        fn rvalue(r: &mut Rvalue, f: &mut dyn FnMut(&mut Place)) {
            match r {
                Rvalue::Use(a)
                | Rvalue::Unary(_, a)
                | Rvalue::NegOverflows(a)
                | Rvalue::Unsize(a, _)
                | Rvalue::Widen(a, _)
                | Rvalue::Repeat(a, _) => operand(a, f),
                Rvalue::Binary(_, a, b) | Rvalue::Overflows(_, a, b) => {
                    operand(a, f);
                    operand(b, f);
                }
                Rvalue::Aggregate(_, xs) => xs.iter_mut().for_each(|x| operand(x, f)),
                Rvalue::InBounds(a, p) => {
                    operand(a, f);
                    f(p);
                }
                Rvalue::SpanOk(a, b, p) => {
                    operand(a, f);
                    operand(b, f);
                    f(p);
                }
                Rvalue::Discriminant(p)
                | Rvalue::ErrorIs(p, _)
                | Rvalue::Ref(_, p)
                | Rvalue::Len(p)
                | Rvalue::Holds(p) => f(p),
                Rvalue::ConstArg(_)
                | Rvalue::StaticRef(_)
                | Rvalue::StaticBlock(_)
                | Rvalue::FnPtr(_) => {}
            }
        }
        for (_, p) in &mut self.flags {
            f(p);
        }
        for block in &mut self.blocks {
            for s in &mut block.statements {
                match s {
                    Statement::Assign(p, r) => {
                        f(p);
                        rvalue(r, f);
                    }
                    Statement::Assert { cond, parts, .. } => {
                        operand(cond, f);
                        parts.iter_mut().for_each(|part| f(&mut part.value));
                    }
                    Statement::Suppressed(o)
                    | Statement::Observe { value: o, .. }
                    | Statement::Assume { cond: o, .. } => {
                        operand(o, f);
                    }
                    Statement::Trace { note, .. } => note.iter_mut().for_each(|o| operand(o, f)),
                    Statement::Read(p)
                    | Statement::Destructure(p)
                    | Statement::AllocTaint { place: p, .. } => f(p),
                    Statement::StorageDead(_) => {}
                }
            }
            match &mut block.terminator {
                Terminator::Call {
                    args,
                    dest,
                    on_error,
                    ..
                } => {
                    args.iter_mut().for_each(|a| operand(a, f));
                    f(dest);
                    if let Some((e, _)) = on_error {
                        f(e);
                    }
                }
                Terminator::Select { arms, chosen, .. } => {
                    for arm in arms {
                        operand(&mut arm.handle, f);
                        arm.send.iter_mut().for_each(&mut *f);
                        f(&mut arm.result);
                        f(&mut arm.error);
                        f(&mut arm.failed);
                    }
                    f(chosen);
                }
                Terminator::SwitchBool { cond: o, .. } | Terminator::Fail(o) => operand(o, f),
                Terminator::Escape { slot, value } => {
                    f(slot);
                    operand(value, f);
                }
                Terminator::Drop { place, .. } => f(place),
                Terminator::Goto(_)
                | Terminator::Trap(..)
                | Terminator::Return
                | Terminator::Resume
                | Terminator::Unreachable => {}
            }
        }
    }
}

impl From<Local> for Place {
    fn from(l: Local) -> Place {
        Place::local(l)
    }
}

/// A statement.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Statement {
    /// `place = rvalue`.
    Assign(Place, Rvalue),
    /// Traps with `trap` unless `cond` is `expected`.
    Assert {
        /// The condition checked.
        cond: Operand,
        /// The value it must have.
        expected: bool,
        /// What kind of trap it is.
        trap: TrapClass,
        /// The source of the check.
        range: TextRange,
        /// For an `assert`: the parts of its condition, whose values the trap shows.
        parts: Vec<AssertPart>,
    },
    /// A mark (`crate::marks`): `cond` is true here, the builder knows, so it is a fact for
    /// the checks a body's conditions prove (`crate::proven`). `cond` is a `bool` local the
    /// result of a refinement's predicate, called for the mark alone, where a value was just
    /// found to be of the refinement. It runs nothing: the call goes with it before a back
    /// end lowers the body. Where the proven checks are kept to be checked
    /// (`MODDIL_VERIFY_ELIDED`), it is an `Assert` that traps as [`TrapClass::Proven`].
    Assume {
        /// The condition that holds.
        cond: Operand,
        /// The refinement whose predicate it is the result of.
        ty: Ty,
        /// The source of what was found to be of the refinement.
        range: TextRange,
    },
    /// Reads a place without using its value: a discarded place expression, or keeping a borrow
    /// in use (the borrow that stops `match` guards changing what is matched).
    Read(Place),
    /// An `errdefer` block's own error is suppressed with the error going on
    /// (`err.suppressed.1`): the operand is read, for its type, not moved.
    Suppressed(Operand),
    /// A step of the trace of the error the task raises (`err.trace.1`). It runs nothing else.
    Trace {
        /// What the step is.
        step: TraceStep,
        /// The `fail` or `?`.
        range: TextRange,
        /// The note after the `?`: a `&str`.
        note: Option<Operand>,
    },
    /// The local's storage ends: it leaves scope, so nothing may borrow it any more.
    StorageDead(Local),
    /// A pattern takes apart the value at `place`. A linear value (`let Txn { id } = self`) is
    /// consumed, and its fields are what is left to move (`lin.consume.1`). An array is one the
    /// pattern moved into a local of its own, whose elements it then moves out, each once
    /// (`own.move.array.1`). It runs nothing.
    Destructure(Place),
    /// Reports a value to the test harness: an expression followed by a `// =>` expectation.
    Observe {
        /// The expression observed.
        range: TextRange,
        /// Its value.
        value: Operand,
    },
    /// In a `with Alloc` block (`alloc.view.1`): `place` may now hold what the allocator `from`
    /// (the block's `&dyn Alloc`) allocated, as `how` says. The borrow checker keeps such a
    /// place inside the allocator's life, as if it borrowed the allocator; it runs nothing.
    AllocTaint {
        /// What may hold the allocator's memory.
        place: Place,
        /// The block's allocator.
        from: Local,
        /// Which place, and why.
        how: Taint,
    },
}

/// What a [`Statement::AllocTaint`] says may hold an allocator's memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Taint {
    /// The value at the place: a call's result or error.
    Result,
    /// What the place, borrowed here (`&mut` if `true`), may be given through the borrow.
    Borrow(bool),
    /// Nothing yet: the first statement after a call or a drop made in the block, which
    /// ran code with the allocator in scope. The place is the allocator.
    Ran,
}

/// A step of an error's trace (`err.trace.1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TraceStep {
    /// The error is raised here (a `fail`, or a `?` on a `Result`): the trace begins again.
    Raise,
    /// A `?` passes a call's error on.
    Pass,
    /// The error was handled (a `catch` arm, a `try` block's `Err`, an `errdefer`'s own error):
    /// the trace is left empty, so an error the runtime or another task gives starts its own.
    Clear,
    /// An `errdefer` block begins, while an error goes on: the trace is set aside, and the
    /// block's own errors trace from nothing.
    Enter,
    /// The `errdefer` block ends: the trace set aside is the trace again.
    Leave,
}

impl TraceStep {
    /// The number the runtime takes it as: 0 to pass on, 1 to raise, 2 to clear, 3 to enter
    /// an `errdefer`, 4 to leave one.
    pub fn code(self) -> u8 {
        match self {
            TraceStep::Pass => 0,
            TraceStep::Raise => 1,
            TraceStep::Clear => 2,
            TraceStep::Enter => 3,
            TraceStep::Leave => 4,
        }
    }
}

/// A part of an `assert`'s condition (a local, a call, an operator): where it is, the place its
/// value is in, and a `bool` local that says whether it was evaluated (`&&`, `||` and
/// comparison chains may skip parts). The place is a local of its own for a value computed, or
/// where the value lives for one borrowed where it is (a method's receiver), which a failure
/// shows only if it still holds a value there.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AssertPart {
    /// The part's source.
    pub range: TextRange,
    /// Its value, if it was evaluated.
    pub value: Place,
    /// Whether it was evaluated.
    pub evaluated: Local,
}

/// A value computed from operands.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Rvalue {
    /// The operand itself.
    Use(Operand),
    /// `-a` (wrapping; an `Assert` checks first) or `!a`.
    Unary(UnOp, Operand),
    /// `a op b`. Arithmetic wraps here; an `Assert` before it rules out overflow.
    Binary(BinOp, Operand, Operand),
    /// Whether `a op b` overflows (`+`, `-`, `*`, `/`; and a shift whose amount is out of range,
    /// or a left shift that loses bits).
    Overflows(BinOp, Operand, Operand),
    /// Whether `-a` overflows.
    NegOverflows(Operand),
    /// A tuple, struct or variant built from its fields' values, in field order.
    Aggregate(AggregateKind, Vec<Operand>),
    /// Which variant an enum holds, as an `int` (the variant's index).
    Discriminant(Place),
    /// Whether the error at a place (of an error set) is a value of struct or enum `n`.
    ErrorIs(Place, u32),
    /// A borrow of a place: `&mut` if the flag is set.
    Ref(bool, Place),
    /// A borrow of a value of the given type (in terms of the body's type parameters) as a
    /// `dyn` borrow of a trait it implements: `&clock` as `&dyn Time`. If the borrow is already
    /// a `dyn` borrow, of a subtrait, it stays as it is.
    Unsize(Operand, Ty),
    /// A number as a wider number type, which holds every value of its own (`num.widen.1`):
    /// the operand's value, as the given type.
    Widen(Operand, Ty),
    /// `[x; n]`: an array of `n` copies of the operand, `n` a length type (in terms of the body's
    /// type parameters).
    Repeat(Operand, Ty),
    /// The value of a const parameter (`generic.const.1`, `generic.const.5`), after
    /// substitution: a length (a [`Ty::Len`]) is an `int`; a [`Ty::Value`], its `bool`, `char`,
    /// string or variant.
    ConstArg(Ty),
    /// Whether the index is in bounds for the array or slice at the place.
    InBounds(Operand, Place),
    /// The length of the array or slice at the place, as an `int`.
    Len(Place),
    /// Whether `place` still holds its value, not moved out of: what guards an `errdefer` that
    /// consumes a linear value, which runs only while the value is there (`lin.errdefer.1`).
    /// Only in a body as built: drop elaboration makes it the place's drop flag, or the
    /// constant where the answer is known ([`mir_for`]).
    Holds(Place),
    /// Whether `from..to` is a part of the array or slice at the place: `0 <= from <= to <= len`.
    SpanOk(Operand, Operand, Place),
    /// A borrow of the value of the const item a call of `callee` (of no arguments) gives:
    /// static data, which borrows nothing (`borrow.static.1`). A generic or trait's const is
    /// one static for each instance (its type arguments, which may name the body's own type
    /// parameters, made concrete), computed when compiling (`comptime.static.1`).
    StaticRef(Callee),
    /// A borrow of the value of a `const { }` block computed when compiling, by its item (a
    /// closure item of the function or test it is in, and the block's expression): static data
    /// (`comptime.block.2`), one for each instance of a generic function (its type arguments).
    StaticBlock(moddil_sema::Item),
    /// The address of function `n` (by its index) as a C function pointer (`type.fnptr.1`):
    /// a C function's own, or that of the C-ABI wrapper of a Moddil one.
    FnPtr(u32),
}

/// What an [`Rvalue::Aggregate`] builds.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AggregateKind {
    /// A tuple.
    Tuple,
    /// An array.
    Array,
    /// A struct (variant 0) or an enum's variant.
    Adt {
        /// The struct or enum, by its index in the file's item tree.
        adt: u32,
        /// The variant.
        variant: u32,
        /// How it is written (`Point`, `Shape::Circle`), for printing.
        path: String,
    },
    /// A closure, of this type, from its captures in order.
    Closure(Ty),
}

/// A place's value or a constant.
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum Operand {
    /// A copy of the value of a place, which stays usable.
    Copy(Place),
    /// The value of a place, moved out: the place cannot be used again until it is assigned.
    Move(Place),
    /// A constant.
    Const(Const),
}

/// A constant.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Const {
    /// An `int`.
    Int(i64),
    /// A sized integer or a float (`num.types.1`): its type, and its bits (two's complement for
    /// a signed integer, IEEE 754 for a float), in the low bits.
    Num(moddil_sema::Num, u128),
    /// A `bool`.
    Bool(bool),
    /// `()`.
    Unit,
    /// A `char`.
    Char(char),
    /// A `&str` literal: its text, by its index in [`Body::strs`].
    Str(u32),
    /// An `if const` condition on the target (`comptime.target.1`), by its index in
    /// [`Body::targets`]: a `bool` [`mir_for`] decides, so no backend sees one.
    Target(u32),
}

/// Prefix operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnOp {
    /// Negation.
    Neg,
    /// Logical not on `bool`, bitwise not on `int`.
    Not,
}

/// Binary operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinOp {
    /// `+`.
    Add,
    /// `-`.
    Sub,
    /// `*`.
    Mul,
    /// `/`, rounding towards zero.
    Div,
    /// `%`, with the sign of the left operand.
    Rem,
    /// `&`.
    BitAnd,
    /// `|`.
    BitOr,
    /// `^`.
    BitXor,
    /// `<<`.
    Shl,
    /// `>>`, arithmetic.
    Shr,
    /// `==`.
    Eq,
    /// `!=`.
    Ne,
    /// `<`.
    Lt,
    /// `<=`.
    Le,
    /// `>`.
    Gt,
    /// `>=`.
    Ge,
}

/// Where control goes at the end of a block.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Terminator {
    /// To `target`.
    Goto(BlockId),
    /// To `then` if `cond` is true, else to `else_`.
    SwitchBool {
        /// The condition.
        cond: Operand,
        /// The block taken when it is true.
        then: BlockId,
        /// The block taken when it is false.
        else_: BlockId,
    },
    /// Calls a function; its result goes to `dest`, then control to `target`.
    Call {
        /// The function, with its type arguments (which may name the body's own type
        /// parameters). A trait's method is found from the type arguments when the call runs.
        callee: Callee,
        /// How the function is named, for printing: `add`, `PartialEq::eq`.
        name: String,
        /// The arguments.
        args: Vec<Operand>,
        /// Where the result goes.
        dest: Place,
        /// Where control goes after the call returns.
        target: BlockId,
        /// For a function that can fail: where its error goes, and where control goes then.
        on_error: Option<(Place, BlockId)>,
        /// The call's source.
        range: TextRange,
    },
    /// Leaves the function with an error: its caller continues where the call's error goes.
    Fail(Operand),
    /// Traps: for `?!`, with its reason, when the error it says cannot happen does.
    Trap(TrapClass, String),
    /// Drops the value at `place`: runs its destructor if its type has one, then drops its
    /// fields, last first. Then control goes to `target`. As built, it drops what the place
    /// still holds, which may be nothing or a part (it may have been moved out of, or not
    /// assigned yet); once drops are elaborated ([`mir_for`]) the place holds a whole value
    /// wherever one is reached, and one of a type with nothing to drop in an instance does
    /// nothing.
    Drop {
        /// The place dropped.
        place: Place,
        /// Where control goes next.
        target: BlockId,
        /// Drop only the fields, not the value itself: for `self` at the end of its own
        /// destructor.
        glue_only: bool,
    },
    /// `select { … }` (`task.select.1`): waits until the operation of one of `arms` is ready,
    /// does it, writes that arm's index (an `int`) to `chosen`, and goes to `target`. What
    /// the operation gives is in the arm's places ([`SelectArm`]); the others' are untouched.
    /// The task may be cancelled while it waits, as at a call that suspends.
    Select {
        /// The arms, in the order they are written: of those ready, the first is taken.
        arms: Vec<SelectArm>,
        /// Where the chosen arm's index goes.
        chosen: Place,
        /// Where control goes then.
        target: BlockId,
        /// The `select`'s source.
        range: TextRange,
    },
    /// Returns `_0`.
    Return,
    /// The end of a cleanup chain: the frame's unwinding goes on in its caller.
    Resume,
    /// `escape v` in a closure (`expr.escape.1`): `value`, the enclosing function's result as a
    /// `Some`, goes into its escape slot `slot` (through the closure's shared borrow of it), and
    /// this frame unwinds from here, as cancelling does, as far as that function.
    Escape {
        /// The function's escape slot, as the closure reaches it.
        slot: Place,
        /// `Some` of the value.
        value: Operand,
    },
    /// Control never reaches here.
    Unreachable,
}

/// What a `select` arm waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SelectOp {
    /// A value from the `Receiver` the handle borrows: the result is the `Option` `recv`
    /// gives.
    Recv,
    /// Room in the channel of the `Sender` the handle borrows for the value to send: it is
    /// sent, or the arm fails with `Closed`.
    Send,
    /// The end of the task the handle (a `Task`'s borrow) names: the result is its result, or
    /// the arm fails with the task's error.
    Join,
    /// A request to stop the task's scope (`stop_requested`): there is no handle.
    Stop,
    /// A value in the `Receiver` the handle borrows, which is left there: a `#[selectable]`
    /// method reached through `dyn` receives it itself once chosen (`task.select.5`).
    Ready,
    /// A `#[selectable]` function without a body (a stub mod's): it waits for the runtimes,
    /// which traps (`task.select.3`).
    Stub,
}

impl SelectOp {
    /// The number the runtime knows the operation by.
    pub fn code(self) -> i64 {
        match self {
            SelectOp::Recv | SelectOp::Ready => 0,
            SelectOp::Send => 1,
            SelectOp::Join => 2,
            SelectOp::Stop => 3,
            SelectOp::Stub => 4,
        }
    }
}

/// One arm of a [`Terminator::Select`]: its operation, what it is done on and with, and where
/// what it gives goes if the arm is chosen.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SelectArm {
    /// What it waits for.
    pub op: SelectOp,
    /// A borrow of the channel's end or the task waited on; `()` for [`SelectOp::Stop`].
    pub handle: Operand,
    /// For [`SelectOp::Send`]: the place of an `Option` holding the value to send as its
    /// `Some`. A `select` that sends the value, or drops it for a closed channel, leaves
    /// `None` there, so what the place holds afterwards is what the `select` did not take.
    pub send: Option<Place>,
    /// Where the operation's result is written, if the arm is chosen and does not fail. The
    /// place holds nothing before: the chosen arm's code moves the result out of it.
    pub result: Place,
    /// Where the operation's error is written, if the arm is chosen and fails; moved out the
    /// same way.
    pub error: Place,
    /// A `bool`, set if the arm is chosen and fails (the body cleared it before).
    pub failed: Place,
}

impl Rvalue {
    /// Each operand of the value, in order.
    pub fn each_operand(&self, f: &mut dyn FnMut(&Operand)) {
        match self {
            Rvalue::Use(a)
            | Rvalue::Unary(_, a)
            | Rvalue::NegOverflows(a)
            | Rvalue::Unsize(a, _)
            | Rvalue::Widen(a, _)
            | Rvalue::Repeat(a, _)
            | Rvalue::InBounds(a, _) => f(a),
            Rvalue::Binary(_, a, b) | Rvalue::Overflows(_, a, b) | Rvalue::SpanOk(a, b, _) => {
                f(a);
                f(b);
            }
            Rvalue::Aggregate(_, xs) => xs.iter().for_each(f),
            Rvalue::Discriminant(_)
            | Rvalue::ErrorIs(..)
            | Rvalue::Ref(..)
            | Rvalue::ConstArg(_)
            | Rvalue::Len(_)
            | Rvalue::Holds(_)
            | Rvalue::StaticRef(_)
            | Rvalue::StaticBlock(_)
            | Rvalue::FnPtr(_) => {}
        }
    }
}

impl Statement {
    /// Each operand the statement evaluates, in order.
    pub fn each_operand(&self, f: &mut dyn FnMut(&Operand)) {
        match self {
            Statement::Assign(_, r) => r.each_operand(f),
            Statement::Assert { cond: o, .. }
            | Statement::Assume { cond: o, .. }
            | Statement::Suppressed(o)
            | Statement::Observe { value: o, .. } => f(o),
            Statement::Trace { note, .. } => note.iter().for_each(f),
            Statement::Read(_)
            | Statement::StorageDead(_)
            | Statement::Destructure(_)
            | Statement::AllocTaint { .. } => {}
        }
    }
}

impl Terminator {
    /// Each operand the terminator evaluates, in order.
    pub fn each_operand(&self, f: &mut dyn FnMut(&Operand)) {
        match self {
            Terminator::Call { args, .. } => args.iter().for_each(f),
            Terminator::Select { arms, .. } => arms.iter().for_each(|a| f(&a.handle)),
            Terminator::SwitchBool { cond: o, .. }
            | Terminator::Fail(o)
            | Terminator::Escape { value: o, .. } => f(o),
            Terminator::Goto(_)
            | Terminator::Trap(..)
            | Terminator::Drop { .. }
            | Terminator::Return
            | Terminator::Resume
            | Terminator::Unreachable => {}
        }
    }

    /// The blocks this terminator can go to, to change.
    pub(crate) fn successors_mut(&mut self) -> Vec<&mut BlockId> {
        match self {
            Terminator::Call {
                target,
                on_error: Some((_, e)),
                ..
            } => vec![target, e],
            Terminator::Goto(t)
            | Terminator::Call { target: t, .. }
            | Terminator::Select { target: t, .. }
            | Terminator::Drop { target: t, .. } => vec![t],
            Terminator::SwitchBool { then, else_, .. } => vec![then, else_],
            Terminator::Return
            | Terminator::Resume
            | Terminator::Escape { .. }
            | Terminator::Unreachable
            | Terminator::Fail(_)
            | Terminator::Trap(..) => vec![],
        }
    }

    /// The blocks this terminator can go to.
    pub fn successors(&self) -> Vec<BlockId> {
        match self {
            Terminator::Call {
                target,
                on_error: Some((_, e)),
                ..
            } => vec![*target, *e],
            Terminator::Goto(t)
            | Terminator::Call { target: t, .. }
            | Terminator::Select { target: t, .. }
            | Terminator::Drop { target: t, .. } => vec![*t],
            Terminator::SwitchBool { then, else_, .. } => vec![*then, *else_],
            Terminator::Return
            | Terminator::Resume
            | Terminator::Escape { .. }
            | Terminator::Unreachable
            | Terminator::Fail(_)
            | Terminator::Trap(..) => vec![],
        }
    }
}

/// The constant of number type `t` (`int` or a [`Ty::Num`]) for the exact integer `v`, which the
/// checker has made sure fits; a float gets the nearest value, rounded once, from its digits.
pub fn int_const(t: &Ty, v: moddil_syntax::ast::IntValue) -> Const {
    match t {
        Ty::Num(n) if n.is_float() => float_const(t, &v.to_string()),
        Ty::Num(n) => {
            let mask = if n.bits() == 128 {
                u128::MAX
            } else {
                (1u128 << n.bits()) - 1
            };
            Const::Num(*n, v.bits() & mask)
        }
        _ => Const::Int(v.bits() as i64),
    }
}

/// The constant of float type `t` (an `f64` for any other) for the literal `text`, rounded to
/// the nearest value.
pub fn float_const(t: &Ty, text: &str) -> Const {
    let n = match t {
        Ty::Num(n) if n.is_float() => *n,
        _ => moddil_sema::Num::F64,
    };
    Const::Num(n, float_bits(n, text))
}

#[cfg(test)]
mod tests;
