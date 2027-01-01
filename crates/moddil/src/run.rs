//! `moddil run`: a program's `main` natively, on the MIR interpreter or as WebAssembly.

use moddil_cast::Fit;
use moddil_sema::{FnId, ItemTree};
use std::process::ExitCode;

use moddil_backend::Options;
use moddil_interp::Value;
use moddil_syntax::Runner;

use crate::program::Checked;
use crate::report::Stopped;

/// `moddil run`: `main` run on `runner`, native code with `options`, with the program's arguments
/// `args`, its result printed.
pub(crate) fn run(
    checked: &Checked,
    (runner, options): (Runner, Options),
    args: Vec<String>,
) -> Result<ExitCode, String> {
    let main = checked.main_fn()?;
    let (db, program) = (&checked.db, checked.program);
    let started = std::time::Instant::now();
    // `--timings`: where the code came from.
    let ready = |kept: bool| {
        if crate::program::TIMINGS.get() == Some(&true) {
            let took = crate::program::took(started.elapsed());
            if kept {
                eprintln!("timings: the code from the cache, read in {took}");
            } else {
                eprintln!("timings: the code generated in {took}");
            }
        }
    };
    // And of which mods, where it is kept a mod at a time.
    let ready_parts = |kept: bool, parts: &[moddil_backend::CodePart]| {
        ready(kept);
        if crate::program::TIMINGS.get() == Some(&true)
            && let Some(line) = crate::program::code_parts(parts)
        {
            eprintln!("timings: {line}");
        }
    };
    let result = match runner {
        Runner::Native | Runner::Parallel | Runner::OneThread => {
            moddil_native::run_main_kept(db, program, main, args, options, &ready_parts)
                .map_err(|stop| Stopped::native(db, program, stop))
        }
        Runner::Interp => interpreted(checked, main, args),
        Runner::Llvm => unreachable!("no flag asks for it: LLVM's code is built"),
        Runner::Wasm => moddil_wasm::Hosts::new()
            .run_main_kept(db, program, main, &args, &ready)
            .map_err(|stop| Stopped::wasm(db, program, stop)),
    };
    match result {
        // An `ExitCode` (`main.exit.1`): the number it stands for.
        Ok((_, Some(code))) => Ok(ExitCode::from(code)),
        Ok((shown, None)) => {
            if shown != "()" {
                println!("{shown}");
            }
            Ok(ExitCode::SUCCESS)
        }
        Err(Stopped::Broken(why)) => Err(why),
        Err(stopped) => {
            stopped.report(&mut std::io::stderr(), &checked.files);
            Ok(match stopped {
                Stopped::Trap { .. } => ExitCode::from(moddil_interp::TRAPPED),
                _ => ExitCode::FAILURE,
            })
        }
    }
}

/// `main` on the MIR interpreter: its result as Moddil source, and the process's exit code if
/// it gives an `ExitCode`, as the compiled runs give them.
fn interpreted(
    checked: &Checked,
    main: FnId,
    args: Vec<String>,
) -> Result<(String, Option<u8>), Stopped> {
    let items = checked.items();
    // The root capabilities `main` takes (`main.root.1`): checked, so each is a struct marked
    // `#[root_capability]`, made here with its fields (its handle) zero.
    let roots: Vec<Value> = items.fns[main]
        .params
        .iter()
        .map(|p| match p.ty {
            moddil_sema::Ty::Adt(adt, ..) => Value::Adt {
                adt,
                variant: 0,
                fields: items.adts[adt].variants[0]
                    .fields
                    .iter()
                    .map(|_| Value::Int(0))
                    .collect(),
            },
            _ => unreachable!("a checked `main` takes root capabilities"),
        })
        .collect();
    let value = moddil_interp::run_main(&checked.db, checked.program, main, &roots, args)
        .map_err(|stop| Stopped::interpreted(stop, items))?;
    Ok((value.render(items), exit_code(items, &value)))
}

/// The process's exit code for `main`'s result, if it is an `ExitCode` (`main.exit.1`): the
/// number its variant stands for, or the one it holds.
fn exit_code(items: &ItemTree, value: &Value) -> Option<u8> {
    let Value::Adt {
        adt,
        variant,
        fields,
    } = value
    else {
        return None;
    };
    if !items.is_exit_code(*adt) {
        return None;
    }
    let named = moddil_sema::EXIT_CODES.get(*variant as usize);
    Some(match (named, fields.first()) {
        (Some(&c), _) => c,
        (None, Some(Value::Int(n))) => (*n).clamp(0, 255).fit::<u8>(),
        _ => 1,
    })
}
