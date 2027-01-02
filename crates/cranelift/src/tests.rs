use moddil_mir::TrapClass;
use moddil_sema::{Database, TestId};

use super::*;

/// Runs `main` in `text` natively: its result, or why there is none.
fn run(text: &str) -> Result<String, Native> {
    let db = Database::default();
    let file = moddil_ownership::checked(&db, text);
    let items = moddil_sema::item_tree(&db, file);
    let main = items.main_fn().expect("a main");
    run_main(&db, file, main, Vec::new(), Options::default()).map(|(shown, _)| shown)
}

fn value(text: &str) -> String {
    run(text).expect("a value")
}

fn trap(text: &str) -> TrapClass {
    match run(text) {
        Err(Native::Trap(class, ..)) => class,
        other => panic!("expected a trap, got {other:?}"),
    }
}

/// The line (from 0) of `text` a trap is at.
fn trap_line(text: &str) -> usize {
    match run(text) {
        Err(Native::Trap(_, _, range, ..)) => text[..range.start as usize].matches('\n').count(),
        other => panic!("expected a trap, got {other:?}"),
    }
}

#[test]
fn arithmetic() {
    assert_eq!(value("fn main() -> int { 1 + 2 * 3 - 4 }"), "3");
    assert_eq!(value("fn main() -> int { let a = -7; a / 2 }"), "-3");
    assert_eq!(value("fn main() -> int { let a = -7; a % 2 }"), "-1");
    assert_eq!(value("fn main() -> int { let a = -8; a >> 1 }"), "-4");
    assert_eq!(value("fn main() -> int { let a = 6; a & 3 | 8 ^ 1 }"), "11");
    assert_eq!(
        value("fn main() -> bool { let a = 3; a < 4 && !(a == 5) }"),
        "true"
    );
}

#[test]
fn overflow_and_division_trap() {
    assert_eq!(
        trap("fn f(a: int) -> int { a + 1 } fn main() -> int { f(9223372036854775807) }"),
        TrapClass::Overflow
    );
    assert_eq!(
        trap("fn f(a: int, b: int) -> int { a / b } fn main() -> int { f(1, 0) }"),
        TrapClass::DivisionByZero
    );
    assert_eq!(
        trap("fn main() -> int { let a = 1; let b = 64; a << b }"),
        TrapClass::Overflow
    );
}

#[test]
fn sized_integers_and_floats() {
    assert_eq!(value("fn main() -> u8 { let a: u8 = 250; a +% 10 }"), "4");
    assert_eq!(
        trap("fn main() -> u8 { let a: u8 = 250; a + 10 }"),
        TrapClass::Overflow
    );
    assert_eq!(value("fn main() -> i8 { let a: i8 = -128; a / 3 }"), "-42");
    assert_eq!(
        value("fn main() -> u128 { let a: u128 = 1; a << 100 }"),
        "1267650600228229401496703205376"
    );
    assert_eq!(
        value("fn main() -> f64 { let a = 0.1; a * 3.0 }"),
        "0.30000000000000004"
    );
    assert_eq!(
        value("fn main() -> f32 { let a: f32 = 7.5; a % 2.0 }"),
        "1.5"
    );
    assert_eq!(
        value("fn main() -> int { let a: u8 = 200; let b: int = a; b + 1 }"),
        "201"
    );
}

#[test]
fn calls_and_recursion() {
    let fib = "fn fib(n: int) -> int { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }
               fn main() -> int { fib(20) }";
    assert_eq!(value(fib), "6765");
    assert_eq!(
        trap("fn down(n: int) -> int { down(n + 1) }  fn main() -> int { down(0) }"),
        TrapClass::StackOverflow
    );
    assert_eq!(
        trap("fn f(a: int) -> int { a * a }  fn main() -> int { f(4294967296) }"),
        TrapClass::Overflow
    );
}

#[test]
fn loops() {
    assert_eq!(
        value(
            "fn main() -> int { let mut s = 0; let mut i = 0; while i < 10 { s += i; i += 1; } s }"
        ),
        "45"
    );
}

#[test]
fn a_dyn_borrow_becomes_one_of_a_later_supertrait() {
    // Its vtable for `B` is the word after `C`'s methods (`type.dyn.coerce.1`).
    assert_eq!(
        value(
            "trait A { fn a(&self) -> int; }  trait B { fn b(&self) -> int; }  trait C: A + B {}
             struct S;  impl A for S { fn a(&self) -> int { 1 } }  impl B for S { fn b(&self) -> int { 2 } }  impl C for S {}
             fn second(x: &dyn B) -> int { x.b() }  fn via(c: &dyn C) -> int { second(c) }
             fn main() -> int { via(&S) }"
        ),
        "2"
    );
}

#[test]
fn structs_tuples_and_arrays() {
    assert_eq!(
        value(
            "struct P { x: int, y: bool }  fn main() -> int { let p = P { x: 4, y: true }; if p.y { p.x } else { 0 } }"
        ),
        "4"
    );
    assert_eq!(
        value("fn main() -> (int, bool) { (3, false) }"),
        "(3, false)"
    );
    assert_eq!(
        value("struct P { x: u8, y: int, z: u8 }  fn main() -> P { P { x: 1, y: 2, z: 3 } }"),
        "P { x: 1, y: 2, z: 3 }"
    );
    assert_eq!(
        value("fn main() -> int { let mut a = [1, 2, 3]; a[1] = 20; a[0] + a[1] + a[2] }"),
        "24"
    );
    assert_eq!(value("fn main() -> [int; 3] { [7; 3] }"), "[7, 7, 7]");
    assert_eq!(
        trap("fn at(a: [int; 3], i: int) -> int { a[i] } fn main() -> int { at([1, 2, 3], 3) }"),
        TrapClass::IndexOutOfBounds
    );
}

