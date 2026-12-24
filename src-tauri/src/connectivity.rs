//! Settings connectivity / availability checks (issue #12 / #97)
//!
//! FFmpeg binary on PATH AVDC script path exists StashDB GraphQL reachable
//! ThePornDB REST reachable when configured. Network checks accept injected
//! HTTP probes so unit tests never hit the real network.
//! StashDB requires ApiKey and uses a light GraphQL POST not a bare GET.
//! CI covers Linux Windows and macOS for these offline probe tests.

use crate::ffmpeg;
use crate::scraper::normalize_stashdb_graphql_url;
use crate::settings::{
    sanitize_error_message, settings_secrets, theporndb_url_insecure_scheme_warning,
    warn_theporndb_insecure_url_if_needed, AppSettings,
};
use serde::Serialize;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::time::Duration;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectivityCheck {
    pub ok: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectivityReport {
    pub ffmpeg: ConnectivityCheck,
    pub avdc: ConnectivityCheck,
    pub stashdb: ConnectivityCheck,
    pub theporndb: ConnectivityCheck,
    /// Enabled scrape sources in priority order (avdc / stashdb / theporndb).
    pub scrape_order: Vec<String>,
}

/// Headers + URL GET probe returning HTTP status (or transport error).
pub type StatusProbe = Box<
    dyn Fn(
            String,
            Vec<(String, String)>,
        ) -> Pin<Box<dyn Future<Output = Result<u16, String>> + Send>>
        + Send
        + Sync,
>;

/// JSON POST probe for StashDB GraphQL connectivity (status + body).
pub type JsonPostProbe = Box<
    dyn Fn(
            String,
            Vec<(String, String)>,
            String,
        ) -> Pin<Box<dyn Future<Output = Result<(u16, String), String>> + Send>>
        + Send
        + Sync,
>;

#[allow(non_upper_case_globals)]
const stashdb_insecure_url_warning: &str = "StashDB URL 未使用 https，API key 可能以明文傳送";

#[allow(non_upper_case_globals)]
const stashdb_version_query: &str = "{ version { version } }";

pub fn reqwest_status_probe(timeout: Duration) -> Result<StatusProbe, String> {
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|e| format!("無法建立 HTTP 客戶端: {}", e))?;
    Ok(Box::new(move |url, headers| {
        let client = client.clone();
        Box::pin(async move {
            let mut req = client.get(&url);
            for (name, value) in &headers {
                req = req.header(name, value);
            }
            let resp = req.send().await.map_err(|e| e.to_string())?;
            Ok(resp.status().as_u16())
        })
    }))
}

pub fn reqwest_json_post_probe(timeout: Duration) -> Result<JsonPostProbe, String> {
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|e| format!("無法建立 HTTP 客戶端: {}", e))?;
    Ok(Box::new(move |url, headers, body| {
        let client = client.clone();
        Box::pin(async move {
            let mut req = client.post(&url).header("Content-Type", "application/json");
            for (name, value) in &headers {
                req = req.header(name, value);
            }
            let resp = req.body(body).send().await.map_err(|e| e.to_string())?;
            let status = resp.status().as_u16();
            let text = resp.text().await.map_err(|e| e.to_string())?;
            Ok((status, text))
        })
    }))
}

pub async fn check_all(settings: &AppSettings) -> ConnectivityReport {
    let get_probe = reqwest_status_probe(Duration::from_secs(8));
    let post_probe = reqwest_json_post_probe(Duration::from_secs(8));
    match (get_probe, post_probe) {
        (Ok(get), Ok(post)) => check_all_with_probes(settings, &get, &post).await,
        (Err(e), _) | (_, Err(e)) => ConnectivityReport {
            ffmpeg: check_ffmpeg(),
            avdc: check_avdc(&settings.avdc_path),
            stashdb: ConnectivityCheck {
                ok: false,
                message: e.clone(),
            },
            theporndb: ConnectivityCheck {
                ok: false,
                message: e,
            },
            scrape_order: settings
                .ordered_enabled_sources()
                .into_iter()
                .map(str::to_string)
                .collect(),
        },
    }
}

