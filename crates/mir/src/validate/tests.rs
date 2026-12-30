//! Each rule of the validator, on a body the compiler built and a test then broke by hand.

use moddil_sema::{Callee, Database, Item, Owner, Program, Src, Ty};
use moddil_syntax::TextRange;
use moddil_syntax::target::Target;

use super::{Phase, Rule, validate};
use crate::{
    BlockId, Body, Const, Local, Operand, Place, Rvalue, Statement, Terminator, mir, mir_for,
};

/// What the bodies broken below are built from.
const TEXT: &str = "struct P { x: int, y: bool }
struct E {}
fn add(a: int, b: int) -> int { a + b }
fn risky(a: int) -> int with fail(E) { if a < 0 { fail(E {}); } a }
fn calls(p: P) -> int { let n = add(p.x, 1); if p.y { n } else { 0 } }
fn tries() -> int with fail(E) { risky(1)? }
fn defers(a: int) -> int { defer { let k = add(a, 1); } a }
fn id<T>(x: T) -> T { x }
fn word() -> &str { \"hi\" }
fn wide() -> int { if const target.arch == Arch::Wasm32 { 4 } else { 8 } }
struct G { n: int }
impl Drop for G { fn drop(self) {} }
fn sink(g: G) {}
fn maybe(g: G, c: bool) { if c { sink(g); } }
fn kept(g: G) -> int { g.n }
struct H { g: G, n: int }
fn refit(mut h: H) -> int { h.g = G { n: 2 }; h.n }
fn apart(a: [G; 2]) -> int { let [x, y] = a; x.n + y.n }
fn picks(a: &Receiver<int>, b: Sender<int>) -> int with suspend, fail(Closed) {
    select { x = a.recv() => x.unwrap_or(0), _ = b.send(1)? => 2 }
}
type Small = int where self < 10;
fn small(n: int) -> int with fail(RefinementError) { let s = Small::new(n)?; s }
";

/// The program of [`TEXT`], and its function `name`.
fn function<'db>(db: &'db Database, name: &str) -> (Program, Owner<'db>) {
    let program = crate::checked(db, TEXT);
    let items = moddil_sema::item_tree(db, program);
    let f = (items.fns.iter())
        .position(|f| f.name == name && f.src == Src::File(0))
        .expect("a function of the text");
    (program, Owner::new(db, program, Item::Fn(f as u32)))
}

/// The rules the body of `name` breaks at `phase` once `brake` has changed it. As the compiler
/// gives it, it breaks none.
fn broken(name: &str, phase: Phase, brake: impl FnOnce(&mut Body)) -> Vec<Rule> {
    let db = Database::default();
    let (program, owner) = function(&db, name);
    let built = match phase {
        Phase::Built => mir(&db, owner),
        Phase::ForTarget | Phase::Instance => mir_for(&db, owner, Target::host()),
    };
    let mut body = built.clone().expect("no errors");
    assert_eq!(validate(&db, program, &body, phase), Ok(()));
    brake(&mut body);
    let mut rules: Vec<Rule> = validate(&db, program, &body, phase)
        .err()
        .unwrap_or_default()
        .iter()
        .map(|v| v.rule)
        .collect();
    rules.sort();
    rules.dedup();
    rules
}

/// Adds `s` at the end of the entry block.
fn push(body: &mut Body, s: Statement) {
    let entry = &mut body.blocks[0];
    entry.statements.push(s);
    entry.spans.push(TextRange::default());
    entry.nodes.push(0);
}

/// The first call of `body`.
fn call(body: &mut Body) -> &mut Terminator {
    (body.blocks.iter_mut())
        .map(|b| &mut b.terminator)
        .find(|t| matches!(t, Terminator::Call { .. }))
        .expect("a call")
}

/// `_0 = value`.
fn returns(value: Const) -> Statement {
    Statement::Assign(
        Place::local(Local::RETURN),
        Rvalue::Use(Operand::Const(value)),
    )
}

#[test]
fn a_body_has_a_local_for_each_argument() {
    let rules = broken("calls", Phase::Built, |b| b.arg_count = b.locals.len());
    assert_eq!(rules, [Rule::Shape]);
    let rules = broken("calls", Phase::Built, |b| b.late.push((Local(1), false)));
    assert_eq!(rules, [Rule::Shape]);
}

