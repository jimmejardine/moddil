//! Drop glue as MIR: what dropping a value of a concrete type does, as a body a back end lowers
//! like any other ([`drop_glue`], which [`Mono::code`] gives, keeps and validates).
//!
//! The body has one argument, a `&mut` borrow of the value, and returns `()`:
//!
//! - a type with a destructor (`Drop::drop`, a linear type's `abandon`, a handle's built-in
//!   one) calls it with the value, moved out of the borrow: the destructor drops the fields;
//! - a struct, a tuple, a closure (its captures) and an anonymous impl drop their fields that
//!   need it, last first, each by a `Drop` of the field's place;
//! - an enum does so for the variant it holds, by its discriminant, and an error set for the
//!   member it holds, by `ErrorIs`;
//! - an array and a slice drop their elements first to last, in a loop over an index;
//! - a `Buf` drops its elements first to last (through `Buf::as_mut_slice`), then gives its
//!   storage back (`Buf::__free`, a built-in function for glue alone); a `Buf<dyn Trait>`, a
//!   `Box<dyn Trait>`'s, drops the one value it may hold, a `Drop` of a `dyn` place, which is
//!   the glue in the value's vtable.
//!
//! When the drop of a part unwinds (its destructor trapped, `drop.trap.1`), the parts after it
//! are dropped still, and a `Buf`'s storage given back, before the unwinding goes on in the
//! caller: the body's cleanup code is the rest of the walk. A type with nothing to drop has a
//! body that only returns.
//!
//! Rebias glue ([`rebias_glue`], `rc.task.2`) is the same walk for a value a task was moved,
//! with another leaf: on each part that can own an `Rc` it calls the prelude's `__rebias`
//! with a borrow of the part, which is `__rc_claim` for an `Rc` and the part's own rebias
//! glue otherwise ([`Mono::rebias`]), and for a `dyn` value the glue in its vtable. A channel's end
//! is such a part too: on a `Sender` or a `Receiver` it calls what tells the scheduler whose the
//! end is now, which a deadlock's report follows (`task.sched.1`). It calls no destructor, frees no
//! storage, and does not look into what an `Rc` shares or a `dyn` value holds.
//!
//! An anonymous impl's method as a vtable calls it ([`anon_thunk`], `expr.anon-impl.2`) is a
//! body here too: the method's call, with the arguments it was given.

use moddil_cast::Fit;
use std::sync::Arc;

use moddil_sema::{Callee, FnId, ItemTree, Src, Ty};
use moddil_syntax::TextRange;

use crate::instance::Mono;
use crate::{
    BasicBlock, BinOp, BlockId, Body, Const, Local, LocalDecl, Operand, Place, Rvalue, Statement,
    Terminator,
};

/// The drop glue of concrete type `ty`.
pub(crate) fn drop_glue(mono: &Mono<'_>, ty: &Ty) -> Body {
    let mut g = Glue::new(mono, format!("drop of `{ty}`"), ty);
    let me = Place::local(ARG).deref();
    match mono.destructor(ty) {
        // Its destructor, given the value: it drops the fields.
        Some((f, targs)) => {
            let name = mono.items().fns[f].name.clone();
            g.call(f, targs, name, Operand::Move(me));
        }
        None => g.parts(&me, ty),
    }
    g.finish()
}

/// The rebias glue of concrete type `ty`.
pub(crate) fn rebias_glue(mono: &Mono<'_>, ty: &Ty) -> Body {
    let mut g = Glue::new(mono, format!("rebias of `{ty}`"), ty);
    g.rebias = mono
        .items()
        .prelude_fn(crate::intrinsic::MemOp::Rebias.name());
    let me = Place::local(ARG).deref();
    match mono.rebias(ty) {
        // An `Rc` or a channel's end itself, which a `dyn` value holds: its vtable's glue is
        // what is run on it.
        Some(crate::Rebias::Claim(_)) => g.part(me, ty),
        _ => g.parts(&me, ty),
    }
    g.finish()
}

/// The glue that looks through a value of concrete type `ty` an `Rc` shares
/// ([`crate::Code::Shared`]): the walk again, with the prelude's `__shared` on each part that
/// can own a channel's end where nothing changes it ([`Mono::shares_end`]).
pub(crate) fn shared_glue(mono: &Mono<'_>, ty: &Ty) -> Body {
    let mut g = Glue::new(mono, format!("shared of `{ty}`"), ty);
    g.rebias = mono
        .items()
        .prelude_fn(crate::intrinsic::MemOp::Shared.name());
    g.shared = true;
    g.parts(&Place::local(ARG).deref(), ty);
    g.finish()
}

