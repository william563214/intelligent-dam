//! Subtitle files next to a video, converted to WebVTT for the in-app player (#84)

use crate::path_template::move_file;
use crate::scanner::is_video_path;
use encoding_rs::{Encoding, BIG5, GB18030, SHIFT_JIS, UTF_8, WINDOWS_1252};
use regex::Regex;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

#[allow(non_upper_case_globals)]
pub const subtitle_extensions: [&str; 4] = ["srt", "ass", "ssa", "vtt"];
#[allow(non_upper_case_globals)]
const max_file_bytes: u64 = 20 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Subtitle {
    pub name: String,
    pub vtt: String,
}

struct Cue {
    start_ms: u64,
    end_ms: u64,
    /// Already escaped for WebVTT
    text: String,
}

fn is_subtitle(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            subtitle_extensions
                .iter()
                .any(|known| ext.eq_ignore_ascii_case(known))
        })
}

fn lower_stem(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// `movie.srt` first, then `movie.zh.srt` and the like
pub fn subtitles_beside(video: &Path) -> Result<Vec<PathBuf>, String> {
    let folder = video.parent().ok_or("找不到影片所在的資料夾")?;
    let stem = lower_stem(video);
    let with_language = format!("{stem}.");
    let entries: Vec<PathBuf> = std::fs::read_dir(folder)
        .map_err(|e| format!("無法讀取影片所在的資料夾：{e}"))?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .collect();
    // `movie.part2.srt` belongs to `movie.part2.mp4`, not to `movie.mp4`
    let longer_names: Vec<String> = entries
        .iter()
        .filter(|path| is_video_path(path))
        .map(|path| lower_stem(path))
        .filter(|name| name.starts_with(&with_language))
        .collect();
    let mut found: Vec<PathBuf> = entries
        .into_iter()
        .filter(|path| {
            let name = lower_stem(path);
            is_subtitle(path)
                && (name == stem || name.starts_with(&with_language))
                && !longer_names.iter().any(|other| {
                    name.strip_prefix(other.as_str())
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
                })
                && path.is_file()
        })
        .collect();
    found.sort_by_key(|path| (lower_stem(path) != stem, path.clone()));
    Ok(found)
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// After a video went from `from` to `to`, bring its subtitles along under the new
/// name. Moving back the same way undoes it. Existing files are never replaced;
/// returns what could not be moved, with the reason.
pub fn follow_video(from: &Path, to: &Path) -> Vec<(PathBuf, String)> {
    let found = match subtitles_beside(from) {
        Ok(found) => found,
        Err(e) => return vec![(from.to_path_buf(), e)],
    };
    let old_length = lower_stem(from).chars().count();
    let new_stem = to
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut failed = Vec::new();
    for path in found {
        let rest: String = file_name(&path).chars().skip(old_length).collect();
        let target = to.with_file_name(format!("{new_stem}{rest}"));
        if let Err(e) = move_file(&path, &target) {
            failed.push((path, format!("{e:#}")));
        }
    }
    failed
}

/// Only names listed by [`subtitles_beside`] are read
pub fn load_beside(video: &Path, name: &str) -> Result<Subtitle, String> {
    let path = subtitles_beside(video)?
        .into_iter()
        .find(|path| file_name(path) == name)
        .ok_or_else(|| format!("找不到字幕檔：{name}"))?;
    load_file(&path)
}

pub fn load_file(path: &Path) -> Result<Subtitle, String> {
    if !is_subtitle(path) {
        return Err("只支援 SRT、ASS、SSA 與 VTT 字幕檔".into());
    }
    let read_error = |e: std::io::Error| format!("無法讀取字幕檔：{e}");
    if std::fs::metadata(path).map_err(read_error)?.len() > max_file_bytes {
        return Err("字幕檔超過 20 MB，無法載入".into());
    }
    let bytes = std::fs::read(path).map_err(read_error)?;
    Ok(Subtitle {
        name: file_name(path),
        vtt: to_vtt(&decode(&bytes))?,
    })
}

/// Keep a subtitle from elsewhere next to the video, as `movie.zh-TW.srt`.
/// Existing files are never replaced; returns the name it got.
pub fn save_beside(video: &Path, language: &str, text: &str) -> Result<String, String> {
    // An error page or an empty file is not worth keeping
    to_vtt(text)?;
    let stem = video.file_stem().unwrap_or_default().to_string_lossy();
    for n in 1..100 {
        let copy = if n == 1 { String::new() } else { format!(".{n}") };
        let path = video.with_file_name(format!("{stem}.{language}{copy}.srt"));
        match std::fs::File::create_new(&path) {
            Ok(mut file) => {
                return std::io::Write::write_all(&mut file, text.as_bytes())
                    .map(|()| file_name(&path))
                    .map_err(|e| {
                        let _ = std::fs::remove_file(&path);
                        format!("無法把字幕存在影片旁：{e}")
                    });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("無法把字幕存在影片旁：{e}")),
        }
    }
    Err("影片旁的字幕檔太多了".into())
}

fn decode(bytes: &[u8]) -> String {
    if let Some((encoding, _)) = Encoding::for_bom(bytes) {
        return encoding.decode(bytes).0.into_owned();
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    // ponytail: tells old encodings apart by very common characters, which turn into
    // rare ones when decoded wrongly; switch to chardetng if real files are misread
    let common = "的一是不了我你在有他這这個个們们來来說说好嗎吗のはいたてにをがでとし";
    let score = |text: &str| -> i64 {
        text.chars()
            .map(|c| match c {
                char::REPLACEMENT_CHARACTER => -2,
                c if common.contains(c) => 1,
                _ => 0,
            })
            .sum()
    };
    [UTF_8, BIG5, GB18030, SHIFT_JIS, WINDOWS_1252]
        .iter()
        .map(|encoding| encoding.decode_without_bom_handling(bytes).0)
        .max_by_key(|text| score(text))
        .map(|text| text.into_owned())
        .unwrap_or_default()
}

/// The format is told by content: files are often named `.srt` or `.vtt` wrongly
fn to_vtt(text: &str) -> Result<String, String> {
    let text = text.trim_start_matches('\u{feff}');
    if text.starts_with("WEBVTT") {
        return Ok(text.to_string());
    }
    let mut cues = if text
        .lines()
        .any(|l| l.trim().eq_ignore_ascii_case("[events]"))
    {
        parse_ass(text)
    } else {
        parse_srt(text)
    };
    cues.retain(|cue| cue.end_ms > cue.start_ms && !cue.text.is_empty());
    if cues.is_empty() {
        return Err("字幕檔裡沒有可以顯示的字幕".into());
    }
    cues.sort_by_key(|cue| (cue.start_ms, cue.end_ms));
    // ASS effects draw the same line on several layers
    cues.dedup_by(|a, b| (a.start_ms, a.end_ms, &a.text) == (b.start_ms, b.end_ms, &b.text));
    let mut vtt = String::from("WEBVTT\n\n");
    for cue in cues {
        vtt.push_str(&format!(
            "{} --> {}\n{}\n\n",
            vtt_time(cue.start_ms),
            vtt_time(cue.end_ms),
            cue.text
        ));
    }
    Ok(vtt)
}

fn vtt_time(ms: u64) -> String {
    let seconds = ms / 1000;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        ms % 1000
    )
}

/// `1:02:03,4` with a comma or a dot; the fraction may have one to three digits
fn parse_time(text: &str) -> Option<u64> {
    let (clock, fraction) = text.trim().split_once([',', '.']).unwrap_or((text, "0"));
    let mut seconds = 0;
    for part in clock.trim().split(':') {
        seconds = seconds * 60 + part.trim().parse::<u64>().ok()?;
    }
    let ms: u64 = format!("{:0<3}", fraction.trim()).get(..3)?.parse().ok()?;
    Some(seconds.checked_mul(1000)? + ms)
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// A blank line would end the cue
fn join_lines<'a>(lines: impl IntoIterator<Item = &'a str>) -> String {
    lines
        .into_iter()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

static SRT_TIME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(\d+:\d+:\d+(?:[,.]\d+)?)\s*-->\s*(\d+:\d+:\d+(?:[,.]\d+)?)").unwrap()
});
static SRT_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\\[^}]*\}|<(/?)([a-zA-Z]+)[^>]*>").unwrap());

