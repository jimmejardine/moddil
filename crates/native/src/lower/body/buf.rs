//! `Buf`'s built-in functions, and its storage: made, grown and freed.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use cranelift_module::Module;
use moddil_mir::{Operand, TrapClass};
use moddil_rt::RtFn;
use moddil_sema::Ty;
use moddil_syntax::TextRange;

use super::{Lower, PlaceRef, Val};
use crate::layout::{Layout, Shape};

impl<M: Module> Lower<'_, '_, '_, M> {
    /// New storage of `size` bytes aligned to `align`, for a `Buf`: from the allocator in scope
    /// (`alloc.make.1`).
    fn heap_alloc(&mut self, size: ir::Value, align: ir::Value) -> Result<ir::Value, String> {
        if self.c.uses_alloc {
            let p = self.prelude_call("__heap_alloc", &[size, align])?;
            return p.ok_or_else(|| "`__heap_alloc` without a result".to_string());
        }
        Ok(self.rt_call(self.c.rt.func(RtFn::Alloc), &[size, align]))
    }

    /// Frees a `Buf`'s storage, to the allocator it came from (`alloc.keep.1`).
    pub(super) fn heap_free(
        &mut self,
        p: ir::Value,
        size: ir::Value,
        align: ir::Value,
    ) -> Result<(), String> {
        if self.c.uses_alloc {
            self.prelude_call("__heap_free", &[p, size, align])?;
            return Ok(());
        }
        let f = self
            .c
            .module
            .declare_func_in_func(self.c.rt.func(RtFn::Free), self.b.func);
        self.b.ins().call(f, &[p, size, align]);
        Ok(())
    }

    /// A `Buf`'s storage grown or shrunk, by the allocator it came from (`alloc.keep.1`).
    fn heap_realloc(
        &mut self,
        p: ir::Value,
        old: ir::Value,
        new: ir::Value,
        align: ir::Value,
    ) -> Result<ir::Value, String> {
        if self.c.uses_alloc {
            let q = self.prelude_call("__heap_realloc", &[p, old, new, align])?;
            return q.ok_or_else(|| "`__heap_realloc` without a result".to_string());
        }
        Ok(self.rt_call(self.c.rt.func(RtFn::Realloc), &[p, old, new, align]))
    }

    /// A `Buf`'s built-in function (`text.string.inline.1`'s storage): its address, length and
    /// capacity, from a borrow of it.
    pub(super) fn buf(
        &mut self,
        name: &str,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
        range: TextRange,
    ) -> Result<(), String> {
        let flags = ir::MemFlagsData::trusted();
        let elem = targs.first().cloned().ok_or("a `Buf` without its type")?;
        if matches!(elem, Ty::Dyn(..)) && !matches!(name, "len" | "as_slice" | "as_mut_slice") {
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
        if name == "with_capacity" || name == "from_array" {
            let a = self.addr_of(d)?;
            let (n, len, src) = if name == "with_capacity" {
                let n = self.value(&args[0])?;
                let zero = self.b.ins().iconst(types::I64, 0);
                let neg = self.b.ins().icmp(IntCC::SignedLessThan, n, zero);
                let n = self.b.ins().select(neg, zero, n);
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
            let p = self.heap_alloc(bytes, al)?;
            if let Some(Val::Mem(src)) = src {
                let f = self
                    .c
                    .module
                    .declare_func_in_func(self.c.rt.func(RtFn::Memmove), self.b.func);
                self.b.ins().call(f, &[p, src, bytes]);
            }
            self.b.ins().store(flags, p, a, 0);
            self.store_len(len, a, w);
            self.store_len(n, a, 2 * w);
            return Ok(());
        }
        // The buffer, given up, holds exactly its array's elements (`repeat_array`): they move
        // into the array, and its storage is freed.
        if name == "into_array" {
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
            let f = self
                .c
                .module
                .declare_func_in_func(self.c.rt.func(RtFn::Memmove), self.b.func);
            self.b.ins().call(f, &[a, p, bytes]);
            let size = self.b.ins().imul_imm_s(cap, i64::from(stride));
            let al = self.b.ins().iconst(types::I64, i64::from(align));
            self.heap_free(p, size, al)?;
            return Ok(());
        }
        // The others take the `Buf` by borrow.
        let Val::Scalar(b) = self.operand(&args[0])? else {
            return Err("a `Buf` not by borrow".to_string());
        };
        let p = self.load_word(b, 0);
        let n = self.load_len(b, w);
        let cap = self.load_len(b, 2 * w);
        let out = match name {
            "len" => Val::Scalar(n),
            "capacity" => Val::Scalar(cap),
            "as_slice" | "as_mut_slice" => {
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
            "set_capacity" => {
                let c = self.value(&args[1])?;
                let small = self.b.ins().icmp(IntCC::SignedLessThan, c, n);
                let c = self.b.ins().select(small, n, c);
                let s = stride_v(self);
                let old = self.b.ins().imul(cap, s);
                let new = self.b.ins().imul(c, s);
                let al = self.b.ins().iconst(types::I64, i64::from(align));
                let q = self.heap_realloc(p, old, new, al)?;
                self.b.ins().store(flags, q, b, 0);
                self.store_len(c, b, 2 * w);
                Val::Unit
            }
            "push" | "insert" => {
                let room = self.b.ins().icmp(IntCC::SignedLessThan, n, cap);
                self.check(room, TrapClass::CapacityExceeded, range)?;
                let (i, x) = if name == "push" {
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
                    let f = self
                        .c
                        .module
                        .declare_func_in_func(self.c.rt.func(RtFn::Memmove), self.b.func);
                    self.b.ins().call(f, &[to, from, bytes]);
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
            "pop" => {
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
            "remove" => {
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
                let f = self
                    .c
                    .module
                    .declare_func_in_func(self.c.rt.func(RtFn::Memmove), self.b.func);
                self.b.ins().call(f, &[at, from, bytes]);
                let n1 = self.b.ins().iadd_imm_s(n, -1);
                self.store_len(n1, b, w);
                return Ok(());
            }
            "swap" => {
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
                let f = self
                    .c
                    .module
                    .declare_func_in_func(self.c.rt.func(RtFn::Memmove), self.b.func);
                let sz = stride_v(self);
                self.b.ins().call(f, &[x, y, sz]);
                self.copy(y, tmp, stride);
                Val::Unit
            }
            _ => return Err(format!("`Buf::{name}`")),
        };
        self.write(d, out)
    }
}
