//! `moddil build --wasm`: the files it writes run a program in Node and in a browser (headless
//! Chrome, served from a local HTTP server that the page reports back to), with the same log and
//! exit code as native code.

#[cfg(windows)]
use moddil_cast::Fit;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use moddil_test_support::{Run, chrome, fresh_dir, node, repo, write};

mod common;
use common::{fresh, moddil, tmp};

/// Uses a task (so JSPI), recursion, the log and an exit code.
const PROGRAM: &str = "\
fn fib(n: int) -> int { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }
fn main() -> ExitCode {
    log.info(fmt\"fib(20) is {fib(20)}\");
    let r = scope(|s| { let a = s.spawn(|| fib(10)); let b = s.spawn(|| fib(11)); a.join() + b.join() });
    if r == 144 { ExitCode::Other(3) } else { ExitCode::Software }
}
";

/// Builds `text` (as `name.moddil`) with `--wasm` into a directory of its own: the glue's path.
fn built(name: &str, text: &str) -> PathBuf {
    let dir = tmp("web").join(name);
    std::fs::create_dir_all(&dir).expect("a temporary directory");
    let src = dir.join(format!("{name}.moddil"));
    write(&src, text);
    let glue = dir.join(format!("{name}.mjs"));
    let out = moddil()
        .arg("build")
        .arg("--wasm")
        .arg(&src)
        .arg("-o")
        .arg(&glue)
        .ran();
    assert!(out.ok(), "{}", out.stderr);
    for f in [
        format!("{name}.mjs"),
        format!("{name}.wasm"),
        "moddil-rt.wasm".to_string(),
        format!("{name}.html"),
    ] {
        assert!(dir.join(&f).exists(), "{f} written");
    }
    glue
}

#[test]
fn a_built_program_runs_in_node() {
    let glue = built("hello", PROGRAM);
    let Some(node) = node() else {
        eprintln!("skipped: no Node");
        return;
    };
    let out = Command::new(node).arg(&glue).ran();
    let stderr = &out.stderr;
    assert_eq!(out.code, Some(3), "{stderr}");
    assert!(stderr.contains("[info] fib(20) is 6765"), "{stderr}");
}

#[test]
fn a_built_program_reports_a_trap_in_node() {
    let glue = built(
        "boom",
        "fn main() { let v = Vec::from_array([1, 2]); let i = 5; let x = v[i]; }\n",
    );
    let Some(node) = node() else {
        eprintln!("skipped: no Node");
        return;
    };
    let out = Command::new(node).arg(&glue).ran();
    let stderr = &out.stderr;
    assert_eq!(out.code, Some(70), "{stderr}");
    assert!(stderr.contains("trap: index out of bounds"), "{stderr}");
    assert!(stderr.contains("boom.moddil:1:"), "{stderr}");
}

/// A program whose trap is written with a reason (`trap.1`).
const REASON: &str = "fn main() -> int { let n: Option<int> = None; n ?! \"one is there\" }\n";

/// A trap's written reason is printed by a built program, in the words `moddil run` uses.
#[test]
fn a_built_program_says_a_trap_s_reason_in_node() {
    let glue = built("reason", REASON);
    let Some(node) = node() else {
        eprintln!("skipped: no Node");
        return;
    };
    let out = Command::new(node).arg(&glue).ran();
    let stderr = &out.stderr;
    assert_eq!(out.code, Some(70), "{stderr}");
    let mut lines = stderr.lines();
    let first = lines.next();
    assert_eq!(first, Some("trap: unexpected error: one is there"));
    let at = lines.next().expect("where it was");
    assert!(at.starts_with("  at ") && at.contains("reason.moddil:1:"));
}

/// Appended to the served `.html` page: once the program has set `data-exit`, it posts the page's
/// DOM to `/done`, so the test waits for the program in real time rather than guessing.
const REPORTER: &str = "<script>
const poll = setInterval(() => {
  if (document.body && document.body.dataset.exit !== undefined) {
    clearInterval(poll);
    fetch('/done', { method: 'POST', body: document.documentElement.outerHTML });
  }
}, 50);
</script>
";

/// Serves the files of `dir` over HTTP on a free local port, with the types browsers need (a
/// module must be JavaScript, a module's bytes `application/wasm`), until the test ends. An `.html`
/// page gets [`REPORTER`] added, and what it posts to `/done` comes out of the receiver. It
/// answers a few paths of its own too, for a program's requests ([`answered`]).
fn serve(dir: &Path) -> (u16, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a local port");
    let port = listener.local_addr().expect("its address").port();
    let dir = dir.to_path_buf();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let dir = dir.clone();
            let tx = tx.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().expect("a stream"));
                let mut request = String::new();
                if reader.read_line(&mut request).is_err() {
                    return;
                }
                // The headers, up to the blank line, keeping the body's length.
                let mut length = 0;
                let mut said = String::new();
                let mut h = String::new();
                while reader.read_line(&mut h).is_ok_and(|n| n > 2) {
                    if let Some((name, value)) = h.split_once(':') {
                        if name.trim().eq_ignore_ascii_case("content-length") {
                            length = value.trim().parse().unwrap_or(0);
                        } else if name.trim().eq_ignore_ascii_case("x-said") {
                            said = value.trim().to_string();
                        }
                    }
                    h.clear();
                }
                let path = request.split(' ').nth(1).unwrap_or("/");
                if request.starts_with("POST ") && path == "/done" {
                    let mut body = vec![0; length];
                    if reader.read_exact(&mut body).is_ok() {
                        let _ = tx.send(String::from_utf8_lossy(&body).into_owned());
                    }
                    let _ = stream.write_all(
                        b"HTTP/1.1 204 No Content\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                    );
                    return;
                }
                if path == "/said" {
                    let body = format!("said: {said}");
                    let _ = stream.write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: {}\r\n\
                             connection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    );
                    return;
                }
                if let Some(answer) = answered(&request, path, &mut reader, length) {
                    let _ = stream.write_all(answer.as_bytes());
                    return;
                }
                let file = dir.join(path.trim_start_matches('/').split('?').next().unwrap_or(""));
                let (status, kind, body) = match std::fs::read(&file) {
                    Ok(mut b) => {
                        if file.extension().is_some_and(|e| e == "html") {
                            b.extend_from_slice(REPORTER.as_bytes());
                        }
                        let kind = match file.extension().and_then(|e| e.to_str()) {
                            Some("mjs" | "js") => "text/javascript",
                            Some("wasm") => "application/wasm",
                            Some("html") => "text/html; charset=utf-8",
                            _ => "application/octet-stream",
                        };
                        ("200 OK", kind, b)
                    }
                    Err(_) => ("404 Not Found", "text/plain", Vec::new()),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: {kind}\r\ncontent-length: {}\r\n\
                     connection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            });
        }
    });
    (port, rx)
}