/// What a vtable calls method `k` of anonymous impl type `anon` through
/// ([`crate::Code::AnonThunk`]): a body of `self`, by borrow as the trait's method takes it,
/// and the method's other arguments, which calls the trait's method for the type with them
/// ([`crate::Call::AnonMethod`]: its closure, given the impl's value and the arguments as a
/// tuple) and gives its result, or fails with its error. `None` if the program has errors.
pub(crate) fn anon_thunk(mono: &Mono<'_>, anon: &Ty, k: usize) -> Option<Body> {
    let Ty::Anon(a) = anon else { return None };
    let (method, Ty::Closure(c)) = a.methods.get(k)? else {
        return None;
    };
    // The closure's body takes its captures, then the arguments' tuple.
    let closure = mono.code(&crate::Code::Item(crate::Instance::closure(c)))?;
    let elems: Vec<Ty> = match &closure.locals.get(2)?.ty {
        Ty::Tuple(ts) => ts.to_vec(),
        Ty::Unit => Vec::new(),
        t => vec![t.clone()],
    };
    let ret = closure.locals[0].ty.clone();
    let sig = &mono.items().fns[*method];
    let mutable = sig.self_kind == Some(moddil_sema::SelfKind::RefMut);
    let name = format!("`{}` of `{anon}` through its vtable", sig.name);
    let mut body = Body::new(name, Src::Prelude, false, ret, 1 + elems.len());
    body.locals
        .push(LocalDecl::temp(Ty::reference(mutable, anon.clone())));
    body.locals.extend(elems.into_iter().map(LocalDecl::temp));
    let mut g = Glue::of(mono, body);
    let mut targs = vec![anon.clone()];
    targs.extend(a.trait_ref.args.iter().cloned());
    // The trait's method's contracts bind this impl as any other (`contract.trait.1`): its
    // `requires` on entry, then what its `ensures` name with `old`.
    let fns = sig.contract_fns.clone();
    let everything: Vec<usize> = (0..g.body.arg_count).collect();
    // Where a trap is reported: in the impl's file, at its method's body.
    let range = (closure.blocks.iter())
        .flat_map(|b| b.spans.iter().copied().chain([b.terminator_span]))
        .find(|r| *r != TextRange::default())
        .unwrap_or_default();
    if fns.is_some() {
        g.body.src = closure.src;
    }
    if let Some(func) = fns.as_ref().and_then(|f| f.requires) {
        let ok = g.temp(Ty::Bool);
        g.contract_call(func, &targs, &everything, Vec::new(), ok, range);
        let block = &mut g.body.blocks[g.cur];
        block.statements.push(Statement::Assert {
            cond: Operand::Copy(Place::local(ok)),
            expected: true,
            trap: crate::TrapClass::Precondition,
            range,
            parts: Vec::new(),
        });
        block.spans.push(range);
        block.nodes.push(0);
    }
    let olds = fns.as_ref().and_then(|f| f.olds).map(|func| {
        let ret = mono.items().fns[func].ret.subst(&targs);
        let olds = g.temp(mono.revealed(&ret));
        g.contract_call(func, &targs, &everything, Vec::new(), olds, range);
        olds
    });
    let callee = Callee::Trait {
        func: *method,
        args: targs.clone(),
    };
    // What its `ensures` name is read after the call: given as a copy.
    let named: &[usize] = match &fns {
        Some(f) if f.ensures.is_some() => &f.ensures_params,
        _ => &[],
    };
    let args = (1..=g.body.arg_count)
        .map(|i| match named.contains(&(i - 1)) {
            true => Operand::Copy(Place::local(Local(i.fit::<u32>()))),
            false => Operand::Move(Place::local(Local(i.fit::<u32>()))),
        })
        .collect();
    // Its error, if it can fail, is raised again as it is.
    let fails = mono.fails(&callee);
    let on_error = (fails != Ty::Never).then(|| {
        let error = g.temp(fails.clone());
        let failed = g.block();
        g.body.blocks[failed.index()].terminator =
            Terminator::Fail(Operand::Move(Place::local(error)));
        (Place::local(error), failed)
    });
    g.goes_on(|target| Terminator::Call {
        callee,
        name: sig.name.clone(),
        args,
        dest: Place::local(Local::RETURN),
        target,
        on_error,
        range: TextRange::default(),
    });
    // Where it returns, its `ensures`, of the result and the olds. Leaving with an error
    // checks none.
    if let Some(f) = &fns
        && let Some(func) = f.ensures
    {
        let wanted = mono.items().fns[func].params.get(f.ensures_params.len());
        let ret = g.body.locals[0].ty.clone();
        let result = match wanted.map(|p| &p.ty) {
            Some(Ty::Ref(..)) if !matches!(ret, Ty::Ref(..)) => {
                let r = g.value(
                    Ty::reference(false, ret),
                    Rvalue::Ref(false, Place::local(Local::RETURN)),
                );
                Operand::Move(Place::local(r))
            }
            _ => Operand::Copy(Place::local(Local::RETURN)),
        };
        let more = [result]
            .into_iter()
            .chain(olds.map(|o| Operand::Copy(Place::local(o))))
            .collect();
        let done = g.temp(Ty::Unit);
        g.contract_call(func, &targs, &f.ensures_params, more, done, range);
    }
    let mut body = g.finish();
    body.fails = body.raised(mono.items());
    Some(body)
}

