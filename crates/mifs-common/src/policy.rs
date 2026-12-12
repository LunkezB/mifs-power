use std::str::FromStr;

use crate::config::{Config, LimitRule, MAX_POWER_WATTS, MIN_POWER_WATTS};
use crate::dbus::{DaemonStatus, FAN_BOOST_ON};
use crate::error::{MifsError, Result};
use crate::profile::{PowerSource, Profile};

/// Validates that a user-supplied wattage is within safe sanitary bounds `[10..=80 W]`.
pub fn validate_watts(watts: u32) -> Result<u32> {
    if (MIN_POWER_WATTS..=MAX_POWER_WATTS).contains(&watts) {
        Ok(watts)
    } else {
        Err(MifsError::PowerOutOfRange {
            watts,
            min: MIN_POWER_WATTS,
            max: MAX_POWER_WATTS,
        })
    }
}

/// Computes the target `intel-rapl:0` (MSR) PL1 limit in watts.
///
/// Effective sustained CPU power on Intel Core Ultra is `min(MSR PL1, MMIO PL1)`.
///
/// - When `manual_override` is `Some(cap)`, MSR is set directly to `cap` (clamped to safe bounds).
/// - When the policy rule is `LimitRule::FollowMmio`, MSR is unclamped to
///   `max(mmio_watts, config.general.unclamp_ceiling_w)` (clamped to safe bounds) so that EC/DPTF
///   can dynamically throttle `MMIO` under load (e.g. 70 W -> 45 W) and recover back up after
///   cooling without MSR getting stuck at a transiently throttled value.
/// - When the policy rule is `LimitRule::CapWatts(cap)`, MSR is set to `cap` (clamped to safe
///   bounds), enforcing `effective = min(cap, MMIO)` cleanly without fighting `thermald`.
pub fn compute_target_msr_watts(
    config: &Config,
    source: PowerSource,
    profile: Profile,
    mmio_watts: u32,
    manual_override: Option<u32>,
) -> u32 {
    let raw = match manual_override {
        Some(cap) => cap,
        None => match config.rule_for(source, profile) {
            LimitRule::FollowMmio => mmio_watts.max(config.general.unclamp_ceiling_w),
            LimitRule::CapWatts(cap) => cap,
        },
    };
    raw.clamp(MIN_POWER_WATTS, MAX_POWER_WATTS)
}

/// Effective sustained PL1 enforced by hardware: `min(MSR PL1, MMIO PL1)`.
pub fn effective_limit_watts(msr_watts: u32, mmio_watts: u32) -> u32 {
    if mmio_watts == 0 {
        msr_watts
    } else {
        msr_watts.min(mmio_watts)
    }
}

/// Formats a concise English OSD string for KDE Plasma / freedesktop notifications.
///
/// When an explicit MSR cap is active (manual cap, Battery policy, or AC cap lower than MMIO),
/// displays the exact wattage immediately. On AC `follow_mmio` (where MSR is unclamped at or above
/// MMIO and EC ramps MMIO asynchronously over 1–4 s), displays `Auto` instead of a stale
/// pre-ramp wattage from the previous profile.
pub fn format_osd_text(status: &DaemonStatus) -> String {
    let label = match Profile::from_str(&status.profile) {
        Ok(profile) => profile.display_name(),
        Err(_) => status.profile.as_str(),
    };

    let msr_capping = status.mmio_pl1_watts > 0 && status.msr_pl1_watts < status.mmio_pl1_watts;
    let mut text = if status.manual_limit_watts > 0 {
        format!("{label} • {} W • Cap", status.effective_pl1_watts)
    } else if !status.ac_online {
        if msr_capping {
            format!("{label} • {} W • Battery", status.effective_pl1_watts)
        } else {
            format!("{label} • Auto • Battery")
        }
    } else if msr_capping {
        format!("{label} • {} W", status.effective_pl1_watts)
    } else {
        format!("{label} • Auto")
    };

    if status.igpu_gaming {
        text.push_str(" • iGPU Gaming");
    }
    if status.fan_boost == FAN_BOOST_ON {
        text.push_str(" • Fan Boost");
    }
    text
}

