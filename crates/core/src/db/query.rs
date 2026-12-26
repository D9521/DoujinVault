//! Search syntax parser (`artist:foo female:眼鏡 -male:yaoi "exact phrase"`) and
//! parameterized SQL compiler supporting FTS5 trigram + short CJK `LIKE` fallback.

use crate::model::{LibraryScope, SortOrder, TagNamespace};
use rusqlite::types::Value;

const MAX_QUERY_TERMS: usize = 32;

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
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchQuery {
    pub terms: Vec<QueryTerm>,
    pub scope: LibraryScope,
    pub sort: SortOrder,
}

impl SearchQuery {
    pub fn parse(input: &str, scope: LibraryScope, sort: SortOrder) -> Self {
        Self {
            terms: parse_terms(input),
            scope,
            sort,
        }
    }
}

/// Tokenize and parse a search string into typed `QueryTerm` AST nodes.
pub fn parse_terms(input: &str) -> Vec<QueryTerm> {
    let raw_tokens = tokenize(input);
    let mut terms = Vec::with_capacity(raw_tokens.len());

    for raw in raw_tokens {
        if terms.len() >= MAX_QUERY_TERMS {
            break;
        }
        if raw.is_empty() {
            continue;
        }
        let (negated, rest) = if let Some(stripped) = raw.strip_prefix('-') {
            (true, stripped)
        } else {
            (false, raw.as_str())
        };
        if rest.is_empty() {
            continue;
        }

        if let Some((ns_raw, val_raw)) = rest.split_once(':')
            && let Some(namespace) = TagNamespace::from_str_loose(ns_raw)
        {
            let value = unquote(val_raw).trim().to_ascii_lowercase();
            if !value.is_empty() {
                terms.push(QueryTerm::Tag {
                    namespace,
                    value,
                    negated,
                });
                continue;
            }
        }

        let value = unquote(rest).trim().to_string();
        if !value.is_empty() {
            terms.push(QueryTerm::Text { value, negated });
        }
    }

    terms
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

    for term in query.terms.iter().take(MAX_QUERY_TERMS) {
        match term {
            QueryTerm::Tag {
                namespace,
                value,
                negated,
            } => compile_tag_term(*namespace, value, *negated, &mut clauses, &mut params),
            QueryTerm::Text { value, negated } => {
                compile_text_term(value, *negated, &mut clauses, &mut params);
            }
        }
    }

    let sql = if clauses.is_empty() {
        "1 = 1".to_string()
    } else {
        clauses.join(" AND ")
    };

    CompiledWhere { sql, params }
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

pub(crate) fn compile_order_by(sort: SortOrder) -> &'static str {
    match sort {
        SortOrder::ImportedDesc => "b.imported_at DESC, b.id DESC",
        SortOrder::TitleAsc => "b.title COLLATE NOCASE ASC, b.id ASC",
        SortOrder::PageCountDesc => "b.page_count DESC, b.id DESC",
        SortOrder::RatingDesc => "b.rating DESC, b.imported_at DESC, b.id DESC",
        SortOrder::LastReadDesc => "COALESCE(b.last_read_at, 0) DESC, b.id DESC",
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
