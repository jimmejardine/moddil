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

use moddil_cast::{Fit, Low};
use std::collections::HashMap;
use std::panic::AssertUnwindSafe;

use moddil_sema::{Evaluated, FileId, FnId, Item, LengthRequest, Lengths, Src};
use salsa::Setter;

use crate::value::Value;
use crate::{Stop, TrapClass};

/// The name of the const item for call `k`.
fn name(k: usize) -> String {
    format!("__LEN_{k}")
}

/// The value of each of `request`'s calls and items, or why it has none.
pub(crate) fn evaluate(request: &LengthRequest) -> Lengths {
    let mut found = Lengths {
        calls: vec![Err(UNKNOWN.to_string()); request.calls.len()],
        items: vec![Err(UNKNOWN.to_string()); request.items.len()],
    };
    loop {
        let more = round(request, &mut found);
        if !more || (found.calls.iter().all(Result::is_ok) && found.items.iter().all(Result::is_ok))
        {
            break;
        }
    }
    found
}

/// Why a call or an item has no value before it is run.
const UNKNOWN: &str = "it could not be evaluated";

/// What the copy of the program a round runs in is told: the values found so far, for the code
/// that needs them (a `const fn` naming a const item that was run, `File<MADE>`).
struct Known {
    /// The calls' values, by where each is in the copy.
    calls: HashMap<(FileId, u32, u32), Evaluated>,
    /// The items' values.
    items: HashMap<(FileId, String), Evaluated>,
}

impl moddil_sema::Evaluator for Known {
    fn tag_fields(&self, _: &moddil_sema::TagRequest) -> moddil_sema::TagAnswer {
        moddil_sema::TagAnswer::Failed("no tag is evaluated here".to_string())
    }

    fn evaluates_tags(&self) -> bool {
        false
    }

    fn lengths(&self, request: &LengthRequest) -> Lengths {
        let not_yet = || Err("it is not known yet".to_string());
        Lengths {
            calls: request
                .calls
                .iter()
                .map(|c| self.calls.get(c).cloned().map_or_else(not_yet, Ok))
                .collect(),
            items: request
                .items
                .iter()
                .map(|i| self.items.get(i).cloned().map_or_else(not_yet, Ok))
                .collect(),
        }
    }
}

