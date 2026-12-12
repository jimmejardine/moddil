//! The prelude's built-in functions (`#[intrinsic]`): the core ones here, `Buf`'s in [`buf`],
//! and the text types' in [`text`].

mod buf;
mod cptr;
mod simd;
mod text;

use moddil_mir::TrapClass;
use moddil_sema::Lang;
use moddil_sema::{Container, Def, ItemTree, Num, Ty};

use crate::stack::Stack;
use crate::value::{Pointer, Value};

/// Runs the built-in functions, and makes the prelude's values they return.
pub(crate) struct Natives<'a> {
    items: &'a ItemTree,
    prelude: Prelude,
}

/// The prelude's and `core`'s items the interpreter asks about at each built-in call, by index,
/// found once: `Option` and `Ordering` with their variants, `Simd` and `Mask`, and the
/// functions `compile_error` and `core::ptr::drop_in_place`.
struct Prelude {
    option: u32,
    some: u32,
    none: u32,
    ordering: u32,
    less: u32,
    equal: u32,
    greater: u32,
    simd: u32,
    mask: u32,
    compile_error: Option<u32>,
    drop_in_place: Option<u32>,
}

impl<'a> Natives<'a> {
    pub(crate) fn new(items: &'a ItemTree) -> Self {
        let adt = |key: Lang| items.lang(key).expect("a prelude type");
        let variant = |adt: u32, name: &str| {
            items.adts[adt as usize]
                .variants
                .iter()
                .position(|v| v.name == name)
                .expect("a variant") as u32
        };
        let (option, ordering) = (adt(Lang::Option), adt(Lang::Ordering));
        Natives {
            items,
            prelude: Prelude {
                option,
                some: variant(option, "Some"),
                none: variant(option, "None"),
                ordering,
                less: variant(ordering, "Less"),
                equal: variant(ordering, "Equal"),
                greater: variant(ordering, "Greater"),
                simd: adt(Lang::Simd),
                mask: adt(Lang::Mask),
                compile_error: items.prelude_fn("compile_error"),
                drop_in_place: match items.core_item("ptr", "drop_in_place") {
                    Some(Def::Fn(f)) => Some(f),
                    _ => None,
                },
            },
        }
    }

    /// Whether built-in function `f` is the prelude's `compile_error` (`comptime.error.1`).
    pub(crate) fn is_compile_error(&self, f: u32) -> bool {
        self.prelude.compile_error == Some(f)
    }

    /// Whether built-in function `f` is `core::ptr::drop_in_place` (`core.ptr.1`).
    pub(crate) fn is_drop_in_place(&self, f: u32) -> bool {
        self.prelude.drop_in_place == Some(f)
    }

