use std::fs;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::str::FromStr;

use clap::{Parser, Subcommand, ValueEnum};
use mifs_common::{
    validate_watts, DaemonStatus, Profile, DBUS_INTERFACE, DBUS_PATH, DBUS_SERVICE,
    DEFAULT_CONFIG_PATH, FAN_BOOST_OFF, FAN_BOOST_ON,
};
use zbus::{proxy, Connection};

#[proxy(
    interface = "org.mifspower.Daemon1",
    default_service = "org.mifspower.Daemon",
    default_path = "/org/mifspower/Daemon"
)]
trait MifsDaemon {
    fn get_status(&self) -> zbus::Result<DaemonStatus>;
    fn set_profile(&self, profile: &str) -> zbus::Result<DaemonStatus>;
    fn cycle_profile(&self) -> zbus::Result<DaemonStatus>;
    fn set_power_cap(&self, watts: u32) -> zbus::Result<DaemonStatus>;
    fn set_fan_boost(&self, enabled: bool) -> zbus::Result<DaemonStatus>;
    fn set_igpu_gaming(&self, enabled: bool) -> zbus::Result<DaemonStatus>;
}

#[derive(Debug, Parser)]
#[command(
    name = "mifs-powerctl",
    version,
    about = "CLI client for mifs-powerd (bitland-mifs-wmi + Intel RAPL)"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Show current platform profile, RAPL PL1 limits, power source, and temperature.
    Status {
        /// Output machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Set or cycle the platform profile.
    Profile {
        /// Target profile: low-power, balanced, balanced-performance, performance, or next.
        target: String,
    },
    /// Set a manual Intel RAPL MSR PL1 limit in watts (10..=80), or 'auto' to restore policy.
    Limit {
        /// Power cap in watts (10..=80) or 'auto'.
        value: String,
    },
    /// Toggle WMI max fan speed boost.
    FanBoost {
        #[arg(value_enum)]
        state: ToggleState,
    },
    /// Toggle iGPU Gaming Mode (cap CPU boost to shift shared TDP to Intel Arc iGPU).
    #[command(alias = "igpu-gaming")]
    Gaming {
        #[arg(value_enum)]
        state: ToggleState,
    },
    /// Run diagnostics on sysfs, WMI drivers, udev hwdb, Secure Boot, thermald, and D-Bus.
    Doctor,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ToggleState {
    On,
    Off,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::FAILURE
        }
    }
}

async fn connect_proxy() -> Result<MifsDaemonProxy<'static>, String> {
    let conn = Connection::system()
        .await
        .map_err(|e| format!("failed to connect to System D-Bus: {e}"))?;
    MifsDaemonProxy::new(&conn)
        .await
        .map_err(|e| format!("failed to create D-Bus proxy for {DBUS_SERVICE}: {e}"))
}

async fn run(cli: Cli) -> Result<(), String> {
    match cli.command {
        Commands::Status { json } => {
            let proxy = connect_proxy().await?;
            let status = proxy.get_status().await.map_err(format_dbus_err)?;
            print_status(&status, json)?;
            Ok(())
        }
        Commands::Profile { target } => {
            let proxy = connect_proxy().await?;
            let status = if target.eq_ignore_ascii_case("next") {
                proxy.cycle_profile().await.map_err(format_dbus_err)?
            } else {
                let parsed = Profile::from_str(&target).map_err(|e| e.to_string())?;
                proxy
                    .set_profile(parsed.as_sysfs_str())
                    .await
                    .map_err(format_dbus_err)?
            };
            print_status(&status, false)?;
            Ok(())
        }
        Commands::Limit { value } => {
            let watts = parse_limit_arg(&value)?;
            let proxy = connect_proxy().await?;
            let status = proxy.set_power_cap(watts).await.map_err(format_dbus_err)?;
            print_status(&status, false)?;
            Ok(())
        }
        Commands::FanBoost { state } => {
            let enabled = matches!(state, ToggleState::On);
            let proxy = connect_proxy().await?;
            let status = proxy
                .set_fan_boost(enabled)
                .await
                .map_err(format_dbus_err)?;
            print_status(&status, false)?;
            Ok(())
        }
        Commands::Gaming { state } => {
            let enabled = matches!(state, ToggleState::On);
            let proxy = connect_proxy().await?;
            let status = proxy
                .set_igpu_gaming(enabled)
                .await
                .map_err(format_dbus_err)?;
            print_status(&status, false)?;
            Ok(())
        }
        Commands::Doctor => {
            run_doctor().await;
            Ok(())
        }
    }
}

fn parse_limit_arg(value: &str) -> Result<u32, String> {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("auto") {
        return Ok(0);
    }
    let watts: u32 = trimmed
        .strip_suffix(['w', 'W'])
        .unwrap_or(trimmed)
        .parse()
        .map_err(|_| {
            format!("invalid limit '{value}' (expected integer watts 10..=80 or 'auto')")
        })?;
    validate_watts(watts).map_err(|e| e.to_string())
}

