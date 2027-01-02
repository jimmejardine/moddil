use moddil_sema::{Database, Program};

use super::consts::within;
use super::diagnostics;

/// Where a `compile_error` in a tag's text is reported (`comptime.error.1`): `start` and `end`
/// count bytes of the text the tag was given, its parts joined for a tag taking `&[&str]`, and
/// each part is found where its bytes are in the file, past holes and `{{`.
#[test]
fn a_compile_error_is_reported_where_its_bytes_of_the_text_are() {
    let tags = "\
#[tag]
const fn s(text: &str) -> int {
    compile_error(\"bad\", 2, 4)
}

#[tag]
const fn p(parts: &[&str]) -> Q {
    // The parts joined: `ab{c` then `de`; bytes 3 to 5 are `cd`.
    compile_error(\"bad\", 3, 5)
}

struct Q {}

impl Q {
    fn bind(self, args: (int,)) -> int {
        args.0
    }
}
";
    let reported = |lit: &str| {
        let text = format!("{tags}\nfn main() -> int {{\n    {lit}\n}}\n");
        let db = Database::default();
        let file = Program::single(&db, "t.moddil".to_string(), text.clone());
        let d = diagnostics(&db, file);
        assert_eq!(d.len(), 1, "{d:?}");
        let r = d[0].range;
        text[r.start as usize..r.end as usize].to_string()
    };
    assert_eq!(reported("s\"wxyz\""), "yz");
    assert_eq!(reported("p\"ab{{c{1}de\""), "c{1}d");
    assert_eq!(reported("pr#\"ab{{c{1}de\"#"), "c{1}d");
}

/// An error evaluating finds in a derive function's template is reported once for the types
/// whose impls have it, as the front end's are (`comptime.template.2`).
#[test]
fn an_evaluated_error_in_a_template_is_reported_once() {
    let text = "type Small = int where self < 100;\n\
        #[derive_by(least)]\ntrait Least {\n    fn least() -> Small;\n}\n\
        const fn least(t: type) -> Impl<Least> {\n    impl Least for t {\n        \
        fn least() -> Small {\n            300\n        }\n    }\n}\n\
        #[derive(Least)]\nstruct A {}\n#[derive(Least)]\nstruct B {}\n\
        #[derive(Least)]\nstruct C {}\n";
    let db = Database::default();
    let file = Program::single(&db, "t.moddil".to_string(), text.to_string());
    let d = diagnostics(&db, file);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].code, moddil_sema::Code::E1101);
    let labels: Vec<&str> = d[0].labels.iter().map(|(_, l)| l.as_str()).collect();
    assert_eq!(labels, ["in the impls made for `A` and 2 other types"]);
}

/// What generic code holds is checked for each instance the program reaches, and of a program
/// of more instances than are walked, none is left unchecked without a word: a generic or
/// trait's const, as a literal whose type is a type parameter, is an error (E1004) where it is.
#[test]
fn what_too_many_instances_leave_unchecked_is_reported() {
    // Four generic functions, each calling the next for five more types: 780 instances.
    let types: Vec<String> = (0..5).map(|i| format!("T{i}")).collect();
    let structs: String = types.iter().map(|t| format!("struct {t} {{}}\n")).collect();
    let calls = |name: &str, given: &str| -> String {
        (types.iter())
            .map(|t| format!("    {name}::<{given}{t}>();\n"))
            .collect()
    };
    let many = format!(
        "{structs}fn d<A, B, C, D>() {{}}\nfn c<A, B, C>() {{\n{}}}\nfn b<A, B>() {{\n{}}}\n\
         fn a<A>() {{\n{}}}\nfn main() {{\n{}}}\n",
        calls("d", "A, B, C, "),
        calls("c", "A, B, "),
        calls("b", "A, "),
        calls("a", ""),
    );
    let reported = |text: String| {
        let db = Database::default();
        let file = Program::single(&db, "t.moddil".to_string(), text.clone());
        assert_eq!(within(&db, file, 10_000), []);
        let d = within(&db, file, 500);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].code, moddil_sema::Code::E1004);
        let r = d[0].range;
        text[r.start as usize..r.end as usize].to_string()
    };
    let a_const = "trait Sides {\n    const N: int;\n    const TWICE: int = Self::N * 2;\n}\n";
    assert_eq!(reported(format!("{a_const}{many}")), "TWICE");
    let a_literal = "struct Cents {\n    units: int,\n}\n\
        impl FromDecimalLiteral for Cents {\n    \
        fn from_decimal(units: int, scale: int) -> Option<Cents> {\n        \
        if scale > 2 { None } else { Some(Cents { units }) }\n    }\n}\n\
        fn price<T: FromDecimalLiteral>() -> T {\n    0.105\n}\n";
    assert_eq!(reported(format!("{a_literal}{many}")), "0.105");
    // A predicate, an invariant and a promise of no storage, each with type parameters
    // (`refine.pure.1`, `contract.invariant.1`, `alloc.none.1`).
    let a_predicate = "type NE<T> = Vec<T> where self.len() > 0;\n";
    assert_eq!(reported(format!("{a_predicate}{many}")), "NE");
    let an_invariant = "struct Some2<T> {\n    v: Vec<T>,\n    invariant v.len() == 2\n}\n";
    assert_eq!(
        reported(format!("{an_invariant}{many}")),
        "invariant v.len() == 2"
    );
    let a_promise = "#[no_alloc]\nfn same<T>(x: T) -> T {\n    x\n}\n";
    assert_eq!(reported(format!("{a_promise}{many}")), "same");
    // One with none is checked from itself, where that is all it may run.
    let alone = "type Ne = Vec<int> where self.len() > 0;\n\
        #[no_alloc]\nfn same(x: int) -> int {\n    x\n}\n";
    let db = Database::default();
    let file = Program::single(&db, "t.moddil".to_string(), format!("{alone}{many}"));
    assert_eq!(within(&db, file, 500), []);
    // What a `dyn` value's method runs, its maker says, whom the walk may not reach.
    let a_dyn = "trait Say {\n    fn say(&self) -> int;\n}\n\
        #[no_alloc]\nfn says(s: &dyn Say) -> int {\n    s.say()\n}\n";
    assert_eq!(reported(format!("{a_dyn}{many}")), "says");
}
