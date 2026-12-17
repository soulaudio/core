//! no_std, no-alloc audio tag + cover-art reader, and the file-classification
//! rules the importer and organizer share.
//!
//! [`read`] sniffs a container and streams normalized [`Field`]s + [`Picture`]
//! descriptors into a [`TagSink`], returning [`StreamFacts`] (sample rate,
//! channels, frame count, FLAC MD5) read in the same pass. Beyond tags, this
//! crate owns the rules that must be identical on both sides of the "desktop
//! bakes, device reads" split:
//! - [`side`] — the **one** side-file classifier (kind + role + disc) for the
//!   importer (which indexes scans / booklets / logs / cue sheets / lyrics) and
//!   the organizer (which moves them);
//! - [`media_info`] — header-only image dimensions (no decode) and a best-effort
//!   PDF page count for those side files;
//! - [`disc_folder`] — the `CD1` / `Disc 2 - Liyue` / `Side A` matcher that folds
//!   a disc folder into its album;
//! - [`payload`] — the retag-stable audio-payload regions the importer hashes
//!   into a track's audio key.
//!
//! See the design spec for rationale.
#![cfg_attr(not(test), no_std)] // matches soul-audio-core; std is available under `cargo test`
#![forbid(unsafe_code)]
#![deny(unconditional_recursion)]

use soul_audio_core::SeekSource;

#[cfg(feature = "alloc")]
extern crate alloc;

/// No-alloc base64 decode, exposed for the desktop layer to decode a
/// [`Picture`] whose `encoding` is [`DataEncoding::Base64`] (an Ogg
/// `METADATA_BLOCK_PICTURE` comment value) into raw picture bytes.
pub use base64::decode_into;
#[cfg(feature = "alloc")]
pub use owned::{Tags, read_owned, read_picture_bytes};

mod adts;
mod aiff;
mod base64;
mod caf;
mod dff;
/// Disc-folder name matcher (`CD1`, `Disc 2 - Liyue`, `Side A`) — the single
/// rule the importer and the organizer share for "this folder is one disc of an
/// album". `no_std`, no-alloc.
pub mod disc_folder;
mod dsf;
mod id3v2;
mod locate;
mod matroska;
pub mod media_info;
mod mp3;
mod mp4;
mod ogg;
#[cfg(feature = "alloc")]
mod owned;
/// Retag-stable audio payload regions (the importer hashes them into the
/// audio key). `no_std`, no-alloc.
pub mod payload;
mod riff;
pub mod side;
#[cfg(test)]
pub(crate) mod testfix;
mod util;
mod vorbis;
mod wavpack;

