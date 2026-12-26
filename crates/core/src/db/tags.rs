//! Tag taxonomy queries, autocomplete, EhTagTranslation updates, and Romaji alias learning.

use super::query::escape_like;
use super::{Database, clamp_sql_limit};
use crate::error::DbError;
use crate::metadata::filename_parser::parse_doujin_filename;
use crate::metadata::online_fetcher::ArtistAliasMap;
use crate::model::{Tag, TagInput, TagNamespace, TaxonomyCategory, TaxonomySort};
use rusqlite::params;
use std::collections::HashMap;

struct MatchedBookArtistRow {
    raw_filename: String,
    romaji_artists: Vec<String>,
    romaji_groups: Vec<String>,
}

impl Database {
    pub fn list_taxonomy_tags(
        &self,
        category: TaxonomyCategory,
        filter: &str,
        sort: TaxonomySort,
        limit: usize,
    ) -> Result<Vec<Tag>, DbError> {
        let ns_clause = match category {
            TaxonomyCategory::Tags => "t.namespace IN ('female','male','mixed','other')",
            TaxonomyCategory::Artists => "t.namespace = 'artist'",
            TaxonomyCategory::Groups => "t.namespace = 'group'",
            TaxonomyCategory::Parodies => "t.namespace = 'parody'",
            TaxonomyCategory::Characters => "t.namespace = 'character'",
            TaxonomyCategory::Languages => "t.namespace = 'language'",
            TaxonomyCategory::Categories => "t.namespace = 'category'",
        };
        let order_clause = match sort {
            TaxonomySort::Popular => "cnt DESC, t.name ASC",
            TaxonomySort::Alpha => "t.name COLLATE NOCASE ASC, cnt DESC",
        };
        let trimmed = filter.trim().to_ascii_lowercase();
        let lim = clamp_sql_limit(limit);

        if trimmed.is_empty() {
            let sql = format!(
                "SELECT t.id, t.namespace, t.name, t.name_zh, COUNT(bt.book_id) AS cnt
                 FROM tags t
                 JOIN book_tags bt ON bt.tag_id = t.id
                 WHERE {ns_clause}
                 GROUP BY t.id
                 ORDER BY {order_clause}
                 LIMIT ?1"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt
                .query_map(params![lim], map_tag_row)?
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(rows);
        }

        let sql = format!(
            "SELECT t.id, t.namespace, t.name, t.name_zh, COUNT(bt.book_id) AS cnt
             FROM tags t
             JOIN book_tags bt ON bt.tag_id = t.id
             WHERE {ns_clause}
               AND (t.name LIKE ?1 ESCAPE '\\' OR t.name_zh LIKE ?1 ESCAPE '\\')
             GROUP BY t.id
             ORDER BY {order_clause}
             LIMIT ?2"
        );
        let like = format!("%{}%", escape_like(&trimmed));
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt
            .query_map(params![like, lim], map_tag_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn autocomplete_tags(&self, prefix: &str, limit: usize) -> Result<Vec<Tag>, DbError> {
        let trimmed = prefix.trim();
        let (ns_filter, term) = if let Some((ns, rest)) = trimmed.split_once(':') {
            (TagNamespace::from_str_loose(ns), rest.trim())
        } else {
            (None, trimmed)
        };

        let like = format!("%{}%", escape_like(&term.to_ascii_lowercase()));
        let lim = clamp_sql_limit(limit);

        if let Some(ns) = ns_filter {
            let mut stmt = self.conn.prepare(
                "SELECT t.id, t.namespace, t.name, t.name_zh, COUNT(bt.book_id) AS cnt
                 FROM tags t
                 LEFT JOIN book_tags bt ON bt.tag_id = t.id
                 WHERE t.namespace = ?1
                   AND (t.name LIKE ?2 ESCAPE '\\' OR t.name_zh LIKE ?2 ESCAPE '\\')
                 GROUP BY t.id
                 ORDER BY cnt DESC, t.name ASC
                 LIMIT ?3",
            )?;
            let rows = stmt
                .query_map(params![ns.as_str(), like, lim], map_tag_row)?
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(rows);
        }

        let mut stmt = self.conn.prepare(
            "SELECT t.id, t.namespace, t.name, t.name_zh, COUNT(bt.book_id) AS cnt
             FROM tags t
             LEFT JOIN book_tags bt ON bt.tag_id = t.id
             WHERE t.name LIKE ?1 ESCAPE '\\' OR t.name_zh LIKE ?1 ESCAPE '\\'
             GROUP BY t.id
             ORDER BY cnt DESC, t.name ASC
             LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![like, lim], map_tag_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn list_popular_tags(
        &self,
        namespace: Option<TagNamespace>,
        limit: usize,
    ) -> Result<Vec<Tag>, DbError> {
        let lim = clamp_sql_limit(limit);
        if let Some(ns) = namespace {
            let mut stmt = self.conn.prepare(
                "SELECT t.id, t.namespace, t.name, t.name_zh, COUNT(bt.book_id) AS cnt
                 FROM tags t
                 JOIN book_tags bt ON bt.tag_id = t.id
                 WHERE t.namespace = ?1
                 GROUP BY t.id
                 ORDER BY cnt DESC, t.name ASC
                 LIMIT ?2",
            )?;
            let rows = stmt
                .query_map(params![ns.as_str(), lim], map_tag_row)?
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(rows);
        }

        let mut stmt = self.conn.prepare(
            "SELECT t.id, t.namespace, t.name, t.name_zh, COUNT(bt.book_id) AS cnt
             FROM tags t
             JOIN book_tags bt ON bt.tag_id = t.id
             GROUP BY t.id
             ORDER BY cnt DESC, t.name ASC
             LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![lim], map_tag_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn apply_tag_translations(
        &mut self,
        dict: &HashMap<(TagNamespace, String), String>,
    ) -> Result<usize, DbError> {
        let tx = self.conn.transaction()?;
        let mut updated = 0usize;
        {
            let mut stmt = tx.prepare(
                "UPDATE tags SET name_zh = ?1 WHERE namespace = ?2 AND name = ?3 AND name_zh != ?1",
            )?;
            for ((ns, name), zh) in dict {
                updated += stmt.execute(params![zh, ns.as_str(), name])?;
            }
        }
        tx.commit()?;
        Ok(updated)
    }

    /// Learn Japanese/raw artist & circle -> Romaji tag aliases from already-matched books.
    pub fn learn_artist_aliases(&self) -> Result<ArtistAliasMap, DbError> {
        let by_book = self.load_matched_book_artist_rows()?;
        let mut artist_counts: HashMap<String, HashMap<String, usize>> = HashMap::new();
        let mut group_counts: HashMap<String, HashMap<String, usize>> = HashMap::new();

        for book in by_book.values() {
            tally_book_aliases(book, &mut artist_counts, &mut group_counts);
        }

        Ok(ArtistAliasMap {
            artist_aliases: to_top_alias_map(artist_counts),
            group_aliases: to_top_alias_map(group_counts),
        })
    }

    fn load_matched_book_artist_rows(&self) -> Result<HashMap<i64, MatchedBookArtistRow>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT b.id, b.raw_filename, t.namespace, t.name
             FROM books b
             JOIN book_tags bt ON bt.book_id = b.id
             JOIN tags t ON t.id = bt.tag_id
             WHERE b.metadata_status IN ('tier1', 'tier2', 'manual')
               AND b.raw_filename != ''
               AND t.namespace IN ('artist', 'group')",
        )?;

        let mut by_book: HashMap<i64, MatchedBookArtistRow> = HashMap::new();
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;

        for row in rows {
            let (bid, raw_fn, ns, tag_name) = row?;
            let entry = by_book.entry(bid).or_insert_with(|| MatchedBookArtistRow {
                raw_filename: raw_fn,
                romaji_artists: Vec::new(),
                romaji_groups: Vec::new(),
            });
            let trimmed = tag_name.trim();
            if trimmed.len() >= 2 && trimmed.is_ascii() {
                if ns == "artist" {
                    entry.romaji_artists.push(trimmed.to_ascii_lowercase());
                } else if ns == "group" {
                    entry.romaji_groups.push(trimmed.to_ascii_lowercase());
                }
            }
        }
        Ok(by_book)
    }
}

fn bump_alias_count(
    counts: &mut HashMap<String, HashMap<String, usize>>,
    raw_key: &str,
    romaji: &str,
) {
    let key = raw_key.trim().to_ascii_lowercase();
    if !key.is_empty() {
        *counts
            .entry(key)
            .or_default()
            .entry(romaji.to_string())
            .or_insert(0) += 1;
    }
}

fn tally_book_aliases(
    book: &MatchedBookArtistRow,
    artist_counts: &mut HashMap<String, HashMap<String, usize>>,
    group_counts: &mut HashMap<String, HashMap<String, usize>>,
) {
    let parsed = parse_doujin_filename(&book.raw_filename);
    if parsed.artists.len() == 1 && book.romaji_artists.len() == 1 {
        bump_alias_count(artist_counts, &parsed.artists[0], &book.romaji_artists[0]);
    } else if parsed.artists.len() == 1
        && parsed.group.is_none()
        && book.romaji_artists.is_empty()
        && book.romaji_groups.len() == 1
    {
        bump_alias_count(group_counts, &parsed.artists[0], &book.romaji_groups[0]);
    }
    if let Some(ref g) = parsed.group
        && book.romaji_groups.len() == 1
    {
        bump_alias_count(group_counts, g, &book.romaji_groups[0]);
    }
}

fn to_top_alias_map(
    counts: HashMap<String, HashMap<String, usize>>,
) -> HashMap<String, Vec<String>> {
    counts
        .into_iter()
        .map(|(k, map)| {
            let mut pairs: Vec<(String, usize)> = map.into_iter().collect();
            pairs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let top = pairs.into_iter().take(2).map(|(a, _)| a).collect();
            (k, top)
        })
        .collect()
}

pub(super) fn attach_tags_tx(
    tx: &rusqlite::Transaction<'_>,
    book_id: i64,
    tags: &[TagInput],
) -> Result<(), DbError> {
    let mut insert_tag = tx.prepare_cached(
        "INSERT INTO tags (namespace, name, name_zh) VALUES (?1, ?2, ?3)
         ON CONFLICT(namespace, name) DO UPDATE SET
            name_zh = CASE WHEN excluded.name_zh != '' THEN excluded.name_zh ELSE tags.name_zh END",
    )?;
    let mut find_tag =
        tx.prepare_cached("SELECT id FROM tags WHERE namespace = ?1 AND name = ?2")?;
    let mut link_tag =
        tx.prepare_cached("INSERT OR IGNORE INTO book_tags (book_id, tag_id) VALUES (?1, ?2)")?;

    for tag in tags {
        let name = tag.name.trim().to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }
        let zh = tag.name_zh.as_deref().unwrap_or("").trim();
        insert_tag.execute(params![tag.namespace.as_str(), name, zh])?;
        let tag_id: i64 =
            find_tag.query_row(params![tag.namespace.as_str(), name], |r| r.get(0))?;
        link_tag.execute(params![book_id, tag_id])?;
    }
    Ok(())
}

pub(super) fn map_tag_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Tag> {
    let ns_str: String = r.get(1)?;
    Ok(Tag {
        id: r.get(0)?,
        namespace: TagNamespace::from_str_loose(&ns_str).unwrap_or(TagNamespace::Other),
        name: r.get(2)?,
        name_zh: r.get(3)?,
        book_count: r.get(4)?,
    })
}
