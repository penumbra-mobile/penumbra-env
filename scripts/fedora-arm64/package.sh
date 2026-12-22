#!/usr/bin/env bash
set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo_root=$(cd "$script_dir/../.." && pwd)
TARGET=aarch64-unknown-linux-gnu
release_dir="$repo_root/target/cross/$TARGET/release"
out_dir=${PENUMBRA_FEDORA_RPM_OUTPUT:-$repo_root/target/cross/fedora-packages}
single_pkg=""

usage() {
    cat <<'EOF'
Usage: scripts/fedora-arm64/package.sh [-p|--pkg <binary>]

Without -p: build the complete penumbra RPM package.
With -p: build one binary RPM package, for example penumbra-messaging.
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

for tool in rpmbuild readelf; do
    command -v "$tool" >/dev/null 2>&1 || { echo "Missing required host tool: $tool (install rpm-build)" >&2; exit 1; }
done

if [[ -n "$single_pkg" ]]; then
    required_bins=("$single_pkg")
    pkgname="$single_pkg"
    pkgdesc="Penumbra ${single_pkg#penumbra-} application"
else
    required_bins=(penumbra-comp penumbra-top-bar penumbra-homescreen penumbra-nav-bar penumbra-settings penumbra-keyboard penumbra-greeter penumbra-shell penumbra-desktop-shell penumbra-calls penumbra-messaging penumbra-contacts penumbra-clock penumbra-files)
    pkgname=penumbra
    pkgdesc="Penumbra native mobile Wayland desktop environment"
fi

for bin in "${required_bins[@]}"; do
    [[ -f "$release_dir/$bin" ]] || { echo "Missing binary: $release_dir/$bin (run build.sh first)" >&2; exit 1; }
    machine=$(readelf -h "$release_dir/$bin" | awk -F: '/Machine:/ { sub(/^ +/, "", $2); print $2 }')
    [[ "$machine" == "AArch64" ]] || { echo "$release_dir/$bin is not AArch64" >&2; exit 1; }
done

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work"/{BUILD,BUILDROOT,RPMS,SOURCES,SPECS,SRPMS}
mkdir -p "$work/BUILDROOT/$pkgname/usr/local/bin"

if [[ -n "$single_pkg" ]]; then
    install -m0755 "$release_dir/$single_pkg" "$work/BUILDROOT/$pkgname/usr/local/bin/$single_pkg"
    if [[ -f "$repo_root/data/$single_pkg.desktop" ]]; then
        mkdir -p "$work/BUILDROOT/$pkgname/usr/share/applications"
        install -m0644 "$repo_root/data/$single_pkg.desktop" "$work/BUILDROOT/$pkgname/usr/share/applications/"
    fi
    if [[ -f "$repo_root/data/$single_pkg.svg" ]]; then
        mkdir -p "$work/BUILDROOT/$pkgname/usr/share/icons/hicolor/scalable/apps"
        install -m0644 "$repo_root/data/$single_pkg.svg" "$work/BUILDROOT/$pkgname/usr/share/icons/hicolor/scalable/apps/"
    fi
else
    for bin in "${required_bins[@]}"; do
        install -m0755 "$release_dir/$bin" "$work/BUILDROOT/$pkgname/usr/local/bin/$bin"
    done
    for file in penumbra-session penumbra-nested-session penumbra-native-session penumbra-software-session; do
        install -m0755 "$repo_root/scripts/$file" "$work/BUILDROOT/$pkgname/usr/local/bin/$file"
    done
    mkdir -p "$work/BUILDROOT/$pkgname/usr/share/"{wayland-sessions,applications,penumbra/assets,icons/hicolor/scalable/apps,xdg-desktop-portal/portals,dbus-1/services} "$work/BUILDROOT/$pkgname/etc/udev/rules.d"
    install -m0644 "$repo_root/data/penumbra.desktop" "$repo_root/data/penumbra-software.desktop" "$work/BUILDROOT/$pkgname/usr/share/wayland-sessions/"
    for file in penumbra-settings.desktop penumbra-keyboard.desktop penumbra-calls.desktop penumbra-messaging.desktop penumbra-contacts.desktop penumbra-clock.desktop penumbra-files.desktop; do
        install -m0644 "$repo_root/data/$file" "$work/BUILDROOT/$pkgname/usr/share/applications/"
    done
    for file in penumbra-settings.svg penumbra-calls.svg penumbra-messaging.svg penumbra-contacts.svg penumbra-clock.svg penumbra-files.svg; do
        install -m0644 "$repo_root/data/$file" "$work/BUILDROOT/$pkgname/usr/share/icons/hicolor/scalable/apps/"
    done
    install -m0644 "$repo_root/data/penumbra.portal" "$work/BUILDROOT/$pkgname/usr/share/xdg-desktop-portal/portals/penumbra.portal"
    install -m0644 "$repo_root/data/penumbra-portals.conf" "$work/BUILDROOT/$pkgname/usr/share/xdg-desktop-portal/penumbra-portals.conf"
    install -m0644 "$repo_root/data/org.freedesktop.impl.portal.desktop.penumbra.service" "$work/BUILDROOT/$pkgname/usr/share/dbus-1/services/org.freedesktop.impl.portal.desktop.penumbra.service"
    cp -a "$repo_root/assets/." "$work/BUILDROOT/$pkgname/usr/share/penumbra/assets/"
    cat > "$work/BUILDROOT/$pkgname/etc/udev/rules.d/90-backlight.rules" <<'EOF'
ACTION=="add", SUBSYSTEM=="backlight", RUN+="/bin/chgrp video /sys/class/backlight/%k/brightness", RUN+="/bin/chmod 0664 /sys/class/backlight/%k/brightness"
ACTION=="add", SUBSYSTEM=="leds", KERNEL=="*flash*|*torch*", RUN+="/bin/chgrp video /sys/class/leds/%k/brightness", RUN+="/bin/chmod 0664 /sys/class/leds/%k/brightness"
EOF
fi

spec="$work/SPECS/$pkgname.spec"
cat > "$spec" <<EOF
Name:           $pkgname
Version:        0.1.0
Release:        1%{?dist}
Summary:        $pkgdesc
License:        MIT OR Apache-2.0
BuildArch:      aarch64

%description
$pkgdesc

%install
cp -a $work/BUILDROOT/$pkgname/. %{buildroot}/

%files
/usr/local/bin/*
/usr/share/applications/*
/usr/share/icons/hicolor/scalable/apps/*
/usr/share/wayland-sessions/*
/usr/share/penumbra/*
/etc/udev/rules.d/90-backlight.rules

%post
udevadm control --reload-rules >/dev/null 2>&1 || :
udevadm trigger --subsystem-match=backlight >/dev/null 2>&1 || :
udevadm trigger --subsystem-match=leds >/dev/null 2>&1 || :

%changelog
* Sun Nov 30 2025 Penumbra Developers - 0.1.0-1
- Initial packaged release
EOF

mkdir -p "$out_dir"
HOME="$work" rpmbuild --define "_topdir $work" --target aarch64 -bb "$spec"
mapfile -t rpms < <(find "$work/RPMS/aarch64" -type f -name '*.rpm' -print)
[[ ${#rpms[@]} -gt 0 ]] || { echo "rpmbuild produced no RPM package" >&2; exit 1; }
mkdir -p "$out_dir"
cp "${rpms[@]}" "$out_dir/"
printf 'Created:\n'
printf '  %s\n' "$out_dir/${rpms[0]##*/}"
