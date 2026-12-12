mod tray;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;
use futures_util::StreamExt;
use ksni::TrayMethods;
use mifs_common::{
    format_osd_text, policy::osd_icon_for_status, DaemonStatus, DBUS_INTERFACE, DBUS_PATH,
    DBUS_SERVICE,
};
use serde::{Deserialize, Serialize};
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::mpsc;
use tracing::{debug, error, info, warn};
use zbus::zvariant::Value;
use zbus::{Connection, Proxy};

use crate::tray::{MifsTray, TrayAction};

#[derive(Debug, Parser)]
#[command(
    name = "mifs-power-agent",
    version,
    about = "User session OSD and StatusNotifierItem tray agent for mifs-powerd"
)]
struct Args {
    /// Optional path to user agent config file (defaults to ~/.config/mifs-power/agent.toml).
    #[arg(short, long)]
    config: Option<PathBuf>,

    /// Disable the `StatusNotifierItem` system tray icon regardless of `agent.toml`.
    #[arg(long)]
    no_tray: bool,

    /// Send a one-shot test OSD notification and exit.
    #[arg(long)]
    test_osd: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AgentConfig {
    /// Enable on-screen display popups when power profile or limit changes.
    osd_enabled: bool,
    /// Enable `StatusNotifierItem` system tray icon (KDE Plasma / Wayland tray).
    tray_enabled: bool,
    /// Notification timeout in ms when using org.freedesktop.Notifications fallback.
    fallback_timeout_ms: i32,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            osd_enabled: true,
            tray_enabled: true,
            fallback_timeout_ms: 2500,
        }
    }
}

impl AgentConfig {
    fn default_path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".config"))
            })?;
        Some(base.join("mifs-power/agent.toml"))
    }

    fn load(explicit: Option<&Path>) -> Self {
        let path = explicit.map(PathBuf::from).or_else(Self::default_path);
        let Some(path) = path else {
            return Self::default();
        };
        match std::fs::read_to_string(&path) {
            Ok(raw) => match toml::from_str::<Self>(&raw) {
                Ok(cfg) => cfg,
                Err(err) => {
                    warn!(path = %path.display(), error = %err, "invalid agent.toml; using defaults");
                    Self::default()
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if explicit.is_some() {
                    warn!(path = %path.display(), "explicit config file not found; using defaults");
                }
                Self::default()
            }
            Err(err) => {
                warn!(path = %path.display(), error = %err, "failed to read agent.toml; using defaults");
                Self::default()
            }
        }
    }
}

struct OsdPresenter {
    session: Connection,
    replaces_id: u32,
    fallback_timeout_ms: i32,
}

impl OsdPresenter {
    fn new(session: Connection, fallback_timeout_ms: i32) -> Self {
        Self {
            session,
            replaces_id: 0,
            fallback_timeout_ms,
        }
    }

    async fn show(&mut self, icon: &str, text: &str) {
        if self.try_kde_osd(icon, text).await {
            debug!(icon, text, "displayed KDE Plasma OSD");
            return;
        }
        if self.try_freedesktop_notify(icon, text).await {
            debug!(
                icon,
                text,
                replaces_id = self.replaces_id,
                "displayed freedesktop fallback notification"
            );
            return;
        }
        warn!(
            icon,
            text, "failed to display OSD via both KDE Plasma and freedesktop Notifications"
        );
    }

    async fn try_kde_osd(&self, icon: &str, text: &str) -> bool {
        let Ok(proxy) = Proxy::new(
            &self.session,
            "org.kde.plasmashell",
            "/org/kde/osdService",
            "org.kde.osdService",
        )
        .await
        else {
            return false;
        };

        proxy
            .call::<_, _, ()>("showText", &(icon, text))
            .await
            .is_ok()
    }