#[test]
fn enums_and_match() {
    let shape = "enum Shape { Circle(int), Rect(int, int), Empty }
        fn area(s: Shape) -> int { match s { Shape::Circle(r) => 3 * r * r, Shape::Rect(w, h) => w * h, Shape::Empty => 0 } }";
    assert_eq!(
        value(&format!(
            "{shape} fn main() -> int {{ area(Shape::Rect(2, 5)) + area(Shape::Circle(1)) }}"
        )),
        "13"
    );
    assert_eq!(
        value(&format!(
            "{shape} fn main() -> Shape {{ Shape::Rect(2, 5) }}"
        )),
        "Shape::Rect(2, 5)"
    );
    assert_eq!(
        value("fn main() -> Option<bool> { Some(false) }"),
        "Some(false)"
    );
    assert_eq!(value("fn main() -> Option<bool> { None }"), "None");
    assert_eq!(
        value("fn f(x: Option<Option<bool>>) -> int { match x { None => 0, Some(None) => 1, Some(Some(b)) => if b { 3 } else { 2 } } }
               fn main() -> int { f(None) * 100 + f(Some(None)) * 10 + f(Some(Some(true))) }"),
        "13"
    );
}

#[test]
fn borrows() {
    assert_eq!(
        value(
            "fn bump(x: &mut int) { *x += 1; }  fn main() -> int { let mut n = 1; bump(&mut n); bump(&mut n); n }"
        ),
        "3"
    );
    assert_eq!(
        value(
            "struct P { x: int, y: int }  fn sum(p: &P) -> int { p.x + p.y }  fn main() -> int { let p = P { x: 2, y: 3 }; sum(&p) }"
        ),
        "5"
    );
    assert_eq!(
        value(
            "fn first(o: &Option<int>) -> int { match o { Some(x) => *x, None => -1 } }  fn main() -> int { let o = Some(9); first(&o) }"
        ),
        "9"
    );
}

#[test]
fn large_values_cross_calls() {
    let big = "struct Big { a: int, b: int, c: int, d: int }
        fn make(n: int) -> Big { Big { a: n, b: n + 1, c: n + 2, d: n + 3 } }
        fn total(b: Big) -> int { b.a + b.b + b.c + b.d }";
    assert_eq!(
        value(&format!("{big} fn main() -> int {{ total(make(10)) }}")),
        "46"
    );
    assert_eq!(
        value(&format!("{big} fn main() -> Big {{ make(1) }}")),
        "Big { a: 1, b: 2, c: 3, d: 4 }"
    );
}

#[test]
fn generic_functions() {
    assert_eq!(
        value("fn id<T>(x: T) -> T { x }  fn main() -> (int, bool) { (id(3), id(true)) }"),
        "(3, true)"
    );
}

#[test]
fn traits_static_and_dyn() {
    let shapes = "trait Shape { fn area(&self) -> int; fn twice(&self) -> int { self.area() * 2 } }
        trait Named: Shape { fn id(&self) -> int; }
        struct Sq { s: int }
        impl Shape for Sq { fn area(&self) -> int { self.s * self.s } }
        impl Named for Sq { fn id(&self) -> int { 7 } }
        fn total<T: Shape>(x: &T) -> int { x.twice() }
        fn by_dyn(x: &dyn Shape) -> int { x.area() }
        fn named(n: &dyn Named) -> int { n.id() * 100 + by_dyn(n) }";
    assert_eq!(
        value(&format!(
            "{shapes} fn main() -> int {{ total(&Sq {{ s: 3 }}) }}"
        )),
        "18"
    );
    assert_eq!(
        value(&format!(
            "{shapes} fn main() -> int {{ by_dyn(&Sq {{ s: 4 }}) }}"
        )),
        "16"
    );
    assert_eq!(
        value(&format!(
            "{shapes} fn main() -> int {{ named(&Sq {{ s: 2 }}) }}"
        )),
        "704"
    );
}

#[test]
fn slices_and_text() {
    assert_eq!(
        value("fn sum(xs: &[int]) -> int { let mut t = 0; let mut i = 0; while i < xs.len() { t += xs[i]; i += 1; } t }
               fn main() -> int { let a = [1, 2, 3, 4]; sum(&a) + sum(&a[1..3]) }"),
        "15"
    );
    assert_eq!(
        value("fn eq(x: &[int], y: &[int]) -> bool { x == y }
               fn main() -> (bool, bool) { let a = [1, 2, 3]; let b = [1, 2]; (eq(&a, &b), eq(&a[0..2], &b)) }"),
        "(false, true)"
    );
    assert_eq!(value(r#"fn main() -> int { "naïve".len() }"#), "6");
    assert_eq!(value(r#"fn main() -> &str { "hi" }"#), "\"hi\"");
    assert_eq!(
        value(
            r#"fn yes(s: &str) -> bool { match s { "y" | "yes" => true, _ => false } }  fn main() -> bool { yes("yes") && !yes("no") }"#
        ),
        "true"
    );
    assert_eq!(
        trap(
            "fn at(s: &[int], i: int) -> int { s[i] } fn main() -> int { let a = [1, 2, 3]; at(&a[0..2], 2) }"
        ),
        TrapClass::IndexOutOfBounds
    );
}

#[test]
fn float_functions() {
    assert_eq!(value("fn main() -> f64 { 9.0.sqrt() }"), "3.0");
    assert_eq!(value("fn main() -> bool { (0.0 / 0.0).is_nan() }"), "true");
}

#[test]
fn vectors_strings_and_boxes() {
    assert_eq!(
        value(
            "fn main() -> Vec<int> { let mut v = Vec::new(); let mut i = 0; while i < 50 { v.push(i); i += 1; } v.pop(); v.remove(0); v.insert(0, 100); let mut w = Vec::new(); w.push(v.len()); w.push(v[0]); w }"
        ),
        "[49, 100]"
    );
    assert_eq!(
        value(
            r#"fn main() -> Vec<String> { let mut v = Vec::new(); v.push("a".to_string()); v.push(String::from_str("a string long enough for the heap")); v }"#
        ),
        r#"["a", "a string long enough for the heap"]"#
    );
    assert_eq!(
        value("fn main() -> int { let b = Box::new(41); *b + 1 }"),
        "42"
    );
    assert_eq!(
        value("trait Shape { fn area(&self) -> int; }  struct Sq { s: int }  impl Shape for Sq { fn area(&self) -> int { self.s * self.s } }
               fn main() -> int { let b: Box<dyn Shape> = Box::new(Sq { s: 3 }); let mut v = Vec::new(); v.push(b); v[0].area() }"),
        "9"
    );
    assert_eq!(
        trap("fn main() -> int { let mut v = Vec::from_array([1]); v.remove(1) }"),
        TrapClass::IndexOutOfBounds
    );
}

/// Values of no size are there once counted: filling a vector with them takes no time.
#[test]
fn a_vector_of_values_of_no_size_is_filled_at_once() {
    let text =
        "fn main() -> int { let v: Vec<()> = Vec::filled((), 9223372036854775807); v.len() }";
    assert_eq!(value(text), "9223372036854775807");
}

#[test]
fn drops_run_in_order_and_once() {
    // Each destructor traps when armed: which line traps says which value was dropped first.
    let guards =
        "struct A { armed: bool }  impl Drop for A { fn drop(self) { assert(!self.armed); } }
        struct B { armed: bool }  impl Drop for B { fn drop(self) { assert(!self.armed); } }";
    // The last declared first.
    assert_eq!(
        trap_line(&format!(
            "{guards}
fn main() {{ let a = A {{ armed: true }}; let b = B {{ armed: true }}; }}"
        )),
        1
    );
    // A moved value is dropped where it goes, once.
    assert_eq!(
        value(&format!("{guards}
fn keep(a: A) -> A {{ a }}  fn main() -> int {{ let a = A {{ armed: false }}; let b = keep(a); let c = b; 3 }}")),
        "3"
    );
    // A part moved out of is not dropped with the rest.
    assert_eq!(
        trap_line(&format!("{guards}
struct P {{ a: A, b: B }}  fn main() {{ let p = P {{ a: A {{ armed: false }}, b: B {{ armed: true }} }}; let a = p.a; }}")),
        1
    );
}

#[test]
fn closures_called_every_way() {
    assert_eq!(
        value(
            "fn apply<F: Fn(int) -> int>(f: F, x: int) -> int { f(x) }  fn main() -> int { let k = 10; apply(|x| x + k, 5) }"
        ),
        "15"
    );
    assert_eq!(
        value(
            "fn main() -> int { let mut n = 0; let mut inc = |by: int| { n += by; }; inc(2); inc(3); n }"
        ),
        "5"
    );
    assert_eq!(
        value(
            "fn main() -> int { let v = Vec::from_array([1, 2, 3]); let f = || { let w = v; w.len() }; f() }"
        ),
        "3"
    );
    assert_eq!(
        value(
            "fn counter() -> impl FnMut() -> int { let mut n = 0; || { n += 1; n } }  fn main() -> int { let mut c = counter(); c(); c() }"
        ),
        "2"
    );
    assert_eq!(
        value(
            "fn main() -> int { let f: Box<dyn Fn(int) -> int> = Box::new(|x| x * 3); let g: Box<dyn FnOnce() -> int> = Box::new(|| 7); f(4) + g() }"
        ),
        "19"
    );
}

#[test]
fn everything_allocated_is_freed() {
    // Values that own memory, moved about and dropped: a leak would be `Native::Leak`.
    assert!(run("fn main() -> int {
            let mut v = Vec::new();
            let mut i = 0;
            while i < 20 { v.push(String::from_str(\"a string long enough for the heap\")); i += 1; }
            let w = v;
            let b = Box::new(w);
            let f = || { let x = b; x.len() };
            f()
        }")
    .is_ok());
}

/// Runs `text`'s one test natively: what it observed, and how it ended.
fn run_one_test(text: &str) -> (Vec<String>, Result<(), Native>) {
    let db = Database::default();
    let file = moddil_ownership::checked(&db, text);
    let (observed, result) = run_test(&db, file, TestId::new(0), Options::default());
    (observed.into_iter().map(|(_, _, v)| v).collect(), result)
}

const ERRORS: &str = "struct Missing { k: int }  struct Other;
    fn f(x: int) -> int with fail(Missing | Other) {
        if x == 0 { fail(Missing { k: 3 }) }
        if x == 1 { fail(Other) }
        x
    }
    fn g(x: int) -> int with fail(Missing | Other) { f(x)? + 1 }
    fn only(x: int) -> int with fail(Missing) { if x == 0 { fail(Missing { k: 8 }) } x }
    fn wider(x: int) -> int with fail(Missing | Other) { only(x)? }\n";

#[test]
fn errors_propagate_and_are_caught() {
    let catch = |call: &str| {
        value(&format!(
            "{ERRORS} fn main() -> int {{ try {{ {call}? }} catch {{ Missing {{ k }} => k, Other => 9 }} }}"
        ))
    };
    assert_eq!(catch("g(0)"), "3");
    assert_eq!(catch("g(1)"), "9");
    assert_eq!(catch("g(5)"), "6");
    // An error of a smaller set goes into a larger one as it is.
    assert_eq!(catch("wider(0)"), "8");
    // Through a closure.
    assert_eq!(
        value(&format!(
            "{ERRORS} fn main() -> int {{ let h = |x: int| f(x)?; try {{ h(1)? }} catch {{ Missing {{ k }} => k, Other => 9 }} }}"
        )),
        "9"
    );
}

#[test]
fn an_error_leaving_a_test_is_reported_where_it_is_raised() {
    let (_, result) = run_one_test(&format!("{ERRORS}test \"t\" {{ g(1)?; }}"));
    let Err(Native::Failed(_, range, error, ..)) = result else {
        panic!("expected an error, got {result:?}");
    };
    assert_eq!(error, "Other");
    let text = format!("{ERRORS}test \"t\" {{ g(1)?; }}");
    assert_eq!(&text[range.start as usize..range.end as usize], "g(1)");
}

#[test]
fn an_error_said_not_to_happen_traps() {
    let (observed, result) = run_one_test(&format!(
        "{ERRORS}test \"t\" {{ f(3) ?! \"3 is fine\" // => 3\n; f(0) ?! \"oops\"; }}"
    ));
    assert_eq!(observed, vec!["3"]);
    assert!(matches!(result, Err(Native::Trap(..))), "{result:?}");
}

#[test]
fn conversions_and_text() {
    assert_eq!(
        value("fn main() -> Option<i8> { 300.checked_to::<i8>() }"),
        "None"
    );
    assert_eq!(value("fn main() -> i8 { 300.truncate::<i8>() }"), "44");
    assert_eq!(value("fn main() -> u8 { (-5).saturate::<u8>() }"), "0");
    assert_eq!(
        value(
            "fn main() -> (Option<int>, Option<int>) { (7.5.checked_to::<int>(), 7.0.checked_to::<int>()) }"
        ),
        "(None, Some(7))"
    );
    assert_eq!(
        value("fn main() -> int { let x: f64 = 3.25; x.text().len() }"),
        "4"
    );
    assert_eq!(
        value("fn main() -> String { String::from_str((-17).text()) }"),
        "\"-17\""
    );
    assert_eq!(
        value(r#"fn main() -> String { String::from_str("a\"b".quoted_text()) }"#),
        r#""\"a\\\"b\"""#
    );
}

#[test]
fn const_items_and_the_log() {
    assert_eq!(
        value(
            "const fn square(x: int) -> int { x * x }  const LIMIT: int = square(12);  fn main() -> int { LIMIT + LIMIT }"
        ),
        "288"
    );
    assert_eq!(
        value("fn main() -> int { let n = 6; log.info(fmt\"total {n}\"); n }"),
        "6"
    );
}

#[test]
fn tasks_run_in_turn_and_join() {
    assert_eq!(
        value(
            "fn main() -> int { scope(|s| { let a = s.spawn(|| 20); let b = s.spawn(|| 22); a.join() + b.join() }) }"
        ),
        "42"
    );
    // Values go through a channel in order, and `None` once its senders are gone.
    assert_eq!(
        value(
            "fn main() -> Vec<int> {
            let (tx, rx) = channel::<int>(1);
            let mut got = Vec::new();
            scope(|s| {
                s.spawn(|| { let tx = tx; tx.send(1)?! \"alive\"; tx.send(2)?! \"alive\"; });
                loop { match rx.recv() { Some(v) => got.push(v), None => break } }
            });
            got
        }"
        ),
        "[1, 2]"
    );
}

#[test]
fn select_stop_and_deadlock() {
    assert_eq!(
        value(
            "fn main() -> Option<int> {
            let (atx, arx) = channel::<int>(1);
            let (btx, brx) = channel::<int>(1);
            atx.send(1)?! \"alive\";
            btx.send(2)?! \"alive\";
            select { x = brx.recv() => x, y = arx.recv() => y }
        }"
        ),
        "Some(2)"
    );
    assert_eq!(
        trap("fn main() -> Option<int> { let (tx, rx) = channel::<int>(1); rx.recv() }"),
        TrapClass::Deadlock
    );
}

/// The values an `assert` shows are of the trap that ended the run, not of one contained before it.
#[test]
fn a_trap_shows_no_other_assert_s_values() {
    let parts = |body: &str| {
        let (_, result) = run_one_test(&format!(
            "struct Loud {{ n: int }}
            impl Drop for Loud {{ fn drop(self) {{ let v: Vec<int> = [1]; v[self.n]; }} }}
            fn check(a: int) {{ assert(a == 1); }}
            test \"t\" {{ {body} }}"
        ));
        let Err(Native::Trap(class, _, _, parts, ..)) = result else {
            panic!("expected a trap, got {result:?}");
        };
        let values = parts.into_iter().filter_map(|(_, v)| v);
        (class, values.collect::<Vec<_>>())
    };
    assert_eq!(
        parts(
            "let r = try { scope(|s| { let l = Loud { n: 7 }; check(2); }, isolate: true)? }; r.is_ok();"
        ),
        (TrapClass::IndexOutOfBounds, vec![])
    );
    let (class, values) =
        parts("let r = try { scope(|s| check(2), isolate: true)? }; r.is_ok(); check(3);");
    assert_eq!(class, TrapClass::Assertion);
    assert!(values.contains(&"3".to_string()), "{values:?}");
    assert!(!values.contains(&"2".to_string()), "{values:?}");
}

#[test]
fn cancellation_unwinds_and_isolation_catches_traps() {
    // A failing body cancels its task, whose cleanup runs.
    assert_eq!(
        value(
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
            }"
        ),
        "(-3, true)"
    );
    // A trap in an isolated scope fails it with `Trapped`.
    assert_eq!(
        value(
            "fn main() -> String {
            let r = try { scope(|s| { let v = Vec::from_array([1]); v[3] }, isolate: true)? };
            match r { Ok(_) => String::new(), Err(t) => t.class }
        }"
        ),
        "\"index out of bounds\""
    );
}

/// Unwinding leaves frames by an exception, found through the tables: each frame's cleanup
/// runs on the way, and the stack of calls is as it was where it lands.
#[test]
fn unwinding_runs_each_frames_cleanup_and_ends_its_calls() {
    // A trap deep in an isolated scope runs each frame's `defer`.
    assert_eq!(
        value(
            "fn deep(n: int, big: int, count: &mut int) -> int {
                defer { *count += 1; }
                if n == 0 { big * 2 } else { deep(n - 1, big, count) + 1 }
            }
            fn main() -> (bool, int) {
                let mut count = 0;
                let r = try { scope(|s| deep(50, 9223372036854775807, &mut count), isolate: true)? };
                (r.is_err(), count)
            }"
        ),
        "(true, 51)"
    );
    // An `escape` lands in the function it escapes to, the calls it left over: many more times
    // than a run may go calls deep.
    assert_eq!(
        value(
            "fn visit(v: &Vec<int>, f: impl Fn(int)) { for x in v { f(*x); } }
            fn find(v: &Vec<int>) -> int { visit(v, |x| if x > 1 { escape x }); 0 }
            fn main() -> int {
                let v: Vec<int> = [1, 2, 3];
                let mut n = 0;
                let mut i = 0;
                while i < 30000 { n += find(&v); i += 1; }
                n
            }"
        ),
        "60000"
    );
}

#[test]
fn anonymous_impls_error_set_methods_and_the_last_built_ins() {
    assert_eq!(
        value("trait Time { fn now(&self) -> int; fn later(&self, by: int) -> int { self.now() + by } }
            fn through(t: &dyn Time) -> int { t.later(5) }
            fn main() -> int { let k = 10; let fixed = impl Time { fn now(&self) -> int { k } }; through(&fixed) + fixed.now() }"),
        "25"
    );
    assert_eq!(
        value("struct Missing;  struct Bad;
            trait Answer { fn answer(self) -> int; }
            impl Answer for Missing { fn answer(self) -> int { 404 } }
            impl Answer for Bad { fn answer(self) -> int { 400 } }
            fn lookup(x: int) -> int with fail(Missing | Bad) { if x == 0 { fail(Bad) } x }
            fn serve<F: Fn(int) -> int>(f: F, x: int) -> int where F::Fails: Answer { try { f(x)? } catch { e => e.answer() } }
            fn main() -> int { serve(lookup, 0) }"),
        "400"
    );
    assert_eq!(
        value(
            "type Port = int where self >= 1024;  fn next(p: Port) -> int { p + 1 }  fn main() -> int { next(2000) }"
        ),
        "2001"
    );
    assert_eq!(
        value(
            "fn main() -> (Option<char>, Option<char>) { (char::from_code(65), char::from_code(0xD800)) }"
        ),
        "(Some('A'), None)"
    );
    assert_eq!(
        value(r#"fn main() -> String { String::from_str("  Hi  ".trim().upper_text()) }"#),
        r#""HI""#
    );
}

/// A release build's object has line tables: `main`'s code maps back to its lines (ELF only; a
/// Mach-O's are read through `dsymutil`, and a COFF has none yet).
#[cfg(target_os = "linux")]
#[test]
fn a_release_object_has_line_tables() {
    use object::{Object, ObjectSection};
    let text = "fn twice(n: int) -> int {\n    n * 2\n}\nfn main() {\n    let x = twice(21);\n}\n";
    let db = Database::default();
    let file = Program::single(&db, "lines.moddil".to_string(), text.to_string());
    let items = moddil_sema::item_tree(&db, file);
    let main = items.main_fn().expect("a main");
    let bytes = build_object(
        &db,
        file,
        main,
        Build {
            release: true,
            ..Build::default()
        },
    )
    .expect("an object");
    let obj = object::File::parse(&*bytes).expect("an object to read");
    let load = |id: gimli::SectionId| -> Result<std::borrow::Cow<'_, [u8]>, gimli::Error> {
        Ok(obj
            .section_by_name(id.name())
            .and_then(|s| s.uncompressed_data().ok())
            .unwrap_or_default())
    };
    let dwarf = gimli::DwarfSections::load(load).expect("its DWARF");
    let dwarf = dwarf.borrow(|s| gimli::EndianSlice::new(s, gimli::RunTimeEndian::Little));
    let mut lines = std::collections::BTreeSet::new();
    let mut units = dwarf.units();
    while let Some(header) = units.next().expect("a unit") {
        let unit = dwarf.unit(header).expect("a unit");
        let Some(program) = unit.line_program.clone() else {
            continue;
        };
        let mut rows = program.rows();
        while let Some((_, row)) = rows.next_row().expect("a row") {
            if let Some(l) = row.line() {
                lines.insert(l.get());
            }
        }
    }
    // `twice`'s body (line 2) and `main`'s (line 5).
    assert!(lines.contains(&2) && lines.contains(&5), "{lines:?}");
}

/// The runtime's calls for a failed check (to record the trap, and to throw it) are in blocks
/// the checks of one statement share, where lines are kept: the blocks' code has that
/// statement's line, in a function with checks in several places too, not that of whichever
/// statement was lowered last. A return the body's end makes has the line of the code before
/// it.
#[cfg(target_os = "linux")]
#[test]
fn a_trap_path_has_its_statements_line() {
    use object::{Object, ObjectSection};
    let text = "// Lines.\nfn one(a: int, b: int) -> int {\n    a - b\n}\n\
                fn two(a: int, b: int) -> int {\n    let x = a - b;\n    let y = b - a;\n    \
                x - y\n}\nfn main() {\n    let x = one(4, 2) + two(4, 2);\n}\n";
    let db = Database::default();
    let file = Program::single(&db, "lines.moddil".to_string(), text.to_string());
    let items = moddil_sema::item_tree(&db, file);
    let main = items.main_fn().expect("a main");
    let bytes = build_object(
        &db,
        file,
        main,
        Build {
            release: true,
            ..Build::default()
        },
    )
    .expect("an object");
    let obj = object::File::parse(&*bytes).expect("an object to read");
    let load = |id: gimli::SectionId| -> Result<std::borrow::Cow<'_, [u8]>, gimli::Error> {
        Ok(obj
            .section_by_name(id.name())
            .and_then(|s| s.uncompressed_data().ok())
            .unwrap_or_default())
    };
    let dwarf = gimli::DwarfSections::load(load).expect("its DWARF");
    let dwarf = dwarf.borrow(|s| gimli::EndianSlice::new(s, gimli::RunTimeEndian::Little));
    // Each function's rows' lines, in the order of its code (0 for none).
    let mut fns: Vec<Vec<u64>> = Vec::new();
    let mut units = dwarf.units();
    while let Some(header) = units.next().expect("a unit") {
        let unit = dwarf.unit(header).expect("a unit");
        let Some(program) = unit.line_program.clone() else {
            continue;
        };
        let mut rows = program.rows();
        let mut lines = Vec::new();
        while let Some((_, row)) = rows.next_row().expect("a row") {
            if row.end_sequence() {
                fns.push(std::mem::take(&mut lines));
            } else {
                lines.push(row.line().map_or(0, std::num::NonZero::get));
            }
        }
    }
    let of = |line: u64| {
        fns.iter()
            .find(|f| f.contains(&line))
            .unwrap_or_else(|| panic!("no function has line {line}: {fns:?}"))
    };
    let (one, two) = (of(3), of(6));
    // Its check's blocks have the check's line; a path that a cleanup shares may have the
    // function's.
    assert!(one.iter().all(|&l| l == 2 || l == 3), "{one:?}");
    // Each statement's blocks follow the body's code, in the order they were jumped to: the
    // rows end with the lines of the three checks, each a statement's own.
    assert!(
        [6, 7, 8].iter().all(|l| two.contains(l)) && two.ends_with(&[6]),
        "{two:?}"
    );
    // No code is of the file's first line, as code of no place was.
    assert!(two.iter().all(|l| (5..=9).contains(l)), "{two:?}");
}

/// The lines of the calls that record a trap (`moddil_rt_trap` and its like) in the function
/// whose symbol is `name`, in an ELF object `bytes` with line tables: for each call, the line
/// of the row its address is in, which is the line a debugger shows for the frame that
/// trapped. With how many such calls the function has.
fn trap_calls(bytes: &[u8], name: &str) -> (Vec<u64>, usize) {
    use object::{Object, ObjectSection, ObjectSymbol, RelocationTarget};
    let obj = object::File::parse(bytes).expect("an object to read");
    let named = |target: RelocationTarget| match target {
        RelocationTarget::Symbol(k) => obj
            .symbol_by_index(k)
            .ok()
            .filter(|s| s.kind() != object::SymbolKind::Section)
            .and_then(|s| s.name().ok().map(str::to_string)),
        _ => None,
    };
    // Each sequence of the line table begins at a function's symbol: which, in their order.
    let lines = obj.section_by_name(".debug_line").expect("line tables");
    let mut starts: Vec<(u64, String)> = lines
        .relocations()
        .filter_map(|(at, r)| Some((at, named(r.target())?)))
        .collect();
    starts.sort();
    let load = |id: gimli::SectionId| -> Result<std::borrow::Cow<'_, [u8]>, gimli::Error> {
        Ok(obj
            .section_by_name(id.name())
            .and_then(|s| s.uncompressed_data().ok())
            .unwrap_or_default())
    };
    let dwarf = gimli::DwarfSections::load(load).expect("its DWARF");
    let dwarf = dwarf.borrow(|s| gimli::EndianSlice::new(s, gimli::RunTimeEndian::Little));
    // Each sequence's rows: an offset in its function, and the line from there.
    let mut fns: Vec<Vec<(u64, u64)>> = Vec::new();
    let mut units = dwarf.units();
    while let Some(header) = units.next().expect("a unit") {
        let unit = dwarf.unit(header).expect("a unit");
        let Some(program) = unit.line_program.clone() else {
            continue;
        };
        let mut rows = program.rows();
        let mut seq = Vec::new();
        while let Some((_, row)) = rows.next_row().expect("a row") {
            if row.end_sequence() {
                fns.push(std::mem::take(&mut seq));
            } else {
                seq.push((row.address(), row.line().map_or(0, std::num::NonZero::get)));
            }
        }
    }
    assert_eq!(fns.len(), starts.len(), "a sequence a function");
    let k = starts
        .iter()
        .position(|(_, n)| n == name)
        .unwrap_or_else(|| panic!("no lines for `{name}`: {starts:?}"));
    let rows = &fns[k];
    let f = obj
        .symbols()
        .find(|s| s.name() == Ok(name))
        .expect("the function's symbol");
    let text = obj
        .section_by_index(f.section_index().expect("its section"))
        .expect("its section");
    let mut found = Vec::new();
    for (at, r) in text.relocations() {
        let inside = at >= f.address() && at < f.address() + f.size();
        let trap = named(r.target()).is_some_and(|n| n.starts_with("moddil_rt_trap"));
        if inside && trap && !second_of_a_pair(&r) {
            let offset = at - f.address();
            let row = rows.iter().rev().find(|(from, _)| *from <= offset);
            found.push(row.expect("a row for the call").1);
        }
    }
    let calls = found.len();
    found.sort_unstable();
    found.dedup();
    (found, calls)
}

/// Whether `r` is the second relocation of one use of a symbol: AArch64 takes a function's
/// address from the GOT in two instructions (`adrp`, `ldr`), each with a relocation of its
/// own, so a call there is two relocations and one elsewhere.
fn second_of_a_pair(r: &object::Relocation) -> bool {
    matches!(
        r.flags(),
        object::RelocationFlags::Elf {
            r_type: object::elf::R_AARCH64_LD64_GOT_LO12_NC
        }
    )
}

/// In an object with line tables, each statement that can trap has its own call of the
/// runtime, at its own line: a debugger stopped there (`break moddil_rt_trap`) shows the
/// statement that failed, not another of the function's. Without line tables a function's
/// checks share one call. (An ELF object, for Linux, whatever this machine is.)
#[test]
fn a_trap_is_recorded_from_its_statements_line() {
    let text = "// Lines.\nfn one(a: int, b: int) -> int {\n    a - b\n}\n\
                fn two(a: int, b: int) -> int {\n    let x = a - b;\n    let y = b - a;\n    \
                x - y\n}\nfn main() {\n    let x = one(4, 2) + two(4, 2);\n}\n";
    let db = Database::default();
    let file = Program::single(&db, "lines.moddil".to_string(), text.to_string());
    let items = moddil_sema::item_tree(&db, file);
    let main = items.main_fn().expect("a main");
    let mut target = TargetSpec::host();
    target.target.os = moddil_syntax::target::Os::Linux;
    target.env = moddil_layout::target::Env::Gnu;
    let build = |release: bool| {
        build_object(
            &db,
            file,
            main,
            Build {
                target,
                release,
                ..Build::default()
            },
        )
        .expect("an object")
    };
    let bytes = build(true);
    assert_eq!(trap_calls(&bytes, "_M.one"), (vec![3], 1));
    assert_eq!(trap_calls(&bytes, "_M.two"), (vec![6, 7, 8], 3));
    assert_eq!(trap_calls(&bytes, "_M.main"), (vec![11], 1));
    // Without line tables, one call for the three checks.
    use object::{Object, ObjectSection, ObjectSymbol};
    let bytes = build(false);
    let obj = object::File::parse(&*bytes).expect("an object to read");
    let two = obj
        .symbols()
        .find(|s| s.name() == Ok("_M.two"))
        .expect("its symbol");
    let text = obj
        .section_by_index(two.section_index().expect("its section"))
        .expect("its section");
    let calls = text
        .relocations()
        .filter(|(at, r)| {
            let object::RelocationTarget::Symbol(k) = r.target() else {
                return false;
            };
            let name = obj.symbol_by_index(k).ok().and_then(|s| s.name().ok());
            (two.address()..two.address() + two.size()).contains(at)
                && name.is_some_and(|n| n.starts_with("moddil_rt_trap"))
                && !second_of_a_pair(r)
        })
        .count();
    assert_eq!(calls, 1);
}

/// An object's functions have their instances' names (`moddil-mir`'s `symbol`): a function,
/// and a generic one once for each type it is used with.
#[test]
fn an_object_names_its_instances() {
    use object::{Object, ObjectSymbol};
    let text = "fn id<T>(x: T) -> T { x }\nfn twice(n: int) -> int { n * 2 }\n\
                fn main() { assert(id(true) && twice(id(2)) == 4); }\n";
    let db = Database::default();
    let file = Program::single(&db, "names.moddil".to_string(), text.to_string());
    let items = moddil_sema::item_tree(&db, file);
    let main = items.main_fn().expect("a main");
    let bytes = build_object(&db, file, main, Build::default()).expect("an object");
    let obj = object::File::parse(&*bytes).expect("an object to read");
    let names: Vec<String> = obj
        .symbols()
        .filter_map(|s| s.name().ok().map(|n| n.trim_start_matches('_').to_string()))
        .filter(|n| n.starts_with("M."))
        .collect();
    for wanted in ["M.main", "M.twice", "M.id$int$", "M.id$bool$"] {
        assert!(
            names
                .iter()
                .any(|n| n == wanted || (wanted.ends_with('$') && n.starts_with(wanted))),
            "`{wanted}` is not among {names:?}"
        );
    }
}

/// The processor features Cranelift generates code for with `spec`, by its settings' names.
fn cpu_flags(spec: &TargetSpec) -> Vec<String> {
    let isa = lower::isa(spec, true).expect("a code generator for the host");
    let mut on: Vec<String> = isa
        .isa_flags()
        .iter()
        .filter(|v| v.as_bool() == Some(true))
        .map(|v| v.name.to_string())
        .collect();
    on.sort();
    on
}

/// A build is for its target's baseline processor, whatever the machine building it has: on
/// x86-64, x86-64-v2 (Cranelift's own preset of that name), without AVX, FMA, BMI or LZCNT.
/// `+native` is this machine's processor instead, as code run in process is compiled for.
#[test]
fn a_build_is_for_the_baseline_processor() {
    use cranelift_codegen::settings::{self, Configurable};
    let host = TargetSpec::host();
    let baseline = cpu_flags(&host);
    assert_eq!(
        baseline,
        cpu_flags(&host.release()),
        "a release build's too"
    );
    if cfg!(target_arch = "x86_64") {
        assert_eq!(
            baseline,
            [
                "has_cmpxchg16b",
                "has_popcnt",
                "has_sse3",
                "has_sse41",
                "has_sse42",
                "has_ssse3"
            ]
        );
        let mut preset =
            cranelift_codegen::isa::lookup_by_name(&host.triple()).expect("the host's");
        preset.enable("x86-64-v2").expect("Cranelift's preset");
        let preset = preset
            .finish(settings::Flags::new(settings::builder()))
            .expect("an ISA");
        let mut preset: Vec<String> = preset
            .isa_flags()
            .iter()
            .filter(|v| v.as_bool() == Some(true))
            .map(|v| v.name.to_string())
            .collect();
        preset.sort();
        assert_eq!(baseline, preset, "x86-64-v2 as Cranelift has it");
    }
    if cfg!(all(target_arch = "aarch64", not(target_os = "macos"))) {
        assert_eq!(baseline, [] as [&str; 0], "ARMv8.0");
    }
    // This machine's: what Cranelift detects here.
    let detected = cranelift_native::builder()
        .expect("the host's")
        .finish(settings::Flags::new(settings::builder()))
        .expect("an ISA");
    let mut detected: Vec<String> = detected
        .isa_flags()
        .iter()
        .filter(|v| v.as_bool() == Some(true))
        .map(|v| v.name.to_string())
        .collect();
    detected.sort();
    assert_eq!(cpu_flags(&host.native()), detected);

    // The code itself: where this machine has more than the baseline (AVX: its floats' operations
    // are encoded with VEX), the object built for it differs, and the baseline's is the same
    // bytes each time.
    let text = "fn mix(a: f64, b: f64) -> f64 {\n    a * b + a / b\n}\nfn main() -> f64 {\n    \
                mix(1.5, 2.5)\n}\n";
    let db = Database::default();
    let file = Program::single(&db, "cpu.moddil".to_string(), text.to_string());
    let main = moddil_sema::item_tree(&db, file).main_fn().expect("a main");
    let object = |target: TargetSpec| {
        let how = Build {
            target,
            ..Build::default()
        };
        build_object(&db, file, main, how).expect("an object")
    };
    assert_eq!(Build::default().target, host, "a build's default");
    let built = object(host);
    assert_eq!(built, object(host), "the baseline's code");
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("avx") {
        assert!(!baseline.contains(&"has_avx".to_string()));
        assert!(detected.contains(&"has_avx".to_string()));
        assert_ne!(built, object(host.native()), "this machine's code");
    }
}

/// A processor is asked for only of the machine that has it, and a target Cranelift was not
/// built with is refused by name.
#[test]
fn another_targets_code_is_refused_by_name() {
    use moddil_syntax::target::{Arch, Os};
    let host = TargetSpec::host();
    let mut other = host;
    other.target.os = if host.target.os == Os::Linux {
        Os::Windows
    } else {
        Os::Linux
    };
    other.env = moddil_layout::target::Env::Gnu;
    let why = lower::isa(&other.native(), true)
        .err()
        .expect("another machine's processor");
    assert!(
        why.to_string()
            .starts_with("`+native` is the processor of this machine"),
        "{why}"
    );
    let mut arch = host;
    arch.target.arch = if host.target.arch == Arch::X86_64 {
        Arch::Aarch64
    } else {
        Arch::X86_64
    };
    let why = lower::isa(&arch, true)
        .err()
        .expect("an architecture Cranelift is built without");
    assert_eq!(why.fault(), moddil_mir::Fault::Host);
    assert_eq!(
        why.to_string(),
        format!("this moddil has no code generator for {}", arch.name())
    );
}

/// A module's code and data are in one arena ([`crate::arena`]), where each reaches the others.
mod arena {
    use moddil_sema::{Database, Item};

    use crate::arena::{Arena, PART};

    const TEXT: &str = r#"
        trait Shape { fn area(&self) -> int; }
        struct Sq { s: int }
        impl Shape for Sq { fn area(&self) -> int { self.s * self.s } }
        const SIDES: [int; 3] = [1, 2, 3];
        fn total(shapes: &Vec<Box<dyn Shape>>) -> int {
            let mut n = 0;
            for s in shapes { n += s.area(); }
            n
        }
        fn main() -> String {
            let mut shapes: Vec<Box<dyn Shape>> = Vec::new();
            for s in SIDES { shapes.push(Box::new(Sq { s })); }
            let n = scope(|s| {
                let t = s.spawn(|| total(&shapes));
                t.join()
            });
            let mut out = "a string long enough for the heap: ".to_string();
            out.push_str(&n.to_string());
            out
        }"#;

    /// Compiles `text`'s `main` into an arena whose parts have room for `part` bytes, and runs
    /// it.
    fn run_in(text: &str, part: usize) -> Result<String, String> {
        let db = Database::default();
        let file = moddil_ownership::checked(&db, text);
        let main = moddil_sema::item_tree(&db, file).main_fn().expect("a main");
        let compiled = crate::lower::compile_in(
            &db,
            file,
            &[Item::Fn(main)],
            crate::Threads::default(),
            Arena::reserve(part).expect("address space"),
        )
        .map_err(|why| why.to_string())?;
        let (_, result, _) = compiled.run(0, Some(Vec::new()), moddil_backend::Options::default());
        result.map_err(|e| format!("{e:?}"))
    }

    /// A function takes the address of a string's bytes, of a vtable, of a `const`'s value and
    /// of a task's code, and calls the runtime: all of it runs from an arena.
    #[test]
    fn code_runs_from_an_arena() {
        assert_eq!(
            run_in(TEXT, PART),
            Ok(r#""a string long enough for the heap: 14""#.to_string())
        );
    }

    /// A program with more code than its arena has room for is refused, and says what it had:
    /// nothing panics. These functions are several pages of code, whatever a page's size.
    #[test]
    fn a_program_too_large_for_its_arena_is_refused() {
        use std::fmt::Write;
        let mut text = String::new();
        let mut sum = String::new();
        for k in 0..200 {
            let body = "let x = x * x - 7 * x + 1; ".repeat(12);
            writeln!(text, "fn f{k}(x: int) -> int {{ {body} x % {} }}", k + 2).expect("written");
            writeln!(sum, "n += f{k}(n);").expect("written");
        }
        writeln!(text, "fn main() -> int {{ let mut n = 3; {sum} n }}").expect("written");
        let page = region::page::size();
        assert_eq!(
            run_in(&text, 1),
            Err(format!(
                "a program run in process has {} KiB for its code, and this one needs more",
                page >> 10
            ))
        );
    }
}
