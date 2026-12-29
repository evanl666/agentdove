#!/usr/bin/env python3
"""Builds PyPI wheels for `agent-link` from agentlink release archives.

Each wheel carries the prebuilt binary as a script (no Python code), like the
ruff or ziglang wheels, so `uv tool install agent-link`, `pipx install
agent-link` and `pip install agent-link` put `agentlink` on the PATH. The
static Linux (musl) binaries run on glibc and musl systems alike, so their
wheels are tagged for both.

usage: make_wheels.py <version> <assets-dir> <out-dir>
<assets-dir> holds agentlink-<target>.tar.gz (+ .sha256) from a GitHub release.
Missing targets are skipped with a warning (for local tests).
"""
import base64
import hashlib
import io
import os
import re
import sys
import tarfile
import zipfile

NAME = "agent-link"
DIST = "agent_link"
TAGS = {
    "aarch64-apple-darwin": ["macosx_11_0_arm64"],
    "x86_64-apple-darwin": ["macosx_10_12_x86_64"],
    "x86_64-unknown-linux-musl": ["manylinux_2_17_x86_64", "manylinux2014_x86_64", "musllinux_1_1_x86_64"],
    "aarch64-unknown-linux-musl": ["manylinux_2_17_aarch64", "manylinux2014_aarch64", "musllinux_1_1_aarch64"],
}
# `uvx agent-link` / `pipx run agent-link` look for a command named like the package.
ALIAS = b"""#!/bin/sh
d=$(dirname "$0")
if [ ! -x "$d/agentlink" ] && l=$(readlink "$0" 2>/dev/null); then
    case $l in /*) d=$(dirname "$l") ;; *) d=$d/$(dirname "$l") ;; esac
fi
exec "$d/agentlink" "$@"
"""
EPOCH = (2020, 1, 1, 0, 0, 0)


def digest(data: bytes) -> str:
    return "sha256=" + base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode()


def metadata(version: str, root: str) -> bytes:
    cargo = open(os.path.join(root, "Cargo.toml"), encoding="utf-8").read()
    lic = re.search(r'^license\s*=\s*"([^"]+)"', cargo, re.M)
    readme = open(os.path.join(root, "README.md"), encoding="utf-8").read()
    head = [
        "Metadata-Version: 2.1",
        f"Name: {NAME}",
        f"Version: {version}",
        "Summary: Let AI coding agents on different machines talk and share folders, with owner-approved access (MCP server + CLI).",
        "Home-page: https://github.com/evanl666/agentlink",
        "Project-URL: Source, https://github.com/evanl666/agentlink",
        "Project-URL: Issues, https://github.com/evanl666/agentlink/issues",
        "Keywords: mcp,agents,claude-code,codex,copilot,p2p,file-sharing,collaboration",
        "Requires-Python: >=3.7",
        "Classifier: Operating System :: MacOS",
        "Classifier: Operating System :: POSIX :: Linux",
        "Classifier: Environment :: Console",
        "Description-Content-Type: text/markdown",
    ]
    if lic:
        head.insert(4, f"License: {lic.group(1)}")
        if lic.group(1) == "MIT":
            head.insert(5, "Classifier: License :: OSI Approved :: MIT License")
    return ("\n".join(head) + "\n\n" + readme).encode()


def build(version: str, target: str, binary: bytes, meta: bytes, license_text: bytes, out: str) -> str:
    tags = TAGS[target]
    fname = f"{DIST}-{version}-py3-none-{'.'.join(tags)}.whl"
    data_dir = f"{DIST}-{version}.data/scripts"
    info = f"{DIST}-{version}.dist-info"
    wheel = "Wheel-Version: 1.0\nGenerator: agentlink make_wheels.py\nRoot-Is-Purelib: false\n"
    wheel += "".join(f"Tag: py3-none-{t}\n" for t in tags)
    files = [
        (f"{data_dir}/agentlink", binary, 0o755),
        (f"{data_dir}/agent-link", ALIAS, 0o755),
        (f"{info}/METADATA", meta, 0o644),
        (f"{info}/WHEEL", wheel.encode(), 0o644),
        (f"{info}/LICENSE", license_text, 0o644),
    ]
    record = "".join(f"{p},{digest(d)},{len(d)}\n" for p, d, _ in files) + f"{info}/RECORD,,\n"
    files.append((f"{info}/RECORD", record.encode(), 0o644))
    path = os.path.join(out, fname)
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
        for p, d, mode in files:
            zi = zipfile.ZipInfo(p, EPOCH)
            zi.external_attr = (0o100000 | mode) << 16
            zi.compress_type = zipfile.ZIP_DEFLATED
            z.writestr(zi, d)
    return path


def main() -> int:
    if len(sys.argv) != 4 or not re.fullmatch(r"\d+\.\d+\.\d+", sys.argv[1]):
        print(__doc__, file=sys.stderr)
        return 2
    version, assets, out = sys.argv[1:]
    root = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    os.makedirs(out, exist_ok=True)
    meta = metadata(version, root)
    license_text = open(os.path.join(root, "LICENSE"), "rb").read()
    for target in TAGS:
        archive = os.path.join(assets, f"agentlink-{target}.tar.gz")
        if not os.path.exists(archive):
            print(f"skipping {target}: {archive} not found", file=sys.stderr)
            continue
        raw = open(archive, "rb").read()
        sums = archive + ".sha256"
        if os.path.exists(sums):
            expected = open(sums).read().split()[0]
            if hashlib.sha256(raw).hexdigest() != expected:
                raise SystemExit(f"checksum mismatch for {archive}")
        with tarfile.open(fileobj=io.BytesIO(raw)) as t:
            member = t.extractfile("agentlink")
            if member is None:
                raise SystemExit(f"{archive} does not contain agentlink")
            binary = member.read()
        print("built", build(version, target, binary, meta, license_text, out))
    return 0


if __name__ == "__main__":
    sys.exit(main())
