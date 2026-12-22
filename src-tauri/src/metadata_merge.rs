//! ADR 0002 / Issue #77 metadata merge policy (fill-empty A1 B2 C1)
//!
//! Concepts only from Stash / peach — no AGPL code copied

use crate::database::{Metadata, Tag};
use crate::studio_fold::studio_compare_key;
use serde::{Deserialize, Serialize};

#[allow(non_upper_case_globals)]
pub const field_title: &str = "title";
#[allow(non_upper_case_globals)]
pub const field_studio: &str = "studio";
#[allow(non_upper_case_globals)]
pub const field_release_date: &str = "release_date";
#[allow(non_upper_case_globals)]
pub const field_summary: &str = "summary";
#[allow(non_upper_case_globals)]
pub const field_cover_image: &str = "cover_image";
#[allow(non_upper_case_globals)]
pub const field_tags: &str = "tags";
#[allow(non_upper_case_globals)]
pub const field_actors: &str = "actors";

#[allow(non_upper_case_globals)]
pub const origin_manual: &str = "manual";
#[allow(non_upper_case_globals)]
pub const origin_unlocked: &str = "unlocked";
#[allow(non_upper_case_globals)]
pub const origin_unknown: &str = "unknown";

#[allow(non_upper_case_globals)]
pub const merge_fields: &[&str] = &[
    field_title,
    field_studio,
    field_release_date,
    field_summary,
    field_cover_image,
    field_tags,
    field_actors,
];

#[allow(non_upper_case_globals)]
pub const tag_category: &str = "Tag";
#[allow(non_upper_case_globals)]
pub const actor_category: &str = "Actor";

#[allow(non_upper_case_globals)]
pub const default_action_keep: &str = "keep";
#[allow(non_upper_case_globals)]
pub const resolve_action_keep: &str = "keep";
#[allow(non_upper_case_globals)]
pub const resolve_action_adopt: &str = "adopt";

/// Provenance row used while planning a scrape merge
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldProvenance {
    pub file_id: i64,
    pub field: String,
    pub origin: String,
    pub locked: bool,
    pub updated_at: String,
}

/// One durable conflict awaiting human review
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeConflict {
    pub field: String,
    pub current_value: Option<String>,
    pub proposed_value: Option<String>,
    pub current_origin: Option<String>,
    pub proposed_source: String,
    pub default_action: String,
}

/// Scalar or collection fill that will be auto-applied
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeFill {
    pub field: String,
    pub new_value: String,
    pub old_value: Option<String>,
    pub new_origin: String,
    pub old_origin: Option<String>,
    pub new_locked: bool,
    pub old_locked: bool,
    /// Collection fills carry names separately for FileTags writes
    pub collection_names: Option<Vec<String>>,
}

/// Result of planning one scrape against current DB state
#[derive(Debug, Clone)]
pub struct MergePlan {
    pub fills: Vec<MergeFill>,
    pub conflicts: Vec<MergeConflict>,
    /// Merged scalar metadata ready to persist (sprite / source_type already set)
    pub metadata: Metadata,
}

/// Scraped candidate values for one merge plan
#[derive(Debug, Clone)]
pub struct ScrapeMergeInput {
    pub title: Option<String>,
    pub studio: Option<String>,
    pub release_date: Option<String>,
    pub summary: Option<String>,
    pub cover_image: Option<String>,
    pub tags: Vec<String>,
    pub actors: Vec<String>,
    pub proposed_source: String,
    pub source_type: String,
    pub existing_sprite: Option<String>,
}

/// True when Option string is NULL missing empty or whitespace-only
pub fn is_scalar_empty(value: &Option<String>) -> bool {
    value
        .as_ref()
        .map(|s| s.trim().is_empty())
        .unwrap_or(true)
}

/// Normalize a display string into a comparison key (NFC width fold case-fold)
/// Display / storage keep the original spelling
/// Shared with studio folder / filter folding (#128)
pub fn collection_compare_key(name: &str) -> String {
    studio_compare_key(name)
}

