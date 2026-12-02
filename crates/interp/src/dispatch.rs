//! Types as a frame runs them, and which function a call runs: generic code runs once for every
//! type, and a call of a trait's method is resolved through a **witness table** built the first
//! time a type is asked for that trait.

use std::cell::RefCell;
use std::collections::HashMap;

use moddil_sema::{Callee, ItemTree, Solver, Ty};

use crate::stack::DropCall;
use crate::value::Value;

/// A function to run, with its type arguments.
pub(crate) type Target = (u32, Vec<Ty>);

/// The program's items, and the witness tables built so far.
pub(crate) struct Dispatch<'a> {
    items: &'a ItemTree,
    /// The program, to reveal a trait's method's `impl Trait` result once its `Self` is known
    /// (`type.impl.ret.3`).
    program: Option<(&'a dyn moddil_sema::Db, moddil_sema::Program)>,
    /// For a trait's method and the type arguments of a call of it: the function that runs and
    /// its type arguments.
    witnesses: HashMap<(u32, Vec<Ty>), Option<Target>>,
    /// For a type with a destructor: the destructor and its type arguments.
    destructors: RefCell<HashMap<Ty, Target>>,
}

impl<'a> Dispatch<'a> {
    pub(crate) fn new(
        items: &'a ItemTree,
        program: Option<(&'a dyn moddil_sema::Db, moddil_sema::Program)>,
    ) -> Self {
        Dispatch {
            items,
            program,
            witnesses: HashMap::new(),
            destructors: RefCell::default(),
        }
    }

    pub(crate) fn items(&self) -> &'a ItemTree {
        self.items
    }

    /// `ty` as a frame with `type_args` runs it: its type parameters replaced, associated types
    /// resolved.
    pub(crate) fn concrete(&self, ty: &Ty, type_args: &[Ty]) -> Ty {
        // Most types a body names have no parameter and no associated type: they are as written.
        if !ty.has_param() {
            return ty.clone();
        }
        let t = Solver::new(self.items, &[]).deep(&ty.subst(type_args));
        // A trait's method's `impl Trait` result, as the impl for its `Self` gives it
        // (`type.impl.ret.3`).
        if let Some((db, program)) = self.program
            && t.any(&|x| matches!(x, Ty::Opaque(_)))
        {
            return moddil_sema::reveal(db, program, &t);
        }
        t
    }

    /// The length a length type stands for in a frame with `type_args`.
    pub(crate) fn length(&self, n: &Ty, type_args: &[Ty]) -> usize {
        match self.concrete(n, type_args) {
            Ty::Len(k) => usize::try_from(k).unwrap_or(0),
            other => unreachable!("a length: {other:?}"),
        }
    }

    /// The function a call runs and its type arguments: for a trait's method, the impl's method
    /// (or the trait's default) for the type it is called for. `None` for the built-in `Clone`
    /// of a borrow or tuple, which copies.
    pub(crate) fn target(&mut self, callee: &Callee, type_args: &[Ty]) -> Option<Target> {
        let args: Vec<Ty> = callee
            .args()
            .iter()
            .map(|t| self.concrete(t, type_args))
            .collect();
        match callee {
            Callee::Fn { func, .. } => Some((*func, args)),
            Callee::Trait { func, .. } => {
                let key = (*func, args.clone());
                if let Some(w) = self.witnesses.get(&key) {
                    return w.clone();
                }
                let items = self.items;
                let sig = &items.fns[*func as usize];
                let t = items.trait_of(*func).expect("a trait's method");
                let def = &items.traits[t as usize];
                let n = def.generics.params.len();
                let trait_ref = moddil_sema::TraitRef {
                    trait_: t,
                    name: def.name.as_str().into(),
                    args: args[1..n].to_vec().into(),
                };
                if let Ty::Anon(_) = &args[0] {
                    let found = Some((*func, args.clone()));
                    self.witnesses.insert(key, found.clone());
                    return found;
                }
                let found = Solver::new(items, &[])
                    .impl_method(*func, &args[0], &trait_ref)
                    .map(|(f, mut parent)| {
                        parent.extend(args[sig.generics.parent as usize..].iter().cloned());
                        (f, parent)
                    });
                self.witnesses.insert(key, found.clone());
                found
            }
        }
    }

