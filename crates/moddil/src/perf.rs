//! `moddil perf`: what the compiled code of a program still pays for
//! (`specs/performance.md`: Checks and their elision).

use std::collections::BTreeSet;
use std::process::ExitCode;

use moddil_mir::{Code, Instance, Mono};
use moddil_sema::{Item, Src};

use crate::program::Checked;

/// The most instances a program may reach before the listing gives up.
const INSTANCES: usize = 100_000;

/// `moddil perf checks`: for each function of the mod that is compiled as it is written (one
/// its `main` and its tests reach, and each other function with no type parameter, which a
/// program that uses the mod may call), or `only` alone, by its name, the checks left in its
/// compiled code once those its own conditions prove are removed, each with where it is and
/// why it was left. A generic function nothing reaches has no compiled form to list. A check of a
/// function of the prelude's whose code was put where it is called is the caller's, at the
/// call. A check removed because of what a function called ensures, or of a refinement's
/// predicate where a value was found to be of it, is listed too, with what proves it.
pub(crate) fn checks(checked: &Checked, only: Option<&str>) -> Result<ExitCode, String> {
    let (db, program, files) = (&checked.db, checked.program, &checked.files);
    let items = checked.items();
    let mut roots: Vec<Instance> = (items.main_fn().into_iter())
        .map(Item::Fn)
        .chain(checked.tests().into_iter().map(Item::Test))
        .map(|item| Instance::new(item, Vec::new()))
        .collect();
    // A function nothing here reaches, which has one compiled form: no type parameter, its
    // own or its impl's.
    for (f, sig) in items.fns.iter().enumerate() {
        let whole = sig.has_body
            && sig.src.is_file()
            && sig.generics.params.is_empty()
            && items.mod_of(sig.module) == 0
            && Some(f as u32) != items.main_fn();
        if whole {
            roots.push(Instance::new(Item::Fn(f as u32), Vec::new()));
        }
    }
    if roots.is_empty() {
        return Err(format!(
            "{} has no function with a body and no tests: nothing of it is compiled",
            checked.name
        ));
    }
    let mono = Mono::new(db, program, moddil_syntax::target::Target::host());
    let reached = moddil_mir::collect(&mono, &roots, INSTANCES)
        .ok_or("the program's instances have no end")?;
    let (mut listed, mut functions, mut total) = (BTreeSet::new(), 0, 0);
    let (mut ensured, mut refined) = (0, 0);
    for (code, _) in reached.instances.iter() {
        let Code::Item(instance) = code else { continue };
        // The mod's own code: a function's, a test's, or a closure's written in one.
        let module = match instance.item.owner() {
            Item::Fn(f) => items.fns[f as usize].module,
            Item::Test(t) => items.tests[t as usize].module,
            Item::Closure(..) => continue,
        };
        let Some(body) = mono.body(instance.item) else {
            continue;
        };
        let Src::File(file) = body.src else { continue };
        if items.mod_of(module) != 0 || only.is_some_and(|name| body.name != name) {
            continue;
        }
        let left = mono.checks_left(instance).unwrap_or_default();
        // An item's instances have the same source: each check of it is listed once.
        let (mut lines, mut gone) = (Vec::new(), Vec::new());
        let (name, text) = &files[file as usize];
        // A check as a line: where it is, its class, its source and what is said of it.
        let entry = |range: moddil_syntax::TextRange,
                     class: moddil_mir::TrapClass,
                     within: &Option<String>,
                     said: &str| {
            let (line, col) = moddil_syntax::line_col(text, range.start);
            let source = text
                .get(range.start as usize..range.end as usize)
                .unwrap_or_default();
            let source: String = source.split_whitespace().collect::<Vec<_>>().join(" ");
            let within = match within {
                Some(callee) => format!(" (in `{callee}`)"),
                None => String::new(),
            };
            format!("  {name}:{line}:{col}: {class}: `{source}`{within}: {said}")
        };
        for check in left {
            let entry = entry(check.range, check.class, &check.within, check.why.text());
            if listed.insert((instance.item, entry.clone())) {
                lines.push(entry);
            }
        }
        for check in mono.checks_ensured(instance).unwrap_or_default() {
            let said = match &check.by[..] {
                [] if check.marked => {
                    "removed: what was found to be of its refinement before it proves it"
                        .to_string()
                }
                [] => "removed: what the functions called before it ensure proves it".to_string(),
                [one] => format!("removed: {one} proves it"),
                by => format!("removed: {} prove it", by.join(" and ")),
            };
            let entry = entry(check.range, check.class, &check.within, &said);
            if listed.insert((instance.item, entry.clone())) {
                gone.push(entry);
                if check.marked {
                    refined += 1;
                } else {
                    ensured += 1;
                }
            }
        }
        if lines.is_empty() && gone.is_empty() {
            continue;
        }
        functions += usize::from(!lines.is_empty());
        total += lines.len();
        println!("{}:", body.name);
        for line in lines.iter().chain(&gone) {
            println!("{line}");
        }
    }
    match (total, only) {
        (0, Some(name)) if !reached_named(&mono, &reached, name) => {
            return Err(format!(
                "`{name}` is not a function of {} that is compiled: one with no type parameter, \
                 or one its `main` or its tests reach",
                checked.name
            ));
        }
        (0, _) => println!("no checks left"),
        _ => println!(
            "{total} check{} left in {functions} function{}",
            if total == 1 { "" } else { "s" },
            if functions == 1 { "" } else { "s" }
        ),
    }
    if ensured > 0 {
        println!(
            "{ensured} check{} removed by an `ensures` of a function called",
            if ensured == 1 { "" } else { "s" }
        );
    }
    if refined > 0 {
        println!(
            "{refined} check{} removed by a refinement's predicate",
            if refined == 1 { "" } else { "s" }
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// Whether an item called `name` is among `reached`.
fn reached_named(mono: &Mono<'_>, reached: &moddil_mir::Reached, name: &str) -> bool {
    reached.instances.iter().any(|(code, _)| match code {
        Code::Item(i) => mono.body(i.item).is_some_and(|b| b.name == name),
        _ => false,
    })
}
