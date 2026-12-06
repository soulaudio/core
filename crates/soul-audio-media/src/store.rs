//! The public `MediaStore` facade: the single entry point every caller uses to
//! ask for an image and to pump finished decodes back. Ports the app's
//! `app/src/media/mod.rs` `MediaCache` ORCHESTRATION (`image`/`resolve`/
//! `try_disk`/`build_placeholder`/`content_stamp`/`stamp_for`/`schedule`/
//! `pump`/`finish`, and the `mem`/`disk`/`inflight`/`failed`/`done`/
//! `placeholders`/`stamps` fields), adapted to be GPU-free (this crate's raw
//! RGBA [`Image`], no `rune`, no `ImageCache`).
//!
//! # What was dropped from the app port
//!
//! - **The GPU/`rune` texture indirection.** The app threaded every decode
//!   through an `ImageCache` (`cache.rgba(w, h, rgba) -> rune::Image`), a
//!   texture upload. Core has no GPU: [`Image`] (`{ w, h, rgba }`) *is* the
//!   pixel payload, so `mem` stores [`Image`] directly and [`MediaStore::get`]
//!   / [`MediaStore::pump`] hand the caller the raw RGBA to upload itself
//!   (Phase 2). The per-hit `Image` clone the app avoided (it cloned a cheap
//!   texture handle) is accepted for Phase 1.
//! - **The `scan_formats` stash.** The app stashed each scan side's catalog
//!   format because its hashed `MediaKey::Scan` could not carry identity; core's
//!   [`MediaRequest::Scan`] carries `(source_uid, album_uid, index)` un-hashed,
//!   so `retrieve` (Task 12) reads the format from the catalog itself.
//! - **`art_present`, `art_confirmed`, `generation`, the `app_handle`/`Waker`
//!   wakeup.** The UI-thread wakeup is now a plain [`MediaStore::on_ready`]
//!   callback the worker fires after pushing a completion; playlist-cover
//!   classification (art-presence) is a caller concern, out of this layer.
//!
//! # Thread model (why it is sound without `unsafe`)
//!
//! `MediaStore` is shared between ONE caller thread (the UI) and the decode
//! worker pool. The split is deliberate:
//!
//! - **Caller-thread-only state** — `mem`, `inflight`, `failed`,
//!   `placeholders`, `stamps` — lives behind `RefCell`. Every method that
//!   touches it ([`get`](MediaStore::get), [`pump`](MediaStore::pump),
//!   [`forget`](MediaStore::forget), `set_custom`/`clear_custom`) is documented
//!   as single-caller-thread, and the workers never reach it: a decode job
//!   captures only the `Arc`-shared pieces below, never `&self`. Because the
//!   `RefCell`s make `MediaStore: !Sync`, the compiler statically guarantees no
//!   `&MediaStore` crosses a thread boundary, so those cells can never be
//!   touched concurrently. This is the minimal-sharing option the task brief
//!   prefers, and it keeps the hot `get` path off atomics.
//! - **Shared state** — `done` (the completed-decode mailbox), `on_ready` (the
//!   wakeup callback), `custom` (read by `retrieve` on a worker, mutated by
//!   `set_custom` on the caller), `lib`/`remote`/`disk` (read on workers) — is
//!   `Arc` (plus a `Mutex` where a worker and the caller both write). A worker
//!   pushes its [`Completion`] through the shared `done` mailbox and calls
//!   `on_ready`; the caller later drains it via `pump`. Lock poisoning is
//!   recovered with `unwrap_or_else(|e| e.into_inner())` (never `.unwrap()`),
//!   matching `pool.rs`.
//!
//! The net effect is the app's single-threaded `RefCell` orchestration kept
//! verbatim on the caller thread, with only the mailbox + wakeup + custom store
//! promoted to thread-safe sharing for the pool.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use soul_audio_catalog::{Catalog, SideKind};
use soul_audio_library::Library;

use crate::custom::CustomStore;
use crate::decode::{Produced, decode_any_rgba, downscale_rgba};
use crate::disk::DiskThumbCache;
use crate::mem::ByteLru;
use crate::pool::{PoolHandle, Priority};
use crate::remote::RemoteMediaSource;
use crate::request::{
    ArtSource, CacheKey, DisplaySize, Image, MediaEntity, MediaFrame, MediaRequest, Tier,
};
use crate::retrieve::{nth_image_side, retrieve};
use crate::thumbhash::{placeholder_rgba, thumbhash_of};

/// The canonical set of resolution buckets, for enumerating a request's slots
/// in [`MediaStore::forget`] (the same buckets `size_bucket` folds a target to:
/// 128/256/512 for the Thumb tier, 1024/2048/4096/8192 for the Full tier).
const BUCKETS: [u32; 7] = [128, 256, 512, 1024, 2048, 4096, 8192];

/// Byte budget for the cached ThumbHash placeholders (`MediaStore::placeholders`). Each is ~2-4
/// KiB of decoded RGBA; 16 MiB holds several thousand, plenty for a visible grid, and they rebuild
/// from the hash on demand if evicted.
const PLACEHOLDER_BUDGET: usize = 16 * 1024 * 1024;

/// How long a FAILED remote fetch stays negatively cached before a later `get`
/// re-tries it (Fix F). Long enough that a cover whose host is genuinely down
/// is not re-requested every frame, short enough that recovery from a transient
/// blip feels live. Local failures ignore this (they are permanent).
const REMOTE_RETRY_TTL: Duration = Duration::from_secs(30);

/// How a caller configures a [`MediaStore`]: where the two on-disk stores live,
/// the decoded-image memory budget, and the decode-pool width. The two dirs are
/// passed in explicitly (not resolved here) so the app owns its paths and tests
/// inject tempdirs.
#[derive(Clone, Debug)]
pub struct MediaConfig {
    /// Root for the persistent content-addressed disk thumb cache (Task 9).
    pub cache_dir: PathBuf,
    /// Root for the user's custom-art store (Task 13).
    pub custom_dir: PathBuf,
    /// Byte budget for decoded images held in memory (Task 8 `ByteLru`).
    pub mem_budget: usize,
    /// Decode-pool worker count (`0` is clamped up to `1`).
    pub workers: usize,
}

/// The wakeup callback a worker fires after a completion lands, held in an `Arc`
/// so the worker and `on_ready` share it. Stored as an `Arc<dyn Fn>` (not a
/// `Box`) so the worker can clone it out from under the lock and invoke it
/// unlocked — a user callback must never run while this `Mutex` is held.
type OnReady = Mutex<Option<Arc<dyn Fn() + Send + Sync + 'static>>>;

/// A decode that finished on the pool, waiting to be pumped into the cache on
/// the caller thread. Unlike the app (which carried the still-`Encoded`
/// `Produced` and did the final GPU upload in `finish`), core decodes all the
/// way to raw RGBA on the worker, so this carries a ready [`Image`]. The
/// `Option<Vec<u8>>` is the ThumbHash sidecar the worker produced (so `finish`
/// builds the placeholder without re-hashing), and the `Option<u64>` is the
/// content stamp the decode was scheduled for, so `finish` can DROP a
/// completion whose source was `forget`-ten under it (the staleness guard).
/// The trailing [`ArtSource`] is the provenance `retrieve` resolved for this
/// request, stored beside the image in `mem` and set on the returned
/// `MediaFrame`. On a `Ready::Failed` completion it is the inert
/// `ArtSource::Generated` default and is never read.
type Completion = (CacheKey, Ready, Option<Vec<u8>>, Option<u64>, ArtSource);

/// The decoded outcome a worker hands back: real pixels, or a permanent failure
/// to negatively cache.
enum Ready {
    Image(Image),
    Failed,
}

/// The sanctioned public media API: request an image, pump finished decodes,
/// manage custom art. See the module docs for the thread model.
pub struct MediaStore {
    // --- shared with the decode workers (Arc, + Mutex where both sides write) ---
    lib: Arc<Library>,
    remote: Arc<dyn RemoteMediaSource>,
    disk: Arc<DiskThumbCache>,
    custom: Arc<Mutex<CustomStore>>,
    /// A shared EMPTY custom store (no art, no directory), handed to non-`Custom` decode jobs so
    /// they resolve WITHOUT taking the `custom` mutex (which otherwise serialized every worker's
    /// resolve phase). Built once; cloned into each job as a cheap `Arc`.
    empty_custom: Arc<CustomStore>,
    done: Arc<Mutex<VecDeque<Completion>>>,
    on_ready: Arc<OnReady>,
    // --- caller-thread only (RefCell; `MediaStore: !Sync` keeps it sound) ---
    pool: PoolHandle,
    mem: RefCell<ByteLru<CacheKey>>,
    inflight: RefCell<HashSet<CacheKey>>,
    /// Negatively-cached decodes. `None` = a permanent failure (a genuinely
    /// missing or undecodable LOCAL file: retrying it every frame would hammer
    /// the disk for nothing). `Some(deadline)` = a REMOTE fetch that failed; it
    /// is retried once the deadline passes, so one network blip does not blacklist
    /// a cover for the whole session (Fix F). Cleared by [`forget`](Self::forget).
    failed: RefCell<HashMap<CacheKey, Option<Instant>>>,
    /// Byte-BOUNDED (not an unbounded map): each placeholder is a tiny decoded ThumbHash RGBA,
    /// but browsing a 1M-album grid would otherwise accumulate one per distinct slot forever.
    /// They are cheap to rebuild from the hash, so evicting the LRU under a small budget is free.
    placeholders: RefCell<ByteLru<CacheKey>>,
    stamps: RefCell<HashMap<MediaRequest, Option<u64>>>,
}

impl MediaStore {
    /// Build a store over a real [`Library`], a remote source (Task 11), and a
    /// [`MediaConfig`]. Opens the disk + custom stores at the configured dirs
    /// and spins up the decode pool; `on_ready` starts unset.
    #[must_use]
    pub fn new(lib: Arc<Library>, remote: Arc<dyn RemoteMediaSource>, cfg: MediaConfig) -> Self {
        Self {
            lib,
            remote,
            disk: Arc::new(DiskThumbCache::open(cfg.cache_dir)),
            custom: Arc::new(Mutex::new(CustomStore::open(cfg.custom_dir))),
            empty_custom: Arc::new(CustomStore::empty()),
            done: Arc::new(Mutex::new(VecDeque::new())),
            on_ready: Arc::new(Mutex::new(None)),
            pool: PoolHandle::new(cfg.workers.max(1)),
            mem: RefCell::new(ByteLru::new(cfg.mem_budget.max(1))),
            inflight: RefCell::new(HashSet::new()),
            failed: RefCell::new(HashMap::new()),
            placeholders: RefCell::new(ByteLru::new(PLACEHOLDER_BUDGET)),
            stamps: RefCell::new(HashMap::new()),
        }
    }

