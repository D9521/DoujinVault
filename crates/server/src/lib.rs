//! Optional, lightweight, authenticated LAN Web & OPDS 1.2 streaming server (#18).
//!
//! Design invariants:
//! - Disabled by default; never exposes unauthenticated endpoints.
//! - Zero `tokio` / heavy async runtimes: blocking `TcpListener::accept()` (0% idle CPU)
//!   + bounded worker thread counter (`MAX_CONCURRENT_REQUESTS = 16`).
//! - Immediate, clean teardown on `stop()` / `Drop` via loopback wake-up connection.
//! - Strictly read-only access to the library; zero path traversal (integer IDs only).

mod http;
mod opds;
mod web_ui;

pub use http::generate_access_token;

use crate::http::{HttpRequest, HttpResponse, ct_eq, is_authenticated, read_request};
use doujinvault_core::archive::extract_page_encoded;
use doujinvault_core::db::Database;
use doujinvault_core::model::LibraryScope;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

const MAX_CONCURRENT_REQUESTS: usize = 16;
const SOCKET_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct ServerConfig {
    pub db_path: PathBuf,
    pub thumbs_dir: PathBuf,
    pub bind_lan: bool,
    pub port: u16,
    pub auth_token: String,
}

impl std::fmt::Debug for ServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerConfig")
            .field("db_path", &self.db_path)
            .field("thumbs_dir", &self.thumbs_dir)
            .field("bind_lan", &self.bind_lan)
            .field("port", &self.port)
            .field("auth_token", &"<redacted>")
            .finish()
    }
}

pub struct LanServerHandle {
    stop_flag: Arc<AtomicBool>,
    bound_addr: SocketAddr,
    accept_thread: Option<JoinHandle<()>>,
}

impl LanServerHandle {
    pub fn start(cfg: ServerConfig) -> Result<Self, String> {
        let token = cfg.auth_token.trim();
        if token.len() < 8 {
            return Err("存取密碼長度至少需要 8 個字元，拒絕啟動未受保護的伺服器".to_string());
        }
        let ip = if cfg.bind_lan {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        } else {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        };
        let listener = TcpListener::bind(SocketAddr::new(ip, cfg.port))
            .map_err(|e| format!("無法監聽埠號 {}：{e}", cfg.port))?;
        let bound_addr = listener
            .local_addr()
            .map_err(|e| format!("無法取得監聽位址：{e}"))?;

        let stop_flag = Arc::new(AtomicBool::new(false));
        let active_workers = Arc::new(AtomicUsize::new(0));
        let stop_clone = Arc::clone(&stop_flag);
        let shared_cfg = Arc::new(cfg);

        let handle = std::thread::Builder::new()
            .name("dv-lan-server".to_string())
            .spawn(move || {
                accept_loop(listener, shared_cfg, stop_clone, active_workers);
            })
            .map_err(|e| format!("無法啟動區網伺服器執行緒：{e}"))?;

        Ok(Self {
            stop_flag,
            bound_addr,
            accept_thread: Some(handle),
        })
    }

    pub fn bound_addr(&self) -> SocketAddr {
        self.bound_addr
    }

