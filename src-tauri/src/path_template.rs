//! Handlebars path templates for organize / rename (issue #9 / #40)
//!
//! Renders `output_template` with metadata fields then moves the file
//! Parent directories are created on demand Files.path is updated only after
//! a successful filesystem move
//!
//! #40 registers helpers date case truncate default path-sanitize

use anyhow::{Context, Result};
use handlebars::{
    Context as HbContext, Handlebars, Helper, HelperResult, Output, RenderContext, RenderError,
    RenderErrorReason,
};
use regex::Regex;
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use unicode_segmentation::UnicodeSegmentation;
use walkdir::WalkDir;

use unicode_normalization::UnicodeNormalization;

#[allow(non_upper_case_globals)]
const unknown_studio: &str = "Unknown";

#[allow(non_upper_case_globals)]
const undated: &str = "undated";

/// Private-use char standing in for the source file name in layout checks
const SOURCE_NAME_MARK: char = '\u{E000}';

/// POSIX / common FS single-component byte limit
#[allow(non_upper_case_globals)]
const max_path_segment_bytes: usize = 255;

/// Values available inside `output_template`
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TemplateContext {
    pub studio: String,
    pub date: String,
    pub title: String,
    pub number: String,
    pub filename: String,
    pub ext: String,
    pub actor: String,
    /// Multi-part marker found in the source name e.g. `CD1` (not a template field)
    #[serde(skip)]
    pub part: String,
}

impl TemplateContext {
    /// Build context from optional metadata fields and the source path
    pub fn from_metadata(
        source: &Path,
        studio: Option<&str>,
        release_date: Option<&str>,
        title: Option<&str>,
        first_actor: Option<&str>,
        number_rules: &[crate::number_rules::NumberRule],
    ) -> Self {
        let filename = source
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("video")
            .to_string();
        let stem = source
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("video")
            .to_string();
        let ext = source
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("mp4")
            .to_string();
        let number = crate::number_rules::extract_number(&stem, number_rules)
            .unwrap_or_else(|| stem.clone());

        Self {
            studio: sanitize_segment(
                studio
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(unknown_studio),
            ),
            date: sanitize_segment(
                release_date
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(undated),
            ),
            title: sanitize_segment(
                title
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&stem),
            ),
            number: sanitize_segment(&number),
            filename: sanitize_segment(&filename),
            ext: sanitize_segment(&ext),
            actor: sanitize_segment(
                first_actor
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(""),
            ),
            part: sanitize_segment(&extract_part(&stem).unwrap_or_default()),
        }
    }

    /// Sample context for Settings template preview (#40)
    pub fn sample() -> Self {
        Self {
            studio: "StudioX".to_string(),
            date: "2024-01-02".to_string(),
            title: "Sample Title".to_string(),
            number: "ABC-123".to_string(),
            filename: "ABC-123.mp4".to_string(),
            ext: "mp4".to_string(),
            actor: "Alice".to_string(),
            part: String::new(),
        }
    }
}

/// True when the DOS/Windows reserved device stem matches (CON PRN AUX NUL COM1-9 LPT1-9)
/// Case-insensitive; `CON.mp4` counts (stem before first `.`)
pub fn is_windows_reserved_device_name(segment: &str) -> bool {
    let trimmed = segment.trim().trim_matches(|c: char| c == '.' || c == ' ');
    if trimmed.is_empty() {
        return false;
    }
    let stem = trimmed.split('.').next().unwrap_or(trimmed);
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Strip characters that are illegal or awkward in path segments
/// Reserved device names put `_` before the first `.` (`CON.foo` → `CON_.foo`)
pub fn sanitize_segment(raw: &str) -> String {
    sanitize_segment_inner(raw, false)
}

/// Like `sanitize_segment` but keeps a trailing extension when capping to 255 bytes
/// Reserved names use the same first-dot rule (`CON_.mp4`, `CON_.tar.gz`)
pub fn sanitize_filename_segment(raw: &str) -> String {
    sanitize_segment_inner(raw, true)
}

fn sanitize_segment_inner(raw: &str, preserve_extension: bool) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(trimmed.len() + 1);
    for ch in trimmed.chars() {
        match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => out.push('_'),
            c if c.is_control() => out.push('_'),
            c => out.push(c),
        }
    }
    out = finish_segment_cleanup(out, preserve_extension);
    // #59: each path component must fit common FS name limits
    out = if preserve_extension {
        cap_filename_utf8_bytes(&out, max_path_segment_bytes)
    } else {
        cap_segment_utf8_bytes(&out, max_path_segment_bytes)
    };
    // Re-run trailing cleanup + reserved-name after byte cap (S3)
    finish_segment_cleanup(out, preserve_extension)
}

fn finish_segment_cleanup(raw: String, _preserve_extension: bool) -> String {
    let out = raw
        .trim_matches(|c: char| c == '.' || c == ' ')
        .to_string();
    escape_windows_reserved_device_name(&out)
}

/// Windows treats the substring before the FIRST `.` as the device name.
/// Put `_` before that first dot so `CON.tar.gz` → `CON_.tar.gz` and dir
/// `CON.foo` → `CON_.foo` (appending `_` at the end leaves `CON.foo_` reserved).
fn escape_windows_reserved_device_name(name: &str) -> String {
    if !is_windows_reserved_device_name(name) {
        return name.to_string();
    }
    match name.find('.') {
        Some(i) => {
            let (head, tail) = name.split_at(i);
            if head.ends_with('_') {
                name.to_string()
            } else {
                format!("{head}_{tail}")
            }
        }
        None => {
            if name.ends_with('_') {
                name.to_string()
            } else {
                format!("{name}_")
            }
        }
    }
}

/// Truncate on UTF-8 char boundaries so the result is at most `max_bytes` long
fn cap_segment_utf8_bytes(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    raw[..end].to_string()
}

/// Cap a filename by shortening the stem only so the extension is preserved
fn cap_filename_utf8_bytes(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_string();
    }
    let path = Path::new(raw);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{e}"))
        .unwrap_or_default();
    if ext.len() >= max_bytes {
        // Extension alone does not fit keep a truncated whole name
        return cap_segment_utf8_bytes(raw, max_bytes);
    }
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(raw);
    let stem_budget = max_bytes - ext.len();
    let capped_stem = cap_segment_utf8_bytes(stem, stem_budget);
    format!("{capped_stem}{ext}")
}

/// Multi-part marker (`CD1` / `disc 2` / `part.3`) as written in the file name
pub fn extract_part(stem: &str) -> Option<String> {
    let re = Regex::new(
        r"(?i)(?:^|[-_ .\[(])((?:cd|disc|part|pt)[-_ .]?\d{1,2})(?:$|[^0-9a-z])",
    )
    .ok()?;
    Some(re.captures(stem)?.get(1)?.as_str().to_string())
}

/// Title-case words separated by whitespace
pub fn titlecase_words(raw: &str) -> String {
    raw.split_whitespace()
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                None => String::new(),
                Some(first) => {
                    let mut out = first.to_uppercase().collect::<String>();
                    out.push_str(&chars.as_str().to_lowercase());
                    out
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Format an ISO-ish date (`YYYY-MM-DD` or `YYYYMMDD`) with tokens YYYY MM DD YY
/// Unknown / undated / unparseable values return the input unchanged
pub fn format_date_string(date: &str, pattern: &str) -> String {
    let trimmed = date.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(undated) {
        return trimmed.to_string();
    }
    let digits: String = trimmed.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() < 8 {
        return trimmed.to_string();
    }
    let year = &digits[0..4];
    let month = &digits[4..6];
    let day = &digits[6..8];
    let yy = &digits[2..4];
    pattern
        .replace("YYYY", year)
        .replace("YY", yy)
        .replace("MM", month)
        .replace("DD", day)
}

/// Truncate by Unicode grapheme clusters appending ellipsis when cut (#59)
pub fn truncate_chars(raw: &str, max: usize, ellipsis: &str) -> String {
    if max == 0 {
        return String::new();
    }
    let graphemes: Vec<&str> = raw.graphemes(true).collect();
    if graphemes.len() <= max {
        return raw.to_string();
    }
    let ellipsis_len = ellipsis.graphemes(true).count();
    let keep = max.saturating_sub(ellipsis_len);
    let head: String = graphemes.into_iter().take(keep).collect();
    format!("{}{}", head, ellipsis)
}

fn helper_str_param<'a>(h: &'a Helper<'a>, idx: usize) -> Result<&'a str, RenderError> {
    let Some(param) = h.param(idx) else {
        return Ok("");
    };
    // Strict mode does not cover helper arguments
    if param.is_value_missing() {
        return Err(RenderErrorReason::MissingVariable(param.relative_path().cloned()).into());
    }
    Ok(param.value().as_str().unwrap_or(""))
}

fn helper_u64_param(h: &Helper<'_>, idx: usize, default: u64) -> u64 {
    h.param(idx)
        .and_then(|p| {
            p.value()
                .as_u64()
                .or_else(|| p.value().as_i64().map(|n| n.max(0) as u64))
                .or_else(|| {
                    p.value()
                        .as_str()
                        .and_then(|s| s.trim().parse::<u64>().ok())
                })
        })
        .unwrap_or(default)
}

fn upper_helper(
    h: &Helper<'_>,
    _: &Handlebars<'_>,
    _: &HbContext,
    _: &mut RenderContext<'_, '_>,
    out: &mut dyn Output,
) -> HelperResult {
    out.write(&helper_str_param(h, 0)?.to_uppercase())?;
    Ok(())
}

fn lower_helper(
    h: &Helper<'_>,
    _: &Handlebars<'_>,
    _: &HbContext,
    _: &mut RenderContext<'_, '_>,
    out: &mut dyn Output,
) -> HelperResult {
    out.write(&helper_str_param(h, 0)?.to_lowercase())?;
    Ok(())
}

fn titlecase_helper(
    h: &Helper<'_>,
    _: &Handlebars<'_>,
    _: &HbContext,
    _: &mut RenderContext<'_, '_>,
    out: &mut dyn Output,
) -> HelperResult {
    out.write(&titlecase_words(helper_str_param(h, 0)?))?;
    Ok(())
}

fn default_helper(
    h: &Helper<'_>,
    _: &Handlebars<'_>,
    _: &HbContext,
    _: &mut RenderContext<'_, '_>,
    out: &mut dyn Output,
) -> HelperResult {
    let value = helper_str_param(h, 0)?;
    let fallback = helper_str_param(h, 1)?;
    if value.trim().is_empty() {
        out.write(fallback)?;
    } else {
        out.write(value)?;
    }
    Ok(())
}

fn truncate_helper(
    h: &Helper<'_>,
    _: &Handlebars<'_>,
    _: &HbContext,
    _: &mut RenderContext<'_, '_>,
    out: &mut dyn Output,
) -> HelperResult {
    let value = helper_str_param(h, 0)?;
    let max = helper_u64_param(h, 1, 0) as usize;
    let ellipsis = h
        .param(2)
        .and_then(|p| p.value().as_str())
        .unwrap_or("...");
    out.write(&truncate_chars(value, max, ellipsis))?;
    Ok(())
}

fn format_date_helper(
    h: &Helper<'_>,
    _: &Handlebars<'_>,
    _: &HbContext,
    _: &mut RenderContext<'_, '_>,
    out: &mut dyn Output,
) -> HelperResult {
    let date = helper_str_param(h, 0)?;
    let pattern = h
        .param(1)
        .and_then(|p| p.value().as_str())
        .unwrap_or("YYYY-MM-DD");
    out.write(&format_date_string(date, pattern))?;
    Ok(())
}

fn sanitize_helper(
    h: &Helper<'_>,
    _: &Handlebars<'_>,
    _: &HbContext,
    _: &mut RenderContext<'_, '_>,
    out: &mut dyn Output,
) -> HelperResult {
    out.write(&sanitize_segment(helper_str_param(h, 0)?))?;
    Ok(())
}

fn register_path_helpers(hb: &mut Handlebars<'_>) {
    hb.register_helper("upper", Box::new(upper_helper));
    hb.register_helper("lower", Box::new(lower_helper));
    hb.register_helper("titlecase", Box::new(titlecase_helper));
    hb.register_helper("default", Box::new(default_helper));
    hb.register_helper("truncate", Box::new(truncate_helper));
    hb.register_helper("format_date", Box::new(format_date_helper));
    // Alias for path-safe segment scrubbing
    hb.register_helper("sanitize", Box::new(sanitize_helper));
    hb.register_helper("path_safe", Box::new(sanitize_helper));
}

fn configured_handlebars() -> Handlebars<'static> {
    let mut hb = Handlebars::new();
    hb.register_escape_fn(handlebars::no_escape);
    // Unknown fields must fail: rendering them empty silently changes the destination
    hb.set_strict_mode(true);
    register_path_helpers(&mut hb);
    hb
}

/// The rendered file name must keep the source extension and have a name before it
fn ensure_source_extension(rendered: &str, ext: &str) -> Result<()> {
    let name = rendered.rsplit('/').next().unwrap_or(rendered);
    let suffix = format!(".{}", ext.to_lowercase());
    match name.to_lowercase().strip_suffix(&suffix) {
        Some(stem) if !stem.trim_matches(|c| c == '.' || c == ' ').is_empty() => Ok(()),
        Some(_) => anyhow::bail!("輸出模板產生的檔名是空的：{rendered}"),
        None => anyhow::bail!("輸出模板的檔名必須以 .{{{{ext}}}} 結尾，並保留原副檔名 .{ext}：{rendered}"),
    }
}

/// Keep parts of one release apart when the template or the length limit drops the `CD1` marker
fn append_part_marker(rendered: &mut String, context: &TemplateContext) {
    let start = rendered.rfind('/').map_or(0, |i| i + 1);
    let name = cap_filename_utf8_bytes(&rendered[start..], max_path_segment_bytes);
    if context.part.is_empty() || name.to_lowercase().contains(&context.part.to_lowercase()) {
        return;
    }
    let end = format!("-{}.{}", context.part, context.ext);
    let stem = &rendered[start..rendered.len() - context.ext.len() - 1];
    let stem = cap_segment_utf8_bytes(stem, max_path_segment_bytes.saturating_sub(end.len()));
    rendered.replace_range(start.., &format!("{stem}{end}"));
}

/// Name directories whose field was empty `Unknown` instead of dropping the level
fn fill_empty_directories(rendered: &str, template: &str, absolute: bool) -> String {
    // `//` typed in the template itself is not an empty field
    if template.trim_start_matches('/').contains("//") {
        return rendered.to_string();
    }
    let body = if absolute { rendered.trim_start_matches('/') } else { rendered };
    let root = &rendered[..rendered.len() - body.len()];
    let filled: Vec<&str> = body
        .split('/')
        .map(|p| if p.trim().is_empty() { unknown_studio } else { p })
        .collect();
    format!("{root}{}", filled.join("/"))
}

/// Settings check: the template must render a usable path for a sample file
pub fn validate_output_template(template: &str) -> Result<()> {
    render_output_path(template, &TemplateContext::sample(), Path::new("")).map(|_| ())
}

/// True when `source` already has the template layout and only differs in the part
/// that is derived from its own file name (`undated_<name>`); rendering again would
/// prefix the name once more. `base_dir` None matches the tail of the path.
#[allow(clippy::too_many_arguments)]
pub fn is_in_template_layout(
    template: &str,
    source: &Path,
    base_dir: Option<&Path>,
    studio: Option<&str>,
    release_date: Option<&str>,
    title: Option<&str>,
    first_actor: Option<&str>,
    number_rules: &[crate::number_rules::NumberRule],
) -> Result<bool> {
    let ext = source.extension().and_then(|s| s.to_str()).unwrap_or("mp4");
    let marked = PathBuf::from(format!("{SOURCE_NAME_MARK}.{ext}"));
    let mut ctx = TemplateContext::from_metadata(
        &marked,
        studio,
        release_date,
        title,
        first_actor,
        number_rules,
    );
    let stem = source.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    if let Some(number) = crate::number_rules::extract_number(stem, number_rules) {
        ctx.number = sanitize_segment(&number);
    }
    let layout = render_output_path(template, &ctx, base_dir.unwrap_or(Path::new("")))?;
    let layout = normalize_db_path(&layout.to_string_lossy()).to_lowercase();
    if !layout.contains(SOURCE_NAME_MARK) {
        return Ok(false);
    }
    let source = normalize_db_path(&source.to_string_lossy()).to_lowercase();
    let want: Vec<_> = Path::new(&layout).components().collect();
    let have: Vec<_> = Path::new(&source).components().collect();
    let anchored = base_dir.is_some() || is_absolute_template(template);
    if have.len() < want.len() || (anchored && have.len() != want.len()) {
        return Ok(false);
    }
    Ok(have[have.len() - want.len()..].iter().zip(&want).all(|(h, w)| {
        let (h, w) = (h.as_os_str().to_string_lossy(), w.as_os_str().to_string_lossy());
        match (w.split_once(SOURCE_NAME_MARK), w.rsplit_once(SOURCE_NAME_MARK)) {
            (Some((head, _)), Some((_, tail))) => {
                h.len() > head.len() + tail.len() && h.starts_with(head) && h.ends_with(tail)
            }
            _ => h == w,
        }
    }))
}

/// Render `template` with `context` into a PathBuf
/// Relative templates resolve against `base_dir` absolute templates are used as-is
pub fn render_output_path(
    template: &str,
    context: &TemplateContext,
    base_dir: &Path,
) -> Result<PathBuf> {
    let trimmed = template.trim();
    if trimmed.is_empty() {
        anyhow::bail!("output_template is empty");
    }

    // Re-sanitize so manual contexts cannot inject path separators into segments
    let safe = TemplateContext {
        studio: sanitize_segment(&context.studio),
        date: sanitize_segment(&context.date),
        title: sanitize_segment(&context.title),
        number: sanitize_segment(&context.number),
        filename: sanitize_segment(&context.filename),
        ext: sanitize_segment(&context.ext),
        actor: sanitize_segment(&context.actor),
        part: sanitize_segment(&context.part),
    };
    // Before rendering: Handlebars reads `\{{` in a Windows path as an escape
    let template = trimmed.replace('\\', "/");

    let hb = configured_handlebars();
    let rendered = hb
        .render_template(&template, &safe)
        .with_context(|| {
            format!("輸出模板有誤：{trimmed}（可用欄位：studio date title number filename ext actor）")
        })?;

    let mut rendered = rendered.trim().replace('\\', "/");
    if rendered.is_empty() {
        anyhow::bail!("Rendered output path is empty");
    }
    ensure_source_extension(&rendered, &safe.ext)?;
    append_part_marker(&mut rendered, &safe);

    // Decided by the template: an empty leading field must not turn `/x` into a root path
    let absolute = is_absolute_template(&template);
    let windows_drive = windows_drive_prefix(&template);
    let rendered = fill_empty_directories(&rendered, &template, absolute);

    // Sanitize each path component after rendering last segment keeps extension (S3)
    let raw_parts: Vec<&str> = rendered
        .split('/')
        .filter(|p| !p.is_empty() && *p != "." && *p != "..")
        // Drop Windows drive token from parts list we rebuild it below
        .filter(|p| !is_windows_drive_token(p))
        .collect();
    let last_idx = raw_parts.len().saturating_sub(1);
    let parts: Vec<String> = raw_parts
        .into_iter()
        .enumerate()
        .map(|(i, p)| {
            if i == last_idx {
                sanitize_filename_segment(p)
            } else {
                sanitize_segment(p)
            }
        })
        .filter(|p| !p.is_empty())
        .collect();

    if parts.is_empty() {
        anyhow::bail!("Rendered output path has no valid segments");
    }

    // Build with PathBuf::push so Windows uses native `\` (not join("/"))
    let mut dest = if absolute {
        if let Some(drive) = windows_drive {
            // Drive root must be absolute on Windows (`C:\` not `C:`)
            #[cfg(windows)]
            {
                PathBuf::from(format!("{}:\\", drive))
            }
            #[cfg(not(windows))]
            {
                PathBuf::from(format!("{}:", drive))
            }
        } else {
            PathBuf::from(std::path::MAIN_SEPARATOR.to_string())
        }
    } else {
        base_dir.to_path_buf()
    };
    for part in &parts {
        dest.push(part);
    }

    Ok(dest)
}

/// Normalize a path string for DB **storage** (`Files.path`) and FS-oriented compares.
///
/// Chosen rules (#63) documented for callers and the PR:
///
/// 1. **NFC (macOS only)** — APFS/HFS+ often expose NFD; apply Unicode NFC so the
///    stored string matches what macOS APIs typically return after normalization.
///    Linux (ext4) and Windows (NTFS) compare bytes: keep original codepoints so an
///    on-disk NFD name is not rewritten to a non-existent path. Cross-platform NFC
///    matching uses [`path_lookup_key`] / `Files.path_lookup_key` (#72) — never rewrite
///    `Files.path` for that purpose.
/// 2. **Trailing separators** — strip trailing `/` or `\` except roots (`/`, `C:\`,
///    volume root `\\?\Volume{…}\`). UNC share roots may drop the trailing sep.
/// 3. **Case** — do **not** ASCII-fold path components for storage. `Files.path` UNIQUE
///    is case-sensitive; Win/macOS occupancy uses `COLLATE NOCASE` (ASCII A–Z only) on
///    the lookup key. Drive letters are still uppercased on Windows (`c:\` → `C:\`).
/// 4. **Windows prefixes** — see [`normalize_windows_extended_prefix`].
/// 5. **Windows separators** — `/` → `\`, collapse repeated `\`, keep UNC `\\` prefix.
///
/// This is the single entry point for DB path **writes** and row-identity lookups
/// (`Files.path` / `get_file_by_path` / upsert). Occupant / collision **queries**
/// use [`path_lookup_key`] (#72).
pub fn normalize_db_path(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    #[cfg(windows)]
    {
        normalize_db_path_windows(path)
    }
    #[cfg(not(windows))]
    {
        normalize_db_path_unix(path)
    }
}

/// Cross-platform DB lookup key for occupant / collision / path identity (#72).
///
/// Runs [`normalize_db_path`] (separators trailing seps Windows prefixes drive letter
/// macOS storage NFC) then **always** applies Unicode NFC on every OS so NFC and NFD
/// spellings of the same path match in SQLite. ASCII case folding for Win/macOS stays
/// in SQL via `COLLATE NOCASE` on this column — same as the former `Files.path` queries.
///
/// **Never** pass this string to filesystem open rename or delete APIs use `Files.path`.
pub fn path_lookup_key(path: &str) -> String {
    apply_nfc_all_platforms(&normalize_db_path(path))
}

/// NFC for lookup keys on every platform (#72)
fn apply_nfc_all_platforms(s: &str) -> String {
    s.nfc().collect()
}

#[cfg(target_os = "macos")]
fn apply_nfc(s: &str) -> String {
    apply_nfc_all_platforms(s)
}

#[cfg(not(windows))]
fn normalize_db_path_unix(path: &str) -> String {
    #[cfg(target_os = "macos")]
    let owned = apply_nfc(path);
    #[cfg(target_os = "macos")]
    let path = owned.as_str();
    let collapsed = collapse_separator(path, '/');
    strip_trailing_separators(&collapsed, '/')
}

#[cfg(windows)]
fn normalize_db_path_windows(path: &str) -> String {
    // Prefix handling before `/` → `\` so Volume / UNC forms stay recognizable
    let stripped = normalize_windows_extended_prefix(path);
    let mut s = stripped.replace('/', "\\");

    // Uppercase drive letter (`c:\lib` → `C:\lib`)
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_uppercase();
        s.replace_range(0..1, &drive.to_string());
    }

    // Collapse repeated `\` while preserving a UNC / Volume `\\` prefix
    let collapsed = if let Some(rest) = s.strip_prefix("\\\\") {
        format!("\\\\{}", collapse_separator(rest, '\\'))
    } else {
        collapse_separator(&s, '\\')
    };
    // No NFC on Windows — NTFS compares bytes; rewriting NFD would orphan rows
    strip_trailing_separators(&collapsed, '\\')
}

