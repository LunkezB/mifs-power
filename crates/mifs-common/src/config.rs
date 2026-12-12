use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::path::Path;

use crate::error::{MifsError, Result};
use crate::profile::{PowerSource, Profile};

pub const DEFAULT_CONFIG_PATH: &str = "/etc/mifs-power/config.toml";
pub const MIN_POWER_WATTS: u32 = 10;
pub const MAX_POWER_WATTS: u32 = 80;
pub const DEFAULT_UNCLAMP_CEILING_WATTS: u32 = 75;
pub const MIN_DEBOUNCE_MS: u64 = 20;
pub const MAX_DEBOUNCE_MS: u64 = 2000;
pub const MIN_CPU_MAX_PERF_PCT: u8 = 40;
pub const MAX_CPU_MAX_PERF_PCT: u8 = 100;
pub const DEFAULT_GAMING_CPU_MAX_PERF_PCT: u8 = 75;

const VALID_EPP_VALUES: [&str; 5] = [
    "default",
    "performance",
    "balance_performance",
    "balance_power",
    "power",
];

/// Per-profile MSR power limit rule.
///
/// Serializes in TOML as either `"follow_mmio"` or an integer wattage (e.g. `30`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitRule {
    /// Unclamp MSR to `max(current_mmio_w, unclamp_ceiling_w)` so EC/DPTF (`intel-rapl-mmio:0`)
    /// governs sustained power dynamically without sticking at a momentarily throttled value.
    FollowMmio,
    /// Enforce an explicit MSR cap in watts (`effective = min(MSR, MMIO)`).
    CapWatts(u32),
}

impl Serialize for LimitRule {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match *self {
            LimitRule::FollowMmio => serializer.serialize_str("follow_mmio"),
            LimitRule::CapWatts(w) => serializer.serialize_u32(w),
        }
    }
}

impl<'de> Deserialize<'de> for LimitRule {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct LimitRuleVisitor;

        impl<'de> Visitor<'de> for LimitRuleVisitor {
            type Value = LimitRule;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("\"follow_mmio\" or an integer power limit in watts (10..=80)")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                match v.trim().to_ascii_lowercase().as_str() {
                    "follow_mmio" | "auto" => Ok(LimitRule::FollowMmio),
                    other => Err(E::custom(format!(
                        "invalid limit rule '{other}' (expected \"follow_mmio\" or integer watts)"
                    ))),
                }
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<Self::Value, E> {
                let watts = u32::try_from(v)
                    .map_err(|_| E::custom(format!("power limit {v} W is out of range")))?;
                Ok(LimitRule::CapWatts(watts))
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<Self::Value, E> {
                let watts = u32::try_from(v)
                    .map_err(|_| E::custom(format!("power limit {v} W is out of range")))?;
                Ok(LimitRule::CapWatts(watts))
            }
        }

