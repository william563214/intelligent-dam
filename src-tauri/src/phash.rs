//! Video perceptual hash (phash) aligned with Stash / StashDB.
//!
//! Algorithm (same structure as stashapp/stash `videophash`):
//! 1. Sample 25 frames between 5% and 95% of duration via ffmpeg
//! 2. Scale each frame to 160x160 and tile into a 5x5 sprite
//! 3. Compute a 64-bit DCT perceptual hash (goimagehash-style) on the sprite
//!
//! Stored as lowercase hex (`{:016x}`) for StashDB `?phash=` lookups.
//! Frame extraction failure must not abort import callers should treat Err as skip.
//!
//! # Near-duplicate policy (issue #38)
//!
//! Hamming distance on the 64-bit value:
//! - **distance == 0** (exact phash): auto-skip provisional row + PathSuppress (unchanged)
//! - **1..=threshold**: mark **suspected duplicate** (疑似重複); keep both rows; no
//!   auto-skip / move / delete — frontend confirms or ignores
//! - **> threshold**: treat as distinct
//!
//! Default threshold is **4** (was 8 / Stash-style). The 25-frame sprite already
//! aggregates multi-frame signal; false positives at ≤8 were mostly threshold
//! looseness rather than single-frame weakness. Override via Settings
//! (`nearPhashMaxDistance`) or env `IDAM_NEAR_PHASH_MAX_DISTANCE` (env wins).

use anyhow::{bail, Context, Result};
use image::{imageops, DynamicImage, GenericImageView, GrayImage, ImageBuffer, Luma, Rgba};
use std::fs;
use std::path::{Path, PathBuf};

use crate::ffmpeg;

#[allow(non_upper_case_globals)]
const screenshot_size: u32 = 160;
#[allow(non_upper_case_globals)]
const sprite_columns: u32 = 5;
#[allow(non_upper_case_globals)]
const sprite_rows: u32 = 5;
#[allow(non_upper_case_globals)]
const dct_size: usize = 64;
#[allow(non_upper_case_globals)]
const hash_size: usize = 8;

/// Default max Hamming distance for near / suspected matches (issue #38).
#[allow(non_upper_case_globals)]
pub const default_near_phash_max_distance: u32 = 4;

/// Inclusive upper bound for near-phash threshold (settings / env).
#[allow(non_upper_case_globals)]
pub const max_near_phash_max_distance: u32 = 32;

#[allow(non_upper_case_globals)]
pub const env_near_phash_max_distance: &str = "IDAM_NEAR_PHASH_MAX_DISTANCE";

/// Classification of a Hamming distance against the configured threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhashMatchKind {
    /// Identical 64-bit phash — auto-handled as duplicate.
    Exact,
    /// Within threshold but not identical — suspected only.
    Suspected,
    /// Beyond threshold — distinct clips.
    Distinct,
}

/// Clamp threshold into `0..=max_near_phash_max_distance`.
pub fn clamp_near_phash_max_distance(value: u32) -> u32 {
    value.min(max_near_phash_max_distance)
}

/// Parse env override; invalid values warn and are ignored.
pub fn parse_env_near_phash_max_distance() -> Option<u32> {
    parse_near_phash_env_value(read_env_near_phash_max_distance().as_deref())
}

/// Pure env parse for tests (no process env). Warns via eprintln on invalid.
pub fn parse_near_phash_env_value(env_value: Option<&str>) -> Option<u32> {
    let raw = env_value.map(str::trim).filter(|s| !s.is_empty())?;
    match raw.parse::<u32>() {
        Ok(v) => {
            let clamped = clamp_near_phash_max_distance(v);
            if clamped != v {
                eprintln!(
                    "warn: {env_near_phash_max_distance}={v} exceeds max {max_near_phash_max_distance}; using {clamped}"
                );
            }
            Some(clamped)
        }
        Err(_) => {
            eprintln!(
                "warn: invalid {env_near_phash_max_distance}={raw:?}; ignoring env override"
            );
            None
        }
    }
}

/// Resolve effective threshold: env override → settings → default 4.
pub fn resolve_near_phash_max_distance(settings_value: Option<u32>) -> u32 {
    resolve_near_phash_max_distance_from(
        settings_value,
        read_env_near_phash_max_distance().as_deref(),
    )
}