    pub fn stop(&mut self) {
        if self.stop_flag.swap(true, Ordering::AcqRel) {
            return;
        }
        // Wake the blocking `accept()` immediately via loopback (zero busy-wait polling).
        let wake_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), self.bound_addr.port());
        let _ = TcpStream::connect_timeout(&wake_addr, Duration::from_millis(200));
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for LanServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn accept_loop(
    listener: TcpListener,
    cfg: Arc<ServerConfig>,
    stop: Arc<AtomicBool>,
    active_workers: Arc<AtomicUsize>,
) {
    for incoming in listener.incoming() {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let Ok(stream) = incoming else {
            continue;
        };
        if active_workers.load(Ordering::Acquire) >= MAX_CONCURRENT_REQUESTS {
            let _ = stream.shutdown(std::net::Shutdown::Both);
            continue;
        }
        active_workers.fetch_add(1, Ordering::AcqRel);
        let cfg_clone = Arc::clone(&cfg);
        let workers_clone = Arc::clone(&active_workers);
        let spawn_res = std::thread::Builder::new()
            .name("dv-lan-req".to_string())
            .spawn(move || {
                handle_connection(stream, &cfg_clone);
                workers_clone.fetch_sub(1, Ordering::AcqRel);
            });
        if spawn_res.is_err() {
            active_workers.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

fn handle_connection(mut stream: TcpStream, cfg: &ServerConfig) {
    let _ = stream.set_read_timeout(Some(SOCKET_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOCKET_TIMEOUT));

    let req = match read_request(&mut stream) {
        Ok(r) => r,
        Err(msg) => {
            let _ = HttpResponse::bad_request(msg).write_to(&mut stream);
            return;
        }
    };
    let resp = route_request(&req, cfg);
    let _ = resp.write_to(&mut stream);
}

fn route_request(req: &HttpRequest, cfg: &ServerConfig) -> HttpResponse {
    if req.path == "/login" {
        return handle_login(req, &cfg.auth_token);
    }
    if req.path == "/logout" {
        return HttpResponse::redirect("/login").with_header(
            "Set-Cookie",
            "dv_token=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax",
        );
    }

    let is_opds = req.path == "/opds" || req.path.starts_with("/opds/");
    if !is_authenticated(req, &cfg.auth_token) {
        if is_opds {
            return HttpResponse::unauthorized(true);
        }
        if req.path.starts_with("/img/") {
            return HttpResponse::unauthorized(false);
        }
        return HttpResponse::redirect("/login");
    }

    if req.method != "GET" && req.method != "HEAD" {
        return HttpResponse::bad_request("僅支援唯讀請求");
    }

    let Ok(db) = Database::open(&cfg.db_path) else {
        return HttpResponse::bad_request("無法開啟書庫資料庫");
    };

    if req.path == "/" {
        let q = req.query.get("q").map(String::as_str).unwrap_or("");
        let page = req
            .query
            .get("page")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        return web_ui::render_library_page(&db, q, page);
    }
    if let Some(id_str) = req.path.strip_prefix("/book/")
        && let Ok(book_id) = id_str.parse::<i64>()
    {
        return web_ui::render_book_detail_page(&db, book_id);
    }
    if let Some(rest) = req.path.strip_prefix("/read/")
        && let Some((id_str, page_str)) = rest.split_once('/')
        && let (Ok(book_id), Ok(page)) = (id_str.parse::<i64>(), page_str.parse::<usize>())
    {
        let strip_mode = req.query.get("mode").is_some_and(|m| m == "strip");
        return web_ui::render_reader_page(&db, book_id, page, strip_mode);
    }
    if let Some(id_str) = req.path.strip_prefix("/img/thumb/")
        && let Ok(book_id) = id_str.parse::<i64>()
    {
        return serve_book_thumb(&db, &cfg.thumbs_dir, book_id);
    }
    if let Some(rest) = req.path.strip_prefix("/img/page/")
        && let Some((id_str, page_str)) = rest.split_once('/')
        && let (Ok(book_id), Ok(page)) = (id_str.parse::<i64>(), page_str.parse::<usize>())
    {
        return serve_book_page(&db, book_id, page);
    }

    // OPDS 1.2 Catalog Routes
    if req.path == "/opds" {
        return opds::render_opds_root();
    }
    if req.path == "/opds/opensearch.xml" {
        return opds::render_opensearch_xml();
    }
    if req.path == "/opds/all" {
        let page = req
            .query
            .get("page")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        return opds::render_opds_feed(
            &db,
            "urn:doujinvault:opds:all",
            "全部本子",
            "/opds/all",
            LibraryScope::All,
            "",
            page,
        );
    }
    if req.path == "/opds/recent" {
        let page = req
            .query
            .get("page")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        return opds::render_opds_feed(
            &db,
            "urn:doujinvault:opds:recent",
            "最近閱讀",
            "/opds/recent",
            LibraryScope::RecentRead,
            "",
            page,
        );
    }
    if req.path == "/opds/search" {
        let q = req.query.get("q").map(String::as_str).unwrap_or("");
        let page = req
            .query
            .get("page")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        return opds::render_opds_search(&db, q, page);
    }

    HttpResponse::not_found()
}

fn handle_login(req: &HttpRequest, expected_token: &str) -> HttpResponse {
    if req.method == "POST" {
        let submitted = req.form_field("token").unwrap_or_default();
        if ct_eq(
            submitted.trim().as_bytes(),
            expected_token.trim().as_bytes(),
        ) {
            let cookie = format!(
                "dv_token={}; Path=/; HttpOnly; SameSite=Lax; Max-Age=604800",
                expected_token.trim()
            );
            return HttpResponse::redirect("/").with_header("Set-Cookie", cookie);
        }
        return web_ui::render_login_page(Some("密碼錯誤，請檢查桌面端設定中的存取密碼。"));
    }
    web_ui::render_login_page(None)
}

fn serve_book_thumb(db: &Database, thumbs_dir: &Path, book_id: i64) -> HttpResponse {
    let Ok(detail) = db.get_book_detail(book_id) else {
        return HttpResponse::not_found();
    };
    let rel = detail.thumb_rel_path.trim();
    if rel.is_empty() {
        return HttpResponse::not_found();
    }
    // Strict containment check prevents any path traversal even if DB were tampered with.
    let candidate = thumbs_dir.join(rel);
    let (Ok(canon_root), Ok(canon_file)) = (
        std::fs::canonicalize(thumbs_dir),
        std::fs::canonicalize(&candidate),
    ) else {
        return HttpResponse::not_found();
    };
    if !canon_file.starts_with(&canon_root) {
        return HttpResponse::not_found();
    }
    match std::fs::read(&canon_file) {
        Ok(bytes) => HttpResponse::ok("image/webp", bytes)
            .with_header("Cache-Control", "private, max-age=300"),
        Err(_) => HttpResponse::not_found(),
    }
}

fn serve_book_page(db: &Database, book_id: i64, page_index: usize) -> HttpResponse {
    let Ok(detail) = db.get_book_detail(book_id) else {
        return HttpResponse::not_found();
    };
    let path = PathBuf::from(&detail.file_path);
    match extract_page_encoded(&path, page_index) {
        Ok((bytes, _ext, mime)) => {
            HttpResponse::ok(mime, bytes).with_header("Cache-Control", "private, max-age=300")
        }
        Err(_) => HttpResponse::not_found(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use doujinvault_core::scanner::scan_library_roots;
    use std::io::{Read, Write};
    use zip::write::SimpleFileOptions;

    fn create_sample_cbz(path: &Path) {
        let mut buf = Vec::new();
        let img = image::RgbaImage::from_pixel(16, 20, image::Rgba([180, 60, 90, 255]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
            .expect("encode png");
        let file = std::fs::File::create(path).expect("create cbz");
        let mut zw = zip::ZipWriter::new(file);
        zw.start_file("001.png", SimpleFileOptions::default())
            .expect("start file");
        zw.write_all(&buf).expect("write png");
        zw.finish().expect("finish zip");
    }

    fn send_raw_http(addr: SocketAddr, raw: &str) -> String {
        let mut s = TcpStream::connect(addr).expect("connect");
        s.write_all(raw.as_bytes()).expect("write req");
        let mut out = Vec::new();
        s.read_to_end(&mut out).expect("read resp");
        String::from_utf8_lossy(&out).into_owned()
    }

    #[test]
    fn lan_server_enforces_auth_serves_web_opds_and_stops_cleanly() {
        let dir = tempfile::tempdir().expect("tempdir");
        let lib_dir = dir.path().join("lib");
        let thumbs_dir = dir.path().join("thumbs");
        std::fs::create_dir_all(&lib_dir).expect("mkdir lib");
        std::fs::create_dir_all(&thumbs_dir).expect("mkdir thumbs");
        create_sample_cbz(&lib_dir.join("[Artist] Test & Book.cbz"));

        let db_path = dir.path().join("dv.sqlite");
        let mut db = Database::open(&db_path).expect("open db");
        db.add_library_root(&lib_dir.to_string_lossy())
            .expect("add root");
        scan_library_roots(
            &mut db,
            std::slice::from_ref(&lib_dir),
            &thumbs_dir,
            None,
            None,
            None,
        )
        .expect("scan");

        let token = generate_access_token();
        assert_eq!(token.len(), 24);

        let mut server = LanServerHandle::start(ServerConfig {
            db_path: db_path.clone(),
            thumbs_dir: thumbs_dir.clone(),
            bind_lan: false,
            port: 0,
            auth_token: token.clone(),
        })
        .expect("start server");
        let addr = server.bound_addr();

        // 1. Unauthenticated root redirects to /login
        let resp_root = send_raw_http(addr, "GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(resp_root.starts_with("HTTP/1.1 302 Found"));
        assert!(resp_root.contains("Location: /login"));

        // 2. Unauthenticated OPDS returns 401 Basic Auth challenge
        let resp_opds_401 = send_raw_http(addr, "GET /opds HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(resp_opds_401.starts_with("HTTP/1.1 401 Unauthorized"));
        assert!(resp_opds_401.contains("WWW-Authenticate: Basic"));

        // 3. Authenticated cookie renders escaped HTML library
        let resp_ok = send_raw_http(
            addr,
            &format!("GET / HTTP/1.1\r\nHost: localhost\r\nCookie: dv_token={token}\r\n\r\n"),
        );
        assert!(resp_ok.starts_with("HTTP/1.1 200 OK"));
        assert!(resp_ok.contains("Test &amp; Book"));

        // 4. Authenticated OPDS via X-DV-Token returns valid catalog XML
        let resp_opds = send_raw_http(
            addr,
            &format!("GET /opds/all HTTP/1.1\r\nHost: localhost\r\nX-DV-Token: {token}\r\n\r\n"),
        );
        assert!(resp_opds.starts_with("HTTP/1.1 200 OK"));
        assert!(resp_opds.contains("urn:doujinvault:book:"));
        assert!(resp_opds.contains("Test &amp; Book"));

        // 5. Image endpoint serves actual page bytes
        let resp_img = send_raw_http(
            addr,
            &format!(
                "GET /img/page/1/0 HTTP/1.1\r\nHost: localhost\r\nCookie: dv_token={token}\r\n\r\n"
            ),
        );
        assert!(resp_img.starts_with("HTTP/1.1 200 OK"));
        assert!(resp_img.contains("Content-Type: image/png"));

        // 6. Strict HTML & XML escaping check
        assert_eq!(
            crate::http::escape_html("<script>&\"'"),
            "&lt;script&gt;&amp;&quot;&#x27;"
        );
        assert_eq!(
            crate::http::escape_xml("<tag>&\"'"),
            "&lt;tag&gt;&amp;&quot;&apos;"
        );

        server.stop();
    }
}
