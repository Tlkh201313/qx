//! Token-efficient image viewing for `fs` (`op=image`, and `op=read` on PNG/JPEG/WebP).
//!
//! Vision model token cost scales with pixel area (`(w * h) / 750`, capped at 1568 px long edge
//! on Claude). This module reduces vision tokens without sacrificing accuracy when detail matters:
//! - Unchanged-file & pixel-identical re-render stubs (0 vision tokens, 100% lossless).
//! - Pixel-diff percentage + changed bounding box on modified screenshots, with optional native-res
//!   `diff_crop: true` so UI iteration loops inspect only what changed.
//! - Adaptive resolution tiers (`detail: "low" | "medium" | "high" | "full"`, default `medium`
//!   at 1024 px long edge ≈ 50% fewer tokens than 1440×770 / 2000×1070 with crisp UI text).
//! - Native-resolution `crop: [x, y, w, h]` before any scaling for pixel-level QA.
//! - Multi-image contact sheets (`paths: [...]`, 2..=9 images stitched into one labeled grid).

use super::*;
use ::image::codecs::jpeg::JpegEncoder;
use ::image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use ::image::imageops::FilterType;
use ::image::{DynamicImage, ExtendedColorType, GenericImageView, ImageEncoder, Rgb, RgbImage};

const MAX_IMAGE_FILE_BYTES: u64 = 32 * 1024 * 1024;
const DEFAULT_MAX_EDGE: u32 = 1024;
const LOW_MAX_EDGE: u32 = 768;
const FULL_MAX_EDGE: u32 = 1568;
const MIN_EDGE: u32 = 128;
const SHEET_MAX_IMAGES: usize = 9;
const SHEET_KEEP_EDGE: u32 = 2560;
const DIFF_THUMB_EDGE: u32 = 512;
const DIFF_PAD_PX: u32 = 48;
/// PNG stays lossless for sharp UI text up to this encoded size; heavy photos switch to JPEG q=88.
const PNG_SOFT_CAP_BYTES: usize = 380 * 1024;
const IMG_MEM_MAX: usize = 24;
const IMG_MEM_IDLE: std::time::Duration = std::time::Duration::from_secs(30 * 60);
const ALPHA_BG: [u8; 3] = [24, 24, 27];

struct ImgEntry {
    version: Version,
    orig_w: u32,
    orig_h: u32,
    full_pixel_hash: u64,
    sent_max_edge: u32,
    sent_crop: Option<[u32; 4]>,
    thumb_w: u32,
    thumb_h: u32,
    thumb_rgb: Vec<u8>,
    at: Instant,
}

fn fnv1a_pixels(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn hash_full_pixels(img: &DynamicImage) -> u64 {
    let rgb = to_rgb_composited(img);
    fnv1a_pixels(rgb.as_raw())
}

fn img_mem() -> &'static Mutex<HashMap<PathBuf, ImgEntry>> {
    static MAP: OnceLock<Mutex<HashMap<PathBuf, ImgEntry>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// True when `bytes` begins with a PNG, JPEG, or WebP magic header.
pub(super) fn is_image_bytes(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])
        || bytes.starts_with(&[0xFF, 0xD8, 0xFF])
        || (bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
}

/// True when `path` has a supported raster image extension.
pub(super) fn has_image_ext(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    lower.ends_with(".png")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".webp")
}

/// Claude-aligned vision token estimate (`(w * h) / 750` after the 1568 px long-edge cap).
pub(super) fn est_tokens(w: u32, h: u32) -> u64 {
    let (ew, eh) = fit_dims(w.max(1), h.max(1), FULL_MAX_EDGE);
    ((ew as u64) * (eh as u64)).div_ceil(750).max(1)
}

fn fit_dims(w: u32, h: u32, max_edge: u32) -> (u32, u32) {
    let long = w.max(h);
    if long <= max_edge || long == 0 {
        return (w.max(1), h.max(1));
    }
    let nw = ((w as u64 * max_edge as u64) + (long as u64 / 2)) / (long as u64);
    let nh = ((h as u64 * max_edge as u64) + (long as u64 / 2)) / (long as u64);
    ((nw as u32).max(1), (nh as u32).max(1))
}

fn parse_max_edge(args: &Value, default_edge: u32) -> Result<(u32, bool), FsError> {
    let detail = opt_str(args, "detail").map(|s| s.trim().to_ascii_lowercase());
    let mut diff_mode = false;
    let tier = match detail.as_deref() {
        None | Some("") => default_edge,
        Some("low") => LOW_MAX_EDGE,
        Some("medium") | Some("med") | Some("default") => DEFAULT_MAX_EDGE,
        Some("high") | Some("full") => FULL_MAX_EDGE,
        Some("diff") => {
            diff_mode = true;
            DEFAULT_MAX_EDGE
        }
        Some(other) => {
            return Err(FsError::arg(format!(
                "detail must be low, medium, high, full, or diff (got \"{other}\")"
            )))
        }
    };
    let edge = match args.get("max_edge") {
        None | Some(Value::Null) => tier,
        Some(_) => usize_arg(args, "max_edge", tier as usize, MIN_EDGE as usize, FULL_MAX_EDGE as usize)? as u32,
    };
    Ok((edge, diff_mode))
}

fn parse_crop(args: &Value) -> Result<Option<[u32; 4]>, FsError> {
    let Some(v) = args.get("crop").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let Some(arr) = v.as_array().filter(|a| a.len() == 4) else {
        return Err(FsError::arg("crop must be a 4-integer array [x, y, w, h]"));
    };
    let mut out = [0u32; 4];
    for (i, item) in arr.iter().enumerate() {
        let Some(n) = item.as_u64().or_else(|| item.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64)) else {
            return Err(FsError::arg("crop values must be non-negative integers [x, y, w, h]"));
        };
        out[i] = n.min(u32::MAX as u64) as u32;
    }
    if out[2] == 0 || out[3] == 0 {
        return Err(FsError::arg("crop width and height must be positive"));
    }
    Ok(Some(out))
}

struct DiffInfo {
    changed_pct: f64,
    exact_same: bool,
    /// Changed bounding box in original image coordinates: [x, y, w, h].
    bbox: Option<[u32; 4]>,
}

