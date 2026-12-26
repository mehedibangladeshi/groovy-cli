#!/bin/sh
# Installs the latest release binary into a user directory. No sudo for the binary.
REPO="mehedibangladeshi/groovy-cli"
NAME="groovy-cli"

# Overrides:
#   INSTALL_BASE_URL  directory holding the archives and SHA256SUMS
#                     (https://, file://, or http:// on localhost only)
#   INSTALL_BIN_DIR   where to put the binary (default: ~/.local/bin)

main() {
    set -eu

    base=${INSTALL_BASE_URL:-"https://github.com/$REPO/releases/latest/download"}
    base=${base%/}
    # "http://localhost:80@host/" names another host, so no "@" in an http authority.
    case $base in
        http://*)
            authority=${base#http://}
            case ${authority%%/*} in
                *@*) die "refusing download URL (https required): $base" ;;
            esac
            ;;
    esac
    case $base in
        https://*) protocols='=https' ;;
        file://*) protocols='=file' ;;
        http://localhost:*|http://localhost/*|http://127.0.0.1:*|http://127.0.0.1/*) protocols='=http' ;;
        *) die "refusing download URL (https required): $base" ;;
    esac

    if [ -n "${INSTALL_BIN_DIR:-}" ]; then
        bin_dir=$INSTALL_BIN_DIR
    else
        [ -n "${HOME:-}" ] || die "HOME is not set; set INSTALL_BIN_DIR"
        bin_dir=$HOME/.local/bin
    fi

    for tool in curl tar awk uname mktemp; do
        have "$tool" || die "required tool not found: $tool"
    done

    detect_target
    asset="$NAME-$target.tar.gz"

    tmp=$(mktemp -d "${TMPDIR:-/tmp}/$NAME-install.XXXXXX") || die "cannot create a temporary directory"
    staged=''
    trap cleanup EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM HUP

    say "Downloading $asset from $base"
    fetch "$base/$asset" "$tmp/$asset"
    fetch "$base/SHA256SUMS" "$tmp/SHA256SUMS"
    verify

    mkdir "$tmp/unpacked"
    tar -xzf "$tmp/$asset" -C "$tmp/unpacked" "$NAME" || die "archive does not contain $NAME"
    [ -f "$tmp/unpacked/$NAME" ] && [ ! -L "$tmp/unpacked/$NAME" ] || die "$NAME in the archive is not a regular file"

    (umask 022; mkdir -p "$bin_dir") || die "cannot create $bin_dir"
    [ ! -d "$bin_dir/$NAME" ] || die "$bin_dir/$NAME is a directory"
    # Stage next to the destination so the final rename is atomic.
    staged=$(mktemp "$bin_dir/.$NAME.XXXXXX") || die "cannot write to $bin_dir"
    cp "$tmp/unpacked/$NAME" "$staged"
    chmod 755 "$staged"
    mv -f "$staged" "$bin_dir/$NAME"
    staged=''
    say "Installed $bin_dir/$NAME"

    if [ -n "${INSTALL_BIN_DIR:-}" ]; then
        marker="$bin_dir/.$NAME-standalone"
        [ ! -d "$marker" ] || die "cannot write standalone marker: $marker"
        staged=$(mktemp "$bin_dir/.$NAME.XXXXXX") || die "cannot stage standalone marker"
        printf '%s\n' 'groovy-cli standalone v1' > "$staged"
        mv -f "$staged" "$marker"
        staged=''
    fi

    legacy="$bin_dir/groovy-play"
    if [ ! -L "${bin_dir%/}" ] && [ -f "$legacy" ] && [ ! -L "$legacy" ]; then
        if rm -f "$legacy" 2>/dev/null; then
            say "Removed old binary $legacy"
        else
            say "Could not remove old binary $legacy; the new binary is installed." >&2
        fi
    fi

    case ":${PATH:-}:" in
        *":${bin_dir%/}:"*) ;;
        *)
            say ""
            say "$bin_dir is not on your PATH. Add it in your shell profile:"
            say "  export PATH=\"$bin_dir:\$PATH\""
            ;;
    esac

    private_ready=no
    if [ "$os" = Darwin ]; then
        if "$bin_dir/$NAME" setup; then
            private_ready=yes
        else
            say "Playback tool setup failed. Rerun '$bin_dir/$NAME setup'; $NAME itself is installed." >&2
        fi
        # Older Macs still need system mpv. All downloads are handled by setup.
        version=$(SYSTEM_VERSION_COMPAT=0 /usr/bin/sw_vers -productVersion 2>/dev/null || true)
        major=${version%%.*}
        if [ "${major:-0}" -ge 15 ] 2>/dev/null; then
            return 0
        fi
    fi
    check_dependencies
}

say() { printf '%s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }

cleanup() {
    [ -z "$staged" ] || rm -f "$staged"
    rm -rf "$tmp"
}

detect_target() {
    os=$(uname -s)
    arch=$(uname -m)
    case $arch in
        arm64|aarch64) arch=aarch64 ;;
        x86_64|amd64) arch=x86_64 ;;
        *) die "unsupported CPU: $arch" ;;
    esac
    case $os in
        Darwin)
            # A shell running under Rosetta reports x86_64 on Apple silicon.
            if [ "$arch" = x86_64 ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || true)" = 1 ]; then
                arch=aarch64
            fi
            target=$arch-apple-darwin
            ;;
        Linux)
            case $(ldd --version 2>&1 || true) in
                *musl*) die "no prebuilt binary for musl systems; build with cargo instead" ;;
            esac
            target=$arch-unknown-linux-gnu
            ;;
        *) die "unsupported system: $os (on Windows use install.ps1)" ;;
    esac
}

fetch() {
    curl --proto "$protocols" --proto-redir "$protocols" --tlsv1.2 -fsSL -o "$2" "$1" ||
        die "download failed: $1"
}

verify() {
    expected=$(awk -v f="$asset" '$2 == f || $2 == "*" f { print $1 }' "$tmp/SHA256SUMS")
    [ -n "$expected" ] || die "SHA256SUMS has no entry for $asset; nothing installed"
    if have sha256sum; then
        actual=$(sha256sum "$tmp/$asset")
    elif have shasum; then
        actual=$(shasum -a 256 "$tmp/$asset")
    else
        die "need sha256sum or shasum to verify the download"
    fi
    actual=${actual%% *}
    [ "$expected" = "$actual" ] || die "checksum mismatch for $asset; nothing installed"
    say "Checksum OK"
}

# Sets `manager` and `install_command` for the missing packages given as arguments.
pick_manager() {
    manager=''
    install_command=''
    if [ "$os" = Darwin ]; then
        if have brew; then
            manager=brew
            install_command="brew install $*"
        fi
        return 0
    fi
    if have apt-get; then
        manager=apt
        install_command="apt install $*"
    elif have dnf; then
        manager=dnf
        install_command="dnf install $*"
    elif have pacman; then
        manager=pacman
        install_command="pacman -S --needed $*"
    elif have brew; then
        manager=brew
        install_command="brew install $*"
        return 0
    else
        return 0
    fi
    if [ "$(id -u)" != 0 ]; then
        install_command="sudo $install_command"
    fi
}

deno_note() {
    [ "$private_ready" != yes ] || return 0
    have deno && return 0
    say ""
    say "Note: for some sites yt-dlp also needs a JavaScript runtime such as deno."
    case $manager in
        brew) say "  brew install deno" ;;
        pacman) say "  sudo pacman -S --needed deno" ;;
        *) say "  See the deno project's install instructions." ;;
    esac
}

check_dependencies() {
    missing=''
    have mpv || missing=mpv
    [ "$private_ready" = yes ] || have yt-dlp || missing="${missing:+$missing }yt-dlp"

    if [ -z "$missing" ]; then
        pick_manager
        deno_note
        return 0
    fi

    say ""
    say "Missing programs needed for playback: $missing"
    # shellcheck disable=SC2086 # fixed package names, split on purpose
    pick_manager $missing
    if [ -z "$install_command" ]; then
        say "Install them with your system's package manager and keep them on PATH."
        deno_note
        return 0
    fi
    say "To install them:"
    say "  $install_command"
    if [ "$manager" = apt ] || [ "$manager" = dnf ]; then
        say "  (distribution packages of yt-dlp can be old; update it if links fail)"
    fi

    # Under `curl | sh`, stdin is this script, so only ask on the terminal.
    if (: </dev/tty >/dev/tty) 2>/dev/null; then
        printf 'Run that command now? [y/N] ' >/dev/tty
        answer=''
        read -r answer </dev/tty || answer=''
        case $answer in
            y|Y|yes|YES|Yes)
                # shellcheck disable=SC2086 # built from fixed words above
                $install_command </dev/tty || say "That command failed; run it yourself. $NAME itself is installed."
                ;;
            *) say "Skipped." ;;
        esac
    fi
    deno_note
}

main "$@"
