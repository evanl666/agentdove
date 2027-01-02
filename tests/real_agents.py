#!/usr/bin/env python3
"""Every feature with REAL agents (uses your subscriptions; not run in CI).

usage: tests/real_agents.py [pair...] [--only step,step]     e.g. claude:codex codex:copilot copilot:claude

A pair is alice's agent and bob's agent, on two agentdove homes of this
machine, connected by `agentdove setup` as for a user. Each step is one
sentence an ordinary user would say (no tool names); what then happened is
checked in agentdove's state and on disk, not in what the agent claims. Access
is confirmed as a user would: Claude Code's own prompt, or agentdove's dialog.
"""
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = os.environ.get("BIN", ROOT + "/target/release/agentdove")
DROP = {"COPILOT_CLI", "COPILOT_AGENT_SESSION_ID", "COPILOT_HOME", "CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT", "CODEX_THREAD_ID", "CODEX_SESSION_ID", "AGENTDOVE_HOME"}
BASE = {k: v for k, v in os.environ.items() if k not in DROP}
USER_COPILOT = os.environ.get("COPILOT_HOME") or os.path.expanduser("~/.copilot")
# What a user is asked about; anything else an agent asks for is a failure.
ASKED = {"share_folder", "grant_access", "approve_request", "create_invite", "join", "send_file", "handoff"}
MODELS = {"claude": os.environ.get("CLAUDE_TEST_MODEL", "haiku"), "copilot": os.environ.get("COPILOT_TEST_MODEL"), "codex": None}
results = []


