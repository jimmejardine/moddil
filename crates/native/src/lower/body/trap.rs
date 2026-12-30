//! Sites and statuses: a check that fails, a trap that ends the run, unwinding.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use moddil_mir::{Terminator, TrapClass};
use moddil_rt::RtFn;
use moddil_rt::unwind::{ABORT, UNWIND};
use moddil_syntax::TextRange;

use super::Lower;
use crate::backend::Target;
use crate::lower::Site;
use crate::lower::abi::{Pass, zero};
use crate::lower::clif;

/// A path out of a function that its code shares: each is a few instructions and a call of
/// the runtime's, and a function has a check that fails or a call at most of its statements,
/// so one copy of each, jumped to, keeps the code and the lowering's work small.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ColdPath {
    /// Throws the exception of this status, [`ABORT`] or [`UNWIND`], from this frame.
    Throw(u8),
    /// Records a trap at the site that is the block's parameter with this function of the
    /// runtime's, then leaves as the status says: unwinding goes on at this cleanup block,
    /// or in the caller.
    Trap(RtFn, Option<ir::Block>),
    /// As `Trap`, for the call too deep at the site that is the block's parameter.
    TooDeep(Option<ir::Block>),
}

/// The shared paths out of the function being lowered: each one's block, made the first time
/// it is jumped to and filled once the body is lowered.
///
/// A block's code has the source location of the code that jumps to it, where all of it is
/// from one place: a debugger then shows the failing statement's line for the frame that
/// called the runtime. A block jumped to from several places has the function's own, not
/// the line of whichever statement was lowered last.
///
/// Where the function's lines are kept for a line table ([`ColdPaths::by_line`]), a path is
/// shared only by the code of one place, a statement's: each statement that can trap has its
/// own call of the runtime, and its own throw after it, so the frame that trapped is at the
/// line that failed in both.
#[derive(Default)]
pub(super) struct ColdPaths {
    blocks: Vec<Shared>,
    /// The function's own source location (its name's), or the default one.
    pub(super) own: ir::SourceLoc,
    /// Whether a path is shared only by code of one source location: so
    /// where a line table is written, which a debugger reads the trap's line from. Other code
    /// (run in process, or an object without line tables) has one block a path.
    pub(super) by_line: bool,
    /// Whether any path was asked for: whether the function can leave by one.
    pub(super) used: bool,
}

/// A shared path's block.
struct Shared {
    path: ColdPath,
    block: ir::Block,
    /// Where the code that jumps to it is from; the function's own once two places differ.
    loc: ir::SourceLoc,
    filled: bool,
}

impl ColdPaths {
    /// The block of `path`, to jump to (with the site, for a path that takes one) from code
    /// whose source location is `loc`.
    fn block(
        &mut self,
        b: &mut cranelift_frontend::FunctionBuilder<'_>,
        path: ColdPath,
        loc: ir::SourceLoc,
    ) -> ir::Block {
        self.used = true;
        let apart = self.by_line;
        if let Some(s) = self
            .blocks
            .iter_mut()
            .find(|s| s.path == path && (!apart || s.loc == loc))
        {
            if s.loc != loc {
                s.loc = self.own;
            }
            return s.block;
        }
        let block = b.create_block();
        b.set_cold_block(block);
        if !matches!(path, ColdPath::Throw(_)) {
            b.append_block_param(block, types::I32);
        }
        self.blocks.push(Shared {
            path,
            block,
            loc,
            filled: false,
        });
        block
    }

    /// A path whose block is still to fill, with where its code is from. The paths that
    /// throw are last: filling another jumps to them, and so says where they are from.
    fn unfilled(&mut self) -> Option<(ColdPath, ir::Block, ir::SourceLoc)> {
        let throws = |s: &Shared| matches!(s.path, ColdPath::Throw(_));
        let k = self
            .blocks
            .iter()
            .position(|s| !s.filled && !throws(s))
            .or_else(|| self.blocks.iter().position(|s| !s.filled))?;
        let s = &mut self.blocks[k];
        s.filled = true;
        Some((s.path, s.block, s.loc))
    }
}

