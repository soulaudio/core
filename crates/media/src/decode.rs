//! Decode arbitrary cover/side-image bytes to raw RGBA, plus the downscale that
//! clamps a decoded image to a tier's pixel budget. Direct PORT of the app's
//! `app/src/media/decode.rs` (see `git -C D:/dev/soulaudio/ng-mainmerge show
//! origin/main:app/src/media/decode.rs`).
//!
//! Adaptations from the app source:
//! - `soul_player_host::ImageFormat` -> `soul_audio_catalog::ImageFormat`. The
//!   brief named the type's definition site as `soul_audio_catalog::side::ImageFormat`,
//!   but `side` is a private module in that crate (`mod side;`, not `pub mod side;`)
//!   — only the type itself is re-exported at the crate root (`pub use
//!   side::{ImageFormat, ...}`). The brief's own parenthetical names this re-export
//!   as equivalent, so that's the path actually used here; `side::ImageFormat` does
//!   not compile from outside the crate.
//! - JXL decodes via the `jxl` crate (0.8), SEQUENTIAL ONLY. Ported from the app's
//!   `decode_jxl_inner(bytes, false)` body. DEFERRED (per the task brief's "JXL /
//!   deps decision", out of scope for this task): `decode_jxl_rgba_parallel`, the
//!   rayon-backed `JxlParallelRunner` (`RayonRunner`), and the dedicated capped
//!   rayon decode pool — all post-plan perf optimizations. `jxl::api::JxlDecoder::process`
//!   already defaults to its own internal `SequentialRunner` when the parallel-runner
//!   argument is `None`, so the sequential path needs no `JxlParallelRunner` import at
//!   all; we just always pass `None`.
//! - The `jpeg-decoder`-backed `decode_jpeg_scaled` reduced-resolution JPEG path (the app's
//!   "Win 3") is now WIRED into `decode_any_rgba`: a small cover tier whose JPEG source is at
//!   least twice the target longest side decodes at the nearest 1/N DCT scale instead of a full
//!   decode then resize (2-3x faster, far less peak memory). `jpeg-decoder` is a direct dep for
//!   it; the `image` crate's `zune-jpeg` backend exposes no scaled-decode API. No `rayon` dep.
//!
//! `store.rs` (Task 15) consumes `decode_any_rgba`/`downscale_rgba`/`Produced` via its decode
//! worker pool / `MediaStore` facade. Still ported ahead of their consumer, each reachable only
//! from `#[cfg(test)]` and so carrying its own `#[allow(dead_code)]` rather than a module-wide
//! allow: the pre-decode gate (`Decode`/`decode_kind`/`dims_over_budget`/`is_decodable`, meant
//! for a future fetch-skip decision upstream of this module) and `Encoded`'s `px`/`scale`
//! fields (stamped from the request's `DisplaySize` for a future cache key, per `request.rs`'s
//! `CacheKey`).

use std::path::Path;

use soul_audio_catalog::ImageFormat;

use crate::request::Image;

pub(crate) const MAX_PIXELS: u64 = 100_000_000;
pub(crate) const MAX_DECODE_BYTES: u64 = 64 * 1024 * 1024;