fn normalize_date_for_compare(raw: &str) -> String {
    let t = raw.trim();
    // Accept YYYY-MM-DD or YYYY/MM/DD → YYYY-MM-DD
    // Use str::get so full-width / multi-byte input never panics on a char boundary
    if t.len() >= 10 {
        let Some(y) = t.get(0..4) else {
            return t.to_string();
        };
        let sep1 = t.as_bytes().get(4).copied();
        let m = t.get(5..7);
        let sep2 = t.as_bytes().get(7).copied();
        let d = t.get(8..10);
        if y.chars().all(|c| c.is_ascii_digit())
            && matches!(sep1, Some(b'-') | Some(b'/'))
            && matches!(sep2, Some(b'-') | Some(b'/'))
            && m.map(|x| x.chars().all(|c| c.is_ascii_digit())).unwrap_or(false)
            && d.map(|x| x.chars().all(|c| c.is_ascii_digit())).unwrap_or(false)
        {
            return format!("{}-{}-{}", y, m.unwrap(), d.unwrap());
        }
    }
    t.to_string()
}

fn scalars_equal(field: &str, current: &str, proposed: &str) -> bool {
    if field == field_release_date {
        normalize_date_for_compare(current) == normalize_date_for_compare(proposed)
    } else {
        current.trim() == proposed.trim()
    }
}

fn names_from_tags(tags: &[Tag], category: &str) -> Vec<String> {
    tags.iter()
        .filter(|t| t.category.as_deref() == Some(category))
        .map(|t| t.name.clone())
        .filter(|n| !n.trim().is_empty())
        .collect()
}

fn collection_is_empty(names: &[String]) -> bool {
    names.iter().all(|n| n.trim().is_empty()) || names.is_empty()
}

fn collection_sets_equal(a: &[String], b: &[String]) -> bool {
    let mut ka: Vec<String> = a
        .iter()
        .filter(|n| !n.trim().is_empty())
        .map(|n| collection_compare_key(n))
        .collect();
    let mut kb: Vec<String> = b
        .iter()
        .filter(|n| !n.trim().is_empty())
        .map(|n| collection_compare_key(n))
        .collect();
    ka.sort();
    ka.dedup();
    kb.sort();
    kb.dedup();
    ka == kb
}

/// Trim empty skip then dedupe by compare key while preserving first-seen order
pub fn dedupe_preserve_order(names: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for n in names {
        let trimmed = n.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = collection_compare_key(trimmed);
        if seen.insert(key) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn provenance_for<'a>(
    map: &'a std::collections::HashMap<String, FieldProvenance>,
    field: &str,
) -> Option<&'a FieldProvenance> {
    map.get(field)
}

fn serialize_scalar(value: &Option<String>) -> Option<String> {
    value.clone()
}

fn serialize_collection(names: &[String]) -> String {
    serde_json::to_string(names).unwrap_or_else(|_| "[]".to_string())
}

fn plan_scalar_field(
    field: &str,
    current: &Option<String>,
    proposed: &Option<String>,
    provenance: Option<&FieldProvenance>,
    proposed_source: &str,
    fills: &mut Vec<MergeFill>,
    conflicts: &mut Vec<MergeConflict>,
) -> Option<String> {
    // Candidate empty → do not clear current
    if is_scalar_empty(proposed) {
        return current.clone();
    }
    let proposed_val = proposed.as_ref().unwrap().trim().to_string();
    let current_empty = is_scalar_empty(current);
    let locked = provenance.map(|p| p.locked).unwrap_or(false);

    if !current_empty {
        let current_val = current.as_ref().unwrap();
        if scalars_equal(field, current_val, &proposed_val) {
            return Some(current_val.clone());
        }
        // Non-empty vs different proposed: never auto-overwrite
        // Locked (B2) or unlocked both persist a keep-default conflict for review
        conflicts.push(MergeConflict {
            field: field.to_string(),
            current_value: Some(current_val.clone()),
            proposed_value: Some(proposed_val),
            current_origin: provenance.map(|p| p.origin.clone()),
            proposed_source: proposed_source.to_string(),
            default_action: default_action_keep.to_string(),
        });
        return Some(current_val.clone());
    }

    // Current empty proposed nonempty — fill even when locked (B2)
    let old_locked = locked;
    fills.push(MergeFill {
        field: field.to_string(),
        new_value: proposed_val.clone(),
        old_value: serialize_scalar(current),
        new_origin: proposed_source.to_string(),
        old_origin: provenance.map(|p| p.origin.clone()),
        new_locked: old_locked, // keep locked after fill
        old_locked,
        collection_names: None,
    });
    Some(proposed_val)
}

