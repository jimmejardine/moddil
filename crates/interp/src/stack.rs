//! The frame stack: every frame's locals and where it is in its body. All memory lives here, so a
//! borrow is a [`Pointer`] into a frame, and only this module reads or writes through one.

use moddil_cast::{Fit, Low};
use moddil_mir::{Body, Const, Local, Operand, Place, Projection, Statement, Terminator};
use moddil_sema::{AdtId, Db, FileId, FnId, ItemTree, Program, Src, Ty};
use moddil_syntax::TextRange;

use crate::cmem::{CMEM, CMem, Pinned};
use crate::value::{Path, Pointer, Value};

/// Where a call's result goes.
pub(crate) enum Ret {
    /// Out of the interpreter: the function or test it was asked to run.
    Top,
    /// To a place of the caller, which then continues at a block; and, for a function that can
    /// fail, where its error goes and where the caller continues then.
    To(Pointer, usize, Option<(Pointer, usize)>),
    /// Nowhere: the call is a destructor, run while the caller drops a value.
    Drop,
    /// To the scheduler: the call is a task's closure (`task.spawn.1`).
    Task,
    /// To the scheduler: the call is the prelude's `__task_end`, which tells a tracer of the
    /// end of a task (`obs.span.5`) that ended with this outcome.
    Ended(Box<crate::sched::Outcome>),
    /// Back to C: the call is a callback C made while a C call ran (`ffi.native.2`).
    Callback,
    /// To a buffer made or regrown where an allocator is installed (`alloc.with.1`): the
    /// buffer's place, where the caller continues, and the allocator, size and alignment the
    /// allocation it is given came from.
    Buf(Pointer, usize, Box<Value>, i64, i64),
    /// To a buffer whose room an allocator was asked for and may not have had
    /// (`alloc.try.1`): as [`Ret::Buf`], then the capacity the buffer has if the allocator gave
    /// the room, and where whether it did goes.
    TryBuf(Pointer, usize, Box<Value>, (i64, i64), usize, Pointer),
}

/// A value kept as static data, by its number: a pointer to one has the number for its local.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Static(u32);

impl Static {
    /// The empty slice, which `core::gpu`'s calls give.
    pub(crate) const EMPTY: Static = Static(u32::MAX - 1);

    /// The value of const item `f`.
    pub(crate) fn of(f: FnId) -> Static {
        Static(f.raw())
    }
}

/// A destructor call waiting to run: the function, its type arguments, and the value.
pub(crate) type DropCall = (FnId, Vec<Ty>, Value);

/// Where a frame goes on once the destructors it runs have run.
#[derive(Clone, Copy)]
enum After {
    /// At the start of a block.
    Block(usize),
    /// Where it is: after the statement it ran them for.
    Here,
}

/// One call being run.
pub(crate) struct Frame<'a> {
    body: &'a Body,
    /// The type arguments it runs with (none for a function that is not generic).
    type_args: Vec<Ty>,
    locals: Vec<Value>,
    block: usize,
    stmt: usize,
    ret: Ret,
    /// While a `Drop` terminator runs: the destructors still to call, and where to go after.
    drops: Vec<DropCall>,
    after_drops: Option<After>,
    /// For a closure called through a borrow: where the closure is, to which its captures go
    /// back when the call returns.
    pub(crate) write_back: Option<Pointer>,
}

impl<'a> Frame<'a> {
    pub(crate) fn new(body: &'a Body, args: Vec<Value>, type_args: Vec<Ty>, ret: Ret) -> Self {
        assert_eq!(args.len(), body.arg_count, "argument count");
        let mut locals = vec![Value::Empty; body.locals.len()];
        for (slot, a) in locals[1..].iter_mut().zip(args) {
            *slot = a;
        }
        Frame {
            body,
            type_args,
            locals,
            block: 0,
            stmt: 0,
            ret,
            drops: Vec::new(),
            after_drops: None,
            write_back: None,
        }
    }

    /// The type of its result as its body has it, and the type arguments it runs with.
    pub(crate) fn result_ty(&self) -> (&'a Ty, &[Ty]) {
        (&self.body.locals[0].ty, &self.type_args)
    }

    /// Whether a trap here is reported where its caller called it: in a `#[track_caller]`
    /// function, or in the prelude's or derived code.
    fn tracked(&self) -> bool {
        self.body.track_caller || !self.body.src.is_file()
    }

    fn terminator_span(&self) -> TextRange {
        self.body.blocks[self.block].terminator_span
    }

    /// Where the call this frame waits for is ([`moddil_mir::BasicBlock::call_site`]).
    fn call_site(&self) -> TextRange {
        self.body.blocks[self.block].call_site()
    }
}

/// What the top frame's pending destructors ask for next.
pub(crate) enum PendingDrop {
    /// No `Drop` terminator is running.
    None,
    /// All of its destructors have run; the frame has moved on to the block after it.
    Finished,
    /// Call this destructor next.
    Call(DropCall),
}

