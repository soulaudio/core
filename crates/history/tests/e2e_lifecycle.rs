//! End-to-end lifecycle test for `soul-audio-history`: it exercises the crate
//! the way the std head (SP2) and the DAP will, over a realistic listening
//! history. A curated, hand-verified history is captured through the Last.fm
//! threshold, persisted to the binary log bytes, reloaded, and then every query
//! is checked against hand-computed expectations. Separate sections cover a
//! large-volume round-trip (scale and on-disk size) and the degenerate edges.

use soul_audio_history::{
    History, PlayEvent, PlayFlags, TimeWindow, Totals, TrackRef, codec, scrobble,
};

const DAY: u64 = 86_400;
// Verified UTC-midnight anchors (all three are June 15, for the time-capsule).
const JUN15_2023: u64 = 1_686_787_200;
const JUN15_2024: u64 = 1_718_409_600;
const JUN15_2025: u64 = 1_749_945_600;
const DEC25_2024: u64 = 1_735_084_800;

fn tref(uid: u32) -> TrackRef {
    TrackRef {
        source_uid: 0x00A1_1CE5_0000_0001,
        uid,
    }
}

/// Capture a listen exactly as the std head will: classify it as a play or a
/// skip via the shared Last.fm threshold, then record it. Exercises
/// `scrobble::qualifies` in the end-to-end flow.
fn capture(
    h: &mut History,
    uid: u32,
    started_at: u64,
    len_s: u32,
    listened_s: u32,
    chosen: bool,
    audio_key: Option<u64>,
) {
    let mut flags = 0u8;
    if chosen {
        flags |= PlayFlags::CHOSEN_BY_USER;
    }
    if scrobble::qualifies(len_s, listened_s) {
        if listened_s >= len_s {
            flags |= PlayFlags::COMPLETED;
        }
    } else {
        flags |= PlayFlags::SKIPPED;
    }
    h.record(PlayEvent {
        track: tref(uid),
        started_at,
        ms_played: listened_s * 1000,
        flags: PlayFlags(flags),
        audio_key,
    });
}

/// The curated history, in chronological (record) order. The classification
/// each `capture` produces is noted so the query expectations are auditable:
///   1 t1 Jun15'23  200/200  PLAY (completed, chosen)
///   2 t2 Jun16'23  180/100  PLAY
///   3 t1 Jun15'24  200/120  PLAY (chosen)
///   4 t3 Jun16'24   20/20   SKIP (track <= 30 s)
///   5 t2 Dec25'24  180/10   SKIP (under half)
///   6 t1 Dec26'24  200/200  PLAY (completed)
///   7 t1 Jun15'25  200/200  PLAY (completed, chosen)
///   8 t4 unknown   300/300  PLAY (completed, audio_key set)
///   9 t1 Jun17'25  200/50   SKIP (under half)
fn curated() -> History {
    let mut h = History::new();
    capture(&mut h, 1, JUN15_2023, 200, 200, true, None);
    capture(&mut h, 2, JUN15_2023 + DAY, 180, 100, false, None);
    capture(&mut h, 1, JUN15_2024, 200, 120, true, None);
    capture(&mut h, 3, JUN15_2024 + DAY, 20, 20, false, None);
    capture(&mut h, 2, DEC25_2024, 180, 10, false, None);
    capture(&mut h, 1, DEC25_2024 + DAY, 200, 200, false, None);
    capture(&mut h, 1, JUN15_2025, 200, 200, true, None);
    capture(&mut h, 4, 0, 300, 300, false, Some(0x0000_0000_ABCD_1234));
    capture(&mut h, 1, JUN15_2025 + 2 * DAY, 200, 50, false, None);
    h
}

/// Persist the whole log to the binary format and read it straight back, the
/// exact round-trip the std head performs on save/load.
fn round_trip(h: &History) -> History {
    let mut bytes = Vec::new();
    codec::write_header(&mut bytes);
    let mut rec = [0u8; codec::RECORD_LEN];
    for e in h.events() {
        let n = codec::encode_event(e, &mut rec).expect("record buffer is RECORD_LEN");
        assert_eq!(n, codec::RECORD_LEN);
        bytes.extend_from_slice(&rec);
    }
    assert_eq!(bytes.len(), codec::HEADER_LEN + codec::RECORD_LEN * h.len());
    let body = codec::read_header(&bytes).expect("valid header");
    History::from_events(codec::decode_events(&bytes[body..]))
}

fn uids(events: &[&PlayEvent]) -> Vec<u32> {
    events.iter().map(|e| e.track.uid).collect()
}

