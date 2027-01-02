//! One function instance, from its MIR: its locals as variables, each block's statements, and
//! its control flow, structured where its shape fits ([`crate::structure`]) and otherwise a loop
//! over a switch on the block to run next.
//!
//! - [`borrow`]: `&mut` borrows, copied in and written back.
//! - [`caps`]: what each slice is a slice of.
//! - [`place`]: places, and the operands read from them.
//! - [`rvalue`]: what an assignment computes.
//! - [`int`]: `int`, as `core::gpu::WideInt` and its functions.
//! - [`num`]: the sized numbers' overflow checks.
//! - [`convert`]: conversions between the numbers, and whether each is exact.
//! - [`call`]: calls, of the kernel's functions and of what WGSL has built in.
//! - [`text`]: text's built-in functions, on its bytes.
//! - [`tile`]: the tile's `set` and `each`.
//! - [`trap`]: checks, and stopping when one failed.

mod borrow;
mod call;
mod caps;
mod convert;
mod int;
mod num;
mod place;
mod rvalue;
mod text;
mod tile;
mod trap;

use moddil_cast::Fit;
use moddil_mir::CompileError;
use moddil_mir::{Body, Statement, Terminator, TrapClass};
use moddil_sema::Ty;
use naga::{
    Block, Expression, Function, Handle, Literal, LocalVariable, Scalar, Statement as S,
    SwitchCase, SwitchValue, Type,
};

pub(crate) use caps::Cap;

/// The parameters of a lowered function that hold a `&mut` borrow, by local, each with the
/// variable the function leaves it in as it returns.
pub(crate) type Outs = Vec<(usize, Handle<naga::GlobalVariable>)>;

use crate::structure::{self, Exit};
use crate::write::Writer;
use crate::{Lowering, Tracked};

/// Whether `body` is tracked code (`#[track_caller]`, the prelude's or derived code): a check in
/// it is reported where code that is not called it.
pub(crate) fn tracked(body: &Body) -> bool {
    body.track_caller || !body.src.is_file()
}

/// Whether `body` checks a `requires`: one that is broken is reported where the function was
/// called (`contract.requires.1`).
pub(crate) fn requires(body: &Body) -> bool {
    let precondition = |s: &Statement| matches!(s, Statement::Assert { trap, .. } if *trap == TrapClass::Precondition);
    (body.blocks.iter()).any(|b| b.statements.iter().any(precondition))
}

/// `body`, an instance's in its own types, with what its slice arguments are slices of,
/// `arg_caps` (by argument), as a naga function; what it calls is lowered too. It was called
/// from `caller` (`None` for the kernel, and where that does not matter): its checks are
/// reported there if it is tracked code, and a `requires` of its own that is broken whatever
/// it is. Also whether any check is: its own, or one of what it calls.
pub(crate) fn lower(
    l: &mut Lowering<'_>,
    body: &Body,
    arg_caps: &[Option<Cap>],
    caller: Tracked,
) -> Result<(Function, bool, Outs), CompileError> {
    // Until its statements: an error is the kernel's, not a statement's.
    l.at = None;
    let mut f = FnLowering {
        l,
        body,
        w: Writer::new(sanitize(&body.name)),
        vars: Vec::new(),
        caps: Vec::new(),
        tracked: caller.filter(|_| tracked(body)),
        caller,
        sited: false,
        temps: 0,
        borrows: Default::default(),
    };
    f.caps = f.find_caps(arg_caps);
    f.declare_locals()?;
    f.find_borrows()?;
    f.declare_outs()?;
    let mut stmts = f.take_arguments()?;
    let (blocks, exits) = f.blocks()?;
    stmts.extend(f.control_flow(blocks, &exits));
    // A function giving a value ends with a return where its end can be reached: its own
    // load, as the others are out of scope here. Where every path has returned already, one
    // would be unreachable code, which a browser's WGSL compiler warns of.
    if !structure::ends(&stmts) {
        stmts.extend(f.fresh_return());
    }
    let sited = f.sited;
    let outs = std::mem::take(&mut f.borrows.outs);
    Ok((f.w.finish(stmts), sited, outs))
}

