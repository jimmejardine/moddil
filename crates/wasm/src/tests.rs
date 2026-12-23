use moddil_mir::TrapClass;
use moddil_sema::{Database, Item, Program};

use super::*;

/// `main` compiled, its module validated, and run in Node if there is one: its result.
fn run(text: &str) -> Option<Result<String, Wasm>> {
    let db = Database::default();
    let file = moddil_mir::checked(&db, text);
    let items = moddil_sema::item_tree(&db, file);
    let main = items.main_fn().expect("a main");
    let compiled = compile(&db, file, &[Item::Fn(main)]).expect("compiled to WASM");
    wasmparser::Validator::new_with_features(wasmparser::WasmFeatures::all())
        .validate_all(&compiled.bytes)
        .expect("a valid module");
    if !host_available() {
        eprintln!("skipped: no Node to run WASM in");
        return None;
    }
    Some(
        Hosts::new()
            .run_main(&db, file, main, &[])
            .map(|(shown, _)| shown),
    )
}

fn check(text: &str, want: &str) {
    if let Some(r) = run(text) {
        assert_eq!(r.expect("a value"), want, "{text}");
    }
}

fn check_trap(text: &str, want: TrapClass) {
    if let Some(r) = run(text) {
        match r {
            Err(Wasm::Trap(class, ..)) => assert_eq!(class, want, "{text}"),
            other => panic!("expected a trap, got {other:?}"),
        }
    }
}

#[test]
fn scalars_and_calls() {
    check(
        "fn fib(n: int) -> int { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }  fn main() -> int { fib(20) }",
        "6765",
    );
    check("fn main() -> bool { 3 < 4 && !(2 == 3) }", "true");
    check("fn main() -> f64 { 1.5 * 4.0 - 0.5 }", "5.5");
    check("fn main() -> f64 { 7.5 % 2.0 }", "1.5");
    check("fn main() -> char { 'x' }", "'x'");
    check(
        "fn main() -> u8 { let a: u8 = 200; let b: u8 = 50; a + b }",
        "250",
    );
    check(
        "fn main() -> i8 { let a: i8 = -100; let b: i8 = 28; a - b }",
        "-128",
    );
    check(
        "fn main() -> int { let mut s = 0; let mut i = 0; while i < 10 { if i % 2 == 0 { s += i; } i += 1; } s }",
        "20",
    );
}

#[test]
fn wide_integers() {
    check(
        "fn main() -> i128 { let a: i128 = 9223372036854775807; a * a - a / 3 }",
        "85070591730234615844322450438614242647",
    );
    check(
        "fn main() -> u128 { let a: u128 = 1; (a << 100) + (a << 3) }",
        "1267650600228229401496703205384",
    );
    check_trap(
        "fn main() -> i128 { let a: i128 = 170141183460469231731687303715884105727; a + 1 }",
        TrapClass::Overflow,
    );
    check(
        "fn main() -> bool { let a: i128 = -5; let b: i128 = 3; a < b && b > a && a % b == -2 }",
        "true",
    );
}

#[test]
fn checks_trap() {
    check_trap(
        "fn main() -> int { let max = 9223372036854775807; max + 1 }",
        TrapClass::Overflow,
    );
    check_trap(
        "fn main() -> u8 { let a: u8 = 200; let b: u8 = 100; a + b }",
        TrapClass::Overflow,
    );
    check_trap(
        "fn main() -> int { let z = 0; 10 / z }",
        TrapClass::DivisionByZero,
    );
    check_trap(
        "fn down(n: int) -> int { down(n + 1) }  fn main() -> int { down(0) }",
        TrapClass::StackOverflow,
    );
}