    /// Register the UI-wakeup callback: a worker fires it once after pushing a
    /// finished decode, so the caller knows to call [`pump`](Self::pump). Takes
    /// a `Box` (the ergonomic caller shape) and stores it as an `Arc<dyn Fn>`.
    pub fn on_ready(&mut self, cb: Box<dyn Fn() + Send + Sync + 'static>) {
        let cb: Arc<dyn Fn() + Send + Sync + 'static> = Arc::from(cb);
        *lock(&self.on_ready) = Some(cb);
    }

    /// Resolve `req` at `size` to the best frame available right now. A memory
    /// hit returns the decoded [`Image`] immediately; otherwise it returns a
    /// placeholder (if one is cached) and schedules the decode, which lands via
    /// [`pump`](Self::pump). Caller-thread only.
    pub fn get(&self, req: MediaRequest, size: DisplaySize) -> MediaFrame {
        let tier = tier_for(size);
        let bucket = cache_bucket(tier, size);
        let ck = (req.clone(), tier, bucket);
        if let Some((img, source)) = self.mem.borrow_mut().get(&ck) {
            return MediaFrame {
                full: Some(img),
                placeholder: self.cached_placeholder(&ck),
                source,
            };
        }
        // The content stamp (size-INDEPENDENT, memoized) does double duty: the
        // disk key folds it with the thumb-size bucket, and `finish` compares it
        // to detect a stale completion. Cheap + in-memory on this thread.
        let content = self.content_stamp(&req);
        // Only the Thumb tier is disk-cached.
        let disk_key = if tier == Tier::Thumb {
            content.map(|s| disk_stamp(s, target_px(tier, size)))
        } else {
            None
        };
        self.resolve(ck, size, content, disk_key)
    }

    /// Resolve a request whose image is not already in memory: a disk hit (Thumb
    /// only), else schedule a decode. Returns the best frame available now.
    fn resolve(
        &self,
        ck: CacheKey,
        size: DisplaySize,
        content: Option<u64>,
        disk_key: Option<u64>,
    ) -> MediaFrame {
        let tier = ck.1;
        // Already scheduled: the disk was checked the frame it was first
        // scheduled; just show the placeholder while the decode runs.
        if self.inflight.borrow().contains(&ck) {
            return MediaFrame {
                full: None,
                placeholder: self.cached_placeholder(&ck),
                source: None,
            };
        }
        if tier == Tier::Thumb {
            if let Some(disk_key) = disk_key {
                if let Some(frame) = self.try_disk(&ck, disk_key) {
                    return frame;
                }
            }
        }
        if !self.is_negatively_cached(&ck) && self.inflight.borrow_mut().insert(ck.clone()) {
            self.schedule(ck.clone(), size, content, disk_key);
        }
        MediaFrame {
            full: None,
            placeholder: self.cached_placeholder(&ck),
            source: None,
        }
    }

    /// A disk hit (Thumb only): build the stored thumb's [`Image`] and decode
    /// its ThumbHash sidecar to a placeholder, both without touching the source.
    /// The one bit of caller-thread disk work (a small `fs::read` + JPEG
    /// decode), done once per key+size on a hit, then memory-served.
    fn try_disk(&self, ck: &CacheKey, disk_key: u64) -> Option<MediaFrame> {
        let (w, h, rgba, hash) = self.disk.get(disk_key)?;
        let size_bytes = (w as usize * h as usize * 4).max(4);
        let img = Image { w, h, rgba };
        self.mem
            .borrow_mut()
            .insert(ck.clone(), img.clone(), None, size_bytes);
        let placeholder = self.build_placeholder(ck, &hash);
        Some(MediaFrame {
            full: Some(img),
            placeholder,
            source: None,
        })
    }

    /// Return the cached placeholder [`Image`] for a slot, building and caching
    /// it from `hash` on the first request. `None` only if the hash cannot be
    /// decoded.
    fn build_placeholder(&self, ck: &CacheKey, hash: &[u8]) -> Option<Image> {
        if let Some((img, _)) = self.placeholders.borrow_mut().get(ck) {
            return Some(img);
        }
        let (pw, ph, prgba) = placeholder_rgba(hash)?;
        let img = Image {
            w: pw,
            h: ph,
            rgba: prgba,
        };
        let bytes = img.rgba.len();
        self.placeholders
            .borrow_mut()
            .insert(ck.clone(), img.clone(), None, bytes);
        Some(img)
    }

    fn cached_placeholder(&self, ck: &CacheKey) -> Option<Image> {
        self.placeholders.borrow_mut().get(ck).map(|(img, _)| img)
    }

    /// Memoized [`stamp_for`](Self::stamp_for): compute the content stamp once
    /// per request and cache it (`None` included), so a pending cover does not
    /// re-stat its file every frame.
    fn content_stamp(&self, req: &MediaRequest) -> Option<u64> {
        if let Some(s) = self.stamps.borrow().get(req).copied() {
            return s;
        }
        let s = self.stamp_for(req);
        self.stamps.borrow_mut().insert(req.clone(), s);
        s
    }

    /// Whether `ck` is currently negatively cached, so [`resolve`](Self::resolve)
    /// must NOT re-schedule it. A permanent (`None`) failure always is. A remote
    /// failure with a deadline is, until the deadline passes; an expired one is
    /// swept here and allowed to retry (Fix F). Caller-thread only.
    fn is_negatively_cached(&self, ck: &CacheKey) -> bool {
        let entry = self.failed.borrow().get(ck).copied();
        match entry {
            None => false,
            Some(None) => true,
            Some(Some(deadline)) => {
                if Instant::now() < deadline {
                    true
                } else {
                    self.failed.borrow_mut().remove(ck);
                    false
                }
            }
        }
    }

    /// The negative-cache deadline to record for a FAILED `req`: `Some(now + TTL)`
    /// for a remote fetch (retry after the blip), `None` for a local failure
    /// (permanent). See [`REMOTE_RETRY_TTL`] and [`is_remote_request`](Self::is_remote_request).
    fn remote_retry_deadline(&self, req: &MediaRequest) -> Option<Instant> {
        self.is_remote_request(req)
            .then(|| Instant::now() + REMOTE_RETRY_TTL)
    }

    /// Whether `req` is served by a REMOTE host (so a failure is transient and
    /// worth retrying): an `AlbumCover` or `Scan` whose album is NOT present in
    /// the local library. A `TrackCover`, `ArtistAvatar`, `Custom`, `Generated`,
    /// or a LOCAL album/scan is always local, so its failure is permanent.
    fn is_remote_request(&self, req: &MediaRequest) -> bool {
        match req {
            MediaRequest::AlbumCover {
                source_uid,
                album_uid,
            }
            | MediaRequest::Scan {
                source_uid,
                album_uid,
                ..
            } => self.lib.album_id_for(*source_uid, *album_uid).is_none(),
            _ => false,
        }
    }

