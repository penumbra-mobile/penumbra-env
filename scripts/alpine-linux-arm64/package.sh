#!/usr/bin/env bash
set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo_root=$(cd "$script_dir/../.." && pwd)
out_dir=${PENUMBRA_ALPINE_APK_OUTPUT:-$repo_root/target/cross/alpine-apk/aarch64}

for tool in docker readelf; do
    command -v "$tool" >/dev/null 2>&1 || { echo "Missing required host tool: $tool" >&2; exit 1; }
done
if ! docker info >/dev/null 2>&1; then
    echo "Docker daemon is unavailable or inaccessible" >&2
    exit 1
fi

release_dir="$repo_root/target/cross/aarch64-unknown-linux-musl/release"
required_bins=(penumbra-comp penumbra-top-bar penumbra-homescreen penumbra-nav-bar penumbra-settings penumbra-keyboard penumbra-greeter penumbra-shell penumbra-desktop-shell penumbra-calls penumbra-messaging penumbra-contacts penumbra-clock)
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
    --workdir /workspace \
    "$image" \
    sh -eu -c '
        set -e
        if ! command -v abuild >/dev/null 2>&1; then apk add --no-cache abuild sudo; fi
        mkdir -p /root/.abuild /tmp/penumbra-apkbuild
        cp /workspace/scripts/alpine-linux-arm64/APKBUILD /tmp/penumbra-apkbuild/APKBUILD
        cd /tmp/penumbra-apkbuild
        abuild-keygen -a -n >/dev/null 2>&1 || true
        abuild -F -P /output
    '

mapfile -t apks < <(find "$out_dir" -type f -name 'penumbra-*.apk' -print)
[[ ${#apks[@]} -gt 0 ]] || { echo "abuild produced no APK package" >&2; exit 1; }
printf 'Created:\n'
printf '  %s\n' "${apks[@]}"
