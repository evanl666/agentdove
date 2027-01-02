#!/usr/bin/env python3
"""The settings files `agentdove setup` writes for agents without a command of
their own, in a throwaway home (used by tests/live.sh; no agent is needed).

usage: agents_check.py <agentdove> <new folder>     prints "PASS …" / "FAIL …" lines
"""
import json
import os
import re
import shutil
import subprocess
import sys

BIN, HOME = os.path.realpath(sys.argv[1]), sys.argv[2]
CONFIG = f"{HOME}/.config"
VSCODE = f"{HOME}/Library/Application Support/Code/User" if sys.platform == "darwin" else f"{CONFIG}/Code/User"
DROP = ("AGENTDOVE", "CLAUDE", "CODEX", "COPILOT", "XDG_", "HERMES", "QWEN", "KIMI", "GROK", "VIBE", "PI_")


def report(what, ok, got=""):
    print(f"{'PASS' if ok else 'FAIL'}  {what}" + ("" if ok else f": {str(got)[:500]}"), flush=True)


def run(*args, program=BIN, **env):
    clean = {k: v for k, v in os.environ.items() if not k.startswith(DROP)}
    clean.update(HOME=HOME, PATH="/usr/bin:/bin", AGENTDOVE_NO_AUTOSTART="1", **env)
    p = subprocess.run([program, *args], env=clean, cwd=HOME, capture_output=True, text=True, stdin=subprocess.DEVNULL, timeout=120)
    return p.stdout + p.stderr


def read(path):
    return open(path).read() if os.path.exists(path) else None


def jsonc(text):
    return json.loads(re.sub(r",(\s*[}\]])", r"\1", re.sub(r"(?m)(^|\s)//.*$", "", text)))


def at(text, *keys):
    v = jsonc(text)
    for k in keys:
        v = v[k]
    return v


# agent: (settings file, what the user has in it, how to find agentdove's command in it)
plain = lambda key: lambda t: at(t, key, "agentdove", "command")
FILES = {
    "cursor": (f"{HOME}/.cursor/mcp.json", '{\n  "mcpServers": {\n    "mine": { "command": "x" } // keep\n  }\n}\n', plain("mcpServers")),
    "gemini": (f"{HOME}/.gemini/settings.json", '{\n    // four spaces\n    "theme": "dark",\n    "list": ["a", "b"],\n    "hooks": {\n        "AfterTool": [\n            { "hooks": [{ "type": "command", "command": "mine" }] } // my hook\n        ]\n    }\n}\n', plain("mcpServers")),
    "antigravity": (f"{HOME}/.gemini/config/mcp_config.json", "", plain("mcpServers")),
    "opencode": (f"{CONFIG}/opencode/opencode.jsonc", '{\n  // mine\n  "share": "disabled",\n  "mcp": { "other": { "type": "local", "command": ["x"] } },\n}\n', lambda t: at(t, "mcp", "agentdove", "command")[0]),
    "openclaw": (f"{HOME}/.openclaw/openclaw.json", "{\n  // JSON5\n  gateway: { port: 18789 },\n}\n", lambda t: re.search(r'"?servers"?: \{\s*"agentdove": \{\s*"command": "([^"]+)"', t).group(1)),
    "hermes": (f"{HOME}/.hermes/config.yaml", "# mine\nmodel:\n  default: m\nmcp_servers:\n  other:\n    command: x\n\n# end\ntoolsets: [a]\n", lambda t: re.search(r'(?m)^mcp_servers:\n  agentdove:\n    command: "([^"]+)"', t).group(1)),
    "qwen": (f"{HOME}/.qwen/settings.json", '{\n  "permissions": {\n    "allow": ["Bash(ls)"]\n  }\n}\n', plain("mcpServers")),
    "kilo": (f"{CONFIG}/kilo/kilo.jsonc", "{}\n", lambda t: at(t, "mcp", "agentdove", "command")[0]),
    "goose": (f"{CONFIG}/goose/config.yaml", "GOOSE_MODEL: m # fast\nextensions:\n  developer:\n    enabled: true\n", lambda t: re.search(r'(?m)^extensions:\n  agentdove:\n(?:    .*\n)*?    cmd: "([^"]+)"', t).group(1)),
    "crush": (f"{CONFIG}/crush/crush.json", "", plain("mcp")),
    "cline": (f"{HOME}/.cline/data/settings/cline_mcp_settings.json", "", lambda t: at(t, "mcpServers", "agentdove", "transport", "command")),
    "kimi": (f"{HOME}/.kimi-code/mcp.json", "", plain("mcpServers")),
    "grok": (f"{HOME}/.grok/config.toml", '# mine\n[models]\ndefault = "m" # best\n# temperature = 0.5\n', lambda t: re.search(r'(?m)^\[mcp_servers\.agentdove\]\ncommand = "([^"]+)"', t).group(1)),
    "vibe": (f"{HOME}/.vibe/config.toml", 'active_model = "m"\n\n[[mcp_servers]]\nname = "other"\ntransport = "stdio"\ncommand = "x"\n', lambda t: re.search(r'(?m)^\[\[mcp_servers\]\]\nname = "agentdove"\ntransport = "stdio"\ncommand = "([^"]+)"', t).group(1)),
    "amp": (f"{CONFIG}/amp/settings.json", '{\n  "amp.showCosts": true\n}\n', plain("amp.mcpServers")),
    "droid": (f"{HOME}/.factory/mcp.json", "", plain("mcpServers")),
    "auggie": (f"{HOME}/.augment/settings.json", '{\n  "model": "m"\n}\n', plain("mcpServers")),
    "vscode": (f"{VSCODE}/mcp.json", '{\n\t"servers": {\n\t\t"mine": { "command": "x" }\n\t},\n\t"inputs": []\n}\n', plain("servers")),
    "windsurf": (f"{CONFIG}/devin/mcp_config.json", "", plain("mcpServers")),
    "kiro": (f"{HOME}/.kiro/settings/mcp.json", "", plain("mcpServers")),
    "pi": (f"{HOME}/.pi/agent/mcp.json", "", plain("mcpServers")),
}
PLUGINS = {a: f"{CONFIG}/{a}/plugin/agentdove.js" for a in ("opencode", "kilo")}
FOLDER = {"gemini": f"{HOME}/.gemini", "antigravity": f"{HOME}/.gemini/config", "cline": f"{HOME}/.cline/data", "kiro": f"{HOME}/.kiro"}

