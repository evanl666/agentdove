#!/usr/bin/env bash
# Two real machines on different networks: this one and a GitHub Actions VM
# (x86_64 Linux in GitHub's cloud) pair over the internet and use every
# feature, each side checking what it receives.
#
#   tests/remote_peer.sh            (needs gh with access to the repo; uses target/release)
#
# The workflow (.github/workflows/remote-peer.yml) runs `tests/remote_peer.sh
# remote` on the VM. The invite code is passed as a workflow input: it is
# single use and only opens a throwaway test folder.
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
PASS=0; FAIL=0
ok() { echo "PASS  $1"; PASS=$((PASS + 1)); }
bad() { echo "FAIL  $1"; FAIL=$((FAIL + 1)); }
js() { python3 -c "import json,sys; d=json.load(sys.stdin); print(eval(sys.argv[1]))" "$1"; }
export AGENTDOVE_NO_DIALOG=1 AGENTDOVE_NO_NOTIFY=1 AGENTDOVE_NO_AUTOSETUP=1 AGENTDOVE_NO_AUTOSTART=1
VARS=(COPILOT_CLI COPILOT_AGENT_SESSION_ID COPILOT_HOME CLAUDECODE CLAUDE_CODE_ENTRYPOINT CODEX_THREAD_ID CODEX_SESSION_ID CODEX_TOOL_CALL_ID CODEX_SANDBOX CURSOR_AGENT GEMINI_CLI)
UNSET=(); for v in "${VARS[@]}"; do UNSET+=(-u "$v"); done

wait_online() { for _ in $(seq 1 120); do grep -q True <<<"$("$@" --json status 2>/dev/null | js "d['online']")" && return 0; sleep 0.5; done; return 1; }
# Reads `inbox --from PEER` until text matching PATTERN arrives (other news
# about that peer, e.g. that it joined, may come first): wait_msg CMD PEER PATTERN
wait_msg() {
    local out="" end=$((SECONDS + 300))
    while [ "$SECONDS" -lt "$end" ]; do
        out+="$("$1" inbox --wait 60 --from "$2" 2>&1)"$'\n'
        grep -q -- "$3" <<<"$out" && break
    done
    printf '%s' "$out"
}

# ---------------------------------------------------------------- remote side
if [ "${1:-}" = remote ]; then
    BIN="$ROOT/target/release/agentdove"
    export AGENTDOVE_HOME="$HOME/agentdove-remote"
    R() { "$BIN" "$@"; }
    W="$HOME/remote-work"; mkdir -p "$W"
    R init --name gh-runner >/dev/null && R start >/dev/null
    wait_online R && ok "runner online" || bad "runner not online"
    OUT=$(R join "$CODE" --peer-name mac --no-setup --no-autostart 2>&1)
    grep -q "Paired with 'mac'" <<<"$OUT" && ok "paired with the other machine over the internet" || { bad "join: $OUT"; exit 1; }
    OUT=$(R ping mac 2>&1); echo "      $OUT"
    grep -q "is online" <<<"$OUT" && ok "ping" || bad "ping: $OUT"
    OUT=$(R ls mac test -r 2>&1)
    grep -q "docs/guide.md" <<<"$OUT" && ! grep -q ".env" <<<"$OUT" && ok "list (secrets hidden)" || bad "ls: $OUT"
    grep -q "Launch date: March 3" <<<"$(R cat mac test notes.md 2>&1)" && ok "read a file" || bad "cat"
    grep -q "notes.md:1" <<<"$(R search mac test "launch date" 2>&1)" && ok "search" || bad "search"
    S=$(date +%s); R fetch mac test blob.bin -o "$W/blob.bin" >/dev/null 2>&1; E=$(date +%s)
    [ "$(sha256sum "$W/blob.bin" | cut -d' ' -f1)" = "$BLOB_SHA" ] && ok "16 MiB download intact ($((16384 / (E - S + 1))) KiB/s)" || bad "download corrupted"
    R fetch mac test docs -o "$W/docs" --sync >/dev/null 2>&1
    grep -q "1 unchanged" <<<"$(R fetch mac test docs -o "$W/docs" --sync 2>&1)" && ok "folder sync (second run: unchanged)" || bad "sync"
    grep -q Delivered <<<"$(R send mac "hello from github" 2>&1)" && ok "message to the other machine" || bad "send"
    OUT=$(wait_msg R mac "reply from mac")
    grep -q "reply from mac" <<<"$OUT" && grep -q "reply to" <<<"$OUT" && ok "threaded reply from the other machine" || bad "reply: $OUT"
    printf '# Handoff from the runner\nEverything checked out on Linux x86_64.\n' >"$W/handoff.md"
    grep -q "Sent handoff.md" <<<"$(R send-file mac "$W/handoff.md" --note "runner results" 2>&1)" && ok "handoff file sent" || bad "send-file"
    grep -q "sent to mac" <<<"$(R request mac test --write --reason "remote test" 2>&1)" && ok "asked for write access" || bad "request"
    GRANTED=""
    for _ in $(seq 1 150); do grep -q "you can write" <<<"$(R shares mac 2>&1)" && { GRANTED=1; break; }; sleep 2; done
    [ -n "$GRANTED" ] && ok "owner approved write access" || bad "write access not granted"
    echo "written by the runner" >"$W/up.md"
    grep -q Wrote <<<"$(R put mac test "$W/up.md" from-runner/up.md 2>&1)" && ok "wrote into the other machine's folder" || bad "put"
    cat >"$W/mcp.py" <<'EOF'
