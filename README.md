# `mifs-power`

Open-source Linux power, Intel RAPL MSR, OSD, and system tray suite for laptops using the
`bitland-mifs-wmi` kernel driver and Intel Core Ultra / RAPL (primary target:
**Xiaomi Redmi Book Pro 16 2024 / TM2309**, Intel Core Ultra 5 125H).

---

## The Problem: 28 W MSR PL1 Bottleneck & Silent `Fn + K`

On Intel Core Ultra laptops, the effective sustained CPU package power limit is:

```text
Effective PL1 = min(MSR PL1, MMIO PL1)
```

On `bitland-mifs-wmi` laptops like the **Xiaomi Redmi Book Pro 16 2024**:
1. Pressing **`Fn + K`** switches the EC thermal profile and updates `intel-rapl-mmio:0` PL1
   (`25 W` in `low-power`, `49 W` in `balanced-performance`, `55–70 W` in `performance`), **but**
   `intel-rapl:0` (MSR PL1) remains stuck at its default **`28 W`** (`constraint_0_max_power_uw = 28000000`)
   and resets on reboot — silently throttling the CPU to 28 W even in `performance` mode!
2. Pressing **`Fn + K`** emits `KEY_PERFORMANCE` (`0x2bd`) via `Redmibook WMI keys`, which desktop
   environments (KDE Plasma Wayland, GNOME, Hyprland, Sway) do not turn into an OSD popup (and
   the bare `Fn` modifier emits an unmapped PS/2 scancode `atkbd 0xf8`, which `90-mifs-power-fnk.hwdb`
   cleanly maps to `KEY_FN`).
3. Unclamping MSR PL1 while on battery can let the EC pull up to `70 W` (`>90 W` total battery
   draw), so separate AC vs. Battery policies are essential.

### Measured Impact (Xiaomi Redmi Book Pro 16 2024, Core Ultra 5 125H, Fedora 45, Kernel 7.3.8)

#### 40-Second Sustained Multi-Core Benchmark (18 threads, `performance` mode)

| Configuration | MSR PL1 | MMIO PL1 | Effective PL1 | P-Core Clocks | Throughput | Gain |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| Stock Linux (clamped) | 28 W | 55–63 W | **28 W** | 2.3–2.4 GHz | ~2,330 / s | baseline |
| With `mifs-power` (`follow_mmio`) | 63–70 W | 55–63 W | **55–63 W** | 3.3–3.73 GHz | **~3,565 / s** | **+53%** |

#### 50-Second `thermald` / DPTF Interaction Verification (`MSR = 63 W`, `performance`)

| Elapsed | MSR PL1 | MMIO PL1 (EC / DPTF) | P-Core Avg | Pkg Temp | `thermald` Errors |
| :--- | :---: | :---: | :---: | :---: | :---: |
| +0 s | 63 W | 70 W | 4.37 GHz | 75 °C | 0 |
| +10 s | 63 W | 55 W | 4.08 GHz | 100 °C | 0 |
| +30 s | 63 W | 52 W | 3.53 GHz | 101 °C | 0 |
| +45 s | 63 W | 45 W | 3.50 GHz | 95 °C | 0 |
| +50 s | 63 W | 45 W | 3.40 GHz | 93 °C | 0 |
| Cool (+3 s) | 63 W | 45 W | 4.49 GHz | 66 °C | 0 |
| Cool (+10 s) | 63 W | 55 W (recovering) | idle | — | 0 |

Because EC/DPTF dynamically adjusts `MMIO` down to `45 W` under heat and raises it back when cool,
`mifs-power`'s `follow_mmio` mode unclamps MSR to `max(current_mmio_w, unclamp_ceiling_w)`
(default `70 W`, safe bounds `[10..=80 W]`). That way MSR never gets stuck at a transiently
throttled `45 W` value, and `thermald` / EC stay 100% in control with zero fighting.

---

## Architecture

`mifs-power` is a small Rust workspace with strict **zero-polling** design (0% background CPU wakeups
to preserve deep C10 states on battery):

* **`mifs-powerd`** (root `systemd` system service):
  * Dynamically discovers `bitland-mifs-wmi` under `/sys/class/platform-profile/`, `intel-rapl`
    (MSR) & `intel-rapl-mmio` (`package-0`) under `/sys/class/powercap/`, `power_supply`, and
    `coretemp` (with `x86_pkg_temp` fallback).
  * Event-driven synchronization triggers only: daemon startup, `evdev` (`Fn + K`, non-exclusive),
    `udev` (`power_supply` AC ↔ Battery), `logind` (`PrepareForSleep(false)`), optional `POLLPRI`
    on `platform-profile-0/profile`, and System D-Bus RPC.
  * Exposes System D-Bus service `org.mifspower.Daemon` (`/org/mifspower/Daemon`,
    `org.mifspower.Daemon1`) with Polkit authorization (`allow_active=yes`, no password prompts for
    the active local desktop session).
