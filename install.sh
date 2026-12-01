#!/usr/bin/env bash
# ==============================================================================
# PDF Crawler RS — Easy Linux Installer
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/danindiana/pdf-crawler/master/install.sh | bash
#
# Optional environment variables:
#   INSTALL_DIR            Destination directory (default: ~/.local/bin, or /usr/local/bin if root)
#   PDF_CRAWLER_REF        Git branch or tag to install (default: master)
#   PDF_CRAWLER_FEATURES   Cargo features to enable (default: fast)
#
# Flags:
#   --uninstall            Remove installed pdf_crawler binary
#   --help                 Show usage information
# ==============================================================================
set -euo pipefail

REPO="danindiana/pdf-crawler"
BIN_NAME="pdf_crawler"
REF="${PDF_CRAWLER_REF:-master}"
FEATURES="${PDF_CRAWLER_FEATURES:-fast}"

if [[ -z "${INSTALL_DIR:-}" ]]; then
    if [[ "$(id -u)" -eq 0 ]]; then
        INSTALL_DIR="/usr/local/bin"
    else
        INSTALL_DIR="${HOME}/.local/bin"
    fi
fi

# Colors (disabled if stdout is not a TTY)
if [[ -t 1 ]]; then
    CYAN=$'\033[0;36m'
    GREEN=$'\033[0;32m'
    YELLOW=$'\033[1;33m'
    RED=$'\033[0;31m'
    BOLD=$'\033[1m'
    NC=$'\033[0m'
else
    CYAN='' GREEN='' YELLOW='' RED='' BOLD='' NC=''
fi

info()  { printf "${CYAN}[INFO]${NC}  %s\n" "$*"; }
ok()    { printf "${GREEN}[OK]${NC}    %s\n" "$*"; }
warn()  { printf "${YELLOW}[WARN]${NC}  %s\n" "$*"; }
error() { printf "${RED}[ERROR]${NC} %s\n" "$*" >&2; exit 1; }

usage() {
    cat <<EOF
PDF Crawler RS — Linux Installer

Usage:
  curl -fsSL https://raw.githubusercontent.com/${REPO}/master/install.sh | bash
  curl -fsSL https://raw.githubusercontent.com/${REPO}/master/install.sh | bash -s -- --uninstall

Environment Variables:
  INSTALL_DIR            Install location (default: ~/.local/bin, or /usr/local/bin as root)
  PDF_CRAWLER_REF        Git branch or tag to install (default: master)
  PDF_CRAWLER_FEATURES   Cargo features (default: fast)
EOF
}

ACTION="install"
for arg in "$@"; do
    case "$arg" in
        --uninstall) ACTION="uninstall" ;;
        -h|--help)   usage; exit 0 ;;
        *)           error "Unknown argument: $arg (use --help for usage)" ;;
    esac
done

if [[ "$ACTION" == "uninstall" ]]; then
    TARGET="${INSTALL_DIR}/${BIN_NAME}"
    if [[ -f "$TARGET" ]]; then
        rm -f "$TARGET"
        ok "Removed ${TARGET}"
    else
        warn "${TARGET} not found"
    fi
    exit 0
fi

# Verify Linux / Unix-like OS
OS="$(uname -s)"
ARCH="$(uname -m)"
if [[ "$OS" != "Linux" ]]; then
    warn "Detected OS '${OS}'. This installer is tailored for Linux; proceeding anyway..."
fi

info "Installing ${BOLD}${BIN_NAME}${NC} (${REPO}@${REF}) for ${OS}/${ARCH}"
info "Target directory: ${INSTALL_DIR}"

# Check required download tools
command -v curl >/dev/null 2>&1 || error "'curl' is required but not installed."
command -v tar  >/dev/null 2>&1 || error "'tar' is required but not installed."

# Create isolated temp workspace with automatic cleanup
TMP_DIR="$(mktemp -d)"
cleanup() { rm -rf "$TMP_DIR"; }
trap cleanup EXIT

mkdir -p "$INSTALL_DIR"

