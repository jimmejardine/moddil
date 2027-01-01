//! What a value of a type may hold or reach: the one walk of a type that every question about
//! borrows is answered from.
//!
//! [`ItemTree::held`] gives, for a type, each type a value of it may hold or reach (its
//! [`Part`]s), with how it is reached ([`Via`]). It follows what a value is made of and not
//! what the type's name shows: the fields of a struct, an enum or a view, with the type's
//! arguments in place and their associated types worked out; the arguments themselves, which
//! a built-in type may hold where no field shows; what a tuple, an array, a slice or a `Buf`
//! holds; the bytes of a `str`; what a closure captures; a refinement's base; and what is
//! behind a borrow or a raw pointer. The types a `dyn Trait`, a closure's signature, a
//! function pointer, an associated type or an `impl Trait` only names are parts too, marked
//! [`Via::Named`]: a value of one may be made of them.
//!
//! Where the walk cannot know (a type parameter, an associated type that cannot be worked
//! out, a `dyn` value, an `impl Trait`), the part is that type, and each question says what
//! it takes one to hold. A walk is cut short only at a type that no program that compiles
//! has (one that holds itself with ever larger arguments, [`ItemTree::SIZED`]) or at more
//! types than a program holds ([`ItemTree::WALKED`]): [`Held::open`] then says the value may
//! hold anything, and every question answers so.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::items::{Def, ItemTree, Lang};
use crate::ty::{Num, Ty};

/// How a part of a value is reached from the value.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub enum Via {
    /// Held by value: a field, an element, a capture, a type argument.
    Own,
    /// Behind a `&mut` borrow, and no shared one.
    Mut,
    /// Behind a shared borrow: nothing there is changed but a cell.
    Shared,
    /// Behind a raw pointer.
    Raw,
    /// Not held: named by a `dyn Trait`'s arguments, a closure's signature, a function
    /// pointer, an associated type or an `impl Trait`.
    Named,
    /// Not held: named by a `dyn` closure type only as what its calls lend it (`&str` in a
    /// `dyn Fn(&str) -> int`), of which it keeps nothing (`view.borrow.6`).
    Lent,
}

impl Via {
    /// Through a borrow (`mutable` or shared), from here.
    fn borrowed(self, mutable: bool) -> Via {
        match (self, mutable) {
            (Via::Named | Via::Lent | Via::Raw | Via::Shared, _) => self,
            (_, true) => Via::Mut,
            (_, false) => Via::Shared,
        }
    }

    /// Through a raw pointer, from here.
    fn pointed(self) -> Via {
        match self {
            Via::Named | Via::Lent => self,
            _ => Via::Raw,
        }
    }

    /// Whether a value holds or reaches the part, and does not only name its type.
    fn held(self) -> bool {
        !matches!(self, Via::Named | Via::Lent)
    }

    /// Named, from here.
    fn named(self) -> Via {
        match self {
            Via::Lent => Via::Lent,
            _ => Via::Named,
        }
    }
}

/// One type a value may hold or reach.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Part {
    /// The type.
    pub ty: Ty,
    /// How it is reached.
    pub via: Via,
    /// Whether it is in a place of its own, which a new value can be put in: not the value
    /// asked about, nor what a borrow points to.
    pub slot: bool,
}

/// What a value of a type may hold or reach ([`ItemTree::held`]).
///
/// It is kept as the types that hold one another in a ring (a struct that holds itself by a
/// `Box`, a hundred that hold each other), once for all of them, and what those hold beyond
/// the ring, which is kept the same way: so a program's types are each looked into once,
/// however many of them a question is asked of, and a large model costs its own size.
#[derive(Debug, Default)]
pub struct Held {
    /// The parts of this ring.
    ring: Vec<Part>,
    /// What the ring's parts hold beyond it.
    beyond: Vec<Arc<Held>>,
    /// The walk was cut short: the value may hold anything.
    pub open: bool,
    /// Every part in a row, where there are few.
    flat: OnceLock<Option<Box<[Part]>>>,
    /// The questions ([`Q`]) answered of it, and the answers: a bit each.
    asked: AtomicU32,
    said: AtomicU32,
}

/// A question asked of every part of a value, whose answer for a part is the same whenever
/// it is asked: it is answered once for each ring.
#[derive(Clone, Copy)]
enum Q {
    View,
    Change,
    MutBorrow,
    Keep,
    KeepShared,
    MayOwnHeap,
    OwnsHeap,
    GivesHeap,
    WritesThrough,
    SharedWrites,
    Interior,
    TakeBorrow,
    HoldsDyn,
    OwnsDyn,
    MayBeView,
    DropReads,
    Allocates,
}

impl Held {
    /// The most parts kept in a row, for a question to read without following the rings.
    const FLAT: usize = 1024;

