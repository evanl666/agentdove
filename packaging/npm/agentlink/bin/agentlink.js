#!/usr/bin/env node
// Runs the prebuilt agentlink binary from the platform package that npm
// installed alongside this one (agentlink-<os>-<arch>).
"use strict";

const { spawnSync } = require("child_process");
const fs = require("fs");

const INSTALL = "curl -fsSL https://github.com/evanl666/agentlink/releases/latest/download/install.sh | sh";
const pkg = `agentlink-${process.platform}-${process.arch}`;

let bin;
try {
  bin = require.resolve(`${pkg}/bin/agentlink`);
} catch {
  const supported = ["darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64"];
  if (supported.includes(`${process.platform}-${process.arch}`)) {
    console.error(
      `agentlink: the ${pkg} package is missing (installed with --omit=optional?).\n` +
        `Reinstall with: npm install -g agentlink`
    );
  } else {
    console.error(
      `agentlink: no prebuilt binary for ${process.platform}-${process.arch}; ` +
        `agentlink supports macOS and Linux on x64 and arm64.`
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
  console.error(`agentlink: could not run ${bin}: ${result.error.message}`);
  process.exit(1);
}
if (result.signal) {
  process.kill(process.pid, result.signal);
}
process.exit(result.status === null ? 1 : result.status);
