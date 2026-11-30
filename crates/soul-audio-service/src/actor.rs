//! The player actor: two non-real-time threads around a `Player`.
//! - **pump**: owns the `Player` + sink, drains the command channel, services
//!   decoder opens, pumps one block per cycle, and emits throttled state.
//! - **loader**: resolves `id → path` against the current `Library` and opens
//!   the (large, `Send`) `OwnedDecoder` off the pump thread.
//!
//! Sink-generic via a factory run ON the pump thread, so a `!Send` device sink
//! (`CpalSink`) works and this crate never names `cpal`.

use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use soul_audio_control::Player;
use soul_audio_core::model::DsdMode;
use soul_audio_core::{Deck, Progress, Quality, Sink};
use soul_audio_desktop::{OwnedDecoder, open_track_dsd};
use soul_audio_engine::{Engine, Provided};

use crate::driver::{ServicePlayer, apply_command, project_queue, project_tick, queue_for};
use crate::library::Library;
use crate::types::{Command, Event};

/// Golden-ratio odd constant; advanced per shuffle to vary the permutation seed
/// without an RNG dependency (deterministic across runs).
const SEED_STEP: u64 = 0x9E37_79B9_7F4A_7C15;

/// How the actor opens tracks. Not a wire type — a host supplies this when it
/// spawns the actor, alongside the sink it has already chosen.
///
/// There is one field today and it is deliberately not a richer thing: deciding
/// *whether* DSD can be delivered as DoP needs the output device's advertised
/// formats, whether it can be driven exclusively, and whether it declares DoP
/// at all — none of which this crate can see. It never names `cpal`, and it
/// should not start naming device formats either. The host builds the sink, so
/// the host runs [`soul_audio_core::dop::plan`] against that device's
/// capabilities and passes the mode it chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerConfig {
    /// How a DSD track is delivered. [`DsdMode::Decimate`] (the default) turns
    /// DSD into PCM that plays on any device.
    ///
    /// [`DsdMode::Dop`] hands the DAC the file's own 1-bit stream inside a
    /// 24-bit carrier, which is only audible as music on a DoP-capable device
    /// driven exclusively — anywhere else those words are full-level noise, not
    /// quieter audio, so a host must not set this speculatively.
    /// [`DsdMode::Native`] is refused at open: it is not PCM, and not this seam.
    pub dsd: DsdMode,

    /// Drive the output device at **each track's own sample rate** instead of
    /// leaving it where it was and resampling into it.
    ///
    /// This is what makes ordinary PCM bit-perfect:
    /// [`Deck::bit_perfect`](soul_audio_core::deck::DecodeInfo::bit_perfect)
    /// is false whenever the deck is resampling, however good the resampler is,
    /// and a 44.1 kHz album played into a 48 kHz device is always resampling.
    /// With this on, the device follows the track and the deck's rate stage
    /// becomes a pass-through.
    ///
    /// **The trade-off, stated plainly: a rate change drops the preloads.**
    /// `Deck::reopen_sink_at` resyncs the deck to the device's new rate and
    /// clears tracks primed against the old one, so the gap-free handover does
    /// not happen across a rate boundary — there is no way to be simultaneously
    /// gapless and native-rate at a point where the rate changes, because the
    /// hardware has to stop. Within an album, where consecutive tracks share a
    /// rate, no switch is attempted and gapless is untouched; the cost falls
    /// exactly on shuffled or mixed-rate playlists, which is why this is opt-in
    /// rather than the default.
    ///
    /// Forced on for [`DsdMode::Dop`] whatever this says: a DoP carrier that is
    /// resampled is not slightly worse, it is noise.
    pub native_rate: bool,
}

impl Default for PlayerConfig {
    /// Written out rather than derived, because `DsdMode` has no `Default` and
    /// should not get one: "the obvious default" is a question about delivery
    /// risk, not about the enum. [`DsdMode::Decimate`] is the only answer that
    /// is safe without knowing the device — the other two put a stream on the
    /// wire that is noise unless the DAC understands it.
    fn default() -> Self {
        Self {
            dsd: DsdMode::Decimate,
            // Off: today's behaviour, and the one that never interrupts a
            // mixed-rate queue.
            native_rate: false,
        }
    }
}

/// Handle to the running player actor. Dropping it stops the threads.
pub struct AudioPlayer {
    cmd_tx: Option<Sender<Command>>,
    library: Arc<Mutex<Arc<Library>>>,
    pump: Option<JoinHandle<()>>,
}