struct CollectionPlanArgs<'a> {
    field: &'a str,
    category: &'a str,
    existing_tags: &'a [Tag],
    proposed_names: &'a [String],
    provenance: Option<&'a FieldProvenance>,
    proposed_source: &'a str,
}

fn plan_collection_field(
    args: CollectionPlanArgs<'_>,
    fills: &mut Vec<MergeFill>,
    conflicts: &mut Vec<MergeConflict>,
) {
    let current_names = names_from_tags(args.existing_tags, args.category);
    let proposed = dedupe_preserve_order(args.proposed_names);
    if proposed.is_empty() {
        // Candidate empty → leave current alone
        return;
    }
    let current_empty = collection_is_empty(&current_names);
    let locked = args.provenance.map(|p| p.locked).unwrap_or(false);

    if !current_empty {
        // Tags may also hold source-folder tags: only new names are worth a review
        let nothing_new = args.field == field_tags && {
            let have: Vec<String> =
                current_names.iter().map(|n| collection_compare_key(n)).collect();
            proposed.iter().all(|n| have.contains(&collection_compare_key(n)))
        };
        if nothing_new || collection_sets_equal(&current_names, &proposed) {
            return;
        }
        // Locked or unlocked nonempty: never auto-overwrite; same keep-default pending
        conflicts.push(MergeConflict {
            field: args.field.to_string(),
            current_value: Some(serialize_collection(&current_names)),
            proposed_value: Some(serialize_collection(&proposed)),
            current_origin: args.provenance.map(|p| p.origin.clone()),
            proposed_source: args.proposed_source.to_string(),
            default_action: default_action_keep.to_string(),
        });
        return;
    }

    // Empty collection → fill whole set (B2 allows even when locked)
    fills.push(MergeFill {
        field: args.field.to_string(),
        new_value: serialize_collection(&proposed),
        old_value: Some(serialize_collection(&current_names)),
        new_origin: args.proposed_source.to_string(),
        old_origin: args.provenance.map(|p| p.origin.clone()),
        new_locked: locked,
        old_locked: locked,
        collection_names: Some(proposed),
    });
}

