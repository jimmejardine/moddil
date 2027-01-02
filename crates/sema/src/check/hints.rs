//! What is known of an expression before it is checked, from where it is written: the type a
//! closure is written for, the unit a sum is wanted in. Each is given for one expression, and is
//! seen by the check of that expression alone.

use crate::hir::ExprId;
use crate::units::UnitTy;
use crate::{Seen, Ty};

/// What is known of the expressions about to be checked.
#[derive(Default)]
pub(super) struct Hints {
    /// A closure: the type expected where it is.
    pub closure: Hint<Ty>,
    /// A closure passed to a call whose result is expected to be a `Box<dyn Fn…>`: that `dyn`
    /// type, which gives the closure's parameters their types.
    pub boxed: Hint<Ty>,
    /// A closure that is a method, an anonymous impl's or a selectable function's rest: its
    /// parameters' types and its result's.
    pub method: Hint<(Vec<Ty>, Ty)>,
    /// A closure that is such a method, or a selectable function's receiver: what its callers see
    /// of its parameters, and whether it is called once (`view.borrow.2`, `view.borrow.7`).
    pub seen: Hint<(Vec<Seen>, bool)>,
    /// A struct, variant, tuple or array built where a type holding an error set is expected,
    /// or, as a call's result may be too, one holding a refinement: that type, from which its
    /// parts take theirs (`err.set.2`, `refine.lit.1`).
    pub built: Hint<Ty>,
    /// A sum or difference checked against a quantity type: that type's unit, which its operands
    /// are converted to (`unit.op.add.1`).
    pub sum: Hint<UnitTy>,
}

/// What is known of one expression.
pub(super) struct Hint<T>(Option<(ExprId, T)>);

impl<T> Default for Hint<T> {
    fn default() -> Hint<T> {
        Hint(None)
    }
}

impl<T> Hint<T> {
    /// `known` is known of `e`, and what was of another expression is forgotten.
    pub(super) fn set(&mut self, e: ExprId, known: T) {
        self.0 = Some((e, known));
    }

    /// What is known of `e`, which is then forgotten.
    pub(super) fn take(&mut self, e: ExprId) -> Option<T> {
        self.0.take_if(|(x, _)| *x == e).map(|(_, known)| known)
    }

    /// What is known of `e`.
    pub(super) fn get(&self, e: ExprId) -> Option<&T> {
        (self.0.as_ref()).and_then(|(x, known)| (*x == e).then_some(known))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use la_arena::RawIdx;

    #[test]
    fn a_hint_is_for_its_expression_alone_and_taken_once() {
        let [a, b] = [1, 2].map(|i| ExprId::from_raw(RawIdx::from_u32(i)));
        let mut hint = Hint::default();
        hint.set(a, "a");
        assert_eq!((hint.take(b), hint.get(b)), (None, None));
        assert_eq!((hint.take(a), hint.take(a)), (Some("a"), None));
        hint.set(a, "a");
        hint.set(b, "b");
        assert_eq!((hint.get(a), hint.get(b)), (None, Some(&"b")));
    }
}
