use anyhow::{Context, Result};
use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Default sprite sheet grid (shared concept with frontend idle first-cell)
#[allow(non_upper_case_globals)]
pub const sprite_grid_cols: u32 = 10;
#[allow(non_upper_case_globals)]
pub const sprite_grid_rows: u32 = 10;
#[allow(non_upper_case_globals)]
pub const sprite_cell_width: u32 = 160;
#[allow(non_upper_case_globals)]
pub const sprite_cell_height: u32 = 90;

/// Short timeout for single-frame cover extract / ffprobe / availability probes
#[allow(non_upper_case_globals)]
pub const ffmpeg_short_timeout: Duration = Duration::from_secs(30);

/// Long timeout for 10x10 sprite sheet generation (must not use the cover timeout)
#[allow(non_upper_case_globals)]
pub const ffmpeg_sprite_timeout: Duration = Duration::from_secs(600);

#[allow(non_upper_case_globals)]
const ffmpeg_poll_interval: Duration = Duration::from_millis(100);

pub async fn generate_thumbnail(
    video_path: &Path,
    output_path: &Path,
    timestamp: Option<f64>,
) -> Result<()> {
    generate_thumbnail_blocking(video_path, output_path, timestamp)
}

/// Preferred seek for a scan cover frame: `min(1.0, duration * 0.1)`.
/// Unknown / non-positive duration falls back to `0.0`.
pub fn cover_seek_timestamp(duration: Option<f64>) -> f64 {
    match duration {
        Some(d) if d.is_finite() && d > 0.0 => 1.0_f64.min(d * 0.1).max(0.0),
        _ => 0.0,
    }
}

/// Sync single-frame thumbnail for scan / pipeline worker threads.
/// When `timestamp` is `None`, duration is probed and seek is clamped; extract
/// failure at that seek retries at `0.0`.
pub fn generate_thumbnail_blocking(
    video_path: &Path,
    output_path: &Path,
    timestamp: Option<f64>,
) -> Result<()> {
    let primary = match timestamp {
        Some(t) => t.max(0.0),
        None => {
            let duration = get_video_duration(video_path).ok();
            cover_seek_timestamp(duration)
        }
    };

    match extract_single_frame(video_path, output_path, primary) {
        Ok(()) => Ok(()),
        Err(first_err) if primary > 0.0 => {
            extract_single_frame(video_path, output_path, 0.0).map_err(|retry_err| {
                anyhow::anyhow!(
                    "cover extract failed at {primary:.3}s ({first_err:#}); retry at 0s: {retry_err:#}"
                )
            })
        }
        Err(e) => Err(e),
    }
}

fn extract_single_frame(video_path: &Path, output_path: &Path, timestamp: f64) -> Result<()> {
    let timestamp_str = format!("{:.2}", timestamp.max(0.0));
    let output = run_command_with_timeout(
        "ffmpeg",
        [
            OsStr::new("-hide_banner"),
            OsStr::new("-loglevel"),
            OsStr::new("error"),
            OsStr::new("-ss"),
            OsStr::new(timestamp_str.as_str()),
            OsStr::new("-i"),
            video_path.as_os_str(),
            OsStr::new("-frames:v"),
            OsStr::new("1"),
            OsStr::new("-y"),
            output_path.as_os_str(),
        ],
        ffmpeg_short_timeout,
    )
    .with_context(|| "Failed to execute ffmpeg")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("FFmpeg failed: {}", stderr);
    }

    Ok(())
}

pub async fn generate_sprite_sheet(
    video_path: &Path,
    output_path: &Path,
    grid_size: (u32, u32),
) -> Result<String> {
    generate_sprite_sheet_blocking(video_path, output_path, grid_size)
}

