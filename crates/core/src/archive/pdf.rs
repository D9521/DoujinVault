//! Dynamic `pdfium.dll` PDF container (zero link-time dependency, graceful fallback).
//!
//! PDFium's C API is not thread-safe; all calls are serialized through a global
//! `Mutex<PdfiumRuntime>` loaded lazily via `libloading`. If `pdfium.dll` is
//! absent, opening a PDF returns `Err(ArchiveError::PdfiumNotAvailable)` without
//! panicking and never affects CBZ/CBR/EPUB formats.

use crate::archive::{BookContainer, PagePayload};
use crate::error::ArchiveError;
use crate::model::BookFormat;
use libloading::Library;
use std::ffi::{c_char, c_int, c_ulong, c_void};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{Mutex, OnceLock};

type FpdfDocument = *mut c_void;
type FpdfPage = *mut c_void;
type FpdfBitmap = *mut c_void;

const FPDF_BITMAP_BGRA: c_int = 4;
const FPDF_ANNOT: c_int = 0x01;
const DEFAULT_COVER_WIDTH: u32 = 360;

#[repr(C)]
struct FpdfFileAccess {
    file_len: c_ulong,
    get_block: extern "C" fn(
        param: *mut c_void,
        position: c_ulong,
        buf: *mut u8,
        size: c_ulong,
    ) -> c_int,
    param: *mut c_void,
}

extern "C" fn pdf_read_block(
    param: *mut c_void,
    position: c_ulong,
    buf: *mut u8,
    size: c_ulong,
) -> c_int {
    if param.is_null() || buf.is_null() {
        return 0;
    }
    // SAFETY: `param` points to the live `File` owned by `PdfContainer` for the duration
    // of the PDFium document lifetime, and calls are serialized under `PDFIUM_RUNTIME`.
    let file = unsafe { &mut *(param as *mut File) };
    let Ok(_) = file.seek(SeekFrom::Start(u64::from(position))) else {
        return 0;
    };
    let len = size as usize;
    // SAFETY: PDFium guarantees `buf` is writable for `size` bytes.
    let slice = unsafe { std::slice::from_raw_parts_mut(buf, len) };
    match file.read_exact(slice) {
        Ok(()) => 1,
        Err(_) => 0,
    }
}

struct PdfiumApi {
    _lib: Library,
    init_library: unsafe extern "C" fn(),
    destroy_library: unsafe extern "C" fn(),
    load_custom_document:
        unsafe extern "C" fn(*mut FpdfFileAccess, *const c_char) -> FpdfDocument,
    close_document: unsafe extern "C" fn(FpdfDocument),
    get_page_count: unsafe extern "C" fn(FpdfDocument) -> c_int,
    load_page: unsafe extern "C" fn(FpdfDocument, c_int) -> FpdfPage,
    close_page: unsafe extern "C" fn(FpdfPage),
    get_page_width: unsafe extern "C" fn(FpdfPage) -> f64,
    get_page_height: unsafe extern "C" fn(FpdfPage) -> f64,
    bitmap_create_ex:
        unsafe extern "C" fn(c_int, c_int, c_int, *mut c_void, c_int) -> FpdfBitmap,
    bitmap_fill_rect: unsafe extern "C" fn(FpdfBitmap, c_int, c_int, c_int, c_int, c_ulong),
    render_page_bitmap:
        unsafe extern "C" fn(FpdfBitmap, FpdfPage, c_int, c_int, c_int, c_int, c_int, c_int),
    bitmap_destroy: unsafe extern "C" fn(FpdfBitmap),
}

// SAFETY: Access to `PdfiumApi` is strictly serialized behind a global `Mutex`.
unsafe impl Send for PdfiumApi {}

impl Drop for PdfiumApi {
    fn drop(&mut self) {
        // SAFETY: `init_library` succeeded when constructing `PdfiumApi`.
        unsafe { (self.destroy_library)() };
    }
}

impl PdfiumApi {
    fn try_load(candidates: &[PathBuf]) -> Result<Self, Vec<String>> {
        let mut searched = Vec::with_capacity(candidates.len());
        for path in candidates {
            searched.push(path.display().to_string());
            if !path.is_file() {
                continue;
            }
            // SAFETY: Dynamically loading a user-provided native `pdfium.dll`.
            let Ok(lib) = (unsafe { Library::new(path) }) else {
                continue;
            };
            if let Ok(api) = Self::bind(lib) {
                return Ok(api);
            }
        }
        Err(searched)
    }

