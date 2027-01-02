use super::*;
use crate::TestId;

/// The codes reported for `text`, with the 1-based line each starts on.
fn codes(text: &str) -> Vec<(String, u32)> {
    let db = Database::default();
    let file = Program::single(&db, "test.moddil".to_string(), text.to_string());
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

fn ok(text: &str) {
    assert_eq!(codes(text), vec![], "expected no diagnostics for:\n{text}");
}

fn err(text: &str, expected: &[(&str, u32)]) {
    let expected: Vec<(String, u32)> = expected.iter().map(|&(c, l)| (c.to_string(), l)).collect();
    assert_eq!(codes(text), expected, "for:\n{text}");
}

#[test]
fn well_typed_programs_1() {
    ok("fn main() {}");
    ok("fn add(a: int, b: int) -> int { a + b }");
    ok("fn f(x: int) -> bool { let y = x * 2; y > 3 && !(y == 10) }");
    ok("fn f(x: int) -> int { if x < 0 { return -x; } x }");
    ok("fn f(x: int) -> int { if x < 0 { -x } else if x == 0 { 1 } else { x } }");
    ok("fn f() -> int { let mut n = 1; n += 2; n <<= 1; n }");
}

#[test]
fn well_typed_programs_2() {
    ok("fn f(a: int, b: int, c: int) -> bool { a <= b < c }");
    ok("fn f() -> int { g(1, true) } fn g(a: int, b: bool) -> int { if b { a } else { 0 } }");
    ok("fn f() -> int { -9223372036854775808 }");
    ok("fn f() -> () { () }");
    ok("fn f() -> int { return 1 }");
    ok("test \"adds\" { 1 + 2 }");
}

#[test]
fn well_typed_programs_3() {
    ok("fn f(_: int, mut x: int) -> int { x = 3; x }");
    ok("fn f() -> bool { true & false ^ true }");
}

#[test]
fn names() {
    err("fn f() -> int { y }", &[("E0101", 1)]);
    err("fn f() {}\nfn f() {}", &[("E0103", 2)]);
    err("fn f(a: int, a: int) {}", &[("E0104", 1)]);
    err("fn f(a: Foo) {}", &[("E0102", 1)]);
    err("test \"t\" {}\ntest \"t\" {}", &[("E0103", 2)]);
    // A `let` binding is not visible in its own initialiser or outside its block.
    err("fn f() -> int { let x = x; x }", &[("E0101", 1)]);
    err("fn f() -> int { { let x = 1; } x }", &[("E0101", 1)]);
}

#[test]
fn types_1() {
    err("fn f() -> int { true }", &[("E0201", 1)]);
    err("fn f() -> int { }", &[("E0201", 1)]);
    err("fn f() -> int {\n  return;\n}", &[("E0201", 2)]);
    err("fn f() { if 1 { } }", &[("E0201", 1)]);
    err(
        "fn f() -> int { if true { 1 } else { false } }",
        &[("E0201", 1)],
    );
    err("fn f() { if true { 1 } }", &[("E0201", 1)]);
}

#[test]
fn types_2() {
    err("fn f() -> int { f(1) }", &[("E0202", 1)]);
    err("fn f(x: int) -> int { x(1) }", &[("E0203", 1)]);
    err("fn f() -> int { 9223372036854775808 }", &[("E0204", 1)]);
    err("fn f() -> bool { -true }", &[("E0205", 1)]);
    err("fn f() -> bool { (1, 2) < (3, 4) }", &[("E0205", 1)]);
    err("fn f() -> bool { 1 == true }", &[("E0201", 1)]);
}

#[test]
fn types_3() {
    err("fn f() -> int { true + 1 }", &[("E0205", 1)]);
    err("fn f() { let x: bool = 1; }", &[("E0201", 1)]);
    err(
        "fn f() { if true { 1 } else { 2 } let x = 1; }",
        &[("E0201", 1)],
    );
}

#[test]
fn chains_run_one_way() {
    err(
        "fn f(a: int, b: int, c: int) -> bool { a < b > c }",
        &[("E0002", 1)],
    );
    err(
        "fn f(a: int, b: int, c: int) -> bool { a == b == c }",
        &[("E0002", 1)],
    );
    ok("fn f(a: int, b: int, c: int) -> bool { a > b >= c }");
}

#[test]
fn mutability_and_places() {
    err("fn f() { let x = 1; x = 2; }", &[("E0301", 1)]);
    err("fn f(x: int) { x += 1; }", &[("E0301", 1)]);
    err("fn f() { 1 = 2; }", &[("E0206", 1)]);
    err("fn f() { f = 2; }", &[("E0206", 1)]);
}

#[test]
fn syntax_errors_hide_the_rest() {
    err("fn f() -> int { y + }", &[("E0001", 1)]);
}

#[test]
fn the_prelude_and_its_derives_check_cleanly() {
    let db = Database::default();
    let file = Program::single(&db, "t.moddil".to_string(), String::new());
    let items = item_tree(&db, file);
    assert_eq!(items.hidden, vec![], "the prelude's items");
    assert_eq!(items.diagnostics, vec![]);
    for owner in owners(&db, file) {
        let Item::Fn(i) = owner.item(&db) else {
            continue;
        };
        let ds: Vec<&Diagnostic> = body(&db, owner)
            .diagnostics
            .iter()
            .chain(&infer(&db, owner).diagnostics)
            .collect();
        let sig = &items.fns[i];
        assert!(ds.is_empty(), "`{}` ({:?}): {ds:#?}", sig.name, sig.src);
    }
}

/// No body of the prelude installs an allocator: [`installs_alloc`] looks only through a
/// program's own, and one that installs none has the prelude's allocations without headers.
#[test]
fn the_prelude_installs_no_allocator() {
    let db = Database::default();
    let file = Program::single(&db, "t.moddil".to_string(), String::new());
    let items = item_tree(&db, file);
    assert!(!installs_alloc(&db, file));
    for owner in owners(&db, file) {
        let Item::Fn(i) = owner.item(&db) else {
            continue;
        };
        assert!(
            !installs_alloc_in(&db, owner),
            "`{}` installs an allocator",
            items.fns[i].name
        );
    }
}

/// Each attribute of a list is read (`attr.list.1`): one not supported is reported wherever it
/// is in its list, and the ones beside it hold.
#[test]
fn every_attribute_of_a_list_is_read() {
    err(
        "#[track_caller, nonsense]\nfn f() -> int { 1 }",
        &[("I0001", 1)],
    );
    err(
        "#[derive(Clone), nonsense]\nstruct S { n: int }",
        &[("I0001", 1)],
    );
    err(
        "struct S {\n#[default, nonsense]\nn: int }",
        &[("E1013", 2)],
    );
    err(
        "#[derive_by(f), nonsense]\ntrait T {}",
        &[("E1006", 1), ("I0001", 1)],
    );
    // The variant is the enum's default, though another attribute comes first.
    err(
        "#[derive(Default)]\nenum E { A,\n#[nonsense, default]\nB }",
        &[("E1013", 3)],
    );
    err(
        "trait T { fn t(&self) -> int; }\n#[bounded, derive_for(odd_ints)]\nconst fn f(t: type) -> Impl<T> { impl T for t { fn t(&self) -> int { 1 } } }",
        &[("I0001", 2)],
    );
    // A file's own: `component` is read after an attribute that is not supported.
    err(
        "#![nonsense, component(cloud)]\nfn f() {}",
        &[("I0001", 1), ("E0706", 1)],
    );
    err(
        "fn f() -> int {\n#[fuel(10), nonsense]\nlet n = 1; n }",
        &[("I0001", 2)],
    );
}

#[test]
fn beyond_s0_is_not_supported_yet() {
    err("fn f() -> (impl Clone, int) { (1, 2) }", &[("I0001", 1)]);
    // A function without a body, outside a stub mod (`mod.stub.1`).
    err("fn f() -> int;", &[("I0001", 1)]);
    // `#[root_capability]` outside a stub mod.
    err("#[root_capability] struct S { h: int }", &[("I0001", 1)]);
    err("fn f() { let s = b\"x\"; }", &[("I0001", 1)]);
    // The integers of odd widths outside the prelude (`comptime.derive.for.1`).
    err(
        "trait T { fn t(&self) -> int; }\n#[derive_for(odd_ints)]\nconst fn f(t: type) -> Impl<T> { impl T for t { fn t(&self) -> int { 1 } } }",
        &[("I0001", 2)],
    );
    // A const parameter whose struct has a field of a type no const value has
    // (`generic.const.5`), and one of a generic struct.
    err(
        "struct R { v: f64 }\nfn f<const X: R>() {}\nstruct G<T> { t: T }\nfn g<const Y: G<int>>() {}",
        &[("I0001", 2), ("I0001", 4)],
    );
}

#[test]
fn tests_observe_annotated_lines() {
    let text = "test \"t\" {\n  1 + 2; // => 3\n  if true { 4 } else { 5 } // => 4\n  6 // => 6\n}";
    let db = Database::default();
    let file = Program::checked(&db, text, diagnostics);
    let owner = Owner::new(&db, file, Item::Test(TestId::new(0)));
    let lowered = body(&db, owner);
    let root = lowered.body.root.expect("a body");
    let hir::ExprKind::Block {
        stmts,
        observe_tail,
        ..
    } = &lowered.body.exprs[root].kind
    else {
        panic!("a block");
    };
    let observed: Vec<bool> = stmts
        .iter()
        .map(|s| matches!(s, hir::Stmt::Expr { observe: true, .. }))
        .collect();
    assert_eq!(observed, vec![true, true]);
    assert!(observe_tail);
}

#[test]
fn queries_are_reused_after_an_edit() {
    use salsa::Setter;
    let mut db = Database::default();
    let file = Program::single(
        &db,
        "t.moddil".to_string(),
        "fn f() -> int { 1 }".to_string(),
    );
    assert!(diagnostics(&db, file).is_empty());
    file.files(&db)[0]
        .source
        .set_text(&mut db)
        .to("fn f() -> int { true }".to_string());
    assert_eq!(diagnostics(&db, file).len(), 1);
}

const SHAPES: &str = "struct Point { x: int, y: int }\n\
                      struct Pair(int, bool);\n\
                      struct Unit;\n\
                      enum Shape { Dot, Circle(int), Rect { w: int, h: int } }\n";

fn ok1(text: &str) {
    ok(&format!("{SHAPES}{text}"));
}

fn err1(text: &str, expected: &[(&str, u32)]) {
    let shifted: Vec<(&str, u32)> = expected.iter().map(|&(c, l)| (c, l + 4)).collect();
    err(&format!("{SHAPES}{text}"), &shifted);
}

#[test]
fn structs_enums_and_tuples_1() {
    ok1("fn f() -> int { let p = Point { y: 2, x: 1 }; p.x + p.y }");
    ok1("fn f(x: int) -> Point { Point { x, y: x } }");
    ok1("fn f() -> bool { let p = Pair(1, true); p.1 }");
    ok1("fn f() -> Unit { Unit }");
    ok1("fn f() -> Shape { if true { Shape::Circle(1) } else { Shape::Rect { w: 1, h: 2 } } }");
    ok1("fn f() -> int { let t = (1, (true, 2)); t.1.1 }");
}

#[test]
fn structs_enums_and_tuples_2() {
    ok1("fn f() -> int { let mut p = Point { x: 1, y: 2 }; p.x = 5; p.y += 1; p.x }");
    ok1("fn f() -> (int,) { (1,) }");
    err1("fn f() -> int { Point { x: 1 }.x }", &[("E0207", 1)]);
    err1(
        "fn f() -> int { Point { x: 1, y: 2, z: 3 }.x }",
        &[("E0107", 1)],
    );
    err1(
        "fn f() -> int { Point { x: 1, x: 2, y: 3 }.x }",
        &[("E0108", 1)],
    );
    err1("fn f() -> int { Pair(1).0 }", &[("E0202", 1)]);
}

#[test]
fn structs_enums_and_tuples_3() {
    err1("fn f() -> int { (1, 2).2 }", &[("E0107", 1)]);
    err1("fn f() -> int { Shape::Dot.x }", &[("E0107", 1)]);
    err1("fn f() -> Shape { Shape::Square }", &[("E0101", 1)]);
    err1("fn f() -> Point { Point }", &[("E0111", 1)]);
    err1(
        "fn f() { let p = Point { x: 1, y: 2 }; p.x = 3; }",
        &[("E0301", 1)],
    );
    err1("fn f() -> bool { Unit == Unit }", &[("E0205", 1)]);
}

#[test]
fn structs_enums_and_tuples_4() {
    err(
        "struct A { b: B }\nstruct B { a: A }",
        &[("E0211", 1), ("E0211", 2)],
    );
    err("enum E { A, A }", &[("E0103", 1)]);
    err("struct S;\nfn S() {}", &[("E0103", 2)]);
}

#[test]
fn matching_1() {
    ok1(
        "fn area(s: Shape) -> int { match s { Shape::Dot => 0, Shape::Circle(r) => 3 * r * r, Shape::Rect { w, h } => w * h } }",
    );
    ok1(
        "fn f(b: bool, c: bool) -> int { match (b, c) { (true, _) => 1, (false, true) => 2, (false, false) => 3 } }",
    );
    ok1("fn f(n: int) -> int { match n { 0 => 0, 1..=9 => 1, 10.. => 2, _ => -1 } }");
    ok1("fn f(n: int) -> int { match n { ..0 => 0, _ => 1 } }"
        .replace("..0", "-9223372036854775808..0")
        .as_str());
    ok1(
        "fn f(s: Shape) -> int { match s { Shape::Dot | Shape::Circle(_) => 0, Shape::Rect { w: x @ 1..=5, .. } if x > 2 => x, Shape::Rect { .. } => 1 } }",
    );
    ok1(
        "fn f(s: Shape) -> int { match s { Shape::Circle(r) | Shape::Rect { w: r, .. } => r, Shape::Dot => 0 } }",
    );
}

#[test]
fn matching_2() {
    ok1("fn f(p: Pair) -> int { let Pair(n, _) = p; n }");
    ok1("fn f((a, b): (int, int)) -> int { a + b }");
    ok1("fn f(s: Shape) -> int { let Shape::Circle(r) = s else { return 0; }; r }");
    ok1("fn f(s: Shape) -> int { if let Shape::Circle(r) = s && r > 1 { r } else { 0 } }");
    err1(
        "fn f(s: Shape) -> int { match s { Shape::Dot => 0, Shape::Circle(_) => 1 } }",
        &[("E0208", 1)],
    );
    err1(
        "fn f(n: int) -> int { match n { 0..=5 => 0, 7.. => 1 } }",
        &[("E0208", 1)],
    );
}

#[test]
fn matching_3() {
    err1(
        "fn f(n: int) -> int { match n { _ => 0, 1 => 1 } }",
        &[("W0201", 1)],
    );
    err1(
        "fn f(n: int) -> int { match n { x if x > 0 => 0 } }",
        &[("E0208", 1)],
    );
    err1(
        "fn f(s: Shape) -> int { let Shape::Circle(r) = s; r }",
        &[("E0209", 1)],
    );
    err1(
        "fn f(s: Shape) -> int { let Shape::Circle(r) = s else { 0 }; r }",
        &[("E0210", 1)],
    );
    err1(
        "fn f(s: Shape) -> int { match s { Shape::Circle(r) | Shape::Dot => 0, _ => 1 } }",
        &[("E0105", 1)],
    );
    err1(
        "fn f(p: (int, int)) -> int { let (a, a) = p; a }",
        &[("E0106", 1)],
    );
}

#[test]
fn matching_4() {
    err1(
        "fn f(p: Pair) -> int { let Pair(a) = p; a }",
        &[("E0213", 1)],
    );
    err1(
        "fn f(p: Point) -> int { let Point { x } = p; x }",
        &[("E0207", 1)],
    );
    err1(
        "fn f(n: int) -> int { match n { 5..=1 => 0, _ => 1 } }",
        &[("E0214", 1)],
    );
    err1(
        "fn f(n: int) -> int { match n { true => 0, _ => 1 } }",
        &[("E0201", 1)],
    );
    ok("enum Never {}\nfn f(n: Never) -> int { match n {} }");
}

#[test]
fn loops_1() {
    ok("fn f() -> int { let mut i = 0; while i < 10 { i += 1; } i }");
    ok("fn f() -> int { let mut i = 0; loop { i += 1; if i == 5 { break i * 2; } } }");
    ok("fn f() -> int { 'outer: loop { loop { break 'outer 1; } } }");
    ok("fn f() -> int { let mut n = 0; while n < 3 { n += 1; continue; } n }");
    ok("fn f() -> ! { loop {} }");
    err("fn f() { break; }", &[("E0109", 1)]);
}

#[test]
fn loops_2() {
    err("fn f() { loop { break 'a; } }", &[("E0110", 1)]);
    err("fn f() { while true { break 1; } }", &[("E0212", 1)]);
    err(
        "fn f() -> int { loop { if true { break 1; } break true; } }",
        &[("E0201", 1)],
    );
}

#[test]
fn assert_is_a_prelude_built_in() {
    ok("test \"t\" { assert(1 + 1 == 2); }");
    ok("fn f(x: int) { assert(x > 0 && x < 10) }");
    ok("fn assert(x: int) -> int { x }\nfn f() -> int { assert(1) }");
    ok("fn f() -> int { let assert = 3; assert }");
    err("fn f() { assert(1); }", &[("E0201", 1)]);
    err("fn f() { assert(true, false); }", &[("E0202", 1)]);
    err("fn f() { let a = assert; }", &[("E0112", 1)]);
}

#[test]
fn borrows_and_copy_1() {
    ok("fn f(a: &int, b: &mut int) { *b = *a + 1; }");
    ok("struct P { x: int }\nfn f(p: &mut P) -> int { p.x += 1; p.x }");
    ok("fn f() -> int { let mut x = 1; let r = &mut x; *r += 1; x }");
    ok("fn first(a: &int, b: &int) -> &int from a { a }");
    ok("fn f(a: &mut int) -> &int { a }");
    ok("#[derive(Copy, Clone)]\nstruct P { x: int, y: bool }");
}

#[test]
fn borrows_and_copy_2() {
    ok("enum S { A(int), B }\nfn f(s: &S) -> int { match s { S::A(n) => *n, S::B => 0 } }");
    ok("fn f(t: &(int, bool)) -> int { let &(n, _) = t; n }");
    ok("fn f() { let mut n = 0; defer { n += 1; } }");
    err("fn f(a: &int) { *a = 1; }", &[("E0302", 1)]);
    err(
        "struct P { x: int }\nfn f(p: &P) { p.x = 1; }",
        &[("E0302", 2)],
    );
    err("fn f() { let x = 1; let r = &mut x; }", &[("E0301", 1)]);
}

#[test]
fn borrows_and_copy_3() {
    err("fn f(a: int) -> int { *a }", &[("E0205", 1)]);
    ok("fn f(a: &int, b: &int) -> bool { a == b }");
    err(
        "struct B { n: int }
impl Add for B { type Output = B; fn add(self, r: B) -> B { r } }
fn f(a: &B, b: &B) -> B { a + b }",
        &[("E0205", 3)],
    );
    err("fn f(r: &mut int) { r += 1; }", &[("E0205", 1)]);
    err("struct P { r: &int }", &[("E0309", 1)]);
    err("fn f(a: &mut &int) {}", &[("E0309", 1)]);
    err("fn f() -> &int { 1 }", &[("E0201", 1)]);
    err(
        "fn f(a: int, b: &int) -> &int from a { b }",
        &[("E0310", 1)],
    );
}

#[test]
fn borrows_and_copy_4() {
    err(
        "struct S { v: P }\nstruct P { x: int }\n#[derive(Copy, Clone)]\nenum E { A(S) }",
        &[("E0311", 4)],
    );
    err("#[derive(Copy)]\nstruct P;", &[("E0311", 1)]);
    err(
        "#[derive(Copy, Clone)]\nstruct Big { a: (int, int, int, int), b: (int, int, int, int, int) }",
        &[("E0312", 2)],
    );
    err(
        "struct S { x: P }\nstruct P { y: int }\nfn f(s: &S) { let &S { x } = s; }",
        &[("E0304", 3)],
    );
    err("fn f() { loop { defer { break; } } }", &[("E0313", 1)]);
    err("fn f() { defer { return; } }", &[("E0313", 1)]);
}

#[test]
fn generics_and_traits_1() {
    ok("fn id<T>(x: T) -> T { x }\nfn f() -> int { id(1) + id::<int>(2) }");
    ok("struct Pair<A, B> { a: A, b: B }\nfn f() -> bool { let p = Pair { a: 1, b: true }; p.b }");
    ok("fn f() -> int { let x = Some(3); x.unwrap_or(0) }");
    ok("fn f() -> bool { let x: Option<int> = None; x.is_none() }");
    ok("fn f() -> int { match Some(1) { Some(n) => n, None => 0 } }");
    ok(
        "trait Area { fn area(&self) -> int; }\nstruct Sq { s: int }\nimpl Area for Sq { fn area(&self) -> int { self.s * self.s } }\nfn f(x: Sq) -> int { x.area() }",
    );
}

#[test]
fn generics_and_traits_2() {
    ok(
        "trait Area { fn area(&self) -> int; }\nfn total<T: Area>(a: &T, b: &T) -> int { a.area() + b.area() }",
    );
    ok(
        "fn max<T: PartialOrd>(a: T, b: T) -> T { if a > b { a } else { b } }\nfn f() -> int { max(1, 2) }",
    );
    ok(
        "#[derive(Clone, PartialEq)]\nstruct P { x: int }\nfn f(a: P, b: &P) -> bool { a == b.clone() }",
    );
    ok(
        "struct V { x: int }\nimpl Add for V { type Output = V; fn add(self, rhs: V) -> V { V { x: self.x + rhs.x } } }\nfn f(a: V, b: V) -> int { (a + b).x }",
    );
    ok("fn sum<T: Add<Output = T>>(a: T, b: T) -> T { a + b }\nfn f() -> int { sum(1, 2) }");
    ok(
        "struct P { x: int }\nimpl P { fn new(x: int) -> P { P { x } } fn get(&self) -> int { self.x } }\nfn f() -> int { P::new(3).get() }",
    );
}

#[test]
fn generics_and_traits_3() {
    ok("fn f() -> bool { 1.cmp(&2) == Ordering::Less }");
    ok(
        "trait Zero { fn zero() -> Self; }\nimpl Zero for int { fn zero() -> int { 0 } }\nfn f() -> int { int::zero() + Zero::zero() }",
    );
    err("fn f<T>(a: T, b: T) -> bool { a == b }", &[("E0205", 1)]);
    err("struct P;\nfn f() -> P { P.clone() }", &[("E0403", 2)]);
    err("fn f() { let x = None; }", &[("E0405", 1)]);
    err(
        "trait T { fn m(&self); }\nstruct S;\nimpl T for S {}",
        &[("E0407", 3)],
    );
}

#[test]
fn generics_and_traits_4() {
    err(
        "struct S;\nimpl Clone for S { fn clone(&self) -> S { S } }\nimpl Clone for S { fn clone(&self) -> S { S } }",
        &[("E0406", 3)],
    );
    err(
        "fn f<T: Clone>(x: T) {}\nstruct S;\nfn g() { f(S) }",
        &[("E0402", 3)],
    );
    // The prelude's names are shadowed, not taken.
    ok("struct Option;");
}

#[test]
fn errors_1() {
    let e = "pub struct A { n: int }\npub enum B { X, Y(int) }\n";
    let ok2 = |t: &str| ok(&format!("{e}{t}"));
    ok2("fn f(x: int) -> int with fail(A) { if x < 0 { fail(A { n: x }); } x }");
    ok2("fn f() -> int with fail(A) { 1 }\nfn g() -> int with fail(A | B) { f()? + 1 }");
    ok2("fn f() -> int with fail(A) { 1 }\nfn g() -> int { f() ?! \"never\" }");
    ok2("fn f() -> int with fail(A) { 1 }\nfn g() -> int { try { f()? } catch { A(a) => a.n } }");
    ok2(
        "fn f() -> int with fail(A | B) { 1 }\nfn g() -> int with fail(B) { try { f()? } catch { A(_) => 0 } }",
    );
    ok2(
        "fn f() -> int with fail(A | B) { 1 }\nfn g() -> int { try { f()? } catch { A(_) => 0, B::X => 1, B::Y(n) => n } }",
    );
}

#[test]
fn errors_2() {
    let e = "pub struct A { n: int }\npub enum B { X, Y(int) }\n";
    let ok2 = |t: &str| ok(&format!("{e}{t}"));
    let err2 = |t: &str, x: &[(&str, u32)]| {
        let shifted: Vec<(&str, u32)> = x.iter().map(|&(c, l)| (c, l + 2)).collect();
        err(&format!("{e}{t}"), &shifted);
    };
    ok2("fn f() -> int with fail(A) { 1 }\nfn g() -> bool { let r = try { f()? }; r.is_ok() }");
    ok2("fn f(o: Option<int>) -> Option<int> { let x = o?; Some(x + 1) }");
    ok2("fn f(r: Result<int, A>) -> int with fail(A) { r? }");
    ok2("fn f(r: Result<int, A>) { discard(r, \"why\"); }");
    ok2("fn f() -> int with fail(A) { 1 }\ntest \"t\" { f()?; }");
    err2(
        "fn f() -> int with fail(A) { 1 }\nfn g() -> int { f() }",
        &[("E0501", 2)],
    );
}

#[test]
fn errors_3() {
    let e = "pub struct A { n: int }\npub enum B { X, Y(int) }\n";
    let err2 = |t: &str, x: &[(&str, u32)]| {
        let shifted: Vec<(&str, u32)> = x.iter().map(|&(c, l)| (c, l + 2)).collect();
        err(&format!("{e}{t}"), &shifted);
    };
    err2(
        "fn f() -> int with fail(A) { 1 }\npub fn g() -> int { f()? }",
        &[("E0501", 2)],
    );
    err2(
        "fn f() -> int with fail(A | B) { 1 }\npub fn g() -> int with fail(A) { f()? }",
        &[("E0502", 2)],
    );
    err2("fn f() -> int { 1? }", &[("E0504", 1)]);
    err2(
        "fn f() -> int with fail(A) { 1 }\npub fn g() -> int { try { f()? } catch { B::X => 0 } }",
        &[("E0501", 2), ("E0505", 2)],
    );
    err2("fn f(o: Option<int>) -> int { o? }", &[("E0506", 1)]);
    err2("fn main() with fail(A) {}", &[("E0507", 1)]);
}

#[test]
fn errors_4() {
    let e = "pub struct A { n: int }\npub enum B { X, Y(int) }\n";
    let ok2 = |t: &str| ok(&format!("{e}{t}"));
    let err2 = |t: &str, x: &[(&str, u32)]| {
        let shifted: Vec<(&str, u32)> = x.iter().map(|&(c, l)| (c, l + 2)).collect();
        err(&format!("{e}{t}"), &shifted);
    };
    err2("fn f() with fail(int) {}", &[("E0508", 1)]);
    err2("fn f(r: Result<int, A>) { r; }", &[("E0503", 1)]);
    err2(
        "fn f() -> int with fail(A) { defer { fail(A { n: 1 }); } 1 }",
        &[("E0501", 1)],
    );
    // A private function's errors are inferred.
    ok2(
        "fn f() -> int with fail(A) { 1 }\nfn g() -> int { f()? }\npub fn h() -> int with fail(A) { g()? }",
    );
    // A bound on a closure's errors takes them: they cannot leave the function.
    err(
        "trait A { fn a(self) -> int; }\n\
         fn f<F: Fn(int) -> int>(g: F) -> int where F::Fails: A { g(1)? }",
        &[("E0502", 2)],
    );
    // A closure's call names no arguments.
    err(
        "fn f() -> int {\nlet g = |x: int| x;\ng(x: 1)\n}",
        &[("E0215", 3)],
    );
    // Effects that grow without end are E0607, at the function that grows them only.
    err(
        "pub trait S<T> { fn n(&self) -> int; }\nstruct W<T> { x: T }\nfn need<T>() -> int with s: S<T> { s.n() }\nfn grow<T>() -> int { need::<T>() + grow::<W<T>>() }\nfn calm() -> int { 1 }",
        &[("E0607", 4)],
    );
    // A block's wrongly indented line is reported at its closing quotes.
    err(
        "fn f() -> int {\nlet t = \"\"\"\n    in\n  out\n    \"\"\";\n1\n}",
        &[("E0902", 5)],
    );
}

#[test]
fn effects_1() {
    let e = "pub trait Time { fn now(&self) -> int; }\nstruct Clock { t: int }\n\
             impl Time for Clock { fn now(&self) -> int { self.t } }\n\
             fn uses() -> int with time: Time { time.now() }\n";
    let ok2 = |t: &str| ok(&format!("{e}{t}"));
    let err2 = |t: &str, x: &[(&str, u32)]| {
        let shifted: Vec<(&str, u32)> = x.iter().map(|&(c, l)| (c, l + 4)).collect();
        err(&format!("{e}{t}"), &shifted);
    };
    ok2("fn f() -> int { uses() }\nfn g(c: Clock) -> int { with Time = c { f() } }");
    ok2("fn f() -> int { uses() }\npub fn g() -> int with Time { f() }");
    ok2("fn f(c: &Clock) -> int { let t: &dyn Time = c; t.now() }");
    ok2("fn f(n: int) -> int { if n == 0 { uses() } else { f(n - 1) } }");
    err2("pub fn f() -> int { uses() }", &[("E0603", 1)]);
    err2("fn main() -> int { uses() }", &[("E0602", 1)]);
}

#[test]
fn effects_2() {
    let e = "pub trait Time { fn now(&self) -> int; }\nstruct Clock { t: int }\n\
             impl Time for Clock { fn now(&self) -> int { self.t } }\n\
             fn uses() -> int with time: Time { time.now() }\n";
    let err2 = |t: &str, x: &[(&str, u32)]| {
        let shifted: Vec<(&str, u32)> = x.iter().map(|&(c, l)| (c, l + 4)).collect();
        err(&format!("{e}{t}"), &shifted);
    };
    err2("test \"t\" { uses(); }", &[("E0602", 1)]);
    err2("fn f() with int {}", &[("E0601", 1)]);
    err2("trait T { fn f(&self) with Time; }", &[("E0604", 1)]);
    err2("fn f(t: dyn Time) {}", &[("E0605", 1)]);
    err2("fn f() with Time, Time {}", &[("E0606", 1)]);
    err2(
        "fn f(c: &Clock) -> int { with Time = c, Time = c { uses() } }",
        &[("E0606", 1)],
    );
}

/// The codes reported for a program of files (module path and text) in mods (name and
/// dependencies), with each code's file and 1-based line.
fn program_codes(
    files: &[(usize, &[&str], &str)],
    mods: &[(&str, &[(&str, usize)])],
) -> Vec<(String, usize, u32)> {
    let db = Database::default();
    let pfiles = files
        .iter()
        .enumerate()
        .map(|(i, (m, path, text))| ProgramFile {
            source: SourceFile::new(&db, format!("f{i}.moddil"), (*text).to_string()),
            mod_: ModId::new(*m),
            module: path.iter().map(|s| (*s).to_string()).collect(),
            exe: false,
            compiler_from: None,
        })
        .collect();
    let pmods = mods
        .iter()
        .map(|(n, deps)| ModInfo {
            name: (*n).to_string(),
            deps: deps
                .iter()
                .map(|(d, i)| ((*d).to_string(), ModId::new(*i)))
                .collect(),
            stub: false,
            capabilities: moddil_project::Capabilities::default(),
            alloc_checked: false,
            contracts_tested: false,
            contracts: Vec::new(),
            config: Vec::new(),
        })
        .collect();
    let program = Program::new(&db, pfiles, pmods, moddil_syntax::target::Target::host());
    diagnostics(&db, program)
        .iter()
        .map(|d| {
            let text = files[d.file.index()].2;
            (
                d.code.as_str().to_string(),
                d.file.index(),
                moddil_syntax::line_col(text, d.range.start).0,
            )
        })
        .collect()
}

#[test]
fn modules() {
    let root = "use mod::a::Point;\npub(mod) fn f() -> int { a::norm(Point { x: 1 }) + b::g() }\n";
    let a =
        "pub(mod) struct Point { pub(mod) x: int }\npub(mod) fn norm(p: Point) -> int { p.x }\n";
    let b = "pub(mod) fn g() -> int { mod::f() }\n";
    let one: &[(&str, &[(&str, usize)])] = &[("m", &[])];
    assert_eq!(
        program_codes(&[(0, &[], root), (0, &["a"], a), (0, &["b"], b)], one),
        vec![]
    );
    // Private items are their module's own.
    let a = "fn hidden() -> int { 1 }\n";
    assert_eq!(
        program_codes(
            &[(0, &[], "fn f() -> int { a::hidden() }\n"), (0, &["a"], a)],
            one
        ),
        vec![("E0701".to_string(), 0, 1)]
    );
    // Another mod sees only `pub` items.
    let dep = "pub(mod) fn inner() -> int { 1 }\npub fn outer() -> int { inner() }\n";
    let two: &[(&str, &[(&str, usize)])] = &[("app", &[("dep", 1)]), ("dep", &[])];
    assert_eq!(
        program_codes(
            &[
                (0, &[], "fn f() -> int { dep::outer() + dep::inner() }\n"),
                (1, &[], dep)
            ],
            two
        ),
        vec![("E0701".to_string(), 0, 1)]
    );
    // The prelude's names can be shadowed; imports and items cannot clash.
    assert_eq!(
        program_codes(&[(0, &[], "struct Option;\nfn drop() {}\n")], one),
        vec![]
    );
    assert_eq!(
        program_codes(
            &[
                (0, &[], "use mod::a::X;\nstruct X;\n"),
                (0, &["a"], "pub(mod) struct X;\n")
            ],
            one
        ),
        vec![("E0103".to_string(), 0, 2)]
    );
}

#[test]
fn closures() {
    ok("fn apply(f: impl Fn(int) -> int, x: int) -> int { f(x) }\n\
        fn g() -> int { let k = 2; apply(|x| x * k, 3) }");
    ok(
        "fn each(f: impl FnMut(int)) { f(1); }\nfn g() -> int { let mut n = 0; each(|x| n += x); n }",
    );
    ok("fn g() -> int { let f = |a: int, b: int| a + b; f(1, 2) }");
    err(
        "fn apply(f: impl Fn(int) -> int, x: int) -> int { f(x) }\n\
         fn g() -> int { let mut n = 0; apply(|x| { n += x; x }, 1) }",
        &[("E0801", 2)],
    );
    // A tuple holding a closure is a view.
    ok("fn g() { let f = |x: int| x; let t = (f, 1); }");
    err(
        "fn g() -> int { let f = |x: int| x; f(1, 2) }",
        &[("E0202", 1)],
    );
    // A call passing a closure that can fail is marked.
    err(
        "struct E;\nfn c() -> int with fail(E) { 1 }\n\
         fn apply(f: impl Fn(int) -> int) -> int { f(1) }\n\
         pub fn g() -> int { apply(|x| c()?) }",
        &[("E0501", 4)],
    );
}

#[test]
fn wrappers_not_supported_yet() {
    let w = "fn w<A, R>(f: &FnInfo, a: A, inner: impl FnOnce(A) -> R) -> R { inner(a) }\n";
    ok(&format!("{w}#[around(w)] fn f(x: int) -> int {{ x }}"));
    ok(&format!(
        "{w}struct S;\nimpl S {{\n#[around(w)] fn m(&self) -> int {{ 1 }}\n}}"
    ));
    // A trait's impl's method is (`attr.around.method.2`), and a trait's default body
    // (`attr.around.method.3`); a trait's method without one is not.
    ok(&format!(
        "{w}struct S;\ntrait T {{ fn m(&self) -> int; }}\n\
         impl T for S {{\n#[around(w)] fn m(&self) -> int {{ 1 }}\n}}"
    ));
    ok(&format!(
        "{w}trait T {{\n#[around(w)] fn m(&self) -> int {{ 1 }}\n}}"
    ));
    err(
        &format!("{w}trait T {{\n#[around(w)] fn m(&self) -> int;\n}}"),
        &[("I0001", 3)],
    );
    err(
        &format!("{w}#[around(w)] const fn c() -> int {{ 1 }}"),
        &[("I0001", 2)],
    );
    err(
        &format!("{w}#[around(w)] fn d((a, b): (int, int)) -> int {{ a + b }}"),
        &[("I0001", 2)],
    );
    // A wrapped function's parameters have attributes (`attr.around.info.2`): nothing reads
    // those of one that is not wrapped, a closure's or a test's.
    ok(&format!(
        "{w}#[around(w)] fn f(#[secret] x: int) -> int {{ x }}"
    ));
    err("fn f(\n#[secret] x: int) -> int { x }", &[("I0001", 2)]);
    err(
        &format!("{w}struct S;\nimpl S {{\nfn m(&self,\n#[secret] x: int) -> int {{ x }}\n}}"),
        &[("I0001", 5)],
    );
}

/// An `#[around]` that names no wrapper is reported once (E1005), alone or in a list, as one
/// whose wrapper is not a function's path or a call of one is.
#[test]
fn an_attribute_without_a_wrapper_is_reported_once() {
    err("#[around]\nfn f() -> int { 1 }", &[("E1005", 1)]);
    err("#[bounded, around]\nfn f() -> int { 1 }", &[("E1005", 1)]);
    err("#[around()]\nfn f() -> int { 1 }", &[("E1005", 1)]);
    err("#[around(1 + 2)]\nfn f() -> int { 1 }", &[("E1005", 1)]);
}

/// The prelude is every file of `reference/2027/prelude/`, each once: one added there is not
/// left out of the list in `collect`.
#[test]
fn the_prelude_is_every_file_of_its_directory() {
    let dir = moddil_test_support::repo().join("reference/2027/prelude");
    let prelude = &collect::PRELUDE[..collect::CORE_START];
    let mut total = 0;
    for entry in std::fs::read_dir(&dir).expect("the prelude's directory") {
        let path = entry.expect("an entry").path();
        if path.extension().is_some_and(|e| e == "moddil") {
            let text = std::fs::read_to_string(&path).expect("a prelude file");
            assert!(
                prelude.contains(&text),
                "{} is not in the prelude",
                path.display()
            );
            total += text.len();
        }
    }
    assert_eq!(
        total,
        prelude.len(),
        "the prelude is not its directory's files, each once"
    );
}

#[test]
fn a_program_starts_with_the_prelude_s_items() {
    let prelude = collect::prelude();
    assert!(prelude.fns.len() > 1000 && prelude.impls.len() > 500);
    assert!(prelude.diagnostics.is_empty() && prelude.hidden.is_empty());
    let programs = [
        "",
        "fn main() {}",
        "#[derive(Clone, Debug, Eq)]
struct P { x: int, y: u7 }
enum E { A, B(P) }
trait T { fn f(self: &Self) -> int; }
impl T for P { fn f(self: &P) -> int { self.x } }
impl Clone for E { fn clone(self: &E) -> E { E::A } }
fn main() {}
test \"t\" { assert(1 == 1); }",
    ];
    for text in programs {
        let db = Database::default();
        let program = Program::single(&db, "test.moddil".to_string(), text.to_string());
        let tree = item_tree(&db, program);
        assert!(tree.fns.starts_with(&prelude.fns), "{text}");
        assert!(tree.adts.starts_with(&prelude.adts), "{text}");
        assert!(tree.types.starts_with(&prelude.types), "{text}");
        assert!(tree.dimensions.starts_with(&prelude.dimensions));
        assert!(tree.units.starts_with(&prelude.units), "{text}");
        assert!(tree.traits.starts_with(&prelude.traits), "{text}");
        assert!(tree.impls.starts_with(&prelude.impls), "{text}");
        // The prelude's modules too, whose mod comes after the program's.
        for (mine, base) in tree.modules.iter().zip(&prelude.modules) {
            assert!(mine.path == base.path, "{text}");
        }
    }
}

/// `explain` names the derive function of the trait an impl is of, whatever else has the
/// trait's name: here the module's own `Clone`, derived by its path.
#[test]
fn explain_names_the_template_of_the_trait_derived() {
    let text = "#[derive_by(copy_of)]
trait Clone { fn copy(&self) -> int; }
const fn copy_of(t: type) -> Impl<Clone> {
    impl Clone for t { fn copy(&self) -> int { 1 } }
}
#[derive(self::Clone)]
struct P { x: int }
#[derive(Clone)]
struct Q { x: int }
";
    let db = Database::default();
    let program = Program::checked(&db, text, diagnostics);
    let templates: Vec<(String, Option<String>)> = explain(&db, program)
        .into_iter()
        .map(|e| (e.text, e.template))
        .collect();
    assert_eq!(
        templates,
        [
            (
                "impl self::Clone for P { }".to_string(),
                Some("copy_of".to_string())
            ),
            (
                "impl __prelude::Clone for Q { }".to_string(),
                Some("derive_clone".to_string())
            ),
        ]
    );
}

/// Each well-known item is in the prelude, under the name its key gives.
#[test]
fn every_lang_key_names_an_item_of_the_prelude() {
    let prelude = collect::prelude();
    for &key in LangTrait::ALL {
        let t = prelude.lang(key).expect("a trait of the prelude");
        assert_eq!(prelude.traits[t].name, key.name());
    }
    for &key in LangType::ALL {
        let a = prelude.lang(key).expect("a type of the prelude");
        assert_eq!(prelude.adts[a].name, key.name());
    }
    let (angle, radian) = (prelude.angle(), prelude.radian());
    assert_eq!(
        prelude.dimensions[angle.expect("a dimension")].name,
        "Angle"
    );
    assert_eq!(prelude.units[radian.expect("a unit")].name, "rad");
}

/// The secondary labels of the one diagnostic reported for `text`: each one's line.
fn label_lines(text: &str) -> Vec<u32> {
    let db = Database::default();
    let file = Program::single(&db, "test.moddil".to_string(), text.to_string());
    let ds = diagnostics(&db, file);
    assert_eq!(ds.len(), 1, "for:\n{text}");
    ds[0]
        .labels
        .iter()
        .map(|(r, _)| moddil_syntax::line_col(text, r.start).0)
        .collect()
}

#[test]
fn a_trait_method_is_labelled_only_in_the_file_it_is_declared_in() {
    // The trait is in the same file: its method is shown.
    assert_eq!(
        label_lines("trait T {\nfn f(&self);\n}\nstruct S;\nimpl T for S {\nfn f(self) {}\n}"),
        vec![2]
    );
    // The prelude's `Drop`: its method has no place in this file.
    assert_eq!(
        label_lines("struct S;\nimpl Drop for S {\nfn drop(&mut self) {}\n}"),
        Vec::<u32>::new()
    );
}

/// A wrapper's bound that a function's arguments do not have is said of `f::Args`, the name
/// code has for them, and not of the hidden struct (`attr.around.args.1`).
#[test]
fn a_wrappers_bound_names_the_arguments_as_code_does() {
    let text = "fn shown<A: Debug>(f: &FnInfo, args: A, inner: impl FnOnce(A) -> int) -> int {\n\
                let _ = f;\ninner(args)\n}\nstruct Opaque {\nn: int,\n}\n\
                #[around(shown)]\nfn hidden(o: Opaque, n: int) -> int {\no.n + n\n}\n";
    let db = Database::default();
    let file = Program::single(&db, "test.moddil".to_string(), text.to_string());
    let ds = diagnostics(&db, file);
    assert_eq!(ds.len(), 1, "{ds:?}");
    assert_eq!(ds[0].code.as_str(), "E0402");
    assert_eq!(ds[0].message, "`hidden::Args` does not implement `Debug`");
}

/// An error in a derive function's template is reported once, and names the type its impl was
/// made for, and how many others there are (`comptime.template.2`).
#[test]
fn an_error_in_a_template_names_the_type_it_was_made_for() {
    let template = "#[derive_by(count)]\ntrait Count {\nfn count(&self) -> int;\n}\n\
                    const fn count(t: type) -> Impl<Count> {\nimpl Count for t {\n\
                    fn count(&self) -> int {\nlet mut n = 0;\n\
                    inline for f in fields(t) {\nn += self.[f];\n}\nn\n}\n}\n}\n";
    let labels = |types: &str| -> Vec<String> {
        let text = format!("{template}{types}");
        let db = Database::default();
        let file = Program::single(&db, "test.moddil".to_string(), text.clone());
        let ds = diagnostics(&db, file);
        assert_eq!(ds.len(), 1, "{ds:?}");
        assert_eq!(ds[0].code.as_str(), "E0201");
        assert_eq!(moddil_syntax::line_col(&text, ds[0].range.start).0, 10);
        ds[0].labels.iter().map(|(_, l)| l.clone()).collect()
    };
    assert_eq!(
        labels("#[derive(Count)]\nstruct A {\nx: String,\n}\n"),
        vec!["in the impl made for `A`"]
    );
    assert_eq!(
        labels(
            "#[derive(Count)]\nstruct A {\nx: String,\n}\n\
             #[derive(Count)]\nstruct B {\nx: String,\n}\n"
        ),
        vec!["in the impls made for `A` and 1 other type"]
    );
    assert_eq!(
        labels(
            "#[derive(Count)]\nstruct A {\nx: String,\n}\n\
             #[derive(Count)]\nstruct B {\nx: String,\n}\n\
             #[derive(Count)]\nstruct C {\nx: String,\n}\n"
        ),
        vec!["in the impls made for `A` and 2 other types"]
    );
}

/// A `&mut` borrow of a refined value is one of its base only as an argument of a call
/// (`refine.base.1`, `refine.base.3`); a borrow of a part of one that outlives the call that
/// checks it is E0322.
#[test]
fn a_refined_value_is_lent_as_its_base_only_to_a_call() {
    let types = "type Pos = int where self > 0;
type Head = Vec<int> where self.len() > 0 && self[0] > 0;
fn set(p: &mut int, v: int) { *p = v; }
fn first(v: &mut Vec<int>) -> &mut int { &mut v[0] }
fn grab(into: &mut Vec<&mut int>, p: &mut int) {}
";
    let with = |body: &str| format!("{types}{body}");
    // Lent to a call: an argument, a receiver, a part, a write to a part.
    ok(&with(
        "fn f(p: &mut Pos, h: &mut Head) { set(p, 1); set(&mut *p, 2); h.push(1); \
              Vec::push(h, 2); set(&mut h[0], 3); h[0] = 4; h[0] += 1; }",
    ));
    // As what it is, a borrow as any other.
    ok(&with("fn f(p: &mut Pos) { let q: &mut Pos = p; *q = 3; }"));
    // Anywhere else its base's borrow is not given.
    err(
        &with("fn f(p: &mut Pos) { let q: &mut int = p; }"),
        &[("E0201", 6)],
    );
    err(
        &with("fn f(p: &mut Pos) -> &mut int { p }"),
        &[("E0201", 6)],
    );
    err(
        &with("fn f(p: &mut Pos) { let t: (&mut int, int) = (p, 0); }"),
        &[("E0201", 6)],
    );
    // A closure's call lends as a function's does, if what it captured cannot keep the borrow.
    ok(&with(
        "fn f(p: &mut Pos) { let g = |q: &mut int| { *q = 0; }; g(p); }",
    ));
    err(
        &with(
            "fn f(p: &mut Pos, v: &mut Vec<&mut int>) { let mut g = |q: &mut int| { v.push(q); }; \
             g(p); }",
        ),
        &[("E0322", 6)],
    );
    // One whose captures are not seen keeps what its bound says.
    ok(&with("fn f(p: &mut Pos, g: impl Fn(&mut int)) { g(p); }"));
    err(
        &with("fn f(p: &mut Pos, mut g: impl FnMut(&mut int from p)) { g(p); }"),
        &[("E0322", 6)],
    );
    // A borrow of a part that outlives the call.
    err(
        &with("fn f(h: &mut Head) { let q = &mut h[0]; *q = 0; }"),
        &[("E0322", 6)],
    );
    err(
        &with("fn f(h: &mut Head) { *first(h) = 0; }"),
        &[("E0322", 6)],
    );
    err(
        &with("fn f(h: &mut Head) { for x in h.iter_mut() { *x = 0; } }"),
        &[("E0322", 6)],
    );
    err(
        &with("fn f(h: &mut Head) { let s = h.as_mut_slice(); }"),
        &[("E0322", 6)],
    );
    err(
        &with("fn f(p: &mut Pos) { let mut kept: Vec<&mut int> = []; grab(&mut kept, p); }"),
        &[("E0322", 6)],
    );
    // Of the base itself, nothing is asked.
    ok(&with(
        "fn f(v: &mut Vec<int>, n: &mut int) { let q = &mut v[0]; *q = 0; \
              let m: &mut int = n; *first(v) = 0; }",
    ));
}

/// Which traits of its base a refinement has (`refine.base.1`): each one all of whose
/// functions leave every value of the refinement where its predicate can be asked.
#[test]
fn a_refinement_inherits_only_what_can_be_checked() {
    // `trait_` declares `Tr` and implements it for `int`; line 4 asks it of `Pos`.
    let asked = |trait_: &str| {
        format!(
            "type Pos = int where self > 0;\nstruct Node<T> {{ v: T, next: Option<Box<Node<T>>> }}\n\
             {trait_}\nfn need<T: Tr>() {{}} fn f() {{ need::<Pos>(); need::<int>(); }}"
        )
    };
    let inherited = |trait_: &str| ok(&asked(trait_));
    let refused = |trait_: &str| err(&asked(trait_), &[("E0402", 4)]);
    // A result that is `Self`, or holds it where the check goes; a `&mut` borrow of such.
    inherited("trait Tr { fn mk() -> Self; } impl Tr for int { fn mk() -> int { 1 } }");
    inherited(
        "trait Tr { fn mk() -> Option<Vec<(int, Self)>>; } \
         impl Tr for int { fn mk() -> Option<Vec<(int, int)>> { None } }",
    );
    inherited(
        "trait Tr { fn mk() -> Option<Option<Box<Self>>>; } \
         impl Tr for int { fn mk() -> Option<Option<Box<int>>> { None } }",
    );
    inherited(
        "trait Tr { fn ch(&mut self, n: int); } impl Tr for int { fn ch(&mut self, n: int) {} }",
    );
    inherited(
        "trait Tr { fn fill(out: &mut Vec<Self>) -> int; } \
         impl Tr for int { fn fill(out: &mut Vec<int>) -> int { 0 } }",
    );
    // An associated type is the base's, and holds no value of the refinement.
    inherited(
        "trait Tr { type Out; fn mk(&self) -> Self::Out; } \
         impl Tr for int { type Out = int; fn mk(&self) -> int { 1 } }",
    );
    // A shared borrow changes nothing, whatever comes back.
    inherited(
        "trait Tr { fn at(&self) -> &int; } impl Tr for int { fn at(&self) -> &int { self } }",
    );
    // A view of what it was lent to change: a borrow, a view, an associated type, a type a
    // bound makes of a borrow.
    refused(
        "trait Tr { fn at(&mut self) -> &mut int; } impl Tr for int { fn at(&mut self) -> &mut int { self } }",
    );
    refused(
        "trait Tr { fn at(&mut self) -> Option<&mut int>; } \
         impl Tr for int { fn at(&mut self) -> Option<&mut int> { Some(self) } }",
    );
    refused(
        "trait Tr { type Out; fn at(&mut self) -> &mut Self::Out; } \
         impl Tr for int { type Out = int; fn at(&mut self) -> &mut int { self } }",
    );
    refused(
        "trait Tr { type Out; fn at(&mut self) -> Self::Out from self; } \
         impl Tr for int { type Out = &mut int; fn at(&mut self) -> &mut int from self { self } }",
    );
    refused(
        "trait Mk<T> { fn mk(x: T) -> Self; } trait Tr { fn at<R: Mk<&mut int>>(&mut self) -> R; } \
         impl Tr for int { fn at<R: Mk<&mut int>>(&mut self) -> R { R::mk(self) } }",
    );
    // An associated type that holds no `&mut` borrow here, and a type the trait does not
    // know, that no bound makes of a borrow.
    inherited(
        "trait Tr { type Out; fn at(&mut self) -> Self::Out; } \
         impl Tr for int { type Out = int; fn at(&mut self) -> int { 1 } }",
    );
    inherited(
        "trait Tr { fn at<R: Default>(&mut self) -> R; } \
         impl Tr for int { fn at<R: Default>(&mut self) -> R { R::default() } }",
    );
    refused(
        "trait Tr { fn at(x: &mut Vec<Self>) -> &mut int; } \
         impl Tr for int { fn at(x: &mut Vec<int>) -> &mut int { &mut x[0] } }",
    );
    // A `&mut` borrow of it inside a value given whole.
    refused(
        "trait Tr { fn opt(x: Option<&mut Self>); } \
         impl Tr for int { fn opt(x: Option<&mut int>) {} }",
    );
    // A `Self` where the check does not go.
    refused(
        "trait Tr { fn mk() -> Rc<Self>; } impl Tr for int { fn mk() -> Rc<int> { 1.to_rc() } }",
    );
    refused(
        "trait Tr { fn mk() -> Node<Self>; } \
         impl Tr for int { fn mk() -> Node<int> { Node { v: 1, next: None } } }",
    );
    refused(
        "trait Tr { fn mk() -> Box<dyn Fn() -> Self>; } \
         impl Tr for int { fn mk() -> Box<dyn Fn() -> int> { Box::new(|| 1) } }",
    );
    refused(
        "trait Tr { fn mk() -> impl Fn() -> Self; } \
         impl Tr for int { fn mk() -> impl Fn() -> int { || 1 } }",
    );
    refused(
        "trait Tr { fn fill(out: &mut Node<Self>); } \
         impl Tr for int { fn fill(out: &mut Node<int>) {} }",
    );
    refused(
        "struct E<T> { held: Rc<T> } trait Tr { fn mk() -> int with fail(E<Self>); } \
         impl Tr for int { fn mk() -> int with fail(E<int>) { 1 } }",
    );
    // A supertrait that is not inherited, and an impl for every type that has one.
    refused(
        "trait Up { fn at(&mut self) -> &mut int; } impl Up for int { fn at(&mut self) -> &mut int { self } } \
         trait Tr: Up {} impl Tr for int {}",
    );
    refused(
        "trait Up { fn n(&self) -> int; } impl Up for int { fn n(&self) -> int { 1 } } \
         trait Tr { fn at(&mut self) -> &mut int; } impl<T: Up> Tr for T { fn at(&mut self) -> &mut int { unreachable(\"no\") } }",
    );
    // An impl of the refinement's own gives it the trait.
    ok("type Pos = int where self > 0;\n\
        trait Tr { fn mk() -> Rc<Self>; } impl Tr for int { fn mk() -> Rc<int> { 1.to_rc() } }\n\
        impl Tr for Pos { fn mk() -> Rc<Pos> { let p: Pos = 1; p.to_rc() } }\n\
        fn need<T: Tr>() {} fn f() { need::<Pos>(); }");
    // The prelude's: read by index, not written through `IndexMut`; no number type.
    let head = "type Head = Vec<int> where self.len() > 0;\n";
    ok(&format!(
        "{head}fn need<T: Index<int>>() {{}} fn f() {{ need::<Head>(); }}"
    ));
    err(
        &format!("{head}fn need<T: IndexMut<int>>() {{}}\nfn f() {{ need::<Head>(); }}"),
        &[("E0402", 3)],
    );
    // A write to an element is its base's, checked as a part's (`refine.base.3`).
    ok(&format!(
        "{head}fn f(h: &mut Head) -> int {{ h[0] = 1; h[0] += 1; h[0] }}"
    ));
    ok("type Arr = [int; 3] where self[0] > 0;\nfn f(a: &mut Arr) -> int { a[1] = 2; a[0] }");
}

/// What a trait's function is given, a bound of its own, or a const, that keeps a refinement
/// from having the trait from its base (`refine.base.1`): where it could hand a base's value
/// to code that takes the refinement, or put one where the predicate is not asked.
#[test]
fn a_refinement_does_not_inherit_what_could_give_out_a_base_value() {
    // `trait_` declares `Tr` and implements it for `int`; line 4 asks it of `Pos`.
    let asked = |trait_: &str| {
        format!(
            "type Pos = int where self > 0;\nstruct Wrap<T> {{ v: T }} struct Ghost<T> {{ n: int }}\n\
             {trait_}\nfn need<T: Tr>() {{}} fn f() {{ need::<Pos>(); need::<int>(); }}"
        )
    };
    let inherited = |trait_: &str| ok(&asked(trait_));
    let refused = |trait_: &str| err(&asked(trait_), &[("E0402", 4)]);
    // Given as it is, by value or behind a borrow, where the walk goes.
    inherited(
        "trait Tr { fn eq2(&self, o: &Self) -> bool; fn take(x: Self, w: Wrap<Self>, v: &Vec<Self>); } \
         impl Tr for int { fn eq2(&self, o: &int) -> bool { true } fn take(x: int, w: Wrap<int>, v: &Vec<int>) {} }",
    );
    // A bound of the function's own that does not name `Self`.
    inherited(
        "trait Tr { fn show<W: Default>(&self, w: &mut W); } \
         impl Tr for int { fn show<W: Default>(&self, w: &mut W) {} }",
    );
    // A closure that takes one: each way a bound is written.
    refused(
        "trait Tr { fn with(f: impl FnOnce(Self)); } \
         impl Tr for int { fn with(f: impl FnOnce(int)) { f(-1) } }",
    );
    refused(
        "trait Tr { fn with<F: FnOnce(&Self)>(&self, f: F); } \
         impl Tr for int { fn with<F: FnOnce(&int)>(&self, f: F) { f(&-1) } }",
    );
    refused(
        "trait Tr { fn with<F>(&mut self, f: F) where F: FnOnce(&mut Self); } \
         impl Tr for int { fn with<F>(&mut self, f: F) where F: FnOnce(&mut int) {} }",
    );
    // A closure that makes one is a bound that names it too.
    refused(
        "trait Tr { fn from_fn(f: impl Fn() -> Self) -> int; } \
         impl Tr for int { fn from_fn(f: impl Fn() -> int) -> int { f() } }",
    );
    // A `dyn` value, a channel's end, an `Rc`, a type argument no field holds.
    refused(
        "trait Tr { fn with(f: Box<dyn Fn(Self)>); } \
         impl Tr for int { fn with(f: Box<dyn Fn(int)>) {} }",
    );
    refused(
        "trait Tr { fn with(&self, f: &dyn Fn(&Self) -> bool); } \
         impl Tr for int { fn with(&self, f: &dyn Fn(&int) -> bool) {} }",
    );
    refused(
        "trait Tr { fn emit(tx: &Sender<Self>); } \
         impl Tr for int { fn emit(tx: &Sender<int>) {} }",
    );
    refused(
        "trait Tr { fn emit(tx: Sender<Self>); } \
         impl Tr for int { fn emit(tx: Sender<int>) {} }",
    );
    refused(
        "trait Tr { fn source() -> Receiver<Self>; } \
         impl Tr for int { fn source() -> Receiver<int> { let (t, r) = channel::<int>(1); r } }",
    );
    refused(
        "trait Tr { fn share(r: &Rc<Self>); } \
         impl Tr for int { fn share(r: &Rc<int>) {} }",
    );
    refused(
        "trait Tr { fn ghost(g: &Ghost<Self>); } \
         impl Tr for int { fn ghost(g: &Ghost<int>) {} }",
    );
    // A bound of the function's own that names `Self`: on a type parameter, in the trait's
    // arguments or an associated type, or on `Self` itself.
    refused(
        "trait Fr<T> { fn fr(x: T) -> Self; } trait Tr { fn conv<U: Fr<Self>>(self) -> U; } \
         impl Tr for int { fn conv<U: Fr<int>>(self) -> U { U::fr(self) } }",
    );
    refused(
        "trait Tr { fn out<C: Iterator<Item = Self>>(c: &mut C); } \
         impl Tr for int { fn out<C: Iterator<Item = int>>(c: &mut C) {} }",
    );
    refused(
        "trait Tr { fn coll<C: FromIterator<Self>>() -> int; } \
         impl Tr for int { fn coll<C: FromIterator<int>>() -> int { 1 } }",
    );
    // One that names `Self` alone, which the base meets; and which only the refinement does.
    inherited(
        "trait Tr { fn first(&self) -> int where Self: Default; } \
         impl Tr for int { fn first(&self) -> int where int: Default { 1 } }",
    );
    inherited(
        "trait Tr { fn all(&self) -> int where Vec<Self>: Default; } \
         impl Tr for int { fn all(&self) -> int where Vec<int>: Default { 1 } }",
    );
    refused(
        "trait Mk { fn mk() -> Self; } impl Mk for Pos { fn mk() -> Pos { 1 } } \
         trait Tr { fn first(&self) -> int where Self: Mk { 1 } } impl Tr for int {}",
    );
    // A const that holds one, which is asked where it is read, if the check reaches it there.
    inherited("trait Tr { const ZERO: Self; } impl Tr for int { const ZERO: int = 0; }");
    refused(
        "trait Tr { const MK: Option<Rc<Self>>; } impl Tr for int { const MK: Option<Rc<int>> = None; }",
    );
    inherited(
        "trait Tr { const PAIR: (Self, int); } impl Tr for int { const PAIR: (int, int) = (0, 0); }",
    );
    inherited("trait Tr { const BITS: int; } impl Tr for int { const BITS: int = 64; }");
    // Named with the type, the function is not the refinement's.
    err(
        "type Pos = int where self > 0;\n\
         trait Tr { fn mk() -> Rc<Self>; } impl Tr for int { fn mk() -> Rc<int> { 1.to_rc() } }\n\
         fn f() { Pos::mk(); }",
        &[("E0403", 3)],
    );
}

/// What a function lent a refined value only moves (`refine.base.3`): values of a type
/// parameter of its own that no bound, and no `dyn` value it is given, names.
#[test]
fn a_function_only_moves_values_of_a_parameter_nothing_names() {
    let types = "type Pos = int where self > 0;
type Head = Vec<int> where self.len() > 0 && self[0] > 0;
fn pair<T>(x: &mut int, y: T) -> T { y }
fn thru<T>(x: &mut int, g: impl FnOnce(&mut int) -> T) -> T { g(x) }
fn named<T, G: FnOnce(&mut int) -> T>(x: &mut int, g: G) -> Option<T> { Some(g(x)) }
fn into<T>(x: &mut int, out: &mut Vec<T>, g: impl FnOnce(&mut int) -> T) { out.push(g(x)); }
fn by_dyn<T>(x: &mut int, g: &dyn Fn(&mut int) -> T) -> T { (*g)(x) }
fn each<T>(v: &mut Vec<int>, g: impl FnOnce(&mut Vec<int>) -> T) -> T { g(v) }
";
    let with = |body: &str| format!("{types}{body}");
    // A value of a parameter nothing names is moved, whatever it is.
    ok(&with(
        "fn f(p: &mut Pos) { let mut z = 0; let r = pair(p, &mut z); *r = 1; }",
    ));
    // One a closure's bound makes may be the borrow lent.
    err(
        &with("fn f(p: &mut Pos) { let r = thru(p, |q| q); *r = -1; }"),
        &[("E0322", 9)],
    );
    err(
        &with("fn f(p: &mut Pos) { let r = named(p, |q| q); }"),
        &[("E0322", 9)],
    );
    err(
        &with("fn f(h: &mut Head) { let r = thru(&mut h[0], |q| q); }"),
        &[("E0322", 9)],
    );
    err(
        &with("fn f(h: &mut Head) { let it = each(h, |v| v.iter_mut()); }"),
        &[("E0322", 9)],
    );
    err(
        &with("fn f(p: &mut Pos) { let mut k: Vec<&mut int> = []; into(p, &mut k, |q| q); }"),
        &[("E0322", 9)],
    );
    err(
        &with("fn f(p: &mut Pos) { let g = |q: &mut int| q; let r = by_dyn::<&mut int>(p, &g); }"),
        &[("E0322", 9)],
    );
    // One that makes a value holding no borrow is lent it.
    ok(&with(
        "fn f(p: &mut Pos, h: &mut Head) -> int { thru(p, |q| *q + 1) + each(h, |v| v.len()) }",
    ));
}

/// A refinement's base holds nothing that changes with no `&mut` borrow of the value
/// (`refine.shared.1`).
#[test]
fn a_refinement_is_of_no_shared_state() {
    err(
        "type Live = Weak<int> where self.upgrade().is_some();",
        &[("E1105", 1)],
    );
    err(
        "#[derive(Debug)] struct Link { to: Weak<int>, n: int }\ntype Linked = Rc<Link> where self.n > 0;",
        &[("E1105", 2)],
    );
    // Where the predicate only reads other fields, it is of those.
    ok(
        "#[derive(Debug)] struct Link { to: Weak<int>, n: int }\ntype Linked = Link where self.n > 0;",
    );
    ok("type Solo = Rc<String> where self.len() > 0;");
    // A generic one, where its arguments are known: for a parameter with a bound.
    let generic = "trait Alive { fn alive(&self) -> bool; }
impl Alive for Weak<int> { fn alive(&self) -> bool { self.upgrade().is_some() } }
type All<T: Alive> = Vec<T> where self.len() > 0 && self[0].alive();
type Some2<T> = Vec<T> where self.len() > 0;
";
    err(
        &format!("{generic}fn f(w: Weak<int>) {{ let a = All::new([w]) ?! \"alive\"; }}"),
        &[("E1105", 5)],
    );
    ok(&format!(
        "{generic}fn f(w: Weak<int>) {{ let a = Some2::new([w]) ?! \"one\"; }}"
    ));
}

/// A refinement written in a type that names `Self` or a parameter says to declare it with a
/// name, and how (`refine.inline.1`).
#[test]
fn a_refinement_in_a_type_that_names_a_parameter_says_to_name_it() {
    for (text, name, declared) in [
        (
            "trait All { fn all(v: (Vec<Self> where self.len() > 0)); }",
            "Self",
            "type Full<T> = Vec<T> where …;",
        ),
        (
            "fn f<U: Ord>(v: (Vec<U> where self.len() > 0)) {}",
            "U",
            "type Full<U> = Vec<U> where …;",
        ),
        (
            "struct Few<const N: int> { n: (int where self < N) }",
            "N",
            "type Full<const N: int> = … where …;",
        ),
    ] {
        let db = Database::default();
        let file = Program::single(&db, "test.moddil".to_string(), text.to_string());
        let ds = diagnostics(&db, file);
        assert_eq!(ds.len(), 1, "{ds:?}");
        assert_eq!(ds[0].code.as_str(), "E0102");
        let want = format!(
            "a refinement written in a type cannot name `{name}`: declare it with a name, \
             `{declared}`, and write `Full<{name}>`"
        );
        assert_eq!(ds[0].message, want);
        // At the name, and not at the whole type.
        let at = ds[0].range.to_range();
        assert_eq!(&text[at], name);
    }
}

/// A refinement of a refinement is used as its base's base (`refine.1`).
#[test]
fn a_refinement_may_be_of_a_refinement() {
    ok(
        "type Pos = int where self > 0;\ntype Big = Pos where self > 1;
type Head = Vec<int> where self.len() > 0;\ntype Two = Head where self.len() > 1;
fn set(p: &mut int) {}
fn f(h: &mut Two, p: &mut Big, v: &Vec<int>) -> int {
    h.push(1); h[0] = 2; set(&mut h[0]); set(p); let n: int = *p; let q: Pos = *p;
    let s = &h[1..]; let w: &Head = h; let i: Big = 2; n + q + h[1] + s.len() + w.len() + v[i]
}",
    );
    err(
        "type Pos = int where self > 0;\ntype Big = Pos where self > 1;\n\
         fn f(p: &mut Big) { let q: &mut Pos = p; }",
        &[("E0201", 3)],
    );
}

/// `Owned` is asked of the whole type (`alloc.owned.1`): of each type argument whatever the
/// fields show, however deep, of a closure's and an anonymous impl's captures, and of a `dyn`
/// value by its trait alone.
#[test]
fn owned_is_asked_of_the_whole_type() {
    let keep =
        "fn keep<T: Owned>(x: T) -> T { x }\nstruct Wrap<T> { v: T } struct Ghost<T> { n: int }\n";
    let asked = |body: &str| format!("{keep}fn f() {{ let n = 3;\n{body} }}");
    let refused = |body: &str| err(&asked(body), &[("E0402", 4)]);
    // A borrow in a field, behind a raw pointer (`Rc`, `Weak`), in the runtime (a channel's
    // end) and in a type argument no field holds.
    refused("keep(Wrap { v: &n });");
    refused("keep((&n).to_rc());");
    refused("keep((&n).to_rc().weak());");
    refused("let g: Ghost<&int> = Ghost { n: 1 }; keep(g);");
    ok(&asked(
        "keep(Wrap { v: n }); keep(n.to_rc()); keep(Some(Some([n, n])));",
    ));
    // Twenty types deep, past where a walk that counted its depth stopped.
    let deep = |inner: &str| {
        let ty = format!("{}{inner}{}", "Option<".repeat(20), ">".repeat(20));
        format!("{keep}fn f() {{ let n = 3;\nlet x: {ty} = None; keep(x); }}")
    };
    err(&deep("&int"), &[("E0402", 4)]);
    ok(&deep("int"));
    // A type that holds itself with other arguments is asked each of them once.
    ok(&format!(
        "{keep}struct Tree<T> {{ v: T, kids: Vec<Tree<T>> }}\nfn f() {{ keep(Tree {{ v: 1, kids: [] }}); }}"
    ));
    err(
        &format!(
            "{keep}struct Tree<T> {{ v: T, kids: Vec<Tree<T>> }}\nfn f() {{ let n = 3;\nkeep(Tree {{ v: &n, kids: [] }}); }}"
        ),
        &[("E0402", 5)],
    );
    // A closure by what it captures, once that is known; a `dyn` value by its trait.
    refused("let xs: Vec<int> = [1]; keep(|| xs.len());");
    ok(&asked("keep(|| n + 1);"));
    err(
        &format!("{keep}trait Plain {{ fn go(&self); }}\nfn f(p: Box<dyn Plain>) {{ keep(p); }}"),
        &[("E0402", 4)],
    );
    ok(&format!(
        "{keep}trait Runs: Owned {{ fn go(&self); }}\nfn f(p: Box<dyn Runs>) {{ keep(p); }}"
    ));
    // A trait that asks `Owned` of its types asks it of an anonymous impl's captures.
    err(
        &format!(
            "{keep}trait Runs: Owned {{ fn go(&mut self); }}\nfn f() {{ let mut x = 1;\nlet i = impl Runs {{ fn go(&mut self) {{ x = 2; }} }}; }}"
        ),
        &[("E0402", 5)],
    );
}

/// A cell changed through a shared borrow holds no borrow (`core.cell.2`): the bound is the
/// struct's, so it is asked wherever the type is written.
#[test]
fn a_cell_holds_no_borrow() {
    let cell = "use core::cell::UnsafeCell;\n";
    err(
        &format!("{cell}struct Open<T> {{\nv: UnsafeCell<T> }}"),
        &[("E0402", 3)],
    );
    ok(&format!(
        "{cell}struct Shut<T: Owned> {{ v: UnsafeCell<T> }}"
    ));
    err(
        &format!("{cell}fn f(n: &int) {{\nlet c = UnsafeCell::new(n); }}"),
        &[("E0402", 3), ("E0402", 3)],
    );
}

/// A type that holds itself with type arguments that grow is refused where it is declared
/// (`item.struct.recursive.2`: E0211), alone or through another; one that holds itself with
/// the arguments it was given, in any order, is not.
#[test]
fn a_type_that_holds_itself_with_growing_arguments_is_refused() {
    err("struct S<T> { v: Vec<S<(T, T)>> }", &[("E0211", 1)]);
    err(
        "enum E<T> { Leaf(T), Node(Box<E<Option<T>>>) }",
        &[("E0211", 1)],
    );
    err(
        "struct A<T> { b: Vec<B<Option<T>>> }\nstruct B<T> { a: Vec<A<(T, int)>> }",
        &[("E0211", 1), ("E0211", 2)],
    );
    ok("struct L<T> { head: T, next: Option<Box<L<T>>> }");
    ok("struct P<A, B> { a: Vec<P<B, A>>, x: Option<A>, y: Option<B> }");
    ok("struct W<T> { v: Vec<T> }\nstruct S<T> { w: W<S<T>>, t: Option<T> }");
}

/// A walk of what a type holds looks into each struct and enum once, however many ways one
/// holds another: a type nested forty deep, and a chain of forty structs each holding the
/// next twice, are answered for at once (each way apart, either would take 2^40 steps).
#[test]
fn type_walks_take_each_type_once() {
    let started = std::time::Instant::now();
    let nested = format!("{}int{}", "Vec<Option<".repeat(20), ">>".repeat(20));
    ok(&format!(
        "fn need<T: Owned>(x: &T) -> int {{ 1 }}\nfn f(v: &{nested}) -> int {{ need(v) }}\n\
         struct H {{ v: {nested} }}\nfn g(v: H) -> H {{ v }}"
    ));
    let mut chain = String::new();
    for i in 0..40 {
        chain += &format!(
            "struct S{i} {{ a: Vec<S{}>, b: Option<Box<S{}>>, n: int }}\n",
            i + 1,
            i + 1
        );
    }
    chain += "struct S40 { n: int }\n";
    ok(&format!(
        "{chain}fn need<T: Owned>(x: &T) -> int {{ 1 }}\nfn f(v: &S0) -> int {{ need(v) }}\n\
         fn g(v: S0) -> S0 {{ v }}\nfn c() -> int {{ let (tx, rx) = channel::<S0>(1); 1 }}"
    ));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(60),
        "{:?}",
        started.elapsed()
    );
}

/// The walks over a type that answer for what it holds follow a refinement to its base and
/// do not stop at a depth: a struct that holds a refinement of itself (E0211), and a linear
/// value nested past sixteen types.
#[test]
fn type_walks_reach_the_whole_type() {
    err(
        "#[derive(Debug)]\nstruct Chain { n: int, next: Option<Link> }\ntype Link = Chain where self.n > 0;",
        &[("E0211", 2)],
    );
    ok(
        "#[derive(Debug)]\nstruct Chain { n: int, next: Vec<Link> }\ntype Link = Chain where self.n > 0;",
    );
}
