# soulidx Cached Access Layer — Context & Handoff

> Living handoff doc for a long-horizon, cross-repo effort. Update the **Status** and
> **Decisions** sections every session. Started 2026-11-29.

## 1. The directive (user intent — do not lose)

Build a **single sanctioned, transparently-caching typed read API over `.soulidx`** — think
"EF Core for soulidx". Requirements:

- **R1** Typed access API: the ONLY sanctioned way to read `.soulidx`. Reading *through* it
  caches automatically (read-through).
- **R2** **Tunable** cache budget (how much to cache) as a parameter.
- **R3** **`no_std`** — must run on the DAP firmware (soul-listener / Embassy).
- **R4** **Disable-able with ~zero overhead** — low-RAM DAP can turn caching off.
- **R5** **Enforced**: app/firmware code may NEVER reference/call the raw `IndexReader`
  (or `MultiCatalog`) directly — must go through this layer.
- **R6** Proper **vertical slice**: lives in the **core** repo; adopted + enforced in BOTH
  **soul-player-ng** and **soul-listener**.
- **R7** Two **GitHub issues** (this cache layer + the option-2 decode-ahead gap), grounded in
  web-researched best practices.
- **R8** A **properly detailed spec**; discuss open questions with the user.
- **R9** Cross-repo: all 3 repos; new worktrees/branches (done).
- **R10** Long context → maintain **handoff/context docs** (this file + per-worktree progress).

## 2. Current reality (research 2026-11-29)

- **Option 1 — reader block/page cache: none exists.** `IndexReader` (core-v9
  `crates/soul-audio-index/src/reader.rs`) does a fresh `seek`+`read_exact` per row/id/string
  (`reader.rs:247`); binary-searches/path-walks re-read the same offsets. The 64-block LRU is
  only a *benchmark model* (`benches/reader.rs`). It's **moot today** because every real call
  site backs the reader with an in-RAM `SliceSource` (whole index resident → memcpy), and the
  desktop library actually does a **live FS scan** (`soul-audio-service/src/library.rs`), not a
  baked `.soulidx`. The cache only bites on the **DAP `SdSource`** path (firmware) — not yet
  driven on hardware. → This is the effort.
