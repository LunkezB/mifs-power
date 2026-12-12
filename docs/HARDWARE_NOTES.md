# Hardware & OS Reconnaissance Notes (`mifs-power`)

**Target device:** Xiaomi Redmi Book Pro 16 2024 (`TM2309`)  
**BIOS / EC:** `RMAMT6B0P0A0A` (`06/04/2024`), BIOS/EC release `1.10`  
**OS / Kernel:** Fedora Linux 45 KDE Plasma (Wayland), `7.3.8-300.fc45.x86_64`  
**Reconnaissance date:** 2026-12-11

---

## 1. System State & Toolchain (Proven Facts)

- **Kernel:** `7.3.8-300.fc45.x86_64`
- **Secure Boot:** `SecureBoot disabled` (`mokutil --sb-state`).
- **Loaded relevant modules:**
  - `bitland_mifs_wmi` (intree, signed by Fedora kernel signing key)
  - `redmi_wmi` (intree — **conflicts with `bitland_mifs_wmi` for event GUID**, see §4)
  - `intel_rapl_msr`, `intel_rapl_common`, `processor_thermal_rapl`, `rapl`
- **Active power/thermal daemons:**
  - `thermald-2.5.13-3.fc45` (`active`)
  - `tuned-2.29.0-1.fc45` (`active`)
  - `tuned-ppd-2.29.0-1.fc45` (`active`)
- **Rust toolchain:** **not installed yet** (`rustc` and `cargo` absent, `~/.cargo` does not exist; `gcc-16.2.1` is installed). Needs `rust`/`cargo` (via `dnf` or `rustup`) before Phase 2.
- **Platform profile sysfs:**
  - `/sys/class/platform-profile/platform-profile-0/` → `name = bitland-mifs-wmi`, `choices = low-power balanced balanced-performance performance`, `profile = performance`
  - **Correction to initial handoff:** Legacy `/sys/firmware/acpi/platform_profile` and `/sys/firmware/acpi/platform_profile_choices` **DO exist** on the live host (created by the kernel platform-profile subsystem, mirroring `platform-profile-0`).
- **Powercap RAPL sysfs (`/sys/class/powercap/`):**
  - `intel-rapl:0` (`name = package-0`, MSR):
    - `constraint_0_name = long_term`, `constraint_0_max_power_uw = 28000000`, `constraint_0_time_window_us = 31981568`, `enabled = 1`
    - Observed live value at start of recon: `63000000` (63 W, carried over from earlier manual session write)
    - `constraint_1_name = short_term` (PL2): `115000000` (115 W), `time_window_us = 2440`
    - `constraint_2_name = peak_power` (PL4): `217000000` (217 W)
  - `intel-rapl-mmio:0` (`name = package-0`, MMIO):
    - `constraint_0_name = long_term`, `constraint_0_max_power_uw = 28000000`, `constraint_0_time_window_us = 31981568`, `enabled = 1`
    - Observed live value on **Battery** (`ADP1/online = 0`, `BAT0 Discharging 96%`) in `performance`: **`70000000` (70 W)** cold → dynamically stepped down to `45000000` (45 W) under load → recovered to `55000000` (55 W) after 5 s cool-down.
    - `constraint_1_power_limit_uw = 115000000` (115 W), `constraint_2_power_limit_uw = 217000000` (217 W).
- **Power supply sysfs (`/sys/class/power_supply/`):**
  - `ADP1` (`type = Mains`, `online = 0` during recon)
  - `BAT0` (`type = Battery`, `status = Discharging`, `capacity = 96`)
  - `ucsi-source-psy-USBC000:001`, `ucsi-source-psy-USBC000:002` (`type = USB`)
- **D-Bus interfaces verified:**
  - `org.kde.plasmashell` → `/org/kde/osdService` → `org.kde.osdService.showText(s, s)` (and `powerProfileChanged(s)`) — **present and accessible**.
  - `org.freedesktop.login1` → `/org/freedesktop/login1` → `org.freedesktop.login1.Manager.PrepareForSleep(b)` — **present**.
