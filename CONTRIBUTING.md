---
type: Policy
title: Contributing to GAL
description: Contribution guidelines for GAL, covering branching conventions, commit standards, build and test gates, and review checklists.
tags:
  - contributing
  - commits
  - gates
  - review
status: stable
---

# Contributing to GAL

GAL consists of a Rust workspace and a collection of document-driven workflow contracts. Before making code changes, read [architecture.md](docs/architecture.md) to understand system structure and layer boundaries. Verify all changes against the verification gates described below. The governing workflow contract is [`coding.md`](plugins/gal-core/workflows/coding.md).

## Branches and Commits

- Create a feature branch from `main` and submit a pull request. Repository convention permits solo planning documents to be committed directly to `main`.
- Use scoped Conventional Commits, such as `feat(gal-engine): ...`, `refactor(projection): ...`, or `docs(...): ...`.
- Keep each commit focused on a single, independently revertible logical change.
- The pre-commit hook enforces the naming gate, `.dev/` commit policies, and personal-path leak checks. Ensure the `gal` executable is available on your `PATH` when triggering pre-commit hooks.

## Build and Test

Run the full verification suite locally. Keep the build cache and runtime generations inside the canonical source worktree:

```text
CARGO_TARGET_DIR=target/gal-pipeline/cargo-target cargo build --bin gal
cargo test --workspace
cargo clippy --workspace
cargo fmt --check
gal naming-gate
gal comment-gate
gal render-adapters
```

Every check must pass cleanly. Running `gal render-adapters` consecutively must produce an empty diff.

Unit tests belong in a `mod tests` block at the bottom of the corresponding source file. Integration tests belong in `crates/<crate>/tests/`. Test files under `crates/gal-engine/tests/*.rs` must not contain the words `install`, `setup`, `update`, or `patch` in their filenames. On Windows, executables matching those keywords trigger UAC elevation heuristics and raise spawn error 740 unless an `asInvoker` manifest is present.

When a source worktree needs a GAL executable, build incrementally with the private target directory shown above. Publish the verified executable as a new immutable generation under `target/gal-pipeline/bin/<sha256>/`. Never overwrite a generation. Validate package-manager release artifacts in an isolated fixture. Only the package manager installs or promotes a release in the shared installation. Source worktrees do not install or replace shared executables or projections. For handoff and rebind rules, see [`self-bootstrap.md`](plugins/gal-core/conventions/self-bootstrap.md). For projection lifecycles, see [projection.md](docs/projection.md).

## Contributor Gates

Non-trivial changes must advance through the standard lifecycle sequence: planning, deep planning (when required), plan refinement, human review and approval, prompt generation, implementation, testing, auditing, and finalization. Any work touching a Protected Path requires a reviewed and approved plan beforehand. The authoritative Protected Paths list is maintained in `.dev/project.md`.

Before submitting changes for review, verify that:

- Changes adhere to defined crate boundaries and dependency rules.
- The public CLI surface remains identical across all supported runtimes.
- Generated adapters remain perfectly synchronized with source templates in `plugins/gal-core/`.
- All newly added or modified tests were executed and passed. Do not mistake skipped tests (`NotRun`) for passes.
- Documentation accurately reflects current behavior without duplicating rules defined in authoritative files.
- Identifiers and terms strictly follow canonical definitions in [`docs/glossary.md`](docs/glossary.md).

## Conventions and Workflow Contracts

Consult the contract file relevant to your task before writing code. These documents serve as the authoritative standard for system behavior.