#[test]
fn values_in_memory_and_borrows() {
    check(
        "struct P { x: u8, y: int, z: u8 }  fn main() -> P { P { x: 1, y: 2, z: 3 } }",
        "P { x: 1, y: 2, z: 3 }",
    );
    check(
        "fn main() -> int { let mut a = [1, 2, 3]; a[1] = 20; a[0] + a[1] + a[2] }",
        "24",
    );
    check_trap(
        "fn main() -> int { let a = [1, 2, 3]; let i = 3; a[i] }",
        TrapClass::IndexOutOfBounds,
    );
    let shape = "enum Shape { Circle(int), Rect(int, int), Empty }
        fn area(s: Shape) -> int { match s { Shape::Circle(r) => 3 * r * r, Shape::Rect(w, h) => w * h, Shape::Empty => 0 } }";
    check(
        &format!("{shape} fn main() -> int {{ area(Shape::Rect(2, 5)) + area(Shape::Circle(1)) }}"),
        "13",
    );
    check(
        "fn f(x: Option<Option<bool>>) -> int { match x { None => 0, Some(None) => 1, Some(Some(b)) => if b { 3 } else { 2 } } }
         fn main() -> int { f(None) * 100 + f(Some(None)) * 10 + f(Some(Some(true))) }",
        "13",
    );
    check(
        "fn bump(x: &mut int) { *x += 1; }  fn main() -> int { let mut n = 1; bump(&mut n); bump(&mut n); n }",
        "3",
    );
    check(
        "fn sum(xs: &[int]) -> int { let mut s = 0; for x in xs { s += *x; } s }
         fn main() -> int { let a = [1, 2, 3, 4]; sum(&a) }",
        "10",
    );
}

#[test]
fn the_heap_generics_and_traits() {
    check(
        "fn main() -> Vec<int> { let mut v = Vec::new(); for i in 0..5 { v.push(i * i); } v }",
        "[0, 1, 4, 9, 16]",
    );
    check(
        r#"fn main() -> Vec<String> { let mut v = Vec::new(); v.push("a".to_string()); v.push(String::from_str("a string long enough for the heap")); v }"#,
        r#"["a", "a string long enough for the heap"]"#,
    );
    check(
        "trait Shape { fn area(&self) -> int; }  struct Sq { s: int }  impl Shape for Sq { fn area(&self) -> int { self.s * self.s } }
         fn main() -> int { let b: Box<dyn Shape> = Box::new(Sq { s: 3 }); let mut v = Vec::new(); v.push(b); v[0].area() }",
        "9",
    );
    check(
        "fn first<T: Copy>(xs: &[T]) -> T { xs[0] }  fn main() -> (int, bool) { (first(&[4, 5]), first(&[true])) }",
        "(4, true)",
    );
    check(
        "trait Area { fn area(&self) -> int; }
         struct Sq { s: int }  impl Area for Sq { fn area(&self) -> int { self.s * self.s } }
         struct Re { w: int, h: int }  impl Area for Re { fn area(&self) -> int { self.w * self.h } }
         fn by_dyn(x: &dyn Area) -> int { x.area() }
         fn main() -> int { by_dyn(&Sq { s: 3 }) + by_dyn(&Re { w: 2, h: 5 }) }",
        "19",
    );
    check(
        "fn apply<F: Fn(int) -> int>(f: F, x: int) -> int { f(x) }  fn main() -> int { let k = 10; apply(|x| x * k, 4) }",
        "40",
    );
    check(
        "fn main() -> int { let f: Box<dyn Fn(int) -> int> = Box::new(|x| x * 3); let g: Box<dyn FnOnce() -> int> = Box::new(|| 7); f(4) + g() }",
        "19",
    );
}

#[test]
fn text_and_conversions() {
    check(
        "fn main() -> String { String::from_str((-17).text()) }",
        "\"-17\"",
    );
    check(
        "fn main() -> int { let x: f64 = 3.25; x.text().len() }",
        "4",
    );
    check(
        r#"fn main() -> String { String::from_str("  Hi  ".trim().upper_text()) }"#,
        "\"HI\"",
    );
    check(r#"fn main() -> bool { "abc" < "abd" }"#, "true");
}

#[test]
fn tests_observe_values() {
    let db = Database::default();
    let text = "struct P { x: int, y: bool }
        test \"t\" {
            let p = P { x: 4, y: true };
            p                                       // => P { x: 4, y: true }
            ;
            p.x + 1                                 // => 5
        }
        test \"u\" {
            let v = Vec::from_array([1, 2]);
            v                                       // => [1, 2]
        }\n";
    let file = moddil_mir::checked(&db, text);
    if !host_available() {
        return;
    }
    let runs = Hosts::new().run_tests(&db, file, &[0, 1], 0).expect("ran");
    let shown: Vec<Vec<&str>> = runs
        .iter()
        .map(|(observed, result)| {
            assert!(result.is_ok(), "{result:?}");
            observed.iter().map(|(_, _, v)| v.as_str()).collect()
        })
        .collect();
    assert_eq!(shown, [vec!["P { x: 4, y: true }", "5"], vec!["[1, 2]"]]);
}