pub(crate) enum Produced {
    Encoded {
        bytes: Vec<u8>,
        mime: String,
        #[allow(dead_code)] // stamped from the request's DisplaySize for a future cache key
        px: f32,
        #[allow(dead_code)] // stamped from the request's DisplaySize for a future cache key
        scale: f32,
    },
    Rgba {
        w: u32,
        h: u32,
        rgba: Vec<u8>,
    },
    Failed,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decode {
    ImageCrate,
    Jxl,
    Broken,
}

/// Which decoder a known catalog format routes to. Built-in raster formats ride the `image`
/// crate; JPEG XL needs the `jxl` crate; AVIF/HEIC and unknown formats have no in-tree decoder, so
/// they resolve to the broken-image placeholder (never a crash).
#[allow(dead_code)]
pub(crate) fn decode_kind(format: Option<ImageFormat>) -> Decode {
    match format {
        Some(ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::Webp)
        | Some(ImageFormat::Gif | ImageFormat::Bmp | ImageFormat::Tiff) => Decode::ImageCrate,
        Some(ImageFormat::Jxl) => Decode::Jxl,
        Some(ImageFormat::Avif | ImageFormat::Heic) | None => Decode::Broken,
    }
}

pub(crate) fn exceeds_pixel_budget(w: u64, h: u64) -> bool {
    w.saturating_mul(h) > MAX_PIXELS
}

/// Whether KNOWN index dimensions are over the pixel budget. `None` (unknown dims, e.g. a
/// format the indexer could not measure) cannot be pre-judged, so it is not over budget here;
/// the decoder's own gate backstops it.
#[allow(dead_code)]
pub(crate) fn dims_over_budget(dims: Option<(u16, u16)>) -> bool {
    matches!(dims, Some((w, h)) if exceeds_pixel_budget(u64::from(w), u64::from(h)))
}

/// Whether a side image is worth fetching + decoding at all: a supported format AND not a
/// known decompression bomb. An un-decodable item goes straight to the broken placeholder,
/// never fetched.
#[allow(dead_code)]
pub(crate) fn is_decodable(format: Option<ImageFormat>, dims: Option<(u16, u16)>) -> bool {
    decode_kind(format) != Decode::Broken && !dims_over_budget(dims)
}

/// Decode arbitrary cover/custom bytes to RGBA at `max_px`, auto-detecting the format from
/// content (png/jpeg/webp/gif/tiff/bmp via the `image` crate; jxl via the `jxl` crate). Returns
/// the downscaled RGBA, never upscaling.
pub(crate) fn decode_any_rgba(bytes: &[u8], mime: &str, max_px: u32) -> Produced {
    if bytes.len() as u64 > MAX_DECODE_BYTES {
        return Produced::Failed;
    }
    let is_jxl = mime.eq_ignore_ascii_case("image/jxl")
        || bytes.starts_with(&[0xFF, 0x0A])
        || bytes.starts_with(&[0x00, 0x00, 0x00, 0x0C, 0x4A, 0x58, 0x4C, 0x20]);
    if is_jxl {
        return match decode_jxl_rgba(bytes) {
            Ok((w, h, rgba)) => {
                let (w, h, rgba) = downscale_rgba(w, h, rgba, max_px);
                Produced::Rgba { w, h, rgba }
            }
            Err(_) => Produced::Failed,
        };
    }
    // Peek the DECLARED dimensions: reject a decompression bomb BEFORE a full decode allocates
    // `w*h*4` bytes (an allocation abort is uncatchable), mirroring the jxl path's pre-render gate,
    // AND decide whether the scaled JPEG fast path is worth taking. An unreadable header leaves
    // `dims` `None` and falls through to `load_from_memory`, which returns `Failed` for it.
    let dims = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.into_dimensions().ok());
    if let Some((w, h)) = dims
        && exceeds_pixel_budget(u64::from(w), u64::from(h))
    {
        return Produced::Failed;
    }
    // Scaled JPEG fast path: when the source is at least twice the target longest side, decode at
    // the nearest DCT scale (1/2, 1/4, 1/8) that still covers the tier instead of a full decode then
    // resize -- a fraction of the work AND of peak memory (a 3000px cover to a 128px thumb decodes
    // ~375px, ~64x fewer pixels). Gated to `>= 2x` so a near-full target never regresses, and a
    // non-RGB/grayscale JPEG (CMYK, 16-bit) or any decoder error falls through to the full decoder.
    let is_jpeg = mime.eq_ignore_ascii_case("image/jpeg") || bytes.starts_with(&[0xFF, 0xD8, 0xFF]);
    if is_jpeg
        && max_px > 0
        && let Some((w, h)) = dims
        && w.max(h) >= max_px.saturating_mul(2)
        && let Some(produced) = decode_jpeg_scaled(bytes, max_px)
    {
        return produced;
    }
    match image::load_from_memory(bytes) {
        Ok(img) => {
            let rgba = img.to_rgba8();
            let (w, h) = (rgba.width(), rgba.height());
            if exceeds_pixel_budget(u64::from(w), u64::from(h)) {
                return Produced::Failed;
            }
            let (w, h, rgba) = downscale_rgba(w, h, rgba.into_raw(), max_px);
            Produced::Rgba { w, h, rgba }
        }
        Err(_) => Produced::Failed,
    }
}

