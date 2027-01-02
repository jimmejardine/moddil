//! Reuse of an `Rc`'s allocation (`rc.reuse.1`; `specs/mir.md`: Reference counting): a pass
//! over a body whose drops are elaborated, so every runner runs what it gives.
//!
//! `Rc::try_unwrap(rc)` of a value no one else holds frees its allocation, and `x.to_rc()`
//! makes one. Where a body does the first and may go on to do the second for a value of the
//! same type, the allocation is kept between the two: an update of a node no one else holds
//! (the node taken out of its `Rc`, changed, and put in an `Rc` again) allocates nothing.
//!
//! For each such type `T` the body gets a local, its **spare** (the prelude's `RcSpare<T>`):
//! - it holds no allocation as the body begins (`__rc_spare`);
//! - the `Rc::try_unwrap` is `__rc_unwrap_keep`, which leaves the allocation there instead of
//!   freeing it, if the spare holds none;
//! - the `to_rc()` is `__rc_make_in`, which makes the `Rc` in the spare's allocation if it
//!   holds one (`__rc_make_in_checked` in a program that installs an allocator: the
//!   allocation is used only where the allocator it came from is the one in scope);
//! - wherever the body is left (it returns, fails, or unwinding goes on in its caller) the
//!   spare's allocation, if it still holds one, is freed (`__rc_spare_free`).
//!
//! Only the `to_rc()`s control can reach from an `Rc::try_unwrap`, and the `Rc::try_unwrap`s
//! that can reach one, are changed: a body without both for one type is left as it is.

use moddil_cast::Fit;
use std::sync::Arc;

use moddil_sema::{AdtId, Callee, Def, FnId, ItemTree, ModuleId, Src, Ty};
use moddil_syntax::TextRange;

use crate::{BasicBlock, BlockId, Body, Local, LocalDecl, Operand, Place, Rvalue, Statement};
use crate::{Terminator, elaborate::lay_out};

/// What a call is to the pass.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Site {
    /// `Rc::try_unwrap`.
    Unwrap,
    /// `to_rc()`.
    Make,
}

/// Whether `t` is a call of the prelude's `Rc::try_unwrap` or `to_rc`, and of which type's
/// value.
fn site(items: &ItemTree, t: &Terminator) -> Option<(Site, Ty)> {
    let Terminator::Call { callee, args, .. } = t else {
        return None;
    };
    let sig = items.fns.get(callee.func())?;
    if sig.src != Src::Prelude || args.len() != 1 {
        return None;
    }
    let of = callee.args().first()?.clone();
    match (callee, sig.name.as_str()) {
        (Callee::Fn { .. }, "try_unwrap") => Some((Site::Unwrap, of)),
        (_, "to_rc") => Some((Site::Make, of)),
        _ => None,
    }
}

/// The blocks control can reach from the end of block `from`, by the edges of the code that is
/// not cleanup code.
fn reached(body: &Body, from: usize) -> Vec<bool> {
    let mut seen = vec![false; body.blocks.len()];
    let mut todo: Vec<usize> = body.blocks[from]
        .terminator
        .successors()
        .iter()
        .map(|s| s.index())
        .collect();
    while let Some(b) = todo.pop() {
        if !std::mem::replace(&mut seen[b], true) {
            todo.extend(
                body.blocks[b]
                    .terminator
                    .successors()
                    .iter()
                    .map(|s| s.index()),
            );
        }
    }
    seen
}

