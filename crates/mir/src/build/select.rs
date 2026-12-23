//! `select { p = op => body, … }` (`task.select.1`): each arm's operation's operands are
//! evaluated first, in order; then the prelude's `__select` waits until one of the operations
//! is ready, does it, and gives its arm's index, having written through borrows the operation's
//! result, or its error and that it failed. The chosen arm's pattern then binds the result, an
//! error passes on as `?` passes it, and the arm's body gives the value.
//!
//! What `__select` does through those borrows no statement shows, so the body says it in ways
//! drop elaboration follows: a result or an error is moved out of where `__select` wrote it by
//! the arm chosen, and a value to send is held as a `Some` that `__select` leaves `None`.
//!
//! An arm on a `#[selectable]` function (`task.select.4`) evaluates the call's arguments once,
//! calls the function's first part for the receiver to wait on, and, if chosen, its second
//! part with what was received: the call's result, or its error. One on a `#[selectable]` trait
//! method reached through a bound (`task.select.5`) does the same with the trait's hidden
//! methods for the two parts, which each impl fills in from its own method. Through `dyn`, what
//! the receiver carries is the impl's: the arm waits only until it is ready, and if chosen calls
//! the method itself, which receives.

use moddil_sema::Lang;
use moddil_sema::hir::{ExprId, ExprKind, SelectArm};
use moddil_sema::{Callee, Container, Ty};

use super::Builder;
use crate::{BinOp, BlockId, Const, Local, Operand, Place, RuntimeOp, Rvalue, TaskOp, Terminator};

/// What `__select` is told of one arm: what kind of operation, on which handle, with which
/// value to send, and where its result, error and failure go.
struct ArmOp {
    result: Local,
    error: Local,
    error_ty: Ty,
    failed: Local,
    /// Whether the operation is marked with `?`.
    marked: bool,
    /// For a `#[selectable]` function: what is left of its call.
    rest: Option<RestCall>,
}

/// What is left of a `#[selectable]` function's call once its receiver is waited on: the call,
/// its second part, and its arguments, each in a local.
type RestCall = (ExprId, Rest, Vec<Local>);

/// The second part of a `#[selectable]` function.
enum Rest {
    /// A closure of the function's body, of this type.
    Part(Ty),
    /// A trait's hidden method, with the call's type arguments (`task.select.5`).
    Method(u32, Vec<Ty>),
    /// The trait's method itself, called through `dyn` with the call's type arguments once its
    /// impl's receiver is ready (`task.select.5`): the impl receives and does the rest.
    Call(u32, Vec<Ty>),
}

