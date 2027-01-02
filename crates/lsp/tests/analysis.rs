//! The language server's answers (`moddil-lsp`'s `Analysis`), over a small program written to a
//! file of its own.

use moddil_cast::Fit;
use std::path::{Path, PathBuf};

use moddil_lsp::{Analysis, CompletionKind, HintKind};

const PROGRAM: &str = "\
pub struct Point {
    pub x: int,
    pub y: int,
}

impl Point {
    pub fn sum(&self) -> int {
        self.x + self.y
    }
}

pub enum Shape {
    Circle,
    Square,
}

fn twice(n: int) -> int {
    n * 2
}

fn wait(r: Receiver<int>) -> int with suspend {
    r.recv().unwrap_or(0)
}

test \"points\" {
    let p = Point { x: 1, y: 2 };
    let s = p.sum();
    assert(twice(s) == 6);
}
";

/// `text` written as `name.moddil` in a directory of its own, and an analysis of it.
fn open(name: &str, text: &str) -> (Analysis, PathBuf) {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("lsp")
        .join(name)
        .join(format!("{name}.moddil"));
    moddil_test_support::write(&path, text);
    let mut a = Analysis::new();
    assert!(a.set_text(&path, text), "the file is a program");
    (a, path)
}

/// The byte offset of the `n`th (from 0) `needle` in `text`, plus `plus`.
fn at(text: &str, needle: &str, n: usize, plus: usize) -> u32 {
    let (i, _) = text
        .match_indices(needle)
        .nth(n)
        .expect("the needle is there");
    (i + plus).fit::<u32>()
}

#[test]
fn a_program_without_errors_has_no_problems_and_one_with_has_its_code() {
    let (mut a, path) = open("clean", PROGRAM);
    let problems = a.problems(&path);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].1.is_empty(), "{problems:?}");
    // An edit brings a type error; the next one fixes it.
    let broken = PROGRAM.replace("n * 2", "true");
    a.set_text(&path, &broken);
    let problems = a.problems(&path);
    let p = &problems[0].1;
    assert_eq!(p.len(), 1, "{p:?}");
    assert!(p[0].error && p[0].code.starts_with('E'), "{p:?}");
    assert_eq!(p[0].range.start, at(&broken, "true", 0, 0));
    a.set_text(&path, PROGRAM);
    assert!(a.problems(&path)[0].1.is_empty());
}

/// A check that cannot pass (`contract.certain.1`) is a problem where its trap would be
/// reported: a broken `requires` at the call, with what is known of its values and, as a
/// second label, the clause.
#[test]
fn a_check_that_cannot_pass_is_a_problem_at_its_place() {
    let text = "fn half(n: int) -> int
    requires n > 0
{
    n / 2
}

fn main() {
    let a = [1, 2, 3];
    half(a[0] - 1);
    half(-4);
}
";
    let (mut a, path) = open("certain", text);
    let problems = a.problems(&path);
    let p = &problems[0].1;
    assert_eq!(p.len(), 1, "{p:?}");
    assert!(p[0].error && p[0].code == "E1104", "{p:?}");
    assert_eq!(p[0].range.start, at(text, "half(-4)", 0, 0));
    assert_eq!(p[0].range.end, at(text, "half(-4)", 0, 8));
    assert_eq!(
        p[0].message,
        "this call breaks `requires n > 0` of `half` whenever it runs: `half`'s `n` is -4\n\
         - the clause it breaks"
    );
}

#[test]
fn hover_shows_types_signatures_and_effects() {
    let (mut a, path) = open("hover", PROGRAM);
    let hover = |a: &mut Analysis, off| a.hover(&path, off).unwrap_or_default();
    // A local, where it is used and where it is bound.
    let h = hover(&mut a, at(PROGRAM, "p.sum", 0, 0));
    assert!(h.contains("p: Point"), "{h}");
    let h = hover(&mut a, at(PROGRAM, "let p", 0, 4));
    assert!(h.contains("p: Point"), "{h}");
    // A method call, and a function called.
    let h = hover(&mut a, at(PROGRAM, "p.sum", 0, 3));
    assert!(h.contains("fn Point::sum(&self) -> int"), "{h}");
    let h = hover(&mut a, at(PROGRAM, "twice(s)", 0, 1));
    assert!(h.contains("fn twice(n: int) -> int"), "{h}");
    // A field, and a function's own name with what it needs.
    let h = hover(&mut a, at(PROGRAM, "self.x", 0, 5));
    assert!(h.contains("x: int"), "{h}");
    let h = hover(&mut a, at(PROGRAM, "fn wait", 0, 4));
    assert!(h.contains("with suspend"), "{h}");
    // A type named in a signature.
    let h = hover(&mut a, at(PROGRAM, "Receiver<int>", 0, 2));
    assert!(h.contains("struct Receiver"), "{h}");
}

