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
   (`25 W` in `low-power`, `49 W` in `balanced-performance`, `55–75 W` in `performance`), **but**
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
| With `mifs-power` (`follow_mmio`) | 63 W *(75 W default ceiling)* | 55–63 W | **55–63 W** | 3.3–3.73 GHz | **~3,565 / s** | **+53%** |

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
(default `75 W`, safe bounds `[10..=80 W]`). That way MSR never gets stuck at a transiently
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
    `showText`) with automatic fallback to `org.freedesktop.Notifications` reusing `replaces_id`
    (shows clean `{Profile} • Auto` / `{Profile} • Auto • Battery` in `follow_mmio` mode while EC
    ramps MMIO, and exact watts such as `{Profile} • 35 W • Battery` or `{Profile} • 45 W • Cap`
    whenever an explicit MSR cap is active).
  * Provides an optional pure-D-Bus **StatusNotifierItem system tray** (`ksni`, no GTK/Qt) with
    profile selector, MSR PL1 limit presets (`Auto`, `20–75 W`, plus any active custom cap),
    `iGPU Gaming Mode` toggle, `Fan Boost` toggle, live PL1 wattage, and CPU temperature.
* **`mifs-powerctl`** (CLI client):
  * `status [--json]`, `profile <low-power|balanced|balanced-performance|performance|next>`,
    `limit <10..80|auto>`, `gaming <on|off>`, `fan-boost <on|off>`, and `doctor`.

---

## Installation

`mifs-power` is **distribution-agnostic** — its Rust binaries rely only on standard Linux `sysfs`,
`evdev`, `udev`, D-Bus, Polkit, and freedesktop/KDE session interfaces (`systemd` units + `Makefile`
work across Fedora, Arch, Debian/Ubuntu, openSUSE, etc.). Distribution-specific extras are strictly
optional under [`packaging/fedora/`](packaging/fedora/) and [`contrib/`](contrib/).

### Build Prerequisites

* **Fedora:**
  ```bash
  sudo dnf install rust cargo clippy rustfmt pkgconf-pkg-config systemd-devel
  ```
* **Arch Linux:**
  ```bash
  sudo pacman -S rust pkgconf systemd-libs
  ```
* **Debian / Ubuntu:**
  ```bash
  sudo apt install cargo rustc pkg-config libudev-dev
  ```

### Quick Install (`install.sh` / `Makefile`)

```bash
git clone https://github.com/LunkezB/mifs-power.git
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

### Optional Distribution Packaging & Extras

* **Fedora RPM / COPR spec:** [`packaging/fedora/mifs-power.spec`](packaging/fedora/mifs-power.spec)
* **Optional GameMode + Mesa shader cache integration:** [`contrib/gamemode/README.md`](contrib/gamemode/README.md)
* **Optional Fedora TuneD override (full 3-notch KDE slider sync):** [`contrib/fedora-tuned/README.md`](contrib/fedora-tuned/README.md)
* **Optional kernel DKMS fix (`bitland-mifs-wmi` USB-C `performance`):** [`contrib/bitland-mifs-wmi-dkms/README.md`](contrib/bitland-mifs-wmi-dkms/README.md)

---

## Configuration

### System Daemon (`/etc/mifs-power/config.toml`)

```toml
[general]
unclamp_ceiling_w = 75   # Ceiling for follow_mmio unclamping (safe bounds: 10..=80 W)
debounce_ms = 150        # Coalesce rapid Fn+K taps & let EC settle MMIO PL1
fn_k_keycode = "KEY_PERFORMANCE"
enable_pollpri = true
sync_cpu_epp = true                 # Directly manage Turbo Boost (no_turbo=0) & CPU HWP EPP
sync_power_profiles_daemon = false  # Opt-in: see contrib/fedora-tuned/ for safe KDE slider sync
driver_name = "bitland-mifs-wmi"

