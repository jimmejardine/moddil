//! Method dispatch: whether a kind of value implements a trait, and which method a call on it
//! runs: an impl's, a trait's default, a derived one, or the built-in copy.

use moddil_syntax::ast::{self, AstNode};

use super::{Method, Program};
use crate::value::Head;

impl Program {
    /// Whether values of kind `head` implement trait `name`: by an impl, a derive, or (for
    /// `Clone` and `Copy`) built in.
    pub(crate) fn implements(&self, head: &Head, name: &str) -> bool {
        // A refinement's impls of its own, then its base's (`refine.own.1`).
        if let Head::Refined(_, base) = head {
            return self.owns(head, name) || self.implements(base, name);
        }
        // A borrow of a `Buf` is a slice too.
        if *head == Head::Buf && self.implements(&Head::Array, name) {
            return true;
        }
        if self
            .impls
            .iter()
            .any(|i| (i.head == *head || i.blanket) && i.trait_.as_deref() == Some(name))
        {
            return true;
        }
        match head {
            Head::Adt(ty) => self.derives(ty).iter().any(|d| d == name),
            Head::Ref | Head::Tuple(_) | Head::Unit | Head::Array => {
                matches!(name, "Clone" | "Copy")
            }
            _ => false,
        }
    }

    /// The traits struct or enum `ty` derives: what `read` gives a tagged literal's fields as
    /// derives the compiled struct's (`comptime.tag.fields.1`), though it has no item here.
    fn derives(&self, ty: &str) -> &[String] {
        static FIELDS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
        if ty == crate::machine::FIELDS {
            return FIELDS
                .get_or_init(|| ["Clone", "Debug", "PartialEq"].map(str::to_string).to_vec());
        }
        self.adts.get(ty).map_or(&[], |a| a.derives.as_slice())
    }

    /// The methods called `name` that values of kind `head` have, in the order they are
    /// chosen (`expr.method.1`): an inherent impl's, then a trait's (from an impl, a derive, or
    /// the trait's default).
    pub(crate) fn methods(&self, head: &Head, name: &str) -> Vec<Method> {
        if let Head::Refined(_, base) = head {
            let mut out = self.own_methods(head, name);
            out.extend(self.methods(base, name));
            return out;
        }
        if *head == Head::Buf {
            let mut out = self.methods_of(head, name);
            out.extend(self.methods_of(&Head::Array, name));
            return out;
        }
        self.methods_of(head, name)
    }

    /// The functions called `name` that a type `head` has, as `Type::name` names them: one
    /// without `self` first, if a method shares its name (`item.impl.same-name.1`).
    pub(crate) fn type_fns(&self, head: &Head, name: &str) -> Vec<Method> {
        let mut out = match head {
            Head::Refined(..) => self.own_methods(head, &format!("{name} fn")),
            _ => self.methods_of(head, &format!("{name} fn")),
        };
        out.extend(self.methods(head, name));
        out
    }

    /// Whether refinement `head` has an impl of its own of trait `name`.
    fn owns(&self, head: &Head, name: &str) -> bool {
        self.impls
            .iter()
            .any(|i| same_refinement(&i.head, head) && i.trait_.as_deref() == Some(name))
    }

    /// The methods called `name` of refinement `head`'s own impls: its inherent ones, then its
    /// traits' (an impl's, or the trait's default).
    fn own_methods(&self, head: &Head, name: &str) -> Vec<Method> {
        let mut out = Vec::new();
        for traits in [false, true] {
            for (k, i) in self.impls.iter().enumerate() {
                if i.trait_.is_some() == traits
                    && same_refinement(&i.head, head)
                    && let Some(f) = i.methods.get(name)
                {
                    out.push(Method::Code(f.clone(), Some(k)));
                }
            }
        }
        for (tname, t) in &self.traits {
            if let Some(f) = t.methods.get(name)
                && f.node.body().is_some()
                && self.owns(head, tname)
                && !out.iter().any(|m| matches!(m, Method::Code(_, Some(k)) if self.impls[*k].trait_.as_deref() == Some(tname)))
            {
                out.push(Method::Code(f.clone(), None));
            }
        }
        out
    }

    fn methods_of(&self, head: &Head, name: &str) -> Vec<Method> {
        let mut out = Vec::new();
        for (k, i) in self.impls.iter().enumerate() {
            if i.trait_.is_none()
                && i.head == *head
                && let Some(f) = i.methods.get(name)
            {
                out.push(Method::Code(f.clone(), Some(k)));
            }
        }
        for (k, i) in self.impls.iter().enumerate() {
            if i.trait_.is_some()
                && (i.head == *head || i.blanket)
                && let Some(f) = i.methods.get(name)
            {
                out.push(Method::Code(f.clone(), Some(k)));
            }
        }
        // A tagged literal's wrapper has no type of its own here (`comptime.tag.fields.1`).
        if let Head::Adt(ty) = head {
            for d in self.derives(ty) {
                let provides = matches!(
                    (d.as_str(), name),
                    ("Clone", "clone")
                        | ("PartialEq", "eq")
                        | ("PartialOrd", "partial_cmp")
                        | ("Ord", "cmp")
                        | ("Hash", "hash")
                        | ("Debug", "fmt")
                        | ("Default", "default")
                );
                if provides {
                    out.push(Method::Derived(d.clone()));
                }
            }
        }
        if name == "clone" && matches!(head, Head::Ref | Head::Tuple(_) | Head::Unit | Head::Array)
        {
            out.push(Method::Copy);
        }
        for (tname, t) in &self.traits {
            if let Some(f) = t.methods.get(name)
                && f.node.body().is_some()
                && self.implements(head, tname)
                && !out.iter().any(|m| matches!(m, Method::Code(g, Some(k)) if g.node == f.node || self.impls[*k].trait_.as_deref() == Some(tname)))
            {
                out.push(Method::Code(f.clone(), None));
            }
        }
        out
    }

