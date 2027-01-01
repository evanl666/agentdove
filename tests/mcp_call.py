#!/usr/bin/env python3
"""Calls one agentdove MCP tool as a given client and prints the outcome as JSON
(for tests/live.sh).

usage: mcp_call.py <agentdove-binary> <workdir> <client-name> <client-version> <tool> [json-args]
       mcp_call.py <agentdove-binary> <workdir> <client-name> <client-version> --list
       mcp_call.py <agentdove-binary> <workdir> <client-name> <client-version> --instructions
"""
import json
import os
import subprocess
import sys

BIN, WORKDIR, NAME, VERSION, WHAT = sys.argv[1:6]
ARGS = json.loads(sys.argv[6]) if len(sys.argv) > 6 else {}

proc = subprocess.Popen([BIN, "mcp"], cwd=WORKDIR, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                        stderr=subprocess.DEVNULL, env=os.environ)
next_id = 0


def send(msg):
    proc.stdin.write((json.dumps(msg) + "\n").encode())
    proc.stdin.flush()


# MCP_STATELESS=1: no `initialize`; every request names the client in its
# metadata, as clients of the MCP 2026-07 revision do (Claude Code 2.1.3xx).
STATELESS = os.environ.get("MCP_STATELESS") == "1"
META = {"io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": NAME, "version": VERSION},
        "io.modelcontextprotocol/clientCapabilities": {}}


def request(method, params=None):
    global next_id
    next_id += 1
    params = dict(params or {})
    if STATELESS:
        params["_meta"] = META
    send({"jsonrpc": "2.0", "id": next_id, "method": method, "params": params})
    while True:
        line = proc.stdout.readline()
        if not line:
            raise RuntimeError("mcp server exited")
        msg = json.loads(line)
        if msg.get("id") == next_id:
            return msg


# MCP_CALL_TIMEOUT: give up after that many seconds, like an agent whose
# tool call timed out (the server goes away).
if os.environ.get("MCP_CALL_TIMEOUT"):
    import threading

    def give_up():
        proc.kill()
        print(json.dumps({"error": True, "text": "timed out"}), flush=True)
        os._exit(0)

    timer = threading.Timer(float(os.environ["MCP_CALL_TIMEOUT"]), give_up)
    timer.daemon = True
    timer.start()

# MCP_CALL_CANCEL: cancel the tool call after that many seconds the way a
# client does (notifications/cancelled; Esc, or its own timeout), keep the
# server running a while longer, then stop.
if os.environ.get("MCP_CALL_CANCEL"):
    import threading
    import time

    def cancel():
        send({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": next_id, "reason": "timeout"}})
        time.sleep(float(os.environ.get("MCP_CALL_LINGER", "10")))
        proc.kill()
        print(json.dumps({"error": True, "text": "cancelled"}), flush=True)
        os._exit(0)

    canceller = threading.Timer(float(os.environ["MCP_CALL_CANCEL"]), cancel)
    canceller.daemon = True
    canceller.start()

try:
    if STATELESS:
        init = request("server/discover")
    else:
        init = request("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                      "clientInfo": {"name": NAME, "version": VERSION}})
        send({"jsonrpc": "2.0", "method": "notifications/initialized"})
    if WHAT == "--list":
        out = request("tools/list")["result"]["tools"]
    elif WHAT == "--instructions":
        out = init["result"].get("instructions", "")
    else:
        r = request("tools/call", {"name": WHAT, "arguments": ARGS})
        res = r.get("result", {})
        text = "\n".join(c.get("text", "") for c in res.get("content", []) if c.get("type") == "text")
        out = {"error": bool(res.get("isError")) or "error" in r, "text": text or json.dumps(r.get("error"))}
    print(json.dumps(out))
finally:
    proc.stdin.close()
    proc.terminate()
    proc.wait()
