#!/usr/bin/env bash
# Publishes the packages built by build.mjs: platform packages first, the
# `agentdove` launcher last. Phase 1 packs everything and compares it with the
# registry: a version that already exists is only accepted if it is
# byte-for-byte this build (a re-run); anything else, e.g. a name someone else
# registered, aborts before anything is published. Phase 2 publishes exactly
# the tarballs that were compared.
#
#   usage: publish.sh <version> <npm-out-dir> [extra npm publish args...]
set -euo pipefail
version=$1 out=$2
shift 2
PACKAGES="agentdove-darwin-arm64 agentdove-darwin-x64 agentdove-linux-arm64 agentdove-linux-x64 agentdove"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

todo=""
for p in $PACKAGES; do
    [ -f "$out/$p/package.json" ] || { echo "error: $out/$p is missing" >&2; exit 1; }
    info=$(cd "$out/$p" && npm pack --json --pack-destination "$work")
    file=$(node -p 'JSON.parse(process.argv[1])[0].filename' "$info")
    ours=$(node -p 'JSON.parse(process.argv[1])[0].integrity' "$info")
    theirs=$(npm view "$p@$version" dist.integrity 2>/dev/null || true)
    if [ -z "$theirs" ]; then
        todo="$todo $file"
    elif [ "$theirs" = "$ours" ]; then
        echo "$p@$version is already published (identical)"
    else
        echo "error: $p@$version already exists on the registry but is not this build; refusing to publish anything" >&2
        exit 1
    fi
done

launcher=""
for file in $todo; do
    case "$file" in
        agentdove-[0-9]*) launcher=$file; continue ;;
    esac
    npm publish "$work/$file" --access public "$@"
done
# npm can take a while (once ~15 minutes) to serve a new version. The launcher
# goes out only when every platform package can be installed: otherwise an
# install in between gets no binary, and npx keeps that broken copy.
for p in $PACKAGES; do
    [ "$p" = agentdove ] && continue
    for i in $(seq 1 90); do
        [ -n "$(npm view "$p@$version" version --prefer-online 2>/dev/null)" ] && break
        [ "$i" = 90 ] && { echo "error: $p@$version is still not available after 45 minutes; not publishing the launcher" >&2; exit 1; }
        echo "waiting for $p@$version to be available..."
        sleep 30
    done
done
[ -n "$launcher" ] && npm publish "$work/$launcher" --access public "$@"
echo "published:${todo:- nothing new}"
