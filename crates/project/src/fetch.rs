//! A C library's source, fetched (`ffi.c.1`): a `.tar.gz` archive named by URL and pinned by
//! its SHA-256, downloaded once into the per-user cache and unpacked there. An `https://` or
//! `http://` URL is downloaded with `curl`, which Windows, macOS and Linux ship; a `file://` URL is
//! read from disk.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

/// The per-user cache moddil keeps fetched sources and built C code in: `MODDIL_CACHE` if it is
/// set, else `%LOCALAPPDATA%\moddil\cache` on Windows, `$XDG_CACHE_HOME/moddil` or
/// `~/.cache/moddil` elsewhere, and the temporary directory if none of those is known.
pub fn cache_dir() -> PathBuf {
    let var = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if let Some(d) = moddil_env::CACHE.path() {
        return d;
    }
    if cfg!(windows) {
        if let Some(d) = var("LOCALAPPDATA") {
            return d.join("moddil").join("cache");
        }
    } else if let Some(d) = var("XDG_CACHE_HOME") {
        return d.join("moddil");
    } else if let Some(d) = var("HOME") {
        return d.join(".cache").join("moddil");
    }
    std::env::temp_dir().join("moddil-cache")
}

/// Where fetched sources are kept, in the cache: each in a directory its archive's SHA-256
/// names.
#[must_use]
pub fn sources_dir() -> PathBuf {
    cache_dir().join("src")
}

/// The root of the source the archive at `url` unpacks to: its directory `strip` (the archive's
/// top directory; empty for none). Fetched and unpacked the first time; its SHA-256 must be
/// `sha256`.
///
/// # Errors
///
/// Why it could not be fetched: the download failed, the hash differs, or the archive does not
/// unpack, or has no directory `strip`.
pub(crate) fn source(url: &str, sha256: &str, strip: &str) -> Result<PathBuf, String> {
    source_in(&cache_dir(), url, sha256, strip)
}

/// Where the source pinned by `sha256` is once fetched: its archive's directory `strip` in
/// the cache. Nothing is fetched.
pub(crate) fn root(sha256: &str, strip: &str) -> PathBuf {
    let r = sources_dir().join(sha256.to_ascii_lowercase());
    if strip.is_empty() { r } else { r.join(strip) }
}

/// [`source`], with the cache in `cache`.
fn source_in(cache: &Path, url: &str, sha256: &str, strip: &str) -> Result<PathBuf, String> {
    let sha256 = sha256.to_ascii_lowercase();
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("`sha256` is 64 hex digits, not `{sha256}`"));
    }
    let root = cache.join("src").join(&sha256);
    let at = |root: &Path| {
        let r = if strip.is_empty() {
            root.to_path_buf()
        } else {
            root.join(strip)
        };
        if r.is_dir() {
            Ok(r)
        } else {
            Err(format!("the archive at {url} has no directory `{strip}`"))
        }
    };
    if root.is_dir() {
        return at(&root);
    }
    let bytes = download(url)?;
    let got = hex(&Sha256::digest(&bytes));
    if got != sha256 {
        return Err(format!(
            "the archive at {url} has SHA-256 {got}, not the {sha256} the manifest pins: it \
             changed, or the pin is wrong"
        ));
    }
    // Unpacked beside the cache entry, then renamed into place, so a build running at the same
    // time never sees half of it.
    let tmp = root.with_extension(format!("tmp{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| format!("cannot create {}: {e}", tmp.display()))?;
    let unpacked = tar::Archive::new(flate2::read::GzDecoder::new(bytes.as_slice()))
        .unpack(&tmp)
        .map_err(|e| format!("the archive at {url} does not unpack as a `.tar.gz`: {e}"));
    if let Err(e) = unpacked {
        let _ = fs::remove_dir_all(&tmp);
        return Err(e);
    }
    if fs::rename(&tmp, &root).is_err() {
        // Another build put it there first.
        let _ = fs::remove_dir_all(&tmp);
    }
    at(&root)
}

/// The bytes at `url`.
fn download(url: &str) -> Result<Vec<u8>, String> {
    if let Some(path) = url.strip_prefix("file://") {
        // `file:///C:/x` on Windows, `file:///x` elsewhere.
        let path = if cfg!(windows) {
            path.trim_start_matches('/')
        } else {
            path
        };
        let mut out = Vec::new();
        fs::File::open(path)
            .and_then(|mut f| f.read_to_end(&mut out))
            .map_err(|e| format!("cannot read {url}: {e}"))?;
        return Ok(out);
    }
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err(format!(
            "`{url}` is not a URL moddil fetches: `https://`, `http://` or `file://`"
        ));
    }
    let out = Command::new("curl")
        .args(["--fail", "--silent", "--show-error", "--location", url])
        .output()
        .map_err(|e| format!("cannot run `curl` to fetch {url}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "fetching {url} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `.tar.gz` of one file, `top/a.c`, written to `path`; its SHA-256.
    fn archive(path: &Path) -> String {
        let mut tar = tar::Builder::new(Vec::new());
        let body = b"int answer(void) { return 42; }\n";
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, "top/a.c", &body[..])
            .expect("appended");
        let raw = tar.into_inner().expect("a tar");
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, &raw).expect("compressed");
        let bytes = gz.finish().expect("a gzip");
        fs::write(path, &bytes).expect("written");
        hex(&Sha256::digest(&bytes))
    }

    fn url(p: &Path) -> String {
        format!(
            "file:///{}",
            p.display()
                .to_string()
                .replace('\\', "/")
                .trim_start_matches('/')
        )
    }

    #[test]
    fn an_archive_is_fetched_checked_and_unpacked_once() {
        let dir = moddil_test_support::fresh_dir(
            std::env::temp_dir().join(format!("moddil-fetch-{}", std::process::id())),
        );
        let cache = dir.join("cache");
        let source = |u: &str, s: &str, t: &str| source_in(&cache, u, s, t);
        let file = dir.join("lib.tar.gz");
        let sha = archive(&file);
        let root = source(&url(&file), &sha, "top").expect("fetched");
        assert!(root.join("a.c").is_file());
        // Again: from the cache, even with the archive gone.
        fs::remove_file(&file).expect("removed");
        assert_eq!(source(&url(&file), &sha, "top").expect("cached"), root);
        // A pin that does not match, and a directory it does not have.
        let other = dir.join("other.tar.gz");
        let real = archive(&other);
        let wrong = format!("{}0", &real[..63]);
        let e = source(&url(&other), &wrong, "top").expect_err("a wrong hash");
        assert!(e.contains(&real) && e.contains(&wrong), "{e}");
        let e = source(&url(&other), &real, "nothere").expect_err("no such directory");
        assert!(e.contains("no directory `nothere`"), "{e}");
        let _ = fs::remove_dir_all(&dir);
    }
}
