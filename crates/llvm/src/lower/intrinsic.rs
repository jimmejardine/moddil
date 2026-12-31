//! The prelude's built-in functions, inline: those of slices, of memory, of pointers, of
//! `Buf` and of text.

use moddil_layout::{Shape, Tag, vtable, wide};
use moddil_mir::{
    BufOp, CharOp, Helper, Intrinsic, MemOp, Operand, PackedOp, Place, Prim, PtrOp, Rebias,
    SliceOp, StrOp, TextOp, TrapClass,
};
use moddil_rt::RtFn;
use moddil_sema::{Num, Ty};
use moddil_syntax::TextRange;

use super::body::{Lower, PlaceRef, Val};
use super::call::Run;
use super::scalar_type;
use crate::ffi::{self, Value};

/// A built-in function LLVM's lowering does not compile yet.
pub(super) fn unsupported<T>(name: &str) -> Result<T, String> {
    Err(format!("the built-in function `{name}`"))
}

/// What is done to a `Buf`'s storage.
#[derive(Clone, Copy)]
pub(super) enum Heap {
    Alloc,
    Realloc,
    /// Made (from a null address), grown or shrunk: null where there is no room
    /// (`alloc.try.1`).
    TryRealloc,
    Free,
}

impl Lower<'_, '_> {
    /// Built-in function `which` of the prelude, inline: its result written to `d`.
    pub(super) fn intrinsic(
        &mut self,
        which: Intrinsic,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
        range: TextRange,
        catch: &Option<(Place, moddil_mir::BlockId)>,
    ) -> Result<(), String> {
        let out = match which {
            Intrinsic::Runtime(op) => return self.runtime_op(op, targs, args, d, range, catch),
            Intrinsic::Ptr(op) => return self.ptr_op(op, targs, args, d),
            // A packed struct's bits are the integer it is (`num.packed.1`).
            Intrinsic::Packed(op) => {
                let self_ty = targs.first().cloned().unwrap_or(Ty::Unit);
                let Shape::Scalar(t) = self.layout(&self_ty)?.shape else {
                    return Err("a packed struct that is not an integer".to_string());
                };
                let Val::Scalar(v) = self.operand(&args[0])? else {
                    return Err("a packed struct's bits".to_string());
                };
                Val::Scalar(match op {
                    PackedOp::ToBits => {
                        let ir = &self.c.ir;
                        ir.load(scalar_type(ir, t), self.as_ptr(v), 1)
                    }
                    PackedOp::FromBits => v,
                })
            }
            Intrinsic::Buf(op) => return self.buf(op, targs, args, d, range),
            Intrinsic::Convert(op) => self.convert(op, targs, args, d)?,
            Intrinsic::Text(of, op) => self.display_text(of, op, args)?,
            Intrinsic::Str(op) => self.str_intrinsic(op, args, d, range)?,
            Intrinsic::Slice(op) => self.slice_intrinsic(op, args, d, range)?,
            Intrinsic::Float(n @ (Num::F32 | Num::F64), op) => self.float_intrinsic(n, op, args)?,
            Intrinsic::Float(n, op) => self.half_intrinsic(n, op, args)?,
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
            Intrinsic::Ffi(op) => return self.ffi(op, targs, args, d),
            Intrinsic::Simd(op) => return self.simd(op, targs, args, d, range),
        };
        self.write(d, out)
    }

    /// A pointer's address: a wide one's first word.
    fn address(&mut self, o: &Operand) -> Result<Value, String> {
        Ok(match self.operand(o)? {
            Val::Scalar(p) => self.as_ptr(p),
            Val::Mem(w) => self.load_word(w, 0),
            Val::Unit => return Err("a pointer without bytes".to_string()),
        })
    }

    /// The pointer `o` is.
    fn pointer(&mut self, o: &Operand) -> Result<Value, String> {
        let v = self.value(o)?;
        Ok(self.as_ptr(v))
    }

