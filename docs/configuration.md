---
type: Guide
title: Configuration
description: Manage machine-local settings in `~/.gal/config/config.json`, including executor routing, host-subagent model tiers, plan language, MCP sources, the personal layer, and local-notes routing.
tags:
  - configuration
  - routing
  - mcp
  - personal-layer
status: stable
---

# Configuration

## Repository Verification

The optional `documentation` object in the `gal:authoritative-check` JSON block in `.dev/project.md` declares non-empty `paths` and `command` arrays. Each path is repository-relative. A trailing slash selects a directory by path components, while a path without it selects one exact file. Commands are whitespace-separated executable and argument strings without shell syntax. Only confirmed read-only documents belong in this scope. Program sources, configuration, workflow contracts, and other machine-read documents remain ineligible.

For example, GAL's repository declares `"paths": ["README.md"]` and `"command": ["node tools/writing/check.mjs --required"]`. Other repositories can declare eligible documents in any format. The configuration change itself requires full verification. Documentation routing applies only after the same configuration is present in the trusted base and the current revision. The finalize merge step checks it again on the integration branch history that arrives. Missing evidence, mixed or uncovered changes, uncommitted changes, and other unproven cases retain full verification. Quickfix continues to use the full `command` list. A task `Acceptance` names a trusted documentation command only as a standalone code span. GAL recognizes it by the exact full argv from the trusted `command` list, excludes only such spans from path extraction at every consumer, and never treats a line without a code span as a command. Other spans, including a `Files` path with spaces, still count as paths.

The optional `pathChecks` array in the same block declares checks for changed paths that no Cargo target compiles and that are not documentation. Each entry has non-empty `paths` and `command` arrays and an optional `os` array of `windows`, `linux`, or `macos`. Paths and commands follow the rules of `documentation`. Every documentation and path check command gets the diff range of the run in `GAL_TEST_RUN_BASE` and `GAL_TEST_RUN_HEAD`, so a check that compares revisions reads the same diff on every machine. `GAL_TEST_RUN_BASE` is set only when the run has a base. No test unit may start a shell, so an entry whose command starts `cmd`, `powershell`, `pwsh`, `sh`, `bash`, `zsh`, or a `.cmd`, `.bat`, or `.ps1` file is malformed. A check that needs a shell starts it from a script, such as `node packaging/check-scripts.mjs install-sh` in GAL's repository. When an entry holds a changed path, `gal test-run` runs its commands as units in place of an `unclassified-path` issue. On a platform outside `os`, the path gets a note instead, so a release runs each platform-specific check on its own platform. `gal test-run` reads the array at the head revision of the run. A malformed entry is a scope gap. When the entries that run hold every changed file under `tools/writing/`, the tests of the changed checks run in the same run, and the documentation checks run as well. For example, GAL's repository declares the `node --test` suites of `tools/writing/` and the syntax checks of the install scripts.

## Machine-Local Settings (`config.json`)

GAL stores machine-local settings in `~/.gal/config/config.json`. Values in this file apply exclusively to the current machine. Never commit machine-local values into version-controlled files, command templates, or source code. Recognized keys include `galSkills`, `memoryHarvest`, `executorRouting`, and `hostSubagentModels`. Working-hours behavior is not a `config.json` object. Agents apply the working-hours values described in [`working-hours.md`](../plugins/gal-core/conventions/working-hours.md) when local configuration enables them, and no crate under `crates/` reads those values. GAL detects plugin registration from each runtime's own configuration. Existing `pluginMode` properties are retired and ignored, and `gal doctor` reports them as stale keys. `schemaVersion` belongs in `plugins.lock.json` rather than `config.json`. `enabledPlugins` is a setting in GitHub Copilot's own `settings.json`, which GAL reads as registration evidence.

Deprecated keys (`devMode`, `galRoot`, and `secrets`) are ignored. If `gal doctor` detects `devMode` or `galRoot`, it emits a non-blocking warning. The `secrets` key is retired. It served a legacy MCP host writer, and GAL reads no credential data from this file.

### Primary Fields

