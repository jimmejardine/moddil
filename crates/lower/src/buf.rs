//! `Buf`'s built-in functions.

use moddil_layout::{Shape, wide};
use moddil_mir::CompileError;
use moddil_mir::{BufOp, Operand, TrapClass};
use moddil_sema::Ty;
use moddil_syntax::TextRange;

use crate::{Assigns, Cmp, Drops, Emit, Heap, Operands, PlaceRef, Places, Val};

/// How many elements array type `ty` has.
fn array_len(ty: &Ty) -> Result<i64, CompileError> {
    match ty {
        Ty::Array(_, k) => match **k {
            Ty::Len(k) => Ok(k),
            _ => Err(CompileError::unsupported("an array of unknown length")),
        },
        t => Err(CompileError::unsupported(format!(
            "a `{t}` that is not an array"
        ))),
    }
}

/// What a `Buf`'s storage holds: elements `stride` bytes apart, aligned to `align`.
#[derive(Clone, Copy)]
struct Elem {
    stride: u32,
    align: u32,
}

impl Elem {
    /// The address of element `i` of the storage at `p`.
    fn at<'a, 'db: 'a, E: Emit<'a, 'db>>(self, lw: &mut E, p: E::V, i: E::V) -> E::V {
        let off = self.bytes(lw, i);
        lw.index_any(p, off)
    }

    /// How many bytes `n` elements are.
    fn bytes<'a, 'db: 'a, E: Emit<'a, 'db>>(self, lw: &mut E, n: E::V) -> E::V {
        lw.mul_int(n, i64::from(self.stride))
    }

    /// `n`, or as many elements as their bytes can be counted: the allocator has no room for
    /// more.
    fn countable<'a, 'db: 'a, E: Emit<'a, 'db>>(self, lw: &mut E, n: E::V) -> E::V {
        let most = lw.int(i64::MAX / i64::from(self.stride).max(1));
        let over = lw.cmp(Cmp::Slt, most, n);
        lw.pick(over, most, n)
    }
}

/// Makes a new `Buf` in `d`, with room for `n` elements and `len` of them, copied from `from`.
fn new_buf<'a, 'db: 'a, E: Emit<'a, 'db>>(
    lw: &mut E,
    elem: Elem,
    n: E::V,
    len: E::V,
    from: Option<E::V>,
    d: &PlaceRef<E>,
) -> Result<(), CompileError> {
    let a = lw.addr_of(d)?;
    let w = lw.wb();
    let bytes = elem.bytes(lw, n);
    let align = lw.int(i64::from(elem.align));
    let p = lw
        .heap(Heap::Alloc, &[bytes, align])?
        .ok_or("new storage without an address")?;
    if let Some(from) = from {
        lw.memmove(p, from, bytes);
    }
    lw.store_word(p, a, 0);
    lw.store_word(len, a, w);
    lw.store_word(n, a, 2 * w);
    Ok(())
}