/// Build a merge plan for one scrape round
pub fn plan_scrape_merge(
    file_id: i64,
    existing: Option<&Metadata>,
    existing_tags: &[Tag],
    provenance: &std::collections::HashMap<String, FieldProvenance>,
    input: &ScrapeMergeInput,
) -> MergePlan {
    let empty = Metadata {
        file_id,
        title: None,
        studio: None,
        release_date: None,
        summary: None,
        cover_image: None,
        sprite_sheet_path: None,
        source_type: None,
    };
    let current = existing.unwrap_or(&empty);
    let mut fills = Vec::new();
    let mut conflicts = Vec::new();
    let proposed_source = input.proposed_source.as_str();

    let title = plan_scalar_field(
        field_title,
        &current.title,
        &input.title,
        provenance_for(provenance, field_title),
        proposed_source,
        &mut fills,
        &mut conflicts,
    );
    let studio = plan_scalar_field(
        field_studio,
        &current.studio,
        &input.studio,
        provenance_for(provenance, field_studio),
        proposed_source,
        &mut fills,
        &mut conflicts,
    );
    let release_date = plan_scalar_field(
        field_release_date,
        &current.release_date,
        &input.release_date,
        provenance_for(provenance, field_release_date),
        proposed_source,
        &mut fills,
        &mut conflicts,
    );
    let summary = plan_scalar_field(
        field_summary,
        &current.summary,
        &input.summary,
        provenance_for(provenance, field_summary),
        proposed_source,
        &mut fills,
        &mut conflicts,
    );
    let cover_image = plan_scalar_field(
        field_cover_image,
        &current.cover_image,
        &input.cover_image,
        provenance_for(provenance, field_cover_image),
        proposed_source,
        &mut fills,
        &mut conflicts,
    );

    plan_collection_field(
        CollectionPlanArgs {
            field: field_tags,
            category: tag_category,
            existing_tags,
            proposed_names: &input.tags,
            provenance: provenance_for(provenance, field_tags),
            proposed_source,
        },
        &mut fills,
        &mut conflicts,
    );
    plan_collection_field(
        CollectionPlanArgs {
            field: field_actors,
            category: actor_category,
            existing_tags,
            proposed_names: &input.actors,
            provenance: provenance_for(provenance, field_actors),
            proposed_source,
        },
        &mut fills,
        &mut conflicts,
    );

    // Sprite is local-only: never clear via scrape; keep existing or leave None
    let sprite_sheet_path = if is_scalar_empty(&input.existing_sprite) {
        current.sprite_sheet_path.clone()
    } else {
        input.existing_sprite.clone()
    };

    MergePlan {
        fills,
        conflicts,
        metadata: Metadata {
            file_id,
            title,
            studio,
            release_date,
            summary,
            cover_image,
            sprite_sheet_path,
            // Always write round summary so is_already_scraped stays true
            source_type: Some(input.source_type.clone()),
        },
    }
}

