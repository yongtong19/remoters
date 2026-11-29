use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use tokio::sync::Notify;

use crate::{Input, Point};

/// Soft cap for high-rate gamepad updates so a noisy controller never starves
/// reliable clicks, keys, or scrolls.
pub(crate) const HOST_INPUT_GAMEPAD_SOFT_LIMIT: usize = 64;
/// Soft cap for non-input control updates (e.g. bitrate, clipboard) so they cannot
/// exhaust queue capacity ahead of reliable pointer/key events.
pub(crate) const HOST_INPUT_CONTROL_SOFT_LIMIT: usize = 256;
/// Hard safety cap preventing unbounded memory growth if a host stops draining input.
pub(crate) const HOST_INPUT_HARD_CAPACITY: usize = 1024;

pub(crate) trait CoalesceInputItem: Sized {
    fn as_move_point(&self) -> Option<Point>;
    fn from_move_point(at: Point) -> Self;
    fn is_gamepad(&self) -> bool;
    fn is_reliable_input(&self) -> bool;
    fn flushes_pending_move(&self) -> bool;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HostControlInput {
    Remote(Input),
    Bitrate(Option<u16>),
}

impl CoalesceInputItem for HostControlInput {
    fn as_move_point(&self) -> Option<Point> {
        match self {
            Self::Remote(Input::Move(at)) => Some(*at),
            _ => None,
        }
    }

    fn from_move_point(at: Point) -> Self {
        Self::Remote(Input::Move(at))
    }

    fn is_gamepad(&self) -> bool {
        matches!(self, Self::Remote(Input::Gamepad(_)))
    }

    fn is_reliable_input(&self) -> bool {
        matches!(
            self,
            Self::Remote(
                Input::Button { .. } | Input::Key { .. } | Input::Scroll { .. } | Input::Release
            )
        )
    }

    fn flushes_pending_move(&self) -> bool {
        matches!(self, Self::Remote(event) if !matches!(event, Input::Move(_)))
    }
}

/// Bounded queue buffer that collapses consecutive `Input::Move` events into a single
/// latest-position slot while preserving exact ordering around clicks, keys, scrolls,
/// releases, and gamepad state.
#[derive(Debug)]
pub(crate) struct MoveCoalescingBuffer<T> {
    queue: VecDeque<T>,
    pending_move: Option<Point>,
    closed: bool,
}

impl<T> Default for MoveCoalescingBuffer<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> MoveCoalescingBuffer<T> {
    pub(crate) fn new() -> Self {
        Self {
            queue: VecDeque::with_capacity(32),
            pending_move: None,
            closed: false,
        }
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed
    }

    pub(crate) fn close(&mut self) {
        self.closed = true;
    }

    #[cfg(test)]
    pub(crate) fn queue_len(&self) -> usize {
        self.queue.len()
    }

    #[cfg(test)]
    pub(crate) fn has_pending_move(&self) -> bool {
        self.pending_move.is_some()
    }
}

impl<T: CoalesceInputItem> MoveCoalescingBuffer<T> {
    /// Enqueues `item`, collapsing consecutive `Input::Move` items into `pending_move`
    /// and flushing any pending move ahead of non-move input events.
    ///
    /// Returns `false` if the buffer is already closed.
    pub(crate) fn push(&mut self, item: T) -> bool {
        if self.closed {
            return false;
        }
        if let Some(at) = item.as_move_point() {
            self.pending_move = Some(at);
            return true;
        }
        if item.is_gamepad() {
            if self.queue.len() >= HOST_INPUT_GAMEPAD_SOFT_LIMIT {
                return true;
            }
        } else if !item.is_reliable_input() {
            if self.queue.len() >= HOST_INPUT_CONTROL_SOFT_LIMIT {
                return true;
            }
        } else if self.queue.len() >= HOST_INPUT_HARD_CAPACITY {
            return true;
        }

        if item.flushes_pending_move()
            && let Some(at) = self.pending_move.take()
        {
            self.queue.push_back(T::from_move_point(at));
        }
        self.queue.push_back(item);
        true
    }