# 1. Try prebuilt GitHub Release tarball first (instant install when releases exist)
try_prebuilt_release() {
    local asset_name="${BIN_NAME}-linux-${ARCH}.tar.gz"
    local release_url="https://github.com/${REPO}/releases/latest/download/${asset_name}"
    if curl -fsSL --head "$release_url" >/dev/null 2>&1; then
        info "Found prebuilt release binary (${asset_name}), downloading..."
        curl -fsSL "$release_url" | tar -xz -C "$TMP_DIR"
        if [[ -f "${TMP_DIR}/${BIN_NAME}" ]]; then
            install -m 755 "${TMP_DIR}/${BIN_NAME}" "${INSTALL_DIR}/${BIN_NAME}"
            return 0
        fi
    fi
    return 1
}

# 2. Build from source (fallback when no prebuilt release exists)
install_from_source() {
    # Ensure a C compiler/linker is present (required for mimalloc & ring)
    if ! command -v cc >/dev/null 2>&1 && ! command -v gcc >/dev/null 2>&1 && ! command -v clang >/dev/null 2>&1; then
        error "A C compiler (gcc or clang) is required to build from source.
  Debian/Ubuntu: sudo apt-get update && sudo apt-get install -y build-essential
  Fedora/RHEL:   sudo dnf install -y gcc
  Arch Linux:    sudo pacman -S --needed base-devel
  Alpine:        sudo apk add build-base"
    fi

    # Ensure Cargo/Rust is installed
    if ! command -v cargo >/dev/null 2>&1; then
        if [[ -f "${HOME}/.cargo/env" ]]; then
            # shellcheck source=/dev/null
            source "${HOME}/.cargo/env"
        fi
    fi

    if ! command -v cargo >/dev/null 2>&1; then
        info "Rust toolchain not found — installing rustup (stable)..."
        curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable
        # shellcheck source=/dev/null
        source "${HOME}/.cargo/env"
        ok "Rust toolchain installed: $(rustc --version)"
    else
        info "Using existing Rust toolchain: $(rustc --version)"
    fi

    local archive_url="https://github.com/${REPO}/archive/${REF}.tar.gz"
    info "Downloading source archive (${archive_url})..."
    curl -fsSL "$archive_url" | tar -xz -C "$TMP_DIR"

    local src_dir
    src_dir="$(find "$TMP_DIR" -mindepth 1 -maxdepth 1 -type d | head -n 1)"
    [[ -n "$src_dir" && -f "${src_dir}/Cargo.toml" ]] || error "Failed to locate Cargo.toml in extracted archive."

    info "Compiling ${BIN_NAME} in release mode (features: ${FEATURES:-none})..."
    if [[ -n "$FEATURES" ]]; then
        (cd "$src_dir" && cargo build --release --features "$FEATURES" --bin "$BIN_NAME")
    else
        (cd "$src_dir" && cargo build --release --bin "$BIN_NAME")
    fi

    local built_bin="${src_dir}/target/release/${BIN_NAME}"
    [[ -f "$built_bin" ]] || error "Build finished but binary not found at ${built_bin}"

    install -m 755 "$built_bin" "${INSTALL_DIR}/${BIN_NAME}"
}

if ! try_prebuilt_release; then
    install_from_source
fi

ok "Installed ${BIN_NAME} to ${INSTALL_DIR}/${BIN_NAME}"

# Verify PATH configuration
case ":${PATH}:" in
    *":${INSTALL_DIR}:"*)
        ok "${INSTALL_DIR} is already in your PATH. Run '${BIN_NAME}' to start!"
        ;;
    *)
        warn "${INSTALL_DIR} is not currently in your PATH."
        printf "\nAdd it to your shell profile:\n"
        printf "  ${BOLD}echo 'export PATH=\"%s:\$PATH\"' >> ~/.bashrc && source ~/.bashrc${NC}\n\n" "$INSTALL_DIR"
        printf "Or run directly now:\n"
        printf "  ${BOLD}%s/%s${NC}\n" "$INSTALL_DIR" "$BIN_NAME"
        ;;
esac
