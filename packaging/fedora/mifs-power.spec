Name:           mifs-power
Version:        1.1.0
Release:        1%{?dist}
Summary:        Power, Intel RAPL MSR, OSD, and tray manager for bitland-mifs-wmi laptops

License:        MIT OR Apache-2.0
URL:            https://github.com/LunkezB/mifs-power
Source0:        %{name}-%{version}.tar.gz

BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  pkgconf-pkg-config
BuildRequires:  systemd-devel
BuildRequires:  systemd-rpm-macros

Requires:       dbus-common
Requires:       polkit
Requires:       systemd

%description
mifs-power manages sustained Intel RAPL MSR PL1 limits, hardware Fn+K profile
hotkeys, KDE Plasma / freedesktop OSD notifications, and a StatusNotifierItem
tray icon on Linux laptops using the bitland-mifs-wmi kernel driver (such as
Xiaomi Redmi Book Pro 16 2024 / TM2309).

%prep
%autosetup -n %{name}-%{version}

%build
cargo build --release --locked

%install
install -Dm755 target/release/mifs-powerd %{buildroot}%{_bindir}/mifs-powerd
install -Dm755 target/release/mifs-powerctl %{buildroot}%{_bindir}/mifs-powerctl
install -Dm755 target/release/mifs-power-agent %{buildroot}%{_bindir}/mifs-power-agent

install -Dm644 data/config.toml %{buildroot}%{_sysconfdir}/mifs-power/config.toml
install -Dm644 data/org.mifspower.Daemon.conf %{buildroot}%{_datadir}/dbus-1/system.d/org.mifspower.Daemon.conf
install -Dm644 data/org.mifspower.policy %{buildroot}%{_datadir}/polkit-1/actions/org.mifspower.policy
install -Dm644 data/90-mifs-power-fnk.hwdb %{buildroot}%{_prefix}/lib/udev/hwdb.d/90-mifs-power-fnk.hwdb

install -d %{buildroot}%{_unitdir} %{buildroot}%{_userunitdir}
sed 's|/usr/local/bin|%{_bindir}|g' data/mifs-powerd.service > %{buildroot}%{_unitdir}/mifs-powerd.service
chmod 644 %{buildroot}%{_unitdir}/mifs-powerd.service
sed 's|/usr/local/bin|%{_bindir}|g' data/mifs-power-agent.service > %{buildroot}%{_userunitdir}/mifs-power-agent.service
chmod 644 %{buildroot}%{_userunitdir}/mifs-power-agent.service

%check
cargo test --locked

%post
%systemd_post mifs-powerd.service
%systemd_user_post mifs-power-agent.service
systemd-hwdb update >/dev/null 2>&1 || :
udevadm trigger /dev/input/event* >/dev/null 2>&1 || :

%preun
%systemd_preun mifs-powerd.service
%systemd_user_preun mifs-power-agent.service

%postun
%systemd_postun_with_restart mifs-powerd.service
%systemd_user_postun_with_restart mifs-power-agent.service
systemd-hwdb update >/dev/null 2>&1 || :

%files
%license LICENSE-MIT LICENSE-APACHE
%doc README.md docs/HARDWARE_NOTES.md data/agent.toml
%{_bindir}/mifs-powerd
%{_bindir}/mifs-powerctl
%{_bindir}/mifs-power-agent
%dir %{_sysconfdir}/mifs-power
%config(noreplace) %{_sysconfdir}/mifs-power/config.toml
%{_datadir}/dbus-1/system.d/org.mifspower.Daemon.conf
%{_datadir}/polkit-1/actions/org.mifspower.policy
%{_prefix}/lib/udev/hwdb.d/90-mifs-power-fnk.hwdb
%{_unitdir}/mifs-powerd.service
%{_userunitdir}/mifs-power-agent.service

%changelog
* Sat Dec 12 2026 Vitaliy <vitaliy@localhost> - 1.1.0-1
- Add zero-polling iGPU Gaming Mode (CPU max_perf_pct + EPP TDP shift for Intel Arc), hwp_dynamic_boost, and GameMode integration

* Sat Dec 12 2026 Vitaliy <vitaliy@localhost> - 1.0.0-1
- Initial v1.0.0 release with zero-polling mifs-powerd, mifs-powerctl, KDE OSD, and ksni tray