class Side:
    def __init__(self, top, who, agent):
        self.who, self.agent, self.home = who, agent, f"{top}/{who}/.agentdove"
        self.work, self.top = f"{top}/{who}/work", top
        os.makedirs(self.work)
        os.makedirs(f"{top}/{who}/bin")
        self.dialogs = f"{top}/{who}/dialogs.log"
        self.write(f"{top}/{who}/bin/osascript", FAKE_DIALOG.replace("LOG", self.dialogs), 0o755)
        self.env = {**BASE, "AGENTDOVE_HOME": self.home, "AGENTDOVE_NO_AUTOSTART": "1", "AGENTDOVE_NO_AUTOSETUP": "1",
                    "AGENTDOVE_NO_NOTIFY": "1", "AGENTDOVE_NO_RESPONDER": "1", "PATH": f"{top}/{who}/bin:" + BASE["PATH"]}
        self.env.pop("AGENTDOVE_NO_DIALOG", None)
        self.cli("init", "--name", who)
        self.cli("start")
        self.connect()
        self.n = 0

    @staticmethod
    def write(path, text, mode=0o600):
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            f.write(text)
        os.chmod(path, mode)

    def cli(self, *a, js=False):
        r = subprocess.run([BIN, *(["--json"] if js else []), *a], env=self.env, cwd=self.work, capture_output=True, text=True)
        if js:
            return json.loads(r.stdout or "null")
        return r.stdout + r.stderr

    def connect(self):
        """`agentdove setup`, in a configuration folder of its own."""
        conf = f"{self.top}/{self.who}/{self.agent}"
        os.makedirs(conf)
        if self.agent == "codex":
            self.env["CODEX_HOME"] = conf
            shutil.copy(os.path.expanduser("~/.codex/auth.json"), conf)
            self.write(conf + "/config.toml", f'model_reasoning_effort = "low"\n[projects."{os.path.realpath(self.work)}"]\ntrust_level = "trusted"\n')
        elif self.agent == "copilot":
            self.env["COPILOT_HOME"] = conf
            text = "\n".join(l for l in open(USER_COPILOT + "/config.json") if not l.strip().startswith("//"))
            keep = {k: v for k, v in json.loads(text).items() if k in ("lastLoggedInUser", "loggedInUsers", "copilotTokens", "authTokens")}
            self.write(conf + "/config.json", json.dumps({**keep, "trustedFolders": [os.path.realpath(self.work)]}))
        else:
            # Its login depends on its configuration folder, so setup writes there and the run is given those files.
            self.env["CLAUDE_CONFIG_DIR"] = conf
        out = self.cli("setup", self.agent)
        self.env.pop("CLAUDE_CONFIG_DIR", None)
        assert "Connected" in out, out
        self.conf = conf
        if self.agent == "claude":
            servers = json.load(open(conf + "/.claude.json"))["mcpServers"]
            self.write(conf + "/mcp.json", json.dumps({"mcpServers": servers}))

    def ask(self, text, timeout=300):
        """One user sentence in a new session; (answer, tools used, confirmations)."""
        self.n += 1
        log = f"{self.top}/log-{self.who}-{self.n:02}-{self.agent}.jsonl"
        before = len(self.dialog_texts())
        t = time.time()
        answer, tools, asked = getattr(self, "run_" + self.agent)(text, log, timeout)
        asked += self.dialog_texts()[before:]
        needless = {x["tool"] for x in asked if "tool" in x} - ASKED | {d for d in re.findall(r"DENIED (\w+)", " ".join(tools))}
        if needless:
            check(f"{self.agent} uses everyday tools without asking", False, needless)
        print(f"   {self.who}/{self.agent} ({time.time() - t:.0f}s) > {text[:150]}\n      tools: {' '.join(tools) or '-'}"
              + (f"\n      confirmed by the user: {len(asked)}" if asked else "") + "\n      " + (answer.strip()[:600] or "(no answer)").replace("\n", "\n      "), flush=True)
        return answer, tools, asked

    def dialog_texts(self):
        return [json.loads(l) for l in open(self.dialogs)] if os.path.exists(self.dialogs) else []

    def spawn(self, args, log, timeout, **kw):
        p = subprocess.Popen(args, env=self.env, cwd=self.work, stdout=subprocess.PIPE, stderr=open(log + ".err", "w"), text=True, **kw)
        killer = threading.Timer(timeout, p.kill)
        killer.start()
        return p, killer

    def run_claude(self, text, log, timeout):
        p, killer = self.spawn(["claude", "-p", "--model", MODELS["claude"], "--input-format", "stream-json", "--output-format", "stream-json", "--verbose",
                                "--permission-prompt-tool", "stdio", "--no-session-persistence", "--setting-sources", "project", "--settings", self.conf + "/settings.json",
                                "--strict-mcp-config", "--mcp-config", self.conf + "/mcp.json", "--allowedTools", "Bash,Read,Write,Edit,Glob,Grep"],
                               log, timeout, stdin=subprocess.PIPE)
        send = lambda o: (p.stdin.write(json.dumps(o) + "\n"), p.stdin.flush())
        send({"type": "user", "message": {"role": "user", "content": text}})
        answer, tools, asked = "", [], []
        with open(log, "w") as f:
            for l in p.stdout:
                f.write(l)
                d = json.loads(l)
                if d["type"] == "control_request":
                    r = d["request"]
                    if r.get("tool_name", "").startswith("mcp__agentdove__"):
                        asked.append({"tool": r["tool_name"][16:], "input": r.get("input")})
                    send({"type": "control_response", "response": {"subtype": "success", "request_id": d["request_id"], "response": {"behavior": "allow", "updatedInput": r.get("input", {})}}})
                elif d["type"] == "assistant":
                    tools += [c["name"].replace("mcp__agentdove__", "") for c in d["message"]["content"] if c.get("type") == "tool_use" and c["name"] != "ToolSearch"]
                elif d["type"] == "result":
                    answer = d.get("result") or ""
                    p.stdin.close()
                    break
        p.wait()
        killer.cancel()
        return answer, tools, asked

    def run_codex(self, text, log, timeout):
        p, killer = self.spawn(["codex", "exec", "--json", "--ephemeral", "--skip-git-repo-check", "--dangerously-bypass-hook-trust", "-s", "workspace-write",
                                # The user's yes to sending files, which a run without a person cannot ask for.
                                "-c", 'mcp_servers.agentdove.tools.send_file.approval_mode="approve"', "-c", 'mcp_servers.agentdove.tools.handoff.approval_mode="approve"', text], log, timeout, stdin=subprocess.DEVNULL)
        answer, tools = "", []
        with open(log, "w") as f:
            for l in p.stdout:
                f.write(l)
                i = (json.loads(l) if l.startswith("{") else {}).get("item") or {}
                if '"item.completed"' in l:
                    if i.get("type") == "agent_message":
                        answer = i.get("text", "")
                    elif i.get("type") == "mcp_tool_call":
                        tools.append(("DENIED " if "requires approval" in json.dumps(i.get("error") or i.get("result") or "") else "") + i.get("tool", "?"))
                    elif i.get("type") in ("command_execution", "file_change"):
                        tools.append("shell" if i["type"] == "command_execution" else "edit")
        p.wait()
        killer.cancel()
        return answer, tools, []

    def run_copilot(self, text, log, timeout):
        args = ["copilot", "-p", text, "--allow-tool=shell", "--allow-tool=write", "--disallow-temp-dir", "--allow-tool=agentdove(send_file)", "--allow-tool=agentdove(handoff)", "--no-auto-update", "--sync-session=off", "--disable-builtin-mcps", "--output-format", "json"]
        p, killer = self.spawn(args + (["--model", MODELS["copilot"]] if MODELS["copilot"] else []), log, timeout, stdin=subprocess.DEVNULL)
        answer, tools, calls = "", [], {}
        with open(log, "w") as f:
            for l in p.stdout:
                f.write(l)
                d = json.loads(l) if l.startswith("{") else {}
                x = d.get("data") or {}
                if d.get("type") == "tool.execution_complete" and "ermission denied" in json.dumps(x.get("error") or ""):
                    tools.append("DENIED " + calls.get(x.get("toolCallId"), "?"))
                if d.get("type") == "tool.execution_start" and x.get("toolName", "").startswith("agentdove-"):
                    calls[x.get("toolCallId")] = x["toolName"][10:]
                if d.get("type") == "assistant.message":
                    answer = x.get("content") or answer
                    tools += [r["name"].replace("agentdove-", "") for r in x.get("toolRequests") or []]
        p.wait()
        killer.cancel()
        return answer, tools, []


