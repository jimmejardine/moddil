//! The prelude's built-in functions, by what they are of; those of slices, of memory and of
//! pointers, atomics, and the `core` mod's `ffi` module.

use moddil_layout::{Scalar, Shape, scalar_of, vtable, wide};
use moddil_mir::CompileError;
use moddil_mir::{AtomicOp, FfiOp, Intrinsic, MemOp, Operand, PackedOp, PtrOp, SliceOp, TrapClass};
use moddil_sema::{Num, Ty};
use moddil_syntax::TextRange;

use crate::{
    Bufs, Catch, Cmp, Drops, Emit, Heap, Hosted, Lanes, Numbers, Operands, PlaceRef, Places, Tasks,
    Texts, Val, unsupported,
};

/// The scalar an atomic's one instruction reads and writes, for a call of one of the `atomic`
/// module's functions with the type arguments `targs` on a target whose pointers are `word`s: a
/// number's (not a float's), a `bool`'s, a `char`'s or a pointer's. `None` if the call runs the
/// module's code.
pub fn atomic_scalar(targs: &[Ty], word: Scalar) -> Option<Scalar> {
    match targs.first().map(|t| scalar_of(t, word)) {
        Some(Ok(Some(s))) if !s.is_float() && s.bits() <= 64 => Some(s),
        _ => None,
    }
}

