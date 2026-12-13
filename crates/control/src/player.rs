use soul_audio_core::{Deck, DeckError, DeckState, Progress, SeekableDecoder, Sink};
use soul_audio_engine::{Engine, Provided};
use soul_audio_queue::{Context, QueueBuf, Repeat, StopAfter, TwoLevelQueue};
// Park/restore (`snapshot`/`restore`) ride on the queue's persistable `Snapshot`, which is
// `alloc`-gated; so is this crate's `alloc` feature, which forwards it.
#[cfg(feature = "alloc")]
use soul_audio_queue::{RestoreError, Snapshot};

/// The full queue type the [`Player`] drives.
type Queue<C, Up, Hist> = TwoLevelQueue<C, Up, Hist>;

/// A portable playback controller over an [`Engine`] + [`TwoLevelQueue`].
///
/// Generic so the desktop (cpal sink, alloc backings) and the DAP (DMA sink,
/// heapless backings) share one implementation. Holds the one driver-layer policy
/// the queue design deferred: the `prev` restart threshold (§ [`Player::prev`]).
pub struct Player<K, D, C, Up, Hist, const PRELOAD: usize>
where
    K: Sink,
    D: SeekableDecoder,
    C: Context,
    Up: QueueBuf<C::Handle>,
    Hist: QueueBuf<(C::Handle, usize)>,
{
    engine: Engine<K, D, Queue<C, Up, Hist>, PRELOAD>,
    /// If the current track is past this many **milliseconds**, `prev` restarts
    /// it instead of stepping back (the ~3-second rule).
    ///
    /// Stored as a duration (ms), not frames, so `prev` converts it to a frame
    /// count against the CURRENT track's source rate at call time. A fixed frame
    /// count baked at one representative rate is wrong for every track at a
    /// different rate (e.g. a 96 kHz track on a 48 kHz device restarts after
    /// 1.5 s, not 3), which is why this was left rate-dependent before.
    prev_restart_ms: u64,
}

