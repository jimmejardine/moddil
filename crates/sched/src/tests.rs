use super::*;
use moddil_cast::Fit;

/// No OS: a test's run.
struct NoOs;

impl Host for NoOs {
    fn watch(&mut self, _: usize) {}
    fn watch_signals(&mut self) {}
    fn waiting(&self) -> bool {
        false
    }
    fn poll(&mut self, _: Option<Duration>) -> Vec<Event> {
        Vec::new()
    }
    fn elapsed(&self) -> i64 {
        0
    }
}

type Sched = Scheduler<Vec<u8>, (), (), NoOs>;

/// An OS that brings the events given it, once.
struct Brings(Vec<Event>);

impl Host for Brings {
    fn watch(&mut self, _: usize) {}
    fn watch_signals(&mut self) {}
    fn waiting(&self) -> bool {
        !self.0.is_empty()
    }
    fn poll(&mut self, _: Option<Duration>) -> Vec<Event> {
        std::mem::take(&mut self.0)
    }
    fn elapsed(&self) -> i64 {
        0
    }
}

#[test]
fn room_on_a_connection_tells_each_task_waiting_for_it_once() {
    let mut s = Scheduler::<Vec<u8>, (), (), Brings>::new();
    s.set_os(Brings(Vec::new()));
    let gone = s.os_channel(OsSource::Room, 7);
    s.drop_receiver(gone);
    let (a, b) = (
        s.os_channel(OsSource::Room, 7),
        s.os_channel(OsSource::Room, 7),
    );
    let other = s.os_channel(OsSource::Room, 8);
    assert_eq!(
        s.feeds.waiting_for_room(7),
        [a, b],
        "one whose receiver is gone is left out"
    );
    assert!(!s.can_recv(a) && !s.can_recv(b));
    s.bring(vec![Event::Room(7), Event::Room(7)]);
    // One value each, then no sender; another connection's waiter is told nothing.
    for c in [a, b] {
        assert!(s.pop(c).is_some());
        assert!(s.pop(c).is_none());
        assert_eq!(s.channels[c].senders(), 0);
    }
    assert!(!s.can_recv(other));
    assert_eq!(s.channels[other].senders(), 1);
    assert!(s.feeds.waiting_for_room(7).is_empty());
}

#[test]
fn a_launch_s_completion_goes_to_its_channel_once() {
    let mut s = Scheduler::<Vec<u8>, (), (), Brings>::new();
    s.set_os(Brings(Vec::new()));
    let (a, b) = (
        s.os_channel(OsSource::Launch, 1),
        s.os_channel(OsSource::Launch, 2),
    );
    // A launch whose task is gone: its completion is forgotten.
    let gone = s.os_channel(OsSource::Launch, 3);
    s.drop_receiver(gone);
    assert!(!s.can_recv(a) && !s.can_recv(b));
    // In any order, each to its own launch, with its code.
    s.bring(vec![
        Event::Launched(2, 1),
        Event::Launched(3, 1),
        Event::Launched(1, 9),
    ]);
    assert_eq!(s.pop(a), Some(9i64.to_le_bytes().to_vec()));
    assert_eq!(s.pop(b), Some(1i64.to_le_bytes().to_vec()));
    for c in [a, b] {
        assert!(s.pop(c).is_none());
        assert_eq!(s.channels[c].senders(), 0);
    }
    assert!(!s.feeds.launched());
    // Outside a run of `main` there is no GPU: the channel has no sender.
    let mut t = Scheduler::<Vec<u8>, (), (), Brings>::new();
    let c = t.os_channel(OsSource::Launch, 1);
    assert_eq!(t.channels[c].senders(), 0);
    // Nor is launch 0 one, in a run of `main`.
    let c = s.os_channel(OsSource::Launch, 0);
    assert_eq!(s.channels[c].senders(), 0);
    assert!(!s.feeds.launched());
}

/// The run's own task waiting for a scope of two tasks, which have run.
fn two_tasks() -> (Sched, usize, usize) {
    let mut s = Sched::new();
    let scope = s.open_scope(0, false, -1);
    let (a, b) = (s.spawn(scope, false, None), s.spawn(scope, false, None));
    s.block(0, Wait::Scope(scope));
    assert_eq!((s.pop_ready(), s.pop_ready()), (Some(a), Some(b)));
    (s, a, b)
}

