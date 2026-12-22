#!/usr/bin/env bash
set -euo pipefail

# Cross-compiles Penumbra for Debian ARM64 (glibc) from an x86_64 host.

TARGET=aarch64-unknown-linux-gnu
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo_root=$(cd "$script_dir/../.." && pwd)
sysroot=${PENUMBRA_DEBIAN_ARM64_SYSROOT:-$HOME/.cache/penumbra/debian-arm64-sysroot}
target_dir="$repo_root/target/cross"
release_dir="$target_dir/$TARGET/release"

required_bins=(
    penumbra-comp
    penumbra-top-bar
    penumbra-homescreen
    penumbra-nav-bar
    penumbra-settings
    penumbra-keyboard
    penumbra-greeter
    penumbra-shell
    penumbra-desktop-shell
    penumbra-calls
    penumbra-messaging
    penumbra-contacts
    penumbra-clock
    penumbra-files
)

BLUE='\033[0;34m'
GREEN='\033[0;32m'
RED='\033[0;31m'
NC='\033[0m'

log_info() {
    printf "${BLUE}[INFO]${NC} %s\n" "$1"
}

log_success() {
    printf "${GREEN}[✓]${NC} %s\n" "$1"
}

log_error() {
    printf "${RED}[ERROR]${NC} %s\n" "$1" >&2
}

usage() {
    cat <<EOF
Usage: scripts/debian-arm64/build.sh [-h]

Cross-compiles Penumbra release binaries for $TARGET.

Environment:
  PENUMBRA_DEBIAN_ARM64_SYSROOT  Sysroot path (default: $HOME/.cache/penumbra/debian-arm64-sysroot).
                                 Missing sysroots are created by bootstrap-sysroot.sh.
EOF
}

case "${1:-}" in
    -h|--help)
        usage
        exit 0
        ;;
    "")
        ;;
    *)
        log_error "Unknown option: $1"
        usage >&2
        exit 2
        ;;
esac

single_pkg=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        -p|--pkg)
            [[ $# -ge 2 ]] || { log_error "Missing crate name for $1"; exit 2; }
            single_pkg="$2"; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) log_error "Unknown option: $1"; usage >&2; exit 2 ;;
    esac
done

for tool in cargo aarch64-linux-gnu-gcc aarch64-linux-gnu-ar pkg-config readelf; do
    command -v "$tool" >/dev/null 2>&1 || { log_error "Missing host tool: $tool (sudo apt install gcc-aarch64-linux-gnu pkg-config binutils)"; exit 1; }
done

if command -v rustup >/dev/null 2>&1; then
    rustup target add "$TARGET"
fi

if [[ ! -e "$sysroot/usr/lib/aarch64-linux-gnu/libc.so.6" && ! -e "$sysroot/lib/aarch64-linux-gnu/libc.so.6" ]]; then
    log_info "No sysroot at $sysroot; bootstrapping..."
    "$script_dir/bootstrap-sysroot.sh"
fi

export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=--sysroot=$sysroot -C link-arg=-Wl,-rpath-link,$sysroot/usr/lib/aarch64-linux-gnu -C link-arg=-Wl,-rpath-link,$sysroot/usr/lib -L native=$sysroot/usr/lib/aarch64-linux-gnu -L native=$sysroot/usr/lib"

export PKG_CONFIG_ALLOW_CROSS=1
export PKG_CONFIG_SYSROOT_DIR_aarch64_unknown_linux_gnu="$sysroot"
export PKG_CONFIG_LIBDIR_aarch64_unknown_linux_gnu="$sysroot/usr/lib/aarch64-linux-gnu/pkgconfig:$sysroot/usr/lib/pkgconfig:$sysroot/usr/share/pkgconfig"
export CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc
export AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar
export CFLAGS_aarch64_unknown_linux_gnu="--sysroot=$sysroot"

cd "$repo_root"

if [[ -n "$single_pkg" ]]; then
    log_info "Building package $single_pkg for $TARGET..."
    if [[ "$single_pkg" == "penumbra-comp" ]]; then
        cargo build -p penumbra-comp --features native-drm --release --target "$TARGET" --target-dir "$target_dir"
    else
        cargo build -p "$single_pkg" --release --target "$TARGET" --target-dir "$target_dir"
    fi
    required_bins=("$single_pkg")
else
    log_info "Building workspace for $TARGET (excluding penumbra-comp)..."
    cargo build --workspace --exclude penumbra-comp --release --target "$TARGET" --target-dir "$target_dir"

    log_info "Building penumbra-comp with native-drm..."
    cargo build -p penumbra-comp --features native-drm --release --target "$TARGET" --target-dir "$target_dir"
fi

log_info "Validating binaries in $release_dir..."
for bin in "${required_bins[@]}"; do
    path="$release_dir/$bin"
    [[ -f "$path" ]] || { log_error "Missing binary: $path"; exit 1; }
    machine=$(readelf -h "$path" | awk -F: '/Machine:/ { sub(/^ +/, "", $2); print $2 }')
    [[ "$machine" == "AArch64" ]] || { log_error "$path is not an AArch64 ELF (machine: $machine)"; exit 1; }
done

log_success "All ${#required_bins[@]} binaries built for $TARGET in $release_dir"
