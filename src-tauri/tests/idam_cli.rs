//! The real `idam` program: exit codes, and no moving files without a person

use intelligent_dam_lib::test_support::{Database, Metadata};
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn idam(data_dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_idam"));
    command.arg("--data-dir").arg(data_dir).args(args).stdin(Stdio::null());
    command.output().unwrap()
}

#[test]
fn lists_videos_but_refuses_to_move_them_without_a_terminal() {
    let dir = tempfile::TempDir::new().unwrap();
    let missing = idam(dir.path(), &["search"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(!dir.path().join("intelligent_dam.db").exists(), "never creates a library");

    let db = Database::new(dir.path().join("intelligent_dam.db").to_str().unwrap()).unwrap();
    let video = dir.path().join("海邊.mp4");
    std::fs::write(&video, b"video").unwrap();
    let (id, _) = db.upsert_file(video.to_str().unwrap(), 5, None).unwrap();
    db.update_metadata(&Metadata {
        file_id: id,
        title: Some("Sea".into()),
        studio: Some("Studio".into()),
        release_date: None,
        summary: None,
        cover_image: None,
        sprite_sheet_path: None,
        source_type: Some("test".into()),
    })
    .unwrap();

    let found = idam(dir.path(), &["search", "Sea"]);
    assert_eq!(found.status.code(), Some(0));
    assert!(String::from_utf8(found.stdout).unwrap().contains("海邊.mp4"));

    let applied = idam(dir.path(), &["organize", "apply"]);
    let (text, error) =
        (String::from_utf8(applied.stdout).unwrap(), String::from_utf8(applied.stderr).unwrap());
    assert!(text.contains("會搬移 1 部"), "{text}{error}");
    assert!(error.contains("終端機"), "{error}");
    assert_eq!(applied.status.code(), Some(1));
    assert!(video.is_file());
}
