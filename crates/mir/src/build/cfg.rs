//! The control-flow graph under construction: the body's blocks and locals, the block being
//! filled, and the source range recorded with each statement and terminator.
//!
//! Nothing else touches the blocks: lowering appends statements and ends blocks through this
//! API, and [`Cfg::finish`] drops the blocks control never reaches.

use moddil_cast::Fit;
use std::collections::HashMap;

use moddil_sema::Ty;
use moddil_syntax::TextRange;

use crate::{
    BasicBlock, BlockId, Body, Const, Local, LocalDecl, Operand, Place, Rvalue, Scope, ScopeId,
    Statement, Terminator,
};

pub(super) struct Cfg {
    body: Body,
    current: BlockId,
    span: TextRange,
    /// The scope node statements and terminators are recorded with from now on.
    pub(super) node: u32,
    /// Whether the blocks made from now on are cleanup code.
    pub(super) cleanup: bool,
    /// The lexical scopes open now ([`Body::scopes`]), outermost (the body's own) first.
    lexical: Vec<ScopeId>,
    /// The lexical scope made for each span.
    scope_of: HashMap<TextRange, ScopeId>,
    /// The allocators of the `with Alloc` blocks being built, innermost last (`alloc.view.1`).
    pub(super) alloc_in: Vec<Local>,
    /// What each local was made a `&mut` borrow of, where it was assigned: `None` for one
    /// assigned more than once, which may borrow one place or another
    /// ([`Cfg::mut_borrow_of`]).
    lends: HashMap<Local, Option<Place>>,
}

/// Where the code being built was, while some is put between statements built before
/// ([`Cfg::split`]).
pub(super) struct Outer {
    at: BlockId,
    span: TextRange,
    node: u32,
    cleanup: bool,
    /// The block the statements put aside are in.
    rest: BlockId,
}

impl Cfg {
    /// A graph for `body` (its blocks empty), continuing in a new entry block.
    pub(super) fn new(body: Body) -> Cfg {
        let mut cfg = Cfg {
            body,
            current: BlockId(0),
            span: TextRange::default(),
            node: 0,
            cleanup: false,
            lexical: vec![ScopeId::BODY],
            scope_of: HashMap::new(),
            alloc_in: Vec::new(),
            lends: HashMap::new(),
        };
        cfg.current = cfg.new_block();
        cfg
    }

    /// A new, empty block, which ends as unreachable until it is terminated.
    pub(super) fn new_block(&mut self) -> BlockId {
        self.body.blocks.push(BasicBlock {
            statements: Vec::new(),
            spans: Vec::new(),
            terminator: Terminator::Unreachable,
            terminator_span: self.span,
            nodes: Vec::new(),
            terminator_node: 0,
            cleanup: self.cleanup,
        });
        BlockId(self.body.blocks.len().fit::<u32>() - 1)
    }

    /// The block being filled.
    pub(super) fn current(&self) -> BlockId {
        self.current
    }

    /// Continues filling `block` instead of the current block, which is left as it is.
    pub(super) fn continue_in(&mut self, block: BlockId) {
        self.current = block;
    }

    /// Where each block's statements end now, and whether it is terminated: a point to look
    /// back to with [`Cfg::moved_since`].
    pub(super) fn mark(&self) -> Vec<(usize, bool)> {
        self.body
            .blocks
            .iter()
            .map(|b| {
                (
                    b.statements.len(),
                    !matches!(b.terminator, Terminator::Unreachable),
                )
            })
            .collect()
    }