impl Builder<'_> {
    pub(super) fn select(&mut self, e: ExprId, dest: Local, arms: &[SelectArm]) {
        let mut descs = Vec::new();
        let mut desc_tys = Vec::new();
        let mut ops = Vec::new();
        for arm in arms {
            let (desc, desc_ty, op) = self.arm_op(arm);
            descs.push(desc);
            desc_tys.push(desc_ty);
            ops.push(op);
        }
        let all_ty = Ty::tuple(desc_tys);
        let all = self.temp(all_ty.clone());
        self.cfg
            .assign(all, Rvalue::Aggregate(crate::AggregateKind::Tuple, descs));
        let chosen = self.temp(Ty::Int);
        let select = Callee::Fn {
            func: self.prelude_fn("__select"),
            args: vec![all_ty],
        };
        let range = self.range(e);
        self.call_into(
            None,
            select,
            Place::local(chosen),
            vec![Operand::Move(Place::local(all))],
            range,
        );
        let join = self.cfg.new_block();
        for (i, (arm, op)) in arms.iter().zip(&ops).enumerate() {
            self.chosen_arm(i, arm, op, chosen, dest, join);
        }
        self.cfg.terminate_into(Terminator::Unreachable, join);
    }

    /// The operation of `arm`, its operands evaluated: what `__select` is told of it (a tuple
    /// of its kind, its handle, what it sends, and borrows of where its result, its error and
    /// whether it failed go), that tuple's type, and the arm's locals.
    fn arm_op(&mut self, arm: &SelectArm) -> (Operand, Ty, ArmOp) {
        let (call, marked) = match self.hir.exprs[arm.op].kind {
            ExprKind::Question(x) => (x, true),
            _ => (arm.op, false),
        };
        let callee = self
            .types
            .callee(call)
            .expect("a checked operation")
            .clone();
        let func = callee.func();
        let sig = &self.items.fns[func as usize];
        // A selectable function with no body (a stub mod's) has no parts: it traps.
        let through_bound = match (&callee, sig.select_fns) {
            (Callee::Trait { .. }, Some(fns)) => Some(fns),
            _ => None,
        };
        let kind = match crate::runtime_op(self.items, func) {
            _ if through_bound.is_some() => 5,
            _ if sig.selectable && self.selectables.contains_key(&func) => 5,
            _ if sig.selectable => 4,
            Some(RuntimeOp::Task(TaskOp::Recv)) => 0,
            Some(RuntimeOp::Task(TaskOp::Send)) => 1,
            Some(RuntimeOp::Task(TaskOp::Join)) => 2,
            _ => 3,
        };
        // Through `dyn`, what the receiver carries is each impl's own: the arm only waits for it
        // to be ready, and the method itself receives.
        let through_dyn =
            through_bound.is_some() && matches!(callee.args().first(), Some(Ty::Dyn(..)));
        let (handle, handle_ty, rest) = if let Some(parts) = through_bound {
            let (rx, rx_ty, mut rest) = self.bound_receiver(call, &callee, parts, through_dyn);
            if through_dyn {
                rest.1 = Rest::Call(func, callee.args().to_vec());
            }
            (rx, rx_ty, Some(rest))
        } else if kind == 5 {
            let (rx, rx_ty, rest) = self.part_receiver(call, &callee);
            (rx, rx_ty, Some(rest))
        } else {
            match self.hir.exprs[call].kind.clone() {
                ExprKind::MethodCall { receiver, .. } => {
                    let place = self.scrutinee(receiver);
                    let t = self.value_ty(receiver);
                    let r = self.temp(Ty::reference(false, t.clone()));
                    self.cfg.assign(r, Rvalue::Ref(false, place));
                    (
                        Operand::Move(Place::local(r)),
                        Ty::reference(false, t),
                        None,
                    )
                }
                _ => (Operand::Const(Const::Unit), Ty::Unit, None),
            }
        };
        // A selectable function waits on its receiver, as `recv` does; through `dyn`, until
        // it is ready, without receiving (6).
        let kind = match kind {
            5 if through_dyn => 6,
            5 => 0,
            k => k,
        };
        let (payload, payload_ty) = match self.hir.exprs[call].kind.clone() {
            // The value to send is held as `Some`: a `select` that sends it, or drops it for a
            // channel that is closed, leaves `None` there, so what is left to drop when the
            // `select` is over, or is unwound, is what it did not take.
            ExprKind::MethodCall { args, .. } if kind == 1 => {
                let value = self.temp(self.value_ty(args[0]));
                self.eval_into(value, args[0]);
                let option = self
                    .items
                    .lang(Lang::Option)
                    .expect("the prelude's `Option`");
                let t = self.items.adts[option as usize]
                    .ty_with(option, vec![self.cfg.local_ty(value)]);
                let held = self.temp(t.clone());
                self.wrap(
                    held,
                    Lang::Option,
                    1,
                    vec![Operand::Move(Place::local(value))],
                );
                let r = self.temp(Ty::reference(true, t.clone()));
                self.cfg.assign(r, Rvalue::Ref(true, Place::local(held)));
                (Operand::Move(Place::local(r)), Ty::reference(true, t))
            }
            _ => (Operand::Const(Const::Unit), Ty::Unit),
        };
        // What is received, for a selectable function: an `Option` of what its receiver
        // carries, which its second part takes last.
        let result_ty = match &rest {
            Some((_, Rest::Part(Ty::Closure(c)), _)) => {
                c.params.last().cloned().unwrap_or(Ty::Error)
            }
            Some((_, Rest::Method(f, targs), _)) => self.items.fns[*f as usize]
                .params
                .last()
                .map_or(Ty::Error, |p| p.ty.subst(targs)),
            Some((_, Rest::Call(..), _)) => Ty::Unit,
            Some(_) => Ty::Error,
            None => self.ty(call),
        };
        let fails = match &rest {
            Some(_) => Ty::Never,
            None => self.fx.fns[func as usize].fails.subst(callee.args()),
        };
        let error_ty = if fails == Ty::Never { Ty::Unit } else { fails };
        let result = self.temp(result_ty.clone());
        let error = self.temp(error_ty.clone());
        let failed = self.temp(Ty::Bool);
        // Fresh each time the `select` runs: in a loop, the last time's result was moved out
        // by its arm's pattern.
        for l in [result, error] {
            self.cfg.push(crate::Statement::StorageDead(l));
        }
        self.cfg
            .assign(failed, Rvalue::Use(Operand::Const(Const::Bool(false))));
        let mut parts = vec![Operand::Const(Const::Int(kind)), handle, payload];
        let mut tys = vec![Ty::Int, handle_ty, payload_ty];
        for (l, t) in [
            (result, result_ty),
            (error, error_ty.clone()),
            (failed, Ty::Bool),
        ] {
            let r = self.temp(Ty::reference(true, t.clone()));
            self.cfg.assign(r, Rvalue::Ref(true, Place::local(l)));
            parts.push(Operand::Move(Place::local(r)));
            tys.push(Ty::reference(true, t));
        }
        let desc_ty = Ty::tuple(tys);
        let desc = self.temp(desc_ty.clone());
        self.cfg
            .assign(desc, Rvalue::Aggregate(crate::AggregateKind::Tuple, parts));
        let op = ArmOp {
            result,
            error,
            error_ty,
            failed,
            marked,
            rest,
        };
        (Operand::Move(Place::local(desc)), desc_ty, op)
    }

    /// The receiver that `call`, of a `#[selectable]` trait method reached through a bound
    /// (`task.select.5`), waits on: what the trait's hidden method for its first part,
    /// `parts.0`, gives for the call's arguments, with its type, and the hidden method for its
    /// second part, `parts.1`, to call if the arm is chosen.
    ///
    /// Through `dyn` (`erased`), the receiver's type is taken as `&Receiver<()>`: what it
    /// carries is the impl's, and only its channel is waited on.
    fn bound_receiver(
        &mut self,
        call: ExprId,
        callee: &Callee,
        (recv_f, rest_f): (u32, u32),
        erased: bool,
    ) -> (Operand, Ty, RestCall) {
        let targs = callee.args().to_vec();
        let params: Vec<Ty> = self.items.fns[recv_f as usize]
            .params
            .iter()
            .map(|p| p.ty.subst(&targs))
            .collect();
        let args = self.selectable_args(call, &params);
        let rx_ty = match self.items.lang(Lang::Receiver) {
            Some(r) if erased => {
                Ty::reference(false, Ty::Adt(r, "Receiver".into(), vec![Ty::Unit].into()))
            }
            _ => self.items.fns[recv_f as usize].ret.subst(&targs),
        };
        let rx = self.temp(rx_ty.clone());
        let ops = args
            .iter()
            .map(|&a| Operand::Copy(Place::local(a)))
            .collect();
        let range = self.range(call);
        self.call_into(
            None,
            Callee::Trait {
                func: recv_f,
                args: targs.clone(),
            },
            Place::local(rx),
            ops,
            range,
        );
        let rest = (call, Rest::Method(rest_f, targs), args);
        (Operand::Copy(Place::local(rx)), rx_ty, rest)
    }

    /// The receiver that `call`, of a `#[selectable]` function (`task.select.4`), waits on:
    /// what the function's first part gives for the call's arguments, with its type, and its
    /// second part, to call if the arm is chosen.
    fn part_receiver(&mut self, call: ExprId, callee: &Callee) -> (Operand, Ty, RestCall) {
        let (chan, done) = self.selectables[&callee.func()].clone();
        let (chan, done) = (chan.subst(callee.args()), done.subst(callee.args()));
        let params = match &chan {
            Ty::Closure(c) => c.params.to_vec(),
            _ => Vec::new(),
        };
        let args = self.selectable_args(call, &params);
        let rx_ty = match &chan {
            Ty::Closure(c) => c.ret.clone(),
            _ => Ty::Error,
        };
        let rx = self.temp(rx_ty.clone());
        self.call_part(None, &chan, &args, None, rx);
        let rest = (call, Rest::Part(done), args);
        (Operand::Copy(Place::local(rx)), rx_ty, rest)
    }

    /// Arm `i`, if `chosen` says it is the one: its operation's error passes on as its `?`
    /// says, a selectable function's second part runs with what was received, the arm's
    /// pattern binds the result, and its body gives `dest` the value, on the way to `join`.
    fn chosen_arm(
        &mut self,
        i: usize,
        arm: &SelectArm,
        op: &ArmOp,
        chosen: Local,
        dest: Local,
        join: BlockId,
    ) {
        let is = self.temp(Ty::Bool);
        self.cfg.assign(
            is,
            Rvalue::Binary(
                BinOp::Eq,
                Operand::Copy(Place::local(chosen)),
                Operand::Const(Const::Int(i as i64)),
            ),
        );
        let next = self.cfg.new_block();
        self.cfg.branch(Operand::Copy(Place::local(is)), next);
        if op.marked && op.error_ty != Ty::Unit {
            let ok = self.cfg.new_block();
            let bad = self.cfg.new_block();
            self.cfg.terminate(Terminator::SwitchBool {
                cond: Operand::Copy(Place::local(op.failed)),
                then: bad,
                else_: ok,
            });
            self.cfg.continue_in(bad);
            self.raise(Operand::Move(Place::local(op.error)), &op.error_ty.clone());
            self.cfg.continue_in(ok);
        }
        // A selectable function's second part, with what was received.
        let result = match &op.rest {
            Some((call, Rest::Part(done), args)) => {
                let out = self.temp(self.ty(*call));
                self.call_part(Some(*call), done, args, Some(op.result), out);
                out
            }
            Some((call, Rest::Method(f, targs) | Rest::Call(f, targs), args)) => {
                let out = self.temp(self.ty(*call));
                let mut ops: Vec<Operand> = args
                    .iter()
                    .map(|&a| Operand::Copy(Place::local(a)))
                    .collect();
                if matches!(op.rest, Some((_, Rest::Method(..), _))) {
                    ops.push(Operand::Move(Place::local(op.result)));
                } else {
                    // Not passed on: held from here by a temporary, which the statement's
                    // end drops.
                    let got = self.temp(self.cfg.local_ty(op.result));
                    self.cfg
                        .assign(got, Rvalue::Use(Operand::Move(Place::local(op.result))));
                }
                // Its error passes on, as the arm's `?` says.
                self.on_error
                    .insert(*call, super::errors::OnError::Propagate(None));
                let range = self.range(*call);
                self.call_into(
                    Some(*call),
                    Callee::Trait {
                        func: *f,
                        args: targs.clone(),
                    },
                    Place::local(out),
                    ops,
                    range,
                );
                out
            }
            // The `select` wrote the result through its borrow: it is moved to a local that
            // holds it from here on, for the pattern to bind and the scope to drop.
            None => {
                let got = self.temp(self.cfg.local_ty(op.result));
                self.cfg
                    .assign(got, Rvalue::Use(Operand::Move(Place::local(op.result))));
                got
            }
        };
        let fail = self.cfg.new_block();
        self.match_pat(arm.pat, &Place::local(result), fail);
        self.eval_into(dest, arm.body);
        self.cfg.terminate_into(Terminator::Goto(join), next);
    }

    /// The arguments of selectable call `call`, each evaluated once into a local of the type
    /// its parts take it as, `params`.
    fn selectable_args(&mut self, call: ExprId, params: &[Ty]) -> Vec<Local> {
        let mut ops = Vec::new();
        match self.hir.exprs[call].kind.clone() {
            ExprKind::MethodCall { receiver, args, .. } => {
                let adjust = self.types.adjust(call);
                let recv = match adjust.autoref {
                    Some(m) => {
                        let mut place = self.place(receiver);
                        let inner = match self.ty(receiver) {
                            Ty::Ref(_, t) if adjust.deref => {
                                place = place.deref();
                                (*t).clone()
                            }
                            t => t,
                        };
                        let t = self.temp(Ty::reference(m, inner));
                        self.cfg.assign(t, Rvalue::Ref(m, place));
                        Operand::Move(Place::local(t))
                    }
                    None => self.operand(receiver, &args),
                };
                ops.push(recv);
                ops.extend(self.operands(&args));
            }
            ExprKind::Call { args, .. } => ops.extend(self.operands(&args)),
            _ => {}
        }
        ops.into_iter()
            .enumerate()
            .map(|(i, op)| {
                let t = self.temp(params.get(i).cloned().unwrap_or(Ty::Error));
                self.cfg.assign(t, Rvalue::Use(op));
                t
            })
            .collect()
    }

    /// Calls part `part` of a selectable function, a closure capturing nothing, with `args`
    /// (copied: borrows and `Copy` values) and, for the second part, what was received
    /// (moved), into `dest`; its error goes where call `call`'s would.
    fn call_part(
        &mut self,
        call: Option<ExprId>,
        part: &Ty,
        args: &[Local],
        received: Option<Local>,
        dest: Local,
    ) {
        let range = call.map(|c| self.range(c)).unwrap_or_default();
        let value = self.temp(part.clone());
        self.cfg.assign(
            value,
            Rvalue::Aggregate(crate::AggregateKind::Closure(part.clone()), Vec::new()),
        );
        let r = self.temp(Ty::reference(false, part.clone()));
        self.cfg.assign(r, Rvalue::Ref(false, Place::local(value)));
        let mut ops: Vec<Operand> = args
            .iter()
            .map(|&a| Operand::Copy(Place::local(a)))
            .collect();
        let mut tys: Vec<Ty> = args.iter().map(|&a| self.cfg.local_ty(a)).collect();
        if let Some(got) = received {
            ops.push(Operand::Move(Place::local(got)));
            tys.push(self.cfg.local_ty(got));
        }
        let tuple_ty = Ty::tuple(tys);
        let tuple = self.temp(tuple_ty.clone());
        self.cfg
            .assign(tuple, Rvalue::Aggregate(crate::AggregateKind::Tuple, ops));
        // An error of the rest passes on, as the arm's `?` says (a call that can fail is
        // marked, or is an error).
        if let Some(c) = call {
            self.on_error
                .insert(c, super::errors::OnError::Propagate(None));
        }
        let fn_call = self.trait_method(Lang::Fn, "call");
        self.call_into(
            call,
            Callee::Trait {
                func: fn_call,
                args: vec![part.clone(), tuple_ty],
            },
            Place::local(dest),
            vec![
                Operand::Move(Place::local(r)),
                Operand::Move(Place::local(tuple)),
            ],
            range,
        );
    }

    /// Method `name` of the prelude's trait `tr`.
    fn trait_method(&self, tr: Lang, name: &str) -> u32 {
        let t = self.items.lang(tr).expect("a prelude trait");
        self.items
            .fns
            .iter()
            .position(|f| matches!(f.container, Container::Trait(k) if k == t) && f.name == name)
            .expect("the trait's method") as u32
    }

    /// The prelude's free function `name`.
    pub(super) fn prelude_fn(&self, name: &str) -> u32 {
        self.items.prelude_fn(name).expect("a prelude function")
    }
}
