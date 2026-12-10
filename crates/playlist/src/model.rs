//! The playlist data model: pure, in-memory, serde-friendly (behind the
//! optional `serde` feature). No filesystem or host I/O here (that is a
//! caller's on-disk store); this just holds the structure a playlist is
//! edited through (reorder, remove) and the `slugify` helper a folder
//! builder can use for a legible on-disk name.

use alloc::string::String;
use alloc::vec::Vec;

use crate::locator::{TrackLocator, TrackSnapshot};
use crate::track_ref::{HexU64, TrackRef};

/// A playlist's stable identity. Never reused across playlists, even after
/// one is deleted (so a stale reference, e.g. from a crashed write, can't
/// silently resolve to a different playlist).
pub type PlaylistId = u64;

/// One track in a playlist: the durable [`TrackLocator`] it resolves through
/// plus the [`TrackSnapshot`] captured when it was added (so the row renders
/// even if the source is unreachable or has since been retagged), an optional
/// MusicBrainz id, and (v9) the stable [`TrackRef`] and audio key that
/// [`ResolvedPlaylist::resolve_with`](crate::ResolvedPlaylist::resolve_with)
/// resolves by.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PlaylistEntry {
    pub locator: TrackLocator,
    pub snapshot: TrackSnapshot,
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub mbid: Option<String>,
    /// The track's stable `(source_uid, uid)` (.soulidx v9): resolved first,
    /// without streaming the catalog. Absent on entries written before v9
    /// (and then filled in by a head healing the entry). Read leniently: a
    /// malformed or wrong-typed value loads as `None` (the entry then
    /// resolves by its fallbacks and heals) instead of failing the playlist.
    #[cfg_attr(
        feature = "serde",
        serde(
            default,
            deserialize_with = "crate::track_ref::lenient",
            skip_serializing_if = "Option::is_none"
        )
    )]
    pub track_ref: Option<TrackRef>,
    /// The track's audio key (.soulidx v9; `0`/absent = none): the fallback
    /// after the locator, matching a moved or re-rooted file by content.
    /// Read leniently, like `track_ref`.
    #[cfg_attr(
        feature = "serde",
        serde(
            default,
            deserialize_with = "crate::track_ref::lenient",
            skip_serializing_if = "Option::is_none"
        )
    )]
    pub audio_key: Option<HexU64>,
}

/// A user-created, ordered collection of tracks.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Playlist {
    pub id: PlaylistId,
    pub name: String,
    /// A short, free-text description (Spotify-style). `None`/absent = no
    /// description; skipped on write, so a playlist saved before this field
    /// existed stays byte-identical until a description is set.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub description: Option<String>,
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub custom_cover: Option<String>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub entries: Vec<PlaylistEntry>,
}

impl Playlist {
    /// Moves the entry at `from` to land at index `to`, shifting entries
    /// between the two positions. Both indices are validated against the
    /// current length; if either is out of range this is a no-op and
    /// returns `false`.
    pub fn move_entry(&mut self, from: usize, to: usize) -> bool {
        let len = self.entries.len();
        if from >= len || to >= len {
            return false;
        }
        let entry = self.entries.remove(from);
        self.entries.insert(to, entry);
        true
    }

    /// Removes and returns the entry at `index`, or `None` if `index` is out
    /// of range.
    pub fn remove_entry(&mut self, index: usize) -> Option<PlaylistEntry> {
        if index >= self.entries.len() {
            return None;
        }
        Some(self.entries.remove(index))
    }
}

/// Builds a filesystem-safe, legible slug from a display name: lowercased,
/// with every run of characters outside `[a-z0-9]` collapsed to a single
/// `-`, leading/trailing `-` trimmed, and the result capped at 40 bytes
/// (trimming a trailing `-` that truncation may have exposed). Returns `""`
/// if nothing legible remains (e.g. an all-whitespace or all-punctuation
/// name).
///
/// This is never the playlist's identity (that is [`PlaylistId`]); it is
/// only ever a human-legible on-disk name, so collisions and reserved
/// Windows device names (`CON`, `NUL`, ...) are handled by a caller's folder
/// builder, not here.
#[must_use]
pub fn slugify(name: &str) -> String {
    let lowered = name.to_lowercase();
    let mut slug = String::with_capacity(lowered.len());
    let mut pending_dash = false;
    for ch in lowered.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            if pending_dash && !slug.is_empty() {
                slug.push('-');
            }
            pending_dash = false;
            slug.push(ch);
        } else {
            pending_dash = true;
        }
    }
    if slug.len() > 40 {
        slug.truncate(40);
        while slug.ends_with('-') {
            slug.pop();
        }
    }
    slug
}

