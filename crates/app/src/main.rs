#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audit_bench;
mod cli_batch;
mod controller;
mod folder_watcher;
#[cfg(test)]
mod headless_ui_tests;
mod models;
mod system_fonts;
mod ui_helpers;
mod win_platform;
mod workers;

slint::include_modules!();

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_CRASH_LOG_BYTES: u64 = 2 * 1024 * 1024;

fn append_bounded_crash_log(path: &Path, entry: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::metadata(path).is_ok_and(|m| m.len() >= MAX_CRASH_LOG_BYTES) {
        let backup = path.with_extension("log.1");
        let _ = std::fs::remove_file(&backup);
        let _ = std::fs::rename(path, &backup);
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(entry.as_bytes())?;
    file.flush()
}

fn install_crash_log_hook(data_dir: &Path) {
    let primary_log = data_dir.join("crash.log");
    let default_hook = std::panic::take_hook();

    std::panic::set_hook(Box::new(move |info| {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let thread_name = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_string();
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown>".to_string());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "<non-string panic payload>".to_string()
        };
        let backtrace = std::backtrace::Backtrace::force_capture();
        let entry = format!(
            "=== DoujinVault Panic (unix={ts}) ===\nthread: {thread_name}\nlocation: {location}\nmessage: {payload}\nbacktrace:\n{backtrace}\n\n"
        );

        if append_bounded_crash_log(&primary_log, &entry).is_err() {
            let _ = append_bounded_crash_log(&PathBuf::from("data").join("crash.log"), &entry);
        }
        default_hook(info);
    }));
}

fn configure_renderer_backend_env(data_dir: &Path) {
    if std::env::var_os("SLINT_BACKEND").is_some() {
        return;
    }
    let db_path = data_dir.join("doujinvault.sqlite");
    let configured_backend = if db_path.is_file() {
        doujinvault_core::db::Database::open(&db_path)
            .ok()
            .and_then(|db| db.load_kv_setting("renderer_backend").ok().flatten())
            .map(|raw| doujinvault_core::model::RendererBackend::from_str_db(&raw))
            .unwrap_or_default()
    } else {
        doujinvault_core::model::RendererBackend::Software
    };
    // SAFETY: Called once at process startup before any threads are spawned.
    unsafe {
        std::env::set_var("SLINT_BACKEND", configured_backend.slint_backend_env());
    }
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--audit-bench") {
        let out_path = args
            .windows(2)
            .find(|w| w[0] == "--audit-out")
            .map(|w| PathBuf::from(&w[1]));
        return audit_bench::run_audit_benchmark(out_path.as_deref());
    }
    if let Some(limit_str) = args
        .windows(2)
        .find(|w| w[0] == "--batch-match-limit")
        .map(|w| &w[1])
    {
        let limit = limit_str.parse::<usize>().unwrap_or(20);
        let retry_not_found = args.iter().any(|a| a == "--retry-not-found");
        let out_path = args
            .windows(2)
            .find(|w| w[0] == "--batch-out")
            .map(|w| PathBuf::from(&w[1]));
        return cli_batch::run_headless_batch_match(limit, retry_not_found, out_path.as_deref());
    }

    if let Some(offline_path) = args
        .windows(2)
        .find(|w| w[0] == "--offline-match")
        .map(|w| PathBuf::from(&w[1]))
    {
        let build_index = args.iter().any(|a| a == "--build-offline-index");
        let out_path = args
            .windows(2)
            .find(|w| w[0] == "--offline-out")
            .map(|w| PathBuf::from(&w[1]));
        return cli_batch::run_headless_offline_match(
            &offline_path,
            build_index,
            out_path.as_deref(),
        );
    }

    let resolved_data_dir = doujinvault_core::scanner::resolve_data_dir_info();
    install_crash_log_hook(&resolved_data_dir.path);
    configure_renderer_backend_env(&resolved_data_dir.path);

    let window = MainWindow::new()?;
    controller::init_and_bind(&window, resolved_data_dir)?;
    window.run()?;
    Ok(())
}