    /// The destructors to run, in order, to drop `v` of type `ty`: its own (if `own` and its type
    /// has one; the destructor then drops the fields), or else its fields', last first.
    pub(crate) fn drop_glue(&self, v: Value, ty: &Ty, own: bool) -> Vec<DropCall> {
        let mut out = Vec::new();
        self.glue(v, ty, own, &mut out);
        out
    }

    /// The destructor of `ty`, a type with one, found the first time it is asked for.
    fn destructor(&self, ty: &Ty) -> Target {
        if let Some(found) = self.destructors.borrow().get(ty) {
            return found.clone();
        }
        let drop = ty
            .adt()
            .and_then(|a| self.items.destructor_trait(a))
            .expect("a destructor's trait");
        let decl = self.items.traits[drop.trait_ as usize].methods[0];
        let found = Solver::new(self.items, &[])
            .impl_method(decl, ty, &drop)
            .expect("a destructor");
        self.destructors
            .borrow_mut()
            .insert(ty.clone(), found.clone());
        found
    }

    fn glue(&self, v: Value, ty: &Ty, own: bool, out: &mut Vec<DropCall>) {
        match (v, ty) {
            // A `dyn` value is dropped as the type it is (`type.box.dyn.1`).
            (Value::Owned(o), _) => {
                let (v, t) = *o;
                self.glue(v, &t, own, out);
            }
            // Not one taken apart, whose parts were moved out (a `linear struct`'s, by its own
            // methods: `lin.abandon.1`): its fields are what is left.
            (v @ Value::Adt { .. }, Ty::Adt(a, ..))
                if own
                    && self.items.destructor_trait(*a).is_some()
                    && !matches!(&v, Value::Adt { fields, .. }
                        if fields.iter().any(|f| matches!(f, Value::Empty))) =>
            {
                let (f, args) = self.destructor(ty);
                out.push((f, args, v));
            }
            (
                Value::Adt {
                    variant, fields, ..
                },
                t @ Ty::Adt(..),
            ) => {
                let types = self.items.field_types(t, variant);
                for (f, ft) in fields.into_iter().zip(types).rev() {
                    self.glue(f, &ft, true, out);
                }
            }
            (Value::Tuple(xs), Ty::Tuple(ts)) => {
                for (x, t) in xs.into_iter().zip(ts.iter()).rev() {
                    self.glue(x, t, true, out);
                }
            }
            // Elements are dropped first to last; then a buffer's storage goes back to the
            // allocator it came from (`alloc.keep.1`).
            (Value::Array(xs), Ty::Array(t, _) | Ty::Buf(t)) => {
                for x in xs {
                    self.glue(x, t, true, out);
                }
            }
            (Value::Buf(cap, xs), Ty::Array(t, _) | Ty::Buf(t)) => {
                for x in xs {
                    self.glue(x, t, true, out);
                }
                if let Some(r) = cap.owner {
                    let free = self
                        .items
                        .prelude_fn("__free_by")
                        .expect("the prelude's `__free_by`");
                    out.push((free, Vec::new(), *r));
                }
            }
            (Value::Closure(xs), Ty::Closure(c)) => {
                for (x, t) in xs.into_iter().zip(c.captures.iter()).rev() {
                    self.glue(x, t, true, out);
                }
            }
            (Value::Closure(xs), Ty::Anon(a)) => {
                for (x, t) in xs.into_iter().zip(a.captures().iter()).rev() {
                    self.glue(x, t, true, out);
                }
            }
            _ => {}
        }
    }
}
