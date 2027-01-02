//! A program's code as its runners see it: an [`Instance`] is a function, test or closure with
//! concrete type arguments, and [`Mono`] answers what only an instance can say: a type made
//! concrete ([`Mono::concrete`]), what a call runs ([`Mono::call`], a [`Call`]), what a vtable's
//! slots hold ([`Mono::slots`]) and which destructor a value's drop runs
//! ([`Mono::destructor`]). Every runner asks here, so none selects an impl or tells a callee
//! by its name itself.
//!
//! [`Code`] is a function a back end compiles: an instance, or one the compiler makes for a
//! type (its drop glue, an anonymous impl's method as a vtable calls it), whose body
//! [`Mono::code`] gives like any other.

use moddil_cast::Fit;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use moddil_sema::{
    Callee, ClosureTy, Db, FnId, Item, ItemTree, LangTrait, LangType, Owner, Program, Solver,
    TraitRef, Ty,
};
use moddil_syntax::target::Target;

use crate::intrinsic::{Builtin, Intrinsic, builtin, intrinsic};
use crate::{Body, Const, Operand, Projection, Rvalue, Statement, Terminator, mir_for};

/// A function, test or closure with the type arguments it runs with: those of its type
/// parameters (an impl's, then its own), concrete. A closure's are those of the body it is
/// written in.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Instance {
    /// The item whose body it is.
    pub item: Item,
    /// Its type arguments.
    pub targs: Vec<Ty>,
}

impl Instance {
    /// `item` with `targs`.
    pub fn new(item: Item, targs: Vec<Ty>) -> Self {
        Instance { item, targs }
    }

    /// The body of closure type `c`.
    pub fn closure(c: &ClosureTy) -> Self {
        Instance::new(Item::closure(c.owner, c.expr), c.args.to_vec())
    }
}

/// A function a back end compiles: an item's instance, or a function the compiler makes for
/// a concrete type. The key the collector reaches it by ([`crate::collect`]) and a symbol is
/// named for ([`crate::symbol`]); [`Mono::code`] is its body.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Code {
    /// A function, test or closure with its type arguments.
    Item(Instance),
    /// The drop glue of a type whose values need dropping ([`Mono::needs_drop`]): given a
    /// `&mut` borrow of a value, it runs the type's destructor, which drops the fields, or
    /// else drops its parts ([`Mono::code`]). What a `Drop` of a place of the type runs.
    Drop(Ty),
    /// The rebias glue of a type whose values can own an `Rc`: given a `&mut` borrow of a
    /// value a task was moved, it hands the task the bias of each `Rc` the value owns
    /// (`rc.task.2`; [`Mono::code`]).
    Rebias(Ty),
    /// The glue that looks through the value an `Rc` shares, of a type that can own a
    /// channel's end: given a borrow of the value of an `Rc` a task was moved, it tells the
    /// scheduler the task may use each end the value owns ([`Mono::shared`]).
    Shared(Ty),
    /// What a vtable calls method `k` of an anonymous impl's type through
    /// ([`Slot::AnonMethod`], `expr.anon-impl.2`): given `self` by borrow and the method's
    /// other arguments, as any method through a `dyn` value is, it calls the method, whose
    /// body is a closure taking the impl's value as its captures and the arguments as a tuple
    /// ([`Call::AnonMethod`]).
    AnonThunk(Ty, usize),
    /// What a vtable calls a trait's method through for a refinement that has the trait from
    /// its base ([`Slot::Kept`], `refine.base.2`): the type, the method and the trait's
    /// arguments. Given what the method is, it calls the base's and then asks the
    /// refinement's predicate of what `self` points to, which the method may have changed.
    KeptThunk(Ty, FnId, Vec<Ty>),
    /// What C calls function `f` through, one that is exported or given C as a function
    /// pointer, where what C gives it is asked something ([`Mono::from_c`], `ffi.refine.1`):
    /// it asks each argument what its type says of it, and calls the function.
    FromC(FnId),
    /// What a call by value runs of a closure, by its type, whose body is the one a call
    /// through a borrow runs: a closure that moves no capture out, and owns something to drop
    /// ([`Mono::once`], `expr.closure.capture.1`). Given the closure and its arguments' tuple
    /// as the closure's body is, it calls the body with them and then drops the closure,
    /// however the body is left.
    CallOnce(Ty),
}

/// What hands the running task the bias of the `Rc`s a value of some type owns (`rc.task.2`),
/// given a borrow of the value.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Rebias {
    /// The value is an `Rc`: the prelude's `__rc_claim`, for the type it shares. Or it is a
    /// channel's end: the prelude's `__sender_held` or `__receiver_held`, for the type the
    /// channel carries, which tells the scheduler whose the end is now.
    Claim(Instance),
    /// The type's rebias glue.
    Glue(Code),
    /// The value is a `dyn` value: the rebias glue of the type it holds, in its vtable
    /// ([`moddil_layout::vtable::MOVED`]), if that is not null.
    Dyn,
}

impl From<Instance> for Code {
    fn from(instance: Instance) -> Code {
        Code::Item(instance)
    }
}

/// What a function is to a call of it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FnKind {
    /// It has a body, which a runner may do itself if it is a [`Builtin`].
    Body(Option<Builtin>),
    /// A built-in function (`#[intrinsic]`).
    Intrinsic(Intrinsic),
    /// A C function (`ffi.extern.1`).
    Foreign,
    /// A stub mod's function, a signature only (`mod.stub.1`).
    Stub,
}