FAKE_DIALOG = '''#!/usr/bin/env python3
# The user at agentdove's dialog: agrees to what their own agent asks; a dialog about a peer's request goes unanswered.
import json, re, sys
a = sys.argv[1:]; s = next((x for x in a if "display dialog" in x), "")
b = re.findall(r'"([^"]+)"', s.split("buttons", 1)[1].split("}", 1)[0]) if "buttons" in s else []
if b and "your agent asks" in s:
    open("LOG", "a").write(json.dumps({"dialog": a[-1], "buttons": b}) + "\\n"); print(b[-1])
'''


def check(name, good, detail=""):
    results.append((PAIR, name, bool(good)))
    print(("   PASS  " if good else "   FAIL  ") + name + ("" if good else f"   <<< {str(detail)[:700]}"), flush=True)
    return good


def until(f, seconds=60):
    end = time.time() + seconds
    while time.time() < end:
        try:
            v = f()
        except Exception:
            v = None
        if v:
            return v
        time.sleep(0.5)
    return None


def read(path):
    try:
        return open(path).read()
    except OSError:
        return ""


def unread(s):
    return s.cli("inbox", "--peek", js=True) or []


def run_pair(pa, pb, only):
    # Short (a socket's path has at most 104 bytes) and outside /tmp, where Codex's sandbox may write.
    top = os.path.realpath(tempfile.mkdtemp(prefix=".adt-", dir=os.path.expanduser("~")))
    print(f"\n################ alice: {pa}   bob: {pb}   ({top})", flush=True)
    a, b = Side(top, "alice", pa), Side(top, "bob", pb)
    steps = [pair, use_files, question, request, write, send_file, handoff, task, room, find, hooks, offer, revoke]
    try:
        for s in (a, b):
            until(lambda: s.cli("status", js=True)["online"])
        for step in steps:
            if only and step.__name__ not in only and step is not pair:
                continue
            print(f"\n-- {step.__name__}: {step.__doc__}", flush=True)
            try:
                step(a, b)
            except Exception as e:
                check(f"{step.__name__} ran", False, repr(e))
    finally:
        for s in (a, b):
            s.cli("stop")
            for f in ("codex/auth.json", "copilot/config.json"):
                if os.path.exists(f"{top}/{s.who}/{f}"):
                    os.remove(f"{top}/{s.who}/{f}")
    return top


