//! Size-rotated buffered writer and tail reader for `batch_match.log`.

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LOG_FILE_BYTES: u64 = 2 * 1024 * 1024;
const TAIL_READ_MAX_BYTES: u64 = 64 * 1024;
const FLUSH_EVERY_LINES: usize = 16;

pub(super) struct BatchLogWriter {
    writer: Option<BufWriter<File>>,
    pending_lines: usize,
}

impl BatchLogWriter {
    pub(super) fn open(log_path: Option<&Path>) -> Self {
        let writer = log_path.and_then(|p| {
            if let Some(parent) = p.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            rotate_log_if_oversized(p);
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(p)
                .ok()
                .map(BufWriter::new)
        });
        Self {
            writer,
            pending_lines: 0,
        }
    }

    pub(super) fn log(&mut self, line: &str) {
        let Some(ref mut w) = self.writer else {
            return;
        };
        let ts = unix_now_secs();
        let _ = writeln!(w, "[{ts}] {line}");
        self.pending_lines += 1;
        if self.pending_lines >= FLUSH_EVERY_LINES {
            self.flush();
        }
    }

    pub(super) fn flush(&mut self) {
        if let Some(ref mut w) = self.writer {
            let _ = w.flush();
        }
        self.pending_lines = 0;
    }
}

impl Drop for BatchLogWriter {
    fn drop(&mut self) {
        self.flush();
    }
}

fn rotate_log_if_oversized(path: &Path) {
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() < MAX_LOG_FILE_BYTES {
        return;
    }
    let backup = path.with_extension("log.old");
    let _ = std::fs::remove_file(&backup);
    let _ = std::fs::rename(path, &backup);
}

/// Read the most recent completed batch summary line from `batch_match.log` (reads tail only).
pub fn read_last_summary_from_log(log_path: &Path) -> Option<String> {
    let mut file = File::open(log_path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL_READ_MAX_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;

    let mut bytes = Vec::with_capacity(usize::try_from(len - start).unwrap_or(0));
    file.take(TAIL_READ_MAX_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    let content = String::from_utf8_lossy(&bytes);

    for line in content.lines().rev() {
        if let Some(idx) = line.find("批量補全結束 |") {
            let tail = line[idx + "批量補全結束 |".len()..]
                .trim()
                .trim_end_matches("===")
                .trim();
            if !tail.is_empty() {
                return Some(tail.to_string());
            }
        }
    }
    None
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
