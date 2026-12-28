#!/usr/bin/env bash
# Live end-to-end and adversarial tests for agentlink.
#
# Runs several real nodes on this machine that talk over iroh (direct QUIC and,
# in a separate section, relay-only), real attack clients (examples/adversary.rs)
# and a real MCP client (tests/mcp_check.py).
#
#   cargo build --release --bins --examples && tests/live.sh
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN="$ROOT/target/release/agentlink"
ADV="$ROOT/target/release/examples/adversary"
T=${AGENTLINK_TEST_DIR:-/tmp/agentlink-live}
export AGENTLINK_NO_DIALOG=1 AGENTLINK_NO_NOTIFY=1
PASS=0
FAIL=0
EVIL_PID=""

ok() { echo "PASS  $1"; PASS=$((PASS + 1)); }
bad() { echo "FAIL  $1"; FAIL=$((FAIL + 1)); }
expect() { local n=$1; shift; local out; if out=$("$@" 2>&1); then ok "$n"; else bad "$n: $out"; fi; }
expect_fail() { local n=$1; shift; local out; if out=$("$@" 2>&1); then bad "$n (unexpectedly succeeded): $out"; else ok "$n"; fi; }
expect_out() {
    local n=$1 pat=$2; shift 2
    local out; out=$("$@" 2>&1)
    if grep -qE -- "$pat" <<<"$out"; then ok "$n"; else bad "$n: $out"; fi
}
expect_no_out() {
    local n=$1 pat=$2; shift 2
    local out; out=$("$@" 2>&1)
    if grep -qE -- "$pat" <<<"$out"; then bad "$n: $out"; else ok "$n"; fi
}
section() { echo; echo "== $1"; }

AGENT_VARS=(COPILOT_CLI COPILOT_AGENT_SESSION_ID CLAUDECODE CLAUDE_CODE_ENTRYPOINT CODEX_THREAD_ID CODEX_SESSION_ID CODEX_TOOL_CALL_ID CODEX_SANDBOX
    CODEX_SANDBOX_NETWORK_DISABLED CODEX_MANAGED_BY_NPM CURSOR_AGENT GEMINI_CLI)
UNSET=(); for v in "${AGENT_VARS[@]}"; do UNSET+=(-u "$v"); done
# A command as typed by an AI agent (agent marker present) / by a human.
agent() { local h=$1; shift; env "${UNSET[@]}" CLAUDECODE=1 AGENTLINK_HOME="$T/$h" "$BIN" "$@"; }
human() { local h=$1; shift; env "${UNSET[@]}" AGENTLINK_HOME="$T/$h" "$BIN" "$@"; }
js() { python3 -c "import json,sys; d=json.load(sys.stdin); print(eval(sys.argv[1]))" "$1"; }
sha() { shasum -a 256 "$1" | cut -d' ' -f1; }

cleanup() {
    for h in a b c r1 r2; do
        [ -S "$T/$h/agentlink.sock" ] && human "$h" stop >/dev/null 2>&1
    done
    [ -n "$EVIL_PID" ] && kill "$EVIL_PID" 2>/dev/null
    true
}
trap cleanup EXIT

wait_online() {
    for _ in $(seq 1 40); do
        human "$1" --json status | js "d['online']" | grep -q True && return 0
        sleep 0.5
    done
    return 1
}

[ -x "$BIN" ] && [ -x "$ADV" ] || { echo "build first: cargo build --release --bins --examples"; exit 2; }
# Never let a test touch the real ~/.agentlink.
export AGENTLINK_HOME="$T/unused-default-home"
cleanup
rm -rf "$T"
mkdir -p "$T/work/out/docs" "$T/work/pub" "$T/work/hidden" "$T/work/bws" "$T/work/dl"
for i in 1 2 3 4 5 6; do mkdir -p "$T/work/s$i"; done
echo "hello from A" >"$T/work/out/readme.md"
printf '# Notes\nshared notes\n' >"$T/work/out/docs/notes.md"
python3 -c "import base64,sys;sys.stdout.buffer.write(base64.b64decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=='))" >"$T/work/out/docs/pixel.png"
echo "SECRET=hunter2" >"$T/work/out/.env"
mkdir -p "$T/work/out/.git" && echo cfg >"$T/work/out/.git/config"
echo "outside" >"$T/work/outside.txt"
ln -s "$T/work/outside.txt" "$T/work/out/escape-link.txt"
ln -s "$T/a" "$T/work/out/state-link"
ln -s "$T/work" "$T/work/out/outside-dir-link"
head -c $((96 * 1024 * 1024)) /dev/urandom >"$T/work/out/video.mp4"

