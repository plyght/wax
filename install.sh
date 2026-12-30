#!/usr/bin/env bash
# wax installer — from a clone: builds with cargo. Otherwise: GitHub Releases binary.
# Usage:
#   ./install.sh                         # in a clone → cargo build --release
#   WAX_USE_RELEASE=1 ./install.sh       # in a clone → still use releases
#   curl -fsSL …/install.sh | bash       # download latest release
#
set -euo pipefail

REPO="plyght/wax"
INSTALL_DIR="${WAX_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${WAX_VERSION:-}"

RED='\033[0;31m'; GREEN='\033[0;32m'; YELLOW='\033[0;33m'; CYAN='\033[0;36m'; BOLD='\033[1m'; NC='\033[0m'

info()  { printf "${CYAN}%s${NC}\n" "$*"; }
ok()    { printf "${GREEN}✓ %s${NC}\n" "$*"; }
warn()  { printf "${YELLOW}! %s${NC}\n" "$*" >&2; }
die()   { printf "${RED}error: %s${NC}\n" "$*" >&2; exit 1; }

path_hint() {
  if [[ "$OSTYPE" == linux* && "${SHELL:-/bin/bash}" == */bash ]]; then
    local rc="$HOME/.bashrc" dir line
    for dir in "$HOME/.local/wax/sbin" "$HOME/.local/wax/bin" "$INSTALL_DIR"; do
      dir=${dir//\'/\'\\\'\'}
      line="case \":\$PATH:\" in *:'$dir':*) ;; *) export PATH='$dir':\"\$PATH\" ;; esac # wax"
      if [[ -n "${SUDO_USER:-}" || -L "$rc" || ( -e "$rc" && ! -f "$rc" ) ]]; then
        warn "Add this to ~/.bashrc: $line"
      elif ! grep -Fqx -- "$line" "$rc" 2>/dev/null; then
        printf '\n%s\n' "$line" >> "$rc" || warn "Add this to ~/.bashrc: $line"
      fi
    done
    info 'Open a new Bash session or run: source ~/.bashrc'
    return
  fi
  if command -v wax &>/dev/null 2>&1; then
    return
  fi
  printf "\n${BOLD}Add wax to your PATH:${NC}\n"
  case "${SHELL:-}" in
    */fish) printf '  fish_add_path %s\n' "$INSTALL_DIR" ;;
    *)      printf '  echo '\''export PATH="%s:$PATH"'\'' >> ~/.bashrc  # or ~/.zshrc\n' "$INSTALL_DIR" ;;
  esac
}

install_from_repo() {
  local root="$1"
  if ! command -v cargo &>/dev/null; then
    die "cargo not in PATH — install Rust from https://rustup.rs/ or use WAX_USE_RELEASE=1 to download a binary."
  fi
  info "Building wax from local checkout (${root})…"
  ( cd "$root" && cargo build --release )
  mkdir -p "$INSTALL_DIR"
  cp "${root}/target/release/wax" "${INSTALL_DIR}/wax"
  chmod +x "${INSTALL_DIR}/wax"
  ok "wax built and installed to ${INSTALL_DIR}/wax"
  path_hint
}

install_from_release() {
  local OS ARCH os arch ASSET BASE_URL HAVE_SHA EXPECTED ACTUAL

  OS="$(uname -s)"
  ARCH="$(uname -m)"

  case "$OS" in
    Linux)  os="linux" ;;
    Darwin) os="macos" ;;
    *)      die "Unsupported OS: $OS" ;;
  esac

  case "$ARCH" in
    x86_64|amd64)          arch="x64"   ;;
    aarch64|arm64)         arch="arm64" ;;
    *)                     die "Unsupported architecture: $ARCH" ;;
  esac

  ASSET="wax-${os}-${arch}"

  if [ -z "$VERSION" ]; then
    info "Fetching latest release version…"
    VERSION="$(curl -fsSL "https://api.github.com/repos/${REPO}/releases/latest" \
      | grep '"tag_name"' | head -1 | sed 's/.*"tag_name": *"\(.*\)".*/\1/')"
    [ -n "$VERSION" ] || die "Could not determine latest version from GitHub API"
  fi

  info "Installing wax ${VERSION} (${os}/${arch}) from GitHub Releases…"

  BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"
  TMP="$(mktemp)"
  TMP_SHA="$(mktemp)"
  trap 'rm -f "${TMP:-}" "${TMP_SHA:-}"' EXIT

  if [[ "$os" == linux ]] && download "${BASE_URL}/${ASSET}-musl" "$TMP" 2>/dev/null; then
    ASSET="${ASSET}-musl"
  else
    download "${BASE_URL}/${ASSET}" "$TMP"
  fi
  HAVE_SHA=0
  if download "${BASE_URL}/${ASSET}.sha256" "$TMP_SHA" 2>/dev/null; then
    HAVE_SHA=1
  fi

  if [ "$HAVE_SHA" -eq 1 ] && [ -s "$TMP_SHA" ]; then
    EXPECTED="$(tr -d '[:space:]' < "$TMP_SHA")"
    if command -v sha256sum &>/dev/null; then
      ACTUAL="$(sha256sum "$TMP" | awk '{print $1}')"
    elif command -v shasum &>/dev/null; then
      ACTUAL="$(shasum -a 256 "$TMP" | awk '{print $1}')"
    else
      die "sha256sum or shasum is required to verify release integrity"
    fi

    [ "$ACTUAL" = "$EXPECTED" ] || die "SHA256 mismatch — download may be corrupted or tampered with
  expected: $EXPECTED
  actual:   $ACTUAL"
    ok "checksum verified"
  elif [ "${WAX_NO_VERIFY:-}" = "1" ]; then
    warn "WAX_NO_VERIFY=1 set — skipping integrity verification"
  else
    die "No checksum file for ${VERSION}; set WAX_NO_VERIFY=1 to install without integrity verification"
  fi

  chmod +x "$TMP"
  if [[ "$os" == linux ]]; then
    "$TMP" --version >/dev/null || die "${ASSET} cannot run on this host; keeping the current installation."
  fi

  mkdir -p "$INSTALL_DIR"
  mv "$TMP" "${INSTALL_DIR}/wax"

  ok "wax ${VERSION} installed to ${INSTALL_DIR}/wax"
  path_hint
}

download() {
  if command -v curl &>/dev/null; then
    curl -fsSL "$1" -o "$2"
  elif command -v wget &>/dev/null; then
    wget -q "$1" -O "$2"
  else
    die "curl or wget is required"
  fi
}

# ---- repo vs release -------------------------------------------------------

_src="${BASH_SOURCE[0]:-}"
if [[ -n "$_src" ]] && [[ "$(basename -- "$_src")" == "install.sh" ]] && [[ "${WAX_USE_RELEASE:-}" != "1" ]]; then
  _root="$(cd "$(dirname -- "$_src")" && pwd)"
  if [ -f "${_root}/Cargo.toml" ] && grep -q 'name = "waxpkg"' "${_root}/Cargo.toml"; then
    install_from_repo "$_root"
    exit 0
  fi
fi

install_from_release