/// Map scrape source_key / source_type into a provenance origin string
pub fn origin_from_scrape_source(source_key: Option<&str>, source_type: &str) -> String {
    if let Some(key) = source_key.map(str::trim).filter(|s| !s.is_empty()) {
        return key.to_string();
    }
    // source_type looks like scraped_avdc / scraped_stashdb
    source_type
        .strip_prefix("scraped_")
        .unwrap_or(source_type)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prov(field: &str, origin: &str, locked: bool) -> FieldProvenance {
        FieldProvenance {
            file_id: 1,
            field: field.to_string(),
            origin: origin.to_string(),
            locked,
            updated_at: "t".to_string(),
        }
    }

    #[test]
    fn fill_empty_never_overwrites_value() {
        let existing = Metadata {
            file_id: 1,
            title: Some("Keep".into()),
            studio: None,
            release_date: Some("  ".into()),
            summary: None,
            cover_image: Some("old.jpg".into()),
            sprite_sheet_path: None,
            source_type: Some("manual".into()),
        };
        let input = ScrapeMergeInput {
            title: Some("Overwrite?".into()),
            studio: Some("NewStudio".into()),
            release_date: Some("2024-01-01".into()),
            summary: Some("Plot".into()),
            cover_image: Some("new.jpg".into()),
            tags: vec![],
            actors: vec![],
            proposed_source: "avdc".into(),
            source_type: "scraped_avdc".into(),
            existing_sprite: None,
        };
        let plan = plan_scrape_merge(
            1,
            Some(&existing),
            &[],
            &std::collections::HashMap::new(),
            &input,
        );
        assert_eq!(plan.metadata.title.as_deref(), Some("Keep"));
        assert_eq!(plan.metadata.studio.as_deref(), Some("NewStudio"));
        assert_eq!(plan.metadata.release_date.as_deref(), Some("2024-01-01"));
        assert_eq!(plan.metadata.cover_image.as_deref(), Some("old.jpg"));
        assert!(plan.conflicts.iter().any(|c| c.field == field_title));
        assert!(plan.conflicts.iter().any(|c| c.field == field_cover_image));
        assert!(plan
            .fills
            .iter()
            .any(|f| f.field == field_studio && f.new_value == "NewStudio"));
    }

    #[test]
    fn locked_empty_can_fill_locked_nonempty_cannot() {
        let mut map = std::collections::HashMap::new();
        map.insert(
            field_title.to_string(),
            prov(field_title, origin_manual, true),
        );
        map.insert(
            field_studio.to_string(),
            prov(field_studio, origin_manual, true),
        );

        let existing = Metadata {
            file_id: 1,
            title: Some("LockedTitle".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        };
        let input = ScrapeMergeInput {
            title: Some("ScrapedTitle".into()),
            studio: Some("ScrapedStudio".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            tags: vec![],
            actors: vec![],
            proposed_source: "stashdb".into(),
            source_type: "scraped_stashdb".into(),
            existing_sprite: None,
        };
        let plan = plan_scrape_merge(1, Some(&existing), &[], &map, &input);
        assert_eq!(plan.metadata.title.as_deref(), Some("LockedTitle"));
        assert!(!plan.fills.iter().any(|f| f.field == field_title));
        let studio_fill = plan
            .fills
            .iter()
            .find(|f| f.field == field_studio)
            .expect("studio fill");
        assert_eq!(studio_fill.new_value, "ScrapedStudio");
        assert!(studio_fill.new_locked, "B2 keeps locked after fill");
        assert_eq!(studio_fill.new_origin, "stashdb");
    }

    #[test]
    fn collection_compare_key_folds_width_and_case() {
        assert_eq!(
            collection_compare_key("ＡＢＣ"),
            collection_compare_key("abc")
        );
        assert_eq!(
            collection_compare_key("  Foo "),
            collection_compare_key("foo")
        );
    }

    #[test]
    fn empty_candidate_does_not_clear() {
        let existing = Metadata {
            file_id: 1,
            title: Some("Keep".into()),
            studio: Some("S".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        };
        let input = ScrapeMergeInput {
            title: None,
            studio: Some("  ".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            tags: vec![],
            actors: vec![],
            proposed_source: "avdc".into(),
            source_type: "scraped_avdc".into(),
            existing_sprite: None,
        };
        let plan = plan_scrape_merge(
            1,
            Some(&existing),
            &[],
            &std::collections::HashMap::new(),
            &input,
        );
        assert_eq!(plan.metadata.title.as_deref(), Some("Keep"));
        assert_eq!(plan.metadata.studio.as_deref(), Some("S"));
        assert!(plan.fills.is_empty());
        assert!(plan.conflicts.is_empty());
    }

    #[test]
    fn origin_from_source_key_and_type() {
        assert_eq!(
            origin_from_scrape_source(Some("stashdb"), "scraped_avdc"),
            "stashdb"
        );
        assert_eq!(
            origin_from_scrape_source(None, "scraped_avdc"),
            "avdc"
        );
    }

    #[test]
    fn normalize_date_fullwidth_digits_does_not_panic() {
        // Full-width year digits are multi-byte; byte slicing used to panic
        let fullwidth = "２０２４-01-01";
        let got = normalize_date_for_compare(fullwidth);
        assert_eq!(got, fullwidth.trim());
        // Valid ASCII still normalizes
        assert_eq!(normalize_date_for_compare("2024/01/02"), "2024-01-02");
        // Mixed multi-byte prefix must not panic
        let emoji_prefix = "😀2024-01-01";
        let _ = normalize_date_for_compare(emoji_prefix);
    }

    #[test]
    fn locked_and_unlocked_nonempty_both_emit_keep_conflict() {
        let mut map = std::collections::HashMap::new();
        map.insert(
            field_title.to_string(),
            prov(field_title, origin_manual, true),
        );
        let existing = Metadata {
            file_id: 1,
            title: Some("Keep".into()),
            studio: Some("Studio".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        };
        let input = ScrapeMergeInput {
            title: Some("Other".into()),
            studio: Some("OtherStudio".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            tags: vec![],
            actors: vec![],
            proposed_source: "avdc".into(),
            source_type: "scraped_avdc".into(),
            existing_sprite: None,
        };
        let plan = plan_scrape_merge(1, Some(&existing), &[], &map, &input);
        assert!(plan.conflicts.iter().any(|c| c.field == field_title));
        assert!(plan.conflicts.iter().any(|c| c.field == field_studio));
        assert!(plan.fills.is_empty());
    }
}
