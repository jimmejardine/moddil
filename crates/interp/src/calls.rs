//! What a call runs. A `Call` terminator names a function or a trait's method, which
//! [`Mono::call`] resolves for the frame's type arguments; this decides the body that runs and
//! the arguments it gets, by the values where the types leave it open: through `dyn` borrows,
//! errors of a set and `fn` values.

use moddil_mir::{Call, Instance, Intrinsic, Mono};
use moddil_sema::{Lang, Ty};

use crate::stack::Stack;
use crate::value::Value;

/// How to run a call.
pub(crate) enum CallPlan {
    /// A closure's body, with its captures and its arguments as two values, and the type
    /// arguments of the body it is written in.
    Closure {
        instance: Instance,
        args: Vec<Value>,
        /// Where the closure is, if it is called through a borrow: its captures go back there
        /// when the call returns, so what it owns keeps its changes.
        back: Option<crate::value::Pointer>,
    },
    /// A function's body.
    Fn(Instance, Vec<Value>),
    /// Method `k` of an anonymous impl's type called through `dyn`, where its trait's method
    /// has contracts (`contract.trait.1`): the body its vtable would call
    /// ([`moddil_mir::Code::AnonThunk`]), which checks them around the method.
    Thunk(Ty, usize, Vec<Value>),
    /// A method of its base's trait called on a value of a refinement through `dyn`
    /// (`refine.base.2`): the body its vtable would call ([`moddil_mir::Code::KeptThunk`]),
    /// which asks the predicate however the method is left.
    Kept(moddil_mir::Code, Vec<Value>),
    /// A C function (`ffi.extern.1`).
    Foreign(u32, Vec<Value>),
    /// A stub mod's function without a body (`mod.stub.1`).
    Stub,
    /// One of the prelude's built-in functions.
    Intrinsic(Intrinsic, Vec<Value>, Vec<Ty>),
    /// The built-in `Clone` of a borrow or tuple: this copy is the result.
    Copy(Value),
    /// A C function by its address, through a `fn` value (`type.fnptr.1`): its parameters'
    /// types, its result's, and the arguments.
    CFn(u64, Vec<Ty>, Ty, Vec<Value>),
}

