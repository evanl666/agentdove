#!/usr/bin/env bash
# Cross-machine test: a Linux node in a Docker container (behind Docker + VM NAT)
# talks to a node on this Mac over the real network. Also runs the stranger
# attack from inside the container against the Mac node.
#
#   tests/cross_vm.sh            (needs docker; builds the Linux binary itself)
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN="$ROOT/target/release/agentdove"
T=${AGENTDOVE_TEST_DIR:-/tmp/agentdove-xvm}
C=agentdove-xvm
export AGENTDOVE_NO_DIALOG=1 AGENTDOVE_NO_NOTIFY=1 AGENTDOVE_NO_AUTOSETUP=1 AGENTDOVE_NO_AUTOSTART=1 AGENTDOVE_HOME="$T/unused-default-home"
PASS=0; FAIL=0
ok() { echo "PASS  $1"; PASS=$((PASS + 1)); }
bad() { echo "FAIL  $1"; FAIL=$((FAIL + 1)); }
expect_out() { local n=$1 pat=$2; shift 2; local out; out=$("$@" 2>&1); if grep -qE -- "$pat" <<<"$out"; then ok "$n"; else bad "$n: $out"; fi; }
VARS=(COPILOT_CLI COPILOT_AGENT_SESSION_ID CLAUDECODE CLAUDE_CODE_ENTRYPOINT CODEX_THREAD_ID CODEX_SESSION_ID CODEX_TOOL_CALL_ID CODEX_SANDBOX CODEX_SANDBOX_NETWORK_DISABLED CODEX_MANAGED_BY_NPM CURSOR_AGENT GEMINI_CLI)
UNSET=(); for v in "${VARS[@]}"; do UNSET+=(-u "$v"); done
M() { env "${UNSET[@]}" AGENTDOVE_HOME="$T/mac" "$BIN" "$@"; }
L() { docker exec "$C" /target/release/agentdove "$@"; }
js() { python3 -c "import json,sys; d=json.load(sys.stdin); print(eval(sys.argv[1]))" "$1"; }
cleanup() { M stop >/dev/null 2>&1; docker rm -f "$C" >/dev/null 2>&1; true; }
trap cleanup EXIT

echo "building Linux binary in docker..."
docker run --rm -v "$ROOT":/src:ro -v agentdove-target:/target -v agentdove-cargo:/usr/local/cargo/registry \
    -w /src -e CARGO_TARGET_DIR=/target rust:latest cargo build --release --bins --examples -q || { echo "linux build failed"; exit 2; }
cleanup
rm -rf "$T" && mkdir -p "$T/out" && echo "hello from mac" >"$T/out/mac.md"
docker run -d --name "$C" -v agentdove-target:/target:ro -e AGENTDOVE_HOME=/state -e AGENTDOVE_NO_NOTIFY=1 -e AGENTDOVE_NO_AUTOSETUP=1 -e AGENTDOVE_NO_AUTOSTART=1 rust:latest sleep infinity >/dev/null
docker exec "$C" sh -c 'mkdir -p /work/data && echo "hello from linux" > /work/data/linux.md && head -c 33554432 /dev/urandom > /work/data/blob.bin'
L init --name linux-box >/dev/null && L start >/dev/null
M init --name mac-box >/dev/null && M start >/dev/null
for _ in $(seq 1 40); do
    grep -q True <<<"$(L --json status | js "d['online']")" && grep -q True <<<"$(M --json status | js "d['online']")" && break
    sleep 0.5
done

L share /work/data --name data --listed --no-invite >/dev/null
CODE=$(L --json invite --share data | js "d['code']")
expect_out "mac joins linux (through NAT)" "Paired with 'linux'" M join "$CODE" --peer-name linux
expect_out "mac -> linux ping" "is online" M ping linux
expect_out "linux -> mac ping" "is online" L ping mac-box
expect_out "mac reads linux file" "hello from linux" M cat linux data linux.md
S=$(python3 -c 'import time;print(time.time())')
M fetch linux data blob.bin -o "$T/blob.bin" >/dev/null
E=$(python3 -c 'import time;print(time.time())')
[ "$(python3 -c "import hashlib,sys;print(hashlib.sha256(open(sys.argv[1],'rb').read()).hexdigest())" "$T/blob.bin")" = "$(docker exec "$C" sha256sum /work/data/blob.bin | cut -d' ' -f1)" ] \
    && ok "32 MiB transfer intact ($(python3 -c "print(round(32/($E-$S),1))") MiB/s)" || bad "transfer corrupted"
expect_out "write refused before approval" "read-only" M put linux data "$T/out/mac.md" up/mac.md
M request linux data --write --reason "upload" >/dev/null
RID=$(L --json requests | js "d['incoming'][0]['id']")
expect_out "linux owner approves" "Approved" L approve "$RID"
sleep 1
expect_out "mac notified" "Approved your request" M inbox
expect_out "mac writes to linux" "Wrote" M put linux data "$T/out/mac.md" up/mac.md
[ "$(docker exec "$C" cat /work/data/up/mac.md)" = "hello from mac" ] && ok "file landed on linux" || bad "file missing on linux"
expect_out "message mac -> linux" "Delivered" M send linux "hi linux"
expect_out "linux receives" "hi linux" L inbox
M share "$T/out" --name out --no-invite >/dev/null
M grant linux out >/dev/null
sleep 1
expect_out "linux reads mac share" "hello from mac" L cat mac-box out mac.md
docker exec "$C" sh -c 'printf "# Linux handoff\nbuild cache lives in /var/cache/x\n" > /work/handoff.md'
expect_out "linux sends a handoff file to mac" "Sent handoff.md" L send-file mac-box /work/handoff.md --note "context"
FID=$(M --json inbox --peek | js "[m['id'] for m in d if m['kind']=='file'][-1]")
expect_out "mac saves it" "Saved" M save "$FID" -o "$T"
grep -q "build cache" "$T/handoff.md" && ok "handoff content intact across machines" || bad "handoff content"
expect_out "mac searches linux share" "linux.md:1: hello from linux" M search linux data "hello from"
(sleep 2; L send mac-box "answer from linux" >/dev/null) &
expect_out "mac waits for linux's reply" "answer from linux" M inbox --wait 30 --from linux
MACID=$(M --json status | js "d['id']")
RELAY=$(M --json status | js "d['relay']")
docker exec "$C" /target/release/examples/adversary stranger "{\"id\":\"$MACID\",\"addrs\":[{\"Relay\":\"$RELAY\"}]}" >"$T/stranger.log" 2>&1 \
    && ok "stranger attacks from another network blocked" || bad "stranger attacks: $(grep FAIL "$T/stranger.log")"
expect_out "removing peer cuts access" "not_paired" bash -c "env ${UNSET[*]} AGENTDOVE_HOME=$T/mac $BIN peers rm linux >/dev/null; docker exec $C /target/release/agentdove cat mac-box out mac.md"

echo
echo "================ $PASS passed, $FAIL failed ================"
[ "$FAIL" -eq 0 ]
