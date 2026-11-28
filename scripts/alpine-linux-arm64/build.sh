#!/usr/bin/env bash
set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo_root=$(cd "$script_dir/../.." && pwd)
cd "$repo_root"
image=${PENUMBRA_ARM64_IMAGE:-penumbra/aarch64-alpine:edge}
docker build --tag "$image" --file "$script_dir/Dockerfile.aarch64-alpine" "$repo_root"

docker run --rm \
    --volume "$repo_root:/workspace" \
    --volume "$repo_root/target/cross:/workspace/target" \
    --workdir /workspace \
    "$image" \
    sh -eu -c '
        cargo zigbuild --workspace --exclude penumbra-comp --target aarch64-unknown-linux-musl --release
        cargo zigbuild --target aarch64-unknown-linux-musl --release -p penumbra-comp --features native-drm
    '

release_dir="$repo_root/target/cross/aarch64-unknown-linux-musl/release"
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

for bin in "${required_bins[@]}"; do
    path="$release_dir/$bin"
    [[ -f "$path" ]] || { echo "Missing binary: $path" >&2; exit 1; }
    if command -v readelf >/dev/null 2>&1; then
        machine=$(readelf -h "$path" | awk -F: '\''/Machine:/ { sub(/^ +/, "", $2); print $2 }'\'')
        [[ "$machine" == "AArch64" ]] || { echo "$path is not an AArch64 ELF (machine: $machine)" >&2; exit 1; }
    fi
done