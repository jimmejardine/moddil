//! Traps (`gpu.trap.1`): a check that fails writes its site to its tile's trap word
//! (`gpu.trap.2`), and the instance stops, each function returning to its caller, which returns
//! in turn. The host reads the words back and traps there, on the CPU, naming the tile.

use moddil_mir::{Operand, TrapClass};
use moddil_syntax::TextRange;
use naga::{AtomicFunction, Expression, Literal, Statement as S, UnaryOperator};

use super::FnLowering;
use crate::structure::Exit;

impl FnLowering<'_, '_, '_> {
    /// A check: if `cond` is not `expected`, a trap of kind `class` at `range`.
    pub(super) fn assert(
        &mut self,
        cond: &Operand,
        expected: bool,
        class: TrapClass,
        range: TextRange,
    ) -> Result<(), String> {
        let c = self.operand(cond)?.ok_or("a condition")?;
        let fails = if expected {
            self.w.emit(Expression::Unary {
                op: UnaryOperator::LogicalNot,
                expr: c,
            })
        } else {
            c
        };
        self.when(fails, |f| {
            f.trap_here(class, range);
            f.return_value();
        });
        Ok(())
    }

    /// A block that ends in a trap of kind `class`, where the statement being lowered is.
    pub(super) fn abort(&mut self, class: TrapClass) -> Exit {
        let range = self.l.at.map_or_else(TextRange::default, |(_, r)| r);
        self.trap_here(class, range);
        Exit::Abort(self.var_value(0))
    }

    /// A trap of kind `class` at `range`, or, in tracked code, where it was called from: its
    /// site in the tile's trap word (the greatest, if several of the tile's threads trap), and
    /// this instance has trapped.
    pub(super) fn trap_here(&mut self, class: TrapClass, range: TextRange) {
        let g = self.l.bindings;
        let site = self.l.sites.len() as u32;
        let (src, range) = self.tracked.unwrap_or((self.body.src, range));
        self.sited |= self.tracked.is_some();
        self.l.sites.push((class, src, range));
        let base = self.w.global(g.trap);
        let tile = self.w.global_value(g.tile);
        let word = self.w.emit(Expression::Access { base, index: tile });
        let value = self.w.lit(Literal::U32(site + 1));
        self.w.push(S::Atomic {
            pointer: word,
            fun: AtomicFunction::Max,
            value,
            result: None,
        });
        let trapped = self.w.global(g.trapped);
        let yes = self.w.lit(Literal::Bool(true));
        self.w.store(trapped, yes);
    }

    /// After a call: this function stops too if the callee trapped.
    pub(super) fn after_call(&mut self) {
        let trapped = self.w.global_value(self.l.bindings.trapped);
        self.when(trapped, Self::return_value);
    }
}
