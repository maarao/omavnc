#![allow(dead_code)]

use std::time::{Duration, Instant};

use rfb::Event;

/// The next event, failing the test if none arrives within 15 s.
pub fn next(rx: &async_channel::Receiver<Event>) -> Event {
    next_within(rx, Duration::from_secs(15)).expect("timed out waiting for an event")
}

pub fn next_within(rx: &async_channel::Receiver<Event>, timeout: Duration) -> Option<Event> {
    let deadline = Instant::now() + timeout;
    loop {
        match rx.try_recv() {
            Ok(ev) => return Some(ev),
            Err(async_channel::TryRecvError::Closed) => panic!("event channel closed"),
            Err(async_channel::TryRecvError::Empty) if Instant::now() >= deadline => return None,
            Err(async_channel::TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}

/// The error the session ended with, skipping any other events.
pub fn disconnect_error(rx: &async_channel::Receiver<Event>) -> Option<rfb::Error> {
    loop {
        if let Event::Disconnected(e) = next(rx) {
            return e;
        }
    }
}
