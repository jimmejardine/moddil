//! A [`Net`](super::Net)'s reactors: the run's, and a group for each set of workers that has
//! its own.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use mio::{Poll, Waker};
use moddil_sched::Held as _;

use super::WAKE;
use super::ring::Ring;

/// How many groups of workers' reactors a run may have: one an executor with reactors.
const GROUPS: usize = 256;

/// A reactor's wait: whoever holds it has the reactor's turn.
pub(super) enum Wait {
    Ready(Poll, mio::Events),
    /// A ring's completions, as a turn takes them.
    Ring(Vec<(u64, i32, u32)>),
}

/// What a reactor's sockets are registered with, or handed to.
pub(super) enum Back {
    Ready {
        registry: mio::Registry,
        waker: Waker,
    },
    Ring(Box<Ring>),
}

/// A wait, and what is registered with it.
pub(super) struct Reactor {
    pub(super) turn: Mutex<Wait>,
    pub(super) back: Back,
    /// The handles to look at again, whatever the OS says of them.
    pub(super) again: Mutex<Vec<usize>>,
    /// How many connections are registered with it.
    pub(super) conns: AtomicUsize,
    /// Whether a thread waits in it now.
    pub(super) attended: AtomicBool,
    /// Whether it was woken since a turn last waited in it: the next turn that would wait
    /// does not. What the OS says of a wake may be taken by a turn that waits for nothing,
    /// another thread's, and the wake is not for that one.
    pub(super) woken: AtomicBool,
    /// When its last turn ended, in milliseconds since the [`Net`] was made.
    pub(super) turned: AtomicU64,
}

impl Reactor {
    /// A reactor that waits for completions, if `completions` and the kernel has them, and
    /// else for readiness.
    fn new(completions: bool) -> Reactor {
        let (turn, back) = match completions.then(Ring::new).flatten() {
            Some(ring) => (Wait::Ring(Vec::new()), Back::Ring(Box::new(ring))),
            None => {
                let poll = Poll::new().expect("the OS's wait for readiness");
                let waker = Waker::new(poll.registry(), WAKE).expect("a waker");
                let registry = poll.registry().try_clone().expect("the OS's registry");
                (
                    Wait::Ready(poll, mio::Events::with_capacity(256)),
                    Back::Ready { registry, waker },
                )
            }
        };
        Reactor {
            turn: Mutex::new(turn),
            back,
            again: Mutex::new(Vec::new()),
            conns: AtomicUsize::new(0),
            attended: AtomicBool::new(false),
            woken: AtomicBool::new(false),
            turned: AtomicU64::new(0),
        }
    }

    pub(super) const fn ring(&self) -> Option<&Ring> {
        match &self.back {
            Back::Ring(ring) => Some(ring),
            Back::Ready { .. } => None,
        }
    }

    /// Ends its wait, under way or the next.
    pub(super) fn wake(&self) {
        self.wake_from(None);
    }

    /// As [`Reactor::wake`], by the thread whose own reactor is `from`, if it has one: from
    /// ring to ring, where both wait for completions.
    pub(super) fn wake_from(&self, from: Option<&Reactor>) {
        self.woken.store(true, Ordering::SeqCst);
        match &self.back {
            Back::Ready { waker, .. } => {
                let _ = waker.wake();
            }
            Back::Ring(ring) => match from.and_then(Reactor::ring) {
                Some(from) => ring.wake_from(from),
                None => ring.wake(),
            },
        }
    }

    /// Has `id` looked at in its next turn, which a wait under way ends for.
    pub(super) fn again(&self, id: usize) {
        self.again.lock().held().push(id);
        self.wake();
    }
}

/// Reactors made together, for one executor's workers: the first's number, and each.
type Group = (usize, Box<[Reactor]>);

/// The reactors of a run, numbered from the run's, 0. They are only ever added to.
pub(super) struct Reactors {
    /// The run's.
    run: Reactor,
    /// The workers', a group for each [`Reactors::split`] and [`Reactors::more`] in the order
    /// made, each with the number of its first: the groups made come first.
    groups: Box<[OnceLock<Group>]>,
    /// How many workers' there are.
    workers: AtomicUsize,
    /// Held while a group is made.
    adding: Mutex<()>,
    /// Those new connections are spread over: the first's number, and how many.
    spread: OnceLock<(usize, usize)>,
    /// Whether the workers' wait for completions, where the kernel has them.
    completions: bool,
    /// Which worker's the next connection goes to, when none is preferred.
    next: AtomicUsize,
}

impl Reactors {
    /// The run's alone. Workers' made later wait for completions, if `completions` and the kernel
    /// has them.
    pub(super) fn new(completions: bool) -> Reactors {
        Reactors {
            run: Reactor::new(false),
            groups: (0..GROUPS).map(|_| OnceLock::new()).collect(),
            workers: AtomicUsize::new(0),
            adding: Mutex::new(()),
            spread: OnceLock::new(),
            completions,
            next: AtomicUsize::new(0),
        }
    }

    /// Adds `n` that new connections are spread over, the first time: the first's number, or 0
    /// if there are none.
    pub(super) fn split(&self, n: usize) -> usize {
        if let Some(&(first, _)) = self.spread.get() {
            return first;
        }
        let first = self.more(n);
        if first == 0 {
            return 0;
        }
        self.spread.get_or_init(|| (first, n)).0
    }

    /// Adds `n`: the first's number, or 0 if none were.
    pub(super) fn more(&self, n: usize) -> usize {
        let _held = self.adding.lock().held();
        let first = self.count();
        let Some(group) = self.groups.iter().find(|g| g.get().is_none()) else {
            return 0;
        };
        if n == 0 {
            return 0;
        }
        let made = (0..n).map(|_| Reactor::new(self.completions)).collect();
        let _ = group.set((first, made));
        self.workers.fetch_add(n, Ordering::AcqRel);
        first
    }

    /// How many there are, the run's included.
    pub(super) fn count(&self) -> usize {
        1 + self.workers.load(Ordering::Acquire)
    }

    /// Reactor `k`, or the run's if there is none.
    pub(super) fn at(&self, k: usize) -> &Reactor {
        if k == 0 {
            return &self.run;
        }
        for group in &self.groups {
            let Some((first, reactors)) = group.get() else {
                break;
            };
            if let Some(r) = k.checked_sub(*first).and_then(|i| reactors.get(i)) {
                return r;
            }
        }
        &self.run
    }

    /// The number of the one a new connection goes to: `prefer`, if that is a worker's, or else
    /// the next of those they are spread over.
    pub(super) fn for_connection(&self, prefer: Option<usize>) -> usize {
        match (prefer, self.spread.get()) {
            (Some(k), _) if (1..self.count()).contains(&k) => k,
            (_, Some(&(first, n))) => first + self.next.fetch_add(1, Ordering::Relaxed) % n,
            _ => 0,
        }
    }
}