    fn bind(lib: Library) -> Result<Self, libloading::Error> {
        // SAFETY: Symbol signatures match the official PDFium C ABI (`fpdfview.h`).
        unsafe {
            let init_library = *lib.get::<unsafe extern "C" fn()>(b"FPDF_InitLibrary\0")?;
            let destroy_library = *lib.get::<unsafe extern "C" fn()>(b"FPDF_DestroyLibrary\0")?;
            let load_custom_document = *lib
                .get::<unsafe extern "C" fn(*mut FpdfFileAccess, *const c_char) -> FpdfDocument>(
                    b"FPDF_LoadCustomDocument\0",
                )?;
            let close_document =
                *lib.get::<unsafe extern "C" fn(FpdfDocument)>(b"FPDF_CloseDocument\0")?;
            let get_page_count =
                *lib.get::<unsafe extern "C" fn(FpdfDocument) -> c_int>(b"FPDF_GetPageCount\0")?;
            let load_page = *lib
                .get::<unsafe extern "C" fn(FpdfDocument, c_int) -> FpdfPage>(b"FPDF_LoadPage\0")?;
            let close_page = *lib.get::<unsafe extern "C" fn(FpdfPage)>(b"FPDF_ClosePage\0")?;
            let get_page_width =
                *lib.get::<unsafe extern "C" fn(FpdfPage) -> f64>(b"FPDF_GetPageWidth\0")?;
            let get_page_height =
                *lib.get::<unsafe extern "C" fn(FpdfPage) -> f64>(b"FPDF_GetPageHeight\0")?;
            let bitmap_create_ex = *lib.get::<unsafe extern "C" fn(
                c_int,
                c_int,
                c_int,
                *mut c_void,
                c_int,
            ) -> FpdfBitmap>(b"FPDFBitmap_CreateEx\0")?;
            let bitmap_fill_rect = *lib
                .get::<unsafe extern "C" fn(FpdfBitmap, c_int, c_int, c_int, c_int, c_ulong)>(
                    b"FPDFBitmap_FillRect\0",
                )?;
            let render_page_bitmap = *lib.get::<unsafe extern "C" fn(
                FpdfBitmap,
                FpdfPage,
                c_int,
                c_int,
                c_int,
                c_int,
                c_int,
                c_int,
            )>(b"FPDF_RenderPageBitmap\0")?;
            let bitmap_destroy =
                *lib.get::<unsafe extern "C" fn(FpdfBitmap)>(b"FPDFBitmap_Destroy\0")?;

            init_library();

            Ok(Self {
                _lib: lib,
                init_library,
                destroy_library,
                load_custom_document,
                close_document,
                get_page_count,
                load_page,
                close_page,
                get_page_width,
                get_page_height,
                bitmap_create_ex,
                bitmap_fill_rect,
                render_page_bitmap,
                bitmap_destroy,
            })
        }
    }
}

static PDFIUM_RUNTIME: OnceLock<Result<Mutex<PdfiumApi>, Vec<String>>> = OnceLock::new();

fn default_dll_candidates() -> Vec<PathBuf> {
    let dll_name = if cfg!(windows) {
        "pdfium.dll"
    } else if cfg!(target_os = "macos") {
        "libpdfium.dylib"
    } else {
        "libpdfium.so"
    };

    let mut out = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        out.push(dir.join(dll_name));
    }
    if let Ok(cwd) = std::env::current_dir() {
        let p = cwd.join(dll_name);
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

fn get_pdfium() -> Result<&'static Mutex<PdfiumApi>, ArchiveError> {
    let res = PDFIUM_RUNTIME.get_or_init(|| {
        let candidates = default_dll_candidates();
        PdfiumApi::try_load(&candidates).map(Mutex::new)
    });
    match res {
        Ok(mutex) => Ok(mutex),
        Err(searched) => Err(ArchiveError::PdfiumNotAvailable {
            searched: searched.clone(),
        }),
    }
}

/// Returns `true` if `pdfium.dll` was successfully found and loaded.
pub fn is_pdfium_available() -> bool {
    get_pdfium().is_ok()
}

pub struct PdfContainer {
    doc: FpdfDocument,
    // Keep file and FpdfFileAccess pinned on heap for the entire document lifetime.
    _file: Box<File>,
    _access: Box<FpdfFileAccess>,
    page_count: usize,
}

// SAFETY: `PdfContainer` only touches `doc` while holding the global `PDFIUM_RUNTIME` mutex.
unsafe impl Send for PdfContainer {}

impl Drop for PdfContainer {
    fn drop(&mut self) {
        if !self.doc.is_null()
            && let Ok(mutex) = get_pdfium()
            && let Ok(api) = mutex.lock()
        {
            // SAFETY: `self.doc` is valid and closed exactly once before `_file` drops.
            unsafe { (api.close_document)(self.doc) };
        }
        self.doc = ptr::null_mut();
    }
}

