# soul-audio-media Phase 1 Implementation Plan (CORE)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build the core crate `soul-audio-media` (the single, enforced visual-media API `MediaStore`), move cover-selection into `soul-audio-tags`, add the album-uid resolver, and delete the dead `soul-audio-service` crate.

**Architecture:** A new std crate `soul-audio-media` owns retrieval (via `soul-audio-library`), decode->RGBA (image + jxl-oxide), memory + disk caches, a priority worker pool, ThumbHash, progressive readiness, and the custom-art store; remote HTTP is behind a sync trait the host implements later. Much of the logic is a direct LIFT from the app's `app/src/media/*` and `soul-player-backend/src/art.rs`, adapted to core resolution and raw-RGBA output (no `rune`).

**Tech Stack:** Rust (core pinned stable 1.93.1), `image` 0.25, `jxl-oxide`, `thumbhash`, `dirs`, `libm`; `soul-audio-library`/`-repository`/`-catalog`/`-tags`/`-import`.

## Global Constraints

- `CARGO_TARGET_DIR=E:/cargo-target/core-media` in **every** shell. Worktree: `D:/dev/soulaudio/core-media` (branch `feat/soul-audio-media`, off core `origin/main`).
- Conventional Commits, **no** AI/Claude/Co-Authored-By attribution. Never `--no-verify`; never bypass signing.
- Core pinned stable toolchain `1.93.1`. Keep `cargo fmt --all` + `cargo clippy --all-targets -- -D warnings` clean and `architecture-tests` green after every task.
- Headless-testable (no GPU). `soul-audio-tags` is `#![cfg_attr(not(test), no_std)]` + `#![forbid(unsafe_code)]` -- any code added there must be no-alloc and no-std.
- Land Phase 1 via one squash PR to `soul-audio-core` main (strict up-to-date; signed; conversations resolved; required aggregate CI check). CI runs on Linux -- expect to iterate on platform-order bugs the local Windows gate misses.
- Verify a task with `cargo test -p <crate> ...`; before commit run `cargo fmt --all` and `cargo clippy -p <crate> --all-targets -- -D warnings`. The pre-commit/pre-push hooks run `cargo xtask verify`; pass `timeout: 600000` on cargo/commit/push Bash calls so the gate completes foreground.

---

### Task 1: Delete the dead `soul-audio-service` crate

**Files:**
- Delete dir: `crates/soul-audio-service/`
- Modify: `Cargo.toml` (`members` line ~11 and `default-members` line ~37 -- remove `"crates/soul-audio-service",` from **both**)
- Modify: `crates/architecture-tests/tests/extension_lists.rs` (`LISTS` const ~:36-40 -- remove the `("soul-audio-service", "crates/soul-audio-service/src/library.rs")` tuple; drop its doc-comment mentions ~:7,14-16)
- Modify: `crates/architecture-tests/tests/tiers.rs` (remove `("soul-audio-service", Tier::StdAdapter),` ~:54 from `MANIFEST`)
- Modify: `crates/architecture-tests/tests/layering.rs` (remove `"soul-audio-service"` from the array in `shells_depend_on_core_not_the_reverse` ~:71)
- Modify: `xtask/src/gate.rs` (remove the `README.md`+`service/library.rs` -> `"soul-audio-service"` mapping in the change-scoping unit test ~:345-346)
- Modify (stale comments only): `crates/soul-audio-tags/Cargo.toml` (~:20), `crates/soul-audio-desktop/src/decoder.rs` (~:518), `crates/architecture-tests/tests/differential.rs` framing (~:2,29,77 -- reword to name `soul-player-backend` as the production tags consumer; the test uses `lofty`, not the service, so no code change)

**Interfaces:** Produces: a workspace with `soul-audio-service` gone and all arch tests green.

- [ ] **Step 1: Confirm nothing real depends on it**
  Run: `git -C D:/dev/soulaudio/core-media grep -n "soul-audio-service\|soul_audio_service" -- ':!crates/soul-audio-service'`
  Expected: only comments + the four test references listed above (no `[dependencies]` entry anywhere).
- [ ] **Step 2: Delete the crate + both workspace entries**
  ```bash
  cd D:/dev/soulaudio/core-media
  git rm -r crates/soul-audio-service
  ```
  Then edit `Cargo.toml` removing `"crates/soul-audio-service",` from `members` and `default-members`.