| Contract | When to read it |
| --- | --- |
| [`workflows/coding.md`](plugins/gal-core/workflows/coding.md) | Before starting implementation work. This is the mandatory coding workflow. |
| [`workflows/doc-sync.md`](plugins/gal-core/workflows/doc-sync.md) | When code changes require documentation impact analysis. |
| [`workflows/research.md`](plugins/gal-core/workflows/research.md) | When executing `/gal research` or `/gal deep-research`. |
| [`conventions/rust.md`](plugins/gal-core/conventions/rust.md) | Before making changes to Rust crates or Cargo configurations. |
| [`conventions/naming.md`](plugins/gal-core/conventions/naming.md) | When introducing or renaming crates, modules, CLI commands, configuration keys, or agent roles. |
| [`conventions/task-atomicity.md`](plugins/gal-core/conventions/task-atomicity.md) | When decomposing plans into atomic `T-NN` tasks. |
| [`conventions/task-quality.md`](plugins/gal-core/conventions/task-quality.md) | When drafting task requirements. The pipeline task linter reads this file directly. |
| [`conventions/open-questions.md`](plugins/gal-core/conventions/open-questions.md) | When defining or closing open questions (`## Open Questions`) across classes H, A, and F. |
| [`conventions/handoff-notes.md`](plugins/gal-core/conventions/handoff-notes.md) | When documenting task handoffs or handling retry authorizations. |
| [`conventions/token-budget.md`](plugins/gal-core/conventions/token-budget.md) | Complete token budget policy. A brief summary is included below. |
| [`conventions/minimalism.md`](plugins/gal-core/conventions/minimalism.md) | When evaluating whether a new abstraction or configuration option is necessary. |
| [`conventions/core-vs-personal.md`](plugins/gal-core/conventions/core-vs-personal.md) | When deciding between core contracts and the personal overlay layer. |
| [`conventions/self-bootstrap.md`](plugins/gal-core/conventions/self-bootstrap.md) | When building private executable generations, validating release fixtures, or promoting a stable-shim release. |
| [`conventions/working-hours.md`](plugins/gal-core/conventions/working-hours.md) | When checking whether Wrap-up Time or Hard Stop rules apply. |
| [`conventions/optional-capabilities.md`](plugins/gal-core/conventions/optional-capabilities.md) | Before adding optional external integrations. Defines the five-state preflight check and graceful degradation rules. |
| [`conventions/usage-accounting.md`](plugins/gal-core/conventions/usage-accounting.md) | When recording or reporting usage of dispatched work and shared account capacity. |
| [`conventions/writing-quality.md`](plugins/gal-core/conventions/writing-quality.md) | When writing human-facing messages or durable prose. Defines the checker and self-review rules. |

## Token Discipline

The following practices apply to all human contributors and automated agents working in this repository. The authoritative policy is defined in [`conventions/token-budget.md`](plugins/gal-core/conventions/token-budget.md):

- **Avoid reading generated files**: Do not inspect generated adapters (`AGENTS.md`) or build artifacts (`bin/`, `obj/`) unless specifically auditing adapter generation. These files are large, change frequently, and carry no information beyond their source templates.
- **Perform targeted file reads**: Inspect only files specifically named in the active task or direct dependencies of those files. Avoid loading the entire codebase into model context during cold starts.
- **Report failures concisely**: For build commands, print only the first error with its file and line number, followed by a single summary line. For test runs, print only failing test names and assertion failures. For linters, print only violated rules and matching file locations. When full logs are needed, save them to disk and inspect relevant slices instead of loading entire logs into context.
- **Handle context pressure systematically**: If context limits approach exhaustion mid-task, take three actions. First, record the current task name, the last completed action, and key decisions under `### Handoff Notes` in the active plan. Second, update the plan row in `.dev/state.md` under `## Session Continuity`, setting `Stopped At` and `Next Step`. Third, do not create standalone `CONTEXT.md` files. State must remain consolidated within the active plan and `.dev/state.md`.

## Writing Quality Checks

The repository uses a pinned textlint workspace for English, Taiwan Traditional Chinese, and Japanese. This is a contributor development tool. Installed GAL binaries and downstream projects do not need this checkout's Node workspace, and this tool adds no GAL configuration key. End users do not install it through [`docs/setup.md`](docs/setup.md) or [`docs/configuration.md`](docs/configuration.md).

