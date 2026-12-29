//! Folder tree built from indexed `Files.path` rows and scan roots (#100)
//!
//! Only DB-backed paths appear here — no filesystem walk. A path that matches no scan
//! root as written is looked up on disk, so do not hold the database lock meanwhile

use serde::{Deserialize, Serialize};
use std::cell::OnceCell;
use std::collections::BTreeMap;

#[allow(non_upper_case_globals)]
const other_root_name: &str = "其他";

/// One folder node for the browse tree (#100)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FolderTreeNode {
    /// Normalized folder path empty string for synthetic catch-all
    pub path: String,
    pub name: String,
    /// Videos whose parent directory equals this node
    pub direct_count: u64,
    /// Videos under this folder including nested children
    pub total_count: u64,
    pub children: Vec<FolderTreeNode>,
    /// True for the catch-all root holding paths outside scan roots
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub synthetic: bool,
}

#[derive(Debug, Default)]
struct MutNode {
    path: String,
    name: String,
    direct_count: u64,
    total_count: u64,
    children: BTreeMap<String, MutNode>,
    synthetic: bool,
}

impl MutNode {
    fn into_node(self) -> FolderTreeNode {
        let children = self
            .children
            .into_values()
            .map(MutNode::into_node)
            .collect();
        FolderTreeNode {
            path: self.path,
            name: self.name,
            direct_count: self.direct_count,
            total_count: self.total_count,
            children,
            synthetic: self.synthetic,
        }
    }
}

/// Detect path separator preferring the style already present in the string
pub fn detect_path_sep(path: &str) -> char {
    let has_backslash = path.contains('\\');
    let has_slash = path.contains('/');
    if has_backslash && !has_slash {
        return '\\';
    }
    if has_slash && !has_backslash {
        return '/';
    }
    if has_backslash && has_slash {
        // Windows drive or UNC almost always wants backslash
        let bytes = path.as_bytes();
        if bytes.len() >= 2 && bytes[1] == b':' {
            return '\\';
        }
        if bytes.len() >= 2 && bytes[0] == b'\\' && bytes[1] == b'\\' {
            return '\\';
        }
        return '\\';
    }
    if cfg!(windows) {
        '\\'
    } else {
        '/'
    }
}

fn unify_seps(path: &str) -> String {
    path.replace('\\', "/")
}

/// Strip trailing separators except filesystem / drive roots
pub fn strip_trailing_seps(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let unified = unify_seps(path);
    if unified == "/" {
        return path.chars().next().unwrap_or('/').to_string();
    }
    // Windows drive root like C:/ or C:
    let bytes = unified.as_bytes();
    if bytes.len() == 2 && bytes[1] == b':' {
        let sep = detect_path_sep(path);
        return format!("{}{}", &unified[..2], sep);
    }
    if bytes.len() == 3 && bytes[1] == b':' && bytes[2] == b'/' {
        let sep = detect_path_sep(path);
        return format!("{}{}", &unified[..2], sep);
    }
    let trimmed = unified.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/".to_string();
    }
    // Preserve original separator style when re-joining is not needed
    if detect_path_sep(path) == '\\' {
        trimmed.replace('/', "\\")
    } else {
        trimmed.to_string()
    }
}

/// Parent directory of a file or folder path or None at filesystem root
pub fn path_parent(path: &str) -> Option<String> {
    let path = strip_trailing_seps(path);
    if path.is_empty() || path == "/" {
        return None;
    }
    let sep = detect_path_sep(&path);
    let unified = unify_seps(&path);
    // Drive root C: or C:/
    let bytes = unified.as_bytes();
    if bytes.len() == 2 && bytes[1] == b':' {
        return None;
    }
    if bytes.len() == 3 && bytes[1] == b':' && bytes[2] == b'/' {
        return None;
    }
    // UNC share root //server/share
    if let Some(rest) = unified.strip_prefix("//") {
        let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
        if parts.len() <= 2 {
            return None;
        }
    }
    let (parent_unified, _) = unified.rsplit_once('/')?;
    if parent_unified.is_empty() {
        return Some("/".to_string());
    }
    // Keep Windows drive root with trailing sep C:\
    if parent_unified.len() == 2 && parent_unified.as_bytes()[1] == b':' {
        return Some(format!("{parent_unified}{sep}"));
    }
    if sep == '\\' {
        Some(parent_unified.replace('/', "\\"))
    } else {
        Some(parent_unified.to_string())
    }
}