/// Windows `\\?\` / `\\.\` (also `/` forms):
/// - `\\?\C:\…` / `\\.\C:\…` → `C:\…`
/// - `\\?\UNC\server\share\…` → `\\server\share\…`
/// - `\\?\Volume{GUID}\…` / `\\.\Volume{GUID}\…` → keep `\\?\Volume{GUID}\…`
///   (never strip to a bare `Volume{…}` path)
/// - other `\\.\device` → keep `\\.\device`
#[cfg(windows)]
fn normalize_windows_extended_prefix(path: &str) -> String {
    let bytes = path.as_bytes();
    if bytes.len() < 4 {
        return path.to_string();
    }
    let is_extended = (bytes[0] == b'\\' || bytes[0] == b'/')
        && (bytes[1] == b'\\' || bytes[1] == b'/')
        && (bytes[2] == b'?' || bytes[2] == b'.')
        && (bytes[3] == b'\\' || bytes[3] == b'/');
    if !is_extended {
        return path.to_string();
    }
    let prefix_mark = bytes[2];
    let rest = &path[4..];
    if is_windows_volume_prefix(rest) {
        return format!("\\\\?\\{rest}");
    }
    if is_windows_unc_prefix(rest) {
        return format!("\\\\{}", &rest[4..]);
    }
    if is_windows_drive_prefix(rest) {
        return rest.to_string();
    }
    if prefix_mark == b'.' {
        // Non-drive device namespace (`\\.\PhysicalDrive0`)
        return format!("\\\\.\\{rest}");
    }
    // Other `\\?\…` — strip like drive/UNC (legacy behavior)
    rest.to_string()
}

#[cfg(windows)]
fn is_windows_volume_prefix(rest: &str) -> bool {
    let b = rest.as_bytes();
    b.len() >= 7
        && b[0].eq_ignore_ascii_case(&b'V')
        && b[1].eq_ignore_ascii_case(&b'O')
        && b[2].eq_ignore_ascii_case(&b'L')
        && b[3].eq_ignore_ascii_case(&b'U')
        && b[4].eq_ignore_ascii_case(&b'M')
        && b[5].eq_ignore_ascii_case(&b'E')
        && b[6] == b'{'
}

#[cfg(windows)]
fn is_windows_unc_prefix(rest: &str) -> bool {
    let b = rest.as_bytes();
    b.len() >= 4
        && b[0].eq_ignore_ascii_case(&b'U')
        && b[1].eq_ignore_ascii_case(&b'N')
        && b[2].eq_ignore_ascii_case(&b'C')
        && (b[3] == b'\\' || b[3] == b'/')
}

#[cfg(windows)]
fn is_windows_drive_prefix(rest: &str) -> bool {
    let b = rest.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

fn collapse_separator(s: &str, sep: char) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_sep = false;
    for ch in s.chars() {
        if ch == sep {
            if prev_sep {
                continue;
            }
            prev_sep = true;
            out.push(ch);
        } else {
            prev_sep = false;
            out.push(ch);
        }
    }
    out
}

/// Strip trailing `sep` unless doing so would destroy a filesystem root.
fn strip_trailing_separators(path: &str, sep: char) -> String {
    if path.is_empty() {
        return String::new();
    }
    let mut end = path.len();
    while end > 0 {
        let ch = match path[..end].chars().next_back() {
            Some(c) if c == sep => c,
            _ => break,
        };
        let prev = end - ch.len_utf8();
        let candidate = &path[..prev];
        if is_path_root_prefix(candidate, sep) {
            break;
        }
        end = prev;
    }
    path[..end].to_string()
}

/// True when `candidate` is a root that must keep its trailing separator,
/// or a drive letter (`C:`) that must stay as `C:\`.
fn is_path_root_prefix(candidate: &str, sep: char) -> bool {
    if candidate.is_empty() {
        // `/` or `\` alone — keep the separator
        return true;
    }
    if sep == '/' && candidate == "/" {
        return true;
    }
    #[cfg(windows)]
    {
        let b = candidate.as_bytes();
        // `C:` → keep `C:\`
        if b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            return true;
        }
        // Volume root `\\?\Volume{guid}` keeps trailing `\`
        // UNC share roots may drop the trailing sep (`\\server\share\` → `\\server\share`)
        if let Some(rest) = candidate.strip_prefix(r"\\?\") {
            if is_windows_volume_prefix(rest) {
                if let Some(close) = rest.find('}') {
                    return close + 1 == rest.len();
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = sep;
    }
    false
}

fn is_absolute_rendered(rendered: &str) -> bool {
    rendered.starts_with('/') || windows_drive_prefix(rendered).is_some()
}

/// True when the template string itself is absolute (not relative to source parent)
pub fn is_absolute_template(template: &str) -> bool {
    let trimmed = template.trim().replace('\\', "/");
    is_absolute_rendered(&trimmed)
}

/// Resolve `..` / `.` lexically without touching the filesystem (#126 S3)
fn lexically_normalize_path(path: &str) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in Path::new(path).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Canonicalize when the path exists otherwise resolve `..` lexically
fn resolve_single_path_for_under(path: &str) -> String {
    let path_raw = path.trim();
    if path_raw.is_empty() {
        return String::new();
    }
    let path_p = Path::new(path_raw);
    crate::file_open::asking_disk();
    if path_p.exists() {
        if let Ok(canonical) = path_p.canonicalize() {
            return normalize_db_path(&canonical.to_string_lossy());
        }
    }
    normalize_db_path(&lexically_normalize_path(path_raw).to_string_lossy())
}

/// Prefer canonicalize when both paths exist otherwise resolve `..` lexically
fn resolve_path_pair_for_under(path: &str, root: &str) -> (String, String) {
    let path_raw = path.trim();
    let root_raw = root.trim();
    if path_raw.is_empty() || root_raw.is_empty() {
        return (String::new(), String::new());
    }
    let path_p = Path::new(path_raw);
    let root_p = Path::new(root_raw);
    if path_p.exists() && root_p.exists() {
        if let (Ok(cp), Ok(cr)) = (path_p.canonicalize(), root_p.canonicalize()) {
            return (
                normalize_db_path(&cp.to_string_lossy()),
                normalize_db_path(&cr.to_string_lossy()),
            );
        }
    }
    (
        normalize_db_path(&lexically_normalize_path(path_raw).to_string_lossy()),
        normalize_db_path(&lexically_normalize_path(root_raw).to_string_lossy()),
    )
}

/// Compare already-resolved path / root strings (#126 S3)
fn path_is_under_resolved(path: &str, root: &str) -> bool {
    if path.is_empty() || root.is_empty() {
        return false;
    }
    #[cfg(windows)]
    {
        let path_cmp = path.to_ascii_lowercase();
        let root_cmp = root.to_ascii_lowercase();
        if path_cmp == root_cmp {
            return true;
        }
        let sep = std::path::MAIN_SEPARATOR;
        let prefix = if root_cmp.ends_with(sep) {
            root_cmp
        } else {
            format!("{root_cmp}{sep}")
        };
        path_cmp.starts_with(&prefix)
    }
    #[cfg(not(windows))]
    {
        if path == root {
            return true;
        }
        let sep = std::path::MAIN_SEPARATOR;
        let prefix = if root.ends_with(sep) {
            root.to_string()
        } else {
            format!("{root}{sep}")
        };
        path.starts_with(&prefix)
    }
}

/// True when `path` equals `root` or is a descendant after `normalize_db_path` (#124)
///
/// Root forms that already end with a separator (`/` `H:\`) must not gain another
/// separator or prefix matching breaks (#126 S3)
pub fn path_is_under(path: &str, root: &str) -> bool {
    let (path, root) = resolve_path_pair_for_under(path, root);
    path_is_under_resolved(&path, &root)
}

/// Resolve exclude / under roots once for a batch (#126 nit)
pub fn prepare_path_roots(roots: &[impl AsRef<str>]) -> Vec<String> {
    let mut out = Vec::with_capacity(roots.len());
    for root in roots {
        let resolved = resolve_single_path_for_under(root.as_ref());
        if !resolved.is_empty() {
            out.push(resolved);
        }
    }
    out
}

/// True when `path` is under any prepared root (roots already resolved) (#126 nit)
pub fn path_is_under_any_prepared(path: &str, prepared_roots: &[String]) -> bool {
    if prepared_roots.is_empty() {
        return false;
    }
    let path = resolve_single_path_for_under(path);
    prepared_roots
        .iter()
        .any(|root| path_is_under_resolved(&path, root))
}

/// True when `path` is under any of the given roots (#124)
pub fn path_is_under_any(path: &str, roots: &[impl AsRef<str>]) -> bool {
    roots.iter().any(|root| path_is_under(path, root.as_ref()))
}

/// True when `path` is absolute for the host OS (Windows includes UNC) (#126 S1)
pub fn is_absolute_user_path(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return false;
    }
    Path::new(trimmed).is_absolute()
}

fn windows_drive_prefix(rendered: &str) -> Option<char> {
    let mut chars = rendered.chars();
    let drive = chars.next()?;
    if !drive.is_ascii_alphabetic() {
        return None;
    }
    if chars.next() != Some(':') {
        return None;
    }
    match chars.next() {
        Some('/') | Some('\\') => Some(drive.to_ascii_uppercase()),
        _ => None,
    }
}

fn is_windows_drive_token(part: &str) -> bool {
    let bytes = part.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Ensure destination is unique by appending `_N` before the extension
/// `is_taken` may reject filesystem and DB-owned paths (#59)
pub fn unique_destination_avoiding<F>(desired: &Path, is_taken: F) -> PathBuf
where
    F: Fn(&Path) -> bool,
{
    if !is_taken(desired) {
        return desired.to_path_buf();
    }
    let parent = desired.parent().unwrap_or_else(|| Path::new("."));
    let stem = desired
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let ext = desired
        .extension()
        .and_then(|s| s.to_str())
        .map(|e| format!(".{}", e))
        .unwrap_or_default();

    for n in 2..10_000 {
        let candidate = parent.join(format!("{}_{}{}", stem, n, ext));
        if !is_taken(&candidate) {
            return candidate;
        }
    }
    desired.to_path_buf()
}

/// True when paths refer to the same file (dev/ino or Windows volume+index)
pub fn is_same_file_identity(a: &Path, b: &Path) -> bool {
    same_file::is_same_file(a, b).unwrap_or(false)
}

/// Durable filesystem identity for pending_move_to crash recovery (#66 S3)
///
/// Unix: `st_dev` + `st_ino`. Windows: volume serial + file index.
/// Same-volume rename preserves the index so dest can be matched to the
/// recorded source; cross-volume copy gets a new index (fall back to size/phash).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FsFileId {
    pub volume: u64,
    pub index: u64,
}

/// Read volume+index for an existing file path
pub fn read_fs_file_id(path: &Path) -> std::io::Result<Option<FsFileId>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = match fs::metadata(path) {
            Ok(m) if m.is_file() => m,
            Ok(_) => return Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        Ok(Some(FsFileId {
            volume: meta.dev(),
            index: meta.ino(),
        }))
    }
    #[cfg(windows)]
    {
        // std MetadataExt::{volume_serial_number,file_index} need unstable
        // `windows_by_handle` — use GetFileInformationByHandle via winapi-util.
        // If the index cannot be read, degrade to None so pending recovery falls
        // back to size/phash only (do not fail the move).
        let handle = match winapi_util::Handle::from_path_any(path) {
            Ok(h) => h,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Ok(None),
        };
        match handle.as_file().metadata() {
            Ok(m) if m.is_file() => {}
            Ok(_) => return Ok(None),
            Err(_) => return Ok(None),
        }
        let info = match winapi_util::file::information(&handle) {
            Ok(info) => info,
            Err(_) => return Ok(None),
        };
        Ok(Some(FsFileId {
            volume: info.volume_serial_number(),
            index: info.file_index(),
        }))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Ok(None)
    }
}

