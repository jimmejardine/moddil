//! The scopes and loops open while a body is built, and the order in which leaving them undoes
//! what they hold.
//!
//! This module decides *what* to undo; the builder emits the code for it, since running a
//! `defer` block means building it.

use moddil_cast::Fit;
use moddil_sema::hir::ExprId;

use crate::{BlockId, Local};

/// What a scope holds, in the order it was declared: leaving the scope undoes them in reverse.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ScopeItem {
    /// A local, which is dropped and whose storage ends.
    Local(Local),
    /// A temporary that may need dropping, which is dropped at the end of its statement.
    Temp(Local),
    /// A `defer` block, which runs.
    Defer(ExprId),
    /// An `errdefer` block, which runs only when the scope is left with an error.
    ErrDefer(ExprId),
    /// A `with Alloc` block's allocator, which is popped off the task's allocator stack
    /// however the block is left (`alloc.with.1`).
    AllocPop,
    /// A `with Logger` block's logger, popped off the task's stack of loggers however the block
    /// is left (`obs.log.2`).
    LoggerPop,
    /// A `with Tracer` block's tracer, popped off the task's stack of tracers however the block
    /// is left (`obs.span.2`).
    TracerPop,
    /// A `with Meter` block's meter, popped the same (`obs.metric.2`).
    MeterPop,
    /// A `catch` arm's suppressed errors, dropped however the arm is left (`err.suppressed.1`).
    CatchEnd,
    /// A function's postconditions and its struct's invariants (`contract.ensures.1`), held
    /// after its parameters and before its body: they are checked where the function returns
    /// (at its end, by `return`, by `?` on `None`, or because a closure `escape`d to it), once
    /// its body's scopes are left and its `defer` blocks have run, with its parameters not
    /// yet dropped. Not where it is left with an error.
    Ensures,
    /// The invariants of the structs a function of their own impls was lent by `&mut`
    /// (`contract.invariant.1`), held as [`ScopeItem::Ensures`] is and checked however the
    /// function is left: it returns, fails or unwinds.
    Invariants,
    /// What the call being made was lent that must be asked a refinement's predicate when
    /// the call is left ([`super::lending::Lending::ask_on_unwind`], by its index): held for the
    /// call alone, so that unwinding from it (an `escape` through it, its task cancelled) asks as
    /// its return does (`refine.base.3`).
    Lent(u32),
    /// The value an assignment is about to store, while the old one is dropped
    /// ([`super::Builder::refills`], by its index): a destructor that unwinds leaves the place
    /// empty, and the new value is put there for whatever is left to read or drop it
    /// (`expr.assign.2`).
    Refill(u32),
    /// What the function returns, held before anything else: what leaves with the value drops it
    /// nowhere, and unwinding from a destructor that runs on the way out does.
    Returned,
    /// The errors raised to here ([`super::Builder::raised`], by its index), held before the
    /// scopes they leave, as [`ScopeItem::Returned`] is.
    Raised(u32),
}

/// An enclosing loop while its body is built.
#[derive(Clone, Copy)]
pub(super) struct LoopCx {
    /// The HIR `loop` or `while`.
    pub(super) id: ExprId,
    /// Where `break` goes.
    pub(super) exit: BlockId,
    /// Where `continue` goes.
    pub(super) header: BlockId,
    /// Where a `break` value goes.
    pub(super) dest: Local,
    /// How many scopes were open outside the loop.
    pub(super) depth: usize,
}

pub(super) struct Scopes {
    /// The open scopes, outermost (the body, holding the parameters) first.
    open: Vec<Vec<ScopeItem>>,
    /// The node of each item of the open scopes, in the same order.
    ids: Vec<Vec<u32>>,
    /// Every node: an item, and the node before it, what was held when it was added. Node 0,
    /// first, holds nothing (and is its own parent).
    nodes: Vec<(Option<ScopeItem>, u32)>,
    /// The enclosing loops, innermost last.
    loops: Vec<LoopCx>,
    /// While what undoes an item is built, where its scope is left or in a cleanup block: what is
    /// held there.
    base: Base,
}

/// What is held while an item is undone: what it was declared after, and nothing since. So
/// unwinding from a `defer` block, or from a destructor, goes on with what is left to undo, and
/// undoes nothing twice.
#[derive(Clone, Copy, Default)]
pub(super) struct Base {
    /// The node it goes on to.
    node: u32,
    /// How many scopes were open below the one opened for it: their items are not held.
    below: usize,
}

impl Scopes {
    /// The body's own scope, open.
    pub(super) fn new() -> Scopes {
        Scopes {
            open: vec![Vec::new()],
            ids: vec![Vec::new()],
            nodes: vec![(None, 0)],
            loops: Vec::new(),
            base: Base::default(),
        }
    }

    /// Opens a scope inside the innermost one.
    pub(super) fn open(&mut self) {
        self.open.push(Vec::new());
        self.ids.push(Vec::new());
    }