/// A host kept from one program to the next runs each as a host of its own does: after a
/// program that trapped, one whose error left it and one with tasks.
#[test]
fn a_kept_host_runs_each_program_as_a_new_one_does() {
    if !host_available() {
        return;
    }
    let programs = [
        "test \"adds\" {
            40 + 2                                  // => 42
        }
        test \"traps\" {
            let v = Vec::from_array([1]);
            v[3];
        }",
        "struct Oops { n: int }
        fn oops() -> int with fail(Oops) { fail(Oops { n: 3 }) }
        test \"keeps a vector\" {
            let v = Vec::from_array([1, 2]);
            v                                       // => [1, 2]
        }
        test \"fails\" {
            oops()?;
        }",
        "test \"tasks\" {
            let (tx, rx) = channel::<int>(1);
            scope(|s| {
                s.spawn(|| { let tx = tx; tx.send(7)?! \"alive\"; });
                rx.recv()                           // => Some(7)
            });
        }
        test \"deadlocks\" {
            let (tx, rx) = channel::<int>(1);
            rx.recv();
        }",
        "struct P { x: int, y: bool }
        test \"shows a struct\" {
            P { x: 4, y: true }                     // => P { x: 4, y: true }
        }",
    ];
    let db = Database::default();
    let run = |hosts: &Hosts, text: &str| {
        let file = Program::single(&db, "t.moddil".to_string(), text.to_string());
        let tests: Vec<u32> = (0..moddil_sema::item_tree(&db, file).tests.len() as u32).collect();
        hosts.run_tests(&db, file, &tests, 0)
    };
    let alone: Vec<Result<TestRuns, Wasm>> = programs
        .iter()
        .map(|text| run(&Hosts::new(), text))
        .collect();
    if let Some(Err(Wasm::NoHost(why))) = alone.get(2) {
        eprintln!("skipped: {why}");
        return;
    }
    let ends: Vec<Vec<&str>> = alone
        .iter()
        .map(|runs| {
            let ends = runs
                .as_ref()
                .expect("ran")
                .iter()
                .map(|(_, end)| match end {
                    Ok(()) => "ok",
                    Err(Wasm::Trap(..)) => "trap",
                    Err(Wasm::Failed(..)) => "failed",
                    Err(_) => "stopped",
                });
            ends.collect()
        })
        .collect();
    assert_eq!(
        ends,
        [
            vec!["ok", "trap"],
            vec!["ok", "failed"],
            vec!["ok", "trap"],
            vec!["ok"]
        ]
    );
    let kept = Hosts::new();
    for k in (0..programs.len()).chain((0..programs.len()).rev()) {
        assert_eq!(run(&kept, programs[k]), alone[k], "{}", programs[k]);
    }
}

/// The host started for the tests after one the engine stopped has the run's hash seed, as the
/// first had: a hash is what it is alone under that seed, not under one the new host's runtime
/// draws.
#[test]
fn a_host_started_after_a_crash_has_the_run_s_hash_seed() {
    if !host_available() {
        return;
    }
    let db = Database::default();
    // More memory than there is: the engine stops the run.
    let file = moddil_mir::checked(
        &db,
        "use core::collections::hash_of;
        test \"hashes\" {
            hash_of(&1)                             // => its hash
        }
        test \"is stopped by the engine\" {
            let mut kept = Vec::new();
            loop {
                let v: Vec<u8> = Vec::with_capacity(1000000000);
                kept.push(v);
            }
        }
        test \"hashes after it\" {
            hash_of(&1)                             // => its hash
        }\n",
    );
    let hashes = |tests: &[u32], seed: u64| -> Vec<Option<String>> {
        let runs = Hosts::new().run_tests(&db, file, tests, seed).expect("ran");
        runs.into_iter()
            .map(|(observed, end)| match end {
                Ok(()) => Some(observed[0].2.clone()),
                Err(Wasm::Crash(_)) => None,
                Err(other) => panic!("expected a crash, got {other:?}"),
            })
            .collect()
    };
    for seed in [7, 8] {
        let alone = hashes(&[0], seed);
        assert_eq!(
            hashes(&[0, 1, 2], seed),
            [alone[0].clone(), None, alone[0].clone()],
            "under hash seed {seed}"
        );
    }
    assert_ne!(hashes(&[0], 7), hashes(&[0], 8));
}

