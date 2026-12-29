#!/usr/bin/env node
// Runs the prebuilt agentdove binary from the platform package that npm
// installed alongside this one (agentdove-<os>-<arch>).
"use strict";

const { spawnSync } = require("child_process");
const fs = require("fs");

const INSTALL = "curl -fsSL https://github.com/evanl666/agentdove/releases/latest/download/install.sh | sh";
const pkg = `agentdove-${process.platform}-${process.arch}`;

let bin;
try {
  bin = require.resolve(`${pkg}/bin/agentdove`);
} catch {
  const supported = ["darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64"];
  if (supported.includes(`${process.platform}-${process.arch}`)) {
    console.error(
      `agentdove: the ${pkg} package is missing (installed with --omit=optional?).\n` +
        `Reinstall with: npm install -g agentdove`
    );
  } else {
    console.error(
      `agentdove: no prebuilt binary for ${process.platform}-${process.arch}; ` +
        `agentdove supports macOS and Linux on x64 and arm64.`
    );
  }
  console.error(`Or install it directly: ${INSTALL}`);
  process.exit(1);
}

try {
  fs.accessSync(bin, fs.constants.X_OK);
} catch {
  try {
    fs.chmodSync(bin, 0o755);
  } catch {}
}

const result = spawnSync(bin, process.argv.slice(2), { stdio: "inherit" });
if (result.error) {
  console.error(`agentdove: could not run ${bin}: ${result.error.message}`);
  process.exit(1);
}
if (result.signal) {
  process.kill(process.pid, result.signal);
}
process.exit(result.status === null ? 1 : result.status);