/// What a vtable calls trait method `method` of refinement `ty` through, the trait's
/// arguments `args`, where the refinement has the trait from its base
/// ([`crate::Code::KeptThunk`], `refine.base.2`): a body of the method's arguments, which
/// calls the base's method with them, asks the refinement's predicate of what `self` points
/// to (the prelude's `__inherited`), traps if it does not hold, and gives the method's
/// result or fails with its error. `None` if the program has errors.
pub(crate) fn kept_thunk(mono: &Mono<'_>, ty: &Ty, method: FnId, args: &[Ty]) -> Option<Body> {
    let items = mono.items();
    let sig = &items.fns[method];
    let mut targs = vec![ty.clone()];
    targs.extend(args.iter().cloned());
    // Its arguments and result are the base's method's.
    let crate::Call::Direct(base, _) = &*mono.method(method, targs.clone()) else {
        return None;
    };
    let of = mono.code(&crate::Code::Item(base.clone()))?;
    let params: Vec<Ty> = (of.locals[1..=of.arg_count].iter())
        .map(|l| l.ty.clone())
        .collect();
    let ret = of.locals[0].ty.clone();
    let name = format!("`{}` of `{ty}` through its vtable", sig.name);
    let mut body = Body::new(name, Src::Prelude, false, ret, params.len());
    body.locals.extend(params.into_iter().map(LocalDecl::temp));
    let mut g = Glue::of(mono, body);
    let me = Place::local(ARG).deref();
    // `self` is lent again for the call, to be read after it.
    let lent = g.value(g.body.locals[1].ty.clone(), Rvalue::Ref(true, me.clone()));
    let callee = Callee::Trait {
        func: method,
        args: targs,
    };
    let mut given = vec![Operand::Move(Place::local(lent))];
    given
        .extend((2..=g.body.arg_count).map(|i| Operand::Move(Place::local(Local(i.fit::<u32>())))));
    let asked = items.prelude_fn("__inherited")?;
    // Asks the predicate of what `self` points to, in the block being filled.
    let ask = |g: &mut Glue<'_, '_>| {
        let read = g.value(
            Ty::reference(false, ty.clone()),
            Rvalue::Ref(false, Place::local(ARG).deref()),
        );
        let ok = g.temp(Ty::Bool);
        g.goes_on(|target| Terminator::Call {
            callee: Callee::Fn {
                func: asked,
                args: vec![ty.clone()],
            },
            name: "__inherited".to_string(),
            args: vec![Operand::Move(Place::local(read))],
            dest: Place::local(ok),
            target,
            on_error: None,
            range: TextRange::default(),
        });
        let block = &mut g.body.blocks[g.cur];
        block.statements.push(Statement::Assert {
            cond: Operand::Copy(Place::local(ok)),
            expected: true,
            trap: crate::TrapClass::Refinement,
            range: TextRange::default(),
            parts: Vec::new(),
        });
        block.spans.push(TextRange::default());
        block.nodes.push(0);
    };
    // Its error, if it can fail, is raised again as it is, once the value is asked: the
    // method may have changed it before it failed.
    let fails = mono.fails(&callee);
    let on_error = (fails != Ty::Never).then(|| {
        let error = g.temp(fails.clone());
        let failed = g.block();
        let cur = std::mem::replace(&mut g.cur, failed.index());
        ask(&mut g);
        g.end(Terminator::Fail(Operand::Move(Place::local(error))));
        g.cur = cur;
        (Place::local(error), failed)
    });
    // And where the method is left by unwinding (an `escape` through it, its task
    // cancelled): the value is asked on that way out too.
    let unwinding = g.cleanup(|g| ask(g));
    let outer = std::mem::replace(&mut g.unwind, unwinding);
    g.goes_on(|target| Terminator::Call {
        callee,
        name: sig.name.clone(),
        args: given,
        dest: Place::local(Local::RETURN),
        target,
        on_error,
        range: TextRange::default(),
    });
    g.unwind = outer;
    ask(&mut g);
    let mut body = g.finish();
    body.fails = body.raised(items);
    Some(body)
}

