//! What a backend knows of the program it lowers and does its own way ([`Emit`]), and the
//! body being lowered ([`Ctx`]).

use moddil_cast::Fit;
use moddil_mir::CompileError;
use std::sync::Arc;

use moddil_layout::{Layout, Layouts, Pass, Scalar, TargetSpec, pass_of, scalar_of};
use moddil_mir::{
    BlockId, Body, Code, Instance, Mono, Operand, Place, SimdOp, Site, Terminator, TrapClass,
};
use moddil_rt::RtFn;
use moddil_sema::{ClosureTy, Db, FileId, FnId, Item, ItemTree, Program, TraitRef, Ty};
use moddil_syntax::TextRange;

use crate::{Ir, PlaceRef, Val};

/// How many threads the compiled code may run on at once (`runtime.md`: Starting a program): a
/// one-thread build, as WASM is, reads and writes atomics plainly (`core.atomic.1`), checks for
/// preemption nowhere, and asks for the running task's number with a call.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Threads {
    /// One thread: under the deterministic runtime only.
    One,
    /// Several, as the parallel runtime runs tasks on.
    #[default]
    Many,
}

/// The body being lowered, and where in it the lowering is.
pub struct Ctx<'a> {
    /// An instance's body, or a type's glue: its types are concrete.
    pub body: &'a Body,
    /// The instance's type arguments, which a `const { }` block's value is computed for.
    pub targs: &'a [Ty],
    /// The file its code is from.
    pub file: FileId,
    /// Whether it is `#[track_caller]`, the prelude's or derived code: its traps are reported
    /// where untracked code called it.
    pub tracked: bool,
    /// Whether it is a closure's body, which takes its captures by pointer.
    pub closure: bool,
    /// Whether its loops and calls are safe points: in code that may run on several threads,
    /// unless the function is `#[bounded]` (`attr.bounded.1`).
    pub safe_points: bool,
    /// Whether the function returns a status first, and takes where its error goes last.
    pub status: bool,
    /// Where the terminator being lowered is.
    pub span: TextRange,
    /// The block and statement being lowered (the statement past the last: the terminator),
    /// which says where unwinding from here goes.
    pub point: (usize, usize),
    /// Each local's layout ([`Body::layouts`]).
    pub frame: Vec<Arc<Layout>>,
    /// For each block, the call put in place that it is of ([`Body::inlined`]), if any.
    pub put_in: Vec<Option<u32>>,
    /// Where the call is, if the block being lowered is of a call put in place: its code is
    /// the callee's, tracked code, with the call's source for its own, so that is where a
    /// check of it fails and where a call it makes is made.
    pub in_call: Option<TextRange>,
}

impl<'a> Ctx<'a> {
    /// `body`, `code`'s, nothing of it lowered yet, in a function that returns a status if
    /// `status`; its code may be preempted if `preempts`.
    pub fn new(
        items: &ItemTree,
        code: &'a Code,
        body: &'a Body,
        preempts: bool,
        status: bool,
    ) -> Self {
        // Glue is the lowering's own: it checks for preemption nowhere.
        let (targs, closure, bounded): (&[Ty], bool, bool) = match code {
            Code::Item(Instance { item, targs }) => (
                targs,
                matches!(item, Item::Closure(..)),
                matches!(item, Item::Fn(f) if items.fns[*f].bounded),
            ),
            Code::Drop(_)
            | Code::Rebias(_)
            | Code::Shared(_)
            | Code::AnonThunk(..)
            | Code::KeptThunk(..)
            | Code::FromC(_) => (&[], false, true),
            Code::CallOnce(_) => (&[], true, true),
        };
        Ctx {
            body,
            targs,
            file: body.src.file().unwrap_or(FileId::new(0)),
            tracked: body.track_caller || !body.src.is_file(),
            closure,
            safe_points: preempts && !bounded,
            status,
            span: TextRange::default(),
            point: (0, 0),
            frame: Vec::new(),
            put_in: body.inlined_at(),
            in_call: None,
        }
    }

    /// The cleanup block that unwinding from the point being lowered runs, if it does anything
    /// but unwind on in the caller.
    pub fn cleanup(&self) -> Option<usize> {
        if self.body.cleanups.is_empty() {
            return None;
        }
        let (b, k) = self.point;
        let mut target = self.body.cleanup_at(b, k).index();
        // A block that only resumes in the caller does nothing.
        loop {
            let bb = &self.body.blocks[target];
            match bb.terminator {
                Terminator::Goto(next) if bb.statements.is_empty() => target = next.index(),
                Terminator::Resume if bb.statements.is_empty() => return None,
                _ => return Some(target),
            }
        }
    }
}

