//! `idam://want?text=…` links from the browser (#86)
//!
//! Any website can open such a link, so adding a number to the wanted list is all
//! it can do: every other form is refused, and nothing in it is a path or an order.

use crate::database::Database;
use crate::number_rules::{NumberFinder, NumberRule};
use crate::settings::SettingsStore;
use serde::Serialize;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, Url, UserAttentionType};

#[allow(non_upper_case_globals)]
const max_text_chars: usize = 200;
#[allow(non_upper_case_globals)]
const notice_event: &str = "browser-link";

#[derive(Debug, Clone, Serialize)]
pub struct LinkNotice {
    ok: bool,
    message: String,
    /// The settings page that asked for the restore shows the result itself
    restore: bool,
}

/// Results the page has not shown yet; the first link can arrive before the page
#[derive(Default)]
pub struct LinkNotices(Mutex<Vec<LinkNotice>>);

/// The only accepted form is `idam://want?text=…` with nothing else in it
fn wanted_text(url: &Url) -> Result<String, String> {
    let refused = || Err("已拒絕一個不支援的瀏覽器連結".to_string());
    let plain = url.scheme() == "idam"
        && url.host_str() == Some("want")
        && matches!(url.path(), "" | "/")
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.fragment().is_none();
    let mut fields = url.query_pairs();
    let (Some((name, text)), None, true) = (fields.next(), fields.next(), plain) else {
        return refused();
    };
    if name != "text" || text.chars().any(char::is_control) {
        return refused();
    }
    if text.chars().count() > max_text_chars {
        return Err(format!(
            "瀏覽器連結的文字超過 {max_text_chars} 字，請只選取番號"
        ));
    }
    Ok(text.into_owned())
}

fn add_from_link(db: &Database, url: &Url, rules: &[NumberRule]) -> Result<String, String> {
    let text = wanted_text(url)?;
    // Typed-in numbers may have any form, text from a web page may not
    if NumberFinder::new(rules).find(&text).is_none() {
        return Err("瀏覽器傳來的文字裡找不到番號".into());
    }
    db.add_wanted_number(&text, rules)
}

/// Shows `message` for a moment on whatever page is open, or on the first one to open
pub(crate) fn notify(app: &AppHandle, ok: bool, message: String) {
    show(app, LinkNotice { ok, message, restore: false });
}

pub(crate) fn notify_restore(app: &AppHandle, ok: bool, message: String) {
    show(app, LinkNotice { ok, message, restore: true });
}

fn show(app: &AppHandle, notice: LinkNotice) {
    if let Ok(mut waiting) = app.state::<LinkNotices>().0.lock() {
        waiting.push(notice);
    }
    let _ = app.emit(notice_event, ());
}

pub fn handle(app: &AppHandle, url: Url) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let result = (|| {
            let rules = app
                .state::<Mutex<SettingsStore>>()
                .lock()
                .map_err(|e| format!("Settings lock error: {e}"))?
                .load()
                .map_err(|e| format!("讀取設定失敗: {e}"))?
                .number_rules;
            let db = app.state::<Arc<Mutex<Database>>>();
            let db = db.lock().map_err(|e| format!("Database lock error: {e}"))?;
            add_from_link(&db, &url, &rules)
        })();
        match result {
            Ok(number) => notify(&app, true, format!("已把 {number} 加入想要清單")),
            Err(message) => notify(&app, false, message),
        }
        // Only flash the taskbar: the user is still busy in the browser
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.request_user_attention(Some(UserAttentionType::Informational));
        }
    });
}

#[tauri::command]
pub fn take_link_notices_command(notices: tauri::State<'_, LinkNotices>) -> Vec<LinkNotice> {
    notices
        .0
        .lock()
        .map(|mut waiting| std::mem::take(&mut *waiting))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(db: &Database, link: &str) -> Result<String, String> {
        add_from_link(db, &link.parse().unwrap(), &[])
    }

    fn release_count(db: &Database) -> i64 {
        db.conn
            .query_row("SELECT COUNT(*) FROM Releases", [], |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn finds_the_number_in_selected_text_or_a_page_title() {
        let db = Database::new(":memory:").unwrap();
        for (link, number) in [
            ("idam://want?text=ssni-644", "SSNI-644"),
            ("idam://want/?text=abp123", "ABP-123"),
            (
                "idam://want?text=IPX-535%20%E6%A8%99%E9%A1%8C%20%7C%20Some%20Site",
                "IPX-535",
            ),
        ] {
            assert_eq!(add(&db, link).as_deref(), Ok(number), "{link}");
        }
        assert_eq!(release_count(&db), 3);
        // The same number again does not add a second one
        add(&db, "idam://want?text=SSNI644").unwrap();
        assert_eq!(release_count(&db), 3);
    }

    #[test]
    fn everything_else_is_refused_and_changes_nothing() {
        let db = Database::new(":memory:").unwrap();
        let long = format!("idam://want?text=SSNI-644%20{}", "x".repeat(200));
        for link in [
            "idam://delete?text=SSNI-644",
            "idam://WANT?text=SSNI-644",
            "idam://want",
            "idam://want?",
            "idam:want?text=SSNI-644",
            "idam:///want?text=SSNI-644",
            "idam://want/all?text=SSNI-644",
            "idam://want?number=SSNI-644",
            "idam://want?text=SSNI-644&download=1",
            "idam://want?text=SSNI-644&text=ABP-123",
            "idam://want?text=SSNI-644#x",
            "idam://user@want?text=SSNI-644",
            "idam://want:80?text=SSNI-644",
            "idam://want?text=SSNI-644%0AABP-123",
            "idam://want?text=SSNI-644%00",
            "idam://want?text=",
            "idam://want?text=no%20number%20here",
            "idam://want?text=..%2F..%2Fsecret.db",
            "https://want?text=SSNI-644",
            long.as_str(),
        ] {
            assert!(add(&db, link).is_err(), "{link}");
        }
        assert_eq!(release_count(&db), 0);
    }

    /// Settings with keys, the database and its backups sit in the same folder
    #[test]
    fn the_page_can_only_read_pictures_the_app_made() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(
            config["app"]["security"]["assetProtocol"]["scope"],
            serde_json::json!([
                "$TEMP/intelligent_dam/**",
                "$APPDATA/covers/**",
                "$APPDATA/sprites/**"
            ])
        );
    }

    #[test]
    fn only_the_idam_scheme_is_registered() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(
            config["plugins"]["deep-link"]["desktop"]["schemes"],
            serde_json::json!(["idam"])
        );
    }
}