        deserializer.deserialize_any(LimitRuleVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GeneralConfig {
    /// Ceiling in watts used to unclamp MSR in `follow_mmio` mode.
    /// Defaults to 75 W (matches cold MMIO ceiling observed on Redmi Book Pro 16 2024).
    pub unclamp_ceiling_w: u32,
    /// Debounce window (ms) after Fn+K / udev / POLLPRI events to let EC settle MMIO PL1.
    pub debounce_ms: u64,
    /// Linux input keycode name emitted by Fn+K (e.g. `KEY_PERFORMANCE` via `redmi_wmi`).
    pub fn_k_keycode: String,
    /// Also watch `platform-profile-0/profile` via POLLPRI as a complementary trigger.
    pub enable_pollpri: bool,
    /// Directly synchronize `intel_pstate/no_turbo` and `cpufreq` `energy_performance_preference`
    /// with the active hardware profile and AC/Battery state (distro-agnostic, zero PPD conflicts).
    pub sync_cpu_epp: bool,
    /// Optional: synchronize `org.freedesktop.UPower.PowerProfiles` (`tuned-ppd` / PPD) on Fn+K.
    /// Disabled by default because stock `TuneD` rolls back `platform_profile` to `low-power`/`balanced`
    /// on profile transitions, clobbering `performance` (and freezing Fn+K on TM2309) unless the
    /// optional `TuneD` override (`contrib/fedora-tuned/`) or DKMS kernel fix is installed.
    pub sync_power_profiles_daemon: bool,
    /// Platform profiles blocked from programmatic selection (e.g. `["balanced"]` on TM2309,
    /// where writing WMI `0x00` freezes hardware `Fn + K`). Filtered from `available_profiles`
    /// in the tray menu and rejected by `SetProfile`.
    pub blocked_profiles: Vec<Profile>,
    /// Rebind WMI event GUID `46C93E13-EE9B-4262-8488-563BCA757FEF` from `bitland-mifs-wmi` to
    /// `redmi-wmi` at daemon startup if `bitland-mifs-wmi` won the kernel boot race.
    /// Needed on Xiaomi TM2309 because `bitland_mifs_wmi_notify()` expects event `0x0f` and drops
    /// Xiaomi's `0x16` `Fn + K` events, whereas `redmi-wmi` emits `KEY_PERFORMANCE`.
    pub prefer_redmi_wmi_events: bool,
    /// Expected platform-profile driver name in `/sys/class/platform-profile/*/name`.
    pub driver_name: String,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            unclamp_ceiling_w: DEFAULT_UNCLAMP_CEILING_WATTS,
            debounce_ms: 150,
            fn_k_keycode: "KEY_PERFORMANCE".to_string(),
            enable_pollpri: true,
            sync_cpu_epp: true,
            sync_power_profiles_daemon: false,
            blocked_profiles: Vec::new(),
            prefer_redmi_wmi_events: false,
            driver_name: "bitland-mifs-wmi".to_string(),
        }
    }
}

/// Tracks which `[general]` fields were explicitly specified by the user in TOML,
/// so explicit user overrides always take precedence over built-in/DMI model quirks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ExplicitGeneral {
    unclamp_ceiling_w: bool,
    debounce_ms: bool,
    fn_k_keycode: bool,
    blocked_profiles: bool,
    prefer_redmi_wmi_events: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProfileLimits {
    pub low_power: LimitRule,
    pub balanced: LimitRule,
    pub balanced_performance: LimitRule,
    pub performance: LimitRule,
}

impl ProfileLimits {
    pub const fn default_ac() -> Self {
        Self {
            low_power: LimitRule::FollowMmio,
            balanced: LimitRule::FollowMmio,
            balanced_performance: LimitRule::FollowMmio,
            performance: LimitRule::FollowMmio,
        }
    }

    pub const fn default_battery() -> Self {
        Self {
            low_power: LimitRule::FollowMmio,
            balanced: LimitRule::FollowMmio,
            balanced_performance: LimitRule::FollowMmio,
            performance: LimitRule::FollowMmio,
        }
    }

    pub const fn for_profile(&self, profile: Profile) -> LimitRule {
        match profile {
            Profile::LowPower => self.low_power,
            Profile::Balanced => self.balanced,
            Profile::BalancedPerformance => self.balanced_performance,
            Profile::Performance => self.performance,
        }
    }

    fn validate(&self, section: &str) -> Result<()> {
        for (name, rule) in [
            ("low_power", self.low_power),
            ("balanced", self.balanced),
            ("balanced_performance", self.balanced_performance),
            ("performance", self.performance),
        ] {
            if let LimitRule::CapWatts(w) = rule {
                if !(MIN_POWER_WATTS..=MAX_POWER_WATTS).contains(&w) {
                    return Err(MifsError::Config(format!(
                        "[{section}].{name} = {w} W is outside safe bounds [{MIN_POWER_WATTS}..={MAX_POWER_WATTS} W]"
                    )));
                }
            }
        }
        Ok(())
    }
}

/// Optional per-model DMI quirk defaults (applied only for `[general]` fields not explicitly
/// overridden by the user).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DmiQuirk {
    pub product_contains: Option<String>,
    pub board_contains: Option<String>,
    pub unclamp_ceiling_w: Option<u32>,
    pub debounce_ms: Option<u64>,
    pub fn_k_keycode: Option<String>,
    pub blocked_profiles: Option<Vec<Profile>>,
    pub prefer_redmi_wmi_events: Option<bool>,
    pub note: Option<String>,
}