impl PdfContainer {
    pub fn open(path: &Path) -> Result<Self, ArchiveError> {
        let mutex = get_pdfium()?;
        let file = File::open(path)?;
        let file_len = file.metadata()?.len();
        let file_len_ulong = c_ulong::try_from(file_len).map_err(|_| {
            ArchiveError::CorruptArchive(format!("PDF 檔案過大: {}", path.display()))
        })?;

        let mut boxed_file = Box::new(file);
        let file_ptr: *mut c_void = (&mut *boxed_file as *mut File).cast();
        let mut access = Box::new(FpdfFileAccess {
            file_len: file_len_ulong,
            get_block: pdf_read_block,
            param: file_ptr,
        });

        let api = mutex
            .lock()
            .map_err(|_| ArchiveError::CorruptArchive("PDFium 執行緒鎖異常".to_string()))?;

        // SAFETY: `access` and `boxed_file` remain heap-pinned inside `PdfContainer` until after `FPDF_CloseDocument`.
        let doc = unsafe { (api.load_custom_document)(&mut *access as *mut FpdfFileAccess, ptr::null()) };
        if doc.is_null() {
            return Err(ArchiveError::CorruptArchive(format!(
                "無法載入 PDF 檔案（可能損壞或已加密）: {}",
                path.display()
            )));
        }

        // SAFETY: `doc` is non-null and valid.
        let count_raw = unsafe { (api.get_page_count)(doc) };
        if count_raw <= 0 {
            // SAFETY: Close empty document before returning error.
            unsafe { (api.close_document)(doc) };
            return Err(ArchiveError::EmptyBook(path.display().to_string()));
        }

        let _ = api.init_library; // Keep field referenced cleanly
        Ok(Self {
            doc,
            _file: boxed_file,
            _access: access,
            page_count: count_raw as usize,
        })
    }

    fn render_page_rgba(
        &mut self,
        index: usize,
        target_width: u32,
        target_height: u32,
    ) -> Result<PagePayload, ArchiveError> {
        if index >= self.page_count {
            return Err(ArchiveError::PageOutOfBounds {
                index,
                count: self.page_count,
            });
        }

        let mutex = get_pdfium()?;
        let api = mutex
            .lock()
            .map_err(|_| ArchiveError::CorruptArchive("PDFium 執行緒鎖異常".to_string()))?;

        // SAFETY: `self.doc` is valid and protected by `PDFIUM_RUNTIME` mutex.
        let page = unsafe { (api.load_page)(self.doc, index as c_int) };
        if page.is_null() {
            return Err(ArchiveError::CorruptArchive(format!(
                "PDF 無法載入第 {index} 頁"
            )));
        }

        // SAFETY: `page` is valid.
        let src_w = unsafe { (api.get_page_width)(page) }.max(1.0);
        // SAFETY: `page` is valid.
        let src_h = unsafe { (api.get_page_height)(page) }.max(1.0);

        let (render_w, render_h) = compute_pdf_render_dims(src_w, src_h, target_width, target_height);
        let stride = (render_w as usize) * 4;
        let mut pixels = vec![0u8; stride * (render_h as usize)];

        // SAFETY: `pixels` buffer is live and large enough for `stride * render_h` bytes.
        let bitmap = unsafe {
            (api.bitmap_create_ex)(
                render_w as c_int,
                render_h as c_int,
                FPDF_BITMAP_BGRA,
                pixels.as_mut_ptr().cast(),
                stride as c_int,
            )
        };
        if bitmap.is_null() {
            // SAFETY: Close loaded page before returning error.
            unsafe { (api.close_page)(page) };
            return Err(ArchiveError::CorruptArchive("無法配置 PDFium 點陣緩衝".to_string()));
        }

        // SAFETY: `bitmap` and `page` are valid.
        unsafe {
            (api.bitmap_fill_rect)(bitmap, 0, 0, render_w as c_int, render_h as c_int, 0xFFFF_FFFF);
            (api.render_page_bitmap)(
                bitmap,
                page,
                0,
                0,
                render_w as c_int,
                render_h as c_int,
                0,
                FPDF_ANNOT,
            );
            (api.bitmap_destroy)(bitmap);
            (api.close_page)(page);
        }

        // Convert BGRA -> RGBA in-place with zero extra allocation.
        for px in pixels.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }

        Ok(PagePayload::Rgba {
            width: render_w,
            height: render_h,
            pixels,
        })
    }
}

fn compute_pdf_render_dims(src_w: f64, src_h: f64, target_w: u32, target_h: u32) -> (u32, u32) {
    let aspect = src_h / src_w;
    let (w, h) = match (target_w, target_h) {
        (0, 0) => (1400.0, 1400.0 * aspect),
        (tw, 0) => (f64::from(tw), f64::from(tw) * aspect),
        (0, th) => (f64::from(th) / aspect, f64::from(th)),
        (tw, th) => {
            let scale = (f64::from(tw) / src_w).min(f64::from(th) / src_h);
            (src_w * scale, src_h * scale)
        }
    };
    let clamped_w = (w.round() as u32).clamp(1, 6000);
    let clamped_h = (h.round() as u32).clamp(1, 8000);
    (clamped_w, clamped_h)
}

impl BookContainer for PdfContainer {
    fn format(&self) -> BookFormat {
        BookFormat::Pdf
    }

    fn page_count(&self) -> usize {
        self.page_count
    }

    fn cover_payload(&mut self, target_width: u32) -> Result<PagePayload, ArchiveError> {
        let w = if target_width == 0 {
            DEFAULT_COVER_WIDTH
        } else {
            target_width
        };
        self.render_page_rgba(0, w, 0)
    }

    fn load_page(
        &mut self,
        index: usize,
        target_width: u32,
        target_height: u32,
    ) -> Result<PagePayload, ArchiveError> {
        self.render_page_rgba(index, target_width, target_height)
    }
}
