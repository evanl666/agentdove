#!/usr/bin/env bash
# End-to-end test of the npm and PyPI packages, built exactly like the release
# workflow builds them (packaging/npm/build.mjs, packaging/pypi/make_wheels.py)
# but from locally built binaries:
#   * a local npm registry (verdaccio, in docker) serves the npm packages
#   * a local HTTP server serves the wheels (pip/uv --find-links)
# On this Mac: npm -g, npx (temporary copy -> stable copy for agents), uv tool,
# uvx, pip in a venv, pipx. In Linux containers: npm (alpine), npx (debian),
# pip (debian, alpine); each pairs with a node on this Mac and reads its share.
#
#   cargo build --release --bins && tests/packages_test.sh      (needs docker, node, uv)
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
T=${AGENTLINK_TEST_DIR:-/tmp/agentlink-packages-test}
WPORT=${WPORT:-8778}
NET=agentlink-pkg-net
REG=agentlink-pkg-registry
PASS=0; FAIL=0; SERVER_PID=""
ok() { echo "PASS  $1"; PASS=$((PASS + 1)); }
bad() { echo "FAIL  $1"; FAIL=$((FAIL + 1)); }
check() { local n=$1 pat=$2 out=$3; if grep -qE -- "$pat" <<<"$out"; then ok "$n"; else bad "$n: $out"; fi; }
sha() { python3 -c "import hashlib,sys;print(hashlib.sha256(open(sys.argv[1],'rb').read()).hexdigest())" "$1"; }
UNSET=(); for v in COPILOT_CLI COPILOT_AGENT_SESSION_ID CLAUDECODE CLAUDE_CODE_ENTRYPOINT CODEX_THREAD_ID CODEX_SESSION_ID CODEX_TOOL_CALL_ID CODEX_SANDBOX CODEX_SANDBOX_NETWORK_DISABLED CODEX_MANAGED_BY_NPM CURSOR_AGENT GEMINI_CLI VIRTUAL_ENV; do UNSET+=(-u "$v"); done
BIN="$ROOT/target/release/agentlink"
VERSION=$("$BIN" --version | awk '{print $2}')
OWNER() { env "${UNSET[@]}" AGENTLINK_HOME="$T/owner" AGENTLINK_NO_DIALOG=1 AGENTLINK_NO_NOTIFY=1 AGENTLINK_NO_AUTOSTART=1 AGENTLINK_NO_AUTOSETUP=1 "$BIN" "$@"; }
cleanup() {
    [ -n "$SERVER_PID" ] && kill "$SERVER_PID" 2>/dev/null
    [ -S "$T/owner/agentlink.sock" ] && OWNER stop >/dev/null 2>&1
    for h in "$T"/mac-*/home; do
        [ -S "$h/.agentlink/agentlink.sock" ] && env HOME="$h" "$BIN" stop >/dev/null 2>&1
    done
    docker rm -f "$REG" >/dev/null 2>&1
    docker network rm "$NET" >/dev/null 2>&1
    true
}
trap cleanup EXIT
cleanup
rm -rf "$T" && mkdir -p "$T/assets"

# ---- release assets (native ones built here; others are placeholders that
# ---- this hardware never installs, so the package set is complete)
package() { # <binary> <target>
    mkdir -p "$T/p-$2" && cp "$1" "$T/p-$2/agentlink" && chmod 755 "$T/p-$2/agentlink"
    tar -C "$T/p-$2" -czf "$T/assets/agentlink-$2.tar.gz" agentlink
    (cd "$T/assets" && echo "$(sha "agentlink-$2.tar.gz")  agentlink-$2.tar.gz" >"agentlink-$2.tar.gz.sha256")
}
case "$(uname -m)" in arm64) MAC_TARGET=aarch64-apple-darwin ;; *) MAC_TARGET=x86_64-apple-darwin ;; esac
case "$(docker info --format '{{.Architecture}}' 2>/dev/null)" in aarch64 | arm64) LINUX_TARGET=aarch64-unknown-linux-musl ;; *) LINUX_TARGET=x86_64-unknown-linux-musl ;; esac
package "$BIN" "$MAC_TARGET"
echo "building static Linux binary..."
docker run --rm -v "$ROOT":/src:ro -v agentlink-musl-target:/target -v agentlink-cargo:/usr/local/cargo/registry \
    -w /src -e CARGO_TARGET_DIR=/target rust:alpine sh -c 'apk add --no-cache musl-dev >/dev/null 2>&1 && cargo build --release --bins -q' || { echo "linux build failed"; exit 2; }
docker run --rm -v agentlink-musl-target:/t:ro alpine cat /t/release/agentlink >"$T/agentlink-linux"
package "$T/agentlink-linux" "$LINUX_TARGET"
for t in aarch64-apple-darwin x86_64-apple-darwin aarch64-unknown-linux-musl x86_64-unknown-linux-musl; do
    [ -f "$T/assets/agentlink-$t.tar.gz" ] || package "$BIN" "$t"
