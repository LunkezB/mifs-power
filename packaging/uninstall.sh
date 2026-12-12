#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPT_PATH="${SCRIPT_DIR}/$(basename "${BASH_SOURCE[0]}")"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
cd "${REPO_ROOT}"

PURGE=0
PREFIX="/usr/local"

usage() {
    cat <<EOF
Usage: $(basename "${SCRIPT_PATH}") [--purge] [--prefix /usr/local]

Cleanly stops and removes mifs-power services, binaries, D-Bus/Polkit/hwdb rules.
Pass --purge to also remove /etc/mifs-power/config.toml.
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --purge) PURGE=1; shift ;;
        --prefix)
            if [[ $# -lt 2 || -z "$2" || "$2" == -* ]]; then
                echo "Missing or invalid value for --prefix" >&2
                usage
                exit 1
            fi
            PREFIX="$2"
            shift 2
            ;;
        -h|--help) usage; exit 0 ;;
        *) echo "Unknown argument: $1" >&2; usage; exit 1 ;;
    esac
done

if [[ "${EUID}" -ne 0 ]]; then
    args=(--prefix "${PREFIX}")
    if [[ "${PURGE}" -eq 1 ]]; then
        args+=(--purge)
    fi
    exec sudo "${SCRIPT_PATH}" "${args[@]}"
fi

if [[ -n "${SUDO_USER:-}" ]]; then
    TARGET_UID="$(id -u "${SUDO_USER}")"
    RUNTIME_DIR="/run/user/${TARGET_UID}"
    if [[ -S "${RUNTIME_DIR}/bus" ]]; then
        echo "==> Stopping user mifs-power-agent.service for ${SUDO_USER}..."
        runuser -u "${SUDO_USER}" -- env \
            XDG_RUNTIME_DIR="${RUNTIME_DIR}" \
            DBUS_SESSION_BUS_ADDRESS="unix:path=${RUNTIME_DIR}/bus" \
            systemctl --user disable --now mifs-power-agent.service || true
    fi
fi

echo "==> Stopping and disabling mifs-powerd.service..."
systemctl disable --now mifs-powerd.service 2>/dev/null || true

echo "==> Removing installed files..."
make uninstall PREFIX="${PREFIX}" PURGE="${PURGE}"

echo "==> Reloading systemd, D-Bus, and udev hwdb..."
systemctl daemon-reload
if [[ -n "${SUDO_USER:-}" ]]; then
    TARGET_UID="$(id -u "${SUDO_USER}")"
    RUNTIME_DIR="/run/user/${TARGET_UID}"
    if [[ -S "${RUNTIME_DIR}/bus" ]]; then
        runuser -u "${SUDO_USER}" -- env \
            XDG_RUNTIME_DIR="${RUNTIME_DIR}" \
            DBUS_SESSION_BUS_ADDRESS="unix:path=${RUNTIME_DIR}/bus" \
            systemctl --user daemon-reload || true
    fi
fi
systemctl reload dbus.service 2>/dev/null || systemctl reload dbus-broker.service 2>/dev/null || true
systemd-hwdb update
udevadm trigger /dev/input/event* || true

echo "==> mifs-power cleanly uninstalled."
