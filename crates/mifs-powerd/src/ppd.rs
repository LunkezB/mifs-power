use std::path::Path;
use std::str::FromStr;

use mifs_common::Profile;
use tracing::{debug, info, warn};
use zbus::zvariant::{OwnedValue, Value};
use zbus::{Connection, Proxy};

use crate::backend::{apply_cpu_epp_tuning, CpuTuningOptions};
use crate::dbus_service::SharedController;

const PPD_ENDPOINTS: [(&str, &str, &str); 2] = [
    (
        "org.freedesktop.UPower.PowerProfiles",
        "/org/freedesktop/UPower/PowerProfiles",
        "org.freedesktop.UPower.PowerProfiles",
    ),
    (
        "net.hadess.PowerProfiles",
        "/net/hadess/PowerProfiles",
        "net.hadess.PowerProfiles",
    ),
];

/// Optionally synchronizes `org.freedesktop.UPower.PowerProfiles` (`tuned-ppd` /
/// `power-profiles-daemon`) when `sync_power_profiles_daemon = true`, and then applies direct CPU
/// turbo/EPP tuning (if `sync_cpu_epp = true`) so `intel_pstate/no_turbo = 0` and the configured
/// HWP EPP always win even if an external PPD profile (such as `TuneD` `powersave`) toggled them.
///
/// Marks the controller's self-write timestamp before and after the D-Bus `Set` call so that
/// external `platform_profile` writebacks do not cause a `POLLPRI` loop or duplicate OSD.
pub async fn maybe_sync_ppd(
    connection: &Connection,
    controller: &SharedController,
    sysfs_root: &Path,
    profile_str: &str,
    ac_online: bool,
) {
    let (sync_epp, sync_ppd, igpu_gaming, gaming_pct, gaming_epp) = {
        let ctrl = controller.lock().await;
        let cfg = ctrl.config();
        (
            cfg.general.sync_cpu_epp,
            cfg.general.sync_power_profiles_daemon,
            ctrl.is_igpu_gaming(),
            cfg.gaming.cpu_max_perf_pct,
            cfg.gaming.epp.clone(),
        )
    };

    let Ok(profile) = Profile::from_str(profile_str) else {
        return;
    };

    if sync_ppd {
        sync_ppd_daemon(connection, controller, profile).await;
    }

    if sync_epp || igpu_gaming {
        apply_cpu_epp_tuning(
            sysfs_root,
            CpuTuningOptions {
                profile,
                ac_online,
                igpu_gaming,
                gaming_cpu_max_perf_pct: gaming_pct,
                gaming_epp: &gaming_epp,
            },
        );
    }
}

async fn sync_ppd_daemon(connection: &Connection, controller: &SharedController, profile: Profile) {
    let target = profile.as_ppd_str();

    for (dest, path, iface) in PPD_ENDPOINTS {
        let Ok(props) = Proxy::new(connection, dest, path, "org.freedesktop.DBus.Properties").await
        else {
            continue;
        };

        let current: String = match props
            .call::<_, _, OwnedValue>("Get", &(iface, "ActiveProfile"))
            .await
            .and_then(|v| String::try_from(v).map_err(zbus::Error::from))
        {
            Ok(v) => v,
            Err(err) => {
                debug!(service = dest, error = %err, "PPD service unavailable");
                continue;
            }
        };

        if current == target {
            debug!(service = dest, active = %current, "PPD ActiveProfile already in sync");
            return;
        }

        // Suppress POLLPRI echo while PPD applies the profile asynchronously.
        {
            let mut ctrl = controller.lock().await;
            ctrl.mark_external_profile_write();
        }

        match props
            .call::<_, _, ()>("Set", &(iface, "ActiveProfile", Value::from(target)))
            .await
        {
            Ok(()) => {
                {
                    let mut ctrl = controller.lock().await;
                    ctrl.mark_external_profile_write();
                }
                info!(
                    service = dest,
                    from = %current,
                    to = target,
                    hw_profile = %profile,
                    "synchronized PowerProfiles ActiveProfile"
                );
            }
            Err(err) => {
                warn!(
                    service = dest,
                    target,
                    error = %err,
                    "failed to synchronize PowerProfiles ActiveProfile"
                );
            }
        }
        return;
    }
}
