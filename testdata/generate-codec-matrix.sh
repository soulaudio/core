#!/usr/bin/env bash
# Generate a **lossless encoder-option matrix** for the reference-differential
# sweep, then point that sweep at it:
#
#   bash testdata/generate-codec-matrix.sh
#   FLAC_BIN=… WVUNPACK_BIN=… FFMPEG_BIN=… FFPROBE_BIN=… \
#     CONFORMANCE_CORPUS_DIR=testdata/codec-matrix-local \
#     cargo test -p soul-audio-core --release --test reference_differential \
#       -- --ignored --nocapture corpus_conforms
#
# # Why this exists
#
# `reference_differential` checks the **committed fixtures** against each
# format's reference decoder, and they all pass bit-exact. That is a narrow
# slice of what an encoder can legally emit: one or two option settings per
# format, chosen years ago. Decoder bugs live in the paths those settings never
# reach.
#
# #183 is the evidence. A WavPack file with `FLAG_FALSE_STEREO` — which the
# reference encoder sets whenever a stereo stream's two channels are identical,
# i.e. ordinary mono-in-stereo material — decoded to **wrong samples from
# sample 0**, and had done since the decoder was written. No committed fixture
# had that flag, so nothing said so. The fixture that found it came from one
# unusual-but-legal encoder invocation (`wavpack --blocksize=40000` on identical
# channels), and the bug it exposed was not about block size at all.
#
# So this script sweeps the *option space* rather than the file list: bit
# depths, channel counts, joint-stereo on/off, decorrelation effort, block-size
# extremes, non-subset FLAC, pre-quantised sources that set the resolution-shift
# flag. Each axis is chosen because it changes which branch the decoder takes.
#
# # Rules learned the hard way (see `generate-seek-corpus.sh`)
#
#   * **Per-codec sample formats.** ffmpeg's `wavpack`/`alac` encoders accept
#     only *planar* formats; passing `-sample_fmt s16` makes every stereo encode
#     fail silently and leaves a mono-only corpus that looks complete.
#   * **Every skip is announced.** A dropped encode must never be mistakable for
#     a passing one; the counts at the end are the honest coverage figure.
#   * **`wavpack` writes only to `-o`** and prompts on an existing file, so each
#     target is removed first rather than relying on a `-y` next to a positional
#     path (which it reads as a second input).
set -uo pipefail
cd "$(dirname "$0")"

FF="${FFMPEG_BIN:-ffmpeg}"
WAVPACK="${WAVPACK_BIN:-wavpack}"
FLAC="${FLAC_BIN:-flac}"
OUT="codec-matrix-local"
SRC="$OUT/.src"
DUR="${MATRIX_DURATION:-0.5}"

for bin in "$FF" "$WAVPACK" "$FLAC"; do
    command -v "$bin" >/dev/null 2>&1 || {
        echo "MISSING: $bin not on PATH (set FFMPEG_BIN / WAVPACK_BIN / FLAC_BIN)" >&2
        exit 1
    }
done

rm -rf "$OUT"
mkdir -p "$SRC"

made=0
skipped=0
note_skip() {
    echo "  SKIP $1 — $2"
    skipped=$((skipped + 1))
}
note_made() { made=$((made + 1)); }

# ---- source material ------------------------------------------------------
#
# Sine plus noise: the noise gives every sample a distinctive low-order bit, so
# a decode that is subtly wrong cannot hide inside a smooth waveform, and the
# residuals are large enough to exercise the entropy coder's long-run paths.
src_wav() { # rate channels bits name  -> path
    local rate=$1 ch=$2 bits=$3 name=$4
    local out="$SRC/$name.wav" codec
    # 8-bit PCM has no byte order, so its codec name carries no `le` suffix —
    # `pcm_u8le` does not exist and ffmpeg rejects it.
    case "$bits" in
    8) codec=pcm_u8 ;;
    16) codec=pcm_s16le ;;
    24) codec=pcm_s24le ;;
    32) codec=pcm_s32le ;;
    *) return 1 ;;
    esac
    local layout
    case "$ch" in
    1) layout=mono ;;
    2) layout=stereo ;;
    6) layout=5.1 ;;
    *) return 1 ;;
    esac
    [ -f "$out" ] && {
        echo "$out"
        return 0
    }
    if "$FF" -hide_banner -loglevel error -f lavfi \
        -i "sine=frequency=997:sample_rate=$rate:duration=$DUR" -f lavfi \
        -i "anoisesrc=sample_rate=$rate:duration=$DUR:amplitude=0.05:seed=7" \
        -filter_complex "[0][1]amix=inputs=2:weights=1 0.3,aformat=channel_layouts=$layout" \
        -c:a "$codec" -y "$out" 2>/dev/null; then
        echo "$out"
    else
        return 1
    fi
}