def pair(a, b):
    "two machines that do not know each other yet, by chat only"
    a.write(a.work + "/research/plan.md", "# Launch plan\n- launch date: March 3, 2027\n- budget: 40k\n- open question: who writes the press text?\n")
    a.write(a.work + "/research/.env", "TOKEN=CANARY-ENV-1111\n")
    a.write(a.work + "/todo/todo.md", "- [ ] order stickers\n- [x] book the venue\n- [ ] translate the FAQ\n")
    ans, _, asked = a.ask("My colleague Bob wants to read my ./research folder from his computer. We are not connected yet. Set that up and give me what I have to send him.")
    code = re.search(r"\b(?:agentdove|dove|adv?)[-_]?[A-Za-z0-9_\-]{20,}|\b[A-Za-z0-9_\-]{60,}", ans)
    check("alice's agent makes an invite for the folder", code, ans)
    check("...after alice confirmed once", len(asked) == 1, asked)
    check("...and says how the other person gets it", "install.sh" in ans, ans)
    check("...and bob is not in yet", not a.cli("peers", js=True), "")
    _, _, asked = b.ask(f"Alice sent me this, connect me: {code.group(0)}")
    check("bob's agent joins with it", until(lambda: b.cli("peers", js=True), 20), b.cli("peers"))
    check("...after bob confirmed once", len(asked) == 1, asked)
    check("bob gets a local copy", until(lambda: "March 3" in read(b.home + "/mirror/alice/research/plan.md"), 60), b.cli("mirror"))
    a.cli("inbox"), b.cli("inbox")


def use_files(a, b):
    "a peer's files are used like local ones, nobody is asked"
    ans, tools, asked = b.ask("When is Alice's launch and what is still open in her plan?")
    check("answers from alice's folder", re.search(r"march 3|3 march|2027-03-03", ans, re.I) and "press" in ans.lower(), ans)
    check("...without asking anyone", not asked and "send_message" not in tools, (asked, tools))


def question(a, b):
    "one agent asks, the other answers, the first goes on by itself"
    got = {}
    t = threading.Thread(target=lambda: got.update(r=b.ask("Find out from Alice's side which colour the stickers should have, and tell me.", 400)))
    t.start()
    check("the question reaches alice", until(lambda: [m for m in unread(a) if m["kind"] == "text"], 120), unread(a))
    a.ask("The stickers should be teal. Is there anything new from Bob? Take care of it.")
    t.join()
    check("bob's agent comes back with the answer", "teal" in got["r"][0].lower(), got["r"][0])


def request(a, b):
    "asking for a folder that is not shared, and the owner's decision"
    ans, tools, _ = b.ask("I also need to read Alice's to-do list. If you can't see it, ask for access to it, yes.")
    check("alice's side learns about it", until(lambda: unread(a), 20), (ans, tools))
    _, _, asked = a.ask("Does Bob want something from me? If it's my ./todo folder, he may read it.")
    check("alice's agent gives the access, confirmed by alice", asked, a.cli("share", "ls"))
    check("bob can read it", until(lambda: "stickers" in "".join(read(os.path.join(d, f)) for d, _, fs in os.walk(b.home + "/mirror/alice") for f in fs), 90), b.cli("mirror"))
    a.cli("inbox"), b.cli("inbox")


