//! OPDS 1.2 Atom XML catalog feeds for mobile comic/manga readers
//! (Panels, Mihon, Chunky, KyBook, KOReader, etc.).

use crate::http::{HttpResponse, escape_xml, percent_encode_query};
use doujinvault_core::db::Database;
use doujinvault_core::db::query::SearchQuery;
use doujinvault_core::model::{
    BookSummary, LibraryScope, SortDirection, SortOrder, TitleDisplayMode,
};

const OPDS_NAV_MIME: &str =
    "application/atom+xml;profile=opds-catalog;kind=navigation;charset=utf-8";
const OPDS_ACQ_MIME: &str =
    "application/atom+xml;profile=opds-catalog;kind=acquisition;charset=utf-8";
const OPENSEARCH_MIME: &str = "application/opensearchdescription+xml;charset=utf-8";

pub fn render_opds_root() -> HttpResponse {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom" xmlns:opds="http://opds-spec.org/2010/catalog">
  <id>urn:doujinvault:opds:root</id>
  <title>DoujinVault 書庫目錄</title>
  <link rel="self" href="/opds" type="application/atom+xml;profile=opds-catalog;kind=navigation"/>
  <link rel="start" href="/opds" type="application/atom+xml;profile=opds-catalog;kind=navigation"/>
  <link rel="search" href="/opds/opensearch.xml" type="application/opensearchdescription+xml"/>
  <entry>
    <id>urn:doujinvault:opds:all</id>
    <title>全部本子（最新匯入）</title>
    <link rel="subsection" href="/opds/all" type="application/atom+xml;profile=opds-catalog;kind=acquisition"/>
  </entry>
  <entry>
    <id>urn:doujinvault:opds:recent</id>
    <title>最近閱讀</title>
    <link rel="subsection" href="/opds/recent" type="application/atom+xml;profile=opds-catalog;kind=acquisition"/>
  </entry>
</feed>"#;
    HttpResponse::ok(OPDS_NAV_MIME, xml)
}

pub fn render_opensearch_xml() -> HttpResponse {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<OpenSearchDescription xmlns="http://a9.com/-/spec/opensearch/1.1/">
  <ShortName>DoujinVault</ShortName>
  <Description>搜尋 DoujinVault 本地書庫</Description>
  <Url type="application/atom+xml;profile=opds-catalog;kind=acquisition" template="/opds/search?q={searchTerms}"/>
</OpenSearchDescription>"#;
    HttpResponse::ok(OPENSEARCH_MIME, xml)
}

pub fn render_opds_feed(
    db: &Database,
    feed_id: &str,
    title: &str,
    self_href: &str,
    scope: LibraryScope,
    query_text: &str,
    page: usize,
) -> HttpResponse {
    const PER_PAGE: usize = 50;
    let sort = match scope {
        LibraryScope::RecentRead => SortOrder::LastReadDesc,
        _ => SortOrder::ImportedDesc,
    };
    let sq = SearchQuery::parse_with_dir(query_text, scope, sort, SortDirection::Desc);
    let (books, total) = db
        .query_books(&sq, PER_PAGE, page.saturating_mul(PER_PAGE))
        .unwrap_or_default();

    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<feed xmlns=\"http://www.w3.org/2005/Atom\" xmlns:opds=\"http://opds-spec.org/2010/catalog\" xmlns:pse=\"http://vaemendis.net/opds-pse/ns\">\n\
  <id>{}</id>\n\
  <title>{}</title>\n\
  <link rel=\"self\" href=\"{}\" type=\"application/atom+xml;profile=opds-catalog;kind=acquisition\"/>\n\
  <link rel=\"start\" href=\"/opds\" type=\"application/atom+xml;profile=opds-catalog;kind=navigation\"/>\n\
  <link rel=\"search\" href=\"/opds/opensearch.xml\" type=\"application/opensearchdescription+xml\"/>\n",
        escape_xml(feed_id),
        escape_xml(title),
        escape_xml(self_href),
    );

    if (page + 1) * PER_PAGE < total {
        let sep = if self_href.contains('?') { '&' } else { '?' };
        let next_href = format!("{self_href}{sep}page={}", page + 1);
        xml.push_str(&format!(
            "  <link rel=\"next\" href=\"{}\" type=\"application/atom+xml;profile=opds-catalog;kind=acquisition\"/>\n",
            escape_xml(&next_href)
        ));
    }

    let title_mode = db
        .load_settings()
        .map(|s| s.title_display_mode)
        .unwrap_or_default();
    for book in &books {
        append_book_entry(&mut xml, book, title_mode);
    }
    xml.push_str("</feed>");
    HttpResponse::ok(OPDS_ACQ_MIME, xml)
}

fn append_book_entry(xml: &mut String, book: &BookSummary, title_mode: TitleDisplayMode) {
    let title = escape_xml(book.display_title(title_mode));
    let summary = escape_xml(&format!(
        "{} · {} 頁 · 評分 {}/5",
        book.file_format.display_badge(),
        book.page_count,
        book.rating
    ));
    let id = book.id;
    let pages = book.page_count.max(1);
    xml.push_str(&format!(
        "  <entry>\n\
    <id>urn:doujinvault:book:{id}</id>\n\
    <title>{title}</title>\n\
    <summary>{summary}</summary>\n\
    <link rel=\"http://opds-spec.org/image/thumbnail\" href=\"/img/thumb/{id}\" type=\"image/webp\"/>\n\
    <link rel=\"http://opds-spec.org/image\" href=\"/img/page/{id}/0\" type=\"image/jpeg\"/>\n\
    <link rel=\"http://vaemendis.net/opds-pse/stream\" href=\"/img/page/{id}/{{pageNumber}}\" type=\"image/jpeg\" pse:count=\"{pages}\"/>\n\
    <link rel=\"alternate\" href=\"/book/{id}\" type=\"text/html\"/>\n\
  </entry>\n"
    ));
}

pub fn render_opds_search(db: &Database, query_text: &str, page: usize) -> HttpResponse {
    let self_href = format!("/opds/search?q={}", percent_encode_query(query_text));
    render_opds_feed(
        db,
        "urn:doujinvault:opds:search",
        &format!("搜尋：{query_text}"),
        &self_href,
        LibraryScope::All,
        query_text,
        page,
    )
}
