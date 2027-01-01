//! The ids of a program's items: a type for each kind, so that a function's is never taken for a
//! type's, and the table each indexes ([`IdVec`]), which takes no other.

use std::fmt;
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut, Index, IndexMut};

/// An index into a table of one kind of thing ([`IdVec`]).
pub trait Id: Copy + Eq {
    /// The id of the thing at `index`.
    ///
    /// # Panics
    ///
    /// Past 2^32 things, which no program has.
    fn new(index: usize) -> Self;

    /// Where the thing is.
    fn index(self) -> usize;
}

macro_rules! ids {
    ($($(#[$doc:meta])* $name:ident,)*) => {
        $(
            $(#[$doc])*
            #[derive(
                Clone,
                Copy,
                PartialEq,
                Eq,
                Hash,
                PartialOrd,
                Ord,
                serde::Serialize,
                serde::Deserialize,
            )]
            pub struct $name(u32);

            impl $name {
                /// The id of the thing at `index`.
                ///
                /// # Panics
                ///
                /// Past 2^32 things, which no program has.
                #[must_use]
                pub fn new(index: usize) -> $name {
                    $name(u32::try_from(index).expect("fewer than 2^32 of a kind"))
                }

                /// Where the thing is.
                #[must_use]
                pub const fn index(self) -> usize {
                    self.0 as usize
                }

                /// Its place as a `u32`: what is written in data and code made of it.
                pub const fn raw(self) -> u32 {
                    self.0
                }

                /// The id of the thing `n` after it.
                #[must_use]
                pub fn after(self, n: usize) -> $name {
                    $name::new(self.index() + n)
                }
            }

            impl Id for $name {
                fn new(index: usize) -> $name {
                    $name::new(index)
                }

                fn index(self) -> usize {
                    $name::index(self)
                }
            }

            /// The number alone: the field or the variant it is in names its kind.
            impl fmt::Debug for $name {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    write!(f, "{}", self.0)
                }
            }

            impl std::str::FromStr for $name {
                type Err = std::num::ParseIntError;

                fn from_str(s: &str) -> Result<$name, Self::Err> {
                    s.parse().map($name)
                }
            }

            impl fmt::Display for $name {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    write!(f, "{}", self.0)
                }
            }
        )*
    };
}

ids! {
    /// A function, among [`ItemTree::fns`](crate::ItemTree::fns): a method or a const item too.
    FnId,
    /// A struct or an enum, among [`ItemTree::adts`](crate::ItemTree::adts).
    AdtId,
    /// A `type` item, an alias or a refinement, among [`ItemTree::types`](crate::ItemTree::types).
    TypeId,
    /// A trait, among [`ItemTree::traits`](crate::ItemTree::traits).
    TraitId,
    /// An impl, among [`ItemTree::impls`](crate::ItemTree::impls).
    ImplId,
    /// A test, among [`ItemTree::tests`](crate::ItemTree::tests).
    TestId,
    /// A `dimension` item, among [`ItemTree::dimensions`](crate::ItemTree::dimensions).
    DimensionId,
    /// A `unit` item, among [`ItemTree::units`](crate::ItemTree::units).
    UnitId,
    /// A module, among [`ItemTree::modules`](crate::ItemTree::modules).
    ModuleId,
    /// A mod, among [`ItemTree::mods`](crate::ItemTree::mods).
    ModId,
    /// A file, among the program's.
    FileId,
    /// A type parameter, among its item's ([`Generics::params`](crate::Generics::params)).
    ParamId,
}

impl FnId {
    /// A function not known yet: that of an opaque type in a signature being read, or the derive
    /// function of a trait whose `#[derive_by]` is not resolved.
    pub(crate) const UNKNOWN: FnId = FnId(u32::MAX);
}

impl ParamId {
    /// `Self`, in a trait's items.
    pub const SELF: ParamId = ParamId(0);

    /// What `Self` is in the signature of an attribute's key, until what the key is written on
    /// is known.
    pub(crate) const SUBJECT: ParamId = ParamId(u32::MAX);
}

impl ModuleId {
    /// The prelude's module, the first.
    pub const PRELUDE: ModuleId = ModuleId(0);
}

impl ModId {
    /// The mod being built, the first.
    pub const ROOT: ModId = ModId(0);

    /// The mod the prelude's module belongs to: none of the program's.
    pub const PRELUDE: ModId = ModId(u32::MAX);
}