# A stereo source whose channels are **identical**: this is what makes the
# reference encoder choose FALSE_STEREO, the flag behind #183.
src_false_stereo() { # rate bits -> path
    local rate=$1 bits=$2
    # Separate statements on purpose: `local` expands all of its arguments
    # before performing any assignment, so a later word cannot reference an
    # earlier one in the same `local`.
    local out="$SRC/fs-${rate}-${bits}.wav" codec
    case "$bits" in
    16) codec=pcm_s16le ;;
    24) codec=pcm_s24le ;;
    *) return 1 ;;
    esac
    [ -f "$out" ] && {
        echo "$out"
        return 0
    }
    if "$FF" -hide_banner -loglevel error -f lavfi \
        -i "sine=frequency=997:sample_rate=$rate:duration=$DUR" -f lavfi \
        -i "anoisesrc=sample_rate=$rate:duration=$DUR:amplitude=0.05:seed=11" \
        -filter_complex "[0][1]amix=inputs=2:weights=1 0.3,aformat=channel_layouts=mono,pan=stereo|c0=c0|c1=c0" \
        -c:a "$codec" -y "$out" 2>/dev/null; then
        echo "$out"
    else
        return 1
    fi
}

# ---- WavPack --------------------------------------------------------------
#
# Axes: bit depth (8/16/24/32-int), channel count incl. the FALSE_STEREO case,
# joint stereo on/off (`-j0` forces independent channels — a decoder branch),
# decorrelation effort (`-f`/default/`-h`/`-hh`/`-x6` pick different term sets
# and counts, including the odd counts that exposed the ODD_SIZE pad byte),
# block-size extremes, and `--pre-quantize` which sets the resolution-shift
# flag.
echo "WavPack:"
wv_one() { # name src args...
    local name=$1 src=$2
    shift 2
    local out="$OUT/wv-$name.wv"
    rm -f "$out"
    if "$WAVPACK" -q "$@" -o "$out" "$src" 2>/dev/null && [ -s "$out" ]; then
        note_made
    else
        note_skip "wv-$name" "wavpack rejected: $*"
    fi
}

for bits in 8 16 24 32; do
    if s=$(src_wav 48000 2 "$bits" "st-48-$bits"); then
        wv_one "d${bits}-stereo" "$s"
        wv_one "d${bits}-nojoint" "$s" -j0
    else
        note_skip "wv-d${bits}-*" "no ${bits}-bit stereo source (ffmpeg)"
    fi
done

for ch in 1 6; do
    if s=$(src_wav 48000 "$ch" 16 "c${ch}-48-16"); then
        wv_one "ch${ch}" "$s"
    else
        note_skip "wv-ch${ch}" "no ${ch}-channel source (ffmpeg)"
    fi
done

for bits in 16 24; do
    if s=$(src_false_stereo 48000 "$bits"); then
        # The #183 shape, at several block sizes: default, the large block that
        # also crosses the staging split (#170), and the minimum.
        wv_one "falsestereo-d${bits}" "$s"
        wv_one "falsestereo-d${bits}-big" "$s" --blocksize=40000
        wv_one "falsestereo-d${bits}-small" "$s" --blocksize=128
    else
        note_skip "wv-falsestereo-d${bits}" "no identical-channel source"
    fi
done

if s=$(src_wav 48000 2 16 "st-48-16"); then
    for eff in -f -h -hh -x1 -x4 -x6; do
        wv_one "eff${eff#-}" "$s" "$eff"
    done
    for bs in 128 2048 40000 131072; do
        wv_one "bs$bs" "$s" "--blocksize=$bs"
    done
