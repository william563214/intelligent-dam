//! Optional error reports to the project's Sentry (#81); off until the user turns them on.
//!
//! Posts Sentry's envelope format directly: the SDK needs a newer Rust than this project.
//! Only the version, the system, the category and our own wording leave this computer.

use regex::Regex;
use serde_json::json;
use std::collections::HashSet;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Set while building a release; without it there is nowhere to report to
const BUILD_DSN: Option<&str> = option_env!("IDAM_SENTRY_DSN");
/// A broken disk can fail thousands of files
const MAX_PER_RUN: usize = 20;

static REPORTER: Mutex<Option<Reporter>> = Mutex::new(None);

struct Reporter {
    dsn: String,
    address: String,
    client: reqwest::Client,
    sent: HashSet<String>,
}

pub(crate) fn is_available() -> bool {
    BUILD_DSN.and_then(envelope_address).is_some()
}

pub(crate) fn configure(enabled: bool) {
    configure_with(BUILD_DSN.filter(|_| enabled));
}

pub fn configure_with(dsn: Option<&str>) {
    let Ok(mut reporter) = REPORTER.lock() else {
        return;
    };
    // Saving the settings again must not repeat what was sent
    if dsn.is_none() || reporter.is_none() {
        *reporter = dsn.and_then(Reporter::new);
    }
}

/// `https://key@host/7` accepts reports at `https://host/api/7/envelope/`
fn envelope_address(dsn: &str) -> Option<String> {
    let mut url = reqwest::Url::parse(dsn.trim()).ok()?;
    let secure = url.scheme() == "https" || crate::settings::is_loopback_host(url.host_str());
    let (prefix, project) = url.path().rsplit_once('/')?;
    if !secure || url.username().is_empty() || project.is_empty() {
        return None;
    }
    let path = format!("{prefix}/api/{project}/envelope/");
    url.set_path(&path);
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    Some(url.into())
}

impl Reporter {
    fn new(dsn: &str) -> Option<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .ok()?;
        Some(Reporter {
            dsn: dsn.trim().into(),
            address: envelope_address(dsn)?,
            client,
            sent: HashSet::new(),
        })
    }

    /// `None` when this was already said or enough was said
    fn envelope(&mut self, category: &str, text: &str) -> Option<String> {
        // "job 7 failed" and "job 8 failed" are the same problem
        let same: String = text.chars().filter(|c| !c.is_ascii_digit()).collect();
        if self.sent.len() >= MAX_PER_RUN || !self.sent.insert(format!("{category} {same}")) {
            return None;
        }
        let event_id = event_id();
        let version = env!("CARGO_PKG_VERSION");
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let event = json!({
            "event_id": event_id,
            "timestamp": now,
            "platform": "native",
            "level": "error",
            "logger": category,
            "logentry": { "formatted": text },
            "release": format!("intelligent-dam@{version}"),
            "tags": { "os": std::env::consts::OS, "arch": std::env::consts::ARCH },
            "sdk": { "name": "idam", "version": version, "settings": { "infer_ip": "never" } },
        });
        let header = json!({ "event_id": event_id, "dsn": self.dsn });
        Some(format!("{header}\n{}\n{event}\n", json!({ "type": "event" })))
    }
}

/// A random UUID v4 without dashes
fn event_id() -> String {
    let random = || u128::from(RandomState::new().build_hasher().finish());
    let bits = (random() << 64) | random();
    let bits = (bits & !(0xf << 76) & !(0x3 << 62)) | (0x4 << 76) | (0x2 << 62);
    format!("{bits:032x}")
}

/// Never waits and never fails: a report must not get in the way of the work
pub(crate) fn report(category: &str, message: &str) {
    send(category, || own_words(message));
}

fn send(category: &str, text: impl FnOnce() -> String) {
    // Not `lock`: a crash in here must not make the crash report wait for itself
    let Ok(mut guard) = REPORTER.try_lock() else {
        return;
    };
    let Some(reporter) = guard.as_mut() else {
        return;
    };
    let Some(envelope) = reporter.envelope(category, &text()) else {
        return;
    };
    let request = reporter
        .client
        .post(&reporter.address)
        .header("Content-Type", "application/x-sentry-envelope")
        .body(envelope);
    tauri::async_runtime::spawn(async move {
        let _ = request.send().await;
    });
}

