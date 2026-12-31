<p align="center">
  <img src="crates/app/assets/app_icon.png" alt="DoujinVault Icon" width="112" height="112" />
</p>

<h1 align="center">DoujinVault</h1>

<p align="center">
  <strong>免費、離線、開源的 Windows 本地同人本／漫畫管理與閱讀軟體</strong><br/>
  雙擊即開、不改動原檔、上萬本依然流暢，讓你像逛漫畫網站一樣輕鬆管理與翻閱自己的收藏。
</p>

<p align="center">
  <a href="https://github.com/D9521/DoujinVault/releases/latest"><strong>⬇️ 前往 GitHub Releases 下載最新版 (v1.4.0)</strong></a>
  &nbsp;·&nbsp;
  Windows 64 位元免安裝
  &nbsp;·&nbsp;
  GPL-3.0 開源授權
</p>

<p align="center">
  <img src="docs/screenshots/library.png" alt="DoujinVault 書架主介面" width="100%" />
</p>

---

## 🆕 v1.4.0 重點更新

- **免連網！E-Hentai 離線資料庫秒配與模糊搜尋**：只要指向 E-Hentai 離線 `api_dump.sqlite`（全程唯讀、不改動原檔），就能**零網路、零限流**透過「封面指紋比對＋標題＋頁數模糊匹配」一次幫整庫補齊標籤；搭配可選的本地模糊索引，在作品詳情頁點「**離線庫搜尋**」即可秒搜候選並自動套用中文標籤字典。
- **更好選的候選比對視窗**：詳情頁補全資訊時，預設顯示最精準的前 3 個候選（附語言、頁數與封面吻合標記），可一鍵展開全部結果，也能**直接在彈窗內改關鍵字重搜**，點選後才秒讀完整標籤。
- **更準確的檔名辨識與自動避開縮圖雜檔**：支援日文假名作者名轉換、繁簡日異體字比對與卷號防誤配（例如不會把第 1 集配成第 4 集）；掃描書庫時自動略過縮圖快取資料夾，保持書架乾淨。

---

## ✨ 為什麼好用？

### 1. 直接看壓縮檔與散圖資料夾，絕不改動原檔
- 原生支援 `.cbz`、`.zip`、`.cbr`、`.rar`、`.epub`、**散圖資料夾**（及選配 `.pdf`），就算副檔名寫錯也能自動辨識開啟。
- 全程只讀不改原檔；標題預設保留原始檔名，找書與排序一目了然。

### 2. 像網站一樣好逛的作品詳情與中文標籤
- 支援依作者、社團、原作、角色、標籤、語言快速篩選，內建星級評分、收藏夾、智慧收藏夾、搜尋歷史、多選批量整理與重複作品檢測。
- 支援貼上 nhentai / E-Hentai 網址或 6 位代碼匯入，也能一鍵線上或離線補齊資訊，搭配中文標籤字典即時翻譯。

<p align="center">
  <img src="docs/screenshots/detail.png" alt="DoujinVault 作品詳情與標籤頁" width="100%" />
</p>

### 3. 線上＋離線雙軌補全：封面秒配、改詞重搜超省心
- **可展開候選彈窗**：自動列出最接近的作品候選並標註中文／日文與封面吻合狀態，沒命中時直接在彈窗上方改關鍵字重搜即可。
- **可選配離線大庫**：設定好 E-Hentai `api_dump.sqlite` 後，可在設定頁一鍵「**離線批量秒配**」或建置本地模糊索引，完全不受網路與限流影響，而且對原檔嚴格唯讀（同步／磁力資料夾也能安心使用）。

<p align="center">
  <img src="docs/screenshots/candidates.png" alt="DoujinVault 可展開候選彈窗與即時改詞重搜" width="100%" />
</p>

<p align="center">
  <img src="docs/screenshots/settings_offline.png" alt="DoujinVault E-Hentai 離線資料庫模糊索引與批量秒配設定" width="100%" />
</p>

