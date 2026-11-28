import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { after, describe, test } from "node:test";
import { fileURLToPath } from "node:url";

const SOURCE = join(dirname(fileURLToPath(import.meta.url)), "cargo-guard.mjs");
const dirs = [];

// Each copy logs beside itself, so tests never touch the repository log.
function sandbox() {
  const dir = mkdtempSync(join(tmpdir(), "cargo-guard-"));
  dirs.push(dir);
  copyFileSync(SOURCE, join(dir, "cargo-guard.mjs"));
  return { script: join(dir, "cargo-guard.mjs"), log: join(dir, "cargo-guard.log") };
}

after(() => {
  for (const dir of dirs) rmSync(dir, { recursive: true, force: true });
});

const shared = sandbox();

function runRaw(input, script = shared.script) {
  return spawnSync(process.execPath, [script], { input, encoding: "utf8" });
}

function run(command, tool = "Bash", script = shared.script) {
  return runRaw(JSON.stringify({ tool_name: tool, tool_input: { command } }), script);
}

function expectBlock(command, rule, tool) {
  const result = run(command, tool);
  assert.equal(result.status, 2, `expected block: ${command}`);
  assert.match(result.stderr, new RegExp(`\\(${rule}\\)`));
}

function expectAllow(command, tool) {
  const result = run(command, tool);
  assert.equal(result.status, 0, `expected allow: ${command}\n${result.stderr}`);
  assert.equal(result.stderr, "");
}

describe("cargo-build rule", () => {
  for (const command of [
    "cargo build",
    "cargo.exe build",
    "cargo b",
    "cargo build -p cli",
    "cargo build --release --locked",
    "cargo build --workspace",
    "cargo +nightly build",
    "cargo --color always build",
    "RUST_TEST_THREADS=8 cargo build",
    'RUSTFLAGS="-D warnings" cargo build',
    "timeout 300 cargo build",
    "timeout -k 5 300s cargo build",
    "time cargo build",
    "rtk cargo build",
    "RUSTFLAGS=-g time rtk cargo build",
  ]) {
    test(command, () => expectBlock(command, "cargo-build"));
  }

  test("message names the replacement and the override", () => {
    const { stderr } = run("cargo build");
    assert.match(stderr, /cargo check -p <crate> --message-format=short/);
    assert.match(stderr, /never build before them/);
    assert.match(stderr, /GAL_ALLOW_BUILD=1/);
  });
});

describe("unscoped-test rule", () => {
  for (const command of [
    "cargo test",
    "cargo t",
    "cargo.exe test",
    "cargo test --workspace",
    "cargo test --all",
    "cargo test -p cli --workspace",
    "cargo test --locked --no-fail-fast",
    "cargo test some_name_filter",
    "cargo test --test refresh",
    "cargo test -- -p",
    "cargo nextest run",
    "cargo nextest run --workspace",
    "cargo nextest run --all",
    "RUST_TEST_THREADS=8 cargo test",
    "timeout 300 rtk cargo test --workspace",
  ]) {
    test(command, () => expectBlock(command, "unscoped-test"));
  }

  test("message names the replacement and the override", () => {
    const { stderr } = run("cargo test");
    assert.match(stderr, /cargo test -p <crate> --test <target>/);
    assert.match(stderr, /RUST_TEST_THREADS=8/);
    assert.match(stderr, /300 s/);
    assert.match(stderr, /GAL_ALLOW_WORKSPACE=1/);
  });
});

describe("overrides", () => {
  test("build, bash form", () => expectAllow("GAL_ALLOW_BUILD=1 cargo build -p cli"));
  test("build, exported earlier in the command", () =>
    expectAllow("export GAL_ALLOW_BUILD=1; cargo build"));
  test("build, PowerShell form", () =>
    expectAllow("$env:GAL_ALLOW_BUILD='1'; cargo build", "PowerShell"));
  test("workspace, bash form", () =>
    expectAllow("GAL_ALLOW_WORKSPACE=1 cargo test --workspace --locked"));
  test("workspace, PowerShell form", () =>
    expectAllow("$env:GAL_ALLOW_WORKSPACE = '1'\ncargo test --workspace", "PowerShell"));
  test("workspace override does not allow a build", () =>
    expectBlock("GAL_ALLOW_WORKSPACE=1 cargo build", "cargo-build"));
  test("build override does not allow a workspace test", () =>
    expectBlock("GAL_ALLOW_BUILD=1 cargo test", "unscoped-test"));
});

