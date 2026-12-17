// Tests for bin/confwhich.js signal behavior. Run with:
//   node npm/confwhich/test/launcher.test.js
//
// 1. SIGINT to the launcher is ignored while the child runs (the child
//    — traced command and all — already got it from the terminal).
// 2. SIGTERM to the launcher is forwarded to the child.
// 3. signalNumber maps full signal names ("SIGKILL") to numbers.

"use strict";

const assert = require("assert");
const { spawn } = require("child_process");
const path = require("path");

const LAUNCHER = path.join(__dirname, "..", "bin", "confwhich.js");
const { signalNumber } = require(LAUNCHER);

// Test 3: signalNumber (names already include the "SIG" prefix).
assert.strictEqual(signalNumber("SIGKILL"), 9, "SIGKILL -> 9");
assert.strictEqual(signalNumber("SIGTERM"), 15, "SIGTERM -> 15");
assert.strictEqual(signalNumber("SIGINT"), 2, "SIGINT -> 2");
assert.strictEqual(signalNumber("SIGUSR1"), 10, "SIGUSR1 -> 10");
assert.strictEqual(signalNumber("SIGWEIRD"), 1, "unknown signal -> 1");
console.log("ok  signalNumber: full names map to numbers");

// Wait for a helper condition with a timeout.
function waitFor(check, timeoutMs, label) {
  return new Promise((resolve, reject) => {
    const started = Date.now();
    (function tick() {
      if (check()) return resolve();
      if (Date.now() - started > timeoutMs) {
        return reject(new Error(`timeout waiting for ${label}`));
      }
      setTimeout(tick, 50);
    })();
  });
}

function run(args) {
  const child = spawn("node", [LAUNCHER, ...args], {
    stdio: ["ignore", "pipe", "pipe"],
  });
  let out = "";
  child.stdout.on("data", (d) => (out += d));
  child.stderr.on("data", (d) => (out += d));
  return { child, out: () => out };
}

async function testSigintIgnored() {
  // The child (via sh) ignores SIGINT itself and finishes normally a
  // moment later; the launcher must survive the SIGINT and report the
  // child's normal exit, not 130.
  const { child, out } = run(["--", "sh", "-c", "trap '' INT; sleep 1; exit 0"]);
  const done = new Promise((resolve) =>
    child.on("close", (code) => resolve(code))
  );

  // Give the launcher time to spawn the child and install its handler.
  await new Promise((r) => setTimeout(r, 300));
  child.kill("SIGINT");
  await new Promise((r) => setTimeout(r, 200));

  assert.ok(!child.exitCode && child.signalCode === null,
    `launcher died on SIGINT (exitCode=${child.exitCode}, signal=${child.signalCode})`);

  const code = await done;
  assert.strictEqual(code, 0, `expected exit 0 after ignored SIGINT, got ${code}`);
  console.log("ok  SIGINT ignored while the child runs (exit 0)");
}

async function testSigtermForwarded() {
  // confwhich -- sleep 30: SIGTERM to the launcher must reach confwhich,
  // which kills strace/tracees and exits 143; the launcher propagates 143.
  const { child } = run(["--", "sleep", "30"]);
  const done = new Promise((resolve) =>
    child.on("close", (code, signal) => resolve([code, signal]))
  );

  await new Promise((r) => setTimeout(r, 300));
  child.kill("SIGTERM");

  const timer = setTimeout(() => child.kill("SIGKILL"), 8000);
  const [code, signal] = await done;
  clearTimeout(timer);

  assert.ok(code === 143 || signal === "SIGTERM",
    `expected exit 143 (forwarded SIGTERM), got code=${code} signal=${signal}`);
  console.log("ok  SIGTERM forwarded to the child (exit 143)");
}

async function testSignalDeathPropagates() {
  // Child dies BY signal -> launcher exits 128+N via signalNumber.
  const { child } = run(["--", "sh", "-c", "kill -9 $$"]);
  const code = await new Promise((resolve) =>
    child.on("close", (c) => resolve(c))
  );
  assert.strictEqual(code, 137, `expected 128+9=137, got ${code}`);
  console.log("ok  death by signal propagates as 128+N (137)");
}

(async () => {
  await testSigintIgnored();
  await testSigtermForwarded();
  await testSignalDeathPropagates();
  console.log("all launcher tests passed");
})().catch((err) => {
  console.error(`FAILED: ${err.message}`);
  process.exit(1);
});
