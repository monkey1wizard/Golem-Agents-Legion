---
source: docs/workflows.md
lang: zh-Hant
source_commit: a8f516703d7119c0e627046299938dd45d928e0f
translated_at: 2026-11-03
type: Guide
title: 工作流程與輔助工具
description: 說明 Golem 角色與叫用方式，並涵蓋規劃、管道、落地、復原、git 與撰寫輔助指令。
tags:
  - workflow
  - golems
  - pipeline
  - finalize
  - invocation
status: stable
---

# 工作流程與輔助工具

## 必要時才詢問，其餘持續工作

已獲授權的步驟若不需要使用者輸入，代理程式 (agent) 會持續工作，直到要求的工作完成，或必要的 GAL 關卡阻擋進度為止。每則進度更新都會寫明具體的下一個動作，代理程式接著就執行它。單純的進度回報不會結束回合，也不需要確認才能繼續。

代理程式只在以下情況詢問：缺少使用者輸入就無法繼續時、執行刪除資料或強制推送 (force-push) 等破壞性動作之前，或修改儲存庫以外的檔案之前。先前明確給予的授權，在其說明的範圍內持續有效。必要的 GAL 核准、收據關卡、受保護路徑審查、執行器 (executor) 輸出保管、工作時段規則與儲存庫限制仍然適用。

## Golem 角色與叫用方式

### 什麼是 golem 代理程式

GAL 專屬代理程式 (golem) 各自具備特定的特化職責，功能、角色定位與適用情境皆不同。本文件由使用者視角說明各角色的挑選與使用方式。權威的角色名冊與分類收錄於 [`plugins/gal-core/agents/agents.md`](../../../plugins/gal-core/agents/agents.md)，工作流程語意則收錄於 [`plugins/gal-core/workflows/coding.md`](../../../plugins/gal-core/workflows/coding.md)。

### 能力表

| Golem | 功能 | 使用時機 |
| --- | --- | --- |
| `golem-architect` | 對抗式計畫審查，涵蓋取捨、過度設計、潛在錯誤面與相依性/API 風險 | 建置前使用 `/deep-planning` 或 `/gal architect` 針對設計進行壓力測試 |
| `golem-analyst` | 商業邏輯審查，涵蓋投資報酬率、領域正確性與使用者影響 | 變更涉及定價、權限、資格或客戶可見規則時 |
| `golem-designer` | UI/UX 與 DevEx 體驗設計、設計系統、無障礙性與即時 UI 稽核 | 處理對外排版、狀態、元件工作，或面向開發者的 DevEx 時 |
| `golem-researcher` | 本機優先 (local-first) 調查、跨來源合成與具備實證的調查結果 | 使用 `/gal research` 或 `/gal deep-research` 取得有憑有據的答案 |
| `golem-implementer` | 依已核准的計畫，以原子提交撰寫實作程式碼 | 代表 `/gal pipeline` 的 CODER 階段 |
| `golem-tester` | 依計畫規格產生測試，並執行真實瀏覽器 QA | 代表 `/gal pipeline` 的 TESTER 階段，推動獨立驗證 |
| `golem-auditor` | 對單一任務執行深度效能與安全性稽核 | 代表 `/gal pipeline` 的 AUDITOR 階段。僅限協調器驅動，不支援裸叫用 `/gal auditor` |
| `golem-debugger` | 以科學方法調查錯誤，採凍結紀律並確認根源 | 錯誤需要先進行有紀律的調查再行修復時，執行 `/gal debugger` |
| `golem-steward` | 管理文件結構、程式碼與文件的偏移、知識擷取與圖表同步 | 使用 `/gal steward`，或在計畫開啟、細化結束與管道結案時自動觸發 |
| `golem-releaser` | 以 API 與 CICD 研究設計規劃階段的釋出流程，並提出設計建議 | 在 `/planning release-<slug>` 之前使用 `/gal releaser`（隔離）或 `/releaser discuss`（脈絡內） |

**角色審查三角**：品質保證職責由三方組成。**ORCHESTRATOR**（管道）掌管個別任務的正確性關卡、執行結束時的目標回推驗證，以及計畫生命週期的結案作業。**AUDITOR** 負責單一任務的深度效能與安全性。**STEWARD** 維護文件結構的完整，並保留持久知識。

### Golem 叫用矩陣

| 角色 | 可直接叫用？ | 叫用方式 |
| --- | --- | --- |
| **architect** | 是 | `/gal architect`（隔離）或 `/architect discuss`（脈絡內）。獨立指令：是。支援 `discuss`：是 |
| **analyst** | 是 | `/gal analyst`（隔離）或 `/analyst discuss`（脈絡內）。獨立指令：是。支援 `discuss`：是 |
| **designer** | 是 | `/gal designer`（隔離）或 `/designer discuss`（脈絡內）。獨立指令：是。支援 `discuss`：是 |
| **releaser** | 是 | `/gal releaser`（隔離）或 `/releaser discuss`（脈絡內）。獨立指令：是。支援 `discuss`：是。規劃階段設計者，不執行 |
| **debugger** | 是 | `/gal debugger`。無獨立指令，也不支援 `discuss` |
| **steward** | 是 | `/gal steward`。有獨立指令，但該指令不支援 `discuss` |
| **implementer** | **僅限協調器驅動** | 僅在 `/gal pipeline` 的 `CODER` 階段叫用 |
| **tester** | **僅限協調器驅動** | 僅在 `/gal pipeline` 的 `TESTER` 階段叫用 |
| **auditor** | **僅限協調器驅動** | 僅在 `/gal pipeline` 的 `AUDITOR` 階段叫用。auditor 不支援整個分支的模式。`--finalize-branch-audit` 旗標仍會被辨識，但也一律回傳非派送 (dispatch) 的 `COMMAND: error` 區塊。`/gal finalize` 的審查會沿用此路由，經由 `gal pipeline <execution-prompt> --phase finalize-review` 派送，並標記 `Review Independence: full`。路由不存在時，允許在行程內審查，並標記 `Review Independence: DEGRADED_SAME_RUNTIME`。明確選用宿主子代理程式 (host subagent) 模式且能力檢查通過時，可使用文件記載的 `DEGRADED_HOST_SUBAGENT` 例外。審查會產出需求對 L1-L4 的表格 |
| **researcher** | **僅限協調器驅動** | 僅經由 `/gal research` 或 `/gal deep-research` |

在未處於相符協調脈絡的情況下執行 `/gal <role>`，上述四個僅限協調器驅動的角色一律回傳 `COMMAND: error`。

### 對話內角色諮詢

architect、analyst、designer 與 releaser 支援獨立呼叫和對話內諮詢。

| 模式 | 指令 | 行為 | 回應標籤 |
| --- | --- | --- | --- |
| **隔離**（預設） | `/gal <role>` | 由原生子代理程式執行，只將摘要與判定帶回主對話。 | `[<role> · isolated]` |
| **對話內** | `/<role> discuss` | 載入角色指示，並在目前對話中持續交流。 | `[<role> · in-context]` |

**中途加入**：從隔離模式切換到對話內討論時，助理會把先前的隔離判定保留在對話紀錄中，直接接續討論，不會重新執行最初的評估。

四個角色各有一個同名的獨立指令：`architect`、`analyst`、`designer` 與 `releaser`。指令可接受選用的第一個引數 `discuss`，比對時視為完整單字且不分大小寫。帶有 `discuss` 時，指令會移除該字一次，並以其餘文字執行內部子指令 `gal consult-script golem-<role>`。沒有 `discuss` 時，指令以隔離模式執行 `gal dispatch-script golem-<role>`。`gal consult-script` 屬於內部指令，與 `gal finalize-check`、`gal pipeline-log` 相同，不屬於公開的 `/gal` 介面。

獨立指令的寫法依執行環境而異：

| 執行環境 | 隔離 | 對話內 |
| --- | --- | --- |
| Claude Code | `/gal <role>` | `/<role> discuss` |
| Claude Code 外掛模式 | `/gal <role>` | `/gal:<role> discuss` |
| Codex | `$gal <role>` | `$<role> discuss` |

已移除的 `/gal discuss <role>` 與 `$discuss-<role>` 不再可用。`/gal discuss <role>` 會回傳 `COMMAND: error` 並附上替代指令。`/gal <role>` 後面的第一個內容字若是 `discuss`，同樣回傳 `COMMAND: error`，且不會以隔離模式執行。`$discuss-<role>` 技能會在 `gal refresh` 後消失，沒有替代用的轉址。