/// Keeps `<i>`, `<b>` and `<u>`; fonts and positions are up to the viewer
fn srt_text(raw: &str) -> String {
    let mut out = String::new();
    let mut last = 0;
    for tag in SRT_TAG.captures_iter(raw) {
        let whole = tag.get(0).unwrap();
        out.push_str(&escape(&raw[last..whole.start()]));
        last = whole.end();
        if let Some(name) = tag.get(2).map(|m| m.as_str().to_lowercase()) {
            if ["i", "b", "u"].contains(&name.as_str()) {
                out.push_str(&format!("<{}{name}>", &tag[1]));
            }
        }
    }
    out.push_str(&escape(&raw[last..]));
    out
}

fn parse_srt(text: &str) -> Vec<Cue> {
    let mut cues = Vec::new();
    let mut open: Option<(u64, u64, Vec<&str>)> = None;
    let mut close = |open: &mut Option<(u64, u64, Vec<&str>)>| {
        if let Some((start_ms, end_ms, lines)) = open.take() {
            cues.push(Cue {
                start_ms,
                end_ms,
                text: srt_text(&join_lines(lines)),
            });
        }
    };
    for line in text.lines() {
        if let Some(time) = SRT_TIME.captures(line) {
            // Without a blank line in between, the next number was read as text
            if let Some((_, _, lines)) = &mut open {
                if lines
                    .last()
                    .is_some_and(|l| l.trim().parse::<u32>().is_ok())
                {
                    lines.pop();
                }
            }
            close(&mut open);
            if let (Some(start), Some(end)) = (parse_time(&time[1]), parse_time(&time[2])) {
                open = Some((start, end, Vec::new()));
            }
        } else if line.trim().is_empty() {
            close(&mut open);
        } else if let Some((_, _, lines)) = &mut open {
            lines.push(line);
        }
    }
    close(&mut open);
    cues
}

