//! The prelude's functions a runner calls for a form no call in the source names: a key for
//! each ([`Helper`]), so the runners and the list of what a program reaches name them alike,
//! and none finds one by a name of its own.

use moddil_sema::{FnId, ItemTree};

/// A function of the prelude that a runner calls itself.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Helper {
    /// `__heap_alloc`: a `Buf`'s storage, from the allocator in scope, in compiled code of a
    /// program that installs one (`alloc.make.1`).
    HeapAlloc,
    /// `__heap_realloc`: its storage grown or shrunk, by the allocator it came from
    /// (`alloc.keep.1`).
    HeapRealloc,
    /// `__heap_free`: its storage freed, by the allocator it came from.
    HeapFree,
    /// `__heap_try_realloc`: its storage made, grown or shrunk, or null where there is no room
    /// (`alloc.try.1`).
    HeapTryRealloc,
    /// `__try_alloc_by`: storage from an allocator, or null, in the interpreter.
    TryAllocBy,
    /// `__try_realloc_by`: storage grown or shrunk by its allocator, or null, in the
    /// interpreter.
    TryReallocBy,
    /// `__alloc_by`: storage from an allocator, in the interpreter.
    AllocBy,
    /// `__realloc_by`: storage grown or shrunk by its allocator, in the interpreter.
    ReallocBy,
    /// `__free_by`: storage freed by its allocator, in the interpreter.
    FreeBy,
    /// `__rc_claim`: the bias of an `Rc` a task is moved, handed to it (`rc.task.2`).
    RcClaim,
    /// `__sender_held`: a channel's sender a task is moved is known to be its.
    SenderHeld,
    /// `__receiver_held`: a channel's receiver a task is moved is known to be its.
    ReceiverHeld,
    /// `__sender_lent`: the same of a sender a task is lent, a borrow among its captures.
    SenderLent,
    /// `__receiver_lent`: the same of a receiver a task is lent.
    ReceiverLent,
    /// `__sender_shared`: the same of a sender in the value of an `Rc` a task is moved.
    SenderShared,
    /// `__receiver_shared`: the same of a receiver in the value of an `Rc` a task is moved.
    ReceiverShared,
    /// `__decimal_fits`: whether a literal fits a decimal type, for the check of generic
    /// code's literals (`refine.generic.1`).
    DecimalFits,
    /// `String::from_str`: the texts of the `Trapped` an isolated scope that trapped fails
    /// with, in compiled code (`task.isolate.1`).
    StringFromStr,
    /// `String::as_str`: the text of a message logged, in compiled code (`obs.log.1`).
    StringAsStr,
    /// `__task_begin`: a task begins, which a tracer in scope is told of as a span
    /// (`obs.span.5`).
    TaskBegin,
    /// `__task_end`: the task ends, however it does but by a trap.
    TaskEnd,
}

impl Helper {
    /// Every one.
    pub const ALL: [Helper; 21] = [
        Helper::HeapAlloc,
        Helper::HeapRealloc,
        Helper::HeapFree,
        Helper::HeapTryRealloc,
        Helper::TryAllocBy,
        Helper::TryReallocBy,
        Helper::AllocBy,
        Helper::ReallocBy,
        Helper::FreeBy,
        Helper::RcClaim,
        Helper::SenderHeld,
        Helper::ReceiverHeld,
        Helper::SenderLent,
        Helper::ReceiverLent,
        Helper::SenderShared,
        Helper::ReceiverShared,
        Helper::DecimalFits,
        Helper::StringFromStr,
        Helper::StringAsStr,
        Helper::TaskBegin,
        Helper::TaskEnd,
    ];

    /// The name of the prelude's function: a `String`'s method's, for the last two.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Helper::HeapAlloc => "__heap_alloc",
            Helper::HeapRealloc => "__heap_realloc",
            Helper::HeapFree => "__heap_free",
            Helper::HeapTryRealloc => "__heap_try_realloc",
            Helper::TryAllocBy => "__try_alloc_by",
            Helper::TryReallocBy => "__try_realloc_by",
            Helper::AllocBy => "__alloc_by",
            Helper::ReallocBy => "__realloc_by",
            Helper::FreeBy => "__free_by",
            Helper::RcClaim => "__rc_claim",
            Helper::SenderHeld => "__sender_held",
            Helper::ReceiverHeld => "__receiver_held",
            Helper::SenderLent => "__sender_lent",
            Helper::ReceiverLent => "__receiver_lent",
            Helper::SenderShared => "__sender_shared",
            Helper::ReceiverShared => "__receiver_shared",
            Helper::DecimalFits => "__decimal_fits",
            Helper::StringFromStr => "from_str",
            Helper::StringAsStr => "as_str",
            Helper::TaskBegin => "__task_begin",
            Helper::TaskEnd => "__task_end",
        }
    }

    /// The function, in `items`: `None` without the prelude.
    #[must_use]
    pub fn func(self, items: &ItemTree) -> Option<FnId> {
        match self {
            Helper::StringFromStr | Helper::StringAsStr => {
                items.builtin_method(&items.string_ty(), self.name())
            }
            _ => items.prelude_fn(self.name()),
        }
    }
}
