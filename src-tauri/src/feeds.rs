//! Reads the RSS and Atom feeds the user follows (#85). Public pages only: no login,
//! no cookies, and an address that carries a password is refused.

use crate::subtitlecat::unescape;
use crate::theporndb::JsonGetProbe;
use regex::Regex;
use reqwest::Url;
use std::sync::LazyLock;

#[allow(non_upper_case_globals)]
const max_items: usize = 200;

#[derive(Debug, PartialEq)]
pub struct Feed {
    pub title: String,
    pub items: Vec<FeedItem>,
}

#[derive(Debug, PartialEq)]
pub struct FeedItem {
    pub link: String,
    pub title: Option<String>,
    /// `YYYY-MM-DD`
    pub date: Option<String>,
}

pub fn feed_url(text: &str) -> Result<Url, String> {
    let url = Url::parse(text.trim()).map_err(|_| "請輸入完整網址，例如 https://example.com/rss")?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("只支援 http 或 https 網址".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("只能加入公開的網址，不能包含帳號或密碼".into());
    }
    Ok(url)
}

pub async fn read(url: &str, get: &JsonGetProbe) -> Result<Feed, String> {
    let url = feed_url(url)?;
    match get(url.to_string(), Vec::new()).await {
        Ok((200, body, _)) => parse(&body, &url),
        Ok((status, ..)) => Err(format!("網站沒有回應內容（HTTP {status}）")),
        Err(e) => Err(format!("無法連線：{e}")),
    }
}

fn pattern(regex: &str) -> Regex {
    Regex::new(regex).expect("feed pattern")
}

fn parse(xml: &str, url: &Url) -> Result<Feed, String> {
    static ROOT: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)<(?:rss|feed|rdf:rdf)[\s>]"));
    static ITEM: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"(?is)<(?:item|entry)[\s>].*?</(?:item|entry)>"));
    static TITLE: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"(?is)<title(?:\s[^>]*)?>(.*?)</title>"));
    static DATE: LazyLock<Regex> = LazyLock::new(|| {
        pattern(r"(?is)<(?:pubDate|published|updated|dc:date)(?:\s[^>]*)?>(.*?)</")
    });
    if !ROOT.is_match(xml) {
        return Err("這個網址不是 RSS 或 Atom 訂閱".into());
    }
    let first = |pattern: &Regex, xml: &str| {
        let found = plain(pattern.captures(xml)?.get(1)?.as_str());
        (!found.is_empty()).then_some(found)
    };
    let head = &xml[..ITEM.find(xml).map_or(xml.len(), |item| item.start())];
    Ok(Feed {
        title: first(&TITLE, head)
            .or_else(|| url.host_str().map(str::to_string))
            .unwrap_or_default(),
        items: ITEM
            .find_iter(xml)
            .take(max_items)
            .filter_map(|item| {
                Some(FeedItem {
                    link: item_link(item.as_str(), url)?,
                    title: first(&TITLE, item.as_str()),
                    date: first(&DATE, item.as_str()).and_then(|date| day(&date)),
                })
            })
            .collect(),
    })
}

