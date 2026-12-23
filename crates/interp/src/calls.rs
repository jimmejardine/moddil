//! What a call runs. A `Call` terminator names a function or a trait's method; this decides the
//! body that runs and the arguments it gets, looking through `dyn` borrows, anonymous impls and
//! closures.

use moddil_sema::Lang;
use moddil_sema::{Callee, Item, Ty};

use crate::dispatch::{Dispatch, Target};
use crate::stack::Stack;
use crate::value::Value;

/// How to run a call.
pub(crate) enum CallPlan {
    /// A closure's body, with its captures and its arguments as two values, and the type
    /// arguments of the body it is written in.
    Closure {
        item: Item,
        args: Vec<Value>,
        type_args: Vec<Ty>,
        /// Where the closure is, if it is called through a borrow: its captures go back there
        /// when the call returns, so what it owns keeps its changes.
        back: Option<crate::value::Pointer>,
    },
    /// A function's body.
    Fn(Target, Vec<Value>),
    /// One of the prelude's built-in functions.
    Intrinsic(moddil_mir::Intrinsic, Vec<Value>, Vec<Ty>),
    /// The built-in `Clone` of a borrow or tuple: this copy is the result.
    Copy(Value),
    /// A C function by its address, through a `fn` value (`type.fnptr.1`): its parameters'
    /// types, its result's, and the arguments.
    CFn(u64, Vec<Ty>, Ty, Vec<Value>),
}

