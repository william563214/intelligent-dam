//! Settings connectivity / availability checks (issue #12 / #97)
//!
//! FFmpeg binary on PATH AVDC script path exists StashDB GraphQL reachable
//! ThePornDB REST reachable when configured. Network checks accept an injected
//! GET probe so unit tests never hit the real network.

use crate::ffmpeg;
use crate::settings::{redact_secrets, settings_secrets, AppSettings};
use serde::Serialize;
use std::future::Future;
use std::path::Path;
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
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<u16, String>> + Send>>
        + Send
        + Sync,
>;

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

pub async fn check_all(settings: &AppSettings) -> ConnectivityReport {
    match reqwest_status_probe(Duration::from_secs(8)) {
        Ok(probe) => check_all_with_probe(settings, &probe).await,
        Err(e) => ConnectivityReport {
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

pub async fn check_all_with_probe(
    settings: &AppSettings,
    probe: &StatusProbe,
) -> ConnectivityReport {
    ConnectivityReport {
        ffmpeg: check_ffmpeg(),
        avdc: check_avdc(&settings.avdc_path),
        stashdb: check_stashdb_with_probe(settings, probe).await,
        theporndb: check_theporndb_with_probe(settings, probe).await,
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
    redact_secrets(&message, &secrets)
}

pub async fn check_stashdb_with_probe(
    settings: &AppSettings,
    probe: &StatusProbe,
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

    let url = trimmed.trim_end_matches('/').to_string();
    let key = settings.stashdb_api_key.trim();
    let mut headers: Vec<(String, String)> = Vec::new();
    if !key.is_empty() {
        headers.push(("ApiKey".to_string(), key.to_string()));
    }

    match probe(url, headers).await {
        Ok(status) => {
            if (500..600).contains(&status) {
                ConnectivityCheck {
                    ok: false,
                    message: sanitize_conn_message(
                        settings,
                        format!("StashDB 回應錯誤 HTTP {}", status),
                    ),
                }
            } else if key.is_empty() && status == 401 {
                ConnectivityCheck {
                    ok: false,
                    message: "StashDB 需要 API key（HTTP 401）".to_string(),
                }
            } else {
                ConnectivityCheck {
                    ok: true,
                    message: sanitize_conn_message(
                        settings,
                        format!("StashDB 可連線 HTTP {}", status),
                    ),
                }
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
            message: "ThePornDB 來源已關閉（實際查詢見 #103）".to_string(),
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

    let url = trimmed.trim_end_matches('/').to_string();
    let headers = vec![(
        "Authorization".to_string(),
        format!("Bearer {}", token),
    )];

    match probe(url, headers).await {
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn mock_probe(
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
        let captured = Arc::new(Mutex::new(Vec::new()));
        let probe = mock_probe(Ok(200), captured);
        let r = rt.block_on(check_stashdb_with_probe(&settings, &probe));
        assert!(!r.ok);
    }

    #[test]
    fn stashdb_disabled_reports_closed() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut settings = AppSettings::default();
        settings.stashdb_source.enabled = false;
        let captured = Arc::new(Mutex::new(Vec::new()));
        let probe = mock_probe(Ok(200), captured);
        let r = rt.block_on(check_stashdb_with_probe(&settings, &probe));
        assert!(!r.ok);
        assert!(r.message.contains("已關閉"));
    }

    #[test]
    fn stashdb_sends_apikey_header() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut settings = AppSettings::default();
        settings.stashdb_api_key = "secret-key-xyz".to_string();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let probe = mock_probe(Ok(200), Arc::clone(&captured));
        let r = rt.block_on(check_stashdb_with_probe(&settings, &probe));
        assert!(r.ok, "{}", r.message);
        let headers = captured.lock().unwrap().clone();
        assert!(headers
            .iter()
            .any(|(k, v)| k == "ApiKey" && v == "secret-key-xyz"));
        assert!(!r.message.contains("secret-key-xyz"));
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
        let probe = mock_probe(Ok(200), captured);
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
        let probe = mock_probe(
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
    fn check_all_with_probe_covers_three_scrape_sources() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut settings = AppSettings::default();
        settings.theporndb_source.enabled = true;
        settings.theporndb_api_token = "tok".to_string();
        settings.stashdb_api_key = "key".to_string();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let probe = mock_probe(Ok(200), captured);
        let report = rt.block_on(check_all_with_probe(&settings, &probe));
        assert!(report.stashdb.ok);
        assert!(report.theporndb.ok);
        // AVDC depends on path empty path fails without network
        assert!(!report.avdc.ok);
        assert!(report.scrape_order.contains(&"stashdb".to_string()));
        assert!(report.scrape_order.contains(&"theporndb".to_string()));
        assert!(report.scrape_order.contains(&"avdc".to_string()));
    }
}
