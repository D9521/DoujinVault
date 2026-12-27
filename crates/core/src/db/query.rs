//! Search syntax parser (`artist:foo female:眼鏡 -male:yaoi rating:>=4 status:unread a OR b`)
//! and parameterized SQL compiler supporting FTS5 trigram, short CJK `LIKE`, OR-groups,
//! structured filters, and reversible sort directions.

use crate::model::{BookFormat, LibraryScope, SortDirection, SortOrder, TagNamespace};
use rusqlite::types::Value;

const MAX_QUERY_TERMS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareOp {
    Eq,
    Ge,
    Gt,
    Le,
    Lt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadStatusFilter {
    Unread,
    Reading,
    Finished,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryTerm {
    Text {
        value: String,
        negated: bool,
    },
    Tag {
        namespace: TagNamespace,
        value: String,
        negated: bool,
    },
    Rating {
        op: CompareOp,
        value: u8,
        negated: bool,
    },
    Pages {
        min: Option<u32>,
        max: Option<u32>,
        negated: bool,
    },
    ReadStatus {
        status: ReadStatusFilter,
        negated: bool,
    },
    Format {
        format: BookFormat,
        negated: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveFilterChip {
    pub token_index: usize,
    pub raw_token: String,
    pub label: String,
    pub negated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchQuery {
    /// ANDed groups; each inner `Vec` is ORed together (`a b OR c` -> `[a] AND [b OR c]`).
    pub or_groups: Vec<Vec<QueryTerm>>,
    pub scope: LibraryScope,
    pub sort: SortOrder,
    pub sort_dir: SortDirection,
}

impl SearchQuery {
    pub fn parse(input: &str, scope: LibraryScope, sort: SortOrder) -> Self {
        Self::parse_with_dir(input, scope, sort, sort.default_direction())
    }

    pub fn parse_with_dir(
        input: &str,
        scope: LibraryScope,
        sort: SortOrder,
        sort_dir: SortDirection,
    ) -> Self {
        Self {
            or_groups: parse_or_groups(input),
            scope,
            sort,
            sort_dir,
        }
    }
}

/// Flatten all parsed terms (ignoring `OR` connectors) for callers expecting a flat list.
pub fn parse_terms(input: &str) -> Vec<QueryTerm> {
    parse_or_groups(input).into_iter().flatten().collect()
}

/// Parse search text into AND-of-OR groups (`a b OR c d` => `[a] AND [b OR c] AND [d]`).
pub fn parse_or_groups(input: &str) -> Vec<Vec<QueryTerm>> {
    let raw_tokens = tokenize(input);
    let mut groups: Vec<Vec<QueryTerm>> = Vec::new();
    let mut total_terms = 0usize;
    let mut join_next_with_or = false;

    for raw in raw_tokens {
        if total_terms >= MAX_QUERY_TERMS {
            break;
        }
        if raw.is_empty() {
            continue;
        }
        if raw.eq_ignore_ascii_case("OR") || raw == "|" {
            if !groups.is_empty() {
                join_next_with_or = true;
            }
            continue;
        }
        let Some(term) = parse_single_term(&raw) else {
            continue;
        };
        total_terms += 1;
        if join_next_with_or && let Some(last_group) = groups.last_mut() {
            last_group.push(term);
        } else {
            groups.push(vec![term]);
        }
        join_next_with_or = false;
    }

    groups
}

/// Extract interactive filter chips from raw search text (preserving token indices for editing).
pub fn extract_filter_chips(input: &str) -> Vec<ActiveFilterChip> {
    let raw_tokens = tokenize(input);
    let mut chips = Vec::new();
    for (idx, raw) in raw_tokens.into_iter().enumerate() {
        if raw.is_empty() || raw.eq_ignore_ascii_case("OR") || raw == "|" {
            continue;
        }
        let negated = raw.starts_with('-');
        let label = format_chip_label(&raw);
        chips.push(ActiveFilterChip {
            token_index: idx,
            raw_token: raw,
            label,
            negated,
        });
    }
    chips
}

/// Remove the token at `token_index` (and clean up any dangling `OR` operator attached to it).
pub fn remove_filter_token(input: &str, token_index: usize) -> String {
    let mut tokens = tokenize(input);
    if token_index >= tokens.len() {
        return input.trim().to_string();
    }
    let is_or = |t: &String| t.eq_ignore_ascii_case("OR") || t == "|";
    tokens.remove(token_index);
    if tokens.get(token_index).is_some_and(is_or) {
        tokens.remove(token_index);
    } else if token_index > 0 && tokens.get(token_index - 1).is_some_and(is_or) {
        tokens.remove(token_index - 1);
    }
    normalize_or_tokens(&mut tokens);
    tokens.join(" ")
}

/// Toggle `-` negation prefix on the token at `token_index`.
pub fn toggle_filter_negation(input: &str, token_index: usize) -> String {
    let mut tokens = tokenize(input);
    let Some(tok) = tokens.get_mut(token_index) else {
        return input.trim().to_string();
    };
    if tok.eq_ignore_ascii_case("OR") || tok == "|" {
        return tokens.join(" ");
    }
    if let Some(stripped) = tok.strip_prefix('-') {
        *tok = stripped.to_string();
    } else {
        *tok = format!("-{tok}");
    }
    tokens.join(" ")
}

fn normalize_or_tokens(tokens: &mut Vec<String>) {
    let is_or = |t: &String| t.eq_ignore_ascii_case("OR") || t == "|";
    while tokens.first().is_some_and(is_or) {
        tokens.remove(0);
    }
    while tokens.last().is_some_and(is_or) {
        tokens.pop();
    }
    let mut deduped: Vec<String> = Vec::with_capacity(tokens.len());
    for tok in tokens.drain(..) {
        if is_or(&tok) && deduped.last().is_some_and(is_or) {
            continue;
        }
        deduped.push(tok);
    }
    *tokens = deduped;
}

fn format_chip_label(raw: &str) -> String {
    let (neg_prefix, body) = match raw.strip_prefix('-') {
        Some(rest) => ("排除 ", rest),
        None => ("", raw),
    };
    if let Some((prefix, val_raw)) = body.split_once(':') {
        let val = unquote(val_raw).trim();
        let display_prefix = match prefix.to_ascii_lowercase().as_str() {
            "rating" | "star" | "評分" => "評分",
            "pages" | "page" | "頁數" => "頁數",
            "status" | "read" | "狀態" => {
                let status_zh = match val.to_ascii_lowercase().as_str() {
                    "unread" | "未讀" => "未讀",
                    "reading" | "閱讀中" => "閱讀中",
                    "finished" | "read" | "已讀" => "已讀",
                    _ => val,
                };
                return format!("{neg_prefix}狀態:{status_zh}");
            }
            "format" | "fmt" | "格式" => "格式",
            other => {
                if let Some(ns) = TagNamespace::from_str_loose(other) {
                    return format!("{neg_prefix}{}:{val}", ns.display_zh());
                }
                return format!("{neg_prefix}{body}");
            }
        };
        return format!("{neg_prefix}{display_prefix}:{val}");
    }
    format!("{neg_prefix}{}", unquote(body))
}

fn parse_single_term(raw: &str) -> Option<QueryTerm> {
    let (negated, rest) = match raw.strip_prefix('-') {
        Some(stripped) => (true, stripped),
        None => (false, raw),
    };
    if rest.is_empty() {
        return None;
    }

    if let Some((prefix, val_raw)) = rest.split_once(':') {
        let val = unquote(val_raw).trim();
        if !val.is_empty() {
            if let Some(structured) = parse_structured_term(prefix, val, negated) {
                return Some(structured);
            }
            if let Some(namespace) = TagNamespace::from_str_loose(prefix) {
                return Some(QueryTerm::Tag {
                    namespace,
                    value: val.to_ascii_lowercase(),
                    negated,
                });
            }
        }
    }

    let value = unquote(rest).trim().to_string();
    (!value.is_empty()).then_some(QueryTerm::Text { value, negated })
}

fn parse_structured_term(prefix: &str, val: &str, negated: bool) -> Option<QueryTerm> {
    match prefix.to_ascii_lowercase().as_str() {
        "rating" | "star" | "評分" => parse_rating_value(val, negated),
        "pages" | "page" | "頁數" => parse_pages_value(val, negated),
        "status" | "read" | "狀態" => parse_status_value(val, negated),
        "format" | "fmt" | "格式" => {
            BookFormat::from_str_db(val).map(|format| QueryTerm::Format { format, negated })
        }
        _ => None,
    }
}

fn parse_rating_value(val: &str, negated: bool) -> Option<QueryTerm> {
    let (op, num_str) = if let Some(rest) = val.strip_prefix(">=") {
        (CompareOp::Ge, rest)
    } else if let Some(rest) = val.strip_prefix("<=") {
        (CompareOp::Le, rest)
    } else if let Some(rest) = val.strip_prefix('>') {
        (CompareOp::Gt, rest)
    } else if let Some(rest) = val.strip_prefix('<') {
        (CompareOp::Lt, rest)
    } else {
        (CompareOp::Eq, val)
    };
    let num: u8 = num_str.trim().parse().ok()?;
    Some(QueryTerm::Rating {
        op,
        value: num.min(5),
        negated,
    })
}

fn parse_pages_value(val: &str, negated: bool) -> Option<QueryTerm> {
    if let Some((a, b)) = val.split_once("..") {
        let min = (!a.trim().is_empty())
            .then(|| a.trim().parse::<u32>().ok())
            .flatten();
        let max = (!b.trim().is_empty())
            .then(|| b.trim().parse::<u32>().ok())
            .flatten();
        if min.is_some() || max.is_some() {
            return Some(QueryTerm::Pages { min, max, negated });
        }
        return None;
    }
    if let Some(rest) = val.strip_prefix(">=") {
        let min = rest.trim().parse::<u32>().ok()?;
        return Some(QueryTerm::Pages {
            min: Some(min),
            max: None,
            negated,
        });
    }
    if let Some(rest) = val.strip_prefix('>') {
        let min = rest.trim().parse::<u32>().ok()?.saturating_add(1);
        return Some(QueryTerm::Pages {
            min: Some(min),
            max: None,
            negated,
        });
    }
    if let Some(rest) = val.strip_prefix("<=") {
        let max = rest.trim().parse::<u32>().ok()?;
        return Some(QueryTerm::Pages {
            min: None,
            max: Some(max),
            negated,
        });
    }
    if let Some(rest) = val.strip_prefix('<') {
        let max = rest.trim().parse::<u32>().ok()?.saturating_sub(1);
        return Some(QueryTerm::Pages {
            min: None,
            max: Some(max),
            negated,
        });
    }
    let exact = val.trim().parse::<u32>().ok()?;
    Some(QueryTerm::Pages {
        min: Some(exact),
        max: Some(exact),
        negated,
    })
}

fn parse_status_value(val: &str, negated: bool) -> Option<QueryTerm> {
    let status = match val.to_ascii_lowercase().as_str() {
        "unread" | "未讀" => ReadStatusFilter::Unread,
        "reading" | "in_progress" | "閱讀中" => ReadStatusFilter::Reading,
        "finished" | "done" | "read" | "已讀" => ReadStatusFilter::Finished,
        _ => return None,
    };
    Some(QueryTerm::ReadStatus { status, negated })
}

/// Split by whitespace while keeping quoted phrases (`"..."` and `ns:"..."`) intact.
fn tokenize(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;

    for ch in input.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                current.push(ch);
            }
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn unquote(s: &str) -> &str {
    s.strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
        .unwrap_or(s)
}

pub(crate) struct CompiledWhere {
    pub sql: String,
    pub params: Vec<Value>,
}

/// Compile `SearchQuery` into a parameterized `WHERE ...` clause (without leading `WHERE`).
pub(crate) fn compile_where(query: &SearchQuery) -> CompiledWhere {
    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<Value> = Vec::new();

    compile_scope_clause(query.scope, &mut clauses, &mut params);

    for group in &query.or_groups {
        if group.is_empty() {
            continue;
        }
        if group.len() == 1 {
            if let Some(term) = group.first() {
                compile_term(term, &mut clauses, &mut params);
            }
            continue;
        }
        let mut or_parts: Vec<String> = Vec::with_capacity(group.len());
        for term in group {
            compile_term(term, &mut or_parts, &mut params);
        }
        if !or_parts.is_empty() {
            clauses.push(format!("({})", or_parts.join(" OR ")));
        }
    }

    let sql = if clauses.is_empty() {
        "1 = 1".to_string()
    } else {
        clauses.join(" AND ")
    };

    CompiledWhere { sql, params }
}

fn compile_term(term: &QueryTerm, clauses: &mut Vec<String>, params: &mut Vec<Value>) {
    match term {
        QueryTerm::Tag {
            namespace,
            value,
            negated,
        } => compile_tag_term(*namespace, value, *negated, clauses, params),
        QueryTerm::Text { value, negated } => {
            compile_text_term(value, *negated, clauses, params);
        }
        QueryTerm::Rating { op, value, negated } => {
            let sql_op = match op {
                CompareOp::Eq => "=",
                CompareOp::Ge => ">=",
                CompareOp::Gt => ">",
                CompareOp::Le => "<=",
                CompareOp::Lt => "<",
            };
            push_clause(clauses, &format!("(b.rating {sql_op} ?)"), *negated);
            params.push(Value::Integer(i64::from(*value)));
        }
        QueryTerm::Pages { min, max, negated } => {
            let mut parts = Vec::new();
            if let Some(lo) = min {
                parts.push("b.page_count >= ?");
                params.push(Value::Integer(i64::from(*lo)));
            }
            if let Some(hi) = max {
                parts.push("b.page_count <= ?");
                params.push(Value::Integer(i64::from(*hi)));
            }
            if !parts.is_empty() {
                push_clause(clauses, &format!("({})", parts.join(" AND ")), *negated);
            }
        }
        QueryTerm::ReadStatus { status, negated } => {
            let cond = match status {
                ReadStatusFilter::Unread => "(b.last_read_at IS NULL)",
                ReadStatusFilter::Reading => {
                    "(b.last_read_at IS NOT NULL AND (b.page_count = 0 OR b.last_read_page + 1 < b.page_count))"
                }
                ReadStatusFilter::Finished => {
                    "(b.last_read_at IS NOT NULL AND b.page_count > 0 AND b.last_read_page + 1 >= b.page_count)"
                }
            };
            push_clause(clauses, cond, *negated);
        }
        QueryTerm::Format { format, negated } => {
            push_clause(clauses, "(b.file_format = ?)", *negated);
            params.push(Value::Text(format.as_str().to_string()));
        }
    }
}

fn compile_scope_clause(scope: LibraryScope, clauses: &mut Vec<String>, params: &mut Vec<Value>) {
    match scope {
        LibraryScope::All => {}
        LibraryScope::Collection(col_id) => {
            clauses.push(
                "b.id IN (SELECT book_id FROM collection_books WHERE collection_id = ?)"
                    .to_string(),
            );
            params.push(Value::Integer(col_id));
        }
        LibraryScope::RecentRead => clauses.push("b.last_read_at IS NOT NULL".to_string()),
        LibraryScope::UnmatchedMeta => {
            clauses.push("b.metadata_status IN ('unmatched', 'tier0')".to_string());
        }
        LibraryScope::NotFoundOnNhentai => clauses.push("b.nh_not_found = 1".to_string()),
    }
}

fn compile_tag_term(
    namespace: TagNamespace,
    value: &str,
    negated: bool,
    clauses: &mut Vec<String>,
    params: &mut Vec<Value>,
) {
    let op = if negated { "NOT IN" } else { "IN" };
    let like = format!("%{}%", escape_like(value));
    clauses.push(format!(
        "b.id {op} (SELECT bt.book_id FROM book_tags bt \
         JOIN tags t ON t.id = bt.tag_id \
         WHERE t.namespace = ? AND (t.name = ? OR t.name_zh = ? \
         OR t.name LIKE ? ESCAPE '\\' OR t.name_zh LIKE ? ESCAPE '\\'))"
    ));
    params.push(Value::Text(namespace.as_str().to_string()));
    params.push(Value::Text(value.to_string()));
    params.push(Value::Text(value.to_string()));
    params.push(Value::Text(like.clone()));
    params.push(Value::Text(like));
}

fn compile_text_term(
    value: &str,
    negated: bool,
    clauses: &mut Vec<String>,
    params: &mut Vec<Value>,
) {
    let like = format!("%{}%", escape_like(&value.to_ascii_lowercase()));
    if value.chars().count() >= 3 {
        let fts_phrase = format!("\"{}\"", value.replace('"', "\"\""));
        let cond = "(b.id IN (SELECT rowid FROM books_fts WHERE books_fts MATCH ?) \
            OR b.id IN (SELECT bt.book_id FROM book_tags bt \
            JOIN tags t ON t.id = bt.tag_id \
            WHERE t.name LIKE ? ESCAPE '\\' OR t.name_zh LIKE ? ESCAPE '\\'))";
        push_clause(clauses, cond, negated);
        params.push(Value::Text(fts_phrase));
        params.push(Value::Text(like.clone()));
        params.push(Value::Text(like));
        return;
    }

    // Short 1-2 char CJK/ASCII terms cannot use FTS5 trigram -> LIKE fallback.
    let cond = "(b.title LIKE ? ESCAPE '\\' \
        OR b.title_jp LIKE ? ESCAPE '\\' \
        OR b.raw_filename LIKE ? ESCAPE '\\' \
        OR b.id IN (SELECT bt.book_id FROM book_tags bt \
        JOIN tags t ON t.id = bt.tag_id \
        WHERE t.name LIKE ? ESCAPE '\\' OR t.name_zh LIKE ? ESCAPE '\\'))";
    push_clause(clauses, cond, negated);
    for _ in 0..5 {
        params.push(Value::Text(like.clone()));
    }
}

fn push_clause(clauses: &mut Vec<String>, cond: &str, negated: bool) {
    if negated {
        clauses.push(format!("NOT {cond}"));
    } else {
        clauses.push(cond.to_string());
    }
}

pub(crate) fn compile_order_by(sort: SortOrder, dir: SortDirection) -> &'static str {
    match (sort, dir) {
        (SortOrder::ImportedDesc, SortDirection::Desc) => "b.imported_at DESC, b.id DESC",
        (SortOrder::ImportedDesc, SortDirection::Asc) => "b.imported_at ASC, b.id ASC",
        (SortOrder::TitleAsc, SortDirection::Asc) => {
            "CASE WHEN b.raw_filename != '' THEN b.raw_filename ELSE b.title END COLLATE NOCASE ASC, b.id ASC"
        }
        (SortOrder::TitleAsc, SortDirection::Desc) => {
            "CASE WHEN b.raw_filename != '' THEN b.raw_filename ELSE b.title END COLLATE NOCASE DESC, b.id DESC"
        }
        (SortOrder::PageCountDesc, SortDirection::Desc) => "b.page_count DESC, b.id DESC",
        (SortOrder::PageCountDesc, SortDirection::Asc) => "b.page_count ASC, b.id ASC",
        (SortOrder::RatingDesc, SortDirection::Desc) => {
            "b.rating DESC, b.imported_at DESC, b.id DESC"
        }
        (SortOrder::RatingDesc, SortDirection::Asc) => "b.rating ASC, b.imported_at ASC, b.id ASC",
        (SortOrder::LastReadDesc, SortDirection::Desc) => {
            "COALESCE(b.last_read_at, 0) DESC, b.id DESC"
        }
        (SortOrder::LastReadDesc, SortDirection::Asc) => {
            "CASE WHEN b.last_read_at IS NULL THEN 1 ELSE 0 END ASC, b.last_read_at ASC, b.id ASC"
        }
    }
}

pub fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_complex_search_syntax_with_quotes_and_exclusions() {
        let terms = parse_terms(
            r#"純愛 artist:"mizuryu kei" female:眼鏡 -male:yaoi -未譯 parody:"blue archive""#,
        );
        assert_eq!(
            terms,
            vec![
                QueryTerm::Text {
                    value: "純愛".to_string(),
                    negated: false,
                },
                QueryTerm::Tag {
                    namespace: TagNamespace::Artist,
                    value: "mizuryu kei".to_string(),
                    negated: false,
                },
                QueryTerm::Tag {
                    namespace: TagNamespace::Female,
                    value: "眼鏡".to_string(),
                    negated: false,
                },
                QueryTerm::Tag {
                    namespace: TagNamespace::Male,
                    value: "yaoi".to_string(),
                    negated: true,
                },
                QueryTerm::Text {
                    value: "未譯".to_string(),
                    negated: true,
                },
                QueryTerm::Tag {
                    namespace: TagNamespace::Parody,
                    value: "blue archive".to_string(),
                    negated: false,
                },
            ]
        );
    }

    #[test]
    fn parses_or_groups_and_structured_filters() {
        let q = SearchQuery::parse(
            "language:chinese rating:>=4 pages:20..100 status:unread format:dir artist:a OR artist:b",
            LibraryScope::All,
            SortOrder::ImportedDesc,
        );
        assert_eq!(q.or_groups.len(), 6);
        assert_eq!(q.or_groups[5].len(), 2);

        let where_clause = compile_where(&q);
        assert!(where_clause.sql.contains("b.rating >= ?"));
        assert!(
            where_clause
                .sql
                .contains("b.page_count >= ? AND b.page_count <= ?")
        );
        assert!(where_clause.sql.contains("b.last_read_at IS NULL"));
        assert!(where_clause.sql.contains("b.file_format = ?"));
        assert!(where_clause.sql.contains(" OR "));
    }

    #[test]
    fn extracts_removes_and_toggles_filter_chips_cleanly() {
        let raw = r#"language:chinese artist:"a b" OR artist:c -rating:>=4"#;
        let chips = extract_filter_chips(raw);
        assert_eq!(chips.len(), 4);
        assert_eq!(chips[0].label, "語言:chinese");
        assert_eq!(chips[3].label, "排除 評分:>=4");
        assert!(chips[3].negated);

        let after_remove = remove_filter_token(raw, chips[1].token_index);
        assert_eq!(after_remove, "language:chinese artist:c -rating:>=4");

        let after_toggle = toggle_filter_negation(&after_remove, 2);
        assert_eq!(after_toggle, "language:chinese artist:c rating:>=4");
    }

    #[test]
    fn short_cjk_falls_back_to_like_and_long_text_uses_fts5() {
        let short_q = SearchQuery::parse("純愛", LibraryScope::All, SortOrder::ImportedDesc);
        let short_w = compile_where(&short_q);
        assert!(short_w.sql.contains("LIKE"));
        assert!(!short_w.sql.contains("books_fts MATCH"));

        let long_q = SearchQuery::parse("藍檔案", LibraryScope::All, SortOrder::ImportedDesc);
        let long_w = compile_where(&long_q);
        assert!(long_w.sql.contains("books_fts MATCH"));
    }
}
