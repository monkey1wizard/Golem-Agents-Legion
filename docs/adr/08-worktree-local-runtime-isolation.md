---
type: ADR
title: Worktree-Local Runtime Isolation
description: Defines immutable source-worktree runtimes and preserves package-manager ownership of shared GAL installations.
tags:
  - cli
  - runtime
  - worktree
  - isolation
status: stable
---

# Worktree-Local Runtime Isolation

## Context

Source worktrees need to build and validate GAL without changing the executable, projections, or gate validity observed by another worktree or a downstream repository. A mutable shared executable and a machine-global build lease couple otherwise independent worktrees. Downstream repositories still require the package-manager-installed executable.

## Decision

Use two execution lanes. A source worktree builds and runs a private immutable generation below its canonical worktree at `target/gal-pipeline/`. Cargo writes to `target/gal-pipeline/cargo-target/`. Published executables use their SHA-256 address under `target/gal-pipeline/bin/<sha256>/gal[.exe]`. A generation is revalidated and reused when its binary inputs are unchanged. A new generation is built and bound only at a safe new segment. Existing generations are never replaced in place.

Name the lanes `source-worktree` and `downstream-installed`. `CoordinatorState.execution_binding` is the only durable binding authority. Trusted receipts carry the deterministic digest of that binding. Before a trusted action, validate the binding, executable path and hash, and receipt digest. Missing or mismatched binding evidence stops the action. A safe-segment rebind points to a new immutable generation and retains earlier executable bytes.

The installed `gal` remains the stable guarded-entry shim. For a source worktree, every trust-bearing command hands off to the bound private executable before handler entry or trusted gate-result writing. The worktree is the nearest ancestor of the start directory that is a GAL source checkout, else the git top-level directory, else the start directory. A command started in any subdirectory therefore uses the root's binding. Bindings and receipts record executable and root paths in one normalized form, without the Windows verbatim prefix `\\?\` and with `/` separators. Each guarded attempt binds the executable's canonical path and SHA-256. A requested absolute executable path that differs from its canonical path is rejected when any component differs only by letter case. On Windows, another spelling such as an 8.3 short name is accepted only when every existing path component is neither a symbolic link nor a reparse point and the file identity equals that of the canonical path. Any other difference, or any metadata or identity read that fails, is rejected as a link or junction escape. Containment and lane classification always use the canonical path. Consumers rehash the executable and recompute the binding digest before trusting evidence. Coordinator-scoped receipts must match the current coordinator binding and fail closed when that state is missing, malformed, stale, or mismatched.

Downstream repositories continue to use the package-manager-installed GAL. Package managers alone install and promote the shared binary. Source builds, tests, pipeline runs, and finalize runs do not write shared binary, plugin, skill, cache, installation, or projection targets. Explicit acceptance roots must be private to the worktree or owned by a fixture.

Private-build writers serialize only within one canonical worktree. Safe rebinds retain prior immutable generations for earlier evidence. A rebuild or rebind is allowed only at a safe new segment with no active attempt, unconsumed checkpoint, or unrecovered projection journal.

## Consequences

Source-worktree gates use an immutable, hash-addressed executable, while downstream repositories retain the installed runtime. Receipt identity and scope are checked again at consumption. A shared installation is changed only through the package manager. Earlier immutable executable bytes remain available to validate evidence bound to them.

## Relationship to Earlier Decisions

ADR 03 remains authoritative for package-manager ownership, binary content hashes, and canonical machine-configuration resolution. This ADR supersedes its machine-global build-lease decision for source-worktree builds and its shared-binary assumption for source-worktree pipeline gates. The lease decision remains applicable only where a machine-global lifecycle operation still requires it; source-worktree private builds do not use that lease.

## Amendments

2026-10-21. No machine-global lifecycle lease is implemented, so the lease that ADR 03 describes has no runtime counterpart. Package managers own installation of the shared binary. A source-worktree build takes only the per-worktree build lock at `target/gal-pipeline/build.lock`, which `crates/cli/src/commands/pipeline_execution.rs` acquires exclusively before it builds into `target/gal-pipeline/cargo-target/`.

2026-12-09. Removing a source worktree also removes its `target/gal-pipeline/bin/` generations, so the executable that a success handoff names would no longer exist for the finalize steps that follow. Builds and execution still use `target/gal-pipeline/bin/<sha256>/gal[.exe]` in the worktree. Before the worktree is removed, the `worktree-remove` boundary archive keeps a read-only copy of the handoff's executable at `<git-common-dir>/gal/retained-bin/<sha256>/gal[.exe]`. The copy is published only after its bytes hash to the directory name, and an existing copy is never replaced. Receipt and handoff checks that rehash an executable read the recorded path while it exists, and otherwise read this copy. `crates/cli/src/commands/pipeline_execution.rs` owns the copy and the fallback read.

2026-12-09. A success handoff names one executable, and the `PATH` shim of a GAL source worktree hands every later `gal` call to a generation built from that worktree's current source. So a rebuild after the pipeline ended made the handoff unreadable, and finalize could not run with a corrected `gal`. A retired run may now be rebound to a newer private generation of the same worktree. Verifying the success handoff derives the rebind, and only at the `pipeline-terminal` boundary. The running executable must be `target/gal-pipeline/bin/<sha256>/gal[.exe]` of that worktree, under the directory that its own SHA-256 names. `crates/cli/build.rs` bakes `GAL_GIT_COMMIT` into it: the full SHA of HEAD, with `-dirty` appended when any tracked or untracked path outside `.dev/` has a change. That commit must be in the repository and contain the verified head. An empty, short, unresolvable or dirty build commit refuses. The `.dev/` exclusion applies only to this rebind marker. `GAL_GIT_STAMP` and `gal --version` still count every change. Nothing under `.dev/` is a build input. A test fails if any Rust source of the workspace starts to embed a `.dev/` path, also through a macro call split over several lines, or if a Cargo build script names one. The baked value is padded with `#` to a fixed 48 bytes, and the runtime trims the padding. The archived coordinator must hold no active attempt, no unconsumed checkpoint, and no pending projection. Receipts written under the rebind carry five lines: `rebind_source: retired-handoff` and the `from` and `to` executable paths and SHA-256 values. A receipt without these lines renders and parses as before. Only finalize opts in to a rebind, and each caller opts in by calling a `*_for_finalize` name. The callers are `--retired-run`, the `pipeline-handback-check` replay, the finalize gate and its documentation custody, the merge-step receipt and its `--landing-ready` read-back, `gal doctor --verify-receipt`, `gal usage begin --phase finalize`, and the finalize archive boundaries. Every other reader of a success handoff or receipt envelope keeps refusing a different executable. A receipt that the original executable wrote before the rebind has no rebind lines. It verifies only while the handoff of the same run and scope verifies a rebind from that receipt's executable to the running one, by path and SHA-256. `gal doctor --verify-receipt` accepts the coordinator's original executable only for the rebind that the handoff verification derived. By design, a verifier after a rebind no longer runs the same logic as the executable that ran the pipeline. The receipt lines record that. The rebind guards against accidental rebuilds, not against a hostile local executable. A binary reports its own build commit, so a file placed under `target/gal-pipeline/bin/<its own SHA-256>/` that reports a suitable commit is accepted. `crates/cli/src/commands/report_capture/archived_handoff.rs` owns the derivation, and `crates/pipeline/src/receipt/envelope.rs` owns the receipt lines.
