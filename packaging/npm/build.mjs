#!/usr/bin/env node
// Builds the npm packages from release archives:
//   agentdove                 tiny launcher (bin/agentdove.js), depends on:
//   agentdove-<os>-<arch>     the prebuilt binary for one platform
//
// usage: node packaging/npm/build.mjs <version> <assets-dir> <out-dir>
// <assets-dir> holds agentdove-<target>.tar.gz (+ .sha256) from a GitHub release.
// Missing targets are skipped with a warning (for local tests).
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const [version, assets, out] = process.argv.slice(2);
if (!version || !assets || !out || !/^\d+\.\d+\.\d+$/.test(version)) {
  console.error("usage: build.mjs <version x.y.z> <assets-dir> <out-dir>");
  process.exit(2);
}
const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "..", "..");

const TARGETS = {
  "aarch64-apple-darwin": { os: "darwin", cpu: "arm64", label: "macOS arm64" },
  "x86_64-apple-darwin": { os: "darwin", cpu: "x64", label: "macOS x64" },
  "aarch64-unknown-linux-musl": { os: "linux", cpu: "arm64", label: "Linux arm64 (static)" },
  "x86_64-unknown-linux-musl": { os: "linux", cpu: "x64", label: "Linux x64 (static)" },
};

const cargo = fs.readFileSync(path.join(root, "Cargo.toml"), "utf8");
const license = (cargo.match(/^license\s*=\s*"([^"]+)"/m) || [])[1];
const common = {
  version,
  homepage: "https://github.com/evanl666/agentdove",
  repository: { type: "git", url: "git+https://github.com/evanl666/agentdove.git" },
  bugs: "https://github.com/evanl666/agentdove/issues",
  ...(license ? { license } : {}),
};

const sha256 = (file) => createHash("sha256").update(fs.readFileSync(file)).digest("hex");
const write = (file, data) => {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, data);
};

fs.rmSync(out, { recursive: true, force: true });
const optionalDependencies = {};
for (const [target, t] of Object.entries(TARGETS)) {
  const name = `agentdove-${t.os}-${t.cpu}`;
  optionalDependencies[name] = version;
  const archive = path.join(assets, `agentdove-${target}.tar.gz`);
  if (!fs.existsSync(archive)) {
    console.warn(`skipping ${name}: ${archive} not found`);
    continue;
  }
  const sumFile = `${archive}.sha256`;
  if (fs.existsSync(sumFile)) {
    const expected = fs.readFileSync(sumFile, "utf8").trim().split(/\s+/)[0];
    if (expected !== sha256(archive)) throw new Error(`checksum mismatch for ${archive}`);
  }
  const dir = path.join(out, name);
  fs.mkdirSync(path.join(dir, "bin"), { recursive: true });
  execFileSync("tar", ["-xzf", archive, "-C", path.join(dir, "bin"), "agentdove"]);
  fs.chmodSync(path.join(dir, "bin", "agentdove"), 0o755);
  write(
    path.join(dir, "package.json"),
    JSON.stringify(
      {
        name,
        ...common,
        description: `The agentdove binary for ${t.label}. Install the "agentdove" package instead.`,
        os: [t.os],
        cpu: [t.cpu],
        files: ["bin/agentdove", "LICENSE"],
        preferUnplugged: true,
      },
      null,
      2
    ) + "\n"
  );
  fs.copyFileSync(path.join(root, "LICENSE"), path.join(dir, "LICENSE"));
  write(path.join(dir, "README.md"), `# ${name}\n\nThe prebuilt [agentdove](https://github.com/evanl666/agentdove) binary for ${t.label}.\nInstall \`agentdove\` instead: \`npm install -g agentdove\`.\n`);
  console.log(`built ${name}@${version}`);
}

const main = path.join(out, "agentdove");
fs.mkdirSync(path.join(main, "bin"), { recursive: true });
fs.copyFileSync(path.join(here, "agentdove", "bin", "agentdove.js"), path.join(main, "bin", "agentdove.js"));
fs.chmodSync(path.join(main, "bin", "agentdove.js"), 0o755);
fs.copyFileSync(path.join(root, "README.md"), path.join(main, "README.md"));
fs.copyFileSync(path.join(root, "LICENSE"), path.join(main, "LICENSE"));
write(
  path.join(main, "package.json"),
  JSON.stringify(
    {
      name: "agentdove",
      ...common,
      description:
        "Let AI coding agents on different machines talk and share folders, with owner-approved access (MCP server + CLI).",
      keywords: ["mcp", "agents", "claude-code", "codex", "copilot", "p2p", "file-sharing", "collaboration"],
      // Lets the official MCP Registry verify io.github.evanl666/agentdove.
      mcpName: "io.github.evanl666/agentdove",
      bin: { agentdove: "bin/agentdove.js" },
      files: ["bin/agentdove.js", "README.md", "LICENSE"],
      os: ["darwin", "linux"],
      engines: { node: ">=16" },
      optionalDependencies,
    },
    null,
    2
  ) + "\n"
);
console.log(`built agentdove@${version}`);
