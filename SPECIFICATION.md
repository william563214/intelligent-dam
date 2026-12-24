# 專案規格書：智慧型本地影音資產管理系統 (Intelligent DAM)

## 1. 專案概述 (Project Overview)

本專案旨在開發一款 Windows 平台下的高效能桌面應用程式，用於管理本地端的大量影片資產。系統透過「邏輯層」與「實體層」分離的架構，解決傳統檔案總管無法處理元資料（Metadata）的痛點。

### 核心價值主張

- **自動化攝取 (Auto-Ingestion)**: 監控下載目錄，自動完成「識別、刮削、改名、搬運」全流程。
- **開放 AI 接口 (Open AI Interface)**: 以網路刮削取得精確資料，並開放本機 MCP 接口，讓使用者自選的 AI 助手協助分類與查找。程式不內建 AI 模型，也不主動上傳資料；接口預設關閉。
- **極致體驗**: 採用 Rust 打造零延遲後端，並實現類似 Stash 的滑鼠懸停預覽 (Video Scrubbing)。

## 2. 系統架構設計 (System Architecture)

採用 Tauri v2 架構，確保前端的現代化開發體驗與後端的原生效能。

### 2.1 技術堆疊 (Tech Stack)

| 層級 | 技術選型 | 關鍵套件/庫 | 選擇理由 |
|------|---------|------------|---------|
| 表現層 (Frontend) | React + TypeScript | Vite, TailwindCSS | 現代化 UI，開發效率高，組件豐富。 |
| 應用層 (Host) | Tauri (Rust) | tauri, tauri-plugin-dialog, tauri-plugin-deep-link | 極致輕量 (相較 Electron)，安全性高，原生整合。 |
| 邏輯核心 (Backend) | Rust | tokio (非同步), notify (監控) | 記憶體安全，適合處理高併發 I/O 與運算。 |
| 資料層 (Data) | SQLite | rusqlite | 單一檔案資料庫，全文搜尋使用 FTS5。 |
| 媒體處理 | FFmpeg | std::process::Command | 業界標準，用於截圖、生成 Sprite Sheet、讀取影音資訊。 |
| AI 接口 | MCP (stdio) | serde_json | 僅本機、不開網路埠；模型由使用者自選。 |

## 3. 功能模組規格 (Functional Specifications)

### 3.1 自動攝取與整理引擎 (Ingestion Engine)

系統在背景運行一個 Watcher Service，由使用者在設定頁按「開始監控」啟動，或設定為隨程式自動啟動（預設關閉）。資料夾不存在時程式照常開啟，並顯示沒有監控的原因。

#### 監控
- 監聽指定資料夾 (如 Downloads) 的 Created 與 Moved 事件。
- 穩定性檢測: 檔案大小與修改時間連續數次不變，且沒有其他程式正在寫入，才開始處理。
- 每次開始監控時，找出沒有監控的期間新增的影片，走和新檔案相同的流程。以下影片不自動處理，只顯示數量並詢問：第一次監控某個資料夾（或同一路徑換了磁碟）時原有的、紀錄移除後又出現在原處的、原本被排除規則擋下的，以及一次超過 50 部的新影片；使用者同意後只入庫與刮削，搬移走可還原的整理預覽。

#### 刮削 (Scraping)
- 基於番號、檔名或 PHash 查詢 AV_Data_Capture、StashDB、ThePornDB；各來源可單獨開關並調整優先序，一個來源失敗會改用下一個。
- 若成功：獲取標題、封面、標籤、演員。
- 若失敗：標記為 Scrape_Failed，等待使用者重試、手動編輯，或由 AI 助手提出建議。

#### 搬運 (Organization)
- 目的地已有檔案時停下，由使用者選擇加後綴、跳過或覆蓋；覆蓋時舊檔移到資源回收筒，沒有回收筒的位置改名保留。
- 支援 Handlebars 模板路徑，例如：`D:/Library/{{studio}}/{{date}}_{{title}}.{{ext}}`。
- 自動建立目錄並移動檔案。

