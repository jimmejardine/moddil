//! The prelude's built-in functions (`#[intrinsic]`): the core ones here, `Buf`'s in [`buf`],
//! and the text types' in [`text`].

mod buf;
mod cptr;
mod simd;
mod text;

use moddil_cast::{Fit, Low};
use moddil_mir::{
    ConvertOp, FloatOp, IntOp, Intrinsic, MemOp, PackedOp, PtrOp, SliceOp, StrOp, TrapClass,
};
use moddil_sema::{AdtId, ItemTree, LangType, Num, Ty};

use crate::stack::Stack;
use crate::value::{Pointer, Value};

/// Runs the built-in functions, and makes the prelude's values they return.
pub(crate) struct Natives<'a> {
    items: &'a ItemTree,
    prelude: Prelude,
}

/// The prelude's and `core`'s items the interpreter asks about at each built-in call, by index,
/// found once: `Option` and `Ordering` with their variants, `Simd` and `Mask`.
struct Prelude {
    option: AdtId,
    some: u32,
    none: u32,
    ordering: AdtId,
    less: u32,
    equal: u32,
    greater: u32,
    simd: AdtId,
    mask: AdtId,
}

impl<'a> Natives<'a> {
    pub(crate) fn new(items: &'a ItemTree) -> Self {
        let adt = |key: LangType| items.lang(key).expect("a prelude type");
        let variant = |adt: AdtId, name: &str| {
            items.adts[adt]
                .variants
                .iter()
                .position(|v| v.name == name)
                .expect("a variant")
                .fit::<u32>()
        };
        let (option, ordering) = (adt(LangType::Option), adt(LangType::Ordering));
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
                simd: adt(LangType::Simd),
                mask: adt(LangType::Mask),
            },
        }
    }

    /// Runs built-in function `which` on `args`, reading and writing through borrows in
    /// `stack`. Not one the machine runs itself: the runtime's operations, `compile_error`,
    /// `drop_in_place` and a handle's destructor.
    pub(crate) fn call(
        &self,
        which: Intrinsic,
        args: &[Value],
        type_args: &[Ty],
        stack: &mut Stack<'_>,
    ) -> Result<Value, TrapClass> {
        Ok(match which {
            Intrinsic::Runtime(_)
            | Intrinsic::Mem(MemOp::CompileError)
            | Intrinsic::Ptr(PtrOp::DropInPlace)
            | Intrinsic::DropHandle(_) => unreachable!("the machine runs {which:?}"),
            // A packed struct as its bits, and back (`num.packed.1`): of the trait's `Self`,
            // the first type argument.
            Intrinsic::Packed(op) => {
                // (A refinement's are its base's.)
                let self_ty = (type_args.first()).map_or(Ty::Unit, |t| self.items.plain(t));
                match op {
                    PackedOp::ToBits => {
                        let bits = pack(self.items, &self_ty, &stack.deref(&args[0]));
                        match self.items.packed_bits(&self_ty) {
                            Ty::Num(n) => Value::Num(n, bits),
                            _ => unreachable!("a packed struct's bits are an unsigned integer"),
                        }
                    }
                    PackedOp::FromBits => {
                        let Value::Num(_, bits) = args[0] else {
                            unreachable!("a packed struct's bits")
                        };
                        unpack(self.items, &self_ty, bits)
                    }
                }
            }
            // Raw pointers and C's memory (`core.ptr.2`, `ffi.core.2`).
            Intrinsic::Ptr(op) => return self.ptr(op, args, type_args, stack),
            Intrinsic::Ffi(op) => return self.ffi(op, args, type_args, stack),
            Intrinsic::Buf(op) => return self.buf(op, args, stack),
            // `Simd` and `Mask` (`simd.*`).
            Intrinsic::Simd(op) => return self.simd(op, args, type_args, stack),
            // A byte of the text (`text.string.inline.1`).
            Intrinsic::Str(StrOp::ByteAt) => {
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
            // The text between two byte offsets (`text.pos.1`): they are boundaries, in order.
            Intrinsic::Str(StrOp::BytesBetween) => {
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
            Intrinsic::Str(op) => self.str(op, args, stack),
            Intrinsic::Char(op) => self.char(op, args, stack),
            Intrinsic::Text(_, op) => self.display(op, args, stack),
            // The conversions (`num.convert.1`): to the type the call names, its last type
            // argument.
            Intrinsic::Convert(op) => {
                let to = type_args.last().expect("the type converted to");
                let to = self.items.plain(to);
                let v = crate::num::convert(op, &stack.deref(&args[0]), &to);
                if op == ConvertOp::CheckedTo {
                    self.option(v)
                } else {
                    v.expect("an integer conversion always gives a value")
                }
            }
            // The bits, either way (`num.float.bits.1`).
            Intrinsic::Float(n, op @ (FloatOp::ToBits | FloatOp::FromBits)) => {
                let bits = match stack.deref(&args[0]) {
                    Value::Num(_, b) => b,
                    other => unreachable!("a number: {other:?}"),
                };
                let to = match (n, op) {
                    (Num::F32, FloatOp::ToBits) => Num::U32,
                    (Num::F16 | Num::Bf16, FloatOp::ToBits) => Num::U16,
                    (_, FloatOp::ToBits) => Num::U64,
                    (n, _) => n,
                };
                Value::Num(to, bits)
            }
            // The 16-bit float nearest an `f64` (`num.float.fn.1`).
            Intrinsic::Float(n, FloatOp::Nearest) => match stack.deref(&args[0]) {
                Value::Num(_, bits) => crate::num::from_float(n, f64::from_bits(bits.low::<u64>())),
                other => unreachable!("an `f64`: {other:?}"),
            },
            // The float functions (`num.float.fn.1`).
            Intrinsic::Float(n, op @ (FloatOp::IsNan | FloatOp::IsFinite)) => {
                let Value::Num(_, bits) = stack.deref(&args[0]) else {
                    unreachable!("a float")
                };
                let x = crate::num::float(n, bits);
                Value::Bool(if op == FloatOp::IsNan {
                    x.is_nan()
                } else {
                    x.is_finite()
                })
            }
            Intrinsic::Math(n, f) => {
                let x = |i: usize| match args.get(i).map(|a| stack.deref(a)) {
                    Some(Value::Num(_, bits)) => crate::num::float(n, bits),
                    _ => 0.0,
                };
                crate::num::float_fn(n, f, x(0), x(1))
            }
            // Rebias glue's: only compiled code claims an `Rc`'s bias where it is moved. No
            // mod names it (`names.reserved.2`).
            Intrinsic::Mem(MemOp::Rebias) => {
                unreachable!("`__rebias`, which only rebias glue calls")
            }
            // `__rc_claim`'s, which compiled code alone runs: the interpreter looks through
            // a value a task is moved itself.
            Intrinsic::Mem(MemOp::Shared) => Value::Unit,
            Intrinsic::Mem(MemOp::Replace) => {
                let p = pointer(&args[0]);
                let old = stack.load(&p);
                stack.store(&p, args[1].clone());
                old
            }
            Intrinsic::Mem(MemOp::Swap) => {
                let (a, b) = (pointer(&args[0]), pointer(&args[1]));
                let (x, y) = (stack.load(&a), stack.load(&b));
                stack.store(&a, y);
                stack.store(&b, x);
                Value::Unit
            }
            // Read in place: copying the slice out would make a loop over it cost its length
            // a turn.
            Intrinsic::Slice(SliceOp::Len) => match &args[0] {
                Value::Ref(p, _) => Value::Int(stack.len_at(p).fit::<i64>()),
                Value::Array(xs) | Value::Buf(_, xs) => Value::Int(xs.len().fit::<i64>()),
                other => unreachable!("a slice: {other:?}"),
            },
            // The two parts of an `&mut` slice borrow, disjoint (`expr.slice.1`).
            Intrinsic::Slice(SliceOp::SplitAtMutUnchecked) => {
                let p = pointer(&args[0]);
                let (at, n) = (args[1].as_int(), args[2].as_int());
                if at < 0 || at > n {
                    return Err(TrapClass::IndexOutOfBounds);
                }
                let (at, n) = (at.low::<u32>(), n.low::<u32>());
                // Two parts of C's memory (`ffi.native.2`).
                if p.frame == crate::cmem::CMEM {
                    let a = stack.cmem().part_of(self.items, &p, 0, at);
                    let b = stack.cmem().part_of(self.items, &p, at, n - at);
                    return Ok(Value::Tuple(vec![Value::Ref(a, true), Value::Ref(b, true)]));
                }
                let start = p.span.map_or(0, |(s, _)| s);
                let mut a = p.clone();
                a.span = Some((start, at));
                let mut b = p;
                b.span = Some((start + at, n - at));
                Value::Tuple(vec![Value::Ref(a, true), Value::Ref(b, true)])
            }
            Intrinsic::Int(IntOp::RotateLeft) => Value::Int(
                args[0]
                    .as_int()
                    .rotate_left(args[1].as_int().rem_euclid(64).fit::<u32>()),
            ),
            // The ambient log (`obs.log.1`).
            Intrinsic::Log(op) => {
                let msg = crate::value::string_text(self.items, &args[1])
                    .unwrap_or_else(|| format!("{:?}", args[1]));
                // After what standard output holds (`os.stdio.2`).
                moddil_host::write_stderr(&format!("[{}] {msg}\n", op.level()));
                Value::Unit
            }
        })
    }

    /// A handle of the prelude's: a `Task`, `Sender` or `Receiver` for index `i`.
    pub(crate) fn handle(&self, name: LangType, i: usize) -> Value {
        Value::Adt {
            adt: self.prelude_adt(name),
            variant: 0,
            fields: vec![Value::Int(i.fit::<i64>())],
        }
    }

    /// A value of the prelude's struct `name`, which has no fields (`Closed`).
    pub(crate) fn unit_struct(&self, name: LangType) -> Value {
        Value::Adt {
            adt: self.prelude_adt(name),
            variant: 0,
            fields: Vec::new(),
        }
    }

    /// The prelude's `Trapped { class, at, note }`.
    pub(crate) fn trapped(&self, class: &str, at: &str, note: &str) -> Value {
        Value::Adt {
            adt: self.prelude_adt(LangType::Trapped),
            variant: 0,
            fields: vec![
                crate::value::make_string(self.items, class),
                crate::value::make_string(self.items, at),
                crate::value::make_string(self.items, note),
            ],
        }
    }

    /// `Some(v)`, or `None`.
    pub(crate) fn option_of(&self, v: Option<Value>) -> Value {
        self.option(v)
    }

    fn prelude_adt(&self, key: LangType) -> AdtId {
        self.items.lang(key).expect("a prelude type")
    }

    /// The ends of channels `v` owns, each a channel and whether the end is a sender: in its
    /// fields, its elements, a closure's captures and a `dyn` value a `Box` owns, and not
    /// through a borrow, as the glue compiled code runs on a value a task is moved finds
    /// them (`task.sched.1`). The value of each `Rc` it owns, which `load` reads, is given to
    /// `shared`.
    pub(crate) fn ends(
        &self,
        v: &Value,
        load: &dyn Fn(&Value) -> Value,
        out: &mut Vec<(usize, bool)>,
        shared: &mut Vec<Value>,
    ) {
        match v {
            Value::Tuple(vs) | Value::Array(vs) | Value::Buf(_, vs) | Value::Closure(vs) => {
                for v in vs {
                    self.ends(v, load, out, shared);
                }
            }
            Value::Owned(held) => self.ends(&held.0, load, out, shared),
            Value::Adt { adt, fields, .. } if self.items.lang(LangType::Rc) == Some(*adt) => {
                // Its box's last field: the value, unless it is a `dyn` one.
                if let Some(Value::Adt { fields, .. }) = fields.first().map(load)
                    && let Some(value) = fields.last()
                {
                    shared.push(value.clone());
                }
            }
            Value::Adt { fields, .. } if !self.end(v, out) => {
                for v in fields {
                    self.ends(v, load, out, shared);
                }
            }
            _ => {}
        }
    }

    /// The ends of channels in `v`, the value an `Rc` shares, where nothing changes it while
    /// it is shared: in its fields, its elements and a closure's captures, and not through a
    /// borrow, another `Rc`, a `dyn` value or an `UnsafeCell`.
    pub(crate) fn shared_ends(&self, v: &Value, out: &mut Vec<(usize, bool)>) {
        match v {
            Value::Tuple(vs) | Value::Array(vs) | Value::Buf(_, vs) | Value::Closure(vs) => {
                for v in vs {
                    self.shared_ends(v, out);
                }
            }
            Value::Adt { adt, fields, .. } => {
                let cell = self.items.core_item("cell", "UnsafeCell");
                let opaque = self.items.lang(LangType::Rc) == Some(*adt)
                    || cell == Some(moddil_sema::Def::Adt(*adt));
                if !opaque && !self.end(v, out) {
                    for v in fields {
                        self.shared_ends(v, out);
                    }
                }
            }
            _ => {}
        }
    }

    /// Whether `v` is a channel's end, which `out` is given: its channel, and whether it is
    /// a sender.
    pub(crate) fn end(&self, v: &Value, out: &mut Vec<(usize, bool)>) -> bool {
        let Value::Adt { adt, fields, .. } = v else {
            return false;
        };
        let is = |key| self.items.lang(key) == Some(*adt);
        let sends = is(LangType::Sender);
        match fields.first() {
            Some(Value::Int(c)) if sends || is(LangType::Receiver) => {
                out.push(((*c).low::<usize>(), sends));
                true
            }
            _ => false,
        }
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
            Value::Int(i) => u128::from((*i).cast_unsigned()),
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
                Ty::Int => Value::Int(b.low::<i64>()),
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
