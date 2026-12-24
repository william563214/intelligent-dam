# Intelligent DAM — Roadmap

本文件整理 **第一階段 MVP** 完成後的缺口與建議實作順序，並反映 **`main` @ `b1d7184`**（2026-12-24）與 **v0.3.0 預先發行** 現況。規格細節見 [SPECIFICATION.md](./SPECIFICATION.md)；安裝與使用見 [README.md](./README.md)。

> 實作變更請透過 Pull Request 送審，**請勿直接 merge 到 main**（合併請威廉明確指示）。細項以 GitHub Issues 為準。

---

## 階段編號對照 (Phase numbering)

SPECIFICATION / README 使用「第 N 階段」；本檔的 wrap-up / automation checklist 為 MVP 之後的工作包。對照如下：

| SPEC / README | 本檔 | 說明 |
|---------------|------|------|
| **第一階段** MVP 基礎建設 ✅ | （已完成）+ 下方 **MVP wrap-up**（items #1–#5）✅ | Foundation 已落地；wrap-up 已合入 main |
| **第二階段** 自動化與刮削 ✅ | **Automation core**（items #6–#11）✅ | Watcher、穩定度檢測、pipeline、Handlebars、佇列、去重 |
| （README／SPEC 未單列） | **UX polish**（#12）✅ | 一鍵整理、批次、錯誤日誌、Settings 選擇器／連線測試 |
| （發行） | **v0.1.0** ✅ | tag `v0.1.0` @ `6d19ef9`（[#29](https://github.com/william563214/intelligent-dam/pull/29) merge commit）；Linux + Windows 安裝包已上架（見下方） |
| （發行） | **v0.1.1** ✅ | 2026-12-02 發布；見下方 |
| （發行） | **v0.2.0**（Issues #31–#40、#73–#77，另含收藏工具、MCP、#78、#80）預先發行 | CI、DB／佇列硬化、整合測試、Watcher／Windows／phash 強化、Handlebars／碰撞 UI（macOS 發行已取消） |
| （發行） | **v0.3.0**（#79、#83–#86）預先發行 | 口味分析、播放牆、字幕、瀏覽器加入、RSS 追蹤，以及檔案安全修正 |
| （peach 概念） | **Phase 4**（Issues #78–#87） | 追更／想要清單、番號規則、口味分析、播放牆、字幕、跨站關注、瀏覽器加入、MCP／CLI、遙測 |
| **第三階段** 開放 AI 接口 | **收藏工具與 AI 接口**（#87） | 本機 MCP，讓 AI 助手協助分類與查找；ONNX／CLIP、向量搜尋改列「明確不做」 |

---

## 建議下一步（2026-12-24 審視）

1. 在 Windows 實機測試 v0.3.0：掃描、整理與還原、播放牆、`idam://` 連結。自動測試已找到唯讀檔的問題（見「已知缺口」），修正後發布 v0.3.1
2. 在 Windows 實機測試「開啟程式時自動開始監控」：磁碟沒接上時的提示、補處理程式關閉期間新增的影片、第一次監控或同一個磁碟代號換了磁碟時的詢問。這項功能把資料庫升到 schema 22，升級前會自動留副本
3. 建立 Sentry 專案，把 DSN 設為 repository variable `IDAM_SENTRY_DSN`，錯誤回報（[#81](https://github.com/william563214/intelligent-dam/issues/81)）才會出現在之後的安裝檔

---

## 專案現況 (Status)

基準：**`main` @ `b1d7184`**，schema `user_version` 為 21。

- **第一階段 MVP + wrap-up：已完成**（Issues #1–#5 對應 PR #15–#19）。
- **第二階段 Automation core：已完成**（Issues #6–#11 對應 PR #21–#25）。
- **UX polish（#12）：已完成**（PR [#26](https://github.com/william563214/intelligent-dam/pull/26)，`a2c96e6`）。
- **Tag uniqueness（#20）：已合入** — `(name, category)` 唯一約束 + 原子、可恢復遷移（`c433334`）。
- **DB hardening（#28）：已合入** — 正式連線 `PRAGMA foreign_keys = ON`、啟動 orphan 清理、Tags 遷移硬化、DB init 錯誤對話框（`21245f7`）。
- **v0.1.0：已發布** — tag [`v0.1.0`](https://github.com/william563214/intelligent-dam/releases/tag/v0.1.0) 指向 `6d19ef9`（PR [#29](https://github.com/william563214/intelligent-dam/pull/29) 的 merge commit）。
  - **Linux**：`.deb`／`.rpm`／`.AppImage`（校驗：`SHA256SUMS`）；後續 CI 仍在 `ubuntu-latest` 建置／測試，正式產品目標為 Windows
  - **Windows**：MSI／NSIS（經 PR [#30](https://github.com/william563214/intelligent-dam/pull/30) `release-windows.yml` 上傳至既有 Release；**未簽章**，安裝時可能觸發 SmartScreen；校驗：`SHA256SUMS-windows.txt`）
  - **macOS**：已取消支援（Owner decision 2026-12-07）；`release-macos.yml` 與 macOS CI job 已移除，不再發佈 `.dmg`
- **v0.1.1：已發布**（2026-12-02）— tag [`v0.1.1`](https://github.com/william563214/intelligent-dam/releases/tag/v0.1.1)，附 MSI／NSIS 與校驗檔；另含 macOS `.dmg`，早於 2026-12-07 取消 macOS 支援的決定，之後不再提供。對應 Issue [#125](https://github.com/william563214/intelligent-dam/issues/125)（安裝檔已上架，issue 待關閉）。
- **v0.2.0：預先發行**（2026-12-23）— tag [`v0.2.0`](https://github.com/william563214/intelligent-dam/releases/tag/v0.2.0) 指向 `af01a00`（PR [#177](https://github.com/william563214/intelligent-dam/pull/177)），附 MSI／NSIS 與 `SHA256SUMS-windows.txt`；自 v0.1.1 起共 48 個 commit（不含合併）。資料庫由 schema 10 升至 21，升級後無法再用 v0.1.1 開啟。未在 Windows 實機測試；發布時的三個已知問題已在 v0.3.0 修正，實測改用 v0.3.0。最新正式版仍為 v0.1.1。
- **v0.3.0：預先發行**（2026-12-24）— tag [`v0.3.0`](https://github.com/william563214/intelligent-dam/releases/tag/v0.3.0) 指向 `e508220`（PR [#183](https://github.com/william563214/intelligent-dam/pull/183)），附 MSI／NSIS 與 `SHA256SUMS-windows.txt`；v0.2.0 之後共 43 個 commit（不含合併），schema 不變（21）。安裝、啟動、從 v0.1.1 升級與移到資源回收筒已[在 GitHub 的 Windows 環境自動測過](https://github.com/william563214/intelligent-dam/actions/runs/51548926050)。最新正式版仍為 v0.1.1。
  - 新功能：口味分析（[#79](https://github.com/william563214/intelligent-dam/issues/79)，PR [#175](https://github.com/william563214/intelligent-dam/pull/175)）、播放牆／本機字幕／瀏覽器一鍵加入（[#83](https://github.com/william563214/intelligent-dam/issues/83)、[#84](https://github.com/william563214/intelligent-dam/issues/84)、[#86](https://github.com/william563214/intelligent-dam/issues/86)，PR [#179](https://github.com/william563214/intelligent-dam/pull/179)）、SubtitleCat 字幕與 RSS 追蹤（[#84](https://github.com/william563214/intelligent-dam/issues/84)、[#85](https://github.com/william563214/intelligent-dam/issues/85)，PR [#181](https://github.com/william563214/intelligent-dam/pull/181)）
  - 修正：寫入完成誤判（PR [#178](https://github.com/william563214/intelligent-dam/pull/178)）、檔案與資料安全（PR [#180](https://github.com/william563214/intelligent-dam/pull/180)）、確認視窗／整理／掃描（PR [#182](https://github.com/william563214/intelligent-dam/pull/182)）
- **收藏工具與 AI 接口（MCP）、介面改版：已合入** — PR [#170](https://github.com/william563214/intelligent-dam/pull/170)、[#171](https://github.com/william563214/intelligent-dam/pull/171)。
- **Phase 4：進行中** — 番號規則（[#80](https://github.com/william563214/intelligent-dam/issues/80)，PR [#172](https://github.com/william563214/intelligent-dam/pull/172)）已合入；追更與想要清單（[#78](https://github.com/william563214/intelligent-dam/issues/78)，PR [#173](https://github.com/william563214/intelligent-dam/pull/173)）與 MCP（[#87](https://github.com/william563214/intelligent-dam/issues/87)，PR [#170](https://github.com/william563214/intelligent-dam/pull/170)）部分合入；[#79](https://github.com/william563214/intelligent-dam/issues/79)、[#83](https://github.com/william563214/intelligent-dam/issues/83)–[#86](https://github.com/william563214/intelligent-dam/issues/86) 已合入，其餘見下方 checklist。
- **不做**：內建 ONNX／CLIP、向量搜尋；改為開放本機 MCP 接口給使用者自選的 AI 助手。

---

## 已知缺口 (Known Gaps)

以下為 `main` @ `b1d7184` 確認的剩餘缺口。v0.2.0 的三個已知問題（取消仍會執行、AV_Data_Capture 搬走原始影片、搬移中斷可能弄丟檔案）與寫入完成誤判皆已修正。舊版所列缺口（佇列持久化、near-phash 閾值、CI、整合測試、Watcher E2E、Windows 寫入完成偵測、schema 版本化、`ON CONFLICT`）皆已隨 v0.2 完成；番號規則寫死已由 #80 解決。

| 缺口 | 現況 | 備註 |
|------|------|------|
| v0.3.0 尚未由人實際操作 | 掃描、播放牆、`idam://` 連結與 MSI 安裝檔未在 Windows 測試；NSIS 安裝檔的安裝、啟動與升級由發布流程自動測試 | 見「建議下一步」 |
| 唯讀檔跨磁碟搬移失敗，並留下副本（v0.3.0 以前） | `main` 已修正，待下一版發布 | [v0.3.0 實測](https://github.com/william563214/intelligent-dam/actions/runs/51548926050) |
| 唯讀檔跨磁碟「覆蓋」失敗，並留下 `.idam-tmp-*`（v0.3.0 以前） | `main` 已修正，待下一版發布；已留下的 `.idam-tmp-*` 需手動刪除 | [v0.3.0 實測](https://github.com/william563214/intelligent-dam/actions/runs/51549536241) |
| ThePornDB 新作來源未實際連線測試 | 依官方 API 規格完成，只用模擬回應測試 | 需用真實 token 確認；Issue [#78](https://github.com/william563214/intelligent-dam/issues/78) |
| `idam` 多數指令未用安裝後的程式測試 | 發布流程會確認安裝檔帶有 `idam.exe`，並執行 `search` 與 `health`；其他指令只有 CI 的 `cargo test`。不提供掃描與刮削 | Issue [#87](https://github.com/william563214/intelligent-dam/issues/87) |
| 錯誤回報未實際送到 Sentry | 以本機假伺服器測試傳送內容與格式 | 需建立 Sentry 專案並設定 `IDAM_SENTRY_DSN`；Issue [#81](https://github.com/william563214/intelligent-dam/issues/81) |
| 無 tauri-driver E2E | 已有 command 層與 Watcher 整合測試；未涵蓋真實視窗操作 | 於 [#35](https://github.com/william563214/intelligent-dam/issues/35) 決定延後 |

---

## 分階段 Checklist

### MVP wrap-up（Issues #1–#5）— DONE

補齊 MVP 與 SPEC 的落差；已全部合入 `main`。

- [x] **1. Persist settings on Tauri side** — Issue [#1](https://github.com/william563214/intelligent-dam/issues/1) → PR [#15](https://github.com/william563214/intelligent-dam/pull/15)（`f7496aa`）
- [x] **2. End-to-end scraping** — Issue [#2](https://github.com/william563214/intelligent-dam/issues/2) → PR [#16](https://github.com/william563214/intelligent-dam/pull/16)（`9524fba`）；含 `scrape_failed`
- [x] **3. Compute phash during scan** — Issue [#3](https://github.com/william563214/intelligent-dam/issues/3) → PR [#17](https://github.com/william563214/intelligent-dam/pull/17)（`75a885e`）
- [x] **4. Wire hover preview to Sprite / VTT** — Issue [#4](https://github.com/william563214/intelligent-dam/issues/4) → PR [#18](https://github.com/william563214/intelligent-dam/pull/18)（`d362440`）
- [x] **5. File status machine** — Issue [#5](https://github.com/william563214/intelligent-dam/issues/5) → PR [#19](https://github.com/william563214/intelligent-dam/pull/19)（`f34f66c`）；`scrape_failed` 來自 #16

### Automation core（Issues #6–#11）— DONE

Checklist **項目編號 = Issue 編號**（修正舊稿 item 7/8 與 Issue #7/#8 對調）。

- [x] **6. notify Watcher** — Issue [#6](https://github.com/william563214/intelligent-dam/issues/6) → PR [#21](https://github.com/william563214/intelligent-dam/pull/21)（`ca2600d`）
- [x] **7. Auto pipeline** — Issue [#7](https://github.com/william563214/intelligent-dam/issues/7) → PR [#23](https://github.com/william563214/intelligent-dam/pull/23)（`c23f4d8`）；經 #24 佇列排程
- [x] **8. Wait until file write completes** — Issue [#8](https://github.com/william563214/intelligent-dam/issues/8) → PR [#22](https://github.com/william563214/intelligent-dam/pull/22)（`a48b1d7`）
- [x] **9. Handlebars path template rename / move** — Issue [#9](https://github.com/william563214/intelligent-dam/issues/9) → 實作於 PR [#23](https://github.com/william563214/intelligent-dam/pull/23)（`c23f4d8`）
- [x] **10. Task queue + progress events** — Issue [#10](https://github.com/william563214/intelligent-dam/issues/10) → PR [#24](https://github.com/william563214/intelligent-dam/pull/24)（`cff2456`）
- [x] **11. Dedup by phash / path** — Issue [#11](https://github.com/william563214/intelligent-dam/issues/11) → PR [#25](https://github.com/william563214/intelligent-dam/pull/25)（`bda2eaf`）

### UX polish（Issue #12）— DONE

- [x] **一鍵整理** — 影片庫「一鍵整理」對可整理檔 enqueue 既有 scrape→move→preview 佇列（`organize_eligible_files_command`）
- [x] **批次操作** — 影片庫多選 + 批量刮削／預覽／整理（`enqueue_pipeline_jobs_command`）
- [x] **錯誤日誌** — SQLite `ErrorLog` +「錯誤日誌」分頁；pipeline／手動刮削／FFmpeg 失敗入庫
- [x] **Settings：資料夾選擇器 + 連線／可用性測試** — `tauri-plugin-dialog` 選掃描／AVDC；FFmpeg／AVDC／StashDB 測試（`test_connectivity_command`）

追蹤：Issue [#12](https://github.com/william563214/intelligent-dam/issues/12) → PR [#26](https://github.com/william563214/intelligent-dam/pull/26)（`a2c96e6`）。

### v0.1.0 — RELEASED

- [x] **Release prep** — PR [#29](https://github.com/william563214/intelligent-dam/pull/29) merge commit `6d19ef9`；tag [`v0.1.0`](https://github.com/william563214/intelligent-dam/releases/tag/v0.1.0)
- [x] **Linux 安裝包** — `.deb`／`.rpm`／`.AppImage`（校驗：`SHA256SUMS`）
- [x] **Windows 安裝包** — MSI／NSIS；PR [#30](https://github.com/william563214/intelligent-dam/pull/30)（`f40cd0b`，`release-windows.yml`）；**未簽章**／可能觸發 SmartScreen（校驗：`SHA256SUMS-windows.txt`）
- [x] **macOS 安裝包** — **已取消**（Owner decision 2026-12-07）；不再維護 `release-macos.yml`／macOS CI（Issue [#39](https://github.com/william563214/intelligent-dam/issues/39)）

### v0.1.1 — RELEASED

- [x] **版本對齊與安裝檔** — Issue [#125](https://github.com/william563214/intelligent-dam/issues/125) → PR [#127](https://github.com/william563214/intelligent-dam/pull/127)；Release [`v0.1.1`](https://github.com/william563214/intelligent-dam/releases/tag/v0.1.1)

### v0.2（Issues #31–#40、#73–#77）— DONE，v0.2.0 預先發行

#### 必做

- [x] **31. CI** — Issue [#31](https://github.com/william563214/intelligent-dam/issues/31)：`cargo test`／`clippy` + `vitest`（Linux／Windows，`--locked`） → PR [#43](https://github.com/william563214/intelligent-dam/pull/43)
- [x] **33. ON CONFLICT** — Issue [#33](https://github.com/william563214/intelligent-dam/issues/33)：`get_or_create_tag` 改用 `INSERT … ON CONFLICT` → PR [#44](https://github.com/william563214/intelligent-dam/pull/44)
- [x] **32. user_version** — Issue [#32](https://github.com/william563214/intelligent-dam/issues/32)：導入 `PRAGMA user_version` 遷移框架 → PR [#46](https://github.com/william563214/intelligent-dam/pull/46)
- [x] **35. invoke 整合測試** — Issue [#35](https://github.com/william563214/intelligent-dam/issues/35)：臨時 DB 的 Tauri invoke 整合測試（**tauri-driver E2E 延後**，見該 Issue） → PR [#48](https://github.com/william563214/intelligent-dam/pull/48)
- [x] **34. 持久化 task queue** — Issue [#34](https://github.com/william563214/intelligent-dam/issues/34)：佇列持久化與重啟恢復（需 #32） → PR [#49](https://github.com/william563214/intelligent-dam/pull/49)

#### 建議

- [x] **36. Watcher E2E** — Issue [#36](https://github.com/william563214/intelligent-dam/issues/36)：notify→穩定度→ingest→queue（需 #35） → PR [#52](https://github.com/william563214/intelligent-dam/pull/52)
- [x] **37. Windows 寫入完成偵測** — Issue [#37](https://github.com/william563214/intelligent-dam/issues/37)（需 #36） → PR [#53](https://github.com/william563214/intelligent-dam/pull/53)
- [x] **38. Near-phash 誤判** — Issue [#38](https://github.com/william563214/intelligent-dam/issues/38)：閾值調整＋疑似重複確認 → PR [#55](https://github.com/william563214/intelligent-dam/pull/55)
- [x] **39. macOS workflow** — Issue [#39](https://github.com/william563214/intelligent-dam/issues/39)：**已取消**（Owner decision 2026-12-07）；移除 `release-macos.yml` 與 macOS CI，專案不再支援 macOS 發行

#### 可延後

- [x] **40. Handlebars helpers + 碰撞 UI** — Issue [#40](https://github.com/william563214/intelligent-dam/issues/40)（需 #35）

#### #34 / #40 後續

- [x] **50. 搬檔中途當機後補寫 DB 路徑** — Issue [#50](https://github.com/william563214/intelligent-dam/issues/50)：來源不在、目的地在且可確認同一檔時 heal `Files.path`（schema 維持 v6；與 #59 的 `.idam-bak`／`.idam-tmp-*` 殘檔互不混淆）
- [x] **59. #58 follow-ups** — Issue [#59](https://github.com/william563214/intelligent-dam/issues/59)：grapheme truncate、段長 255 bytes、skip 不重進碰撞、suffix 查 DB、去掉 API 冗餘 `existing_path`、occupant 覆寫 ErrorLog、startup 掃描 sidecars、hardlink occupant、N4 覆寫 crash 重啟完成 commit（NOCASE／NFD／尾端分隔／Volume 前綴見 [#63](https://github.com/william563214/intelligent-dam/issues/63)）


#### 整理安全與搜尋（peach 概念，#73–#77）

> **參考來源與授權限制**：v0.2 新增項（#73–#77）與 Phase 4 各項借鏡 [peach-mitao/peach](https://github.com/peach-mitao/peach)（AGPL-3.0）。**只參考概念，不得複製其程式碼，以 Rust 自行重寫**；PR 審查時需確認無 AGPL 程式碼混入。

- [x] **73. 整批整理預覽／確認／一鍵還原** — Issue [#73](https://github.com/william563214/intelligent-dam/issues/73)：schema v8 批次 log，基於 #69 `pending_move_to` → PR [#90](https://github.com/william563214/intelligent-dam/pull/90)
- [x] **74. 消失檔案兩段式對帳** — Issue [#74](https://github.com/william563214/intelligent-dam/issues/74)：唯讀檢查→確認後清理；清孤兒 sprite／VTT；有個人資料的列標「已消失」保留，再出現自動接回
- [x] **72. 跨平台 NFC path lookup key** — Issue [#72](https://github.com/william563214/intelligent-dam/issues/72)：schema v17 `Files.path_lookup_key`；`Files.path` 仍保留原 codepoints 供 FS；occupant／collision／lookup 走 NFC 鍵
- [x] **75. 縮圖前檢查磁碟空間＋抽幀密度檔位** — Issue [#75](https://github.com/william563214/intelligent-dam/issues/75) → PR [#155](https://github.com/william563214/intelligent-dam/pull/155)
- [x] **76. FTS5 trigram 全文搜尋** — Issue [#76](https://github.com/william563214/intelligent-dam/issues/76)：短查詢（<3 字元）退回 `LIKE` → PR [#156](https://github.com/william563214/intelligent-dam/pull/156)
- [x] **77. NFO 只補空欄位＋接手已有收藏** — Issue [#77](https://github.com/william563214/intelligent-dam/issues/77)：覆蓋既有值需複核、手動欄位不被覆蓋；先寫 ADR → PR [#118](https://github.com/william563214/intelligent-dam/pull/118)、[#120](https://github.com/william563214/intelligent-dam/pull/120)

#### 片庫、設定與刮削（原 ROADMAP 未列，已合入）

- [x] 掃描 phash 分批寫入與進度 — Issue [#95](https://github.com/william563214/intelligent-dam/issues/95) → PR [#104](https://github.com/william563214/intelligent-dam/pull/104)
- [x] 設定：掃描／產生選項與並行度 — Issue [#96](https://github.com/william563214/intelligent-dam/issues/96) → PR [#152](https://github.com/william563214/intelligent-dam/pull/152)
- [x] 設定：刮削來源、金鑰與優先序 — Issue [#97](https://github.com/william563214/intelligent-dam/issues/97) → PR [#151](https://github.com/william563214/intelligent-dam/pull/151)
- [x] 設定：介面與日誌 — Issue [#98](https://github.com/william563214/intelligent-dam/issues/98) → PR [#153](https://github.com/william563214/intelligent-dam/pull/153)
- [x] 片庫篩選、排序與分頁 — Issue [#99](https://github.com/william563214/intelligent-dam/issues/99) → PR [#135](https://github.com/william563214/intelligent-dam/pull/135)
- [x] 資料夾樹瀏覽 — Issue [#100](https://github.com/william563214/intelligent-dam/issues/100) → PR [#149](https://github.com/william563214/intelligent-dam/pull/149)
- [x] 標籤／廠商／演員分類頁 — Issue [#101](https://github.com/william563214/intelligent-dam/issues/101) → PR [#147](https://github.com/william563214/intelligent-dam/pull/147)
- [x] 列表與封面牆檢視 — Issue [#102](https://github.com/william563214/intelligent-dam/issues/102) → PR [#145](https://github.com/william563214/intelligent-dam/pull/145)
- [x] ThePornDB 刮削來源 — Issue [#103](https://github.com/william563214/intelligent-dam/issues/103) → PR [#121](https://github.com/william563214/intelligent-dam/pull/121)
- [x] 刮削來源 ID — Issue [#108](https://github.com/william563214/intelligent-dam/issues/108) → PR [#116](https://github.com/william563214/intelligent-dam/pull/116)
- [x] 評分、播放次數與上次觀看 — Issue [#109](https://github.com/william563214/intelligent-dam/issues/109) → PR [#146](https://github.com/william563214/intelligent-dam/pull/146)
- [x] 批次編輯元資料 — Issue [#110](https://github.com/william563214/intelligent-dam/issues/110) → PR [#148](https://github.com/william563214/intelligent-dam/pull/148)
- [x] 資料庫備份與還原 — Issue [#111](https://github.com/william563214/intelligent-dam/issues/111) → PR [#150](https://github.com/william563214/intelligent-dam/pull/150)
- [x] 整理輸出收到指定根目錄 — Issue [#124](https://github.com/william563214/intelligent-dam/issues/124) → PR [#126](https://github.com/william563214/intelligent-dam/pull/126)
- [x] 媒體資訊（時長、解析度、編碼） — Issue [#130](https://github.com/william563214/intelligent-dam/issues/130) → PR [#138](https://github.com/william563214/intelligent-dam/pull/138)
- [x] 卡片時長、解析度與待處理標記 — Issue [#131](https://github.com/william563214/intelligent-dam/issues/131) → PR [#142](https://github.com/william563214/intelligent-dam/pull/142)
- [x] 路由與檔案詳情頁 — Issue [#132](https://github.com/william563214/intelligent-dam/issues/132) → PR [#137](https://github.com/william563214/intelligent-dam/pull/137)
- [x] 預設播放器開啟／檔案總管顯示 — Issue [#133](https://github.com/william563214/intelligent-dam/issues/133) → PR [#143](https://github.com/william563214/intelligent-dam/pull/143)
- [x] 「待處理」篩選 — Issue [#134](https://github.com/william563214/intelligent-dam/issues/134) → PR [#144](https://github.com/william563214/intelligent-dam/pull/144)

### Phase 4（Issues #78–#87）

> **參考來源與授權限制**：v0.2 新增項（#73–#77）與 Phase 4 各項借鏡 [peach-mitao/peach](https://github.com/peach-mitao/peach)（AGPL-3.0）。**只參考概念，不得複製其程式碼，以 Rust 自行重寫**；PR 審查時需確認無 AGPL 程式碼混入。

建議順序：**番號規則（#80）第一**，因為它是 #83／#85／#86 的前置；接著追更（#78）與口味分析（#79）。

- [x] **80. 番號規則（正則＋設定檔）**（完成於 `feat/number-rules`） — Issue [#80](https://github.com/william563214/intelligent-dam/issues/80)：刮削與輸出模板共用 `number_rules.rs`；#83／#85／#86 的前置
- [x] **78. 追更＋想要清單**（StashDB 來源與想要清單完成於 `feat/follow-releases`；ThePornDB 來源完成於 `feat/theporndb-follows`）— Issue [#78](https://github.com/william563214/intelligent-dam/issues/78)：追蹤創作者／系列／女優，定期刮外站列新作，只通知不下載；**只抓公開頁面、不代登入、不用 cookie、請求頻率限制**；來源可插拔、站台改版可降級；想要清單表
- [x] **79. 本機口味分析**（完成於 `feat/taste-profile`；不含看片趨勢與系列偏好） — Issue [#79](https://github.com/william563214/intelligent-dam/issues/79)：只用本機觀看與評分紀錄；所需的評分與播放次數欄位已由 #109 提供
- [x] **86. 瀏覽器一鍵加入**（完成於 `feat/idam-link`，採 `idam://` 加書籤小工具） — Issue [#86](https://github.com/william563214/intelligent-dam/issues/86)：擴充或 `idam://`，只加進想要清單、不下載（依賴 #78、#80）；若採瀏覽器擴充，建議以 [download_classify](https://github.com/william563214/download_classify) 為基礎，與 unified-downloader 共用
- [x] **85. 跨站關注**（完成於 `feat/feed-follows`，支援 RSS／Atom） — Issue [#85](https://github.com/william563214/intelligent-dam/issues/85)：只彙整使用者提供的 RSS／網址，同作品合一卡；不代登入、不用 cookie
- [x] **83. 播放牆挑片**（完成於 `feat/play-wall`） — Issue [#83](https://github.com/william563214/intelligent-dam/issues/83)：全螢幕可拖動封面牆、原位播放、版本／分卷切換（前置 #80）
- [x] **84. 播放器字幕** — Issue [#84](https://github.com/william563214/intelligent-dam/issues/84)：本地 SRT／ASS 與樣式（`feat/local-subtitles`）、SubtitleCat 來源（`feat/online-subtitles`，預設關閉，標示可能為機器翻譯）
- [x] **87. MCP 與 CLI 操控**（MCP 初版完成於 `feat/library-tools`；`idam` 完成於 `feat/idam-cli`，不含掃描與刮削） — Issue [#87](https://github.com/william563214/intelligent-dam/issues/87)：`idam-core` → CLI／MCP（stdio、僅本機）；設計見 [ADR 0001](./docs/adr/0001-mcp-cli.md)（MCP 初版採並行方案 A）
- [x] **81. Sentry 錯誤回報**（完成於 `feat/error-reports`，未使用 Sentry SDK，因其最新版需要 Rust 1.89） — Issue [#81](https://github.com/william563214/intelligent-dam/issues/81)：預設關閉、自選開啟、遮蔽檔案路徑
- **82. 人臉偵測（ONNX）** — Issue [#82](https://github.com/william563214/intelligent-dam/issues/82)：**不做**（2026-12-24 關閉，與「明確不做」的內建 ONNX 一致）

> 播放牆（#83）與字幕（#84）放 Phase 4 而非 v0.2：兩者都是新增 UI 功能而非既有流程的安全／正確性修補，且 #83 依賴 #80 番號規則、#84 含外部來源外掛，規模超出 v0.2「小到中」範圍。

### 收藏工具與 AI 接口（PR [#170](https://github.com/william563214/intelligent-dam/pull/170)）— DONE

- [x] **進階篩選與智慧片單** — schema v18
- [x] **演員／片商別名合併** — schema v19，可逐次還原
- [x] **重複檔比較與空間回收** — 只移到資源回收筒；Windows 行為待實機驗證
- [x] **收藏健康報告**
- [x] **AI 接口（MCP）** — schema v20，預設關閉，見 [ADR 0001](./docs/adr/0001-mcp-cli.md)

### 明確不做 (Out of scope)

- 內建 AI 模型（ONNX Runtime、CLIP）、人臉偵測與向量搜尋（原 Issue [#13](https://github.com/william563214/intelligent-dam/issues/13)、[#82](https://github.com/william563214/intelligent-dam/issues/82)，2026-12-24 關閉）
- 手機與 Web 存取（MCP 也僅 stdio 本機，不開網路埠）
- 即時轉碼
- 網盤與磁力下載（追更／想要清單／瀏覽器加入都只記錄與通知，不下載）

---

## 相關文件

- [SPECIFICATION.md](./SPECIFICATION.md) — 架構、Schema、自動化流程與刮削規格
- [README.md](./README.md) — 安裝、開發、已知限制

---

## 協作備註

- 實作請開 PR；本 roadmap 僅文件與優先序。
- **合併請威廉明確指示**。
- 細項追蹤以 GitHub Issues 為準；合入後請同步勾選本檔 checklist 並更新 Known Gaps。
