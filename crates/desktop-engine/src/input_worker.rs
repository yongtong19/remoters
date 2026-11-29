//! Dedicated host input injection worker with consecutive `Input::Move` coalescing.
//!
//! Offloads synchronous OS input injection (`SendInput` on Windows, `CGEventPost` on macOS)
//! completely off the Tokio video fanout task so host video broadcast (`encoder.units`) can
//! never be preempted or delayed by Win32/AppKit input-queue contention during window drags.

use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
};

use remoters_core::{Input, Point};

const MAX_NON_MOVE_QUEUE: usize = 256;

struct QueueState {
    ordered: VecDeque<Input>,
    pending_move: Option<Point>,
    closed: bool,
}

/// Dedicated OS worker thread for host-side input injection.
pub struct HostInputWorker {
    shared: Arc<(Mutex<QueueState>, Condvar)>,
    join: Option<JoinHandle<()>>,
}

impl HostInputWorker {
    /// Spawns the dedicated `remoters-host-input` worker thread executing `handler` for each
    /// coalesced [`Input`] event in causal order.
    pub fn spawn<F>(mut handler: F) -> std::io::Result<Self>
    where
        F: FnMut(Input) + Send + 'static,
    {
        let shared = Arc::new((
            Mutex::new(QueueState {
                ordered: VecDeque::with_capacity(32),
                pending_move: None,
                closed: false,
            }),
            Condvar::new(),
        ));
        let worker_shared = Arc::clone(&shared);
        let join = thread::Builder::new()
            .name("remoters-host-input".into())
            .spawn(move || {
                let (lock, cv) = &*worker_shared;
                loop {
                    let next = {
                        let mut state = lock.lock().unwrap_or_else(|p| p.into_inner());
                        while state.ordered.is_empty()
                            && state.pending_move.is_none()
                            && !state.closed
                        {
                            state = cv.wait(state).unwrap_or_else(|p| p.into_inner());
                        }
                        if let Some(ev) = state.ordered.pop_front() {
                            Some(ev)
                        } else if let Some(pt) = state.pending_move.take() {
                            Some(Input::Move(pt))
                        } else {
                            None
                        }
                    };
                    match next {
                        Some(ev) => handler(ev),
                        None => break,
                    }
                }
            })?;
        Ok(Self {
            shared,
            join: Some(join),
        })
    }

    /// Enqueues an input event without blocking the caller (non-blocking O(1)).
    ///
    /// Consecutive `Input::Move` events overwrite `pending_move` (collapsing bursts to latest).
    /// Any non-move event (`Button`, `Key`, `Scroll`, `Release`, `Gamepad`) flushes `pending_move`
    /// into the ordered queue BEFORE itself so clicks/scrolls always land at the exact latest point.
    pub fn enqueue(&self, input: Input) {
        let (lock, cv) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(|p| p.into_inner());
        if state.closed {
            return;
        }
        match input {
            Input::Move(pt) => {
                state.pending_move = Some(pt);
            }
            other => {
                if let Some(pt) = state.pending_move.take() {
                    if state.ordered.len() >= MAX_NON_MOVE_QUEUE {
                        let _ = state.ordered.pop_front();
                    }
                    state.ordered.push_back(Input::Move(pt));
                }
                if state.ordered.len() >= MAX_NON_MOVE_QUEUE {
                    let _ = state.ordered.pop_front();
                }
                state.ordered.push_back(other);
            }
        }
        cv.notify_one();
    }

    pub fn shutdown(&mut self) {
        let (lock, cv) = &*self.shared;
        {
            let mut state = lock.lock().unwrap_or_else(|p| p.into_inner());
            state.closed = true;
            cv.notify_all();
        }
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for HostInputWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use remoters_core::{Button, Input, Point};

    use super::HostInputWorker;

    #[test]
    fn coalesces_move_bursts_while_preserving_button_ordering() {
        let received = Arc::new(Mutex::new(Vec::<Input>::new()));
        let rec_clone = Arc::clone(&received);
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let gate_clone = Arc::clone(&gate);

        let mut worker = HostInputWorker::spawn(move |input| {
            // Block on first event so the producer can enqueue a burst deterministically.
            let (lock, cv) = &*gate_clone;
            let mut open = lock.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            rec_clone.lock().unwrap().push(input);
        })
        .expect("spawn input worker");

        // Enqueue 5 moves -> button down -> 5 more moves -> button up.
        for i in 1..=5u16 {
            worker.enqueue(Input::Move(Point { x: i * 10, y: 100 }));
        }
        worker.enqueue(Input::Button {
            at: Point { x: 50, y: 100 },
            button: Button::Left,
            down: true,
        });
        for i in 6..=10u16 {
            worker.enqueue(Input::Move(Point { x: i * 10, y: 200 }));
        }
        worker.enqueue(Input::Button {
            at: Point { x: 100, y: 200 },
            button: Button::Left,
            down: false,
        });

        // Release worker gate and join cleanly.
        {
            let (lock, cv) = &*gate;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        worker.shutdown();

        let events = received.lock().unwrap().clone();
        // Moves 1..=4 must coalesce into Move(50,100) before Button down;
        // Moves 6..=9 must coalesce into Move(100,200) before Button up.
        assert!(
            events.len() <= 5,
            "expected move bursts to coalesce, got {:?}",
            events
        );
        let down_idx = events
            .iter()
            .position(|e| matches!(e, Input::Button { down: true, .. }))
            .expect("button down present");
        let up_idx = events
            .iter()
            .position(|e| matches!(e, Input::Button { down: false, .. }))
            .expect("button up present");
        assert!(down_idx < up_idx);
        assert_eq!(events[down_idx - 1], Input::Move(Point { x: 50, y: 100 }));
        assert_eq!(events[up_idx - 1], Input::Move(Point { x: 100, y: 200 }));
    }
}