#[test]
fn a_terminator_names_a_block_that_exists() {
    let rules = broken("calls", Phase::ForTarget, |b| {
        b.blocks[0].terminator = Terminator::Goto(BlockId(999));
    });
    assert_eq!(rules, [Rule::BlockInRange]);
    let rules = broken("calls", Phase::ForTarget, |b| {
        b.cleanups[1] = BlockId(999);
    });
    assert_eq!(rules, [Rule::BlockInRange]);
}

#[test]
fn a_statement_names_a_local_that_exists() {
    let rules = broken("calls", Phase::ForTarget, |b| {
        push(b, Statement::StorageDead(Local(999)));
    });
    assert_eq!(rules, [Rule::LocalInRange]);
    let rules = broken("calls", Phase::ForTarget, |b| {
        push(b, Statement::Read(Place::local(Local(999)).field(0)));
    });
    assert_eq!(rules, [Rule::LocalInRange]);
    let rules = broken("calls", Phase::ForTarget, |b| b.escape = Some(Local(999)));
    assert_eq!(rules, [Rule::LocalInRange]);
}

#[test]
fn a_block_has_a_span_and_a_node_for_each_statement() {
    let rules = broken("calls", Phase::ForTarget, |b| {
        b.blocks[0].spans.push(TextRange::default());
    });
    assert_eq!(rules, [Rule::ParallelLengths]);
    let rules = broken("calls", Phase::ForTarget, |b| {
        b.blocks[0].nodes.push(0);
    });
    assert_eq!(rules, [Rule::ParallelLengths]);
}

#[test]
fn a_scope_node_is_in_the_cleanup_table() {
    let rules = broken("calls", Phase::ForTarget, |b| {
        b.blocks[0].terminator_node = 999;
    });
    assert_eq!(rules, [Rule::NodeInRange]);
    let rules = broken("calls", Phase::ForTarget, |b| b.cleanups.clear());
    assert_eq!(rules, [Rule::NodeInRange]);
}

#[test]
fn a_string_constant_is_in_the_body_s_table() {
    let rules = broken("word", Phase::ForTarget, |b| b.strs.clear());
    assert_eq!(rules, [Rule::ConstInRange]);
}

#[test]
fn the_cleanup_table_names_cleanup_blocks() {
    let rules = broken("calls", Phase::ForTarget, |b| b.cleanups[1] = BlockId(0));
    assert_eq!(rules, [Rule::CleanupTable]);
}

#[test]
fn only_unwinding_reaches_a_cleanup_block() {
    // Into cleanup code by an edge.
    let rules = broken("calls", Phase::ForTarget, |b| {
        b.blocks[0].terminator = Terminator::Goto(b.cleanups[0]);
    });
    assert_eq!(rules, [Rule::CleanupEdge]);
    // And out of it.
    let rules = broken("calls", Phase::ForTarget, |b| {
        let last = b.cleanups[0].index();
        b.blocks[last].terminator = Terminator::Goto(BlockId(0));
    });
    assert_eq!(rules, [Rule::CleanupEdge]);
}

#[test]
fn unwinding_from_cleanup_code_goes_on_down_the_chain() {
    // The cleanup that drops `g` unwinds, if its drop traps, to itself.
    let rules = broken("maybe", Phase::ForTarget, |b| {
        let drops = (b.blocks.iter())
            .position(|x| x.cleanup && matches!(x.terminator, Terminator::Drop { .. }))
            .expect("a drop in cleanup code");
        b.cleanups.push(BlockId(drops as u32));
        b.blocks[drops].terminator_node = b.cleanups.len() as u32 - 1;
    });
    assert_eq!(rules, [Rule::CleanupChain]);
}

#[test]
fn cleanup_code_ends_by_resuming() {
    let rules = broken("calls", Phase::ForTarget, |b| {
        b.blocks[0].terminator = Terminator::Resume;
    });
    assert_eq!(rules, [Rule::CleanupEnd]);
    // A body with no escape slot has nothing to return from its cleanup.
    let rules = broken("calls", Phase::ForTarget, |b| {
        let last = b.cleanups[0].index();
        b.blocks[last].terminator = Terminator::Return;
    });
    assert_eq!(rules, [Rule::CleanupEnd]);
    let rules = broken("calls", Phase::ForTarget, |b| {
        let last = b.cleanups[0].index();
        b.blocks[last].terminator = Terminator::Fail(Operand::Const(Const::Unit));
        b.fails = Ty::Unit;
    });
    assert_eq!(rules, [Rule::CleanupEnd]);
}

