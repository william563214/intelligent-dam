//! Cache-disk free-space gate before cover / sprite / VTT generation (#75)

use std::path::Path;

#[allow(non_upper_case_globals)]
pub const bytes_per_mib: u64 = 1024 * 1024;

/// Category written to ErrorLog when generation is skipped for free space
#[allow(non_upper_case_globals)]
pub const disk_space_error_category: &str = "disk";

/// Human-readable skip reason for ErrorLog / UI
pub fn format_insufficient_disk_message(
    path: &Path,
    available_mb: u64,
    required_mb: u64,
) -> String {
    format!(
        "磁碟剩餘空間不足，已跳過縮圖／sprite 產生（路徑: {}，剩餘約 {} MB，需要至少 {} MB）",
        path.display(),
        available_mb,
        required_mb
    )
}

/// Walk up from `path` to the nearest existing ancestor (inclusive)
pub fn nearest_existing_ancestor(path: &Path) -> std::path::PathBuf {
    let mut current = path.to_path_buf();
    loop {
        if current.exists() {
            return current;
        }
        match current.parent() {
            Some(parent) if parent != current => current = parent.to_path_buf(),
            _ => return path.to_path_buf(),
        }
    }
}

/// Probe free space for the filesystem containing `path` (cross-platform via fs2)
pub fn available_disk_bytes(path: &Path) -> std::io::Result<u64> {
    // Prefer the nearest existing ancestor so missing cache subdirs still resolve
    let probe = nearest_existing_ancestor(path);
    fs2::available_space(&probe)
}

/// Result of comparing free space against `min_free_disk_mb`
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskSpaceCheck {
    /// Threshold is 0 so the gate is disabled
    Disabled,
    /// Enough free space (or probe returned enough)
    Ok { available_bytes: u64 },
    /// Below the configured threshold
    Insufficient {
        available_bytes: u64,
        required_bytes: u64,
    },
}

/// Pure check used by production and tests (inject available bytes)
pub fn evaluate_min_free_disk(min_free_disk_mb: u64, available_bytes: u64) -> DiskSpaceCheck {
    if min_free_disk_mb == 0 {
        return DiskSpaceCheck::Disabled;
    }
    let required_bytes = min_free_disk_mb.saturating_mul(bytes_per_mib);
    if available_bytes < required_bytes {
        DiskSpaceCheck::Insufficient {
            available_bytes,
            required_bytes,
        }
    } else {
        DiskSpaceCheck::Ok { available_bytes }
    }
}

/// Injectable probe for unit tests / production ensure path
pub fn check_min_free_disk_with<F>(
    path: &Path,
    min_free_disk_mb: u64,
    probe: F,
) -> std::io::Result<DiskSpaceCheck>
where
    F: FnOnce(&Path) -> std::io::Result<u64>,
{
    if min_free_disk_mb == 0 {
        return Ok(DiskSpaceCheck::Disabled);
    }
    let available = probe(path)?;
    Ok(evaluate_min_free_disk(min_free_disk_mb, available))
}

/// Ensure enough free space or return a user-facing error string
pub fn ensure_min_free_disk(path: &Path, min_free_disk_mb: u64) -> Result<(), String> {
    ensure_min_free_disk_with(path, min_free_disk_mb, available_disk_bytes)
}

/// Injectable ensure for tests
pub fn ensure_min_free_disk_with<F>(
    path: &Path,
    min_free_disk_mb: u64,
    probe: F,
) -> Result<(), String>
where
    F: FnOnce(&Path) -> std::io::Result<u64>,
{
    match check_min_free_disk_with(path, min_free_disk_mb, probe) {
        Ok(DiskSpaceCheck::Disabled) | Ok(DiskSpaceCheck::Ok { .. }) => Ok(()),
        Ok(DiskSpaceCheck::Insufficient {
            available_bytes,
            required_bytes,
        }) => {
            let available_mb = available_bytes / bytes_per_mib;
            let required_mb = required_bytes / bytes_per_mib;
            Err(format_insufficient_disk_message(
                path,
                available_mb,
                required_mb,
            ))
        }
        Err(e) => Err(format!(
            "無法檢查磁碟剩餘空間（路徑: {}）: {e}",
            path.display()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn evaluate_disabled_when_threshold_zero() {
        assert_eq!(
            evaluate_min_free_disk(0, 0),
            DiskSpaceCheck::Disabled
        );
    }

    #[test]
    fn evaluate_ok_when_enough_space() {
        let available = 600 * bytes_per_mib;
        assert_eq!(
            evaluate_min_free_disk(500, available),
            DiskSpaceCheck::Ok {
                available_bytes: available
            }
        );
    }

    #[test]
    fn evaluate_insufficient_when_below_threshold() {
        let available = 100 * bytes_per_mib;
        match evaluate_min_free_disk(500, available) {
            DiskSpaceCheck::Insufficient {
                available_bytes,
                required_bytes,
            } => {
                assert_eq!(available_bytes, available);
                assert_eq!(required_bytes, 500 * bytes_per_mib);
            }
            other => panic!("expected insufficient got {other:?}"),
        }
    }

    #[test]
    fn ensure_with_injected_probe_skips_cleanly() {
        let path = PathBuf::from("/tmp/intelligent_dam_disk_test");
        let err = ensure_min_free_disk_with(&path, 500, |_| Ok(10 * bytes_per_mib))
            .expect_err("should fail");
        assert!(err.contains("磁碟剩餘空間不足"));
        assert!(err.contains("10 MB"));
        assert!(err.contains("500 MB"));
    }

    #[test]
    fn ensure_with_injected_probe_ok() {
        let path = PathBuf::from("/tmp/intelligent_dam_disk_test");
        ensure_min_free_disk_with(&path, 500, |_| Ok(900 * bytes_per_mib))
            .expect("enough space");
        ensure_min_free_disk_with(&path, 0, |_| Ok(0)).expect("disabled");
    }

    #[test]
    fn ensure_probe_io_error_is_reported() {
        let path = PathBuf::from("/tmp/intelligent_dam_disk_test");
        let err = ensure_min_free_disk_with(&path, 100, |_| {
            Err(std::io::Error::other("boom"))
        })
        .expect_err("probe error");
        assert!(err.contains("無法檢查磁碟剩餘空間"));
        assert!(err.contains("boom"));
    }

    #[test]
    fn nearest_existing_ancestor_walks_up_missing_dirs() {
        let base = std::env::temp_dir().join(format!(
            "intelligent_dam_disk_ancestor_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&base).expect("create base");
        let missing = base.join("covers").join("nested").join("missing");
        assert!(!missing.exists());
        let ancestor = nearest_existing_ancestor(&missing);
        assert_eq!(ancestor, base);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn available_disk_bytes_works_for_missing_subdirectory() {
        let base = std::env::temp_dir().join(format!(
            "intelligent_dam_disk_probe_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&base).expect("create base");
        let missing_child = base.join("sprites").join("not-created-yet");
        let bytes = available_disk_bytes(&missing_child).expect("probe missing child");
        assert!(bytes > 0, "expected positive free space got {bytes}");
        let _ = std::fs::remove_dir_all(&base);
    }
}
