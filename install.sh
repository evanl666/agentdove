#!/bin/sh
# agentlink installer — no Rust, no sudo, one command.
#
#   curl -fsSL https://github.com/evanl666/agentlink/releases/latest/download/install.sh | sh
#   curl -fsSL …/install.sh | sh -s -- join <code>      # install, then pair in one step
#
# Environment:
#   AGENTLINK_INSTALL_DIR     where to put the binary (default: ~/.local/bin)
#   AGENTLINK_VERSION         release tag to install (default: latest)
#   AGENTLINK_DOWNLOAD_BASE   override the download URL (mirrors, testing)
#   AGENTLINK_NO_MODIFY_PATH  do not add the install dir to your shell profile
#   AGENTLINK_NO_AUTOSETUP    do not connect agentlink to the coding agents found
set -eu

REPO="evanl666/agentlink"

say() { printf '%s\n' "$*"; }
err() { printf 'agentlink install: %s\n' "$*" >&2; exit 1; }

fetch() {
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL --retry 3 --connect-timeout 15 -o "$2" "$1" || err "download failed: $1"
    elif command -v wget >/dev/null 2>&1; then
        wget -q -T 30 -O "$2" "$1" || err "download failed: $1"
    else
        err "need curl or wget to download agentlink"
    fi
}

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d' ' -f1
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | cut -d' ' -f1
    elif command -v openssl >/dev/null 2>&1; then
        openssl dgst -sha256 "$1" | sed 's/.*= //'
    else
        err "need sha256sum, shasum or openssl to verify the download"
    fi
}

detect_target() {
    os=$(uname -s)
    arch=$(uname -m)
    case "$os" in
        Darwin) os=apple-darwin ;;
        Linux) os=unknown-linux-musl ;;
        *) err "unsupported OS: $os (agentlink supports macOS and Linux)" ;;
    esac
    case "$arch" in
        arm64 | aarch64) arch=aarch64 ;;
        x86_64 | amd64) arch=x86_64 ;;
        *) err "unsupported CPU: $arch" ;;
    esac
    # An x86_64 shell under Rosetta on Apple Silicon: use the native build.
    if [ "$os" = apple-darwin ] && [ "$arch" = x86_64 ] &&
        [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = 1 ]; then
        arch=aarch64
    fi
    echo "$arch-$os"
}

add_to_path() {
    dir=$1
    case ":$PATH:" in *":$dir:"*) return 0 ;; esac
    line="export PATH=\"$dir:\$PATH\""
    if [ -n "${AGENTLINK_NO_MODIFY_PATH:-}" ]; then
        say "Add agentlink to your PATH:  $line"
        return 0
    fi
    case "${SHELL:-}" in
        */zsh) rc="$HOME/.zshrc" ;;
        */bash) if [ "$(uname -s)" = Darwin ]; then rc="$HOME/.bash_profile"; else rc="$HOME/.bashrc"; fi ;;
        */fish)
            rc="$HOME/.config/fish/config.fish"
            line="fish_add_path $dir"
            ;;
        *) rc="$HOME/.profile" ;;
    esac
    if [ -f "$rc" ] && grep -F "$dir" "$rc" >/dev/null 2>&1; then
        return 0
    fi
    mkdir -p "$(dirname "$rc")"
    printf '\n# added by the agentlink installer\n%s\n' "$line" >>"$rc"
    say "✓ Added $dir to your PATH in $rc (open a new terminal to use \`agentlink\`)"
}

main() {
    target=$(detect_target)
    if [ -n "${AGENTLINK_DOWNLOAD_BASE:-}" ]; then
        base=$AGENTLINK_DOWNLOAD_BASE
    elif [ -n "${AGENTLINK_VERSION:-}" ]; then
        base="https://github.com/$REPO/releases/download/$AGENTLINK_VERSION"
    else
        base="https://github.com/$REPO/releases/latest/download"
    fi
    dir=${AGENTLINK_INSTALL_DIR:-$HOME/.local/bin}

    tmp=$(mktemp -d 2>/dev/null || mktemp -d -t agentlink)
    trap 'rm -rf "$tmp"' EXIT INT TERM

    say "Downloading agentlink ($target)..."
    fetch "$base/agentlink-$target.tar.gz" "$tmp/agentlink.tar.gz"
    fetch "$base/agentlink-$target.tar.gz.sha256" "$tmp/agentlink.sha256"
    expected=$(cut -d' ' -f1 <"$tmp/agentlink.sha256")
    actual=$(sha256_of "$tmp/agentlink.tar.gz")
    [ -n "$expected" ] && [ "$expected" = "$actual" ] || err "checksum mismatch; refusing to install"
    tar -xzf "$tmp/agentlink.tar.gz" -C "$tmp"
    [ -f "$tmp/agentlink" ] || err "archive does not contain agentlink"

    mkdir -p "$dir"
    # Copy then rename: atomic, and safe while an older agentlink is running.
    cp "$tmp/agentlink" "$dir/.agentlink.new"
    chmod 755 "$dir/.agentlink.new"
    mv -f "$dir/.agentlink.new" "$dir/agentlink"
    if [ "$(uname -s)" = Darwin ]; then
        xattr -d com.apple.quarantine "$dir/agentlink" 2>/dev/null || true
    fi
    version=$("$dir/agentlink" --version 2>/dev/null) || err "the installed binary does not run on this machine"
    say "✓ Installed $version to $dir/agentlink"
    add_to_path "$dir"

    if [ -z "${AGENTLINK_NO_AUTOSETUP:-}" ]; then
        "$dir/agentlink" setup || true
    fi

    if [ $# -gt 0 ]; then
        say ""
        "$dir/agentlink" "$@"
    else
        say ""
        say "Next:"
        say "  agentlink share <folder>   share a folder; prints a code for the other machine"
        say "  agentlink join <code>      use a code someone sent you"
        say "  agentlink doctor           check that everything works"
    fi
}

main "$@"
