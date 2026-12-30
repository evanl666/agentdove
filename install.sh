#!/bin/sh
# agentdove installer — no Rust, no sudo, one command.
#
#   curl -fsSL https://github.com/evanl666/agentdove/releases/latest/download/install.sh | sh
#   curl -fsSL …/install.sh | sh -s -- join <code>      # install, then pair in one step
#
# Environment:
#   AGENTDOVE_INSTALL_DIR     where to put the binary (default: ~/.local/bin)
#   AGENTDOVE_VERSION         release tag to install (default: latest)
#   AGENTDOVE_DOWNLOAD_BASE   override the download URL (mirrors, testing)
#   AGENTDOVE_NO_MODIFY_PATH  do not add the install dir to your shell profile
#   AGENTDOVE_NO_AUTOSETUP    do not connect agentdove to the coding agents found
set -eu

REPO="evanl666/agentdove"

say() { printf '%s\n' "$*"; }
# Like the agentdove binary: unset, empty, 0, false and no mean "off".
is_set() { case "$1" in "" | 0 | false | no | off) return 1 ;; *) return 0 ;; esac; }
err() { printf 'agentdove install: %s\n' "$*" >&2; exit 1; }

fetch() {
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL --retry 3 --connect-timeout 15 -o "$2" "$1" || err "download failed: $1"
    elif command -v wget >/dev/null 2>&1; then
        wget -q -T 30 -O "$2" "$1" || err "download failed: $1"
    else
        err "need curl or wget to download agentdove"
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
        *) err "unsupported OS: $os (agentdove supports macOS and Linux)" ;;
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
    if is_set "${AGENTDOVE_NO_MODIFY_PATH:-}"; then
        say "Add agentdove to your PATH:  $line"
        return 0
    fi
    case "${SHELL:-}" in
        # .zshenv is read by every zsh (also scripts, `zsh -lc`, ssh commands);
        # older installs used .zshrc.
        */zsh) rc="$HOME/.zshenv" ;;
        */bash)
            if [ "$(uname -s)" != Darwin ]; then
                rc="$HOME/.bashrc"
            elif [ -f "$HOME/.bash_profile" ]; then
                rc="$HOME/.bash_profile"
            elif [ -f "$HOME/.bash_login" ]; then
                rc="$HOME/.bash_login"
            elif [ -f "$HOME/.profile" ]; then
                # Creating .bash_profile would stop bash from reading .profile.
                rc="$HOME/.profile"
            else
                rc="$HOME/.bash_profile"
            fi
            ;;
        */fish)
            rc="$HOME/.config/fish/config.fish"
            line="fish_add_path \"$dir\""
            ;;
        *) rc="$HOME/.profile" ;;
    esac
    if [ -f "$rc" ] && grep -F "$dir" "$rc" >/dev/null 2>&1; then
        return 0
    fi
    # A read-only profile (e.g. managed by Nix home-manager) must not stop
    # the install: say what to add instead.
    if ! { mkdir -p "$(dirname "$rc")" && printf '\n# added by the agentdove installer\n%s\n' "$line" >>"$rc"; } 2>/dev/null; then
        say "! Could not write $rc; add this line to your shell profile:  $line"
        return 0
    fi
    say "✓ Added $dir to your PATH in $rc (open a new terminal to use \`agentdove\`)"
}

main() {
    target=$(detect_target)
    if [ -n "${AGENTDOVE_DOWNLOAD_BASE:-}" ]; then
        base=$AGENTDOVE_DOWNLOAD_BASE
    elif [ -n "${AGENTDOVE_VERSION:-}" ]; then
        base="https://github.com/$REPO/releases/download/$AGENTDOVE_VERSION"
    else
        base="https://github.com/$REPO/releases/latest/download"
    fi
    dir=${AGENTDOVE_INSTALL_DIR:-$HOME/.local/bin}

    tmp=$(mktemp -d 2>/dev/null || mktemp -d -t agentdove)
    trap 'rm -rf "$tmp"' EXIT INT TERM

    say "Downloading agentdove ($target)..."
    fetch "$base/agentdove-$target.tar.gz" "$tmp/agentdove.tar.gz"
    fetch "$base/agentdove-$target.tar.gz.sha256" "$tmp/agentdove.sha256"
    expected=$(cut -d' ' -f1 <"$tmp/agentdove.sha256")
    actual=$(sha256_of "$tmp/agentdove.tar.gz")
    [ -n "$expected" ] && [ "$expected" = "$actual" ] || err "checksum mismatch; refusing to install"
    tar -xzf "$tmp/agentdove.tar.gz" -C "$tmp"
    [ -f "$tmp/agentdove" ] || err "archive does not contain agentdove"

    mkdir -p "$dir"
    # Copy then rename: atomic, and safe while an older agentdove is running.
    cp "$tmp/agentdove" "$dir/.agentdove.new"
    chmod 755 "$dir/.agentdove.new"
    mv -f "$dir/.agentdove.new" "$dir/agentdove"
    if [ "$(uname -s)" = Darwin ]; then
        xattr -d com.apple.quarantine "$dir/agentdove" 2>/dev/null || true
    fi
    version=$("$dir/agentdove" --version 2>/dev/null) || err "the installed binary does not run on this machine"
    say "✓ Installed $version to $dir/agentdove"
    add_to_path "$dir"

    setup_done=""
    if ! is_set "${AGENTDOVE_NO_AUTOSETUP:-}"; then
        "$dir/agentdove" setup || true
        setup_done=1
    fi

    if [ $# -gt 0 ]; then
        say ""
        if [ "$1" = join ] && [ -n "$setup_done" ]; then
            # Agents were just connected (or found missing) above.
            "$dir/agentdove" "$@" --no-setup
        else
            "$dir/agentdove" "$@"
        fi
    else
        say ""
        say "Next:"
        say "  agentdove share <folder>   share a folder; prints a code for the other machine"
        say "  agentdove join <code>      use a code someone sent you"
        say "  agentdove doctor           check that everything works"
    fi
}

main "$@"
