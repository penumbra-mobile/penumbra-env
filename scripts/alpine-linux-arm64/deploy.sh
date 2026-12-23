#!/usr/bin/env bash
set -euo pipefail

# Penumbra Mobile DE - Optimized Deployment Script
# Automatically deploys cross-compiled ARM64 binaries and assets to target device (e.g. Fairphone 4).

TARGET="aarch64-unknown-linux-musl"
DEVICE_IP="${DEVICE_IP:-172.16.42.1}"
DEVICE_USER="${DEVICE_USER:-user}"
DEVICE_PORT="${DEVICE_PORT:-22}"
SESSION_MODE="${SESSION_MODE:-native}"
BUILD_FIRST=false
DEPLOY_ONLY=true
RESTART_SESSION=true
CHECK_STATUS_ONLY=false
SHOW_LOGS=false
APK_PACKAGE="${APK_PACKAGE:-}"
APK_PUBLIC_KEY="${APK_PUBLIC_KEY:-}"

# Terminal colors
BOLD='\033[1m'
GREEN='\033[0;32m'
BLUE='\033[0;34m'
YELLOW='\033[1;33m'
RED='\033[0;31m'
NC='\033[0m'

log_info() {
    printf "${BLUE}[INFO]${NC} %s\n" "$1"
}

log_success() {
    printf "${GREEN}[✓]${NC} %s\n" "$1"
}

log_warn() {
    printf "${YELLOW}[WARN]${NC} %s\n" "$1"
}

log_error() {
    printf "${RED}[ERROR]${NC} %s\n" "$1" >&2
}

usage() {
    cat <<EOF
${BOLD}Usage:${NC} scripts/alpine-linux-arm64/deploy.sh [OPTIONS]

${BOLD}Options:${NC}
  --build               Build ARM64 alpine binaries before deploying (via Docker).
  --no-build            Skip build; deploy existing pre-built release binaries (default).
  --no-restart          Do not restart the display manager / session after deployment.
  --status              Check connection and running Penumbra status on phone and exit.
  --logs                View the recent session log on the phone.
  --ip <ADDRESS>        Device IP address (default: 172.16.42.1 or \$DEVICE_IP).
  --user <USER>         Remote SSH username (default: user or \$DEVICE_USER).
  --port <PORT>         Remote SSH port (default: 22 or \$DEVICE_PORT).
  --session-mode <MODE> Session mode: native (default) or nested.
  --package <APK>       Install a signed APK package instead of direct binary deployment.
  --apk-key <PUBKEY>    Copy an APK signing public key to /etc/apk/keys before install.
  -h, --help            Show this help message.

${BOLD}Environment Variables:${NC}
  DEVICE_IP             Device IP address (default: 172.16.42.1)
  DEVICE_USER           Device SSH user (default: user)
  DEVICE_PORT           Device SSH port (default: 22)
  SESSION_MODE          Session mode (default: native)

${BOLD}Examples:${NC}
  ./scripts/alpine-linux-arm64/deploy.sh                     # Fast deploy & restart session
  ./scripts/alpine-linux-arm64/deploy.sh --build             # Cross-compile in Docker first, then deploy & restart
  ./scripts/alpine-linux-arm64/deploy.sh --status            # Check phone reachability and running processes
  ./scripts/alpine-linux-arm64/deploy.sh --logs              # Show penumbra session logs on phone
EOF
}

