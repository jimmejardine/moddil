//! Calls of C functions (`ffi.extern.1`) from the MIR interpreter, through `moddil-ffi`'s
//! trampolines, and the callbacks C makes into it meanwhile (`ffi.native.2`).
//!
//! The interpreter's memory is its own (a borrow is a path into a frame, not an address), so
//! the value a pointer argument points to (and the array or `Buf` it is in) is **pinned**: kept
//! from then on as its bytes in C's layout ([`crate::cmem::Pinned`]), which C reads and writes
//! where they are. One that cannot be (a static's, part of a slice) is **marshalled**: written
//! in C's layout into real memory for the call, and read back after it. A struct argument is
//! written so too, and a struct result read back. What crosses otherwise is [`crate::cmem`]'s:
//! C's addresses, handles, and callbacks.

#![allow(unsafe_code)]

use moddil_cast::Fit;
use moddil_sema::{FnId, Item, Ty};

use super::{Machine, Stop};
use crate::cmem::{self, ctype, size_align};
use crate::stack::{Frame, Ret};
use crate::value::{Pointer, Value};

/// A copy made for a C call, of what a pointer or a struct argument holds: zeroed when the
/// call is over, so that a secret given to C leaves no copy here (`secret.zero.1`).
struct Scratch<T: Copy + Default>(Vec<T>);

impl<T: Copy + Default> Drop for Scratch<T> {
    fn drop(&mut self) {
        for x in &mut self.0 {
            // SAFETY: a write to an element of the vector, which a plain one the compiler may
            // leave out, the vector being dropped next.
            unsafe { std::ptr::write_volatile(x, T::default()) };
        }
    }
}

/// A pointer argument's memory for the call: where its values came from, and their bytes.
struct Marshalled {
    /// The place: one value, or elements `start..` of the array at `parent`.
    place: Place,
    ty: Ty,
    stride: usize,
    count: usize,
    /// The bytes, as words so that any C alignment up to 8 holds.
    words: Scratch<u64>,
}

enum Place {
    One(Pointer),
    Elements(Pointer, u32),
}

/// The C type of value `v`, if C can read it: a number, a `bool`, a `#[repr(C)]` struct (not
/// generic), or an array of those (its element's type).
fn c_type_of(items: &moddil_sema::ItemTree, v: &Value) -> Option<Ty> {
    match v {
        Value::Int(_) => Some(Ty::Int),
        Value::Bool(_) => Some(Ty::Bool),
        Value::Num(n, _) if !matches!(n, moddil_sema::Num::I128 | moddil_sema::Num::U128) => {
            Some(Ty::Num(*n))
        }
        Value::Adt { adt, .. } => {
            let def = &items.adts[*adt];
            let ty = Ty::Adt(*adt, def.name.as_str().into(), Vec::new().into());
            (def.repr_c && items.is_c_type(&ty)).then_some(ty)
        }
        Value::Array(xs) | Value::Buf(_, xs) => xs.first().and_then(|x| c_type_of(items, x)),
        _ => None,
    }
}

/// Why a C call did not give a value.
pub(super) enum CallStop {
    /// It could not be made.
    Failed(String),
    /// A callback it made trapped.
    Stopped(Stop),
}

impl From<String> for CallStop {
    fn from(why: String) -> Self {
        CallStop::Failed(why)
    }
}

