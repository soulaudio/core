//! Integration tests for the production cue [`Segmenter`]
//! (`soul_audio_import::cue_segmenter`): sidecar `.cue` discovery and the
//! single-image-FILE cut. Mirrors the harness in `tests/segments.rs` (the
//! in-memory FLAC builder, the `scan_incremental_with` + `ScanCache` setup,
//! and reading produced track rows straight off `ScanOutcome.input.tracks`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize};

use soul_audio_import::{
    ScanCache, cue_segmenter, scan_incremental_throttled, scan_incremental_throttled_with,
    scan_incremental_with,
};

/// `fLaC` + a not-last STREAMINFO block (44.1kHz/16-bit stereo, zeroed MD5)
/// sized for `seconds` of audio — the byte-identical prefix both [`flac`] and
/// [`flac_with_embedded_cue`] start from.
fn flac_streaminfo(seconds: u64) -> Vec<u8> {
    let mut v = b"fLaC".to_vec();
    v.extend_from_slice(&[0x00, 0, 0, 34]); // STREAMINFO, not last
    let mut si = [0u8; 34];
    let (sr, ch, bps, total): (u32, u32, u32, u64) = (44_100, 2, 16, 44_100 * seconds);
    si[10] = (sr >> 12) as u8;
    si[11] = (sr >> 4) as u8;
    si[12] = (((sr & 0xF) as u8) << 4) | ((((ch - 1) & 7) as u8) << 1) | (((bps - 1) >> 4) as u8);
    si[13] = ((((bps - 1) & 0xF) as u8) << 4) | (((total >> 32) & 0xF) as u8);
    si[14..18].copy_from_slice(&(total as u32).to_be_bytes());
    v.extend_from_slice(&si);
    v
}

/// A FLAC whose tags are TITLE/ALBUM/ARTIST and whose "audio" is 8 KiB of
/// `seed` (zero STREAMINFO MD5 → the key is the payload hash).
fn flac(title: &str, album: &str, seed: u8, seconds: u64) -> Vec<u8> {
    let mut v = flac_streaminfo(seconds);
    let comments = vec![
        format!("TITLE={title}"),
        format!("ALBUM={album}"),
        "ARTIST=Tester".to_owned(),
    ];
    let mut vc = 6u32.to_le_bytes().to_vec();
    vc.extend_from_slice(b"vendor");
    vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for c in &comments {
        vc.extend_from_slice(&(c.len() as u32).to_le_bytes());
        vc.extend_from_slice(c.as_bytes());
    }
    v.push(0x84);
    v.extend_from_slice(&(vc.len() as u32).to_be_bytes()[1..]);
    v.extend_from_slice(&vc);
    v.extend(std::iter::repeat_n(seed, 8192));
    v
}

/// [`flac`] plus an optional binary CUESHEET metadata block (RFC 9639 §8.7)
/// and/or a `CUESHEET=` Vorbis comment, for the embedded-cue fallback (no
/// sidecar `.cue`). Mirrors the block layout of
/// `soul_audio_tags::owned::tests::cuesheet_body`/`flac_with_cuesheet_block`
/// (128-byte zeroed MCN, zero lead-in, is-CD flag + reserved byte, 258
/// reserved bytes, track count incl. a synthetic lead-out, then per track: a
/// big-endian `u64` sample offset, `u8` number, 12-byte ISRC, a
/// type/pre-emphasis/reserved byte, 13 reserved bytes, and a `u8` index-point
/// count of `0`).
fn flac_with_embedded_cue(
    title: &str,
    album: &str,
    seed: u8,
    seconds: u64,
    cuesheet_comment: Option<&str>,
    block_tracks: Option<&[(u8, u64)]>,
    lead_out_sample: u64,
) -> Vec<u8> {
    let mut v = flac_streaminfo(seconds);

    let mut comments = vec![
        format!("TITLE={title}"),
        format!("ALBUM={album}"),
        "ARTIST=Tester".to_owned(),
    ];
    if let Some(cue_text) = cuesheet_comment {
        comments.push(format!("CUESHEET={cue_text}"));
    }
    let mut vc = 6u32.to_le_bytes().to_vec();
    vc.extend_from_slice(b"vendor");
    vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for c in &comments {
        vc.extend_from_slice(&(c.len() as u32).to_le_bytes());
        vc.extend_from_slice(c.as_bytes());
    }
    let vc_is_last = block_tracks.is_none();
    v.push(if vc_is_last { 0x84 } else { 0x04 });
    v.extend_from_slice(&(vc.len() as u32).to_be_bytes()[1..]);
    v.extend_from_slice(&vc);

    if let Some(tracks) = block_tracks {
        let body = cuesheet_block_body(tracks, lead_out_sample);
        v.push(0x85); // last block, type 5 = CUESHEET
        v.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
        v.extend_from_slice(&body);
    }

    v.extend(std::iter::repeat_n(seed, 8192));
    v
}

