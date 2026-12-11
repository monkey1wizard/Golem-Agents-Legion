// Runs the syntax and behavior checks of the packaging scripts for `gal test-run`.
// The regression runner refuses a shell as the program of a unit, so the path checks in
// `.dev/project.md` start this file with node, and it starts the shell with a fixed argument list.
import { spawnSync } from "node:child_process";

const CHECKS = {
  "install-ps1": ["pwsh", ["-NoProfile", "-File", "packaging/test-install-syntax.ps1"]],
  "install-sh": ["bash", ["-n", "packaging/install.sh"]],
  "publish-public": ["bash", ["packaging/test-publish-public.sh"]],
};

const name = process.argv[2];
const check = CHECKS[name];
if (!check || process.argv.length !== 3) {
  console.error(`usage: node packaging/check-scripts.mjs <${Object.keys(CHECKS).join("|")}>`);
  process.exit(2);
}
const [program, args] = check;
const result = spawnSync(program, args, { stdio: "inherit", shell: false });
if (result.error) {
  console.error(`${name}: ${program} could not start: ${result.error.message}`);
  process.exit(1);
}
if (result.signal) {
  console.error(`${name}: ${program} ended by signal ${result.signal}`);
  process.exit(1);
}
process.exit(result.status ?? 1);
