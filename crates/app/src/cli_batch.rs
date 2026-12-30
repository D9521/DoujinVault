//! Headless CLI batch metadata matching runner (`--batch-match-limit`).

use doujinvault_core::db::Database;
use doujinvault_core::metadata::batch_matcher::{
    BatchMode, BatchRunOptions, LiveMetadataProvider, run_online_batch_match_with_options,
};
use doujinvault_core::metadata::eh_translation::load_eh_translation_file;
use doujinvault_core::metadata::online_fetcher::OnlineFetchConfig;
use doujinvault_core::scanner::resolve_data_dir;
use std::path::{Path, PathBuf};

pub fn run_headless_batch_match(
    limit: usize,
    retry_not_found: bool,
    out_path: Option<&Path>,
) -> anyhow::Result<()> {
    let data_dir = resolve_data_dir();
    let db_path = data_dir.join("doujinvault.sqlite");
    let thumbs_dir = data_dir.join("thumbs");
    let log_path = data_dir.join("batch_match.log");
    let mut db = Database::open(&db_path)?;
    let settings = db.load_settings()?;
    let dict = (!settings.eh_translation_path.trim().is_empty())
        .then(|| load_eh_translation_file(&PathBuf::from(&settings.eh_translation_path)).ok())
        .flatten();

    let cfg = OnlineFetchConfig::from_settings_with_interval(
        &settings.nhentai_api_key,
        settings.proxy_mode,
        &settings.proxy_url,
        settings.batch_interval_preset,
    )
    .with_saucenao_api_key(&settings.saucenao_api_key);
    let mut targets = if retry_not_found {
        db.list_nh_not_found_books()?
    } else {
        db.list_unmatched_books()?
    };
    if limit > 0 && targets.len() > limit {
        targets.truncate(limit);
    }

    let aliases = db.learn_artist_aliases().unwrap_or_default();
    let provider = LiveMetadataProvider::with_aliases(&cfg, aliases).with_thumbs_dir(thumbs_dir);
    let run_opts = BatchRunOptions {
        auto_fallback_ehentai: settings.auto_fallback_ehentai,
    };
    let summary = run_online_batch_match_with_options(
        &mut db,
        &targets,
        BatchMode::SmartMultiSource,
        run_opts,
        &provider,
        dict.as_ref(),
        None,
        Some(&log_path),
        |_| {},
    );

    let report = format!(
        "data_dir={}\nprocessed={}/{}\nmatched_total={}\nmatched_nhentai={}\nmatched_ehentai={}\nnot_found={}\nnet_failed={}\nnh_disabled_reason={:?}\nlast_error={:?}\nstop_error={:?}\nsummary={}\n",
        data_dir.display(),
        summary.processed,
        summary.total,
        summary.matched_total(),
        summary.matched_nhentai,
        summary.matched_ehentai,
        summary.not_found,
        summary.net_failed,
        summary.nh_disabled_reason,
        summary.last_error,
        summary.stop_error,
        summary.format_summary_line(BatchMode::SmartMultiSource),
    );
    if let Some(p) = out_path {
        std::fs::write(p, &report)?;
    } else {
        print!("{report}");
    }
    Ok(())
}