/// Selects the appropriate icon name for a `DaemonStatus`.
pub fn osd_icon_for_status(status: &DaemonStatus) -> &'static str {
    Profile::from_str(&status.profile).map_or("battery-profile-balanced", Profile::osd_icon)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follow_mmio_unclamps_above_transient_thermal_throttle() {
        let cfg = Config::default(); // unclamp_ceiling_w = 75
                                     // Even if EC/thermald temporarily throttled MMIO to 45 W, MSR stays unclamped at 75 W.
        let target =
            compute_target_msr_watts(&cfg, PowerSource::Ac, Profile::Performance, 45, None);
        assert_eq!(target, 75);
        assert_eq!(effective_limit_watts(target, 45), 45);
        // Once laptop cools and MMIO recovers to 75 W, effective PL1 recovers to 75 W automatically.
        assert_eq!(effective_limit_watts(target, 75), 75);
    }

    #[test]
    fn battery_caps_override_high_mmio() {
        let cfg = Config::parse_toml("[battery]\nlow_power = 20\nperformance = 35\n").unwrap();
        // Observed on TM2309: MMIO can stay at 70 W even on battery in performance mode!
        let target =
            compute_target_msr_watts(&cfg, PowerSource::Battery, Profile::Performance, 70, None);
        assert_eq!(target, 35);
        assert_eq!(effective_limit_watts(target, 70), 35);

        // If EC lowers MMIO to 25 W in quiet mode, hardware honors min(20, 25) = 20 W.
        let quiet =
            compute_target_msr_watts(&cfg, PowerSource::Battery, Profile::LowPower, 25, None);
        assert_eq!(quiet, 20);
        assert_eq!(effective_limit_watts(quiet, 25), 20);
    }

    #[test]
    fn manual_override_and_clamping() {
        let cfg = Config::default();
        assert_eq!(
            compute_target_msr_watts(&cfg, PowerSource::Ac, Profile::Performance, 70, Some(40)),
            40
        );
        // Extreme values are clamped to safe bounds [10..=80]
        assert_eq!(
            compute_target_msr_watts(&cfg, PowerSource::Ac, Profile::Performance, 70, Some(500)),
            80
        );
        assert_eq!(
            compute_target_msr_watts(&cfg, PowerSource::Ac, Profile::Performance, 70, Some(1)),
            10
        );
        assert!(validate_watts(10).is_ok());
        assert!(validate_watts(80).is_ok());
        assert!(validate_watts(9).is_err());
        assert!(validate_watts(81).is_err());
    }

    #[test]
    fn osd_formatting() {
        let ac_auto = DaemonStatus {
            profile: "performance".into(),
            available_profiles: vec!["low-power".into(), "performance".into()],
            mmio_pl1_watts: 45,
            msr_pl1_watts: 75,
            effective_pl1_watts: 45,
            ac_online: true,
            manual_limit_watts: 0,
            fan_boost: -1,
            igpu_gaming: false,
            cpu_temp_mc: 62_000,
            driver_name: "bitland-mifs-wmi".into(),
        };
        assert_eq!(format_osd_text(&ac_auto), "Performance • Auto");
        assert_eq!(osd_icon_for_status(&ac_auto), "speedometer");

        let mut gaming = ac_auto.clone();
        gaming.igpu_gaming = true;
        assert_eq!(format_osd_text(&gaming), "Performance • Auto • iGPU Gaming");

        let mut manual = ac_auto.clone();
        manual.manual_limit_watts = 40;
        manual.msr_pl1_watts = 40;
        manual.effective_pl1_watts = 40;
        assert_eq!(format_osd_text(&manual), "Performance • 40 W • Cap");

        let mut battery_auto = ac_auto.clone();
        battery_auto.ac_online = false;
        assert_eq!(
            format_osd_text(&battery_auto),
            "Performance • Auto • Battery"
        );

        let mut battery = ac_auto;
        battery.ac_online = false;
        battery.msr_pl1_watts = 35;
        battery.effective_pl1_watts = 35;
        assert_eq!(format_osd_text(&battery), "Performance • 35 W • Battery");
    }
}