/// Final path component (folder or file name)
pub fn path_file_name(path: &str) -> String {
    let path = strip_trailing_seps(path);
    if path.is_empty() || path == "/" {
        return path;
    }
    let unified = unify_seps(&path);
    if let Some((_, name)) = unified.rsplit_once('/') {
        if name.is_empty() {
            path
        } else {
            name.to_string()
        }
    } else {
        path
    }
}

/// True when `path` equals `root` or is a descendant with separator boundary
/// Separators are unified so Windows and Unix spellings compare consistently
pub fn path_is_under_prefix(path: &str, root: &str) -> bool {
    let path = strip_trailing_seps(path);
    let root = strip_trailing_seps(root);
    if path.is_empty() || root.is_empty() {
        return false;
    }
    let path_u = unify_seps(&path);
    let root_u = unify_seps(&root);
    let (path_cmp, root_cmp) = if looks_windows(&path_u) || looks_windows(&root_u) {
        (
            path_u.to_ascii_lowercase(),
            root_u.to_ascii_lowercase(),
        )
    } else {
        (path_u, root_u)
    };
    if path_cmp == root_cmp {
        return true;
    }
    // Drive root C: must match C:/...; other roots gain a trailing /
    let prefix = if root_cmp.ends_with('/') {
        root_cmp
    } else {
        format!("{root_cmp}/")
    };
    path_cmp.starts_with(&prefix)
}

fn looks_windows(path: &str) -> bool {
    let bytes = path.as_bytes();
    (bytes.len() >= 2 && bytes[1] == b':') || path.starts_with("//")
}

fn join_under(root: &str, segments: &[&str]) -> String {
    if segments.is_empty() {
        return strip_trailing_seps(root);
    }
    let sep = detect_path_sep(root);
    let root = strip_trailing_seps(root);
    let mut out = root;
    for seg in segments {
        if out.ends_with(sep) {
            out.push_str(seg);
        } else {
            out.push(sep);
            out.push_str(seg);
        }
    }
    out
}

/// Relative folder segments from `root` to the parent of `file_path`
/// Empty vec means the file sits directly under root
fn relative_folder_segments(file_path: &str, root: &str) -> Option<Vec<String>> {
    if !path_is_under_prefix(file_path, root) {
        return None;
    }
    let parent = path_parent(file_path)?;
    let parent_u = unify_seps(&strip_trailing_seps(&parent));
    let root_u = unify_seps(&strip_trailing_seps(root));
    let case_fold = looks_windows(&parent_u) || looks_windows(&root_u);
    let parent_cmp = if case_fold {
        parent_u.to_ascii_lowercase()
    } else {
        parent_u.clone()
    };
    let root_cmp = if case_fold {
        root_u.to_ascii_lowercase()
    } else {
        root_u.clone()
    };
    if parent_cmp == root_cmp {
        return Some(Vec::new());
    }
    let prefix = if root_cmp.ends_with('/') {
        root_cmp.clone()
    } else {
        format!("{root_cmp}/")
    };
    if !parent_cmp.starts_with(&prefix) {
        return None;
    }
    let raw = &parent_u[prefix.len()..];
    if raw.is_empty() {
        return Some(Vec::new());
    }
    Some(
        raw.split('/')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect(),
    )
}

fn ensure_child<'a>(node: &'a mut MutNode, name: &str, child_path: String) -> &'a mut MutNode {
    node.children.entry(name.to_string()).or_insert_with(|| MutNode {
        path: child_path,
        name: name.to_string(),
        direct_count: 0,
        total_count: 0,
        children: BTreeMap::new(),
        synthetic: false,
    })
}

fn bump_file(root_node: &mut MutNode, segments: &[String], root_path: &str) {
    root_node.total_count += 1;
    if segments.is_empty() {
        root_node.direct_count += 1;
        return;
    }
    let mut current = root_node;
    let mut accumulated: Vec<&str> = Vec::new();
    for (idx, seg) in segments.iter().enumerate() {
        accumulated.push(seg.as_str());
        let child_path = join_under(root_path, &accumulated);
        current = ensure_child(current, seg, child_path);
        current.total_count += 1;
        if idx + 1 == segments.len() {
            current.direct_count += 1;
        }
    }
}

/// Normalize like Files.path storage without canonicalize
fn normalize_db_only(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    strip_trailing_seps(&crate::path_template::normalize_db_path(trimmed))
}