/// The stacks of frames, one per task (`task.sched.1`). The running frame is the top one of the
/// running task's.
pub(crate) struct Stack<'a> {
    /// Each task's frames, by the task's index; a task that has ended has none.
    tasks: Vec<Vec<Frame<'a>>>,
    /// The running task.
    current: usize,
    /// The program, for a type an instance names where C gave the pointer.
    db: &'a dyn Db,
    program: Program,
    /// The program's items, for C's layouts.
    items: &'a ItemTree,
    /// What the run has given C, and the places in C's memory it reads and writes
    /// (`ffi.native.2`).
    cmem: CMem,
    /// Whether a place has held a value as its bytes ([`Value::Pinned`]): until one does, no
    /// value read needs looking through for one.
    pins: bool,
    /// Whether a `Buf` kept so has been moved, its bytes with it ([`crate::value::Cap::home`]):
    /// until one is, no value stored needs looking through for one.
    homes: std::cell::Cell<bool>,
    /// The values of the const items borrowed so far: static data, which a [`Pointer`] with
    /// [`STATIC`] for its frame points into.
    statics: std::collections::HashMap<Static, Value>,
    /// The values `core::ffi::into_raw` keeps alive behind a raw pointer (`ffi.core.1`), which a
    /// [`Pointer`] with [`HEAP`] for its frame points into, until `from_raw` takes them back.
    heap: std::collections::HashMap<u32, Value>,
    /// For each of those whose memory an installed allocator gave: the allocator's record of
    /// it, as its `Box`'s buffer held it ([`crate::value::Cap`]), for when it is freed
    /// (`alloc.keep.1`).
    heap_owners: std::collections::HashMap<u32, Box<Value>>,
    next_heap: u32,
    /// Where each text is, so a position's text is told from other text (`text.pos.1`).
    pub(crate) texts: crate::texts::Texts<Pointer>,
    /// Each `const { }` block's static number, by its item.
    blocks: std::collections::HashMap<(moddil_sema::Item, Vec<Ty>), Static>,
}

/// The frame of a pointer to static data: the const item is its local.
pub(crate) const STATIC: usize = usize::MAX;

/// The frame of a raw pointer to a value on the heap: its slot is its local.
pub(crate) const HEAP: usize = usize::MAX - 1;

impl<'a> Stack<'a> {
    pub(crate) fn new(first: Frame<'a>, db: &'a dyn Db, program: Program) -> Self {
        Stack {
            tasks: vec![vec![first]],
            current: 0,
            db,
            program,
            items: moddil_sema::item_tree(db, program),
            cmem: CMem::default(),
            pins: false,
            homes: std::cell::Cell::new(false),
            statics: std::collections::HashMap::new(),
            heap: std::collections::HashMap::new(),
            heap_owners: std::collections::HashMap::new(),
            next_heap: 0,
            texts: crate::texts::Texts::default(),
            blocks: std::collections::HashMap::new(),
        }
    }

    /// Keeps `v` on the heap: a raw pointer to it (`ffi.core.1`). `owner` is its allocator's
    /// record of its memory, if an installed one gave it.
    pub(crate) fn alloc(&mut self, v: Value, owner: Option<Box<Value>>) -> Value {
        self.alloc_from(v, owner, None)
    }

    /// As [`Stack::alloc`], of the value of a `Box` whose buffer was kept as the bytes `home`
    /// (if any): it stays there.
    pub(crate) fn alloc_from(
        &mut self,
        v: Value,
        owner: Option<Box<Value>>,
        home: Option<Box<Pinned>>,
    ) -> Value {
        let slot = self.next_heap;
        self.next_heap += 1;
        let mut v = self.settle(v);
        if let Some(home) = home {
            let mut home = home.one();
            if home.set(&mut self.cmem, self.items, &v) {
                v = Value::Pinned(home);
            }
        }
        self.heap.insert(slot, v);
        if let Some(owner) = owner {
            self.heap_owners.insert(slot, owner);
        }
        Value::Ref(
            Pointer {
                task: 0,
                frame: HEAP,
                local: slot,
                path: Path::new(),
                span: None,
            },
            true,
        )
    }

    /// The value at the heap pointer `p`, taken off the heap, its allocator's record of its
    /// memory, if an installed one gave it, and the bytes it was kept as, if it was.
    pub(crate) fn free(&mut self, p: &Pointer) -> (Value, Option<Box<Value>>, Option<Box<Pinned>>) {
        assert!(
            p.frame == HEAP && p.path.is_empty(),
            "`from_raw` of a pointer `into_raw` did not give"
        );
        let v = self
            .heap
            .remove(&p.local)
            .expect("`from_raw` of a pointer already given back");
        let owner = self.heap_owners.remove(&p.local);
        match v {
            Value::Pinned(b) => (b.value(&self.cmem, self.items), owner, Some(b)),
            v => (self.moved(v), owner, None),
        }
    }

    /// The record of the allocator that gave the memory of the heap value `p` points into, if
    /// an installed one did.
    pub(crate) fn heap_owner(&self, p: &Pointer) -> Option<&Value> {
        if p.frame != HEAP {
            return None;
        }
        self.heap_owners.get(&p.local).map(|o| &**o)
    }

