use std::str::FromStr;

use ksni::menu::{CheckmarkItem, MenuItem, RadioGroup, RadioItem, StandardItem, SubMenu};
use ksni::{Category, Status, ToolTip, Tray};
use mifs_common::{policy::osd_icon_for_status, DaemonStatus, Profile, FAN_BOOST_ON};
use tokio::sync::mpsc;

/// Quick MSR PL1 presets exposed in the tray submenu (`0` = automatic policy).
pub const LIMIT_PRESETS_WATTS: [u32; 9] = [0, 20, 25, 30, 35, 45, 55, 63, 75];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayAction {
    SetProfile(Profile),
    SetPowerCap(u32),
    SetFanBoost(bool),
    SetIgpuGaming(bool),
    RefreshStatus,
}

pub struct MifsTray {
    status: Option<DaemonStatus>,
    /// Optimistic pending selections while an async D-Bus request is in flight.
    /// Setting and then clearing these on error guarantees `ksni` sees a menu diff
    /// and emits `ItemsPropertiesUpdated`, reverting KDE Plasma's optimistic radio/checkbox state.
    pending_profile: Option<Profile>,
    pending_cap: Option<u32>,
    pending_fan_boost: Option<bool>,
    pending_igpu_gaming: Option<bool>,
    action_tx: mpsc::Sender<TrayAction>,
}

impl MifsTray {
    pub fn new(initial: Option<DaemonStatus>, action_tx: mpsc::Sender<TrayAction>) -> Self {
        Self {
            status: initial,
            pending_profile: None,
            pending_cap: None,
            pending_fan_boost: None,
            pending_igpu_gaming: None,
            action_tx,
        }
    }

    pub fn set_status(&mut self, status: DaemonStatus) {
        self.pending_profile = None;
        self.pending_cap = None;
        self.pending_fan_boost = None;
        self.pending_igpu_gaming = None;
        self.status = Some(status);
    }

    pub fn clear_pending(&mut self) {
        self.pending_profile = None;
        self.pending_cap = None;
        self.pending_fan_boost = None;
        self.pending_igpu_gaming = None;
    }

    fn available_profiles(&self) -> Vec<Profile> {
        let Some(ref st) = self.status else {
            return Profile::ALL.to_vec();
        };
        let parsed: Vec<Profile> = st
            .available_profiles
            .iter()
            .filter_map(|s| Profile::from_str(s).ok())
            .collect();
        if parsed.is_empty() {
            Profile::ALL.to_vec()
        } else {
            parsed
        }
    }

    fn summary_line(&self) -> String {
        let Some(ref st) = self.status else {
            return "mifs-powerd disconnected".to_string();
        };
        let prof = match Profile::from_str(&st.profile) {
            Ok(profile) => profile.display_name(),
            Err(_) => st.profile.as_str(),
        };
        let power = if st.ac_online { "AC" } else { "Battery" };
        let temp = st
            .cpu_temp_celsius()
            .map_or_else(String::new, |c| format!(" • {c:.0} °C"));
        format!("{prof} • {} W • {power}{temp}", st.effective_pl1_watts)
    }

    fn detail_line(&self) -> String {
        let Some(ref st) = self.status else {
            return "Waiting for mifs-powerd on System D-Bus".to_string();
        };
        let cap = if st.manual_limit_watts > 0 {
            format!("Manual cap {} W", st.manual_limit_watts)
        } else {
            "Auto policy".to_string()
        };
        let gaming = if st.igpu_gaming {
            " • iGPU Gaming"
        } else {
            ""
        };
        format!(
            "MSR {} W / MMIO {} W • {cap}{gaming}",
            st.msr_pl1_watts, st.mmio_pl1_watts
        )
    }
}

impl Tray for MifsTray {
    const MENU_ON_ACTIVATE: bool = true;

    fn id(&self) -> String {
        "mifs-power".to_string()
    }

    fn category(&self) -> Category {
        Category::Hardware
    }

    fn status(&self) -> Status {
        Status::Active
    }

    fn title(&self) -> String {
        "mifs-power".to_string()
    }