CI pins Node.js 24.21.0 in `.github/workflows/writing-quality.yml` and `.github/workflows/ci.yml`. The `tools/writing` package accepts Node.js `>=20.0.0`. In each new worktree, run `npm ci --prefix tools/writing` once, then run the required check from the repository root:

```text
npm ci --prefix tools/writing
node tools/writing/check.mjs --required
```

For a file check, pass paths with `--files`. The wrapper resolves a valid explicit `--locale` first, then supported `lang` front matter, then known managed paths. Accepted explicit values are `en`/`en-US`, `zh-TW`, and `ja`/`ja-JP`. Unknown paths need valid metadata or an explicit locale. Invalid metadata causes an operational failure unless a valid explicit override makes it unused. Required mode selects each file separately and rejects `--locale`. The official MCP caller resolves this precedence before choosing its trusted JSON `--config`. A virtual filename does not choose a locale. See [`tools/writing/README.md`](tools/writing/README.md) for the bounded metadata grammar and MCP commands.

The wrapper publishes immutable terminology snapshots for the current document root. Before direct CLI/MCP use, run `node <absolute-path-to-terms.mjs>` with that document root as the working directory. The absolute path must identify the trusted installed script. Direct routes reject missing, corrupt, or stale snapshots. A run never repairs the submitted prose automatically. Diagnostic suggestions identify a policy source and remain manual, even when a replacement string is available.

The default wrapper transport is `cli`. To obtain the same complete report through official MCP, run `node tools/writing/check.mjs --transport mcp --files <paths...>` from this repository root. Place `--transport` and any `--locale` before `--files`, which consumes the remaining paths. Required mode also accepts `--transport mcp`. Both transports retain finding suggestions and sources, versions, profile/config hashes, input hashes, terminology provenance and skipped checks. Reports identify the transport. When the handshake succeeds, they also record the MCP server name and version. Raw textlint CLI/MCP commands expose upstream diagnostics rather than this complete report.

Exit code `0` means the check completed without hard findings. Exit code `1` means it completed with hard findings. Exit code `2` means the check could not complete. Advisory findings alone do not block the required checker gate. If an optional checker is unavailable during ordinary writing, continue per-message self-review and disclose the limitation once until availability or its effect on delivery changes. An unavailable, crashed, or timed-out required check blocks its gate. Report the blocking location or how to restore the tool.

