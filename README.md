<p align="center">
  <img src="crates/app/assets/app_icon.png" alt="DoujinVault Icon" width="112" height="112" />
</p>

<h1 align="center">DoujinVault</h1>

<p align="center">
  <strong>免費、離線、開源的 Windows 本地同人本／漫畫管理與閱讀軟體</strong><br/>
  雙擊即開、不改動原檔、上萬本依然流暢，讓你像逛漫畫網站一樣輕鬆管理與翻閱自己的收藏。
</p>

<p align="center">
  <a href="https://github.com/D9521/DoujinVault/releases/latest"><strong>⬇️ 前往 GitHub Releases 下載最新版 (v1.3.0)</strong></a>
  &nbsp;·&nbsp;
  Windows 64 位元免安裝
  &nbsp;·&nbsp;
  GPL-3.0 開源授權
</p>

<p align="center">
  <img src="docs/screenshots/library.png" alt="DoujinVault 書架主介面" width="100%" />
</p>

---

## 🆕 v1.3.0 重點更新

- **自由瀏覽與搜尋電腦中的所有字體**：在「偏好設定 → 外觀與畫質」直接列出電腦已安裝的全部字體（含更紗黑體 `Sarasa`、Maple 系列與個人安裝字體），支援中英文即時搜尋、字體大小縮放（92%～120%）、渲染引擎切換與即時預覽。
- **更高命中率的線上資訊補全**：新增封面視覺比對與選配 SauceNAO 以圖搜圖，支援繁簡日異體字比對與優先挑選漢字／中文版；「nhentai 查無結果」頁面支援一鍵「智能重試」，並徹底修復重試排序異常。

---

## ✨ 為什麼好用？

- **直接看壓縮檔與散圖資料夾，絕不亂動原檔**
  - 原生支援 `.cbz`、`.zip`、`.cbr`、`.rar`、`.epub`、**散圖資料夾**（及選配 `.pdf`），就算壓縮檔副檔名寫錯也能自動辨識開啟。
  - 只讀取不修改原檔；標題預設完整保留原始檔名，找書與排序一目了然。
- **像網站一樣好逛的作品詳情與中文標籤**
  - 支援依作者、社團、原作、角色、標籤、語言快速篩選，內建星級評分、收藏夾、智慧收藏夾、搜尋歷史、多選批量整理與重複作品檢測。
  - 貼上 nhentai / E-Hentai 網址或 6 位代碼即可補齊標籤，也支援一鍵批量智能補全與中文標籤翻譯字典。

<p align="center">
  <img src="docs/screenshots/detail.png" alt="DoujinVault 作品詳情與標籤頁" width="100%" />
</p>

- **順手又清晰的高畫質內建閱讀器**
  - 內建 **4 種模式**：適應寬度、適應高度、日漫雙頁（自動偵測跨頁與雙頁偏移微調）、縱向條漫。
  - 依視窗尺寸即時高畫質縮放，內建書籤、頁碼縮圖抽屜、自動翻頁、單頁另存／複製，並自動記住每本書的閱讀進度。

<p align="center">
  <img src="docs/screenshots/reader.png" alt="DoujinVault 內建雙頁閱讀器與頁碼抽屜" width="100%" />
</p>

- **可自訂介面字體、支援手機區網閱讀、輕巧省電**
  - 自由更換喜歡的系統字體與字體大小，也可在設定中手動開啟**區網 Web / OPDS 服務**，用同 Wi-Fi 的手機或平板直接看電腦書庫。
  - 閒置時自動釋放快取、減少磁碟寫入，支援自訂資料目錄（Scoop 更新不遺失資料）與隨身碟可攜模式。

<p align="center">
  <img src="docs/screenshots/settings_fonts.png" alt="DoujinVault 系統字體搜尋與即時預覽" width="100%" />
</p>

---

## 🚀 三步快速上手

