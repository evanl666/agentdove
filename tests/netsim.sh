#!/usr/bin/env bash
# Two machines on different networks, simulated: two Linux containers on
# separate, isolated Docker networks (they cannot reach each other directly;
# both sit behind NAT), each with its own agentdove. Exercises everything a
# user does across machines, then degrades the network: latency and packet
# loss, UDP blocked (relay over TCP only), the network dropping mid-transfer,
# the owner's machine asleep, and a reboot. The containers share one NAT, so
# they cannot hole-punch: all traffic uses public relays, which are rate
# limited (tens of KB/s to a few MB/s); file sizes are kept small.
#
#   tests/netsim.sh            (needs docker; builds a static Linux binary)
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
T=${AGENTDOVE_TEST_DIR:-/tmp/agentdove-netsim}
IMG=agentdove-netsim
CA=agentdove-netsim-a
CB=agentdove-netsim-b
CP=agentdove-netsim-proxy
PASS=0; FAIL=0
ok() { echo "PASS  $1"; PASS=$((PASS + 1)); }
bad() { echo "FAIL  $1"; FAIL=$((FAIL + 1)); }
expect_out() { local n=$1 pat=$2; shift 2; local out; out=$("$@" 2>&1); if grep -qE -- "$pat" <<<"$out"; then ok "$n"; else bad "$n: $out"; fi; }
js() { python3 -c "import json,sys; d=json.load(sys.stdin); print(eval(sys.argv[1]))" "$1"; }
# A = alice (owner of the shared folder), B = bob; both are "humans" at their terminal.
A() { docker exec "$CA" agentdove "$@"; }
B() { docker exec "$CB" agentdove "$@"; }
Bagent() { docker exec -e CLAUDECODE=1 "$CB" agentdove "$@"; }
inA() { docker exec "$CA" sh -c "$1"; }
inB() { docker exec "$CB" sh -c "$1"; }
cleanup() {
    docker rm -f "$CA" "$CB" "$CP" >/dev/null 2>&1
    docker network rm agentdove-neta agentdove-netb >/dev/null 2>&1
    true
}
trap cleanup EXIT
cleanup
rm -rf "$T" && mkdir -p "$T"

echo "building static Linux binary and test image..."
docker run --rm -v "$ROOT":/src:ro -v agentdove-musl-target:/target -v agentdove-cargo:/usr/local/cargo/registry \
    -w /src -e CARGO_TARGET_DIR=/target rust:alpine sh -c 'apk add --no-cache musl-dev >/dev/null 2>&1 && cargo build --release --bins -q' \
    || { echo "linux build failed"; exit 2; }
