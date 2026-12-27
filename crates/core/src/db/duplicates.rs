//! Duplicate book detection using indexed `cover_sha1` and `title_norm` grouping.

use super::Database;
use super::books::map_book_summary_row;
use crate::error::DbError;
use crate::model::{BookSummary, DuplicateGroup, DuplicateReason};
use std::collections::{BTreeMap, HashSet};

impl Database {
    /// Detect duplicate books by exact cover SHA-1 first, then by identical normalized title.
    pub fn find_duplicate_groups(&self) -> Result<Vec<DuplicateGroup>, DbError> {
        let mut groups = Vec::new();
        let mut grouped_ids: HashSet<i64> = HashSet::new();

        // 1. Exact cover SHA-1 duplicates
        let mut sha_map: BTreeMap<String, Vec<BookSummary>> = BTreeMap::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT b.id, b.raw_filename, b.title, b.title_jp, b.file_format, b.page_count,
                        b.language_badge, b.thumb_rel_path, b.rating, b.last_read_page,
                        EXISTS(SELECT 1 FROM collection_books cb WHERE cb.book_id = b.id) AS is_fav,
                        b.cover_sha1
                 FROM books b
                 WHERE b.cover_sha1 != ''
                   AND b.cover_sha1 IN (
                       SELECT cover_sha1 FROM books
                       WHERE cover_sha1 != ''
                       GROUP BY cover_sha1 HAVING COUNT(*) > 1
                   )
                 ORDER BY b.cover_sha1 ASC, b.imported_at ASC, b.id ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                let summary = map_book_summary_row(r)?;
                let sha: String = r.get(11)?;
                Ok((sha, summary))
            })?;
            for item in rows {
                let (sha, summary) = item?;
                grouped_ids.insert(summary.id);
                sha_map.entry(sha).or_default().push(summary);
            }
        }
        for (sha, books) in sha_map {
            if books.len() >= 2 {
                groups.push(DuplicateGroup {
                    reason: DuplicateReason::ExactCoverSha1,
                    key: sha,
                    books,
                });
            }
        }

        // 2. Identical normalized-title duplicates (excluding pairs already fully captured by SHA-1)
        let mut title_map: BTreeMap<String, Vec<BookSummary>> = BTreeMap::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT b.id, b.raw_filename, b.title, b.title_jp, b.file_format, b.page_count,
                        b.language_badge, b.thumb_rel_path, b.rating, b.last_read_page,
                        EXISTS(SELECT 1 FROM collection_books cb WHERE cb.book_id = b.id) AS is_fav,
                        b.title_norm
                 FROM books b
                 WHERE length(b.title_norm) >= 3
                   AND b.title_norm IN (
                       SELECT title_norm FROM books
                       WHERE length(title_norm) >= 3
                       GROUP BY title_norm HAVING COUNT(*) > 1
                   )
                 ORDER BY b.title_norm ASC, b.imported_at ASC, b.id ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                let summary = map_book_summary_row(r)?;
                let norm: String = r.get(11)?;
                Ok((norm, summary))
            })?;
            for item in rows {
                let (norm, summary) = item?;
                title_map.entry(norm).or_default().push(summary);
            }
        }
        for (norm, books) in title_map {
            let has_ungrouped = books.iter().any(|b| !grouped_ids.contains(&b.id));
            if books.len() >= 2 && has_ungrouped {
                groups.push(DuplicateGroup {
                    reason: DuplicateReason::SimilarTitle,
                    key: norm,
                    books,
                });
            }
        }

        Ok(groups)
    }
}