impl<M: Target> Lower<'_, '_, '_, M> {
    // ----- sites and traps -------------------------------------------------------------------

    /// Fills the blocks of the shared paths the body's code jumps to ([`ColdPaths`]), once it
    /// is lowered.
    pub(super) fn cold_paths(&mut self) -> Result<(), String> {
        while let Some((path, block, loc)) = self.cold.unfilled() {
            self.b.switch_to_block(block);
            self.loc = loc;
            self.b.set_srcloc(loc);
            match path {
                ColdPath::Throw(status) => {
                    let s = self.b.ins().iconst(types::I8, i64::from(status));
                    let ptr = self.ptr();
                    let fp = crate::lower::unwind::frame_address::<M>(&mut self.b, ptr);
                    self.rt_call(RtFn::Throw, &[s, fp]);
                    // The runtime goes on at a handler, never here.
                    self.b.ins().trap(ir::TrapCode::unwrap_user(1));
                }
                ColdPath::Trap(rt, cleanup) => {
                    let site = self.b.block_params(block)[0];
                    let status = self.rt_call(rt, &[site]).expect("a status");
                    self.left(status, cleanup);
                }
                ColdPath::TooDeep(cleanup) => {
                    let site = self.b.block_params(block)[0];
                    let tracked = self.b.ins().iconst(types::I8, i64::from(self.tracked));
                    let status = self
                        .rt_call(RtFn::TooDeep, &[site, tracked])
                        .expect("a status");
                    self.left(status, cleanup);
                }
            }
        }
        Ok(())
    }

    /// Ends the block after a status other than 0 or 2: 3 unwinds, at `cleanup` or else on in
    /// the caller; anything else (a trap) ends the run.
    fn left(&mut self, status: ir::Value, cleanup: Option<ir::Block>) {
        let unwind = match cleanup {
            Some(block) => block,
            None => self
                .cold
                .block(&mut self.b, ColdPath::Throw(UNWIND), self.loc),
        };
        let abort = self
            .cold
            .block(&mut self.b, ColdPath::Throw(ABORT), self.loc);
        let is = self.b.ins().icmp_imm_s(IntCC::Equal, status, 3);
        self.b.ins().brif(is, unwind, &[], abort, &[]);
    }

    /// Ends the block at a call one frame too deep, at site `site`: the runtime records the
    /// trap, and the frame is left as its status says.
    pub(super) fn too_deep(&mut self, site: u32) {
        let cleanup = self.cleanup();
        let block = self
            .cold
            .block(&mut self.b, ColdPath::TooDeep(cleanup), self.loc);
        let site = self.b.ins().iconst(types::I32, i64::from(site));
        self.b.ins().jump(block, &[ir::BlockArg::Value(site)]);
    }

    /// A new site, and its number as a constant.
    pub(super) fn site(&mut self, s: Site) -> ir::Value {
        self.c.sites.push(s);
        let n = (self.c.sites.len() - 1) as i64;
        self.b.ins().iconst(types::I32, n)
    }

    /// Records a trap at `site` and returns the trapped status.
    pub(super) fn trap(&mut self, class: TrapClass, range: TextRange) -> Result<(), String> {
        self.trap_in(class, self.file, range)
    }

    /// As [`Lower::trap`], at `range` of file `file`.
    pub(super) fn trap_in(
        &mut self,
        class: TrapClass,
        file: u32,
        range: TextRange,
    ) -> Result<(), String> {
        let (file, range) = match self.in_call {
            Some(call) => (self.file, call),
            None => (file, range),
        };
        // A broken precondition is the caller's, wherever it is checked: but the code of a
        // call put in place has its caller's place already, the call's.
        let tracked = self.tracked || (class == TrapClass::Precondition && self.in_call.is_none());
        self.trap_site(class, file, range, tracked)
    }

    /// A trap of kind `class` reported at `range` of file `file` and nowhere else, whatever
    /// code this is: a kernel's check that failed on the GPU, which is reported where the
    /// kernel's source makes it (`gpu.trap.1`), not where the code that learnt of it is.
    pub(super) fn trap_there(
        &mut self,
        class: TrapClass,
        file: u32,
        range: TextRange,
    ) -> Result<(), String> {
        self.trap_site(class, file, range, false)
    }

    /// Records a trap of kind `class` at `range` of file `file`, in tracked code or not, and
    /// returns the trapped status.
    fn trap_site(
        &mut self,
        class: TrapClass,
        file: u32,
        range: TextRange,
        tracked: bool,
    ) -> Result<(), String> {
        self.c.sites.push(Site::Trap(class, file, range));
        // A trap no isolated scope takes says so in its site's top bit, which the runtime
        // takes off (`moddil_rt::UNCONTAINED`).
        let mut n = (self.c.sites.len() - 1) as u32;
        if class.ends_the_program() {
            n |= moddil_rt::UNCONTAINED;
        }
        let site = self.b.ins().iconst(types::I32, i64::from(n));
        let rt = if tracked {
            RtFn::TrapTracked
        } else {
            RtFn::Trap
        };
        let cleanup = self.cleanup();
        let block = self
            .cold
            .block(&mut self.b, ColdPath::Trap(rt, cleanup), self.loc);
        self.b.ins().jump(block, &[ir::BlockArg::Value(site)]);
        Ok(())
    }

    /// Goes on after `status` if it is 0; otherwise passes it on, as [`Lower::not_returned`].
    pub(super) fn passed_on(&mut self, status: ir::Value) -> Result<(), String> {
        let ok = self.b.create_block();
        let not = self.b.create_block();
        self.b.ins().brif(status, not, &[], ok, &[]);
        self.b.switch_to_block(not);
        self.not_returned(status)?;
        self.b.switch_to_block(ok);
        Ok(())
    }

    /// After a status other than 0 or 2: 3 unwinds from here, anything else (a trap) ends the
    /// frame, as [`Lower::give_up`] says.
    pub(super) fn not_returned(&mut self, status: ir::Value) -> Result<(), String> {
        let cleanup = self.cleanup();
        self.left(status, cleanup);
        Ok(())
    }

    /// Unwinds from the point being lowered: its cleanup code, which ends by unwinding on in
    /// the caller; or, with none, on in the caller from here.
    pub(super) fn unwind(&mut self) -> Result<(), String> {
        match self.cleanup() {
            Some(block) => {
                self.cold.used = true;
                self.b.ins().jump(block, &[]);
                Ok(())
            }
            None => self.give_up(UNWIND),
        }
    }

    /// The cleanup code that unwinding from the point being lowered runs, if it does anything
    /// but unwind on in the caller.
    pub(super) fn cleanup(&self) -> Option<ir::Block> {
        if self.body.cleanups.is_empty() {
            return None;
        }
        let (b, k) = self.point;
        let mut target = self.body.cleanup_at(b, k).index();
        // A block that only resumes in the caller does nothing.
        loop {
            let bb = &self.body.blocks[target];
            match bb.terminator {
                Terminator::Goto(next) if bb.statements.is_empty() => target = next.index(),
                Terminator::Resume if bb.statements.is_empty() => return None,
                _ => break,
            }
        }
        self.blocks.get(target).copied().flatten()
    }

    /// Ends this frame by throwing an exception of `status`: [`ABORT`], a trap that ends the
    /// run, which runs no cleanup; or [`UNWIND`], unwinding on in the caller. (The runtime's
    /// `throw`: natively it walks the frames; WASM's translation throws WASM's exception.)
    pub(super) fn give_up(&mut self, status: u8) -> Result<(), String> {
        let block = self
            .cold
            .block(&mut self.b, ColdPath::Throw(status), self.loc);
        self.b.ins().jump(block, &[]);
        Ok(())
    }

    /// Returns status 2, failed, with a zero result (the caller does not read it).
    pub(super) fn return_failed(&mut self) -> Result<(), String> {
        let s = self.b.ins().iconst(types::I8, 2);
        let mut rets = vec![s];
        let ret = self.body.locals[0].ty.clone();
        match self.c.pass(&ret)? {
            Pass::Scalar(t) => rets.push(zero(&mut self.b, clif(t))),
            Pass::Words(ts) => {
                for t in ts {
                    rets.push(zero(&mut self.b, clif(t)));
                }
            }
            Pass::Nothing | Pass::Indirect => {}
        }
        self.b.ins().return_(&rets);
        Ok(())
    }

    /// Branches to `fail` (a trap of `class` at the call) unless `ok`.
    pub(super) fn check(
        &mut self,
        ok: ir::Value,
        class: TrapClass,
        range: TextRange,
    ) -> Result<(), String> {
        let good = self.b.create_block();
        let bad = self.b.create_block();
        self.b.ins().brif(ok, good, &[], bad, &[]);
        self.b.switch_to_block(bad);
        self.trap(class, range)?;
        self.b.switch_to_block(good);
        Ok(())
    }
}