impl Machine<'_> {
    /// Calls C function `f` with `values`: its result.
    pub(super) fn c_call(&mut self, f: FnId, values: &[Value]) -> Result<Value, CallStop> {
        let items = self.dispatch.items();
        let sig = &items.fns[f];
        let addr = moddil_ffi::lookup(&sig.name)
            .ok_or_else(|| format!("no C library this run has loaded defines `{}`", sig.name))?;
        let mut params: Vec<Ty> = sig.params.iter().map(|p| p.ty.clone()).collect();
        let ret = sig.ret.clone();
        if !sig.is_variadic() {
            return self.c_call_at(addr, &params, &ret, values, None);
        }
        // The arguments after its parameters (`ffi.variadic.1`), of the types their values
        // have: a pointer to a Moddil value crosses as a `void *` does.
        let fixed = params.len();
        for v in values.iter().skip(fixed) {
            params.push(match v {
                Value::Int(_) => Ty::Int,
                Value::Bool(_) => Ty::Bool,
                Value::Num(n, _) => Ty::Num(*n),
                Value::Foreign(_) => Ty::Ptr(false, Ty::Unit.into()),
                Value::Ref(_, mutable) => Ty::Ptr(*mutable, Ty::Unit.into()),
                Value::FnPtr(f) => {
                    let sig = &items.fns[*f];
                    Ty::FnPtr(
                        sig.params.iter().map(|p| p.ty.clone()).collect(),
                        sig.ret.clone().into(),
                    )
                }
                _ => return Err("an argument of a variadic C function".to_string().into()),
            });
        }
        self.c_call_at(addr, &params, &ret, values, Some(fixed))
    }

    /// The value of `Rvalue::FnPtr(f)` (`type.fnptr.1`): a C function's address, or the
    /// Moddil function, which crosses to C as a callback.
    pub(super) fn fn_ptr(&self, f: FnId) -> Value {
        let sig = &self.dispatch.items().fns[f];
        if sig.is_c() {
            Value::Foreign(moddil_ffi::lookup(&sig.name).map_or(0, |a| a as u64))
        } else {
            Value::FnPtr(f)
        }
    }

    /// Calls the C function at `addr`, taking `params` and giving `ret`, with `values`: a
    /// variadic one's own parameters are the first `fixed`.
    pub(super) fn c_call_at(
        &mut self,
        addr: *const u8,
        params: &[Ty],
        ret: &Ty,
        values: &[Value],
        fixed: Option<usize>,
    ) -> Result<Value, CallStop> {
        let items = self.dispatch.items();
        let mut marshalled = Vec::new();
        let mut structs: Vec<Scratch<u64>> = Vec::new();
        let mut words = Vec::new();
        let mut types = Vec::new();
        for (v, ty) in values.iter().zip(params) {
            let ct = ctype(items, ty)?;
            // A `void *` to a value C can read is marshalled as that value; to another, it is a
            // handle.
            let pointee = match (ty, v) {
                (Ty::Ptr(_, inner), Value::Ref(p, _)) if **inner == Ty::Unit => {
                    c_type_of(items, &self.stack.load(p))
                }
                (Ty::Ptr(_, inner), Value::Ref(..)) => Some((**inner).clone()),
                _ => None,
            };
            // A pointer into C's memory is its address: nothing is copied (`ffi.native.2`).
            if let (Ty::Ptr(..), Value::Ref(p, _)) = (ty, v)
                && p.frame == cmem::CMEM
            {
                words.push(self.stack.cmem().at(p).0);
                types.push(ct);
                continue;
            }
            if let (Some(inner), Value::Ref(p, _)) = (pointee, v) {
                // The value is kept as its bytes from now on, where C reads and writes it
                // (`ffi.native.1`); one that cannot be is copied for the call.
                if let Some(addr) = self.stack.pin(p, &inner) {
                    words.push(addr);
                    types.push(ct);
                    continue;
                }
                // A const item's value, which nothing changes: a copy kept for the run, the
                // same one each time, so that C may keep the pointer.
                if p.frame == crate::stack::STATIC {
                    let addr = match self.stack.cmem().const_at(p) {
                        Some(addr) => addr,
                        None => {
                            let m = self.marshal(p, &inner)?;
                            let bytes = cmem::to_bytes(&m.words.0);
                            self.stack.cmem().keep_const(p.clone(), &bytes)
                        }
                    };
                    words.push(addr);
                    types.push(ct);
                    continue;
                }
                let m = self.marshal(p, &inner)?;
                words.push(m.words.0.as_ptr() as u64);
                marshalled.push(m);
                types.push(ct);
                continue;
            }
            match (ty, v) {
                (Ty::Adt(..), v) => {
                    let (size, _) = size_align(items, ty)?;
                    let mut bytes = Scratch(vec![0u8; size.div_ceil(8) * 8 + 8]);
                    self.stack.cmem().write(items, &mut bytes.0, 0, ty, v)?;
                    let w = Scratch(cmem::to_words(&bytes.0));
                    words.push(w.0.as_ptr() as u64);
                    structs.push(w);
                }
                _ => words.push(self.stack.cmem().word(items, ty, v)?),
            }
            types.push(ct);
        }
        let rt = ctype(items, ret)?;
        let hold = self.stack.cmem().hold().clone();
        let this: *mut Self = self;
        let mut stopped: Option<Stop> = None;
        let mut handler = |id: u64, args: &[u64], out: &mut [u64]| {
            // SAFETY: the machine is waiting in this call, and C calls back on this thread.
            unsafe { (*this).callback(FnId::new(id.fit::<usize>()), args, out, &mut stopped) }
        };
        // SAFETY: the address is the C function the `extern` block (or a `fn` value) names,
        // called with the signature it gives; pointer arguments point into `marshalled` and
        // `structs`, alive across the call.
        let out = moddil_ffi::with_callbacks(&mut handler, || unsafe {
            match fixed {
                Some(n) => moddil_ffi::call_variadic(&hold, addr, n, &types, &rt, &words),
                None => moddil_ffi::call(&hold, addr, &types, &rt, &words),
            }
        })?;
        drop(structs);
        for m in marshalled {
            self.unmarshal(m)?;
        }
        if let Some(stop) = stopped {
            return Err(CallStop::Stopped(stop));
        }
        Ok(match ret {
            Ty::Adt(..) => self
                .stack
                .cmem()
                .read(items, &cmem::to_bytes(&out), 0, ret)?,
            _ => self.stack.cmem().value(items, ret, out[0]),
        })
    }

    /// Runs the callback C made to function `f` with `args` (a struct's is the address of its
    /// bytes), while a C call runs: its result into `out`, a scalar's word or a struct's
    /// bytes. A trap is kept in `stopped`, and C gets zeros from then on.
    fn callback(&mut self, f: FnId, args: &[u64], out: &mut [u64], stopped: &mut Option<Stop>) {
        if stopped.is_some() {
            return;
        }
        let items = self.dispatch.items();
        let sig = &items.fns[f];
        let mut values = Vec::new();
        for (p, w) in sig.params.iter().zip(args) {
            values.push(match &p.ty {
                Ty::Adt(..) => {
                    let read = size_align(items, &p.ty).and_then(|(size, _)| {
                        // SAFETY: the callback's code gives the address of the struct's bytes,
                        // which C passed, alive while it runs.
                        let bytes = unsafe { std::slice::from_raw_parts(*w as *const u8, size) };
                        self.stack.cmem().read(items, bytes, 0, &p.ty)
                    });
                    match read {
                        Ok(v) => v,
                        Err(why) => {
                            eprintln!("moddil: a callback's struct: {why}");
                            return;
                        }
                    }
                }
                ty => self.stack.cmem().value(items, ty, *w),
            });
        }
        let ret = sig.ret.clone();
        match self.run_callback(f, values) {
            Ok(v) if ret == Ty::Unit => drop(v),
            Ok(v) if matches!(ret, Ty::Adt(..)) => {
                let mut bytes = vec![0u8; out.len() * 8];
                if self
                    .stack
                    .cmem()
                    .write(items, &mut bytes, 0, &ret, &v)
                    .is_ok()
                {
                    out.copy_from_slice(&cmem::to_words(&bytes)[..out.len()]);
                }
            }
            Ok(v) => out[0] = self.stack.cmem().word(items, &ret, &v).unwrap_or(0),
            // A trap has no value to give C, and C's frames cannot be left: the process ends,
            // as in native code (`type.fnptr.1`).
            Err(Stop::Trap(t)) if self.callbacks_end => {
                let src = self.dispatch.items().fns[f].name.clone();
                eprintln!(
                    "moddil: a trap ({}) in `{src}`, a Moddil function called from C; the process \
                     ends",
                    match &t.reason {
                        Some(r) => format!("{}: {r}", t.class),
                        None => t.class.to_string(),
                    }
                );
                if let Some(what) = crate::now_running() {
                    eprintln!(
                        "moddil: it was in {what}: the run ends there, the rest of it unreported"
                    );
                }
                std::process::exit(moddil_sched::TRAPPED.into());
            }
            Err(stop) => *stopped = Some(stop),
        }
    }

    /// Runs function `f` with `values` to its end, above the frames already running: its
    /// result, or why it stopped (with the frames it pushed gone).
    fn run_callback(&mut self, f: FnId, values: Vec<Value>) -> Result<Value, Stop> {
        let depth = self.stack.depth();
        let code = match self.dispatch.mono().from_c(f) {
            moddil_mir::Code::Item(_) => self.body(Item::Fn(f)),
            code => self.vtable_body(code),
        };
        self.stack
            .push(Frame::new(code, values, Vec::new(), Ret::Callback));
        let r = self.run_to_end(&mut |_, _, _| {});
        if r.is_err() {
            self.stack.unwind_to(depth);
        }
        r
    }

    /// The memory for a pointer `p` to a `ty`: the value it points to, and, if it points into
    /// an array, the elements after it.
    fn marshal(&mut self, p: &Pointer, ty: &Ty) -> Result<Marshalled, String> {
        let items = self.dispatch.items();
        let (size, align) = size_align(items, ty)?;
        let stride = size.div_ceil(align) * align;
        let mut values = Vec::new();
        let place = match p.path.split_last() {
            Some((&last, rest)) => {
                let parent = Pointer {
                    path: rest.into(),
                    span: None,
                    ..p.clone()
                };
                match self.stack.load(&parent) {
                    Value::Array(es) | Value::Buf(_, es) => {
                        values.extend(es.into_iter().skip(last as usize));
                        Place::Elements(parent, last)
                    }
                    _ => {
                        values.push(self.stack.load(p));
                        Place::One(p.clone())
                    }
                }
            }
            None => {
                values.push(self.stack.load(p));
                Place::One(p.clone())
            }
        };
        let count = values.len();
        let mut bytes = Scratch(vec![0u8; (stride * count).max(8)]);
        for (k, v) in values.iter().enumerate() {
            self.stack
                .cmem()
                .write(items, &mut bytes.0, k * stride, ty, v)?;
        }
        Ok(Marshalled {
            place,
            ty: ty.clone(),
            stride,
            count,
            words: Scratch(cmem::to_words(&bytes.0)),
        })
    }

    /// Reads a pointer argument's memory back into the places it came from.
    fn unmarshal(&mut self, m: Marshalled) -> Result<(), String> {
        let items = self.dispatch.items();
        let bytes = Scratch(cmem::to_bytes(&m.words.0));
        let bytes = &bytes.0;
        match m.place {
            Place::One(p) => {
                let v = self.stack.cmem().read(items, bytes, 0, &m.ty)?;
                self.stack.store(&p, v);
            }
            Place::Elements(parent, start) => {
                for k in 0..m.count {
                    let v = self.stack.cmem().read(items, bytes, k * m.stride, &m.ty)?;
                    let mut path = parent.path.clone();
                    path.push(start + k.fit::<u32>());
                    let p = Pointer {
                        path,
                        span: None,
                        ..parent.clone()
                    };
                    self.stack.store(&p, v);
                }
            }
        }
        Ok(())
    }
}