/// The prelude's items the pass names.
struct Prelude {
    /// `RcSpare`.
    spare: AdtId,
    /// `__rc_spare`.
    none: FnId,
    /// `__rc_unwrap_keep`.
    keep: FnId,
    /// `__rc_make_in`, or `__rc_make_in_checked`.
    make: (FnId, &'static str),
    /// `__rc_spare_free`.
    free: FnId,
}

impl Prelude {
    fn find(items: &ItemTree, checked: bool) -> Option<Prelude> {
        let Def::Adt(spare) = items
            .modules
            .get(ModuleId::PRELUDE)?
            .items
            .get("RcSpare")?
            .def
        else {
            return None;
        };
        let make = if checked {
            "__rc_make_in_checked"
        } else {
            "__rc_make_in"
        };
        Some(Prelude {
            spare,
            none: items.prelude_fn("__rc_spare")?,
            keep: items.prelude_fn("__rc_unwrap_keep")?,
            make: (items.prelude_fn(make)?, make),
            free: items.prelude_fn("__rc_spare_free")?,
        })
    }
}

/// Gives `body` a spare for each type it both takes out of an `Rc` and puts in one after
/// (the module's own text says how). `checked` says whether the program installs an allocator
/// (`alloc.with.1`), asked only of a body that is changed.
pub(crate) fn reuse(items: &ItemTree, body: &mut Body, checked: &mut dyn FnMut() -> bool) {
    // (block, what it calls, of which type)
    let sites: Vec<(usize, Site, Ty)> = body
        .blocks
        .iter()
        .enumerate()
        .filter(|(_, b)| !b.cleanup)
        .filter_map(|(i, b)| site(items, &b.terminator).map(|(s, t)| (i, s, t)))
        .collect();
    if !sites.iter().any(|s| s.1 == Site::Unwrap) || !sites.iter().any(|s| s.1 == Site::Make) {
        return;
    }
    // For each type: the calls to change.
    let mut types: Vec<(Ty, Vec<(usize, Site)>)> = Vec::new();
    for (b, _, ty) in sites.iter().filter(|s| s.1 == Site::Unwrap) {
        let after = reached(body, *b);
        let makes: Vec<usize> = sites
            .iter()
            .filter(|(m, s, t)| *s == Site::Make && t == ty && after[*m])
            .map(|s| s.0)
            .collect();
        if makes.is_empty() {
            continue;
        }
        let at = match types.iter().position(|(t, _)| t == ty) {
            Some(at) => at,
            None => {
                types.push((ty.clone(), Vec::new()));
                types.len() - 1
            }
        };
        let calls = &mut types[at].1;
        calls.push((*b, Site::Unwrap));
        for m in makes {
            if !calls.contains(&(m, Site::Make)) {
                calls.push((m, Site::Make));
            }
        }
    }
    if types.is_empty() {
        return;
    }
    let Some(prelude) = Prelude::find(items, checked()) else {
        return;
    };
    let mut pass = Pass {
        body,
        origins: Vec::new(),
        made: 0,
    };
    pass.made = pass.body.blocks.len();
    let spares: Vec<(Local, Ty)> = types
        .iter()
        .map(|(ty, _)| {
            let spare = items.adts[prelude.spare].ty_with(prelude.spare, vec![ty.clone()]);
            (pass.local(spare.clone()), spare)
        })
        .collect();
    for ((ty, calls), (spare, spare_ty)) in types.iter().zip(&spares) {
        for &(b, which) in calls {
            let lent = pass.lend(b, *spare, spare_ty);
            let (f, name) = match which {
                Site::Unwrap => (prelude.keep, "__rc_unwrap_keep"),
                Site::Make => prelude.make,
            };
            if let Terminator::Call {
                callee,
                name: n,
                args,
                ..
            } = &mut pass.body.blocks[b].terminator
            {
                *callee = Callee::Fn {
                    func: f,
                    args: vec![ty.clone()],
                };
                *n = name.to_string();
                args.push(lent);
            }
        }
    }
    for ((ty, _), (spare, spare_ty)) in types.iter().zip(&spares) {
        pass.free_at_exits(prelude.free, ty, *spare, spare_ty);
    }
    pass.begin(prelude.none, &types, &spares);
    let origins = std::mem::take(&mut pass.origins);
    lay_out(pass.body, &origins);
}

/// A body being changed.
struct Pass<'a> {
    body: &'a mut Body,
    /// For each block made, the block it is to follow.
    origins: Vec<usize>,
    /// How many blocks the body had.
    made: usize,
}