fn format_dbus_err(err: zbus::Error) -> String {
    match &err {
        zbus::Error::MethodError(name, detail, _) => {
            let detail_str = detail.as_deref().unwrap_or("");
            if name.as_str() == "org.freedesktop.DBus.Error.ServiceUnknown" {
                format!(
                    "mifs-powerd is not running on System D-Bus ({DBUS_SERVICE}). \
                     Start it with: sudo systemctl start mifs-powerd.service"
                )
            } else if !detail_str.is_empty() {
                detail_str.to_string()
            } else {
                format!("{name}: {err}")
            }
        }
        _ => err.to_string(),
    }
}

fn print_status(status: &DaemonStatus, json: bool) -> Result<(), String> {
    if json {
        let out = serde_json::to_string_pretty(status).map_err(|e| e.to_string())?;
        println!("{out}");
        return Ok(());
    }

    let profile_label = Profile::from_str(&status.profile).map_or_else(
        |_| status.profile.clone(),
        |p| format!("{} ({})", p.display_name(), p.as_sysfs_str()),
    );

    let power_source = if status.ac_online { "AC" } else { "Battery" };
    let limit_mode = if status.manual_limit_watts > 0 {
        format!("Manual cap ({} W)", status.manual_limit_watts)
    } else {
        "Auto (policy)".to_string()
    };
    let fan_boost = match status.fan_boost {
        FAN_BOOST_ON => "on",
        FAN_BOOST_OFF => "off",
        _ => "unknown (write-only sysfs)",
    };
    let temp = match status.cpu_temp_celsius() {
        Some(c) => format!("{c:.1} °C"),
        None => "N/A".to_string(),
    };

    println!("Profile:        {profile_label}");
    println!("Power Source:   {power_source}");
    println!(
        "Effective PL1:  {} W  (MSR: {} W, MMIO: {} W)",
        status.effective_pl1_watts, status.msr_pl1_watts, status.mmio_pl1_watts
    );
    println!("Limit Mode:     {limit_mode}");
    println!(
        "iGPU Gaming:    {}",
        if status.igpu_gaming { "on" } else { "off" }
    );
    println!("Fan Boost:      {fan_boost}");
    println!("CPU Temp:       {temp}");
    println!("Driver:         {}", status.driver_name);
    println!("Choices:        {}", status.available_profiles.join(", "));
    Ok(())
}

