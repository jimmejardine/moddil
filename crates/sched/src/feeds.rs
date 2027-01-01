//! Which channel each of the OS's events goes to (`os.1`).

use moddil_cast::Fit;
use std::collections::HashMap;

use crate::Event;

/// The channels the OS's events go to.
#[derive(Default)]
pub(crate) struct Feeds {
    /// Each listener's connections.
    incoming: HashMap<usize, usize>,
    /// Each connection's arrivals.
    arrivals: HashMap<usize, usize>,
    /// The connection each channel of `arrivals` is fed by.
    fed: HashMap<usize, usize>,
    /// The channels of the tasks waiting for each connection to have room to write.
    rooms: HashMap<usize, Vec<usize>>,
    /// The channel of each kernel launch in flight on the GPU, which its completion goes to.
    launches: HashMap<usize, usize>,
    signals: Option<usize>,
}

/// What an event does to a channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Delivery {
    /// It is sent this value.
    Value(usize, i64),
    /// It is sent this value, if its receiver is alive, and nothing more: it is told once, as a
    /// timer tells.
    Last(usize, i64),
    /// It is sent nothing more.
    End(usize),
}

impl Feeds {
    /// Listener `id`'s connections go to channel `c`.
    pub(crate) fn incoming(&mut self, id: usize, c: usize) {
        self.incoming.insert(id, c);
    }

    /// What connection `id` receives goes to channel `c`. The channel it went to before, which
    /// gets no more.
    pub(crate) fn arrivals(&mut self, id: usize, c: usize) -> Option<usize> {
        let before = self.arrivals.insert(id, c);
        if let Some(before) = before {
            self.fed.remove(&before);
        }
        self.fed.insert(c, id);
        before
    }

    /// The signals go to channel `c`.
    pub(crate) fn signals(&mut self, c: usize) {
        self.signals = Some(c);
    }

    /// Channel `c` is told when connection `id` has room. Those of its others that are not
    /// `alive` waited for nothing and are forgotten, so they stay few.
    pub(crate) fn room(&mut self, id: usize, c: usize, alive: impl Fn(usize) -> bool) {
        let waiting = self.rooms.entry(id).or_default();
        waiting.retain(|&c| alive(c));
        waiting.push(c);
    }

    /// Channel `c` is told when kernel launch `id` is done.
    pub(crate) fn launch(&mut self, id: usize, c: usize) {
        self.launches.insert(id, c);
    }

    /// Whether a kernel launch is in flight.
    pub(crate) fn launched(&self) -> bool {
        !self.launches.is_empty()
    }

    /// The connection whose arrivals go to channel `c`, if one's do.
    pub(crate) fn connection(&self, c: usize) -> Option<usize> {
        self.fed.get(&c).copied()
    }

    /// What `event` does, in order. What is told once, or ends, is forgotten.
    pub(crate) fn deliver(&mut self, event: Event) -> Vec<Delivery> {
        let value = |c: Option<&usize>, v: i64| c.map(|&c| Delivery::Value(c, v));
        let one = match event {
            Event::Accepted(l, conn) => value(self.incoming.get(&l), conn.fit::<i64>()),
            Event::Data(conn, n) => value(self.arrivals.get(&conn), n.fit::<i64>()),
            Event::Signal(s) => value(self.signals.as_ref(), s),
            Event::Ended(conn) => self.arrivals.remove(&conn).map(|c| {
                self.fed.remove(&c);
                Delivery::End(c)
            }),
            // A launch whose task is gone (cancelled) is only forgotten.
            Event::Launched(launch, code) => {
                (self.launches.remove(&launch)).map(|c| Delivery::Last(c, code))
            }
            Event::Room(conn) => {
                let waiting = self.rooms.remove(&conn).unwrap_or_default();
                return waiting.into_iter().map(|c| Delivery::Last(c, 0)).collect();
            }
        };
        one.into_iter().collect()
    }

    /// The channels waiting for connection `id` to have room.
    #[cfg(test)]
    pub(crate) fn waiting_for_room(&self, id: usize) -> &[usize] {
        self.rooms.get(&id).map_or(&[], Vec::as_slice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_event_goes_to_its_channel_until_it_ends() {
        let mut f = Feeds::default();
        assert_eq!(f.deliver(Event::Data(3, 9)), []);
        assert_eq!(f.arrivals(3, 10), None);
        // Asked for again, they go to the new channel alone.
        assert_eq!(f.arrivals(3, 11), Some(10));
        assert_eq!((f.connection(10), f.connection(11)), (None, Some(3)));
        assert_eq!(f.deliver(Event::Data(3, 9)), [Delivery::Value(11, 9)]);
        assert_eq!(f.deliver(Event::Ended(3)), [Delivery::End(11)]);
        assert_eq!(f.connection(11), None);
        assert_eq!(f.deliver(Event::Ended(3)), []);
    }

    #[test]
    fn a_launch_and_a_room_are_told_once() {
        let mut f = Feeds::default();
        f.launch(1, 20);
        f.room(4, 21, |_| true);
        f.room(4, 22, |c| c != 21);
        f.room(4, 23, |_| true);
        assert!(f.launched());
        assert_eq!(f.deliver(Event::Launched(1, 7)), [Delivery::Last(20, 7)]);
        assert!(!f.launched());
        let told = [Delivery::Last(22, 0), Delivery::Last(23, 0)];
        assert_eq!(f.deliver(Event::Room(4)), told);
        assert_eq!(f.deliver(Event::Room(4)), []);
    }
}
