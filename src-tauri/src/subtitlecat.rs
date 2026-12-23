//! Optional subtitle lookup on subtitlecat.com, off unless turned on in Settings (#84)

use crate::number_rules::extract_number;
use crate::settings::AppSettings;
use crate::theporndb::JsonGetProbe;
use regex::Regex;
use serde::Serialize;
use std::path::Path;
use std::sync::LazyLock;

#[allow(non_upper_case_globals)]
const site: &str = "https://www.subtitlecat.com/";

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OnlineSubtitle {
    pub title: String,
    /// The language it was translated from, as the site writes it
    pub original: Option<String>,
    pub page: String,
}

async fn read(url: String, settings: &AppSettings, get: &JsonGetProbe) -> Result<String, String> {
    if !settings.subtitlecat_enabled {
        return Err("線上找字幕目前關閉，請到「設定」的「線上字幕」開啟。".into());
    }
    match get(url, Vec::new()).await {
        Ok((200, body, _)) => Ok(body),
        Ok((status, ..)) => Err(format!("SubtitleCat 沒有回應內容（HTTP {status}）")),
        Err(e) => Err(format!("無法連線到 SubtitleCat：{e}")),
    }
}

/// Subtitles listed under this video's number; only the number is sent
pub async fn search(
    video: &Path,
    settings: &AppSettings,
    get: &JsonGetProbe,
) -> Result<Vec<OnlineSubtitle>, String> {
    let number_in = |name: &str| extract_number(name, &settings.number_rules);
    let number = video
        .file_stem()
        .and_then(|stem| number_in(&stem.to_string_lossy()))
        .ok_or("檔名裡沒有番號，無法線上找字幕")?;
    let url = reqwest::Url::parse_with_params(&format!("{site}index.php"), [("search", &number)])
        .map_err(|e| e.to_string())?;
    let html = read(url.into(), settings, get).await?;

    #[allow(non_upper_case_globals)]
    static row: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"<a href="(subs/[^"]+)">([^<]+)</a>(?:\s*\(translated from ([^)<]+)\))?"#)
            .expect("search row pattern")
    });
    Ok(row
        .captures_iter(&html)
        .map(|found| OnlineSubtitle {
            title: unescape(&found[2]),
            original: found.get(3).map(|m| unescape(m.as_str())),
            page: unescape(&found[1]),
        })
        // The site also lists names that only look alike
        .filter(|found| number_in(&found.title).as_ref() == Some(&number))
        .take(20)
        .collect())
}