### 3.2 媒體體驗與預覽 (Media Experience)

#### Sprite Sheet 生成
- 針對每個影片，背景調用 FFmpeg 生成拼接圖 (VTT Sprites)；密度可選 5x5、10x10（預設）、10x15。
- 互動: 滑鼠懸停於進度條時，即時顯示該時間點的預覽畫面 (仿 Stash/YouTube 體驗)。

#### 播放
- 程式內播放取決於系統的 WebView；不支援的編碼改用系統預設播放器。
- 不做即時轉碼。

### 3.3 AI 接口 (MCP)

AI 助手以 `intelligent-dam --mcp <應用程式資料目錄>` 啟動接口，經 stdio 溝通。權限分級見 [ADR 0001](./docs/adr/0001-mcp-cli.md)。

- **查找**：以篩選條件、名稱與智慧片單查詢；不提供完整磁碟路徑，也不傳送影像。
- **分類**：可新增標籤（標示為 AI 加入、整批可還原）與建立智慧片單。
- **建議**：標題、片商、演員只寫入 `metadata_merge_pending`，由使用者複核。
- **不提供**：搬移、改名、刪除、確認重複檔、修改使用者的片單。

### 3.4 命令列工具 (idam)

獨立執行檔，與主程式共用同一個資料庫與設定，供使用者在終端機操作。

- **隨時可用**：搜尋、詳情、健康報告、加標籤、追蹤與想要清單、整理預覽。
- **需關閉主程式**：整理的套用與還原。先列出清單，由使用者在終端機輸入檔案數確認。主程式執行時持有 `idam.lock`，工具搬移時也持有它，兩者不會同時搬移檔案。
- **不提供**：掃描、刮削、刪除。

## 4. 資料庫設計 (Database Schema)

使用 SQLite，以 `PRAGMA user_version` 遷移（目前為 22）。以下只列核心資料表的基本欄位，完整結構以 `src-tauri/src/database.rs` 為準。

```sql
-- 1. 檔案索引表 (物理層)
CREATE TABLE Files (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    path TEXT NOT NULL UNIQUE,  -- 當前實際儲存路徑
    size INTEGER,
    created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
    phash TEXT,                 -- 感知雜湊 (用於偵測重複影片)
    status TEXT DEFAULT 'ready'  -- 合法值見 8.4
);

-- 2. 元資料表 (邏輯層)
CREATE TABLE Metadata (
    file_id INTEGER PRIMARY KEY,
    title TEXT,
    studio TEXT,
    release_date TEXT,
    summary TEXT,
    cover_image TEXT,
    sprite_sheet_path TEXT,     -- 預覽拼圖路徑
    source_type TEXT,           -- 資料來源，例如 'scraped' (網路)
    FOREIGN KEY(file_id) REFERENCES Files(id)
);

-- 3. 標籤與分類
CREATE TABLE Tags (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,         -- 同名可存在於不同 category
    category TEXT               -- 'Actor', 'Genre', 'Studio', 'Tag'
);

CREATE TABLE FileTags (
    file_id INTEGER,
    tag_id INTEGER,
    confidence FLOAT DEFAULT 1.0, -- 目前一律為 1.0
    PRIMARY KEY (file_id, tag_id),
    FOREIGN KEY(file_id) REFERENCES Files(id),
    FOREIGN KEY(tag_id) REFERENCES Tags(id)
);
```

## 5. 自動化工作流程邏輯 (Automation Workflow)

這是 Rust 後端的核心邏輯流程圖：