docker build -q -t "$IMG" - >/dev/null <<'EOF' || { echo "image build failed"; exit 2; }
FROM debian:bookworm-slim
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends iproute2 iptables python3 ca-certificates procps >/dev/null && rm -rf /var/lib/apt/lists/*
EOF
docker network create --subnet 10.71.1.0/24 agentdove-neta >/dev/null
docker network create --subnet 10.71.2.0/24 agentdove-netb >/dev/null
for c in "$CA:agentdove-neta" "$CB:agentdove-netb"; do
    docker run -d --name "${c%%:*}" --network "${c#*:}" --cap-add NET_ADMIN -v agentdove-musl-target:/t:ro \
        -e AGENTDOVE_NO_NOTIFY=1 -e AGENTDOVE_NO_DIALOG=1 -e AGENTDOVE_NO_AUTOSETUP=1 -e AGENTDOVE_NO_AUTOSTART=1 \
        "$IMG" sh -c 'cp /t/release/agentdove /usr/local/bin/ && mkdir -p /work && sleep infinity' >/dev/null
done
sleep 2
wait_online() { for _ in $(seq 1 60); do grep -q True <<<"$($1 --json status 2>/dev/null | js "d['online']")" && return 0; sleep 0.5; done; return 1; }

echo; echo "== two machines on separate networks"
IPB=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$CB")
inA "python3 -c \"import socket;s=socket.socket();s.settimeout(3);s.connect(('$IPB',22))\"" >/dev/null 2>&1 \
    && bad "networks are not isolated" || ok "the machines cannot reach each other directly"
A init --name alice >/dev/null && B init --name bob >/dev/null
A start >/dev/null && B start >/dev/null
wait_online A && wait_online B && ok "both online via a relay" || bad "not online"
inA 'mkdir -p /data/docs && echo "Launch date: March 3" > /data/notes.md && echo "# Design" > /data/docs/design.md && echo SECRET=1 > /data/.env && head -c 8388608 /dev/urandom > /data/blob.bin'
CODE=$(A --json share /data --name project | js "d['invite']['code']")
[ -n "$CODE" ] && ok "alice shares a folder and gets a code to send" || bad "no invite code"
expect_out "bob pastes the code" "Paired with 'alice'" B join "$CODE" --peer-name alice --no-setup --no-autostart
expect_out "bob -> alice ping" "is online" B ping alice
expect_out "alice -> bob ping" "is online" A ping bob
expect_out "doctor is happy on bob's machine" "connected to relay" B doctor

echo; echo "== reading across the internet"
expect_out "bob lists alice's shares" "project .*you can read" B shares alice
OUT=$(B ls alice project -r 2>&1)
grep -q docs/design.md <<<"$OUT" && ! grep -q .env <<<"$OUT" && ok "listing works and secrets stay hidden" || bad "listing: $OUT"
expect_out "cat" "Launch date: March 3" B cat alice project notes.md
expect_out "search" "notes.md:1: Launch date" B search alice project "launch date"
S=$(date +%s)
B fetch alice project blob.bin -o /work/blob.bin >/dev/null 2>&1
E=$(date +%s)
[ "$(inB 'sha256sum /work/blob.bin' | cut -d' ' -f1)" = "$(inA 'sha256sum /data/blob.bin' | cut -d' ' -f1)" ] \
    && ok "8 MiB file intact ($(( 8192 / (E - S + 1) )) KiB/s over the relay)" || bad "8 MiB transfer corrupted"
expect_out "folder sync" "Downloaded" B fetch alice project docs -o /work/docs --sync
inB 'sleep 1; echo "my local notes" >> /work/docs/design.md'
inA 'sleep 1; echo "alice changed it" >> /data/docs/design.md'
B fetch alice project docs -o /work/docs --sync >/dev/null 2>&1
inB 'grep -q "my local notes" /work/docs/design.md' && ok "sync keeps bob's local edit" || bad "sync overwrote a local edit"

echo; echo "== write access needs the owner"
expect_out "bob cannot write yet" "read-only|forbidden|no write" B put alice project /etc/hostname from-bob.txt
expect_out "bob asks for write access" "sent to alice" B request alice project --write --reason "add my results"
RID=$(A --json requests | js "d['incoming'][0]['id']")
expect_out "an agent on alice's machine cannot approve" "must be run by a human" docker exec -e CLAUDECODE=1 "$CA" agentdove approve "$RID"
expect_out "alice approves" "Approved" A approve "$RID"
sleep 1
inB 'echo "results from bob" > /work/results.md'
expect_out "bob writes into alice's folder" "Wrote" B put alice project /work/results.md results.md
inA 'grep -q "results from bob" /data/results.md' && ok "file landed on alice's machine" || bad "write missing"
GID=$(A --json grants | js "[g['id'] for g in d['issued'] if g['mode']=='write'][0]")
A revoke "$GID" >/dev/null
expect_out "revoked: bob can no longer write" "read-only|forbidden|no write" B put alice project /work/results.md results2.md

echo; echo "== messages and handoffs"
expect_out "bob -> alice message" "Delivered" B send alice "starting on the parser"
expect_out "alice reads it" "starting on the parser" A inbox
inA 'printf "# Handoff\nThe parser lives in src/parse.rs\n" > /handoff.md'
expect_out "alice sends a handoff file" "Sent handoff.md" A send-file bob /handoff.md --note "context for you"
FID=$(B --json inbox --peek | js "[m['id'] for m in d if m['kind']=='file'][-1]")
expect_out "bob saves it" "Saved" B save "$FID" -o /work
inB 'grep -q "src/parse.rs" /work/handoff.md' && ok "handoff content intact" || bad "handoff content"
B inbox >/dev/null
(sleep 3; A send bob "answer: use the new API" >/dev/null 2>&1) &
expect_out "bob waits for alice's answer" "answer: use the new API" B inbox --wait 60 --from alice
wait
expect_out "history shows both directions" "starting on the parser" B history alice

echo; echo "== an agent on bob's machine (MCP over stdio)"
cat >"$T/mcp.py" <<'EOF'
import json, subprocess, sys
p = subprocess.Popen(["agentdove", "mcp"], cwd="/work", stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
n = 0
def call(tool, **args):
    global n
    n += 1
    p.stdin.write((json.dumps({"jsonrpc": "2.0", "id": n, "method": "tools/call" if tool else "initialize",
        "params": {"name": tool, "arguments": args} if tool else {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}}) + "\n").encode())
    p.stdin.flush()
    while True:
        m = json.loads(p.stdout.readline())
        if m.get("id") == n:
            r = m.get("result", {})
            return "\n".join(c.get("text", "") for c in r.get("content", []) if c.get("type") == "text"), r.get("isError", False)
call(None)
for tool, args, want in [
    ("status", {}, "your_working_directory"),
    ("list_shares", {"peer": "alice"}, "project"),
    ("list_files", {"peer": "alice", "share": "project", "path": "docs"}, "design.md"),
    ("read_file", {"peer": "alice", "share": "project", "path": "notes.md"}, "March 3"),
    ("search_files", {"peer": "alice", "share": "project", "query": "Launch"}, "notes.md"),
    ("fetch_file", {"peer": "alice", "share": "project", "path": "docs", "sync": True}, "files"),
    ("send_message", {"to": "alice", "text": "agent here"}, "delivered"),
    ("send_file", {"to": "alice", "path": "results.md"}, "delivered"),
    ("history", {"peer": "alice"}, "agent here"),
]:
    text, err = call(tool, **args)
    print(("PASS" if want in text and not err else "FAIL") + f"  mcp {tool}" + ("" if want in text and not err else f": {text[:300]}"))
p.kill()
EOF
docker cp "$T/mcp.py" "$CB:/mcp.py" >/dev/null
OUT=$(docker exec "$CB" python3 /mcp.py 2>&1)
echo "$OUT" | sed 's/^/      /'
if [ -n "$OUT" ] && ! grep -q FAIL <<<"$OUT"; then ok "agent tools work across the internet"; else bad "mcp tools"; fi

echo; echo "== bad network: 150 ms latency, 3% packet loss"
inB 'tc qdisc add dev eth0 root netem delay 150ms 30ms loss 3%'
inA 'head -c 4194304 /dev/urandom > /data/slow.bin'
B fetch alice project slow.bin -o /work/slow.bin >/dev/null 2>&1
[ "$(inB 'sha256sum /work/slow.bin' | cut -d' ' -f1)" = "$(inA 'sha256sum /data/slow.bin' | cut -d' ' -f1)" ] \
    && ok "4 MiB intact over a lossy link" || bad "lossy transfer failed"
expect_out "messages over a lossy link" "Delivered" B send alice "still here"
inB 'tc qdisc del dev eth0 root'

echo; echo "== firewall blocks UDP (relay over HTTPS only)"
inB 'iptables -A OUTPUT -p udp ! --dport 53 -j DROP && iptables -A INPUT -p udp ! --sport 53 -j DROP'
B stop >/dev/null; B start >/dev/null
wait_online B && ok "online through the relay without UDP" || bad "not online without UDP"
expect_out "ping without UDP" "is online" B ping alice
inA 'head -c 2097152 /dev/urandom > /data/tcp.bin'
B fetch alice project tcp.bin -o /work/tcp.bin >/dev/null 2>&1
[ "$(inB 'sha256sum /work/tcp.bin' | cut -d' ' -f1)" = "$(inA 'sha256sum /data/tcp.bin' | cut -d' ' -f1)" ] \
    && ok "transfer without UDP intact" || bad "transfer without UDP"
inB 'iptables -F'
B stop >/dev/null; B start >/dev/null; wait_online B

echo; echo "== only an HTTP proxy is allowed out (corporate network)"
docker run -d --name "$CP" --network agentdove-netb alpine sh -c \
    'apk add -q tinyproxy >/dev/null && sed -i "s/^Allow /#Allow /; s/^#\?Port .*/Port 8888/" /etc/tinyproxy/tinyproxy.conf && tinyproxy -d' >/dev/null