/// What C calls function `f` through where what C gives it is asked something
/// ([`crate::Code::FromC`], `ffi.refine.1`): a body of the function's parameters, which asks
/// each argument the predicate of every refined value in it and the invariants of every
/// struct, traps at the function's name if one does not hold, and then calls the function
/// with them. `None` if the program has errors.
pub(crate) fn from_c_thunk(mono: &Mono<'_>, f: FnId) -> Option<Body> {
    let sig = &mono.items().fns[f];
    let of = mono.code(&crate::Code::Item(crate::Instance::new(
        moddil_sema::Item::Fn(f),
        Vec::new(),
    )))?;
    let params: Vec<Ty> = (of.locals[1..=of.arg_count].iter())
        .map(|l| l.ty.clone())
        .collect();
    let name = format!("`{}` called from C", sig.name);
    let ret = of.locals[0].ty.clone();
    let mut body = Body::new(name, sig.src, false, ret, params.len());
    body.locals
        .extend(params.iter().cloned().map(LocalDecl::temp));
    let mut g = Glue::of(mono, body);
    let arg = |i: usize| Place::local(Local((i + 1).fit::<u32>()));
    for (i, ty) in params.iter().enumerate() {
        g.ask_given(&arg(i), ty, sig.name_range)?;
    }
    let args = (0..params.len()).map(|i| Operand::Move(arg(i))).collect();
    g.goes_on(|target| Terminator::Call {
        callee: Callee::Fn {
            func: f,
            args: Vec::new(),
        },
        name: sig.name.clone(),
        args,
        dest: Place::local(Local::RETURN),
        target,
        on_error: None,
        range: sig.name_range,
    });
    Some(g.finish())
}

/// What a call by value of a closure of type `ty` runs, where its body is the one a call
/// through a borrow runs ([`crate::Code::CallOnce`], `expr.closure.capture.1`): a body of
/// the closure and its arguments' tuple, as the closure's is, which calls the closure through
/// a borrow, drops it (on return, where it fails and where it is left by unwinding), and
/// gives its result or fails with its error. `None` if the program has errors.
pub(crate) fn once_thunk(mono: &Mono<'_>, ty: &Ty) -> Option<Body> {
    let Ty::Closure(c) = ty else { return None };
    let items = mono.items();
    let closure = mono.code(&crate::Code::Item(crate::Instance::closure(c)))?;
    let given = closure.locals.get(2)?.ty.clone();
    let ret = closure.locals[0].ty.clone();
    // `FnMut::call_mut`, which any closure called through a borrow has.
    let tr = items.lang(moddil_sema::LangTrait::FnMut)?;
    let method = items
        .fns
        .ids()
        .find(|&f| items.trait_of(f) == Some(tr) && items.fns[f].self_kind.is_some())?;
    let name = format!("{} called by value", closure.name);
    let mut body = Body::new(name, Src::Prelude, false, ret, 2);
    body.locals.push(LocalDecl::temp(ty.clone()));
    body.locals.push(LocalDecl::temp(given.clone()));
    let mut g = Glue::of(mono, body);
    let me = Place::local(ARG);
    let lent = g.value(
        Ty::reference(true, ty.clone()),
        Rvalue::Ref(true, me.clone()),
    );
    let callee = Callee::Trait {
        func: method,
        args: vec![ty.clone(), given],
    };
    let fails = mono.fails(&callee);
    let on_error = (fails != Ty::Never).then(|| {
        let error = g.temp(fails.clone());
        let failed = g.block();
        let cur = std::mem::replace(&mut g.cur, failed.index());
        g.part(me.clone(), ty);
        g.end(Terminator::Fail(Operand::Move(Place::local(error))));
        g.cur = cur;
        (Place::local(error), failed)
    });
    let unwinding = g.cleanup(|g| g.part(me.clone(), ty));
    let outer = std::mem::replace(&mut g.unwind, unwinding);
    g.goes_on(|target| Terminator::Call {
        callee,
        name: "call_mut".to_string(),
        args: vec![
            Operand::Move(Place::local(lent)),
            Operand::Move(Place::local(Local(2))),
        ],
        dest: Place::local(Local::RETURN),
        target,
        on_error,
        range: TextRange::default(),
    });
    g.unwind = outer;
    g.part(me, ty);
    let mut body = g.finish();
    body.fails = body.raised(items);
    Some(body)
}

/// The glue's argument: the borrow of the value.
const ARG: Local = Local(1);

