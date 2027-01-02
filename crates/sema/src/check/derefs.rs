//! The values a body reaches through `Deref`: a method's receiver, a field's struct, and a
//! borrow used as one of what it dereferences to.

use std::collections::HashMap;

use super::Callee;
use crate::Ty;
use crate::hir::ExprId;

/// What gives each value a body reaches through `Deref`: its `deref` or `deref_mut`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Derefs {
    methods: HashMap<ExprId, Callee>,
    coercions: HashMap<ExprId, (Callee, Ty)>,
    fields: HashMap<ExprId, (Callee, Ty)>,
}

impl Derefs {
    /// For a method call whose receiver is reached through `Deref` (`expr.method.deref.1`):
    /// what gives it.
    pub fn method(&self, e: ExprId) -> Option<&Callee> {
        self.methods.get(&e)
    }

    /// For an expression, a borrow, converted to a borrow of what it dereferences to
    /// (`type.deref.coerce.1`): what converts it, and the borrow type it gives.
    pub fn coercion(&self, e: ExprId) -> Option<&(Callee, Ty)> {
        self.coercions.get(&e)
    }

    /// For a field expression whose struct is reached through `Deref` (`expr.field.deref.1`):
    /// what gives it, and its type.
    pub fn field(&self, e: ExprId) -> Option<&(Callee, Ty)> {
        self.fields.get(&e)
    }

    pub(super) fn set_method(&mut self, e: ExprId, callee: Callee) {
        self.methods.insert(e, callee);
    }

    pub(super) fn set_coercion(&mut self, e: ExprId, callee: Callee, to: Ty) {
        self.coercions.insert(e, (callee, to));
    }

    pub(super) fn set_field(&mut self, e: ExprId, callee: Callee, target: Ty) {
        self.fields.insert(e, (callee, target));
    }

    /// Replaces each type recorded by what `f` gives for it.
    pub(super) fn replace_types(&mut self, f: &mut impl FnMut(&Ty) -> Ty) {
        for c in self.methods.values_mut() {
            *c = c.map(f);
        }
        for (c, t) in (self.coercions.values_mut()).chain(self.fields.values_mut()) {
            *c = c.map(f);
            *t = f(t);
        }
    }
}