- [ ] **Step 3: Fix the four test references** (extension_lists `LISTS`, tiers `MANIFEST`, layering array, xtask gate map) as listed under Files, and reword the three stale comments.
- [ ] **Step 4: Verify the workspace + arch tests**
  Run (timeout 600000): `CARGO_TARGET_DIR=E:/cargo-target/core-media cargo test -p architecture-tests` and `... cargo build --workspace`
  Expected: PASS; no reference to `soul-audio-service` remains (`git grep` from Step 1 now empty).
- [ ] **Step 5: Commit**
  ```bash
  git add -A
  git commit -m "refactor: delete the dead soul-audio-service crate"
  ```

---

### Task 2: `side::best_cover` + `Tiebreak` in `soul-audio-tags`

**Files:**
- Modify: `crates/soul-audio-tags/src/side.rs` (add `Tiebreak` + `best_cover`; this file is no_std/no-alloc -- the function must be a linear best-pick, no `Vec`, no `std`)
- Test: inline `#[cfg(test)] mod tests` in `side.rs`

**Interfaces:**
- Produces:
  ```rust
  #[derive(Clone, Copy, Debug, PartialEq, Eq)]
  pub enum Tiebreak { Smallest, Largest }
  /// Pick the best cover among `candidates` (file name, size), highest cover-stem
  /// priority first; on a stem tie, `tiebreak` decides by size, then the name that
  /// sorts first upper-cased. Returns the winner's index, or None if none match.
  pub fn best_cover(candidates: &[(&str, u64)], tiebreak: Tiebreak) -> Option<usize>;
  ```
- Consumes: the stem list. Use the UNION that both current implementations need: `const COVER_STEMS: &[&str] = &["cover", "folder", "front", "albumart", "album", "artwork"]` (backend's list; the baker's list is a subset). An entry matches if its lowercased stem equals a COVER_STEMS entry OR (for `front`) starts with `front`. Reuse `side::extension` + the existing image-ext check (`kind_of(name) == SideKind::Image`) to accept only image files.

- [ ] **Step 1: Write the failing test**
  ```rust
  #[test]
  fn best_cover_prefers_stem_priority_then_tiebreak() {
      // cover.jpg (stem 0) beats folder.png (stem 1) regardless of size.
      let c = [("folder.png", 10u64), ("cover.jpg", 1u64), ("back.jpg", 99u64)];
      assert_eq!(best_cover(&c, Tiebreak::Smallest), Some(1));
      // same stem, Smallest vs Largest flip.
      let t = [("cover-a.jpg", 20u64), ("cover-b.jpg", 5u64)];
      assert_eq!(best_cover(&t, Tiebreak::Smallest), Some(1));
      assert_eq!(best_cover(&t, Tiebreak::Largest), Some(0));
      // non-cover / non-image rejected.
      assert_eq!(best_cover(&[("notes.txt", 1), ("disc.log", 2)], Tiebreak::Largest), None);
  }
  ```
- [ ] **Step 2: Run it, verify it fails** (`best_cover` undefined).
  Run: `CARGO_TARGET_DIR=E:/cargo-target/core-media cargo test -p soul-audio-tags best_cover`
- [ ] **Step 3: Implement `Tiebreak` + `best_cover`** as a single linear scan tracking `(stem_rank, size, upper_name)` per the Interfaces contract; no allocation.
- [ ] **Step 4: Run tests, verify PASS.** Also `cargo clippy -p soul-audio-tags --all-targets -- -D warnings`.
- [ ] **Step 5: Commit**
  ```bash
  git add crates/soul-audio-tags/src/side.rs
  git commit -m "feat(tags): side::best_cover cover-selection with Tiebreak"
  ```

---

### Task 3: Converge the import baker onto `side::best_cover`

**Files:**
- Modify: `crates/soul-audio-import/src/cover.rs` (make `best` (~:102) delegate its stem-priority + tiebreak decision to `soul_audio_tags::side::best_cover(.., Tiebreak::Largest)`; keep `DirFiles`/`choose_cover`/`cover_named`/`scans_front` structure and the fs-gathering)
- Test: the existing `#[cfg(test)]` tests in `cover.rs` (they must still pass unchanged)

