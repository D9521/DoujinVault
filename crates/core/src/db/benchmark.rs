//! Deterministic synthetic library seeder for release audit benchmarks (RAII transaction).

use super::Database;
use crate::error::DbError;
use rusqlite::params;

const FEMALE_BENCH_TAGS: &[(&str, &str)] = &[
    ("glasses", "眼鏡"),
    ("stockings", "絲襪"),
    ("schoolgirl uniform", "水手服"),
    ("maid", "女僕"),
    ("ponytail", "馬尾"),
    ("sole female", "單女"),
    ("swimsuit", "泳裝"),
    ("kimono", "和服"),
    ("catgirl", "貓娘"),
    ("elf", "精靈"),
];

impl Database {
    /// Populate `count` deterministic synthetic books + tags for release benchmarking.
    pub fn seed_benchmark_library(&self, count: usize) -> Result<(), DbError> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut ins_tag = tx.prepare(
                "INSERT OR IGNORE INTO tags (namespace, name, name_zh) VALUES (?1, ?2, ?3)",
            )?;
            for i in 0..30 {
                ins_tag.execute(params!["artist", format!("artist_{i:03}"), ""])?;
            }
            for &(en, zh) in FEMALE_BENCH_TAGS {
                ins_tag.execute(params!["female", en, zh])?;
            }
            ins_tag.execute(params!["male", "yaoi", "耽美"])?;
            ins_tag.execute(params!["language", "chinese", "中文"])?;
            ins_tag.execute(params!["language", "japanese", "日文"])?;

            let mut ins_book = tx.prepare(
                "INSERT INTO books (
                    file_path, file_format, file_size, mtime_secs, raw_filename,
                    title, title_jp, title_norm, page_count, cover_sha1,
                    thumb_rel_path, language_badge, rating, metadata_status, imported_at, updated_at
                 ) VALUES (?1, 'cbz', 10485760, 1700000000, ?2, ?3, '', ?4, ?5, '', '', '中', ?6, 'tier1', ?7, ?7)",
            )?;
            let mut ins_link =
                tx.prepare("INSERT OR IGNORE INTO book_tags (book_id, tag_id) VALUES (?1, ?2)")?;

            for idx in 1..=(count as i64) {
                let title = if idx % 200 == 0 {
                    format!("純愛夏日時光 Vol.{idx}")
                } else {
                    format!("Doujin Archive Volume #{idx:05}")
                };
                ins_book.execute(params![
                    format!(r"D:\Books\book_{idx:05}.cbz"),
                    format!("book_{idx:05}.cbz"),
                    title,
                    format!("doujinarchivevolume{idx}"),
                    20 + (idx % 80),
                    idx % 6,
                    1_700_000_000 + idx
                ])?;
                ins_link.execute(params![idx, 1 + (idx % 30)])?;
                ins_link.execute(params![idx, 31 + (idx % 10)])?;
                ins_link.execute(params![idx, if idx % 2 == 0 { 42 } else { 43 }])?;
                if idx % 7 == 0 {
                    ins_link.execute(params![idx, 41i64])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }
}
