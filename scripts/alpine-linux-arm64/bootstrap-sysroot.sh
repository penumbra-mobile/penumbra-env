#!/usr/bin/env bash
set -euo pipefail

sysroot=${PENUMBRA_ALPINE_ARM64_SYSROOT:-/usr/local/aarch64-sysroot}
mirror=${ALPINE_MIRROR:-https://dl-cdn.alpinelinux.org/alpine}
release=${ALPINE_RELEASE:-edge}

for tool in apk tar; do
    command -v "$tool" >/dev/null 2>&1 || { echo "Missing required tool: $tool" >&2; exit 1; }
done

mkdir -p "$sysroot"
mkdir -p "$sysroot/etc/apk"
cp -a /etc/apk/keys "$sysroot/etc/apk/" 2>/dev/null || true
printf '%s\n%s\n' "$mirror/$release/main" "$mirror/$release/community" > "$sysroot/etc/apk/repositories"

apk --root "$sysroot" \
    --keys-dir /etc/apk/keys \
    --arch aarch64 \
    --initdb \
    --no-cache \
    --no-scripts \
    --allow-untrusted \
    add \
    musl-dev linux-headers build-base \
    eudev-dev elogind-dev libdrm-dev libinput-dev libseat-dev \
    libxkbcommon-dev wayland-dev fontconfig-dev freetype-dev dbus-dev \
    openssl-dev sqlite-dev zlib-dev mesa-dev mesa-egl mesa-gbm mesa-gles

for library in gbm seat input drm udev; do
    soname=$(find "$sysroot/usr/lib" -maxdepth 1 -name "lib${library}.so.*" -print -quit 2>/dev/null || true)
    if [[ -n "$soname" ]]; then
        ln -sf "${soname##*/}" "$sysroot/usr/lib/lib${library}.so"
    fi
done

mkdir -p /usr/local/lib /usr/local/include
cp -a "$sysroot/usr/lib/." /usr/local/lib/
cp -a "$sysroot/usr/include/." /usr/local/include/

printf 'Native ARM64 sysroot ready at %s\n' "$sysroot"