done

# ---- packages, built by the same scripts the release workflow runs
node "$ROOT/packaging/npm/build.mjs" "$VERSION" "$T/assets" "$T/npm" >/dev/null && ok "npm packages built" || bad "npm build"
python3 "$ROOT/packaging/pypi/make_wheels.py" "$VERSION" "$T/assets" "$T/wheels" >/dev/null && ok "wheels built" || bad "wheel build"
OUT=$(uvx --quiet twine check "$T"/wheels/*.whl 2>&1)
[ "$(grep -c PASSED <<<"$OUT")" = 4 ] && ok "twine check: 4 wheels valid" || bad "twine: $OUT"
OUT=$(python3 - "$T/wheels" <<'EOF'
import sys, zipfile, glob
for w in glob.glob(sys.argv[1] + "/*.whl"):
    z = zipfile.ZipFile(w)
    modes = {i.filename.rsplit("/", 1)[-1]: (i.external_attr >> 16) & 0o777 for i in z.infolist() if "/scripts/" in i.filename}
    assert modes == {"agentlink": 0o755, "agent-link": 0o755}, (w, modes)
print("ok")
EOF
)
check "wheel scripts are executable" "^ok$" "$OUT"

# ---- local npm registry with the packages published
docker network create "$NET" >/dev/null
docker create --name "$REG" --network "$NET" -p 4873:4873 verdaccio/verdaccio:6 >/dev/null
cat >"$T/verdaccio.yaml" <<'EOF'
storage: /verdaccio/storage/data
auth: { htpasswd: { file: /verdaccio/storage/htpasswd, max_users: 100 } }
uplinks: {}
packages: { '**': { access: $all, publish: $authenticated } }
max_body_size: 200mb
log: { type: stdout, format: pretty, level: warn }
EOF
docker cp "$T/verdaccio.yaml" "$REG":/verdaccio/conf/config.yaml && docker start "$REG" >/dev/null
for _ in $(seq 1 40); do curl -sf http://localhost:4873/-/ping >/dev/null && break; sleep 1; done
TOKEN=$(curl -s -XPUT -H 'content-type: application/json' http://localhost:4873/-/user/org.couchdb.user:tester \
    -d '{"name":"tester","password":"tester-pass-123"}' | python3 -c 'import json,sys;print(json.load(sys.stdin)["token"])')
printf 'registry=http://localhost:4873/\n//localhost:4873/:_authToken=%s\n' "$TOKEN" >"$T/npmrc-publish"
PUB=(env NPM_CONFIG_USERCONFIG="$T/npmrc-publish" npm_config_update_notifier=false)
OUT=$("${PUB[@]}" "$ROOT/packaging/npm/publish.sh" "$VERSION" "$T/npm" 2>&1)
check "5 npm packages published (launcher last)" "published: agentlink-darwin-arm64-$VERSION.tgz .* agentlink-$VERSION.tgz$" "$OUT"
OUT=$("${PUB[@]}" "$ROOT/packaging/npm/publish.sh" "$VERSION" "$T/npm" 2>&1)
check "re-running the publish is a no-op" "published: nothing new" "$OUT"
# Someone registers a platform package version first: nothing may be published.
node "$ROOT/packaging/npm/build.mjs" 9.9.9 "$T/assets" "$T/npm-squat" >/dev/null
cp -R "$T/npm-squat/agentlink-linux-x64" "$T/squatter"
sed -i.bak 's/"description": "/"description": "not ours: /' "$T/squatter/package.json"
(cd "$T/squatter" && "${PUB[@]}" npm publish >/dev/null 2>&1)
OUT=$("${PUB[@]}" "$ROOT/packaging/npm/publish.sh" 9.9.9 "$T/npm-squat" 2>&1)
RC=$?
check "publish refuses when a version on the registry is not our build" "not this build" "$OUT"
[ "$RC" != 0 ] && [ -z "$(npm view agentlink@9.9.9 version --registry http://localhost:4873/ 2>/dev/null)" ] \
    && [ -z "$(npm view agentlink-darwin-arm64@9.9.9 version --registry http://localhost:4873/ 2>/dev/null)" ] \
    && ok "nothing (no launcher) published after the refusal" || bad "something was published after the refusal (rc=$RC)"
NPMENV=(npm_config_registry=http://localhost:4873/ npm_config_userconfig=/dev/null npm_config_update_notifier=false)

# ---- wheels over HTTP (for containers)
python3 -m http.server "$WPORT" --bind 0.0.0.0 --directory "$T/wheels" >/dev/null 2>&1 &
SERVER_PID=$!
disown "$SERVER_PID"

# ---- a node on this Mac to pair with
mkdir -p "$T/shared" && echo "hello from the mac" >"$T/shared/notes.md"
OWNER share "$T/shared" --uses 10 >/dev/null 2>&1
CODE=$(OWNER --json invite --share shared --uses 10 | python3 -c 'import json,sys;print(json.load(sys.stdin)["code"])')
OWNER_NAME=$(OWNER --json status | python3 -c 'import json,sys;print(json.load(sys.stdin)["name"])')
[ -n "$CODE" ] && ok "owner node ready" || bad "owner node"

# ---- macOS
mac() { # <name> -> sets H, E
    H="$T/mac-$1/home"; mkdir -p "$H" "$T/mac-$1/fakebin"
    E=(env "${UNSET[@]}" HOME="$H" AGENTLINK_NO_AUTOSTART=1 AGENTLINK_NO_DIALOG=1 AGENTLINK_NO_NOTIFY=1 "${NPMENV[@]}"
        npm_config_cache="$T/mac-$1/npmcache" UV_CACHE_DIR="$T/mac-$1/uvcache" UV_TOOL_DIR="$T/mac-$1/uvtools"
        UV_TOOL_BIN_DIR="$T/mac-$1/uvbin" UV_NO_CONFIG=1 PIPX_HOME="$T/mac-$1/pipx" PIPX_BIN_DIR="$T/mac-$1/pipxbin"
        PATH="$T/mac-$1/fakebin:$T/mac-$1/g/bin:$T/mac-$1/uvbin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin")
}
fake_claude() { # records `claude mcp add/get` so registration can be checked
    cat >"$T/mac-$1/fakebin/claude" <<EOF
#!/bin/sh
case "\$*" in
  "mcp get agentlink") cat "$T/mac-$1/claude.reg" 2>/dev/null || exit 1 ;;
  "mcp add"*) echo "\$*" >"$T/mac-$1/claude.reg" ;;
esac
exit 0
EOF
    chmod +x "$T/mac-$1/fakebin/claude"
}

mac npm
OUT=$("${E[@]}" npm install -g agentlink --prefix "$T/mac-npm/g" 2>&1)
check "mac: npm install -g agentlink" "added 2 packages" "$OUT"
check "mac: npm installs only this platform's binary" "^agentlink-darwin-$(uname -m | sed 's/x86_64/x64/')$" "$(ls "$T/mac-npm/g/lib/node_modules/agentlink/node_modules")"
check "mac: npm agentlink runs" "^agentlink $VERSION$" "$("${E[@]}" agentlink --version 2>&1)"
check "mac: npm update points to npm" "npm install -g agentlink@latest" "$("${E[@]}" agentlink update 2>&1)"
check "mac: doctor accepts npm's launcher on PATH" "agentlink. is on your PATH" "$("${E[@]}" agentlink doctor 2>&1)"
check "mac: npm uninstall hint" "npm uninstall -g agentlink" "$("${E[@]}" agentlink uninstall 2>&1)"
"${E[@]}" agentlink stop >/dev/null 2>&1

mac npx; fake_claude npx
check "mac: npx agentlink runs" "^agentlink $VERSION$" "$("${E[@]}" npx -y agentlink --version 2>&1)"
OUT=$("${E[@]}" npx -y agentlink setup claude 2>&1)
check "mac: npx registers the agent with a stable copy" "$H/.local/bin/agentlink mcp" "$(cat "$T/mac-npx/claude.reg" 2>/dev/null) $OUT"
check "mac: stable copy installed and runs" "^agentlink $VERSION$" "$("${E[@]}" "$H/.local/bin/agentlink" --version 2>&1)"
check "mac: npx update explains npx" "npx -y agentlink@latest" "$("${E[@]}" npx -y agentlink update 2>&1)"
OUT=$("${E[@]}" npx -y agentlink join "$CODE" --no-setup 2>&1)
check "mac: npx agentlink join (cold start)" "Paired with" "$OUT"
check "mac: npx reads the owner's share" "hello from the mac" "$("${E[@]}" npx -y agentlink cat "$OWNER_NAME" shared notes.md 2>&1)"
"${E[@]}" npx -y agentlink stop >/dev/null 2>&1

mac uv
OUT=$("${E[@]}" uv tool install agent-link --no-index --find-links "$T/wheels" 2>&1)
check "mac: uv tool install agent-link" "Installed 2 executables: agent-link, agentlink" "$OUT"
check "mac: uv agentlink runs" "^agentlink $VERSION$" "$("${E[@]}" agentlink --version 2>&1)"
check "mac: uv agent-link alias runs" "^agentlink $VERSION$" "$("${E[@]}" agent-link --version 2>&1)"
check "mac: uv update hint" "uv tool upgrade agent-link" "$("${E[@]}" agentlink update 2>&1)"
check "mac: uv doctor PATH check" "agentlink. is on your PATH" "$("${E[@]}" agentlink doctor 2>&1)"
check "mac: uv uninstall hint" "uv tool uninstall agent-link" "$("${E[@]}" agentlink uninstall 2>&1)"
"${E[@]}" agentlink stop >/dev/null 2>&1

mac uvx; fake_claude uvx
check "mac: uvx agent-link runs" "^agentlink $VERSION$" "$("${E[@]}" uvx --no-index --find-links "$T/wheels" agent-link --version 2>&1)"
"${E[@]}" uvx --no-index --find-links "$T/wheels" agent-link setup claude >/dev/null 2>&1
check "mac: uvx registers the agent with a stable copy" "$H/.local/bin/agentlink mcp" "$(cat "$T/mac-uvx/claude.reg" 2>/dev/null)"
check "mac: uvx update explains uvx" "uvx agent-link@latest" "$("${E[@]}" uvx --no-index --find-links "$T/wheels" agent-link update 2>&1)"
"${E[@]}" "$H/.local/bin/agentlink" stop >/dev/null 2>&1

mac pip
python3 -m venv "$T/mac-pip/venv" && "$T/mac-pip/venv/bin/pip" install -q --no-index --find-links "$T/wheels" agent-link >/dev/null 2>&1
check "mac: pip install agent-link (venv)" "^agentlink $VERSION$" "$("${E[@]}" "$T/mac-pip/venv/bin/agentlink" --version 2>&1)"
check "mac: pip update hint" "pip install -U agent-link" "$("${E[@]}" "$T/mac-pip/venv/bin/agentlink" update 2>&1)"

mac pipx
OUT=$("${E[@]}" uvx pipx install --pip-args="--no-index --find-links $T/wheels" agent-link 2>&1)
check "mac: pipx install agent-link" "agentlink" "$OUT"
check "mac: pipx agentlink runs" "^agentlink $VERSION$" "$("${E[@]}" "$T/mac-pipx/pipxbin/agentlink" --version 2>&1)"
check "mac: pipx update hint" "pipx upgrade agent-link" "$("${E[@]}" "$T/mac-pipx/pipxbin/agentlink" update 2>&1)"
for b in "$T/mac-pip/venv/bin/agentlink" "$T/mac-pipx/pipxbin/agentlink"; do
    env HOME="$T/mac-pip/home" "$b" stop >/dev/null 2>&1; env HOME="$T/mac-pipx/home" "$b" stop >/dev/null 2>&1
done

# ---- Linux containers: install, pair with the Mac node, read its share
linux() { # <name> <image> <script>
    local out
    out=$(docker run --rm --network "$NET" --add-host host.docker.internal:host-gateway \
        -e AGENTLINK_NO_NOTIFY=1 -e CODE="$CODE" -e OWNER="$OWNER_NAME" \
        -e npm_config_registry=http://$REG:4873/ -e npm_config_update_notifier=false \
        -e WHEELS="http://host.docker.internal:$WPORT/" "$2" sh -c "$3" 2>&1)
    check "linux $1: installs" "^agentlink $VERSION$" "$out"
    check "linux $1: pairs with the Mac" "Paired with" "$out"
    check "linux $1: reads the Mac's share" "hello from the mac" "$out"
    [ -n "${4:-}" ] && check "linux $1: $4" "$5" "$out"
}
linux "npm (alpine)" node:22-alpine \
    'npm install -g agentlink >/dev/null 2>&1; agentlink --version; agentlink join "$CODE"; agentlink cat "$OWNER" shared notes.md; agentlink update'\
    "update hint" "npm install -g agentlink@latest"
linux "npx (debian)" node:22-bookworm-slim \
    'npx -y agentlink --version; npx -y agentlink join "$CODE"; npx -y agentlink cat "$OWNER" shared notes.md; ls -l $HOME/.local/bin/agentlink'\
    "stable copy for the login item" "/root/.local/bin/agentlink"
linux "pip (debian)" python:3.12-slim \
    'pip install -q --root-user-action=ignore --no-index --trusted-host host.docker.internal --find-links "$WHEELS" agent-link >/dev/null 2>&1; agentlink --version; agent-link join "$CODE"; agentlink cat "$OWNER" shared notes.md'
linux "pip (alpine, musl)" python:3.12-alpine \
    'pip install -q --root-user-action=ignore --no-index --trusted-host host.docker.internal --find-links "$WHEELS" agent-link >/dev/null 2>&1; agentlink --version; agentlink join "$CODE"; agentlink cat "$OWNER" shared notes.md'

echo
echo "================ $PASS passed, $FAIL failed ================"
[ "$FAIL" = 0 ]
