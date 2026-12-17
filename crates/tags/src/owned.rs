//! `std`/`alloc` convenience layer: an owned [`Tags`] snapshot collected over
//! the no-alloc streaming [`crate::read`], plus a helper that materializes a
//! [`Picture`](crate::Picture)'s bytes. Entirely behind `feature = "alloc"` —
//! the no-alloc core stays `no_std` regardless.

use alloc::string::String;
use alloc::vec::Vec;

use embedded_io::SeekFrom;
use soul_audio_core::SeekSource;

use crate::util::{parse_count, parse_gain_db, parse_peak, parse_r128_gain_db, read_exact};
use crate::{DataEncoding, EmbeddedCueTrack, Field, Picture, StreamFacts, TagError, TagSink, read};

/// An owned tag snapshot — one heap-allocated value that outlives the read,
/// unlike the borrowed values a [`TagSink`] streams field-by-field.
///
/// # ReplayGain / R128 loudness
/// `track_gain_db` / `album_gain_db` hold a loudness-normalization gain in dB,
/// and `track_peak` / `album_peak` the linear full-scale peak (`1.0` = 0 dBFS).
/// The gain is stored as-parsed, **without** reconciling reference levels:
/// ReplayGain tags reference ~ -18 LUFS (RG2) / 83 dB SPL (RG1), while R128
/// tags (`R128_*_GAIN`, EBU R128) reference -23 LUFS, so a consumer normalizing
/// to a specific target may need to offset. When a track carries both a
/// ReplayGain and an R128 tag, the ReplayGain value wins. `Tags` is not `Eq`
/// (the gain/peak fields are `f32`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub artist_sort: Option<String>,
    pub album_artist_sort: Option<String>,
    /// Every singular `ARTIST` value in order (repeated Vorbis fields or an
    /// ID3v2.4 NUL-list each arrive as one value). `artist` above is the first
    /// (the display string); this is the full list for the repeated case.
    pub artist_values: Vec<String>,
    /// The explicit plural `ARTISTS` tag values (the Picard convention), in
    /// order. Preferred over splitting the singular `artist` string.
    pub artists_multi: Vec<String>,
    /// Every singular `ALBUMARTIST` value in order.
    pub album_artist_values: Vec<String>,
    /// The explicit plural `ALBUMARTISTS` tag values, in order.
    pub album_artists_multi: Vec<String>,
    /// The compilation flag (Various-Artists release): true when any source tag
    /// (`TCMP` / `COMPILATION` / `ITUNESCOMPILATION` / `cpil`) is set.
    pub compilation: bool,
    pub track: Option<u32>,
    pub track_total: Option<u32>,
    pub disc: Option<u32>,
    pub disc_total: Option<u32>,
    pub date: Option<String>,
    /// The original-release date tag, if present (first value wins). Distinct
    /// from `date` (the reissue/release date); the importer prefers it.
    pub original_date: Option<String>,
    pub genre: Option<String>,
    /// Free-text comment tag, if present (first value wins).
    pub comment: Option<String>,
    pub composer: Option<String>,
    /// Every COMPOSER value in order (multi-value / repeated tag), for writing credits.
    pub composers: Vec<String>,
    /// Every PRODUCER value in order, for production credits.
    pub producers: Vec<String>,
    /// Every REMIXER / MIXARTIST value in order, for remix credits.
    pub remixers: Vec<String>,
    pub pictures: Vec<Picture>,
    /// An embedded lyrics tag is present (Vorbis `LYRICS` / `UNSYNCEDLYRICS`,
    /// ID3 `USLT`, or MP4 `©lyr`). ID3 `SYLT` (binary synced) is not read.
    pub has_lyrics: bool,
    /// The embedded lyrics carry `[mm:ss` line timestamps.
    pub lyrics_synced: bool,
    /// The raw embedded lyric text (synced LRC or plain) when present, from
    /// Vorbis `LYRICS` / `UNSYNCEDLYRICS`, ID3 `USLT`, or MP4 `©lyr`. `None`
    /// when untagged.
    pub lyrics_text: Option<String>,
    /// ReplayGain/R128 track gain, in dB. `None` if untagged.
    pub track_gain_db: Option<f32>,
    /// ReplayGain/R128 album gain, in dB. `None` if untagged.
    pub album_gain_db: Option<f32>,
    /// ReplayGain track peak — linear full-scale (`1.0` = 0 dBFS).
    pub track_peak: Option<f32>,
    /// ReplayGain album peak — linear full-scale (`1.0` = 0 dBFS).
    pub album_peak: Option<f32>,
    /// MusicBrainz **recording** MBID (a UUID), if the file is tagged with one —
    /// the stable key a later enrichment pass joins on. `None` when untagged.
    pub musicbrainz_recording_id: Option<String>,
    /// Per-disc subtitle ("Mondstadt"), first value wins. `None` when untagged.
    pub disc_subtitle: Option<String>,
    /// MusicBrainz **release** MBID, first value wins — part of the album
    /// identity key (two releases of one title in one folder stay apart).
    pub musicbrainz_album_id: Option<String>,
    /// MusicBrainz **artist** MBIDs, in order — one per credited artist, paired
    /// positionally with `artists_multi` (the `ARTISTS` plural). The stable
    /// identity used to merge name variants of one artist. Empty when untagged.
    pub musicbrainz_artist_ids: Vec<String>,
    /// MusicBrainz **album-artist** MBIDs, in order — paired positionally with
    /// `album_artists_multi`. Empty when untagged.
    pub musicbrainz_album_artist_ids: Vec<String>,
    /// The raw text of a `CUESHEET` Vorbis comment, if present — a cue sheet
    /// embedded as a tag, carrying per-track titles. `None` when untagged.
    /// Paired with `embedded_cue` below: for a cue image with no sidecar
    /// `.cue`, the segmenter reads track offsets from `embedded_cue` and
    /// titles from this text.
    pub cuesheet: Option<String>,
    /// Audio tracks (`1..=99`, in file order) from a binary FLAC CUESHEET
    /// metadata block, if one is present. `None` when the container has no
    /// CUESHEET block at all; carries no titles (see `cuesheet` above).
    pub embedded_cue: Option<Vec<EmbeddedCueTrack>>,
}

