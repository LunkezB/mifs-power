use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use mifs_common::{
    validate_watts, MifsError, Profile, Result, MAX_CPU_MAX_PERF_PCT, MIN_CPU_MAX_PERF_PCT,
};

/// Hardware interface to `/sys/class/platform-profile/*` and WMI device attributes.
pub trait ProfileBackend: Send + Sync {
    fn driver_name(&self) -> &str;
    fn profile_path(&self) -> Option<&Path>;
    fn read_profile(&self) -> Result<Profile>;
    fn read_choices(&self) -> Result<Vec<Profile>>;
    fn write_profile(&self, profile: Profile) -> Result<()>;
    fn supports_fan_boost(&self) -> bool;
    fn set_fan_boost(&self, enabled: bool) -> Result<()>;
}

/// Hardware interface to `/sys/class/powercap/intel-rapl*` (MSR and MMIO package-0).
pub trait RaplBackend: Send + Sync {
    fn read_msr_pl1_watts(&self) -> Result<u32>;
    fn read_mmio_pl1_watts(&self) -> Result<u32>;
    fn write_msr_pl1_watts(&self, watts: u32) -> Result<()>;
}

/// Hardware interface to `/sys/class/power_supply/*` (AC / Battery detection).
pub trait PowerSupplyBackend: Send + Sync {
    fn is_ac_online(&self) -> Result<bool>;
}

/// Hardware interface to CPU package temperature (`coretemp` / `x86_pkg_temp`).
pub trait ThermalBackend: Send + Sync {
    fn read_cpu_temp_mc(&self) -> Option<i32>;
}

/// Parameters for best-effort CPU turbo, `max_perf_pct`, `hwp_dynamic_boost`, and HWP EPP tuning.
#[derive(Debug, Clone, Copy)]
pub struct CpuTuningOptions<'a> {
    pub profile: Profile,
    pub ac_online: bool,
    pub igpu_gaming: bool,
    pub gaming_cpu_max_perf_pct: u8,
    pub gaming_epp: &'a str,
}