- **Option 2 — playback decode buffering: mostly already built.** 64 KiB input `BufReader`,
  ~200 ms SPSC output ring (`ringbuf::HeapRb`), gapless *open-ahead* preload (PRELOAD=2 desktop /
  1 CLI/DAP). Missing: **decode-ahead** of the next track's PCM, decoded-sample cache, adaptive
  preload. → Separate, lower-priority GitHub issue (NOT this effort's core).

## 3. Repos, roles, worktrees

| Repo | Remote | Role | Worktree (this effort) | Base branch |
|---|---|---|---|---|
| soul-audio-core | github soulaudio/soul-audio-core | **library** — cache layer lives here | `D:\dev\soulaudio\core-soulidx-cache` | `feat/soulidx-v9` |
| soul-player-ng | github soulaudio/soul-player-ng | desktop app consumer | `D:\dev\soulaudio\ng-soulidx-cache` | `main` |
| soul-listener | **local only (no remote)** | **DAP firmware** (Embassy, `no_std`) | `D:\dev\soulaudio\listener-soulidx-cache` | `main` |

All on branch **`feat/soulidx-cache`**.

## 4. Hard rules (from soulaudio-working-constraints memory)

- Builds → `CARGO_TARGET_DIR=E:/cargo-target/<worktree>` in EVERY shell (incl. before
  commit/push — hooks build). D: is nearly full. One target dir per worktree.
- Commits: **Conventional Commits**, NO AI/Claude/Co-Authored-By text, never `--no-verify`,
  never bypass signing.
- Secrets via `sops` only. `E:\audio-library` is read-only.
- Specs → `docs/superpowers/specs/YYYY-MM-DD-<topic>-design.md`. Per-worktree progress ledger →
  `.superpowers/sdd/progress.md`.
- **Never switch soul-player-ng's existing checkouts' branches** — always a new worktree.

## 5. Open design questions (resolve in spec / with user)

1. **Packaging**: new crate (e.g. `soul-audio-catalog-access`) vs a module inside
   `soul-audio-index` / `soul-audio-multicatalog`?
2. **Cache granularity**: block/page-level (wrap the byte source `S`) vs semantic-level (cache
   resolved rows/strings/albums) vs a 2-tier of both?
3. **Policy**: LRU vs CLOCK/Second-Chance vs SIEVE (pending research); fixed-capacity, no-alloc.
4. **Disable mechanism**: compile-time (const-generic `N=0` / cargo feature → zero cost) vs
   runtime (budget=0)? Likely compile-time for the firmware zero-overhead guarantee.
5. **Insertion seam**: wrap `IndexReader`, or `MultiCatalog`, or both? (MultiCatalog is the
   multi-source merge; the sanctioned API probably sits at/above it.)
6. **Enforcement strength**: `pub(crate)` seal + `architecture-tests` + clippy
   `disallowed-types` — how strict, and exactly which mechanism (pending research on the
   `architecture-tests` crate).
7. **Base branch**: core work is stacked on `feat/soulidx-v9` (unmerged). Confirm OK.
8. **Thread model**: desktop multi-threaded vs firmware single-core — shared-cache interior
   mutability (RefCell/Cell vs atomics).

## 6. GitHub issues (soulaudio/soul-audio-core)

- [x] **#191** — soulidx repository/caching layer (this effort):
  https://github.com/soulaudio/soul-audio-core/issues/191
- [x] **#192** — next-track decode-ahead / decoded prefetch (option 2 gap):
  https://github.com/soulaudio/soul-audio-core/issues/192

## 7. Status / next steps

- [x] Research dispatched: (a) best-practices web (caching policies + EF-Core-like access +
  Rust boundary enforcement); (b) cross-repo `.soulidx` usage + `architecture-tests` mechanism.
- [x] Worktrees created (core/ng/listener @ `feat/soulidx-cache`).
- [x] This context doc.
- [ ] Synthesize research → settle §5 decisions.
- [ ] Write detailed spec → `docs/superpowers/specs/2026-11-29-soulidx-cached-access-design.md`.
- [ ] Write the 2 GitHub issues.
- [ ] (after user approval) implement in core; adopt + enforce in ng + listener.

## 8. Unrelated background (other thread, not this effort)

A separate music-download effort (WoW/Hisaishi/KCD soundtracks via slskd) ran earlier this
session and is finishing in the background; unrelated to this work.

## 9. Research synthesis (2026-11-29) — findings + corrections

### Corrections to §1/§3 assumptions
- **soul-listener has NO code** — it's the hardware/enclosure/firmware-*design* repo (FreeCAD,
  STEP, Python, docs); no Cargo, no dep on core. The real DAP firmware reading `.soulidx` is
  **core's `soul-audio-firmware`** crate (`SdSource` + raw `IndexReader<S>`, N=1 device path,
  `firmware/playback.rs:63`, `main.rs:26`). ⇒ **2 code repos**: core (lib + firmware consumer) +
  soul-player-ng. The `listener-soulidx-cache` worktree is a no-op (keep only if we touch design
  docs).
