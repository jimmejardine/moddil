//! `moddil perf checks`: the checks left in a mod, and what removed the others.

use super::*;

const CHECKED: &str = "\
fn total(v: &Vec<int>) -> int {
    let mut sum = 0;
    let mut i = 0;
    while i < v.len() {
        sum += v[i];
        i += 1;
    }
    sum
}

fn at(xs: &[int], i: int) -> int {
    if i < xs.len() { xs[i] } else { 0 }
}

fn first(xs: &[int]) -> int {
    if 0 < xs.len() { xs[0] } else { 0 }
}

fn main() -> int {
    let v: Vec<int> = [1, 2, 3];
    total(&v) +% at(v.as_slice(), 1) +% first(v.as_slice())
}

fn unused(xs: &[int]) -> int {
    xs[0]
}

fn generic<T: Copy>(xs: &[T]) -> T {
    xs[0]
}
";

const ENSURED: &str = "\
fn find(xs: &[int], x: int) -> int
    ensures 0 <= result
    ensures result <= xs.len()
{
    let mut i = 0;
    while i < xs.len() {
        if xs[i] == x {
            return i;
        }
        i += 1;
    }
    xs.len()
}

fn at(xs: &[int], x: int) -> int {
    let i = find(xs, x);
    if i < xs.len() { xs[i] } else { 0 }
}

fn main() -> int {
    let v: Vec<int> = [1, 2, 3];
    at(v.as_slice(), 2)
}
";

/// `moddil perf checks` lists a check removed because of what a function called ensures,
/// with the `ensures` that proves it: the index in `at`, which `find`'s result is, is not
/// negative by `find`'s first clause.
#[test]
fn perf_checks_names_the_ensures_that_proved_a_check() {
    let path = file("perf-checks-ensured.moddil", ENSURED);
    let out = ran(&["perf", "checks"], &path);
    assert!(out.ok(), "{}", out.stderr);
    let stdout = out.stdout.replace('\\', "/");
    let name = path.display().to_string().replace('\\', "/");
    let want = format!(
        "at:\n  \
         {name}:17:23: index out of bounds: `xs[i]`: \
         removed: `ensures 0 <= result` of `find` proves it\n\
         no checks left\n\
         1 check removed by an `ensures` of a function called\n"
    );
    assert_eq!(stdout.replace("\r\n", "\n"), want);
}

/// A divisor found to be of a refinement that is never zero, and an index found to be of one
/// below the array's length; and an index of that type nothing here found to be of it.
/// A divisor found to be of a refinement that is never zero, and an index found to be of one
/// below the array's length; and an index of that type nothing here found to be of it.
const REFINED: &str = "type NonZero = int where self != 0;
type Index = int where 0 <= self && self < 4;

fn share(n: int, d: int) -> int with fail(RefinementError) {
    let by = NonZero::new(d)?;
    n % by
}

fn pick(a: &[int; 4], n: int) -> int {
    match n {
        i: Index => a[i],
        _ => 0,
    }
}

fn given(a: &[int; 4], i: Index) -> int {
    a[i]
}

fn main() -> int {
    let a = [1, 2, 3, 4];
    share(7, 2) ?! \"not zero\" +% pick(&a, 3) +% given(&a, 2)
}
";

/// `moddil perf checks` lists a check removed because of a refinement's predicate, with the
/// refinement: the remainder by a `NonZero` just made, and the index a pattern of `Index`
/// matched. The index that is only a parameter of the type is left, as a refined value is
/// not known to be within its predicate by its type.
#[test]
fn perf_checks_names_the_refinement_that_proved_a_check() {
    let path = file("perf-checks-refined.moddil", REFINED);
    let out = ran(&["perf", "checks"], &path);
    assert!(out.ok(), "{}", out.stderr);
    let stdout = out.stdout.replace('\\', "/");
    let name = path.display().to_string().replace('\\', "/");
    let want = format!(
        "share:\n  \
         {name}:6:5: division by zero: `n % by`: \
         removed: `where self != 0` of `NonZero` proves it\n\
         pick:\n  \
         {name}:11:21: index out of bounds: `a[i]`: \
         removed: `where 0 <= self && self < 4` of `Index` proves it\n\
         given:\n  \
         {name}:17:5: index out of bounds: `a[i]`: nothing before it bounds the index\n\
         1 check left in 1 function\n\
         2 checks removed by a refinement's predicate\n"
    );
    assert_eq!(stdout.replace("\r\n", "\n"), want);
}

/// `moddil perf checks` lists each check left in the mod's functions with its place and why:
/// the sum's overflow in `total` (not the index under the comparison with `len`, nor the
/// counter's step), the index that may be negative in `at`, and nothing of `first`. A
/// function nothing reaches is listed if it has no type parameter (`unused`, not `generic`).
#[test]
fn perf_checks_lists_the_checks_left_and_why() {
    let path = file("perf-checks.moddil", CHECKED);
    let out = ran(&["perf", "checks"], &path);
    assert!(out.ok(), "{}", out.stderr);
    let stdout = out.stdout.replace('\\', "/");
    let name = path.display().to_string().replace('\\', "/");
    let want = format!(
        "total:\n  \
         {name}:5:9: overflow: `sum += v[i]`: nothing before it bounds the operands enough\n\
         at:\n  \
         {name}:12:23: index out of bounds: `xs[i]`: \
         nothing before it shows the index is not negative\n\
         unused:\n  \
         {name}:25:5: index out of bounds: `xs[0]`: \
         nothing before it shows the index is below the length\n\
         3 checks left in 3 functions\n"
    );
    assert_eq!(stdout.replace("\r\n", "\n"), want);

    let of = |function: &str| {
        moddil()
            .args(["perf", "checks"])
            .arg(&path)
            .arg(function)
            .ran()
    };
    let out = of("first");
    assert!(out.ok());
    assert_eq!(out.stdout.trim(), "no checks left");

    let out = of("missing");
    assert_eq!(out.code, Some(1));
    let stderr = &out.stderr;
    assert!(stderr.contains("`missing` is not a function"), "{stderr}");
}