impl AudioPlayer {
    /// Spawn the actor. `make_sink` runs on the pump thread (so `K` need not be
    /// `Send`). `on_event` is called from the pump thread on every emitted
    /// event. `library` is the initial `id → path` map (swap later via
    /// [`set_library`](Self::set_library)).
    pub fn spawn<K, Mk, Ev>(make_sink: Mk, library: Arc<Library>, on_event: Ev) -> Self
    where
        K: Sink + 'static,
        Mk: FnOnce() -> anyhow::Result<K> + Send + 'static,
        Ev: Fn(Event) + Send + 'static,
    {
        Self::spawn_with(make_sink, library, on_event, PlayerConfig::default())
    }

    /// [`spawn`](Self::spawn) with an explicit [`PlayerConfig`].
    pub fn spawn_with<K, Mk, Ev>(
        make_sink: Mk,
        library: Arc<Library>,
        on_event: Ev,
        config: PlayerConfig,
    ) -> Self
    where
        K: Sink + 'static,
        Mk: FnOnce() -> anyhow::Result<K> + Send + 'static,
        Ev: Fn(Event) + Send + 'static,
    {
        let (cmd_tx, cmd_rx) = mpsc::channel::<Command>();
        let library = Arc::new(Mutex::new(library));
        let loader_lib = Arc::clone(&library);

        // 64 MiB: the pump owns a `Player` holding several `OwnedDecoder`
        // preload slots, and `OwnedDecoder` embeds the large by-value
        // `AnyDecoder` enum (~320 KiB — sized by its multichannel AAC / surround
        // Opus variants). Debug-build moves through the nested Player/Engine/Deck
        // construction multiply that well past the former 16 MiB; 64 MiB leaves
        // headroom as decoder variants grow. (Release move-elision needs far
        // less; see the `anydecoder-size-stack` note.)
        let pump = thread::Builder::new()
            .name("player-pump".into())
            .stack_size(64 * 1024 * 1024)
            .spawn(move || pump_thread(make_sink, cmd_rx, loader_lib, on_event, config))
            .expect("spawn pump thread");

        Self {
            cmd_tx: Some(cmd_tx),
            library,
            pump: Some(pump),
        }
    }

    /// Queue a command (fire-and-forget). No-op if the actor has stopped.
    pub fn send(&self, cmd: Command) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(cmd);
        }
    }

    /// Replace the library used by the loader to resolve `id → path`.
    pub fn set_library(&self, library: Arc<Library>) {
        *self.library.lock().expect("library mutex") = library;
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        // Disconnect the command channel FIRST (drop cmd_tx) so the pump loop
        // observes `Disconnected`, then joins. The pump only exits when the
        // channel is disconnected, so joining before dropping cmd_tx deadlocks.
        drop(self.cmd_tx.take());
        if let Some(h) = self.pump.take() {
            let _ = h.join();
        }
    }
}

/// Resolve one track id to a decoder, honouring the configured DSD delivery
/// mode.
///
/// `open_track_dsd` rather than `open_track` for *every* track, which is not a
/// behaviour change: the mode is only consulted inside the DSF/DFF arms, and
/// [`DsdMode::Decimate`] there is exactly what `open_track` does. A PCM file
/// cannot tell the difference, so there is no reason for two call sites that
/// have to be kept in step.
fn open_for(library: &Mutex<Arc<Library>>, id: u32, dsd: DsdMode) -> anyhow::Result<OwnedDecoder> {
    let lib = library.lock().expect("library mutex").clone();
    match lib.path_of(id) {
        Some(path) => open_track_dsd(path, dsd),
        None => Err(anyhow::anyhow!("no path for track id {id}")),
    }
}

/// The loader thread: `id → path → OwnedDecoder`, sent back to the pump.
fn loader_thread(
    req_rx: Receiver<u32>,
    res_tx: Sender<(u32, anyhow::Result<OwnedDecoder>)>,
    library: Arc<Mutex<Arc<Library>>>,
    dsd: DsdMode,
) {
    for id in req_rx {
        let opened = open_for(&library, id, dsd);
        if res_tx.send((id, opened)).is_err() {
            break; // pump gone
        }
    }
}