### 4. 順手又清晰的高畫質內建閱讀器
- 內建 **4 種模式**：適應寬度、適應高度、日漫雙頁（自動偵測跨頁與雙頁偏移微調）、縱向條漫。
- 依螢幕尺寸即時高畫質縮放，內建書籤、頁碼縮圖抽屜、自動翻頁、單頁另存／複製，並自動記住每本書的閱讀進度。

<p align="center">
  <img src="docs/screenshots/reader.png" alt="DoujinVault 內建雙頁閱讀器與頁碼抽屜" width="100%" />
</p>

### 5. 自訂電腦字體、支援手機區網閱讀、輕巧省電
- 在「偏好設定 → 外觀與畫質」直接搜尋並套用電腦中已安裝的任何字體（含更紗黑體、Maple 等）與字體大小，並提供即時預覽。
- 可手動開啟**區網 Web / OPDS 服務**，用同 Wi-Fi 的手機或平板直接翻閱電腦書庫；閒置時自動釋放快取、減少硬碟寫入。

<p align="center">
  <img src="docs/screenshots/settings_fonts.png" alt="DoujinVault 系統字體搜尋與即時預覽" width="100%" />
</p>

---

## 🚀 三步快速上手

1. **下載並開啟**：前往 [GitHub Releases](https://github.com/D9521/DoujinVault/releases/latest) 下載 `DoujinVault-v1.4.0-windows-x64.zip` 解壓（或直接下載獨立 `.exe`），雙擊 `doujinvault.exe` 即可使用。
2. **加入書庫資料夾**：點右上角「**設定**」→「**+ 新增資料夾**」→ 選取漫畫資料夾 → 點「**立即掃描**」（也可以直接把壓縮檔或資料夾拖進視窗匯入）。
3. **瀏覽與閱讀**：點封面進入詳情頁即可看標籤與全部頁碼縮圖，點「**開始閱讀**」或任一頁縮圖就能立刻翻閱。

---

## 🔎 搜尋與標籤小技巧

- **點擊標籤**：`左鍵` 單獨篩選 ｜ `Shift + 左鍵` 疊加條件 ｜ `右鍵` 開啟專屬選單（排除標籤、加入收藏夾、設為封面、複製名稱等） ｜ `中鍵` 或 `Ctrl + 左鍵` 直接複製。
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
- **自訂資料目錄（推薦給 Scoop 使用者）**：在「**設定 → 書庫與掃描**」點「**選擇資料目錄...**」，可安全遷移到任意磁碟，未來更新版本也不會遺失資料。
- **隨身碟可攜模式**：在 `doujinvault.exe` 同資料夾新建一個名為 `portable` 的空白檔案，所有資料就會固定存在程式旁的 `data` 資料夾中。

### 2. 怎麼使用 E-Hentai 離線資料庫（`api_dump.sqlite`）？
在「**設定 → 元數據與網路 → 離線元資料庫**」選取你的 `api_dump.sqlite` 並儲存即可。點「**離線批量秒配**」會自動幫尚未匹配的書目比對封面與標題；點「**建置模糊索引**」則會在本機資料目錄建立獨立的加速索引（完全不寫入原檔），之後在任意作品詳情頁點「**離線庫搜尋**」即可毫秒級模糊搜尋。

### 3. 想閱讀 `.pdf` 格式怎麼辦？
為了保持主程式小巧，PDF 解析元件採選配：前往 [pdfium-binaries](https://github.com/bblanchon/pdfium-binaries/releases) 下載 `pdfium-win-x64.tgz`，將裡面的 `bin/pdfium.dll` 放到 `doujinvault.exe` 同資料夾重開即可。其餘格式無需任何額外檔案。

### 4. 線上補全連不上網站怎麼辦？
在「**設定 → 元數據與網路**」可切換「系統代理 / 直接連線 / 自訂代理」，點「**測試連線**」即可檢查網路狀態；若想啟用外部以圖搜圖救回冷門譯名，也可於同一頁面填入免費的 SauceNAO API Key。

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