    /// The content stamp that keys the disk cache per request variant. The rule
    /// is cheap and in-memory ON THE CALLER THREAD: an in-memory id, an
    /// already-computed catalog content hash, or a cheap `fs::metadata` stat —
    /// never an art-byte read or a decode. `None` for sources that are not
    /// disk-cached (generated covers) or whose stamp is not yet computed.
    fn stamp_for(&self, req: &MediaRequest) -> Option<u64> {
        match req {
            // Keyed by the track's retag/move-STABLE content audio key, not its id:
            // v9 renumbers track ids on every re-bake (inserting/removing one file
            // shifts every later id), so an id-keyed disk thumb would be served for a
            // DIFFERENT track after a rescan -- every row in Tracks showing a wrong /
            // stale cover. Degrade to the id only for a track with no content key
            // (ephemeral build / remote / pre-v9), matching how the loudness cache keys.
            //
            // Fix D (cover in-place invalidation): that same stability meant an
            // in-place ART change left the stamp unchanged, so `try_disk` kept
            // serving the OLD thumbnail: a retag that rewrites the embedded
            // picture (the audio key SURVIVES a retag by design), or a replaced
            // external `cover.jpg`. Fold two cheap in-place signals onto the
            // stable base: the track file's `(size, mtime)` (the embedded-art
            // carrier) and the album's image-side stamp (the external cover /
            // scans). Either moving re-keys; neither present leaves the base
            // exactly as before, so no existing on-disk thumb is invalidated.
            MediaRequest::TrackCover(id) => {
                let base = audio_key_or_id(&self.lib, *id);
                let embedded = self.lib.path_of(*id).map_or(0, |p| file_stamp(&p));
                let external =
                    album_of(&self.lib, *id).map_or(0, |a| album_image_stamp(&self.lib, a));
                Some(fold_signals(base, [embedded, external]))
            }
            // An artist avatar keys by its cover-track's stable audio key, same
            // reasoning, with the same in-place-invalidation fold.
            MediaRequest::ArtistAvatar { cover_id, .. } => {
                let base = audio_key_or_id(&self.lib, *cover_id);
                let embedded = self.lib.path_of(*cover_id).map_or(0, |p| file_stamp(&p));
                let external =
                    album_of(&self.lib, *cover_id).map_or(0, |a| album_image_stamp(&self.lib, a));
                Some(fold_signals(base, [embedded, external]))
            }
            // A scan keys by the `index`-th IMAGE side's already-computed
            // XXH3-64 content key (in-memory, from the catalog), via the SAME
            // `nth_image_side` helper `retrieve::scan_local` resolves the
            // served bytes through — so this can never key off a sibling
            // non-image side (a stamp keyed off the wrong side would survive
            // an in-place replacement of the actual served image and keep
            // `try_disk` serving a stale cached thumbnail forever). `0` = not
            // computed -> degrade to a (size, mtime) mix, matching how the
            // other stamp_for arms (e.g. `Custom`) degrade.
            MediaRequest::Scan {
                source_uid,
                album_uid,
                index,
            } => {
                let album = self.lib.album_id_for(*source_uid, *album_uid)?;
                let side = self
                    .lib
                    .read(|repo| nth_image_side(repo.catalog(), album, *index))?;
                Some(mix_stamp(side.content_key, side.size, side.mtime_s))
            }
            // A LOCAL album keys by its representative track's STABLE audio key (same
            // reasoning as `TrackCover`, so a rescan that renumbers ids can't serve a
            // stale album thumb), degrading to the track id when it has no content key.
            // A REMOTE album (absent from `lib`) yields `None`, so it is not disk-cached.
            MediaRequest::AlbumCover {
                source_uid,
                album_uid,
            } => {
                let album = self.lib.album_id_for(*source_uid, *album_uid)?;
                let track = self.lib.read(|repo| repo.albums().track(album, 0)).ok()?;
                // Same in-place-invalidation fold as `TrackCover` (the album
                // resolves THROUGH its representative track), over that track's
                // file plus the album's own image-side stamp.
                let base = audio_key_or_id(&self.lib, track);
                let embedded = self.lib.path_of(track).map_or(0, |p| file_stamp(&p));
                let external = album_image_stamp(&self.lib, album);
                Some(fold_signals(base, [embedded, external]))
            }
            // A custom file keys by a cheap (size, mtime) stat, so an in-place
            // replacement re-keys (and `forget` drops the memoized stamp so this
            // recomputes).
            MediaRequest::Custom(entity) => {
                let path = self.custom_path(entity)?;
                let m = std::fs::metadata(&path).ok()?;
                let mtime = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs() as u32);
                Some(mix_stamp(0, m.len(), mtime))
            }
            // A generated cover is a deterministic render of (seed, ALGO_VERSION), so it IS
            // disk-cacheable: stamp it by seed folded with the algorithm version, so a warm start
            // loads it instead of re-running the per-pixel synthesis, and an algorithm change
            // (ALGO_VERSION bump) auto-invalidates the old on-disk entries.
            MediaRequest::Generated(seed) => Some(crate::generated::content_stamp(*seed)),
        }
    }

    /// The custom-art file path for an entity, if one is set (a single locked
    /// map lookup, no I/O beyond the stat the caller does after).
    fn custom_path(&self, entity: &MediaEntity) -> Option<PathBuf> {
        let custom = lock(&self.custom);
        match entity {
            MediaEntity::Album(key) => custom.album_path(key),
            MediaEntity::Artist(name) => custom.artist_path(name),
        }
    }

    /// Schedule the retrieval + decode of `ck` on the pool. The job runs
    /// `retrieve` (Task 12), decodes to RGBA, and persists the Thumb to disk
    /// with its ThumbHash sidecar, pushes the [`Completion`] to `done`, and
    /// fires `on_ready`. The ENTIRE body (retrieve + decode + persist_thumb +
    /// completion build) runs inside ONE `catch_unwind`: a panic ANYWHERE in
    /// it is recovered to a `Failed` completion for `ck`, so a completion is
    /// ALWAYS pushed and `ck` can never be left zombied in `inflight` (the
    /// pool's own per-job `catch_unwind` keeps the worker thread alive either
    /// way; this one guarantees the mailbox write happens).
    fn schedule(
        &self,
        ck: CacheKey,
        size: DisplaySize,
        content: Option<u64>,
        disk_key: Option<u64>,
    ) {
        let tier = ck.1;
        let max_px = target_px(tier, size);
        let tok = token(&ck);
        let req = ck.0.clone();

        let lib = self.lib.clone();
        let remote = self.remote.clone();
        let custom = self.custom.clone();
        let empty_custom = self.empty_custom.clone();
        let disk = self.disk.clone();
        let done = self.done.clone();
        let on_ready = self.on_ready.clone();

        let job = move || {
            // A separate owned copy for the unwind fallback below: the success
            // path moves `ck` into the inner closure, so the panic path needs
            // its own copy to still build a completion for the right key.
            let ck_for_panic = ck.clone();
            let completion = std::panic::catch_unwind(AssertUnwindSafe(move || {
                // Only a `Custom` request consults the custom store, so only it takes the shared
                // `custom` mutex. Every other request (covers, scans, generated, remote) resolves
                // against the lock-free empty store, so the resolve phase (file reads, remote
                // fetches, generated synthesis) runs fully in parallel across the pool instead of
                // serializing on one mutex.
                let resolved = if matches!(req, MediaRequest::Custom(_)) {
                    let guard = lock(&custom);
                    retrieve(&req, size, max_px, &lib, &*remote, &guard)
                } else {
                    retrieve(&req, size, max_px, &lib, &*remote, &empty_custom)
                };
                let source = resolved.source;
                match decode_to_rgba(resolved.produced, max_px) {
                    Some((w, h, rgba)) => {
                        let hash = persist_thumb(&disk, tier, w, h, &rgba, disk_key);
                        (
                            ck,
                            Ready::Image(Image { w, h, rgba }),
                            hash,
                            content,
                            source,
                        )
                    }
                    None => (ck, Ready::Failed, None, content, source),
                }
            }))
            .unwrap_or((
                ck_for_panic,
                Ready::Failed,
                None,
                content,
                ArtSource::Generated,
            ));

            lock(&done).push_back(completion);

            // Wake the caller OUTSIDE the lock (clone the Arc out, then call).
            let cb = lock(&on_ready).clone();
            if let Some(cb) = cb {
                cb();
            }
        };
        self.pool.submit(tok, Priority::Visible, Box::new(job));
    }

    /// Drain every decode that finished on the pool, landing each into
    /// `mem`/`failed` and returning the `(request, frame)` for it so the caller
    /// can upload the new [`Image`]s. Caller-thread only.
    pub fn pump(&self) -> Vec<(MediaRequest, MediaFrame)> {
        let mut out = Vec::new();
        loop {
            let next = lock(&self.done).pop_front();
            match next {
                Some((ck, ready, hash, content, source)) => {
                    let req = ck.0.clone();
                    let frame = self.finish(ck, ready, hash, content, source);
                    out.push((req, frame));
                }
                None => break,
            }
        }
        out
    }

    /// Land one finished decode on the caller thread: drop it from `inflight`,
    /// apply the staleness guard, then insert the [`Image`] into `mem` (building
    /// the ThumbHash placeholder from the sidecar) or negatively cache a
    /// failure. Returns the resulting frame.
    ///
    /// Staleness guard: a [`forget`](Self::forget) (e.g. a custom cover replaced
    /// in place) may have run while this decode was on the pool, dropping the
    /// key's memoized stamp. The result is kept ONLY if the request's CURRENT
    /// memoized stamp still equals the one the decode was scheduled for; else it
    /// is dropped (never cached), and the next `get` re-resolves.
    fn finish(
        &self,
        ck: CacheKey,
        ready: Ready,
        hash: Option<Vec<u8>>,
        content: Option<u64>,
        source: ArtSource,
    ) -> MediaFrame {
        self.inflight.borrow_mut().remove(&ck);
        let fresh = self.stamps.borrow().get(&ck.0).copied() == Some(content);
        if !fresh {
            return MediaFrame {
                full: None,
                placeholder: self.cached_placeholder(&ck),
                source: None,
            };
        }
        match ready {
            Ready::Failed => {
                let deadline = self.remote_retry_deadline(&ck.0);
                self.failed.borrow_mut().insert(ck.clone(), deadline);
                MediaFrame {
                    full: None,
                    placeholder: self.cached_placeholder(&ck),
                    source: None,
                }
            }
            Ready::Image(img) => {
                let size_bytes = (img.w as usize * img.h as usize * 4).max(4);
                if let Some(hash) = &hash {
                    self.build_placeholder(&ck, hash);
                }
                self.mem
                    .borrow_mut()
                    .insert(ck.clone(), img.clone(), Some(source), size_bytes);
                let placeholder = self.cached_placeholder(&ck);
                MediaFrame {
                    full: Some(img),
                    placeholder,
                    source: Some(source),
                }
            }
        }
    }

    /// Set the custom art for `entity` from the image file `source`. Returns
    /// `Err` if the custom store rejects the file (wrong extension, missing, or
    /// over the size cap). On success, `forget`s the entity's `Custom` request
    /// so the next `get` re-resolves to the new file. Caller-thread only.
    pub fn set_custom(&self, entity: MediaEntity, source: &Path) -> anyhow::Result<()> {
        let ok = {
            let mut custom = lock(&self.custom);
            match &entity {
                MediaEntity::Album(key) => custom.set_album(key, source),
                MediaEntity::Artist(name) => custom.set_artist(name, source),
            }
        };
        if !ok {
            anyhow::bail!(
                "custom store rejected the source file: {}",
                source.display()
            );
        }
        self.forget(&MediaRequest::Custom(entity));
        Ok(())
    }

    /// Clear any custom art for `entity` (best-effort) and `forget` its `Custom`
    /// request so the next `get` falls back to derived art. Caller-thread only.
    pub fn clear_custom(&self, entity: MediaEntity) -> anyhow::Result<()> {
        {
            let mut custom = lock(&self.custom);
            match &entity {
                MediaEntity::Album(key) => custom.clear_album(key),
                MediaEntity::Artist(name) => custom.clear_artist(name),
            }
        }
        self.forget(&MediaRequest::Custom(entity));
        Ok(())
    }

    /// Move the custom cover from `old` to `new` (e.g. a re-bake uid renumber or
    /// an in-root move). The file is renamed within the store dir, NEVER
    /// overwriting an existing `new` cover; both `Custom` requests are
    /// `forget`-ten so the next `get` re-resolves. Returns `Ok(true)` iff a file
    /// moved. `old`/`new` must be the same entity kind. Caller-thread only.
    pub fn rekey_custom(&self, old: MediaEntity, new: MediaEntity) -> anyhow::Result<bool> {
        let moved = {
            let mut custom = lock(&self.custom);
            match (&old, &new) {
                (MediaEntity::Album(o), MediaEntity::Album(n)) => custom.rekey_album(o, n)?,
                (MediaEntity::Artist(o), MediaEntity::Artist(n)) => custom.rekey_artist(o, n)?,
                _ => anyhow::bail!("rekey_custom requires matching entity kinds"),
            }
        };
        self.forget(&MediaRequest::Custom(old));
        self.forget(&MediaRequest::Custom(new));
        Ok(moved)
    }

    /// Copy the custom cover from `old` to `new` (organize-Copy), leaving `old`
    /// in place and NEVER overwriting an existing `new` cover; `forget`s both
    /// `Custom` requests. Returns `Ok(true)` iff a file was copied. `old`/`new`
    /// must be the same entity kind. Caller-thread only.
    pub fn copy_custom(&self, old: MediaEntity, new: MediaEntity) -> anyhow::Result<bool> {
        let copied = {
            let mut custom = lock(&self.custom);
            match (&old, &new) {
                (MediaEntity::Album(o), MediaEntity::Album(n)) => custom.copy_album(o, n)?,
                (MediaEntity::Artist(o), MediaEntity::Artist(n)) => custom.copy_artist(o, n)?,
                _ => anyhow::bail!("copy_custom requires matching entity kinds"),
            }
        };
        self.forget(&MediaRequest::Custom(old));
        self.forget(&MediaRequest::Custom(new));
        Ok(copied)
    }

    /// Drop every cached tier/bucket of `req` from `mem`/`placeholders`/
    /// `stamps`/`failed`/`inflight` (and cancel any still-queued decode) so the
    /// next `get` re-resolves it from scratch. Caller-thread only.
    pub fn forget(&self, req: &MediaRequest) {
        self.stamps.borrow_mut().remove(req);
        for tier in [Tier::Placeholder, Tier::Thumb, Tier::Full] {
            for &bucket in &BUCKETS {
                let ck = (req.clone(), tier, bucket);
                self.mem.borrow_mut().remove(&ck);
                self.failed.borrow_mut().remove(&ck);
                self.placeholders.borrow_mut().remove(&ck);
                // Cancel a still-queued decode (a running one is backstopped by
                // the staleness guard, since the stamp was just dropped above).
                if self.inflight.borrow_mut().remove(&ck) {
                    self.pool.cancel(token(&ck));
                }
            }
        }
    }
}