/// The Chinese file of one search result, as (language, text)
pub async fn download(
    page: &str,
    settings: &AppSettings,
    get: &JsonGetProbe,
) -> Result<(&'static str, String), String> {
    let html = read(file_url(page)?, settings, get).await?;
    for language in ["zh-TW", "zh-CN"] {
        let link = Regex::new(&format!(r#"id="download_{language}"[^>]*?href="([^"]+)""#))
            .expect("download link pattern");
        if let Some(found) = link.captures(&html) {
            let url = file_url(&unescape(&found[1]))?;
            return Ok((language, read(url, settings, get).await?));
        }
    }
    Err("這份字幕沒有現成的中文版，請換一份。".into())
}

/// Never leave the site's subtitle folder, whatever the page or its links say
fn file_url(path: &str) -> Result<String, String> {
    let base = reqwest::Url::parse(site).map_err(|e| e.to_string())?;
    base.join(path)
        .ok()
        .filter(|url| url.origin() == base.origin() && url.path().starts_with("/subs/"))
        .map(String::from)
        .ok_or_else(|| "SubtitleCat 給的字幕位置不正確".into())
}

/// The entities web pages and feeds use
pub(crate) fn unescape(text: &str) -> String {
    static CODE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"&#(?:x([0-9a-fA-F]+)|([0-9]+));").expect("entity pattern"));
    CODE.replace_all(text, |found: &regex::Captures| {
        let code = match (found.get(1), found.get(2)) {
            (Some(hex), _) => u32::from_str_radix(hex.as_str(), 16).ok(),
            (_, number) => number.and_then(|n| n.as_str().parse().ok()),
        };
        code.and_then(char::from_u32)
            .map_or_else(|| found[0].to_string(), String::from)
    })
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// Rows and links as the site writes them
    const RESULTS: &str = r#"
        <td><a href="subs/1692/ABC-123%20Tom%20%26%20Co.html">ABC-123 Tom &amp; Co</a> (translated from Japanese)</td>
        <td><a href="subs/7/abc-123-C.html">abc-123-C</a></td>
        <td><a href="subs/8/ABC-1234.html">ABC-1234</a> (translated from English)</td>
        <a href="list_all.php">All Uploads</a>"#;
    const PAGE: &str = r#"
        <button id="zh-TW" onclick="translate_from_server_folder('zh-TW', 'ABC-123-orig.srt', '/subs/1692/')" class="yellow-link">Translate</button>
        <a id="download_en"  onclick="log_download(1);" href="/subs/1692/ABC-123 Tom &amp; Co-en.srt" class="green-link">Download</a>
        <a id="download_zh-CN"  onclick="log_download(2); show_voting('zh-CN');" href="/subs/956/ABC-123 Tom &amp; Co-zh-CN.srt" class="green-link">Download</a>"#;

    fn on() -> AppSettings {
        AppSettings {
            subtitlecat_enabled: true,
            ..AppSettings::default()
        }
    }

    /// Answers in order, and the addresses that were asked for
    fn site_with(answers: &[(u16, &str)]) -> (JsonGetProbe, Arc<Mutex<Vec<String>>>) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        let answers: Vec<_> = answers.iter().map(|(s, b)| (*s, b.to_string())).collect();
        let get: JsonGetProbe = Box::new(move |url, _| {
            let mut log = log.lock().unwrap();
            let answer = answers.get(log.len()).cloned();
            log.push(url);
            Box::pin(async move { answer.map(|(s, b)| (s, b, None)).ok_or("offline".into()) })
        });
        (get, asked)
    }

    fn run<T>(work: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(work)
    }

    #[test]
    fn nothing_is_sent_while_turned_off() {
        let (get, asked) = site_with(&[(200, RESULTS), (200, PAGE)]);
        let off = AppSettings::default();
        assert!(!off.subtitlecat_enabled, "off by default");
        run(search(Path::new("/v/ABC-123.mp4"), &off, &get)).unwrap_err();
        run(download("subs/7/abc-123-C.html", &off, &get)).unwrap_err();
        assert!(asked.lock().unwrap().is_empty());
    }

    #[test]
    fn search_sends_only_the_number_and_keeps_only_that_number() {
        let (get, asked) = site_with(&[(200, RESULTS)]);
        let video = Path::new("/home/me/private/site.com@abc-123 secret.mp4");
        let found = run(search(video, &on(), &get)).unwrap();
        assert_eq!(
            *asked.lock().unwrap(),
            ["https://www.subtitlecat.com/index.php?search=ABC-123"]
        );
        let titles: Vec<_> = found.iter().map(|f| f.title.as_str()).collect();
        assert_eq!(titles, ["ABC-123 Tom & Co", "abc-123-C"]);
        assert_eq!(found[0].original.as_deref(), Some("Japanese"));
        assert_eq!(found[1].original, None);

        run(search(Path::new("/v/holiday.mp4"), &on(), &get)).unwrap_err();
        assert_eq!(asked.lock().unwrap().len(), 1, "no number, no request");
    }

    #[test]
    fn download_takes_the_chinese_file_from_this_site_only() {
        let (get, asked) = site_with(&[(200, PAGE), (200, "text")]);
        let page = "subs/1692/ABC-123%20Tom%20%26%20Co.html";
        assert_eq!(run(download(page, &on(), &get)).unwrap(), ("zh-CN", "text".into()));
        assert_eq!(
            *asked.lock().unwrap(),
            [
                "https://www.subtitlecat.com/subs/1692/ABC-123%20Tom%20%26%20Co.html",
                "https://www.subtitlecat.com/subs/956/ABC-123%20Tom%20&%20Co-zh-CN.srt",
            ]
        );

        let (get, _) = site_with(&[(200, "<a id=\"download_en\" href=\"/subs/1/a-en.srt\">")]);
        assert!(run(download(page, &on(), &get)).unwrap_err().contains("中文"));
        let (get, _) = site_with(&[(503, "busy")]);
        assert!(run(download(page, &on(), &get)).unwrap_err().contains("503"));

        let bad_link = PAGE.replace("/subs/956/", "//evil.test/subs/");
        let (get, asked) = site_with(&[(200, bad_link.as_str()), (200, "text")]);
        run(download(page, &on(), &get)).unwrap_err();
        assert_eq!(asked.lock().unwrap().len(), 1);
        for page in ["https://evil.test/subs/1/a.html", "subs/../index.php", "/etc/passwd"] {
            let (get, asked) = site_with(&[(200, PAGE)]);
            run(download(page, &on(), &get)).unwrap_err();
            assert!(asked.lock().unwrap().is_empty(), "{page}");
        }
    }
}
