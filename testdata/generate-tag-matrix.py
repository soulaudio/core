#!/usr/bin/env python3
"""Generate a **tag-writer matrix** with known expected values, plus a manifest.

    pip install mutagen          # or: nix-shell -p python3Packages.mutagen
    python3 testdata/generate-tag-matrix.py
    cargo test -p soul-audio-tags --features std --test tag_matrix -- --ignored --nocapture

# Why this exists

`soul-audio-tags/tests/differential.rs` checks our reader against `lofty` on the
committed fixtures, and they agree. Two limits:

  * it is the **committed fixture list** — a handful of files, each tagged once,
    by one writer. The same narrowness that hid #183 in the decoders for as long
    as the decoders had existed;
  * it is **parity**, not correctness. Agreeing with another parser is good
    evidence and not proof: both can be wrong the same way, and neither knows
    what the file was *supposed* to say.

This writes the tags itself, so the expected value is known by construction, and
sweeps the axes a tag parser actually branches on: ID3v2.2 vs 2.3 vs 2.4 (three
different frame-id widths and size encodings), all four ID3 text encodings
(Latin-1, UTF-16 with BOM, UTF-16BE, UTF-8), APEv2, Vorbis comments, MP4
`ilst`, RIFF INFO, and a file carrying *two* tag blocks that disagree so
precedence is pinned rather than incidental.

Content is deliberately awkward where the format allows it: non-ASCII (accents,
CJK, an emoji) catches an encoding path that silently mangles or truncates, which
a pure-ASCII fixture never will. Latin-1 frames get ASCII-only values, since
that is all Latin-1 can represent — asserting otherwise would test the writer,
not us.

Output: `testdata/tag-matrix-local/` plus `manifest.json`, a list of
`{file, title, artist, album, note}` where the three fields are what the file
*should* read back as. `null` means "this format/axis carries no such field".
"""

import json
import os
import shutil
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "tag-matrix-local")
FFMPEG = os.environ.get("FFMPEG_BIN", "ffmpeg")

try:
    from mutagen.id3 import ID3, TIT2, TPE1, TALB, Encoding
    from mutagen.apev2 import APEv2
    from mutagen.flac import FLAC
    from mutagen.mp4 import MP4
    from mutagen.oggvorbis import OggVorbis
except ImportError:
    sys.exit("needs mutagen: pip install mutagen (or nix-shell -p python3Packages.mutagen)")

# Values written. ASCII-only for Latin-1 (that is all it can hold); the wide set
# exercises multi-byte handling, including a character outside the BMP.
ASCII = ("Plain Title", "Plain Artist", "Plain Album")
WIDE = ("Título — 第三楽章 🎵", "Ärtist Ñame", "Ålbum 日本語")

# A fresh directory each run: a stale file from a previous matrix would be
# checked against a manifest that no longer describes it.
if os.path.isdir(OUT):
    shutil.rmtree(OUT)
os.makedirs(OUT)

manifest = []
skipped = []


def run(cmd):
    """Run a command, returning True on success. Output is suppressed; the
    caller reports the skip with its reason."""
    try:
        subprocess.run(
            cmd, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
        )
        return True
    except (subprocess.CalledProcessError, FileNotFoundError):
        return False


def note_skip(name, why):
    print(f"  SKIP {name} — {why}")
    skipped.append(name)


def add(name, title, artist, album, note):
    manifest.append(
        {"file": name, "title": title, "artist": artist, "album": album, "note": note}
    )


def src(kind, name):
    """A short tagless source file of the given container, or None."""
    path = os.path.join(OUT, name)
    sine = "sine=frequency=440:sample_rate=44100:duration=0.3"
    codec = {
        "mp3": ["-c:a", "libmp3lame", "-b:a", "64k"],
        "flac": ["-c:a", "flac"],
        "wv": ["-c:a", "wavpack", "-sample_fmt", "s16p"],
        "m4a": ["-c:a", "alac", "-sample_fmt", "s16p"],
        "ogg": ["-c:a", "libvorbis", "-q:a", "1"],
        "wav": ["-c:a", "pcm_s16le"],
    }[kind]
    # `-map_metadata -1` so the source carries no tags of its own: anything the
    # reader finds must be what this script wrote.
    ok = run(
        [FFMPEG, "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", sine]
        + codec
        + ["-map_metadata", "-1", "-y", path]
    )
    return path if ok else None