/// [`TagSink`] that collects into an owned [`Tags`].
#[derive(Default)]
struct OwnedTags {
    tags: Tags,
    /// Whether the track/album gain came from a ReplayGain tag (vs R128). Set so
    /// a ReplayGain value always wins over an R128 one regardless of file order:
    /// an R128 gain is only stored while this is `false`.
    track_gain_is_rg: bool,
    album_gain_is_rg: bool,
}

impl TagSink for OwnedTags {
    /// Vorbis comments (FLAC/Ogg) explicitly allow repeated keys — real files
    /// in the wild carry e.g. two `ARTIST=` entries for a collaboration
    /// ("ARTIST=Jiro Inagaki" then "ARTIST=Soul Media" for "Jiro Inagaki &
    /// Soul Media"). A single-valued snapshot has to pick one; this keeps the
    /// *first* occurrence and ignores later duplicates for the same field,
    /// matching `lofty`'s `Tag::get` (`items().find(...)`, first match wins)
    /// and general tagging convention (the first value is the canonical
    /// single one; later repeats are considered supplementary).
    fn text(&mut self, field: Option<Field>, raw_key: &str, value: &str) {
        // Embedded lyrics arrive with a `None` field, keyed by the source's raw
        // key: Vorbis `LYRICS`/`UNSYNCEDLYRICS`, ID3 `USLT`, MP4 `©lyr`. The
        // booleans accumulate (OR); the raw text block (synced LRC or plain) is
        // stored verbatim (a later block, were one present, wins).
        if field.is_none()
            && (raw_key.eq_ignore_ascii_case("LYRICS")
                || raw_key.eq_ignore_ascii_case("UNSYNCEDLYRICS")
                || raw_key.eq_ignore_ascii_case("USLT")
                || raw_key == "\u{00a9}lyr")
        {
            self.tags.has_lyrics = true;
            self.tags.lyrics_synced |= crate::side::lyrics_flags(value.as_bytes())
                & soul_audio_catalog::LYRICS_SYNCED
                != 0;
            self.tags.lyrics_text = Some(value.into());
        }
        let Some(field) = field else { return };
        match field {
            Field::Title => {
                self.tags.title.get_or_insert_with(|| value.into());
            }
            Field::Artist => {
                self.tags.artist.get_or_insert_with(|| value.into());
                self.tags.artist_values.push(value.into());
            }
            Field::Artists => {
                self.tags.artists_multi.push(value.into());
            }
            Field::Album => {
                self.tags.album.get_or_insert_with(|| value.into());
            }
            Field::AlbumArtist => {
                self.tags.album_artist.get_or_insert_with(|| value.into());
                self.tags.album_artist_values.push(value.into());
            }
            Field::AlbumArtists => {
                self.tags.album_artists_multi.push(value.into());
            }
            Field::Compilation => {
                // OR-accumulate; "1" or "true" (any casing) sets it, never clears.
                if value.trim() == "1" || value.trim().eq_ignore_ascii_case("true") {
                    self.tags.compilation = true;
                }
            }
            Field::ArtistSort => {
                self.tags.artist_sort.get_or_insert_with(|| value.into());
            }
            Field::AlbumArtistSort => {
                self.tags
                    .album_artist_sort
                    .get_or_insert_with(|| value.into());
            }
            Field::Date => {
                self.tags.date.get_or_insert_with(|| value.into());
            }
            Field::OriginalDate => {
                self.tags.original_date.get_or_insert_with(|| value.into());
            }
            Field::Genre => {
                self.tags.genre.get_or_insert_with(|| value.into());
            }
            Field::Comment => {
                self.tags.comment.get_or_insert_with(|| value.into());
            }
            Field::Composer => {
                self.tags.composer.get_or_insert_with(|| value.into());
                self.tags.composers.push(value.into());
            }
            Field::Producer => {
                self.tags.producers.push(value.into());
            }
            Field::Remixer => {
                self.tags.remixers.push(value.into());
            }
            Field::MusicBrainzRecordingId => {
                self.tags
                    .musicbrainz_recording_id
                    .get_or_insert_with(|| value.into());
            }
            Field::DiscSubtitle => {
                self.tags.disc_subtitle.get_or_insert_with(|| value.into());
            }
            Field::MusicBrainzAlbumId => {
                self.tags
                    .musicbrainz_album_id
                    .get_or_insert_with(|| value.into());
            }
            Field::MusicBrainzArtistId => {
                self.tags.musicbrainz_artist_ids.push(value.into());
            }
            Field::MusicBrainzAlbumArtistId => {
                self.tags.musicbrainz_album_artist_ids.push(value.into());
            }
            Field::Cuesheet => {
                self.tags.cuesheet.get_or_insert_with(|| value.into());
            }
            Field::TrackNumber if self.tags.track.is_none() => {
                self.tags.track = parse_count(value);
            }
            Field::TrackTotal if self.tags.track_total.is_none() => {
                self.tags.track_total = parse_count(value);
            }
            Field::DiscNumber if self.tags.disc.is_none() => {
                self.tags.disc = parse_count(value);
            }
            Field::DiscTotal if self.tags.disc_total.is_none() => {
                self.tags.disc_total = parse_count(value);
            }
            // ReplayGain wins over R128: keep the first ReplayGain gain and let
            // it override any R128 one already stored; only accept an R128 gain
            // while no ReplayGain gain has been seen.
            Field::ReplayGainTrackGain if !self.track_gain_is_rg => {
                if let Some(g) = parse_gain_db(value) {
                    self.tags.track_gain_db = Some(g);
                    self.track_gain_is_rg = true;
                }
            }
            Field::ReplayGainAlbumGain if !self.album_gain_is_rg => {
                if let Some(g) = parse_gain_db(value) {
                    self.tags.album_gain_db = Some(g);
                    self.album_gain_is_rg = true;
                }
            }
            Field::R128TrackGain if !self.track_gain_is_rg && self.tags.track_gain_db.is_none() => {
                self.tags.track_gain_db = parse_r128_gain_db(value);
            }
            Field::R128AlbumGain if !self.album_gain_is_rg && self.tags.album_gain_db.is_none() => {
                self.tags.album_gain_db = parse_r128_gain_db(value);
            }
            Field::ReplayGainTrackPeak if self.tags.track_peak.is_none() => {
                self.tags.track_peak = parse_peak(value);
            }
            Field::ReplayGainAlbumPeak if self.tags.album_peak.is_none() => {
                self.tags.album_peak = parse_peak(value);
            }
            Field::TrackNumber
            | Field::TrackTotal
            | Field::DiscNumber
            | Field::DiscTotal
            | Field::ReplayGainTrackGain
            | Field::ReplayGainAlbumGain
            | Field::ReplayGainTrackPeak
            | Field::ReplayGainAlbumPeak
            | Field::R128TrackGain
            | Field::R128AlbumGain => {}
        }
    }