/// What a call runs: a function, or one through a pointer (a vtable's), with its parameters,
/// its result's type and whether it returns a status.
pub enum Run<I: Ir> {
    /// A declared function.
    Direct(I::Func),
    /// The function at this address.
    Indirect(I::V, Vec<Ty>, Ty, bool),
}

/// What a call gave: its status, of a function that returns one (0, or 2 for an error), and
/// the parts of its result, as it crosses a call ([`Pass`]).
pub struct Given<I: Ir> {
    /// The status.
    pub status: Option<I::V>,
    /// The result's parts.
    pub parts: Vec<I::V>,
}

/// A backend lowering one body: the program it is of, and what each backend does in its own
/// way. The lowering itself is the traits every `Emit` has ([`crate::Places`] and the others).
pub trait Emit<'a, 'db: 'a>: Ir {
    /// The body, and where in it the lowering is.
    fn cx(&self) -> &Ctx<'a>;
    /// The same, to go on.
    fn cx_mut(&mut self) -> &mut Ctx<'a>;
    /// The program's instances.
    fn mono(&self) -> &Mono<'db>;
    /// The program, as the compiler knows it.
    fn program(&self) -> (&'db dyn Db, Program);
    /// The program's items.
    fn items(&self) -> &'db ItemTree;
    /// The types' layouts.
    fn layouts(&self) -> &Layouts<'db>;
    /// The same, to lay out a type.
    fn layouts_mut(&mut self) -> &mut Layouts<'db>;
    /// What the code is for.
    fn spec(&self) -> &TargetSpec;
    /// How many threads it may run on.
    fn threads(&self) -> Threads;
    /// Whether the program installs an allocator (`alloc.with.1`): then a `Buf`'s storage is
    /// made, grown and freed through the prelude's `__heap_*`; if not, through the runtime.
    fn uses_alloc(&self) -> bool;

    // ----- what the code points to -----------------------------------------------------------

    /// The address of `text`'s bytes.
    fn text_data(&mut self, text: &str) -> Result<Self::V, CompileError>;
    /// The address of `ty`'s vtable for trait `tr`.
    fn vtable(&mut self, ty: &Ty, tr: &TraitRef) -> Result<Self::V, CompileError>;
    /// The address of the table of the `Error` vtables of error set `errors`'s members.
    fn error_vtables(&mut self, errors: &Ty) -> Result<Self::V, CompileError>;
    /// Function `f`'s address as a C function pointer (`type.fnptr.1`): a C function's own, or
    /// a Moddil function's C-ABI wrapper's.
    fn fn_pointer(&mut self, f: FnId) -> Result<Self::V, CompileError>;
    /// A C-ABI drop of `ty`, which needs one, for the runtime.
    fn c_drop(&mut self, ty: &Ty) -> Result<Self::V, CompileError>;
    /// The address of `const` item `f`'s slot for `targs`, its value a `ty`
    /// ([`moddil_layout::statics`]).
    fn static_slot(&mut self, f: FnId, targs: &[Ty], ty: &Ty) -> Result<Self::V, CompileError>;
    /// The address of what the scheduler runs a task of closure type `c` with.
    fn task_code(&mut self, c: &ClosureTy) -> Result<Self::V, CompileError>;
    /// The address of the word that holds the running task's number, in code that may run on
    /// several threads ([`moddil_rt::NO_TASK`] in it if the thread is to be asked).
    fn running_task(&mut self) -> Option<Self::V>;
    /// The address of `const` item `f`'s value for `targs`, a `ty`, if compiling computes it
    /// (`comptime.static.1`).
    fn frozen_static(
        &mut self,
        f: FnId,
        targs: &[Ty],
        ty: &Ty,
    ) -> Result<Option<Self::V>, CompileError>;
    /// The address of the value of the `const { }` block whose item is `item`, a `ty`, for
    /// the instance of type arguments `targs` (`comptime.block.2`).
    fn frozen_block(&mut self, item: Item, targs: &[Ty], ty: &Ty) -> Result<Self::V, CompileError>;

    // ----- functions -------------------------------------------------------------------------

    /// Function `f` for `targs`, declared (and to be compiled).
    fn declare_fn(&mut self, f: FnId, targs: &[Ty]) -> Result<Self::Func, CompileError>;
    /// An instance, declared.
    fn declare(&mut self, instance: &Instance) -> Result<Self::Func, CompileError>;
    /// A closure's body, or what calls it once, declared.
    fn declare_body(&mut self, code: &Code) -> Result<Self::Func, CompileError>;
    /// A type's glue, declared: a function of the value's address.
    fn glue_fn(&mut self, code: &Code) -> Result<Self::Func, CompileError>;
    /// Whether a declared function returns a status.
    fn fails(&self, f: &Self::Func) -> bool;
    /// Calls `run` with `vals`, counting the frame, at `range`. It unwinds to the point's
    /// cleanup; the code goes on where it returned.
    fn call_counted(
        &mut self,
        run: Run<Self>,
        vals: Vec<Self::V>,
        range: TextRange,
    ) -> Result<Given<Self>, CompileError>;
    /// Returns from the function: `status` if it returns one, and the parts of its result.
    fn give(&mut self, status: Option<u8>, parts: &[Self::V]);

    // ----- the frame -------------------------------------------------------------------------

    /// Where local `i` is, `whole` if all of it is meant.
    fn local(&mut self, i: usize, whole: bool) -> Result<crate::Home<Self>, CompileError>;
    /// The value kept at `k`, a `ty`.
    fn read_kept(&mut self, k: Self::Kept, ty: &Ty) -> Result<Val<Self>, CompileError>;
    /// Stores `v` at `k`.
    fn write_kept(&mut self, k: Self::Kept, v: Val<Self>) -> Result<(), CompileError>;
    /// An address to write the value kept at `k` through, until [`Emit::written`].
    fn kept_addr(&mut self, k: Self::Kept) -> Result<Self::V, CompileError>;
    /// Copies `from` to `dest` where neither goes through memory: whether it did.
    fn copy_kept(&mut self, _dest: &PlaceRef<Self>, _from: &Place) -> bool {
        false
    }
    /// After `place` is assigned.
    fn written(&mut self, _place: &Place) {}
    /// MIR block `b`'s block.
    fn block(&self, b: BlockId) -> Result<Self::Block, CompileError>;
    /// Where an error this body raises goes.
    fn error_out(&self) -> Option<Self::V>;

    // ----- leaving the function --------------------------------------------------------------

    /// A new site, and its number.
    fn number_site(&mut self, site: Site) -> u32;
    /// Site `n` as the runtime is given it.
    fn site_value(&mut self, n: u32) -> Self::V;
    /// Ends the block by recording a trap at site `n` with the runtime's `rt`, then leaving as
    /// the status it gives says ([`Emit::not_returned`]).
    fn trap_at(&mut self, n: u32, rt: RtFn);
    /// Ends the block by throwing an exception of `status` from this frame:
    /// [`moddil_rt::unwind::ABORT`], a trap that ends the run, which runs no cleanup; or
    /// [`moddil_rt::unwind::UNWIND`], unwinding on in the caller.
    fn raise(&mut self, status: u8);
    /// The same, where a correct program never is, or unwinding already goes on: no way out of
    /// its own.
    fn raise_on(&mut self, status: u8) {
        self.raise(status);
    }
    /// Ends the block by unwinding from the point being lowered: its cleanup code, which ends
    /// by unwinding on in the caller; or, with none, on in the caller from here.
    fn unwind(&mut self);
    /// Ends the block after a status other than 0 or 2: 3 unwinds from here, anything else (a
    /// trap) ends the run.
    fn not_returned(&mut self, status: Self::V);
    /// In a body whose loops and calls are safe points: the address of the word its calls
    /// compare their depth with, which the runtime makes 0 to ask the running task to give way.
    fn limit(&mut self) -> Option<Self::V>;

    // ----- C, and vectors --------------------------------------------------------------------

    /// A call of C function `f` (`ffi.extern.1`), in the platform's C convention.
    fn foreign(
        &mut self,
        f: FnId,
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<(), CompileError>;
    /// A call of a C function pointer (`type.fnptr.1`), of the value with the arguments' tuple.
    fn fn_ptr_call(
        &mut self,
        params: &[Ty],
        ret: &Ty,
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<(), CompileError>;
    /// `Simd`'s or `Mask`'s `op` of `args` into `d`, on lanes `n` of type `t`, with the vector
    /// instructions this backend chooses itself: whether it did. If not, it is done lane by
    /// lane.
    fn on_vectors(
        &mut self,
        _op: SimdOp,
        _t: &Ty,
        _n: usize,
        _args: &[Operand],
        _d: &PlaceRef<Self>,
        _range: TextRange,
    ) -> Result<bool, CompileError> {
        Ok(false)
    }

    // ----- what follows ----------------------------------------------------------------------

    /// `ty`'s layout.
    fn layout(&mut self, ty: &Ty) -> Result<Arc<Layout>, CompileError> {
        Ok(self.layouts_mut().of(ty)?)
    }

    /// The scalar a `ty` is, if it is one with bytes.
    fn scalar(&self, ty: &Ty) -> Result<Scalar, CompileError> {
        scalar_of(ty, self.layouts().word())?
            .ok_or_else(|| CompileError::unsupported(format!("a `{ty}` as a scalar")))
    }

    /// How a `ty` crosses a call.
    fn pass(&mut self, ty: &Ty) -> Result<Pass, CompileError> {
        Ok(pass_of(&*self.layout(ty)?))
    }

    /// How many bytes a word (a pointer, a length in a wide borrow or a `Buf`) is.
    fn wb(&self) -> u32 {
        self.layouts().word_bytes()
    }

    /// Where word `slot` of a vtable is ([`moddil_layout::vtable`]), in bytes.
    fn vtable_at(&self, slot: usize) -> u32 {
        self.wb() * slot.fit::<u32>()
    }

    /// Where word `word` of a wide pointer is ([`moddil_layout::wide`]), in bytes.
    fn wide_at(&self, word: u32) -> u32 {
        self.wb() * word
    }

    /// A new site, as the runtime is given it.
    fn site(&mut self, site: Site) -> Self::V {
        let n = self.number_site(site);
        self.site_value(n)
    }

    /// Goes on after `status` if it is 0; otherwise passes it on, as [`Emit::not_returned`].
    fn passed_on(&mut self, status: Self::V) {
        let (ok, not) = (self.new_block(), self.new_block());
        let zero = self.cmp_int(crate::Cmp::Eq, status, 0);
        self.branch(zero, ok, not);
        self.begin(not);
        self.not_returned(status);
        self.begin(ok);
    }

    /// Ends the block with a trap of kind `class` at `range`.
    fn trap(&mut self, class: TrapClass, range: TextRange) {
        let file = self.cx().file;
        self.trap_in(class, file, range, None);
    }

    /// Where a check at `range` of file `file` is reported: in the code of a call put in place, at
    /// the call.
    fn reported_in(&self, file: FileId, range: TextRange) -> (FileId, TextRange) {
        let cx = self.cx();
        cx.in_call.map_or((file, range), |call| (cx.file, call))
    }

    /// As [`Emit::trap`], at `range` of file `file`, for the reason it is written with, if it
    /// is with one.
    fn trap_in(
        &mut self,
        class: TrapClass,
        file: FileId,
        range: TextRange,
        reason: Option<String>,
    ) {
        let (file, range) = self.reported_in(file, range);
        let cx = self.cx();
        // A broken precondition is the caller's, wherever it is checked: but the code of a
        // call put in place has its caller's place already, the call's.
        let tracked = cx.tracked || (class == TrapClass::Precondition && cx.in_call.is_none());
        self.trap_site(Site::Trap(class, file, range, reason), class, tracked);
    }

    /// A trap of kind `class` reported at `range` of file `file` and nowhere else, whatever
    /// code this is: a kernel's check that failed on the GPU, which is reported where the
    /// kernel's source makes it (`gpu.trap.1`), not where the code that learnt of it is.
    fn trap_there(
        &mut self,
        class: TrapClass,
        file: FileId,
        range: TextRange,
        reason: Option<String>,
    ) {
        self.trap_site(Site::Trap(class, file, range, reason), class, false);
    }

    /// Ends the block with the trap of kind `class` that `site` is, in tracked code or not.
    fn trap_site(&mut self, site: Site, class: TrapClass, tracked: bool) {
        let mut n = self.number_site(site);
        // A trap no isolated scope takes says so in its site's top bit, which the runtime
        // takes off.
        if class.ends_the_program() {
            n |= moddil_rt::UNCONTAINED;
        }
        let rt = if tracked {
            RtFn::TrapTracked
        } else {
            RtFn::Trap
        };
        self.trap_at(n, rt);
    }

    /// Branches to a trap of `class` at `range` unless `ok`, and goes on where it holds.
    fn check(&mut self, ok: Self::Cond, class: TrapClass, range: TextRange) {
        let (good, bad) = (self.new_block(), self.new_block());
        self.branch(ok, good, bad);
        self.begin(bad);
        self.trap(class, range);
        self.begin(good);
    }
}
