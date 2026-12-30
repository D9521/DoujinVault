//! Persistent data directory resolution, version-independent custom directory
//! configuration (safe across Scoop / portable upgrades), and safe data migration.

use crate::db::Database;
use crate::error::CoreError;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

pub const DATA_DIR_ENV_VAR: &str = "DOUJINVAULT_DATA_DIR";
const DATA_DIR_CONFIG_FILE: &str = "data_dir.conf";
const MAX_CONFIG_FILE_BYTES: u64 = 4096;
const MAX_MIGRATE_DIR_DEPTH: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataDirSource {
    EnvOverride,
    PortableMarker,
    CustomConfig,
    PortableFolder,
    SystemDefault,
}

impl DataDirSource {
    pub fn display_label(self) -> &'static str {
        match self {
            Self::EnvOverride => "環境變數 (DOUJINVAULT_DATA_DIR)",
            Self::PortableMarker => "便攜模式（程式目錄存在 portable 標記檔）",
            Self::CustomConfig => "使用者自訂目錄（跨更新保留）",
            Self::PortableFolder => "便攜目錄（程式目錄 data 資料夾）",
            Self::SystemDefault => "系統預設目錄",
        }
    }

    /// Whether the active data directory is locked by an external override
    /// (`DOUJINVAULT_DATA_DIR` or `<exe_dir>/portable`) that takes precedence
    /// over the saved custom directory config.
    pub fn is_externally_locked(self) -> bool {
        matches!(self, Self::EnvOverride | Self::PortableMarker)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDataDir {
    pub path: PathBuf,
    pub source: DataDirSource,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DataDirMigrationReport {
    pub copied_database: bool,
    pub copied_thumbs: usize,
    pub skipped_existing_thumbs: usize,
    pub copied_logs: usize,
}

/// Platform default persistent data directory (independent of the executable path).
pub fn default_system_data_dir() -> PathBuf {
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA")
        && !local_app_data.is_empty()
    {
        return PathBuf::from(local_app_data).join("DoujinVault");
    }

    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("DoujinVault");
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME")
            && !xdg.is_empty()
        {
            return PathBuf::from(xdg).join("DoujinVault");
        }
        if let Some(home) = std::env::var_os("HOME")
            && !home.is_empty()
        {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("DoujinVault");
        }
    }

    PathBuf::from("data")
}

/// Location of the version-independent pointer file storing the user-selected
/// custom data directory (`%LOCALAPPDATA%\DoujinVault\data_dir.conf` on Windows).
pub fn custom_data_dir_config_path() -> PathBuf {
    default_system_data_dir().join(DATA_DIR_CONFIG_FILE)
}

/// Resolve the active persistent data directory and its source.
///
/// Priority order:
/// 1. `DOUJINVAULT_DATA_DIR` environment variable (explicit process override)
/// 2. `<exe_dir>/portable` marker file -> `<exe_dir>/data` (USB portable isolation)
/// 3. User-configured custom directory in `<system_default>/data_dir.conf`
///    (survives Scoop and archive upgrades because it lives outside `<exe_dir>`)
/// 4. `<exe_dir>/data` existing folder (legacy portable compatibility)
/// 5. Platform default (`%LOCALAPPDATA%\DoujinVault` on Windows)
pub fn resolve_data_dir_info() -> ResolvedDataDir {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let env_override = std::env::var_os(DATA_DIR_ENV_VAR);
    let default_dir = default_system_data_dir();
    let config_path = default_dir.join(DATA_DIR_CONFIG_FILE);

    resolve_data_dir_with_inputs(
        exe_dir.as_deref(),
        env_override.as_deref(),
        &config_path,
        &default_dir,
    )
}

/// Convenience wrapper returning only the resolved persistent data directory path.
pub fn resolve_data_dir() -> PathBuf {
    resolve_data_dir_info().path
}

fn resolve_data_dir_with_inputs(
    exe_dir: Option<&Path>,
    env_override: Option<&std::ffi::OsStr>,
    config_path: &Path,
    default_dir: &Path,
) -> ResolvedDataDir {
    if let Some(raw_env) = env_override
        && let Some(env_path) = parse_valid_dir_path(&raw_env.to_string_lossy())
    {
        return ResolvedDataDir {
            path: env_path,
            source: DataDirSource::EnvOverride,
        };
    }

    if let Some(dir) = exe_dir
        && dir.join("portable").exists()
    {
        return ResolvedDataDir {
            path: dir.join("data"),
            source: DataDirSource::PortableMarker,
        };
    }

    if let Some(custom_dir) = read_custom_data_dir_from(config_path) {
        return ResolvedDataDir {
            path: custom_dir,
            source: DataDirSource::CustomConfig,
        };
    }

    if let Some(dir) = exe_dir {
        let portable_data = dir.join("data");
        if portable_data.is_dir() {
            return ResolvedDataDir {
                path: portable_data,
                source: DataDirSource::PortableFolder,
            };
        }
    }

    ResolvedDataDir {
        path: default_dir.to_path_buf(),
        source: DataDirSource::SystemDefault,
    }
}

/// Read the currently persisted custom data directory override, if configured.
pub fn load_custom_data_dir_override() -> Option<PathBuf> {
    read_custom_data_dir_from(&custom_data_dir_config_path())
}

/// Persist a validated custom data directory override to the version-independent
/// config file (dirty-checked so unchanged values never trigger disk I/O).
pub fn save_custom_data_dir_override(target: &Path) -> Result<PathBuf, CoreError> {
    save_custom_data_dir_to(&custom_data_dir_config_path(), target)
}

/// Remove the custom data directory override so the next startup reverts to the
/// system default directory.
pub fn clear_custom_data_dir_override() -> Result<(), CoreError> {
    clear_custom_data_dir_at(&custom_data_dir_config_path())
}

/// Validate a candidate target data directory against the currently active one.
pub fn validate_target_data_dir(current_dir: &Path, target: &Path) -> Result<PathBuf, CoreError> {
    let cleaned = parse_valid_dir_path(&target.to_string_lossy()).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "請選擇有效的絕對資料夾路徑（不可空白或包含控制字元）",
        )
    })?;

    if cleaned.exists() && !cleaned.is_dir() {
        return Err(
            io::Error::new(io::ErrorKind::InvalidInput, "所選路徑為一般檔案而非資料夾").into(),
        );
    }

    if paths_refer_to_same_dir(current_dir, &cleaned) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "所選目錄與目前使用中的資料目錄相同",
        )
        .into());
    }

    if is_path_inside(&cleaned, current_dir) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "目標資料目錄不能位於目前資料目錄內部",
        )
        .into());
    }

    Ok(cleaned)
}