fn pump_thread<K, Mk, Ev>(
    make_sink: Mk,
    cmd_rx: Receiver<Command>,
    library: Arc<Mutex<Arc<Library>>>,
    on_event: Ev,
    config: PlayerConfig,
) where
    K: Sink + 'static,
    Mk: FnOnce() -> anyhow::Result<K>,
    Ev: Fn(Event),
{
    let sink = match make_sink() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("player: sink init failed: {e:#}");
            return;
        }
    };
    let rate = sink.stream_info().sample_rate;
    let deck = Deck::new(sink, Quality::Hq);
    let engine = Engine::new(deck, queue_for(Vec::new()));
    let mut player: ServicePlayer<K, OwnedDecoder> =
        Player::new(engine, u64::from(rate).saturating_mul(3)); // ~3 s prev threshold

    let (req_tx, req_rx) = mpsc::channel::<u32>();
    let (res_tx, res_rx) = mpsc::channel::<(u32, anyhow::Result<OwnedDecoder>)>();
    let loader = {
        let lib = Arc::clone(&library);
        // Same 64 MiB rationale as the pump: the loader builds an
        // `OwnedDecoder` (the big `AnyDecoder`) here, off the pump thread.
        thread::Builder::new()
            .name("player-loader".into())
            .stack_size(64 * 1024 * 1024)
            .spawn(move || loader_thread(req_rx, res_tx, lib, config.dsd))
            .expect("spawn loader thread")
    };

    // The last rate we asked the device to switch to, so a device that refuses
    // is not asked again every cycle.
    let mut switch_attempted: Option<u32> = None;

    // Consecutive failed opens, reset by any success. Bounds the skip-on-failure
    // walk below so a queue of entirely unplayable files terminates instead of
    // cycling forever.
    let mut failed_opens: usize = 0;
    // Ids whose open failed this session: consulted when the engine wants to
    // play one, so the queue steps over it instead of waiting for a decoder
    // that will never arrive.
    let mut failed_ids: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let mut seed: u64 = SEED_STEP;
    let mut last_tick = Instant::now();
    let tick_every = Duration::from_millis(125); // ~8 Hz
    let mut disconnected = false;

    loop {
        // 1. Drain commands.
        let mut changed = false;
        loop {
            match cmd_rx.try_recv() {
                Ok(cmd) => {
                    // A fresh context is a fresh chance: the user may have
                    // replaced or repaired a file since it last failed.
                    if matches!(cmd, Command::PlayContext { .. }) {
                        failed_ids.clear();
                        failed_opens = 0;
                    }
                    seed = seed.wrapping_add(SEED_STEP);
                    if let Err(e) = apply_command(&mut player, cmd, seed) {
                        eprintln!("player: command error: {e:?}");
                    }
                    changed = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }

        // 2. Install opened decoders; request whatever the engine now wants.
        loop {
            match res_rx.try_recv() {
                Ok((id, Ok(dec))) => {
                    failed_opens = 0;
                    if let Ok(Provided::Loaded) = player.provide(id, dec) {
                        changed = true;
                    }
                }
                Ok((id, Err(e))) => {
                    // Remember it; do not act yet. The engine opens the *next*
                    // track ahead of time for gapless playback, so this failure
                    // may be a preload while a perfectly good track is playing
                    // — advancing here would cut that track off mid-play. The
                    // skip happens below, only once the unplayable id is the
                    // track we are actually trying to play.
                    eprintln!("player: open track {id} failed: {e:#}");
                    failed_ids.insert(id);
                    changed = true;
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        while let Some(id) = player.poll_open() {
            let _ = req_tx.send(id);
        }

        // If the track we are trying to play is one we already failed to open,
        // move on. Without this the player sat on it forever — `now_playing`
        // pinned to the unplayable file, position frozen, the rest of the album
        // never reached, and only a line on stderr to say why. One corrupt or
        // unsupported file halted playback for good.
        //
        // The count is belt-and-braces. Today a cycle is already impossible —
        // once the queue rests `player.current()` is `None` and this block stops
        // firing — so the bound is defence against a future shape where a
        // current track persists while every open fails, not something a test
        // can currently show to be necessary. One pass over everything
        // attemptable (the context plus anything queued up next); any successful
        // open resets it.
        if let Some(cur) = player.current()
            && failed_ids.contains(&cur)
        {
            failed_opens += 1;
            let attempts =
                player.sequencer().source_len() + player.sequencer().upnext_iter().count() + 1;
            seed = seed.wrapping_add(SEED_STEP);
            let cmd = if failed_opens <= attempts {
                Command::Next
            } else {
                eprintln!("player: {failed_opens} consecutive unplayable track(s); stopping");
                Command::Stop
            };
            if let Err(e) = apply_command(&mut player, cmd, seed) {
                eprintln!("player: skipping unplayable track {cur}: {e:?}");
            }
            changed = true;
        }

        // 2b. Native-rate switching: put the device on the track's own rate
        //     before pumping.
        //
        // The deck does NOT switch the device rate by itself — `reopen_sink_at`
        // is a host call, and this actor is the host. Two reasons to make it:
        //
        //   * `PlayerConfig::native_rate`, which is what makes ordinary PCM
        //     bit-perfect (the deck reports `bit_perfect() == false` whenever it
        //     is resampling, and a 44.1 kHz album into a 48 kHz device always
        //     is);
        //   * `DsdMode::Dop` regardless of that flag. For PCM, resampling is a
        //     quality choice; for DoP it is the difference between music and
        //     noise, because a resampler interpolates *between* 24-bit words
        //     whose top byte is a `0x05`/`0xFA` marker and a DAC then sees no
        //     DSD at all. Shipping the DoP config without this switch would
        //     have been a footgun; the test asserting the carrier reaches the
        //     device is what caught it.
        //
        // Only attempted when the rates actually differ, which is what keeps
        // the cost where it belongs: consecutive tracks in an album share a
        // rate, so nothing is reopened and the gap-free handover is untouched.
        // A rate *change* does drop the preloads (`reopen_sink_at` resyncs the
        // deck and clears tracks primed against the old rate) — unavoidable,
        // since the hardware has to stop to change rate.
        //
        // `reopen_sink_at` resyncs to whatever rate the device ended at — an
        // exclusive sink that refuses keeps its previous rate — so a refusal
        // leaves the mismatch in place. `switch_attempted` stops that turning
        // into a reopen attempt every pump cycle.
        if config.native_rate || config.dsd == DsdMode::Dop {
            let track_rate = player.sample_rate();
            let device_rate = player.deck().sink().stream_info().sample_rate;
            if track_rate != 0 && track_rate != device_rate && switch_attempted != Some(track_rate)
            {
                switch_attempted = Some(track_rate);
                if let Err(e) = player.deck_mut().reopen_sink_at(track_rate) {
                    let what = if config.dsd == DsdMode::Dop {
                        "DoP carrier (resampling it is noise, not a quality loss)"
                    } else {
                        "track rate (the deck will resample instead)"
                    };
                    eprintln!("player: device refused {track_rate} Hz as the {what}: {e:?}");
                }
            }
        }

        // 3. Pump one block (paced by the real sink's backpressure; NullSink
        //    returns immediately, so tests run briefly then drop the actor).
        let progress = match player.pump() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("player: pump error: {e:?}");
                Progress::Idle
            }
        };
        if matches!(progress, Progress::TrackChanged | Progress::Ended) {
            changed = true;
        }

        // 4. Emit throttled state (immediately on change, else ~8 Hz).
        if changed || last_tick.elapsed() >= tick_every {
            on_event(Event::Tick(project_tick(&player)));
            on_event(Event::Queue(project_queue(&player)));
            last_tick = Instant::now();
        }

        // 5. Shutdown / idle pacing. The command channel disconnects only when
        //    the AudioPlayer handle is dropped — that IS the shutdown signal.
        //    Exit immediately rather than waiting for `!is_active()`: an active
        //    track would otherwise extend the join in `Drop` by the whole
        //    remaining playback (real-time-paced under CpalSink), and Repeat
        //    modes never become inactive, so the join would block forever.
        if disconnected {
            break;
        }
        if matches!(progress, Progress::Idle) {
            thread::sleep(Duration::from_millis(3));
        }
    }

    drop(req_tx); // stop the loader
    let _ = loader.join();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{NullSink, ReopenSink};
    use soul_audio_core::Decoder;
    use std::path::PathBuf;
    use std::sync::mpsc::RecvTimeoutError;

    fn wav(rate: u32, frames: u32) -> Vec<u8> {
        // Minimal stereo-16-bit WAV writer (same as library.rs tests).
        let channels: u16 = 2;
        let block_align = channels * 2;
        let byte_rate = rate * u32::from(block_align);
        let data_len = frames * u32::from(block_align);
        let mut v = Vec::new();
        v.extend_from_slice(b"RIFF");
        v.extend_from_slice(&(36 + data_len).to_le_bytes());
        v.extend_from_slice(b"WAVE");
        v.extend_from_slice(b"fmt ");
        v.extend_from_slice(&16u32.to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&channels.to_le_bytes());
        v.extend_from_slice(&rate.to_le_bytes());
        v.extend_from_slice(&byte_rate.to_le_bytes());
        v.extend_from_slice(&block_align.to_le_bytes());
        v.extend_from_slice(&16u16.to_le_bytes());
        v.extend_from_slice(b"data");
        v.extend_from_slice(&data_len.to_le_bytes());
        v.resize(v.len() + data_len as usize, 0);
        v
    }

    fn fixture_library(dir: &PathBuf) -> Arc<Library> {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("a.wav"), wav(48_000, 96_000)).unwrap(); // 2 s
        std::fs::write(dir.join("b.wav"), wav(48_000, 96_000)).unwrap();
        Arc::new(Library::scan(dir).unwrap())
    }

    #[test]
    fn actor_plays_context_and_emits_now_playing() {
        let dir = std::env::temp_dir().join(format!("sas_actor_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = fixture_library(&dir);

        let (ev_tx, ev_rx) = mpsc::channel::<Event>();
        let player = AudioPlayer::spawn(
            || Ok(NullSink::new(48_000, 2)),
            Arc::clone(&lib),
            move |ev| {
                let _ = ev_tx.send(ev);
            },
        );

        player.send(Command::PlayContext {
            ids: vec![0, 1],
            start: 0,
        });

        // Wait (bounded) for a Tick showing track 0 playing.
        let deadline = Duration::from_secs(5);
        let mut saw_playing = false;
        loop {
            match ev_rx.recv_timeout(deadline) {
                Ok(Event::Tick(t)) => {
                    if t.now_playing_id == Some(0) && t.state == crate::types::PlayState::Playing {
                        saw_playing = true;
                        break;
                    }
                }
                Ok(Event::Queue(_)) => {}
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
            }
        }
        assert!(saw_playing, "never observed track 0 playing");

        drop(player); // clean shutdown (joins threads)
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn drop_returns_promptly_even_while_repeat_all_plays() {
        let dir = std::env::temp_dir().join(format!("sas_actor_drop_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = fixture_library(&dir);

        let (ev_tx, ev_rx) = mpsc::channel::<Event>();
        let player = AudioPlayer::spawn(
            || Ok(NullSink::new(48_000, 2)),
            Arc::clone(&lib),
            move |ev| {
                let _ = ev_tx.send(ev);
            },
        );

        // Repeat::All means the player never becomes inactive on its own;
        // dropping the handle must still shut the pump down promptly.
        // (Regression: the old shutdown condition also required `!is_active()`
        // so `Drop`'s join blocked forever while repeat playback was active.)
        player.send(Command::SetRepeat(crate::types::RepeatMode::All));
        player.send(Command::PlayContext {
            ids: vec![0, 1],
            start: 0,
        });

        // Wait until a Tick shows track 0 playing (loader round-trip done).
        let mut saw_playing = false;
        let deadline = Duration::from_secs(5);
        loop {
            match ev_rx.recv_timeout(deadline) {
                Ok(Event::Tick(t)) => {
                    if t.now_playing_id == Some(0) && t.state == crate::types::PlayState::Playing {
                        saw_playing = true;
                        break;
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        assert!(saw_playing, "never observed track 0 playing");

        // Drop on a helper thread: the join must return promptly, not block
        // on Repeat::All playback that would otherwise never end.
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let dropper = std::thread::spawn(move || {
            drop(player);
            let _ = done_tx.send(());
        });
        assert!(
            done_rx.recv_timeout(Duration::from_secs(5)).is_ok(),
            "drop(player) blocked: pump thread did not exit while repeat playback was active"
        );
        let _ = dropper.join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One unplayable file in a queue must not halt playback.
    ///
    /// Before the skip, the player sat on it forever: `now_playing` pinned to
    /// the bad id, position frozen, the rest of the album unreachable, and only
    /// a line on stderr. Measured sequence was `[Some(0), Some(1)]` and then
    /// nothing for as long as the test waited.
    #[test]
    fn an_unplayable_track_is_skipped_not_stalled_on() {
        let dir = std::env::temp_dir().join(format!("sas_actor_bad_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Scan order is sorted, so a/b/c are ids 0/1/2.
        std::fs::write(dir.join("a.wav"), wav(48_000, 48_000)).unwrap(); // 1 s
        std::fs::write(dir.join("b.wav"), b"NOT A WAV AT ALL").unwrap(); // unopenable
        std::fs::write(dir.join("c.wav"), wav(48_000, 48_000)).unwrap();
        let lib = Arc::new(Library::scan(&dir).unwrap());
        assert_eq!(
            lib.tracks.len(),
            3,
            "fixture library should hold three files"
        );

        let (ev_tx, ev_rx) = mpsc::channel::<Event>();
        let player = AudioPlayer::spawn(
            || Ok(NullSink::new(48_000, 2)),
            Arc::clone(&lib),
            move |ev| {
                let _ = ev_tx.send(ev);
            },
        );
        player.send(Command::PlayContext {
            ids: vec![0, 1, 2],
            start: 0,
        });

        let start = Instant::now();
        let mut reached_track_2 = false;
        while start.elapsed() < Duration::from_secs(10) {
            match ev_rx.recv_timeout(Duration::from_millis(500)) {
                Ok(Event::Tick(t)) => {
                    if t.now_playing_id == Some(2) {
                        reached_track_2 = true;
                        break;
                    }
                }
                Ok(Event::Queue(_)) => {}
                Err(_) => break,
            }
        }
        assert!(
            reached_track_2,
            "the queue never got past the unplayable track — it stalled"
        );

        drop(player);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A queue of *entirely* unplayable files must come to rest, with
    /// repeat-all on, and dropping the actor must still return promptly.
    ///
    /// Honest about what this does and does not prove: it passes with the skip's
    /// bound deleted, because once the queue rests `player.current()` is `None`
    /// and the skip simply stops firing — no cycle is reachable in this shape.
    /// So it is a guard on the *user-visible* property (an unplayable album does
    /// not leave the player churning or un-droppable), not a demonstration that
    /// the bound is load-bearing. Tried and rejected: asserting `Stopped`
    /// instead of "no track" (a stalled player reports `Stopped` too), and
    /// running without repeat (a `Next` past the end stops by itself).
    #[test]
    fn a_wholly_unplayable_queue_stops_instead_of_cycling() {
        let dir = std::env::temp_dir().join(format!("sas_actor_allbad_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for n in ["a.wav", "b.wav", "c.wav"] {
            std::fs::write(dir.join(n), b"NOT AUDIO").unwrap();
        }
        let lib = Arc::new(Library::scan(&dir).unwrap());

        let (ev_tx, ev_rx) = mpsc::channel::<Event>();
        let player = AudioPlayer::spawn(
            || Ok(NullSink::new(48_000, 2)),
            Arc::clone(&lib),
            move |ev| {
                let _ = ev_tx.send(ev);
            },
        );
        player.send(Command::SetRepeat(crate::types::RepeatMode::All));
        player.send(Command::PlayContext {
            ids: vec![0, 1, 2],
            start: 0,
        });

        // Settle, then assert it has come to rest rather than churning.
        let start = Instant::now();
        let mut last_stopped = false;
        while start.elapsed() < Duration::from_secs(10) {
            match ev_rx.recv_timeout(Duration::from_millis(500)) {
                Ok(Event::Tick(t)) => {
                    last_stopped =
                        t.now_playing_id.is_none() || t.state == crate::types::PlayState::Stopped;
                    if last_stopped {
                        break;
                    }
                }
                Ok(Event::Queue(_)) => {}
                Err(_) => break,
            }
        }
        assert!(
            last_stopped,
            "an all-unplayable queue with repeat-all never came to rest — the \
             skip is cycling instead of being bounded"
        );

        drop(player); // must also not hang
        let _ = std::fs::remove_dir_all(&dir);
    }
    // ---- DSD delivery-mode fixtures ------------------------------------------

    /// The committed DSD64 fixture: DoP carrier 176.4 kHz (2.8224 MHz / 16),
    /// decimated PCM rate 44.1 kHz.
    const DSD_FIXTURE: &str = "tone.dsf";

    fn workspace_testdata(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../testdata")
            .join(name)
    }

    /// A one-track library holding the DSD fixture.
    fn dsd_library(dir: &PathBuf) -> Arc<Library> {
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).unwrap();
        let src = workspace_testdata(DSD_FIXTURE);
        assert!(
            src.is_file(),
            "fixture {} is missing — this test's premise is that we ship it",
            src.display()
        );
        std::fs::copy(&src, dir.join(DSD_FIXTURE)).unwrap();
        let lib = Arc::new(Library::scan(dir).unwrap());
        assert_eq!(
            lib.tracks.len(),
            1,
            "the DSD fixture must be scannable, or this proves nothing about \
             delivery mode"
        );
        lib
    }

    /// Run `f` on a 64 MiB-stack thread.
    ///
    /// `open_for` builds an `OwnedDecoder`, which embeds the large by-value
    /// `AnyDecoder` — the same reason the pump and loader threads get 64 MiB.
    /// Calling it straight from a test thread overflows the default stack and
    /// **aborts the whole test process** rather than failing one test.
    fn on_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(f)
            .expect("spawn big-stack thread")
            .join()
            .expect("big-stack thread panicked")
    }

    /// Block (bounded) until a `Tick` shows track 0 actually **decoding**:
    /// selected *and* past position zero.
    ///
    /// Waiting on `now_playing_id` alone races the load — it comes from the
    /// sequencer and is set the moment the context is, before the loader has
    /// opened anything. Reading the sink's reopen log at that point finds it
    /// empty for a reason that has nothing to do with the behaviour under test.
    fn wait_until_decoding(ev_rx: &Receiver<Event>) -> bool {
        let deadline = Duration::from_secs(10);
        let start = Instant::now();
        while start.elapsed() < deadline {
            match ev_rx.recv_timeout(Duration::from_millis(250)) {
                Ok(Event::Tick(t)) if t.now_playing_id == Some(0) && t.position_secs > 0.0 => {
                    return true;
                }
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return false,
            }
        }
        false
    }

    /// Play the DSD fixture under `config` and return every rate the device was
    /// asked to reopen at.
    fn dop_reopen_rates(tag: &str, config: Option<PlayerConfig>) -> Vec<u32> {
        let dir = std::env::temp_dir().join(format!("sas_{tag}_{}", std::process::id()));
        let lib = dsd_library(&dir);
        let (sink, reopens) = ReopenSink::new(48_000, 2);
        let (ev_tx, ev_rx) = mpsc::channel::<Event>();
        let on_event = move |ev| {
            let _ = ev_tx.send(ev);
        };
        let player = match config {
            Some(c) => AudioPlayer::spawn_with(move || Ok(sink), Arc::clone(&lib), on_event, c),
            None => AudioPlayer::spawn(move || Ok(sink), Arc::clone(&lib), on_event),
        };
        player.send(Command::PlayContext {
            ids: vec![0],
            start: 0,
        });
        assert!(
            wait_until_decoding(&ev_rx),
            "{tag}: the DSD track never started decoding"
        );
        let seen = reopens.lock().expect("reopen log").clone();
        drop(player);
        let _ = std::fs::remove_dir_all(&dir);
        seen
    }

    /// The configured mode reaches the open and decides the rate the track
    /// presents itself at: the DoP **carrier** versus the decimated PCM rate.
    /// This is the unit the rest of the chain hangs off — a DoP decoder
    /// reporting the carrier is what lets the deck's existing rate machinery ask
    /// the device for the right thing with no DoP-specific code in the engine.
    #[test]
    fn the_configured_dsd_mode_decides_how_a_dsd_track_is_opened() {
        let dir = std::env::temp_dir().join(format!("sas_dsdmode_{}", std::process::id()));
        let lib = dsd_library(&dir);

        for (mode, want_rate) in [(DsdMode::Decimate, 44_100), (DsdMode::Dop, 176_400)] {
            let lib = Arc::clone(&lib);
            let got = on_big_stack(move || {
                open_for(&Mutex::new(lib), 0, mode)
                    .map(|d| d.stream_info().sample_rate)
                    .map_err(|e| format!("{e:#}"))
            });
            assert_eq!(
                got,
                Ok(want_rate),
                "{mode:?} should present the track at {want_rate} Hz"
            );
        }

        // Native is not this seam: not PCM at all, so the open must refuse
        // rather than hand the deck something it would treat as samples.
        let lib2 = Arc::clone(&lib);
        assert!(
            on_big_stack(move || open_for(&Mutex::new(lib2), 0, DsdMode::Native).is_err()),
            "DsdMode::Native must be refused at open"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A PCM track is unaffected by the mode — the reason the loader can use one
    /// call site instead of two that must be kept in step.
    #[test]
    fn a_pcm_track_ignores_the_dsd_mode() {
        let dir = std::env::temp_dir().join(format!("sas_dsdpcm_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = fixture_library(&dir);
        let rates: Vec<u32> = [DsdMode::Decimate, DsdMode::Dop]
            .into_iter()
            .map(|m| {
                let lib = Arc::clone(&lib);
                on_big_stack(move || {
                    open_for(&Mutex::new(lib), 0, m)
                        .expect("open PCM")
                        .stream_info()
                        .sample_rate
                })
            })
            .collect();
        assert_eq!(
            rates,
            vec![48_000, 48_000],
            "a WAV cannot tell DSD delivery modes apart"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// End to end: spawning with `DsdMode::Dop` drives the **device** at the DoP
    /// carrier rate.
    ///
    /// Asserted through the sink's own reopen log, because that is the only
    /// thing that matters for DoP — the words are DSD only if the carrier rate
    /// reaches the hardware. The deck does not switch rates on its own
    /// (`reopen_sink_at` is a host call), so without the actor making it this
    /// config would hand carrier words to a 48 kHz device, which is noise.
    #[test]
    fn spawning_with_dop_drives_the_device_at_the_carrier_rate() {
        let seen = dop_reopen_rates(
            "dopcarrier",
            Some(PlayerConfig {
                dsd: DsdMode::Dop,
                // Left off deliberately: DoP must switch the device regardless,
                // so this also pins that the DoP path does not depend on the
                // general native-rate flag being set.
                native_rate: false,
            }),
        );
        assert!(
            seen.contains(&176_400),
            "the device was never driven at the 176.4 kHz DoP carrier; reopen \
             requests were {seen:?} — a DoP stream at any other rate is noise"
        );
    }

    /// The default config decimates instead, leaving the device at a rate any
    /// DAC can take. With the test above, this pins that the **config** decides
    /// — not the file, and not a default that happens to match.
    #[test]
    fn the_default_config_decimates_dsd_instead() {
        let seen = dop_reopen_rates("dopdefault", None);
        assert!(
            !seen.contains(&176_400),
            "the default config put a DoP carrier on the device: {seen:?}"
        );
    }
    /// A one-track PCM library at `rate`, so a test can put a device and a track
    /// at deliberately different rates.
    fn pcm_library(dir: &PathBuf, rate: u32) -> Arc<Library> {
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("a.wav"), wav(rate, rate * 2)).unwrap(); // 2 s
        Arc::new(Library::scan(dir).unwrap())
    }

    /// Play a one-track PCM library at `track_rate` on a device opened at
    /// `device_rate`, and return every rate the device was asked to reopen at.
    fn pcm_reopen_rates(
        tag: &str,
        track_rate: u32,
        device_rate: u32,
        config: PlayerConfig,
    ) -> Vec<u32> {
        let dir = std::env::temp_dir().join(format!("sas_{tag}_{}", std::process::id()));
        let lib = pcm_library(&dir, track_rate);
        let (sink, reopens) = ReopenSink::new(device_rate, 2);
        let (ev_tx, ev_rx) = mpsc::channel::<Event>();
        let player = AudioPlayer::spawn_with(
            move || Ok(sink),
            Arc::clone(&lib),
            move |ev| {
                let _ = ev_tx.send(ev);
            },
            config,
        );
        player.send(Command::PlayContext {
            ids: vec![0],
            start: 0,
        });
        assert!(
            wait_until_decoding(&ev_rx),
            "{tag}: the track never started decoding"
        );
        let seen = reopens.lock().expect("reopen log").clone();
        drop(player);
        let _ = std::fs::remove_dir_all(&dir);
        seen
    }

    /// With `native_rate`, a 44.1 kHz track moves a 48 kHz device to 44.1 kHz —
    /// which is what takes the resampler out of the path and lets the deck
    /// report the output as bit-perfect.
    #[test]
    fn native_rate_moves_the_device_to_the_tracks_rate() {
        let seen = pcm_reopen_rates(
            "nativeon",
            44_100,
            48_000,
            PlayerConfig {
                native_rate: true,
                ..PlayerConfig::default()
            },
        );
        assert!(
            seen.contains(&44_100),
            "the device was never moved to the track's 44.1 kHz; reopen \
             requests were {seen:?}"
        );
    }

    /// Without it — the default — the device is left where it is and the deck
    /// resamples into it. Pins that the flag is what decides, not the rates.
    #[test]
    fn without_native_rate_the_device_is_left_alone() {
        let seen = pcm_reopen_rates("nativeoff", 44_100, 48_000, PlayerConfig::default());
        assert!(
            seen.is_empty(),
            "the default config reopened the device: {seen:?} — it should leave \
             the device alone and let the deck resample"
        );
    }

    /// **The assertion that makes `native_rate` safe to turn on**: when the
    /// track and the device already agree, nothing is reopened.
    ///
    /// A reopen resyncs the deck and drops tracks primed against the old rate,
    /// so if it fired on every track it would break the gap-free handover
    /// throughout an album. Because consecutive tracks of an album share a rate,
    /// the switch is attempted only at a genuine rate *change*, and the cost
    /// falls on mixed-rate queues alone.
    #[test]
    fn native_rate_does_not_touch_the_device_when_the_rates_already_agree() {
        let seen = pcm_reopen_rates(
            "nativesame",
            48_000,
            48_000,
            PlayerConfig {
                native_rate: true,
                ..PlayerConfig::default()
            },
        );
        assert!(
            seen.is_empty(),
            "a track already at the device's rate caused a reopen ({seen:?}) — \
             that would drop the preloads and break gapless inside an album"
        );
    }
}