    /// Pops the next item in order, draining queued reliable/ordered events before the
    /// latest coalesced move.
    pub(crate) fn pop(&mut self) -> Option<T> {
        if let Some(item) = self.queue.pop_front() {
            return Some(item);
        }
        self.pending_move.take().map(T::from_move_point)
    }
}

struct SharedInputQueue<T> {
    inner: Mutex<MoveCoalescingBuffer<T>>,
    notify: Notify,
    senders: AtomicUsize,
}

pub(crate) struct HostInputSender<T: CoalesceInputItem> {
    shared: Arc<SharedInputQueue<T>>,
}

pub(crate) struct CoalescingInputReceiver<T: CoalesceInputItem> {
    shared: Arc<SharedInputQueue<T>>,
}

pub(crate) fn host_input_channel<T: CoalesceInputItem>()
-> (HostInputSender<T>, CoalescingInputReceiver<T>) {
    let shared = Arc::new(SharedInputQueue {
        inner: Mutex::new(MoveCoalescingBuffer::new()),
        notify: Notify::new(),
        senders: AtomicUsize::new(1),
    });
    (
        HostInputSender {
            shared: shared.clone(),
        },
        CoalescingInputReceiver { shared },
    )
}

impl<T: CoalesceInputItem> Clone for HostInputSender<T> {
    fn clone(&self) -> Self {
        self.shared.senders.fetch_add(1, Ordering::Relaxed);
        Self {
            shared: self.shared.clone(),
        }
    }
}

impl<T: CoalesceInputItem> Drop for HostInputSender<T> {
    fn drop(&mut self) {
        if self.shared.senders.fetch_sub(1, Ordering::AcqRel) == 1 {
            let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.close();
            drop(inner);
            self.shared.notify.notify_waiters();
        }
    }
}

impl<T: CoalesceInputItem> Drop for CoalescingInputReceiver<T> {
    fn drop(&mut self) {
        let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.close();
        drop(inner);
        self.shared.notify.notify_waiters();
    }
}

impl<T: CoalesceInputItem> HostInputSender<T> {
    pub(crate) fn send(&self, item: T) -> bool {
        let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !inner.push(item) {
            return false;
        }
        drop(inner);
        self.shared.notify.notify_one();
        true
    }
}

impl<T: CoalesceInputItem> CoalescingInputReceiver<T> {
    /// Cancel-safe async receive of the next coalesced input event.
    pub(crate) async fn recv(&mut self) -> Option<T> {
        loop {
            let notified = self.shared.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(item) = inner.pop() {
                    return Some(item);
                }
                if inner.is_closed() {
                    return None;
                }
            }
            notified.await;
        }
    }

    #[cfg(test)]
    pub(crate) fn snapshot_counts(&self) -> (usize, bool) {
        let inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        (inner.queue_len(), inner.has_pending_move())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Button, GamepadState};
    use std::time::Duration;
    use tokio::time::timeout;

    fn pt(x: u16, y: u16) -> Point {
        Point { x, y }
    }