/// What [`serve`] answers a program's own request with, if `path` is one of: `/hello`, a text
/// that another origin's page may not read; `/shared`, one that any may; `/echo`, a `POST`'s
/// body back; `/moved`, a redirect to `/hello`.
fn answered(request: &str, path: &str, reader: &mut impl Read, length: usize) -> Option<String> {
    let text = |extra: &str, body: &str| {
        format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\n{extra}content-length: {}\r\n\
             connection: close\r\n\r\n{body}",
            body.len()
        )
    };
    match path {
        "/hello" => Some(text("", "hello")),
        "/shared" => Some(text("access-control-allow-origin: *\r\n", "shared")),
        "/echo" if request.starts_with("POST ") => {
            let mut body = vec![0; length];
            reader.read_exact(&mut body).ok()?;
            Some(text(
                "",
                &format!("echo: {}", String::from_utf8_lossy(&body)),
            ))
        }
        "/moved" => Some(
            "HTTP/1.1 302 Found\r\nlocation: /hello\r\ncontent-length: 0\r\n\
             connection: close\r\n\r\n"
                .to_string(),
        ),
        _ => None,
    }
}

/// A running browser, killed when the test ends, however it ends, with a profile of its own.
struct Browser {
    child: Child,
    profile: PathBuf,
    #[cfg(windows)]
    job: Option<std::os::windows::io::OwnedHandle>,
}

impl Browser {
    /// Starts `chrome`, its page and its switches given, with a profile in `dir`. The profile is
    /// this process's alone: a Chrome started on one that another Chrome has open exits at
    /// once, its page never asked for. So one left running by a run that was killed would have
    /// every later run wait for its pages until it timed out.
    fn open(dir: &Path, chrome: &mut Command) -> Browser {
        forget_old_profiles(dir);
        Browser::on(dir.join(format!("{PROFILE}{}", std::process::id())), chrome)
    }

    fn on(profile: PathBuf, chrome: &mut Command) -> Browser {
        let _ = std::fs::remove_dir_all(&profile);
        let child = chrome
            .arg(format!("--user-data-dir={}", profile.display()))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("chrome runs");
        Browser {
            #[cfg(windows)]
            job: ends_with_this_process(&child),
            child,
            profile,
        }
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Its own processes too, which hold the profile's files a moment longer:
        // more than a second, on a machine the other tests keep busy.
        #[cfg(windows)]
        drop(self.job.take());
        for _ in 0..200 {
            if std::fs::remove_dir_all(&self.profile).is_ok() || !self.profile.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// What a browser's profile is named, before the number of the process that made it.
const PROFILE: &str = "chrome-profile-";

/// Removes the profiles in `dir` of runs that were killed: those made more than an hour ago,
/// longer than any test runs.
fn forget_old_profiles(dir: &Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().is_ok_and(|d| d > Duration::from_secs(3600)));
        if old && e.file_name().to_string_lossy().starts_with(PROFILE) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// Puts `child`, and each process it starts, in a job that ends them when its handle is closed:
/// by the test, or by Windows when the test's process ends, killed or not.
#[cfg(windows)]
#[allow(unsafe_code)]
fn ends_with_this_process(child: &Child) -> Option<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    // SAFETY: a new job, whose handle is owned here; the limits are a plain struct of the size
    // given, zero where nothing is limited; the child's handle is open while it is borrowed.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return None;
        }
        let owned = OwnedHandle::from_raw_handle(job);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let set = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits).fit::<u32>(),
        );
        let put = AssignProcessToJobObject(job, child.as_raw_handle());
        (set != 0 && put != 0).then_some(owned)
    }
}

/// A browser left running has no say in a later one's page: with one open, as a
/// killed run leaves it, the next page is run all the same. And a browser's profile is gone once
/// its test is done with it.
#[test]
fn a_browser_left_running_does_not_stop_the_next() {
    let Some(chrome) = chrome() else {
        eprintln!("skipped: no Chrome to run the page in");
        return;
    };
    let dir = fresh("web/left-running");
    write(
        dir.join("page.html"),
        "<!doctype html>\n<body data-exit=\"0\"></body>\n",
    );
    let page = |dir: &Path| {
        let (port, done) = serve(dir);
        let mut c = Command::new(chrome);
        c.args(["--headless=new", "--disable-gpu", "--no-first-run"])
            .arg("--no-sandbox")
            .arg(format!("http://127.0.0.1:{port}/page.html"));
        (c, done)
    };
    // As another run's: a profile of another process's number.
    let (mut c, done) = page(&dir);
    let left = Browser::on(dir.join(format!("{PROFILE}0")), &mut c);
    done.recv_timeout(Duration::from_secs(120))
        .expect("the first page finishes");
    let (mut c, done) = page(&dir);
    let next = Browser::open(&dir, &mut c);
    let dom = done
        .recv_timeout(Duration::from_secs(120))
        .expect("the next page finishes");
    assert!(dom.contains("data-exit=\"0\""), "{dom}");
    let profile = next.profile.clone();
    drop(next);
    assert!(!profile.exists(), "its profile is left");
    drop(left);
}

#[test]
fn a_built_program_runs_in_a_browser() {
    let Some(dom) = shown_by_a_page("page", PROGRAM) else {
        return;
    };
    assert!(dom.contains("data-exit=\"3\""), "{dom}");
    assert!(dom.contains("[info] fib(20) is 6765"), "{dom}");
}

/// A trap's written reason is on the page (`trap.1`).
#[test]
fn a_built_program_says_a_trap_s_reason_in_a_browser() {
    let Some(dom) = shown_by_a_page("reason-page", REASON) else {
        return;
    };
    assert!(dom.contains("data-exit=\"70\""), "{dom}");
    assert!(
        dom.contains("trap: unexpected error: one is there"),
        "{dom}"
    );
}

/// What the page of `text`, built as `name.moddil`, holds once the program has ended in a
/// headless browser; `None` where there is none.
fn shown_by_a_page(name: &str, text: &str) -> Option<String> {
    let glue = built(name, text);
    let Some(chrome) = chrome() else {
        eprintln!("skipped: no Chrome to run the page in");
        return None;
    };
    let dir = glue.parent().expect("its directory");
    let (port, done) = serve(dir);
    // With no `--dump-dom`, the browser keeps running until it is killed.
    let _browser = Browser::open(
        dir,
        Command::new(chrome)
            .args([
                "--headless=new",
                "--disable-gpu",
                "--no-first-run",
                "--no-sandbox",
            ])
            .arg(format!("http://127.0.0.1:{port}/{name}.html")),
    );
    let dom = done
        .recv_timeout(Duration::from_secs(120))
        .expect("the page finishes within 120 s");
    Some(dom)
}