# ---------------------------------------------------------------- ID3v2 matrix
#
# Axes: version (2.2 / 2.3 / 2.4) × encoding (Latin-1 / UTF-16+BOM / UTF-16BE /
# UTF-8) × unsynchronisation. v2.2 uses three-character frame ids and is the one
# most often skipped by a hand-written parser; v2.4 uses syncsafe frame sizes,
# which is a different size decode from v2.3.
print("ID3v2:")
ENCODINGS = [
    ("latin1", Encoding.LATIN1, ASCII),
    ("utf16", Encoding.UTF16, WIDE),
    ("utf16be", Encoding.UTF16BE, WIDE),
    ("utf8", Encoding.UTF8, WIDE),
]
def write_id3v22(path, title, artist, album, enc_byte):
    """Prepend a hand-built **ID3v2.2** tag.

    mutagen refuses to *write* v2.2 (`Only 3 or 4 allowed for v2_version`), and
    v2.2 is the version a hand-written parser is most likely to get wrong: frame
    ids are three characters, not four, and the frame size is a plain 3-byte
    big-endian count rather than v2.3's 4-byte or v2.4's syncsafe one. Skipping
    it because the convenient writer cannot produce it would leave exactly the
    riskiest branch uncovered, so it is assembled here.

    `enc_byte` is 0 (Latin-1) or 1 (UTF-16 with BOM) — the only two encodings
    v2.2 defines.

    The result is read back with mutagen before being trusted (see the caller):
    a tag this script builds wrongly would otherwise look like a bug in *our*
    parser, which is the one thing a generator must never do.
    """

    def frame(fid, text):
        if enc_byte == 1:
            payload = b"\x01" + text.encode("utf-16")  # utf-16 adds the BOM
        else:
            payload = b"\x00" + text.encode("latin-1")
        return fid + len(payload).to_bytes(3, "big") + payload

    body = (
        frame(b"TT2", title) + frame(b"TP1", artist) + frame(b"TAL", album)
    )
    body += b"\x00" * 64  # padding, as real taggers leave
    size = len(body)
    # Syncsafe size: 7 bits per byte, high bit clear — same in every ID3v2
    # version, unlike the per-frame sizes.
    syncsafe = bytes(
        ((size >> 21) & 0x7F, (size >> 14) & 0x7F, (size >> 7) & 0x7F, size & 0x7F)
    )
    header = b"ID3" + bytes((2, 0)) + b"\x00" + syncsafe
    with open(path, "rb") as f:
        audio = f.read()
    with open(path, "wb") as f:
        f.write(header + body + audio)


print("ID3v2.2 (hand-built; mutagen cannot write it):")
for ename, enc_byte, (title, artist, album) in (
    ("latin1", 0, ASCII),
    ("utf16", 1, WIDE),
):
    name = f"id3-v22-{ename}.mp3"
    base = src("mp3", name)
    if not base:
        note_skip(name, "ffmpeg could not make an mp3 source")
        continue
    try:
        write_id3v22(base, title, artist, album, enc_byte)
        # Self-check with an independent reader before trusting the fixture.
        back = ID3(base)
        got = (str(back["TIT2"]), str(back["TPE1"]), str(back["TALB"]))
        if got != (title, artist, album):
            note_skip(name, f"self-check: mutagen read {got!r}, not {(title, artist, album)!r}")
            os.remove(base)
            continue
        add(name, title, artist, album, f"ID3v2.2 {ename}")
    except Exception as e:  # noqa: BLE001
        note_skip(name, f"hand-built v2.2: {type(e).__name__}: {e}")
        if os.path.exists(base):
            os.remove(base)

for ver, vtag in ((3, "v23"), (4, "v24")):
    for ename, enc, (title, artist, album) in ENCODINGS:
        # UTF-16BE and UTF-8 only exist from v2.4; writing them into an earlier
        # version would be the writer inventing a frame no real tagger emits.
        if ver < 4 and enc in (Encoding.UTF16BE, Encoding.UTF8):
            continue
        for name in (f"id3-{vtag}-{ename}.mp3",):
            base = src("mp3", name)
            if not base:
                note_skip(name, "ffmpeg could not make an mp3 source")
                continue
            try:
                tag = ID3()
                tag.add(TIT2(encoding=enc, text=[title]))
                tag.add(TPE1(encoding=enc, text=[artist]))
                tag.add(TALB(encoding=enc, text=[album]))
                tag.save(base, v2_version=ver, v1=0)
                add(name, title, artist, album, f"ID3v2.{ver} {ename}")
            except Exception as e:  # noqa: BLE001 - report, never abort the sweep
                note_skip(name, f"mutagen: {type(e).__name__}: {e}")

# Several tag blocks in one file: ID3v2.4 and ID3v1 disagree on purpose, so a
# reader that prefers the wrong one is caught rather than coincidentally right.
name = "id3-precedence-v2-over-v1.mp3"
base = src("mp3", name)
if base:
    try:
        tag = ID3()
        tag.add(TIT2(encoding=Encoding.UTF8, text=["From ID3v2"]))
        tag.add(TPE1(encoding=Encoding.UTF8, text=["V2 Artist"]))
        tag.add(TALB(encoding=Encoding.UTF8, text=["V2 Album"]))
        tag.save(base, v2_version=4, v1=2)  # v1=2: write ID3v1 too
        # Rewrite the trailing ID3v1 block with different text.
        with open(base, "r+b") as f:
            f.seek(-128, os.SEEK_END)
            if f.read(3) == b"TAG":
                f.seek(-125, os.SEEK_END)
                f.write(b"From ID3v1".ljust(30, b"\0"))
                f.write(b"V1 Artist".ljust(30, b"\0"))
                f.write(b"V1 Album".ljust(30, b"\0"))
        add(name, "From ID3v2", "V2 Artist", "V2 Album", "ID3v2 must win over ID3v1")
    except Exception as e:  # noqa: BLE001
        note_skip(name, f"mutagen: {e}")