- **Temperature / fan telemetry (`hwmon`):**
  - `bitland_mifs` (`hwmon6`) reports `temp1_input = 0`, `fan1_input = 0`, `fan2_input = 0`, `fan3_input = 0` **even at 100 °C CPU load**.
  - `coretemp` (`hwmon7`, `temp1_input` = Package id 0) and `thermal_zone10` (`x86_pkg_temp`) report accurate live package temperatures.
  - **Design implication:** CLI `status` and Phase 3 tray MUST read CPU temperature from `coretemp` (fallback: `x86_pkg_temp`), NOT `bitland_mifs`.

---

## 2. RAPL & Profile Persistence (Observed vs. Pending User-Assisted Tests)

### Observed during recon
- On Battery (`ADP1/online = 0`, even while charger cable was physically connected — USB-C PD not negotiating, `BAT0` discharging `96% → 87%`) while `profile = performance`:
  - `intel-rapl-mmio:0` PL1 was **70 W** cold (higher than the previously seen 55–63 W) and dynamically regulated down to **45 W** under sustained thermal load.
  - Battery draw spiked to **96.4 W** at `+5s` when MSR was 63 W and MMIO was 70 W — confirming that conservative Battery caps in `mifs-power` (`20/25/30/35 W`) are genuinely valuable!
- **Sysfs profile write test (with `ADP1/online = 0`):**
  - `low-power` → **OK** (immediate MMIO read still showed `55 W`; after EC settle it became `25 W` — proves EC updates MMIO asynchronously, validating 100–250 ms debounce!).
  - `balanced` → **OK**.
  - `balanced-performance` → **ERR (`-EOPNOTSUPP` / `-95`)** as predicted by `bitland_check_performance_capability()`.
  - `performance` → **ERR (`-EOPNOTSUPP` / `-95`)**.
- **`s2idle` suspend → resume test:**
  - `intel-rapl:0` (MSR PL1) **survived `s2idle`** at `63000000` (63 W) — though cold reboot resets it to `28000000`, so syncing on both daemon startup and `PrepareForSleep(false)` remains good defense-in-depth.
  - `intel-rapl-mmio:0` settled to `25000000` (25 W) in `low-power`.
- **`tuned-ppd` reaction to `/sys/class/platform-profile/platform-profile-0/profile` writes (Proven!):**
  - Writing `low-power` to `/sys/class/platform-profile/platform-profile-0/profile` triggered `IN_MODIFY` on `/sys/firmware/acpi/platform_profile` without `IN_OPEN`, causing `tuned-ppd` (`23:57:21`) to asynchronously apply `powersave` and write `low-power` back to `platform_profile` (overwriting the `balanced` written immediately afterward!).
  - **Design implication:** `mifs-powerd` must account for `tuned-ppd` reacting to `platform-profile-0` writes (either by coordinating cleanly, or avoiding rapid multi-write races).
- Kernel logs from this boot show **9 repeated failures on resume**:
  ```
  bitland-mifs-wmi B60BFB48-3E5B-49E4-A0E9-8CFFE1B3434B-4: PM: dpm_run_callback(): bitland_mifs_wmi_resume [bitland_mifs_wmi] returns -95
  bitland-mifs-wmi B60BFB48-3E5B-49E4-A0E9-8CFFE1B3434B-4: PM: failed to resume: error -95
  ```
  (`-95` = `-EOPNOTSUPP`, caused by `bitland_check_performance_capability()` — see §4).

