//! The core-owned identity file format: `Identity::encode` / `Identity::decode`
//! round-trip a real scanned identity, are deterministic, refuse a newer
//! version and never panic on corrupt input.

use std::fs;
use std::path::{Path, PathBuf};

use soul_audio_import::{
    IDENTITY_MAGIC, IDENTITY_VERSION, Identity, IdentityDecodeError, Metadata, ScanCache,
    scan_incremental,
};

fn root(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("import-idcodec-{}-{tag}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn testdata(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata")
        .join(name)
}

/// A scanned identity with live tracks, a ghost and a logged move.
fn scanned(tag: &str) -> (PathBuf, ScanCache) {
    let dir = root(tag);
    fs::create_dir_all(dir.join("A")).unwrap();
    fs::copy(testdata("tagged.flac"), dir.join("A/a.flac")).unwrap();
    fs::copy(testdata("complex.flac"), dir.join("A/b.flac")).unwrap();
    fs::copy(testdata("arted.flac"), dir.join("A/c.flac")).unwrap();
    let s0 = scan_incremental(&dir, &ScanCache::default(), 1, &mut |_| {}).unwrap();
    fs::remove_file(dir.join("A/b.flac")).unwrap(); // -> ghost
    fs::create_dir_all(dir.join("B")).unwrap();
    fs::rename(dir.join("A/c.flac"), dir.join("B/c.flac")).unwrap(); // -> move
    let s1 = scan_incremental(&dir, &s0.cache, 1, &mut |_| {}).unwrap();
    assert_eq!(s1.cache.identity().ghosts().len(), 1);
    assert_eq!(s1.moves.len(), 1);
    (dir, s1.cache)
}

#[test]
fn a_scanned_identity_round_trips_and_rescans_without_reminting() {
    let (dir, cache) = scanned("rt");
    let id = cache.identity().clone();
    let bytes = id.encode();
    assert_eq!(&bytes[..8], &IDENTITY_MAGIC);
    assert_eq!(&bytes[8..12], &IDENTITY_VERSION.to_le_bytes());
    let back = Identity::decode(&bytes).unwrap();
    assert_eq!(back, id);
    assert_ne!(back.source_uid(), 0);

    // Paired with no metadata (a discarded metadata cache), the next scan
    // re-reads every file and keeps every uid and the ghost.
    let s = scan_incremental(
        &dir,
        &ScanCache::from_parts(back, Metadata::default()),
        1,
        &mut |_| {},
    )
    .unwrap();
    for rel in ["A/a.flac", "B/c.flac"] {
        let p = dir.join(rel);
        assert_eq!(s.cache.uid_of(&p), cache.uid_of(&p), "{rel}");
    }
    assert_eq!(s.cache.identity().ghosts(), cache.identity().ghosts());
    assert_eq!(s.cache.identity().source_uid(), id.source_uid());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn encoding_is_deterministic() {
    let (dir, cache) = scanned("det");
    let id = cache.identity();
    let a = id.encode();
    // A clone rebuilds its HashMap (another iteration order): same bytes.
    assert_eq!(id.clone().encode(), a);
    assert_eq!(Identity::decode(&a).unwrap().encode(), a);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_empty_identity_round_trips() {
    let bytes = Identity::default().encode();
    assert_eq!(Identity::decode(&bytes).unwrap(), Identity::default());
}

#[test]
fn a_newer_or_unknown_version_is_an_error_never_a_discard() {
    let mut bytes = Identity::default().encode();
    bytes[8..12].copy_from_slice(&(IDENTITY_VERSION + 1).to_le_bytes());
    assert_eq!(
        Identity::decode(&bytes),
        Err(IdentityDecodeError::NewerVersion {
            found: IDENTITY_VERSION + 1,
            supported: IDENTITY_VERSION,
        })
    );
    bytes[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(matches!(
        Identity::decode(&bytes),
        Err(IdentityDecodeError::NewerVersion { .. })
    ));
    bytes[8..12].copy_from_slice(&0u32.to_le_bytes());
    assert_eq!(
        Identity::decode(&bytes),
        Err(IdentityDecodeError::UnknownVersion(0))
    );
    let e = IdentityDecodeError::NewerVersion {
        found: 9,
        supported: 1,
    };
    assert!(e.to_string().contains("newer"), "{e}");
}

#[test]
fn not_an_identity_is_rejected() {
    assert_eq!(
        Identity::decode(b""),
        Err(IdentityDecodeError::NotAnIdentity)
    );
    assert_eq!(
        Identity::decode(b"SOULIDT"),
        Err(IdentityDecodeError::NotAnIdentity)
    );
    // A pre-v9 serde blob (JSON / postcard) is not an identity file.
    assert_eq!(
        Identity::decode(br#"{"source_uid":1,"next_uid":2}"#),
        Err(IdentityDecodeError::NotAnIdentity)
    );
}

#[test]
fn every_truncation_and_extension_is_detected() {
    let (dir, cache) = scanned("trunc");
    let bytes = cache.identity().encode();
    for len in 0..bytes.len() {
        assert!(
            Identity::decode(&bytes[..len]).is_err(),
            "truncated to {len} of {} decoded",
            bytes.len()
        );
    }
    let mut longer = bytes.clone();
    longer.push(0);
    assert_eq!(Identity::decode(&longer), Err(IdentityDecodeError::Corrupt));
    let _ = fs::remove_dir_all(&dir);
}

/// xorshift64*: a deterministic stream for the fuzz-ish tests.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[test]
fn corrupt_input_never_panics_and_never_decodes_as_something_else() {
    let (dir, cache) = scanned("fuzz");
    let good = cache.identity().encode();
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for round in 0..4000 {
        let mut b = good.clone();
        match round % 4 {
            // Flip 1..4 random bits.
            0 => {
                for _ in 0..=rng.below(4) {
                    let i = rng.below(b.len());
                    b[i] ^= 1 << rng.below(8);
                }
            }
            // Overwrite a random run with random bytes.
            1 => {
                let at = rng.below(b.len());
                for x in b.iter_mut().skip(at).take(1 + rng.below(16)) {
                    *x = rng.next() as u8;
                }
            }
            // Truncate at a random point and append junk.
            2 => {
                b.truncate(rng.below(b.len()));
                for _ in 0..rng.below(32) {
                    b.push(rng.next() as u8);
                }
            }
            // Pure noise behind a valid magic + version.
            _ => {
                b.truncate(12);
                for _ in 0..rng.below(512) {
                    b.push(rng.next() as u8);
                }
            }
        }
        if b == good {
            continue;
        }
        // Any change is refused (header, length or checksum); it must not
        // panic and must not yield a different identity.
        match Identity::decode(&b) {
            Err(_) => {}
            Ok(id) => assert_eq!(&id, cache.identity(), "round {round}"),
        }
    }
    let _ = fs::remove_dir_all(&dir);
}
