use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use mifs_common::{Config, DBUS_PATH, DBUS_SERVICE, DEFAULT_CONFIG_PATH};
use mifs_powerd::backend::{
    ensure_redmi_wmi_event_binding, read_dmi_ids, restore_cpu_max_perf, ProfileBackend,
    SysfsPowerSupplyBackend, SysfsProfileBackend, SysfsRaplBackend, SysfsThermalBackend,
};
use mifs_powerd::controller::{PowerController, SyncReason};
use mifs_powerd::dbus_service::{emit_status_signals, DaemonInterface, SharedController};
use mifs_powerd::events::{
    parse_keycode, spawn_evdev_watchers, spawn_logind_resume_watcher,
    spawn_profile_pollpri_watcher, spawn_udev_power_supply_watcher, DaemonEvent,
};
use mifs_powerd::ppd;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::{mpsc, Mutex};
use tracing::{debug, error, info, warn};
use zbus::connection::Builder;

#[derive(Debug, Parser)]
#[command(
    name = "mifs-powerd",
    version,
    about = "System power & RAPL daemon for bitland-mifs-wmi laptops"
)]
struct Args {
    /// Path to configuration file.
    #[arg(short, long, default_value = DEFAULT_CONFIG_PATH)]
    config: PathBuf,

    /// Root of sysfs (override only for testing).
    #[arg(long, default_value = "/sys")]
    sysfs_root: PathBuf,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let args = Args::parse();
    if let Err(err) = run(args).await {
        error!(error = %err, "mifs-powerd fatal error");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

async fn run(args: Args) -> mifs_common::Result<()> {
    let raw_cfg = Config::load_or_default(&args.config)?;
    let (product, board) = read_dmi_ids(&args.sysfs_root);
    let config = raw_cfg.apply_dmi_quirks(&product, &board);
    info!(
        config = %args.config.display(),
        product = %product,
        board = %board,
        unclamp_ceiling_w = config.general.unclamp_ceiling_w,
        debounce_ms = config.general.debounce_ms,
        fn_k_keycode = %config.general.fn_k_keycode,
        "starting mifs-powerd"
    );

    let profile_backend =
        SysfsProfileBackend::discover(&args.sysfs_root, &config.general.driver_name)?;
    let profile_path = profile_backend.profile_path().map(PathBuf::from);
    let rapl_backend = SysfsRaplBackend::discover(&args.sysfs_root)?;
    let power_supply_backend = SysfsPowerSupplyBackend::new(&args.sysfs_root);
    let thermal_backend = SysfsThermalBackend::new(&args.sysfs_root);

    let mut controller = PowerController::new(
        config.clone(),
        profile_backend,
        rapl_backend,
        power_supply_backend,
        thermal_backend,
    );

    // Initial startup sync: lifts the 28 W MSR clamp immediately at boot.
    let initial = controller.sync(SyncReason::Startup)?;
    info!(
        profile = %initial.status.profile,
        mmio_w = initial.status.mmio_pl1_watts,
        msr_w = initial.status.msr_pl1_watts,
        effective_w = initial.status.effective_pl1_watts,
        ac_online = initial.status.ac_online,
        "initial RAPL policy synchronized"
    );

    let shared: SharedController = Arc::new(Mutex::new(controller));
    let iface = DaemonInterface::new(Arc::clone(&shared), args.sysfs_root.clone());

    let connection = Builder::system()?
        .name(DBUS_SERVICE)?
        .serve_at(DBUS_PATH, iface)?
        .build()
        .await?;
    info!(
        service = DBUS_SERVICE,
        path = DBUS_PATH,
        "D-Bus service registered"
    );

    // Synchronize tuned-ppd / KDE Power & Battery slider with current hardware profile on startup.
    ppd::maybe_sync_ppd(
        &connection,
        &shared,
        &args.sysfs_root,
        &initial.status.profile,
        initial.status.ac_online,
    )
    .await;

    let (tx, mut rx) = mpsc::channel::<DaemonEvent>(64);

    // On Xiaomi TM2309, ensure redmi-wmi owns WMI event GUID 46C93E13-... (so KEY_PERFORMANCE works
    // even when bitland-mifs-wmi loaded first during boot).
    if config.general.prefer_redmi_wmi_events && ensure_redmi_wmi_event_binding(&args.sysfs_root) {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // Trigger 2: Fn+K via evdev (zero-polling AsyncFd)
    if let Some(keycode) = parse_keycode(&config.general.fn_k_keycode) {
        spawn_evdev_watchers(keycode, tx.clone());
    } else {
        warn!(
            keycode = %config.general.fn_k_keycode,
            "unrecognized fn_k_keycode in config; Fn+K evdev watcher disabled"
        );
    }

    // Trigger 3: Optional POLLPRI on platform-profile-0/profile
    if config.general.enable_pollpri {
        if let Some(path) = profile_path {
            spawn_profile_pollpri_watcher(path, tx.clone());
        }
    }

    // Trigger 4: logind PrepareForSleep(false)
    spawn_logind_resume_watcher(connection.clone(), tx.clone());

    // Trigger 5: udev power_supply (AC <-> Battery)
    spawn_udev_power_supply_watcher(tx.clone());

    let mut sigterm = signal(SignalKind::terminate())?;
    let mut sigint = signal(SignalKind::interrupt())?;

    let debounce = Duration::from_millis(config.general.debounce_ms);
    let iface_ref = connection
        .object_server()
        .interface::<_, DaemonInterface>(DBUS_PATH)
        .await?;

    // Pure event-driven loop: when `pending_reason` is `None`, zero timers are armed.
    let mut pending_reason: Option<SyncReason> = None;
    let sleep = tokio::time::sleep(Duration::from_secs(3600));
    tokio::pin!(sleep);

    loop {
        tokio::select! {
            _ = sigterm.recv() => {
                info!("received SIGTERM; shutting down cleanly");
                break;
            }
            _ = sigint.recv() => {
                info!("received SIGINT; shutting down cleanly");
                break;
            }
            maybe_ev = rx.recv() => {
                let Some(ev) = maybe_ev else {
                    break;
                };
                let (reason, delay) = match ev {
                    DaemonEvent::FnKPressed => (SyncReason::FnKKey, debounce),
                    DaemonEvent::ProfilePollPri => {
                        let skip = {
                            let ctrl = shared.lock().await;
                            ctrl.is_recent_self_profile_write(Duration::from_millis(1500))
                        };
                        if skip {
                            debug!("ignoring POLLPRI caused by our own profile write or PPD sync");
                            continue;
                        }
                        (SyncReason::ProfilePollPri, debounce)
                    }
                    DaemonEvent::ResumeFromSleep => {
                        (SyncReason::Resume, debounce.max(Duration::from_millis(250)))
                    }
                    DaemonEvent::PowerSupplyChanged => (SyncReason::PowerSupplyChanged, debounce),
                };

                // Preserve FnKKey priority if multiple triggers coalesce in the same debounce window.
                pending_reason = Some(match pending_reason {
                    Some(SyncReason::FnKKey) => SyncReason::FnKKey,
                    _ => reason,
                });
                sleep.as_mut().reset(tokio::time::Instant::now() + delay);
            }
            () = &mut sleep, if pending_reason.is_some() => {
                if let Some(reason) = pending_reason.take() {
                    let result = {
                        let mut ctrl = shared.lock().await;
                        ctrl.sync(reason)
                    };
                    match result {
                        Ok(outcome) => {
                            if outcome.should_emit_signal {
                                emit_status_signals(iface_ref.signal_emitter(), &outcome.status)
                                    .await;
                            }
                            let should_sync_tuning = reason == SyncReason::Resume
                                || (outcome.should_emit_signal
                                    && matches!(
                                        reason,
                                        SyncReason::FnKKey | SyncReason::PowerSupplyChanged
                                    ));
                            if should_sync_tuning {
                                ppd::maybe_sync_ppd(
                                    &connection,
                                    &shared,
                                    &args.sysfs_root,
                                    &outcome.status.profile,
                                    outcome.status.ac_online,
                                )
                                .await;
                            }
                        }
                        Err(err) => {
                            warn!(?reason, error = %err, "failed to sync RAPL policy");
                        }
                    }
                }
            }
        }
    }

    // Never leave intel_pstate/max_perf_pct capped if the daemon shuts down while iGPU Gaming is on.
    if shared.lock().await.is_igpu_gaming() {
        info!("restoring intel_pstate/max_perf_pct to 100% before exit");
        restore_cpu_max_perf(&args.sysfs_root);
    }

    Ok(())
}
