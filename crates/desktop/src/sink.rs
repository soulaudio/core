//! Desktop [`Sink`] backed by cpal — the default output device fed through a
//! lock-free SPSC ring.
//!
//! The [`Deck`](soul_audio_core::Deck) pushes interleaved `i32` **canonical
//! 24-bit** PCM (`±2^23`) via [`Sink::write`]; cpal's real-time callback pops
//! from the ring and converts to the device sample format. Because the deck
//! already normalized every track to the same 24-bit scale, the sink is
//! bit-depth-agnostic — it never needs to know the source depth. `write` blocks
//! when the ring is full (backpressure), pacing the pump to the device clock; an
//! empty ring plays silence (a soft underrun).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};
use ringbuf::HeapRb;
use ringbuf::traits::{Observer, Split};
use soul_audio_core::model::SampleFormat as CoreFmt;
use soul_audio_core::{Sink, SinkError, StreamInfo};

use soul_audio_core::convert::{self, CANONICAL_BITS};

pub(crate) use crate::ring::{CpalRing, DISCARD_FADE_MS, Fill, push_blocking};

/// A cpal output stream presented as a [`Sink`] consuming canonical 24-bit PCM.
pub struct CpalSink {
    prod: <HeapRb<i32> as Split>::Prod,
    /// Seek-discard handshake with the real-time callback. [`Sink::discard`]
    /// stores `true` (a request); the callback clears the ring, then stores
    /// `false` (the ack). The producer waits for the ack, so post-seek audio it
    /// writes next is never caught by the clear.
    flush: Arc<AtomicBool>,
    /// Target output volume (`f32::to_bits`, default `1.0`), read and ramped
    /// toward per-sample by the real-time callback so changes are heard
    /// immediately (applied to already-buffered samples as they play) instead of
    /// lagging by the ring's ~200 ms depth.
    volume: Arc<AtomicU32>,
    // Held to keep the stream alive; dropping it stops playback.
    _stream: Stream,
    rate: u32,
    channels: u16,
    /// The device's real output sample format (what the OS shared mixer accepts) —
    /// reported via [`Sink::stream_info`] so the signal path shows the true output
    /// depth, not the canonical-24 the deck feeds in.
    format: CoreFmt,
    /// Liveness of the device this stream opened on (see [`DeviceAlive`]).
    alive: DeviceAlive,
    /// The device identity this stream opened on (`None` = system default),
    /// set in [`new`](Self::new) / [`new_on_device`](Self::new_on_device) /
    /// [`build_on`](Self::build_on) and read back by [`device_name`](Self::device_name).
    /// [`reopen`](Sink::reopen) re-resolves this same identity via
    /// [`resolve_output_device`] so recovery targets the device we were using,
    /// not whatever happens to be default at the time.
    device_name: Option<String>,
}

/// Whether the output device this sink opened on still exists.
///
/// macOS (with `coreaudio-exclusive`, which brings `coreaudio-rs`): a
/// `kAudioDevicePropertyDeviceIsAlive` listener on that device. On Apple silicon the
/// headphone jack, AirPods / Bluetooth and USB DACs are separate CoreAudio devices that
/// **disappear** on unplug — so a write fails with [`SinkError::Closed`] and the player
/// pauses (Apple Music behaviour) instead of the default-output stream silently moving
/// to the laptop speakers. Elsewhere (and as a backstop on macOS) the cpal stream error
/// callback flags loss into `errored` (see [`error_flag`](Self::error_flag)).
struct DeviceAlive {
    #[cfg(all(target_os = "macos", feature = "coreaudio-exclusive"))]
    listener: Option<Box<coreaudio::audio_unit::macos_helpers::AliveListener>>,
    /// Set by the cpal stream error callback (see [`CpalSink::build_on`]) when the stream
    /// faults: the device was invalidated by a sample-rate change, unplugged, or lost. On
    /// Windows/Linux shared mode this is the ONLY device-loss signal; on macOS it backstops
    /// the CoreAudio liveness listener. Once set, [`gone`](Self::gone) stays `true`, so the
    /// blocking producer unwedges with [`SinkError::Closed`] and the pump re-opens the device.
    errored: Arc<AtomicBool>,
}

