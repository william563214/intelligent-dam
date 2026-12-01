# ADR 0002：元資料合併策略（只補空欄、覆蓋需複核、手動鎖定）

- 狀態：**Proposed**
- 日期：2026-12-01
- 追蹤：Issue [#77](https://github.com/william563214/intelligent-dam/issues/77)
- 相關：[#97](https://github.com/william563214/intelligent-dam/issues/97)（來源優先序）、[#103](https://github.com/william563214/intelligent-dam/issues/103)（多筆結果挑選）、[#108](https://github.com/william563214/intelligent-dam/issues/108)（來源 ID）、[#110](https://github.com/william563214/intelligent-dam/issues/110)（批次編輯）
- 授權限制：參考 Stash／peach-mitao/peach（AGPL-3.0）——**只參考概念，不得複製其程式碼，以 Rust 自行重寫**。
- 本 ADR 僅決策規則與資料模型方向；**待威廉同意後再實作**。實作另開 PR，不以本文件合入視為功能完成。

## 背景

現況（`src-tauri/src/scraper.rs`、`database.rs`、`pipeline.rs`）：

- 刮削結果經 `to_database_metadata` 轉成 `Metadata`，再由 `persist_scrape_success` 在單一 `BEGIN IMMEDIATE` 交易內呼叫 `update_metadata` 與 `apply_scraped_tags`。
- `update_metadata` 對 `title`／`studio`／`release_date`／`summary`／`cover_image`／`source_type` 採整列覆寫；`sprite_sheet_path` 雖會保留既有值，其餘純文字欄沒有「只補空」語意。
- `apply_scraped_tags` 會先 `clear_file_tags` 再寫入，等於每次刮削都重寫該檔的標籤與演員連結。
- NFO 目前主要作為 AVDC 輸出的**讀取**格式；應用程式尚未有獨立的「以合併結果寫回側車 NFO」管線，但 #77 要求寫入 NFO／DB 時遵守同一套合併規則，故本 ADR 一併定義未來寫回時的一致性。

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
| 來源型別 `source_type` | `Metadata.source_type` | 否（系統簿記） | 記錄本次實際採用的刮削來源代號；不進複核 UI |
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

1. 若該欄 **provenance = `manual`**（見第 4 節）：刮削**永不**寫入，即使現值為空也不自動填（使用者刻意清空並鎖定時應保留空）。若產品要允許「手動鎖定但仍接受補空」，須另開設定；**本 ADR 預設：manual 完全封鎖刮削寫入**。
2. 否則若現值為空、且候選非空：寫入候選，provenance 記為對應 `source`（如 `avdc`／`stashdb`／`theporndb`）。
3. 否則若現值非空、候選非空、且正規化後**相等**：不改值；可選擇更新 provenance 的 `updated_at`／來源 ID（#108），但不產生複核項。
4. 否則若現值非空、候選非空、且**不相等**：列入差異，**不自動覆寫**；須經複核（第 3.1 節）後才寫入。

**集合欄位的「補空」語意（初版）**

- 現值為空：以候選集合整組寫入（去空白、去重，保留來源順序）。
- 現值非空：初版**不**自動聯集／差集合併。候選與現值集合（不分順序、大小寫策略見下）不同即視為衝突，進複核。複核可選「保留現值」「改用候選」「聯集（並集）」三種套用方式；最小 UI 至少支援前兩種，聯集可列為同屏進階選項。
- 名稱比對：trim 後大小寫不敏感（Unicode case-fold 或等效）；顯示仍保留原寫法。

**多來源同一輪刮削**

- 來源嘗試順序遵循 #97 使用者設定的優先序與開關；429／失敗降級到下一來源，不中斷整批。
- 欄位級合併：對每個欄位，依優先序取「第一個非空候選」作為該欄的建議值（高優先來源已提供則不再被低優先覆蓋建議值）。
- 整份結果不必只採用單一來源；允許標題來自 A、簡介來自 B（皆在只補空前提下）。`source_type` 記「本輪實際有採用資料的最高優先來源」或「`merged`＋明細在 provenance」——實作時二選一，建議 **provenance 逐欄記錄真實來源**，`source_type` 保留為摘要（相容現有欄位）。

### 3.1 覆蓋複核：差異呈現與最小 UI

當一批刮削（單檔或佇列）產生一或多筆「非空 vs 非空且不同」時：

**差異資料結構（概念）**

- 每筆：`file_id`、`field`、`current_value`、`proposed_value`、`current_provenance`、`proposed_source`、建議預設動作（預設＝保留現值）。
- 集合欄另附 `current_items[]`／`proposed_items[]`（可選 `added[]`／`removed[]` 方便 UI）。

**最小 UI 流程**

1. 刮削結束後，若僅有「補空」寫入：靜默完成，可在狀態列顯示「已補 N 欄」。
2. 若有衝突：進入「元資料複核」清單（可為 modal 或獨立頁）；列出檔名、欄位名、現值、建議值、來源。
3. 使用者可逐欄或整檔選擇：保留現值／採用建議（集合另可選聯集）。
4. 確認後一次套用已勾選的覆寫；未勾選者維持現值。
5. 初版不做「略過本檔以後都採用來源」全域策略；可之後再加。
6. 複核套用成功後，被採用的欄位 provenance 改為該刮削來源（**不是** `manual`）；使用者若在詳情頁再改，才變 `manual`。

與 ADR 0001 的對齊：會覆寫既有 metadata 的刮削屬高風險寫入，複核即為人類確認步驟；AI／MCP 不得自行代簽覆寫。

### 4. 欄位來源與手動鎖定

**規則**

- 使用者在詳情頁修改任一適用欄位，或透過 #110 批次編輯標籤／演員／廠商：該欄（集合則整個 category 集合視為一欄）標記為 `manual`。
- `manual` 欄位：後續刮削（含只補空流程）**永不覆蓋、永不自動補空**。
- 解除鎖定：僅能由使用者明確操作（例如「允許刮削再次填寫此欄」）；解除後 provenance 可回到 `user_unlocked` 或清空為可補空狀態，實作時選一種並寫測試。
- 匯入既有 NFO／DB 初次載入：provenance 預設 `import` 或 `unknown`（非 `manual`），以允許後續只補空；不把匯入誤標成手動。

**資料模型建議（二擇一，建議 A）**

**(A) 建議：獨立 `field_provenance` 表**

```text
field_provenance (
  file_id     INTEGER NOT NULL,
  field       TEXT NOT NULL,   -- title studio release_date summary cover_image tags actors
  origin      TEXT NOT NULL,   -- manual avdc stashdb theporndb import unknown ...
  locked      INTEGER NOT NULL DEFAULT 0,  -- 1 = 等同 manual 封鎖刮削；manual 時必為 1
  updated_at  TEXT NOT NULL,
  PRIMARY KEY (file_id, field),
  FOREIGN KEY (file_id) REFERENCES Files(id)
)
```

- 優點：不膨脹 `Metadata` 列、集合欄也能記一筆、易查「全部手動欄」。
- `locked` 與 `origin='manual'` 應維持不變式：寫入路徑統一經 helper，避免只改其一。

**(B) 備選：`Metadata` 加 JSON／平行欄**

- 例如 `title_origin`…或單一 `provenance_json`。欄位少時可行，但 tags／actors 仍需另處存放，長期較雜，**不建議作為首選**。

`source_type` 繼續可當「最後一次刮削摘要」；與逐欄 provenance 並存，不以 `source_type` 取代鎖定。

### 5. 與 #97／#108／#103 的關係

| 議題 | 關係 |
|---|---|
| #97 來源優先序 | 本 ADR 的「多來源欄位建議值」順序＝設定頁來源優先序；開關關閉的來源不產生候選。寫入仍一律走本合併規則。 |
| #108 來源 ID | 建議表 `(file_id, source, remote_id, updated_at)`，每來源每檔至多一筆。刮削成功並完成合併寫入時，在**同一 DB 交易**寫入／更新 remote_id。已有 remote_id 則下次優先以 ID 查詢，減少錯誤匹配。來源 ID **不是**可覆寫的顯示欄位，不受「只補空」限制，但**不可**在未挑選／未成功匹配時寫入錯誤 ID。 |
| #103 多筆結果 | 使用者人工挑選一筆後，該筆才成為候選 `ScrapedMetadata`；其 remote_id 依 #108 記錄。寫入 DB／NFO 時仍套用本 ADR（只補空；衝突進複核；manual 不碰）。挑選 UI 與複核 UI 分離：先定「哪一筆場景」，再定「哪些欄位覆寫」。 |

### 6. NFO 與 DB 一致性、交易邊界

**單一真相**

- 應用程式以 **SQLite DB 為權威**；側車 NFO（若啟用寫回）是匯出／相容產物。
- 合併決策只對 DB 現值＋provenance 計算一次；寫 NFO 時輸出合併後的結果，禁止「NFO 一套、DB 另一套」分岔邏輯。

**交易邊界（DB）**

- 單檔自動「只補空」成功路徑：延續 `persist_scrape_success` 精神，於 `BEGIN IMMEDIATE` 內完成：metadata 純量更新、tags／actors 連結更新、provenance upsert、#108 來源 ID、檔案 status。失敗則整筆 ROLLBACK。
- 複核套用：另一次交易，只寫入使用者確認的欄位；未確認欄位不動。
- #110 批次編輯：單一交易寫入多檔；失敗整批回滾；並標記受影響欄位為 `manual`。

**NFO 檔案 I/O**

- 檔案寫入無法與 SQLite 原子綁定。順序建議：先提交 DB，再寫 NFO；NFO 失敗記 `ErrorLog`，DB 不回滾（避免因磁碟問題丟掉已確認的庫內資料），並可重試「從 DB 再匯出 NFO」。
- 寫 NFO 前若檔案已存在：只更新本 ADR 適用欄位的對應 XML 節點，遵守同一只補空／已確認覆寫結果；不要整檔覆蓋掉未知節點（實作可用解析→合併→寫回；細節實作 PR 再定）。
- 現階段若尚未實作 NFO 寫回：仍須讓 DB 合併邏輯可測、可獨用；NFO 匯出接上時不得改寫合併語意。

### 7. 測試策略

實作 PR 應涵蓋（名稱示意）：

- 空值定義：`NULL`／`""`／空白／缺列可補；非空白不自動覆寫。
- 候選為空不清除現值。
- `manual`（含模擬 #110 批次後）不被刮削改寫或補空。
- 多來源：僅高優先非空欄勝出；低優先不覆蓋高優先建議值。
- 衝突產生差異清單且 DB 在確認前不變。
- 複核採用建議後值與 provenance 正確；保留現值則不變。
- 集合：空→整組寫入；非空衝突不 `clear_file_tags` 誤刪。
- 交易：合併寫入中途失敗則 metadata／FileTags／provenance／source id 皆回滾。
- #108：成功寫入後有 remote_id；手動挑選（#103）記錄所選 ID。
- 不得把真實 API token 寫進測試或 repo（配合 #97／#103）。

授權：測試與實作皆不得複製 Stash／peach 原始碼。

## 備選方案與取捨

| 方案 | 作法 | 取捨 |
|---|---|---|
| **A. 只補空＋衝突複核＋manual 鎖定（採納）** | 見上文 | 符合 #77；實作與 UI 成本中等；最不易誤傷已整理收藏 |
| B. 來源優先序直接覆寫 | 高優先永遠贏 | 實作簡單，但會毁掉手動修正；與 #77／#110 衝突 |
| C. 永遠不覆寫、只補空、無複核 UI | 衝突直接丟棄建議 | UI 最省，但使用者無法取得「來源更新過的較佳標題／封面」 |
| D. 逐欄合併策略可設定（聯集／覆寫／補空） | 設定爆炸 | 彈性高；v0.2 過重，留待日後 |
| E. 以整份 record 為單位選來源 | 一檔只吃一個來源 | 與「多來源補齊已有收藏」不符；欄位級合併較符合 #77 併入項 |

**建議採納 A**。資料模型首選 `field_provenance` 表（第 4 節 A）。

## 後果

- 需改 `update_metadata`／`apply_scraped_tags`／`persist_scrape_success` 的語意：刮削路徑改走「合併計畫 →（無衝突則）交易寫入／（有衝突則）待複核」。
- `apply_scraped_tags` 的「先 clear 再寫」不可再用於已有非空或 manual 的集合欄。
- 前端需最小複核 UI；詳情編輯與 #110 必須寫 provenance。
- schema 新增 migration（provenance；並與 #108 來源 ID 表協調版本號）。
- ADR 0001 將刮削列為高風險寫入：本決策提供「覆寫」場景的人類確認具體形狀。
- **本文件 Status=Proposed**：合入 docs 不等於可實作行為變更；威廉標為 Accepted（或等效同意）後再開工實作 PR（Refs #77，實作 PR 可另 Closes／完成驗收）。

## 非目標

- 不在本 ADR 實作任何 Rust／React 程式。
- 不處理 Issue #13。
- 不引入 Stash／peach 程式碼或 AGPL 衍生實作。
- 不定義 ThePornDB／StashDB 具體 HTTP 請求（屬 #97／#103）。
- 不定義批次編輯 UI 細節（屬 #110）；僅約束其寫入須標 `manual`。
