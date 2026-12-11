//! `moddil lock` and `moddil audit`: the program's supply chain (`mod.caps.2`).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// `moddil lock` and `moddil audit` (`mod.caps.2`): writes the lockfile of the program whose
/// root mod is in `dir`, or lists its mods' capabilities and C code and what changed since the
/// lockfile, failing if a capability or C code did.
pub(crate) fn run(
    project: &moddil_project::Project,
    dir: &Path,
    audit: bool,
) -> Result<ExitCode, String> {
    use moddil_project::audit;
    let base = if dir.is_dir() {
        dir.to_path_buf()
    } else {
        dir.parent().map_or_else(PathBuf::new, Path::to_path_buf)
    };
    let lockfile = base.join(audit::LOCKFILE);
    let now = audit::locked(project);
    if !audit {
        std::fs::write(&lockfile, audit::lock_text(&now))
            .map_err(|e| format!("writing {}: {e}", lockfile.display()))?;
        println!("wrote {} ({} mods)", lockfile.display(), now.len());
        return Ok(ExitCode::SUCCESS);
    }
    for m in &now {
        let version = m
            .version
            .as_deref()
            .map_or(String::new(), |v| format!(" {v}"));
        let caps = if m.capabilities.is_empty() {
            "no capabilities".to_string()
        } else {
            m.capabilities.join(", ")
        };
        // Foreign and unsafe code is what an audit looks at first.
        let risk = if m.capabilities.iter().any(|c| c == "ffi" || c == "unsafe") {
            "  (foreign or unsafe code: review it)"
        } else {
            ""
        };
        println!("{}{version}: {caps}{risk}", m.name);
        for c in &m.c {
            println!("  C `{}`: {} ({})", c.name, c.source, c.sha256);
        }
    }
    let Ok(text) = std::fs::read_to_string(&lockfile) else {
        println!("no {}: `moddil lock` writes one", audit::LOCKFILE);
        return Ok(ExitCode::SUCCESS);
    };
    let before = audit::parse_lock(&text)
        .map_err(|why| format!("{} is not a lockfile: {why}", lockfile.display()))?;
    let changes = audit::changes(&before, &now);
    if changes.is_empty() {
        println!("as {} records", audit::LOCKFILE);
        return Ok(ExitCode::SUCCESS);
    }
    println!("since {}:", audit::LOCKFILE);
    for (line, flagged) in &changes {
        println!("  {}{line}", if *flagged { "! " } else { "" });
    }
    let flagged = changes.iter().filter(|(_, f)| *f).count();
    if flagged == 0 {
        return Ok(ExitCode::SUCCESS);
    }
    Err(format!(
        "{flagged} change{} to capabilities or C code to review: `moddil lock` records them",
        if flagged == 1 { "" } else { "s" }
    ))
}
