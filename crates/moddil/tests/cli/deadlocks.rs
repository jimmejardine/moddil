//! What a deadlock says each task waits for, on every runner.

use super::*;

/// A program whose tasks all wait: one receives on a channel whose sender is kept.
const DEADLOCK: &str = "fn main() {
    let (tx, rx) = channel::<int>(0);
    scope(|s| {
        s.spawn(|| rx.recv());
        s.spawn(|| yield_now());
    });
    tx.send(1) ?! \"kept\";
}
";

/// A deadlock says what each task waits for (`observability.md`: Deadlock reports), on every
/// runner.
#[test]
fn a_deadlock_says_what_each_task_waits_for_everywhere() {
    let path = file("deadlock.moddil", DEADLOCK);
    for how in [
        &["run"][..],
        &["run", "--interp"],
        &["run", "--wasm"],
        &["run", "--runtime", "parallel"],
    ] {
        let Some(out) = on(how, &path) else {
            continue;
        };
        let stderr = &out.stderr;
        assert_eq!(out.code, Some(70), "{how:?}: {stderr}");
        for want in [
            "trap: deadlock",
            "every task waits:",
            "task 0 (the run's own, executor 0): waits for scope 0's tasks",
            "task 2 (in scope 0 of task 0, executor 0): receives on channel 0",
        ] {
            assert!(stderr.contains(want), "{how:?}: no `{want}` in {stderr}");
        }
    }
}

/// A program whose two tasks each wait for room in a channel the other receives from, having
/// received from its own.
const RING: &str = "fn main() {
    let (to_a, at_a) = channel::<int>(1);
    let (to_b, at_b) = channel::<int>(1);
    to_a.send(1) ?! \"open\";
    to_b.send(1) ?! \"open\";
    scope(|s| {
        s.spawn(|| {
            at_a.recv();
            to_b.send(2) ?! \"open\";
            to_b.send(3) ?! \"open\";
        });
        s.spawn(|| {
            at_b.recv();
            to_a.send(2) ?! \"open\";
            to_a.send(3) ?! \"open\";
        });
    });
}
";

/// A deadlock's report names the tasks waiting for each other through channels, each for
/// room in one the other has received from, on every runner.
#[test]
fn a_deadlock_names_a_ring_through_channels_everywhere() {
    let path = file("ring.moddil", RING);
    for how in [
        &["run"][..],
        &["run", "--interp"],
        &["run", "--wasm"],
        &["run", "--runtime", "parallel"],
    ] {
        let Some(out) = on(how, &path) else {
            continue;
        };
        let stderr = &out.stderr;
        assert_eq!(out.code, Some(70), "{how:?}: {stderr}");
        for want in [
            "trap: deadlock",
            "tasks waiting for each other: task 2, which waits for task 3, which waits for task 2",
            "task 2 (in scope 0 of task 0, executor 0): sends on channel 1",
            "task 3 (in scope 0 of task 0, executor 0): sends on channel 0",
        ] {
            assert!(stderr.contains(want), "{how:?}: no `{want}` in {stderr}");
        }
    }
}

/// Two tasks that each receive first, from a channel whose sender the other holds and has
/// not used: the ends borrowed from the task that made them, moved to each task in a struct,
/// and one of them received in a message.
const UNUSED_ENDS: [(&str, &str); 6] = [
    (
        "ring-borrowed.moddil",
        "fn main() {
    let (to_a, at_a) = channel::<int>(0);
    let (to_b, at_b) = channel::<int>(0);
    scope(|s| {
        s.spawn(|| {
            at_a.recv();
            to_b.send(2) ?! \"open\";
        });
        s.spawn(|| {
            at_b.recv();
            to_a.send(2) ?! \"open\";
        });
    });
}
",
    ),
    (
        "ring-moved.moddil",
        "struct Ends {
    from: Receiver<int>,
    to: Sender<int>,
}

fn serve(ends: Ends) {
    ends.from.recv();
    ends.to.send(2) ?! \"open\";
}

