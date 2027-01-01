//! The checked-in grammar must be LL(3): this test is the CI gate for
//! `reference/grammar/moddil.ebnf`.

/// The checked-in grammar's text.
fn grammar() -> String {
    let path = moddil_test_support::repo().join("reference/grammar/moddil.ebnf");
    std::fs::read_to_string(path).expect("the grammar file is readable")
}

#[test]
fn reference_grammar_is_ll3() {
    let report =
        moddil_grammar::check(&grammar(), moddil_grammar::DEFAULT_K).unwrap_or_else(|errors| {
            let list: Vec<String> = errors.iter().map(ToString::to_string).collect();
            panic!("the grammar does not parse:\n{}", list.join("\n"))
        });
    let conflicts: String = report.conflicts.iter().map(ToString::to_string).collect();
    assert!(
        report.is_ll(),
        "not LL({}): unreachable {:?}\n{conflicts}",
        report.k,
        report.unreachable
    );
}

#[test]
fn reference_grammar_needs_more_than_one_token() {
    // Guards against a broken checker that accepts everything: the grammar is known not to be
    // LL(1).
    let report = moddil_grammar::check(&grammar(), 1).expect("the grammar parses");
    assert!(!report.conflicts.is_empty());
}