    fn picture(&mut self, pic: &Picture) {
        self.tags.pictures.push(*pic);
    }

    fn cue_track(&mut self, track: EmbeddedCueTrack) {
        self.tags
            .embedded_cue
            .get_or_insert_with(Vec::new)
            .push(track);
    }
}

/// Read tags + facts from `src`, collecting into an owned [`Tags`] (a 256-byte
/// scratch buffer backs the underlying streaming [`read`]).
pub fn read_owned<S: SeekSource>(src: &mut S) -> Result<(Tags, StreamFacts), TagError> {
    // The no-alloc readers write one value at a time into the caller's buffer
    // and **truncate** anything longer — that is the embedded contract, where
    // the buffer is the budget. This is the owned/`alloc` path, though, and a
    // 256-byte buffer silently clipped real values: a classical work title
    // ("Symphony No. 9 in D minor, Op. 125 'Choral': IV. Presto — Allegro
    // assai…") or a compilation's artist list passes 256 bytes easily, and a
    // corpus sweep against `lofty` showed ours cut to ~250 characters where
    // lofty returned all 300. Since this path already allocates the `String`s
    // it returns, the buffer should not be the thing that limits them.
    //
    // 8 KiB covers any plausible title/artist/album; beyond it the core's
    // truncation still applies, which is why this is a heap buffer rather than
    // a bigger stack array (the embedded callers of `read` pick their own).
    let mut scratch = alloc::vec![0u8; 8192];
    let mut sink = OwnedTags::default();
    let facts = read(src, &mut scratch, &mut sink)?;
    Ok((sink.tags, facts))
}

