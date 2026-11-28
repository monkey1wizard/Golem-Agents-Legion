// Splits the workspace test targets into CI shards.
//
//   node .github/scripts/test-shards.mjs <shard> <total> [-- <test binary args>]
//   node .github/scripts/test-shards.mjs list <total>
//
// The targets come from `cargo metadata`, so a new test file joins a shard
// without a workflow change. Every shard first checks that the shards together
// hold each target exactly once. Doctests are not targets here: ci.yml runs
// them with `cargo test --workspace --doc`.
import { spawnSync } from 'node:child_process';

const LIBRARY_KINDS = ['lib', 'rlib', 'dylib', 'cdylib', 'staticlib', 'proc-macro'];

function fail(message) {
  console.error(`::error::test-shards: ${message}`);
  process.exit(1);
}

function selector(pkg, target) {
  if (target.kind.some((kind) => LIBRARY_KINDS.includes(kind))) return ['--lib'];
  for (const kind of ['bin', 'test', 'example', 'bench']) {
    if (target.kind.includes(kind)) return [`--${kind}`, target.name];
  }
  return fail(`no cargo selector for ${pkg} target ${target.name} (${target.kind})`);
}

function listTargets() {
  const result = spawnSync(
    'cargo',
    ['metadata', '--format-version', '1', '--no-deps', '--locked'],
    { encoding: 'utf8', maxBuffer: 64 * 1024 * 1024, stdio: ['ignore', 'pipe', 'inherit'] },
  );
  if (result.status !== 0) fail('cargo metadata failed');
  const metadata = JSON.parse(result.stdout);
  const members = new Set(metadata.workspace_members);
  const targets = [];
  for (const pkg of metadata.packages) {
    if (!members.has(pkg.id)) continue;
    for (const target of pkg.targets) {
      // `test` is true for the targets that plain `cargo test` runs.
      if (!target.test) continue;
      // Cargo skips such a target in a workspace run but rejects it by name.
      if ((target['required-features'] ?? []).length > 0) {
        fail(`${pkg.name} target ${target.name} has required-features, handle it here first`);
      }
      const args = ['-p', pkg.name, ...selector(pkg.name, target)];
      targets.push({ key: args.join(' '), args });
    }
  }
  if (targets.length === 0) fail('cargo metadata listed no test target');
  // Code-point order, so every runner and locale gets the same assignment.
  return targets.sort((a, b) => (a.key < b.key ? -1 : a.key > b.key ? 1 : 0));
}

function assign(targets, total) {
  return Array.from({ length: total }, (_, shard) =>
    targets.filter((_, index) => index % total === shard),
  );
}

function checkAssignment(targets, shards) {
  const seen = new Map();
  for (const target of shards.flat()) {
    seen.set(target.key, (seen.get(target.key) ?? 0) + 1);
  }
  for (const { key } of targets) {
    const count = seen.get(key) ?? 0;
    if (count !== 1) fail(`target '${key}' is assigned ${count} times, expected 1`);
  }
  if (seen.size !== targets.length || shards.flat().length !== targets.length) {
    fail('the shards and the target list differ');
  }
}

function cargo(args) {
  return spawnSync('cargo', args, { stdio: 'inherit' }).status === 0;
}

const argv = process.argv.slice(2);
const separator = argv.indexOf('--');
const binaryArgs = separator === -1 ? [] : argv.slice(separator + 1);
const [mode, totalText] = separator === -1 ? argv : argv.slice(0, separator);
const total = Number(totalText);
if (!Number.isInteger(total) || total < 1) fail(`invalid shard total '${totalText}'`);

const targets = listTargets();
const shards = assign(targets, total);
checkAssignment(targets, shards);

if (mode === 'list') {
  shards.forEach((shard, index) => {
    console.log(`shard ${index}: ${shard.length} targets`);
    for (const { key } of shard) console.log(`  ${key}`);
  });
  console.log(`assigned ${targets.length} of ${targets.length} targets exactly once`);
  process.exit(0);
}

const index = Number(mode);
if (!/^\d+$/.test(mode ?? '') || index >= total) fail(`invalid shard '${mode}' of ${total}`);

const results = [];
for (const { key, args } of shards[index]) {
  console.log(`\n=== shard ${index}/${total}: ${key}`);
  // Compile first, so the timed command measures the test binary and not rustc.
  if (!cargo(['test', '--locked', '--no-run', ...args])) {
    results.push({ key, status: 'BUILD FAILED', seconds: 0 });
    continue;
  }
  const started = process.hrtime.bigint();
  const passed = cargo(['test', '--locked', '--no-fail-fast', ...args, '--', '--exact', ...binaryArgs]);
  const seconds = Number(process.hrtime.bigint() - started) / 1e9;
  const status = passed ? 'ok' : 'FAILED';
  console.log(`test-binary-seconds: ${seconds.toFixed(1)} ${status} ${key}`);
  results.push({ key, status, seconds });
}

console.log(`\n=== shard ${index}/${total}: elapsed seconds per test binary, slowest first`);
for (const { key, status, seconds } of [...results].sort((a, b) => b.seconds - a.seconds)) {
  console.log(`${seconds.toFixed(1).padStart(8)}  ${status.padEnd(12)}  ${key}`);
}
const failed = results.filter((result) => result.status !== 'ok');
if (failed.length > 0) fail(`${failed.length} target(s) failed: ${failed.map((r) => r.key).join(', ')}`);