1. **觸發 (Trigger)**: notify 偵測到 Downloads/new_video.mp4。
2. **等待 (Wait)**: 輪詢檔案大小與修改時間，穩定且沒有程式正在寫入後才繼續 (代表下載軟體已釋放檔案)。
3. **指紋 (Hash)**: 計算 PHash，並比對是否為疑似重複。
4. **決策分支 (Decision)**:
   - 呼叫 API 搜尋。
     - 成功: 寫入 Metadata 表 (source='scraped')。
     - 失敗: 標記為 `scrape_failed`，等待使用者處理。
5. **執行搬運 (Action)**: 
   - 讀取設定檔中的 Output_Template。
   - 先記下目的地再移動檔案，中途當機時下次啟動會接續完成；不覆寫既有檔案。
   - 更新 Files 表中的 path 欄位。
6. **後處理 (Post-Processing)**: 
   - 生成 Sprite Sheet (用於 UI 預覽)。
   - 以 Tauri 事件通知前端更新進度與片庫。

## 6. 開發階段規劃 (Roadmap)

### 第一階段：MVP 基礎建設 (Foundation) ✅

**目標**: 可用的檔案瀏覽器，手動整理功能。

**工作**:
- ✅ 搭建 Tauri + React 框架。
- ✅ Rust 實作 scanner (掃描現有資料夾入庫)。
- ✅ 整合 rusqlite 與基礎 Schema。
- ✅ FFmpeg 生成縮圖與 Sprite Sheet (最優先實作，確保體驗)。
- ✅ 整合 AV_Data_Capture 作為主要刮削工具。
- ✅ 整合 StashDB 作為備選刮削方案。

### 第二階段：自動化與刮削 (Automation & Scraping) ✅

**目標**: 實現「監控 -> 刮削 -> 搬運」流程。

**工作**:
- ✅ Watcher 監控模組。
- ✅ 刮削來源：AV_Data_Capture、StashDB、ThePornDB。
- ✅ Handlebars 路徑重命名邏輯。
- ✅ 背景任務佇列、整批整理預覽與還原。

### 第三階段：開放 AI 接口 (AI Interface)

**目標**: 讓使用者自選的 AI 助手協助分類與查找。

**工作**:
- ✅ 本機 MCP 接口（stdio），預設關閉。
- ✅ AI 標籤整批還原；標題、片商、演員走既有複核流程。
- ✅ 命令列工具 `idam`：查詢、低風險寫入、整理預覽／套用／還原。

**不做**: 內建 ONNX／CLIP 模型、向量資料庫。

## 7. 網路刮削整合

### 7.1 AV_Data_Capture 整合

