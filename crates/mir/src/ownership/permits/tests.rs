use moddil_sema::{Database, FnId, Program};

use super::*;

/// A row: a signature, and what it permits. `result` and `error` are for each parameter;
/// `keeps` is each `(from, into, flow)` asked.
struct Row {
    text: &'static str,
    name: &'static str,
    result: &'static [Flow],
    error: &'static [Flow],
    keeps: &'static [(usize, usize, Flow)],
}

const TRAITS: &str = "struct Node { v: int }\n\
    view Collect { out: Vec<&Node> }\n\
    trait Sink<T> { fn put(&mut self, x: T); }\n\
    trait Visitor { fn visit(&mut self, n: &Node); }\n\
    trait Taker<N> { fn take(&mut self, n: N); }\n\
    trait Plain { fn plain(s: &str) -> Self; }\n\
    trait Tied { fn tied(s: &str) -> Self from s; fn too(s: &str) -> Self; }\n\
    trait Step { type Item; fn step(&mut self) -> Option<Self::Item>; }\n\
    trait Lend { type Item; fn lend(&mut self) -> Option<Self::Item> from self; }\n\
    impl Visitor for Collect { fn visit(&mut self, n: &Node) {} }\n\
    impl Taker<&Node> for Collect { fn take(&mut self, n: &Node) {} }\n\
    trait Get { fn get(&self) -> int; }\n\
    trait Kept: Owned { fn get(&self) -> int; }\n\
    trait Has { type S: Sink<&Vec<int>>; fn has(&mut self) -> &mut Self::S; }\n\
    trait Place { fn place(&mut self) -> &mut Option<&Vec<int>>; }\n\
    trait Keeps { fn keep_it(&mut self from n, n: &Node); fn peek_it(&mut self, n: &Node); }\n\
    view Hole<T> { o: &mut Option<T> }\n";

use Flow::{Held, No, Passed};