/// The Mandelbulb example (`examples/mandelbulb/web`) in a browser: its first frame, drawn by
/// the kernel lowered to WGSL on WebGPU (SwiftShader's, in a headless Chrome), a thread per
/// pixel, and read back, has the colours of the CPU simulator's golden image, within a tolerance
/// for the GPU's own arithmetic; the frames after it are shown with no read-back.
#[test]
fn the_mandelbulb_flies_on_webgpu_in_a_browser() {
    let Some(chrome) = chrome() else {
        eprintln!("skipped: no Chrome to run the page in");
        return;
    };
    let dir = tmp("web/flight");
    std::fs::create_dir_all(&dir).expect("a temporary directory");
    let example = repo().join("examples/mandelbulb/web");
    let out = moddil()
        .args(["build", "--wasm"])
        .arg(&example)
        .arg("-o")
        .arg(dir.join("flight.mjs"))
        .ran();
    assert!(out.ok(), "{}", out.stderr);
    let (port, done) = serve(&dir);
    let _browser = Browser::open(
        &dir,
        Command::new(chrome)
            .args([
                "--headless=new",
                "--no-first-run",
                "--no-sandbox",
                // WebGPU on the CPU, so the test needs no GPU.
                "--enable-unsafe-webgpu",
                "--use-webgpu-adapter=swiftshader",
                // Chrome 159 gives no software adapter without being asked for it.
                "--enable-unsafe-swiftshader",
                // SwiftShader's WebGPU runs over Vulkan, which Linux's Chrome enables on request.
                "--enable-features=Vulkan",
            ])
            .arg(format!(
                "http://127.0.0.1:{port}/flight.html?size=48x24&frames=3"
            )),
    );
    // SwiftShader compiles and runs the kernel on the CPU, slowly when the other tests load it.
    let dom = done
        .recv_timeout(Duration::from_secs(300))
        .expect("the page finishes within 300 s");
    assert!(dom.contains("data-exit=\"0\""), "{dom}");
    // The GPU drew it, unless the browser has no WebGPU adapter at all: SwiftShader's WebGPU
    // runs on Vulkan, which Chrome does not ship for macOS, and there the CPU simulator draws
    // (and must match exactly).
    let no_adapter = dom.contains("data-gpu=\"none\"");
    assert!(
        dom.contains("data-gpu=\"used\"") || (no_adapter && cfg!(target_os = "macos")),
        "the GPU did not run: {dom}"
    );
    if no_adapter {
        eprintln!("no WebGPU adapter: the first frame is the CPU simulator's");
    }
    // `first frame 48x24: {r}, {g}, {b}`, each channel's sum, against the simulator's.
    let line = dom
        .lines()
        .find_map(|l| {
            l.split_once("first frame 48x24: ")
                .map(|(_, r)| r.to_string())
        })
        .unwrap_or_else(|| panic!("no first frame: {dom}"));
    let nums: Vec<i64> = line
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse().expect("a number"))
        .collect();
    let want = [196_051, 210_991, 234_524];
    eprintln!("the GPU's sums: {nums:?} (the simulator's: {want:?})");
    for (got, want) in nums.iter().zip(want) {
        assert!(
            (got - want).abs() <= want * 3 / 100,
            "{nums:?} against {want}"
        );
    }
    assert_eq!(nums.len(), 3, "{line}");
}

/// Which WebGPU adapter a page's kernels run on.
#[derive(Clone, Copy, PartialEq)]
enum Adapter {
    /// SwiftShader's, which every machine with Chrome has.
    Software,
    /// The machine's GPU, where it has one Chrome gives a page.
    Hardware,
}

/// A kernel test's page: its project, its name, and what checks its DOM.
type KernelPage = (&'static str, &'static str, fn(&str));

/// The kernel tests' pages (`tests/<project>`, built as `<name>.mjs`), each with what its DOM
/// must say once it has run.
const KERNEL_PAGES: [KernelPage; 9] = [
    (
        "gpu-enums",
        "enums",
        a_kernel_reads_the_enums_of_its_parameters_on_webgpu_page,
    ),
    (
        "gpu-borrows",
        "borrows",
        a_kernel_changes_values_through_borrows_on_webgpu_page,
    ),
    (
        "gpu-checks",
        "checks",
        a_kernel_on_webgpu_has_64_bit_ints_and_traps_page,
    ),
    (
        "gpu-launch",
        "launch",
        kernels_launched_into_a_scope_are_in_flight_at_once_on_webgpu_page,
    ),
    (
        "gpu-memory",
        "memory",
        a_kernel_reads_the_vecs_of_its_parameters_on_webgpu_page,
    ),
    ("gpu-text", "text", a_kernel_reads_text_on_webgpu_page),
    (
        "gpu-values",
        "values",
        a_kernel_calls_the_closures_it_keeps_in_values_on_webgpu_page,
    ),
    (
        "gpu-traps",
        "traps",
        every_kind_of_trap_in_a_kernel_is_the_simulator_s_on_webgpu_page,
    ),
    (
        "gpu-convert",
        "convert",
        every_conversion_in_a_kernel_is_the_simulator_s_on_webgpu_page,
    ),
];

/// The kernel test's page `name` on the machine's own GPU, where Chrome gives a page one: it
/// says what it says on the software adapter, which is what the CPU simulator draws. Skipped,
/// saying so, on a machine without one, which is asked first: a page need not end soon on what
/// Chrome gives it there instead (three did not in 300 s, on a CI runner).
fn on_a_hardware_gpu(name: &str) {
    let Some(chrome) = chrome() else {
        eprintln!("skipped: no Chrome to run the page in");
        return;
    };
    let adapter = adapter_given(chrome, Adapter::Hardware, name);
    if !adapter.starts_with("hardware") {
        eprintln!("skipped: no hardware GPU, the adapter is `{adapter}`");
        return;
    }
    let page = KERNEL_PAGES.iter().find(|(_, page, _)| *page == name);
    let (project, name, holds) = page.expect("a kernel test's page");
    let dom = on_webgpu(chrome, project, name, Adapter::Hardware);
    eprintln!("{project} on `{adapter}`");
    holds(&dom);
}

/// A page that asks for a WebGPU adapter and says which it is given, as the glue does
/// (`crates/wasm/src/js/gpu.mjs`), or that it is given none, or none within half a minute.
const ASKS_FOR_AN_ADAPTER: &str = "<!doctype html><body><script type=\"module\">
const late = new Promise((r) => setTimeout(() => r('late'), 30000));
let said = 'none';
try {
  const adapter = await Promise.race([navigator.gpu?.requestAdapter(), late]);
  if (adapter === 'late') {
    said = 'none within 30 s';
  } else if (adapter) {
    const info = adapter.info ?? {};
    const software = info.isFallbackAdapter ?? adapter.isFallbackAdapter ?? false;
    const named = [info.vendor, info.architecture, info.description].filter(Boolean).join(' ');
    said = `${software ? 'software' : 'hardware'}: ${named}`;
  }
} catch (e) {
  said = `none: ${e.message}`;
}
document.body.dataset.adapter = said;
document.body.dataset.exit = '0';
</script>
";

/// The WebGPU adapter `chrome` gives a page that is to have `adapter`: `hardware: …`,
/// `software: …` or `none…`. `test` names the directory it is asked in.
fn adapter_given(chrome: &Path, adapter: Adapter, test: &str) -> String {
    let dir = fresh(Path::new("web-adapter").join(test));
    write(dir.join("adapter.html"), ASKS_FOR_AN_ADAPTER);
    let dom = page_on_webgpu(chrome, &dir, "adapter", adapter);
    let (_, said) = dom.split_once("data-adapter=\"").expect("what it is given");
    said.split('"').next().unwrap_or_default().to_string()
}

