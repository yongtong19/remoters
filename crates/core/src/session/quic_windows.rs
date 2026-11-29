use std::{
    ffi::c_void,
    future::{Future, poll_fn},
    io,
    net::UdpSocket,
    pin::Pin,
    ptr::{null, null_mut},
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
    time::{Duration, Instant},
};

use quinn::{AsyncTimer, AsyncUdpSocket, Runtime, TokioRuntime};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
    System::Threading::{
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CloseThreadpoolWait, CreateEventW,
        CreateThreadpoolWait, CreateWaitableTimerExW, INFINITE, PTP_CALLBACK_INSTANCE, PTP_WAIT,
        SYNCHRONIZATION_SYNCHRONIZE, SetEvent, SetThreadpoolWait, SetWaitableTimer,
        TIMER_MODIFY_STATE, WaitForMultipleObjects, WaitForSingleObject,
        WaitForThreadpoolWaitCallbacks,
    },
};

fn duration_to_relative_100ns_ticks(duration: Duration) -> i64 {
    let ticks = duration.as_nanos().div_ceil(100).clamp(1, i64::MAX as u128) as i64;
    -ticks
}

fn create_waitable_timer(high_resolution: bool) -> HANDLE {
    let flags = if high_resolution {
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION
    } else {
        0
    };
    unsafe {
        CreateWaitableTimerExW(
            null(),
            null(),
            flags,
            TIMER_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE,
        )
    }
}

/// Quinn's send pacing needs a finer wakeup than the default Windows sleep.
#[derive(Debug)]
pub(super) struct WindowsRuntime;

impl Runtime for WindowsRuntime {
    fn new_timer(&self, deadline: Instant) -> Pin<Box<dyn AsyncTimer>> {
        match HighResolutionTimer::new(deadline) {
            Some(timer) => Box::pin(timer),
            None => TokioRuntime.new_timer(deadline),
        }
    }

    fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send>>) {
        TokioRuntime.spawn(future);
    }

    fn wrap_udp_socket(&self, socket: UdpSocket) -> io::Result<Arc<dyn AsyncUdpSocket>> {
        TokioRuntime.wrap_udp_socket(socket)
    }
}

#[derive(Debug, Default)]
struct Signal {
    fired: bool,
    waker: Option<Waker>,
}

#[derive(Debug)]
struct Wait {
    timer: HANDLE,
    registration: PTP_WAIT,
    signal: Box<Mutex<Signal>>,
}

// The timer handle and registration can be used across threads. The Rust
// owner serializes all Win32 calls. The callback only accesses the mutex.
unsafe impl Send for Wait {}

impl Wait {
    fn new() -> Option<Self> {
        let timer = create_waitable_timer(true);
        if timer.is_null() {
            return None;
        }
        let mut signal = Box::<Mutex<Signal>>::default();
        let registration = unsafe {
            CreateThreadpoolWait(
                Some(fired),
                std::ptr::from_mut(signal.as_mut()).cast(),
                null(),
            )
        };
        if registration == 0 {
            unsafe { CloseHandle(timer) };
            return None;
        }
        Some(Self {
            timer,
            registration,
            signal,
        })
    }

    fn arm(&self, deadline: Instant) -> bool {
        let due_time =
            duration_to_relative_100ns_ticks(deadline.saturating_duration_since(Instant::now()));
        unsafe {
            SetThreadpoolWait(self.registration, null_mut(), null());
            // A negative due time is relative and measured in 100 ns units.
            if SetWaitableTimer(self.timer, &due_time, 0, None, null(), 0) == 0 {
                return false;
            }
            SetThreadpoolWait(self.registration, self.timer, null());
        }
        true
    }
}

impl Drop for Wait {
    fn drop(&mut self) {
        unsafe {
            SetThreadpoolWait(self.registration, null_mut(), null());
            WaitForThreadpoolWaitCallbacks(self.registration, 1);
            CloseThreadpoolWait(self.registration);
            CloseHandle(self.timer);
        }
    }
}

unsafe extern "system" fn fired(
    _: PTP_CALLBACK_INSTANCE,
    context: *mut c_void,
    _: PTP_WAIT,
    _: u32,
) {
    // The owner waits for callbacks before releasing this allocation.
    let signal = unsafe { &*context.cast::<Mutex<Signal>>() };
    let waker = {
        let mut signal = signal.lock().unwrap();
        signal.fired = true;
        signal.waker.take()
    };
    if let Some(waker) = waker {
        waker.wake();
    }
}

#[derive(Debug)]
enum TimerBackend {
    Native { wait: Wait, armed: bool },
    Tokio(Pin<Box<dyn AsyncTimer>>),
}

