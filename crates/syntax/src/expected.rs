//! What a `// =>` comment says a test's line gives (`item.test.value.1`, `item.test.value.2`):
//! its value, and, under the parallel runtime, whose tasks run in whatever order, the others it
//! may give: `// => v (in parallel, also w; x)`, `// => v (in parallel, in any order)` for a
//! tuple or array whose parts may come in another order, or both, `(in parallel, in any order,
//! also w; x)`; or `// => fail(E)`, a line that fails with an error shown `E`
//! (`item.test.fail.1`). A value that depends on the width of a pointer (`num.types.2`) gives
//! wasm32's last: `// => v (on wasm32, w)`. `moddil test` and the conformance suite read them
//! alike.

/// What runs a test, as far as the value of a `// =>` line depends on it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Runner {
    /// The parallel runtime, whose tasks run in whatever order.
    pub parallel: bool,
    /// A wasm32 target, whose `usize` and `isize` are 32 bits wide.
    pub wasm32: bool,
}

/// A `// =>` comment's expectation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expected<'a> {
    /// The value.
    pub value: &'a str,
    /// The other values it may have under the parallel runtime.
    pub also: Vec<&'a str>,
    /// Whether, under the parallel runtime, the parts of the value, or of one of the others, may
    /// come in any order.
    pub any_order: bool,
    /// The value on wasm32, if it is another.
    pub wasm32: Option<&'a str>,
}

impl Expected<'_> {
    /// Whether `seen` is what it says for `runner`: the value (wasm32's on wasm32), or, under
    /// the parallel runtime, one of the others it may be.
    pub fn accepts(&self, seen: &str, runner: Runner) -> bool {
        let value = self.value_on(runner);
        // `// => fail(E)`: the line fails with an error shown as `E` (`item.test.fail.1`),
        // which the line's value shows as `Err(E)`.
        if let Some(e) = value
            .strip_prefix("fail(")
            .and_then(|v| v.strip_suffix(')'))
        {
            return seen.strip_prefix("Err(").and_then(|s| s.strip_suffix(')')) == Some(e);
        }
        let one = |v: &str| seen == v || self.any_order && parts(seen) == parts(v);
        seen == value || runner.parallel && (one(value) || self.also.iter().any(|&a| one(a)))
    }

    /// The value it says for `runner`: wasm32's on wasm32.
    fn value_on(&self, runner: Runner) -> &str {
        match self.wasm32 {
            Some(w) if runner.wasm32 => w,
            _ => self.value,
        }
    }

    /// What is wrong with the values its line had, `seen`, for `runner`: that it never ran,
    /// or each value that is not what it says.
    pub fn wrong(&self, seen: &[&str], runner: Runner) -> Vec<String> {
        let value = self.value_on(runner);
        if seen.is_empty() {
            return vec![format!("expected {value}, but the line never ran")];
        }
        seen.iter()
            .filter(|v| !self.accepts(v, runner))
            .map(|v| format!("expected {value}, found {v}"))
            .collect()
    }

    /// For `// => fail(E)`, the error as shown: `E`.
    pub fn fails(&self) -> Option<&str> {
        self.value.strip_prefix("fail(")?.strip_suffix(')')
    }
}

/// The expectation of line comment `comment`, if it is a `// =>` one; an error for one without
/// a value, or with `(in parallel, also …` or `(on wasm32, …` and no `)`.
pub fn expected(comment: &str) -> Option<Result<Expected<'_>, String>> {
    let mut rest = comment.strip_prefix("// =>")?.trim();
    let mut wasm32 = None;
    if let Some((v, w)) = rest.split_once(" (on wasm32, ") {
        let Some(w) = w.strip_suffix(')') else {
            return Some(Err("`(on wasm32, …)` without its `)`".to_string()));
        };
        if w.trim().is_empty() {
            return Some(Err("`(on wasm32, …)` without a value".to_string()));
        }
        rest = v.trim();
        wasm32 = Some(w.trim());
    }
    let mut e = Expected {
        value: rest,
        also: Vec::new(),
        any_order: false,
        wasm32,
    };
    if let Some((v, how)) = rest.split_once(" (in parallel, ") {
        let Some(how) = how.strip_suffix(')') else {
            return Some(Err("`(in parallel, …)` without its `)`".to_string()));
        };
        e.value = v.trim();
        let also = match how.strip_prefix("in any order") {
            Some(rest) => {
                e.any_order = true;
                rest.strip_prefix(", ").unwrap_or(rest)
            }
            None => how,
        };
        if !also.is_empty() {
            let Some(also) = also.strip_prefix("also ") else {
                return Some(Err(
                    "`(in parallel, …)` is `in any order`, `also v; w`, or both".to_string(),
                ));
            };
            e.also = also.split("; ").map(str::trim).collect();
        }
    }
    if e.value.is_empty() {
        return Some(Err("`// =>` without a value".to_string()));
    }
    Some(Ok(e))
}