/// What a call runs, decided from its callee and the type arguments of the instance it is in.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Call {
    /// A function's body, for these type arguments; a runner may do a [`Builtin`] itself.
    Direct(Instance, Option<Builtin>),
    /// A built-in function, with the call's type arguments.
    Intrinsic(Intrinsic, Vec<Ty>),
    /// A C function (`ffi.extern.1`), in the platform's C convention.
    Foreign(FnId),
    /// A stub mod's function without a body (`mod.stub.1`): calling it traps.
    Stub(FnId),
    /// A `fn` value called (`type.fnptr.1`) with its arguments' tuple: the function it names,
    /// of these parameters and this result.
    FnPtr(Vec<Ty>, Ty),
    /// A method called through a `dyn` value: the method of the type it holds.
    Dyn {
        /// The trait's method.
        method: FnId,
        /// The call's type arguments, the first the `dyn` type: a runner that knows the type
        /// the value holds asks [`Mono::method`] with it in its place.
        targs: Vec<Ty>,
        /// The trait of the `dyn` type.
        trait_: TraitRef,
        /// The method's slot among the vtable's methods ([`moddil_layout::vtable::methods`]),
        /// if it has one.
        slot: Option<usize>,
        /// Whether the trait is a closure's (`Fn`, `FnMut`, `FnOnce`): the body behind the
        /// slot takes the arguments' tuple, and not the needs the trait's method is given
        /// after it (`expr.closure.stored.1`).
        closure: bool,
    },
    /// A closure called: its body, given its captures and its arguments' tuple; or, called
    /// by value, what runs the body and drops the captures ([`Mono::once`]).
    Closure(Code),
    /// A method an anonymous impl defines (`expr.anon-impl.2`): its closure's body, whose
    /// captures are the impl's value, given the arguments but `self` as a tuple.
    AnonMethod(Instance),
    /// A method called on an error of an error set, which has no impl of its own
    /// (`expr.closure.fails.2`): the call each member's runs, chosen by the error's type.
    ErrorSet(Vec<(Ty, Rc<Call>)>),
    /// A comparison of borrows, which compare as what they point to (`trait.borrow.eq.1`):
    /// this call, with each argument (a borrow of a borrow) read once.
    Borrowed(Rc<Call>),
    /// The built-in `Clone` of a borrow or a tuple, which no impl has: its copy is the result.
    Copy,
    /// A method called on a value of `!`, which has every trait: no such call is made, as
    /// there is no such value.
    Never,
    /// No impl has the method for the type: the checker let by code that no instance of can
    /// be made. It is an error before a back end runs ([`crate::Reached::missing`]), and in
    /// each of them.
    Missing {
        /// The trait's method.
        method: FnId,
        /// The type it is called for.
        ty: Ty,
    },
}

/// What a vtable's slot for a method holds.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Slot {
    /// Nothing: a method a `dyn` value cannot call (it has type parameters of its own, takes
    /// `self` by value, or has no body).
    None,
    /// The impl's method, or the trait's default for the type.
    Method(Instance),
    /// The type is a closure: its body, whichever of its methods is called through a borrow,
    /// and what a call by value runs ([`Mono::once`]).
    Closure(Code),
    /// A method an anonymous impl defines, by its index among them: its closure's body, which
    /// takes its captures and the arguments' tuple, so a vtable calls it through a thunk.
    AnonMethod(usize, Instance),
    /// A method of its base's that may change a refinement, which a vtable calls through a
    /// thunk that asks the predicate after it ([`Code::KeptThunk`]).
    Kept(Code),
}

/// `ty` as an instance of `program` with type arguments `targs` has it ([`Mono::concrete`]),
/// for a part of a runner that holds no [`Mono`].
pub fn concrete(db: &dyn Db, program: Program, ty: &Ty, targs: &[Ty]) -> Ty {
    // Most types a body names have no parameter and no associated type: they are as written.
    if !ty.has_param() {
        return ty.clone();
    }
    let t = Solver::new(moddil_sema::item_tree(db, program), &[]).deep(&ty.subst(targs));
    if t.any(&|x| matches!(x, Ty::Opaque(_))) {
        return moddil_sema::reveal(db, program, &t);
    }
    t
}

/// What a trait method runs for its type arguments, as found so far.
type Witnesses = HashMap<(FnId, Vec<Ty>), Rc<Call>>;

/// A program for one target, as its instances see it. It keeps what it has found: which
/// function each call of a trait's method runs for its type arguments (a witness table), and
/// what kind each function is.
pub struct Mono<'db> {
    db: &'db dyn Db,
    program: Program,
    items: &'db ItemTree,
    target: Target,
    kinds: RefCell<Vec<Option<FnKind>>>,
    methods: RefCell<Witnesses>,
    /// `Buf`'s `as_mut_slice` and `__free`, which drop glue calls, once found.
    buf_fns: std::cell::OnceCell<Option<(FnId, FnId)>>,
    /// Whether each type asked about can own an `Rc`.
    holds_rc: RefCell<HashMap<Ty, bool>>,
    shares_end: RefCell<HashMap<Ty, bool>>,
    /// Each body asked for ([`Mono::code`]).
    bodies: RefCell<HashMap<Code, Option<Rc<Body>>>>,
    /// The checks removed from those bodies, and those left ([`Mono::elided`]).
    elided: std::cell::Cell<crate::Elided>,
    /// Whether small bodies are put into their callers (`crate::inline`).
    inlines: bool,
    /// For each instance asked whether it is one put into its callers ([`Mono::small`]): its
    /// body as it is before anything is put into it, if it is.
    small: RefCell<HashMap<Instance, Option<Rc<Body>>>>,
    /// The bodies made to ask that which are not, until [`Mono::code`] takes them.
    made: RefCell<HashMap<Instance, Body>>,
}