    /// Calls `f` with each part, each once, the type itself first, until it says to stop;
    /// whether it did.
    fn each<'a>(&'a self, f: &mut dyn FnMut(&'a Part) -> bool) -> bool {
        let mut seen: HashSet<*const Held> = HashSet::new();
        let mut todo = vec![self];
        while let Some(h) = todo.pop() {
            if !seen.insert(std::ptr::from_ref(h)) {
                continue;
            }
            if h.ring.iter().any(&mut *f) {
                return true;
            }
            todo.extend(h.beyond.iter().rev().map(|b| &**b));
        }
        false
    }

    fn flat(&self) -> Option<&[Part]> {
        self.flat
            .get_or_init(|| {
                let mut all = Vec::new();
                let over = self.each(&mut |p| {
                    all.push(p.clone());
                    all.len() > Held::FLAT
                });
                (!over).then(|| all.into_boxed_slice())
            })
            .as_deref()
    }

    /// Whether a part is one `f` says, or the value may hold anything.
    pub fn any(&self, f: impl Fn(&Part) -> bool) -> bool {
        self.open
            || match self.flat() {
                Some(flat) => flat.iter().any(f),
                None => self.each(&mut |p| f(p)),
            }
    }

    /// [`Held::any`] for the question `q`, which `f` answers of a part: answered once.
    fn asks(&self, q: Q, f: &dyn Fn(&Part) -> bool) -> bool {
        let bit = 1u32 << q as u32;
        if self.asked.load(Ordering::Acquire) & bit != 0 {
            return self.said.load(Ordering::Acquire) & bit != 0;
        }
        let yes = self.open || self.ring.iter().any(f) || self.beyond.iter().any(|b| b.asks(q, f));
        if yes {
            self.said.fetch_or(bit, Ordering::AcqRel);
        }
        self.asked.fetch_or(bit, Ordering::AcqRel);
        yes
    }

    /// The first part `f` says, if one is. It does not look at [`Held::open`].
    pub fn find(&self, f: impl Fn(&Part) -> bool) -> Option<&Part> {
        let mut found = None;
        self.each(&mut |p| {
            found = f(p).then_some(p);
            found.is_some()
        });
        found
    }

    /// The parts, the type itself first; each once for each way it is reached. They are not
    /// all there are where the walk was cut short ([`Held::open`]).
    pub fn parts(&self) -> Vec<&Part> {
        let mut all = Vec::new();
        self.each(&mut |p| {
            all.push(p);
            false
        });
        all
    }
}

/// The answers [`ItemTree::held`] gave, kept once the tree is whole ([`ItemTree::seal`]).
/// It is no part of what a tree is: two trees are the same whatever was asked of them, and a
/// copy starts without one, since a copy is made to be added to.
#[derive(Default)]
pub(crate) struct Memo(Mutex<Option<HashMap<Part, Arc<Held>>>>);

impl Clone for Memo {
    fn clone(&self) -> Self {
        Memo::default()
    }
}

impl PartialEq for Memo {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Memo {}

impl std::hash::Hash for Memo {
    fn hash<H: std::hash::Hasher>(&self, _: &mut H) {}
}

impl std::fmt::Debug for Memo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Memo")
    }
}

/// One walk: the parts a part holds are followed depth first, and each ring of parts that
/// hold one another is kept when the first of it met has been followed to its end (Tarjan's
/// algorithm for the strongly connected components of a graph).
struct Walk<'a> {
    tree: &'a ItemTree,
    /// The rings this walk ended, by each of their parts.
    done: HashMap<Part, Arc<Held>>,
    /// The parts being followed, and the order each was met in.
    met: HashMap<Part, usize>,
    /// What each of them holds.
    holds: HashMap<Part, Vec<Part>>,
    /// Them, in the order met: a ring is the end of it.
    stack: Vec<Part>,
    /// How many parts this walk has met.
    count: usize,
    open: bool,
}

impl Walk<'_> {
    /// The ring `part` is of, if a walk has ended it.
    fn ended(&self, part: &Part) -> Option<Arc<Held>> {
        if let Some(h) = self.done.get(part) {
            return Some(h.clone());
        }
        let memo = self.tree.held.0.lock().expect("no walk panics holding it");
        memo.as_ref().and_then(|m| m.get(part).cloned())
    }

    /// Follows `part`, which no walk has: the order the earliest part it reaches that is
    /// still being followed was met in.
    fn follow(&mut self, part: &Part) -> usize {
        let at = self.count;
        self.count += 1;
        if self.count > ItemTree::WALKED {
            self.open = true;
            return at;
        }
        self.met.insert(part.clone(), at);
        self.stack.push(part.clone());
        let holds = holds_of(self.tree, part, &mut self.open);
        let mut low = at;
        for child in &holds {
            if self.open {
                return low;
            }
            if let Some(h) = self.ended(child) {
                self.open |= h.open;
            } else if let Some(&i) = self.met.get(child) {
                low = low.min(i);
            } else {
                low = low.min(self.follow(child));
            }
        }
        if self.open {
            return low;
        }
        self.holds.insert(part.clone(), holds);
        if low == at {
            let from = (self.stack.iter())
                .rposition(|p| p == part)
                .expect("a part being followed is on the stack");
            let ring = self.stack.split_off(from);
            let mut beyond: Vec<Arc<Held>> = Vec::new();
            for p in &ring {
                self.met.remove(p);
            }
            for p in &ring {
                for child in self.holds.remove(p).unwrap_or_default() {
                    if let Some(h) = self.ended(&child)
                        && !beyond.iter().any(|b| Arc::ptr_eq(b, &h))
                    {
                        beyond.push(h);
                    }
                }
            }
            let held = Arc::new(Held {
                ring: ring.clone(),
                beyond,
                ..Held::default()
            });
            for p in ring {
                self.done.insert(p, held.clone());
            }
        }
        low
    }
}