/// Best-effort CPU turbo boost, `max_perf_pct`, `hwp_dynamic_boost`, governor, and HWP EPP
/// synchronization with the active hardware profile, AC/Battery state, and iGPU Gaming Mode.
///
/// - Always ensures `intel_pstate/no_turbo = 0` so a stale power-saver state from another daemon
///   never leaves Turbo Boost disabled.
/// - In `igpu_gaming` mode, sets `intel_pstate/max_perf_pct` to `gaming_cpu_max_perf_pct` (40..=100),
///   disables `hwp_dynamic_boost` (0), and applies `gaming_epp` so more package TDP goes to Intel Arc.
/// - Outside `igpu_gaming` mode, restores `intel_pstate/max_perf_pct = 100` and enables
///   `hwp_dynamic_boost = 1` on AC `Performance` (0 otherwise).
pub fn apply_cpu_epp_tuning(sysfs_root: &Path, opts: CpuTuningOptions<'_>) {
    let pstate_dir = sysfs_root.join("devices/system/cpu/intel_pstate");
    let no_turbo_path = pstate_dir.join("no_turbo");
    if no_turbo_path.exists() {
        let _ = fs::write(&no_turbo_path, "0\n");
    }

    let min_perf_path = pstate_dir.join("min_perf_pct");
    let max_perf_path = pstate_dir.join("max_perf_pct");
    if max_perf_path.exists() {
        let pct = if opts.igpu_gaming {
            // TuneD's `throughput-performance` sets `min_perf_pct = 100`, which causes the kernel
            // (`intel_pstate`) to clamp `max_perf_pct = max(min_perf_pct, val)` back to 100.
            // Lower `min_perf_pct` first so the CPU can actually cap and downclock for Intel Arc.
            if min_perf_path.exists() {
                if let Err(err) = fs::write(&min_perf_path, "0\n") {
                    tracing::warn!(error = %err, "failed to lower intel_pstate/min_perf_pct");
                }
            }
            opts.gaming_cpu_max_perf_pct
                .clamp(MIN_CPU_MAX_PERF_PCT, MAX_CPU_MAX_PERF_PCT)
        } else {
            MAX_CPU_MAX_PERF_PCT
        };
        if let Err(err) = fs::write(&max_perf_path, format!("{pct}\n")) {
            tracing::warn!(pct, error = %err, "failed to write intel_pstate/max_perf_pct");
        }
    }

    let hwp_boost_path = pstate_dir.join("hwp_dynamic_boost");
    if hwp_boost_path.exists() {
        let val = if opts.ac_online && opts.profile == Profile::Performance && !opts.igpu_gaming {
            "1\n"
        } else {
            "0\n"
        };
        let _ = fs::write(&hwp_boost_path, val);
    }

    let target_epp_owned: String;
    let target_epp: &str = if opts.igpu_gaming {
        target_epp_owned = format!("{}\n", opts.gaming_epp.trim());
        &target_epp_owned
    } else {
        match (opts.profile, opts.ac_online) {
            (Profile::LowPower, _) => "power\n",
            (Profile::Balanced | Profile::BalancedPerformance, true)
            | (Profile::Performance, false) => "balance_performance\n",
            (Profile::Balanced | Profile::BalancedPerformance, false) => "balance_power\n",
            (Profile::Performance, true) => "performance\n",
        }
    };

    let cpufreq_dir = sysfs_root.join("devices/system/cpu/cpufreq");
    if let Ok(entries) = fs::read_dir(&cpufreq_dir) {
        for entry in entries.flatten() {
            let dir = entry.path();
            // On intel_pstate active mode, `scaling_governor = performance` locks EPP and returns
            // EBUSY if we try to write non-performance EPP; switch governor to `powersave` first.
            let gov_path = dir.join("scaling_governor");
            if gov_path.exists() {
                if let Ok(gov) = fs::read_to_string(&gov_path) {
                    if gov.trim() == "performance" && target_epp != "performance\n" {
                        let _ = fs::write(&gov_path, "powersave\n");
                    }
                }
            }
            let epp_path = dir.join("energy_performance_preference");
            if epp_path.exists() {
                let _ = fs::write(&epp_path, target_epp);
            }
        }
    }
}

/// Restores `intel_pstate/max_perf_pct = 100` (e.g. on clean daemon shutdown if iGPU Gaming was on).
pub fn restore_cpu_max_perf(sysfs_root: &Path) {
    let max_perf_path = sysfs_root.join("devices/system/cpu/intel_pstate/max_perf_pct");
    if max_perf_path.exists() {
        let _ = fs::write(&max_perf_path, format!("{MAX_CPU_MAX_PERF_PCT}\n"));
    }
}

const WMI_EVENT_GUID_PREFIX: &str = "46C93E13-EE9B-4262-8488-563BCA757FEF";

