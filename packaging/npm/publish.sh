#!/usr/bin/env bash
# Publishes the packages built by build.mjs: platform packages first, the
# `agentlink` launcher last. Phase 1 packs everything and compares it with the
# registry: a version that already exists is only accepted if it is
# byte-for-byte this build (a re-run); anything else, e.g. a name someone else
# registered, aborts before anything is published. Phase 2 publishes exactly
# the tarballs that were compared.
#
#   usage: publish.sh <version> <npm-out-dir> [extra npm publish args...]
set -euo pipefail
version=$1 out=$2
shift 2
PACKAGES="agentlink-darwin-arm64 agentlink-darwin-x64 agentlink-linux-arm64 agentlink-linux-x64 agentlink"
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

for file in $todo; do
    npm publish "$work/$file" --access public "$@"
done
echo "published:${todo:- nothing new}"