os.makedirs(HOME)
names = run("setup")
report("with no agent on the machine, setup says which ones it supports", "No supported coding agent found" in names and "OpenClaw" in names and "Kiro" in names, names)
for agent, (path, text, _) in FILES.items():
    os.makedirs(FOLDER.get(agent, os.path.dirname(path)), exist_ok=True)
    if text:
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            f.write(text)
        os.chmod(path, 0o600)
dry = run("setup", "--dry-run")
report("setup --dry-run names each file and changes nothing", all(p in dry for p, _, _ in FILES.values()) and all((read(p) or "") == t for p, t, _ in FILES.values()), dry)
out = run("setup")
report("setup connects every agent there is", out.count("✓ Connected") == len(FILES) and "!" not in out, out)
report("...and explains once that they no longer ask each time", out.count("without asking each time") == 4 and out.count("setup --ask") == 1, out)
wrong = {}
for agent, (path, text, command) in FILES.items():
    new = read(path) or ""
    try:
        assert command(new) == BIN, command(new)
        for line in text.splitlines():
            kept = re.sub(r"[\s,{}\[\]]+", "", line)
            assert kept in re.sub(r"[\s,{}\[\]]+", "", new), f"lost {line!r}"
        assert os.stat(path).st_mode & 0o077 == 0, "readable by others"
    except Exception as e:
        wrong[agent] = f"{e!r} in {new[:300]}"
report("each file has agentdove's entry, and all the user had in it", not wrong, wrong)
again = run("setup")
report("setup again changes nothing", again.count("already connected") == len(FILES) and "+" not in again, again)
doctor = run("doctor", AGENTDOVE_NO_DIALOG="1", AGENTDOVE_NO_NOTIFY="1")
report("doctor sees them all connected, with nothing left to do", doctor.count("can use agentdove") == len(FILES) and "agentdove setup" not in doctor.split("starts at login")[-1].split("can use agentdove", 1)[-1], doctor)
run("stop")

qwen = jsonc(read(FILES["qwen"][0]))
report("Qwen Code: hooks, local copies, and everyday tools without asking (not sending files)",
       set(qwen["hooks"]) == {"SessionStart", "UserPromptSubmit", "PostToolUse", "Stop"} and qwen["context"]["includeDirectories"] == [f"{HOME}/.agentdove/mirror"]
       and "Bash(ls)" in qwen["permissions"]["allow"] and "mcp__agentdove__inbox" in qwen["permissions"]["allow"] and not any(t.endswith(("__send_file", "__handoff")) for t in qwen["permissions"]["allow"]), qwen)
