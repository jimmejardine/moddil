//! Evaluating the calls in a program's lengths while it is collected (`generic.const.4`): sema
//! asks through the [`Evaluator`](moddil_sema::Evaluator) it is given.
//!
//! The calls run in a copy of the program, in a database of its own that evaluates no calls:
//! each is the initialiser of a const item added at the end of its file, `const __LEN_0: int =
//! table_size();`, so the rules of compile-time code hold for it (`comptime.const-fn.2`). Only
//! errors in those items count, for the lengths that call are errors there. A `const fn` whose
//! own code needs such a length runs once the call is known: each round writes the values found
//! so far in place of their calls, until a round finds none.

use std::panic::AssertUnwindSafe;

use moddil_sema::{Item, LengthRequest, Src};
use salsa::Setter;

use crate::value::Value;
use crate::{Stop, TrapClass};

/// The name of the const item for call `k`.
fn name(k: usize) -> String {
    format!("__LEN_{k}")
}

/// The value of each of `request`'s calls, or why it has none.
pub(crate) fn evaluate(request: &LengthRequest) -> Vec<Result<i64, String>> {
    let mut out: Vec<Option<Result<i64, String>>> = vec![None; request.calls.len()];
    loop {
        let found = round(request, &mut out);
        if !found || out.iter().all(|v| matches!(v, Some(Ok(_)))) {
            break;
        }
    }
    out.into_iter()
        .map(|v| v.unwrap_or_else(|| Err("it could not be evaluated".to_string())))
        .collect()
}

/// One round: the values found so far written in place of their calls, and the others run.
/// Whether it found a value.
fn round(request: &LengthRequest, out: &mut [Option<Result<i64, String>>]) -> bool {
    let mut files = request.files.clone();
    // The known values, from the end of each file, so the earlier ranges stay where they are.
    let mut known: Vec<(usize, &(u32, u32, u32))> = request
        .calls
        .iter()
        .enumerate()
        .filter(|(k, _)| matches!(out[*k], Some(Ok(_))))
        .collect();
    known.sort_by_key(|(_, c)| (c.0, std::cmp::Reverse(c.1)));
    let mut last_start: Option<(u32, u32)> = None;
    for (k, &(f, s, e)) in known {
        // A call inside one already written is gone with it.
        if last_start.is_some_and(|(lf, ls)| lf == f && e > ls) {
            continue;
        }
        if let Some(Ok(v)) = &out[k] {
            files[f as usize]
                .1
                .replace_range(s as usize..e as usize, &format!("({v})"));
        }
        last_start = Some((f, s));
    }
    // The others, each as a const item at the end of its file: added to the program built, as
    // the compiler's own.
    let mut probe = crate::tags::build(&files, &request.mods);
    let mut ranges = Vec::new();
    for (k, &(f, s, e)) in request.calls.iter().enumerate() {
        if matches!(out[k], Some(Ok(_))) {
            continue;
        }
        let call = request.files[f as usize].1[s as usize..e as usize].to_string();
        let text = &mut files[f as usize].1;
        text.push('\n');
        let start = text.len() as u32;
        text.push_str(&format!("const {}: int = {call};", name(k)));
        ranges.push((k, f, start, text.len() as u32));
    }
    for (f, file) in files.iter().enumerate() {
        let source = probe.program.files(&probe.db)[f].source;
        if *source.text(&probe.db) != file.1 {
            source.set_text(&mut probe.db).to(file.1.clone());
        }
    }
    let (db, program) = (&probe.db, probe.program);
    let errors = moddil_mir::diagnostics(db, program);
    let tree = moddil_sema::item_tree(db, program);
    let mut found = false;
    for (k, f, start, end) in ranges {
        if let Some(d) = errors.iter().find(|d| {
            d.severity == moddil_sema::Severity::Error
                && d.file == f
                && d.range.start >= start
                && d.range.start <= end
        }) {
            out[k] = Some(Err(d.message.clone()));
            continue;
        }
        let Some(i) = tree
            .fns
            .iter()
            .position(|g| g.name == name(k) && g.src == Src::File(f))
        else {
            out[k] = Some(Err("it could not be evaluated".to_string()));
            continue;
        };
        let item = Item::Fn(i as u32);
        let fuel = crate::fuel_of(db, program, item);
        // A body it reaches with errors (one needing a length not yet known) cannot run.
        let run = std::panic::catch_unwind(AssertUnwindSafe(|| {
            crate::machine::with_sound_bodies(|| {
                crate::machine::run(
                    db,
                    program,
                    item,
                    &[],
                    &mut |_, _, _| {},
                    crate::machine::Run {
                        fuel: Some(fuel),
                        ..Default::default()
                    },
                )
            })
        }));
        out[k] = Some(match run {
            Err(_) => Err(
                "code it runs has errors, or needs a length that cannot be worked out \
                 before this one"
                    .to_string(),
            ),
            Ok(Ok(Value::Int(v))) => {
                found = true;
                Ok(v)
            }
            Ok(Ok(_)) => Err("it is not an `int`".to_string()),
            Ok(Err(Stop::Trap(t))) if t.class == TrapClass::OutOfFuel => Err(format!(
                "evaluating it when compiling takes more than {fuel} steps (`#[fuel(n)]` on the \
                 `const fn` allows more)"
            )),
            Ok(Err(Stop::Trap(t))) => Err(match t.reason {
                Some(r) => format!("evaluating it when compiling traps: {r}"),
                None => format!("evaluating it when compiling traps: {}", t.class.name()),
            }),
            Ok(Err(Stop::Failed { .. })) => Err("evaluating it when compiling fails".to_string()),
            Ok(Err(Stop::TimedOut)) => {
                Err("evaluating it when compiling runs out of time".to_string())
            }
        });
    }
    found
}