#[test]
fn a_cleanup_local_is_used_by_cleanup_code_only() {
    let rules = broken("defers", Phase::ForTarget, |b| {
        assert!(!b.cleanup_locals.is_empty());
        let l = Local(b.cleanup_locals.start as u32);
        push(b, Statement::StorageDead(l));
    });
    assert_eq!(rules, [Rule::CleanupLocal]);
    let rules = broken("defers", Phase::ForTarget, |b| {
        b.cleanup_locals = 1..b.locals.len() + 1;
    });
    assert_eq!(rules, [Rule::CleanupLocal]);
}

#[test]
fn every_block_built_is_reached() {
    let rules = broken("calls", Phase::Built, |b| {
        let entry = b.blocks[0].clone();
        b.blocks.push(entry);
    });
    assert_eq!(rules, [Rule::Reachable]);
}

#[test]
fn no_type_is_an_error_or_being_inferred() {
    for bad in [Ty::Error, Ty::Infer(0), Ty::reference(false, Ty::Error)] {
        let rules = broken("calls", Phase::ForTarget, |b| b.locals[2].ty = bad.clone());
        assert_eq!(rules, [Rule::Type], "{bad:?}");
    }
    // A type a statement names.
    let rules = broken("calls", Phase::ForTarget, |b| {
        let int = Operand::Const(Const::Int(1));
        push(
            b,
            Statement::Assign(Place::local(Local::RETURN), Rvalue::Widen(int, Ty::Error)),
        );
    });
    assert_eq!(rules, [Rule::Type]);
    // And a callee's type argument.
    let rules = broken("calls", Phase::ForTarget, |b| {
        if let Terminator::Call { callee, .. } = call(b) {
            *callee = Callee::Fn {
                func: callee.func(),
                args: vec![Ty::Infer(3)],
            };
        }
    });
    assert_eq!(rules, [Rule::Type]);
}

#[test]
fn a_projection_applies_to_the_type_before_it() {
    // `_1` is a `P`, of two fields.
    let p = Place::local(Local(1));
    for bad in [
        p.field(7),
        p.deref(),
        p.field(0).field(0),
        p.index(Local(1)),
        p.downcast(3).field(0),
    ] {
        let rules = broken("calls", Phase::ForTarget, |b| {
            push(b, Statement::Read(bad.clone()));
        });
        assert_eq!(rules, [Rule::PlaceType], "{bad:?}");
    }
    let rules = broken("calls", Phase::ForTarget, |b| {
        push(b, Statement::Read(p.field(1)));
    });
    assert_eq!(rules, []);
}

#[test]
fn an_operand_has_the_type_its_use_needs() {
    // A `bool` into the `int` result.
    let rules = broken("calls", Phase::ForTarget, |b| {
        push(b, returns(Const::Bool(true)));
    });
    assert_eq!(rules, [Rule::OperandType]);
    // An `int` condition.
    let rules = broken("calls", Phase::ForTarget, |b| {
        let cond = Operand::Const(Const::Int(1));
        b.blocks[0].terminator = Terminator::SwitchBool {
            cond,
            then: BlockId(0),
            else_: BlockId(0),
        };
    });
    assert_eq!(rules, [Rule::OperandType]);
    // A borrow where the value is wanted.
    let rules = broken("calls", Phase::ForTarget, |b| {
        let r = Rvalue::Ref(false, Place::local(Local(1)).field(0));
        push(b, Statement::Assign(Place::local(Local::RETURN), r));
    });
    assert_eq!(rules, [Rule::OperandType]);
    // A struct built from too few fields.
    let rules = broken("calls", Phase::ForTarget, |b| {
        let kind = crate::AggregateKind::Adt {
            adt: b.locals[1].ty.adt().expect("a struct"),
            variant: 0,
            path: "P".to_string(),
        };
        let p = Rvalue::Aggregate(kind, vec![Operand::Const(Const::Int(1))]);
        push(b, Statement::Assign(Place::local(Local(1)), p));
    });
    assert_eq!(rules, [Rule::OperandType]);
}