#[cfg(test)]
mod tests {
    use alloc::format;

    use super::*;

    fn pl(titles: &[&str]) -> Playlist {
        Playlist {
            id: 1,
            name: "test".into(),
            description: None,
            custom_cover: None,
            entries: titles
                .iter()
                .map(|title| PlaylistEntry {
                    locator: TrackLocator::Local {
                        path: format!("D:/music/{title}.flac"),
                    },
                    snapshot: TrackSnapshot {
                        title: (*title).into(),
                        artist: "Artist".into(),
                        album: "Album".into(),
                        duration_secs: 180,
                        track_no: None,
                        disc_no: None,
                    },
                    mbid: None,
                    track_ref: None,
                    audio_key: None,
                })
                .collect(),
        }
    }

    fn titles(p: &Playlist) -> Vec<&str> {
        p.entries
            .iter()
            .map(|e| e.snapshot.title.as_str())
            .collect()
    }

    #[test]
    fn slugify_sanitizes_illegal_and_unicode() {
        assert_eq!(slugify("Chill / Vibes: 2024!"), "chill-vibes-2024");
        assert_eq!(slugify("   "), "");
        assert_eq!(slugify("CON"), "con"); // reserved-name handling lives in a caller's folder builder, not here
        assert!(slugify(&"x".repeat(100)).len() <= 40);
    }

    #[test]
    fn move_entry_reorders() {
        let mut p = pl(&["a", "b", "c"]);
        assert!(p.move_entry(0, 2));
        assert_eq!(titles(&p), ["b", "c", "a"]);
        assert!(!p.move_entry(9, 0));
    }

    #[test]
    fn remove_entry_pulls_one() {
        let mut p = pl(&["a", "b", "c"]);
        assert_eq!(p.remove_entry(1).unwrap().snapshot.title, "b");
        assert_eq!(titles(&p), ["a", "c"]);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn playlist_json_roundtrips() {
        let p = pl(&["a", "b"]);
        let json = serde_json::to_string(&p).unwrap();
        let back: Playlist = serde_json::from_str(&json).unwrap();
        assert_eq!(back, p);
    }

    // `description` is optional and migration-free: absent by default and
    // skipped on write (a playlist saved before the field stays byte-identical),
    // and it round-trips once set.
    #[cfg(feature = "serde")]
    #[test]
    fn playlist_description_is_optional_and_round_trips() {
        let mut p = pl(&["a"]);
        assert_eq!(p.description, None);
        assert!(
            !serde_json::to_string(&p).unwrap().contains("description"),
            "an empty description is not written"
        );
        // A playlist file written before this field loads unchanged.
        let old = r#"{"id":7,"name":"Old","entries":[]}"#;
        let loaded: Playlist = serde_json::from_str(old).unwrap();
        assert_eq!(loaded.description, None);
        // Set, it round-trips.
        p.description = Some("Late-night listening".into());
        let back: Playlist = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert_eq!(back.description.as_deref(), Some("Late-night listening"));
    }

    // A playlist written before v9 (no `track_ref` / `audio_key`) loads
    // unchanged, and an entry without them writes exactly the old shape.
    #[cfg(feature = "serde")]
    #[test]
    fn a_pre_v9_entry_loads_and_writes_back_byte_identical() {
        let old = r#"{"locator":{"kind":"local","path":"D:/m/a.flac"},"snapshot":{"title":"A","artist":"B","album":"C","duration_secs":180},"mbid":"5b11f4ce-a62d-471e-81fc-a69a8278c7da"}"#;
        let e: PlaylistEntry = serde_json::from_str(old).unwrap();
        assert_eq!(e.track_ref, None);
        assert_eq!(e.audio_key, None);
        assert_eq!(
            e.mbid.as_deref(),
            Some("5b11f4ce-a62d-471e-81fc-a69a8278c7da")
        );
        assert_eq!(serde_json::to_string(&e).unwrap(), old);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn an_entry_with_a_ref_and_audio_key_round_trips_as_strings() {
        let mut p = pl(&["a"]);
        p.entries[0].track_ref = Some(TrackRef {
            source_uid: u64::MAX,
            uid: 9,
        });
        p.entries[0].audio_key = Some(HexU64(0x8000_0000_0000_00ff));
        let json = serde_json::to_string(&p).unwrap();
        assert!(
            json.contains(r#""track_ref":"ffffffffffffffff:9""#),
            "{json}"
        );
        assert!(json.contains(r#""audio_key":"80000000000000ff""#), "{json}");
        assert_eq!(serde_json::from_str::<Playlist>(&json).unwrap(), p);
    }
}
