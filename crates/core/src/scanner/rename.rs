//! Explicit opt-in `.zip` -> `.cbz` atomic batch renamer with DB-failure rollback.

use super::normalize_path_str;
use crate::db::Database;
use crate::error::CoreError;
use crate::model::BookFormat;
use std::path::PathBuf;

#[derive(Debug, Clone, Default)]
pub struct RenameZipReport {
    pub total_candidates: usize,
    pub renamed: usize,
    pub skipped_conflicts: usize,
    pub errors: Vec<String>,
}

/// Explicit user-triggered atomic `.zip` -> `.cbz` extension rename (never overwrites existing files).
pub fn batch_rename_zip_to_cbz(db: &Database) -> Result<RenameZipReport, CoreError> {
    let zip_books = db.list_zip_books()?;
    let mut report = RenameZipReport {
        total_candidates: zip_books.len(),
        ..Default::default()
    };

    for (book_id, old_path_str) in zip_books {
        let old_path = PathBuf::from(&old_path_str);
        if !old_path.is_file() {
            report.skipped_conflicts += 1;
            continue;
        }
        let new_path = old_path.with_extension("cbz");
        if new_path.exists() {
            report.skipped_conflicts += 1;
            continue;
        }
        if let Err(e) = std::fs::rename(&old_path, &new_path) {
            report
                .errors
                .push(format!("更名失敗 {}: {e}", old_path.display()));
            continue;
        }

        let new_path_str = normalize_path_str(&new_path);
        let new_filename = new_path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();

        if let Err(e) =
            db.rename_book_path_and_format(book_id, &new_path_str, &new_filename, BookFormat::Cbz)
        {
            // Compensating rollback on disk so DB and filesystem never desync.
            let _ = std::fs::rename(&new_path, &old_path);
            report.errors.push(format!(
                "資料庫更新失敗（已回滾檔案） {}: {e}",
                old_path.display()
            ));
            continue;
        }
        report.renamed += 1;
    }

    Ok(report)
}
