# Optional Fedora `tuned` Override: Safe 3-Position KDE Power Slider Sync

> **Note:** This is strictly **optional** and specific to **TuneD (`tuned` / `tuned-ppd`)** on
> Fedora. Out-of-the-box, `mifs-power` is 100% distro-agnostic, manages CPU Turbo Boost + HWP EPP
> directly (`sync_cpu_epp = true`), and keeps `sync_power_profiles_daemon = false` so `tuned` never
> interferes with your hardware EC profiles.

## Why Stock `tuned` Conflicts with `bitland-mifs-wmi` on USB-C Laptops

Two verified interactions happen when stock Fedora `tuned` manages `[acpi] platform_profile`:

1. **Rollback clobber (`performance → low-power`):** When `tuned` switches from `powersave` to
   `throughput-performance`, TuneD's `stopping tuning` phase restores the saved `platform_profile`
   (`low-power`, which succeeds), and then `throughput-performance` attempts to write `performance`
   (which fails with `-EOPNOTSUPP` on stock kernel `7.3.x` USB-C). Result: switching to
   `performance` immediately bounces the laptop back to `low-power`!
2. **EC `balanced` (`0x00`) freeze:** TuneD's `balanced` profile writes `balanced` (WMI `0x00`) to
   `/sys/firmware/acpi/platform_profile`, which puts the Xiaomi TM2309 EC into a state where
   hardware `Fn + K` stops responding until software writes `low-power`.

## Optional Setup (Fedora / TuneD Only)

If you want KDE's built-in **Power & Battery** slider to smoothly follow all 3 `Fn + K` positions
(`Power Saver ↔ Balanced ↔ Performance`) without `tuned` ever touching `/sys/firmware/acpi/platform_profile`:

1. Create minimal local TuneD overrides under `/etc/tuned/profiles/` that inherit stock profiles
   while disabling the `[acpi]` plugin (`enabled=false` — verified against TuneD's `profiles/unit.py`):
   ```bash
   for p in powersave balanced balanced-battery throughput-performance; do
     sudo mkdir -p "/etc/tuned/profiles/$p"
     printf '[main]\ninclude=/usr/lib/tuned/profiles/%s\n[acpi]\nenabled=false\n' "$p" \
       | sudo tee "/etc/tuned/profiles/$p/tuned.conf" >/dev/null
   done
   sudo systemctl restart tuned.service tuned-ppd.service
   ```
2. Enable `sync_power_profiles_daemon = true` in `/etc/mifs-power/config.toml` and restart
   `mifs-powerd.service`:
   ```bash
   sudo sed -i 's/sync_power_profiles_daemon = false/sync_power_profiles_daemon = true/' /etc/mifs-power/config.toml
   sudo systemctl restart mifs-powerd.service
   ```

Now `mifs-powerd` owns the hardware EC/RAPL/Fn+K side while `tuned-ppd` mirrors all 3 positions in
KDE's Power & Battery applet with zero rollback clobber and zero `Fn + K` freeze!

To revert at any time:
```bash
sudo rm -rf /etc/tuned/profiles/{powersave,balanced,balanced-battery,throughput-performance}
sudo sed -i 's/sync_power_profiles_daemon = true/sync_power_profiles_daemon = false/' /etc/mifs-power/config.toml
sudo systemctl restart tuned.service tuned-ppd.service mifs-powerd.service
```