/// Canonicalize when on-disk then normalize for cross-form compares
fn normalize_input_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let path = std::path::Path::new(trimmed);
    crate::file_open::asking_disk();
    let source = if path.exists() {
        path.canonicalize()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| trimmed.to_string())
    } else {
        trimmed.to_string()
    };
    strip_trailing_seps(&crate::path_template::normalize_db_path(&source))
}

fn walk_up_parents(path: &str, levels: usize) -> Option<String> {
    let mut cur = path.to_string();
    for _ in 0..levels {
        cur = path_parent(&cur)?;
    }
    Some(cur)
}

/// A scan root with the form the disk gives it, found once per tree
struct ScanRoot {
    text: String,
    on_disk: OnceCell<String>,
}

fn dedupe_preserve_longest_first(roots: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for root in roots {
        if root.is_empty() {
            continue;
        }
        if out.iter().any(|existing| {
            strip_trailing_seps(existing) == strip_trailing_seps(&root)
        }) {
            continue;
        }
        out.push(root);
    }
    // Longest first so nested scan roots win when matching
    out.sort_by(|a, b| {
        let ua = unify_seps(a);
        let ub = unify_seps(b);
        ub.len().cmp(&ua.len()).then_with(|| ua.cmp(&ub))
    });
    out
}

/// Match file to the longest scan root, returning the root path in the file's spelling
/// + folder segments so node.path aligns with query_library pathPrefix against Files.path
fn find_best_root_match(
    file_path: &str,
    roots: &[ScanRoot],
) -> Option<(String, Vec<String>)> {
    let parent = path_parent(file_path)?;
    let by_text = roots
        .iter()
        .find(|root| path_is_under_prefix(file_path, &root.text));
    if let Some(root) = by_text {
        let segs = relative_folder_segments(file_path, &root.text)?;
        return Some((root.text.clone(), segs));
    }
    // Windows short/long or \\?\ scan-root vs Files.path spelling. Asks the disk, so
    // only for a file no root matches as written
    if roots.is_empty() {
        return None;
    }
    let file_res = normalize_input_path(file_path);
    let segs = roots.iter().find_map(|root| {
        let root_res = root.on_disk.get_or_init(|| normalize_input_path(&root.text));
        relative_folder_segments(&file_res, root_res)
    })?;
    Some((walk_up_parents(&parent, segs.len())?, segs))
}

/// Segments under synthetic other: full absolute folder chain excluding filename
fn orphan_folder_segments(file_path: &str) -> Option<Vec<String>> {
    let parent = path_parent(file_path)?;
    let unified = unify_seps(&parent);
    let parts: Vec<String> = if looks_windows(&unified) {
        // Keep drive as first segment e.g. C:
        let bytes = unified.as_bytes();
        if bytes.len() >= 2 && bytes[1] == b':' {
            let mut segs = vec![unified[..2].to_string()];
            for part in unified[2..].split('/').filter(|s| !s.is_empty()) {
                segs.push(part.to_string());
            }
            segs
        } else if unified.starts_with("//") {
            unified
                .split('/')
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .collect()
        } else {
            unified
                .split('/')
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .collect()
        }
    } else {
        // Unix: keep leading empty -> represent as segments without leading slash in names
        // but rebuild paths with /
        unified
            .split('/')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect()
    };
    if parts.is_empty() {
        None
    } else {
        Some(parts)
    }
}

fn orphan_join(segments: &[&str], style_sep: char) -> String {
    if segments.is_empty() {
        return String::new();
    }
    if style_sep == '/' {
        format!("/{}", segments.join("/"))
    } else if segments[0].len() == 2 && segments[0].as_bytes()[1] == b':' {
        // C:\foo\bar
        let mut out = segments[0].to_string();
        for seg in &segments[1..] {
            out.push(style_sep);
            out.push_str(seg);
        }
        out
    } else {
        // UNC-ish
        let mut out = String::from("\\\\");
        out.push_str(&segments.join("\\"));
        out
    }
}

fn bump_orphan(other: &mut MutNode, segments: &[String], style_sep: char) {
    other.total_count += 1;
    if segments.is_empty() {
        other.direct_count += 1;
        return;
    }
    let mut current = other;
    let mut accumulated: Vec<&str> = Vec::new();
    for (idx, seg) in segments.iter().enumerate() {
        accumulated.push(seg.as_str());
        let child_path = orphan_join(&accumulated, style_sep);
        current = ensure_child(current, seg, child_path);
        current.total_count += 1;
        if idx + 1 == segments.len() {
            current.direct_count += 1;
        }
    }
}