/// Convert to opaque RGB, compositing any alpha channel cleanly over `ALPHA_BG` so transparent
/// UI assets and icons never leak raw garbage pixels underneath alpha=0.
fn to_rgb_composited(img: &DynamicImage) -> RgbImage {
    if !img.color().has_alpha() {
        return img.to_rgb8();
    }
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let src = rgba.as_raw();
    let mut dst = Vec::with_capacity((w as usize) * (h as usize) * 3);
    for px in src.chunks_exact(4) {
        let a = px[3] as u32;
        if a == 255 {
            dst.extend_from_slice(&px[..3]);
        } else if a == 0 {
            dst.extend_from_slice(&ALPHA_BG);
        } else {
            let inv = 255 - a;
            dst.push(((px[0] as u32 * a + ALPHA_BG[0] as u32 * inv + 127) / 255) as u8);
            dst.push(((px[1] as u32 * a + ALPHA_BG[1] as u32 * inv + 127) / 255) as u8);
            dst.push(((px[2] as u32 * a + ALPHA_BG[2] as u32 * inv + 127) / 255) as u8);
        }
    }
    RgbImage::from_raw(w, h, dst).expect("rgb buffer matches dimensions")
}

fn fmt_delta(raw: u64, sent: u64) -> String {
    if raw == 0 {
        return "0%".to_string();
    }
    let diff = raw as i64 - sent as i64;
    let pct = (diff.abs() * 100) / (raw as i64);
    if diff >= 0 {
        format!("-{pct}%")
    } else {
        format!("+{pct}%")
    }
}

fn make_thumb(img: &DynamicImage) -> (u32, u32, Vec<u8>) {
    let (w, h) = img.dimensions();
    let (tw, th) = fit_dims(w, h, DIFF_THUMB_EDGE);
    let rgb = if (tw, th) == (w, h) {
        to_rgb_composited(img)
    } else {
        to_rgb_composited(&img.thumbnail_exact(tw, th))
    };
    (tw, th, rgb.into_raw())
}

fn compute_diff(
    prev: &ImgEntry,
    cur_tw: u32,
    cur_th: u32,
    cur_rgb: &[u8],
    orig_w: u32,
    orig_h: u32,
    cur_pixel_hash: u64,
) -> Option<DiffInfo> {
    if prev.orig_w != orig_w || prev.orig_h != orig_h || prev.thumb_w != cur_tw || prev.thumb_h != cur_th {
        return None;
    }
    let total = (cur_tw as usize) * (cur_th as usize);
    if total == 0 || prev.thumb_rgb.len() != cur_rgb.len() {
        return None;
    }
    let mut exact_diff = 0usize;
    let mut sig_diff = 0usize;
    let (mut min_x, mut min_y) = (cur_tw, cur_th);
    let (mut max_x, mut max_y) = (0u32, 0u32);
    for idx in 0..total {
        let o = idx * 3;
        let dr = prev.thumb_rgb[o].abs_diff(cur_rgb[o]);
        let dg = prev.thumb_rgb[o + 1].abs_diff(cur_rgb[o + 1]);
        let db = prev.thumb_rgb[o + 2].abs_diff(cur_rgb[o + 2]);
        let d = dr.max(dg).max(db);
        if d > 0 {
            exact_diff += 1;
            if d > 3 {
                sig_diff += 1;
                let x = (idx as u32) % cur_tw;
                let y = (idx as u32) / cur_tw;
                if x < min_x { min_x = x; }
                if y < min_y { min_y = y; }
                if x > max_x { max_x = x; }
                if y > max_y { max_y = y; }
            }
        }
    }
    if exact_diff == 0 && prev.full_pixel_hash == cur_pixel_hash {
        return Some(DiffInfo { changed_pct: 0.0, exact_same: true, bbox: None });
    }
    if exact_diff == 0 {
        // Fine sub-pixel change lost in 512px downscale: never falsely claim identical pixels.
        return Some(DiffInfo { changed_pct: 0.1, exact_same: false, bbox: None });
    }
    let bbox = if sig_diff > 0 && max_x >= min_x && max_y >= min_y {
        let sx = orig_w as f64 / cur_tw as f64;
        let sy = orig_h as f64 / cur_th as f64;
        let bx = ((min_x as f64) * sx).floor() as u32;
        let by = ((min_y as f64) * sy).floor() as u32;
        let bx2 = (((max_x + 1) as f64) * sx).ceil().min(orig_w as f64) as u32;
        let by2 = (((max_y + 1) as f64) * sy).ceil().min(orig_h as f64) as u32;
        Some([bx, by, bx2.saturating_sub(bx).max(1), by2.saturating_sub(by).max(1)])
    } else {
        None
    };
    let changed_pct = (sig_diff.max(1) as f64) * 100.0 / (total as f64);
    Some(DiffInfo { changed_pct, exact_same: false, bbox })
}

fn record_img_mem(path: &Path, entry: ImgEntry) {
    let mut map = img_mem().lock().unwrap_or_else(|e| e.into_inner());
    if map.len() >= IMG_MEM_MAX && !map.contains_key(path) {
        map.retain(|_, e| e.at.elapsed() < IMG_MEM_IDLE);
        if map.len() >= IMG_MEM_MAX {
            if let Some(oldest) = map.iter().min_by_key(|(_, e)| e.at).map(|(k, _)| k.clone()) {
                map.remove(&oldest);
            }
        }
    }
    map.insert(path.to_path_buf(), entry);
}

fn encode_image(img: &DynamicImage) -> Result<(Vec<u8>, &'static str), FsError> {
    let rgb = to_rgb_composited(img);
    encode_rgb(&rgb)
}