/// The plan for calling `callee` with `values`, from the top frame of `stack`.
pub(crate) fn plan(
    callee: &Callee,
    mut values: Vec<Value>,
    stack: &Stack<'_>,
    dispatch: &mut Dispatch<'_>,
) -> CallPlan {
    let concrete = |d: &Dispatch<'_>, t: &Ty| d.concrete(t, stack.type_args());
    // A `fn` value called (`type.fnptr.1`): the Moddil function it names, or the C function at
    // its address, with the arguments' tuple taken apart.
    if let Callee::Trait { args, .. } = callee
        && let Ty::FnPtr(ps, r) = concrete(dispatch, &args[0])
    {
        let arguments = match values.get(1).map(|v| stack.deref(v)) {
            Some(Value::Tuple(xs)) => xs,
            Some(Value::Unit) | None => Vec::new(),
            Some(v) => vec![v],
        };
        return match stack.deref(&values[0]) {
            Value::FnPtr(f) => CallPlan::Fn((f, Vec::new()), arguments),
            Value::Foreign(a) => CallPlan::CFn(a, ps.to_vec(), (*r).clone(), arguments),
            other => unreachable!("a `fn` value: {other:?}"),
        };
    }
    // A method called through a `dyn` borrow is the one of the type it points to.
    let callee = match callee {
        Callee::Trait { func, args } if matches!(concrete(dispatch, &args[0]), Ty::Dyn(..)) => {
            let mut args = args.clone();
            match values.first().cloned() {
                Some(Value::Dyn(ptr, mutable, t)) => {
                    values[0] = Value::Ref(ptr, mutable);
                    args[0] = *t;
                }
                // A `Box<dyn FnOnce…>` called, which gives up its closure
                // (`expr.closure.stored.1`).
                Some(Value::Adt { fields, .. }) => {
                    if let Some(Value::Buf(_, xs)) = fields.first()
                        && let Some(Value::Owned(o)) = xs.first()
                    {
                        let (v, t) = (**o).clone();
                        values[0] = v;
                        args[0] = t;
                    }
                }
                // A borrow of the value a `Box<dyn Trait>` owns (`type.box.dyn.1`), or an
                // `Rc<dyn Trait>` shares (`rc.dyn.1`).
                Some(Value::Ref(mut ptr, mutable)) => match stack.peek(&ptr) {
                    Value::Owned(o) => {
                        ptr.path.push(0);
                        values[0] = Value::Ref(ptr, mutable);
                        args[0] = o.1;
                    }
                    Value::Typed(o) => args[0] = o.1,
                    _ => {}
                },
                _ => {}
            }
            Callee::Trait { func: *func, args }
        }
        c => c.clone(),
    };
    // A method called on an error (`F::Fails: Answer`) is the one of the error's own type: an
    // error set has no impl of its own, but each of its members has (`expr.closure.fails.2`).
    let callee = match callee {
        Callee::Trait { func, args } if matches!(concrete(dispatch, &args[0]), Ty::Errors(_)) => {
            let Ty::Errors(members) = concrete(dispatch, &args[0]) else {
                unreachable!()
            };
            let Value::Adt { adt, .. } = stack.deref(&values[0]) else {
                unreachable!("an error is a struct or enum")
            };
            let mut args = args.clone();
            args[0] = members
                .iter()
                .find(|m| m.adt() == Some(adt))
                .cloned()
                .expect("the error is one of its set");
            Callee::Trait { func, args }
        }
        c => c,
    };
    // A borrow compares as what it points to (`trait.borrow.eq.1`): the method of the type it
    // borrows, each argument (a borrow of a borrow) read once.
    let callee = match callee {
        Callee::Trait { func, args }
            if matches!(concrete(dispatch, &args[0]), Ty::Ref(..)) && {
                let items = dispatch.items();
                let t = items.trait_of(func);
                [Lang::PartialEq, Lang::Eq, Lang::PartialOrd, Lang::Ord]
                    .iter()
                    .any(|&n| t.is_some() && items.lang(n) == t)
            } =>
        {
            let Ty::Ref(_, inner) = concrete(dispatch, &args[0]) else {
                unreachable!()
            };
            for v in &mut values {
                *v = stack.deref(v);
            }
            let mut args = args.clone();
            args[0] = (*inner).clone();
            Callee::Trait { func, args }
        }
        c => c,
    };
    // An anonymous impl's method is a closure whose captures are the impl's value
    // (`expr.anon-impl.2`), called through `self` so what it changes stays in the impl; the
    // arguments but `self` its arguments. One it leaves out is the trait's default.
    let mut closure_ty = None;
    if let Callee::Trait { func, args } = &callee {
        match concrete(dispatch, &args[0]) {
            Ty::Anon(a) => {
                if let Some(k) = a.methods.iter().position(|(f, _)| f == func) {
                    let rest = values.split_off(1);
                    values.push(tuple(rest));
                    closure_ty = Some(a.methods[k].1.clone());
                }
            }
            // A call of the closure, not another trait's method of it (`Clone::clone`).
            t @ Ty::Closure(_)
                if [Lang::Fn, Lang::FnMut, Lang::FnOnce].iter().any(|&n| {
                    let items = dispatch.items();
                    items.lang(n).is_some() && items.trait_of(*func) == items.lang(n)
                }) =>
            {
                closure_ty = Some(t);
            }
            _ => {}
        }
    }
    if let Some(Ty::Closure(c)) = closure_ty {
        let Value::Closure(captures) = stack.deref(&values[0]) else {
            unreachable!("a closure's value")
        };
        // Called through a borrow (`Fn`, `FnMut`): what it owns and changes is kept.
        let back = match &values[0] {
            Value::Ref(ptr, _) => Some(ptr.clone()),
            _ => None,
        };
        return CallPlan::Closure {
            item: Item::closure(c.owner, c.expr),
            args: vec![tuple(captures), values[1].clone()],
            type_args: c.args.to_vec(),
            back,
        };
    }
    match dispatch.target(&callee, stack.type_args()) {
        Some((f, type_args)) if dispatch.items().fns[f as usize].intrinsic => {
            let which = moddil_mir::intrinsic(dispatch.items(), f).expect("a built-in function");
            CallPlan::Intrinsic(which, values, type_args)
        }
        Some(target) => CallPlan::Fn(target, values),
        // Only `Clone` is built in with a method; any other method found nowhere is a bug, not
        // a copy to make quietly.
        None => {
            let items = dispatch.items();
            let Callee::Trait { func, .. } = &callee else {
                unreachable!("a function is always its own target")
            };
            assert_eq!(
                items.trait_of(*func),
                items.lang(Lang::Clone),
                "no impl runs `{}`",
                items.fns[*func as usize].name
            );
            CallPlan::Copy(stack.deref(&values[0]))
        }
    }
}

/// Values as one argument: `()` for none, else a tuple.
pub(crate) fn tuple(xs: Vec<Value>) -> Value {
    if xs.is_empty() {
        Value::Unit
    } else {
        Value::Tuple(xs)
    }
}