#[test]
fn the_tasks_say_what_each_waits_for() {
    let (mut s, a, b) = two_tasks();
    let c = s.channel(0);
    s.block(a, Wait::Recv(c));
    let tasks = s.tasks();
    assert_eq!(
        tasks.iter().map(|t| t.doing).collect::<Vec<_>>(),
        [Doing::EndsScope(0), Doing::Receives(c), Doing::Runs]
    );
    assert_eq!((tasks[1].scope, tasks[1].owner), (Some(0), Some(0)));
    assert_eq!(
        tasks[1].words(),
        [a.fit::<i64>(), 0, 0, 0, 6, c.fit::<i64>(), 0]
    );
    assert_eq!(tasks[0].words(), [0, -1, -1, 0, 3, 0, 0]);
    assert_eq!(s.task_words().len(), 3 * 8 * TaskInfo::WORDS);
    assert_eq!(
        s.task_tree(),
        "task 0 (the run's own, executor 0): waits for scope 0's tasks, for 0 ms\n\
         task 1 (in scope 0 of task 0, executor 0): receives on channel 0, for 0 ms\n\
         task 2 (in scope 0 of task 0, executor 0): runs\n"
    );
    // A task ended is no longer one of them.
    s.end(b, Outcome::Cancelled);
    assert_eq!(s.tasks().len(), 2);
}

#[test]
fn tasks_waiting_on_a_channel_are_no_ring() {
    let (mut s, a, b) = two_tasks();
    let c = s.channel(0);
    s.block(a, Wait::Recv(c));
    s.block(b, Wait::Recv(c));
    assert_eq!(s.wait_cycle(), None);
    assert!(
        s.deadlock_report()
            .starts_with("every task waits:\n  task 0 ")
    );
}

#[test]
fn tasks_waiting_on_channels_the_other_has_used_are_a_ring() {
    let (mut s, a, b) = two_tasks();
    let (to_a, to_b) = (s.channel(1), s.channel(1));
    // Each has received from its own, and now waits for room in the other's.
    s.used(to_a, a, false);
    s.used(to_b, b, false);
    s.block(a, Wait::Send(to_b));
    s.block(b, Wait::Send(to_a));
    assert_eq!(s.wait_cycle(), Some(vec![a, b]));
    // Each receiving from a channel the other has sent on.
    let (mut s, a, b) = two_tasks();
    let (to_a, to_b) = (s.channel(0), s.channel(0));
    s.used(to_a, b, true);
    s.used(to_b, a, true);
    s.block(a, Wait::Recv(to_a));
    s.block(b, Wait::Recv(to_b));
    assert_eq!(s.wait_cycle(), Some(vec![a, b]));
    assert!(
        s.deadlock_report()
            .starts_with("tasks waiting for each other: task 1, which waits for task 2,"),
    );
    // One that has sent on its own channel waits for no other there.
    let (mut s, a, _) = two_tasks();
    let c = s.channel(0);
    s.used(c, a, true);
    s.block(a, Wait::Recv(c));
    assert_eq!(s.wait_cycle(), None);
}

#[test]
fn tasks_waiting_on_channels_whose_other_end_the_other_holds_are_a_ring() {
    // Each receives first from a channel whose sender the other was moved as it started
    // and has not used.
    let (mut s, a, b) = two_tasks();
    let (to_a, to_b) = (s.channel(0), s.channel(0));
    for c in [to_a, to_b] {
        s.holds(c, 0, true, None);
        s.holds(c, 0, false, None);
    }
    s.holds(to_a, a, false, Some(0));
    s.holds(to_b, a, true, Some(0));
    s.holds(to_b, b, false, Some(0));
    s.holds(to_a, b, true, Some(0));
    s.block(a, Wait::Recv(to_a));
    s.block(b, Wait::Recv(to_b));
    assert_eq!(s.wait_cycle(), Some(vec![a, b]));
    // The task that made them holds no sender any more: nothing waits for it.
    let (mut s, a, b) = two_tasks();
    let c = s.channel(0);
    s.holds(c, a, true, None);
    s.holds(c, a, false, None);
    s.holds(c, a, true, None);
    s.holds(c, b, true, Some(a));
    s.lets_go(c, a);
    s.block(b, Wait::Recv(c));
    s.block(a, Wait::Join(b));
    // `b` waits on a channel whose only known sender is itself, and `a` for `b`.
    assert_eq!(s.wait_cycle(), None);
    // One it still holds a clone of is waited for.
    s.holds(c, a, true, None);
    assert_eq!(s.wait_cycle(), Some(vec![a, b]));
    // A sender let go by a task not known to hold one changes nothing.
    s.lets_go(c, 0);
    assert_eq!(s.wait_cycle(), Some(vec![a, b]));
    // One it sends in a message is the receiver's, and its no more.
    let (mut s, a, b) = two_tasks();
    let (c, mail) = (s.channel(0), s.channel(1));
    s.holds(c, a, true, None);
    s.used(mail, a, true);
    s.push(mail, vec![7]);
    s.used(mail, b, false);
    assert_eq!(s.pop(mail), Some(vec![7]));
    assert_eq!(s.mover(b), Some(a));
    s.holds(c, b, true, s.mover(b));
    s.block(b, Wait::Recv(c));
    s.block(a, Wait::Join(b));
    assert_eq!(s.wait_cycle(), None);
}

