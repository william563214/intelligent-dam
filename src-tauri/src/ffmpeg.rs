use anyhow::{Context, Result};
use serde::Deserialize;
use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// Typed failure from [`run_command_with_timeout`] (shared by cover / sprite / probe)
#[derive(Debug, thiserror::Error)]
pub enum ExternalCommandError {
    #[error("Failed to spawn {program}: {source}")]
    Spawn {
        program: String,
        #[source]
        source: io::Error,
    },
    #[error("{program} timed out after {secs}s")]
    TimedOut { program: String, secs: u64 },
    #[error("{program} wait failed: {source}")]
    Wait {
        program: String,
        #[source]
        source: io::Error,
    },
    #[error("Failed to read {program} {stream}: {source}")]
    PipeIo {
        program: String,
        stream: &'static str,
        #[source]
        source: io::Error,
    },
}

/// Typed ffprobe probe failure (#130) — classify without string matching
#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error(transparent)]
    Command(#[from] ExternalCommandError),
    #[error("ffprobe failed: {0}")]
    NonZeroExit(String),
    #[error("Failed to parse ffprobe JSON")]
    Parse(#[from] serde_json::Error),
}

impl ProbeError {
    /// Only spawn failures mean the tool itself is missing / unusable
    pub fn is_tool_unavailable(&self) -> bool {
        matches!(self, ProbeError::Command(ExternalCommandError::Spawn { .. }))
    }

    #[allow(dead_code)]
    pub fn is_timed_out(&self) -> bool {
        matches!(
            self,
            ProbeError::Command(ExternalCommandError::TimedOut { .. })
        )
    }
}

/// Default sprite sheet grid (medium density / frontend idle first-cell)
#[allow(non_upper_case_globals)]
pub const sprite_grid_cols: u32 = 10;
#[allow(non_upper_case_globals)]
pub const sprite_grid_rows: u32 = 10;

/// Resolve sprite grid from settings density; single source is `ThumbnailDensity::sprite_grid` (#75)
pub fn sprite_grid_from_density(density: crate::settings::ThumbnailDensity) -> (u32, u32) {
    let grid = density.sprite_grid();
    // Keep exported medium constants aligned with ThumbnailDensity::Medium
    if density == crate::settings::ThumbnailDensity::Medium {
        debug_assert_eq!(grid, (sprite_grid_cols, sprite_grid_rows));
        return (sprite_grid_cols, sprite_grid_rows);
    }
    grid
}
#[allow(non_upper_case_globals)]
pub const sprite_cell_width: u32 = 160;
#[allow(non_upper_case_globals)]
pub const sprite_cell_height: u32 = 90;

/// Short timeout for single-frame cover extract / ffprobe / availability probes
#[allow(non_upper_case_globals)]
pub const ffmpeg_short_timeout: Duration = Duration::from_secs(30);

/// Alias kept for #130 call sites (same wall-clock budget as cover extract)
#[allow(non_upper_case_globals)]
pub const ffprobe_timeout: Duration = ffmpeg_short_timeout;

/// Long timeout for 10x10 sprite sheet generation (must not use the cover timeout)
#[allow(non_upper_case_globals)]
pub const ffmpeg_sprite_timeout: Duration = Duration::from_secs(600);

#[allow(non_upper_case_globals)]
const ffmpeg_poll_interval: Duration = Duration::from_millis(100);

/// Media metadata collected via ffprobe (#130)
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MediaInfo {
    pub duration: Option<f64>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub bitrate: Option<i64>,
    pub framerate: Option<f64>,
}

impl MediaInfo {
    /// True when at least one probe field landed (failed probes stay empty)
    pub fn has_any(&self) -> bool {
        self.duration.is_some()
            || self.width.is_some()
            || self.height.is_some()
            || self.video_codec.is_some()
            || self.audio_codec.is_some()
            || self.bitrate.is_some()
            || self.framerate.is_some()
    }
}

#[derive(Debug, Deserialize)]
struct FfprobeOutput {
    #[serde(default)]
    streams: Vec<FfprobeStream>,
    #[serde(default)]
    format: Option<FfprobeFormat>,
}

#[derive(Debug, Deserialize)]
struct FfprobeStream {
    #[serde(default)]
    codec_type: Option<String>,
    #[serde(default)]
    codec_name: Option<String>,
    #[serde(default)]
    width: Option<i32>,
    #[serde(default)]
    height: Option<i32>,
    #[serde(default)]
    r_frame_rate: Option<String>,
    #[serde(default)]
    avg_frame_rate: Option<String>,
    #[serde(default)]
    bit_rate: Option<serde_json::Value>,
    #[serde(default)]
    duration: Option<serde_json::Value>,
    #[serde(default)]
    disposition: Option<FfprobeDisposition>,
}

#[derive(Debug, Deserialize, Default)]
struct FfprobeDisposition {
    #[serde(default)]
    attached_pic: i32,
}

#[derive(Debug, Deserialize)]
struct FfprobeFormat {
    #[serde(default)]
    duration: Option<serde_json::Value>,
    #[serde(default)]
    bit_rate: Option<serde_json::Value>,
}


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
    if let Err(e) = generate_vtt_file(&vtt_path, output_path, grid_size, duration) {
        let _ = std::fs::remove_file(output_path);
        let _ = std::fs::remove_file(&vtt_path);
        return Err(e);
    }

    path_to_utf8_string(&vtt_path)
}