    /// The running task's frames.
    fn frames(&self) -> &Vec<Frame<'a>> {
        &self.tasks[self.current]
    }

    fn frames_mut(&mut self) -> &mut Vec<Frame<'a>> {
        &mut self.tasks[self.current]
    }

    /// Starts a task whose first frame is `first`, and gives its index.
    pub(crate) fn add_task(&mut self, first: Frame<'a>) -> usize {
        self.tasks.push(vec![first]);
        self.tasks.len() - 1
    }

    /// Has task `t`, which has not run yet, call `frame` before what it was to run.
    pub(crate) fn push_on(&mut self, t: usize, frame: Frame<'a>) {
        self.tasks[t].push(frame);
    }

    /// The running task.
    pub(crate) fn current(&self) -> usize {
        self.current
    }

    /// Runs task `t` from now on.
    pub(crate) fn switch(&mut self, t: usize) {
        self.current = t;
    }

    /// A borrow of static `s`'s value, if it has been computed.
    pub(crate) fn static_ref(&self, s: Static) -> Option<Value> {
        self.statics.contains_key(&s).then(|| {
            Value::Ref(
                Pointer {
                    task: 0,
                    frame: STATIC,
                    local: s.0,
                    path: Path::new(),
                    span: None,
                },
                false,
            )
        })
    }

    /// The static of a `const { }` block's value (`comptime.block.2`), or of a generic
    /// const's (`comptime.static.1`), by its item and its instance's type arguments: numbered
    /// after the functions, so it never meets a const item's.
    pub(crate) fn block_static(&mut self, item: moddil_sema::Item, targs: Vec<Ty>) -> Static {
        let next = Static(u32::MAX / 2 + self.blocks.len().fit::<u32>());
        *self.blocks.entry((item, targs)).or_insert(next)
    }

    /// Keeps `v` as the value of static `s`.
    pub(crate) fn set_static(&mut self, s: Static, v: Value) {
        self.statics.insert(s, v);
    }

    /// What the run has given C (`ffi.native.2`).
    pub(crate) fn cmem(&mut self) -> &mut CMem {
        &mut self.cmem
    }

    /// The place a pointer C gave, `addr`, points to: `place`'s projections up to `k` are the
    /// pointer, whose type says what is there.
    fn c_place(&self, place: &Place, k: usize, addr: u64) -> Pointer {
        let ty = self.body().prefix_ty(self.items, place, k);
        let ty = moddil_mir::concrete(self.db, self.program, &ty, self.type_args());
        let (Ty::Ptr(_, inner) | Ty::Ref(_, inner)) = ty else {
            unreachable!("dereferencing a `{ty}`")
        };
        self.cmem.place(addr, (*inner).clone())
    }

    pub(crate) fn depth(&self) -> usize {
        self.frames().len()
    }

    pub(crate) fn push(&mut self, mut frame: Frame<'a>) {
        if self.homes.get() {
            for slot in &mut frame.locals {
                *slot = settle(
                    &mut self.cmem,
                    self.items,
                    std::mem::replace(slot, Value::Empty),
                );
            }
        }
        self.frames_mut().push(frame);
    }

    /// Ends the top frame's call, giving where its result goes.
    pub(crate) fn pop(&mut self) -> Ret {
        let frame = self.frames_mut().pop().expect("a frame");
        // A closure's captures, which it may have changed, go back to it.
        if let Some(ptr) = frame.write_back {
            let captures = match &frame.locals[1] {
                Value::Unit => Some(Vec::new()),
                Value::Tuple(xs) => match self.plain(Value::Tuple(xs.clone())) {
                    Value::Tuple(xs) => Some(xs),
                    _ => None,
                },
                _ => None,
            };
            if let Some(xs) = captures
                && !xs.iter().any(|x| matches!(x, Value::Empty))
                && matches!(self.load(&ptr), Value::Closure(_))
            {
                self.store(&ptr, Value::Closure(xs));
            }
        }
        frame.ret
    }

    fn top_index(&self) -> usize {
        self.frames().len() - 1
    }

    fn top(&self) -> &Frame<'a> {
        self.frames().last().expect("a frame")
    }

    fn top_mut(&mut self) -> &mut Frame<'a> {
        self.frames_mut().last_mut().expect("a frame")
    }

    /// The body the top frame runs.
    pub(crate) fn body(&self) -> &'a Body {
        self.top().body
    }

    /// The type arguments the top frame runs with.
    pub(crate) fn type_args(&self) -> &[Ty] {
        &self.top().type_args
    }

    /// Whether the top frame is the call the interpreter was asked to run.
    pub(crate) fn at_root(&self) -> bool {
        matches!(self.top().ret, Ret::Top)
    }

    /// Whether the top frame is a callback C made (`ffi.native.2`).
    pub(crate) fn at_callback(&self) -> bool {
        matches!(self.top().ret, Ret::Callback)
    }

    /// Ends the running task's calls above the first `depth`, as a trap in a callback does.
    pub(crate) fn unwind_to(&mut self, depth: usize) {
        self.frames_mut().truncate(depth);
    }

    /// A local of the top frame.
    pub(crate) fn local(&self, l: Local) -> &Value {
        &self.top().locals[l.index()]
    }

    /// The value the running frame returns, taken from it.
    pub(crate) fn result(&mut self) -> Value {
        let slot = &mut self.top_mut().locals[Local::RETURN.index()];
        let v = std::mem::replace(slot, Value::Empty);
        self.moved(v)
    }

    /// The `int` local `l` of the running frame holds.
    fn int_of(&self, l: Local) -> i64 {
        match self.local(l) {
            Value::Pinned(b) => b.value(&self.cmem, self.items).as_int(),
            v => v.as_int(),
        }
    }

    /// The span of the top frame's current terminator.
    pub(crate) fn terminator_span(&self) -> TextRange {
        self.top().terminator_span()
    }

    /// The top frame's next statement, moving past it; `None` when only its block's terminator
    /// is left.
    pub(crate) fn next_statement(&mut self) -> Option<&'a Statement> {
        let frame = self.top_mut();
        let body: &'a Body = frame.body;
        let s = body.blocks[frame.block].statements.get(frame.stmt)?;
        frame.stmt += 1;
        Some(s)
    }

    /// The top frame's current terminator.
    pub(crate) fn terminator(&self) -> &'a Terminator {
        let frame = self.top();
        let body: &'a Body = frame.body;
        &body.blocks[frame.block].terminator
    }

    /// Starts unwinding the top frame from where it is (`task.cancel.1`): at its terminator, or
    /// at the statement it has just run; it goes on in the cleanup block for that point.
    pub(crate) fn unwind_top(&mut self, at_terminator: bool) {
        let frame = self.top_mut();
        // A statement's destructors are at the statement.
        let at_terminator = at_terminator && !matches!(frame.after_drops, Some(After::Here));
        let stmt = if at_terminator {
            frame.body.blocks[frame.block].statements.len()
        } else {
            frame.stmt.saturating_sub(1)
        };
        frame.block = frame.body.cleanup_at(frame.block, stmt).index();
        frame.stmt = 0;
        frame.drops.clear();
        frame.after_drops = None;
    }

    /// Continues the top frame at the start of `block`.
    pub(crate) fn goto(&mut self, block: usize) {
        let frame = self.top_mut();
        frame.block = block;
        frame.stmt = 0;
    }

    /// Starts running destructors for the top frame's `Drop` terminator, then continues at
    /// `after`.
    pub(crate) fn start_drops(&mut self, calls: Vec<DropCall>, after: usize) {
        let frame = self.top_mut();
        frame.drops = calls;
        frame.after_drops = Some(After::Block(after));
    }

    /// Runs `calls` for the statement the top frame has just run, before it goes on.
    pub(crate) fn drops_here(&mut self, calls: Vec<DropCall>) {
        if calls.is_empty() {
            return;
        }
        let frame = self.top_mut();
        frame.drops = calls;
        frame.after_drops = Some(After::Here);
    }

    /// Runs `calls`, then the top frame's cleanup, where [`Stack::unwind_top`] has put it.
    pub(crate) fn drops_before_cleanup(&mut self, calls: Vec<DropCall>) {
        if calls.is_empty() {
            return;
        }
        let frame = self.top_mut();
        frame.drops = calls;
        frame.after_drops = Some(After::Block(frame.block));
    }

    /// What the top frame's running `Drop` terminator has left to run, taken from it.
    pub(crate) fn take_drops(&mut self) -> Vec<DropCall> {
        std::mem::take(&mut self.top_mut().drops)
    }

    /// Runs `calls` before the rest of the running `Drop` terminator's destructors.
    pub(crate) fn drops_first(&mut self, calls: Vec<DropCall>) {
        let frame = self.top_mut();
        frame.drops.splice(0..0, calls);
    }

    /// The next destructor of a running `Drop` terminator, if one is running.
    pub(crate) fn pending_drop(&mut self) -> PendingDrop {
        let frame = self.top_mut();
        let Some(after) = frame.after_drops else {
            return PendingDrop::None;
        };
        if frame.drops.is_empty() {
            frame.after_drops = None;
            if let After::Block(b) = after {
                self.goto(b);
            }
            PendingDrop::Finished
        } else {
            PendingDrop::Call(frame.drops.remove(0))
        }
    }

    /// Where a trap is reported: the file and range of the top frame's code, or, when that code
    /// is tracked (`#[track_caller]`, the prelude's or derived code), the call of the nearest
    /// untracked caller. The flag says whether the trap is in the top frame's own code, where
    /// the details of a failed `assert` belong.
    /// If `at_call`, it is the call of the top frame's nearest untracked caller whatever the top
    /// frame is (a broken precondition is the caller's).
    pub(crate) fn trap_site_from(
        &self,
        range: Option<TextRange>,
        at_call: bool,
    ) -> (FileId, TextRange, bool) {
        let top = self.top();
        if at_call && self.frames().len() > 1 {
            let caller = self
                .frames()
                .iter()
                .rev()
                .skip(1)
                .find(|f| !f.tracked())
                .unwrap_or(top);
            return (
                caller.body.src.file().unwrap_or(FileId::new(0)),
                caller.call_site(),
                false,
            );
        }
        if !top.tracked()
            && let Src::File(file) = top.body.src
        {
            return (file, range.unwrap_or_else(|| top.terminator_span()), true);
        }
        let caller = self
            .frames()
            .iter()
            .rev()
            .find(|f| !f.tracked())
            .unwrap_or(top);
        (
            caller.body.src.file().unwrap_or(FileId::new(0)),
            caller.call_site(),
            false,
        )
    }

    /// Where `place` of the top frame is, following borrows.
    pub(crate) fn resolve(&self, place: &Place) -> Pointer {
        let mut ptr = Pointer {
            task: self.current,
            frame: self.top_index(),
            local: place.local.0,
            path: Path::new(),
            span: None,
        };
        for (k, p) in place.projection.iter().enumerate() {
            match p {
                // C's memory (`ffi.native.2`).
                Projection::Field(i) if ptr.frame == CMEM => {
                    ptr = self.cmem.field_of(self.items, &ptr, *i);
                }
                Projection::Index(l) if ptr.frame == CMEM => {
                    let i = self.int_of(*l);
                    ptr = self.cmem.element_of(self.items, &ptr, i);
                }
                Projection::Deref if ptr.frame == CMEM => {
                    match self.cmem.load_at(self.items, &ptr) {
                        Value::Foreign(addr) => ptr = self.c_place(place, k, addr),
                        Value::Ref(target, _) => ptr = target,
                        other => unreachable!("dereferencing {other:?}"),
                    }
                }
                Projection::Field(i) => ptr.path.push(*i),
                Projection::Downcast(_) => {}
                // The borrow is read where it is: only where it points is copied.
                Projection::Deref => {
                    let held;
                    let v = match self.find(&ptr) {
                        Found::Here(v) if !matches!(untyped(v), Value::Pinned(_)) => untyped(v),
                        _ => {
                            held = self.load(&ptr);
                            &held
                        }
                    };
                    match v {
                        Value::Ref(target, _) | Value::Dyn(target, _, _) => ptr = target.clone(),
                        Value::Foreign(addr) => ptr = self.c_place(place, k, *addr),
                        other => unreachable!("dereferencing {other:?}"),
                    }
                }
                // An index into part of an array is one into the array.
                Projection::Index(l) => {
                    let i = self.int_of(*l);
                    let start = ptr.span.take().map_or(0, |(s, _)| s);
                    ptr.path.push(start + i.low::<u32>());
                }
                Projection::Subslice(a, b) => {
                    let (a, b) = (self.int_of(*a).low::<u32>(), self.int_of(*b).low::<u32>());
                    if ptr.frame == CMEM {
                        ptr = self.cmem.part_of(self.items, &ptr, a, b - a);
                        continue;
                    }
                    let start = ptr.span.map_or(0, |(s, _)| s);
                    ptr.span = Some((start + a, b - a));
                }
            }
        }
        ptr
    }
}