/// Materialize the bytes a [`Picture`] describes.
///
/// - [`DataEncoding::Raw`] (FLAC `PICTURE`, ID3v2 `APIC`, MP4 `covr`): seek to
///   `p.data_offset` and read exactly `p.data_len` bytes.
/// - [`DataEncoding::Base64`] (Ogg `METADATA_BLOCK_PICTURE`): `p.data_offset`
///   is the picture *ordinal*, not a byte offset — re-walk the Ogg stream,
///   base64-decode the Nth picture comment (reassembled across pages), and
///   return the embedded FLAC PICTURE block's image bytes.
///
/// # Errors
/// [`TagError::Malformed`] if the descriptor does not fit inside `src` —
/// checked **before** allocating, which is the point. `data_len` is a `u32` the
/// *file* chose (a FLAC `PICTURE` block states it verbatim, and nothing upstream
/// can cross-check it against the real stream length), so a 12-byte edit to any
/// file in a library would otherwise make a scan allocate up to 4 GiB of zeroed
/// memory per cover before `read_exact` discovered the file was 3 MB. That is a
/// memory-exhaustion DoS from untrusted input, not a decode bug; validating the
/// range here covers every container at once (FLAC `PICTURE`, ID3v2 `APIC`,
/// MP4 `covr`) rather than once per parser.
pub fn read_picture_bytes<S: SeekSource>(src: &mut S, p: &Picture) -> Result<Vec<u8>, TagError> {
    match p.encoding {
        DataEncoding::Raw => {
            // `data_len` is a u32 copied verbatim from the file's own PICTURE/
            // APIC header (up to ~4 GiB). We scan untrusted Soulseek files, so a
            // crafted block must never force a huge zeroed pre-allocation. Bound
            // the declared length by what the source can actually provide (the
            // bytes between `data_offset` and end-of-source): a length the source
            // cannot satisfy is a lie — refuse it (`Malformed`) rather than
            // pre-allocate or return truncated bytes, so an unreadable embedded
            // picture still falls back to a sidecar cover. A valid picture then
            // allocates exactly its real size, bounded by the file length.
            let end = src.seek(SeekFrom::End(0)).map_err(|_| TagError::Io)?;
            let avail = end.saturating_sub(p.data_offset);
            if u64::from(p.data_len) > avail {
                return Err(TagError::Malformed);
            }
            src.seek(SeekFrom::Start(p.data_offset))
                .map_err(|_| TagError::Io)?;
            let mut buf = alloc::vec![0u8; p.data_len as usize];
            read_exact(src, &mut buf)?;
            Ok(buf)
        }
        DataEncoding::Base64 => crate::ogg::read_ogg_picture(src, p.data_offset),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;
    use soul_audio_core::SliceSource;

    // Minimal FLAC: fLaC + STREAMINFO(min) + VORBIS_COMMENT(`comments`) +
    // PICTURE(1x1 jpeg stub, front cover). Mirrors the Task 3 fixture in
    // vorbis.rs's own tests (not reusable across modules — that helper is
    // private).
    fn flac_fixture(comments: &[&str]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(b"fLaC");
        // STREAMINFO (type 0), 34-byte body, not last.
        v.push(0x00);
        v.extend_from_slice(&[0, 0, 34]);
        let mut si = [0u8; 34];
        let sr: u32 = 44_100;
        let ch: u32 = 2;
        let bps: u32 = 16;
        let total: u64 = 88_200;
        si[10] = (sr >> 12) as u8;
        si[11] = (sr >> 4) as u8;
        si[12] =
            (((sr & 0xF) as u8) << 4) | ((((ch - 1) & 0x7) as u8) << 1) | (((bps - 1) >> 4) as u8);
        si[13] = ((((bps - 1) & 0xF) as u8) << 4) | (((total >> 32) & 0xF) as u8);
        si[14] = (total >> 24) as u8;
        si[15] = (total >> 16) as u8;
        si[16] = (total >> 8) as u8;
        si[17] = total as u8;
        v.extend_from_slice(&si);
        // VORBIS_COMMENT (type 4)
        let mut vc = Vec::new();
        vc.extend_from_slice(&(6u32).to_le_bytes());
        vc.extend_from_slice(b"vendor");
        vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
        for c in comments {
            vc.extend_from_slice(&(c.len() as u32).to_le_bytes());
            vc.extend_from_slice(c.as_bytes());
        }
        v.push(0x04); // not last (a PICTURE block follows)
        v.extend_from_slice(&(vc.len() as u32).to_be_bytes()[1..]);
        v.extend_from_slice(&vc);
        // PICTURE (type 6), front cover, 1x1 jpeg stub, last block.
        let data = b"\xFF\xD8\xFF\xEE";
        let mut pic = Vec::new();
        pic.extend_from_slice(&(3u32).to_be_bytes()); // type 3 = front cover
        let mime = b"image/jpeg";
        pic.extend_from_slice(&(mime.len() as u32).to_be_bytes());
        pic.extend_from_slice(mime);
        pic.extend_from_slice(&(0u32).to_be_bytes()); // desc len
        pic.extend_from_slice(&(1u32).to_be_bytes()); // width
        pic.extend_from_slice(&(1u32).to_be_bytes()); // height
        pic.extend_from_slice(&(24u32).to_be_bytes()); // depth
        pic.extend_from_slice(&(0u32).to_be_bytes()); // colors
        pic.extend_from_slice(&(data.len() as u32).to_be_bytes());
        pic.extend_from_slice(data);
        v.push(0x86); // last, type 6
        v.extend_from_slice(&(pic.len() as u32).to_be_bytes()[1..]);
        v.extend_from_slice(&pic);
        v
    }

    #[test]
    fn read_owned_collects_flac_tags_and_front_cover_bytes() {
        let bytes = flac_fixture(&[
            "TITLE=Blue Train",
            "ARTIST=John Coltrane",
            "ALBUM=Blue Train",
        ]);
        let mut src = SliceSource::new(&bytes);

        let (tags, facts) = read_owned(&mut src).unwrap();

        assert_eq!(tags.title.as_deref(), Some("Blue Train"));
        assert_eq!(tags.artist.as_deref(), Some("John Coltrane"));
        assert_eq!(tags.album.as_deref(), Some("Blue Train"));
        assert_eq!(facts.sample_rate, Some(44_100));
        assert_eq!(facts.channels, Some(2));
        assert_eq!(tags.pictures.len(), 1);

        let mut src2 = SliceSource::new(&bytes);
        let pic_bytes = read_picture_bytes(&mut src2, &tags.pictures[0]).unwrap();
        assert_eq!(pic_bytes, b"\xFF\xD8\xFF\xEE");
    }

    /// A long value must survive `read_owned` intact. The no-alloc `read`
    /// truncates to the caller's buffer by design — that is the embedded
    /// contract — but this is the owned path, and its 256-byte buffer silently
    /// clipped real metadata: a classical work title or a compilation's artist
    /// list passes 256 bytes easily. A corpus sweep against `lofty` showed ours
    /// cut to ~250 characters where lofty returned all 300.
    #[test]
    fn read_owned_does_not_truncate_a_long_value() {
        // 900 bytes of title — past the old 256-byte buffer by 3.5x, and past
        // any single-line value a tagger writes.
        let long: String = core::iter::repeat_n('T', 900).collect();
        let bytes = flac_fixture(&[&alloc::format!("TITLE={long}"), "ARTIST=A"]);
        let mut src = SliceSource::new(&bytes);
        let (tags, _) = read_owned(&mut src).unwrap();
        assert_eq!(
            tags.title.as_deref(),
            Some(long.as_str()),
            "a 900-byte title came back truncated"
        );
        assert_eq!(tags.artist.as_deref(), Some("A"), "short values unaffected");
    }

    /// A picture descriptor whose declared length does not fit in the file must
    /// be **refused before anything is allocated**.
    ///
    /// `data_len` comes verbatim from a FLAC `PICTURE` block, so flipping four
    /// bytes in any file in a library turns one cover read into a request for
    /// up to 4 GiB of zeroed memory — on a scan that walks thousands of files,
    /// that is a memory-exhaustion DoS from untrusted input, and it used to
    /// happen before `read_exact` ever noticed the file was kilobytes long.
    ///
    /// This test cannot *observe* an allocation, so it pins the behaviour that
    /// prevents it: the range check rejects the descriptor (`Malformed`, not
    /// `Io` — the file lied, it did not end early). If the check is removed
    /// this still fails, because a 4 GiB read from a 200-byte slice errors —
    /// after trying to allocate 4 GiB, which is what the guard avoids.
    #[test]
    fn a_picture_longer_than_the_file_is_refused_before_allocating() {
        let bytes = flac_fixture(&["TITLE=Fuzz"]);
        let mut src = SliceSource::new(&bytes);
        let (tags, _) = read_owned(&mut src).unwrap();
        let real = tags.pictures[0];
        assert_eq!(real.data_len, 4, "fixture's cover is the 4-byte stub");

        for &liar in &[u32::MAX, u32::MAX / 2, bytes.len() as u32 + 1, 5] {
            let mut p = real;
            p.data_len = liar;
            let mut s = SliceSource::new(&bytes);
            assert_eq!(
                read_picture_bytes(&mut s, &p),
                Err(TagError::Malformed),
                "data_len={liar} claims more than the file holds"
            );
        }

        // An offset past the end is the same lie from the other direction, and
        // must not underflow the length arithmetic.
        for &off in &[bytes.len() as u64, bytes.len() as u64 + 1, u64::MAX] {
            let mut p = real;
            p.data_offset = off;
            p.data_len = 1;
            let mut s = SliceSource::new(&bytes);
            assert_eq!(read_picture_bytes(&mut s, &p), Err(TagError::Malformed));
        }

        // The honest descriptor still works, and a zero-length one is empty,
        // not an error.
        let mut s = SliceSource::new(&bytes);
        assert_eq!(
            read_picture_bytes(&mut s, &real).unwrap(),
            b"\xFF\xD8\xFF\xEE"
        );
        let mut empty = real;
        empty.data_len = 0;
        let mut s = SliceSource::new(&bytes);
        assert!(read_picture_bytes(&mut s, &empty).unwrap().is_empty());
    }

    #[test]
    fn read_picture_bytes_refuses_a_data_len_the_source_cannot_satisfy() {
        // Security (untrusted-input OOM): a crafted FLAC/APIC whose PICTURE
        // `data_len` claims ~4 GiB while only a handful of real bytes follow must
        // never force a multi-GB zeroed pre-allocation on the cover-scan path.
        // A declared length the source cannot satisfy is a lie: it is refused
        // (`Malformed`) with no allocation — so an unreadable embedded picture
        // still falls back to a sidecar cover — never a huge alloc / OOM / panic.
        let bytes = flac_fixture(&["TITLE=x"]);
        let (tags, _facts) = read_owned(&mut SliceSource::new(&bytes)).unwrap();
        assert_eq!(tags.pictures.len(), 1);

        let mut lying = tags.pictures[0];
        assert_eq!(lying.encoding, DataEncoding::Raw);
        lying.data_len = u32::MAX; // 0xFFFF_FFFF ≈ 4 GiB claimed, 4 real bytes

        let mut src = SliceSource::new(&bytes);
        assert!(matches!(
            read_picture_bytes(&mut src, &lying),
            Err(TagError::Malformed)
        ));

        // A valid picture (honest `data_len`) still returns its exact bytes.
        let mut src = SliceSource::new(&bytes);
        let got = read_picture_bytes(&mut src, &tags.pictures[0]).unwrap();
        assert_eq!(got, b"\xFF\xD8\xFF\xEE");
    }

    #[test]
    fn read_owned_keeps_first_value_for_a_repeated_vorbis_comment_key() {
        // Regression test for a real-world corpus finding (Task 9's
        // differential test vs `lofty`): Vorbis comments explicitly allow
        // repeated keys, and real FLAC files in the wild use it for
        // multi-artist collaborations — e.g. "ARTIST=Jiro Inagaki" then
        // "ARTIST=Soul Media" for "Jiro Inagaki & Soul Media". `lofty`'s
        // `Tag::get` (first match wins) reports the first, so `read_owned`
        // must too; it previously overwrote with the *last* occurrence.
        let bytes = flac_fixture(&[
            "ARTIST=Jiro Inagaki",
            "TITLE=Painted Paradise",
            "ALBUM=Funky Stuff",
            "ARTIST=Soul Media",
        ]);
        let mut src = SliceSource::new(&bytes);

        let (tags, _facts) = read_owned(&mut src).unwrap();

        assert_eq!(tags.artist.as_deref(), Some("Jiro Inagaki"));
    }

    #[test]
    fn read_owned_collects_vorbis_sort_names() {
        let bytes = flac_fixture(&[
            "ARTIST=Eric Clapton",
            "ARTISTSORT=Clapton, Eric",
            "ALBUMARTIST=Eric Clapton",
            "ALBUMARTISTSORT=Clapton, Eric",
            "ALBUM=Slowhand",
        ]);
        let mut src = SliceSource::new(&bytes);

        let (tags, _facts) = read_owned(&mut src).unwrap();

        assert_eq!(tags.artist.as_deref(), Some("Eric Clapton"));
        assert_eq!(tags.artist_sort.as_deref(), Some("Clapton, Eric"));
        assert_eq!(tags.album_artist_sort.as_deref(), Some("Clapton, Eric"));
    }

    #[test]
    fn read_owned_reads_the_comment_vorbis_comment() {
        let bytes = flac_fixture(&[
            "TITLE=Blue Train",
            "COMMENT=Ripped from vinyl, 2019",
            "COMPOSER=John Coltrane",
        ]);
        let mut src = SliceSource::new(&bytes);
        let (tags, _facts) = read_owned(&mut src).unwrap();
        assert_eq!(tags.comment.as_deref(), Some("Ripped from vinyl, 2019"));
        assert_eq!(tags.composer.as_deref(), Some("John Coltrane"));
    }

    #[test]
    fn read_owned_has_no_comment_when_untagged() {
        let bytes = flac_fixture(&["TITLE=X"]);
        let mut src = SliceSource::new(&bytes);
        let (tags, _facts) = read_owned(&mut src).unwrap();
        assert_eq!(tags.comment, None);
    }

    #[test]
    fn read_owned_parses_musicbrainz_recording_id_vorbis() {
        let mbid = "d6d5e8e6-1234-4abc-9def-0123456789ab";
        // MUSICBRAINZ_TRACKID is the *recording* id; MUSICBRAINZ_RELEASETRACKID is a
        // different one and must NOT be picked up.
        let bytes = flac_fixture(&[
            "TITLE=Blue Train",
            &format!("MUSICBRAINZ_TRACKID={mbid}"),
            "MUSICBRAINZ_RELEASETRACKID=release-track-ignored",
        ]);
        let mut src = SliceSource::new(&bytes);
        let (tags, _facts) = read_owned(&mut src).unwrap();
        assert_eq!(tags.musicbrainz_recording_id.as_deref(), Some(mbid));
    }

    #[test]
    fn read_owned_has_no_musicbrainz_id_when_untagged() {
        let bytes = flac_fixture(&["TITLE=X"]);
        let mut src = SliceSource::new(&bytes);
        let (tags, _facts) = read_owned(&mut src).unwrap();
        assert_eq!(tags.musicbrainz_recording_id, None);
    }

    #[test]
    fn read_owned_parses_replaygain_vorbis_comments() {
        let bytes = flac_fixture(&[
            "TITLE=Blue Train",
            "REPLAYGAIN_TRACK_GAIN=-7.89 dB",
            "REPLAYGAIN_ALBUM_GAIN=-8.52 dB",
            "REPLAYGAIN_TRACK_PEAK=0.988",
            "REPLAYGAIN_ALBUM_PEAK=0.995",
        ]);
        let mut src = SliceSource::new(&bytes);
        let (tags, _facts) = read_owned(&mut src).unwrap();

        assert_eq!(tags.track_gain_db, Some(-7.89));
        assert_eq!(tags.album_gain_db, Some(-8.52));
        assert_eq!(tags.track_peak, Some(0.988));
        assert_eq!(tags.album_peak, Some(0.995));
    }

    #[test]
    fn read_owned_reads_r128_gain_when_no_replaygain() {
        // Opus/Vorbis R128_*_GAIN is a Q7.8 integer: -2314 / 256 = -9.039 dB.
        let bytes = flac_fixture(&["TITLE=X", "R128_TRACK_GAIN=-2314", "R128_ALBUM_GAIN=512"]);
        let mut src = SliceSource::new(&bytes);
        let (tags, _facts) = read_owned(&mut src).unwrap();

        assert!((tags.track_gain_db.unwrap() - (-9.04)).abs() < 0.01);
        assert_eq!(tags.album_gain_db, Some(2.0)); // 512 / 256
    }

    #[test]
    fn read_owned_prefers_replaygain_over_r128_either_order() {
        // RG wins over R128 regardless of which appears first in the stream.
        let rg_first = flac_fixture(&["REPLAYGAIN_TRACK_GAIN=-6.00 dB", "R128_TRACK_GAIN=-2314"]);
        let (tags, _) = read_owned(&mut SliceSource::new(&rg_first)).unwrap();
        assert_eq!(tags.track_gain_db, Some(-6.0), "RG first");

        let r128_first = flac_fixture(&["R128_TRACK_GAIN=-2314", "REPLAYGAIN_TRACK_GAIN=-6.00 dB"]);
        let (tags, _) = read_owned(&mut SliceSource::new(&r128_first)).unwrap();
        assert_eq!(tags.track_gain_db, Some(-6.0), "R128 first, RG still wins");
    }

    #[test]
    fn read_owned_parses_replaygain_id3_txxx() {
        use crate::testfix::{id3v23, txxx_frame};
        let tag = id3v23(&[
            txxx_frame("replaygain_track_gain", "-7.89 dB"),
            txxx_frame("replaygain_track_peak", "0.988"),
        ]);
        let mut src = SliceSource::new(&tag);
        let (tags, _facts) = read_owned(&mut src).unwrap();

        assert_eq!(tags.track_gain_db, Some(-7.89));
        assert_eq!(tags.track_peak, Some(0.988));
    }

    #[test]
    fn read_owned_collects_date_and_original_date_from_id3() {
        // TDRC (release) and TDOR (original-release) on a reissue/remaster
        // land in two distinct `Tags` fields.
        use crate::testfix::{id3v23, text_frame};
        let tag = id3v23(&[text_frame(b"TDRC", "2015"), text_frame(b"TDOR", "1973")]);
        let mut src = SliceSource::new(&tag);
        let (tags, _facts) = read_owned(&mut src).unwrap();

        assert_eq!(tags.date.as_deref(), Some("2015"));
        assert_eq!(tags.original_date.as_deref(), Some("1973"));
    }

    /// End-to-end acceptance for issue #26: a real `opusenc`-produced Opus file
    /// carrying a `METADATA_BLOCK_PICTURE` cover must surface a [`Picture`]
    /// (so `has_art` is true) and hand back the exact embedded image bytes
    /// through the full public `read_owned` + `read_picture_bytes` path.
    #[test]
    fn opus_fixture_with_embedded_art_reports_has_art_and_returns_the_image() {
        use crate::{MimeType, PictureKind};

        let data = include_bytes!("../testdata/opus-cover.opus");

        let mut src = SliceSource::new(data);
        let (tags, _facts) = read_owned(&mut src).unwrap();

        // `has_art`: the embedded cover surfaces as a Picture descriptor.
        assert!(
            !tags.pictures.is_empty(),
            "embedded Ogg cover must surface as a Picture (has_art)"
        );
        let pic = tags
            .pictures
            .iter()
            .find(|p| matches!(p.usage, PictureKind::FrontCover))
            .unwrap_or(&tags.pictures[0]);
        assert_eq!(
            pic.encoding,
            DataEncoding::Base64,
            "Ogg pictures are lazy base64 descriptors"
        );

        // The bytes round-trip and their leading magic matches the declared MIME.
        let mut src2 = SliceSource::new(data);
        let img = read_picture_bytes(&mut src2, pic).unwrap();
        assert!(!img.is_empty(), "decoded cover image must be non-empty");
        match pic.mime {
            MimeType::Png => {
                assert_eq!(&img[..8], b"\x89PNG\r\n\x1a\n", "PNG magic");
            }
            MimeType::Jpeg => {
                assert_eq!(&img[..3], b"\xFF\xD8\xFF", "JPEG magic");
            }
            MimeType::Other => {}
        }
    }

    #[test]
    fn read_owned_splits_vorbis_disc_and_track_n_over_total() {
        // Regression: `DISCNUMBER=2/3` used to fail `parse()` and become `None`
        // (the importer then defaulted it to disc 1).
        let bytes = flac_fixture(&["DISCNUMBER=2/3", "TRACKNUMBER=7/12"]);
        let (tags, _) = read_owned(&mut SliceSource::new(&bytes)).unwrap();
        assert_eq!((tags.disc, tags.disc_total), (Some(2), Some(3)));
        assert_eq!((tags.track, tags.track_total), (Some(7), Some(12)));
    }

    #[test]
    fn read_owned_reads_totaldiscs_and_tolerates_padding() {
        let bytes = flac_fixture(&["DISCNUMBER= 01 ", "TOTALDISCS=4"]);
        let (tags, _) = read_owned(&mut SliceSource::new(&bytes)).unwrap();
        assert_eq!((tags.disc, tags.disc_total), (Some(1), Some(4)));
    }

    #[test]
    fn read_owned_collects_disc_subtitle_and_mb_album_id() {
        let bytes = flac_fixture(&[
            "DISCSUBTITLE=Mondstadt",
            "DISCSUBTITLE=ignored second value",
            "MUSICBRAINZ_ALBUMID=0b1e5b0a-1111-4222-8333-444455556666",
        ]);
        let (tags, _) = read_owned(&mut SliceSource::new(&bytes)).unwrap();
        assert_eq!(tags.disc_subtitle.as_deref(), Some("Mondstadt"));
        assert_eq!(
            tags.musicbrainz_album_id.as_deref(),
            Some("0b1e5b0a-1111-4222-8333-444455556666")
        );
    }

    /// Build an RFC 9639 §8.7 CUESHEET metadata block *body*: a zeroed
    /// 128-byte MCN, zero lead-in, the is-CD flag + reserved byte, 258
    /// reserved bytes, then one entry per `tracks` (each with 0 index
    /// points), followed by a synthetic lead-out track (number 170,
    /// `lead_out_sample`, 0 index points).
    fn cuesheet_body(tracks: &[(u8, u64)], lead_out_sample: u64) -> Vec<u8> {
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

    /// A minimal FLAC: STREAMINFO (zeroed, not last) then a CUESHEET block
    /// (type 5, last) — no VORBIS_COMMENT, isolating the binary-block path
    /// from the Vorbis-comment path.
    fn flac_with_cuesheet_block(tracks: &[(u8, u64)], lead_out_sample: u64) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(b"fLaC");
        v.push(0x00); // STREAMINFO, not last
        v.extend_from_slice(&[0, 0, 34]);
        v.extend_from_slice(&[0u8; 34]);
        let body = cuesheet_body(tracks, lead_out_sample);
        v.push(0x85); // last block, type 5 = CUESHEET
        v.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
        v.extend_from_slice(&body);
        v
    }

    #[test]
    fn read_owned_reads_embedded_cuesheet_track_offsets() {
        // Two audio tracks (1 at sample 0, 2 at sample 2_646_000) plus a
        // lead-out at 3_000_000 — the lead-out must NOT appear in `embedded_cue`.
        let bytes = flac_with_cuesheet_block(&[(1, 0), (2, 2_646_000)], 3_000_000);
        let (tags, _facts) = read_owned(&mut SliceSource::new(&bytes)).unwrap();
        assert_eq!(
            tags.embedded_cue,
            Some(vec![
                EmbeddedCueTrack {
                    number: 1,
                    start_sample: 0
                },
                EmbeddedCueTrack {
                    number: 2,
                    start_sample: 2_646_000
                },
            ])
        );
    }

    #[test]
    fn read_owned_reads_the_cuesheet_vorbis_comment_text() {
        let cue_text = "FILE \"album.flac\" WAVE\n  TRACK 01 AUDIO\n    TITLE \"Intro\"\n    INDEX 01 00:00:00\n";
        let bytes = flac_fixture(&[&alloc::format!("CUESHEET={cue_text}")]);
        let (tags, _facts) = read_owned(&mut SliceSource::new(&bytes)).unwrap();
        assert_eq!(tags.cuesheet.as_deref(), Some(cue_text));
    }

    #[test]
    fn read_owned_has_no_cue_data_when_untagged() {
        // No regression: a plain FLAC with neither a CUESHEET block nor a
        // CUESHEET comment leaves both new fields `None`, and existing fields
        // still read.
        let bytes = flac_fixture(&["TITLE=x"]);
        let (tags, _facts) = read_owned(&mut SliceSource::new(&bytes)).unwrap();
        assert_eq!(tags.cuesheet, None);
        assert_eq!(tags.embedded_cue, None);
        assert_eq!(tags.title.as_deref(), Some("x"));
    }

    #[test]
    fn vorbis_lyrics_keys_set_the_lyrics_flags() {
        let (t, _) = read_owned(&mut SliceSource::new(&flac_fixture(&["TITLE=x"]))).unwrap();
        assert!(!t.has_lyrics && !t.lyrics_synced);
        let (t, _) =
            read_owned(&mut SliceSource::new(&flac_fixture(&["LYRICS=just words"]))).unwrap();
        assert!(t.has_lyrics && !t.lyrics_synced);
        let (t, _) = read_owned(&mut SliceSource::new(&flac_fixture(&[
            "UNSYNCEDLYRICS=[00:01.00]hi",
        ])))
        .unwrap();
        assert!(t.has_lyrics && t.lyrics_synced);
    }

    #[test]
    fn read_owned_captures_vorbis_synced_lyrics_text() {
        // A FLAC carrying a synced LRC `LYRICS` block surfaces the raw lyric
        // text on `lyrics_text`, alongside `has_lyrics` and the `lyrics_synced`
        // bit the `[mm:ss` timestamp sets. FLAC is the real target: the library.
        let (t, _) = read_owned(&mut SliceSource::new(&flac_fixture(&[
            "LYRICS=[00:01.00]Hi",
        ])))
        .unwrap();
        assert_eq!(t.lyrics_text.as_deref(), Some("[00:01.00]Hi"));
        assert!(t.has_lyrics && t.lyrics_synced);
    }

    #[test]
    fn owned_sink_captures_lyrics_text_from_every_source_key() {
        // The owned sink stores `lyrics_text` for each embedded-lyric source:
        // Vorbis `LYRICS`/`UNSYNCEDLYRICS`, ID3 `USLT`, MP4 `©lyr` (each arrives
        // with a `None` field and is recognized by its raw key).
        for key in ["LYRICS", "UNSYNCEDLYRICS", "USLT", "\u{00a9}lyr"] {
            let mut sink = OwnedTags::default();
            sink.text(None, key, "[00:01.00]Hi");
            assert_eq!(
                sink.tags.lyrics_text.as_deref(),
                Some("[00:01.00]Hi"),
                "{key}"
            );
            assert!(sink.tags.has_lyrics && sink.tags.lyrics_synced, "{key}");
        }
    }
}