impl DmiQuirk {
    pub fn matches(&self, product_name: &str, board_name: &str) -> bool {
        let product_ok = self
            .product_contains
            .as_deref()
            .is_none_or(|needle| product_name.contains(needle));
        let board_ok = self
            .board_contains
            .as_deref()
            .is_none_or(|needle| board_name.contains(needle));
        (self.product_contains.is_some() || self.board_contains.is_some()) && product_ok && board_ok
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawGeneralConfig {
    unclamp_ceiling_w: Option<u32>,
    debounce_ms: Option<u64>,
    fn_k_keycode: Option<String>,
    enable_pollpri: Option<bool>,
    sync_cpu_epp: Option<bool>,
    sync_power_profiles_daemon: Option<bool>,
    blocked_profiles: Option<Vec<Profile>>,
    prefer_redmi_wmi_events: Option<bool>,
    driver_name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawProfileLimits {
    low_power: Option<LimitRule>,
    balanced: Option<LimitRule>,
    balanced_performance: Option<LimitRule>,
    performance: Option<LimitRule>,
}

impl RawProfileLimits {
    fn resolve(self, defaults: ProfileLimits) -> ProfileLimits {
        ProfileLimits {
            low_power: self.low_power.unwrap_or(defaults.low_power),
            balanced: self.balanced.unwrap_or(defaults.balanced),
            balanced_performance: self
                .balanced_performance
                .unwrap_or(defaults.balanced_performance),
            performance: self.performance.unwrap_or(defaults.performance),
        }
    }
}

/// Settings applied while `iGPU Gaming Mode` is active.
///
/// Caps CPU package boost via `intel_pstate/max_perf_pct` and sets a calmer HWP EPP so more of
/// the shared package TDP budget (e.g. 55 W on AC) flows to the integrated Intel Arc GPU.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GamingConfig {
    /// Value written to `intel_pstate/max_perf_pct` while iGPU Gaming Mode is active (40..=100).
    pub cpu_max_perf_pct: u8,
    /// CPU HWP `energy_performance_preference` while iGPU Gaming Mode is active.
    pub epp: String,
    /// Optional: also toggle WMI `fan_boost` when entering/leaving iGPU Gaming Mode.
    pub enable_fan_boost: bool,
}

impl Default for GamingConfig {
    fn default() -> Self {
        Self {
            cpu_max_perf_pct: DEFAULT_GAMING_CPU_MAX_PERF_PCT,
            epp: "balance_performance".to_string(),
            enable_fan_boost: false,
        }
    }
}

impl GamingConfig {
    fn validate(&self) -> Result<()> {
        if !(MIN_CPU_MAX_PERF_PCT..=MAX_CPU_MAX_PERF_PCT).contains(&self.cpu_max_perf_pct) {
            return Err(MifsError::Config(format!(
                "[gaming].cpu_max_perf_pct = {} is outside safe bounds [{MIN_CPU_MAX_PERF_PCT}..={MAX_CPU_MAX_PERF_PCT}]",
                self.cpu_max_perf_pct
            )));
        }
        let epp = self.epp.trim();
        if !VALID_EPP_VALUES.contains(&epp) {
            return Err(MifsError::Config(format!(
                "[gaming].epp = '{epp}' is invalid (expected one of: {})",
                VALID_EPP_VALUES.join(", ")
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawConfig {
    general: RawGeneralConfig,
    ac: RawProfileLimits,
    battery: RawProfileLimits,
    gaming: GamingConfig,
    quirks: Option<Vec<DmiQuirk>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Config {
    pub general: GeneralConfig,
    pub ac: ProfileLimits,
    pub battery: ProfileLimits,
    pub gaming: GamingConfig,
    pub quirks: Vec<DmiQuirk>,
    #[serde(skip)]
    explicit_general: ExplicitGeneral,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            general: GeneralConfig::default(),
            ac: ProfileLimits::default_ac(),
            battery: ProfileLimits::default_battery(),
            gaming: GamingConfig::default(),
            quirks: vec![DmiQuirk {
                product_contains: Some("Redmi Book Pro 16 2024".to_string()),
                board_contains: Some("TM2309".to_string()),
                unclamp_ceiling_w: Some(75),
                debounce_ms: Some(150),
                fn_k_keycode: Some("KEY_PERFORMANCE".to_string()),
                blocked_profiles: Some(vec![Profile::Balanced]),
                prefer_redmi_wmi_events: Some(true),
                note: Some(
                    "Xiaomi Redmi Book Pro 16 2024 (Meteor Lake-H, USB-C only; WMI balanced 0x00 freezes Fn+K; redmi-wmi owns 0x16 Fn+K events)".to_string(),
                ),
            }],
            explicit_general: ExplicitGeneral::default(),
        }
    }
}

impl Config {
    pub fn parse_toml(content: &str) -> Result<Self> {
        let raw: RawConfig = toml::from_str(content)
            .map_err(|e| MifsError::Config(format!("failed to parse TOML: {e}")))?;

        let def_general = GeneralConfig::default();
        let explicit_general = ExplicitGeneral {
            unclamp_ceiling_w: raw.general.unclamp_ceiling_w.is_some(),
            debounce_ms: raw.general.debounce_ms.is_some(),
            fn_k_keycode: raw.general.fn_k_keycode.is_some(),
            blocked_profiles: raw.general.blocked_profiles.is_some(),
            prefer_redmi_wmi_events: raw.general.prefer_redmi_wmi_events.is_some(),
        };

        let general = GeneralConfig {
            unclamp_ceiling_w: raw
                .general
                .unclamp_ceiling_w
                .unwrap_or(def_general.unclamp_ceiling_w),
            debounce_ms: raw.general.debounce_ms.unwrap_or(def_general.debounce_ms),
            fn_k_keycode: raw.general.fn_k_keycode.unwrap_or(def_general.fn_k_keycode),
            enable_pollpri: raw
                .general
                .enable_pollpri
                .unwrap_or(def_general.enable_pollpri),
            sync_cpu_epp: raw.general.sync_cpu_epp.unwrap_or(def_general.sync_cpu_epp),
            sync_power_profiles_daemon: raw
                .general
                .sync_power_profiles_daemon
                .unwrap_or(def_general.sync_power_profiles_daemon),
            blocked_profiles: raw
                .general
                .blocked_profiles
                .unwrap_or(def_general.blocked_profiles),
            prefer_redmi_wmi_events: raw
                .general
                .prefer_redmi_wmi_events
                .unwrap_or(def_general.prefer_redmi_wmi_events),
            driver_name: raw.general.driver_name.unwrap_or(def_general.driver_name),
        };

        let ac = raw.ac.resolve(ProfileLimits::default_ac());
        let battery = raw.battery.resolve(ProfileLimits::default_battery());
        let mut gaming = raw.gaming;
        gaming.epp = gaming.epp.trim().to_string();
        let quirks = raw.quirks.unwrap_or_else(|| Self::default().quirks);

        let cfg = Self {
            general,
            ac,
            battery,
            gaming,
            quirks,
            explicit_general,
        };
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn load_or_default(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(content) => Self::parse_toml(&content),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(MifsError::Io(err)),
        }
    }

    pub fn validate(&self) -> Result<()> {
        if !(MIN_POWER_WATTS..=MAX_POWER_WATTS).contains(&self.general.unclamp_ceiling_w) {
            return Err(MifsError::Config(format!(
                "[general].unclamp_ceiling_w = {} W is outside safe bounds [{MIN_POWER_WATTS}..={MAX_POWER_WATTS} W]",
                self.general.unclamp_ceiling_w
            )));
        }
        if !(MIN_DEBOUNCE_MS..=MAX_DEBOUNCE_MS).contains(&self.general.debounce_ms) {
            return Err(MifsError::Config(format!(
                "[general].debounce_ms = {} ms is outside [{MIN_DEBOUNCE_MS}..={MAX_DEBOUNCE_MS} ms]",
                self.general.debounce_ms
            )));
        }
        if self.general.driver_name.trim().is_empty() {
            return Err(MifsError::Config(
                "[general].driver_name must not be empty".to_string(),
            ));
        }
        self.ac.validate("ac")?;
        self.battery.validate("battery")?;
        self.gaming.validate()?;
        for (idx, q) in self.quirks.iter().enumerate() {
            if let Some(w) = q.unclamp_ceiling_w {
                if !(MIN_POWER_WATTS..=MAX_POWER_WATTS).contains(&w) {
                    return Err(MifsError::Config(format!(
                        "quirks[{idx}].unclamp_ceiling_w = {w} W is outside [{MIN_POWER_WATTS}..={MAX_POWER_WATTS} W]"
                    )));
                }
            }
            if let Some(ms) = q.debounce_ms {
                if !(MIN_DEBOUNCE_MS..=MAX_DEBOUNCE_MS).contains(&ms) {
                    return Err(MifsError::Config(format!(
                        "quirks[{idx}].debounce_ms = {ms} ms is outside [{MIN_DEBOUNCE_MS}..={MAX_DEBOUNCE_MS} ms]"
                    )));
                }
            }
        }
        Ok(())
    }

    /// Returns a clone with matching built-in and configured DMI quirk defaults applied.
    /// Precedence (lowest to highest): built-in defaults -> built-in DMI quirks ->
    /// user `[[quirks]]` -> explicit `[general]` fields.
    pub fn apply_dmi_quirks(&self, product_name: &str, board_name: &str) -> Self {
        let mut resolved = self.clone();
        let builtin = Self::default().quirks;
        for quirk in builtin.iter().chain(self.quirks.iter()) {
            if quirk.matches(product_name, board_name) {
                if !self.explicit_general.unclamp_ceiling_w {
                    if let Some(w) = quirk.unclamp_ceiling_w {
                        resolved.general.unclamp_ceiling_w = w;
                    }
                }
                if !self.explicit_general.debounce_ms {
                    if let Some(ms) = quirk.debounce_ms {
                        resolved.general.debounce_ms = ms;
                    }
                }
                if !self.explicit_general.fn_k_keycode {
                    if let Some(ref kc) = quirk.fn_k_keycode {
                        resolved.general.fn_k_keycode.clone_from(kc);
                    }
                }
                if !self.explicit_general.blocked_profiles {
                    if let Some(ref blocked) = quirk.blocked_profiles {
                        resolved.general.blocked_profiles.clone_from(blocked);
                    }
                }
                if !self.explicit_general.prefer_redmi_wmi_events {
                    if let Some(prefer) = quirk.prefer_redmi_wmi_events {
                        resolved.general.prefer_redmi_wmi_events = prefer;
                    }
                }
            }
        }
        resolved
    }

    pub const fn rule_for(&self, source: PowerSource, profile: Profile) -> LimitRule {
        match source {
            PowerSource::Ac => self.ac.for_profile(profile),
            PowerSource::Battery => self.battery.for_profile(profile),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid() {
        let cfg = Config::default();
        assert!(cfg.validate().is_ok());
        assert_eq!(cfg.general.unclamp_ceiling_w, 75);
        assert_eq!(cfg.general.debounce_ms, 150);
        assert_eq!(cfg.general.fn_k_keycode, "KEY_PERFORMANCE");
        assert_eq!(
            cfg.rule_for(PowerSource::Ac, Profile::Performance),
            LimitRule::FollowMmio
        );
        assert_eq!(
            cfg.rule_for(PowerSource::Battery, Profile::Performance),
            LimitRule::FollowMmio
        );
    }

    #[test]
    fn parse_partial_sections_and_reject_unsafe_watts() {
        // Partial [ac] and [battery] sections inherit defaults for omitted profiles
        let partial = r#"
[ac]
balanced = 45

[battery]
performance = 32
"#;
        let cfg = Config::parse_toml(partial).unwrap();
        assert_eq!(
            cfg.rule_for(PowerSource::Ac, Profile::Balanced),
            LimitRule::CapWatts(45)
        );
        assert_eq!(
            cfg.rule_for(PowerSource::Ac, Profile::Performance),
            LimitRule::FollowMmio
        );
        assert_eq!(
            cfg.rule_for(PowerSource::Battery, Profile::Performance),
            LimitRule::CapWatts(32)
        );
        assert_eq!(
            cfg.rule_for(PowerSource::Battery, Profile::LowPower),
            LimitRule::FollowMmio
        );

        let bad_high = "[battery]\nperformance = 150\n";
        assert!(Config::parse_toml(bad_high).is_err());

        let bad_low = "[ac]\nlow_power = 5\n";
        assert!(Config::parse_toml(bad_low).is_err());
    }

    #[test]
    fn explicit_user_general_overrides_survive_dmi_quirks() {
        let user_toml = r#"
[general]
unclamp_ceiling_w = 58
debounce_ms = 120
fn_k_keycode = "KEY_PROG3"
"#;
        let cfg = Config::parse_toml(user_toml).unwrap();
        let resolved = cfg.apply_dmi_quirks("Redmi Book Pro 16 2024", "TM2309");
        assert_eq!(resolved.general.unclamp_ceiling_w, 58);
        assert_eq!(resolved.general.debounce_ms, 120);
        assert_eq!(resolved.general.fn_k_keycode, "KEY_PROG3");
    }

    #[test]
    fn omitted_general_fields_inherit_matching_dmi_quirk() {
        let custom_quirk = r#"
[[quirks]]
product_contains = "Redmi Book Pro 16 2024"
board_contains = "TM2309"
unclamp_ceiling_w = 65
debounce_ms = 250
fn_k_keycode = "KEY_PROG2"
"#;
        let cfg = Config::parse_toml(custom_quirk).unwrap();
        let matched = cfg.apply_dmi_quirks("Redmi Book Pro 16 2024", "TM2309");
        assert_eq!(matched.general.unclamp_ceiling_w, 65);
        assert_eq!(matched.general.debounce_ms, 250);
        assert_eq!(matched.general.fn_k_keycode, "KEY_PROG2");

        let unmatched = cfg.apply_dmi_quirks("Other Laptop", "OTHER");
        assert_eq!(unmatched.general.unclamp_ceiling_w, 75);
        assert_eq!(unmatched.general.debounce_ms, 150);
        assert_eq!(unmatched.general.fn_k_keycode, "KEY_PERFORMANCE");
    }

    #[test]
    fn shipped_default_config_toml_is_valid() {
        let shipped = include_str!("../../../data/config.toml");
        let cfg = Config::parse_toml(shipped).unwrap();
        assert_eq!(cfg.general.unclamp_ceiling_w, 75);
        assert_eq!(cfg.general.debounce_ms, 150);
        assert_eq!(cfg.general.fn_k_keycode, "KEY_PERFORMANCE");
        assert_eq!(cfg.quirks.len(), 1);
    }

    #[test]
    fn rejects_unknown_toml_keys() {
        // Hyphenated typo in [battery]
        assert!(Config::parse_toml("[battery]\nlow-power = 20\n").is_err());
        // Unknown key in [general]
        assert!(Config::parse_toml("[general]\nunknown_option = 1\n").is_err());
        // Unknown top-level section
        assert!(Config::parse_toml("[unknown_section]\nfoo = 1\n").is_err());
        // Unknown key in [gaming]
        assert!(Config::parse_toml("[gaming]\nfoo = 1\n").is_err());
    }

    #[test]
    fn gaming_config_parses_and_validates_bounds() {
        let cfg = Config::parse_toml(
            "[gaming]\ncpu_max_perf_pct = 80\nepp = \"balance_power\"\nenable_fan_boost = true\n",
        )
        .unwrap();
        assert_eq!(cfg.gaming.cpu_max_perf_pct, 80);
        assert_eq!(cfg.gaming.epp, "balance_power");
        assert!(cfg.gaming.enable_fan_boost);

        assert!(Config::parse_toml("[gaming]\ncpu_max_perf_pct = 20\n").is_err());
        assert!(Config::parse_toml("[gaming]\ncpu_max_perf_pct = 105\n").is_err());
        assert!(Config::parse_toml("[gaming]\nepp = \"invalid_epp\"\n").is_err());
    }

    #[test]
    fn v1_0_config_without_prefer_redmi_inherits_builtin_tm2309_quirk() {
        let legacy = r#"
[[quirks]]
product_contains = "Redmi Book Pro 16 2024"
board_contains = "TM2309"
blocked_profiles = ["balanced"]
"#;
        let cfg = Config::parse_toml(legacy).unwrap();
        let tm2309 = cfg.apply_dmi_quirks("Redmi Book Pro 16 2024", "TM2309");
        assert!(tm2309.general.prefer_redmi_wmi_events);
        assert_eq!(tm2309.general.blocked_profiles, vec![Profile::Balanced]);

        // Explicit [general] override still wins
        let disabled = Config::parse_toml("[general]\nprefer_redmi_wmi_events = false\n")
            .unwrap()
            .apply_dmi_quirks("Redmi Book Pro 16 2024", "TM2309");
        assert!(!disabled.general.prefer_redmi_wmi_events);

        // Other laptops keep false
        let other = cfg.apply_dmi_quirks("Other Laptop", "OTHER");
        assert!(!other.general.prefer_redmi_wmi_events);
    }
}
