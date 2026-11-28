#!/usr/bin/env bash
set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo_root=$(cd "$script_dir/../.." && pwd)
cd "$repo_root"

single_pkg=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        -p|--pkg)
            single_pkg="${2:?Missing crate name for $1}"
            shift 2
            ;;
        *)
            echo "Unknown argument: $1" >&2
            exit 1
            ;;
    esac
done

image=${PENUMBRA_ARM64_IMAGE:-penumbra/aarch64-alpine:edge}
docker build --tag "$image" --file "$script_dir/Dockerfile.aarch64-alpine" "$repo_root"

if [[ -n "$single_pkg" ]]; then
    if [[ "$single_pkg" == "penumbra-comp" ]]; then
        build_cmd="cargo zigbuild --target aarch64-unknown-linux-musl --release -p penumbra-comp --features native-drm"
    else
        build_cmd="cargo zigbuild --target aarch64-unknown-linux-musl --release -p $single_pkg"
    fi
else
    build_cmd='cargo zigbuild --workspace --exclude penumbra-comp --target aarch64-unknown-linux-musl --release && cargo zigbuild --target aarch64-unknown-linux-musl --release -p penumbra-comp --features native-drm'
fi

docker run --rm \
    --volume "$repo_root:/workspace" \
    --volume "$repo_root/target/cross:/workspace/target" \
    --workdir /workspace \
    "$image" \
    sh -eu -c "$build_cmd"

release_dir="$repo_root/target/cross/aarch64-unknown-linux-musl/release"
if [[ -n "$single_pkg" ]]; then
    required_bins=("$single_pkg")
else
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
    )
fi

for bin in "${required_bins[@]}"; do
    path="$release_dir/$bin"
    [[ -f "$path" ]] || { echo "Missing binary: $path" >&2; exit 1; }
    if command -v readelf >/dev/null 2>&1; then
        machine=$(readelf -h "$path" | awk -F: '/Machine:/ { sub(/^ +/, "", $2); print $2 }')
        [[ "$machine" == "AArch64" ]] || { echo "$path is not an AArch64 ELF (machine: $machine)" >&2; exit 1; }
    fi
done