//! `moddil explain`: what the compiler writes for a program's items (`toolchain.explain.1`).

use std::process::ExitCode;

use crate::program::Checked;

/// `moddil explain`: each piece of the expansion of the program's files (or of `item`'s), under
/// a comment saying what it comes from, in the formatter's layout.
pub(crate) fn run(checked: &Checked, item: Option<&str>) -> Result<ExitCode, String> {
    let (db, program, files) = (&checked.db, checked.program, &checked.files);
    let pieces: Vec<moddil_sema::Explained> = moddil_sema::explain(db, program)
        .into_iter()
        .filter(|e| item.is_none_or(|i| e.item == i))
        .collect();
    if pieces.is_empty() {
        return Err(match item {
            Some(i) => format!("nothing is written for `{i}`"),
            None => "nothing is written for this program's items".to_string(),
        });
    }
    let mut last = None;
    for e in &pieces {
        let (name, text) = &files[e.file as usize];
        // What it comes from, once for the pieces of each attribute or literal.
        if last != Some((e.file, e.origin)) {
            let line = moddil_syntax::line_col(text, e.origin.start).0 + 1;
            let from = text
                .get(e.origin.start as usize..e.origin.end as usize)
                .unwrap_or_default();
            let from: String = from.split_whitespace().collect::<Vec<_>>().join(" ");
            println!("// {}: {from} ({name}:{line})", e.item);
            last = Some((e.file, e.origin));
        }
        match moddil_fmt::format(&e.text) {
            Ok(t) => print!("{t}"),
            Err(_) => println!("{}", e.text),
        }
        if let Some(t) = &e.template {
            println!("// its members: the template of `{t}` (`#[derive_by({t})]`), for this type");
        }
        println!();
    }
    Ok(ExitCode::SUCCESS)
}