- **soul-player-ng pins core by git rev** (`branch=main`, Cargo.lock rev `9cf69fd…`), **no
  `[patch]`**. New core API invisible to app until pushed to main + lock-bumped, or a temp
  `[patch]` → local core worktree. (Phase-0b's patch lived only in the ng-phase0b worktree.)

### Seam (where the layer inserts)
- `Catalog` trait = the port (`soul-audio-catalog/src/lib.rs:435`); both `IndexReader`
  (`soul-audio-index/src/reader.rs:132`, impl Catalog :707) and `MultiCatalog`
  (`soul-audio-multicatalog/src/lib.rs:233`, impl :625) implement it.
- **Firmware** uses raw `IndexReader<S>` directly (generic, no_std, no MultiCatalog).
- **App**: `soul-player-backend/src/library.rs` builds `IndexReader` ×3 (`:103,:156,:189`) →
  `MultiCatalog`; ALL reads via `Mutex<MultiCatalog>` behind `Library`. Single seam = `Library`.
- Existing cache: only `MultiCatalog`'s merged-order/ranks memo (`lib.rs:151`), not per-record
  reads. No lru/memoize crates anywhere.

### architecture-tests (enforcement engine) — core only
- Mechanism = `cargo_metadata` resolved-dep-graph assertions: `layering.rs` per-crate allowlists
  (`INDEX_ALLOWLIST` :93), `tiers.rs` tier flow (`index=Kernel`, `multicatalog=StdAdapter`,
  `firmware=Firmware`; Firmware may dep Kernel|NoStdAlloc, never StdAdapter — :75), `no_alloc.rs`
  runtime alloc-counter proving `IndexReader` is heap-free (:74).
- CAN enforce: forbid consumer crates from a direct normal dep on `soul-audio-index` (add an
  allowlist/tier rule). CANNOT: method-level misuse (needs `trybuild` — TODO per
  `architecture-tests/src/lib.rs:6-9`, or seal `IndexReader::new`); and cannot see the app repo.

### Best-practices spine (web research)
- **Policy:** CLOCK/second-chance (1 ref-bit/frame, no ghost lists, no sketch) — robust on
  scan-heavy browse; SIEVE close 2nd. Avoid ARC/W-TinyLFU/S3-FIFO on DAP (metadata/alloc).
- **Layout:** 4 KB cluster-aligned blocks, fixed arena of `const N` frames, set-associative
  (fully-assoc CLOCK when N tiny), hand-rolled over `heapless` (zero alloc). No-alloc LRU
  fallback: `uluru`/`const-lru`. Desktop may feature-swap `quick_cache`.
- **Disable:** compile-time distinct type (`N=0` or `Passthrough` impl), NOT a runtime bool.
- **Interior mutability:** `&self` + `RefCell` (byte frames) + `Cell` (hand/ref-bits). No atomics
  (single-core, `!Sync` correct).
- **Typed API (EF-Core idea):** `Catalog`-scoped context; typed getters → private-field newtypes;
  read-through is the only path to the store.
- **Enforcement (strongest):** crate split (raw vs typed) + cargo-deny bans. Adapted to THIS repo:
  seal `IndexReader::new` (pub(crate)/feature) so raw reader only constructible in the cache
  crate + architecture-tests allowlist + clippy `disallowed-types` + trybuild.

### Resolved decisions
- Policy = CLOCK; layout = 4 KB set-assoc heapless arena; capacity = `const N`; disable =
  compile-time `Passthrough`/`N=0`; interior mut = RefCell/Cell, no atomics.

### Forks — RESOLVED by user 2026-11-29
- **F1** → Embedded consumer = core's `soul-audio-firmware`. soul-listener has no code; user is
  unsure whether a soul-listener firmware (GitHub) should exist "but perhaps not the reading part."
  `listener-soulidx-cache` worktree stays **parked** (no v1 code); revisit if that firmware appears.
- **F2** → **block-cache-first (v1)**; record identity-map = v2. ✅
- **F3** → **new crate inside core**, named as a **repository/reader** (NOT "cache"); exposes a
  **vertical slice per entity** (tracks, albums, artists, folders; playlists later). Proposed name
  **`soul-audio-repository`** (confirm). ✅

### Spec
Written: `docs/superpowers/specs/2026-11-29-soulidx-repository-design.md` (DRAFT for user review).
Includes **explicit O(1) generation-bump cache invalidation** — `CachedSource::invalidate_all`/
`invalidate_range`, `Repository::invalidate`/`reset_source` (lazy refill; no-op when disabled) —
added per user 2026-11-29 so reindex / data-source changes re-dirty the cache for fresh reads.