/// The software adapter is known for one: a test that wants a GPU is skipped on it.
#[test]
fn a_page_says_the_software_adapter_is_software() {
    let Some(chrome) = chrome() else {
        eprintln!("skipped: no Chrome to run the page in");
        return;
    };
    let said = adapter_given(chrome, Adapter::Software, "software");
    let none = cfg!(target_os = "macos") && said.starts_with("none");
    eprintln!("{said}");
    assert!(none || said.starts_with("software"), "{said}");
}

/// A test for each of the kernel tests' pages on the machine's own GPU, named for the page:
/// one test for them all took a minute and a half, each page built and run after the last,
/// and was what the whole run waited for. `.config/nextest.toml` runs three at a time.
macro_rules! on_a_hardware_gpu {
    ($($page:ident),* $(,)?) => {
        mod kernels_run_on_a_hardware_gpu_as_on_the_simulator {
            $(
                #[test]
                fn $page() {
                    super::on_a_hardware_gpu(stringify!($page));
                }
            )*

            /// No page is left out of the list above.
            #[test]
            fn every_page_has_a_test() {
                let pages: Vec<&str> = super::KERNEL_PAGES.iter().map(|p| p.1).collect();
                assert_eq!(pages, [$(stringify!($page)),*]);
            }
        }
    };
}

on_a_hardware_gpu!(
    enums, borrows, checks, launch, memory, text, values, traps, convert
);

/// The page of `tests/<project>`, built for a browser as `<name>.mjs`, once it has run in
/// `chrome`, headless, with `adapter`'s WebGPU (SwiftShader's, or the machine's GPU's): its
/// DOM, with what the program logged.
fn on_webgpu(chrome: &Path, project: &str, name: &str, adapter: Adapter) -> String {
    let dir = tmp(if adapter == Adapter::Hardware {
        "web-gpu"
    } else {
        "web"
    })
    .join(project);
    std::fs::create_dir_all(&dir).expect("a temporary directory");
    let project = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join(project);
    let out = moddil()
        .args(["build", "--wasm"])
        .arg(&project)
        .arg("-o")
        .arg(dir.join(format!("{name}.mjs")))
        .ran();
    assert!(out.ok(), "{}", out.stderr);
    page_on_webgpu(chrome, &dir, name, adapter)
}

/// `dir`'s page `<name>.html`, once it has run in `chrome`, headless, with `adapter`'s WebGPU:
/// its DOM.
fn page_on_webgpu(chrome: &Path, dir: &Path, name: &str, adapter: Adapter) -> String {
    let (port, done) = serve(dir);
    let _browser = Browser::open(
        dir,
        Command::new(chrome)
            .args([
                "--headless=new",
                "--no-first-run",
                "--no-sandbox",
                "--enable-unsafe-webgpu",
            ])
            .args(match adapter {
                Adapter::Software => &[
                    "--use-webgpu-adapter=swiftshader",
                    // Chrome 159 gives no software adapter without being asked for it.
                    "--enable-unsafe-swiftshader",
                    "--enable-features=Vulkan",
                ][..],
                // A headless Chrome uses the machine's GPU only if told to.
                Adapter::Hardware => &["--enable-gpu", "--ignore-gpu-blocklist"][..],
            })
            .arg(format!("http://127.0.0.1:{port}/{name}.html")),
    );
    done.recv_timeout(Duration::from_secs(300))
        .expect("the page finishes within 300 s")
}

/// On WebGPU (SwiftShader's, in a headless Chrome), `int` in a kernel is 64 bits, as on the CPU,
/// and a check that fails in a kernel traps the program at its source (`gpu.int.1`,
/// `gpu.trap.1`): `tests/gpu-checks`' kernels give the simulator's image, then one overflows.
#[test]
fn a_kernel_on_webgpu_has_64_bit_ints_and_traps() {
    let Some(chrome) = chrome() else {
        eprintln!("skipped: no Chrome to run the page in");
        return;
    };
    a_kernel_on_webgpu_has_64_bit_ints_and_traps_page(&on_webgpu(
        chrome,
        "gpu-checks",
        "checks",
        Adapter::Software,
    ));
}

/// What that test's page says, on whichever adapter ran it.
fn a_kernel_on_webgpu_has_64_bit_ints_and_traps_page(dom: &str) {
    if dom.contains("data-gpu=\"none\"") && cfg!(target_os = "macos") {
        eprintln!("skipped: no WebGPU adapter");
        return;
    }
    assert!(
        dom.contains("data-gpu=\"used\""),
        "the GPU did not run: {dom}"
    );
    // The 64-bit arithmetic gave the simulator's image.
    assert!(dom.contains("wide ints agree"), "{dom}");
    // A tile of 16 x 4 is a workgroup of that size, and draws the simulator's image.
    assert!(dom.contains("tiles of 16 x 4 agree"), "{dom}");
    // The overflow trapped the program, at the product in the kernel's source.
    assert!(!dom.contains("not reached"), "{dom}");
    assert!(
        dom.contains("overflow") && dom.contains("main.moddil:37"),
        "{dom}"
    );
    // Every tile's instance overflows: the first, row by row, is named (`gpu.trap.2`).
    assert!(
        dom.contains("in the kernel instance of the tile at (0, 0)"),
        "{dom}"
    );
    assert!(!dom.contains("data-exit=\"0\""), "{dom}");
}

/// On WebGPU (SwiftShader's, in a headless Chrome), kernels launched into a scope
/// (`s.launch`, `gpu.launch.1`) are in flight at once, each in buffers of its own, while the
/// scope's body goes on: `tests/gpu-launch`'s three launches give the simulator's images, and
/// a launch that traps on the GPU fails its isolated scope at the kernel's source, naming the
/// tile whose instance trapped (`gpu.trap.2`), as the trap that ends the program does.
#[test]
fn kernels_launched_into_a_scope_are_in_flight_at_once_on_webgpu() {
    let Some(chrome) = chrome() else {
        eprintln!("skipped: no Chrome to run the page in");
        return;
    };
    kernels_launched_into_a_scope_are_in_flight_at_once_on_webgpu_page(&on_webgpu(
        chrome,
        "gpu-launch",
        "launch",
        Adapter::Software,
    ));
}

/// What that test's page says, on whichever adapter ran it.
fn kernels_launched_into_a_scope_are_in_flight_at_once_on_webgpu_page(dom: &str) {
    // The scope's body went on after its launches, and each image is its own launch's.
    let at = |text: &str| {
        dom.find(text)
            .unwrap_or_else(|| panic!("no `{text}`: {dom}"))
    };
    assert!(at("[info] launched") < at("[info] the body took 3 steps"));
    assert!(dom.contains("launches agree: 46752 27624 87888"), "{dom}");
    // The trap came to the scope, from the kernel's source, naming the one tile whose
    // instance trapped (`gpu.trap.2`), as the simulator names it.
    let tile = "overflow at src/main.moddil:31:17, in the kernel instance of the tile at (16, 8)";
    assert!(dom.contains(&format!("trapped: {tile}")), "{dom}");
    assert!(dom.contains(&format!("on the CPU: {tile}")), "{dom}");
    // And the trap that ends the program says so too.
    assert!(dom.contains("[info] done") && !dom.contains("not reached"));
    assert!(
        dom.contains("trap: overflow")
            && dom.contains("  in the kernel instance of the tile at (16, 8)"),
        "{dom}"
    );
    assert!(!dom.contains("data-exit=\"0\""), "{dom}");
    if dom.contains("data-gpu=\"none\"") && cfg!(target_os = "macos") {
        eprintln!("no WebGPU adapter: the CPU simulator drew");
        return;
    }
    assert!(
        dom.contains("data-gpu=\"used\""),
        "the GPU did not run: {dom}"
    );
    // The three launches of the first scope were in flight at once.
    assert!(dom.contains("data-gpu-in-flight=\"3\""), "{dom}");
}