#[derive(Debug)]
struct HighResolutionTimer {
    deadline: Instant,
    backend: TimerBackend,
}

impl HighResolutionTimer {
    fn new(deadline: Instant) -> Option<Self> {
        Some(Self {
            deadline,
            backend: TimerBackend::Native {
                wait: Wait::new()?,
                armed: false,
            },
        })
    }
}

impl AsyncTimer for HighResolutionTimer {
    fn reset(mut self: Pin<&mut Self>, deadline: Instant) {
        self.deadline = deadline;
        match &mut self.backend {
            TimerBackend::Native { armed, .. } => *armed = false,
            TimerBackend::Tokio(timer) => timer.as_mut().reset(deadline),
        }
    }

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let deadline = self.deadline;
        if deadline <= Instant::now() {
            return Poll::Ready(());
        }
        if let TimerBackend::Native { wait, armed } = &mut self.backend {
            {
                let mut signal = wait.signal.lock().unwrap();
                if !signal
                    .waker
                    .as_ref()
                    .is_some_and(|old| old.will_wake(cx.waker()))
                {
                    signal.waker = Some(cx.waker().clone());
                }
                if *armed && !signal.fired {
                    return Poll::Pending;
                }
                signal.fired = false;
            }
            if wait.arm(deadline) {
                *armed = true;
                return Poll::Pending;
            }
            self.backend = TimerBackend::Tokio(TokioRuntime.new_timer(deadline));
        }
        let TimerBackend::Tokio(timer) = &mut self.backend else {
            unreachable!()
        };
        timer.as_mut().poll(cx)
    }
}

/// Reusable high-resolution timer for application-layer packet pacing on Windows,
/// falling back to Tokio's timer if high-resolution waitable timers are unavailable.
#[derive(Debug)]
pub(super) struct PacingTimer {
    inner: Option<Pin<Box<HighResolutionTimer>>>,
}

impl PacingTimer {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            inner: HighResolutionTimer::new(now).map(Box::pin),
        }
    }

    pub(super) async fn sleep_until(
        &mut self,
        deadline: Instant,
        tokio_deadline: tokio::time::Instant,
    ) {
        if let Some(timer) = self.inner.as_mut() {
            timer.as_mut().reset(deadline);
            poll_fn(|cx| timer.as_mut().poll(cx)).await;
        } else {
            tokio::time::sleep_until(tokio_deadline).await;
        }
    }
}

/// Manual-reset Win32 event shared with the dedicated UDP pacer thread so shutdown can
/// interrupt a pacing sleep immediately without using the shard-arrival condvar.
#[derive(Debug)]
pub(crate) struct WindowsShutdownEvent {
    handle: HANDLE,
}

// Win32 event HANDLE is safe to signal via SetEvent from the host thread while the
// pacer thread waits on it; CloseHandle runs only in Drop after the pacer thread joins.
unsafe impl Send for WindowsShutdownEvent {}
unsafe impl Sync for WindowsShutdownEvent {}

impl WindowsShutdownEvent {
    pub(crate) fn new() -> Option<Self> {
        let handle = unsafe { CreateEventW(null(), 1, 0, null()) };
        (!handle.is_null()).then_some(Self { handle })
    }

    pub(crate) fn signal(&self) {
        unsafe {
            let _ = SetEvent(self.handle);
        }
    }

    fn raw_handle(&self) -> HANDLE {
        self.handle
    }
}

