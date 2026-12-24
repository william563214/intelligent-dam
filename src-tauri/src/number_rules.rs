//! Release-number (番號) detection shared by scraping and path templates (#80)
//!
//! User rules run first in list order; built-in rules always run after them so
//! a broken user rule can never leave the app without detection.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

/// One user rule: `pattern` is a regex, `format` builds the number from its groups
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NumberRule {
    pub pattern: String,
    /// e.g. `$1-$2`; empty keeps the whole match
    #[serde(default)]
    pub format: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NumberMatch {
    pub number: String,
    /// Which rule matched, for the Settings test box
    pub rule: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NumberRuleTest {
    /// Same length as the input rules; null when the rule is valid
    pub errors: Vec<Option<String>>,
    pub number: Option<String>,
    pub rule: Option<String>,
}

/// Words that look like a maker prefix but are quality tags, counters or camera names
#[allow(non_upper_case_globals)]
const not_a_maker: &[&str] = &[
    "HD", "FHD", "UHD", "SD", "HQ", "HHD", "HEVC", "AVC", "AAC", "DTS", "DDP", "WEB", "DVD",
    "BD", "VOL", "PART", "PT", "EP", "EPISODE", "CD", "DISC", "DISK", "SEASON", "NO", "VER",
    "CH", "CHAPTER", "SCENE", "TRACK", "VIDEO", "VID", "MOVIE", "FILM", "CLIP", "SAMPLE", "IMG",
    "DSC", "DSCN", "MVI", "MOV", "GOPR", "PXL", "CAM",
];

fn builtin_regex(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("built-in number regex"))
}

/// `1080p` in `Road Trip 1080p`
fn is_resolution(digits: &str, rest: &str) -> bool {
    let mut rest = rest.chars();
    ["480", "540", "576", "720", "1080", "1440", "2160", "4320"].contains(&digits)
        && matches!(rest.next(), Some('p' | 'P' | 'i' | 'I'))
        && !rest.next().is_some_and(char::is_alphanumeric)
}

fn builtin_match(stem: &str) -> Option<NumberMatch> {
    #[allow(non_upper_case_globals)]
    static fc2: OnceLock<Regex> = OnceLock::new();
    #[allow(non_upper_case_globals)]
    static heyzo: OnceLock<Regex> = OnceLock::new();
    #[allow(non_upper_case_globals)]
    static general: OnceLock<Regex> = OnceLock::new();
    #[allow(non_upper_case_globals)]
    static site_suffix: OnceLock<Regex> = OnceLock::new();

    let found = |number: String, rule: &str| {
        Some(NumberMatch {
            number,
            rule: format!("內建：{rule}"),
        })
    };

    let re = builtin_regex(
        &fc2,
        r"(?i)(?:^|[^A-Z0-9])FC2[-_\s]*(?:PPV[-_\s]*)?([0-9]{5,8})(?:[^0-9]|$)",
    );
    if let Some(cap) = re.captures(stem) {
        return found(format!("FC2-PPV-{}", &cap[1]), "FC2");
    }
    let re = builtin_regex(
        &heyzo,
        r"(?i)(?:^|[^A-Z0-9])HEYZO[-_\s]*(?:HD[-_\s]*)?([0-9]{4})(?:[^0-9]|$)",
    );
    if let Some(cap) = re.captures(stem) {
        return found(format!("HEYZO-{}", &cap[1]), "HEYZO");
    }

    let re = builtin_regex(
        &general,
        r"(?i)(?:^|[^A-Z0-9])([0-9]{3})?([A-Z]{2,10})([-_\s]?)([0-9]{2,})",
    );
    // e.g. `hhd800.com@SSNI-644`
    let site = builtin_regex(
        &site_suffix,
        r"(?i)^\.(?:com|net|org|cc|tv|me|xyz|vip|top|la|co)(?:[^A-Z0-9]|$)",
    );
    for cap in re.captures_iter(stem) {
        let maker = cap[2].to_uppercase();
        let (separator, digits) = (&cap[3], &cap[4]);
        let rest = &stem[cap.get(0)?.end()..];
        let year = digits.len() == 4
            && (digits.starts_with("19") || digits.starts_with("20"))
            && (separator != "-" || maker.len() > 5);
        if digits.len() > 5
            || (digits.len() == 2 && separator != "-")
            || year
            || not_a_maker.contains(&maker.as_str())
            || is_resolution(digits, rest)
            || site.is_match(rest)
        {
            continue;
        }
        return match cap.get(1) {
            Some(prefix) => found(
                format!("{}{maker}-{digits}", prefix.as_str()),
                "數字開頭番號",
            ),
            None => found(format!("{maker}-{digits}"), "一般番號"),
        };
    }
    None
}

/// `$1_$2` means group `1_` to the regex crate; users mean group 1 then `_`
fn normalized_format(format: &str) -> String {
    #[allow(non_upper_case_globals)]
    static group_ref: OnceLock<Regex> = OnceLock::new();
    let format = format.trim();
    if format.is_empty() {
        return "$0".to_string();
    }
    builtin_regex(&group_ref, r"\$([0-9]+)")
        .replace_all(format, "$${$1}")
        .into_owned()
}

fn compile_rule(rule: &NumberRule) -> Result<Regex, String> {
    #[allow(non_upper_case_globals)]
    static group_ref: OnceLock<Regex> = OnceLock::new();
    let pattern = rule.pattern.trim();
    if pattern.is_empty() {
        return Err("規則不可空白".to_string());
    }
    let re = Regex::new(&format!("(?i){pattern}")).map_err(|e| {
        let text = e.to_string();
        let reason = text.lines().last().unwrap_or_default();
        format!("正則寫法有誤（{}）", reason.trim_start_matches("error: "))
    })?;
    let refs = builtin_regex(&group_ref, r"\$\{([0-9]+)\}");
    for cap in refs.captures_iter(&normalized_format(&rule.format)) {
        let known = cap[1]
            .parse::<usize>()
            .is_ok_and(|n| n < re.captures_len());
        if !known {
            return Err(format!("輸出格式用到不存在的群組 ${}", &cap[1]));
        }
    }
    Ok(re)
}

/// Compiled rules, for callers that look at many names. Invalid rules are skipped
pub struct NumberFinder(Vec<(String, Regex, String)>);

impl NumberFinder {
    pub fn new(rules: &[NumberRule]) -> Self {
        Self(
            rules
                .iter()
                .enumerate()
                .filter_map(|(index, rule)| {
                    let re = compile_rule(rule).ok()?;
                    let name = format!("自訂規則 {}", index + 1);
                    Some((name, re, normalized_format(&rule.format)))
                })
                .collect(),
        )
    }

    pub fn find(&self, stem: &str) -> Option<NumberMatch> {
        for (rule, re, format) in &self.0 {
            let Some(cap) = re.captures(stem) else {
                continue;
            };
            let mut number = String::new();
            cap.expand(format, &mut number);
            let number = number.trim().to_uppercase();
            if !number.is_empty() {
                return Some(NumberMatch {
                    number,
                    rule: rule.clone(),
                });
            }
        }
        builtin_match(stem)
    }
}

/// Find the number in one filename stem
pub fn find_number(stem: &str, rules: &[NumberRule]) -> Option<NumberMatch> {
    NumberFinder::new(rules).find(stem)
}

pub fn extract_number(stem: &str, rules: &[NumberRule]) -> Option<String> {
    find_number(stem, rules).map(|m| m.number)
}

/// First problem in the list, worded for users; None when every rule is usable
pub fn first_rule_error(rules: &[NumberRule]) -> Option<String> {
    rules.iter().enumerate().find_map(|(index, rule)| {
        let error = compile_rule(rule).err()?;
        Some(format!("番號規則第 {} 條：{error}", index + 1))
    })
}

/// Settings test box: check each rule and try the list on a file name
pub fn test_rules(rules: &[NumberRule], file_name: &str) -> NumberRuleTest {
    let name = file_name.trim();
    // Only drop a real extension so `site.com@ABC-123` keeps its number
    let stem = match name.rsplit_once('.') {
        Some((stem, ext))
            if (2..=5).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            stem
        }
        _ => name,
    };
    let found = find_number(stem, rules);
    NumberRuleTest {
        errors: rules.iter().map(|r| compile_rule(r).err()).collect(),
        rule: found.as_ref().map(|m| m.rule.clone()),
        number: found.map(|m| m.number),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(pattern: &str, format: &str) -> NumberRule {
        NumberRule {
            pattern: pattern.into(),
            format: format.into(),
        }
    }

    #[test]
    fn builtin_rules_cover_common_names() {
        for (stem, expected) in [
            ("SSNI-644_hd", Some("SSNI-644")),
            ("ssni644", Some("SSNI-644")),
            ("ABC-123_cd1", Some("ABC-123")),
            ("ssis_001_uncensored", Some("SSIS-001")),
            ("中文字幕SSNI-644", Some("SSNI-644")),
            ("FC2-PPV-1234567", Some("FC2-PPV-1234567")),
            ("FC2PPV 1234567", Some("FC2-PPV-1234567")),
            ("fc2-1234567_1", Some("FC2-PPV-1234567")),
            ("heyzo_hd_2023_full", Some("HEYZO-2023")),
            ("259LUXU-1234", Some("259LUXU-1234")),
            ("[HD1080] SSNI-644", Some("SSNI-644")),
            ("hhd800.com@SSNI-644", Some("SSNI-644")),
            ("abc123.com@SSNI-644", Some("SSNI-644")),
            ("Holiday 2023", None),
            ("Summer-2023", None),
            ("May 12", None),
            ("Part 12", None),
            ("IMG_20230101", None),
            ("vacation_beach", None),
            // A resolution is not a number
            ("Road Trip 1080p", None),
            ("Family_trip_720p", None),
            ("Name 2019 BluRay 1080p", None),
            ("Movie WEB-DL 2160P x265", None),
            ("Concert 1080i", None),
            ("Trip 1080p SSNI-644", Some("SSNI-644")),
            ("SSNI-644 1080p", Some("SSNI-644")),
            ("SSNI-720", Some("SSNI-720")),
            ("SSNI-720_1080p", Some("SSNI-720")),
            ("SSNI-1080 Part 1", Some("SSNI-1080")),
        ] {
            assert_eq!(extract_number(stem, &[]).as_deref(), expected, "{stem}");
        }
    }

    #[test]
    fn number_from_an_already_renamed_file_is_stable() {
        for number in ["FC2-PPV-1234567", "HEYZO-2023", "259LUXU-1234", "SSNI-644"] {
            assert_eq!(extract_number(number, &[]).as_deref(), Some(number));
        }
    }

    #[test]
    fn user_rules_run_first_in_order_and_ignore_case() {
        let rules = [
            rule(r"(T28)[-_]?(\d{3})", "$1-$2"),
            rule(r"SSNI-(\d+)", "MINE_$1"),
            rule(r"SSNI-(\d+)", "LATER-$1"),
        ];
        let hit = find_number("t28_567", &rules).unwrap();
        assert_eq!((hit.number.as_str(), hit.rule.as_str()), ("T28-567", "自訂規則 1"));
        assert_eq!(extract_number("SSNI-644", &rules).unwrap(), "MINE_644");
        assert_eq!(extract_number("ABC-123", &rules).unwrap(), "ABC-123");
        // group reference directly followed by `_`
        let joined = [rule(r"(T28)(\d{3})", "$1_$2")];
        assert_eq!(extract_number("T28567", &joined).unwrap(), "T28_567");
        // empty format keeps the whole match
        assert_eq!(extract_number("xT28567", &[rule(r"T28\d+", "")]).unwrap(), "T28567");
    }

    #[test]
    fn broken_rules_are_reported_and_fall_back_to_builtin() {
        let rules = [rule("(", ""), rule(r"(\d+)", "$2"), rule(" ", "")];
        let result = test_rules(&rules, "SSNI-644.mp4");
        assert!(result.errors.iter().all(Option::is_some), "{:?}", result.errors);
        assert_eq!(result.number.as_deref(), Some("SSNI-644"));
        assert_eq!(result.rule.as_deref(), Some("內建：一般番號"));
        assert!(first_rule_error(&rules).unwrap().contains("第 1 條"));
        assert!(first_rule_error(&[rule(r"(\d+)", "$1")]).is_none());
    }

    #[test]
    fn test_box_only_drops_a_real_extension() {
        assert_eq!(test_rules(&[], "abc123.com@SSNI-644").number.unwrap(), "SSNI-644");
        assert_eq!(test_rules(&[], "").number, None);
    }
}