/// The parts of a value shown as Moddil source, the top-level elements of a tuple or an array,
/// sorted: what `(in parallel, in any order)` compares.
fn parts(v: &str) -> Vec<&str> {
    let inner = v
        .strip_prefix('(')
        .and_then(|v| v.strip_suffix(')'))
        .or_else(|| v.strip_prefix('[').and_then(|v| v.strip_suffix(']')))
        .unwrap_or(v);
    let mut out = Vec::new();
    let (mut depth, mut start) = (0i32, 0);
    for (i, c) in inner.char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                out.push(inner[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(inner[start..].trim());
    out.sort_unstable();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const PARALLEL: Runner = Runner {
        parallel: true,
        wasm32: false,
    };

    #[test]
    fn values_and_what_they_may_be_in_parallel() {
        let e = expected("// => 3").unwrap().unwrap();
        assert!(e.accepts("3", PARALLEL) && !e.accepts("4", PARALLEL));
        let e = expected("// => -2 (in parallel, also -1; 0)")
            .unwrap()
            .unwrap();
        assert_eq!((e.value, e.also.clone()), ("-2", vec!["-1", "0"]));
        assert!(e.accepts("-1", PARALLEL) && !e.accepts("-1", Runner::default()));
        let e = expected("// => (Some(1), Some((2, 3))) (in parallel, in any order)")
            .unwrap()
            .unwrap();
        assert!(e.accepts("(Some((2, 3)), Some(1))", PARALLEL));
        assert!(!e.accepts("(Some((2, 3)), Some(1))", Runner::default()));
        assert!(!e.accepts("(Some(2), Some(1))", PARALLEL));
        let e = expected("// => (1, 2) (in parallel, in any order, also (1, 3))")
            .unwrap()
            .unwrap();
        assert!(
            e.accepts("(3, 1)", PARALLEL)
                && e.accepts("(2, 1)", PARALLEL)
                && !e.accepts("(3, 2)", PARALLEL)
        );
        assert!(
            expected("// => 1 (in parallel, sometimes 2)")
                .unwrap()
                .is_err()
        );
        assert!(expected("// =>").unwrap().is_err());
        assert!(expected("// => 1 (in parallel, also 2").unwrap().is_err());
        assert!(expected("// a comment").is_none());
    }

    #[test]
    fn a_value_of_its_own_on_wasm32() {
        let wasm32 = Runner {
            parallel: false,
            wasm32: true,
        };
        let e = expected("// => 18446744073709551615 (on wasm32, 4294967295)")
            .unwrap()
            .unwrap();
        assert_eq!(
            (e.value, e.wasm32),
            ("18446744073709551615", Some("4294967295"))
        );
        assert!(e.accepts("18446744073709551615", Runner::default()));
        assert!(!e.accepts("4294967295", Runner::default()));
        assert!(e.accepts("4294967295", wasm32) && !e.accepts("18446744073709551615", wasm32));
        let e = expected("// => 3").unwrap().unwrap();
        assert!(e.accepts("3", wasm32));
        let e = expected("// => 1 (in parallel, also 2) (on wasm32, 3)")
            .unwrap()
            .unwrap();
        assert_eq!(
            (e.value, e.also.clone(), e.wasm32),
            ("1", vec!["2"], Some("3"))
        );
        assert!(expected("// => 1 (on wasm32, 2").unwrap().is_err());
        assert!(expected("// => 1 (on wasm32, )").unwrap().is_err());
    }
}