#[test]
fn a_call_has_an_error_edge_exactly_when_its_callee_can_fail() {
    // `add` cannot fail.
    let rules = broken("calls", Phase::ForTarget, |b| {
        let to = Place::local(Local::RETURN);
        if let Terminator::Call {
            on_error, target, ..
        } = call(b)
        {
            *on_error = Some((to, *target));
        }
    });
    assert_eq!(rules, [Rule::Call]);
    // `risky` can.
    let rules = broken("tries", Phase::ForTarget, |b| {
        if let Terminator::Call { on_error, .. } = call(b) {
            assert!(on_error.is_some());
            *on_error = None;
        }
    });
    assert_eq!(rules, [Rule::Call]);
}

#[test]
fn a_fail_raises_an_error_of_the_body_s_set() {
    let db = Database::default();
    let (_, owner) = function(&db, "risky");
    let body = mir(&db, owner).as_ref().expect("no errors");
    assert_eq!(format!("{:?}", body.fails), "E");
    let (_, owner) = function(&db, "add");
    assert_eq!(
        mir(&db, owner).as_ref().expect("no errors").fails,
        Ty::Never
    );
    let rules = broken("risky", Phase::Built, |body| body.fails = Ty::Never);
    assert_eq!(rules, [Rule::Fails]);
}

#[test]
fn a_select_s_arm_has_the_places_its_operation_needs() {
    fn select(body: &mut Body) -> (&mut Vec<crate::SelectArm>, &mut Place) {
        let found = body
            .blocks
            .iter_mut()
            .find_map(|b| match &mut b.terminator {
                Terminator::Select { arms, chosen, .. } => Some((arms, chosen)),
                _ => None,
            });
        found.expect("a select")
    }
    // The value an arm sends is held where the terminator says, as an `Option`.
    let rules = broken("picks", Phase::Built, |body| select(body).0[1].send = None);
    assert_eq!(rules, [Rule::Select]);
    let rules = broken("picks", Phase::Built, |body| {
        let (arms, _) = select(body);
        arms[0].send = arms[1].send.clone();
    });
    assert_eq!(rules, [Rule::Select]);
    let rules = broken("picks", Phase::Built, |body| {
        let (arms, _) = select(body);
        arms[1].send = Some(arms[1].failed.clone());
    });
    assert_eq!(rules, [Rule::Select]);
    // Whether an arm failed is a `bool`, and the arm chosen an `int`.
    let rules = broken("picks", Phase::Built, |body| {
        let (arms, chosen) = select(body);
        arms[0].failed = chosen.clone();
    });
    assert_eq!(rules, [Rule::Select]);
    let rules = broken("picks", Phase::Built, |body| {
        let (arms, chosen) = select(body);
        *chosen = arms[0].failed.clone();
    });
    assert_eq!(rules, [Rule::Select]);
}

#[test]
fn a_call_names_a_function_and_gives_it_its_arguments() {
    let rules = broken("calls", Phase::ForTarget, |b| {
        if let Terminator::Call { args, .. } = call(b) {
            args.pop();
        }
    });
    assert_eq!(rules, [Rule::Call]);
    let rules = broken("calls", Phase::ForTarget, |b| {
        if let Terminator::Call { callee, .. } = call(b) {
            *callee = Callee::Fn {
                func: u32::MAX,
                args: Vec::new(),
            };
        }
    });
    assert_eq!(rules, [Rule::Call]);
}

#[test]
fn no_condition_on_the_target_is_left_for_a_runner() {
    let db = Database::default();
    let (program, owner) = function(&db, "wide");
    // As built, the condition is there, as a branch's.
    let built = mir(&db, owner).as_ref().expect("no errors");
    assert_eq!(validate(&db, program, built, Phase::Built), Ok(()));
    let found = validate(&db, program, built, Phase::ForTarget).expect_err("undecided");
    assert!(
        found.iter().all(|v| v.rule == Rule::TargetDecided),
        "{found:?}"
    );
    // Decided, its blocks not taken are emptied, their spans and nodes with them.
    let decided = mir_for(&db, owner, Target::host())
        .as_ref()
        .expect("no errors");
    assert_eq!(validate(&db, program, decided, Phase::ForTarget), Ok(()));
    // Before it is decided, it is a branch's condition and nothing else.
    let rules = broken("wide", Phase::Built, |b| push(b, returns(Const::Target(0))));
    assert_eq!(rules, [Rule::OperandType, Rule::TargetDecided]);
    let rules = broken("wide", Phase::Built, |b| b.targets.clear());
    assert_eq!(rules, [Rule::ConstInRange]);
}