else:
    note_skip(name, "no mp3 source")

# ------------------------------------------------------------- APEv2 (WavPack)
print("APEv2:")
for ename, (title, artist, album) in (("ascii", ASCII), ("wide", WIDE)):
    name = f"ape-{ename}.wv"
    base = src("wv", name)
    if not base:
        note_skip(name, "ffmpeg could not make a WavPack source")
        continue
    try:
        tag = APEv2()
        tag["Title"] = title
        tag["Artist"] = artist
        tag["Album"] = album
        tag.save(base)
        add(name, title, artist, album, f"APEv2 {ename}")
    except Exception as e:  # noqa: BLE001
        note_skip(name, f"mutagen: {e}")

# --------------------------------------------------- Vorbis comments + MP4 ilst
print("Vorbis comments / MP4:")
for kind, cls, ext in (("flac", FLAC, "flac"), ("ogg", OggVorbis, "ogg")):
    for ename, (title, artist, album) in (("ascii", ASCII), ("wide", WIDE)):
        name = f"vorbis-{kind}-{ename}.{ext}"
        base = src(kind, name)
        if not base:
            note_skip(name, f"ffmpeg could not make a {kind} source")
            continue
        try:
            tag = cls(base)
            tag["TITLE"] = title
            tag["ARTIST"] = artist
            tag["ALBUM"] = album
            tag.save()
            add(name, title, artist, album, f"Vorbis comment ({kind}) {ename}")
        except Exception as e:  # noqa: BLE001
            note_skip(name, f"mutagen: {e}")

for ename, (title, artist, album) in (("ascii", ASCII), ("wide", WIDE)):
    name = f"mp4-{ename}.m4a"
    base = src("m4a", name)
    if not base:
        note_skip(name, "ffmpeg could not make an ALAC source")
        continue
    try:
        tag = MP4(base)
        tag["\xa9nam"] = [title]
        tag["\xa9ART"] = [artist]
        tag["\xa9alb"] = [album]
        tag.save()
        add(name, title, artist, album, f"MP4 ilst {ename}")
    except Exception as e:  # noqa: BLE001
        note_skip(name, f"mutagen: {e}")

# ------------------------------------------------------------------ RIFF INFO
#
# Written by ffmpeg rather than mutagen, which has no WAV INFO writer. ASCII
# only: RIFF INFO has no encoding declaration, so non-ASCII is not portable and
# asserting it would pin ffmpeg's choice rather than a format rule.
print("RIFF INFO:")
name = "riff-info-ascii.wav"
path = os.path.join(OUT, name)
plain = src("wav", "_riff-src.wav")
if plain and run(
    [
        FFMPEG, "-hide_banner", "-loglevel", "error", "-i", plain,
        "-metadata", f"title={ASCII[0]}",
        "-metadata", f"artist={ASCII[1]}",
        "-metadata", f"album={ASCII[2]}",
        "-c:a", "copy", "-y", path,
    ]
):
    add(name, ASCII[0], ASCII[1], ASCII[2], "RIFF INFO (ffmpeg-written)")
else:
    note_skip(name, "ffmpeg could not write RIFF INFO")
if plain and os.path.exists(plain):
    os.remove(plain)

# -------------------------------------------------------------- tagless controls
#
# `-map_metadata -1` leaves these with no tag block at all, and the manifest
# records all three fields as absent. Without them the "does not invent fields"
# check has nothing to check: every other entry here has values, so a reader
# that fabricated a title would still pass. They also pin the *container* parse
# — reaching the end of a file with no tags must be `None`, not an error that
# gets normalised to `None` by accident.
print("tagless controls:")
for kind, ext in (("mp3", "mp3"), ("flac", "flac"), ("wv", "wv"), ("m4a", "m4a"), ("ogg", "ogg"), ("wav", "wav")):
    name = f"untagged-{kind}.{ext}"
    if src(kind, name):
        add(name, None, None, None, f"untagged {kind}")
    else:
        note_skip(name, f"ffmpeg could not make a tagless {kind}")

# ------------------------------------------------------------------- manifest
with open(os.path.join(OUT, "manifest.json"), "w", encoding="utf-8") as f:
    json.dump(manifest, f, ensure_ascii=False, indent=1)

print()
print(f"tag matrix: {len(manifest)} file(s) in {OUT}, {len(skipped)} skipped")
by_kind = {}
for e in manifest:
    by_kind[e["note"].split()[0]] = by_kind.get(e["note"].split()[0], 0) + 1
for k, v in sorted(by_kind.items()):
    print(f"  {k:<8} {v}")
if not manifest:
    sys.exit("nothing was generated — every write failed")
print()
print("Now check our reader against what was written:")
print("  SOUL_TAG_MATRIX=testdata/tag-matrix-local \\")
print("    cargo test -p soul-audio-tags --features std --test tag_matrix \\")
print("      -- --ignored --nocapture")