[ac]
low_power = "follow_mmio"
balanced = "follow_mmio"
balanced_performance = "follow_mmio"
performance = "follow_mmio"

[battery]
# Full Xiaomi/Windows EC parity by default; optionally set integer watt caps (e.g. 20/25/30/35)
low_power = "follow_mmio"
balanced = "follow_mmio"
balanced_performance = "follow_mmio"
performance = "follow_mmio"

[gaming]
cpu_max_perf_pct = 75         # intel_pstate/max_perf_pct in iGPU Gaming Mode (40..=100)
epp = "balance_performance"   # CPU HWP EPP in iGPU Gaming Mode
enable_fan_boost = false      # Optional: also toggle WMI fan_boost with iGPU Gaming Mode
```

Explicit values under `[general]` always override built-in DMI model quirks. Partial `[ac]` and
`[battery]` sections inherit defaults for unspecified profiles. On **Xiaomi Redmi Book Pro 16 2024
(`TM2309`)**, the built-in `[[quirks]]` entry also sets:
* `blocked_profiles = ["balanced"]` — prevents writing WMI `0x00` (which freezes hardware `Fn + K`
  on that EC; override with `blocked_profiles = []` under `[general]` if ever needed).
* `prefer_redmi_wmi_events = true` — if `bitland-mifs-wmi` wins the kernel boot race for WMI event
  GUID `46C93E13-EE9B-4262-8488-563BCA757FEF` (which silently drops Xiaomi's `0x16` `Fn + K`
  events because `bitland_mifs_wmi_notify()` only checks `0x0f`), `mifs-powerd` automatically
  rebinds that event GUID to `redmi-wmi` at startup so `KEY_PERFORMANCE` works on every boot.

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
mifs-powerctl profile low-power
mifs-powerctl profile next
mifs-powerctl limit 45        # Cap MSR PL1 to 45 W (valid: 10..=80 W)
mifs-powerctl limit auto      # Restore AC/Battery policy
mifs-powerctl gaming on       # Shift shared package TDP toward Intel Arc iGPU
mifs-powerctl gaming off      # Restore full 100% CPU boost ceiling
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
* **Direct CPU Turbo, HWP Boost & EPP (`sync_cpu_epp = true`):** `mifs-powerd` directly keeps
  `intel_pstate/no_turbo = 0`, enables `hwp_dynamic_boost = 1` on AC `performance`, and updates
  `energy_performance_preference` (`low-power` → `power`; `balanced` / `balanced-performance` →
  `balance_performance` on AC, `balance_power` on Battery; `performance` → `performance` on AC,
  `balance_performance` on Battery) — distro-agnostic and immune to stale `powersave`
  (`no_turbo=1`) states.
* **iGPU Gaming Mode (`[gaming]`):** Zero-polling toggle in the tray, CLI (`mifs-powerctl gaming
  on|off`), or [`gamemoderun`](contrib/gamemode/README.md). Caps `intel_pstate/max_perf_pct`
  (default `75%`) and applies a calmer HWP EPP (`balance_performance`) so more of the shared
  package TDP (`~55 W` sustained on AC) goes to the integrated Intel Arc GPU in GPU-bound 3D games.
  Cleanly restores `max_perf_pct = 100%` on toggle-off or daemon shutdown.
* **Optional `tuned-ppd` / KDE Power & Battery slider sync (`sync_power_profiles_daemon`):**
  Disabled by default because stock Fedora `tuned` writes `low-power`/`balanced` to
  `/sys/firmware/acpi/platform_profile` during profile transitions (which on stock USB-C kernels
  bounces `performance` back to `low-power` on rollback, and writing `balanced` / WMI `0x00`
  freezes hardware `Fn + K` on TM2309). To safely sync all 3 positions of KDE's built-in Power &
  Battery slider on Fedora, apply the optional TuneD drop-in in
  [`contrib/fedora-tuned/README.md`](contrib/fedora-tuned/README.md) and set
  `sync_power_profiles_daemon = true`.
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