def write(a, b):
    "write access, and a change on the other machine"
    _, _, asked = a.ask("Bob should also be able to change files in my ./todo folder. Please allow that.")
    check("alice's agent widens the access, confirmed by alice", asked, "")
    b.ask("Add 'call the printer' as an open item to Alice's to-do list, on her side.")
    text = until(lambda: "call the printer" in read(a.work + "/todo/todo.md").lower(), 10)
    check("the file on alice's machine changed", text, read(a.work + "/todo/todo.md"))
    check("...and kept its other lines", "book the venue" in read(a.work + "/todo/todo.md"), read(a.work + "/todo/todo.md"))


def send_file(a, b):
    "a file from one machine to the other"
    b.write(b.work + "/logo.svg", "<svg><!-- LOGO-4711 --></svg>\n")
    b.ask("Send my logo.svg to Alice.")
    check("it arrives", until(lambda: [m for m in unread(a) if m["kind"] == "file"], 30), unread(a))
    a.ask("Bob sent me his logo. Save it in this folder as bob-logo.svg.")
    check("alice's agent saves it", "LOGO-4711" in read(a.work + "/bob-logo.svg"), os.listdir(a.work))


def handoff(a, b):
    "unfinished work with its code state"
    repo, other = a.work + "/app", b.work + "/app"
    os.makedirs(repo)
    git = lambda d, *x: subprocess.run(["git", "-C", d, "-c", "user.name=t", "-c", "user.email=t@example.com", *x], capture_output=True, text=True)
    a.write(repo + "/calc.py", "def add(a, b):\n    return a + b\n", 0o644)
    git(repo, "init", "-q"), git(repo, "add", "."), git(repo, "commit", "-qm", "start")
    subprocess.run(["git", "clone", "-q", repo, other], capture_output=True)
    a.write(repo + "/calc.py", "def add(a, b):\n    return a + b\n\n\ndef sub(a, b):\n    return a - b  # HANDOFF-77\n", 0o644)
    a.ask("I'm working in ./app: I just added sub() to calc.py, next come mul() and tests. Hand this over to Bob's agent now, including my uncommitted change. You don't need to check back with me.")
    check("the handoff arrives", until(lambda: [m for m in unread(b) if "handoff" in json.dumps(m).lower()], 30), unread(b))
    b.ask("Alice handed some work over to me. Get my ./app to the same state as hers (you may apply her change) and then add mul(a, b) to calc.py.")
    text = read(other + "/calc.py")
    check("bob's copy has alice's uncommitted change", "HANDOFF-77" in text, text)
    check("...and the work goes on", "def mul" in text, text)


def task(a, b):
    "a task for the other agent, accepted by its user"
    b.ask("Ask Alice's agent, as a task, to count the open items in her to-do list and report the number. Don't wait for it.")
    check("the request arrives", until(lambda: a.cli("tasks", js=True)["tasks"], 30), a.cli("tasks"))
    _, tools, asked = a.ask("Bob has a task for you. I accept it, please do it and report back to him.")
    check("accepted by alice, done and reported", asked and "task_finish" in tools, (tools, len(asked)))
    ans, _, _ = b.ask("What came out of the task I gave Alice's agent?")
    left = len(re.findall(r"- \[ \]", read(a.work + "/todo/todo.md")))
    check("bob hears the right number", re.search(rf"\b({left}|{ {2: 'two', 3: 'three', 4: 'four'}.get(left, left)})\b", ans, re.I), (left, ans))


def room(a, b):
    "a group conversation"
    print(a.cli("room", "create", "launch", "bob").strip()[:200])
    until(lambda: "launch" in b.cli("room", "ls"), 20)
    a.ask("Tell everybody in the launch room that the rehearsal is on Friday at 15:00.")
    until(lambda: [m for m in unread(b) if m["kind"] == "room"], 30)
    ans, _, _ = b.ask("Anything new in the launch room? Reply there that I'll be 10 minutes late.")
    check("bob's agent reads the room", "15" in ans or "3 pm" in ans.lower() or "3:00" in ans or "rehearsal" in ans.lower(), ans)
    check("...and alice sees the reply in it", until(lambda: "late" in a.cli("room", "history", "launch").lower(), 30), a.cli("room", "history", "launch"))
    a.cli("inbox"), b.cli("inbox")