    /// Runs built-in function `f` on `args`, reading and writing through borrows in `stack`.
    pub(crate) fn call(
        &self,
        f: u32,
        args: &[Value],
        type_args: &[Ty],
        stack: &mut Stack<'_>,
    ) -> Result<Value, TrapClass> {
        let sig = &self.items.fns[f as usize];
        let self_ty = match sig.container {
            Container::Impl(k) => self.items.impls[k as usize].self_ty.clone(),
            // A trait's own built-in method: for its `Self`, the first type argument.
            Container::Trait(_) => type_args.first().cloned().unwrap_or(Ty::Unit),
            Container::Free => Ty::Unit,
        };
        let name = sig.name.as_str();
        // A packed struct as its bits, and back (`num.packed.1`).
        if self.items.is_packed(&self_ty) {
            return Ok(match name {
                "to_bits" => {
                    let bits = pack(self.items, &self_ty, &stack.deref(&args[0]));
                    match self.items.packed_bits(&self_ty) {
                        Ty::Num(n) => Value::Num(n, bits),
                        _ => unreachable!("a packed struct's bits are an unsigned integer"),
                    }
                }
                _ => {
                    let Value::Num(_, bits) = args[0] else {
                        unreachable!("a packed struct's bits")
                    };
                    unpack(self.items, &self_ty, bits)
                }
            });
        }
        // Raw pointers and C's memory (`core.ptr.2`, `ffi.core.2`).
        if let Some(r) = self.c_native(sig.module, name, args, type_args, stack) {
            return r;
        }
        Ok(match (&self_ty, name) {
            (Ty::Buf(_), _) => return self.buf(name, args, stack),
            // `Simd` and `Mask` (`simd.*`).
            (Ty::Adt(a, ..), _) if [self.prelude.simd, self.prelude.mask].contains(a) => {
                return self.simd(name, *a == self.prelude.mask, args, type_args, stack);
            }
            // A byte of the text (`text.string.inline.1`).
            (Ty::Str, "byte_at") => {
                let Value::Str(s) = stack.deref(&args[0]) else {
                    unreachable!("text")
                };
                let i = args[1].as_int();
                return usize::try_from(i)
                    .ok()
                    .and_then(|i| s.as_bytes().get(i).copied())
                    .map(|b| Value::Num(Num::U8, u128::from(b)))
                    .ok_or(TrapClass::IndexOutOfBounds);
            }
            // The conversions (`num.convert.1`): to the type the call names, its last type
            // argument.
            (Ty::Int | Ty::Num(_), "checked_to" | "truncate" | "wrap" | "saturate") => {
                let to = type_args.last().expect("the type converted to");
                let v = crate::num::convert(name, &stack.deref(&args[0]), to);
                if name == "checked_to" {
                    self.option(v)
                } else {
                    v.expect("an integer conversion always gives a value")
                }
            }
            // The bits, either way (`num.float.bits.1`).
            (Ty::Num(n), "to_bits" | "from_bits") if n.is_float() => {
                let bits = match stack.deref(&args[0]) {
                    Value::Num(_, b) => b,
                    other => unreachable!("a number: {other:?}"),
                };
                let to = match (n, name) {
                    (Num::F32, "to_bits") => Num::U32,
                    (Num::F16 | Num::Bf16, "to_bits") => Num::U16,
                    (_, "to_bits") => Num::U64,
                    (n, _) => *n,
                };
                Value::Num(to, bits)
            }
            // The 16-bit float nearest an `f64` (`num.float.fn.1`).
            (Ty::Num(n), "__nearest") => match stack.deref(&args[0]) {
                Value::Num(_, bits) => crate::num::from_float(*n, f64::from_bits(bits as u64)),
                other => unreachable!("an `f64`: {other:?}"),
            },
            // The float functions (`num.float.fn.1`).
            (Ty::Num(n), _)
                if n.is_float() && !matches!(name, "text" | "fixed_text" | "exp_text") =>
            {
                let x = |i: usize| match args.get(i).map(|a| stack.deref(a)) {
                    Some(Value::Num(_, bits)) => crate::num::float(*n, bits),
                    _ => 0.0,
                };
                crate::num::float_fn(*n, name, x(0), x(1)).expect("a float function")
            }
            // The same pointer, to change through (`core.ptr.1`).
            (Ty::Unit, "cast_mut") => match &args[0] {
                Value::Ref(p, _) => Value::Ref(p.clone(), true),
                other => unreachable!("a pointer: {other:?}"),
            },
            // A box's value, kept on the heap behind a raw pointer, and taken back
            // (`ffi.core.1`).
            (Ty::Unit, "into_raw") => match &args[0] {
                Value::Adt { adt, fields, .. } if *adt == self.prelude_adt(Lang::Box) => {
                    match &fields[..] {
                        [Value::Buf(_, xs)] if xs.len() == 1 => stack.alloc(xs[0].clone()),
                        other => unreachable!("a box's buffer: {other:?}"),
                    }
                }
                other => unreachable!("a box: {other:?}"),
            },
            (Ty::Unit, "from_raw") => {
                let v = stack.free(&pointer(&args[0]));
                Value::Adt {
                    adt: self.prelude_adt(Lang::Box),
                    variant: 0,
                    fields: vec![Value::Buf(crate::value::Cap::new(1), vec![v])],
                }
            }
            // Its memory freed, the value there dropped or moved out already.
            (Ty::Unit, "free_raw") => {
                stack.free(&pointer(&args[0]));
                Value::Unit
            }
            // The value moved out, the place left empty (`core.ptr.1`).
            (Ty::Unit, "read") => {
                let p = pointer(&args[0]);
                let v = stack.load(&p);
                stack.store(&p, Value::Empty);
                v
            }
            (Ty::Unit, "replace") => {
                let p = pointer(&args[0]);
                let old = stack.load(&p);
                stack.store(&p, args[1].clone());
                old
            }
            // The text between two byte offsets (`text.pos.1`): they are boundaries, in order.
            (Ty::Str, "bytes_between") => {
                let Value::Str(s) = stack.deref(&args[0]) else {
                    unreachable!("text")
                };
                let (a, b) = (args[1].as_int(), args[2].as_int());
                return usize::try_from(a)
                    .ok()
                    .zip(usize::try_from(b).ok())
                    .and_then(|(a, b)| stack.texts.slice(&s, a, b))
                    .map(Value::Str)
                    .ok_or(TrapClass::IndexOutOfBounds);
            }
            // The two parts of an `&mut` slice borrow, disjoint (`expr.slice.1`).
            (Ty::Slice(_), "split_at_mut_unchecked") => {
                let p = pointer(&args[0]);
                let (at, n) = (args[1].as_int(), args[2].as_int());
                if at < 0 || at > n {
                    return Err(TrapClass::IndexOutOfBounds);
                }
                let (at, n) = (at as u32, n as u32);
                let start = p.span.map_or(0, |(s, _)| s);
                let mut a = p.clone();
                a.span = Some((start, at));
                let mut b = p;
                b.span = Some((start + at, n - at));
                Value::Tuple(vec![Value::Ref(a, true), Value::Ref(b, true)])
            }
            (Ty::Unit, "swap") => {
                let (a, b) = (pointer(&args[0]), pointer(&args[1]));
                let (x, y) = (stack.load(&a), stack.load(&b));
                stack.store(&a, y);
                stack.store(&b, x);
                Value::Unit
            }
            (Ty::Int, "rotate_left") => Value::Int(
                args[0]
                    .as_int()
                    .rotate_left(args[1].as_int().rem_euclid(64) as u32),
            ),
            // The ambient log (`obs.log.1`).
            (Ty::Adt(a, ..), "stderr_debug" | "stderr_info" | "stderr_warn" | "stderr_error")
                if self.items.lang(Lang::Log) == Some(*a) =>
            {
                let msg = crate::value::string_text(self.items, &args[1])
                    .unwrap_or_else(|| format!("{:?}", args[1]));
                eprintln!("[{}] {msg}", &name["stderr_".len()..]);
                Value::Unit
            }
            _ => self.text(&self_ty, name, args, stack),
        })
    }