1. **下載並開啟**：前往 [GitHub Releases](https://github.com/D9521/DoujinVault/releases/latest) 下載 `DoujinVault-v1.3.0-windows-x64.zip` 解壓（或直接下載獨立 `.exe`），雙擊 `doujinvault.exe` 即可使用。
2. **加入書庫資料夾**：點右上角「**設定**」→「**+ 新增資料夾**」→ 選取漫畫資料夾 → 點「**立即掃描**」（也可以直接把壓縮檔或資料夾拖進視窗匯入）。
3. **瀏覽與閱讀**：點封面進入詳情頁即可瀏覽標籤與全部頁碼縮圖，點「**開始閱讀**」或任一頁縮圖立即翻閱。

---

## 🔎 搜尋與標籤小技巧

- **點擊標籤**：`左鍵` 單獨篩選 ｜ `Shift + 左鍵` 疊加條件 ｜ `右鍵` 開啟該項目專屬選單（排除標籤、加入收藏夾、設為封面、複製名稱等） ｜ `中鍵` 或 `Ctrl + 左鍵` 直接複製。
- **進階搜尋語法**（按 `Ctrl + F` 快速輸入）：
  - `OR` 聯集：`artist:foo OR artist:bar`
  - 條件篩選：`rating:>=4`、`pages:>100`、`status:unread`、`status:reading`、`format:cbz`
  - 排除條件：在關鍵字或標籤前加 `-`（例如 `-mosaic`）

---

## ⌨️ 閱讀器常用快捷鍵

| 操作 / 快捷鍵 | 說明 |
|---|---|
| 滑鼠滾輪 / 點擊左右邊緣 | 捲動頁面與快速翻頁（中央拖曳可移動圖片） |
| 滑鼠右鍵 | 開啟閱讀器選單（書籤、設為封面、另存／複製本頁、切換模式） |
| `←` / `→`、`A` / `D`、`Space` | 上一頁／下一頁（`Home` / `End` 跳首末頁） |
| `Ctrl + 滾輪` 或 `+` / `-` / `0` | 放大／縮小／重置縮放 |
| `W` / `H` / `M` | 適應寬度／適應高度／輪流切換閱讀模式 |
| `B` / `T` / `P` | 加入書籤／開啟頁碼縮圖抽屜／自動翻頁 |
| `O` / `R` | 切換日漫雙頁偏移／切換翻頁方向 |
| `[` / `]` | 直接切換上一本／下一本作品 |
| `F` 或 `F11` / `Esc` | 全螢幕切換／返回詳情頁並記住頁碼 |

> **小提示**：滑鼠移至閱讀器畫面的最上方或最下方邊緣，會自動浮出進度條與工具列。

---

## 💡 常見問題

### 1. 資料存在哪裡？如何換磁碟或帶去別台電腦？
- **預設位置**：書庫索引與縮圖預設存在 `%LOCALAPPDATA%\DoujinVault\`（在「設定」可一鍵開啟資料夾）。
- **自訂資料目錄（推薦給 Scoop 使用者）**：在「**設定 → 書庫與掃描**」點「**選擇資料目錄...**」，可安全遷移到任意磁碟，未來透過 Scoop 更新版本也不會遺失資料。
- **隨身碟可攜模式**：在 `doujinvault.exe` 同資料夾新建一個名為 `portable` 的空白檔案，所有資料就會固定存在程式旁的 `data` 資料夾中。

### 2. 想閱讀 `.pdf` 格式怎麼辦？
為了保持主程式小巧，PDF 解析元件採選配：前往 [pdfium-binaries](https://github.com/bblanchon/pdfium-binaries/releases) 下載 `pdfium-win-x64.tgz`，將裡面的 `bin/pdfium.dll` 放到 `doujinvault.exe` 同資料夾重開即可。其餘格式無需任何額外檔案。

### 3. 線上補全連不上網站怎麼辦？
在「**設定 → 元數據與網路**」可切換「系統代理 / 直接連線 / 自訂代理」，點「**測試連線**」即可檢查網路狀態；若想啟用封面以圖搜圖救回冷門譯名，也可於同一頁面填入免費的 SauceNAO API Key。

---

## 🛠️ 開發者自行編譯

```powershell
# 需求：Rust 工具鏈（edition 2024）與 Windows SDK
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --locked
```

編譯產物位於 `target\release\doujinvault.exe`。

---

## 📜 開源授權條款

本專案採用 **[GNU General Public License v3.0 (GPL-3.0-only)](LICENSE)** 開源授權，歡迎免費使用、研究、修改並以相同授權分享。

**第三方元件聲明**：本軟體使用 [Slint](https://slint.dev/)（GPL-3.0）、SQLite、Fast Image Resize、WebP 等開源元件；`.cbr`/`.rar` 唯讀解壓功能使用 `unrar` 封裝（依據 GPL-3.0 第 7 條附加許可，僅供唯讀解壓，不得用於重建 RAR 壓縮演算法）。