impl DeviceAlive {
    /// Watch the device cpal names `name` (the system default when `None`).
    #[cfg_attr(
        not(all(target_os = "macos", feature = "coreaudio-exclusive")),
        allow(unused_variables)
    )]
    fn watch(name: Option<&str>) -> Self {
        let errored = Arc::new(AtomicBool::new(false));
        #[cfg(all(target_os = "macos", feature = "coreaudio-exclusive"))]
        {
            use coreaudio::audio_unit::macos_helpers as hal;
            let id = match name {
                Some(n) => hal::get_device_id_from_name(n),
                None => hal::get_default_device_id(false),
            };
            let listener = id.and_then(|id| {
                // Boxed: CoreAudio keeps a pointer to the listener.
                let mut l = Box::new(hal::AliveListener::new(id));
                l.register().ok().map(|_| l)
            });
            Self { listener, errored }
        }
        #[cfg(not(all(target_os = "macos", feature = "coreaudio-exclusive")))]
        {
            Self { errored }
        }
    }

    /// A handle the cpal stream error callback stores `true` into on a stream fault, so a
    /// lost device becomes visible to [`gone`](Self::gone) on every platform.
    fn error_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.errored)
    }

    fn gone(&self) -> bool {
        if self.errored.load(Ordering::Relaxed) {
            return true;
        }
        #[cfg(all(target_os = "macos", feature = "coreaudio-exclusive"))]
        {
            self.listener.as_ref().is_some_and(|l| !l.is_alive())
        }
        #[cfg(not(all(target_os = "macos", feature = "coreaudio-exclusive")))]
        {
            false
        }
    }
}

/// Whether a cpal stream error means the output device is gone and the sink must be
/// rebuilt. DeviceChanged (cpal auto-rerouted, the stream stays live) and Xrun (cpal
/// recovers on its own) are recoverable and must not flag loss; every other kind is
/// treated as device loss so the blocking producer unwedges with SinkError::Closed.
fn device_error_is_fatal(kind: &cpal::ErrorKind) -> bool {
    !matches!(kind, cpal::ErrorKind::DeviceChanged | cpal::ErrorKind::Xrun)
}

impl CpalSink {
    /// Open the default output device. Input is always canonical 24-bit PCM (the
    /// deck normalizes every track to it), so no per-source bit depth is needed.
    pub fn new() -> Result<Self> {
        let device = cpal::default_host()
            .default_output_device()
            .context("no default output device")?;
        Self::build_on(device, None)
    }

    /// Open a specific output device by name (one of [`output_device_names`]).
    /// Errors if no device matches — the caller can fall back to
    /// [`new`](Self::new) for the system default.
    pub fn new_on_device(name: &str) -> Result<Self> {
        // Resolve from the warm device cache first (skips cpal's slow re-enumeration on a
        // device switch). If the cached handle won't open — the device was unplugged since it
        // was listed — fall back to a fresh enumeration so a genuinely-gone device still errors
        // cleanly (and the caller can fall back to the system default).
        if let Some((_, device)) = cached_output_devices(false)
            .into_iter()
            .find(|(n, _)| n == name)
            && let Ok(sink) = Self::build_on(device, Some(name.to_string()))
        {
            return Ok(sink);
        }
        let device = cached_output_devices(true)
            .into_iter()
            .find(|(n, _)| n == name)
            .map(|(_, d)| d)
            .with_context(|| format!("no output device named {name:?}"))?;
        Self::build_on(device, Some(name.to_string()))
    }