#[test]
fn definitions_of_locals_functions_fields_and_methods() {
    let (mut a, path) = open("definition", PROGRAM);
    let def = |a: &mut Analysis, off| a.definition(&path, off).map(|(_, r)| r.start);
    assert_eq!(
        def(&mut a, at(PROGRAM, "twice(s)", 0, 2)),
        Some(at(PROGRAM, "twice", 0, 0))
    );
    assert_eq!(
        def(&mut a, at(PROGRAM, "p.sum", 0, 0)),
        Some(at(PROGRAM, "p = Point", 0, 0))
    );
    assert_eq!(
        def(&mut a, at(PROGRAM, "p.sum", 0, 3)),
        Some(at(PROGRAM, "sum", 0, 0))
    );
    assert_eq!(
        def(&mut a, at(PROGRAM, "self.y", 0, 5)),
        Some(at(PROGRAM, "y: int", 0, 0))
    );
    // A type in a struct literal, through the name under the cursor.
    assert_eq!(
        def(&mut a, at(PROGRAM, "Point { x: 1", 0, 1)),
        Some(at(PROGRAM, "Point", 0, 0))
    );
}

#[test]
fn definitions_in_the_prelude_are_in_its_files() {
    let (mut a, path) = open("library", PROGRAM);
    let mut def = |off| {
        let (file, r) = a.definition(&path, off).expect("a definition");
        let text = a.text(&file).expect("its text");
        (file, text[r.start as usize..r.end as usize].to_string())
    };
    let (file, name) = def(at(PROGRAM, "Receiver", 0, 1));
    assert!(
        file.ends_with("reference/2027/prelude/concurrency.moddil"),
        "{}",
        file.display()
    );
    assert_eq!(name, "Receiver");
    let (_, name) = def(at(PROGRAM, "unwrap_or", 0, 1));
    assert_eq!(name, "unwrap_or");
}

#[test]
fn hints_mark_the_calls_that_suspend() {
    let (mut a, path) = open("hints", PROGRAM);
    let hints = a.hints(&path);
    let end = at(PROGRAM, "r.recv()", 0, "r.recv()".len());
    assert!(
        hints
            .iter()
            .any(|h| h.offset == end && h.label == "suspends"),
        "{hints:?}"
    );
    // Only calls that may suspend.
    assert!(
        hints
            .iter()
            .filter(|h| h.kind == HintKind::Effect)
            .all(|h| h.label == "suspends"),
        "{hints:?}"
    );
}

#[test]
fn hints_show_inferred_types_and_parameter_names() {
    let text = format!(
        "{PROGRAM}
         fn more(n: int) -> int {{
             let a = twice(3);
             let b: int = twice(n);
             let p = Point {{ x: a, y: b }};
             let add = |k| k + p.sum();
             add(a)
         }}
"
    );
    let (mut a, path) = open("type-hints", &text);
    let hints = a.hints(&path);
    let has = |at: u32, label: &str, kind: HintKind| {
        hints
            .iter()
            .any(|h| h.offset == at && h.label == label && h.kind == kind)
    };
    let none_at = |at: u32| !hints.iter().any(|h| h.offset == at);
    // After each name bound with no type written: not `b`'s, written, nor a closure's.
    assert!(
        has(at(&text, "let a", 0, 5), ": int", HintKind::Type),
        "{hints:?}"
    );
    assert!(
        has(
            at(&text, "let p = Point { x: a", 0, 5),
            ": Point",
            HintKind::Type
        ),
        "{hints:?}"
    );
    assert!(
        has(at(&text, "|k|", 0, 2), ": int", HintKind::Type),
        "{hints:?}"
    );
    assert!(none_at(at(&text, "let b", 0, 5)), "{hints:?}");
    assert!(none_at(at(&text, "let add", 0, 7)), "{hints:?}");
    // A parameter's name before an argument that does not say it: `twice(n: 3)`, not
    // `twice(n)`, and none for a closure called through a local.
    assert!(
        has(at(&text, "twice(3)", 0, 6), "n:", HintKind::Parameter),
        "{hints:?}"
    );
    assert!(none_at(at(&text, "twice(n)", 0, 6)), "{hints:?}");
    assert!(none_at(at(&text, "add(a)", 0, 4)), "{hints:?}");
}