/// Build folder forest from indexed file paths and configured scan roots (#100)
pub fn build_folder_tree(file_paths: &[String], scan_roots: &[String]) -> Vec<FolderTreeNode> {
    let roots: Vec<ScanRoot> =
        dedupe_preserve_longest_first(scan_roots.iter().map(|s| normalize_db_only(s)).collect())
            .into_iter()
            .map(|text| ScanRoot {
                text,
                on_disk: OnceCell::new(),
            })
            .collect();

    let mut root_nodes: BTreeMap<String, MutNode> = BTreeMap::new();
    let mut other: Option<MutNode> = None;

    for raw in file_paths {
        // Keep Files.path spelling so node.path works as query_library pathPrefix
        let file_path = normalize_db_only(raw);
        if file_path.is_empty() {
            continue;
        }
        if path_parent(&file_path).is_none() {
            // File at filesystem root — rare skip counting under a folder
            continue;
        }

        if let Some((root_path, segments)) = find_best_root_match(&file_path, &roots) {
            let key = unify_seps(&root_path).to_ascii_lowercase();
            let node = root_nodes.entry(key).or_insert_with(|| MutNode {
                path: root_path.clone(),
                name: path_file_name(&root_path),
                direct_count: 0,
                total_count: 0,
                children: BTreeMap::new(),
                synthetic: false,
            });
            bump_file(node, &segments, &root_path);
            continue;
        }

        // Outside scan roots — or no scan roots configured
        let style_sep = detect_path_sep(&file_path);
        if let Some(segments) = orphan_folder_segments(&file_path) {
            let bucket = other.get_or_insert_with(|| MutNode {
                path: String::new(),
                name: other_root_name.to_string(),
                direct_count: 0,
                total_count: 0,
                children: BTreeMap::new(),
                synthetic: true,
            });
            bump_orphan(bucket, &segments, style_sep);
        }
    }

    let mut result: Vec<FolderTreeNode> = root_nodes
        .into_values()
        .filter(|n| n.total_count > 0)
        .map(MutNode::into_node)
        .collect();

    // Stable order by path
    result.sort_by(|a, b| a.path.cmp(&b.path));

    if let Some(other_node) = other {
        if other_node.total_count > 0 {
            result.push(other_node.into_node());
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_library_yields_empty_tree() {
        let tree = build_folder_tree(&[], &["/videos".into()]);
        assert!(tree.is_empty());
        let tree2 = build_folder_tree(&[], &[]);
        assert!(tree2.is_empty());
    }

    #[cfg(not(windows))]
    #[test]
    fn nested_unix_scan_root_counts() {
        let files = vec![
            "/videos/a.mp4".into(),
            "/videos/movies/x.mp4".into(),
            "/videos/movies/action/y.mp4".into(),
            "/videos/movies/action/z.mp4".into(),
        ];
        let tree = build_folder_tree(&files, &["/videos".into()]);
        assert_eq!(tree.len(), 1);
        let root = &tree[0];
        assert_eq!(root.path, "/videos");
        assert_eq!(root.name, "videos");
        assert_eq!(root.direct_count, 1);
        assert_eq!(root.total_count, 4);
        assert_eq!(root.children.len(), 1);
        let movies = &root.children[0];
        assert_eq!(movies.path, "/videos/movies");
        assert_eq!(movies.direct_count, 1);
        assert_eq!(movies.total_count, 3);
        let action = &movies.children[0];
        assert_eq!(action.path, "/videos/movies/action");
        assert_eq!(action.direct_count, 2);
        assert_eq!(action.total_count, 2);
    }

    #[cfg(windows)]
    #[test]
    fn nested_windows_scan_root_counts() {
        let files = vec![
            r"C:\videos\a.mp4".into(),
            r"C:\videos\movies\x.mp4".into(),
            r"C:\videos\movies\action\y.mp4".into(),
            r"C:\videos\movies\action\z.mp4".into(),
        ];
        let tree = build_folder_tree(&files, &[r"C:\videos".into()]);
        assert_eq!(tree.len(), 1);
        let root = &tree[0];
        assert_eq!(root.path, r"C:\videos");
        assert_eq!(root.name, "videos");
        assert_eq!(root.direct_count, 1);
        assert_eq!(root.total_count, 4);
        assert_eq!(root.children.len(), 1);
        let movies = &root.children[0];
        assert_eq!(movies.path, r"C:\videos\movies");
        assert_eq!(movies.direct_count, 1);
        assert_eq!(movies.total_count, 3);
        let action = &movies.children[0];
        assert_eq!(action.path, r"C:\videos\movies\action");
        assert_eq!(action.direct_count, 2);
        assert_eq!(action.total_count, 2);
    }

    #[test]
    fn windows_paths_build_tree_with_backslash() {
        let files = vec![
            r"C:\lib\a.mp4".into(),
            r"C:\lib\movies\x.mp4".into(),
            r"C:\lib\movies\ab\y.mp4".into(),
        ];
        let tree = build_folder_tree(&files, &[r"C:\lib".into()]);
        assert_eq!(tree.len(), 1);
        let root = &tree[0];
        assert_eq!(root.direct_count, 1);
        assert_eq!(root.total_count, 3);
        let movies = root
            .children
            .iter()
            .find(|c| c.name == "movies")
            .expect("movies");
        assert_eq!(movies.direct_count, 1);
        assert_eq!(movies.total_count, 2);
        let ab = movies
            .children
            .iter()
            .find(|c| c.name == "ab")
            .expect("ab");
        assert_eq!(ab.path, r"C:\lib\movies\ab");
        assert_eq!(ab.direct_count, 1);
        assert_eq!(ab.total_count, 1);
    }

    #[test]
    fn prefix_boundary_does_not_merge_sibling_folders() {
        // /movies/a must not swallow /movies/ab
        assert!(path_is_under_prefix("/movies/a/clip.mp4", "/movies/a"));
        assert!(!path_is_under_prefix("/movies/ab/clip.mp4", "/movies/a"));
        assert!(path_is_under_prefix(r"C:\movies\a\clip.mp4", r"C:\movies\a"));
        assert!(!path_is_under_prefix(r"C:\movies\ab\clip.mp4", r"C:\movies\a"));

        // Use Windows-style absolute paths so normalize_db_path stays stable on both OSes
        let files = vec![
            r"C:\movies\a\one.mp4".into(),
            r"C:\movies\ab\two.mp4".into(),
        ];
        let tree = build_folder_tree(&files, &[r"C:\movies".into()]);
        let root = &tree[0];
        assert_eq!(root.children.len(), 2);
        let a = root.children.iter().find(|c| c.name == "a").unwrap();
        let ab = root.children.iter().find(|c| c.name == "ab").unwrap();
        assert_eq!(a.total_count, 1);
        assert_eq!(ab.total_count, 1);
    }

    #[cfg(not(windows))]
    #[test]
    fn orphans_land_under_synthetic_other() {
        let files = vec![
            "/videos/in-root.mp4".into(),
            "/tmp/orphan/a.mp4".into(),
            "/tmp/orphan/sub/b.mp4".into(),
        ];
        let tree = build_folder_tree(&files, &["/videos".into()]);
        assert_eq!(tree.len(), 2);
        let videos = tree.iter().find(|n| n.path == "/videos").unwrap();
        assert_eq!(videos.total_count, 1);
        let other = tree.iter().find(|n| n.synthetic).unwrap();
        assert_eq!(other.name, "其他");
        assert_eq!(other.path, "");
        assert_eq!(other.total_count, 2);
        assert!(!other.children.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn orphans_land_under_synthetic_other_windows() {
        let files = vec![
            r"C:\videos\in-root.mp4".into(),
            r"D:\orphan\a.mp4".into(),
            r"D:\orphan\sub\b.mp4".into(),
        ];
        let tree = build_folder_tree(&files, &[r"C:\videos".into()]);
        assert_eq!(tree.len(), 2);
        let videos = tree.iter().find(|n| n.path == r"C:\videos").unwrap();
        assert_eq!(videos.total_count, 1);
        let other = tree.iter().find(|n| n.synthetic).unwrap();
        assert_eq!(other.name, "其他");
        assert_eq!(other.path, "");
        assert_eq!(other.total_count, 2);
        assert!(!other.children.is_empty());
    }

    #[test]
    fn no_scan_roots_puts_everything_under_other() {
        let files = vec![
            r"C:\data\x.mp4".into(),
            r"C:\data\y\z.mp4".into(),
        ];
        let tree = build_folder_tree(&files, &[]);
        assert_eq!(tree.len(), 1);
        assert!(tree[0].synthetic);
        assert_eq!(tree[0].total_count, 2);
    }

    #[cfg(not(windows))]
    #[test]
    fn longest_scan_root_wins_for_nested_roots() {
        let files = vec![
            "/lib/movies/a.mp4".into(),
            "/lib/clips/b.mp4".into(),
        ];
        let tree = build_folder_tree(
            &files,
            &["/lib".into(), "/lib/movies".into()],
        );
        let movies_root = tree.iter().find(|n| n.path == "/lib/movies").unwrap();
        assert_eq!(movies_root.total_count, 1);
        assert_eq!(movies_root.direct_count, 1);
        let lib_root = tree.iter().find(|n| n.path == "/lib").unwrap();
        assert_eq!(lib_root.total_count, 1);
        assert_eq!(lib_root.children[0].name, "clips");
    }

    #[cfg(windows)]
    #[test]
    fn longest_scan_root_wins_for_nested_roots_windows() {
        let files = vec![
            r"C:\lib\movies\a.mp4".into(),
            r"C:\lib\clips\b.mp4".into(),
        ];
        let tree = build_folder_tree(
            &files,
            &[r"C:\lib".into(), r"C:\lib\movies".into()],
        );
        let movies_root = tree
            .iter()
            .find(|n| n.path == r"C:\lib\movies")
            .unwrap();
        assert_eq!(movies_root.total_count, 1);
        assert_eq!(movies_root.direct_count, 1);
        let lib_root = tree.iter().find(|n| n.path == r"C:\lib").unwrap();
        assert_eq!(lib_root.total_count, 1);
        assert_eq!(lib_root.children[0].name, "clips");
    }

    #[test]
    fn path_parent_and_name_handle_both_seps() {
        assert_eq!(path_parent("/a/b/c.mp4").as_deref(), Some("/a/b"));
        assert_eq!(path_file_name("/a/b/c.mp4"), "c.mp4");
        assert_eq!(path_parent(r"C:\a\b\c.mp4").as_deref(), Some(r"C:\a\b"));
        assert_eq!(path_file_name(r"C:\a\b"), "b");
        assert_eq!(path_parent("/").as_deref(), None);
        assert_eq!(path_parent(r"C:\").as_deref(), None);
    }

    /// With several scan roots every video used to be looked up on disk, once per root
    #[test]
    fn only_a_path_no_root_matches_is_looked_up_on_disk() {
        let sep = std::path::MAIN_SEPARATOR;
        let base = crate::test_dir().canonicalize().expect("canonical").join("tree");
        let base = normalize_db_only(&base.to_string_lossy());
        let roots: Vec<String> = ["a", "longer", "longest-of-all"]
            .iter()
            .map(|name| format!("{base}{sep}{name}"))
            .collect();
        let mut files: Vec<String> = (0..20)
            .map(|n| format!("{base}{sep}a{sep}sub{sep}{n}.mp4"))
            .collect();
        let looked_up = |files: &[String]| {
            let asked = std::rc::Rc::new(std::cell::Cell::new(0));
            let count = std::rc::Rc::clone(&asked);
            let tree = crate::file_open::disk_hook::during(
                move || count.set(count.get() + 1),
                || build_folder_tree(files, &roots),
            );
            (asked.get(), tree)
        };
        let (asked, tree) = looked_up(&files);
        assert_eq!(asked, 0);
        assert_eq!((tree.len(), tree[0].total_count), (1, 20));

        // Two strangers: one look each, and one per root for the whole tree
        files.push(format!("{base}{sep}elsewhere{sep}x.mp4"));
        files.push(format!("{base}{sep}elsewhere{sep}y.mp4"));
        let (asked, tree) = looked_up(&files);
        assert_eq!(asked, 5);
        assert_eq!(tree.iter().find(|n| n.synthetic).expect("other").total_count, 2);
    }

    #[cfg(unix)]
    #[test]
    fn a_root_reached_through_a_link_still_matches() {
        let dir = crate::test_dir().canonicalize().expect("canonical").join("linked");
        std::fs::create_dir_all(dir.join("real/sub")).expect("mkdir");
        std::fs::write(dir.join("real/sub/a.mp4"), b"x").expect("write");
        let link = dir.join("link");
        std::os::unix::fs::symlink(dir.join("real"), &link).expect("link");
        let file = dir.join("real/sub/a.mp4").to_string_lossy().into_owned();
        let tree = build_folder_tree(&[file], &[link.to_string_lossy().into_owned()]);
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].path, dir.join("real").to_string_lossy());
        assert_eq!(tree[0].children[0].name, "sub");
    }
}