/// A FLAC CUESHEET metadata block *body* (RFC 9639 §8.7) encoding `tracks`
/// (number, start-sample) plus a synthetic lead-out (track 170) at
/// `lead_out_sample`. See [`flac_with_embedded_cue`] for the exact byte
/// layout this mirrors from `soul-audio-tags`' own test builder.
fn cuesheet_block_body(tracks: &[(u8, u64)], lead_out_sample: u64) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&[0u8; 128]); // media catalog number
    v.extend_from_slice(&0u64.to_be_bytes()); // lead-in samples
    v.push(0); // is-CD flag (1 bit) + 7 reserved bits
    v.extend_from_slice(&[0u8; 258]); // reserved
    v.push((tracks.len() + 1) as u8); // track count, incl. lead-out
    for &(number, offset) in tracks {
        v.extend_from_slice(&offset.to_be_bytes());
        v.push(number);
        v.extend_from_slice(&[0u8; 12]); // ISRC
        v.push(0); // track type + pre-emphasis + 6 reserved bits
        v.extend_from_slice(&[0u8; 13]); // reserved
        v.push(0); // number of index points
    }
    v.extend_from_slice(&lead_out_sample.to_be_bytes());
    v.push(170); // lead-out
    v.extend_from_slice(&[0u8; 12]);
    v.push(0);
    v.extend_from_slice(&[0u8; 13]);
    v.push(0);
    v
}

/// A minimal, untagged WAV (RIFF/WAVE, `fmt ` + `data`, 44.1kHz/16-bit
/// stereo, no `LIST`/`INFO` or `id3 ` chunk at all): no TITLE/ALBUM/ARTIST
/// anywhere on the file itself, so any album/artist the baked virtual tracks
/// carry must have come from the cue sheet.
fn wav_untagged(seconds: u64) -> Vec<u8> {
    let channels: u16 = 2;
    let bits_per_sample: u16 = 16;
    let sample_rate: u32 = 44_100;
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = sample_rate * u32::from(block_align);
    let mut fmt_body = Vec::new();
    fmt_body.extend_from_slice(&1u16.to_le_bytes()); // PCM
    fmt_body.extend_from_slice(&channels.to_le_bytes());
    fmt_body.extend_from_slice(&sample_rate.to_le_bytes());
    fmt_body.extend_from_slice(&byte_rate.to_le_bytes());
    fmt_body.extend_from_slice(&block_align.to_le_bytes());
    fmt_body.extend_from_slice(&bits_per_sample.to_le_bytes());
    let mut fmt_chunk = b"fmt ".to_vec();
    fmt_chunk.extend_from_slice(&(fmt_body.len() as u32).to_le_bytes());
    fmt_chunk.extend_from_slice(&fmt_body);

    let frames = sample_rate as u64 * seconds;
    let data_body = vec![0u8; (frames * u64::from(block_align)) as usize];
    let mut data_chunk = b"data".to_vec();
    data_chunk.extend_from_slice(&(data_body.len() as u32).to_le_bytes());
    data_chunk.extend_from_slice(&data_body);

    let mut body = Vec::new();
    body.extend_from_slice(b"WAVE");
    body.extend_from_slice(&fmt_chunk);
    body.extend_from_slice(&data_chunk);

    let mut v = Vec::new();
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&(body.len() as u32).to_le_bytes());
    v.extend_from_slice(&body);
    v
}

