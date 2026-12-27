//! Native Windows platform integration (COM file/folder dialogs, Explorer reveal,
//! memory trimming, and process memory/handle diagnostics).
//!
//! Uses `windows` crate directly instead of `rfd` to avoid Windows Defender false
//! positives on `rfd`'s build script.

#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessMemorySnapshot {
    pub working_set_bytes: u64,
    pub private_bytes: u64,
    pub handle_count: u32,
}

#[cfg(windows)]
mod imp {
    use super::ProcessMemorySnapshot;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HWND};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable,
        OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{
        GMEM_MOVEABLE, GetProcessHeap, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
        HEAP_FLAGS, HeapCompact,
    };
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetProcessHandleCount, SetProcessWorkingSetSize,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FILEOPENDIALOGOPTIONS, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT,
        FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog, IFileOpenDialog, IFileSaveDialog,
        SIGDN_FILESYSPATH, ShellExecuteW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{PCWSTR, PWSTR};

    fn to_wide_null(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn explorer_exe_path() -> PathBuf {
        let root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let candidate = root.join("explorer.exe");
        if candidate.is_file() {
            candidate
        } else {
            PathBuf::from(r"C:\Windows\explorer.exe")
        }
    }

    fn normalize_windows_path(path: &Path) -> Option<String> {
        let raw = path.to_string_lossy().replace('/', "\\");
        let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
        if clean.is_empty() || clean.chars().any(|c| c == '"' || c.is_control()) {
            return None;
        }
        Some(clean.to_string())
    }

    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: Paired with successful `CoInitializeEx`.
                unsafe { CoUninitialize() };
            }
        }
    }

    fn init_com() -> ComGuard {
        // SAFETY: Standard Win32 STA COM initialization for native dialogs.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        ComGuard(hr.is_ok())
    }

    fn run_file_open_dialog(
        title: &str,
        extra_opts: FILEOPENDIALOGOPTIONS,
        filter: Option<(&str, &str)>,
    ) -> Option<PathBuf> {
        let _com = init_com();
        // SAFETY: Standard Win32 COM `IFileOpenDialog` modal picker.
        unsafe {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let opts = dialog.GetOptions().ok()?;
            dialog
                .SetOptions(opts | FOS_FORCEFILESYSTEM | extra_opts)
                .ok()?;
            let wtitle = to_wide_null(title);
            let _ = dialog.SetTitle(PCWSTR(wtitle.as_ptr()));
            if let Some((filter_name, filter_spec)) = filter {
                let wname = to_wide_null(filter_name);
                let wspec = to_wide_null(filter_spec);
                let specs = [COMDLG_FILTERSPEC {
                    pszName: PCWSTR(wname.as_ptr()),
                    pszSpec: PCWSTR(wspec.as_ptr()),
                }];
                let _ = dialog.SetFileTypes(&specs);
            }
            if dialog.Show(Some(HWND::default())).is_err() {
                return None;
            }
            let item = dialog.GetResult().ok()?;
            let raw: PWSTR = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path_str = raw.to_string().ok();
            CoTaskMemFree(Some(raw.0.cast()));
            path_str.map(PathBuf::from)
        }
    }

    pub fn pick_folder_dialog(title: &str) -> Option<PathBuf> {
        run_file_open_dialog(title, FOS_PICKFOLDERS, None)
    }

    pub fn pick_file_dialog(title: &str, filter_name: &str, filter_spec: &str) -> Option<PathBuf> {
        run_file_open_dialog(title, FOS_FILEMUSTEXIST, Some((filter_name, filter_spec)))
    }

    pub fn save_file_dialog(
        title: &str,
        default_name: &str,
        filter_name: &str,
        filter_spec: &str,
    ) -> Option<PathBuf> {
        let _com = init_com();
        // SAFETY: Standard Win32 COM `IFileSaveDialog` modal save picker.
        unsafe {
            let dialog: IFileSaveDialog =
                CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let opts = dialog.GetOptions().ok()?;
            dialog
                .SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT)
                .ok()?;
            let wtitle = to_wide_null(title);
            let _ = dialog.SetTitle(PCWSTR(wtitle.as_ptr()));
            if !default_name.trim().is_empty() {
                let wdefault = to_wide_null(default_name);
                let _ = dialog.SetFileName(PCWSTR(wdefault.as_ptr()));
            }
            let wname = to_wide_null(filter_name);
            let wspec = to_wide_null(filter_spec);
            let specs = [COMDLG_FILTERSPEC {
                pszName: PCWSTR(wname.as_ptr()),
                pszSpec: PCWSTR(wspec.as_ptr()),
            }];
            let _ = dialog.SetFileTypes(&specs);
            if dialog.Show(Some(HWND::default())).is_err() {
                return None;
            }
            let item = dialog.GetResult().ok()?;
            let raw: PWSTR = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path_str = raw.to_string().ok();
            CoTaskMemFree(Some(raw.0.cast()));
            path_str.map(PathBuf::from)
        }
    }

    /// Reveal a file in Windows Explorer using `raw_arg` so paths containing spaces
    /// never fall back to opening "This PC".
    pub fn reveal_in_explorer(path: &Path) {
        let Some(clean) = normalize_windows_path(path) else {
            return;
        };
        let target = Path::new(&clean);
        let explorer = explorer_exe_path();

        if target.exists() {
            let arg = format!("/select,\"{clean}\"");
            let _ = Command::new(&explorer).raw_arg(arg).spawn();
        } else if let Some(parent) = target.parent().filter(|p| p.exists()) {
            let _ = Command::new(&explorer).arg(parent).spawn();
        }
    }

    /// Open a directory directly in Windows Explorer.
    pub fn open_folder_in_explorer(path: &Path) -> bool {
        if !path.is_dir() {
            return false;
        }
        let Some(clean) = normalize_windows_path(path) else {
            return false;
        };
        Command::new(explorer_exe_path()).arg(clean).spawn().is_ok()
    }

    /// Open a validated `http://` or `https://` URL in the user's default browser.
    pub fn open_external_url(url: &str) -> bool {
        let trimmed = url.trim();
        let has_http_scheme = trimmed.starts_with("https://") || trimmed.starts_with("http://");
        if !has_http_scheme
            || trimmed.len() > 4096
            || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return false;
        }
        let wverb = to_wide_null("open");
        let wurl = to_wide_null(trimmed);
        // SAFETY: Validated HTTP(S) URL passed to Win32 ShellExecuteW.
        let res = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(wverb.as_ptr()),
                PCWSTR(wurl.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        res.0 as usize > 32
    }

    /// Open a local plain-text/log file (e.g. `batch_match.log`) using its default app.
    pub fn open_local_file(path: &Path) -> bool {
        if !path.is_file() {
            return false;
        }
        let is_safe_ext = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("log") || ext.eq_ignore_ascii_case("txt"));
        if !is_safe_ext {
            return false;
        }
        let Some(clean) = normalize_windows_path(path) else {
            return false;
        };
        let wverb = to_wide_null("open");
        let wpath = to_wide_null(&clean);
        // SAFETY: Validated existing regular log/text file path passed to Win32 ShellExecuteW.
        let res = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(wverb.as_ptr()),
                PCWSTR(wpath.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        res.0 as usize > 32
    }

    /// Copy UTF-8 text to the Windows clipboard as UTF-16 (`CF_UNICODETEXT`).
    pub fn copy_text_to_clipboard(text: &str) -> bool {
        let wide = to_wide_null(text);
        let byte_len = wide.len() * std::mem::size_of::<u16>();
        // SAFETY: Standard Win32 clipboard sequence with owned GlobalAlloc buffer.
        unsafe {
            if OpenClipboard(None).is_err() {
                return false;
            }
            let _ = EmptyClipboard();
            let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, byte_len) else {
                let _ = CloseClipboard();
                return false;
            };
            let ptr = GlobalLock(hmem);
            if ptr.is_null() {
                let _ = GlobalFree(Some(hmem));
                let _ = CloseClipboard();
                return false;
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr().cast::<u8>(), ptr.cast::<u8>(), byte_len);
            let _ = GlobalUnlock(hmem);
            let ok = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(hmem.0))).is_ok();
            if !ok {
                let _ = GlobalFree(Some(hmem));
            }
            let _ = CloseClipboard();
            ok
        }
    }

    /// Read UTF-16 text (`CF_UNICODETEXT`) from the Windows clipboard with a 64 KiB cap.
    pub fn read_text_from_clipboard() -> Option<String> {
        const MAX_CLIPBOARD_U16: usize = 32 * 1024;
        // SAFETY: Standard read-only Win32 clipboard query; memory is owned by OS and unlocked before closing.
        unsafe {
            if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_err() {
                return None;
            }
            if OpenClipboard(None).is_err() {
                return None;
            }
            let result = (|| -> Option<String> {
                let handle = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
                let hmem = windows::Win32::Foundation::HGLOBAL(handle.0);
                let byte_size = GlobalSize(hmem);
                let max_units = (byte_size / std::mem::size_of::<u16>()).min(MAX_CLIPBOARD_U16);
                if max_units == 0 {
                    return None;
                }
                let ptr = GlobalLock(hmem).cast::<u16>();
                if ptr.is_null() {
                    return None;
                }
                let slice = std::slice::from_raw_parts(ptr, max_units);
                let len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
                let text = String::from_utf16_lossy(&slice[..len]);
                let _ = GlobalUnlock(hmem);
                Some(text)
            })();
            let _ = CloseClipboard();
            result
        }
    }

    /// Copy RGBA8888 pixels to the Windows clipboard as a 32-bit bottom-up `CF_DIB`.
    pub fn copy_image_rgba_to_clipboard(width: u32, height: u32, rgba: &[u8]) -> bool {
        const CF_DIB_FMT: u32 = 8;
        const HEADER_LEN: usize = 40;
        const MAX_CLIPBOARD_BYTES: usize = 128 * 1024 * 1024;

        let Some(pixel_bytes) = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
        else {
            return false;
        };
        if width == 0
            || height == 0
            || rgba.len() != pixel_bytes
            || pixel_bytes > MAX_CLIPBOARD_BYTES
        {
            return false;
        }
        let Ok(bi_width) = i32::try_from(width) else {
            return false;
        };
        let Ok(bi_height) = i32::try_from(height) else {
            return false;
        };
        let Ok(bi_size_image) = u32::try_from(pixel_bytes) else {
            return false;
        };

        let mut dib = Vec::with_capacity(HEADER_LEN + pixel_bytes);
        // BITMAPINFOHEADER (40 bytes, little-endian)
        dib.extend_from_slice(&(HEADER_LEN as u32).to_le_bytes()); // biSize
        dib.extend_from_slice(&bi_width.to_le_bytes()); // biWidth
        dib.extend_from_slice(&bi_height.to_le_bytes()); // biHeight (>0 = bottom-up)
        dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
        dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
        dib.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
        dib.extend_from_slice(&bi_size_image.to_le_bytes()); // biSizeImage
        dib.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
        dib.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
        dib.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
        dib.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant

        let row_bytes = (width as usize) * 4;
        for row in (0..height as usize).rev() {
            let start = row * row_bytes;
            for px in rgba[start..start + row_bytes].as_chunks::<4>().0 {
                dib.push(px[2]); // B
                dib.push(px[1]); // G
                dib.push(px[0]); // R
                dib.push(px[3]); // A
            }
        }

        // SAFETY: Standard Win32 clipboard sequence with owned GlobalAlloc CF_DIB buffer.
        unsafe {
            if OpenClipboard(None).is_err() {
                return false;
            }
            let _ = EmptyClipboard();
            let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, dib.len()) else {
                let _ = CloseClipboard();
                return false;
            };
            let ptr = GlobalLock(hmem);
            if ptr.is_null() {
                let _ = GlobalFree(Some(hmem));
                let _ = CloseClipboard();
                return false;
            }
            std::ptr::copy_nonoverlapping(dib.as_ptr(), ptr.cast::<u8>(), dib.len());
            let _ = GlobalUnlock(hmem);
            let ok = SetClipboardData(CF_DIB_FMT, Some(HANDLE(hmem.0))).is_ok();
            if !ok {
                let _ = GlobalFree(Some(hmem));
            }
            let _ = CloseClipboard();
            ok
        }
    }

    /// Compact process heap and ask Windows to trim freed pages from Working Set.
    pub fn trim_process_memory() {
        // SAFETY: Benign Win32 memory management calls on the current process.
        unsafe {
            if let Ok(heap) = GetProcessHeap() {
                let _ = HeapCompact(heap, HEAP_FLAGS(0));
            }
            let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
        }
    }

    pub fn query_process_memory() -> ProcessMemorySnapshot {
        // SAFETY: Standard Win32 memory & handle diagnostic queries on the current process.
        unsafe {
            let proc = GetCurrentProcess();
            let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
                cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
                ..Default::default()
            };
            let _ = GetProcessMemoryInfo(
                proc,
                (&mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
                pmc.cb,
            );
            let mut handles = 0u32;
            let _ = GetProcessHandleCount(proc, &mut handles);

            ProcessMemorySnapshot {
                working_set_bytes: pmc.WorkingSetSize as u64,
                private_bytes: pmc.PrivateUsage as u64,
                handle_count: handles,
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::ProcessMemorySnapshot;
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    fn run_capture(program: &str, args: &[&str]) -> Option<String> {
        let out = Command::new(program).args(args).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!s.is_empty()).then_some(s)
    }

    pub fn pick_folder_dialog(title: &str) -> Option<PathBuf> {
        #[cfg(target_os = "macos")]
        {
            let escaped = title.replace('"', "\\\"");
            let script = format!("POSIX path of (choose folder with prompt \"{escaped}\")");
            return run_capture("osascript", &["-e", &script]).map(PathBuf::from);
        }
        #[cfg(not(target_os = "macos"))]
        {
            run_capture(
                "zenity",
                &["--file-selection", "--directory", "--title", title],
            )
            .map(PathBuf::from)
        }
    }

    pub fn pick_file_dialog(
        title: &str,
        _filter_name: &str,
        _filter_spec: &str,
    ) -> Option<PathBuf> {
        #[cfg(target_os = "macos")]
        {
            let escaped = title.replace('"', "\\\"");
            let script = format!("POSIX path of (choose file with prompt \"{escaped}\")");
            return run_capture("osascript", &["-e", &script]).map(PathBuf::from);
        }
        #[cfg(not(target_os = "macos"))]
        {
            run_capture("zenity", &["--file-selection", "--title", title]).map(PathBuf::from)
        }
    }

    pub fn save_file_dialog(
        title: &str,
        default_name: &str,
        _filter_name: &str,
        _filter_spec: &str,
    ) -> Option<PathBuf> {
        #[cfg(target_os = "macos")]
        {
            let esc_title = title.replace('"', "\\\"");
            let esc_name = default_name.replace('"', "\\\"");
            let script = format!(
                "POSIX path of (choose file name with prompt \"{esc_title}\" default name \"{esc_name}\")"
            );
            return run_capture("osascript", &["-e", &script]).map(PathBuf::from);
        }
        #[cfg(not(target_os = "macos"))]
        {
            run_capture(
                "zenity",
                &[
                    "--file-selection",
                    "--save",
                    "--confirm-overwrite",
                    "--title",
                    title,
                    "--filename",
                    default_name,
                ],
            )
            .map(PathBuf::from)
        }
    }

    pub fn reveal_in_explorer(path: &Path) {
        #[cfg(target_os = "macos")]
        {
            let _ = Command::new("open").arg("-R").arg(path).spawn();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let dir = if path.is_dir() {
                path
            } else {
                path.parent().unwrap_or(path)
            };
            let _ = Command::new("xdg-open").arg(dir).spawn();
        }
    }

    pub fn open_folder_in_explorer(path: &Path) -> bool {
        if !path.is_dir() {
            return false;
        }
        #[cfg(target_os = "macos")]
        let cmd = "open";
        #[cfg(not(target_os = "macos"))]
        let cmd = "xdg-open";
        Command::new(cmd).arg(path).spawn().is_ok()
    }

    pub fn open_external_url(url: &str) -> bool {
        let trimmed = url.trim();
        let has_http_scheme = trimmed.starts_with("https://") || trimmed.starts_with("http://");
        if !has_http_scheme
            || trimmed.len() > 4096
            || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return false;
        }
        #[cfg(target_os = "macos")]
        let cmd = "open";
        #[cfg(not(target_os = "macos"))]
        let cmd = "xdg-open";
        Command::new(cmd).arg(trimmed).spawn().is_ok()
    }

    pub fn open_local_file(path: &Path) -> bool {
        if !path.is_file() {
            return false;
        }
        let is_safe_ext = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("log") || ext.eq_ignore_ascii_case("txt"));
        if !is_safe_ext {
            return false;
        }
        #[cfg(target_os = "macos")]
        let cmd = "open";
        #[cfg(not(target_os = "macos"))]
        let cmd = "xdg-open";
        Command::new(cmd).arg(path).spawn().is_ok()
    }

    pub fn copy_text_to_clipboard(text: &str) -> bool {
        #[cfg(target_os = "macos")]
        let candidates: &[(&str, &[&str])] = &[("pbcopy", &[])];
        #[cfg(not(target_os = "macos"))]
        let candidates: &[(&str, &[&str])] =
            &[("wl-copy", &[]), ("xclip", &["-selection", "clipboard"])];

        for (prog, args) in candidates {
            if let Ok(mut child) = Command::new(prog).args(*args).stdin(Stdio::piped()).spawn()
                && let Some(mut stdin) = child.stdin.take()
                && stdin.write_all(text.as_bytes()).is_ok()
            {
                drop(stdin);
                if child.wait().is_ok_and(|s| s.success()) {
                    return true;
                }
            }
        }
        false
    }

    pub fn read_text_from_clipboard() -> Option<String> {
        #[cfg(target_os = "macos")]
        let candidates: &[(&str, &[&str])] = &[("pbpaste", &[])];
        #[cfg(not(target_os = "macos"))]
        let candidates: &[(&str, &[&str])] = &[
            ("wl-paste", &["--no-newline"]),
            ("xclip", &["-selection", "clipboard", "-o"]),
        ];

        for (prog, args) in candidates {
            if let Some(s) = run_capture(prog, args) {
                return Some(s);
            }
        }
        None
    }

    pub fn copy_image_rgba_to_clipboard(_width: u32, _height: u32, _rgba: &[u8]) -> bool {
        false
    }

    pub fn trim_process_memory() {}
    pub fn query_process_memory() -> ProcessMemorySnapshot {
        ProcessMemorySnapshot::default()
    }
}

/// Discover the active local LAN IPv4 address without sending any network packets.
pub fn local_lan_ipv4() -> Option<String> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    let addr = sock.local_addr().ok()?;
    match addr.ip() {
        std::net::IpAddr::V4(ip) if !ip.is_loopback() => Some(ip.to_string()),
        _ => None,
    }
}

pub use imp::{
    copy_image_rgba_to_clipboard, copy_text_to_clipboard, open_external_url,
    open_folder_in_explorer, open_local_file, pick_file_dialog, pick_folder_dialog,
    query_process_memory, read_text_from_clipboard, reveal_in_explorer, save_file_dialog,
    trim_process_memory,
};
