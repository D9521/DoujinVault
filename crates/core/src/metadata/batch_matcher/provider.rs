//! `BatchMetadataProvider` trait and live HTTP provider with reusable `ureq::Agent`.

use super::ResolvedBookQuery;
use crate::db::UnmatchedBookRow;
use crate::error::MetadataError;
use crate::metadata::filename_parser::normalize_title;
use crate::metadata::online_fetcher::{
    ArtistAliasMap, CoverFingerprint, EhLinkLookup, FetchedMetadata, MatchContext,
    OnlineFetchConfig, build_agent, fetch_ehentai_gdata, lookup_ehentai_links_with_agent,
    score_candidate_detailed, search_by_cover_saucenao_with_agent, smart_search_nhentai_with_agent,
    sort_candidates_prefer_hanzi, verify_candidates_visually,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, RwLock};

/// Abstraction over live network fetchers so batch degradation & fallback logic can be
/// exhaustively unit-tested offline without hitting real servers.
pub trait BatchMetadataProvider {
    fn search_nhentai(
        &self,
        title: &str,
        artists: &[String],
        local_pages: u32,
        local_lang: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<FetchedMetadata>, MetadataError>;

    fn search_ehentai(
        &self,
        title: &str,
        cover_sha1: &str,
        local_pages: u32,
        artists: &[String],
        local_lang: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<FetchedMetadata>, MetadataError>;

    /// Cover-aware nhentai search (default delegates to `search_nhentai` for mock providers).
    fn search_nhentai_for_book(
        &self,
        _book: &UnmatchedBookRow,
        prof: &ResolvedBookQuery,
        local_pages: u32,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<FetchedMetadata>, MetadataError> {
        self.search_nhentai(
            &prof.title,
            &prof.artists,
            local_pages,
            &prof.language_badge,
            cancel,
        )
    }

    /// Cover-aware E-Hentai search (default delegates to `search_ehentai` for mock providers).
    fn search_ehentai_for_book(
        &self,
        book: &UnmatchedBookRow,
        prof: &ResolvedBookQuery,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<FetchedMetadata>, MetadataError> {
        self.search_ehentai(
            &prof.title,
            &book.cover_sha1,
            book.page_count,
            &prof.artists,
            &prof.language_badge,
            cancel,
        )
    }

    /// Optional cover reverse-image rescue (e.g. SauceNAO when configured).
    fn search_cover_rescue(
        &self,
        _book: &UnmatchedBookRow,
        _prof: &ResolvedBookQuery,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<FetchedMetadata>, MetadataError> {
        Ok(Vec::new())
    }

    /// Feed a newly matched book's artist/group tags into the live alias table.
    fn learn_aliases_from_match(&self, _local_artists: &[String], _matched: &FetchedMetadata) {}

    /// Optional batch E-Hentai lookup optimization (collect links for a window of books and
    /// hydrate up to 25 galleries in a single `api.e-hentai.org/api.php` POST).
    fn supports_ehentai_gdata_batching(&self) -> bool {
        false
    }

    fn search_ehentai_window(
        &self,
        books: &[(UnmatchedBookRow, ResolvedBookQuery)],
        cancel: Option<&AtomicBool>,
        on_book_step: &mut dyn FnMut(usize),
    ) -> Vec<Result<Vec<FetchedMetadata>, MetadataError>> {
        books
            .iter()
            .enumerate()
            .map(|(offset, (book, prof))| {
                on_book_step(offset + 1);
                self.search_ehentai(
                    &prof.title,
                    &book.cover_sha1,
                    book.page_count,
                    &prof.artists,
                    &prof.language_badge,
                    cancel,
                )
            })
            .collect()
    }
}

pub struct LiveMetadataProvider<'a> {
    cfg: &'a OnlineFetchConfig,
    aliases: RwLock<ArtistAliasMap>,
    thumbs_dir: Option<PathBuf>,
    agent: OnceLock<Result<ureq::Agent, String>>,
}

impl<'a> LiveMetadataProvider<'a> {
    pub fn new(cfg: &'a OnlineFetchConfig) -> Self {
        Self {
            cfg,
            aliases: RwLock::new(ArtistAliasMap::default()),
            thumbs_dir: None,
            agent: OnceLock::new(),
        }
    }

    pub fn with_aliases(cfg: &'a OnlineFetchConfig, aliases: ArtistAliasMap) -> Self {
        Self {
            cfg,
            aliases: RwLock::new(aliases),
            thumbs_dir: None,
            agent: OnceLock::new(),
        }
    }

    pub fn with_thumbs_dir(mut self, thumbs_dir: PathBuf) -> Self {
        self.thumbs_dir = Some(thumbs_dir);
        self
    }

    fn cover_path_for_book(&self, book: &UnmatchedBookRow) -> Option<PathBuf> {
        let dir = self.thumbs_dir.as_ref()?;
        let rel = book.thumb_rel_path.trim();
        if rel.is_empty() {
            return None;
        }
        let full = dir.join(rel);
        full.is_file().then_some(full)
    }

    fn cover_fingerprint_for_book(&self, book: &UnmatchedBookRow) -> Option<CoverFingerprint> {
        let path = self.cover_path_for_book(book)?;
        CoverFingerprint::from_file(&path)
    }

    fn snapshot_aliases(&self) -> ArtistAliasMap {
        self.aliases
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn get_agent(&self) -> Result<&ureq::Agent, MetadataError> {
        let cached = self
            .agent
            .get_or_init(|| build_agent(self.cfg).map_err(|e| e.to_string()));
        match cached {
            Ok(agent) => Ok(agent),
            Err(msg) => Err(MetadataError::Http(msg.clone())),
        }
    }
}

impl BatchMetadataProvider for LiveMetadataProvider<'_> {
    fn search_nhentai(
        &self,
        title: &str,
        artists: &[String],
        local_pages: u32,
        local_lang: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<FetchedMetadata>, MetadataError> {
        let agent = self.get_agent()?;
        let aliases = self.snapshot_aliases();
        smart_search_nhentai_with_agent(
            agent,
            title,
            artists,
            local_pages,
            local_lang,
            Some(&aliases),
            None,
            self.cfg,
            cancel,
            1,
        )
    }

    fn search_nhentai_for_book(
        &self,
        book: &UnmatchedBookRow,
        prof: &ResolvedBookQuery,
        local_pages: u32,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<FetchedMetadata>, MetadataError> {
        let agent = self.get_agent()?;
        let aliases = self.snapshot_aliases();
        let cover_fp = self.cover_fingerprint_for_book(book);
        smart_search_nhentai_with_agent(
            agent,
            &prof.title,
            &prof.artists,
            local_pages,
            &prof.language_badge,
            Some(&aliases),
            cover_fp.as_ref(),
            self.cfg,
            cancel,
            1,
        )
    }

    fn search_ehentai(
        &self,
        title: &str,
        cover_sha1: &str,
        local_pages: u32,
        artists: &[String],
        local_lang: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<FetchedMetadata>, MetadataError> {
        self.search_ehentai_internal(
            title,
            cover_sha1,
            local_pages,
            artists,
            local_lang,
            None,
            cancel,
        )
    }

    fn search_ehentai_for_book(
        &self,
        book: &UnmatchedBookRow,
        prof: &ResolvedBookQuery,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<FetchedMetadata>, MetadataError> {
        let cover_fp = self.cover_fingerprint_for_book(book);
        self.search_ehentai_internal(
            &prof.title,
            &book.cover_sha1,
            book.page_count,
            &prof.artists,
            &prof.language_badge,
            cover_fp.as_ref(),
            cancel,
        )
    }

    fn search_cover_rescue(
        &self,
        book: &UnmatchedBookRow,
        prof: &ResolvedBookQuery,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<FetchedMetadata>, MetadataError> {
        if self.cfg.saucenao_api_key.is_none() {
            return Ok(Vec::new());
        }
        let Some(cover_path) = self.cover_path_for_book(book) else {
            return Ok(Vec::new());
        };
        let agent = self.get_agent()?;
        let aliases = self.snapshot_aliases();
        search_by_cover_saucenao_with_agent(
            agent,
            &cover_path,
            book.page_count,
            &prof.language_badge,
            Some(&aliases),
            self.cfg,
            cancel,
        )
    }

    fn learn_aliases_from_match(&self, local_artists: &[String], matched: &FetchedMetadata) {
        let mut guard = self.aliases.write().unwrap_or_else(|e| e.into_inner());
        guard.record_match_aliases(local_artists, &matched.tags);
    }

    fn supports_ehentai_gdata_batching(&self) -> bool {
        true
    }

    fn search_ehentai_window(
        &self,
        books: &[(UnmatchedBookRow, ResolvedBookQuery)],
        cancel: Option<&AtomicBool>,
        on_book_step: &mut dyn FnMut(usize),
    ) -> Vec<Result<Vec<FetchedMetadata>, MetadataError>> {
        let agent = match self.get_agent() {
            Ok(a) => a,
            Err(e) => {
                let msg = e.to_string();
                return (0..books.len())
                    .map(|_| Err(MetadataError::Http(msg.clone())))
                    .collect();
            }
        };

        let discovered =
            collect_window_links(agent, books, self.cfg.interval_preset, cancel, on_book_step);
        if discovered.combined_pairs.is_empty() {
            return discovered
                .per_book_links
                .into_iter()
                .map(|r| r.map(|_| Vec::new()))
                .collect();
        }

        let by_url = match fetch_ehentai_gdata(
            agent,
            &discovered.combined_pairs,
            self.cfg.interval_preset,
            cancel,
        ) {
            Ok(list) => list
                .into_iter()
                .map(|m| (m.source_url.clone(), m))
                .collect::<HashMap<_, _>>(),
            Err(e) => return map_gdata_window_error(discovered.per_book_links, &e),
        };

        score_window_candidates(
            agent,
            self.thumbs_dir.as_deref(),
            books,
            discovered.per_book_links,
            &by_url,
            cancel,
        )
    }
}

impl LiveMetadataProvider<'_> {
    #[allow(clippy::too_many_arguments)]
    fn search_ehentai_internal(
        &self,
        title: &str,
        cover_sha1: &str,
        local_pages: u32,
        artists: &[String],
        local_lang: &str,
        local_cover: Option<&CoverFingerprint>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<FetchedMetadata>, MetadataError> {
        let agent = self.get_agent()?;
        let lookup = lookup_ehentai_links_with_agent(
            agent,
            title,
            cover_sha1,
            artists,
            self.cfg.interval_preset,
            cancel,
        )?;
        if lookup.pairs.is_empty() {
            return Ok(Vec::new());
        }
        let mut list = fetch_ehentai_gdata(agent, &lookup.pairs, self.cfg.interval_preset, cancel)?;
        let local_norm = normalize_title(title);
        let score_ctx = MatchContext {
            local_title_norm: &local_norm,
            local_pages,
            local_artists: artists,
            local_lang,
            hash_matched: lookup.hash_matched,
        };
        for item in &mut list {
            item.confidence = score_candidate_detailed(item, &score_ctx);
        }
        if let Some(fp) = local_cover
            && !lookup.hash_matched
            && !list.iter().any(|c| c.confidence >= 78)
        {
            verify_candidates_visually(agent, fp, &mut list, local_pages, local_lang, cancel);
        }
        sort_candidates_prefer_hanzi(&mut list, local_lang);
        list.truncate(3);
        Ok(list)
    }
}

struct EhWindowDiscovery {
    per_book_links: Vec<Result<EhLinkLookup, MetadataError>>,
    combined_pairs: Vec<(u64, String)>,
}

fn collect_window_links(
    agent: &ureq::Agent,
    books: &[(UnmatchedBookRow, ResolvedBookQuery)],
    preset: crate::model::BatchIntervalPreset,
    cancel: Option<&AtomicBool>,
    on_book_step: &mut dyn FnMut(usize),
) -> EhWindowDiscovery {
    let mut per_book_links = Vec::with_capacity(books.len());
    let mut combined_pairs = Vec::new();
    let mut seen_gids = HashSet::new();

    for (offset, (book, prof)) in books.iter().enumerate() {
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            per_book_links.push(Err(MetadataError::Cancelled));
            continue;
        }
        on_book_step(offset + 1);
        let res = lookup_ehentai_links_with_agent(
            agent,
            &prof.title,
            &book.cover_sha1,
            &prof.artists,
            preset,
            cancel,
        );
        if let Ok(ref lookup) = res {
            for pair in &lookup.pairs {
                if seen_gids.insert(pair.0) {
                    combined_pairs.push(pair.clone());
                }
            }
        }
        per_book_links.push(res);
    }

    EhWindowDiscovery {
        per_book_links,
        combined_pairs,
    }
}

fn map_gdata_window_error(
    per_book_links: Vec<Result<EhLinkLookup, MetadataError>>,
    err: &MetadataError,
) -> Vec<Result<Vec<FetchedMetadata>, MetadataError>> {
    let msg = err.to_string();
    per_book_links
        .into_iter()
        .map(|r| match r {
            Err(orig) => Err(orig),
            Ok(lookup) if lookup.pairs.is_empty() => Ok(Vec::new()),
            Ok(_) => Err(match err {
                MetadataError::Cancelled => MetadataError::Cancelled,
                MetadataError::RateLimited(_) => MetadataError::RateLimited(msg.clone()),
                _ => MetadataError::Http(msg.clone()),
            }),
        })
        .collect()
}

fn score_window_candidates(
    agent: &ureq::Agent,
    thumbs_dir: Option<&std::path::Path>,
    books: &[(UnmatchedBookRow, ResolvedBookQuery)],
    per_book_links: Vec<Result<EhLinkLookup, MetadataError>>,
    by_url: &HashMap<String, FetchedMetadata>,
    cancel: Option<&AtomicBool>,
) -> Vec<Result<Vec<FetchedMetadata>, MetadataError>> {
    books
        .iter()
        .zip(per_book_links)
        .map(|((book, prof), link_res)| {
            let lookup = link_res?;
            let ctx = MatchContext {
                local_title_norm: &prof.title_norm,
                local_pages: book.page_count,
                local_artists: &prof.artists,
                local_lang: &prof.language_badge,
                hash_matched: lookup.hash_matched,
            };
            let mut cands: Vec<FetchedMetadata> = lookup
                .pairs
                .iter()
                .filter_map(|(gid, tok)| {
                    let url = format!("https://e-hentai.org/g/{gid}/{tok}/");
                    by_url.get(&url).cloned()
                })
                .map(|mut m| {
                    m.confidence = score_candidate_detailed(&m, &ctx);
                    m
                })
                .collect();
            if !lookup.hash_matched
                && !cands.iter().any(|c| c.confidence >= 78)
                && let Some(dir) = thumbs_dir
                && !book.thumb_rel_path.trim().is_empty()
                && let Some(fp) = CoverFingerprint::from_file(&dir.join(&book.thumb_rel_path))
            {
                verify_candidates_visually(
                    agent,
                    &fp,
                    &mut cands,
                    book.page_count,
                    &prof.language_badge,
                    cancel,
                );
            }
            sort_candidates_prefer_hanzi(&mut cands, &prof.language_badge);
            cands.truncate(3);
            Ok(cands)
        })
        .collect()
}
