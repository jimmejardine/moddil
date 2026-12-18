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

impl<M: Target> Lower<'_, '_, '_, M> {
    // ----- sites and traps -------------------------------------------------------------------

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
        let site = self.site(Site::Trap(class, file, range));
        // A broken precondition is the caller's, wherever it is checked.
        let rt = if self.tracked || class == TrapClass::Precondition {
            RtFn::TrapTracked
        } else {
            RtFn::Trap
        };
        let status = self.rt_call(rt, &[site]).expect("a status");
        self.not_returned(status)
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
        let unwind = self.b.create_block();
        let trapped = self.b.create_block();
        let is = self.b.ins().icmp_imm_s(IntCC::Equal, status, 3);
        self.b.ins().brif(is, unwind, &[], trapped, &[]);
        self.b.switch_to_block(trapped);
        self.give_up(ABORT)?;
        self.b.switch_to_block(unwind);
        self.unwind()
    }

    /// Unwinds from the point being lowered: its cleanup code, which ends by unwinding on in
    /// the caller; or, with none, on in the caller from here.
    pub(super) fn unwind(&mut self) -> Result<(), String> {
        match self.cleanup() {
            Some(block) => {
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

    /// Ends this frame with `status`: [`ABORT`], a trap that ends the run, which runs no
    /// cleanup; or [`UNWIND`], unwinding on in the caller. Where code unwinds by exceptions
    /// ([`Target::UNWINDS`]), it throws one; elsewhere it returns the status, which the caller
    /// passes on.
    pub(super) fn give_up(&mut self, status: u8) -> Result<(), String> {
        if !M::UNWINDS {
            return self.return_status(i64::from(status));
        }
        let s = self.b.ins().iconst(types::I8, i64::from(status));
        let ptr = self.ptr();
        let fp = self.b.ins().get_frame_pointer(ptr);
        self.rt_call(RtFn::Throw, &[s, fp]);
        // The runtime goes on at a handler, never here.
        self.b.ins().trap(ir::TrapCode::unwrap_user(1));
        Ok(())
    }

    /// Returns `status`, with a zero result (the caller does not read it).
    pub(super) fn return_status(&mut self, status: i64) -> Result<(), String> {
        let s = self.b.ins().iconst(types::I8, status);
        let mut rets = vec![s];
        let ret = self.tys[0].clone();
        match self.c.pass(&ret)? {
            Pass::Scalar(t) => rets.push(zero(&mut self.b, t)),
            Pass::Words(ts) => {
                for t in ts {
                    rets.push(zero(&mut self.b, t));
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
