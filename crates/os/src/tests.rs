use moddil_cast::Fit;
use std::io::Read;
use std::net::TcpListener;
use std::time::{Duration, Instant};

use super::net::Net;
use super::{Event, Os, READ_BOUND, WRITE_BOUND};

/// More than a socket's buffers take, so a write cannot all go at once.
const BIG: usize = 32 << 20;

fn bytes() -> Vec<u8> {
    (0..BIG).map(|i| (i * 7 % 251).fit::<u8>()).collect()
}

/// An OS with a connection to a peer of the test's own, which reads nothing yet: one
/// with no worker's reactor, so the connection is the run's; one with a worker's that waits
/// for readiness; and, where the kernel has them, one with a worker's that waits for
/// completions.
fn connected() -> Vec<(Os, usize, std::net::TcpStream)> {
    let mut nets = vec![Net::new()];
    nets.extend(crate::net::tests::each(1));
    nets.into_iter()
        .map(|net| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let os = Os::over(Vec::new(), net);
            let conn = os.connect("127.0.0.1", port).unwrap();
            let (peer, _) = listener.accept().unwrap();
            (os, conn, peer)
        })
        .collect()
}

/// A turn of the reactor the connection is with: the last.
fn poll(os: &Os, wait: Option<Duration>) -> Vec<Event> {
    let net = os.net();
    net.turn(net.reactors() - 1, wait, |events| events)
}

/// The peer reads to the connection's end, on a thread of its own.
fn read_all(mut peer: std::net::TcpStream) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut got = Vec::new();
        peer.read_to_end(&mut got).unwrap();
        got
    })
}

/// Chunk `k` of a stream: 1 MiB, each chunk's bytes its own.
fn chunk(k: usize) -> Vec<u8> {
    (0..1 << 20)
        .map(|i| ((i + k * 13) % 251).fit::<u8>())
        .collect()
}

#[test]
fn a_write_the_socket_cannot_take_waits_for_polls_to_write_it() {
    for (os, conn, peer) in connected() {
        // Written until the socket has no room, with the peer reading nothing.
        let began = Instant::now();
        let mut chunks = 0;
        while os.unsent(conn) == 0 {
            assert!(chunks < 1024, "the socket took 1 GiB");
            os.write(conn, &chunk(chunks)).unwrap();
            chunks += 1;
        }
        os.write(conn, b"end").unwrap();
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "the writes waited for the peer"
        );
        let reader = read_all(peer);
        while os.unsent(conn) > 0 {
            poll(&os, Some(Duration::from_millis(10)));
        }
        os.close(conn);
        let got = reader.join().unwrap();
        assert_eq!(got.len(), (chunks << 20) + 3);
        for (k, part) in got.chunks(1 << 20).take(chunks).enumerate() {
            assert!(part == chunk(k), "chunk {k} arrived changed");
        }
        assert_eq!(&got[chunks << 20..], b"end");
    }
}

#[test]
fn a_connection_past_its_bound_says_when_it_has_room_again() {
    for (os, conn, peer) in connected() {
        assert_eq!(os.unsent(conn), 0);
        let mut chunks = 0;
        while os.unsent(conn) <= WRITE_BOUND {
            assert!(chunks < 1024, "the socket took 1 GiB");
            os.write(conn, &chunk(chunks)).unwrap();
            chunks += 1;
        }
        // The peer reads nothing: no room comes, and the OS still waits for it.
        assert!(!poll(&os, Some(Duration::from_millis(20))).contains(&Event::Room(conn)));
        assert!(os.waiting());
        let reader = read_all(peer);
        let began = Instant::now();
        let mut rooms = 0;
        while os.unsent(conn) > 0 {
            assert!(
                began.elapsed() < Duration::from_secs(60),
                "nothing was read"
            );
            let events = poll(&os, Some(Duration::from_millis(10)));
            if events.contains(&Event::Room(conn)) {
                assert!(os.unsent(conn) <= WRITE_BOUND / 2);
                rooms += 1;
            }
        }
        rooms += poll(&os, Some(Duration::ZERO)).len();
        assert_eq!(rooms, 1, "room is said once");
        assert!(!os.waiting());
        os.close(conn);
        assert_eq!(reader.join().unwrap().len(), chunks << 20);
        assert_eq!(os.unsent(conn), 0);
    }
}

#[test]
fn a_connection_the_program_does_not_take_from_is_left_unread() {
    use std::io::Write;
    for (os, conn, mut peer) in connected() {
        os.watch(conn);
        let writer = std::thread::spawn(move || peer.write_all(&bytes()).unwrap());
        // Nothing is taken: the connection holds its bound, and no more comes.
        let (mut held, mut quiet) = (0, 0);
        let began = Instant::now();
        while quiet < 5 || held < READ_BOUND {
            assert!(
                began.elapsed() < Duration::from_secs(60),
                "{held} bytes came"
            );
            let got: usize = poll(&os, Some(Duration::from_millis(20)))
                .iter()
                .map(|e| match e {
                    Event::Data(_, n) => *n,
                    _ => 0,
                })
                .sum();
            quiet = if got == 0 { quiet + 1 } else { 0 };
            held += got;
            assert!(held < READ_BOUND + 4096, "{held} bytes were read");
        }
        // Taken, it all comes, and never more than the bound waits.
        let mut out = vec![0u8; 1 << 16];
        let (mut taken, mut ended) = (0, false);
        while !ended || held > taken {
            let n = os.take(conn, &mut out);
            taken += n;
            let wait = Duration::from_millis(if n > 0 { 0 } else { 10 });
            for e in poll(&os, Some(wait)) {
                match e {
                    Event::Data(_, n) => held += n,
                    Event::Ended(_) => ended = true,
                    _ => {}
                }
            }
            assert!(held - taken < READ_BOUND + 4096);
        }
        writer.join().unwrap();
        assert_eq!(taken, BIG);
    }
}

#[test]
fn a_connection_closed_with_bytes_left_sends_them_first() {
    for (os, conn, peer) in connected() {
        os.write(conn, &bytes()).unwrap();
        os.close(conn);
        assert!(os.write(conn, b"more").is_err());
        let reader = read_all(peer);
        while os.unsent(conn) > 0 {
            poll(&os, Some(Duration::from_millis(10)));
        }
        assert_eq!(reader.join().unwrap().len(), BIG);
    }
}

#[test]
fn the_os_dropped_sends_what_is_left() {
    for (os, conn, peer) in connected() {
        os.write(conn, &bytes()).unwrap();
        let reader = read_all(peer);
        drop(os);
        assert_eq!(reader.join().unwrap().len(), BIG);
    }
}