    /// The method called `name` of trait `tr` for values of kind `head`.
    pub(crate) fn trait_method(&self, tr: &str, head: &Head, name: &str) -> Option<Method> {
        if let Head::Refined(_, base) = head {
            if self.owns(head, tr) {
                for (k, i) in self.impls.iter().enumerate() {
                    if i.trait_.as_deref() == Some(tr)
                        && same_refinement(&i.head, head)
                        && let Some(f) = i.methods.get(name)
                    {
                        return Some(Method::Code(f.clone(), Some(k)));
                    }
                }
                return self.trait_method_of(tr, head, name);
            }
            return self.trait_method(tr, base, name);
        }
        if *head == Head::Buf {
            return self
                .trait_method_of(tr, head, name)
                .or_else(|| self.trait_method_of(tr, &Head::Array, name));
        }
        self.trait_method_of(tr, head, name)
    }

    /// Trait `tr`'s method `name` for values of kind `head` whose impl's first type argument is
    /// of kind `arg` (`Self` if it gives none, `generic.default.1`): of `impl Add for Instant`
    /// and `impl Add<Duration> for Instant`, the one an operand of kind `arg` calls. `None` if
    /// no impl says.
    pub(crate) fn trait_method_by_arg(
        &self,
        tr: &str,
        head: &Head,
        name: &str,
        arg: &Head,
    ) -> Option<Method> {
        if let Head::Refined(_, base) = head
            && !self.owns(head, tr)
        {
            return self.trait_method_by_arg(tr, base, name, arg);
        }
        for (k, i) in self.impls.iter().enumerate() {
            if i.trait_.as_deref() != Some(tr) || i.head != *head {
                continue;
            }
            let of = match &i.trait_arg {
                Some(t) => self.head_in(i.module as usize, t),
                None => head.clone(),
            };
            if of == *arg
                && let Some(f) = i.methods.get(name)
            {
                return Some(Method::Code(f.clone(), Some(k)));
            }
        }
        None
    }

    /// Trait `tr`'s method `name` for a borrow of a value of kind `target`: from the impl for
    /// `&X` whose `X` is of that kind (`impl IntoIterator for &Bag`), as every borrow has one
    /// kind, [`Head::Ref`].
    pub(crate) fn ref_trait_method(&self, tr: &str, target: &Head, name: &str) -> Option<Method> {
        for (k, i) in self.impls.iter().enumerate() {
            if i.trait_.as_deref() == Some(tr)
                && i.head == Head::Ref
                && let Some(inner) = i.self_ty.syntax().children().find_map(ast::Type::cast)
                && self.head_in(i.module as usize, &inner) == *target
                && let Some(f) = i.methods.get(name)
            {
                return Some(Method::Code(f.clone(), Some(k)));
            }
        }
        None
    }

    fn trait_method_of(&self, tr: &str, head: &Head, name: &str) -> Option<Method> {
        for (k, i) in self.impls.iter().enumerate() {
            if i.trait_.as_deref() == Some(tr)
                && (i.head == *head || i.blanket)
                && let Some(f) = i.methods.get(name)
            {
                return Some(Method::Code(f.clone(), Some(k)));
            }
        }
        if let Head::Adt(ty) = head
            && self.derives(ty).iter().any(|d| d == tr)
            && matches!(
                (tr, name),
                ("Clone", "clone")
                    | ("PartialEq", "eq")
                    | ("PartialOrd", "partial_cmp")
                    | ("Ord", "cmp")
                    | ("Hash", "hash")
                    | ("Debug", "fmt")
                    | ("Default", "default")
            )
        {
            return Some(Method::Derived(tr.to_string()));
        }
        if tr == "Clone" && matches!(head, Head::Ref | Head::Tuple(_) | Head::Unit) {
            return Some(Method::Copy);
        }
        let f = self.traits.get(tr)?.methods.get(name)?;
        f.node
            .body()
            .is_some()
            .then(|| Method::Code(f.clone(), None))
    }
}

/// Whether two kinds are the same refinement's: by its key alone, as a value's base may be of a
/// kind its written base is not (a `Vec` literal is an array here).
fn same_refinement(a: &Head, b: &Head) -> bool {
    matches!((a, b), (Head::Refined(x, _), Head::Refined(y, _)) if x == y)
}