policy = f"{HOME}/.gemini/policies/agentdove.toml"
report("Gemini CLI: a rule for the everyday tools", '"inbox"' in read(policy) and '"handoff"' not in read(policy) and '"send_file"' not in read(policy), read(policy))
report("...and its model sees agentdove's tools at once", qwen["mcpServers"]["agentdove"].get("alwaysLoadTools") is True, qwen["mcpServers"])
crush = jsonc(read(FILES["crush"][0]))
report("Crush: only the hook whose output its model sees", list(crush["hooks"]) == ["PostToolUse"] and "mcp_agentdove_inbox" in crush["permissions"]["allowed_tools"], crush)
report("Kiro: everyday tools are in autoApprove", "inbox" in at(read(FILES["kiro"][0]), "mcpServers", "agentdove", "autoApprove"), read(FILES["kiro"][0]))
report("OpenCode and Kilo Code get the plugin", all(json.dumps(BIN) in (read(p) or "") for p in PLUGINS.values()), PLUGINS)

run("setup", "--ask", "qwen", "crush", "kiro")
allow = [jsonc(read(FILES["qwen"][0]))["permissions"]["allow"], jsonc(read(FILES["crush"][0]))["permissions"]["allowed_tools"], at(read(FILES["kiro"][0]), "mcpServers", "agentdove", "autoApprove")]
report("setup --ask: asked again, except where agentdove's own dialog asks", all(not any(t.endswith("inbox") for t in l) and any(t.endswith("share_folder") for t in l) for l in allow), allow)
run("setup", "--ask", "gemini")
report("...for Gemini CLI too", '"inbox"' not in read(policy) and '"join"' in read(policy), read(policy))
# ...and what the user allowed since then stays allowed.
for agent, edit in {"qwen": lambda d: d["permissions"]["allow"].append("mcp__agentdove__inbox"), "kiro": lambda d: d["mcpServers"]["agentdove"]["autoApprove"].append("inbox")}.items():
    d = jsonc(read(FILES[agent][0]))
    edit(d)
    json.dump(d, open(FILES[agent][0], "w"))
run("setup")
report("a later setup keeps what the user allowed after --ask", all("inbox" in read(FILES[a][0]) for a in ("qwen", "kiro")), read(FILES["kiro"][0]))
run("setup", "--no-ask")

# An update: a newer plugin file is written without a word, a new agent is only mentioned.
with open(PLUGINS["opencode"], "a") as f:
    f.write("// an older version\n")
run("setup", "--remove", "cursor")
out = run("setup", "--refresh-hooks")
report("an update refreshes the plugin quietly and names what is not connected", "older version" not in read(PLUGINS["opencode"]) and "Cursor" in out and out.count("\n") == 1 and "agentdove" not in read(FILES["cursor"][0]), out)
config = json.load(open(f"{HOME}/.agentdove/config.json"))
with open(f"{HOME}/.agentdove/config.json", "w") as f:
    json.dump({**config, "approved": []}, f)
out = run("setup", "--refresh-hooks")
report("...and says how to stop an older connection from asking each time", "Gemini CLI, Qwen Code, Crush and Kiro" in out and "run once" in out, out)
run("setup", "cursor")

# The user's own changes: another plugin of that name, a file agentdove cannot read.
run("setup", "--remove", "kilo")
os.makedirs(os.path.dirname(PLUGINS["kilo"]), exist_ok=True)
open(PLUGINS["kilo"], "w").write("// my own\n")
out = run("setup", "kilo")
report("a plugin file that is not agentdove's stays", "not agentdove's" in out and read(PLUGINS["kilo"]) == "// my own\n", out)
run("setup", "--remove", "kilo")
report("...also when disconnecting", read(PLUGINS["kilo"]) == "// my own\n")
os.remove(PLUGINS["kilo"])
open(f"{CONFIG}/kilo/kilo.jsonc", "w").write("{ broken")
out = run("setup", "kilo")
report("a settings file that cannot be read is left alone, with what to do", "! Kilo Code" in out and "setup json" in out and read(f"{CONFIG}/kilo/kilo.jsonc") == "{ broken", out)
open(f"{CONFIG}/kilo/kilo.jsonc", "w").write("{}\n")
run("setup", "kilo")