/// Number of the disk or network share that holds `path`, 0 when unknown. Only Windows has
/// one that belongs to the disk: elsewhere the next disk in the same place gets it too
pub fn disk_number(path: &Path) -> u64 {
    #[cfg(windows)]
    {
        winapi_util::Handle::from_path_any(path)
            .and_then(|handle| winapi_util::file::information(&handle))
            .map_or(0, |info| info.volume_serial_number())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        0
    }
}

/// True when both IDs share a volume (rename keeps index; cross-volume does not)
pub fn fs_file_id_same_volume(a: FsFileId, b: FsFileId) -> bool {
    a.volume != 0 && a.volume == b.volume
}

/// True when `desired` already exists on disk and is not the same file as `source`
pub fn destination_collides(source: &Path, desired: &Path) -> bool {
    if is_same_file_identity(source, desired) || paths_equal(source, desired) {
        return false;
    }
    desired.exists()
}

/// Result of a safe overwrite move; `backup` goes away only after DB commit succeeds
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverwriteMoveResult {
    pub backup: Option<PathBuf>,
    pub case_only: bool,
}

#[allow(non_upper_case_globals)]
const idam_bak_suffix: &str = ".idam-bak";

#[allow(non_upper_case_globals)]
const idam_tmp_prefix: &str = ".idam-tmp-";

/// True when `path` is an overwrite sidecar (`.idam-bak` / `.idam-bak-N` / `.idam-tmp-*`)
/// Crash recovery (#50) must never heal Files.path onto these leftovers (#59)
/// Uses ends_with / numeric suffix so `x.idam-bak.mp4` is not treated as a sidecar
pub fn is_idam_transient_path(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if name.starts_with(idam_tmp_prefix) {
        return true;
    }
    if name.ends_with(idam_bak_suffix) {
        return true;
    }
    // allocate_backup_path may use Demo.mp4.idam-bak-2
    if let Some(idx) = name.rfind(idam_bak_suffix) {
        let after = &name[idx + idam_bak_suffix.len()..];
        if let Some(num) = after.strip_prefix('-') {
            return !num.is_empty() && num.chars().all(|c| c.is_ascii_digit());
        }
    }
    false
}

/// Sibling `.idam-bak` path for an overwrite destination (primary name only)
pub fn primary_idam_bak_path(dest: &Path) -> PathBuf {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let name = dest
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    parent.join(format!("{name}{idam_bak_suffix}"))
}

/// Result of looking up occupant `.idam-bak` beside an overwrite destination (B1)
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OccupantBakLookup {
    /// Only the primary `name.idam-bak` exists
    Primary(PathBuf),
    /// No bak beside dest
    Missing,
    /// Numbered `.idam-bak-N` present (alone or with primary) refuse recovery
    Ambiguous { extras: Vec<PathBuf> },
}

/// Crash recovery accepts only the main-name `.idam-bak` (never `-N` lexicographic pick)
pub fn lookup_occupant_bak(dest: &Path) -> OccupantBakLookup {
    let primary = primary_idam_bak_path(dest);
    let primary_ok = primary.is_file();
    let mut extras: Vec<PathBuf> = Vec::new();
    let Some(parent) = dest.parent() else {
        return if primary_ok {
            OccupantBakLookup::Primary(primary)
        } else {
            OccupantBakLookup::Missing
        };
    };
    let Some(name) = dest.file_name().and_then(|s| s.to_str()) else {
        return if primary_ok {
            OccupantBakLookup::Primary(primary)
        } else {
            OccupantBakLookup::Missing
        };
    };
    let prefix = format!("{name}{idam_bak_suffix}-");
    if let Ok(entries) = fs::read_dir(parent) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let fname = entry.file_name();
            let Some(fname) = fname.to_str() else {
                continue;
            };
            if let Some(num) = fname.strip_prefix(&prefix) {
                if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
                    extras.push(path);
                }
            }
        }
    }
    extras.sort();
    if !extras.is_empty() {
        return OccupantBakLookup::Ambiguous { extras };
    }
    if primary_ok {
        OccupantBakLookup::Primary(primary)
    } else {
        OccupantBakLookup::Missing
    }
}

/// Walk configured library roots for leftover overwrite sidecars (#59)
pub fn scan_idam_transient_leftovers(roots: &[impl AsRef<Path>]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for root in roots {
        let root = root.as_ref();
        if !root.is_dir() {
            continue;
        }
        for entry in WalkDir::new(root)
            .follow_links(false)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.into_path();
            if is_idam_transient_path(&path) {
                found.push(path);
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

/// Atomically rename without overwriting an existing destination (#92)
///
/// - Linux: `renameat2(..., RENAME_NOREPLACE)` then hard-link fallback
/// - macOS: `renamex_np(..., RENAME_EXCL)` then hard-link fallback
/// - Other Unix: hard-link then unlink source
/// - Windows: `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`
///   (Rust `fs::rename` replaces on Windows and must not be used here)
///
/// Returns `ErrorKind::AlreadyExists` when `dest` is occupied
/// Returns EXDEV / `ERROR_NOT_SAME_DEVICE` (raw 17) when a same-volume rename is impossible
pub fn rename_noreplace(source: &Path, dest: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        rename_noreplace_linux(source, dest)
    }
    #[cfg(target_os = "macos")]
    {
        rename_noreplace_macos(source, dest)
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
    {
        rename_noreplace_hardlink_fallback(source, dest)
    }
    #[cfg(windows)]
    {
        rename_noreplace_windows(source, dest)
    }
    #[cfg(not(any(unix, windows)))]
    {
        fs::rename(source, dest)
    }
}

#[cfg(unix)]
fn path_to_cstring(path: &Path) -> std::io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path contains interior NUL byte",
        )
    })
}

/// True when the FS rejected noreplace flags (caller should use hard-link fallback)
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn rename_noreplace_unsupported(err: &std::io::Error) -> bool {
    // Compare with == so identical ENOTSUP/EOPNOTSUPP values (Linux) stay clippy-clean
    match err.raw_os_error() {
        Some(code) => {
            code == libc::ENOSYS
                || code == libc::EINVAL
                || code == libc::EOPNOTSUPP
                || code == libc::ENOTSUP
        }
        None => false,
    }
}

#[cfg(target_os = "linux")]
fn rename_noreplace_linux(source: &Path, dest: &Path) -> std::io::Result<()> {
    let src_c = path_to_cstring(source)?;
    let dst_c = path_to_cstring(dest)?;
    // SAFETY: src_c/dst_c are owned NUL-terminated paths valid for this call
    // AT_FDCWD means paths are resolved relative to the process cwd
    // RENAME_NOREPLACE refuses to replace an existing dest (EEXIST)
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            src_c.as_ptr(),
            libc::AT_FDCWD,
            dst_c.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    if rename_noreplace_unsupported(&err) {
        return rename_noreplace_hardlink_fallback(source, dest);
    }
    Err(err)
}

#[cfg(target_os = "macos")]
fn rename_noreplace_macos(source: &Path, dest: &Path) -> std::io::Result<()> {
    let src_c = path_to_cstring(source)?;
    let dst_c = path_to_cstring(dest)?;
    // SAFETY: src_c/dst_c are owned NUL-terminated paths valid for this call
    // RENAME_EXCL fails with EEXIST when dest already exists
    let rc = unsafe { libc::renamex_np(src_c.as_ptr(), dst_c.as_ptr(), libc::RENAME_EXCL) };
    if rc == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    if rename_noreplace_unsupported(&err) {
        return rename_noreplace_hardlink_fallback(source, dest);
    }
    Err(err)
}

#[cfg(unix)]
fn is_cross_device_io_error(err: &std::io::Error) -> bool {
    // CrossesDevices ErrorKind is still unstable on our MSRV; match EXDEV directly
    err.raw_os_error() == Some(libc::EXDEV)
}

/// Atomic no-overwrite when noreplace rename is unavailable: hard_link then unlink source
///
/// `hard_link` fails with AlreadyExists if dest exists (no silent replace)
/// Cross-device hard links return EXDEV so callers can copy with create_new
/// Other hard_link failures (no hard-link support): recheck dest free then `fs::rename`
/// so same-volume large files do not fall into a full copy
#[cfg(unix)]
fn rename_noreplace_hardlink_fallback(source: &Path, dest: &Path) -> std::io::Result<()> {
    match fs::hard_link(source, dest) {
        Ok(()) => {
            remove_moved_source(source, dest, None)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists || is_cross_device_io_error(&e) => {
            Err(e)
        }
        Err(_hard_link_err) => {
            // FS lacks hard links or noreplace; avoid whole-file copy on same volume
            if dest.exists() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "destination already exists",
                ));
            }
            fs::rename(source, dest)
        }
    }
}

/// Windows no-overwrite rename via MoveFileExW with flags 0
///
/// Do not use `std::fs::rename` here: on Windows it replaces an existing dest
/// (`MOVEFILE_REPLACE_EXISTING`). Flags 0 refuses replace (`ERROR_ALREADY_EXISTS`)
/// and returns `ERROR_NOT_SAME_DEVICE` across volumes for the copy fallback.
#[cfg(windows)]
fn rename_noreplace_windows(source: &Path, dest: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileExW(
            lp_existing_file_name: *const u16,
            lp_new_file_name: *const u16,
            dw_flags: u32,
        ) -> i32;
    }

    fn path_to_wide(path: &Path) -> std::io::Result<Vec<u16>> {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.iter().any(|&c| c == 0) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "path contains interior NUL wide char",
            ));
        }
        wide.push(0);
        Ok(wide)
    }

    let from = path_to_wide(source)?;
    let to = path_to_wide(dest)?;
    // SAFETY: from/to are owned NUL-terminated UTF-16 paths valid for this call
    // dwFlags=0 omits MOVEFILE_REPLACE_EXISTING so occupied dest fails
    let ok = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) };
    if ok != 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Move `source` to `dest` creating parent dirs
/// Prefers no-overwrite rename falls back to copy+remove on cross-device errors (#92)
pub fn move_file(source: &Path, dest: &Path) -> Result<()> {
    move_file_inner(source, dest, false)
}

/// Overwrite `dest` safely: backup → rename or temp-copy → restore backup on failure
pub fn move_file_overwrite(source: &Path, dest: &Path) -> Result<OverwriteMoveResult> {
    move_file_overwrite_inner(source, dest, false)
}

/// Test helper force the copy+remove fallback path (simulates cross-device rename)
#[cfg(test)]
pub fn move_file_via_copy(source: &Path, dest: &Path) -> Result<()> {
    move_file_inner(source, dest, true)
}

/// Test-only: something happens in the middle of a move
#[cfg(test)]
pub mod copy_fault {
    use std::cell::RefCell;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum When {
        /// The replaced file is set aside, nothing is copied yet
        BackedUp,
        /// Half is copied; the move stops here and leaves its files, like in a power cut
        HalfCopied,
        /// The copy is complete but does not have its final name yet
        Copied,
        /// It has its final name, the source is still there
        Renamed,
        /// The source was found to be the same as the copy
        Compared,
    }

    type Hook = (When, Box<dyn FnOnce()>);