/// On WebGPU (SwiftShader's, in a headless Chrome), a kernel reads the `Vec`s of its parameters,
/// each from a buffer of its own that its launch's start fills (`gpu.memory.1`,
/// `gpu.memory.2`): `tests/gpu-memory`'s three launches of a scope, in flight at once with
/// `Vec`s of other lengths, each give the simulator's image, as does a launch after a `Vec`
/// changed; and an index past a `Vec`'s end fails its isolated scope where the kernel indexes,
/// naming the tile, as the simulator does. A `Gpu` the program writes is given that memory
/// beside the parameters' bytes, and the kernel reads no more of it than the machine's GPU is
/// then given: without its last two elements, an index of the fifth is past the end.
#[test]
fn a_kernel_reads_the_vecs_of_its_parameters_on_webgpu() {
    let Some(chrome) = chrome() else {
        eprintln!("skipped: no Chrome to run the page in");
        return;
    };
    a_kernel_reads_the_vecs_of_its_parameters_on_webgpu_page(&on_webgpu(
        chrome,
        "gpu-memory",
        "memory",
        Adapter::Software,
    ));
}

/// What that test's page says, on whichever adapter ran it.
fn a_kernel_reads_the_vecs_of_its_parameters_on_webgpu_page(dom: &str) {
    assert!(dom.contains("vecs agree: 25137 21410 4591"), "{dom}");
    assert!(dom.contains("a changed vec agrees: 21285"), "{dom}");
    // A slice a view borrows (the middle of a `Vec`) and what `Box`es own cross as `Vec`s do.
    assert!(dom.contains("a slice and boxes agree: 29376"), "{dom}");
    // More memories than a shader has buffers: they are one after another in one.
    assert!(dom.contains("seven memories agree: 32944"), "{dom}");
    let tile = "index out of bounds at src/main.moddil:66:21, \
                in the kernel instance of the tile at (8, 8)";
    assert!(dom.contains(&format!("trapped: {tile}")), "{dom}");
    assert!(dom.contains(&format!("on the CPU: {tile}")), "{dom}");
    assert!(dom.contains("[info] done") && !dom.contains("not reached"));
    // The program's own `Gpu` saw the one `Vec`'s six `f32`s.
    let told = "a program's Gpu agrees: 1 memory of 24 bytes, 55488";
    assert!(dom.contains(told), "{dom}");
    if dom.contains("data-gpu=\"none\"") && cfg!(target_os = "macos") {
        eprintln!("no WebGPU adapter: the CPU simulator drew");
        return;
    }
    assert!(
        dom.contains("data-gpu=\"used\""),
        "the GPU did not run: {dom}"
    );
    assert!(dom.contains("data-gpu-in-flight=\"3\""), "{dom}");
    // Given four of the six, the kernel has four, whatever the parameters say.
    assert!(dom.contains(&format!("cut short: {tile}")), "{dom}");
}

/// On WebGPU (SwiftShader's, in a headless Chrome), a kernel reads text (`gpu.text.1`): a
/// `&str` of its parameters, from a buffer of its own, and literals, whose bytes are in its
/// WGSL. `tests/gpu-text`'s three launches of a scope, in flight at once with texts of other
/// lengths, compared with `==` and by order and cut at a colon, each give the simulator's
/// image, as does one whose text is empty, and two texts compare each way as they do there;
/// and a byte past a text's end, a part whose ends are out of order and a part by offsets
/// that are not the text's (`slice_bytes(..) ?! "…"`, which fails) each fail an isolated scope
/// where the kernel takes them, naming the tile, as the simulator does: the same kind of trap,
/// at the same line and column.
#[test]
fn a_kernel_reads_text_on_webgpu() {
    let Some(chrome) = chrome() else {
        eprintln!("skipped: no Chrome to run the page in");
        return;
    };
    a_kernel_reads_text_on_webgpu_page(&on_webgpu(chrome, "gpu-text", "text", Adapter::Software));
}

/// What that test's page says, on whichever adapter ran it.
fn a_kernel_reads_text_on_webgpu_page(dom: &str) {
    assert!(dom.contains("texts agree: 16960 15000 18384"), "{dom}");
    assert!(dom.contains("an empty text agrees: 12768"), "{dom}");
    // `!=`, the comparisons, `cmp`, `starts_with`, `is_empty` and a slice of its bytes.
    assert!(dom.contains("comparisons agree: 173 215 170"), "{dom}");
    // `chars` and `char_indices`, of characters of one to four bytes.
    assert!(dom.contains("characters agree: 250 44 0"), "{dom}");
    // Each trap, on `runner`: its kind, its line and column (a part's are the text's, where
    // the part is taken) and its tile. The last is a function of the prelude that fails where
    // the kernel's `?!` said it would not: an unexpected error, at the `?!`.
    let trapped = |runner: &str| {
        let traps = [
            "index out of bounds at src/main.moddil:63:13, \
             in the kernel instance of the tile at (16, 0)",
            "assertion failed at src/main.moddil:71:17, \
             in the kernel instance of the tile at (0, 8)",
            "unexpected error at src/main.moddil:81:16, \
             in the kernel instance of the tile at (8, 0)",
        ];
        (traps.iter().enumerate())
            .all(|(k, trap)| dom.contains(&format!("trap {k} on the {runner}: {trap}")))
    };
    assert!(trapped("CPU"), "{dom}");
    assert!(dom.contains("[info] done"), "{dom}");
    if dom.contains("data-gpu=\"none\"") && cfg!(target_os = "macos") {
        eprintln!("no WebGPU adapter: the CPU simulator drew");
        return;
    }
    assert!(
        dom.contains("data-gpu=\"used\""),
        "the GPU did not run: {dom}"
    );
    assert!(dom.contains("data-gpu-in-flight=\"3\""), "{dom}");
    assert!(trapped("GPU"), "{dom}");
}

/// On WebGPU (SwiftShader's, in a headless Chrome), a kernel calls the closures it keeps in
/// values (`gpu.closure.1`): `tests/gpu-values`' kernel, a row a closure (kept in a local, a
/// struct and another closure, given by a function, written in a closure, reading a `Vec`),
/// gives the simulator's image, and a check that fails in a closure fails its isolated scope
/// where the closure makes it, as the simulator says.
#[test]
fn a_kernel_calls_the_closures_it_keeps_in_values_on_webgpu() {
    let Some(chrome) = chrome() else {
        eprintln!("skipped: no Chrome to run the page in");
        return;
    };
    a_kernel_calls_the_closures_it_keeps_in_values_on_webgpu_page(&on_webgpu(
        chrome,
        "gpu-values",
        "values",
        Adapter::Software,
    ));
}

