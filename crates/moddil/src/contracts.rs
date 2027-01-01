//! `moddil contracts`: the components' contracts recorded (`dist.contract.1`).

use moddil_sema::ModId;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use crate::program::Checked;

/// A problem reading the program (a manifest, a missing file).
/// `moddil contracts`: each component's contract written to `contracts/<component>.json` beside
/// the root mod's manifest, and the path of each file whose text changed printed.
pub(crate) fn record(checked: &Checked) -> Result<ExitCode, String> {
    let (db, program, project) = (&checked.db, checked.program, &checked.project);
    let Some(manifest) = &project.mods[0].manifest else {
        return Err("contracts are a mod's: give its directory, with a `moddil.toml`".to_string());
    };
    let dir = manifest
        .parent()
        .map_or_else(PathBuf::new, Path::to_path_buf)
        .join("contracts");
    let contracts: Vec<_> = moddil_sema::contracts(db, program)
        .into_iter()
        .filter(|c| c.mod_ == ModId::ROOT)
        .collect();
    if contracts.is_empty() {
        println!("no components with operations: nothing to record");
        return Ok(ExitCode::SUCCESS);
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    for c in contracts {
        let path = dir.join(format!("{}.json", c.name));
        let old = std::fs::read_to_string(&path)
            .ok()
            .map(|t| t.replace("\r\n", "\n"));
        if old.as_deref() == Some(c.text.as_str()) {
            continue;
        }
        std::fs::write(&path, &c.text).map_err(|e| format!("writing {}: {e}", path.display()))?;
        println!("{}", path.display());
    }
    Ok(ExitCode::SUCCESS)
}