/// `Buf`s.
pub trait Bufs<'a, 'db: 'a>: Emit<'a, 'db> {
    /// A `Buf`'s built-in function (`text.string.inline.1`'s storage). Its words are its
    /// storage's address, its length and its capacity, and a `Buf<dyn Trait>`'s vtable.
    fn buf(
        &mut self,
        op: BufOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef<Self>,
        range: TextRange,
    ) -> Result<(), CompileError> {
        let name = op.name();
        let ty = targs.first().cloned().ok_or("a `Buf` without its type")?;
        let dynamic = matches!(ty, Ty::Dyn(..));
        if dynamic
            && !matches!(
                op,
                BufOp::Len | BufOp::AsSlice | BufOp::AsMutSlice | BufOp::Free
            )
        {
            return Err(CompileError::unsupported(format!("`Buf<{ty}>::{name}`")));
        }
        let elem = if dynamic {
            Elem {
                stride: 0,
                align: 8,
            }
        } else {
            let l = self.layout(&ty)?;
            Elem {
                stride: l.stride(),
                align: l.align,
            }
        };
        let w = self.wb();
        match op {
            BufOp::WithCapacity => {
                let n = self.value(&args[0])?;
                let zero = self.int(0);
                let neg = self.cmp(Cmp::Slt, n, zero);
                let n = self.pick(neg, zero, n);
                let n = elem.countable(self, n);
                return new_buf(self, elem, n, zero, None, d);
            }
            BufOp::FromArray => {
                let k = array_len(&self.operand_ty(&args[0])?)?;
                let n = self.int(k);
                let Val::Mem(src) = self.operand(&args[0])? else {
                    return new_buf(self, elem, n, n, None, d);
                };
                return new_buf(self, elem, n, n, Some(src), d);
            }
            // One whose storage is not made yet: no address, and no room.
            BufOp::Unmade => {
                let a = self.addr_of(d)?;
                let zero = self.int(0);
                for k in 0..3 {
                    self.store_word(zero, a, k * w);
                }
                return Ok(());
            }
            // The buffer, given up, holds exactly its array's elements (`repeat_array`): they
            // move into the array, and its storage is freed.
            BufOp::IntoArray => {
                let k = array_len(&d.ty)?;
                let Val::Mem(src) = self.operand(&args[0])? else {
                    return Err(CompileError::unsupported("a `Buf` not in memory"));
                };
                let p = self.load_word(src, 0);
                let cap = self.load_len(src, 2 * w);
                let a = self.addr_of(d)?;
                let bytes = self.int(k * i64::from(elem.stride));
                self.memmove(a, p, bytes);
                let size = elem.bytes(self, cap);
                let align = self.int(i64::from(elem.align));
                self.heap(Heap::Free, &[p, size, align])?;
                return Ok(());
            }
            _ => {}
        }
        // The others take the `Buf` by borrow.
        let Val::Scalar(b) = self.operand(&args[0])? else {
            return Err(CompileError::unsupported("a `Buf` not by borrow"));
        };
        let b = self.as_ptr(b);
        let p = self.load_word(b, 0);
        let n = self.load_len(b, w);
        let cap = self.load_len(b, 2 * w);
        let out = match op {
            BufOp::Len => Val::Scalar(n),
            BufOp::Capacity => Val::Scalar(cap),
            // A `[dyn Trait]`: its vtable too.
            BufOp::AsSlice | BufOp::AsMutSlice if dynamic => {
                let s = self.scratch(3 * w);
                let vt = self.load_word(b, 3 * w);
                self.store_word(p, s, 0);
                self.store_word(n, s, w);
                self.store_word(vt, s, 2 * w);
                Val::Mem(s)
            }
            BufOp::AsSlice | BufOp::AsMutSlice => Val::Mem(self.wide(p, n)),
            // Its storage, back to where it came from: drop glue's last step. A
            // `Buf<dyn Trait>`'s is as large and as aligned as its vtable says.
            BufOp::Free if dynamic => {
                let vt = self.load_word(b, 3 * w);
                self.free_dyn(p, vt, Some(cap))?;
                Val::Unit
            }
            BufOp::Free => {
                let bytes = elem.bytes(self, cap);
                let align = self.int(i64::from(elem.align));
                self.heap(Heap::Free, &[p, bytes, align])?;
                Val::Unit
            }
            // What is past its old length holds nothing, and is not touched.
            BufOp::SetLen => {
                let n = self.value(&args[1])?;
                self.store_word(n, b, w);
                Val::Unit
            }
            BufOp::SetCapacity | BufOp::TrySetCapacity => {
                let c = self.value(&args[1])?;
                let small = self.cmp(Cmp::Slt, c, n);
                let c = self.pick(small, n, c);
                let c = elem.countable(self, c);
                let old = elem.bytes(self, cap);
                let new = elem.bytes(self, c);
                let align = self.int(i64::from(elem.align));
                let how = if op == BufOp::SetCapacity {
                    Heap::Realloc
                } else {
                    Heap::TryRealloc
                };
                let q = self
                    .heap(how, &[p, old, new, align])?
                    .ok_or("new storage without an address")?;
                if op == BufOp::SetCapacity {
                    self.store_word(q, b, 0);
                    self.store_word(c, b, 2 * w);
                    Val::Unit
                } else {
                    // The buffer is left as it is where there is no room.
                    let q = self.as_ptr(q);
                    let null = self.null();
                    let made = self.cmp(Cmp::Ne, q, null);
                    let q = self.pick(made, q, p);
                    let c = self.pick(made, c, cap);
                    self.store_word(q, b, 0);
                    self.store_word(c, b, 2 * w);
                    Val::Scalar(self.boolean(made))
                }
            }
            BufOp::Push | BufOp::Insert => {
                let room = self.cmp(Cmp::Slt, n, cap);
                self.check(room, TrapClass::CapacityExceeded, range);
                let (i, x) = if op == BufOp::Push {
                    (n, &args[1])
                } else {
                    let i = self.value(&args[1])?;
                    let ok = self.cmp(Cmp::Ule, i, n);
                    self.check(ok, TrapClass::IndexOutOfBounds, range);
                    // Those from `i` on, one along.
                    let from = elem.at(self, p, i);
                    let to = self.offset(from, elem.stride);
                    let k = self.sub(n, i);
                    let bytes = elem.bytes(self, k);
                    self.memmove(to, from, bytes);
                    (i, &args[2])
                };
                let at = elem.at(self, p, i);
                let v = self.operand(x)?;
                self.write(&PlaceRef::at(at, ty), v)?;
                let n1 = self.add_int(n, 1);
                self.store_word(n1, b, w);
                Val::Unit
            }
            // The slice's elements' bytes, after the buffer's: one copy.
            BufOp::ExtendFromSlice => {
                let Val::Mem(items) = self.operand(&args[1])? else {
                    return Err(CompileError::internal("a slice without its length"));
                };
                let from = self.load_word(items, self.wide_at(wide::DATA));
                let k = self.load_len(items, self.wide_at(wide::META));
                let room = self.sub(cap, n);
                let fits = self.cmp(Cmp::Sle, k, room);
                self.check(fits, TrapClass::CapacityExceeded, range);
                let to = elem.at(self, p, n);
                let bytes = elem.bytes(self, k);
                self.memmove(to, from, bytes);
                let n1 = self.add(n, k);
                self.store_word(n1, b, w);
                Val::Unit
            }
            // The value, written `k` times after the buffer's elements.
            BufOp::ExtendRepeat => {
                let k = self.value(&args[2])?;
                let zero = self.int(0);
                let none = self.cmp(Cmp::Slt, k, zero);
                let k = self.pick(none, zero, k);
                let room = self.sub(cap, n);
                let fits = self.cmp(Cmp::Sle, k, room);
                self.check(fits, TrapClass::CapacityExceeded, range);
                let v = self.operand(&args[1])?;
                // (Elements without a size are there once counted, however many.)
                if elem.stride > 0 {
                    let first = elem.at(self, p, n);
                    self.each(k, |lw, i| {
                        let at = elem.at(lw, first, i);
                        lw.write(&PlaceRef::at(at, ty), v)
                    })?;
                }
                let end = self.add(n, k);
                self.store_word(end, b, w);
                Val::Unit
            }
            // An `Option<T>`: `None`, or `Some` of the last element, moved out.
            BufOp::Pop => {
                let l = self.layout(&d.ty)?;
                let Shape::Enum { tag, variants } = &l.shape else {
                    return Err(CompileError::unsupported(format!(
                        "`pop` into a `{}`",
                        d.ty
                    )));
                };
                let a = self.addr_of(d)?;
                let (none, some, join) = (self.new_block(), self.new_block(), self.new_block());
                let empty = self.cmp_int(Cmp::Eq, n, 0);
                self.branch(empty, none, some);
                self.begin(none);
                self.set_variant(a, tag, 0);
                self.jump(join);
                self.begin(some);
                let last = self.add_int(n, -1);
                let at = elem.at(self, p, last);
                let to = self.offset(a, variants[1][0].0);
                self.copy(to, at, elem.stride);
                self.set_variant(a, tag, 1);
                self.store_word(last, b, w);
                self.jump(join);
                self.begin(join);
                return Ok(());
            }
            BufOp::Remove => {
                let i = self.value(&args[1])?;
                let ok = self.cmp(Cmp::Ult, i, n);
                self.check(ok, TrapClass::IndexOutOfBounds, range);
                let at = elem.at(self, p, i);
                let v = self.take_at(at, &ty)?;
                self.write(d, v)?;
                // Those after it, one back.
                let from = self.offset(at, elem.stride);
                let n1 = self.add_int(n, -1);
                let k = self.sub(n1, i);
                let bytes = elem.bytes(self, k);
                self.memmove(at, from, bytes);
                self.store_word(n1, b, w);
                return Ok(());
            }
            BufOp::Swap => {
                let i = self.value(&args[1])?;
                let j = self.value(&args[2])?;
                for k in [i, j] {
                    let ok = self.cmp(Cmp::Ult, k, n);
                    self.check(ok, TrapClass::IndexOutOfBounds, range);
                }
                let x = elem.at(self, p, i);
                let y = elem.at(self, p, j);
                let l = self.layout(&ty)?;
                let tmp = self.slot(&l);
                self.copy(tmp, x, elem.stride);
                self.copy(x, y, elem.stride);
                self.copy(y, tmp, elem.stride);
                Val::Unit
            }
            // Made or given up above.
            BufOp::WithCapacity | BufOp::FromArray | BufOp::IntoArray | BufOp::Unmade => {
                return Err(CompileError::unsupported(format!("`Buf::{name}`")));
            }
        };
        self.write(d, out)
    }
}

impl<'a, 'db: 'a, E: Emit<'a, 'db>> Bufs<'a, 'db> for E {}