    thread_local! {
        #[allow(non_upper_case_globals)]
        static copy_hook: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    /// The next move on this thread copies, like between two drives, and runs `hook`
    pub fn arm_copy_at(when: When, hook: impl FnOnce() + 'static) {
        copy_hook.with(|h| *h.borrow_mut() = Some((when, Box::new(hook))));
    }

    pub fn arm_copy(hook: impl FnOnce() + 'static) {
        arm_copy_at(When::Copied, hook);
    }

    pub fn arm_crash_mid_copy() {
        arm_copy_at(When::HalfCopied, || {});
    }

    pub fn copy_armed() -> bool {
        copy_hook.with(|h| h.borrow().is_some())
    }

    pub fn armed_at(now: When) -> bool {
        copy_hook.with(|h| h.borrow().as_ref().is_some_and(|(when, _)| *when == now))
    }

    pub fn run_copy_hook(now: When) {
        if armed_at(now) {
            if let Some((_, hook)) = copy_hook.with(|h| h.borrow_mut().take()) {
                hook();
            }
        }
    }
}

/// Test helper force cross-volume overwrite path (backup + temp copy + sync)
#[cfg(any(test, feature = "test-support"))]
pub fn move_file_overwrite_via_copy(
    source: &Path,
    dest: &Path,
) -> Result<OverwriteMoveResult> {
    move_file_overwrite_inner(source, dest, true)
}

fn bak_path_hint(backup: Option<&Path>) -> String {
    match backup {
        Some(p) => p.display().to_string(),
        None => "(no bak)".to_string(),
    }
}

/// Restore files after a failed DB commit following overwrite
pub fn restore_overwrite_files(
    source: &Path,
    dest: &Path,
    backup: Option<&Path>,
) -> Result<()> {
    // Prefer moving dest (new content) back to source when source is gone
    if !source.exists() && dest.exists() && !is_same_file_identity(source, dest) {
        move_file(dest, source).with_context(|| {
            format!(
                "Failed to restore source from dest; occupant backup at {}",
                bak_path_hint(backup)
            )
        })?;
    }
    if let Some(bak) = backup {
        if bak.exists() {
            if dest.exists() && !is_same_file_identity(bak, dest) {
                // Another move may have put its own video here
                if !same_content(source, dest).unwrap_or(false) {
                    anyhow::bail!(
                        "{} is not removed; occupant backup at {}",
                        dest.display(),
                        bak.display()
                    );
                }
                let _ = remove_file_even_read_only(dest);
            }
            fs::rename(bak, dest).with_context(|| {
                format!(
                    "Failed to restore backup {} → {} (occupant backup at {})",
                    bak.display(),
                    dest.display(),
                    bak.display()
                )
            })?;
        }
    }
    Ok(())
}

fn allocate_backup_path(dest: &Path) -> PathBuf {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let name = dest
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let primary = parent.join(format!("{name}{idam_bak_suffix}"));
    if !primary.exists() {
        return primary;
    }
    for n in 2..10_000 {
        let candidate = parent.join(format!("{name}{idam_bak_suffix}-{n}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    primary
}

/// Start of every temp name used for copies to `dest`, so recovery can find its own
fn temp_name_prefix(dest: &Path) -> String {
    use std::hash::{Hash, Hasher};
    let name = dest.file_name().unwrap_or_default().to_string_lossy();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    normalize_db_path(&name).hash(&mut hasher);
    format!("{idam_tmp_prefix}{:016x}-", hasher.finish())
}

fn allocate_temp_path(dest: &Path) -> PathBuf {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    parent.join(format!(
        "{}{}-{}",
        temp_name_prefix(dest),
        std::process::id(),
        nanos
    ))
}

/// Delete half copies left by an interrupted move to `dest`
/// Only call while the source file is still in place
pub fn discard_unfinished_copies(dest: &Path) {
    let prefix = temp_name_prefix(dest);
    let Some(Ok(entries)) = dest.parent().map(fs::read_dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            if let Err(e) = remove_file_even_read_only(&entry.path()) {
                eprintln!("warn: unfinished copy {} not removed: {e}", entry.path().display());
            }
        }
    }
}

fn move_file_overwrite_inner(
    source: &Path,
    dest: &Path,
    force_copy: bool,
) -> Result<OverwriteMoveResult> {
    if !source.is_file() {
        anyhow::bail!("Source is not a file: {}", source.display());
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).with_context(|| {
            format!("Failed to create destination directory {}", parent.display())
        })?;
    }

    // Same inode / file index → case-only (or hard-link) rename; never delete self
    if is_same_file_identity(source, dest) {
        if source != dest {
            fs::rename(source, dest).with_context(|| {
                format!(
                    "Failed case-only rename {} → {}",
                    source.display(),
                    dest.display()
                )
            })?;
        }
        return Ok(OverwriteMoveResult {
            backup: None,
            case_only: true,
        });
    }

    let mut backup: Option<PathBuf> = None;
    if dest.exists() {
        let bak = allocate_backup_path(dest);
        fs::rename(dest, &bak).with_context(|| {
            format!(
                "Failed to backup destination {} → {}",
                dest.display(),
                bak.display()
            )
        })?;
        backup = Some(bak);
    }
    #[cfg(test)]
    copy_fault::run_copy_hook(copy_fault::When::BackedUp);

    #[cfg(any(test, feature = "test-support"))]
    let inject_move_fail = overwrite_fault::should_fail_after_backup();
    #[cfg(not(any(test, feature = "test-support")))]
    let inject_move_fail = false;

    let move_result = if inject_move_fail {
        Err(anyhow::anyhow!("injected overwrite failure after backup"))
    } else {
        // Nothing is replaced: whatever is at `dest` now belongs to another move
        move_file_inner(source, dest, force_copy)
    };

    if let Err(e) = move_result {
        if copy_was_kept(&e) {
            return Err(e).context(format!(
                "the replaced file is at {}",
                bak_path_hint(backup.as_deref())
            ));
        }
        match restore_overwrite_after_fs_error(dest, backup.as_deref()) {
            Ok(()) => return Err(e),
            Err(rb) => {
                // Combined error like the injected-fail path: include bak so callers
                // (commands) can surface it and write ErrorLog
                let bak_hint = bak_path_hint(backup.as_deref());
                let message = format!(
                    "overwrite failed and restore also failed; occupant may remain at {bak_hint}"
                );
                let detail = format!("{rb:#}");
                eprintln!("path_template: {message}; restore: {detail}");
                return Err(e).context(NotPutBack(format!("{message}; restore: {detail}")));
            }
        }
    }

    Ok(OverwriteMoveResult {
        backup,
        case_only: false,
    })
}

/// Put the replaced file back. Our own copy is gone by now, so a file at `dest` belongs to
/// somebody else and stays.
fn restore_overwrite_after_fs_error(
    dest: &Path,
    backup: Option<&Path>,
) -> Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    if overwrite_fault::should_fail_restore() {
        anyhow::bail!(
            "injected restore failure; occupant backup at {}",
            bak_path_hint(backup)
        );
    }
    if let Some(bak) = backup {
        // Its drive is away: nothing is put back, so this is no success
        if !bak.exists() {
            anyhow::bail!("{} cannot be reached; is its drive connected?", bak.display());
        }
        rename_free(bak, dest).with_context(|| {
            format!(
                "Failed to restore backup {} → {} (occupant backup at {})",
                bak.display(),
                dest.display(),
                bak.display()
            )
        })?;
    }
    Ok(())
}

/// The overwrite failed and the file it set aside still has its `.idam-bak` name
#[derive(Debug)]
struct NotPutBack(String);

impl std::fmt::Display for NotPutBack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Keep `pending_move_to` then, so recovery can put the file back.
pub fn old_file_not_put_back(err: &anyhow::Error) -> bool {
    err.is::<NotPutBack>()
}

fn move_file_inner(source: &Path, dest: &Path, force_copy: bool) -> Result<()> {
    #[cfg(test)]
    let force_copy = force_copy || copy_fault::copy_armed();
    if is_same_file_identity(source, dest) || source == dest {
        if source != dest {
            // Case-only / hard-link identity rename; dest is the same file
            fs::rename(source, dest).with_context(|| {
                format!(
                    "Failed same-file rename {} → {}",
                    source.display(),
                    dest.display()
                )
            })?;
        }
        return Ok(());
    }
    if !source.is_file() {
        anyhow::bail!("Source is not a file: {}", source.display());
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).with_context(|| {
            format!("Failed to create destination directory {}", parent.display())
        })?;
    }

    if !force_copy {
        match rename_free(source, dest) {
            Ok(()) => return Ok(()),
            Err(rename_err) if rename_err.kind() == std::io::ErrorKind::AlreadyExists => {
                anyhow::bail!(
                    "Destination already exists (refusing to overwrite): {}",
                    dest.display()
                );
            }
            Err(e) if copy_is_pointless(&e) => return Err(refused_rename(e, source, dest)),
            Err(e) if is_both_kept(&e) => return Err(e.into()),
            Err(rename_err) => {
                return copy_then_remove(source, dest, Some(rename_err));
            }
        }
    }

    copy_then_remove(source, dest, None)
}

/// Let the owner write to a read-only file; returns the permissions to put back
fn clear_read_only(path: &Path) -> std::io::Result<Option<fs::Permissions>> {
    let read_only = fs::metadata(path)?.permissions();
    if !read_only.readonly() {
        return Ok(None);
    }
    let mut writable = read_only.clone();
    #[cfg(unix)]
    std::os::unix::fs::PermissionsExt::set_mode(&mut writable, 0o600);
    // The lint is about Unix, where this would let everyone write
    #[cfg(not(unix))]
    #[allow(clippy::permissions_set_readonly_false)]
    writable.set_readonly(false);
    fs::set_permissions(path, writable)?;
    Ok(Some(read_only))
}

/// Windows refuses to delete read-only files, though renaming them is fine
pub(crate) fn remove_file_even_read_only(path: &Path) -> std::io::Result<()> {
    let refused = match fs::remove_file(path) {
        Err(e) if cfg!(windows) => e,
        done => return done,
    };
    let Some(read_only) = clear_read_only(path)? else {
        return Err(refused);
    };
    fs::remove_file(path).inspect_err(|_| {
        let _ = fs::set_permissions(path, read_only);
    })
}

/// The new file is complete, but nobody can tell whether the source still exists
#[derive(Debug)]
struct BothKept(std::io::Error);

impl std::fmt::Display for BothKept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cannot check the source, so the new file stays: {}", self.0)
    }
}

impl std::error::Error for BothKept {}

fn is_both_kept(err: &std::io::Error) -> bool {
    err.get_ref().is_some_and(|inner| inner.is::<BothKept>())
}

/// The move failed, yet its new file stays because it may be the only one left.
/// Keep `pending_move_to` then, so recovery can finish the move.
pub fn copy_was_kept(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|e| e.downcast_ref::<std::io::Error>().is_some_and(is_both_kept))
}

/// What the source was when its copy started
#[derive(PartialEq)]
struct SourceState {
    len: u64,
    modified: Option<std::time::SystemTime>,
    id: Option<FsFileId>,
}

impl SourceState {
    fn read(source: &Path) -> std::io::Result<Self> {
        let meta = fs::metadata(source)?;
        Ok(Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            id: read_fs_file_id(source).ok().flatten(),
        })
    }

    /// `copy` tells the truth when only the date or the id differs: a downloader may set the
    /// date late, and some network drives change ids
    fn is_still(&self, now: &Self, source: &Path, copy: &Path) -> bool {
        self.len == now.len
            && ((self.modified == now.modified && self.id == now.id)
                || same_content(source, copy).unwrap_or(false))
    }
}

/// Two separate files with the same bytes; false for two names of one file,
/// so the caller may delete one of them
pub fn same_content(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::io::{BufRead, BufReader};
    if is_same_file_identity(a, b) {
        return Ok(false);
    }
    let (a, b) = (fs::File::open(a)?, fs::File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let mut a = BufReader::with_capacity(1 << 20, a);
    let mut b = BufReader::with_capacity(1 << 20, b);
    loop {
        let (left, right) = (a.fill_buf()?, b.fill_buf()?);
        let n = left.len().min(right.len());
        if n == 0 {
            return Ok(left.is_empty() && right.is_empty());
        }
        if left[..n] != right[..n] {
            return Ok(false);
        }
        a.consume(n);
        b.consume(n);
    }
}

/// Last step of a copy: `dest` is complete, so `source` goes, if it is still what was copied.
///
/// A delete can be done and still report an error (network drives), so `dest` is only
/// taken back when the source is certainly there.
fn remove_moved_source(
    source: &Path,
    dest: &Path,
    copied: Option<&SourceState>,
) -> std::io::Result<()> {
    if let Some(copied) = copied {
        let checked = SourceState::read(source).and_then(|now| {
            let same = copied.is_still(&now, source, dest);
            #[cfg(test)]
            copy_fault::run_copy_hook(copy_fault::When::Compared);
            // Comparing takes minutes: somebody may have written to it meanwhile
            Ok(same && SourceState::read(source)? == now)
        });
        match checked {
            Ok(true) => {}
            Ok(false) => {
                let _ = remove_file_even_read_only(dest);
                return Err(std::io::Error::other("the file changed while it was being moved"));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(std::io::Error::other(BothKept(e))),
        }
    }
    let Err(refused) = remove_file_even_read_only(source) else {
        return Ok(());
    };
    match source.try_exists() {
        Ok(false) => Ok(()),
        Ok(true) => {
            let _ = remove_file_even_read_only(dest);
            Err(refused)
        }
        Err(_) => Err(std::io::Error::other(BothKept(refused))),
    }
}

/// Another program has the file open, often only for a moment (a thumbnail, a virus scan):
/// how many milliseconds to wait before each new try, empty when waiting does not help
fn busy_waits(err: &std::io::Error) -> &'static [u64] {
    match err.raw_os_error() {
        #[cfg(unix)]
        Some(libc::EBUSY) => &[100, 200, 400, 800, 1500],
        // ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION
        #[cfg(windows)]
        Some(32 | 33) => &[100, 200, 400, 800, 1500],
        // ERROR_ACCESS_DENIED: mostly a missing permission, which stays missing
        #[cfg(windows)]
        Some(5) => &[100, 200],
        _ => &[],
    }
}

fn retry_while_busy(mut attempt: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        let Err(e) = attempt() else {
            return Ok(());
        };
        let Some(wait) = busy_waits(&e).get(tries) else {
            return Err(e);
        };
        std::thread::sleep(std::time::Duration::from_millis(*wait));
        tries += 1;
    }
}

/// Rename to a name nobody uses; never replaces a file
fn rename_free(from: &Path, to: &Path) -> std::io::Result<()> {
    retry_while_busy(|| match rename_noreplace(from, to) {
        // Windows: its raw call rejects paths over 260 characters, std's does not
        Err(e) if cfg!(windows) && e.kind() != std::io::ErrorKind::AlreadyExists && !to.exists() => {
            fs::rename(from, to)
        }
        done => done,
    })
}

/// The rename was refused for a reason that also refuses deleting the source after a copy
fn copy_is_pointless(rename_err: &std::io::Error) -> bool {
    #[cfg(unix)]
    let refusals = [libc::EACCES, libc::EPERM, libc::EROFS];
    #[cfg(windows)]
    let refusals: [i32; 0] = [];
    !busy_waits(rename_err).is_empty() || rename_err.raw_os_error().is_some_and(|code| refusals.contains(&code))
}

fn refused_rename(err: std::io::Error, source: &Path, dest: &Path) -> anyhow::Error {
    anyhow::Error::new(err).context(format!(
        "Cannot rename {} → {}: another program is using the file, or changing it is not allowed",
        source.display(),
        dest.display()
    ))
}

/// A copy is dated today; give it the date of the original. Not worth failing a move for.
fn keep_modified(copy: &fs::File, original: &fs::Metadata) {
    if let Err(e) = original.modified().and_then(|date| copy.set_modified(date)) {
        eprintln!("warn: modified date not kept after copy: {e}");
    }
}

/// macOS copies the access rules too: a rule against deleting makes a temp file that stays forever
#[cfg(target_os = "macos")]
fn may_not_be_deleted(source: &Path) -> bool {
    // _DELETE_OK in <sys/unistd.h>
    #[allow(non_upper_case_globals)]
    const delete_ok: libc::c_int = 1 << 12;
    let Ok(path) = path_to_cstring(source) else {
        return false;
    };
    // SAFETY: path is an owned NUL-terminated path valid for this call
    let refused = unsafe { libc::access(path.as_ptr(), delete_ok) } != 0;
    let code = std::io::Error::last_os_error().raw_os_error();
    refused && matches!(code, Some(libc::EACCES | libc::EPERM))
}

/// Like `sync_all`, which on macOS asks the drive to empty its cache as well. Many network
/// drives cannot do that; a plain sync is what they offer.
fn sync_file(file: &fs::File) -> std::io::Result<()> {
    let synced = file.sync_all();
    #[cfg(target_os = "macos")]
    let synced = or_plain_sync(synced, || {
        // SAFETY: the descriptor belongs to `file`, which is open during this call
        match unsafe { libc::fsync(std::os::fd::AsRawFd::as_raw_fd(file)) } {
            0 => Ok(()),
            _ => Err(std::io::Error::last_os_error()),
        }
    });
    synced
}

#[cfg(target_os = "macos")]
fn or_plain_sync(
    full: std::io::Result<()>,
    plain: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    match full.as_ref().err().and_then(std::io::Error::raw_os_error) {
        Some(libc::ENOTSUP | libc::ENOTTY | libc::EINVAL) => plain(),
        _ => full,
    }
}

/// Only now is the final name on the disk: unplugged earlier, the drive may still have the
/// temp name, and the source would be gone
fn sync_final_name(dest: &Path) -> std::io::Result<()> {
    // Windows and Samba sync only what is open for writing
    let read_only = if cfg!(windows) { clear_read_only(dest)? } else { None };
    let synced = retry_while_busy(|| {
        match fs::OpenOptions::new().read(true).write(true).open(dest) {
            Err(e) if cfg!(unix) && e.kind() == std::io::ErrorKind::PermissionDenied => {
                // The video may not be written to
                match sync_file(&fs::File::open(dest)?) {
                    // Its bytes were synced before it got its name; more is not possible here
                    Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Ok(()),
                    done => done,
                }
            }
            opened => sync_file(&opened?),
        }
    });
    if let Some(read_only) = read_only {
        fs::set_permissions(dest, read_only)?;
    }
    synced?;
    #[cfg(target_os = "linux")]
    if let Some(folder) = dest.parent() {
        use std::io::ErrorKind::{InvalidInput, PermissionDenied, Unsupported};
        match fs::File::open(folder).and_then(|folder| folder.sync_all()) {
            // Some network drives cannot sync a folder
            Err(e) if !matches!(e.kind(), InvalidInput | PermissionDenied | Unsupported) => {
                return Err(e);
            }
            _ => {}
        }
    }
    Ok(())
}

/// The move failed and its copy could not be removed
#[derive(Debug)]
struct CopyLeft(PathBuf);

impl std::fmt::Display for CopyLeft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "its copy could not be removed and may still be at {}", self.0.display())
    }
}

/// Where the copy of a failed move stays, because its drive is away or refuses
pub fn copy_left_behind(err: &anyhow::Error) -> Option<&Path> {
    err.downcast_ref::<CopyLeft>().map(|left| left.0.as_path())
}

/// Remove our own copy after a failed move
fn take_back(copy: &Path, err: anyhow::Error) -> anyhow::Error {
    let _ = remove_file_even_read_only(copy);
    // Without its folder nobody can tell: the drive is away
    if copy.exists() || !copy.parent().is_some_and(Path::exists) {
        return err.context(CopyLeft(copy.to_path_buf()));
    }
    err
}

