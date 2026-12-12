use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use mifs_common::{
    DaemonStatus, Profile, POLKIT_ACTION_SET_FAN_BOOST, POLKIT_ACTION_SET_GAMING_MODE,
    POLKIT_ACTION_SET_POWER_CAP, POLKIT_ACTION_SET_PROFILE,
};
use tokio::sync::Mutex;
use zbus::message::Header;
use zbus::object_server::SignalEmitter;
use zbus::{fdo, Connection};

use crate::backend::{
    apply_cpu_epp_tuning, CpuTuningOptions, SysfsPowerSupplyBackend, SysfsProfileBackend,
    SysfsRaplBackend, SysfsThermalBackend,
};
use crate::controller::{PowerController, SyncReason};
use crate::polkit;
use crate::ppd;

pub type SharedController = Arc<
    Mutex<
        PowerController<
            SysfsProfileBackend,
            SysfsRaplBackend,
            SysfsPowerSupplyBackend,
            SysfsThermalBackend,
        >,
    >,
>;

pub struct DaemonInterface {
    controller: SharedController,
    sysfs_root: PathBuf,
}

impl DaemonInterface {
    pub fn new(controller: SharedController, sysfs_root: PathBuf) -> Self {
        Self {
            controller,
            sysfs_root,
        }
    }

    fn to_fdo_error(err: mifs_common::MifsError) -> fdo::Error {
        match err {
            mifs_common::MifsError::Unauthorized(msg) => fdo::Error::AccessDenied(msg),
            mifs_common::MifsError::InvalidProfile(msg) => fdo::Error::InvalidArgs(msg),
            mifs_common::MifsError::PowerOutOfRange { .. } => {
                fdo::Error::InvalidArgs(err.to_string())
            }
            mifs_common::MifsError::ProfileRejectedByDriver { .. }
            | mifs_common::MifsError::Unsupported(_) => fdo::Error::NotSupported(err.to_string()),
            other => fdo::Error::Failed(other.to_string()),
        }
    }

    fn extract_sender<'a>(header: &'a Header<'a>) -> std::result::Result<&'a str, fdo::Error> {
        header
            .sender()
            .map(zbus::names::UniqueName::as_str)
            .ok_or_else(|| fdo::Error::AccessDenied("missing D-Bus message sender".to_string()))
    }

    async fn finish_profile_change(
        &self,
        settle_ms: u64,
        conn: &Connection,
        emitter: &SignalEmitter<'_>,
    ) -> fdo::Result<DaemonStatus> {
        // Allow EC to settle MMIO PL1 before reading back and syncing MSR.
        tokio::time::sleep(Duration::from_millis(settle_ms)).await;

        let outcome = {
            let mut ctrl = self.controller.lock().await;
            ctrl.sync(SyncReason::DbusRequest)
                .map_err(Self::to_fdo_error)?
        };

        emit_status_signals(emitter, &outcome.status).await;
        ppd::maybe_sync_ppd(
            conn,
            &self.controller,
            &self.sysfs_root,
            &outcome.status.profile,
            outcome.status.ac_online,
        )
        .await;
        Ok(outcome.status)
    }
}

#[zbus::interface(name = "org.mifspower.Daemon1")]
impl DaemonInterface {
    async fn get_status(&self) -> fdo::Result<DaemonStatus> {
        let ctrl = self.controller.lock().await;
        ctrl.current_status().map_err(Self::to_fdo_error)
    }