    /// Whether anything built since `mark` moves out of `local` (or a part of it) or drops it.
    pub(super) fn moved_since(&self, mark: &[(usize, bool)], local: Local) -> bool {
        let moves = |o: &Operand| matches!(o, Operand::Move(p) if p.local == local);
        let in_rvalue = |r: &Rvalue| match r {
            Rvalue::Use(a)
            | Rvalue::Unsize(a, _)
            | Rvalue::Widen(a, _)
            | Rvalue::Unary(_, a)
            | Rvalue::NegOverflows(a)
            | Rvalue::Repeat(a, _)
            | Rvalue::InBounds(a, _) => moves(a),
            Rvalue::Binary(_, a, b) | Rvalue::Overflows(_, a, b) | Rvalue::SpanOk(a, b, _) => {
                moves(a) || moves(b)
            }
            Rvalue::Aggregate(_, ops) => ops.iter().any(moves),
            Rvalue::Discriminant(_)
            | Rvalue::ErrorIs(..)
            | Rvalue::Ref(..)
            | Rvalue::Len(_)
            | Rvalue::Holds(_)
            | Rvalue::ConstArg(_)
            | Rvalue::StaticRef(_)
            | Rvalue::StaticBlock(_)
            | Rvalue::FnPtr(_) => false,
        };
        self.body.blocks.iter().enumerate().any(|(i, b)| {
            let (from, terminated) = mark.get(i).copied().unwrap_or((0, false));
            let statements = b.statements[from..].iter().any(|s| match s {
                Statement::Assign(_, r) => in_rvalue(r),
                Statement::Assert { cond: o, .. } | Statement::Observe { value: o, .. } => moves(o),
                _ => false,
            });
            let terminator = !terminated
                && match &b.terminator {
                    Terminator::Call { args, .. } => args.iter().any(moves),
                    Terminator::Select { arms, .. } => arms.iter().any(|a| moves(&a.handle)),
                    Terminator::SwitchBool { cond: o, .. } | Terminator::Fail(o) => moves(o),
                    Terminator::Drop { place, .. } => place.local == local,
                    _ => false,
                };
            statements || terminator
        })
    }

    /// The body as built so far.
    pub(super) fn body(&self) -> &Body {
        &self.body
    }

    /// Continues before statement `i` of block `b`, or before its terminator past the last: the
    /// statements from there on go to a block of their own, where [`Cfg::join`] goes. Gives the
    /// source of what comes next there.
    pub(super) fn split(&mut self, b: BlockId, i: usize) -> (TextRange, Outer) {
        let outer = Outer {
            at: self.current,
            span: self.span,
            node: self.node,
            cleanup: self.cleanup,
            rest: BlockId(self.body.blocks.len().fit::<u32>()),
        };
        let block = &mut self.body.blocks[b.index()];
        let rest = BasicBlock {
            statements: block.statements.split_off(i),
            spans: block.spans.split_off(i),
            terminator: std::mem::replace(&mut block.terminator, Terminator::Unreachable),
            terminator_span: block.terminator_span,
            nodes: block.nodes.split_off(i),
            terminator_node: block.terminator_node,
            cleanup: block.cleanup,
        };
        let range = match rest.spans.first() {
            Some(&at) => at,
            None => rest.call_site(),
        };
        self.current = b;
        self.span = rest.spans.first().copied().unwrap_or(rest.terminator_span);
        self.node = rest.nodes.first().copied().unwrap_or(rest.terminator_node);
        self.cleanup = rest.cleanup;
        self.body.blocks.push(rest);
        (range, outer)
    }

    /// Goes on to the statements [`Cfg::split`] put aside, and continues where the code being
    /// built was before.
    pub(super) fn join(&mut self, outer: &Outer) {
        self.terminate_into(Terminator::Goto(outer.rest), outer.at);
        self.span = outer.span;
        self.node = outer.node;
        self.cleanup = outer.cleanup;
    }

    /// The source of what is built now.
    pub(super) fn span(&self) -> TextRange {
        self.span
    }

    /// Records `span` with what is built from now on, and returns the span it replaces.
    pub(super) fn set_span(&mut self, span: TextRange) -> TextRange {
        std::mem::replace(&mut self.span, span)
    }

    /// Records the cleanup block of each scope node, and that the locals from `first` on were
    /// made for the cleanup blocks.
    pub(super) fn set_cleanups(&mut self, cleanups: Vec<BlockId>, first: usize) {
        self.body.cleanups = cleanups;
        self.body.cleanup_locals = first..self.body.locals.len();
    }

    /// Records that the locals made since the cleanup blocks were are for them too.
    pub(super) fn more_cleanup_locals(&mut self) {
        self.body.cleanup_locals.end = self.body.locals.len();
    }

    /// How many locals there are.
    pub(super) fn local_count(&self) -> usize {
        self.body.locals.len()
    }

    /// A new local of type `ty`, named for printing if `name` is given: declared where the
    /// code being built is from, in the innermost lexical scope.
    pub(super) fn new_local(&mut self, ty: Ty, name: Option<String>) -> Local {
        let span = self.span;
        self.declare(ty, name, span)
    }