#[test]
fn an_instance_has_no_type_parameter() {
    // `id<T>` as built is not an instance; a function of no parameters is its own.
    assert_eq!(broken("id", Phase::ForTarget, |_| {}), []);
    let db = Database::default();
    let (program, owner) = function(&db, "id");
    let body = mir_for(&db, owner, Target::host())
        .as_ref()
        .expect("no errors");
    let found = validate(&db, program, body, Phase::Instance).expect_err("generic");
    assert!(found.iter().all(|v| v.rule == Rule::Concrete), "{found:?}");
    assert_eq!(broken("calls", Phase::Instance, |_| {}), []);
    let rules = broken("calls", Phase::Instance, |b| {
        b.locals
            .push(crate::LocalDecl::temp(Ty::Param(0, "T".into())));
    });
    assert_eq!(rules, [Rule::Concrete]);
    // An array's length is a number.
    let rules = broken("calls", Phase::Instance, |b| {
        b.locals
            .push(crate::LocalDecl::temp(Ty::array(Ty::Int, Ty::Int)));
    });
    assert_eq!(rules, [Rule::Concrete]);
}

/// The flag of `body`'s first argument.
fn flag(body: &Body) -> Local {
    let (flag, place) = body.flags.first().expect("a drop flag");
    assert_eq!(*place, Place::local(Local(1)));
    *flag
}

#[test]
fn a_drop_flag_is_a_bool_local_assigned_constants() {
    // `maybe` moves its argument on one path: its drop is by a flag. `kept` never does.
    assert_eq!(broken("maybe", Phase::ForTarget, |b| _ = flag(b)), []);
    assert_eq!(
        broken("kept", Phase::ForTarget, |b| assert!(b.flags.is_empty())),
        []
    );
    let rules = broken("maybe", Phase::ForTarget, |b| {
        let held = Rvalue::Holds(Place::local(Local(1)));
        push(b, Statement::Assign(Place::local(Local(2)), held));
    });
    assert_eq!(rules, [Rule::DropFlag]);
    let rules = broken("maybe", Phase::ForTarget, |b| {
        let copy = Rvalue::Use(Operand::Copy(Place::local(Local(2))));
        let f = flag(b);
        push(b, Statement::Assign(Place::local(f), copy));
    });
    assert_eq!(rules, [Rule::DropFlag]);
    // An argument is no flag, nor is an `int`, nor a local that is another's flag already.
    for bad in [Local(2), Local(1)] {
        let rules = broken("maybe", Phase::ForTarget, |b| b.flags[0].0 = bad);
        assert_eq!(rules, [Rule::DropFlag], "{bad:?}");
    }
    let rules = broken("maybe", Phase::ForTarget, |b| {
        let again = b.flags[0].clone();
        b.flags.push(again);
    });
    assert_eq!(rules, [Rule::DropFlag]);
}

