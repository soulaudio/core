//! WASAPI **exclusive-mode** output — bit-perfect playback that bypasses the OS
//! mixer. The device is opened with `AUDCLNT_SHAREMODE_EXCLUSIVE` at the source's
//! native rate (no resample, no shared mixer), event-driven, on a dedicated render
//! thread (the COM objects are not `Send`, so the whole WASAPI client lives there).
//!
//! The [`Deck`](soul_audio_core::Deck) pushes canonical 24-bit PCM through the same
//! SPSC ring + real-time [`Fill`] as [`CpalSink`](crate::CpalSink); the render thread
//! pops from the ring and packs each sample into the device's native format.
//!
//! When the device can't open exclusive at the source format (unsupported, or in use),
//! [`WasapiExclusiveSink::open`] returns a typed [`ExclusiveError`] so the host can fall
//! back to shared mode — never a silent downgrade, never a hard stop (per the design).
#![cfg(all(windows, feature = "wasapi-exclusive"))]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

use ringbuf::HeapRb;
use ringbuf::traits::{Observer, Split};
use soul_audio_core::model::SampleFormat as CoreFmt;
use soul_audio_core::{Sink, SinkError, StreamInfo};
use wasapi::{
    AudioClient, AudioRenderClient, DeviceEnumerator, Direction, Handle, SampleType, StreamMode,
    WaveFormat, initialize_mta,
};

use crate::sink::{CpalRing, DISCARD_FADE_MS, Fill, push_blocking};

/// ~200 ms of buffering, like [`CpalSink`](crate::CpalSink).
const BUFFER_MS: usize = 200;

/// Candidate exclusive formats, widest first: `(store_bits, valid_bits, type)`. The
/// first the device accepts exclusively at the source rate wins — so a 24-bit source
/// on a 24-bit DAC stays 24-bit (bit-perfect), falling to 16-bit only if nothing wider
/// is offered.
const CANDIDATES: &[(usize, usize, SampleType)] = &[
    (32, 32, SampleType::Float),
    (32, 32, SampleType::Int),
    (32, 24, SampleType::Int),
    (24, 24, SampleType::Int),
    (16, 16, SampleType::Int),
];

/// Why opening the device in exclusive mode failed — lets the host fall back to shared.
#[derive(Debug, Clone)]
pub enum ExclusiveError {
    /// No exclusive format matched the source at its rate (bit-perfect impossible here).
    Unsupported,
    /// Another application holds the device exclusively (`AUDCLNT_E_DEVICE_IN_USE`).
    DeviceInUse,
    /// The named (or default) device wasn't found.
    NoDevice,
    /// Any other COM/WASAPI failure (message for diagnostics).
    Other(String),
}

