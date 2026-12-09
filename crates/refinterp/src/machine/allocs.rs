//! The allocator in scope (`alloc.with.1`): `with Alloc = a` installs `a` among the handlers,
//! and a buffer made while one is installed asks it for its storage, and gives the storage back
//! to it when it is dropped or given up (`alloc.keep.1`), wherever that happens.
//!
//! Values are kept, not bytes: a buffer's elements stay in its value, and the allocator is
//! called so that what it is asked for and given back is what it counts: each element's size and
//! alignment, as native code lays the type out, where the running code knows the element type
//! (the `T` of `Buf<T>`, with its arguments), and `8` bytes aligned to `8` where it does not. Its
//! own calls run with the default allocator in scope (`alloc.self.1`): an entry of
//! [`Value::Moved`] among the handlers.

use std::collections::HashMap;

use moddil_syntax::TextRange;

use crate::Eval;
use crate::program::{Def, PRELUDE_MODULE};
use moddil_syntax::ast::{self, AstNode};

use crate::value::{Cap, Head, Value};

use super::Machine;

/// The bytes an allocator is asked for, for each element of a buffer whose element type the
/// running code does not know.
const ELEM: i64 = 8;

impl Machine<'_> {
    /// The key the prelude's `Alloc` is installed under.
    fn alloc_key(&self) -> String {
        match self.program.resolve(PRELUDE_MODULE, &["Alloc".to_string()]) {
            Some((Def::Item(k), _)) => k,
            _ => "Alloc".to_string(),
        }
    }

    /// The innermost allocator installed, unless it is the default.
    pub(super) fn alloc_top(&self) -> Option<Value> {
        let key = self.alloc_key();
        match self.handlers.iter().rev().find(|(k, _)| *k == key) {
            Some((_, Value::Moved)) | None => None,
            Some((_, v)) => Some(v.clone()),
        }
    }

    /// The prelude's allocator intrinsic `name` on `args`, if it is one.
    pub(super) fn alloc_intrinsic(&mut self, name: &str, args: &[Value]) -> Option<Value> {
        Some(match name {
            "__alloc_push" => {
                let key = self.alloc_key();
                self.handlers.push((key, args[0].clone()));
                Value::Unit
            }
            "__alloc_push_none" => {
                let key = self.alloc_key();
                self.handlers.push((key, Value::Moved));
                Value::Unit
            }
            "__alloc_pop" => {
                let key = self.alloc_key();
                if let Some(i) = self.handlers.iter().rposition(|(k, _)| *k == key) {
                    self.handlers.remove(i);
                }
                Value::Unit
            }
            "__alloc_top" => super::tasks::option(self.alloc_top()),
            // Each buffer's allocator is kept in its value, so no table of the ranges
            // allocators own is needed (`alloc.claim.1`): an address is in none.
            "__range_owner" => super::tasks::option(None),
            // The innermost logger (`obs.log.2`): `with Logger = h` put it among the handlers.
            "__logger_top" => {
                let key = match self
                    .program
                    .resolve(PRELUDE_MODULE, &["Logger".to_string()])
                {
                    Some((Def::Item(k), _)) => k,
                    _ => "Logger".to_string(),
                };
                super::tasks::option(
                    self.handlers
                        .iter()
                        .rev()
                        .find(|(k, _)| *k == key)
                        .map(|(_, v)| v.clone()),
                )
            }
            // The running `catch` arms' suppressed errors (`err.suppressed.1`): none asked of one
            // of them.
            "__suppressed_count" => {
                let of = match &args[0] {
                    Value::Ref(p, _) => Some(p),
                    _ => None,
                };
                let kept = of.is_some_and(|p| self.caught.iter().flatten().any(|k| k == p));
                let n = if kept {
                    0
                } else {
                    self.caught.last().map_or(0, Vec::len)
                };
                Value::Int(n as i64)
            }
            "__note_count" => {
                let kept = matches!(&args[0], Value::Ref(p, _)
                    if self.caught.iter().flatten().any(|k| k == p));
                let n = if kept {
                    0
                } else {
                    self.caught_notes.last().map_or(0, Vec::len)
                };
                Value::Int(n as i64)
            }
            "__note_at" => {
                let i = match &args[0] {
                    Value::Int(i) => *i as usize,
                    _ => 0,
                };
                let n = &self.caught_notes.last().expect("a `catch` arm")[i];
                Value::Str(n.as_str().into())
            }
            "__suppressed_at" => {
                let i = match &args[0] {
                    Value::Int(i) => *i as usize,
                    _ => 0,
                };
                Value::Ref(self.caught.last().expect("a `catch` arm")[i].clone(), false)
            }
            // Memory of its own, which nothing reads here.
            "__raw_alloc" => Value::Ref(self.memory.alloc(Value::Unit), true),
            // `with Logger = h` keeps the logger among the handlers itself.
            // The `catch` arms are begun and ended where they run.
            // And no table of ranges is kept (`alloc.claim.1`).
            "__raw_free" | "__raw_move" | "__logger_push" | "__logger_pop" | "__catch_begin"
            | "__catch_end" | "__range_add" | "__range_remove" | "__range_own" => Value::Unit,
            _ => return None,
        })
    }

    /// Calls the prelude's function `name` with `args`.
    fn call_prelude(&mut self, name: &str, args: Vec<Value>, range: TextRange) -> Eval {
        let Some((Def::Item(k), _)) = self.program.resolve(PRELUDE_MODULE, &[name.to_string()])
        else {
            unreachable!("the prelude's `{name}`")
        };
        let f = self.program.fns[&k].clone();
        self.invoke(&f, args, HashMap::new(), range)
    }

    /// A buffer of capacity `n` made (`alloc.make.1`): from the allocator in scope, if one is
    /// installed.
    pub(super) fn buf_cap(&mut self, n: usize, range: TextRange) -> Eval<Cap> {
        let Some(a) = self.alloc_top() else {
            return Ok(Cap::new(n));
        };
        let (stride, align) = self.element_layout();
        let size = n as i64 * stride;
        let args = vec![a.clone(), Value::Int(size), Value::Int(align)];
        let p = self.call_prelude("__alloc_by", args, range)?;
        Ok(Cap {
            n,
            owner: Some(Box::new(record(a, p, size, align))),
        })
    }

    /// The bytes each element of the running code's `Buf<T>` takes, a multiple of its
    /// alignment, and the alignment: `T`'s, as native code lays it out, or 8 and 8 where the code
    /// does not know it.
    fn element_layout(&self) -> (i64, i64) {
        match self.memory.type_of("T") {
            Some(h) => {
                let l = self.layout_of(&h, "T", 0);
                let align = l.align.max(1);
                (round_up(l.size, align), align)
            }
            None => (ELEM, ELEM),
        }
    }

    /// The layout of a value of kind `head`, the type parameter `key` stands for (whose type
    /// arguments the running code keeps beside it), as native code lays types out: a scalar at
    /// its width; a struct's or a tuple's fields by alignment, largest first (in order for
    /// `#[repr(C)]`); an enum in the spare values of its one variant with a payload, if they are
    /// enough, or else after the smallest tag that numbers its variants. A part whose type the
    /// code does not know is 8 bytes.
    fn layout_of(&self, head: &Head, key: &str, depth: u32) -> Layout {
        let unknown = Layout::scalar(ELEM, 0);
        if depth > 16 {
            return unknown;
        }
        match head {
            Head::Int => Layout::scalar(8, 0),
            // A borrow's address is never null.
            Head::Ref => Layout::scalar(8, 1),
            Head::Num(k) => Layout::scalar(i64::from(k.width() / 8).max(1), 0),
            Head::Bool => Layout::scalar(1, 254),
            Head::Char => Layout::scalar(4, 0xFFFF_FFFF - 0x11_0000 + 1),
            Head::Unit | Head::Str => Layout {
                size: 0,
                align: 1,
                niche: 0,
            },
            Head::Buf => Layout {
                size: 24,
                align: 8,
                niche: 1,
            },
            Head::Refined(_, base) => self.layout_of(base, key, depth + 1),
            Head::Adt(k) => {
                let Some(adt) = self.program.adts.get(k) else {
                    return unknown;
                };
                let variants: Vec<Vec<Layout>> = adt
                    .variants
                    .iter()
                    .map(|v| {
                        v.types
                            .iter()
                            .map(|t| match t {
                                Some(t) => self.field_layout(t, adt, key, depth),
                                None => unknown,
                            })
                            .collect()
                    })
                    .collect();
                if !adt.is_enum {
                    return fields_layout(
                        variants.first().map_or(&[][..], Vec::as_slice),
                        adt.repr_c,
                    );
                }
                let payloads: Vec<Layout> =
                    variants.iter().map(|v| fields_layout(v, false)).collect();
                let n = payloads.len() as u128;
                if n <= 1 {
                    return payloads.first().copied().unwrap_or(Layout {
                        size: 0,
                        align: 1,
                        niche: 0,
                    });
                }
                // A niche: one variant with a payload, the others without, and room for them.
                let dataful: Vec<&Layout> = payloads.iter().filter(|p| p.size > 0).collect();
                if let [p] = dataful.as_slice()
                    && p.niche >= n - 1
                {
                    return Layout {
                        niche: p.niche - (n - 1),
                        ..**p
                    };
                }
                // A tag, then the payload.
                let (tag, capacity) = if n <= 256 {
                    (1, 256)
                } else if n <= 65_536 {
                    (2, 65_536)
                } else {
                    (4, 1u128 << 32)
                };
                let payload_align = payloads.iter().map(|p| p.align).max().unwrap_or(1);
                let payload_size = payloads.iter().map(|p| p.size).max().unwrap_or(0);
                let align = payload_align.max(tag);
                Layout {
                    size: round_up(round_up(tag, payload_align) + payload_size, align),
                    align,
                    niche: capacity - n,
                }
            }
            _ => unknown,
        }
    }

    /// The layout of a field of type `t` of struct or enum `adt`, whose type parameters are the
    /// arguments the running code keeps for `key`.
    fn field_layout(
        &self,
        t: &ast::Type,
        adt: &crate::program::AdtInfo,
        key: &str,
        depth: u32,
    ) -> Layout {
        let segs = super::segments(t.syntax());
        if let [p] = segs.as_slice()
            && let Some(j) = adt.params.iter().position(|q| q == p)
        {
            let k = super::calls::arg_key(key, j);
            return match self.memory.type_of(&k) {
                Some(h) => self.layout_of(&h, &k, depth + 1),
                None => Layout::scalar(ELEM, 0),
            };
        }
        let head = self.program.head_in(adt.module, t);
        // Its own type arguments are not kept: a generic field's parameters are 8 bytes.
        self.layout_of(&head, "", depth + 1)
    }

    /// A buffer's capacity `cap` changed to `n` (`alloc.keep.1`): by the allocator it came from.
    pub(super) fn buf_recap(&mut self, cap: Cap, n: usize, range: TextRange) -> Eval<Cap> {
        let Some(rec) = cap.owner else {
            return Ok(Cap::new(n));
        };
        let Value::Tuple(r) = &*rec else {
            unreachable!("an allocation")
        };
        let a = r[0].clone();
        let (stride, align) = self.element_layout();
        let size = n as i64 * stride;
        let p = self.call_prelude("__realloc_by", vec![*rec, Value::Int(size)], range)?;
        Ok(Cap {
            n,
            owner: Some(Box::new(record(a, p, size, align))),
        })
    }

    /// A buffer of capacity `cap` dropped or given up: its storage goes back.
    pub(super) fn buf_free(&mut self, cap: Cap, range: TextRange) -> Eval<()> {
        if let Some(rec) = cap.owner {
            self.call_prelude("__free_by", vec![*rec], range)?;
        }
        Ok(())
    }
}

