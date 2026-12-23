//! `moddil run --topology`: a program's components as its `topology.toml` says.

use std::path::Path;
use std::process::ExitCode;

/// `moddil run --topology name` (`dist.topology.1`): `single-process` runs the program as it is;
/// `sim` runs it with `--moddil-sim <seed>`; `processes` starts this command again for each
/// component, with `--moddil-serve <component>` and every component's address as
/// `--moddil-peers`, waits until each listens, then runs the program with the addresses, and
/// stops the components once it ends.
pub(crate) fn run(
    file: &Path,
    name: &str,
    flags: &[String],
    args: &[String],
) -> Result<ExitCode, String> {
    use std::process::Command as Process;
    let dir = if file.is_dir() {
        file
    } else {
        file.parent().unwrap_or(Path::new("."))
    };
    let topology = moddil_project::topology(dir, name)?;
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    // Each component's calls' default deadline and retries, to every process
    // (`dist.retry.2`).
    let policy: Vec<String> = if topology.policies.is_empty() {
        Vec::new()
    } else {
        vec!["--moddil-policy".to_string(), topology.policies.join(",")]
    };
    let run = |extra: &[String]| {
        let mut p = Process::new(&me);
        p.arg("run")
            .args(crate::program::configuration_arg())
            .args(flags)
            .arg(file)
            .arg("--")
            .args(args)
            .args(extra)
            .args(&policy);
        p
    };
    // The program itself, run to its end: its exit code is this command's.
    let program = |extra: &[String]| {
        let status = run(extra).status().map_err(|e| e.to_string())?;
        Ok(ExitCode::from(
            status.code().map_or(1, |c| u8::try_from(c).unwrap_or(1)),
        ))
    };
    match topology.mode.as_str() {
        "single-process" => program(&[]),
        "processes" => {
            let peers: Vec<String> = topology
                .components
                .iter()
                .map(|(c, at)| format!("{c}={at}"))
                .collect();
            let peers = peers.join(",");
            let mut servers = Servers(Vec::new());
            for (component, at) in &topology.components {
                let extra = [
                    "--moddil-serve".to_string(),
                    component.clone(),
                    "--moddil-peers".to_string(),
                    peers.clone(),
                ];
                let mut server = run(&extra)
                    .spawn()
                    .map_err(|e| format!("starting `{component}`: {e}"))?;
                // Ready once it accepts a connection.
                let start = std::time::Instant::now();
                while std::net::TcpStream::connect(at.as_str()).is_err() {
                    let ended = server.try_wait().ok().flatten().is_some();
                    if ended || start.elapsed() > std::time::Duration::from_secs(300) {
                        let _ = server.kill();
                        let _ = server.wait();
                        return Err(format!("`{component}` is not listening at {at}"));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                servers.0.push(server);
            }
            program(&["--moddil-peers".to_string(), peers])
        }
        _ => program(&["--moddil-sim".to_string(), topology.seed]),
    }
}

/// The components' processes, stopped when the program ends or one of them fails to start.
struct Servers(Vec<std::process::Child>);

impl Drop for Servers {
    fn drop(&mut self) {
        for s in &mut self.0 {
            let _ = s.kill();
            let _ = s.wait();
        }
    }
}