#[test]
fn full_lifecycle_capture_persist_reload_query() {
    let original = curated();
    assert_eq!(original.len(), 9);

    // The capture rule classified plays vs skips as designed.
    assert_eq!(original.play_count(&tref(1)), 4);
    assert_eq!(original.stat(&tref(1)).unwrap().skip_count, 1);
    assert_eq!(original.play_count(&tref(2)), 1);
    assert_eq!(original.play_count(&tref(3)), 0); // only a skip
    assert_eq!(original.play_count(&tref(4)), 1);

    // Persist to the binary log and read it back: a byte-for-byte event round
    // trip (including the set audio_key on event 8), and the aggregate rebuilt
    // on load must equal the original's.
    let h = round_trip(&original);
    assert_eq!(h.events(), original.events());
    assert_eq!(h.stat(&tref(1)), original.stat(&tref(1)));
    assert_eq!(h.stat(&tref(4)).unwrap().total_ms, 300_000);
    let reloaded_event8 = h.events().iter().find(|e| e.track.uid == 4).unwrap();
    assert_eq!(reloaded_event8.audio_key, Some(0x0000_0000_ABCD_1234));

    // Every query below runs against the RELOADED history.

    // Aggregates.
    let s1 = h.stat(&tref(1)).unwrap();
    assert_eq!(s1.play_count, 4);
    assert_eq!(s1.skip_count, 1);
    assert_eq!(s1.first_played, JUN15_2023);
    assert_eq!(s1.last_played, JUN15_2025 + 2 * DAY); // last appearance (a skip)
    assert_eq!(s1.total_ms, (200 + 120 + 200 + 200 + 50) * 1000);
    // Unknown-timestamp play keeps first/last at 0.
    let s4 = h.stat(&tref(4)).unwrap();
    assert_eq!((s4.first_played, s4.last_played), (0, 0));

    // Recently played: newest-first, skips excluded, consecutive dupes collapsed.
    // Plays (chronological): 1,2,3,6,7,8 of tracks t1,t2,t1,t1,t1,t4.
    // Reversed + collapsed: t4, t1, t2, t1.
    assert_eq!(uids(&h.recently_played(10)), vec![4, 1, 2, 1]);
    assert_eq!(uids(&h.recently_played(2)), vec![4, 1]);
    assert!(h.recently_played(0).is_empty());

    // Time capsule for June 15 (+/- 2 days), across all years, plays only.
    // Matches plays 1 (Jun15'23), 2 (Jun16'23), 3 (Jun15'24), 7 (Jun15'25);
    // the Jun16'24 and Jun17'25 events are skips and excluded.
    let capsule = h.played_around(6, 15, 2);
    assert_eq!(uids(&capsule), vec![1, 1, 2, 1]); // newest-first: '25, '24, '23 Jun16, '23 Jun15
    assert!(capsule.iter().all(|e| !e.flags.skipped()));
    assert!(capsule.iter().all(|e| e.started_at != 0));
    // A date with no plays nearby returns nothing.
    assert!(h.played_around(3, 1, 3).is_empty());

    // Top tracks (lifetime): t1 x4, then t2 and t4 tie at 1 (t2 first, lower uid).
    assert_eq!(
        h.top_tracks(TimeWindow::ALL, 10),
        vec![(tref(1), 4), (tref(2), 1), (tref(4), 1)]
    );
    assert_eq!(h.top_tracks(TimeWindow::ALL, 1), vec![(tref(1), 4)]);

    // Totals (lifetime): 6 plays, their listened ms, 3 distinct played tracks.
    assert_eq!(
        h.totals(TimeWindow::ALL),
        Totals {
            plays: 6,
            listened_ms: (200 + 100 + 120 + 200 + 200 + 300) * 1000,
            distinct_tracks: 3
        }
    );

    // Skip rate: 3 skips out of 9 recorded events.
    assert!((h.skip_rate(TimeWindow::ALL) - 3.0 / 9.0).abs() < 1e-6);

    // events_in is the raw primitive (skips included).
    assert_eq!(h.events_in(TimeWindow::ALL).count(), 9);
    // A 2024 window.
    let y2024 = TimeWindow {
        from: JUN15_2024,
        to: JUN15_2025,
    };
    assert_eq!(h.events_in(y2024).count(), 4); // events 3,4,5,6

    // Windowed top: within 2024 only, t1 played twice (events 3, 6); the Dec'24
    // t2 is a skip.
    assert_eq!(h.top_tracks(y2024, 10), vec![(tref(1), 2)]);

    // Flags survived the round trip.
    let event1 = &h.events()[0];
    assert!(event1.flags.completed() && event1.flags.chosen_by_user());
}

#[test]
fn prune_keeps_recent_and_unknown_timestamp_plays_then_queries_hold() {
    let mut h = round_trip(&curated());
    // Prune everything before Jun 15 2025: keeps events 7 and 9 (>= cutoff) plus
    // event 8 (unknown timestamp is never purged), drops the other six.
    let dropped = h.prune_before(JUN15_2025);
    assert_eq!(dropped, 6);
    assert_eq!(h.len(), 3);
    assert_eq!(h.play_count(&tref(1)), 1); // event 7
    assert_eq!(h.stat(&tref(1)).unwrap().skip_count, 1); // event 9
    assert_eq!(h.play_count(&tref(4)), 1); // the unknown-ts play survived
    assert_eq!(h.stat(&tref(2)), None); // its events were pruned
    // The aggregate was rebuilt from the surviving log, not left stale.
    assert_eq!(h.stat(&tref(1)).unwrap().first_played, JUN15_2025);
    assert_eq!(
        h.totals(TimeWindow::ALL),
        Totals {
            plays: 2,
            listened_ms: (200 + 300) * 1000,
            distinct_tracks: 2
        }
    );
}