impl core::fmt::Display for ExclusiveError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            ExclusiveError::Unsupported => {
                write!(f, "device has no exclusive format for this track")
            }
            ExclusiveError::DeviceInUse => write!(f, "device is in use by another app"),
            ExclusiveError::NoDevice => write!(f, "output device not found"),
            ExclusiveError::Other(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for ExclusiveError {}

/// Interleaved canonical-24 PCM fed to a WASAPI exclusive-mode stream.
pub struct WasapiExclusiveSink {
    prod: <HeapRb<i32> as Split>::Prod,
    flush: Arc<AtomicBool>,
    volume: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    /// Raised by the render thread when a WASAPI call on this device reports
    /// `AUDCLNT_E_DEVICE_INVALIDATED` (see [`is_device_invalidated`]): the exclusive
    /// device was removed, disabled, or reconfigured out from under the open client.
    /// [`write`](Sink::write) checks it via [`device_lost`] so a lost device surfaces as
    /// [`SinkError::Closed`] instead of silently returning `Ok` forever, mirroring
    /// [`CpalSink`](crate::CpalSink)'s `errored` flag for the shared-mode sink.
    errored: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// The device this sink opened (stored so [`reopen`](Self::reopen) re-acquires the
    /// SAME device); `None` is the system default.
    name: Option<String>,
    rate: u32,
    channels: u16,
    format: CoreFmt,
}

/// Handed back from the render thread once the device is open: the ring producer plus
/// the negotiated stream shape.
struct Setup {
    prod: <HeapRb<i32> as Split>::Prod,
    rate: u32,
    channels: u16,
    format: CoreFmt,
}

impl WasapiExclusiveSink {
    /// Open `name` (or the default device when `None`) in exclusive mode at `rate` /
    /// `channels` (the source's), choosing the widest bit depth the device supports.
    /// Returns [`ExclusiveError`] if the device refuses exclusive at that format.
    pub fn open(name: Option<String>, rate: u32, channels: u16) -> Result<Self, ExclusiveError> {
        let flush = Arc::new(AtomicBool::new(false));
        let volume = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let stop = Arc::new(AtomicBool::new(false));
        let errored = Arc::new(AtomicBool::new(false));
        let (thread, s) = spawn_render(
            name.clone(),
            rate,
            channels,
            &flush,
            &volume,
            &stop,
            &errored,
        )?;
        Ok(Self {
            prod: s.prod,
            flush,
            volume,
            stop,
            errored,
            thread: Some(thread),
            name,
            rate: s.rate,
            channels: s.channels,
            format: s.format,
        })
    }

    /// Stop + join the current render thread, releasing the exclusive device.
    fn release(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Spawn the render thread for `name`/`rate`/`channels` and wait for it to open the
/// device, returning the join handle + the negotiated [`Setup`] (or the typed error).
/// Shared by [`WasapiExclusiveSink::open`] and [`reopen`](WasapiExclusiveSink::reopen).
fn spawn_render(
    name: Option<String>,
    rate: u32,
    channels: u16,
    flush: &Arc<AtomicBool>,
    volume: &Arc<AtomicU32>,
    stop: &Arc<AtomicBool>,
    errored: &Arc<AtomicBool>,
) -> Result<(JoinHandle<()>, Setup), ExclusiveError> {
    let (tx, rx) = mpsc::channel();
    let (cf, cv, cs, ce) = (
        Arc::clone(flush),
        Arc::clone(volume),
        Arc::clone(stop),
        Arc::clone(errored),
    );
    let thread = thread::Builder::new()
        .name("wasapi-exclusive".into())
        .spawn(move || render_thread(name, rate, channels, cf, cv, cs, ce, &tx))
        .map_err(|e| ExclusiveError::Other(format!("spawn render thread: {e}")))?;
    match rx.recv() {
        Ok(Ok(s)) => Ok((thread, s)),
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(e)
        }
        Err(_) => {
            let _ = thread.join();
            Err(ExclusiveError::Other(
                "render thread exited during setup".into(),
            ))
        }
    }
}

impl Drop for WasapiExclusiveSink {
    fn drop(&mut self) {
        self.release();
    }
}

impl Sink for WasapiExclusiveSink {
    fn stream_info(&self) -> StreamInfo {
        StreamInfo {
            sample_rate: self.rate,
            channels: self.channels,
            format: self.format,
        }
    }

    fn exclusive(&self) -> bool {
        true
    }

    /// Reopen the SAME device at `rate` for native-rate switching. WASAPI exclusive is
    /// one-client-per-device, so we must fully RELEASE the current stream (stop + join
    /// the render thread) before re-acquiring — opening a second stream alongside the
    /// first fails with `AUDCLNT_E_DEVICE_IN_USE`. Falls back to the previous rate if
    /// the device refuses the new one, so the sink is never left closed; errors only
    /// if neither rate can be reacquired.
    fn reopen(&mut self, rate: u32) -> Result<(), SinkError> {
        if rate == self.rate {
            return Ok(()); // already at this rate — nothing to do
        }
        self.release(); // release the exclusive device FIRST
        // Try the requested rate, then fall back to the previous rate so a refused
        // switch still leaves a working (resampling) exclusive stream.
        for try_rate in [rate, self.rate] {
            self.flush.store(false, Ordering::Release);
            self.stop.store(false, Ordering::Relaxed);
            // A fresh acquisition of the device: don't carry a stale loss signal from
            // whatever killed the previous stream into the newly (re)opened one.
            self.errored.store(false, Ordering::Relaxed);
            if let Ok((thread, s)) = spawn_render(
                self.name.clone(),
                try_rate,
                self.channels,
                &self.flush,
                &self.volume,
                &self.stop,
                &self.errored,
            ) {
                self.thread = Some(thread);
                self.prod = s.prod;
                self.rate = s.rate;
                self.channels = s.channels;
                self.format = s.format;
                return Ok(());
            }
        }
        Err(SinkError::Unsupported)
    }

    fn write(&mut self, frames: &[i32]) -> Result<(), SinkError> {
        // Ring full → wait for the render thread to drain some; device lost (the render
        // thread saw AUDCLNT_E_DEVICE_INVALIDATED and raised `errored`) → Closed, same
        // shared `push_blocking` the CpalSink's write uses for the equivalent check.
        let errored = &self.errored;
        push_blocking(&mut self.prod, frames, || device_lost(errored))
    }

    fn flush(&mut self) -> Result<(), SinkError> {
        // Wait for the render thread to play out what's buffered; device lost (the
        // render thread saw AUDCLNT_E_DEVICE_INVALIDATED and exited without draining
        // the ring) -> Closed, instead of spinning here forever. Mirrors CpalSink::flush.
        while self.prod.occupied_len() > 0 {
            if device_lost(&self.errored) {
                return Err(SinkError::Closed);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Ok(())
    }

    fn discard(&mut self) -> Result<(), SinkError> {
        self.flush.store(true, Ordering::Release);
        for _ in 0..100 {
            if !self.flush.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        Ok(())
    }

    fn set_volume(&mut self, volume: f32) {
        self.volume
            .store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }
}

/// Find an output device by its friendly name, or `None` to fall through to the caller.
fn device_by_name(name: &str) -> Option<wasapi::Device> {
    let enumerator = DeviceEnumerator::new().ok()?;
    let collection = enumerator.get_device_collection(Direction::Render).ok()?;
    let count = collection.get_nbr_devices().ok()?;
    for i in 0..count {
        if let Ok(dev) = collection.get_device_at_index(i)
            && dev.get_friendlyname().map(|n| n == name).unwrap_or(false)
        {
            return Some(dev);
        }
    }
    None
}

/// The exclusive buffer period (in 100 ns units, "hns") to request, given the device's
/// `default_period`. Sized for RELIABLE playback, not minimum latency: the event-driven
/// render thread is woken at the OS scheduler's granularity (~10 ms on Windows, up to
/// ~15.6 ms with a coarse timer), so a buffer smaller than that chronically UNDERRUNS —
/// the device drains its buffer, starves until the thread is next serviced, and the
/// stream's effective sample rate collapses to `buffer_frames / servicing_interval`. A
/// 4.33 ms period (the old `3·min_period/2`) serviced every ~10 ms clocked at ~0.43× =
/// playback ~2.3× slow and distorted (the reported bug). A music player needs no low
/// latency, so target a period comfortably above the servicing granularity, and never
/// below the device's own default. Pure + device-free so the floor is unit-tested.
fn playback_period_hns(default_period: i64) -> i64 {
    /// 30 ms in hns — safely above the ~10–15.6 ms Windows thread-servicing quantum.
    const PLAYBACK_PERIOD_HNS: i64 = 300_000;
    default_period.max(PLAYBACK_PERIOD_HNS)
}

/// Open + configure the exclusive client (all COM, on the render thread). Returns the
/// live client/render/event plus the negotiated format shape.
#[allow(clippy::type_complexity)]
fn open_client(
    name: Option<String>,
    rate: u32,
    channels: u16,
) -> Result<
    (
        AudioClient,
        AudioRenderClient,
        Handle,
        usize,
        SampleType,
        u32,
        u16,
        CoreFmt,
    ),
    ExclusiveError,
> {
    initialize_mta()
        .ok()
        .map_err(|e| ExclusiveError::Other(format!("COM initialize: {e}")))?;
    let device = match name {
        Some(n) => device_by_name(&n).ok_or(ExclusiveError::NoDevice)?,
        None => DeviceEnumerator::new()
            .and_then(|e| e.get_default_device(Direction::Render))
            .map_err(|_| ExclusiveError::NoDevice)?,
    };
    let mut client = device
        .get_iaudioclient()
        .map_err(|e| ExclusiveError::Other(format!("get client: {e}")))?;

    // Pick the widest exclusive format the device accepts at the source rate.
    let mut picked: Option<WaveFormat> = None;
    for &(store, valid, st) in CANDIDATES {
        let want = WaveFormat::new(store, valid, st, rate as usize, channels as usize, None);
        if let Ok(ok) = client.is_supported_exclusive_with_quirks(&want) {
            picked = Some(ok);
            break;
        }
    }
    let fmt = picked.ok_or(ExclusiveError::Unsupported)?;

    let (default_period, _min_period) = client
        .get_device_period()
        .map_err(|e| ExclusiveError::Other(format!("device period: {e}")))?;
    let period = client
        .calculate_aligned_period_near(playback_period_hns(default_period), Some(128), &fmt)
        .map_err(|e| ExclusiveError::Other(format!("align period: {e}")))?;
    client
        .initialize_client(
            &fmt,
            Direction::Render,
            StreamMode::EventsExclusive { period_hns: period },
            None,
        )
        .map_err(|e| map_init_error(&e))?;

    let h_event = client
        .set_get_eventhandle()
        .map_err(|e| ExclusiveError::Other(format!("event handle: {e}")))?;
    let render = client
        .get_audiorenderclient()
        .map_err(|e| ExclusiveError::Other(format!("render client: {e}")))?;

    // Read the negotiated format back (the quirks probe may have adjusted it).
    let store_bits = fmt.get_bitspersample() as usize;
    let valid_bits = fmt.get_validbitspersample();
    let st = fmt
        .get_subformat()
        .map_err(|e| ExclusiveError::Other(format!("subformat: {e}")))?;
    let dev_rate = fmt.get_samplespersec();
    let dev_channels = fmt.get_nchannels();
    let core_fmt = match st {
        SampleType::Float => CoreFmt::Float { bits: 32 },
        SampleType::Int => CoreFmt::Int {
            bits: valid_bits as u8,
        },
    };
    Ok((
        client,
        render,
        h_event,
        store_bits,
        st,
        dev_rate,
        dev_channels,
        core_fmt,
    ))
}

/// Map a WASAPI initialize error to a typed [`ExclusiveError`] so the host knows whether
/// to fall back (device-in-use) vs. report unsupported.
fn map_init_error(e: &dyn core::fmt::Display) -> ExclusiveError {
    let msg = e.to_string();
    let lower = msg.to_ascii_lowercase();
    if lower.contains("in use") || lower.contains("0x8889000a") {
        ExclusiveError::DeviceInUse
    } else if lower.contains("unsupported") || lower.contains("0x88890008") {
        ExclusiveError::Unsupported
    } else {
        ExclusiveError::Other(msg)
    }
}

/// Whether a WASAPI call failed with `AUDCLNT_E_DEVICE_INVALIDATED` (HRESULT
/// `0x88890004`): the device this client opened on was removed, disabled, or
/// reconfigured (format/rate change) while the exclusive stream was running. Same
/// substring match on the formatted error as [`map_init_error`] uses for its codes
/// (the `windows_core::Error` the `wasapi` crate wraps formats as the raw HRESULT,
/// with no separate typed error-code accessor to match on instead).
fn is_device_invalidated(e: &dyn core::fmt::Display) -> bool {
    e.to_string().to_ascii_lowercase().contains("0x88890004")
}

/// Whether the device backing `flag` has been marked lost (see `errored` on
/// [`WasapiExclusiveSink`]). A tiny free function, like `device_error_is_fatal` in
/// `sink.rs`, so the loss signal is checked (and unit-tested) without any WASAPI device.
fn device_lost(flag: &AtomicBool) -> bool {
    flag.load(Ordering::Relaxed)
}

/// The render thread: opens the device, hands the ring producer back, then event-driven
/// writes the device's native-format bytes until stopped.
#[allow(clippy::too_many_arguments)]
fn render_thread(
    name: Option<String>,
    rate: u32,
    channels: u16,
    flush: Arc<AtomicBool>,
    volume: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    errored: Arc<AtomicBool>,
    tx: &mpsc::Sender<Result<Setup, ExclusiveError>>,
) {
    let (client, render, h_event, store, st, dev_rate, dev_channels, core_fmt) =
        match open_client(name, rate, channels) {
            Ok(v) => v,
            Err(e) => {
                let _ = tx.send(Err(e));
                return;
            }
        };

    // Now the real shape is known, size the ring (~200 ms) and hand the producer back.
    let cap = ((dev_rate as usize) * (dev_channels as usize) * BUFFER_MS) / 1000;
    let (prod, cons) = HeapRb::<i32>::new(cap.max(1)).split();
    let mut cons = CpalRing(cons);
    let fade_len = ((u64::from(DISCARD_FADE_MS) * u64::from(dev_rate) * u64::from(dev_channels)
        + 500)
        / 1000) as u32;
    let mut fill = Fill::new(fade_len);
    if tx
        .send(Ok(Setup {
            prod,
            rate: dev_rate,
            channels: dev_channels,
            format: core_fmt,
        }))
        .is_err()
    {
        return; // caller dropped
    }

    // Prefill the device buffer, start, then pace by the device event. One reusable pack
    // buffer, owned by this thread, so the paced RT loop below never allocates (see
    // `write_block`); the prefill sizes it to the full device buffer up front.
    let mut scratch: Vec<u8> = Vec::new();
    match client.get_available_space_in_frames() {
        Ok(frames) => write_block(
            &render,
            frames,
            store,
            st,
            dev_channels,
            &mut fill,
            &mut cons,
            &flush,
            &volume,
            &mut scratch,
        ),
        // The device was already invalidated between `open_client` succeeding and this
        // first query (a tight race, but the loss signal must still surface): flag it the
        // same as the steady-state loop below, instead of silently skipping the prefill.
        Err(e) if is_device_invalidated(&e) => errored.store(true, Ordering::Relaxed),
        Err(_) => {}
    }
    if client.start_stream().is_err() {
        return;
    }
    while !stop.load(Ordering::Relaxed) {
        if h_event.wait_for_event(100).is_err() {
            continue; // timeout / spurious — re-check stop
        }
        match client.get_available_space_in_frames() {
            Ok(frames) if frames > 0 => write_block(
                &render,
                frames,
                store,
                st,
                dev_channels,
                &mut fill,
                &mut cons,
                &flush,
                &volume,
                &mut scratch,
            ),
            Ok(_) => {}
            // AUDCLNT_E_DEVICE_INVALIDATED surfaces here once the device is removed,
            // disabled, or reconfigured mid-stream: raise `errored` so `write`'s
            // `device_lost` check unwedges the blocking producer with `SinkError::Closed`
            // instead of this loop spinning on a client that will never recover, and stop
            // rendering (nothing further can be done with an invalidated client).
            Err(e) if is_device_invalidated(&e) => {
                errored.store(true, Ordering::Relaxed);
                break;
            }
            Err(_) => {} // other/transient (keep pacing by the event, as before)
        }
    }
    let _ = client.stop_stream();
}

/// Pack one canonical-24 sample (`±2^23`) into `out` (length = the format's
/// bytes-per-sample) in the device's native little-endian format. Device-free — this is
/// the bit-perfect arithmetic, unit-tested without hardware.
fn pack_sample(s: i32, st: SampleType, store_bits: usize, out: &mut [u8]) {
    match (st, store_bits) {
        // IEEE float: canonical peak ±2^23 → ±1.0.
        (SampleType::Float, _) => {
            let f = s as f32 / (1i32 << 23) as f32;
            out[..4].copy_from_slice(&f.to_le_bytes());
        }
        // 24 valid bits packed in 3 bytes — canonical is already 24-bit (low 3 bytes LE).
        (SampleType::Int, 24) => {
            let b = s.to_le_bytes();
            out[..3].copy_from_slice(&b[0..3]);
        }
        // 24-or-32 valid bits in a 32-bit container, left-justified (×2^8).
        (SampleType::Int, 32) => {
            out[..4].copy_from_slice(&s.wrapping_shl(8).to_le_bytes());
        }
        // 16-bit: canonical 24 → 16 (drop the low 8 bits), clamped.
        (SampleType::Int, _) => {
            let v = (s >> 8).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
            out[..2].copy_from_slice(&v.to_le_bytes());
        }
    }
}

/// Fill one device buffer: pop `frames × channels` canonical-24 samples through [`Fill`]
/// (volume + seek fade) and pack each into the device's native sample format.
#[allow(clippy::too_many_arguments)]
fn write_block(
    render: &AudioRenderClient,
    frames: u32,
    store_bits: usize,
    st: SampleType,
    channels: u16,
    fill: &mut Fill,
    cons: &mut CpalRing,
    flush: &Arc<AtomicBool>,
    volume: &Arc<AtomicU32>,
    buf: &mut Vec<u8>,
) {
    fill.begin(flush, cons);
    let n = frames as usize * channels as usize;
    let bps = store_bits / 8;
    // Reuse the caller's scratch buffer instead of allocating per fill: this runs on the
    // paced render thread once per device buffer period, so a fresh `vec![..]` each call was
    // a heap allocation inside the bit-perfect RT loop (a dropout risk). `frames` never
    // exceeds the device buffer size, so after the first (prefill) sizing the capacity is
    // reached and `resize` never reallocates again.
    buf.clear();
    buf.resize(n * bps, 0);
    for i in 0..n {
        let target = f32::from_bits(volume.load(Ordering::Relaxed));
        let s = fill.next(cons, flush, target).unwrap_or(0); // canonical-24 i32
        let off = i * bps;
        pack_sample(s, st, store_bits, &mut buf[off..off + bps]);
    }
    let _ = render.write_to_device(&buf[..], None);
}

#[cfg(test)]
mod tests {
    //! Device-free checks of the bit-perfect sample packing — the exact bytes a DAC
    //! receives, verified without any WASAPI device.
    use super::*;

    #[test]
    fn playback_period_is_never_below_the_scheduler_safe_floor() {
        // Regression guard for the "exclusive plays ~2.3× slow / distorted" underrun: the
        // buffer period must stay comfortably above the OS thread-servicing granularity.
        // A device default BELOW the 30 ms floor is raised to it; the old 4.33 ms /
        // 10 ms-ish values would underrun.
        assert_eq!(
            playback_period_hns(100_000),
            300_000,
            "a 10 ms device default is raised to the 30 ms floor"
        );
        assert_eq!(
            playback_period_hns(45_000),
            300_000,
            "the old ~4.5 ms target is raised to the 30 ms floor"
        );
        assert!(
            playback_period_hns(30_000) >= 300_000,
            "never below the scheduler-safe floor"
        );
        // A device that itself prefers a LARGER period is respected (don't shrink it).
        assert_eq!(
            playback_period_hns(500_000),
            500_000,
            "a larger device default period is kept"
        );
    }

    #[test]
    fn pack_sample_is_bit_perfect_per_format() {
        // Int 24 packed: canonical IS 24-bit → the low 3 bytes, little-endian.
        let mut b3 = [0u8; 3];
        pack_sample(0x12_34_56, SampleType::Int, 24, &mut b3);
        assert_eq!(b3, [0x56, 0x34, 0x12], "24-bit positive → low 3 bytes LE");
        pack_sample(-1, SampleType::Int, 24, &mut b3);
        assert_eq!(
            b3,
            [0xFF, 0xFF, 0xFF],
            "24-bit −1 → two's-complement 0xFFFFFF"
        );

        // Int 32: 24 bits left-justified in a 32-bit container (×2^8).
        let mut b4 = [0u8; 4];
        pack_sample(0x12_34_56, SampleType::Int, 32, &mut b4);
        assert_eq!(
            i32::from_le_bytes(b4),
            0x12_34_56_00,
            "24→32 left-justified"
        );

        // Int 16: canonical 24 → 16 (drop the low 8 bits).
        let mut b2 = [0u8; 2];
        pack_sample(256_000, SampleType::Int, 16, &mut b2);
        assert_eq!(i16::from_le_bytes(b2), 1000, "24→16 is >>8");
        pack_sample(12_000_000, SampleType::Int, 16, &mut b2);
        assert_eq!(i16::from_le_bytes(b2), i16::MAX, "over-range clamps");

        // Float32: canonical peak ±2^23 → ±1.0.
        let mut bf = [0u8; 4];
        pack_sample(8_388_607, SampleType::Float, 32, &mut bf);
        assert!(
            (f32::from_le_bytes(bf) - 0.999_999_9).abs() < 1e-3,
            "+peak → ~+1.0"
        );
        pack_sample(-8_388_608, SampleType::Float, 32, &mut bf);
        assert!((f32::from_le_bytes(bf) + 1.0).abs() < 1e-6, "−peak → −1.0");
    }

    /// Mirrors `device_error_is_fatal`/`DeviceAlive::gone` in `sink.rs`: once the render
    /// thread raises `errored` (on `AUDCLNT_E_DEVICE_INVALIDATED`), `device_lost` must see
    /// it so `WasapiExclusiveSink::write` reports `SinkError::Closed` instead of `Ok`
    /// forever. Device-free, like the file's other tests (this exercises only the flag).
    #[cfg(all(test, windows))]
    #[test]
    fn exclusive_write_reports_closed_once_errored() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        let errored = Arc::new(AtomicBool::new(false));
        assert!(!device_lost(&errored));
        errored.store(true, Ordering::Relaxed);
        assert!(device_lost(&errored));
    }

    /// The flush() hang this guards against: the old `flush` was an unconditional
    /// `while occupied_len() > 0 { sleep }` with no liveness check, so once the render
    /// thread exits on `AUDCLNT_E_DEVICE_INVALIDATED` without draining the ring, flush
    /// would spin forever. Device-free, like the file's other tests: a sink is built
    /// directly (no render thread) with frames already buffered in the ring and
    /// `errored` pre-set, as the render thread leaves it on exit, so `flush` must
    /// return `SinkError::Closed` promptly instead of hanging.
    #[cfg(all(test, windows))]
    #[test]
    fn exclusive_flush_reports_closed_once_errored() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU32};

        let (mut prod, _cons) = HeapRb::<i32>::new(16).split();
        push_blocking(&mut prod, &[0, 0, 0, 0], || false)
            .expect("pushing into a fresh ring never blocks");

        let mut sink = WasapiExclusiveSink {
            prod,
            flush: Arc::new(AtomicBool::new(false)),
            volume: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            stop: Arc::new(AtomicBool::new(false)),
            errored: Arc::new(AtomicBool::new(true)),
            thread: None,
            name: None,
            rate: 44_100,
            channels: 2,
            format: CoreFmt::Int { bits: 24 },
        };

        assert!(matches!(sink.flush(), Err(SinkError::Closed)));
    }
}