/// Lock a `Mutex`, recovering from poisoning (a worker panic) instead of
/// propagating it — matches `pool.rs`/`disk.rs` and keeps `.unwrap()` out of
/// production code.
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A stable 64-bit token for a cache slot, so a scheduled decode can be
/// cancelled by `forget`.
fn token(key: &CacheKey) -> u64 {
    let mut h = DefaultHasher::new();
    key.hash(&mut h);
    h.finish()
}

/// Decode a `retrieve` result the rest of the way to raw RGBA on the worker.
/// `Encoded` bytes go through [`decode_any_rgba`]; an already-`Rgba` result
/// (e.g. a JXL path) passes through; `Failed` (or an undecodable `Encoded`)
/// yields `None`.
fn decode_to_rgba(produced: Produced, max_px: u32) -> Option<(u32, u32, Vec<u8>)> {
    match produced {
        Produced::Rgba { w, h, rgba } => Some((w, h, rgba)),
        Produced::Encoded { bytes, mime, .. } => match decode_any_rgba(&bytes, &mime, max_px) {
            Produced::Rgba { w, h, rgba } => Some((w, h, rgba)),
            _ => None,
        },
        Produced::Failed => None,
    }
}

/// Worker-side: for a Thumb with a disk key, compute the ThumbHash sidecar (from
/// a <=100px copy, which the crate requires) and write the disk entry; return
/// the sidecar so `finish` builds the placeholder without re-hashing. A no-op
/// (`None`) for a non-Thumb tier or a keyless source.
fn persist_thumb(
    disk: &DiskThumbCache,
    tier: Tier,
    w: u32,
    h: u32,
    rgba: &[u8],
    disk_key: Option<u64>,
) -> Option<Vec<u8>> {
    let stamp = disk_key?;
    if tier != Tier::Thumb {
        return None;
    }
    let hash = if w.max(h) <= 100 {
        thumbhash_of(rgba, w, h)
    } else {
        let (tw, th, trgba) = downscale_rgba(w, h, rgba.to_vec(), 100);
        thumbhash_of(&trgba, tw, th)
    };
    disk.put(stamp, w, h, rgba, &hash);
    Some(hash)
}

// ---- size/tier/stamp helpers (ported from the app's `media/key.rs`) ----

/// The display-size to tier rule: a grid/tile (<= 512 device px) draws Thumb; a
/// larger request draws Full. Placeholder is never *requested*, only served.
fn tier_for(want: DisplaySize) -> Tier {
    if (want.px * want.scale).round() <= 512.0 {
        Tier::Thumb
    } else {
        Tier::Full
    }
}

/// Target longest-side pixels for a tier (device px), clamped to grid / viewer.
fn target_px(tier: Tier, want: DisplaySize) -> u32 {
    let dev = (want.px * want.scale).round();
    match tier {
        Tier::Placeholder => 32,
        Tier::Thumb => dev.clamp(64.0, 512.0) as u32,
        Tier::Full => 8192u32.min((dev as u32).max(1024)),
    }
}

/// Fold a continuous display target to one of a few canonical buckets, so the memory and disk
/// keys are size-aware without a distinct entry per pixel size. The Thumb tier lands in 128/256/
/// 512; the Full tier (`target_px` yields 1024..8192) gets its OWN 1024/2048/4096/8192 buckets so
/// a large request (a full-screen viewer) keys distinctly from a smaller Full request (an inline
/// hero) and schedules its own decode, instead of mem-hitting the smaller one and upscaling it.
fn size_bucket(target: u32) -> u32 {
    match target {
        0..=128 => 128,
        129..=256 => 256,
        257..=512 => 512,
        513..=1024 => 1024,
        1025..=2048 => 2048,
        2049..=4096 => 4096,
        _ => 8192,
    }
}

/// The bucket a request folds to (shared by the memory key and the disk key).
fn cache_bucket(tier: Tier, want: DisplaySize) -> u32 {
    size_bucket(target_px(tier, want))
}

/// The disk-cache key: fold the content stamp with the thumb-size bucket, so the
/// same cover at two display sizes keys to two on-disk entries.
fn disk_stamp(content_stamp: u64, target: u32) -> u64 {
    content_stamp ^ u64::from(size_bucket(target)).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

/// The disk-cache content stamp for a track-id-addressed cover (`TrackCover`,
/// `ArtistAvatar`, a local `AlbumCover`'s representative track): the track's
/// retag/move-STABLE content audio key when it has one, else the volatile id as a
/// last resort (an ephemeral build / remote / pre-v9 track with `audio_key == 0`).
///
/// Keying by the audio key (not the id) is what stops a rescan -- which renumbers
/// every track id -- from making `try_disk` serve a previous bake's thumb for the
/// track that inherited the id. The one memoized `lib.read` mirrors the `Scan` arm.
fn audio_key_or_id(lib: &Library, id: u32) -> u64 {
    lib.read(|repo| repo.catalog().audio_key(id))
        .map(|k| k.0)
        .filter(|&k| k != 0)
        .unwrap_or_else(|| u64::from(id))
}

/// Invalidation stamp (ported from `key::mix_stamp`): core's content hash when
/// present, else a cheap (size, mtime) mix.
fn mix_stamp(content_key: u64, size: u64, mtime_s: u32) -> u64 {
    if content_key != 0 {
        content_key
    } else {
        size.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (u64::from(mtime_s).rotate_left(32))
    }
}

/// A cheap `(size, mtime)` stamp of the file at `path`: the track's own audio
/// file, which CARRIES any embedded cover. A retag that rewrites the embedded
/// picture moves the file's size/mtime, so folding this re-keys the cover even
/// though the retag-STABLE `audio_key` deliberately does not change (see
/// `import::audio_key_survives_a_retag`). `0` when the file cannot be stat'd
/// (treated as "no extra signal"). One `fs::metadata` stat, memoized by
/// [`content_stamp`](MediaStore::content_stamp) exactly like the `Custom` arm's.
fn file_stamp(path: &Path) -> u64 {
    let Ok(m) = std::fs::metadata(path) else {
        return 0;
    };
    let mtime = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as u32);
    mix_stamp(0, m.len(), mtime)
}

/// Fold every IMAGE side file of `album` into one invalidation stamp, so an
/// in-place change to the album's external cover (or any of its scans) re-keys
/// the cover disk cache on the next rescan. `0` when the album has no image
/// sides: an embedded-art-only album then keeps its audio-key-only base, so
/// this change invalidates no existing on-disk thumb needlessly. Shares
/// [`mix_stamp`] with the `Scan` arm (real side files carry `content_key == 0`,
/// so both fold the same `(size, mtime)`). Pure in-memory: one locked read.
fn album_image_stamp(lib: &Library, album: u32) -> u64 {
    lib.read(|repo| {
        let cat = repo.catalog();
        let mut acc = 0u64;
        for i in 0..cat.side_file_count(album) {
            if let Ok(side) = cat.side_file(album, i)
                && side.kind == SideKind::Image
            {
                // Rotate before XOR so two equal side stamps (e.g. two identical
                // 0-key images of the same size+mtime) cannot cancel to nothing.
                acc = acc.rotate_left(7) ^ mix_stamp(side.content_key, side.size, side.mtime_s);
            }
        }
        acc
    })
}

/// The album a track belongs to (`TrackRec.album`), for folding that album's
/// [`album_image_stamp`] into a track-addressed cover. `None` if the id does
/// not resolve.
fn album_of(lib: &Library, track: u32) -> Option<u32> {
    lib.read(|repo| repo.catalog().track(track).ok().map(|t| t.album))
}

