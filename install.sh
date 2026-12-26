#!/bin/sh
# Installs ocode with cargo. Works from a checkout and piped from curl.
# Everything runs from main, called on the last line: a truncated download does nothing.

# Kept equal to rust-toolchain.toml; `cargo install --git` does not read that file.
PINNED_TOOLCHAIN=1.100.1
MINIMUM_RUST_MINOR=99

info() { printf '==> %s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
fail() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}
have() { command -v "$1" >/dev/null 2>&1; }

usage() {
  cat <<'USAGE'
usage: install.sh [--with-optional]

  --with-optional   also install system packages (through Homebrew on macOS, which is
                    installed when missing, or apt, dnf, pacman) and optional third-party
                    tools: ripgrep, fd, jq, ast-grep, difftastic, gh, moli, blood-browser,
                    curl-impersonate

Environment: OCODE_REPO (git URL), OCODE_BIN_DIR (for optional tools),
OCODE_WITH_OPTIONAL=1 (same as --with-optional).

Piped: curl -fsSL <url>/install.sh | sh -s -- --with-optional
USAGE
}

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

require_build_tools() {
  have cc || have gcc || have clang ||
    fail "no C compiler. macOS: xcode-select --install. Linux: install gcc (or rerun with --with-optional)"
}

install_rust() {
  if have cargo || have rustup; then
    return
  fi
  have curl || fail "curl is needed to install Rust"
  info "Installing Rust via rustup"
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs |
    sh -s -- -y --profile minimal --default-toolchain "$PINNED_TOOLCHAIN"
  PATH="$HOME/.cargo/bin:$PATH"
  export PATH
  have cargo || fail "rustup did not provide cargo; see https://rustup.rs"
}

# Runs cargo with the pinned toolchain under rustup, else with a new enough cargo.
run_cargo() {
  if have rustup; then
    rustup run "$PINNED_TOOLCHAIN" cargo "$@"
  else
    cargo "$@"
  fi
}

prepare_toolchain() {
  if have rustup; then
    rustup toolchain install "$PINNED_TOOLCHAIN" --profile minimal ||
      fail "cannot install Rust $PINNED_TOOLCHAIN"
    return
  fi
  minor="$(cargo --version | sed -n 's/^cargo 1\.\([0-9][0-9]*\).*/\1/p')"
  if [ -z "$minor" ] || [ "$minor" -lt "$MINIMUM_RUST_MINOR" ]; then
    fail "Rust 1.$MINIMUM_RUST_MINOR or newer is needed; update it or install rustup (https://rustup.rs)"
  fi
}

# The checkout this script lives in, or nothing when piped.
checkout_dir() {
  case "$0" in
    install.sh | */install.sh) ;;
    *) return 0 ;;
  esac
  [ -f "$0" ] || return 0
  dir="$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)" || return 0
  if [ -f "$dir/crates/ocode-cli/Cargo.toml" ]; then
    printf '%s\n' "$dir"
  fi
}

install_ocode() {
  here="$(checkout_dir)"
  if [ -n "$here" ]; then
    info "Installing ocode from $here"
    # The checkout asks for the mold linker on Linux; build without it when absent.
    if [ "$PLATFORM" = linux ] && ! have mold; then
      warn "mold is not installed; linking with the default linker"
      RUSTFLAGS="${RUSTFLAGS:-}"
      export RUSTFLAGS
    fi
    (cd "$here" && run_cargo install --locked --path crates/ocode-cli --force) ||
      fail "the build failed"
    return
  fi
  info "Installing ocode from $REPO_URL"
  run_cargo install --locked --git "$REPO_URL" --force ocode-cli ||
    fail "cargo install failed; if $REPO_URL is not reachable, set OCODE_REPO to a clone that is"
}

install_curl_impersonate_linux() {
  case "$ARCH" in
    x86_64) arch_tag="x86_64-linux-gnu" ;;
    aarch64 | arm64) arch_tag="aarch64-linux-gnu" ;;
    *)
      warn "no prebuilt curl-impersonate for $ARCH"
      return
      ;;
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
  bin_dir="$(dirname "$(find "$tmp" -type f \( -name 'curl-impersonate' -o -name 'curl_chrome*' \) | head -1)")"
  if [ -z "$bin_dir" ]; then
    warn "curl-impersonate archive had no binaries"
    return
  fi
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

main() {
  set -eu

  with_optional="${OCODE_WITH_OPTIONAL:-0}"
  for arg in "$@"; do
    case "$arg" in
      --with-optional) with_optional=1 ;;
      -h | --help)
        usage
        return 0
        ;;
      *) fail "unknown option $arg (see --help)" ;;
    esac
  done

  REPO_URL="${OCODE_REPO:-https://github.com/obsoletehq/ocode.git}"
  BIN_DIR="${OCODE_BIN_DIR:-$HOME/.local/bin}"
  case "$(uname -s)" in
    Darwin) PLATFORM=macos ;;
    Linux) PLATFORM=linux ;;
    MINGW* | MSYS* | CYGWIN*) fail "run this under WSL, or install Rust and run cargo install --git $REPO_URL ocode-cli" ;;
    *) fail "unsupported platform $(uname -s); macOS and Linux are supported" ;;
  esac
  ARCH="$(uname -m)"
  info "Platform $PLATFORM, architecture $ARCH"

  # cargo may be installed but not yet on PATH.
  if ! have cargo && [ -d "$HOME/.cargo/bin" ]; then
    PATH="$HOME/.cargo/bin:$PATH"
    export PATH
  fi

  if [ "$with_optional" = 1 ]; then
    mkdir -p "$BIN_DIR"
    case ":$PATH:" in
      *":$BIN_DIR:"*) ;;
      *)
        PATH="$BIN_DIR:$PATH"
        export PATH
        ;;
    esac
    install_system_packages
  fi
  require_build_tools
  install_rust
  prepare_toolchain
  install_ocode
  if [ "$with_optional" = 1 ]; then
    install_optional_tools
  fi

  info "Done"
  if have ocode; then
    info "Run 'ocode init' to choose a model provider, then 'ocode' in a project"
  else
    warn "ocode is not on PATH yet; add $HOME/.cargo/bin to PATH, then run 'ocode init'"
  fi
}

main "$@"