static ASS_OVERRIDE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{[^}]*\}").unwrap());
/// `{\p1}` switches to drawing: what follows is a shape, not text
static ASS_DRAWING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{[^}]*\\p[1-9]").unwrap());

fn parse_ass(text: &str) -> Vec<Cue> {
    let columns =
        |list: &str| -> Vec<String> { list.split(',').map(|c| c.trim().to_lowercase()).collect() };
    let mut format =
        columns("Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text");
    let mut in_events = false;
    let mut cues = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_events = line.eq_ignore_ascii_case("[events]");
        } else if !in_events {
            continue;
        } else if let Some(list) = line.strip_prefix("Format:") {
            format = columns(list);
        } else if let Some(values) = line.strip_prefix("Dialogue:") {
            // Text is the last column and may contain commas
            let values: Vec<&str> = values.splitn(format.len(), ',').collect();
            let column = |name: &str| {
                let index = format.iter().position(|c| c == name)?;
                values.get(index).copied()
            };
            let (Some(start_ms), Some(end_ms), Some(raw)) = (
                column("start").and_then(parse_time),
                column("end").and_then(parse_time),
                column("text"),
            ) else {
                continue;
            };
            if ASS_DRAWING.is_match(raw) {
                continue;
            }
            let plain = ASS_OVERRIDE
                .replace_all(raw, "")
                .replace("\\N", "\n")
                .replace("\\n", "\n")
                .replace("\\h", " ");
            cues.push(Cue {
                start_ms,
                end_ms,
                text: escape(&join_lines(plain.lines())),
            });
        }
    }
    cues
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_subtitle_belongs_to_the_video_and_replaces_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("ABC-123.v1.mp4");
        std::fs::write(&video, b"v").unwrap();
        let srt = "1\n00:00:01,000 --> 00:00:02,000\n你好\n";

        save_beside(&video, "zh-TW", "<html>busy</html>").unwrap_err();
        assert!(subtitles_beside(&video).unwrap().is_empty());
        assert_eq!(save_beside(&video, "zh-TW", srt).unwrap(), "ABC-123.v1.zh-TW.srt");
        let second = srt.replace("你好", "再見");
        assert_eq!(save_beside(&video, "zh-TW", &second).unwrap(), "ABC-123.v1.zh-TW.2.srt");
        for (name, line) in [("ABC-123.v1.zh-TW.srt", "你好"), ("ABC-123.v1.zh-TW.2.srt", "再見")] {
            assert!(load_beside(&video, name).unwrap().vtt.contains(line), "{name}");
        }
    }

    #[test]
    fn srt_becomes_vtt_with_only_safe_tags() {
        let srt = "\u{feff}1\r\n00:00:01,500 --> 00:00:03,000 X1:10\r\n<font color=\"red\">Tom</font> & <i>Jerry</i>\r\n{\\an8}a --> b <3\r\n\r\n2\r\n01:02:03,4 --> 01:02:05,04\r\nnext\r\n3\r\n01:02:06,000 --> 01:02:07,000\r\nno blank line before\r\n\r\n4\r\n00:00:09,000 --> 00:00:09,000\r\nzero length\r\n";
        assert_eq!(
            to_vtt(srt).unwrap(),
            "WEBVTT\n\n\
             00:00:01.500 --> 00:00:03.000\nTom &amp; <i>Jerry</i>\na --&gt; b &lt;3\n\n\
             01:02:03.400 --> 01:02:05.040\nnext\n\n\
             01:02:06.000 --> 01:02:07.000\nno blank line before\n\n"
        );
    }

    #[test]
    fn ass_uses_its_own_column_order_and_drops_styling() {
        let ass = "[Script Info]\nTitle: x\n[V4+ Styles]\nFormat: Name, Fontname\nStyle: Default,Arial\n\n[Events]\nFormat: Start, End, Style, Text\nDialogue: 0:00:05.00,0:00:06.50,Default,later\nDialogue: 0:00:01.25,0:00:02.00,Default,{\\pos(1,2)\\b1}Hello, world\\Nsecond\\hline <x>\nDialogue: 0:00:01.25,0:00:02.00,Glow,{\\blur3}Hello, world\\Nsecond\\hline <x>\nDialogue: 0:00:01.00,0:00:09.00,Default,{\\an7\\p1}m 0 0 l 10 10\nComment: 0:00:01.00,0:00:09.00,Default,hidden\n";
        assert_eq!(
            to_vtt(ass).unwrap(),
            "WEBVTT\n\n\
             00:00:01.250 --> 00:00:02.000\nHello, world\nsecond line &lt;x&gt;\n\n\
             00:00:05.000 --> 00:00:06.500\nlater\n\n"
        );
    }

    #[test]
    fn vtt_is_kept_and_empty_files_are_an_error() {
        let vtt = "WEBVTT\n\n00:01.000 --> 00:02.000\nTom &amp; Jerry\n";
        assert_eq!(to_vtt(vtt).unwrap(), vtt);
        assert!(to_vtt("not a subtitle").is_err());
        assert!(to_vtt("[Events]\nDialogue: broken").is_err());
    }

    #[test]
    fn old_encodings_are_recognised() {
        for (encoding, text) in [
            (BIG5, "你在這裡做什麼？我們不是說好了嗎"),
            (GB18030, "你在这里做什么？我们不是说好了吗"),
            (SHIFT_JIS, "ここで何をしているの？約束したでしょう"),
            (WINDOWS_1252, "Où est passé le café ?"),
        ] {
            let bytes = encoding.encode(text).0;
            assert!(std::str::from_utf8(&bytes).is_err());
            assert_eq!(decode(&bytes), text, "{}", encoding.name());
        }
        assert_eq!(decode("字幕".as_bytes()), "字幕");
        let utf16: Vec<u8> = "\u{feff}字幕"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(decode(&utf16), "字幕");
        // One broken byte does not turn UTF-8 into something else
        let mut broken = "我們不是說好了嗎".as_bytes().to_vec();
        broken.push(0xff);
        assert!(decode(&broken).starts_with("我們不是說好了嗎"));
    }

    #[test]
    fn finds_and_reads_only_files_named_after_the_video() {
        let dir = tempfile::tempdir().unwrap();
        let line = "1\n00:00:01,000 --> 00:00:02,000\nhi\n";
        for name in [
            "ABC-123.zh.ass",
            "abc-123.SRT",
            "ABC-123-CD2.srt",
            "ABC-1234.srt",
            "ABC-123.txt",
            "other.srt",
            "ABC-123.part2.mp4",
            "ABC-123.part2.srt",
            "ABC-123.part2.zh.srt",
        ] {
            std::fs::write(dir.path().join(name), line).unwrap();
        }
        std::fs::create_dir(dir.path().join("ABC-123.folder.srt")).unwrap();
        let video = dir.path().join("ABC-123.mp4");
        let names: Vec<_> = subtitles_beside(&video)
            .unwrap()
            .iter()
            .map(|p| file_name(p))
            .collect();
        assert_eq!(names, ["abc-123.SRT", "ABC-123.zh.ass"]);
        assert!(load_beside(&video, "abc-123.SRT")
            .unwrap()
            .vtt
            .contains("hi"));
        assert!(load_beside(&video, "other.srt").is_err());
        assert!(load_beside(&video, "../secret.srt").is_err());
        assert!(load_file(&dir.path().join("ABC-123.txt")).is_err());
    }

    #[test]
    fn follows_a_moved_video_and_back_without_replacing_anything() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("in/abc 123.mp4");
        let new = dir.path().join("lib/Studio/ABC-123 Title.v2.mp4");
        for folder in [&old, &new] {
            std::fs::create_dir_all(folder.parent().unwrap()).unwrap();
        }
        let write = |name: &str| std::fs::write(old.with_file_name(name), name).unwrap();
        write("ABC 123.SRT");
        write("abc 123.zh.ass");
        write("abc 1234.srt");
        let taken = new.with_file_name("ABC-123 Title.v2.zh.ass");
        std::fs::write(&taken, "already here").unwrap();

        let failed = follow_video(&old, &new);
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert_eq!(failed[0].0, old.with_file_name("abc 123.zh.ass"));
        let moved = new.with_file_name("ABC-123 Title.v2.SRT");
        assert_eq!(std::fs::read_to_string(&moved).unwrap(), "ABC 123.SRT");
        assert_eq!(std::fs::read_to_string(&taken).unwrap(), "already here");
        assert!(old.with_file_name("abc 1234.srt").is_file());

        std::fs::remove_file(&taken).unwrap();
        assert!(follow_video(&new, &old).is_empty());
        assert!(old.with_file_name("abc 123.SRT").is_file());
        assert!(!moved.exists());
    }
}