fn root(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("import-cue-images-{}-{tag}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn put(root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, bytes).unwrap();
}

#[test]
fn an_external_cue_splits_an_image_into_virtual_tracks() {
    let r = root("split");
    put(&r, "Album/Album.flac", &flac("ignored", "Album", 1, 300));
    put(
        &r,
        "Album/Album.cue",
        b"FILE \"Album.flac\" WAVE\n\
          TRACK 01 AUDIO\n  TITLE \"One\"\n  INDEX 01 00:00:00\n\
          TRACK 02 AUDIO\n  TITLE \"Two\"\n  INDEX 01 02:00:00\n\
          TRACK 03 AUDIO\n  TITLE \"Three\"\n  INDEX 01 04:00:00\n",
    );
    let s =
        scan_incremental_with(&r, &ScanCache::default(), 2, &mut |_| {}, cue_segmenter()).unwrap();
    assert_eq!(
        s.input
            .tracks
            .iter()
            .map(|t| t.title.as_str())
            .collect::<Vec<_>>(),
        ["One", "Two", "Three"],
        "the single-file image splits into 3 virtual tracks, not 1 whole-file track"
    );
    assert_eq!(
        s.input.tracks[0].duration_ms, 120_000,
        "track 1 runs 00:00:00 -> 02:00:00"
    );
}

#[test]
fn a_multi_file_cue_is_not_an_image() {
    let r = root("multi");
    put(&r, "Disc/A.flac", &flac("A", "Disc", 1, 300));
    put(&r, "Disc/B.flac", &flac("B", "Disc", 2, 300));
    put(
        &r,
        "Disc/disc.cue",
        b"FILE \"A.flac\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n\
          FILE \"B.flac\" WAVE\n  TRACK 02 AUDIO\n    INDEX 01 00:00:00\n",
    );
    let s =
        scan_incremental_with(&r, &ScanCache::default(), 2, &mut |_| {}, cue_segmenter()).unwrap();
    assert_eq!(
        s.input.tracks.len(),
        2,
        "A.flac and B.flac each stay a single whole-file track"
    );
    assert!(
        s.input.tracks.iter().all(|t| t.segment.is_none()),
        "a multi-FILE cue is per-track, not an image: no segmentation"
    );
}

#[test]
fn a_cue_whose_file_line_has_the_wrong_extension_still_matches() {
    let r = root("wrongext");
    put(&r, "Album/Album.flac", &flac("ignored", "Album", 1, 300));
    // The cue's FILE line names "Album.wav" (wrong extension) but the same stem
    // as the FLAC actually on disk.
    put(
        &r,
        "Album/Album.cue",
        b"FILE \"Album.wav\" WAVE\n\
          TRACK 01 AUDIO\n  TITLE \"One\"\n  INDEX 01 00:00:00\n\
          TRACK 02 AUDIO\n  TITLE \"Two\"\n  INDEX 01 02:00:00\n",
    );
    let s =
        scan_incremental_with(&r, &ScanCache::default(), 2, &mut |_| {}, cue_segmenter()).unwrap();
    assert_eq!(
        s.input
            .tracks
            .iter()
            .map(|t| t.title.as_str())
            .collect::<Vec<_>>(),
        ["One", "Two"],
        "stem match ('Album' == 'Album') wins despite the mismatched extension"
    );
}

#[test]
fn an_unrelated_audio_file_beside_a_cue_image_stays_whole_file() {
    let r = root("unrelated");
    put(&r, "Album/Album.flac", &flac("ignored", "Album", 1, 300));
    put(
        &r,
        "Album/Album.cue",
        b"FILE \"Album.flac\" WAVE\n\
          TRACK 01 AUDIO\n  TITLE \"One\"\n  INDEX 01 00:00:00\n\
          TRACK 02 AUDIO\n  TITLE \"Two\"\n  INDEX 01 02:00:00\n\
          TRACK 03 AUDIO\n  TITLE \"Three\"\n  INDEX 01 04:00:00\n",
    );
    // Bonus.flac is not named by the cue at all; the last-resort lone-cue
    // branch must not grab it just because it's the folder's only `.cue`.
    put(&r, "Album/Bonus.flac", &flac("Bonus", "Album", 2, 3));
    let s =
        scan_incremental_with(&r, &ScanCache::default(), 2, &mut |_| {}, cue_segmenter()).unwrap();
    let titles: Vec<&str> = s.input.tracks.iter().map(|t| t.title.as_str()).collect();
    assert!(
        titles.contains(&"One") && titles.contains(&"Two") && titles.contains(&"Three"),
        "Album.flac still splits into its virtual tracks: {titles:?}"
    );
    let bonus = s
        .input
        .tracks
        .iter()
        .find(|t| t.title == "Bonus")
        .expect("Bonus.flac stays a whole-file track named by its own tag");
    assert!(
        bonus.segment.is_none(),
        "Bonus.flac must not be segmented with Album's cue boundaries"
    );
}

#[test]
fn a_malformed_cue_leaves_a_whole_file_track() {
    let r = root("malformed");
    put(&r, "Album/Album.flac", &flac("Whole", "Album", 1, 300));
    put(
        &r,
        "Album/Album.cue",
        b"this is not a cue sheet\njust garbage, no FILE or TRACK lines\n",
    );
    let s =
        scan_incremental_with(&r, &ScanCache::default(), 2, &mut |_| {}, cue_segmenter()).unwrap();
    assert_eq!(
        s.input.tracks.len(),
        1,
        "cut_cue_image returns None for an unparseable cue -> whole-file fallback"
    );
    assert!(s.input.tracks[0].segment.is_none());
}

#[test]
fn an_embedded_cuesheet_block_without_a_sidecar_splits_the_image() {
    let r = root("embedded-block");
    // 2 minutes total; track 2 starts at 60s (2_646_000 samples @ 44.1k).
    put(
        &r,
        "Album/Album.flac",
        &flac_with_embedded_cue(
            "ignored",
            "Album",
            1,
            120,
            None,
            Some(&[(1, 0), (2, 2_646_000)]),
            5_292_000,
        ),
    );
    let s =
        scan_incremental_with(&r, &ScanCache::default(), 2, &mut |_| {}, cue_segmenter()).unwrap();
    assert_eq!(
        s.input
            .tracks
            .iter()
            .map(|t| t.title.as_str())
            .collect::<Vec<_>>(),
        ["Track 01", "Track 02"],
        "no sidecar, no CUESHEET text comment -> titled from the binary block's track numbers"
    );
    assert_eq!(
        s.input.tracks[0].duration_ms, 60_000,
        "track 1 runs 0 -> 2_646_000 samples (60s @ 44.1k)"
    );
    assert_eq!(
        s.input.tracks[1].duration_ms, 60_000,
        "track 2 runs to EOF (120s total - 60s)"
    );
}

#[test]
fn an_embedded_cuesheet_tag_supplies_titles() {
    let r = root("embedded-tag");
    let cue_text = "FILE \"Album.flac\" WAVE\n\
        TRACK 01 AUDIO\n  TITLE \"Intro\"\n  INDEX 01 00:00:00\n\
        TRACK 02 AUDIO\n  TITLE \"Outro\"\n  INDEX 01 01:00:00\n";
    put(
        &r,
        "Album/Album.flac",
        &flac_with_embedded_cue(
            "ignored",
            "Album",
            1,
            120,
            Some(cue_text),
            Some(&[(1, 0), (2, 2_646_000)]),
            5_292_000,
        ),
    );
    let s =
        scan_incremental_with(&r, &ScanCache::default(), 2, &mut |_| {}, cue_segmenter()).unwrap();
    assert_eq!(
        s.input
            .tracks
            .iter()
            .map(|t| t.title.as_str())
            .collect::<Vec<_>>(),
        ["Intro", "Outro"],
        "the CUESHEET Vorbis comment's titles win over the binary block's bare track numbers"
    );
}

#[test]
fn the_throttled_entry_segments_with_a_supplied_segmenter() {
    let r = root("throttled-with");
    put(&r, "Album/Album.flac", &flac("ignored", "Album", 1, 300));
    put(
        &r,
        "Album/Album.cue",
        b"FILE \"Album.flac\" WAVE\n\
          TRACK 01 AUDIO\n  TITLE \"One\"\n  INDEX 01 00:00:00\n\
          TRACK 02 AUDIO\n  TITLE \"Two\"\n  INDEX 01 02:00:00\n\
          TRACK 03 AUDIO\n  TITLE \"Three\"\n  INDEX 01 04:00:00\n",
    );
    let target = AtomicUsize::new(1);
    let cancel = AtomicBool::new(false);
    let prior = ScanCache::default();

    // WITH a real segmenter -> virtual tracks:
    let out = scan_incremental_throttled_with(
        &r,
        &prior,
        1,
        &target,
        &cancel,
        &mut |_| {},
        cue_segmenter(),
    )
    .unwrap();
    assert_eq!(
        out.input.tracks.len(),
        3,
        "throttled_with + cue_segmenter splits the image"
    );

    // WITHOUT (plain throttled, Segmenter::NONE) -> one whole-file track:
    let out_none =
        scan_incremental_throttled(&r, &prior, 1, &target, &cancel, &mut |_| {}).unwrap();
    assert_eq!(
        out_none.input.tracks.len(),
        1,
        "plain throttled keeps the image whole"
    );
}

#[test]
fn a_sidecar_cue_wins_over_an_embedded_cuesheet() {
    let r = root("sidecar-wins");
    let embedded_cue_text = "FILE \"Album.flac\" WAVE\n\
        TRACK 01 AUDIO\n  TITLE \"Embedded One\"\n  INDEX 01 00:00:00\n\
        TRACK 02 AUDIO\n  TITLE \"Embedded Two\"\n  INDEX 01 01:00:00\n";
    put(
        &r,
        "Album/Album.flac",
        &flac_with_embedded_cue(
            "ignored",
            "Album",
            1,
            120,
            Some(embedded_cue_text),
            Some(&[(1, 0), (2, 2_646_000)]),
            5_292_000,
        ),
    );
    put(
        &r,
        "Album/Album.cue",
        b"FILE \"Album.flac\" WAVE\n\
          TRACK 01 AUDIO\n  TITLE \"Sidecar One\"\n  INDEX 01 00:00:00\n\
          TRACK 02 AUDIO\n  TITLE \"Sidecar Two\"\n  INDEX 01 01:00:00\n",
    );
    let s =
        scan_incremental_with(&r, &ScanCache::default(), 2, &mut |_| {}, cue_segmenter()).unwrap();
    assert_eq!(
        s.input
            .tracks
            .iter()
            .map(|t| t.title.as_str())
            .collect::<Vec<_>>(),
        ["Sidecar One", "Sidecar Two"],
        "a sidecar .cue beside the image outranks its FLAC-embedded CUESHEET"
    );
}

#[test]
fn a_cue_disc_title_and_performer_name_the_album_of_an_untagged_image() {
    // Regression for the "Unknown" album bug: a cue-image whose underlying
    // file carries NO tags at all must still get its album/album artist from
    // the cue sheet's disc-level TITLE/PERFORMER, not fall back to empty.
    let r = root("disc-album");
    put(&r, "Album/Album.wav", &wav_untagged(300));
    put(
        &r,
        "Album/Album.cue",
        b"TITLE \"Cue Split Demo\"\n\
          PERFORMER \"Test Artist\"\n\
          FILE \"Album.wav\" WAVE\n\
          TRACK 01 AUDIO\n  TITLE \"One\"\n  INDEX 01 00:00:00\n\
          TRACK 02 AUDIO\n  TITLE \"Two\"\n  INDEX 01 02:00:00\n\
          TRACK 03 AUDIO\n  TITLE \"Three\"\n  INDEX 01 04:00:00\n",
    );
    let s =
        scan_incremental_with(&r, &ScanCache::default(), 2, &mut |_| {}, cue_segmenter()).unwrap();
    assert_eq!(
        s.input
            .tracks
            .iter()
            .map(|t| t.title.as_str())
            .collect::<Vec<_>>(),
        ["One", "Two", "Three"],
        "the untagged image still splits into its 3 virtual tracks"
    );
    for t in &s.input.tracks {
        let album = &s.input.albums[t.album as usize];
        assert_eq!(
            album.title, "Cue Split Demo",
            "the virtual track's album must come from the cue disc TITLE, not be empty/Unknown"
        );
        let album_artist = s.input.artists[album.album_artist as usize].as_str();
        assert_eq!(
            album_artist, "Test Artist",
            "the virtual track's album artist must come from the cue disc PERFORMER"
        );
    }
}