describe("allowed forms", () => {
  for (const command of [
    "cargo check",
    "cargo check -p cli --message-format=short",
    "cargo fmt --check",
    "cargo clippy --workspace",
    "cargo clippy --all-targets",
    "cargo tree -d",
    "cargo --version",
    "cargo run --locked --bin gal -- refresh",
    "cargo test -p cli",
    "cargo test -pcli",
    "cargo test --package cli --test refresh",
    "cargo test --package=cli name_filter -- --exact",
    "cargo test --manifest-path crates/cli/Cargo.toml",
    "cargo test --manifest-path=crates/cli/Cargo.toml",
    "cargo test -p cli --all-features --all-targets",
    "cargo test -p cli -- --all",
    "cargo nextest run -p cli",
    "RUST_TEST_THREADS=8 timeout 300 rtk cargo test -p cli",
  ]) {
    test(command, () => expectAllow(command));
  }
});

describe("chained commands", () => {
  for (const separator of ["&&", "||", ";", "|", "\n", "\r\n"]) {
    test(`blocks after ${JSON.stringify(separator)}`, () =>
      expectBlock(`cd crates ${separator} cargo build`, "cargo-build"));
  }
  test("blocks a piped build with a redirect", () =>
    expectBlock("cargo build 2>&1 | tail -20", "cargo-build"));
  test("blocks the second cargo segment", () =>
    expectBlock("cargo check -p cli && cargo test", "unscoped-test"));
  test("allows a chain of allowed commands", () =>
    expectAllow("cargo fmt --check && cargo test -p cli | tail -5; echo done"));
  test("bash line continuation stays one segment", () =>
    expectAllow("cargo test \\\n  -p cli"));
  test("PowerShell line continuation stays one segment", () =>
    expectAllow("cargo test `\r\n  -p cli", "PowerShell"));
  test("PowerShell trailing backslash does not escape a quote", () =>
    expectBlock('cd "C:\\Code\\"; cargo build', "cargo-build", "PowerShell"));
  test("an apostrophe in a comment does not hide a later build", () =>
    expectBlock("echo hi # don't\ncargo build", "cargo-build"));
});

describe("false positives", () => {
  for (const command of [
    "docker run --init rust:latest cargo test --workspace",
    'docker run rust sh -c "cd /src && cargo build"',
    'grep "cargo test" docs/workflows.md',
    'grep -rn "cargo build" .',
    'grep -E "foo|cargo build" file.txt',
    "grep -E 'cargo test; cargo build' file.txt",
    'git commit -m "docs: stop running\ncargo build\nbefore tests"',
    "echo cargo build",
    "rg cargo",
  ]) {
    test(command, () => expectAllow(command));
  }
});

describe("fails open", () => {
  for (const [name, input] of [
    ["empty stdin", ""],
    ["not JSON", "cargo build"],
    ["null payload", "null"],
    ["no tool_input", "{}"],
    ["no command", '{"tool_input":{}}'],
    ["non-string command", '{"tool_input":{"command":42}}'],
  ]) {
    test(name, () => assert.equal(runRaw(input).status, 0));
  }
});

describe("log", () => {
  test("appends one line per block", () => {
    const { script, log } = sandbox();
    run("cargo build -p cli", "Bash", script);
    run("echo ok && cargo test", "Bash", script);
    run("cargo check", "Bash", script);
    const lines = readFileSync(log, "utf8").trimEnd().split("\n");
    assert.equal(lines.length, 2);
    assert.match(lines[0], /^\d{4}-\d\d-\d\dT[\d:.]+Z cargo-build cargo build -p cli$/);
    assert.match(lines[1], /^\S+ unscoped-test cargo test$/);
  });

  test("writes nothing for an allowed command", () => {
    const { script, log } = sandbox();
    run("cargo check", "Bash", script);
    assert.equal(existsSync(log), false);
  });

  test("still blocks when the log cannot be written", () => {
    const { script, log } = sandbox();
    mkdirSync(log);
    const result = run("cargo build", "Bash", script);
    assert.equal(result.status, 2);
    assert.match(result.stderr, /cargo-build/);
  });
});
