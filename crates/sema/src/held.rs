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
//! it takes one to hold; where it is cut short ([`ItemTree::WALKED`]), [`Held::open`] says
//! the value may hold anything, and every question answers so.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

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
}

impl Via {
    /// Through a borrow (`mutable` or shared), from here.
    fn borrowed(self, mutable: bool) -> Via {
        match (self, mutable) {
            (Via::Named | Via::Raw | Via::Shared, _) => self,
            (_, true) => Via::Mut,
            (_, false) => Via::Shared,
        }
    }

    /// Through a raw pointer, from here.
    fn pointed(self) -> Via {
        match self {
            Via::Named => Via::Named,
            _ => Via::Raw,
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
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Held {
    /// The parts, the type itself first; each once for each way it is reached.
    pub parts: Vec<Part>,
    /// The walk was cut short: the value may hold anything.
    pub open: bool,
}

impl Held {
    /// Whether a part is one `f` says, or the value may hold anything.
    pub fn any(&self, f: impl Fn(&Part) -> bool) -> bool {
        self.open || self.parts.iter().any(f)
    }
}

/// The answers [`ItemTree::held`] gave, kept once the tree is whole ([`ItemTree::seal`]).
/// It is no part of what a tree is: two trees are the same whatever was asked of them, and a
/// copy starts without one, since a copy is made to be added to.
#[derive(Default)]
pub(crate) struct Memo(Mutex<Option<HashMap<Ty, Arc<Held>>>>);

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

struct Walk<'a> {
    tree: &'a ItemTree,
    parts: Vec<Part>,
    seen: HashSet<Part>,
    open: bool,
}

impl Walk<'_> {
    fn walk(&mut self, ty: &Ty, via: Via, slot: bool) {
        if self.open {
            return;
        }
        // A type that holds itself with arguments that double (`S<T>` holding an
        // `S<(T, T)>`, refused where it is declared) is never met twice, and is soon too
        // large to tell from another.
        let size = std::cell::Cell::new(0usize);
        if ty.any(&|_| {
            size.set(size.get() + 1);
            size.get() > ItemTree::WALKED
        }) {
            self.open = true;
            return;
        }
        let part = Part {
            ty: ty.clone(),
            via,
            slot,
        };
        if !self.seen.insert(part.clone()) {
            return;
        }
        if self.parts.len() >= ItemTree::WALKED {
            self.open = true;
            return;
        }
        self.parts.push(part);
        match ty {
            Ty::Tuple(ts) | Ty::Errors(ts) => {
                for t in ts.iter() {
                    self.walk(t, via, true);
                }
            }
            Ty::Array(t, _) | Ty::Slice(t) | Ty::Buf(t) | Ty::Quantity(t, _) => {
                self.walk(t, via, true);
            }
            // A `str` is its bytes: a borrow of one is a borrow of them.
            Ty::Str => self.walk(&Ty::Slice(Arc::new(Ty::Num(Num::U8))), via, slot),
            Ty::Ref(mutable, t) => self.walk(t, via.borrowed(*mutable), false),
            Ty::Ptr(_, t) => self.walk(t, via.pointed(), true),
            Ty::FnPtr(ps, r) => {
                for t in ps.iter() {
                    self.walk(t, Via::Named, true);
                }
                self.walk(r, Via::Named, true);
            }
            Ty::Dyn(tr, fixed) => {
                for t in tr.args.iter().chain(fixed.iter().map(|(_, t)| t)) {
                    self.walk(t, Via::Named, true);
                }
            }
            Ty::Closure(c) => {
                for t in c.captures.iter() {
                    self.walk(t, via, true);
                }
                for t in (c.args.iter().chain(c.params.iter())).chain([&c.ret, &c.fails]) {
                    self.walk(t, Via::Named, true);
                }
            }
            Ty::Anon(a) => {
                for t in a.captures().iter() {
                    self.walk(t, via, true);
                }
                for t in (a.trait_ref.args.iter()).chain(a.methods.iter().map(|(_, t)| t)) {
                    self.walk(t, Via::Named, true);
                }
            }
            Ty::Refined(_, _, args) => {
                // A refinement holds what its base holds (`refine.view.1`).
                let base = self.tree.base(ty);
                if base != *ty {
                    self.walk(&base, via, slot);
                }
                for t in args.iter() {
                    self.walk(t, Via::Named, true);
                }
            }
            Ty::Adt(a, _, args) => {
                let n = self
                    .tree
                    .adts
                    .get(*a as usize)
                    .map_or(0, |d| d.variants.len());
                for v in 0..n as u32 {
                    for t in self.tree.field_types(ty, v) {
                        self.walk(&t, via, true);
                    }
                }
                // What it may hold where no field shows: behind a raw pointer, as an `Rc`
                // does, or in the runtime, as a channel's end does.
                for t in args.iter() {
                    self.walk(t, via, true);
                }
            }
            Ty::Assoc(a) => {
                self.walk(&a.self_ty, Via::Named, true);
                for t in a.trait_ref.args.iter() {
                    self.walk(t, Via::Named, true);
                }
            }
            Ty::Opaque(o) => {
                for t in o.args.iter() {
                    self.walk(t, Via::Named, true);
                }
            }
            _ => {}
        }
    }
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
        if let Some(memo) = &*self.held.0.lock().expect("no walk panics holding it")
            && let Some(h) = memo.get(ty)
        {
            return h.clone();
        }
        let mut w = Walk {
            tree: self,
            parts: Vec::new(),
            seen: HashSet::new(),
            open: false,
        };
        w.walk(ty, Via::Own, false);
        let held = Arc::new(Held {
            parts: w.parts,
            open: w.open,
        });
        if let Some(memo) = &mut *self.held.0.lock().expect("no walk panics holding it") {
            memo.insert(ty.clone(), held.clone());
        }
        held
    }

