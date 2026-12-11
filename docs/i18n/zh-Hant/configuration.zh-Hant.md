---
source: docs/configuration.md
lang: zh-Hant
source_commit: 40ccc464d478abd13cabaeeba04af6eddb65d0ab
translated_at: 2026-11-03
type: Guide
title: 設定
description: 管理 `~/.gal/config/config.json` 的機器本機設定，涵蓋執行器路由、宿主子代理程式的模型 tier、計畫語言、MCP 來源、個人層與本機筆記路由。
tags:
  - configuration
  - routing
  - mcp
  - personal-layer
status: stable
---

# 設定 (Configuration)

[English](../../configuration.md) · **繁體中文** · [日本語](../ja/configuration.ja.md)

## 儲存庫驗證

`.dev/project.md` 的 `gal:authoritative-check` JSON 區塊可選擇加入 `documentation` 物件，內含非空的 `paths` 與 `command` 陣列。路徑相對於儲存庫根目錄。結尾為斜線的路徑依目錄元件比對，其他路徑則精確比對單一檔案。指令以空白分隔執行檔與引數，不使用 shell 語法。此範圍只能包含確認為唯讀的文件。程式來源、設定、工作流程合約及其他供程式讀取的文件仍不符合資格。

例如，GAL 儲存庫宣告 `"paths": ["README.md"]` 與 `"command": ["node tools/writing/check.mjs --required"]`。其他儲存庫可以宣告任何格式的合格文件。設定變更本身必須執行完整驗證。只有相同設定存在於可信任的基底、整合分支版本與目前版本時，文件路由才適用。缺少證據、混合或未涵蓋的變更、未提交的變更及其他無法證明符合資格的情況，仍使用完整驗證。快速修正仍使用完整的 `command` 清單。

同一區塊可選擇加入 `pathChecks` 陣列，為沒有任何 Cargo 目標編譯、也不是文件的變更路徑宣告檢查。每一項都有非空的 `paths` 與 `command` 陣列，並可加入 `os` 陣列，值為 `windows`、`linux` 或 `macos`。路徑與指令的規則與 `documentation` 相同。每個文件檢查與路徑檢查的指令，都會從 `GAL_TEST_RUN_BASE` 與 `GAL_TEST_RUN_HEAD` 取得該次執行的差異範圍，所以比對版本的檢查在每台機器上都讀到同一段差異。只有在該次執行有 base 時，才會設定 `GAL_TEST_RUN_BASE`。test unit 不能啟動 shell，所以指令以 `cmd`、`powershell`、`pwsh`、`sh`、`bash`、`zsh` 或 `.cmd`、`.bat`、`.ps1` 檔案開頭的項目會視為格式錯誤。需要 shell 的檢查改由腳本啟動 shell，例如 GAL 儲存庫的 `node packaging/check-scripts.mjs install-sh`。當某一項涵蓋變更路徑時，`gal test-run` 會把它的指令當成 unit 執行，不再回報 `unclassified-path`。在 `os` 以外的平台上，該路徑改為記錄一則說明。release 會在每個平台執行屬於該平台的檢查。`gal test-run` 從該次執行的 head 版本讀取這個陣列。格式錯誤的項目會回報 scope gap。若會執行的項目涵蓋 `tools/writing/` 下所有變更檔案，檢查工具的測試會在同一次執行中執行，文件檢查也會一併執行。例如，GAL 儲存庫宣告了 `tools/writing/` 的 `node --test` 測試，以及安裝腳本的語法檢查。

## 本機設定檔 (config.json)

GAL 的本機設定集中在 `~/.gal/config/config.json`。這些設定值僅屬於當前機器，請勿將本機設定值寫入任何受追蹤的文件、指令範本或原始碼檔案。已知設定鍵包含 `galSkills`、`memoryHarvest`、`executorRouting` 與 `hostSubagentModels`。勤務時間的行為不是 `config.json` 的物件。代理程式在本機設定啟用時，會套用 [working-hours.md](../../../plugins/gal-core/conventions/working-hours.md) 所描述的值。`crates/` 底下沒有任何 crate 會讀取這些值。GAL 會從各執行環境自身的設定偵測外掛註冊狀態。既有的 `pluginMode` 屬性已退役且會忽略，`gal doctor` 會將它列為過時鍵。`schemaVersion` 屬於 `plugins.lock.json`，不屬於 `config.json`。`enabledPlugins` 是 GitHub Copilot 自身 `settings.json` 的設定，GAL 會將它作為註冊依據讀取。

已棄用的 `devMode`、`galRoot` 與 `secrets` 鍵會被直接忽略。`gal doctor` 偵測到 `devMode` 或 `galRoot` 時會發出不阻擋執行的警示。`secrets` 鍵已正式退役，原本供已移除的 MCP host 寫入器取用，gal 不會自此檔案讀取任何憑證資料。

### 主要欄位