IPP=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$CP")
for _ in $(seq 1 60); do inB "python3 -c \"import socket;socket.create_connection(('$IPP',8888),2)\"" 2>/dev/null && break; sleep 1; done
B stop >/dev/null
inB "iptables -A OUTPUT -o lo -j ACCEPT && iptables -A OUTPUT -d $IPP -j ACCEPT && iptables -A OUTPUT -j DROP"
inB "python3 -c \"import socket;socket.create_connection(('1.1.1.1',443),3)\"" >/dev/null 2>&1 && bad "traffic gets past the firewall" || ok "only the proxy is reachable"
docker exec -e HTTPS_PROXY="http://$IPP:8888" "$CB" agentdove start >/dev/null
wait_online B && ok "online through the proxy (HTTPS_PROXY)" || bad "not online through the proxy"
expect_out "doctor shows the proxy" "through proxy" B doctor
expect_out "reading works through the proxy" "Launch date" B cat alice project notes.md
# Started without the variable (as at login): the proxy in config.json is used.
B stop >/dev/null
inB "sed -i 's|^{|{\"proxy\": \"http://$IPP:8888\",|' /root/.agentdove/config.json"
B start >/dev/null
wait_online B && expect_out "the proxy in config.json is used" "Launch date" B cat alice project notes.md || bad "config.json proxy not used"
B stop >/dev/null
inB "iptables -F && sed -i 's|\"proxy\": \"http://$IPP:8888\",||' /root/.agentdove/config.json"
docker rm -f "$CP" >/dev/null
B start >/dev/null; wait_online B