/// The part of a message this program wrote itself, plus error codes.
///
/// What follows a colon comes from elsewhere (paths, titles, output of other tools) and
/// what is quoted is a name, so neither is kept; masking only paths would miss titles.
fn own_words(message: &str) -> String {
    let pattern = |p: &str| Regex::new(p).expect("fixed pattern");
    let unquoted = pattern(r#"(?s)「.*」|『.*』|".*"|'.*'|`.*`"#).replace_all(message, "…");
    let end = pattern(r"[:：\\\r\n]|(^|[\s(=\[])[/~]\S");
    let own = end.split(&unquoted).next().unwrap_or("");
    // A number like ABC-123 or a file name that slipped in
    let own = pattern(r"\S+\.[A-Za-z]\w{1,3}\b|\b[A-Za-z]{2,}-?\d{3,}\b").replace_all(own, "…");
    let codes: Vec<&str> = pattern(r"(?i)\b(os error|http|code) \d{1,6}\b")
        .find_iter(message)
        .map(|code| code.as_str())
        .take(3)
        .collect();
    let mut text: String = own.trim().chars().take(200).collect();
    if !codes.is_empty() {
        text += &format!(" ({})", codes.join(", "));
    }
    text
}

/// Also report crashes, by their place in the source
pub(crate) fn report_panics() {
    let print = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        print(info);
        let place = info.location().map_or(String::new(), |at| {
            let file = at.file().rsplit(['/', '\\']).next().unwrap_or("");
            format!(" at {file}, line {}", at.line())
        });
        let payload = info.payload();
        let message = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied())
            .unwrap_or("");
        send("panic", || format!("{}{place}", own_words(message)));
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_our_own_words_and_error_codes_are_kept() {
        for (message, expected) in [
            ("batch organize move failed", "batch organize move failed"),
            ("pending_move_to startup recovery failed: rename C:\\影片\\a b.mp4: denied (os error 5)",
             "pending_move_to startup recovery failed (os error 5)"),
            ("cannot read /Users/ada/影片/a b.mp4", "cannot read"),
            ("cannot read ~/v/a.mp4", "cannot read"),
            ("cannot read C:\\Users\\ada\\a.mp4 (os error 2)", "cannot read C (os error 2)"),
            ("cannot read \\\\nas\\影片\\a.mp4", "cannot read"),
            ("檢查「Ada 」K」的新作失敗：StashDB 拒絕存取", "檢查…的新作失敗"),
            ("tag \"Some One\" is locked", "tag … is locked"),
            ("no match for ABC-123 in abc00123.mp4", "no match for … in …"),
            ("StashDB HTTP 403 — degrade to next source", "StashDB HTTP 403 — degrade to next source (HTTP 403)"),
            ("scrape: 片名\n第二行 secret-title", "scrape"),
            ("first line\nsecret title", "first line"),
            ("job 7 exhausted retries (3/5): x", "job 7 exhausted retries (3/5)"),
        ] {
            assert_eq!(own_words(message), expected, "{message}");
        }
        assert!(own_words(&"長".repeat(999)).chars().count() <= 200);
    }

    #[test]
    fn a_problem_is_sent_once_and_a_run_has_a_limit() {
        let mut reporter = Reporter::new("https://key@example.test/7").unwrap();
        let envelope = reporter.envelope("queue", "job 7 failed").unwrap();
        assert!(reporter.envelope("queue", "job 8 failed").is_none());
        let lines: Vec<serde_json::Value> =
            envelope.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0]["event_id"], lines[2]["event_id"]);
        assert_eq!(lines[1]["type"], "event");
        let id = lines[0]["event_id"].as_str().unwrap();
        assert!(id.len() == 32 && &id[12..13] == "4" && "89ab".contains(&id[16..17]), "{id}");
        assert_ne!(event_id(), event_id());
        let mut keys: Vec<&str> =
            lines[2].as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["event_id", "level", "logentry", "logger", "platform", "release", "sdk", "tags",
             "timestamp"],
            "nothing else is sent"
        );
        let more = ('a'..='z').filter(|c| reporter.envelope("scan", &c.to_string()).is_some());
        assert_eq!(more.count(), MAX_PER_RUN - 1);
    }

    #[test]
    fn a_bad_address_turns_reports_off() {
        let address = envelope_address("https://key@o1.ingest.sentry.io/7");
        assert_eq!(address.as_deref(), Some("https://o1.ingest.sentry.io/api/7/envelope/"));
        let address = envelope_address("https://key@example.test/sentry/7");
        assert_eq!(address.as_deref(), Some("https://example.test/sentry/api/7/envelope/"));
        for bad in ["", "key", "https://example.test/7", "https://key@example.test/", "http://key@example.test/7"] {
            assert_eq!(envelope_address(bad), None, "{bad}");
        }
    }
}
