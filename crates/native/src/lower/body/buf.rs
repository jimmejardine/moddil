//! `Buf`'s built-in functions, and its storage: made, grown and freed.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use moddil_mir::{BufOp, Helper, Operand, TrapClass};
use moddil_rt::RtFn;
use moddil_sema::Ty;
use moddil_syntax::TextRange;

use super::{Lower, PlaceRef, Val};
use crate::backend::Target;
use moddil_layout::{Layout, Shape, wide};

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

impl<M: Target> Lower<'_, '_, '_, M> {
    /// A `Buf`'s storage made (`args`: its size and alignment), grown or shrunk (the storage,
    /// its size, the new size and its alignment) or freed (the storage, its size and
    /// alignment): new storage's address. New storage is the allocator in scope's
    /// (`alloc.make.1`), and storage is grown and freed by the allocator it came from
    /// (`alloc.keep.1`): through the prelude's `__heap_*` if the program installs an
    /// allocator, by the runtime if not.
    pub(super) fn heap(
        &mut self,
        op: Heap,
        args: &[ir::Value],
    ) -> Result<Option<ir::Value>, String> {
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

    /// A `Buf`'s built-in function (`text.string.inline.1`'s storage): its address, length and
    /// capacity, from a borrow of it.
    pub(super) fn buf(
        &mut self,
        op: BufOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
        range: TextRange,
    ) -> Result<(), String> {
        let flags = ir::MemFlagsData::trusted();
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
        let stride_v = |lw: &mut Self| lw.b.ins().iconst(types::I64, i64::from(stride));
        let elem_at = |lw: &mut Self, p: ir::Value, i: ir::Value| {
            let off = lw.b.ins().imul_imm_s(i, i64::from(stride));
            let off = lw.word_of(off);
            lw.b.ins().iadd(p, off)
        };
        // Its words: the address, the length and the capacity (`int`s, kept as words).
        let w = self.wb();
        // The new `Buf` itself, for the two that make one.
        if matches!(op, BufOp::WithCapacity | BufOp::FromArray) {
            let a = self.addr_of(d)?;
            let (n, len, src) = if op == BufOp::WithCapacity {
                let n = self.value(&args[0])?;
                let zero = self.b.ins().iconst(types::I64, 0);
                let neg = self.b.ins().icmp(IntCC::SignedLessThan, n, zero);
                let n = self.b.ins().select(neg, zero, n);
                // No more than its bytes can be counted: the allocator has no such room.
                let most = self
                    .b
                    .ins()
                    .iconst(types::I64, i64::MAX / i64::from(stride).max(1));
                let n = self.b.ins().smin(n, most);
                (n, zero, None)
            } else {
                let Ty::Array(_, k) = self.operand_ty(&args[0])? else {
                    return Err("`from_array` of a value that is not an array".to_string());
                };
                let Ty::Len(k) = *k else {
                    return Err("an array of unknown length".to_string());
                };
                let n = self.b.ins().iconst(types::I64, k);
                (n, n, Some(self.operand(&args[0])?))
            };
            let bytes = self.b.ins().imul_imm_s(n, i64::from(stride));
            let al = self.b.ins().iconst(types::I64, i64::from(align));
            let p = self
                .heap(Heap::Alloc, &[bytes, al])?
                .ok_or("new storage without an address")?;
            if let Some(Val::Mem(src)) = src {
                self.rt_call(RtFn::Memmove, &[p, src, bytes]);
            }
            self.b.ins().store(flags, p, a, 0);
            self.store_len(len, a, w);
            self.store_len(n, a, 2 * w);
            return Ok(());
        }
        // One whose storage is not made yet: no address, and no room.
        if op == BufOp::Unmade {
            let a = self.addr_of(d)?;
            let zero = self.b.ins().iconst(types::I64, 0);
            self.store_len(zero, a, 0);
            self.store_len(zero, a, w);
            self.store_len(zero, a, 2 * w);
            return Ok(());
        }
        // The buffer, given up, holds exactly its array's elements (`repeat_array`): they move
        // into the array, and its storage is freed.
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
            let cap = self.load_len(src, 2 * w);
            let a = self.addr_of(d)?;
            let bytes = self.b.ins().iconst(types::I64, k * i64::from(stride));
            self.rt_call(RtFn::Memmove, &[a, p, bytes]);
            let size = self.b.ins().imul_imm_s(cap, i64::from(stride));
            let al = self.b.ins().iconst(types::I64, i64::from(align));
            self.heap(Heap::Free, &[p, size, al])?;
            return Ok(());
        }
        // The others take the `Buf` by borrow.
        let Val::Scalar(b) = self.operand(&args[0])? else {
            return Err("a `Buf` not by borrow".to_string());
        };
        let p = self.load_word(b, 0);
        let n = self.load_len(b, w);
        let cap = self.load_len(b, 2 * w);
        let out = match op {
            BufOp::Len => Val::Scalar(n),
            BufOp::Capacity => Val::Scalar(cap),
            BufOp::AsSlice | BufOp::AsMutSlice => {
                let wide = self.wide(p, n);
                if let Ty::Dyn(..) = elem {
                    // A `[dyn Trait]`: its vtable too.
                    let l = Layout {
                        size: 3 * w,
                        align: w,
                        shape: Shape::Wide,
                        niche: None,
                    };
                    let w3 = self.slot(&l);
                    self.copy(w3, wide, 2 * w);
                    let vt = self.load_word(b, 3 * w);
                    self.b.ins().store(flags, vt, w3, 2 * w as i32);
                    Val::Mem(w3)
                } else {
                    Val::Mem(wide)
                }
            }
            // Its storage, back to where it came from: drop glue's last step. A
            // `Buf<dyn Trait>`'s is as large and as aligned as its vtable says.
            BufOp::Free => {
                if let Ty::Dyn(..) = elem {
                    let vt = self.load_word(b, 3 * w);
                    self.free_dyn(p, vt, Some(cap))?;
                } else {
                    let bytes = self.b.ins().imul_imm_s(cap, i64::from(stride));
                    let al = self.b.ins().iconst(types::I64, i64::from(align));
                    self.heap(Heap::Free, &[p, bytes, al])?;
                }
                Val::Unit
            }
            BufOp::SetCapacity => {
                let c = self.value(&args[1])?;
                let small = self.b.ins().icmp(IntCC::SignedLessThan, c, n);
                let c = self.b.ins().select(small, n, c);
                // No more than its bytes can be counted: the allocator has no such room.
                let most = self
                    .b
                    .ins()
                    .iconst(types::I64, i64::MAX / i64::from(stride).max(1));
                let c = self.b.ins().smin(c, most);
                let s = stride_v(self);
                let old = self.b.ins().imul(cap, s);
                let new = self.b.ins().imul(c, s);
                let al = self.b.ins().iconst(types::I64, i64::from(align));
                let q = self
                    .heap(Heap::Realloc, &[p, old, new, al])?
                    .ok_or("new storage without an address")?;
                self.b.ins().store(flags, q, b, 0);
                self.store_len(c, b, 2 * w);
                Val::Unit
            }
            // As `set_capacity`, but the buffer is left as it is where there is no room.
            BufOp::TrySetCapacity => {
                let c = self.value(&args[1])?;
                let small = self.b.ins().icmp(IntCC::SignedLessThan, c, n);
                let c = self.b.ins().select(small, n, c);
                // No more than its bytes can be counted: the allocator has no such room.
                let most = self
                    .b
                    .ins()
                    .iconst(types::I64, i64::MAX / i64::from(stride).max(1));
                let c = self.b.ins().smin(c, most);
                let s = stride_v(self);
                let old = self.b.ins().imul(cap, s);
                let new = self.b.ins().imul(c, s);
                let al = self.b.ins().iconst(types::I64, i64::from(align));
                let q = self
                    .heap(Heap::TryRealloc, &[p, old, new, al])?
                    .ok_or("new storage without an address")?;
                let made = self.b.ins().icmp_imm_s(IntCC::NotEqual, q, 0);
                let q = self.b.ins().select(made, q, p);
                let c = self.b.ins().select(made, c, cap);
                self.b.ins().store(flags, q, b, 0);
                self.store_len(c, b, 2 * w);
                Val::Scalar(made)
            }
            BufOp::Push | BufOp::Insert => {
                let room = self.b.ins().icmp(IntCC::SignedLessThan, n, cap);
                self.check(room, TrapClass::CapacityExceeded, range)?;
                let (i, x) = if op == BufOp::Push {
                    (n, &args[1])
                } else {
                    let i = self.value(&args[1])?;
                    let ok = self.b.ins().icmp(IntCC::UnsignedLessThanOrEqual, i, n);
                    self.check(ok, TrapClass::IndexOutOfBounds, range)?;
                    // Those from `i` on, one along.
                    let from = elem_at(self, p, i);
                    let to = self.b.ins().iadd_imm_s(from, i64::from(stride));
                    let k = self.b.ins().isub(n, i);
                    let bytes = self.b.ins().imul_imm_s(k, i64::from(stride));
                    self.rt_call(RtFn::Memmove, &[to, from, bytes]);
                    (i, &args[2])
                };
                let at = elem_at(self, p, i);
                let v = self.operand(x)?;
                let place = PlaceRef::at(at, elem.clone());
                self.write(&place, v)?;
                let n1 = self.b.ins().iadd_imm_s(n, 1);
                self.store_len(n1, b, w);
                Val::Unit
            }
            // The slice's elements' bytes, after the buffer's: one copy.
            BufOp::ExtendFromSlice => {
                let Val::Mem(items) = self.operand(&args[1])? else {
                    return Err("a slice without its length".to_string());
                };
                let from = self.load_word(items, self.wide_at(wide::DATA));
                let k = self.load_len(items, self.wide_at(wide::META));
                let room = self.b.ins().isub(cap, n);
                let fits = self.b.ins().icmp(IntCC::SignedLessThanOrEqual, k, room);
                self.check(fits, TrapClass::CapacityExceeded, range)?;
                let to = elem_at(self, p, n);
                let bytes = self.b.ins().imul_imm_s(k, i64::from(stride));
                self.rt_call(RtFn::Memmove, &[to, from, bytes]);
                let n1 = self.b.ins().iadd(n, k);
                self.store_len(n1, b, w);
                Val::Unit
            }
            // The value, written `k` times after the buffer's elements.
            BufOp::ExtendRepeat => {
                let k = self.value(&args[2])?;
                let zero = self.b.ins().iconst(types::I64, 0);
                let none = self.b.ins().icmp(IntCC::SignedLessThan, k, zero);
                let k = self.b.ins().select(none, zero, k);
                let room = self.b.ins().isub(cap, n);
                let fits = self.b.ins().icmp(IntCC::SignedLessThanOrEqual, k, room);
                self.check(fits, TrapClass::CapacityExceeded, range)?;
                let v = self.operand(&args[1])?;
                let end = self.b.ins().iadd(n, k);
                let (head, body, done) = (
                    self.b.create_block(),
                    self.b.create_block(),
                    self.b.create_block(),
                );
                let i = self.b.append_block_param(head, types::I64);
                self.b.ins().jump(head, &[n.into()]);
                self.b.switch_to_block(head);
                let more = self.b.ins().icmp(IntCC::SignedLessThan, i, end);
                self.b.ins().brif(more, body, &[], done, &[]);
                self.b.switch_to_block(body);
                let at = elem_at(self, p, i);
                let place = PlaceRef::at(at, elem.clone());
                self.write(&place, v)?;
                let next = self.b.ins().iadd_imm_s(i, 1);
                self.b.ins().jump(head, &[next.into()]);
                self.b.switch_to_block(done);
                self.store_len(end, b, w);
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
                let empty = self.b.ins().icmp_imm_s(IntCC::Equal, n, 0);
                let none = self.b.create_block();
                let some = self.b.create_block();
                let join = self.b.create_block();
                self.b.ins().brif(empty, none, &[], some, &[]);
                self.b.switch_to_block(none);
                self.set_variant(a, &tag, 0);
                self.b.ins().jump(join, &[]);
                self.b.switch_to_block(some);
                let last = self.b.ins().iadd_imm_s(n, -1);
                let at = elem_at(self, p, last);
                let to = self.offset(a, payload);
                self.copy(to, at, stride);
                self.set_variant(a, &tag, 1);
                self.store_len(last, b, w);
                self.b.ins().jump(join, &[]);
                self.b.switch_to_block(join);
                return Ok(());
            }
            BufOp::Remove => {
                let i = self.value(&args[1])?;
                let ok = self.b.ins().icmp(IntCC::UnsignedLessThan, i, n);
                self.check(ok, TrapClass::IndexOutOfBounds, range)?;
                let at = elem_at(self, p, i);
                let v = self.take_at(at, &elem)?;
                self.write(d, v)?;
                // Those after it, one back.
                let from = self.b.ins().iadd_imm_s(at, i64::from(stride));
                let k = self.b.ins().isub(n, i);
                let k = self.b.ins().iadd_imm_s(k, -1);
                let bytes = self.b.ins().imul_imm_s(k, i64::from(stride));
                self.rt_call(RtFn::Memmove, &[at, from, bytes]);
                let n1 = self.b.ins().iadd_imm_s(n, -1);
                self.store_len(n1, b, w);
                return Ok(());
            }
            BufOp::Swap => {
                let i = self.value(&args[1])?;
                let j = self.value(&args[2])?;
                let ok = self.b.ins().icmp(IntCC::UnsignedLessThan, i, n);
                self.check(ok, TrapClass::IndexOutOfBounds, range)?;
                let ok = self.b.ins().icmp(IntCC::UnsignedLessThan, j, n);
                self.check(ok, TrapClass::IndexOutOfBounds, range)?;
                let x = elem_at(self, p, i);
                let y = elem_at(self, p, j);
                let e = self.layout(&elem)?;
                let tmp = self.slot(&e);
                self.copy(tmp, x, stride);
                let sz = stride_v(self);
                self.rt_call(RtFn::Memmove, &[x, y, sz]);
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
}