| Field | Required | Type | Description |
| --- | --- | --- | --- |
| `executorRouting` | optional | object | Role-based executor routing grouped by consumer. Serves as the system's sole routing authority. |
| `galSkills` | optional | string | Absolute path to the local skills directory. This is the only remaining machine-local path substitution key. |
| `hostSubagentModels` | optional | object | Host-and-tier model overrides for host-subagent dispatch. See [Host-Subagent Dispatch Mode](#host-subagent-dispatch-mode). |
| `memoryHarvest` | optional | object | Provider memory harvesting configuration shaped as `{ enabled: boolean }`. Disabled by default. |
| `quickfix` | optional | object | Limits and the Stop-hook switch for the quickfix lane. See [Quickfix Lane](#quickfix-lane-quickfix). |
| `testRun` | optional | object | Unit capacity of each `gal test-run` run. See [Test-Run Capacity](#test-run-capacity-testrun). |

Core configuration does not manage external notes backends. For external notes specifications, see `plugins/gal-core/conventions/optional-capabilities.md`. Repository research outputs default to `.dev/research/`, and temporary working files reside in `.dev/tmp`.

## Quickfix Lane (`quickfix`)

The `quickfix` key sits at the top level of `~/.gal/config/config.json`. It sets the limits of the quickfix lane described in [Workflows](workflows.md#quickfix-lane). `gal quickfix-run`, `gal quickfix-check`, and `gal quickfix-hook` read it. A missing file or a missing key means the defaults below.

| Field | Type | Default | Description |
| --- | --- | --- | --- |
| `maxFiles` | non-negative integer | `3` | Most files one quickfix change may touch. |
| `maxLines` | non-negative integer | `50` | Most changed lines one quickfix change may hold. |
| `maxAttempts` | non-negative integer | `2` | Most attempts for the same failing commands at the same `HEAD`. |
| `hook` | boolean | `false` | When `true`, the host Stop hook compares the working tree with the snapshot stored for the same session at its previous Stop. An unchanged snapshot allows the stop. A changed snapshot makes the hook try to open an attempt. A successful open blocks the host stop so the host continues with the attempt. A refused open allows the stop. |

```json
{
  "quickfix": { "maxFiles": 3, "maxLines": 50, "maxAttempts": 2, "hook": false }
}
```

A malformed `quickfix` key is an error and has no fallback to the defaults. These cases are errors: a `quickfix` value that is not an object, a limit that is not a non-negative integer, a `hook` value that is not `true` or `false`, and any field name outside the four above.

## Test-Run Capacity (`testRun`)

The `testRun` key sits at the top level of `~/.gal/config/config.json`. It sets the capacity that every `gal test-run` run on the machine shares, described in [Workflows](workflows.md#test-engine). A missing file, a missing key, or a missing field means the default below.

| Field | Type | Default | Description |
| --- | --- | --- | --- |
| `unitCapacity` | positive integer | `max(min(n, 3), n / 3)` | CPU slots that all runs on the machine share. |
| `memoryMib` | positive integer | CPU slots × 512 | Memory budget that all runs on the machine share, in MiB. |

In the default formula, `n` is the logical CPU count and the division is integer division. For 1, 2, 4, 8, and 24 logical CPUs, the default is 1, 2, 3, 3, and 8 slots. If the CPU count is unavailable, the default is 1 slot. The default memory budget is large enough that memory does not limit the slots. Each test engine unit takes one CPU slot and 512 MiB, and the next unit waits when either budget has no room. The units of all runs on the machine count against the same budget, so three pipelines that run tests at the same time start at most `unitCapacity` units in total. A run that cannot use the machine budget falls back to a budget of its own and reports the reason, as [Workflows](workflows.md#test-engine) describes. GAL does not read live memory usage.

```json
{
  "testRun": { "unitCapacity": 8, "memoryMib": 16384 }
}
```

The `install-gal` skill can initialize both values when the config has no `testRun`. It sets `unitCapacity` with the formula above and `memoryMib` to a quarter of the physical memory, and it writes only after you consent. You can edit both values later. Deleting a field returns it to the automatic default.

A malformed config fails `gal test-run` and has no fallback to the defaults. Every error message names the config file path:

- For invalid JSON, the message also holds the JSON parser error.
- For a root that is not an object, the message also holds the word `root` and the received JSON type.
- For a `testRun` value that is not an object, a field value that is not a positive integer, or any other field name, the message also holds the field name and the received value.

## Repository Hygiene Checks

`gal finalize-check` includes `project-md-bound`, which reports whether `.dev/project.md` exceeds its 30,720 B normalized-LF UTF-8 advisory cap. `state-bound` checks `.dev/state.md`, whose size cap is 16,384 B, along with its bounded table shape. Hygiene findings are repairable conditions in these two bounded indexes. Supported source-document shape and path findings are also advisory. Integrity findings include problems in plans, prompts, receipts, research records, approval evidence, root adapters, unsupported state conflicts, and same-place conflicts. Hygiene findings are reported as `advisory` and do not block a receipt. Unreadable files and integrity findings remain `fail` conditions. `pass` and `advisory` count as passed receipt states, while `fail` and `not-run` block.

Before pipeline preflight and the finalize full-mode gate, GAL repairs hygiene findings in `.dev/project.md` and `.dev/state.md` with section-local edits, then reruns the same check once. It does not repair other files or continue repair after a gate fails in the same invocation. A remaining finding creates or updates one `Hygiene debt:` row in `.dev/state.md`, keyed by the active plan slug. GAL reports that debt in handback and finalize summaries and removes the row after a successful recheck. The `project-md-bound` cap and all finding, repair, restoration, debt, and integrity rules are defined in the single canonical [`.dev` hygiene and integrity convention](../plugins/gal-core/conventions/token-budget.md#dev-findings-hygiene-and-integrity).

When `.dev/state.md` is unmerged alongside other paths, `gal state-merge` can resolve supported disjoint keyed rows or plain regions while leaving the other unmerged paths untouched. Same-place conflicts, authority-bearing conflicts, and conflicts outside supported state places remain integrity stops. See the canonical convention for conflict reporting and translation provenance: translated workflow and configuration guides follow their English source documents, with source and language recorded in translation front matter.

## Executor Routing (`executorRouting`)

### One-Shot Routing

One-shot route options select an executor, model, and optional effort for one dispatch. They do not change `config.json` or the defaults used by later dispatches. Routed selection starts from the selected executor's configured defaults. Changing executors resets the model, effort, remote, and timeout to that executor's defaults before applying explicit overrides. A host-subagent selection uses the runtime's host capability instead of the routed executor defaults.

#### Generic invocation

The standalone CLI accepts one task source:

```text
gal invoke --executor <id> [--model <id>] [--effort <value>] [--workdir <path>] [--timeout <seconds>] (--task <text> | --task-file <path> | --stdin | -- <text>)
```

`--executor` is required. `--model` may be omitted only when that executor has a default. Exactly one task source is required. `--task-file` paths are resolved from the caller's current directory, even when `--workdir` is set. Input must be non-empty valid UTF-8 and no larger than 1 MiB. An empty source, empty stdin, invalid UTF-8, oversized input, or unreadable task file fails at input validation before execution.

Workflow commands accept `--executor` or `--host-subagent`, with optional `--model` and `--effort`. Projected chat commands do not accept `--stdin`. The standalone `gal invoke` command does not accept `--host-subagent`.

#### Workflow route options

Pipeline implement, test, audit, and guarded fix accept a one-shot route when opening a new attempt. Use `--executor` or `--host-subagent`. A selector may be omitted when only overriding the effective phase route's model or effort. `finalize-review` accepts routed overrides only. Under a `host-subagent` pin, `finalize-review` rejects a routed one-shot override with a usage error. `converge` rejects route options. A resumed attempt keeps its saved route, and a retry or later task uses normal routing unless it receives a new explicit override.

Formal planning review accepts one `--review-role <architect|analyst|designer|steward>` when route options are present. The selected role must be a formal review that is about to run. An unused conditional role is rejected before spawn and does not consume the request. Direct architect dispatch is advisory by default. If its first whole word is `discuss`, route options are rejected. Use `--` to end route parsing when task text begins with a route-like token.

#### Errors and evidence

Reject unknown, incomplete, conflicting, or unsupported route combinations before execution. This includes a missing executor default when `--model` is omitted, missing or multiple task sources, an invalid task input, unsupported host model or effort, an unsupported host capability, route options for an ineligible phase, multiple review roles, an unused conditional review role, and route options combined with `discuss`. Errors identify the invalid option or context and provide a supported form when one applies. GAL does not silently substitute another executor, model, effort, or host. Input errors are reported at `stage: input` and do not start execution or consume the request.

Generic invocation sends task output to stdout. Status, warnings, and the terminal summary go to stderr. The summary distinguishes requested, resolved, and observed routes. If the observed executor or model cannot be identified, it reports `observed_route: unknown`. Generic invocation produces no pipeline receipt or planning authority. See the [invoke command contract](../plugins/gal-core/commands/invoke/SKILL.template.md) and the [workflow routing contract](../plugins/gal-core/commands/gal/SKILL.template.md).

### Host-Subagent Dispatch Mode

Dispatch mode defaults to `routed` when a route is present for the role. A current-session request pins `host-subagent` and overrides a valid route. Finalize review follows the dispatch order in [Finalize Review Route](#finalize-review-route). An invalid route stops the dispatch when a host is pinned or during finalize review. In an unpinned ordinary dispatch, an invalid route falls back to the permissive loader, and the dispatch reports `no-routing` when the role has no usable entry. With no route and a pinned host, the mode is `host-subagent`. With no route and no pinned host, the mode is `text`. The emitted `DISPATCH_MODE` values are `offload` for routed dispatch, `host-subagent`, and `text`. The exact phrases, host selection, attempt lifecycle, authority rules, and PASS requirements are defined in the [pipeline skill](../plugins/gal-core/commands/gal-pipeline/SKILL.template.md#dispatch-mode).

The host capability check must confirm that the selected host can spawn and receive completion evidence for subagents. Claude Code uses `--host claude`. A capable Codex Desktop or Codex CLI uses `--host codex`. Capability evidence is separate for Codex Desktop and Codex CLI. A live acceptance run passed in Claude Code, in Codex CLI 0.162.1, and in Codex Desktop 26.1013.31256, where every Codex phase spawned a fresh default subagent with `fork_turns: "none"` and the requested model and effort. A capability failure or invalid host is rejected without silent substitution.

The built-in model map uses Haiku for Claude light, Sonnet for standard, and Opus for deep, with Fable as an explicit supported deep alternative. Codex uses Luna for light, Sol for standard, and Astra for deep. Model and effort availability depends on the host and account. A deep tier is reached only through a reasoned manual override, never through task content. Explicit `inherit` is a degraded opt-out. It records that model-tier policy was not applied and does not satisfy model-tier acceptance. Never silently substitute inherit when model or effort selection is unavailable.

`hostSubagentModels` is a top-level `config.json` key that overrides the host-and-tier mapping. Its shape is `{"codex"|"claude": {"light"|"standard"|"deep": {"model": "...", "effort": "..."}}}`. Its constraints are:

- Only the hosts `codex` and `claude` are accepted. Only the tiers `light`, `standard`, and `deep` are accepted. Any other host or tier key is an error.
- GAL keeps no model list of its own. It checks each entry against the model list of the host CLI on this machine. For Codex, that list is `models_cache.json` under `$CODEX_HOME`, which defaults to `~/.codex`. The Codex CLI fetches it from OpenAI. For Claude, it is the newest file under `~/.claude/cache/model-catalog/`, which Claude Code fetches. A Claude entry may name a model ID such as `claude-opus-5-5` or a family alias such as `opus`. A model the host adds becomes usable as soon as the host CLI refreshes its list, without a GAL release.
- When the host list is available, the `model` must appear in it. When the `effort` is set, the list must show that the model supports it. `effort` is optional for both hosts.
- When the host list is missing or unreadable, GAL accepts the entry and leaves the decision to the host. The `model` and `effort` must still be plain tokens of letters, digits, `.`, `_`, and `-`.
- An `inherit` model takes no `effort`.
- An invalid entry affects only its own host and tier. An invalid entry is a model or effort that fails the checks above, an entry that is not an object, or a host value that is not an object. The other entries still apply. When `OPEN` selects a slot whose entry is invalid, it uses the built-in default for that slot and prints one `HOST_SUBAGENT_WARNING:` line to stderr. The line names the ignored entry, the reason, and the default model and effort.
- Malformed JSON, a `hostSubagentModels` value that is not an object, and an unknown host or tier key are still errors. The attempt stops with `host-attempt-model-policy-invalid`.

The `OPEN` step is the sole resolver. It records the resolved model, effort, tier, tier source, and override reason. The orchestrator uses the `model=` value from `HOST_SUBAGENT_ATTEMPT:` as the spawn model. It passes `--tier` with `--tier-reason` only for a reasoned manual override. Under guarded continuation, use computed tiers without conversational overrides.

### Host-Subagent Tier Rules

Task content, declared files, crate count, protected paths, and dependency count do not affect the tier. The computed tiers are:

- **Implement**: `light` for every task. A retry raises it to `standard`, as described below.
- **Test**: one tier below the accepted implement tier, with a floor of `light`.
- **Audit**: the highest of `standard`, the accepted implement tier, and the accepted test tier.
- **Retry**: any prior failed attempt for the same task and phase raises an auto-computed `light` to `standard`. More failures never raise an auto-computed tier above `standard`. A tier that is already `deep`, from accepted prerequisite evidence or a manual override, stays `deep`.
- **Tierless evidence**: accepted routed or text evidence with no recorded tier counts as `standard`, with source `prerequisite-tier-unknown`. A tierless implement prerequisite therefore gives test `light`, and audit keeps the `standard` floor. Tierless host-subagent evidence stays invalid.
- **Finalize review**: without an override, host-subagent finalize review bypasses `hostSubagentModels` and resolves model `inherit` with no effort override. The attempt log records tier `standard`, source `finalize-review`, and `model_tier_applied: no`. Routed finalize review keeps the AUDITOR route unchanged. A manual host-subagent override resolves through the model map. A lowering override stays invalid.
- **Reasoned override**: `--tier deep --tier-reason <reason>` is permitted in every host-subagent phase when the reason is non-empty. The limits on lowering overrides are unchanged.
- **Advisory**: when an earlier attempt for the same task and phase failed at `standard`, and the selected tier is still `standard`, `OPEN` prints one stable `HOST_SUBAGENT_ADVISORY:` line recommending `--tier deep --tier-reason <reason>`. The advisory never changes the selected tier or the `HOST_SUBAGENT_ATTEMPT:` record.

### Host-Subagent Spawn Contract

The SPAWN instruction sends the published manifest `spec_path`, attempt ID, phase, task, allowed files, receipt path, and write-back instructions. It does not send the spec body. The message tells the subagent to read the complete spec file before acting. CLOSE still verifies `spec_sha256` from the attempt manifest. The same instruction requires a final reply of at most 15 lines: the outcome and receipt path, plus the first error with its file and line range on failure. The reply carries no file contents, diff, or passing-test output. Acceptance evidence stays in the receipt and attempt log.

### Preflight Dispatch Flags

`gal pipeline-preflight` pins the dispatch mode with these flags:

- `--dispatch routed` or `--dispatch host-subagent` sets the pinned mode. The default is `routed`. `--dispatch host-subagent` requires `--host`.
- `--host` pins the host. It accepts `claude`, `codex`, `copilot`, `opencode`, and `agy`. Any other value is rejected. `--host agy` is accepted only for Antigravity CLI, as described in [Additional Hosts](workflows.md#additional-hosts).
- `--host-mode thin` or `--host-mode strict` sets the host mode. It requires `--dispatch host-subagent`. `thin` is supported only for `claude`. See [Host Modes](workflows.md#host-modes).
- `--host-session <host>:<session-id>` names the orchestrator session. Preflight verifies that the session matches the pinned host and the working directory. The reference must use the pinned host. `--host-session` is not accepted with `--terminal-reverify`. Without it, the recorded orchestrator binding is unavailable.

### Consumer Groups and Role Entries

The `executorRouting` object organizes agent roles into three consumer groups:

- **`planning`**: Review group containing `ARCHITECT`, `ANALYST`, `DESIGNER`, and `RELEASER`. This group feeds only the Codex native-agent projection. See [Planning Group Scope](#planning-group-scope).
- **`pipeline`**: Dispatch group containing `CODER`, `TESTER`, and `AUDITOR`. This group uses headless dispatch.
- **`research`**: Numbered research worker keys. This group uses headless dispatch. See [Research Routing](#research-routing).

All three groups inherit defaults from a shared `executors` block, which functions as the single routing authority. Legacy flat routing schemas are retired, are no longer parsed, and produce warnings. Standalone routing configuration files are no longer supported.

The literal executor names are `claude`, `codex`, `opencode`, `copilot`, and `agy`. An `executor` value must be one of these names or the name of a `combinations` entry.

Keys that begin with `_` are comments. GAL skips them silently in `combinations`, in each consumer group, in `research`, and at the top level under `executorRouting`. The `executors` block does not skip them. A flat role key directly under `executorRouting` is retired and produces a warning. Any other unrecognized top-level key also produces a warning.

### Role Entry Schema

A role entry sits under its group, for example `executorRouting.pipeline.CODER`.

| Field | Required | Type | Description |
| --- | --- | --- | --- |
| `executor` | required | string | A literal executor name or a `combinations` name. |
| `model` | optional | string | Overrides the combination and `executors` default model. |
| `effort` | optional | string | Reasoning effort. Overrides the combination and `executors` default effort. |
| `timeoutSecs` | optional | positive integer | Overrides the default timeout. A value of `0` is ignored with a warning. |
| `sshTarget` | optional | string | Remote SSH target. Set it with `remoteWorkdir`. |
| `remoteWorkdir` | optional | string | Remote working directory. Set it with `sshTarget`. |

Role keys are case-sensitive:

- `pipeline` accepts `CODER`, `TESTER`, and `AUDITOR`.
- `planning` accepts `ARCHITECT`, `ANALYST`, `DESIGNER`, and `RELEASER`.
- `research` accepts only numbered worker keys, as described in [Research Routing](#research-routing).

A role placed in the wrong group, or an unknown role, is skipped with a warning.

### Planning Group Scope

The `planning` group applies only to the four review roles `ARCHITECT`, `ANALYST`, `DESIGNER`, and `RELEASER`. Their keys must be uppercase, as in `ARCHITECT`. The slash-command names stay lowercase. During Codex agent projection, GAL looks up the `model` and `effort` that resolve for each role and writes them into the projected Codex agent definition. This lookup does not launch an executor and does not offload work.

- A direct `/gal <role>` call (isolated mode) emits `ROUTING_SCOPE: codex-native-projection-only` and a `ROUTING_NOTE`. The note says that planning configuration feeds Codex native-agent projection only, that no executor is launched, and that the host decides the actual model. This text is a static contract statement. It does not prove that any configuration was applied.
- The `executor` key in a `planning` role is still read. It names the `combinations` entry or the `executors` entry whose `model` and `effort` the lookup uses. Precedence is the inline role value, then the combination, then the `executors` default. A role with no `planning` entry gets neither value, so Codex inherits its own model. The key does not choose a process to launch.
- The `timeoutSecs`, `sshTarget`, and `remoteWorkdir` fields have no effect on planning roles, because no headless process runs for them. Set these fields only for `pipeline` and `research` roles.
- GAL does not promise that runtimes other than Codex apply the resolved `model` or `effort`. Those runtimes keep their own native-subagent behavior, with or without planning configuration.
- In-context consultation through `/<role> discuss` runs in the active session and launches no executor.

### Finalize Review Route

The plan-level finalize review runs through `gal pipeline <execution-prompt> --phase finalize-review`. It uses the existing `pipeline.AUDITOR` route and adds no new role or configuration key.

The dispatch order is fixed. The first condition that holds decides the result. An invalid `AUDITOR` route stops the review. A `host-subagent` preflight pin runs the review as host-subagent, even when a valid `AUDITOR` route exists. A valid `AUDITOR` route runs the review routed. When none of these holds, the command stops and names both fixes: re-run preflight with `host-subagent`, or configure an `AUDITOR` route. No in-session review exists, and `DEGRADED_SAME_RUNTIME` is retired.

- If the config file, the `executorRouting` key, the `pipeline` group, or the `AUDITOR` entry is genuinely absent, and no `host-subagent` pin is in effect, the command stops. A `host-subagent` pin with a passing host capability check runs the review as host-subagent instead.
- If the config file is unreadable or is not valid JSON, dispatch reports `routing-invalid` and stops. The same result applies when `executorRouting` or `pipeline` is not an object, or when the `AUDITOR` entry is malformed, has an empty `executor`, resolves to no model, or sets only one of `sshTarget` and `remoteWorkdir`. GAL does not fall back to the same runtime in these cases. For this phase, GAL does not inspect the entries of other roles.
- A missing executor, a launch failure, a timeout, a nonzero exit, a missing or empty receipt, or missing provider session evidence also stops the review. None of these cases falls back to the same runtime.
- A successful review needs a fresh non-empty receipt, an attempt log that ends in `completed`, and provider session evidence. It does not need a product diff.

Other dispatches keep their existing behavior when no host is pinned. For them, an unreadable or malformed config still degrades to `no-routing`. A pinned host stops instead.

### The `combinations` Registry

The `executorRouting.combinations` registry defines reusable executor configurations. Each entry specifies an `executor` along with optional overrides for `model`, `effort`, `timeoutSecs`, `sshTarget`, and `remoteWorkdir`. The `executor` of a combination must be a literal executor name, not another combination. A combination name cannot equal a literal executor name. Invalid combinations are rejected with a warning. For `planning` roles, only `model` and `effort` are read. Roles can reference a combination by name in their `executor` property, overriding combination values field by field. Note that `sshTarget` and `remoteWorkdir` must always be provided together.

### The `executors` Defaults Block

Entries in `executorRouting.executors` accept either string shorthands or full configuration objects:

| Field | Required | Type | Description |
| --- | --- | --- | --- |
| `model` | required | string | Default model identifier for the executor. |
| `effort` | optional | string | Default reasoning effort setting. |
| `timeoutSecs` | optional | positive integer | Execution timeout in seconds. A value of `0` is ignored with a warning. |

When resolving settings for a role, fallback order is deterministic:
**Inline role setting → Combination base → `executors[final.executor]` → `None`**.
The model resolution chain defaults to an empty string if unconfigured. If a role explicitly sets `timeoutSecs: 0`, timeout resolution yields `None` rather than falling back to defaults.

### Research Routing

The `research` group uses headless dispatch similarly to `pipeline`. In contrast, the `planning` group is verification-only and never invokes headless dispatch. Research workflows utilize three parallel workers: `RESEARCHER#0`, `RESEARCHER#1`, and `RESEARCHER#2`. The group key `"1"` routes `RESEARCHER#1`, and the key `"2"` routes `RESEARCHER#2`. Key `"0"` is skipped with a warning, because worker `#0` is always a native subagent. A role-name key such as `RESEARCHER` is skipped with a warning. Keys above `2` load, but no research dispatch reads them. A worker without a `research` entry uses the `executors.agy` default when one is set. Otherwise it runs as a native subagent. These workers run in isolation without mutual visibility. Once all workers finish, the orchestrator synthesizes findings directly. This process does not use an intermediate verification dispatch step, does not use a `verify` key in `executorRouting`, and routes only across the selected worker instances.

### Remote Execution

Remote execution parameters are configured per role inside `executorRouting` without auxiliary files. Roles in the `pipeline` and `research` groups specify `sshTarget` and `remoteWorkdir` concurrently to designate SSH endpoints and repository working directories. Roles in the `planning` group launch no headless process, so these fields do not apply to them. Because these settings represent sensitive machine-local infrastructure details, never share them across repositories.

Credentials and secrets must never be placed in `config.json`. GAL does not extract credentials from configuration files.

### Codex Approval and Sandbox Settings

Modify `config.toml` to configure Codex approval policies and sandbox settings in Codex, or select them through Codex Desktop task modes. Command exceptions are configured separately in `~/.codex/rules/*.rules`. These settings operate independently from GAL `executorRouting` and `timeoutSecs` settings. GAL never modifies Codex host settings. A matched `allow` rule runs a trusted outer RTK or GAL command outside the parent sandbox without prompting. This rule does not change the sandbox applied to a dispatched child process. For tested configurations, rule examples, validation, recovery, and rollback, see [Codex Pipeline Execution Setup](setup.md#codex-pipeline-execution-setup).

During headless dispatch, GAL launches child Codex processes with `--dangerously-bypass-approvals-and-sandbox`. The child runs without the Codex sandbox, at the same full-access trust level as the other executors, because the Codex Windows sandbox currently fails before it runs any command. See [setup.md](setup.md#known-issue-the-codex-windows-sandbox-fails). The parent Codex session's approval mode does not change how the child is launched. Denied operations are never treated as authorized. Unobservable permission states remain classified as unknown.

## Machine-Local Path Placeholders

Git filter operations (`gal clean` and `gal smudge`, detailed in [workflows.md](workflows.md)) strip machine-local paths using placeholders:

| Placeholder | Definition | Application |
| --- | --- | --- |
| `<GAL_SKILLS>` | Absolute path from the `galSkills` key. | Applied by the `gal clean` and `gal smudge` git filters. |

Path substitution applies exclusively to `galSkills`. Other configuration keys do not undergo placeholder replacement.

## Model Context Protocol (MCP) Servers

GAL aggregates MCP servers from two distinct sources, merging them into the canonical root at `~/.gal/plugins/gal/` during `gal refresh`:

| Source | Location | Description |
| --- | --- | --- |
| **Core** | `plugins/gal-core/mcp.json` | Version-controlled servers required by GAL core. Kept empty by default. Entries are added only when core functionality requires them. |
| **Personal** | `~/.gal/local/mcp.json` | User-defined servers local to the host machine. The presence of this file acts as the enablement trigger without extra configuration flags. |

Both files use the standard `"servers"` dictionary schema.

### Merge and Generation Flow

Running `gal refresh` processes MCP servers through the following sequence:

1. Translates the core `mcp.json` `"servers"` dictionary into `~/.gal/plugins/gal/.mcp.json` under the `"mcpServers"` key.
2. If `~/.gal/local/mcp.json` exists, merges its server definitions into the `"mcpServers"` dictionary. If a personal server name conflicts with a core server, the personal definition is ignored and the core configuration takes precedence. If the personal file is missing or invalid JSON, GAL preserves core servers and continues execution cleanly.
3. Writes the combined server list to `~/.gal/plugins/gal/mcp.json` conforming to the Agent Plugins standard format. In this file, `"type": "http"` is rewritten to `"streamable-http"`. Other types, including `stdio` and `sse`, pass through unchanged. The `.mcp.json` file keeps `"http"`.

Server configurations pass through without path placeholder substitution. The only change is the `type` rewrite in step 3. Environment variables in server configs (`${ENV_VAR}`) are resolved dynamically by MCP host runtimes during process launch. Define these variables within the host shell environment rather than in `config.json`.

Configuration overrides are not supported via auxiliary files. To modify core server parameters, edit `plugins/gal-core/mcp.json` and follow the [development refresh setup](../CONTRIBUTING.md#refreshing-a-development-checkout) from the checkout. To modify personal servers, edit `~/.gal/local/mcp.json` and rerun `gal refresh`. Runtimes like Claude Code require a restart or plugin reload to register configuration updates.

The personal MCP layer is merged during local `gal refresh` operations. Build outputs for public marketplace snapshots omit personal configurations entirely.

### Runtime Support Matrix

GAL does not inject MCP server configurations into external application directories, nor does it edit third-party settings files. Runtimes discover servers when loading GAL as a plugin:

| Runtime | Configuration Target | Integration Status |
| --- | --- | --- |
| Claude Code | `.mcp.json` | Supported natively. |
| OpenAI Codex | `.mcp.json` | Supported natively. |
| GitHub Copilot | `mcp.json` | Supported natively. |
| Google Antigravity | None | Not officially verified within plugin containers. |
| opencode | None | Not supported. opencode does not load Markdown plugins, and file projection does not include MCP configurations. |

"Supported natively" indicates GAL produces the configuration file expected by the runtime plugin loader. Actual loading depends on runtime support and requires completing registration steps in [setup.md](setup.md).

GAL never modifies host-managed configuration files such as `claude_desktop_config.json`, `~/.copilot/mcp-config.json`, `~/.codex/config.toml`, `opencode.json`, or `mcp_config.json`. These files remain user-managed. Configure application-wide tools directly in the respective runtime configuration file.

### Example: Custom MCP Server

The example below illustrates registering custom MCP servers via `~/.gal/local/mcp.json`. Multiple instances of a single tool can be registered with different environment variables. The `postgres-mcp` package runs via `uvx`:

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

Save this content to `~/.gal/local/mcp.json`, export `POSTGRES_MCP_APP_URI` and `POSTGRES_MCP_ANALYTICS_URI` in your shell, and run `gal refresh`. Both database servers will appear in generated plugin manifests.

## Planning and research language

For each call, planning and research use the explicit language instruction in that call, then the detected request language, then `en` as a fallback. The retired `planLanguage` key has no effect. `gal doctor` reports it and asks you to remove it. Legacy `gal:planning-authority` metadata is a plain Markdown comment. External legacy files, including old drafts and receipts, are not migrated.

## Usage Accounting Inputs

### Source archive boundary

Before removing a worktree with a bound run, finalize runs `gal finalize-check <plan-or-prompt> --archive --run <run-id> --source-worktree <absolute-path> --boundary worktree-remove`. The collector derives the source set from the run association, plan scope, and registered sources. It includes the plan, prompt, mistake register, orchestrator binding, runtime scope, registered receipts and outputs, evidence, and usage. It does not copy the whole worktree. The archive records the archive set and to-delete set separately.

Immediately before removal, `gal finalize-check --verify-archive --archive-proof <archive-proof-id> --run <run-id> --source-worktree <absolute-path> --source-set <source-set-id> --boundary worktree-remove` checks that writers have stopped, source membership and digests are unchanged, and the archive is readable. A refusal stops removal. The proof and verification records live in the Git common directory under `gal/archive/v1/`, outside the verified source set. The closeout record retains proof identity and verification arguments after the prompt is deleted. Successful verification prints the matching `terminal_operation_id` without requiring `gal report`.

Archiving closes source publication. GAL refuses publication to a closed run. Reopening or changing sources requires another archive before deletion. This boundary does not intercept Git commands the owner runs directly. `--archive`, `--verify-archive`, full mode, and `--hygiene-only` are mutually exclusive. Archive modes produce no full or hygiene-only pass receipt and grant no additional deletion authority. The orchestrator runs the existing removal command.

Archive contents redact credentials, authorization headers, and known secret values. They retain the redaction rule version, scope, original lengths, and original hashes. Unknown environment variables and account data are not collected automatically. Archives stay local in the repository's Git common directory, with no automatic remote transfer or Git tracking.

When neither the preflight receipt nor `gal finalize-check <plan-or-prompt> --retired-run` gives a run, and no worktree proof exists, finalize skips archive commands and calls `gal pipeline-clean <plan-or-prompt>` with two arguments. After a worktree archive, main archives with that worktree proof also when main has no `run_id:` line. The two-argument form refuses a scope with a bound or unknown run association. It also refuses when the Git common directory holds a worktree archive or a closure of the same scope, or when that store cannot be read. If cleanup returns `refused`, finalize records the result in the report. The owner handles those scopes manually. `retired_run: none` and a missing `run_id:` line are the only no-run case. A refusal of `gal finalize-check <plan-or-prompt> --retired-run` stops finalize and is never treated as a missing run. If `gal` was rebuilt or upgraded after the pipeline ended and before finalize, that command refuses because the executable binding differs. Run finalize with the `gal` version that ended the pipeline.

Usage accounting reads two optional per-run files when you run `gal usage collect`. Neither file belongs to `~/.gal/config/config.json`, and neither file carries token or cost counters. The contract is [`usage-accounting.md`](../plugins/gal-core/conventions/usage-accounting.md).

```text
gal usage collect --run <run-id> [--binding <path>] [--rates <path>]
```

### Binding File (`--binding`)

The `--binding` flag is optional when preflight recorded the orchestrator binding. Pass `--host-session <host>:<session-id>` to `gal pipeline-preflight`, and preflight verifies that session against the pinned host and the working directory. When it verifies, `gal usage collect --run <run-id>` without `--binding` collects from that recorded binding. When preflight recorded no binding, the collection fails and names the reason, and `--binding` is then required.

The binding file names the run, the host session, and the source window. It is a JSON object with exactly these fields: `run`, `host_session`, `billing_mode`, `role`, `window`, and an optional `cursor`.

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

- Any other field fails the collection. This rule covers counter fields such as `input_tokens` and assessment fields.
- The `run.run_id` value must equal the `--run` value.
- When `host_session` differs from the host session in the run identity, the collection fails as a rebind conflict. It fails before any source is read.

### Rate Set File (`--rates`)

The rate file is an owner-supplied rate set. The schema version is `1`. GAL does not fetch rates.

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

- Rates key on provider, observed model, billing mode, and unit. A configured routing name never replaces the observed model.
- Prices are decimal strings. A negative price fails the parse. A request price cannot price token counters.
- Without a rate file, every rate-derived estimate stays unknown, for example `estimate: unknown`.
- A changed rate set creates a new snapshot. The earlier snapshot does not change. A changed rate set changes only the estimates. Unit totals, such as 160 for a retried task and 200 for an inclusive parent, do not change.
- `gal usage report` reads stored records only. `gal usage assess` takes an assessment input and no binding or rate file.

## Memory Harvesting (`memoryHarvest`)

Memory harvesting captures operational lessons learned by models during active sessions, persisting them into repository files to retain context across session restarts:

- **Disabled by default**: Enable by setting `config.json#memoryHarvest.enabled: true`. If omitted or set to `false`, the feature remains inactive.
- **Bounded exploration**: GAL never parses, indexes, or scans global chat histories or local session dumps for candidates.
- **Context-bound and de-identified**: Candidate lessons must reference concrete repository files. Candidates are sanitized to strip raw conversation logs, secrets, machine-local paths, and personal notes.
- **Human approval required**: Harvested candidates can only be reviewed and accepted during `/gal wrap-up`. Unapproved candidates are discarded without touching disk. Approved entries are recorded in the active plan's handoff notes as advisory task context.
- **Promotion to documentation**: Memory harvest approval does not automatically alter documentation. Approved notes require independent verification during `/gal finalize` before promotion into `docs/`.

## Local Customizations

### Personal Directory Root (`~/.gal/local/`)

User-specific assets reside in `~/.gal/local/`. These assets are rendered into the canonical root and projected across all active runtimes. GAL reads from `local/skills/`, `local/mcp.json`, and `local/conventions/`, but **never modifies, creates, or deletes files inside user-managed directories**. Multi-machine file synchronization is managed by the user.

#### Directory Layout

```text
~/.gal/local/
  skills/
    <skill-name>/
      SKILL.md          ← Personal skill definition (read-only for gal)
  mcp.json              ← Personal MCP servers (read-only for gal)
  conventions/
    <lang>.md           ← Personal language coding convention (read-only for gal)
```

#### Activation

Activation is determined strictly by file existence without requiring configuration flags. Placing files within `~/.gal/local/` activates personal overlays. If directories or files are missing, output generation matches default core behavior exactly.

#### Precedence and Collisions

- Personal skills are evaluated after core skills. If a personal skill shares an identifier with a core skill, the personal version is skipped and the core skill takes precedence.
- Personal MCP servers are merged into the canonical `.mcp.json`. Name collisions resolve in favor of core definitions.
- Running `gal doctor` reports personal skill counts, active convention files, and any definitions skipped due to name collisions.

### Coding Style Conventions

Core GAL templates do not impose personal coding styles. Custom styling can be applied to target repositories through three mechanisms:

#### Source 1: Personal Convention Files (Repository-Wide)

Copy `plugins/gal-core/templates/csharp-convention.example.md` to `~/.gal/local/conventions/csharp.md` and customize rules. Accepted file stems are strictly limited to `csharp`, `typescript`, or `go`. The `typescript` file applies to projects listing either TypeScript or JavaScript in their `Language` setting, but the file stem must remain `typescript`. If you previously relied on generic naming, rename files to match approved stems. When `gal render-adapters` runs in a repository with a matching `Language` value in `.dev/project.md`, rules are injected into adapter instructions similarly to built-in conventions.

#### Source 2: Installed Plugin Discovery (Zero Configuration)

If your coding runtime contains official language plugins, run `gal render-adapters` in the target repository. GAL matches plugin metadata against the repository's `Language` field, rendering a **Detected Language Skills** instruction block that references the installed plugin. GAL never copies external plugin source code, nor does it install, update, or remove plugins. Run `gal render-adapters` after installing new runtime extensions to update detection references.

#### Source 3: Personal Skills (On-Demand Loading)

Create a custom skill under `~/.gal/local/skills/<name>/SKILL.md`. Claude Code requires a restart to index new skill directories. Other runtimes detect files on their subsequent read cycle. These skills load only when explicitly invoked by name, avoiding global context pollution.

#### Selecting a Customization Source

For standard setups with official plugins installed, choose Source 2 for zero-maintenance integration. Choose Source 1 when you need consistent, enforced team conventions across projects. Use Source 3 for specialized, ad-hoc agent workflows.

#### Fallback Behavior

If a repository's `Language` metadata matches no convention file or plugin, generated adapters omit language convention blocks. This represents normal operational fallback rather than an error condition.

#### Disabling Automatic Conventions

To disable automatic convention injection from Sources 1 and 2, add the row `| Personal Conventions | off |` to the `Tech Stack` table in `.dev/project.md`. Public repositories should enable this setting to prevent machine-local configurations from leaking into committed adapters. Source 3 skills remain available for on-demand use.

### Local Command Overlays (`SKILL.local.md`)

To customize command skills locally, create `plugins/gal-core/commands/<command>/SKILL.local.md`:

- The file is gitignored and treated as user-owned configuration.
- During build routines, contents of `SKILL.local.md` are appended to the generated `SKILL.md`.
- Never edit `plugins/gal-core/commands/<command>/SKILL.md` directly. That file is regenerated automatically during projection.
- `SKILL.local.md` supplies supplementary prompt instructions only. Do not include front matter blocks.

### External Notes Integration (`local-notes`)

Connecting external personal notes is entirely optional. GAL maintains strict separation between repository state and private note vaults. Core functionality does not depend on external note stores. The portable specification is detailed in [`optional-capabilities.md`](../plugins/gal-core/conventions/optional-capabilities.md). Notes integration is disabled by default and engages only after local backend availability is verified.

If a notes backend is unavailable, unconfigured, or offline, the system degrades gracefully to standard repository workflows without throwing errors. Only explicitly connected backends can perform reads or writes at authorized workflow checkpoints. Notes integrations are never prerequisites for core features. Repositories without note backends function identically to connected repositories, minus access to private vault context.

Supported backend implementations include Obsidian (`coddingtonbear/obsidian-local-rest-api`), Logseq (`ergut/mcp-logseq`), Joplin (`joplin-mcp`), generic Markdown directories (`vault-mcp`), and `SeekLink` for CJK-focused retrieval. Feature parity varies across implementations.

Repository research documents are stored in `.dev/research/` by default.

### In-Context Role Dispatch

The architect, analyst, designer, and releaser command skills use `gal consult-script <role>` for in-context consultation. This dispatch is local and does not use the SSH pipeline executor route. The retired `/gal discuss <role>` form returns an error with the standalone command to use.