/// Rebinds WMI event GUID `46C93E13-EE9B-4262-8488-563BCA757FEF-*` from `bitland-mifs-wmi` to
/// `redmi-wmi` if `bitland-mifs-wmi` won the kernel boot race.
///
/// On Xiaomi Redmi Book Pro 16 2024 (`TM2309`), `Fn + K` emits WMI event ID `0x16`, which
/// `bitland_mifs_wmi_notify()` silently drops (it expects `0x0f`), whereas `redmi-wmi` translates
/// `0x16` into `KEY_PERFORMANCE` on `"Redmibook WMI keys"`. Control GUID `B60BFB48-...` remains
/// bound to `bitland-mifs-wmi` (`platform-profile-0`, `fan_boost`, `kbd_backlight`).
///
/// Returns `true` if a live rebind was performed so the caller can wait briefly for the new evdev
/// node to appear.
pub fn ensure_redmi_wmi_event_binding(sysfs_root: &Path) -> bool {
    let bitland_dir = sysfs_root.join("bus/wmi/drivers/bitland-mifs-wmi");
    let redmi_dir = sysfs_root.join("bus/wmi/drivers/redmi-wmi");
    let unbind_path = bitland_dir.join("unbind");
    let bind_path = redmi_dir.join("bind");

    if !unbind_path.exists() || !bind_path.exists() {
        return false;
    }

    let Ok(entries) = fs::read_dir(&bitland_dir) else {
        return false;
    };

    let mut rebound = false;
    for entry in entries.flatten() {
        let Some(dev_name) = entry.file_name().to_str().map(String::from) else {
            continue;
        };
        if !dev_name.starts_with(WMI_EVENT_GUID_PREFIX) {
            continue;
        }
        tracing::info!(
            device = %dev_name,
            "bitland-mifs-wmi won WMI event boot race; rebinding event GUID to redmi-wmi for Fn+K KEY_PERFORMANCE"
        );
        if let Err(err) = fs::write(&unbind_path, format!("{dev_name}\n")) {
            tracing::warn!(
                device = %dev_name,
                error = %err,
                "failed to unbind WMI event device from bitland-mifs-wmi"
            );
            continue;
        }
        if let Err(err) = fs::write(&bind_path, format!("{dev_name}\n")) {
            tracing::warn!(
                device = %dev_name,
                error = %err,
                "failed to bind WMI event device to redmi-wmi"
            );
            continue;
        }
        rebound = true;
    }
    rebound
}

/// Reads `(product_name, board_name)` from `<sysfs_root>/class/dmi/id/`.
pub fn read_dmi_ids(sysfs_root: &Path) -> (String, String) {
    let dmi_dir = sysfs_root.join("class/dmi/id");
    let product = fs::read_to_string(dmi_dir.join("product_name"))
        .map_or_else(|_| String::new(), |s| s.trim().to_string());
    let board = fs::read_to_string(dmi_dir.join("board_name"))
        .map_or_else(|_| String::new(), |s| s.trim().to_string());
    (product, board)
}

#[derive(Debug, Clone)]
pub struct SysfsProfileBackend {
    driver_name: String,
    profile_dir: PathBuf,
    profile_file: PathBuf,
    choices_file: PathBuf,
    fan_boost_file: Option<PathBuf>,
}

impl SysfsProfileBackend {
    /// Dynamically discovers `/sys/class/platform-profile/platform-profile-*` whose `name`
    /// matches `expected_driver` (e.g. `"bitland-mifs-wmi"`).
    pub fn discover(sysfs_root: &Path, expected_driver: &str) -> Result<Self> {
        let class_dir = sysfs_root.join("class/platform-profile");
        let entries = fs::read_dir(&class_dir).map_err(|e| {
            MifsError::HardwareNotFound(format!("cannot read {}: {e}", class_dir.display()))
        })?;

        let mut dirs: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        dirs.sort();

        for dir in dirs {
            let name_path = dir.join("name");
            let Ok(name) = fs::read_to_string(&name_path) else {
                continue;
            };
            if name.trim() == expected_driver {
                let profile_file = dir.join("profile");
                let choices_file = dir.join("choices");
                let fan_boost_candidate = dir.join("device/fan_boost");
                let fan_boost_file = if fan_boost_candidate.exists() {
                    Some(fan_boost_candidate)
                } else {
                    None
                };
                return Ok(Self {
                    driver_name: expected_driver.to_string(),
                    profile_dir: dir,
                    profile_file,
                    choices_file,
                    fan_boost_file,
                });
            }
        }

        Err(MifsError::HardwareNotFound(format!(
            "platform-profile with name '{expected_driver}' not found under {}",
            class_dir.display()
        )))
    }

    pub fn profile_dir(&self) -> &Path {
        &self.profile_dir
    }
}

