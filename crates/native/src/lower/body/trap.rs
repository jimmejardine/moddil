//! Sites and statuses: a check that fails, a trap passed on, unwinding.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use cranelift_module::Module;
use moddil_mir::TrapClass;
use moddil_rt::RtFn;
use moddil_syntax::TextRange;

use super::Lower;
use crate::lower::Site;
use crate::lower::abi::Pass;

impl<M: Module> Lower<'_, '_, '_, M> {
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
            self.c.rt.func(RtFn::TrapTracked)
        } else {
            self.c.rt.func(RtFn::Trap)
        };
        let f = self.c.module.declare_func_in_func(rt, self.b.func);
        let call = self.b.ins().call(f, &[site]);
        let status = self.b.inst_results(call)[0];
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

    /// After a status other than 0 or 2: 3 unwinds from here, anything else (a trap) is passed
    /// on.
    pub(super) fn not_returned(&mut self, status: ir::Value) -> Result<(), String> {
        let unwind = self.b.create_block();
        let trapped = self.b.create_block();
        let is = self.b.ins().icmp_imm_s(IntCC::Equal, status, 3);
        self.b.ins().brif(is, unwind, &[], trapped, &[]);
        self.b.switch_to_block(trapped);
        self.return_status(1)?;
        self.b.switch_to_block(unwind);
        self.unwind()
    }

    /// Unwinds from the point being lowered: its cleanup code, which ends by returning 3.
    pub(super) fn unwind(&mut self) -> Result<(), String> {
        if self.body.cleanups.is_empty() {
            return self.return_status(3);
        }
        let (b, k) = self.point;
        let target = self.body.cleanup_at(b, k);
        match self.blocks.get(target.index()).copied().flatten() {
            Some(block) => {
                self.b.ins().jump(block, &[]);
                Ok(())
            }
            None => self.return_status(3),
        }
    }

    /// Returns `status`, with a zero result (the caller does not read it).
    pub(super) fn return_status(&mut self, status: i64) -> Result<(), String> {
        let s = self.b.ins().iconst(types::I8, status);
        let mut rets = vec![s];
        let ret = self.tys[0].clone();
        match self.c.pass(&ret)? {
            Pass::Scalar(t) => rets.push(self.zero(t)),
            Pass::Words(ts) => {
                for t in ts {
                    rets.push(self.zero(t));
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
