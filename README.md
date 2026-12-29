# Intelligent DAM - 智慧型本地影音資產管理系統

## 專案概述

Intelligent DAM 是一款 Windows 平台下的高效能桌面應用程式，用於管理本地端的大量影片資產。系統透過「邏輯層」與「實體層」分離的架構，解決傳統檔案總管無法處理元資料（Metadata）的痛點。

## 核心功能

- **自動化攝取**: 監控下載目錄，自動完成「識別、刮削、改名、搬運」全流程
- **網路刮削**: 使用 AV_Data_Capture、StashDB 與 ThePornDB 獲取精確資料，可調整優先序
- **開放 AI 接口**: 透過本機 MCP 讓你選用的 AI 助手協助分類與查找；預設關閉，程式本身不內建 AI 模型
- **收藏整理**: 智慧片單、演員／片商別名合併、重複檔比較與空間回收、收藏健康報告
- **極致體驗**: 採用 Rust 打造零延遲後端，並實現類似 Stash 的滑鼠懸停預覽（Video Scrubbing）

## 技術堆疊

- **前端**: React + TypeScript + Vite + TailwindCSS
- **後端**: Rust + Tauri v2
- **資料庫**: SQLite
- **媒體處理**: FFmpeg
- **網路刮削**: AV_Data_Capture (Python)、StashDB API、ThePornDB API（預設關閉）

## 系統需求

- **支援平台**：Windows 10/11（正式產品／發行目標）。Linux 僅由 CI（`ubuntu-latest`）編譯與測試，不提供 macOS 支援或發行。
- Node.js 18+ 和 npm
- Rust 1.83+（與 `src-tauri/Cargo.toml` 的 `rust-version` 一致；依賴樹中 `pest`／`icu_*` 等宣告的最低版本）。**MSRV 1.83 僅在使用已提交的 `src-tauri/Cargo.lock` 並以 `cargo … --locked` 建置時成立**；未鎖定解析時依賴可能拉取較新的 `rust-version`）
- Python 3.x (用於 AV_Data_Capture)。非 Windows（含 Linux CI）測試／刮削會呼叫 `python3`；Windows 使用 `python`（見 `src-tauri/src/scraper.rs` 的 `python_bin`）
- FFmpeg (用於媒體處理)

## 安裝步驟

### 1. 安裝依賴

```bash
# 安裝前端依賴
npm install

# Rust 依賴會在首次編譯時自動下載
```

### 2. 安裝 FFmpeg

**Windows:**
- 下載 FFmpeg 並解壓到系統路徑，或使用 Chocolatey: `choco install ffmpeg`

**Linux（僅 CI／開發建置）:**
```bash
sudo apt-get install ffmpeg  # Debian/Ubuntu
sudo yum install ffmpeg      # CentOS/RHEL
```

### 3. 設定 AV_Data_Capture (可選)