impl ProfileBackend for SysfsProfileBackend {
    fn driver_name(&self) -> &str {
        &self.driver_name
    }

    fn profile_path(&self) -> Option<&Path> {
        Some(&self.profile_file)
    }

    fn read_profile(&self) -> Result<Profile> {
        let raw = fs::read_to_string(&self.profile_file)?;
        Profile::from_str(raw.trim())
    }

    fn read_choices(&self) -> Result<Vec<Profile>> {
        let raw = fs::read_to_string(&self.choices_file)?;
        let mut out = Vec::new();
        for tok in raw.split_whitespace() {
            if let Ok(p) = Profile::from_str(tok) {
                out.push(p);
            }
        }
        Ok(out)
    }

    fn write_profile(&self, profile: Profile) -> Result<()> {
        let payload = format!("{}\n", profile.as_sysfs_str());
        match fs::write(&self.profile_file, payload) {
            Ok(()) => Ok(()),
            Err(err) if err.raw_os_error() == Some(libc::EOPNOTSUPP) => {
                Err(MifsError::ProfileRejectedByDriver {
                    profile: profile.as_sysfs_str().to_string(),
                    reason: format!(
                        "kernel driver '{}' returned EOPNOTSUPP (e.g. battery mode or USB-C \
                         WMI_SYSTEM_AC_CIRCULARHOLE check); use hardware Fn+K to switch EC \
                         profile or 'mifs-powerctl limit <watts>' to control MSR PL1",
                        self.driver_name
                    ),
                })
            }
            Err(err) => Err(MifsError::Io(err)),
        }
    }

    fn supports_fan_boost(&self) -> bool {
        self.fan_boost_file.is_some()
    }

    fn set_fan_boost(&self, enabled: bool) -> Result<()> {
        let Some(ref path) = self.fan_boost_file else {
            return Err(MifsError::Unsupported(
                "fan_boost attribute not exposed by WMI device".to_string(),
            ));
        };
        let payload = if enabled { "1\n" } else { "0\n" };
        fs::write(path, payload).map_err(map_fan_boost_write_err)
    }
}

fn map_fan_boost_write_err(err: std::io::Error) -> MifsError {
    if err.raw_os_error() == Some(libc::EOPNOTSUPP) {
        MifsError::Unsupported("fan_boost rejected by kernel driver (EOPNOTSUPP)".into())
    } else {
        MifsError::Io(err)
    }
}

#[derive(Debug, Clone)]
pub struct SysfsRaplBackend {
    msr_pl1_file: PathBuf,
    mmio_pl1_file: PathBuf,
}

impl SysfsRaplBackend {
    /// Dynamically discovers `intel-rapl:*` (MSR) and `intel-rapl-mmio:*` (MMIO)
    /// `package-0` domains under `<sysfs_root>/class/powercap/`.
    pub fn discover(sysfs_root: &Path) -> Result<Self> {
        let powercap_dir = sysfs_root.join("class/powercap");
        let entries = fs::read_dir(&powercap_dir).map_err(|e| {
            MifsError::HardwareNotFound(format!("cannot read {}: {e}", powercap_dir.display()))
        })?;

        let mut dirs: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        dirs.sort();

        let mut msr_dir = None;
        let mut mmio_dir = None;

        for dir in dirs {
            let Some(fname) = dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            // Match top-level package domains only (single colon: `intel-rapl:0`, not `intel-rapl:0:0`).
            let is_msr = fname.starts_with("intel-rapl:") && fname.matches(':').count() == 1;
            let is_mmio = fname.starts_with("intel-rapl-mmio:") && fname.matches(':').count() == 1;
            if !is_msr && !is_mmio {
                continue;
            }
            let Ok(domain_name) = fs::read_to_string(dir.join("name")) else {
                continue;
            };
            if domain_name.trim() != "package-0" {
                continue;
            }
            if is_msr && msr_dir.is_none() {
                msr_dir = Some(dir);
            } else if is_mmio && mmio_dir.is_none() {
                mmio_dir = Some(dir);
            }
        }

        let msr_dir = msr_dir.ok_or_else(|| {
            MifsError::HardwareNotFound(format!(
                "intel-rapl package-0 MSR domain not found under {}",
                powercap_dir.display()
            ))
        })?;
        let mmio_dir = mmio_dir.ok_or_else(|| {
            MifsError::HardwareNotFound(format!(
                "intel-rapl-mmio package-0 MMIO domain not found under {}",
                powercap_dir.display()
            ))
        })?;

        Ok(Self {
            msr_pl1_file: msr_dir.join("constraint_0_power_limit_uw"),
            mmio_pl1_file: mmio_dir.join("constraint_0_power_limit_uw"),
        })
    }