    /// A handle of the prelude's: a `Task`, `Sender` or `Receiver` for index `i`.
    pub(crate) fn handle(&self, name: Lang, i: usize) -> Value {
        Value::Adt {
            adt: self.prelude_adt(name),
            variant: 0,
            fields: vec![Value::Int(i as i64)],
        }
    }

    /// A value of the prelude's struct `name`, which has no fields (`Closed`).
    pub(crate) fn unit_struct(&self, name: Lang) -> Value {
        Value::Adt {
            adt: self.prelude_adt(name),
            variant: 0,
            fields: Vec::new(),
        }
    }

    /// The prelude's `Trapped { class, at }`.
    pub(crate) fn trapped(&self, class: &str, at: &str) -> Value {
        Value::Adt {
            adt: self.prelude_adt(Lang::Trapped),
            variant: 0,
            fields: vec![
                crate::value::make_string(self.items, class),
                crate::value::make_string(self.items, at),
            ],
        }
    }

    /// `Some(v)`, or `None`.
    pub(crate) fn option_of(&self, v: Option<Value>) -> Value {
        self.option(v)
    }

    fn prelude_adt(&self, key: Lang) -> u32 {
        self.items.lang(key).expect("a prelude type")
    }

    /// A value of the prelude's `Option`.
    fn option(&self, v: Option<Value>) -> Value {
        let p = &self.prelude;
        Value::Adt {
            adt: p.option,
            variant: if v.is_some() { p.some } else { p.none },
            fields: v.into_iter().collect(),
        }
    }

    /// A value of the prelude's `Ordering`.
    fn ordering(&self, o: std::cmp::Ordering) -> Value {
        let p = &self.prelude;
        Value::Adt {
            adt: p.ordering,
            variant: match o {
                std::cmp::Ordering::Less => p.less,
                std::cmp::Ordering::Equal => p.equal,
                std::cmp::Ordering::Greater => p.greater,
            },
            fields: Vec::new(),
        }
    }
}

/// Where a borrow argument points.
fn pointer(v: &Value) -> Pointer {
    match v {
        Value::Ref(p, _) => p.clone(),
        other => unreachable!("a borrow: {other:?}"),
    }
}

/// The bits of packed struct `v`, of type `ty` (`num.packed.1`): each field's, at its width,
/// from the lowest bits in order.
fn pack(items: &ItemTree, ty: &Ty, v: &Value) -> u128 {
    let Value::Adt { fields, .. } = v else {
        unreachable!("a packed struct")
    };
    let types = items.field_types(ty, 0);
    let mut out = 0u128;
    for ((at, w), (f, t)) in items
        .packed_fields(ty)
        .into_iter()
        .zip(fields.iter().zip(&types))
    {
        let bits = match f {
            Value::Num(_, b) => *b,
            Value::Int(i) => u128::from(*i as u64),
            Value::Bool(b) => u128::from(*b),
            v @ Value::Adt { .. } => pack(items, t, v),
            v => unreachable!("a packed struct's field: {v:?}"),
        };
        let mask = if w >= 128 {
            u128::MAX
        } else {
            (1u128 << w) - 1
        };
        out |= (bits & mask) << at;
    }
    out
}

/// The packed struct of type `ty` whose bits are `bits` (`num.packed.1`).
fn unpack(items: &ItemTree, ty: &Ty, bits: u128) -> Value {
    let Ty::Adt(adt, ..) = ty else {
        unreachable!("a packed struct")
    };
    let types = items.field_types(ty, 0);
    let fields = items
        .packed_fields(ty)
        .into_iter()
        .zip(&types)
        .map(|((at, w), t)| {
            let mask = if w >= 128 {
                u128::MAX
            } else {
                (1u128 << w) - 1
            };
            let b = (bits >> at) & mask;
            match t {
                Ty::Num(n) => Value::Num(*n, b),
                Ty::Int => Value::Int(b as u64 as i64),
                Ty::Bool => Value::Bool(b != 0),
                t => unpack(items, t, b),
            }
        })
        .collect();
    Value::Adt {
        adt: *adt,
        variant: 0,
        fields,
    }
}