    async fn set_profile(
        &self,
        profile: &str,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<DaemonStatus> {
        let sender = Self::extract_sender(&header)?;
        polkit::check_authorization(conn, sender, POLKIT_ACTION_SET_PROFILE)
            .await
            .map_err(Self::to_fdo_error)?;

        let parsed = Profile::from_str(profile).map_err(Self::to_fdo_error)?;
        let settle_ms = {
            let mut ctrl = self.controller.lock().await;
            ctrl.request_profile(parsed).map_err(Self::to_fdo_error)?;
            ctrl.config().general.debounce_ms
        };

        self.finish_profile_change(settle_ms, conn, &emitter).await
    }

    async fn cycle_profile(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<DaemonStatus> {
        let sender = Self::extract_sender(&header)?;
        polkit::check_authorization(conn, sender, POLKIT_ACTION_SET_PROFILE)
            .await
            .map_err(Self::to_fdo_error)?;

        let settle_ms = {
            let mut ctrl = self.controller.lock().await;
            ctrl.request_cycle_profile().map_err(Self::to_fdo_error)?;
            ctrl.config().general.debounce_ms
        };

        self.finish_profile_change(settle_ms, conn, &emitter).await
    }

    /// Sets manual MSR power cap in watts (`0` restores automatic policy mode).
    async fn set_power_cap(
        &self,
        watts: u32,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<DaemonStatus> {
        let sender = Self::extract_sender(&header)?;
        polkit::check_authorization(conn, sender, POLKIT_ACTION_SET_POWER_CAP)
            .await
            .map_err(Self::to_fdo_error)?;

        let override_opt = if watts == 0 { None } else { Some(watts) };
        let outcome = {
            let mut ctrl = self.controller.lock().await;
            ctrl.set_power_cap(override_opt)
                .map_err(Self::to_fdo_error)?
        };

        emit_status_signals(&emitter, &outcome.status).await;
        Ok(outcome.status)
    }

    async fn set_fan_boost(
        &self,
        enabled: bool,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<DaemonStatus> {
        let sender = Self::extract_sender(&header)?;
        polkit::check_authorization(conn, sender, POLKIT_ACTION_SET_FAN_BOOST)
            .await
            .map_err(Self::to_fdo_error)?;

        let outcome = {
            let mut ctrl = self.controller.lock().await;
            ctrl.set_fan_boost(enabled).map_err(Self::to_fdo_error)?
        };

        emit_status_signals(&emitter, &outcome.status).await;
        Ok(outcome.status)
    }

    async fn set_igpu_gaming(
        &self,
        enabled: bool,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<DaemonStatus> {
        let sender = Self::extract_sender(&header)?;
        polkit::check_authorization(conn, sender, POLKIT_ACTION_SET_GAMING_MODE)
            .await
            .map_err(Self::to_fdo_error)?;

        let (outcome, gaming_pct, gaming_epp) = {
            let mut ctrl = self.controller.lock().await;
            let outcome = ctrl.set_igpu_gaming(enabled).map_err(Self::to_fdo_error)?;
            let pct = ctrl.config().gaming.cpu_max_perf_pct;
            let epp = ctrl.config().gaming.epp.clone();
            (outcome, pct, epp)
        };

        if let Ok(profile) = Profile::from_str(&outcome.status.profile) {
            apply_cpu_epp_tuning(
                &self.sysfs_root,
                CpuTuningOptions {
                    profile,
                    ac_online: outcome.status.ac_online,
                    igpu_gaming: enabled,
                    gaming_cpu_max_perf_pct: gaming_pct,
                    gaming_epp: &gaming_epp,
                },
            );
        }

        emit_status_signals(&emitter, &outcome.status).await;
        Ok(outcome.status)
    }

    #[zbus(signal)]
    pub async fn state_changed(
        emitter: &SignalEmitter<'_>,
        status: DaemonStatus,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn profile_changed(
        emitter: &SignalEmitter<'_>,
        profile: &str,
        mmio_w: u32,
        msr_w: u32,
        ac_online: bool,
        fan_boost: i8,
    ) -> zbus::Result<()>;
}

pub async fn emit_status_signals(emitter: &SignalEmitter<'_>, status: &DaemonStatus) {
    if let Err(err) = DaemonInterface::state_changed(emitter, status.clone()).await {
        tracing::warn!(error = %err, "failed to emit StateChanged signal");
    }
    if let Err(err) = DaemonInterface::profile_changed(
        emitter,
        &status.profile,
        status.mmio_pl1_watts,
        status.msr_pl1_watts,
        status.ac_online,
        status.fan_boost,
    )
    .await
    {
        tracing::warn!(error = %err, "failed to emit ProfileChanged signal");
    }
}