| 欄位 | 必要 | 型別 | 說明 |
| --- | --- | --- | --- |
| `executorRouting` | 選用 | 物件 | 依取用端分組的角色路由，為系統唯一的路由來源。詳見下節說明。 |
| `galSkills` | 選用 | 字串 | 指向本機技能目錄的路徑，為唯一保留的本機路徑替代鍵。 |
| `hostSubagentModels` | 選用 | 物件 | 宿主子代理程式派送使用的宿主與 tier 模型覆寫。詳見[宿主子代理程式 (host subagent) 派送模式](#宿主子代理程式-host-subagent-派送模式)。 |
| `memoryHarvest` | 選用 | 物件 | 內容格式為 `{ enabled: boolean }`，預設為關閉的供應商記憶收割設定。詳見下文。 |
| `quickfix` | 選用 | 物件 | 快速修正路徑的限制值與 Stop 勾點開關。詳見[快速修正路徑 (quickfix)](#快速修正路徑-quickfix)。 |
| `testRun` | 選用 | 物件 | 每次 `gal test-run` 執行的單元容量。詳見[測試執行容量 (testRun)](#測試執行容量-testrun)。 |

外部筆記後端不屬於 Core 設定範疇。其可攜合約定義於 `plugins/gal-core/conventions/optional-capabilities.md`。儲存庫自有的研究成果預設置於 `.dev/research/`，GAL 的暫存資料則使用儲存庫相對路徑 `.dev/tmp`。

## 快速修正路徑 (quickfix)

`quickfix` 鍵位於 `~/.gal/config/config.json` 的最上層。它設定[工作流程](workflows.zh-Hant.md#快速修正路徑)所述快速修正路徑的限制值。`gal quickfix-run`、`gal quickfix-check` 與 `gal quickfix-hook` 都會讀取它。檔案不存在或缺少這個鍵時，使用下表的預設值。

| 欄位 | 型別 | 預設值 | 說明 |
| --- | --- | --- | --- |
| `maxFiles` | 非負整數 | `3` | 一次快速修正變更最多可涉及的檔案數。 |
| `maxLines` | 非負整數 | `50` | 一次快速修正變更最多可包含的變更行數。 |
| `maxAttempts` | 非負整數 | `2` | 在同一個 `HEAD` 上，同一組失敗指令最多可開啟的嘗試次數。 |
| `hook` | 布林值 | `false` | 設為 `true` 時，宿主的 Stop 勾點會比較工作樹與同一工作階段上次 Stop 時儲存的快照。快照未變時允許停止。快照改變時，勾點會試著開啟一次新的嘗試。開啟成功時，勾點會阻擋宿主停止，讓宿主繼續處理該嘗試。開啟遭拒時允許停止。 |

```json
{
  "quickfix": { "maxFiles": 3, "maxLines": 50, "maxAttempts": 2, "hook": false }
}
```

格式錯誤的 `quickfix` 鍵會造成錯誤，且不會改用預設值。以下情況都是錯誤：`quickfix` 的值不是物件、限制值不是非負整數、`hook` 的值不是 `true` 或 `false`，以及出現上述四個欄位以外的欄位名稱。

## 測試執行容量 (testRun)

`testRun` 鍵位於 `~/.gal/config/config.json` 的最上層。它設定[工作流程](workflows.zh-Hant.md#測試引擎)所述 `gal test-run` 單次執行的容量。檔案不存在、缺少這個鍵或缺少欄位時，使用下表的預設值。

| 欄位 | 型別 | 預設值 | 說明 |
| --- | --- | --- | --- |
| `unitCapacity` | 正整數 | `max(min(n, 3), n / 3)` | 單次執行的 CPU 槽位數。 |
| `memoryMib` | 正整數 | CPU 槽位數 × 512 | 單次執行的記憶體預算，單位為 MiB。 |

預設公式中的 `n` 是邏輯 CPU 數，除法是整數除法。邏輯 CPU 數為 1、2、4、8、24 時，預設值分別是 1、2、3、3、8 個槽位。無法取得 CPU 數時，預設值是 1 個槽位。預設的記憶體預算足夠大，因此記憶體不會限制槽位數。測試引擎的每個單元占用一個 CPU 槽位與 512 MiB，任一預算沒有空間時，下一個單元會等待。GAL 不讀取即時的記憶體用量。

```json
{
  "testRun": { "unitCapacity": 8, "memoryMib": 16384 }
}
```

設定檔沒有 `testRun` 時，`install-gal` 技能可以初始化這兩個值。它用上述公式設定 `unitCapacity`，把 `memoryMib` 設為實體記憶體的四分之一，而且只在你同意後寫入。你之後可以編輯這兩個值。刪除欄位後，該值會回到自動預設值。

格式錯誤的設定檔會讓 `gal test-run` 失敗，且不會改用預設值。每則錯誤訊息都包含設定檔路徑：

- JSON 無效時，訊息另外包含 JSON 解析器的錯誤。
- 根節點不是物件時，訊息另外包含 `root` 一詞與收到的 JSON 型別。
- `testRun` 的值不是物件、欄位值不是正整數，或出現其他欄位名稱時，訊息另外包含欄位名稱與收到的值。

## 執行器路由 (executorRouting)

### 單次路由

單次路由選項只會為一次派送選擇 executor、model 與可選的 effort，不會變更 `config.json` 或後續派送的預設值。routed 選擇以所選 executor 的已設定預設值為起點。切換 executor 時，會先將 model、effort、remote 與 timeout 重設為該 executor 的預設值，再套用明確覆寫。選擇 host-subagent 時，會使用執行環境提供的宿主能力，而非 routed executor 預設值。

#### 通用呼叫

獨立 CLI 必須提供以下其中一種工作輸入：

```text
gal invoke --executor <id> [--model <id>] [--effort <value>] [--workdir <path>] [--timeout <seconds>] (--task <text> | --task-file <path> | --stdin | -- <text>)
```

必須提供 `--executor`。只有在該 executor 設有預設 model 時，才能省略 `--model`。工作輸入必須且只能指定一種。即使設定了 `--workdir`，`--task-file` 路徑仍以呼叫端目前的工作目錄為基準解析。輸入須為非空且有效的 UTF-8，大小不得超過 1 MiB。輸入來源為空、標準輸入為空、UTF-8 無效、超出大小上限或工作檔案無法讀取時，會在執行前的輸入驗證階段失敗。

工作流程指令接受 `--executor` 或 `--host-subagent`，以及可選的 `--model` 與 `--effort`。投影的聊天指令不接受 `--stdin`。獨立 `gal invoke` 不接受 `--host-subagent`。

#### 工作流程路由選項

Pipeline 的 implement、test、audit 與 guarded fix，在開啟新 attempt 時可接受單次路由。使用 `--executor` 或 `--host-subagent`。若只覆寫有效階段路由的 model 或 effort，可以省略 selector。`finalize-review` 只接受 routed 覆寫。`converge` 拒絕路由選項。恢復的 attempt 會沿用已儲存的路由。retry 或後續任務除非另有明確覆寫，否則使用一般路由。

Formal planning review 在指定路由選項時，可提供一個 `--review-role <architect|analyst|designer|steward>`。所選 role 必須是即將執行的正式審查。未使用的 conditional role 會在 spawn 前遭拒，且不會消耗請求。直接 architect 派送預設為建議性結果。若第一個完整單字是 `discuss`，路由選項會遭拒。若工作文字以類似路由選項的 token 開頭，請用 `--` 結束路由解析。

#### 錯誤與證據

未知、不完整、衝突或不支援的路由組合會在執行前遭拒。包括省略 `--model` 時 executor 沒有預設值、工作輸入缺漏或重複、輸入無效、宿主不支援該 model 或 effort、宿主能力不支援、在不適用階段指定路由、指定多個 review role、指定未使用的 conditional review role，以及路由選項與 `discuss` 併用。錯誤會指出無效選項或情境，並在適用時提供支援的形式。GAL 不會悄悄改用其他 executor、model、effort 或宿主。輸入錯誤會以 `stage: input` 回報，不會啟動執行，也不會消耗請求。

通用呼叫將工作輸出送至 stdout，狀態、警告與終端摘要送至 stderr。摘要會區分 requested、resolved 與 observed 路由。若無法識別 observed executor 或 model，會回報 `observed_route: unknown`。通用呼叫不會產生 pipeline 收據或規劃授權。請參閱 [invoke 指令契約](../../../plugins/gal-core/commands/invoke/SKILL.template.md)與[工作流程路由契約](../../../plugins/gal-core/commands/gal/SKILL.template.md)。

### 宿主子代理程式 (host subagent) 派送模式

角色有路由時，派送模式預設為 `routed`。目前對話中提出的請求會把模式固定為 `host-subagent`，並覆蓋有效的路由。完成審查一律使用其路由。路由無效時，若已固定宿主或處於完成審查階段，派送會停止。未固定宿主的一般派送中，無效路由會交由寬鬆的載入器處理。若該角色沒有可用的項目，派送會回報 `no-routing`。沒有路由但已固定宿主時，模式為 `host-subagent`。沒有路由也沒有固定宿主時，模式為 `text`。實際輸出的 `DISPATCH_MODE` 值是：routed 派送輸出 `offload`，另外兩個是 `host-subagent` 與 `text`。確切的切換語句、宿主選擇、嘗試生命週期、權限規則與 PASS 條件，定義在[管道 skill](../../../plugins/gal-core/commands/gal-pipeline/SKILL.template.md#dispatch-mode) 中。

宿主能力檢查必須確認所選宿主能產生子代理程式，並能取得其完成證據。Claude Code 使用 `--host claude`。具備能力的 Codex Desktop 或 Codex CLI 使用 `--host codex`。Codex Desktop 與 Codex CLI 的能力證據分開認定。實機驗收已在 Claude Code、Codex CLI 0.162.1 與 Codex Desktop 26.1013.31256 通過。Codex 的每個階段都以 `fork_turns: "none"` 以及指定的模型與 effort 產生新的預設子代理程式。能力檢查失敗或宿主無效時會直接拒絕，不會悄悄改用其他做法。

內建模型對應中，Claude 的 light 使用 Haiku，standard 使用 Sonnet，deep 使用 Opus，並支援以 Fable 作為明確指定的 deep 替代選項。Codex 的 light 使用 Luna，standard 使用 Sol，deep 使用 Astra。模型與 effort 是否可用，取決於宿主與帳號。只有透過附理由的手動覆寫，才會進入 deep tier，任務內容不會決定是否使用 deep。明確設定 `inherit` 屬於降級的退出選項，會記錄未套用模型 tier 政策，也無法滿足模型 tier 驗收。模型或 effort 無法選用時，絕不可悄悄改用 inherit。

`hostSubagentModels` 是 `config.json` 的頂層鍵，可以覆寫宿主與 tier 的對應。格式是 `{"codex"|"claude": {"light"|"standard"|"deep": {"model": "...", "effort": "..."}}}`。限制如下：

- 只接受 `codex` 與 `claude` 兩種宿主，只接受 `light`、`standard` 與 `deep` 三種 tier。其他宿主或 tier 鍵都會發生錯誤。
- GAL 不維護自己的模型清單，而是拿每個項目比對這台機器上宿主 CLI 的模型清單。Codex 的清單是 `$CODEX_HOME` 底下的 `models_cache.json`，預設位置是 `~/.codex`，由 Codex CLI 向 OpenAI 取得。Claude 的清單是 `~/.claude/cache/model-catalog/` 裡最新的檔案，由 Claude Code 取得。Claude 項目可以填模型 ID，例如 `claude-opus-5-5`，也可以填家族別名，例如 `opus`。宿主新增的模型，只要宿主 CLI 更新清單就能使用，不必等 GAL 改版。
- 有宿主清單時，`model` 必須出現在清單中。設定 `effort` 時，清單必須顯示該模型支援這個 effort。兩種宿主的 `effort` 都可以省略。
- 宿主清單不存在或無法讀取時，GAL 會接受項目，交給宿主判斷。`model` 與 `effort` 仍然只能由英數字、`.`、`_` 與 `-` 組成。
- `inherit` 模型不能帶 `effort`。
- 無效項目只影響它自己的宿主與 tier。無效項目包括未通過上述檢查的模型或 effort、不是物件的項目，以及不是物件的宿主值。其他項目照常套用。`OPEN` 選到的欄位若是無效項目，會改用該欄位的內建預設，並在 stderr 印出一行 `HOST_SUBAGENT_WARNING:`。這一行會列出被忽略的項目、原因，以及改用的預設模型與 effort。
- JSON 格式錯誤、`hostSubagentModels` 不是物件，以及未知的宿主或 tier 鍵，仍然是錯誤。嘗試會以 `host-attempt-model-policy-invalid` 停止。

開啟步驟是唯一的解析者，會記錄解析出的模型、effort、tier、tier 來源與覆寫原因。協調器以 `HOST_SUBAGENT_ATTEMPT:` 中的 `model=` 值作為產生子代理程式時的模型。只有附理由的手動覆寫，才會同時傳入 `--tier` 與 `--tier-reason`。在 guarded 接續模式下，一律使用計算出的 tier，不接受對話中的覆寫。

### 宿主子代理程式 tier 規則

任務內容、宣告的檔案、crate 數量、受保護路徑與依賴數量都不影響 tier。計算出的 tier 如下：

- **實作 (implement)**：每個任務都使用 `light`。發生重試時，依下方規則提高為 `standard`。
- **測試 (test)**：比已接受的實作 tier 低一級，下限為 `light`。
- **稽核 (audit)**：`standard`、已接受的實作 tier 與已接受的測試 tier 三者中最高的一個。
- **重試**：同一任務與階段先前只要有任何一次失敗的嘗試，就會把自動計算出的 `light` 提高為 `standard`。失敗次數再多，也不會讓自動計算的 tier 超過 `standard`。已接受的前置證據或手動覆寫已將 tier 設為 `deep` 時，則維持 `deep`。
- **無 tier 的證據**：已接受但未記錄 tier 的 routed 或 text 證據，視為 `standard`，來源為 `prerequisite-tier-unknown`。因此，沒有 tier 的實作前置條件會讓測試使用 `light`，而稽核仍保留 `standard` 下限。沒有 tier 的宿主子代理程式證據仍然無效。
- **完成審查 (finalize review)**：沒有覆寫時，宿主子代理程式的完成審查會略過 `hostSubagentModels`，解析出模型 `inherit`，且不覆寫 effort。嘗試紀錄會記載 tier `standard`、來源 `finalize-review`，以及 `model_tier_applied: no`。routed 完成審查維持原本的 AUDITOR 路由。手動的宿主子代理程式覆寫則透過模型對應解析。降低 tier 的覆寫仍然無效。
- **附理由的手動覆寫**：理由不為空時，`--tier deep --tier-reason <reason>` 可用於每個宿主子代理程式階段。降低 tier 的覆寫限制維持不變。
- **建議訊息**：同一任務與階段先前有一次嘗試在 `standard` 失敗，且選定的 tier 仍是 `standard` 時，`OPEN` 會印出一行固定的 `HOST_SUBAGENT_ADVISORY:`，建議使用 `--tier deep --tier-reason <reason>`。建議訊息不會改變選定的 tier，也不會改變 `HOST_SUBAGENT_ATTEMPT:` 記錄。

### 宿主子代理程式啟動契約

SPAWN 指示會傳送已發布的 manifest `spec_path`、attempt ID、階段、任務、允許的檔案、收據路徑與寫回指示，不會傳送規格內文。訊息會要求子代理程式在行動前先讀完整份規格檔案。CLOSE 仍會以 attempt manifest 的 `spec_sha256` 驗證。同一份指示要求子代理程式的最終回覆不超過 15 行：包含結果與收據路徑，失敗時另附第一個錯誤及其檔案與行號範圍。回覆不含檔案內容、diff 或通過測試的輸出。驗收證據仍保留在收據與嘗試紀錄中。

Codex 桌面版的核准模式與 `config.toml` 設定方式，請參閱[安裝與初始化](./setup.zh-Hant.md#codex-管道執行設定)。GAL 不會修改 Codex 的主機端設定。`executorRouting` 與 `timeoutSecs` 屬於 GAL 的設定項目，必須與 Codex 的核准及沙盒設定分開確認。

### Preflight 派送旗標

`gal pipeline-preflight` 使用以下旗標固定派送模式：

- `--dispatch routed` 或 `--dispatch host-subagent` 設定固定的模式。預設值為 `routed`。`--dispatch host-subagent` 必須同時提供 `--host`。
- `--host claude` 或 `--host codex` 固定宿主。其他值會被拒絕。
- `--host-session <host>:<session-id>` 指定協調器的工作階段。preflight 會驗證該工作階段符合固定的宿主與工作目錄。參照必須使用固定的宿主。`--host-session` 不可與 `--terminal-reverify` 併用。未提供時，記錄的協調器綁定為不可用。

### 消費者群組與角色項目

`executorRouting` 依取用端將角色劃分至三組物件中：負責派送的 `pipeline` 群組包含 `CODER`、`TESTER`、`AUDITOR`，負責審查的 `planning` 群組包含 `ARCHITECT`、`ANALYST`、`DESIGNER`、`RELEASER`，`research` 則為選用群組，以編號鍵 `"1"` 與 `"2"` 路由研究工作者。三組共用同一套 `executors` 預設區塊。此區塊為系統唯一的路由來源，早期扁平結構已退役不再解析，且會觸發命名警示，原先獨立的路由檔亦不再被讀取。

`planning` 群組僅供應 Codex 原生代理程式投影，`pipeline` 與 `research` 群組則使用無頭派送。詳見[規劃群組範圍](#規劃群組範圍)。

字面執行器名稱為 `claude`、`codex`、`opencode`、`copilot` 與 `agy`。`executor` 的值必須是其中之一，或是 `combinations` 項目的名稱。

以 `_` 開頭的鍵是註解。GAL 會在 `combinations`、各消費者群組、`research`，以及 `executorRouting` 的頂層中靜默略過這類鍵。`executors` 區塊不會略過它們。直接位於 `executorRouting` 下的扁平角色鍵已退役，會發出警示。其他無法辨識的頂層鍵也會發出警示。

#### 角色項目結構

角色項目位於所屬群組之下，例如 `executorRouting.pipeline.CODER`。

| 欄位 | 必要 | 型別 | 說明 |
| --- | --- | --- | --- |
| `executor` | 必要 | 字串 | 字面執行器名稱，或 `combinations` 的名稱。 |
| `model` | 選用 | 字串 | 覆寫組合與 `executors` 的預設模型。 |
| `effort` | 選用 | 字串 | 推理深度。覆寫組合與 `executors` 的預設 effort。 |
| `timeoutSecs` | 選用 | 正整數 | 覆寫預設逾時時間。`0` 會被忽略並發出警示。 |
| `sshTarget` | 選用 | 字串 | 遠端 SSH 目標。須與 `remoteWorkdir` 一併設定。 |
| `remoteWorkdir` | 選用 | 字串 | 遠端工作目錄。須與 `sshTarget` 一併設定。 |

角色鍵區分大小寫：

- `pipeline` 接受 `CODER`、`TESTER` 與 `AUDITOR`。
- `planning` 接受 `ARCHITECT`、`ANALYST`、`DESIGNER` 與 `RELEASER`。
- `research` 只接受[研究路由](#研究路由)所述的編號工作者鍵。

放錯群組的角色，或無法辨識的角色，會被略過並發出警示。

### 規劃群組範圍

`planning` 群組只適用於四個審查角色 `ARCHITECT`、`ANALYST`、`DESIGNER` 與 `RELEASER`。設定鍵必須大寫，例如 `ARCHITECT`。斜線指令名稱維持小寫。在 Codex 代理程式投影期間，GAL 會查出每個角色解析後的 `model` 與 `effort`，並寫入投影出的 Codex 代理程式定義。這項查詢不會啟動執行器，也不會把工作轉移到其他執行器。

- 直接呼叫 `/gal <role>`（隔離模式）會輸出 `ROUTING_SCOPE: codex-native-projection-only` 與一則 `ROUTING_NOTE`。該註記說明三件事：planning 設定只供應 Codex 原生代理程式投影、不會啟動任何執行器、實際使用的模型由主機決定。這段文字是靜態的契約陳述，不能證明任何設定已經套用。
- `planning` 角色中的 `executor` 鍵仍會被讀取。它指定查詢 `model` 與 `effort` 時所用的 `combinations` 項目或 `executors` 項目。優先順序為角色內嵌值、組合、`executors` 預設值。沒有 `planning` 項目的角色兩個值都不會取得，因此 Codex 沿用自己的模型。這個鍵不會選擇要啟動的程序。
- `timeoutSecs`、`sshTarget` 與 `remoteWorkdir` 對 planning 角色不生效，因為這些角色不會執行無頭程序。請只對 `pipeline` 與 `research` 角色設定這些欄位。
- GAL 不保證 Codex 以外的執行環境會套用解析出的 `model` 或 `effort`。無論有無 planning 設定，這些環境都維持各自的原生子代理程式行為。
- 透過 `/<role> discuss` 進行的對話內諮詢在目前工作階段中執行，不會啟動執行器。

### 完成審查路由

計畫層級的完成審查透過 `gal pipeline <execution-prompt> --phase finalize-review` 執行。此階段使用既有的 `pipeline.AUDITOR` 路由，不新增角色或設定鍵。

- 若設定檔、`executorRouting` 鍵、`pipeline` 群組或 `AUDITOR` 項目確實不存在，派送會回報 `no-routing`。這種情況允許改為在程序內審查，並標示 `Review Independence: DEGRADED_SAME_RUNTIME`。明確選用宿主子代理程式模式且能力檢查通過時，是另一個文件記載的審查例外。
- 若設定檔無法讀取或不是有效的 JSON，派送會回報 `routing-invalid` 並停止。`executorRouting` 或 `pipeline` 不是物件時，或 `AUDITOR` 項目格式錯誤、`executor` 為空、解析不出模型、只設定了 `sshTarget` 與 `remoteWorkdir` 其中之一時，結果相同。這些情況下 GAL 不會退回同一執行環境。此階段中，GAL 不檢查其他角色的項目。
- 執行器不存在、啟動失敗、逾時、結束碼不為零、收據缺漏或為空、缺少提供者的工作階段證據，同樣會使審查停止。這些情況都不會退回同一執行環境。
- 審查成功需要一份新的非空收據、以 `completed` 結束的嘗試日誌，以及提供者的工作階段證據。不需要產品差異。

未固定宿主時，其他派送的行為不變。對它們而言，無法讀取或格式錯誤的設定檔仍會降級為 `no-routing`。固定宿主時則會停止。

### combinations 登錄清單

`executorRouting.combinations` 是具名且可重複使用的執行器組合登錄清單。每一筆組合包含 `executor` 以及選用的 `model`、`effort`、`timeoutSecs`、`sshTarget` 與 `remoteWorkdir`。對 `planning` 角色，只會讀取 `model` 與 `effort`。角色可以直接指定組合名稱作為自身的 `executor` 值，隨後角色的各欄位設定會逐一覆寫組合的預設值。`sshTarget` 與 `remoteWorkdir` 必須成對提供。組合的 `executor` 必須是字面執行器名稱，不能是另一個組合。組合名稱不能與字面執行器名稱相同。不合格的組合會被拒絕並發出警示。

### executors 預設區塊

`executorRouting.executors` 的每個項目既可以是既有的純字串簡寫，也可以是一個物件：

| 欄位 | 必要 | 型別 | 說明 |
| --- | --- | --- | --- |
| `model` | 必要 | 字串 | 執行器的預設模型。 |
| `effort` | 選用 | 字串 | 執行器的預設推理深度 (effort)。 |
| `timeoutSecs` | 選用 | 正整數 | 執行器的預設逾時時間。`0` 會被忽略並發出警示。 |

針對已解析的角色，`effort` 與 `timeoutSecs` 的退回順序固定為：**角色行內設定 → 組合基底 → `executors[final.executor]` → `None`**，模型的查找鏈結則以空字串為終點。角色層級若明確設定 `timeoutSecs: 0`，會解析為 `None`，且不會向下退回至組合或執行器的預設值。

### 研究路由

`research` 納入派送表的方式與 `pipeline` 相同，兩者皆路由至無頭派送。這與 `planning` 不同，`planning` 保持僅驗證原則、絕不執行無頭派送。研究獨立性建立在三工作者模型上：`RESEARCHER#0`、`RESEARCHER#1` 與 `RESEARCHER#2` 以三位平行且彼此盲測（隔離各階段輸出）的工作者執行，三者皆回傳結果後由協調器裁定，而非由任一工作者代為裁定。此設計並未引入驗證派送階段，`executorRouting` 亦未新增 `verify` 鍵，`research` 僅負責路由工作者的挑選。群組鍵 `"1"` 路由 `RESEARCHER#1`，鍵 `"2"` 路由 `RESEARCHER#2`。鍵 `"0"` 會被略過並發出警示，因為工作者 #0 永遠是原生子代理程式。`RESEARCHER` 這類角色名稱的鍵同樣會被略過並發出警示。大於 `2` 的鍵會被載入，但沒有研究派送會讀取它們。沒有 `research` 項目的工作者，若有設定 `executors.agy` 預設值就使用該值，否則以原生子代理程式執行。

### 遠端執行

遠端執行在 `executorRouting` 內以角色為單位直接綁定，不需要額外的獨立檔案。`pipeline` 與 `research` 群組的角色可設定 `sshTarget` 與 `remoteWorkdir`，兩者必須成對提供。`planning` 群組的角色不會啟動無頭程序，因此這兩個欄位對它們不適用。這兩項設定值定義了本機的 SSH 目標與儲存庫路徑，屬本機敏感資訊，請勿對外分享。

機密邊界：`config.json` 為本機檔案，切勿外流。gal 不會自中讀取任何機密憑證資料，已退役的 `secrets` 鍵原供已移除的 MCP host 寫入器使用，目前無任何讀取機制。

### Codex 核准與沙盒設定

Codex 的核准政策與沙盒設定位於 Codex 的 `config.toml`內，或可經由 Codex Desktop 的任務模式選取。指令例外表則於 `~/.codex/rules/*.rules`另外設定。這些設定與 GAL 的 `executorRouting` 及 `timeoutSecs` 各自獨立，GAL 不會修改 Codex 的主機設定。符合 `allow` 規則的受信任外層如 RTK 或 GAL 指令可直接在父層沙盒外執行，故不再顯示核准提示。該規則不會改變派送後執行的子行程沙盒。經實測的設定、規則範例、驗證、復原與還原步驟請參閱 [Codex 管道執行設定](setup.zh-Hant.md#codex-管道執行設定)。

GAL 以無頭模式派送 Codex 時，會以 `--dangerously-bypass-approvals-and-sandbox` 啟動 Codex 子行程。子行程在 Codex 沙盒外執行，信任等級與其他執行器相同。原因是 Codex 的 Windows 沙盒目前會在執行任何指令之前就失敗，請參閱 [setup.zh-Hant.md](./setup.zh-Hant.md#已知問題-codex-windows-沙盒失效)。父層 Codex 工作階段的核准模式不會改變子行程的啟動方式。遭拒絕的操作不得視為已授權。無法觀察的權限狀態則一律歸類為 Unknown。

## 本機路徑占位符

`gal clean` 與 `gal smudge` 這兩套 Git 篩選器（詳見 [workflows.zh-Hant.md](./workflows.zh-Hant.md)）使用下列占位符，將本機路徑值自受追蹤的檔案中抽離：

| 占位符 | 意義 | 常見用途 |
| --- | --- | --- |
| `<GAL_SKILLS>` | `galSkills` 鍵指向的本機技能目錄絕對路徑 | `gal clean` 與 `gal smudge` Git 篩選器 |

`galSkills` 為目前唯一支援本機路徑替代的設定值，其他設定鍵不參與占位符替換。

## MCP server

GAL 的 MCP server 有兩個來源。`gal refresh` 會將兩者合併為單一清單，寫入標準根目錄 (canonical root) `~/.gal/plugins/gal/`。

| 來源 | 位置 | 說明 |
| --- | --- | --- |
| 核心 | 受追蹤的 `plugins/gal-core/mcp.json` | GAL 自身需要的伺服器。目前依政策保持空白的 `servers` 對應表，僅在 GAL 自身需要特定伺服器時新增。 |
| 個人層 | 本機的 `~/.gal/local/mcp.json` | 使用者自行加入的伺服器，僅存在於當前機器。檔案存在即代表啟用，不需要在 `config.json` 設定旗標。 |

兩個來源皆採用 `"servers"` 對應表格式。

### 合併與輸出

執行 `gal refresh` 時，GAL 依下列順序處理：

1. 將核心 `mcp.json` 的 `servers` 對應表改以 `mcpServers` 鍵寫入 `~/.gal/plugins/gal/.mcp.json`。
2. 若 `~/.gal/local/mcp.json` 存在，將其中的伺服器併入同一份 `mcpServers`。若個人項目與核心伺服器同名，個人項目會被略過，一律以核心為準。若個人檔案不存在或 JSON 格式錯誤，GAL 會保留步驟 1 的結果繼續執行，不中斷流程。
3. 將合併後的伺服器清單，以 Agent Plugins 標準格式寫入 `~/.gal/plugins/gal/mcp.json`。此檔案中，`"type": "http"` 會改寫為 `"streamable-http"`。`stdio` 與 `sse` 等其他類型維持不變。`.mcp.json` 檔案仍保留 `"http"`。

伺服器設定內容不進行占位符替換，唯一的變更是步驟 3 的 `type` 改寫。伺服器設定中若含有 `${ENV_VAR}`，會由 MCP host 於載入檔案時解析，通常取自執行行程的環境變數。建議將這類值設定於編碼代理程式執行的環境中，切勿寫入 `config.json`。

GAL 不支援覆寫檔。如需調整核心伺服器，請編輯 `plugins/gal-core/mcp.json`，並從來源工作樹依照[開發用 refresh 設定](CONTRIBUTING.zh-Hant.md#更新開發工作樹)執行。如需調整個人伺服器，請編輯 `~/.gal/local/mcp.json`，再重新執行 `gal refresh`。Claude Code 需重新啟動或重新加入外掛，方能讀取更新後的設定。

個人層會在本機執行 `gal refresh` 時合併。建置公開的外掛市集快照時不會包含個人層，所以個人伺服器不會離開這台機器。

### 哪些執行環境會讀到

GAL 不會把 MCP server 投影 (projection) 到各執行環境的目錄，也不會修改任何執行環境自己的 MCP 設定檔。執行環境只有在以外掛方式載入 GAL、並讀取外掛內的 MCP 檔案時，才會用到這些伺服器。

| 執行環境 | 讀取的檔案 | 狀態 |
| --- | --- | --- |
| Claude Code | `.mcp.json` | GAL 依設計提供 |
| Codex | `.mcp.json` | GAL 依設計提供 |
| GitHub Copilot | `mcp.json` | GAL 依設計提供 |
| Google Antigravity | 無 | GAL 未定義也未驗證 Antigravity 是否讀取外掛內的 MCP 檔案 |
| opencode | 無 | 不會讀到。opencode 不以外掛方式載入 GAL，而投影不包含 MCP server |

「依設計提供」表示 GAL 會產出該執行環境預定讀取的檔案。實際是否載入由各執行環境自己決定，而且前提是使用者已依 [setup.zh-Hant.md](./setup.zh-Hant.md) 的步驟註冊 GAL 外掛。

GAL 不會修改下列執行環境自己的 MCP 設定檔：`claude_desktop_config.json`、`~/.copilot/mcp-config.json`、`~/.codex/config.toml`、`opencode.json` 與 `mcp_config.json`。這些檔案屬於使用者。若要讓某個執行環境使用 GAL 外掛以外的伺服器，請直接編輯該執行環境自己的設定檔。

### 範例

以下是使用者自行加入第三方 MCP server 的範例，不是 GAL 的內建功能。同一種伺服器可以用不同名稱加入多份，各自讀取不同的環境變數。`postgres-mcp` 是第三方 MCP server，由使用者透過 `uvx` 自行取得。

```json
{
  "servers": {
    "postgres-app": {
      "type": "stdio", "command": "uvx",
      "args": ["postgres-mcp", "--access-mode=restricted"],
      "env": { "DATABASE_URI": "${POSTGRES_MCP_APP_URI}" }
    },
    "postgres-analytics": {
      "type": "stdio", "command": "uvx",
      "args": ["postgres-mcp", "--access-mode=restricted"],
      "env": { "DATABASE_URI": "${POSTGRES_MCP_ANALYTICS_URI}" }
    }
  }
}
```

把這份內容存成 `~/.gal/local/mcp.json`，在環境中匯出 `POSTGRES_MCP_APP_URI` 與 `POSTGRES_MCP_ANALYTICS_URI`，再執行 `gal refresh`，兩個伺服器就會出現在標準根目錄的 MCP 檔案中。

## 規劃與研究語言

每次呼叫的規劃與研究語言依序採用該次呼叫的明確語言指示、偵測到的請求語言，最後退回 `en`。已退役的 `planLanguage` 鍵不再生效。`gal doctor` 會報告這個鍵並請使用者自行移除。舊的 `gal:planning-authority` 中繼資料只是一般 Markdown 註解。外部舊檔案，包括舊草稿與收據，不會遷移。

## 用量記帳輸入檔

### 來源封存邊界

移除已綁定 run 的 worktree 前，finalize 會執行 `gal finalize-check <plan-or-prompt> --archive --run <run-id> --source-worktree <absolute-path> --boundary worktree-remove`。收集器依 run 關聯、計畫範圍與已登記來源推導來源集合，涵蓋 plan、prompt、錯誤登記表、協調器綁定、執行環境範圍、已登記的收據與輸出、證據及用量。封存不會複製整個 worktree，並會分別記錄封存集合與待刪除集合。

移除前須立即執行 `gal finalize-check --verify-archive --archive-proof <archive-proof-id> --run <run-id> --source-worktree <absolute-path> --source-set <source-set-id> --boundary worktree-remove`，確認寫入者已停止、來源集合與摘要未變更，而且封存可讀。驗證拒絕時須停止移除。證明與驗證紀錄保存在 Git common directory 的 `gal/archive/v1/`，不納入自身驗證的來源集合。結案紀錄會在 prompt 刪除後保留證明識別碼與驗證參數。驗證成功會印出對應的 `terminal_operation_id`，不需執行 `gal report`。

封存會關閉來源發布。GAL 會拒絕發布至已關閉的 run。重新開放或變更來源後，必須再次封存才能刪除。此邊界不會攔截擁有者直接執行的 Git 命令。`--archive`、`--verify-archive`、完整模式與 `--hygiene-only` 互斥。封存模式不會產生完整模式或衛生檢查模式的通過收據，也不會新增刪除權限。原有移除命令仍由協調器執行。

封存內容會遮蔽憑證、授權標頭及已知機密值，並保留遮蔽規則版本、範圍、原始長度與原始雜湊。不會自動收集未知環境變數或帳戶資料。封存只保存在儲存庫本機的 Git common directory，不會自動傳送至遠端或納入 Git 追蹤。

若 preflight 收據與 `gal finalize-check <plan-or-prompt> --retired-run` 都沒有給出 run，也沒有 worktree proof，finalize 會略過封存命令，並以兩個引數呼叫 `gal pipeline-clean <plan-or-prompt>`。完成 worktree 封存後，即使 main 沒有 `run_id:` 行，main 仍以該 worktree proof 進行封存。兩個引數的形式會拒絕已繫結 run 或無法判定 run 關聯的範圍。若 Git common directory 保有同一範圍的 worktree 封存或 closure，或該儲存區無法讀取，它同樣拒絕。若清理回傳 `refused`，finalize 會在報告記錄結果。這些範圍由擁有者手動處理。只有收據沒有 `run_id:` 行且回報 `retired_run: none`，才算沒有 run。`gal finalize-check <plan-or-prompt> --retired-run` 的拒絕結果會停止 finalize，不能當成沒有 run。若在管道結束後、finalize 之前重新編譯或升級過 `gal`，該指令會因執行檔綁定不符而拒絕。此時請用管道結束時那個版本的 `gal` 執行 finalize。

執行 `gal usage collect` 時，用量記帳會讀取兩個可選的逐次執行輸入檔。這兩個檔案都不屬於 `~/.gal/config/config.json`，也都不含權杖或成本計數。合約是 [`usage-accounting.md`](../../../plugins/gal-core/conventions/usage-accounting.md)。

```text
gal usage collect --run <run-id> [--binding <path>] [--rates <path>]
```

### 綁定檔（`--binding`）

preflight 已記錄協調者綁定時，`--binding` 可以省略。執行 `gal pipeline-preflight` 時傳入 `--host-session <host>:<session-id>`，preflight 會依照固定的主機與工作目錄驗證該工作階段。驗證通過後，不帶 `--binding` 的 `gal usage collect --run <run-id>` 會使用這份已記錄的綁定。preflight 沒有記錄綁定時，收集會失敗並說明原因，這時必須傳入 `--binding`。

綁定檔會指定執行、工作階段與來源時段。它是一個 JSON 物件，只能包含以下欄位：`run`、`host_session`、`billing_mode`、`role`、`window`，以及可選的 `cursor`。

```json
{
  "run": {
    "version": 1,
    "run_id": "run-a",
    "canonical_worktree": "C:/work/repo",
    "plan_scope": "plan-a",
    "host_session": "codex:sess-a",
    "host_window": "window-a"
  },
  "host_session": "codex:sess-a",
  "billing_mode": "standard",
  "role": {"kind": "orchestrator"},
  "window": {"started_at": "2026-10-20T00:00:00.000Z"}
}
```

- 任何其他欄位都會使收集失敗。這項規則也涵蓋 `input_tokens` 等計數欄位，以及評估欄位。
- `run.run_id` 必須與 `--run` 的值相同。
- 若 `host_session` 與執行身分中的 host session 不同，收集會以重新綁定衝突失敗。這會在讀取任何來源之前發生。

### 費率集檔（`--rates`）

費率檔是擁有者提供的費率集，結構版本為 `1`。GAL 不會取得費率。

```json
{
  "schema_version": 1,
  "rate_set_id": "rates-a",
  "rates": [
    {
      "provider": "codex",
      "model": "gpt-x",
      "billing_mode": "standard",
      "category": "input",
      "unit": "per_million_tokens",
      "price": "2.5",
      "money_unit": {"currency": "USD"}
    }
  ]
}
```

- 費率以供應商、實際觀測到的模型、計費模式與單位為索引。設定的路由名稱絕不會取代實際觀測到的模型。
- 價格必須是十進位字串。負價格會使解析失敗。單次請求價格不能用來計算權杖計數。
- 未提供費率檔時，所有依費率推算的估算都維持未知，例如報告顯示 `estimate: unknown`。
- 費率集變更會建立新快照。先前的快照不會改變。費率集變更只會改變估算值。單位總計（例如重試任務的 160 與包含子項父層的 200）不會改變。
- `gal usage report` 只讀取已儲存的紀錄。`gal usage assess` 接受評估輸入，不需要綁定檔或費率檔。

## 供應商記憶收割 (memoryHarvest)

記憶收割是選擇加入 (opt-in) 的機制，將編碼代理程式在當前對話中歸納出的實務經驗轉移至 GAL 的受追蹤檔案中，避免工作階段結束時遺失寶貴脈絡。

- **預設關閉、本機限定：** 將 `config.json#memoryHarvest.enabled` 設為 `true` 即可啟用，設定值缺失或為 `false` 時維持停用狀態。
- **範圍嚴格受限：** GAL 絕不會主動開啟、列舉或搜尋編碼代理程式的交談歷史記錄或工作階段檔案來尋找候選內容。
- **侷限於儲存庫且去除識別：** 候選內容必須直接關聯至儲存庫內的特定檔案，且在對外呈現前需經過改寫與去識別化。原始對話引文、機密資訊、本機路徑與個人筆記一律不予收錄。
- **強制人工核准：** 候選內容僅能在執行 `/gal wrap-up` 期間進行核准。遭到拒絕或未處理的候選內容絕不會寫入檔案。經核准的內容會寫入當前進行中計畫的交接筆記，作為暫存且具參考性質的任務記憶。
- **核准的限制：** 核准並不保證晉升為正式文件。`/gal finalize` 僅在獨立驗證達到既定標準後，才會將核准的候選內容收錄至 `docs/` 中。

## 機器本機設定

### 個人內容根目錄 (`~/.gal/local/`)

本機個人內容存放於 `~/.gal/local/` 目錄下，經由標準根目錄算繪並投影至所有執行環境。`gal` 會讀取 `local/skills/`、`local/mcp.json` 與 `local/conventions/`，但**嚴格禁止寫入或刪除這些由使用者建立的目錄與檔案**。跨機器同步不屬 `gal` 的職責範圍。

#### 目錄配置

```text
~/.gal/local/
  skills/
    <skill-name>/
      SKILL.md          ← 自行放置的個人技能（gal 僅唯讀）
  mcp.json              ← 個人伺服器（格式同 plugins/gal-core/mcp.json，gal 僅唯讀）
  conventions/
    <lang>.md           ← 個人編碼風格慣例檔（gal 僅唯讀，詳見下文說明）
```

#### 啟用方式

啟用完全依據檔案是否存在，不依賴任何設定旗標。只要將檔案放入個人根目錄 `~/.gal/local/`，即視為選擇啟用。若目錄或檔案不存在，算繪結果將與純 Core 模式逐位元組完全一致。

#### 投影規則

- 個人技能在核心內容之後進行合併。若個人技能的名稱與核心技能衝突，個人項目會被直接略過，一律以核心為準 (core-wins)。
- 個人伺服器會併入標準的 `.mcp.json`。若個人伺服器與核心伺服器同名，個人項目亦會被略過，一律以核心為準。
- `gal doctor` 會回報個人技能數量、個人慣例檔數量，以及因與核心衝突而略過的次數。

### 編碼風格慣例

GAL Core 本身不包含任何個人專屬的編碼風格慣例。團隊自訂風格 (house style) 可經由三個獨立來源注入下游儲存庫中：

#### 來源一：個人慣例檔（永遠啟用、依儲存庫生效）

將隨附範例 `plugins/gal-core/templates/csharp-convention.example.md` 複製至 `~/.gal/local/conventions/csharp.md`，並修改為目標風格。個人慣例檔僅在主檔名 (stem) 為 `csharp`、`typescript` 或 `go` 三者之一時方會被採納，其餘主檔名一律予以排除，且不支援跨語言的主檔名。`typescript` 主檔名可同時對應儲存庫 `Language` 欄位中的 TypeScript 與 JavaScript，但主檔名本身不可命名為 `javascript`。原先依賴舊版「一律納入」行為的使用者，可將慣例檔主檔名更名為 `csharp`、`typescript` 或 `go` 以還原設定。在 `.dev/project.md` 的 `Language` 欄位符合條件的儲存庫中執行 `gal render-adapters`，系統即會將該檔案注入儲存庫轉接器中，處理機制比照 gal-core 內建慣例。

#### 來源二：已安裝外掛偵測（唯讀、零設定）

編碼代理程式中若已安裝官方語言外掛，僅需在目標儲存庫中執行一次 `gal render-adapters`。GAL 會將外掛技能的名稱與來源對應至 `.dev/project.md` 的 `Language` 欄位，算繪出一段 **Detected Language Skills** 參考區塊，註明技能名稱與持續載入的指示。GAL 嚴格禁止複製技能內容，亦不會主動安裝、更新或移除外掛。新安裝的外掛必須再次執行 `gal render-adapters` 方能被偵測納入。

#### 來源三：個人技能（依需求隨需載入）

在 `~/.gal/local/skills/<name>/` 目錄下建立一份包含清楚描述的 `SKILL.md`。Claude Code 需重新啟動方能完成偵測初始化，其餘代理程式則會在下一個讀取週期自動偵測。代理程式僅在被指名時才會載入此來源，不會像來源一與來源二般強制全域注入。

#### 來源挑選建議

若已具備官方語言外掛，建議優先採用來源二以達到零設定體驗。來源一適合維護全域常駐的個人風格並保有最高控制權，來源三則專供隨需諮詢的專門技能使用。

#### 未命中合約 (miss contract)

若儲存庫的 `Language` 欄位找不到任何符合的來源，轉接器即不會包含語言慣例或參考區塊。此為刻意設計的略過機制，非屬系統錯誤。

#### 停用來源一與來源二

在 `.dev/project.md` 的 Tech Stack 表格中加入 `| Personal Conventions | off |` 一列，即可停用來源一與來源二。公開儲存庫強烈建議加上此設定，以避免受追蹤的轉接器嵌入開發者個人的本機資訊。來源三則不受此設定影響。

### 指令技能的覆寫檔 (`SKILL.local.md`)

若需替指令技能加入本機專屬客製化內容，請建立 `plugins/gal-core/commands/<command>/SKILL.local.md`：

- 此檔案已列入 gitignore，屬使用者所有的本機輸入檔。
- 在產生最終的 `SKILL.md` 前，彙整流程會自動將 `SKILL.local.md` 的內容附加於後。
- 切勿直接修改 `plugins/gal-core/commands/<command>/SKILL.md`，該檔案為自動產生的產出物，隨時會被覆寫替換。
- `SKILL.local.md` 僅用於放置補充的指示內容，切勿包含第二份 front-matter。

### 本機筆記路由 (local-notes)

外部筆記屬於本機且選用的擴充元件。GAL 將儲存庫自身的狀態與使用者自有的筆記明確切分，核心運作完全不相依於任何私人筆記儲存機制。可攜的約束合約定義於 [`optional-capabilities.md`](../../../plugins/gal-core/conventions/optional-capabilities.md)。此功能獨立於特定應用程式、預設保持關閉，且僅在確認本機後端就緒時才會啟動。

後端若不存在、無法連線或尚未初始化，系統會自動降級為標準的儲存庫本機工作流程，不發出任何失敗警示。僅有經由明確選擇加入且保持連線的後端，方能在工作流程明確授權的環節進行讀取、檢索或寫入。筆記狀態絕非系統運作的必要條件。未配置筆記後端的儲存庫，除缺少一項選用的脈絡來源外，其餘行為與完整連線的環境完全一致。

目前已記載的後端實作範例包含 Obsidian (`coddingtonbear/obsidian-local-rest-api`)、Logseq (`ergut/mcp-logseq`)、Joplin (`joplin-mcp`)、通用 Markdown 筆記庫 (`vault-mcp`)，以及支援 CJK 優先檢索的 `SeekLink`。本清單不保證各實作間具備完整功能對等性。

儲存庫自有的研究成果預設存放於 `.dev/research/` 目錄下。

### 對話內角色派送

architect、analyst、designer 與 releaser 的獨立指令技能會使用 `gal consult-script <role>` 進行對話內諮詢。這項派送在本機執行，不使用 SSH pipeline executor 路由。舊版 `/gal discuss <role>` 會回報錯誤，並指出應改用的獨立指令。

## 儲存庫衛生檢查

`gal finalize-check` 包含 `project-md-bound`，用來檢查 `.dev/project.md` 是否超過正規化 LF 後 UTF-8 計算的 30,720 B 建議上限。`state-bound` 會檢查 `.dev/state.md` 的 16,384 B 上限及有限表格結構。衛生發現是這兩個有限索引中的可修復問題，支援的來源文件結構或路徑發現也屬建議事項。計畫、提示、收據、研究紀錄、核准證據、根轉接器、未支援的狀態衝突及同位置衝突則屬完整性發現。衛生發現會標示為 `advisory`，不會阻擋收據。檔案無法讀取及完整性問題仍會標示為 `fail`。`pass` 與 `advisory` 視為收據通過狀態，`fail` 與 `not-run` 則會阻擋。

在管道預檢及落地完整模式關卡之前，GAL 會以區段局部編輯修復 `.dev/project.md` 與 `.dev/state.md` 的衛生問題，然後重跑同一檢查一次。其他檔案不會自動修復。同一次呼叫中的關卡失敗後也不會繼續修復。若複檢後仍有問題，GAL 會依執行中的計畫 slug，在 `.dev/state.md` 新增或更新一筆 `Hygiene debt:` 列，並在交接及落地報告中列出。成功複檢後，會移除該列。`project-md-bound` 上限及所有發現分類、修復、還原、債務與完整性規則，以[`.dev` 衛生與完整性規範](../../../plugins/gal-core/conventions/token-budget.md#dev-findings-hygiene-and-integrity)為唯一依據。

即使其他路徑也未合併，`gal state-merge` 仍可合併 `.dev/state.md` 中支援且互不重疊的索引位置，並保留其他未合併路徑。相同位置衝突、權限敏感檔案衝突及支援範圍外的衝突仍會停止流程。翻譯文件的來源路徑、語言及來源提交記錄在本文的翻譯中繼資料中。英文文件是唯一規則來源。
