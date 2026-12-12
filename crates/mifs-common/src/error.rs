use thiserror::Error;

pub type Result<T> = std::result::Result<T, MifsError>;

#[derive(Debug, Error)]
pub enum MifsError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("configuration error: {0}")]
    Config(String),

    #[error(
        "invalid profile '{0}' (expected: low-power, balanced, balanced-performance, performance)"
    )]
    InvalidProfile(String),

    #[error("power limit {watts} W is out of safe bounds [{min}..={max} W]")]
    PowerOutOfRange { watts: u32, min: u32, max: u32 },

    #[error("hardware interface not found: {0}")]
    HardwareNotFound(String),

    #[error("driver rejected profile '{profile}': {reason}")]
    ProfileRejectedByDriver { profile: String, reason: String },

    #[error("operation not supported: {0}")]
    Unsupported(String),

    #[error("authorization denied: {0}")]
    Unauthorized(String),

    #[error("D-Bus error: {0}")]
    Dbus(#[from] zbus::Error),
}