/// Normalized tag field, modeled on Symphonia's StandardTag (player subset).
#[non_exhaustive]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Field {
    Title,
    Artist,
    Album,
    AlbumArtist,
    /// Explicit multi-value artist list (Vorbis `ARTISTS`, the Picard
    /// convention): one occurrence per credited artist entity. Preferred over
    /// splitting the singular [`Field::Artist`] display string.
    Artists,
    /// Explicit multi-value album-artist list (Vorbis `ALBUMARTISTS`).
    AlbumArtists,
    /// Compilation flag (a Various-Artists release): ID3 `TCMP`, Vorbis
    /// `COMPILATION`/`ITUNESCOMPILATION`, MP4 `cpil`. Value "1"/"true" is set.
    Compilation,
    TrackNumber,
    TrackTotal,
    DiscNumber,
    DiscTotal,
    /// Per-disc subtitle ("Mondstadt"): Vorbis/APE `DISCSUBTITLE`, ID3v2.4
    /// `TSST`, MP4 freeform `----:com.apple.iTunes:DISCSUBTITLE`.
    DiscSubtitle,
    /// The main release/recording date (ID3 `TDRC`/`TYER`, Vorbis `DATE`, MP4 `©day`).
    Date,
    /// The ORIGINAL release date of a reissue/remaster (ID3 `TDOR`/`TORY`,
    /// Vorbis `ORIGINALDATE`/`ORIGINALYEAR`, MP4 freeform `ORIGINALDATE`). The
    /// audiophile-canonical "year" prefers this, falling back to `Date`.
    OriginalDate,
    Genre,
    /// Free-text comment: Vorbis `COMMENT`, ID3 `COMM` (its language + descriptor
    /// are skipped, only the text surfaces), MP4 `©cmt`. A single value (first wins).
    Comment,
    /// Composer credit (writing role): Vorbis `COMPOSER`, ID3 `TCOM`, MP4 `©wrt`. Multi-value.
    Composer,
    /// Producer credit (production role): Vorbis `PRODUCER`, ID3 `TXXX:PRODUCER` /
    /// `TIPL:producer`, MP4 freeform `PRODUCER`. Multi-value.
    Producer,
    /// Remixer credit ("interpreted/remixed by"): Vorbis `REMIXER`/`MIXARTIST`, ID3 `TPE4`,
    /// MP4 freeform `REMIXER`. Multi-value.
    Remixer,
    /// Artist sort-name ("Clapton, Eric"). Vorbis `ARTISTSORT`, ID3 `TSOP`, MP4 `soar`.
    ArtistSort,
    /// Album-artist sort-name. Vorbis `ALBUMARTISTSORT`, ID3 `TSO2`, MP4 `soaa`.
    AlbumArtistSort,
    /// ReplayGain track gain, value a dB string like `"-7.89 dB"`. Vorbis
    /// `REPLAYGAIN_TRACK_GAIN`, ID3 `TXXX:replaygain_track_gain`, MP4
    /// `----:com.apple.iTunes:replaygain_track_gain`.
    ReplayGainTrackGain,
    /// ReplayGain album gain (dB string). Vorbis `REPLAYGAIN_ALBUM_GAIN` etc.
    ReplayGainAlbumGain,
    /// ReplayGain track peak — a linear full-scale float like `"0.988"` (1.0 =
    /// 0 dBFS). Vorbis `REPLAYGAIN_TRACK_PEAK` etc.
    ReplayGainTrackPeak,
    /// ReplayGain album peak (linear float). Vorbis `REPLAYGAIN_ALBUM_PEAK` etc.
    ReplayGainAlbumPeak,
    /// EBU R128 track gain: value is a signed **integer** in Q7.8 fixed-point dB
    /// (`gain_db = value / 256`), referenced to -23 LUFS. Vorbis/Opus
    /// `R128_TRACK_GAIN`.
    R128TrackGain,
    /// EBU R128 album gain (Q7.8 integer dB). Vorbis/Opus `R128_ALBUM_GAIN`.
    R128AlbumGain,
    /// The MusicBrainz **recording** MBID (a UUID) — the stable identity key for
    /// enrichment. Despite the historical names it is the *recording* id, not the
    /// release-track id: Vorbis `MUSICBRAINZ_TRACKID`, MP4
    /// `----:com.apple.iTunes:MusicBrainz Track Id`, ID3 `UFID` owner
    /// `http://musicbrainz.org` (and the occasional `TXXX:MusicBrainz Recording Id`).
    MusicBrainzRecordingId,
    /// The MusicBrainz **release** MBID (a UUID) — splits two releases of one
    /// title dumped in one folder. Vorbis/APE `MUSICBRAINZ_ALBUMID`, ID3
    /// `TXXX:MusicBrainz Album Id`, MP4 `----:com.apple.iTunes:MusicBrainz Album Id`.
    MusicBrainzAlbumId,
    /// A MusicBrainz **artist** MBID (a UUID), the stable identity of a credited
    /// artist. Multi-value: one per credited artist, paired positionally with the
    /// `Artists` (`ARTISTS` plural) list. Vorbis `MUSICBRAINZ_ARTISTID`, ID3
    /// `TXXX:MusicBrainz Artist Id`, MP4 `----:com.apple.iTunes:MusicBrainz Artist Id`.
    MusicBrainzArtistId,
    /// A MusicBrainz **album-artist** MBID (a UUID). Multi-value, paired positionally
    /// with the `AlbumArtists` (`ALBUMARTISTS` plural) list. Vorbis
    /// `MUSICBRAINZ_ALBUMARTISTID`, ID3 `TXXX:MusicBrainz Album Artist Id`, MP4
    /// `----:com.apple.iTunes:MusicBrainz Album Artist Id`.
    MusicBrainzAlbumArtistId,
    /// The full text of a FLAC/Ogg `CUESHEET` Vorbis comment: a cue sheet
    /// embedded as a tag, carrying the per-track titles the binary FLAC
    /// CUESHEET metadata block does not. Routed to `owned::Tags::cuesheet`.
    Cuesheet,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MimeType {
    Jpeg,
    Png,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PictureKind {
    FrontCover,
    BackCover,
    Artist,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DataEncoding {
    Raw,
    Base64,
}

/// A cover-art *descriptor* — never the bytes. `Copy`, no borrows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Picture {
    pub usage: PictureKind,
    pub mime: MimeType,
    pub encoding: DataEncoding,
    pub data_offset: u64,
    pub data_len: u32,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// One audio track from a FLAC/embedded CUESHEET metadata block (RFC 9639
/// §8.7): its track number (`1..=99`; the lead-out, numbered 170 or 255, is
/// never represented by this type) and its start offset in samples. Carries
/// no title — the binary block has none; a `CUESHEET` Vorbis comment (see
/// `owned::Tags::cuesheet`) is the only source of per-track titles for an
/// embedded cue. `Copy`, no borrows, so it is cheap to stream through
/// [`TagSink::cue_track`] without allocating.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EmbeddedCueTrack {
    pub number: u8,
    pub start_sample: u64,
}

/// Cheap stream facts read from the container header during the same walk.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct StreamFacts {
    pub total_frames: Option<u64>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u16>,
    /// Bits per sample (PCM depth; `1` for DSD), `None` when the container does not say.
    pub bits_per_sample: Option<u8>,
    /// FLAC STREAMINFO MD5 of the decoded audio, `None` when absent or all zero.
    pub flac_md5: Option<[u8; 16]>,
}

