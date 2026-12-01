#!/usr/bin/env bash
set -euo pipefail

# Builds a glibc aarch64 sysroot from Debian arm64 packages without root.
# Packages are resolved with apt-get using a private state directory and extracted with dpkg-deb.

sysroot=${PENUMBRA_DEBIAN_ARM64_SYSROOT:-$HOME/.cache/penumbra/debian-arm64-sysroot}
work="$sysroot.work"
suite=${DEBIAN_SUITE:-trixie}
mirror=${DEBIAN_MIRROR:-https://deb.debian.org/debian}
packages=(
    libc6-dev
    linux-libc-dev
    libdrm-dev
    libglvnd-dev
    libegl-dev
    libgles-dev
    libgbm-dev
    libinput-dev
    libseat-dev
    libudev-dev
    libxkbcommon-dev
    libwayland-dev
    libfontconfig-dev
    libfreetype-dev
    libdbus-1-dev
    libssl-dev
    zlib1g-dev
    libsqlite3-dev
    libstdc++-dev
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

for tool in apt-get dpkg-deb find; do
    command -v "$tool" >/dev/null 2>&1 || { log_error "Missing required host tool: $tool"; exit 1; }
done

rm -rf "$work" "$sysroot"
mkdir -p "$work/etc/apt/sources.list.d" "$work/var/lib/apt/lists/partial" "$work/var/cache/apt/archives/partial" "$work/var/lib/dpkg" "$sysroot"
: >"$work/var/lib/dpkg/status"

cat >"$work/etc/apt/sources.list" <<EOF
deb [trusted=yes] $mirror $suite main
EOF

apt_opts=(
    -o "APT::Architecture=arm64"
    -o "APT::Architectures=arm64"
    -o "Dir::State=$work/var/lib/apt"
    -o "Dir::State::status=$work/var/lib/dpkg/status"
    -o "Dir::Cache=$work/var/cache/apt"
    -o "Dir::Etc=$work/etc/apt"
    -o "Dir::Etc::sourcelist=$work/etc/apt/sources.list"
    -o "Dir::Etc::sourceparts=$work/etc/apt/sources.list.d"
)

log_info "Updating Debian $suite (arm64) package index..."
apt-get "${apt_opts[@]}" update -qq

log_info "Downloading arm64 sysroot packages..."
apt-get "${apt_opts[@]}" install -y -d --no-install-recommends "${packages[@]}"

log_info "Extracting packages into $sysroot..."
while IFS= read -r -d '' deb; do
    dpkg-deb -x "$deb" "$sysroot"
done < <(find "$work/var/cache/apt/archives" -maxdepth 1 -name '*.deb' -print0)

# Normalize relative symlinks if needed and verify multiarch layout.
[[ -e "$sysroot/usr/lib/aarch64-linux-gnu/libc.so.6" || -e "$sysroot/lib/aarch64-linux-gnu/libc.so.6" ]] \
    || { log_error "glibc was not extracted into the sysroot"; exit 1; }
for pc in "${pkgconfig_files[@]}"; do
    [[ -f "$sysroot/usr/lib/aarch64-linux-gnu/pkgconfig/$pc.pc" || -f "$sysroot/usr/lib/pkgconfig/$pc.pc" ]] \
        || { log_error "Missing $pc.pc in sysroot"; exit 1; }
done

log_success "Debian ARM64 sysroot ready at $sysroot"