    /// A new local of type `ty` for the binding `name`, at `span`, in the innermost lexical
    /// scope.
    pub(super) fn new_binding(&mut self, ty: Ty, name: String, span: TextRange) -> Local {
        self.declare(ty, Some(name), span)
    }

    fn declare(&mut self, ty: Ty, name: Option<String>, span: TextRange) -> Local {
        let scope = *self.lexical.last().expect("the body's own scope");
        self.body.locals.push(LocalDecl {
            ty,
            name,
            span,
            scope,
            alloc: self.alloc_in.last().copied(),
        });
        Local(self.body.locals.len().fit::<u32>() - 1)
    }

    /// Opens the lexical scope covering `span`: the one made for it before, if its code is
    /// built again (as a `defer`'s is, wherever its scope is left), or a new one, in the
    /// innermost open scope that covers it (which a `defer`'s code is not always built in),
    /// or the body's own.
    pub(super) fn open_scope(&mut self, span: TextRange) {
        if let Some(&made) = self.scope_of.get(&span) {
            self.lexical.push(made);
            return;
        }
        let covers = |s: &Scope| s.span.start <= span.start && span.end <= s.span.end;
        let parent = (self.lexical.iter().rev())
            .find(|s| covers(&self.body.scopes[s.index()]))
            .copied()
            .unwrap_or(ScopeId::BODY);
        self.body.scopes.push(Scope {
            parent: Some(parent),
            span,
        });
        let made = ScopeId(self.body.scopes.len().fit::<u32>() - 1);
        self.scope_of.insert(span, made);
        self.lexical.push(made);
    }

    /// Closes the innermost lexical scope.
    pub(super) fn close_scope(&mut self) {
        debug_assert!(self.lexical.len() > 1, "the body's own scope is closed");
        self.lexical.pop();
    }

    /// Records that `local` is declared without a value (`let x;`), and whether it is `mut`.
    pub(super) fn late(&mut self, local: Local, mutable: bool) {
        self.body.late.push((local, mutable));
    }

    /// The declared type of `local`.
    /// Whether the code being built is a file's, whose errors' traces show it (`err.trace.1`):
    /// the prelude's and derived code's steps are left out.
    pub(super) fn traced(&self) -> bool {
        matches!(self.body.src, moddil_sema::Src::File(_))
    }

    pub(super) fn local_ty(&self, local: Local) -> Ty {
        self.body.locals[local.index()].ty.clone()
    }

    pub(super) fn push(&mut self, s: Statement) {
        let block = &mut self.body.blocks[self.current.index()];
        block.statements.push(s);
        block.spans.push(self.span);
        block.nodes.push(self.node);
    }

    pub(super) fn assign(&mut self, dest: impl Into<Place>, r: Rvalue) {
        let taint = match (&r, self.alloc_in.last()) {
            (Rvalue::Ref(m, p), Some(&from)) => Some(Statement::AllocTaint {
                place: p.clone(),
                from,
                how: crate::Taint::Borrow(*m),
            }),
            _ => None,
        };
        let dest = dest.into();
        if dest.projection.is_empty() {
            match (&r, self.lends.get_mut(&dest.local)) {
                (_, Some(known)) => *known = None,
                (Rvalue::Ref(true, from), None) => {
                    self.lends.insert(dest.local, Some(from.clone()));
                }
                _ => {}
            }
        }
        self.push(Statement::Assign(dest, r));
        if let Some(t) = taint {
            self.push(t);
        }
    }

    /// In a `with Alloc` block, `place` may hold what its allocator allocated (`alloc.view.1`).
    pub(super) fn alloc_result(&mut self, place: &Place) {
        if let Some(&from) = self.alloc_in.last() {
            self.push(Statement::AllocTaint {
                place: place.clone(),
                from,
                how: crate::Taint::Result,
            });
        }
    }

    /// Ends the current block with `t` and continues in a new block (unreachable unless
    /// something jumps to it).
    pub(super) fn terminate(&mut self, t: Terminator) {
        let next = self.new_block();
        self.terminate_into(t, next);
    }