/// One function's body being lowered.
struct FnLowering<'l, 'a, 'b> {
    l: &'l mut Lowering<'a>,
    body: &'b Body,
    w: Writer,
    /// Each MIR local's variable, if it has a value.
    vars: Vec<Option<Handle<LocalVariable>>>,
    /// For each local that is (or borrows) an array or slice, what it is a slice of.
    caps: Vec<Option<Cap>>,
    /// Where the body's checks are reported, if it is tracked code called from there.
    tracked: Tracked,
    /// Where the body was called from, if a check is reported there: a broken `requires` is.
    caller: Tracked,
    /// Whether a check is reported there: the body's own, or one of what it calls.
    sited: bool,
    /// How many variables it has for elements read from the CPU's memory.
    temps: usize,
    /// Its `&mut` borrows: where each copy is written back.
    borrows: borrow::Borrows,
}

impl FnLowering<'_, '_, '_> {
    /// `t`, the type of a part of a value, with the associated types a field's type may
    /// name worked out (the body's own types are concrete).
    fn concrete(&self, t: &Ty) -> Ty {
        self.l.mono.concrete(t, &[])
    }

    fn local_ty(&self, i: usize) -> Ty {
        self.body.locals[i].ty.clone()
    }

    /// The naga type of local `i`'s value: a slice's from what it is a slice of.
    fn local_naga_ty(&mut self, i: usize) -> Result<Option<Handle<Type>>, CompileError> {
        let t = self.local_ty(i);
        if let Some(elem) = self.l.types.slice_elem(&t) {
            return match self.caps[i] {
                Some(Cap::Array(cap)) => Ok(Some(self.l.types.slice(&elem, cap)?)),
                Some(Cap::Memory) => Ok(Some(self.l.types.memory())),
                None => Err(CompileError::unsupported(format!(
                    "a slice of `{elem}` in a kernel that is not of an array of the kernel's, \
                     nor of a `Vec` of its parameters"
                ))),
            };
        }
        self.l.types.ty(&t)
    }

    /// Where a call in this body is, as a check in tracked code called there is reported: this
    /// body's own place, if it is tracked code too.
    fn calls_from(&self) -> Tracked {
        if tracked(self.body) {
            self.tracked
        } else {
            self.l.at
        }
    }

    /// Function `item` of the program, as [`Lowering::function`] lowers it, called from here.
    fn function(
        &mut self,
        item: moddil_sema::Item,
        targs: &[Ty],
        caps: &[Option<Cap>],
    ) -> Result<Handle<Function>, CompileError> {
        let from = self.calls_from();
        let h = self.l.function(item, targs, caps, from)?;
        self.sited |= self.tracked.is_some() && self.l.sited.contains(&h);
        Ok(h)
    }

    /// The function's result (local 0's type), and a variable for each local with a value.
    fn declare_locals(&mut self) -> Result<(), CompileError> {
        if let Some(ty) = self.local_naga_ty(0)? {
            self.w.result(ty);
        }
        for i in 0..self.body.locals.len() {
            let var = self
                .local_naga_ty(i)?
                .map(|ty| self.w.local(format!("l{i}"), ty));
            self.vars.push(var);
        }
        Ok(())
    }

    /// The function's arguments (the locals after the result's), each stored into its local's
    /// variable: the statements that do.
    fn take_arguments(&mut self) -> Result<Vec<S>, CompileError> {
        for i in 1..=self.body.arg_count {
            if let Some(ty) = self.local_naga_ty(i)? {
                let k = self.w.argument(format!("a{i}"), ty, None);
                let a = self.w.add(Expression::FunctionArgument(k));
                let p = self.var(i);
                self.w.store(p, a);
            }
        }
        Ok(self.w.take())
    }

    /// Each block's statements, and where it goes after them. A block control never reaches
    /// (one a call unwinds to: a kernel's calls do not; the error edge of a call of what the
    /// GPU has itself that does not fail there) has none, and makes no check.
    fn blocks(&mut self) -> Result<(Vec<Vec<S>>, Vec<Exit>), CompileError> {
        let body = self.body;
        let reached = self.reached();
        let mut stmts = Vec::new();
        let mut exits = Vec::new();
        for (block, reached) in body.blocks.iter().zip(reached) {
            if !reached {
                exits.push(Exit::Abort(self.var_value(0)));
                stmts.push(self.w.take());
                continue;
            }
            for (s, span) in block.statements.iter().zip(&block.spans) {
                self.l.at = Some((body.src, *span));
                self.statement(s)?;
            }
            // A call's place is the call's own, as on the CPU.
            self.l.at = Some((body.src, block.call_site()));
            exits.push(self.exit(&block.terminator)?);
            stmts.push(self.w.take());
        }
        Ok((stmts, exits))
    }

    /// Which of the body's blocks control reaches from its first, by the edges a kernel takes
    /// ([`Self::exit`]).
    fn reached(&self) -> Vec<bool> {
        let body = self.body;
        let mut reached = vec![false; body.blocks.len()];
        let mut work = vec![0];
        while let Some(b) = work.pop() {
            if b >= reached.len() || std::mem::replace(&mut reached[b], true) {
                continue;
            }
            match &body.blocks[b].terminator {
                Terminator::Goto(t) | Terminator::Drop { target: t, .. } => work.push(t.index()),
                Terminator::Call {
                    callee,
                    target,
                    on_error,
                    ..
                } => {
                    work.push(target.index());
                    if let Some((_, to)) = on_error
                        && self.can_fail(callee)
                    {
                        work.push(to.index());
                    }
                }
                Terminator::SwitchBool { then, else_, .. } => {
                    work.extend([then.index(), else_.index()]);
                }
                _ => {}
            }
        }
        reached
    }

    /// The blocks `stmts` (with their exits) in order of control: structured, or, for a shape
    /// that does not fit, the dispatcher.
    fn control_flow(&mut self, stmts: Vec<Vec<S>>, exits: &[Exit]) -> Vec<S> {
        let structured = structure::structure(&stmts, exits, &mut || self.fresh_return());
        structured.unwrap_or_else(|| self.dispatcher(stmts, exits))
    }

    /// The blocks `stmts` (with their exits) as the cases of a switch in a loop, the variable
    /// `bb` saying which runs next: correct for any control flow.
    fn dispatcher(&mut self, stmts: Vec<Vec<S>>, exits: &[Exit]) -> Vec<S> {
        let i32t = self.l.types.scalar(Scalar::I32);
        let bb = self.w.local("bb".to_string(), i32t);
        let mut out = vec![self.goto(bb, 0)];
        let mut cases = Vec::new();
        for (n, (mut s, exit)) in stmts.into_iter().zip(exits).enumerate() {
            match *exit {
                Exit::Goto(t) => s.push(self.goto(bb, t)),
                Exit::Branch(condition, t, e) => s.push(S::If {
                    condition,
                    accept: Block::from_vec(vec![self.goto(bb, t)]),
                    reject: Block::from_vec(vec![self.goto(bb, e)]),
                }),
                Exit::Return(value) | Exit::Abort(value) => s.push(S::Return { value }),
            }
            cases.push(SwitchCase {
                value: SwitchValue::I32(n.fit::<i32>()),
                body: Block::from_vec(s),
                fall_through: false,
            });
        }
        // The loop's body: the function's value (for a block that is not there) and the block
        // to run are read, then the switch.
        let value = self.var_value(0);
        cases.push(SwitchCase {
            value: SwitchValue::Default,
            body: Block::from_vec(vec![S::Return { value }]),
            fall_through: false,
        });
        let pbb = self.w.add(Expression::LocalVariable(bb));
        let selector = self.w.load(pbb);
        let mut loop_body = self.w.take();
        loop_body.push(S::Switch { selector, cases });
        out.push(S::Loop {
            body: Block::from_vec(loop_body),
            continuing: Block::new(),
            break_if: None,
        });
        out
    }

    /// Goes to block `b` next, in the dispatcher whose variable is `bb`.
    fn goto(&mut self, bb: Handle<LocalVariable>, b: usize) -> S {
        let value = self.w.lit(Literal::I32(b.fit::<i32>()));
        let pointer = self.w.add(Expression::LocalVariable(bb));
        S::Store { pointer, value }
    }

    /// A pointer to local `i`'s variable.
    fn var(&mut self, i: usize) -> Handle<Expression> {
        let v = self.vars[i].expect("a local with a value");
        self.w.add(Expression::LocalVariable(v))
    }

    /// Local `i`'s value, if it has one, read in the statements being written.
    fn var_value(&mut self, i: usize) -> Option<Handle<Expression>> {
        let v = self.vars[i]?;
        let p = self.w.add(Expression::LocalVariable(v));
        Some(self.w.load(p))
    }

    /// Returns the function's value, read where the `return` is.
    fn return_value(&mut self) {
        let value = self.var_value(0);
        self.w.push(S::Return { value });
    }

    /// A `return` of the function's value, as statements of their own.
    fn fresh_return(&mut self) -> Vec<S> {
        let outer = self.w.take();
        self.return_value();
        self.w.resume(outer)
    }

    /// `if condition { … }`, the block's statements what `then` writes.
    fn when(&mut self, condition: Handle<Expression>, then: impl FnOnce(&mut Self)) {
        let outer = self.w.take();
        then(self);
        let accept = self.w.resume(outer);
        self.w.when(condition, accept);
    }

    fn statement(&mut self, s: &Statement) -> Result<(), CompileError> {
        match s {
            Statement::Assert {
                cond,
                expected,
                trap,
                range,
                ..
            } => self.assert(cond, *expected, *trap, *range),
            Statement::Assign(place, rv) => {
                let Some((ptr, ty)) = self.place(place)? else {
                    return Ok(());
                };
                if let Some(v) = self.rvalue(rv, &ty)? {
                    self.w.store(ptr, v);
                    self.written(place)?;
                }
                Ok(())
            }
            // `Read`, `StorageDead`, `Observe`. (An instance has no mark: `moddil_mir`, marks.)
            _ => Ok(()),
        }
    }

    /// Where a block with terminator `t` goes; a call's statements are written first.
    fn exit(&mut self, t: &Terminator) -> Result<Exit, CompileError> {
        Ok(match t {
            Terminator::Goto(b) | Terminator::Drop { target: b, .. } => Exit::Goto(b.index()),
            Terminator::SwitchBool { cond, then, else_ } => {
                let c = self.operand(cond)?.ok_or("a condition")?;
                Exit::Branch(c, then.index(), else_.index())
            }
            Terminator::Return => {
                self.leave_outs();
                Exit::Return(self.var_value(0))
            }
            Terminator::Trap(class, reason) => self.abort(*class, Some(reason.clone())),
            Terminator::Fail(error) => {
                self.leave_outs();
                self.fail(error)?
            }
            Terminator::Unreachable | Terminator::Resume | Terminator::Escape { .. } => {
                self.abort(TrapClass::Unreachable, None)
            }
            Terminator::Select { .. } => {
                return Err(CompileError::unsupported("a `select` in a kernel"));
            }
            Terminator::Call {
                callee,
                args,
                dest,
                target,
                on_error,
                ..
            } => {
                let failed = self.call(callee, args, dest)?;
                match on_error {
                    Some((error, to)) if self.can_fail(callee) => {
                        let failed = match failed {
                            Some(failed) => failed,
                            None => self.failed_into(error)?,
                        };
                        Exit::Branch(failed, to.index(), target.index())
                    }
                    _ => Exit::Goto(target.index()),
                }
            }
        })
    }
}

/// `name` as a WGSL identifier.
fn sanitize(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if out.starts_with(|c: char| c.is_ascii_digit()) || out.is_empty() {
        out.insert(0, 'f');
    }
    out
}