fn main() {
    let (to_a, at_a) = channel::<int>(0);
    let (to_b, at_b) = channel::<int>(0);
    let a = Ends { from: at_a, to: to_b };
    let b = Ends { from: at_b, to: to_a };
    scope(|s| {
        s.spawn(|| serve(a));
        s.spawn(|| serve(b));
    });
}
",
    ),
    (
        "ring-sent.moddil",
        "fn main() {
    let (to_a, at_a) = channel::<int>(0);
    let (to_b, at_b) = channel::<int>(0);
    let (ends, got) = channel::<Sender<int>>(1);
    ends.send(to_a) ?! \"open\";
    scope(|s| {
        s.spawn(|| {
            at_a.recv();
            to_b.send(1) ?! \"open\";
        });
        s.spawn(|| {
            let to_a = got.recv() ?! \"sent\";
            at_b.recv();
            to_a.send(1) ?! \"open\";
        });
    });
}
",
    ),
    (
        "ring-boxed.moddil",
        "trait Work {
    fn run(&self) with suspend;
}

struct Relay {
    from: Receiver<int>,
    to: Sender<int>,
}

impl Work for Relay {
    fn run(&self) with suspend {
        self.from.recv();
        self.to.send(2) ?! \"open\";
    }
}

fn main() {
    let (to_a, at_a) = channel::<int>(0);
    let (to_b, at_b) = channel::<int>(0);
    let a: Box<dyn Work> = Box::new(Relay { from: at_a, to: to_b });
    let b: Box<dyn Work> = Box::new(Relay { from: at_b, to: to_a });
    scope(|s| {
        s.spawn(|| {
            let mine = a;
            mine.run();
        });
        s.spawn(|| {
            let mine = b;
            mine.run();
        });
    });
}
",
    ),
    (
        "ring-shared.moddil",
        "struct Relay {
    from: Receiver<int>,
    to: Sender<int>,
}

fn main() {
    let (to_a, at_a) = channel::<int>(0);
    let (to_b, at_b) = channel::<int>(0);
    let a = Relay { from: at_a, to: to_b }.to_rc();
    let b = Relay { from: at_b, to: to_a }.to_rc();
    scope(|s| {
        s.spawn(|| {
            let mine = a;
            mine.from.recv();
            mine.to.send(1) ?! \"open\";
        });
        s.spawn(|| {
            let mine = b;
            mine.from.recv();
            mine.to.send(2) ?! \"open\";
        });
    });
}
",
    ),
    (
        "ring-mailed.moddil",
        "fn main() {
    let (to_a, at_a) = channel::<int>(0);
    let (to_b, at_b) = channel::<int>(0);
    let (mail_a, box_a) = channel::<Sender<int>>(1);
    let (mail_b, box_b) = channel::<Sender<int>>(1);
    scope(|s| {
        s.spawn(|| {
            let to = box_a.recv();
            at_a.recv();
            if let Some(to) = to {
                to.send(1) ?! \"open\";
            }
        });
        s.spawn(|| {
            let to = box_b.recv();
            at_b.recv();
            if let Some(to) = to {
                to.send(2) ?! \"open\";
            }
        });
        mail_a.send(to_b) ?! \"open\";
        mail_b.send(to_a) ?! \"open\";
    });
}
",
    ),
];

/// A deadlock's report names the ring of tasks waiting on channels whose other end each
/// other holds and has not used, on every runner.
#[test]
fn a_deadlock_names_a_ring_through_unused_ends_everywhere() {
    for (name, source) in UNUSED_ENDS {
        let path = file(name, source);
        for how in [
            &["run"][..],
            &["run", "--interp"],
            &["run", "--wasm"],
            &["run", "--runtime", "parallel"],
        ] {
            let Some(out) = on(how, &path) else {
                continue;
            };
            let stderr = &out.stderr;
            assert_eq!(out.code, Some(70), "{name} {how:?}: {stderr}");
            let want = "tasks waiting for each other: task 2, which waits for task 3, which \
                        waits for task 2";
            assert!(stderr.contains(want), "{name} {how:?}: {stderr}");
        }
    }
}

#[test]
fn a_built_program_says_what_each_task_of_a_deadlock_waits_for() {
    if let Some(out) = built("deadlocked", DEADLOCK) {
        assert_eq!(out.code, Some(70));
        let stderr = &out.stderr;
        assert!(stderr.contains("trap: deadlock"), "{stderr}");
        assert!(
            stderr.contains("  task 2 (in scope 0 of task 0, executor 0): receives on channel 0"),
            "{stderr}"
        );
    }
}
