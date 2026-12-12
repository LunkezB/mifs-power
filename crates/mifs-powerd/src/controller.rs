use std::time::{Duration, Instant};

use mifs_common::{
    compute_target_msr_watts, effective_limit_watts, validate_watts, Config, DaemonStatus,
    MifsError, PowerSource, Profile, Result, FAN_BOOST_OFF, FAN_BOOST_ON, FAN_BOOST_UNKNOWN,
    TEMP_UNAVAILABLE_MC,
};
use tracing::{debug, info, warn};

use crate::backend::{PowerSupplyBackend, ProfileBackend, RaplBackend, ThermalBackend};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncReason {
    Startup,
    FnKKey,
    ProfilePollPri,
    Resume,
    PowerSupplyChanged,
    DbusRequest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncOutcome {
    pub status: DaemonStatus,
    pub should_emit_signal: bool,
}

/// Core policy & hardware synchronization state machine.
pub struct PowerController<P, R, S, T> {
    config: Config,
    profile_backend: P,
    rapl_backend: R,
    power_supply_backend: S,
    thermal_backend: T,
    manual_limit_watts: Option<u32>,
    fan_boost: Option<bool>,
    igpu_gaming: bool,
    last_status: Option<DaemonStatus>,
    last_self_profile_write: Option<Instant>,
}

impl<P, R, S, T> PowerController<P, R, S, T>
where
    P: ProfileBackend,
    R: RaplBackend,
    S: PowerSupplyBackend,
    T: ThermalBackend,
{
    pub fn new(
        config: Config,
        profile_backend: P,
        rapl_backend: R,
        power_supply_backend: S,
        thermal_backend: T,
    ) -> Self {
        Self {
            config,
            profile_backend,
            rapl_backend,
            power_supply_backend,
            thermal_backend,
            manual_limit_watts: None,
            fan_boost: None,
            igpu_gaming: false,
            last_status: None,
            last_self_profile_write: None,
        }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn is_igpu_gaming(&self) -> bool {
        self.igpu_gaming
    }

    pub fn profile_backend(&self) -> &P {
        &self.profile_backend
    }

    /// Records a timestamp indicating that `mifs-powerd` (directly or via `tuned-ppd`)
    /// initiated a platform-profile write, so subsequent `POLLPRI` echoes are suppressed.
    pub fn mark_external_profile_write(&mut self) {
        self.last_self_profile_write = Some(Instant::now());
    }

    /// Returns true if a POLLPRI notification likely originated from our own recent sysfs write.
    pub fn is_recent_self_profile_write(&self, window: Duration) -> bool {
        self.last_self_profile_write
            .is_some_and(|t| t.elapsed() < window)
    }

    fn fan_boost_code(&self) -> i8 {
        match self.fan_boost {
            None => FAN_BOOST_UNKNOWN,
            Some(false) => FAN_BOOST_OFF,
            Some(true) => FAN_BOOST_ON,
        }
    }

    fn effective_choices(&self) -> Vec<Profile> {
        let choices = self
            .profile_backend
            .read_choices()
            .unwrap_or_else(|_| Profile::ALL.to_vec());
        choices
            .into_iter()
            .filter(|p| !self.config.general.blocked_profiles.contains(p))
            .collect()
    }

    /// Reads current live hardware status without mutating MSR.
    pub fn current_status(&self) -> Result<DaemonStatus> {
        let profile = self.profile_backend.read_profile()?;
        let choices = self.effective_choices();
        let mmio_w = self.rapl_backend.read_mmio_pl1_watts()?;
        let msr_w = self.rapl_backend.read_msr_pl1_watts()?;
        let ac_online = self.power_supply_backend.is_ac_online()?;
        let cpu_temp_mc = self
            .thermal_backend
            .read_cpu_temp_mc()
            .unwrap_or(TEMP_UNAVAILABLE_MC);

        Ok(DaemonStatus {
            profile: profile.as_sysfs_str().to_string(),
            available_profiles: choices
                .into_iter()
                .map(|p| p.as_sysfs_str().to_string())
                .collect(),
            mmio_pl1_watts: mmio_w,
            msr_pl1_watts: msr_w,
            effective_pl1_watts: effective_limit_watts(msr_w, mmio_w),
            ac_online,
            manual_limit_watts: self.manual_limit_watts.unwrap_or(0),
            fan_boost: self.fan_boost_code(),
            igpu_gaming: self.igpu_gaming,
            cpu_temp_mc,
            driver_name: self.profile_backend.driver_name().to_string(),
        })
    }

    /// Synchronizes `intel-rapl:0` (MSR PL1) according to active profile, AC/Battery state,
    /// and manual override, then returns the refreshed status and whether to emit a D-Bus signal.
    pub fn sync(&mut self, reason: SyncReason) -> Result<SyncOutcome> {
        let profile = self.profile_backend.read_profile()?;
        let choices = self.effective_choices();
        let mmio_w = self.rapl_backend.read_mmio_pl1_watts()?;
        let current_msr_w = self.rapl_backend.read_msr_pl1_watts()?;
        let ac_online = self.power_supply_backend.is_ac_online()?;
        let source = PowerSource::from_ac_online(ac_online);

        let target_msr_w = compute_target_msr_watts(
            &self.config,
            source,
            profile,
            mmio_w,
            self.manual_limit_watts,
        );

        let final_msr_w = if current_msr_w != target_msr_w {
            info!(
                ?reason,
                %profile,
                %source,
                mmio_w,
                from_msr_w = current_msr_w,
                to_msr_w = target_msr_w,
                "updating Intel RAPL MSR PL1"
            );
            self.rapl_backend.write_msr_pl1_watts(target_msr_w)?;
            target_msr_w
        } else {
            debug!(
                ?reason,
                %profile,
                %source,
                mmio_w,
                msr_w = current_msr_w,
                "Intel RAPL MSR PL1 already matches policy"
            );
            current_msr_w
        };

        let cpu_temp_mc = self
            .thermal_backend
            .read_cpu_temp_mc()
            .unwrap_or(TEMP_UNAVAILABLE_MC);

        let status = DaemonStatus {
            profile: profile.as_sysfs_str().to_string(),
            available_profiles: choices
                .into_iter()
                .map(|p| p.as_sysfs_str().to_string())
                .collect(),
            mmio_pl1_watts: mmio_w,
            msr_pl1_watts: final_msr_w,
            effective_pl1_watts: effective_limit_watts(final_msr_w, mmio_w),
            ac_online,
            manual_limit_watts: self.manual_limit_watts.unwrap_or(0),
            fan_boost: self.fan_boost_code(),
            igpu_gaming: self.igpu_gaming,
            cpu_temp_mc,
            driver_name: self.profile_backend.driver_name().to_string(),
        };

        // Intentionally exclude transient mmio_pl1_watts drift so routine udev BAT0 ticks
        // during thermald/EC throttling do not spam spurious OSD notifications.
        let policy_state_changed = self.last_status.as_ref().is_none_or(|prev| {
            prev.profile != status.profile
                || prev.msr_pl1_watts != status.msr_pl1_watts
                || prev.ac_online != status.ac_online
                || prev.manual_limit_watts != status.manual_limit_watts
                || prev.fan_boost != status.fan_boost
                || prev.igpu_gaming != status.igpu_gaming
        });

        let should_emit_signal = match reason {
            SyncReason::Startup => false,
            SyncReason::FnKKey | SyncReason::DbusRequest => true,
            SyncReason::ProfilePollPri | SyncReason::Resume | SyncReason::PowerSupplyChanged => {
                policy_state_changed
            }
        };

        self.last_status = Some(status.clone());
        Ok(SyncOutcome {
            status,
            should_emit_signal,
        })
    }

    /// Writes a requested platform profile to sysfs (validated against available & non-blocked choices).
    /// Call `sync(SyncReason::DbusRequest)` after an optional EC settle delay to refresh MMIO/MSR.
    pub fn request_profile(&mut self, profile: Profile) -> Result<()> {
        if self.config.general.blocked_profiles.contains(&profile) {
            return Err(MifsError::Unsupported(format!(
                "profile '{}' is disabled by DMI quirk on this model because EC state 0x00 freezes \
                 hardware Fn+K (override via blocked_profiles = [] in config.toml if needed)",
                profile.as_sysfs_str()
            )));
        }
        let choices = self.effective_choices();
        if !choices.is_empty() && !choices.contains(&profile) {
            return Err(MifsError::InvalidProfile(
                profile.as_sysfs_str().to_string(),
            ));
        }
        self.profile_backend.write_profile(profile)?;
        self.last_self_profile_write = Some(Instant::now());
        Ok(())
    }

    /// Computes and requests the next profile in `choices`.
    pub fn request_cycle_profile(&mut self) -> Result<Profile> {
        let current = self.profile_backend.read_profile()?;
        let choices = self.effective_choices();
        let next = current.next_in(&choices);
        self.request_profile(next)?;
        Ok(next)
    }

    /// Sets or clears (`None`) a manual MSR power cap and immediately synchronizes MSR.
    /// Rolls back `manual_limit_watts` if synchronization fails.
    pub fn set_power_cap(&mut self, watts: Option<u32>) -> Result<SyncOutcome> {
        if let Some(w) = watts {
            validate_watts(w)?;
        }
        let prev = self.manual_limit_watts;
        self.manual_limit_watts = watts;
        match self.sync(SyncReason::DbusRequest) {
            Ok(outcome) => Ok(outcome),
            Err(err) => {
                self.manual_limit_watts = prev;
                Err(err)
            }
        }
    }

    /// Enables or disables WMI `fan_boost` and updates tracked state.
    pub fn set_fan_boost(&mut self, enabled: bool) -> Result<SyncOutcome> {
        self.profile_backend.set_fan_boost(enabled)?;
        self.fan_boost = Some(enabled);
        self.sync(SyncReason::DbusRequest)
    }

    /// Enables or disables iGPU Gaming Mode (shifts shared package TDP from CPU boost to Arc iGPU).
    /// If `[gaming].enable_fan_boost = true`, also best-effort toggles WMI `fan_boost`.
    pub fn set_igpu_gaming(&mut self, enabled: bool) -> Result<SyncOutcome> {
        self.igpu_gaming = enabled;
        if self.config.gaming.enable_fan_boost {
            match self.profile_backend.set_fan_boost(enabled) {
                Ok(()) => self.fan_boost = Some(enabled),
                Err(err) => {
                    warn!(enabled, error = %err, "failed to toggle fan_boost for iGPU Gaming Mode");
                }
            }
        }
        self.sync(SyncReason::DbusRequest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::Mutex;

    struct MockProfile {
        current: Mutex<Profile>,
        choices: Vec<Profile>,
        reject_high_perf: bool,
        fan_boost_writes: Mutex<Vec<bool>>,
    }

    impl MockProfile {
        fn new(initial: Profile, reject_high_perf: bool) -> Self {
            Self {
                current: Mutex::new(initial),
                choices: Profile::ALL.to_vec(),
                reject_high_perf,
                fan_boost_writes: Mutex::new(Vec::new()),
            }
        }
    }

    impl ProfileBackend for MockProfile {
        fn driver_name(&self) -> &str {
            "bitland-mifs-wmi"
        }
        fn profile_path(&self) -> Option<&Path> {
            None
        }
        fn read_profile(&self) -> Result<Profile> {
            Ok(*self.current.lock().unwrap())
        }
        fn read_choices(&self) -> Result<Vec<Profile>> {
            Ok(self.choices.clone())
        }
        fn write_profile(&self, profile: Profile) -> Result<()> {
            if self.reject_high_perf
                && matches!(profile, Profile::BalancedPerformance | Profile::Performance)
            {
                return Err(MifsError::ProfileRejectedByDriver {
                    profile: profile.as_sysfs_str().into(),
                    reason: "EOPNOTSUPP".into(),
                });
            }
            *self.current.lock().unwrap() = profile;
            Ok(())
        }
        fn supports_fan_boost(&self) -> bool {
            true
        }
        fn set_fan_boost(&self, enabled: bool) -> Result<()> {
            self.fan_boost_writes.lock().unwrap().push(enabled);
            Ok(())
        }
    }

    struct MockRapl {
        msr: Mutex<u32>,
        mmio: Mutex<u32>,
        writes: Mutex<Vec<u32>>,
        fail_writes: Mutex<bool>,
    }

    impl MockRapl {
        fn new(msr: u32, mmio: u32) -> Self {
            Self {
                msr: Mutex::new(msr),
                mmio: Mutex::new(mmio),
                writes: Mutex::new(Vec::new()),
                fail_writes: Mutex::new(false),
            }
        }
    }

    impl RaplBackend for MockRapl {
        fn read_msr_pl1_watts(&self) -> Result<u32> {
            Ok(*self.msr.lock().unwrap())
        }
        fn read_mmio_pl1_watts(&self) -> Result<u32> {
            Ok(*self.mmio.lock().unwrap())
        }
        fn write_msr_pl1_watts(&self, watts: u32) -> Result<()> {
            validate_watts(watts)?;
            if *self.fail_writes.lock().unwrap() {
                return Err(MifsError::Io(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "simulated sysfs write failure",
                )));
            }
            *self.msr.lock().unwrap() = watts;
            self.writes.lock().unwrap().push(watts);
            Ok(())
        }
    }

    struct MockPower {
        ac: Mutex<bool>,
    }

    impl PowerSupplyBackend for MockPower {
        fn is_ac_online(&self) -> Result<bool> {
            Ok(*self.ac.lock().unwrap())
        }
    }

    struct MockThermal(Option<i32>);

    impl ThermalBackend for MockThermal {
        fn read_cpu_temp_mc(&self) -> Option<i32> {
            self.0
        }
    }

    #[test]
    fn startup_unclamps_28w_msr_and_ac_battery_transitions_apply_caps() {
        let cfg = Config::parse_toml("[battery]\nperformance = 35\n").unwrap();
        let mut ctrl = PowerController::new(
            cfg,
            MockProfile::new(Profile::Performance, true),
            MockRapl::new(28, 55),
            MockPower {
                ac: Mutex::new(true),
            },
            MockThermal(Some(68_000)),
        );

        let startup = ctrl.sync(SyncReason::Startup).unwrap();
        assert!(!startup.should_emit_signal);
        assert_eq!(startup.status.msr_pl1_watts, 75);
        assert_eq!(startup.status.effective_pl1_watts, 55);

        // Unplug AC -> switches to Battery performance cap (35 W)
        *ctrl.power_supply_backend.ac.lock().unwrap() = false;
        let bat = ctrl.sync(SyncReason::PowerSupplyChanged).unwrap();
        assert!(bat.should_emit_signal);
        assert_eq!(bat.status.msr_pl1_watts, 35);
        assert_eq!(bat.status.effective_pl1_watts, 35);

        // Plug AC back in while hot (MMIO throttled to 45 W) -> unclamps MSR back to 75 W!
        *ctrl.power_supply_backend.ac.lock().unwrap() = true;
        *ctrl.rapl_backend.mmio.lock().unwrap() = 45;
        let ac = ctrl.sync(SyncReason::PowerSupplyChanged).unwrap();
        assert!(ac.should_emit_signal);
        assert_eq!(ac.status.msr_pl1_watts, 75);
        assert_eq!(ac.status.effective_pl1_watts, 45);
    }

    #[test]
    fn manual_cap_override_and_auto_restore() {
        let mut ctrl = PowerController::new(
            Config::default(),
            MockProfile::new(Profile::Performance, false),
            MockRapl::new(28, 63),
            MockPower {
                ac: Mutex::new(true),
            },
            MockThermal(Some(55_000)),
        );

        let capped = ctrl.set_power_cap(Some(42)).unwrap();
        assert_eq!(capped.status.msr_pl1_watts, 42);
        assert_eq!(capped.status.effective_pl1_watts, 42);
        assert_eq!(capped.status.manual_limit_watts, 42);

        // Out-of-range rejected cleanly
        assert!(ctrl.set_power_cap(Some(5)).is_err());
        assert!(ctrl.set_power_cap(Some(95)).is_err());

        // Restore auto
        let auto = ctrl.set_power_cap(None).unwrap();
        assert_eq!(auto.status.manual_limit_watts, 0);
        assert_eq!(auto.status.msr_pl1_watts, 75);
        assert_eq!(auto.status.effective_pl1_watts, 63);
    }

    #[test]
    fn eopnotsupp_and_fan_boost_tracking() {
        let mut ctrl = PowerController::new(
            Config::default(),
            MockProfile::new(Profile::LowPower, true),
            MockRapl::new(28, 25),
            MockPower {
                ac: Mutex::new(true),
            },
            MockThermal(None),
        );

        assert!(matches!(
            ctrl.request_profile(Profile::Performance),
            Err(MifsError::ProfileRejectedByDriver { .. })
        ));
        assert!(ctrl.request_profile(Profile::Balanced).is_ok());

        let fb_on = ctrl.set_fan_boost(true).unwrap();
        assert_eq!(fb_on.status.fan_boost, FAN_BOOST_ON);
        let fb_off = ctrl.set_fan_boost(false).unwrap();
        assert_eq!(fb_off.status.fan_boost, FAN_BOOST_OFF);
    }

    #[test]
    fn battery_udev_tick_with_mmio_thermal_drift_does_not_emit_osd() {
        let mut ctrl = PowerController::new(
            Config::default(),
            MockProfile::new(Profile::Performance, true),
            MockRapl::new(28, 70),
            MockPower {
                ac: Mutex::new(true),
            },
            MockThermal(Some(98_000)),
        );

        let _ = ctrl.sync(SyncReason::Startup).unwrap();

        // Simulate thermald/EC throttling MMIO from 70 W -> 45 W while a routine BAT0 udev
        // percentage tick fires without any AC/profile/MSR change.
        *ctrl.rapl_backend.mmio.lock().unwrap() = 45;
        let tick = ctrl.sync(SyncReason::PowerSupplyChanged).unwrap();
        assert!(
            !tick.should_emit_signal,
            "transient MMIO thermal drift on udev tick must not trigger spurious OSD"
        );
        assert_eq!(tick.status.msr_pl1_watts, 75);
        assert_eq!(tick.status.effective_pl1_watts, 45);
    }

    #[test]
    fn set_power_cap_rolls_back_when_rapl_write_fails() {
        let mut ctrl = PowerController::new(
            Config::default(),
            MockProfile::new(Profile::Performance, false),
            MockRapl::new(70, 63),
            MockPower {
                ac: Mutex::new(true),
            },
            MockThermal(Some(60_000)),
        );

        let initial = ctrl.set_power_cap(Some(45)).unwrap();
        assert_eq!(initial.status.manual_limit_watts, 45);

        *ctrl.rapl_backend.fail_writes.lock().unwrap() = true;
        assert!(ctrl.set_power_cap(Some(30)).is_err());

        // manual_limit_watts must have rolled back to 45 W
        let status = ctrl.current_status().unwrap();
        assert_eq!(status.manual_limit_watts, 45);
    }

    #[test]
    fn blocked_profile_is_hidden_and_rejected() {
        let cfg = Config::default().apply_dmi_quirks("Redmi Book Pro 16 2024", "TM2309");
        let mut ctrl = PowerController::new(
            cfg,
            MockProfile::new(Profile::LowPower, false),
            MockRapl::new(75, 45),
            MockPower {
                ac: Mutex::new(true),
            },
            MockThermal(Some(50_000)),
        );

        let status = ctrl.current_status().unwrap();
        assert!(!status.available_profiles.contains(&"balanced".to_string()));
        assert!(matches!(
            ctrl.request_profile(Profile::Balanced),
            Err(MifsError::Unsupported(_))
        ));
        assert_eq!(
            ctrl.request_cycle_profile().unwrap(),
            Profile::BalancedPerformance
        );
    }

    #[test]
    fn igpu_gaming_toggles_state_and_optional_fan_boost() {
        let mut cfg = Config::default();
        cfg.gaming.enable_fan_boost = true;
        let mut ctrl = PowerController::new(
            cfg,
            MockProfile::new(Profile::Performance, false),
            MockRapl::new(75, 55),
            MockPower {
                ac: Mutex::new(true),
            },
            MockThermal(Some(65_000)),
        );

        let on = ctrl.set_igpu_gaming(true).unwrap();
        assert!(on.status.igpu_gaming);
        assert!(ctrl.is_igpu_gaming());
        assert_eq!(on.status.fan_boost, FAN_BOOST_ON);

        let off = ctrl.set_igpu_gaming(false).unwrap();
        assert!(!off.status.igpu_gaming);
        assert!(!ctrl.is_igpu_gaming());
        assert_eq!(off.status.fan_boost, FAN_BOOST_OFF);
    }
}