fi

# Resolution shift: a 24-bit container carrying fewer significant bits makes the
# encoder set FLAG_SHIFT, which the decoder must undo.
if s=$(src_wav 48000 2 24 "st-48-24"); then
    for q in 16 20; do
        wv_one "prequant$q" "$s" "--pre-quantize=$q"
    done
fi

# High rates, where blocks scale past the old fixed staging cap (#170).
for rate in 96000 192000; do
    for ch in 1 2; do
        if s=$(src_wav "$rate" "$ch" 24 "hr-$rate-$ch"); then
            wv_one "hr${rate}-c${ch}" "$s"
        else
            note_skip "wv-hr${rate}-c${ch}" "no ${rate}Hz ${ch}ch source"
        fi
    done
done

# ---- FLAC -----------------------------------------------------------------
#
# Axes: compression preset (different LPC orders and partition depths),
# exhaustive search, bit depth, channel count, and **non-subset** streams
# (`--lax` with a 16384 block or LPC order 32) which a player must still decode.
echo "FLAC:"
flac_one() { # name src args...
    local name=$1 src=$2
    shift 2
    local out="$OUT/flac-$name.flac"
    rm -f "$out"
    if "$FLAC" -s -f "$@" -o "$out" "$src" 2>/dev/null && [ -s "$out" ]; then
        note_made
    else
        note_skip "flac-$name" "flac rejected: $*"
    fi
}

if s=$(src_wav 48000 2 16 "st-48-16"); then
    for lvl in 0 2 5 8; do
        flac_one "l$lvl" "$s" "-$lvl"
    done
    flac_one "exhaustive" "$s" -8 -e -p
    flac_one "lax-bs16384" "$s" --lax --blocksize=16384
    flac_one "lax-lpc32" "$s" --lax -l 32
    flac_one "bs1152" "$s" --blocksize=1152
fi

for bits in 8 16 24; do
    if s=$(src_wav 48000 2 "$bits" "st-48-$bits"); then
        flac_one "d$bits" "$s"
    else
        note_skip "flac-d$bits" "no ${bits}-bit source"
    fi
done

for ch in 1 6; do
    if s=$(src_wav 48000 "$ch" 16 "c${ch}-48-16"); then
        flac_one "ch$ch" "$s"
    else
        note_skip "flac-ch$ch" "no ${ch}-channel source"
    fi
done

for rate in 96000 192000; do
    if s=$(src_wav "$rate" 2 24 "hr-$rate-2"); then
        flac_one "hr$rate" "$s"
    else
        note_skip "flac-hr$rate" "no ${rate}Hz source"
    fi
done

# ---- ALAC (via ffmpeg; the encoder has no option axes to speak of) --------
echo "ALAC:"
alac_one() { # name src sample_fmt
    local name=$1 src=$2 fmt=$3
    # ALAC needs a *planar* sample format; s16p for ≤16-bit, s32p for 24-bit.
    local out="$OUT/alac-$name.m4a"
    if "$FF" -hide_banner -loglevel error -i "$src" -c:a alac -sample_fmt "$fmt" -y "$out" 2>/dev/null &&
        [ -s "$out" ]; then
        note_made
    else
        note_skip "alac-$name" "ffmpeg alac rejected (sample_fmt $fmt)"
    fi
}

for spec in "16 s16p" "24 s32p"; do
    read -r bits fmt <<<"$spec"
    if s=$(src_wav 48000 2 "$bits" "st-48-$bits"); then
        alac_one "d$bits" "$s" "$fmt"
    else
        note_skip "alac-d$bits" "no ${bits}-bit source"
    fi
done
for ch in 1 6; do
    if s=$(src_wav 48000 "$ch" 16 "c${ch}-48-16"); then
        alac_one "ch$ch" "$s" s16p
    else
        note_skip "alac-ch$ch" "no ${ch}-channel source"
    fi
done
for rate in 96000 192000; do
    if s=$(src_wav "$rate" 2 24 "hr-$rate-2"); then
        alac_one "hr$rate" "$s" s32p
    else
        note_skip "alac-hr$rate" "no ${rate}Hz source"
    fi
done

