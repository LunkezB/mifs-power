use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::path::PathBuf;

use evdev::{Device, EventType, InputEventKind, Key};
use futures_util::StreamExt;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use zbus::{Connection, Proxy};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonEvent {
    FnKPressed,
    ProfilePollPri,
    ResumeFromSleep,
    PowerSupplyChanged,
}

/// Parses a Linux keycode name (e.g. `"KEY_PROG4"`, `"prog4"`, `"KEY_F24"`, or numeric code).
pub fn parse_keycode(name: &str) -> Option<Key> {
    let trimmed = name.trim();
    if let Ok(code) = trimmed.parse::<u16>() {
        return Some(Key::new(code));
    }
    let upper = trimmed.to_ascii_uppercase();
    let normalized = upper.strip_prefix("KEY_").unwrap_or(&upper);
    match normalized {
        "PROG1" => Some(Key::KEY_PROG1),
        "PROG2" => Some(Key::KEY_PROG2),
        "PROG3" => Some(Key::KEY_PROG3),
        "PROG4" => Some(Key::KEY_PROG4),
        "F20" => Some(Key::KEY_F20),
        "F21" => Some(Key::KEY_F21),
        "F22" => Some(Key::KEY_F22),
        "F23" => Some(Key::KEY_F23),
        "F24" => Some(Key::KEY_F24),
        "PERFORMANCE" => Some(Key::new(0x2bd)),
        "MACRO" => Some(Key::KEY_MACRO),
        _ => None,
    }
}

/// Spawns zero-polling async `evdev` listeners for keyboards that can emit `target_key`.
/// Never calls `grab()`, so normal typing and DE hotkeys remain unaffected.
pub fn spawn_evdev_watchers(target_key: Key, tx: mpsc::Sender<DaemonEvent>) -> usize {
    let mut spawned = 0usize;
    for (path, device) in evdev::enumerate() {
        if !device_matches_fnk(&device, target_key) {
            continue;
        }
        let dev_name = device.name().unwrap_or("unknown").to_string();
        match device.into_event_stream() {
            Ok(mut stream) => {
                let tx_clone = tx.clone();
                info!(
                    device = %dev_name,
                    path = %path.display(),
                    ?target_key,
                    "listening for Fn+K via evdev (non-exclusive, zero-polling)"
                );
                tokio::spawn(async move {
                    while let Some(ev_res) = stream.next().await {
                        match ev_res {
                            Ok(ev) => {
                                // value == 1 is key press (ignore 0=release, 2=autorepeat)
                                if ev.event_type() == EventType::KEY
                                    && ev.value() == 1
                                    && ev.kind() == InputEventKind::Key(target_key)
                                {
                                    debug!(?target_key, "Fn+K press detected");
                                    if tx_clone.send(DaemonEvent::FnKPressed).await.is_err() {
                                        break;
                                    }
                                }
                            }
                            Err(err) => {
                                warn!(device = %dev_name, error = %err, "evdev stream error; stopping watcher");
                                break;
                            }
                        }
                    }
                });
                spawned += 1;
            }
            Err(err) => {
                warn!(
                    device = %dev_name,
                    path = %path.display(),
                    error = %err,
                    "failed to create async evdev stream"
                );
            }
        }
    }

    if spawned == 0 {
        warn!(
            ?target_key,
            "no matching evdev keyboard device found; install 90-mifs-power-fnk.hwdb and reload udev"
        );
    }
    spawned
}

fn device_matches_fnk(device: &Device, target_key: Key) -> bool {
    device
        .supported_keys()
        .is_some_and(|keys| keys.contains(target_key))
}

/// Spawns a zero-polling kernel-blocking `udev` monitor thread for `power_supply` uevents.
/// Uses `poll(POLLIN, -1)` (0% CPU while idle) because `udev::MonitorSocket` is `!Send`.
pub fn spawn_udev_power_supply_watcher(tx: mpsc::Sender<DaemonEvent>) {
    let _ = std::thread::Builder::new()
        .name("mifs-udev".to_string())
        .spawn(move || {
            let socket = match udev::MonitorBuilder::new()
                .and_then(|b| b.match_subsystem("power_supply"))
                .and_then(udev::MonitorBuilder::listen)
            {
                Ok(s) => s,
                Err(err) => {
                    warn!(error = %err, "failed to start udev power_supply monitor");
                    return;
                }
            };

            info!("listening for AC/Battery transitions via udev power_supply (zero-polling)");
            let mut pfd = libc::pollfd {
                fd: socket.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };

            loop {
                pfd.revents = 0;
                // SAFETY: `pfd` is a valid, stack-allocated `libc::pollfd` whose `fd` is owned
                // by `socket` for the full duration of this loop, and `nfds = 1` matches it.
                let rc = unsafe { libc::poll(&raw mut pfd, 1, -1) };
                if rc < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    warn!(error = %err, "udev poll() failed; stopping power_supply watcher");
                    break;
                }
                if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                    warn!(
                        revents = pfd.revents,
                        "udev monitor socket error/hangup; stopping power_supply watcher"
                    );
                    break;
                }
                if (pfd.revents & libc::POLLIN) != 0 {
                    let mut saw_event = false;
                    for event in socket.iter() {
                        debug!(
                            sysname = ?event.sysname(),
                            event_type = ?event.event_type(),
                            "udev power_supply event"
                        );
                        saw_event = true;
                    }
                    if saw_event && tx.blocking_send(DaemonEvent::PowerSupplyChanged).is_err() {
                        break;
                    }
                }
            }
        });
}