/// RSS writes the address as text, Atom as `href`; some feeds only have a guid
fn item_link(item: &str, feed: &Url) -> Option<String> {
    static TEXT: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"(?is)<link(?:\s[^>]*[^/>])?>(.*?)</link>"));
    static TAG: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?is)<link\s[^>]*>"));
    static HREF: LazyLock<Regex> = LazyLock::new(|| pattern(r#"(?is)\shref\s*=\s*["']([^"']+)"#));
    static REL: LazyLock<Regex> = LazyLock::new(|| pattern(r#"(?is)\srel\s*=\s*["']([^"']+)"#));
    static GUID: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"(?is)<guid(?:\s[^>]*)?>(.*?)</guid>"));
    let text = |pattern: &Regex| Some(plain(pattern.captures(item)?.get(1)?.as_str()));
    let page = || {
        TAG.find_iter(item)
            .map(|tag| tag.as_str())
            // Others point to the file itself, comments or the feed
            .filter(|tag| REL.captures(tag).is_none_or(|rel| &rel[1] == "alternate"))
            .find_map(|tag| Some(plain(HREF.captures(tag)?.get(1)?.as_str())))
    };
    let guid = || text(&GUID).filter(|id| id.starts_with("http"));
    let found = page()
        .or_else(|| text(&TEXT))
        .filter(|link| !link.is_empty())
        .or_else(guid)?;
    let link = feed.join(&found).ok()?;
    matches!(link.scheme(), "http" | "https").then(|| link.to_string())
}

fn plain(xml: &str) -> String {
    let xml = xml.trim();
    match xml.strip_prefix("<![CDATA[").and_then(|x| x.strip_suffix("]]>")) {
        Some(text) => text.trim().to_string(),
        None => unescape(xml),
    }
}

/// `2026-12-23T…` or `Wed, 23 Dec 2026 …` as `2026-12-23`
fn day(text: &str) -> Option<String> {
    static ISO: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\d{4}-\d{2}-\d{2}"));
    static MAIL: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"\b(\d{1,2}) ([A-Z][a-z]{2})[a-z]* (\d{4})\b"));
    if let Some(iso) = ISO.find(text) {
        return Some(iso.as_str().to_string());
    }
    let found = MAIL.captures(text)?;
    let months = "JanFebMarAprMayJunJulAugSepOctNovDec";
    let month = months.find(&found[2]).filter(|at| at % 3 == 0)? / 3 + 1;
    Some(format!("{}-{month:02}-{:0>2}", &found[3], &found[1]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(xml: &str) -> Result<Feed, String> {
        parse(xml, &Url::parse("https://site.test/feeds/rss.xml").unwrap())
    }

    fn item(link: &str, title: Option<&str>, date: Option<&str>) -> FeedItem {
        FeedItem {
            link: link.into(),
            title: title.map(Into::into),
            date: date.map(Into::into),
        }
    }

    #[test]
    fn reads_rss() {
        let feed = parsed(
            r#"<?xml version="1.0"?><rss version="2.0"><channel>
            <title>Site &amp; Co</title><link>https://site.test/</link>
            <atom:link href="https://site.test/rss.xml" rel="self"/>
            <item><title><![CDATA[ABC-123 <Tom & Co>]]></title>
              <link>https://site.test/v/1?a=1&amp;b=2</link>
              <pubDate>Wed, 3 Dec 2026 10:00:00 GMT</pubDate></item>
            <item><title>It&#8217;s &#x41;BC-124</title><link>/v/2</link></item>
            <item><guid isPermaLink="true">https://site.test/v/3</guid></item>
            <item><title>bad</title><link>javascript:alert(1)</link></item>
            <item><title>no address</title><guid>123</guid></item>
            </channel></rss>"#,
        )
        .unwrap();
        assert_eq!(feed.title, "Site & Co");
        assert_eq!(
            feed.items,
            [
                item(
                    "https://site.test/v/1?a=1&b=2",
                    Some("ABC-123 <Tom & Co>"),
                    Some("2026-12-03")
                ),
                item("https://site.test/v/2", Some("It’s ABC-124"), None),
                item("https://site.test/v/3", None, None),
            ]
        );
    }

    #[test]
    fn reads_atom_and_refuses_other_pages() {
        let feed = parsed(
            r#"<feed xmlns="http://www.w3.org/2005/Atom"><link href="/" />
            <entry><title type="text">ABC-125</title>
              <link rel="enclosure" href="https://site.test/a.mp4"/>
              <link rel="alternate" type="text/html" href="https://site.test/p/5"/>
              <updated>2026-12-05T00:00:00Z</updated></entry></feed>"#,
        )
        .unwrap();
        assert_eq!(feed.title, "site.test");
        assert_eq!(
            feed.items,
            [item("https://site.test/p/5", Some("ABC-125"), Some("2026-12-05"))]
        );
        parsed("<html><title>Sign in</title></html>").unwrap_err();
        assert_eq!(parsed("<rss><channel/></rss>").unwrap().items, []);
    }

    #[test]
    fn only_public_web_addresses_are_accepted() {
        assert!(feed_url(" https://site.test/rss ").is_ok());
        for bad in ["site.test/rss", "file:///etc/passwd", "https://me:pw@site.test/rss"] {
            assert!(feed_url(bad).is_err(), "{bad}");
        }
    }
}