    fn read_watts(path: &Path) -> Result<u32> {
        let raw = fs::read_to_string(path)?;
        let uw: u64 = raw.trim().parse().map_err(|e| {
            MifsError::Config(format!(
                "invalid micro-watt value in {}: {e}",
                path.display()
            ))
        })?;
        let watts = uw.saturating_add(500_000) / 1_000_000;
        u32::try_from(watts).map_err(|_| {
            MifsError::Config(format!(
                "power value {watts} W in {} exceeds u32 range",
                path.display()
            ))
        })
    }
}

impl RaplBackend for SysfsRaplBackend {
    fn read_msr_pl1_watts(&self) -> Result<u32> {
        Self::read_watts(&self.msr_pl1_file)
    }

    fn read_mmio_pl1_watts(&self) -> Result<u32> {
        Self::read_watts(&self.mmio_pl1_file)
    }

    fn write_msr_pl1_watts(&self, watts: u32) -> Result<()> {
        let safe_w = validate_watts(watts)?;
        let uw: u64 = u64::from(safe_w) * 1_000_000;
        fs::write(&self.msr_pl1_file, format!("{uw}\n"))?;
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct SysfsPowerSupplyBackend {
    power_supply_dir: PathBuf,
}

impl SysfsPowerSupplyBackend {
    pub fn new(sysfs_root: &Path) -> Self {
        Self {
            power_supply_dir: sysfs_root.join("class/power_supply"),
        }
    }
}

impl PowerSupplyBackend for SysfsPowerSupplyBackend {
    fn is_ac_online(&self) -> Result<bool> {
        let Ok(entries) = fs::read_dir(&self.power_supply_dir) else {
            return Ok(true);
        };

        let mut saw_mains = false;
        let mut saw_battery_discharging = false;

        for entry in entries.flatten() {
            let dir = entry.path();
            let Ok(psy_type) = fs::read_to_string(dir.join("type")) else {
                continue;
            };
            let psy_type = psy_type.trim();
            // Skip peripheral/device-scoped power supplies (e.g. Bluetooth mice, USB gadgets).
            if let Ok(scope) = fs::read_to_string(dir.join("scope")) {
                if scope.trim().eq_ignore_ascii_case("Device") {
                    continue;
                }
            }
            match psy_type {
                "Mains" => {
                    saw_mains = true;
                    if let Ok(online) = fs::read_to_string(dir.join("online")) {
                        if online.trim() == "1" {
                            return Ok(true);
                        }
                    }
                }
                "USB" | "USB_PD" | "USB_C" => {
                    if let Ok(online) = fs::read_to_string(dir.join("online")) {
                        if online.trim() == "1" {
                            return Ok(true);
                        }
                    }
                }
                "Battery" => {
                    if let Ok(status) = fs::read_to_string(dir.join("status")) {
                        if status.trim().eq_ignore_ascii_case("Discharging") {
                            saw_battery_discharging = true;
                        }
                    }
                }
                _ => {}
            }
        }

        if saw_mains {
            Ok(false)
        } else {
            Ok(!saw_battery_discharging)
        }
    }
}

#[derive(Debug, Clone)]
pub struct SysfsThermalBackend {
    sysfs_root: PathBuf,
}

impl SysfsThermalBackend {
    pub fn new(sysfs_root: &Path) -> Self {
        Self {
            sysfs_root: sysfs_root.to_path_buf(),
        }
    }

    fn read_coretemp(&self) -> Option<i32> {
        let hwmon_root = self.sysfs_root.join("class/hwmon");
        let entries = fs::read_dir(hwmon_root).ok()?;
        let mut dirs: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        dirs.sort();
        for dir in dirs {
            let Ok(name) = fs::read_to_string(dir.join("name")) else {
                continue;
            };
            if name.trim() == "coretemp" {
                let raw = fs::read_to_string(dir.join("temp1_input")).ok()?;
                return raw.trim().parse::<i32>().ok();
            }
        }
        None
    }

    fn read_x86_pkg_temp(&self) -> Option<i32> {
        let thermal_root = self.sysfs_root.join("class/thermal");
        let entries = fs::read_dir(thermal_root).ok()?;
        let mut dirs: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        dirs.sort();
        for dir in dirs {
            let Ok(ztype) = fs::read_to_string(dir.join("type")) else {
                continue;
            };
            if ztype.trim() == "x86_pkg_temp" {
                let raw = fs::read_to_string(dir.join("temp")).ok()?;
                return raw.trim().parse::<i32>().ok();
            }
        }
        None
    }
}

impl ThermalBackend for SysfsThermalBackend {
    fn read_cpu_temp_mc(&self) -> Option<i32> {
        self.read_coretemp().or_else(|| self.read_x86_pkg_temp())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn write_file(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn discover_sysfs_profile_and_fan_boost() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let pp = root.join("class/platform-profile/platform-profile-0");
        write_file(&pp.join("name"), "bitland-mifs-wmi\n");
        write_file(
            &pp.join("choices"),
            "low-power balanced balanced-performance performance\n",
        );
        write_file(&pp.join("profile"), "performance\n");
        write_file(&pp.join("device/fan_boost"), "");

        let backend = SysfsProfileBackend::discover(root, "bitland-mifs-wmi").unwrap();
        assert_eq!(backend.read_profile().unwrap(), Profile::Performance);
        assert_eq!(backend.read_choices().unwrap(), Profile::ALL.to_vec());
        assert!(backend.supports_fan_boost());

        backend.write_profile(Profile::LowPower).unwrap();
        assert_eq!(backend.read_profile().unwrap(), Profile::LowPower);

        backend.set_fan_boost(true).unwrap();
        assert_eq!(
            fs::read_to_string(pp.join("device/fan_boost")).unwrap(),
            "1\n"
        );
    }

    #[test]
    fn discover_sysfs_rapl_and_enforce_bounds() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        write_file(
            &root.join("class/powercap/intel-rapl:0/name"),
            "package-0\n",
        );
        write_file(
            &root.join("class/powercap/intel-rapl:0/constraint_0_power_limit_uw"),
            "28000000\n",
        );
        // Subdomain must be ignored
        write_file(&root.join("class/powercap/intel-rapl:0:0/name"), "core\n");
        write_file(
            &root.join("class/powercap/intel-rapl-mmio:0/name"),
            "package-0\n",
        );
        write_file(
            &root.join("class/powercap/intel-rapl-mmio:0/constraint_0_power_limit_uw"),
            "55000000\n",
        );

        let rapl = SysfsRaplBackend::discover(root).unwrap();
        assert_eq!(rapl.read_msr_pl1_watts().unwrap(), 28);
        assert_eq!(rapl.read_mmio_pl1_watts().unwrap(), 55);

        rapl.write_msr_pl1_watts(70).unwrap();
        assert_eq!(rapl.read_msr_pl1_watts().unwrap(), 70);

        assert!(rapl.write_msr_pl1_watts(5).is_err());
        assert!(rapl.write_msr_pl1_watts(120).is_err());
        // Value remained unchanged after rejected writes
        assert_eq!(rapl.read_msr_pl1_watts().unwrap(), 70);
    }

    #[test]
    fn power_supply_ac_and_battery_detection() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        write_file(&root.join("class/power_supply/ADP1/type"), "Mains\n");
        write_file(&root.join("class/power_supply/ADP1/online"), "0\n");
        write_file(&root.join("class/power_supply/BAT0/type"), "Battery\n");
        write_file(
            &root.join("class/power_supply/BAT0/status"),
            "Discharging\n",
        );

        let psy = SysfsPowerSupplyBackend::new(root);
        assert!(!psy.is_ac_online().unwrap());

        write_file(&root.join("class/power_supply/ADP1/online"), "1\n");
        assert!(psy.is_ac_online().unwrap());

        // Device-scoped USB peripheral online=1 must NOT falsely report AC online
        write_file(&root.join("class/power_supply/ADP1/online"), "0\n");
        write_file(&root.join("class/power_supply/usb_mouse/type"), "USB\n");
        write_file(&root.join("class/power_supply/usb_mouse/scope"), "Device\n");
        write_file(&root.join("class/power_supply/usb_mouse/online"), "1\n");
        assert!(!psy.is_ac_online().unwrap());
    }

    #[test]
    fn thermal_reads_coretemp_and_falls_back_to_x86_pkg_temp() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        write_file(&root.join("class/hwmon/hwmon0/name"), "bitland_mifs\n");
        write_file(&root.join("class/hwmon/hwmon0/temp1_input"), "0\n");
        write_file(
            &root.join("class/thermal/thermal_zone10/type"),
            "x86_pkg_temp\n",
        );
        write_file(&root.join("class/thermal/thermal_zone10/temp"), "64000\n");

        let thermal = SysfsThermalBackend::new(root);
        assert_eq!(thermal.read_cpu_temp_mc(), Some(64_000));

        write_file(&root.join("class/hwmon/hwmon7/name"), "coretemp\n");
        write_file(&root.join("class/hwmon/hwmon7/temp1_input"), "71500\n");
        assert_eq!(thermal.read_cpu_temp_mc(), Some(71_500));
    }

