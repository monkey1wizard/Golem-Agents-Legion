#!/usr/bin/env node
// PreToolUse guard for Bash and PowerShell: blocks wasted cargo runs.
// Exit 2 blocks the tool call and shows stderr to the agent.
// Every other outcome exits 0, so a broken payload or a bug fails open.

import { appendFileSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const LOG_PATH = join(dirname(fileURLToPath(import.meta.url)), "cargo-guard.log");

// Overrides are matched against the whole command, not one segment.
const RULES = {
  "cargo-build": {
    override: /GAL_ALLOW_BUILD=1|\$env:GAL_ALLOW_BUILD/i,
    message:
      "Use `cargo check -p <crate> --message-format=short` to iterate. " +
      "`cargo test` and `cargo clippy` compile on their own, so never build before them. " +
      "Set `GAL_ALLOW_BUILD=1` only when a binary is truly needed.",
  },
  "unscoped-test": {
    override: /GAL_ALLOW_WORKSPACE=1|\$env:GAL_ALLOW_WORKSPACE/i,
    message:
      "Run only the test targets for your change with `cargo test -p <crate> --test <target>` " +
      "or a name filter, set `RUST_TEST_THREADS=8`, and keep each unit at most 300 s. " +
      "Full workspace runs belong only to release and merge checks, which set `GAL_ALLOW_WORKSPACE=1`.",
  },
};

// Cargo options that take a separate value and may precede the subcommand.
const GLOBAL_VALUE_OPTIONS = new Set(["--color", "--config", "-C", "-Z"]);

// Splits on &&, ||, ;, | and newlines. Separators inside quotes do not split,
// so `grep -E "a|cargo build"` stays one segment. An unterminated quote means
// the quoting was misread, so every separator splits in that case.
function splitSegments(command, escapeChar, quoteAware = true) {
  const segments = [];
  let current = "";
  let quote = "";
  for (let i = 0; i < command.length; i += 1) {
    const char = command[i];
    if (char === escapeChar && quote !== "'") {
      const next = command[i + 1] ?? "";
      const crlf = next === "\r" && command[i + 2] === "\n";
      if (next === "\n" || crlf) {
        current += " "; // line continuation
        i += crlf ? 2 : 1;
      } else {
        current += char + next;
        i += 1;
      }
      continue;
    }
    if (quote) {
      if (char === quote) quote = "";
      current += char;
      continue;
    }
    if (quoteAware && (char === '"' || char === "'")) {
      quote = char;
      current += char;
      continue;
    }
    const pair = char + (command[i + 1] ?? "");
    if (pair === "&&" || pair === "||") {
      segments.push(current);
      current = "";
      i += 1;
    } else if (char === ";" || char === "|" || char === "\n") {
      segments.push(current);
      current = "";
    } else {
      current += char;
    }
  }
  segments.push(current);
  if (quote) return splitSegments(command, escapeChar, false);
  return segments.map((segment) => segment.trim()).filter(Boolean);
}

// Splits one segment into words and keeps a quoted run inside its word.
function words(segment) {
  return segment.match(/(?:"[^"]*"|'[^']*'|[^\s"'])+|["']/g) ?? [];
}

// Returns the words after `cargo`, or null when the segment runs something else.
function cargoArgs(segment) {
  const list = words(segment);
  let i = 0;
  while (i < list.length) {
    const word = list[i];
    if (/^[A-Za-z_]\w*=/.test(word) || word === "time" || word === "rtk") {
      i += 1;
    } else if (word === "timeout") {
      i += 1;
      while (list[i]?.startsWith("-")) {
        i += /^(-s|-k|--signal|--kill-after)$/.test(list[i]) ? 2 : 1;
      }
      i += 1; // duration
    } else {
      break;
    }
  }
  return list[i] === "cargo" || list[i] === "cargo.exe" ? list.slice(i + 1) : null;
}

function brokenRule(segment) {
  const args = cargoArgs(segment);
  if (!args) return null;
  let i = 0;
  while (i < args.length && /^[-+]/.test(args[i])) {
    i += GLOBAL_VALUE_OPTIONS.has(args[i]) ? 2 : 1;
  }
  const subcommand = args[i];
  if (subcommand === "build" || subcommand === "b") return "cargo-build";
  if (!["test", "t", "nextest"].includes(subcommand)) return null;
  // Words after `--` belong to the test binary, not to cargo.
  const end = args.indexOf("--");
  const options = end === -1 ? args : args.slice(0, end);
  const workspace = options.some((word) => word === "--workspace" || word === "--all");
  const scoped = options.some((word) => /^(-p|--package(=|$)|--manifest-path(=|$))/.test(word));
  return workspace || !scoped ? "unscoped-test" : null;
}

function main() {
  const payload = JSON.parse(readFileSync(0, "utf8"));
  const command = payload?.tool_input?.command;
  if (typeof command !== "string") return 0;
  const escapeChar = payload.tool_name === "PowerShell" ? "`" : "\\";
  for (const segment of splitSegments(command, escapeChar)) {
    const rule = brokenRule(segment);
    if (!rule || RULES[rule].override.test(command)) continue;
    try {
      const line = segment.replace(/\s+/g, " ");
      appendFileSync(LOG_PATH, `${new Date().toISOString()} ${rule} ${line}\n`);
    } catch {
      // The log is optional. A write failure must not change the verdict.
    }
    process.stderr.write(`Blocked by cargo-guard (${rule}): ${RULES[rule].message}\n`);
    return 2;
  }
  return 0;
}

try {
  process.exitCode = main();
} catch {
  process.exitCode = 0;
}