/// What that test's page says, on whichever adapter ran it.
fn a_kernel_calls_the_closures_it_keeps_in_values_on_webgpu_page(dom: &str) {
    assert!(dom.contains("closures agree: 37221"), "{dom}");
    let tile = "index out of bounds at src/main.moddil:72:27, \
                in the kernel instance of the tile at (8, 8)";
    assert!(dom.contains(&format!("trapped: {tile}")), "{dom}");
    assert!(dom.contains(&format!("on the CPU: {tile}")), "{dom}");
    assert!(dom.contains("[info] done") && !dom.contains("not reached"));
    if dom.contains("data-gpu=\"none\"") && cfg!(target_os = "macos") {
        eprintln!("no WebGPU adapter: the CPU simulator drew");
        return;
    }
    assert!(
        dom.contains("data-gpu=\"used\""),
        "the GPU did not run: {dom}"
    );
}

/// On WebGPU (SwiftShader's, in a headless Chrome), a kernel reads the enums of its
/// parameters from their bytes as the CPU does (`gpu.kernel.2`): `tests/gpu-enums`' kernel
/// with three values of them, each variant of enums told apart by a tag (`Option<f32>`, an
/// enum of the program's) and by a value the payload never is (`Option<bool>`,
/// `Option<char>`), in the parameters and in the elements of their `Vec`s, gives the
/// simulator's images, pixel for pixel.
#[test]
fn a_kernel_reads_the_enums_of_its_parameters_on_webgpu() {
    let Some(chrome) = chrome() else {
        eprintln!("skipped: no Chrome to run the page in");
        return;
    };
    let dom = on_webgpu(chrome, "gpu-enums", "enums", Adapter::Software);
    a_kernel_reads_the_enums_of_its_parameters_on_webgpu_page(&dom);
}

/// What that test's page says, on whichever adapter ran it.
fn a_kernel_reads_the_enums_of_its_parameters_on_webgpu_page(dom: &str) {
    let said = "enums: 0 pixels differ, 44904 21120 36096";
    assert!(dom.contains(said), "{dom}");
    assert!(dom.contains("[info] done"), "{dom}");
    if dom.contains("data-gpu=\"none\"") && cfg!(target_os = "macos") {
        eprintln!("no WebGPU adapter: the CPU simulator drew");
        return;
    }
    assert!(
        dom.contains("data-gpu=\"used\""),
        "the GPU did not run: {dom}"
    );
}

/// On WebGPU (SwiftShader's, in a headless Chrome), a kernel changes values through `&mut`
/// borrows as on the CPU (`gpu.kernel.2`): `tests/gpu-borrows`' kernel, a row a way (`for`
/// loops over a range and a `Vec`'s elements, functions given a borrow of a local, a field
/// and an element, closures that change what they captured, called there, by a function
/// given one and through a borrow of one), gives the simulator's image, pixel for pixel; and
/// a check that fails in a loop fails its isolated scope where the loop makes it.
#[test]
fn a_kernel_changes_values_through_borrows_on_webgpu() {
    let Some(chrome) = chrome() else {
        eprintln!("skipped: no Chrome to run the page in");
        return;
    };
    let dom = on_webgpu(chrome, "gpu-borrows", "borrows", Adapter::Software);
    a_kernel_changes_values_through_borrows_on_webgpu_page(&dom);
}

/// What that test's page says, on whichever adapter ran it.
fn a_kernel_changes_values_through_borrows_on_webgpu_page(dom: &str) {
    let said = |start: &str| {
        let line = dom.lines().find_map(|l| l.split_once(start));
        let (_, said) = line.unwrap_or_else(|| panic!("no `{start}`: {dom}"));
        said.split('<').next().expect("its text").trim().to_string()
    };
    assert_eq!(said("borrows: "), "0 pixels differ, 53466", "{dom}");
    // Consts, a NaN and an infinity the kernel makes, and what a float is.
    assert_eq!(said("floats: "), "0 pixels differ, 60288", "{dom}");
    let tile = "index out of bounds at src/main.moddil:128:17, \
                in the kernel instance of the tile at (8, 8)";
    assert_eq!(said("trapped: "), tile, "{dom}");
    assert_eq!(said("on the CPU: "), tile, "{dom}");
    assert!(dom.contains("[info] done") && !dom.contains("not reached"));
    if dom.contains("data-gpu=\"none\"") && cfg!(target_os = "macos") {
        eprintln!("no WebGPU adapter: the CPU simulator drew");
        return;
    }
    assert!(
        dom.contains("data-gpu=\"used\""),
        "the GPU did not run: {dom}"
    );
}

/// On WebGPU (SwiftShader's, in a headless Chrome), each kind of check a kernel makes traps as
/// it does on the CPU (`gpu.trap.1`): `tests/gpu-traps`' kernels each fail one in the instance
/// of the tile at (8, 8), in an isolated scope, on the GPU and then on the simulator, and the
/// two say the same: the trap's kind, its line and column, and its tile. An error a function
/// fails with, which the kernel's `?!` said would not happen, is an unexpected error on both,
/// where the `?!` is, whether the function is the program's, one that passes on another's
/// failure, or the prelude's, or fails with one of several types; and a failure that is caught
/// gives the simulator's image, one of several types caught by its type too. A refinement that
/// what its base's function made breaks is broken on both, at the call.
#[test]
fn every_kind_of_trap_in_a_kernel_is_the_simulator_s_on_webgpu() {
    let Some(chrome) = chrome() else {
        eprintln!("skipped: no Chrome to run the page in");
        return;
    };
    every_kind_of_trap_in_a_kernel_is_the_simulator_s_on_webgpu_page(&on_webgpu(
        chrome,
        "gpu-traps",
        "traps",
        Adapter::Software,
    ));
}

/// What that test's page says, on whichever adapter ran it.
fn every_kind_of_trap_in_a_kernel_is_the_simulator_s_on_webgpu_page(dom: &str) {
    // What the program logged of kernel `name` on `runner`.
    let said = |name: &str, runner: &str| {
        let start = format!("{name} on the {runner}: ");
        let line = dom.lines().find_map(|l| l.split_once(&start));
        let (_, said) = line.unwrap_or_else(|| panic!("no `{start}`: {dom}"));
        said.split('<').next().expect("its text").trim().to_string()
    };
    let on_gpu = dom.contains("data-gpu=\"used\"");
    let traps = [
        ("overflow", "overflow", "29:13"),
        ("division", "division by zero", "36:13"),
        ("index", "index out of bounds", "45:13"),
        ("assert", "assertion failed", "52:5"),
        ("requires", "precondition broken", "66:17"),
        ("ensures", "postcondition broken", "71:13"),
        ("invariant", "invariant broken", "93:13"),
        ("unexpected", "unexpected error", "119:17"),
        ("passed on", "unexpected error", "127:17"),
        ("prelude", "unexpected error", "135:16"),
        ("none", "unexpected error", "143:14"),
        ("unreachable", "unreachable", "151:9"),
        ("refinement", "refinement broken", "189:13"),
        ("several", "unexpected error", "280:17"),
    ];
    for (name, kind, at) in traps {
        let want =
            format!("{kind} at src/main.moddil:{at}, in the kernel instance of the tile at (8, 8)");
        assert_eq!(said(name, "CPU"), want, "{name}, on the simulator");
        assert_eq!(said(name, "GPU"), want, "{name}, on the GPU");
    }
    assert!(dom.contains("caught failures agree: 33456 33456"), "{dom}");
    let several = "caught failures of several types: 0 pixels differ, 39023 39023";
    assert!(dom.contains(several), "{dom}");
    assert!(dom.contains("[info] done"), "{dom}");
    if dom.contains("data-gpu=\"none\"") && cfg!(target_os = "macos") {
        eprintln!("no WebGPU adapter: the CPU simulator drew");
        return;
    }
    assert!(on_gpu, "the GPU did not run: {dom}");
}