    async fn try_freedesktop_notify(&mut self, icon: &str, text: &str) -> bool {
        let Ok(proxy) = Proxy::new(
            &self.session,
            "org.freedesktop.Notifications",
            "/org/freedesktop/Notifications",
            "org.freedesktop.Notifications",
        )
        .await
        else {
            return false;
        };

        let actions: Vec<&str> = Vec::new();
        let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
        hints.insert("transient", Value::from(true));
        hints.insert("category", Value::from("device"));

        match proxy
            .call::<_, _, u32>(
                "Notify",
                &(
                    "mifs-power",
                    self.replaces_id,
                    icon,
                    "Power Profile",
                    text,
                    actions,
                    hints,
                    self.fallback_timeout_ms,
                ),
            )
            .await
        {
            Ok(id) => {
                self.replaces_id = id;
                true
            }
            Err(err) => {
                debug!(error = %err, "freedesktop Notify failed");
                false
            }
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let args = Args::parse();
    if let Err(err) = run(args).await {
        error!(error = %err, "mifs-power-agent fatal error");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    let mut config = AgentConfig::load(args.config.as_deref());
    if args.no_tray {
        config.tray_enabled = false;
    }

    let session = Connection::session().await?;
    let mut osd = OsdPresenter::new(session, config.fallback_timeout_ms);

    if args.test_osd {
        osd.show("speedometer", "Performance • 63 W").await;
        return Ok(());
    }

    let system = Connection::system().await?;
    let daemon_proxy = Proxy::new(&system, DBUS_SERVICE, DBUS_PATH, DBUS_INTERFACE).await?;
    let mut state_stream = daemon_proxy.receive_signal("StateChanged").await?;

    // Fetch initial status once (zero-polling) to populate tray icon & menu immediately.
    let initial_status: Option<DaemonStatus> = daemon_proxy
        .call::<_, _, DaemonStatus>("GetStatus", &())
        .await
        .ok();

    let (tray_tx, mut tray_rx) = mpsc::channel::<TrayAction>(16);
    let tray_handle = if config.tray_enabled {
        match MifsTray::new(initial_status, tray_tx).spawn().await {
            Ok(handle) => {
                info!("StatusNotifierItem tray icon registered");
                Some(handle)
            }
            Err(err) => {
                warn!(error = %err, "failed to register StatusNotifierItem tray; continuing with OSD only");
                None
            }
        }
    } else {
        drop(tray_tx);
        None
    };
    let mut tray_rx_open = tray_handle.is_some();

    let mut sigterm = signal(SignalKind::terminate())?;
    let mut sigint = signal(SignalKind::interrupt())?;

    info!(
        osd_enabled = config.osd_enabled,
        tray_enabled = tray_handle.is_some(),
        "mifs-power-agent running"
    );

    loop {
        tokio::select! {
            _ = sigterm.recv() => {
                info!("received SIGTERM; exiting");
                break;
            }
            _ = sigint.recv() => {
                info!("received SIGINT; exiting");
                break;
            }
            maybe_action = tray_rx.recv(), if tray_rx_open => {
                match maybe_action {
                    Some(action) => {
                        handle_tray_action(action, &daemon_proxy, tray_handle.as_ref(), &mut osd, config.osd_enabled).await;
                    }
                    None => {
                        warn!("tray action channel closed; continuing with OSD only");
                        tray_rx_open = false;
                    }
                }
            }
            maybe_msg = state_stream.next() => {
                let Some(msg) = maybe_msg else {
                    if let Some(ref handle) = tray_handle {
                        let _ = handle.shutdown().await;
                    }
                    return Err("System D-Bus StateChanged stream ended unexpectedly".into());
                };
                match msg.body().deserialize::<DaemonStatus>() {
                    Ok(status) => {
                        let text = format_osd_text(&status);
                        let icon = osd_icon_for_status(&status);
                        info!(
                            profile = %status.profile,
                            effective_w = status.effective_pl1_watts,
                            ac_online = status.ac_online,
                            "state update received"
                        );
                        if let Some(ref handle) = tray_handle {
                            let st_clone = status.clone();
                            let _ = handle.update(move |t| t.set_status(st_clone)).await;
                        }
                        if config.osd_enabled {
                            osd.show(icon, &text).await;
                        }
                    }
                    Err(err) => {
                        warn!(error = %err, "failed to decode StateChanged payload");
                    }
                }
            }
        }
    }

    if let Some(ref handle) = tray_handle {
        let _ = handle.shutdown().await;
    }

    Ok(())
}

async fn handle_tray_action(
    action: TrayAction,
    daemon_proxy: &Proxy<'_>,
    tray_handle: Option<&ksni::Handle<MifsTray>>,
    osd: &mut OsdPresenter,
    osd_enabled: bool,
) {
    let is_profile_action = matches!(action, TrayAction::SetProfile(_));
    let result: zbus::Result<DaemonStatus> = match action {
        TrayAction::SetProfile(profile) => {
            daemon_proxy
                .call("SetProfile", &(profile.as_sysfs_str(),))
                .await
        }
        TrayAction::SetPowerCap(watts) => daemon_proxy.call("SetPowerCap", &(watts,)).await,
        TrayAction::SetFanBoost(enabled) => daemon_proxy.call("SetFanBoost", &(enabled,)).await,
        TrayAction::SetIgpuGaming(enabled) => daemon_proxy.call("SetIgpuGaming", &(enabled,)).await,
        TrayAction::RefreshStatus => daemon_proxy.call("GetStatus", &()).await,
    };

    match result {
        Ok(status) => {
            if let Some(handle) = tray_handle {
                let _ = handle.update(move |t| t.set_status(status)).await;
            }
        }
        Err(err) => {
            warn!(error = %err, "tray action failed");
            // Revert optimistic radio/checkbox selection so KDE Plasma dbusmenu clears stale checkmarks.
            if let Some(handle) = tray_handle {
                let _ = handle.update(MifsTray::clear_pending).await;
            }
            if osd_enabled {
                let msg = match &err {
                    zbus::Error::MethodError(name, detail, _)
                        if name.as_str() == "org.freedesktop.DBus.Error.NotSupported" =>
                    {
                        if is_profile_action {
                            "Blocked by USB-C kernel driver — use Fn+K".to_string()
                        } else {
                            detail
                                .as_deref()
                                .filter(|s| !s.is_empty())
                                .unwrap_or("Operation not supported by hardware driver")
                                .to_string()
                        }
                    }
                    zbus::Error::MethodError(_, Some(detail), _) if !detail.is_empty() => {
                        detail.clone()
                    }
                    _ => format!("Action failed: {err}"),
                };
                osd.show("dialog-warning", &msg).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_agent_config_parses() {
        let cfg: AgentConfig =
            toml::from_str("osd_enabled = true\ntray_enabled = false\n").unwrap();
        assert!(cfg.osd_enabled);
        assert!(!cfg.tray_enabled);
        assert_eq!(cfg.fallback_timeout_ms, 2500);
        assert!(AgentConfig::default().tray_enabled);
    }

    #[test]
    fn agent_config_rejects_unknown_keys() {
        assert!(toml::from_str::<AgentConfig>("unknown_key = true\n").is_err());
    }
}