    #[tokio::test]
    async fn coalesces_move_bursts_while_preserving_ordered_input() {
        let (tx, mut rx) = host_input_channel::<HostControlInput>();

        // 1. Burst of 100 moves collapses into the single latest pending_move slot.
        for i in 0..100u16 {
            assert!(tx.send(HostControlInput::Remote(Input::Move(pt(i, i + 1)))));
        }
        assert_eq!(rx.snapshot_counts(), (0, true));

        // 2. A click flushes the latest move (99, 100) ahead of Button down, then another burst
        //    coalesces before Key, Scroll, Release, and Gamepad.
        let click_down = Input::Button {
            at: pt(99, 100),
            button: Button::Left,
            down: true,
        };
        assert!(tx.send(HostControlInput::Remote(click_down)));
        assert!(tx.send(HostControlInput::Remote(Input::Move(pt(110, 110)))));
        assert!(tx.send(HostControlInput::Remote(Input::Move(pt(120, 120)))));
        let key_down = Input::Key {
            code: 65,
            down: true,
        };
        assert!(tx.send(HostControlInput::Remote(key_down)));
        let scroll = Input::Scroll {
            at: pt(120, 120),
            vertical: 120,
            horizontal: 0,
        };
        assert!(tx.send(HostControlInput::Remote(scroll)));
        let gamepad = Input::Gamepad(GamepadState {
            slot: 0,
            connected: true,
            buttons: 1,
            ..GamepadState::default()
        });
        assert!(tx.send(HostControlInput::Remote(gamepad)));
        assert!(tx.send(HostControlInput::Remote(Input::Move(pt(130, 130)))));
        assert!(tx.send(HostControlInput::Remote(Input::Release)));

        // Trailing move burst stays in pending_move until drained.
        for i in 200..250u16 {
            assert!(tx.send(HostControlInput::Remote(Input::Move(pt(i, i)))));
        }

        let mut received = Vec::new();
        for _ in 0..9 {
            let item = timeout(Duration::from_secs(1), rx.recv())
                .await
                .unwrap()
                .unwrap();
            received.push(item);
        }

        assert_eq!(
            received,
            vec![
                HostControlInput::Remote(Input::Move(pt(99, 100))),
                HostControlInput::Remote(click_down),
                HostControlInput::Remote(Input::Move(pt(120, 120))),
                HostControlInput::Remote(key_down),
                HostControlInput::Remote(scroll),
                HostControlInput::Remote(gamepad),
                HostControlInput::Remote(Input::Move(pt(130, 130))),
                HostControlInput::Remote(Input::Release),
                HostControlInput::Remote(Input::Move(pt(249, 249))),
            ]
        );
        assert_eq!(rx.snapshot_counts(), (0, false));

        // 3. Bitrate control updates do not drop or reorder moves; trailing move drains on close.
        assert!(tx.send(HostControlInput::Remote(Input::Move(pt(300, 300)))));
        assert!(tx.send(HostControlInput::Bitrate(Some(80))));
        assert!(tx.send(HostControlInput::Remote(Input::Move(pt(310, 310)))));
        drop(tx);

        assert_eq!(rx.recv().await, Some(HostControlInput::Bitrate(Some(80))));
        assert_eq!(
            rx.recv().await,
            Some(HostControlInput::Remote(Input::Move(pt(310, 310))))
        );
        assert_eq!(rx.recv().await, None);
    }

    #[tokio::test]
    async fn gamepad_flood_cannot_starve_clicks_or_keys_and_recv_is_cancel_safe() {
        let (tx, mut rx) = host_input_channel::<HostControlInput>();

        // Cancel a pending recv() inside select! before sending reliable input.
        {
            let ready = std::future::ready(());
            tokio::select! {
                _ = ready => {}
                _ = rx.recv() => panic!("no item sent yet"),
            }
        }

        for i in 0..(HOST_INPUT_GAMEPAD_SOFT_LIMIT + 32) {
            assert!(
                tx.send(HostControlInput::Remote(Input::Gamepad(GamepadState {
                    slot: 0,
                    connected: true,
                    buttons: i as u16,
                    ..GamepadState::default()
                })))
            );
        }
        let click = Input::Button {
            at: pt(42, 84),
            button: Button::Right,
            down: true,
        };
        let key = Input::Key {
            code: 13,
            down: false,
        };
        assert!(tx.send(HostControlInput::Remote(Input::Move(pt(42, 84)))));
        assert!(tx.send(HostControlInput::Remote(click)));
        assert!(tx.send(HostControlInput::Remote(key)));
        drop(tx);

        let mut drained = Vec::new();
        while let Some(item) = rx.recv().await {
            drained.push(item);
        }
        assert!(drained.contains(&HostControlInput::Remote(click)));
        assert!(drained.contains(&HostControlInput::Remote(key)));
        let move_pos = drained
            .iter()
            .position(|item| *item == HostControlInput::Remote(Input::Move(pt(42, 84))))
            .expect("move before click");
        let click_pos = drained
            .iter()
            .position(|item| *item == HostControlInput::Remote(click))
            .expect("click");
        let key_pos = drained
            .iter()
            .position(|item| *item == HostControlInput::Remote(key))
            .expect("key");
        assert!(move_pos < click_pos && click_pos < key_pos);
    }
}