/// Every conversion between the numbers a kernel has, on the software WebGPU adapter and on the
/// CPU simulator, is the same (`gpu.int.1`, `num.convert.1`): `tests/gpu-convert` draws a pixel
/// per conversion, of each type to each (`int`, the sized integers and `f32`) by `to`,
/// `checked_to`, `truncate`, `wrap`, `saturate` and `round`, for values at, inside and one past
/// each type's ends, negative ones, and of an `f32` a NaN, the infinities and fractions, and a
/// `char` of each code; the program counts the pixels that differ. And a `to` that fails where the
/// kernel's `?!` said it would not is an unexpected error on both, at the `?!`, naming the tile
/// (`gpu.trap.1`).
#[test]
fn every_conversion_in_a_kernel_is_the_simulator_s_on_webgpu() {
    let Some(chrome) = chrome() else {
        eprintln!("skipped: no Chrome to run the page in");
        return;
    };
    every_conversion_in_a_kernel_is_the_simulator_s_on_webgpu_page(&on_webgpu(
        chrome,
        "gpu-convert",
        "convert",
        Adapter::Software,
    ));
}

/// What that test's page says, on whichever adapter ran it.
fn every_conversion_in_a_kernel_is_the_simulator_s_on_webgpu_page(dom: &str) {
    let said = |start: &str| {
        let line = dom.lines().find_map(|l| l.split_once(start));
        let (_, said) = line.unwrap_or_else(|| panic!("no `{start}`: {dom}"));
        said.split('<').next().expect("its text").trim().to_string()
    };
    assert_eq!(said("conversions that differ: "), "0 of 18816", "{dom}");
    // Each case's `?!` is on a line of its own in the program.
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/gpu-convert/src/main.moddil");
    let source = std::fs::read_to_string(source).expect("the program's source");
    let mut cases = 0;
    for (k, line) in source.lines().enumerate() {
        let Some((before, _)) = line.split_once(&format!("?! \"case {cases}\"")) else {
            continue;
        };
        // The trap is where the expression the `?!` follows begins: after `word(`.
        let column = before.find("word(").expect("the word of what is converted") + 6;
        let want = format!(
            "unexpected error at src/main.moddil:{}:{column}, in the kernel instance of the tile at (8, 8)",
            k + 1
        );
        assert_eq!(said(&format!("case {cases} on the CPU: ")), want);
        assert_eq!(said(&format!("case {cases} on the GPU: ")), want);
        cases += 1;
    }
    assert_eq!(cases, 20, "the cases of `fails`");
    assert!(dom.contains("[info] done"), "{dom}");
    if dom.contains("data-gpu=\"none\"") && cfg!(target_os = "macos") {
        eprintln!("no WebGPU adapter: the CPU simulator drew");
        return;
    }
    assert!(
        dom.contains("data-gpu=\"used\""),
        "the GPU did not run: {dom}"
    );
}

/// Builds `tests/opfs`, whose `main` works with files in `out`, into a directory of its own:
/// that directory.
fn built_opfs(name: &str) -> PathBuf {
    let dir = tmp("web").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a temporary directory");
    let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/opfs");
    let out = moddil()
        .args(["build", "--wasm"])
        .arg(&project)
        .arg("-o")
        .arg(dir.join("opfs.mjs"))
        .ran();
    assert!(out.ok(), "{}", out.stderr);
    dir
}

/// A built program's files in a browser's origin-private file system (`os.file.1`), stood in
/// for by one in memory (`tests/opfs/fake-opfs.mjs`) in Node: written through writable streams,
/// as in a page, and through synchronous access handles, as in a worker. The program checks
/// each step, and leaves `out/done.txt` alone.
#[test]
fn a_built_program_keeps_its_files_in_an_origin_private_file_system() {
    let Some(node) = node() else {
        eprintln!("skipped: no Node");
        return;
    };
    let dir = built_opfs("opfs-node");
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/opfs/fake-opfs.mjs"),
        dir.join("fake-opfs.mjs"),
    )
    .expect("copied");
    write(
        dir.join("drive.mjs"),
        "import { run } from './opfs.mjs';\n\
         import { root, tree } from './fake-opfs.mjs';\n\
         const sync = process.argv[2] === 'sync';\n\
         const code = await run({ opfs: { root: async () => root, sync } });\n\
         console.log(JSON.stringify({ code, tree: tree() }));\n",
    );
    for how in ["streams", "sync"] {
        let out = Command::new(node).arg(dir.join("drive.mjs")).arg(how).ran();
        let stdout = &out.stdout;
        let stderr = &out.stderr;
        assert!(out.ok(), "{how}: {stderr}");
        assert_eq!(
            stdout.trim(),
            r#"{"code":0,"tree":{"out/":"","out/done.txt":"done"}}"#,
            "{how}: {stderr}"
        );
    }
}

/// The same program in a headless Chrome's own origin-private file system, from a page (so
/// through writable streams), and OPFS's `move` for a rename.
#[test]
fn a_built_program_keeps_its_files_in_a_browsers_file_system() {
    in_chrome("opfs-page", "opfs.html");
}

/// And in a dedicated worker of a page there, where a file open for writing is written through
/// OPFS's synchronous access handles: the worker runs the program and gives the page its exit
/// code.
#[test]
fn a_built_program_keeps_its_files_in_a_browsers_worker() {
    in_chrome("opfs-worker", "worker.html");
}

/// Builds the program that works with files into a directory named `name`, and has a headless
/// Chrome open `page` of it: the program exits with 0 there.
fn in_chrome(name: &str, page: &str) {
    let Some(chrome) = chrome() else {
        eprintln!("skipped: no Chrome to run the page in");
        return;
    };
    let dir = built_opfs(name);
    write(
        dir.join("worker.mjs"),
        "import { run } from './opfs.mjs';\n\
         const lines = [];\n\
         const code = await run({ error: (s) => lines.push(s) });\n\
         postMessage({ code, lines });\n",
    );
    write(
        dir.join("worker.html"),
        "<!doctype html>\n<meta charset=\"utf-8\">\n<pre id=\"out\"></pre>\n\
         <script type=\"module\">\n\
         const w = new Worker('./worker.mjs', { type: 'module' });\n\
         const end = (code, text) => {\n\
           document.getElementById('out').textContent = text;\n\
           document.body.dataset.exit = String(code);\n\
         };\n\
         w.onmessage = (e) => end(e.data.code, e.data.lines.join('\\n'));\n\
         w.onerror = (e) => end('error', e.message);\n\
         </script>\n",
    );
    let (port, done) = serve(&dir);
    let _browser = Browser::open(
        &dir,
        Command::new(chrome)
            .args([
                "--headless=new",
                "--disable-gpu",
                "--no-first-run",
                "--no-sandbox",
            ])
            .arg(format!("http://127.0.0.1:{port}/{page}")),
    );
    let dom = done
        .recv_timeout(Duration::from_secs(120))
        .expect("the page finishes within 120 s");
    assert!(dom.contains("data-exit=\"0\""), "{dom}");
}