impl<K, D, C, Up, Hist, const PRELOAD: usize> Player<K, D, C, Up, Hist, PRELOAD>
where
    K: Sink,
    D: SeekableDecoder,
    C: Context,
    Up: QueueBuf<C::Handle>,
    Hist: QueueBuf<(C::Handle, usize)>,
{
    /// Wrap a fully-built `engine` (deck + an initial, possibly empty
    /// `TwoLevelQueue`). `prev_restart_ms` is the prev-restart threshold in
    /// MILLISECONDS (the ~3 s rule is `3000`); `prev` converts it to frames at
    /// the current track's source rate, so it is correct across a mixed-rate
    /// library.
    pub fn new(engine: Engine<K, D, Queue<C, Up, Hist>, PRELOAD>, prev_restart_ms: u64) -> Self {
        Self {
            engine,
            prev_restart_ms,
        }
    }

    // --- driving (delegates the driver loop) -------------------------------

    /// The next handle to open off-thread, if any.
    pub fn poll_open(&mut self) -> Option<C::Handle> {
        self.engine.poll_open()
    }

    /// Install an opened decoder for `handle`.
    pub fn provide(&mut self, handle: C::Handle, decoder: D) -> Result<Provided, DeckError> {
        self.engine.provide(handle, decoder)
    }

    /// [`provide`](Self::provide) with this track's own ReplayGain (dB), so a gapless
    /// swap plays the new track's first block at the right gain instead of inheriting
    /// the outgoing track's deck-wide gain for a block (see
    /// [`Engine::provide_with_gain`]). The gain travels with the deck slot.
    pub fn provide_with_gain(
        &mut self,
        handle: C::Handle,
        decoder: D,
        gain_db: f32,
    ) -> Result<Provided, DeckError> {
        self.engine.provide_with_gain(handle, decoder, gain_db)
    }

    /// The off-thread open of `handle` FAILED: clear its pending-open latch so
    /// the driver can request the next track (see [`Engine::abandon_open`]).
    pub fn abandon_open(&mut self, handle: C::Handle) {
        self.engine.abandon_open(handle);
    }

    /// Produce one block of audio.
    pub fn pump(&mut self) -> Result<Progress, DeckError> {
        self.engine.pump()
    }

    // --- transport ---------------------------------------------------------

    /// Resume playback.
    pub fn play(&mut self) {
        self.engine.play();
    }

    /// Pause (retains position).
    pub fn pause(&mut self) {
        self.engine.pause();
    }

    /// Stop and disarm.
    pub fn stop(&mut self) {
        self.engine.stop();
    }

    /// Toggle play/pause based on the current deck state.
    pub fn toggle_play(&mut self) {
        if self.engine.state() == DeckState::Playing {
            self.engine.pause();
        } else {
            self.engine.play();
        }
    }

    /// Set the volume (ramped), `0.0..=1.0`.
    pub fn set_volume(&mut self, volume: f32) {
        self.engine.set_volume(volume);
    }

    /// The volume being applied — what a UI should display. Not necessarily the
    /// last value passed to [`set_volume`](Self::set_volume): out-of-range
    /// values are clamped and NaN is refused.
    #[must_use]
    pub fn volume(&self) -> f32 {
        self.engine.volume()
    }

    /// Seek the current track to per-channel `frame`.
    ///
    /// # Errors
    /// Propagates [`DeckError`].
    pub fn seek_frames(&mut self, frame: u64) -> Result<u64, DeckError> {
        self.engine.seek(frame)
    }

    /// Replace the source context and start at `start`, then arm + play.
    pub fn set_source(&mut self, ctx: C, start: usize) {
        self.engine.sequencer_mut().set_source(ctx, start);
        self.engine.rearm();
        self.engine.play();
    }

    /// Capture the current queue as a portable [`Snapshot`] (position, shuffle seed, repeat,
    /// Up-Next, AND the `prev` history log), tagged with the app's opaque `context_id`. The
    /// source context itself is app-owned, so the caller pairs this with the context's handles
    /// to [`restore`](Self::restore) later. The one primitive a head needs to PARK a context
    /// (e.g. before a radio continuation) so it can be resumed exactly, prev-history and all.
    #[cfg(feature = "alloc")]
    #[must_use]
    pub fn snapshot(&self, context_id: u64) -> Snapshot<C::Handle> {
        self.engine.sequencer().snapshot(context_id)
    }

    /// Restore a parked [`Snapshot`] onto `ctx` (the context whose handles it was taken over),
    /// reusing the live queue's buffers, then arm + play. Unlike [`set_source`](Self::set_source),
    /// this brings back the `prev` history log, so stepping back afterwards walks the tracks
    /// that were actually visited before the context was parked. The resume half of the
    /// park/restore pair (see [`snapshot`](Self::snapshot)).
    ///
    /// # Errors
    /// Propagates [`RestoreError`] if the snapshot does not fit `ctx` (position out of range or
    /// Up-Next/history over the backing's capacity).
    #[cfg(feature = "alloc")]
    pub fn restore(&mut self, ctx: C, snap: &Snapshot<C::Handle>) -> Result<(), RestoreError> {
        self.engine.sequencer_mut().restore_in_place(ctx, snap)?;
        self.engine.rearm();
        self.engine.play();
        Ok(())
    }

    /// Skip to the next track. No-op at the end of a Normal queue.
    ///
    /// # Errors
    /// Propagates [`DeckError`].
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<(), DeckError> {
        self.engine.next()
    }

    /// Previous with the ~3-second rule: if the current track is past
    /// `prev_restart_ms`, restart it; otherwise step to the previous track.
    /// The threshold is converted to frames against the CURRENT track's source
    /// rate (the same timeline `position_frames` is in), so the wall-clock feel
    /// is the intended ~3 s regardless of the device rate or a track whose rate
    /// differs from it. With no current track, `sample_rate()` is 0 so the
    /// threshold is 0 and `prev` always steps back.
    ///
    /// # Errors
    /// Propagates [`DeckError`].
    pub fn prev(&mut self) -> Result<(), DeckError> {
        let threshold_frames =
            u64::from(self.engine.deck().sample_rate()).saturating_mul(self.prev_restart_ms) / 1000;
        if self.engine.deck().position_frames() > threshold_frames {
            self.engine.seek(0)?;
            Ok(())
        } else {
            self.engine.prev()
        }
    }

    /// Jump to source position `natural_index`.
    ///
    /// # Errors
    /// Propagates [`DeckError`].
    pub fn goto(&mut self, natural_index: usize) -> Result<(), DeckError> {
        self.engine.goto(natural_index)
    }

    /// "Play Next" — insert `handle` at the front of the Up-Next queue.
    ///
    /// # Errors
    /// Returns the queue-full error when the bounded backing is full.
    pub fn play_next(&mut self, handle: C::Handle) -> Result<(), soul_audio_queue::Full> {
        self.engine.sequencer_mut().play_next(handle)
    }

    /// "Add to Queue" — append `handle` to the Up-Next queue.
    ///
    /// # Errors
    /// Returns the queue-full error when the bounded backing is full.
    pub fn enqueue(&mut self, handle: C::Handle) -> Result<(), soul_audio_queue::Full> {
        self.engine.sequencer_mut().enqueue(handle)
    }

    /// Clear the Up-Next queue.
    pub fn clear_queue(&mut self) {
        self.engine.sequencer_mut().clear_upnext();
    }

    /// Remove the manually queued track at `index`; returns the removed handle (or
    /// `None` if out of range). The engine re-primes on the next pump if the
    /// removal changed what plays next.
    pub fn remove_from_queue(&mut self, index: usize) -> Option<C::Handle> {
        self.engine.sequencer_mut().remove_upnext(index)
    }

    /// Reorder the Up-Next queue: move the item at `from` to `to`. Returns whether
    /// both indices were in range. The engine re-primes on the next pump if the
    /// front of the queue changed.
    pub fn move_in_queue(&mut self, from: usize, to: usize) -> bool {
        self.engine.sequencer_mut().move_upnext(from, to)
    }

    /// Play the upcoming row at 1-based offset `k` now — the "click an Up-Next row
    /// to skip straight to it" jump — consuming the rows above it, and ensure
    /// playback is running. The engine reconciles the out-of-band current change on
    /// the next pump. Returns the new current, or `None` if `k` is out of range.
    pub fn play_upcoming(&mut self, k: usize) -> Option<C::Handle> {
        let h = self.engine.sequencer_mut().play_upcoming(k);
        if h.is_some() {
            self.engine.play();
        }
        h
    }

    /// Turn shuffle on (with `seed`) or off, keeping the current track.
    pub fn set_shuffle(&mut self, on: bool, seed: u64) {
        self.engine.sequencer_mut().set_shuffle(on, seed);
    }

    /// Set the repeat mode.
    pub fn set_repeat(&mut self, repeat: Repeat) {
        self.engine.sequencer_mut().set_repeat(repeat);
    }

    /// Set the one-shot stop request.
    pub fn set_stop_after(&mut self, stop_after: StopAfter) {
        self.engine.sequencer_mut().set_stop_after(stop_after);
    }

    /// Apply a high-level [`Command`](crate::Command). Queue-full errors from
    /// `PlayNext`/`Enqueue` are ignored (the bounded backing rejected the add);
    /// deck errors propagate.
    ///
    /// # Errors
    /// Propagates [`DeckError`] from transport commands.
    pub fn apply(&mut self, cmd: crate::Command<C>) -> Result<(), DeckError> {
        use crate::Command::*;
        match cmd {
            PlayContext { ctx, start } => self.set_source(ctx, start),
            TogglePlay => self.toggle_play(),
            Play => self.play(),
            Pause => self.pause(),
            Stop => self.stop(),
            Next => self.next()?,
            Prev => self.prev()?,
            SeekFrames(f) => {
                self.seek_frames(f)?;
            }
            SetVolume(v) => self.set_volume(v),
            PlayNext(h) => {
                let _ = self.play_next(h);
            }
            Enqueue(h) => {
                let _ = self.enqueue(h);
            }
            ClearQueue => self.clear_queue(),
            RemoveFromQueue(i) => {
                let _ = self.remove_from_queue(i);
            }
            MoveInQueue { from, to } => {
                let _ = self.move_in_queue(from, to);
            }
            PlayUpcoming(k) => {
                let _ = self.play_upcoming(k);
            }
            SetShuffle { on, seed } => self.set_shuffle(on, seed),
            SetRepeat(r) => self.set_repeat(r),
            SetStopAfter(s) => self.set_stop_after(s),
            Goto(pos) => self.goto(pos)?,
        }
        Ok(())
    }

    // --- state getters -----------------------------------------------------

    /// The current track handle, if any.
    #[must_use]
    pub fn current(&self) -> Option<C::Handle> {
        self.engine.current()
    }

    /// Transport state.
    #[must_use]
    pub fn state(&self) -> DeckState {
        self.engine.state()
    }

    /// Whether the player still wants tracks playing.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.engine.is_active()
    }

    /// Current per-channel position in frames.
    #[must_use]
    pub fn position_frames(&self) -> u64 {
        self.engine.deck().position_frames()
    }

    /// Current track duration in frames, if known.
    #[must_use]
    pub fn duration_frames(&self) -> Option<u64> {
        self.engine.deck().duration_frames()
    }

    /// The current track's source sample rate (for frame↔seconds).
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.engine.deck().sample_rate()
    }

    /// The shuffle state.
    #[must_use]
    pub fn is_shuffled(&self) -> bool {
        self.engine.sequencer().is_shuffled()
    }

    /// The repeat mode.
    #[must_use]
    pub fn repeat(&self) -> Repeat {
        self.engine.sequencer().repeat()
    }

    /// Read-only access to the queue (Up-Next iteration, `pos`/`source_len`,
    /// `snapshot`, etc.). No `_mut` — mutation goes through the intent methods.
    #[must_use]
    pub fn sequencer(&self) -> &Queue<C, Up, Hist> {
        self.engine.sequencer()
    }

    /// Escape hatch: the underlying deck (position/duration/sink queries).
    #[must_use]
    pub fn deck(&self) -> &Deck<K, D, PRELOAD> {
        self.engine.deck()
    }

    /// Escape hatch: mutable deck (e.g. `sink_mut().flush()`).
    pub fn deck_mut(&mut self) -> &mut Deck<K, D, PRELOAD> {
        self.engine.deck_mut()
    }
}

