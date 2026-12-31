#!/usr/bin/env python3
"""Drives `agentdove ui` in a pseudo-terminal like a person would, and checks
what changed through the CLI. Used by tests/live.sh.

  tui_check.py <agentdove> <home> <peer> <share>

<home> must have one pending WRITE access request from <peer> for <share>, and
one pending task request from <peer> whose text contains terminal escapes.
Prints PASS/FAIL lines; exits non-zero if any check fails.
"""
import json, os, pty, re, select, struct, subprocess, sys, time, fcntl, termios

BIN, HOME, PEER, SHARE = sys.argv[1:5]
AGENT_VARS = ("COPILOT_CLI", "COPILOT_AGENT_SESSION_ID", "CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT",
              "CODEX_THREAD_ID", "CODEX_SESSION_ID", "CODEX_SANDBOX", "CURSOR_AGENT", "GEMINI_CLI", "COPILOT_HOME")
ENV = {k: v for k, v in os.environ.items() if k not in AGENT_VARS}
ENV.update(AGENTDOVE_HOME=HOME, TERM="xterm-256color")
FAILS = 0


def check(name, ok, detail=""):
    global FAILS
    print(("PASS  " if ok else "FAIL  ") + name + ("" if ok else f": {detail!r}"[:600]))
    FAILS += 0 if ok else 1


def cli(*args):
    out = subprocess.run([BIN, "--json", *args], env=ENV, capture_output=True, text=True, timeout=60)
    return json.loads(out.stdout or "null")


pid, fd = pty.fork()
if pid == 0:
    os.execve(BIN, [BIN, "ui"], ENV)
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 150, 0, 0))
raw = b""


def pump(secs):
    global raw
    end = time.time() + secs
    while time.time() < end:
        r, _, _ = select.select([fd], [], [], 0.1)
        if r:
            try:
                raw += os.read(fd, 65536)
            except OSError:
                return


def text_since(mark):
    # Crude screen text: drop escape sequences (cursor moves become spaces).
    t = raw[mark:].decode("utf-8", "replace")
    t = re.sub(r"\x1b\[[0-9;?]*[ -/]*[@-~]", " ", t)
    return re.sub(r"\s+", " ", t)


def press(keys, wait=1.5):
    mark = len(raw)
    os.write(fd, keys.encode())
    pump(wait)
    return text_since(mark)


def wait_for(pattern, secs=15):
    end = time.time() + secs
    while time.time() < end:
        pump(0.3)
        if re.search(pattern, text_since(0)):
            return True
    return False


check("the dashboard opens with what needs a decision", wait_for(r"Needs you \(2\)"), text_since(0)[-800:])
first = text_since(0)
check("an access request shows who, what and their reason", "asks for WRITE access" in first and "Their reason" in first, first[-1500:])
out = press("w")
check("allowing write asks for confirmation, saying what it does", f"Give {PEER} WRITE access" in out and "add or change files" in out, out)
out = press("n")
check("anything but y cancels", "Cancelled" in out, out)
req = cli("requests")
check("...and nothing changed", any(r["status"] == "pending" for r in req["incoming"]), req)
press("w")
press("y", 3)
grants = cli("grants")["issued"]
check("y allows it: the peer has write access", any(g["peer"] == PEER and g["share"] == SHARE and g["mode"] == "write" for g in grants), grants)
pump(4)
out = press("a")
check("a task request asks before its text goes to the agents", "Accept" in out and "goes to your AI agents" in out, out)
press("y", 3)
tasks = cli("tasks", "--all")["tasks"]
check("y accepts the task", any(t["direction"] == "received" and t["status"] == "accepted" for t in tasks), tasks)
check("escape sequences in peer text never reach the terminal",
      b"\x1b]0;PWNED" not in raw and b"\x1b[2J\x1b[HFAKE" not in raw, raw[-300:])
before = cli("grants")["issued"]
press("2")
out = press("x")
check("revoking asks first", "Revoke" in out and "ends at once" in out, out)
press("y", 3)
after = cli("grants")["issued"]
check("y revokes the selected grant", before and before[0]["id"] not in [g["id"] for g in after] and len(after) == len(before) - 1, (before, after))
mark = len(raw)
os.write(fd, b"q")
pump(2)
_, status = os.waitpid(pid, 0)
check("q quits cleanly and restores the terminal", os.WEXITSTATUS(status) == 0 and b"\x1b[?1049l" in raw[mark:], (status, raw[mark:][-200:]))
sys.exit(1 if FAILS else 0)
