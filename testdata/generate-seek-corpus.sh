#!/usr/bin/env bash
# Generate the seek-accuracy corpus used by
# `soul-audio-core/tests/seek_corpus.rs`: pink noise encoded losslessly across
# the sample-rate / channel-count space, which the committed fixtures do not
# cover (they are all ≤48 kHz). Needs ffmpeg. Gitignored.
#
#   bash testdata/generate-seek-corpus.sh
#   cargo test -p soul-audio-core --release --test seek_corpus -- --ignored --nocapture
#
# Noise on purpose: every sample is distinctive, so a seek that lands one frame
# early shows up as a mismatch rather than hiding inside a smooth waveform.
#
# Two things this script learned the hard way, both of which produced a
# confident wrong answer the first time round:
#
#   * **The sample format is per encoder.** ffmpeg's flac takes `s16`/`s32`
#     while wavpack and alac take only *planar* (`s16p`/`s32p`) — passing `s16`
#     to them fails for anything but mono. The first corpus therefore held
#     mono-only WavPack and ALAC, and the sweep's "264 seeks bit-exact" covered
#     stereo and 5.1 for FLAC alone.
#   * **A skipped encode must be announced.** Silently dropping failures let
#     that gap look like a complete matrix, and led to mischaracterising the
#     WavPack block limit from a single data point (see #170).
#
# So: formats are per codec, and every skip is printed with its reason.
set -euo pipefail
cd "$(dirname "$0")"
FF="${FFMPEG_BIN:-ffmpeg}"
OUT="seek-corpus-local"
mkdir -p "$OUT"
rm -f "$OUT"/*.flac "$OUT"/*.wv "$OUT"/*.m4a

RATES="8000 44100 48000 96000 192000"
CHANNELS="1 2 6"
# codec:extension:sample_fmt — the format each encoder actually accepts.
CODECS="flac:flac:s16 wavpack:wv:s16p alac:m4a:s16p"

made=0
skipped=0
for rate in $RATES; do
  for ch in $CHANNELS; do
    src="$(mktemp --suffix=.wav)"
    if ! "$FF" -v error -y -f lavfi \
        -i "anoisesrc=sample_rate=$rate:amplitude=0.6:duration=3:color=pink" \
        -ac "$ch" -c:a pcm_s16le "$src" 2>/dev/null; then
      echo "  SKIP source ${rate}Hz ${ch}ch: ffmpeg could not synthesise it"
      skipped=$((skipped + 1))
      rm -f "$src"
      continue
    fi
    for spec in $CODECS; do
      codec="${spec%%:*}"; rest="${spec#*:}"
      ext="${rest%%:*}"; fmt="${rest#*:}"
      f="$OUT/s${rate}_${ch}ch.$ext"
      err="$(mktemp)"
      if "$FF" -v error -y -i "$src" -c:a "$codec" -sample_fmt "$fmt" "$f" 2>"$err" \
         && [ -s "$f" ]; then
        made=$((made + 1))
      else
        # Never leave a 0-byte file: the sweep would "pass" on an empty input.
        rm -f "$f"
        skipped=$((skipped + 1))
        echo "  SKIP $codec ${rate}Hz ${ch}ch: $(head -1 "$err" | cut -c1-90)"
      fi
      rm -f "$err"
    done
    rm -f "$src"
  done
done

echo "Generated $made file(s), skipped $skipped, into testdata/$OUT/ (gitignored)."
echo "Coverage:"
for ext in flac wv m4a; do
  n=$(ls "$OUT"/*."$ext" 2>/dev/null | wc -l)
  chs=$(ls "$OUT" 2>/dev/null | grep "\.$ext$" | sed -E 's/.*_([0-9]+)ch.*/\1/' | sort -un | tr '\n' ' ')
  echo "  $ext: $n file(s), channel counts: ${chs:-none}"
done
echo "Run: cargo test -p soul-audio-core --release --test seek_corpus -- --ignored --nocapture"
