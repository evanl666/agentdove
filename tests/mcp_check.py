#!/usr/bin/env python3
"""Drives `agentdove mcp` over stdio exactly like an agent would and checks results.

usage: mcp_check.py <agentdove-binary> <workdir> <peer> <share>
"""
import json
import os
import subprocess
import sys

BIN, WORKDIR, PEER, SHARE = sys.argv[1:5]
fails = 0


def check(name, ok, detail=""):
    global fails
    if ok:
        print(f"PASS  mcp: {name}")
    else:
        fails += 1
        print(f"FAIL  mcp: {name}: {str(detail)[:600]}")


proc = subprocess.Popen(
    [BIN, "mcp"], cwd=WORKDIR, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
    stderr=subprocess.DEVNULL, env=os.environ,
)
next_id = 0


def send(msg):
    proc.stdin.write((json.dumps(msg) + "\n").encode())
    proc.stdin.flush()


def request(method, params=None):
    global next_id
    next_id += 1
    send({"jsonrpc": "2.0", "id": next_id, "method": method, "params": params or {}})
    while True:
        line = proc.stdout.readline()
        if not line:
            raise RuntimeError("mcp server exited")
        msg = json.loads(line)
        if msg.get("id") == next_id:
            return msg


def call(tool, **args):
    r = request("tools/call", {"name": tool, "arguments": args})
    res = r.get("result", {})
    text = "\n".join(c.get("text", "") for c in res.get("content", []) if c.get("type") == "text")
    return res, text


init = request("initialize", {
    "protocolVersion": "2025-06-18", "capabilities": {},
    "clientInfo": {"name": "mcp_check", "version": "1"},
})
check("initialize", "result" in init and "agentdove" in json.dumps(init["result"]), init)
instructions = init.get("result", {}).get("instructions", "")
check("instructions warn about untrusted content", "untrusted" in instructions.lower(), instructions)
check("prompts capability advertised", "prompts" in init.get("result", {}).get("capabilities", {}), init)
send({"jsonrpc": "2.0", "method": "notifications/initialized"})

prompts = {p["name"] for p in request("prompts/list").get("result", {}).get("prompts", [])}
check("prompts listed", prompts == {"handoff", "continue", "ask", "catch-up"}, prompts)
got = request("prompts/get", {"name": "ask", "arguments": {"peer": PEER, "question": "launch date?"}})
ptext = json.dumps(got.get("result", {}))
check("ask prompt", "wait_for_message" in ptext and "launch date?" in ptext, got)
got = request("prompts/get", {"name": "handoff", "arguments": {"peer": PEER}})
check("handoff prompt", "handoff tool" in json.dumps(got.get("result", {})), got)
got = request("prompts/get", {"name": "continue", "arguments": {"peer": PEER}})
check("continue prompt", "open_handoff" in json.dumps(got.get("result", {})), got)

listed = request("tools/list")["result"]["tools"]
tools = {t["name"] for t in listed}
expected = {"status", "peers", "ping", "list_shares", "list_files", "read_file", "fetch_file",
            "write_file", "send_message", "inbox", "request_access", "wait_for_message", "send_file",
            "save_file", "search_files", "history", "handoff", "open_handoff", "rooms", "room_send", "room_history",
            "task_request", "tasks", "task_finish", "task_cancel",
            "share_folder", "grant_access", "requests", "approve_request", "deny_request", "accept_task",
            "decline_task", "create_invite", "join", "revoke_access", "stop_sharing", "auto_replies"}
check("tool list", tools == expected, tools)
# Tools that widen access need the user's confirmation of each call.
widening = {t["name"] for t in listed if t.get("_meta", {}).get("anthropic/requiresUserInteraction") is True}
check("access-widening tools require the user", widening == {"share_folder", "grant_access", "approve_request",
                                                             "create_invite", "join"}, widening)

res, text = call("history", peer=PEER, limit=50)
check("history shows both directions", "you \u2192" in text and "\u2192 you" in text and not res.get("isError"), text[:400])
check("history wraps peer messages as untrusted", "UNTRUSTED-" in text, text[:400])

res, text = call("rooms")
check("rooms tool", not res.get("isError") and ("no rooms" in text or '"run_by"' in text), text)
res, text = call("room_send", room="no-such-room", text="x")
check("room_send to an unknown room explains", res.get("isError") and "no room" in text, text)

res, text = call("tasks")
check("tasks tool", not res.get("isError") and ("No tasks" in text or "task " in text), text)
res, text = call("task_finish", task_id="nosuchtask12", status="done", result="x")
check("task_finish on an unknown task explains", res.get("isError") and "no task" in text, text)

res, text = call("status")
check("status", not res.get("isError") and '"name"' in text, text)

res, text = call("list_shares", peer=PEER)
check("list_shares(peer)", not res.get("isError") and SHARE in text, text)

res, text = call("list_files", peer=PEER, share=SHARE, recursive=True)
check("list_files", "readme.md" in text and ".env" not in text and "escape" not in text, text)
check("list_files wrapped as untrusted with random tag", "UNTRUSTED-" in text and text.count("UNTRUSTED-") == 3, text[:300])

res, text = call("read_file", peer=PEER, share=SHARE, path="readme.md")
check("read_file text wrapped as untrusted", "hello from A" in text and "UNTRUSTED" in text, text)

res, text = call("read_file", peer=PEER, share=SHARE, path="docs/pixel.png")
kinds = [c.get("type") for c in res.get("content", [])]
check("read_file image returns image content", "image" in kinds, kinds)

