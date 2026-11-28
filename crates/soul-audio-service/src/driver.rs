//! The concrete desktop `Player` specialization plus the pure functions that
//! translate an app [`Command`] into `Player` calls and project the `Player`'s
//! state into UI [`Tick`]/[`QueueState`] events. Generic over the sink and
//! decoder so the whole thing is unit-tested headlessly (NullSink + a const
//! decoder) exactly as it runs with a real device.

use std::collections::VecDeque;

use soul_audio_control::Player;
use soul_audio_core::{DeckError, SeekableDecoder, Sink};
use soul_audio_queue::{SliceContext, TwoLevelQueue};

use crate::types::{Command, PlayState, QueueState, Tick};

/// The desktop player: unbounded (`VecDeque`) Up-Next/history, `SliceContext`
/// over `u32` track ids, `PRELOAD = 2`. Generic over the sink `K` and decoder
/// `D` (production: `CpalSink`/`OwnedDecoder`; tests: `NullSink`/`ConstDecoder`).
pub type ServicePlayer<K, D> =
    Player<K, D, SliceContext<u32, Vec<u32>>, VecDeque<u32>, VecDeque<(u32, usize)>, 2>;

/// The concrete desktop queue: `SliceContext` over `u32` track ids, unbounded
/// (`VecDeque`) Up-Next/history. Factored out of `queue_for`'s signature per
/// `clippy::type_complexity`.
type ServiceQueue =
    TwoLevelQueue<SliceContext<u32, Vec<u32>>, VecDeque<u32>, VecDeque<(u32, usize)>>;

/// Build the concrete desktop queue over a set of track ids (empty at start).
pub fn queue_for(ids: Vec<u32>) -> ServiceQueue {
    TwoLevelQueue::new(SliceContext::new(ids), VecDeque::new(), VecDeque::new())
}

/// Apply one UI command to the player. `seed` is used only by `SetShuffle`
/// (the caller supplies a fresh value each time). Transport errors propagate;
/// bounded-queue-full is impossible here (unbounded backings) but `play_next`/
/// `enqueue` still swallow it for uniformity.
pub fn apply_command<K: Sink, D: SeekableDecoder>(
    player: &mut ServicePlayer<K, D>,
    cmd: Command,
    seed: u64,
) -> Result<(), DeckError> {
    match cmd {
        Command::PlayContext { ids, start } => {
            player.set_source(SliceContext::new(ids), start as usize);
            Ok(())
        }
        Command::TogglePlay => {
            player.toggle_play();
            Ok(())
        }
        Command::Play => {
            player.play();
            Ok(())
        }
        Command::Pause => {
            player.pause();
            Ok(())
        }
        Command::Stop => {
            player.stop();
            Ok(())
        }
        Command::Next => player.next(),
        Command::Prev => player.prev(),
        Command::Seek { secs } => {
            let frame = (secs.max(0.0) * f64::from(player.sample_rate())) as u64;
            player.seek_frames(frame).map(|_| ())
        }
        Command::SetVolume(v) => {
            player.set_volume(v);
            Ok(())
        }
        Command::PlayNext(id) => {
            let _ = player.play_next(id);
            Ok(())
        }
        Command::Enqueue(id) => {
            let _ = player.enqueue(id);
            Ok(())
        }
        Command::ClearQueue => {
            player.clear_queue();
            Ok(())
        }
        Command::SetShuffle(on) => {
            player.set_shuffle(on, seed);
            Ok(())
        }
        Command::SetRepeat(mode) => {
            player.set_repeat(mode.into());
            Ok(())
        }
        Command::Goto(i) => player.goto(i as usize),
    }
}

fn frames_to_secs(frames: u64, rate: u32) -> f64 {
    if rate == 0 {
        0.0
    } else {
        frames as f64 / f64::from(rate)
    }
}

/// Project the now-playing/transport snapshot.
///
/// `volume` comes from the player, which reports what the deck is **applying**.
/// This used to be a parameter the caller tracked by clamping each `SetVolume`
/// itself, which is right for every input but one: `f32::clamp` passes `NaN`
/// through, while the deck refuses it and keeps the previous volume. So a stray
/// NaN left the UI reading `volume: NaN` — serialized to the shell as `null`
/// where its generated type says `number` — while the audio played on at the
/// volume before it, with no later `SetVolume` needed to "fix" what was never
/// broken. Asking cannot drift.
pub fn project_tick<K: Sink, D: SeekableDecoder>(player: &ServicePlayer<K, D>) -> Tick {
    let rate = player.sample_rate();
    Tick {
        now_playing_id: player.current(),
        position_secs: frames_to_secs(player.position_frames(), rate),
        duration_secs: player.duration_frames().map(|f| frames_to_secs(f, rate)),
        state: PlayState::from(player.state()),
        shuffle: player.is_shuffled(),
        repeat: player.repeat().into(),
        volume: player.volume(),
    }
}

