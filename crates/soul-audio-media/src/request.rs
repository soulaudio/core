//! The media request model: what a caller asks for (`MediaRequest`), what
//! identifies a settable custom-art entity (`MediaEntity`), the decode result
//! shape (`Image`/`MediaFrame`), and the internal cache key the mem/disk
//! caches index by.
//!
//! Mirrors the app's `media/key.rs`/`media/mod.rs` request model, but `Image`
//! here is raw RGBA (`Vec<u8>`), not `rune::Image` — this crate stays
//! headless/GPU-free so it is testable without a windowing system.
//!
//! `MediaEntity::Album` is keyed by [`AlbumKey`] — a durable `.soulidx` uid
//! pair for a cataloged album, or an app-supplied path identity for an
//! ephemeral source that has no minted uid yet — not by a bare title or uid,
//! so a custom cover survives a rescan and a multi-source uid collision.
//! [`MediaFrame::source`] carries the [`ArtSource`] `MediaStore` resolved for
//! `full` (embedded/external/remote/custom/generated), so a caller can tell
//! real art from the deterministic fallback without re-deriving it.

/// Raw decoded pixels, row-major, 4 bytes (RGBA8) per pixel.
pub type Rgba = Vec<u8>;

/// The size a caller wants an image rendered at: logical pixels and the
/// display's scale factor (so a 1x request and a 2x request for the "same"
/// on-screen size resolve to different source resolutions).
#[derive(Clone, Copy, Debug)]
pub struct DisplaySize {
    pub px: f32,
    pub scale: f32,
}

/// Which quality rung a cached/requested image sits at: a tiny instant
/// placeholder, a decoded-but-downscaled thumbnail, or the full decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tier {
    Placeholder,
    Thumb,
    Full,
}

/// Where a resolved image came from. The app reads this to tell REAL art
/// (anything but `Generated`) from the deterministic generated fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArtSource {
    /// A track's embedded front picture.
    Embedded,
    /// An external cover file next to the track / in an art subdir.
    External,
    /// A `RemoteMediaSource` fetch (cover or side).
    Remote,
    /// A user-set override from the `CustomStore`.
    Custom,
    /// A deterministic generated PNG — NOT real art.
    Generated,
}

/// What a caller is asking `MediaStore` for. Each variant names a different
/// resolution path (Task 12's `retrieve`): a track's embedded/external cover,
/// an album cover addressed by its durable `(source_uid, album_uid)` pair, a
/// per-artist avatar, a liner-notes scan image, a deterministic generated
/// cover, or an arbitrary custom-art entity.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum MediaRequest {
    /// `TrackId` (compound: packs the source into the id, see
    /// `soul-audio-multicatalog::pack`).
    TrackCover(u32),
    AlbumCover {
        source_uid: u64,
        album_uid: u32,
    },
    ArtistAvatar {
        cover_id: u32,
        seed: Option<u64>,
    },
    Scan {
        source_uid: u64,
        album_uid: u32,
        index: u32,
    },
    /// A deterministic generated cover, keyed by its seed (Task 10).
    Generated(u64),
    /// An entity whose art may have been overridden by the user (Task 13's
    /// `CustomStore`).
    Custom(MediaEntity),
}

/// How an album is identified for custom-art storage. Mirrors the app's
/// `AlbumIdentity`: a durable `.soulidx` uid pair, OR an app-supplied path key
/// for an ephemeral source (`source_uid == 0`, no minted uid). Core never
/// COMPUTES a `Path` key (that needs catalog/path knowledge it must not pull
/// in) — the app passes the string.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AlbumKey {
    Uid { source_uid: u64, album_uid: u32 },
    Path(String),
}

/// An entity the custom-art store (Task 13) can hold a user-set override for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum MediaEntity {
    Album(AlbumKey),
    Artist(String),
}

/// A progressively-ready decode result: the placeholder is available near
/// instantly (ThumbHash or a blur), `full` fills in once the real decode (or
/// cache hit) completes. `source` carries `full`'s provenance once known.
#[derive(Clone, Debug)]
pub struct MediaFrame {
    pub full: Option<Image>,
    pub placeholder: Option<Image>,
    /// `Some(..)` once `full`'s provenance is known (a fresh decode or a warm
    /// mem hit). `None` on a cold disk hit (the provenance byte is not retained
    /// on disk) and on placeholder-only frames — `is_real_art()` stays correct
    /// regardless.
    pub source: Option<ArtSource>,
}

impl MediaFrame {
    /// Total real-vs-generated predicate, correct on EVERY path (fresh decode,
    /// warm mem hit, cold disk hit). A present `full` whose source is not
    /// `Generated` is real art; generated art ALWAYS carries `Some(Generated)`,
    /// and generated art is never disk-cached, so a disk hit (source `None`)
    /// is always real.
    #[must_use]
    pub fn is_real_art(&self) -> bool {
        self.full.is_some() && self.source != Some(ArtSource::Generated)
    }
}

/// Raw decoded RGBA pixels. Not `rune::Image`: this crate is headless and
/// GPU-free, so it is testable without a windowing system — the host crate
/// (the app) is responsible for uploading this to its own texture type.
#[derive(Clone, Debug)]
pub struct Image {
    pub w: u32,
    pub h: u32,
    pub rgba: Rgba,
}