/// Pure resolver for tests (inject env string; no process env mutation).
pub fn resolve_near_phash_max_distance_from(
    settings_value: Option<u32>,
    env_value: Option<&str>,
) -> u32 {
    parse_near_phash_env_value(env_value)
        .or_else(|| settings_value.map(clamp_near_phash_max_distance))
        .unwrap_or(default_near_phash_max_distance)
}

fn read_env_near_phash_max_distance() -> Option<String> {
    std::env::var(env_near_phash_max_distance).ok()
}

/// Classify distance relative to `max_distance`.
pub fn classify_phash_distance(distance: u32, max_distance: u32) -> PhashMatchKind {
    if distance == 0 {
        PhashMatchKind::Exact
    } else if distance <= max_distance {
        PhashMatchKind::Suspected
    } else {
        PhashMatchKind::Distinct
    }
}

/// Parse a 16-char hex phash into a u64. Accepts optional `0x` prefix.
pub fn parse_phash_hex(hex: &str) -> Option<u64> {
    let trimmed = hex.trim();
    if trimmed.is_empty() {
        return None;
    }
    let body = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    if body.len() != 16 || !body.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(body, 16).ok()
}

/// Bitwise Hamming distance between two 64-bit hashes.
pub fn hamming_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// True when distance is within the near / suspected threshold (includes exact).
#[cfg(test)]
fn is_near_duplicate_with(a: u64, b: u64, max_distance: u32) -> bool {
    hamming_distance(a, b) <= max_distance
}

/// Compare two hex phash strings. Returns None if either fails to parse.
#[cfg(test)]
fn hex_hamming_distance(a: &str, b: &str) -> Option<u32> {
    let left = parse_phash_hex(a)?;
    let right = parse_phash_hex(b)?;
    Some(hamming_distance(left, right))
}

/// Compute a Stash-style video phash for `file_path`.
pub fn calculate_video_phash(file_path: &Path) -> Result<String> {
    if !ffmpeg::check_ffmpeg_available() {
        bail!("ffmpeg is not available");
    }

    let duration = ffmpeg::get_video_duration(file_path)
        .with_context(|| format!("ffprobe duration failed for {:?}", file_path))?;

    if duration <= 0.0 || !duration.is_finite() {
        bail!("invalid video duration: {}", duration);
    }

    let work_dir = make_work_dir(file_path)?;
    let result = (|| {
        let frames = extract_sprite_frames(file_path, duration, &work_dir)?;
        let sprite = combine_sprite(&frames)?;
        let hash = perception_hash(&sprite);
        Ok(format!("{:016x}", hash))
    })();

    let _ = fs::remove_dir_all(&work_dir);
    result
}