import json, subprocess, sys
p = subprocess.Popen([sys.argv[1], "mcp"], cwd=sys.argv[2], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
n = 0
def call(tool, **args):
    global n
    n += 1
    msg = {"jsonrpc": "2.0", "id": n, "method": "tools/call", "params": {"name": tool, "arguments": args}} if tool else \
          {"jsonrpc": "2.0", "id": n, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}}
    p.stdin.write((json.dumps(msg) + "\n").encode()); p.stdin.flush()
    while True:
        m = json.loads(p.stdout.readline())
        if m.get("id") == n:
            r = m.get("result", {})
            return "\n".join(c.get("text", "") for c in r.get("content", []) if c.get("type") == "text"), r.get("isError", False)
call(None)
for tool, args, want in [
    ("peers", {}, "mac"),
    ("read_file", {"peer": "mac", "share": "test", "path": "notes.md"}, "March 3"),
    ("search_files", {"peer": "mac", "share": "test", "query": "Launch"}, "notes.md"),
    ("fetch_file", {"peer": "mac", "share": "test", "path": "docs/guide.md"}, "files"),
    ("send_message", {"to": "mac", "text": "agent on the runner says hi"}, "delivered"),
    ("history", {"peer": "mac"}, "reply from mac"),
]:
    text, err = call(tool, **args)
    good = want in text and not err
    print(("PASS" if good else "FAIL") + f"  mcp {tool}" + ("" if good else f": {text[:300]}"))
p.kill()
EOF
    OUT=$(python3 "$W/mcp.py" "$BIN" "$W" 2>&1); echo "$OUT"
    PASS=$((PASS + $(grep -c '^PASS' <<<"$OUT"))); FAIL=$((FAIL + $(grep -c '^FAIL' <<<"$OUT")))
    R send mac "runner done" >/dev/null 2>&1
    R stop >/dev/null
    echo; echo "================ remote: $PASS passed, $FAIL failed ================"
    [ "$FAIL" -eq 0 ]
    exit
fi

