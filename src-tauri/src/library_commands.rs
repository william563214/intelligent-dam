//! Tauri commands for smart lists and other library tools

use crate::database::{Database, LibraryQuery};
use crate::name_aliases::{NameKind, NameMerge, NameMergeUndo};
use crate::smart_lists::{SmartList, ORIGIN_USER};
use crate::ManagedDatabase;
use tauri::State;

/// Run DB work off the UI thread while holding the shared connection
async fn with_db<T, F>(db: State<'_, ManagedDatabase>, work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&Database) -> Result<T, String> + Send + 'static,
{
    let db = ManagedDatabase::clone(&db);
    tokio::task::spawn_blocking(move || {
        let guard = db.lock().map_err(|e| format!("Database lock error: {e}"))?;
        work(&guard)
    })
    .await
    .map_err(|e| format!("library task join error: {e}"))?
}

#[tauri::command]
pub async fn list_smart_lists_command(
    db: State<'_, ManagedDatabase>,
) -> Result<Vec<SmartList>, String> {
    with_db(db, |db| {
        db.list_smart_lists().map_err(|e| format!("讀取片單失敗: {e}"))
    })
    .await
}

#[tauri::command]
pub async fn create_smart_list_command(
    name: String,
    query: LibraryQuery,
    db: State<'_, ManagedDatabase>,
) -> Result<SmartList, String> {
    with_db(db, move |db| db.create_smart_list(&name, &query, ORIGIN_USER)).await
}

#[tauri::command]
pub async fn update_smart_list_command(
    id: i64,
    name: Option<String>,
    query: Option<LibraryQuery>,
    db: State<'_, ManagedDatabase>,
) -> Result<SmartList, String> {
    with_db(db, move |db| {
        db.update_smart_list(id, name.as_deref(), query.as_ref())
    })
    .await
}

#[tauri::command]
pub async fn delete_smart_list_command(
    id: i64,
    db: State<'_, ManagedDatabase>,
) -> Result<bool, String> {
    with_db(db, move |db| {
        db.delete_smart_list(id).map_err(|e| format!("刪除片單失敗: {e}"))
    })
    .await
}

#[tauri::command]
pub async fn preview_name_merge_command(
    kind: NameKind,
    names: Vec<String>,
    canonical: String,
    db: State<'_, ManagedDatabase>,
) -> Result<NameMerge, String> {
    with_db(db, move |db| db.preview_name_merge(kind, &names, &canonical)).await
}

#[tauri::command]
pub async fn merge_names_command(
    kind: NameKind,
    names: Vec<String>,
    canonical: String,
    db: State<'_, ManagedDatabase>,
) -> Result<NameMerge, String> {
    with_db(db, move |db| db.merge_names(kind, &names, &canonical)).await
}

#[tauri::command]
pub async fn last_name_merge_command(
    kind: NameKind,
    db: State<'_, ManagedDatabase>,
) -> Result<Option<NameMerge>, String> {
    with_db(db, move |db| {
        db.last_name_merge(kind)
            .map_err(|e| format!("讀取合併紀錄失敗: {e}"))
    })
    .await
}

#[tauri::command]
pub async fn undo_name_merge_command(
    kind: NameKind,
    id: i64,
    db: State<'_, ManagedDatabase>,
) -> Result<NameMergeUndo, String> {
    with_db(db, move |db| db.undo_name_merge(kind, id)).await
}