    /// Ends the current block with `t` and continues in `next`.
    pub(super) fn terminate_into(&mut self, t: Terminator, next: BlockId) {
        let block = &mut self.body.blocks[self.current.index()];
        // Code a `with Alloc` block runs, a call or a destructor, has the block's allocator
        // in scope (`alloc.view.1`): the block it goes on in says so first.
        let ran = matches!(t, Terminator::Call { .. } | Terminator::Drop { .. });
        block.terminator = t;
        block.terminator_span = self.span;
        block.terminator_node = self.node;
        self.current = next;
        if let (true, Some(&from)) = (ran, self.alloc_in.last()) {
            self.push(Statement::AllocTaint {
                place: Place::local(from),
                from,
                how: crate::Taint::Ran,
            });
        }
    }

    /// Continues in a new block if `cond` holds, and goes to `fail` if not.
    pub(super) fn branch(&mut self, cond: Operand, fail: BlockId) {
        let next = self.new_block();
        self.terminate_into(
            Terminator::SwitchBool {
                cond,
                then: next,
                else_: fail,
            },
            next,
        );
    }

    /// The constant for `p`, an `if const` condition on the target.
    pub(super) fn target_const(&mut self, p: &moddil_syntax::target::Pred) -> Const {
        let targets = &mut self.body.targets;
        targets.push(p.clone());
        Const::Target((targets.len() - 1).fit::<u32>())
    }

    /// The constant for the string literal `s`.
    pub(super) fn str_const(&mut self, s: &str) -> Const {
        let strs = &mut self.body.strs;
        let i = strs.iter().position(|x| x == s).unwrap_or_else(|| {
            strs.push(s.to_string());
            strs.len() - 1
        });
        Const::Str(i.fit::<u32>())
    }

    /// The type of `place` in the body so far.
    pub(super) fn place_ty(&self, items: &moddil_sema::ItemTree, place: &Place) -> Ty {
        self.body.place_ty(items, place)
    }

    /// The place local `l` was made a `&mut` borrow of, if it is a local assigned once, and
    /// that with a borrow: a temporary made for an argument or a receiver. The record is made
    /// where the borrow is, so what is evaluated after it (a later argument, an index) does
    /// not lose it, though it ends the block. The place is as it was then: the builder's
    /// index locals are temporaries of their own, and a local the place is reached through
    /// is not assigned while it is borrowed.
    pub(super) fn mut_borrow_of(&self, l: Local) -> Option<Place> {
        self.lends.get(&l).cloned().flatten()
    }

    /// Records the function's escape slot (`expr.escape.1`).
    pub(super) fn set_escape(&mut self, slot: Local) {
        self.body.escape = Some(slot);
    }

    /// The function's escape slot, if it has one.
    pub(super) fn escape(&self) -> Option<Local> {
        self.body.escape
    }

    /// The finished body, without the blocks control never reaches (those after a `return`,
    /// say), the rest renumbered in order.
    pub(super) fn finish(mut self) -> Body {
        let body = &mut self.body;
        // The body's own scope covers the scopes in it.
        if let Some(first) = body.scopes.get(1) {
            let (start, end) = body.scopes[1..]
                .iter()
                .fold((first.span.start, first.span.end), |(a, b), s| {
                    (a.min(s.span.start), b.max(s.span.end))
                });
            body.scopes[0].span = TextRange::new(start, end);
        }
        let mut reachable = vec![false; body.blocks.len()];
        // Cleanup blocks are reached by unwinding, not by edges.
        let mut work = vec![BlockId(0)];
        work.extend(body.cleanups.iter().copied());
        while let Some(b) = work.pop() {
            if std::mem::replace(&mut reachable[b.index()], true) {
                continue;
            }
            work.extend(body.blocks[b.index()].terminator.successors());
        }
        let mut renumber = vec![BlockId(0); body.blocks.len()];
        let mut next = 0;
        for (i, &r) in reachable.iter().enumerate() {
            if r {
                renumber[i] = BlockId(next);
                next += 1;
            }
        }
        let blocks = std::mem::take(&mut body.blocks);
        for (i, mut block) in blocks.into_iter().enumerate() {
            if !reachable[i] {
                continue;
            }
            for to in block.terminator.successors_mut() {
                *to = renumber[to.index()];
            }
            body.blocks.push(block);
        }
        for c in &mut body.cleanups {
            *c = renumber[c.index()];
        }
        self.body
    }
}