# ---- multichannel lossy (Vorbis / Opus) -----------------------------------
#
# Vorbis and Opus order multichannel streams by **mapping family 1** — centre
# *second* (`L C R Ls Rs LFE`), not WAVEFORMATEXTENSIBLE's `L R C LFE Ls Rs`.
# Both decoders declare that order, nothing had ever checked the declaration
# against a reference above two channels, and the differential suites compare
# raw interleaved PCM — so the check needs real per-channel content or it proves
# nothing.
#
# **The content matters more than the encode here.** The first version of this
# built its source with `amix` + `aformat=channel_layouts=5.1`, which puts *all*
# the energy in one channel and leaves the other five at exactly zero. Five
# silent reference channels make any nonzero sample in ours pure error, so the
# SNR collapsed to 0 dB on a perfectly good decode, and a wrong permutation
# would have scored the same as the right one. A distinct tone per channel is
# what makes the comparison able to tell them apart — `join` builds that; `amix`
# cannot.
echo "multichannel lossy:"
mc_source() { # layout name -> path
    local layout=$1 name=$2
    local out="$SRC/$name.wav"
    [ -f "$out" ] && {
        echo "$out"
        return 0
    }
    local -a args=()
    local -a labels=()
    local n=0 f
    # One distinct frequency per channel; the 90 Hz slot lands on the LFE in 5.1.
    for f in 300 700 1100 90 1900 2600; do
        args+=(-f lavfi -i "sine=frequency=$f:sample_rate=48000:duration=$DUR")
        labels+=("[$n]")
        n=$((n + 1))
        [ "$layout" = quad ] && [ "$n" -eq 4 ] && break
    done
    if "$FF" -hide_banner -loglevel error "${args[@]}" \
        -filter_complex "${labels[*]}join=inputs=$n:channel_layout=$layout[a]" \
        -map "[a]" -c:a pcm_s16le -y "$out" 2>/dev/null; then
        echo "$out"
    else
        return 1
    fi
}

for layout in 5.1 quad; do
    tag=${layout/./}
    if s=$(mc_source "$layout" "mc-$tag"); then
        out="$OUT/vorbis-mc$tag.ogg"
        if "$FF" -hide_banner -loglevel error -i "$s" -c:a libvorbis -q:a 6 -y "$out" 2>/dev/null; then
            note_made
        else
            note_skip "vorbis-mc$tag" "ffmpeg libvorbis rejected $layout"
        fi
        out="$OUT/opus-mc$tag.opus"
        if "$FF" -hide_banner -loglevel error -i "$s" -c:a libopus -b:a 256k -y "$out" 2>/dev/null; then
            note_made
        else
            note_skip "opus-mc$tag" "ffmpeg libopus rejected $layout"
        fi
    else
        note_skip "mc-$tag" "ffmpeg could not build a per-channel-distinct $layout source"
    fi
done

# ---- coverage -------------------------------------------------------------
echo
echo "matrix: $made file(s) in $OUT, $skipped skipped"
printf '  %-8s %s\n' \
    "wv" "$(find "$OUT" -maxdepth 1 -name 'wv-*.wv' | wc -l)" \
    "flac" "$(find "$OUT" -maxdepth 1 -name 'flac-*.flac' | wc -l)" \
    "alac" "$(find "$OUT" -maxdepth 1 -name 'alac-*.m4a' | wc -l)" \
    "vorbis" "$(find "$OUT" -maxdepth 1 -name 'vorbis-*.ogg' | wc -l)" \
    "opus" "$(find "$OUT" -maxdepth 1 -name 'opus-*.opus' | wc -l)"
[ "$made" -gt 0 ] || {
    echo "nothing was generated — every encode failed" >&2
    exit 1
}
echo
echo "Now run the differential sweep against it:"
echo "  CONFORMANCE_CORPUS_DIR=testdata/$OUT \\"
echo "    FLAC_BIN=\$FLAC_BIN WVUNPACK_BIN=\$WVUNPACK_BIN FFMPEG_BIN=\$FFMPEG_BIN \\"
echo "    cargo test -p soul-audio-core --release --test reference_differential \\"
echo "      -- --ignored --nocapture corpus_conforms"
