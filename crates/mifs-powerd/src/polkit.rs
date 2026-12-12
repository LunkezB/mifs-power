use std::collections::HashMap;

use mifs_common::{MifsError, Result};
use zbus::zvariant::Value;
use zbus::{Connection, Proxy};

const POLKIT_DEST: &str = "org.freedesktop.PolicyKit1";
const POLKIT_PATH: &str = "/org/freedesktop/PolicyKit1/Authority";
const POLKIT_IFACE: &str = "org.freedesktop.PolicyKit1.Authority";

/// Verifies that `sender` (D-Bus unique bus name) is authorized for `action_id`.
///
/// Root (`uid == 0`) is always permitted without round-tripping to Polkit.
/// Non-root callers are verified via `org.freedesktop.PolicyKit1.Authority.CheckAuthorization`
/// (non-interactive; active local sessions pass immediately when `allow_active=yes`).
pub async fn check_authorization(
    connection: &Connection,
    sender: &str,
    action_id: &str,
) -> Result<()> {
    let dbus_proxy = Proxy::new(
        connection,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    )
    .await?;

    let uid: u32 = dbus_proxy
        .call("GetConnectionUnixUser", &(sender,))
        .await
        .map_err(|e| MifsError::Unauthorized(format!("failed to resolve caller UID: {e}")))?;

    if uid == 0 {
        return Ok(());
    }

    let polkit_proxy = Proxy::new(connection, POLKIT_DEST, POLKIT_PATH, POLKIT_IFACE).await?;
    let mut subject_details: HashMap<&str, Value<'_>> = HashMap::new();
    subject_details.insert("name", Value::from(sender));
    let subject = ("system-bus-name", subject_details);
    let details: HashMap<&str, &str> = HashMap::new();
    // Flag 0x0 = none (non-interactive; allow_active=yes authorizes silently).
    let flags: u32 = 0;
    let cancellation_id = "";

    let (is_authorized, _is_challenge, _out_details): (bool, bool, HashMap<String, String>) =
        polkit_proxy
            .call(
                "CheckAuthorization",
                &(subject, action_id, details, flags, cancellation_id),
            )
            .await
            .map_err(|e| {
                MifsError::Unauthorized(format!("Polkit check failed for '{action_id}': {e}"))
            })?;

    if is_authorized {
        Ok(())
    } else {
        Err(MifsError::Unauthorized(format!(
            "Polkit denied action '{action_id}' for caller '{sender}' (uid {uid})"
        )))
    }
}