/// Spawns a zero-polling System D-Bus watcher for `org.freedesktop.login1.Manager.PrepareForSleep`.
pub fn spawn_logind_resume_watcher(connection: Connection, tx: mpsc::Sender<DaemonEvent>) {
    tokio::spawn(async move {
        let proxy = match Proxy::new(
            &connection,
            "org.freedesktop.login1",
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
        )
        .await
        {
            Ok(p) => p,
            Err(err) => {
                warn!(error = %err, "failed to create logind proxy");
                return;
            }
        };

        let mut stream = match proxy.receive_signal("PrepareForSleep").await {
            Ok(s) => s,
            Err(err) => {
                warn!(error = %err, "failed to subscribe to logind PrepareForSleep");
                return;
            }
        };

        info!("subscribed to logind PrepareForSleep signal (zero-polling)");
        while let Some(msg) = stream.next().await {
            match msg.body().deserialize::<bool>() {
                Ok(false) => {
                    info!("system resumed from sleep; scheduling RAPL policy sync");
                    if tx.send(DaemonEvent::ResumeFromSleep).await.is_err() {
                        break;
                    }
                }
                Ok(true) => {
                    debug!("system preparing for sleep");
                }
                Err(err) => {
                    warn!(error = %err, "failed to decode PrepareForSleep payload");
                }
            }
        }
    });
}

/// Spawns a dedicated kernel-blocking `poll(POLLPRI | POLLERR)` thread on `platform-profile-0/profile`.
/// Consumes 0% CPU while idle; wakes immediately if the kernel calls `platform_profile_notify()`.
pub fn spawn_profile_pollpri_watcher(profile_path: PathBuf, tx: mpsc::Sender<DaemonEvent>) {
    let _ = std::thread::Builder::new()
        .name("mifs-pollpri".to_string())
        .spawn(move || {
            let mut file = match File::open(&profile_path) {
                Ok(f) => f,
                Err(err) => {
                    warn!(
                        path = %profile_path.display(),
                        error = %err,
                        "cannot open platform-profile for POLLPRI"
                    );
                    return;
                }
            };

            // Initial read clears pending POLLPRI state in sysfs.
            let mut buf = String::new();
            let _ = file.read_to_string(&mut buf);

            info!(
                path = %profile_path.display(),
                "watching platform-profile via POLLPRI (zero-polling)"
            );

            let mut pfd = libc::pollfd {
                fd: file.as_raw_fd(),
                events: libc::POLLPRI | libc::POLLERR,
                revents: 0,
            };

            loop {
                pfd.revents = 0;
                // SAFETY: `pfd` is a valid, stack-allocated `libc::pollfd` whose `fd` is owned
                // by `file` for the full duration of this loop, and `nfds = 1` matches it.
                let rc = unsafe { libc::poll(&raw mut pfd, 1, -1) };
                if rc < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    warn!(error = %err, "POLLPRI poll() failed; stopping watcher");
                    break;
                }
                if (pfd.revents & (libc::POLLHUP | libc::POLLNVAL)) != 0 {
                    warn!(
                        revents = pfd.revents,
                        "platform-profile fd closed/invalid; stopping POLLPRI watcher"
                    );
                    break;
                }
                if (pfd.revents & (libc::POLLPRI | libc::POLLERR)) != 0 {
                    buf.clear();
                    if let Err(err) = file
                        .seek(SeekFrom::Start(0))
                        .and_then(|_| file.read_to_string(&mut buf))
                    {
                        warn!(
                            error = %err,
                            "failed to re-read platform-profile after POLLPRI; stopping watcher"
                        );
                        break;
                    }
                    if buf.trim().is_empty() {
                        warn!("platform-profile returned empty EOF; stopping POLLPRI watcher");
                        break;
                    }
                    debug!(
                        profile = buf.trim(),
                        "POLLPRI notification on platform-profile"
                    );
                    if tx.blocking_send(DaemonEvent::ProfilePollPri).is_err() {
                        break;
                    }
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keycode_parser_handles_variants() {
        assert_eq!(parse_keycode("KEY_PERFORMANCE"), Some(Key::new(0x2bd)));
        assert_eq!(parse_keycode("performance"), Some(Key::new(0x2bd)));
        assert_eq!(parse_keycode("701"), Some(Key::new(0x2bd)));
        assert_eq!(parse_keycode("KEY_PROG4"), Some(Key::KEY_PROG4));
        assert_eq!(parse_keycode("prog4"), Some(Key::KEY_PROG4));
        assert_eq!(parse_keycode("KEY_F24"), Some(Key::KEY_F24));
        assert_eq!(parse_keycode("203"), Some(Key::KEY_PROG4));
        assert_eq!(parse_keycode("UNKNOWN_KEY_XYZ"), None);
    }
}
