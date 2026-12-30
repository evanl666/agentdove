#!/usr/bin/env python3
"""Checks that every manifest carries the same version as Cargo.toml (or the
version given as the first argument, e.g. the release tag without the "v")."""
import json
import os
import re
import sys

root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
cargo = open(os.path.join(root, "Cargo.toml"), encoding="utf-8").read()
want = sys.argv[1] if len(sys.argv) > 1 else re.search(r'^version\s*=\s*"([^"]+)"', cargo, re.M).group(1)


def load(path):
    return json.load(open(os.path.join(root, path), encoding="utf-8"))


found = {
    "Cargo.toml": re.search(r'^version\s*=\s*"([^"]+)"', cargo, re.M).group(1),
    "plugins/agentdove/.claude-plugin/plugin.json": load("plugins/agentdove/.claude-plugin/plugin.json")["version"],
    "plugins/agentdove/plugin.json": load("plugins/agentdove/plugin.json")["version"],
    ".claude-plugin/marketplace.json": load(".claude-plugin/marketplace.json")["plugins"][0]["version"],
    ".github/plugin/marketplace.json": load(".github/plugin/marketplace.json")["plugins"][0]["version"],
    "gemini-extension.json": load("gemini-extension.json")["version"],
    "server.json": load("server.json")["version"],
}
for p in load("server.json")["packages"]:
    found[f"server.json ({p['registryType']} package)"] = p["version"]
# Plugins run a pinned npm version, so a plugin release runs the matching binary.
for path in ["plugins/agentdove/.mcp.json", "plugins/agentdove/mcp.json", "gemini-extension.json"]:
    args = load(path)["mcpServers"]["agentdove"]["args"]
    pinned = [a.split("@", 1)[1] for a in args if a.startswith("agentdove@")]
    found[f"{path} (npx agentdove@…)"] = pinned[0] if pinned else "unpinned"

# Agent hooks fall back to `npx -y agentdove@<version> hook`.
for path in ["plugins/agentdove/hooks/hooks.json", "plugins/agentdove/com.github.copilot/hooks/hooks.json", "hooks/hooks.json"]:
    text = open(os.path.join(root, path), encoding="utf-8").read()
    pins = sorted(set(re.findall(r"agentdove@([0-9][0-9A-Za-z.\-]*)", text)))
    found[f"{path} (npx agentdove@… hook)"] = pins[0] if len(pins) == 1 else f"pins: {pins}"

bad = {k: v for k, v in found.items() if v != want}
for k, v in bad.items():
    print(f"version mismatch: {k} has {v}, expected {want}", file=sys.stderr)
if bad:
    sys.exit(1)
print(f"all {len(found)} versions are {want}")