1. 下載 [AV_Data_Capture](https://github.com/YEreed/AV_Data_Capture)
2. 在應用程式的「設定」頁面中配置 AV_Data_Capture 的路徑
3. 需要自訂時（例如代理伺服器），把 `config.ini` 放在程式資料夾的 `avdc` 子資料夾；`main_mode` 請維持 `1`，輸出資料夾請維持相對路徑

AV_Data_Capture 會搬移並改名收到的影片，所以程式只給它一個同名的空檔案，不會交出原始影片。

## 環境變數（正式發行亦生效）

Watcher 寫入完成偵測（`file_stability`）可透過下列變數覆寫；未設定時使用括號內預設。數值過低會被抬到下限；無法解析的值會忽略。正式路徑 `StabilityOptions::from_env`（Watcher 預設）以行程內 `OnceLock` 快取，**同一行程只讀 env 並透過 `app_log`／`ErrorLog`（`level=warn`、category=`stability`）印出一次**；測試用 `from_lookup` 每次都會重新評估。

| 變數 | 預設 | 下限 | 說明 |
| --- | --- | --- | --- |
| `IDAM_STABILITY_POLL_MS` | 500 | 50 | 輪詢間隔（毫秒） |
| `IDAM_STABILITY_CHECKS` | 3 | 2 | 連續不變的 size+mtime 次數 |
| `IDAM_STABILITY_TIMEOUT_SECS` | 120 | 5 | 總等待逾時（秒） |
| `IDAM_STABILITY_MISSING_GRACE_MS` | 5000 | 1 | 路徑暫時消失的寬限（毫秒） |
| `IDAM_STABILITY_HELD_DEGRADE_MS` | 30000 | — | size+mtime 已穩定、但檔案仍被其他程式開啟時，超過此時間會先登記到片庫；等寫入的程式關閉檔案後，才讀取內容、刮削與搬移。`0` 表示不提前登記，一律等檔案關閉。請設成小於 timeout，否則逾時會先到（會發出 warn），登記時間會更晚 |

其他既有覆寫（節錄）：`IDAM_NEAR_PHASH_MAX_DISTANCE`、`IDAM_QUEUE_CONCURRENCY`、`IDAM_PIPELINE_*`、`IDAM_PHASH_BATCH_SIZE`（掃描匯入時每批寫入幾支 phash，預設 `1`、下限 `1`）。

## 開發模式

```bash
# 啟動開發伺服器
npm run dev

# 或使用 Tauri 開發模式（會同時啟動前端和後端）
npm run tauri dev
```

### 開發／測試：Python 解譯器

AV_Data_Capture 刮削與相關測試會透過 `python_bin()` 啟動 Python：

- **Windows**：`python`
- **非 Windows**（含 Linux CI）：`python3`

請在 Linux／macOS 開發機與 CI 映像確保 `python3` 在 `PATH` 中（不必另設 `python` 別名）。

### 開發者備註：SQLite schema / DuplicateTombstones

- Schema 以 `PRAGMA user_version` 遷移：`v4` = `SuspectedDuplicates`，`v5` = `DuplicateTombstones`（含 `size`）+ `Files.organized_at`。
- 若本機 DB 來自中間 commit（例如曾把 tombstones 建在 v4，或 v5 尚無 `organized_at`），開檔時會冪等 `ALTER TABLE`／backfill；舊 tombstone 列的 `size` 可為 NULL。
- Near-phash 自動刪除／標記時，被保留的列是「phash 先算完」的那一筆，不一定是較小的 id。
- 部分早期實驗 schema 可能仍有未使用的 `keeper_phash` 欄位；應用程式只讀寫 `path` / `size` / `phash` / `keeper_id`，不會再寫入 `keeper_phash`。若 schema 怪異，刪除本機 `intelligent_dam.db` 讓應用重建即可。

## 建置

```bash
# 建置前端
npm run build

# 建置 Tauri 應用程式
npm run tauri build
```

## 使用說明

### 1. 掃描目錄

1. 開啟應用程式
2. 進入「設定」頁面
3. 設定要掃描的目錄路徑
4. 點擊「掃描目錄」按鈕
5. 系統會自動掃描目錄中的所有影片檔案並入庫

**自動監控**：在「設定」的「目錄監控」按「開始監控」後，新增到這些目錄的影片會在寫入完成後自動入庫、刮削、依模板改名搬移並產生預覽。勾選「開啟程式時自動開始監控」並儲存設定後，開啟程式就會自動開始（預設關閉）。找不到資料夾或磁碟沒接上時，程式照常開啟，並顯示沒有監控的原因。

每次開始監控時，也會補處理沒有監控的期間新增的影片，流程和新檔案相同。尚未入庫的影片改名或移動後，也算新影片。以下情況不會自動處理，只在「目錄監控」顯示數量，由你決定：

- 第一次監控某個資料夾時，原本就在裡面的影片；同一個路徑換成另一顆磁碟，也算第一次
- 紀錄已從片庫移除，又出現在原處的影片
- 原本被排除規則擋下，改了規則才看得到的影片
- 一次超過 50 部新影片

選「入庫並刮削」時檔案留在原處，要搬移再到片庫用「整理」選單的「預覽整理」確認，搬移後可以還原。選「不用處理」則不再詢問。

### 2. 瀏覽檔案

- 在「片庫」頁面查看所有已掃描的影片；左側導覽可切換頁面與深淺色
- 滑鼠懸停在影片卡片上可預覽（需要先生成預覽）
- **一鍵整理**：在「整理」選單中，對媒體庫可整理檔案 enqueue 刮削→模板搬運→預覽（既有任務佇列）
- **批量操作**：勾選多個檔案後可批量刮削／預覽／整理

### 3. 手動整理

1. 進入「手動整理」頁面
2. 選擇要整理的檔案
3. 點擊「網路刮削」自動獲取元資料
4. 或手動編輯元資料後點擊「儲存」

「還原本檔上一批」會撤銷這部影片最近一次的資料變更。若那次變更同時改了多部影片，會先顯示數量並確認，還原時全部一起回到變更前。

### 4. 生成預覽

在手動整理頁面中，選擇檔案後點擊「生成預覽」按鈕，系統會使用 FFmpeg 生成 Sprite Sheet 用於懸停預覽。

### 5. 錯誤日誌

「錯誤日誌」分頁可查看刮削／FFmpeg／搬運失敗紀錄（SQLite `ErrorLog`）。

路徑碰撞選擇「覆蓋」時，被取代的舊檔會移到**資源回收筒**，檔名後面多了 `.idam-bak`，還原後刪掉這段即可。網路磁碟、隨身碟等沒有回收筒的位置不會刪除舊檔，而是以 `.idam-bak` 留在原資料夾，並記到錯誤日誌。

若程式在寫入資料庫前當機，同目錄也可能留下 `.idam-bak`（被覆蓋檔的備份）。覆蓋還沒完成時，下次啟動會自動把原檔放回原位；已經完成時**不會自動刪除**備份，請先確認目的地的影片能正常播放，再到檔案總管手動刪除。若留下 `.idam-bak`（或 `.idam-bak-N`），之後對同一目的地的覆寫復原可能被拒絕，錯誤日誌會標出 bak 路徑。

### 6. 設定

- 掃描／監控目錄可用「瀏覽…」選擇資料夾（Tauri dialog）
- 「測試 FFmpeg／AVDC／StashDB」可檢查二進位、腳本路徑與 URL 可達性
- 「番號規則」可自訂番號的辨識方式，由上往下比對，都不符合時使用內建規則；可輸入檔名測試。規則寫錯時無法儲存；若直接改壞 `settings.json`，該條會略過並記到錯誤日誌

自訂規則範例：

| 正則 | 輸出格式 | 檔名 | 結果 |
|---|---|---|---|
| `(T28)[-_]?(\d{3})` | `$1-$2` | `t28567.mp4` | `T28-567` |

輸出模板使用 `{{number}}` 時，改規則後再次整理或自動處理既有影片，路徑可能跟著改變。

### 7. 智慧片單

在「片庫」按「篩選」，設定評分、解析度、片長、觀看紀錄等篩選條件後，點「存成片單」。片單存的是條件，內容會隨收藏自動更新。

### 8. 演員／廠商別名合併

在「演員」或「廠商」頁勾選兩個以上名稱，選擇主要名稱後合併。之後刮削或手動輸入舊名稱會自動歸入主要名稱，用舊名稱也搜尋得到。可從最近一次開始逐次還原。合併不會搬移或改名既有檔案。

### 9. 重複檔與空間回收

「重複檔」頁並排比較疑似重複的影片。選擇保留其中一個後，評分、播放紀錄與標籤會併入保留的影片，另一個移到**資源回收筒**，不會永久刪除；網路磁碟、隨身碟等沒有回收筒的位置會停止並告知。清空回收筒後才會真正釋出空間。

### 10. 新作與想要清單

在「演員」或「廠商」頁按「追蹤」，之後出現的作品會列在「新作」頁，可標記「想要」或「略過」。想要清單也能手動輸入番號；片庫已有的作品會標示「已入庫」。

- 來源為設定中的 StashDB（或相容站台）與 ThePornDB，至少一個要開啟並填好金鑰；查詢時會傳送追蹤對象的名稱或 ID
- 按「追蹤」會到每個可用的來源各找一次，其中一個失敗不影響另一個。已追蹤的對象要加入另一個來源，請先取消再重新追蹤
- 沒有番號的作品無法跨來源比對，可能各列一次
- 「追蹤中」也能加入公開的 RSS 或 Atom 網址，不需要 API key；不登入、不使用 cookie，含帳號密碼的網址會被拒絕
- 同番號的作品不論來自幾個來源都合成一張卡，標記一次就全部生效
- 第一次追蹤只記錄既有作品，不會列為新作
- 可按「立即檢查」，或到設定開啟「每天自動檢查」（預設關閉，程式開啟時才會執行）
- 只列出與記錄作品，不會下載影片
- **從瀏覽器加入**：「想要」分頁提供一段書籤網址，加到瀏覽器後，在網頁上選取番號（或直接用網頁標題）按一下就會加入。書籤透過 `idam://want?text=…` 連結傳給本程式；連結只能加入想要清單，其他形式一律拒絕
- `idam://` 由安裝程式註冊；未經安裝直接執行的版本無法使用。程式一次只會開一個視窗，再次啟動會切換到已開啟的視窗

### 11. 口味

「口味」頁依評分與播放紀錄，列出偏好的演員、廠商與標籤，並從片庫推薦還沒看過的影片。

- 只用本機資料，不需要網路
- 至少要有 5 部評分或播放過的影片
- 只計入從本程式開啟的播放
- 沒有看片趨勢與系列偏好：片庫沒有每次播放的時間紀錄，也沒有系列欄位

### 12. 播放牆

片庫工具列的「播放牆」把目前篩選的影片排成一整面封面，拖動、滾輪或方向鍵都能移動，點封面就在原位播放。

- 同番號的檔案合成一格，播放中可切換分卷（CD1／CD2）與解析度；一卷播完會自動接下一卷
- Esc 先關播放器，再按一次回到片庫
- 播放滿 10 秒或播到結尾才計入播放次數
- 能否在程式內播放取決於系統的 WebView，不支援的格式請按「預設播放器」
- 影片旁的同名字幕（`影片.srt`、`影片.zh.ass` 等，支援 SRT／ASS／SSA／VTT）會自動載入，也能手動選檔；「字幕」可調字型、字號、顏色與背景。ASS 只取文字，不含特效與位置
- 在設定開啟「線上字幕」後，「字幕」面板可依番號到 SubtitleCat 找字幕（可能為機器翻譯），把中文版存在影片旁；預設關閉，關閉時不連線
- 整理搬移或還原影片時，同名字幕會一起搬移並改名；目的地已有同名字幕時不覆蓋，字幕留在原處並記入錯誤日誌

### 13. 健康報告

統計缺封面、缺資料、缺預覽圖、低畫質、無法讀取影音資訊、檔案缺失與疑似重複的影片數，點數字可開啟對應清單。

### 14. AI 接口（MCP）

1. 在「設定」頁勾選「允許這台電腦上的 AI 助手查詢與協助分類」並儲存。
2. 複製畫面上的連線設定，加到支援 MCP（stdio）的 AI 助手。

| 工具 | 作用 | 權限 |
| --- | --- | --- |
| `search_library`、`get_video`、`list_names`、`list_smart_lists`、`health_report` | 查找影片、名稱、片單與統計 | 唯讀 |
| `add_tags` | 新增標籤，標示為 AI 加入 | 直接生效，可在設定頁整批還原 |
| `propose_details` | 建議標題、廠商、演員 | 進入「待複核」，由使用者決定 |
| `create_smart_list` | 建立新的智慧片單 | 直接生效，不能改動既有片單 |

- 不提供搬移、改名、刪除與確認重複檔的工具。
- 不開網路埠，只在本機以 stdio 溝通；回傳檔名與所在資料夾名稱，不提供完整路徑。
- 本程式不會主動上傳資料，但 AI 助手查到的內容會交給它所連接的 AI 服務。使用雲端服務時，這些資料會離開這台電腦。

### 15. 命令列工具（idam）

`idam` 與主程式安裝在同一個資料夾，在該資料夾開啟終端機執行 `idam help` 可看完整用法。主程式至少要先開啟過一次。

```bash
idam search 海邊 --tag 收藏 --unplayed   # 搜尋；加上 --json 供腳本使用
idam show 12                             # 影片詳情
idam tag 海邊 12 15                      # 加標籤
idam follow actor 名稱                   # 追蹤；idam check 立即檢查新作
idam want ABC-123                        # 加入想要清單
idam organize                            # 預覽整理，不搬移
idam organize apply                      # 搬移；idam organize undo 還原上一批
```

- 查詢、標籤、追蹤與想要清單在主程式開啟時也能用。
- 搬移與還原需先關閉主程式，並在終端機輸入檔案數確認；從管線或其他程式執行會被拒絕。搬移進行中也無法開啟主程式。
- 不提供掃描、刮削與刪除。
- 會顯示完整路徑。這個工具供你自己操作；要讓 AI 助手使用請改用上面的 AI 接口。

### 16. 錯誤回報

預設關閉，可在「設定」的「日誌」區塊開啟；安裝檔建置時沒有設定 Sentry 位址就不會出現這個選項。

- 只傳送程式版本、作業系統與處理器架構、錯誤類別，以及程式自己寫的錯誤文字與錯誤代碼。
- 冒號之後的內容、引號內的名稱、路徑、檔名與番號都會先移除，所以不含片名與演員。
- 同一種錯誤每次執行只傳一次，最多 20 筆。關閉時不會連線。
- 不傳送 IP 欄位，但 Sentry 伺服器仍會看到連線來源；建議在 Sentry 專案開啟「Prevent Storing of IP Addresses」。

建置時以環境變數 `IDAM_SENTRY_DSN` 指定 Sentry 專案的 DSN；GitHub 上由同名的 repository variable 提供給 `release-windows.yml`。

## 專案結構

```
intelligent-dam/
├── src/                      # 前端 React 應用
│   ├── components/           # React 組件
│   ├── utils/                # 共用函式
│   ├── api.ts                # Tauri API 調用
│   └── types.ts              # TypeScript 類型定義
├── src-tauri/                # Tauri 後端
│   ├── src/
│   │   ├── lib.rs            # 主程式與啟動流程
│   │   ├── commands.rs       # Tauri 命令
│   │   ├── database.rs       # 資料庫與 schema 遷移
│   │   ├── watcher.rs        # 目錄監控
│   │   ├── pipeline.rs       # 入庫、刮削、搬移、預覽流程
│   │   ├── task_queue.rs     # 背景任務佇列
│   │   ├── scanner.rs        # 檔案掃描
│   │   ├── scraper.rs        # 網路刮削
│   │   ├── batch_organize.rs # 整批整理與還原
│   │   ├── follows.rs        # 新作與想要清單
│   │   ├── mcp_server.rs     # AI 接口
│   │   ├── cli.rs            # 命令列工具 idam
│   │   ├── error_report.rs   # 錯誤回報（預設關閉）
│   │   └── ffmpeg.rs         # FFmpeg 整合
│   ├── tests/                # 整合測試
│   └── Cargo.toml            # Rust 依賴
├── docs/adr/                 # 設計決策
└── package.json              # Node.js 依賴
```

## 資料庫結構

系統使用 SQLite 儲存資料，主要的表如下（完整結構見 `src-tauri/src/database.rs`）：

- `Files`: 檔案索引表（物理層）
- `Metadata`: 元資料表（邏輯層）
- `Tags`: 標籤表
- `FileTags`: 檔案標籤關聯表
- `Jobs`: 背景任務佇列
- `OrganizeBatches`／`OrganizeBatchItems`: 整批整理紀錄，供還原
- `MetadataChangeBatches`／`MetadataChangeItems`: 資料變更紀錄，供還原
- `ErrorLog`: 錯誤日誌
- `SmartLists`: 智慧片單條件
- `NameAliases`／`NameMerges`: 演員與廠商別名、合併還原紀錄
- `AiTagBatches`／`AiTagItems`: AI 加入的標籤批次
- `WatchSeen`: 監控看過的資料夾，以及等你決定或不處理的影片
- `RelinkedPaths`: 紀錄改由另一份相同檔案接手前的路徑，原檔案回來時列為疑似重複
- `UnfinishedFiles`: 已登記、但還在寫入的檔案，寫完後才處理

資料庫檔案位置：應用程式資料目錄下的 `intelligent_dam.db`

新版程式第一次開啟舊資料庫時會先升級，升級後舊版程式就無法開啟。升級前會自動留一份副本 `intelligent-dam-backup-<時間>-pre-upgrade-v<升級前的資料庫版本>.db`，放在備份資料夾（無法寫入時改放應用程式資料目錄的 `backups`），不會自動刪除。要退回舊版時，先關閉程式並安裝舊版，把 `intelligent_dam.db` 與同名的 `-wal`、`-shm` 檔移到別處，再把副本改名為 `intelligent_dam.db` 放回原位。

## 已知限制

- 開啟程式後才接上的磁碟不會自動開始監控，需按「開始監控」
- 監控中的資料夾斷線後，重新接上會自動繼續監控。但斷線期間若儲存設定或重按「開始監控」，不在的資料夾會先排除，接回後要再按一次
- 磁碟掛在固定資料夾（例如 Linux 的 fstab）時，拔除後資料夾仍在，會繼續顯示監控中，看不出磁碟已離線
- Windows 一次搬入大量檔案、超過系統通知的上限時，可能漏掉部分影片，下次開始監控時才會補上
- 以前從回收筒匯入的紀錄不會自動消失，需自行移除
- 監控時自動搬移的影片不會覆蓋既有檔案，但沒有一鍵還原；想先確認再搬移，請不要開啟監控，改用掃描與「預覽整理」
- 沒下載完的影片若已使用正式檔名（沒有 `.part` 之類的暫存副檔名），而下載工具當時沒有執行，會被當成已下載完成
- 不做即時轉碼；系統不支援的影片格式請用預設播放器開啟
- 不內建 AI 模型（ONNX／CLIP）與向量搜尋；AI 協助由使用者自選的助手透過 MCP 提供
- 不提供手機與網頁存取，也不下載影片
- 安裝檔未簽章，安裝時可能出現 SmartScreen 警告

## 開發路線圖

- **第一階段**: MVP 基礎建設 ✅
- **第二階段**: 自動化與監控 ✅
- **第三階段**: 開放 AI 接口（本機 MCP ✅；命令列工具 ✅）

詳細缺口、階段對照、建議優先序與 checklist 見 **[ROADMAP.md](./ROADMAP.md)**。

## 授權

本專案為個人專案，僅供學習和研究使用。

## 貢獻

歡迎提交 Issue 和 Pull Request！