/// The plan for call `what` (what [`Mono::call`] gives for a callee and the calling frame's
/// type arguments) with `values`: what the types leave to the values (the type a `dyn` value
/// holds, which member an error is, what a `fn` value names) is decided here.
pub(crate) fn plan(
    what: &Call,
    mut values: Vec<Value>,
    stack: &Stack<'_>,
    mono: &Mono<'_>,
) -> CallPlan {
    match what {
        // Nothing is asked of a value that is of no refinement (`refine.base.2`).
        Call::Direct(_, Some(moddil_mir::Builtin::Kept)) => CallPlan::Copy(Value::Bool(true)),
        Call::Direct(instance, _) => CallPlan::Fn(instance.clone(), values),
        Call::Foreign(f) => CallPlan::Foreign(*f, values),
        Call::Stub(_) => CallPlan::Stub,
        Call::Intrinsic(which, targs) => CallPlan::Intrinsic(*which, values, targs.clone()),
        // A `fn` value called (`type.fnptr.1`): the Moddil function it names, or the C function
        // at its address, with the arguments' tuple taken apart.
        Call::FnPtr(params, ret) => {
            let arguments = match values.get(1).map(|v| stack.deref(v)) {
                Some(Value::Tuple(xs)) => xs,
                Some(Value::Unit) | None => Vec::new(),
                Some(v) => vec![v],
            };
            match stack.deref(&values[0]) {
                Value::FnPtr(f) => plan(&mono.function(f, Vec::new()), arguments, stack, mono),
                Value::Foreign(a) => CallPlan::CFn(a, params.clone(), ret.clone(), arguments),
                other => unreachable!("a `fn` value: {other:?}"),
            }
        }
        // A method called through a `dyn` borrow is the one of the type it points to.
        Call::Dyn { method, targs, .. } => {
            let held = match values.first().cloned() {
                Some(Value::Dyn(ptr, mutable, t)) => {
                    values[0] = Value::Ref(ptr, mutable);
                    Some(*t)
                }
                // A `Box<dyn FnOnce…>` called, which gives up its closure
                // (`expr.closure.stored.1`).
                Some(Value::Adt { fields, .. }) => match fields.first() {
                    Some(Value::Buf(_, xs)) => match xs.first() {
                        Some(Value::Owned(o)) => {
                            let (v, t) = (**o).clone();
                            values[0] = v;
                            Some(t)
                        }
                        _ => None,
                    },
                    _ => None,
                },
                // A borrow of the value a `Box<dyn Trait>` owns (`type.box.dyn.1`), or an
                // `Rc<dyn Trait>` shares (`rc.dyn.1`).
                Some(Value::Ref(mut ptr, mutable)) => match stack.peek(&ptr) {
                    Value::Owned(o) => {
                        ptr.path.push(0);
                        values[0] = Value::Ref(ptr, mutable);
                        Some(o.1)
                    }
                    Value::Typed(o) => Some(o.1),
                    _ => None,
                },
                _ => None,
            };
            // An anonymous impl checks its trait's contracts where its vtable calls it.
            if let Some(Ty::Anon(a)) = &held
                && mono.items().fns[*method as usize].contract_fns.is_some()
                && let Some(k) = a.methods.iter().position(|(m, _)| m == method)
            {
                return CallPlan::Thunk(held.expect("a type"), k, values);
            }
            match held {
                Some(t) => {
                    if let Some(code) = mono.kept(*method, &t, &targs[1..]) {
                        return CallPlan::Kept(code, values);
                    }
                    let mut targs = targs.clone();
                    targs[0] = t;
                    plan(&mono.method(*method, targs), values, stack, mono)
                }
                // The value does not say: the `dyn` type's own impl, if it has one.
                None => plan(&mono.of_impl(*method, targs), values, stack, mono),
            }
        }
        // A method called on an error (`F::Fails: Answer`) is the one of the error's own type:
        // an error set has no impl of its own, but each of its members has
        // (`expr.closure.fails.2`).
        Call::ErrorSet(members) => {
            let Value::Adt { adt, .. } = stack.deref(&values[0]) else {
                unreachable!("an error is a struct or enum")
            };
            let (_, of) = members
                .iter()
                .find(|(m, _)| m.adt() == Some(adt))
                .expect("the error is one of its set");
            plan(of, values, stack, mono)
        }
        // A borrow compares as what it points to (`trait.borrow.eq.1`): the method of the type
        // it borrows, each argument (a borrow of a borrow) read once.
        Call::Borrowed(inner) => {
            for v in &mut values {
                *v = stack.deref(v);
            }
            plan(inner, values, stack, mono)
        }
        // An anonymous impl's method is a closure whose captures are the impl's value
        // (`expr.anon-impl.2`), called through `self` so what it changes stays in the impl; the
        // arguments but `self` its arguments.
        Call::AnonMethod(instance) => {
            let rest = values.split_off(1);
            values.push(tuple(rest));
            closure(instance, &values, stack)
        }
        Call::Closure(moddil_mir::Code::Item(instance)) => closure(instance, &values, stack),
        // Called by value, where its body is the one a borrow calls: what runs the body and
        // drops the closure, given the closure itself.
        Call::Closure(code) => {
            values[0] = stack.deref(&values[0]);
            CallPlan::Kept(code.clone(), values)
        }
        // Only `Clone` is built in with a method; any other method found nowhere is a bug, not
        // a copy to make quietly.
        Call::Copy { method } => {
            let items = mono.items();
            assert_eq!(
                items.trait_of(*method),
                items.lang(Lang::Clone),
                "no impl runs `{}`",
                items.fns[*method as usize].name
            );
            CallPlan::Copy(stack.deref(&values[0]))
        }
    }
}

/// The plan for calling the closure `values[0]`, whose body is `instance`, with the arguments'
/// tuple `values[1]`.
fn closure(instance: &Instance, values: &[Value], stack: &Stack<'_>) -> CallPlan {
    let Value::Closure(captures) = stack.deref(&values[0]) else {
        unreachable!("a closure's value")
    };
    // Called through a borrow (`Fn`, `FnMut`): what it owns and changes is kept.
    let back = match &values[0] {
        Value::Ref(ptr, _) => Some(ptr.clone()),
        _ => None,
    };
    CallPlan::Closure {
        instance: instance.clone(),
        args: vec![tuple(captures), values[1].clone()],
        back,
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
