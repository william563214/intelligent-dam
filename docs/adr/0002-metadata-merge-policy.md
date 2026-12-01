# ADR 0002：元資料合併策略（只補空欄、覆蓋需複核、手動鎖定）

- 狀態：**Accepted**（威廉於 2026-12-02 同意）
- 日期：2026-12-01
- 追蹤：Issue [#77](https://github.com/william563214/intelligent-dam/issues/77)
- 相關：[#97](https://github.com/william563214/intelligent-dam/issues/97)（來源優先序）、[#103](https://github.com/william563214/intelligent-dam/issues/103)（多筆結果挑選）、[#108](https://github.com/william563214/intelligent-dam/issues/108)（來源 ID）、[#110](https://github.com/william563214/intelligent-dam/issues/110)（批次編輯）、[#72](https://github.com/william563214/intelligent-dam/issues/72)（Unicode 正規化精神）、ADR [0001](./0001-mcp-cli.md)
- 授權限制：參考 Stash／peach-mitao/peach（AGPL-3.0）——**只參考概念，不得複製其程式碼，以 Rust 自行重寫**。
- 本 ADR 僅決策規則與資料模型方向；威廉已於 2026-12-02 同意本文件。實作另開 PR，不以本文件合入視為功能完成。
- Schema 現況：程式在 #108 合入前為 **v8**（#73 `OrganizeBatches`／`OrganizeBatchItems`）。#108 占用 **v9**（`ScrapeSourceIds`）；本 ADR（#77）實作升 **v10**。詳見第 8 節。

## 背景

現況（`src-tauri/src/scraper.rs`、`database.rs`、`pipeline.rs`）：

- 刮削結果經 `to_database_metadata` 轉成 `Metadata`，再由 `persist_scrape_success` 在單一 `BEGIN IMMEDIATE` 交易內呼叫 `update_metadata` 與 `apply_scraped_tags`。
- `update_metadata` 對 `title`／`studio`／`release_date`／`summary`／`cover_image`／`source_type` 採整列覆寫；`sprite_sheet_path` 雖會保留既有值，其餘純文字欄沒有「只補空」語意。
- `apply_scraped_tags` 會先 `clear_file_tags` 再寫入，等於每次刮削都重寫該檔的標籤與演員連結；`FileTags.confidence` 目前刮削路徑寫入 `1.0`。
- NFO 目前主要作為 AVDC 輸出的**讀取**格式；應用程式尚未有獨立的「以合併結果寫回側車 NFO」管線，但 #77 要求寫入 NFO／DB 時遵守同一套合併規則，故本 ADR 一併定義未來寫回時的一致性。
- Watcher／pipeline 以 `is_already_scraped`（`source_type` 非空，或 `status == scrape_failed`）略過再次自動刮削。

接手已有收藏、多來源補齊、以及使用者手動／批次修改後再刮削時，若無明確合併與鎖定規則，會靜默覆蓋使用者意圖。

## 決策

### 1. 適用欄位

合併規則套用在「可由刮削來源填入、且會寫入 DB（未來含 NFO）」的欄位：

| 邏輯欄位 | 現況存放 | 合併適用 | 備註 |
|---|---|---|---|
| 標題 `title` | `Metadata.title` | 是 | 純量 |
| 廠商 `studio` | `Metadata.studio` | 是 | 純量 |
| 發行日期 `release_date` | `Metadata.release_date` | 是 | 純量；字串正規化後再比對 |
| 簡介 `summary` | `Metadata.summary` | 是 | 對應 NFO `plot` |
| 封面 `cover_image` | `Metadata.cover_image` | 是 | URL 或本機路徑；視為純量 |
| 標籤 `tags` | `Tags`＋`FileTags`（category `Tag`） | 是 | 集合欄位 |
| 女優／演員 `actors` | `Tags`＋`FileTags`（category `Actor`） | 是 | 集合欄位 |
| 來源型別 `source_type` | `Metadata.source_type` | 否（系統簿記） | 記錄本輪刮削摘要；不進複核 UI |
| 預覽拼圖 `sprite_sheet_path` | `Metadata.sprite_sheet_path` | 否 | 本機產生，刮削不得清空或覆寫 |
| 來源外部 ID | 待 #108（建議獨立表） | 否（識別用） | 不屬「顯示用元資料」合併；寫入時機見第 5 節 |

未來若新增番號、系列等欄位，預設比照「純量、只補空、手動鎖定」；需另更新本 ADR 或後續 ADR。

### 2. 何謂「空值」

合併前先將現值正規化，再判斷是否為空：

**純量（title／studio／release_date／summary／cover_image）**

- 視為空：DB `NULL`、缺列（尚無 `Metadata` 列）、空字串 `""`、僅空白字元（trim 後為空）。
- **不**視為空：任何非空白字串（含佔位字如 `Unknown`、未知、`N/A`）。若日後要將特定預設字當空，須在設定或常數明確列出，預設不自動當成空。

**集合（tags／actors）**

- 視為空：該 category 下沒有任何 `FileTags` 連結，或連結對應名稱 trim 後皆為空（實務上寫入時應略過空名）。
- **不**視為空：至少一筆有效名稱。空陣列 `[]` 僅出現在刮削結果／API 輸入時，代表「來源未提供」；對現值而言空集合＝可補。

**刮削候選值**

- 候選為 `None`／缺欄／trim 後空字串／空集合：該欄**不參與**合併（不得用空候選去清空現值）。
- 日期比對前可做輕量正規化（例如統一 `YYYY-MM-DD`）；正規化失敗則保留原字串做字面比對。

### 3. 預設行為：只補空欄

對每一適用欄位：

1. 若該欄 **`locked = 1`**（見第 4 節）且現值**非空**：刮削**絕對不得覆寫**。若 `locked = 1` 且現值為**空**、候選非空：仍可只補空寫入（定案 **B2**；鎖定表達「非空內容別動」，不是「空欄也永遠不補」）。
2. 否則若現值為空、且候選非空：寫入候選，provenance 記為對應 `source`（如 `avdc`／`stashdb`／`theporndb`）。對原為 `locked = 1` 的空欄：補空後 **`locked` 維持 1**（後續刮削不得再覆寫此非空值），`origin` 改記實際刮削來源。
3. 否則若現值非空、候選非空、且正規化後**相等**：不改值；可更新 provenance 的 `updated_at`，但不產生複核項。
4. 否則若現值非空、候選非空、且**不相等**：列入差異並**持久化**（第 3.1 節），**不自動覆寫**；須經複核後才寫入。

**集合欄位的「補空」語意（初版）**

- 現值為空：以候選集合整組寫入（去空白、依比對鍵去重，保留來源順序）。即使 `locked = 1`，空集合仍可依 B2 補空。
- 現值非空：初版**不**自動聯集／差集合併。候選與現值集合（不分順序、依比對鍵）不同即視為衝突，進複核。`locked = 1` 且非空時不得自動覆寫，也不因衝突改寫現值（可不寫 pending，或寫 pending 僅供人檢視但預設動作只能保留現值；實作擇一，不得靜默覆寫）。複核可選「保留現值」「改用候選」「聯集（並集）」三種套用方式；最小 UI 至少支援前兩種，聯集可列為同屏進階選項。
- **名稱比對鍵**（對齊 #72 的 Unicode 正規化精神，用於相等／去重，**不**改寫使用者可見原字）：
  1. trim
  2. Unicode **NFC**
  3. 全形／半形折疊（例如 NFKC 中的相容寬度摺疊，或等效的 fullwidth→halfwidth 對照）
  4. Unicode case-fold（或等效大小寫不敏感）
  - 顯示與 DB 儲存仍保留來源／使用者原寫法；僅比對與去重使用此鍵。

**`FileTags.confidence`（合併後）**

- 規格書：網路刮削資料為 `1.0`，本機 AI 推論用其分數。
- 刮削只補空而新建的 `FileTags` 連結：`confidence = 1.0`。
- 複核「改用候選」重寫集合：新建連結 `1.0`。
- 複核「聯集」：既有連結**保留**原 `confidence`；僅新增的名稱以 `1.0` 插入。
- 手動編輯／#110 批次寫入的連結：初版亦寫 `1.0`（與現況 `add_file_tag` 預設一致）；不在本 ADR 引入置信度 UI。
- 合併路徑**不得**因比對相等而把既有列的 `confidence` 降級或清空。

**多來源同一輪刮削**

- 來源嘗試順序遵循 #97 使用者設定的優先序與開關；429／失敗降級到下一來源，不中斷整批。
- 欄位級合併：對每個欄位，依優先序取「第一個非空候選」作為該欄的建議值（高優先來源已提供則不再被低優先覆蓋建議值）。
- 整份結果不必只採用單一來源；允許標題來自 A、簡介來自 B（皆在只補空前提下）。建議 **provenance 逐欄記錄真實來源**，`source_type` 保留為本輪摘要（相容現有欄位與 `is_already_scraped`）。

### 3.1 覆蓋複核：差異呈現、持久化與最小 UI

當一批刮削（單檔或佇列）產生一或多筆「非空 vs 非空且不同」時：

**差異資料結構（概念）**

- 每筆：`file_id`、`field`、`current_value`、`proposed_value`、`current_provenance`、`proposed_source`、建議預設動作（預設＝保留現值）。
- 集合欄另附 `current_items[]`／`proposed_items[]`（可選 `added[]`／`removed[]` 方便 UI）；DB 可用 JSON 文字存放。

**持久化（定案）**

- 待複核差異**必須進 SQLite**，不得只活在記憶體。建議新表 `metadata_merge_pending`（名稱實作可微調）：

```text
metadata_merge_pending (
  id                INTEGER PRIMARY KEY AUTOINCREMENT,
  file_id           INTEGER NOT NULL,
  field             TEXT NOT NULL,  -- title studio release_date summary cover_image tags actors
  current_value     TEXT,           -- 純量字串或集合 JSON
  proposed_value    TEXT,
  current_origin    TEXT,
  proposed_source   TEXT NOT NULL,
  default_action    TEXT NOT NULL DEFAULT 'keep',  -- keep | adopt | union
  scrape_round_id   TEXT NOT NULL,  -- 同一輪刮削共用 便於整輪丟棄／覆寫
  created_at        TEXT NOT NULL,
  UNIQUE (file_id, field),
  FOREIGN KEY (file_id) REFERENCES Files(id) ON DELETE CASCADE
)
```

- **重啟後仍在**：app／Watcher 重啟不清除；複核 UI 從該表載入。
- **同一輪再刮／手動重刮**：以新的 `scrape_round_id` 寫入時，先刪除該 `file_id` 的舊 pending 列再插入本輪差異（避免陳舊建議）。
- **Watcher 會不會再刮同一部**：只補空（即便仍有 pending 衝突）成功提交後，須寫入非空 `source_type` 並將 `Files.status` 設為 `ready`（見下）。既有 `is_already_scraped` 會視為已刮過，**自動 pipeline／Watcher 不得因檔案仍在監視目錄而再刮一次**。使用者明確觸發的「重新刮削」除外。
- **只補了部分空欄、仍有衝突待複核時的 `Files.status`**：定為 **`ready`**（刮削流程已結束；剩餘是人類複核佇列，不是 `processing`，也不是 `scrape_failed`）。UI 另以「有 N 筆待複核」徽章／清單呈現，不靠 status 字串承載。

**最小 UI 流程**

1. 刮削結束後，若僅有「補空」寫入且無 pending：靜默完成，可在狀態列顯示「已補 N 欄」。
2. 若有持久化衝突：進入「元資料複核」清單（modal 或獨立頁）；列出檔名、欄位名、現值、建議值、來源。
3. 使用者可逐欄或整檔選擇：保留現值／採用建議（集合另可選聯集）。
4. 確認後一次交易套用已勾選的覆寫；未勾選者維持現值，並刪除對應 pending 列（「保留」也算消化該差異）。
5. 初版不做「略過本檔以後都採用來源」全域策略；可之後再加。
6. 複核採用建議後，被採用欄位的 provenance `origin` 改為該刮削來源（**不是** `manual`），`locked = 0`；使用者若在詳情頁再改，才變 `manual`＋`locked = 1`。

### 3.2 與 ADR 0001 風險分級對齊

| 刮削寫入型態 | 對齊 0001 | 確認 | 還原 |
|---|---|---|---|
| **只補空欄**（現值空→寫入候選；無覆寫） | **低風險寫入** | 可**自動**執行，不需預覽→確認 | **要能還原（定案 A1）**：只補空也寫入 metadata 變更 batch log，可一鍵還原清空該次補上的欄位／連結；仍不阻擋自動寫入 |
| **覆寫已有值**（複核後套用） | **高風險寫入** | **必須**人類確認（GUI／MCP elicitation／CLI 互動）；AI 不得代簽 | **必須可還原**：套用時寫入 metadata 變更 batch log（可新表 `MetadataChangeBatches`／`MetadataChangeItems`，或擴充 #73 批次 log 概念專用於 metadata；實作選一種）。一鍵還原恢復欄位值、`FileTags` 連結（含 `confidence`）、與 `field_provenance` |
| 手動／#110 編輯 | 低風險寫入（0001：改 DB metadata、不覆寫刮削欄位的人類編輯） | 不需刮削複核 UI | 建議記 batch log 以便還原（與 0001 低風險「應可經批次 log 還原」一致） |

「預覽」對覆寫場景的對應物＝複核清單中的現值／建議值對照；確認後才寫入。

只補空與覆寫套用共用同一套 metadata 變更 batch log 機制；差異僅在確認門檻（只補空可自動；覆寫須人類確認）。還原時依 batch 回復該次寫入前的欄位值、集合連結與 provenance（含 `locked`）。

### 4. 欄位來源與手動鎖定

**規則**

- 使用者在詳情頁修改任一適用欄位，或透過 #110 批次編輯標籤／演員／廠商：該欄（集合則整個 category 集合視為一欄）標記為 `origin = manual`、`locked = 1`。
- `locked = 1` 欄位（定案 **B2**）：
  - 現值**非空**：刮削絕對不得覆寫。
  - 現值**為空**：仍可自動只補空；補空後 `locked` 維持 1，`origin` 記實際刮削來源（見第 3 節）。
  - UI 應區分「鎖定非空值（不可被刮削改）」與「空欄仍允許補空」的語意，避免使用者誤以為鎖定＝永遠不自動填。
- **解鎖語意（定案 C1）**：僅能由使用者明確操作（例如「允許刮削再次填寫此欄」）。解鎖時：
  - 將該欄 `locked` 設為 `0`
  - 將 `origin` 設為 `unlocked`（不再是 `manual`）
  - 更新 `updated_at`
  - **不**在解鎖當下改寫欄位值本身
  - **不**在解鎖當下立刻填入快取建議或同步重跑合併；解鎖後回到一般只補空／衝突複核規則，**等下次刮削**（或使用者另按「立即刮削此欄」之類明確動作）再處理
- **既有片庫遷移（定案）**：為每部已有 `Metadata`／`FileTags` 的檔案回填 `field_provenance` 時，適用欄位的 `origin` **一律**為 `unknown`，`locked = 0`。不推測哪些曾是手動；不使用 `import`／`manual` 作為遷移預設。之後使用者一改就變 `manual`。

**資料模型建議（二擇一，建議 A）**

**(A) 建議：獨立 `field_provenance` 表**

```text
field_provenance (
  file_id     INTEGER NOT NULL,
  field       TEXT NOT NULL,   -- title studio release_date summary cover_image tags actors
  origin      TEXT NOT NULL,   -- manual unlocked avdc stashdb theporndb unknown ...
  locked      INTEGER NOT NULL DEFAULT 0,  -- 1 = 封鎖刮削覆寫非空值；manual 時必為 1；B2 下空欄仍可補空
  updated_at  TEXT NOT NULL,
  PRIMARY KEY (file_id, field),
  FOREIGN KEY (file_id) REFERENCES Files(id) ON DELETE CASCADE
)
```

- **ON DELETE**：`FOREIGN KEY (file_id) REFERENCES Files(id) ON DELETE CASCADE`——刪除 `Files` 列時一併刪除該檔所有 provenance（與建議的 `metadata_merge_pending`、#108 來源 ID 表一致，避免孤兒列）。
- 優點：不膨脹 `Metadata` 列、集合欄也能記一筆、易查「全部手動欄」。
- `locked` 與 `origin` 不變式：寫入路徑統一經 helper；`origin='manual'` ⇒ `locked=1`；解鎖後不得留下 `origin='manual'`。`locked=1` 且 `origin` 為刮削來源時，表示曾依 B2 對空欄補空並維持鎖定（非空後不得再被刮削覆寫）。

**(B) 備選：`Metadata` 加 JSON／平行欄**

- 例如 `title_origin`…或單一 `provenance_json`。欄位少時可行，但 tags／actors 仍需另處存放，長期較雜，**不建議作為首選**。

`source_type` 繼續可當「最後一次刮削摘要」；與逐欄 provenance 並存，不以 `source_type` 取代鎖定。

### 5. 與 #97／#108／#103 的關係

| 議題 | 關係 |
|---|---|
| #97 來源優先序 | 本 ADR 的「多來源欄位建議值」順序＝設定頁來源優先序；開關關閉的來源不產生候選。寫入仍一律走本合併規則。 |
| #108 來源 ID | 建議表 `(file_id, source, remote_id, updated_at)`，每來源每檔至多一筆；`FOREIGN KEY (file_id) REFERENCES Files(id) ON DELETE CASCADE`。**寫入時機（定案）**：在來源**配對成功**、本輪合併**開始寫入之前／同一交易開頭**即 upsert `remote_id`——**不要**等到複核全部結束。亦即：#103 使用者挑定一筆、或單一明確匹配確定後，先持久化 ID，再跑只補空＋寫 pending。如此重啟後即使複核未完成，仍可用 ID 避免重複錯誤匹配。來源 ID **不是**可覆寫的顯示欄位，不受「只補空」限制；**不可**在尚未配對／尚未挑選時寫入猜測 ID。 |
| #103 多筆結果 | 使用者人工挑選一筆後，該筆才成為候選 `ScrapedMetadata`；選定當下即寫 remote_id（上列）。寫入 DB／NFO 時仍套用本 ADR。挑選 UI 與複核 UI 分離：先定「哪一筆場景」，再定「哪些欄位覆寫」。 |

### 6. NFO 與 DB 一致性、交易邊界

**單一真相**

- 應用程式以 **SQLite DB 為權威**；側車 NFO（若啟用寫回）是匯出／相容產物。
- 合併決策只對 DB 現值＋provenance 計算一次；寫 NFO 時輸出合併後的結果，禁止「NFO 一套、DB 另一套」分岔邏輯。

**交易邊界（DB）**

- 單檔「配對成功 → 寫 remote_id → 只補空（含寫入 metadata 變更 batch log）→ 寫 pending 差異 → 更新 `source_type`／`status=ready`」建議同一 `BEGIN IMMEDIATE`（或明確拆成「先 commit remote_id、再 commit 合併」兩段，但 remote_id **不得**晚於合併結果才寫；**禁止**等複核結束才寫 remote_id）。失敗則該段 ROLLBACK。
- 複核套用：另一次交易，寫入使用者確認的欄位＋metadata 變更 batch log＋刪除對應 pending；未確認欄位不動。
- #110 批次編輯：單一交易寫入多檔；失敗整批回滾；並標記受影響欄位為 `manual`／`locked=1`。

**NFO 檔案 I/O**

- 檔案寫入無法與 SQLite 原子綁定。順序建議：先提交 DB，再寫 NFO；NFO 失敗記 `ErrorLog`，DB 不回滾（避免因磁碟問題丟掉已確認的庫內資料），並可重試「從 DB 再匯出 NFO」。
- 寫 NFO 前若檔案已存在：只更新本 ADR 適用欄位的對應 XML 節點，遵守同一只補空／已確認覆寫結果；不要整檔覆蓋掉未知節點（實作可用解析→合併→寫回；細節實作 PR 再定）。
- 現階段若尚未實作 NFO 寫回：仍須讓 DB 合併邏輯可測、可獨用；NFO 匯出接上時不得改寫合併語意。

### 7. 測試策略

實作 PR 應涵蓋（名稱示意）：

- 空值定義：`NULL`／`""`／空白／缺列可補；非空白不自動覆寫。
- 候選為空不清除現值。
- `locked = 1` 且非空：刮削不得覆寫（B2）。
- `locked = 1` 且為空：刮削可只補空；補空後 `locked` 仍為 1、`origin` 為刮削來源；再刮不得覆寫該非空值（B2）。
- 解鎖：僅清 `locked`／改 `origin=unlocked`，不改欄位值、不解鎖當下填入；下次刮削才依一般規則處理（C1）。
- 只補空寫入必須進 metadata 變更 batch log，且可一鍵還原該次補上的欄位／連結／provenance（A1）。
- 多來源：僅高優先非空欄勝出；低優先不覆蓋高優先建議值。
- 衝突寫入 `metadata_merge_pending` 後重開 DB 仍在；確認前顯示欄不變。
- 部分補空＋pending 後 `status=ready`、`source_type` 非空，且 `is_already_scraped` 為真。
- 複核採用建議後值、provenance、`confidence` 正確；保留現值則刪 pending 且值不變。
- 集合比對：NFC／全形半形／大小寫摺疊視為同一鍵；非空衝突不 `clear_file_tags` 誤刪。
- 聯集時既有 `confidence` 保留、新建為 `1.0`。
- 交易：合併寫入中途失敗則 metadata／FileTags／provenance／pending／source id／變更 log 回滾邊界符合第 6 節。
- #108：配對成功後、複核完成前即可讀到 `remote_id`；#103 挑選後立即有 ID。
- 刪除 `Files` 列後 `field_provenance`／pending／來源 ID 無孤兒（CASCADE）。
- 既有庫遷移：provenance 回填皆為 `unknown`、`locked=0`。
- 覆寫套用後可經 batch log 還原。
- 不得把真實 API token 寫進測試或 repo（配合 #97／#103）。

授權：測試與實作皆不得複製 Stash／peach 原始碼。

### 8. Schema 升版（#108＝v9；#77＝v10）

- **定案（DAM 審核）**：#108 與 #77 **分版遷移**，不再做成「v8→v9 同一則遷移」。
- **#108** 占用 **v9**：僅 `ScrapeSourceIds`（`file_id, source, remote_id, updated_at`；同一來源每檔至多一筆）。
- **#77 實作**占用 **v10**：`field_provenance`、`metadata_merge_pending`、（若同期實作）metadata 變更 batch log。不得再把這些表塞進 v9，也不得把 #108 的來源 ID 表延後到 v10。
- 合併交易仍須在開頭／同交易寫入 remote_id（見第 5／6 節）；只是來源 ID 表先以 v9 落地，provenance／pending 隨 #77 實作升 v10。

## 定案：(a)(b)(c)

威廉於 2026-12-02 選定如下（原「待定」節改為定案紀錄）：

### (a) 只補空欄的寫入要不要能還原 → **A1**

| 選項 | 說明 |
|---|---|
| **A1（採納）** | 要。只補空也寫入 metadata 變更 batch log，可一鍵還原清空該次補上的欄位／連結 |
| A2 | 不要。只補空視為低風險自動充填，不提供還原；僅覆寫套用可還原 |

- 與 ADR 0001「低風險寫入仍應可經批次 log 還原」一致；只補空仍可自動執行，不因記 log 而改為需確認。

### (b) 使用者手動鎖定的空欄，是否永遠不自動補 → **B2**

| 選項 | 說明 |
|---|---|
| B1 | 是。`locked=1` 時即使現值為空，刮削也不自動補 |
| **B2（採納）** | 否。`locked=1` 只阻止覆寫非空值；空欄仍可只補空（鎖定表達的是「非空內容別動」） |

- UI 需區分「鎖定值」與「允許補空」；補空後維持 `locked=1`，後續刮削不得覆寫已填入的非空值。

### (c) 解鎖後要不要立刻允許補空 → **C1**

| 選項 | 說明 |
|---|---|
| **C1（採納）** | 解鎖僅清 `locked`；要等下一次刮削（或使用者按「立即刮削此欄」）才補空 |
| C2 | 解鎖當下若有快取的本輪建議值或可同步重跑合併，立刻只補空寫入 |

- 解鎖與寫入解耦；解鎖當下不改欄位值、不立刻填入。

## 備選方案與取捨

| 方案 | 作法 | 取捨 |
|---|---|---|
| **A. 只補空＋衝突複核＋manual 鎖定（採納）** | 見上文 | 符合 #77；實作與 UI 成本中等；最不易誤傷已整理收藏 |
| B. 來源優先序直接覆寫 | 高優先永遠贏 | 實作簡單，但會毀掉手動修正；與 #77／#110 衝突 |
| C. 永遠不覆寫、只補空、無複核 UI | 衝突直接丟棄建議 | UI 最省，但使用者無法取得「來源更新過的較佳標題／封面」 |
| D. 逐欄合併策略可設定（聯集／覆寫／補空） | 設定爆炸 | 彈性高；v0.2 過重，留待日後 |
| E. 以整份 record 為單位選來源 | 一檔只吃一個來源 | 與「多來源補齊已有收藏」不符；欄位級合併較符合 #77 併入項 |

**建議採納 A**。資料模型首選 `field_provenance` 表（第 4 節 A）＋`metadata_merge_pending`（第 3.1 節）。

## 後果

- 需改 `update_metadata`／`apply_scraped_tags`／`persist_scrape_success` 的語意：刮削路徑改走「配對寫 ID → 合併計畫 → 只補空寫入（含 batch log）／pending 持久化 → `ready`」。
- `apply_scraped_tags` 的「先 clear 再寫」不可再用於已有**非空**的集合欄；`locked = 1` 且非空絕對不得覆寫；`locked = 1` 且為空仍可只補空（B2）。
- 前端需最小複核 UI（讀 pending 表）；詳情編輯與 #110 必須寫 provenance；鎖定／解鎖 UI 須反映 B2／C1。
- schema：#108 先升 **v9**（`ScrapeSourceIds`）；本 ADR（#77）實作再升 **v10**（provenance／pending／變更 log；見第 8 節）。
- 只補空與覆寫套用皆須可經 metadata 變更 batch log 還原（A1）。
- ADR 0001 風險分級在本決策下對刮削細分為「只補空＝低風險自動（仍記 log 可還原）／覆寫＝高風險需確認（必須可還原）」。
- **本文件 Status=Accepted**（威廉於 2026-12-02 同意）：合入 docs 仍不等於行為變更；實作另開 PR（Refs #77，實作 PR 可另 Closes／完成驗收）。

## 非目標

- 不在本 ADR 實作任何 Rust／React 程式。
- 不處理 Issue #13。
- 不引入 Stash／peach 程式碼或 AGPL 衍生實作。
- 不定義 ThePornDB／StashDB 具體 HTTP 請求（屬 #97／#103）。
- 不定義批次編輯 UI 細節（屬 #110）；僅約束其寫入須標 `manual`／`locked=1`。
- 不更動 tag／release 流程。