/// Check whether two directory paths refer to the same location (handles Windows
/// case-insensitivity, `\\?\` verbatim prefixes, and trailing separators).
pub fn paths_refer_to_same_dir(a: &Path, b: &Path) -> bool {
    normalize_dir_key(a) == normalize_dir_key(b)
}

/// Safely copy existing persistent data (`doujinvault.sqlite` via `VACUUM INTO`,
/// `thumbs/` cache, and diagnostic logs) from `src_dir` to `dst_dir` without
/// modifying or deleting `src_dir`, and without ever overwriting an existing
/// `doujinvault.sqlite` in `dst_dir`.
pub fn migrate_data_dir_contents(
    src_dir: &Path,
    dst_dir: &Path,
) -> Result<DataDirMigrationReport, CoreError> {
    validate_target_data_dir(src_dir, dst_dir)?;
    std::fs::create_dir_all(dst_dir)?;

    let mut report = DataDirMigrationReport::default();

    let src_db = src_dir.join("doujinvault.sqlite");
    let dst_db = dst_dir.join("doujinvault.sqlite");
    if src_db.is_file() && !dst_db.exists() {
        let db = Database::open(&src_db)?;
        db.backup_to_path(&dst_db)?;
        report.copied_database = true;
    }

    let src_thumbs = src_dir.join("thumbs");
    if src_thumbs.is_dir() {
        let dst_thumbs = dst_dir.join("thumbs");
        copy_dir_tree_missing(
            &src_thumbs,
            &dst_thumbs,
            0,
            &mut report.copied_thumbs,
            &mut report.skipped_existing_thumbs,
        )?;
    }

    for log_name in ["batch_match.log", "scan_warnings.log"] {
        let src_log = src_dir.join(log_name);
        let dst_log = dst_dir.join(log_name);
        if src_log.is_file() && !dst_log.exists() {
            std::fs::copy(&src_log, &dst_log)?;
            report.copied_logs += 1;
        }
    }

    Ok(report)
}

fn read_custom_data_dir_from(config_path: &Path) -> Option<PathBuf> {
    let file = std::fs::File::open(config_path).ok()?;
    let mut buf = String::new();
    file.take(MAX_CONFIG_FILE_BYTES)
        .read_to_string(&mut buf)
        .ok()?;
    let first_line = buf.lines().next()?.trim();
    parse_valid_dir_path(first_line)
}

