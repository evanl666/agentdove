#!/usr/bin/env node
// Runs the prebuilt agentdove binary from the platform package that npm
// installed alongside this one (agentdove-<os>-<arch>).
"use strict";

const { spawn } = require("child_process");
const fs = require("fs");

const INSTALL = "curl -fsSL https://github.com/evanl666/agentdove/releases/latest/download/install.sh | sh";
const pkg = `agentdove-${process.platform}-${process.arch}`;

let bin;
try {
  bin = require.resolve(`${pkg}/bin/agentdove`);
} catch {
  const supported = ["darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64"];
  if (supported.includes(`${process.platform}-${process.arch}`)) {
    // npx keeps what it installed: a copy made while npm did not serve the
    // platform package yet stays incomplete until its cache is cleared.
    const npx = __dirname.split(/[\\/]/).includes("_npx");
    console.error(
      `agentdove: the ${pkg} package is missing.\n` +
        (npx
          ? `npx kept an incomplete copy: clear it with  rm -rf ~/.npm/_npx  and run the command again.`
          : `Reinstall with: npm install -g agentdove --include=optional`)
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

const child = spawn(bin, process.argv.slice(2), { stdio: "inherit" });
// Pass signals on (an agent stopping its MCP server sends SIGTERM to us).
const SIGNALS = ["SIGTERM", "SIGINT", "SIGHUP"];
for (const sig of SIGNALS) {
  process.on(sig, () => {
    try {
      child.kill(sig);
    } catch {}
  });
}
child.on("error", (e) => {
  console.error(`agentdove: could not run ${bin}: ${e.message}`);
  process.exit(1);
});
child.on("exit", (code, signal) => {
  if (signal) {
    for (const sig of SIGNALS) process.removeAllListeners(sig);
    process.kill(process.pid, signal);
    return;
  }
  process.exit(code === null ? 1 : code);
});
