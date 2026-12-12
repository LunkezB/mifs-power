pub mod config;
pub mod dbus;
pub mod error;
pub mod policy;
pub mod profile;

pub use config::{
    Config, DmiQuirk, GeneralConfig, LimitRule, ProfileLimits, DEFAULT_CONFIG_PATH,
    DEFAULT_UNCLAMP_CEILING_WATTS, MAX_POWER_WATTS, MIN_POWER_WATTS,
};
pub use dbus::{
    DaemonStatus, DBUS_INTERFACE, DBUS_PATH, DBUS_SERVICE, FAN_BOOST_OFF, FAN_BOOST_ON,
    FAN_BOOST_UNKNOWN, POLKIT_ACTION_SET_FAN_BOOST, POLKIT_ACTION_SET_POWER_CAP,
    POLKIT_ACTION_SET_PROFILE, TEMP_UNAVAILABLE_MC,
};
pub use error::{MifsError, Result};
pub use policy::{
    compute_target_msr_watts, effective_limit_watts, format_osd_text, validate_watts,
};
pub use profile::{PowerSource, Profile};