fn save_custom_data_dir_to(config_path: &Path, target: &Path) -> Result<PathBuf, CoreError> {
    let cleaned = parse_valid_dir_path(&target.to_string_lossy()).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "無效的資料目錄路徑（必須為絕對路徑且不含控制字元）",
        )
    })?;
    if cleaned.exists() && !cleaned.is_dir() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "目標路徑不是資料夾").into());
    }
    std::fs::create_dir_all(&cleaned)?;

    if read_custom_data_dir_from(config_path)
        .is_some_and(|existing| paths_refer_to_same_dir(&existing, &cleaned))
    {
        return Ok(cleaned);
    }

    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let content = format!("{}\n", cleaned.to_string_lossy());
    write_file_safely(config_path, content.as_bytes())?;
    Ok(cleaned)
}

fn clear_custom_data_dir_at(config_path: &Path) -> Result<(), CoreError> {
    match std::fs::remove_file(config_path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
    }
}

fn write_file_safely(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp_path = path.with_extension("conf.tmp");
    std::fs::write(&tmp_path, bytes)?;
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

fn parse_valid_dir_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim().trim_matches('"');
    let stripped = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed).trim();
    if stripped.is_empty()
        || stripped.len() > MAX_CONFIG_FILE_BYTES as usize
        || stripped.chars().any(|c| c.is_control() || c == '\0')
    {
        return None;
    }
    let path = PathBuf::from(stripped);
    if !path.is_absolute() {
        return None;
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    Some(path)
}

fn normalize_dir_key(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = resolved.to_string_lossy();
    let no_verbatim = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let trimmed = no_verbatim.trim_end_matches(['\\', '/']);
    #[cfg(windows)]
    {
        trimmed.replace('/', "\\").to_lowercase()
    }
    #[cfg(not(windows))]
    {
        trimmed.to_string()
    }
}

fn is_path_inside(candidate: &Path, parent: &Path) -> bool {
    let cand_key = normalize_dir_key(candidate);
    let parent_key = normalize_dir_key(parent);
    if cand_key.len() <= parent_key.len() || !cand_key.starts_with(&parent_key) {
        return false;
    }
    let rest = &cand_key[parent_key.len()..];
    rest.starts_with('\\') || rest.starts_with('/')
}