/// The built-in functions.
pub trait Builtins<'a, 'db: 'a>: Emit<'a, 'db> {
    /// Built-in function `which` of the prelude, inline: its result written to `d`.
    fn intrinsic(
        &mut self,
        which: Intrinsic,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef<Self>,
        range: TextRange,
        catch: &Catch,
    ) -> Result<(), CompileError> {
        let out = match which {
            Intrinsic::Runtime(op) => return self.runtime_op(op, targs, args, d, range, catch),
            Intrinsic::Ffi(op) => return self.ffi(op, targs, args, d),
            Intrinsic::Ptr(op) => return self.ptr_op(op, targs, args, d),
            Intrinsic::Simd(op) => return self.simd(op, targs, args, d, range),
            Intrinsic::Buf(op) => return self.buf(op, targs, args, d, range),
            // A packed struct's bits are the integer it is (`num.packed.1`).
            Intrinsic::Packed(op) => {
                let self_ty = targs.first().cloned().unwrap_or(Ty::Unit);
                let Shape::Scalar(s) = self.layout(&self_ty)?.shape else {
                    return Err(CompileError::unsupported(
                        "a packed struct that is not an integer",
                    ));
                };
                let v = self.value(&args[0])?;
                Val::Scalar(match op {
                    PackedOp::ToBits => {
                        let at = self.as_ptr(v);
                        self.load(s, at, 0)
                    }
                    PackedOp::FromBits => v,
                })
            }
            Intrinsic::Convert(op) => self.convert(op, targs, args, d)?,
            Intrinsic::Text(of, op) => self.display_text(of, op, args)?,
            Intrinsic::Str(op) => self.str_intrinsic(op, args, d, range)?,
            Intrinsic::Slice(op) => self.slice_intrinsic(op, args, d, range)?,
            Intrinsic::Float(n @ (Num::F32 | Num::F64), op) => self.float_intrinsic(n, op, args)?,
            Intrinsic::Float(n, op) => self.half_intrinsic(n, op, args)?,
            Intrinsic::Math(n @ (Num::F32 | Num::F64), f) => self.math(n, f, args)?,
            // A 16-bit float's are the prelude's, on `f64`s.
            Intrinsic::Math(_, f) => return unsupported(f.name()),
            Intrinsic::Char(op) => self.char_intrinsic(op, args, d)?,
            Intrinsic::Int(op) => self.int_intrinsic(op, args)?,
            Intrinsic::Mem(op) => self.mem_intrinsic(op, targs, args, d)?,
            Intrinsic::Log(op) => self.log(op, args, range)?,
            // A handle's destructor, which its drop glue calls with the handle.
            Intrinsic::DropHandle(handle) => {
                let Val::Mem(at) = self.operand(&args[0])? else {
                    return unsupported(which.name());
                };
                self.native_drop(handle, at, targs)?;
                Val::Unit
            }
        };
        self.write(d, out)
    }

    /// The address the pointer `o` holds: a wide one's first word.
    fn address(&mut self, o: &Operand) -> Result<Self::V, CompileError> {
        Ok(match self.operand(o)? {
            Val::Scalar(p) => self.as_ptr(p),
            Val::Mem(w) => self.load_word(w, 0),
            Val::Unit => return Err(CompileError::internal("a pointer without bytes")),
        })
    }

    /// The pointer `o`, which is not a wide one, as an address.
    fn pointer(&mut self, o: &Operand) -> Result<Self::V, CompileError> {
        let v = self.value(o)?;
        Ok(self.as_ptr(v))
    }

    /// The `core` mod's `atomic` module's `load`, `store`, `swap` or `cas` (`op`), as one
    /// atomic instruction (`core.atomic.1`), into `d`: whether it is one, for a value of a
    /// number type (not a float), `bool`, `char` or a pointer. Each but `__store_release` is
    /// sequentially consistent, as strong as any ordering asks. Other calls run the module's code.
    fn atomic(
        &mut self,
        op: AtomicOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<bool, CompileError> {
        // (A store of an `int`, which takes no type.)
        let int = [Ty::Int];
        let targs = if op == AtomicOp::StoreRelease {
            &int
        } else {
            targs
        };
        let Some(s) = atomic_scalar(targs, self.layouts().word()) else {
            return Ok(false);
        };
        let t = &targs[0];
        let p = self.pointer(&args[0])?;
        let arg = |lw: &mut Self, k: usize| -> Result<Self::V, CompileError> {
            let v = lw.value(&args[k])?;
            Ok(lw.as_scalar(v, t, s))
        };
        let v = match op {
            AtomicOp::Load => self.atomic_load(t, s, p),
            AtomicOp::Store => {
                let v = arg(self, 1)?;
                self.atomic_store(v, p);
                return Ok(true);
            }
            AtomicOp::StoreRelease => {
                let v = self.value(&args[1])?;
                self.release_store(v, p);
                return Ok(true);
            }
            AtomicOp::Swap => {
                let v = arg(self, 1)?;
                self.atomic_swap(v, p)
            }
            AtomicOp::Cas => {
                let (current, new) = (arg(self, 1)?, arg(self, 2)?);
                self.atomic_cas(current, new, p)
            }
        };
        self.write(d, Val::Scalar(v))?;
        Ok(true)
    }

    /// A call of the `core` mod's `ptr` module into `d` (`core.ptr.2`): null pointers, a
    /// pointer's distance on in values of its type, and casts, which keep the address.
    fn ptr_op(
        &mut self,
        op: PtrOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<(), CompileError> {
        let of = || {
            let t = targs.first().cloned();
            t.ok_or_else(|| CompileError::internal(format!("`{}` without its type", op.name())))
        };
        let v = match op {
            PtrOp::Null | PtrOp::NullMut => self.null(),
            // The value dropped where it is: a `dyn` one by its vtable's drop (`core.ptr.1`).
            PtrOp::DropInPlace => {
                let t = of()?;
                if let Ty::Dyn(..) = t {
                    let Val::Mem(w) = self.operand(&args[0])? else {
                        return Err(CompileError::unsupported("a `dyn` pointer not in memory"));
                    };
                    let p = self.load_word(w, 0);
                    let vt = self.load_word(w, self.wide_at(wide::META));
                    return self.drop_dyn(p, vt);
                }
                let p = self.pointer(&args[0])?;
                return self.drop_value(p, &t);
            }
            // The value at the pointer, moved out (`core.ptr.1`).
            PtrOp::Read => {
                let t = of()?;
                let p = self.pointer(&args[0])?;
                let v = self.take_at(p, &t)?;
                return self.write(d, v);
            }
            // The value moved to where the pointer points, what was there not dropped
            // (`core.ptr.1`).
            PtrOp::Write => {
                let t = of()?;
                let p = self.pointer(&args[0])?;
                let v = self.operand(&args[1])?;
                return self.write(&PlaceRef::at(p, t), v);
            }
            PtrOp::IsNull => {
                let p = self.pointer(&args[0])?;
                let null = self.null();
                let is = self.cmp(Cmp::Eq, p, null);
                self.boolean(is)
            }
            PtrOp::Add | PtrOp::AddMut => {
                let size = self.layout(&of()?)?.size;
                let p = self.pointer(&args[0])?;
                let n = self.value(&args[1])?;
                let by = self.mul_int(n, i64::from(size));
                self.index_any(p, by)
            }
            PtrOp::AddrEq => {
                let a = self.address(&args[0])?;
                let b = self.address(&args[1])?;
                let is = self.cmp(Cmp::Eq, a, b);
                self.boolean(is)
            }
            PtrOp::Cast | PtrOp::CastMutTo => self.value(&args[0])?,
            // The same pointer, to change through (`core.ptr.1`).
            PtrOp::CastMut => {
                let v = self.operand(&args[0])?;
                return self.write(d, v);
            }
        };
        self.write(d, Val::Scalar(v))
    }

    /// A call of the `core` mod's `ffi` module into `d` (`ffi.core.1`): a borrow made of a
    /// pointer and a length, a borrow's pointer, and a box to its raw pointer and back. A box is
    /// its `Buf`: its memory's address, its length and its capacity (both 1).
    fn ffi(
        &mut self,
        op: FfiOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<(), CompileError> {
        match op {
            // The memory `into_raw` gave, freed as the box's would be, its value already gone:
            // for a struct whose last field is a `dyn`, its size and alignment from the vtable
            // (`rc.dyn.1`).
            FfiOp::FreeRaw => {
                let t = targs.first().ok_or("`free_raw` without its type")?;
                let l = self.layout(t)?;
                let size = self.int(i64::from(l.size));
                let align = self.int(i64::from(l.align.max(1)));
                let (p, size, align) = if self.layouts().unsized_adt(t) {
                    let Val::Mem(w) = self.operand(&args[0])? else {
                        return Err(CompileError::unsupported("a wide pointer not in memory"));
                    };
                    let p = self.load_word(w, self.wide_at(wide::DATA));
                    let vt = self.load_word(w, self.wide_at(wide::META));
                    let va = self.load_len(vt, self.vtable_at(vtable::ALIGN));
                    let vs = self.load_len(vt, self.vtable_at(vtable::SIZE));
                    let off = self.aligned_up(size, va);
                    let end = self.add(off, vs);
                    let bigger = self.cmp(Cmp::Ugt, va, align);
                    let align = self.pick(bigger, va, align);
                    (p, self.aligned_up(end, align), align)
                } else {
                    (self.pointer(&args[0])?, size, align)
                };
                self.heap(Heap::Free, &[p, size, align])?;
                Ok(())
            }
            FfiOp::Slice | FfiOp::SliceMut | FfiOp::Text => {
                let p = self.value(&args[0])?;
                let n = self.value(&args[1])?;
                let w = self.wide(p, n);
                self.write(d, Val::Mem(w))
            }
            FfiOp::PtrOf | FfiOp::TextPtr => {
                let (p, _) = self.text(&args[0])?;
                self.write(d, Val::Scalar(p))
            }
            FfiOp::IntoRaw => {
                let Val::Mem(b) = self.operand(&args[0])? else {
                    return Err(CompileError::unsupported("a box not in memory"));
                };
                let p = self.load_word(b, 0);
                self.write(d, Val::Scalar(p))
            }
            FfiOp::FromRaw => {
                let p = self.pointer(&args[0])?;
                let a = self.addr_of(d)?;
                let w = self.wb();
                let one = self.int(1);
                self.store_word(p, a, 0);
                self.store_word(one, a, w);
                self.store_word(one, a, 2 * w);
                Ok(())
            }
            // The bytes before the first NUL.
            FfiOp::CLen => {
                let p = self.pointer(&args[0])?;
                let zero = self.int(0);
                let head = self.loop_head(zero);
                let i = head.1;
                let at = self.index(p, i);
                let byte = self.load(Scalar::I8, at, 0);
                let end = self.cmp_int(Cmp::Eq, byte, 0);
                let (more, done) = (self.new_block(), self.new_block());
                self.branch(end, done, more);
                self.begin(more);
                let next = self.add_int(i, 1);
                self.repeat(head, next);
                self.begin(done);
                self.write(d, Val::Scalar(i))
            }
        }
    }

    /// `x` rounded up to a multiple of `align`, a power of two: `(x + align - 1) & -align`.
    fn aligned_up(&mut self, x: Self::V, align: Self::V) -> Self::V {
        let x = self.add(x, align);
        let x = self.add_int(x, -1);
        let mask = self.neg(align);
        self.and(x, mask)
    }

    /// A built-in of a slice (`expr.slice.1`).
    fn slice_intrinsic(
        &mut self,
        op: SliceOp,
        args: &[Operand],
        d: &PlaceRef<Self>,
        range: TextRange,
    ) -> Result<Val<Self>, CompileError> {
        let name = op.name();
        let Val::Mem(s) = self.operand(&args[0])? else {
            return Err(CompileError::internal("a slice without its length"));
        };
        Ok(match op {
            SliceOp::Len => Val::Scalar(self.load_len(s, self.wide_at(wide::META))),
            // The two parts of an `&mut` slice borrow, disjoint (`expr.slice.1`).
            SliceOp::SplitAtMutUnchecked => {
                // The element's type as the call has it (the impl's is a parameter).
                let Ty::Ref(_, slice) = self.operand_ty(&args[0])? else {
                    return unsupported(name);
                };
                let Ty::Slice(elem) = &*slice else {
                    return unsupported(name);
                };
                let stride = self.layout(elem)?.stride();
                let p = self.load_word(s, 0);
                let at = self.value(&args[1])?;
                let n = self.value(&args[2])?;
                let lo = self.cmp_int(Cmp::Sge, at, 0);
                let hi = self.cmp(Cmp::Sle, at, n);
                let ok = self.both(lo, hi);
                self.check(ok, TrapClass::IndexOutOfBounds, range);
                let a = self.addr_of(d)?;
                let l = self.layout(&d.ty)?;
                let Shape::Fields(fs) = &l.shape else {
                    return unsupported(name);
                };
                let off = self.mul_int(at, i64::from(stride));
                let q = self.index(p, off);
                let rest = self.sub(n, at);
                let fa = self.offset(a, fs[0].0);
                let fb = self.offset(a, fs[1].0);
                let w = self.wb();
                self.store_word(p, fa, 0);
                self.store_word(at, fa, w);
                self.store_word(q, fb, 0);
                self.store_word(rest, fb, w);
                Val::Unit
            }
        })
    }

    /// A free built-in on memory, `swap` or `replace`; or `compile_error`.
    fn mem_intrinsic(
        &mut self,
        op: MemOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<Val<Self>, CompileError> {
        let name = op.name();
        Ok(match op {
            MemOp::Swap => {
                let (a, b) = (self.pointer(&args[0])?, self.pointer(&args[1])?);
                let Some(t) = targs.first() else {
                    return unsupported(name);
                };
                let l = self.layout(t)?;
                let tmp = self.slot(&l);
                self.copy(tmp, a, l.size);
                self.copy(a, b, l.size);
                self.copy(b, tmp, l.size);
                Val::Unit
            }
            // Compile-time code's error, reached when the program runs: a trap
            // (`comptime.error.1`).
            MemOp::CompileError => {
                let span = self.cx().span;
                self.trap(TrapClass::Unreachable, span);
                // What follows is never reached: in a block of its own.
                let dead = self.new_block();
                self.begin(dead);
                Val::Unit
            }
            // `__rc_claim`'s, on the value its `Rc` shares. A `dyn` one is not looked into.
            MemOp::Shared => {
                if let (Val::Scalar(p), Some(t)) = (self.operand(&args[0])?, targs.first()) {
                    let p = self.as_ptr(p);
                    self.shared(p, t)?;
                }
                Val::Unit
            }
            // Rebias glue's, on a part of the value: what the part's type says (`rc.task.2`).
            MemOp::Rebias => match (self.operand(&args[0])?, targs.first()) {
                (Val::Scalar(p), Some(t)) => {
                    let p = self.as_ptr(p);
                    self.rebias(p, t)?;
                    Val::Unit
                }
                // A `dyn` value's borrow: its address and its vtable.
                (Val::Mem(w), Some(Ty::Dyn(..))) => {
                    let data = self.load_word(w, 0);
                    let vt = self.load_word(w, self.wide_at(wide::META));
                    self.rebias_dyn(data, vt)?;
                    Val::Unit
                }
                _ => return unsupported(name),
            },
            MemOp::Replace => {
                let p = self.pointer(&args[0])?;
                // The old value, out first, then the new one in.
                let old = self.take_at(p, &d.ty)?;
                let new = self.operand(&args[1])?;
                self.write(&PlaceRef::at(p, d.ty.clone()), new)?;
                old
            }
        })
    }
}

impl<'a, 'db: 'a, E: Emit<'a, 'db>> Builtins<'a, 'db> for E {}
