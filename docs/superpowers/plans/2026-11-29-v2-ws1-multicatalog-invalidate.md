# v2 WS1 — MultiCatalog cache-aware + Invalidate — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax.

**Goal:** Make `MultiCatalog` propagate cache invalidation to its members and clear its own merge memo, so `Repository<MultiCatalog>.invalidate()` works end-to-end.

**Architecture:** A `CatalogInvalidate: Catalog + Invalidate` supertrait (with an explicit `as_catalog()` upcast, because MSRV 1.85 lacks trait upcasting) becomes `MultiCatalog`'s member type. `impl Invalidate for MultiCatalog` fans `invalidate_*` out to every member and resets its lazily-built `orders/ranks` memo. Non-cached member sources get a no-op `Invalidate` so existing members still qualify.

**Tech Stack:** Rust 2024 (MSRV **1.85 — no trait upcasting**), `soul-audio-catalog` (`Invalidate` trait lives here), `soul-audio-multicatalog` (StdAdapter), `soul-audio-repository` (Kernel, `CachedSource`) as a dev-dep for tests.

## Global Constraints
- Worktree `D:\dev\soulaudio\core-soulidx-cache` (branch `feat/repository-v2`).
- `CARGO_TARGET_DIR=E:/cargo-target/core-soulidx-cache` in EVERY shell (hooks build; D: full).
- Conventional Commits, NO AI/Co-Authored-By; NEVER `--no-verify`/bypass signing; fmt + clippy(`-D warnings`) + commit-msg hooks must pass.
- `soul-audio-multicatalog` stays **StdAdapter** tier; `soul-audio-catalog` stays **Kernel**. `architecture-tests` must stay green (no new *normal* deps; test fixtures use dev-deps only).
- MSRV 1.85: **do not** rely on trait upcasting — use the `as_catalog()` method.
- Use `git -C D:/dev/soulaudio/core-soulidx-cache …` (shell cwd is not this repo).

---

### Task 1: `CatalogInvalidate` supertrait + no-op `Invalidate` for non-cached sources

**Files:**
- Modify: `crates/soul-audio-catalog/src/invalidate.rs` (add the supertrait + the `SliceSource` no-op impl)
- Modify: `crates/soul-audio-catalog/src/lib.rs` (export `CatalogInvalidate`)

**Interfaces — Produces:**
- `pub trait CatalogInvalidate: Catalog + Invalidate { fn as_catalog(&self) -> &dyn Catalog; }`
- `impl<T: Catalog + Invalidate> CatalogInvalidate for T { fn as_catalog(&self) -> &dyn Catalog { self } }`
- `impl Invalidate for soul_audio_core::SliceSource<'_>` (no-op) — so `IndexReader<SliceSource>` is `Invalidate` (nothing to invalidate on an in-RAM slice).

- [ ] **Step 1: Write the failing test** (in `invalidate.rs`, `#[cfg(test)]`)

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use soul_audio_core::SliceSource;

    #[test]
    fn slice_source_is_a_noop_invalidate() {
        let mut s = SliceSource::new(&[1u8, 2, 3]);
        s.invalidate_all();          // compiles ⇒ SliceSource: Invalidate
        s.invalidate_range(0, 10);
    }
}
```

- [ ] **Step 2: Run, verify fail** — `… cargo test -p soul-audio-catalog invalidate` → FAIL (`SliceSource: Invalidate` unsatisfied).

- [ ] **Step 3: Implement** (append to `invalidate.rs`)

```rust
/// A [`Catalog`] that can also have its caches invalidated. The member type of
/// `MultiCatalog`. `as_catalog` is an explicit upcast to `&dyn Catalog`
/// (MSRV 1.85 has no trait upcasting).
pub trait CatalogInvalidate: crate::Catalog + Invalidate {
    fn as_catalog(&self) -> &dyn crate::Catalog;
}
impl<T: crate::Catalog + Invalidate> CatalogInvalidate for T {
    fn as_catalog(&self) -> &dyn crate::Catalog {
        self
    }
}