impl<'db> Mono<'db> {
    /// `program`, compiled for `target`: its `if const` branches on the target are decided
    /// (`comptime.target.1`).
    pub fn new(db: &'db dyn Db, program: Program, target: Target) -> Self {
        let items = moddil_sema::item_tree(db, program);
        Mono {
            db,
            program,
            items,
            target,
            kinds: RefCell::new(vec![None; items.fns.len()]),
            methods: RefCell::default(),
            buf_fns: std::cell::OnceCell::new(),
            holds_rc: RefCell::default(),
            shares_end: RefCell::default(),
            bodies: RefCell::default(),
            elided: std::cell::Cell::default(),
            inlines: true,
            small: RefCell::default(),
            made: RefCell::default(),
        }
    }

    /// The same, with every call left a call: no body is put into its callers
    /// (`crate::inline`). For a back end that lowers each function as one of its own and
    /// tells a trap's place by the function it is in.
    #[must_use]
    pub fn with_calls_kept(mut self) -> Self {
        self.inlines = false;
        self
    }

    /// The program's items.
    pub fn items(&self) -> &'db ItemTree {
        self.items
    }

    /// The database and the program.
    pub(crate) fn db(&self) -> &'db dyn Db {
        self.db
    }

    pub(crate) fn program(&self) -> Program {
        self.program
    }

    /// The target.
    pub fn target(&self) -> Target {
        self.target
    }

    /// The MIR of `item`'s body for the target ([`mir_for`]), if the program has no errors:
    /// the one body every instance of it shares, whose drops are elaborated for whatever its
    /// type parameters are.
    pub fn body(&self, item: Item) -> Option<&'db Body> {
        mir_for(
            self.db,
            Owner::new(self.db, self.program, item),
            self.target,
        )
        .as_ref()
    }

    /// Whether the program installs an allocator (`alloc.with.1`): compiled code then makes,
    /// grows and frees a `Buf`'s storage through the prelude's `__heap_*`
    /// ([`crate::Helper`]).
    pub fn installs_alloc(&self) -> bool {
        *moddil_sema::installs_alloc(self.db, self.program)
    }

    /// The checks the bodies given so far ([`Mono::code`]) had that their own conditions
    /// prove, which were removed, and those left (`crate::proven`).
    pub fn elided(&self) -> crate::Elided {
        self.elided.get()
    }

    /// The body of `code` for the target, as a back end lowers it, built the first time it
    /// is asked for and kept: an instance's (`Mono::instance`), or a type's drop or rebias
    /// glue (`crate::glue`). Its types are its own: none holds a type parameter or an
    /// associated type, which a debug build checks ([`crate::Phase::Instance`]). `None` if
    /// the program has errors.
    pub fn code(&self, code: &Code) -> Option<Rc<Body>> {
        if let Some(known) = self.bodies.borrow().get(code) {
            return known.clone();
        }
        let mut body = match code {
            Code::Item(instance) => self.own(instance).map(|mut body| {
                crate::marks::put_in(self, instance, &mut body, self.inlines);
                body
            }),
            Code::Drop(ty) => Some(crate::glue::drop_glue(self, ty)),
            Code::Rebias(ty) => Some(crate::glue::rebias_glue(self, ty)),
            Code::Shared(ty) => Some(crate::glue::shared_glue(self, ty)),
            Code::AnonThunk(ty, k) => crate::glue::anon_thunk(self, ty, *k),
            Code::KeptThunk(ty, method, args) => crate::glue::kept_thunk(self, ty, *method, args),
            Code::FromC(f) => crate::glue::from_c_thunk(self, *f),
            Code::CallOnce(ty) => crate::glue::once_thunk(self, ty),
        };
        if let Some(body) = &mut body {
            let mut elided = self.elided.get();
            elided += crate::proven::elide(self, body);
            self.elided.set(elided);
            // The marks the pass read make no code (`crate::marks`).
            crate::marks::finish(body, crate::proven::verifying());
        }
        if let Some(body) = &body {
            crate::validate::debug_validate(self.db, self.program, body, crate::Phase::Instance);
        }
        let body = body.map(Rc::new);
        self.bodies.borrow_mut().insert(code.clone(), body.clone());
        body
    }

    /// The body of `instance` as it is before anything is put into it, if it is one put into
    /// its callers (`crate::inline`: a rule on the body), found once.
    pub(crate) fn small(&self, instance: &Instance) -> Option<Rc<Body>> {
        if let Some(known) = self.small.borrow().get(instance) {
            return known.clone();
        }
        // The body its instances share says enough of most: whose code it is, and that it
        // is too long (an instance's has the blocks of its drops besides).
        let tracked = |b: &Body| b.track_caller || !b.src.is_file();
        let short = |b: &Body| {
            b.blocks.iter().filter(|b| !b.cleanup).count() <= 4 * crate::inline::MAX_BLOCKS
        };
        let may = (self.body(instance.item)).is_some_and(|b| tracked(b) && short(b));
        let body = if may { self.instance(instance) } else { None };
        // A body put into its callers has no marks (`crate::marks`): none is read there.
        let unmarked = |body: &Body| {
            let mut body = body.clone();
            crate::marks::drop_all(&mut body);
            body
        };
        let small = match body {
            Some(body) if crate::marks::any(&body) => {
                let without = unmarked(&body);
                if crate::inline::small(&without) {
                    Some(Rc::new(without))
                } else {
                    self.made.borrow_mut().insert(instance.clone(), body);
                    None
                }
            }
            Some(body) if crate::inline::small(&body) => Some(Rc::new(body)),
            Some(body) => {
                self.made.borrow_mut().insert(instance.clone(), body);
                None
            }
            None => None,
        };
        self.small
            .borrow_mut()
            .insert(instance.clone(), small.clone());
        small
    }

    /// The checks the body of `instance`, an item's, is left with once those its conditions
    /// prove are removed, each with why it was left (`moddil perf checks`): what
    /// [`Mono::code`] does to the body, on a copy of its own. `None` if the program has
    /// errors.
    pub fn checks_left(&self, instance: &Instance) -> Option<Vec<crate::Left>> {
        let mut body = self.instance(instance)?;
        crate::marks::put_in(self, instance, &mut body, self.inlines);
        Some(crate::proven::left(self, &body))
    }

    /// The checks removed from the body of `instance`, an item's, because of what a function
    /// it calls ensures (`moddil perf checks`), each with the clauses that prove it. `None`
    /// if the program has errors.
    pub fn checks_ensured(&self, instance: &Instance) -> Option<Vec<crate::Ensured>> {
        let mut body = self.instance(instance)?;
        crate::marks::put_in(self, instance, &mut body, self.inlines);
        Some(crate::proven::ensured(self, &body))
    }

    /// The body of `instance` as [`Mono::instance`] gives it, made once where it was made
    /// to ask whether it is small.
    fn own(&self, instance: &Instance) -> Option<Body> {
        if let Some(Some(body)) = self.small.borrow().get(instance) {
            return Some((**body).clone());
        }
        if let Some(body) = self.made.borrow_mut().remove(instance) {
            return Some(body);
        }
        self.instance(instance)
    }

    /// The MIR of `instance`'s body for the target, written in its own types: each type the
    /// item's body names (a local's, a conversion's, a callee's type arguments) as the
    /// instance has it ([`Mono::concrete`]), so a call's callee resolves with no type
    /// arguments ([`Mono::call`]). Its drops are elaborated for those types: a local whose
    /// type has nothing to drop there has no drop and no drop flag, and the drop of `self`'s
    /// fields that ends a destructor is the drops of the fields that need one, so no `Drop`
    /// of it is of the fields alone. A call has an error edge only if it can fail: one whose
    /// error is `!` in the instance has none.
    fn instance(&self, instance: &Instance) -> Option<Body> {
        let owner = Owner::new(self.db, self.program, instance.item);
        let mut body = crate::mir(self.db, owner).clone()?;
        crate::build::decide_targets(self.items, &mut body, &self.target);
        // The locals as the item's instances share them, for the members its places view
        // their error sets as.
        let shared: Option<Vec<Ty>> = body
            .locals
            .iter()
            .any(|l| l.ty.has_param() && l.ty.any(&|t| matches!(t, Ty::Errors(_))))
            .then(|| body.locals.iter().map(|l| l.ty.clone()).collect());
        body.each_type_mut(&mut |t| {
            if t.has_param() {
                *t = self.concrete(t, &instance.targs);
            }
        });
        if let Some(shared) = shared {
            self.view_members(&mut body, &shared, &instance.targs);
        }
        // What a trait's function left is of its type where the type is no refinement
        // (`refine.base.2`): nothing is asked.
        let inherited = self.items.prelude_fn("__inherited");
        for block in &mut body.blocks {
            if let Terminator::Call {
                callee: Callee::Fn { func, args },
                dest,
                target,
                ..
            } = &block.terminator
                && Some(*func) == inherited
                && !matches!(args.first(), Some(Ty::Refined(..)))
            {
                let (dest, target) = (dest.clone(), *target);
                block.statements.push(Statement::Assign(
                    dest,
                    Rvalue::Use(Operand::Const(Const::Bool(true))),
                ));
                block.spans.push(block.terminator_span);
                block.nodes.push(block.terminator_node);
                block.terminator = Terminator::Goto(target);
            }
        }
        // A call that cannot fail here (its callee's errors are `!` for these types, or
        // where its error goes is) has no error edge: it goes, with the blocks only it reached.
        let mut pruned = false;
        for b in 0..body.blocks.len() {
            if let Terminator::Call {
                callee,
                on_error: Some((error, _)),
                ..
            } = &body.blocks[b].terminator
                && (body.place_ty(self.items, error) == Ty::Never
                    || self.fails(callee) == Ty::Never)
                && let Terminator::Call { on_error, .. } = &mut body.blocks[b].terminator
            {
                *on_error = None;
                pruned = true;
            }
        }
        if pruned {
            crate::build::empty_unreached(&mut body);
        }
        // What it raises, for these types and this target.
        body.fails = body.raised(self.items);
        let mut solver = Solver::new(self.items, &[]);
        // A field's type may name an associated type of its struct's arguments.
        let mut needs_drop = |t: &Ty| solver.needs_drop(&self.concrete(t, &[]));
        crate::elaborate::elaborate(self.items, &mut body, &mut needs_drop, true);
        crate::reuse::reuse(self.items, &mut body, &mut || self.installs_alloc());
        Some(body)
    }

    /// Has each place of `body`, an instance's whose locals had the types `shared` before
    /// they were made concrete for `targs`, view an error set as the member it viewed it as
    /// there (`err.set.2`). A set that names an associated type (`F::Fails | Trapped`) is
    /// another set in an instance: its members are in another order, there are more of them
    /// (`F::Fails` is a set), or it is the member alone (`F::Fails` is `!`, or that member),
    /// which is then viewed as it is.
    fn view_members(&self, body: &mut Body, shared: &[Ty], targs: &[Ty]) {
        let own: Vec<Ty> = body.locals.iter().map(|l| l.ty.clone()).collect();
        body.each_place_mut(&mut |place| {
            let local = place.local.index();
            if !shared[local].has_param()
                || !place
                    .projection
                    .iter()
                    .any(|p| matches!(p, Projection::Downcast(_)))
            {
                return;
            }
            // The place's type so far, there and here.
            let (mut was, mut is) = (shared[local].clone(), own[local].clone());
            let (mut was_variant, mut is_variant) = (0, 0);
            let mut k = 0;
            while k < place.projection.len() {
                let proj = place.projection[k];
                if let (Projection::Downcast(m), Ty::Errors(members)) = (proj, &was)
                    && let Some(member) = members.get(m as usize).cloned()
                {
                    let here = self.concrete(&member, targs);
                    match &is {
                        Ty::Errors(members) => {
                            let Some(at) = members
                                .iter()
                                .position(|t| *t == here)
                                .or_else(|| members.iter().position(|t| t.adt() == here.adt()))
                            else {
                                return;
                            };
                            place.projection[k] = Projection::Downcast(at.fit::<u32>());
                            is = members[at].clone();
                            k += 1;
                        }
                        // The set is its one member here.
                        _ => {
                            place.projection.remove(k);
                        }
                    }
                    was = member;
                    continue;
                }
                let (Some(a), Some(b)) = (
                    Body::project(self.items, &was, &mut was_variant, &proj),
                    Body::project(self.items, &is, &mut is_variant, &proj),
                ) else {
                    return;
                };
                (was, is) = (a, b);
                k += 1;
            }
        });
    }

    /// What hands the running task the bias of the `Rc`s a value of concrete type `ty` owns
    /// (`rc.task.2`): `None` for a type that cannot own one. It is what a call of the
    /// prelude's `__rebias` for `ty` runs, and what a back end runs on a value a task is
    /// moved.
    pub fn rebias(&self, ty: &Ty) -> Option<Rebias> {
        if !self.holds_rc(ty) {
            return None;
        }
        if matches!(ty, Ty::Refined(..)) {
            return self.rebias(&self.items.plain(ty));
        }
        if let Some(shared) = self.rc_of(ty) {
            let claim = crate::Helper::RcClaim.func(self.items)?;
            return Some(Rebias::Claim(Instance::new(Item::Fn(claim), vec![shared])));
        }
        if matches!(ty, Ty::Dyn(..)) {
            return Some(Rebias::Dyn);
        }
        if let Some((held, carried)) = self.end_of(ty) {
            let held = held.func(self.items)?;
            return Some(Rebias::Claim(Instance::new(Item::Fn(held), vec![carried])));
        }
        Some(Rebias::Glue(Code::Rebias(ty.clone())))
    }

    /// What tells the scheduler whose a channel's end is, and the type the channel carries,
    /// if `ty` is a `Sender` or a `Receiver`, or a borrow of one (what a task's closure
    /// captures of an end its scope's owner keeps).
    fn end_of(&self, ty: &Ty) -> Option<(crate::Helper, Ty)> {
        use crate::Helper::{ReceiverHeld, ReceiverLent, SenderHeld, SenderLent};
        let (lent, end) = match ty {
            Ty::Ref(_, t) => (true, self.items.plain(t)),
            t => (false, self.items.plain(t)),
        };
        let Ty::Adt(a, _, args) = &end else {
            return None;
        };
        let held = if Some(*a) == self.items.lang(LangType::Sender) {
            if lent { SenderLent } else { SenderHeld }
        } else if Some(*a) == self.items.lang(LangType::Receiver) {
            if lent { ReceiverLent } else { ReceiverHeld }
        } else {
            return None;
        };
        Some((held, args.first()?.clone()))
    }

    /// What tells the scheduler of the channel ends in a value of concrete type `ty` that an
    /// `Rc` a task was moved shares, given a borrow of the value: `None` for a type that can
    /// own none there. It is what a call of the prelude's `__shared` for `ty` runs, which
    /// `__rc_claim` makes on the value of its `Rc`.
    pub fn shared(&self, ty: &Ty) -> Option<Rebias> {
        use crate::Helper::{ReceiverHeld, ReceiverShared, SenderHeld, SenderShared};
        if !self.shares_end(ty) {
            return None;
        }
        Some(match self.end_of(ty) {
            Some((SenderHeld, carried)) => {
                let f = SenderShared.func(self.items)?;
                Rebias::Claim(Instance::new(Item::Fn(f), vec![carried]))
            }
            Some((ReceiverHeld, carried)) => {
                let f = ReceiverShared.func(self.items)?;
                Rebias::Claim(Instance::new(Item::Fn(f), vec![carried]))
            }
            _ => Rebias::Glue(Code::Shared(ty.clone())),
        })
    }

    /// Whether a value of concrete type `ty` that an `Rc` shares can own a channel's end
    /// where nothing changes it while it is shared: in its fields, its elements and a
    /// closure's captures, and not through a borrow, a raw pointer, another `Rc`, a `dyn`
    /// value or an `UnsafeCell`, whose value a task may be changing.
    pub fn shares_end(&self, ty: &Ty) -> bool {
        if let Some(&known) = self.shares_end.borrow().get(ty) {
            return known;
        }
        let items = self.items;
        let cell = items.core_item("cell", "UnsafeCell");
        let mut seen = std::collections::HashSet::new();
        let mut todo = vec![ty.clone()];
        let mut found = false;
        while let Some(t) = todo.pop() {
            if !seen.insert(t.clone()) {
                continue;
            }
            match &t {
                Ty::Ref(..) | Ty::Dyn(..) => {}
                Ty::Adt(a, ..)
                    if self.rc_of(&t).is_some() || cell == Some(moddil_sema::Def::Adt(*a)) => {}
                _ if self.end_of(&t).is_some() => {
                    found = true;
                    break;
                }
                t => self.held_by_value(t, &mut todo),
            }
        }
        self.shares_end.borrow_mut().insert(ty.clone(), found);
        found
    }

    /// Whether a call of trait method `method` through a `dyn` value's vtable is of a
    /// function that returns a status: whether the trait declares that the method can fail
    /// (with whatever errors, as a closure's `call` is declared to). The vtable does not say
    /// what each slot's code can do, so the caller and the code agree by the declaration.
    pub fn slot_fails(&self, method: FnId) -> bool {
        self.items.fns[method].fails != Ty::Never
    }

    /// Puts in `to` the types of what a value of concrete type `ty` holds by value: its fields,
    /// in any variant, its elements, a closure's captures, a refined type's base. Nothing of a
    /// packed struct, which is an integer, nor of one with a `dyn` last field.
    fn held_by_value(&self, ty: &Ty, to: &mut Vec<Ty>) {
        let items = self.items;
        match ty {
            Ty::Tuple(ts) | Ty::Errors(ts) => to.extend(ts.iter().cloned()),
            Ty::Closure(c) => to.extend(c.captures.iter().cloned()),
            Ty::Anon(a) => to.extend(a.captures().iter().cloned()),
            Ty::Refined(..) => to.push(items.base(ty)),
            Ty::Array(elem, _) | Ty::Buf(elem) => to.push((**elem).clone()),
            Ty::Adt(a, ..) if !items.is_packed(ty) && !moddil_layout::unsized_adt(items, ty) => {
                let variants = items.adts[*a].variants.len().max(1);
                for v in 0..variants {
                    let fields = items.field_types(ty, v.fit::<u32>());
                    to.extend(fields.iter().map(|f| self.concrete(f, &[])));
                }
            }
            _ => {}
        }
    }

    /// Whether `code`'s function returns a status (0, or 2 with its error written where it
    /// is told) before its result. One that can fail does; a function, a method or a closure
    /// that cannot does not, whatever it is declared to do: a call that names it is the
    /// common one, and a vtable's slot whose calls expect a status has a second form of it,
    /// whose status is always 0 ([`crate::Reached::in_slot`]). An anonymous impl's method is
    /// only ever called through a vtable, so its thunk has its slot's convention.
    pub fn returns_status(&self, code: &Code) -> bool {
        let Some(body) = self.code(code) else {
            return false;
        };
        body.can_fail()
            || match code {
                Code::AnonThunk(Ty::Anon(a), k) => {
                    a.methods.get(*k).is_some_and(|(m, _)| self.slot_fails(*m))
                }
                Code::KeptThunk(_, method, _) => self.slot_fails(*method),
                _ => false,
            }
    }

    /// The type `ty` shares, if it is an `Rc`.
    fn rc_of(&self, ty: &Ty) -> Option<Ty> {
        match ty {
            Ty::Adt(a, _, args) if Some(*a) == self.items.lang(LangType::Rc) => {
                args.first().cloned()
            }
            _ => None,
        }
    }

    /// Whether a value of concrete type `ty` can own an `Rc` or a channel's end (not through
    /// a borrow or a raw pointer; a `dyn` value it owns may), or has a borrow of an end itself:
    /// whether rebias glue has anything to do for it.
    pub fn holds_rc(&self, ty: &Ty) -> bool {
        if let Some(&known) = self.holds_rc.borrow().get(ty) {
            return known;
        }
        // What can be reached from `ty` is found afresh, so a type that contains itself
        // (through a `Box`) is not taken for one without an `Rc` while it is looked into.
        let mut seen = std::collections::HashSet::new();
        let mut todo = vec![ty.clone()];
        let mut found = false;
        while let Some(t) = todo.pop() {
            if !seen.insert(t.clone()) {
                continue;
            }
            // A `dyn` value may hold a type that does.
            let unknown = matches!(t, Ty::Dyn(..));
            if unknown || self.end_of(&t).is_some() || self.rc_of(&t).is_some() {
                found = true;
                break;
            }
            self.held_by_value(&t, &mut todo);
        }
        self.holds_rc.borrow_mut().insert(ty.clone(), found);
        found
    }

    /// Whether dropping a value of concrete type `ty` may run code: whether it has drop glue.
    pub fn needs_drop(&self, ty: &Ty) -> bool {
        Solver::new(self.items, &[]).needs_drop(ty)
    }

    /// The prelude's `Buf::as_mut_slice` and `Buf::__free`.
    pub(crate) fn buf_fns(&self) -> Option<(FnId, FnId)> {
        *self.buf_fns.get_or_init(|| {
            let of = |name: &str| {
                self.items.fns.ids().find(|&f| {
                    let sig = &self.items.fns[f];
                    sig.name == name && matches!(intrinsic(self.items, f), Some(Intrinsic::Buf(_)))
                })
            };
            Some((of("as_mut_slice")?, of("__free")?))
        })
    }

    /// `ty` as an instance with type arguments `targs` has it: its type parameters replaced,
    /// its associated types resolved, and a trait's method's `impl Trait` result as the impl
    /// for its `Self` gives it (`type.impl.ret.3`).
    pub fn concrete(&self, ty: &Ty, targs: &[Ty]) -> Ty {
        concrete(self.db, self.program, ty, targs)
    }

    /// `ty` with each opaque result type in it as the type its function gives
    /// (`type.impl.ret.1`).
    pub(crate) fn revealed(&self, ty: &Ty) -> Ty {
        moddil_sema::reveal(self.db, self.program, ty)
    }

    /// The errors a call of `callee` can fail with, its type arguments concrete (as an
    /// instance's body has them): an error type, an error set, or `!` for a call that cannot
    /// fail. (An isolated `scope`'s `Trapped` is among them whether or not the call is
    /// isolated.)
    pub fn fails(&self, callee: &Callee) -> Ty {
        let fx = moddil_sema::effects(self.db, self.program);
        let Some(fx) = fx.fns.get(callee.func()) else {
            return Ty::Never;
        };
        if fx.fails == Ty::Never {
            return Ty::Never;
        }
        let fails = fx.fails.subst(callee.args());
        if fails.any(&|t| matches!(t, Ty::Assoc(_))) {
            return Solver::new(self.items, &[]).deep(&fails);
        }
        fails
    }

    /// What function `f` is to a call of it.
    pub fn kind(&self, f: FnId) -> FnKind {
        if let Some(k) = self.kinds.borrow()[f.index()] {
            return k;
        }
        let sig = &self.items.fns[f];
        let kind = if sig.is_c() {
            FnKind::Foreign
        } else if let Some(which) = intrinsic(self.items, f) {
            FnKind::Intrinsic(which)
        } else if sig.has_body {
            FnKind::Body(builtin(self.items, f))
        } else {
            FnKind::Stub
        };
        self.kinds.borrow_mut()[f.index()] = Some(kind);
        kind
    }

    /// What a call of `callee` runs in an instance with type arguments `targs`.
    pub fn call(&self, callee: &Callee, targs: &[Ty]) -> Rc<Call> {
        let args: Vec<Ty> = callee
            .args()
            .iter()
            .map(|t| self.concrete(t, targs))
            .collect();
        match callee {
            Callee::Fn { func, .. } => Rc::new(self.function(*func, args)),
            Callee::Trait { func, .. } => self.method(*func, args),
        }
    }

    /// What a call of function `f` (not a trait's method to resolve) with the concrete type
    /// arguments `targs` runs.
    pub fn function(&self, f: FnId, targs: Vec<Ty>) -> Call {
        // What a trait's function left of a refinement is asked its predicate
        // (`refine.base.2`): the prelude's `__inherited` of one is its `__refined`.
        if matches!(targs.first(), Some(Ty::Refined(..)))
            && self.items.prelude_fn("__inherited") == Some(f)
            && let Some(refined) = self.items.prelude_fn("__refined")
        {
            return Call::Direct(Instance::new(Item::Fn(refined), targs), None);
        }
        match self.kind(f) {
            FnKind::Foreign => Call::Foreign(f),
            FnKind::Stub => Call::Stub(f),
            FnKind::Intrinsic(which) => Call::Intrinsic(which, targs),
            FnKind::Body(does) => Call::Direct(Instance::new(Item::Fn(f), targs), does),
        }
    }

    /// What a call of trait method `method` with the concrete type arguments `targs` (`Self`,
    /// the trait's, then the method's own) runs: found once for each.
    pub fn method(&self, method: FnId, targs: Vec<Ty>) -> Rc<Call> {
        let key = (method, targs);
        if let Some(found) = self.methods.borrow().get(&key) {
            return found.clone();
        }
        let found = Rc::new(self.resolve(method, &key.1));
        self.methods.borrow_mut().insert(key, found.clone());
        found
    }

    fn resolve(&self, method: FnId, targs: &[Ty]) -> Call {
        let items = self.items;
        let of = |keys: &[LangTrait]| {
            let t = items.trait_of(method);
            t.is_some() && keys.iter().any(|&k| items.lang(k) == t)
        };
        let with_self = |self_ty: &Ty| {
            let mut args = targs.to_vec();
            args[0] = self_ty.clone();
            args
        };
        match &targs[0] {
            Ty::FnPtr(params, ret) => Call::FnPtr(params.to_vec(), (**ret).clone()),
            Ty::Dyn(tr, _) => Call::Dyn {
                method,
                targs: targs.to_vec(),
                trait_: tr.clone(),
                slot: moddil_layout::vtable::methods(items, &targs[0], tr)
                    .iter()
                    .position(|(m, _)| *m == method),
                closure: [LangTrait::Fn, LangTrait::FnMut, LangTrait::FnOnce]
                    .iter()
                    .any(|&k| items.lang(k) == Some(tr.trait_)),
            },
            Ty::Errors(members) => Call::ErrorSet(
                members
                    .iter()
                    .map(|m| (m.clone(), self.method(method, with_self(m))))
                    .collect(),
            ),
            Ty::Ref(_, inner)
                if of(&[
                    LangTrait::PartialEq,
                    LangTrait::Eq,
                    LangTrait::PartialOrd,
                    LangTrait::Ord,
                ]) =>
            {
                Call::Borrowed(self.method(method, with_self(inner)))
            }
            // A method it leaves out is the trait's default, for the impl's type.
            Ty::Anon(a) => match a.methods.iter().find(|(m, _)| *m == method) {
                Some((_, Ty::Closure(c))) => Call::AnonMethod(Instance::closure(c)),
                _ => self.function(method, targs.to_vec()),
            },
            // A call of the closure, not another trait's method of it (`Clone::clone`).
            Ty::Closure(c) if of(&[LangTrait::FnOnce]) => Call::Closure(self.once(c)),
            Ty::Closure(c) if of(&[LangTrait::Fn, LangTrait::FnMut]) => {
                Call::Closure(Code::Item(Instance::closure(c)))
            }
            _ => self.of_impl(method, targs),
        }
    }

    /// What a call of trait method `method` runs by the impl for its `Self` alone (the first
    /// of `targs`), whatever kind of type that is: the impl's method, or the trait's default.
    /// [`Mono::method`] asks this of a type that is not called in a way of its own; a runner
    /// asks it of a `dyn` type whose value does not say what it holds.
    pub fn of_impl(&self, method: FnId, targs: &[Ty]) -> Call {
        match self.items.impl_call(method, &targs[0], targs) {
            Some((f, all)) => self.function(f, all),
            None if matches!(targs[0], Ty::Never) => Call::Never,
            None if self.items.trait_of(method) == self.items.lang(LangTrait::Clone)
                && Solver::new(self.items, &[]).is_copy(&targs[0]) =>
            {
                Call::Copy
            }
            None => Call::Missing {
                method,
                ty: targs[0].clone(),
            },
        }
    }

    /// The `const` item a use of `callee` reads in an instance with type arguments `targs`,
    /// with its own instance's type arguments: a trait's const is the one of the impl for the
    /// type it is read for (`comptime.static.1`). `None` if the type has none.
    pub fn constant(&self, callee: &Callee, targs: &[Ty]) -> Option<(FnId, Vec<Ty>)> {
        let args: Vec<Ty> = callee
            .args()
            .iter()
            .map(|t| self.concrete(t, targs))
            .collect();
        match callee {
            Callee::Fn { func, .. } => Some((*func, args)),
            Callee::Trait { func, .. } => match &*self.method(*func, args) {
                Call::Direct(
                    Instance {
                        item: Item::Fn(f),
                        targs,
                    },
                    _,
                ) => Some((*f, targs.clone())),
                _ => None,
            },
        }
    }

    /// What each method slot of the vtable of `ty` for `tr` holds, in the vtable's order
    /// ([`moddil_layout::vtable::methods`]).
    pub fn slots(&self, ty: &Ty, tr: &TraitRef) -> Vec<Slot> {
        let items = self.items;
        moddil_layout::vtable::methods(items, ty, tr)
            .iter()
            .map(|(m, t)| match ty {
                Ty::Closure(c) if items.trait_of(*m) == items.lang(LangTrait::FnOnce) => {
                    Slot::Closure(self.once(c))
                }
                Ty::Closure(c) => Slot::Closure(Code::Item(Instance::closure(c))),
                // Each method it defines, or the trait's default for it.
                Ty::Anon(a) => match a.methods.iter().position(|(f, _)| f == m) {
                    Some(k) => match &a.methods[k].1 {
                        Ty::Closure(c) => Slot::AnonMethod(k, Instance::closure(c)),
                        _ => Slot::None,
                    },
                    None if items.fns[*m].has_body => {
                        let mut args = vec![ty.clone()];
                        args.extend(t.args.iter().cloned());
                        Slot::Method(Instance::new(Item::Fn(*m), args))
                    }
                    None => Slot::None,
                },
                _ => {
                    let sig = &items.fns[*m];
                    // Only a method that takes `self` by borrow, with no type parameters of
                    // its own, is called through a `dyn` borrow.
                    if sig.generics.params.len() > sig.generics.parent as usize {
                        return Slot::None;
                    }
                    let Some((f, parent)) = Solver::new(items, &[]).impl_method(*m, ty, t) else {
                        return Slot::None;
                    };
                    if !matches!(self.kind(f), FnKind::Body(_)) {
                        return Slot::None;
                    }
                    match self.body(Item::Fn(f)) {
                        Some(body)
                            if body.arg_count > 0 && matches!(body.locals[1].ty, Ty::Ref(..)) =>
                        {
                            match self.kept(*m, ty, &t.args) {
                                Some(thunk) => Slot::Kept(thunk),
                                None => Slot::Method(Instance::new(Item::Fn(f), parent)),
                            }
                        }
                        _ => Slot::None,
                    }
                }
            })
            .collect()
    }

    /// What a call by value of a closure of type `c` runs (`FnOnce::call_once`, a task's
    /// closure): its body, if that owns its captures (it moves one out, so it is only ever
    /// called so) or they need no dropping; else what calls the body and then drops them
    /// ([`Code::CallOnce`]), as the body is the one a call through a borrow runs, which
    /// leaves them (`expr.closure.capture.1`).
    pub fn once(&self, c: &ClosureTy) -> Code {
        let ty = Ty::Closure(std::sync::Arc::new(c.clone()));
        if c.kind == moddil_sema::ClosureKind::FnOnce || !self.needs_drop(&ty) {
            Code::Item(Instance::closure(c))
        } else {
            Code::CallOnce(ty)
        }
    }

    /// What C calls function `f` through: the function, or what asks the arguments C gives it
    /// first ([`Code::FromC`], `ffi.refine.1`), where a parameter's type is one that is asked.
    pub fn from_c(&self, f: FnId) -> Code {
        let params = &self.items.fns[f].params;
        if params.iter().any(|p| self.items.asked_of_c(&p.ty)) {
            return Code::FromC(f);
        }
        Code::Item(Instance::new(Item::Fn(f), Vec::new()))
    }

    /// The thunk a `dyn` value of type `ty` calls trait method `method` through, the trait's
    /// arguments `args`, if it needs one (`refine.base.2`): `ty` is a refinement that has
    /// the trait from its base, and the method takes `&mut self`, so it may leave a value
    /// the predicate does not hold of.
    pub fn kept(&self, method: FnId, ty: &Ty, args: &[Ty]) -> Option<Code> {
        let items = self.items;
        let Ty::Refined(..) = ty else { return None };
        if items.fns[method].self_kind != Some(moddil_sema::SelfKind::RefMut) {
            return None;
        }
        let trait_ = items.trait_of(method)?;
        let tr = TraitRef {
            trait_,
            name: items.traits[trait_].name.as_str().into(),
            args: args.to_vec().into(),
        };
        (Solver::new(items, &[]).inherits(ty, &tr))
            .then(|| Code::KeptThunk(ty.clone(), method, args.to_vec()))
    }

    /// The destructor dropping a value of `ty` itself runs, if its type has one (its `Drop`'s,
    /// or a linear type's `abandon`), with its type arguments: a function's body, or a
    /// built-in one ([`Intrinsic::DropHandle`]). It then drops the fields. A refined type's is
    /// its base's (`refine.drop.1`).
    pub fn destructor(&self, ty: &Ty) -> Option<(FnId, Vec<Ty>)> {
        let ty = self.items.plain(ty);
        let drop = self.items.destructor_trait(ty.adt()?)?;
        let decl = self.items.traits[drop.trait_].methods[0];
        Solver::new(self.items, &[]).impl_method(decl, &ty, &drop)
    }
}