/// What running `item` for a value when compiling gave, as `value` reads it.
fn run<T>(
    db: &dyn moddil_sema::Db,
    program: moddil_sema::Program,
    item: Item,
    observer: crate::Observer<'_>,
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
                observer,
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
        Ok(Err(Stop::PerBuild(f))) => Err(crate::per_build(&f)),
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

/// One round: the values found so far written in place of their calls, or told to the copy of
/// the program, and the others run, with the items that have no value yet. Whether it found a
/// value.
fn round(request: &LengthRequest, found: &mut Lengths) -> bool {
    let mut files = request.files.clone();
    // The known `int`s, from the end of each file, so the earlier ranges stay where they are.
    let mut known: Vec<(i64, &(FileId, u32, u32))> = request
        .calls
        .iter()
        .zip(&found.calls)
        .filter_map(|(c, v)| match v {
            Ok(Evaluated::Int(v)) => Some((*v, c)),
            _ => None,
        })
        .collect();
    known.sort_by_key(|(_, c)| (c.0, std::cmp::Reverse(c.1)));
    // What was written: each one's file, where it was, and how much longer the text is for it.
    let mut written: Vec<(FileId, u32, u32, i64)> = Vec::new();
    let mut last_start: Option<(FileId, u32)> = None;
    for (v, &(f, s, e)) in known {
        // A call inside one already written is gone with it.
        if last_start.is_some_and(|(lf, ls)| lf == f && e > ls) {
            continue;
        }
        let text = format!("({v})");
        written.push((f, s, e, text.len().fit::<i64>() - i64::from(e - s)));
        files[f.index()]
            .1
            .replace_range(s as usize..e as usize, &text);
        last_start = Some((f, s));
    }
    // The other known values, by where their calls now are.
    let moved = |f: FileId, at: u32| -> u32 {
        let by: i64 = written
            .iter()
            .filter(|w| w.0 == f && w.2 <= at)
            .map(|w| w.3)
            .sum();
        (i64::from(at) + by).low::<u32>()
    };
    let mut told = Known {
        calls: HashMap::new(),
        items: HashMap::new(),
    };
    for (&(f, s, e), v) in request.calls.iter().zip(&found.calls) {
        let inside = written.iter().any(|w| w.0 == f && w.1 <= s && e <= w.2);
        if let Ok(v) = v
            && !inside
        {
            told.calls.insert((f, moved(f, s), moved(f, e)), v.clone());
        }
    }
    for (i, v) in request.items.iter().zip(&found.items) {
        if let Ok(v) = v {
            told.items.insert(i.clone(), v.clone());
        }
    }
    // The others, each as an item at the end of its file: added to the program built, as the
    // compiler's own. One whose value may be of any type is a function that only has it, the
    // value read as an observed one's is.
    // What is added after this is the compiler's.
    let written_files = files.clone();
    let mut ranges = Vec::new();
    for (k, &(f, s, e)) in request.calls.iter().enumerate() {
        if found.calls[k].is_ok() {
            continue;
        }
        let call = request.files[f.index()].1[s as usize..e as usize].to_string();
        let text = &mut files[f.index()].1;
        text.push('\n');
        let start = text.len().fit::<u32>();
        if request.whole[k] {
            text.push_str(&format!(
                "const fn {}() {{\n    {call}  // =>\n    ;\n}}",
                name(k)
            ));
        } else {
            text.push_str(&format!("const {}: int = {call};", name(k)));
        }
        ranges.push((k, f, start, text.len().fit::<u32>()));
    }
    let mut probe = crate::tags::build_for(
        &written_files,
        &request.mods,
        request.target,
        moddil_sema::Database::with_evaluator(std::sync::Arc::new(told)),
    );
    for (f, file) in files.iter().enumerate() {
        let source = probe.program.files(&probe.db)[f].source;
        if *source.text(&probe.db) != file.1 {
            source.set_text(&mut probe.db).to(file.1.clone());
        }
    }
    let (db, program) = (&probe.db, probe.program);
    let errors = moddil_ownership::diagnostics(db, program);
    let tree = moddil_sema::item_tree(db, program);
    let mut more = false;
    for (k, f, start, end) in ranges {
        if let Some(d) = errors.iter().find(|d| {
            d.severity == moddil_sema::Severity::Error
                && d.file == f
                && d.range.start >= start
                && d.range.start <= end
        }) {
            found.calls[k] = Err(d.message.clone());
            continue;
        }
        let Some(i) = tree
            .fns
            .iter()
            .position(|g| g.name == name(k) && g.src == Src::File(f))
        else {
            found.calls[k] = Err(UNKNOWN.to_string());
            continue;
        };
        let item = Item::Fn(FnId::new(i));
        let value = if request.whole[k] {
            let mut seen = None;
            run(
                db,
                program,
                item,
                &mut |file, range, v| {
                    if file == f && range.start >= start && range.start <= end {
                        seen = Some(v);
                    }
                },
                |_| Ok(()),
            )
            .and_then(|()| seen.ok_or_else(|| UNKNOWN.to_string()))
            .and_then(|v| parts(&v))
        } else {
            run(db, program, item, &mut |_, _, _| {}, |v| match v {
                Value::Int(v) => Ok(Evaluated::Int(v)),
                _ => Err("it is not an `int`".to_string()),
            })
        };
        more |= value.is_ok();
        found.calls[k] = value;
    }
    for (k, (f, name)) in request.items.iter().enumerate() {
        if found.items[k].is_ok() {
            continue;
        }
        let item = tree.fns.id_of(|g| {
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
                run(db, program, Item::Fn(i), &mut |_, _, _| {}, |v| parts(&v))
            }
            _ => Err(UNKNOWN.to_string()),
        };
        more |= value.is_ok();
        found.items[k] = value;
    }
    more
}