/// `ty`, a refined type as its base.
fn plain(items: &ItemTree, ty: &Ty) -> Ty {
    let mut t = ty.clone();
    while matches!(t, Ty::Refined(..)) {
        t = items.base(&t);
    }
    t
}

/// The type glue's argument borrows for a value of `ty`: a closure's and an anonymous impl's
/// value is the tuple of its captures, as its own body takes it.
fn view(ty: &Ty) -> Ty {
    match ty {
        Ty::Closure(c) => Ty::tuple(c.captures.to_vec()),
        Ty::Anon(a) => Ty::tuple(a.captures().to_vec()),
        t => t.clone(),
    }
}

/// A glue body being built: its blocks so far, and the one being filled.
struct Glue<'a, 'db> {
    mono: &'a Mono<'db>,
    body: Body,
    cur: usize,
    /// The prelude's `__rebias`, in rebias glue: what is done to a part in place of a drop.
    rebias: Option<FnId>,
    /// Whether it is the glue for a value an `Rc` shares, whose leaf is `__shared`.
    shared: bool,
    /// Where unwinding out of what is written next goes on: an index into the body's
    /// cleanups, the first of which resumes in the caller.
    unwind: usize,
    /// Whether what is written is cleanup code, which has none of its own: a trap while
    /// unwinding ends the program.
    cleaning: bool,
}

impl<'a, 'db> Glue<'a, 'db> {
    /// The body `name` of one argument, a `&mut` borrow of a `ty`, with its entry block to
    /// fill.
    fn new(mono: &'a Mono<'db>, name: String, ty: &Ty) -> Self {
        let mut body = Body::new(name, Src::Prelude, false, Ty::Unit, 1);
        body.locals
            .push(LocalDecl::temp(Ty::reference(true, view(ty))));
        Glue::of(mono, body)
    }

    /// The body `body`, of which there are only the locals, with its entry block to fill.
    fn of(mono: &'a Mono<'db>, body: Body) -> Self {
        let mut g = Glue {
            mono,
            body,
            cur: 0,
            rebias: None,
            shared: false,
            unwind: 0,
            cleaning: false,
        };
        g.begin();
        g
    }

    /// The entry block, to fill, and the block unwinding goes on in the caller from.
    fn begin(&mut self) {
        self.block();
        let resume = self.block();
        let block = &mut self.body.blocks[resume.index()];
        block.cleanup = true;
        block.terminator = Terminator::Resume;
        self.body.cleanups = vec![resume];
    }

    /// The body, returning from where it has come to.
    fn finish(mut self) -> Body {
        self.end(Terminator::Return);
        self.body
    }

    /// Cleanup code that `fill` writes, which then goes on where unwinding does now: the
    /// cleanup unwinding out of what is written next may be given ([`Glue::unwind`]).
    fn cleanup(&mut self, fill: impl FnOnce(&mut Self)) -> usize {
        let outer = self.body.cleanups[self.unwind];
        let (cur, cleaning) = (self.cur, self.cleaning);
        self.cleaning = true;
        let first = self.block();
        self.cur = first.index();
        fill(self);
        self.end(Terminator::Goto(outer));
        self.cur = cur;
        self.cleaning = cleaning;
        self.body.cleanups.push(first);
        self.body.cleanups.len() - 1
    }

    /// Whether unwinding out of a part's drop is given cleanup code: not in rebias glue, which
    /// calls no destructor, nor in cleanup code.
    fn guards(&self) -> bool {
        self.rebias.is_none() && !self.cleaning
    }

    /// A new block, to fill later.
    fn block(&mut self) -> BlockId {
        self.body.blocks.push(BasicBlock {
            statements: Vec::new(),
            spans: Vec::new(),
            terminator: Terminator::Unreachable,
            terminator_span: TextRange::default(),
            nodes: Vec::new(),
            terminator_node: 0,
            cleanup: self.cleaning,
        });
        BlockId(self.body.blocks.len().fit::<u32>() - 1)
    }

    /// A new local of type `ty`.
    fn temp(&mut self, ty: Ty) -> Local {
        self.body.locals.push(LocalDecl::temp(ty));
        Local(self.body.locals.len().fit::<u32>() - 1)
    }

