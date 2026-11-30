#!/usr/bin/env bash
set -euo pipefail

# Builds a glibc aarch64 sysroot from Fedora RPM packages without root.
# Packages are downloaded with dnf (forcearch=aarch64) and extracted with rpm2cpio.

sysroot=${PENUMBRA_FEDORA_ARM64_SYSROOT:-$HOME/.cache/penumbra/fedora-arm64-sysroot}
work="$sysroot.work"
releasever=${FEDORA_RELEASEVER:-43}
packages=(
    glibc-devel
    kernel-headers
    libdrm-devel
    libglvnd-devel
    mesa-libEGL-devel
    mesa-libGLES-devel
    mesa-libgbm-devel
    libinput-devel
    libseat-devel
    systemd-devel
    libxkbcommon-devel
    wayland-devel
    fontconfig-devel
    freetype-devel
    dbus-devel
    openssl-devel
    zlib-devel
    sqlite-devel
    libstdc++-devel
)
pkgconfig_files=(libdrm gbm egl libinput libseat libudev xkbcommon wayland-client)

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

for tool in dnf rpm2cpio cpio find; do
    command -v "$tool" >/dev/null 2>&1 || { log_error "Missing required host tool: $tool"; exit 1; }
done

rm -rf "$work" "$sysroot"
mkdir -p "$work/rpms" "$sysroot"

log_info "Downloading Fedora $releasever (aarch64) sysroot RPMs..."
dnf download \
    --forcearch=aarch64 \
    --releasever="$releasever" \
    --resolve \
    --destdir="$work/rpms" \
    "${packages[@]}"

log_info "Extracting RPMs into $sysroot..."
while IFS= read -r -d '' rpm_file; do
    (cd "$sysroot" && rpm2cpio "$rpm_file" | cpio -idm --quiet)
done < <(find "$work/rpms" -maxdepth 1 -name '*.rpm' -print0)

[[ -e "$sysroot/usr/lib64/libc.so.6" || -e "$sysroot/lib64/libc.so.6" ]] \
    || { log_error "glibc was not extracted into the sysroot"; exit 1; }
for pc in "${pkgconfig_files[@]}"; do
    [[ -f "$sysroot/usr/lib64/pkgconfig/$pc.pc" || -f "$sysroot/usr/share/pkgconfig/$pc.pc" ]] \
        || { log_error "Missing $pc.pc in sysroot"; exit 1; }
done

log_success "Fedora ARM64 sysroot ready at $sysroot"
