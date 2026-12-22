#!/usr/bin/env bash
set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo_root=$(cd "$script_dir/../.." && pwd)
out_dir=${PENUMBRA_ALPINE_APK_OUTPUT:-$repo_root/target/cross/alpine-apk/aarch64}
single_pkg=""

usage() {
    cat <<EOF
Usage: scripts/alpine-linux-arm64/package.sh [-p|--pkg <crate-or-binary>]

Without -p: build the complete penumbra APK.
With -p: build one application APK, for example penumbra-messaging.
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        -p|--pkg)
            [[ $# -ge 2 ]] || { echo "Missing crate name for $1" >&2; exit 2; }
            single_pkg="$2"
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "Unknown argument: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

for tool in docker readelf; do
    command -v "$tool" >/dev/null 2>&1 || { echo "Missing required host tool: $tool" >&2; exit 1; }
done
if ! docker info >/dev/null 2>&1; then
    echo "Docker daemon is unavailable or inaccessible" >&2
    exit 1
fi

release_dir="$repo_root/target/cross/aarch64-unknown-linux-musl/release"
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

mkdir -p "$out_dir"
image=${PENUMBRA_ARM64_IMAGE:-penumbra/aarch64-alpine:edge}
docker build --tag "$image" --file "$script_dir/Dockerfile.aarch64-alpine" "$repo_root"

docker run --rm \
    --volume "$repo_root:/workspace" \
    --volume "$out_dir:/output" \
    --env "PENUMBRA_SINGLE_PKG=$single_pkg" \
    --workdir /workspace \
    "$image" \
    sh -eu -c '
        set -e
        if ! command -v abuild >/dev/null 2>&1; then apk add --no-cache abuild sudo; fi
        mkdir -p /root/.abuild /tmp/penumbra-apkbuild
        if [ -n "$PENUMBRA_SINGLE_PKG" ]; then
            cat > /tmp/penumbra-apkbuild/APKBUILD <<EOF
pkgname=$PENUMBRA_SINGLE_PKG
pkgver=0.1.0
pkgrel=1
pkgdesc="Penumbra $PENUMBRA_SINGLE_PKG application"
arch="aarch64"
license="MIT OR Apache-2.0"
depends="fontconfig freetype dbus"
options="!check !strip !docs !fhs"
package() {
    install -d "\$pkgdir"/usr/local/bin
    install -m0755 /workspace/target/cross/aarch64-unknown-linux-musl/release/$PENUMBRA_SINGLE_PKG "\$pkgdir"/usr/local/bin/$PENUMBRA_SINGLE_PKG
    if [ -f /workspace/data/$PENUMBRA_SINGLE_PKG.desktop ]; then
        install -d "\$pkgdir"/usr/share/applications
        install -m0644 /workspace/data/$PENUMBRA_SINGLE_PKG.desktop "\$pkgdir"/usr/share/applications/
    fi
    if [ -f /workspace/data/$PENUMBRA_SINGLE_PKG.svg ]; then
        install -d "\$pkgdir"/usr/share/icons/hicolor/scalable/apps
        install -m0644 /workspace/data/$PENUMBRA_SINGLE_PKG.svg "\$pkgdir"/usr/share/icons/hicolor/scalable/apps/
    fi
}
EOF
        else
            cp /workspace/scripts/alpine-linux-arm64/APKBUILD /tmp/penumbra-apkbuild/APKBUILD
        fi
        cd /tmp/penumbra-apkbuild
        abuild-keygen -a -n >/dev/null 2>&1 || true
        cp ~/.abuild/*.rsa.pub /etc/apk/keys/
        CARCH=aarch64 abuild -r -F -P /output
    '

mapfile -t apks < <(find "$out_dir" -type f -name 'penumbra-*.apk' -print)
[[ ${#apks[@]} -gt 0 ]] || { echo "abuild produced no APK package" >&2; exit 1; }
printf 'Created:\n'
printf '  %s\n' "${apks[@]}"