#[test]
fn completion_after_a_dot_a_path_and_in_scope() {
    let typed = PROGRAM.replace("let s = p.sum();", "let s = p.su");
    let (mut a, path) = open("complete", &typed);
    let labels = |a: &mut Analysis, off| -> Vec<(String, CompletionKind)> {
        a.complete(&path, off)
            .into_iter()
            .map(|c| (c.label, c.kind))
            .collect()
    };
    // A method, by the name being typed.
    let got = labels(&mut a, at(&typed, "p.su", 0, 4));
    assert_eq!(got, vec![("sum".to_string(), CompletionKind::Method)]);
    // Everything after the dot: fields and methods.
    let got = labels(&mut a, at(&typed, "p.su", 0, 2));
    for want in ["x", "y", "sum"] {
        assert!(got.iter().any(|(l, _)| l == want), "{want} in {got:?}");
    }
    // The text is as it was.
    assert_eq!(a.text(&path).as_deref(), Some(typed.as_str()));

    // After `::`: an enum's variants.
    let path_typed = PROGRAM.replace("assert(twice(s) == 6);", "let k = Shape::");
    a.set_text(&path, &path_typed);
    let got = labels(&mut a, at(&path_typed, "Shape::", 0, 7));
    assert!(
        got.contains(&("Circle".to_string(), CompletionKind::Variant)),
        "{got:?}"
    );
    assert!(
        got.contains(&("Square".to_string(), CompletionKind::Variant)),
        "{got:?}"
    );

    // A name in scope: a local, a function of the module, the prelude's.
    let scope_typed = PROGRAM.replace("assert(twice(s) == 6);", "let t = tw");
    a.set_text(&path, &scope_typed);
    let got = labels(&mut a, at(&scope_typed, "= tw", 0, 4));
    assert_eq!(got, vec![("twice".to_string(), CompletionKind::Function)]);
    let got = labels(&mut a, at(&scope_typed, "= tw", 0, 2));
    assert!(
        got.contains(&("p".to_string(), CompletionKind::Local)),
        "{got:?}"
    );
    assert!(
        got.contains(&("s".to_string(), CompletionKind::Local)),
        "{got:?}"
    );
    assert!(got.iter().any(|(l, _)| l == "Vec"), "the prelude's names");
}

/// Completion offers the locals in scope where the name is typed: not those of a block that has
/// ended, a match arm's or a loop's after them, and of two of one name the later one.
#[test]
fn completion_offers_only_the_locals_in_scope() {
    let typed = "\
fn f() -> int {
    let a = 1;
    {
        let inner = 2;
    }
    let b = match a { n => n + 1 };
    for k in 0..3 {}
    let a = \"shadowed\";
    let c = 
    0
}
";
    let (mut a, path) = open("scoped", typed);
    let got: Vec<(String, String)> = a
        .complete(&path, at(typed, "let c = ", 0, 8))
        .into_iter()
        .filter(|c| c.kind == CompletionKind::Local)
        .map(|c| (c.label, c.detail))
        .collect();
    let names: Vec<&str> = got.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(names, vec!["a", "b"], "{got:?}");
    assert_eq!(got[0].1, "&str", "the later `a`: {got:?}");
}

/// A name in a type is resolved by its whole path, as the compiler does: `HashMap` in
/// `core::collections::HashMap` is `core`'s, not the file's own `HashMap`.
#[test]
fn a_name_in_a_type_goes_by_its_path() {
    let text = "\
struct HashMap {
    x: int,
}

