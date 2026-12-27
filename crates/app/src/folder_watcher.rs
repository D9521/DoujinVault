//! Zero-polling OS-kernel event-driven library folder change watcher (`#14`).
//!
//! On Windows, uses `FindFirstChangeNotificationW` + `WaitForMultipleObjects` paired with a
//! manual-reset shutdown event so the watcher consumes 0% CPU while idle, coalesces rapid file
//! writes with a 2.5s debounce, and exits immediately on shutdown with zero leaked handles.

use std::path::PathBuf;

pub struct FolderWatcher {
    #[cfg(windows)]
    inner: Option<imp::WinWatcher>,
}

impl FolderWatcher {
    /// Start watching up to 63 root directories; invokes `on_change` (debounced) when files/folders change.
    pub fn start<F>(roots: Vec<PathBuf>, on_change: F) -> Self
    where
        F: Fn() + Send + 'static,
    {
        #[cfg(windows)]
        {
            Self {
                inner: imp::WinWatcher::start(roots, on_change),
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (roots, on_change);
            Self {}
        }
    }

    pub fn stop(&mut self) {
        #[cfg(windows)]
        {
            self.inner = None;
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::thread::JoinHandle;
    use windows::Win32::Foundation::{
        CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows::Win32::Storage::FileSystem::{
        FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
        FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
    };
    use windows::core::PCWSTR;

    const MAX_WATCHED_ROOTS: usize = 63; // Win32 MAXIMUM_WAIT_OBJECTS (64) minus 1 stop event.
    const DEBOUNCE_QUIET_MS: u32 = 2_500;

    /// Send wrapper around a Win32 `HANDLE` owned strictly by `WinWatcher`.
    struct SendHandle(isize);

    impl SendHandle {
        fn from_handle(h: HANDLE) -> Self {
            Self(h.0 as isize)
        }
        fn as_handle(&self) -> HANDLE {
            HANDLE(self.0 as *mut core::ffi::c_void)
        }
    }

    pub(super) struct WinWatcher {
        stop_event: SendHandle,
        thread: Option<JoinHandle<()>>,
    }

    impl WinWatcher {
        pub(super) fn start<F>(roots: Vec<PathBuf>, on_change: F) -> Option<Self>
        where
            F: Fn() + Send + 'static,
        {
            let valid_roots: Vec<PathBuf> = roots
                .into_iter()
                .filter(|p| p.is_dir())
                .take(MAX_WATCHED_ROOTS)
                .collect();
            if valid_roots.is_empty() {
                return None;
            }

            // SAFETY: Standard Win32 manual-reset unnamed event creation.
            let stop_h = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.ok()?;
            let stop_for_owner = SendHandle::from_handle(stop_h);
            let stop_for_thread = SendHandle::from_handle(stop_h);

            let thread = std::thread::Builder::new()
                .name("dv-folder-watcher".to_string())
                .spawn(move || {
                    watch_loop(&valid_roots, stop_for_thread.as_handle(), &on_change);
                })
                .ok()?;

            Some(Self {
                stop_event: stop_for_owner,
                thread: Some(thread),
            })
        }
    }

    impl Drop for WinWatcher {
        fn drop(&mut self) {
            // SAFETY: `stop_event` stays valid until the worker thread finishes joining below.
            unsafe {
                let _ = SetEvent(self.stop_event.as_handle());
            }
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
            // SAFETY: Thread has exited; close our sole owning handle cleanly.
            unsafe {
                let _ = CloseHandle(self.stop_event.as_handle());
            }
        }
    }

    fn watch_loop<F: Fn()>(roots: &[PathBuf], stop_event: HANDLE, on_change: &F) {
        let flags = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_LAST_WRITE;
        let mut handles: Vec<HANDLE> = Vec::with_capacity(roots.len() + 1);
        handles.push(stop_event);

        for root in roots {
            let wide: Vec<u16> = OsStr::new(root)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            // SAFETY: Null-terminated UTF-16 directory path passed to Win32 change notification API.
            if let Ok(h) =
                unsafe { FindFirstChangeNotificationW(PCWSTR(wide.as_ptr()), true, flags) }
                && h != INVALID_HANDLE_VALUE
            {
                handles.push(h);
            }
        }

        if handles.len() <= 1 {
            return;
        }

        loop {
            // SAFETY: All handles in `handles` are valid and count <= 64.
            let wait_res = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
            let idx = wait_res.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
            if idx == 0 || idx >= handles.len() {
                break;
            }
            // SAFETY: Re-arm the triggered change notification handle.
            let _ = unsafe { FindNextChangeNotification(handles[idx]) };

            // Debounce burst file changes while remaining immediately interruptible by `stop_event`.
            loop {
                // SAFETY: Valid handle array with bounded timeout.
                let db_res = unsafe { WaitForMultipleObjects(&handles, false, DEBOUNCE_QUIET_MS) };
                if db_res == WAIT_TIMEOUT {
                    on_change();
                    break;
                }
                let db_idx = db_res.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
                if db_idx == 0 || db_idx >= handles.len() {
                    close_watch_handles(&handles[1..]);
                    return;
                }
                // SAFETY: Re-arm any additional notification during debounce window.
                let _ = unsafe { FindNextChangeNotification(handles[db_idx]) };
                // Quick non-blocking stop check.
                // SAFETY: Valid event handle.
                if unsafe { WaitForSingleObject(stop_event, 0) } == WAIT_OBJECT_0 {
                    close_watch_handles(&handles[1..]);
                    return;
                }
            }
        }

        close_watch_handles(&handles[1..]);
    }

    fn close_watch_handles(watch_handles: &[HANDLE]) {
        for &h in watch_handles {
            // SAFETY: Each handle was opened with `FindFirstChangeNotificationW`.
            unsafe {
                let _ = FindCloseChangeNotification(h);
            }
        }
    }
}