* **`mifs-power-agent`** (unprivileged `systemd --user` service):
  * Subscribes to `StateChanged` signals over System D-Bus.
  * Displays native **KDE Plasma Wayland OSD** (`org.kde.plasmashell` `/org/kde/osdService`
    `showText`) with automatic fallback to `org.freedesktop.Notifications` reusing `replaces_id`.
  * Provides an optional pure-D-Bus **StatusNotifierItem system tray** (`ksni`, no GTK/Qt) with
    profile selector, MSR PL1 limit presets, `Fan Boost` toggle, live PL1 wattage, and CPU
    temperature.
* **`mifs-powerctl`** (CLI client):
  * `status [--json]`, `profile <low-power|balanced|balanced-performance|performance|next>`,
    `limit <10..80|auto>`, `fan-boost <on|off>`, and `doctor`.

---

## Installation

### Prerequisites (Fedora)

```bash
sudo dnf install rust cargo clippy rustfmt pkgconf-pkg-config systemd-devel
```

### Quick Install (`install.sh` / `Makefile`)

```bash
git clone https://github.com/vitaliy/mifs-power.git
cd mifs-power
./packaging/install.sh
```

To uninstall cleanly (preserving `/etc/mifs-power/config.toml`; pass `--purge` to delete config):

```bash
./packaging/uninstall.sh
```

Or via `Makefile` (`PREFIX` and `DESTDIR` supported):

```bash
make build
sudo make install
```

### Fedora RPM / COPR

An RPM spec is provided at [`packaging/fedora/mifs-power.spec`](packaging/fedora/mifs-power.spec).

---

## Configuration

### System Daemon (`/etc/mifs-power/config.toml`)

```toml
[general]
unclamp_ceiling_w = 70   # Ceiling for follow_mmio unclamping (safe bounds: 10..=80 W)
debounce_ms = 150        # Coalesce rapid Fn+K taps & let EC settle MMIO PL1
fn_k_keycode = "KEY_PERFORMANCE"
enable_pollpri = true
driver_name = "bitland-mifs-wmi"

[ac]
low_power = "follow_mmio"
balanced = "follow_mmio"
balanced_performance = "follow_mmio"
performance = "follow_mmio"

[battery]
low_power = 20
balanced = 25
balanced_performance = 30
performance = 35
```

Explicit values under `[general]` always override built-in DMI model quirks. Partial `[ac]` and
`[battery]` sections inherit defaults for unspecified profiles.

### User Agent (`~/.config/mifs-power/agent.toml`)

```toml
osd_enabled = true
tray_enabled = true
fallback_timeout_ms = 2500
```

You can also disable the tray per-invocation with `mifs-power-agent --no-tray` or test the OSD
with `mifs-power-agent --test-osd`.

---

## CLI Usage

```bash
mifs-powerctl status
mifs-powerctl status --json
mifs-powerctl profile balanced
mifs-powerctl profile next
mifs-powerctl limit 45        # Cap MSR PL1 to 45 W (valid: 10..=80 W)
mifs-powerctl limit auto      # Restore AC/Battery policy
mifs-powerctl fan-boost on
mifs-powerctl fan-boost off
mifs-powerctl doctor          # Full sysfs, WMI, hwdb, Secure Boot, thermald & D-Bus diagnostics
```

---

## Compatibility & Known Hardware/Kernel Notes

* **Secure Boot:** `mifs-power` is 100% userspace and writes only standard Linux `powercap` /
  `platform-profile` sysfs attributes — no out-of-tree kernel modules are required.
* **`thermald`:** Full cooperation. `mifs-powerd` never polls or overwrites `intel-rapl-mmio:0` and
  never fights thermal throttling.
* **`tuned` / `tuned-ppd`:** `tuned-ppd` does not touch Intel RAPL MSR/MMIO. When `mifs-powerd`
  writes `low-power` or `balanced` to `platform-profile-0/profile`, `tuned-ppd` mirrors the profile
  automatically; `mifs-powerd` suppresses self-write `POLLPRI` echoes to avoid loops.
* **Upstream `bitland-mifs-wmi` USB-C quirk (Linux ≤ 7.3):**
  In stock kernel `7.3.x`, `bitland_check_performance_capability()` checks for a barrel DC charger
  (`WMI_SYSTEM_AC_CIRCULARHOLE`), causing `sysfs` writes of `balanced-performance` / `performance`
  to return `-EOPNOTSUPP` on USB-C-only models like the Redmi Book Pro 16 2024. Hardware `Fn + K`
  switches the EC directly and `mifs-powerd` unlocks MSR PL1 + shows OSD normally. If you also want
  programmatic `performance` switching from CLI/tray/KDE on USB-C today, see the optional kernel
  patch notes in [`contrib/bitland-mifs-wmi-dkms/README.md`](contrib/bitland-mifs-wmi-dkms/README.md).
* **Full hardware reconnaissance notes:** [`docs/HARDWARE_NOTES.md`](docs/HARDWARE_NOTES.md).

---

## Development

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test
```

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
