#!/usr/bin/env bash
# One-time npm bootstrap, run by a maintainer on their own machine.
#
# npm trusted publishing can only be configured for packages that already
# exist, so the very first release is published from here (with your npm login
# and 2FA). Afterwards trusted publishing is set up for every package, and the
# release workflow publishes new versions without any token.
#
#   npm login
#   packaging/npm/publish-local.sh v0.3.0
#
# 2FA: npm opens a browser page to confirm. Tick "skip two-factor
# authentication for the next 5 minutes" there so the remaining packages
# don't ask again.
set -euo pipefail
tag=${1:?usage: publish-local.sh <release tag, e.g. v0.3.0>}
[[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "invalid tag: $tag" >&2; exit 1; }
version=${tag#v}
here=$(cd "$(dirname "$0")" && pwd)
repo=evanl666/agentdove
packages="agentdove-darwin-arm64 agentdove-darwin-x64 agentdove-linux-arm64 agentdove-linux-x64 agentdove"

user=$(npm whoami 2>/dev/null) || { echo "Log in to npm first: npm login" >&2; exit 1; }
echo "Publishing agentdove $version to npm as $user."

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
base="https://github.com/$repo/releases/download/$tag"
for t in aarch64-apple-darwin x86_64-apple-darwin aarch64-unknown-linux-musl x86_64-unknown-linux-musl; do
    curl -fsSL -o "$work/agentdove-$t.tar.gz" "$base/agentdove-$t.tar.gz"
    curl -fsSL -o "$work/agentdove-$t.tar.gz.sha256" "$base/agentdove-$t.tar.gz.sha256"
done
node "$here/build.mjs" "$version" "$work" "$work/npm" # verifies the checksums
# Set up trusted publishing even if a package could not be published now,
# so the release workflow can publish from here on.
status=0
"$here/publish.sh" "$version" "$work/npm" || status=$?

echo
echo "Setting up trusted publishing for $repo (.github/workflows/release.yml)..."
for p in $packages; do
    if npx -y npm@11.21.3 trust github "$p" --file release.yml --repo "$repo" --allow-publish --yes; then
        echo "✓ $p"
    else
        echo "! $p: could not set up trusted publishing (already configured? check: npx -y npm@11.21.3 trust list $p)" >&2
    fi
done
echo
if [ "$status" -ne 0 ]; then
    echo "Some packages were not published (see above). Re-run this script after fixing that; finished ones are skipped." >&2
    exit "$status"
fi
echo "Done. Future releases are published to npm by the release workflow."