echo; echo "== the network drops in the middle of a download"
inA 'head -c 8388608 /dev/urandom > /data/movie.bin'
docker exec -d "$CB" sh -c 'agentdove fetch alice project movie.bin -o /work/movie.bin > /tmp/f1.log 2>&1'
for _ in $(seq 1 150); do inB 'test -s /work/movie.bin.agentdove-partial' && break; sleep 0.2; done
docker network disconnect agentdove-netb "$CB"
sleep 8
docker network connect agentdove-netb "$CB"
# The interrupted download either recovers by itself or fails; then a retry resumes.
# "[f]etch" so pgrep does not match the sh -c running it.
for _ in $(seq 1 600); do inB 'pgrep -f "[f]etch alice" >/dev/null' || break; sleep 1; done
FIRST=$(inB 'cat /tmp/f1.log')
P=$(inB 'stat -c %s /work/movie.bin.agentdove-partial 2>/dev/null || echo 0')
if ! inB 'test -f /work/movie.bin'; then
    wait_online B
    RETRY=$(B fetch alice project movie.bin -o /work/movie.bin 2>&1)
fi
[ "$(inB 'sha256sum /work/movie.bin' | cut -d' ' -f1)" = "$(inA 'sha256sum /data/movie.bin' | cut -d' ' -f1)" ] \
    && ok "download completed after the network came back (${RETRY:+resumed from $P bytes}${RETRY:-the transfer recovered by itself})" \
    || bad "resume after network drop: first: $FIRST / retry: ${RETRY:-}"

echo; echo "== alice's machine is asleep"
A stop >/dev/null
expect_out "message to a sleeping machine is queued" "Queued|queued" B send alice "first, while you slept"
inB 'echo "report" > /work/report.md'
expect_out "file to a sleeping machine is queued" "Queued" B send-file alice /work/report.md
B send alice "second, after the file" >/dev/null
A start >/dev/null; wait_online A
GOT=""
for _ in $(seq 1 60); do
    GOT=$(A --json inbox --peek --from bob | js "' | '.join(m.get('file') or m['body'] for m in d)")
    grep -q "second, after the file" <<<"$GOT" && break
    sleep 1
done
grep -q "first, while you slept | report.md | second, after the file" <<<"$GOT" && ok "queued messages and files arrive in order after wake-up" || bad "after wake-up: $GOT"

echo; echo "== bob's machine reboots"
docker restart "$CB" >/dev/null
docker exec "$CB" sh -c 'test -x /usr/local/bin/agentdove || cp /t/release/agentdove /usr/local/bin/'
B start >/dev/null; wait_online B
expect_out "pairing survives a reboot" "alice" B peers
expect_out "works right after reboot" "Launch date" B cat alice project notes.md

echo; echo "== alice removes bob"
A peers rm bob >/dev/null
expect_out "removed peer loses access" "not_paired" B cat alice project notes.md

echo
echo "================ $PASS passed, $FAIL failed ================"
[ "$FAIL" -eq 0 ]