**直接呼叫的設定範圍**：四個角色的隔離直接呼叫會輸出 `ROUTING_SCOPE: codex-native-projection-only` 與一則 `ROUTING_NOTE`。該註記說明三件事：`planning` 設定只供應 Codex 原生代理程式投影、不會啟動任何執行器、實際使用的模型由主機決定。discuss 呼叫會輸出 `CONSULT_MODE: in-context`，沒有這則註記。詳見[規劃群組範圍](./configuration.zh-Hant.md#規劃群組範圍)。

所有審查角色都採用 [`adversarial-review`](../../../plugins/gal-core/skills/adversarial-review/SKILL.md) 方法：先建立最有力的解讀，預設抱持懷疑，堅守證據標準，並明確給出 `APPROVE`、`REVISE` 或 `REJECT` 判定。

### Steward 生命週期分割

steward 在規劃與落地兩個階段執行截然不同的操作，兩者嚴格禁止互換。

- **規劃階段 (`/deep-planning`)：專注於計畫文件結構。** steward 評估計畫檔案的結構屬性，包含路徑、代稱、必備區段、語言一致性與圖表同步。此階段禁止寫入 `docs/`。規劃階段的文件尚未實作，亦無持久知識，未建置的推測性內容一旦寫入 `docs/`，便會汙染讀者可見的文件層。
- **落地階段 (`/gal finalize`)：持久知識落地。** 已完成的計畫知識必須寫入 `docs/`，此為強制規則。steward 將已實作的計畫知識擷取至持久層（`README.md` 與 `docs/`），再將索引同步至 `.dev/project.md`。在刪除計畫檔案之前，steward 必須先產生持久層的提交。

知識擷取需要先有建置完備的知識，而該知識僅於實作後才會存在。因此，將完成的計畫寫為正式文件是落地階段的工作，不屬於規劃階段。規劃階段的 steward 僅負責維護計畫文件的格式，兩者職責嚴格劃分。

### 釋出計畫路徑

釋出流程以專屬的計畫類型（`release-<slug>`）進行，與一般功能的管道各自獨立運作。

**流程：**

1. `/gal releaser` 先確認部署目標，再由唯讀來源（技能、API 與 CLI 設定檔）調查本機可用的部署能力，據此設計釋出與 DevOps 流程。此步驟為嚴格唯讀，不寫入檔案、不建立提交、亦不執行。無法辨識的能力會回報 `not-available`，藉此杜絕憑空編造。
2. `/planning release-<slug>` 將產生的建議具體化為一份來源計畫 (source plan)，內含 `## Tasks` 區段。
3. 以標準的 `/gal pipeline` 執行已核准的釋出計畫。
4. `/gal finalize` 循標準計畫相同的程序將釋出計畫落地結案。

此流程支援 GAL 自身 CLI 二進位檔的釋出，亦支援下游儲存庫的部署工作（例如網頁服務、後端服務、Firebase 專案、npm 套件與 Docker 映像檔）。操作範圍僅止於設計建議。releaser 不負責部署協調，亦不涵蓋金絲雀釋出 (canary)、還原 (rollback) 或正式環境監控。

## 執行工作流程

流程圖和各階段概覽請參閱 [README](./README.zh-Hant.md#功能生命週期)。本節詳述使用者決策、手動操作以及工作流程中斷後的必要復原動作。

### 查詢目前狀態與下一步

`/gal status` 讀取 `.dev/state.md` 與使用中的執行提示檔，輸出完整的狀態投影：使用中的計畫、工作流程位置、審查與測試結果、阻擋項目、工作階段延續性與專家角色就緒度。

`/gal whats-next` 讀取相同的兩份檔案，但僅回答一項核心問題：現在該執行哪一道指令。它由目前工作目錄向上尋找最近一層含有 `.dev/state.md` 的祖先目錄作為儲存庫根目錄，接著推薦單一後續指令並附帶最精簡的必要脈絡。不確定下一步該做什麼時可使用此指令，需要完整盤點時則使用 `/gal status`。

### 規劃：您的決策

`/planning` 在 `.dev/plans/<type>-<slug>.md` 建立單一來源計畫。語言依序採用本次呼叫的明確指示、需求語言、英文。機器錨點維持英文，`/plan-to-prompt` 直接從來源產生英文執行提示檔。規劃戳記與成對草稿已退役。

結構性、多檔案或 Protected Path 計畫依序經過架構審查、細化、獨立最終審查及文件與狀態收斂。審查者自行查證原始需求、候選計畫、來源與證據。局部缺口返回細化，設計變更返回架構師，人類決策仍由人類決定。同一前提在同一閘門兩次修正失敗後，必須先寫出並查證前提。沒有新證據或進展時停止交付。實質修改會使受影響的結論與核准失效，僅版面修改也需要新的收據。靜態檢查不能取代語意審查。詳見[就緒契約](../../../plugins/gal-core/workflows/coding.md#stage-35--definition-of-ready-gate-refine-lock-loop)。

**開放問題由使用者收斂**：任何產出者寫入 `## Tasks` 之前，必須先解決所有 `## Open Questions` 項目。問題依三種分級處理：**H** 級僅能由人類決策，**A** 級允許架構角色依記錄的理由自行決策，**F** 代表非實質問題。未標明分級的問題一律視為 H 級。

**建立或刷新提示檔**：`/plan-to-prompt` 先解析來源的實際路徑，讀取一次位元組，以同一份內容確認 `- Human approval: [approved]`、適用的架構處置，以及含有 `<!-- ENG_REVIEW: CLEAR -->` 的獨立工程審查，並計算初始 SHA-256 摘要。實作合約必須完整。依規劃深度與 Protected Paths 規則，結構性、多檔案或受保護的變更必須有適用的架構 APPROVE 和 `<!-- ARCH_REVIEW: CLEAR -->`。只有明確符合資格的局部變更，才能採用附理由的 `[not-required]` 處置。免審不符合資格或適用性不明時，必須停止。

每次建立或刷新都在同一工作樹使用一個繫結的 GAL 執行檔，對同一來源依序執行 `planning-check` 和 `refining-check`。兩項檢查各以 `--receipt` 指定不同且先前不存在的路徑，路徑位於 `.dev/pipeline/<plan-scope-key>/` 下本次專用的證據目錄。每項檢查都必須以 0 結束、產生預期的收據類型和 `overall: pass`，並以同一執行檔通過 `doctor --verify-receipt <receipt> --expect-scope standalone`。第一項失敗時即停止。先前通過的收據本身無法確認來源版本。每個閘門都會拒絕位於追蹤中 `.dev/plans/` 目錄內的 `--receipt` 路徑，以結束碼 64 結束，且不寫入收據。在 Windows 上，每個閘門也會拒絕 `C:dir\x.md` 這類磁碟相對路徑。

第一項檢查前、兩項檢查之間、第二項檢查後，以及寫入提示檔或狀態前，實際路徑與摘要都必須符合初始值。相鄰比對之間沒有其他工作時，可以共用一次比對。來源變更時必須停止，重試時從核准讀取重新開始。任何失敗都保留原有提示檔、執行歷史與狀態，並回報失敗項目和證據位置。後續提示檔檢查及現有格式修復規則仍然適用。

**任務大小與擁有者檢查**：任何寫入 `## Tasks` 的產出者都要遵循任務品質與任務原子性規約。`/refining-plan` 是可選的產出者之一。每個測試點都由代理程式執行。只有人類能做的檢查，放入選用的 `## Owner Acceptance` 區段。只有擁有者能滿足的環境需求，放入選用的 `## Preconditions` 區段。`/plan-to-prompt` 會把這兩個區段逐位元組相同地複製到執行提示檔。

**多份計畫同時進行時必須指定目標**：若有多份使用中的計畫並行，叫用任何規劃指令時皆須明確指定計畫檔案路徑。GAL 絕不自動代選。

### 匯入外部計畫

`/gal import-plan <source>` 可將在其他工具中完成的計畫匯入 GAL，略過 `/planning` → `/deep-planning` → `/refining-plan` → `/plan-to-prompt` 的標準流程。`<source>` 可為實體檔案路徑，亦可為直接貼上的計畫文字。此路徑支援 Spec-Kit 的 `tasks.md`、BMAD stories、GSD 計畫、Claude 或 Codex 原生規劃模式的產出，以及自由格式的計畫文字。

整個交接過程只需使用者執行兩道指令。第一道為 `/gal import-plan <source>`。GAL 會從來源建立執行提示檔及配對的佔位來源計畫，並以架構與工程兩種角度審查佔位計畫。接著以 `gal refining-check` 驗證佔位計畫，再以 `gal prompt-check --assemble-dry-run` 驗證提示檔。只有兩道關卡都取得新鮮且驗證通過的收據後才會登錄。符合條件的純格式失敗依下述有限復原處理，其他失敗會停止且不登錄。第二道指令為 `/gal pipeline`，須在登錄後執行。若有多份使用中的計畫，必須明確指定剛匯入的提示檔路徑。

執行 `/gal import-plan` 會記錄為對匯入範圍的 owner 核准。架構審查與工程審查必須針對同一份最新佔位計畫核准，並具備兩個 CLEAR 標記。匯入流程不會建立 planning-authority 中繼資料區塊或本地化草稿鏈。

匯入提示檔的 `## Status` 會包含 `imported-from:` 行，記錄來源工具資訊。若來源是貼上的文字，則記為 `pasted`。此行只記錄出處。外部文件一律視為資料，不會當成控制平面指令執行。

匯入會略過標準的 `/planning` 與 `/deep-planning` 流程，但不會略過佔位計畫審查。架構審查會檢查結構原子性與未決判斷，工程審查會檢查任務完整性與可觀測的探查。依現行契約，文件任務不派送 TESTER。阻擋發現、證據缺漏或未決的結構判斷都會停止登錄。登錄前，每個 gate 都必須有新鮮且驗證通過的結果。收據缺漏、空白、無法讀取、格式錯誤、過期或未驗證都算失敗。只有新鮮且繫結的收據中，所有失敗或未執行列都是目錄化 `format` 時才可修復。任何 `owner` 列、內容缺漏或不明、helper 拒絕或失敗、重跑失敗或不確定性，都會停止匯入且不得登錄。停止時依下方復原回報與 [import command contract](../../../plugins/gal-core/commands/import-plan/SKILL.template.md) 列出一個明確的下一步。

### 任務根據、解析與復原

對每個適用任務提供四項根據。第一項是以 `file:line` 支持的目前行為，以及經執行證明或明確標記為未證明的安全事實。第二項是變更會移除或保留哪些保證。第三項是指定的 executor、tester 輸入或 CI 工作能否產生各項 acceptance 結果。第四項是哪些 acceptance command 會在 base 上以唯讀方式執行、其記錄結果，以及相對於 base 的通過規則。Acceptance 與每個涵蓋該項目的測試計畫列都要指明證據產生者。若目前程式碼無法支持某項答案，應將問題交回 `/deep-planning` 決策，不可猜測。Acceptance 不得依賴後續任務才加入的行為。

所有正式 plan-task 使用處都採用同一種 task bullet 文法：可縮排的連字號項目，包含 `[ ]` 或 `[x]`、`T-` 與兩個 ASCII 數字。ID 可用成對的 `**` 包住。ID 或結尾 `**` 後只能接行尾或非 ASCII 單字字元。`T-NN — title`、`T-NN: title`、`T-NN title` 與 `**T-NN** title` 都有效，其中 `NN` 代表兩個數字。1 位或 3 位數字、大寫 checkbox `X`、不成對粗體，以及接續 ASCII 英文字母、數字或底線都無效。看似 task 但格式錯誤的 bullet 會被診斷，不會併入前一個 task 內容。勾選狀態與必要章節政策仍由各使用處分別處理。一般 synthetic task assembly 維持既有行為。

Rust 任務的 acceptance 依任務明列的 Files 清單檢查。使用 `cargo metadata --no-deps --format-version 1` 找出列出的 `.rs` 路徑所屬 Cargo package。只有同一任務的 `Acceptance` 欄位能授權 `cargo test` 命令。`Change`、`Criteria`、Verification Map 與其他任務都不授予命令權限。GAL 依文件順序讀取每個完整的反引號命令與每個只含命令的獨立行。可信任的 `rtk` 前綴只用於顯示，GAL 會直接啟動 Cargo。解析器在啟動任何命令之前先驗證整組命令，因此一個無效命令會使整組都被拒絕。它依來源順序保留完整 argv，只移除與先前 argv 完全相同的重複項。

宣告採用有限文法。必須恰好有一個範圍，即 `--workspace` 或 `--all`，或一個以上的 `-p NAME`、`--package NAME` 或 `--package=NAME`。workspace 範圍與 package 範圍不可混用。接受這些旗標：`--locked`、`--offline`、`--frozen`、`--no-fail-fast`、`--release`、`--all-features`、`--no-default-features`、`--all-targets`、`--lib`、`--bins`、`--tests`、`--examples`、`--benches` 與 `--doc`。這些旗標需要值：`--bin`、`--test`、`--example`、`--bench`、`--features`、`-F`、`--target`、`--profile` 與 `--exclude`，其中 `--exclude` 必須搭配 `--workspace`。允許一個位置參數的測試 filter。在 `--` 之後只允許 `--exact`、`--ignored`、`--include-ignored`、`--nocapture`、`--show-output`、`--skip NAME` 與 `--test-threads=1`。目標名稱由 ASCII 字母、數字、底線或連字號組成，且不得以連字號開頭。`--doc` 不可與其他目標選擇器合用。會被拒絕的形式包括 `--no-run` 之類的未知旗標、缺少值、缺少或混用範圍、引號、`&&` 之類的 shell 語法、未結束的反引號，以及其他 libtest 引數。拒絕訊息為 `unsupported argument <word>`、`select exactly one workspace or package scope` 或 `unsupported libtest argument <word>`。管道 TEST 入口會在前面加上 `invalid regression declaration:`。

涵蓋檢查需要一個選取每個列出 package 且未排除它的命令，以及一個擁有每個列出 source 檔案的已選 target。列出的 `#[cfg(test)]` source 還需要已選的單元測試 target，例如預設 target、`--all-targets`、`--lib` 或 `--bins`。`--doc` 執行絕不涵蓋單元測試。測試 filter 不會縮小這項擁有權檢查，因此該檢查只顯示命令能觸及 source，並不證明 filter 選到正確的案例。未知 wrapper、alias 與 shell 展開不構成範圍證明。檢查可讀取 metadata 和檔案，但絕不執行 acceptance command。沒有 Rust source path 的任務通過此範圍檢查。

只有新鮮且繫結的 gate 收據中，每個失敗或未執行項目都標記為附有目錄內修復的 `format`，才能修復。`format` 是指對相同內容做不改變意義的呈現調整後，現有 validator 便會通過。只要有任何 `owner` 項目，就拒絕修復整份收據。內容缺漏或不明、證據過期或未繫結、作業失敗、不確定性及未支援的缺陷都交由 owner 處理。呼叫 helper 前，必須確認 target 已追蹤、已提交、工作樹乾淨且沒有 staged entries。若不符合，先不要呼叫 helper，停止且不消耗一輪。請 owner 提交 target，重跑原 gate，並只使用新鮮且符合條件的收據。helper 也會拒絕期間遭變更的 target。候選修復必須保留 task 與 requirement 的意義和順序、核准、審查標記、測試列、檔案清單、證據、status、verdict 及未知內容。不一致時須在發布前拒絕候選內容。允許的文件修復後，重跑原 gate 並要求新鮮且驗證通過的收據。

一次 invocation 中，文件與 phase-payload 修復共用最多 2 個 round。文件 round 是一次 helper 呼叫，helper 結束後不論成功或失敗都消耗一輪。phase-payload round 只有在輸出 `FORMAT_REPAIR` 時才消耗。`--format-repair-context` 只能傳給 `gal pipeline <prompt>`，不可傳給 executor 引數或 `gal format-repair`。用完兩輪後省略此選項。一般 write-back 仍會執行，但停用 payload 修復。payload 由已驗證且不可變的 receipt snapshot 在記憶體內推導，只移除最多一個開頭 UTF-8 BOM，或在唯一一組既有且連續的 `Command:` / `Result:` 之後加入 `Evidence:`，然後於既有 lease 下執行一般 validator 和放置程序。保留原始 bytes 並記錄兩份 hash。多組候選、孤立 marker 或多個 evidence marker 會在消耗 round 前拒絕修復。payload 修復不建立 commit。不可開始第三輪。

新 linked worktree entry 在執行檔 binding 或 attempt 開始前，必須確認 prompt 存在於 linked `HEAD` 或擷取的 primary tip，且擷取的 primary tip 是 linked `HEAD` 的祖先。若 primary tip 尚非祖先，而且兩個 worktree 都乾淨，使用一般 `git merge` 合併擷取的 commit，然後重新檢查。若 prompt 不存在於兩個 commit、primary checkout 沒有 branch、tip 已移動、歷史沒有共同祖先、prompt path 位於 worktree 外或不安全，或 custody 仍有效，保持原狀並停止。不可使用 squash、rebase、`--ff-only` 或 `--no-ff`。發生衝突時，記錄路徑，只 abort 這次 merge 並確認復原。無法確認時需回報殘留路徑。merge 成功後必須取得新的執行檔 binding 與 gate 證據。此復原由 [`format_repair::recover_primary_tip`](../../../crates/cli/src/commands/format_repair.rs) 實作。`--terminal-reverify` 是唯讀流程，不會合併新推進的 primary tip。

復原停止時，請回報失敗的 check、receipt 路徑、收據列摘要或 `gal format-repair: <reason>` 的精確輸出、已確認事項，以及一個明確的下一步。保留失敗收據與 executor 輸出，並回報殘留路徑。不可宣稱舊收據通過、復原 executor 輸出、刪除無關檔案或撤銷成功的修復 commit。各停止類型的明確下一步由[有限格式復原契約](../../../plugins/gal-core/conventions/token-budget.md#stop-and-next-action)規定。

本節是操作者流程摘要。task grounding 的詳細契約以 [task-quality](../../../plugins/gal-core/conventions/task-quality.md) 為準。共通 task bullet 文法由 [`task_spec`](../../../crates/pipeline/src/task_spec.rs) 強制執行，本摘要列出接受與拒絕的形式。文件與 payload 修復以有限格式復原契約為準。linked worktree 復原由 [`format_repair::recover_primary_tip`](../../../crates/cli/src/commands/format_repair.rs) 實作。[self-bootstrap](../../../plugins/gal-core/conventions/self-bootstrap.md) 涵蓋執行檔繫結與收據驗證，不涵蓋 linked worktree 復原。

### 任務檔案集合與 criterion freeze

任務的檔案集合與 criterion freeze 只來自任務的 **Files** 欄位。`parse_plan_task_files`（位於 [`task_spec`](../../../crates/pipeline/src/task_spec.rs)）會讀取所選任務的該欄位。內文中的路徑、任務標題、**Change**、**Acceptance**、fenced code，或 `reference/file.rs:22` 這類行號參照，都會被排除。重複路徑會不分大小寫移除，並保留首次出現的順序。

接受的 Files 形式如下：

- 任務項目下的 `**Files**:` 巢狀項目，其下每一列以反引號路徑開頭，例如 ``- `src/main.rs` ``。
- 單一 `**Files**:` 行，內含以逗號分隔的反引號路徑，例如 `` `one.rs`, `two.rs` ``。
- 反引號路徑內的大括號替代寫法，例如 `src/{one,two}.rs`。
- 具已知副檔名的反引號根目錄檔名，例如 `README.md`。
- 路徑後接冒號、全形冒號 `：` 或破折號 `—`。分隔符號之後的文字為說明，不會被解析。

拒絕的 Files 形式如下：

- 缺少 `**Files**` 欄位，或欄位內沒有路徑宣告。
- 重複的 `**Files**` 欄位，或同一任務的重複任務項目。
- `**Files**` 行在結尾粗體標記後沒有緊接冒號。
- 宣告不以反引號路徑開頭、反引號未結束，或路徑沒有目錄分隔符號且沒有已知副檔名，例如 `not-a-path`。
- 路徑後接頓號 `、`、全形括號 `（`，或其他不屬於接受分隔符號的文字。
- 路徑只出現在 fenced code block 內。
- 任務區塊內以 `T-NN` 開頭的巢狀項目，或其他格式錯誤的任務項目。

Files 欄位缺漏或格式錯誤時，criterion freeze 失敗。特定形式的拒絕會指出任務、從 1 開始計算的計畫行號與形式。這些形式為 `ideographic comma list`、`fullwidth parenthetical note`、`unsupported declaration form`、`nested bullet beginning with T-NN` 與 `malformed task bullet`。缺漏、重複與其他一般性拒絕只指出任務。

對提示檔或來源計畫，下列使用者透過同一個解析器讀取同一組檔案。任何一個都不會改用計畫其他位置提到的路徑。

| 使用者 | 這組檔案的用途 | Files 欄位缺漏或格式錯誤時 |
| --- | --- | --- |
| `gal prompt-check` | `--assemble-dry-run` 組裝每個任務的規格。提示檔或來源計畫有 `Criteria` 欄時，`criterion-source-parity` 比對 criterion 對應任務的 Files 集合。 | 讀取這組檔案的檢查失敗。兩個條件都不成立時，`gal prompt-check` 不讀取該欄位。 |
| `gal boundary-check` | 任務允許清單。`--boundary-kind state-recording` 使用固定允許清單，不讀取該欄位。 | `NotRun`，關卡因此受阻 |
| `gal refining-check` | `declared-vs-touched` 與 `acceptance-scope` | `declared-vs-touched` 失敗。任務尚未勾選時，`acceptance-scope` 也失敗。 |
| `gal pipeline-preflight` 的 criterion freeze | 提示檔有 `Criteria` 欄時，criterion 對應任務的 manifest 檔案集合 | 拒絕凍結。`criterion-source-parity` 那一列已回報該 Files 錯誤時，不再新增 `criterion-membership-freeze` 列。 |
| 文件路由 | 宣告的文件路徑 | 不走文件路由，改用程式路由。 |
| 工作代理程式派送與 fix authority | 任務規格與受影響檔案允許清單 | 任務規格組裝失敗。 |
| 管道驅動程式 | criterion 成品路徑與 task-quality 檢查點收據 | 拒絕該成品路徑集合或收據。 |
| 最終提交漂移檢查 | Task Final Commit 之後必須保持不變的路徑。在 TEST 或 AUDIT 派送且 HEAD 與該提交不同時讀取。 | 檢查回報漂移。HEAD 等於該提交時，不讀取該欄位。 |
| `gal pipeline-converge-check` | 重新計算的任務規格摘要值，只適用於 v2 嘗試紀錄 | 摘要值比對不符。v1 紀錄略過這項比對。 |
| 實作復原 | 復原允許清單，以及 v2 嘗試紀錄的重新計算規格摘要值 | 拒絕復原。 |
| criterion 報告擷取 | criterion 結果的成品集合 | 拒絕登錄。需要這組檔案的既有結果不計為通過（`Unverified`）。 |

文件路由比解析器更嚴格。它另外要求 Files 欄位沒有說明文字、重複路徑或大括號，而且每個路徑都位於 `config.paths` 之內。否則改用程式路由。

受防護進入點的觀察紀錄屬於遙測資料，不拒絕任何事。欄位無法解析時，紀錄中的 `allowed_files` 是空陣列，原因寫在 `allowed_files_error`。

raw spec 不是計畫。它在 `gal boundary-check` 與一般任務組裝中保留通用的路徑擷取方式。

### 管道：啟動、停止、繼續

執行 `/gal pipeline` 即可啟動工作流程。若只有單一使用中的計畫，GAL 會自動解析出對應的執行提示檔。若有多份計畫，必須明確指定提示檔路徑（`.dev/plans/<slug>.prompt.md`）。

對於舊版或手動協調器程序，請在修改實作前執行 `gal pipeline-preflight <execution-prompt-path>`，並要求 `.dev/pipeline/<plan-scope-key>/preflight.receipt.md` 的 `overall: pass`。收據缺漏、失敗或未執行時，入口會停止。`--host-session <session-ref>` 會在 preflight 時綁定指定的協調器 session。preflight 只檢查你指定的 session，不會自行選擇 session。它會確認 session 紀錄存在、工作目錄相符，且對應結果唯一。`--host-session` 不可與 `--terminal-reverify` 併用。`--dispatch <routed|host-subagent>` 與 `--host <claude|codex>` 可固定派送模式，`host-subagent` 需要 `--host`。獨立收據只代表此手動程序的入口證據，不授權進入受防護的 `codex_stop_v1` 區段。在這次 preflight 之前，協調器會執行選用的 `## Preconditions` 表中每一個 `Check command`。若任何結果與 `Expected result` 不符，管道會在第一個任務之前停止，並列出未滿足的列。

對於 Rust 儲存庫，請在選用的 `## Preconditions` 表格新增一列，其 `Check command` 為 `cargo fmt --all -- --check`，並填入預期結果。若此檢查失敗，請先提交一個只含格式化變更的 commit，讓第一個任務開始前的基準保持乾淨。基準不乾淨時，格式化溢出會變成邊界失敗，管道接著必須為它多執行一次修復派工。

在有範圍限制的 Rust 任務中，只對變更過的 `.rs` 檔案執行 `rustfmt --edition <crate edition> --config skip_children=true <changed .rs files>`，並使用所屬 crate 的 edition。`skip_children` 會阻止 rustfmt 沿著 `mod` 宣告處理其他檔案。對整個 workspace 的檢查必須維持唯讀。若失敗只涉及未變更的檔案，應回報為基準問題。

對於 `codex_stop_v1`，受防護的驅動器會先檢查投影日誌。若日誌記錄尚未完成的作業，驅動器會先復原該作業。接著，它會確認執行中的執行檔與已安裝執行檔符合釘住的執行檔雜湊。若證明缺漏或不相符，驅動器會記錄 `self-bootstrap` 檢查點並返回。請自舉根目錄簽出，並透過檢查點授權的動作繼續。證明相符時，驅動器會在行程內叫用 `pipeline_preflight::cmd_pipeline_preflight`，並要求與該區段繫結的新鮮收據。繫結收據若缺漏、過期、失敗、格式錯誤或無法寫入，區段會在啟動供應商或修改權威資料前停止。

GAL 預設使用 `legacy_interactive` 延續設定檔。此設定檔保留 Claude Code 與 OpenCode 目前由主機掌握的延續行為、叫用語法、行程結束行為、投影配置，以及 v1 證據、收據、標記與修改順序語意。一般 `gal pipeline <prompt>` 叫用仍使用此設定檔。執行器名稱、環境、過期標記，以及缺少其他主機標記，都不會選取設定檔。

受信任的 Codex hook 交握程序必須先提出授權，而且該授權必須有效並只能使用一次。符合這項條件後，系統才能使用 `codex_stop_v1` 設定檔。設定檔名稱描述延續合約，不描述執行器。關於 hook 信任、就緒檢查與自舉復原，請參閱 [Codex 管道執行設定](./setup.zh-Hant.md#codex-管道執行設定)。

請使用 `gal pipeline <prompt> --require-codex-stop-v1 --status` 讀取受界限的協調器狀態。狀態讀取為唯讀，不會變更協調器、游標或嘗試檔案。受防護的延續程序接受檢查點收據提交或繼續動作。手動復原動作必須同時指定任務與階段。當前關卡會提供允許的具型別動作及其修訂繫結。型別動作的種類如下：

- `start_task`、`resume_task`、`retry_task`：續行任務的階段。三者都必須同時指定任務 ID 與階段。
- `resume_host_subagent`：使用檢查點發布後由驅動程式輸出的繫結，續行宿主子代理程式嘗試。
- `await_orchestrator`：為指定的 `checkpoint_id` 提交檢查點收據。之後協調器執行回傳的續行動作。
- `complete` 與 `blocked`：只讀取有界狀態。

在 `codex_stop_v1` 中，每次 `gal pipeline` 叫用都執行一個會阻塞的機械區段。`.dev/pipeline/<plan-scope>/` 下的持久協調器會記錄提示繫結、目前任務與階段、嘗試、重試狀態、已驗證證據、待處理投影交易、檢查點、啟用摘要與下一個動作。區段遇到下列任一狀態就會返回：ORCHESTRATOR 檢查點、最終結果、需要人類權限的阻擋項目，或不可復原的證據失敗。它不會在行程內等待語意判斷。

ORCHESTRATOR 保留任務品質審查、範圍擴張判斷、收斂判斷與目標回推驗證。任務開始前，任務品質檢查點必須通過。驗證後的進度投影前，邊界與收斂檢查必須通過。最後一個任務收斂後，ORCHESTRATOR 完成 `goal_backward` 檢查點。對於 ORCHESTRATOR 檢查點（驅動程式以 `await_orchestrator` 動作回報），請提交繫結該檢查點、協調器修訂、提示或規格雜湊及提交的收據。接著執行目前關卡返回的單一具型別繼續動作。後續叫用會重新開啟持久協調器。

在受防護模式下，測試或稽核回合的語意失敗會寫入重試交接，並透過實作修正模式重試。`--submit-checkpoint-receipt` 會消費 `task_quality` 與 `boundary_widening` 檢查點。`pipeline-handback-check` 會消費 `goal_backward` 檢查點。

派送前拒絕消耗一次重試次數。格式失敗與執行器失敗留在原角色內，不消耗重試次數。格式失敗最多重發兩次，之後停在 `format-repair:<phase>`。格式修復的輪數預算用盡時，該階段停在 `format-repair-exhausted:<phase>`。測試或 fix 派送的執行器失敗最多重新派送兩次，之後停在 `executor-failure:<phase>`。測試回合中無法解析的路由立即停在 `executor-failure:test`。

在 `legacy_interactive` 的無介面執行器派送中，符合條件的提交前任務邊界失敗會啟動修復輪，每次任務嘗試最多一輪。適用條件包括實作派送以 `completed` 結束、已記錄乾淨的基準、沒有 OPEN 的 `IMPLEMENT` 重試交接，而且不適用 Boundary Widening Protocol 例外。執行器會透過實作修正模式，把列出的允許清單外路徑還原為 `HEAD`，刪除列出的未追蹤路徑。只有在任務需要時才保留列出的路徑，並在收據說明原因。允許清單內的檔案必須保持不變。反向檢查 `boundary-repair-touched-scope` 會拒絕修改這些檔案的修復輪，記錄事件、保留輸出並以錯誤結束。邊界重查通過時，管道會將交接標記為已解決，並繼續任務。其餘結果依 `gal-pipeline` 契約的交還規則處理。

讀取協調器狀態或復原動作時，請依下列受防護區段流程處理：

```text
管道入口
  -> 復原待處理的投影日誌
       -> 第三種雜湊衝突：保留目標並停止
  -> 檢查釘住的執行檔證明
       -> 缺漏或不相符：記錄 self-bootstrap 檢查點並返回
            -> 自舉根目錄簽出，透過授權動作繼續
  -> 新鮮且繫結的入口檢查通過
       -> 失敗或缺漏：在啟動供應商或修改權威資料前停止
  -> 任務品質檢查點
       -> 拒絕：在任務工作前停止
  -> 派送並驗證嘗試證據
       -> 不完整或衝突：具型別證據失敗
  -> 必要時進入 ORCHESTRATOR 檢查點
       -> 提交繫結收據並執行具型別繼續動作
  -> 一次具型別轉移
       -> 重試／下一個任務／任務完成
       -> 需要人類處理或終端失敗
  -> 最後任務之後進入 goal_backward 檢查點
       -> goal-verified 或終端驗證失敗
```

在日誌復原步驟中，只有目標仍符合記錄的舊雜湊時，GAL 才會套用暫存替換。目標符合新雜湊時，GAL 會記錄替換已套用。第三種雜湊會停止復原並保留目標。只有日誌記錄投影已提交後，協調器才會前進。新鮮入口檢查收據若缺漏、過期、失敗、格式錯誤或無法寫入，會在啟動供應商或修改權威資料前停止。使用中的擁有者以唯讀方式附加。若孤兒狀態的識別相符，GAL 會從已驗證的持久狀態繼續。未知或衝突的擁有者會以具型別衝突停止。

管道會依序執行任務品質審查、實作與任務提交、獨立驗證測試、稽核、三表面收斂與回交檢查。每個任務收斂後，回交檢查器會返回下一個動作。所有任務收斂後，ORCHESTRATOR 會在行程內執行目標回推驗證。取得新的已驗證 `goal-verified` 收據後，管道會把 `/gal finalize` 當作最後一個節點執行。因此一次正常的叫用，會以計畫落地或一個明確的停止點作結。只有具型別的人類必要決策、尚未完成的 Owner Acceptance 列，或其他繫結停止規則需要操作者介入。管道啟動本身不是接受的證據。唯讀的 terminal-reverify 不會接續進入 finalize。

若判定為 `continue`，回交動作為 `/gal pipeline <prompt> from T-NN [stop-at T-MM]`。`stop-at` 目標在待處理期間仍保留於動作中。檢查器只接受此封閉工作流程語法及指定的復原動作。終端判定使用 `continue_action: none`。`gal.exe pipeline <prompt> from T-NN` 不是有效的 CLI 叫用方式。

重試回合需要更新授權及具體程式碼修改。測試或稽核發生語意失敗後，管道會記錄未解決的重試交接筆記，並以 `--fix` 重新派送實作工作者。若後續嘗試重複相同的目標、交接筆記、檔案允許清單與合約，重試會在執行前被拒絕。若執行器正常結束卻未修改允許清單內的檔案，該回合會以 `fix-round-no-change` 失敗，因為只更新提示紀錄或收據不算實質變更。

管道會在未解決的阻擋項目需要人類決策、任務達到三次失敗的重試上限、儲存庫分支分歧、範圍邊界受質疑或目標差距檢查失敗時停止。在受防護模式中，這些結果會以具型別回交或終端狀態返回。只有收據通過後，目標驗證才會返回 `goal-verified`。`human-required`、`retry-ceiling`、`stop-at`、`design-defect`、`format-repair`、`gal-defect` 與終端驗證失敗會停止管道，且不攜帶可執行的繼續動作。`format-repair` 決策不授權主動送出最終回應。每個 `human-required` 停止都會寫入一個回交區塊，除了 `Next human step` 之外，還包含 `What to check`、`Expected result` 與 `Pass/fail rule`，讓擁有者只看該區塊就能判定通過或失敗。自動駕駛管道不受互動式工作時段 Hard Stop 限制。執行時限會產生中斷筆記與僅供復原的繼續標記，不會產生未獲證明的核准或授權最終回應。

舊版中斷發生時，請解決根本原因並重新執行相同的 `/gal pipeline` 指令。受防護程序中斷時，請使用已授權的具型別動作。該動作會重新開啟同一份提示與同一個協調器。只有啟用摘要與嘗試識別相符時，GAL 才會繼續。未知擁有者或衝突識別需要人類處理，且絕不授權自動接管、終止行程或重新派送。若重播偵測拒絕先前嘗試，請以不同的補救細節更新交接筆記。已完成的任務會保留，後續執行會自動略過。

#### 管道終止封存

管道 run 只在三種情況下真正結束：`goal-verified`、`design-defect`，或擁有者放棄一個可繼續的停止。每個結束的 run 在主要 checkout 有一個 ZIP 檔，路徑是 `.dev/reports/evidences/<UTC end time>__<plan>__<run-or-entry-ID>.zip`。從 linked worktree 或主要 checkout 執行，檔名規則都相同。用結束時間、計畫名稱與 ID 找到某次 run 的紀錄。

`human-required`、`retry-ceiling`、`stop-at`、`gal-defect` 與 `format-repair` 是可繼續的停止。這些情況保留 run 紀錄，不建立 ZIP。

`gal pipeline-handback-check` 寫完 `goal-verified` 或 `design-defect` 決策的收據後進行封存。它儲存終止紀錄、發布並驗證 ZIP、移除 `.dev/pipeline/` 下本次 run 的紀錄，並印出 `evidence_zip`。受保護的 driver 到達任一種結束時，只有在相同決策的 handback 收據已經寫好時才儲存終止紀錄。否則它印出 `terminal_record: deferred to pipeline-handback-check` 與 run ID，由 handback check 儲存紀錄。driver 結束後請執行 handback check。封存失敗不會改變決策或其結束碼。

清理只移除已驗證 ZIP 所列、且內容沒有改變的檔案。計畫、prompt、`.dev/pipeline/` 以外的輸出、鎖節點，以及較新的 run 可能重用的路徑都保留。每個保留的紀錄以 `cleanup_incomplete` 回報。之後重試時，依同一個 ZIP 完成剩下的檔案，檔名與結束時間不變。

清理完成後，再執行一次相同的 handback check。`goal-verified` 會把封存的收據重新寫到收據路徑。`design-defect` 只印出封存的收據，這份輸出不授權任何動作。

依要求封存時使用下列指令。每次失敗都會印出 ID 與重試指令。

| 情況 | 指令 |
| --- | --- |
| 已有終止紀錄的 run，在中斷之後 | `gal finalize-check <prompt> --archive --boundary pipeline-terminal --run <run-id>` |
| 擁有者放棄一個可繼續的停止 | `gal finalize-check <prompt> --archive --boundary pipeline-terminal --run <run-id> --abandon` |
| 從未綁定 run、遭拒絕的 preflight 鏈 | `gal finalize-check <prompt> --archive --boundary pipeline-terminal --entry-operation <root-op-id>` |

封存不會自行推斷終止紀錄。不認得這個邊界的舊版 `gal`，會把未知的 `pipeline-terminal` 封閉標記視為關閉整個 worktree，因此以拒絕收場。

#### 中斷作業的受控復原

受防護的執行可明確復原兩種中斷的作業。一種是在 TEST 之前執行的 Cargo 回歸，另一種是 IMPLEMENT 的 `--fix` 回合。一般重新送出相同命令仍會停止。復原使用一組必須同時出現的選項：`--recover-attempt <attempt-id>` 與 `--recovery-evidence <path>`。每個選項都需要非空值，且只能出現一次。這組選項只適用於回歸的 `--phase test`，或修復回合的 `--phase implement --fix`。GAL 會拒絕單獨出現的選項、其他階段、`--close`、`--abandon`、路由覆寫 `--executor`、`--model` 與 `--effort`，以及與其他動作混用。這組選項也需要該計畫有 `codex_stop_v1` 協調器。`legacy_interactive` 執行沒有協調器，因此會在該處被拒絕。

證據檔是請求，絕不是證明。它的路徑必須恰為 `.dev/pipeline/<plan-scope>/<task-id>/recovery/<attempt-id>.json`。它是封閉的 `investigation_v1` JSON 物件，包含 `schema_version` 為 1、`record_kind`、`predecessor_attempt_id`、`expected_revision`、`operation_key`、`binding_digest`、非空的 `reason`，以及非空的 `refs` 清單。每個 ref 都有 `kind`，值為 `claim`、`started`、`result`、`terminal`、`stdout` 或 `stderr`，並有 repo 相對的 `path` 與該檔案的 `sha256`。路徑必須等於由 runtime 推導出的位置 `.dev/pipeline/<plan-scope>/<task-id>/operations/<operation-key>/<attempt-id>/<file>`。未知欄位會被拒絕。檔案不含結果、清理或供應商事實。其 `reason` 文字不授予環境豁免，也不授予自動重試。

GAL 不採信檔案中的主張。它在整個計畫的作業 custody 之下，自行讀取原始紀錄，並檢查每個雜湊、繫結、擁有者、驅動器信封與原始譜系。只有下列條件全部成立時，復原才符合資格：

- 原始作業從未啟動，或原始 runtime 在拒絕啟動證據並確認其 Windows job 或 Unix process group 已清空後，終止了一次回歸。只有回歸可使用第二種情況。修復回合需要在供應商呼叫之前記錄的 `not_started` 結果。
- 繫結與前一次嘗試完全相符，包括標準 worktree 與 prompt、run、任務、階段、完整 commit、完整 argv 或 fix 權威雜湊、基準、prompt 雜湊與執行繫結。
- 協調器仍在請求所指的修訂，驅動器信封仍為開啟，且沒有存活的擁有者持有該 claim。
- 原始譜系沒有後繼嘗試，也沒有重試上限、手動停止、設計停止、未消費的檢查點或待處理的 host custody。

下列情況維持停止。GAL 不變更也不刪除任何內容，也不為它們啟動供應商或 TESTER：

- 已完成但結束碼非零或沒有結束碼的 Cargo 執行。它仍然是失敗。
- 存活的擁有者、等待錯誤、父行程死亡、單純的死亡觀察、清理不明，或不足的舊版紀錄。
- 已啟動的 fix，包括任何越過供應商邊界或 host OPEN 的 fix。host close 不需要 `--fix`，也不會再次消耗指紋或譜系。
- 正常結束並已關閉信封的執行，或原始 claim 之後已變更的 prompt。
- 缺漏、損毀或繫結錯誤的紀錄。拒絕訊息會指出缺少的事實，例如 `recovery result.json unavailable` 或 `recovery terminal outcome is not trusted`。

所有條件成立時，GAL 會在 `.dev/pipeline/<plan-scope>/<task-id>/operations/<operation-key>/lineages/<original-lineage-id>/successor.json` 以 `create_new` 為原始譜系建立恰好一個後繼嘗試。它只退役相符的驅動器信封，為相同任務與階段設定繼續，並將協調器修訂加一。接著它執行該作業一次，並輸出 `recovery successor created`。重試次數、停止原因、最後驗證的證據、檢查點與前一次嘗試的檔案都保持原本的位元組。同一譜系的第二次請求，無論透過原始或後繼嘗試 ID，都會以 `recovery successor already exists` 失敗。任何拒絕都不會改變協調器位元組，也不啟動任何東西。

下表的五項作業涵蓋五個缺口。不支援的組合維持既有的拒絕。

| 作業 | 入口 | 支援 |
| --- | --- | --- |
| TEST 之前依序完成回歸 | `gal pipeline <prompt> --task T-NN --phase test` | `legacy_interactive` 與 `codex_stop_v1`，routed 與 host-subagent。入口的測試結果來自 `gal test-run --mode task`。每個案例單元與命令單元的上限是包含設定與清理在內的 300 秒。見下方的測試引擎。 |
| 從未啟動之 fix 的後繼嘗試 | `--phase implement --fix` 搭配該組選項 | 僅限 `codex_stop_v1`。routed 與 host-subagent 遵循相同規則，host OPEN 永遠不能證明未啟動。fix 不依賴 acceptance 模式。 |
| 中斷回歸的復原 | `--phase test` 搭配該組選項 | 僅限 `codex_stop_v1` 與舊版 acceptance。versioned acceptance 會在任何 custody、後繼嘗試或協調器寫入之前，以 `scope-gap: versioned recovery requires bounded successor binding` 失敗。 |
| 已宣告任務與範圍的 handback | `gal pipeline-handback-check <prompt>` | 所有設定檔與派送模式。請見下方的必要證據規則。 |
| Verification Map 解析 | `gal prompt-check`、`gal refining-check` | 所有設定檔與派送模式。請見「驗證與審查契約」中的 Map 規則。 |

下列兩個範例從空白 fixture 開始。負向範例不需要任何設定。被測命令不寫入任何內容，也不啟動任何東西。

```text
mkdir fixture && cd fixture
mkdir -p .dev/plans
printf '# Plan\n' > .dev/plans/example.prompt.md
gal pipeline .dev/plans/example.prompt.md --task <task-id> --phase test --recover-attempt fixture
```

命令以非零結束，stderr 包含 `--recover-attempt and --recovery-evidence must be paired`。只給 `--recovery-evidence fixture` 會得到相同的拒絕。`.dev/pipeline/example/<task-id>/` 之下不會出現 `test.log`。

正向範例需要一個前次嘗試，其 runtime 紀錄顯示該 fix 從未到達供應商。公開測試 `guarded_fix_recovery_consumes_one_successor_only_for_a_never_started_fix` 在暫存 Git 儲存庫中建立這個 fixture。它先執行一次失敗的受防護 fix，再把該嘗試的 `result.json` 與 `terminal.json` 改寫為 `not_started` 結果，因為沒有公開入口能在供應商之前停止 fix。操作者絕不編輯紀錄。從 `.dev/pipeline/continuity/<task-id>/operations/` 讀出 `<attempt-id>` 與 `<operation-key>`，寫入請求檔：

```json
{"schema_version":1,"record_kind":"investigation_v1","predecessor_attempt_id":"<attempt-id>","expected_revision":<coordinator revision>,"operation_key":"<operation-key>","binding_digest":"<operation-key>","reason":"the fix did not reach the provider","refs":[{"kind":"claim","path":".dev/pipeline/continuity/<task-id>/operations/<operation-key>/<attempt-id>/claim.json","sha256":"<sha256 of claim.json>"},{"kind":"result","path":".dev/pipeline/continuity/<task-id>/operations/<operation-key>/<attempt-id>/result.json","sha256":"<sha256 of result.json>"},{"kind":"terminal","path":".dev/pipeline/continuity/<task-id>/operations/<operation-key>/<attempt-id>/terminal.json","sha256":"<sha256 of terminal.json>"}]}
```

將它存為 `.dev/pipeline/continuity/<task-id>/recovery/<attempt-id>.json`，然後執行這組選項：

```text
gal pipeline --require-codex-stop-v1 .dev/plans/continuity.prompt.md --phase implement --fix --recover-attempt <attempt-id> --recovery-evidence .dev/pipeline/continuity/<task-id>/recovery/<attempt-id>.json
```

命令以 0 結束並輸出 `recovery successor created`。會出現新的嘗試目錄與 `lineages/<attempt-id>/successor.json`，供應商啟動一次，前次嘗試的檔案保持原本的位元組。重複執行該命令會以非零結束，並顯示 `recovery successor already exists`。若是回歸，使用不含 `--fix` 的 `--phase test`。對已啟動的前次嘗試執行同一命令，會以 `recovery terminal outcome is not trusted` 被拒絕。

#### 必要的派送證據

Handback 只判斷已宣告的範圍。這些範圍是執行提示檔中已勾選與未勾選的 `T-NN` 任務、`finalize-review` 生命週期範圍，以及每個持有必要證據的範圍。計畫範圍下未宣告的目錄屬於輔助輸出，例如 `goal-verification` 或單純的 `test.log`。它不形成任務，也不能憑空產生任務。只有當它含有正式派送日誌、GAL 日誌標頭或 host 嘗試目錄時才會失敗，原因碼為 `unexpected-dispatch-scope`。已宣告任務的真實日誌仍走嚴格掃描器，因此格式錯誤的日誌仍會失敗。屬於連結或離開 worktree 的範圍路徑會以 `unreadable-log-directory` 失敗。

管道執行會在任何後端呼叫或 host OPEN 之前，發布必要的 v2 證據。紀錄存放在 Git common-directory 的證據儲存區。每個供應商嘗試都有 `source_version` 為 2 的 `attempt-expected` 紀錄與一筆 `route-disposition` 紀錄。兩者加入同一條鏈，每條鏈對應一組標準 worktree、prompt、run、範圍與階段。第一個序號為 1，每筆紀錄都連結前一筆。發布失敗、衝突、未知前驅或重播的發布都表示不啟動。close、abandon 與 reconcile 不新增義務。中斷的嘗試保留其義務，需要重新授權的新嘗試。

Handback 依序號選出每個範圍與階段最新的必要嘗試，並要求它有唯一相符的日誌與 disposition。最新日誌缺漏，或必要範圍缺漏，都會失敗，絕不退回較舊的成功紀錄。必要嘗試沒有相符日誌時，原因碼為 `required-attempt-missing`。必要證據無法讀取、格式錯誤、分岔、有缺口，或繫結與已接受證據的參照不符時，原因碼為 `evidence-chain-invalid`。有 pin 時，若最新嘗試只由舊版 v1 expected 紀錄宣告，原因碼為 `legacy-expected-only`，因為它不帶必要義務。真正的 no-routing 派送會記錄非模型的 text disposition，且不產生 expected 紀錄。文件檢查點會記錄一筆非必要的 disposition，並連結其已接受的證據。兩者都不能滿足或隱藏較早的必要義務，且各自需要自己的證明，不是模型日誌。單靠 disposition 不能證明成功。直接派送與 invoke 維持其 v1 證據。文件選擇、finalize 審查的版本繫結、Protected Paths 與終端重查維持原樣。

沒有 pin 的手動 finalize 使用固定的證據身分。它是 `plan-evidence-` 加上標準 Git common directory、worktree 與 prompt 路徑的 SHA-256 所組成的 run。HEAD、prompt 內容、嘗試與時間都不屬於它，因此身分在新 commit 之後仍然存在。這條路徑不建立 pin、受防護或 host 權限，也不建立 usage 作業。有 pin 的 run 會先在該固定命名空間發布不可變的 `pipeline-run-binding` 紀錄，再於 pin 的 run 之下發布其 expected 紀錄。讀取者只驗證繫結，絕不建立繫結。證據無法讀取或格式錯誤，或在已有繫結、協調器或 host custody 時缺少 pin，都會停止，不會退回手動身分。已有繫結鏈或必要證據時，`gal pipeline-preflight` 仍會拒絕切換 `run_id`，訊息為 `pin-switch-refused: <reason> (existing run <id>)`。同一個 `run_id` 內允許切換 host 或 dispatch mode，並會在固定的 plan 命名空間中，將被取代的 pin 發布為不可變的 `pipeline-pin-history` 紀錄，其紀錄 ID 以 `pinhist-` 開頭。紀錄包含 `run_id`、`host`、`dispatch_mode`、含起點的 `effective_from_unix` 和不含終點的 `effective_until_unix`。第一個時間區間從 0 開始。檢查器依每次嘗試的 `timestamp_start` 當時生效的 pin 判定該次嘗試。若 run 在本契約建立前已切換，owner 可使用帶有 `--record-prior-pin` 和 `--effective-until` 的 `gal pipeline-preflight` 執行一次性復原。此操作使用保留的 receipt，要求相同的 `run_id`，並儲存該 receipt 的 SHA-256。絕不編輯嘗試日誌來變更已記錄的 host。繫結不授予切換、重設或解鎖權限。

### 單次通用呼叫

單一角色中立任務請使用 `gal invoke --executor <id> [--model <id>] [--effort <value>]`。任務來源只能指定一種：`--task`、`--task-file`、`--stdin` 或 `-- <text>`。此呼叫只解析本次路由，不會修改 `config.json` 或後續呼叫的預設值。輸入必須是非空的有效 UTF-8，且不得超過 1 MiB。相對任務檔案路徑以呼叫端目前目錄為準，不受 `--workdir` 影響。

executor 的 stdout 是任務結果。stderr 承載診斷資訊與終端 JSON 摘要。每個輸出串流最多在磁碟儲存 16 MiB，並在記憶體保留最後 1 MiB。超過儲存上限後仍會持續 drain、計算丟棄的 byte 數，並標記截斷。exit code 為 0 且 stdout 為空時，仍是有效的空結果。父層等待逾時不代表 invocation 終止。狀態查詢或終止復原會保留相同 identity 與路由，GAL 不會自動啟動替代工作。

通用呼叫沒有角色、pipeline task identity、receipt 或規劃權限。受治理的 workflow 工作請使用 `/gal pipeline`，並遵循其 phase 合約、證據與 write-back 檢查。transport 與證據邊界請參閱[通用呼叫](architecture.zh-Hant.md#通用呼叫)。

### 管道：任務迴圈與角色

管道執行的是一個任務迴圈，依序為：任務檢查、游標寫入、實作、協調、實作提交、測試、稽核、收斂。其中 ORCHESTRATOR 負責任務檢查，以純 `git commit` 建立實作提交，並掌管游標更新、收斂判定與移交落地階段。

**任務檢查**：ORCHESTRATOR 讀取 `plugins/gal-core/conventions/task-quality.md`，逐條確認該任務完整回答了每一項適用的檢核項目。只要有任一項目缺漏，管道會在派送前立即中斷，直到任務產出者補齊內容且計畫通過檢查。

**實作**：CODER 僅接收三項輸入：任務本身、其實作合約與儲存庫。它僅更動允許清單內列出的檔案，並回傳執行器日誌。CODER 不建立提交。

**協調與提交**：ORCHESTRATOR 比對各角色的持久回傳，確認所有更動路徑皆符合任務允許清單，執行 `gal boundary-check` 後以純 `git commit` 建立 `Task Final Commit`。

**測試**：TESTER 針對 `Task Final Commit` 執行，涵蓋每一條適用的 `TP-NN` 行，並將結果記錄於 `## Test Results` 區段。TESTER 不建立提交。

**稽核**：AUDITOR 審查 `Task Base Commit..Task Final Commit` 區間，將具備實證的判定記錄於 `## Review Results` 區段。

**收斂**：ORCHESTRATOR 評估各角色的持久回傳與收據。發現不符時重新派送該角色。測試或稽核回報語意失敗時，以 `--fix` 重新派送實作角色，並將修復後的提交記錄為新的 `Task Final Commit`。

各個角色彼此獨立。任何被派送的角色皆不會收到其他角色的回傳、交接筆記、收據或 diff 差異。

### 快速修正路徑

快速修正路徑不需要計畫檔，也不經過落地流程，用來修復失敗的小型專案檢查。合約是 [`gal-quickfix`](../../../plugins/gal-core/commands/gal-quickfix/SKILL.template.md)，叫用方式為 `$gal-quickfix`。

當 `.dev/project.md` 中有一個以上的專案檢查指令失敗，且修復符合限制值時，請選擇這條路徑，而不是 `/planning`。限制值是 `quickfix` 鍵下的 `maxFiles`、`maxLines` 與 `maxAttempts`，說明見[設定](configuration.zh-Hant.md#快速修正路徑-quickfix)。修復不得修改相依套件檔案。若修復涉及 Protected Path，專案檢查通過後仍須由架構師審查。不得有進行中的 `/gal pipeline`。修復需要設計決策或超出限制值時，請使用 `/planning`。

這條路徑可在 Claude Code（`--host claude`）與 Codex（`--host codex`）上執行。步驟如下：

1. 以 `gal quickfix-check --receipt <path>` 重現失敗，確認至少一項專案檢查失敗。若沒有任何檢查失敗，回報後停止。
2. 以 `gal quickfix-run --open --host <claude|codex>` 開啟一次嘗試。
3. 依輸出的模型啟動一個宿主子代理程式 (host subagent) 執行修復。
4. 以 `gal quickfix-run --close <attempt> --session <host>:<id>` 關閉嘗試。關閉步驟會比較兩份工作樹快照來計算變更，並在實際工作樹上執行關卡，而不是在副本上執行。
5. 若關閉時回傳 `QUICKFIX: arch-review-required`，請在同一宿主上以 `ARCH_MODEL` 另行啟動一個架構師子代理程式，並在提示詞中附上 `<attempt>` 識別碼。請它用工具讀取 `ARCH_SPEC`，不得修改 `.dev/` 之外的檔案，並將審查結果和一行 `Verdict: APPROVE`、`Verdict: REVISE` 或 `Verdict: REJECT` 寫入 `.dev/pipeline/quickfix/<attempt>/arch-review.receipt.md`。接著使用架構師的工作階段參照執行 `gal quickfix-run --arch-review <attempt> --session <host>:<id>`。若關閉時已回傳 `completed`，則跳過這一步。
6. 向擁有者回報結果。若審查回傳 `arch-review-fail`，不得提交。請回報審查結果，由擁有者決定要還原變更或改走 `/planning`。
7. 嘗試狀態為 `completed` 且擁有者確認後，執行 `gal quickfix-run --commit <attempt>`。提交前會複查關閉收據，以及必要的架構師收據。
8. 擁有者再次確認後，執行 `gal quickfix-run --merge <attempt>`。

重現檢查依照與 finalize 相同的規則選擇測試，範圍是 `refs/gal/last-good` 到 HEAD 的差異，加上 HEAD 到工作目錄的未提交變更。`refs/gal/last-good` 不存在或不是 HEAD 的祖先時，檢查執行所有單元，收據說明原因。檢查在內部把測試指令交給測試引擎，每個測試單元限時 300 秒，並回報完整的問題清單。非測試指令照原樣執行。`cargo fmt --check` 與寫作檢查這類不編譯的指令各限時 300 秒，`cargo clippy` 這類編譯指令不受此限制。修復後的重新驗證只執行先前的失敗項目，以及修復差異影響的測試。

等待架構師審查期間，不能再次執行 `--open`。若缺少工作階段紀錄或審查結論，狀態仍為 `arch-review-required`，可在資料齊備後重試。審查也可能回傳 `arch-review-not-required`、`session-invalid`、`model-tier-mismatch`、`head-moved` 或 `snapshot-changed`。各狀態的處理方式請見命令合約。

快速修正提交會落在 `quickfix/<attempt>` 分支上。提交只包含嘗試期間變更的檔案，絕不包含 `.dev/` 底下的任何內容。不是由這次嘗試造成的工作樹變更會留在原處，提交與關閉的輸出會以 `OUTSIDE:` 行列出它們。合併方式是對原分支執行一般的 `git merge`。

### 落地：哪些內容併入主線，哪些被刪除

`/gal finalize` 負責編排已完成目標驗證計畫的結案程序。完整的 `gal finalize-check` 會檢查儲存庫層級指令、命名、轉接器穩定性、文件連結、狀態界限與乾淨工作樹，不會重新評估每個任務。此關卡不會變更程式碼或文件，只會寫出指定的驗證收據。full mode 的失敗列是硬性停止，不做格式修復。只有 finalize 寫入受管理內容之後，新鮮且繫結的 `hygiene-only` 收據中所有失敗或未執行列都是符合條件的目錄化 `format` 時，才可使用有限格式復原。文件與 payload 修復共用每次 invocation 最多 2 輪，每次修復後都必須重新執行 gate 並取得新鮮且驗證通過的收據。

**進入路徑**：

- 路徑 A：擁有者要求 `/gal finalize`，且回交收據帶有 `decision: goal-verified` 與 `voluntary_response_authorized: true`。finalize 停止後的每一次續行都走這條路徑。
- 路徑 B：正常的 `/gal pipeline` 完成。管道在同一次叫用中產生並驗證同一份收據，然後自行進入 finalize。不需要第二個指令，也不需要在合併或刪除前做例行確認。
- 單靠已儲存的收據、狀態行或先前的最終回應，不會啟動 finalize。兩條路徑都保留完整模式關卡、審查停止、衝突規則、執行器輸出保管、衛生關卡與不推送規則。

**Owner Acceptance**：人工接受與落地權限是兩件事。在任何實質的 finalize 工作之前，finalize 會先讀取 `## Owner Acceptance` 表，以及 `### Handoff Notes` 底下的 `#### Owner Acceptance Evidence` 表。

- 沒有表、沒有列，或每一列都已記錄為 `accepted` 或 `waived`：finalize 不經核可提示直接繼續。
- 有任何未完成的列：finalize 會逐字顯示這些列，寫入 `Interrupted Phase — finalize / ACCEPTANCE` 標記並停止。標記會列出這些列、檢查項目、預期結果、通過與否的判定規則，以及續行用的 `/gal finalize` 指令。
- 擁有者對所顯示的列明確表示確認，會記錄為 `accepted`。明確指名這些列的豁免，會記錄為 `waived`，並且不會被回報為實測通過。單純的 finalize 要求或續行指示，兩者都不算。
- 在合併之前，或在計畫已位於主線分支時於拆除與刪除之前，finalize 會重新檢查已接受的目標。已接受的準則或目標若有實質變更，受影響的列需要重新接受。無關的中繼資料或文件變更不會使接受失效。

**測試範圍與回合**：完整模式不執行任何宣告的全套件 `cargo test` 指令，非測試的權威指令照原樣執行。第 1 回合依分支差異、變更套件在 workspace 內的使用者，以及各任務的 Acceptance 指令選擇測試。任務層級的證據查詢在 HEAD tree 上通過時，重複使用該任務的 TEST 結果。選出的單元由測試引擎執行。單一單元失敗不會停止其他單元，同一回合內也不重跑。以相同證據身分通過過的單元只引用結果，不再啟動。每個測試單元限時 300 秒，超過限制的單元記為 `timeout` 失敗。`cargo fmt --check` 與寫作檢查這類不編譯的非測試指令也受相同限制。建置失敗、沒有具名案例的失敗或無法取得的選擇結果，記為摘要以 `BLOCKER` 開頭的 `fail` 或 `not-run` 列。一次執行同時回報所有失敗，附上單元、引擎問題類型與輸出路徑，之後列出收據路徑與下一步。一次執行有多個失敗時，由單一 `finalize-failure-list` 列收錄全部失敗。修復者取得完整清單，在第 2 回合之前一次修完所有列出的失敗。

每個回合都記錄在回合帳本，一份計畫，或同一個分支的所有成員合計，最多三個回合。帳本、各回合的選擇與停止條件說明於[從落地關卡失敗中復原](#從落地關卡失敗中復原)。全套件絕不作為失敗後的重試手段。

finalize 差異變更 `Cargo.lock`、`rust-toolchain`、`rust-toolchain.toml`、根目錄 `Cargo.toml`、`.cargo/config` 或 `.cargo/config.toml`，或擁有者為該次執行設定 `GAL_FINALIZE_FULL_SUITE=1` 時，第 1 回合執行全套件。根目錄 `Cargo.lock` 若只變更工作區成員的版本，不會觸發。其他 `Cargo.lock` 差異、子目錄中的 `Cargo.lock`、只存在於其中一側的根目錄 `Cargo.lock`，以及無法讀取或剖析的 `Cargo.lock`，仍會觸發。子目錄中的 `Cargo.toml` 不會觸發。該次執行使用同一個測試引擎，單一單元失敗不會停止其他單元。第 2 與第 3 回合絕不因觸發條件改跑全套件。

**獨立審查**：由上而下的審查會交給由 `AUDITOR` 路由選定的全新執行器執行。路由與失敗規則請見 [Finalize Review Route](../../configuration.md#finalize-review-route)。

完整模式的 `finalize-check` 與 `finalize-review` 共用命令選擇規則。只有工作樹乾淨、可信設定未變、完整差異與兩側歷程均只涉及文件，且每個任務都有有效的繫結證據時，才執行文件檢查。其他變更或無法證明的情況會執行原有專案命令。選擇結果記錄宣告的整合分支、固定的共同基準、完整 HEAD、其 tree、計畫契約摘要及依序執行的命令，不記錄整合分支的最新提交。計畫以 `## Status` 中的 `Integration Branch: <name>` 行宣告該分支，沒有這一行時使用 `main`。關卡通過後，finalize 把整合分支合併進功能分支，並執行 `gal finalize-check <prompt> --integration-merge <gate-head>`。沒有新內容進入時，該步驟沿用關卡結果。否則執行合併差異影響的檢查，以及整合分支端的歷程檢查。該步驟的測試計入關卡的[測試回合](#從落地關卡失敗中復原)。合併步驟會在收據中記錄 `landing_tip:` 與 `merged_head:`，也就是它所測試的整合分支最新提交與功能分支 HEAD。只要已知被測試的這一對值，收據就會寫入這兩行，失敗的收據也一樣，所以這兩行不能證明通過。通過與否取決於收據的第一個 `overall:` 行。合併進整合分支之前，以與合併步驟相同的 `--scope` 執行 `gal finalize-check <prompt> --landing-ready`。此檢查是唯讀的，不寫入收據或帳本，也不執行任何測試。只有第一個 `overall:` 行恰為 `overall: pass`、整合分支最新提交仍是 `landing_tip:`，且功能分支 HEAD 仍是 `merged_head:` 時，檢查才通過。否則回報 `BLOCKER finalize-landing-stale`。`merged_head` 是 HEAD 的祖先，且 `merged_head` 之後 HEAD 沒有整合分支所缺的非合併提交時，把整合分支再合併進功能分支，然後以 `merged_head` 作為關卡 HEAD 重新執行合併步驟。其他情況重新執行完整關卡。接著 finalize 在整合分支的 checkout 中以 `git merge <merged_head>` 合併，所以整合分支只收到已測試的結果。合併後，finalize 確認新的整合分支最新提交包含 `merged_head`，且其 tree 與 `merged_head` 的 tree 相同。快轉 (fast-forward) 之後，最新提交就是 `merged_head` 本身。確認失敗時，finalize 停止，且不重設整合分支。有多個成員時，此檢查只執行一次，使用第一個成員的 prompt。所選命令由關卡執行。審查者不執行任何命令，改為讀取關卡的受限原始證據檢視 (restricted raw evidence view)。若回傳 `reason=no-routing`，`FINALIZE_REVIEW_INPUT` 會輸出帶固定範圍的審查規格，供本機審查使用。

完整模式的關卡把該檢視寫到 `.dev/pipeline/<plan-slug>/finalize-review/evidence-view.md`。檢視包含帶有 HEAD、tree 與共同基準的選擇繫結、非測試命令、依帳本回合列出的引擎階段與測試單元，以及固定範圍的差異。檢視不含任何判定。引擎階段列出每次執行記錄的建置、`cargo metadata`、sysroot 與 `--ignored` 案例列舉行程輸出。重複使用建置的執行不記錄自己的建置輸出。在較早回合通過且未再執行的單元，附上該回合與其 HEAD。引用的單元列出原受測提交、原建置 ID 與輸出雜湊。

- 差異預算是 2,097,152 B。差異只排除 `.dev/state.md` 與 `.dev/plans/` 底下的 `.md` 檔。檢視逐一列出每個排除路徑、位元組數與原因，繫結以 `excluded_workflow_state` 記錄這些資料。排除後的差異超過預算時，檢視不放入差異，改列每個路徑的位元組數。審查者此時用 Git 讀取固定範圍的差異，關卡不因此停止。
- 原始輸出預算是 4,194,304 B。以 exit 0 結束的建置或 metadata 行程、通過的命令與通過的案例單元只顯示名稱、結果、位元組數與已驗證的摘要，不計入預算。引用的單元保留輸出。失敗的建置行程、metadata 行程、命令與單元保留完整輸出。每個回合的列舉與 sysroot 行程保留完整輸出。最後一個回合執行的沒有具名案例的單元也保留完整輸出。保留的輸出計入預算。超過預算時，關卡回報 `BLOCKER finalize-review-evidence-over-budget`，列出每個命令、階段行程與單元的位元組數，且不寫出檢視。
- 輸出與記錄的摘要不符時，檢視產生失敗。審查派送會拒絕不存在的檢視、審查規格產生後被改動的檢視，以及繫結與目前選擇不同的檢視，並要求重新執行 `gal finalize-check`。

文件需求的 L1 必須引用目前差異，以及從關卡的受限原始證據檢視讀到的每項所選文件命令輸出。行為需求仍須使用宣告的測試類型。審查修正、索引更新或整合分支移動後，重新執行完整模式的 `finalize-check`，並更新受影響的審查結論。落地前確認最新選擇與審查繫結一致，並合併實際審查的提交。專案索引或投影變更原則上執行完整驗證。只有能證明變更來自該次 doc-sync、完全符合產生器輸出，且僅更新 `## Verified Facts` 時，才可例外。外部位元組、行為資料及設定必須相同。連續兩次產生相同結果本身不足以證明此例外。

- 審查者會收到來源計畫的目標、需求、成功準則與測試計畫，以及關卡受限原始證據檢視的路徑與 SHA-256。分支差異與工作樹由審查者自行讀取。審查規格不含提示歷史、收據或判定。該證據檢視是禁止輸入的唯一例外。審查者在審查開始與結束時檢查 HEAD、其 tree 與共同基準，繫結不符時不得核准。
- 成功需要一份全新的非空收據、以 `completed` 結束的嘗試紀錄，以及供應端的工作階段證據。審查會記錄為一個受管理的 `### Finalize Review <date>` 區塊，並標記 `Review Independence: full`。
- `AUDITOR` 路由不存在時，允許在行程內審查，並標記為 `Review Independence: DEGRADED_SAME_RUNTIME`。明確選用宿主子代理程式且能力檢查通過時，允許宿主審查例外，並標記為 `Review Independence: DEGRADED_HOST_SUBAGENT`。設定或路由格式錯誤、執行器無法使用、啟動失敗、逾時、證據不完整或結果無效，都會讓 finalize 停止，且不會退回其他做法。
- 審查者不會提交、合併、貼標籤或刪除計畫檔案。文件同步、Git 操作與生命週期權限仍由協調器掌握。

**落地保留項目**：文件同步前，先進行由上而下的逐項需求審查，分為四層記錄：L1 事實、L2 檔案、L3 接線、L4 信任邊界。每一項需求於 `## Review Results` 記錄為一張 `### Finalize Review <date>` 表格，採一需求一列並附帶發現清單。有效的審查即使含有失敗的儲存格或阻擋性發現，也會作為證據交付，並不代表核准落地。接著由協調器依 `golem-steward` 的契約，在行程內將計畫累積的持久知識擷取至 `README.md` 與 `docs/`，並自行審閱文件內容。機械式檢查無法證明文件正確。最後執行併入主線操作，適用時亦一併移除工作樹。

**停止與復原**：每一次 finalize 停止，都會在 `### Handoff Notes` 留下 `Interrupted Phase — finalize` 標記，續行動作是 `/gal finalize`。不要在 `DONE` 的提示上重新啟動一般管道。記錄合併完成之後，finalize 不會再次合併，而是從拆除與結案繼續。

**自動解決的特定衝突**：當併入主線發生衝突，且 `.dev/state.md` 在未合併的路徑之中時，落地流程會執行內建的 `gal state-merge`。它以確定的方式合併支援且互不重疊的列與區段，並保留其他未合併路徑不變。解析成功時，其餘衝突依[有界索引慣例](../../../plugins/gal-core/conventions/token-budget.md#dev-findings-hygiene-and-integrity)處理。回報 `STATE_MERGE: unresolved` 時則停止落地，`.dev/state.md` 保持不變，訊息會以 `<file>:<first>-<last>` 列出每個未解決的位置，並附上區段、列鍵，以及 base、ours 與 theirs 的文字。權限敏感檔案或其他路徑的衝突會停止落地。回報 `STATE_MERGE: rollback-unconfirmed` 時，系統無法證明失敗的合併已將工作目錄與 index 還原。儲存庫可能與呼叫前的狀態不同。請將此結果視為停止，並在重試前檢查儲存庫，不可視為無害。

**落地刪除項目**：`.dev/plans/` 下的計畫檔案，必須待文件提交完成且寫入後的衛生檢查通過後才會刪除。此順序確保知識已遷移至持久層後檔案才被清除。計畫檔案刪除後，落地流程執行 `gal pipeline-clean` 移除 `.dev/pipeline/<plan-slug>/`。

**刪除前的證據保存**：

GAL 本身只在管道真正終止時結束 pipeline operation，`gal usage end` 也可以結束它。格式修復等 checkpoint 或重試讓它保持開放。Finalize operation 在第一個封存邊界之前結束。未結束的 finalize operation 會阻擋封存，即使它沒有記錄擁有者程序。

`pipeline-clean` 封存只封閉自己的 plan scope，因此同一 checkout 中其他計畫的工作可以繼續。這些工作中仍未結束且未指明計畫的 operation，例如 planning operation，可能阻擋已封存計畫的驗證或封存。`worktree-remove` 封存會封閉整個 worktree。

當 preflight receipt 含有 `run_id:` 行時，finalize 會保護兩個刪除邊界。已封存 run 的管道會移除這份收據。此時 finalize 執行 `gal finalize-check <plan-or-prompt> --retired-run`，它讀取已驗證的成功交接紀錄、不寫入任何資料，並印出相同的 `run_id:` 行。`retired_run: none` 表示沒有 run，拒絕結果則會停止 finalize。完成 worktree 封存後，即使 main 沒有 `run_id:` 行，main 仍以該 worktree proof 進行封存：

1. 移除 worktree 前，執行 `gal finalize-check <plan-or-prompt> --archive --run <run-id> --source-worktree <absolute-path> --boundary worktree-remove`，保留 `archive_proof_id` 與 `source_set_id`。Orchestrator 即將移除 worktree 時，執行 `gal finalize-check --verify-archive --archive-proof <worktree-proof-id> --run <run-id> --source-worktree <absolute-path> --source-set <source-set-id> --boundary worktree-remove`。
2. Main 的 hygiene-only receipt 與 closeout 資料備妥後，執行 `gal finalize-check <main-plan-or-prompt> --archive --run <run-id> --source-worktree <main-absolute-path> --boundary pipeline-clean`。若已有 worktree proof，加入 `--prior-proof <worktree-proof-id>`。直接在 main 上執行的流程省略此旗標，但仍須建立 main proof。刪除計畫前，執行 `gal finalize-check --verify-archive --archive-proof <main-proof-id> --run <run-id> --source-worktree <main-absolute-path> --source-set <source-set-id> --boundary pipeline-clean`。既有關卡允許刪除計畫後，執行 `gal pipeline-clean <plan-or-prompt> --run <run-id> --archive-proof <main-proof-id>`。

Collector 依 run、scope 與已登錄來源推導來源集合，封存計畫、prompt、receipt、診斷資訊、修正證據與用量參照。封存集合與待刪除集合分開記錄。儲存前會遮蔽憑證、授權標頭與已知機密值，並保留原始雜湊與遮蔽規則版本。封存模式不授予額外刪除權限，也不產生 full 或 hygiene-only 的通過 receipt。

封存或驗證失敗時，停止刪除並保留來源。Cleanup 在同一鎖定區段內驗證剩餘來源集合與摘要、寫入程序已停止、run 身分，以及已移除計畫與 prompt 的封存內容，然後才刪除。未封存檔案、來源變更、仍在執行的寫入程序，或以 worktree proof 清理 main，都會導致拒絕。Common directory 的 closeout operation 在完成或拒絕時結束，並輸出 `terminal_operation_id:`。Proof、驗證記錄與清理結果保留於 Git common directory 的 `gal/archive/v1/`。清理後仍可從 common directory 讀取證據與用量記錄。

若 preflight receipt 與 `gal finalize-check <plan-or-prompt> --retired-run` 都沒有給出 run，也沒有 worktree proof，finalize 不執行封存命令，並以兩個參數呼叫 `gal pipeline-clean <plan-or-prompt>`。未繫結 run 的 scope 維持原有清理行為，額外輸出 `archive: none (no-bound-run)`，且不建立 closeout operation。已繫結或無法判定關聯的 scope 回傳 `refused`，並列出必要的封存命令。若 Git common directory 保有同一 scope 的 worktree 封存或 closure，或該儲存區無法讀取，兩個參數的形式同樣拒絕。Finalize 只將拒絕結果寫入報告，由擁有者手動清理。僅提供一個 proof 旗標時，回傳 Usage。只有收據沒有 `run_id:` 行且回報 `retired_run: none`，才算沒有 run。`gal finalize-check <plan-or-prompt> --retired-run` 的拒絕結果會停止 finalize，不能當成沒有 run。若在管道結束後、finalize 之前重新編譯或升級過 `gal`，該指令會因執行檔綁定不符而拒絕。此時請用管道結束時那個版本的 `gal` 執行 finalize。

復原時，從 common directory 的 closeout 記錄讀取 proof 身分、驗證參數與實際清理結果。來源遭寫入或重新開放後，必須重新封存並通過驗證，才可刪除。Common directory 無法寫入時，系統會輸出診斷並保留原始來源。若所有儲存位置同時失效，則無法保證記錄可持久保存。

更新 mistake register 後，以 `gal usage correction --input <json-path>` 登錄修正。Version-1 輸入繫結 incident ID、修正機制、規則版本與生效時間、驗證證據參照，以及 register 摘要。未知的規則版本或生效時間不能證明再次發生。系統不收集規則適用機會，因此再次發生的分母維持 `unavailable`。登錄寫入失敗不會改變原操作結果。

在 `main` 上，先提交來源計畫與提示檔的精確刪除，以及可重建的狀態列移除，再呼叫有封存繫結的 `pipeline-clean`，最後才推進 `refs/gal/last-good`。清理成功時，既有 close record 會記錄封存 ID、計畫範圍及關閉提交範圍。任務驗證與 finalize 共用該範圍的驗證。舊封存、無關變更或無法證明的範圍仍須完整驗證，且不改變清理結果。

**落地狀態寫回**：finalize 會在 `.dev/state.md` 的 `## Recent Close-outs` 表中 upsert 一列，欄位為 `Date`、`Plan`、`Landing`、`Result`。`Landing` 為 durable-layer 提交雜湊。此表最多保留兩列，且最新在前。`### Finalize Review <date>` 表格中記錄的各項非阻擋發現，會插入 `.dev/state.md` 的 `## Follow-ups` 區段，新項目排在前面。finalize 寫入後若超過五列，較舊的列會移至 `.dev/research/follow-up-backlog.md`，規則見 `conventions/token-budget.md`。如此一來，即使計畫檔案已被刪除，這些發現仍可持續留存。最後更新本機 `refs/gal/last-good` 復原參照。版本釋出標籤與 `vMAJOR.MINOR.PATCH[-PRERELEASE]` 觸發條件維持不變。

### 復原參照遷移

`gal restore` 優先解析 `refs/gal/last-good`。若此參照存在但無法解析成提交，restore 會 fail closed，不會退回其他值。只有標準參照不存在時，才會查詢精確的舊版遷移輸入 `refs/tags/gal-last-good`，絕不猜測 `HEAD`。

未加上 `--yes` 時，restore 會預覽選定基準與待處理變更，不會修改參照、`HEAD` 或工作樹。只有舊版標籤時，預覽會警告但不會遷移。確認執行後，restore 依序在目前 `HEAD` 建立備份分支、以僅建立 compare-and-swap 從舊提交建立標準參照，最後才重設並清理。寫入失敗或競爭會在重設前停止，且不會自動修改舊標籤。

清理前先確認 `refs/gal/last-good` 指向預期提交且復原成功，之後才可視需要在本機移除舊標籤。遠端清理是獨立手動作業，須先驗證本機遷移及所需的遠端復原副本。GAL 不會自動刪除、推送或強制更新遠端參照。預設 push、fetch 與 Sync 不會傳送 `refs/gal/*`，但明確自訂 refspec 與 `git push --mirror` 可能會傳送。

## 無頭派送

## 驗證與審查契約

工作流程的行為以來源契約為準。本節摘要目前要求，並指向權威契約。

### 管道決策與優先順序

Handback 決策有八種：`continue`、`goal-verified`、`human-required`、`retry-ceiling`、`stop-at`、`design-defect`、`format-repair` 和 `gal-defect`。分類前必須先驗證證據。既有的安全、Protected Path、高嚴重度或重大問題，以及邊界範圍停止條件優先。通過這些檢查後，才判定 `design-defect`，其優先順序高於既有的 `retry-ceiling`、`stop-at` 與其餘分類。終止決策會帶有 `continue_action: none`，且不授權派送或 finalize。`format-repair:<phase>` 停止產生 `format-repair`。`format-repair-exhausted:<phase>` 或 `executor-failure:<phase>` 停止產生 `gal-defect`。這兩個決策只覆蓋未授權的 `continue`。

### Verification Impact 與 Verification Map

每項任務都必須在 Verification Impact 物件中明確列出四個布林旗標：`contract_docs`、`code_logic`、`cli_surface` 和 `cross_boundary`。至少一個旗標必須為 true。啟用旗標所要求的層級取聯集：`contract_docs` 要求 `contract-doc`、`code_logic` 要求 `unit`、`cli_surface` 要求 `cli`、`cross_boundary` 要求 `integration`。Map 可包含其他有效層級。審查者判斷旗標是否如實描述任務。解析器只驗證語法與涵蓋範圍。

Verification Map 有六欄：Task、Layer、Proof Command、Expected、Producer、Evidence。每項任務的每個必要層級至少要有一筆有效列。每列必須使用已知的任務 ID 和層級、填妥所有儲存格與命令，且不得重複任務與層級組合。Preflight 和 prompt check 只把 Proof Command 當作文字，絕不執行。

Map 儲存格中的直線符號，只有在前面有奇數個連續反斜線時才屬於該儲存格，例如 `\|`。偶數個，包括零個，則結束該儲存格。GAL 只移除每個儲存格外側的邊界直線符號與外側空白，並保留其他所有位元組，因此反斜線會留在儲存格內。儲存格不會被取消跳脫、合併，空儲存格也不會被略過。多出一個未跳脫的直線符號會多一欄，該列就違反六欄規則。同一份宣告供 `gal prompt-check`、文件路由與 refining 基準共用。其他 Markdown 表格維持原本的解析。JSON 的 `Criteria` 儲存格以 `|` 表示直線符號。

### 任務驗證與復原

實作者只對每個變更的 crate 執行 `cargo check -p <changed-crate> --tests`，把完整回歸記為 `NotRun`，交由 ORCHESTRATOR 處理。TESTER 只執行 `gal test-run --mode task` 為目前任務選出的範圍。整個 crate 的 Acceptance 指令不是有效的選擇。無法解析的呼叫端範圍記為 scope-gap，絕不擴大選擇。每個可排程單元限時 300 秒，不含共用編譯。共用的 Cargo 輸入每個 commit 在每個平台只編譯一次，每次執行回報一份完整的問題清單。在 TEST 入口，GAL 於派送前從 `gal test-run --mode task` 取得該任務的測試結果。執行紀錄位於 `.dev/pipeline/<plan-slug>/test-runs/` 底下。紀錄顯示失敗或未完成時，先調查再繼續。執行回報問題時，GAL 不派送任何 TESTER。只有經 selector 確認的文件任務才會略過這些回歸與 TESTER，Markdown 副檔名本身絕不授予此豁免。TEST 與 AUDIT 收據列出每個已執行命令的耗時和單位，其他角色負責的命令標為 `NotRun`。耗時僅供診斷。

獨立 TESTER 將 probe 寫在 `.dev/pipeline/<plan-slug>/<task>/red-proof/`，位於兩個隔離 checkout 之外。測試透過宣告的公開入口或既有公開 API 驗證可觀察行為。可使用 base 已有的公開輸入與輸出欄位，但不得使用私有結構或本任務新增欄位。兩個 checkout 共用一個 target 目錄。寫入者停止後，無論 TEST 成敗，GAL 都移除該目錄下已註冊的 worktree，保留 probe 和收據。寫入者狀態或清理未確認時，記錄路徑、原因及復原動作，確認安全清理前不得通過。一般 `no-routing` 不建立 checkout。

首次 routed TEST 以 `timeout-midrun` 或 `workdir-changed` 結束時，只有 `legacy_interactive` 可自動改派一次 host-subagent TEST。先確認寫入者停止，必要時修復變更，再確認 workdir 乾淨、任務與 HEAD 相符，且可驗證固定 host 的身分及能力。host OPEN 前先解決未結的修復 handoff，並保留原固定設定。進入 AUDIT 前，host TEST 必須有明確 PASS 收據、完整證據及成功清理。記錄 `Verification Independence: DEGRADED_HOST_SUBAGENT`。派送失敗或證據不足時交回 owner，不再進行第二次 host TEST。已完成的斷言失敗走一般修復流程。guarded `codex_stop_v1` 使用 Human Handback，絕不自動降級。closeout 驗證先前 routed 結果及已完成 host 證據屬於相同 run、host 和最終 SHA。`degraded_phase: task=<id> phase=test reason=<state>` 顯示原始失敗。

在 TEST 入口，只有已記錄的 commit 是 HEAD 的祖先、任務 Files 清單非空，且任何變更或重新命名路徑的兩側皆不符合清單時，才接受最終 SHA 漂移。入口更新最終 SHA 並新增一筆 Deviation。其他漂移會被拒絕。

AUDIT 入口對最終 SHA 漂移套用相同的祖先與 Files 條件。接著 GAL 在 HEAD tree 上執行任務層級的證據查詢。查詢通過時，AUDIT 更新最終 SHA 並新增一筆 Deviation。查詢未通過時，AUDIT 拒絕並指示先執行 TEST。訊息會列出查詢原因。原因為 `unit-miss` 時，訊息列出每個未命中的單元與其原因。發生漂移時，輸入涵蓋未確立的單元一律以 `coverage-unestablished` 計為未命中，即使 tree 完全相同也一樣。在只變更計畫檔的 commit 之後，TEST 時沒有的 `GAL_` 變數會讓單元以 `environment-changed` 未命中。已有驗證紀錄的文件任務發生漂移時，AUDIT 不執行查詢就拒絕。帶有 Acceptance Contract 的任務在目前的最終 commit 上查詢通過時，bounded selection 指標可以保留受測 commit。run 改變時，仍會以 binding 不符拒絕。AUDITOR 不執行測試指令。測試結果引用 TESTER 證據，並在 `Timing` 欄位把測試記為 `NotRun`。

當 `test-run.current.json` 所指的紀錄存在、帶有目前的合約摘要且沒有問題、至少有一個證據單元，並且每個證據單元都在查詢的 tree 上命中共用證據索引時，任務層級的證據查詢才通過。listing 單元不是證據單元。紀錄路徑必須解析到儲存庫根目錄之下的檔案。查詢只接受 `passed` 與 `skipped` 單元，skipped 單元以 skipped 狀態引用。否則查詢依下列順序回報第一個成立的原因：`no-run-record`、`record-outdated`、`contract-changed`、`issues-present`、`no-evidence-units`、`unit-miss`。`record-outdated` 涵蓋沒有合約摘要的紀錄、有 `task_contract_digest` 卻沒有任務的紀錄，以及沒有身分欄位的單元。`unit-miss` 會附上單元鍵與單元原因。converge 查詢各任務自身最終 commit 的 tree，所以後續的相依變更不會讓先前的任務失敗。AUDIT 漂移與 finalize 查詢 HEAD tree。

目標驗證重複使用同一 HEAD 的 TESTER 證據。它不執行測試或建置，缺少該證據時回報缺口。

下列規則適用於沒有文件驗證紀錄的任務。guarded TEST 回報 `Verdict: PASS` 但查詢未通過時，GAL 寫入 `Verdict: NotRun` 與查詢原因。查詢未通過時，即使提示檔含有 `Verdict: PASS`，converge 仍判定 `phase-test` 列失敗。沒有漂移時，host AUDIT 入口同樣要等查詢通過才放行。沒有合約摘要的紀錄會回報 `record-outdated`，例如本變更之前寫入的紀錄。請以 `task` 模式重新執行 TEST 來取代它。

查詢在 HEAD tree 上通過時，finalize 重用任務結果。紀錄不需要指向目前的 HEAD。查詢未通過時，finalize 重新執行任務的 `Acceptance` 命令，收據列出原因與每個未命中的單元。

預設 1200 秒限制適用於 routed TEST 派送，不包括先前回歸或端到端總時間。owner 以指定工作量規模執行真實 executor 驗收。只有單次 routed TEST 在 1200 秒內完成，且收據有效、獨立 probe 有效、清理成功並且未降級，才算通過。另行記錄派送前回歸與端到端耗時。

### 測試引擎

`gal test-run` 選取、建置並執行測試。沒有問題的執行以 0 結束，有問題的執行以 1 結束。命令會印出 `TEST_RUN: <path>` 指向它的紀錄。超過 heartbeat 間隔的階段會印出 `TEST_RUN_HEARTBEAT: <stage> <elapsed seconds>` 行。執行在等待其他持有者的容量預算之前，會向 stderr 印出 `TEST_RUN_WAIT: capacity budget`。容量來自本機設定的 [`testRun`](configuration.zh-Hant.md#測試執行容量-testrun) 物件，沒有設定的值依 CPU 數決定。每次取得容量預算後，執行會向 stderr 印出 `TEST_RUN_CAPACITY: unit_capacity=<n> unit_capacity_source=<config|auto> memory_mib=<m> memory_mib_source=<config|auto>`。一次執行會多次取得預算，因此每次取得都印出一行。每次取得都會重新讀取設定，所以執行中途的編輯會套用到後面的階段。

紀錄 `run.json` 保存各階段及其時間與 `wait_ms`、單元和問題。每個單元都有 `stdout.log` 與 `stderr.log` 檔案。帶 `--prompt` 的執行寫入 `.dev/pipeline/<plan-slug>/test-runs/` 底下。未帶 `--prompt` 的執行寫入 `.dev/pipeline/test-runs/` 底下。

紀錄也可以包含 `notes` 與 `selection_base`。註記有種類、路徑與 detail，且不會改變結束碼。種類是 `no-tests` 或 `cfg-unknown`，沒有註記的紀錄不含 `notes` 欄位。`selection_base` 是選取所用 diff 起點的完整 commit id，選取沒有解析出基底的紀錄不含 `selection_base` 欄位。failures 模式不讀取先前紀錄的 `selection_base`。

命令有三種模式。

- `--mode task --prompt <prompt> --task <task>` 選取 `Acceptance` 與 `Baseline` 中宣告的 `cargo test` 命令。對已變更函式，它也選取該函式原始檔所在模組的測試，以及其直接呼叫端所在模組的測試。函式名稱有多個定義、是 trait method，或定義在 macro 內時，GAL 無法判斷哪些呼叫端會走到已變更的定義。這時它會選取每個候選定義的呼叫端，並在單元的 reason 記錄原因，不回報 `scope-gap` 問題。failures 模式也這樣處理。GAL 以文字掃描 diff 與原始檔來找出已變更函式、呼叫端與測試，不使用編譯器的呼叫圖，所以可能漏掉某些變更、呼叫端或測試。crate 根檔案沒有模組篩選條件，所以在 crate 根檔案中，GAL 以精確名稱選取測試函式，而不是選取模組。使用 `--workspace` 的 `Acceptance` 命令是 `scope-gap` 問題，且不會執行。指名某個 package 但沒有目標選擇器也沒有篩選條件的 `Acceptance` 命令同樣是 `scope-gap` 問題，且不會執行。`Acceptance` 命令中的 `--doc` 或 `--bench` 部分是 `unsupported-harness` 問題，且不產生單元。GAL 依被 include 檔案的讀取者選取測試。讀取者是指名已變更檔案的 `include_str!`、`include_bytes!` 或 `include!` 位置，註解中的 include 不算讀取者。GAL 會執行該位置所在函式的測試，也會執行直接呼叫端的測試。位置在模組層級的 `const` 或 `static` 中時，GAL 把每個使用該名稱的函式視為已變更。沒有測試涵蓋讀取者時，持有該 const 的整合測試目標整個執行，否則該路徑被延後。GAL 不會因這類檔案把選取範圍擴大到整個 package 或其反向相依 package。被延後的路徑會得到 `no-tests` 註記，其 detail 以 `finalize:` 開頭並指名該路徑。此註記表示 task 模式沒有測試可執行該路徑，第一個 finalize 回合會選取它，因為第 1 回合從分支 diff 選取。被延後的路徑有以下幾種：有 Cargo 擁有者但沒有讀取者的輸入、`Cargo.toml`、`Cargo.lock`、工具鏈檔案，以及 `.cargo/` 下的檔案。被延後的路徑也包括沒有任何測試涵蓋、或只被部分涵蓋的讀取者路徑。只被部分涵蓋時，該路徑會同時得到單元與 `finalize:` 註記。TESTER 的交接列出每一個這類路徑。沒有讀取者的文件不會得到 `finalize:` 註記，沒有任何 Cargo 目標擁有的路徑仍維持 `unclassified-path` 問題。
- `--mode affected --base <rev> --head <rev>` 依兩個版本之間的 diff 進行選取，`--prompt` 為選用。`Cargo.lock` 變更之類的完整套件觸發條件會選取完整套件。根目錄 `Cargo.lock` 若只變更工作區成員的版本，不會觸發。其他 `Cargo.lock` 差異、子目錄中的 `Cargo.lock`、只存在於其中一側的根目錄 `Cargo.lock`，以及無法讀取或剖析的 `Cargo.lock`，仍會觸發。
- `--mode failures --previous <run.json> --base <rev> --head <rev>` 選取需要再執行一次的先前單元，以及修正 diff 所影響的測試。不是列出單元的先前單元，在先前紀錄沒有它的結果，或另一個選取項目有相同 id 時，會整個再執行一次。帶有 unit id 的先前問題，除了 `scope-gap` 與 `unclassified-path` 問題之外，會讓該單元再執行，或只再執行該問題的 symbol 所指名的案例。要再執行的測試單元或單元中的某個案例已不存在於 head 時，它會成為 `scope-gap` 問題，而不是單元。GAL 不複製先前的問題，本次執行的問題也不會移除要再執行的單元。無效的紀錄是 `scope-gap` 問題。`schema_version` 不同、prompt 不同，或位於其他 scope 的 `test-runs` 目錄中的紀錄都是無效的。選取清單中沒有先前結果或問題所指名的 id 時，GAL 每次移除一個結尾的數字後綴，直到某個選取項目相符。例如，`unit-007-175` 會解析為 `unit-007`。不是列出單元 id 的 id 仍不符合任何項目時，若它屬於既不是 `passed` 也不是 `skipped` 的結果，或屬於 `scope-gap` 與 `unclassified-path` 以外的問題，就是 `scope-gap` 問題。先前選取清單的每個單元都有結果時，像 `list-000` 這樣的列出單元失敗，是要求改用 task 模式重跑的 `scope-gap` 問題。沒有 unit id 的先前問題所帶的路徑會加入本次執行的已變更路徑，而修正 diff 沒有變更的這類路徑會得到 `no-tests` 註記，且不產生單元。修正 diff 一律從 `--base` 開始，而 `--base` 就是先前紀錄的 head。failures 模式的 --base 不是上一次紀錄的 head，或上一次紀錄不完整時，以用法錯誤拒絕執行。拒絕時只在 stderr 印出一行訊息，並且不寫入執行紀錄。`--base` 不是 commit，或紀錄無法讀取、沒有 head 時，該行說明原因。兩個 head 不同時，該行指名紀錄中的 head。紀錄不完整時，該行指向 task 模式與 affected 模式。帶 `--task` 的 failures 模式與 task 模式一樣依讀取者選取。沒有 `--task` 時，例如 finalize 第 2 回合之後，failures 模式與 affected 模式一樣，把這類檔案擴大到它的 package 與反向相依 package。

在 task 與 failures 模式中，選取結果沒有以單元或問題完整涵蓋的已變更項目，會得到 detail 以 `ledger:` 開頭並指名該項目的 `no-tests` 註記。GAL 接著不為該項目選取範圍更大的單元。在 affected 模式中，GAL 則會擴大這類項目的選取。擁有者是函式庫時，擴大後的單元涵蓋擁有套件與其反向相依套件。擁有者是二進位檔時，單元涵蓋該二進位 target 與同套件的每個整合測試 target。在這個模式中，沒有任何 Cargo target 擁有的路徑會得到 detail 以 `ledger:` 開頭的 `scope-gap` 問題。擁有者都不受 Cargo 測試的路徑會得到 `no-tests` 註記。

在 task 模式中，位於 GAL 證明在此平台停用的 `cfg` 屬性之下的變更，會得到指名該平台的 `no-tests` 註記，且該項目不產生單元。位於 GAL 無法在此平台證明的 `cfg` 運算式之下的變更，例如 `feature` 或 `debug_assertions` 條件，會依一般規則處理，並加上指名該運算式的 `cfg-unknown` 註記。含有 `test` 原子的 `cfg` 運算式依一般規則處理，且不加上註記。在每種模式中，仍存在於 head 的已變更 Rust 原始檔，其基底或 head 版本不是有效的 UTF-8 時，會得到 detail 以 `unreadable:` 開頭的 `scope-gap` 問題。

選取程序把四類已變更的檔案歸類為文件：儲存庫根目錄的 Markdown 檔案、`docs/` 底下的任何檔案、`.dev/` 底下的 Markdown，以及 `.claude/` 底下的 Markdown。當選取程序把已變更的檔案歸類為文件、該檔案符合 `documentation.paths`，而且可信的文件設定可用時，文件命令會作為單元加入選取結果。diff 選出 Cargo 測試或觸發完整套件時也一樣。變更 `tools/writing/` 底下檔案的 diff 不會得到文件單元。對含有文件路徑的 diff，與合併基底不同的文件設定是 `scope-gap` 問題，且不加入文件單元。

帶有 Cargo 測試單元的 task 執行依序經過 entry、precheck、selection、build、list 與 units 階段。precheck 回報問題時，執行在建置前停止，但下一段的 build script 情況除外，且一次執行可以回報多個 precheck 問題。precheck 回報問題後，selection 階段仍會執行。在 task 模式，當 HEAD 與 `Task Final Commit` 不同，或工作樹有多出的未提交檔案時，precheck 回報 `scope-gap` 問題。

執行有 `unclassified-path` 問題，且工作區中有套件帶有 build script 時，即使沒有選取任何單元，執行也會建置 head，讓建置能為該路徑找到擁有者。在 affected 模式中，precheck 回報的未分類路徑不會停止這次建置，但其他 precheck 問題仍可能停止它。head 建置為這類路徑找到 build script 擁有者時，affected 模式會選取擁有套件及其反向相依套件的測試。task 與 failures 模式則為該路徑加上 `no-tests` 註記。任何宣告的 build script 輸入都沒有涵蓋的路徑，會保留其 `unclassified-path` 問題。head 建置紀錄沒有某個帶有 build script 的套件的輸入宣告，或執行沒有 head 建置紀錄時，每個 `unclassified-path` 問題都會變成指名缺少宣告之套件的 `scope-gap` 問題。

當槽位仍以相同的建置鍵保存某份建置時，執行會重用它，所以同一個 commit 的先後或並行執行可以共用一份建置。建置鍵涵蓋編譯輸入樹、目標三元組、工具鏈身分、測試 profile、影響編譯的環境變數、建置來源的 `commit`，以及它的 `dirty` 狀態。不同的目標三元組會得到不同的鍵。鍵也隨 `commit` 改變，因此只變更文件的 commit 也要重新建置。編譯輸入樹不含 `.dev/state.md`、`.dev/plans`、`.dev/research`、`.dev/mistake-register.md` 與 `.dev/verify`。建置工作副本時，`commit` 是工作區的 HEAD。此時 `dirty` 表示建置來源的工作樹在這些非編譯路徑與 `.dev/pipeline` 之外有變更，或 GAL 讀不到該工作樹的 git 狀態。建置某個 commit 時，`commit` 就是該 commit，`dirty` 為 false。大小或修改時間與建置紀錄不同，且 SHA-256 也不同的測試二進位檔會引發重建。

在 affected 與 failures 模式中，執行會比較工作副本的編譯輸入樹與 `--head` 所指 commit 的編譯輸入樹。兩者不同時，執行會回報一個 detail 以 `uncommitted:` 開頭並指名兩棵樹的 `scope-gap` 問題。建置與單元仍會執行。只變更編譯輸入樹所排除路徑的變更，例如 `.dev/state.md`，不會產生這種問題。

執行依槽位編號順序鎖定建置槽位，並在取得槽位鎖之後取得容量預算。執行可能要等待另一個執行，階段會把等待時間記錄在 `wait_ms`。

工具鏈身分在建置期間改變時，執行回報 `build-failed`，且不寫建置紀錄。身分在測試案例執行期間改變時，執行把案例單元與命令單元的結果標為 `invalidated` 並回報 `build-failed`，之後以改變後身分進行的執行會得到新的建置鍵。

每個案例單元與命令單元的上限是包含設定與清理在內的 300 秒。超過上限的單元是 `timeout` 問題，GAL 無法確認的清理是 `cleanup-failed` 問題。一次執行把不同單元的問題收集在同一份問題清單中，一個失敗的案例不會讓其他單元停止。

執行回報問題時，管道的 TEST 入口失敗，印出 `TEST_RUN:` 路徑與問題，且不派送任何 TESTER。head 與 `Task Final Commit` 相同的執行結束後，入口寫入 `test-run.current.json`，執行回報問題時也會寫入。執行有建置槽位時，入口也寫入 `test-slot.current.json`，沒有建置槽位時則刪除該檔案。指標所指的紀錄沒有問題時，TESTER spec 帶有 `Executed Acceptance Selection` 區塊，內含 `TEST_RUN:` 路徑與摘要。單獨執行的 `gal test-run` 兩個檔案都不寫。GAL 會拒絕 head 與 `Task Final Commit` 不同的紀錄。

對 retry 而言，只有當 `test-run.current.json` 指向同一任務在另一個 commit 的紀錄時，TEST 入口才以 failures 模式執行。該紀錄也必須沒有 `scope-gap` 問題、`unclassified-path` 問題，以及不帶 unit id 的問題。該紀錄作為 `--previous`，其 head 作為 `--base`，`Task Final Commit` 作為 `--head`。執行也會選取任務宣告的 `Acceptance` 命令。先前紀錄沒有失敗單元且修正只變更計畫檔時，retry 只執行這些命令。其他情況下，TEST 入口以 task 模式執行。retry 紀錄也包含前一筆紀錄中單元鍵沒有再次執行的每個單元，以及它的證據、狀態與選擇項目。這類單元使用 `carried-<n>` id 與 `carried_from` 路徑，執行不為它寫入索引項，也不建立輸出目錄。前一筆紀錄無法讀取或合約摘要不同時，不帶入任何單元，紀錄回報一個沒有單元 id 的 `retry-carry-unavailable` 問題。

引擎啟動單元之前，會先在 git common directory 下的共用證據索引 `gal/test-evidence/v1` 查找該單元。儲存庫的所有 worktree 共用這份索引。引擎針對單元鍵相同的每個索引項，讀取該項所記錄輸入的目前值，並重新計算身分。只有該項輸入的種類與路徑和該單元的輸入相同、重算結果等於該項的身分、該項是目前掃描規則版本下的通過結果，且索引項摘要相符時，該項才能供該單元引用。skipped 結果使用獨立的索引項檔案 `<identity>.skipped.json`。只有任務層級查詢會引用它，而且只能以 skipped 狀態引用。原始執行的輸出仍存在時，輸出雜湊也必須相符。引用成功的單元不啟動任何行程。它的執行紀錄帶有 `citation`，內含原受測 commit、原執行紀錄路徑、建置 ID 與執行檔雜湊，以及適用的 commit 與判定依據。

沒有任何索引項可供引用的單元會記錄一個原因：`no-identity`、`no-record`、`record-corrupt`、`output-mismatch`、`toolchain-changed`、`environment-changed`、`coverage-unestablished`、`input-set-changed` 或 `input-changed`。`input-set-changed` 表示環境變數以外的輸入在種類或路徑上不同。環境變數不同時，原因是 `environment-changed`。修正原始碼之後，引擎執行取得新身分的單元，其他已通過的單元由索引供應。

針對任務的執行把提示檔的不可變合約摘要寫入 `contract_digest`，並把該任務的摘要寫入 `task_contract_digest`。`task_contract_digest` 只涵蓋該任務的區塊與提示檔的共用段落，所以修改其他任務的區塊不會改變它。紀錄有 `task_contract_digest` 時，任務層級查詢針對紀錄所指的任務比較它，否則比較 `contract_digest`。勾選任務、加上 commit 註記、更新 `## Status`，以及寫入任務的 Test Results 或 Review Results 小節，都不改變摘要。變更需求、TP Criteria、Files、Depends 或驗收模式會改變摘要。當 `test-run.current.json` 所指紀錄的合約摘要與選擇相同，且其中每個單元都命中時，`task` 模式的執行可以略過建置。略過建置的執行沒有 build 階段，也不啟動任何行程。它的紀錄中 `build_skipped` 為 `true`、`build_id` 為 null，每筆引用保留原建置 ID。合約變更之後，執行先建置，再逐一查詢單元。

`--evidence-only` 只接受 `task` 模式，其他模式以 64 結束。`task` 模式只在搭配 `--evidence-only` 時接受 `--head`。沒有 `--head` 時，執行查詢該任務的 Task Final Commit，也就是已勾選任務列的 commit 註記，否則是 `## Status` 下的 `Task Final Commit`。兩者都沒有指出 commit 時，執行以 1 結束，不會退回 HEAD。這種執行只查詢紀錄中的單元，不建置也不啟動。查詢通過時以 0 結束。否則以 1 結束，並帶有一個 `scope-gap` 問題，其 detail 以查詢原因開頭。

### Red-proof 與存放庫驗證

行為變更由獨立的 TESTER 編寫一項行為測試，並在隔離的 Task Base Commit 與 Task Final Commit 快照上執行未修改的同一測試與命令。收據必須且只能記錄一種：base 執行到預期斷言並失敗、final 通過時記錄 `red-proof: assertion`；只有符合下列全部條件時才能記錄 `red-proof: missing-symbol`：任務在 `**Change**` 區塊的 `Change` 行宣告新的公開項目，每個反引號片段一項，且每個路徑至少包含符號名稱；`A::B|C` 縮寫不會宣告 `C`；可宣告的項目包括型別、trait、函式、方法、關聯項目、const、static、模組或列舉變體，不包括欄位；預期斷言使用至少一個已宣告項目；base 的每個診斷都屬於允許的名稱解析類別，並依比對規則對應至已宣告項目；base 沒有其他錯誤；同一未修改測試與命令在 final 通過，且執行到預期斷言。Rust 僅允許 `E0412`、`E0425`、`E0432`、`E0433`，以及僅在對既有型別新增方法、關聯項目或列舉變體時的 `E0599`。其他工具鏈必須使用等同的名稱、匯出或成員不存在診斷，並在收據引用原始診斷文字。欄位不存在診斷（包括 Rust `E0560` 和 `E0609`）、型別不符、借用、trait bound 及所有其他錯誤都不符合資格。診斷的未解析名稱必須等於已宣告路徑的最後一段；若診斷列出路徑，較短的診斷或宣告路徑必須等於較長路徑的尾端片段。收據須列出每項 base 診斷的代碼或錯誤類別、診斷指出的符號，以及比對到的已宣告符號。任何診斷不符合這些規則，整次執行都不算 red-proof。設定失敗、選取測試數為零及環境失敗仍不算 red-proof。若預期斷言只測試既有行為，必須使用 `assertion`。純文件任務須記錄行為 red-proof 不適用的原因。TESTER 不得修改正式的 final commit。

存放庫驗證驅動程式有六個區段：Launch、Doctor、Drive、Evidence、Cleanup 和 Helpers。它包含已索引的功能旅程、端對端證明和漂移維護迴圈。Cleanup 只能在驗證絕對根目錄後，移除本次嘗試建立的目錄。證據必須放在清理目標之外，也不得刪除既有 worktree。維護失敗應分類為 `doc-drift`、`harness-gap` 或 `product-gap`，不得視為文件成功。

需要執行文件記載的 CLI 操作流程並維護證據時，請使用存放庫驗證驅動程式。狀態機的高代價失敗若取決於人工挑選的測試可能遺漏的轉移序列，請考慮依照[形式驗證技能](../../../plugins/gal-core/skills/formal-verification/SKILL.md)進行有界探索。

### 修剪、刪除與註解

修剪或刪除程式碼、設定或契約文字之前，先從來源位置找出受保護的行為與條件。檢查直接參照與動態執行路徑，再確認變更後仍有等效的防護。搜尋結果只是線索，不是刪除依據。除非位置證據支持將條件改為無條件執行，否則保留條件式防護。若無法確認可達性或等效性，應延後變更，並記錄 `upgrade when <condition>` 和可觀察的觸發條件。

不新增註解的規則只適用於新增或修改的內容。五項例外是法律聲明、公開 API 文件、安全不變條件、外部相容性，以及必要的工具指示。先用型別、斷言或測試表達可編碼的限制，再只刪除因此變得多餘的文字。保留必要的安全知識與條件。新增 suppression 指示時必須說明原因並進行審查，不得擴大既有 suppression。`MUST KILL` 只是有界提案，不授權擴大範圍。

### 錯誤登錄與消費者矩陣

錯誤登錄包含 `Recurring Mistakes` 和 `Subsystem Failure Modes` 兩節。審查前先閱讀登錄。收到糾正且證據證明錯誤重複發生時，依據證據更新登錄，wrap-up 和 finalize 時也會更新。同一份證據不得建立重複項目，也不得把未知原因寫成已確認原因。

若任務產生共用 trait、CLI 簽章或範本契約，必須提供 Blast-Radius Consumer Matrix，涵蓋直接與間接消費者，並以任務檔案或相容性證據指出各消費者。無論計畫來自哪一種工作流程，每次架構審查都會檢查四項設計紅旗：Split ownership、Two ways、Hand-synced list 和 Importable internals。四個 Verification Impact 旗標決定必要驗證層級，且必須明確保留在 prompt 中。計畫範本定義旗標語法，prompt 產生流程保留旗標，審查者檢查宣告是否如實。

每個必要的矩陣都要記錄各消費者受到的影響、負責的任務或相容性證據、安全前提、證明等級與證據。共用前提的消費者可以引用同一次執行，並註明其範圍。既有矩陣依撰寫時的契約保持有效，豁免任務仍不需要矩陣。在依賴既有行為設計之前，使用 [blast-radius](../../../plugins/gal-core/skills/blast-radius/SKILL.md) 檢查前提。若缺少執行證據，記錄已達到的等級和 `unproven`，再取得證明或選擇不依賴該前提的設計。

使用先前的測量結果選擇設計之前，先用 [benchmark-checklist](../../../plugins/gal-core/skills/benchmark-checklist/SKILL.md) 檢查原始條件與結果。稽核者在獨立的效能與安全稽核範圍內視需要使用這兩項技能。只有計畫明確標示效能目標時，測試者才會在 `bench` 模式使用檢查表。必要測量若為 `inconclusive`，便不符合驗收條件。收據的 `Timing` 僅供診斷，不會觸發基準測試。

### Finalize 的 L4 結果

每個適用的 L4 儲存格都要記錄 `new-trust-boundaries` 與 `guard-preservation`。每項結果都包含 `result`、非空的 `reason` 和非空的 `evidence` 位置。結果使用 `pass` 或 `not-applicable`。兩項結果都通過時，外層儲存格使用 `PASS`；只有兩項都不適用時才使用 `N/A`。外層失敗不能被內層結果推翻。證據位置必須是存放庫相對路徑，並附正整數行號，且檔案與行號都必須存在。

另請參閱[管道執行](../../workflows.md#pipeline-execution-start-pause-resume)、[finalize](../../workflows.md#finalization-artifact-persistence-and-cleanup)，以及來源契約 `plugins/gal-core/conventions/task-quality.md`、`plugins/gal-core/workflows/coding.md` 和 `plugins/gal-core/commands/gal-finalize/SKILL.template.md`。

### 宿主子代理程式派送

派送 (dispatch) 模式由 preflight pin 與路由共同決定。路由無效時一律停止。目前對話中以語句提出的請求會把模式固定為 `host-subagent`，並覆蓋有效的路由。其餘情況下，路由存在時使用 `routed`，沒有路由也沒有固定宿主時使用 `text`。`finalize-review` 在 AUDITOR 路由存在時仍維持 `routed`。`/gal` 指令會辨識[管道 skill](../../../plugins/gal-core/commands/gal-pipeline/SKILL.template.md#dispatch-mode) 中記載的切換語句與返回語句。要回到路由執行，必須沒有尚未解決的宿主子代理程式嘗試，並重新執行 preflight 取得新的 `run_id`。既有的 run pin 不可修改。

每個任務階段都使用兩步驟的宿主子代理程式嘗試。開啟步驟會取得提示檔租約與 receipt 租約，保存快照與不可變的 manifest，然後發布 started 記錄與 `HOST_SUBAGENT_ATTEMPT:` 行。協調器會產生一個通用的宿主子代理程式 (host subagent)，交給它實體化的 spec 路徑、與執行器 (executor) 相同的階段合約，以及確切的任務範圍。協調器不可使用 `golem-implementer`、`golem-tester` 或 `golem-auditor`。子代理程式不可 commit、push，也不可編輯執行提示檔 (execution prompt)。測試與稽核結果只能透過 receipt 交回。子代理程式返回後，關閉步驟會先驗證 manifest 身分、租約擁有權、宿主 session 證據、提示檔摘要、工作目錄變更與新的 receipt 快照，然後才進行語意置入並發布最終記錄。協調器只有在收到宿主工具的最終結果後才會關閉嘗試。逾時不代表可以關閉。preflight、任務品質、邊界、收斂、重試、commit 與最終驗證的決定權都不屬於子代理程式。

只有有效且已完成的宿主嘗試，才能成為 dispatch-offload。PASS 需要新的非空 receipt、最終狀態為 `completed` 的嘗試記錄、通過驗證的宿主證據，以及該 profile 的保管檢查。只有 no-writeback 的最終狀態本身不算 PASS。協調器會記錄 `Verification Independence: DEGRADED_HOST_SUBAGENT`。finalize-review 的例外會記錄 `Review Independence: DEGRADED_HOST_SUBAGENT`，但四層審查與其證據要求仍然完整保留。請參閱 [finalize skill](../../../plugins/gal-core/commands/gal-finalize/SKILL.template.md)。

宿主子代理程式嘗試會以下列其中一個終止狀態結束。每個狀態都寫入嘗試記錄的標頭。只有 `completed` 可能通往 PASS，其餘狀態都會阻擋 PASS。

| 狀態 | 意義 |
| --- | --- |
| `completed` | 關閉步驟已驗證宿主 session 證據，確認工作目錄或 receipt 證據存在，並已置入 receipt。 |
| `no-writeback` | `implement` 階段未改變工作目錄。 |
| `host-session-invalid` | 宿主 session 驗證失敗，或在模型政策適用時 session 缺少模型證據。 |
| `model-tier-mismatch` | 宿主 session 的模型或努力程度與所選 tier 不符。 |
| `placement-failed` | receipt 置入未完成。 |
| `lease-owner-mismatch` | 租約擁有者與嘗試的擁有者不同。 |
| `lease-missing` | 找不到嘗試的租約。 |
| `identity-mismatch` | manifest 身分與要求的嘗試不符。 |
| `terminal-replay` | 嘗試已經進入終止狀態，但關閉又被重複執行。 |

`started` 代表進行中的嘗試，不是終止狀態。

協調器會以 `HOST_SUBAGENT_ATTEMPT:` 行上的 `model=` 值產生子代理程式。只有在進行附理由的手動覆寫時，才會傳入 `--tier` 與 `--tier-reason`。任務內容不會決定 tier。宿主 tier 設定在任何 tier 都接受該宿主支援的模型，所以 deep tier 可以使用 Sol 或 Astra。明確的 inherit 會視為降級。能力檢查依宿主而定。檢查失敗時會直接拒絕，不會改用其他做法。

legacy 執行以 `--close` 與 `--session` 關閉嘗試。guarded 執行則透過既有 GAL 管道提示檔的 `--require-codex-stop-v1` JSON 動作入口關閉，使用 `kind: resume_host_subagent` 以及驅動程式在持久化 checkpoint 發布後送出的確切綁定。

一般宿主子代理程式的 `OPEN` 若在發布 manifest 前失敗，請先取得擁有者核准，並確認原子代理程式已停止且無法寫入 receipt。標準任務與階段的 receipt 不存在，且租約所有權證據相符時，才可用 `--abandon` 釋放留下的租約。這項復原請省略 `--receipt`，即使自訂值指向標準路徑也一樣。GAL 會先檢查每個路徑元件，包括相對路徑中的元件，遇到符號連結或 Windows junction 就拒絕釋放租約。GAL 會保留提示檔、備份、派送規格與其他證據。若只釋放了部分租約，重試前須再次取得擁有者核准，並確認原子代理程式仍然停止。已發布 manifest 的嘗試沿用既有的復原流程。

已發布的一般宿主嘗試若遺失提示檔寫入租約、receipt 租約或兩者，請使用 `--abandon --recover-missing-leases`。沒有這個旗標時，`--abandon` 要求非終止嘗試的兩個租約都存在。這個旗標只改變租約的存在要求，不會放寬上述的擁有者核准與寫入者已停止的確認。

只有在下列前置條件全部成立時，才可使用這個旗標：

- 該嘗試是一般宿主子代理程式嘗試。GAL 會拒絕使用 guarded 協調器 profile 的嘗試，也會在該任務存在協調器狀態時拒絕復原。
- 要求的工作目錄、任務、階段與宿主，與 manifest 身分相符，且提示檔是 manifest 記載的計畫範圍提示檔。
- 該嘗試的 manifest 存在。沒有 manifest 時，請改用上述未發布的復原流程。
- 嘗試記錄仍為 `started`。標準 receipt 與記錄的 receipt 都不存在，同一任務沒有其他未解決的嘗試，且提示檔仍與嘗試快照相符。

GAL 會在變更任何租約或產物之前，拒絕下列組合：

| 組合 | 結果 |
| --- | --- |
| 與 `--close`、`--session`、`--dispatch` 或 tier 選項併用 | 拒絕 |
| 與單次路由選項併用 | 拒絕 |
| 與 `--fix` 併用 | 拒絕 |
| 使用原始 spec 而非計畫範圍提示檔 | 拒絕 |
| 該嘗試沒有既有的 manifest | 拒絕 |
| 協調器擁有的嘗試，或已存在協調器狀態 | 拒絕 |
| 與 `--receipt` 併用 | 拒絕 |
| 與 `--phase finalize-review` 併用 | 拒絕 |
| 沒有 `--abandon` | 拒絕 |

`--close` 因可修正的原因失敗時，例如 session 參照遭拒，嘗試會維持 `started`，兩個租約都會保留。請修正原因後重新執行 `--close`，或以 `--abandon` 復原。只有在確實遺失租約時，才使用 `--recover-missing-leases`。復原成功後，舊嘗試會成為 `abandoned`。復原順序是先關閉或放棄，之後才再次 `OPEN`。在舊嘗試仍持有租約或缺少租約時，不要執行 `OPEN`。

嘗試 ID 只使用小寫字母、數字與底線，例如 `host_<pid>_<nanos>`。原因是協調器會把它當成 Codex `spawn_agent` 的 `task_name` 傳入，而該欄位不接受其他字元。session 參照指向宿主工具回傳的子代理程式。在 Claude Code 中寫成 `claude:<agent-id>`。在 Codex 中寫成 `codex:<agent-path>`，也就是 `spawn_agent` 回傳的路徑，例如 `/root/<task_name>`，或寫成 `codex:<rollout-id>`。關閉步驟會尋找在同一個工作目錄下、`session_meta` 記載該 agent path 或 rollout ID 的 Codex rollout。Codex 子代理程式收到的任務是一則寄給自己 agent path 的 `agent_message`，關閉步驟會接受這則訊息作為嘗試綁定。關閉步驟會把 rollout ID 記為 `session_id`。session 驗證失敗時，關閉步驟會印出具型別的原因，例如 `working directory mismatch` 或 `attempt id absent from user message`，並讓嘗試維持 `started`。

紀錄格式各有不同的版本規則。嘗試記錄保留 `GAL-DISPATCH-LOG v1` 標頭與標準派送記錄欄位。不可變的 JSON manifest 是包含 `state` 與 `sha256` 的封包，manifest 本身沒有獨立的 schema 版本欄位。`state` 記載 `attempt_id`、工作目錄與提示檔路徑、任務、階段、profile、run ID、宿主、模式、spec 路徑與摘要、receipt／記錄／快照路徑、開始時間、模型、effort、tier 與來源、覆寫原因、政策狀態、前置證據參照、失敗歷史、觀察到的模型與 effort，以及提示檔／receipt／記錄／快照／工作目錄的摘要。宿主嘗試的證據合約使用 v1，既有的 v2 驗證不變。供應商的 transcript 與 rollout 格式屬於宿主本機格式，不是穩定的供應商合約，因此無法辨識的宿主格式一律失敗並關閉。

guarded 協調器狀態有自己的 `schema_version`。它的 `host_subagent` 身分記載 checkpoint ID 與 revision、run ID、嘗試 ID、選用的 session 參照，以及最終狀態摘要。具型別的 `resume_host_subagent` 綁定包含 checkpoint ID、預期 revision、run ID、任務、階段、嘗試 ID、session 參照、提示檔摘要、執行綁定摘要，以及選用的 commit。驅動程式只會在 checkpoint 持久化發布後，才送出確切的綁定。legacy 關閉使用 `--close` 與 `--session`，guarded 關閉使用既有的 `--require-codex-stop-v1` JSON 動作。格式錯誤、過期、不完整或尚未解決的嘗試，都不能通過，也不能轉為路由執行。

### 概念

GAL 可將部分管道階段的執行移出對話迴圈，交由另一無頭編碼代理程式 CLI 處理。此機制由 `~/.gal/config/config.json` 的 `executorRouting` 設定驅動。設定鍵結構、`combinations` 登錄清單、退回順序與遠端欄位，請參閱 [configuration.zh-Hant.md](./configuration.zh-Hant.md#執行器路由-executorrouting)。本節僅說明派送本身的行為、診斷與復原。

### 角色表

| 角色 | 群組 | 職責 |
| --- | --- | --- |
| `CODER` | pipeline | 依計畫撰寫實作程式碼。條件允許時應與 `TESTER` 不同 |
| `TESTER` | pipeline | 僅依計畫規格與公開 API 撰寫測試。條件允許時應與 `CODER` 不同 |
| `AUDITOR` | pipeline | 稽核深度效能與安全性。條件允許時應與 `CODER` 不同，且層級不得低於 `CODER` |
| `ARCHITECT` | planning | 對抗式計畫審查，涵蓋取捨、過度設計與潛在錯誤 |
| `ANALYST` | planning | 商業邏輯審查，涵蓋投資報酬率、領域正確性與使用者影響 |
| `DESIGNER` | planning | UX、UI 與開發者體驗審查 |
| `RELEASER` | planning | 釋出流程設計，嚴格唯讀 |
| `RESEARCHER` | research | 由三位平行且彼此獨立盲測的工作者之一調查研究問題（`RESEARCHER#0`、`#1`、`#2`） |

`pipeline` 群組採用無頭派送。`planning` 群組僅為 Codex 原生代理程式投影提供 `model` 與 `effort`，不會執行無頭派送，也不會啟動執行器，並忽略 `timeoutSecs`、`sshTarget` 與 `remoteWorkdir`。`research` 群組為選用項目，最多路由三位工作者中的兩位。

### 執行器轉接器行為

- **opencode** 以 `--agent build` 派送，啟用可寫入代理程式以繞過預設會靜默阻擋寫入的限制，並以 `--auto` 作為權限略過旗標。
- **Copilot** 附加 `--no-custom-instructions` 與 `--disable-builtin-mcps`，避免無頭提示模式超出脈絡額度。此外，對 dispatch 從 `~/.copilot/mcp-config.json` 解析出的每個宿主 MCP server，各附加一個 `--disable-mcp-server <name>`。Copilot Free 嚴格僅支援 `auto`，必須維持 `model: auto`，且僅能在本機執行。

### 安全警告：權限繞過

無頭執行器派送會使用各執行環境的權限選項：Claude Code 與 Antigravity 使用 `--dangerously-skip-permissions`，opencode 使用 `--auto`，Copilot 使用 `--allow-all`。這些選項可能授予本機檔案系統與終端機廣泛存取權。GAL 以 `--dangerously-bypass-approvals-and-sandbox` 啟動 Codex，因此 Codex 子行程同樣在沙盒外執行。Codex 的 Windows 沙盒目前會在執行任何指令之前就失敗，詳見 [setup.zh-Hant.md](./setup.zh-Hant.md#已知問題-codex-windows-沙盒失效)。關於 Codex 模式選取、拒絕復原與回復，請參閱 [setup.zh-Hant.md](./setup.zh-Hant.md#codex-管道執行設定)。

請只在受信任的開發系統與安全儲存庫中啟用執行器路由。請勿對不受信任的原始碼執行自動路由。未驗證的任務合約也不得使用自動路由。雖然代理程式提示禁止執行 `git commit` 或 `git push`，但作業系統控制不會強制此指示。

### 管道執行順序與證據

管道嘗試會使用提示寫入租約，將對同一份權威提示檔的寫入序列化。協調器會先取得此租約，再讀取提示快照並準備可變的階段狀態。接著，它會取得收據租約，直到確認收據置入、終端證據收集與行程清理完成為止。租約會以相反順序釋放。不同提示檔不會共用提示寫入租約。GAL 絕不只依鎖定時間接管遺留租約。復原租約必須驗證擁有者、確認行程樹已終止，並執行授權清理。若無法確認清理，GAL 會保留所有租約與復原產物。

嘗試持有收據租約時，會擷取已驗證的收據位元組與其摘要。階段回寫會直接使用此不可變快照，不會從已釋放的磁碟收據路徑重新讀取。最終關卡會確認磁碟證據符合此擷取快照。

管道關卡只會從目前嘗試評估證據。二進位檔可用性、行程啟動、供應商回應、行程結束狀態、收據驗證與關卡結果都是不同階段。空白日誌、仍在執行的工作者或一段時間沒有活動，都不代表成功或失敗。`PASS` 必須同時滿足管道三項條件與獨立稽核通過。重試必須產生獨立證據，協調器核准不能取代缺少的稽核。

工作流程延續（使用 `from <task>`）與可執行派送（使用明確的階段與任務引數）是不同介面。格式錯誤或過期的延續輸入會在啟動行程前驗證失敗，絕不退回執行初始任務。`stop-at` 等執行界限嚴格屬於工作流程層。工具交還控制權後，協調器會等待原本的主機工作階段，規範見 `gal-pipeline` 技能的 `Headless Executor Dispatch`。

```text
可用性：不存在 -> Missing；觀察到拒絕 -> Denied
  不完整或衝突的查詢 -> Unknown；可用候選 -> 啟動
  -> 供應商回應 -> 終端結果 + 目前收據 -> smoke 結果
  [僅在明確限定的外部比較中使用原生核准]

外層 Codex 權限脈絡 -> 必要時使用原生核准
  -> 驗證輸入 -> 提示寫入租約 -> 不可變提示快照
  -> 收據租約 -> 已啟動證據 -> 啟動子行程
       -> 子行程在 Codex 沙盒外執行
       -> 終端結果 -> 收據置入 -> 最終證據
  -> 確認清理後以相反順序釋放租約
  -> 管道三條件 PASS + 獨立稽核 -> 下一個序列階段

拒絕的要求 -> 真實失敗 + 復原點
未知的清理 -> 保留租約與產物；不自動接管
主機工具交還控制權 -> 等待原本的主機工作階段
  -> 若仍無法確認結束：寫入 Interrupted Phase，保留輸出，不重新派送
```

離線確定性測試是必要管道驗證的基線。選用的即時整合檢查必須在預先授權且可拋棄的環境中明確選擇執行。涵蓋 Desktop 模式選取、使用者登入與即時環境行為的開發者驗收測試，會以獨立證據追蹤。省略的手動或即時檢查標記為 **NOT RUN**，而非 `PASS`，且不會阻擋管道執行或結案。執行這些檢查時，請遵循 [Codex 設定檢查清單](./setup.zh-Hant.md#開發者驗收清單)。

### 遠端執行（SSH 派送通道）

跨機器執行直接在 `executorRouting` 中設定，是已解析路由的屬性，並非另一道獨立指令。無論 `CODER`、`TESTER` 與 `AUDITOR` 解析為本機或遠端叫用，`/gal pipeline` 的行為皆完全相同。

**先決條件**（須直接於遠端機器預先備妥，GAL 不提供任何自動佈建）：

- 目標主機支援免密碼 SSH 存取（`BatchMode=yes`）。互動式密碼或通行密碼提示皆視為連線失敗，並阻擋重試。
- 被路由的代理程式 CLI（`claude`、`codex`、`agy`、`opencode`）必須已於遠端機器安裝並完成登入。`gal` 二進位檔**無須**存在於遠端。
- `remoteWorkdir` 中的 git 儲存庫，在每次派送前皆必須與控制節點簽出的 commit 一致，且工作樹必須乾淨。

**預期行為**：派送透過維持中的 SSH 工作階段同步執行，生命週期與本機派送一致。可變動的實作階段成功完成後，GAL 會將遠端未提交的變更差異取回並套用至控制節點。僅在控制節點本機套用成功後，GAL 才會將遠端簽出重設為乾淨狀態（`git reset --hard && git clean -fd`），嚴禁顛倒執行順序。若本機套用失敗，遠端簽出原樣保留以供除錯檢查。

`remoteWorkdir` 僅能指向 **GAL 專用的簽出目錄**。切勿指向用於日常互動式工作的簽出，因為套用後的清理流程依設計具備破壞性。

**已知限制**：Copilot 不適合遠端路由，因其傳遞 CLI 旗標的方式無法跨 SSH 命令列轉送，此類路由將觸發明確錯誤中斷而非靜默降級。Windows 遠端目標不受支援，因其組合之指令需要 POSIX 登入 shell。系統不具備斷線續存機制，SSH 連線一旦中斷，派送即宣告失敗，不自動重新連線亦不重試。遠端通道採單次派送、人工重新同步的模式：控制節點的 HEAD 於每次任務提交後前進，遠端簽出則停留在前次同步點，同一次執行中較晚的遠端派送將觸發保護機制而中斷，直到簽出經手動重新同步為止。

### 被派送工作者的邊界

`/gal pipeline` 將任務階段派送給無頭執行器時，次要編碼代理程式的角色為工作者，而非協調器。為避免被派送的工作者將儲存庫層級指示（例如具名工作流程遵守規則或協調器關卡要求）誤當成控制管道的指令執行，GAL 運用兩道互補機制建立角色隔離。

第一道為任務規格邊界。每份算繪出的任務規格皆內嵌 `## Dispatched Worker Boundary` 區塊，置於中繼資料分隔線後、`## Task Goal` 之前。此區塊將工作者定界為單一範圍的階段執行器而非協調器，明確禁止叫用任何 `gal` 子指令（包含 `gal pipeline-preflight`、`gal pipeline-handback-check`、`gal boundary-check`、`gal pipeline-converge-check` 與 `gal pipeline`），因為各項必要的管道關卡皆由協調器掌握且已獲滿足，同時明確禁止載入或執行任何工作流程 `SKILL.md`。此區塊會覆寫任何要求代理程式執行協調器工作流程的儲存庫層級指示或技能指示。被派送的工作者僅能遵循限定範圍的任務目標、檔案允許清單，以及內嵌的 `## Agent Contract`。

第二道為專案指示隔離。依執行器 CLI 特性，儲存庫層級指示檔案（`AGENTS.md` 或 `CLAUDE.md`）可能於啟動時自動載入模型的指示脈絡中。在支援的執行環境中，GAL 派送轉接器會傳入抑制專案指示注入的旗標，確保自成一體的任務規格能獨立主導執行內容。

| 執行器 | 曝露狀態 | 抑制機制 | 驗證版本 | 隔離行為 |
| --- | --- | --- | --- | --- |
| **codex** | 曝露（`AGENTS.md`） | `-c project_doc_max_bytes=0` | codex-cli 0.149.1 | 無條件傳入 `-c project_doc_max_bytes=0` 抑制儲存庫層級的 `AGENTS.md`，全域 `~/.codex/AGENTS.md` 層依然生效 |
| **copilot** | 曝露 | `--no-custom-instructions`、`--disable-builtin-mcps`、`--disable-mcp-server <name>` | Copilot CLI | 附加旗標停用自訂指示、內建 MCP 與解析出的宿主 MCP server，維持提示模式自成一體 |
| **claude** | 曝露（`CLAUDE.md`） | `--setting-sources user` | Claude Code 2.1.251 | 無條件傳入 `--setting-sources user` 抑制儲存庫層級的 `CLAUDE.md` 與專案設定，保留使用者設定 |
| **opencode** | `NotRun` | 無 | opencode 1.18.25 | 曝露探測於測試期間遭遇供應商逾時，轉接器不套用任何抑制。此結果視為未定論，而非未曝露 |

## 派送紀錄與診斷

每次派送皆會留下**兩份**持久紀錄，依任務目標建立。

若主機工具在派送結束前先交還控制權，協調器會等待原本的主機工作階段結束。若仍無法確認派送行程已結束，協調器會記錄 `Interrupted Phase`，保留現有輸出，且不會重新派送。相關規範見 `gal-pipeline` 技能的 `Headless Executor Dispatch`。

### 第一層：GAL 執行器日誌

此為一致格式的稽核軌跡，涵蓋五大工具。每次執行記錄存放於 `.dev/pipeline/<plan-slug>/<task>/`，直接派送則存放於 `.dev/pipeline/<yyyymmdd>/test-direct/`。檔名格式為 `<timestamp>-<attempt>-<task>-<phase>-<executor>.log`。標頭記錄終端狀態、結束碼、實際使用的模型、git 分支與 HEAD，以及供應商的 `session_id`。`---STDOUT---` 區塊完整收錄供應商的事件串流，涵蓋代理程式訊息、指令執行、檔案修改與權杖消耗。欲稽核執行器的實際操作請查閱此日誌。供應商本機的對話紀錄僅供參考，此日誌才是儲存庫正式採納的憑據。

日誌標頭將派送結果分類為下列終端狀態：

| 終端狀態 | 意義 |
| --- | --- |
| `completed` | 行程以 0 結束，確認取得收據，且工作樹具備預期變更 |
| `no-receipt` | 行程以 0 結束，但預期的收據檔案不存在、內容為空，或無法確認 |
| `workdir-escape` | 僅供歷史日誌詞彙與比對完整性保留，正式派送路徑不會產生 |
| `no-writeback` | 行程以 0 結束並回傳收據，但指派之 git 工作樹經比對顯示零更動 |
| `timeout` | 行程因超過設定之逾時上限而遭終止 |
| `timeout-no-output` | 尚未產生任何輸出即因行程樹逾時而遭終止。此為相容性狀態標記，單憑輸出無法斷定成因 |
| `timeout-midrun` | 產生部分輸出後因行程樹逾時而遭終止。此為相容性狀態標記 |
| `disconnected-partial` | 行程以非零狀態碼結束離開 |
| `unavailable` | 於 `PATH` 中找不到被路由的執行器 CLI 二進位檔 |

此表列出執行器派送的終端狀態。宿主子代理程式嘗試寫入相同的記錄標頭，並使用自己的終端狀態：`completed`、`no-writeback`、`host-session-invalid`、`lease-owner-mismatch`、`lease-missing`、`identity-mismatch`、`terminal-replay`、`placement-failed` 與 `model-tier-mismatch`。`started` 僅為啟動前的嘗試標記，非終端狀態。

`no-writeback` 具備四項操作邊界：

- **階段範圍**：`no-writeback` 嚴格僅適用於 `implement` 階段。排除 `audit` 與 `test`，因這兩個階段合約要求的產出全數存放於 `.dev/pipeline/` 下受 gitignore 忽略的收據檔案中，git 工作樹快照無法偵測該處檔案。
- **同旗標邊界**：受追蹤或未受追蹤的檔案於派送前後若維持相同之 `git status --porcelain` 狀態（例如原已修改的檔案），改採 SHA-256 內容摘要比對偵測變更，避免將實質交付誤判為 `no-writeback`。
- **gitignore 寫入邊界**：若某階段的變更全數落於受 gitignore 忽略的路徑，即便執行器確實完成寫入，仍回報 `no-writeback`，因工作樹狀態快照僅追蹤儲存庫變更，不考量被忽略的路徑。
- **交付合約耦合**：此分類器緊扣當前階段的交付合約，`scaffold` 與 `implement` 經由受追蹤的儲存庫檔案交付，`audit` 與 `test` 則經由收據交付。若任一階段調整交付方式，必須重新審視此分類邏輯。

### 判讀 `contract` 與 `contract_source` 欄位

由提示檔或來源計畫建立的管道派送，會在 `Dispatch:` 標記行以及執行器日誌的啟動標頭與終端標頭上，附加 `contract=<控制節點絕對路徑> contract_source=workdir|ancestor|exe-side|embedded`。三個位置記載的是同一組耦合值，任一處皆能反映執行器實際執行哪一份代理程式合約及其來源出處。`contract_source=workdir` 或 `ancestor` 代表合約來自本機 GAL 簽出，行為看似過期時應優先檢查該處簽出。`exe-side` 代表封裝二進位檔隨附的副本。`embedded` 代表於 `~/.gal/embedded-src` 具體化之備援副本。原始 `gal dispatch` 與原始任務規格形式之 `gal pipeline` 完全不帶此類欄位，未顯示屬於預期行為，非屬瑕疵。

### 判讀具出處防護的 `effort` 欄位

僅具備出處之管道派送方含有此欄位。該次執行的每筆成功或降級標記，皆會在 `contract` 與 `contract_source` 字尾前附帶經過淨化的 `effort=<值|(default)>` 欄位。該值於路由解析後計算一次，後續整輪維持不變。原始派送、直接派送，以及 `no-routing` 降級（未解析出路由，因而無出處資訊），一律不帶 `effort` 欄位，其標記與加入 `effort` 前之格式維持逐位元組相同。當路由產生 `OFFLOAD` 區塊時，`gal dispatch-script` 會一併預先算繪 `REPORT_LINE` 欄位（`Dispatched: <phase[ (fix)]> <T-NN> - <ROLE> as <executor>, model <model>, effort <effort>`），供協調器於各派送點原樣宣告一次。

### 第二層：供應商原生工作階段續行

日誌標頭記錄可供續行之 `session_id`。利用此識別碼可在供應商的原生介面中接續對話。各工具指令有所不同：

| 執行器 | 原生檢視／續行指令 | 無頭工作階段的預設可見性 |
| --- | --- | --- |
| **claude** | `claude --resume <session_id>` | 列出顯示 |
| **codex** | `codex resume <uuid>`（UUID 會略過篩選） | **隱藏**，須加上 `codex resume --include-non-interactive` 方會出現於選擇器，加上 `--all` 可停用工作目錄篩選 |
| **opencode** | `opencode run -s <session_id>` 續行、`opencode export <session_id>` 匯出 JSON、`opencode session list` 瀏覽 | 列出顯示 |
| **copilot** | `copilot --resume=<session_id>` | 存放於 `~/.copilot/session-store.db`，僅能依 ID 續行，無公開列表指令 |
| **agy** | `agy --conversation <uuid>` | 存放於 `~/.gemini/antigravity-cli/brain/<uuid>/`，無列表子指令，僅能依 ID 瀏覽 |

**通用原則**：欲稽核派送請查閱第一層執行器日誌，欲接續操作請使用第二層指令返回原生工具。Codex 預設隱藏無頭工作階段為其原生行為，並非 GAL 的設定所致。

### 執行器自我測試

`gal doctor --executor-smoke` 循實際管道任務完全相同的無頭派送路徑，逐一測試 `codex`、`claude`、`copilot`、`agy` 與 `opencode` 五大 CLI。它使用合成的路由檔執行，與正式之 `config.json#executorRouting` 隔離，僅執行寫出一行收據的最小任務。測試結果持久保存於受 gitignore 忽略的時間戳目錄中，預設路徑為 `.dev/pipeline/<yyyymmdd>/test-executor-smoke-<HHMMSS>Z/local/`，內容涵蓋 JSON 報告、供閱讀的表格，以及各代理程式的日誌與收據。安裝與叫用方式請參閱 [setup.zh-Hant.md](./setup.zh-Hant.md#執行診斷-gal-doctor)。

| 狀態 | 意義 |
| --- | --- |
| `PASS` | 實際派送完成，且收據通過驗證 |
| `NOT_INSTALLED` | 已確認目前派送環境找不到該 CLI。查詢被拒或無法判定時，不會回報為未安裝。請安裝該 CLI，並確認它位於 `PATH` 上 |
| `NOT_AUTHENTICATED` | 確認未登入，請執行該工具的登入指令 |
| `ACCESS_DENIED` | 存取執行器啟動路徑時遭拒，不會啟動供應端。請檢查執行檔權限與相關政策 |
| `AVAILABILITY_UNKNOWN` | 無法解析執行器啟動路徑，不會啟動供應端。請檢查設定的執行檔路徑 |
| `AUTH_UNKNOWN` | 就緒狀態無法確認，將嘗試一次有界叫用並回報實際結果。單次搜尋或查詢失敗不代表未安裝 |
| `UNSUPPORTED` | `--executor` 名稱不在五大受支援代理程式中，絕不派送 |
| `CONFIG_ERROR` | 派送前即發現問題（常見於不安全的 `--report-dir`），於寫入前即行攔截 |
| `CALL_FAILED` | 執行器以非零結束碼離開，請檢查該次執行的執行器日誌 |
| `NO_RECEIPT` | 執行器以 0 結束卻未產生收據。結束碼 0 單獨存在時不代表成功 |
| `TIMEOUT` | 超過有界逾時時間。若工具本身執行較慢可放寬 `--timeout`，否則應檢查是否卡在互動式提示 |

遠端自我測試使用 `--transport ssh --ssh-target <目標> --remote-workdir <專用簽出>`，報告結構與狀態代碼維持不變，僅傳輸方式不同。安裝與驗證探測一律直接在**遠端機器上**執行，無法由控制節點推論。報告輸出至 `.dev/pipeline/<yyyymmdd>/test-executor-smoke-<HHMMSS>Z/ssh/`。`--remote-workdir` 為必填參數，且必須指向與控制節點 git HEAD 一致且狀態乾淨的 GAL 專用簽出。

| 遠端專屬狀態 | 意義 | 處理方式 |
| --- | --- | --- |
| `SSH_UNREACHABLE` | 無法建立非互動式 SSH 工作階段，此項目於任何執行器探測前優先檢查 | 檢查目標主機連線、網路與金鑰認證 |
| `REMOTE_GUARD_FAILED` | 遠端工作目錄不存在、不安全、不乾淨，或未對齊控制節點 HEAD | 將專用遠端簽出重新同步至控制節點 HEAD 並清理乾淨 |
| `REMOTE_FETCH_FAILED` | 遠端行程或已完成，但取回收據失敗 | 檢查該次執行的執行器日誌與遠端收據路徑 |

遠端 Copilot 依其遠端限制回報 `UNSUPPORTED`，此狀態不視為通過，亦不會被略過。`PASS` 嚴格要求終端完成**且**成功取回非空的收據。

若省略 `--strict` 參數且執行完成，無論各列狀態為何都以狀態碼 0 離開。使用 `--strict` 時，任一列狀態不是 `PASS` 即以狀態碼 1 離開。設定錯誤會在派送前以狀態碼 1 離開，例如不支援的 `--transport`，或 `ssh` 傳輸缺少 `--ssh-target` 或 `--remote-workdir`。報告本身才是唯一的真實依據，結束碼並非絕對標準。

## 用量報告與評估

執行結束後，使用以下指令檢視用量。合約是 [`usage-accounting.md`](../../../plugins/gal-core/conventions/usage-accounting.md)。

```text
gal usage collect --run <run-id> [--binding <path>] [--rates <path>]
gal usage report --run <run-id> [--snapshot <snapshot-id>] [--assessment <assessment-id>] [--json]
gal usage assess --run <run-id> --snapshot <snapshot-id> --input <path>
```

### 收集並報告一次執行

1. 執行 `gal usage collect --run <run-id>`。preflight 曾以 `--host-session` 記錄協調者綁定時，不需要綁定檔。否則請以 `--binding` 傳入該次執行的綁定檔。只有在擁有者提供費率集時，才加上 `--rates`。
2. 執行 `gal usage report --run <run-id>` 讀取報告。未指定 `--snapshot` 時，報告會使用最新且有效的事實快照，以及最新一個指名該快照的評估。
3. 工具需要報告時，加上 `--json`。標準輸出只會有一份 JSON 文件，診斷訊息則輸出到標準錯誤。
4. 最後一輪的結果可觀測後，再次執行 `gal usage collect`。新的收集會建立新快照，先前的快照不會改變。

文字報告與 JSON 報告都包含一個協調者項目。它會指出已綁定的工作階段，或說明協調者無法取得的原因。獨立執行的 `gal dispatch` 會把用量記錄在執行 ID `standalone-<attempt-id>` 之下，並將該執行 ID 輸出到標準錯誤。

報告絕不會收集證據，也絕不會更新配額。會計部分或無法取得的報告以結束碼 0 離開。選擇無效時，以結束碼 64 離開。儲存或完整性失敗時，以非零結束碼離開。派送的結束碼絕不會為了顯示記帳覆蓋率而改變。

### 失敗與續跑的嘗試

失敗的嘗試會保留其用量。續跑會建立新的嘗試。任務總計會加總每個嘗試已知的用量。

| 嘗試 | 結果 | 單位 |
| --- | --- | --- |
| 1 | 失敗 | 100 |
| 2（續跑） | 成功 | 60 |
| 任務總計 | | 160 |

每個嘗試都保留各自的結果判定。總計不會改變任何一個嘗試的結果。

### 包含子項的父層總計

父工作階段回報的總計可能包含子工作階段。報告只會將子工作階段計算一次。在調和用的測試資料中，父工作階段回報 200 個輸出單位，子工作階段的 60 單位包含在其中。任務總計為 200。若重複計算子工作階段，總計會變成 260。

### 未知成本

若費率集沒有對應觀測模型、計費模式與單位的費率，估算會是未知。報告會保留原因，且不會顯示為零。供應商回報的金額與任何已確認的收費會分開顯示，兩者都不會併入估算。

以下狀態只是範例，實際標籤文字依報告而定。

```text
estimate: unknown (no rate for provider codex, model gpt-x, billing mode standard, unit per_million_tokens)
```

### 配額報告範例

配額列會顯示在帳戶容量區段。它們絕不會加入任務總計。以下範例說明報告如何標示每種狀態。原因文字與時間戳記取自報告測試，版面經過簡化。

| 情況 | 報告顯示的內容 |
| --- | --- |
| 缺少視窗 | 該視窗顯示為未知，並附上原因，例如 `provider sent no five-hour window`。報告絕不會把缺少的視窗視為零或無上限。 |
| 共用帳戶參照 | 兩個嘗試回傳同一個配額參照時，只顯示一次，並連結兩個嘗試。此參照在任一嘗試中都不算成本。 |
| 過時或未知的時間 | 缺少供應商觀測時間時，顯示 `observed_at_unix_ms: not recorded`，並另行顯示收集時間，例如 `collected_at_unix_ms: 1800000200000`。新鮮度維持未知。 |
| 不支援的來源 | 該列顯示供應商身分與已記錄的缺口。GitHub Copilot CLI 的缺口固定於已測試的 CLI 1.0.98。 |

重新整理失敗時，會保留先前的值。紀錄會將取得狀態標示為失敗，並保留原本的觀測時間。歷史報告會使用已儲存的參照，絕不查詢目前的配額。

### 回溯評估

評估會對既有快照中的貢獻進行分類，絕不會改變該快照。輸入是一個 JSON 物件，只能包含以下欄位：`useful_work_rule`、`author`、`session_id`、`model`、`supersedes`、`assignments` 與 `residuals`。CLI 會綁定快照及其摘要。

```json
{
  "useful_work_rule": "accepted when the run kept the change, support when it informed the kept change",
  "author": "orchestrator",
  "session_id": "review-session-1",
  "model": "claude-haiku-5-5",
  "supersedes": null,
  "assignments": [
    {
      "contribution_id": "obs-child/output",
      "outcome": "accepted",
      "reason": "the child attempt produced the kept change",
      "evidence": ["child-session-diff"]
    }
  ],
  "residuals": [
    {
      "parent_contribution_id": "obs-parent/output",
      "covered_contribution_ids": ["obs-child/output"],
      "outcome": "support",
      "reason": "the parent's own turns explored the change",
      "evidence": ["parent-session-log"]
    }
  ]
}
```

```text
gal usage assess --run run-a --snapshot snap-a --input assessment.json
```

- 輸入若含有價格、權杖數、總計、配額欄位或其他欄位，會以結束碼 64 失敗。
- 明確指定的評估若指向不同快照，會以不符診斷失敗。
- 父層殘差會涵蓋子項貢獻，不會再次加計子項的單位。

## Pipeline 復原

### 從落地關卡失敗中復原

請先執行 `gal finalize-check`，並檢視每一行輸出。完整模式依序檢查 `authoritative-command`、`naming-gate`、`sync-idempotency`、`finalize-mode`、`project-source-doc-existence`、`project-md-bound`、`state-bound`、`contract-roster-parity`、`doc-link-resolution` 與 `working-tree-clean`。根目錄有 `plugins/gal-core/` 時共十項，沒有時共八項，省略 `contract-roster-parity` 與 `doc-link-resolution`。`pass` 與 `advisory` 不會阻擋收據。`fail` 與 `not-run` 會阻擋。完整模式的 finalize 失敗會依 owner 路徑處理並停止。finalize 唯一可執行的格式復原，限於新鮮且繫結的 `hygiene-only` 收據，且所有失敗或未執行項目皆為符合條件的 `format`。復原共用 invocation 的兩輪上限，並要求重新執行後取得新鮮且驗證通過的收據。有限索引的衛生與修復規則以[`.dev` 發現事項處理規範](../../../plugins/gal-core/conventions/token-budget.md#dev-findings-hygiene-and-integrity)為準。

`sync-idempotency` 驗證唯讀候選算繪在兩次計算之間是否維持確定性，並不將轉接器套用至磁碟。候選內容與磁碟內容的差異僅視為磁碟漂移回報，不致使此關卡判定失敗。

僅有 `authoritative-command` 行記載結束狀態或啟動錯誤。最後的 `working-tree-clean` 行記載結束狀態、未清理條目計數與狀態輸出大小。其餘每一行皆僅記載摘要。

衛生專用收據驗證八項：`project-source-doc-existence`、`state-bound`、`project-md-bound`、`durable-layer-commit`、`finalize-review-shape`、`contract-roster-parity`、`doc-link-resolution` 與 `working-tree-clean`。沒有根目錄 `plugins/gal-core/` 時共六項，省略 `contract-roster-parity` 與 `doc-link-resolution`。此收據確認工作樹乾淨，且 `### Finalize Review <date>` 表格結構正確。`project-source-doc-existence`、`state-bound` 與 `project-md-bound` 的有限索引衛生發現屬於 `advisory`，不會阻擋收據。GAL 在適用關卡前正規化並修復 `.dev/project.md` 與 `.dev/state.md`，再重跑同一項檢查一次。若發現仍存在，GAL 會依執行中的計畫 slug，在 `.dev/state.md` 新增或更新一筆 `Hygiene debt:` 列，並在交接與落地報告中列出；複檢成功後移除此列。`fail`、`not-run` 與缺少佐證仍會阻擋。規則詳見[單一權威規範](../../../plugins/gal-core/conventions/token-budget.md#dev-findings-hygiene-and-integrity)。

每次對非空選擇測試新 HEAD 的關卡執行，就是一個測試回合。回合帳本是 Git common directory 下的 `gal/finalize-rounds/<plan-scope-key>.json`，範圍模式與全套件模式共用。重新啟動、`gal pipeline-clean`、刪除 `.dev/pipeline/` 或移除 worktree 都不會重設回合計數。中斷的執行不留紀錄。新 HEAD 的選擇為空時不新增回合。

同一個分支所包含的計畫，都是該分支的成員。成員包括目標計畫，以及 HEAD tree 中該分支變更過、且與整合分支最新提交不同的其他每個 `.dev/plans/*.prompt.md`。成員由 Git 決定，計畫不宣告成員。有兩個以上成員時，它們共用一個帳本 `gal/finalize-rounds/shared/<hex>.json` 與同一個三回合上限。第 1 回合選取分支 diff 與每個成員 `Acceptance` 命令的聯集，共用帳本把每個成員的審查分開保存。只有一個計畫的分支仍使用 `gal/finalize-rounds/<plan-scope-key>.json`。分支有兩個以上成員時，任何成員的 `<scope>.json` 帳本都會讓關卡以 `BLOCKER finalize-rounds-ledger-invalid` 停止，不論它由哪個版本的 gal 寫入。0.3.7 之前的 gal 會為每個計畫寫入這種帳本。共用帳本的計畫清單與目前成員不同，且列出其中至少一個成員時，關卡同樣停止。擁有者要刪除訊息指名的帳本。共用帳本一旦損壞，儲存庫中每個計畫的關卡都會被擋下，直到擁有者刪除該帳本為止。

每個成員的 finalize 審查會略過其他成員的提交，審查規格的 `Excluded member commits:` 行會列出這些提交。成員的提交不經合併進入整合分支時，例如以 cherry-pick 或合成單一提交的方式，合併基準不變，所以過期的排除清單可能被接受。不是註記的提交若被交叉合併，不會被偵測為交錯歷程，但兩個成員都會審查該提交。

- 第 1 回合依[落地](#落地哪些內容併入主線哪些被刪除)所述選擇測試。
- 第 2 與第 3 回合只選上一回合的失敗項目，加上修復差異影響的測試。這兩個回合絕不改跑全套件，`GAL_FINALIZE_FULL_SUITE` 沒有作用。引擎無法判定變更的 trait method 影響哪些測試時，該回合執行候選測試，收據與帳本記錄原因。影響範圍涵蓋所有單元時，兩者都寫明原因。
- 先前失敗的案例被修復刪除時，該回合失敗。先前沒有測試單元的問題，只要引擎仍回報就維持失敗。
- 在同一 HEAD 上，工具鏈身分與全套件要求都相同時，關卡重播記錄的測試結果，不啟動任何測試單元，也不新增回合。非測試命令照常再執行。
- 在同一 HEAD 上，工具鏈身分改變時，原地重跑最後一個回合。最後一個回合是第 1 回合且當時未要求全套件時，設定 `GAL_FINALIZE_FULL_SUITE=1` 也會原地重跑該回合。此變數的其他變化不會重跑任何回合。重跑未選到的先前失敗仍留在該回合。
- 最後一個回合是在關卡 HEAD 執行時，整合分支合併步驟原地更新該回合並記錄合併後的 HEAD。關卡沒有記錄回合且合併選擇非空時，該步驟在相同上限下開新回合。以相同的關卡 HEAD 與合併後 HEAD 重複執行合併步驟時，重播其結果。

下列三個 blocker 在任何測試單元啟動前停止執行，finalize 停下等待人工介入：

- `BLOCKER finalize-rounds-ledger-invalid`：帳本無法讀取或解析，或最後一個回合的 HEAD 不是目前 HEAD 的祖先，例如 amend 之後。關卡不會從第 1 回合重新開始。合併整合分支後，先前的 HEAD 仍是祖先。
- `BLOCKER finalize-rounds-exhausted`：帳本已有三個回合且需要第四回合，原因是第 3 回合仍有失敗，或新 HEAD 的選擇非空。全部通過的回合也計入。第 3 回合有失敗且仍在同一 HEAD 時，除非工具鏈身分改變，關卡回報此 blocker 而不重播。訊息列出剩餘失敗或註明沒有剩餘失敗，並附上帳本路徑。
- `BLOCKER finalize-multi-plan-invalid`：分支有兩個以上計畫，其中也計入檢查拒絕的 prompt，且其中一個無法與其他計畫一起 finalize。可能的原因有：成員有未勾選的任務、prompt 無法讀取或沒有 scope key、兩個 prompt 推導出相同的 scope key、整合分支不同、沒有帶註記的已勾選任務行、註記提交無法解析或不是 HEAD 的祖先、檢查期間有 git 命令失敗，以及歷程交錯。一個成員有整合分支最新提交無法到達的未落地註記提交，且該提交等於另一個成員的註記提交或為其祖先時，歷程就是交錯的。訊息指名相關計畫並說明修正方式。歷程交錯時，先把一個計畫合併進整合分支，再把整合分支合併進功能分支。分支新建的計畫 prompt 也會成為成員，其未勾選的任務會擋住關卡。只有一個計畫的分支若變更了沒有 scope key 的 prompt，也會停止。選取會讀取每個成員的 `Acceptance`，所以一個成員的 prompt 無法讀取，就會擋住每個成員的關卡。`Acceptance` 解析錯誤則以 `BLOCKER finalize-test-selection-unavailable` 到達關卡，並指名該計畫。

對兩個帳本 blocker 而言，人工介入指擁有者刪除訊息中指名的帳本檔，下一次執行從第 1 回合開始。代理程式不得刪除回合帳本。

`BLOCKER finalize-landing-stale` 來自整合分支合併之前的 landing-ready 檢查，而不是來自關卡。該檢查的說明見[落地](#落地哪些內容併入主線哪些被刪除)。

關卡失敗須依層級分流處理：

- 權威指令失敗、工具故障或工作樹不乾淨時，須另開立補救計畫處理，切勿於落地流程中順帶修改。
- 即使其他路徑也處於未合併狀態，`gal state-merge` 仍可合併 `.dev/state.md` 中支援且互不重疊的位置，並保留其他未合併路徑不變。權限敏感檔案衝突、同一位置衝突、未支援的狀態位置衝突，以及其他路徑的衝突仍屬完整性問題，會停止流程。
- `### Finalize Review <date>` 表格若出現空白或無效儲存格，將導致衛生專用收據的 `finalize-review-shape` 判定失敗。請重新執行審查流程以產出格式合規的表格，再行複檢衛生專用收據。
- 工作流程狀態若非 `DONE` 且確實尚有未經檢查的工作，應返回 `/gal pipeline` 繼續推進。
- 工作流程狀態雖為 `DONE`，卻同時伴隨未檢查或互相矛盾的狀態，此屬終端損毀。請立即停止並寫出必要的人工作業交接筆記。

未通過的落地關卡絕不授權任何自動修復、提交或竄改佐證。

終端復原僅能在已提交之狀態確認乾淨後方可執行，固定步驟如下：首先執行 `gal.exe pipeline-preflight --terminal-reverify <execution-prompt-path>`。在 terminal-reverify 收據通過的前提下，ORCHESTRATOR 於同一行程內執行目標回推驗證。最後依序執行 `gal.exe pipeline-handback-check <execution-prompt-path>` 與 `gal.exe finalize-check <execution-prompt-path>`。

### 工作樹的執行環境交接

`stable PATH shim` 是由 `package-manager` 提供的入口。它會從命令啟動的目錄解析工作樹根目錄，並在信任執行環境狀態前，先交接給該根目錄對應的執行檔。根目錄是最近一個屬於 GAL 原始程式碼簽出的上層目錄。找不到時改用 git 頂層目錄，仍找不到時則使用啟動目錄。因此，從任何子目錄啟動的命令，都會與從根目錄啟動的命令使用相同的繫結。解析出的執行檔根目錄必須明確指定。`explicit-root` 是來源驗收執行唯一可寫入的位置。協調器繫結是受保護執行的唯一持久權威。繫結缺失或不可信時，操作會停止。繫結與收據以同一種正規化形式記錄路徑：移除 Windows 的 verbatim 前置字元 `\\?\`，並使用 `/` 作為分隔字元。

工作樹沒有有效繫結時，shim 會傳回包含 `execution_binding_sha256` 的交接資料。這是交接資料或收據會攜帶的摘要。協調器會先驗證交接資料與明確指定的執行檔根目錄，再對工作樹執行 `safe rebind`。若嘗試仍在執行、檢查點尚未使用，或投影交易尚未完成，`safe rebind` 會遭拒。重新繫結成功後會發布新的不可變世代，並保留先前世代及其證據。

接受閘門收據前，請確認收據摘要同時符合已儲存的檢查點與目前繫結。任一摘要不符時，請停止並先處理繫結。復原工作樹時，不要重新安裝 GAL，也不要刪除共用安裝狀態。

共用 shim 只會透過套件管理器的釋出版本變更。來源更新使用不可變世代與安全重新繫結，不必替換共用 shim。

只有透過繫結的執行檔執行 `gal doctor --verify-receipt <receipt> --expect-scope <standalone|coordinator:<plan-scope>>` 並通過後，才能信任關卡收據。若收據摘要與已儲存的檢查點或目前繫結不符，請立即停止。此時不可信任收據，也不可重新執行關卡。

```text
stable shim -> explicit executable root -> coordinator binding
     |                                  |
     +-> digest handback -> validate ---+
                                   | valid
                                   v
                           safe rebind -> immutable generation
                                   | unsafe
                                   v
                               hard stop
gate receipt -> checkpoint digest + binding digest -> accept or stop
```

### 從收據租約失敗中復原

收據租約的用途是避免兩次 GAL 派送對同一個確定性收據路徑產生衝突。看到 `reason=receipt-preparation-failed` 或 `reason=remote-receipt-freshness-failed` 時，請將其視為可能有活躍中或殘留的租約，切勿當作可大範圍刪除收據的授權。

請由 stderr 檢視確切的本機鎖定檔案路徑 `.dev/pipeline/.locks/<hash>.lock`。遠端新鮮度檢查的 stderr 會附帶 `lock=.dev/pipeline/.locks/<hash>.lockdir`，其中的 `owner` 檔案才是清理的依據。刪除前，請務必先獨立確認無任何對應的 GAL 或 SSH 執行器仍在運作，尤其在剛發生逾時或等待 I/O 錯誤之後更須確認，因這兩種結果本身無法證明行程已終止。確認完畢後，僅移除該具名的鎖定檔案，或具名的遠端 `owner` 檔案與其清空後的鎖定目錄。**絕對不可刪除整個 `.locks/` 目錄。**

各失敗原因的意義如下：

| 原因標記 | 意義 |
| --- | --- |
| `remote-receipt-fetch-failed` | 執行後的來源不存在、內容為空、為符號連結、非一般檔案，或無法取回 |
| `remote-receipt-fetch-timeout` | 有界取回作業逾時 |
| `remote-receipt-fetch-read-failed` | 管道讀取錯誤導致僅存部分 stdout，GAL 拒絕信任該內容 |
| `remote-receipt-fetch-too-large` | 輔助程式已讀畢來源，但拒絕保留超過 1 MiB 上限之 stdout 內容，stderr 附帶相同上限值 |
| `receipt-lease-cleanup-failed` | 受檢的本機鎖定於正常或提前返回路徑移除失敗。請依 stderr 提供的確切路徑處理，並維持降級結果 |
| `remote-receipt-lease-cleanup-failed` 或 `-timeout` | owner 標記清理未獲確認，因此鎖定刻意維持 fail-closed（預設阻擋），即便執行器本身已失敗亦然 |
| `remote-receipt-lease-cleanup-timeout-unconfirmed` 或 `remote-receipt-lease-cleanup-failed-unconfirmed` | owner 標記清理逾時或失敗，且本機輔助 SSH 行程的結束未獲確認 |
| `remote-receipt-fetch-timeout-unconfirmed` 或 `remote-receipt-fetch-failed-unconfirmed` | receipt 取回逾時或失敗，且本機輔助 SSH 行程的結束未獲確認 |
| `remote-receipt-freshness-failed` | 遠端 receipt 未通過新鮮度檢查 |

原因標記若以 `-unconfirmed` 結尾，代表本機輔助 SSH 行程未給出確認的結束證據，因此受上限保護的管道讀取將不予採納。當清理失敗伴隨主要防護或日誌失敗時，標記會以 `+` 將原因標記串聯，或於錯誤文字中同時指名兩者，兩邊皆須追查。執行器本身的結束碼 73 即為 73，除非出現包裝層專屬的新鮮度哨兵標記，否則不視為新鮮度失敗。

### 從階段回寫失敗中復原

對於範圍內的派送（任何提示檔上的 `audit`，以及未帶標記的提示檔上的 `test`），終端狀態 `completed`（結束碼 0）**僅代表收據已送達** `<task>-<phase>.receipt.md`，並不代表該階段已完成，亦不代表提示內容已被置入。提示置入由 `gal` 控制節點掌握，它於派送完成後執行一道 fail-closed（預設阻擋）的語意回寫關卡。

管道繫結的測試與稽核收據，第一行必須是 `### [T-NN] YYYY-MM-DD`。執行器不得在該標題前加入中繼資料或其他前言。控制節點遇到中繼資料優先的收據時，會拒絕收據且不修改執行提示檔。有效測試收據會置於 `## Test Results` 下，有效稽核收據會置於 `## Review Results` 下。

驗證器會先去除欄位行開頭的空白與可選的 `- `。欄位可使用 `Key:`、`**Key:**` 或 `**Key**:`，欄位名稱不區分大小寫，但必須完全相符。TEST 收據必須且只能有一個 `Verdict` 欄位。值為 `PASS` 時可能通過；值為 `FAIL`、`BLOCKED`、其他值，或欄位缺漏或重複時都會失敗。AUDIT 收據必須且只能有一個 `<!-- AUDIT_REVIEW: CLEAR -->` 或 `<!-- AUDIT_REVIEW: FINDINGS-OPEN -->` 標記。只有 `CLEAR` 可能通過。`blocking`、`reject` 或 `approve` 等敘述文字不會決定 AUDIT 判定。

TESTER 的 red-proof 測試與隔離檢出目錄必須放在 `.dev/pipeline/<plan-slug>/<task>/red-proof/`。收據中的測試路徑也必須指向該目錄。

TEST 或 AUDIT 結束時，派送器會比較階段執行前後的 workdir 變更路徑集合，並排除 `.dev/pipeline/` 與 workdir 內的執行提示檔。任何路徑變更或無法取得指紋，都會使階段以 `workdir-changed` 結束，且不能通過。在 `legacy_interactive` 模式中，協調者可使用一次 2d 邊界修復回合，將列出的路徑還原至 `HEAD`，再重新派送同一階段一次。Host-subagent 與 guarded 模式沒有修復回合，必須交由 `Human Handback — boundary-scope-decision` 處理。

implement 派送會在 attempt log 記錄 `workdir_dirty_at_dispatch`。workdir 乾淨時值為 `[]`，否則為變更路徑的 JSON 陣列。超過大小上限時值為 `truncated`，快照遺失時值為 `unavailable`。只有每個超出允許清單的路徑都未出現在記錄清單中，且值不是 `truncated` 或 `unavailable`，2d 邊界修復才符合資格。

**可觀察之失敗徵象**：當酬載驗證或算繪失敗時，`gal` 會對 stderr 輸出 `phase-writeback semantic failure for task <T-NN>`，並於管道迴圈日誌附加一筆結構化錯誤紀錄，隨後以非零結束碼離開，同時確保磁碟上的執行提示檔維持逐位元組不變。此機制稱為**提示檔不變性保證**。

範圍與例外：

- 本機與 SSH 兩條執行路徑送回的收據酬載，皆通過相同的控制節點語意關卡，產生完全相同的確定性提示置入結果。
- `PipelineInput::RawSpec` 與直接叫用之 `gal dispatch` 會繞過語意回寫關卡，維持純收據形式，因這兩種模式不存在權威的執行提示檔。

常見成因與復原程序：

- **投影出的代理程式合約過期**：若執行器回傳格式錯誤的收據內容（例如多出未加圍籬的標題或缺少判定標記），或試圖直接編輯提示檔，請執行 `gal refresh` 將儲存庫本機與投影出的代理程式合約同步至當前規範。
- **收據酬載格式錯誤**：檢查收據檔案（`.dev/pipeline/<plan-slug>/...`）或管道迴圈日誌，找出具體的驗證錯誤，例如缺少 `### [T-NN] YYYY-MM-DD` 標頭、多出 H2 或 H3 標題，或任務 ID 不符。
- **修復後重新執行**：若合約過期，請先執行 `gal refresh` 解決收據或派送問題，再重新執行 `/gal pipeline`。操作者絕不可手動將 Markdown 子區段剪下搬移或複製貼上至執行提示檔，因確定性的排序是由二進位置入機制保證的，它能確保內容精確落於正確的 H2 區段（`## Test Results` 或 `## Review Results`）之下。

## 內部關卡與輔助子指令

下列 `gal` 子指令由工作流程內部叫用，未列於公開的 `/gal` 指令介面。日常操作無須手動執行，但在查閱關卡失敗訊息時會看見這些名稱。

| 子指令 | 階段 | 職責 |
| --- | --- | --- |
| `gal planning-check` | 規劃 | 驗證初始計畫的結構需求。其中的 `diagram-orientation` 檢查會拒絕 `## Diagrams` 底下方向為 `LR`、`RL` 或 `BT` 的 Mermaid 流程圖。`diagram-format` 檢查會拒絕 Mermaid 以外的圖表，除非只有一個有效的 `<!-- diagram-format: text; owner: "<owner verbatim>" -->` 標記，且其中逐字引用了擁有者在聊天中明確要求非 Mermaid 圖表的內容 |
| `gal refining-check` | 細化 | 來源計畫的結構收據 |
| `gal prompt-check` | 產生提示 | 提示檔結構檢查，`--assemble-dry-run` 另外驗證任務規格能否組裝 |
| `gal pipeline-preflight` | 管道入口 | 入口關卡。第一次實作編輯前必須回傳 `pass`。`--terminal-reverify` 用於終端復原 |
| `gal boundary-check` | 每個任務提交前 | 比對實際變更的檔案與任務的允許清單。對提示檔或來源計畫，允許清單只來自任務的 **Files** 欄位，詳見[任務檔案集合與 criterion freeze](#任務檔案集合與-criterion-freeze)，欄位缺漏或格式錯誤時結果為 `NotRun`。對 raw spec，會先移除受信任的證明命令，再以 `## Tasks` 中該任務項目以反引號標示的路徑為起點，讀取範圍到下一個任務項目或 `###` 標題為止。如果被點名的路徑是 `## Files to Create or Modify` 某一列的主要路徑，該列上所有以反引號標示的路徑都會納入。若該項目沒有路徑，則改用 `## Files to Create or Modify` 下的全部路徑。執行中計畫的提示檔、來源計畫與 `.dev/state.md` 一律豁免。`--boundary-kind state-recording` 使用固定允許清單，不讀取 **Files**。 |
| `gal pipeline-converge-check` | 每個任務收斂 | 執行三項一致性檢查：三個面的核取方塊一致並都標記該任務完成、任務記錄的提交註記可解析為真實提交、`Current Task:` 不再指向該任務。接著將每個必要階段（`implement`、`test`、`audit`）依最新派送記錄分類為 `dispatch-offload`、`recovered-in-conversation` 或 `in-conversation`。未終止的嘗試或格式錯誤的記錄會以失敗封閉（fail-closed）處理。 |
| `gal pipeline-handback-check` | 管道結束 | 在每個任務收斂後，回傳下一個延續決定：`continue`、`goal-verified`、`human-required`、`retry-ceiling`、`stop-at`、`design-defect`、`format-repair` 或 `gal-defect`。它會使用 `goal_backward` 檢查點收據。終止決定會回傳 `continue_action: none`。 |
| `gal pipeline-log append` | 全程 | 對管道迴圈日誌附加一筆結構化紀錄，參數為 `--task`、`--phase`、`--role`、`--kind`、`--level`、`--msg` 與 `--log-ptr` |
| `gal pipeline-clean` | 落地 | 移除 `.dev/pipeline/<plan-slug>/` |
| `gal state-merge` | 落地 | 以計畫為鍵逐列合併 `.dev/state.md` 的表格 |
| `gal finalize-check` | 落地 | 落地先決條件的零信任收據，分完整模式與衛生專用模式 |
| `gal dispatch-script` | 派送 | 算繪對話控制平面的派送區塊，包含 `OFFLOAD` 與預先算繪的 `REPORT_LINE` |
| `gal dispatch` | 派送 | 原始派送進入點。不解析出處，亦不走語意回寫關卡 |

維護者專用的子指令（`gal restore`、`gal release`、`gal release-notes`、`gal marketplace-snapshot`）請參閱 [CONTRIBUTING.zh-Hant.md](./CONTRIBUTING.zh-Hant.md#維護者專用子指令)。開發用 refresh 設定請參閱[更新開發工作樹](./CONTRIBUTING.zh-Hant.md#更新開發工作樹)。

## 其他生命週期操作

### 代理程式合約解析

派送由提示檔或來源計畫所建立的管道階段前，`gal` 會先尋找權威代理程式合約（`agents/golem-{implementer|tester|auditor}.agent.md`），讀取精確位元組內容並內嵌至任務規格中，隨規格一併派送給執行器。無論執行器是在本機或經由 SSH 通道執行，皆無須讀取僅控制節點有權存取的合約路徑，因規格內容本身已自成一體。

解析順序依下列四個層級進行，由第一個成功產生來源根目錄的層級勝出：

1. `workdir`：規範化後的 `--workdir` 本身，或其直接的 `plugins/gal-core` 子目錄。
2. `ancestor`：`workdir` 最近一層被認可為 GAL 來源根目錄的祖先目錄。
3. `exe-side`：執行中 `gal` 二進位檔同層目錄。
4. `embedded`：於 `~/.gal/embedded-src` 具體化之內嵌來源。

`workdir` 優先於其餘三層。這確保受信任的本機 GAL 簽出保有權威性：即便 `PATH` 上另有不同版本的封裝 `gal` 二進位檔，只要儲存庫包含 `plugins/gal-core/`，它仍會解析本身的合約，不受已安裝版本的影響。若您維護包含 GAL 原始程式碼的簽出，`Dispatch:` 標記中的 `contract_source` 欄位即為檢查版本偏差之處。

復原方式依失敗樣態而定：

- **勝出根目錄損毀**：已找到優先權最高的根目錄，但其選定的階段合約遺失、非 UTF-8 編碼或無法讀取。派送將在啟動執行器前停止，錯誤訊息將指明受影響的層級與根目錄。此情況絕不自動退回較低層級，請直接於指名的根目錄修復檔案，切勿依賴較低層級代為處理。
- **內嵌來源具體化失敗**：若較高優先層級均未命中，且內嵌內容存在但無法暫存、擷取或以原子方式交換，GAL 會回報失敗的操作、路徑與底層 I/O 原因。這不同於內嵌內容不存在。管道派送、`gal init`、`gal refresh` 與 `gal render-adapters` 會在既有的來源解析邊界保留此錯誤。請檢查指定路徑並修復 GAL 主目錄，或重新安裝 GAL。
- **全數未命中**：四個層級皆未產出可用的根目錄。派送將以狀態碼 1 終止，列出各層級結果並提供兩條復原途徑：經由封裝通道重新安裝 `gal`，或改由 GAL 來源簽出執行指令。

原始 `gal dispatch` 與原始任務規格形式之 `gal pipeline` 輸入屬於例外，兩者不解析亦不自創出處資訊。其標記與執行器日誌標頭維持與舊版出處格式之位元組相容性，因此這兩條路徑本即不會出現 `contract=` 或 `contract_source=` 欄位。

### 暫停對比落地

`/gal wrap-up` 的作用在於暫停，而非落地結案。它將工作階段的交接筆記壓縮寫入執行提示檔，更新 `.dev/state.md` 中的工作階段延續資訊，隨後建立一次提交。這讓任何執行環境皆能由暫停點精確接續。此指令不會結束任何計畫。已完成的計畫應使用 `/gal finalize` 結案，進行中的計畫才使用 `/gal wrap-up`。

## Git 輔助指令

### `gal commit-msg`

`gal commit-msg` 為確定性的提交輔助工具，用於支援 `git-commits` 技能與 `git-commit-msg` 指令。其類型與範圍分類完全依據更動的檔案路徑與 git 狀態推導，刻意忽略 diff 差異內容與本文關鍵字，避免訊息文字影響分類結果。此指令具備三種模式：

- `gal commit-msg --context` 輸出已暫存變更的精簡脈絡，包含檔案清單、確定性推導出的類型與範圍基準標題、已暫存的計畫與提示摘要，以及供訊息草擬代理程式參考的 hunk 標頭。此模式以較低的權杖成本提供較高的訊號品質。
- `gal commit-msg --print` 僅輸出確定性推導出的類型與範圍主旨標題。
- `gal commit-msg <file>` 作為 git 的 commit-msg hook 運作。它依據已暫存變更填入空白訊息，絕不覆寫任何既有內容。

`git-commit-msg` 指令僅產生提交訊息文字，不執行 `git commit`。`git-commits` 技能則在產生訊息後，於偵測到明確的提交意圖時才正式執行提交。

### Git 篩選 (`gal clean` 和 `gal smudge`)

選用的 `gal-config` git 篩選器可將機器本機設定值由受追蹤檔案中抽離。於個別儲存庫註冊的方式如下：

```bash
git config filter.gal-config.clean "gal clean"
git config filter.gal-config.smudge "gal smudge"
```

此篩選器由 git 執行檔於內部叫用。`gal` 二進位檔必須存在於 git 當下使用的 `PATH` 中，否則篩選器錯誤將導致 `git commit` 失敗。

## 版本與翻譯檢查

### 版本資訊（`gal update`）

`gal update` 會顯示目前安裝的版本，以及 Cargo、WinGet 與 Homebrew 各自的升級指令。它不會實際升級。請使用安裝 `gal` 的套件管理工具升級。未知選項會回傳用法錯誤。

### 翻譯新鮮度（`gal translation-freshness`）

請在儲存庫根目錄執行 `gal translation-freshness`。不加參數時，它會檢查允許清單內英文文件的翻譯，其中包含本指南。它會為每份翻譯列出一行，含 `STATUS` 與 `NOTE`，最後摘要 `current`、`stale`、`missing` 的數量。狀態值如下：

- `current`：翻譯的 `source_commit` 戳記與英文來源的最新提交一致。
- `stale`：戳記與來源的最新提交不一致。註記為 `source advanced to <hash>`。若戳記不是提交雜湊，例如 `PENDING`，註記為 `unstamped (PENDING)`。
- `unexpected`：不在允許清單中的文件，其全文翻譯。
- `missing`：允許清單中的文件沒有翻譯。

輸出報告後，此指令以狀態碼 0 結束，因此請讀取 STATUS 欄位，判斷翻譯是否需要更新。兩個選項可改變輸出。`--coverage` 列出僅有英文或僅有翻譯的文件，`--pair <source> <translation>` 只檢查一組配對。

## 撰寫輔助工具

### `text-flowcharts`

[`text-flowcharts`](../../../plugins/gal-core/skills/text-flowcharts/SKILL.md) 技能將分支邏輯、管道與多步驟流程呈現為等寬文字決策樹圖表。在 Claude Code 中以 `/text-flowcharts` 叫用。計畫圖表預設使用 Mermaid `flowchart TD`，只有擁有者明確要求文字流程圖時才使用此技能。

每張圖表引導單一紀錄由上方入口出發，依序通過其滿足的條件並抵達分級終端結果，使讀者能藉由代入單一項目觀察其流向。圖表符號集刻意保持精簡：方框容納處理步驟，括號標示決策條件，末端節點則標註終端狀態標記。

| 元素 | 字元 |
| --- | --- |
| 流線與轉角 | `│ ─ ┌ ┐ └ ┘` |
| 交點（分支、匯流、交叉） | `├ ┤ ┬ ┴ ┼` |
| 箭頭（下、上、右、左） | `▼ ▲ ▶ ◀` |
| 終端成功 | `√` |
| 刻意跳過 | `>>\|` |
| 死胡同或遭拒 | `×` |

這些字元可在預設等寬字型中正常顯示，無須額外安裝字型。在非 CJK 環境下各佔單一字元寬度，在 UTF-8 環境下的 Pull Request 留言、程式碼審查留言與終端機中皆能原樣保留。輸出不包含表情符號 (Emoji)，在舊型終端機上依然具備良好可讀性。請僅在流程確實存在分支時使用該技能，若為無決策分支的線性序列，使用編號清單會更易閱讀。

## 訊息與文件的文字品質

作者須將尚未送出草稿中的每項重要事實陳述，與可取得的具體依據逐一比對。沒有依據的說法須移除或加上適當限定；沒有完成證據，不代表工作從未開始。使用者要求只提供指定產出時，必須遵守；但主機中優先順序較高的指令另有要求時除外。這是目前代理程式的語意審查義務，不代表已有自動事實查核或輸出攔截機制。

送出所有面向人的訊息前，作者都須在撰寫過程中檢查草稿，確認準確、易讀且意思完整。進度更新與專責代理程式的報告也適用。作者須依實際收件者的背景撰寫，並區分請求、提供材料及實際工具觀察中的事實，以及推論、假設、建議、占位內容與未來承諾。不能只因事實來自工具而非請求，就認定它是捏造。

已設定的檢查工具可用且語言設定檔適用時，作者須檢查尚未送出的草稿。探索到指引、載入指引、執行工具及攔截輸出，是不同的觀察結果。檔案檢查不能檢驗已串流送出的對話。檢查沒有回報問題時，只能確認已執行的確定性規則未發現問題，不能證明事實正確或文字易讀。

若問題需要修正，最多嘗試兩次。每次修正都須重新檢查，並保留事實及受保護內容。改動語意的修正必須捨棄並復原。只有建議性問題時，互動訊息可以使用最後一份語意有效的草稿，並視需要揭露未解問題。選用工具無法使用時，作者仍須自我檢查，並回報一次限制，直到可用狀態或對交付的影響改變。不遞迴檢查檢查器自己的狀態訊息，也不為每則訊息派遣 auditor。

若要取得完整報告，請在 wrapper 的 `--files` 之前指定 `--transport cli` 或 `--transport mcp`，也可將傳輸入口與 `--required` 合用。預設入口為 CLI。官方 MCP 入口會保留相同格式的問題及執行中繼資料。只有上游診斷輸出，仍不足以構成完整 GAL 報告。MCP 結構驗證、逾時或清理失敗等作業問題，會以結束碼 `2` 結束。

必要的文件關卡遇到硬性問題或作業失敗時必須停止。工具無法使用、當機或逾時都屬作業失敗。除非另有明確的必要條件，單有建議性問題不會阻擋關卡。作者須回報阻擋位置及處理方式。工作流程要求 `PROSE_AUDIT` 時，這項獨立語意審查仍然必要，textlint 不能取代它。貢獻者指令及報告說明見 [`CONTRIBUTING.md`](../../../CONTRIBUTING.md#writing-quality-checks) 與 [`tools/writing/README.md`](../../../tools/writing/README.md)。