- **Sysfs profile write test with live USB-C AC (`ADP1/online = 1`, `BAT0 = Charging 84%`):**
  - Plugging in USB-C AC raised `MMIO PL1` in `low-power` from `25 W` to `45 W` (MSR stayed `63 W`).
  - `balanced-performance` → **ERR (`-EOPNOTSUPP` / `-95`) EVEN ON LIVE USB-C AC!**
  - `performance` → **ERR (`-EOPNOTSUPP` / `-95`) EVEN ON LIVE USB-C AC!**
  - **Root cause proven 100%:** `bitland_check_performance_capability()` in kernel `7.3.8` requires `WMI_FN_SYSTEM_AC_TYPE == WMI_SYSTEM_AC_CIRCULARHOLE (2)`, whereas the USB-C-only Redmi Book Pro 16 2024 reports `WMI_SYSTEM_AC_TYPEC (1)`. Hardware `Fn + K` bypasses the driver and switches the EC directly; `sysfs` can only write `low-power` and `balanced` until upstream `bitland-mifs-wmi.c` is patched.
  - **Major UX/architecture consequence for `mifs-power`:**
    - `mifs-powerd` must cleanly report `-EOPNOTSUPP` when `SetProfile("performance" | "balanced-performance")` is rejected by `bitland-mifs-wmi` (suggesting `Fn + K` as the hardware switch on kernel 7.3.8, while still allowing full MSR PL1 control via `mifs-powerctl limit <W>`!).
    - `mifs-powerctl doctor` should explicitly detect and explain this upstream `bitland-mifs-wmi` USB-C `WMI_SYSTEM_AC_CIRCULARHOLE` quirk!

### Verified in Phase 2/3 live testing
1. **`fan_boost` (`1`/`0`) write test on TM2309:** Verified working — writing `1\n` / `0\n` to `device/fan_boost` toggles full-speed fans immediately (write-only sysfs attribute, tracked in `mifs-powerd`).
2. **Cold AC MMIO ceiling:** Observed `intel-rapl-mmio:0` reaching **`75 W`** cold in `performance` on USB-C AC, hence `DEFAULT_UNCLAMP_CEILING_WATTS = 75`.

---

## 3. Interaction with `thermald` (Proven Facts)

50-second 18-thread FP/ALU stress test in `performance` (Battery, `MSR = 63 W`, `MMIO = 70 W` initial):

| Time | Profile | MSR PL1 | MMIO PL1 | P-core Avg | Pkg Temp | `powerclamp` | Battery Draw |
| --- | --- | --- | --- | --- | --- | --- | --- |
| START | `performance` | 63.0 W | 70.0 W | 4370 MHz | 75.0 °C | 0 | 24.8 W |
| +5 s | `performance` | 63.0 W | 70.0 W | 4166 MHz | 100.0 °C | 0 | 96.4 W |
| +10 s | `performance` | 63.0 W | 55.0 W | 4078 MHz | 100.0 °C | 0 | 91.4 W |
| +20 s | `performance` | 63.0 W | 55.0 W | 3794 MHz | 101.0 °C | 0 | 90.3 W |
| +25 s | `performance` | 63.0 W | 54.0 W | 3683 MHz | 101.0 °C | 0 | 89.0 W |
| +30 s | `performance` | 63.0 W | 52.0 W | 3525 MHz | 101.0 °C | 0 | 86.0 W |
| +35 s | `performance` | 63.0 W | 50.0 W | 3516 MHz | 100.0 °C | 0 | 86.2 W |
| +40 s | `performance` | 63.0 W | 46.0 W | 3443 MHz | 101.0 °C | 0 | 88.6 W |
| +45 s | `performance` | 63.0 W | 45.0 W | 3500 MHz | 95.0 °C | 0 | 83.2 W |
| +50 s | `performance` | 63.0 W | 45.0 W | 3400 MHz | 93.0 °C | 0 | 63.0 W |
| COOL (+3 s) | `performance` | 63.0 W | 45.0 W | 4494 MHz | 66.0 °C | 0 | 32.0 W |
| COOL (+10 s) | `performance` | 63.0 W | 55.0 W | — | — | 0 | — |