    fn icon_name(&self) -> String {
        match &self.status {
            Some(st) => osd_icon_for_status(st).to_string(),
            None => "battery-profile-balanced".to_string(),
        }
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            icon_name: self.icon_name(),
            icon_pixmap: Vec::new(),
            title: self.summary_line(),
            description: self.detail_line(),
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let profiles = self.available_profiles();
        let current_profile = self.pending_profile.or_else(|| {
            self.status
                .as_ref()
                .and_then(|s| Profile::from_str(&s.profile).ok())
        });
        let selected_profile_idx = current_profile
            .and_then(|cur| profiles.iter().position(|&p| p == cur))
            .unwrap_or(0);

        let profiles_for_cb = profiles.clone();
        let profile_items: Vec<RadioItem> = profiles
            .iter()
            .map(|p| RadioItem {
                label: format!("{} ({})", p.display_name(), p.as_sysfs_str()),
                enabled: self.status.is_some(),
                ..Default::default()
            })
            .collect();

        let current_cap = self
            .pending_cap
            .unwrap_or_else(|| self.status.as_ref().map_or(0, |s| s.manual_limit_watts));
        let presets = limit_presets_with_current(current_cap);
        let selected_cap_idx = presets.iter().position(|&w| w == current_cap).unwrap_or(0);

        let limit_items: Vec<RadioItem> = presets
            .iter()
            .map(|&w| RadioItem {
                label: if w == 0 {
                    "Auto (Follow Policy)".to_string()
                } else if !LIMIT_PRESETS_WATTS.contains(&w) {
                    format!("{w} W (Custom)")
                } else {
                    format!("{w} W")
                },
                enabled: self.status.is_some(),
                ..Default::default()
            })
            .collect();
        let presets_for_cb = presets;

        let fan_boost_checked = self.pending_fan_boost.unwrap_or_else(|| {
            self.status
                .as_ref()
                .is_some_and(|s| s.fan_boost == FAN_BOOST_ON)
        });
        let igpu_gaming_checked = self
            .pending_igpu_gaming
            .unwrap_or_else(|| self.status.as_ref().is_some_and(|s| s.igpu_gaming));

        vec![
            StandardItem {
                label: self.summary_line(),
                enabled: false,
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: self.detail_line(),
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            RadioGroup {
                selected: selected_profile_idx,
                select: Box::new(move |this: &mut Self, idx| {
                    if let Some(&prof) = profiles_for_cb.get(idx) {
                        this.pending_profile = Some(prof);
                        let _ = this.action_tx.try_send(TrayAction::SetProfile(prof));
                    }
                }),
                options: profile_items,
            }
            .into(),
            MenuItem::Separator,
            SubMenu {
                label: "MSR Power Limit".to_string(),
                enabled: self.status.is_some(),
                submenu: vec![RadioGroup {
                    selected: selected_cap_idx,
                    select: Box::new(move |this: &mut Self, idx| {
                        if let Some(&watts) = presets_for_cb.get(idx) {
                            this.pending_cap = Some(watts);
                            let _ = this.action_tx.try_send(TrayAction::SetPowerCap(watts));
                        }
                    }),
                    options: limit_items,
                }
                .into()],
                ..Default::default()
            }
            .into(),
            CheckmarkItem {
                label: "iGPU Gaming Mode".to_string(),
                checked: igpu_gaming_checked,
                enabled: self.status.is_some(),
                activate: Box::new(|this: &mut Self| {
                    let next = !this.status.as_ref().is_some_and(|s| s.igpu_gaming);
                    this.pending_igpu_gaming = Some(next);
                    let _ = this.action_tx.try_send(TrayAction::SetIgpuGaming(next));
                }),
                ..Default::default()
            }
            .into(),
            CheckmarkItem {
                label: "Fan Boost".to_string(),
                checked: fan_boost_checked,
                enabled: self.status.is_some(),
                activate: Box::new(|this: &mut Self| {
                    let next = !this
                        .status
                        .as_ref()
                        .is_some_and(|s| s.fan_boost == FAN_BOOST_ON);
                    this.pending_fan_boost = Some(next);
                    let _ = this.action_tx.try_send(TrayAction::SetFanBoost(next));
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Refresh Status".to_string(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.action_tx.try_send(TrayAction::RefreshStatus);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

fn limit_presets_with_current(current_cap: u32) -> Vec<u32> {
    let mut presets = LIMIT_PRESETS_WATTS.to_vec();
    if current_cap > 0 && !presets.contains(&current_cap) {
        presets.push(current_cap);
        presets[1..].sort_unstable();
    }
    presets
}

#[cfg(test)]
mod tests {
    use super::*;
    use mifs_common::{FAN_BOOST_UNKNOWN, TEMP_UNAVAILABLE_MC};

    #[test]
    fn tray_summary_and_icon_reflect_status() {
        let (tx, _rx) = mpsc::channel(4);
        let mut tray = MifsTray::new(None, tx);
        assert_eq!(tray.icon_name(), "battery-profile-balanced");
        assert!(tray.summary_line().contains("disconnected"));

        tray.set_status(DaemonStatus {
            profile: "performance".into(),
            available_profiles: vec!["low-power".into(), "performance".into()],
            mmio_pl1_watts: 55,
            msr_pl1_watts: 70,
            effective_pl1_watts: 55,
            ac_online: true,
            manual_limit_watts: 0,
            fan_boost: FAN_BOOST_UNKNOWN,
            igpu_gaming: false,
            cpu_temp_mc: 64_500,
            driver_name: "bitland-mifs-wmi".into(),
        });
        assert_eq!(tray.icon_name(), "speedometer");
        assert_eq!(tray.summary_line(), "Performance • 55 W • AC • 64 °C");
        assert!(tray.detail_line().contains("MSR 70 W / MMIO 55 W"));

        tray.set_status(DaemonStatus {
            profile: "low-power".into(),
            available_profiles: vec![],
            mmio_pl1_watts: 25,
            msr_pl1_watts: 20,
            effective_pl1_watts: 20,
            ac_online: false,
            manual_limit_watts: 20,
            fan_boost: FAN_BOOST_ON,
            igpu_gaming: true,
            cpu_temp_mc: TEMP_UNAVAILABLE_MC,
            driver_name: "bitland-mifs-wmi".into(),
        });
        assert_eq!(tray.icon_name(), "battery-profile-powersave");
        assert_eq!(tray.summary_line(), "Quiet • 20 W • Battery");
        assert!(tray.detail_line().contains("Manual cap 20 W"));
        assert!(tray.detail_line().contains("iGPU Gaming"));
    }

    #[test]
    fn custom_power_cap_included_in_presets_in_sorted_order() {
        let presets = limit_presets_with_current(42);
        assert_eq!(presets[0], 0);
        assert!(presets.contains(&42));
        assert!(presets[1..].windows(2).all(|w| w[0] < w[1]));

        // Standard preset does not duplicate
        assert_eq!(
            limit_presets_with_current(45).len(),
            LIMIT_PRESETS_WATTS.len()
        );
        assert_eq!(
            limit_presets_with_current(0).len(),
            LIMIT_PRESETS_WATTS.len()
        );
    }

    #[test]
    fn pending_selection_reverts_cleanly_on_error() {
        let (tx, _rx) = mpsc::channel(4);
        let mut tray = MifsTray::new(
            Some(DaemonStatus {
                profile: "low-power".into(),
                available_profiles: vec![
                    "low-power".into(),
                    "balanced-performance".into(),
                    "performance".into(),
                ],
                mmio_pl1_watts: 45,
                msr_pl1_watts: 20,
                effective_pl1_watts: 20,
                ac_online: false,
                manual_limit_watts: 0,
                fan_boost: FAN_BOOST_UNKNOWN,
                igpu_gaming: false,
                cpu_temp_mc: 54_000,
                driver_name: "bitland-mifs-wmi".into(),
            }),
            tx,
        );

        // Simulate optimistic clicks before async D-Bus rejection
        tray.pending_profile = Some(Profile::Performance);
        tray.pending_cap = Some(45);
        tray.pending_fan_boost = Some(true);
        tray.pending_igpu_gaming = Some(true);

        assert_eq!(tray.pending_profile, Some(Profile::Performance));
        assert_eq!(tray.pending_cap, Some(45));
        assert_eq!(tray.pending_fan_boost, Some(true));
        assert_eq!(tray.pending_igpu_gaming, Some(true));

        // On D-Bus error, clear_pending restores authoritative daemon state
        tray.clear_pending();
        assert_eq!(tray.pending_profile, None);
        assert_eq!(tray.pending_cap, None);
        assert_eq!(tray.pending_fan_boost, None);
        assert_eq!(tray.pending_igpu_gaming, None);
    }
}