fn copy_dir_tree_missing(
    src_dir: &Path,
    dst_dir: &Path,
    depth: usize,
    copied: &mut usize,
    skipped: &mut usize,
) -> io::Result<()> {
    if depth >= MAX_MIGRATE_DIR_DEPTH {
        return Ok(());
    }
    std::fs::create_dir_all(dst_dir)?;
    for entry_res in std::fs::read_dir(src_dir)? {
        let entry = entry_res?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst_dir.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_tree_missing(&src_path, &dst_path, depth + 1, copied, skipped)?;
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        if dst_path.is_file() {
            *skipped += 1;
            continue;
        }
        std::fs::copy(&src_path, &dst_path)?;
        *copied += 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::AppSettings;
    use tempfile::tempdir;

    #[test]
    fn resolution_priority_respects_env_portable_custom_and_default() {
        let tmp = tempdir().unwrap();
        let exe_dir = tmp.path().join("scoop_app_v1");
        let default_dir = tmp.path().join("localappdata_dv");
        let custom_dir = tmp.path().join("custom_vault_data");
        let env_dir = tmp.path().join("env_override_data");
        std::fs::create_dir_all(&exe_dir).unwrap();
        std::fs::create_dir_all(&default_dir).unwrap();
        std::fs::create_dir_all(&custom_dir).unwrap();
        std::fs::create_dir_all(&env_dir).unwrap();
        let config_path = default_dir.join(DATA_DIR_CONFIG_FILE);

        // 1. Default when nothing else exists
        let r = resolve_data_dir_with_inputs(Some(&exe_dir), None, &config_path, &default_dir);
        assert_eq!(r.source, DataDirSource::SystemDefault);
        assert_eq!(r.path, default_dir);

        // 2. Legacy <exe_dir>/data works when no custom config is set
        let exe_data = exe_dir.join("data");
        std::fs::create_dir_all(&exe_data).unwrap();
        let r = resolve_data_dir_with_inputs(Some(&exe_dir), None, &config_path, &default_dir);
        assert_eq!(r.source, DataDirSource::PortableFolder);
        assert_eq!(r.path, exe_data);

        // 3. Saved custom config overrides both default AND <exe_dir>/data (Scoop-safe!)
        save_custom_data_dir_to(&config_path, &custom_dir).unwrap();
        let r = resolve_data_dir_with_inputs(Some(&exe_dir), None, &config_path, &default_dir);
        assert_eq!(r.source, DataDirSource::CustomConfig);
        assert!(paths_refer_to_same_dir(&r.path, &custom_dir));

        // Simulate Scoop updating to a brand-new version directory (exe_dir changes!)
        let scoop_v2 = tmp.path().join("scoop_app_v2");
        std::fs::create_dir_all(&scoop_v2).unwrap();
        let r = resolve_data_dir_with_inputs(Some(&scoop_v2), None, &config_path, &default_dir);
        assert_eq!(r.source, DataDirSource::CustomConfig);
        assert!(paths_refer_to_same_dir(&r.path, &custom_dir));

        // 4. Explicit <exe_dir>/portable marker isolates USB portable copies
        std::fs::write(scoop_v2.join("portable"), b"").unwrap();
        let r = resolve_data_dir_with_inputs(Some(&scoop_v2), None, &config_path, &default_dir);
        assert_eq!(r.source, DataDirSource::PortableMarker);
        assert_eq!(r.path, scoop_v2.join("data"));

        // 5. Env override takes top priority
        let r = resolve_data_dir_with_inputs(
            Some(&scoop_v2),
            Some(env_dir.as_os_str()),
            &config_path,
            &default_dir,
        );
        assert_eq!(r.source, DataDirSource::EnvOverride);
        assert!(paths_refer_to_same_dir(&r.path, &env_dir));

        // 6. Clearing custom config reverts to system default cleanly
        clear_custom_data_dir_at(&config_path).unwrap();
        assert!(read_custom_data_dir_from(&config_path).is_none());
        clear_custom_data_dir_at(&config_path).unwrap(); // idempotent
    }

    #[test]
    fn validates_rejects_empty_relative_same_and_nested_targets() {
        let tmp = tempdir().unwrap();
        let current = tmp.path().join("current_data");
        let nested = current.join("inside_child");
        let regular_file = tmp.path().join("not_a_dir.txt");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(&regular_file, b"hello").unwrap();

        assert!(validate_target_data_dir(&current, Path::new("")).is_err());
        assert!(validate_target_data_dir(&current, Path::new("relative/dir")).is_err());
        assert!(validate_target_data_dir(&current, &current).is_err());
        assert!(validate_target_data_dir(&current, &nested).is_err());
        assert!(validate_target_data_dir(&current, &regular_file).is_err());

        let valid = tmp.path().join("new_custom_data");
        assert!(validate_target_data_dir(&current, &valid).is_ok());
    }

    #[test]
    fn migrate_copies_live_wal_db_and_thumbs_without_overwriting_existing_target_db() {
        let tmp = tempdir().unwrap();
        let src = tmp.path().join("src_data");
        let dst = tmp.path().join("dst_data");
        std::fs::create_dir_all(src.join("thumbs").join("ab")).unwrap();

        // Create a live WAL-mode database with custom settings and a root
        let src_db_path = src.join("doujinvault.sqlite");
        let mut db = Database::open(&src_db_path).unwrap();
        let settings = AppSettings {
            page_cache_mb: 512,
            ..AppSettings::default()
        };
        db.save_settings(&settings).unwrap();
        db.add_library_root(r"D:\Books").unwrap();
        std::fs::write(src.join("thumbs").join("ab").join("cover.webp"), b"WEBP").unwrap();
        std::fs::write(src.join("batch_match.log"), b"ok\n").unwrap();

        // Migrate while `db` is STILL open (simulating running GUI)
        let rep = migrate_data_dir_contents(&src, &dst).unwrap();
        assert!(rep.copied_database);
        assert_eq!(rep.copied_thumbs, 1);
        assert_eq!(rep.copied_logs, 1);

        // Verify migrated DB opens cleanly and preserved all data
        let mut migrated_db = Database::open(&dst.join("doujinvault.sqlite")).unwrap();
        let loaded = migrated_db.load_settings().unwrap();
        assert_eq!(loaded.page_cache_mb, 512);
        assert_eq!(migrated_db.list_library_roots().unwrap().len(), 1);
        assert!(dst.join("thumbs").join("ab").join("cover.webp").is_file());

        // Re-running migration into a folder that ALREADY has doujinvault.sqlite must NOT overwrite it
        let sentinel = AppSettings {
            page_cache_mb: 768,
            ..AppSettings::default()
        };
        migrated_db.save_settings(&sentinel).unwrap();
        drop(migrated_db);

        let rep2 = migrate_data_dir_contents(&src, &dst).unwrap();
        assert!(!rep2.copied_database);
        assert_eq!(rep2.skipped_existing_thumbs, 1);
        let check_db = Database::open(&dst.join("doujinvault.sqlite")).unwrap();
        assert_eq!(check_db.load_settings().unwrap().page_cache_mb, 768);
    }
}