// --- test harness reused by Tasks 3–5 --------------------------------------

#[cfg(test)]
pub(crate) mod testkit {
    use super::*;
    use soul_audio_core::{DecodeError, Decoder, Quality, SampleFormat, SinkError, StreamInfo};
    use soul_audio_queue::SliceContext;

    extern crate alloc;
    use alloc::vec::Vec;
    use heapless::Deque; // bounded test backings; the heapless QueueBuf impl is never feature-gated

    pub const RATE: u32 = 48_000;
    pub const FRAMES: u64 = 400;

    pub struct ConstDecoder {
        pub value: i32,
        pub frames: u64,
        pub pos: u64,
        pub rate: u32,
    }
    impl Decoder for ConstDecoder {
        fn stream_info(&self) -> StreamInfo {
            StreamInfo {
                sample_rate: self.rate,
                channels: 1,
                format: SampleFormat::Int { bits: 16 },
            }
        }
        fn decode_into(&mut self, out: &mut [i32]) -> Result<usize, DecodeError> {
            let want = (out.len() as u64).min(self.frames - self.pos) as usize;
            out[..want].fill(self.value);
            self.pos += want as u64;
            Ok(want)
        }
    }
    impl SeekableDecoder for ConstDecoder {
        fn seek_to(&mut self, s: u64) -> Result<u64, DecodeError> {
            self.pos = s.min(self.frames);
            Ok(self.pos)
        }
        fn total_frames(&self) -> Option<u64> {
            Some(self.frames)
        }
    }