/// Project the Up-Next + context-position snapshot.
pub fn project_queue<K: Sink, D: SeekableDecoder>(player: &ServicePlayer<K, D>) -> QueueState {
    let q = player.sequencer();
    QueueState {
        up_next_ids: q.upnext_iter().collect(),
        context_pos: q.pos() as u32,
        context_len: q.source_len() as u32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{ConstDecoder, NullSink};
    use crate::types::RepeatMode;
    use soul_audio_control::Player;
    use soul_audio_core::{Deck, Quality};
    use soul_audio_engine::Engine;

    const RATE: u32 = 48_000;
    const FRAMES: u64 = 4_000; // >> deck block, so a track spans several pumps

    /// A player over NullSink/ConstDecoder with a 1-second prev threshold.
    fn player() -> ServicePlayer<NullSink, ConstDecoder> {
        player_with_threshold(u64::from(RATE))
    }

    /// A player over NullSink/ConstDecoder with a custom prev threshold, so a
    /// short ConstDecoder track can deterministically outrun (or stay under)
    /// it — the 1 s default is unreachable on a 4000-frame track.
    fn player_with_threshold(prev_restart_frames: u64) -> ServicePlayer<NullSink, ConstDecoder> {
        let deck = Deck::new(NullSink::new(RATE, 2), Quality::Hq);
        let engine = Engine::new(deck, queue_for(Vec::new()));
        Player::new(engine, prev_restart_frames)
    }

    /// Run the open/pump loop `cycles` times, feeding a ConstDecoder for each
    /// track the player asks to open (id used as the constant sample so tracks
    /// are distinguishable). Deterministic — no threads, no device.
    fn drive(p: &mut ServicePlayer<NullSink, ConstDecoder>, cycles: usize) {
        for _ in 0..cycles {
            while let Some(id) = p.poll_open() {
                let dec = ConstDecoder::new(RATE, 2, FRAMES, id as i32 + 1);
                p.provide(id, dec).unwrap();
            }
            let _ = p.pump().unwrap();
        }
    }

    #[test]
    fn play_context_makes_the_start_track_current() {
        let mut p = player();
        apply_command(
            &mut p,
            Command::PlayContext {
                ids: vec![0, 1, 2],
                start: 0,
            },
            0,
        )
        .unwrap();
        drive(&mut p, 3);
        assert_eq!(project_tick(&p).now_playing_id, Some(0));
        assert_eq!(project_tick(&p).state, PlayState::Playing);
    }

    #[test]
    fn pause_and_toggle_reflect_in_state() {
        let mut p = player();
        apply_command(
            &mut p,
            Command::PlayContext {
                ids: vec![0],
                start: 0,
            },
            0,
        )
        .unwrap();
        drive(&mut p, 3);
        apply_command(&mut p, Command::Pause, 0).unwrap();
        assert_eq!(project_tick(&p).state, PlayState::Paused);
        apply_command(&mut p, Command::TogglePlay, 0).unwrap();
        assert_eq!(project_tick(&p).state, PlayState::Playing);
    }

    #[test]
    fn play_next_then_enqueue_populate_upnext_in_order() {
        let mut p = player();
        apply_command(
            &mut p,
            Command::PlayContext {
                ids: vec![0, 1, 2],
                start: 0,
            },
            0,
        )
        .unwrap();
        drive(&mut p, 3);
        apply_command(&mut p, Command::Enqueue(2), 0).unwrap();
        apply_command(&mut p, Command::PlayNext(1), 0).unwrap();
        // PlayNext jumps the front; Enqueue is behind it.
        assert_eq!(project_queue(&p).up_next_ids, vec![1, 2]);
        apply_command(&mut p, Command::ClearQueue, 0).unwrap();
        assert!(project_queue(&p).up_next_ids.is_empty());
    }

    #[test]
    fn shuffle_and_repeat_flags_project() {
        let mut p = player();
        apply_command(
            &mut p,
            Command::PlayContext {
                ids: vec![0, 1, 2, 3],
                start: 0,
            },
            0,
        )
        .unwrap();
        drive(&mut p, 3);
        apply_command(&mut p, Command::SetShuffle(true), 12345).unwrap();
        assert!(project_tick(&p).shuffle);
        apply_command(&mut p, Command::SetRepeat(RepeatMode::All), 0).unwrap();
        assert_eq!(project_tick(&p).repeat, RepeatMode::All);
        apply_command(&mut p, Command::SetShuffle(false), 0).unwrap();
        assert!(!project_tick(&p).shuffle);
    }

    #[test]
    fn prev_restarts_when_past_threshold_else_steps_back() {
        // Use a small threshold (FRAMES/4 = 1000 frames) so the 4000-frame
        // ConstDecoder track can both outrun it (restart branch) and sit under
        // it (step-back branch). Advance to track 1 and play past the threshold,
        // then Prev must restart track 1 (seek 0, cursor stays).
        let mut p = player_with_threshold(FRAMES / 4);
        apply_command(
            &mut p,
            Command::PlayContext {
                ids: vec![0, 1, 2],
                start: 0,
            },
            0,
        )
        .unwrap();
        drive(&mut p, 3);
        apply_command(&mut p, Command::Next, 0).unwrap();
        drive(&mut p, 2);
        assert_eq!(p.current(), Some(1), "on track 1");
        // Advance enough pumps (BLOCK=256 frames each) to exceed FRAMES/4.
        drive(&mut p, 4);
        assert!(
            p.position_frames() > FRAMES / 4,
            "past threshold: pos {} > {}",
            p.position_frames(),
            FRAMES / 4
        );
        // Past threshold → Prev restarts track 1 (seek 0, cursor stays).
        apply_command(&mut p, Command::Prev, 0).unwrap();
        assert_eq!(
            p.current(),
            Some(1),
            "prev past threshold restarts on track 1"
        );
        assert_eq!(p.position_frames(), 0, "restart resets position");
        // Now at the track start (under threshold) → Prev steps back to track 0.
        apply_command(&mut p, Command::Prev, 0).unwrap();
        assert_eq!(p.current(), Some(0), "prev under threshold steps back");
    }

    #[test]
    fn goto_jumps_within_context() {
        let mut p = player();
        apply_command(
            &mut p,
            Command::PlayContext {
                ids: vec![0, 1, 2, 3],
                start: 0,
            },
            0,
        )
        .unwrap();
        drive(&mut p, 3);
        apply_command(&mut p, Command::Goto(2), 0).unwrap();
        drive(&mut p, 3);
        assert_eq!(p.current(), Some(2));
    }
    /// A volume the deck **refuses** must not be the volume the UI shows.
    ///
    /// `Deck::set_volume` ignores NaN and keeps what it was applying, because a
    /// NaN that reaches a smoothed sink poisons its gain state permanently. The
    /// service used to mirror that rule by clamping at intake, and
    /// `f32::clamp(NaN)` is NaN — so the deck held 0.5 while every subsequent
    /// `Tick` reported NaN, which `serde_json` writes as `null` into a field the
    /// shell's generated type declares as `number`. One stray value, and the
    /// transport display is wrong until the next `SetVolume`.
    #[test]
    fn a_refused_volume_is_not_reported_to_the_ui() {
        let mut p = player();
        apply_command(&mut p, Command::SetVolume(0.5), 0).unwrap();
        drive(&mut p, 1);
        assert_eq!(project_tick(&p).volume, 0.5);

        apply_command(&mut p, Command::SetVolume(f32::NAN), 0).unwrap();
        drive(&mut p, 1);
        let v = project_tick(&p).volume;
        assert!(
            v.is_finite(),
            "a NaN volume reached the UI as {v} — the deck refused it, so the \
             projection must report what the deck kept"
        );
        assert_eq!(v, 0.5, "the refused value must leave the volume alone");
    }

    /// Out-of-range volumes *are* applied, clamped — only NaN is refused — and
    /// the projection must report the clamped figure rather than the request.
    #[test]
    fn an_out_of_range_volume_is_reported_clamped() {
        let mut p = player();
        for (req, want) in [(2.0f32, 1.0f32), (-1.0, 0.0), (f32::INFINITY, 1.0)] {
            apply_command(&mut p, Command::SetVolume(req), 0).unwrap();
            drive(&mut p, 1);
            assert_eq!(
                project_tick(&p).volume,
                want,
                "SetVolume({req}) should display as {want}"
            );
        }
    }

    /// xorshift64*, so the sweep below is deterministic across runs and
    /// platforms without pulling in an RNG dependency.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// Randomized command sequences against the invariants the UI relies on.
    ///
    /// The individual tests above each pin one transition. This asks a different
    /// question: after *any* reachable sequence of commands, is the state the
    /// shell receives still coherent? Transport bugs live in the combinations —
    /// shuffle during a queue drain, `Prev` across a context edge, a seek while
    /// stopped — and enumerating those by hand is how the NaN volume survived.
    /// This sweep is what found it.
    ///
    /// Command *errors* are allowed and not failures: seeking while stopped
    /// returns `Decode(Unsupported)`, and the actor logs such errors and carries
    /// on by design. What is not allowed is the projection going incoherent
    /// afterwards, so the invariants are checked on every step either way.
    #[test]
    fn any_command_sequence_leaves_the_projection_coherent() {
        let mut rng = Rng(0x5EED_1234_5678_9ABC);
        let mut problems: Vec<String> = Vec::new();
        let mut checks = 0usize;
        let mut errors = 0usize;

        for iter in 0..200u32 {
            let mut p = player();
            // Start from a context, so most of the sweep exercises a player
            // that is actually playing something.
            let n = 1 + rng.below(4) as u32;
            let ids: Vec<u32> = (0..n).collect();
            let start = rng.below(u64::from(n)) as u32;
            let mut log = vec![format!("PlayContext {ids:?} @{start}")];
            apply_command(
                &mut p,
                Command::PlayContext {
                    ids: ids.clone(),
                    start,
                },
                1,
            )
            .unwrap();

            // The volume the deck should be applying, per its own rule: NaN is
            // refused, everything else clamps. Mirrored here only to *check*
            // the projection, never to produce it.
            let mut volume = 1.0f32;

            for step in 0..12u32 {
                let seed = u64::from(iter) * 97 + u64::from(step);
                let cmd = match rng.below(13) {
                    0 => Command::TogglePlay,
                    1 => Command::Play,
                    2 => Command::Pause,
                    3 => Command::Stop,
                    4 => Command::Next,
                    5 => Command::Prev,
                    6 => Command::Seek {
                        secs: [0.0, 0.01, 1e9, -5.0, f64::NAN, f64::INFINITY]
                            [rng.below(6) as usize],
                    },
                    7 => {
                        let v = [0.0f32, 0.5, 1.0, 2.0, -1.0, f32::NAN][rng.below(6) as usize];
                        if !v.is_nan() {
                            volume = v.clamp(0.0, 1.0);
                        }
                        Command::SetVolume(v)
                    }
                    8 => Command::PlayNext(rng.below(u64::from(n)) as u32),
                    9 => Command::Enqueue(rng.below(u64::from(n)) as u32),
                    10 => Command::ClearQueue,
                    11 => Command::SetShuffle(rng.below(2) == 1),
                    _ => Command::SetRepeat(
                        [RepeatMode::Off, RepeatMode::All, RepeatMode::One][rng.below(3) as usize],
                    ),
                };
                log.push(format!("{cmd:?}"));
                if apply_command(&mut p, cmd, seed).is_err() {
                    errors += 1;
                }
                drive(&mut p, 1 + rng.below(3) as usize);

                let t = project_tick(&p);
                let q = project_queue(&p);
                let mut bad = |what: &str| {
                    problems.push(format!(
                        "{what}\n    tick={t:?}\n    queue={q:?}\n    after={log:?}"
                    ));
                };

                if !t.position_secs.is_finite() || t.position_secs < 0.0 {
                    bad("position_secs is not a finite, non-negative number");
                }
                if let Some(d) = t.duration_secs {
                    if !d.is_finite() || d < 0.0 {
                        bad("duration_secs is not a finite, non-negative number");
                    } else if t.position_secs > d + 1e-6 {
                        bad("position is past the end of the track");
                    }
                }
                if !(0.0..=1.0).contains(&t.volume) {
                    bad("volume is outside 0.0..=1.0 (or NaN)");
                } else if (t.volume - volume).abs() > 1e-6 {
                    bad("reported volume is not what the deck's own rule applies");
                }
                if q.context_pos > q.context_len {
                    bad("context_pos is past the end of the context");
                }
                if t.now_playing_id.is_some_and(|cur| !ids.contains(&cur)) {
                    bad("now_playing_id is not a track in the context");
                }
                checks += 1;
            }
        }

        // Vacuity floor: a sweep that stopped exercising anything would
        // otherwise pass silently.
        assert_eq!(checks, 200 * 12, "the sweep did not run every step");
        assert!(
            errors > 0,
            "no command errored across {checks} steps — the sweep is no longer \
             reaching the error paths it claims to tolerate"
        );
        assert!(
            problems.is_empty(),
            "{} incoherent projection(s); first few:\n{}",
            problems.len(),
            problems
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}