- `journalctl -u thermald` produced **zero errors/warnings** during the entire run.
- **`thermald` / DPTF / EC dynamically regulates `intel-rapl-mmio:0` PL1 (`70 → 55 → 54 → 52 → 50 → 46 → 45 → 55 W`) and NEVER touches `intel-rapl:0` (MSR).**
- **CRITICAL ARCHITECTURAL INSIGHT for `follow_mmio`:**
  Because effective PL1 = `min(MSR, MMIO)` and `MMIO` fluctuates dynamically with temperature (`45–70 W`), setting `MSR = current_mmio` when the laptop is hot (`45 W`) would accidentally **pin MSR at 45 W** even after the laptop cools and `MMIO` recovers to `55–70 W`!
  - Therefore, `"follow_mmio"` mode should **unclamp MSR** to `max(current_mmio_w, unclamp_ceiling_w)` (e.g., `70 W`, configurable and clamped to `[10..80 W]`), letting `intel-rapl-mmio:0` (EC + `thermald`/DPTF) govern thermal and profile power dynamically with zero interference.
  - Conversely, explicit watt caps (e.g. Battery `20 / 25 / 30 / 35 W` or manual `mifs-powerctl limit <W>`) write `cap_w` directly to `MSR PL1`, so the hardware enforces `min(MMIO, cap_w)` cleanly without fighting `thermald`.

---

## 4. `bitland-mifs-wmi` & `redmi-wmi` Kernel Driver Analysis (Disassembled from Running `7.3.8-300.fc45`)

Exact behavior verified directly from `/lib/modules/7.3.8-300.fc45.x86_64/kernel/drivers/platform/x86/{bitland-mifs-wmi,redmi-wmi}.ko.xz`:

### 4.1. WMI Event GUID Boot Race (`bitland-mifs-wmi` vs `redmi-wmi`)
- Both `bitland-mifs-wmi` and `redmi-wmi` declare `MODULE_ALIAS("wmi:46C93E13-EE9B-4262-8488-563BCA757FEF")` (with no DMI check in `redmi-wmi`), causing a **boot-time race condition** over event GUID `46C93E13-EE9B-4262-8488-563BCA757FEF-0` (while control GUID `B60BFB48-3E5B-49E4-A0E9-8CFFE1B3434B-4` always binds to `bitland-mifs-wmi`).
- **Disassembly of `bitland_mifs_wmi_notify()` (kernel `7.3.8`) proved why `bitland-mifs-wmi` breaks `Fn + K` on TM2309 when it wins the race:**
  - `bitland_mifs_wmi_notify()` checks `byte[0] == 0x01` and `byte[1] == 0x0f` (`WMI_EVENT_PERFORMANCE_PLAN`) before calling `platform_profile_notify()`.
  - Xiaomi TM2309's EC sends `byte[0] == 0x01`, **`byte[1] == 0x16`** (`0x00011601` / `0x00021601` / `0x00031601`). When `bitland-mifs-wmi` owns `46C93E13-...`, it **silently drops `0x16`** — neither firing `POLLPRI` nor emitting `KEY_PERFORMANCE`!
  - When `redmi-wmi` owns `46C93E13-...`, it decodes `0x16` and emits **`KEY_PERFORMANCE` (`0x2bd`)** on `"Redmibook WMI keys"` for every `Fn + K` tap.
- **Design solution (DMI-gated in `mifs-powerd`):**
  - Built-in TM2309 DMI quirk sets `prefer_redmi_wmi_events = true`. At daemon startup, if `bitland-mifs-wmi` won the race for `46C93E13-...`, `mifs-powerd` automatically unbinds `46C93E13-...` from `bitland-mifs-wmi` and binds it to `redmi-wmi` before opening `evdev`, guaranteeing `KEY_PERFORMANCE` on every boot without affecting non-Xiaomi Bitland laptops.
  - Optional `POLLPRI` on `platform-profile-0/profile` remains enabled as a complementary trigger for non-Xiaomi models or external sysfs writes.