/// Cross-device (or forced) copy that never overwrites
///
/// Copies to a temp name first: `dest` only ever shows a complete file
fn copy_then_remove(
    source: &Path,
    dest: &Path,
    rename_err: Option<std::io::Error>,
) -> Result<()> {
    let refuse_existing = || {
        anyhow::anyhow!(
            "Destination already exists (refusing to overwrite): {}",
            dest.display()
        )
    };
    // Checked again by the final rename; this one saves a pointless copy
    if dest.exists() {
        return Err(refuse_existing());
    }
    let tmp = allocate_temp_path(dest);
    let copied = SourceState::read(source)
        .with_context(|| format!("Failed to stat source {}", source.display()))?;
    let src_meta = fs::metadata(source)
        .with_context(|| format!("Failed to stat source {}", source.display()))?;
    // It cannot be deleted afterwards, and its copy would be locked too
    #[cfg(target_os = "macos")]
    if std::os::macos::fs::MetadataExt::st_flags(&src_meta)
        & (libc::UF_IMMUTABLE | libc::UF_APPEND | libc::SF_IMMUTABLE | libc::SF_APPEND)
        != 0
    {
        anyhow::bail!("{} is locked in Finder; unlock it first", source.display());
    }
    #[cfg(target_os = "macos")]
    if may_not_be_deleted(source) {
        anyhow::bail!("{} may not be deleted, so it cannot be moved", source.display());
    }

    #[cfg(test)]
    if copy_fault::armed_at(copy_fault::When::HalfCopied) {
        fs::write(&tmp, b"half")?;
        copy_fault::run_copy_hook(copy_fault::When::HalfCopied);
        anyhow::bail!("injected crash mid-copy");
    }

    let open_new = |create: bool| {
        fs::OpenOptions::new()
            .write(true)
            .create_new(create)
            .open(&tmp)
            .with_context(|| format!("Failed to open {}", tmp.display()))
    };
    // Opened before it gets the permissions of the source, which may forbid writing
    #[cfg(unix)]
    let dest_file = open_new(true)?;

    let copy_result = (|| -> Result<()> {
        // Unlike a copy of the bytes alone, this keeps Finder tags and other attributes
        fs::copy(source, &tmp).with_context(|| {
            let after = rename_err.as_ref().map(|e| format!("Rename failed ({e}), then "));
            format!(
                "{}failed copying {} → {}",
                after.unwrap_or_default(),
                source.display(),
                tmp.display()
            )
        })?;
        // Windows neither copies to an open file, nor renames or unlinks one: closed at the end
        #[cfg(not(unix))]
        let dest_file = {
            clear_read_only(&tmp)
                .with_context(|| format!("Failed to make {} writable", tmp.display()))?;
            open_new(false)?
        };
        keep_modified(&dest_file, &src_meta);
        dest_file
            .set_permissions(src_meta.permissions())
            .with_context(|| {
                format!("Failed to set permissions on {}", dest.display())
            })?;
        sync_file(&dest_file)
            .with_context(|| format!("Failed to sync_all {}", dest.display()))?;
        // Verify size matches before unlinking source
        let src_len = src_meta.len();
        let dest_len = dest_file
            .metadata()
            .with_context(|| format!("Failed to stat dest {}", dest.display()))?
            .len();
        if src_len != dest_len {
            anyhow::bail!(
                "Copy verify failed: source len {src_len} != dest len {dest_len} ({})",
                dest.display()
            );
        }
        Ok(())
    })();
    // Some network drives do not rename or remove an open file
    #[cfg(unix)]
    drop(dest_file);

    #[cfg(test)]
    copy_fault::run_copy_hook(copy_fault::When::Copied);
    if let Err(e) = copy_result {
        return Err(take_back(&tmp, e));
    }
    if let Err(e) = rename_free(&tmp, dest) {
        let err = if e.kind() == std::io::ErrorKind::AlreadyExists {
            refuse_existing()
        } else {
            anyhow::Error::new(e).context(format!(
                "Failed to rename temp {} → {}",
                tmp.display(),
                dest.display()
            ))
        };
        if matches!(source.try_exists(), Ok(true)) {
            return Err(take_back(&tmp, err));
        }
        // The copy may be the only file left: give it a name that no cleanup takes
        let free = unique_destination_avoiding(dest, |path| path.exists());
        let kept = if rename_free(&tmp, &free).is_ok() { free } else { tmp };
        return Err(err.context(format!(
            "{} may be gone; its complete copy is at {}",
            source.display(),
            kept.display()
        )));
    }

    #[cfg(test)]
    copy_fault::run_copy_hook(copy_fault::When::Renamed);
    let moved = match sync_final_name(dest) {
        Ok(()) => remove_moved_source(source, dest, Some(&copied)),
        Err(e) if matches!(source.try_exists(), Ok(true)) => Err(e),
        Err(e) => Err(std::io::Error::other(BothKept(e))),
    };
    let Err(e) = moved else {
        return Ok(());
    };
    let kept = is_both_kept(&e);
    let err = anyhow::Error::new(e).context(format!(
        "Copied to {} but failed to remove source {}",
        dest.display(),
        source.display()
    ));
    Err(if kept { err } else { take_back(dest, err) })
}

/// Test-only fault injection for overwrite after backup is in place
#[cfg(any(test, feature = "test-support"))]
pub mod overwrite_fault {
    use std::cell::Cell;

    thread_local! {
        #[allow(non_upper_case_globals)]
        static fail_after_backup: Cell<bool> = const { Cell::new(false) };
        #[allow(non_upper_case_globals)]
        static fail_restore: Cell<bool> = const { Cell::new(false) };
    }

    pub fn arm_fail_after_backup() {
        fail_after_backup.with(|f| f.set(true));
    }

    pub fn arm_fail_restore() {
        fail_restore.with(|f| f.set(true));
    }

    pub fn clear() {
        fail_after_backup.with(|f| f.set(false));
        fail_restore.with(|f| f.set(false));
    }

    pub fn should_fail_after_backup() -> bool {
        fail_after_backup.with(|f| {
            if f.get() {
                f.set(false);
                true
            } else {
                false
            }
        })
    }

    pub fn should_fail_restore() -> bool {
        fail_restore.with(|f| {
            if f.get() {
                f.set(false);
                true
            } else {
                false
            }
        })
    }
}

/// Attempt to undo a move when DB update fails
pub fn rollback_move(from_new: &Path, to_old: &Path) -> Result<()> {
    move_file(from_new, to_old)
}