See [`tools/writing/README.md`](tools/writing/README.md#terminology-data) for the `schemaVersion=1` terminology-data fields and the separate report structure. See [`tools/writing/rule-provenance.md`](tools/writing/rule-provenance.md) for exact dependency versions, rule ownership, and provenance.

## Maintainer Subcommands

The following maintenance subcommands are reserved for repo maintainers and release workflows:

| Subcommand | Responsibility |
| --- | --- |
| `gal restore [--yes]` | Restores the source repository to the local `refs/gal/last-good` recovery commit. |
| `gal release --version <v>` | Generates release artifacts, including `checksums.txt`, `artifact-manifest.json`, and package manager manifests. |
| `gal release-notes` | Generates release notes from merged changes. |
| `gal marketplace-snapshot --source <dir> --out <dir>` | Exports the public marketplace plugin tree. Emits only core assets without personal configurations or host binaries. |
| `gal naming-gate` | Enforces term registry rules during pre-commit checks. |
| `gal comment-gate [--all-warnings] [--base <rev>]` | Checks that Rust comments state reasons. The pre-commit hook runs it only in a repository whose `.dev/project.md` lists `gal comment-gate` among the verification commands, and there an error blocks the commit. Warnings cover only the lines that differ from the base. |
| `gal translation-freshness` | Evaluates translation freshness across `docs/i18n`. |

### Refreshing a development checkout

`gal refresh` deploys the contract embedded in the running binary. In each new PowerShell terminal, run these lines from the GAL worktree root. Replace `target\debug` with the actual build directory if it differs, and repeat the setup after switching worktrees or changing PATH.

```powershell
$env:Path = "$PWD\target\debug;$env:Path"
$env:GAL_REFRESH_PATH = $env:Path
```

For a POSIX shell, use:

```sh
export PATH="$PWD/target/debug:$PATH"
export GAL_REFRESH_PATH="$PATH"
```

After each change to core skills or GAL code, run the following from the same worktree root:

```sh
cargo run --locked --bin gal -- refresh
```

Cargo builds the embedded contract and runs refresh. On Windows, Cargo changes the child PATH, so refresh uses the saved `GAL_REFRESH_PATH` to check which binary the terminal resolves. A stale snapshot can produce an incorrect check. For an isolated deployment, append `--root <absolute-path>` using an existing directory that does not overlap shared destinations. Automation must not install or replace the shared binary.

### Restoration Behavior (`gal restore`)

| Target | Restoration Behavior |
| --- | --- |
| **Source layer** | Resolves `refs/gal/last-good` first, then executes `git reset --hard` to that commit and `git clean -fd`. Reverts the working directory to match the selected commit, removing untracked files. |
| **Derived layer** | Remains unchanged. Run the development refresh above from the restored worktree to rebuild it. |

The `gal restore` command never transfers machine-local settings between environments.

**Canonical recovery ref and compatibility input**: `/gal finalize` updates the local movable ref `refs/gal/last-good` to the landing commit. `gal restore` uses this ref whenever it exists. If it exists but does not resolve to a commit, restore fails closed and does not consult the legacy input or guess `HEAD`. Only when the canonical ref is absent may restore read the exact legacy migration input `refs/tags/gal-last-good`. Other tags are not considered.

**Safety backup**: Before making any modifications, `gal restore` creates a backup branch named `gal-restore-backup-<ts>` at current `HEAD`. This check is mandatory. If the backup branch cannot be created, execution aborts immediately without modifying the working tree.

**Preview and migration boundaries**: Without `--yes`, restore reports the selected baseline and pending changes, then exits without changing refs, `HEAD`, or the worktree. A legacy-only preview warns that migration is needed but does not create the canonical ref. With `--yes`, restore first creates the `gal-restore-backup-<ts>` branch at current `HEAD`, then creates `refs/gal/last-good` from the legacy commit using create-only compare-and-swap, and only then resets and cleans. A failed or raced ref creation stops before reset. Restore never changes or deletes the legacy tag.

**Verified cleanup order**: Keep the legacy tag until `refs/gal/last-good` has been verified to resolve to the intended commit. After verifying the canonical ref and confirming recovery works, remove the legacy tag locally if desired. Remote cleanup is a separate manual operation and must happen only after verifying the local migration and any required remote recovery copy. GAL does not delete, push, or force-update remote refs automatically.

The canonical ref is local state. Default push, fetch, and Sync do not transfer `refs/gal/*`. Explicit custom refspecs and `git push --mirror` can transfer it. Version release tags and `vMAJOR.MINOR.PATCH[-PRERELEASE]` release triggers are unchanged.

## Source Worktree Runtime and Release Boundary

Each source worktree keeps its pipeline build cache and immutable runtime generations under its own canonical `target/gal-pipeline/` directory. Pipeline coordinator state lives under `.dev/pipeline/<plan-scope>/` in the same worktree. These private roots isolate source worktrees from each other and from the installed GAL used by downstream repositories.

Before release, validate package-manager artifacts in an isolated fixture. Install the candidate artifact into the fixture, verify its version and runtime behavior there, and keep the fixture separate from the shared installation. Source worktrees do not promote or replace the installed shim. The shared shim changes only through a package-manager release. Source updates use private immutable generations and safe rebinds. Continue using the installed GAL for downstream repositories.

## Troubleshooting

### Lock-File Write Order

During projection, `update_skills()` saves the lock file before `update_commands()` completes. If execution halts between these steps, `plugins.lock.json` might list registered opencode agents while commands remain unlinked. This state is safe to recover from. Because `gal refresh` is idempotent, running it again brings the system to a fully consistent state.

### Stale Skill Directories

The directory `~/.config/opencode/skills/` is tracked in `legacy_paths`. If GAL ownership is confirmed via lock-file attribution, a `.gal-managed` marker, or a verified symlink target, `remove_if_gal_owned_dir` removes it automatically. If the directory predates lock-file tracking and contains no ownership markers, the safety check leaves it untouched, causing `gal doctor` to report an unmanaged directory. Verify that the folder contains only outdated GAL projections, then remove it manually:

```powershell
Remove-Item -Recurse -Force "$env:USERPROFILE\.config\opencode\skills"
```

This safety check prevents accidental deletion of personal user files located in projected directories.

## Development Helper Skills

GAL includes several built-in skills to support code implementation and technical writing:

| Skill | Purpose |
| --- | --- |
| [`result-pattern`](plugins/gal-core/skills/result-pattern/SKILL.md) | Applying the Result pattern for expected operational failures while reserving exceptions for system faults. |
| [`structured-logging`](plugins/gal-core/skills/structured-logging/SKILL.md) | Structuring log fields, selecting appropriate log levels, and standardizing log output. |
| [`markdown-formatting`](plugins/gal-core/skills/markdown-formatting/SKILL.md) | Standardizing Markdown formatting and style across project documentation. |
| [`doc-coauthoring`](plugins/gal-core/skills/doc-coauthoring/SKILL.md) | Collaborating on technical proposals, specifications, and design documents with users. |
| [`doc-sync`](plugins/gal-core/skills/doc-sync/SKILL.md) | Maintaining the NDJSON structure map and detecting code-to-documentation drift. |
| [`local-first-search`](plugins/gal-core/skills/local-first-search/SKILL.md) | Querying local repository files first before consulting external notes or backends. |
| [`defuddle`](plugins/gal-core/skills/defuddle/SKILL.md) | Extracting clean Markdown from web pages to minimize token consumption. |
| [`mcp-builder`](plugins/gal-core/skills/mcp-builder/SKILL.md) | Building and testing custom Model Context Protocol (MCP) servers. |
| [`install-gal`](plugins/gal-core/skills/install-gal/SKILL.md) | Installing and verifying the `gal` binary in new environments. |
| [`adversarial-review`](plugins/gal-core/skills/adversarial-review/SKILL.md) | Methodologies used by review roles to audit implementation plans, diffs, and architectural claims. |
| [`opencli-research`](plugins/gal-core/skills/opencli-research/SKILL.md) | Retrieving structured external data using OpenCLI to reduce token overhead. |
| [`text-flowcharts`](plugins/gal-core/skills/text-flowcharts/SKILL.md) | Documenting branching workflows and multi-step processes as monospaced text diagrams. |
| [`git-commits`](plugins/gal-core/skills/git-commits/SKILL.md) | Drafting Conventional Commit messages that conform to repository standards and creating commits. |

## Optional Local Review Tooling

The optional `security-guidance` plugin provides automated pattern matching, turn-by-turn diff analysis, and commit-triggered security reviews for Claude Code. The plugin operates advisory-only: it never blocks writes or commits, and it is not a required CI check. Contributor accounts absorb all token usage associated with plugin evaluations.

The plugin requires Python 3.7+ for basic hooks and Python 3.10+ for agentic evaluations. On initial execution, it provisions a virtual environment at `~/.claude/security/`. On Windows systems, verify that `python3` resolves to a valid Python installation rather than the Windows Store app alias. If the tool reports an issue related to a GAL trust boundary, cross-reference the findings with [SECURITY.md](SECURITY.md). Disclose vulnerabilities in releases privately using the security advisory process.