#[test]
fn a_drop_runs_only_where_its_place_holds_a_value() {
    // The flag left set where the value is moved away: the drop behind it may run on nothing.
    let rules = broken("maybe", Phase::ForTarget, |b| {
        let f = flag(b);
        let mut cleared = 0;
        for block in &mut b.blocks {
            for s in &mut block.statements {
                if let Statement::Assign(p, r) = s
                    && p.local == f
                    && *r == Rvalue::Use(Operand::Const(Const::Bool(false)))
                {
                    *r = Rvalue::Use(Operand::Const(Const::Bool(true)));
                    cleared += 1;
                }
            }
        }
        assert!(cleared > 0, "the flag is cleared where the value is moved");
    });
    assert_eq!(rules, [Rule::DropInit]);
    // The drop not behind its flag.
    let rules = broken("maybe", Phase::ForTarget, |b| {
        let f = flag(b);
        let mut tested = 0;
        for block in &mut b.blocks {
            if let Terminator::SwitchBool { cond, then, .. } = &block.terminator
                && *cond == Operand::Copy(Place::local(f))
            {
                block.terminator = Terminator::Goto(*then);
                tested += 1;
            }
        }
        assert!(tested > 0, "the drop is behind its flag");
    });
    assert_eq!(rules, [Rule::DropInit]);
    // A value dropped twice.
    let rules = broken("kept", Phase::ForTarget, |b| {
        let at = (b.blocks.iter())
            .position(|block| matches!(block.terminator, Terminator::Drop { .. }) && !block.cleanup)
            .expect("a drop");
        let mut again = b.blocks[at].clone();
        again.statements.clear();
        again.spans.clear();
        again.nodes.clear();
        b.blocks.push(again);
        let second = BlockId(b.blocks.len() as u32 - 1);
        let Terminator::Drop { target, .. } = &mut b.blocks[at].terminator else {
            unreachable!("a drop")
        };
        *target = second;
    });
    assert_eq!(rules, [Rule::DropInit]);
    // A part dropped twice before it is assigned again: an assignment to a field drops what
    // the field held, once.
    let rules = broken("refit", Phase::ForTarget, |b| {
        let at = (b.blocks.iter())
            .position(|block| {
                matches!(&block.terminator, Terminator::Drop { place, .. } if !place.projection.is_empty())
                    && !block.cleanup
            })
            .expect("the drop of a field");
        let mut again = b.blocks[at].clone();
        again.statements.clear();
        again.spans.clear();
        again.nodes.clear();
        b.blocks.push(again);
        let second = BlockId(b.blocks.len() as u32 - 1);
        let Terminator::Drop { target, .. } = &mut b.blocks[at].terminator else {
            unreachable!("a drop")
        };
        *target = second;
    });
    assert_eq!(rules, [Rule::DropInit]);
    // If the drop of what the field held unwinds, the field holds nothing: the cleanup
    // drops it by its flag, not whatever the flag says.
    let rules = broken("refit", Phase::ForTarget, |b| {
        let part: Vec<Local> = (b.flags.iter())
            .filter(|(_, place)| !place.projection.is_empty())
            .map(|(flag, _)| *flag)
            .collect();
        let mut tested = 0;
        for block in b.blocks.iter_mut().filter(|block| block.cleanup) {
            if let Terminator::SwitchBool { cond, then, .. } = &block.terminator
                && part
                    .iter()
                    .any(|f| *cond == Operand::Copy(Place::local(*f)))
            {
                block.terminator = Terminator::Goto(*then);
                tested += 1;
            }
        }
        assert!(
            tested > 0,
            "the field's drop in the cleanup is behind its flag"
        );
    });
    assert_eq!(rules, [Rule::DropInit]);
    // An array a pattern took apart holds no value: a drop of it would drop its elements
    // again.
    assert_eq!(broken("apart", Phase::ForTarget, |_| {}), []);
    let rules = broken("apart", Phase::ForTarget, |b| {
        let mut array = None;
        let mut note = |o: &Operand| {
            if let Operand::Move(p) = o
                && matches!(p.projection.first(), Some(crate::Projection::Index(_)))
            {
                array = Some(p.local);
            }
        };
        for block in &b.blocks {
            (block.statements.iter()).for_each(|s| s.each_operand(&mut note));
        }
        let array = array.expect("an element moved out of the array");
        let at = (b.blocks.iter())
            .position(|block| matches!(block.terminator, Terminator::Drop { .. }) && !block.cleanup)
            .expect("a drop");
        let mut again = b.blocks[at].clone();
        again.statements.clear();
        again.spans.clear();
        again.nodes.clear();
        if let Terminator::Drop { place, .. } = &mut again.terminator {
            *place = Place::local(array);
        }
        b.blocks.push(again);
        let second = BlockId(b.blocks.len() as u32 - 1);
        let Terminator::Drop { target, .. } = &mut b.blocks[at].terminator else {
            unreachable!("a drop")
        };
        *target = second;
    });
    assert_eq!(rules, [Rule::DropInit]);
}