/// The things of one kind, in order, each found by its id.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(
    transparent,
    bound(
        serialize = "T: serde::Serialize",
        deserialize = "T: serde::Deserialize<'de>"
    )
)]
pub struct IdVec<I, T> {
    things: Vec<T>,
    #[serde(skip)]
    kind: PhantomData<fn(I) -> I>,
}

impl<I: Id, T> IdVec<I, T> {
    /// Adds `thing`, the last; its id.
    pub fn push(&mut self, thing: T) -> I {
        let id = self.next_id();
        self.things.push(thing);
        id
    }

    /// The id the next thing added has.
    pub fn next_id(&self) -> I {
        I::new(self.things.len())
    }

    /// The thing `id` is of, if there is one.
    pub fn get(&self, id: I) -> Option<&T> {
        self.things.get(id.index())
    }

    /// As [`IdVec::get`], to change.
    pub fn get_mut(&mut self, id: I) -> Option<&mut T> {
        self.things.get_mut(id.index())
    }

    /// Puts a thing in before the one with `id`, which changes the id of that one and of each
    /// after it.
    pub(crate) fn insert(&mut self, id: I, thing: T) {
        self.things.insert(id.index(), thing);
    }

    /// Every id, in order.
    pub fn ids(&self) -> impl DoubleEndedIterator<Item = I> + ExactSizeIterator + use<I, T> {
        (0..self.things.len()).map(I::new)
    }

    /// Each thing with its id, in order.
    pub fn entries(&self) -> impl DoubleEndedIterator<Item = (I, &T)> + ExactSizeIterator {
        (self.things.iter().enumerate()).map(|(i, t)| (I::new(i), t))
    }

    /// The id of the first thing `is` is true of.
    pub fn id_of(&self, is: impl FnMut(&T) -> bool) -> Option<I> {
        self.things.iter().position(is).map(I::new)
    }

    /// The ids from the `first` thing's on, in order.
    pub fn ids_from(
        &self,
        first: usize,
    ) -> impl DoubleEndedIterator<Item = I> + ExactSizeIterator + use<I, T> {
        (first..self.things.len()).map(I::new)
    }

    /// The things from the `first` of them on.
    pub fn since(&self, first: usize) -> &[T] {
        &self.things[first..]
    }
}

impl<I, T> Deref for IdVec<I, T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        &self.things
    }
}

impl<I, T> DerefMut for IdVec<I, T> {
    fn deref_mut(&mut self) -> &mut [T] {
        &mut self.things
    }
}

impl<I: Id, T> Index<I> for IdVec<I, T> {
    type Output = T;

    fn index(&self, id: I) -> &T {
        &self.things[id.index()]
    }
}

impl<I: Id, T> IndexMut<I> for IdVec<I, T> {
    fn index_mut(&mut self, id: I) -> &mut T {
        &mut self.things[id.index()]
    }
}

impl<I, T> Extend<T> for IdVec<I, T> {
    fn extend<X: IntoIterator<Item = T>>(&mut self, more: X) {
        self.things.extend(more);
    }
}

impl<I, T> FromIterator<T> for IdVec<I, T> {
    fn from_iter<X: IntoIterator<Item = T>>(things: X) -> IdVec<I, T> {
        IdVec::from(Vec::from_iter(things))
    }
}

impl<I, T> From<Vec<T>> for IdVec<I, T> {
    fn from(things: Vec<T>) -> IdVec<I, T> {
        IdVec {
            things,
            kind: PhantomData,
        }
    }
}

impl<'a, I, T> IntoIterator for &'a IdVec<I, T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.things.iter()
    }
}

impl<'a, I, T> IntoIterator for &'a mut IdVec<I, T> {
    type Item = &'a mut T;
    type IntoIter = std::slice::IterMut<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.things.iter_mut()
    }
}

impl<I, T> Default for IdVec<I, T> {
    fn default() -> IdVec<I, T> {
        IdVec::from(Vec::new())
    }
}

impl<I, T: Clone> Clone for IdVec<I, T> {
    fn clone(&self) -> IdVec<I, T> {
        IdVec::from(self.things.clone())
    }
}

impl<I, T: PartialEq> PartialEq for IdVec<I, T> {
    fn eq(&self, other: &IdVec<I, T>) -> bool {
        self.things == other.things
    }
}

impl<I, T: Eq> Eq for IdVec<I, T> {}

impl<I, T: std::hash::Hash> std::hash::Hash for IdVec<I, T> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.things.hash(state);
    }
}

impl<I, T: fmt::Debug> fmt::Debug for IdVec<I, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.things.fmt(f)
    }
}