    #[test]
    fn read_dmi_ids_parses_trimmed_values() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        write_file(
            &root.join("class/dmi/id/product_name"),
            "Redmi Book Pro 16 2024\n",
        );
        write_file(&root.join("class/dmi/id/board_name"), "TM2309\n");

        assert_eq!(
            read_dmi_ids(root),
            ("Redmi Book Pro 16 2024".to_string(), "TM2309".to_string())
        );
    }

    #[test]
    fn fan_boost_eopnotsupp_maps_to_unsupported() {
        let eopnotsupp = std::io::Error::from_raw_os_error(libc::EOPNOTSUPP);
        assert!(matches!(
            map_fan_boost_write_err(eopnotsupp),
            MifsError::Unsupported(_)
        ));
        let eperm = std::io::Error::from_raw_os_error(libc::EACCES);
        assert!(matches!(map_fan_boost_write_err(eperm), MifsError::Io(_)));
    }

    #[test]
    fn cpu_epp_tuning_handles_all_profiles_and_governor_transition() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let no_turbo = root.join("devices/system/cpu/intel_pstate/no_turbo");
        let min_perf = root.join("devices/system/cpu/intel_pstate/min_perf_pct");
        let max_perf = root.join("devices/system/cpu/intel_pstate/max_perf_pct");
        let hwp_boost = root.join("devices/system/cpu/intel_pstate/hwp_dynamic_boost");
        let gov0 = root.join("devices/system/cpu/cpufreq/policy0/scaling_governor");
        let epp0 = root.join("devices/system/cpu/cpufreq/policy0/energy_performance_preference");
        write_file(&no_turbo, "1\n");
        write_file(&min_perf, "100\n");
        write_file(&max_perf, "100\n");
        write_file(&hwp_boost, "0\n");
        write_file(&gov0, "performance\n");
        write_file(&epp0, "power\n");

        apply_cpu_epp_tuning(
            root,
            CpuTuningOptions {
                profile: Profile::Performance,
                ac_online: true,
                igpu_gaming: false,
                gaming_cpu_max_perf_pct: 75,
                gaming_epp: "balance_performance",
            },
        );
        assert_eq!(fs::read_to_string(&no_turbo).unwrap(), "0\n");
        assert_eq!(fs::read_to_string(&max_perf).unwrap(), "100\n");
        assert_eq!(fs::read_to_string(&hwp_boost).unwrap(), "1\n");
        assert_eq!(fs::read_to_string(&epp0).unwrap(), "performance\n");

        // Enable iGPU Gaming Mode -> lowers min_perf_pct before capping max_perf_pct
        apply_cpu_epp_tuning(
            root,
            CpuTuningOptions {
                profile: Profile::Performance,
                ac_online: true,
                igpu_gaming: true,
                gaming_cpu_max_perf_pct: 75,
                gaming_epp: "balance_performance",
            },
        );
        assert_eq!(fs::read_to_string(&min_perf).unwrap(), "0\n");
        assert_eq!(fs::read_to_string(&max_perf).unwrap(), "75\n");
        assert_eq!(fs::read_to_string(&hwp_boost).unwrap(), "0\n");
        assert_eq!(fs::read_to_string(&gov0).unwrap(), "powersave\n");
        assert_eq!(fs::read_to_string(&epp0).unwrap(), "balance_performance\n");

        // Disable iGPU Gaming Mode -> restores max_perf_pct = 100 and profile EPP
        apply_cpu_epp_tuning(
            root,
            CpuTuningOptions {
                profile: Profile::BalancedPerformance,
                ac_online: false,
                igpu_gaming: false,
                gaming_cpu_max_perf_pct: 75,
                gaming_epp: "balance_performance",
            },
        );
        assert_eq!(fs::read_to_string(&max_perf).unwrap(), "100\n");
        assert_eq!(fs::read_to_string(&hwp_boost).unwrap(), "0\n");
        assert_eq!(fs::read_to_string(&epp0).unwrap(), "balance_power\n");

        apply_cpu_epp_tuning(
            root,
            CpuTuningOptions {
                profile: Profile::LowPower,
                ac_online: true,
                igpu_gaming: false,
                gaming_cpu_max_perf_pct: 75,
                gaming_epp: "balance_performance",
            },
        );
        assert_eq!(fs::read_to_string(&epp0).unwrap(), "power\n");

        // Clean shutdown restore
        write_file(&max_perf, "75\n");
        restore_cpu_max_perf(root);
        assert_eq!(fs::read_to_string(&max_perf).unwrap(), "100\n");
    }

    #[test]
    fn rebinds_wmi_event_guid_from_bitland_to_redmi_when_race_lost() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let dev = "46C93E13-EE9B-4262-8488-563BCA757FEF-0";
        let bitland = root.join("bus/wmi/drivers/bitland-mifs-wmi");
        let redmi = root.join("bus/wmi/drivers/redmi-wmi");
        write_file(&bitland.join(dev), "");
        write_file(&bitland.join("unbind"), "");
        write_file(&redmi.join("bind"), "");

        assert!(ensure_redmi_wmi_event_binding(root));
        assert_eq!(
            fs::read_to_string(bitland.join("unbind")).unwrap(),
            format!("{dev}\n")
        );
        assert_eq!(
            fs::read_to_string(redmi.join("bind")).unwrap(),
            format!("{dev}\n")
        );
    }
}