    /// Build a sink on an already-selected device. Input is always canonical
    /// 24-bit PCM (the deck normalizes every track to it). `name` is the device
    /// identity to remember (`None` = system default) so a later [`reopen`](Sink::reopen)
    /// can re-resolve the same device via [`resolve_output_device`].
    fn build_on(device: cpal::Device, name: Option<String>) -> Result<Self> {
        let supported = device
            .default_output_config()
            .context("querying default output config")?;
        let sample_format = supported.sample_format();
        // The device's real output format (shared-mode mixer format), reported as the
        // true output depth. The callback only renders F32 / I16 (below).
        let format = match sample_format {
            SampleFormat::F32 => CoreFmt::Float { bits: 32 },
            SampleFormat::I16 => CoreFmt::Int { bits: 16 },
            // Anything else is rejected when the stream is built below; fall back to
            // the canonical depth for the report so this stays total.
            _ => CoreFmt::Int {
                bits: CANONICAL_BITS,
            },
        };
        let config: StreamConfig = supported.config();
        let channels = config.channels;
        let rate = config.sample_rate;

        // ~200 ms of buffering. Deep enough to ride out pump-thread scheduling
        // jitter (the pump decodes well ahead of real-time, including DSD at
        // ~3x), but shallow enough that a volume or pause change is heard
        // promptly instead of after a second of already-queued audio drains.
        // (A seek clears the ring outright via `discard`.)
        const BUFFER_MS: usize = 200;
        let cap = (rate as usize * channels as usize * BUFFER_MS) / 1000;
        let (prod, cons) = HeapRb::<i32>::new(cap).split();
        let mut cons = CpalRing(cons);
        // Watch the device for loss, and hand the cpal error callback a flag to raise when
        // the stream faults (a sample-rate change invalidates it, an unplug, a disconnect):
        // that makes `alive.gone()` true, so the blocking producer returns `Closed` and the
        // pump's device-lost recovery re-opens at the new rate instead of wedging forever.
        let alive = DeviceAlive::watch(name.as_deref());
        let err_flag = alive.error_flag();

        let flush = Arc::new(AtomicBool::new(false));
        let volume = Arc::new(AtomicU32::new(1.0f32.to_bits()));

        // On a seek, `discard` requests a ring clear via `flush`. The callback
        // honors it through `Fill`: ramp the buffered pre-seek audio down to zero
        // over a short fade (killing the splice click), THEN clear the remainder
        // and release the ack (`store(false)`). Ordering matters — the ack's
        // Release publishes the clear to the producer's Acquire-load in `discard`,
        // so the producer only resumes writing (post-seek audio) once the clear
        // has happened.
        let cb_flush = Arc::clone(&flush);
        let cb_volume = Arc::clone(&volume);
        // Fade-out length in interleaved samples: `DISCARD_FADE_MS` at the device
        // rate × channels, rounded. Computed in u64 so no rate/channel pair can
        // overflow the intermediate product.
        let fade_len = ((u64::from(DISCARD_FADE_MS) * u64::from(rate) * u64::from(channels) + 500)
            / 1000) as u32;

        // The callback pops from the ring, applies a smoothed gain (so a volume
        // change is heard on already-buffered samples — instantly, not after the
        // ring drains — without an audible click) plus any seek fade-out, and
        // converts via the unit-tested `convert` functions (silence on underrun).
        // `Fill` holds that per-sample state and is unit-tested device-free.
        let stream = match sample_format {
            SampleFormat::F32 => {
                let mut fill = Fill::new(fade_len);
                device
                    .build_output_stream(
                        config,
                        move |data: &mut [f32], _| {
                            fill.begin(&cb_flush, &mut cons);
                            convert::fill_f32(
                                || {
                                    let target = f32::from_bits(cb_volume.load(Ordering::Relaxed));
                                    fill.next(&mut cons, &cb_flush, target)
                                },
                                data,
                            );
                        },
                        {
                            let err_flag = Arc::clone(&err_flag);
                            move |e: cpal::Error| {
                                // eprintln on a GUI build with detached stderr can panic on
                                // the realtime audio thread and abort the process, so always
                                // log through tracing, never stderr.
                                if device_error_is_fatal(&e.kind()) {
                                    tracing::warn!(error = %e, "output device lost; marking sink closed");
                                    err_flag.store(true, Ordering::Relaxed);
                                } else {
                                    tracing::debug!(error = %e, "recoverable output stream error; ignoring");
                                }
                            }
                        },
                        None,
                    )
                    .context("building f32 output stream")?
            }
            SampleFormat::I16 => {
                let mut fill = Fill::new(fade_len);
                device
                    .build_output_stream(
                        config,
                        move |data: &mut [i16], _| {
                            fill.begin(&cb_flush, &mut cons);
                            convert::fill_i16(
                                || {
                                    let target = f32::from_bits(cb_volume.load(Ordering::Relaxed));
                                    fill.next(&mut cons, &cb_flush, target)
                                },
                                data,
                            );
                        },
                        {
                            let err_flag = Arc::clone(&err_flag);
                            move |e: cpal::Error| {
                                // eprintln on a GUI build with detached stderr can panic on
                                // the realtime audio thread and abort the process, so always
                                // log through tracing, never stderr.
                                if device_error_is_fatal(&e.kind()) {
                                    tracing::warn!(error = %e, "output device lost; marking sink closed");
                                    err_flag.store(true, Ordering::Relaxed);
                                } else {
                                    tracing::debug!(error = %e, "recoverable output stream error; ignoring");
                                }
                            }
                        },
                        None,
                    )
                    .context("building i16 output stream")?
            }
            other => return Err(anyhow!("unsupported device sample format: {other:?}")),
        };
        stream.play().context("starting stream")?;
        Ok(Self {
            prod,
            flush,
            volume,
            _stream: stream,
            rate,
            channels,
            format,
            alive,
            device_name: name,
        })
    }