#[test]
fn tasks_holding_each_others_cells_are_a_ring() {
    let (mut s, a, b) = two_tasks();
    // Each parked at the cell the other holds.
    s.park_held(a, 100, b.fit::<i64>());
    s.park_held(b, 200, a.fit::<i64>());
    assert_eq!(s.wait_cycle(), Some(vec![a, b]));
    let report = s.deadlock_report();
    assert!(
        report.starts_with(
            "tasks waiting for each other: task 1, which waits for task 2, which waits for \
             task 1\n"
        ),
        "{report}"
    );
    assert!(
        report.contains(
            "task 2 (in scope 0 of task 0, executor 0): waits at a sync cell task 1 holds"
        ),
        "{report}"
    );
    // One let go: no ring is left.
    assert_eq!(s.unpark(200, 1), 1);
    assert_eq!(s.wait_cycle(), None);
}

#[test]
fn a_cells_holder_is_lent_the_priority_of_the_task_parked_at_it() {
    let (mut s, a, b) = two_tasks();
    let executor = |priority| Executor {
        kind: 0,
        cores: (0, 0),
        node: -1,
        priority,
        busy_poll: false,
        threads: 0,
    };
    let (low, high) = (s.new_executor(executor(0)), s.new_executor(executor(2)));
    s.place(a, low, 0);
    s.place(b, high, 0);
    assert_eq!(s.lent(a), None);
    s.park_held(b, 100, a.fit::<i64>());
    assert_eq!((s.lent(a), s.lent(b)), (Some(2), None));
    // Let go, it is lent nothing.
    s.unpark(100, 1);
    assert_eq!(s.lent(a), None);
}

#[test]
fn a_task_joining_one_that_waits_for_it_is_a_ring() {
    let (mut s, a, b) = two_tasks();
    s.block(a, Wait::Join(b));
    s.block(b, Wait::Join(a));
    assert_eq!(s.wait_cycle(), Some(vec![a, b]));
}

/// What a task left to be told its cancellation with is called once: by what cancels its
/// scope, or at once if it is cancelled already, and not once it is forgotten, or while
/// the task unwinds.
#[test]
fn a_task_waiting_out_of_sight_is_told_its_cancellation_once() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let told = Arc::new(AtomicUsize::new(0));
    let tell = |told: &Arc<AtomicUsize>| -> Told {
        let told = told.clone();
        Box::new(move || {
            told.fetch_add(1, Ordering::SeqCst);
        })
    };
    // Cancelled while it waits: told then, and not again.
    let (mut s, a, _) = two_tasks();
    s.on_cancel(a, tell(&told));
    assert_eq!(told.load(Ordering::SeqCst), 0);
    s.fail(0, Failure::Error(Vec::new()));
    assert_eq!(told.load(Ordering::SeqCst), 1);
    assert!(s.cancelled(a));
    s.fail(0, Failure::Error(Vec::new()));
    assert_eq!(told.load(Ordering::SeqCst), 1);
    // Cancelled already: told at once.
    s.on_cancel(a, tell(&told));
    assert_eq!(told.load(Ordering::SeqCst), 2);
    // Forgotten before its scope is cancelled: not told.
    let (mut s, a, b) = two_tasks();
    s.on_cancel(a, tell(&told));
    s.forget_cancel(a);
    // Unwinding already: its cleanup is not cancelled again.
    s.start_unwinding(b);
    s.on_cancel(b, tell(&told));
    s.fail(0, Failure::Error(Vec::new()));
    assert_eq!(told.load(Ordering::SeqCst), 2);
    // A scope inside a cancelled one is cancelled with it.
    let (mut s, a, _) = two_tasks();
    let inner = s.open_scope(a, false, -1);
    let c = s.spawn(inner, false, None);
    s.on_cancel(c, tell(&told));
    s.fail(0, Failure::Error(Vec::new()));
    assert_eq!(told.load(Ordering::SeqCst), 3);
}

/// A trap in what a task runs for another fails the isolated scope it is in, and the task, which
/// was not unwinding, finds itself cancelled where it next waits.
#[test]
fn a_trap_in_what_a_task_runs_for_another_cancels_it() {
    let mut s = Sched::new();
    let scope = s.open_scope(0, true, -1);
    let t = s.spawn(scope, true, None);
    s.fail(scope, Failure::Trapped(()));
    s.start_unwinding(t);
    assert!(!s.cancelled(t));
    s.unwinds_later(t);
    assert!(s.cancelled(t) && !s.unwinding(t));
}