/// Streaming visitor. `value`/`raw_key` borrow internal scratch — copy what you keep.
pub trait TagSink {
    fn text(&mut self, field: Option<Field>, raw_key: &str, value: &str);
    fn picture(&mut self, pic: &Picture);
    /// One audio track from a FLAC/embedded CUESHEET metadata block, in file
    /// order. Default no-op: most sinks don't need per-track embedded-cue
    /// offsets; the owned snapshot layer overrides this to collect them into
    /// `owned::Tags::embedded_cue`.
    fn cue_track(&mut self, _track: EmbeddedCueTrack) {}
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TagError {
    Io,
    Malformed,
    Unsupported,
}

impl From<embedded_io::ErrorKind> for TagError {
    fn from(_: embedded_io::ErrorKind) -> Self {
        TagError::Io
    }
}

/// Read tags + facts from `src`. `scratch` holds one field value at a time.
pub fn read<S: SeekSource>(
    src: &mut S,
    scratch: &mut [u8],
    sink: &mut impl TagSink,
) -> Result<StreamFacts, TagError> {
    match locate::sniff(src)? {
        locate::Container::Flac => vorbis::read_flac(src, scratch, sink),
        locate::Container::Id3 => id3v2::read_mp3(src, scratch, sink),
        locate::Container::Wav => riff::read_wav(src, scratch, sink),
        locate::Container::Aiff => aiff::read_aiff(src, scratch, sink),
        locate::Container::Dsf => dsf::read_dsf(src, scratch, sink),
        locate::Container::Dff => dff::read_dff(src, scratch, sink),
        locate::Container::Adts => adts::read_adts(src, scratch, sink),
        locate::Container::Mp4 => mp4::read_mp4(src, scratch, sink),
        locate::Container::Ogg => ogg::read_ogg(src, scratch, sink),
        locate::Container::WavPack => wavpack::read_wavpack(src, scratch, sink),
        locate::Container::Caf => caf::read_caf(src, scratch, sink),
        locate::Container::Matroska => matroska::read_matroska(src, scratch, sink),
        _ => Err(TagError::Unsupported),
    }
}
