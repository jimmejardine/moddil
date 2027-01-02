use moddil_sema::{Database, Item, Owner, Program};

use super::*;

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