    fn is_view_adt(&self, t: &Ty) -> bool {
        matches!(t, Ty::Adt(a, ..) if self.adts.get(*a as usize).is_some_and(|d| d.is_view))
    }

    /// Whether `ty` is a `dyn Trait` whose trait has `Owned` as a supertrait: a value of it
    /// holds no borrow.
    fn owned_dyn(&self, ty: &Ty) -> bool {
        let Ty::Dyn(d, _) = ty else {
            return false;
        };
        self.lang(Lang::Owned).is_some_and(|o| {
            crate::traits::with_supertraits(self, ty, d)
                .iter()
                .any(|t| t.trait_ == o)
        })
    }

    /// Whether values of `ty` are second-class (`memory.md`: View types): it is, holds,
    /// reaches or names a borrow, a closure or a view.
    pub fn is_view(&self, ty: &Ty) -> bool {
        self.held(ty).any(|p| {
            matches!(p.ty, Ty::Ref(..) | Ty::Closure(_) | Ty::Anon(_)) || self.is_view_adt(&p.ty)
        })
    }

    /// Whether `ty` is, or a value of it holds, reaches or names, a type `hit` says.
    pub fn holds_where(&self, ty: &Ty, hit: &dyn Fn(&Ty) -> bool) -> bool {
        self.held(ty).any(|p| hit(&p.ty))
    }

    /// Whether `ty` is, or a value of it holds by value (in a field, an element, a capture or
    /// a type argument; not behind a borrow or a raw pointer), a type `hit` says.
    fn owns_where(&self, ty: &Ty, hit: &dyn Fn(&Ty) -> bool) -> bool {
        self.held(ty).any(|p| p.via == Via::Own && hit(&p.ty))
    }