本專案整合了 [AV_Data_Capture](https://github.com/YEreed/AV_Data_Capture) 作為主要刮削工具。

**實作方式**: 透過 `std::process::Command` 調用 Python 腳本

**前置需求**:
- 系統需安裝 Python 3.x
- AV_Data_Capture 需下載至本地，並在設定頁指定腳本路徑

**檔案安全**: AV_Data_Capture 會搬移收到的影片，因此只給它一個同名的空檔案，不交出原始影片。

**輸出解析**:
- AV_Data_Capture 會在輸出目錄生成 NFO 檔案
- 解析 NFO 取得：title, actor, studio, release_date, cover_image, tags

### 7.2 StashDB API 整合

**實作方式**: 官方 GraphQL，以 ApiKey 驗證；已知 scene id 時用 `findScene`，否則以 PHash 查 `findScenesBySceneFingerprints`

### 7.3 ThePornDB API 整合

**實作方式**: 官方 REST，以 Bearer token 驗證；預設關閉。有多筆結果時由使用者選擇

**預設優先順序**: AV_Data_Capture → StashDB → ThePornDB（已開啟時）→ 標記為 `scrape_failed`

## 8. 技術細節

### 8.1 FFmpeg 整合

- **縮圖生成**: `ffmpeg -ss {秒} -i input.mp4 -frames:v 1 output.jpg`
- **Sprite Sheet**: `ffmpeg -i input.mp4 -vf "fps={格數/片長},scale=160:90,tile=10x10" output.jpg`，畫格平均分布在整部影片
- **VTT 檔案**: 自動生成對應的 WebVTT 檔案用於前端預覽

### 8.2 錯誤處理

- 一個來源失敗 → 嘗試下一個已開啟的來源
- 全部失敗 → 標記為 `scrape_failed`，等待使用者重試、手動編輯或 AI 助手建議
- FFmpeg 失敗 → 記錄錯誤，不阻塞主流程

### 8.3 配置管理

- 儲存在應用程式資料目錄的 `settings.json`
- 包含：掃描目錄、刮削來源與金鑰、輸出模板、番號規則、佇列與介面選項。金鑰只存本機，不回傳前端

### 8.4 檔案狀態機（Files.status）

合法值：`processing` / `ready` / `scrape_failed` / `missing` / `suspected_duplicate` / `path_collision`。

| 事件 | 轉換 |
| --- | --- |
| 刮削／預覽進行中 | → `processing` |
| 刮削成功 | → `ready` |
| 所有刮削來源失敗 | → `scrape_failed` |
| 與既有影片疑似重複 | → `suspected_duplicate`，等使用者確認 |
| 搬移目的地已有檔案 | → `path_collision`，等使用者選擇加後綴、跳過或覆蓋 |
| 列表發現路徑不存在 | → `missing` |
| 掃描需補 phash（非失敗態） | → `processing` → `ready` |
| 掃描補 phash 且已是 `scrape_failed` | **維持** `scrape_failed`（不得因 phash 升為 ready） |

**missing 復現**：路徑再次出現（reconcile／rescan）時回到 `ready`。此行為**不保留**先前的 `scrape_failed` 歷史；若檔案在 missing 前曾刮削失敗，復現後需重新刮削才會再進入 `scrape_failed`。

寫入路徑透過轉換白名單拒絕非法跳轉（例如 `missing` → `processing`）。

### 8.5 去重策略（path／phash，issue #11）

| 維度 | 策略 |
| --- | --- |
| **Path** | `Files.path` 為 `UNIQUE`。掃描與 Watcher ingest 皆走 upsert：同路徑不會產生第二列；更新 size、`COALESCE` 保留既有 phash；`missing` → `ready`。**Known path with no phash job**（`!is_new` 且本輪無 phash job）：Watcher **不 enqueue** pipeline。 |
| **Phash** | 64-bit hex，以 Hamming distance 比較。**完全相同（0）**：略過匯入並記錄，保留既有列。**相近（1 到 `near_phash_max_distance()`，預設 4，可在設定調整或用環境變數 `IDAM_NEAR_PHASH_MAX_DISTANCE` 覆寫）**：保留新列並標為 `suspected_duplicate`，由使用者確認，不自動處理。 |
| **Orphan / 迴圈** | 刪暫存列後磁碟檔仍在。立即對該 path 做 **PathSuppress（TTL，預設約 90s，與 pipeline 搬運共用）**；Watcher／scan 在 TTL 內略過該 path，避免 ingest→phash→delete→再 notify 迴圈。TTL 過後可再入庫（需明確操作或重新掃描）；非永久隔離。 |
| **套用點** | (1) import 時若已帶 precomputed phash；(2) `write_phashes` 寫回計算結果後。後續 pipeline 若發現 file_id 已刪則 soft-skip。 |
| **比較與回收** | 「重複檔」頁並排比較，合併評分、播放紀錄與標籤後，把不保留的檔案移到資源回收筒；動手前重查檔案大小與修改時間，回收筒不可用時停止。 |
| **非目標** | 自動清理、永久刪除、永久 quarantine UI。 |

## 9. 已知限制

- 開啟程式後才接上的磁碟，需手動開始監控
- 不做即時轉碼
- 不內建 AI 模型與向量搜尋
- 不提供手機與網頁存取，也不下載影片

## 10. 授權與貢獻

本專案為個人專案，僅供學習和研究使用。

歡迎提交 Issue 和 Pull Request！