/// A violation says where it is, and the report names the body.
#[test]
fn a_report_names_the_body_and_the_place() {
    let db = Database::default();
    let (program, owner) = function(&db, "calls");
    let mut body = mir(&db, owner).clone().expect("no errors");
    push(&mut body, returns(Const::Bool(true)));
    let at = body.blocks[0].statements.len() - 1;
    let found = validate(&db, program, &body, Phase::Built).expect_err("broken");
    assert_eq!(
        super::report(&body, &found),
        format!(
            "MIR of `calls` is not valid:\n  bb0[{at}]: the value assigned is a `bool`, not a `int` (OperandType)"
        )
    );
}

#[test]
fn the_scopes_are_a_tree_and_a_local_is_declared_in_one() {
    // A scope that is not there.
    let rules = broken("calls", Phase::Built, |b| {
        b.locals[1].scope = crate::ScopeId(b.scopes.len() as u32);
    });
    assert_eq!(rules, [Rule::Scopes]);
    // A scope in itself, and one in none.
    let rules = broken("calls", Phase::Built, |b| {
        b.scopes[1].parent = Some(crate::ScopeId(1));
    });
    assert_eq!(rules, [Rule::Scopes]);
    let rules = broken("calls", Phase::ForTarget, |b| {
        b.scopes[1].parent = None;
    });
    assert_eq!(rules, [Rule::Scopes]);
    // A scope that covers more than the one it is in.
    let rules = broken("defers", Phase::ForTarget, |b| {
        let last = b.scopes.len() - 1;
        b.scopes[last].span.end = b.scopes[0].span.end + 1;
    });
    assert_eq!(rules, [Rule::Scopes]);
}

/// The `bool` local the mark of `body` reads, and the block the mark is in.
fn mark(body: &Body) -> (Local, usize) {
    (body.blocks.iter().enumerate())
        .find_map(|(b, block)| {
            block.statements.iter().find_map(|s| match s {
                Statement::Assume {
                    cond: Operand::Copy(p),
                    ..
                } => Some((p.local, b)),
                _ => None,
            })
        })
        .expect("a mark")
}

#[test]
fn a_mark_reads_the_result_of_a_refinements_predicate() {
    // One that reads a constant: no call gives its condition.
    let rules = broken("calls", Phase::ForTarget, |b| {
        let s = Statement::Assume {
            cond: Operand::Const(Const::Bool(true)),
            ty: Ty::Int,
            range: TextRange::default(),
        };
        push(b, s);
    });
    assert_eq!(rules, [Rule::Mark]);
    // One whose condition something else writes too.
    let rules = broken("small", Phase::ForTarget, |b| {
        let (cond, _) = mark(b);
        let s = Statement::Assign(
            Place::local(cond),
            Rvalue::Use(Operand::Const(Const::Bool(true))),
        );
        push(b, s);
    });
    assert_eq!(rules, [Rule::Mark]);
    // One whose call is of a function that is no refinement's predicate.
    let rules = broken("small", Phase::ForTarget, |b| {
        let (cond, _) = mark(b);
        let new = (b.blocks.iter())
            .find_map(|block| match &block.terminator {
                Terminator::Call { callee, name, .. } if name == "new" => Some(callee.clone()),
                _ => None,
            })
            .expect("the call of `new`");
        let of_mark = (b.blocks.iter_mut())
            .find_map(|block| match &mut block.terminator {
                Terminator::Call { callee, dest, .. } if *dest == Place::local(cond) => {
                    Some(callee)
                }
                _ => None,
            })
            .expect("the mark's call");
        *of_mark = new;
    });
    assert!(rules.contains(&Rule::Mark), "{rules:?}");
    // One in a block its call does not return to.
    let rules = broken("small", Phase::ForTarget, |b| {
        let (_, at) = mark(b);
        let block = &mut b.blocks[at];
        let k = (block.statements.iter())
            .position(|s| matches!(s, Statement::Assume { .. }))
            .expect("the mark");
        let s = block.statements.remove(k);
        block.spans.remove(k);
        block.nodes.remove(k);
        push(b, s);
    });
    assert_eq!(rules, [Rule::Mark]);
    // An instance has none left.
    let db = Database::default();
    let (program, owner) = function(&db, "small");
    let body = mir_for(&db, owner, Target::host())
        .clone()
        .expect("no errors");
    let found = validate(&db, program, &body, Phase::Instance).expect_err("a mark is left");
    assert!(found.iter().all(|v| v.rule == Rule::Mark), "{found:?}");
}