/// The parts a value of `part`'s type holds in itself.
fn holds_of(tree: &ItemTree, part: &Part, open: &mut bool) -> Vec<Part> {
    let (ty, via, slot) = (&part.ty, part.via, part.slot);
    // A type that holds itself with arguments that grow (`S<T>` holding an `S<(T, T)>`,
    // refused where it is declared) is never met twice, and is soon too large to tell
    // from another.
    let size = std::cell::Cell::new(0usize);
    if ty.any(&|_| {
        size.set(size.get() + 1);
        size.get() > ItemTree::SIZED
    }) {
        *open = true;
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut add = |ty: &Ty, via: Via, slot: bool| {
        out.push(Part {
            ty: ty.clone(),
            via,
            slot,
        });
    };
    match ty {
        Ty::Tuple(ts) | Ty::Errors(ts) => {
            for t in ts.iter() {
                add(t, via, true);
            }
        }
        Ty::Array(t, _) | Ty::Slice(t) | Ty::Buf(t) | Ty::Quantity(t, _) => {
            add(t, via, true);
        }
        // A `str` is its bytes: a borrow of one is a borrow of them.
        Ty::Str => add(&Ty::Slice(Arc::new(Ty::Num(Num::U8))), via, slot),
        Ty::Ref(mutable, t) => add(t, via.borrowed(*mutable), false),
        Ty::Ptr(_, t) => add(t, via.pointed(), true),
        Ty::FnPtr(ps, r) => {
            for t in ps.iter() {
                add(t, via.named(), true);
            }
            add(r, via.named(), true);
        }
        Ty::Dyn(tr, fixed) => {
            // A closure keeps nothing of what its `dyn` type says it is called with.
            let closure = [Lang::Fn, Lang::FnMut, Lang::FnOnce]
                .into_iter()
                .any(|l| tree.lang(l) == Some(tr.trait_));
            let args = if closure { Via::Lent } else { via.named() };
            for t in tr.args.iter() {
                add(t, args, true);
            }
            for (_, t) in fixed.iter() {
                add(t, via.named(), true);
            }
        }
        Ty::Closure(c) => {
            for t in c.captures.iter() {
                add(t, via, true);
            }
            for t in (c.args.iter().chain(c.params.iter())).chain([&c.ret, &c.fails]) {
                add(t, via.named(), true);
            }
        }
        Ty::Anon(a) => {
            for t in a.captures().iter() {
                add(t, via, true);
            }
            for t in (a.trait_ref.args.iter()).chain(a.methods.iter().map(|(_, t)| t)) {
                add(t, via.named(), true);
            }
        }
        Ty::Refined(_, _, args) => {
            // A refinement holds what its base holds (`refine.view.1`).
            let base = tree.base(ty);
            if base != *ty {
                add(&base, via, slot);
            }
            for t in args.iter() {
                add(t, via.named(), true);
            }
        }
        Ty::Adt(a, _, args) => {
            let n = tree.adts.get(*a as usize).map_or(0, |d| d.variants.len());
            for v in 0..n as u32 {
                for t in tree.field_types(ty, v) {
                    add(&t, via, true);
                }
            }
            // What it may hold where no field shows: behind a raw pointer, as an `Rc`
            // does, or in the runtime, as a channel's end does.
            for t in args.iter() {
                add(t, via, true);
            }
        }
        Ty::Assoc(a) => {
            add(&a.self_ty, via.named(), true);
            for t in a.trait_ref.args.iter() {
                add(t, via.named(), true);
            }
        }
        Ty::Opaque(o) => {
            for t in o.args.iter() {
                add(t, via.named(), true);
            }
        }
        _ => {}
    }
    out
}

/// Whether `t` is a type not known where it is written: a value of it may hold anything its
/// bounds do not rule out.
fn unknown(t: &Ty) -> bool {
    matches!(
        t,
        Ty::Param(..) | Ty::Assoc(_) | Ty::Dyn(..) | Ty::Opaque(_) | Ty::Infer(_)
    )
}

impl ItemTree {
    /// The tree is whole: what is asked of its types from here on is kept.
    pub(crate) fn seal(&mut self) {
        *self.held.0.lock().expect("no walk panics holding it") = Some(HashMap::new());
    }

    /// What a value of type `ty` may hold or reach: see the module.
    pub fn held(&self, ty: &Ty) -> Arc<Held> {
        let root = Part {
            ty: ty.clone(),
            via: Via::Own,
            slot: false,
        };
        let mut w = Walk {
            tree: self,
            done: HashMap::new(),
            met: HashMap::new(),
            holds: HashMap::new(),
            stack: Vec::new(),
            count: 0,
            open: false,
        };
        if let Some(h) = w.ended(&root) {
            return h;
        }
        w.follow(&root);
        if w.open {
            // Nothing of a walk cut short is kept but that it was.
            w.done.clear();
            let open = Arc::new(Held {
                ring: vec![root.clone()],
                open: true,
                ..Held::default()
            });
            w.done.insert(root.clone(), open);
        }
        let held = w.done[&root].clone();
        if let Some(memo) = &mut *self.held.0.lock().expect("no walk panics holding it") {
            for (part, h) in w.done {
                memo.entry(part).or_insert(h);
            }
            return memo[&root].clone();
        }
        held
    }

    fn is_view_adt(&self, t: &Ty) -> bool {
        matches!(t, Ty::Adt(a, ..) if self.adts.get(*a as usize).is_some_and(|d| d.is_view))
    }

    /// Whether `ty` is a `dyn Trait + Owned`, or a `dyn Trait` whose trait has `Owned` as a
    /// supertrait: a value of it holds no borrow.
    pub(crate) fn owned_dyn(&self, ty: &Ty) -> bool {
        let Ty::Dyn(d, _) = ty else {
            return false;
        };
        if ty.dyn_says_owned() {
            return true;
        }
        self.lang(Lang::Owned).is_some_and(|o| {
            crate::traits::with_supertraits(self, ty, d)
                .iter()
                .any(|t| t.trait_ == o)
        })
    }

    /// Whether values of `ty` are second-class (`memory.md`: View types): it is, holds,
    /// reaches or names a borrow, a closure or a view.
    pub fn is_view(&self, ty: &Ty) -> bool {
        self.held(ty).asks(Q::View, &|p| {
            p.via != Via::Lent
                && (matches!(p.ty, Ty::Ref(..) | Ty::Closure(_) | Ty::Anon(_))
                    || self.is_view_adt(&p.ty))
        })
    }

    /// [`ItemTree::is_view`] of a field's type, asked while the structs and enums from
    /// `collecting` on are collected: it does not look into one of them that has no type
    /// parameters and is no view. Each field of such a one is asked about where it is
    /// written, so none holds a borrow that this would be the one to find; and asking each
    /// field of a large model about all of it would take the square of its size.
    pub(crate) fn shows_view(&self, ty: &Ty, collecting: u32) -> bool {
        let settled = |t: &Ty| {
            matches!(t, Ty::Adt(a, ..) if *a >= collecting
            && self.adts.get(*a as usize).is_some_and(|d| {
                !d.is_view && d.generics.params.is_empty()
            }))
        };
        let mut seen = HashSet::new();
        let mut todo = vec![Part {
            ty: ty.clone(),
            via: Via::Own,
            slot: false,
        }];
        let mut open = false;
        while let Some(part) = todo.pop() {
            if part.via != Via::Lent
                && (matches!(part.ty, Ty::Ref(..) | Ty::Closure(_) | Ty::Anon(_))
                    || self.is_view_adt(&part.ty))
            {
                return true;
            }
            if settled(&part.ty) || !seen.insert(part.clone()) {
                continue;
            }
            todo.extend(holds_of(self, &part, &mut open));
            if open || seen.len() > ItemTree::WALKED {
                return true;
            }
        }
        false
    }

    /// Whether `ty` is, or a value of it holds, reaches or names, a type `hit` says.
    pub fn holds_where(&self, ty: &Ty, hit: &dyn Fn(&Ty) -> bool) -> bool {
        self.held(ty).any(|p| hit(&p.ty))
    }

    /// Whether something may be changed through a value of type `ty`, or kept in one to be
    /// changed later: it is or holds a `&mut` borrow, a closure, or a type not known here (a
    /// `dyn` value, a type parameter, an `impl Trait`, an associated type), which may be
    /// either. A shared borrow changes nothing.
    pub fn may_change(&self, ty: &Ty) -> bool {
        self.held(ty).asks(Q::Change, &|p| {
            matches!(
                p.ty,
                Ty::Ref(true, _)
                    | Ty::Closure(_)
                    | Ty::Anon(_)
                    | Ty::Dyn(..)
                    | Ty::Param(..)
                    | Ty::Opaque(_)
                    | Ty::Assoc(_)
            )
        })
    }

    /// Whether a value of type `ty` holds or reaches a `&mut` borrow.
    pub fn holds_mut_borrow(&self, ty: &Ty) -> bool {
        (self.held(ty)).asks(Q::MutBorrow, &|p| matches!(p.ty, Ty::Ref(true, _)))
    }

    /// Whether a function whose declared parameter or result type is `ty` can put no `&mut`
    /// borrow in a value of it: nothing in it is a `&mut` borrow, a closure or a type not
    /// known to the function, but its type parameters that `open` says nothing is asked of,
    /// whose values it can only move.
    pub fn holds_no_borrow(&self, ty: &Ty, open: &dyn Fn(u32) -> bool) -> bool {
        !self.holds_where(ty, &|t| match t {
            Ty::Param(i, _) => !open(*i),
            other => matches!(
                other,
                Ty::Ref(true, _)
                    | Ty::Closure(_)
                    | Ty::Anon(_)
                    | Ty::Dyn(..)
                    | Ty::Opaque(_)
                    | Ty::Assoc(_)
            ),
        })
    }

    /// Whether a `&mut` borrow given to a function along with a value of type `ty` may be
    /// kept in it, or in what it reaches: it holds a `&mut` borrow of something a borrow may
    /// be put in ([`ItemTree::may_change`]: a `&mut Vec<&mut int>`, a closure that captured
    /// one), or is of a type not known here; or it holds or borrows, shared or not, a cell
    /// one may be put in ([`ItemTree::may_keep_shared`]).
    pub fn may_keep(&self, ty: &Ty) -> bool {
        self.held(ty).asks(Q::Keep, &|p| match &p.ty {
            Ty::Ref(true, to) => self.may_change(to),
            Ty::Dyn(..) | Ty::Param(..) | Ty::Opaque(_) | Ty::Assoc(_) | Ty::Anon(_) => true,
            _ => false,
        }) || self.may_keep_shared(ty)
    }

    /// Whether `t` is a cell changed through a shared borrow: an `UnsafeCell`, as a `Mutex`
    /// has, or a channel's end.
    fn is_cell(&self, t: &Ty) -> bool {
        matches!(t, Ty::Adt(a, ..)
            if self.core_item("cell", "UnsafeCell") == Some(Def::Adt(*a))
                || [Lang::Sender, Lang::Receiver]
                    .into_iter()
                    .any(|key| self.lang(key) == Some(*a)))
    }

    /// Whether a `&mut` borrow may be kept through a shared borrow of a value of type `ty`:
    /// the value holds, itself or behind a borrow, a cell changed through a shared borrow (an
    /// `UnsafeCell`, as a `Mutex` has; a channel's end) of what a borrow may be put in
    /// ([`ItemTree::may_change`]: a `Mutex<Option<&mut int>>`).
    pub fn may_keep_shared(&self, ty: &Ty) -> bool {
        (self.held(ty)).asks(Q::KeepShared, &|p| {
            self.is_cell(&p.ty) && self.may_change(&p.ty)
        })
    }

    /// Whether a value of type `ty` may hold memory an allocator gave (`alloc.view.1`): a
    /// buffer, a borrow or a raw pointer (which may point into one: an `Rc`'s value is behind
    /// one), anywhere in it; or a type not known yet.
    pub fn may_own_heap(&self, ty: &Ty) -> bool {
        self.held(ty).asks(Q::MayOwnHeap, &|p| {
            p.via == Via::Own
                && matches!(
                    p.ty,
                    Ty::Buf(_)
                        | Ty::Ptr(..)
                        | Ty::Ref(..)
                        | Ty::Dyn(..)
                        | Ty::Param(..)
                        | Ty::Opaque(_)
                        | Ty::Assoc(_)
                )
        })
    }

    /// Whether a value of type `ty` may be an allocator, or give a way to one
    /// (`alloc.view.1`): it is, holds or reaches a type with an impl of `Alloc`, a `dyn`
    /// type of a trait that has `Alloc`, or one of `bounded`, the types the bounds in scope
    /// say have it ([`ItemTree::allocators`]). Memory allocated with no `unsafe` code comes
    /// from a value of such a type.
    pub fn may_allocate(&self, ty: &Ty, bounded: &[Ty]) -> bool {
        let Some(alloc) = self.lang(Lang::Alloc) else {
            return false;
        };
        let held = self.held(ty);
        held.asks(Q::Allocates, &|p| {
            p.via.held()
                && match &p.ty {
                    Ty::Dyn(tr, _) => self.supertraits_of(tr.trait_).contains(&alloc),
                    Ty::Adt(..) | Ty::Closure(_) | Ty::Anon(_) | Ty::Refined(..) => {
                        self.impls.iter().any(|i| {
                            i.trait_ref.as_ref().is_some_and(|t| t.trait_ == alloc)
                                && match (&i.self_ty, &p.ty) {
                                    (Ty::Adt(a, ..), Ty::Adt(b, ..)) => a == b,
                                    // An impl for every type of some kind: for this one too.
                                    (Ty::Adt(..), _) => false,
                                    _ => true,
                                }
                        })
                    }
                    _ => false,
                }
        }) || (!bounded.is_empty()
            && (held.open
                || held
                    .find(|p| p.via.held() && bounded.contains(&p.ty))
                    .is_some()))
    }

    /// The types the bounds `preds` say are allocators: those bounded by `Alloc`, or by a
    /// trait that has it.
    pub fn allocators(&self, preds: &[crate::Pred]) -> Vec<Ty> {
        let Some(alloc) = self.lang(Lang::Alloc) else {
            return Vec::new();
        };
        crate::traits::elaborate(self, preds)
            .into_iter()
            .filter(|p| p.trait_ref.trait_ == alloc)
            .map(|p| p.ty)
            .collect()
    }

    /// Whether `t` is state that is changed with no `&mut` borrow of it: a cell, a scope's
    /// handle, or a type not known here, which may be either.
    fn is_shared_state(&self, t: &Ty) -> bool {
        unknown(t)
            || self.is_cell(t)
            || matches!(t, Ty::Adt(a, ..) if self.lang(Lang::Scope) == Some(*a))
    }

    /// Whether dropping a value of type `ty` gives memory back to the allocator it came from
    /// (`alloc.view.1`): the value owns a buffer or what a raw pointer points to (a `Box`,
    /// an `Rc`), or is of a type not known here.
    pub fn owns_heap(&self, ty: &Ty) -> bool {
        self.held(ty).asks(Q::OwnsHeap, &|p| {
            p.via == Via::Own && (matches!(p.ty, Ty::Buf(_) | Ty::Ptr(..)) || unknown(&p.ty))
        })
    }

    /// Whether code given a value of type `ty` can take out of it memory an allocator gave
    /// (`alloc.view.1`): it is given a buffer or a raw pointer by value or behind a `&mut`
    /// borrow, which it can move out or swap; or it is given, behind a shared borrow, what
    /// gives a second owner of the same memory (an `Rc`), a cell, or a type not known here.
    pub fn gives_heap(&self, ty: &Ty) -> bool {
        self.held(ty).asks(Q::GivesHeap, &|p| match p.via {
            Via::Named | Via::Lent => false,
            Via::Shared => {
                self.is_shared_state(&p.ty)
                    || matches!(p.ty, Ty::Ptr(..))
                    || matches!(&p.ty, Ty::Adt(a, ..)
                        if [Lang::Rc, Lang::Weak].into_iter().any(|k| self.lang(k) == Some(*a)))
            }
            _ => matches!(p.ty, Ty::Buf(_) | Ty::Ptr(..)) || unknown(&p.ty),
        })
    }

    /// Whether code given a value of type `ty` can change a place the value reaches
    /// (`alloc.view.1`): through a `&mut` borrow no shared borrow is on the way to, or
    /// through a shared borrow of state changed without one.
    pub fn writes_through(&self, ty: &Ty) -> bool {
        self.held(ty).asks(Q::WritesThrough, &|p| match p.via {
            Via::Named | Via::Lent => false,
            Via::Shared => self.is_shared_state(&p.ty),
            _ => matches!(p.ty, Ty::Ref(true, _)) || self.is_shared_state(&p.ty),
        })
    }

    /// Whether a place of type `ty` can be changed through a shared borrow of it: it holds
    /// or reaches state changed without a `&mut` borrow.
    pub fn shared_writes(&self, ty: &Ty) -> bool {
        self.held(ty).asks(Q::SharedWrites, &|p| {
            p.via.held() && self.is_shared_state(&p.ty)
        })
    }

    /// What in a value of type `ty` shares state with another value no borrow ties to it
    /// (`alloc.view.1`), if anything does: a second handle of an `Rc` or a `Weak` whose
    /// value is changed through a shared borrow, the other end of a channel, or what a
    /// value of a type not known here may hold of either. `keeps_nothing` says a `dyn`
    /// type's trait promises its values keep nothing.
    pub fn shares_untracked(&self, ty: &Ty, keeps_nothing: &dyn Fn(&Ty) -> bool) -> Option<Ty> {
        let held = self.held(ty);
        if held.open {
            return Some(ty.clone());
        }
        held.find(|p| {
            p.via.held()
                && match &p.ty {
                    Ty::Dyn(..) => !keeps_nothing(&p.ty),
                    t if unknown(t) => true,
                    Ty::Adt(a, _, args) => {
                        let shared = [Lang::Rc, Lang::Weak]
                            .into_iter()
                            .any(|k| self.lang(k) == Some(*a));
                        let channel = [Lang::Sender, Lang::Receiver]
                            .into_iter()
                            .any(|k| self.lang(k) == Some(*a));
                        (shared && args.iter().any(|t| self.shared_writes(t)))
                            || (channel && args.iter().any(|t| self.may_own_heap(t)))
                    }
                    _ => false,
                }
        })
        .map(|p| p.ty.clone())
    }

    /// Whether a value of type `ty` may be changed through a shared borrow of it
    /// (`alloc.view.1`): it holds an `UnsafeCell`, a handle the runtime changes (a channel's
    /// end, a scope), or a type not known yet, other than through a borrow.
    pub fn has_interior(&self, ty: &Ty) -> bool {
        self.held(ty).asks(Q::Interior, &|p| {
            p.via == Via::Own
                && match &p.ty {
                    Ty::Dyn(..) | Ty::Param(..) | Ty::Opaque(_) | Ty::Assoc(_) => true,
                    Ty::Adt(a, ..) => self.is_cell(&p.ty) || self.lang(Lang::Scope) == Some(*a),
                    _ => false,
                }
        })
    }

    /// Whether a borrow can be put, through a value of type `ty`, in a place that outlives
    /// the value: it holds a `&mut` borrow of what holds borrows (`view.borrow.1`: a `&mut
    /// Vec<&int>`, a view with one in a field, a closure that captured one).
    pub fn may_take_borrow(&self, ty: &Ty) -> bool {
        self.held(ty).asks(
            Q::TakeBorrow,
            &|p| matches!(&p.ty, Ty::Ref(true, to) if self.is_view(to) || self.owns_dyn(to)),
        )
    }

    /// Whether `ty` is, or a value of it holds, reaches or names, a `dyn Trait` that may hold
    /// a borrow: one whose trait has not `Owned` as a supertrait (`view.borrow.4`).
    pub fn holds_dyn(&self, ty: &Ty) -> bool {
        self.held(ty).asks(Q::HoldsDyn, &|p| {
            matches!(p.ty, Ty::Dyn(..)) && !self.owned_dyn(&p.ty)
        })
    }

    /// Whether a place of type `ty` holds such a `dyn` value in a place of its own, a
    /// `Box<dyn Trait>`, which a new value can be put in: not a `dyn Trait` itself, nor a
    /// borrow of one (`&mut dyn Trait`), which only the trait's methods change.
    pub fn owns_dyn(&self, ty: &Ty) -> bool {
        self.held(ty).asks(Q::OwnsDyn, &|p| {
            p.slot && matches!(p.ty, Ty::Dyn(..)) && !self.owned_dyn(&p.ty)
        })
    }

    /// Whether a value of type `holder` can hold a borrow of a place of type `of`, or of a
    /// part of it: `holder` holds a borrow of a type `of` holds by value, behind a raw
    /// pointer or behind a `&mut` borrow (a slice's of what holds its elements, a `&str` of
    /// what holds bytes), or either holds a type not known here. An `Option<&int>` holds no
    /// borrow of another `Option<&int>`, whose `int` is not its own.
    pub fn may_borrow_of(&self, holder: &Ty, of: &Ty) -> bool {
        let held = self.held(holder);
        if held.open {
            return true;
        }
        let mut borrowed = Vec::new();
        for p in held.parts().into_iter().filter(|p| p.via.held()) {
            match &p.ty {
                Ty::Ref(_, to) => {
                    if matches!(**to, Ty::Dyn(..)) {
                        return true;
                    }
                    borrowed.push(self.bare(to));
                }
                t if unknown(t) => return true,
                // A view that shows no borrow holds them where its type does not say: a
                // scope's handle, which holds what its tasks borrow.
                t if self.is_view_adt(t) => {
                    let shows = self
                        .held(t)
                        .any(|q| q.via.held() && matches!(q.ty, Ty::Ref(..)));
                    if !shows {
                        return true;
                    }
                }
                _ => {}
            }
        }
        self.holds_as(of, &borrowed, false)
    }

    /// Whether a value of type `holder` gives a way to change a place of type `of`, or a
    /// part of it (`alloc.view.1`): as [`ItemTree::may_borrow_of`], of the borrows that can
    /// be written through, a `&mut` one no shared borrow is on the way to, or a shared one
    /// of state changed without a `&mut` borrow.
    pub fn may_write_of(&self, holder: &Ty, of: &Ty) -> bool {
        let held = self.held(holder);
        if held.open {
            return true;
        }
        let mut borrowed = Vec::new();
        for p in held.parts().into_iter().filter(|p| p.via.held()) {
            match &p.ty {
                Ty::Ref(m, to) => {
                    let writes = match m {
                        true => p.via != Via::Shared,
                        false => self.shared_writes(to),
                    };
                    if !writes {
                        continue;
                    }
                    if matches!(**to, Ty::Dyn(..)) {
                        return true;
                    }
                    borrowed.push(self.bare(to));
                }
                t if unknown(t) => return true,
                t if self.is_view_adt(t) => {
                    let shows = self
                        .held(t)
                        .any(|q| q.via.held() && matches!(q.ty, Ty::Ref(..)));
                    if !shows {
                        return true;
                    }
                }
                _ => {}
            }
        }
        self.holds_as(of, &borrowed, false)
    }

    /// `ty` with each refinement and quantity in it as its base.
    fn bare(&self, ty: &Ty) -> Ty {
        match ty {
            Ty::Refined(..) => self.bare(&self.base(ty)),
            Ty::Quantity(t, _) => self.bare(t),
            t => t.map(&mut |x| self.bare(x)),
        }
    }

    /// Whether a borrow of a place of type `place`, or of part of it, can be a borrow of one
    /// of the types `lent`: the place holds a value of one, where a borrow of the place can
    /// reach. A type not known here is itself alone: a place of type `T` is lent as a
    /// `&T`, and as no other type parameter's borrow.
    pub fn holds_lent(&self, place: &Ty, lent: &[Ty]) -> bool {
        let lent: Vec<Ty> = lent.iter().map(|t| self.bare(t)).collect();
        self.holds_as(place, &lent, true)
    }

    /// Whether a place of type `ty` holds a value of one of `types`, where a borrow of the
    /// place can reach: by value, behind a raw pointer or a `&mut` borrow. Or a type not
    /// known here, unless `nominal`: such a type then holds only itself.
    fn holds_as(&self, ty: &Ty, types: &[Ty], nominal: bool) -> bool {
        if types.is_empty() && nominal {
            return false;
        }
        self.held(ty).any(|p| {
            if matches!(p.via, Via::Shared | Via::Named | Via::Lent) {
                return false;
            }
            if !nominal && unknown(&p.ty) {
                return true;
            }
            if types.is_empty() {
                return false;
            }
            let plain = self.bare(&p.ty);
            types.iter().any(|t| match (t, &plain) {
                // A run of elements is borrowed out of whatever holds them in a row.
                (Ty::Slice(e), Ty::Array(x, _) | Ty::Slice(x) | Ty::Buf(x)) => **e == **x,
                (Ty::Str, Ty::Str | Ty::Array(..) | Ty::Slice(_) | Ty::Buf(_)) => true,
                (t, p) => t == p,
            })
        })
    }

    /// Whether `ty` is not known to hold a borrow, and may: it is or holds a type not known
    /// here (a type parameter, an associated type, a `dyn` value, an `impl Trait`).
    pub fn may_be_view(&self, ty: &Ty) -> bool {
        self.may_be_view_but(ty, &[])
    }

    /// [`ItemTree::may_be_view`], where the types `owned` are known to hold no borrow: a bound
    /// in scope says they are `Owned` (`alloc.owned.1`). So is a `dyn Trait` whose trait has
    /// `Owned` as a supertrait.
    pub fn may_be_view_but(&self, ty: &Ty, owned: &[Ty]) -> bool {
        let may = |owned: &[Ty], p: &Part| {
            p.via.held()
                && match &p.ty {
                    Ty::Param(..) | Ty::Assoc(_) | Ty::Opaque(_) => !owned.contains(&p.ty),
                    Ty::Dyn(..) => !self.owned_dyn(&p.ty),
                    _ => false,
                }
        };
        let held = self.held(ty);
        // What no bound says is the most it may be.
        held.asks(Q::MayBeView, &|p| may(&[], p))
            && (owned.is_empty() || held.any(|p| may(owned, p)))
    }

    /// Whether dropping a value of type `ty` may read a borrow the value holds
    /// (`view.borrow.9`). Letting a borrow go reads nothing, and neither does dropping what
    /// holds one where no destructor is written for it: a `Vec<&T>` frees its storage, a
    /// tuple or a struct drops its parts. A destructor written for a type that holds a
    /// borrow may read it (an `Rc<&T>`'s is taken to, as any other), and so may that of a
    /// type not known here. `owned` are the types the bounds in scope say hold no borrow.
    pub fn drop_reads(&self, ty: &Ty, owned: &[Ty]) -> bool {
        let reads = |owned: &[Ty], p: &Part| {
            p.via == Via::Own
                && match &p.ty {
                    Ty::Param(..) | Ty::Assoc(_) | Ty::Opaque(_) => !owned.contains(&p.ty),
                    Ty::Dyn(..) => !self.owned_dyn(&p.ty),
                    Ty::Infer(_) => true,
                    Ty::Adt(a, ..) => {
                        self.has_drop_impl(*a)
                            && (self.is_view(&p.ty) || self.may_be_view_but(&p.ty, owned))
                    }
                    _ => false,
                }
        };
        let held = self.held(ty);
        // What no bound says is the most it may do.
        held.asks(Q::DropReads, &|p| reads(&[], p))
            && (owned.is_empty() || held.any(|p| reads(owned, p)))
    }
}