#[cfg(feature = "serde")]
#[test]
fn json_export_round_trips_the_whole_history() {
    let original = curated();
    let json = serde_json::to_string(original.events()).expect("serialize");
    // Human-inspectable: the durable key appears as its string form.
    assert!(json.contains("00a11ce500000001:1"));
    let events: Vec<PlayEvent> = serde_json::from_str(&json).expect("deserialize");
    let reloaded = History::from_events(events);
    assert_eq!(reloaded.events(), original.events());
    assert_eq!(reloaded.stat(&tref(1)), original.stat(&tref(1)));
}

#[test]
fn scales_to_many_events_with_a_tiny_on_disk_footprint() {
    // A decade of heavy listening in one go: 20k events across 50 tracks.
    const N: u32 = 20_000;
    const TRACKS: u32 = 50;
    let mut h = History::new();
    for i in 0..N {
        capture(
            &mut h,
            i % TRACKS,
            1_600_000_000 + u64::from(i) * 1000,
            200,
            200,
            false,
            None,
        );
    }
    assert_eq!(h.len(), N as usize);

    // Binary footprint is exactly header + fixed-width records: ~20 bytes/event.
    let mut bytes = Vec::new();
    codec::write_header(&mut bytes);
    let mut rec = [0u8; codec::RECORD_LEN];
    for e in h.events() {
        codec::encode_event(e, &mut rec).unwrap();
        bytes.extend_from_slice(&rec);
    }
    assert_eq!(
        bytes.len(),
        codec::HEADER_LEN + codec::RECORD_LEN * N as usize
    );
    assert!(
        bytes.len() < 700 * 1024,
        "20k events stay well under a megabyte"
    );

    // Reload and confirm the queries hold at volume.
    let body = codec::read_header(&bytes).unwrap();
    let reloaded = History::from_events(codec::decode_events(&bytes[body..]));
    assert_eq!(reloaded.events(), h.events());
    assert_eq!(reloaded.play_count(&tref(0)), N / TRACKS); // each track played evenly
    assert_eq!(reloaded.totals(TimeWindow::ALL).distinct_tracks, TRACKS);
    assert_eq!(reloaded.top_tracks(TimeWindow::ALL, 5).len(), 5);
    assert_eq!(reloaded.top_tracks(TimeWindow::ALL, 5)[0].1, N / TRACKS);
}

#[test]
fn degenerate_histories_never_panic() {
    // Empty.
    let empty = History::new();
    assert!(empty.is_empty());
    assert!(empty.recently_played(10).is_empty());
    assert!(empty.played_around(6, 15, 3).is_empty());
    assert!(empty.top_tracks(TimeWindow::ALL, 10).is_empty());
    assert_eq!(empty.totals(TimeWindow::ALL), Totals::default());
    assert_eq!(empty.skip_rate(TimeWindow::ALL), 0.0);
    assert_eq!(empty.play_count(&tref(1)), 0);
    assert_eq!(empty.events_in(TimeWindow::ALL).count(), 0);

    // All skips: no plays surface, but the skip rate is total.
    let mut all_skips = History::new();
    for i in 0..5 {
        capture(
            &mut all_skips,
            i,
            1_700_000_000 + u64::from(i) * DAY,
            20,
            20,
            false,
            None,
        ); // <=30s: always skip
    }
    assert_eq!(all_skips.len(), 5);
    assert!(all_skips.recently_played(10).is_empty());
    assert!(all_skips.top_tracks(TimeWindow::ALL, 10).is_empty());
    assert_eq!(all_skips.totals(TimeWindow::ALL), Totals::default());
    assert_eq!(all_skips.skip_rate(TimeWindow::ALL), 1.0);

    // All unknown timestamps: plays still rank and recently-play, but the time
    // capsule (which needs a date) finds nothing.
    let mut undated = History::new();
    capture(&mut undated, 1, 0, 200, 200, false, None);
    capture(&mut undated, 1, 0, 200, 200, false, None);
    capture(&mut undated, 2, 0, 200, 200, false, None);
    assert_eq!(undated.play_count(&tref(1)), 2);
    assert_eq!(uids(&undated.recently_played(10)), vec![2, 1]); // newest-first, t1 run collapsed
    assert!(undated.played_around(6, 15, 30).is_empty());
    assert_eq!(undated.totals(TimeWindow::ALL).plays, 3);
}
