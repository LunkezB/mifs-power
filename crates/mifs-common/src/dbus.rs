use serde::{Deserialize, Serialize};
use zbus::zvariant::Type;

pub const DBUS_SERVICE: &str = "org.mifspower.Daemon";
pub const DBUS_PATH: &str = "/org/mifspower/Daemon";
pub const DBUS_INTERFACE: &str = "org.mifspower.Daemon1";

pub const POLKIT_ACTION_SET_PROFILE: &str = "org.mifspower.set-profile";
pub const POLKIT_ACTION_SET_POWER_CAP: &str = "org.mifspower.set-power-cap";
pub const POLKIT_ACTION_SET_FAN_BOOST: &str = "org.mifspower.set-fan-boost";
pub const POLKIT_ACTION_SET_GAMING_MODE: &str = "org.mifspower.set-gaming-mode";

pub const FAN_BOOST_UNKNOWN: i8 = -1;
pub const FAN_BOOST_OFF: i8 = 0;
pub const FAN_BOOST_ON: i8 = 1;

/// Sentinel value indicating CPU temperature could not be read (below absolute zero).
pub const TEMP_UNAVAILABLE_MC: i32 = -274_000;

/// Snapshot of current power/thermal/profile state transmitted over System D-Bus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct DaemonStatus {
    /// Current sysfs platform profile string (e.g. `"performance"`).
    pub profile: String,
    /// Available platform profile choices exposed by `bitland-mifs-wmi`.
    pub available_profiles: Vec<String>,
    /// Current `intel-rapl-mmio:0` PL1 limit in watts.
    pub mmio_pl1_watts: u32,
    /// Current `intel-rapl:0` (MSR) PL1 limit in watts.
    pub msr_pl1_watts: u32,
    /// Effective sustained limit `min(msr_pl1_watts, mmio_pl1_watts)`.
    pub effective_pl1_watts: u32,
    /// Whether AC mains/USB-C PD power is currently online.
    pub ac_online: bool,
    /// Manual power cap in watts (`0` means automatic policy mode).
    pub manual_limit_watts: u32,
    /// Tracked fan boost state (`-1` = unknown, `0` = off, `1` = on).
    pub fan_boost: i8,
    /// Whether iGPU Gaming Mode (CPU boost cap + calmer EPP to shift TDP to Arc iGPU) is active.
    pub igpu_gaming: bool,
    /// CPU package temperature in millidegrees Celsius (`TEMP_UNAVAILABLE_MC` if unavailable).
    pub cpu_temp_mc: i32,
    /// Platform profile driver name (e.g. `"bitland-mifs-wmi"`).
    pub driver_name: String,
}

impl DaemonStatus {
    pub fn cpu_temp_celsius(&self) -> Option<f32> {
        if self.cpu_temp_mc <= TEMP_UNAVAILABLE_MC {
            None
        } else {
            Some(self.cpu_temp_mc as f32 / 1000.0)
        }
    }

    pub fn fan_boost_option(&self) -> Option<bool> {
        match self.fan_boost {
            FAN_BOOST_OFF => Some(false),
            FAN_BOOST_ON => Some(true),
            _ => None,
        }
    }

    pub fn manual_limit_option(&self) -> Option<u32> {
        if self.manual_limit_watts == 0 {
            None
        } else {
            Some(self.manual_limit_watts)
        }
    }
}
