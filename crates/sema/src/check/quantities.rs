//! What checking a body finds of its quantities (`crate::units`), which MIR, having no units,
//! is built by: the conversions, and what the methods, patterns and holes that name a unit do.

use std::collections::HashMap;

use moddil_syntax::ast::IntValue;

use super::units::ParseAs;
use crate::Ty;
use crate::hir::{ExprId, PatId};
use crate::units::UnitConv;

/// What the quantities of a body are found to do.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Quantities {
    convs: HashMap<ExprId, UnitConv>,
    passthrough: HashMap<ExprId, bool>,
    rescales: HashMap<ExprId, (i128, i128, bool, Option<Ty>)>,
    parses: HashMap<ExprId, (String, ParseAs)>,
    patterns: HashMap<PatId, (IntValue, Option<IntValue>)>,
    holes: HashMap<ExprId, String>,
}

impl Quantities {
    /// The conversion of `e`'s value to another unit, if it is converted (`unit.conv.1`).
    pub fn conv(&self, e: ExprId) -> Option<&UnitConv> {
        self.convs.get(&e)
    }

    /// For a method call on a quantity whose value is its receiver's (`to_unit`, `value_in`,
    /// `with_unit`, `per_radian`; `unit.to.1`): whether the receiver is read through a borrow.
    pub fn passthrough(&self, e: ExprId) -> Option<bool> {
        self.passthrough.get(&e).copied()
    }

    /// For `x.to_unit::<[u]>(mode)` on an integer quantity (`unit.to.1`): its factor `n / d`,
    /// whether `x` is read through a borrow, and its number type if that is not `int`.
    pub fn rescale(&self, e: ExprId) -> Option<(i128, i128, bool, Option<Ty>)> {
        self.rescales.get(&e).cloned()
    }

    /// For `s.parse_quantity::<q>()` (`unit.parse.1`): the table of the units it reads, and
    /// what it reads the number as.
    pub fn parse(&self, e: ExprId) -> Option<&(String, ParseAs)> {
        self.parses.get(&e)
    }

    /// For a hole written with its own unit, `{x:[_]}` (`unit.fmt.2`): the text written after
    /// it, a space and the unit, if it has one.
    pub fn hole(&self, hole: ExprId) -> Option<&str> {
        self.holes.get(&hole).map(String::as_str)
    }

    /// Integer pattern `p`'s value (or a range's low bound) `v`, in its scrutinee's unit if it
    /// is written with one (`unit.pat.1`).
    pub fn pat_int(&self, p: PatId, v: IntValue) -> IntValue {
        self.patterns.get(&p).map_or(v, |x| x.0)
    }

    /// Range pattern `p`'s high bound `hi`, in its scrutinee's unit (`unit.pat.1`).
    pub fn pat_hi(&self, p: PatId, hi: Option<IntValue>) -> Option<IntValue> {
        self.patterns.get(&p).map_or(hi, |x| x.1)
    }

    pub(super) fn set_conv(&mut self, e: ExprId, conv: UnitConv) {
        self.convs.insert(e, conv);
    }

    pub(super) fn set_passthrough(&mut self, e: ExprId, through: bool) {
        self.passthrough.insert(e, through);
    }

    /// As [`Quantities::rescale`] gives it.
    pub(super) fn set_rescale(
        &mut self,
        e: ExprId,
        (n, d): (i128, i128),
        through: bool,
        sized: Option<Ty>,
    ) {
        self.rescales.insert(e, (n, d, through, sized));
    }

    pub(super) fn set_parse(&mut self, e: ExprId, table: String, how: ParseAs) {
        self.parses.insert(e, (table, how));
    }

    pub(super) fn set_hole(&mut self, hole: ExprId, text: String) {
        self.holes.insert(hole, text);
    }

    /// The value of pattern `p` in its scrutinee's unit: a literal's, or a range's bounds.
    pub(super) fn set_pattern(&mut self, p: PatId, lo: IntValue, hi: Option<IntValue>) {
        self.patterns.insert(p, (lo, hi));
    }
}