section "identity and daemons"
expect "init alice" human a init --name alice
expect "init bob" human b init --name bob
expect "init carol" human c init --name carol
expect "start a" human a start
expect "start b" human b start
expect "start c" human c start
wait_online a && ok "alice online via relay" || bad "alice online via relay"
wait_online b && ok "bob online via relay" || bad "bob online via relay"
expect_out "invalid name rejected" "invalid name" human a init --name "Bad Name!"
expect_fail "second daemon refused" env AGENTLINK_HOME="$T/a" "$BIN" up
[ "$(stat -f %Lp "$T/a")" = "700" ] && ok "home dir is 0700" || bad "home dir perms $(stat -f %Lp "$T/a")"
[ "$(stat -f %Lp "$T/a/secret.key")" = "600" ] && ok "secret key is 0600" || bad "secret key perms"
[ "$(stat -f %Lp "$T/a/agentlink.sock")" = "600" ] && ok "control socket is 0600" || bad "socket perms"

section "owner actions are human-only"
expect_out "agent cannot share" "must be run by a human" agent a share add "$T/work/out" --name out
expect "human shares out (unlisted)" human a share add "$T/work/out" --name out
expect "human shares pub (listed)" human a share add "$T/work/pub" --name pub --listed
expect "human shares hidden (unlisted)" human a share add "$T/work/hidden" --name hidden
for i in 1 2 3 4 5 6; do human a share add "$T/work/s$i" --name "s$i" --listed >/dev/null; done
expect_out "home dir refused" "whole home directory" human a share add "$HOME"
expect_out "state dir refused" "own state directory" human a share add "$T/a"
expect_out "duplicate share refused" "already exists" human a share add "$T/work/pub" --name pub
expect_out "agent cannot invite" "must be run by a human" agent a invite --share out