while (($# > 0)); do
    case "$1" in
        --build|-b)
            BUILD_FIRST=true
            DEPLOY_ONLY=false
            ;;
        --no-build|--deploy-only)
            BUILD_FIRST=false
            DEPLOY_ONLY=true
            ;;
        --no-restart|--skip-restart)
            RESTART_SESSION=false
            ;;
        --status)
            CHECK_STATUS_ONLY=true
            ;;
        --logs)
            SHOW_LOGS=true
            ;;
        --ip|--device-ip)
            (($# >= 2)) || { log_error "Missing value for $1"; exit 2; }
            DEVICE_IP="$2"
            shift
            ;;
        --user|--device-user)
            (($# >= 2)) || { log_error "Missing value for $1"; exit 2; }
            DEVICE_USER="$2"
            shift
            ;;
        --port|--device-port)
            (($# >= 2)) || { log_error "Missing value for $1"; exit 2; }
            DEVICE_PORT="$2"
            shift
            ;;
        --session-mode|--mode)
            (($# >= 2)) || { log_error "Missing value for $1"; exit 2; }
            SESSION_MODE="$2"
            shift
            ;;
        --package)
            (($# >= 2)) || { log_error "Missing value for $1"; exit 2; }
            APK_PACKAGE="$2"
            shift
            ;;
        --apk-key)
            (($# >= 2)) || { log_error "Missing value for $1"; exit 2; }
            APK_PUBLIC_KEY="$2"
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            log_error "Unknown option: $1"
            usage >&2
            exit 2
            ;;
    esac
    shift
done

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo_root=$(cd "$script_dir/../.." && pwd)
release_dir="$repo_root/target/cross/$TARGET/release"
staging_dir="penumbra-deploy-$(date +%s)"
remote="${DEVICE_USER}@${DEVICE_IP}"
local_mode=false
if [[ -f /etc/alpine-release ]] && [[ "$(uname -m)" == "aarch64" ]] && [[ "$DEVICE_IP" == "127.0.0.1" || "$DEVICE_IP" == "localhost" || "$DEVICE_IP" == "" ]]; then
    local_mode=true
fi

# Build SSH / SCP command arrays
case "$SESSION_MODE" in
    native|nested) ;;
    *) log_error "Invalid --session-mode: $SESSION_MODE (expected native or nested)"; exit 2 ;;
esac

control_dir=$(mktemp -d)
cleanup() {
    ssh -p "$DEVICE_PORT" -o ControlPath="$control_dir/%C" -O exit "$remote" >/dev/null 2>&1 || true
    rm -rf "$control_dir"
}
trap cleanup EXIT

ssh_cmd=(ssh -p "$DEVICE_PORT" -o ConnectTimeout=5 -o StrictHostKeyChecking=accept-new
    -o ControlMaster=auto -o ControlPath="$control_dir/%C" -o ControlPersist=120)
scp_cmd=(scp -P "$DEVICE_PORT" -o ConnectTimeout=5 -o StrictHostKeyChecking=accept-new
    -o ControlMaster=auto -o ControlPath="$control_dir/%C" -o ControlPersist=120)

# Build ARM64 alpine binaries if requested
if [[ "$BUILD_FIRST" == true ]]; then
    log_info "Cross-compiling ARM64 Alpine release binaries via Docker..."
    "$script_dir/build.sh"
    log_success "ARM64 compilation completed"
fi

# Quick connectivity test
if ! $local_mode; then
    log_info "Testing connectivity to device at ${remote}..."
    if ! "${ssh_cmd[@]}" "$remote" 'true' >/dev/null 2>&1; then
        log_error "Cannot connect to ${remote}. Ensure the phone is connected via USB and SSH is running."
        exit 1
    fi
    log_success "Device reachable at ${DEVICE_IP}"
fi

# Status-only check
if [[ "$CHECK_STATUS_ONLY" == true ]]; then
    log_info "Fetching system and Penumbra status from phone..."
    "${ssh_cmd[@]}" "$remote" bash -s <<'STATUS_SCRIPT'
echo "=== Host Info ==="
uname -a
uptime
echo "=== Display Manager ==="
for svc in gdm tinydm greetd phosh; do
    if command -v systemctl >/dev/null 2>&1 && systemctl is-active "$svc" >/dev/null 2>&1; then
        echo "Active service (systemd): $svc"
    elif command -v rc-service >/dev/null 2>&1 && rc-service "$svc" status >/dev/null 2>&1; then
        echo "Active service (openrc): $svc"
    fi
done
echo "=== Penumbra Processes ==="
pgrep -la penumbra || echo "No penumbra processes running."
echo "=== Power / Battery ==="
if [ -d /sys/class/power_supply/battery ]; then
    capacity=$(cat /sys/class/power_supply/battery/capacity 2>/dev/null || echo "?")
    status=$(cat /sys/class/power_supply/battery/status 2>/dev/null || echo "?")
    echo "Battery: ${capacity}% (${status})"
fi
STATUS_SCRIPT
    exit 0
fi

# Show logs
if [[ "$SHOW_LOGS" == true ]]; then
    log_info "Displaying recent session log..."
    "${ssh_cmd[@]}" "$remote" 'cat /tmp/penumbra-session-*.log 2>/dev/null | tail -n 60 || journalctl -u gdm --lines=50 --no-pager'
    exit 0
fi

if [[ -n "$APK_PACKAGE" ]]; then
    [[ -f "$APK_PACKAGE" ]] || { log_error "APK package not found: $APK_PACKAGE"; exit 1; }
    package_name=$(basename "$APK_PACKAGE")

    if $local_mode; then
        if [[ -n "$APK_PUBLIC_KEY" ]]; then
            [[ -f "$APK_PUBLIC_KEY" ]] || { log_error "APK public key not found: $APK_PUBLIC_KEY"; exit 1; }
            sudo install -d /etc/apk/keys
            sudo install -m0644 "$APK_PUBLIC_KEY" "/etc/apk/keys/$(basename "$APK_PUBLIC_KEY")"
        fi
        log_info "Installing Alpine package locally..."
        sudo apk add --allow-untrusted "$APK_PACKAGE"
    else
        log_info "Preparing package on $remote..."
        "${scp_cmd[@]}" "$APK_PACKAGE" "$remote:/tmp/$package_name"
        if [[ -n "$APK_PUBLIC_KEY" ]]; then
            [[ -f "$APK_PUBLIC_KEY" ]] || { log_error "APK public key not found: $APK_PUBLIC_KEY"; exit 1; }
            key_name=$(basename "$APK_PUBLIC_KEY")
            "${scp_cmd[@]}" "$APK_PUBLIC_KEY" "$remote:/tmp/$key_name"
            "${ssh_cmd[@]}" -t "$remote" "sudo install -d /etc/apk/keys && sudo install -m0644 /tmp/$key_name /etc/apk/keys/$key_name && rm -f /tmp/$key_name"
        fi
        "${ssh_cmd[@]}" -t "$remote" "sudo apk add --allow-untrusted /tmp/$package_name && rm -f /tmp/$package_name"
    fi

    log_success "APK package installed: $package_name"
    exit 0
fi

# Comprehensive list of canonical binaries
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

log_info "Validating release binaries in ${release_dir}..."
for binary in "${required_bins[@]}"; do
    if [[ ! -f "$release_dir/$binary" ]]; then
        log_error "Missing binary: $release_dir/$binary"
        log_error "Run './scripts/alpine-linux-arm64/deploy.sh --build' to compile the binaries first."
        exit 1
    fi
done
log_success "All $((${#required_bins[@]})) release binaries found."

# Create remote staging directory
log_info "Preparing staging directory on device..."
"${ssh_cmd[@]}" "$remote" "mkdir -p '$staging_dir/bin' '$staging_dir/assets'"

# Copy binaries
log_info "Transferring release binaries to phone..."
"${scp_cmd[@]}" "${required_bins[@]/#/$release_dir/}" "$remote:$staging_dir/bin/"
log_success "Binaries transferred."

# Copy session scripts and desktop definitions
log_info "Transferring session scripts, desktop definitions, and icons..."
"${scp_cmd[@]}" \
    "$repo_root/scripts/penumbra-session" \
    "$repo_root/scripts/penumbra-nested-session" \
    "$repo_root/scripts/penumbra-native-session" \
    "$repo_root/scripts/penumbra-software-session" \
    "$repo_root/data/penumbra.desktop" \
    "$repo_root/data/penumbra-software.desktop" \
    "$repo_root/data/penumbra-settings.desktop" \
    "$repo_root/data/penumbra-keyboard.desktop" \
    "$repo_root/data/penumbra-calls.desktop" \
    "$repo_root/data/penumbra-messaging.desktop" \
    "$repo_root/data/penumbra-contacts.desktop" \
    "$repo_root/data/penumbra-clock.desktop" \
    "$repo_root/data/penumbra-files.desktop" \
    "$repo_root/data/penumbra-settings.svg" \
    "$repo_root/data/penumbra-calls.svg" \
    "$repo_root/data/penumbra-messaging.svg" \
    "$repo_root/data/penumbra-contacts.svg" \
    "$repo_root/data/penumbra-clock.svg" \
    "$repo_root/data/penumbra-files.svg" \
    "$repo_root/data/penumbra.portal" \
    "$repo_root/data/penumbra-portals.conf" \
    "$repo_root/data/org.freedesktop.impl.portal.desktop.penumbra.service" \
    "$remote:$staging_dir/"

# Copy assets
if [[ -d "$repo_root/assets" ]]; then
    log_info "Transferring Penumbra assets..."
    "${scp_cmd[@]}" -r "$repo_root/assets/." "$remote:$staging_dir/assets/"
fi
log_success "Assets and configurations staged."

# Installation on device
log_info "Installing binaries and setting permissions on device..."
printf -v remote_env 'SESSION_MODE=%q PENUMBRA_LOGIN_USER=%q STAGING_DIR=%q RESTART_SESSION=%q' \
    "$SESSION_MODE" "$DEVICE_USER" "$staging_dir" "$RESTART_SESSION"

sudo_script='
set -eu

# 1. Install binaries to /usr/local/bin
install -d /usr/local/bin /usr/share/wayland-sessions /usr/share/penumbra/assets /usr/share/applications /usr/share/xdg-desktop-portal/portals /usr/share/dbus-1/services
install -m 0755 "$STAGING_DIR"/bin/* /usr/local/bin/

# 2. Install session wrappers
install -m 0755 "$STAGING_DIR"/penumbra-session /usr/local/bin/penumbra-session
install -m 0755 "$STAGING_DIR"/penumbra-nested-session /usr/local/bin/penumbra-nested-session
install -m 0755 "$STAGING_DIR"/penumbra-native-session /usr/local/bin/penumbra-native-session
install -m 0755 "$STAGING_DIR"/penumbra-software-session /usr/local/bin/penumbra-software-session

# 3. Install desktop entries, icons, and portals
install -m 0644 "$STAGING_DIR"/penumbra.desktop /usr/share/wayland-sessions/penumbra.desktop
install -m 0644 "$STAGING_DIR"/penumbra-software.desktop /usr/share/wayland-sessions/penumbra-software.desktop
sed -i "s|^Exec=.*|Exec=/usr/local/bin/penumbra-${SESSION_MODE}-session|" /usr/share/wayland-sessions/penumbra.desktop
sed -i "s|^TryExec=.*|TryExec=/usr/local/bin/penumbra-${SESSION_MODE}-session|" /usr/share/wayland-sessions/penumbra.desktop
install -m 0644 "$STAGING_DIR"/penumbra-settings.desktop "$STAGING_DIR"/penumbra-keyboard.desktop "$STAGING_DIR"/penumbra-calls.desktop "$STAGING_DIR"/penumbra-messaging.desktop "$STAGING_DIR"/penumbra-contacts.desktop "$STAGING_DIR"/penumbra-clock.desktop "$STAGING_DIR"/penumbra-files.desktop /usr/share/applications/
install -d /usr/share/icons/hicolor/scalable/apps
install -m 0644 "$STAGING_DIR"/penumbra-settings.svg "$STAGING_DIR"/penumbra-calls.svg "$STAGING_DIR"/penumbra-messaging.svg "$STAGING_DIR"/penumbra-contacts.svg "$STAGING_DIR"/penumbra-clock.svg "$STAGING_DIR"/penumbra-files.svg /usr/share/icons/hicolor/scalable/apps/
install -m 0644 "$STAGING_DIR"/penumbra.portal /usr/share/xdg-desktop-portal/portals/penumbra.portal
install -m 0644 "$STAGING_DIR"/penumbra-portals.conf /usr/share/xdg-desktop-portal/penumbra-portals.conf
install -m 0644 "$STAGING_DIR"/org.freedesktop.impl.portal.desktop.penumbra.service /usr/share/dbus-1/services/org.freedesktop.impl.portal.desktop.penumbra.service
gtk-update-icon-cache -f -t /usr/share/icons/hicolor 2>/dev/null || true
pkill -x gnome-calls 2>/dev/null || true

# 4. Install assets and sounds
cp -a "$STAGING_DIR"/assets/. /usr/share/penumbra/assets/
if [ -d "$STAGING_DIR/assets/sounds/penumbra" ]; then
    install -d /usr/share/sounds/penumbra
    cp -a "$STAGING_DIR"/assets/sounds/penumbra/. /usr/share/sounds/penumbra/
fi

# 5. Ensure backlight, torch/flash, and input permissions
mkdir -p /etc/udev/rules.d
cat > /etc/udev/rules.d/90-backlight.rules <<'\''UDEV_BACKLIGHT'\''
ACTION=="add", SUBSYSTEM=="backlight", RUN+="/bin/chgrp video /sys/class/backlight/%k/brightness", RUN+="/bin/chmod 0664 /sys/class/backlight/%k/brightness"
ACTION=="add", SUBSYSTEM=="leds", KERNEL=="*flash*|*torch*", RUN+="/bin/chgrp video /sys/class/leds/%k/brightness", RUN+="/bin/chmod 0664 /sys/class/leds/%k/brightness"
UDEV_BACKLIGHT
udevadm control --reload-rules 2>/dev/null || true
udevadm trigger --subsystem-match=backlight 2>/dev/null || true
udevadm trigger --subsystem-match=leds 2>/dev/null || true
chgrp video /sys/class/backlight/*/brightness 2>/dev/null || true
chmod 0664 /sys/class/backlight/*/brightness 2>/dev/null || true

addgroup "${PENUMBRA_LOGIN_USER}" video 2>/dev/null || usermod -aG video "${PENUMBRA_LOGIN_USER}" 2>/dev/null || true
addgroup "${PENUMBRA_LOGIN_USER}" input 2>/dev/null || usermod -aG input "${PENUMBRA_LOGIN_USER}" 2>/dev/null || true
addgroup "${PENUMBRA_LOGIN_USER}" audio 2>/dev/null || usermod -aG audio "${PENUMBRA_LOGIN_USER}" 2>/dev/null || true

# Ensure local timezone is synchronized (EET/Europe/Bucharest)
timedatectl set-timezone Europe/Bucharest 2>/dev/null || true

gdm_active=false
if (command -v systemctl >/dev/null 2>&1 && systemctl is-active gdm >/dev/null 2>&1) || \
   (command -v rc-service >/dev/null 2>&1 && rc-service gdm status >/dev/null 2>&1) || \
   pgrep -x gdm >/dev/null 2>&1; then
    gdm_active=true
fi

# Ensure greetd user and configuration (skip when GDM is the active display manager)
if [ "$gdm_active" = false ] && id greetd >/dev/null 2>&1; then
    addgroup greetd video 2>/dev/null || usermod -aG video greetd 2>/dev/null || true
    addgroup greetd input 2>/dev/null || usermod -aG input greetd 2>/dev/null || true
    install -d -o greetd -g greetd /var/lib/penumbra-greeter
    mkdir -p /etc/greetd
    cat > /etc/greetd/config.toml <<'GREETD_CONF'
[terminal]
vt = 1

[default_session]
command = "env SLINT_SCALE_FACTOR=2.62 cage -s -d -- /usr/local/bin/penumbra-greeter"
user = "greetd"
GREETD_CONF
    chmod 0644 /etc/greetd/config.toml
fi

# Clean up staging directory
rm -rf "$STAGING_DIR"

# 6. Install core Alpine runtime dependencies
runtime_packages="bash mesa-dri-gallium mesa-egl mesa-gles libseat libinput wayland-libs libxkbcommon fontconfig dbus gtk+3.0"
if [ "$gdm_active" = false ]; then
    runtime_packages="greetd cage $runtime_packages"
fi
if command -v apk >/dev/null 2>&1; then
    apk add --no-cache $runtime_packages 2>/dev/null || apk add --no-cache bash libseat libinput wayland-libs libxkbcommon fontconfig dbus 2>/dev/null || true
fi

# 7. Session restart if requested
if [ "$RESTART_SESSION" = true ]; then
    if command -v systemctl >/dev/null 2>&1 && systemctl is-active greetd >/dev/null 2>&1; then
        echo "[DEVICE] Restarting greetd service..."
        systemctl restart greetd
    elif command -v systemctl >/dev/null 2>&1 && systemctl is-active gdm >/dev/null 2>&1; then
        echo "[DEVICE] Restarting GDM service..."
        systemctl restart gdm
    elif command -v systemctl >/dev/null 2>&1 && systemctl is-active tinydm >/dev/null 2>&1; then
        echo "[DEVICE] Restarting tinydm service..."
        systemctl restart tinydm
    elif command -v rc-service >/dev/null 2>&1 && rc-service gdm status >/dev/null 2>&1; then
        echo "[DEVICE] Restarting GDM service (OpenRC)..."
        rc-service gdm restart
    elif command -v rc-service >/dev/null 2>&1 && rc-service greetd status >/dev/null 2>&1; then
        echo "[DEVICE] Restarting greetd service (OpenRC)..."
        rc-service greetd restart
    elif command -v rc-service >/dev/null 2>&1 && rc-service tinydm status >/dev/null 2>&1; then
        echo "[DEVICE] Restarting tinydm service (OpenRC)..."
        rc-service tinydm restart
    else
        echo "[DEVICE] No standard active display manager detected, killing stale penumbra sessions..."
        pkill -u "${PENUMBRA_LOGIN_USER}" -x penumbra-comp || true
    fi
fi
'

if $local_mode; then
    log_info "Running in local mode, executing installation directly..."
    sudo env $remote_env sh -c "$sudo_script"
else
    "${ssh_cmd[@]}" -t "$remote" "sudo env $remote_env sh -s" <<< "$sudo_script"
fi

log_success "Installation complete!"

# Verify shared libraries
log_info "Verifying shared library resolution on device..."
missing_libs=$("${ssh_cmd[@]}" "$remote" 'ldd /usr/local/bin/penumbra-comp 2>&1' | grep -E 'not found|Error loading shared library' || true)
if [[ -n "$missing_libs" ]]; then
    log_error "penumbra-comp has unresolved shared libraries on the device:"
    echo "$missing_libs" >&2
    exit 3
fi
log_success "All shared libraries resolved cleanly."

# Verify active session
if [[ "$RESTART_SESSION" == true ]]; then
    log_info "Waiting for session to initialize..."
    sleep 3
    active_comp=$("${ssh_cmd[@]}" "$remote" 'pgrep -af penumbra-comp || true')
    if [[ -n "$active_comp" ]]; then
        log_success "Penumbra compositor is running: $active_comp"
        if [[ "$SESSION_MODE" == "native" ]] && ! printf '%s' "$active_comp" | grep -q -- '--native'; then
            log_warn "Native mode was requested, but no penumbra-comp --native process was detected."
        fi
    else
        log_warn "penumbra-comp not immediately found. It may be starting up or GDM is re-authenticating."
        log_info "Check session status with './scripts/alpine-linux-arm64/deploy.sh --status' or './scripts/alpine-linux-arm64/deploy.sh --logs'."
    fi
fi

log_success "Deployment to ${DEVICE_IP} finished successfully!"