/// Builds `tests/fetch`, whose `main` asks two local servers and logs what each request was
/// answered, into a directory named `name`: that directory.
fn built_fetch(name: &str) -> PathBuf {
    let dir = fresh_dir(tmp("web").join(name));
    let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fetch");
    let out = moddil()
        .args(["build", "--wasm"])
        .arg(&project)
        .arg("-o")
        .arg(dir.join("fetch.mjs"))
        .ran();
    assert!(out.ok(), "{}", out.stderr);
    dir
}

/// Each of `lines` is in `log`, the log of `tests/fetch`'s program.
fn logged(log: &str, lines: &[&str]) {
    for line in lines {
        assert!(log.contains(line), "{line}: {log}");
    }
}

/// An `http::Client`'s `http://` requests in Node, which has sockets: each goes over a
/// connection of the program's own, so a redirect is an answer, and so is what a server of
/// another origin says.
#[test]
fn a_built_programs_http_requests_go_over_its_own_connections_in_node() {
    let Some(node) = node() else {
        eprintln!("skipped: no Node");
        return;
    };
    let dir = built_fetch("fetch-node");
    let (port, _done) = serve(&dir);
    let (other, _done) = serve(&dir);
    let out = Command::new(node)
        .arg(dir.join("fetch.mjs"))
        .args(["--port", &port.to_string(), "--other", &other.to_string()])
        .ran();
    let log = &out.stderr;
    assert_eq!(out.code, Some(0), "{log}");
    logged(
        log,
        &[
            "[info] get: 200 hello",
            "[info] post: 200 echo: sent",
            "[info] said: 200 said: yes",
            "[info] missing: 404 ",
            "[info] moved: 302 ",
            "[info] shared: 200 shared",
            "[info] kept: 200 hello",
        ],
    );
}

/// The same requests in a headless Chrome, which has no sockets: each is the browser's `fetch`
/// (`os.web.2`). Its own origin's server answers a `GET` and a `POST`, and with a status that
/// is not a success; a redirect is no answer, since a page is shown none of one; and another
/// origin's answer is the program's only if that server shares it.
#[test]
fn a_built_programs_http_requests_are_fetched_in_a_browser() {
    let Some(chrome) = chrome() else {
        eprintln!("skipped: no Chrome to run the page in");
        return;
    };
    let dir = built_fetch("fetch-page");
    let (port, done) = serve(&dir);
    let (other, _done) = serve(&dir);
    write(
        dir.join("ask.html"),
        &format!(
            "<!doctype html>\n<meta charset=\"utf-8\">\n<pre id=\"out\"></pre>\n\
             <script type=\"module\">\n\
             import {{ run }} from './fetch.mjs';\n\
             const lines = [];\n\
             const args = ['--port', '{port}', '--other', '{other}'];\n\
             const code = await run({{ error: (s) => lines.push(s), args }});\n\
             document.getElementById('out').textContent = lines.join('\\n');\n\
             document.body.dataset.exit = String(code);\n\
             </script>\n"
        ),
    );
    let _browser = Browser::open(
        &dir,
        Command::new(chrome)
            .args([
                "--headless=new",
                "--disable-gpu",
                "--no-first-run",
                "--no-sandbox",
            ])
            .arg(format!("http://127.0.0.1:{port}/ask.html")),
    );
    let dom = done
        .recv_timeout(Duration::from_secs(120))
        .expect("the page finishes within 120 s");
    assert!(dom.contains("data-exit=\"0\""), "{dom}");
    logged(
        &dom,
        &[
            "[info] get: 200 hello",
            "[info] post: 200 echo: sent",
            "[info] said: 200 said: yes",
            "[info] missing: 404 ",
            "[info] moved: none (no answer)",
            "[info] shared: 200 shared",
            "[info] kept: none (no answer)",
        ],
    );
}

/// A page has no standard input unless it gives the program one (`os.stdio.3`): the `stdin` of
/// `run`, read each time the program waits for more, a piece at a time, and closed when the
/// program has done with it. Without one the program's standard input has ended.
#[test]
fn a_page_gives_a_built_program_its_standard_input() {
    let Some(chrome) = chrome() else {
        eprintln!("skipped: no Chrome to run the page in");
        return;
    };
    let dir = tmp("web/stdin-page");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a temporary directory");
    let out = moddil()
        .args(["build", "--wasm"])
        .arg(repo().join("conformance/2027/main/stdio"))
        .arg("-o")
        .arg(dir.join("stdio.mjs"))
        .ran();
    assert!(out.ok(), "{}", out.stderr);
    write(
        dir.join("typed.html"),
        "<!doctype html>\n<meta charset=\"utf-8\">\n<pre id=\"out\"></pre>\n\
         <script type=\"module\">\n\
         import { run } from './stdio.mjs';\n\
         const said = [];\n\
         const pieces = ['one\\ntw', 'o\\n', 'last'];\n\
         let reads = 0, closed = 0;\n\
         const stdin = {\n\
           read: async () => {\n\
             reads += 1;\n\
             await new Promise((r) => setTimeout(r, 20));\n\
             const p = pieces.shift();\n\
             return p === undefined ? null : new TextEncoder().encode(p);\n\
           },\n\
           close: () => { closed += 1; },\n\
         };\n\
         let text = '';\n\
         const error = (s) => said.push(s);\n\
         const code = await run({ out: (s) => { text += s; }, error, stdin, args: ['cat'] });\n\
         let none = '';\n\
         const other = await run({ out: (s) => { none += s; }, error, args: ['cat'] });\n\
         document.getElementById('out').textContent =\n\
           JSON.stringify({ text, reads, closed, none, other, said });\n\
         document.body.dataset.exit = String(code);\n\
         </script>\n",
    );
    let (port, done) = serve(&dir);
    let _browser = Browser::open(
        &dir,
        Command::new(chrome)
            .args([
                "--headless=new",
                "--disable-gpu",
                "--no-first-run",
                "--no-sandbox",
            ])
            .arg(format!("http://127.0.0.1:{port}/typed.html")),
    );
    let dom = done
        .recv_timeout(Duration::from_secs(120))
        .expect("the page finishes within 120 s");
    assert!(dom.contains("data-exit=\"0\""), "{dom}");
    // Each piece was asked for once, and the end; and the program's lines are whole.
    assert!(
        dom.contains(
            r#"{"text":"[one]\n[two]\n[last]\n","reads":4,"closed":1,"none":"","other":0,"#
        ),
        "{dom}"
    );
}