fn size(m: &core::collections::HashMap<int, int>, own: HashMap) -> int {
    m.len() + own.x
}
";
    let (mut a, path) = open("paths", text);
    let theirs = a
        .definition(&path, at(text, "collections::HashMap", 0, 14))
        .expect("core's HashMap");
    let canon = |p: &PathBuf| std::fs::canonicalize(p).expect("a file");
    assert_ne!(
        canon(&theirs.0),
        canon(&path),
        "core's, in its own file: {theirs:?}"
    );
    let ours = a
        .definition(&path, at(text, "own: HashMap", 0, 6))
        .expect("the file's HashMap");
    assert_eq!(
        (canon(&ours.0), ours.1.start),
        (canon(&path), at(text, "HashMap {", 0, 0))
    );
    let hover = a
        .hover(&path, at(text, "collections::HashMap", 0, 14))
        .unwrap_or_default();
    assert!(!hover.contains("x: int"), "{hover}");
}

#[test]
fn a_condition_added_while_editing_is_checked_in_each_configuration() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("lsp/configured");
    moddil_test_support::write(
        dir.join("moddil.toml"),
        "[mod]\nname = \"configured\"\nedition = \"2027\"\n\n[config]\nA = false\nN = 1\n\n\
         [configurations.on]\nA = true\nN = 2\n",
    );
    let path = dir.join("src/lib.moddil");
    let plain = "fn f() -> int {\n    1\n}\n";
    moddil_test_support::write(&path, plain);
    let mut a = Analysis::new();
    let mut problems = |text: &str| {
        assert!(a.set_text(&path, text), "the file is a program");
        let found = a.problems(&path);
        let found = found.into_iter().flat_map(|(_, ps)| ps);
        found.map(|p| (p.code, p.message)).collect::<Vec<_>>()
    };
    assert_eq!(problems(plain), []);

    // A condition only the other configuration holds, with an error in its branch.
    let item =
        format!("{plain}if const config.A {{\n    fn g() -> int {{\n        true\n    }}\n}}\n");
    let found = problems(&item);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "E0201");
    assert!(found[0].1.contains("in configuration `on`"), "{found:?}");

    // A value the other configuration changes.
    let value = format!("{plain}const C: [int; config.N] = [1];\n");
    let found = problems(&value);
    assert!(
        found
            .iter()
            .any(|(_, m)| m.contains("in configuration `on`")),
        "{found:?}"
    );

    // A branch nothing takes.
    let never = format!("{plain}if const config.N == 9 {{\n    fn g() {{}}\n}}\n");
    let found = problems(&never);
    assert_eq!(
        found.iter().map(|(c, _)| &c[..]).collect::<Vec<_>>(),
        ["E1007"]
    );

    // And none of them, once they are gone.
    assert_eq!(problems(plain), []);
}

#[test]
fn an_open_file_keeps_its_text_when_its_program_is_read_again() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("lsp/unsaved");
    let manifest = dir.join("moddil.toml");
    let named = "[mod]\nname = \"unsaved\"\nedition = \"2027\"\n";
    moddil_test_support::write(&manifest, named);
    let (lib, more) = (dir.join("src/lib.moddil"), dir.join("src/more.moddil"));
    let _ = std::fs::remove_file(&more);
    let (saved, unsaved) = (
        "fn f() -> int {\n    1\n}\n",
        "fn f() -> int {\n    true\n}\n",
    );
    moddil_test_support::write(&lib, saved);
    let codes = |a: &mut Analysis| {
        let found = a.problems(&lib).into_iter().flat_map(|(_, ps)| ps);
        found.map(|p| p.code).collect::<Vec<_>>()
    };
    let mut a = Analysis::new();
    assert!(a.set_text(&lib, unsaved));
    assert_eq!(codes(&mut a), ["E0201"]);

    // A file new to the mod.
    moddil_test_support::write(&more, saved);
    assert!(a.set_text(&more, saved));
    assert_eq!(a.text(&lib).as_deref(), Some(unsaved));
    assert_eq!(codes(&mut a), ["E0201"]);

    // A watched file changed.
    a.reload();
    assert_eq!(a.text(&lib).as_deref(), Some(unsaved));
    assert_eq!(codes(&mut a), ["E0201"]);

    // A manifest that cannot be read, and then can.
    moddil_test_support::write(&manifest, "[mod\n");
    a.reload();
    assert_eq!(a.text(&lib).as_deref(), Some(unsaved));
    moddil_test_support::write(&manifest, named);
    a.reload();
    assert_eq!(codes(&mut a), ["E0201"]);

    // Closed without saving: what is on the disk is the file again.
    assert!(a.close(&lib));
    assert_eq!(a.text(&lib).as_deref(), Some(saved));
    assert_eq!(codes(&mut a), Vec::<String>::new());
}