section "pairing"
CODE=$(human a --json invite --share out --mode read | js "d['code']")
[ ${#CODE} -lt 300 ] && ok "invite code is short (${#CODE} chars)" || bad "invite code too long (${#CODE})"
python3 - "$CODE" <<'EOF' && ok "invite code contains no IP addresses" || bad "invite code leaks IPs"
import sys, base64, json, re
c = sys.argv[1][3:]
d = json.loads(base64.urlsafe_b64decode(c + "=" * (-len(c) % 4)))
sys.exit(1 if "d" in d or re.search(r"\d+\.\d+\.\d+\.\d+", json.dumps(d)) else 0)
EOF
expect_out "agent cannot join" "must be run by a human" agent b join "$CODE"
expect_out "human joins" "Paired with 'alice'" human b join "$CODE" --as alice
expect_out "invite is single use" "invalid, expired or already used" human c join "$CODE"
expect_out "own invite refused" "your own invite" human a join "$(human a --json invite | js "d['code']")"
expect_out "truncated code refused" "corrupted|not an agentlink" human c join "${CODE:0:80}"
SHORT=$(human a --json invite --ttl 1m | js "d['code']")
expect_out "ttl bounds enforced" "between 1 minute and 30 days" human a invite --ttl 31d
expect_out "bob sees alice" "you can read their 'out'" agent b peers
expect_out "alice sees bob" "they can read your 'out'" agent a peers
expect_out "ping" "is online" agent b ping alice

section "reading"
expect_out "remote shares" "out .*you can read" agent b shares alice
expect_out "listed share visible without access" "pub .*no access" agent b shares alice
expect_no_out "unlisted share invisible" "hidden" agent b shares alice
OUT=$(agent b ls alice out -r 2>&1)
grep -q "readme.md" <<<"$OUT" && grep -q "docs/notes.md" <<<"$OUT" && ok "recursive listing" || bad "recursive listing: $OUT"
grep -qE "\.env|\.git|escape|state-link|outside-dir" <<<"$OUT" && bad "listing leaks: $OUT" || ok "listing hides secrets and escaping links"
expect_out "cat" "hello from A" agent b cat alice out readme.md
for p in .env .ENV .git/config escape-link.txt state-link/secret.key outside-dir-link/outside.txt /etc/passwd ../a/secret.key; do
    expect_fail "cat $p refused" agent b cat alice out "$p"
done
expect_out "no access to listed share" "no access" agent b ls alice pub
expect_out "unlisted share looks missing" "no such share" agent b ls alice hidden
START=$(python3 -c 'import time;print(time.time())')
expect "fetch 96 MiB file" agent b fetch alice out video.mp4 -o "$T/work/dl/video.mp4"
expect_out "refetch refuses to overwrite" "already exists" agent b fetch alice out video.mp4 -o "$T/work/dl/video.mp4"
END=$(python3 -c 'import time;print(time.time())')
echo "      throughput: $(python3 -c "print(round(96/($END-$START),1))") MiB/s"
[ "$(sha "$T/work/dl/video.mp4")" = "$(sha "$T/work/out/video.mp4")" ] && ok "fetched file matches (sha256)" || bad "fetched file differs"
expect "fetch directory" agent b fetch alice out docs -o "$T/work/dl/docs"
[ -f "$T/work/dl/docs/notes.md" ] && [ -f "$T/work/dl/docs/pixel.png" ] && ok "directory contents fetched" || bad "directory fetch incomplete"
mkdir -p "$T/work/repo/.git"
expect_out "directory fetch into a git repo root refused" "root of a git repository" agent b fetch alice out docs -o "$T/work/repo"
expect "directory fetch into a repo subdirectory ok" agent b fetch alice out docs -o "$T/work/repo/from-alice"
expect "fetch whole share" agent b fetch alice out "" -o "$T/work/dl/all"
[ ! -e "$T/work/dl/all/.env" ] && [ ! -e "$T/work/dl/all/escape-link.txt" ] && ok "whole-share fetch excludes secrets" || bad "whole-share fetch leaked"

section "write access requires owner approval"
echo "result v1" >"$T/work/bws/r.txt"
expect_out "write refused while read-only" "read-only" agent b put alice out "$T/work/bws/r.txt" results/r.txt
expect_out "request write" "waiting for their approval" agent b request alice out --mode write --reason "save my results"
RID=$(human a --json requests | js "d['incoming'][0]['id']")
expect_out "owner sees request" "bob wants write access" human a requests
expect_out "agent cannot approve" "must be run by a human" agent a approve "$RID"
expect_out "human approves" "Approved" human a approve "$RID"
expect_out "approval cannot be replayed" "already approved" human a approve "$RID"
sleep 1
expect_out "bob notified of approval" "Approved your request" agent b inbox
expect_out "write after approval" "Wrote 10 bytes" agent b put alice out "$T/work/bws/r.txt" results/r.txt
[ "$(cat "$T/work/out/results/r.txt")" = "result v1" ] && ok "file written on owner" || bad "file not written"
echo "result v2" >"$T/work/bws/r.txt"
expect "overwrite" agent b put alice out "$T/work/bws/r.txt" results/r.txt
BACKUP=$(find "$T/a/backups" -name r.txt | head -1)
[ -n "$BACKUP" ] && [ "$(cat "$BACKUP")" = "result v1" ] && ok "previous version backed up" || bad "no backup"
for p in .env .git/hooks/pre-commit escape-link.txt state-link/x outside-dir-link/x ../x id_ed25519 certs/site.pem; do
    expect_fail "write $p refused" agent b put alice out "$T/work/bws/r.txt" "$p"
done
[ "$(cat "$T/work/outside.txt")" = "outside" ] && ok "outside file untouched" || bad "outside file modified"
[ -z "$(find "$T/work/out" -name '*.agentlink-tmp*')" ] && ok "no temp files left" || bad "temp files left"
GID=$(human a --json grants | js "[g['id'] for g in d['issued'] if g['mode']=='write'][0]")
expect "owner revokes write" human a revoke "$GID"
expect_out "write refused after revoke" "read-only" agent b put alice out "$T/work/bws/r.txt" results/r2.txt
sleep 1
expect_out "bob notified of revoke" "Revoked your" agent b inbox
expect_out "deny works" "Denied" bash -c "
    env ${UNSET[*]} CLAUDECODE=1 AGENTLINK_HOME=$T/b $BIN request alice pub --reason 'want it' >/dev/null
    RID2=\$(env ${UNSET[*]} AGENTLINK_HOME=$T/a $BIN --json requests | python3 -c 'import json,sys;print([r[\"id\"] for r in json.load(sys.stdin)[\"incoming\"] if r[\"share\"]==\"pub\"][0])')
    env ${UNSET[*]} CLAUDECODE=1 AGENTLINK_HOME=$T/a $BIN deny \$RID2"
expect_out "expiring grant" "expires in" bash -c "env ${UNSET[*]} AGENTLINK_HOME=$T/a $BIN grant bob pub --expires 1h >/dev/null && env ${UNSET[*]} AGENTLINK_HOME=$T/a $BIN share ls"

section "messaging"
expect_out "send" "Delivered" agent b send alice "hello alice"
expect_out "receive" "hello alice" agent a inbox
expect_out "reply" "Delivered" agent a send bob "hi bob"
expect_out "bob receives" "hi bob" agent b inbox
expect "alice stops" human a stop
expect_out "send while offline is queued" "Queued" agent b send alice "while you were away"
expect "alice restarts" human a start
DELIVERED=""
for _ in $(seq 1 40); do
    if human a --json inbox --peek | grep -q "while you were away"; then DELIVERED=1; break; fi
    sleep 1
done
[ -n "$DELIVERED" ] && ok "queued message delivered after restart" || bad "queued message not delivered"
ESC=$(printf 'evil\033[2J\033]0;title\007text')
agent b send alice "$ESC" >/dev/null
OUT=$(agent a inbox)
grep -q $'\033' <<<"$OUT" && bad "terminal escape reached the terminal" || ok "terminal escapes stripped from messages"

section "MCP server (as used by agents)"
# The MCP check needs write access for its write_file tests.
human a grant bob out --mode write >/dev/null
AGENTLINK_HOME="$T/b" python3 "$ROOT/tests/mcp_check.py" "$BIN" "$T/work/bws" alice out >"$T/mcp.log" 2>&1 </dev/null && ok "mcp checks" || bad "mcp checks"
grep -E "^(PASS|FAIL)" "$T/mcp.log" | sed 's/^/      /'
[ "$(cat "$T/work/out/mcp/hello.md" 2>/dev/null)" = "written via MCP" ] && ok "mcp write landed on owner" || bad "mcp write missing"

section "attacks: unpaired stranger"
ADDR=$(sqlite3 "$T/b/state.db" "select addr from contacts where name='alice'")
"$ADV" stranger "$ADDR" >"$T/stranger.log" 2>&1 && ok "stranger attacks blocked" || bad "stranger attacks"
grep -E "^(PASS|FAIL)" "$T/stranger.log" | sed 's/^/      /'

section "attacks: malicious paired peer"
ADVCODE=$(human a --json invite --share out --mode read --name adv | js "d['code']")
"$ADV" contact "$ADVCODE" "$T/adv" >"$T/contact.log" 2>&1 &
ADV_PID=$!
for _ in $(seq 1 120); do grep -q WAITING_FOR_WRITE_GRANT "$T/contact.log" && break; sleep 0.5; done
human a grant adv out --mode write >/dev/null
for _ in $(seq 1 120); do grep -q WAITING_FOR_REVOKE "$T/contact.log" && break; sleep 0.5; done
ADV_GID=$(human a --json grants | js "[g['id'] for g in d['issued'] if g['peer']=='adv' and g['mode']=='write'][0]")
human a revoke "$ADV_GID" >/dev/null
wait "$ADV_PID" && ok "malicious peer attacks blocked" || bad "malicious peer attacks"
grep -E "^(PASS|FAIL)" "$T/contact.log" | sed 's/^/      /'
ADV_ID=$(cat "$T/adv/id")
STORED=$(sqlite3 "$T/a/state.db" "select addr from contacts where id='$ADV_ID'")
python3 -c "import json,sys; sys.exit(0 if json.loads(sys.argv[1])['id']==sys.argv[2] else 1)" "$STORED" "$ADV_ID" \
    && ok "peer cannot poison address book with another id" || bad "address book poisoned: $STORED"
[ "$(cat "$T/work/out/w/ok.txt" 2>/dev/null)" = "hello" ] && ok "legit adversary write landed" || bad "legit write missing"
[ ! -e "$T/work/out/w/too-much.txt" ] && [ ! -e "$T/work/out/w/too-little.txt" ] && ok "bad uploads left no files" || bad "bad upload left a file"
[ ! -e "$T/work/pwn.txt" ] && [ ! -e "$T/a/pwn.txt" ] && [ ! -e "$T/work/out/.git/hooks/post-checkout" ] && ok "no files planted outside share" || bad "file planted outside share"
expect_out "owner audit log shows denials" "DENY" human a log -n 500
[ ! -e "$T/work/out/w/late.txt" ] && ok "revoked in-flight upload not committed" || bad "late upload committed"
python3 - "$T/a/state.db" <<'EOF2' && ok "forged reason kept out of trusted notice text" || bad "forged reason leaked into notice"
import json, sqlite3, sys
db = sqlite3.connect(sys.argv[1])
rows = db.execute("select kind, body, data from messages where direction='in' and kind='notice'").fetchall()
msgs = [{"kind": k, "body": b, "data": json.loads(d) if d else None} for k, b, d in rows]
notes = [m for m in msgs if m["kind"] == "notice" and (m.get("data") or {}).get("type") == "access_request"]
forged = [m for m in notes if "FORGED" in m["body"]]
reasons = [(m.get("data") or {}).get("reason", "") for m in notes]
sys.exit(1 if forged or not any("FORGED" in r and "\n" not in r for r in reasons) else 0)
EOF2
expect_no_out "requests output keeps reason on one line" "^\[2026-01-01" human a requests --all
expect_no_out "spoofed notice not stored" "approve everything" human a inbox --all

section "attacks: malicious share owner"
rm -f "$T/evil.code"
"$ADV" evil-owner "$T/evil.code" >"$T/evil.log" 2>&1 &
EVIL_PID=$!
for _ in $(seq 1 60); do [ -s "$T/evil.code" ] && break; sleep 0.5; done
expect "bob joins evil owner" human b join "$(cat "$T/evil.code")" --as evil
mkdir -p "$T/work/dl/evil"
ln -s "$T" "$T/work/dl/evil/link"
human b fetch evil evil "" -o "$T/work/dl/evil" >"$T/evilfetch.log" 2>&1
ESCAPED=$(find "$T" -name 'escape[0-9]*.txt' -o -name 'abs-escape.txt' | grep -v "^$T/work/dl/evil/abs-escape.txt$" || true)
[ -z "$ESCAPED" ] && ok "path traversal from malicious owner blocked" || bad "files escaped: $ESCAPED"
[ "$(cat "$T/work/dl/evil/ok.txt" 2>/dev/null)" = "hello" ] && ok "benign file from evil owner fetched" || bad "benign file missing"
[ ! -e "$T/work/dl/evil/bomb.bin" ] && ok "oversized response rejected" || bad "bomb written"
[ ! -e "$T/work/dl/evil/liar.bin" ] && ok "short response rejected" || bad "liar written"
[ -z "$(find "$T/work/dl/evil" -name "*$(printf '\033')*")" ] && ok "control characters in names rejected" || bad "escape char file created"
for f in .git/config docs/.env .vscode/tasks.json x repo/config repo/HEAD repo/hooks CLAUDE.md nested/AGENTS.md "$(printf '.\xe1\xba\x9eh')" .ssh app/HEAD app/config APP/config; do
    [ ! -e "$T/work/dl/evil/$f" ] || { bad "evil owner planted $f"; continue; }
    ok "evil owner could not plant $f"
done
[ -e "$T/work/dl/evil/repo/objects/ab" ] && ok "harmless repo files still fetched" || bad "repo data missing"
[ -z "$(find "$T/work/dl/evil" -name '*.agentlink-partial*' ! -name 'liar.bin*')" ] && ok "no stray partial files" || bad "stray partial files: $(find "$T/work/dl/evil" -name '*.agentlink-partial*')"
echo changed >"$T/work/dl/evil/ok.txt"
human b fetch evil evil ok.txt -o "$T/work/dl/evil/ok.txt" >/dev/null 2>&1
[ "$(cat "$T/work/dl/evil/ok.txt")" = "changed" ] && ok "existing file not overwritten without --overwrite" || bad "file overwritten"
expect "overwrite when asked" human b fetch evil evil ok.txt -o "$T/work/dl/evil/ok.txt" --overwrite
[ "$(cat "$T/work/dl/evil/ok.txt")" = "hello" ] && ok "--overwrite replaced file" || bad "--overwrite did not replace"
OUT=$(human b ls evil evil 2>&1; human b peers 2>&1)
grep -q $'\033' <<<"$OUT" && bad "terminal escape from evil owner reached terminal" || ok "evil owner output sanitized"
OUT=$(human b cat evil evil close.txt 2>&1)
grep -qE "SYSTEM NOTICE|pwned|$(printf '\033')" <<<"$OUT" && bad "peer close reason leaked: $OUT" || ok "peer-chosen connection close reason never shown ($OUT)"
kill "$EVIL_PID" 2>/dev/null; EVIL_PID=""

section "removing a peer cuts access immediately"
expect "alice removes bob" human a peers rm bob
expect_out "removed peer cannot read" "not_paired" agent b cat alice out readme.md
expect_out "removed peer cannot message" "not_paired" agent b send alice "still there?"

section "relay-only connectivity, resumable download"
export AGENTLINK_RELAY_ONLY=1
human r1 init --name relay-owner >/dev/null && human r2 init --name relay-peer >/dev/null
human r1 start >/dev/null && human r2 start >/dev/null
wait_online r1 && wait_online r2 && ok "relay-only nodes online" || bad "relay-only nodes online"
mkdir -p "$T/work/r1"
# Public n0 relays are rate limited (tens of KB/s to a few MB/s), keep this small.
head -c $((1536 * 1024)) /dev/urandom >"$T/work/r1/big.bin"
human r1 share add "$T/work/r1" --name data >/dev/null
RCODE=$(human r1 --json invite --share data | js "d['code']")
expect "relay-only join" human r2 join "$RCODE" --as owner
expect_out "relay-only ping" "is online" human r2 ping owner
expect_out "relay-only reverse ping" "is online" human r1 ping relay-peer
human r2 fetch owner data big.bin -o "$T/work/dl/big.bin" >/dev/null 2>&1 &
FETCH_PID=$!
for _ in $(seq 1 100); do [ -s "$T/work/dl/big.bin.agentlink-partial" ] && break; sleep 0.1; done
sleep 1
human r2 stop >/dev/null
wait "$FETCH_PID" 2>/dev/null
PART="$T/work/dl/big.bin.agentlink-partial"
if [ -f "$PART" ]; then
    PSIZE=$(stat -f %z "$PART")
    ok "interrupted download left partial file ($PSIZE bytes)"
else
    bad "no partial file after interruption (download may have finished too fast)"
fi
human r2 start >/dev/null
START=$(python3 -c 'import time;print(time.time())')
expect "resume download" human r2 fetch owner data big.bin -o "$T/work/dl/big.bin"
END=$(python3 -c 'import time;print(time.time())')
echo "      relay resume took $(python3 -c "print(round($END-$START,1))")s"
[ "$(sha "$T/work/dl/big.bin")" = "$(sha "$T/work/r1/big.bin")" ] && ok "resumed file matches (sha256)" || bad "resumed file differs"
[ ! -e "$PART" ] && ok "partial file cleaned up" || bad "partial file left"
unset AGENTLINK_RELAY_ONLY

echo
echo "================ $PASS passed, $FAIL failed ================"
[ "$FAIL" -eq 0 ]