/// As [`check`], for code with tasks: skipped where Node has no JSPI.
fn check_tasks(text: &str, want: &str) {
    match run(text) {
        Some(Err(Wasm::NoHost(why))) => eprintln!("skipped: {why}"),
        Some(r) => assert_eq!(r.expect("a value"), want, "{text}"),
        None => {}
    }
}

#[test]
fn tasks_run_in_turn_and_join() {
    check_tasks(
        "fn main() -> int { scope(|s| { let a = s.spawn(|| 20); let b = s.spawn(|| 22); a.join() + b.join() }) }",
        "42",
    );
    check_tasks(
        "fn main() -> Vec<int> {
            let (tx, rx) = channel::<int>(1);
            let mut got = Vec::new();
            scope(|s| {
                s.spawn(|| { let tx = tx; tx.send(1)?! \"alive\"; tx.send(2)?! \"alive\"; });
                loop { match rx.recv() { Some(v) => got.push(v), None => break } }
            });
            got
        }",
        "[1, 2]",
    );
}

#[test]
fn select_and_deadlock() {
    check_tasks(
        "fn main() -> Option<int> {
            let (atx, arx) = channel::<int>(1);
            let (btx, brx) = channel::<int>(1);
            atx.send(1)?! \"alive\";
            btx.send(2)?! \"alive\";
            select { x = brx.recv() => x, y = arx.recv() => y }
        }",
        "Some(2)",
    );
    match run("fn main() -> Option<int> { let (tx, rx) = channel::<int>(1); rx.recv() }") {
        Some(Err(Wasm::NoHost(why))) => eprintln!("skipped: {why}"),
        Some(Err(Wasm::Trap(class, ..))) => assert_eq!(class, TrapClass::Deadlock),
        Some(other) => panic!("expected a deadlock, got {other:?}"),
        None => {}
    }
}

#[test]
fn cancellation_unwinds_and_isolation_catches_traps() {
    check_tasks(
        "struct Oops { n: int }
        fn main() -> (int, bool) {
            let mut cleaned = false;
            let (tx, rx) = channel::<int>(1);
            let r = try {
                scope(|s| {
                    s.spawn(|| { defer { cleaned = true; } rx.recv(); });
                    yield_now();
                    fail(Oops { n: 3 });
                    0
                })?
            };
            let n = match r { Ok(v) => v, Err(Oops { n }) => -n };
            (n, cleaned)
        }",
        "(-3, true)",
    );
    check_tasks(
        "fn main() -> String {
            let r = try { scope(|s| { let v = Vec::from_array([1]); v[3] }, isolate: true)? };
            match r { Ok(_) => String::new(), Err(t) => t.class }
        }",
        "\"index out of bounds\"",
    );
}

