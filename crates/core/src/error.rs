use thiserror::Error;

#[derive(Debug, Error)]
pub enum ArchiveError {
    #[error("不支援的書籍格式: {0}")]
    UnsupportedFormat(String),

    #[error(
        "找不到 pdfium.dll（已搜尋：{searched:?}），請將 Windows x64 版 pdfium.dll 放置於程式同目錄"
    )]
    PdfiumNotAvailable { searched: Vec<String> },

    #[error("檔案已加密，無法直接讀取: {0}")]
    EncryptedArchive(String),

    #[error("書本中找不到可讀取的圖片頁面: {0}")]
    EmptyBook(String),

    #[error("頁碼超出範圍: 請求第 {index} 頁，共 {count} 頁")]
    PageOutOfBounds { index: usize, count: usize },

    #[error("檔案損壞或無法解析: {0}")]
    CorruptArchive(String),

    #[error("檔案 I/O 錯誤: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Error)]
pub enum DbError {
    #[error("資料庫錯誤: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("無效的搜尋條件: {0}")]
    InvalidQuery(String),

    #[error("找不到目標項目: {0}")]
    NotFound(String),
}

#[derive(Debug, Error)]
pub enum CacheError {
    #[error("圖片解碼失敗: {0}")]
    ImageDecode(String),

    #[error("SIMD 圖片縮放失敗: {0}")]
    Resize(String),

    #[error("WebP 縮圖編碼失敗: {0}")]
    WebpEncode(String),
}

#[derive(Debug, Error)]
pub enum MetadataError {
    #[error("無效的網址或代碼格式: {0}")]
    InvalidReference(String),

    #[error("API 認證失敗或被拒絕: {0}")]
    AuthRejected(String),

    #[error("來源請求頻率受限: {0}")]
    RateLimited(String),

    #[error("任務已取消")]
    Cancelled,

    #[error("網路請求失敗: {0}")]
    Http(String),

    #[error("元數據解析失敗: {0}")]
    Parse(String),

    #[error("離線資料庫讀取失敗: {0}")]
    OfflineDb(String),

    #[error("I/O 錯誤: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Error)]
pub enum CoreError {
    #[error(transparent)]
    Archive(#[from] ArchiveError),

    #[error(transparent)]
    Db(#[from] DbError),

    #[error(transparent)]
    Cache(#[from] CacheError),

    #[error(transparent)]
    Metadata(#[from] MetadataError),

    #[error("I/O 錯誤: {0}")]
    Io(#[from] std::io::Error),
}