impl Pass<'_> {
    fn local(&mut self, ty: Ty) -> Local {
        self.body.locals.push(LocalDecl::temp(ty));
        Local(self.body.locals.len().fit::<u32>() - 1)
    }

    /// A `&mut` borrow of `spare`, made at the end of block `b`'s statements: the operand
    /// that gives it to a call.
    fn lend(&mut self, b: usize, spare: Local, spare_ty: &Ty) -> Operand {
        let lent = self.local(Ty::Ref(true, Arc::new(spare_ty.clone())));
        let block = &mut self.body.blocks[b];
        block.statements.push(Statement::Assign(
            Place::local(lent),
            Rvalue::Ref(true, Place::local(spare)),
        ));
        block.spans.push(block.terminator_span);
        block.nodes.push(block.terminator_node);
        Operand::Move(Place::local(lent))
    }

    /// A block made to follow block `origin`.
    fn block(&mut self, origin: usize, block: BasicBlock) -> BlockId {
        self.body.blocks.push(block);
        // One made for a block made follows what that one follows.
        let origin = match origin.checked_sub(self.made) {
            Some(i) => self.origins[i],
            None => origin,
        };
        self.origins.push(origin);
        BlockId(self.body.blocks.len().fit::<u32>() - 1)
    }

    /// Frees what `spare` holds before each terminator that leaves the body: the terminator
    /// goes to a block of its own, after a call of `free`.
    fn free_at_exits(&mut self, free: FnId, ty: &Ty, spare: Local, spare_ty: &Ty) {
        for b in 0..self.body.blocks.len() {
            let leaves = matches!(
                self.body.blocks[b].terminator,
                Terminator::Return | Terminator::Fail(_) | Terminator::Resume
            );
            if !leaves {
                continue;
            }
            let from = &self.body.blocks[b];
            let resumes = from.terminator == Terminator::Resume;
            let rest = BasicBlock {
                statements: Vec::new(),
                spans: Vec::new(),
                terminator: from.terminator.clone(),
                terminator_span: from.terminator_span,
                nodes: Vec::new(),
                terminator_node: from.terminator_node,
                cleanup: from.cleanup,
            };
            let rest = self.block(b, rest);
            let lent = self.lend(b, spare, spare_ty);
            let unit = self.local(Ty::Unit);
            if resumes {
                // Unwinding out of the call (it never does) would go on in the caller, not
                // come back to it.
                self.body.cleanups.push(rest);
                self.body.blocks[b].terminator_node = self.body.cleanups.len().fit::<u32>() - 1;
            }
            self.body.blocks[b].terminator = Terminator::Call {
                callee: Callee::Fn {
                    func: free,
                    args: vec![ty.clone()],
                },
                name: "__rc_spare_free".to_string(),
                args: vec![lent],
                dest: Place::local(unit),
                target: rest,
                on_error: None,
                range: TextRange::default(),
            };
        }
    }

    /// Each spare holding nothing before anything else runs: the entry block becomes the
    /// calls of `none`, one after another, and what it held follows them.
    fn begin(&mut self, none: FnId, types: &[(Ty, Vec<(usize, Site)>)], spares: &[(Local, Ty)]) {
        let first = self.body.blocks[0].clone();
        let span = (first.spans.first().copied()).unwrap_or(first.terminator_span);
        // Before the drop flags are made, so past every cleanup that reads one: unwinding out of
        // the calls (they never do) would go on in the caller, as out of the frees'.
        let node = (self.body.cleanups.len().checked_sub(1)).map_or(0, Fit::fit::<u32>);
        // The blocks in the order they run: the entry, one for each spare after the first,
        // then the entry's own code.
        let n = spares.len();
        let next = self.body.blocks.len().fit::<u32>();
        let moved = BlockId(next + n.fit::<u32>() - 1);
        for (i, ((ty, _), (spare, _))) in types.iter().zip(spares).enumerate() {
            let call = BasicBlock {
                statements: Vec::new(),
                spans: Vec::new(),
                terminator: Terminator::Call {
                    callee: Callee::Fn {
                        func: none,
                        args: vec![ty.clone()],
                    },
                    name: "__rc_spare".to_string(),
                    args: Vec::new(),
                    dest: Place::local(*spare),
                    target: BlockId(next + i.fit::<u32>()),
                    on_error: None,
                    range: TextRange::default(),
                },
                terminator_span: span,
                nodes: Vec::new(),
                terminator_node: node,
                cleanup: false,
            };
            if i == 0 {
                self.body.blocks[0] = call;
            } else {
                self.block(0, call);
            }
        }
        // An edge back to the entry goes to its code, not to the calls.
        for block in &mut self.body.blocks[1..] {
            for s in block.terminator.successors_mut() {
                if *s == BlockId(0) {
                    *s = moved;
                }
            }
        }
        let mut first = first;
        for s in first.terminator.successors_mut() {
            if *s == BlockId(0) {
                *s = moved;
            }
        }
        let at = self.block(0, first);
        debug_assert_eq!(at, moved);
    }
}