/// A trap and unwinding are WASM's exceptions: the runtime's `throw` is a `throw` (never a call
/// of the runtime), and a call at a point with cleanup is in a `try_table` that catches only
/// unwinding, while the shims the host and the runtime call catch both tags.
#[test]
fn traps_and_unwinding_are_exceptions() {
    let text = "fn deep(n: int, count: &mut int) -> int {
        defer { *count += 1; }
        if n == 0 { let v = Vec::from_array([1]); v[3] } else { deep(n - 1, count) + 1 }
    }
    fn main() -> int { let mut count = 0; deep(3, &mut count) }";
    let db = Database::default();
    let file = moddil_mir::checked(&db, text);
    let items = moddil_sema::item_tree(&db, file);
    let main = items.main_fn().expect("a main");
    let compiled = compile(&db, file, &[Item::Fn(main)]).expect("compiled to WASM");
    let (mut throws, mut unwind_only, mut both) = (0, 0, 0);
    for payload in wasmparser::Parser::new(0).parse_all(&compiled.bytes) {
        match payload.expect("a payload") {
            wasmparser::Payload::ImportSection(r) => {
                for i in r.into_imports() {
                    let name = i.expect("an import").name;
                    assert_ne!(
                        name, "moddil_rt_throw",
                        "the runtime's `throw` is not called"
                    );
                }
            }
            wasmparser::Payload::TagSection(r) => assert_eq!(r.count(), 2),
            wasmparser::Payload::CodeSectionEntry(body) => {
                let mut ops = body.get_operators_reader().expect("a body");
                while !ops.eof() {
                    match ops.read().expect("an operator") {
                        wasmparser::Operator::Throw { .. } => throws += 1,
                        wasmparser::Operator::TryTable { try_table } => {
                            let tags: Vec<u32> = try_table
                                .catches
                                .iter()
                                .map(|c| match c {
                                    wasmparser::Catch::One { tag, .. } => *tag,
                                    other => panic!("a catch of a tag, not {other:?}"),
                                })
                                .collect();
                            match tags.as_slice() {
                                [t] if *t == clif::UNWIND_TAG => unwind_only += 1,
                                [_, _] => both += 1,
                                other => panic!("tags {other:?}"),
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    assert!(throws > 0, "a trap throws");
    assert!(unwind_only > 0, "a frame's cleanup catches unwinding");
    assert!(both > 0, "the entry's trampoline catches either");
    check_trap(text, TrapClass::IndexOutOfBounds);
}

/// Unwinding from a trap in an isolated scope runs each frame's cleanup, nested a frame inside
/// another, and in one frame a point inside another; and the calls the frames it left made are
/// over where it lands: an `escape` leaves many more frames, in all, than a run may go deep.
#[test]
fn unwinding_runs_each_frame_s_cleanup_and_ends_its_calls() {
    check_tasks(
        "fn deep(n: int, big: int, count: &mut int) -> int {
            defer { *count += 1; }
            if n == 0 { big * 2 } else { deep(n - 1, big, count) + 1 }
        }
        fn main() -> (bool, int) {
            let mut count = 0;
            let r = try { scope(|s| deep(50, 9223372036854775807, &mut count), isolate: true)? };
            (r.is_err(), count)
        }",
        "(true, 51)",
    );
    check_tasks(
        "fn twice(big: int, count: &mut int) -> int {
            defer { *count += 1; }
            let a = { defer { *count += 10; } big * 2 };
            a
        }
        fn main() -> (bool, int) {
            let mut count = 0;
            let r = try { scope(|s| twice(9223372036854775807, &mut count), isolate: true)? };
            (r.is_err(), count)
        }",
        "(true, 11)",
    );
    check(
        "fn visit(v: &Vec<int>, f: impl Fn(int)) { for x in v { f(*x); } }
        fn find(v: &Vec<int>) -> int { visit(v, |x| if x > 1 { escape x }); 0 }
        fn main() -> int {
            let v: Vec<int> = [1, 2, 3];
            let mut n = 0;
            let mut i = 0;
            while i < 30000 { n += find(&v); i += 1; }
            n
        }",
        "60000",
    );
}

/// An exception thrown in a task after it suspended (JSPI) and was resumed unwinds its frames,
/// as before it suspended: a trap after a `yield_now`, in an isolated scope, runs the task's
/// cleanup and fails the scope.
#[test]
fn an_exception_after_a_suspension_unwinds_the_task() {
    check_tasks(
        "fn main() -> (bool, int) {
            let mut count = 0;
            let r = try {
                scope(|s| {
                    let t = s.spawn(|| {
                        defer { count += 1; }
                        yield_now();
                        let v = Vec::from_array([1]);
                        v[3]
                    });
                    yield_now();
                    t.join()
                }, isolate: true)?
            };
            (r.is_err(), count)
        }",
        "(true, 1)",
    );
}

#[test]
fn recursion_in_a_task_traps_at_the_interpreter_s_depth() {
    match run("fn down(n: int) -> int { down(n + 1) }
               fn main() -> int { scope(|s| s.spawn(|| down(0)).join()) }")
    {
        Some(Err(Wasm::NoHost(why))) => eprintln!("skipped: {why}"),
        Some(Err(Wasm::Trap(class, ..))) => assert_eq!(class, TrapClass::StackOverflow),
        Some(other) => panic!("expected a stack overflow, got {other:?}"),
        None => {}
    }
}

/// A frame the shadow stack has no room left for is a stack overflow at the call that would have
/// run it, on the run's own stack and on a task's, which is smaller; one that fits runs.
#[test]
fn a_frame_larger_than_the_stack_is_a_stack_overflow() {
    check(
        "fn big() -> u8 { let a: [u8; 4000000] = [7; 4000000]; a[3999999] }
         fn main() -> u8 { big() }",
        "7",
    );
    check_trap(
        "fn big() -> u8 { let a: [u8; 20000000] = [0; 20000000]; a[3] }
         fn main() -> u8 { big() }",
        TrapClass::StackOverflow,
    );
    match run(
        "fn big() -> u8 { let a: [u8; 5000000] = [0; 5000000]; a[3] }
               fn main() -> u8 { scope(|s| s.spawn(|| big()).join()) }",
    ) {
        Some(Err(Wasm::NoHost(why))) => eprintln!("skipped: {why}"),
        Some(Err(Wasm::Trap(class, ..))) => assert_eq!(class, TrapClass::StackOverflow),
        Some(other) => panic!("expected a stack overflow, got {other:?}"),
        None => {}
    }
}

/// A frame with no call to report it at, an entry's own or a task's first, is a stack overflow
/// too, at no place: the engine is not stopped.
#[test]
fn a_first_frame_larger_than_the_stack_is_a_stack_overflow() {
    for text in [
        "fn main() -> u8 { let a: [u8; 20000000] = [0; 20000000]; a[3] }",
        "fn main() -> u8 {
             scope(|s| s.spawn(|| { let a: [u8; 5000000] = [0; 5000000]; a[3] }).join())
         }",
    ] {
        match run(text) {
            Some(Err(Wasm::NoHost(why))) => eprintln!("skipped: {why}"),
            Some(Err(Wasm::Trap(class, file, range, ..))) => {
                assert_eq!(class, TrapClass::StackOverflow, "{text}");
                assert_eq!(
                    (file, range),
                    (0, moddil_syntax::TextRange::default()),
                    "{text}"
                );
            }
            Some(other) => panic!("expected a stack overflow, got {other:?}: {text}"),
            None => {}
        }
    }
}

/// Whether a function returns a status is what the lowering says of it, not its first result's
/// type: one in C's convention that returns a byte has no status to give where its frame has
/// no room, and the engine stops there; one that returns a status asks the runtime for the
/// stack overflow's.
#[test]
fn only_a_function_said_to_return_a_status_returns_the_overflow_s() {
    use cranelift_codegen::cursor::{Cursor, FuncCursor};
    use cranelift_codegen::ir::{self, InstBuilder, types};
    use moddil_native::backend::Returns;
    use wasm_encoder::ValType;

    use crate::clif::{Callee, Env, Op};

    struct NoCalls;
    impl Env for NoCalls {
        fn callee(&mut self, _: cranelift_module::FuncId) -> Result<Callee, String> {
            Err("a call".to_string())
        }
        fn type_index(&mut self, _: &[ValType], _: &[ValType]) -> u32 {
            0
        }
    }
    // `fn() -> i8`, with a frame.
    let mut sig = ir::Signature::new(cranelift_codegen::isa::CallConv::SystemV);
    sig.returns.push(ir::AbiParam::new(types::I8));
    let mut func = ir::Function::with_name_signature(ir::UserFuncName::default(), sig);
    func.create_sized_stack_slot(ir::StackSlotData::new(
        ir::StackSlotKind::ExplicitSlot,
        64,
        0,
    ));
    let block = func.dfg.make_block();
    func.layout.append_block(block);
    let mut cur = FuncCursor::new(&mut func).at_bottom(block);
    let seven = cur.ins().iconst(types::I8, 7);
    cur.ins().return_(&[seven]);
    let asks = |returns| {
        let body = clif::translate(&func, returns, &mut NoCalls).expect("translated");
        body.code
            .iter()
            .any(|op| matches!(op, Op::CallRuntime("moddil_wasm_no_room")))
    };
    assert!(asks(Returns::Status));
    assert!(!asks(Returns::Value));
}

/// `Simd`'s lowering gives 128-bit vectors (`simd.*`): the CLIF's `f32x4` adds, and so the
/// module's `f32x4.add`, with the value the lanes give one by one.
#[test]
fn simd_lanes_are_v128_vectors() {
    let text = "fn main() -> f32 {
        let a: Simd<f32, 8> = Simd::splat(1.5);
        (a + a).sum()
    }";
    let db = Database::default();
    let file = moddil_mir::checked(&db, text);
    let items = moddil_sema::item_tree(&db, file);
    let main = items.main_fn().expect("a main");
    let compiled = compile(&db, file, &[Item::Fn(main)]).expect("compiled to WASM");
    let mut adds = 0;
    for payload in wasmparser::Parser::new(0).parse_all(&compiled.bytes) {
        if let Ok(wasmparser::Payload::CodeSectionEntry(body)) = payload {
            let mut ops = body.get_operators_reader().expect("a body");
            while !ops.eof() {
                if matches!(
                    ops.read().expect("an operator"),
                    wasmparser::Operator::F32x4Add
                ) {
                    adds += 1;
                }
            }
        }
    }
    assert!(adds >= 2, "the lanes added as vectors: {adds} `f32x4.add`s");
    check(text, "24.0");
}

#[test]
fn a_mask_between_a_comparison_and_a_blend_stays_in_a_vector() {
    let text = "fn main() -> i32 {
        let a: Simd<i32, 8> = Simd::from_array([1, 2, 3, 4, 5, 6, 7, 8]);
        let big = a.gt(Simd::splat(2));
        let odd = a.eq(Simd::splat(5)).or(a.eq(Simd::splat(7)));
        let m = big.and(!odd);
        m.blend(a, Simd::splat(0)).sum() * 10 + m.blend(Simd::splat(1), Simd::splat(0)).sum()
    }";
    let db = Database::default();
    let file = moddil_mir::checked(&db, text);
    let items = moddil_sema::item_tree(&db, file);
    let main = items.main_fn().expect("a main");
    let compiled = compile(&db, file, &[Item::Fn(main)]).expect("compiled to WASM");
    let (mut selects, mut moved) = (0, 0);
    for payload in wasmparser::Parser::new(0).parse_all(&compiled.bytes) {
        if let Ok(wasmparser::Payload::CodeSectionEntry(body)) = payload {
            let mut ops = body.get_operators_reader().expect("a body");
            while !ops.eof() {
                match ops.read().expect("an operator") {
                    wasmparser::Operator::V128Bitselect => selects += 1,
                    wasmparser::Operator::I16x8NarrowI32x4S
                    | wasmparser::Operator::I8x16NarrowI16x8S
                    | wasmparser::Operator::I16x8ExtendLowI8x16S
                    | wasmparser::Operator::I32x4ExtendLowI16x8S => moved += 1,
                    _ => {}
                }
            }
        }
    }
    assert!(
        selects >= 2,
        "the lanes blended as vectors: {selects} `v128.bitselect`s"
    );
    assert_eq!(
        moved, 0,
        "the mask kept as lanes, not narrowed to bytes and back"
    );
    check(text, "214");
}

/// Conformance files whose functions have drop flags for parts moved out of, loops over maps
/// and tasks: what the lowering once wrote in the order of a hash map.
const SAME_EVERY_TIME: [&str; 6] = [
    "assert/moves",
    "borrows/operators",
    "collections/maps",
    "concurrency/cancel",
    "ownership/drop",
    "wrappers/methods",
];

/// Each of [`SAME_EVERY_TIME`]'s tests compiled into a module, from nothing: its digest.
fn digests() -> Vec<u64> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let suite = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/2027");
    SAME_EVERY_TIME
        .iter()
        .map(|name| {
            let text = std::fs::read_to_string(suite.join(format!("{name}.moddil")))
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            let db = Database::default();
            let file = moddil_mir::checked(&db, &text);
            let tests = moddil_sema::item_tree(&db, file).tests.len() as u32;
            let items: Vec<Item> = (0..tests).map(Item::Test).collect();
            let compiled = compile(&db, file, &items).expect("compiled to WASM");
            let mut h = DefaultHasher::new();
            compiled.bytes.hash(&mut h);
            h.finish()
        })
        .collect()
}

/// A program compiles to the same bytes every time: each hash map has a seed of its own, so
/// an order taken from one differs from compile to compile.
#[test]
fn a_program_compiles_to_the_same_module_every_time() {
    let first = digests();
    for _ in 0..3 {
        assert_eq!(digests(), first, "compiled again, of {SAME_EVERY_TIME:?}");
    }
}
