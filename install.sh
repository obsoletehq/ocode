#!/usr/bin/env bash
set -euo pipefail

REPO_URL="${OCODE_REPO:-https://github.com/obsoletehq/ocode.git}"
BIN_DIR="${OCODE_BIN_DIR:-$HOME/.local/bin}"
SKIP_OPTIONAL="${OCODE_SKIP_OPTIONAL:-0}"

info() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33mwarning:\033[0m %s\n' "$*" >&2; }
fail() { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }

case "$(uname -s)" in
  Darwin) PLATFORM=macos ;;
  Linux) PLATFORM=linux ;;
  MINGW* | MSYS* | CYGWIN*) fail "run this under WSL, or install Rust and run cargo install --git $REPO_URL ocode-cli" ;;
  *) fail "unsupported platform $(uname -s); macOS and Linux are supported" ;;
esac

ARCH="$(uname -m)"
mkdir -p "$BIN_DIR"
case ":$PATH:" in *":$BIN_DIR:"*) ;; *) export PATH="$BIN_DIR:$PATH" ;; esac

info "Platform $PLATFORM, architecture $ARCH"

install_system_packages() {
  if [ "$PLATFORM" = macos ]; then
    if ! have brew; then
      info "Installing Homebrew"
      curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh | bash
      if [ -x /opt/homebrew/bin/brew ]; then
        eval "$(/opt/homebrew/bin/brew shellenv)"
      elif [ -x /usr/local/bin/brew ]; then
        eval "$(/usr/local/bin/brew shellenv)"
      fi
    fi
    info "Installing base tools with Homebrew"
    brew install curl git cmake pkg-config ripgrep fd jq ast-grep difftastic gh || true
    return
  fi
  info "Installing base tools"
  if have apt-get; then
    sudo apt-get update -y
    sudo apt-get install -y curl git build-essential pkg-config ca-certificates ripgrep fd-find jq
  elif have dnf; then
    sudo dnf install -y curl git gcc gcc-c++ make pkgconf-pkg-config ca-certificates ripgrep fd-find jq
  elif have pacman; then
    sudo pacman -Sy --needed --noconfirm curl git base-devel pkgconf ripgrep fd jq
  else
    warn "no known package manager; install curl, git, a C compiler and pkg-config yourself"
  fi
}

install_rust() {
  if have cargo; then
    return
  fi
  info "Installing Rust via rustup"
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
  if [ -f "$HOME/.cargo/env" ]; then
    # shellcheck disable=SC1090
    . "$HOME/.cargo/env"
  fi
  export PATH="$HOME/.cargo/bin:$PATH"
}

install_ocode() {
  local here source_path
  source_path="${BASH_SOURCE[0]:-}"
  here=""
  if [ -n "$source_path" ]; then
    here="$(cd "$(dirname "$source_path")" && pwd)"
  fi
  if [ -n "$here" ] && [ -f "$here/crates/ocode-cli/Cargo.toml" ]; then
    info "Installing ocode from $here"
    (cd "$here" && cargo install --locked --path crates/ocode-cli --force)
    return
  fi
  info "Installing ocode from $REPO_URL"
  if ! cargo install --locked --git "$REPO_URL" --package ocode-cli --force; then
    warn "could not clone $REPO_URL (private repository?); set OCODE_REPO to a reachable clone"
    return 1
  fi
}

install_curl_impersonate_linux() {
  local arch_tag url tmp bin_file bin_dir
  case "$ARCH" in
    x86_64) arch_tag="x86_64-linux-gnu" ;;
    aarch64 | arm64) arch_tag="aarch64-linux-gnu" ;;
    *) warn "no prebuilt curl-impersonate for $ARCH"; return ;;
  esac
  url="$(curl -fsSL https://api.github.com/repos/lexiforest/curl-impersonate/releases/latest |
    grep -o '"browser_download_url": *"[^"]*'"$arch_tag"'\.tar\.gz"' |
    head -1 | sed 's/.*"\(https:[^"]*\)"/\1/')"
  if [ -z "$url" ]; then
    warn "no curl-impersonate release asset found for $arch_tag"
    return
  fi
  tmp="$(mktemp -d)"
  curl -fsSL "$url" -o "$tmp/curl-impersonate.tar.gz"
  tar -xzf "$tmp/curl-impersonate.tar.gz" -C "$tmp"
  bin_file="$(find "$tmp" -type f \( -name 'curl-impersonate' -o -name 'curl_chrome*' \) | head -1)"
  if [ -z "$bin_file" ]; then
    warn "curl-impersonate archive had no binaries"
    rm -rf "$tmp"
    return
  fi
  bin_dir="$(dirname "$bin_file")"
  cp "$bin_dir"/* "$BIN_DIR"/
  chmod +x "$BIN_DIR"/curl-impersonate "$BIN_DIR"/curl_* 2>/dev/null || true
  rm -rf "$tmp"
}

install_optional_tools() {
  if ! have moli; then
    info "Installing moli"
    curl --proto '=https' --tlsv1.2 -fsSL \
      https://github.com/lexmount/moli/releases/latest/download/moli-installer.sh | sh ||
      warn "moli installer failed; web_fetch will fall back to blood-browser"
  fi
  if ! have blood-browser; then
    info "Installing blood-browser"
    curl -fsSL https://raw.githubusercontent.com/context-dot-dev/blood-browser/main/install.sh | sh ||
      warn "blood-browser installer failed; web_fetch will fall back to curl-impersonate and moli"
  fi
  if ! have curl-impersonate; then
    if [ "$PLATFORM" = macos ] && have brew; then
      info "Installing curl-impersonate"
      brew install curl-impersonate || warn "curl-impersonate install failed"
    elif [ "$PLATFORM" = linux ]; then
      info "Installing curl-impersonate"
      install_curl_impersonate_linux || warn "curl-impersonate install failed"
    fi
  fi
}

install_system_packages
install_rust
install_ocode
if [ "$SKIP_OPTIONAL" != "1" ]; then
  install_optional_tools
fi

info "Done"
if have ocode; then
  ocode doctor || true
else
  warn "ocode is not on PATH yet; add $HOME/.cargo/bin and $BIN_DIR to PATH and run ocode doctor"
fi