res, text = call("read_file", peer=PEER, share=SHARE, path="video.mp4")
check("read_file video suggests fetch_file", "fetch_file" in text, text)

res, text = call("read_file", peer=PEER, share=SHARE, path=".env")
check("read_file .env refused", res.get("isError") and "SECRET" not in text, text)

res, text = call("fetch_file", peer=PEER, share=SHARE, path="docs")
target = os.path.join(WORKDIR, "agentdove-downloads", PEER, SHARE, "docs", "notes.md")
check("fetch_file directory into workdir", not res.get("isError") and os.path.exists(target), text)

for dest in ["../escape-mcp", "/tmp/agentdove-escape-mcp", ".git/hooks/post-checkout", ".env"]:
    res, text = call("fetch_file", peer=PEER, share=SHARE, path="readme.md", dest=dest)
    check(f"fetch_file dest {dest!r} refused", res.get("isError"), text)
check("nothing written outside workdir",
      not os.path.exists(os.path.join(os.path.dirname(WORKDIR), "escape-mcp"))
      and not os.path.exists("/tmp/agentdove-escape-mcp"))

# Local symlink tricks must not let the daemon write/read outside the workdir.
outside = os.path.join(os.path.dirname(WORKDIR), "victim.txt")
with open(outside, "w") as f:
    f.write("keep")
os.symlink(outside, os.path.join(WORKDIR, "x.agentdove-partial.json"))
res, text = call("fetch_file", peer=PEER, share=SHARE, path="readme.md", dest="x")
check("marker symlink not followed", open(outside).read() == "keep", open(outside).read())
os.symlink(os.path.dirname(WORKDIR), os.path.join(WORKDIR, "outlink"))
res, text = call("fetch_file", peer=PEER, share=SHARE, path="readme.md", dest="outlink/stolen.md")
check("fetch into symlinked dir refused", res.get("isError") and not os.path.exists(os.path.join(os.path.dirname(WORKDIR), "stolen.md")), text)
os.symlink(outside, os.path.join(WORKDIR, "src-link"))
res, text = call("write_file", peer=PEER, share=SHARE, path="mcp/stolen.txt", source_path="src-link")
check("upload through symlink refused", res.get("isError"), text)
res, text = call("fetch_file", peer=PEER, share=SHARE, path="readme.md", dest="again.md")
res, text = call("fetch_file", peer=PEER, share=SHARE, path="readme.md", dest="again.md")
check("fetch does not overwrite by default", res.get("isError") and "already exists" in text, text)
res, text = call("fetch_file", peer=PEER, share=SHARE, path="readme.md", dest="again.md", overwrite=True)
check("fetch overwrite=true works", not res.get("isError"), text)

res, text = call("write_file", peer=PEER, share=SHARE, path="mcp/hello.md", content="written via MCP")
check("write_file content", not res.get("isError") and '"bytes": 15' in text, text)

with open(os.path.join(WORKDIR, "local.txt"), "w") as f:
    f.write("local file")
res, text = call("write_file", peer=PEER, share=SHARE, path="mcp/local.txt", source_path="local.txt")
check("write_file source_path inside workdir", not res.get("isError"), text)
with open(os.path.join(WORKDIR, ".env"), "w") as f:
    f.write("SECRET=1")
for src in ["/etc/hosts", "../outside.txt", ".env"]:
    res, text = call("write_file", peer=PEER, share=SHARE, path="mcp/x.txt", source_path=src)
    check(f"write_file source {src!r} refused", res.get("isError"), text)

res, text = call("search_files", peer=PEER, share=SHARE, query="shared notes")
check("search_files", "docs/notes.md" in text and "UNTRUSTED-" in text, text)

res, text = call("send_file", to=PEER, path="local.txt", note="handoff from an MCP agent")
check("send_file", '"delivered"' in text, text)
res, text = call("send_file", to=PEER, path="../outside.txt")
check("send_file outside workdir refused", res.get("isError"), text)

res, text = call("inbox")
import re as _re
ids = _re.findall(r'save_file\(message_id="([^"]+)"\)', text)
check("inbox lists received file with its id", bool(ids), text)
if ids:
    res, text = call("save_file", message_id=ids[-1])
    saved = os.path.join(WORKDIR, "agentdove-received", PEER, "handoff.md")
    check("save_file into workdir", not res.get("isError") and os.path.exists(saved), text)
    res, text = call("save_file", message_id=ids[-1], dest="../stolen.md")
    check("save_file outside workdir refused", res.get("isError"), text)

res, text = call("wait_for_message", timeout_seconds=1)
check("wait_for_message times out cleanly", "Nothing new" in text and not res.get("isError"), text)

res, text = call("send_message", to=PEER, text="hello from an MCP agent")
check("send_message", '"delivered"' in text, text)

res, text = call("inbox")
check("inbox", not res.get("isError"), text)

res, text = call("request_access", peer=PEER, share="s1", mode="read", reason="need the data")
check("request_access", '"pending"' in text, text)

res, text = call("request_access", peer=PEER, share="hidden", mode="read", reason="probe")
check("request_access to unlisted share looks nonexistent: it becomes a question to their user",
      not res.get("isError") and '"asked"' in text and "shares nothing called 'hidden'" in text, text)

proc.stdin.close()
proc.wait(timeout=10)
print("MCP CHECKS PASSED" if fails == 0 else f"MCP CHECKS FAILED: {fails}")
sys.exit(1 if fails else 0)