/// Sync sprite sheet generation for watcher / pipeline worker threads
pub fn generate_sprite_sheet_blocking(
    video_path: &Path,
    output_path: &Path,
    grid_size: (u32, u32),
) -> Result<String> {
    let (cols, rows) = grid_size;
    let total_frames = cols * rows;

    let duration = get_video_duration(video_path)?;
    let fps = total_frames as f64 / duration;

    let filter = format!(
        "fps={},scale={}:{},tile={}x{}",
        fps, sprite_cell_width, sprite_cell_height, cols, rows
    );
    let frames_arg = total_frames.to_string();

    let output = run_command_with_timeout(
        "ffmpeg",
        [
            OsStr::new("-hide_banner"),
            OsStr::new("-loglevel"),
            OsStr::new("error"),
            OsStr::new("-i"),
            video_path.as_os_str(),
            OsStr::new("-vf"),
            OsStr::new(filter.as_str()),
            OsStr::new("-frames:v"),
            OsStr::new(frames_arg.as_str()),
            OsStr::new("-y"),
            output_path.as_os_str(),
        ],
        ffmpeg_sprite_timeout,
    )
    .with_context(|| "Failed to execute ffmpeg for sprite sheet")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("FFmpeg sprite sheet generation failed: {}", stderr);
    }

    let vtt_path = output_path.with_extension("vtt");
    generate_vtt_file(&vtt_path, output_path, grid_size, duration)?;

    path_to_utf8_string(&vtt_path)
}

pub fn get_video_duration(video_path: &Path) -> Result<f64> {
    let output = run_command_with_timeout(
        "ffprobe",
        [
            OsStr::new("-v"),
            OsStr::new("error"),
            OsStr::new("-show_entries"),
            OsStr::new("format=duration"),
            OsStr::new("-of"),
            OsStr::new("default=noprint_wrappers=1:nokey=1"),
            video_path.as_os_str(),
        ],
        ffmpeg_short_timeout,
    )
    .with_context(|| "Failed to execute ffprobe")?;

    if !output.status.success() {
        anyhow::bail!("ffprobe failed to get video duration");
    }

    let duration_str = String::from_utf8_lossy(&output.stdout);
    let duration = duration_str
        .trim()
        .parse::<f64>()
        .with_context(|| format!("Failed to parse duration: {}", duration_str))?;

    Ok(duration)
}

/// Extract a single scaled frame at `timestamp` seconds (accurate seek).
pub fn extract_frame_at(
    video_path: &Path,
    output_path: &Path,
    timestamp: f64,
    width: u32,
) -> Result<()> {
    let timestamp_str = format!("{:.3}", timestamp.max(0.0));
    let scale = format!("scale={}:-1", width);

    let output = run_command_with_timeout(
        "ffmpeg",
        [
            OsStr::new("-hide_banner"),
            OsStr::new("-loglevel"),
            OsStr::new("error"),
            OsStr::new("-ss"),
            OsStr::new(timestamp_str.as_str()),
            OsStr::new("-i"),
            video_path.as_os_str(),
            OsStr::new("-frames:v"),
            OsStr::new("1"),
            OsStr::new("-vf"),
            OsStr::new(scale.as_str()),
            OsStr::new("-y"),
            output_path.as_os_str(),
        ],
        ffmpeg_short_timeout,
    )
    .with_context(|| "Failed to execute ffmpeg for frame extract")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("FFmpeg frame extract failed: {}", stderr);
    }

    Ok(())
}

