//! Sites and statuses: a check that fails, a trap that ends the run, unwinding.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use moddil_lower::{Emit, Ir};
use moddil_mir::CompileError;
use moddil_rt::RtFn;
use moddil_rt::unwind::{ABORT, UNWIND};
use moddil_syntax::TextRange;

use super::Lower;
use crate::backend::Target;
use crate::lower::Site;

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
pub(super) struct ColdPaths {
    blocks: Vec<Shared>,
    /// The function's own source location (its name's), or the default one.
    pub(super) own: ir::SourceLoc,
    /// Whether a path is shared only by code of one source location: so
    /// where a line table is written, which a debugger reads the trap's line from. Other code
    /// (run in process, or an object without line tables) has one block a path.
    by_line: bool,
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
    /// None yet, of a function whose own source location is `own`; a path is shared only by
    /// code of one source location if `by_line`.
    pub(super) fn new(own: ir::SourceLoc, by_line: bool) -> Self {
        ColdPaths {
            blocks: Vec::new(),
            own,
            by_line,
            used: false,
        }
    }

    /// The block of `path`, to jump to (with the site, for a path that takes one) from code
    /// whose source location is `loc`.
    pub(super) fn block(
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
    pub(super) fn cold_paths(&mut self) -> Result<(), CompileError> {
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
                    let tracked = self.b.ins().iconst(types::I8, i64::from(self.cx.tracked));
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
    pub(super) fn left(&mut self, status: ir::Value, cleanup: Option<ir::Block>) {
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
        let site = self.c.site_value(&mut self.b, site);
        self.b.ins().jump(block, &[ir::BlockArg::Value(site)]);
    }

    /// The cleanup code that unwinding from the point being lowered runs, if it does anything
    /// but unwind on in the caller.
    pub(super) fn cleanup(&self) -> Option<ir::Block> {
        self.cx.cleanup().and_then(|b| self.blocks[b])
    }

    /// Counts a call of a Moddil function at `range`, so that recursion without end traps:
    /// inline, in a word of the task's, the runtime called only for the call too deep. Gives
    /// the call's site and the count to take it off, where the call is made.
    pub(super) fn count_call(&mut self, range: TextRange) -> (u32, crate::lower::frames::Count) {
        let range = self.cx.in_call.unwrap_or(range);
        let site = self.number_site(Site::Call(self.cx.file, range, self.cx.tracked));
        let frames = self.c.frames;
        let tracked = self.cx.tracked;
        // A call is a safe point too: where the body has them, its depth is compared with
        // the limit word, which is 0 when the task is to give way, and the runtime says which.
        let limit = match self.limit() {
            Some(at) => Some((at, self.import(self.c.rt.func(RtFn::AtLimit)))),
            None => None,
        };
        let base = self
            .c
            .part
            .as_ref()
            .map(crate::lower::units::Part::site_base);
        let (counting, refused) = frames.call(
            &mut self.c.module,
            &mut self.b,
            &|module, b| crate::lower::units::site_value(module, b, base, site),
            tracked,
            limit,
        );
        match refused {
            // The runtime was called for it already (by the module's function that counts,
            // or at the limit word), and recorded a trap.
            Some(status) => self.not_returned(status),
            None => self.too_deep(site),
        }
        (site, counting.made(&mut self.c.module, &mut self.b))
    }
}
