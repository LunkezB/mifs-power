#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPT_PATH="${SCRIPT_DIR}/$(basename "${BASH_SOURCE[0]}")"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
cd "${REPO_ROOT}"

NO_BUILD=0
PREFIX="/usr/local"

usage() {
    cat <<EOF
Usage: $(basename "${SCRIPT_PATH}") [--no-build] [--prefix /usr/local]

Builds (unless --no-build is set) and installs mifs-powerd, mifs-powerctl,
mifs-power-agent, systemd units, D-Bus policy, Polkit policy, udev hwdb,
and default /etc/mifs-power/config.toml.
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --no-build) NO_BUILD=1; shift ;;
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

if [[ "${NO_BUILD}" -eq 0 ]]; then
    if [[ "${EUID}" -eq 0 && -n "${SUDO_USER:-}" ]]; then
        echo "==> Building release binaries as ${SUDO_USER}..."
        runuser -u "${SUDO_USER}" -- bash -lc 'cd "$1" && cargo build --release' _ "${REPO_ROOT}"
    else
        echo "==> Building release binaries..."
        cargo build --release
    fi
fi

if [[ "${EUID}" -ne 0 ]]; then
    echo "==> Escalating via sudo to install system files..."
    exec sudo --preserve-env=HOME "${SCRIPT_PATH}" --no-build --prefix "${PREFIX}"
fi

echo "==> Installing binaries, units, D-Bus, Polkit, and udev hwdb to ${PREFIX}..."
make install PREFIX="${PREFIX}"

echo "==> Updating udev hwdb and triggering input devices..."
systemd-hwdb update
udevadm trigger /dev/input/event* || true

echo "==> Reloading D-Bus and enabling/restarting mifs-powerd.service..."
systemctl reload dbus.service 2>/dev/null || systemctl reload dbus-broker.service 2>/dev/null || true
systemctl daemon-reload
systemctl enable mifs-powerd.service
systemctl restart mifs-powerd.service

if [[ -n "${SUDO_USER:-}" ]]; then
    TARGET_UID="$(id -u "${SUDO_USER}")"
    RUNTIME_DIR="/run/user/${TARGET_UID}"
    if [[ -S "${RUNTIME_DIR}/bus" ]]; then
        echo "==> Enabling/restarting user mifs-power-agent.service for ${SUDO_USER}..."
        runuser -u "${SUDO_USER}" -- env \
            XDG_RUNTIME_DIR="${RUNTIME_DIR}" \
            DBUS_SESSION_BUS_ADDRESS="unix:path=${RUNTIME_DIR}/bus" \
            systemctl --user daemon-reload
        runuser -u "${SUDO_USER}" -- env \
            XDG_RUNTIME_DIR="${RUNTIME_DIR}" \
            DBUS_SESSION_BUS_ADDRESS="unix:path=${RUNTIME_DIR}/bus" \
            systemctl --user enable mifs-power-agent.service
        runuser -u "${SUDO_USER}" -- env \
            XDG_RUNTIME_DIR="${RUNTIME_DIR}" \
            DBUS_SESSION_BUS_ADDRESS="unix:path=${RUNTIME_DIR}/bus" \
            systemctl --user restart mifs-power-agent.service
    else
        echo "==> Note: run as your user session to enable OSD/tray agent:"
        echo "    systemctl --user daemon-reload && systemctl --user enable --now mifs-power-agent.service"
    fi
fi

echo "==> Done! Run 'mifs-powerctl doctor' and 'mifs-powerctl status' to verify."