fn generate_vtt_file(
    vtt_path: &Path,
    sprite_path: &Path,
    grid_size: (u32, u32),
    duration: f64,
) -> Result<()> {
    let (cols, rows) = grid_size;
    let total_frames = cols * rows;
    let frame_duration = duration / total_frames as f64;
    let sprite_width = sprite_cell_width;
    let sprite_height = sprite_cell_height;

    let sprite_filename = sprite_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("sprite.jpg");

    let mut vtt_content = "WEBVTT\n\n".to_string();

    for i in 0..total_frames {
        let start_time = i as f64 * frame_duration;
        let end_time = (i + 1) as f64 * frame_duration;

        let col = i % cols;
        let row = i / cols;

        let x = col * sprite_width;
        let y = row * sprite_height;

        vtt_content.push_str(&format!(
            "{:02}:{:02}:{:02}.{:03} --> {:02}:{:02}:{:02}.{:03}\n",
            (start_time as u32) / 3600,
            ((start_time as u32) % 3600) / 60,
            (start_time as u32) % 60,
            ((start_time * 1000.0) as u32) % 1000,
            (end_time as u32) / 3600,
            ((end_time as u32) % 3600) / 60,
            (end_time as u32) % 60,
            ((end_time * 1000.0) as u32) % 1000,
        ));

        vtt_content.push_str(&format!(
            "{}#xywh={},{},{},{}\n\n",
            sprite_filename, x, y, sprite_width, sprite_height
        ));
    }

    std::fs::write(vtt_path, vtt_content)
        .with_context(|| format!("Failed to write VTT file: {:?}", vtt_path))?;

    Ok(())
}

pub fn check_ffmpeg_available() -> bool {
    run_command_with_timeout(
        "ffmpeg",
        [OsStr::new("-hide_banner"), OsStr::new("-version")],
        ffmpeg_short_timeout,
    )
    .map(|o| o.status.success())
    .unwrap_or(false)
}

fn path_to_utf8_string(path: &Path) -> Result<String> {
    path.to_str()
        .map(|s| s.to_string())
        .ok_or_else(|| anyhow::anyhow!("path is not valid utf-8: {:?}", path))
}

/// Run an external command and kill it if it exceeds `timeout`.
fn run_command_with_timeout<I, S>(program: &str, args: I, timeout: Duration) -> Result<Output>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    use std::io::Read;

    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("Failed to spawn {program}"))?;

    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    anyhow::bail!("{program} timed out after {}s", timeout.as_secs());
                }
                thread::sleep(ffmpeg_poll_interval);
            }
            Err(e) => {
                let _ = child.kill();
                anyhow::bail!("{program} wait failed: {e}");
            }
        }
    }

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    if let Some(mut out) = child.stdout.take() {
        out.read_to_end(&mut stdout)
            .with_context(|| format!("Failed to read {program} stdout"))?;
    }
    if let Some(mut err) = child.stderr.take() {
        err.read_to_end(&mut stderr)
            .with_context(|| format!("Failed to read {program} stderr"))?;
    }
    let status = child
        .wait()
        .with_context(|| format!("Failed to reap {program}"))?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_seek_clamps_to_ten_percent_or_one_second() {
        assert_eq!(cover_seek_timestamp(None), 0.0);
        assert_eq!(cover_seek_timestamp(Some(0.0)), 0.0);
        assert_eq!(cover_seek_timestamp(Some(-1.0)), 0.0);
        assert_eq!(cover_seek_timestamp(Some(f64::NAN)), 0.0);
        assert!((cover_seek_timestamp(Some(2.0)) - 0.2).abs() < 1e-9);
        assert!((cover_seek_timestamp(Some(5.0)) - 0.5).abs() < 1e-9);
        assert!((cover_seek_timestamp(Some(20.0)) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn sprite_timeout_is_not_the_short_cover_timeout() {
        assert_eq!(ffmpeg_short_timeout, Duration::from_secs(30));
        assert_eq!(ffmpeg_sprite_timeout, Duration::from_secs(600));
        assert!(
            ffmpeg_sprite_timeout > ffmpeg_short_timeout,
            "sprite must not inherit the 30s cover timeout"
        );
        // generate_sprite_sheet_blocking must pass ffmpeg_sprite_timeout
        // generate_thumbnail / get_video_duration must pass ffmpeg_short_timeout
        assert_ne!(
            ffmpeg_sprite_timeout, ffmpeg_short_timeout,
            "sprite and cover timeouts must stay distinct"
        );
    }
}
