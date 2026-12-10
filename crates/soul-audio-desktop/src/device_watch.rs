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

// No native listener yet on any platform. On Linux the sound server migrates
// streams below cpal, so the poll fallback plus the reactive SinkError::Closed
// path (Plan B) carry recovery; this no-op is the placeholder for that target.
// On Windows and macOS this is a temporary stand-in: A6 and A7 add the real
// WASAPI and CoreAudio listeners here and narrow this no-op to non-Windows,
// non-macOS targets.
struct PlatformWatcher;

impl PlatformWatcher {
    fn start(_tx: Sender<DeviceEvent>) -> Self {
        PlatformWatcher
    }
    fn stop(self) {}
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