    /// Calls `func`, a hidden function of a trait's method's contracts (`contract.trait.1`),
    /// into `dest`: given the thunk's arguments `params` (0 is `self`), each as a borrow where
    /// the function takes one of a value, and then `more`.
    fn contract_call(
        &mut self,
        func: FnId,
        targs: &[Ty],
        params: &[usize],
        more: Vec<Operand>,
        dest: Local,
        range: TextRange,
    ) {
        let sig = &self.mono.items().fns[func];
        let mut args = Vec::new();
        for (&i, want) in params.iter().zip(&sig.params) {
            let l = Local(i.fit::<u32>() + 1);
            let ty = self.body.locals[l.index()].ty.clone();
            if matches!(want.ty, Ty::Ref(..)) && !matches!(ty, Ty::Ref(..)) {
                let r = self.value(
                    Ty::reference(false, ty),
                    Rvalue::Ref(false, Place::local(l)),
                );
                args.push(Operand::Move(Place::local(r)));
            } else {
                args.push(Operand::Copy(Place::local(l)));
            }
        }
        args.extend(more);
        let name = sig.name.clone();
        self.goes_on(|target| Terminator::Call {
            callee: Callee::Fn {
                func,
                args: targs.to_vec(),
            },
            name,
            args,
            dest: Place::local(dest),
            target,
            on_error: None,
            range,
        });
    }

    /// A new local of type `ty` holding `value`.
    fn value(&mut self, ty: Ty, value: Rvalue) -> Local {
        let l = self.temp(ty);
        self.assign(l, value);
        l
    }

    /// Asks the value of `ty` at `place`, which C gave, what its type says of it, and the
    /// values in it first (`ffi.refine.1`); what does not hold traps at `range`. `None` if the
    /// prelude has not what is asked.
    fn ask_given(&mut self, place: &Place, ty: &Ty, range: TextRange) -> Option<()> {
        let items = self.mono.items();
        let (callee, name, trap) = match ty {
            Ty::Refined(..) => {
                let func = items.prelude_fn("__inherited")?;
                let args = vec![ty.clone()];
                let callee = Callee::Fn { func, args };
                (callee, "__inherited", crate::TrapClass::Refinement)
            }
            Ty::Adt(a, ..) => {
                for (i, t) in items.field_types(ty, 0).iter().enumerate() {
                    self.ask_given(&place.field(i.fit::<u32>()), t, range)?;
                }
                if !items.has_invariants(*a) {
                    return Some(());
                }
                let of = items.lang(moddil_sema::LangTrait::Invariant)?;
                let func = items.traits[of].methods.first().copied()?;
                let args = vec![ty.clone()];
                let callee = Callee::Trait { func, args };
                (callee, "__holds", crate::TrapClass::Invariant)
            }
            _ => return Some(()),
        };
        let read = self.value(
            Ty::reference(false, ty.clone()),
            Rvalue::Ref(false, place.clone()),
        );
        let ok = self.temp(Ty::Bool);
        self.goes_on(|target| Terminator::Call {
            callee,
            name: name.to_string(),
            args: vec![Operand::Move(Place::local(read))],
            dest: Place::local(ok),
            target,
            on_error: None,
            range,
        });
        let block = &mut self.body.blocks[self.cur];
        block.statements.push(Statement::Assert {
            cond: Operand::Copy(Place::local(ok)),
            expected: true,
            trap,
            range,
            parts: Vec::new(),
        });
        block.spans.push(range);
        block.nodes.push(0);
        Some(())
    }

    fn assign(&mut self, to: Local, value: Rvalue) {
        let block = &mut self.body.blocks[self.cur];
        block
            .statements
            .push(Statement::Assign(Place::local(to), value));
        block.spans.push(TextRange::default());
        block.nodes.push(0);
    }

    /// Ends the block being filled.
    fn end(&mut self, terminator: Terminator) {
        let node = if self.cleaning {
            0
        } else {
            self.unwind.fit::<u32>()
        };
        let block = &mut self.body.blocks[self.cur];
        block.terminator = terminator;
        block.terminator_node = node;
    }

    /// Ends the block being filled with the terminator `then` makes of a new block, which is
    /// filled next.
    fn goes_on(&mut self, then: impl FnOnce(BlockId) -> Terminator) {
        let next = self.block();
        self.end(then(next));
        self.cur = next.index();
    }

    /// Whether a value of `ty` needs dropping; in rebias glue, whether it can own an `Rc`.
    fn needs(&self, ty: &Ty) -> bool {
        match self.rebias {
            Some(_) if self.shared => self.mono.shares_end(ty),
            Some(_) => self.mono.holds_rc(ty),
            None => self.mono.needs_drop(ty),
        }
    }

    /// A call of function `f` with type arguments `targs`, which gives `()`, on `arg`.
    fn call(&mut self, f: FnId, targs: Vec<Ty>, name: String, arg: Operand) {
        self.goes_on(|target| Terminator::Call {
            callee: Callee::Fn {
                func: f,
                args: targs,
            },
            name,
            args: vec![arg],
            dest: Place::local(Local::RETURN),
            target,
            on_error: None,
            range: TextRange::default(),
        });
    }

