use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

use crate::error::MifsError;

/// Hardware platform profile exposed by `bitland-mifs-wmi`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Profile {
    LowPower,
    Balanced,
    BalancedPerformance,
    Performance,
}

impl Profile {
    /// All supported profiles in ascending performance order.
    pub const ALL: [Profile; 4] = [
        Profile::LowPower,
        Profile::Balanced,
        Profile::BalancedPerformance,
        Profile::Performance,
    ];

    /// Exact string accepted and emitted by `/sys/class/platform-profile/*/profile`.
    pub const fn as_sysfs_str(self) -> &'static str {
        match self {
            Profile::LowPower => "low-power",
            Profile::Balanced => "balanced",
            Profile::BalancedPerformance => "balanced-performance",
            Profile::Performance => "performance",
        }
    }

    /// Corresponding `org.freedesktop.UPower.PowerProfiles` (`tuned-ppd` / PPD) profile name.
    pub const fn as_ppd_str(self) -> &'static str {
        match self {
            Profile::LowPower => "power-saver",
            Profile::Balanced | Profile::BalancedPerformance => "balanced",
            Profile::Performance => "performance",
        }
    }

    /// Clean English label for CLI and OSD display.
    pub const fn display_name(self) -> &'static str {
        match self {
            Profile::LowPower => "Quiet",
            Profile::Balanced => "Balanced",
            Profile::BalancedPerformance => "Balanced Performance",
            Profile::Performance => "Performance",
        }
    }

    /// Icon name verified to exist in KDE Plasma Breeze theme (and freedesktop fallback).
    pub const fn osd_icon(self) -> &'static str {
        match self {
            Profile::LowPower => "battery-profile-powersave",
            Profile::Balanced => "battery-profile-balanced",
            Profile::BalancedPerformance => "battery-profile-performance",
            Profile::Performance => "speedometer",
        }
    }

    /// Returns the next profile in `available` (wrapping around), or falls back to `Self::ALL`.
    pub fn next_in(self, available: &[Profile]) -> Profile {
        let list = if available.is_empty() {
            &Self::ALL[..]
        } else {
            available
        };
        match list.iter().position(|&p| p == self) {
            Some(idx) => list[(idx + 1) % list.len()],
            None => list[0],
        }
    }
}

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_sysfs_str())
    }
}

impl FromStr for Profile {
    type Err = MifsError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "low-power" | "low_power" | "quiet" | "power-saver" => Ok(Profile::LowPower),
            "balanced" => Ok(Profile::Balanced),
            "balanced-performance" | "balanced_performance" => Ok(Profile::BalancedPerformance),
            "performance" | "full-speed" => Ok(Profile::Performance),
            other => Err(MifsError::InvalidProfile(other.to_string())),
        }
    }
}

/// Active power supply state of the laptop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PowerSource {
    Ac,
    Battery,
}

impl PowerSource {
    pub const fn from_ac_online(ac_online: bool) -> Self {
        if ac_online {
            PowerSource::Ac
        } else {
            PowerSource::Battery
        }
    }

    pub const fn is_ac(self) -> bool {
        matches!(self, PowerSource::Ac)
    }

    pub const fn label(self) -> &'static str {
        match self {
            PowerSource::Ac => "AC",
            PowerSource::Battery => "Battery",
        }
    }
}

impl fmt::Display for PowerSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_roundtrip_and_aliases() {
        for p in Profile::ALL {
            assert_eq!(Profile::from_str(p.as_sysfs_str()).unwrap(), p);
        }
        assert_eq!(Profile::from_str("quiet").unwrap(), Profile::LowPower);
        assert_eq!(
            Profile::from_str("balanced_performance").unwrap(),
            Profile::BalancedPerformance
        );
        assert!(Profile::from_str("turbo-invalid").is_err());
    }

    #[test]
    fn profile_ppd_mapping() {
        assert_eq!(Profile::LowPower.as_ppd_str(), "power-saver");
        assert_eq!(Profile::Balanced.as_ppd_str(), "balanced");
        assert_eq!(Profile::BalancedPerformance.as_ppd_str(), "balanced");
        assert_eq!(Profile::Performance.as_ppd_str(), "performance");
    }

    #[test]
    fn profile_cycling() {
        let choices = [Profile::LowPower, Profile::Balanced, Profile::Performance];
        assert_eq!(Profile::LowPower.next_in(&choices), Profile::Balanced);
        assert_eq!(Profile::Balanced.next_in(&choices), Profile::Performance);
        assert_eq!(Profile::Performance.next_in(&choices), Profile::LowPower);
        assert_eq!(
            Profile::BalancedPerformance.next_in(&choices),
            Profile::LowPower
        );
    }
}
