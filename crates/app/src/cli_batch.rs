//! Headless CLI batch metadata matching runner (`--batch-match-limit`, `--offline-match`).

use doujinvault_core::db::Database;
use doujinvault_core::metadata::batch_matcher::{
    BatchMode, BatchRunOptions, LiveMetadataProvider, run_online_batch_match_with_options,
};
use doujinvault_core::metadata::eh_translation::load_eh_translation_file;
use doujinvault_core::metadata::offline_db::{
    build_offline_sidecar_index, default_sidecar_path, run_offline_batch_match_with_options,
};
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

pub fn run_headless_offline_match(
    offline_db_path: &Path,
    build_index: bool,
    out_path: Option<&Path>,
) -> anyhow::Result<()> {
    let data_dir = resolve_data_dir();
    let db_path = data_dir.join("doujinvault.sqlite");
    let sidecar_path = default_sidecar_path(&data_dir);
    let mut db = Database::open(&db_path)?;
    let settings = db.load_settings()?;
    let dict = (!settings.eh_translation_path.trim().is_empty())
        .then(|| load_eh_translation_file(&PathBuf::from(&settings.eh_translation_path)).ok())
        .flatten();

    let mut report = format!(
        "data_dir={}\noffline_db={}\n",
        data_dir.display(),
        offline_db_path.display()
    );

    if build_index {
        let idx_rep = build_offline_sidecar_index(offline_db_path, &sidecar_path, None, |_| {})?;
        let sidecar_bytes = std::fs::metadata(&sidecar_path)
            .map(|m| m.len())
            .unwrap_or(0);
        report.push_str(&format!(
            "sidecar_indexed_rows={}\nsidecar_elapsed_ms={}\nsidecar_bytes={}\n",
            idx_rep.indexed_rows, idx_rep.elapsed_ms, sidecar_bytes
        ));
    }

    let summary = run_offline_batch_match_with_options(
        &mut db,
        offline_db_path,
        build_index.then_some(sidecar_path.as_path()),
        dict.as_ref(),
        None,
        |_| {},
    )?;

    report.push_str(&format!(
        "scanned_unmatched={}\nmatched_count={}\nmatched_by_sha1={}\nmatched_by_exact_title={}\nmatched_by_fuzzy={}\nelapsed_ms={}\n",
        summary.scanned_unmatched,
        summary.matched_count,
        summary.matched_by_sha1,
        summary.matched_by_exact_title,
        summary.matched_by_fuzzy,
        summary.elapsed_ms,
    ));

    // Deterministic pseudo-random sample of up to 10 matched entries (covering all match kinds)
    let total = summary.matched_entries.len();
    if total > 0 {
        report.push_str("\n=== MATCHED SAMPLES (up to 10) ===\n");
        let step = (total / 10).max(1);
        for (shown, entry) in summary
            .matched_entries
            .iter()
            .step_by(step)
            .take(10)
            .enumerate()
        {
            report.push_str(&format!(
                "[{}] kind={} | local_p={} -> eh_p={} | local={}\n    eh_title={}\n    eh_jp={}\n    url={}\n",
                shown + 1,
                entry.match_kind.as_label(),
                entry.local_pages,
                entry.matched_pages,
                entry.raw_filename,
                entry.matched_title,
                entry.matched_title_jp,
                entry.source_url,
            ));
        }

        // Also show up to 5 fuzzy matches specifically so fuzzy quality can be audited
        let fuzzy_items: Vec<_> = summary
            .matched_entries
            .iter()
            .filter(|e| {
                e.match_kind == doujinvault_core::metadata::offline_db::OfflineMatchKind::FuzzyNgram
            })
            .collect();
        if !fuzzy_items.is_empty() {
            report.push_str("\n=== FUZZY SAMPLES (up to 10) ===\n");
            let fstep = (fuzzy_items.len() / 10).max(1);
            for (shown, entry) in fuzzy_items.iter().step_by(fstep).take(10).enumerate() {
                report.push_str(&format!(
                    "[F{}] local_p={} -> eh_p={} | local={}\n    eh_title={}\n    eh_jp={}\n    url={}\n",
                    shown + 1,
                    entry.local_pages,
                    entry.matched_pages,
                    entry.raw_filename,
                    entry.matched_title,
                    entry.matched_title_jp,
                    entry.source_url,
                ));
            }
        }
    }

    if let Some(p) = out_path {
        std::fs::write(p, &report)?;
    } else {
        print!("{report}");
    }
    Ok(())
}