async fn run_doctor() {
    println!("=== mifs-power doctor ===\n");

    // 1. Kernel & DMI
    let kernel = run_cmd("uname", &["-r"]).unwrap_or_else(|| "unknown".into());
    let product = read_trim("/sys/class/dmi/id/product_name").unwrap_or_else(|| "unknown".into());
    let board = read_trim("/sys/class/dmi/id/board_name").unwrap_or_else(|| "unknown".into());
    println!("[INFO] Kernel:          {kernel}");
    println!("[INFO] Hardware DMI:    {product} / {board}");

    // 2. Platform profile discovery
    match find_platform_profile("bitland-mifs-wmi") {
        Some((dir, profile, choices)) => {
            println!("[ OK ] bitland-mifs-wmi: {dir} (profile={profile}, choices=[{choices}])");
            let fb = Path::new(&dir).join("device/fan_boost");
            if fb.exists() {
                println!("[ OK ] fan_boost attr:   present (write-only)");
            } else {
                println!("[WARN] fan_boost attr:   not found");
            }
        }
        None => {
            println!("[FAIL] bitland-mifs-wmi: not found under /sys/class/platform-profile/");
        }
    }

    // 3. WMI event GUID ownership check (redmi-wmi vs bitland-mifs-wmi boot race)
    let redmi_bound =
        Path::new("/sys/bus/wmi/drivers/redmi-wmi/46C93E13-EE9B-4262-8488-563BCA757FEF-0").exists();
    let bitland_bound =
        Path::new("/sys/bus/wmi/drivers/bitland-mifs-wmi/46C93E13-EE9B-4262-8488-563BCA757FEF-0")
            .exists();
    if redmi_bound {
        println!(
            "[ OK ] WMI event GUID:   46C93E13-... bound to redmi-wmi (Redmibook WMI keys / KEY_PERFORMANCE active)"
        );
    } else if bitland_bound {
        println!(
            "[WARN] WMI event GUID:   46C93E13-... bound to bitland-mifs-wmi (on Xiaomi TM2309 this drops 0x16 Fn+K events; restart mifs-powerd to rebind to redmi-wmi)"
        );
    } else {
        println!("[INFO] WMI event GUID:   46C93E13-... not present on this model");
    }

    // 4. RAPL MSR & MMIO (dynamically discovered package-0 domains)
    let ac_online = is_ac_online_sysfs();
    let current_profile = find_platform_profile("bitland-mifs-wmi").map(|(_, profile, _)| profile);
    let msr = find_rapl_package0("intel-rapl:").and_then(|p| read_uw_to_w(&p));
    let mmio = find_rapl_package0("intel-rapl-mmio:").and_then(|p| read_uw_to_w(&p));
    match (msr, mmio) {
        (Some(msr_w), Some(mmio_w)) => {
            if ac_online && msr_w <= 28 && mmio_w > 28 {
                println!(
                    "[WARN] Intel RAPL PL1:   MSR={msr_w} W < MMIO={mmio_w} W (CPU is clamped by 28 W MSR limit!)"
                );
            } else if !ac_online && msr_w < mmio_w {
                println!(
                    "[ OK ] Intel RAPL PL1:   MSR={msr_w} W, MMIO={mmio_w} W, effective={} W (Battery policy cap)",
                    msr_w.min(mmio_w)
                );
            } else {
                println!(
                    "[ OK ] Intel RAPL PL1:   MSR={msr_w} W, MMIO={mmio_w} W, effective={} W",
                    msr_w.min(mmio_w)
                );
            }
        }
        _ => {
            println!("[FAIL] Intel RAPL PL1:   could not read intel-rapl:0 / intel-rapl-mmio:0");
        }
    }

    // 4b. Intel P-State Turbo Boost, max_perf_pct & hwp_dynamic_boost check
    if let Some(no_turbo) = read_trim("/sys/devices/system/cpu/intel_pstate/no_turbo") {
        if no_turbo == "1" {
            if current_profile.as_deref() == Some("low-power") {
                println!(
                    "[INFO] CPU Turbo Boost:  disabled in low-power (intel_pstate/no_turbo=1 via tuned powersave)"
                );
            } else {
                println!(
                    "[WARN] CPU Turbo Boost:  DISABLED (intel_pstate/no_turbo=1; check sync_cpu_epp or tuned powersave)"
                );
            }
        } else {
            println!("[ OK ] CPU Turbo Boost:  enabled (intel_pstate/no_turbo={no_turbo})");
        }
    }
    if let Some(max_perf) = read_trim("/sys/devices/system/cpu/intel_pstate/max_perf_pct") {
        let min_perf = read_trim("/sys/devices/system/cpu/intel_pstate/min_perf_pct")
            .unwrap_or_else(|| "N/A".into());
        let hwp_boost = read_trim("/sys/devices/system/cpu/intel_pstate/hwp_dynamic_boost")
            .unwrap_or_else(|| "N/A".into());
        println!(
            "[INFO] Intel P-State:    min_perf_pct={min_perf}%, max_perf_pct={max_perf}%, hwp_dynamic_boost={hwp_boost}"
        );
    }

    // 5. Config & udev hwdb
    if Path::new(DEFAULT_CONFIG_PATH).exists() {
        println!("[ OK ] Daemon config:    {DEFAULT_CONFIG_PATH} present");
    } else {
        println!(
            "[INFO] Daemon config:    {DEFAULT_CONFIG_PATH} not found (using built-in defaults)"
        );
    }

    let hwdb_paths = [
        "/etc/udev/hwdb.d/90-mifs-power-fnk.hwdb",
        "/usr/lib/udev/hwdb.d/90-mifs-power-fnk.hwdb",
    ];
    if let Some(found) = hwdb_paths.iter().find(|p| Path::new(p).exists()) {
        println!("[ OK ] Fn key hwdb rule: {found} installed");
    } else {
        println!(
            "[WARN] Fn key hwdb rule: 90-mifs-power-fnk.hwdb not found in /etc/udev/hwdb.d or /usr/lib/udev/hwdb.d (bare Fn will log atkbd Unknown key 0xf8)"
        );
    }

    // 6. Secure Boot, thermald, tuned-ppd
    match run_cmd("mokutil", &["--sb-state"]) {
        Some(sb) => println!("[INFO] Secure Boot:      {sb}"),
        None => println!("[INFO] Secure Boot:      mokutil unavailable"),
    }
    for svc in [
        "thermald.service",
        "tuned.service",
        "tuned-ppd.service",
        "mifs-powerd.service",
    ] {
        let state = run_cmd("systemctl", &["is-active", svc]).unwrap_or_else(|| "unknown".into());
        println!("[INFO] {svc:<20} {state}");
    }
    let agent_state = run_cmd(
        "systemctl",
        &["--user", "is-active", "mifs-power-agent.service"],
    )
    .unwrap_or_else(|| "unknown".into());
    println!("[INFO] {:<20} {agent_state} (user)", "mifs-power-agent");

    // 7. System D-Bus daemon reachability
    match connect_proxy().await {
        Ok(proxy) => match proxy.get_status().await {
            Ok(st) => {
                println!(
                    "[ OK ] System D-Bus:     {DBUS_SERVICE} ({DBUS_PATH} / {DBUS_INTERFACE}) reachable (profile={}, eff={} W)",
                    st.profile, st.effective_pl1_watts
                );
            }
            Err(e) => {
                println!(
                    "[WARN] System D-Bus:     {DBUS_SERVICE} not reachable ({})",
                    format_dbus_err(e)
                );
            }
        },
        Err(e) => println!("[FAIL] System D-Bus:     {e}"),
    }

    // 8. Session D-Bus KDE OSD reachability
    match Connection::session().await {
        Ok(sess) => {
            let kde_ok = zbus::Proxy::new(
                &sess,
                "org.kde.plasmashell",
                "/org/kde/osdService",
                "org.freedesktop.DBus.Peer",
            )
            .await;
            let ping_ok = match kde_ok {
                Ok(p) => p.call::<_, _, ()>("Ping", &()).await.is_ok(),
                Err(_) => false,
            };
            if ping_ok {
                println!("[ OK ] Session OSD:      KDE Plasma /org/kde/osdService reachable");
            } else {
                println!("[INFO] Session OSD:      KDE Plasma osdService unavailable (will fall back to org.freedesktop.Notifications)");
            }
        }
        Err(e) => println!("[WARN] Session D-Bus:    unavailable ({e})"),
    }

    println!(
        "\n[NOTE] Upstream kernel quirk: bitland-mifs-wmi <= 7.3 checks WMI_SYSTEM_AC_CIRCULARHOLE \
         before allowing sysfs writes of 'balanced-performance'/'performance'. On USB-C-only \
         models like Redmi Book Pro 16 2024, hardware Fn+K switches EC profiles directly while \
         mifs-powerd lifts the 28 W MSR clamp and shows OSD."
    );
}

