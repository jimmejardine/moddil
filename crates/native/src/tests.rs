use moddil_mir::TrapClass;
use moddil_sema::{Database, Program};

use super::*;

/// Runs `main` in `text` natively: its result, or why there is none.
fn run(text: &str) -> Result<String, Native> {
    let db = Database::default();
    let file = Program::single(&db, "t.moddil".to_string(), text.to_string());
    let diagnostics = moddil_mir::diagnostics(&db, file);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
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
        Err(Native::Trap(_, _, range, _)) => text[..range.start as usize].matches('\n').count(),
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
        trap("fn main() -> int { let a = 9223372036854775807; a + 1 }"),
        TrapClass::Overflow
    );
    assert_eq!(
        trap("fn main() -> int { let a = 1; let b = 0; a / b }"),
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
        trap("fn main() -> int { let a = [1, 2, 3]; let i = 3; a[i] }"),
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

/// The layouts of the types `main`'s locals have, by type name.
fn sizes(text: &str, tys: &[&str]) -> Vec<(u32, u32)> {
    sizes_for(text, tys, layout::NATIVE_WORD)
}

/// As [`sizes`], on a target whose pointers are `word`s.
fn sizes_for(text: &str, tys: &[&str], word: cranelift_codegen::ir::Type) -> Vec<(u32, u32)> {
    let db = Database::default();
    let file = Program::single(&db, "t.moddil".to_string(), text.to_string());
    let items = moddil_sema::item_tree(&db, file);
    let main = items.main_fn().expect("a main");
    let owner = moddil_sema::Owner::new(&db, file, Item::Fn(main));
    let body = moddil_mir::mir(&db, owner).as_ref().expect("checked");
    let mut layouts = layout::Layouts::new(items, word);
    tys.iter()
        .map(|name| {
            let ty = body
                .locals
                .iter()
                .map(|l| &l.ty)
                .find(|t| t.to_string() == *name)
                .unwrap_or_else(|| panic!("no local of type {name}"));
            let l = layouts.of(ty).expect("a layout");
            (l.size, l.align)
        })
        .collect()
}

#[test]
fn layouts_reorder_fields_and_use_niches() {
    let text = "struct P { a: u8, b: int, c: u8 }
        enum E { A, B(int), C }
        fn main() {
            let p = P { a: 1, b: 2, c: 3 };
            let o: Option<bool> = None;
            let oo: Option<Option<bool>> = None;
            let r = 5;
            let or: Option<&int> = Some(&r);
            let e = E::A;
            let c: Option<char> = None;
        }";
    let got = sizes(
        text,
        &[
            "P",
            "Option<bool>",
            "Option<Option<bool>>",
            "Option<&int>",
            "E",
            "Option<char>",
        ],
    );
    assert_eq!(
        got,
        vec![(16, 8), (1, 1), (1, 1), (8, 8), (16, 8), (4, 4)],
        "fields largest first, niches in bool, borrows and char, a tag for E"
    );
}

#[test]
fn wasm32_layouts_have_4_byte_words() {
    let text = "fn main() {
            let r = 5;
            let b: &int = &r;
            let o: Option<&int> = Some(&r);
            let s: &str = \"hi\";
            let n: usize = 3;
            let d: isize = -3;
            let v: Vec<int> = Vec::new();
            let t: (u8, &int) = (1, &r);
        }";
    let tys = [
        "&int",
        "Option<&int>",
        "&str",
        "usize",
        "isize",
        "Vec<int>",
        "(u8, &int)",
    ];
    assert_eq!(
        sizes_for(text, &tys, layout::WASM32_WORD),
        vec![(4, 4), (4, 4), (8, 4), (4, 4), (4, 4), (12, 4), (8, 4)],
        "a pointer, a `usize` and each word of a wide borrow or a `Buf` are 32 bits"
    );
    assert_eq!(
        sizes(text, &tys),
        vec![(8, 8), (8, 8), (16, 8), (8, 8), (8, 8), (24, 8), (16, 8)],
        "and 64 natively"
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
        trap("fn main() -> int { let a = [1, 2, 3]; let s = &a[0..2]; let i = 2; s[i] }"),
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
    let file = Program::single(&db, "t.moddil".to_string(), text.to_string());
    let diagnostics = moddil_mir::diagnostics(&db, file);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let (observed, result) = run_test(&db, file, 0, Options::default());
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

/// Code that runs wherever the JIT's memory puts it: a module whose data is out of an
/// instruction's reach from its code.
#[cfg(target_arch = "x86_64")]
mod apart {
    use cranelift_jit::{ArenaMemoryProvider, BranchProtection, JITMemoryKind, JITMemoryProvider};
    use cranelift_module::ModuleResult;
    use moddil_sema::{Database, Item, Program};

    /// How much code, and how much data, a module has room for.
    const ROOM: usize = 16 << 20;
    /// What lies between the code and the data: more than a 32-bit displacement reaches.
    const GAP: usize = 1 << 31;

    /// A part of the memory, given out from its start.
    struct Part {
        next: usize,
        end: usize,
    }

    impl Part {
        fn new(start: *mut u8) -> Part {
            let next = start.expose_provenance();
            Part {
                next,
                end: next + ROOM,
            }
        }

        fn allocate(&mut self, size: usize, align: u64) -> std::io::Result<*mut u8> {
            let at = self.next.next_multiple_of(align as usize);
            if at + size > self.end {
                return Err(std::io::Error::other("no room left"));
            }
            self.next = at + size;
            Ok(std::ptr::with_exposed_provenance_mut(at))
        }
    }

    /// Memory that keeps a module's code [`GAP`] bytes from its data: one reservation, the code
    /// at its start and the data (all of it writable) at its end.
    struct Apart {
        arena: ArenaMemoryProvider,
        code: Part,
        data: Part,
    }

    impl Apart {
        fn new() -> Apart {
            let page = 4096;
            let mut arena =
                ArenaMemoryProvider::new_with_size(2 * ROOM + GAP).expect("address space");
            let mut part = |size, kind| arena.allocate(size, page, kind).expect("a part");
            let code = Part::new(part(ROOM, JITMemoryKind::Executable));
            part(GAP, JITMemoryKind::ReadOnly);
            let data = Part::new(part(ROOM, JITMemoryKind::Writable));
            Apart { arena, code, data }
        }
    }

    impl JITMemoryProvider for Apart {
        fn allocate(
            &mut self,
            size: usize,
            align: u64,
            kind: JITMemoryKind,
        ) -> std::io::Result<*mut u8> {
            match kind {
                JITMemoryKind::Executable => self.code.allocate(size, align),
                JITMemoryKind::Writable | JITMemoryKind::ReadOnly => {
                    self.data.allocate(size, align)
                }
            }
        }

        #[allow(unsafe_code)]
        unsafe fn free_memory(&mut self) {
            // SAFETY: as the caller says, nothing uses the memory any more.
            unsafe { self.arena.free_memory() }
        }

        fn finalize(&mut self, branch_protection: BranchProtection) -> ModuleResult<()> {
            self.arena.finalize(branch_protection)
        }
    }

    /// A function takes the address of a string's bytes, of a vtable, of a `const`'s value and
    /// of a task's code, and calls the runtime, each further away than its instructions reach.
    #[test]
    fn code_runs_with_its_data_out_of_reach() {
        let text = r#"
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
        let db = Database::default();
        let file = Program::single(&db, "t.moddil".to_string(), text.to_string());
        let diagnostics = moddil_mir::diagnostics(&db, file);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let main = moddil_sema::item_tree(&db, file).main_fn().expect("a main");
        let compiled = crate::lower::compile_in(
            &db,
            file,
            &[Item::Fn(main)],
            crate::Threads::default(),
            Box::new(Apart::new()),
        )
        .expect("compiled");
        let (_, result, _) = compiled.run(0, Some(Vec::new()), crate::Options::default());
        assert_eq!(
            result,
            Ok(r#""a string long enough for the heap: 14""#.to_string())
        );
    }
}