fn encode_rgb(rgb: &RgbImage) -> Result<(Vec<u8>, &'static str), FsError> {
    let (w, h) = rgb.dimensions();
    let mut png_buf = Vec::new();
    // Sub filter is a single-pass horizontal delta ideal for UI screenshots (3-5x faster than Adaptive).
    let enc = PngEncoder::new_with_quality(&mut png_buf, CompressionType::Fast, PngFilter::Sub);
    if enc.write_image(rgb.as_raw(), w, h, ExtendedColorType::Rgb8).is_ok()
        && png_buf.len() <= PNG_SOFT_CAP_BYTES
    {
        return Ok((png_buf, "image/png"));
    }
    let mut jpg_buf = Vec::new();
    let mut jenc = JpegEncoder::new_with_quality(&mut jpg_buf, 88);
    jenc.encode(rgb.as_raw(), w, h, ExtendedColorType::Rgb8)
        .map_err(|e| FsError::new("FS_IMAGE", format!("cannot encode image: {e}")).fb("read"))?;
    Ok((jpg_buf, "image/jpeg"))
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut chunks = input.chunks_exact(3);
    for c in &mut chunks {
        let n = ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | (c[2] as u32);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push(TABLE[(n & 0x3F) as usize] as char);
    }
    let rem = chunks.remainder();
    if rem.len() == 1 {
        let n = (rem[0] as u32) << 16;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem.len() == 2 {
        let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push('=');
    }
    out
}

pub(super) fn view(root: &Root, args: &Value) -> Result<Reply, FsError> {
    if let Some(paths) = args.get("paths").and_then(Value::as_array).filter(|a| !a.is_empty()) {
        if paths.len() == 1 {
            let mut single = args.clone();
            if let Some(m) = single.as_object_mut() {
                m.insert("path".into(), paths[0].clone());
                m.remove("paths");
            }
            return view_one_from_args(root, &single);
        }
        return view_contact_sheet(root, paths, args);
    }
    view_one_from_args(root, args)
}

fn view_one_from_args(root: &Root, args: &Value) -> Result<Reply, FsError> {
    let raw = req_path(args)?;
    let path = root.resolve_read(raw).map_err(|e| e.fb("read"))?;
    let md = fs::metadata(&path).map_err(|e| FsError::io(format!("cannot read \"{raw}\""), e).fb("read"))?;
    if md.len() > MAX_IMAGE_FILE_BYTES {
        return Err(FsError::new("FS_TOO_LARGE", format!("image \"{raw}\" exceeds 32 MiB limit")).fb("read"));
    }
    let (bytes, version) = read_file(&path, "read")?;
    view_single_loaded(root, &path, raw, &bytes, version, args)
}

pub(super) fn view_single_loaded(
    root: &Root,
    path: &Path,
    raw: &str,
    bytes: &[u8],
    version: Version,
    args: &Value,
) -> Result<Reply, FsError> {
    if !is_image_bytes(bytes) {
        return Err(FsError::new(
            "FS_IMAGE",
            format!("cannot read \"{raw}\" as image: unsupported format (expected PNG, JPEG, or WebP)"),
        )
        .fb("read"));
    }
    if root.images_full {
        return Err(FsError::new(
            "FS_BATCH_IMAGE_CAP",
            format!("skipped \"{raw}\": batch image cap (8) reached; request remaining images in another call"),
        ));
    }
    let (max_edge, detail_diff) = parse_max_edge(args, DEFAULT_MAX_EDGE)?;
    let explicit_crop = parse_crop(args)?;
    let diff_crop = bool_arg(args, "diff_crop", false) || detail_diff;
    // Grok and Cursor keep one server for every chat of a window: the image may have gone to another one.
    let shared = crate::client::current().spec().shared == crate::client::Shared::Chats;
    let fresh = bool_arg(args, "fresh", false) || shared;
    let mem_on = super::read::read_memory_on();
    let display = root.display(path);

    // Fast path: identical file bytes/hash already viewed at >= requested resolution.
    if mem_on && !fresh {
        let map = img_mem().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = map.get(path) {
            if prev.at.elapsed() < IMG_MEM_IDLE
                && prev.version.len == version.len
                && prev.version.hash == version.hash
                && prev.sent_crop == explicit_crop
                && prev.sent_max_edge >= max_edge
            {
                let raw_tok = est_tokens(prev.orig_w, prev.orig_h);
                let text = format!(
                    "[qx] unchanged since your last read: {display} ({}x{}, 0 vision tok vs ~{raw_tok} raw; pass fresh=true to re-view)",
                    prev.orig_w, prev.orig_h
                );
                return Ok(Reply {
                    billed: text.len(),
                    text,
                    structured: json!({
                        "op": "image",
                        "path": display,
                        "unchanged": true,
                        "width": prev.orig_w,
                        "height": prev.orig_h,
                        "raw_tokens": raw_tok,
                        "sent_tokens": 0,
                    }),
                    raw: (raw_tok as usize) * 4,
                    ..Reply::default()
                });
            }
        }
    }

    let decoded = ::image::load_from_memory(bytes)
        .map_err(|e| FsError::new("FS_IMAGE", format!("cannot decode image \"{raw}\": {e}")).fb("read"))?;
    let (orig_w, orig_h) = decoded.dimensions();
    let raw_tok = est_tokens(orig_w, orig_h);
    let full_pixel_hash = hash_full_pixels(&decoded);
    let (thumb_w, thumb_h, thumb_rgb) = make_thumb(&decoded);

    // Compare against prior view of the same path (if overwritten on disk).
    let diff = {
        let map = img_mem().lock().unwrap_or_else(|e| e.into_inner());
        map.get(path)
            .filter(|p| p.at.elapsed() < IMG_MEM_IDLE)
            .and_then(|p| {
                let d = compute_diff(p, thumb_w, thumb_h, &thumb_rgb, orig_w, orig_h, full_pixel_hash)?;
                Some((d, p.sent_max_edge, p.sent_crop))
            })
    };

    if mem_on && !fresh {
        if let Some((ref d, prev_edge, prev_crop)) = diff {
            if d.exact_same && prev_crop == explicit_crop && prev_edge >= max_edge {
                // File was re-saved with identical pixels: refresh stored version and return stub.
                record_img_mem(
                    path,
                    ImgEntry {
                        version,
                        orig_w,
                        orig_h,
                        full_pixel_hash,
                        sent_max_edge: prev_edge,
                        sent_crop: prev_crop,
                        thumb_w,
                        thumb_h,
                        thumb_rgb,
                        at: Instant::now(),
                    },
                );
                let text = format!(
                    "[qx] unchanged since your last read: {display} (re-saved on disk, 0.0% pixels changed, {orig_w}x{orig_h}, 0 vision tok vs ~{raw_tok} raw; pass fresh=true to re-view)"
                );
                return Ok(Reply {
                    billed: text.len(),
                    text,
                    structured: json!({
                        "op": "image",
                        "path": display,
                        "unchanged": true,
                        "pixels_identical": true,
                        "width": orig_w,
                        "height": orig_h,
                        "raw_tokens": raw_tok,
                        "sent_tokens": 0,
                    }),
                    raw: (raw_tok as usize) * 4,
                    ..Reply::default()
                });
            }
        }
    }

    // Decide crop: explicit crop wins; else optional diff_crop when changed bbox is compact (<65% area).
    let mut auto_cropped = false;
    let active_crop = if let Some(c) = explicit_crop {
        Some(clamp_crop(c, orig_w, orig_h)?)
    } else if diff_crop {
        diff.as_ref().and_then(|(d, _, _)| d.bbox).and_then(|[bx, by, bw, bh]| {
            let x0 = bx.saturating_sub(DIFF_PAD_PX);
            let y0 = by.saturating_sub(DIFF_PAD_PX);
            let x1 = bx.saturating_add(bw).saturating_add(DIFF_PAD_PX).min(orig_w);
            let y1 = by.saturating_add(bh).saturating_add(DIFF_PAD_PX).min(orig_h);
            let cw = x1.saturating_sub(x0).max(1);
            let ch = y1.saturating_sub(y0).max(1);
            let area_ratio = (cw as u64 * ch as u64) as f64 / (orig_w as u64 * orig_h as u64).max(1) as f64;
            if area_ratio < 0.65 {
                auto_cropped = true;
                Some([x0, y0, cw, ch])
            } else {
                None
            }
        })
    } else {
        None
    };

    let cropped = match active_crop {
        Some([x, y, w, h]) => decoded.crop_imm(x, y, w, h),
        None => decoded,
    };
    let (cw, ch) = cropped.dimensions();
    // Explicit or diff crop keeps native sharpness up to FULL_MAX_EDGE unless user passed max_edge.
    let effective_edge = if active_crop.is_some() && args.get("max_edge").is_none_or(Value::is_null) {
        FULL_MAX_EDGE
    } else {
        max_edge
    };
    let (tw, th) = fit_dims(cw, ch, effective_edge);
    let final_img = if (tw, th) == (cw, ch) {
        cropped
    } else {
        cropped.resize_exact(tw, th, FilterType::CatmullRom)
    };
    let (encoded, mime_type) = encode_image(&final_img)?;
    let b64 = encode_base64(&encoded);
    let sent_tok = est_tokens(tw, th);
    let delta = fmt_delta(raw_tok, sent_tok);

    if mem_on {
        // Explicit crops record `effective_edge` so repeat crops stub; auto diff-crops store 0 so
        // a later full view is never stubbed. Native-res full views satisfy any higher detail tier.
        let stored_edge = if auto_cropped {
            0
        } else if active_crop.is_none() && orig_w.max(orig_h) <= effective_edge {
            FULL_MAX_EDGE
        } else {
            effective_edge
        };
        record_img_mem(
            path,
            ImgEntry {
                version,
                orig_w,
                orig_h,
                full_pixel_hash,
                sent_max_edge: stored_edge,
                sent_crop: explicit_crop,
                thumb_w,
                thumb_h,
                thumb_rgb,
                at: Instant::now(),
            },
        );
    }

    let mut notes = Vec::new();
    if let Some([x, y, w, h]) = active_crop {
        if auto_cropped {
            notes.push(format!("diff_crop=[{x},{y},{w},{h}]"));
        } else {
            notes.push(format!("crop=[{x},{y},{w},{h}]"));
        }
    }
    if let Some((ref d, _, _)) = diff {
        if let Some([bx, by, bw, bh]) = d.bbox {
            notes.push(format!("diff={:.1}% bbox=[{bx},{by},{bw},{bh}]", d.changed_pct));
        } else {
            notes.push(format!("diff={:.1}%", d.changed_pct));
        }
    }
    let note_str = if notes.is_empty() {
        String::new()
    } else {
        format!(" | {}", notes.join(" | "))
    };
    let text = format!(
        "{display}: {orig_w}x{orig_h} -> {tw}x{th} (~{sent_tok} vision tok vs ~{raw_tok} raw, {delta}, {} KB){note_str}",
        encoded.len().div_ceil(1024)
    );

    let mut structured = json!({
        "op": "image",
        "path": display,
        "width": orig_w,
        "height": orig_h,
        "sent_width": tw,
        "sent_height": th,
        "raw_tokens": raw_tok,
        "sent_tokens": sent_tok,
        "bytes": encoded.len(),
        "mime_type": mime_type,
    });
    if let Some((ref d, _, _)) = diff {
        structured["diff_pct"] = json!((d.changed_pct * 10.0).round() / 10.0);
        if let Some(bb) = d.bbox {
            structured["diff_bbox"] = json!(bb);
        }
    }

    Ok(Reply {
        text,
        structured,
        images: vec![ImageBlock { data: b64, mime_type }],
        raw: (raw_tok as usize) * 4,
        billed: (sent_tok as usize) * 4,
        ..Reply::default()
    })
}

fn clamp_crop([x, y, w, h]: [u32; 4], orig_w: u32, orig_h: u32) -> Result<[u32; 4], FsError> {
    if x >= orig_w || y >= orig_h {
        return Err(FsError::arg(format!(
            "crop origin ({x}, {y}) is outside image bounds ({orig_w}x{orig_h})"
        )));
    }
    let cw = w.min(orig_w - x).max(1);
    let ch = h.min(orig_h - y).max(1);
    Ok([x, y, cw, ch])
}

// ---------------------------------------------------------------- contact sheet

struct Tile {
    idx: usize,
    display: String,
    path: PathBuf,
    version: Version,
    orig_w: u32,
    orig_h: u32,
    full_pixel_hash: u64,
    prev_edge: u32,
    img: Option<DynamicImage>,
    thumb_w: u32,
    thumb_h: u32,
    thumb_rgb: Vec<u8>,
    changed: bool,
    diff_note: String,
}

fn view_contact_sheet(root: &Root, raw_paths: &[Value], args: &Value) -> Result<Reply, FsError> {
    if raw_paths.len() > SHEET_MAX_IMAGES {
        return Err(FsError::arg(format!(
            "image contact sheet supports at most {SHEET_MAX_IMAGES} paths per call (got {})",
            raw_paths.len()
        )));
    }
    let (sheet_edge, _) = parse_max_edge(args, 1440)?;
    let has_max_edge = args.get("max_edge").is_some_and(|v| !v.is_null());
    let sheet_w = sheet_edge.clamp(512, FULL_MAX_EDGE);
    let changed_only = bool_arg(args, "changed_only", false);
    let fresh = bool_arg(args, "fresh", false);
    let mem_on = super::read::read_memory_on();

    let mut tiles: Vec<Tile> = Vec::new();
    let mut skipped_lines: Vec<String> = Vec::new();
    let mut total_raw_tok: u64 = 0;

    for (i, v) in raw_paths.iter().enumerate() {
        let Some(raw) = v.as_str().filter(|s| !s.trim().is_empty()) else {
            return Err(FsError::arg(format!("paths[{i}] must be a non-empty string")));
        };
        let path = root.resolve_read(raw).map_err(|e| e.fb("read"))?;
        let display = root.display(&path);
        let md = fs::metadata(&path).map_err(|e| FsError::io(format!("cannot read \"{raw}\""), e).fb("read"))?;
        if md.len() > MAX_IMAGE_FILE_BYTES {
            return Err(FsError::new("FS_TOO_LARGE", format!("image \"{raw}\" exceeds 32 MiB limit")).fb("read"));
        }
        let (bytes, version) = read_file(&path, "read")?;
        if !is_image_bytes(&bytes) {
            return Err(FsError::new("FS_IMAGE", format!("\"{raw}\" is not a PNG, JPEG, or WebP image")).fb("read"));
        }

        // Fast check for unchanged bytes when changed_only is requested.
        let prev_same_bytes = {
            let map = img_mem().lock().unwrap_or_else(|e| e.into_inner());
            map.get(&path)
                .filter(|p| p.at.elapsed() < IMG_MEM_IDLE)
                .and_then(|p| {
                    (p.version.len == version.len && p.version.hash == version.hash)
                        .then_some((p.orig_w, p.orig_h))
                })
        };
        if changed_only && !fresh {
            if let Some((pw, ph)) = prev_same_bytes {
                total_raw_tok += est_tokens(pw, ph);
                skipped_lines.push(format!("#{} {display} ({pw}x{ph}) [unchanged, skipped]", i + 1));
                continue;
            }
        }

        let decoded = ::image::load_from_memory(&bytes)
            .map_err(|e| FsError::new("FS_IMAGE", format!("cannot decode \"{raw}\": {e}")).fb("read"))?;
        let (orig_w, orig_h) = decoded.dimensions();
        let raw_tok = est_tokens(orig_w, orig_h);
        total_raw_tok += raw_tok;
        let full_pixel_hash = hash_full_pixels(&decoded);
        let (thumb_w, thumb_h, thumb_rgb) = make_thumb(&decoded);

        let diff = {
            let map = img_mem().lock().unwrap_or_else(|e| e.into_inner());
            map.get(&path)
                .filter(|p| p.at.elapsed() < IMG_MEM_IDLE)
                .and_then(|p| {
                    let d = compute_diff(p, thumb_w, thumb_h, &thumb_rgb, orig_w, orig_h, full_pixel_hash)?;
                    Some((d, p.sent_max_edge, p.sent_crop))
                })
        };

        let (changed, diff_note, prev_edge) = match diff {
            Some((ref d, prev_edge, prev_crop)) if d.exact_same => {
                if changed_only && !fresh {
                    if mem_on {
                        record_img_mem(
                            &path,
                            ImgEntry {
                                version,
                                orig_w,
                                orig_h,
                                full_pixel_hash,
                                sent_max_edge: prev_edge,
                                sent_crop: prev_crop,
                                thumb_w,
                                thumb_h,
                                thumb_rgb,
                                at: Instant::now(),
                            },
                        );
                    }
                    skipped_lines.push(format!("#{} {display} ({orig_w}x{orig_h}) [0.0% diff, skipped]", i + 1));
                    continue;
                }
                // A crop sent one part, so no view of the whole counts as sent yet.
                (false, " [unchanged]".to_string(), if prev_crop.is_none() { prev_edge } else { 0 })
            }
            Some((ref d, _, _)) => {
                let bb = d.bbox.map_or(String::new(), |[x, y, w, h]| format!(" bbox=[{x},{y},{w},{h}]"));
                (true, format!(" [diff {:.1}%{bb}]", d.changed_pct), 0)
            }
            None if prev_same_bytes.is_some() => (false, " [unchanged]".to_string(), 0),
            None => (false, String::new(), 0),
        };

        // Shrink 4K and 8K screenshots at once, so that 9 tiles never hold 9 of their full buffers.
        // Smaller ones wait for their cell size and are resized once.
        let bounded = if orig_w.max(orig_h) > SHEET_KEEP_EDGE {
            let (bw, bh) = fit_dims(orig_w, orig_h, FULL_MAX_EDGE);
            decoded.resize_exact(bw, bh, FilterType::Triangle)
        } else {
            decoded
        };

        tiles.push(Tile {
            idx: i + 1,
            display,
            path,
            version,
            orig_w,
            orig_h,
            full_pixel_hash,
            prev_edge,
            img: Some(bounded),
            thumb_w,
            thumb_h,
            thumb_rgb,
            changed,
            diff_note,
        });
    }

    if tiles.is_empty() {
        let text = format!(
            "[qx] unchanged since your last read: all {} images unchanged (0 vision tok vs ~{total_raw_tok} separate; pass fresh=true to re-view)\n{}",
            raw_paths.len(),
            skipped_lines.join("\n")
        );
        return Ok(Reply {
            billed: text.len(),
            text,
            structured: json!({
                "op": "image",
                "count": raw_paths.len(),
                "unchanged": true,
                "raw_tokens": total_raw_tok,
                "sent_tokens": 0,
            }),
            raw: (total_raw_tok as usize) * 4,
            ..Reply::default()
        });
    }

    // 1x2, 1x3 (no empty dead quadrant), 2x2 for 4, 3 columns for 5..9.
    let cols: u32 = match tiles.len() {
        1..=3 => tiles.len() as u32,
        4 => 2,
        _ => 3,
    };
    let rows: u32 = (tiles.len() as u32).div_ceil(cols);
    let pad: u32 = 8;
    let bar_h: u32 = 18;
    let max_cell_w: u32 = ((sheet_w.saturating_sub(pad * (cols + 1))) / cols).max(64);
    let explicit_hi = (has_max_edge && sheet_edge > 1440)
        || opt_str(args, "detail").is_some_and(|d| matches!(d.trim().to_ascii_lowercase().as_str(), "high" | "full"));
    let max_sheet_h: u32 = if has_max_edge { sheet_w } else { FULL_MAX_EDGE };
    let row_cap: u32 = if explicit_hi {
        max_sheet_h
    } else {
        match rows {
            1 => 640,
            2 => 480,
            _ => 360,
        }
    };
    let max_cell_img_h: u32 = ((max_sheet_h.saturating_sub(pad * (rows + 1) + bar_h * rows)) / rows)
        .min(row_cap)
        .max(64);

    // Resize each tile preserving aspect ratio (dropping each source buffer immediately), then
    // tight-pack column widths so narrow/portrait screenshots never waste tokens on empty margins.
    let mut resized: Vec<RgbImage> = Vec::with_capacity(tiles.len());
    let mut row_heights = vec![0u32; rows as usize];
    let mut col_widths = vec![48u32; cols as usize];
    for (ti, t) in tiles.iter_mut().enumerate() {
        let img = t.img.take().expect("tile image present");
        let scale_w = max_cell_w as f64 / t.orig_w.max(1) as f64;
        let scale_h = max_cell_img_h as f64 / t.orig_h.max(1) as f64;
        let scale = scale_w.min(scale_h).min(1.0);
        let tw = ((t.orig_w as f64 * scale).round() as u32).clamp(1, max_cell_w);
        let th = ((t.orig_h as f64 * scale).round() as u32).clamp(1, max_cell_img_h);
        let (iw, ih) = img.dimensions();
        let r = if (tw, th) == (iw, ih) {
            to_rgb_composited(&img)
        } else {
            to_rgb_composited(&img.resize_exact(tw, th, FilterType::CatmullRom))
        };
        let row = ti / (cols as usize);
        let col = ti % (cols as usize);
        row_heights[row] = row_heights[row].max(th);
        col_widths[col] = col_widths[col].max(tw);
        resized.push(r);
    }

    let canvas_w = pad * (cols + 1) + col_widths.iter().sum::<u32>();
    let canvas_h = pad * (rows + 1) + row_heights.iter().map(|&h| h + bar_h).sum::<u32>();
    let mut canvas = RgbImage::from_pixel(canvas_w, canvas_h, Rgb(ALPHA_BG));

    let mut col_x = Vec::with_capacity(cols as usize);
    let mut x_acc = pad;
    for &cw in &col_widths {
        col_x.push(x_acc);
        x_acc += cw + pad;
    }

    let mut y_cursor = pad;
    let shown = tiles.len();
    let mut legend: Vec<String> = Vec::with_capacity(shown + skipped_lines.len());
    let mut tiles_iter = tiles.into_iter().zip(resized);
    for &rh in &row_heights {
        for c_idx in 0..(cols as usize) {
            let Some((t, tile_img)) = tiles_iter.next() else {
                break;
            };
            let x0 = col_x[c_idx];
            let cw = col_widths[c_idx];
            fill_rect(&mut canvas, x0, y_cursor, cw, bar_h, Rgb([39, 39, 42]));
            let badge = if t.changed {
                format!("#{}*", t.idx)
            } else {
                format!("#{}", t.idx)
            };
            draw_text(&mut canvas, x0 + 6, y_cursor + 5, &badge, Rgb([250, 250, 250]));
            let ox = x0 + (cw.saturating_sub(tile_img.width())) / 2;
            let oy = y_cursor + bar_h;
            ::image::imageops::replace(&mut canvas, &tile_img, ox as i64, oy as i64);
            legend.push(format!("#{} {} ({}x{}){}", t.idx, t.display, t.orig_w, t.orig_h, t.diff_note));
            if mem_on {
                let tile_edge = tile_img.width().max(tile_img.height());
                record_img_mem(
                    &t.path,
                    ImgEntry {
                        version: t.version,
                        orig_w: t.orig_w,
                        orig_h: t.orig_h,
                        full_pixel_hash: t.full_pixel_hash,
                        sent_max_edge: t.prev_edge.max(tile_edge),
                        sent_crop: None,
                        thumb_w: t.thumb_w,
                        thumb_h: t.thumb_h,
                        thumb_rgb: t.thumb_rgb,
                        at: Instant::now(),
                    },
                );
            }
        }
        y_cursor += bar_h + rh + pad;
    }
    legend.extend(skipped_lines);

    let (encoded, mime_type) = encode_rgb(&canvas)?;
    let b64 = encode_base64(&encoded);
    let sent_tok = est_tokens(canvas_w, canvas_h);
    let delta = fmt_delta(total_raw_tok, sent_tok);
    let text = format!(
        "contact sheet ({shown} shown of {}): {canvas_w}x{canvas_h} (~{sent_tok} vision tok vs ~{total_raw_tok} separate, {delta}, {} KB; zoom any tile with op=image path=... detail=full)\n{}",
        raw_paths.len(),
        encoded.len().div_ceil(1024),
        legend.join("\n")
    );

    Ok(Reply {
        text,
        structured: json!({
            "op": "image",
            "contact_sheet": true,
            "count": raw_paths.len(),
            "shown": shown,
            "sent_width": canvas_w,
            "sent_height": canvas_h,
            "raw_tokens": total_raw_tok,
            "sent_tokens": sent_tok,
            "bytes": encoded.len(),
            "mime_type": mime_type,
        }),
        images: vec![ImageBlock { data: b64, mime_type }],
        raw: (total_raw_tok as usize) * 4,
        billed: (sent_tok as usize) * 4,
        ..Reply::default()
    })
}

fn fill_rect(img: &mut RgbImage, x: u32, y: u32, w: u32, h: u32, color: Rgb<u8>) {
    let x1 = (x + w).min(img.width());
    let y1 = (y + h).min(img.height());
    for py in y..y1 {
        for px in x..x1 {
            img.put_pixel(px, py, color);
        }
    }
}

/// Tiny 5x7 bitmap font for tile labels (`#`, `*`, `0`-`9`). Zero font-file dependencies.
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '#' => [0b01010, 0b01010, 0b11111, 0b01010, 0b11111, 0b01010, 0b01010],
        '*' => [0b00000, 0b00100, 0b10101, 0b01110, 0b10101, 0b00100, 0b00000],
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b01110, 0b10001, 0b00001, 0b00110, 0b00001, 0b10001, 0b01110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        _ => [0; 7],
    }
}

