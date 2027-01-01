//! Writes the page of the reference that lists the environment variables.

fn main() -> std::io::Result<()> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    std::fs::write(
        root.join("reference/2027/environment.md"),
        moddil_env::page(),
    )
}
