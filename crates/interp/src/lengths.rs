//! Evaluating the calls in a program's lengths while it is collected (`generic.const.4`): sema
//! asks through the [`Evaluator`](moddil_sema::Evaluator) it is given.
//!
//! The calls run in a copy of the program, in a database of its own that evaluates no calls:
//! each is the initialiser of a const item added at the end of its file, `const __LEN_0: int =
//! table_size();`, so the rules of compile-time code hold for it (`comptime.const-fn.2`). Only
//! errors in those items count, for the lengths that call are errors there. A `const fn` whose
//! own code needs such a length runs once the call is known: each round writes the values found
//! so far in place of their calls, until a round finds none.
//!
//! The const items the request names (`generic.const.5`) are in the copy as they are written,
//! and are run there each round until they have a value.

use std::panic::AssertUnwindSafe;

use moddil_sema::{Evaluated, Item, LengthRequest, Lengths, Src};
use salsa::Setter;

use crate::value::Value;
use crate::{Stop, TrapClass};

/// The name of the const item for call `k`.
fn name(k: usize) -> String {
    format!("__LEN_{k}")
}

/// The value of each of `request`'s calls and items, or why it has none.
pub(crate) fn evaluate(request: &LengthRequest) -> Lengths {
    let mut out: Vec<Option<Result<i64, String>>> = vec![None; request.calls.len()];
    let mut items: Vec<Option<Result<Evaluated, String>>> = vec![None; request.items.len()];
    loop {
        let found = round(request, &mut out, &mut items);
        if !found
            || (out.iter().all(|v| matches!(v, Some(Ok(_))))
                && items.iter().all(|v| matches!(v, Some(Ok(_)))))
        {
            break;
        }
    }
    fn all<T>(found: Vec<Option<Result<T, String>>>) -> Vec<Result<T, String>> {
        found
            .into_iter()
            .map(|v| v.unwrap_or_else(|| Err("it could not be evaluated".to_string())))
            .collect()
    }
    Lengths {
        calls: all(out),
        items: all(items),
    }
}

/// What running `item` for a value when compiling gave, as `value` reads it.
fn run<T>(
    db: &dyn moddil_sema::Db,
    program: moddil_sema::Program,
    item: Item,
    value: impl FnOnce(Value) -> Result<T, String>,
) -> Result<T, String> {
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
    match run {
        Err(_) => Err(
            "code it runs has errors, or needs a length that cannot be worked out \
             before this one"
                .to_string(),
        ),
        Ok(Ok(v)) => value(v),
        Ok(Err(Stop::Trap(t))) if t.class == TrapClass::OutOfFuel => Err(format!(
            "evaluating it when compiling takes more than {fuel} steps (`#[fuel(n)]` on the \
             `const fn` allows more)"
        )),
        Ok(Err(Stop::Trap(t))) => Err(match t.reason {
            Some(r) => format!("evaluating it when compiling traps: {r}"),
            None => format!("evaluating it when compiling traps: {}", t.class.name()),
        }),
        Ok(Err(Stop::Failed { .. })) => Err("evaluating it when compiling fails".to_string()),
        Ok(Err(Stop::TimedOut)) => Err("evaluating it when compiling runs out of time".to_string()),
    }
}

/// The parts of `v`, a value a const parameter may have.
fn parts(v: &Value) -> Result<Evaluated, String> {
    match v {
        Value::Int(n) => Ok(Evaluated::Int(*n)),
        Value::Bool(b) => Ok(Evaluated::Bool(*b)),
        Value::Char(c) => Ok(Evaluated::Char(*c)),
        Value::Str(s) => Ok(Evaluated::Str(s.to_string())),
        Value::Borrowed(v, false) => parts(v),
        Value::Adt {
            variant, fields, ..
        } => Ok(Evaluated::Adt(
            *variant,
            fields.iter().map(parts).collect::<Result<_, _>>()?,
        )),
        _ => Err("its value is not one a const parameter may have".to_string()),
    }
}

/// One round: the values found so far written in place of their calls, and the others run,
/// with the items that have no value yet. Whether it found a value.
fn round(
    request: &LengthRequest,
    out: &mut [Option<Result<i64, String>>],
    items: &mut [Option<Result<Evaluated, String>>],
) -> bool {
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
        let value = run(db, program, item, |v| match v {
            Value::Int(v) => Ok(v),
            _ => Err("it is not an `int`".to_string()),
        });
        found |= value.is_ok();
        out[k] = Some(value);
    }
    for (k, (f, name)) in request.items.iter().enumerate() {
        if matches!(items[k], Some(Ok(_))) {
            continue;
        }
        let item = tree.fns.iter().position(|g| {
            g.name == *name && g.src == Src::File(*f) && g.container == moddil_sema::Container::Free
        });
        let value = match item {
            // An error in the item itself is reported where it is written.
            Some(i)
                if !errors.iter().any(|d| {
                    d.severity == moddil_sema::Severity::Error
                        && d.file == *f
                        && tree.fns[i].node.start <= d.range.start
                        && d.range.start <= tree.fns[i].node.end
                }) =>
            {
                run(db, program, Item::Fn(i as u32), |v| parts(&v))
            }
            _ => Err("it could not be evaluated".to_string()),
        };
        found |= value.is_ok();
        items[k] = Some(value);
    }
    found
}