/// `v` as it rests in a place: a moved `Buf` that C had a pointer into
/// ([`crate::value::Cap::home`]) in its bytes again.
fn settle(cmem: &mut CMem, items: &ItemTree, v: Value) -> Value {
    let mut all =
        |xs: Vec<Value>| -> Vec<Value> { xs.into_iter().map(|x| settle(cmem, items, x)).collect() };
    match v {
        Value::Buf(cap, xs) => match cap.home.take() {
            Some(home) => home.settled(cmem, items, cap, xs),
            None => Value::Buf(cap, all(xs)),
        },
        Value::Tuple(xs) => Value::Tuple(all(xs)),
        Value::Array(xs) => Value::Array(all(xs)),
        Value::Closure(xs) => Value::Closure(all(xs)),
        Value::Adt {
            adt,
            variant,
            fields,
        } => Value::Adt {
            adt,
            variant,
            fields: all(fields),
        },
        Value::Owned(o) => Value::Owned(Box::new((settle(cmem, items, o.0), o.1))),
        Value::Typed(o) => Value::Typed(Box::new((settle(cmem, items, o.0), o.1))),
        v => v,
    }
}

/// Where a pointer leads.
enum Found<'v> {
    /// To a value, in place.
    Here(&'v Value),
    /// Into the bytes of a value kept as them: the place there.
    InC(Pointer),
}