/// Compare paths for equality after light normalization
pub fn paths_equal(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    crate::file_open::asking_disk();
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a.to_string_lossy() == b.to_string_lossy(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = crate::test_dir().join(format!(
            "idam_tmpl_{}_{}_{}",
            label,
            std::process::id(),
            nanos
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sanitize_segment_strips_illegal_chars() {
        assert_eq!(sanitize_segment("A/B:C*?"), "A_B_C__");
        assert_eq!(sanitize_segment("  ok  "), "ok");
    }

    #[test]
    fn sanitize_segment_appends_underscore_for_windows_reserved_names() {
        assert_eq!(sanitize_segment("CON"), "CON_");
        assert_eq!(sanitize_segment("con"), "con_");
        assert_eq!(sanitize_segment("PRN"), "PRN_");
        assert_eq!(sanitize_segment("aux"), "aux_");
        assert_eq!(sanitize_segment("NUL"), "NUL_");
        assert_eq!(sanitize_segment("COM1"), "COM1_");
        assert_eq!(sanitize_segment("com9"), "com9_");
        assert_eq!(sanitize_segment("LPT1"), "LPT1_");
        assert_eq!(sanitize_segment("lpt9"), "lpt9_");
        // First-dot rule (#63): dirs and multi-dot names stay non-reserved
        assert_eq!(sanitize_segment("CON.mp4"), "CON_.mp4");
        assert_eq!(sanitize_segment("com1.AVI"), "com1_.AVI");
        assert_eq!(sanitize_segment("normal"), "normal");
        assert_eq!(sanitize_segment("CONSOLE"), "CONSOLE");
        assert!(!is_windows_reserved_device_name("COM10"));
    }

    #[test]
    fn context_number_uses_shared_rules_then_falls_back_to_stem() {
        let number = |path: &str, rules: &[crate::number_rules::NumberRule]| {
            TemplateContext::from_metadata(Path::new(path), None, None, None, None, rules).number
        };
        assert_eq!(number("/m/FC2-PPV-1234567.mp4", &[]), "FC2-PPV-1234567");
        assert_eq!(number("/m/Holiday 2023.mp4", &[]), "Holiday 2023");
        let rules = [crate::number_rules::NumberRule {
            pattern: r"(T28)(\d{3})".into(),
            format: "$1/$2".into(),
        }];
        // A rule cannot smuggle a folder separator into the path
        assert!(!number("/m/T28567.mp4", &rules).contains('/'));
    }

    #[test]
    fn extract_number_ignores_site_tag() {
        for stem in ["hhd800.com@ABC-123", "[hhd800.com]ABC-123", "ABC-123.cd1"] {
            assert_eq!(crate::number_rules::extract_number(stem, &[]), Some("ABC-123".to_string()), "{stem}");
        }
    }

    #[test]
    fn empty_directory_field_stays_under_base() {
        let ctx = TemplateContext { actor: String::new(), ..TemplateContext::sample() };
        let base = Path::new("/lib");
        for (template, expected) in [
            ("{{actor}}/{{title}}.{{ext}}", "/lib/Unknown/Sample Title.mp4"),
            ("{{studio}}/{{actor}}/{{title}}.{{ext}}", "/lib/StudioX/Unknown/Sample Title.mp4"),
            (r"{{studio}}\{{title}}.{{ext}}", "/lib/StudioX/Sample Title.mp4"),
            ("{{studio}}//{{title}}.{{ext}}", "/lib/StudioX/Sample Title.mp4"),
        ] {
            assert_eq!(
                render_output_path(template, &ctx, base).expect(template),
                PathBuf::from(expected)
            );
        }
    }

    #[test]
    fn invalid_templates_are_rejected() {
        for template in [
            "{{studio}}/{{titel}}.{{ext}}",
            "{{upper titel}}/{{title}}.{{ext}}",
            "{{studio}}/{{title}}",
            "{{studio}}/.{{ext}}",
            "{{studio}}/{{title",
        ] {
            assert!(validate_output_template(template).is_err(), "{template}");
        }
        validate_output_template("{{studio}}/{{filename}}").expect("filename has ext");
        let mkv = TemplateContext { ext: "mkv".into(), ..TemplateContext::sample() };
        assert!(render_output_path("{{title}}.mp4", &mkv, Path::new("/lib")).is_err());
    }

    #[test]
    fn part_marker_is_kept_once() {
        let render = |name: &str, title: &str| {
            let ctx = TemplateContext::from_metadata(Path::new(name), Some("S"), None, Some(title), None, &[]);
            render_output_path("{{title}}.{{ext}}", &ctx, Path::new("/lib")).expect("render")
        };
        assert_eq!(render("ABC-123-CD1.mp4", "T"), PathBuf::from("/lib/T-CD1.mp4"));
        assert_eq!(render("ABC-123_cd2_x.mp4", "T"), PathBuf::from("/lib/T-cd2.mp4"));
        assert_eq!(render("Foo Part 2.mp4", "Foo Part 2"), PathBuf::from("/lib/Foo Part 2.mp4"));
        assert_eq!(render("ABC-123.mp4", "T"), PathBuf::from("/lib/T.mp4"));
    }

    #[test]
    fn parts_stay_apart_whatever_the_title_length() {
        for template in ["{{date}}_{{title}}.{{ext}}", "{{title}}_{{filename}}"] {
            for length in 0..100 {
                let title = "あ".repeat(length);
                let names: Vec<String> = ["CD1", "CD2"]
                    .iter()
                    .map(|part| {
                        let source = format!("ABC-123-{part}.mp4");
                        let ctx = TemplateContext::from_metadata(
                            Path::new(&source),
                            None,
                            Some("2024-01-01"),
                            Some(&title),
                            None,
                            &[],
                        );
                        let path = render_output_path(template, &ctx, Path::new("/lib")).unwrap();
                        let name = path.file_name().unwrap().to_str().unwrap().to_string();
                        assert!(name.len() <= max_path_segment_bytes, "{length}: {name}");
                        assert!(name.ends_with(&format!("{part}.mp4")), "{length}: {name}");
                        name
                    })
                    .collect();
                assert_ne!(names[0], names[1]);
            }
        }
    }

    #[test]
    fn render_relative_template_joins_base() {
        let ctx = TemplateContext {
            studio: "StudioX".to_string(),
            date: "2024-01-02".to_string(),
            title: "Hello World".to_string(),
            number: "ABC-123".to_string(),
            filename: "ABC-123.mp4".to_string(),
            ext: "mp4".to_string(),
            actor: "Alice".to_string(),
            part: String::new(),
        };
        let base = PathBuf::from("/library");
        let dest = render_output_path("{{studio}}/{{date}}_{{title}}.{{ext}}", &ctx, &base)
            .expect("render");
        assert_eq!(
            dest,
            PathBuf::from("/library/StudioX/2024-01-02_Hello World.mp4")
        );
    }

    #[test]
    fn path_is_under_matches_self_and_descendants() {
        #[cfg(windows)]
        {
            assert!(path_is_under(r"C:\lib\games\a.mp4", r"C:\lib\games"));
            assert!(path_is_under(r"C:\lib\games", r"C:\lib\games"));
            assert!(!path_is_under(r"C:\lib\games2\a.mp4", r"C:\lib\games"));
            assert!(!path_is_under(r"C:\lib\other\a.mp4", r"C:\lib\games"));
        }
        #[cfg(not(windows))]
        {
            assert!(path_is_under("/lib/games/a.mp4", "/lib/games"));
            assert!(path_is_under("/lib/games", "/lib/games"));
            assert!(!path_is_under("/lib/games2/a.mp4", "/lib/games"));
            assert!(!path_is_under("/lib/other/a.mp4", "/lib/games"));
        }
        assert!(!path_is_under("/lib/a.mp4", ""));
        assert!(path_is_under_any(
            "/lib/games/a.mp4",
            &["/tmp", "/lib/games"]
        ));
        assert!(!path_is_under_any("/lib/a.mp4", &["/lib/games", "/tmp/x"]));
    }

    #[test]
    fn prepare_path_roots_reused_for_batch_checks() {
        // #126 nit: prepared roots match per-call path_is_under
        let roots = prepare_path_roots(&["/lib/games", " /lib/tmp ", ""]);
        assert_eq!(roots.len(), 2);
        assert!(path_is_under_any_prepared("/lib/games/a.mp4", &roots));
        assert!(path_is_under_any_prepared("/lib/tmp/b.mp4", &roots));
        assert!(!path_is_under_any_prepared("/lib/other/c.mp4", &roots));
        assert_eq!(
            path_is_under_any("/lib/games/a.mp4", &["/lib/games", "/lib/tmp"]),
            path_is_under_any_prepared("/lib/games/a.mp4", &roots)
        );
    }

    #[test]
    fn path_is_under_handles_filesystem_roots() {
        #[cfg(not(windows))]
        {
            assert!(path_is_under("/library/a.mp4", "/"));
            assert!(path_is_under("/", "/"));
            // N3: path escaping the root via .. must not match
            assert!(!path_is_under("/library/../etc/passwd", "/library"));
            assert!(!path_is_under("/library/foo/../../etc/passwd", "/library"));
        }
        #[cfg(windows)]
        {
            assert!(path_is_under(r"H:\library\a.mp4", r"H:\"));
            assert!(path_is_under(r"H:\", r"H:\"));
            assert!(path_is_under(r"\\server\share\a.mp4", r"\\server\share"));
            assert!(path_is_under(r"\\server\share", r"\\server\share"));
            assert!(!path_is_under(r"\\server\other\a.mp4", r"\\server\share"));
            // N3: path escaping the root via .. must not match
            assert!(!path_is_under(r"H:\library\..\Windows\a.mp4", r"H:\library"));
        }
    }

    #[test]
    fn is_absolute_user_path_accepts_platform_roots() {
        let abs = std::env::temp_dir();
        assert!(is_absolute_user_path(&abs.to_string_lossy()));
        assert!(!is_absolute_user_path("relative/path"));
        assert!(!is_absolute_user_path(""));
        assert!(!is_absolute_user_path("   "));
        #[cfg(windows)]
        {
            assert!(is_absolute_user_path(r"C:\Library"));
            assert!(is_absolute_user_path(r"\\server\share\folder"));
            assert!(!is_absolute_user_path(r"C:relative"));
        }
        #[cfg(not(windows))]
        {
            assert!(is_absolute_user_path("/media/library"));
            assert!(!is_absolute_user_path("media/library"));
        }
    }

    #[test]
    fn render_absolute_template_keeps_root() {
        let ctx = TemplateContext::from_metadata(
            Path::new("/in/ABC-999.mp4"),
            Some("S"),
            Some("2020-05-05"),
            Some("T"),
            None,
            &[],
        );
        let dest = render_output_path(
            "/media/{{studio}}/{{number}}_{{title}}.{{ext}}",
            &ctx,
            Path::new("/ignored"),
        )
        .expect("render");
        assert_eq!(dest, PathBuf::from("/media/S/ABC-999_T.mp4"));
    }

    #[test]
    fn render_sanitizes_slash_in_title() {
        let ctx = TemplateContext {
            studio: "X".to_string(),
            date: "d".to_string(),
            title: "a/b".to_string(),
            number: "N".to_string(),
            filename: "f.mp4".to_string(),
            ext: "mp4".to_string(),
            actor: String::new(),
            part: String::new(),
        };
        let dest =
            render_output_path("{{title}}.mp4", &ctx, Path::new("/out")).expect("render");
        assert_eq!(dest, PathBuf::from("/out/a_b.mp4"));
    }

    #[test]
    fn move_file_creates_dirs_and_relocates() {
        let dir = unique_temp_dir("move");
        let src = dir.join("src.mp4");
        fs::write(&src, b"video-bytes").unwrap();
        let dest = dir.join("nested").join("out.mp4");
        move_file(&src, &dest).expect("move");
        assert!(!src.exists());
        assert_eq!(fs::read(&dest).unwrap(), b"video-bytes");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_noreplace_succeeds_when_dest_free() {
        let dir = unique_temp_dir("rn_ok");
        let src = dir.join("a.mp4");
        let dest = dir.join("b.mp4");
        fs::write(&src, b"payload-ok").unwrap();
        rename_noreplace(&src, &dest).expect("rename_noreplace");
        assert!(!src.exists());
        assert_eq!(fs::read(&dest).unwrap(), b"payload-ok");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_noreplace_errors_without_overwriting_dest() {
        let dir = unique_temp_dir("rn_exist");
        let src = dir.join("incoming.mp4");
        let dest = dir.join("occupied.mp4");
        fs::write(&src, b"new-bytes").unwrap();
        fs::write(&dest, b"keep-me").unwrap();
        let err = rename_noreplace(&src, &dest).expect_err("must refuse");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(src.exists(), "source must remain after refused rename");
        assert_eq!(fs::read(&dest).unwrap(), b"keep-me");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_file_errors_without_overwriting_existing_dest() {
        let dir = unique_temp_dir("mv_exist");
        let src = dir.join("incoming.mp4");
        let dest = dir.join("nested").join("occupied.mp4");
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::write(&src, b"new-bytes").unwrap();
        fs::write(&dest, b"keep-me").unwrap();
        let err = move_file(&src, &dest).expect_err("must refuse overwrite");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("already exists") || msg.contains("refusing to overwrite"),
            "unexpected error: {msg}"
        );
        assert!(src.exists());
        assert_eq!(fs::read(&dest).unwrap(), b"keep-me");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_file_via_copy_errors_without_overwriting_existing_dest() {
        let dir = unique_temp_dir("cp_exist");
        let src = dir.join("incoming.mp4");
        let dest = dir.join("occupied.mp4");
        fs::write(&src, b"new-bytes").unwrap();
        fs::write(&dest, b"keep-me").unwrap();
        let err = move_file_via_copy(&src, &dest).expect_err("must refuse");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("already exists") || msg.contains("refusing to overwrite"),
            "unexpected error: {msg}"
        );
        assert!(src.exists());
        assert_eq!(fs::read(&dest).unwrap(), b"keep-me");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unique_destination_appends_suffix() {
        let dir = unique_temp_dir("uniq");
        let first = dir.join("clip.mp4");
        fs::write(&first, b"a").unwrap();
        let next = unique_destination_avoiding(&first, |p| p.exists());
        assert_eq!(next, dir.join("clip_2.mp4"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn from_metadata_fallbacks() {
        let ctx = TemplateContext::from_metadata(
            Path::new("/tmp/SSIS-001_raw.mp4"),
            None,
            None,
            None,
            None,
            &[],
        );
        assert_eq!(ctx.studio, unknown_studio);
        assert_eq!(ctx.date, undated);
        assert_eq!(ctx.number, "SSIS-001");
        assert_eq!(ctx.title, "SSIS-001_raw");
        assert_eq!(ctx.ext, "mp4");
    }

    #[test]
    fn render_strips_path_traversal_segments() {
        let ctx = TemplateContext {
            studio: "S".to_string(),
            date: "d".to_string(),
            title: "t".to_string(),
            number: "N".to_string(),
            filename: "f.mp4".to_string(),
            ext: "mp4".to_string(),
            actor: String::new(),
            part: String::new(),
        };
        let dest = render_output_path(
            "{{studio}}/../../etc/{{title}}.{{ext}}",
            &ctx,
            Path::new("/library/inbox"),
        )
        .expect("render");
        assert_eq!(dest, PathBuf::from("/library/inbox/S/etc/t.mp4"));
        assert!(!dest.starts_with("/etc"));
    }

    #[test]
    fn rollback_move_restores_source() {
        let dir = unique_temp_dir("rollback");
        let src = dir.join("orig.mp4");
        let dest = dir.join("nested").join("moved.mp4");
        fs::write(&src, b"payload").unwrap();
        move_file(&src, &dest).unwrap();
        assert!(!src.exists());
        rollback_move(&dest, &src).unwrap();
        assert!(src.exists());
        assert!(!dest.exists());
        assert_eq!(fs::read(&src).unwrap(), b"payload");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_file_via_copy_fallback_relocates() {
        let dir = unique_temp_dir("copyfb");
        let src = dir.join("a.mp4");
        let dest = dir.join("b").join("c.mp4");
        fs::write(&src, b"cross-device-sim").unwrap();
        move_file_via_copy(&src, &dest).expect("copy move");
        assert!(!src.exists());
        assert_eq!(fs::read(&dest).unwrap(), b"cross-device-sim");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn interrupted_copy_never_shows_a_half_file_under_the_real_name() {
        let dir = unique_temp_dir("copycrash");
        let src = dir.join("a.mp4");
        let dest = dir.join("b").join("c.mp4");
        fs::write(&src, b"whole-video").unwrap();
        copy_fault::arm_crash_mid_copy();
        move_file_via_copy(&src, &dest).expect_err("crash");
        assert!(!dest.exists(), "half copy must not use the final name");
        assert_eq!(fs::read(&src).unwrap(), b"whole-video");
        // The next try is not blocked by what the crash left behind
        move_file_via_copy(&src, &dest).expect("retry");
        assert_eq!(fs::read(&dest).unwrap(), b"whole-video");
        assert!(!src.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    fn read_only_file(path: &Path) {
        fs::write(path, b"whole-video").unwrap();
        read_only_file_mode(path);
    }

    fn read_only_file_mode(path: &Path) {
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(path, permissions).unwrap();
    }

    #[test]
    fn copy_moves_a_read_only_file_and_keeps_it_read_only() {
        let dir = unique_temp_dir("readonly");
        let src = dir.join("a.mp4");
        let dest = dir.join("b").join("c.mp4");
        read_only_file(&src);
        move_file_via_copy(&src, &dest).expect("move");
        assert!(!src.exists());
        assert_eq!(fs::read(&dest).unwrap(), b"whole-video");
        assert!(fs::metadata(&dest).unwrap().permissions().readonly());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn read_only_file_in_use_stays_as_it_was_without_a_second_copy() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = unique_temp_dir("readonlybusy");
        let src = dir.join("a.mp4");
        let dest = dir.join("b").join("c.mp4");
        read_only_file(&src);
        // Others may read it but not delete it, like a video player
        let player = fs::OpenOptions::new().read(true).share_mode(1).open(&src).unwrap();
        move_file_via_copy(&src, &dest).expect_err("in use");
        assert!(!dest.exists());
        assert!(fs::metadata(&src).unwrap().permissions().readonly());
        drop(player);
        let _ = fs::remove_dir_all(&dir);
    }

    fn file_names(dir: &Path) -> Vec<String> {
        let entries = fs::read_dir(dir).unwrap();
        let mut names: Vec<_> =
            entries.map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    #[test]
    fn copy_survives_when_the_source_is_already_gone() {
        for overwrite in [false, true] {
            let dir = unique_temp_dir("source_gone");
            let src = dir.join("a.mp4");
            let dest = dir.join("b").join("c.mp4");
            fs::write(&src, b"whole-video").unwrap();
            if overwrite {
                fs::create_dir_all(dest.parent().unwrap()).unwrap();
                fs::write(&dest, b"old-bytes").unwrap();
            }
            let gone = src.clone();
            copy_fault::arm_copy(move || fs::remove_file(gone).unwrap());
            if overwrite {
                let moved = move_file_overwrite(&src, &dest).expect("the copy is complete");
                assert_eq!(fs::read(moved.backup.unwrap()).unwrap(), b"old-bytes");
            } else {
                move_file(&src, &dest).expect("the copy is complete");
            }
            assert_eq!(fs::read(&dest).unwrap(), b"whole-video");
            let _ = fs::remove_dir_all(&dir);
        }
    }

    /// A downloader or remux tool finishes a better version while the old one is copied
    #[test]
    fn a_source_replaced_during_the_copy_stays() {
        for (overwrite, same_size) in [(false, false), (false, true), (true, true)] {
            let dir = unique_temp_dir("replaced");
            let (src, dest) = (dir.join("a.mp4"), dir.join("b").join("c.mp4"));
            fs::write(&src, b"version-1").unwrap();
            fs::create_dir_all(dest.parent().unwrap()).unwrap();
            if overwrite {
                fs::write(&dest, b"old-bytes").unwrap();
            }
            let new: &[u8] = if same_size { b"version-2" } else { b"version-two" };
            let (new_file, target) = (dir.join("new.tmp"), src.clone());
            copy_fault::arm_copy(move || {
                let date = fs::metadata(&target).unwrap().modified().unwrap();
                fs::write(&new_file, new).unwrap();
                let file = fs::OpenOptions::new().write(true).open(&new_file).unwrap();
                file.set_modified(date).unwrap();
                drop(file);
                fs::rename(new_file, target).unwrap();
            });
            let err = if overwrite {
                move_file_overwrite(&src, &dest).unwrap_err()
            } else {
                move_file(&src, &dest).unwrap_err()
            };
            assert!(format!("{err:#}").contains("changed while"), "{err:#}");
            assert_eq!(fs::read(&src).unwrap(), new);
            if overwrite {
                assert_eq!(fs::read(&dest).unwrap(), b"old-bytes");
            }
            let left: &[&str] = if overwrite { &["c.mp4"] } else { &[] };
            assert_eq!(file_names(dest.parent().unwrap()), left);
            let _ = fs::remove_dir_all(&dir);
        }
    }

    /// Unplugged before its name is on the disk, the drive would show no video at all
    #[cfg(unix)]
    #[test]
    fn the_source_stays_when_the_final_name_cannot_be_synced() {
        use std::os::unix::fs::PermissionsExt;
        for overwrite in [false, true] {
            let dir = unique_temp_dir("no_sync");
            let (src, dest) = (dir.join("a.mp4"), dir.join("b").join("c.mp4"));
            fs::write(&src, b"whole-video").unwrap();
            fs::create_dir_all(dest.parent().unwrap()).unwrap();
            if overwrite {
                fs::write(&dest, b"old-bytes").unwrap();
            }
            let broken = dest.clone();
            copy_fault::arm_copy_at(copy_fault::When::Renamed, move || {
                fs::set_permissions(broken, fs::Permissions::from_mode(0o000)).unwrap();
            });
            if overwrite {
                move_file_overwrite(&src, &dest).unwrap_err();
                assert_eq!(fs::read(&dest).unwrap(), b"old-bytes");
            } else {
                move_file(&src, &dest).unwrap_err();
            }
            assert_eq!(fs::read(&src).unwrap(), b"whole-video");
            assert_eq!(file_names(dest.parent().unwrap()).len(), usize::from(overwrite));
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn what_is_written_while_the_copy_is_compared_stays() {
        let dir = unique_temp_dir("late_write");
        let (src, dest) = (dir.join("a.mp4"), dir.join("b").join("c.mp4"));
        fs::write(&src, b"whole-video").unwrap();
        let open = |path: &Path| fs::OpenOptions::new().write(true).open(path).unwrap();
        let source = src.clone();
        copy_fault::arm_copy(move || {
            // The new date makes the move compare the bytes
            open(&source).set_modified(UNIX_EPOCH).unwrap();
            copy_fault::arm_copy_at(copy_fault::When::Compared, move || {
                std::io::Write::write_all(&mut open(&source), b"PIECE").unwrap();
            });
        });
        let err = move_file(&src, &dest).unwrap_err();
        assert!(format!("{err:#}").contains("changed while"), "{err:#}");
        assert_eq!(fs::read(&src).unwrap(), b"PIECE-video");
        assert!(!dest.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_source_its_owner_may_not_write_is_moved() {
        use std::os::unix::fs::PermissionsExt;
        for (mode, overwrite) in [(0o444, false), (0o444, true), (0o464, false), (0o464, true)] {
            let dir = unique_temp_dir("may_not_write");
            let (src, dest) = (dir.join("a.mp4"), dir.join("b").join("c.mp4"));
            fs::write(&src, b"whole-video").unwrap();
            fs::set_permissions(&src, fs::Permissions::from_mode(mode)).unwrap();
            if overwrite {
                fs::create_dir_all(dest.parent().unwrap()).unwrap();
                fs::write(&dest, b"old-bytes").unwrap();
                move_file_overwrite_via_copy(&src, &dest).unwrap();
            } else {
                move_file_via_copy(&src, &dest).unwrap();
            }
            assert!(!src.exists());
            assert_eq!(fs::read(&dest).unwrap(), b"whole-video");
            assert_eq!(fs::metadata(&dest).unwrap().permissions().mode() & 0o777, mode);
            let _ = fs::remove_dir_all(&dir);
        }
    }

    /// A plain SMB share refuses the full sync
    #[cfg(target_os = "macos")]
    #[test]
    fn only_an_unsupported_full_sync_becomes_a_plain_one() {
        let error = |code| Err(std::io::Error::from_raw_os_error(code));
        for (full, plain, plain_calls, result) in [
            (None, None, 0, None),
            (Some(libc::ENOTSUP), None, 1, None),
            (Some(libc::ENOTTY), None, 1, None),
            (Some(libc::EINVAL), None, 1, None),
            (Some(libc::ENOTSUP), Some(libc::EIO), 1, Some(libc::EIO)),
            (Some(libc::EIO), None, 0, Some(libc::EIO)),
            (Some(libc::ENOSPC), None, 0, Some(libc::ENOSPC)),
            (Some(libc::EACCES), None, 0, Some(libc::EACCES)),
        ] {
            let mut calls = 0;
            let synced = or_plain_sync(full.map_or(Ok(()), error), || {
                calls += 1;
                plain.map_or(Ok(()), error)
            });
            assert_eq!(calls, plain_calls, "{full:?}");
            assert_eq!(synced.err().and_then(|e| e.raw_os_error()), result, "{full:?}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn access_rules_do_not_leave_copies_behind() {
        let rule = |change: &str, rule: &str, path: &Path| {
            let done = std::process::Command::new("/bin/chmod")
                .args([change, &format!("everyone {rule}")])
                .arg(path)
                .status();
            assert!(done.unwrap().success());
        };
        for overwrite in [false, true] {
            for (on_folder, denied) in [(false, "delete"), (true, "delete_child"), (false, "write")] {
                let dir = unique_temp_dir("acl");
                let (src, dest) = (dir.join("in").join("a.mp4"), dir.join("b").join("c.mp4"));
                fs::create_dir_all(src.parent().unwrap()).unwrap();
                fs::write(&src, b"whole-video").unwrap();
                fs::create_dir_all(dest.parent().unwrap()).unwrap();
                if overwrite {
                    fs::write(&dest, b"old-bytes").unwrap();
                }
                let target = if on_folder { src.parent().unwrap() } else { &src };
                let denied = format!("deny {denied}");
                rule("+a", &denied, target);
                let moved = if overwrite {
                    move_file_overwrite_via_copy(&src, &dest).map(|_| ())
                } else {
                    move_file_via_copy(&src, &dest)
                };
                if denied == "deny write" {
                    moved.unwrap();
                    assert!(!src.exists());
                    assert_eq!(fs::read(&dest).unwrap(), b"whole-video");
                } else {
                    moved.unwrap_err();
                    assert_eq!(fs::read(&src).unwrap(), b"whole-video");
                    let left: &[&str] = if overwrite { &["c.mp4"] } else { &[] };
                    assert_eq!(file_names(dest.parent().unwrap()), left);
                    rule("-a", &denied, target);
                }
                std::process::Command::new("/bin/chmod").args(["-RN"]).arg(&dir).status().unwrap();
                let _ = fs::remove_dir_all(&dir);
            }
        }
    }

    /// A downloader or sync tool sets the date late
    #[test]
    fn a_new_date_alone_does_not_stop_a_move() {
        for overwrite in [false, true] {
            let dir = unique_temp_dir("new_date");
            let (src, dest) = (dir.join("a.mp4"), dir.join("b").join("c.mp4"));
            fs::write(&src, b"whole-video").unwrap();
            fs::create_dir_all(dest.parent().unwrap()).unwrap();
            if overwrite {
                fs::write(&dest, b"old-bytes").unwrap();
            }
            let dated = src.clone();
            copy_fault::arm_copy(move || {
                let file = fs::OpenOptions::new().write(true).open(dated).unwrap();
                file.set_modified(UNIX_EPOCH + std::time::Duration::from_secs(1_000_000)).unwrap();
            });
            if overwrite {
                move_file_overwrite(&src, &dest).unwrap();
            } else {
                move_file(&src, &dest).unwrap();
            }
            assert!(!src.exists());
            assert_eq!(fs::read(&dest).unwrap(), b"whole-video");
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_copy_keeps_finder_tags() {
        let tag = "com.apple.metadata:_kMDItemUserTags";
        for (overwrite, read_only) in [(false, false), (true, false), (true, true)] {
            let dir = unique_temp_dir("tags");
            let (src, dest) = (dir.join("a.mp4"), dir.join("b").join("c.mp4"));
            fs::write(&src, b"whole-video").unwrap();
            let xattr = |args: &[&str], path: &Path| {
                std::process::Command::new("/usr/bin/xattr").args(args).arg(path).output().unwrap()
            };
            assert!(xattr(&["-w", tag, "red"], &src).status.success());
            if read_only {
                read_only_file_mode(&src);
            }
            if overwrite {
                fs::create_dir_all(dest.parent().unwrap()).unwrap();
                fs::write(&dest, b"old-bytes").unwrap();
                move_file_overwrite_via_copy(&src, &dest).unwrap();
            } else {
                move_file_via_copy(&src, &dest).unwrap();
            }
            assert!(!src.exists());
            assert_eq!(xattr(&["-p", tag], &dest).stdout, b"red\n");
            assert_eq!(fs::metadata(&dest).unwrap().permissions().readonly(), read_only);
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_locked_file_leaves_no_copy_behind() {
        let dir = unique_temp_dir("locked");
        let (src, dest) = (dir.join("a.mp4"), dir.join("b").join("c.mp4"));
        fs::write(&src, b"whole-video").unwrap();
        let lock = |flag: &str| {
            std::process::Command::new("/usr/bin/chflags").arg(flag).arg(&src).status().unwrap()
        };
        lock("uchg");
        let moved = move_file_via_copy(&src, &dest);
        lock("nouchg");
        moved.unwrap_err();
        assert_eq!(fs::read(&src).unwrap(), b"whole-video");
        assert!(file_names(dest.parent().unwrap()).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_complete_copy_stays_when_its_name_is_taken_and_the_source_is_gone() {
        for overwrite in [false, true] {
            let dir = unique_temp_dir("only_copy");
            let (src, dest) = (dir.join("a.mp4"), dir.join("b").join("c.mp4"));
            fs::write(&src, b"whole-video").unwrap();
            fs::create_dir_all(dest.parent().unwrap()).unwrap();
            if overwrite {
                fs::write(&dest, b"old-bytes").unwrap();
            }
            let (gone, taken) = (src.clone(), dest.clone());
            copy_fault::arm_copy(move || {
                fs::remove_file(gone).unwrap();
                fs::write(taken, b"x").unwrap();
            });
            let err = if overwrite {
                move_file_overwrite(&src, &dest).unwrap_err()
            } else {
                move_file(&src, &dest).unwrap_err()
            };
            let kept = dest.with_file_name("c_2.mp4");
            assert!(format!("{err:#}").contains(kept.to_str().unwrap()), "{err:#}");
            assert_eq!(fs::read(&kept).unwrap(), b"whole-video");
            assert_eq!(fs::read(&dest).unwrap(), b"x");
            if overwrite {
                assert_eq!(fs::read(primary_idam_bak_path(&dest)).unwrap(), b"old-bytes");
            }
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn only_a_busy_file_is_tried_again() {
        let tries = |code: i32, busy_times: usize| {
            let mut tries = 0;
            let result = retry_while_busy(|| {
                tries += 1;
                if tries > busy_times {
                    return Ok(());
                }
                Err(std::io::Error::from_raw_os_error(code))
            });
            (tries, result.is_ok())
        };
        #[cfg(unix)]
        let (busy, refused) = (libc::EBUSY, libc::EACCES);
        #[cfg(windows)]
        let (busy, refused) = (32, 17);
        assert_eq!(tries(busy, 2), (3, true));
        assert_eq!(tries(refused, 2), (1, false));
        assert_eq!(tries(busy, 99), (6, false));
        // A missing permission: hundreds of such files must not wait seconds each
        #[cfg(windows)]
        assert_eq!((tries(5, 2), tries(5, 99)), ((3, true), (3, false)));
    }

    #[cfg(windows)]
    #[test]
    fn a_video_open_for_a_moment_is_moved() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = unique_temp_dir("moment");
        let (src, dest) = (dir.join("a.mp4"), dir.join("b.mp4"));
        fs::write(&src, b"whole-video").unwrap();
        let thumbnail = fs::OpenOptions::new().read(true).share_mode(1).open(&src).unwrap();
        let closing = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            drop(thumbnail);
        });
        move_file(&src, &dest).unwrap();
        closing.join().unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"whole-video");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_keeps_the_modified_date() {
        let dir = unique_temp_dir("copy_mtime");
        let date = UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
        let video = |name: &str, bytes: &[u8]| {
            let path = dir.join(name);
            fs::write(&path, bytes).unwrap();
            let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
            file.set_modified(date).unwrap();
            path
        };
        let modified = |path: &Path| fs::metadata(path).unwrap().modified().unwrap();
        let (a, b) = (video("a.mp4", b"a"), dir.join("b.mp4"));
        move_file_via_copy(&a, &b).unwrap();
        assert_eq!(modified(&b), date);
        let old = video("old.mp4", b"old");
        move_file_overwrite_via_copy(&b, &old).unwrap();
        assert_eq!(fs::read(&old).unwrap(), b"a");
        assert_eq!(modified(&old), date);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The source cannot be deleted either, so a copy would only waste time and space
    #[cfg(unix)]
    #[test]
    fn a_refused_rename_does_not_copy_the_video() {
        use std::os::unix::fs::PermissionsExt;
        let dir = unique_temp_dir("refused");
        let locked = dir.join("locked");
        fs::create_dir_all(&locked).unwrap();
        let src = locked.join("a.mp4");
        fs::write(&src, b"whole-video").unwrap();
        let (dest, old) = (dir.join("new.mp4"), dir.join("old.mp4"));
        fs::write(&old, b"old-bytes").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        let plain = move_file(&src, &dest).unwrap_err();
        let overwrite = move_file_overwrite(&src, &old).unwrap_err();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        for err in [plain, overwrite] {
            let err = format!("{err:#}");
            assert!(!err.contains("Copied to"), "{err}");
        }
        assert_eq!(fs::read(&src).unwrap(), b"whole-video");
        assert_eq!(fs::read(&old).unwrap(), b"old-bytes");
        assert_eq!(file_names(&dir), ["locked", "old.mp4"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_video_open_in_a_player_is_not_copied() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = unique_temp_dir("in_use");
        let (src, dest, old) = (dir.join("a.mp4"), dir.join("new.mp4"), dir.join("old.mp4"));
        fs::write(&src, b"whole-video").unwrap();
        fs::write(&old, b"old-bytes").unwrap();
        let player = fs::OpenOptions::new().read(true).share_mode(1).open(&src).unwrap();
        for err in [
            move_file(&src, &dest).unwrap_err(),
            move_file_overwrite(&src, &old).unwrap_err(),
        ] {
            let err = format!("{err:#}");
            assert!(!err.contains("Copied to"), "{err}");
        }
        drop(player);
        assert_eq!(fs::read(&old).unwrap(), b"old-bytes");
        assert_eq!(file_names(&dir), ["a.mp4", "old.mp4"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn overwrite_by_copy_moves_a_read_only_file_and_keeps_it_read_only() {
        let dir = unique_temp_dir("ovw_readonly");
        let src = dir.join("new.mp4");
        let dest = dir.join("old.mp4");
        read_only_file(&src);
        fs::write(&dest, b"old-bytes").unwrap();
        let outcome = move_file_overwrite_via_copy(&src, &dest).expect("overwrite");
        assert_eq!(fs::read(&dest).unwrap(), b"whole-video");
        assert!(fs::metadata(&dest).unwrap().permissions().readonly());
        assert_eq!(fs::read(outcome.backup.unwrap()).unwrap(), b"old-bytes");
        assert_eq!(file_names(&dir), ["old.mp4", "old.mp4.idam-bak"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn failed_overwrite_of_a_read_only_file_in_use_changes_nothing() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = unique_temp_dir("ovw_readonlybusy");
        let src = dir.join("new.mp4");
        let dest = dir.join("old.mp4");
        read_only_file(&src);
        fs::write(&dest, b"old-bytes").unwrap();
        // Others may read it but not delete it, like a video player
        let player = fs::OpenOptions::new().read(true).share_mode(1).open(&src).unwrap();
        move_file_overwrite_via_copy(&src, &dest).expect_err("in use");
        assert_eq!(file_names(&dir), ["new.mp4", "old.mp4"]);
        assert_eq!(fs::read(&src).unwrap(), b"whole-video");
        assert!(fs::metadata(&src).unwrap().permissions().readonly());
        assert_eq!(fs::read(&dest).unwrap(), b"old-bytes");
        drop(player);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_only_temp_copies_never_stay_behind() {
        let dir = unique_temp_dir("readonlytmp");
        let src = dir.join("a.mp4");
        read_only_file(&src);
        // Copying works, but the final rename fails: no disk takes a name this long
        let dest = dir.join("x".repeat(300));
        move_file_via_copy(&src, &dest).expect_err("name too long");
        assert_eq!(file_names(&dir), ["a.mp4"]);
        move_file_overwrite_via_copy(&src, &dest).expect_err("name too long");
        assert_eq!(file_names(&dir), ["a.mp4"]);
        // Left by a crash
        read_only_file(&allocate_temp_path(&dest));
        discard_unfinished_copies(&dest);
        assert_eq!(file_names(&dir), ["a.mp4"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_overwrite_files_replaces_a_read_only_copy() {
        let dir = unique_temp_dir("ovw_readonlyrestore");
        let src = dir.join("new.mp4");
        let dest = dir.join("old.mp4");
        let bak = dir.join("old.mp4.idam-bak");
        read_only_file(&src);
        read_only_file(&dest);
        fs::write(&bak, b"old-bytes").unwrap();
        restore_overwrite_files(&src, &dest, Some(&bak)).expect("restore");
        assert_eq!(fs::read(&dest).unwrap(), b"old-bytes");
        assert_eq!(file_names(&dir), ["new.mp4", "old.mp4"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn copy_reaches_paths_over_260_characters() {
        let dir = unique_temp_dir("longpath");
        let src = dir.join("a.mp4");
        fs::write(&src, b"whole-video").unwrap();
        let dest = dir.join("x".repeat(120)).join("y".repeat(120)).join("c.mp4");
        move_file_via_copy(&src, &dest).expect("move");
        assert_eq!(fs::read(&dest).unwrap(), b"whole-video");
        assert!(!src.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn helpers_upper_lower_titlecase_default_truncate_date_sanitize() {
        let ctx = TemplateContext {
            studio: "studioX".to_string(),
            date: "2024-01-02".to_string(),
            title: "Hello World Extra".to_string(),
            number: "ABC-123".to_string(),
            filename: "f.mp4".to_string(),
            ext: "mp4".to_string(),
            actor: String::new(),
            part: String::new(),
        };
        let base = Path::new("/library");

        let upper = render_output_path("{{upper studio}}/x.{{ext}}", &ctx, base).unwrap();
        assert_eq!(upper, PathBuf::from("/library/STUDIOX/x.mp4"));

        let lower = render_output_path("{{lower number}}.{{ext}}", &ctx, base).unwrap();
        assert_eq!(lower, PathBuf::from("/library/abc-123.mp4"));

        let titled =
            render_output_path("{{titlecase studio}}/a.{{ext}}", &ctx, base).unwrap();
        assert_eq!(titled, PathBuf::from("/library/Studiox/a.mp4"));

        let with_default =
            render_output_path("{{default actor \"UnknownActor\"}}/a.{{ext}}", &ctx, base)
                .unwrap();
        assert_eq!(with_default, PathBuf::from("/library/UnknownActor/a.mp4"));

        let truncated =
            render_output_path("{{truncate title 8}}.{{ext}}", &ctx, base).unwrap();
        assert_eq!(truncated, PathBuf::from("/library/Hello....mp4"));

        // Slash in format_date pattern becomes a path segment (year/month dirs)
        let dated = render_output_path(
            "{{format_date date \"YYYY/MM\"}}_{{title}}.{{ext}}",
            &ctx,
            base,
        )
        .unwrap();
        assert_eq!(
            dated,
            PathBuf::from("/library/2024/01_Hello World Extra.mp4")
        );

        let unsafe_title = TemplateContext {
            title: "a/b:c".to_string(),
            ..ctx.clone()
        };
        // sanitize helper runs before segment re-sanitize; slash becomes underscore
        let safe = render_output_path("{{sanitize title}}.{{ext}}", &unsafe_title, base).unwrap();
        assert_eq!(safe, PathBuf::from("/library/a_b_c.mp4"));

        let path_safe =
            render_output_path("{{path_safe title}}.{{ext}}", &unsafe_title, base).unwrap();
        assert_eq!(path_safe, PathBuf::from("/library/a_b_c.mp4"));
    }

    #[test]
    fn format_date_string_tokens_and_undated() {
        assert_eq!(format_date_string("2024-01-02", "YYYY/MM/DD"), "2024/01/02");
        assert_eq!(format_date_string("20240102", "YY-MM"), "24-01");
        assert_eq!(format_date_string("undated", "YYYY"), "undated");
        assert_eq!(format_date_string("nope", "YYYY"), "nope");
    }

    #[test]
    fn truncate_chars_respects_ellipsis_budget() {
        assert_eq!(truncate_chars("abcdef", 10, "..."), "abcdef");
        assert_eq!(truncate_chars("abcdef", 5, ".."), "abc..");
        assert_eq!(truncate_chars("abcdef", 0, "..."), "");
        // Grapheme cluster (family emoji) counts as one unit not many scalars
        let family = "👨‍👩‍👧‍👦xyz";
        assert_eq!(truncate_chars(family, 2, ""), "👨‍👩‍👧‍👦x");
    }

    #[test]
    fn sanitize_segment_caps_at_255_bytes() {
        let long = "a".repeat(300);
        let out = sanitize_segment(&long);
        assert!(out.len() <= max_path_segment_bytes);
        assert_eq!(out.len(), max_path_segment_bytes);
    }

    #[test]
    fn sanitize_filename_segment_keeps_extension_when_capping() {
        let stem = "a".repeat(300);
        let raw = format!("{stem}.mp4");
        let out = sanitize_filename_segment(&raw);
        assert!(out.len() <= max_path_segment_bytes);
        assert!(
            out.ends_with(".mp4"),
            "extension must survive byte cap got {out}"
        );
        assert_eq!(out.len(), max_path_segment_bytes);
    }

    #[test]
    fn sanitize_filename_segment_puts_underscore_on_stem() {
        // S-B: keep extension so the scanner still sees a video file
        assert_eq!(sanitize_filename_segment("CON.mp4"), "CON_.mp4");
        assert_eq!(sanitize_filename_segment("com1.MKV"), "com1_.MKV");
        assert_eq!(sanitize_filename_segment("CON"), "CON_");
    }

    #[test]
    fn lookup_occupant_bak_refuses_numbered_sidecars() {
        let dir = unique_temp_dir("bak_lookup");
        let dest = dir.join("Demo.mp4");
        fs::write(&dest, b"x").unwrap();
        let primary = dir.join("Demo.mp4.idam-bak");
        let numbered = dir.join("Demo.mp4.idam-bak-2");
        fs::write(&primary, b"old").unwrap();
        fs::write(&numbered, b"old2").unwrap();
        match lookup_occupant_bak(&dest) {
            OccupantBakLookup::Ambiguous { extras } => {
                assert!(extras.iter().any(|p| p == &numbered));
            }
            other => panic!("expected Ambiguous got {other:?}"),
        }
        fs::remove_file(&numbered).unwrap();
        match lookup_occupant_bak(&dest) {
            OccupantBakLookup::Primary(p) => assert_eq!(p, primary),
            other => panic!("expected Primary got {other:?}"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unique_destination_avoiding_respects_predicate() {
        let dir = unique_temp_dir("uniq_db");
        let desired = dir.join("Demo.mp4");
        // Nothing on disk but predicate claims desired is taken
        let next = unique_destination_avoiding(&desired, |p| p == desired.as_path());
        assert_eq!(next, dir.join("Demo_2.mp4"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_idam_transient_leftovers_reports_bak_and_tmp() {
        let dir = unique_temp_dir("scan_bak");
        let bak = dir.join("Demo.mp4.idam-bak");
        let tmp = dir.join(".idam-tmp-1-2");
        let keep = dir.join("Demo.mp4");
        fs::write(&bak, b"old").unwrap();
        fs::write(&tmp, b"tmp").unwrap();
        fs::write(&keep, b"ok").unwrap();
        let found = scan_idam_transient_leftovers(&[dir.as_path()]);
        assert!(found.iter().any(|p| p == &bak));
        assert!(found.iter().any(|p| p == &tmp));
        assert!(!found.iter().any(|p| p == &keep));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn is_idam_transient_path_detects_bak_and_tmp() {
        assert!(is_idam_transient_path(Path::new("/lib/Demo.mp4.idam-bak")));
        assert!(is_idam_transient_path(Path::new("/lib/Demo.mp4.idam-bak-2")));
        assert!(is_idam_transient_path(Path::new("/lib/.idam-tmp-1-2")));
        assert!(!is_idam_transient_path(Path::new("/lib/Demo.mp4")));
        // Mid-name `.idam-bak` must not false-positive (N1)
        assert!(!is_idam_transient_path(Path::new("/lib/x.idam-bak.mp4")));
        assert!(!is_idam_transient_path(Path::new("/lib/idam-bak-not-a-sidecar.mp4")));
        assert_eq!(
            primary_idam_bak_path(Path::new("/lib/Demo.mp4")),
            PathBuf::from("/lib/Demo.mp4.idam-bak")
        );
    }

    #[test]
    fn destination_collides_when_other_file_exists() {
        let dir = unique_temp_dir("collide");
        let src = dir.join("a.mp4");
        let dest = dir.join("b.mp4");
        fs::write(&src, b"a").unwrap();
        fs::write(&dest, b"b").unwrap();
        assert!(destination_collides(&src, &dest));
        assert!(!destination_collides(&src, &src));
        assert!(!destination_collides(&src, &dir.join("missing.mp4")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_file_overwrite_replaces_existing() {
        let dir = unique_temp_dir("ovw");
        let src = dir.join("new.mp4");
        let dest = dir.join("old.mp4");
        fs::write(&src, b"new-bytes").unwrap();
        fs::write(&dest, b"old-bytes").unwrap();
        let outcome = move_file_overwrite(&src, &dest).expect("overwrite");
        assert!(!src.exists());
        assert_eq!(fs::read(&dest).unwrap(), b"new-bytes");
        assert!(outcome.backup.is_some());
        assert!(outcome.backup.as_ref().unwrap().exists());
        assert_eq!(
            fs::read(outcome.backup.as_ref().unwrap()).unwrap(),
            b"old-bytes"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_file_overwrite_failure_restores_occupant() {
        let dir = unique_temp_dir("ovw_fail");
        let src = dir.join("new.mp4");
        let dest = dir.join("old.mp4");
        fs::write(&src, b"new-bytes").unwrap();
        fs::write(&dest, b"old-bytes").unwrap();
        overwrite_fault::arm_fail_after_backup();
        let err = move_file_overwrite(&src, &dest).expect_err("injected fail");
        overwrite_fault::clear();
        assert!(err.to_string().contains("injected"));
        assert!(src.exists(), "source must remain");
        assert!(dest.exists(), "occupant must be restored");
        assert_eq!(fs::read(&dest).unwrap(), b"old-bytes");
        assert_eq!(fs::read(&src).unwrap(), b"new-bytes");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_file_overwrite_via_copy_replaces_existing() {
        let dir = unique_temp_dir("ovw_copy");
        let src = dir.join("new.mp4");
        let dest = dir.join("old.mp4");
        fs::write(&src, b"new-bytes").unwrap();
        fs::write(&dest, b"old-bytes").unwrap();
        let outcome = move_file_overwrite_via_copy(&src, &dest).expect("copy overwrite");
        assert!(!outcome.case_only);
        assert!(!src.exists());
        assert_eq!(fs::read(&dest).unwrap(), b"new-bytes");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_file_overwrite_same_file_identity_skips_backup() {
        let dir = unique_temp_dir("ovw_same");
        let src = dir.join("clip.mp4");
        let link = dir.join("clip-link.mp4");
        fs::write(&src, b"same-bytes").unwrap();
        fs::hard_link(&src, &link).expect("hard link");
        assert!(is_same_file_identity(&src, &link));
        let outcome = move_file_overwrite(&src, &link).expect("same-file overwrite");
        assert!(outcome.case_only);
        assert!(outcome.backup.is_none());
        // Dest must keep the bytes no bak leftover (hard-link rename is not case-fold)
        assert!(link.exists(), "dest path must remain after same-identity rename");
        assert_eq!(fs::read(&link).unwrap(), b"same-bytes");
        assert!(
            !dir.join("clip.mp4.idam-bak").exists()
                && !dir.join("clip-link.mp4.idam-bak").exists(),
            "same-identity path must not create .idam-bak"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// Real case-fold overwrite on case-insensitive volumes (Windows CI / macOS default)
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn move_file_overwrite_case_only_clip_to_clip_preserves_content() {
        let dir = unique_temp_dir("ovw_case");
        let src = dir.join("clip.mp4");
        let dest = dir.join("Clip.mp4");
        fs::write(&src, b"case-bytes").unwrap();
        assert!(
            is_same_file_identity(&src, &dest),
            "expected case-insensitive FS so clip.mp4 and Clip.mp4 are one file"
        );
        let outcome = move_file_overwrite(&src, &dest).expect("case-only overwrite");
        assert!(outcome.case_only);
        assert!(outcome.backup.is_none());
        assert!(dest.exists(), "Clip.mp4 must exist after case-only rename");
        assert_eq!(fs::read(&dest).unwrap(), b"case-bytes");
        assert!(
            !dir.join("clip.mp4.idam-bak").exists()
                && !dir.join("Clip.mp4.idam-bak").exists(),
            "case-only rename must not leave .idam-bak"
        );
        let leftover_bak = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .contains(".idam-bak")
            });
        assert!(!leftover_bak, "no .idam-bak residue in directory");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_file_overwrite_restore_failure_includes_bak_path() {
        let dir = unique_temp_dir("ovw_rb_fail");
        let src = dir.join("new.mp4");
        let dest = dir.join("old.mp4");
        fs::write(&src, b"new-bytes").unwrap();
        fs::write(&dest, b"old-bytes").unwrap();
        overwrite_fault::arm_fail_after_backup();
        overwrite_fault::arm_fail_restore();
        let err = move_file_overwrite(&src, &dest).expect_err("injected double fail");
        overwrite_fault::clear();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("idam-bak") || msg.contains("occupant"),
            "combined error must mention bak path: {msg}"
        );
        assert!(
            msg.contains("restore"),
            "combined error must mention restore failure: {msg}"
        );
        let bak = dir.join("old.mp4.idam-bak");
        assert!(
            bak.exists(),
            "occupant must remain in .idam-bak when restore is injected to fail"
        );
        assert_eq!(fs::read(&bak).unwrap(), b"old-bytes");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_overwrite_files_puts_backup_back() {
        let dir = unique_temp_dir("ovw_restore");
        let src = dir.join("new.mp4");
        let dest = dir.join("old.mp4");
        let bak = dir.join("old.mp4.idam-bak");
        fs::write(&dest, b"new-on-dest").unwrap();
        fs::write(&bak, b"old-bytes").unwrap();
        restore_overwrite_files(&src, &dest, Some(&bak)).expect("restore");
        assert!(src.exists());
        assert_eq!(fs::read(&src).unwrap(), b"new-on-dest");
        assert_eq!(fs::read(&dest).unwrap(), b"old-bytes");
        assert!(!bak.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sample_context_renders_preview_template() {
        let ctx = TemplateContext::sample();
        let dest = render_output_path(
            "{{studio}}/{{format_date date \"YYYY\"}}_{{truncate title 6}}.{{ext}}",
            &ctx,
            Path::new("/library"),
        )
        .unwrap();
        assert_eq!(dest, PathBuf::from("/library/StudioX/2024_Sam....mp4"));
    }

    /// #61: render must not emit `/` on Windows (native PathBuf::push only)
    #[cfg(windows)]
    #[test]
    fn render_output_path_uses_native_separators_on_windows() {
        let ctx = TemplateContext {
            studio: "StudioA".to_string(),
            date: "2024-06-01".to_string(),
            title: "Demo".to_string(),
            number: "ABC-1".to_string(),
            filename: "ABC-1.mp4".to_string(),
            ext: "mp4".to_string(),
            actor: String::new(),
            part: String::new(),
        };
        let base = PathBuf::from(r"C:\lib");
        let dest = render_output_path("{{studio}}/{{date}}_{{title}}.{{ext}}", &ctx, &base)
            .expect("render");
        let s = dest.to_string_lossy();
        assert!(
            !s.contains('/'),
            "Windows rendered path must not contain '/': {s}"
        );
        assert_eq!(dest, base.join("StudioA").join("2024-06-01_Demo.mp4"));
    }

    #[cfg(windows)]
    #[test]
    fn normalize_db_path_windows_slash_drive_and_collapse() {
        assert_eq!(
            normalize_db_path(r"c:/lib/StudioA/x.mp4"),
            r"C:\lib\StudioA\x.mp4"
        );
        assert_eq!(
            normalize_db_path(r"C:\lib\\StudioA\/x.mp4"),
            r"C:\lib\StudioA\x.mp4"
        );
        assert_eq!(
            normalize_db_path(r"C:\lib\StudioA\x.mp4"),
            r"C:\lib\StudioA\x.mp4"
        );
        // Lowercase drive with native separators
        assert_eq!(
            normalize_db_path(r"c:\lib\StudioA\x.mp4"),
            r"C:\lib\StudioA\x.mp4"
        );
    }

    #[cfg(windows)]
    #[test]
    fn normalize_db_path_windows_unc_and_verbatim_prefixes() {
        assert_eq!(
            normalize_db_path(r"\\server\share\StudioA\x.mp4"),
            r"\\server\share\StudioA\x.mp4"
        );
        assert_eq!(
            normalize_db_path(r"\\server/share/StudioA/x.mp4"),
            r"\\server\share\StudioA\x.mp4"
        );
        // \\?\C:\ → C:\
        assert_eq!(
            normalize_db_path(r"\\?\C:\lib\StudioA\x.mp4"),
            r"C:\lib\StudioA\x.mp4"
        );
        assert_eq!(
            normalize_db_path(r"\\?\c:\lib/StudioA/x.mp4"),
            r"C:\lib\StudioA\x.mp4"
        );
        // \\?\UNC\server\share → \\server\share
        assert_eq!(
            normalize_db_path(r"\\?\UNC\server\share\StudioA\x.mp4"),
            r"\\server\share\StudioA\x.mp4"
        );
        assert_eq!(
            normalize_db_path(r"\\?\unc\server/share/StudioA/x.mp4"),
            r"\\server\share\StudioA\x.mp4"
        );
        // Never convert `/` while the verbatim prefix is still present:
        // stripping first then converting yields a drive path, not `\\?\C:/...`
        let verbatim_mixed = r"\\?\C:/lib/StudioA/x.mp4";
        let out = normalize_db_path(verbatim_mixed);
        assert!(!out.starts_with(r"\\?\"), "verbatim prefix must be stripped: {out}");
        assert_eq!(out, r"C:\lib\StudioA\x.mp4");
    }

    /// #63: trailing separators must be stripped (roots keep a single separator)
    #[test]
    fn normalize_db_path_strips_trailing_separators() {
        #[cfg(windows)]
        {
            assert_eq!(
                normalize_db_path(r"C:\lib\StudioA\"),
                r"C:\lib\StudioA"
            );
            assert_eq!(
                normalize_db_path(r"C:\lib\StudioA\\"),
                r"C:\lib\StudioA"
            );
            assert_eq!(normalize_db_path(r"C:\"), r"C:\");
            assert_eq!(
                normalize_db_path(r"\\server\share\StudioA\"),
                r"\\server\share\StudioA"
            );
            assert_eq!(
                normalize_db_path(r"\\server\share\"),
                r"\\server\share"
            );
        }
        #[cfg(not(windows))]
        {
            assert_eq!(normalize_db_path("/lib/StudioA/"), "/lib/StudioA");
            assert_eq!(normalize_db_path("/lib/StudioA///"), "/lib/StudioA");
            assert_eq!(normalize_db_path("/"), "/");
        }
    }

    /// #63: `\\?\Volume{…}` must stay a volume path; `\\.\` drive form folds to `C:\`
    #[cfg(windows)]
    #[test]
    fn normalize_db_path_windows_volume_and_dot_prefixes() {
        let guid = r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\lib\x.mp4";
        let out = normalize_db_path(guid);
        assert!(
            out.starts_with(r"\\?\Volume{"),
            "Volume GUID prefix must be kept: {out}"
        );
        assert_eq!(
            out,
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\lib\x.mp4"
        );
        // Mixed separators under Volume — still Volume, never bare `Volume{…}`
        let mixed = r"\\?\Volume{12345678-1234-1234-1234-123456789abc}/lib/x.mp4";
        let mixed_out = normalize_db_path(mixed);
        assert!(
            mixed_out.starts_with(r"\\?\Volume{"),
            "must not strip Volume to bare name: {mixed_out}"
        );
        assert!(!mixed_out.contains('/'), "seps normalized under Volume: {mixed_out}");

        assert_eq!(
            normalize_db_path(r"\\.\C:\lib\x.mp4"),
            r"C:\lib\x.mp4"
        );
        assert_eq!(
            normalize_db_path(r"\\.\c:/lib/x.mp4"),
            r"C:\lib\x.mp4"
        );
        let vol_dot = r"\\.\Volume{12345678-1234-1234-1234-123456789abc}\lib\x.mp4";
        let vol_dot_out = normalize_db_path(vol_dot);
        assert_eq!(
            vol_dot_out,
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\lib\x.mp4"
        );
        // Non-drive device namespace keeps \\.\
        assert_eq!(
            normalize_db_path(r"\\.\PhysicalDrive0"),
            r"\\.\PhysicalDrive0"
        );
    }

    /// #63: NFC only on macOS; Linux/Windows keep original codepoints
    #[test]
    fn normalize_db_path_nfc_macos_only_preserves_elsewhere() {
        // é as e + combining acute (NFD) vs precomposed (NFC)
        let nfd = "cafe\u{0301}";
        let nfc = "caf\u{e9}";
        assert_ne!(nfd, nfc, "precondition: NFD != NFC as Rust strings");
        #[cfg(windows)]
        let input = format!(r"C:\lib\{nfd}\x.mp4");
        #[cfg(not(windows))]
        let input = format!("/lib/{nfd}/x.mp4");
        let out = normalize_db_path(&input);
        #[cfg(target_os = "macos")]
        {
            assert_eq!(out, format!("/lib/{nfc}/x.mp4"));
            assert_eq!(normalize_db_path(&out), out, "NFC idempotent");
        }
        #[cfg(not(target_os = "macos"))]
        {
            assert!(
                out.contains(nfd),
                "non-macOS must keep NFD codepoints got {out}"
            );
            assert_eq!(out, normalize_db_path(&out));
            // nfc only used on macOS branch; keep binding for assert_ne precondition
            let _ = nfc;
        }
    }

    /// #72: lookup key is NFC on every OS; Files.path storage rules unchanged
    #[test]
    fn path_lookup_key_nfc_equates_nfd_on_all_platforms() {
        // Japanese voiced ka: precomposed ガ vs カ + combining dakuten
        let nfc_ga = "\u{30ac}";
        let nfd_ga = "\u{30ab}\u{3099}";
        assert_ne!(nfc_ga, nfd_ga, "precondition: NFC != NFD");
        #[cfg(windows)]
        let (nfc_path, nfd_path) = (
            format!(r"C:\lib\{nfc_ga}\x.mp4"),
            format!(r"C:\lib\{nfd_ga}\x.mp4"),
        );
        #[cfg(not(windows))]
        let (nfc_path, nfd_path) = (
            format!("/lib/{nfc_ga}/x.mp4"),
            format!("/lib/{nfd_ga}/x.mp4"),
        );
        let key_nfc = path_lookup_key(&nfc_path);
        let key_nfd = path_lookup_key(&nfd_path);
        assert_eq!(key_nfc, key_nfd, "lookup keys must match across NFC/NFD");
        assert!(
            key_nfc.contains(nfc_ga),
            "lookup key must be NFC form got {key_nfc}"
        );
        assert!(
            !key_nfc.contains(nfd_ga),
            "lookup key must not retain NFD sequence"
        );
        // Storage path on non-macOS keeps NFD codepoints
        #[cfg(not(target_os = "macos"))]
        {
            let stored = normalize_db_path(&nfd_path);
            assert!(
                stored.contains(nfd_ga),
                "Files.path must keep NFD on non-macOS got {stored}"
            );
            assert_ne!(stored, key_nfd, "lookup key must differ from NFD storage path");
        }
        #[cfg(windows)]
        {
            assert!(
                key_nfc.starts_with(r"C:\"),
                "Windows lookup key keeps drive letter fold from normalize_db_path"
            );
            assert!(
                !key_nfc.contains('/'),
                "Windows lookup key must use backslash separators"
            );
        }
    }

    /// #63: reserved device escape puts `_` before the FIRST dot
    #[test]
    fn sanitize_reserved_puts_underscore_before_first_dot() {
        assert_eq!(sanitize_segment("CON.tar.gz"), "CON_.tar.gz");
        assert_eq!(sanitize_segment("CON.foo"), "CON_.foo");
        assert_eq!(sanitize_segment("con.mp4"), "con_.mp4");
        assert_eq!(sanitize_filename_segment("CON.tar.gz"), "CON_.tar.gz");
        assert_eq!(sanitize_filename_segment("COM1.foo.bar"), "COM1_.foo.bar");
        // Still reserved if `_` were only appended after the last component
        assert!(!is_windows_reserved_device_name("CON_.tar.gz"));
        assert!(!is_windows_reserved_device_name("CON_.foo"));
        assert!(is_windows_reserved_device_name("CON.foo_"));
    }
}