### 4.2. `bitland_check_performance_capability()` Restriction (`-EOPNOTSUPP` / `-95`)
- In `laptop_profile_set()`:
  - `low-power` (0) → WMI `0x02` (`WMI_PP_QUIET`) — always allowed.
  - `balanced` (3) → WMI `0x00` (`WMI_PP_BALANCED`) — always allowed.
  - `balanced-performance` (4) → calls `bitland_check_performance_capability()`, then WMI `0x01` (`WMI_PP_PERFORMANCE`).
  - `performance` (5) → calls `bitland_check_performance_capability()`, then WMI `0x03` (`WMI_PP_FULL_SPEED`).
- `bitland_check_performance_capability()` checks:
  1. `power_supply_is_system_supplied() != 0` (must be on AC — **always returns `-EOPNOTSUPP` on battery**!).
  2. WMI GET `WMI_FN_SYSTEM_AC_TYPE (0x13)` must return `2` (`WMI_SYSTEM_AC_CIRCULARHOLE`; `1` = `WMI_SYSTEM_AC_TYPEC`) — otherwise returns **`-EOPNOTSUPP` (`-95`)**!
- `bitland_mifs_wmi_suspend()` saves the current profile and `bitland_mifs_wmi_resume()` calls `laptop_profile_set(saved_profile)`, which explains the kernel log errors `bitland_mifs_wmi_resume returns -95` on every resume!
- **Design implication:** `mifs-powerd` / `mifs-powerctl` MUST handle `-EOPNOTSUPP` gracefully when setting `balanced-performance` / `performance` via `sysfs` (returning a clear, actionable error explaining the kernel driver's AC/barrel-adapter check, and never crashing).
- **EC Firmware Quirk (Proven Live on TM2309):** Hardware `Fn + K` cycles strictly across 3 EC states (`low-power = 0x02` → `balanced-performance = 0x01` → `performance = 0x03`). Writing the 4th state **`balanced` (`0x00`)** via sysfs (e.g. from `tuned` or `power-profiles-daemon`) leaves the Xiaomi EC in a state where **hardware `Fn + K` stops responding completely** until software writes `low-power` (`0x02`) again!
- **TuneD Rollback Clobber Quirk (Proven Live on Fedora `tuned-2.29.0`):** When switching TuneD from `powersave` to `throughput-performance`, TuneD's `stopping tuning` step first writes the saved `low-power` back to `/sys/firmware/acpi/platform_profile` (succeeding!), and then `throughput-performance` tries to write `performance` (failing with `-EOPNOTSUPP` on stock USB-C kernel!) — bouncing the laptop straight back to `low-power`. Therefore `mifs-powerd` defaults to `sync_cpu_epp = true` (direct `no_turbo=0` + HWP EPP control, 100% distro-agnostic) and `sync_power_profiles_daemon = false` (opt-in after installing the optional `contrib/fedora-tuned/` override).

### 4.3. Sysfs Attributes of `bitland-mifs-wmi`
- `fan_boost` (`--w-------`, write-only): parsed via `kstrtobool` (`0`/`1`, `true`/`false`, `on`/`off`), invokes WMI SET `WMI_FN_MAX_FAN_SWITCH (0x14)` with `0` or `1`. Because it is write-only, `mifs-powerd` must track last-set state (`Option<bool>`).
- `kb_mode` (`-rw-r--r--`): valid strings `off`, `cyclic`, `fixed`, `custom` (currently `off`).
- `gpu_mode` (`-rw-r--r--`): valid strings `hybrid`, `discrete`, `uma` (currently `hybrid`).
- `leds/bitland-mifs-wmi::kbd_backlight`: `brightness` `0..3` (`max_brightness = 3`).

---

## 5. `tuned` & `tuned-ppd` Behavior (Proven Facts)

- `/etc/tuned/ppd.conf` has `default=balanced`, `battery_detection=true`, `sysfs_acpi_monitor=true`.
- Active state: `active_profile = throughput-performance`, `ppd_base_profile = performance`, `profile_mode = manual`.
- `tuned-ppd` (`/usr/lib/python3.15/site-packages/tuned/ppd/controller.py`):
  - Watches `/sys/firmware/acpi/platform_profile` via `pyinotify` (`IN_MODIFY` only when not opened by userspace, i.e., kernel notifications). Does NOT watch `/sys/class/platform-profile/platform-profile-0/profile` directly, though both mirror the same kernel attribute.
  - Maps only `low-power`, `quiet`, `balanced`, `performance` (ignores `balanced-performance`).
  - On UPower `OnBattery` change, calls `switch_profile(self._active_profile)`, which re-applies the TuneD profile (`throughput-performance` / `balanced` / `balanced-battery` / `powersave`).
- `tuned` profiles (`throughput-performance`, `balanced`, `powersave`) write `platform_profile` via `/sys/firmware/acpi/platform_profile` (failed at boot with `[Errno 95] Operation not supported` when trying to set `performance`!) and adjust `energy_performance_preference` / `energy_perf_bias` / `sysctl`.
- **Neither `tuned` nor `tuned-ppd` touches `/sys/class/powercap/intel-rapl*` (MSR or MMIO) at all.**
- **Watch out for AC↔Battery race:** When AC is plugged/unplugged, `tuned-ppd` re-applies its active profile (which writes `platform_profile`!). If `tuned-ppd` is set to `balanced` while the user pressed `Fn + K` to `performance`, plugging/unplugging AC will cause `tuned-ppd` to overwrite `platform_profile` back to `balanced`! Phase 3 (or Phase 2 optional hook) can coordinate with `tuned-ppd` or document this clearly.

---

## 6. `Fn` Modifier vs `Fn + K` Input Events (Verified Live!)

- **DMI modalias:**
  ```
  dmi:bvnXIAOMI:bvrRMAMT6B0P0A0A:bd06/04/2024:br1.10:efr1.10:svnXIAOMI:pnRedmiBookPro162024:pvr:rvnXIAOMI:rnTM2309:rvrV24C1:cvnXIAOMI:ct10:cvr:skuTM2309-54230:pfaMiLaptop:
  ```
- **Bare `Fn` modifier (`input3` / `AT Translated Set 2 keyboard`):**
  - Emits AT translated set 2 scancode `0xf8` (`setkeycodes e078`) on **every** `Fn` press/release (including `Fn + Volume`, `Fn + Brightness`, etc.).
  - Mapping `KEYBOARD_KEY_f8=fn` in `data/90-mifs-power-fnk.hwdb` silences `atkbd Unknown key pressed (code 0xf8)` in `dmesg` without interfering with KDE Plasma or triggering profile updates.
- **Actual `Fn + K` performance toggle (`Redmibook WMI keys` / `redmi_wmi`):**
  - Emits **`KEY_PERFORMANCE` (`0x2bd` / `701`)** on **every** `Fn + K` press (including rapid repeated `K` taps while holding `Fn`!), with WMI scancodes:
    - `0x00021601` (`136705`) → `low-power`
    - `0x00011601` (`71169`) → `balanced-performance`
    - `0x00031601` (`202241`) → `performance`
  - `/sys/class/platform-profile/platform-profile-0/profile` is already updated synchronously by the time `KEY_PERFORMANCE` arrives.
  - Therefore `mifs-powerd` listens strictly to `KEY_PERFORMANCE` (`fn_k_keycode = "KEY_PERFORMANCE"`, `debounce_ms = 150`) on devices advertising `KEY_PERFORMANCE` (`Redmibook WMI keys`).
- **Shipped `data/90-mifs-power-fnk.hwdb`:**
  ```hwdb
  evdev:atkbd:dmi:bvn*:bvr*:bd*:svnXIAOMI:pnRedmiBookPro162024:*
   KEYBOARD_KEY_f8=fn
  ```