pub fn get_video_duration(video_path: &Path) -> Result<f64> {
    if let Some(duration) = probe_media_info(video_path)?.duration {
        return Ok(duration);
    }
    anyhow::bail!("ffprobe returned no duration");
}

/// Probe duration / resolution / codecs via one ffprobe JSON call (#130)
pub fn probe_media_info(video_path: &Path) -> std::result::Result<MediaInfo, ProbeError> {
    probe_media_info_with_timeout(video_path, ffprobe_timeout)
}

/// Same as [`probe_media_info`] with an explicit timeout (tests / callers)
pub fn probe_media_info_with_timeout(
    video_path: &Path,
    timeout: Duration,
) -> std::result::Result<MediaInfo, ProbeError> {
    // Shared spawn+timeout helper with cover/sprite (#139); include -i (N3)
    // SF1: stream=...,disposition does not emit disposition; use stream_disposition=
    let show_entries = "stream=codec_type,codec_name,width,height,r_frame_rate,avg_frame_rate,bit_rate,duration:stream_disposition=attached_pic:format=duration,bit_rate";
    let output = run_command_with_timeout(
        "ffprobe",
        [
            OsStr::new("-v"),
            OsStr::new("error"),
            OsStr::new("-show_entries"),
            OsStr::new(show_entries),
            OsStr::new("-of"),
            OsStr::new("json"),
            OsStr::new("-i"),
            video_path.as_os_str(),
        ],
        timeout,
    )?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(ProbeError::NonZeroExit(stderr.trim().to_string()));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_ffprobe_json(&stdout)
}

/// Parse ffprobe `-of json` output into [`MediaInfo`] (unit-tested)
pub fn parse_ffprobe_json(json: &str) -> std::result::Result<MediaInfo, ProbeError> {
    let parsed: FfprobeOutput = serde_json::from_str(json)?;

    let mut info = MediaInfo::default();

    if let Some(format) = parsed.format.as_ref() {
        info.duration = json_value_as_f64(format.duration.as_ref());
        info.bitrate = json_value_as_i64(format.bit_rate.as_ref());
    }

    let mut saw_video = false;
    let mut saw_audio = false;
    for stream in &parsed.streams {
        // N2: skip embedded cover / attached picture streams
        if stream
            .disposition
            .as_ref()
            .map(|d| d.attached_pic != 0)
            .unwrap_or(false)
        {
            continue;
        }
        let codec_type = stream
            .codec_type
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        match codec_type.as_str() {
            "video" if !saw_video => {
                saw_video = true;
                info.video_codec = nonempty_codec(stream.codec_name.as_deref());
                info.width = stream.width.filter(|w| *w > 0);
                info.height = stream.height.filter(|h| *h > 0);
                // N1: avg_frame_rate 0/0 falls back to r_frame_rate
                info.framerate = parse_frame_rate(stream.avg_frame_rate.as_deref())
                    .or_else(|| parse_frame_rate(stream.r_frame_rate.as_deref()));
                if info.duration.is_none() {
                    info.duration = json_value_as_f64(stream.duration.as_ref());
                }
                if info.bitrate.is_none() {
                    info.bitrate = json_value_as_i64(stream.bit_rate.as_ref());
                }
            }
            "audio" if !saw_audio => {
                saw_audio = true;
                info.audio_codec = nonempty_codec(stream.codec_name.as_deref());
            }
            _ => {}
        }
    }

    Ok(info)
}