    /// The device identity this sink opened on (`None` = system default): what
    /// [`reopen`](Sink::reopen) re-resolves against via [`resolve_output_device`]
    /// so recovery targets the same device instead of whatever is default now.
    fn device_name(&self) -> Option<&str> {
        self.device_name.as_deref()
    }

    /// Fold a freshly built sink (from [`reopen`](Sink::reopen)) into `self`:
    /// its stream, ring producer, flush/volume handles (tied to the new
    /// stream's callback), rate, channels, format and liveness tracking all
    /// replace `self`'s. The old stream (and its `alive` listener/flag) drops
    /// here, which is what tears it down. `other.alive.errored` starts
    /// `false` (a fresh [`DeviceAlive::watch`]), so `self` is live again; the
    /// deck re-applies the live volume right after via `resync_to_sink` (a
    /// freshly reopened device starts at unity), so `adopt` does not need to
    /// carry the old volume level forward itself.
    fn adopt(&mut self, other: CpalSink) {
        *self = other;
    }
}

/// Re-resolve an output device by stored name, falling back to the current
/// system default. Used by [`CpalSink::reopen`](Sink::reopen) so recovery
/// targets the device we were using, not whatever is default right now.
fn resolve_output_device(name: Option<&str>) -> Result<cpal::Device> {
    let host = cpal::default_host();
    if let Some(name) = name
        && let Ok(mut devices) = host.output_devices()
        && let Some(dev) = devices.find(|d| {
            d.description()
                .map(|desc| desc.name() == name)
                .unwrap_or(false)
        })
    {
        return Ok(dev);
    }
    host.default_output_device().context("no output device")
}

/// How long an enumerated output-device list is reused before re-enumerating. cpal's
/// WASAPI enumeration activates every endpoint (hundreds of ms to seconds, worst on a
/// Bluetooth endpoint), so re-running it on every device open/switch made the first play and
/// a live device switch wait out the whole enumeration. A desktop re-lists devices every few
/// seconds for its picker, which keeps this cache warm, so opening a device then resolves it
/// from the cache instead of re-enumerating. Short enough that a plugged/unplugged device is
/// reflected within a few seconds.
const DEVICE_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(5);

