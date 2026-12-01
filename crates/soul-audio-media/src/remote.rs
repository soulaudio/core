//! The seam for fetching cover/side art from a remote music server (e.g. a
//! Subsonic-ish host): [`RemoteMediaSource`]. This task defines ONLY the
//! trait and its return type -- the concrete `reqwest`-backed implementation
//! that actually talks to a host lands in Phase 2. Here it exists so Task
//! 12's per-request retrieval path can take a `&dyn RemoteMediaSource`
//! without caring how (or whether) bytes are fetched over the network.
//!
//! Deliberately synchronous and blocking-shaped (`&self -> Option<T>`, no
//! `async`): the retrieval path (Task 12) runs fetches on worker threads
//! (Task 14's decode pool), not an async runtime, so the trait matches that
//! calling convention. A `None` return means "no such art, or the fetch
//! failed" -- this trait does not distinguish 404 from a network error; the
//! Phase 2 host impl is expected to log/retry internally and only ever
//! surface success-or-nothing here.

/// A fetched image, still encoded (PNG/JPEG/etc.) exactly as the remote host
/// sent it -- decoding into RGBA happens later, in this crate's `decode`
/// module, not here. `mime` is the source's content-type (e.g.
/// `"image/jpeg"`), passed through so the decode step doesn't have to sniff.
#[derive(Clone, Debug)]
pub struct EncodedImage {
    pub bytes: Vec<u8>,
    pub mime: String,
}

/// A source of remote cover/side art, addressed by the library's durable
/// `(source_uid, album_uid)` pair (see `MediaRequest::AlbumCover`/`Scan` in
/// `request.rs`). Implemented by a Phase 2 `reqwest`-backed host client;
/// this crate only consumes it through `&dyn RemoteMediaSource` so the
/// retrieval path stays testable without a real network.
///
/// `Send + Sync` because fetches happen off whatever thread calls in (the
/// decode worker pool, Task 14) and the same source instance is shared
/// across those workers.
pub trait RemoteMediaSource: Send + Sync {
    /// Fetch an album's cover art, requesting a size near `px` on the long
    /// edge (the host may ignore this and return its native size). Returns
    /// `None` if the album has no cover art, or the fetch failed.
    fn fetch_cover(&self, source_uid: u64, album_uid: u32, px: u32) -> Option<EncodedImage>;

    /// Fetch one liner-notes / insert scan image for an album, addressed by
    /// its zero-based `index` among that album's scans. Returns `None` if
    /// there is no scan at that index, or the fetch failed.
    fn fetch_side(&self, source_uid: u64, album_uid: u32, index: u32) -> Option<EncodedImage>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A deterministic test double: always returns the same fixed cover,
    /// never a side image. Exists only to prove the trait is object-safe
    /// and usable through a `Box<dyn RemoteMediaSource>`.
    struct Fake;

    impl RemoteMediaSource for Fake {
        fn fetch_cover(&self, _source_uid: u64, _album_uid: u32, _px: u32) -> Option<EncodedImage> {
            Some(EncodedImage {
                bytes: vec![1, 2, 3],
                mime: "image/png".into(),
            })
        }

        fn fetch_side(
            &self,
            _source_uid: u64,
            _album_uid: u32,
            _index: u32,
        ) -> Option<EncodedImage> {
            None
        }
    }

    #[test]
    fn boxed_dyn_remote_media_source_returns_the_fixed_cover() {
        // This line only compiles if `RemoteMediaSource` is object-safe.
        let src: Box<dyn RemoteMediaSource> = Box::new(Fake);

        let cover = src
            .fetch_cover(1, 2, 256)
            .expect("Fake always returns a cover");
        assert_eq!(cover.bytes, vec![1, 2, 3]);
        assert_eq!(cover.mime, "image/png");

        assert!(src.fetch_side(1, 2, 0).is_none());
    }

    /// Guards the `Send + Sync` supertraits: a boxed trait object must stay
    /// `Send + Sync` so it can be shared across the decode worker pool
    /// (Task 14). This does not run anything -- if it compiles, it passes.
    fn _assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn boxed_dyn_remote_media_source_is_send_and_sync() {
        let _ = _assert_send_sync::<Box<dyn RemoteMediaSource>>;
    }
}
