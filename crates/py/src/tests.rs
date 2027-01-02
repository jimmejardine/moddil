use moddil_sema::{Database, Program};

use super::*;

/// The bindings of the mod `stats`, one file of `text`.
fn bindings(text: &str) -> Result<Bindings, Vec<String>> {
    let db = Database::default();
    let program = Program::checked(&db, text, moddil_sema::diagnostics);
    let items = moddil_sema::item_tree(&db, program);
    let module = (items.fns.iter())
        .find(|f| f.py_export)
        .expect("an exported function")
        .module;
    generate(items, "stats", items.mod_of(module))
}

/// A function that borrows a buffer, one that fails, and a class.
const STATS: &str = "
#[derive(Debug, Clone, PartialEq)]
pub struct Short {
    pub wanted: int,
}

#[export(python)]
pub fn scale(xs: &mut [f64], by: f64) {
    let mut i = 0;
    while i < xs.len() {
        xs[i] = xs[i] * by;
        i += 1;
    }
}

#[export(python)]
pub fn first(xs: &[int], n: int) -> Vec<int> with fail(Short) {
    if n > xs.len() {
        fail(Short { wanted: n });
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        out.push(xs[i]);
        i += 1;
    }
    out
}

#[export(python)]
pub fn named(name: &str) -> Option<String> {
    if name.is_empty() { None } else { Some(name.to_string()) }
}

#[export(python)]
pub struct Counter {
    pub count: int,
}

impl Counter {
    pub fn new(count: int) -> Counter {
        Counter { count }
    }

    pub fn add(&mut self, by: int) {
        self.count += by;
    }

    fn hidden(&self) -> int {
        self.count
    }
}
";

fn stats() -> Bindings {
    bindings(STATS).unwrap_or_else(|e| panic!("{e:?}"))
}

#[test]
fn the_shims_give_a_status_and_their_results_through_pointers() {
    insta::assert_snapshot!(stats().shims);
}

#[test]
fn the_stubs_say_each_type_as_python_does() {
    insta::assert_snapshot!(stats().pyi);
}

/// The glue and the shims are two texts of one interface: each shim the glue calls is one
/// there is, and each there is, it calls.
#[test]
fn the_glue_calls_the_shims_there_are() {
    let made = stats();
    let names = |text: &str| {
        let mut found: Vec<String> = (text.match_indices("__py_"))
            .map(|(at, _)| {
                (text[at..].chars())
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect()
            })
            .collect();
        found.sort();
        found.dedup();
        found
    };
    assert_eq!(names(&made.glue), names(&made.shims));
    assert!(names(&made.glue).iter().any(|n| n == "__py_first"));
}

#[test]
fn a_private_method_is_not_bound() {
    let made = stats();
    for text in [&made.shims, &made.glue, &made.pyi] {
        assert!(!text.contains("hidden"), "{text}");
    }
}

#[test]
fn the_module_is_named_as_python_looks_for_it() {
    let glue = stats().glue;
    assert!(glue.contains("PyInit_stats"), "{glue}");
    assert!(glue.contains("Py_LIMITED_API"), "{glue}");
}

/// Every problem there is, not the first: the user mends them at once.
#[test]
fn what_cannot_cross_is_named() {
    let Err(problems) = bindings(
        "
#[export(python)]
pub fn takes(x: char) {}

#[export(python)]
pub fn gives() -> (int, int) {
    (1, 2)
}

#[export(python)]
pub fn fine(x: int) -> int {
    x
}
",
    ) else {
        panic!("two functions do not cross")
    };
    assert_eq!(
        problems,
        [
            "`takes`'s parameter `x` is a `char`, which cannot cross to Python",
            "`gives` gives a `(int, int)`, which cannot cross to Python",
        ]
    );
}

/// A shim takes a pointer to an instance, which C could write through (`ffi.refine.2`).
#[test]
fn a_c_struct_with_invariants_is_not_a_class() {
    let class = |repr: &str| {
        bindings(&format!(
            "
#[export(python)]
{repr}
pub struct Span {{
    pub lo: i32,
    pub hi: i32,
    invariant lo <= hi
}}

#[export(python)]
pub fn fine(x: int) -> int {{
    x
}}
"
        ))
    };
    assert!(class("").is_ok());
    let Err(problems) = class("#[repr(C)]") else {
        panic!("C could write through a pointer to one")
    };
    assert!(
        problems[0].starts_with("`Span` is `#[repr(C)]`"),
        "{problems:?}"
    );
}