/// The mem/disk caches' (Tasks 8-9) index key: a request at a given tier and
/// size bucket. Not part of the public API — callers only ever see
/// `MediaRequest`/`DisplaySize`; the bucket resolution is an implementation
/// detail of the cache.
#[allow(dead_code)] // indexes ByteLru/DiskThumbCache once Tasks 8-9 land
pub(crate) type CacheKey = (MediaRequest, Tier, u32);

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn media_request_round_trips_through_a_hashmap() {
        let mut map: HashMap<MediaRequest, u32> = HashMap::new();
        map.insert(MediaRequest::TrackCover(7), 1);
        map.insert(
            MediaRequest::AlbumCover {
                source_uid: 1,
                album_uid: 2,
            },
            2,
        );
        map.insert(
            MediaRequest::ArtistAvatar {
                cover_id: 3,
                seed: Some(99),
            },
            3,
        );
        map.insert(
            MediaRequest::Scan {
                source_uid: 1,
                album_uid: 2,
                index: 0,
            },
            4,
        );
        map.insert(MediaRequest::Generated(42), 5);
        map.insert(MediaRequest::Custom(MediaEntity::Artist("Boris".into())), 6);

        assert_eq!(map.get(&MediaRequest::TrackCover(7)), Some(&1));
        assert_eq!(
            map.get(&MediaRequest::AlbumCover {
                source_uid: 1,
                album_uid: 2,
            }),
            Some(&2)
        );
        assert_eq!(
            map.get(&MediaRequest::ArtistAvatar {
                cover_id: 3,
                seed: Some(99),
            }),
            Some(&3)
        );
        assert_eq!(
            map.get(&MediaRequest::Scan {
                source_uid: 1,
                album_uid: 2,
                index: 0,
            }),
            Some(&4)
        );
        assert_eq!(map.get(&MediaRequest::Generated(42)), Some(&5));
        assert_eq!(
            map.get(&MediaRequest::Custom(MediaEntity::Artist("Boris".into()))),
            Some(&6)
        );

        // A distinct request (different track id) must not collide.
        assert_eq!(map.get(&MediaRequest::TrackCover(8)), None);

        assert_eq!(
            map.len(),
            6,
            "six distinct requests must stay distinct keys"
        );
    }

    #[test]
    fn media_entity_distinguishes_album_and_artist() {
        let album = MediaEntity::Album(AlbumKey::Uid {
            source_uid: 1,
            album_uid: 2,
        });
        let artist = MediaEntity::Artist("Boris".into());
        assert_ne!(album, artist);
        assert_eq!(
            album.clone(),
            MediaEntity::Album(AlbumKey::Uid {
                source_uid: 1,
                album_uid: 2,
            })
        );
    }

    #[test]
    fn album_key_distinguishes_uid_from_path_identity() {
        let uid = MediaEntity::Album(AlbumKey::Uid {
            source_uid: 1,
            album_uid: 2,
        });
        let path = MediaEntity::Album(AlbumKey::Path("src/Artist/Album".into()));
        assert_ne!(
            uid, path,
            "a uid album and a path-identity album are distinct"
        );
        assert_eq!(
            uid.clone(),
            MediaEntity::Album(AlbumKey::Uid {
                source_uid: 1,
                album_uid: 2,
            })
        );
        assert_ne!(uid, MediaEntity::Artist("x".into()));
    }

    #[test]
    fn cache_key_is_a_request_tier_bucket_triple() {
        let a: CacheKey = (MediaRequest::TrackCover(1), Tier::Thumb, 64);
        let b: CacheKey = (MediaRequest::TrackCover(1), Tier::Full, 64);
        assert_ne!(a, b, "tier must be part of the cache key identity");
    }

    #[test]
    fn display_size_and_image_carry_the_expected_fields() {
        let size = DisplaySize {
            px: 48.0,
            scale: 2.0,
        };
        assert_eq!(size.px, 48.0);
        assert_eq!(size.scale, 2.0);

        let img = Image {
            w: 2,
            h: 1,
            rgba: vec![0, 0, 0, 255, 255, 255, 255, 255],
        };
        assert_eq!(img.rgba.len(), (img.w * img.h * 4) as usize);

        let frame = MediaFrame {
            full: Some(img.clone()),
            placeholder: None,
            source: None,
        };
        assert!(frame.full.is_some());
        assert!(frame.placeholder.is_none());
    }

    #[test]
    fn is_real_art_is_total_across_fresh_mem_and_disk_paths() {
        let img = Image {
            w: 1,
            h: 1,
            rgba: vec![0, 0, 0, 255],
        };
        // Fresh/mem real art: full present, source a real variant.
        let real = MediaFrame {
            full: Some(img.clone()),
            placeholder: None,
            source: Some(ArtSource::Embedded),
        };
        assert!(real.is_real_art());
        // Cold disk hit: full present, source None (provenance byte not on disk) -> still real.
        let disk = MediaFrame {
            full: Some(img.clone()),
            placeholder: None,
            source: None,
        };
        assert!(
            disk.is_real_art(),
            "a disk-served thumb is real even with no source byte"
        );
        // Generated fallback: full present but source Generated -> NOT real art.
        let generated = MediaFrame {
            full: Some(img.clone()),
            placeholder: None,
            source: Some(ArtSource::Generated),
        };
        assert!(!generated.is_real_art());
        // Nothing decoded yet -> not real.
        let empty = MediaFrame {
            full: None,
            placeholder: None,
            source: None,
        };
        assert!(!empty.is_real_art());
    }
}