fn find_platform_profile(driver: &str) -> Option<(String, String, String)> {
    let entries = fs::read_dir("/sys/class/platform-profile").ok()?;
    for entry in entries.flatten() {
        let dir = entry.path();
        if read_trim(dir.join("name")).as_deref() == Some(driver) {
            let profile = read_trim(dir.join("profile")).unwrap_or_else(|| "unknown".into());
            let choices = read_trim(dir.join("choices")).unwrap_or_default();
            return Some((dir.display().to_string(), profile, choices));
        }
    }
    None
}

fn find_rapl_package0(prefix: &str) -> Option<String> {
    let entries = fs::read_dir("/sys/class/powercap").ok()?;
    let mut dirs: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    dirs.sort();
    for dir in dirs {
        let Some(fname) = dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if fname.starts_with(prefix)
            && fname.matches(':').count() == 1
            && read_trim(dir.join("name")).as_deref() == Some("package-0")
        {
            return Some(
                dir.join("constraint_0_power_limit_uw")
                    .display()
                    .to_string(),
            );
        }
    }
    None
}

fn read_trim(path: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

fn is_ac_online_sysfs() -> bool {
    let Ok(entries) = fs::read_dir("/sys/class/power_supply") else {
        return true;
    };
    let mut saw_mains = false;
    for entry in entries.flatten() {
        let dir = entry.path();
        if read_trim(dir.join("scope")).is_some_and(|s| s.eq_ignore_ascii_case("Device")) {
            continue;
        }
        match read_trim(dir.join("type")).as_deref() {
            Some("Mains") => {
                saw_mains = true;
                if read_trim(dir.join("online")).as_deref() == Some("1") {
                    return true;
                }
            }
            Some("USB" | "USB_PD" | "USB_C")
                if read_trim(dir.join("online")).as_deref() == Some("1") =>
            {
                return true;
            }
            _ => {}
        }
    }
    !saw_mains
}

fn read_uw_to_w(path: &str) -> Option<u32> {
    let uw: u64 = read_trim(path)?.parse().ok()?;
    u32::try_from(uw.saturating_add(500_000) / 1_000_000).ok()
}

fn run_cmd(bin: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(bin).args(args).output().ok()?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !stdout.is_empty() {
        Some(stdout)
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if stderr.is_empty() {
            None
        } else {
            Some(stderr)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_limit_variants() {
        assert_eq!(parse_limit_arg("auto").unwrap(), 0);
        assert_eq!(parse_limit_arg("AUTO").unwrap(), 0);
        assert_eq!(parse_limit_arg("45").unwrap(), 45);
        assert_eq!(parse_limit_arg("55W").unwrap(), 55);
        assert_eq!(parse_limit_arg("30w").unwrap(), 30);
        assert!(parse_limit_arg("5").is_err());
        assert!(parse_limit_arg("120").is_err());
        assert!(parse_limit_arg("abc").is_err());
    }
}