fn nonempty_codec(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

fn json_value_as_f64(value: Option<&serde_json::Value>) -> Option<f64> {
    match value? {
        serde_json::Value::Number(n) => n.as_f64().filter(|v| v.is_finite() && *v >= 0.0),
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("N/A") {
                return None;
            }
            trimmed.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)
        }
        _ => None,
    }
}

fn json_value_as_i64(value: Option<&serde_json::Value>) -> Option<i64> {
    match value? {
        serde_json::Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .filter(|v| *v >= 0),
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("N/A") {
                return None;
            }
            trimmed
                .parse::<i64>()
                .ok()
                .or_else(|| trimmed.parse::<f64>().ok().map(|f| f as i64))
                .filter(|v| *v >= 0)
        }
        _ => None,
    }
}

/// Parse ffprobe frame-rate fractions such as `24000/1001` or `30/1`
pub fn parse_frame_rate(raw: Option<&str>) -> Option<f64> {
    let raw = raw?.trim();
    if raw.is_empty() || raw == "0/0" {
        return None;
    }
    if let Some((num, den)) = raw.split_once('/') {
        let num: f64 = num.trim().parse().ok()?;
        let den: f64 = den.trim().parse().ok()?;
        if den == 0.0 || !num.is_finite() || !den.is_finite() {
            return None;
        }
        let fps = num / den;
        return (fps.is_finite() && fps > 0.0).then_some(fps);
    }
    raw.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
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

pub fn check_ffprobe_available() -> bool {
    run_command_with_timeout(
        "ffprobe",
        [OsStr::new("-version")],
        ffmpeg_short_timeout,
    )
    .map(|o| o.status.success())
    .unwrap_or(false)
}

/// Best-effort filesystem mtime as unix seconds (None when unavailable)
pub fn file_mtime_unix(path: &Path) -> Option<i64> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let duration = modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    i64::try_from(duration.as_secs()).ok()
}

fn path_to_utf8_string(path: &Path) -> Result<String> {
    path.to_str()
        .map(|s| s.to_string())
        .ok_or_else(|| anyhow::anyhow!("path is not valid utf-8: {:?}", path))
}

/// Build an `ffmpeg` command with a stable working directory.
///
/// On Windows, Chocolatey's `ffmpeg` shim fails with "The directory name is
/// invalid" when the process cwd was deleted by a parallel test that
/// temporarily `chdir`s into a TempDir. Pin cwd to the system temp dir.
///
/// Callers must pass absolute paths for inputs and outputs — relative paths
/// would resolve against this pinned temp dir rather than the process cwd.
fn ffmpeg_cmd() -> Command {
    let mut cmd = Command::new("ffmpeg");
    let _ = cmd.current_dir(std::env::temp_dir());
    cmd
}

/// Build an `ffprobe` command with a stable working directory (same reason as
/// [`ffmpeg_cmd`]). Paths passed to ffprobe must be absolute.
fn ffprobe_cmd() -> Command {
    let mut cmd = Command::new("ffprobe");
    let _ = cmd.current_dir(std::env::temp_dir());
    cmd
}

/// Pick a spawn builder so ffmpeg/ffprobe always use the pinned cwd helpers
/// while other programs (e.g. test `sleep`) keep plain `Command::new`.
fn command_for_program(program: &str) -> Command {
    match program {
        "ffmpeg" => ffmpeg_cmd(),
        "ffprobe" => ffprobe_cmd(),
        _ => Command::new(program),
    }
}

/// Test helper for typed command errors (missing binary / forced timeout)
#[cfg(test)]
pub fn run_command_with_timeout_for_test(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> std::result::Result<Output, ExternalCommandError> {
    let os_args: Vec<&OsStr> = args.iter().map(|s| OsStr::new(*s)).collect();
    run_command_with_timeout(program, os_args, timeout)
}

/// Run an external command and kill it if it exceeds `timeout`.
///
/// Spawn failures stay typed as [`ExternalCommandError::Spawn`] so
/// [`ProbeError::is_tool_unavailable`] keeps working when the binary is missing.
fn run_command_with_timeout<I, S>(
    program: &str,
    args: I,
    timeout: Duration,
) -> std::result::Result<Output, ExternalCommandError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut cmd = command_for_program(program);
    cmd.args(args);
    run_with_timeout(cmd, timeout)
}