# OpenCode 2 keeps servers one level deeper.
v2 = '{\n  "mcp": {\n    "servers": {\n      "other": { "type": "local", "command": ["x"] }\n    }\n  }\n}\n'
run("setup", "--remove", "opencode")
open(FILES["opencode"][0], "w").write(v2)
run("setup", "opencode")
text = read(FILES["opencode"][0])
report("OpenCode 2's settings get the entry where and how it reads it", at(text, "mcp", "servers", "agentdove", "command")[0] == BIN and "timeout" not in at(text, "mcp", "servers", "agentdove") and "agentdove" not in jsonc(text)["mcp"], text)
run("setup", "--remove", "opencode")
report("...and lose it again", jsonc(read(FILES["opencode"][0])) == jsonc(v2), read(FILES["opencode"][0]))
# Connected earlier, in the old place and without the longer timeout; then OpenCode 2 added a server.
entry = {"type": "local", "command": ["npx", "-y", "agentdove", "mcp"]}
open(FILES["opencode"][0], "w").write(json.dumps({"mcp": {"agentdove": entry, "servers": {"other": {"type": "local", "command": ["x"]}}}}))
out = run("setup", "opencode")
got = jsonc(read(FILES["opencode"][0]))["mcp"]
report("an entry from before is found, kept, and given the longer timeout", "already connected" in out and got == {"agentdove": {**entry, "timeout": 43200000}, "servers": {"other": {"type": "local", "command": ["x"]}}}, out + str(got))
second = f"{CONFIG}/opencode/opencode.json"
open(second, "w").write(json.dumps({"mcp": {"servers": {"agentdove": entry}}}))
run("setup", "--remove", "opencode")
report("...and removed from every place", "agentdove" not in read(FILES["opencode"][0]) + read(second) and "other" in read(FILES["opencode"][0]), read(FILES["opencode"][0]) + read(second))
os.remove(second)
# npx runs a copy that may be gone tomorrow: the hooks need one that stays.
open(FILES["opencode"][0], "w").write(json.dumps({"mcp": {"agentdove": entry}}))
os.makedirs(f"{HOME}/_npx/1")
shutil.copy(BIN, f"{HOME}/_npx/1/agentdove")
out = run("setup", "opencode", program=f"{HOME}/_npx/1/agentdove")
stable = f"{HOME}/.local/bin/agentdove"
report("setup through npx leaves the program its hooks run", os.access(stable, os.X_OK) and json.dumps(stable) in read(PLUGINS["opencode"]), out)
run("setup", "--remove", "opencode", program=f"{HOME}/_npx/1/agentdove")
shutil.rmtree(f"{HOME}/_npx")
os.remove(stable)
open(FILES["opencode"][0], "w").write(FILES["opencode"][1])
run("setup", "opencode")

grok_text, gemini_text = read(FILES["grok"][0]), read(FILES["gemini"][0])
out = run("setup", "--remove")
report("setup --remove disconnects them all", out.count("✓ Disconnected") == len(FILES), out)

report("a comment at the end of a TOML file stays where it was", grok_text.index("# temperature") < grok_text.index("[mcp_servers"), grok_text)
report("hooks are added without touching the rest of the file", all(l in gemini_text for l in FILES["gemini"][1].splitlines()[1:4] + ["// my hook"]) and gemini_text.count("agentdove hook") == 4, gemini_text)
left = {}
for agent, (path, text, _) in FILES.items():
    now = read(path) or ""
    if "agentdove" in now or text and (path.endswith((".yaml", ".toml")) or agent == "gemini") and now != text or text and agent != "openclaw" and not path.endswith((".yaml", ".toml")) and jsonc(now) != jsonc(text):
        left[agent] = now
open(FILES["opencode"][0], "w").write(json.dumps({"mcp": {"agentdove": entry}}))
out = run("setup", "--refresh-hooks")
report("after disconnecting, an update adds nothing again", not out.strip() and not read(PLUGINS["opencode"]) and jsonc(read(FILES["opencode"][0])) == {"mcp": {"agentdove": entry}}, out)
open(FILES["opencode"][0], "w").write(FILES["opencode"][1])
report("...and leaves every file as the user had it", not left and not any(read(p) for p in [*PLUGINS.values(), policy]), left)
run("stop")
