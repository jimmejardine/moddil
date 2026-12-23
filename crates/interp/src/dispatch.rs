//! Types as a frame runs them and what a call runs, which [`Mono`] answers, and the
//! destructors dropping a value runs, in order.

use std::cell::RefCell;
use std::collections::HashMap;

use moddil_mir::Mono;
use moddil_sema::{ItemTree, Ty};

use crate::stack::DropCall;
use crate::value::Value;

/// A function to run, with its type arguments.
pub(crate) type Target = (u32, Vec<Ty>);

/// The program's instances, and the destructors found so far.
pub(crate) struct Dispatch<'a> {
    mono: Mono<'a>,
    /// For a type with a destructor: the destructor and its type arguments.
    destructors: RefCell<HashMap<Ty, Target>>,
}

impl<'a> Dispatch<'a> {
    pub(crate) fn new(db: &'a dyn moddil_sema::Db, program: moddil_sema::Program) -> Self {
        Dispatch {
            mono: Mono::new(db, program, moddil_syntax::target::Target::host()),
            destructors: RefCell::default(),
        }
    }

    pub(crate) fn items(&self) -> &'a ItemTree {
        self.mono.items()
    }

    /// The program's instances: types made concrete, and calls resolved.
    pub(crate) fn mono(&self) -> &Mono<'a> {
        &self.mono
    }

    /// The length a length type stands for in a frame with `type_args`.
    pub(crate) fn length(&self, n: &Ty, type_args: &[Ty]) -> usize {
        match self.mono.concrete(n, type_args) {
            Ty::Len(k) => usize::try_from(k).unwrap_or(0),
            other => unreachable!("a length: {other:?}"),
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
        let found = self.mono.destructor(ty).expect("a destructor");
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
                    && self.items().destructor_trait(*a).is_some()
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
                let types = self.items().field_types(t, variant);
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
                        .items()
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