struct DeviceCache {
    at: std::time::Instant,
    devices: Vec<(String, cpal::Device)>,
}

/// A process-wide cache of the last output-device enumeration (name + handle). cpal's
/// `Device` is a cheap, `Send + Sync + Clone` handle, so caching it is safe; a stale handle
/// (the device was unplugged) simply fails to open, and the caller re-enumerates. `None`
/// until the first enumeration.
static DEVICE_CACHE: std::sync::Mutex<Option<DeviceCache>> = std::sync::Mutex::new(None);

/// The output devices (name + handle) on the default host. Reuses a recent enumeration while
/// it is still fresh (within [`DEVICE_CACHE_TTL`]); otherwise re-enumerates and refreshes the
/// cache. `force` bypasses a fresh cache to re-enumerate now (used as the fallback when a
/// cached handle failed to open, e.g. the device was unplugged since it was listed).
fn cached_output_devices(force: bool) -> Vec<(String, cpal::Device)> {
    let mut guard = DEVICE_CACHE.lock().expect("device cache mutex");
    if !force
        && let Some(c) = guard.as_ref()
        && c.at.elapsed() < DEVICE_CACHE_TTL
    {
        return c.devices.clone();
    }
    let devices: Vec<(String, cpal::Device)> = cpal::default_host()
        .output_devices()
        .map(|devs| {
            devs.filter_map(|d| {
                d.description()
                    .ok()
                    .map(|desc| (desc.name().to_string(), d))
            })
            .collect()
        })
        .unwrap_or_default();
    *guard = Some(DeviceCache {
        at: std::time::Instant::now(),
        devices: devices.clone(),
    });
    devices
}

/// Names of the available output devices on the default host, for a device
/// picker. Empty if the host exposes none (e.g. a headless CI machine). Served from the
/// short-lived device cache (see [`cached_output_devices`]) so a picker that polls this does
/// not re-run cpal's slow enumeration every time.
pub fn output_device_names() -> Vec<String> {
    cached_output_devices(false)
        .into_iter()
        .map(|(name, _)| name)
        .collect()
}

/// Name of the current system-default output device, if any — for preselecting
/// the picker's active entry.
pub fn default_output_device_name() -> Option<String> {
    cpal::default_host()
        .default_output_device()
        .and_then(|d| d.description().ok().map(|desc| desc.name().to_string()))
}

/// The `(sample_rate, channels)` of an output device's default (shared-mixer)
/// config — `name` picks one of [`output_device_names`], `None` the system
/// default. `None` if the device is gone or won't report a config.
///
/// Used to open an exclusive-mode stream at the device's native rate: the
/// shared mix-format rate is the one virtually every DAC also accepts
/// exclusively, so it's the safe rate to request for bit-perfect output (a
/// rate-matched track then plays untouched; a mismatched one is reported as
/// resampling until per-track rate switching lands).
pub fn default_output_config(name: Option<&str>) -> Option<(u32, u16)> {
    let device = match name {
        // Resolve a named device from the warm cache (skips cpal's slow re-enumeration).
        Some(name) => cached_output_devices(false)
            .into_iter()
            .find(|(n, _)| n == name)
            .map(|(_, d)| d)?,
        None => cpal::default_host().default_output_device()?,
    };
    let cfg = device.default_output_config().ok()?;
    Some((cfg.sample_rate(), cfg.channels()))
}

impl Sink for CpalSink {
    fn stream_info(&self) -> StreamInfo {
        StreamInfo {
            sample_rate: self.rate,
            channels: self.channels,
            format: self.format,
        }
    }

    fn write(&mut self, frames: &[i32]) -> Result<(), SinkError> {
        // Ring full → wait for the callback to drain some; device gone → Closed.
        let alive = &self.alive;
        push_blocking(&mut self.prod, frames, || alive.gone())
    }