pub async fn check_all_with_probes(
    settings: &AppSettings,
    get_probe: &StatusProbe,
    post_probe: &JsonPostProbe,
) -> ConnectivityReport {
    ConnectivityReport {
        ffmpeg: check_ffmpeg(),
        avdc: check_avdc(&settings.avdc_path),
        stashdb: check_stashdb_with_probe(settings, post_probe).await,
        theporndb: check_theporndb_with_probe(settings, get_probe).await,
        scrape_order: settings
            .ordered_enabled_sources()
            .into_iter()
            .map(str::to_string)
            .collect(),
    }
}

pub fn check_ffmpeg() -> ConnectivityCheck {
    if ffmpeg::check_ffmpeg_available() {
        ConnectivityCheck {
            ok: true,
            message: "FFmpeg 可用".to_string(),
        }
    } else {
        ConnectivityCheck {
            ok: false,
            message: "找不到 ffmpeg 請確認已安裝並在 PATH 中".to_string(),
        }
    }
}

pub fn check_avdc(avdc_path: &str) -> ConnectivityCheck {
    let trimmed = avdc_path.trim();
    if trimmed.is_empty() {
        return ConnectivityCheck {
            ok: false,
            message: "尚未設定 AV_Data_Capture 路徑".to_string(),
        };
    }
    let path = Path::new(trimmed);
    if !path.exists() {
        return ConnectivityCheck {
            ok: false,
            message: format!("路徑不存在: {}", trimmed),
        };
    }
    if !path.is_file() {
        return ConnectivityCheck {
            ok: false,
            message: format!("路徑不是檔案: {}", trimmed),
        };
    }
    ConnectivityCheck {
        ok: true,
        message: format!("AVDC 腳本存在: {}", trimmed),
    }
}

fn sanitize_conn_message(settings: &AppSettings, message: String) -> String {
    let secrets = settings_secrets(settings);
    sanitize_error_message(&message, &secrets)
}

/// StashDB GraphQL connectivity requires ApiKey then posts a light query.
pub async fn check_stashdb_with_probe(
    settings: &AppSettings,
    probe: &JsonPostProbe,
) -> ConnectivityCheck {
    if !settings.stashdb_source.enabled {
        return ConnectivityCheck {
            ok: false,
            message: "StashDB 來源已關閉".to_string(),
        };
    }

    let trimmed = settings.stashdb_url.trim();
    if trimmed.is_empty() {
        return ConnectivityCheck {
            ok: false,
            message: "尚未設定 StashDB URL".to_string(),
        };
    }

    let key = settings.stashdb_api_key.trim();
    if key.is_empty() {
        return ConnectivityCheck {
            ok: false,
            message: "尚未設定 StashDB API key（GraphQL 需要 ApiKey）".to_string(),
        };
    }

    let url = normalize_stashdb_graphql_url(trimmed);
    let insecure = theporndb_url_insecure_scheme_warning(&url).is_some();
    let headers = vec![("ApiKey".to_string(), key.to_string())];
    let body = serde_json::json!({ "query": stashdb_version_query }).to_string();

    let mut check = stashdb_answer(settings, probe(url, headers, body).await);
    if insecure {
        check.message = format!("{stashdb_insecure_url_warning}；{}", check.message);
    }
    check
}

fn stashdb_answer(
    settings: &AppSettings,
    answer: Result<(u16, String), String>,
) -> ConnectivityCheck {
    match answer {
        Ok((status, text)) => {
            if status == 401 || status == 403 {
                return ConnectivityCheck {
                    ok: false,
                    message: format!("StashDB 認證失敗 HTTP {}", status),
                };
            }
            if (500..600).contains(&status) {
                return ConnectivityCheck {
                    ok: false,
                    message: sanitize_conn_message(
                        settings,
                        format!("StashDB 回應錯誤 HTTP {}", status),
                    ),
                };
            }
            if !(200..300).contains(&status) {
                return ConnectivityCheck {
                    ok: false,
                    message: sanitize_conn_message(
                        settings,
                        format!("StashDB 回應錯誤 HTTP {}", status),
                    ),
                };
            }
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(errors) = json.get("errors").and_then(|e| e.as_array()) {
                    if !errors.is_empty() {
                        let msg = errors
                            .iter()
                            .filter_map(|e| e.get("message").and_then(|m| m.as_str()))
                            .collect::<Vec<_>>()
                            .join("; ");
                        return ConnectivityCheck {
                            ok: false,
                            message: sanitize_conn_message(
                                settings,
                                format!("StashDB GraphQL 錯誤: {}", msg),
                            ),
                        };
                    }
                }
            }
            ConnectivityCheck {
                ok: true,
                message: sanitize_conn_message(
                    settings,
                    format!("StashDB GraphQL 可連線 HTTP {}", status),
                ),
            }
        }
        Err(e) => ConnectivityCheck {
            ok: false,
            message: sanitize_conn_message(
                settings,
                format!("無法連線 StashDB: {}", e),
            ),
        },
    }
}

