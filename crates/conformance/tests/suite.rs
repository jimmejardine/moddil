//! Runs the conformance suite (`conformance/2027/`) on the MIR interpreter, native code and WASM,
//! and checks that every paragraph of the reference (`reference/2027/`) is cited by
//! a test and every cited paragraph exists.
//!
//! Each area (a directory of the suite) is its own test, so the test runner spreads the suite
//! over every core; `every_area_has_a_test` catches an area missing from the list.

use moddil_conformance::{
    EDITION, Implementation, Llvm, MirInterpreter, Native, NativeOneThread, NativeParallel, Skips,
    Wasm, areas, coverage, run_area,
};
use moddil_test_support::repo;

/// The runners, given to `then`. `skips.toml` has a section for each that skips tests.
fn with_runners<R>(then: impl FnOnce(&[&dyn Implementation]) -> R) -> R {
    then(&[
        &MirInterpreter,
        &Native,
        &NativeParallel,
        &NativeOneThread,
        &Wasm::default(),
        &Llvm,
    ])
}

fn run(area: &str) {
    let report = with_runners(|runners| run_area(&repo(), EDITION, area, runners));
    println!(
        "{area}: {} files, {} disputed, {} run natively, {} as WASM, {} by LLVM",
        report.files,
        report.disputed.len(),
        report.ran.get("native").copied().unwrap_or(0),
        report.ran.get("wasm").copied().unwrap_or(0),
        report.ran.get("llvm").copied().unwrap_or(0)
    );
    for (runner, n) in &report.skipped {
        println!("{area}: {runner} skips {n}, as skips.toml lists");
    }
    for (runner, (n, why)) in &report.no_host {
        println!("{area}: {runner} had no host for {n}: {why}");
    }
    assert!(report.files > 0, "no conformance tests in {area}");
    assert!(
        report.failures.is_empty(),
        "\n{}",
        report.failures.join("\n")
    );
}

/// One test per area, named like its directory.
macro_rules! areas {
    ($($area:ident),* $(,)?) => {
        const AREAS: &[&str] = &[$(stringify!($area)),*];
        $(
            #[test]
            fn $area() {
                run(stringify!($area).trim_start_matches("r#"));
            }
        )*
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
    components,
    comptime,
    concurrency,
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
    items,
    iteration,
    linear,
    literals,
    logic,
    loops,
    main,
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