impl Drop for WindowsShutdownEvent {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TimerWaitOutcome {
    Elapsed,
    Shutdown,
    FallbackRequired,
}

/// Synchronous high-resolution waitable timer owned by the dedicated OS UDP pacer thread,
/// falling back to a standard waitable timer (and signaling `FallbackRequired` if Win32
/// timer APIs fail) so `sleep_pacing_until` avoids coarse millisecond sleep quantization.
#[derive(Debug)]
pub(crate) struct BlockingPacerTimer {
    timer: Option<HANDLE>,
    #[cfg_attr(not(test), allow(dead_code))]
    high_resolution: bool,
}

// Owned exclusively by a single thread; Win32 timer HANDLE is safe to transfer at spawn.
unsafe impl Send for BlockingPacerTimer {}

impl BlockingPacerTimer {
    pub(crate) fn new() -> Self {
        let high_res = create_waitable_timer(true);
        if !high_res.is_null() {
            return Self {
                timer: Some(high_res),
                high_resolution: true,
            };
        }
        let standard = create_waitable_timer(false);
        if !standard.is_null() {
            return Self {
                timer: Some(standard),
                high_resolution: false,
            };
        }
        Self {
            timer: None,
            high_resolution: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn is_high_resolution(&self) -> bool {
        self.high_resolution
    }

    #[cfg(test)]
    pub(crate) fn has_handle(&self) -> bool {
        self.timer.is_some()
    }

    pub(crate) fn wait_for(
        &self,
        duration: Duration,
        shutdown: Option<&WindowsShutdownEvent>,
    ) -> TimerWaitOutcome {
        let Some(timer) = self.timer else {
            return TimerWaitOutcome::FallbackRequired;
        };
        let due_time = duration_to_relative_100ns_ticks(duration);
        unsafe {
            if SetWaitableTimer(timer, &due_time, 0, None, null(), 0) == 0 {
                return TimerWaitOutcome::FallbackRequired;
            }
            if let Some(event) = shutdown {
                let handles = [timer, event.raw_handle()];
                let wait_res = WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE);
                if wait_res == WAIT_OBJECT_0 {
                    TimerWaitOutcome::Elapsed
                } else if wait_res == WAIT_OBJECT_0 + 1 {
                    TimerWaitOutcome::Shutdown
                } else {
                    TimerWaitOutcome::FallbackRequired
                }
            } else if WaitForSingleObject(timer, INFINITE) == WAIT_OBJECT_0 {
                TimerWaitOutcome::Elapsed
            } else {
                TimerWaitOutcome::FallbackRequired
            }
        }
    }
}

impl Drop for BlockingPacerTimer {
    fn drop(&mut self) {
        if let Some(timer) = self.timer.take() {
            unsafe {
                CloseHandle(timer);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn timer_wakes_after_being_moved_to_an_earlier_deadline() {
        let now = Instant::now();
        let Some(timer) = HighResolutionTimer::new(now + Duration::from_secs(5)) else {
            return;
        };
        let mut timer = Box::pin(timer);
        poll_fn(|cx| {
            assert!(timer.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;

        for delay in [Duration::from_millis(5), Duration::from_millis(3)] {
            let deadline = Instant::now() + delay;
            timer.as_mut().reset(deadline);
            tokio::time::timeout(
                Duration::from_secs(1),
                poll_fn(|cx| timer.as_mut().poll(cx)),
            )
            .await
            .expect("The Windows timer did not wake the connection task.");
            assert!(Instant::now() >= deadline);
        }
    }

    #[tokio::test]
    async fn pacing_timer_wakes_for_consecutive_short_deadlines() {
        let mut timer = PacingTimer::new(Instant::now());
        for delay in [Duration::from_millis(2), Duration::from_millis(3)] {
            let deadline = Instant::now() + delay;
            let tokio_deadline = tokio::time::Instant::now() + delay;
            tokio::time::timeout(
                Duration::from_secs(1),
                timer.sleep_until(deadline, tokio_deadline),
            )
            .await
            .expect("The Windows pacing timer did not wake.");
            assert!(Instant::now() >= deadline);
        }
    }

    #[test]
    fn blocking_pacer_timer_sleeps_accurately_and_wakes_on_shutdown() {
        let timer = BlockingPacerTimer::new();
        assert!(
            timer.has_handle(),
            "expected valid Win32 waitable timer handle"
        );
        let shutdown = WindowsShutdownEvent::new().expect("CreateEventW shutdown handle");

        let start = Instant::now();
        let outcome = timer.wait_for(Duration::from_millis(3), Some(&shutdown));
        let elapsed = start.elapsed();
        assert_eq!(outcome, TimerWaitOutcome::Elapsed);
        assert!(
            elapsed >= Duration::from_millis(2) && elapsed < Duration::from_millis(20),
            "expected ~3ms high-res timer wakeup, got {elapsed:?} (high_res={})",
            timer.is_high_resolution()
        );

        // Shutdown event must interrupt a long pacing sleep immediately.
        let shutdown_ref = Arc::new(shutdown);
        let signaler = Arc::clone(&shutdown_ref);
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            signaler.signal();
        });
        let cancel_start = Instant::now();
        let cancel_outcome = timer.wait_for(Duration::from_secs(5), Some(&shutdown_ref));
        let cancel_elapsed = cancel_start.elapsed();
        handle.join().unwrap();
        assert_eq!(cancel_outcome, TimerWaitOutcome::Shutdown);
        assert!(
            cancel_elapsed < Duration::from_millis(200),
            "shutdown signal should wake blocking timer promptly, took {cancel_elapsed:?}"
        );

        // Missing handle cleanly requests condvar fallback.
        let no_handle = BlockingPacerTimer {
            timer: None,
            high_resolution: false,
        };
        assert_eq!(
            no_handle.wait_for(Duration::from_millis(2), None),
            TimerWaitOutcome::FallbackRequired
        );
    }
}
