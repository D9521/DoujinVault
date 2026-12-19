//! Three-tier metadata engine:
//! - Tier 0: Zero-latency local doujinshi filename & EPUB OPF parser
//! - Tier 1: Offline batch matcher against E-Hentai `api_dump.sqlite`
//! - Tier 2: On-demand single-book fetcher (nhentai / E-Hentai URL or 6-digit code)
//! - Localization: EhTagTranslation `db.text.json` loader

pub mod batch_matcher;
pub mod editor;
pub mod eh_translation;
pub mod filename_parser;
pub mod offline_db;
pub mod online_fetcher;
pub mod proxy;
