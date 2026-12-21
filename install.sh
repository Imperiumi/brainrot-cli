#!/bin/sh
# brainrot installer for Linux and macOS.
#
# Installs the runtime dependencies (yt-dlp, ffmpeg, mpv, node), the Rust
# toolchain if missing, builds from source, and installs brainrot + brainrothq
# (the high-quality profile) plus texts.toml.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/Imperiumi/brainrot-cli/main/install.sh | sh
#   ./install.sh                       # build from the current checkout
#
# Environment overrides:
#   BRAINROT_BIN_DIR     where the binary goes        (default: ~/.local/bin)
#   BRAINROT_CONFIG_DIR  where texts.toml is seeded   (default: $XDG_CONFIG_HOME/brainrot or ~/.config/brainrot)
#   BRAINROT_REPO_URL    git URL to clone when not run from a checkout
#   BRAINROT_SKIP_DEPS   set to 1 to skip dependency installation

set -eu

REPO_URL="${BRAINROT_REPO_URL:-https://github.com/Imperiumi/brainrot-cli.git}"
BIN_DIR="${BRAINROT_BIN_DIR:-$HOME/.local/bin}"
CONFIG_DIR="${BRAINROT_CONFIG_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/brainrot}"
SKIP_DEPS="${BRAINROT_SKIP_DEPS:-0}"

say() { printf '==> %s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }

OS="$(uname -s)"
case "$OS" in
    Linux|Darwin) ;;
    *) die "unsupported OS: $OS (use install.ps1 on Windows)" ;;
esac

SUDO=""
if [ "$(id -u)" -ne 0 ] && have sudo; then
    SUDO="sudo"
fi

PM=""
if [ "$OS" = "Darwin" ]; then
    if have brew; then PM="brew"; fi
else
    for c in apt-get dnf pacman zypper apk; do
        if have "$c"; then PM="$c"; break; fi
    done
fi

pkg_install() {
    [ -n "$PM" ] || return 1
    case "$PM" in
        brew) brew install "$@" ;;
        apt-get) $SUDO apt-get update -qq && $SUDO env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq "$@" ;;
        dnf) $SUDO dnf install -y -q "$@" ;;
        pacman) $SUDO pacman -S --needed --noconfirm "$@" ;;
        zypper) $SUDO zypper --non-interactive --quiet install "$@" ;;
        apk) $SUDO apk add --no-cache --quiet "$@" ;;
        *) return 1 ;;
    esac
}

install_ytdlp_binary() {
    asset="yt-dlp"
    if [ "$OS" = "Darwin" ]; then
        asset="yt-dlp_macos"
    else
        case "$(uname -m)" in
            x86_64|amd64) asset="yt-dlp_linux" ;;
            aarch64|arm64) asset="yt-dlp_linux_aarch64" ;;
            armv7l|armv7) asset="yt-dlp_linux_armv7l" ;;
        esac
    fi
    url="https://github.com/yt-dlp/yt-dlp/releases/latest/download/$asset"
    say "downloading standalone yt-dlp ($asset)"
    mkdir -p "$BIN_DIR"
    if curl -fL --retry 3 -sS -o "$BIN_DIR/yt-dlp.tmp" "$url"; then
        chmod +x "$BIN_DIR/yt-dlp.tmp"
        mv "$BIN_DIR/yt-dlp.tmp" "$BIN_DIR/yt-dlp"
        return 0
    fi
    rm -f "$BIN_DIR/yt-dlp.tmp"
    return 1
}