    pub struct MockSink {
        pub written: Vec<i32>,
    }
    impl Sink for MockSink {
        fn stream_info(&self) -> StreamInfo {
            StreamInfo {
                sample_rate: RATE,
                channels: 1,
                format: SampleFormat::Int { bits: 24 },
            }
        }
        fn write(&mut self, f: &[i32]) -> Result<(), SinkError> {
            self.written.extend_from_slice(f);
            Ok(())
        }
        fn flush(&mut self) -> Result<(), SinkError> {
            Ok(())
        }
    }

    pub fn decoder_for(id: u32) -> ConstDecoder {
        ConstDecoder {
            value: (id as i32 + 1) * 100,
            frames: FRAMES,
            pos: 0,
            rate: RATE,
        }
    }
    /// A long track at an explicit source rate, for the prev-restart rate-awareness test.
    pub fn decoder_at_rate(id: u32, rate: u32, frames: u64) -> ConstDecoder {
        ConstDecoder {
            value: (id as i32 + 1) * 100,
            frames,
            pos: 0,
            rate,
        }
    }
    pub fn sample_of(id: u32) -> i32 {
        ((id as i32 + 1) * 100) << 8
    }

    pub type Ctx = SliceContext<u32, Vec<u32>>;
    pub type P = Player<MockSink, ConstDecoder, Ctx, Deque<u32, 8>, Deque<(u32, usize), 16>, 1>;

