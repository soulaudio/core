//! MultiCatalog merge budget (spec §5): materialize every browse axis
//! (`order(axis, 0)`; the first call merges and caches) over 1M synthetic
//! tracks (`build::synth`), as 4 members of 250k (`multi_1m_k4_ms`) and as one
//! member (`multi_1m_k1_ms`, the no-merge fast path). A fresh `MultiCatalog`
//! per run over the same baked bytes; 2 warm-ups + 5 runs, gated on the min.
//!
//! Prints `BENCH <metric> <value>` lines for `cargo xtask bench-check`.
//! Run: `cargo bench -p soul-audio-multicatalog --bench merge`

use soul_audio_catalog::{BrowseAxis, Catalog, CatalogInvalidate};
use soul_audio_core::SliceSource;
use soul_audio_index::IndexReader;
use soul_audio_index::build::benchkit::{measure, time_ms};
use soul_audio_index::build::synth::synth;
use soul_audio_index::build::write_index;
use soul_audio_multicatalog::MultiCatalog;

const AXES: [BrowseAxis; 5] = [
    BrowseAxis::Title,
    BrowseAxis::ArtistAlbumTrack,
    BrowseAxis::Album,
    BrowseAxis::Folder,
    BrowseAxis::Genre,
];

fn bake(n: u32, seed: u64) -> &'static [u8] {
    Vec::leak(write_index(&synth(n, seed, false)).expect("bake"))
}

/// Wall time to materialize every axis of a fresh aggregate over `members`.
fn all_axes_ms(members: &[&'static [u8]]) -> f64 {
    let multi = MultiCatalog::new(
        members
            .iter()
            .map(|&b| {
                Box::new(IndexReader::new(SliceSource::new(b))) as Box<dyn CatalogInvalidate + Send>
            })
            .collect(),
    );
    time_ms(|| {
        for axis in AXES {
            std::hint::black_box(multi.order(axis, 0).expect("order"));
        }
    })
}

fn main() {
    let k4: Vec<&'static [u8]> = (0..4).map(|s| bake(250_000, 1000 + s)).collect();
    println!(
        "{}",
        measure(2, 5, || all_axes_ms(&k4)).line("multi_1m_k4_ms")
    );
    let k1 = [bake(1_000_000, 1000)];
    println!(
        "{}",
        measure(2, 5, || all_axes_ms(&k1)).line("multi_1m_k1_ms")
    );
}
