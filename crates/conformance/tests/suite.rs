//! Runs the conformance suite (`conformance/2027/`) on the MIR interpreter, native code and WASM,
//! and checks that every paragraph of the reference (`reference/2027/`) is cited by
//! a test and every cited paragraph exists.
//!
//! Each area (a directory of the suite) is its own test, so the test runner spreads the suite
//! over every core; `every_area_has_a_test` catches an area missing from the list. An area that
//! takes long is several tests, `main::part1` and so on, each a part of its tests: the longest
//! test is how long the whole suite takes.

use moddil_conformance::{
    EDITION, Implementation, MirInterpreter, Native, Skips, Wasm, areas, coverage, run_area_part,
};
use moddil_syntax::Runner;
use moddil_test_support::repo;

/// The runners, given to `then`. `skips.toml` has a section for each that skips tests.
fn with_runners<R>(then: impl FnOnce(&[&dyn Implementation]) -> R) -> R {
    then(&[
        &MirInterpreter,
        &Native(Runner::Native),
        &Native(Runner::Parallel),
        &Native(Runner::OneThread),
        &Native(Runner::Llvm),
        &Wasm::default(),
    ])
}

/// Runs part `part` (from 0) of the `parts` of `area`'s tests: all of them, with one part.
fn run(area: &str, part: usize, parts: usize) {
    let area = area.trim_start_matches("r#");
    let report =
        with_runners(|runners| run_area_part(&repo(), EDITION, area, (part, parts), runners));
    println!(
        "{area}: {} files, {} disputed",
        report.files,
        report.disputed.len()
    );
    // How many each runner ran: a line a runner, which the parts of an area add up by.
    for (runner, n) in &report.ran {
        println!("{area}: {runner} ran {n}");
    }
    for (runner, n) in &report.skipped {
        println!("{area}: {runner} skips {n}, as skips.toml lists");
    }
    for (runner, (n, why)) in &report.no_host {
        println!("{area}: {runner} had no host for {n}: {why}");
    }
    // A part of an area may have none that count; the area has.
    assert!(
        parts > 1 || report.files > 0,
        "no conformance tests in {area}"
    );
    assert!(
        report.failures.is_empty(),
        "\n{}",
        report.failures.join("\n")
    );
}

/// One test per area, named like its directory; for an area given parts (`main: part1 part2`),
/// a module named like it with a test for each part.
macro_rules! areas {
    ($($area:ident $(: $($part:ident)+)?),* $(,)?) => {
        const AREAS: &[&str] = &[$(stringify!($area)),*];
        $(areas!(@tests $area $(: $($part)+)?);)*
    };
    (@tests $area:ident) => {
        #[test]
        fn $area() {
            run(stringify!($area), 0, 1);
        }
    };
    (@tests $area:ident : $($part:ident)+) => {
        mod $area {
            const PARTS: &[&str] = &[$(stringify!($part)),+];
            $(
                #[test]
                fn $part() {
                    let part = PARTS.iter().position(|p| *p == stringify!($part));
                    super::run(stringify!($area), part.expect("listed"), PARTS.len());
                }
            )+
        }
    };
}

areas!(
    alloc,
    arithmetic,
    arrays,
    assert,
    assignment,
    attributes,
    bitwise,
    blocks,
    borrows,
    boxes,
    calls,
    closures,
    collections,
    comparison,
    components: part1 part2 part3,
    comptime,
    concurrency: part1 part2,
    contracts,
    derive,
    docs,
    effects,
    enums,
    errors,
    ffi,
    generics,
    gpu,
    r#if,
    items: part1 part2 part3,
    iteration,
    linear,
    literals,
    logic,
    loops,
    main: part1 part2 part3 part4 part5,
    r#match,
    modules,
    names,
    numbers,
    operators,
    os,
    ownership,
    patterns,
    prelude,
    rc,
    refinements,
    simd,
    slices,
    statements,
    structs,
    syntax,
    text,
    traits,
    tuples,
    types,
    units,
    r#unsafe,
    views,
    wrappers,
);

#[test]
fn every_area_has_a_test() {
    let listed: Vec<String> = AREAS
        .iter()
        .map(|a| a.trim_start_matches("r#").to_string())
        .collect();
    let found = areas(&repo(), EDITION);
    let missing: Vec<&String> = found.iter().filter(|a| !listed.contains(a)).collect();
    let gone: Vec<&String> = listed.iter().filter(|a| !found.contains(a)).collect();
    assert!(
        missing.is_empty() && gone.is_empty(),
        "add {missing:?} to, and remove {gone:?} from, the `areas!` list in suite.rs"
    );
}

/// `skips.toml` names runners and tests: a section or a line for one that is gone would be
/// checked by no area's run.
#[test]
fn the_skip_list_names_runners_and_tests() {
    let skips = Skips::read(&repo(), EDITION).unwrap_or_else(|why| panic!("{why}"));
    let stale = with_runners(|runners| {
        let names: Vec<&str> = runners.iter().map(|r| r.name()).collect();
        skips.stale(&repo(), EDITION, &names)
    });
    assert!(stale.is_empty(), "skips.toml:\n{}", stale.join("\n"));
}

#[test]
fn every_reference_paragraph_is_cited() {
    let report = coverage(&repo(), EDITION);
    println!(
        "{} files, {} reference paragraphs, {} disputed",
        report.files,
        report.paragraphs,
        report.disputed.len()
    );
    assert!(report.files > 0, "no conformance tests found");
    assert!(report.paragraphs > 0, "no reference paragraphs found");
    let mut problems = report.failures.clone();
    problems.extend(
        report
            .uncovered
            .iter()
            .map(|id| format!("reference paragraph {id} is not cited by any test")),
    );
    problems.extend(
        report
            .unknown
            .iter()
            .map(|id| format!("tests cite {id}, which is not in the reference")),
    );
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}