/// Fold auxiliary in-place-invalidation signals into a base stamp. A `0` part
/// is a no-op, so a cover with no external image side AND an unstat-able file
/// keeps its exact `audio_key` base, so every existing on-disk thumb survives
/// this change, and only a cover that HAS such a signal re-keys (and only when
/// that signal moves). Each non-zero part is rotated by a distinct amount
/// before the XOR, so two equal parts in different positions cannot cancel.
fn fold_signals(base: u64, parts: [u64; 2]) -> u64 {
    let mut acc = base;
    for (i, p) in parts.into_iter().enumerate() {
        if p != 0 {
            acc ^= p.rotate_left(17 + i as u32 * 19);
        }
    }
    acc
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use soul_audio_catalog::{SideDetail, SideKind, SideRole};
    use soul_audio_index::build::{
        AlbumMeta, CatalogInput, FolderInput, SideFileInput, TrackInput, write_index,
    };
    use soul_audio_library::{IndexBlob, Library};

    use super::*;
    use crate::remote::EncodedImage;
    use crate::request::AlbumKey;

    const SRC: u64 = 0xABCD_0000_0000_0001;

    #[test]
    fn size_bucket_distinguishes_full_tier_sizes() {
        // Thumb range (<=512) unchanged.
        assert_eq!(size_bucket(100), 128);
        assert_eq!(size_bucket(300), 512);
        // The Full tier spans 1024..8192 (`target_px`). These must NOT all collapse to one bucket,
        // or a full-screen viewer mem-hits a smaller Full decode (the hero's) and is served it
        // forever: `get` returns the cached image without re-scheduling a larger decode.
        assert_eq!(size_bucket(1024), 1024);
        assert_eq!(size_bucket(4096), 4096);
        assert_ne!(
            size_bucket(1120),
            size_bucket(4096),
            "a ~1120px hero and a 4096px viewer must key to different Full buckets"
        );
    }
    const UID_A: u32 = 42;
    const UID_B: u32 = 77;
    /// Distinct, non-zero STABLE audio keys for the two tracks, so a test can assert the disk
    /// stamp follows them (not the volatile track id).
    const AUDIO_KEY_A: u64 = 0x00A1_0000_0000_00A1;
    const AUDIO_KEY_B: u64 = 0x00B2_0000_0000_00B2;

    /// A Full-tier request size (> 512 device px), so decodes are NOT disk-cached
    /// — the cleanest way to observe the progressive mem path and `forget`.
    fn big() -> DisplaySize {
        DisplaySize {
            px: 1024.0,
            scale: 1.0,
        }
    }

    /// A deterministic `RemoteMediaSource` double returning nothing (every album
    /// in these tests is local).
    struct FakeRemote;
    impl RemoteMediaSource for FakeRemote {
        fn fetch_cover(&self, _s: u64, _a: u32, _px: u32) -> Option<EncodedImage> {
            None
        }
        fn fetch_side(&self, _s: u64, _a: u32, _i: u32) -> Option<EncodedImage> {
            None
        }
    }

    /// A solid-colour RGBA PNG at `w`x`h` (distinct, verifiable pixels).
    fn solid_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba(rgba));
        let mut buf = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut buf, image::ImageFormat::Png)
            .unwrap();
        buf.into_inner()
    }

    fn write(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    /// Build a real one-source `Library` over `root`:
    /// - Album A (uid 42): a junk `.flac` (no embedded art) + an external
    ///   `cover.png` (6x6, colour A) + a `Scans/Front.jpg` image side file.
    /// - Album B (uid 77): a real `.opus` carrying an embedded front cover.
    fn build_library(root: &Path) -> Library {
        let dir_a = root.join("Artist").join("Album A");
        let dir_b = root.join("Artist").join("Album B");
        write(&dir_a.join("01 - A.flac"), b"not a real flac, just bytes");
        write(
            &dir_a.join("cover.png"),
            &solid_png(6, 6, [10, 20, 30, 255]),
        );
        let scan = solid_png(3, 3, [1, 2, 3, 255]);
        write(&dir_a.join("Scans").join("Front.jpg"), &scan);
        let opus = include_bytes!("../../soul-audio-tags/testdata/opus-cover.opus");
        write(&dir_b.join("01 - B.opus"), opus);

        let folders = vec![
            FolderInput::default(),
            FolderInput {
                path: "Artist".into(),
                parent: 0,
            },
            FolderInput {
                path: "Artist/Album A".into(),
                parent: 1,
            },
            FolderInput {
                path: "Artist/Album B".into(),
                parent: 1,
            },
        ];
        let albums = vec![
            AlbumMeta {
                title: "Album A".into(),
                folder: 2,
                disc_count: 1,
                uid: UID_A,
                ..Default::default()
            },
            AlbumMeta {
                title: "Album B".into(),
                folder: 3,
                disc_count: 1,
                uid: UID_B,
                ..Default::default()
            },
        ];
        let tracks = vec![
            TrackInput {
                title: "A".into(),
                album: 0,
                folder: 2,
                disc_no: 1,
                track_no: 1,
                file_name: "01 - A.flac".into(),
                uid: 1,
                audio_key: AUDIO_KEY_A,
                ..Default::default()
            },
            TrackInput {
                title: "B".into(),
                album: 1,
                folder: 3,
                disc_no: 1,
                track_no: 1,
                file_name: "01 - B.opus".into(),
                uid: 2,
                audio_key: AUDIO_KEY_B,
                ..Default::default()
            },
        ];
        let side_files = vec![SideFileInput {
            album: 0,
            name: "Scans/Front.jpg".into(),
            kind: SideKind::Image,
            role: SideRole::Front,
            disc: 0,
            size: scan.len() as u64,
            mtime_s: 0,
            content_key: 1,
            detail: SideDetail::Image {
                format: Some(soul_audio_catalog::ImageFormat::Jpeg),
                width: 3,
                height: 3,
            },
        }];
        let input = CatalogInput {
            tracks,
            artists: vec!["Artist".into()],
            genres: vec!["Genre".into()],
            albums,
            folders,
            side_files,
            source_uid: SRC,
            ..Default::default()
        };
        let blob: IndexBlob = write_index(&input).unwrap().into();
        Library::from_source_bytes(&[root.to_path_buf()], vec![blob])
    }

    fn track_id(lib: &Library, album_uid: u32) -> u32 {
        let album = lib.album_id_for(SRC, album_uid).unwrap();
        lib.read(|repo| repo.albums().track(album, 0)).unwrap()
    }

    /// REGRESSION (wrong covers after a rescan): the disk-cache content stamp for a track-id-
    /// addressed cover follows the track's STABLE audio key, not its volatile id. v9 renumbers
    /// ids on every re-bake, so an id-keyed stamp would let `try_disk` serve a previous bake's
    /// thumb for whatever track inherited the id -- the "every Tracks row shows a wrong cover"
    /// bug. A track with no content key (`audio_key == 0`) degrades to the id.
    #[test]
    fn the_disk_stamp_follows_the_stable_audio_key_not_the_volatile_track_id() {
        let root = tempfile::tempdir().unwrap();
        let lib = build_library(root.path());
        let id_a = track_id(&lib, UID_A);
        let id_b = track_id(&lib, UID_B);
        assert_eq!(
            audio_key_or_id(&lib, id_a),
            AUDIO_KEY_A,
            "a track's cover stamp is its stable audio key, not its id ({id_a})",
        );
        assert_eq!(audio_key_or_id(&lib, id_b), AUDIO_KEY_B);
        assert_ne!(
            AUDIO_KEY_A,
            u64::from(id_a),
            "the audio key must actually differ from the id for this test to mean anything",
        );
        // A track with no content key (none exists here -> an unknown id) degrades to the id.
        assert_eq!(audio_key_or_id(&lib, 9999), 9999);
    }

    /// A minimal one-source library: ONE album (uid `UID_A`) with ONE junk track
    /// (so `path_of` resolves) and, if `front` is `Some`, a single front IMAGE
    /// side carrying `(content_key, size, mtime)`. Exercises the cover arms'
    /// in-place-invalidation fold without the full two-album fixture.
    fn lib_one_album(root: &Path, front: Option<(u64, u64, u32)>) -> Library {
        write(&root.join("Album").join("01.flac"), b"junk bytes here");
        let folders = vec![
            FolderInput::default(),
            FolderInput {
                path: "Album".into(),
                parent: 0,
            },
        ];
        let albums = vec![AlbumMeta {
            title: "Album".into(),
            folder: 1,
            disc_count: 1,
            uid: UID_A,
            ..Default::default()
        }];
        let tracks = vec![TrackInput {
            title: "T".into(),
            album: 0,
            folder: 1,
            disc_no: 1,
            track_no: 1,
            file_name: "01.flac".into(),
            uid: 1,
            audio_key: AUDIO_KEY_A,
            ..Default::default()
        }];
        let side_files = front
            .into_iter()
            .map(|(content_key, size, mtime_s)| SideFileInput {
                album: 0,
                name: "cover.jpg".into(),
                kind: SideKind::Image,
                role: SideRole::Front,
                disc: 0,
                size,
                mtime_s,
                content_key,
                detail: SideDetail::Image {
                    format: Some(soul_audio_catalog::ImageFormat::Jpeg),
                    width: 3,
                    height: 3,
                },
            })
            .collect();
        let input = CatalogInput {
            tracks,
            artists: vec!["Artist".into()],
            genres: vec!["Genre".into()],
            albums,
            folders,
            side_files,
            source_uid: SRC,
            ..Default::default()
        };
        let blob: IndexBlob = write_index(&input).unwrap().into();
        Library::from_source_bytes(&[root.to_path_buf()], vec![blob])
    }

    fn store_with_lib(lib: Library, cache: &Path, custom: &Path) -> MediaStore {
        let cfg = MediaConfig {
            cache_dir: cache.to_path_buf(),
            custom_dir: custom.to_path_buf(),
            mem_budget: 8 * 1024 * 1024,
            workers: 1,
        };
        MediaStore::new(Arc::new(lib), Arc::new(FakeRemote), cfg)
    }

    /// A minimal untagged WAV (RIFF/WAVE, 44.1k/16-bit stereo): enough for the importer to extract
    /// stream facts + an audio key, no tags.
    fn wav_untagged(seconds: u64) -> Vec<u8> {
        let (channels, bits, rate): (u16, u16, u32) = (2, 16, 44_100);
        let block = channels * (bits / 8);
        let mut fmt = Vec::new();
        fmt.extend_from_slice(&1u16.to_le_bytes()); // PCM
        fmt.extend_from_slice(&channels.to_le_bytes());
        fmt.extend_from_slice(&rate.to_le_bytes());
        fmt.extend_from_slice(&(rate * u32::from(block)).to_le_bytes());
        fmt.extend_from_slice(&block.to_le_bytes());
        fmt.extend_from_slice(&bits.to_le_bytes());
        let mut fmt_chunk = b"fmt ".to_vec();
        fmt_chunk.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
        fmt_chunk.extend_from_slice(&fmt);
        let data = vec![0u8; (rate as u64 * seconds * u64::from(block)) as usize];
        let mut data_chunk = b"data".to_vec();
        data_chunk.extend_from_slice(&(data.len() as u32).to_le_bytes());
        data_chunk.extend_from_slice(&data);
        let mut body = b"WAVE".to_vec();
        body.extend_from_slice(&fmt_chunk);
        body.extend_from_slice(&data_chunk);
        let mut v = b"RIFF".to_vec();
        v.extend_from_slice(&(body.len() as u32).to_le_bytes());
        v.extend_from_slice(&body);
        v
    }

    /// END-TO-END Fix D through the REAL scan + media pipeline: scan an album, serve + persist its
    /// cover thumb, replace `cover.png` IN PLACE with a different image, warm-rescan, and a NEW
    /// store over the SAME disk cache must serve the NEW cover, NOT the stale on-disk thumb. Proves
    /// the whole chain the unit tests only assert piecewise: the warm rescan re-stats the side file
    /// -> the folded image-side stamp moves -> the disk key moves -> `try_disk` misses -> re-decode.
    #[test]
    fn cover_thumb_refreshes_end_to_end_when_the_cover_is_replaced_in_place() {
        use std::collections::HashMap;
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let custom = tempfile::tempdir().unwrap();
        let album = root.path().join("Album");
        let wav = album.join("track.wav");
        write(&wav, &wav_untagged(2));
        write(
            &album.join("cover.png"),
            &solid_png(16, 16, [220, 30, 30, 255]),
        ); // A: red
        let want = DisplaySize {
            px: 128.0,
            scale: 1.0,
        }; // Thumb tier -> disk-cached

        let b1 = Library::scan_many_incremental(
            &[root.path().to_path_buf()],
            &[],
            1,
            &AtomicUsize::new(1),
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();
        let track1 = (0..64u32)
            .find(|&id| b1.library.path_of(id).as_deref() == Some(wav.as_path()))
            .expect("scanned track");
        let req1 = MediaRequest::TrackCover(track1);
        let store1 = store_with_lib(b1.library, cache.path(), custom.path());
        let _ = store1.get(req1.clone(), want);
        let a = drive(&store1, &req1)
            .full
            .expect("cover A decoded + cached");
        assert!(
            a.rgba[0] > a.rgba[2],
            "cover A is red-dominant (rgba {:?})",
            &a.rgba[0..4]
        );

        // Replace the cover IN PLACE (same name, new bytes + a new size), then warm-rescan reusing
        // the prior ScanCache (the real app's incremental path).
        write(
            &album.join("cover.png"),
            &solid_png(24, 24, [30, 30, 220, 255]),
        ); // B: blue
        let b2 = Library::scan_many_incremental(
            &[root.path().to_path_buf()],
            &b1.caches,
            1,
            &AtomicUsize::new(1),
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();
        let track2 = (0..64u32)
            .find(|&id| b2.library.path_of(id).as_deref() == Some(wav.as_path()))
            .expect("rescanned track");
        let req2 = MediaRequest::TrackCover(track2);
        let store2 = store_with_lib(b2.library, cache.path(), custom.path()); // SAME disk cache dir
        let _ = store2.get(req2.clone(), want);
        let b = drive(&store2, &req2).full.expect("cover B decoded");
        assert!(
            b.rgba[2] > b.rgba[0],
            "after an in-place cover swap + warm rescan, the NEW (blue) cover is served, not the \
             stale red thumb from the shared disk cache (rgba {:?})",
            &b.rgba[0..4]
        );
    }

    /// Fix D: the album's image-side stamp tracks the cover's IDENTITY, so an
    /// in-place `cover.jpg` replacement (new size, or just a new mtime) that a
    /// rescan records moves the stamp: the signal the stable audio key cannot
    /// carry.
    #[test]
    fn album_image_stamp_tracks_the_cover_sides_identity() {
        let r1 = tempfile::tempdir().unwrap();
        let r2 = tempfile::tempdir().unwrap();
        let r3 = tempfile::tempdir().unwrap();
        let base = lib_one_album(r1.path(), Some((0, 100, 5)));
        let bigger = lib_one_album(r2.path(), Some((0, 4096, 5))); // size moved
        let newer = lib_one_album(r3.path(), Some((0, 100, 9))); // mtime moved
        let stamp = |l: &Library| album_image_stamp(l, l.album_id_for(SRC, UID_A).unwrap());
        assert_ne!(
            stamp(&base),
            0,
            "a front image side yields a non-zero stamp"
        );
        assert_ne!(
            stamp(&base),
            stamp(&bigger),
            "a replaced cover of a different size must move the stamp"
        );
        assert_ne!(
            stamp(&base),
            stamp(&newer),
            "a re-saved cover with a newer mtime must move the stamp"
        );
    }

    /// An embedded-art-only album (no image sides) contributes NO external
    /// signal: the guarantee that keeps this change from invalidating such an
    /// album's existing on-disk thumbs.
    #[test]
    fn album_image_stamp_is_zero_without_image_sides() {
        let r = tempfile::tempdir().unwrap();
        let lib = lib_one_album(r.path(), None);
        let album = lib.album_id_for(SRC, UID_A).unwrap();
        assert_eq!(album_image_stamp(&lib, album), 0);
    }

    /// `fold_signals` is a no-op on absent (`0`) signals (so a cover with none
    /// keeps its exact audio-key base and no existing thumb is invalidated), and
    /// the two positions do not alias (an embedded change keys differently from
    /// an external one).
    #[test]
    fn fold_signals_preserves_the_base_and_distinguishes_positions() {
        assert_eq!(fold_signals(AUDIO_KEY_A, [0, 0]), AUDIO_KEY_A);
        assert_ne!(fold_signals(AUDIO_KEY_A, [123, 0]), AUDIO_KEY_A);
        assert_ne!(fold_signals(AUDIO_KEY_A, [0, 123]), AUDIO_KEY_A);
        assert_ne!(
            fold_signals(AUDIO_KEY_A, [123, 0]),
            fold_signals(AUDIO_KEY_A, [0, 123]),
            "embedded (slot 0) and external (slot 1) signals must not alias"
        );
    }

    /// `file_stamp` moves with the file's size (what a retag changes) and is `0`
    /// for an unstat-able path.
    #[test]
    fn file_stamp_moves_with_file_size() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f.bin");
        std::fs::write(&p, b"small").unwrap();
        let s1 = file_stamp(&p);
        std::fs::write(&p, vec![0u8; 9000]).unwrap();
        let s2 = file_stamp(&p);
        assert_ne!(s1, s2, "a different file size must change the stamp");
        assert_eq!(
            file_stamp(&dir.path().join("missing.bin")),
            0,
            "an unstat-able path contributes no signal"
        );
    }

    /// Fix D end-to-end (external cover): two libraries identical EXCEPT the
    /// front cover side's `(size, mtime)`, exactly what a rescan records after
    /// the user replaces `cover.jpg` in place, must produce DIFFERENT album
    /// cover disk stamps, or `try_disk` serves the stale thumbnail forever. The
    /// audio key and the junk track file are identical across the two, so the
    /// difference can ONLY come from the folded image-side stamp.
    #[test]
    fn album_cover_disk_stamp_rekeys_on_an_in_place_cover_change() {
        let c = tempfile::tempdir().unwrap();
        let cu = tempfile::tempdir().unwrap();
        let r1 = tempfile::tempdir().unwrap();
        let r2 = tempfile::tempdir().unwrap();
        let s1 = store_with_lib(
            lib_one_album(r1.path(), Some((0, 100, 5))),
            c.path(),
            cu.path(),
        );
        let s2 = store_with_lib(
            lib_one_album(r2.path(), Some((0, 4096, 9))),
            c.path(),
            cu.path(),
        );
        let req = MediaRequest::AlbumCover {
            source_uid: SRC,
            album_uid: UID_A,
        };
        let a = s1.stamp_for(&req).expect("a local album has a stamp");
        let b = s2.stamp_for(&req).expect("a local album has a stamp");
        assert_ne!(
            a, b,
            "an in-place external-cover change must re-key the album cover stamp"
        );
    }

    /// Fix D end-to-end (embedded art): a retag rewrites the embedded picture,
    /// so the file moves but the audio key is retag-STABLE, and the cover stamp
    /// must still change (once a rescan `forget`s the memoized value), or the
    /// disk thumb stays stale. Album B is an opus with embedded art and NO
    /// external side, so the re-key comes purely from the track-file signal.
    #[test]
    fn track_cover_disk_stamp_rekeys_when_the_track_file_is_retagged() {
        let r = tempfile::tempdir().unwrap();
        let c = tempfile::tempdir().unwrap();
        let cu = tempfile::tempdir().unwrap();
        let store = store_over(r.path(), c.path(), cu.path());
        let id = track_id(&store.lib, UID_B);
        let req = MediaRequest::TrackCover(id);
        let before = store
            .content_stamp(&req)
            .expect("album B track has a stamp");

        let path = store.lib.path_of(id).expect("track B resolves to a path");
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.extend_from_slice(&[0u8; 8192]); // a retag that changes the file size
        std::fs::write(&path, &bytes).unwrap();
        store.forget(&req); // a rescan drops the memoized stamp

        let after = store
            .content_stamp(&req)
            .expect("still has a stamp after the retag");
        assert_ne!(
            before, after,
            "a retag that rewrites the track file must re-key the cover even though \
             the audio key is unchanged"
        );
        assert_eq!(
            audio_key_or_id(&store.lib, id),
            AUDIO_KEY_B,
            "the audio key itself did NOT move: the re-key came from the file signal"
        );
    }

    /// Fix F: a request is classified remote (worth a retry on failure) iff it is
    /// an album/scan absent from the local library; everything local is not.
    #[test]
    fn remote_requests_are_classified_by_locality() {
        let r = tempfile::tempdir().unwrap();
        let c = tempfile::tempdir().unwrap();
        let cu = tempfile::tempdir().unwrap();
        let store = store_over(r.path(), c.path(), cu.path());
        let local = track_id(&store.lib, UID_A);
        assert!(!store.is_remote_request(&MediaRequest::AlbumCover {
            source_uid: SRC,
            album_uid: UID_A,
        }));
        assert!(!store.is_remote_request(&MediaRequest::TrackCover(local)));
        assert!(!store.is_remote_request(&MediaRequest::Generated(1)));
        assert!(store.is_remote_request(&MediaRequest::AlbumCover {
            source_uid: SRC,
            album_uid: 9999,
        }));
        assert!(store.is_remote_request(&MediaRequest::Scan {
            source_uid: SRC,
            album_uid: 9999,
            index: 0,
        }));
    }

    /// Fix F: a LOCAL failure is permanently negatively cached (a missing file
    /// must not be re-decoded every frame), but a REMOTE failure carries a
    /// deadline and is retried once it passes (one blip must not blacklist a
    /// cover for the whole session). The expired entry is swept on the check.
    #[test]
    fn a_local_failure_is_permanent_but_an_expired_remote_one_retries() {
        let r = tempfile::tempdir().unwrap();
        let c = tempfile::tempdir().unwrap();
        let cu = tempfile::tempdir().unwrap();
        let store = store_over(r.path(), c.path(), cu.path());

        let local = (MediaRequest::TrackCover(7), Tier::Thumb, 256u32);
        let remote_live = (
            MediaRequest::AlbumCover {
                source_uid: SRC,
                album_uid: 9999,
            },
            Tier::Thumb,
            256u32,
        );
        let remote_expired = (
            MediaRequest::AlbumCover {
                source_uid: SRC,
                album_uid: 8888,
            },
            Tier::Thumb,
            256u32,
        );
        store.failed.borrow_mut().insert(local.clone(), None);
        store.failed.borrow_mut().insert(
            remote_live.clone(),
            Some(Instant::now() + Duration::from_secs(60)),
        );
        // A deadline of `now` reads as already due on the next `Instant::now()`
        // (monotonic, non-decreasing), so no sleep is needed to exercise expiry.
        store
            .failed
            .borrow_mut()
            .insert(remote_expired.clone(), Some(Instant::now()));

        assert!(
            store.is_negatively_cached(&local),
            "a local failure stays permanently cached"
        );
        assert!(
            store.is_negatively_cached(&remote_live),
            "a live remote deadline blocks a retry"
        );
        assert!(
            !store.is_negatively_cached(&remote_expired),
            "an expired remote deadline allows a retry"
        );
        assert!(
            !store.failed.borrow().contains_key(&remote_expired),
            "the expired entry is swept so the retry can proceed"
        );
        assert!(store.failed.borrow().contains_key(&local));
        assert!(store.failed.borrow().contains_key(&remote_live));
    }

    fn store_over(root: &Path, cache: &Path, custom: &Path) -> MediaStore {
        let lib = Arc::new(build_library(root));
        let cfg = MediaConfig {
            cache_dir: cache.to_path_buf(),
            custom_dir: custom.to_path_buf(),
            mem_budget: 8 * 1024 * 1024,
            workers: 1,
        };
        MediaStore::new(lib, Arc::new(FakeRemote), cfg)
    }

    /// Drive the (single) worker to completion for `req`: pump in a bounded loop
    /// until `req`'s frame reports a `full`, or fail after a generous timeout
    /// (so a hang FAILS rather than blocks). No unbounded sleep.
    fn drive(store: &MediaStore, req: &MediaRequest) -> MediaFrame {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            for (r, frame) in store.pump() {
                if &r == req && frame.full.is_some() {
                    return frame;
                }
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {req:?} to decode"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_cold_get_has_no_full_then_upgrades_after_pump() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let custom = tempfile::tempdir().unwrap();
        let store = store_over(root.path(), cache.path(), custom.path());
        let req = MediaRequest::TrackCover(track_id(&store.lib, UID_A));

        // Cold: the first get schedules the decode and has no full yet.
        let cold = store.get(req.clone(), big());
        assert!(
            cold.full.is_none(),
            "a cold get is progressive (no full yet)"
        );

        // Driving the pool to completion lands the decoded image.
        let via_pump = drive(&store, &req);
        assert!(via_pump.full.is_some(), "pump yields the finished frame");

        // A second get is now a memory hit with the decoded image at the
        // expected dims (the external cover.png is 6x6, Full tier does not
        // downscale it).
        let hit = store.get(req, big());
        let img = hit.full.expect("a decoded image is now cached");
        assert_eq!((img.w, img.h), (6, 6), "decoded at the source dims");
        assert_eq!(img.rgba.len(), (6 * 6 * 4) as usize);
        assert_eq!(&img.rgba[0..4], &[10, 20, 30, 255], "the cover's pixels");
    }

    #[test]
    fn a_non_custom_decode_does_not_block_on_the_held_custom_lock() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let custom = tempfile::tempdir().unwrap();
        let store = store_over(root.path(), cache.path(), custom.path());
        let req = MediaRequest::TrackCover(track_id(&store.lib, UID_A));

        // HOLD the custom mutex for the whole decode. A non-`Custom` request must not consult the
        // custom store, so the decode still completes. Under the old behaviour the resolve phase
        // took this lock for EVERY request, so the worker would block here and `drive` would time
        // out (serializing the whole pool on one mutex).
        let held = store.custom.clone();
        let _guard = held.lock().expect("hold the custom lock");

        let _ = store.get(req.clone(), big());
        let frame = drive(&store, &req);
        assert!(
            frame.full.is_some(),
            "a non-custom decode completes even while the custom lock is held"
        );
    }

    #[test]
    fn placeholders_cache_stays_within_budget() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let custom = tempfile::tempdir().unwrap();
        let store = store_over(root.path(), cache.path(), custom.path());

        // Decode one real ThumbHash placeholder (the shape `build_placeholder` caches), then
        // insert it under many distinct slot keys. The old unbounded HashMap would grow one entry
        // per distinct slot forever (a leak at 1M-album scale); the bounded LRU must evict.
        let hash = thumbhash_of(&[128u8; 4 * 4 * 4], 4, 4);
        let (pw, ph, prgba) = placeholder_rgba(&hash).expect("the hash decodes");
        let img = Image {
            w: pw,
            h: ph,
            rgba: prgba,
        };
        let bytes = img.rgba.len().max(1);
        let n = (PLACEHOLDER_BUDGET / bytes + 500) as u32; // several budgets' worth of slots
        for i in 0..n {
            let ck = (MediaRequest::TrackCover(i), Tier::Thumb, 128u32);
            store
                .placeholders
                .borrow_mut()
                .insert(ck, img.clone(), None, bytes);
        }
        let total = store.placeholders.borrow().bytes();
        assert!(
            total <= PLACEHOLDER_BUDGET,
            "placeholders stay within budget ({total} > {PLACEHOLDER_BUDGET})"
        );
    }

    fn count_files(dir: &std::path::Path) -> usize {
        let mut n = 0;
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                let p = e.path();
                n += if p.is_dir() { count_files(&p) } else { 1 };
            }
        }
        n
    }

    #[test]
    fn generated_covers_persist_to_the_disk_cache() {
        let cache = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let custom = tempfile::tempdir().unwrap();
        let store = store_over(root.path(), cache.path(), custom.path());

        // A Thumb-tier request: the disk cache is Thumb-only (Full tier re-decodes live).
        let req = MediaRequest::Generated(0xDEAD_BEEF);
        let _ = store.get(req.clone(), thumb());
        let _ = drive(&store, &req); // renders + persists the thumb

        // Before this fix a generated cover had `stamp_for -> None`, so persist_thumb skipped the
        // write and the cache dir stayed empty; a warm start re-ran the per-pixel synthesis every
        // launch. Now the thumb is written, so a warm start can read it from disk.
        assert!(
            count_files(cache.path()) > 0,
            "the generated cover was written to the disk cache"
        );
    }

    #[test]
    fn an_embedded_cover_decodes_to_real_pixels() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let custom = tempfile::tempdir().unwrap();
        let store = store_over(root.path(), cache.path(), custom.path());
        let req = MediaRequest::TrackCover(track_id(&store.lib, UID_B));

        // A frame is returned immediately (cold), and the embedded picture
        // decodes to a real, non-empty image once pumped.
        let cold = store.get(req.clone(), big());
        assert!(cold.full.is_none());
        let frame = drive(&store, &req);
        let img = frame.full.expect("embedded cover decoded");
        assert!(img.w > 0 && img.h > 0, "real dimensions");
        assert_eq!(img.rgba.len(), (img.w as usize * img.h as usize * 4));
    }

    #[test]
    fn set_custom_album_art_is_reflected_and_differs_from_the_derived_cover() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let custom = tempfile::tempdir().unwrap();
        let src_dir = tempfile::tempdir().unwrap();
        let store = store_over(root.path(), cache.path(), custom.path());

        // A distinct custom file (5x5 magenta), set for album A.
        let custom_file = src_dir.path().join("picked.png");
        std::fs::write(&custom_file, solid_png(5, 5, [200, 100, 50, 255])).unwrap();
        store
            .set_custom(
                MediaEntity::Album(AlbumKey::Uid {
                    source_uid: SRC,
                    album_uid: UID_A,
                }),
                &custom_file,
            )
            .expect("a valid png is accepted");

        // The Custom request reflects the uploaded art (its own dims + colour).
        let custom_req = MediaRequest::Custom(MediaEntity::Album(AlbumKey::Uid {
            source_uid: SRC,
            album_uid: UID_A,
        }));
        let _ = store.get(custom_req.clone(), big());
        let custom_frame = drive(&store, &custom_req);
        let custom_img = custom_frame.full.expect("custom art decoded");
        assert_eq!(
            (custom_img.w, custom_img.h),
            (5, 5),
            "the custom file's dims"
        );
        assert_eq!(
            &custom_img.rgba[0..4],
            &[200, 100, 50, 255],
            "the custom file's pixels"
        );

        // The derived AlbumCover (the external cover.png, 6x6) is distinct.
        let album_req = MediaRequest::AlbumCover {
            source_uid: SRC,
            album_uid: UID_A,
        };
        let _ = store.get(album_req.clone(), big());
        let album_frame = drive(&store, &album_req);
        let album_img = album_frame.full.expect("derived cover decoded");
        assert_eq!((album_img.w, album_img.h), (6, 6), "the derived cover dims");
        assert_ne!(
            custom_img.rgba, album_img.rgba,
            "custom art is distinct from the derived cover"
        );
    }

    #[test]
    fn forget_drops_the_cached_full_so_the_next_get_re_resolves() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let custom = tempfile::tempdir().unwrap();
        let store = store_over(root.path(), cache.path(), custom.path());
        let req = MediaRequest::TrackCover(track_id(&store.lib, UID_A));

        let _ = store.get(req.clone(), big());
        let _ = drive(&store, &req);
        assert!(
            store.get(req.clone(), big()).full.is_some(),
            "the full is cached after pump"
        );

        store.forget(&req);
        assert!(
            store.get(req, big()).full.is_none(),
            "forget drops the cached full; the next get re-resolves (cold)"
        );
    }

    /// A `Library` fixture for ONE album whose side files are interleaved:
    /// raw index 0 is a non-image `Info` side (`notes.txt`), raw index 1 is
    /// the album's ONLY image side (`Scans/Front.jpg`). Used to prove
    /// `stamp_for`'s `Scan` arm keys the disk stamp off the index-th IMAGE
    /// side (via the shared `nth_image_side` helper `retrieve::scan_local`
    /// also resolves through), never off `side_file(album, index)` by raw
    /// index — the Task 15 review's reachable-stale-thumbnail bug.
    fn build_library_with_interleaved_sides(root: &Path) -> Library {
        let dir = root.join("Artist").join("Interleaved");
        write(&dir.join("01 - A.flac"), b"not a real flac, just bytes");

        let folders = vec![
            FolderInput::default(),
            FolderInput {
                path: "Artist".into(),
                parent: 0,
            },
            FolderInput {
                path: "Artist/Interleaved".into(),
                parent: 1,
            },
        ];
        let albums = vec![AlbumMeta {
            title: "Interleaved".into(),
            folder: 2,
            disc_count: 1,
            uid: UID_A,
            ..Default::default()
        }];
        let tracks = vec![TrackInput {
            title: "A".into(),
            album: 0,
            folder: 2,
            disc_no: 1,
            track_no: 1,
            file_name: "01 - A.flac".into(),
            uid: 1,
            ..Default::default()
        }];
        let side_files = vec![
            // Raw index 0: a non-image side. Its content_key (999) is the
            // stamp the OLD buggy code (raw `side_file(album, index)`) would
            // key off for `Scan { index: 0 }`.
            SideFileInput {
                album: 0,
                name: "notes.txt".into(),
                kind: SideKind::Info,
                role: SideRole::Other,
                disc: 0,
                size: 10,
                mtime_s: 100,
                content_key: 999,
                detail: SideDetail::Info(soul_audio_catalog::InfoKind::Txt),
            },
            // Raw index 1, but the ONLY image side -> image-index 0. Its
            // content_key (123_456) is the stamp the FIXED code must key off
            // for `Scan { index: 0 }`.
            SideFileInput {
                album: 0,
                name: "Scans/Front.jpg".into(),
                kind: SideKind::Image,
                role: SideRole::Front,
                disc: 0,
                size: 20,
                mtime_s: 200,
                content_key: 123_456,
                detail: SideDetail::Image {
                    format: Some(soul_audio_catalog::ImageFormat::Jpeg),
                    width: 3,
                    height: 3,
                },
            },
        ];
        let input = CatalogInput {
            tracks,
            artists: vec!["Artist".into()],
            genres: vec!["Genre".into()],
            albums,
            folders,
            side_files,
            source_uid: SRC,
            ..Default::default()
        };
        let blob: IndexBlob = write_index(&input).unwrap().into();
        Library::from_source_bytes(&[root.to_path_buf()], vec![blob])
    }

    #[test]
    fn scan_stamp_keys_by_image_side_index_not_raw_side_index() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let custom = tempfile::tempdir().unwrap();
        let lib = Arc::new(build_library_with_interleaved_sides(root.path()));
        let cfg = MediaConfig {
            cache_dir: cache.path().to_path_buf(),
            custom_dir: custom.path().to_path_buf(),
            mem_budget: 8 * 1024 * 1024,
            workers: 1,
        };
        let store = MediaStore::new(lib, Arc::new(FakeRemote), cfg);

        let req = MediaRequest::Scan {
            source_uid: SRC,
            album_uid: UID_A,
            index: 0,
        };
        let stamp = store.stamp_for(&req);

        // The image-index-0 side (raw index 1, `Scans/Front.jpg`) has
        // content_key 123_456; `retrieve::scan_local` is the one that SERVES
        // this side for `Scan { index: 0 }` (it skips the non-image
        // `notes.txt`). The stamp must match it, not the raw-index-0 sibling
        // (`notes.txt`, content_key 999) the old buggy code read.
        assert_eq!(
            stamp,
            Some(123_456),
            "stamp_for(Scan) must key off the index-th IMAGE side (the one \
             retrieve::scan_local actually serves), not raw side_file(album, index)"
        );
        assert_ne!(
            stamp,
            Some(999),
            "must not key off the non-image sibling at raw index 0 -- this is the \
             reachable stale-thumbnail bug: an in-place replace of Front.jpg would \
             change ITS content_key but not notes.txt's, so a stamp keyed off \
             notes.txt would recompute identically and try_disk would keep serving \
             the old Front.jpg thumbnail forever"
        );
    }

    #[test]
    fn on_ready_fires_from_the_worker_after_a_completion() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let custom = tempfile::tempdir().unwrap();
        let mut store = store_over(root.path(), cache.path(), custom.path());

        let hits = Arc::new(AtomicUsize::new(0));
        let hits2 = hits.clone();
        store.on_ready(Box::new(move || {
            hits2.fetch_add(1, Ordering::SeqCst);
        }));

        let req = MediaRequest::TrackCover(track_id(&store.lib, UID_A));
        let _ = store.get(req.clone(), big());
        let _ = drive(&store, &req);
        assert!(
            hits.load(Ordering::SeqCst) >= 1,
            "the worker fired on_ready after pushing the completion"
        );
    }

    /// A Thumb-tier request size (<= 512 device px) so the decode IS disk-cached.
    fn thumb() -> DisplaySize {
        DisplaySize {
            px: 128.0,
            scale: 1.0,
        }
    }

    #[test]
    fn fresh_decode_and_warm_mem_hit_carry_the_resolved_source() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let custom = tempfile::tempdir().unwrap();
        let store = store_over(root.path(), cache.path(), custom.path());
        // Album A: no embedded art -> external cover.png -> External.
        let req = MediaRequest::TrackCover(track_id(&store.lib, UID_A));

        let _ = store.get(req.clone(), big());
        let fresh = drive(&store, &req);
        assert_eq!(
            fresh.source,
            Some(ArtSource::External),
            "fresh decode carries the source"
        );
        assert!(fresh.is_real_art());

        let hit = store.get(req, big());
        assert!(hit.full.is_some(), "second get is a warm mem hit");
        assert_eq!(
            hit.source,
            Some(ArtSource::External),
            "source survives in mem"
        );
        assert!(hit.is_real_art());
    }

    #[test]
    fn an_embedded_cover_reports_source_embedded() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let custom = tempfile::tempdir().unwrap();
        let store = store_over(root.path(), cache.path(), custom.path());
        let req = MediaRequest::TrackCover(track_id(&store.lib, UID_B));
        let _ = store.get(req.clone(), big());
        let frame = drive(&store, &req);
        assert_eq!(frame.source, Some(ArtSource::Embedded));
        assert!(frame.is_real_art());
    }

    #[test]
    fn a_cached_generated_cover_stays_not_real_art_on_a_mem_hit() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let custom = tempfile::tempdir().unwrap();
        let store = store_over(root.path(), cache.path(), custom.path());
        let req = MediaRequest::Generated(0xA5A5_1234);

        let _ = store.get(req.clone(), big());
        let fresh = drive(&store, &req);
        assert_eq!(fresh.source, Some(ArtSource::Generated));
        assert!(!fresh.is_real_art());

        let hit = store.get(req, big());
        assert!(hit.full.is_some());
        assert_eq!(
            hit.source,
            Some(ArtSource::Generated),
            "a cached generated cover keeps Some(Generated)"
        );
        assert!(!hit.is_real_art(), "it must NOT flip to real art from mem");
    }

    #[test]
    fn cold_disk_hit_reports_real_art_with_unknown_source() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let custom = tempfile::tempdir().unwrap();
        // Store 1 persists a Thumb to the shared disk cache, then is dropped.
        let req = {
            let store = store_over(root.path(), cache.path(), custom.path());
            let r = MediaRequest::TrackCover(track_id(&store.lib, UID_A));
            let _ = store.get(r.clone(), thumb());
            let _ = drive(&store, &r);
            r
        };
        // A fresh store over the SAME cache dir: the first get is a cold DISK hit.
        let store2 = store_over(root.path(), cache.path(), custom.path());
        let frame = store2.get(req, thumb());
        let img = frame
            .full
            .clone()
            .expect("a disk hit serves the thumb immediately");
        assert!(img.w > 0 && img.h > 0);
        assert_eq!(
            frame.source, None,
            "a disk-served thumb drops the provenance byte"
        );
        assert!(
            frame.is_real_art(),
            "but a disk-served thumb is still real art"
        );
    }

    #[test]
    fn rekey_custom_moves_the_cover_to_the_new_entity() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let custom = tempfile::tempdir().unwrap();
        let src_dir = tempfile::tempdir().unwrap();
        let store = store_over(root.path(), cache.path(), custom.path());

        let custom_file = src_dir.path().join("picked.png");
        std::fs::write(&custom_file, solid_png(5, 5, [200, 100, 50, 255])).unwrap();
        let old = MediaEntity::Album(AlbumKey::Uid {
            source_uid: SRC,
            album_uid: UID_A,
        });
        let new = MediaEntity::Album(AlbumKey::Uid {
            source_uid: SRC,
            album_uid: UID_B,
        });
        store
            .set_custom(old.clone(), &custom_file)
            .expect("png accepted");

        assert!(
            store.rekey_custom(old, new.clone()).expect("rekey ok"),
            "the cover moved"
        );

        // The NEW entity now resolves to the moved custom bytes, tagged Custom.
        let req = MediaRequest::Custom(new);
        let _ = store.get(req.clone(), big());
        let frame = drive(&store, &req);
        let img = frame
            .full
            .expect("the moved custom cover resolves under the new entity");
        assert_eq!((img.w, img.h), (5, 5));
        assert_eq!(frame.source, Some(ArtSource::Custom));
    }

    #[test]
    fn copy_custom_duplicates_to_the_new_entity_and_both_resolve() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let custom = tempfile::tempdir().unwrap();
        let src_dir = tempfile::tempdir().unwrap();
        let store = store_over(root.path(), cache.path(), custom.path());

        let custom_file = src_dir.path().join("picked.png");
        std::fs::write(&custom_file, solid_png(5, 5, [200, 100, 50, 255])).unwrap();
        let from = MediaEntity::Album(AlbumKey::Uid {
            source_uid: SRC,
            album_uid: UID_A,
        });
        let to = MediaEntity::Album(AlbumKey::Uid {
            source_uid: SRC,
            album_uid: UID_B,
        });
        store
            .set_custom(from.clone(), &custom_file)
            .expect("png accepted");

        assert!(
            store
                .copy_custom(from.clone(), to.clone())
                .expect("copy ok"),
            "the cover was copied"
        );

        // BOTH entities now resolve to an existing decoded image.
        let from_req = MediaRequest::Custom(from);
        let _ = store.get(from_req.clone(), big());
        let from_frame = drive(&store, &from_req);
        assert!(
            from_frame.full.is_some(),
            "the source entity still resolves after a copy"
        );

        let to_req = MediaRequest::Custom(to);
        let _ = store.get(to_req.clone(), big());
        let to_frame = drive(&store, &to_req);
        assert!(
            to_frame.full.is_some(),
            "the destination entity resolves to the copied file"
        );
    }

    #[test]
    fn rekey_custom_forgets_both_so_a_stale_cached_image_is_not_served() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let custom = tempfile::tempdir().unwrap();
        let src_dir = tempfile::tempdir().unwrap();
        let store = store_over(root.path(), cache.path(), custom.path());

        let custom_file = src_dir.path().join("picked.png");
        std::fs::write(&custom_file, solid_png(5, 5, [200, 100, 50, 255])).unwrap();
        let old = MediaEntity::Album(AlbumKey::Uid {
            source_uid: SRC,
            album_uid: UID_A,
        });
        let new = MediaEntity::Album(AlbumKey::Uid {
            source_uid: SRC,
            album_uid: UID_B,
        });
        store
            .set_custom(old.clone(), &custom_file)
            .expect("png accepted");

        // Warm the cache for `old`: get + pump a real image so it sits in mem.
        let old_req = MediaRequest::Custom(old.clone());
        let _ = store.get(old_req.clone(), big());
        let warmed = drive(&store, &old_req);
        assert!(warmed.full.is_some(), "old is warm in mem before the rekey");

        assert!(
            store.rekey_custom(old.clone(), new).expect("rekey ok"),
            "the cover moved"
        );

        // A subsequent get(Custom(old)) must NOT serve the stale cached image:
        // forget(old) cleared mem/stamps, so this resolves cold (no full yet).
        let after = store.get(old_req, big());
        assert!(
            after.full.is_none(),
            "rekey's forget(old) must drop the stale mem entry, not keep serving it"
        );
    }
}
