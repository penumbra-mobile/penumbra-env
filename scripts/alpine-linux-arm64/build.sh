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

release_dir="$repo_root/target/cross/aarch64-unknown-linux-musl/release"

if [[ -f /etc/alpine-release ]] && [[ "$(uname -m)" == "aarch64" ]]; then
    for tool in cargo rustc pkg-config readelf; do
        command -v "$tool" >/dev/null 2>&1 || { echo "Missing required host tool: $tool" >&2; exit 1; }
    done

    rustup target add aarch64-unknown-linux-musl 2>/dev/null || true
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=cc

    if [[ -n "$single_pkg" ]]; then
        if [[ "$single_pkg" == "penumbra-comp" ]]; then
            cargo build --target aarch64-unknown-linux-musl --target-dir "$repo_root/target/cross" --release -p penumbra-comp --features native-drm
        else
            cargo build --target aarch64-unknown-linux-musl --target-dir "$repo_root/target/cross" --release -p "$single_pkg"
        fi
    else
        cargo build --target aarch64-unknown-linux-musl --target-dir "$repo_root/target/cross" --workspace --exclude penumbra-comp --release
        cargo build --target aarch64-unknown-linux-musl --target-dir "$repo_root/target/cross" --release -p penumbra-comp --features native-drm
    fi
else
    command -v docker >/dev/null 2>&1 || { echo "Missing required host tool: docker (install Docker on this x86_64 Alpine host)" >&2; exit 1; }
    if ! docker info >/dev/null 2>&1; then
        echo "Docker daemon is unavailable or the current user cannot access it" >&2
        echo "Start it with 'rc-service docker start'" >&2
        exit 1
    fi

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
fi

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
    penumbra-files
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