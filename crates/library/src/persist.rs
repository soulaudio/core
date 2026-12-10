//! The persistence seam for scan state (identity + metadata): owned here (the
//! sanctioned data-access crate) so both the app's filesystem-backed
//! persister and a future stateful store can share one contract.

use std::path::Path;

use soul_audio_import::{Identity, Metadata, ScanCache};

/// The durable-persistence seam the host writes scan state through, so the host
/// itself stays free of any config-path knowledge: the app injects a
/// filesystem-backed implementation (`config::FileScanState`), the server its own,
/// and tests an in-memory or deliberately-failing one.
///
/// The ordering contract (see [`Identity`]): the host calls
/// [`persist_identity`](Self::persist_identity) for a rescanned root and only
/// publishes that root's bake and truncates its move journal once the call
/// returned `Ok`: a bake carrying freshly minted uids must never be published
/// before the identity that owns those uids is durably on disk, or a crash would
/// let the next scan reuse them. [`persist_metadata`](Self::persist_metadata) is
/// best-effort (the metadata half is re-extractable), so it returns nothing and
/// can run after publishing, coalesced.
pub trait ScanStatePersister: Send + Sync {
    /// Durably persist `root`'s [`Identity`] (atomic temp-file write + fsync +
    /// rename) and return only once it is on disk. Called **before** the scan's
    /// bake is published. An `Err` tells the host to hold that root's previous
    /// published state rather than hand out unpersisted uids.
    fn persist_identity(&self, root: &Path, identity: &Identity) -> std::io::Result<()>;
    /// Persist `root`'s re-extractable [`Metadata`] (best-effort: a lost write
    /// only costs a re-read, never an identity). Runs after publishing.
    fn persist_metadata(&self, root: &Path, metadata: &Metadata);
    /// A de-configured root: move its identity aside (kept, never deleted, so a
    /// re-add keeps the same uids) and drop its disposable metadata. Default
    /// no-op for persisters that do not retire (server / tests).
    fn retire(&self, _root: &Path) {}
    /// The last persisted [`ScanCache`] for `root` (identity + metadata), if any,
    /// restoring a retired identity in the process, so a root configured again
    /// mid-session resumes with its prior uids instead of cold-scanning into a
    /// fresh namespace. Default `None` (no durable prior).
    fn load_prior(&self, _root: &Path) -> Option<ScanCache> {
        None
    }
    /// The `source_uid` this persister last durably recorded for `root` (its
    /// `roots.toml` entry), if any. The host reads it **before**
    /// [`persist_identity`](Self::persist_identity) overwrites it, and compares it
    /// against the scan's fresh `source_uid`: a recorded uid that differs means the
    /// durable identity was lost and core minted a new namespace (an identity
    /// reset), so the host re-attaches user data by path. `None` for a never-seen
    /// root (a first scan, not a reset) or a persister with no durable record
    /// (server / tests), so neither reports a false reset.
    fn recorded_source_uid(&self, _root: &Path) -> Option<u64> {
        None
    }
}

/// A [`ScanStatePersister`] that persists nothing: the default for a headless /
/// offline handle and the tests that do not exercise persistence. Identity writes
/// "succeed" (as no-ops) so a bake is published as before.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopPersister;

impl ScanStatePersister for NoopPersister {
    fn persist_identity(&self, _root: &Path, _identity: &Identity) -> std::io::Result<()> {
        Ok(())
    }
    fn persist_metadata(&self, _root: &Path, _metadata: &Metadata) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noop_persister_persist_identity_succeeds_as_a_no_op() {
        let persister = NoopPersister;
        assert!(
            persister
                .persist_identity(Path::new("/x"), &Identity::default())
                .is_ok()
        );
    }

    #[test]
    fn noop_persister_defaults_report_no_durable_prior_state() {
        let persister = NoopPersister;
        assert!(persister.load_prior(Path::new("/x")).is_none());
        assert_eq!(persister.recorded_source_uid(Path::new("/x")), None);
    }

    #[test]
    fn noop_persister_persist_metadata_and_retire_are_callable_no_ops() {
        let persister = NoopPersister;
        persister.persist_metadata(Path::new("/x"), &Metadata::default());
        persister.retire(Path::new("/x"));
    }
}