install_deps() {
    if [ "$OS" = "Darwin" ] && ! have brew; then
        warn "Homebrew not found — install it from https://brew.sh, then re-run this script"
        return
    fi
    if [ -z "$PM" ]; then
        warn "no supported package manager found — install ffmpeg, yt-dlp, node and a C compiler manually"
        return
    fi

    # Build prerequisites.
    if ! have cc; then
        say "installing C toolchain"
        case "$PM" in
            apt-get) pkg_install build-essential || warn "could not install build-essential" ;;
            dnf|zypper) pkg_install gcc || warn "could not install gcc" ;;
            pacman) pkg_install base-devel || warn "could not install base-devel" ;;
            apk) pkg_install build-base || warn "could not install build-base" ;;
            brew) warn "install Xcode Command Line Tools: xcode-select --install" ;;
        esac
    fi
    if ! have git && [ "$PM" != "brew" ]; then
        say "installing git"
        pkg_install git || warn "could not install git"
    fi
    if ! have curl && [ "$PM" != "brew" ]; then
        say "installing curl"
        pkg_install curl || warn "could not install curl"
    fi

    if have ffmpeg; then
        say "ffmpeg already installed"
    else
        say "installing ffmpeg"
        pkg_install ffmpeg || warn "could not install ffmpeg — live playback will not work until it is on PATH"
    fi

    if have node; then
        say "node already installed"
    else
        say "installing node"
        pkg_install nodejs || warn "could not install node — optional, helps yt-dlp solve YouTube challenges"
    fi

    if have mpv; then
        say "mpv already installed"
    else
        say "installing mpv (audio player)"
        pkg_install mpv || warn "could not install mpv — audio falls back to ffplay (ships with ffmpeg)"
    fi

    if have yt-dlp; then
        say "yt-dlp already installed"
    else
        say "installing yt-dlp"
        pkg_install yt-dlp 2>/dev/null || install_ytdlp_binary || warn "could not install yt-dlp — live feeds will not work until it is on PATH"
    fi
}

install_rust() {
    if have cargo; then
        return
    fi
    have curl || die "curl is required to install the Rust toolchain"
    say "installing Rust toolchain (rustup, minimal profile)"
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
    # shellcheck disable=SC1091
    . "$HOME/.cargo/env"
    have cargo || die "cargo still not found after rustup install"
}

if [ "$SKIP_DEPS" != "1" ]; then
    install_deps
fi

install_rust

FROM_CHECKOUT=0
if [ -f Cargo.toml ] && [ -d src ] && [ -f texts.toml ]; then
    FROM_CHECKOUT=1
    SRC_DIR="$(pwd)"
else
    have git || die "git is required to download the source"
    TMP_DIR="$(mktemp -d)"
    trap 'rm -rf "$TMP_DIR"' EXIT INT TERM
    say "cloning $REPO_URL"
    git clone --depth 1 -q "$REPO_URL" "$TMP_DIR/brainrot-cli"
    SRC_DIR="$TMP_DIR/brainrot-cli"
fi

say "building release binary"
(cd "$SRC_DIR" && cargo build --release --locked)

say "installing to $BIN_DIR"
mkdir -p "$BIN_DIR" "$CONFIG_DIR"
install -m 0755 "$SRC_DIR/target/release/brainrot" "$BIN_DIR/brainrot"
install -m 0755 "$SRC_DIR/target/release/brainrot" "$BIN_DIR/brainrothq"
install -m 0644 "$SRC_DIR/texts.toml" "$BIN_DIR/texts.toml"
if [ -f "$CONFIG_DIR/texts.toml" ]; then
    say "keeping existing $CONFIG_DIR/texts.toml"
else
    install -m 0644 "$SRC_DIR/texts.toml" "$CONFIG_DIR/texts.toml"
fi

case ":$PATH:" in
    *":$BIN_DIR:"*) ;;
    *)
        warn "$BIN_DIR is not on your PATH. Add this to your shell profile:"
        printf '    export PATH="%s:$PATH"\n' "$BIN_DIR"
        ;;
esac

"$BIN_DIR/brainrot" --version
"$BIN_DIR/brainrothq" --version
say "installed. run 'brainrot --check' or just 'brainrot' (try 'brainrot --demo' offline)."
say "high-quality profile: run 'brainrothq' (1080p source, 24 fps, lanczos scaling)."
