//! Cross-platform output-device change detection. Platform listeners only POST
//! events to an mpsc channel; all recovery work happens on the consumer side.

use std::sync::mpsc::Sender;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceEvent {
    /// The system default output device changed (follow-default should re-point).
    DefaultOutputChanged,
    /// The device we are currently using was invalidated or lost (rebuild).
    CurrentDeviceInvalidated,
}

pub struct DeviceWatcher {
    inner: PlatformWatcher,
}

impl DeviceWatcher {
    pub fn spawn() -> (DeviceWatcher, std::sync::mpsc::Receiver<DeviceEvent>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let inner = PlatformWatcher::start(tx);
        (DeviceWatcher { inner }, rx)
    }
    pub fn stop(self) {
        self.inner.stop();
    }
}

#[cfg(any(test, feature = "test-util"))]
pub fn test_emitter(tx: Sender<DeviceEvent>) -> FakeEmitter {
    FakeEmitter { tx }
}

#[cfg(any(test, feature = "test-util"))]
pub struct FakeEmitter {
    tx: Sender<DeviceEvent>,
}

#[cfg(any(test, feature = "test-util"))]
impl FakeEmitter {
    pub fn emit(&self, e: DeviceEvent) {
        let _ = self.tx.send(e);
    }
}

// No native listener yet on Linux: the sound server migrates streams below
// cpal, so the poll fallback plus the reactive SinkError::Closed path (Plan B)
// carry recovery there. This is also the stand-in for macOS until A7 lands the
// CoreAudio listener; narrow this further only one platform at a time to avoid
// a duplicate-definition error against a freshly added real listener.
//
// Holds the Sender (rather than dropping it) so the Receiver returned by
// DeviceWatcher::spawn() stays open-but-silent on these targets instead of
// disconnecting the moment the watcher starts.
#[cfg(not(windows))]
struct PlatformWatcher {
    #[allow(dead_code)]
    tx: Sender<DeviceEvent>,
}

#[cfg(not(windows))]
impl PlatformWatcher {
    fn start(tx: Sender<DeviceEvent>) -> Self {
        PlatformWatcher { tx }
    }
    fn stop(self) {}
}

// Windows: a real IMMNotificationClient listener registered on a dedicated,
// owned COM thread, built entirely on `wasapi`'s safe wrapper (DeviceEnumerator
// + DeviceEventCallbacks + DeviceEventRegistration). This crate is
// `forbid(unsafe_code)`, so a hand-rolled `#[implement(IMMNotificationClient)]`
// sink calling raw windows-rs COM functions cannot live here; `wasapi` already
// carries that unsafe internally (see its src/events.rs NotificationClient)
// behind a safe public API, the same reason `coreaudio-exclusive` leans on
// coreaudio-rs's `macos_helpers` and `alsa-exclusive` leans on `alsa`'s safe
// wrappers elsewhere in this crate's Cargo.toml. Threading rules still apply
// regardless of which crate issues the actual COM calls: never initialize COM
// on a thread this module does not own (that poisons a borrowed or
// thread-pool thread to STA, turning every later caller on it into
// RPC_E_CHANGED_MODE process-wide -- cpal#1402), and never let the enumerator
// or registration cross to another thread (an STA-bound COM pointer used from
// another thread dangles once the owning thread exits -- cpal#1302). See
// .superpowers/sdd/research-wasapi-listener.md for the full trap list this
// still avoids, modulo the unsafe-wrapper swap.

#[cfg(windows)]
enum SetupOutcome {
    Ready,
    Failed,
}

// Owns the dedicated thread that initializes COM, registers the listener,
// parks until told to stop, then drops the registration (synchronous
// unregister) and uninitializes COM.
#[cfg(windows)]
struct WatchHandle {
    shutdown_tx: Sender<()>,
    join: Option<std::thread::JoinHandle<()>>,
}

#[cfg(windows)]
impl WatchHandle {
    fn register(tx: Sender<DeviceEvent>) -> Option<Self> {
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel::<()>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<SetupOutcome>();
        let join = std::thread::Builder::new()
            .name("soul-audio-device-watch".to_string())
            .spawn(move || run(tx, shutdown_rx, ready_tx))
            .ok()?;
        match ready_rx.recv() {
            Ok(SetupOutcome::Ready) => Some(WatchHandle {
                shutdown_tx,
                join: Some(join),
            }),
            // Setup failed inside `run`, or `run` panicked before reporting
            // readiness; either way the thread is already exiting (or exited)
            // on its own. Join it so we never leak it, then report no watcher.
            _ => {
                let _ = join.join();
                None
            }
        }
    }