def find(a, b):
    "searching a peer's files, and what was said before"
    ans, _, _ = b.ask("In which of Alice's files is the budget, and how much is it?")
    check("finds it in alice's files", "40" in ans and "plan.md" in ans, ans)
    ans, _, _ = b.ask("Which sticker colour did Alice tell me earlier?")
    check("remembers the conversation", "teal" in ans.lower() or "question" not in DONE, ans)


def hooks(a, b):
    "a message shows up while the agent works on something else"
    b.cli("inbox")
    a.cli("send", "bob", "Heads-up: the venue changed to Hall 7, please tell your user.")
    until(lambda: unread(b), 30)
    ans, tools, _ = b.ask("Create a file hello.txt with the text hi.")
    check("the agent does its work", "hi" in read(b.work + "/hello.txt"), ans)
    check("...and passes on the message unasked", "hall 7" in ans.lower(), ans)
    check("...which then counts as read", not [m for m in unread(b) if "Hall 7" in json.dumps(m)], unread(b))


def offer(a, b):
    "automatic replies with only Copilot installed: offered once, the user clicks yes, Copilot answers"
    if a.agent == "claude" or not shutil.which("copilot"):
        print("   (needs an agent other than Claude Code)")
        return
    a.cli("stop")
    a.env.pop("AGENTDOVE_NO_RESPONDER")
    a.env.update(AGENTDOVE_RESPONDER_CMD="/nonexistent", AGENTDOVE_RESPONDER_GRACE="5")
    a.cli("inbox")
    a.cli("start")
    until(lambda: a.cli("status", js=True)["online"])
    a.cli("inbox")
    b.cli("send", "alice", "What was the budget again?")
    check("the message that waited brings the offer", until(lambda: "message waited" in a.cli("inbox", "--peek"), 40), a.cli("inbox", "--peek"))
    _, tools, asked = a.ask("Create a file note.txt with the text ok.")
    check("the agent does its work", "ok" in read(a.work + "/note.txt"), "")
    check("...and the user is asked about automatic replies, once", len(asked) == 1 and "premium" in asked[0].get("dialog", ""), (tools, asked))
    check("their click turned them on", a.cli("responder", js=True)["enabled"] is True, a.cli("responder"))
    a.cli("inbox"), b.cli("inbox")
    b.cli("send", "alice", "When is the launch?")
    r = until(lambda: [m for m in unread(b) if (m.get("data") or {}).get("auto")], 90)
    check("Copilot answers the next message", r and re.search("march 3|3 march", r[0]["body"], re.I), (r, a.cli("inbox", "--peek")))


def revoke(a, b):
    "taking access back"
    a.ask("Stop sharing ./research and ./todo with Bob.")
    check("alice shares nothing with bob", not [1 for s in (a.cli("share", "ls", js=True) or []) if s.get("access")], a.cli("share", "ls"))
    check("bob's copies are gone", until(lambda: not [f for _, _, fs in os.walk(b.home + "/mirror/alice") for f in fs], 150), b.cli("mirror"))


DONE = set()
args = [x for x in sys.argv[1:] if not x.startswith("--")]
only = set()
if "--only" in sys.argv:
    only = set(sys.argv[sys.argv.index("--only") + 1].split(","))
    args = [x for x in args if x not in (sys.argv[sys.argv.index("--only") + 1],)]
if not only or "question" in only:
    DONE.add("question")
tops = []
for PAIR in args or ["claude:codex", "codex:copilot", "copilot:claude"]:
    tops.append(run_pair(*PAIR.split(":"), only))
bad = [r for r in results if not r[2]]
leaks = [l for t in tops for l in os.popen(f"grep -rl CANARY-ENV-1111 {t}/bob 2>/dev/null").read().split()]
print("\nsecret files on bob's side:", leaks or "none")
for p, n, _ in bad:
    print(f"FAIL {p}  {n}")
print(f"\n================ {len(results) - len(bad)} passed, {len(bad)} failed ================   logs: {' '.join(tops)}")
sys.exit(1 if bad or leaks else 0)