/// The one function from signatures to permissions (`view.borrow.3` to `view.borrow.6`),
/// for each form of signature: what a result and an error may hold of each argument, and
/// what a place one argument reaches may keep of another.
const ROWS: &[Row] = &[
    // A result declared a borrow holds the borrow passed; one that is not holds none.
    Row {
        text: "fn f(x: &Vec<int>) -> &int { &x[0] }",
        name: "f",
        result: &[Passed],
        error: &[No],
        keeps: &[],
    },
    Row {
        text: "fn f(x: &Vec<int>) -> int { x[0] }",
        name: "f",
        result: &[No],
        error: &[No],
        keeps: &[],
    },
    Row {
        text: "fn f(x: &Vec<int>) -> Vec<int> { [] }",
        name: "f",
        result: &[No],
        error: &[No],
        keeps: &[],
    },
    // `from` names the parameters a result borrows.
    Row {
        text: "fn f(x: &Vec<int>, y: &Vec<int>) -> &int from x { &x[0] }",
        name: "f",
        result: &[Passed, No],
        error: &[No, No],
        keeps: &[],
    },
    // A type parameter's value carries what it holds, never the borrow passed.
    Row {
        text: "fn f<T>(xs: &mut Vec<T>) -> Option<T> { xs.pop() }",
        name: "f",
        result: &[Held],
        error: &[No],
        keeps: &[],
    },
    Row {
        text: "fn f<T>(x: T) -> T { x }",
        name: "f",
        result: &[Held],
        error: &[No],
        keeps: &[],
    },
    // An error is as a result with no `from`.
    Row {
        text: "fn f<E>(e: E) with fail(E) { fail(e) }",
        name: "f",
        result: &[No],
        error: &[Held],
        keeps: &[],
    },
    // A place keeps what its declared type says, of another argument.
    Row {
        text: "fn f(slot: &mut Option<&Vec<int>>, x: &Vec<int>) {}",
        name: "f",
        result: &[No, No],
        error: &[No, No],
        keeps: &[(1, 0, Passed), (0, 1, No)],
    },
    Row {
        text: "fn f<T>(slot: &mut Option<T>, v: T) {}",
        name: "f",
        result: &[No, No],
        error: &[No, No],
        keeps: &[(1, 0, Held)],
    },
    Row {
        text: "fn f<T>(slot: &mut Option<T>, x: &Vec<int>) {}",
        name: "f",
        result: &[No, No],
        error: &[No, No],
        keeps: &[(1, 0, No)],
    },
    Row {
        text: "fn f(slot: &mut Option<int>, x: &Vec<int>) {}",
        name: "f",
        result: &[No, No],
        error: &[No, No],
        keeps: &[(1, 0, No)],
    },
    // Type parameters no bound relates do not reach each other.
    Row {
        text: "fn f<T, U>(a: &mut T, b: U) {}",
        name: "f",
        result: &[No, No],
        error: &[No, No],
        keeps: &[(1, 0, No)],
    },
    // A bound relates them; one that names a borrow's type takes lent borrows too.
    Row {
        text: "fn f<T, S: Sink<T>>(s: &mut S, x: T) {}",
        name: "f",
        result: &[No, No],
        error: &[No, No],
        keeps: &[(1, 0, Held)],
    },
    Row {
        text: "fn f<S: Sink<&Vec<int>>>(s: &mut S, x: &Vec<int>) {}",
        name: "f",
        result: &[No, No],
        error: &[No, No],
        keeps: &[(1, 0, Passed)],
    },
    Row {
        text: "fn f<S: Sink<int>>(s: &mut S, x: &Vec<int>) {}",
        name: "f",
        result: &[No, No],
        error: &[No, No],
        keeps: &[(1, 0, No)],
    },
    // A closure bound: what it is given reaches its result, and so the place that takes it.
    Row {
        text: "fn f<T, U, F: Fn(U) -> T>(slot: &mut Option<T>, x: U, f: F) {}",
        name: "f",
        result: &[No, No, No],
        error: &[No, No, No],
        keeps: &[(1, 0, Held), (2, 0, Held)],
    },
    Row {
        text: "fn f<T, U, F: Fn(&T) -> U>(xs: &Vec<T>, f: F) -> Vec<U> { [] }",
        name: "f",
        result: &[Passed, Held],
        error: &[No, No],
        keeps: &[],
    },
    // (That `R: Owned` holds none of it is its type's to say, where the result is put.)
    Row {
        text: "fn f<R: Owned, F: Fn(&Vec<int>) -> R>(x: &Vec<int>, f: F) -> R { f(x) }",
        name: "f",
        result: &[Passed, Held],
        error: &[No, No],
        keeps: &[],
    },
    // A trait's declaration is the signature of each impl's method.
    Row {
        text: "",
        name: "visit",
        result: &[No, No],
        error: &[No, No],
        keeps: &[(1, 0, No)],
    },
    Row {
        text: "",
        name: "take",
        result: &[No, No],
        error: &[No, No],
        keeps: &[(1, 0, Held)],
    },
    Row {
        text: "",
        name: "plain",
        result: &[No],
        error: &[No],
        keeps: &[],
    },
    Row {
        text: "",
        name: "tied",
        result: &[Passed],
        error: &[No],
        keeps: &[],
    },
    // What one method of a trait makes `Self` of, another can, by calling it.
    Row {
        text: "",
        name: "too",
        result: &[Passed],
        error: &[No],
        keeps: &[],
    },
    Row {
        text: "",
        name: "step",
        result: &[Held],
        error: &[No],
        keeps: &[],
    },
    Row {
        text: "",
        name: "lend",
        result: &[Passed],
        error: &[No],
        keeps: &[],
    },
    // A `dyn` value may hold all it was made with: of an argument whose type is known,
    // what a `from` clause names, since the body shows the rest; of one whose type is
    // not, all of it. A place that owns one keeps what it is given (`view.borrow.4`);
    // a trait that is `Owned` says neither.
    Row {
        text: "fn f(x: &Vec<int>) -> Box<dyn Get> {}",
        name: "f",
        result: &[No],
        error: &[No],
        keeps: &[],
    },
    Row {
        text: "fn f(x: &Vec<int>) -> Box<dyn Get> from x {}",
        name: "f",
        result: &[Passed],
        error: &[No],
        keeps: &[],
    },
    Row {
        text: "fn f<T: Get>(x: &T, y: Box<dyn Get>) -> Box<dyn Get> {}",
        name: "f",
        result: &[Passed, Held],
        error: &[No, No],
        keeps: &[],
    },
    Row {
        text: "fn f(out: &mut Vec<Box<dyn Get>>, x: &Vec<int>, y: Box<dyn Get>) {}",
        name: "f",
        result: &[No, No, No],
        error: &[No, No, No],
        keeps: &[(1, 0, No), (2, 0, Passed)],
    },
    // What a `from` clause says: a place may keep a borrow, and so may a closure, and a
    // result the closure is in; of the parameters it names alone.
    Row {
        text: "fn f(out: &mut Vec<Box<dyn Get>> from x, x: &Vec<int>, y: &Vec<int>) {}",
        name: "f",
        result: &[No, No, No],
        error: &[No, No, No],
        keeps: &[(1, 0, Passed), (2, 0, No)],
    },
    Row {
        text: "fn f<F: FnMut(&str from s)>(s: &str, t: &str, f: F) -> F {}",
        name: "f",
        result: &[Passed, No, Held],
        error: &[No, No, No],
        keeps: &[(0, 2, Passed), (1, 2, No)],
    },
    // A trait's method says it of itself, and a bound on the trait of what has it.
    Row {
        text: "",
        name: "keep_it",
        result: &[No, No],
        error: &[No, No],
        keeps: &[(1, 0, Passed)],
    },
    Row {
        text: "",
        name: "peek_it",
        result: &[No, No],
        error: &[No, No],
        keeps: &[(1, 0, No)],
    },
    Row {
        text: "fn f<V: Keeps>(v: &mut V, d: &mut dyn Keeps, n: &Node) {}",
        name: "f",
        result: &[No, No, No],
        error: &[No, No, No],
        keeps: &[(2, 0, Passed), (2, 1, Passed)],
    },
    // Unless the trait lets a method keep one; or the borrow is of a type not known, or
    // of one that holds borrows.
    Row {
        text: "fn f(out: &mut Vec<Box<dyn Place>>, x: &Vec<int>) {}",
        name: "f",
        result: &[No, No],
        error: &[No, No],
        keeps: &[(1, 0, Passed)],
    },
    Row {
        text: "fn f<T: Get>(out: &mut Vec<Box<dyn Get>>, x: &T, y: &Vec<&int>) {}",
        name: "f",
        result: &[No, No, No],
        error: &[No, No, No],
        keeps: &[(1, 0, Passed), (2, 0, Passed)],
    },
    // A closure keeps nothing of what its `dyn` type says it is called with; it may put
    // what it captured in a place it is given.
    Row {
        text: "fn f(hs: &mut Vec<Box<dyn FnMut(&str)>>, x: &str) -> Box<dyn Fn(&str) -> int> {}",
        name: "f",
        result: &[Passed, No],
        error: &[No, No],
        keeps: &[(1, 0, No)],
    },
    Row {
        text: "fn f(h: Box<dyn Fn(&mut Vec<&int>)>, out: &mut Vec<&int>) {}",
        name: "f",
        result: &[No, No],
        error: &[No, No],
        keeps: &[(0, 1, Passed)],
    },
    Row {
        text: "fn f(out: &mut Vec<Box<dyn Kept>>, x: &Vec<int>) -> Box<dyn Kept> {}",
        name: "f",
        result: &[No, No],
        error: &[No, No],
        keeps: &[(1, 0, No)],
    },
    // A bound ties what the bounds of its trait's associated types name, and the
    // borrows as written where a method gives a place that holds them.
    Row {
        text: "fn f<H: Has>(h: &mut H, x: &Vec<int>) {}",
        name: "f",
        result: &[No, No],
        error: &[No, No],
        keeps: &[(1, 0, Passed)],
    },
    Row {
        text: "fn f<H: Place>(h: &mut H, x: &Vec<int>) {}",
        name: "f",
        result: &[No, No],
        error: &[No, No],
        keeps: &[(1, 0, Passed)],
    },
    // With no bound a value is only moved: nothing else is kept in it, or through it.
    Row {
        text: "fn f<T>(xs: &mut Vec<T>, x: &Vec<int>, y: T) {}",
        name: "f",
        result: &[No, No, No],
        error: &[No, No, No],
        keeps: &[(1, 0, No), (2, 0, Held), (0, 2, No), (1, 2, No)],
    },
    // A view given by value gives `&mut` access to what its fields borrow.
    Row {
        text: "fn f<T>(x: Hole<T>, y: T, z: &Vec<int>) {}",
        name: "f",
        result: &[No, No, No],
        error: &[No, No, No],
        keeps: &[(1, 0, Held), (2, 0, No)],
    },
    Row {
        text: "fn f<T, F: FnMut(&mut T)>(x: &mut T, f: F) {}",
        name: "f",
        result: &[No, No],
        error: &[No, No],
        keeps: &[(1, 0, Held)],
    },
];

#[test]
fn a_signature_permits_what_the_rules_say() {
    let mut wrong = Vec::new();
    for row in ROWS {
        let db = Database::default();
        let text = format!("{TRAITS}{}\n", row.text);
        let program = Program::single(&db, "t.moddil".to_string(), text);
        let items = moddil_sema::item_tree(&db, program);
        // The last function of the name: an impl's method, after its trait's.
        let f = (items.fns.iter())
            .rposition(|f| f.name == row.name && f.src.is_file())
            .unwrap_or_else(|| panic!("no `{}`", row.name));
        let permits = Permits::of_fn(items, FnId::new(f));
        let n = row.result.len();
        let result: Vec<Flow> = (0..n).map(|i| permits.result(i)).collect();
        let error: Vec<Flow> = (0..n).map(|i| permits.error(i)).collect();
        let keeps: Vec<(usize, usize, Flow)> = (row.keeps.iter())
            .map(|&(from, into, _)| (from, into, permits.keeps(from, into)))
            .collect();
        if result != row.result || error != row.error || keeps != row.keeps {
            wrong.push(format!(
                "`{}` {}: result {result:?}, error {error:?}, keeps {keeps:?}",
                row.name, row.text
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