    fn stop(mut self) {
        // Dropping the registration (inside `run`, once woken) unregisters
        // synchronously and waits for any in-flight callback; our callbacks
        // are non-reentrant and never block, so this cannot deadlock. Joining
        // here makes our own stop() synchronous too.
        let _ = self.shutdown_tx.send(());
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

// Runs entirely on the dedicated thread: initialize COM, register, park,
// then (inside setup_and_park) unregister before returning here to
// uninitialize COM. This thread is freshly spawned solely for this function
// and touches COM nowhere else, so initialize/uninitialize pair up on it
// exactly once; unlike a borrowed or thread-pool thread, it cannot already be
// in a different apartment mode, so there is no RPC_E_CHANGED_MODE case to
// tolerate here (contrast the render thread this crate's wasapi_exclusive
// module also owns, which uses the same initialize_mta()-and-never-uninit
// pattern for a shorter-lived, one-shot stream thread).
#[cfg(windows)]
fn run(
    tx: Sender<DeviceEvent>,
    shutdown_rx: std::sync::mpsc::Receiver<()>,
    ready_tx: Sender<SetupOutcome>,
) {
    if wasapi::initialize_mta().is_err() {
        let _ = ready_tx.send(SetupOutcome::Failed);
        return;
    }

    setup_and_park(tx, shutdown_rx, ready_tx);

    wasapi::deinitialize();
}

#[cfg(windows)]
fn setup_and_park(
    tx: Sender<DeviceEvent>,
    shutdown_rx: std::sync::mpsc::Receiver<()>,
    ready_tx: Sender<SetupOutcome>,
) {
    let enumerator = match wasapi::DeviceEnumerator::new() {
        Ok(enumerator) => enumerator,
        Err(_) => {
            let _ = ready_tx.send(SetupOutcome::Failed);
            return;
        }
    };

    let mut callbacks = wasapi::DeviceEventCallbacks::new();
    {
        let tx = tx.clone();
        // Fires once per role (console / communications / multimedia), so up
        // to 3x per physical switch; keep only the console role for the
        // default output device so one switch produces one event.
        callbacks.set_default_device_callback(move |direction, role, _device_id| {
            if direction == wasapi::Direction::Render && role == wasapi::Role::Console {
                let _ = tx.send(DeviceEvent::DefaultOutputChanged);
            }
        });
    }
    {
        let tx = tx.clone();
        // Disabled / NotPresent / Unplugged all mean "this endpoint is gone";
        // post unconditionally for now, the consumer side debounces/validates
        // against the device it actually cares about.
        callbacks.set_device_state_callback(move |_device_id, state| {
            use wasapi::DeviceState::{Disabled, NotPresent, Unplugged};
            if matches!(state, Disabled | NotPresent | Unplugged) {
                let _ = tx.send(DeviceEvent::CurrentDeviceInvalidated);
            }
        });
    }
    callbacks.set_device_removed_callback(move |_device_id| {
        let _ = tx.send(DeviceEvent::CurrentDeviceInvalidated);
    });

    // The callbacks above are invoked from a thread owned by the Windows
    // audio system (MMDevAPI), not this one. They only send and return,
    // never calling back into the enumerator or blocking (MSDN's
    // IMMNotificationClient deadlock rule), which is what makes that safe.
    let registration = match enumerator.register_notification_callback(callbacks) {
        Ok(registration) => registration,
        Err(_) => {
            let _ = ready_tx.send(SetupOutcome::Failed);
            return;
        }
    };

    let _ = ready_tx.send(SetupOutcome::Ready);

    // Park. No message pump needed: MMDevAPI delivers callbacks on its own
    // internal thread, not this one. Wakes on an explicit stop() (the normal
    // case) or if the shutdown sender is ever dropped without one (e.g. this
    // WatchHandle dropped without calling stop(), which still disconnects
    // the channel and lets this thread clean up on its own).
    let _ = shutdown_rx.recv();

    // Dropping `registration` unregisters synchronously here, before this
    // function returns and `run` calls wasapi::deinitialize(): it waits for
    // any callback already in flight, and our callbacks never call back into
    // COM or block, so this cannot deadlock against them.
    drop(registration);
    drop(enumerator);
}

#[cfg(windows)]
struct PlatformWatcher {
    // Owns the registration; unregistered (synchronously) on stop().
    // Registered and dropped on the dedicated thread WatchHandle keeps alive
    // for the watcher's lifetime.
    handle: Option<WatchHandle>,
}

#[cfg(windows)]
impl PlatformWatcher {
    fn start(tx: Sender<DeviceEvent>) -> Self {
        PlatformWatcher {
            handle: WatchHandle::register(tx),
        }
    }
    fn stop(self) {
        if let Some(handle) = self.handle {
            handle.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn events_arrive_on_the_channel_in_order() {
        let (tx, rx) = std::sync::mpsc::channel();
        let emitter = test_emitter(tx);
        emitter.emit(DeviceEvent::DefaultOutputChanged);
        emitter.emit(DeviceEvent::CurrentDeviceInvalidated);
        assert_eq!(rx.recv().unwrap(), DeviceEvent::DefaultOutputChanged);
        assert_eq!(rx.recv().unwrap(), DeviceEvent::CurrentDeviceInvalidated);
    }
}