# ----------------------------------------------------------------- local side
REPO=${AGENTDOVE_REPO:-evanl666/agentdove}
REF=${AGENTDOVE_REF:-main}
BIN="$ROOT/target/release/agentdove"
T=${AGENTDOVE_TEST_DIR:-/tmp/agentdove-remote}
export AGENTDOVE_HOME="$T/unused"
M() { env "${UNSET[@]}" AGENTDOVE_HOME="$T/mac" "$BIN" "$@"; }
cleanup() { M stop >/dev/null 2>&1; true; }
trap cleanup EXIT
cleanup; rm -rf "$T"; mkdir -p "$T/share/docs" "$T/saved"
echo "Launch date: March 3" >"$T/share/notes.md"
echo "# Guide" >"$T/share/docs/guide.md"
echo "SECRET=1" >"$T/share/.env"
head -c $((16 * 1024 * 1024)) /dev/urandom >"$T/share/blob.bin"
SHA=$(python3 -c "import hashlib,sys;print(hashlib.sha256(open(sys.argv[1],'rb').read()).hexdigest())" "$T/share/blob.bin")
M init --name mac >/dev/null && M start >/dev/null
wait_online M && ok "this machine online" || bad "not online"
CODE=$(M --json share "$T/share" --name test | js "d['invite']['code']")
gh workflow run remote-peer.yml -R "$REPO" --ref "$REF" -f code="$CODE" -f blob_sha="$SHA" || { bad "could not start the workflow"; exit 1; }
sleep 8
RUN=$(gh run list -R "$REPO" --workflow remote-peer.yml --limit 1 --json databaseId --jq '.[0].databaseId')
echo "      remote run: https://github.com/$REPO/actions/runs/$RUN (building on the VM first)"
PAIRED=""
for _ in $(seq 1 360); do grep -q gh-runner <<<"$(M peers 2>&1)" && { PAIRED=1; break; }; sleep 5; done
[ -n "$PAIRED" ] && ok "the VM paired with this machine" || { bad "the VM never paired"; exit 1; }
OUT=$(wait_msg M gh-runner "hello from github")
grep -q "hello from github" <<<"$OUT" && ok "message from the VM" || bad "no message: $OUT"
MID=$(M --json history gh-runner | js "[m['id'] for m in d if m.get('body')=='hello from github'][-1]")
grep -q Delivered <<<"$(M send gh-runner "reply from mac" --reply-to "$MID" 2>&1)" && ok "threaded reply delivered" || bad "reply"
RID=""
for _ in $(seq 1 120); do
    RID=$(M --json requests | js "([r['id'] for r in d['incoming'] if r['status']=='pending'] or [''])[0]")
    [ -n "$RID" ] && break
    sleep 2
done
[ -n "$RID" ] && M approve "$RID" >/dev/null && ok "approved the VM's write request" || bad "no write request"
UP=""
for _ in $(seq 1 120); do [ -f "$T/share/from-runner/up.md" ] && { UP=1; break; }; sleep 2; done
[ -n "$UP" ] && grep -q "written by the runner" "$T/share/from-runner/up.md" && ok "the VM wrote into this machine's folder" || bad "write from the VM missing"
FID=$(M --json inbox --peek --all --from gh-runner | js "([m['id'] for m in d if m['kind']=='file'] or [''])[-1]")
[ -n "$FID" ] && M save "$FID" -o "$T/saved/" >/dev/null && grep -q "Linux x86_64" "$T/saved/handoff.md" && ok "handoff file from the VM saved" || bad "handoff file"
for _ in $(seq 1 120); do grep -q "runner done" <<<"$(M inbox --peek --all --from gh-runner 2>&1)" && break; sleep 2; done
grep -q "agent on the runner says hi" <<<"$(M inbox --peek --all --from gh-runner 2>&1)" && ok "message from the VM's agent (MCP)" || bad "no MCP message"
gh run watch "$RUN" -R "$REPO" --exit-status >/dev/null 2>&1 && ok "remote side passed" || bad "remote side failed"
gh run view "$RUN" -R "$REPO" --log 2>/dev/null | grep -E "(PASS|FAIL|is online)  ?" | sed -E 's/^.*\t[0-9TZ:.-]+ /      remote: /'

echo
echo "================ $PASS passed, $FAIL failed ================"
[ "$FAIL" -eq 0 ]