/// What `__free_by` takes: the allocator, the allocation, its size and its alignment.
fn record(a: Value, p: Value, size: i64, align: i64) -> Value {
    Value::Tuple(vec![a, p, Value::Int(size), Value::Int(align)])
}

/// How a value is laid out: its size and alignment, and how many spare values (a niche) it has
/// for an enum's variants without a payload.
#[derive(Clone, Copy)]
struct Layout {
    size: i64,
    align: i64,
    niche: u128,
}

impl Layout {
    /// A scalar of `size` bytes, aligned to its size, with `niche` spare values.
    fn scalar(size: i64, niche: u128) -> Layout {
        Layout {
            size,
            align: size.max(1),
            niche,
        }
    }
}

/// Fields of layouts `parts`, by alignment, largest first (in order if `in_order`), each at a
/// multiple of its alignment, rounded up to the largest; the roomiest niche among them.
fn fields_layout(parts: &[Layout], in_order: bool) -> Layout {
    let mut order: Vec<&Layout> = parts.iter().collect();
    if !in_order {
        order.sort_by_key(|l| std::cmp::Reverse(l.align.max(1)));
    }
    let mut size: i64 = 0;
    let mut align: i64 = 1;
    for l in order {
        let a = l.align.max(1);
        size = round_up(size, a) + l.size;
        align = align.max(a);
    }
    Layout {
        size: round_up(size, align),
        align,
        niche: parts.iter().map(|l| l.niche).max().unwrap_or(0),
    }
}

/// `x` rounded up to a multiple of `a`, which is at least 1.
fn round_up(x: i64, a: i64) -> i64 {
    (x + a - 1) / a * a
}
