//! The allocator in scope (`alloc.with.1`) on the MIR interpreter: each task's stack of the
//! allocators `with Alloc` installs, and the calls of an allocator for the buffers made where
//! one is installed.
//!
//! The interpreter keeps values, not bytes, so a buffer's elements stay in its value; the
//! allocator is called so that what it is asked for and given back is what it counts. A
//! buffer's allocation is `8` bytes an element, aligned to `8` (compiled code asks for its
//! elements' real sizes).

use moddil_mir::{AllocOp, BufOp, Helper, Intrinsic};
use moddil_sema::{Item, Ty};

use super::Machine;
use crate::stack::{Frame, Ret};
use crate::value::{Pointer, Value};

/// The bytes an installed allocator is asked for, for storage of `size` bytes: one at least
/// (`alloc.make.2`), as the prelude's `__asked` has it for compiled code.
/// The bytes of `n` elements of `stride` bytes each: no more than can be counted, which no
/// allocator has.
fn bytes_of(n: usize, stride: i64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX).saturating_mul(stride)
}

fn asked(size: i64) -> i64 {
    size.max(1)
}

impl Machine<'_> {
    /// The allocator operation `op` on `values`.
    pub(super) fn alloc_op(&mut self, op: AllocOp, values: &[Value]) -> Value {
        let me = self.stack.current();
        match op {
            AllocOp::Push => {
                self.allocs
                    .entry(me)
                    .or_default()
                    .push(Some(values[0].clone()));
                Value::Unit
            }
            AllocOp::PushNone => {
                self.allocs.entry(me).or_default().push(None);
                Value::Unit
            }
            AllocOp::Pop => {
                if let Some(v) = self.allocs.get_mut(&me) {
                    v.pop();
                }
                Value::Unit
            }
            AllocOp::Top => {
                let top = self.alloc_top(me);
                self.natives.option_of(top)
            }
            // The interpreter keeps each buffer's allocator in its value, so it needs no table
            // of the ranges allocators own (`alloc.claim.1`): an address is in none, but
            // that of a value `into_raw` keeps, whose allocator is kept with it.
            AllocOp::RangeAdd | AllocOp::RangeRemove | AllocOp::RangeOwn => Value::Unit,
            AllocOp::RangeOwner => {
                let owner = match &values[0] {
                    Value::Ref(p, _) => match self.stack.heap_owner(p) {
                        Some(Value::Tuple(r)) => Some(r[0].clone()),
                        _ => None,
                    },
                    _ => None,
                };
                self.natives.option_of(owner)
            }
            // The loggers in scope (`obs.log.2`).
            AllocOp::LoggerPush => {
                self.loggers.entry(me).or_default().push(values[0].clone());
                Value::Unit
            }
            AllocOp::LoggerPop => {
                if let Some(v) = self.loggers.get_mut(&me) {
                    v.pop();
                }
                Value::Unit
            }
            AllocOp::LoggerTop => {
                let top = self.loggers.get(&me).and_then(|v| v.last()).cloned();
                self.natives.option_of(top)
            }
            // The tracers in scope (`obs.span.2`), and the spans the task is in (`obs.span.1`).
            AllocOp::TracerPush => {
                self.tracers.entry(me).or_default().push(values[0].clone());
                Value::Unit
            }
            AllocOp::TracerPop => {
                if let Some(v) = self.tracers.get_mut(&me) {
                    v.pop();
                }
                Value::Unit
            }
            AllocOp::TracerTop => {
                let top = self.tracers.get(&me).and_then(|v| v.last()).cloned();
                self.natives.option_of(top)
            }
            AllocOp::SpanPush => {
                let name = match self.stack.deref(&values[0]) {
                    Value::Str(s) => s.to_string(),
                    _ => String::new(),
                };
                self.spans_begun += 1;
                let id = self.spans_begun;
                self.spans.entry(me).or_default().push((id, Some(name)));
                Value::Int(id)
            }
            AllocOp::SpanPop => {
                if let Some(v) = self.spans.get_mut(&me) {
                    v.pop();
                }
                Value::Unit
            }
            AllocOp::SpanTop => {
                let top = self.spans.get(&me).and_then(|v| v.last());
                Value::Int(top.map_or(0, |(id, _)| *id))
            }
            // The meters in scope (`obs.metric.2`).
            AllocOp::MeterPush => {
                self.meters.entry(me).or_default().push(values[0].clone());
                Value::Unit
            }
            AllocOp::MeterPop => {
                if let Some(v) = self.meters.get_mut(&me) {
                    v.pop();
                }
                Value::Unit
            }
            AllocOp::MeterTop => {
                let top = self.meters.get(&me).and_then(|v| v.last()).cloned();
                self.natives.option_of(top)
            }
            // The trace the task is in (`obs.trace.1`).
            AllocOp::TraceSet => {
                let id = [values[0].as_int(), values[1].as_int()];
                if id == [0, 0] {
                    self.trace_ids.remove(&me);
                } else {
                    self.trace_ids.insert(me, id);
                }
                Value::Unit
            }
            AllocOp::TracePart => {
                let id = self.trace_ids.get(&me).copied().unwrap_or([0, 0]);
                Value::Int(id[usize::from(values[0].as_int() != 0)])
            }
            // A half of a trace's number: the run's hash seed and a count, mixed, and never 0.
            AllocOp::TraceFresh => {
                self.traces_made += 1;
                let seed = self.run_hash_seed();
                let mut z = (seed ^ self.traces_made.wrapping_mul(0x9E37_79B9_7F4A_7C15))
                    .wrapping_add(0x9E37_79B9_7F4A_7C15);
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                Value::Int((z ^ (z >> 31)).max(1).cast_signed())
            }
            // The interpreter's own memory does not run out before the host's does, so the one
            // that may give null gives what the other does.
            AllocOp::RawAlloc | AllocOp::RawTryAlloc => Value::Foreign(crate::cmem::raw_alloc(
                values[0].as_int(),
                values[1].as_int(),
            )),
            AllocOp::RawFree => {
                if let Value::Foreign(p) = values[0] {
                    crate::cmem::raw_free(p, values[1].as_int(), values[2].as_int());
                }
                Value::Unit
            }
            AllocOp::RawMove => {
                if let (Value::Foreign(d), Value::Foreign(s)) = (&values[0], &values[1]) {
                    crate::cmem::raw_move(*d, *s, values[2].as_int());
                }
                Value::Unit
            }
        }
    }

    /// The innermost allocator task `t` has installed, unless it is the default.
    fn alloc_top(&self, t: usize) -> Option<Value> {
        self.allocs
            .get(&t)
            .and_then(|v| v.last())
            .cloned()
            .flatten()
    }

    /// The spans task `t` is in, outermost first, for a trap's report (`obs.span.4`), as
    /// `moddil-rt` says them: none if it is in none.
    pub(super) fn span_note(&self, t: usize) -> Option<String> {
        let spans = self.spans.get(&t).filter(|s| !s.is_empty())?;
        let path: Vec<String> = spans
            .iter()
            .map(|(id, name)| match name {
                Some(name) => format!("`{name}`"),
                None => format!("{id}"),
            })
            .collect();
        Some(format!("in span {}", path.join(" > ")))
    }

    /// Task `t`, started by the running task, starts with its allocator in scope
    /// (`alloc.task.1`).
    pub(super) fn inherit_alloc(&mut self, t: usize) {
        let me = self.stack.current();
        // Its tracer (`obs.span.2`), and the span it is started in (`obs.span.1`).
        match self.tracers.get(&me).and_then(|v| v.last()).cloned() {
            Some(top) => {
                self.tracers.insert(t, vec![top]);
            }
            None => {
                self.tracers.remove(&t);
            }
        }
        match self.spans.get(&me).and_then(|v| v.last()) {
            Some((id, _)) => {
                let started_in = vec![(*id, None)];
                self.spans.insert(t, started_in);
            }
            None => {
                self.spans.remove(&t);
            }
        }
        // Its meter (`obs.metric.2`) and the trace it is in (`obs.trace.1`).
        match self.meters.get(&me).and_then(|v| v.last()).cloned() {
            Some(top) => {
                self.meters.insert(t, vec![top]);
            }
            None => {
                self.meters.remove(&t);
            }
        }
        match self.trace_ids.get(&me).copied() {
            Some(id) => {
                self.trace_ids.insert(t, id);
            }
            None => {
                self.trace_ids.remove(&t);
            }
        }
        // And its logger (`obs.log.2`).
        match self.loggers.get(&me).and_then(|v| v.last()).cloned() {
            Some(top) => {
                self.loggers.insert(t, vec![top]);
            }
            None => {
                self.loggers.remove(&t);
            }
        }
        match self.allocs.get(&me).and_then(|v| v.last()).cloned() {
            Some(top) => {
                self.allocs.insert(t, vec![top]);
            }
            None => {
                self.allocs.remove(&t);
            }
        }
    }

    /// After built-in function `which`, if it is `Buf`'s, gave `result` for `values`: the allocator
    /// calls it needs (`alloc.make.1`, `alloc.keep.1`), with `result` stored at `dest`, and the
    /// caller continuing at `target` once they are made. `false` if it needs none.
    pub(super) fn buf_allocs(
        &mut self,
        which: Intrinsic,
        values: &[Value],
        type_args: &[Ty],
        result: &Value,
        (dest, target): (&Pointer, usize),
    ) -> bool {
        let items = self.dispatch.items();
        let Intrinsic::Buf(op) = which else {
            return false;
        };
        // Most of `Buf`'s functions make, grow and give back no storage: an element's layout
        // is not asked for them.
        if !matches!(
            op,
            BufOp::WithCapacity
                | BufOp::FromArray
                | BufOp::SetCapacity
                | BufOp::TrySetCapacity
                | BufOp::IntoArray
        ) {
            return false;
        }
        // The bytes and alignment of each element, as native code lays it out
        // (`crate::layout_of`): the allocator is asked for what the elements take.
        let (stride, align) = match type_args.first() {
            Some(t) => {
                let (size, align) = crate::layout_of(items, &self.concrete(t));
                let align = align.max(1);
                (size.div_ceil(align) * align, align)
            }
            None => (8, 8),
        };
        let (stride, align) = (stride.cast_signed(), align.cast_signed());
        match op {
            // New storage, from the allocator in scope.
            BufOp::WithCapacity | BufOp::FromArray => {
                let Some(owner) = self.alloc_top(self.stack.current()) else {
                    return false;
                };
                let Value::Buf(cap, _) = result else {
                    return false;
                };
                let size = asked(bytes_of(cap.n, stride));
                self.stack.store(dest, result.clone());
                let args = vec![owner.clone(), Value::Int(size), Value::Int(align)];
                let ret = Ret::Buf(dest.clone(), target, Box::new(owner), size, align);
                self.call_prelude(Helper::AllocBy, args, ret);
                true
            }
            // Storage grown or shrunk, by the allocator it came from.
            BufOp::SetCapacity => {
                let Value::Ref(at, _) = &values[0] else {
                    return false;
                };
                let Value::Buf(cap, _) = self.stack.load(at) else {
                    return false;
                };
                let Some(rec) = cap.owner else {
                    return false;
                };
                let Value::Tuple(r) = &*rec else {
                    return false;
                };
                let owner = r[0].clone();
                let size = asked(bytes_of(cap.n, stride));
                self.stack.store(dest, result.clone());
                let ret = Ret::Buf(at.clone(), target, Box::new(owner), size, align);
                self.call_prelude(Helper::ReallocBy, vec![*rec, Value::Int(size)], ret);
                true
            }
            // Storage made, grown or shrunk if its allocator has the room (`alloc.try.1`): the
            // buffer's capacity changes once it is known to.
            BufOp::TrySetCapacity => {
                let Value::Ref(at, _) = &values[0] else {
                    return false;
                };
                let Value::Buf(cap, xs) = self.stack.load(at) else {
                    return false;
                };
                let n = usize::try_from(values[1].as_int())
                    .unwrap_or(0)
                    .max(xs.len());
                let size = asked(bytes_of(n, stride));
                let owner = if cap.unmade {
                    self.alloc_top(self.stack.current())
                } else {
                    cap.owner.as_ref().and_then(|rec| match &**rec {
                        Value::Tuple(r) => Some(r[0].clone()),
                        _ => None,
                    })
                };
                // The default allocator's: the interpreter keeps values, so there is room.
                let Some(owner) = owner else {
                    self.buf_room(at, n);
                    return false;
                };
                let ret = Ret::TryBuf(
                    at.clone(),
                    target,
                    Box::new(owner.clone()),
                    (size, align),
                    n,
                    dest.clone(),
                );
                match cap.owner {
                    Some(rec) if !cap.unmade => {
                        self.call_prelude(Helper::TryReallocBy, vec![*rec, Value::Int(size)], ret);
                    }
                    _ => {
                        let args = vec![owner, Value::Int(size), Value::Int(align)];
                        self.call_prelude(Helper::TryAllocBy, args, ret);
                    }
                }
                true
            }
            // The buffer given up: its storage goes back.
            BufOp::IntoArray => {
                let Value::Buf(cap, _) = &values[0] else {
                    return false;
                };
                let Some(rec) = cap.owner.clone() else {
                    return false;
                };
                let free = (Helper::FreeBy.func(items)).expect("the prelude's `__free_by`");
                self.stack.store(dest, result.clone());
                self.stack
                    .start_drops(vec![(free, Vec::new(), *rec)], target);
                true
            }
            // No storage made, grown or given back.
            BufOp::AsMutSlice
            | BufOp::Free
            | BufOp::AsSlice
            | BufOp::Capacity
            | BufOp::ExtendFromSlice
            | BufOp::ExtendRepeat
            | BufOp::Insert
            | BufOp::Len
            | BufOp::Pop
            | BufOp::Push
            | BufOp::Remove
            | BufOp::SetLen
            | BufOp::Swap
            | BufOp::Unmade => false,
        }
    }

    /// Calls the prelude's function `helper` with `args`, its result going where `ret` says.
    fn call_prelude(&mut self, helper: Helper, args: Vec<Value>, ret: Ret) {
        let f = helper
            .func(self.dispatch.items())
            .unwrap_or_else(|| panic!("the prelude's `{}`", helper.name()));
        let code = self.body(Item::Fn(f));
        self.stack.push(Frame::new(code, args, Vec::new(), ret));
    }

    /// `__alloc_by` or `__realloc_by` gave `p` for the buffer at `at`: what it came from, kept
    /// in the buffer for when it goes back.
    /// The buffer at `at` has room for `n` elements, and its storage is made.
    pub(super) fn buf_room(&mut self, at: &Pointer, n: usize) {
        let mut b = self.stack.load(at);
        if let Value::Buf(cap, _) = &mut b {
            cap.n = n;
            cap.unmade = false;
        }
        self.stack.store(at, b);
    }

    pub(super) fn buf_allocated(
        &mut self,
        at: &Pointer,
        owner: Value,
        (size, align): (i64, i64),
        p: Value,
    ) {
        let mut b = self.stack.load(at);
        if let Value::Buf(cap, _) = &mut b {
            cap.owner = Some(Box::new(Value::Tuple(vec![
                owner,
                p,
                Value::Int(size),
                Value::Int(align),
            ])));
        }
        self.stack.store(at, b);
    }
}
