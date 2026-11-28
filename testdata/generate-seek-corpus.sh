#!/usr/bin/env bash
# Generate the seek-accuracy corpus used by
# `soul-audio-core/tests/seek_corpus.rs`: pink noise encoded losslessly across
# the sample-rate / channel-count space, which the committed fixtures do not
# cover (they are all ≤48 kHz). Needs ffmpeg. ~25 files, a few MB, gitignored.
#
#   bash testdata/generate-seek-corpus.sh
#   cargo test -p soul-audio-core --release --test seek_corpus -- --ignored --nocapture
#
# Noise on purpose: every sample is distinctive, so a seek that lands one frame
# early shows up as a mismatch rather than hiding inside a smooth waveform.
set -euo pipefail
cd "$(dirname "$0")"
FF="${FFMPEG_BIN:-ffmpeg}"
OUT="seek-corpus-local"
mkdir -p "$OUT"
rm -f "$OUT"/*.flac "$OUT"/*.wv "$OUT"/*.m4a

made=0
for rate in 8000 44100 48000 96000 192000; do
  for ch in 1 2 6; do
    src="$(mktemp --suffix=.wav)"
    if ! "$FF" -v error -y -f lavfi \
        -i "anoisesrc=sample_rate=$rate:amplitude=0.6:duration=3:color=pink" \
        -ac "$ch" -c:a pcm_s16le "$src" 2>/dev/null; then
      rm -f "$src"; continue
    fi
    for spec in "flac flac" "wavpack wv" "alac m4a"; do
      set -- $spec
      f="$OUT/s${rate}_${ch}ch.$2"
      if "$FF" -v error -y -i "$src" -c:a "$1" -sample_fmt s16 "$f" 2>/dev/null && [ -s "$f" ]; then
        made=$((made + 1))
      else
        # An encoder that declines a combination is not a failure of ours;
        # drop the empty file so the sweep never "passes" on a 0-byte input.
        rm -f "$f"
      fi
    done
    rm -f "$src"
  done
done
echo "Generated $made file(s) into testdata/$OUT/ (gitignored)."
echo "Run: cargo test -p soul-audio-core --release --test seek_corpus -- --ignored --nocapture"