**Interfaces:** Consumes `soul_audio_tags::side::{best_cover, Tiebreak}` (Task 2). Produces: `cover::best` no longer re-implements stem-priority/tiebreak; `cover.rs` has no local `COVER_STEMS` ranking logic (the stem list may stay only as the input filter, or be dropped in favor of `side`'s).

- [ ] **Step 1:** Read `crates/soul-audio-import/src/cover.rs` and the baker callers (`src/lib.rs` `choose_covers` ~:2164, `load_covers` ~:793) to confirm `best` is the one selection point.
- [ ] **Step 2:** Refactor `best` to gather its `(name, size)` candidate slice from `DirFiles` and call `side::best_cover(&cands, Tiebreak::Largest)`, mapping the returned index back to the `PathBuf`. Leave `scans_front`/`cover_named`/`choose_cover` levels intact (they call `best` per directory).
- [ ] **Step 3: Run the baker's cover tests** (timeout 600000):
  Run: `CARGO_TARGET_DIR=E:/cargo-target/core-media cargo test -p soul-audio-import cover`
  Expected: PASS unchanged (including the `legacy` oracle parity test).
- [ ] **Step 4:** `cargo clippy -p soul-audio-import --all-targets -- -D warnings`.
- [ ] **Step 5: Commit**
  ```bash
  git add crates/soul-audio-import/src/cover.rs
  git commit -m "refactor(import): converge cover selection onto tags::side::best_cover"
  ```

---

### Task 4: Album-uid -> AlbumId resolver (new core primitive)

**Files:**
- Modify: `crates/soul-audio-catalog/src/lib.rs` (add `Catalog::album_id_for_uid(uid: Uid) -> Option<AlbumId>`, mirroring `id_for_uid` over the `ALBUM_UIDS` section; this is `no_std` Kernel tier)
- Modify: `crates/soul-audio-index/src/reader.rs` (implement the `ALBUM_UIDS` reverse lookup in the concrete reader, mirroring the existing track-uid reverse lookup -- read how `id_for_uid` does it and parallel it for the album section)
- Modify: `crates/soul-audio-library/src/lib.rs` (add `pub fn album_id_for(&self, source_uid: u64, album_uid: u32) -> Option<AlbumId>` that selects the catalog member by `source_uid` via `read(|repo| ..)`, then calls `album_id_for_uid`, packing the source into the compound `AlbumId`)
- Test: `crates/soul-audio-library/tests/album_uid.rs` (new) and/or inline reader tests

**Interfaces:**
- Produces: `Catalog::album_id_for_uid(Uid) -> Option<AlbumId>`; `Library::album_id_for(source_uid, album_uid) -> Option<AlbumId>`.
- Consumes: `soul_audio_catalog::{AlbumId, Uid}`; the `.soulidx` `ALBUM_UIDS` section (present iff any album uid is non-zero; see `soul-audio-index` module doc).

- [ ] **Step 1: Write the failing test** in `crates/soul-audio-library/tests/album_uid.rs`:
  ```rust
  // Bake a 2-source library where album uids are known, then round-trip resolve.
  // (Use the existing library/import test helpers to build IndexBlobs; assert that
  //  album_id_for(source_uid, album_uid) returns the AlbumId whose Albums::uid matches.)
  #[test]
  fn album_uid_resolves_to_album_id() { /* build fixture, assert round-trip + None on unknown */ }
  ```
- [ ] **Step 2: Run it, verify it fails** (method missing).
  Run: `CARGO_TARGET_DIR=E:/cargo-target/core-media cargo test -p soul-audio-library album_uid`
- [ ] **Step 3: Implement** `album_id_for_uid` in the reader (parallel to the track `id_for_uid` reverse-lookup over `UID_INDEX`/`ALBUM_UIDS`), expose on `Catalog`, and `Library::album_id_for` (source selection + compound packing via `soul_audio_multicatalog::pack`).
- [ ] **Step 4: Run tests, verify PASS.** Run the index roundtrip tests too (`cargo test -p soul-audio-index`). `cargo clippy` on both crates.
- [ ] **Step 5: Commit**
  ```bash
  git add crates/soul-audio-catalog crates/soul-audio-index crates/soul-audio-library
  git commit -m "feat(catalog): album_id_for_uid resolver + Library::album_id_for"
  ```

---

### Task 5: Scaffold `soul-audio-media` + the request model

**Files:**
- Create: `crates/soul-audio-media/Cargo.toml`
- Create: `crates/soul-audio-media/src/lib.rs` (module decls + re-exports; `MediaStore` stub comes in Task 15)
- Create: `crates/soul-audio-media/src/request.rs`
- Modify: `Cargo.toml` (add `"crates/soul-audio-media",` to `members` + `default-members`)
- Modify: `crates/architecture-tests/tests/tiers.rs` (add `("soul-audio-media", Tier::StdAdapter),` to `MANIFEST`)

**Interfaces:**
- Produces (`request.rs`):
  ```rust
  pub type Rgba = Vec<u8>;
  #[derive(Clone, Copy, Debug)] pub struct DisplaySize { pub px: f32, pub scale: f32 }
  #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)] pub enum Tier { Placeholder, Thumb, Full }
  #[derive(Clone, Debug, PartialEq, Eq, Hash)]
  pub enum MediaRequest {
      TrackCover(u32),                                   // TrackId (compound)
      AlbumCover { source_uid: u64, album_uid: u32 },
      ArtistAvatar { cover_id: u32, seed: Option<u64> },
      Scan { source_uid: u64, album_uid: u32, index: u32 },
      Generated(u64),
      Custom(MediaEntity),
  }
  #[derive(Clone, Debug, PartialEq, Eq, Hash)]
  pub enum MediaEntity { Album { source_uid: u64, album_uid: u32 }, Artist(String) }
  #[derive(Clone, Debug)] pub struct MediaFrame { pub full: Option<Image>, pub placeholder: Option<Image> }
  #[derive(Clone, Debug)] pub struct Image { pub w: u32, pub h: u32, pub rgba: Rgba }
  pub(crate) type CacheKey = (MediaRequest, Tier, u32);   // (request, tier, size-bucket)
  ```
  (Mirrors app `key.rs`/`mod.rs` but `Image` is raw RGBA, not `rune::Image`.)
- Consumes: nothing yet.

- [ ] **Step 1: Write `Cargo.toml`** -- `name = "soul-audio-media"`, `edition`/`rust-version`/`license` from `workspace`, `publish = false`, `[lints] workspace = true`. Deps: `soul-audio-library { path = "../soul-audio-library" }`, `soul-audio-catalog`, `soul-audio-tags { features = ["std"] }` if gated else default, `soul-audio-import` (for `CoverChoice`? only if needed -- prefer not), `image = { version = "0.25", default-features = false, features = ["jpeg","png","webp","gif","bmp"] }`, `jxl-oxide`, `thumbhash`, `dirs`, `libm`, `anyhow`. (Copy exact versions from `app/Cargo.toml` + `soul-player-host/Cargo.toml`.)
- [ ] **Step 2: Write `request.rs`** per the Produces block; add a trivial test (`MediaRequest` Hash/Eq round-trips in a `HashMap`). Write `lib.rs` with `mod request; pub use request::*;` and the other `mod` decls commented until their tasks land.
- [ ] **Step 3: Add to workspace + tier manifest** (both `Cargo.toml` arrays + `tiers.rs` MANIFEST).
- [ ] **Step 4: Verify** (timeout 600000): `CARGO_TARGET_DIR=E:/cargo-target/core-media cargo test -p soul-audio-media` and `cargo test -p architecture-tests` (tiers must stay green). `cargo clippy -p soul-audio-media --all-targets -- -D warnings`.
- [ ] **Step 5: Commit**
  ```bash
  git add crates/soul-audio-media Cargo.toml crates/architecture-tests/tests/tiers.rs
  git commit -m "feat(media): scaffold soul-audio-media crate + request model"
  ```

---

### Task 6: `decode.rs` -- decode->RGBA + downscale

**Files:** Create `crates/soul-audio-media/src/decode.rs`; test fixtures under `crates/soul-audio-media/tests/decode.rs` (reuse small images from `crates/soul-audio-core/testdata` or embed tiny ones).

**Port source (read via `git -C D:/dev/soulaudio/ng-mainmerge show origin/main:app/src/media/decode.rs`):** lift `Produced`, `MAX_PIXELS`, `MAX_DECODE_BYTES`, `Decode`, `decode_kind`, `exceeds_pixel_budget`, `dims_over_budget`, `is_decodable`, `decode_any_rgba`, `decode_jxl_rgba`, `downscale_rgba`. **Adaptation:** replace `soul_player_host::ImageFormat` with `soul_audio_catalog::side::ImageFormat` (verified present, `crates/soul-audio-catalog/src/side.rs:59`, variants include `Jxl` + `Tiff`). Make the ported items `pub(crate)`.

**JXL / deps decision (controller, verified against app `origin/main` 2026-12-01 - supersedes the plan's original `jxl-oxide`):** app main REMOVED `jxl-oxide` and now decodes JXL via the `jxl` crate (`jxl = "0.8"`, libjxl/jxl-rs). So in this task: (1) in `crates/soul-audio-media/Cargo.toml` REMOVE the `jxl-oxide` dep that Task 5 scaffolded and ADD `jxl = "0.8"`; (2) also ADD `"tiff"` to the `image` feature list (app main carries it; scans are commonly TIFF) so the committed features become `["png","jpeg","webp","gif","tiff","bmp"]`; (3) port the CURRENT **sequential** `decode_jxl_rgba` from app main's `decode.rs` (its `decode_jxl_inner(bytes, false)` path, driving `jxl::api::JxlDecoder`). **Explicitly DEFER (out of scope for this task, note as a follow-up in your report):** the parallel `decode_jxl_rgba_parallel` + `RayonRunner` + dedicated capped rayon decode-pool, AND the `zune-jpeg` reduced-res JPEG-at-scale path. Those are post-plan performance optimizations; Phase 1 ports correctness + format coverage first. Do NOT add `rayon` or `zune-jpeg` deps in this task.

**Interfaces:** Produces `pub(crate) fn decode_any_rgba(&[u8], &str, u32) -> Produced`, `downscale_rgba(u32,u32,Vec<u8>,u32) -> (u32,u32,Vec<u8>)`, `decode_jxl_rgba(&[u8]) -> anyhow::Result<(u32,u32,Vec<u8>)>`, `enum Produced { Encoded{..}, Rgba{w,h,rgba}, Failed }`, `is_decodable`, `Decode`. Consumes `soul_audio_catalog::side::ImageFormat`.

- [ ] **Step 1: Write the failing test** -- decode a tiny embedded PNG, assert `Produced::Rgba { w, h, rgba }` dims + `rgba.len() == w*h*4`; `downscale_rgba` to a smaller max_px shrinks dims; a garbage byte slice yields `Produced::Failed`.
- [ ] **Step 2:** Run it (fails: module missing). `cargo test -p soul-audio-media decode`.
- [ ] **Step 3:** Port `decode.rs` with the `ImageFormat` adaptation; `mod decode;` in lib.rs.
- [ ] **Step 4:** Run tests PASS; `cargo clippy ... -D warnings`.
- [ ] **Step 5: Commit** `feat(media): decode->RGBA + downscale (image + jxl)`.

---

### Task 7: `thumbhash.rs`

**Files:** Create `crates/soul-audio-media/src/thumbhash.rs`; inline test.

**Port source:** `app/src/media/disk.rs` `thumbhash_of` (~:14), `placeholder_rgba` (~:20) (the `thumbhash` crate calls `rgba_to_thumb_hash` / `thumb_hash_to_rgba`). Lift verbatim.

**Interfaces:** Produces `pub(crate) fn thumbhash_of(&[u8], u32, u32) -> Vec<u8>`, `pub(crate) fn placeholder_rgba(&[u8]) -> Option<(u32,u32,Vec<u8>)>`.

- [ ] **Step 1: Failing test** -- a 16x16 RGBA -> `thumbhash_of` -> non-empty hash; `placeholder_rgba(&hash)` -> `Some((w,h,rgba))` with `rgba.len()==w*h*4`; `placeholder_rgba(&[0u8;3])` -> `None` (too short).
- [ ] **Step 2:** Run it (fails). **Step 3:** Port. **Step 4:** PASS + clippy.
- [ ] **Step 5: Commit** `feat(media): ThumbHash gen + blur placeholder`.

---

### Task 8: `mem.rs` -- byte-budgeted RGBA cache

**Files:** Create `crates/soul-audio-media/src/mem.rs`; inline test.

**Port source:** `app/src/media/cache.rs` `ByteLru<K>`. **Adaptation:** the value is a decoded image `Image { w, h, rgba }` (Task 5), NOT `rune::Image`; `size_bytes` = `rgba.len()`.

**Interfaces:** Produces `pub(crate) struct ByteLru<K: Eq+Hash+Clone>` with `new(usize)`, `get(&mut self,&K)->Option<Image>`, `insert(&mut self,K,Image,usize)`, `remove(&mut self,&K)`.

- [ ] **Step 1: Failing test** -- insert two images summing over budget; assert the first is evicted (`get` returns None) and the LRU-touched one survives; `remove` drops an entry + its bytes.
- [ ] **Step 2:** fails. **Step 3:** port with `Image` value. **Step 4:** PASS + clippy.
- [ ] **Step 5: Commit** `feat(media): byte-budgeted RGBA memory cache`.

---

### Task 9: `disk.rs` -- content-addressed thumb cache

**Files:** Create `crates/soul-audio-media/src/disk.rs`; test in a `tempfile` dir.

**Port source:** `app/src/media/disk.rs` `DiskThumbCache` (open/get/put/prune, `STH2` header, quality-85 jpeg, shard-by-stamp, temp+rename+fsync, budget prune). Lift verbatim; keep `thumbhash_of`/`placeholder_rgba` in Task 7's module and have `disk` call them. **Adaptation:** `default_root()` -> `dirs::cache_dir()/soul-audio/thumbs` (core-owned path); the app will instead pass its own dir via `MediaConfig`.

**Interfaces:** Produces `pub(crate) struct DiskThumbCache` with `open(PathBuf)`, `get(u64)->Option<(u32,u32,Vec<u8>,Vec<u8>)>`, `put(u64,u32,u32,&[u8],&[u8])`, `prune(&self)`.

- [ ] **Step 1: Failing test** -- in a temp dir, `put(stamp, w,h,&rgba,&hash)` then `get(stamp)` returns `Some((w,h,rgba',hash'))` with `hash'==hash` and `rgba'` dims preserved (jpeg is lossy; assert dims + hash, not exact bytes); `get(other_stamp)` -> None.
- [ ] **Step 2:** fails. **Step 3:** port. **Step 4:** PASS + clippy.
- [ ] **Step 5: Commit** `feat(media): content-addressed disk thumb cache`.

---

### Task 10: `generated.rs` -- deterministic covers

**Files:** Create `crates/soul-audio-media/src/generated.rs`; inline test.

**Port source:** `crates/soul-player-host/src/generated_cover.rs` (`ALGO_VERSION`, `normalize`, `album_seed`, `artist_seed`, `render_rgba`, `render_png`). Lift verbatim (pure: FNV + `libm`).

**Interfaces:** Produces `pub fn album_seed(&str)->Option<u64>`, `pub fn artist_seed(&str)->Option<u64>`, `pub(crate) fn render_png(u64,u32)->Vec<u8>`, `pub(crate) fn render_rgba(u64,u32)->Vec<u8>`.

- [ ] **Step 1: Failing test** -- `render_png(seed, 64)` is non-empty and **deterministic** (two calls equal); `album_seed("X")==album_seed("x")` (normalized); `render_rgba(seed,8).len()==8*8*4`.
- [ ] **Step 2:** fails. **Step 3:** port. **Step 4:** PASS + clippy.
- [ ] **Step 5: Commit** `feat(media): deterministic generated covers`.

---

### Task 11: `remote.rs` -- the `RemoteMediaSource` trait

**Files:** Create `crates/soul-audio-media/src/remote.rs`; inline test with a fake impl.

**Interfaces:** Produces
```rust
#[derive(Clone, Debug)] pub struct EncodedImage { pub bytes: Vec<u8>, pub mime: String }
pub trait RemoteMediaSource: Send + Sync {
    fn fetch_cover(&self, source_uid: u64, album_uid: u32, px: u32) -> Option<EncodedImage>;
    fn fetch_side (&self, source_uid: u64, album_uid: u32, index: u32) -> Option<EncodedImage>;
}
```
Consumes: nothing. (The host's `reqwest` impl lands in Phase 2.)

- [ ] **Step 1: Failing test** -- a `struct Fake; impl RemoteMediaSource for Fake { .. returns a fixed EncodedImage .. }`; assert a boxed `dyn RemoteMediaSource` returns it. (Proves the trait is object-safe + Send+Sync.)
- [ ] **Step 2:** fails. **Step 3:** define. **Step 4:** PASS + clippy.
- [ ] **Step 5: Commit** `feat(media): RemoteMediaSource trait`.

---

### Task 12: `retrieve.rs` -- per-request byte retrieval

**Dependency:** implement **Task 13 (`custom.rs`)** before this task -- `retrieve` consumes `crate::custom::CustomStore`. (Do Tasks 13 then 12, or equivalently treat 13 as a prerequisite.)

**Files:** Create `crates/soul-audio-media/src/retrieve.rs`; test against a built `Library` fixture (reuse library/import test helpers to bake an `IndexBlob` for a folder with an embedded-art track + an external cover + a `Scans/` image).

**Port source:** `soul-player-backend/src/art.rs` (`cover_bytes`, `external_cover`, `embedded_cover`, `read_external`, `mime_from_ext`, the `COVER_STEMS`/`COVER_EXTS`/`ART_SUBDIRS`/`MAX_ART_BYTES`) and `app/src/media/mod.rs` `produce*` (~:816-999). **Adaptations:** resolve paths via `Library` (`path_of`, `album_id_for` + `Albums::side_file`/`side_file_count`), not `PlayerHandle`; external-cover directory scan gathers `(name,size)` and calls `soul_audio_tags::side::best_cover(.., Tiebreak::Smallest)`; remote arms call `RemoteMediaSource`; `Generated` calls Task 10.

**Interfaces:** Produces
```rust
pub(crate) fn retrieve(
    req: &MediaRequest, want: DisplaySize, max_px: u32,
    lib: &soul_audio_library::Library, remote: &dyn RemoteMediaSource,
    custom: &crate::custom::CustomStore,
) -> crate::decode::Produced;   // Encoded or Rgba (Generated/decoded) or Failed
```
Consumes: Task 4 (`Library::album_id_for`), Task 2 (`best_cover`), Task 10 (generated), Task 11 (remote), Task 13 (`CustomStore`), Task 6 (`Produced`, `decode_any_rgba`).

- [ ] **Step 1: Failing test** per request kind against the fixture: `TrackCover` of the embedded-art track returns decodable bytes; of a no-embed track returns the external `Scans/` cover; `Scan{..,index:0}` returns the scan image; `Generated(seed)` returns an encoded PNG; unknown album -> `Failed`.
- [ ] **Step 2:** fails. **Step 3:** implement the resolution table (see the spec table). **Step 4:** PASS + clippy.
- [ ] **Step 5: Commit** `feat(media): per-request retrieval via Library + remote trait`.

---

### Task 13: `custom.rs` -- custom-art store

**Files:** Create `crates/soul-audio-media/src/custom.rs`; test in a temp dir.

**Port source:** `app/src/covers.rs` (`CoverStore`, `AlbumIdentity`, slug/FNV scheme, `index.tsv`, crash-safe `.partial`+rename, `set_artist_cover`/`set_album_cover`/`artist_cover_path`/`album_cover_path`/`clear_*`/`rekey_*`/`copy_*`). Lift the core store; **defer** the legacy-adoption machinery (`adopt_identity_covers`, `legacy-*` dirs, `LegacyCoverAdoption`) -- YAGNI for Phase 1, note it as a Phase-2 follow-up (the app still has it until the rewire). **Adaptation:** the store root is passed in (`CustomStore::open(dir)`), not `dirs::config_dir()` -- the app supplies its config dir in `MediaConfig`.

**Interfaces:** Produces `pub struct CustomStore` with `open(PathBuf)`, `set_artist(&mut,&str,&Path)->bool`, `set_album(&mut,source_uid:u64,album_uid:u32,&Path)->bool`, `artist_path(&self,&str)->Option<PathBuf>`, `album_path(&self,u64,u32)->Option<PathBuf>`, `clear_artist(&mut,&str)`, `clear_album(&mut,u64,u32)`, `COVER_EXTS`, `COVER_MAX_BYTES`.

- [ ] **Step 1: Failing test** -- in a temp dir, `set_album(src,uid,&a.jpg)` then `album_path(src,uid)` is `Some(existing file)`; `clear_album` makes it `None`; reload (`open` again) still finds it (index persisted).
- [ ] **Step 2:** fails. **Step 3:** port the core store (no legacy). **Step 4:** PASS + clippy.
- [ ] **Step 5: Commit** `feat(media): custom-art store`.

---

### Task 14: `pool.rs` -- priority worker pool

**Files:** Create `crates/soul-audio-media/src/pool.rs`; inline test.

**Port source:** `app/src/media/pool.rs` (`PoolHandle`, `Priority`, `pool_size`, submit/cancel, `catch_unwind` worker loop, Condvar queue, Drop shutdown). Lift verbatim -- it is already rune-free.

**Interfaces:** Produces `pub(crate) struct PoolHandle` with `new(usize)`, `submit(u64, Priority, Box<dyn FnOnce()+Send+'static>)`, `cancel(u64)`; `pub(crate) enum Priority { Visible, Idle }`; `pub(crate) fn pool_size()->usize`.

- [ ] **Step 1: Failing test** -- submit N jobs that push their token to a shared `Mutex<Vec<u64>>`; after a short join/settle, all tokens present; a cancelled-before-run token is absent; a panicking job does not kill the worker (a later job still runs).
- [ ] **Step 2:** fails. **Step 3:** port. **Step 4:** PASS (use a `Condvar`/sleep-free settle: submit then block on a completion count) + clippy.
- [ ] **Step 5: Commit** `feat(media): priority decode worker pool`.

---

### Task 15: `MediaStore` -- the public API

**Files:** Modify `crates/soul-audio-media/src/lib.rs` (the `MediaStore` facade + `MediaConfig`); test end-to-end against the Task 12 fixture + a fake remote.

**Port source:** `app/src/media/mod.rs` `MediaCache` orchestration (`image`/`scan_image`/`pump`/`finish`/`resolve`/`try_disk`/`schedule`/`build_placeholder`/`content_stamp`/`stamp_for`, the `mem`/`disk`/`inflight`/`failed`/`done` fields, `Completion` tuple). **Adaptations:** no `rune`/`AppHandle`/`Waker`/`PlayerHandle`; `get` returns `MediaFrame { full: Option<Image>, placeholder: Option<Image> }` (raw RGBA); the UI wakeup is `on_ready(Box<dyn Fn()+Send+Sync>)` called from the completion side; `pump()` drains `done` and returns the finished `(CacheKey, MediaFrame)`s (the app GPU-uploads them); retrieval delegates to Task 12; decode/thumbhash/mem/disk/pool to Tasks 6-9,14; custom to Task 13.

**Interfaces:** Produces
```rust
pub struct MediaConfig { pub cache_dir: PathBuf, pub custom_dir: PathBuf, pub mem_budget: usize, pub workers: usize }
pub struct MediaStore { /* lib, remote: Arc<dyn RemoteMediaSource>, mem, disk, pool, custom, done, on_ready */ }
impl MediaStore {
    pub fn new(lib: Arc<Library>, remote: Arc<dyn RemoteMediaSource>, cfg: MediaConfig) -> Self;
    pub fn on_ready(&mut self, cb: Box<dyn Fn() + Send + Sync + 'static>);
    pub fn get(&self, req: MediaRequest, size: DisplaySize) -> MediaFrame;
    pub fn pump(&self) -> Vec<(MediaRequest, MediaFrame)>;
    pub fn set_custom(&self, entity: MediaEntity, source: &Path) -> anyhow::Result<()>;
    pub fn clear_custom(&self, entity: MediaEntity) -> anyhow::Result<()>;
    pub fn forget(&self, req: &MediaRequest);
}
```

- [ ] **Step 1: Failing test** -- `MediaStore::new(fixture_lib, Arc::new(Fake), cfg_tempdirs)`; `get(TrackCover(embed_track), big_size)` returns a frame; after `pump()` (drive the pool to completion), a second `get` returns `full: Some(..)`; a cold `get` returns `placeholder`/empty then upgrades after pump; `set_custom(Album{..}, &file)` then `get(AlbumCover{..})` reflects the custom art; `forget` drops the cached full.
- [ ] **Step 2:** fails. **Step 3:** implement the facade wiring Tasks 6-14 together (mem-hit -> disk-hit -> cold-schedule flow; progressive `MediaFrame`). **Step 4:** PASS + clippy.
- [ ] **Step 5: Commit** `feat(media): MediaStore facade (get/pump/on_ready/custom)`.

---

### Task 16: `sealed_media` arch test + ARCHITECTURE.md

**Files:** Create `crates/architecture-tests/tests/sealed_media.rs`; modify `docs/ARCHITECTURE.md`.

**Port source:** `crates/architecture-tests/tests/sealed_reader.rs` (the allowlist + `production_text` + workspace-member walk mechanism).

**Interfaces:** Produces a test that fails if any production `src` outside the allowlist contains an image-decode symbol.

- [ ] **Step 1: Write the test** mirroring `sealed_reader`: `const DECODE_ALLOWLIST: &[&str] = &["soul-audio-media", "soul-audio-artbake"]` (artbake is the 1-bit DAP encoder); `const SEALED: &[&str] = &["image::load_from_memory", "image::ImageReader", "jxl_oxide", "JxlImage"]`; walk workspace members' `production_text(src)`; assert no violation outside the allowlist. (Also a second check: `COVER_STEMS`-style selection only in `soul-audio-tags` + the two sanctioned callers `soul-audio-import`/`soul-audio-media`.)
- [ ] **Step 2: Run it** -- it must PASS now (only media/artbake decode; selection converged in Task 3). If it flags a real stray, fix that crate.
  Run: `CARGO_TARGET_DIR=E:/cargo-target/core-media cargo test -p architecture-tests sealed_media`
- [ ] **Step 3: Update `docs/ARCHITECTURE.md`** -- a short section stating the two entry points: `Library`/`Repository` for catalog data, `MediaStore` for visual media; nothing else reads a track/image/side file or runs an image decoder; the `sealed_reader` + `sealed_media` tests enforce it.
- [ ] **Step 4: Full gate** (timeout 600000): `CARGO_TARGET_DIR=E:/cargo-target/core-media cargo xtask verify`. Expected: green (fmt + clippy + rustdoc + full test suite + firmware).
- [ ] **Step 5: Commit** `test(arch): seal image decode to soul-audio-media + document the two entry points`.

---

## After all tasks
Run the final whole-branch review, then land Phase 1 via a squash PR to `soul-audio-core` main (branch `feat/soul-audio-media`). Phase 2 (the app rewire onto `MediaStore` + the host `RemoteMediaSource` impl + deleting the lifted app modules) is a separate plan that starts after this merges.