fn make_work_dir(file_path: &Path) -> Result<PathBuf> {
    let stem = file_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("video");
    let unique = format!(
        "idam-phash-{}-{}",
        stem,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    let dir = std::env::temp_dir().join(unique);
    fs::create_dir_all(&dir).with_context(|| format!("create temp dir {:?}", dir))?;
    Ok(dir)
}

fn extract_sprite_frames(
    file_path: &Path,
    duration: f64,
    work_dir: &Path,
) -> Result<Vec<DynamicImage>> {
    let chunk_count = (sprite_columns * sprite_rows) as usize;
    let offset = 0.05 * duration;
    let step_size = (0.9 * duration) / chunk_count as f64;

    let mut frames = Vec::with_capacity(chunk_count);
    for i in 0..chunk_count {
        let time = offset + (i as f64) * step_size;
        let out = work_dir.join(format!("frame_{:02}.png", i));
        ffmpeg::extract_frame_at(file_path, &out, time, screenshot_size)
            .with_context(|| format!("extract frame {} at {:.3}s from {:?}", i, time, file_path))?;

        let img = image::open(&out)
            .with_context(|| format!("decode extracted frame {:?}", out))?;
        frames.push(img);
    }
    Ok(frames)
}

fn combine_sprite(frames: &[DynamicImage]) -> Result<DynamicImage> {
    if frames.is_empty() {
        bail!("no frames for sprite");
    }
    let (width, height) = frames[0].dimensions();
    let canvas_w = width * sprite_columns;
    let canvas_h = height * sprite_rows;
    let mut canvas: ImageBuffer<Rgba<u8>, Vec<u8>> =
        ImageBuffer::from_pixel(canvas_w, canvas_h, Rgba([0, 0, 0, 255]));

    for (index, frame) in frames.iter().enumerate() {
        let col = (index as u32) % sprite_columns;
        let row = (index as u32) / sprite_columns;
        let x = (col * width) as i64;
        let y = (row * height) as i64;
        imageops::replace(&mut canvas, &frame.to_rgba8(), x, y);
    }

    Ok(DynamicImage::ImageRgba8(canvas))
}

/// goimagehash-style PerceptionHash: 64x64 gray, DCT, top-left 8x8 vs median.
pub fn perception_hash(img: &DynamicImage) -> u64 {
    let resized = img.resize_exact(
        dct_size as u32,
        dct_size as u32,
        imageops::FilterType::Triangle,
    );
    let gray: GrayImage = resized.to_luma8();

    let mut pixels = vec![0.0_f64; dct_size * dct_size];
    for (i, Luma([v])) in gray.pixels().enumerate() {
        pixels[i] = f64::from(*v);
    }

    let low = dct2d_lowfreq(&pixels, dct_size, hash_size);
    let median = median_f64(&low);

    let mut hash: u64 = 0;
    for (idx, p) in low.iter().enumerate() {
        if *p > median {
            // MSB-first bit packing matches goimagehash leftShiftSet(64 - idx - 1)
            hash |= 1u64 << (63 - idx);
        }
    }
    hash
}

/// Separable DCT-II then keep the top-left `hash_n x hash_n` coefficients (row-major).
fn dct2d_lowfreq(input: &[f64], n: usize, hash_n: usize) -> Vec<f64> {
    // Row-wise DCT
    let mut rows = vec![0.0_f64; n * n];
    let mut buf = vec![0.0_f64; n];
    for y in 0..n {
        let row = &input[y * n..(y + 1) * n];
        dct1d(row, &mut buf);
        rows[y * n..(y + 1) * n].copy_from_slice(&buf);
    }

    // Column-wise DCT, only first hash_n columns needed for low-freq block
    let mut out = vec![0.0_f64; hash_n * hash_n];
    let mut col_in = vec![0.0_f64; n];
    let mut col_out = vec![0.0_f64; n];
    for x in 0..hash_n {
        for y in 0..n {
            col_in[y] = rows[y * n + x];
        }
        dct1d(&col_in, &mut col_out);
        for y in 0..hash_n {
            out[y * hash_n + x] = col_out[y];
        }
    }
    out
}

/// Unscaled DCT-II: X[k] = sum_n x[n] * cos(pi/N * (n+0.5) * k)
fn dct1d(input: &[f64], output: &mut [f64]) {
    let n = input.len();
    let pi_n = std::f64::consts::PI / n as f64;
    for (k, slot) in output.iter_mut().enumerate().take(n) {
        let mut sum = 0.0;
        for (n_idx, &x) in input.iter().enumerate() {
            sum += x * ((n_idx as f64 + 0.5) * k as f64 * pi_n).cos();
        }
        *slot = sum;
    }
}

fn median_f64(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 0 {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    } else {
        sorted[mid]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};
    use std::process::Command;

    fn ffmpeg_command() -> Command {
        let mut cmd = Command::new("ffmpeg");
        // Match ffmpeg.rs: pin cwd so Windows Chocolatey shim survives parallel chdir tests
        let _ = cmd.current_dir(std::env::temp_dir());
        cmd
    }

    fn solid_image(color: [u8; 3], w: u32, h: u32) -> DynamicImage {
        let img = RgbImage::from_fn(w, h, |_, _| Rgb(color));
        DynamicImage::ImageRgb8(img)
    }

    #[test]
    fn perception_hash_is_stable_for_same_image() {
        let img = solid_image([40, 80, 120], 320, 240);
        let a = perception_hash(&img);
        let b = perception_hash(&img);
        assert_eq!(a, b);
        assert_ne!(format!("{:016x}", a), "0000000000000000");
    }

    #[test]
    fn perception_hash_differs_for_unlike_images() {
        let dark = perception_hash(&solid_image([10, 10, 10], 200, 200));
        let bright = perception_hash(&solid_image([240, 240, 240], 200, 200));
        let mut left = RgbImage::new(128, 128);
        let mut right = RgbImage::new(128, 128);
        for y in 0..128 {
            for x in 0..128 {
                left.put_pixel(x, y, Rgb([(x as u8).wrapping_mul(3), y as u8, 50]));
                right.put_pixel(x, y, Rgb([y as u8, (x as u8).wrapping_mul(5), 200]));
            }
        }
        let h1 = perception_hash(&DynamicImage::ImageRgb8(left));
        let h2 = perception_hash(&DynamicImage::ImageRgb8(right));
        assert_ne!(h1, h2);
        let _ = (dark, bright);
    }

    #[test]
    fn calculate_video_phash_on_synthetic_clip() {
        if !ffmpeg::check_ffmpeg_available() {
            eprintln!("skip: ffmpeg unavailable");
            return;
        }

        let dir = std::env::temp_dir().join(format!(
            "idam-phash-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("mkdir");
        let video = dir.join("clip.mp4");

        let status = ffmpeg_command()
            .args([
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=320x240:rate=10",
                "-t",
                "2",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-y",
            ])
            .arg(&video)
            .status()
            .expect("spawn ffmpeg");
        assert!(status.success(), "ffmpeg failed to create test clip");

        let hash = calculate_video_phash(&video).expect("phash");
        assert_eq!(hash.len(), 16);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));

        let hash2 = calculate_video_phash(&video).expect("phash again");
        assert_eq!(hash, hash2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn calculate_video_phash_fails_on_missing_file() {
        let missing = PathBuf::from("/tmp/definitely-missing-idam-phash-xyz.mp4");
        let err = calculate_video_phash(&missing).expect_err("should fail");
        let msg = format!("{:#}", err);
        assert!(!msg.is_empty());
    }

    #[test]
    fn hamming_distance_counts_bit_differences() {
        assert_eq!(hamming_distance(0, 0), 0);
        assert_eq!(hamming_distance(0b1111, 0b0000), 4);
        assert_eq!(hamming_distance(0xffff_ffff_ffff_ffff, 0), 64);
        let a = 0x0123_4567_89ab_cdef;
        assert_eq!(hamming_distance(a, a), 0);
        assert_eq!(hamming_distance(a, a ^ 0b111), 3);
    }

    #[test]
    fn parse_phash_hex_accepts_16_hex_digits() {
        assert_eq!(
            parse_phash_hex("0123456789abcdef"),
            Some(0x0123_4567_89ab_cdef)
        );
        assert_eq!(
            parse_phash_hex("0x0123456789ABCDEF"),
            Some(0x0123_4567_89ab_cdef)
        );
        assert!(parse_phash_hex("short").is_none());
        assert!(parse_phash_hex("").is_none());
        assert!(parse_phash_hex("gggggggggggggggg").is_none());
    }

    #[test]
    fn near_duplicate_threshold_defaults_to_four() {
        assert_eq!(default_near_phash_max_distance, 4);
        assert_eq!(
            resolve_near_phash_max_distance_from(None, None),
            default_near_phash_max_distance
        );
        let base = 0u64;
        // Flip 4 bits → still near under default
        let near = 0b1111u64;
        assert!(is_near_duplicate_with(base, near, 4));
        assert_eq!(
            classify_phash_distance(4, 4),
            PhashMatchKind::Suspected
        );
        // Flip 5 bits → not near under default
        let far = 0b1_1111u64;
        assert!(!is_near_duplicate_with(base, far, 4));
        assert_eq!(
            classify_phash_distance(5, 4),
            PhashMatchKind::Distinct
        );
        assert_eq!(
            classify_phash_distance(0, 4),
            PhashMatchKind::Exact
        );
        assert_eq!(
            hex_hamming_distance("0000000000000000", "000000000000000f"),
            Some(4)
        );
        assert_eq!(
            hex_hamming_distance("0000000000000000", "000000000000001f"),
            Some(5)
        );
    }

    #[test]
    fn resolve_prefers_env_over_settings_without_process_env() {
        assert_eq!(
            resolve_near_phash_max_distance_from(Some(8), Some("2")),
            2
        );
        assert_eq!(
            resolve_near_phash_max_distance_from(Some(8), None),
            8
        );
        assert_eq!(
            resolve_near_phash_max_distance_from(Some(8), Some("not-a-number")),
            8
        );
        assert_eq!(
            resolve_near_phash_max_distance_from(None, Some("3")),
            3
        );
        assert_eq!(
            resolve_near_phash_max_distance_from(None, Some("99")),
            max_near_phash_max_distance
        );
    }

    #[test]
    fn identical_reencoded_different_clip_synthetic_hashes() {
        // Pure classify smoke (no ffmpeg). Real fixture distances live in
        // near_phash_threshold_validated_with_ffmpeg_fixtures (issue #56).
        assert_eq!(
            classify_phash_distance(0, default_near_phash_max_distance),
            PhashMatchKind::Exact
        );
        assert_eq!(
            classify_phash_distance(2, default_near_phash_max_distance),
            PhashMatchKind::Suspected
        );
        assert_eq!(
            classify_phash_distance(12, default_near_phash_max_distance),
            PhashMatchKind::Distinct
        );
    }

    /// Issue #56: generate real lavfi fixtures at runtime and measure Hamming
    /// distances through `calculate_video_phash` + `classify_phash_distance`.
    ///
    /// Measured distances (Ubuntu ffmpeg 6.1.1 libx264, 2026-12-12):
    /// - remux (mp4→mkv stream copy): 0 → Exact
    /// - re-encode (CRF 18→28): 2 → Suspected
    /// - scaled (1280x720→640x360): 0 → Exact
    /// - distinct source (testsrc vs smptebars): 38 → Distinct
    ///
    /// Default threshold 4 remains reasonable: same-content remux/scale stay
    /// Exact, CRF re-encode lands as Suspected (2 ≤ 4), and a different lavfi
    /// source is Distinct (38 > 4). No media files are committed; fixtures live
    /// only under temp_dir.
    #[test]
    fn near_phash_threshold_validated_with_ffmpeg_fixtures() {
        if !ffmpeg::check_ffmpeg_available() {
            eprintln!("skip: ffmpeg unavailable (issue #56 fixture test)");
            return;
        }

        let dir = std::env::temp_dir().join(format!(
            "idam-near-phash-fixtures-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        if let Err(e) = fs::create_dir_all(&dir) {
            eprintln!("skip: cannot create fixture dir {:?}: {e}", dir);
            return;
        }

        let reference = dir.join("reference.mp4");
        let remuxed = dir.join("remuxed.mkv");
        let reencoded = dir.join("reencoded.mp4");
        let scaled = dir.join("scaled.mp4");
        let distinct = dir.join("distinct.mp4");

        let ok = generate_near_phash_fixtures(
            &reference,
            &remuxed,
            &reencoded,
            &scaled,
            &distinct,
        );
        if !ok {
            let _ = fs::remove_dir_all(&dir);
            eprintln!("skip: ffmpeg fixture generation failed (issue #56)");
            return;
        }

        let hash_reference = match calculate_video_phash(&reference) {
            Ok(h) => h,
            Err(e) => {
                let _ = fs::remove_dir_all(&dir);
                panic!("phash reference failed: {e:#}");
            }
        };
        let hash_remuxed = calculate_video_phash(&remuxed).expect("phash remuxed");
        let hash_reencoded = calculate_video_phash(&reencoded).expect("phash reencoded");
        let hash_scaled = calculate_video_phash(&scaled).expect("phash scaled");
        let hash_distinct = calculate_video_phash(&distinct).expect("phash distinct");

        let dist_remux = hex_hamming_distance(&hash_reference, &hash_remuxed)
            .expect("parse remux hashes");
        let dist_reencode = hex_hamming_distance(&hash_reference, &hash_reencoded)
            .expect("parse reencode hashes");
        let dist_scaled = hex_hamming_distance(&hash_reference, &hash_scaled)
            .expect("parse scaled hashes");
        let dist_distinct = hex_hamming_distance(&hash_reference, &hash_distinct)
            .expect("parse distinct hashes");

        eprintln!(
            "issue #56 measured phash distances: remux={dist_remux} reencode={dist_reencode} scaled={dist_scaled} distinct={dist_distinct} (threshold={default_near_phash_max_distance})"
        );
        eprintln!(
            "issue #56 hashes: ref={hash_reference} remux={hash_remuxed} reencode={hash_reencoded} scaled={hash_scaled} distinct={hash_distinct}"
        );

        let threshold = default_near_phash_max_distance;

        // Same content after remux / CRF change / scale should stay within threshold.
        // Empirically these land at Exact (0) on lavfi testsrc; allow Suspected too.
        assert!(
            dist_remux <= threshold,
            "remux distance {dist_remux} exceeds threshold {threshold}"
        );
        assert_ne!(
            classify_phash_distance(dist_remux, threshold),
            PhashMatchKind::Distinct,
            "remux should not be Distinct"
        );

        assert!(
            dist_reencode <= threshold,
            "re-encode distance {dist_reencode} exceeds threshold {threshold}"
        );
        assert_ne!(
            classify_phash_distance(dist_reencode, threshold),
            PhashMatchKind::Distinct,
            "re-encode should not be Distinct"
        );

        assert!(
            dist_scaled <= threshold,
            "scaled distance {dist_scaled} exceeds threshold {threshold}"
        );
        assert_ne!(
            classify_phash_distance(dist_scaled, threshold),
            PhashMatchKind::Distinct,
            "scaled should not be Distinct"
        );

        // Different lavfi source must fall outside the default near-phash band.
        assert!(
            dist_distinct > threshold,
            "distinct distance {dist_distinct} should exceed threshold {threshold}"
        );
        assert_eq!(
            classify_phash_distance(dist_distinct, threshold),
            PhashMatchKind::Distinct
        );

        let _ = fs::remove_dir_all(&dir);
    }

    /// Build reference / remux / re-encode / scaled / distinct clips. Returns false
    /// when ffmpeg cannot be spawned or a generation step fails (caller skips).
    fn generate_near_phash_fixtures(
        reference: &Path,
        remuxed: &Path,
        reencoded: &Path,
        scaled: &Path,
        distinct: &Path,
    ) -> bool {
        // Reference: 1280x720 testsrc, CRF 18, short clip for 25-frame sampling.
        if !run_ffmpeg_fixture(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=1280x720:rate=10",
            "-t",
            "3",
            "-c:v",
            "libx264",
            "-crf",
            "18",
            "-pix_fmt",
            "yuv420p",
            "-y",
        ], reference) {
            return false;
        }

        // Remux: container change only (mp4 → mkv stream copy).
        if !run_ffmpeg_fixture(
            &["-i", path_arg(reference), "-c", "copy", "-y"],
            remuxed,
        ) {
            return false;
        }

        // Re-encode: same pixels timeline, higher CRF.
        if !run_ffmpeg_fixture(
            &[
                "-i",
                path_arg(reference),
                "-c:v",
                "libx264",
                "-crf",
                "28",
                "-pix_fmt",
                "yuv420p",
                "-y",
            ],
            reencoded,
        ) {
            return false;
        }

        // Scaled: half resolution re-encode.
        if !run_ffmpeg_fixture(
            &[
                "-i",
                path_arg(reference),
                "-vf",
                "scale=640:360",
                "-c:v",
                "libx264",
                "-crf",
                "23",
                "-pix_fmt",
                "yuv420p",
                "-y",
            ],
            scaled,
        ) {
            return false;
        }

        // Distinct source: different lavfi pattern (smptebars).
        if !run_ffmpeg_fixture(
            &[
                "-f",
                "lavfi",
                "-i",
                "smptebars=size=1280x720:rate=10",
                "-t",
                "3",
                "-c:v",
                "libx264",
                "-crf",
                "18",
                "-pix_fmt",
                "yuv420p",
                "-y",
            ],
            distinct,
        ) {
            return false;
        }

        true
    }

    fn path_arg(path: &Path) -> &str {
        path.to_str().expect("fixture path must be utf-8")
    }

    fn run_ffmpeg_fixture(args_before_out: &[&str], output: &Path) -> bool {
        let mut cmd = ffmpeg_command();
        cmd.args(args_before_out).arg(output);
        match cmd.status() {
            Ok(status) if status.success() => true,
            Ok(status) => {
                eprintln!(
                    "ffmpeg fixture failed for {:?}: exit {:?}",
                    output,
                    status.code()
                );
                false
            }
            Err(e) => {
                eprintln!("ffmpeg spawn failed for {:?}: {e}", output);
                false
            }
        }
    }
}