    fn flush(&mut self) -> Result<(), SinkError> {
        // Wait for the callback to play out what's buffered.
        while self.prod.occupied_len() > 0 {
            if self.alive.gone() {
                return Err(SinkError::Closed);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Ok(())
    }

    fn discard(&mut self) -> Result<(), SinkError> {
        // Request a ring clear, then wait (bounded) for the callback's ack. The
        // wait guarantees the buffered pre-seek audio is gone before the pump
        // writes the post-seek block; the bound (~200 ms) means a dead stream
        // whose callback never runs can't hang the pump.
        self.flush.store(true, Ordering::Release);
        for _ in 0..100 {
            if !self.flush.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        Ok(())
    }

    /// A `NaN` request is ignored: `clamp` passes a `NaN` through, and the
    /// renderer's smoothed gain keeps a `NaN` for the life of the stream (see
    /// the `Sink::set_volume` contract), so one bad value would mute output
    /// until the device is reopened. An infinity still clamps.
    fn set_volume(&mut self, volume: f32) {
        if volume.is_nan() {
            return;
        }
        self.volume
            .store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    /// Shared mode adopts the device's CURRENT mix format, so the requested
    /// `rate` is advisory, not a demand: there is no exclusive-mode "release and
    /// re-acquire at a chosen rate" here, only "rebuild on the same device at
    /// whatever it now reports", which is how a shared device recovers after
    /// its sample rate changed underneath it (or after it was lost and came
    /// back). The deck calls `resync_to_sink` right after, which retargets the
    /// resampler to [`stream_info`](Sink::stream_info)'s rate, so ignoring
    /// `rate` here is safe.
    fn reopen(&mut self, _rate: u32) -> Result<(), SinkError> {
        let device = resolve_output_device(self.device_name()).map_err(|_| SinkError::Closed)?;
        let rebuilt =
            CpalSink::build_on(device, self.device_name.clone()).map_err(|_| SinkError::Closed)?;
        self.adopt(rebuilt);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fix for the Windows shared-mode device-loss freeze: the flag the cpal error
    /// callback raises makes `gone()` true, so the blocking producer returns `Closed` and
    /// the pump's device-lost recovery kicks in instead of wedging forever. `watch(None)`
    /// touches no real device on a headless runner (no default device, so no listener),
    /// and the error flag short-circuits `gone()` regardless, so this stays device-free.
    #[test]
    fn device_alive_gone_tracks_the_stream_error_flag() {
        let alive = DeviceAlive::watch(None);
        assert!(!alive.gone(), "a fresh stream is alive");
        alive.error_flag().store(true, Ordering::Relaxed);
        assert!(alive.gone(), "a flagged stream error marks the device gone");
    }

    /// The cpal error callback must not flag loss for a cpal-handled event: DeviceChanged
    /// means cpal already rerouted the stream (still live) and Xrun means cpal recovers on
    /// its own. Every other kind is a real loss that must rebuild the sink.
    #[test]
    fn only_fatal_cpal_errors_flag_device_loss() {
        assert!(!device_error_is_fatal(&cpal::ErrorKind::DeviceChanged));
        assert!(!device_error_is_fatal(&cpal::ErrorKind::Xrun));
        assert!(device_error_is_fatal(&cpal::ErrorKind::DeviceNotAvailable));
        assert!(device_error_is_fatal(&cpal::ErrorKind::StreamInvalidated));
    }

    /// A sink opened via `new` must remember `None` (system default) as its device
    /// identity, which is what `reopen` re-resolves against via
    /// `resolve_output_device`. Ignored because it opens the real default output
    /// device: the dev box's audio device can be in a wedged state where opening
    /// it hangs, so this is left for a machine with a working device (the
    /// hardware reopen path itself is covered by the ignored
    /// `wasapi_reopen_probe.rs`).
    #[test]
    #[ignore = "opens the default output device"]
    fn cpal_sink_reports_its_device_name_for_reopen() {
        let sink = CpalSink::new().expect("default device in dev env");
        assert_eq!(sink.device_name(), None);
    }
}
