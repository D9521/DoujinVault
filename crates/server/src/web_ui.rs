//! Mobile-friendly dark HTML/CSS Web UI for LAN browsing and reading (zero external CDNs).

use crate::http::{HttpResponse, escape_html, percent_encode_query};
use doujinvault_core::db::Database;
use doujinvault_core::db::query::SearchQuery;
use doujinvault_core::model::{LibraryScope, SortDirection, SortOrder};

const BASE_CSS: &str = r#"
:root{color-scheme:dark;--bg:#111116;--card:#1b1b24;--border:#2d2d3a;--fg:#f1f1f5;--muted:#9a9ab0;--accent:#e04868;}
*{box-sizing:border-box;margin:0;padding:0}
body{background:var(--bg);color:var(--fg);font-family:system-ui,-apple-system,Segoe UI,sans-serif;line-height:1.45}
a{color:inherit;text-decoration:none}
.bar{position:sticky;top:0;z-index:10;background:#16161ef2;border-bottom:1px solid var(--border);padding:12px 16px;display:flex;gap:10px;align-items:center;flex-wrap:wrap}
.brand{font-weight:800;color:var(--accent);font-size:18px;margin-right:6px}
.search{flex:1;min-width:180px;display:flex;gap:6px}
input[type=text],input[type=password]{flex:1;background:#0e0e13;border:1px solid var(--border);color:var(--fg);padding:8px 12px;border-radius:8px;font-size:15px}
.btn{background:var(--accent);color:#fff;border:none;padding:8px 14px;border-radius:8px;font-weight:700;cursor:pointer;font-size:14px;display:inline-flex;align-items:center;justify-content:center}
.btn-ghost{background:var(--card);border:1px solid var(--border);color:var(--fg)}
.wrap{max-width:1280px;margin:0 auto;padding:16px}
.grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(152px,1fr));gap:14px}
.card{background:var(--card);border:1px solid var(--border);border-radius:10px;overflow:hidden;display:flex;flex-direction:column}
.thumb{width:100%;aspect-ratio:5/7;object-fit:cover;background:#0c0c10;display:block}
.meta{padding:8px 10px;font-size:13px}
.title{font-weight:600;display:-webkit-box;-webkit-line-clamp:2;-webkit-box-orient:vertical;overflow:hidden}
.sub{color:var(--muted);font-size:12px;margin-top:4px;display:flex;justify-content:space-between}
.pager{display:flex;gap:10px;justify-content:center;align-items:center;margin:22px 0}
.detail{display:grid;grid-template-columns:260px 1fr;gap:20px}
@media(max-width:700px){.detail{grid-template-columns:1fr}}
.tags{display:flex;flex-wrap:wrap;gap:6px;margin-top:12px}
.tag{background:#242432;border:1px solid var(--border);padding:4px 9px;border-radius:99px;font-size:12px;color:#d6d6e6}
.reader{background:#09090c;min-height:100vh;display:flex;flex-direction:column;align-items:center}
.reader-top{width:100%;padding:10px 14px;background:#14141ceb;border-bottom:1px solid var(--border);display:flex;gap:10px;align-items:center;justify-content:space-between;position:sticky;top:0;z-index:10}
.page-img{max-width:100%;max-height:calc(100vh - 60px);object-fit:contain;display:block;margin:0 auto;user-select:none}
.strip-img{max-width:100%;width:min(100%,980px);height:auto;display:block;margin:0 auto 4px}
.login-box{max-width:380px;margin:14vh auto;background:var(--card);border:1px solid var(--border);border-radius:14px;padding:24px;display:flex;flex-direction:column;gap:14px}
.err{color:#ff8ea3;font-size:13px}
"#;

pub fn render_login_page(error_msg: Option<&str>) -> HttpResponse {
    let err_html = error_msg
        .map(|m| format!("<p class=\"err\">{}</p>", escape_html(m)))
        .unwrap_or_default();
    let html = format!(
        "<!DOCTYPE html><html lang=\"zh-Hant\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>DoujinVault 區網閱讀 — 驗證</title><style>{BASE_CSS}</style></head><body>\
<form class=\"login-box\" method=\"POST\" action=\"/login\">\
<h2 style=\"color:var(--accent)\">DoujinVault 區網閱讀</h2>\
<p style=\"color:var(--muted);font-size:14px\">請輸入桌面端設定中顯示的存取密碼（Token）。</p>\
{err_html}\
<input type=\"password\" name=\"token\" placeholder=\"存取密碼\" required autofocus>\
<button class=\"btn\" type=\"submit\">登入書庫</button>\
</form></body></html>"
    );
    HttpResponse::ok("text/html; charset=utf-8", html)
}

pub fn render_library_page(db: &Database, query_text: &str, page: usize) -> HttpResponse {
    const PER_PAGE: usize = 36;
    let sq = SearchQuery::parse_with_dir(
        query_text,
        LibraryScope::All,
        SortOrder::ImportedDesc,
        SortDirection::Desc,
    );
    let offset = page.saturating_mul(PER_PAGE);
    let (books, total) = db.query_books(&sq, PER_PAGE, offset).unwrap_or_default();
    let total_pages = total.div_ceil(PER_PAGE).max(1);
    let title_mode = db
        .load_settings()
        .map(|s| s.title_display_mode)
        .unwrap_or_default();
    let mut cards = String::new();
    for b in &books {
        let title = escape_html(b.display_title(title_mode));
        let fmt = escape_html(b.file_format.display_badge());
        let rating = if b.rating > 0 {
            format!("★{}", b.rating)
        } else {
            String::new()
        };
        cards.push_str(&format!(
            "<a class=\"card\" href=\"/book/{id}\">\
<img class=\"thumb\" loading=\"lazy\" src=\"/img/thumb/{id}\" alt=\"{title}\">\
<div class=\"meta\"><div class=\"title\">{title}</div>\
<div class=\"sub\"><span>{fmt} · {pages}P</span><span>{rating}</span></div></div></a>",
            id = b.id,
            pages = b.page_count
        ));
    }
    if books.is_empty() {
        cards.push_str("<p style=\"color:var(--muted);padding:24px 0\">找不到符合條件的書籍。</p>");
    }

    let q_enc = percent_encode_query(query_text);
    let prev_link = if page > 0 {
        format!(
            "<a class=\"btn btn-ghost\" href=\"/?q={q_enc}&page={}\">‹ 上一頁</a>",
            page - 1
        )
    } else {
        String::new()
    };
    let next_link = if page + 1 < total_pages {
        format!(
            "<a class=\"btn btn-ghost\" href=\"/?q={q_enc}&page={}\">下一頁 ›</a>",
            page + 1
        )
    } else {
        String::new()
    };

    let html = format!(
        "<!DOCTYPE html><html lang=\"zh-Hant\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>DoujinVault 區網書庫</title><style>{BASE_CSS}</style></head><body>\
<header class=\"bar\"><a class=\"brand\" href=\"/\">DoujinVault</a>\
<form class=\"search\" method=\"GET\" action=\"/\">\
<input type=\"text\" name=\"q\" value=\"{q_val}\" placeholder=\"搜尋標題、作者、標籤...\">\
<button class=\"btn\" type=\"submit\">搜尋</button></form>\
<a class=\"btn btn-ghost\" href=\"/opds\">OPDS</a>\
<a class=\"btn btn-ghost\" href=\"/logout\">登出</a></header>\
<main class=\"wrap\">\
<p style=\"color:var(--muted);font-size:13px;margin-bottom:12px\">共 {total} 本（第 {cur_p} / {total_pages} 頁）</p>\
<div class=\"grid\">{cards}</div>\
<div class=\"pager\">{prev_link}<span>第 {cur_p} / {total_pages} 頁</span>{next_link}</div>\
</main></body></html>",
        q_val = escape_html(query_text),
        cur_p = page + 1
    );
    HttpResponse::ok("text/html; charset=utf-8", html)
}

pub fn render_book_detail_page(db: &Database, book_id: i64) -> HttpResponse {
    let Ok(detail) = db.get_book_detail(book_id) else {
        return HttpResponse::not_found();
    };
    let title_mode = db
        .load_settings()
        .map(|s| s.title_display_mode)
        .unwrap_or_default();
    let (primary_title, secondary_title) = detail.display_titles(title_mode);
    let title = escape_html(&primary_title);
    let title_jp = if !secondary_title.is_empty() && secondary_title != primary_title {
        format!(
            "<p style=\"color:var(--muted);margin-top:4px\">{}</p>",
            escape_html(&secondary_title)
        )
    } else {
        String::new()
    };
    let mut tags_html = String::new();
    for t in &detail.tags {
        let label = if t.name_zh.is_empty() {
            &t.name
        } else {
            &t.name_zh
        };
        let q = percent_encode_query(&format!("{}:{}", t.namespace.as_str(), t.name));
        tags_html.push_str(&format!(
            "<a class=\"tag\" href=\"/?q={q}\">{}: {}</a>",
            escape_html(t.namespace.as_str()),
            escape_html(label)
        ));
    }
    let start_page =
        (detail.last_read_page as usize).min(detail.page_count.saturating_sub(1) as usize);
    let resume_label = if start_page > 0 {
        format!("繼續閱讀（第 {} 頁）", start_page + 1)
    } else {
        "開始閱讀".to_string()
    };

    let html = format!(
        "<!DOCTYPE html><html lang=\"zh-Hant\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>{title} — DoujinVault</title><style>{BASE_CSS}</style></head><body>\
<header class=\"bar\"><a class=\"btn btn-ghost\" href=\"/\">‹ 返回書庫</a>\
<span class=\"brand\" style=\"font-size:15px\">{title}</span></header>\
<main class=\"wrap\"><div class=\"detail\">\
<div><img class=\"thumb\" style=\"border-radius:10px\" src=\"/img/thumb/{id}\" alt=\"{title}\"></div>\
<div><h1 style=\"font-size:20px\">{title}</h1>{title_jp}\
<p style=\"color:var(--muted);margin:10px 0\">{fmt} · 共 {pages} 頁 · 評分 {rating}/5</p>\
<div style=\"display:flex;gap:10px;flex-wrap:wrap;margin:14px 0\">\
<a class=\"btn\" href=\"/read/{id}/{start_page}\">{resume_label}</a>\
<a class=\"btn btn-ghost\" href=\"/read/{id}/{start_page}?mode=strip\">條漫連續閱讀</a>\
</div><div class=\"tags\">{tags_html}</div></div></div></main></body></html>",
        id = detail.id,
        fmt = escape_html(detail.file_format.display_badge()),
        pages = detail.page_count,
        rating = detail.rating
    );
    HttpResponse::ok("text/html; charset=utf-8", html)
}

pub fn render_reader_page(
    db: &Database,
    book_id: i64,
    page: usize,
    strip_mode: bool,
) -> HttpResponse {
    let Ok(detail) = db.get_book_detail(book_id) else {
        return HttpResponse::not_found();
    };
    let total = (detail.page_count as usize).max(1);
    let cur = page.min(total - 1);
    let title_mode = db
        .load_settings()
        .map(|s| s.title_display_mode)
        .unwrap_or_default();
    let title = escape_html(detail.display_title(title_mode));

    if strip_mode {
        let mut imgs = String::new();
        for p in 0..total {
            imgs.push_str(&format!(
                "<img class=\"strip-img\" loading=\"lazy\" src=\"/img/page/{book_id}/{p}\" alt=\"Page {}\">",
                p + 1
            ));
        }
        let html = format!(
            "<!DOCTYPE html><html lang=\"zh-Hant\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>{title}（條漫）</title><style>{BASE_CSS}</style></head><body class=\"reader\">\
<div class=\"reader-top\"><a class=\"btn btn-ghost\" href=\"/book/{book_id}\">‹ 詳情</a>\
<span style=\"font-size:13px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap\">{title} ({total}P)</span>\
<a class=\"btn btn-ghost\" href=\"/read/{book_id}/0\">單頁模式</a></div>\
<div style=\"width:100%;padding:8px 0\">{imgs}</div></body></html>"
        );
        return HttpResponse::ok("text/html; charset=utf-8", html);
    }

    let prev_url = if cur > 0 {
        format!("/read/{book_id}/{}", cur - 1)
    } else {
        String::new()
    };
    let next_url = if cur + 1 < total {
        format!("/read/{book_id}/{}", cur + 1)
    } else {
        String::new()
    };
    let prev_btn = if !prev_url.is_empty() {
        format!("<a class=\"btn btn-ghost\" href=\"{prev_url}\">‹ 上一頁</a>")
    } else {
        "<span class=\"btn btn-ghost\" style=\"opacity:.4\">‹ 上一頁</span>".to_string()
    };
    let next_btn = if !next_url.is_empty() {
        format!("<a class=\"btn\" href=\"{next_url}\">下一頁 ›</a>")
    } else {
        "<span class=\"btn btn-ghost\" style=\"opacity:.4\">已到末頁</span>".to_string()
    };

    let html = format!(
        "<!DOCTYPE html><html lang=\"zh-Hant\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>{title} ({cur1}/{total})</title><style>{BASE_CSS}</style></head><body class=\"reader\">\
<div class=\"reader-top\">\
<div style=\"display:flex;gap:8px;align-items:center\">\
<a class=\"btn btn-ghost\" href=\"/book/{book_id}\">‹ 詳情</a>\
<a class=\"btn btn-ghost\" href=\"/read/{book_id}/{cur}?mode=strip\">條漫</a></div>\
<span style=\"font-size:13px;font-weight:700\">{cur1} / {total}</span>\
<div style=\"display:flex;gap:8px\">{prev_btn}{next_btn}</div></div>\
<div style=\"flex:1;width:100%;display:flex;align-items:center;justify-content:center;cursor:pointer\" id=\"stage\">\
<img class=\"page-img\" src=\"/img/page/{book_id}/{cur}\" alt=\"Page {cur1}\"></div>\
<script>\
const prev={prev_js},next={next_js};\
document.getElementById('stage').addEventListener('click',e=>{{const r=e.clientX/window.innerWidth;if(r<0.35&&prev)location.href=prev;else if(r>0.65&&next)location.href=next;}});\
document.addEventListener('keydown',e=>{{if((e.key==='ArrowLeft'||e.key==='a')&&prev)location.href=prev;if((e.key==='ArrowRight'||e.key==='d'||e.key===' ')&&next)location.href=next;}});\
</script></body></html>",
        cur1 = cur + 1,
        prev_js = if prev_url.is_empty() {
            "''".to_string()
        } else {
            format!("'{prev_url}'")
        },
        next_js = if next_url.is_empty() {
            "''".to_string()
        } else {
            format!("'{next_url}'")
        }
    );
    HttpResponse::ok("text/html; charset=utf-8", html)
}