    /// A `Drop` of `place`, of type `ty`; in rebias glue, a call of `__rebias` with a borrow
    /// of it.
    fn part(&mut self, place: Place, ty: &Ty) {
        match self.rebias {
            Some(f) => {
                // What an `Rc` shares is only read.
                let mutable = !self.shared;
                let borrow = Ty::reference(mutable, ty.clone());
                let at = self.value(borrow, Rvalue::Ref(mutable, place));
                let arg = Operand::Copy(Place::local(at));
                let name = if self.shared { "__shared" } else { "__rebias" };
                self.call(f, vec![ty.clone()], name.to_string(), arg);
            }
            None => self.goes_on(|target| Terminator::Drop {
                place,
                target,
                glue_only: false,
            }),
        }
    }

    /// Drops the parts of the value of type `ty` at `me` that need it.
    fn parts(&mut self, me: &Place, ty: &Ty) {
        let items = self.mono.items();
        match &plain(items, ty) {
            Ty::Tuple(ts) => self.fields(me, ts),
            Ty::Closure(c) => self.fields(me, &c.captures),
            Ty::Anon(a) => self.fields(me, &a.captures()),
            // A packed struct is an integer.
            t @ Ty::Adt(..) if items.is_packed(t) => {}
            t @ Ty::Adt(a, ..) => {
                let def = &items.adts[*a];
                if def.is_enum {
                    self.variants(me, t, def.variants.len().fit::<u32>());
                } else {
                    let ts = self.field_types(t, 0);
                    self.fields(me, &ts);
                }
            }
            Ty::Array(elem, _) | Ty::Slice(elem) => {
                if self.needs(elem) {
                    self.each(me, elem);
                }
            }
            Ty::Buf(elem) => self.buf(elem),
            Ty::Errors(members) => self.members(me, members),
            // Nothing to drop; and a `dyn` value's glue is its own type's, in its vtable.
            _ => {}
        }
    }

    /// The types of the fields of variant `v` of struct or enum `ty`.
    fn field_types(&self, ty: &Ty, v: u32) -> Vec<Ty> {
        self.mono
            .items()
            .field_types(ty, v)
            .iter()
            .map(|t| self.mono.concrete(t, &[]))
            .collect()
    }

    /// Drops the fields of `me`, of types `ts`, that need it: last first.
    fn fields(&mut self, me: &Place, ts: &[Ty]) {
        let needed: Vec<usize> = (0..ts.len()).filter(|&i| self.needs(&ts[i])).collect();
        // Unwinding out of a field's drop drops those before it, last first, each one's
        // cleanup going on in the one before's.
        let outer = self.unwind;
        let mut after = vec![outer; needed.len()];
        if self.guards() {
            for k in 1..needed.len() {
                let i = needed[k - 1];
                self.unwind = after[k - 1];
                after[k] = self.cleanup(|g| g.part(me.field(i.fit::<u32>()), &ts[i]));
            }
        }
        for (k, &i) in needed.iter().enumerate().rev() {
            self.unwind = after[k];
            self.part(me.field(i.fit::<u32>()), &ts[i]);
        }
        self.unwind = outer;
    }

    /// Drops the fields of the variant the enum at `me`, of type `ty` with `n` variants,
    /// holds.
    fn variants(&mut self, me: &Place, ty: &Ty, n: u32) {
        let mut discriminant = None;
        let mut done = Vec::new();
        for v in 0..n {
            let ts = self.field_types(ty, v);
            if !ts.iter().any(|t| self.needs(t)) {
                continue;
            }
            let d = *discriminant
                .get_or_insert_with(|| self.value(Ty::Int, Rvalue::Discriminant(me.clone())));
            let is = self.value(
                Ty::Bool,
                Rvalue::Binary(
                    BinOp::Eq,
                    Operand::Copy(Place::local(d)),
                    Operand::Const(Const::Int(i64::from(v))),
                ),
            );
            let no = self.arm(is);
            self.fields(&me.downcast(v), &ts);
            done.push(self.cur);
            self.cur = no;
        }
        self.join(done);
    }

    /// Drops the member the error set at `me`, of `members`, holds.
    fn members(&mut self, me: &Place, members: &[Ty]) {
        let mut done = Vec::new();
        for (k, m) in members.iter().enumerate() {
            let Some(adt) = m.adt() else { continue };
            if !self.needs(m) {
                continue;
            }
            let is = self.value(Ty::Bool, Rvalue::ErrorIs(me.clone(), adt));
            let no = self.arm(is);
            self.part(me.downcast(k.fit::<u32>()), m);
            done.push(self.cur);
            self.cur = no;
        }
        self.join(done);
    }