/// Decode a JPEG at a reduced DCT scale (1/2, 1/4, 1/8) chosen so the output still covers `max_px`
/// on its longest side, then clamp to `max_px`. The small-tier fast path for [`decode_any_rgba`]: a
/// thumb is a fraction of a full decode's work and peak memory. `None` (caller falls back to the
/// full `image` decoder) for a pixel format this does not map (CMYK / 16-bit grayscale) or any
/// decode error, so colour handling for exotic JPEGs stays with the battle-tested path.
fn decode_jpeg_scaled(bytes: &[u8], max_px: u32) -> Option<Produced> {
    let mut dec = jpeg_decoder::Decoder::new(std::io::Cursor::new(bytes));
    // Round up to the nearest 1/N scan scale that still covers the tier on both axes; the final
    // `downscale_rgba` trims the remainder to the exact tier.
    let req = max_px.min(u32::from(u16::MAX)) as u16;
    dec.scale(req, req).ok()?;
    let pixels = dec.decode().ok()?;
    let info = dec.info()?;
    let (w, h) = (u32::from(info.width), u32::from(info.height));
    let rgba = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => {
            let mut out = Vec::with_capacity(pixels.len() / 3 * 4);
            for px in pixels.chunks_exact(3) {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        }
        jpeg_decoder::PixelFormat::L8 => {
            let mut out = Vec::with_capacity(pixels.len() * 4);
            for &g in &pixels {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        // CMYK32 / L16: uncommon for cover art; let the full `image` decoder own the colour maths.
        _ => return None,
    };
    let (w, h, rgba) = downscale_rgba(w, h, rgba, max_px);
    Some(Produced::Rgba { w, h, rgba })
}

/// Decode one JPEG XL keyframe to 8-bit straight-alpha sRGB RGBA, SEQUENTIAL ONLY (see the
/// module-level "JXL / deps decision" note above). Driven through the lower-level
/// `jxl::api::JxlDecoder`; the output pixel format is forced to 8-bit (the library down-converts
/// 16-bit/float sources) at the source's native color type, then expanded to RGBA here to
/// preserve the exact 1/2/3/4-channel -> RGBA contract.
pub(crate) fn decode_jxl_rgba(bytes: &[u8]) -> anyhow::Result<(u32, u32, Vec<u8>)> {
    use jxl::api::{
        Event, ExtraChannel, JxlColorType, JxlDataFormat, JxlDecoder, JxlDecoderOptions,
        JxlOutputBuffer, JxlPixelFormat,
    };
    if bytes.len() as u64 > MAX_DECODE_BYTES {
        anyhow::bail!("jxl input of {} bytes exceeds the decode cap", bytes.len());
    }
    let mut decoder = JxlDecoder::new(JxlDecoderOptions::default());
    let mut input: &[u8] = bytes;

    // Parse up to the image header. With the whole file in hand this reaches BasicInfo in one
    // step (truncated/garbage input returns Err here, never panics).
    if decoder
        .process(&mut input, None, None)
        .map_err(|e| anyhow::anyhow!("jxl read: {e}"))?
        != Event::BasicInfo
    {
        anyhow::bail!("jxl: no basic info (truncated or not a jxl)");
    }

    // Gate on the DECLARED dimensions BEFORE allocating the output buffer: an allocation abort is
    // uncatchable, so a decompression bomb must be refused here.
    let info = decoder
        .basic_info()
        .ok_or_else(|| anyhow::anyhow!("jxl: basic info missing after BasicInfo event"))?;
    let (dw, dh) = info.size;
    let (dw64, dh64) = (dw as u64, dh as u64);
    if dw == 0 || dh == 0 || exceeds_pixel_budget(dw64, dh64) {
        anyhow::bail!("jxl dimensions {dw}x{dh} exceed the decode budget");
    }
    let num_extra = info.extra_channels.len();
    let has_alpha = info
        .extra_channels
        .iter()
        .any(|c| c.ec_type == ExtraChannel::Alpha);
    // The source's natural color type (the default pixel format is Grayscale or Rgb, never alpha).
    let grayscale = decoder
        .current_pixel_format()
        .map(|pf| pf.color_type.is_grayscale())
        .unwrap_or(false);

    // Force 8-bit output at the native color type; `channels` is 1/2/3/4 (gray/gray+a/rgb/rgba).
    // The library down-converts 16-bit/float sources to 8-bit, matching the old f32->u8 clamp.
    let color_type = match (grayscale, has_alpha) {
        (true, false) => JxlColorType::Grayscale,
        (true, true) => JxlColorType::GrayscaleAlpha,
        (false, false) => JxlColorType::Rgb,
        (false, true) => JxlColorType::Rgba,
    };
    let channels = color_type.samples_per_pixel();
    decoder
        .set_pixel_format(JxlPixelFormat {
            color_type,
            color_data_format: Some(JxlDataFormat::U8 { bit_depth: 8 }),
            extra_channel_format: vec![None; num_extra],
        })
        .map_err(|e| anyhow::anyhow!("jxl pixel format: {e}"))?;

    let (w, h) = (dw as u32, dh as u32);
    let bytes_per_row = dw * channels;
    let mut buf = vec![0u8; dw * dh * channels];
    {
        let mut output = JxlOutputBuffer::new(&mut buf, dh, bytes_per_row);
        loop {
            // Sequential only: `process` defaults to its own internal `SequentialRunner`
            // when handed `None` here (see the module-level deferral note).
            let ev = decoder
                .process(&mut input, Some(std::slice::from_mut(&mut output)), None)
                .map_err(|e| anyhow::anyhow!("jxl render: {e}"))?;
            match ev {
                Event::FrameHeader => {}
                Event::FrameComplete { .. } | Event::Complete => break,
                Event::NeedMoreInput { .. } => {
                    anyhow::bail!("jxl: truncated before the first frame completed")
                }
                Event::BasicInfo => {}
            }
        }
    }

    // Expand the interleaved native-channel pixels to straight-alpha RGBA8 (1/2/3/4 -> RGBA).
    Ok((w, h, expand_channels_to_rgba(&buf, channels)))
}

/// Expand interleaved 8-bit pixels of `channels` samples each (1=gray, 2=gray+alpha, 3=rgb,
/// 4=rgba) to straight-alpha RGBA8. A 1-channel gray replicates to RGB with opaque alpha,
/// 2-channel carries alpha, 3-channel gets opaque alpha, 4-channel passes through.
fn expand_channels_to_rgba(buf: &[u8], channels: usize) -> Vec<u8> {
    let px_count = buf.len() / channels.max(1);
    let mut out = Vec::with_capacity(px_count * 4);
    for px in buf.chunks_exact(channels) {
        match channels {
            1 => out.extend_from_slice(&[px[0], px[0], px[0], 255]),
            2 => out.extend_from_slice(&[px[0], px[0], px[0], px[1]]),
            3 => out.extend_from_slice(&[px[0], px[1], px[2], 255]),
            _ => out.extend_from_slice(&[px[0], px[1], px[2], px[3]]),
        }
    }
    out
}

/// Downscale RGBA so the longest side <= `max_px` (in-tree `image`). Never upscales.
pub(crate) fn downscale_rgba(w: u32, h: u32, rgba: Vec<u8>, max_px: u32) -> (u32, u32, Vec<u8>) {
    let longest = w.max(h);
    if longest <= max_px || longest == 0 {
        return (w, h, rgba);
    }
    let Some(img) = image::RgbaImage::from_raw(w, h, rgba) else {
        // The buffer length disagreed with `w*h*4`: return a consistently EMPTY
        // image (`0, 0`) rather than nonzero dims with no pixels, which a
        // consumer trusting `rgba.len() == w*h*4` (a GPU upload, pixel indexing)
        // would read out of bounds. Unreachable from the current callers (each
        // passes a `w*h*4` buffer); a defensive invariant, not a live path.
        return (0, 0, Vec::new());
    };
    let scale = max_px as f32 / longest as f32;
    let (nw, nh) = (
        (w as f32 * scale).round().max(1.0) as u32,
        (h as f32 * scale).round().max(1.0) as u32,
    );
    let small = image::imageops::thumbnail(&img, nw, nh);
    (nw, nh, small.into_raw())
}

/// Decode a just-picked LOCAL image file to raw RGBA for the crop preview:
/// synchronous, uncached, off the request/pool path. Reads the file (capped at
/// [`MAX_DECODE_BYTES`]) and routes it through the sealed [`decode_any_rgba`]
/// (which auto-detects the format and downscales to `max_px`, never upscaling).
/// `None` on a missing/oversize file or undecodable bytes. Keeps ALL image
/// decode inside this crate so `sealed_media` stays green — the app has no
/// decoder of its own.
pub fn decode_local_image(path: &Path, max_px: u32) -> Option<Image> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_DECODE_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    match decode_any_rgba(&bytes, "", max_px) {
        Produced::Rgba { w, h, rgba } => Some(Image { w, h, rgba }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downscale_rgba_returns_an_empty_image_on_a_buffer_mismatch() {
        // A buffer whose length disagrees with w*h*4 must yield a CONSISTENTLY
        // empty image (0, 0, []), never nonzero dims with no pixels.
        let (w, h, rgba) = downscale_rgba(10, 10, vec![1, 2, 3, 4], 4);
        assert_eq!((w, h), (0, 0));
        assert!(rgba.is_empty());
    }

    #[test]
    fn decode_any_rgba_decodes_a_tiny_png() {
        let mut img = image::RgbaImage::new(3, 2);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgba([(x * 50) as u8, (y * 50) as u8, 10, 255]);
        }
        let mut buf = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut buf, image::ImageFormat::Png)
            .unwrap();
        match decode_any_rgba(&buf.into_inner(), "image/png", 4096) {
            Produced::Rgba { w, h, rgba } => {
                assert_eq!((w, h), (3, 2));
                assert_eq!(rgba.len(), (w * h * 4) as usize);
            }
            Produced::Encoded { .. } => panic!("expected Rgba, got Encoded"),
            Produced::Failed => panic!("expected Rgba, got Failed"),
        }
    }

    #[test]
    fn decode_any_rgba_uses_scaled_jpeg_for_a_small_tier_and_keeps_colour() {
        // A 512x512 JPEG split left-red / right-blue. Decoding to a 128px tier takes the scaled fast
        // path (512 >= 2*128): the result must be 128px, opaque, and keep the colour split, so the
        // reduced-scale DCT decode and the RGB24 -> RGBA conversion are correct.
        let mut img = image::RgbImage::new(512, 512);
        for (x, _y, p) in img.enumerate_pixels_mut() {
            *p = if x < 256 {
                image::Rgb([200, 40, 40])
            } else {
                image::Rgb([40, 40, 200])
            };
        }
        let mut buf = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut buf, image::ImageFormat::Jpeg)
            .unwrap();
        match decode_any_rgba(&buf.into_inner(), "image/jpeg", 128) {
            Produced::Rgba { w, h, rgba } => {
                assert_eq!(w.max(h), 128, "scaled down to the 128px tier");
                assert_eq!(rgba.len(), (w * h * 4) as usize);
                let at = |cx: u32, cy: u32| {
                    let i = ((cy * w + cx) * 4) as usize;
                    (rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3])
                };
                let (lr, _lg, lb, la) = at(w / 4, h / 2);
                let (rr, _rg, rb, ra) = at(w * 3 / 4, h / 2);
                assert_eq!((la, ra), (255, 255), "opaque alpha");
                assert!(
                    lr > lb + 60,
                    "left quarter stays red-dominant: r={lr} b={lb}"
                );
                assert!(
                    rb > rr + 60,
                    "right quarter stays blue-dominant: r={rr} b={rb}"
                );
            }
            Produced::Encoded { .. } => panic!("expected Rgba, got Encoded"),
            Produced::Failed => panic!("expected Rgba, got Failed"),
        }
    }

    /// All formats stay supported: the scaled fast path is JPEG-only, so a PNG (a pixel format with
    /// no reduced-resolution decode) still decodes correctly down to a tier through the full path.
    #[test]
    fn decode_any_rgba_downscales_a_png_to_a_tier_through_the_full_path() {
        let mut img = image::RgbaImage::new(512, 512);
        for (x, _y, p) in img.enumerate_pixels_mut() {
            *p = if x < 256 {
                image::Rgba([30, 200, 60, 255])
            } else {
                image::Rgba([60, 30, 200, 255])
            };
        }
        let mut buf = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut buf, image::ImageFormat::Png)
            .unwrap();
        match decode_any_rgba(&buf.into_inner(), "image/png", 128) {
            Produced::Rgba { w, h, rgba } => {
                assert_eq!(w.max(h), 128, "png downscaled to the 128px tier");
                assert_eq!(rgba.len(), (w * h * 4) as usize);
                let px = |cx: u32| {
                    let i = ((h / 2 * w + cx) * 4) as usize;
                    (rgba[i], rgba[i + 1], rgba[i + 2])
                };
                let (_, lg, lb) = px(w / 4);
                let (_, rg, rb) = px(w * 3 / 4);
                assert!(lg > lb, "left quarter green-dominant: g={lg} b={lb}");
                assert!(rb > rg, "right quarter blue-dominant: g={rg} b={rb}");
            }
            Produced::Encoded { .. } => panic!("expected Rgba, got Encoded"),
            Produced::Failed => panic!("expected Rgba, got Failed"),
        }
    }

    /// The scaled path is gated to `source >= 2x target`, so a near-full JPEG target takes the full
    /// decoder (no regression) and still decodes to the right size. Guards the gate.
    #[test]
    fn decode_any_rgba_near_full_jpeg_target_takes_the_full_path() {
        let mut img = image::RgbImage::new(300, 300);
        for (x, _y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgb([20 + (x / 2) as u8, 80, 160]);
        }
        let mut buf = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut buf, image::ImageFormat::Jpeg)
            .unwrap();
        // 300 < 2*256, so the scaled path is skipped; the full decoder still downscales 300 -> 256.
        match decode_any_rgba(&buf.into_inner(), "image/jpeg", 256) {
            Produced::Rgba { w, h, rgba } => {
                assert_eq!(
                    w.max(h),
                    256,
                    "near-full target downscaled by the full path"
                );
                assert_eq!(rgba.len(), (w * h * 4) as usize);
            }
            Produced::Encoded { .. } => panic!("expected Rgba, got Encoded"),
            Produced::Failed => panic!("expected Rgba, got Failed"),
        }
    }

    #[test]
    fn downscale_rgba_shrinks_the_longer_dimension_and_keeps_buffer_consistent() {
        let (w, h) = (8u32, 4u32);
        let rgba = vec![200u8; (w * h * 4) as usize];
        let (nw, nh, out) = downscale_rgba(w, h, rgba, 4);
        assert!(
            nw.max(nh) < w.max(h),
            "the longer dimension strictly shrank"
        );
        assert_eq!(out.len(), (nw * nh * 4) as usize);
    }

    #[test]
    fn decode_any_rgba_fails_on_garbage_bytes() {
        assert!(matches!(
            decode_any_rgba(&[0, 1, 2, 3], "application/octet-stream", 256),
            Produced::Failed
        ));
    }

    #[test]
    fn decode_kind_routes_jxl_to_the_jxl_decoder_and_others_to_image_crate() {
        assert_eq!(decode_kind(Some(ImageFormat::Jpeg)), Decode::ImageCrate);
        assert_eq!(decode_kind(Some(ImageFormat::Png)), Decode::ImageCrate);
        assert_eq!(decode_kind(Some(ImageFormat::Webp)), Decode::ImageCrate);
        assert_eq!(decode_kind(Some(ImageFormat::Gif)), Decode::ImageCrate);
        assert_eq!(decode_kind(Some(ImageFormat::Bmp)), Decode::ImageCrate);
        assert_eq!(decode_kind(Some(ImageFormat::Tiff)), Decode::ImageCrate);
        assert_eq!(decode_kind(Some(ImageFormat::Jxl)), Decode::Jxl);
        assert_eq!(decode_kind(Some(ImageFormat::Avif)), Decode::Broken);
        assert_eq!(decode_kind(Some(ImageFormat::Heic)), Decode::Broken);
        assert_eq!(decode_kind(None), Decode::Broken);

        assert!(is_decodable(Some(ImageFormat::Jxl), None));
        assert!(!is_decodable(Some(ImageFormat::Avif), None));
    }

    #[test]
    fn decode_jxl_rgba_errs_on_non_jxl_bytes_without_panicking() {
        // No JXL fixture is available in this task, so this cannot assert on decoded
        // pixels. It DOES exercise the real `jxl` crate wiring (JxlDecoder::new ->
        // process) end to end, confirming the decoder links and fails cleanly (an
        // Err, never a panic) on non-JXL bytes.
        assert!(decode_jxl_rgba(b"not a jxl").is_err());
    }

    #[test]
    fn exceeds_pixel_budget_and_dims_over_budget_gate_decompression_bombs() {
        assert!(exceeds_pixel_budget(30_000, 30_000));
        assert!(!exceeds_pixel_budget(200, 200));
        assert!(dims_over_budget(Some((30_000, 30_000))));
        assert!(!dims_over_budget(Some((200, 200))));
        assert!(!dims_over_budget(None), "unknown dims cannot be pre-judged");
    }

    #[test]
    fn decode_local_image_decodes_a_file_and_downscales() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pick.png");
        let img = image::RgbaImage::from_pixel(10, 4, image::Rgba([1, 2, 3, 255]));
        let mut buf = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut buf, image::ImageFormat::Png)
            .unwrap();
        std::fs::write(&path, buf.into_inner()).unwrap();

        let out = super::decode_local_image(&path, 5).expect("a real png decodes");
        assert_eq!(
            out.w.max(out.h),
            5,
            "downscaled so the longest side is max_px"
        );
        assert_eq!(out.rgba.len(), (out.w * out.h * 4) as usize);
    }

    #[test]
    fn decode_local_image_returns_none_for_garbage_and_missing() {
        let dir = tempfile::tempdir().unwrap();
        let junk = dir.path().join("junk.bin");
        std::fs::write(&junk, [0u8, 1, 2, 3, 4]).unwrap();
        assert!(
            super::decode_local_image(&junk, 256).is_none(),
            "non-image bytes -> None"
        );
        assert!(
            super::decode_local_image(&dir.path().join("nope.png"), 256).is_none(),
            "a missing file -> None"
        );
    }
}
