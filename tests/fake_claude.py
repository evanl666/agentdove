"""Stands in for Claude Code in channel tests; run it through
tests/fake_claude.sh <claude args>, which gives it a parent process named
`claude` carrying those arguments (agentdove reads its ancestors' command
lines to tell whether Claude Code loaded it as a channel).

Starts `$AGENTDOVE_BIN mcp`, handshakes as claude-code, prints whether the
server declared the claude/channel capability, then every channel event it
receives within $FAKE_SECS seconds (one JSON object per line).
"""
import json
import os
import subprocess
import threading
import time

p = subprocess.Popen([os.environ["AGENTDOVE_BIN"], "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)


def send(m):
    p.stdin.write(json.dumps(m) + "\n")
    p.stdin.flush()


send({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
    "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "claude-code", "version": "2.1.358"}}})
caps = json.loads(p.stdout.readline()).get("result", {}).get("capabilities", {})
print(json.dumps({"channel": "claude/channel" in (caps.get("experimental") or {})}), flush=True)
send({"jsonrpc": "2.0", "method": "notifications/initialized"})


def reader():
    for line in p.stdout:
        m = json.loads(line)
        if m.get("method") == "notifications/claude/channel":
            print(json.dumps({"event": m["params"]}), flush=True)


threading.Thread(target=reader, daemon=True).start()
time.sleep(float(os.environ.get("FAKE_SECS", "8")))
p.kill()