    /// A call of the `core` mod's `ptr` module into `d` (`core.ptr.2`): null pointers, a
    /// pointer's distance on in values of its type, and casts, which keep the address.
    fn ptr_op(
        &mut self,
        op: PtrOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
    ) -> Result<(), String> {
        let v = match op {
            PtrOp::Null | PtrOp::NullMut => self.c.ir.null(),
            // The value dropped where it is: a `dyn` one by its vtable's drop (`core.ptr.1`).
            PtrOp::DropInPlace => {
                let t = targs
                    .first()
                    .cloned()
                    .ok_or("`drop_in_place` without its type")?;
                if let Ty::Dyn(..) = t {
                    let Val::Mem(w) = self.operand(&args[0])? else {
                        return Err("a `dyn` pointer not in memory".to_string());
                    };
                    let p = self.load_word(w, 0);
                    let vt = self.load_word(w, 8 * wide::META);
                    self.drop_dyn(p, vt)?;
                } else {
                    let p = self.pointer(&args[0])?;
                    self.drop_value(p, &t)?;
                }
                return Ok(());
            }
            // The value at the pointer, moved out (`core.ptr.1`).
            PtrOp::Read => {
                let t = targs.first().cloned().ok_or("`read` without its type")?;
                let p = self.pointer(&args[0])?;
                let v = self.take_at(p, &t)?;
                return self.write(d, v);
            }
            // The value moved to where the pointer points, what was there not dropped
            // (`core.ptr.1`).
            PtrOp::Write => {
                let t = targs.first().cloned().ok_or("`write` without its type")?;
                let p = self.pointer(&args[0])?;
                let v = self.operand(&args[1])?;
                return self.write(&PlaceRef::at(p, t), v);
            }
            PtrOp::IsNull => {
                let p = self.pointer(&args[0])?;
                self.compare(ffi::int::EQ, p, self.c.ir.null())
            }
            PtrOp::Add | PtrOp::AddMut => {
                let t = targs.first().ok_or("`ptr::add` without its type")?;
                let size = i64::from(self.layout(t)?.size);
                let p = self.pointer(&args[0])?;
                let n = self.value(&args[1])?;
                let ir = &self.c.ir;
                ir.index_any(p, ir.mul(n, ir.i64(size)))
            }
            PtrOp::AddrEq => {
                let a = self.address(&args[0])?;
                let b = self.address(&args[1])?;
                self.compare(ffi::int::EQ, a, b)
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

    /// A built-in of a slice (`expr.slice.1`).
    fn slice_intrinsic(
        &mut self,
        op: SliceOp,
        args: &[Operand],
        d: &PlaceRef,
        range: TextRange,
    ) -> Result<Val, String> {
        let name = op.name();
        Ok(match op {
            SliceOp::Len => {
                let Val::Mem(w) = self.operand(&args[0])? else {
                    return Err("a slice without its length".to_string());
                };
                Val::Scalar(self.load_len(w, 8 * wide::META))
            }
            // The two parts of an `&mut` slice borrow, disjoint (`expr.slice.1`).
            SliceOp::SplitAtMutUnchecked => {
                // The element's type as the call has it (the impl's is a parameter).
                let Ty::Ref(_, slice) = self.operand_ty(&args[0])? else {
                    return unsupported(name);
                };
                let Ty::Slice(elem) = &*slice else {
                    return unsupported(name);
                };
                let stride = {
                    let e = self.layout(elem)?;
                    e.size.div_ceil(e.align) * e.align
                };
                let Val::Mem(w) = self.operand(&args[0])? else {
                    return unsupported(name);
                };
                let p = self.load_word(w, 0);
                let at = self.value(&args[1])?;
                let n = self.value(&args[2])?;
                let ir = &self.c.ir;
                let lo = ir.icmp(ffi::int::SGE, at, ir.i64(0));
                let hi = ir.icmp(ffi::int::SLE, at, n);
                let ok = ir.and(lo, hi);
                self.check(ok, TrapClass::IndexOutOfBounds, range)?;
                let a = self.addr_of(d)?;
                let l = self.layout(&d.ty)?;
                let Shape::Fields(fs) = &l.shape else {
                    return unsupported(name);
                };
                let (oa, ob) = (fs[0].0, fs[1].0);
                let ir = &self.c.ir;
                let q = ir.index(p, ir.mul(at, ir.i64(i64::from(stride))));
                let rest = ir.sub(n, at);
                let fa = ir.offset(a, u64::from(oa));
                let fb = ir.offset(a, u64::from(ob));
                self.store_word(p, fa, 0);
                self.store_word(at, fa, 8);
                self.store_word(q, fb, 0);
                self.store_word(rest, fb, 8);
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
        d: &PlaceRef,
    ) -> Result<Val, String> {
        let name = op.name();
        Ok(match op {
            MemOp::Swap => {
                let (Val::Scalar(a), Val::Scalar(b)) =
                    (self.operand(&args[0])?, self.operand(&args[1])?)
                else {
                    return unsupported(name);
                };
                let Some(t) = targs.first().cloned() else {
                    return unsupported(name);
                };
                let (a, b) = (self.as_ptr(a), self.as_ptr(b));
                let l = self.layout(&t)?;
                let tmp = self.slot(&l);
                self.copy(tmp, a, l.size);
                self.copy(a, b, l.size);
                self.copy(b, tmp, l.size);
                Val::Unit
            }
            // Compile-time code's error, reached when the program runs: a trap
            // (`comptime.error.1`).
            MemOp::CompileError => {
                let span = self.span;
                self.trap(TrapClass::Unreachable, span)?;
                // What follows is never reached: in a block of its own.
                let dead = self.new_block();
                self.c.ir.at(dead);
                Val::Unit
            }
            // Rebias glue's, on a part of the value: what the part's type says (`rc.task.2`).
            // `__rc_claim`'s, on the value its `Rc` shares. A `dyn` one is not looked into.
            MemOp::Shared => {
                if let (Val::Scalar(p), Some(t)) = (self.operand(&args[0])?, targs.first()) {
                    let p = self.as_ptr(p);
                    let how = self.c.mono.shared(t);
                    self.moved(p, how)?;
                }
                Val::Unit
            }
            MemOp::Rebias => match (self.operand(&args[0])?, targs.first()) {
                (Val::Scalar(p), Some(t)) => {
                    let p = self.as_ptr(p);
                    match self.c.mono.rebias(t) {
                        Some(Rebias::Dyn) => {
                            return Err("a `dyn` value moved to a task by itself".to_string());
                        }
                        how => self.moved(p, how)?,
                    }
                    Val::Unit
                }
                // A `dyn` value's borrow: its address and its vtable.
                (Val::Mem(w), Some(Ty::Dyn(..))) => {
                    let data = self.load_word(w, 0);
                    let vt = self.load_word(w, 8 * wide::META);
                    self.rebias_dyn(data, vt)?;
                    Val::Unit
                }
                _ => return unsupported(name),
            },
            MemOp::Replace => {
                let Val::Scalar(p) = self.operand(&args[0])? else {
                    return unsupported(name);
                };
                let p = self.as_ptr(p);
                // The old value, out first, then the new one in.
                let old = self.take_at(p, &d.ty)?;
                let new = self.operand(&args[1])?;
                self.write(&PlaceRef::at(p, d.ty.clone()), new)?;
                old
            }
        })
    }

    /// Runs on the value at `addr` what a task it was moved to runs (`rc.task.2`): the
    /// prelude's claim, or its type's glue.
    pub(super) fn moved(&mut self, addr: Value, how: Option<Rebias>) -> Result<(), String> {
        let span = self.span;
        match how {
            Some(Rebias::Claim(claim)) => {
                let f = self.c.declare(&claim)?;
                let vals = self.pass_value(Val::Scalar(addr), &f.params[0])?;
                self.emit_call(Run::Direct(f), vals, None, span)
            }
            Some(Rebias::Glue(code)) => {
                let f = self.c.glue_fn(&code)?;
                self.emit_call(Run::Direct(f), vec![addr], None, span)
            }
            Some(Rebias::Dyn) | None => Ok(()),
        }
    }

    /// The same of the `dyn` value at `addr` whose vtable is `vt`: the rebias glue of the
    /// type it holds, its vtable's [`vtable::MOVED`] word, if the type has any.
    fn rebias_dyn(&mut self, addr: Value, vt: Value) -> Result<(), String> {
        let glue = self.load_word(vt, self.vtable_at(vtable::MOVED));
        let (some, after) = (self.new_block(), self.new_block());
        let ir = &self.c.ir;
        let none = ir.icmp(ffi::int::EQ, glue, ir.null());
        ir.cond_br(none, after, some);
        ir.at(some);
        let params = vec![Ty::reference(true, Ty::Unit)];
        let span = self.span;
        self.emit_call(
            Run::Indirect(glue, params, Ty::Unit, false),
            vec![addr],
            None,
            span,
        )?;
        self.c.ir.br(after);
        self.c.ir.at(after);
        Ok(())
    }

    // ----- `Buf` -----------------------------------------------------------------------------

    /// A `Buf`'s storage made (`args`: its size and alignment), grown or shrunk (the
    /// storage, its size, the new size and its alignment) or freed (the storage, its size
    /// and alignment): new storage's address. Through the prelude's `__heap_*` if the
    /// program installs an allocator, by the runtime if not.
    pub(super) fn heap(&mut self, op: Heap, args: &[Value]) -> Result<Option<Value>, String> {
        let (prelude, rt) = match op {
            Heap::Alloc => (Helper::HeapAlloc, RtFn::Alloc),
            Heap::Realloc => (Helper::HeapRealloc, RtFn::Realloc),
            Heap::TryRealloc => (Helper::HeapTryRealloc, RtFn::TryRealloc),
            Heap::Free => (Helper::HeapFree, RtFn::Free),
        };
        if self.c.uses_alloc {
            self.prelude_call(prelude, args)
        } else {
            Ok(self.rt_call(rt, args))
        }
    }

    /// Frees the memory of a `Buf<dyn Trait>` (of `cap` values, or one) at `p`, by its
    /// vtable's size and alignment.
    pub(super) fn free_dyn(
        &mut self,
        p: Value,
        vt: Value,
        cap: Option<Value>,
    ) -> Result<(), String> {
        let size = self.load_len(vt, self.vtable_at(vtable::SIZE));
        let align = self.load_len(vt, self.vtable_at(vtable::ALIGN));
        let bytes = match cap {
            Some(c) => self.c.ir.mul(size, c),
            None => size,
        };
        self.heap(Heap::Free, &[p, bytes, align])?;
        Ok(())
    }

    /// A `Buf`'s built-in function: its address, length and capacity, from a borrow of it.
    fn buf(
        &mut self,
        op: BufOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
        range: TextRange,
    ) -> Result<(), String> {
        let name = op.name();
        let elem = targs.first().cloned().ok_or("a `Buf` without its type")?;
        if matches!(elem, Ty::Dyn(..))
            && !matches!(
                op,
                BufOp::Len | BufOp::AsSlice | BufOp::AsMutSlice | BufOp::Free
            )
        {
            return Err(format!("`Buf<{elem}>::{name}`"));
        }
        let (stride, align) = if let Ty::Dyn(..) = elem {
            (0, 8)
        } else {
            let e = self.layout(&elem)?;
            (e.size.div_ceil(e.align) * e.align, e.align)
        };
        let stride_v = self.c.ir.i64(i64::from(stride));
        let align_v = self.c.ir.i64(i64::from(align));
        let elem_at = |lw: &Self, p: Value, i: Value| {
            let ir = &lw.c.ir;
            ir.index_any(p, ir.mul(i, stride_v))
        };
        // The new `Buf` itself, for the two that make one.
        if matches!(op, BufOp::WithCapacity | BufOp::FromArray) {
            let a = self.addr_of(d)?;
            let (n, len, src) = if op == BufOp::WithCapacity {
                let n = self.value(&args[0])?;
                let ir = &self.c.ir;
                let zero = ir.i64(0);
                let neg = ir.icmp(ffi::int::SLT, n, zero);
                let n = ir.select(neg, zero, n);
                // No more than its bytes can be counted: the allocator has no such room.
                let most = ir.i64(i64::MAX / i64::from(stride).max(1));
                let over = ir.icmp(ffi::int::SLT, most, n);
                (ir.select(over, most, n), zero, None)
            } else {
                let Ty::Array(_, k) = self.operand_ty(&args[0])? else {
                    return Err("`from_array` of a value that is not an array".to_string());
                };
                let Ty::Len(k) = *k else {
                    return Err("an array of unknown length".to_string());
                };
                let n = self.c.ir.i64(k);
                (n, n, Some(self.operand(&args[0])?))
            };
            let bytes = self.c.ir.mul(n, stride_v);
            let p = self
                .heap(Heap::Alloc, &[bytes, align_v])?
                .ok_or("new storage without an address")?;
            if let Some(Val::Mem(src)) = src {
                self.c.ir.memmove(p, src, bytes);
            }
            self.store_word(p, a, 0);
            self.store_word(len, a, 8);
            self.store_word(n, a, 16);
            return Ok(());
        }
        // One whose storage is not made yet: no address, and no room.
        if op == BufOp::Unmade {
            let a = self.addr_of(d)?;
            let ir = &self.c.ir;
            ir.memset(a, ir.i8(0), ir.i64(24));
            return Ok(());
        }
        // The buffer, given up, holds exactly its array's elements (`repeat_array`): they
        // move into the array, and its storage is freed.
        if op == BufOp::IntoArray {
            let Ty::Array(_, k) = &d.ty else {
                return Err("`into_array` into something that is not an array".to_string());
            };
            let Ty::Len(k) = **k else {
                return Err("an array of unknown length".to_string());
            };
            let Val::Mem(src) = self.operand(&args[0])? else {
                return Err("a `Buf` not in memory".to_string());
            };
            let p = self.load_word(src, 0);
            let cap = self.load_len(src, 16);
            let a = self.addr_of(d)?;
            let ir = &self.c.ir;
            ir.memmove(a, p, ir.i64(k * i64::from(stride)));
            let size = ir.mul(cap, stride_v);
            self.heap(Heap::Free, &[p, size, align_v])?;
            return Ok(());
        }
        // The others take the `Buf` by borrow.
        let Val::Scalar(b) = self.operand(&args[0])? else {
            return Err("a `Buf` not by borrow".to_string());
        };
        let b = self.as_ptr(b);
        let p = self.load_word(b, 0);
        let n = self.load_len(b, 8);
        let cap = self.load_len(b, 16);
        let out = match op {
            BufOp::Len => Val::Scalar(n),
            BufOp::Capacity => Val::Scalar(cap),
            BufOp::AsSlice | BufOp::AsMutSlice => {
                if let Ty::Dyn(..) = elem {
                    // A `[dyn Trait]`: its vtable too.
                    let w3 = self.scratch(24);
                    self.store_word(p, w3, 0);
                    self.store_word(n, w3, 8);
                    let vt = self.load_word(b, 24);
                    self.store_word(vt, w3, 16);
                    Val::Mem(w3)
                } else {
                    Val::Mem(self.wide(p, n))
                }
            }
            // Its storage, back to where it came from: drop glue's last step. A
            // `Buf<dyn Trait>`'s is as large and as aligned as its vtable says.
            BufOp::Free => {
                if let Ty::Dyn(..) = elem {
                    let vt = self.load_word(b, 24);
                    self.free_dyn(p, vt, Some(cap))?;
                } else {
                    let bytes = self.c.ir.mul(cap, stride_v);
                    self.heap(Heap::Free, &[p, bytes, align_v])?;
                }
                Val::Unit
            }
            BufOp::SetCapacity | BufOp::TrySetCapacity => {
                let c = self.value(&args[1])?;
                let ir = &self.c.ir;
                let small = ir.icmp(ffi::int::SLT, c, n);
                let c = ir.select(small, n, c);
                // No more than its bytes can be counted: the allocator has no such room.
                let most = ir.i64(i64::MAX / i64::from(stride).max(1));
                let over = ir.icmp(ffi::int::SLT, most, c);
                let c = ir.select(over, most, c);
                let old = ir.mul(cap, stride_v);
                let new = ir.mul(c, stride_v);
                if op == BufOp::SetCapacity {
                    let q = self
                        .heap(Heap::Realloc, &[p, old, new, align_v])?
                        .ok_or("new storage without an address")?;
                    self.store_word(q, b, 0);
                    self.store_word(c, b, 16);
                    Val::Unit
                } else {
                    // The buffer is left as it is where there is no room.
                    let q = self
                        .heap(Heap::TryRealloc, &[p, old, new, align_v])?
                        .ok_or("new storage without an address")?;
                    let q = self.as_ptr(q);
                    let ir = &self.c.ir;
                    let made = ir.icmp(ffi::int::NE, q, ir.null());
                    self.store_word(ir.select(made, q, p), b, 0);
                    self.store_word(ir.select(made, c, cap), b, 16);
                    Val::Scalar(self.boolean(made))
                }
            }
            BufOp::Push | BufOp::Insert => {
                let room = self.c.ir.icmp(ffi::int::SLT, n, cap);
                self.check(room, TrapClass::CapacityExceeded, range)?;
                let (i, x) = if op == BufOp::Push {
                    (n, &args[1])
                } else {
                    let i = self.value(&args[1])?;
                    let ok = self.c.ir.icmp(ffi::int::ULE, i, n);
                    self.check(ok, TrapClass::IndexOutOfBounds, range)?;
                    // Those from `i` on, one along.
                    let from = elem_at(self, p, i);
                    let ir = &self.c.ir;
                    let to = ir.index_any(from, stride_v);
                    let bytes = ir.mul(ir.sub(n, i), stride_v);
                    ir.memmove(to, from, bytes);
                    (i, &args[2])
                };
                let at = elem_at(self, p, i);
                let v = self.operand(x)?;
                self.write(&PlaceRef::at(at, elem.clone()), v)?;
                let n1 = self.c.ir.add(n, self.c.ir.i64(1));
                self.store_word(n1, b, 8);
                Val::Unit
            }
            // The slice's elements' bytes, after the buffer's: one copy.
            BufOp::ExtendFromSlice => {
                let Val::Mem(items) = self.operand(&args[1])? else {
                    return Err("a slice without its length".to_string());
                };
                let from = self.load_word(items, 8 * wide::DATA);
                let k = self.load_len(items, 8 * wide::META);
                let ir = &self.c.ir;
                let fits = ir.icmp(ffi::int::SLE, k, ir.sub(cap, n));
                self.check(fits, TrapClass::CapacityExceeded, range)?;
                let to = elem_at(self, p, n);
                let ir = &self.c.ir;
                ir.memmove(to, from, ir.mul(k, stride_v));
                self.store_word(ir.add(n, k), b, 8);
                Val::Unit
            }
            // The value, written `k` times after the buffer's elements.
            BufOp::ExtendRepeat => {
                let k = self.value(&args[2])?;
                let ir = &self.c.ir;
                let zero = ir.i64(0);
                let none = ir.icmp(ffi::int::SLT, k, zero);
                let k = ir.select(none, zero, k);
                let fits = ir.icmp(ffi::int::SLE, k, ir.sub(cap, n));
                self.check(fits, TrapClass::CapacityExceeded, range)?;
                let v = self.operand(&args[1])?;
                let (head, body, done) = (self.new_block(), self.new_block(), self.new_block());
                let ir = &self.c.ir;
                let end = ir.add(n, k);
                let from = ir.current();
                ir.br(head);
                ir.at(head);
                let i = ir.phi(ir.i64, &[(n, from)]);
                let more = ir.icmp(ffi::int::SLT, i, end);
                ir.cond_br(more, body, done);
                ir.at(body);
                let at = elem_at(self, p, i);
                self.write(&PlaceRef::at(at, elem.clone()), v)?;
                let ir = &self.c.ir;
                ir.add_incoming(i, ir.add(i, ir.i64(1)), ir.current());
                ir.br(head);
                ir.at(done);
                self.store_word(end, b, 8);
                Val::Unit
            }
            BufOp::Pop => {
                // An `Option<T>`: `None`, or `Some` of the last element, moved out.
                let l = self.layout(&d.ty)?;
                let Shape::Enum { tag, variants } = &l.shape else {
                    return Err(format!("`pop` into a `{}`", d.ty));
                };
                let (tag, payload) = (tag.clone(), variants[1][0].0);
                let a = self.addr_of(d)?;
                let (none, some, join) = (self.new_block(), self.new_block(), self.new_block());
                let ir = &self.c.ir;
                let empty = ir.icmp(ffi::int::EQ, n, ir.i64(0));
                ir.cond_br(empty, none, some);
                ir.at(none);
                self.set_variant(a, &tag, 0);
                self.c.ir.br(join);
                self.c.ir.at(some);
                let last = self.c.ir.sub(n, self.c.ir.i64(1));
                let at = elem_at(self, p, last);
                let to = self.c.ir.offset(a, u64::from(payload));
                self.copy(to, at, stride);
                self.set_variant(a, &tag, 1);
                self.store_word(last, b, 8);
                self.c.ir.br(join);
                self.c.ir.at(join);
                return Ok(());
            }
            BufOp::Remove => {
                let i = self.value(&args[1])?;
                let ok = self.c.ir.icmp(ffi::int::ULT, i, n);
                self.check(ok, TrapClass::IndexOutOfBounds, range)?;
                let at = elem_at(self, p, i);
                let v = self.take_at(at, &elem)?;
                self.write(d, v)?;
                // Those after it, one back.
                let ir = &self.c.ir;
                let from = ir.index_any(at, stride_v);
                let k = ir.sub(ir.sub(n, i), ir.i64(1));
                ir.memmove(at, from, ir.mul(k, stride_v));
                self.store_word(ir.sub(n, ir.i64(1)), b, 8);
                return Ok(());
            }
            BufOp::Swap => {
                let i = self.value(&args[1])?;
                let j = self.value(&args[2])?;
                let ok = self.c.ir.icmp(ffi::int::ULT, i, n);
                self.check(ok, TrapClass::IndexOutOfBounds, range)?;
                let ok = self.c.ir.icmp(ffi::int::ULT, j, n);
                self.check(ok, TrapClass::IndexOutOfBounds, range)?;
                let x = elem_at(self, p, i);
                let y = elem_at(self, p, j);
                let e = self.layout(&elem)?;
                let tmp = self.slot(&e);
                self.copy(tmp, x, stride);
                self.c.ir.memmove(x, y, stride_v);
                self.copy(y, tmp, stride);
                Val::Unit
            }
            // Made or given up above.
            BufOp::WithCapacity | BufOp::FromArray | BufOp::IntoArray | BufOp::Unmade => {
                return Err(format!("`Buf::{name}`"));
            }
        };
        self.write(d, out)
    }

    // ----- text ------------------------------------------------------------------------------

    /// A `&str` (in a new slot) of the text the host's `text` gives for `code`.
    fn host_text(&mut self, code: u32, lo: Value, hi: Value, p: Value, n: Value) -> Value {
        let len = self.scratch(8);
        let code = self.c.ir.i32(code);
        let at = self
            .rt_call(RtFn::Text, &[code, lo, hi, p, n, len])
            .expect("an address");
        let n = self.load_len(len, 0);
        self.wide(at, n)
    }

    /// A built-in of `str` (`text.string.inline.1`, `text.pos.1`, `text.bytes.1`).
    fn str_intrinsic(
        &mut self,
        op: StrOp,
        args: &[Operand],
        d: &PlaceRef,
        range: TextRange,
    ) -> Result<Val, String> {
        let name = op.name();
        Ok(match op {
            StrOp::Len => {
                let (_, n) = self.text(&args[0])?;
                Val::Scalar(n)
            }
            // A byte of the text (`text.string.inline.1`).
            StrOp::ByteAt => {
                let (p, n) = self.text(&args[0])?;
                let i = self.value(&args[1])?;
                let ok = self.c.ir.icmp(ffi::int::ULT, i, n);
                self.check(ok, TrapClass::IndexOutOfBounds, range)?;
                let ir = &self.c.ir;
                Val::Scalar(ir.load(ir.i8, ir.index(p, i), 1))
            }
            // The character at a byte offset, if one starts there: an `Option<char>`, whose
            // `None` is the first value past the last character (its niche).
            StrOp::CharAtByte => {
                self.char_option(&d.ty, name)?;
                let (p, n) = self.text(&args[0])?;
                let i = self.value(&args[1])?;
                Val::Scalar(self.rt_call(RtFn::CharAtByte, &[p, n, i]).expect("a char"))
            }
            // The bits of the 16-bit float a decimal number is nearest to
            // (`text.fromstr.1`).
            StrOp::HalfBits => {
                let (p, n) = self.text(&args[0])?;
                let bf16 = self.value(&args[1])?;
                let bits = self
                    .rt_call(RtFn::HalfBits, &[p, n, bf16])
                    .expect("its bits");
                Val::Scalar(self.c.ir.resize(bits, self.c.ir.i16, false))
            }
            // The bits of the float a decimal number is nearest to (`text.fromstr.1`).
            StrOp::FloatBits => {
                let (p, n) = self.text(&args[0])?;
                let f32 = self.value(&args[1])?;
                Val::Scalar(
                    self.rt_call(RtFn::FloatBits, &[p, n, f32])
                        .expect("its bits"),
                )
            }
            // Whether two texts are the same text: where they are, and how long
            // (`text.pos.1`).
            StrOp::SameText => {
                let (p, n) = self.text(&args[0])?;
                let (q, m) = self.text(&args[1])?;
                let ir = &self.c.ir;
                let at = ir.icmp(ffi::int::EQ, p, q);
                let len = ir.icmp(ffi::int::EQ, n, m);
                Val::Scalar(self.boolean(ir.and(at, len)))
            }
            // The text between two byte offsets (`text.pos.1`).
            StrOp::BytesBetween => {
                let (p, n) = self.text(&args[0])?;
                let (a, b) = (self.value(&args[1])?, self.value(&args[2])?);
                let ok = self
                    .rt_call(RtFn::IsBetween, &[p, n, a, b])
                    .expect("whether");
                let ok = self.truth(ok);
                self.check(ok, TrapClass::IndexOutOfBounds, range)?;
                let ir = &self.c.ir;
                let len = ir.sub(b, a);
                let start = ir.index(p, a);
                Val::Mem(self.wide(start, len))
            }
            StrOp::Eq | StrOp::Cmp => {
                let (p, n) = self.text(&args[0])?;
                let (q, m) = self.text(&args[1])?;
                let c = self
                    .rt_call(RtFn::StrCmp, &[p, n, q, m])
                    .expect("an ordering");
                let ir = &self.c.ir;
                let zero = ir.zero(ir.type_of(c));
                match op {
                    StrOp::Cmp => {
                        // `Ordering`'s variants are `Less`, `Equal` and `Greater`, in order.
                        let l = self.layout(&d.ty)?;
                        let Shape::Enum {
                            tag: Tag::Direct { offset, ty },
                            ..
                        } = &l.shape
                        else {
                            return unsupported(name);
                        };
                        let ir = &self.c.ir;
                        let t = scalar_type(ir, *ty);
                        let less = ir.icmp(ffi::int::SLT, c, zero);
                        let more = ir.icmp(ffi::int::SGT, c, zero);
                        let v = ir.select(
                            less,
                            ir.const_int(t, 0),
                            ir.select(more, ir.const_int(t, 2), ir.const_int(t, 1)),
                        );
                        let a = self.addr_of(d)?;
                        ir.store(v, ir.offset(a, u64::from(*offset)), 1);
                        Val::Unit
                    }
                    _ => Val::Scalar(self.compare(ffi::int::EQ, c, zero)),
                }
            }
            StrOp::QuotedText | StrOp::UpperText | StrOp::LowerText | StrOp::Trim => {
                let (p, n) = self.text(&args[0])?;
                let zero = self.c.ir.i64(0);
                let code = match op {
                    StrOp::QuotedText => 103,
                    StrOp::UpperText => 104,
                    StrOp::LowerText => 105,
                    _ => 106,
                };
                Val::Mem(self.host_text(code, zero, zero, p, n))
            }
            // Its bytes (`text.bytes.1`): the same address and length, as a slice.
            StrOp::AsBytes => {
                let (p, n) = self.text(&args[0])?;
                Val::Mem(self.wide(p, n))
            }
            // The first `len` bytes, which are UTF-8, as text (`text.string.inline.1`).
            StrOp::View => {
                let Val::Mem(w) = self.operand(&args[0])? else {
                    return unsupported(name);
                };
                let p = self.load_word(w, 0);
                let n = self.value(&args[1])?;
                Val::Mem(self.wide(p, n))
            }
        })
    }

    /// Checks that `ty` is laid out as an `Option<char>` whose `None` is the first value
    /// past the last character (its niche), as the built-ins that give one write it.
    fn char_option(&mut self, ty: &Ty, name: &str) -> Result<(), String> {
        let l = self.layout(ty)?;
        let Shape::Enum {
            tag: Tag::Niche { niche, .. },
            ..
        } = &l.shape
        else {
            return unsupported(name);
        };
        if niche.first != 0x11_0000 || niche.offset != 0 {
            return unsupported(name);
        }
        Ok(())
    }

    /// A built-in of `char`.
    fn char_intrinsic(
        &mut self,
        op: CharOp,
        args: &[Operand],
        d: &PlaceRef,
    ) -> Result<Val, String> {
        let name = op.name();
        Ok(match op {
            CharOp::IsAlphabetic
            | CharOp::IsNumeric
            | CharOp::IsWhitespace
            | CharOp::IsUppercase
            | CharOp::IsLowercase => {
                let which = match op {
                    CharOp::IsAlphabetic => 0,
                    CharOp::IsNumeric => 1,
                    CharOp::IsWhitespace => 2,
                    CharOp::IsUppercase => 3,
                    _ => 4,
                };
                let c = self.value(&args[0])?;
                let w = self.c.ir.i32(which);
                Val::Scalar(self.rt_call(RtFn::CharIs, &[w, c]).expect("whether"))
            }
            // The `char` with this code, if there is one: an `Option<char>`, whose `None` is
            // the first value past the last character (its niche).
            CharOp::FromCode => {
                self.char_option(&d.ty, name)?;
                let c = self.value(&args[0])?;
                let ir = &self.c.ir;
                let below = ir.icmp(ffi::int::ULT, c, ir.i64(0xD800));
                let past = ir.icmp(ffi::int::UGE, c, ir.i64(0xE000));
                let within = ir.icmp(ffi::int::ULT, c, ir.i64(0x11_0000));
                let ok = ir.or(below, ir.and(past, within));
                let code = ir.trunc(c, ir.i32);
                Val::Scalar(ir.select(ok, code, ir.i32(0x11_0000)))
            }
            CharOp::Code => {
                let c = self.value(&args[0])?;
                Val::Scalar(self.c.ir.zext(c, self.c.ir.i64))
            }
            CharOp::LenUtf8 => {
                let c = self.value(&args[0])?;
                let ir = &self.c.ir;
                let mut n = ir.i64(1);
                for (limit, bytes) in [(0x80, 2), (0x800, 3), (0x1_0000, 4)] {
                    let past = ir.icmp(ffi::int::UGE, c, ir.i32(limit));
                    n = ir.select(past, ir.i64(bytes), n);
                }
                Val::Scalar(n)
            }
        })
    }

    /// What `Display` writes for a number, a `bool` or a `char` (`text.display.1`), a `char`
    /// quoted, or a float with fixed digits (`expr.fmt.spec.3`): made in the host.
    fn display_text(&mut self, of: Prim, op: TextOp, args: &[Operand]) -> Result<Val, String> {
        let name = op.name();
        let ty = self.operand_ty(&args[0])?;
        // The impl's own type: a refined number's is its base (`Small` is an `int`).
        let inner = of.ty();
        let x = match self.operand(&args[0])? {
            Val::Scalar(p) if matches!(ty, Ty::Ref(..)) => {
                let at = PlaceRef::at(self.as_ptr(p), inner.clone());
                match self.read(&at)? {
                    Val::Scalar(v) => v,
                    _ => return unsupported(name),
                }
            }
            Val::Scalar(v) => v,
            _ => return unsupported(name),
        };
        let code = match (&inner, op) {
            (Ty::Char, TextOp::Quoted) => 102,
            (Ty::Bool, _) => 100,
            (Ty::Char, _) => 101,
            (Ty::Num(Num::F32), TextOp::Fixed) => 107,
            (Ty::Num(Num::F64), TextOp::Fixed) => 108,
            (Ty::Num(Num::F32), TextOp::Exp) => 109,
            (Ty::Num(Num::F64), TextOp::Exp) => 110,
            (Ty::Num(Num::F16), TextOp::Fixed) => 111,
            (Ty::Num(Num::Bf16), TextOp::Fixed) => 112,
            (Ty::Num(Num::F16), TextOp::Exp) => 113,
            (Ty::Num(Num::Bf16), TextOp::Exp) => 114,
            (t, _) => self.num_code(t).ok_or("text of something not a number")?,
        };
        let (lo, mut hi) = self.number_words(x);
        // A float's fixed digits travel where a wide number's high word would; for its
        // exponent form, `(digits + 1) * 2 + upper`.
        if op == TextOp::Fixed {
            hi = self.value(&args[1])?;
        } else if op == TextOp::Exp {
            let digits = self.value(&args[1])?;
            let upper = self.value(&args[2])?;
            let ir = &self.c.ir;
            let d = ir.shl(ir.add(digits, ir.i64(1)), ir.i64(1));
            hi = ir.or(d, ir.zext(upper, ir.i64));
        }
        let (null, zero) = (self.c.ir.null(), self.c.ir.i64(0));
        Ok(Val::Mem(self.host_text(code, lo, hi, null, zero)))
    }
}