/// `v` without its [`Value::Typed`] wrapping, if it has one.
fn untyped(v: &Value) -> &Value {
    match v {
        Value::Typed(o) => &o.0,
        v => v,
    }
}

impl<'a> Stack<'a> {
    /// Where `ptr` (not into C's memory) leads: the value in place, its span (if any) not
    /// applied, or, through a value kept as its bytes, the place in them.
    fn find(&self, ptr: &Pointer) -> Found<'_> {
        let mut v = if ptr.frame == STATIC {
            &self.statics[&Static(ptr.local)]
        } else if ptr.frame == HEAP {
            &self.heap[&ptr.local]
        } else {
            &self.tasks[ptr.task][ptr.frame].locals[ptr.local as usize]
        };
        for (k, &i) in ptr.path.iter().enumerate() {
            while let Value::Typed(o) = v {
                v = &o.0;
            }
            v = match v {
                Value::Tuple(xs)
                | Value::Array(xs)
                | Value::Buf(_, xs)
                | Value::Adt { fields: xs, .. } => &xs[i as usize],
                Value::Owned(o) => &o.0,
                Value::Pinned(b) => return Found::InC(self.within(b, &ptr.path[k..], ptr.span)),
                other => unreachable!("a field of {other:?}"),
            };
        }
        match (untyped(v), ptr.span) {
            (Value::Pinned(b), Some(_)) => Found::InC(self.within(b, &[], ptr.span)),
            _ => Found::Here(v),
        }
    }

    /// The place `path` (and then `span`) leads to in the bytes of `b`.
    fn within(&self, b: &Pinned, path: &[u32], span: Option<(u32, u32)>) -> Pointer {
        let mut p = self.cmem.place(b.addr(), b.ty());
        for &i in path {
            p = match self.cmem.at(&p).1 {
                Ty::Array(..) => self.cmem.element_of(self.items, &p, i64::from(i)),
                _ => self.cmem.field_of(self.items, &p, i),
            };
        }
        match span {
            Some((s, n)) => self.cmem.part_of(self.items, &p, s, n),
            None => p,
        }
    }

    /// `v` as a value read from a place is: with what it keeps as bytes read from them.
    pub(crate) fn plain(&self, v: Value) -> Value {
        self.read_out(v, false)
    }

    /// `v` as a value moved out of a place is: as [`Stack::plain`], but a `Buf`'s bytes go
    /// with it, to hold it again where it comes to rest.
    fn moved(&self, v: Value) -> Value {
        self.read_out(v, true)
    }

    /// Stores what `v` needs where it comes to rest: a moved `Buf` in its bytes again.
    fn settle(&mut self, v: Value) -> Value {
        if !self.homes.get() {
            return v;
        }
        settle(&mut self.cmem, self.items, v)
    }

    fn read_out(&self, v: Value, moved: bool) -> Value {
        if !self.pins {
            return v;
        }
        let all = |xs: Vec<Value>| xs.into_iter().map(|x| self.read_out(x, moved)).collect();
        match v {
            Value::Pinned(b) if moved && b.is_buf() => {
                self.homes.set(true);
                b.moved(&self.cmem, self.items)
            }
            Value::Pinned(b) => b.value(&self.cmem, self.items),
            Value::Tuple(xs) => Value::Tuple(all(xs)),
            Value::Array(xs) => Value::Array(all(xs)),
            Value::Buf(cap, xs) => Value::Buf(cap, all(xs)),
            Value::Closure(xs) => Value::Closure(all(xs)),
            Value::Adt {
                adt,
                variant,
                fields,
            } => Value::Adt {
                adt,
                variant,
                fields: all(fields),
            },
            Value::Owned(o) => Value::Owned(Box::new((self.read_out(o.0, moved), o.1))),
            Value::Typed(o) => Value::Typed(Box::new((self.read_out(o.0, moved), o.1))),
            v => v,
        }
    }

    /// Keeps the value `p` points to as its bytes, a `ty` in C's layout, from now on: their
    /// address, for C (`ffi.native.1`). If `p` points into an array or a `Buf`, all of it is
    /// kept so, and C reaches the values after it. `None` if it cannot be (a static, part of
    /// a slice, a value C cannot read).
    pub(crate) fn pin(&mut self, p: &Pointer, ty: &Ty) -> Option<u64> {
        if p.frame == CMEM {
            return Some(self.cmem.at(p).0);
        }
        if p.frame == STATIC || p.span.is_some() {
            return None;
        }
        match self.find(p) {
            Found::InC(c) => return Some(self.cmem.at(&c).0),
            Found::Here(v) => {
                if let Value::Pinned(b) = untyped(v) {
                    return Some(b.addr());
                }
            }
        }
        // An element's array.
        if let Some((&last, rest)) = p.path.split_last() {
            let parent = Pointer {
                path: rest.into(),
                ..p.clone()
            };
            if matches!(self.at_ref(&parent), Some(Value::Array(_) | Value::Buf(..))) {
                let base = self.pin_whole(&parent, ty, true)?;
                let (size, align) = crate::cmem::size_align(self.items, ty).ok()?;
                return Some(base + u64::from(last) * (size.div_ceil(align) * align) as u64);
            }
        }
        self.pin_whole(p, ty, false)
    }

    /// Keeps the array or `Buf` slice `p` borrows as its bytes, its elements `elem`s: the
    /// address of the slice's first.
    pub(crate) fn pin_slice(&mut self, p: &Pointer, elem: &Ty) -> Option<u64> {
        if p.frame == CMEM {
            return Some(self.cmem.at(p).0);
        }
        if p.frame == STATIC {
            return None;
        }
        let whole = Pointer {
            span: None,
            ..p.clone()
        };
        let base = match self.find(&whole) {
            Found::InC(c) => self.cmem.at(&c).0,
            Found::Here(v) => match untyped(v) {
                Value::Pinned(b) => b.addr(),
                _ => self.pin_whole(&whole, elem, true)?,
            },
        };
        let (size, align) = crate::cmem::size_align(self.items, elem).ok()?;
        let start = p.span.map_or(0, |(s, _)| u64::from(s));
        Some(base + start * (size.div_ceil(align) * align) as u64)
    }

    /// Replaces the value at `p` by its bytes: their address.
    fn pin_whole(&mut self, p: &Pointer, ty: &Ty, elems: bool) -> Option<u64> {
        let v = self.plain(self.at_ref(p)?.clone());
        let pinned = Pinned::new(&mut self.cmem, self.items, &v, ty, elems)?;
        let addr = pinned.addr();
        *self.at_mut(p)? = Value::Pinned(Box::new(pinned));
        self.pins = true;
        Some(addr)
    }

    /// The value `ptr` points to as it is kept, a [`Value::Typed`] one with its type: what a
    /// `dyn` call through it dispatches on.
    pub(crate) fn peek(&self, ptr: &Pointer) -> Value {
        if ptr.frame == CMEM || ptr.span.is_some() {
            return self.load(ptr);
        }
        match self.find(ptr) {
            Found::Here(v) => self.plain(v.clone()),
            Found::InC(c) => self.cmem.load_at(self.items, &c),
        }
    }

    /// How many elements the array, `Buf` or slice at `place` has, without copying them.
    pub(crate) fn len_of(&self, place: &Place) -> usize {
        self.len_at(&self.resolve(place))
    }

    /// How many elements the array, `Buf` or slice `ptr` points to has, without copying them.
    pub(crate) fn len_at(&self, ptr: &Pointer) -> usize {
        if let Some((_, n)) = ptr.span {
            return n as usize;
        }
        let len = |v: &Value| match v {
            Value::Array(xs) | Value::Buf(_, xs) => xs.len(),
            other => unreachable!("the length of {other:?}"),
        };
        if ptr.frame == CMEM {
            // A borrow of C's memory is an array's place, whose type says how many.
            return match self.cmem.at(ptr).1 {
                Ty::Array(_, n) => match *n {
                    Ty::Len(n) => n.max(0).fit::<usize>(),
                    _ => unreachable!("a C array's length"),
                },
                _ => len(&self.load(ptr)),
            };
        }
        match self.find(ptr) {
            Found::Here(v) => match untyped(v) {
                Value::Pinned(b) => match b.len() {
                    Some(n) => n,
                    None => len(&b.value(&self.cmem, self.items)),
                },
                v => len(v),
            },
            Found::InC(c) => self.len_at(&c),
        }
    }

    /// The struct or enum and the variant of the value at `place`, if it is one of those,
    /// without copying it.
    pub(crate) fn tag_of(&self, place: &Place) -> Option<(AdtId, u32)> {
        let ptr = self.resolve(place);
        let tag = |v: &Value| match v {
            Value::Adt { adt, variant, .. } => Some((*adt, *variant)),
            _ => None,
        };
        if ptr.frame == CMEM {
            return tag(&self.load(&ptr));
        }
        match self.find(&ptr) {
            Found::Here(v) if !matches!(untyped(v), Value::Pinned(_)) => tag(v),
            _ => tag(&self.load(&ptr)),
        }
    }

    pub(crate) fn load(&self, ptr: &Pointer) -> Value {
        if ptr.frame == CMEM {
            return self.cmem.load_at(self.items, ptr);
        }
        let v = match self.find(ptr) {
            Found::Here(v) => v,
            Found::InC(c) => return self.cmem.load_at(self.items, &c),
        };
        // Part of an array (`expr.slice.1`).
        if let Some((s, n)) = ptr.span {
            return match untyped(v) {
                Value::Array(xs) | Value::Buf(_, xs) => {
                    self.plain(Value::Array(xs[s as usize..(s + n) as usize].to_vec()))
                }
                other => unreachable!("part of {other:?}"),
            };
        }
        self.plain(untyped(v).clone())
    }

    /// The value `ptr` points to, in place and without its [`Value::Typed`] wrapping: `None` for
    /// C's memory, a static or part of an array, which are copied out instead.
    pub(crate) fn at_ref(&self, ptr: &Pointer) -> Option<&Value> {
        if ptr.frame == CMEM || ptr.frame == STATIC || ptr.span.is_some() {
            return None;
        }
        match self.find(ptr) {
            Found::Here(v) if !matches!(untyped(v), Value::Pinned(_)) => {
                let mut v = v;
                while let Value::Typed(o) = v {
                    v = &o.0;
                }
                Some(v)
            }
            _ => None,
        }
    }

    /// How many elements the `Buf` `ptr` points to holds and has room for, if it is kept as
    /// its bytes (C was given a pointer into it): known without reading them, which would
    /// make each use of the buffer cost its length.
    pub(crate) fn pinned_room(&self, ptr: &Pointer) -> Option<(usize, usize)> {
        if ptr.frame == CMEM || ptr.frame == STATIC || ptr.span.is_some() {
            return None;
        }
        match self.find(ptr) {
            Found::Here(v) => match untyped(v) {
                Value::Pinned(b) => b.room(),
                _ => None,
            },
            Found::InC(_) => None,
        }
    }

    /// Changes the `Buf` `ptr` points to where it is kept as its bytes, with `change`: what it
    /// gives, or `None` if the `Buf` is not kept so. A push or a pop there costs one
    /// element, not the buffer read out and written back.
    pub(crate) fn pinned_change<T>(
        &mut self,
        ptr: &Pointer,
        change: impl FnOnce(&mut Pinned, &mut CMem, &ItemTree) -> Option<T>,
    ) -> Option<T> {
        if !self.pins {
            return None;
        }
        let slot = self.slot_mut(ptr)?;
        if !matches!(slot, Value::Pinned(_)) {
            return None;
        }
        let Value::Pinned(mut b) = std::mem::replace(slot, Value::Empty) else {
            unreachable!("a value kept as its bytes")
        };
        let out = change(&mut b, &mut self.cmem, self.items);
        *self.slot_mut(ptr).expect("the place it was in") = Value::Pinned(b);
        out
    }

    /// The value `ptr` points to, in place to be changed, as [`Stack::at_ref`] finds it: a
    /// `Buf`'s operations change it there rather than copying it out and back.
    pub(crate) fn at_mut(&mut self, ptr: &Pointer) -> Option<&mut Value> {
        self.slot_mut(ptr)
            .filter(|v| !matches!(v, Value::Pinned(_)))
    }

    /// As [`Stack::at_mut`], but also a value kept as its bytes, as it is kept.
    fn slot_mut(&mut self, ptr: &Pointer) -> Option<&mut Value> {
        if ptr.frame == CMEM || ptr.frame == STATIC || ptr.span.is_some() {
            return None;
        }
        let mut v = if ptr.frame == HEAP {
            self.heap.get_mut(&ptr.local)?
        } else {
            &mut self.tasks[ptr.task][ptr.frame].locals[ptr.local as usize]
        };
        for &i in &ptr.path {
            while let Value::Typed(o) = v {
                v = &mut o.0;
            }
            v = match v {
                Value::Tuple(xs)
                | Value::Array(xs)
                | Value::Buf(_, xs)
                | Value::Adt { fields: xs, .. } => &mut xs[i as usize],
                Value::Owned(o) => &mut o.0,
                Value::Pinned(_) => return None,
                other => unreachable!("a field of {other:?}"),
            };
        }
        while let Value::Typed(o) = v {
            v = &mut o.0;
        }
        Some(v)
    }

    pub(crate) fn store(&mut self, ptr: &Pointer, value: Value) {
        if ptr.frame == CMEM {
            self.cmem.store_at(self.items, ptr, &value);
            return;
        }
        if self.pins
            && let Found::InC(c) = self.find(ptr)
        {
            self.cmem.store_at(self.items, &c, &value);
            return;
        }
        let value = self.settle(value);
        let mut v = if ptr.frame == HEAP {
            self.heap.get_mut(&ptr.local).expect("a live heap value")
        } else {
            &mut self.tasks[ptr.task][ptr.frame].locals[ptr.local as usize]
        };
        for &i in &ptr.path {
            while let Value::Typed(o) = v {
                v = &mut o.0;
            }
            v = match v {
                Value::Tuple(xs)
                | Value::Array(xs)
                | Value::Buf(_, xs)
                | Value::Adt { fields: xs, .. } => &mut xs[i as usize],
                Value::Owned(o) => &mut o.0,
                other => unreachable!("a field of {other:?}"),
            };
        }
        // Part of an array: its elements are replaced (`expr.slice.1`).
        if let Some((s, n)) = ptr.span {
            match (v, value) {
                (Value::Array(xs) | Value::Buf(_, xs), Value::Array(ys)) => {
                    let (s, n) = (s as usize, n as usize);
                    xs.splice(s..s + n, ys);
                }
                (other, _) => unreachable!("part of {other:?}"),
            }
            return;
        }
        // A value kept as its bytes stays where it is, if they can hold the new one.
        let slot = match v {
            Value::Typed(o) if matches!(o.0, Value::Pinned(_)) => &mut o.0,
            v => v,
        };
        if let Value::Pinned(b) = slot
            && b.set(&mut self.cmem, self.items, &value)
        {
            return;
        }
        *slot = value;
    }

    pub(crate) fn read(&self, place: &Place) -> Value {
        // A whole local of the running frame, as most operands are, needs no pointer.
        if place.projection.is_empty() {
            return self.plain(untyped(self.local(place.local)).clone());
        }
        self.load(&self.resolve(place))
    }

    /// Stores `value` at `place` of the top frame.
    pub(crate) fn write(&mut self, place: &Place, value: Value) {
        if place.projection.is_empty() && !matches!(self.local(place.local), Value::Pinned(_)) {
            self.top_mut().locals[place.local.index()] = self.settle(value);
            return;
        }
        let ptr = self.resolve(place);
        self.store(&ptr, value);
    }

    pub(crate) fn operand(&self, o: &Operand) -> Value {
        match o {
            Operand::Copy(p) | Operand::Move(p) => self.read(p),
            Operand::Const(Const::Int(v)) => Value::Int(*v),
            Operand::Const(Const::Num(n, bits)) => Value::Num(*n, *bits),
            Operand::Const(Const::Bool(v)) => Value::Bool(*v),
            Operand::Const(Const::Unit) => Value::Unit,
            Operand::Const(Const::Char(c)) => Value::Char(*c),
            Operand::Const(Const::Str(i)) => {
                Value::Str(self.body().strs[*i as usize].as_str().into())
            }
            // An `if const` on the target left undecided (a tag's sound-body MIR): the program's.
            Operand::Const(Const::Target(i)) => {
                Value::Bool(self.body().targets[*i as usize].eval(self.program.target(self.db)))
            }
        }
    }

    /// Like [`Stack::operand`], but a moved value leaves its place empty.
    pub(crate) fn take(&mut self, o: &Operand) -> Value {
        // A whole local moved is taken out of its place, not copied.
        if let Operand::Move(p) = o
            && p.projection.is_empty()
        {
            let slot = &mut self.top_mut().locals[p.local.index()];
            let v = match std::mem::replace(slot, Value::Empty) {
                Value::Typed(o) => o.0,
                v => v,
            };
            return self.moved(v);
        }
        if let Operand::Move(p) = o
            && !p.is_indirect()
        {
            let ptr = self.resolve(p);
            // What is kept as bytes there moves with its bytes.
            if self.pins
                && let Some(slot) = self.slot_mut(&ptr)
            {
                let v = std::mem::replace(slot, Value::Empty);
                return self.moved(v);
            }
            let v = self.load(&ptr);
            self.store(&ptr, Value::Empty);
            return v;
        }
        self.operand(o)
    }

    /// What a borrow points to, or the value itself if it is not a borrow.
    pub(crate) fn deref(&self, v: &Value) -> Value {
        match v {
            Value::Ref(ptr, _) => self.load(ptr),
            v => v.clone(),
        }
    }

    /// `v` with every borrow replaced by what it points to, for reporting outside the program.
    pub(crate) fn shown(&self, v: Value) -> Value {
        match v {
            Value::Ref(ptr, m) | Value::Dyn(ptr, m, _) => {
                Value::Borrowed(Box::new(self.shown(self.load(&ptr))), m)
            }
            Value::Tuple(xs) => Value::Tuple(xs.into_iter().map(|x| self.shown(x)).collect()),
            Value::Adt {
                adt,
                variant,
                fields,
            } => Value::Adt {
                adt,
                variant,
                fields: fields.into_iter().map(|x| self.shown(x)).collect(),
            },
            v => v,
        }
    }
}
