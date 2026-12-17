#!/usr/bin/env node
// Launcher for the confwhich binary shipped in the platform-specific
// optional dependency packages (confwhich-linux-x64 / confwhich-linux-arm64).
//
// No network access, no postinstall hooks: the binary comes from the
// optionalDependencies that npm installs per platform (os/cpu filters),
// or — for manual installs — from a `bin/confwhich` file placed next to
// this script.

"use strict";

const { spawn } = require("child_process");
const { constants } = require("os");
const path = require("path");
const fs = require("fs");

function resolveBinary() {
  const map = {
    x64: "confwhich-linux-x64",
    arm64: "confwhich-linux-arm64",
  };
  const pkg = map[process.arch];
  if (pkg) {
    try {
      // Package dir, then its bundled binary.
      return path.join(
        path.dirname(require.resolve(pkg + "/package.json")),
        "bin",
        "confwhich"
      );
    } catch (_) {
      // optionalDependency not installed (wrong platform, --no-optional).
    }
  }
  // Fallback: binary shipped alongside this script (manual install).
  return path.join(__dirname, "confwhich");
}

// Node's "close" event reports the terminating signal's full name
// ("SIGTERM", "SIGINT", ...) — the same keys constants.signals uses.
function signalNumber(signal) {
  const num = constants.signals[signal];
  return num === undefined ? 1 : num;
}

function main() {
  const binary = resolveBinary();

  if (!fs.existsSync(binary)) {
    process.stderr.write(
      `confwhich: no binary for this platform (linux/${process.arch}).\n` +
        `Reinstall with optional dependencies enabled, e.g.:\n` +
        `  npm install -g confwhich\n` +
        `Expected the confwhich-linux-x64 / confwhich-linux-arm64 package ` +
        `to provide bin/confwhich.\n`
    );
    process.exit(127);
  }

  const child = spawn(binary, process.argv.slice(2), { stdio: "inherit" });

  // Ctrl-C: the terminal sends SIGINT to the whole foreground group, so
  // the traced command already received it. The launcher must not die
  // first — ignore SIGINT while the child runs and let it decide.
  process.on("SIGINT", () => {});

  // SIGTERM (e.g. from a supervisor): forward it to the binary (which
  // kills strace and the tracees, then exits 143); the launcher follows
  // via the child's exit status.
  process.on("SIGTERM", () => child.kill("SIGTERM"));

  child.on("error", (err) => {
    process.stderr.write(`confwhich: failed to run ${binary}: ${err.message}\n`);
    process.exit(127);
  });

  // Propagate the exit status, including death by signal (128+N, like sh).
  child.on("close", (code, signal) => {
    if (signal) {
      process.exit(128 + signalNumber(signal));
    }
    process.exit(code === null ? 1 : code);
  });
}

if (require.main === module) {
  main();
}

// Exported for tests.
module.exports = { signalNumber, resolveBinary };