/// Read a pipe on its own thread: a full pipe would stop the program that writes to it
fn read_in_background(
    mut pipe: impl io::Read + Send + 'static,
) -> mpsc::Receiver<io::Result<Vec<u8>>> {
    let (done, result) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = done.send(pipe.read_to_end(&mut bytes).map(|_| bytes));
    });
    result
}

/// [`run_command_with_timeout`] for a command the caller has set up
pub(crate) fn run_with_timeout(
    mut cmd: Command,
    timeout: Duration,
) -> std::result::Result<Output, ExternalCommandError> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let timed_out = || ExternalCommandError::TimedOut {
        program: program.clone(),
        secs: timeout.as_secs().max(1),
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: no black console flashing over the app
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|source| ExternalCommandError::Spawn {
            program: program.to_string(),
            source,
        })?;

    let stdout = child.stdout.take().map(read_in_background);
    let stderr = child.stderr.take().map(read_in_background);

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(timed_out());
                }
                thread::sleep(ffmpeg_poll_interval);
            }
            Err(e) => {
                let _ = child.kill();
                return Err(ExternalCommandError::Wait {
                    program: program.to_string(),
                    source: e,
                });
            }
        }
    };

    // A child it left behind can keep the pipes open, so this wait ends too
    let left = timeout
        .saturating_sub(started.elapsed())
        .max(Duration::from_secs(1));
    let collect = |pipe: Option<mpsc::Receiver<io::Result<Vec<u8>>>>, stream| match pipe {
        None => Ok(Vec::new()),
        Some(pipe) => pipe
            .recv_timeout(left)
            .map_err(|_| timed_out())?
            .map_err(|source| ExternalCommandError::PipeIo {
                program: program.clone(),
                stream,
                source,
            }),
    };
    Ok(Output {
        status,
        stdout: collect(stdout, "stdout")?,
        stderr: collect(stderr, "stderr")?,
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
#[test]
    fn parse_ffprobe_json_reads_video_audio_and_format() {
        let json = r#"{
            "streams": [
                {
                    "codec_type": "video",
                    "codec_name": "h264",
                    "width": 1920,
                    "height": 1080,
                    "r_frame_rate": "30000/1001",
                    "avg_frame_rate": "24000/1001",
                    "bit_rate": "5000000"
                },
                {
                    "codec_type": "audio",
                    "codec_name": "aac",
                    "bit_rate": "192000"
                }
            ],
            "format": {
                "duration": "125.5",
                "bit_rate": "5200000"
            }
        }"#;
        let info = parse_ffprobe_json(json).expect("parse");
        assert_eq!(info.duration, Some(125.5));
        assert_eq!(info.width, Some(1920));
        assert_eq!(info.height, Some(1080));
        assert_eq!(info.video_codec.as_deref(), Some("h264"));
        assert_eq!(info.audio_codec.as_deref(), Some("aac"));
        assert_eq!(info.bitrate, Some(5_200_000));
        let fps = info.framerate.expect("fps");
        assert!((fps - (24000.0 / 1001.0)).abs() < 1e-6);
    }

    #[test]
    fn parse_ffprobe_json_uses_first_av_streams_only() {
        let json = r#"{
            "streams": [
                {
                    "codec_type": "video",
                    "codec_name": "hevc",
                    "width": 1280,
                    "height": 720,
                    "r_frame_rate": "25/1"
                },
                {
                    "codec_type": "video",
                    "codec_name": "mjpeg",
                    "width": 320,
                    "height": 180,
                    "r_frame_rate": "0/0"
                },
                {
                    "codec_type": "audio",
                    "codec_name": "opus"
                },
                {
                    "codec_type": "audio",
                    "codec_name": "ac3"
                }
            ],
            "format": { "duration": 10 }
        }"#;
        let info = parse_ffprobe_json(json).expect("parse");
        assert_eq!(info.video_codec.as_deref(), Some("hevc"));
        assert_eq!(info.audio_codec.as_deref(), Some("opus"));
        assert_eq!(info.width, Some(1280));
        assert_eq!(info.height, Some(720));
        assert_eq!(info.duration, Some(10.0));
        assert_eq!(info.framerate, Some(25.0));
    }

    #[test]
    fn parse_ffprobe_json_tolerates_na_and_missing_fields() {
        let json = r#"{
            "streams": [
                {
                    "codec_type": "video",
                    "codec_name": "vp9",
                    "width": 0,
                    "height": null,
                    "r_frame_rate": "0/0",
                    "bit_rate": "N/A",
                    "duration": "N/A"
                }
            ],
            "format": {
                "duration": "N/A",
                "bit_rate": ""
            }
        }"#;
        let info = parse_ffprobe_json(json).expect("parse");
        assert_eq!(info.video_codec.as_deref(), Some("vp9"));
        assert_eq!(info.width, None);
        assert_eq!(info.height, None);
        assert_eq!(info.duration, None);
        assert_eq!(info.bitrate, None);
        assert_eq!(info.framerate, None);
        assert_eq!(info.audio_codec, None);
    }

    #[test]
    fn parse_ffprobe_json_rejects_invalid_json() {
        let err = parse_ffprobe_json("{not-json").expect_err("must fail");
        assert!(
            matches!(err, ProbeError::Parse(_))
                || err.to_string().contains("Failed to parse ffprobe JSON")
                || err.to_string().to_lowercase().contains("json"),
            "unexpected: {err}"
        );
    }

    #[test]
    fn short_timeout_is_timed_out_not_tool_unavailable() {
        #[cfg(windows)]
        let err = run_command_with_timeout_for_test(
            "ping",
            &["-n", "20", "127.0.0.1"],
            Duration::from_secs(0),
        );
        #[cfg(not(windows))]
        let err = run_command_with_timeout_for_test("sleep", &["30"], Duration::from_secs(0));
        let err = err.expect_err("zero timeout must fail");
        assert!(
            matches!(err, ExternalCommandError::TimedOut { .. }),
            "expected TimedOut, got {err:?}"
        );
        let probe_err = ProbeError::from(err);
        assert!(probe_err.is_timed_out());
        assert!(!probe_err.is_tool_unavailable());
    }

    #[test]
    fn a_chatty_command_finishes_instead_of_filling_the_pipe() {
        let output = run_command_with_timeout_for_test(
            crate::scraper::python_bin(),
            &[
                "-c",
                "import sys; sys.stderr.write('e' * 1000000); sys.stdout.write('o' * 1000000)",
            ],
            Duration::from_secs(10),
        )
        .expect("must not block on a full pipe");
        assert!(output.status.success());
        assert_eq!(output.stderr.len(), 1_000_000);
        assert_eq!(output.stdout.len(), 1_000_000);
    }

    /// Package managers' ffmpeg launchers leave the real program holding the pipes
    #[cfg(unix)]
    #[test]
    fn a_leftover_child_process_cannot_hold_us_past_the_timeout() {
        for script in ["sleep 6 & echo started", "sleep 6; true"] {
            let started = Instant::now();
            let err = run_command_with_timeout_for_test(
                "sh",
                &["-c", script],
                Duration::from_secs(1),
            )
            .expect_err(script);
            assert!(matches!(err, ExternalCommandError::TimedOut { .. }), "{err:?}");
            assert!(started.elapsed() < Duration::from_secs(4), "{script}");
        }
    }

    #[test]
    fn missing_binary_spawn_is_tool_unavailable() {
        let err = run_command_with_timeout_for_test(
            "idam-ffprobe-bin-that-does-not-exist",
            &[],
            Duration::from_secs(1),
        )
        .expect_err("missing binary");
        assert!(
            matches!(
                err,
                ExternalCommandError::Spawn {
                    source: ref s,
                    ..
                } if s.kind() == io::ErrorKind::NotFound
            ),
            "expected Spawn(NotFound), got {err:?}"
        );
        let probe_err = ProbeError::from(err);
        assert!(probe_err.is_tool_unavailable());
        assert!(!probe_err.is_timed_out());
    }

    #[test]
    fn parse_ffprobe_json_audio_only_and_empty_object() {
        let audio_only = r#"{
            "streams": [
                { "codec_type": "audio", "codec_name": "flac" }
            ],
            "format": { "duration": "3.5", "bit_rate": "900000" }
        }"#;
        let info = parse_ffprobe_json(audio_only).expect("audio");
        assert_eq!(info.audio_codec.as_deref(), Some("flac"));
        assert_eq!(info.video_codec, None);
        assert_eq!(info.width, None);
        assert_eq!(info.duration, Some(3.5));
        assert_eq!(info.bitrate, Some(900_000));

        let empty = parse_ffprobe_json("{}").expect("empty");
        assert_eq!(empty, MediaInfo::default());
        assert!(!empty.has_any());
    }

    #[test]
    fn parse_ffprobe_json_skips_attached_pic_and_falls_back_frame_rate() {
        // Shape matches real ffprobe output with stream_disposition=attached_pic
        let json = r#"{
            "streams": [
                {
                    "codec_type": "video",
                    "codec_name": "mjpeg",
                    "width": 64,
                    "height": 64,
                    "r_frame_rate": "90000/1",
                    "avg_frame_rate": "0/0",
                    "disposition": { "attached_pic": 1 }
                },
                {
                    "codec_type": "video",
                    "codec_name": "h264",
                    "width": 1280,
                    "height": 720,
                    "avg_frame_rate": "0/0",
                    "r_frame_rate": "24/1",
                    "disposition": { "attached_pic": 0 }
                }
            ],
            "format": { "duration": "1.0" }
        }"#;
        let info = parse_ffprobe_json(json).expect("parse");
        assert_eq!(info.video_codec.as_deref(), Some("h264"));
        assert_eq!(info.width, Some(1280));
        assert_eq!(info.framerate, Some(24.0));
        assert_ne!(info.framerate, Some(90000.0));
    }

    /// Build a tiny mp3 with embedded cover and probe via real ffprobe (#130 SF1).
    #[test]
    fn probe_media_info_skips_attached_pic_from_real_ffprobe() {
        if !check_ffmpeg_available() || !check_ffprobe_available() {
            eprintln!("skip: ffmpeg/ffprobe unavailable");
            return;
        }
        let dir = std::env::temp_dir().join(format!(
            "idam-cover-mp3-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("dir");
        let cover = dir.join("cover.jpg");
        let mp3 = dir.join("covered.mp3");
        let cover_status = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=64x64:d=0.1",
                "-frames:v",
                "1",
                "-y",
            ])
            .arg(&cover)
            .status()
            .expect("spawn cover ffmpeg");
        assert!(cover_status.success(), "cover jpeg");
        let mp3_status = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=f=440:d=1",
                "-i",
            ])
            .arg(&cover)
            .args([
                "-map",
                "0:a",
                "-map",
                "1:v",
                "-c:a",
                "libmp3lame",
                "-c:v",
                "mjpeg",
                "-disposition:v",
                "attached_pic",
                "-y",
            ])
            .arg(&mp3)
            .status()
            .expect("spawn covered mp3");
        assert!(mp3_status.success(), "covered mp3");

        let info = probe_media_info(&mp3).expect("probe");
        assert_eq!(info.audio_codec.as_deref(), Some("mp3"));
        assert!(
            info.video_codec.is_none(),
            "attached_pic must not become video_codec, got {:?}",
            info.video_codec
        );
        assert_eq!(info.width, None, "cover width must not leak");
        assert_eq!(info.height, None, "cover height must not leak");
        assert!(
            info.framerate.is_none() || info.framerate != Some(90000.0),
            "cover r_frame_rate must not set framerate, got {:?}",
            info.framerate
        );
        assert!(info.duration.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_frame_rate_handles_fraction_and_plain() {
        assert_eq!(parse_frame_rate(Some("30/1")), Some(30.0));
        assert_eq!(parse_frame_rate(Some("0/0")), None);
        assert_eq!(parse_frame_rate(Some("")), None);
        assert_eq!(parse_frame_rate(None), None);
        let fps = parse_frame_rate(Some("29.97")).expect("plain");
        assert!((fps - 29.97).abs() < 1e-9);
    }

    #[test]
    fn media_info_has_any_detects_empty() {
        assert!(!MediaInfo::default().has_any());
        assert!(MediaInfo {
            duration: Some(1.0),
            ..MediaInfo::default()
        }
        .has_any());
    }
}