pub async fn check_theporndb_with_probe(
    settings: &AppSettings,
    probe: &StatusProbe,
) -> ConnectivityCheck {
    if !settings.theporndb_source.enabled {
        return ConnectivityCheck {
            ok: false,
            message: "ThePornDB 來源已關閉".to_string(),
        };
    }

    let trimmed = settings.theporndb_url.trim();
    if trimmed.is_empty() {
        return ConnectivityCheck {
            ok: false,
            message: "尚未設定 ThePornDB URL".to_string(),
        };
    }

    let token = settings.theporndb_api_token.trim();
    if token.is_empty() {
        return ConnectivityCheck {
            ok: false,
            message: "尚未設定 ThePornDB Bearer token".to_string(),
        };
    }

    // #122: warn before probe when URL is non-https outside loopback
    warn_theporndb_insecure_url_if_needed(trimmed);
    let scheme_note = theporndb_url_insecure_scheme_warning(trimmed);

    // Lightweight auth probe (#103): list one site; 401/403 = failure
    let url = format!("{}/sites?per_page=1", trimmed.trim_end_matches('/'));
    let headers = vec![(
        "Authorization".to_string(),
        format!("Bearer {}", token),
    )];

    let mut check = match probe(url, headers).await {
        Ok(status) => {
            if (500..600).contains(&status) {
                ConnectivityCheck {
                    ok: false,
                    message: sanitize_conn_message(
                        settings,
                        format!("ThePornDB 回應錯誤 HTTP {}", status),
                    ),
                }
            } else if status == 401 || status == 403 {
                ConnectivityCheck {
                    ok: false,
                    message: format!("ThePornDB 認證失敗 HTTP {}", status),
                }
            } else {
                ConnectivityCheck {
                    ok: true,
                    message: sanitize_conn_message(
                        settings,
                        format!("ThePornDB 可連線 HTTP {}", status),
                    ),
                }
            }
        }
        Err(e) => ConnectivityCheck {
            ok: false,
            message: sanitize_conn_message(
                settings,
                format!("無法連線 ThePornDB: {}", e),
            ),
        },
    };
    if let Some(note) = scheme_note {
        check.message = format!("{}；{}", note, check.message);
    }
    check
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn mock_get_probe(
        status: Result<u16, String>,
        captured: Arc<Mutex<Vec<(String, String)>>>,
    ) -> StatusProbe {
        let status = Arc::new(Mutex::new(status));
        Box::new(move |_url, headers| {
            *captured.lock().unwrap() = headers;
            let status = status.lock().unwrap().clone();
            Box::pin(async move { status })
        })
    }

    fn mock_post_probe(
        result: Result<(u16, String), String>,
        captured_headers: Arc<Mutex<Vec<(String, String)>>>,
        captured_body: Arc<Mutex<String>>,
    ) -> JsonPostProbe {
        let result = Arc::new(Mutex::new(result));
        Box::new(move |_url, headers, body| {
            *captured_headers.lock().unwrap() = headers;
            *captured_body.lock().unwrap() = body;
            let result = result.lock().unwrap().clone();
            Box::pin(async move { result })
        })
    }

    #[test]
    fn avdc_empty_path_fails() {
        let r = check_avdc("");
        assert!(!r.ok);
        assert!(r.message.contains("尚未設定"));
    }

    #[test]
    fn avdc_missing_path_fails() {
        let r = check_avdc("/no/such/avdc_script_xyz.py");
        assert!(!r.ok);
        assert!(r.message.contains("不存在"));
    }

    #[test]
    fn avdc_existing_file_passes() {
        let dir = std::env::temp_dir().join(format!(
            "idam_avdc_check_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("AV_Data_Capture.py");
        std::fs::write(&script, "# stub\n").unwrap();
        let r = check_avdc(script.to_str().unwrap());
        assert!(r.ok, "{}", r.message);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stashdb_empty_url_fails() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut settings = AppSettings::default();
        settings.stashdb_url = "  ".to_string();
        settings.stashdb_api_key = "k".to_string();
        let headers = Arc::new(Mutex::new(Vec::new()));
        let body = Arc::new(Mutex::new(String::new()));
        let probe = mock_post_probe(Ok((200, "{}".into())), headers, body);
        let r = rt.block_on(check_stashdb_with_probe(&settings, &probe));
        assert!(!r.ok);
        assert!(r.message.contains("尚未設定"));
    }

    #[test]
    fn stashdb_missing_api_key_fails_without_network() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut settings = AppSettings::default();
        settings.stashdb_api_key = String::new();
        let headers = Arc::new(Mutex::new(Vec::new()));
        let body = Arc::new(Mutex::new(String::new()));
        let called = Arc::new(Mutex::new(false));
        let called_c = Arc::clone(&called);
        let probe: JsonPostProbe = Box::new(move |_u, h, b| {
            *called_c.lock().unwrap() = true;
            *headers.lock().unwrap() = h;
            *body.lock().unwrap() = b;
            Box::pin(async move { Ok((200u16, "{}".into())) })
        });
        let r = rt.block_on(check_stashdb_with_probe(&settings, &probe));
        assert!(!r.ok);
        assert!(r.message.contains("API key") || r.message.contains("ApiKey"));
        assert!(!*called.lock().unwrap(), "must not call network without key");
    }

    #[test]
    fn stashdb_disabled_reports_closed() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut settings = AppSettings::default();
        settings.stashdb_source.enabled = false;
        settings.stashdb_api_key = "k".to_string();
        let headers = Arc::new(Mutex::new(Vec::new()));
        let body = Arc::new(Mutex::new(String::new()));
        let probe = mock_post_probe(Ok((200, "{}".into())), headers, body);
        let r = rt.block_on(check_stashdb_with_probe(&settings, &probe));
        assert!(!r.ok);
        assert!(r.message.contains("已關閉"));
    }

    #[test]
    fn stashdb_posts_graphql_with_apikey() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut settings = AppSettings::default();
        settings.stashdb_api_key = "secret-key-xyz".to_string();
        settings.stashdb_url = "https://stashdb.org".to_string();
        let headers = Arc::new(Mutex::new(Vec::new()));
        let body = Arc::new(Mutex::new(String::new()));
        let probe = mock_post_probe(
            Ok((200, r#"{"data":{"version":{"version":"1"}}}"#.into())),
            Arc::clone(&headers),
            Arc::clone(&body),
        );
        let r = rt.block_on(check_stashdb_with_probe(&settings, &probe));
        assert!(r.ok, "{}", r.message);
        let headers = headers.lock().unwrap().clone();
        assert!(headers
            .iter()
            .any(|(k, v)| k == "ApiKey" && v == "secret-key-xyz"));
        let body = body.lock().unwrap().clone();
        assert!(body.contains("version"));
        assert!(!r.message.contains("secret-key-xyz"));
    }

    #[test]
    fn stashdb_check_warns_when_the_key_travels_in_the_clear() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for (url, warned) in [
            ("http://box.example", true),
            ("https://box.example", false),
            ("http://127.0.0.1:9999", false),
        ] {
            let settings = AppSettings {
                stashdb_api_key: "secret-key-xyz".to_string(),
                stashdb_url: url.to_string(),
                ..AppSettings::default()
            };
            let probe = mock_post_probe(
                Ok((200, r#"{"data":{}}"#.into())),
                Arc::new(Mutex::new(Vec::new())),
                Arc::new(Mutex::new(String::new())),
            );
            let check = rt.block_on(check_stashdb_with_probe(&settings, &probe));
            assert!(check.ok, "{}", check.message);
            assert_eq!(check.message.contains("明文"), warned, "{url}");
            assert!(!check.message.contains("secret-key-xyz"));
        }
    }

    #[test]
    fn stashdb_401_and_403_fail() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for code in [401u16, 403u16] {
            let mut settings = AppSettings::default();
            settings.stashdb_api_key = "bad".to_string();
            let headers = Arc::new(Mutex::new(Vec::new()));
            let body = Arc::new(Mutex::new(String::new()));
            let probe = mock_post_probe(Ok((code, "denied".into())), headers, body);
            let r = rt.block_on(check_stashdb_with_probe(&settings, &probe));
            assert!(!r.ok, "status {}", code);
            assert!(r.message.contains("認證失敗"));
        }
    }

    #[test]
    fn theporndb_requires_token_when_enabled() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut settings = AppSettings::default();
        settings.theporndb_source.enabled = true;
        settings.theporndb_api_token = String::new();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let probe = mock_get_probe(Ok(200), captured);
        let r = rt.block_on(check_theporndb_with_probe(&settings, &probe));
        assert!(!r.ok);
        assert!(r.message.contains("Bearer"));
    }

    #[test]
    fn theporndb_sends_bearer_and_redacts_token_in_errors() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut settings = AppSettings::default();
        settings.theporndb_source.enabled = true;
        settings.theporndb_api_token = "tpdb-token-abc".to_string();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let probe = mock_get_probe(
            Err("connection refused tpdb-token-abc".to_string()),
            Arc::clone(&captured),
        );
        let r = rt.block_on(check_theporndb_with_probe(&settings, &probe));
        assert!(!r.ok);
        assert!(!r.message.contains("tpdb-token-abc"));
        assert!(r.message.contains("[REDACTED]"));
        let headers = captured.lock().unwrap().clone();
        assert!(headers
            .iter()
            .any(|(k, v)| k == "Authorization" && v == "Bearer tpdb-token-abc"));
    }

    #[test]
    fn theporndb_http_remote_mentions_insecure_scheme_without_token() {
        use crate::settings::theporndb_insecure_url_warning;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut settings = AppSettings::default();
        settings.theporndb_source.enabled = true;
        settings.theporndb_url = "http://api.theporndb.net".to_string();
        settings.theporndb_api_token = "tpdb-token-abc".to_string();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let probe = mock_get_probe(Ok(200), captured);
        let r = rt.block_on(check_theporndb_with_probe(&settings, &probe));
        assert!(r.ok);
        assert!(r.message.contains(theporndb_insecure_url_warning));
        assert!(!r.message.contains("tpdb-token-abc"));
    }

    #[test]
    fn theporndb_http_loopback_skips_insecure_scheme_note() {
        use crate::settings::theporndb_insecure_url_warning;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut settings = AppSettings::default();
        settings.theporndb_source.enabled = true;
        settings.theporndb_url = "http://127.0.0.1:9090".to_string();
        settings.theporndb_api_token = "tok".to_string();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let probe = mock_get_probe(Ok(200), captured);
        let r = rt.block_on(check_theporndb_with_probe(&settings, &probe));
        assert!(r.ok);
        assert!(!r.message.contains(theporndb_insecure_url_warning));
    }

    #[test]
    fn check_all_with_probes_covers_three_scrape_sources() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut settings = AppSettings::default();
        settings.theporndb_source.enabled = true;
        settings.theporndb_api_token = "tok".to_string();
        settings.stashdb_api_key = "key".to_string();
        let get_headers = Arc::new(Mutex::new(Vec::new()));
        let get_probe = mock_get_probe(Ok(200), get_headers);
        let post_headers = Arc::new(Mutex::new(Vec::new()));
        let post_body = Arc::new(Mutex::new(String::new()));
        let post_probe = mock_post_probe(
            Ok((200, r#"{"data":{"version":{"version":"x"}}}"#.into())),
            post_headers,
            post_body,
        );
        let report = rt.block_on(check_all_with_probes(&settings, &get_probe, &post_probe));
        assert!(report.stashdb.ok);
        assert!(report.theporndb.ok);
        assert!(!report.avdc.ok);
        assert!(report.scrape_order.contains(&"stashdb".to_string()));
        assert!(report.scrape_order.contains(&"theporndb".to_string()));
        assert!(report.scrape_order.contains(&"avdc".to_string()));
    }
}
