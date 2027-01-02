//! Programs that listen and connect: back-pressure, executors, TLS, the tour, topologies.

use std::process::Stdio;

use moddil_test_support::all;

use super::*;

/// A task that writes to a connection whose other end does not read waits, once the connection
/// holds its bound unsent (`os.net.1`): the program writes 64 MiB to a peer that reads nothing
/// until the program says, half a second on, and exits with 0 only if its writer had not
/// finished by then. Then the peer reads it all, the end of it more slowly than the program
/// ends: what a connection closed still held is sent before the run is over.
fn a_task_writing_faster_than_its_peer_reads_waits_everywhere(how: &[&str], _: &str) {
    use std::io::{BufRead, Read};
    ensure_runtime();
    let project = repo().join("conformance/2027/main/unsent");
    if !can_run(how) {
        return;
    }
    let port = free_port();
    let program = Running::start(
        moddil()
            .args(how)
            .arg(&project)
            .args(["--", "--port", &port.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::piped()),
    );
    let mut peer = program.connect(port);
    let mut said = std::io::BufReader::new(program.pipes().2.expect("its standard error"));
    let mut line = String::new();
    said.read_line(&mut line).expect("a line");
    assert_eq!(line.trim(), "read", "{how:?}");
    let mut got = 0usize;
    let mut buf = vec![0u8; 1 << 16];
    while got < 64 << 20 {
        match peer.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                assert!(
                    buf[..n]
                        .iter()
                        .enumerate()
                        .all(|(i, b)| *b == b"0123456789abcdef"[(got + i) % 16]),
                    "{how:?}: the bytes arrived changed"
                );
                got += n;
                // The last of it is read slowly, so the program has closed the connection
                // and ended with bytes still unsent: they arrive all the same.
                if got > 56 << 20 {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        }
    }
    let mut rest = String::new();
    let _ = said.read_to_string(&mut rest);
    let code = program.end();
    assert_eq!(got, 64 << 20, "{how:?}: not all arrived");
    assert_eq!(code, Some(0), "{how:?}: {rest}");
}

each_way!(
    a_task_writing_faster_than_its_peer_reads_waits_everywhere,
    run_and_parallel
);

/// A connection the program takes nothing from is left unread once it holds its bound
/// (`os.net.2`), so its peer finds no room to write: the program takes nothing from its first
/// connection until its second says to, and the peer, writing 32 MiB, is stopped before it has
/// written half. Told to, the program takes it all. Under the parallel runtime the connection
/// is a worker's reactor's: on Linux, an `io_uring`'s.
fn a_peer_writing_faster_than_a_program_reads_is_slowed_everywhere(how: &[&str], _: &str) {
    use std::io::{ErrorKind, Write};
    use std::time::{Duration, Instant};
    ensure_runtime();
    let project = repo().join("conformance/2027/main/unread");
    // More than twice what Linux keeps for a connection nothing is taken from: some 5 MiB, in
    // the two sockets' buffers and the program's megabyte.
    const ALL: usize = 32 << 20;
    let chunk = vec![7u8; 1 << 16];
    if !can_run(how) {
        return;
    }
    let port = free_port();
    let kib = ALL >> 10;
    let program = Running::start(
        moddil()
            .args(how)
            .arg(&project)
            .args(["--", "--port", &port.to_string()])
            .args(["--kib", &kib.to_string()])
            .stdout(Stdio::null()),
    );
    let mut data = program.connect(port);
    let mut word = std::net::TcpStream::connect(("127.0.0.1", port)).expect("a second");
    data.set_nonblocking(true)
        .expect("a socket that does not wait");
    // Written until there is no room for half a second: then the program is told to read.
    let (mut written, mut told, mut full) = (0, false, None::<Instant>);
    let began = Instant::now();
    while written < ALL {
        assert!(began.elapsed() < Duration::from_secs(120), "{how:?}: stuck");
        match data.write(&chunk[..chunk.len().min(ALL - written)]) {
            Ok(n) => {
                written += n;
                full = None;
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                let since = *full.get_or_insert_with(Instant::now);
                if !told && since.elapsed() > Duration::from_millis(500) {
                    assert!(written < ALL / 2, "{how:?}: {written} bytes were taken");
                    word.write_all(b"read").expect("the word");
                    told = true;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(e) => panic!("{how:?}: {e}"),
        }
    }
    assert!(told, "{how:?}: the peer was never slowed");
    drop(data);
    assert_eq!(program.end(), Some(0), "{how:?}");
}

each_way!(
    a_peer_writing_faster_than_a_program_reads_is_slowed_everywhere,
    run_and_parallel
);

/// Connections served by tasks on executors of their own (a pinned one that polls, an affine
/// one, a pool) answer everywhere: each echoes many round trips. Under the parallel runtime
/// those executors' workers have reactors, which each connection follows its task to.
fn connections_are_served_on_executors_of_their_own_everywhere(how: &[&str], _: &str) {
    use std::io::{Read, Write};
    use std::time::Duration;
    ensure_runtime();
    let project = repo().join("conformance/2027/main/placed");
    if !can_run(how) {
        return;
    }
    let port = free_port();
    let program = Running::start(
        moddil()
            .args(how)
            .arg(&project)
            .args(["--", "--port", &port.to_string()])
            .stdout(Stdio::null()),
    );
    let first = program.connect(port);
    let mut conns = vec![first];
    for _ in 0..2 {
        conns.push(std::net::TcpStream::connect(("127.0.0.1", port)).expect("another"));
    }
    for c in &conns {
        c.set_read_timeout(Some(Duration::from_secs(60)))
            .expect("a time limit");
    }
    for round in 0..200u32 {
        for (i, c) in conns.iter_mut().enumerate() {
            let sent = format!("{i}:{round:04}");
            c.write_all(sent.as_bytes()).expect("it takes them");
            let mut got = vec![0u8; sent.len()];
            c.read_exact(&mut got)
                .unwrap_or_else(|e| panic!("{how:?}: connection {i}, round {round}: {e}"));
            assert_eq!(got, sent.as_bytes(), "{how:?}");
        }
    }
    drop(conns);
    assert_eq!(program.end(), Some(0), "{how:?}");
}

each_way!(
    connections_are_served_on_executors_of_their_own_everywhere,
    run_and_parallel
);

/// An `http::Client`'s requests to an HTTPS server are answered on every runner: over TLS of
/// its own natively and on the MIR interpreter, and through the host's `fetch` as WASM
/// (`os.web.2`), where Node is told to trust the test CA. The server runs natively.
fn an_https_server_answers_a_client_on_every_runner(how: &[&str], _: &str) {
    ensure_runtime();
    let project = fixture("https");
    if !can_run(how) {
        return;
    }
    let port = free_port();
    let server =
        Running::start(
            moddil()
                .arg("run")
                .arg(&project)
                .args(["--", "--port", &port.to_string()]),
        );
    drop(server.connect(port));
    let out = moddil()
        .args(how)
        .arg(&project)
        .args(["--", "--port", &port.to_string(), "--ask", "yes"])
        .env("NODE_EXTRA_CA_CERTS", project.join("ca.pem"))
        .ran();
    assert_eq!(out.code, Some(0), "{how:?}: {}", out.stderr);
}

each_way!(an_https_server_answers_a_client_on_every_runner, run);

/// Sends `request` to `port` on this machine, and gives the whole response.
fn exchange(port: u16, request: &str) -> String {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).expect("the server answers");
    s.set_read_timeout(Some(std::time::Duration::from_secs(30)))
        .expect("a timeout");
    s.write_all(request.as_bytes()).expect("the request goes");
    let mut out = String::new();
    s.read_to_string(&mut out).expect("a response");
    out
}

/// The tour serves HTTP for real (`os.1`): it runs, creates a link, follows it,
/// and stops at a `stop` line on standard input, exiting with 0.
fn the_tour_serves(how: &[&str]) {
    use std::io::Write;
    let dir = repo().join("tour/shorty");
    let port = free_port();
    let program = Running::start(
        moddil()
            .arg("run")
            .args(how)
            .arg(&dir)
            .args(["--", "--port", &port.to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped()),
    );
    // Ready once it accepts a connection.
    drop(program.connect(port));
    let body = r#"{"url": "https://moddil.com"}"#;
    let created = exchange(
        port,
        &format!(
            "POST /links HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ),
    );
    assert!(created.starts_with("HTTP/1.1 201"), "{how:?}: {created}");
    let code = created
        .split("\"code\":\"")
        .nth(1)
        .and_then(|r| r.split('"').next())
        .expect("a code");
    let followed = exchange(
        port,
        &format!("GET /{code} HTTP/1.1\r\nHost: localhost\r\n\r\n"),
    );
    assert!(followed.starts_with("HTTP/1.1 308"), "{how:?}: {followed}");
    assert!(
        followed.contains("Location: https://moddil.com"),
        "{how:?}: {followed}"
    );
    let plain = r#"{"url": "http://moddil.com"}"#;
    let refused = exchange(
        port,
        &format!(
            "POST /links HTTP/1.1\r\nContent-Length: {}\r\n\r\n{plain}",
            plain.len()
        ),
    );
    assert!(refused.starts_with("HTTP/1.1 400"), "{how:?}: {refused}");
    let (stdin, _, stderr) = program.pipes();
    let stderr = all(stderr);
    writeln!(stdin.expect("a pipe"), "stop").expect("the stop goes");
    let code = program.end();
    let stderr = stderr.join().expect("its standard error");
    assert_eq!(code, Some(0), "{how:?}: {stderr}");
    assert!(
        !stderr.contains("on the interpreter"),
        "{how:?}: it fell back to the interpreter"
    );
}

#[test]
fn the_tour_serves_natively() {
    the_tour_serves(&[]);
}

/// Under the parallel runtime its reactor brings the connections in while tasks run.
#[test]
fn the_tour_serves_in_parallel() {
    the_tour_serves(&["--runtime", "parallel"]);
}

#[test]
fn the_tour_serves_on_the_interpreter() {
    the_tour_serves(&["--interp"]);
}

#[test]
fn the_tour_serves_as_wasm() {
    if node().is_some() {
        the_tour_serves(&["--wasm"]);
    }
}

/// The program `tests/split`, written to a directory of its own, `name`, with a topology of
/// each mode.
fn split_project(name: &str) -> PathBuf {
    let dir = fresh(name);
    let mods = mods();
    let write = |name: &str, text: &str| write(dir.join(name), text);
    write(
        "moddil.toml",
        &format!(
            "[mod]\nname = \"split\"\nedition = \"2027\"\n\n[[exe]]\nname = \"split\"\n\
             main = \"src/main.moddil\"\n\n[dependencies]\n\
             moddil = {{ path = \"{mods}/moddil\" }}\nremote = {{ path = \"{mods}/remote\" }}\n\
             serde = {{ path = \"{mods}/serde\" }}\n"
        ),
    );
    write("src/lib.moddil", include_str!("../split/src/lib.moddil"));
    write("src/api.moddil", include_str!("../split/src/api.moddil"));
    write("src/main.moddil", include_str!("../split/src/main.moddil"));
    let port = free_port();
    write(
        "topology.toml",
        &format!(
            "[topology.dev]\nmode = \"single-process\"\napi = {{ retries = \"2\" }}\n\n\
             [topology.sim]\nmode = \"sim\"\nseed = \"3\"\napi = {{ deadline = \"5s\" }}\n\n\
             [topology.local]\nmode = \"processes\"\n\
             api = {{ address = \"127.0.0.1:{port}\", deadline = \"30s\", retries = \"1\" }}\n"
        ),
    );
    dir
}

/// `moddil run --topology` (`dist.topology.1`): a component and the rest of the program, in one
/// process and in two, the second calling the first over HTTP. The program is `tests/split`.
fn a_topology_runs_components_in_processes(topology: &str, _: &str) {
    let dir = split_project(&format!("cli-topology-{topology}"));
    let out = moddil()
        .args(["run", "--topology", topology])
        .arg(&dir)
        .ran();
    let stdout = &out.stdout;
    assert!(out.ok(), "{topology}: {stdout}{}", out.stderr);
    assert_eq!(stdout.trim(), "42", "{topology}");
}

each_way!(a_topology_runs_components_in_processes: dev => "dev", sim => "sim", local => "local");

/// A component whose peer is not there: told of it, the call goes over the network, and fails.
#[test]
fn a_component_whose_peer_is_not_there_fails() {
    let dir = split_project("cli-topology-peer");
    let out = moddil()
        .arg("run")
        .arg(&dir)
        .args([
            "--",
            "--moddil-peers",
            &format!("api=127.0.0.1:{}", free_port()),
        ])
        .ran();
    assert_eq!(out.stdout.trim(), "1");
}