    /// A player over an empty context; `prev_restart_ms = threshold_ms`.
    pub fn player(threshold_ms: u64) -> P {
        let deck = Deck::new(
            MockSink {
                written: Vec::new(),
            },
            Quality::Fast,
        );
        let queue = TwoLevelQueue::new(SliceContext::new(Vec::new()), Deque::new(), Deque::new());
        Player::new(Engine::new(deck, queue), threshold_ms)
    }

    /// Service every open the player wants, opening the id's decoder.
    pub fn service(p: &mut P) {
        while let Some(id) = p.poll_open() {
            p.provide(id, decoder_for(id)).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testkit::*;
    use soul_audio_core::DeckState;

    #[test]
    fn empty_player_is_idle() {
        let mut p = player(0);
        assert_eq!(p.current(), None);
        assert_eq!(p.poll_open(), None);
        assert!(!p.is_active());
        assert_eq!(p.state(), DeckState::Stopped);
    }

    use super::testkit;
    use soul_audio_core::Progress;
    use soul_audio_queue::{Repeat, SliceContext};

    fn run_to_end(p: &mut P) -> usize {
        let mut swaps = 0;
        for _ in 0..100_000 {
            testkit::service(p);
            match p.pump().unwrap() {
                Progress::TrackChanged => swaps += 1,
                Progress::Ended => return swaps,
                _ => {}
            }
        }
        panic!("did not end");
    }

    #[test]
    fn play_context_plays_the_library_in_order() {
        let mut p = player(0);
        p.set_source(SliceContext::new(vec![0u32, 1, 2]), 0);
        assert_eq!(p.current(), Some(0));
        let swaps = run_to_end(&mut p);
        assert_eq!(swaps, 2);
        let w = &p.deck().sink().written;
        assert_eq!(w[10], sample_of(0));
        assert_eq!(w[FRAMES as usize + 10], sample_of(1));
    }

    #[test]
    fn prev_restarts_past_threshold_else_steps_back() {
        // Threshold 4 ms = 4 * RATE/1000 = 192 frames at 48 kHz, i.e. ~mid-track (FRAMES/2 = 200).
        let mut p = player(4);
        p.set_source(SliceContext::new(vec![0u32, 1, 2]), 0); // start on track 0
        testkit::service(&mut p);
        // Play PAST the threshold, then prev → restart (position resets, cursor stays 1).
        // Timing note: the deck decodes ~256 frames/pump (BLOCK) and FRAMES=400,
        // so track 0 exhausts on pump 2 (256+144) and pump 3 lands track 1 at
        // pos ~368 > threshold (FRAMES/2 = 200). If the deck's block size changes,
        // retune this loop count.
        for _ in 0..3 {
            testkit::service(&mut p);
            p.pump().unwrap();
        }
        assert!(p.position_frames() > FRAMES / 2);
        p.prev().unwrap();
        assert_eq!(
            p.current(),
            Some(1),
            "prev past threshold restarts, stays on track 1"
        );
        assert_eq!(p.position_frames(), 0);
        // Now BEFORE the threshold (fresh track), prev → step back to track 0.
        p.prev().unwrap();
        assert_eq!(
            p.current(),
            Some(0),
            "prev under threshold steps to the previous track"
        );
    }

    /// REGRESSION (mixed-rate libraries): the prev-restart threshold is the current
    /// track's ~3 s, converted at ITS source rate, not a frame count baked at the
    /// device rate. With the SAME 3000 ms threshold and the SAME 200k-frame position,
    /// a 48 kHz track is past 3 s (144k frames) so prev RESTARTS, while a 96 kHz track
    /// is still under 3 s (288k frames) so prev STEPS BACK.
    #[test]
    fn prev_restart_threshold_follows_the_tracks_source_rate() {
        // Decoders at `rate`: a SHORT track 0 (ends fast, so the deck advances to 1 and records
        // the 0->1 history prev steps back through) and a LONG track 1 (seekable to 200k frames).
        fn provide_all(p: &mut P, rate: u32) {
            while let Some(id) = p.poll_open() {
                let frames = if id == 0 { 512 } else { 400_000 };
                p.provide(id, decoder_at_rate(id, rate, frames)).unwrap();
            }
        }
        for (rate, expect_restart) in [(48_000u32, true), (96_000u32, false)] {
            let mut p = player(3000); // the ~3 s rule
            p.set_source(SliceContext::new(vec![0u32, 1]), 0); // start on track 0
            provide_all(&mut p, rate);
            // Pump until the short track 0 ends and track 1 becomes current.
            for _ in 0..16 {
                provide_all(&mut p, rate);
                p.pump().unwrap();
                if p.current() == Some(1) {
                    break;
                }
            }
            assert_eq!(
                p.current(),
                Some(1),
                "track 1 is current after track 0 ends"
            );
            p.seek_frames(200_000).unwrap();
            assert_eq!(p.position_frames(), 200_000);
            p.prev().unwrap();
            if expect_restart {
                assert_eq!(
                    (p.current(), p.position_frames()),
                    (Some(1), 0),
                    "at {rate} Hz, 200k frames is past 3 s -> restart (stay on track 1)"
                );
            } else {
                assert_eq!(
                    p.current(),
                    Some(0),
                    "at {rate} Hz, 200k frames is under 3 s -> step back to track 0"
                );
            }
        }
    }

    #[test]
    fn play_next_reprimes_and_wins() {
        let mut p = player(0);
        p.set_source(SliceContext::new(vec![0u32, 1, 2]), 0);
        testkit::service(&mut p); // current 0, preload 1
        p.pump().unwrap();
        p.play_next(2).unwrap(); // upcoming(1) 1 -> 2
        let mut swapped_to = None;
        for _ in 0..100_000 {
            testkit::service(&mut p);
            if let Progress::TrackChanged = p.pump().unwrap() {
                swapped_to = p.current();
                break;
            }
        }
        assert_eq!(
            swapped_to,
            Some(2),
            "Play Next winner plays next, gaplessly"
        );
    }

    #[test]
    fn provide_with_gain_installs_the_tracks_own_gain() {
        let mut p = player(0);
        p.set_source(SliceContext::new(vec![0u32]), 0);
        // Install the current track WITH its gain; the deck must hold that gain rather
        // than a default, so the first block plays at the right level (the gapless-seam
        // fix forwards this from the -ng pump at provide-time).
        while let Some(id) = p.poll_open() {
            p.provide_with_gain(id, decoder_for(id), -6.0).unwrap();
        }
        p.pump().unwrap();
        assert_eq!(p.current(), Some(0));
        assert!(
            (p.deck().replay_gain_db() - (-6.0)).abs() < 1e-6,
            "provide_with_gain installs the track's own gain at the deck, got {}",
            p.deck().replay_gain_db()
        );
    }

    #[test]
    fn repeat_and_shuffle_flags_reach_the_queue() {
        let mut p = player(0);
        p.set_source(SliceContext::new(vec![0u32, 1, 2, 3]), 0);
        p.set_repeat(Repeat::All);
        assert_eq!(p.repeat(), Repeat::All);
        p.set_shuffle(true, 42);
        assert!(p.is_shuffled());
        p.set_shuffle(false, 0);
        assert!(!p.is_shuffled());
    }

    use crate::Command;

    #[test]
    fn apply_drives_a_command_sequence() {
        let mut p = player(0);
        p.apply(Command::PlayContext {
            ctx: SliceContext::new(vec![0u32, 1, 2]),
            start: 0,
        })
        .unwrap();
        assert_eq!(p.current(), Some(0));
        p.apply(Command::SetRepeat(Repeat::All)).unwrap();
        assert_eq!(p.repeat(), Repeat::All);
        p.apply(Command::PlayNext(2)).unwrap();
        testkit::service(&mut p); // loads the current decoder so the deck is actually Playing
        p.apply(Command::TogglePlay).unwrap(); // was Playing → Paused
        assert_eq!(p.state(), soul_audio_core::DeckState::Paused);
        p.apply(Command::TogglePlay).unwrap(); // → Playing
        assert_eq!(p.state(), soul_audio_core::DeckState::Playing);
    }

    #[test]
    fn sequencer_accessor_reads_the_queue() {
        let mut p = player(0);
        p.set_source(SliceContext::new(vec![0u32, 1, 2]), 0);
        p.play_next(2).unwrap();
        assert_eq!(p.sequencer().upnext_len(), 1);
        assert_eq!(p.sequencer().upnext_iter().collect::<Vec<_>>(), [2]);
    }

    #[test]
    fn queue_edit_methods_reach_the_queue() {
        let mut p = player(0);
        p.set_source(SliceContext::new(vec![0u32, 1, 2]), 0);
        for h in [10u32, 11, 12] {
            p.enqueue(h).unwrap();
        }
        assert!(p.move_in_queue(0, 2));
        assert_eq!(
            p.sequencer().upnext_iter().collect::<Vec<_>>(),
            [11, 12, 10]
        );
        assert!(!p.move_in_queue(9, 0), "out-of-range move reports false");
        assert_eq!(p.remove_from_queue(1), Some(12));
        assert_eq!(p.sequencer().upnext_iter().collect::<Vec<_>>(), [11, 10]);
        assert_eq!(p.remove_from_queue(9), None, "out-of-range remove is None");
    }

    #[test]
    fn play_upcoming_jumps_to_the_clicked_row() {
        let mut p = player(0);
        p.set_source(SliceContext::new(vec![0u32, 1, 2]), 0); // current 0
        p.play_next(50).unwrap(); // Up-Next [50]
        assert_eq!(
            p.play_upcoming(1),
            Some(50),
            "clicking the queued row plays it"
        );
        assert_eq!(p.current(), Some(50));
        assert_eq!(
            p.play_upcoming(9),
            None,
            "out-of-range click changes nothing"
        );
        assert_eq!(p.current(), Some(50));
    }

    #[test]
    fn apply_routes_the_queue_edit_commands() {
        let mut p = player(0);
        p.apply(Command::PlayContext {
            ctx: SliceContext::new(vec![0u32, 1, 2]),
            start: 0,
        })
        .unwrap();
        p.apply(Command::Enqueue(10)).unwrap();
        p.apply(Command::Enqueue(11)).unwrap();
        p.apply(Command::MoveInQueue { from: 0, to: 1 }).unwrap();
        assert_eq!(p.sequencer().upnext_iter().collect::<Vec<_>>(), [11, 10]);
        p.apply(Command::RemoveFromQueue(0)).unwrap();
        assert_eq!(p.sequencer().upnext_iter().collect::<Vec<_>>(), [10]);
        p.apply(Command::PlayUpcoming(1)).unwrap();
        assert_eq!(p.current(), Some(10));
    }

    #[test]
    fn apply_play_resumes() {
        let mut p = player(0);
        p.set_source(SliceContext::new(vec![0u32, 1, 2]), 0);
        testkit::service(&mut p); // loads the current decoder so the deck is actually Playing
        p.apply(Command::Pause).unwrap();
        assert_eq!(p.state(), soul_audio_core::DeckState::Paused);
        p.apply(Command::Play).unwrap();
        assert_eq!(p.state(), soul_audio_core::DeckState::Playing);
    }
}