    /// Branches on `is`: the block being filled is then the one taken when it holds, and the
    /// result the one taken when it does not.
    fn arm(&mut self, is: Local) -> usize {
        let yes = self.block();
        let no = self.block();
        self.end(Terminator::SwitchBool {
            cond: Operand::Copy(Place::local(is)),
            then: yes,
            else_: no,
        });
        self.cur = yes.index();
        no.index()
    }

    /// The blocks `done` and the one being filled go on in one block, filled next.
    fn join(&mut self, done: Vec<usize>) {
        if done.is_empty() {
            return;
        }
        let join = self.block();
        for b in done {
            self.body.blocks[b].terminator = Terminator::Goto(join);
        }
        self.end(Terminator::Goto(join));
        self.cur = join.index();
    }

    /// Drops each element, an `elem`, of the array or slice at `all`, first to last.
    fn each(&mut self, all: &Place, elem: &Ty) {
        let n = self.value(Ty::Int, Rvalue::Len(all.clone()));
        let i = self.value(Ty::Int, Rvalue::Use(Operand::Const(Const::Int(0))));
        // Unwinding out of an element's drop drops the elements after it.
        let outer = self.unwind;
        let rest = self.guards().then(|| {
            self.cleanup(|g| {
                g.next(i);
                g.from(all, elem, i, n);
            })
        });
        self.unwind = rest.unwrap_or(outer);
        self.from(all, elem, i, n);
        self.unwind = outer;
    }

    /// Adds one to the index `i`.
    fn next(&mut self, i: Local) {
        self.assign(
            i,
            Rvalue::Binary(
                BinOp::Add,
                Operand::Copy(Place::local(i)),
                Operand::Const(Const::Int(1)),
            ),
        );
    }

    /// Drops the elements of `all` from the one at `i` to the `n`th, counting in `i`.
    fn from(&mut self, all: &Place, elem: &Ty, i: Local, n: Local) {
        let head = self.block();
        self.end(Terminator::Goto(head));
        self.cur = head.index();
        let more = self.value(
            Ty::Bool,
            Rvalue::Binary(
                BinOp::Lt,
                Operand::Copy(Place::local(i)),
                Operand::Copy(Place::local(n)),
            ),
        );
        let done = self.arm(more);
        self.part(all.index(i), elem);
        self.next(i);
        self.end(Terminator::Goto(head));
        self.cur = done;
    }

    /// Drops the elements of the `Buf` of `elem` the argument borrows, then gives its storage
    /// back. Rebias glue stops at the elements; on a `dyn` value it runs its vtable's.
    fn buf(&mut self, elem: &Ty) {
        let Some((as_mut_slice, free)) = self.mono.buf_fns() else {
            return;
        };
        let targs = vec![elem.clone()];
        let me = || Operand::Copy(Place::local(ARG));
        let boxed = matches!(elem, Ty::Dyn(..));
        // A `dyn` value an `Rc` shares is not looked into.
        if boxed && self.shared {
            return;
        }
        // Unwinding out of an element's drop gives the storage back still.
        let outer = self.unwind;
        if self.guards() {
            let targs = targs.clone();
            self.unwind = self.cleanup(|g| g.call(free, targs, "Buf::__free".to_string(), me()));
        }
        if boxed || self.needs(elem) {
            let slice = self.temp(Ty::reference(true, Ty::Slice(Arc::new(elem.clone()))));
            self.goes_on(|target| Terminator::Call {
                callee: Callee::Fn {
                    func: as_mut_slice,
                    args: targs.clone(),
                },
                name: "Buf::as_mut_slice".to_string(),
                args: vec![me()],
                dest: Place::local(slice),
                target,
                on_error: None,
                range: TextRange::default(),
            });
            let all = Place::local(slice).deref();
            if boxed {
                // A `Box<dyn Trait>`'s: the one value, unless it was taken out.
                let n = self.value(Ty::Int, Rvalue::Len(all.clone()));
                let has = self.value(
                    Ty::Bool,
                    Rvalue::Binary(
                        BinOp::Ne,
                        Operand::Copy(Place::local(n)),
                        Operand::Const(Const::Int(0)),
                    ),
                );
                let no = self.arm(has);
                let first = self.value(Ty::Int, Rvalue::Use(Operand::Const(Const::Int(0))));
                self.part(all.index(first), elem);
                let done = vec![self.cur];
                self.cur = no;
                self.join(done);
            } else {
                self.each(&all, elem);
            }
        }
        self.unwind = outer;
        if self.rebias.is_some() {
            return;
        }
        self.call(free, targs, "Buf::__free".to_string(), me());
    }
}