// Non-cached sources have nothing to invalidate — a no-op keeps them usable as
// `MultiCatalog` members (and keeps `IndexReader<SliceSource>: Invalidate`).
impl Invalidate for soul_audio_core::SliceSource<'_> {
    fn invalidate_all(&mut self) {}
    fn invalidate_range(&mut self, _lo: u64, _hi: u64) {}
}
```
In `lib.rs`, extend the invalidate re-export: `pub use invalidate::{CatalogInvalidate, Invalidate};`. (Confirm `soul-audio-catalog` depends on `soul-audio-core` — it does — so it can name `SliceSource`.)

- [ ] **Step 4: Run, verify pass** — `… cargo test -p soul-audio-catalog invalidate` → PASS; `… cargo clippy -p soul-audio-catalog --all-targets -- -D warnings` clean.

- [ ] **Step 5: Commit** — `feat(catalog): CatalogInvalidate supertrait + no-op Invalidate for SliceSource`

---

### Task 2: Widen `MultiCatalog::Member` to `CatalogInvalidate` (no behavior change)

**Files:**
- Modify: `crates/soul-audio-multicatalog/src/lib.rs`

**Interfaces:**
- Consumes: `CatalogInvalidate` (Task 1).
- Produces: `type Member = Box<dyn CatalogInvalidate + Send>`; `MultiCatalog::new(members: Vec<Member>)` unchanged in shape.

- [ ] **Step 1:** Change `type Member = Box<dyn Catalog + Send>` (lib.rs:159) → `type Member = Box<dyn soul_audio_catalog::CatalogInvalidate + Send>`. Import `CatalogInvalidate` in the crate's `use` block.

- [ ] **Step 2: Build to surface every upcast site**
Run: `… cargo build -p soul-audio-multicatalog 2>&1 | tail -30`
Expected: errors where a member is passed as `&dyn Catalog`. Fix EACH by inserting `.as_catalog()`:
- `global_ranks` (lib.rs:162-185): the two closures stay `Fn(&dyn Catalog)`; change the three call sites `count(&**m)`→`count((**m).as_catalog())`, `name(&**m, l)`→`name((**m).as_catalog(), l)`, `count(&**m)` in the `.map` likewise.
- `route_seq` (lib.rs:359-378): keep `count: impl Fn(&dyn Catalog)`; change `count(&**m)`→`count((**m).as_catalog())`; the return `Ok((s as u32, i, &**m))` — change the return type `&(dyn Catalog + Send)` → keep members callable: return `(**m).as_catalog()` and change the fn's return type to `(u32, u32, &dyn Catalog)` (drop `+ Send` — callers only call methods). Update `member()` (lib.rs:351) the same way: return type `-> Result<&dyn Catalog, CatalogError>`, body `.map(|b| (**b).as_catalog())`.
- `TitleStream::read(&**m)` (lib.rs:436) → `TitleStream::read((**m).as_catalog())`.
- Any other site the compiler flags: same `.as_catalog()` fix. Do NOT change the `impl Catalog for MultiCatalog` method bodies that call `self.member(s)?.track(...)` — those still work (method returns `&dyn Catalog`).

- [ ] **Step 3:** The crate's own tests construct members as `Box::new(IndexReader::new(SliceSource::new(&bytes)))`. With Task 1, `IndexReader<SliceSource>: CatalogInvalidate`, so they still fit `Member` — but confirm the `Box::new(...)` coerces to `Box<dyn CatalogInvalidate + Send>` (it does). If a test names the member type explicitly, update it.

- [ ] **Step 4: Run** — `… cargo test -p soul-audio-multicatalog 2>&1 | tail -20` → all existing tests PASS (no behavior change); `… cargo clippy -p soul-audio-multicatalog --all-targets -- -D warnings` clean.

- [ ] **Step 5: Commit** — `refactor(multicatalog): widen Member to CatalogInvalidate (MSRV-safe as_catalog upcast)`

---

### Task 3: `impl Invalidate for MultiCatalog` (fan-out + memo clear) + tests

**Files:**
- Modify: `crates/soul-audio-multicatalog/src/lib.rs`
- Modify: `crates/soul-audio-multicatalog/Cargo.toml` (dev-dep `soul-audio-repository` for the cached-reader fixture)

**Interfaces:**
- Consumes: widened `Member` (Task 2); `CachedSource` (dev-dep), `Invalidate` (catalog).
- Produces: `impl Invalidate for MultiCatalog`.

- [ ] **Step 1: Add the dev-dep** to `Cargo.toml` `[dev-dependencies]`:
`soul-audio-repository = { path = "../soul-audio-repository" }`

- [ ] **Step 2: Write the failing tests** (new `#[cfg(test)] mod invalidate_tests` in lib.rs). Use a `SwitchSource` that serves buffer A, then buffer B after `flip()` (two baked indexes of different track counts), wrapped in `CachedSource` so caching is real:

```rust
#[cfg(test)]
mod invalidate_tests {
    use super::*;
    use core::cell::Cell;
    use embedded_io::{ErrorType, Read, Seek, SeekFrom};
    use soul_audio_catalog::{Catalog, Invalidate};
    use soul_audio_index::build::{synth::synth, write_index};
    use soul_audio_index::IndexReader;
    use soul_audio_repository::CachedSource;

    // Serves `a` until flip(), then `b`. Read+Seek over whichever is active.
    struct SwitchSource { a: Vec<u8>, b: Vec<u8>, on_b: Cell<bool>, pos: u64 }
    impl SwitchSource {
        fn new(a: Vec<u8>, b: Vec<u8>) -> Self { Self { a, b, on_b: Cell::new(false), pos: 0 } }
        fn buf(&self) -> &[u8] { if self.on_b.get() { &self.b } else { &self.a } }
    }
    impl ErrorType for SwitchSource { type Error = core::convert::Infallible; }
    impl Read for SwitchSource {
        fn read(&mut self, out: &mut [u8]) -> Result<usize, Self::Error> {
            let buf = if self.on_b.get() { &self.b } else { &self.a };
            let n = (buf.len() as u64).saturating_sub(self.pos).min(out.len() as u64) as usize;
            out[..n].copy_from_slice(&buf[self.pos as usize..self.pos as usize + n]);
            self.pos += n as u64; Ok(n)
        }
    }
    impl Seek for SwitchSource {
        fn seek(&mut self, from: SeekFrom) -> Result<u64, Self::Error> {
            let len = self.buf().len() as u64;
            self.pos = match from { SeekFrom::Start(o)=>o, SeekFrom::End(o)=>(len as i64 + o) as u64, SeekFrom::Current(o)=>(self.pos as i64 + o) as u64 };
            Ok(self.pos)
        }
    }

    fn member(a_tracks: u32, b_tracks: u32) -> Box<dyn CatalogInvalidate + Send> {
        let a = write_index(&synth(a_tracks, 1, false)).unwrap();
        let b = write_index(&synth(b_tracks, 2, false)).unwrap();
        // the SwitchSource must flip after construction; return both the reader and a flip handle via a shared cell
        Box::new(IndexReader::new(CachedSource::<_, 4>::new(SwitchSource::new(a, b))))
    }

    #[test]
    fn invalidate_fans_out_to_member_caches() {
        // single member; prime the cache on A (count=3), flip to B (count=5),
        // still cached ⇒ 3, invalidate ⇒ 5.
        // (Construct so you hold a handle to flip the inner SwitchSource — e.g.
        //  build the IndexReader, read count, then reach the source via a test hook
        //  or build the member from an Rc<SwitchState>. Implement the minimal handle.)
        // Assert: before invalidate the count is the cached A value; after
        // `multi.invalidate_all()` it is the B value.
    }

    #[test]
    fn invalidate_clears_the_merge_memo() {
        // two members; call `multi.order(BrowseAxis::Title, 0)` to build the memo;
        // flip both sources; `multi.invalidate_all()`; assert the re-merged order
        // reflects the new (B) track set (memo was rebuilt, not reused).
    }
}
```
*(The flip-handle wiring: give `SwitchSource` an `Rc<Cell<bool>>` shared with the test so `flip()` is reachable after the source is moved into the reader; the plan's implementer writes that minimal handle. Keep tests no-`unsafe`.)*

- [ ] **Step 3: Run, verify fail** — `… cargo test -p soul-audio-multicatalog invalidate_tests` → FAIL (`MultiCatalog: Invalidate` unsatisfied).

- [ ] **Step 4: Implement** (in lib.rs, near the `Catalog` impl)

```rust
impl soul_audio_catalog::Invalidate for MultiCatalog {
    fn invalidate_all(&mut self) {
        for m in &mut self.members {
            m.invalidate_all();
        }
        self.clear_memo();
    }
    fn invalidate_range(&mut self, lo: u64, hi: u64) {
        for m in &mut self.members {
            m.invalidate_range(lo, hi);
        }
        self.clear_memo();
    }
}

impl MultiCatalog {
    /// Drop the lazily-built merge state so the next read rebuilds it over the
    /// (now invalidated) members.
    fn clear_memo(&mut self) {
        let mut c = self.cache.get_mut().unwrap_or_else(|e| e.into_inner());
        const NONE_ORDER: Option<Vec<u32>> = None;
        c.orders = [NONE_ORDER; AXIS_COUNT];
        c.ranks = None;
    }
}
```
*(`invalidate_all` takes `&mut self`, so `self.cache.get_mut()` avoids a lock; members are `&mut` so `m.invalidate_all()` resolves via `CatalogInvalidate: Invalidate`.)*

- [ ] **Step 5: Run, verify pass + full gate** — `… cargo test -p soul-audio-multicatalog` → all PASS; `… cargo test -p architecture-tests` → still green; `… cargo clippy -p soul-audio-multicatalog --all-targets -- -D warnings` clean.

- [ ] **Step 6: Commit** — `feat(multicatalog): Invalidate fans out to members + clears the merge memo`

---

## Self-review (coverage vs spec §4 WS1)
- Member widened to `CatalogInvalidate` → Task 2. ✓
- `impl Invalidate for MultiCatalog` fan-out + memo clear → Task 3. ✓
- No-op for non-cached members (so existing members compile) → Task 1. ✓
- MSRV-1.85 upcast handled via `as_catalog()` → Task 1/2. ✓
- Tests: fan-out freshness + memo rebuild over cached readers → Task 3. ✓
- Tier/arch-tests unaffected (dev-dep only) → Task 3 note. ✓
- Open: the `SwitchSource` flip-handle is described, not fully coded — the implementer writes the minimal `Rc<Cell>` handle (flagged, not a silent gap).
