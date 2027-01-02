use moddil_sema::{Database, FileId, FnId, Item, Owner, Program, Src};

use super::*;

/// The MIR of every function and test in `text`, one after another.
fn dump(text: &str) -> String {
    dump_for(text, None)
}

/// [`dump`], as compiled for `target` ([`mir_for`]), or with both branches of each `if const`
/// on the target ([`mir`]) if none.
fn dump_for(text: &str, target: Option<moddil_syntax::target::Target>) -> String {
    let db = Database::default();
    let file = Program::checked(&db, text, moddil_sema::diagnostics);
    let items = moddil_sema::item_tree(&db, file);
    moddil_sema::owners(&db, file)
        .into_iter()
        .filter(|o| match o.item(&db) {
            Item::Fn(i) => items.fns[i].src == Src::File(FileId::new(0)),
            _ => true,
        })
        .flat_map(|o| {
            // Then its closures' bodies.
            let hir = &moddil_sema::body(&db, o).body;
            let mut owners = vec![o];
            for (e, x) in hir.exprs.iter() {
                if let moddil_sema::hir::ExprKind::Closure { .. } = x.kind {
                    let item = Item::closure(o.item(&db), e.into_raw().into_u32());
                    owners.push(Owner::new(&db, file, item));
                }
            }
            owners
        })
        .map(|o| {
            let body = match target {
                Some(t) => mir_for(&db, o, t),
                None => mir(&db, o),
            };
            format!("{:?}", body.as_ref().expect("no errors"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The functions [`runtime_op`]'s tables name are the prelude's: each operation is one that a
/// built-in function of the prelude stands for.
#[test]
fn each_runtime_operation_is_a_built_in_function_of_the_prelude() {
    let db = Database::default();
    let program = Program::single(&db, "t.moddil".to_string(), String::new());
    let items = moddil_sema::item_tree(&db, program);
    let found: std::collections::HashSet<RuntimeOp> = items
        .fns
        .ids()
        .filter_map(|f| runtime_op(items, f))
        .collect();
    let all = (OsOp::DECLARED.iter().map(|d| RuntimeOp::Os(d.0)))
        .chain(GpuOp::DECLARED.iter().map(|d| RuntimeOp::Gpu(d.0)))
        .chain(AllocOp::DECLARED.iter().map(|d| RuntimeOp::Alloc(d.0)))
        .chain(CatchOp::DECLARED.iter().map(|d| RuntimeOp::Catch(d.0)))
        .chain(TaskOp::DECLARED.iter().map(|d| RuntimeOp::Task(d.0)));
    let missing: Vec<RuntimeOp> = all.filter(|op| !found.contains(op)).collect();
    assert!(missing.is_empty(), "not in the prelude: {missing:?}");
}

/// A program's diagnostics leave the prelude's bodies out (`moddil_sema::reported_owners`): they
/// are the same in every program, and are checked here.
#[test]
fn the_prelude_passes_the_ownership_checks() {
    let db = Database::default();
    let program = Program::single(&db, "t.moddil".to_string(), String::new());
    let items = moddil_sema::item_tree(&db, program);
    let mut found = Vec::new();
    for owner in moddil_sema::owners(&db, program) {
        let Item::Fn(i) = owner.item(&db) else {
            continue;
        };
        let ds = borrowck(&db, owner)
            .iter()
            .chain(sized::dyn_args(&db, owner))
            .chain(linear::unconsumed(&db, owner))
            .chain(linear::generic_drops(&db, owner));
        let name = items.fns[i].name.as_str();
        found.extend(ds.map(|d| (name, d.code.as_str(), d.message.as_str())));
        // Its closures' bodies too, each against the bound it was written for.
        let hir = &moddil_sema::body(&db, owner).body;
        for (e, x) in hir.exprs.iter() {
            if let moddil_sema::hir::ExprKind::Closure { .. } = x.kind {
                let item = Item::closure(owner.item(&db), e.into_raw().into_u32());
                let closure = Owner::new(&db, program, item);
                let ds = borrowck(&db, closure);
                found.extend(
                    ds.iter()
                        .map(|d| (name, d.code.as_str(), d.message.as_str())),
                );
            }
        }
    }
    assert!(found.is_empty(), "{found:#?}");
}

/// Every body of the prelude is valid MIR ([`validate`]), as built and as compiled for this
/// machine: a program's own bodies are validated when it is checked, the prelude's here.
#[test]
fn the_prelude_s_mir_is_valid() {
    let db = Database::default();
    let program = Program::single(&db, "t.moddil".to_string(), String::new());
    let owners = moddil_sema::owners(&db, program);
    let found = validate_all(&db, &owners, moddil_syntax::target::Target::host());
    assert!(found.is_empty(), "{}", found.join("\n"));
}

/// A place in an error set viewed as a member is that member's (`(_1 as #0).0` is the field
/// of the first member), so the ownership checks see its type.
#[test]
fn a_member_of_an_error_set_is_a_place_of_its_type() {
    let db = Database::default();
    let program = checked(
        &db,
        "struct A { n: int }\nstruct B { s: bool }\nfn f() with fail(A | B) { fail(A { n: 1 }); }",
    );
    let items = moddil_sema::item_tree(&db, program);
    let set = moddil_sema::effects(&db, program)
        .fns
        .last()
        .expect("f")
        .fails
        .clone();
    assert!(matches!(set, Ty::Errors(_)), "{set:?}");
    let body = Body::new("f".to_string(), Src::File(FileId::new(0)), false, set, 0);
    let member = |v: u32| body.place_ty(items, &Place::local(Local::RETURN).downcast(v).field(0));
    assert_eq!(member(0), Ty::Int);
    assert_eq!(member(1), Ty::Bool);
}

/// An instance views an error set as the member its item's body does (`err.set.2`): the set
/// of a generic function, `F::Fails | Denied`, is in an instance `Denied` alone (a closure that
/// cannot fail, or fails with `Denied`), which is viewed as it is, or a set with its members
/// in another order, or more of them, where the view is of `Denied` wherever it is.
#[test]
fn an_instance_views_an_error_set_as_the_member_its_item_does() {
    let db = Database::default();
    let text = "#[derive(Debug)] struct Before;\n\
         #[derive(Debug)] struct Denied { who: int }\n\
         #[derive(Debug)] struct After;\n\
         fn before() with fail(Before) { fail(Before) }\n\
         fn deny() with fail(Denied) { fail(Denied { who: 1 }) }\n\
         fn after() with fail(After) { fail(After) }\n\
         fn pick<F: Fn()>(body: &F) -> int where F::Fails: Debug {\n\
             match try { (*body)()?; deny()? } { Err(Denied { who }) => who, _ => 0 }\n\
         }\n\
         test \"t\" {\n\
             let none = || {}; pick(&none);\n\
             let same = || deny()?; pick(&same);\n\
             let first = || before()?; pick(&first);\n\
             let last = || after()?; pick(&last);\n\
             let both = || { before()?; after()?; }; pick(&both);\n\
         }";
    let program = checked(&db, text);
    let items = moddil_sema::item_tree(&db, program);
    let denied = (items.adts).id_of(|a| a.name == "Denied").expect("it");
    let mono = Mono::new(&db, program, moddil_syntax::target::Target::host());
    let reached = collect(&mono, &roots(&db, program), 10_000).expect("few instances");
    // For each instance of `pick`: how many members its set has, and how many steps lead from
    // the set to the member.
    let mut seen = Vec::new();
    for (code, name) in reached.instances.iter() {
        if !name.to_string().contains("pick$") {
            continue;
        }
        let body = mono.code(code).expect("no errors");
        let statements = || body.blocks.iter().flat_map(|b| &b.statements);
        let set = statements()
            .find_map(|s| match s {
                Statement::Assign(_, Rvalue::ErrorIs(p, adt)) if *adt == denied => Some(p.clone()),
                _ => None,
            })
            .expect("the test of the member");
        // `who`, read from the member.
        let who = statements()
            .find_map(|s| match s {
                Statement::Assign(_, Rvalue::Use(Operand::Copy(q)))
                    if q.local == set.local
                        && q.projection.len() > set.projection.len()
                        && q.projection.starts_with(&set.projection) =>
                {
                    Some(q.clone())
                }
                _ => None,
            })
            .expect("the field's read");
        assert_eq!(body.place_ty(items, &who), Ty::Int, "{body:?}");
        let member = body.prefix_ty(items, &who, who.projection.len() - 1);
        assert_eq!(member.adt(), Some(denied), "{body:?}");
        seen.push((
            body.place_ty(items, &set).members().len(),
            who.projection.len() - 1 - set.projection.len(),
        ));
    }
    seen.sort();
    assert_eq!(seen, [(1, 0), (1, 0), (2, 1), (2, 1), (3, 1)]);
}

/// A member of an error set with a part moved out of it is dropped by its parts, while the
/// set holds that member: the set is not dropped whole there, which would drop the part
/// again.
#[test]
fn a_member_with_a_part_moved_out_is_dropped_by_its_parts() {
    let text = "struct Denied { why: String, by: String }\n\
         struct Late;\n\
         fn f(e: Denied | Late) -> String {\n\
             match e { Denied { why, .. } => why, _ => String::new() }\n\
         }";
    let db = Database::default();
    let program = checked(&db, text);
    let items = moddil_sema::item_tree(&db, program);
    let f = (items.fns.iter())
        .position(|f| f.name == "f" && f.src == Src::File(FileId::new(0)))
        .expect("it");
    let denied = (items.adts).id_of(|a| a.name == "Denied").expect("it");
    let mono = Mono::new(&db, program, moddil_syntax::target::Target::host());
    let code = Code::Item(Instance::new(Item::Fn(FnId::new(f)), Vec::new()));
    let body = mono.code(&code).expect("no errors");
    let e = Place::local(Local(1));
    let drops: Vec<&Place> = (body.blocks.iter())
        .filter(|b| !b.cleanup)
        .filter_map(|b| match &b.terminator {
            Terminator::Drop { place, .. } => Some(place),
            _ => None,
        })
        .collect();
    // Where the set holds a `Denied`, `by` and then `why`, which a flag says is there or not;
    // the set whole where it does not.
    let field = |k: u32| {
        let p = drops
            .iter()
            .find(|p| p.projection.last() == Some(&Projection::Field(k)))
            .unwrap_or_else(|| panic!("the drop of field {k}: {body:?}"));
        assert_eq!(p.projection.len(), 2, "{body:?}");
        assert_eq!(body.prefix_ty(items, p, 1).adt(), Some(denied));
    };
    field(0);
    field(1);
    assert!(drops.contains(&&e), "{body:?}");
    assert_eq!(drops.len(), 3, "{body:?}");
    assert_eq!(body.flags.len(), 2, "{body:?}");
    let tested = (body.blocks.iter().filter(|b| !b.cleanup))
        .flat_map(|b| &b.statements)
        .filter(
            |s| matches!(s, Statement::Assign(_, Rvalue::ErrorIs(p, a)) if *p == e && *a == denied),
        )
        .count();
    // The pattern's test, and the drop's.
    assert_eq!(tested, 2, "{body:?}");
}

/// A shared borrow of a packed struct's field borrows a copy of it, in a local made after the
/// body was built: not one of the cleanup's, which the validator would find used outside it.
#[test]
fn a_packed_field_s_copy_is_not_a_cleanup_local() {
    let mir = dump(
        "#[repr(packed)]\nstruct H { len: u16, v: u4 }\n\
         fn id(x: &u16) -> u16 { *x }\n\
         fn f(h: H) -> u16 { defer { id(&h.len); } id(&h.len) }",
    );
    assert!(mir.contains("u16; // in cleanup"), "{mir}");
    assert!(mir.contains("u16;\n"), "{mir}");
}

/// Unwinding runs what the scopes hold at the point it starts from, innermost first: a
/// `defer`, then the drops of the locals declared before it, scope by scope.
#[test]
fn unwinding_runs_the_defers_and_drops_of_the_scopes_around() {
    insta::assert_snapshot!(dump(
        "struct G { n: int }\n\
         impl Drop for G { fn drop(self) {} }\n\
         fn work(n: int) -> int { n }\n\
         fn f(a: G) -> int { let b = G { n: 1 }; { let c = G { n: 2 }; defer { work(0); } work(c.n); } work(b.n) }"
    ));
}

/// An `errdefer` runs while unwinding as it does on an error, and one that consumes a linear
/// value only while the value is there; a linear value left is abandoned.
#[test]
fn unwinding_runs_errdefers_and_abandons_linear_values() {
    insta::assert_snapshot!(dump(
        "linear struct Txn { id: int }\n\
         impl Abandon for Txn { fn abandon(self) { let Txn { id } = self; } }\n\
         impl Txn { fn commit(self) -> int { let Txn { id } = self; id } }\n\
         fn work(n: int) -> int { n }\n\
         fn f(d: int) -> int { let txn = Txn { id: 1 }; errdefer { work(0); } let x = work(d); txn.commit() + x }"
    ));
}

/// An assignment stores the new value where the old one's destructor unwinds too
/// (`expr.assign.2`), and asks what it is a part of again: unwinding finds the place whole, and the
/// struct it is a field of is dropped by its own destructor.
#[test]
fn an_assignment_s_place_is_filled_where_the_old_value_s_destructor_unwinds() {
    insta::assert_snapshot!(dump_for(
        "struct G { n: int }\n\
         impl Drop for G { fn drop(self) {} }\n\
         struct Pair { a: G, b: G }\n\
         impl Drop for Pair { fn drop(self) {} }\n\
         fn through(p: &mut G, g: G) { *p = g; }\n\
         fn field(g: G, h: G) { let mut x = Pair { a: g, b: h }; x.b = G { n: 1 }; }",
        Some(moddil_syntax::target::Target::host())
    ));
}

/// What drop elaboration makes of a body ([`mir_for`]): a drop by a flag where a path moved
/// the value away, part by part where a part was, and none where the value is always gone.
#[test]
fn drops_are_elaborated() {
    insta::assert_snapshot!(dump_for(
        "struct G { n: int }\n\
         impl Drop for G { fn drop(self) {} }\n\
         struct Pair { a: G, b: G }\n\
         fn sink(g: G) {}\n\
         fn always(g: G) { sink(g); }\n\
         fn never(g: G) -> int { g.n }\n\
         fn maybe(g: G, c: bool) { if c { sink(g); } }\n\
         fn part(p: Pair, c: bool) { if c { sink(p.a); } }\n\
         fn any<T>(x: T, c: bool) -> Option<T> { if c { Some(x) } else { None } }",
        Some(moddil_syntax::target::Target::host())
    ));
}

/// A body that takes a value out of an `Rc` and may put one of its type in an `Rc` after keeps
/// the allocation between the two (`rc.reuse.1`): its spare, which holds none as it begins and
/// is freed wherever it is left. A `to_rc()` no `Rc::try_unwrap` reaches (`fresh`), and an
/// `Rc::try_unwrap` that reaches none (`out`), stay as they are.
#[test]
fn an_rc_taken_apart_and_made_again_keeps_its_allocation() {
    let text = dump_for(
        "fn bump(rc: Rc<int>) -> Rc<int> {\n\
             match Rc::try_unwrap(rc) { Ok(n) => (n + 1).to_rc(), Err(rc) => rc }\n\
         }\n\
         fn fresh(n: int) -> Rc<int> { n.to_rc() }\n\
         fn out(rc: Rc<int>) -> int { match Rc::try_unwrap(rc) { Ok(n) => n, Err(rc) => *rc } }\n\
         fn other(rc: Rc<int>) -> Rc<bool> {\n\
             match Rc::try_unwrap(rc) { Ok(n) => (n > 0).to_rc(), Err(_) => false.to_rc() }\n\
         }",
        Some(moddil_syntax::target::Target::host()),
    );
    let of = |name: &str| {
        let from = text.find(&format!("fn {name}(")).expect("the function");
        let to = text[from + 1..]
            .find("\nfn ")
            .map_or(text.len(), |n| from + 1 + n);
        &text[from..to]
    };
    for name in ["fresh", "out", "other"] {
        assert!(!of(name).contains("__rc_"), "{}", of(name));
    }
    insta::assert_snapshot!(of("bump"));
}

/// An instance's body has no drop, and no flag, for a local whose type has nothing to drop
/// there, and names no type parameter ([`Mono::code`]).
#[test]
fn an_instance_drops_what_its_types_need() {
    let db = Database::default();
    let text = "struct G { n: int }\n\
         impl Drop for G { fn drop(self) {} }\n\
         fn any<T>(x: T, c: bool) -> Option<T> { if c { Some(x) } else { None } }\n\
         fn main() { any(1, true); any(G { n: 1 }, false); }";
    let program = Program::checked(&db, text, moddil_sema::diagnostics);
    let items = moddil_sema::item_tree(&db, program);
    let mono = Mono::new(&db, program, moddil_syntax::target::Target::host());
    let any = (items.fns.iter())
        .position(|f| f.name == "any" && f.src == Src::File(FileId::new(0)))
        .expect("it");
    let g = items.adts.id_of(|a| a.name == "G").expect("it");
    let drops = |targ: Ty| {
        let code = Code::Item(Instance::new(Item::Fn(FnId::new(any)), vec![targ.clone()]));
        let body = mono.code(&code).expect("no errors");
        assert_eq!(body.locals[1].ty, targ);
        // Kept: asked for again, it is the same body.
        assert!(std::rc::Rc::ptr_eq(
            &body,
            &mono.code(&code).expect("no errors")
        ));
        let drops = (body.blocks.iter())
            .filter(|b| matches!(b.terminator, Terminator::Drop { .. }))
            .count();
        (drops > 0, body.flags.len())
    };
    assert_eq!(drops(Ty::Int), (false, 0));
    // One for `x`, one for what `any` returns, which unwinding from the drop of `x` drops.
    assert_eq!(drops(items.adts[g].ty_with(g, Vec::new())), (true, 2));
    // The body every instance shares drops for whatever `T` is.
    let shared = mono.body(Item::Fn(FnId::new(any))).expect("no errors");
    assert_eq!(shared.flags.len(), 2);
}

/// A call of a method no impl has for the type an instance calls it for is named by the walk
/// that every program gets before a back end does, and is no copy of the value, which only a
/// borrow's or a tuple's `Clone` is.
#[test]
fn a_method_no_impl_has_is_missing() {
    let db = Database::default();
    let text = "trait Made { fn made(&self) -> Vec<int>; }\n\
         impl Made for bool { fn made(&self) -> Vec<int> { [] } }\n\
         fn of<T: Made + Clone>(t: T) -> Vec<int> { t.clone().made() }\n\
         fn main() { of(true); }";
    let program = Program::checked(&db, text, moddil_sema::diagnostics);
    let mono = Mono::new(&db, program, moddil_syntax::target::Target::host());
    let of = (mono.items().fns.iter())
        .position(|f| f.name == "of" && f.src == Src::File(FileId::new(0)))
        .expect("it");
    let missing = |t: Ty| {
        let of = Instance::new(Item::Fn(FnId::new(of)), vec![t]);
        let reached = collect(&mono, &[of], 10_000).expect("few instances");
        let of = |m: &Missing| {
            let name = &mono.items().fns[m.method].name;
            format!("{name} of {}", m.ty)
        };
        reached.missing.iter().map(of).collect::<Vec<_>>()
    };
    assert_eq!(missing(Ty::Bool), Vec::<String>::new());
    assert_eq!(missing(Ty::Int), ["made of int"]);
    assert_eq!(missing(Ty::reference(false, Ty::Int)), ["made of &int"]);
    // There is no value of `!` to call either on.
    assert_eq!(missing(Ty::Never), Vec::<String>::new());
}

/// The drop glue of the types a program drops (`Mono::code`, each reached by `collect`
/// as a `Code::Drop`): a destructor's call, the fields last first, an enum's by its variant, an
/// array's and a `Buf`'s elements in a loop and the `Buf`'s storage after, a `Box<dyn Trait>`'s
/// value through its `dyn` place. And a destructor's own instance, whose drop of `self`'s
/// fields is the drops of those that need one.
#[test]
fn drop_glue_is_a_body() {
    let db = Database::default();
    let text = "struct G { n: int }\n\
         impl Drop for G { fn drop(self) {} }\n\
         struct Pair { a: G, n: int, b: G }\n\
         impl Drop for Pair { fn drop(self) {} }\n\
         enum Either { Left(G), Neither, Right(int, Pair) }\n\
         trait Named { fn name(&self) -> int; }\n\
         impl Named for G { fn name(&self) -> int { self.n } }\n\
         fn keep(g: G) -> impl Fn() -> int { || g.n }\n\
         fn main() {\n\
         let e = Either::Left(G { n: 1 });\n\
         let t = (1, G { n: 2 });\n\
         let a = [G { n: 3 }, G { n: 4 }];\n\
         let v: Vec<G> = Vec::new();\n\
         let b: Box<dyn Named> = Box::new(G { n: 5 });\n\
         let f = keep(G { n: 6 });\n\
         let h: Sender<int> = channel::<int>(1).0;\n\
         }";
    let program = checked(&db, text);
    let mono = Mono::new(&db, program, moddil_syntax::target::Target::host());
    let items = mono.items();
    let reached = collect(&mono, &roots(&db, program), 10_000).expect("few instances");
    let mut out = String::new();
    for (code, symbol) in reached.instances.iter() {
        let body = match code {
            // The file's own types' glue, and that of the built-in ones it holds.
            Code::Drop(ty) => {
                let shown = ty.to_string();
                let own = [
                    "G",
                    "Pair",
                    "Either",
                    "(int, G)",
                    "[G; 2]",
                    "Buf<G>",
                    "Sender<int>",
                ];
                if !(own.contains(&shown.as_str())
                    || matches!(ty, Ty::Buf(t) if matches!(**t, Ty::Dyn(..)))
                    || matches!(ty, Ty::Closure(_)))
                {
                    continue;
                }
                assert!(symbol.starts_with("_M$drop."), "`{symbol}`");
                mono.code(code).expect("no errors")
            }
            Code::Rebias(_)
            | Code::Shared(_)
            | Code::AnonThunk(..)
            | Code::KeptThunk(..)
            | Code::FromC(_)
            | Code::CallOnce(_) => {
                continue;
            }
            Code::Item(i) => match i.item {
                Item::Fn(f)
                    if items.fns[f].name == "drop"
                        && items.fns[f].src == Src::File(FileId::new(0))
                        && i.targs.is_empty()
                        && matches!(items.fns[f].container,
                            moddil_sema::Container::Impl(k)
                                if items.impls[k].self_ty.to_string() == "Pair") =>
                {
                    mono.code(code).expect("no errors")
                }
                _ => continue,
            },
        };
        out.push_str(&format!("{body:?}\n"));
    }
    insta::assert_snapshot!(out);
}

/// Rebias glue is a body too: `__rebias` on each part that can own an `Rc`, which is
/// `__rc_claim` for an `Rc` and the part's glue otherwise.
#[test]
fn rebias_glue_is_a_body() {
    let db = Database::default();
    let text = "struct Plain { n: int }\n\
         struct Shared { a: Rc<int>, n: int, all: Vec<Rc<int>> }\n\
         enum Either { Left(Rc<int>), Neither, Right(int, Shared), Other(Plain) }\n\
         fn main() {\n\
         let s = Shared { a: 1.to_rc(), n: 2, all: Vec::new() };\n\
         let e = Either::Right(3, s);\n\
         let a = [4.to_rc(), 5.to_rc()];\n\
         let p = Plain { n: 6 };\n\
         let t = (p, 7.to_rc());\n\
         }";
    let program = checked(&db, text);
    let mono = Mono::new(&db, program, moddil_syntax::target::Target::host());
    let reached = collect(&mono, &roots(&db, program), 10_000).expect("few instances");
    // The types the program drops, by how they are written.
    let dropped: Vec<Ty> = reached
        .instances
        .iter()
        .filter_map(|(code, _)| match code {
            Code::Drop(ty) => Some(ty.clone()),
            _ => None,
        })
        .collect();
    let ty = |shown: &str| {
        dropped
            .iter()
            .find(|t| t.to_string() == shown)
            .unwrap_or_else(|| panic!("`{shown}` is dropped"))
    };
    assert!(matches!(mono.rebias(ty("Rc<int>")), Some(Rebias::Claim(_))));
    let mut out = String::new();
    for shown in [
        "Shared",
        "Either",
        "[Rc<int>; 2]",
        "Buf<Rc<int>>",
        "(Plain, Rc<int>)",
    ] {
        let Some(Rebias::Glue(code)) = mono.rebias(ty(shown)) else {
            panic!("`{shown}` can own an `Rc`");
        };
        let instances = {
            let mut all = Instances::default();
            all.reach(mono.items(), &code);
            all
        };
        assert!(instances.symbol(0).starts_with("_M$rebias."));
        out.push_str(&format!("{:?}\n", mono.code(&code).expect("no errors")));
    }
    insta::assert_snapshot!(out);
}

/// What a runner does for a form no call names is reached: the text of an isolated scope's
/// `Trapped`, the claim of an `Rc` a task is moved (a joined task's result), and the drop of an
/// error set that the runtime is handed for a task's error, whatever its type.
#[test]
fn what_a_runner_calls_itself_is_reached() {
    let db = Database::default();
    let text = "struct Boom { why: String }\n\
         fn boom(n: int) -> int with fail(Boom) {\n\
         if n > 0 { fail(Boom { why: \"why\".to_string() }) }\n\
         n\n\
         }\n\
         test \"t\" {\n\
         let r = try {\n\
         scope(|s| { let t = s.spawn(|| { boom(1)?; 7.to_rc() })?; *t.join()? })?\n\
         };\n\
         match r { Ok(v) => v, Err(_) => -1 }\n\
         }";
    let program = checked(&db, text);
    let mono = Mono::new(&db, program, moddil_syntax::target::Target::host());
    let reached = collect(&mono, &roots(&db, program), 10_000).expect("few instances");
    let names: Vec<&str> = reached.instances.iter().map(|(_, name)| name).collect();
    for start in ["_Mprelude.String.from_str", "_Mprelude.__rc_claim$int"] {
        assert!(names.iter().any(|n| n.starts_with(start)), "{start}");
    }
    assert!(
        reached
            .instances
            .iter()
            .any(|(code, _)| matches!(code, Code::Drop(Ty::Errors(_)))),
        "the drop of an error set"
    );
    // No allocator is installed: a `Buf`'s storage is the runtime's.
    assert!(!names.iter().any(|n| n.starts_with("_Mprelude.__heap_")));
}

/// A body with no check, no call and no loop can neither unwind nor give way; a check or a
/// call can do both, and a loop gives way where the body has safe points.
#[test]
fn a_body_says_whether_it_can_unwind_or_give_way() {
    let db = Database::default();
    let text = "struct P { x: int, y: int }\n\
         fn first(p: &P) -> int { p.x }\n\
         fn sum(p: &P) -> int { p.x + p.y }\n\
         fn calls(p: &P) -> int { sum(p) }\n\
         fn spins(n: int) -> int { let mut go = true; while go { go = false } n }\n\
         #[bounded]\n\
         fn bounded(n: int) -> int { let mut go = true; while go { go = false } n }\n\
         test \"t\" {\n\
         let p = P { x: 1, y: 2 };\n\
         first(&p) + sum(&p) + calls(&p) + spins(4) + bounded(4)\n\
         }";
    let program = checked(&db, text);
    let mono = Mono::new(&db, program, moddil_syntax::target::Target::host());
    let reached = collect(&mono, &roots(&db, program), 10_000).expect("few instances");
    let of = |name: &str| {
        let (code, _) = (reached.instances.iter())
            .find(|(_, n)| n.ends_with(name))
            .unwrap_or_else(|| panic!("{name} is reached"));
        let e = mono.effects(code);
        (e.unwinds, e.gives_way)
    };
    assert_eq!(of(".first"), (false, false));
    assert_eq!(of(".sum"), (true, true), "its sum is checked");
    assert_eq!(of(".calls"), (true, true), "a call is counted");
    assert_eq!(of(".spins"), (false, true), "a loop has a safe point");
    assert_eq!(of(".bounded"), (false, false));
}

/// A body's variables are its parameters and its bindings, each in the scope that declares
/// it; a callee put in the body's place brings none; and each local has its layout.
#[test]
fn a_body_says_its_variables_and_its_locals_layouts() {
    let db = Database::default();
    let text = "fn pick(xs: &Vec<int>, at: int) -> int {\n\
         let first = xs[at];\n\
         if first > 0 { let twice = first + first; twice } else { first }\n\
         }\n\
         test \"t\" { let v = Vec::<int>::new(); pick(&v, 0) }";
    let program = checked(&db, text);
    let mono = Mono::new(&db, program, moddil_syntax::target::Target::host());
    let reached = collect(&mono, &roots(&db, program), 10_000).expect("few instances");
    let (code, _) = (reached.instances.iter())
        .find(|(_, n)| n.ends_with(".pick"))
        .expect("pick is reached");
    let body = mono.code(code).expect("a body");
    assert!(!body.inlined.is_empty(), "the index is put in place");
    let vars: Vec<_> = body.variables().collect();
    let names: Vec<(&str, Option<usize>)> = vars.iter().map(|v| (v.name, v.param)).collect();
    assert_eq!(
        names,
        [
            ("xs", Some(0)),
            ("at", Some(1)),
            ("first", None),
            ("twice", None)
        ]
    );
    for v in &vars {
        let scope = &body.scopes[v.scope.index()];
        match v.param {
            // A parameter is the body's own scope's, declared before it begins.
            Some(_) => assert_eq!(v.scope, ScopeId::BODY),
            None => assert!(
                scope.span.start <= v.span.start && v.span.end <= scope.span.end,
                "{} is in its scope",
                v.name
            ),
        }
    }
    let (first, twice) = (vars[2].scope, vars[3].scope);
    assert!(body.scopes[twice.index()].parent.is_some());
    assert_ne!(first, twice, "the branch's block is a scope of its own");
    let items = moddil_sema::item_tree(&db, program);
    let mut layouts = moddil_layout::Layouts::new(items, moddil_layout::NATIVE_WORD);
    let table = body
        .layouts(&mut layouts)
        .expect("every local has a layout");
    assert_eq!(table.len(), body.locals.len());
    assert_eq!(table[vars[1].local.index()].size, 8);
}

/// The instances `text`'s tests reach, by name.
fn reached_names(text: &str) -> Vec<String> {
    let db = Database::default();
    let program = checked(&db, text);
    let mono = Mono::new(&db, program, moddil_syntax::target::Target::host());
    let reached = collect(&mono, &roots(&db, program), 10_000).expect("few instances");
    reached
        .instances
        .iter()
        .map(|(_, name)| name.to_string())
        .collect()
}

/// Where the program installs an allocator, the prelude's helpers a `Buf`'s storage goes
/// through are reached where a `Buf` is made, grown or freed, and each only where it is.
#[test]
fn an_allocators_helpers_are_reached_where_storage_is_used() {
    let pool = "";
    let heap = |names: &[String]| -> Vec<String> {
        let mut found: Vec<String> = names
            .iter()
            .filter_map(|n| n.strip_prefix("_Mprelude.__heap_"))
            .map(|n| n.split('$').next().unwrap_or(n).to_string())
            .collect();
        found.sort();
        found.dedup();
        found
    };
    // No storage is made under it: none of them.
    let none = format!("{pool}test \"t\" {{ let p = System; with Alloc = &p {{ 1 + 1 }} }}");
    assert_eq!(heap(&reached_names(&none)), Vec::<String>::new());
    // A `Vec` made, grown and dropped: made, grown and freed.
    let grows = format!(
        "{pool}test \"t\" {{ let p = System; with Alloc = &p {{ let mut v: Vec<int> = Vec::new(); v.push(1); v.len() }} }}"
    );
    let found = heap(&reached_names(&grows));
    assert!(found.contains(&"free".to_string()), "{found:?}");
    assert!(found.iter().any(|n| n != "free"), "{found:?}");
}

/// An error that is only raised and matched has no `Error` vtable made, so what the vtable
/// would hold is not reached for it; one kept as a `dyn Error` has.
#[test]
fn an_errors_vtable_is_reached_where_it_is_made() {
    let shown = "struct Boom { n: int }\n\
         impl Display for Boom {\n\
         fn fmt(&self, out: &mut dyn TextWrite) { out.write_str(\"boom\"); }\n\
         }\n\
         fn boom(n: int) -> int with fail(Boom) { if n > 0 { fail(Boom { n }) } n }\n";
    let display = |names: &[String]| names.iter().any(|n| n.contains("Error.suppressed$Boom"));
    let raised =
        format!("{shown}test \"t\" {{ match try {{ boom(1)? }} {{ Ok(v) => v, Err(e) => e.n }} }}");
    assert!(!display(&reached_names(&raised)), "only raised");
    let kept = format!(
        "{shown}test \"t\" {{\n\
         let r: Option<Box<dyn Error>> = match try {{ boom(1)? }} {{\n\
         Ok(_) => None,\n\
         Err(e) => {{ let kept: Box<dyn Error> = Box::new(e); Some(kept) }}\n\
         }};\n\
         r.is_some()\n\
         }}"
    );
    assert!(display(&reached_names(&kept)), "kept as a `dyn Error`");
}

/// An anonymous impl's method as a vtable calls it is a body: the method's call with the
/// arguments it was given, which raises the method's error again.
#[test]
fn an_anonymous_impls_method_through_a_vtable_is_a_body() {
    let db = Database::default();
    let text = "struct Odd;\n\
         trait Halve { fn halve(&self, n: int) -> int with fail(Odd); }\n\
         fn half(h: &dyn Halve, n: int) -> int with fail(Odd) { h.halve(n)? }\n\
         fn main() {\n\
         let by = 2;\n\
         let h = impl Halve {\n\
         fn halve(&self, n: int) -> int with fail(Odd) { if n % by != 0 { fail(Odd) } n / by }\n\
         };\n\
         let r = try { half(&h, 8)? };\n\
         }";
    let program = checked(&db, text);
    let mono = Mono::new(&db, program, moddil_syntax::target::Target::host());
    let reached = collect(&mono, &roots(&db, program), 10_000).expect("few instances");
    let (thunk, symbol) = reached
        .instances
        .iter()
        .find(|(code, _)| matches!(code, Code::AnonThunk(..)))
        .expect("the vtable's thunk is reached");
    assert!(symbol.starts_with("_M$thunk0."), "`{symbol}`");
    insta::assert_snapshot!(format!("{:?}", mono.code(thunk).expect("no errors")));
}

/// A local only ever used whole is one a back end may keep as a value with no parts in
/// memory: not one borrowed, projected into, looked into, or assigned but by a copy or a call.
#[test]
fn a_body_says_which_locals_are_only_used_whole() {
    let db = Database::default();
    let text = "fn two() -> (int, int) { (1, 2) }\n\
         fn f(a: (int, int), n: int) -> int {\n\
         let made = two();\n\
         let copied = made;\n\
         let built = (n, n);\n\
         let borrowed = a;\n\
         let r = &borrowed;\n\
         let read = copied;\n\
         read.0 + r.1 + built.0\n\
         }";
    let program = Program::checked(&db, text, moddil_sema::diagnostics);
    let items = moddil_sema::item_tree(&db, program);
    let f = (items.fns.iter())
        .position(|f| f.name == "f" && f.src == Src::File(FileId::new(0)))
        .expect("it");
    let owner = Owner::new(&db, program, Item::Fn(FnId::new(f)));
    let body = mir(&db, owner).as_ref().expect("no errors");
    let whole = body.used_whole();
    let of = |name: &str| {
        let i = body
            .locals
            .iter()
            .position(|l| l.name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("a local `{name}`"));
        whole[i]
    };
    // A call's result, and a copy of it, moved on whole.
    assert!(of("made") && of("copied"));
    // Built from its parts, borrowed, and read by a field.
    assert!(!of("built") && !of("borrowed") && !of("read"));
}

/// A `Mask` local is as wide as the `Simd`s it is compared from or blends, and so is one
/// copied from it or combined with it; one of two widths has none (`simd.mask.1`).
#[test]
fn a_body_says_how_wide_a_masks_lanes_are() {
    let db = Database::default();
    let text = "fn f(a: Simd<i32, 8>, b: Simd<f64, 8>, w: Simd<f32, 8>, given: Mask<8>) -> int {\n\
         let narrow = a.lt(Simd::splat(2));\n\
         let wide = b.gt(Simd::splat(0.0));\n\
         let copied = narrow;\n\
         let both = copied.and(!copied);\n\
         let float = w.gt(Simd::splat(0.0));\n\
         let mixed = if both.any() { a.gt(Simd::splat(0)) } else { b.lt(Simd::splat(0.0)) };\n\
         let unused: Mask<8> = Mask::splat(true);\n\
         given.blend(b, Simd::splat(1.0));\n\
         both.count() + wide.count() + float.count() + mixed.count() + unused.count()\n\
         }\n\
         test \"t\" { f(Simd::splat(1), Simd::splat(1.0), Simd::splat(1.0), Mask::splat(true)) }";
    let program = checked(&db, text);
    let items = moddil_sema::item_tree(&db, program);
    let f = (items.fns.iter())
        .position(|f| f.name == "f" && f.src == Src::File(FileId::new(0)))
        .expect("it");
    let mono = Mono::new(&db, program, moddil_syntax::target::Target::host());
    let code = Code::Item(Instance {
        item: Item::Fn(FnId::new(f)),
        targs: Vec::new(),
    });
    let body = mono.code(&code).expect("no errors");
    let lanes = mono.mask_lanes(&body, moddil_layout::NATIVE_WORD);
    let of = |name: &str| {
        let i = body
            .locals
            .iter()
            .position(|l| l.name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("a local `{name}`"));
        lanes.get(&i).copied()
    };
    assert_eq!(
        (of("narrow"), of("copied"), of("both"), of("float")),
        (Some(32), Some(32), Some(32), Some(32))
    );
    // One a `blend` reads is as wide as what it blends, an argument too.
    assert_eq!((of("wide"), of("given")), (Some(64), Some(64)));
    assert_eq!((of("mixed"), of("unused")), (None, None));
}

#[test]
fn no_mir_for_files_with_errors() {
    let db = Database::default();
    let file = Program::single(
        &db,
        "t.moddil".to_string(),
        "fn f() -> int { true }".to_string(),
    );
    assert!(mir(&db, Owner::new(&db, file, Item::Fn(FnId::new(0)))).is_none());
}

#[test]
fn arithmetic_is_checked() {
    insta::assert_snapshot!(dump(
        "fn f(a: int, b: int) -> int { -(a + b) * 2 / b % 3 << 1 >> a & 1 | 2 ^ a }"
    ));
}

#[test]
fn control_flow() {
    insta::assert_snapshot!(dump(
        "fn abs(x: int) -> int { if x < 0 { return -x; } x }\n\
         fn sign(x: int) -> int { if x < 0 { -1 } else if x == 0 { 0 } else { 1 } }\n\
         fn both(a: bool, b: bool) -> bool { a && !b || b }"
    ));
}

#[test]
fn chains_and_calls() {
    insta::assert_snapshot!(dump(
        "fn within(lo: int, x: int, hi: int) -> bool { lo <= x < hi }\n\
         fn twice(x: int) -> int { add(x, x) }\n\
         fn add(a: int, b: int) -> int { a + b }"
    ));
}

#[test]
fn locals_and_assignment() {
    insta::assert_snapshot!(dump(
        "fn f(x: int) -> int { let mut y = x; y += 1; let mut y = y * 2; y = y - 1; y }\n\
         fn g() -> int { let mut x = 1; x + { x = 5; x } }"
    ));
}

#[test]
fn tests_observe_values() {
    insta::assert_snapshot!(dump(
        "test \"t\" {\n    let x = 2;\n    x + 1; // => 3\n    x // => 2\n}"
    ));
}

/// A part of an `assert` moved to a call is moved, not copied, so it is not dropped twice, and a
/// failure does not show it.
#[test]
fn an_assert_part_moved_away_is_not_shown() {
    insta::assert_snapshot!(dump(
        "fn is(d: Vec<int>) -> bool { true }
         test \"t\" {
    let v: Vec<int> = Vec::new();
    assert(is(v));
}"
    ));
}

/// A method's receiver borrowed where it lives is shown from there, not copied.
#[test]
fn an_assert_part_borrowed_in_place_is_shown_from_there() {
    insta::assert_snapshot!(dump(
        "test \"t\" {
    let v: Vec<int> = Vec::new();
    assert(v.len() == 1);
}"
    ));
}

#[test]
fn aggregates_and_fields() {
    insta::assert_snapshot!(dump(
        "struct Point { x: int, y: int }\n\
         fn f(p: Point) -> (int, Point) { let mut q = Point { y: p.x, x: 1 }; q.y += 1; (q.x, q) }"
    ));
}

#[test]
fn matching() {
    insta::assert_snapshot!(dump(
        "enum Shape { Dot, Circle(int) }\n\
         fn f(s: Shape) -> int { match s { Shape::Circle(r @ 1..=9) if r > 2 => r, Shape::Circle(_) | Shape::Dot => 0 } }"
    ));
}

#[test]
fn loops() {
    insta::assert_snapshot!(dump(
        "fn f() -> int { let mut i = 0; while i < 3 { i += 1; } loop { if i > 5 { break i; } i += 1; } }"
    ));
}

/// The ownership and borrow codes reported for `text`, with the 1-based line each starts on.
fn ownership(text: &str) -> Vec<(String, u32)> {
    let db = Database::default();
    let file = Program::single(&db, "t.moddil".to_string(), text.to_string());
    diagnostics(&db, file)
        .iter()
        .map(|d| {
            (
                d.code.as_str().to_string(),
                moddil_syntax::line_col(text, d.range.start).0,
            )
        })
        .collect()
}

fn accepted(text: &str) {
    assert_eq!(ownership(text), vec![], "for:\n{text}");
}

fn rejected(text: &str, expected: &[(&str, u32)]) {
    let expected: Vec<(String, u32)> = expected.iter().map(|&(c, l)| (c.to_string(), l)).collect();
    assert_eq!(ownership(text), expected, "for:\n{text}");
}

const S: &str =
    "struct S { a: P, b: P }\nstruct P { x: int }\n#[derive(Copy, Clone)]\nstruct C { x: int }\n";

#[test]
fn moves_1() {
    accepted(&format!("{S}fn f(p: P) -> P {{ let q = p; q }}"));
    accepted(&format!("{S}fn f(c: C) -> (C, C) {{ let d = c; (c, d) }}"));
    accepted(&format!(
        "{S}fn f(s: S) -> P {{ let a = s.a; let b = s.b; a }}"
    ));
    accepted(&format!(
        "{S}fn f(p: P) -> P {{ let mut q = p; let r = q; q = P {{ x: 1 }}; q }}"
    ));
    accepted(&format!("{S}fn f(p: P) -> int {{ p; p.x }}"));
    rejected(
        &format!("{S}fn f(p: P) -> P {{\nlet q = p;\np\n}}"),
        &[("E0303", 7)],
    );
}

#[test]
fn moves_2() {
    rejected(
        &format!("{S}fn f(s: S) -> S {{\nlet a = s.a;\ns\n}}"),
        &[("E0303", 7)],
    );
    rejected(
        &format!("{S}fn f(b: bool, p: P) -> P {{\nif b {{ let q = p; }}\np\n}}"),
        &[("E0303", 7)],
    );
    rejected(
        &format!("{S}fn f(p: P) {{\nloop {{ let q = p; }}\n}}"),
        &[("E0303", 6)],
    );
    rejected(&format!("{S}fn f(r: &P) -> P {{\n*r\n}}"), &[("E0304", 6)]);
    rejected(&format!("{S}fn f(r: &S) -> P {{\nr.a\n}}"), &[("E0304", 6)]);
}

#[test]
fn borrows_1() {
    accepted("fn f() -> int { let mut x = 1; let r = &mut x; *r += 1; x }");
    accepted("fn f() -> int { let x = 1; let a = &x; let b = &x; *a + *b }");
    accepted(
        "fn g(r: &mut int) { *r += 1; }\nfn f() -> int { let mut x = 1; g(&mut x); g(&mut x); x }",
    );
    accepted("fn g(r: &mut int) { *r += 1; }\nfn f(r: &mut int) { g(r); g(r); *r += 1; }");
    accepted(
        "fn first(a: &int, b: &int) -> &int from a { a }\nfn f() -> int { let x = 1; let y = 2; *first(&x, &y) }",
    );
    rejected(
        "fn f() -> int {\nlet mut x = 1;\nlet r = &mut x;\nlet y = x;\n*r += 1;\ny\n}",
        &[("E0307", 4)],
    );
}

#[test]
fn borrows_2() {
    rejected(
        "fn f() {\nlet mut x = 1;\nlet r = &x;\nx = 2;\nlet y = *r;\n}",
        &[("E0306", 4)],
    );
    rejected(
        "fn f() {\nlet mut x = 1;\nlet a = &mut x;\nlet b = &mut x;\n*a += 1;\n}",
        &[("E0305", 4)],
    );
    rejected(
        "fn f() {\nlet mut x = 1;\nlet a = &x;\nlet b = &mut x;\nlet y = *a;\n}",
        &[("E0305", 4)],
    );
    rejected(
        "fn f() -> int {\nlet mut r = &0;\n{ let x = 1; r = &x; }\n*r\n}",
        &[("E0308", 3)],
    );
    // With no borrowed parameter, only static data can be returned.
    rejected("fn f() -> &int {\nlet x = 1;\n&x\n}", &[("E0308", 3)]);
    rejected("fn f(a: int) -> &int from a {\n&a\n}", &[("E0310", 1)]);
}

#[test]
fn borrows_3() {
    rejected(
        "fn f(a: &int) -> &int {\nlet x = 1;\n&x\n}",
        &[("E0308", 3)],
    );
    rejected(
        "fn f(a: &int, b: &int) -> &int from a {\nb\n}",
        &[("E0310", 2)],
    );
    rejected(
        "fn first(a: &int, b: &int) -> &int from a { a }\nfn f() -> int {\nlet mut x = 1;\nlet r = first(&x, &x);\nx = 2;\n*r\n}",
        &[("E0306", 5)],
    );
}

#[test]
fn borrows_through_type_parameters() {
    // A borrow passed for a type parameter can be the result.
    rejected(
        "fn id<T>(x: T) -> T { x }\nfn f() -> int {\nlet mut x = 1;\nlet r = id(&x);\nx = 2;\n*r\n}",
        &[("E0306", 5)],
    );
    // `from` names a parameter of a type parameter as the result's source.
    accepted(
        "fn pick<T>(a: T, b: &int) -> T from a { a }\nfn f() -> int {\nlet x = 1;\nlet mut y = 2;\nlet r = pick(&x, &y);\ny = 3;\n*r\n}",
    );
}

#[test]
fn matching_borrows() {
    accepted(
        "enum E { A(int), B }\nfn f(e: &mut E) { match e { E::A(n) => *n += 1, E::B => {} } }",
    );
    rejected(
        "fn f(n: int) -> int {\nlet mut x = n;\nmatch x { y if { x = 0; y > 0 } => y, _ => 0 }\n}",
        &[("E0306", 3)],
    );
}

#[test]
fn defer_runs_on_every_exit() {
    insta::assert_snapshot!(dump(
        "fn f(b: bool) -> int { let mut n = 0; { defer { n += 1; } if b { return n; } } n }"
    ));
}

#[test]
fn traits_and_drops() {
    insta::assert_snapshot!(dump(
        "struct G { n: int }\n\
         impl Drop for G { fn drop(self) {} }\n\
         fn eq<T: PartialEq>(a: &T, b: &T) -> bool { *a == *b }\n\
         fn first<T>(x: T, y: T) -> T { x }\n\
         fn f(g: G) -> int { let h = G { n: 1 }; let mut k = g; k = G { n: 2 }; h.n.cmp(&k.n); 0 }"
    ));
}

#[test]
fn destructors() {
    let g = "struct G { n: int }\nimpl Drop for G { fn drop(self) { let G { n } = self; } }\n";
    accepted(&format!("{g}fn f(g: G) -> int {{ g.n }}"));
    accepted(&format!("{g}fn f(g: G) {{ let h = g; drop(h); }}"));
    rejected(
        &format!(
            "{g}struct H {{ g: G }}\nimpl Drop for H {{ fn drop(self) {{}} }}\nfn f(h: H) -> G {{ h.g }}"
        ),
        &[("E0314", 5)],
    );
    rejected(
        &format!("{g}fn f() -> int {{ let r = &G {{ n: 1 }}; r.n }}"),
        &[("E0308", 3)],
    );
}

/// The type of each place function `name` of `text` borrows, as written, in the order its
/// borrows are built: with [`Body::place_ty`], and so with [`Body::prefix_ty`] for the whole
/// of it.
fn borrowed_types(text: &str, name: &str) -> Vec<String> {
    let db = Database::default();
    let file = Program::checked(&db, text, moddil_sema::diagnostics);
    let items = moddil_sema::item_tree(&db, file);
    let f = items
        .fns
        .iter()
        .position(|f| f.src == Src::File(FileId::new(0)) && f.name == name)
        .expect("the function");
    let body = mir(&db, Owner::new(&db, file, Item::Fn(FnId::new(f))));
    let body = body.as_ref().expect("no errors");
    body.blocks
        .iter()
        .flat_map(|b| &b.statements)
        .filter_map(|s| match s {
            Statement::Assign(_, Rvalue::Ref(_, place)) => Some(place),
            _ => None,
        })
        .map(|place| body.place_ty(items, place).to_string())
        .collect()
}

/// An element and a part of an array or slice have types, as fields and what borrows point to
/// do, and so do the places reached through them.
#[test]
fn a_place_through_an_element_or_a_part_has_a_type() {
    let text = "struct P { x: int, on: bool }\n\
                fn f(ps: &[P], a: [(int, P); 3]) {\n\
                let e = &ps[0];\n\
                let on = &ps[1].on;\n\
                let part = &ps[1..];\n\
                let x = &a[2].1.x;\n\
                let rest = &a[..2];\n\
                }";
    assert_eq!(
        borrowed_types(text, "f"),
        ["P", "bool", "[P]", "int", "[(int, P)]"]
    );
}

/// What a refined borrow points to is what its base points to (`refine.base.1`), and so are
/// the places reached through it.
#[test]
fn a_place_through_a_refined_borrow_has_a_type() {
    let text = "type Rising = &(&int, bool) where (*self).1;\n\
                fn f(r: Rising) {\n\
                let pair = &*r;\n\
                let on = &(*r).1;\n\
                let n = &*(*r).0;\n\
                }";
    assert_eq!(borrowed_types(text, "f"), ["(&int, bool)", "bool", "int"]);
}

/// What is read through a refined borrow holds the borrows its base holds (`refine.view.1`):
/// the `&int` read out of the pair borrows `x`, not the pair it was copied out of.
#[test]
fn borrows_through_a_refined_borrow() {
    rejected(
        "type Rising = &(&int, int) where *(*self).0 < (*self).1;\n\
         fn f() -> int {\n\
         let r: &int;\n\
         {\n\
         let x = 1;\n\
         let pair = (&x, 5);\n\
         let rising = Rising::new(&pair) ?! \"rising\";\n\
         r = (*rising).0;\n\
         }\n\
         *r\n\
         }",
        &[("E0308", 6)],
    );
}

/// A pattern whose names move out of an array's elements takes the array apart
/// (`own.move.array.1`), a linear element's included, and what it reports is at the pattern.
#[test]
fn an_array_pattern_takes_the_array_apart() {
    const TXN: &str = "linear struct Txn { id: int }\n\
                       impl Abandon for Txn { fn abandon(self) { let Txn { id } = self; } }\n";
    accepted(&format!(
        "{TXN}fn f(txns: [Txn; 2]) -> int {{\n\
         let [Txn {{ id: a }}, Txn {{ id: b }}] = txns;\n\
         a + b\n\
         }}"
    ));
    accepted(&format!(
        "{S}fn f(ps: [P; 3], first: bool) -> P {{\n\
         match ps {{ [a, ..] if first => a, [.., z] => z }}\n\
         }}"
    ));
    // The array is moved, and an element the pattern leaves is discarded.
    rejected(
        &format!("{S}fn f(ps: [P; 2]) -> [P; 2] {{\nlet [a, b] = ps;\nps\n}}"),
        &[("E0303", 7)],
    );
    rejected(
        &format!("{TXN}fn f(txns: [Txn; 2]) -> Txn {{\nlet [a, _] = txns;\na\n}}"),
        &[("E0318", 4)],
    );
    // Through a borrow the elements stay where they are.
    rejected(
        &format!("{S}fn f(ps: &[P; 2]) -> P {{\nlet [a,\nb] = *ps;\na\n}}"),
        &[("E0315", 6), ("E0315", 7)],
    );
}

/// A parameter still holding a linear value where the body ends is reported at the parameter.
#[test]
fn an_unconsumed_parameter_is_reported_where_it_is_declared() {
    let text = "linear struct Txn { id: int }\n\
                impl Abandon for Txn { fn abandon(self) { let Txn { id } = self; } }\n\
                fn f(\n\
                n: int,\n\
                txns: [Txn; 2],\n\
                ) -> int {\n\
                n\n\
                }";
    assert_eq!(ownership(text), vec![("E0318".to_string(), 5)]);
}

/// Each function a runner calls by its key is in the prelude.
#[test]
fn every_helper_is_a_function_of_the_prelude() {
    let db = Database::default();
    let program = Program::checked(&db, "fn main() {}", moddil_sema::diagnostics);
    let items = moddil_sema::item_tree(&db, program);
    for helper in Helper::ALL {
        assert!(helper.func(items).is_some(), "{}", helper.name());
    }
}

/// A body's lexical scopes are a tree, each local declared in one, where its binding is; a
/// `defer`'s block, built where its scope is left, is in the scope it is written in; and an
/// instance's body, with its drops elaborated, keeps them.
#[test]
fn a_body_has_its_scopes_and_where_each_local_is_declared() {
    let db = Database::default();
    let text = "fn f(n: int) -> int {\n\
         let a = n + 1;\n\
         defer { let d = a; }\n\
         while a < n { let b = a; if b > 2 { return b; } }\n\
         { let c = a; c }\n\
         }";
    let program = Program::checked(&db, text, moddil_sema::diagnostics);
    let items = moddil_sema::item_tree(&db, program);
    let f = (items.fns.iter())
        .position(|f| f.name == "f" && f.src == Src::File(FileId::new(0)))
        .expect("it");
    let owner = Owner::new(&db, program, Item::Fn(FnId::new(f)));
    let body = mir(&db, owner).as_ref().expect("no errors");
    let named: String = (body.scope_tree().lines())
        .filter(|l| l.contains("scope") || l.contains(": ") || l.trim() == "}")
        .map(|l| format!("{l}\n"))
        .collect();
    insta::assert_snapshot!(named);
    let mono = Mono::new(&db, program, moddil_syntax::target::Target::host());
    let code = Code::Item(Instance::new(Item::Fn(FnId::new(f)), Vec::new()));
    let instance = mono.code(&code).expect("no errors");
    assert_eq!(instance.scopes, body.scopes);
    assert!(instance.locals.len() >= body.locals.len());
    for (a, b) in instance.locals.iter().zip(&body.locals) {
        assert_eq!((a.scope, a.span), (b.scope, b.span));
    }
}

/// The locals whose address is taken are those borrowed themselves (or in part), not those
/// only reached through a borrow they hold; and a body's errors say whether it can fail.
#[test]
fn a_body_says_which_locals_have_their_address_taken() {
    let db = Database::default();
    let text = "struct P { x: int, y: int }\n\
         fn read(p: &int) -> int { *p }\n\
         fn f(a: int, p: P, q: &P, c: int) -> int { read(&a) + read(&p.y) + read(&q.x) + c }";
    let program = Program::checked(&db, text, moddil_sema::diagnostics);
    let items = moddil_sema::item_tree(&db, program);
    let f = (items.fns.iter())
        .position(|f| f.name == "f" && f.src == Src::File(FileId::new(0)))
        .expect("it");
    let owner = Owner::new(&db, program, Item::Fn(FnId::new(f)));
    let body = mir(&db, owner).as_ref().expect("no errors");
    let taken = body.address_taken();
    assert_eq!(taken.len(), body.locals.len());
    assert_eq!(taken[1..=4], [true, true, false, false]);
    assert!(!body.can_fail());
}

/// A `select` is a terminator that names its arms: each one's operation, its handle, the
/// value it sends, and where its result, its error and whether it failed go.
#[test]
fn select_is_a_terminator_with_its_arms() {
    insta::assert_snapshot!(dump_for(
        "fn picks(a: &Receiver<int>, b: Sender<int>) -> int with suspend, fail(Closed) {\n\
         select {\n\
         x = a.recv() => x.unwrap_or(0),\n\
         _ = b.send(1)? => 2,\n\
         _ = stop_requested() => 3,\n\
         }\n\
         }",
        Some(moddil_syntax::target::Target::host())
    ));
}

#[test]
fn errors() {
    insta::assert_snapshot!(dump(
        "struct E { n: int }\n\
         fn check(n: int) -> int with fail(E) { if n > 9 { fail(E { n }); } n }\n\
         fn twice(n: int) -> int with fail(E) { errdefer { assert(true); } check(n)? * 2 }\n\
         fn safe(n: int) -> int { try { check(n)? } catch { E(e) => e.n } }"
    ));
}

#[test]
fn effects() {
    insta::assert_snapshot!(dump(
        "trait Time { fn now(&self) -> int; }\n\
         struct Clock { t: int }\n\
         impl Time for Clock { fn now(&self) -> int { self.t } }\n\
         fn uses(n: int) -> int with time: Time { time.now() + n }\n\
         fn passes() -> int { uses(1) }\n\
         fn installs(c: Clock) -> int { with Time = c { passes() } }\n\
         fn coerces(c: &Clock) -> int { let t: &dyn Time = c; t.now() }"
    ));
}

#[test]
fn closures() {
    insta::assert_snapshot!(dump(
        "fn each(f: impl FnMut(int)) { f(1); }\n\
         fn g() -> int { let mut n = 0; each(|x| n += x); n }"
    ));
}

#[test]
fn comparing_slices_passes_the_borrows_as_they_are() {
    let mir = dump("fn f(x: &[int], y: &[int]) -> bool { x == y }");
    assert!(mir.contains("let _3: &[int];"), "{mir}");
    assert!(mir.contains("let _4: &[int];"), "{mir}");
    assert!(!mir.contains("&&[int]"), "{mir}");
}

#[test]
fn a_caught_error_is_matched_as_its_member() {
    let mir = dump(
        "struct Missing { k: int }  struct Other;
        fn f(x: int) -> int with fail(Missing | Other) { if x == 0 { fail(Missing { k: 3 }) } x }
        fn main() -> int { try { f(0)? } catch { Missing { k } => k, Other => 9 } }",
    );
    assert!(mir.contains("as #0).0"), "{mir}");
}

#[test]
fn a_padded_hole_written_into_a_sink_makes_no_string() {
    // `fmt"…"` into a sink (`text.write.2`): its padded hole is counted, then written, onto
    // the sink, with no `String` of its own.
    let mir = dump(
        "fn f(out: &mut dyn TextWrite, n: int, s: &str) { \
         out.write_fmt(fmt\"[{n:>8}|{s:.2}|{n:+05}]\"); }",
    );
    assert!(mir.contains("measure_new"), "{mir}");
    assert!(mir.contains("padded_start"), "{mir}");
    assert!(!mir.contains("String::new"), "{mir}");
    assert!(!mir.contains("push_padded"), "{mir}");
}

/// `mir_for` decides every `if const` on the target, wherever it is (a tail, a `let`, an `else
/// if`, nested, in a loop, a closure, a call's argument, without `else`): no `Const::Target` is
/// left for a backend, whose arms for one are never reached (`comptime.target.1`).
#[test]
fn every_if_const_on_the_target_is_decided() {
    let text = "fn id(x: int) -> int { x }
                fn f(a: bool) -> int {
                    let w = if const target.arch == Arch::Wasm32 { 4 } else { 8 };
                    let mut n = 0;
                    if const target.os != Os::Browser { n = 1; }
                    let k = if a { 1 } else if const target.os == Os::Linux || target.os == Os::Macos { 2 } else { 3 };
                    let c = |y: int| if const !(target.arch == Arch::Wasm32) { y } else { -y };
                    let mut i = 0;
                    while i < 2 { if const true && target.arch == Arch::Aarch64 { n += 1; } i += 1; }
                    id(if const target.os == Os::Windows { if const target.arch == Arch::X86_64 { 5 } else { 6 } } else { 7 }) + w + n + k + c(1)
                }
                test \"t\" { if const false { f(true); } else { f(false); } }
";
    // Undecided, every condition is there, so both branches are checked.
    assert!(dump_for(text, None).contains("const target"));
    for t in [
        moddil_syntax::target::Target::WASM,
        moddil_syntax::target::Target::host(),
        moddil_syntax::target::Target {
            os: moddil_syntax::target::Os::Windows,
            arch: moddil_syntax::target::Arch::X86_64,
            debug: true,
        },
    ] {
        let decided = dump_for(text, Some(t));
        assert!(
            !decided.contains("const target"),
            "{t:?}:
{decided}"
        );
    }
}

/// Every built-in function of the prelude and of `core` is one of [`Intrinsic`], and no two
/// are the same one, but a method each number type has.
#[test]
fn each_built_in_function_is_an_intrinsic() {
    let db = Database::default();
    let program = Program::single(&db, "t.moddil".to_string(), String::new());
    let items = moddil_sema::item_tree(&db, program);
    let mut seen = std::collections::HashMap::new();
    for (f, sig) in items.fns.iter().enumerate() {
        if !sig.is_intrinsic() {
            assert_eq!(intrinsic(items, FnId::new(f)), None, "`{}`", sig.name);
            continue;
        }
        let found = intrinsic(items, FnId::new(f))
            .unwrap_or_else(|| panic!("`{}` is no intrinsic", sig.name));
        assert_eq!(found.name(), sig.name);
        let per_type = matches!(found, Intrinsic::Convert(_));
        if let Some(other) = seen.insert(found, f)
            && !per_type
        {
            panic!("{found:?} is both function {other} and {f}");
        }
    }
}

/// The instances a program reaches (`collect`) are those its calls, closures, `dyn` values and
/// drops run, each generic function once for each type it is used with; a trait's impl counts
/// only for a type the program calls it on, makes a `dyn` of or drops. They come in the same
/// order in every build, each under a symbol name of its own.
#[test]
fn the_instances_a_program_reaches_have_an_order_and_names_of_their_own() {
    let text = "trait Shape { fn area(&self) -> int; }\n\
         struct Square { side: int }\n\
         struct Circle { r: int }\n\
         struct Unused { n: int }\n\
         impl Shape for Square { fn area(&self) -> int { self.side * self.side } }\n\
         impl Shape for Circle { fn area(&self) -> int { 3 * self.r * self.r } }\n\
         impl Shape for Unused { fn area(&self) -> int { self.n } }\n\
         struct Guard { n: int }\n\
         impl Drop for Guard { fn drop(self) { assert(self.n > 0); } }\n\
         fn id<T>(x: T) -> T { x }\n\
         fn area_of(s: &dyn Shape) -> int { s.area() }\n\
         fn never_called() -> int { 7 }\n\
         fn main() {\n\
         let g = Guard { n: id(1) };\n\
         let ok = id(true);\n\
         let add = |a: int| a + g.n;\n\
         let sq = Square { side: add(2) };\n\
         let c = Circle { r: 1 };\n\
         assert(ok && area_of(&sq) + c.area() > 0);\n\
         }";
    let names = || {
        let db = Database::default();
        let program = checked(&db, text);
        let mono = Mono::new(&db, program, moddil_syntax::target::Target::host());
        let reached = collect(&mono, &roots(&db, program), 10_000).expect("few instances");
        assert!(reached.foreign.is_empty());
        let items = mono.items();
        let shown: Vec<(String, String)> = reached
            .instances
            .items()
            .map(|(i, symbol)| {
                let name = match i.item {
                    Item::Fn(f) => {
                        let sig = &items.fns[f];
                        match sig.container {
                            moddil_sema::Container::Impl(imp) => {
                                format!("{}::{}", items.impls[imp].self_ty, sig.name)
                            }
                            _ => sig.name.clone(),
                        }
                    }
                    Item::Test(_) => "test".to_string(),
                    Item::Closure(..) => "closure".to_string(),
                };
                let args: Vec<String> = i.targs.iter().map(ToString::to_string).collect();
                (format!("{name}<{}>", args.join(", ")), symbol.to_string())
            })
            .collect();
        let glue: Vec<(String, String)> = reached
            .instances
            .iter()
            .filter_map(|(code, symbol)| match code {
                Code::Drop(ty) => Some((ty.to_string(), symbol.to_string())),
                Code::Item(_)
                | Code::Rebias(_)
                | Code::Shared(_)
                | Code::AnonThunk(..)
                | Code::KeptThunk(..)
                | Code::FromC(_)
                | Code::CallOnce(_) => None,
            })
            .collect();
        (shown, glue)
    };
    let (shown, glue) = names();
    let has = |n: &str| shown.iter().any(|(name, _)| name == n);
    assert_eq!(shown[0].0, "main<>");
    for n in [
        "id<int>",
        "id<bool>",
        "closure<>",
        "area_of<>",
        "Square::area<>",
        "Circle::area<>",
        "Guard::drop<>",
    ] {
        assert!(has(n), "`{n}` is not among {shown:?}");
    }
    for n in ["Unused::area<>", "never_called<>"] {
        assert!(!has(n), "`{n}` is among {shown:?}");
    }
    let guard = glue.iter().find(|(ty, _)| ty == "Guard");
    assert!(
        guard.is_some_and(|(_, symbol)| symbol.starts_with("_M$drop.Guard$")),
        "{glue:?}"
    );
    // Each name is one a linker takes, and no two are the same.
    let mut symbols = std::collections::HashSet::new();
    for (name, symbol) in shown.iter().chain(&glue) {
        assert!(
            symbol.starts_with("_M")
                && symbol
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_.$".contains(c)),
            "`{symbol}`"
        );
        assert!(symbols.insert(symbol), "`{symbol}` twice, for `{name}`");
    }
    let id_int = &shown.iter().find(|(n, _)| n == "id<int>").expect("there").1;
    assert!(id_int.contains(".id$int$"), "`{id_int}`");
    // Another build gives the same instances, in the same order, under the same names.
    assert_eq!(names(), (shown, glue));
}

/// What `show` writes of each instance of a function that `text`'s `main` reaches.
fn each_instance(
    text: &str,
    show: impl Fn(&Mono<'_>, &moddil_sema::FnSig, &Code, &Instance, &mut String),
) -> String {
    let db = Database::default();
    let program = checked(&db, text);
    let mono = Mono::new(&db, program, moddil_syntax::target::Target::host());
    let reached = collect(&mono, &roots(&db, program), 10_000).expect("few instances");
    let mut out = String::new();
    for (code, _) in reached.instances.iter() {
        if let Code::Item(i) = code
            && let Item::Fn(f) = i.item
        {
            show(&mono, &mono.items().fns[f], code, i, &mut out);
        }
    }
    out
}

/// The bodies of the instances `text`'s `main` reaches that are the file's own functions,
/// as a back end lowers them ([`Mono::code`]), and those of the prelude's functions `also`
/// names.
fn instances(text: &str, also: &[&str]) -> String {
    each_instance(text, |mono, sig, code, _, out| {
        if sig.name == "main"
            || !(sig.src == Src::File(FileId::new(0)) || also.contains(&sig.name.as_str()))
        {
            return;
        }
        out.push_str(&format!("{:?}\n", mono.code(code).expect("no errors")));
    })
}

/// The checks left in the instances `text`'s `main` reaches that are the file's own
/// functions, after those their conditions prove are removed (`crate::proven`): under each
/// function's name, each `Assert` with its class and what it checks in the source.
fn checks_left(text: &str) -> String {
    each_instance(text, |mono, sig, code, _, out| {
        if sig.name == "main" || sig.src != Src::File(FileId::new(0)) {
            return;
        }
        let body = mono.code(code).expect("no errors");
        out.push_str(&format!("{}:\n", sig.name));
        for block in &body.blocks {
            for s in &block.statements {
                if let Statement::Assert { trap, range, .. } = s {
                    let source = &text[range.start as usize..range.end as usize];
                    let cleanup = if block.cleanup { " (cleanup)" } else { "" };
                    out.push_str(&format!("    {trap}: `{source}`{cleanup}\n"));
                }
            }
        }
    })
}

/// A loop whose condition compares its counter with a slice's length has no check left on
/// the index or on the counter's step: the whole body, as a back end lowers it.
#[test]
fn a_loop_below_a_length_has_no_checks() {
    insta::assert_snapshot!(instances(
        "fn sum(xs: &[int]) -> int {\n\
         let mut sum = 0;\n\
         let mut i = 0;\n\
         while i < xs.len() { sum = sum +% xs[i]; i += 1; }\n\
         sum\n\
         }\n\
         fn main() { sum(&[1, 2, 3]); }",
        &[],
    ));
}

/// The checks a body's own conditions prove are removed from its instance
/// (`specs/performance.md`: Checks and their elision): each function here keeps only the
/// checks listed under it.
#[test]
fn checks_a_condition_proves_are_removed() {
    insta::assert_snapshot!(checks_left(
        "fn for_range(xs: &[int]) -> int {\n\
         let mut sum = 0;\n\
         for i in 0..xs.len() { sum = sum +% xs[i]; }\n\
         sum\n\
         }\n\
         fn array(a: [int; 4]) -> int {\n\
         let mut sum = 0;\n\
         let mut k = 0;\n\
         while k < 4 { sum = sum +% a[k]; k += 1; }\n\
         sum\n\
         }\n\
         fn neighbours(src: &[int], dst: &mut [int])\n\
         requires src.len() == dst.len()\n\
         {\n\
         let mut i = 1;\n\
         while i + 1 < src.len() { dst[i] = src[i - 1] +% src[i + 1]; i += 1; }\n\
         }\n\
         fn blocks(data: &[u8]) -> int {\n\
         let mut n = 0;\n\
         let mut pos = 0;\n\
         while pos + 32 <= data.len() { n = n +% data[pos..pos + 32].len(); pos += 32; }\n\
         while pos < data.len() { n = n +% data[pos..].len(); pos += 1; }\n\
         n\n\
         }\n\
         fn compared(xs: &[int], i: int) -> int {\n\
         if 0 <= i && i < xs.len() { xs[i] +% xs[i] } else { 0 }\n\
         }\n\
         fn twice(xs: &[int], i: int) -> int {\n\
         xs[i] +% xs[i]\n\
         }\n\
         fn part(xs: &[int], a: int, b: int) -> int {\n\
         let s = &xs[a..b];\n\
         let t = &xs[a..b];\n\
         let u = &xs[2..6];\n\
         s.len() +% t.len() +% u[3]\n\
         }\n\
         fn divided(n: int, d: int) -> int {\n\
         if d > 0 { n / d + n % d } else { 0 }\n\
         }\n\
         fn not_zero(n: int, d: int) -> int {\n\
         if d != 0 { n % d } else { 0 }\n\
         }\n\
         fn stepped(i: int, n: int) -> int {\n\
         if 0 < i && i < n { (i + 1) * 2 - (i - 1) } else { 0 }\n\
         }\n\
         fn asserted(xs: &[int], ys: &[int]) -> int {\n\
         assert(xs.len() == ys.len());\n\
         let mut sum = 0;\n\
         let mut i = 0;\n\
         while i < xs.len() { sum = sum +% xs[i] *% ys[i]; i += 1; }\n\
         sum\n\
         }\n\
         fn by_next(xs: &[int]) -> int {\n\
         let mut r = 0..xs.len();\n\
         let mut sum = 0;\n\
         loop { match r.next() { Some(i) => sum = sum +% xs[i], None => break } }\n\
         sum\n\
         }\n\
         fn either(xs: &[int], i: int) -> int {\n\
         if i < 0 || i >= xs.len() { return 0; }\n\
         xs[i]\n\
         }\n\
         fn main() {\n\
         let mut a = [1, 2, 3, 4, 5, 6, 7, 8];\n\
         let b = [1, 2, 3, 4, 5, 6, 7, 8];\n\
         for_range(&a[..]);\n\
         array([1, 2, 3, 4]);\n\
         neighbours(&b[..], &mut a[..]);\n\
         let d: [u8; 2] = [1, 2];\n\
         blocks(&d[..]);\n\
         compared(&a[..], 1);\n\
         twice(&a[..], 1);\n\
         part(&a[..], 1, 2);\n\
         divided(7, 2);\n\
         not_zero(7, 2);\n\
         stepped(1, 2);\n\
         asserted(&a[..], &b[..]);\n\
         by_next(&a[..]);\n\
         either(&a[..], 1);\n\
         }",
    ));
}

/// A sized integer's arithmetic is checked against its own type's bounds, and a condition
/// proves it as it does an `int`'s; a conversion gives the number it was given, where that
/// is one of the type it names. Each function keeps only the checks listed under it: those
/// where nothing bounds the operand, the type is wider than the pass holds, or a conversion
/// gave another number.
#[test]
fn checks_of_sized_integers_are_proven_by_their_types_bounds() {
    insta::assert_snapshot!(checks_left(
        "fn narrow(a: u8, b: u8) -> u8 {\n\
         if a < b { a + 1 } else { 0 }\n\
         }\n\
         fn down(x: u16) -> u16 {\n\
         if x > 0 { x - 1 } else { 0 }\n\
         }\n\
         fn big(x: u64) -> u64 {\n\
         if x < 18000000000000000000 { x + 1 } else { x }\n\
         }\n\
         fn signed(x: i8) -> i8 {\n\
         if x > -100 { x - 28 } else { x }\n\
         }\n\
         fn product(x: u32, y: u32) -> u32 {\n\
         if x < 1000 && y < 1000 { x * y } else { 0 }\n\
         }\n\
         fn quotient(x: u32, y: u32) -> u32 {\n\
         if y != 0 { x / y } else { 0 }\n\
         }\n\
         fn remainder(x: u32, b: u8) -> u32 {\n\
         let wide: u32 = b;\n\
         x % 1000 + wide\n\
         }\n\
         fn counted(n: u8) -> u8 {\n\
         let mut i: u8 = 0;\n\
         let mut last: u8 = 0;\n\
         while i < n { last = i; i += 1; }\n\
         last\n\
         }\n\
         fn pointer_sized(a: usize, b: usize) -> usize {\n\
         if a < b { a + 1 } else { 0 }\n\
         }\n\
         fn converted(b: u8) -> u16 {\n\
         let n = b.to::<u16>() ?! \"\";\n\
         n + 1\n\
         }\n\
         fn converted_down(n: int, xs: &[int; 300]) -> int {\n\
         let i = n.to::<u8>() ?! \"\";\n\
         xs[n]\n\
         }\n\
         fn low_bits_of_less(b: u8) -> u16 {\n\
         let n = b.truncate::<u16>();\n\
         n + 1\n\
         }\n\
         fn clamped(n: int) -> i32 {\n\
         if n < 5 { return 0; }\n\
         let s = n.saturate::<i32>();\n\
         s - 5\n\
         }\n\
         fn unbounded(x: u8) -> u8 {\n\
         x + 1\n\
         }\n\
         fn past_the_type(x: u8) -> u8 {\n\
         if x < 250 { x + 7 } else { 0 }\n\
         }\n\
         fn below_zero(x: u16) -> u16 {\n\
         x - 1\n\
         }\n\
         fn least_by_minus_one(x: i32, y: i32) -> i32 {\n\
         if y != 0 { x / y } else { 0 }\n\
         }\n\
         fn wide(a: u128, b: u128) -> u128 {\n\
         if a < b { a + 1 } else { 0 }\n\
         }\n\
         fn low_bits(n: int) -> u8 {\n\
         let b = n.truncate::<u8>();\n\
         b + 1\n\
         }\n\
         fn converted_to_more(n: int) -> u8 {\n\
         let b = n.to::<u8>() ?! \"\";\n\
         b + 1\n\
         }\n\
         fn main() {\n\
         narrow(1, 2);\n\
         down(1);\n\
         big(1);\n\
         signed(1);\n\
         product(1, 2);\n\
         quotient(1, 2);\n\
         remainder(1, 2);\n\
         counted(3);\n\
         unbounded(1);\n\
         past_the_type(1);\n\
         below_zero(1);\n\
         least_by_minus_one(1, 2);\n\
         pointer_sized(1, 2);\n\
         converted(1);\n\
         converted_down(1, &[0; 300]);\n\
         low_bits_of_less(1);\n\
         clamped(7);\n\
         wide(1, 2);\n\
         low_bits(1);\n\
         converted_to_more(1);\n\
         }",
    ));
}

/// A check stays where the facts do not reach it: each function here is a near miss, and
/// keeps the check a condition does not prove.
#[test]
fn checks_no_condition_proves_are_kept() {
    insta::assert_snapshot!(checks_left(
        "fn bump(i: &mut int) { *i = *i -% 9; }\n\
         fn seen(x: int) {}\n\
         fn may_be_negative(xs: &[int], i: int) -> int {\n\
         if i < xs.len() { xs[i] } else { 0 }\n\
         }\n\
         fn one_past(xs: &[int]) -> int {\n\
         let mut sum = 0;\n\
         let mut i = 0;\n\
         while i <= xs.len() { sum = sum +% xs[i]; i += 1; }\n\
         sum\n\
         }\n\
         fn another_type(a: u128, b: u128) -> u128 {\n\
         if a < b { a + 1 } else { 0 }\n\
         }\n\
         fn wrapped(xs: &[int], i: int) -> int {\n\
         let j = i +% 1;\n\
         if 0 <= i && i < xs.len() { xs[j -% 1] } else { 0 }\n\
         }\n\
         fn another_slice(xs: &[int], i: int) -> int {\n\
         let mut s = xs;\n\
         let n = s.len();\n\
         s = &s[1..];\n\
         if 0 <= i && i < n { s[i] } else { 0 }\n\
         }\n\
         fn written_through(xs: &[int], i: &mut int, j: &mut int) -> int {\n\
         if 0 <= *i && *i < xs.len() { *j = 100; xs[*i] } else { 0 }\n\
         }\n\
         fn called_between(xs: &[int]) -> int {\n\
         let mut i = 0;\n\
         let mut sum = 0;\n\
         while i < xs.len() { bump(&mut i); sum = sum +% xs[i]; i += 10; }\n\
         sum\n\
         }\n\
         fn on_one_path(xs: &[int], i: int, sure: bool) -> int {\n\
         if sure { if i < 0 || i >= xs.len() { return 0; } }\n\
         xs[i]\n\
         }\n\
         fn changed_in_the_body(xs: &[int]) -> int {\n\
         let mut sum = 0;\n\
         let mut i = 0;\n\
         while i < xs.len() { i += 3; sum = sum +% xs[i]; i -= 2; }\n\
         sum\n\
         }\n\
         fn while_unwinding(xs: &[int]) {\n\
         let mut i = 0;\n\
         while i < xs.len() { { defer { seen(xs[i]); } seen(i); } i += 1; }\n\
         }\n\
         fn by_another(n: int, d: int, e: int) -> int {\n\
         if e != 0 { n / d } else { 0 }\n\
         }\n\
         fn least_by_minus_one(n: int, d: int) -> int {\n\
         if d != 0 { n / d } else { 0 }\n\
         }\n\
         fn to_the_last(i: int, n: int) -> int {\n\
         if i <= n { i + 1 } else { 0 }\n\
         }\n\
         fn longer_range(xs: &[int]) -> int {\n\
         let mut sum = 0;\n\
         for i in 0..xs.len() + 1 { sum = sum +% xs[i]; }\n\
         for i in -1..xs.len() { sum = sum +% xs[i]; }\n\
         sum\n\
         }\n\
         fn a_range_borrowed(xs: &[int]) -> int {\n\
         let mut r = 0..xs.len();\n\
         let mut sum = 0;\n\
         let p = &mut r;\n\
         loop { match p.next() { Some(i) => sum = sum +% xs[i], None => break } }\n\
         sum\n\
         }\n\
         fn main() {\n\
         let a = [1, 2, 3, 4];\n\
         let (mut i, mut j) = (0, 0);\n\
         may_be_negative(&a[..], 1);\n\
         one_past(&a[..]);\n\
         let (x, y): (u128, u128) = (1, 2);\n\
         another_type(x, y);\n\
         wrapped(&a[..], 1);\n\
         another_slice(&a[..], 1);\n\
         written_through(&a[..], &mut i, &mut j);\n\
         called_between(&a[..]);\n\
         on_one_path(&a[..], 1, true);\n\
         changed_in_the_body(&a[..]);\n\
         while_unwinding(&a[..]);\n\
         by_another(1, 2, 3);\n\
         least_by_minus_one(1, 2);\n\
         to_the_last(1, 2);\n\
         longer_range(&a[..]);\n\
         a_range_borrowed(&a[..]);\n\
         }",
    ));
}

/// What the pass takes `Range`'s `next` to do (`crate::proven`: `Known::RangeNext`) is what
/// the prelude's does: `Some(start)` and one more in `start` while `start < end`, and `None`.
#[test]
fn a_ranges_next_is_as_the_pass_knows_it() {
    insta::assert_snapshot!(instances(
        "fn main() { for i in 0..3 {} }",
        &["next", "into_iter"],
    ));
}

/// A small body of the prelude stands in the place of its call (`crate::inline`): the
/// blocks of `Vec`'s `len` and `index` are the loop's own, each call still counted where it
/// begins and returns, and the borrow of the `Vec` made for `index` alone is not made. The
/// index's check, under the comparison with `len`, is gone with the counter's.
#[test]
fn a_small_body_is_put_into_its_caller() {
    insta::assert_snapshot!(instances(
        "fn sum(v: &Vec<int>) -> int {\n\
         let mut sum = 0;\n\
         let mut i = 0;\n\
         while i < v.len() { sum = sum +% v[i]; i += 1; }\n\
         sum\n\
         }\n\
         fn main() { let v: Vec<int> = [1, 2, 3]; sum(&v); }",
        &[],
    ));
}

/// A slice's iterator in a local that only its `next` borrows is a local whose address is
/// not taken, once `next` is put in: its position starts at 0 and only grows, so its check
/// is gone.
#[test]
fn an_iterator_put_into_its_loop_has_no_checks() {
    insta::assert_snapshot!(instances(
        "fn each(xs: &[int]) -> int {\n\
         let mut sum = 0;\n\
         for x in xs { sum = sum +% *x; }\n\
         sum\n\
         }\n\
         fn main() { each(&[1, 2, 3]); }",
        &[],
    ));
}

/// The checks of a small body put into its caller that the caller's conditions prove are
/// removed: each function here keeps only the checks listed under it.
#[test]
fn checks_of_calls_put_in_are_removed() {
    insta::assert_snapshot!(checks_left(
        "struct Pair { a: int, b: (u8, bool) }\n\
         fn below_len(v: &Vec<int>) -> int {\n\
         let mut sum = 0;\n\
         let mut i = 0;\n\
         while i < v.len() { sum = sum +% v[i]; i += 1; }\n\
         sum\n\
         }\n\
         fn for_range(v: &Vec<int>) -> int {\n\
         let mut sum = 0;\n\
         for i in 0..v.len() { sum = sum +% v[i]; }\n\
         sum\n\
         }\n\
         fn written(v: &mut Vec<int>) {\n\
         let mut i = 0;\n\
         while i < v.len() { v[i] = v[i] *% 2; i += 1; }\n\
         }\n\
         fn written_whole(v: &mut Vec<Pair>) {\n\
         let mut i = 0;\n\
         while i < v.len() { v[i] = Pair { a: 1, b: (2, true) }; i += 1; }\n\
         }\n\
         fn own() -> int {\n\
         let v: Vec<int> = [1, 2, 3];\n\
         let mut sum = 0;\n\
         let mut i = 0;\n\
         while i < v.len() { sum = sum +% v[i]; i += 1; }\n\
         sum\n\
         }\n\
         fn compared(v: &Vec<int>, i: int) -> int {\n\
         if 0 <= i && i < v.len() { v[i] } else { 0 }\n\
         }\n\
         fn iterated(xs: &[int]) -> int {\n\
         let mut sum = 0;\n\
         for x in xs { sum = sum +% *x; }\n\
         sum\n\
         }\n\
         fn iterated_mut(xs: &mut [int]) {\n\
         for x in xs { *x = *x *% 2; }\n\
         }\n\
         fn by_next(xs: &[int]) -> int {\n\
         let mut it = xs.iter();\n\
         let mut sum = 0;\n\
         loop { match it.next() { Some(x) => sum = sum +% *x, None => break } }\n\
         sum\n\
         }\n\
         fn main() {\n\
         let mut v: Vec<int> = [1, 2, 3];\n\
         below_len(&v);\n\
         for_range(&v);\n\
         written(&mut v);\n\
         let mut pairs: Vec<Pair> = [Pair { a: 0, b: (0, false) }];\n\
         written_whole(&mut pairs);\n\
         own();\n\
         compared(&v, 1);\n\
         iterated(v.as_slice());\n\
         iterated_mut(v.as_mut_slice());\n\
         by_next(v.as_slice());\n\
         }",
    ));
}

/// A check of a call put in stays where the caller's facts do not reach it: each function
/// here is a near miss, and keeps the check under its name (shown as the call it is of).
#[test]
fn checks_of_calls_put_in_that_nothing_proves_are_kept() {
    insta::assert_snapshot!(checks_left(
        "fn seen(x: int) {}\n\
         fn one_past(v: &Vec<int>) -> int {\n\
         let mut sum = 0;\n\
         let mut i = 0;\n\
         while i <= v.len() { sum = sum +% v[i]; i += 1; }\n\
         sum\n\
         }\n\
         fn may_be_negative(v: &Vec<int>, i: int) -> int {\n\
         if i < v.len() { v[i] } else { 0 }\n\
         }\n\
         fn another(v: &Vec<int>, w: &Vec<int>) -> int {\n\
         let mut sum = 0;\n\
         let mut i = 0;\n\
         while i < v.len() { sum = sum +% w[i]; i += 1; }\n\
         sum\n\
         }\n\
         fn popped(v: &mut Vec<int>) -> int {\n\
         let mut sum = 0;\n\
         let mut i = 0;\n\
         while i < v.len() { v.pop(); sum = sum +% v[i]; i += 1; }\n\
         sum\n\
         }\n\
         fn own_popped() -> int {\n\
         let mut v: Vec<int> = [1, 2, 3];\n\
         let n = v.len();\n\
         v.pop();\n\
         if n > 0 { v[n - 1] } else { 0 }\n\
         }\n\
         fn called_between(v: &Vec<int>) -> int {\n\
         let mut sum = 0;\n\
         let mut i = 0;\n\
         let n = v.len();\n\
         while i < n { seen(i); sum = sum +% v[i]; i += 1; }\n\
         sum\n\
         }\n\
         fn replaced(a: &Vec<int>, b: &Vec<int>) -> int {\n\
         let mut v = a;\n\
         let n = v.len();\n\
         v = b;\n\
         if n > 0 { v[n - 1] } else { 0 }\n\
         }\n\
         fn longer_range(v: &Vec<int>) -> int {\n\
         let mut sum = 0;\n\
         for i in 0..v.len() + 1 { sum = sum +% v[i]; }\n\
         sum\n\
         }\n\
         fn a_borrow_written(xs: &[int], held: &mut (&[int], int)) -> int {\n\
         let mut sum = 0;\n\
         let mut i = 0;\n\
         while i < held.0.len() { *held = (xs, 0); sum = sum +% held.0[i]; i += 1; }\n\
         sum\n\
         }\n\
         fn main() {\n\
         let a = [1, 2, 3];\n\
         let mut held = (&a[..], 0);\n\
         a_borrow_written(&a[..1], &mut held);\n\
         let mut v: Vec<int> = [1, 2, 3];\n\
         let w: Vec<int> = [1, 2, 3];\n\
         one_past(&v);\n\
         may_be_negative(&v, 1);\n\
         another(&v, &w);\n\
         popped(&mut v);\n\
         own_popped();\n\
         called_between(&v);\n\
         replaced(&v, &w);\n\
         longer_range(&v);\n\
         }",
    ));
}

/// Which calls are put in is a rule on the callee's body (`crate::inline`): the program's
/// own function stays a call, as one that can fail does; a small `#[track_caller]` function,
/// whose traps are its caller's, is put in, and one that calls itself is put in once, the
/// call of itself in it left a call.
#[test]
fn only_small_tracked_bodies_are_put_in() {
    insta::assert_snapshot!(instances(
        "struct Missing;\n\
         fn own(x: int) -> int { x +% 1 }\n\
         #[track_caller]\n\
         fn tracked(x: int) -> int { x +% 2 }\n\
         #[track_caller]\n\
         fn again(x: int) -> int { if x > 0 { again(x -% 1) } else { 0 } }\n\
         #[track_caller]\n\
         fn failing(x: int) -> int with fail(Missing) { if x > 0 { x } else { fail(Missing) } }\n\
         fn caller(x: int) -> int {\n\
         own(x) +% tracked(x) +% again(x) +% (failing(x) ?! \"it is there\")\n\
         }\n\
         fn main() { caller(1); }",
        &[],
    ));
}

/// The checks of `text`'s functions that cannot pass (`crate::proven`: E1104), each as the
/// source it is reported at and its message.
fn certain(text: &str) -> Vec<String> {
    let db = Database::default();
    let program = Program::single(&db, "t.moddil".to_string(), text.to_string());
    diagnostics(&db, program)
        .iter()
        .map(|d| {
            assert_eq!(d.code, moddil_sema::Code::E1104, "{d:?}");
            let at = &text[d.range.start as usize..d.range.end as usize];
            // A second label, at the clause a call breaks.
            let labels: String = (d.labels.iter())
                .map(|(r, what)| {
                    format!(" [{what}: `{}`]", &text[r.start as usize..r.end as usize])
                })
                .collect();
            format!("`{at}`: {}{labels}", d.message)
        })
        .collect()
}

/// A check whose condition the facts refute is reported, with what is known of its values:
/// in the body, and at a call whose arguments break a `requires` read from the callee's entry.
#[test]
fn a_check_that_cannot_pass_is_reported() {
    let found = certain(
        "struct Account { balance: int }
struct Span { lo: int, hi: int, invariant lo <= hi }
fn withdraw(acct: &mut Account, amount: int)
    requires amount > 0
    requires amount <= acct.balance
{ acct.balance -= amount; }
fn first(xs: &[int]) -> int requires xs.len() > 0 { xs[0] }
fn a(acct: &mut Account) { withdraw(acct, -5); }
fn b() { let mut acct = Account { balance: 10 }; withdraw(&mut acct, 50); }
fn c(xs: &[int]) -> int { first(&xs[0..0]) }
fn d() -> int { let a = [1, 2, 3]; a[5] }
fn e(xs: &[int]) -> int { xs[xs.len()] }
fn f(xs: &[int]) -> &[int] { &xs[3..1] }
fn g(x: int) -> int { let z = 0; x / z }
fn h() -> int { let m = 9223372036854775807; m + 1 }
fn i() -> Span { Span { lo: 5, hi: 1 } }
",
    );
    let expected = [
        "`withdraw(acct, -5)`: this call breaks `requires amount > 0` of `withdraw` whenever \
         it runs: `withdraw`'s `amount` is -5 [the clause it breaks: `amount > 0`]",
        "`withdraw(&mut acct, 50)`: this call breaks `requires amount <= acct.balance` of \
         `withdraw` whenever it runs: `withdraw`'s `amount` is 50 and its `acct.balance` is 10 [the clause it breaks: `amount <= acct.balance`]",
        "`first(&xs[0..0])`: this call breaks `requires xs.len() > 0` of `first` whenever it \
         runs: `first`'s `xs.len()` is 0 [the clause it breaks: `xs.len() > 0`]",
        "`a[5]`: this traps whenever it runs, index out of bounds: index 5 of an array of \
         length 3",
        "`xs[xs.len()]`: this traps whenever it runs, index out of bounds: the index is not \
         below the length of a slice",
        "`xs[3..1]`: this traps whenever it runs, index out of bounds: the part 3..1 of a \
         slice ends before it starts",
        "`x / z`: this traps whenever it runs, division by zero: the divisor is 0",
        "`m + 1`: this traps whenever it runs, overflow: `9223372036854775807 + 1` is not an \
         `int`",
        "`Span { lo: 5, hi: 1 }`: this traps whenever it runs, invariant broken: `lo <= hi` \
         does not hold: `lo` is 5 and `hi` is 1",
    ];
    assert_eq!(found, expected);
}

/// A sized integer's arithmetic that cannot stay in its type is reported, by its type's
/// bounds: not what may stay in them, and not of a type as wide as a pointer, whose bounds
/// are a target's.
#[test]
fn a_sized_integers_check_that_cannot_pass_is_reported() {
    let found = certain(
        "fn under(x: u8) -> u8 { if x < 3 { x - 5 } else { 0 } }
fn over(x: i8) -> i8 { if x > 100 { x + 30 } else { 0 } }
fn fine(x: u8) -> u8 { if x < 3 { x + 5 } else { x } }
fn may(x: u8) -> u8 { if x > 3 { x - 5 } else { 0 } }
fn wide(x: usize) -> usize { if x < 3 { x - 5 } else { 0 } }
fn main() { under(1); over(1); fine(1); may(1); wide(1); }",
    );
    assert_eq!(
        found,
        [
            "`x - 5`: this traps whenever it runs, overflow: the result of `-` is not a number \
             of its type, from 0 to 255, the left operand being at most 2 and the right 5",
            "`x + 30`: this traps whenever it runs, overflow: the result of `+` is not a number \
             of its type, from -128 to 127, the left operand being from 101 to 127 and the right 30",
        ]
    );
}

/// What is one step from certain reports nothing: a value that may be in range, a way into
/// the check that passes, a point no path reaches, a branch for a target, a trap written to
/// trap, a test's body, and a callee's `requires` that is not of its arguments as given.
#[test]
fn a_check_that_may_pass_is_not_reported() {
    let found = certain(
        "fn never() -> ! { loop {} }
fn positive(n: int) -> int requires n > 0 { n }
fn moved(n: int) -> int { let mut n = n; n += 10; positive(n) }
fn a(xs: &[int], i: int) -> int { xs[i] }
fn b(c: bool) -> int { let a = [1, 2, 3]; let i = if c { 1 } else { 7 }; a[i] }
fn c(xs: &[int]) -> int { let mut s = 0; for i in 0..10 { s += xs[i]; } s }
fn d(xs: &[int]) -> int { return 0; xs[-1] }
fn e() -> int { let a = [1, 2, 3]; never(); a[5] }
fn f(xs: &[int]) -> int { let debug = false; if debug { xs[-1] } else { 0 } }
fn g(xs: &[int]) -> int { let n = 3; if n > 5 { xs[-1] } else { 0 } }
fn h<const N: int>(a: [int; N]) -> int { a[5] }
fn i() -> int { let z = 0; if const target.os == Os::Linux { 1 / z } else { 2 } }
fn j(xs: &[int]) -> int { let n = 3; assert(n == 4); xs[-1] }
fn k() -> int { let mut i = 0 - 1; let r = &mut i; *r = 2; [1, 2, 3][i] }
fn l() -> int { moved(-20) }
fn m() -> u8 { let x: u8 = 200; x + 100 }
test \"t\" { let a = [1, 2, 3]; a[5]; positive(-1); }
",
    );
    assert_eq!(found, Vec::<String>::new());
}

/// A check written once and in the body several times (a `defer`'s body at each way out of
/// its scope, an `ensures` at each `return`) is reported only if every copy a path comes to
/// is refuted, once, with what each way knows; and a callee's clause is not read after one
/// whose own evaluation may trap, and names a pattern's values by its bindings.
#[test]
fn a_check_in_several_places_is_reported_if_none_can_pass() {
    let found = certain(
        "fn below(n: int) requires n + 1 > 0 requires n < 9223372036854775807 {}
fn pat((x, y): (int, int)) requires x < y {}
fn a(c: bool) -> int { let a = [1, 2, 3]; let mut i = 1; let mut s = 0;
    { defer { s += a[i]; } if c { i = 5; return 0; } } s }
fn b(xs: &[int], c: bool) -> int ensures xs[result] >= 0 { if c { return xs.len(); } 0 }
fn c(xs: &[int], c: bool) -> int ensures xs[result] >= 0 { if c { return xs.len(); } -1 }
fn d() { below(9223372036854775807); }
fn e() { pat((3, 3)); }
fn f(xs: &[int], n: int) -> &[int] { if n > 5 { &xs[1..n] } else { xs } }
fn g() -> int { let a = [1, 2, 3]; f(&a[..], 9).len() }
",
    );
    let expected = [
        "`xs[result]`: this traps whenever it runs, index out of bounds, whichever way control \
         comes to it: the index is not below the length of a slice; or index -1 of a slice",
        "`pat((3, 3))`: this call breaks `requires x < y` of `pat` whenever it runs: `pat`'s \
         `x` is 3 and its `y` is 3 [the clause it breaks: `x < y`]",
    ];
    assert_eq!(found, expected);
}

/// After a check that cannot pass nothing is reached: one report, not one for each check
/// after it.
#[test]
fn nothing_is_reported_after_a_check_that_cannot_pass() {
    let found = certain("fn f() -> int { let a = [1, 2, 3]; let x = a[5]; x + a[6] + 1 / 0 }");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].starts_with("`a[5]`"), "{found:?}");
}

/// A program whose functions call ones with an `ensures`: the checks of each function after
/// the first group are proven by what those ensure.
const ENSURED: &str = r"struct Counter { n: int }
fn find(xs: &[int], x: int) -> int
    ensures 0 <= result
    ensures result <= xs.len()
{
    let mut i = 0;
    while i < xs.len() { if xs[i] == x { return i; } i += 1; }
    xs.len()
}
fn clamp(x: int, lo: int, hi: int) -> int
    requires lo <= hi
    ensures lo <= result && result <= hi
{
    if x < lo { lo } else if x > hi { hi } else { x }
}
fn settle(c: &mut Counter) ensures c.n >= 0 { if c.n < 0 { c.n = 0; } }
fn next_after(c: &mut Counter) -> int
    requires c.n < 1000
    ensures c.n == old(c.n) + 1
{
    c.n += 1;
    c.n
}
fn head(xs: &[int], n: int) -> &[int]
    requires 0 <= n
    requires n <= xs.len()
    ensures result.len() == n
{
    &xs[..n]
}
fn halved(mut n: int) -> int
    requires n >= 0
    ensures result <= old(n)
    ensures result >= 0
{
    n = n / 2;
    n
}
fn depth(n: int) -> int ensures result >= 0 {
    if n <= 0 { 0 } else { let below = depth(n - 1); if below < 100 { below + 1 } else { below } }
}
fn at(xs: &[int], x: int) -> int {
    let i = find(xs, x);
    if i < xs.len() { xs[i] } else { 0 }
}
fn pick(xs: &[int], i: int) -> int {
    if xs.len() == 0 { return 0; }
    xs[clamp(i, 0, xs.len() - 1)]
}
fn settled(xs: &[int], c: &mut Counter) -> int {
    settle(c);
    if c.n < xs.len() { xs[c.n] } else { 0 }
}
fn stepped(c: &mut Counter) -> int {
    if 0 <= c.n && c.n < 10 { next_after(c); c.n + 1 } else { 0 }
}
fn last_of_head(xs: &[int], n: int) -> int {
    if 0 < n && n <= xs.len() { let h = head(xs, n); h[n - 1] } else { 0 }
}
fn half_at(xs: &[int], i: int) -> int {
    if 0 <= i && i < xs.len() { xs[halved(i)] } else { 0 }
}
fn main() {
    let a = [1, 2, 3];
    let mut c = Counter { n: 1 };
    at(&a[..], 2); pick(&a[..], 1); settled(&a[..], &mut c); stepped(&mut c);
    last_of_head(&a[..], 2); half_at(&a[..], 1); depth(2);
}";

/// What a function ensures is a fact where a call of it returns (`crate::proven`: a callee's
/// `ensures`): `at`, `pick`, `settled`, `stepped`, `last_of_head` and `half_at` keep none of
/// their own checks, and `depth` not the `ensures` of the result of its call of itself.
#[test]
fn a_callee_s_ensures_proves_checks_where_it_is_called() {
    insta::assert_snapshot!(checks_left(ENSURED));
}

/// The checks removed by what a callee ensures, each with the clauses that prove it
/// ([`Mono::checks_ensured`]): under each function's name, its class, its source and the
/// clauses.
fn checks_ensured(text: &str) -> String {
    each_instance(text, |mono, sig, _, i, out| {
        if sig.src != Src::File(FileId::new(0)) {
            return;
        }
        for check in mono.checks_ensured(i).expect("no errors") {
            let source = &text[check.range.start as usize..check.range.end as usize];
            let by = check.by.join(" and ");
            out.push_str(&format!(
                "{}: {}: `{source}`: {by}\n",
                sig.name, check.class
            ));
        }
    })
}

/// Each check a callee's `ensures` proves is named with the clauses it needs: one clause, two
/// of one function, the two comparisons of an `&&`, a clause of the function's own.
#[test]
fn the_checks_an_ensures_proves_are_named_with_it() {
    insta::assert_snapshot!(checks_ensured(ENSURED));
}

/// What an `ensures` does not give where its function is called (`crate::proven`): each
/// function here keeps its index's check. The clause is of another value, or of a value
/// written since; the call left by an error; the function reassigns the parameter, or may
/// return by a closure's `escape`, whose check is in cleanup code the pass does not read; the
/// method is called through `dyn`; the clause is an `||`. A clause is checked once the
/// `defer` blocks have run (`contract.ensures.1`), so what one writes is what the clause was
/// asked of: `written_by_a_defer` keeps no check.
#[test]
fn what_a_callee_s_ensures_does_not_prove_is_kept() {
    let text = r"struct Counter { n: int }
struct Oops;
trait Source { fn next_index(&self) -> int; }
struct Careful;
impl Source for Careful { fn next_index(&self) -> int ensures result >= 0 { 0 } }
fn not_negative(x: int) -> int ensures result >= 0 { if x < 0 { 0 } else { x } }
fn settle(c: &mut Counter) ensures c.n >= 0 { if c.n < 0 { c.n = 0; } }
fn unsettle(c: &mut Counter) { c.n = 0 - 1; }
fn checked(x: int) -> int with fail(Oops) ensures result >= 0 { if x < 0 { fail(Oops) } x }
fn at_most(mut limit: int) -> int ensures result <= limit { limit += 10; limit }
fn settled_then_not(c: &mut Counter, n: int) ensures c.n >= 0 {
    defer { c.n = n; }
    c.n = 0;
    return;
}
fn told(c: &mut Counter) -> bool ensures c.n >= 0 || result { c.n >= 0 }
fn visit(xs: &[int], f: impl Fn(int)) { for x in xs { f(*x); } }
fn first_below(xs: &[int], limit: int) -> int ensures result >= 0 {
    visit(xs, |x| if x < limit { escape x });
    0
}
fn capped(mut limit: int, other: int, lower: bool) -> int ensures result <= limit {
    if lower { limit = other; }
    limit
}
fn of_another(xs: &[int], i: int) -> int {
    let k = not_negative(i);
    if i < xs.len() { xs[i] + k } else { 0 }
}
fn changed_by_a_later_call(xs: &[int], c: &mut Counter) -> int {
    settle(c);
    unsettle(c);
    if c.n < xs.len() { xs[c.n] } else { 0 }
}
fn written_between(xs: &[int], c: &mut Counter) -> int {
    settle(c);
    let d = &mut *c;
    d.n = 0 - 1;
    if c.n < xs.len() { xs[c.n] } else { 0 }
}
fn by_the_error(xs: &[int], x: int) -> int {
    let mut i = x;
    try { i = checked(x)?; } catch { Oops => {} }
    if i < xs.len() { xs[i] } else { 0 }
}
fn of_a_parameter_reassigned(xs: &[int], limit: int) -> int {
    let i = at_most(limit);
    if 0 <= limit && limit < xs.len() { xs[i] } else { 0 }
}
fn written_by_a_defer(xs: &[int], c: &mut Counter) -> int {
    settled_then_not(c, 0 - 1);
    if c.n < xs.len() { xs[c.n] } else { 0 }
}
fn through_dyn(xs: &[int], s: &dyn Source) -> int {
    let i = s.next_index();
    if i < xs.len() { xs[i] } else { 0 }
}
fn of_a_parameter_assigned_on_one_way(xs: &[int], limit: int, lower: bool) -> int {
    if xs.len() > 0 {
        let i = capped(limit, xs.len() - 1, lower);
        if 0 <= i { xs[i] } else { 0 }
    } else { 0 }
}
fn of_an_escape(xs: &[int], limit: int) -> int {
    let i = first_below(xs, limit);
    if i < xs.len() { xs[i] } else { 0 }
}
fn of_an_or(xs: &[int], c: &mut Counter) -> int {
    told(c);
    if c.n < xs.len() { xs[c.n] } else { 0 }
}
fn main() {
    let a = [1, 2, 3];
    let mut c = Counter { n: 1 };
    of_another(&a[..], 1); changed_by_a_later_call(&a[..], &mut c);
    written_between(&a[..], &mut c); by_the_error(&a[..], 1);
    of_a_parameter_reassigned(&a[..], 1); written_by_a_defer(&a[..], &mut c);
    through_dyn(&a[..], &Careful); of_an_or(&a[..], &mut c);
    of_a_parameter_assigned_on_one_way(&a[..], 1, true); of_an_escape(&a[..], 0);
}";
    let left = format!("\n{}", checks_left(text));
    for function in [
        "of_another",
        "changed_by_a_later_call",
        "written_between",
        "by_the_error",
        "of_a_parameter_reassigned",
        "through_dyn",
        "of_an_or",
        "of_a_parameter_assigned_on_one_way",
        "of_an_escape",
    ] {
        let own = left
            .split_once(&format!("\n{function}:\n"))
            .map(|(_, rest)| rest.split("\n").take_while(|l| l.starts_with(' ')))
            .expect("the function is listed");
        assert!(
            own.clone().any(|l| l.contains("index out of bounds")),
            "`{function}` keeps no index check: {:?}",
            own.collect::<Vec<_>>()
        );
    }
    let (_, rest) = (left.split_once("\nwritten_by_a_defer:\n")).expect("it is listed");
    let own: Vec<&str> = (rest.split('\n').take_while(|l| l.starts_with(' '))).collect();
    assert!(
        !own.iter().any(|l| l.contains("index out of bounds")),
        "{own:?}"
    );
    assert_eq!(
        checks_ensured(text),
        "written_by_a_defer: index out of bounds: `xs[c.n]`: \
         `ensures c.n >= 0` of `settled_then_not`\n"
    );
}

/// What the tests of marks (`crate::marks`) are of: a refinement's `new`, a function of its
/// base's trait that makes one and one that changes one, a pattern of it, a refinement of a
/// refinement, and predicates the pass does not read.
const MARKED: &str = "type Index = int where 0 <= self && self < 10;
type NonZero = int where self != 0;
type Percent = int where 0 <= self && self <= 100;
type Pos = int where self > 0;
type Big = Pos where self > 100;
type Even = int where self % 2 == 0;
type Small = u8 where self < 10;
trait Step { fn start() -> Self; fn bump(&mut self, by: int); fn twice(self) -> Self; }
impl Step for int {
    fn start() -> int { 4 }
    fn bump(&mut self, by: int) { *self = *self +% by; }
    fn twice(self) -> int { self *% 2 }
}
fn set(p: &mut int, v: int) { *p = v; }
fn broken(v: int) -> Index { let mut i: Index = 0; set(&mut i, v); i }
fn at(a: &[int; 10], n: int) -> int with fail(RefinementError) { let i = Index::new(n)?; a[i] }
fn remainder(n: int, d: int) -> int with fail(RefinementError) { let by = NonZero::new(d)?; n % by }
fn together(a: int, b: int) -> int with fail(RefinementError) {
    let p = Percent::new(a)?;
    let q = Percent::new(b)?;
    p + q
}
fn matched(a: &[int; 10], n: int) -> int { match n { i: Index => a[i], _ => 0 } }
fn started(a: &[int; 10]) -> int { let i: Index = Index::start(); a[i] }
fn stepped(a: &[int; 10], n: int) -> int with fail(RefinementError) {
    let mut i = Index::new(n)?;
    i.bump(1);
    a[i]
}
fn doubled(n: int) -> int with fail(RefinementError) {
    let b = Big::new(Pos::new(n)?)?;
    let c: Big = b.twice();
    let d: Pos = c;
    1000 / d
}
fn written(a: &[int; 10], n: int, v: int) -> int with fail(RefinementError) {
    let mut i = Index::new(n)?;
    i = broken(v);
    a[i]
}
fn changed(a: &[int; 10], n: int, v: int) -> int with fail(RefinementError) {
    let mut i = Index::new(n)?;
    set(&mut i, v);
    a[i]
}
fn given(a: &[int; 10], i: Index) -> int { a[i] }
fn returned(a: &[int; 10], v: int) -> int { let i = broken(v); a[i] }
fn even(a: &[int; 10], n: int) -> int with fail(RefinementError) { let i = Even::new(n)?; a[i] }
fn small(n: u8) -> u8 with fail(RefinementError) { let s = Small::new(n)?; s + 250 }
fn small_fits(n: u8) -> u8 with fail(RefinementError) { let s = Small::new(n)?; s + 240 }
fn main() -> int {
    let a = [0; 10];
    let n = at(&a, 1) ?! \"\" +% remainder(7, 2) ?! \"\" +% together(1, 2) ?! \"\";
    let m = matched(&a, 3) +% started(&a) +% stepped(&a, 1) ?! \"\" +% doubled(200) ?! \"\";
    let k = written(&a, 1, 2) ?! \"\" +% changed(&a, 1, 2) ?! \"\" +% given(&a, 3);
    let s = small(1) ?! \"\" +% small_fits(1) ?! \"\";
    n +% m +% k +% returned(&a, 1) +% even(&a, 2) ?! \"\" +% s.to::<int>() ?! \"\"
}";

/// A mark is where the builder saw a value found to be of its refinement (`crate::marks`):
/// past the call of `new` that gave it, past the check of what a function of its base's trait
/// made or changed (one for each refinement it is of), and where a pattern of it matched. The
/// bodies every instance shares, with each mark's borrow, call and `Assume`.
#[test]
fn a_mark_is_made_where_a_value_is_found_to_be_of_its_refinement() {
    let text = "type Pos = int where self > 0;
type Big = Pos where self > 100;
trait Step { fn twice(self) -> Self; }
impl Step for int { fn twice(self) -> int { self *% 2 } }
fn made(n: int) -> Pos with fail(RefinementError) { Pos::new(n)? }
fn kept(b: Big) -> Big { b.twice() }
fn matched(n: int) -> int { match n { p: Pos => p +% 0, _ => 0 } }
fn generic<T: Refined>(v: T::Base) -> T with fail(RefinementError) { T::refine(v)? }";
    insta::assert_snapshot!(dump(text));
}

/// No mark is between a write of the base's value into a refined place and the check of it
/// (`refine.base.2`): each `Assume` of a body comes after the `Assert` of its block, if the
/// block has one, and none is in cleanup code. And a mark's borrow does not take its place's
/// address: the place is a local a back end may keep in a register, as it was.
#[test]
fn a_mark_follows_the_check_and_takes_no_address() {
    let db = Database::default();
    let program = checked(&db, MARKED);
    let items = moddil_sema::item_tree(&db, program);
    let mut marks = 0;
    for owner in moddil_sema::owners(&db, program) {
        let Item::Fn(f) = owner.item(&db) else {
            continue;
        };
        if items.fns[f].src != Src::File(FileId::new(0)) {
            continue;
        }
        let body = mir_for(&db, owner, moddil_syntax::target::Target::host())
            .as_ref()
            .expect("no errors");
        let taken = body.address_taken();
        for (b, block) in body.blocks.iter().enumerate() {
            let is_mark = |s: &Statement| matches!(s, Statement::Assume { .. });
            let asked = (block.statements.iter()).position(|s| {
                matches!(
                    s,
                    Statement::Assert {
                        trap: TrapClass::Refinement,
                        ..
                    }
                )
            });
            if let Some(mark) = block.statements.iter().position(is_mark) {
                marks += 1;
                assert!(!block.cleanup, "{}: a mark in cleanup code", body.name);
                assert!(asked.is_none_or(|a| a < mark), "{}: bb{b}", body.name);
            }
            if let Some(k) = body.mark_borrow(b) {
                let Statement::Assign(_, Rvalue::Ref(_, of)) = &block.statements[k] else {
                    unreachable!("a borrow");
                };
                // (The others' places are borrowed by more than a mark: by the program's
                // own code, or for the check of what its base's function left.)
                let only = ["at", "remainder", "together", "matched"];
                if only.contains(&body.name.as_str()) {
                    assert!(!taken[of.local.index()], "{}: {of:?}", body.name);
                }
            }
        }
    }
    assert!(marks >= 10, "{marks} marks");
}

/// A mark makes no code: an instance's body has no `Assume`, no call of a refinement's
/// predicate for one, and none of the predicate's code where control reaches. (Where the
/// proven checks are kept to be checked, the marks the pass read are each an `Assert`, with
/// the predicate's code before it.)
#[test]
fn a_mark_makes_no_code() {
    let db = Database::default();
    let program = checked(&db, MARKED);
    let mono = Mono::new(&db, program, moddil_syntax::target::Target::host());
    let items = mono.items();
    let reached = collect(&mono, &roots(&db, program), 10_000).expect("few instances");
    for (code, _) in reached.instances.iter() {
        let Code::Item(i) = code else { continue };
        let Item::Fn(f) = i.item else { continue };
        if items.fns[f].src != Src::File(FileId::new(0)) {
            continue;
        }
        let body = mono.code(code).expect("no errors");
        // The blocks control reaches.
        let mut seen = vec![false; body.blocks.len()];
        let mut todo = vec![0];
        while let Some(b) = todo.pop() {
            if !std::mem::replace(&mut seen[b], true) {
                todo.extend(
                    body.blocks[b]
                        .terminator
                        .successors()
                        .iter()
                        .map(|s| s.index()),
                );
            }
        }
        let put_in = body.inlined_at();
        for (b, block) in body.blocks.iter().enumerate() {
            assert!(
                !block
                    .statements
                    .iter()
                    .any(|s| matches!(s, Statement::Assume { .. })),
                "{}: a mark is left",
                body.name
            );
            if !seen[b] || verifying() {
                continue;
            }
            let predicate = |name: &str| name == "check" || name == "holds_ref";
            assert!(
                !matches!(&block.terminator, Terminator::Call { name, .. } if predicate(name)),
                "{}: a predicate is called",
                body.name
            );
            // (But where it is asked of what the base's function left, `refine.base.2`, or
            // of what a call was lent as its base, `refine.base.3`.)
            let asks = ["started", "stepped", "doubled", "changed", "broken"]
                .contains(&body.name.as_str());
            let within = put_in[b].map(|k| body.inlined[k as usize].name.as_str());
            assert!(
                asks || !within.is_some_and(predicate),
                "{}: bb{b} is a predicate's code",
                body.name
            );
        }
    }
}

/// The checks a refinement's predicate proves where a value was found to be of it
/// (`crate::marks`), each named with the refinement: an index below a fixed length, a divisor
/// that is not zero, a sum within a range, and those after a pattern, a function of the base's
/// trait and a refinement of a refinement.
#[test]
fn the_checks_a_refinement_s_predicate_proves_are_named_with_it() {
    insta::assert_snapshot!(checks_ensured(MARKED));
}

/// What a mark does not prove is kept (`crate::marks`): the functions of [`MARKED`] with the
/// checks left in each. A value written again from a call's result, a parameter and a call's
/// result of the type, and a predicate the pass does not read (a remainder, another number
/// type) keep their checks. One a callee was lent as its base is checked when the call
/// returns (`refine.base.3`), and is of the refinement from there.
#[test]
fn what_a_refinement_s_predicate_does_not_prove_is_kept() {
    insta::assert_snapshot!(checks_left(MARKED));
}

/// Facts that contradict each other (`a > i64::MAX`, then `a <= 10`) leave bounds no value
/// has, the least above the greatest: the pass takes such a point for one control never
/// comes to, and its arithmetic on the bounds does not overflow (a product of two bounds a
/// 64-bit value cannot have does not fit 128 bits).
#[test]
fn bounds_no_value_has_prove_nothing_and_overflow_nothing() {
    let left = checks_left(
        "fn mul(a: int, b: int) -> int {
    if a > 9223372036854775807 && a <= b && a <= 10 { a * b } else { 0 }
}
fn add(a: int, b: int) -> int {
    if a > 9223372036854775807 && a <= b && a <= 10 { a + b } else { 0 }
}
fn sub(a: int, b: int) -> int {
    if a > 9223372036854775807 && a <= b && a <= 10 { a - b } else { 0 }
}
fn shl(a: int, b: int) -> int {
    if a > 9223372036854775807 && a <= b && a <= 10 { a << b } else { 0 }
}
fn main() -> int { mul(1, 2) +% add(1, 2) +% sub(1, 2) +% shl(1, 2) }",
    );
    assert!(left.contains("mul:"), "{left}");
}

/// A predicate with arithmetic that wraps (`+%`) is not one the pass reads (`crate::marks`):
/// a sum that wraps is not the sum its facts are of. `i64::MAX` is a `Wrapped`, whose
/// `self +% 1` is the least `int`, so the index stays checked.
#[test]
fn a_predicate_whose_arithmetic_wraps_is_no_fact() {
    let left = checks_left(
        "type Wrapped = int where 0 <= self && self +% 1 < 10;
type Plain = int where 0 <= self && self < 9;
fn wrapped(a: &[int; 10], n: int) -> int with fail(RefinementError) { let i = Wrapped::new(n)?; a[i] }
fn plain(a: &[int; 10], n: int) -> int with fail(RefinementError) { let i = Plain::new(n)?; a[i] }
fn main() -> int { let a = [0; 10]; wrapped(&a, 1) ?! \"\" +% plain(&a, 1) ?! \"\" }",
    );
    let of = |name: &str| {
        let from = left.find(name).expect("the function");
        let rest = &left[from + name.len()..];
        rest.lines()
            .skip(1)
            .take_while(|l| l.starts_with(' '))
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert!(of("wrapped:").contains("index out of bounds"), "{left}");
    assert!(!of("plain:").contains("index out of bounds"), "{left}");
}

/// The vtable of a refinement for a trait it has from its base holds, for a method that
/// takes `&mut self`, a body that calls the base's and then asks the predicate
/// (`refine.base.2`, [`Code::KeptThunk`]); the base's own vtable holds its method.
#[test]
fn a_refinement_s_vtable_asks_the_predicate_after_a_mut_method() {
    let kept = |text: &str| {
        let db = Database::default();
        let program = checked(&db, text);
        let mono = Mono::new(&db, program, moddil_syntax::target::Target::host());
        let reached = collect(&mono, &roots(&db, program), 10_000).expect("few instances");
        let mut bodies = Vec::new();
        for (code, _) in reached.instances.iter() {
            if let Code::KeptThunk(..) = code {
                let body = mono.code(code).expect("no errors");
                let asks = body.blocks.iter().any(|b| {
                    b.statements.iter().any(|s| {
                        matches!(
                            s,
                            Statement::Assert {
                                trap: TrapClass::Refinement,
                                ..
                            }
                        )
                    })
                });
                bodies.push(asks);
            }
        }
        bodies
    };
    let common = "type Pos = int where self > 0;
trait Change { fn change(&mut self, to: int); fn get(&self) -> int; }
impl Change for int { fn change(&mut self, to: int) { *self = to; } fn get(&self) -> int { *self } }
fn through(d: &mut dyn Change) -> int { d.change(3); d.get() }
";
    let refined = format!("{common}fn main() -> int {{ let mut p: Pos = 1; through(&mut p) }}");
    assert_eq!(kept(&refined), [true]);
    let base = format!("{common}fn main() -> int {{ let mut n: int = 1; through(&mut n) }}");
    assert!(kept(&base).is_empty());
}