fn draw_text(img: &mut RgbImage, mut x: u32, y: u32, s: &str, color: Rgb<u8>) {
    for ch in s.chars() {
        let g = glyph_5x7(ch);
        for (ry, &row) in g.iter().enumerate() {
            for rx in 0..5u32 {
                if (row >> (4 - rx)) & 1 == 1 {
                    let px = x + rx;
                    let py = y + ry as u32;
                    if px < img.width() && py < img.height() {
                        img.put_pixel(px, py, color);
                    }
                }
            }
        }
        x += 6;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn write_test_png(path: &Path, w: u32, h: u32, fill: [u8; 3], box_rect: Option<(u32, u32, u32, u32, [u8; 3])>) {
        let mut img = RgbImage::from_pixel(w, h, Rgb(fill));
        if let Some((bx, by, bw, bh, c)) = box_rect {
            fill_rect(&mut img, bx, by, bw, bh, Rgb(c));
        }
        let mut buf = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(img).write_to(&mut buf, ::image::ImageFormat::Png).unwrap();
        fs::write(path, buf.into_inner()).unwrap();
    }

    #[test]
    fn resizes_large_screenshot_and_stubs_unchanged_reread() {
        let dir = tmp("img-resize-stub");
        let file = dir.join("shot.png");
        write_test_png(&file, 1440, 770, [20, 30, 40], Some((100, 100, 200, 100, [255, 80, 40])));

        // Default medium detail scales 1440x770 -> 1024x548 (~49% token reduction).
        let r1 = invoke(&dir, "image", json!({ "path": "shot.png" }));
        assert!(!r1.is_error, "{}", r1.text);
        assert_eq!(r1.images.len(), 1);
        assert_eq!(r1.structured["sent_width"], 1024);
        assert_eq!(r1.structured["sent_height"], 548);
        assert!(r1.structured["sent_tokens"].as_u64().unwrap() < r1.structured["raw_tokens"].as_u64().unwrap());

        // Immediate repeat returns 1-line stub with 0 images.
        let r2 = invoke(&dir, "image", json!({ "path": "shot.png" }));
        assert!(!r2.is_error, "{}", r2.text);
        assert!(r2.images.is_empty(), "unchanged image must not resend pixels");
        assert_eq!(r2.structured["unchanged"], true);
        assert_eq!(r2.structured["sent_tokens"], 0);

        // Requesting higher detail (full) bypasses the lower-res stub and sends full 1440x770.
        let r3 = invoke(&dir, "image", json!({ "path": "shot.png", "detail": "full" }));
        assert!(!r3.is_error, "{}", r3.text);
        assert_eq!(r3.images.len(), 1);
        assert_eq!(r3.structured["sent_width"], 1440);

        // Re-read via op=read on PNG automatically uses image op and hits the unchanged stub.
        let r4 = invoke(&dir, "read", json!({ "path": "shot.png" }));
        assert!(!r4.is_error, "{}", r4.text);
        assert!(r4.images.is_empty());
        assert_eq!(r4.structured["unchanged"], true);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pixel_diff_detects_identical_resave_and_crops_small_change() {
        let dir = tmp("img-diff");
        let file = dir.join("ui.png");
        write_test_png(&file, 1200, 800, [15, 15, 20], None);

        let r1 = invoke(&dir, "image", json!({ "path": "ui.png" }));
        assert_eq!(r1.images.len(), 1);

        let bytes = fs::read(&file).unwrap();
        let dec = ::image::load_from_memory(&bytes).unwrap().to_rgb8();
        let mut best_buf = Vec::new();
        PngEncoder::new_with_quality(&mut best_buf, CompressionType::Best, PngFilter::NoFilter)
            .write_image(dec.as_raw(), 1200, 800, ExtendedColorType::Rgb8)
            .unwrap();
        let modified = if best_buf == bytes {
            let mut fast_buf = Vec::new();
            PngEncoder::new_with_quality(&mut fast_buf, CompressionType::Fast, PngFilter::Up)
                .write_image(dec.as_raw(), 1200, 800, ExtendedColorType::Rgb8)
                .unwrap();
            fast_buf
        } else {
            best_buf
        };
        assert_ne!(modified, bytes, "test needs different file bytes with identical pixels");
        fs::write(&file, &modified).unwrap();

        let r2 = invoke(&dir, "image", json!({ "path": "ui.png" }));
        assert!(!r2.is_error, "{}", r2.text);
        assert!(r2.images.is_empty(), "pixel-identical re-save must stub");
        assert_eq!(r2.structured["pixels_identical"], true);

        // Now paint a small 100x80 button in the corner and ask for diff_crop.
        write_test_png(&file, 1200, 800, [15, 15, 20], Some((60, 50, 100, 80, [0, 200, 120])));
        let r3 = invoke(&dir, "image", json!({ "path": "ui.png", "diff_crop": true }));
        assert!(!r3.is_error, "{}", r3.text);
        assert_eq!(r3.images.len(), 1);
        assert!(r3.text.contains("diff_crop="), "{}", r3.text);
        assert!(r3.structured["sent_width"].as_u64().unwrap() < 400, "{}", r3.text);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn contact_sheet_stitches_multiple_images_into_one_grid() {
        let dir = tmp("img-sheet");
        for i in 1..=6 {
            write_test_png(
                &dir.join(format!("s{i}.png")),
                1440,
                770,
                [(i * 30) as u8, 40, 60],
                None,
            );
        }
        let paths: Vec<String> = (1..=6).map(|i| format!("s{i}.png")).collect();
        let r = invoke(&dir, "image", json!({ "paths": paths }));
        assert!(!r.is_error, "{}", r.text);
        assert_eq!(r.images.len(), 1);
        assert_eq!(r.structured["contact_sheet"], true);
        assert_eq!(r.structured["shown"], 6);
        // 6 x 1440x770 separate is ~8868 tok; 1 contact sheet must be under 2200 tok (>75% savings).
        assert!(r.structured["sent_tokens"].as_u64().unwrap() < 2200, "{}", r.text);
        assert!(r.text.contains("#1 s1.png") && r.text.contains("#6 s6.png"), "{}", r.text);

        // changed_only skips all 6 unchanged tiles and returns 0 images!
        let r2 = invoke(&dir, "image", json!({ "paths": paths, "changed_only": true }));
        assert!(!r2.is_error, "{}", r2.text);
        assert!(r2.images.is_empty(), "{}", r2.text);
        assert_eq!(r2.structured["unchanged"], true);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_full_view_after_a_crop_and_a_sheet_sends_the_picture() {
        let dir = tmp("img-crop-sheet-full");
        for name in ["a.png", "b.png"] {
            write_test_png(&dir.join(name), 1920, 1080, [20, 40, 60], None);
        }
        for args in [json!({ "path": "a.png", "crop": [0, 0, 100, 100] }), json!({ "paths": ["a.png", "b.png"] }), json!({ "path": "a.png", "detail": "full" })] {
            let r = invoke(&dir, "image", args);
            assert!(!r.is_error && r.images.len() == 1, "{}", r.text);
        }
        // Seen whole, it stays seen through another sheet.
        invoke(&dir, "image", json!({ "paths": ["a.png", "b.png"] }));
        let r = invoke(&dir, "image", json!({ "path": "a.png", "detail": "full" }));
        assert!(r.images.is_empty(), "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn portrait_contact_sheets_tight_pack_and_never_bloat_tokens() {
        let dir = tmp("img-portrait-sheet");
        for i in 1..=3 {
            write_test_png(&dir.join(format!("m{i}.png")), 390, 844, [(i * 50) as u8, 30, 80], None);
        }
        for n in [2usize, 3] {
            let paths: Vec<String> = (1..=n).map(|i| format!("m{i}.png")).collect();
            let r = invoke(&dir, "image", json!({ "paths": paths, "fresh": true }));
            assert!(!r.is_error, "{}", r.text);
            let raw = r.structured["raw_tokens"].as_u64().unwrap();
            let sent = r.structured["sent_tokens"].as_u64().unwrap();
            assert!(sent < raw, "{n}-up portrait sheet must save tokens: {sent} >= {raw} ({})", r.text);
            assert!(!r.text.contains("--"), "double minus in {}", r.text);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn transparent_png_composites_alpha_cleanly_over_neutral_bg() {
        let mut rgba = ::image::RgbaImage::from_pixel(32, 32, ::image::Rgba([255, 0, 0, 0]));
        rgba.put_pixel(1, 1, ::image::Rgba([0, 255, 0, 255]));
        let rgb = to_rgb_composited(&DynamicImage::ImageRgba8(rgba));
        assert_eq!(rgb.get_pixel(0, 0).0, ALPHA_BG);
        assert_eq!(rgb.get_pixel(1, 1).0, [0, 255, 0]);
    }

    #[test]
    fn one_pixel_edit_never_false_stubs_and_repeat_crop_and_sheet_guards_work() {
        let dir = tmp("img-review-fixes");
        let file = dir.join("hi.png");
        write_test_png(&file, 1600, 1200, [20, 20, 25], None);

        let r1 = invoke(&dir, "image", json!({ "path": "hi.png" }));
        assert_eq!(r1.images.len(), 1);

        // 1-pixel change at 1600x1200 averages to 0 in a 512px thumb, yet full pixel hash catches it.
        write_test_png(&file, 1600, 1200, [20, 20, 25], Some((100, 100, 1, 1, [24, 24, 29])));
        let r2 = invoke(&dir, "image", json!({ "path": "hi.png" }));
        assert!(!r2.is_error, "{}", r2.text);
        assert_eq!(r2.images.len(), 1, "1-pixel change must not false-stub: {}", r2.text);

        // Repeat explicit crop hits unchanged stub.
        let c1 = invoke(&dir, "image", json!({ "path": "hi.png", "crop": [10, 10, 200, 200] }));
        assert_eq!(c1.images.len(), 1);
        let c2 = invoke(&dir, "image", json!({ "path": "hi.png", "crop": [10, 10, 200, 200] }));
        assert!(c2.images.is_empty() && c2.structured["unchanged"] == true, "repeat crop must stub: {}", c2.text);

        // JSON null offset/limit on `op=read` still auto-routes to image op.
        let rn = invoke(&dir, "read", json!({ "path": "hi.png", "offset": null, "limit": null, "fresh": true }));
        assert!(!rn.is_error && rn.images.len() == 1, "{}", rn.text);

        // A crop of several images is one crop of each; a contact sheet respects a small max_edge.
        let file2 = dir.join("hi2.png");
        write_test_png(&file2, 390, 844, [30, 40, 50], None);
        let file3 = dir.join("hi3.png");
        write_test_png(&file3, 390, 844, [40, 50, 60], None);
        let file4 = dir.join("hi4.png");
        write_test_png(&file4, 390, 844, [50, 60, 70], None);
        let crops = invoke(&dir, "image", json!({ "paths": ["hi.png", "hi2.png"], "crop": [0, 0, 50, 50], "fresh": true }));
        assert!(!crops.is_error && crops.images.len() == 2, "{}", crops.text);
        let small = invoke(&dir, "image", json!({ "paths": ["hi.png", "hi2.png", "hi3.png", "hi4.png"], "max_edge": 768, "fresh": true }));
        assert!(!small.is_error, "{}", small.text);
        assert!(small.structured["sent_height"].as_u64().unwrap() <= 768, "small max_edge must bound sheet height: {}", small.text);

        let _ = fs::remove_dir_all(&dir);
    }
}