    /// Whether something may be changed through a value of type `ty`, or kept in one to be
    /// changed later: it is or holds a `&mut` borrow, a closure, or a type not known here (a
    /// `dyn` value, a type parameter, an `impl Trait`, an associated type), which may be
    /// either. A shared borrow changes nothing.
    pub fn may_change(&self, ty: &Ty) -> bool {
        self.holds_where(ty, &|t| {
            matches!(
                t,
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
        self.holds_where(ty, &|t| matches!(t, Ty::Ref(true, _)))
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
        self.holds_where(ty, &|t| match t {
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
        self.holds_where(ty, &|t| self.is_cell(t) && self.may_change(t))
    }

    /// Whether a value of type `ty` may hold memory an allocator gave (`alloc.view.1`): a
    /// buffer, a borrow or a raw pointer (which may point into one: an `Rc`'s value is behind
    /// one), anywhere in it; or a type not known yet.
    pub fn may_own_heap(&self, ty: &Ty) -> bool {
        self.owns_where(ty, &|t| {
            matches!(
                t,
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
        self.owns_where(ty, &|t| matches!(t, Ty::Buf(_) | Ty::Ptr(..)) || unknown(t))
    }

    /// Whether code given a value of type `ty` can take out of it memory an allocator gave
    /// (`alloc.view.1`): it is given a buffer or a raw pointer by value or behind a `&mut`
    /// borrow, which it can move out or swap; or it is given, behind a shared borrow, what
    /// gives a second owner of the same memory (an `Rc`), a cell, or a type not known here.
    pub fn gives_heap(&self, ty: &Ty) -> bool {
        self.held(ty).any(|p| match p.via {
            Via::Named => false,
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
        self.held(ty).any(|p| match p.via {
            Via::Named => false,
            Via::Shared => self.is_shared_state(&p.ty),
            _ => matches!(p.ty, Ty::Ref(true, _)) || self.is_shared_state(&p.ty),
        })
    }

    /// Whether a place of type `ty` can be changed through a shared borrow of it: it holds
    /// or reaches state changed without a `&mut` borrow.
    pub fn shared_writes(&self, ty: &Ty) -> bool {
        self.held(ty)
            .any(|p| p.via != Via::Named && self.is_shared_state(&p.ty))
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
        (held.parts.iter())
            .find(|p| {
                p.via != Via::Named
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
        self.owns_where(ty, &|t| match t {
            Ty::Dyn(..) | Ty::Param(..) | Ty::Opaque(_) | Ty::Assoc(_) => true,
            Ty::Adt(a, ..) => self.is_cell(t) || self.lang(Lang::Scope) == Some(*a),
            _ => false,
        })
    }

    /// Whether a borrow can be put, through a value of type `ty`, in a place that outlives
    /// the value: it holds a `&mut` borrow of what holds borrows (`view.borrow.1`: a `&mut
    /// Vec<&int>`, a view with one in a field, a closure that captured one).
    pub fn may_take_borrow(&self, ty: &Ty) -> bool {
        self.holds_where(
            ty,
            &|t| matches!(t, Ty::Ref(true, to) if self.is_view(to) || self.owns_dyn(to)),
        )
    }

    /// Whether `ty` is, or a value of it holds, reaches or names, a `dyn Trait` that may hold
    /// a borrow: one whose trait has not `Owned` as a supertrait (`view.borrow.4`).
    pub fn holds_dyn(&self, ty: &Ty) -> bool {
        self.holds_where(ty, &|t| matches!(t, Ty::Dyn(..)) && !self.owned_dyn(t))
    }

    /// Whether a place of type `ty` holds such a `dyn` value in a place of its own, a
    /// `Box<dyn Trait>`, which a new value can be put in: not a `dyn Trait` itself, nor a
    /// borrow of one (`&mut dyn Trait`), which only the trait's methods change.
    pub fn owns_dyn(&self, ty: &Ty) -> bool {
        self.held(ty)
            .any(|p| p.slot && matches!(p.ty, Ty::Dyn(..)) && !self.owned_dyn(&p.ty))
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
        for p in held.parts.iter().filter(|p| p.via != Via::Named) {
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
                        .any(|q| q.via != Via::Named && matches!(q.ty, Ty::Ref(..)));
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
            if matches!(p.via, Via::Shared | Via::Named) {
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
        self.held(ty).any(|p| {
            p.via != Via::Named
                && match &p.ty {
                    Ty::Param(..) | Ty::Assoc(_) | Ty::Opaque(_) => !owned.contains(&p.ty),
                    Ty::Dyn(..) => !self.owned_dyn(&p.ty),
                    _ => false,
                }
        })
    }

    /// Whether dropping a value of type `ty` may read a borrow the value holds
    /// (`view.borrow.9`). Letting a borrow go reads nothing, and neither does dropping what
    /// holds one where no destructor is written for it: a `Vec<&T>` frees its storage, a
    /// tuple or a struct drops its parts. A destructor written for a type that holds a
    /// borrow may read it (an `Rc<&T>`'s is taken to, as any other), and so may that of a
    /// type not known here. `owned` are the types the bounds in scope say hold no borrow.
    pub fn drop_reads(&self, ty: &Ty, owned: &[Ty]) -> bool {
        self.held(ty).any(|p| {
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
        })
    }
}