    /// Closes the innermost scope, whose leaving code has already been emitted.
    pub(super) fn close(&mut self) {
        self.open.pop();
        self.ids.pop();
    }

    /// Closes the innermost scope, whose first item is only for what it holds while it is open:
    /// the others go on in the one around it.
    pub(super) fn close_keeping(&mut self) {
        let items = self.open.pop().expect("a scope");
        self.ids.pop();
        for item in items.into_iter().skip(1) {
            self.push(item);
        }
    }

    /// The node of what the open scopes hold now (`task.cancel.1`).
    pub(super) fn node(&self) -> u32 {
        self.ids[self.base.below..]
            .iter()
            .rev()
            .find_map(|s| s.last().copied())
            .unwrap_or(self.base.node)
    }

    /// Node `n`: its item, and the node before it.
    pub(super) fn node_at(&self, n: usize) -> (Option<ScopeItem>, u32) {
        self.nodes[n]
    }

    /// How many nodes there are.
    pub(super) fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Opens a scope for the code that undoes an item and goes on to node `n`: what is held,
    /// until [`Scopes::end_base`] is given what this gives, is `n` and what that code adds.
    pub(super) fn set_base(&mut self, n: u32) -> Base {
        let base = Base {
            node: n,
            below: self.ids.len(),
        };
        self.open.push(Vec::new());
        self.ids.push(Vec::new());
        std::mem::replace(&mut self.base, base)
    }

    /// Closes the scope [`Scopes::set_base`] opened, which gave `outer`.
    pub(super) fn end_base(&mut self, outer: Base) {
        self.base = outer;
        self.open.pop();
        self.ids.pop();
    }

    /// How many scopes are open.
    pub(super) fn depth(&self) -> usize {
        self.open.len()
    }

    /// How many items the innermost scope holds, for [`Scopes::take_temps`].
    pub(super) fn mark(&self) -> usize {
        self.open.last().map_or(0, Vec::len)
    }

    /// Adds `item` to the innermost scope.
    pub(super) fn push(&mut self, item: ScopeItem) {
        let parent = self.node();
        self.nodes.push((Some(item), parent));
        self.ids
            .last_mut()
            .expect("a scope")
            .push(self.nodes.len().fit::<u32>() - 1);
        self.open.last_mut().expect("a scope").push(item);
    }

    /// Takes the item added last to the innermost scope out of it: what is built from now on
    /// does not hold it. Its node stays, for what was built while it was held.
    pub(super) fn pop(&mut self) {
        self.open.last_mut().expect("a scope").pop();
        self.ids.last_mut().expect("a scope").pop();
    }

    /// Removes the temporaries added to the innermost scope since it had `mark` items, and
    /// returns them in the order to drop them, the newest first, each with the node of what is
    /// held once it is dropped. At the end of a statement.
    pub(super) fn take_temps(&mut self, mark: usize) -> Vec<(Local, u32)> {
        let scope = self.open.last_mut().expect("a scope");
        let ids = self.ids.last_mut().expect("a scope");
        let from = mark.min(scope.len());
        let mut temps = Vec::new();
        let mut kept = Vec::new();
        for (item, id) in scope.drain(from..).zip(ids.drain(from..)) {
            match item {
                ScopeItem::Temp(t) => temps.push(t),
                other => kept.push((other, id)),
            }
        }
        // What is kept gets new nodes: the temporaries before it are gone.
        for (item, _) in kept {
            self.push(item);
        }
        // And while one temporary is dropped, those before it are held still.
        let mut held = self.node();
        let mut out = Vec::new();
        for (i, &t) in temps.iter().enumerate() {
            out.push((t, held));
            if i + 1 < temps.len() {
                self.nodes.push((Some(ScopeItem::Temp(t)), held));
                held = self.nodes.len().fit::<u32>() - 1;
            }
        }
        out.reverse();
        out
    }

    /// What leaving every scope deeper than `depth` undoes, in order: the innermost scope first,
    /// each in reverse order of declaration, with the node of what is held once it is undone. The
    /// scopes stay open.
    pub(super) fn unwind(&self, depth: usize) -> Vec<(ScopeItem, u32)> {
        let items = self.open[depth..]
            .iter()
            .rev()
            .zip(self.ids[depth..].iter().rev());
        items
            .flat_map(|(s, ids)| s.iter().rev().copied().zip(ids.iter().rev()))
            .map(|(item, &id)| (item, self.node_at(id as usize).1))
            .collect()
    }

    /// Enters a loop whose body is built next.
    pub(super) fn enter_loop(&mut self, cx: LoopCx) {
        self.loops.push(cx);
    }

    /// Leaves the innermost loop.
    pub(super) fn exit_loop(&mut self) {
        self.loops.pop();
    }

    /// The enclosing loop `id`, which a `break` or `continue` names.
    pub(super) fn loop_cx(&self, id: ExprId) -> LoopCx {
        *self
            .loops
            .iter()
            .rev()
            .find(|l| l.id == id)
            .expect("a resolved loop")
    }
}
