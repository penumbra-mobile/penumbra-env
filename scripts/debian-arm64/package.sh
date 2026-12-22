#!/usr/bin/env bash
set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo_root=$(cd "$script_dir/../.." && pwd)
TARGET=aarch64-unknown-linux-gnu
release_dir="$repo_root/target/cross/$TARGET/release"
out_dir=${PENUMBRA_DEBIAN_DEB_OUTPUT:-$repo_root/target/cross/debian-packages}
single_pkg=""

usage() {
    cat <<'EOF'
Usage: scripts/debian-arm64/package.sh [-p|--pkg <binary>]

Without -p: build the complete penumbra .deb package.
With -p: build one binary package, for example penumbra-messaging.
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        -p|--pkg)
            [[ $# -ge 2 ]] || { echo "Missing binary name for $1" >&2; exit 2; }
            single_pkg="$2"; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) echo "Unknown argument: $1" >&2; usage >&2; exit 2 ;;
    esac
done

for tool in dpkg-deb readelf; do
    command -v "$tool" >/dev/null 2>&1 || { echo "Missing required host tool: $tool" >&2; exit 1; }
done

mkdir -p "$out_dir"
if [[ -n "$single_pkg" ]]; then
    required_bins=("$single_pkg")
else
    required_bins=(penumbra-comp penumbra-top-bar penumbra-homescreen penumbra-nav-bar penumbra-settings penumbra-keyboard penumbra-greeter penumbra-shell penumbra-desktop-shell penumbra-calls penumbra-messaging penumbra-contacts penumbra-clock penumbra-files)
fi

for bin in "${required_bins[@]}"; do
    [[ -f "$release_dir/$bin" ]] || { echo "Missing binary: $release_dir/$bin (run build.sh first)" >&2; exit 1; }
    machine=$(readelf -h "$release_dir/$bin" | awk -F: '/Machine:/ { sub(/^ +/, "", $2); print $2 }')
    [[ "$machine" == "AArch64" ]] || { echo "$release_dir/$bin is not AArch64" >&2; exit 1; }
done

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/DEBIAN" "$stage/usr/local/bin"

if [[ -n "$single_pkg" ]]; then
    pkgname="$single_pkg"
    pkgdesc="Penumbra ${single_pkg#penumbra-} application"
    depends="libc6"
    install -m0755 "$release_dir/$single_pkg" "$stage/usr/local/bin/$single_pkg"
    if [[ -f "$repo_root/data/$single_pkg.desktop" ]]; then
        install -d "$stage/usr/share/applications"
        install -m0644 "$repo_root/data/$single_pkg.desktop" "$stage/usr/share/applications/"
    fi
    if [[ -f "$repo_root/data/$single_pkg.svg" ]]; then
        install -d "$stage/usr/share/icons/hicolor/scalable/apps"
        install -m0644 "$repo_root/data/$single_pkg.svg" "$stage/usr/share/icons/hicolor/scalable/apps/"
    fi
else
    pkgname=penumbra
    pkgdesc="Penumbra native mobile Wayland desktop environment"
    depends="greetd, cage, libdrm2, libgbm1, libegl-mesa0, libgles2, libinput10, libseat1, libudev1, libwayland-client0, libwayland-egl1, libxkbcommon0, fontconfig, libfreetype6, dbus"

    for bin in "${required_bins[@]}"; do
        install -m0755 "$release_dir/$bin" "$stage/usr/local/bin/$bin"
    done
    for file in penumbra-session penumbra-nested-session penumbra-native-session penumbra-software-session; do
        install -m0755 "$repo_root/scripts/$file" "$stage/usr/local/bin/$file"
    done
    install -d "$stage/usr/share/wayland-sessions" "$stage/usr/share/applications" "$stage/usr/share/penumbra/assets" "$stage/usr/share/icons/hicolor/scalable/apps" "$stage/usr/share/xdg-desktop-portal/portals" "$stage/usr/share/dbus-1/services" "$stage/etc/udev/rules.d"
    install -m0644 "$repo_root/data/penumbra.desktop" "$repo_root/data/penumbra-software.desktop" "$stage/usr/share/wayland-sessions/"
    for file in penumbra-settings.desktop penumbra-keyboard.desktop penumbra-calls.desktop penumbra-messaging.desktop penumbra-contacts.desktop penumbra-clock.desktop penumbra-files.desktop; do
        install -m0644 "$repo_root/data/$file" "$stage/usr/share/applications/"
    done
    for file in penumbra-settings.svg penumbra-calls.svg penumbra-messaging.svg penumbra-contacts.svg penumbra-clock.svg penumbra-files.svg; do
        install -m0644 "$repo_root/data/$file" "$stage/usr/share/icons/hicolor/scalable/apps/"
    done
    install -m0644 "$repo_root/data/penumbra.portal" "$stage/usr/share/xdg-desktop-portal/portals/penumbra.portal"
    install -m0644 "$repo_root/data/penumbra-portals.conf" "$stage/usr/share/xdg-desktop-portal/penumbra-portals.conf"
    install -m0644 "$repo_root/data/org.freedesktop.impl.portal.desktop.penumbra.service" "$stage/usr/share/dbus-1/services/org.freedesktop.impl.portal.desktop.penumbra.service"
    cp -a "$repo_root/assets/." "$stage/usr/share/penumbra/assets/"

    cat > "$stage/etc/udev/rules.d/90-backlight.rules" <<'EOF'
ACTION=="add", SUBSYSTEM=="backlight", RUN+="/bin/chgrp video /sys/class/backlight/%k/brightness", RUN+="/bin/chmod 0664 /sys/class/backlight/%k/brightness"
ACTION=="add", SUBSYSTEM=="leds", KERNEL=="*flash*|*torch*", RUN+="/bin/chgrp video /sys/class/leds/%k/brightness", RUN+="/bin/chmod 0664 /sys/class/leds/%k/brightness"
EOF

    cat > "$stage/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
udevadm control --reload-rules 2>/dev/null || true
udevadm trigger --subsystem-match=backlight 2>/dev/null || true
udevadm trigger --subsystem-match=leds 2>/dev/null || true
exit 0
EOF
    chmod 0755 "$stage/DEBIAN/postinst"
fi

cat > "$stage/DEBIAN/control" <<EOF
Package: $pkgname
Version: 0.1.0-1
Section: admin
Priority: optional
Architecture: arm64
Maintainer: Penumbra Developers <penumbra@example.invalid>
Depends: $depends
Description: $pkgdesc
EOF

deb="$out_dir/$pkgname_0.1.0-1_arm64.deb"
dpkg-deb --build "$stage" "$deb"
printf 'Created: %s\n' "$deb"
