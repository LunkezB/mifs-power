# Optional Kernel Fix: `bitland-mifs-wmi` USB-C Performance Profile & Safe Resume

> **Note:** `mifs-power` works out-of-the-box on stock Fedora / mainline kernels without installing
> any out-of-tree kernel module (preserving Secure Boot compatibility). This guide is strictly
> **optional** if you want programmatic `balanced-performance` / `performance` switching via
> `mifs-powerctl`, the tray menu, or KDE's Power slider on USB-C-only laptops (such as the
> **Xiaomi Redmi Book Pro 16 2024 / TM2309**) before the fix lands in upstream Linux.

## Root Cause (Verified on Linux `7.3.8-300.fc45.x86_64`)

Disassembly of `drivers/platform/x86/bitland-mifs-wmi.ko` revealed two issues on USB-C-only
Bitland MIFS laptops:

1. **USB-C AC rejection (`-EOPNOTSUPP` / `-95`):**
   `laptop_profile_set()` calls `bitland_check_performance_capability()` before setting
   `PLATFORM_PROFILE_BALANCED_PERFORMANCE` or `PLATFORM_PROFILE_PERFORMANCE`.
   That check requires BOTH:
   - `power_supply_is_system_supplied() != 0`, **and**
   - WMI `WMI_FN_SYSTEM_AC_TYPE (0x13)` returning `WMI_SYSTEM_AC_CIRCULARHOLE (2)` (barrel DC jack).

   USB-C-only laptops like the Redmi Book Pro 16 2024 (140 W USB-C GaN charger) report
   `WMI_SYSTEM_AC_TYPEC (1)`, so every `sysfs` write of `balanced-performance` or `performance`
   fails with `-EOPNOTSUPP` even on AC power (while hardware `Fn + K` bypasses the driver and
   switches the EC directly).

2. **Resume error spam (`PM: failed to resume: error -95`):**
   `bitland_mifs_wmi_suspend()` saves `saved_profile`, and `bitland_mifs_wmi_resume()` calls
   `laptop_profile_set(..., saved_profile)` and returns its error code directly. When resuming on
   battery or USB-C AC from `performance`, the kernel logs:
   ```text
   bitland-mifs-wmi B60BFB48-3E5B-49E4-A0E9-8CFFE1B3434B-4: PM: dpm_run_callback(): bitland_mifs_wmi_resume [bitland_mifs_wmi] returns -95
   bitland-mifs-wmi B60BFB48-3E5B-49E4-A0E9-8CFFE1B3434B-4: PM: failed to resume: error -95
   ```

## Exact Changes Needed in `drivers/platform/x86/bitland-mifs-wmi.c`

1. In `bitland_check_performance_capability()` (accept both barrel DC and USB-C AC when supplied,
   or match DMI `XIAOMI` / `TM2309` for USB-C-only models):
   ```c
   if (output.val != WMI_SYSTEM_AC_CIRCULARHOLE &&
       output.val != WMI_SYSTEM_AC_TYPEC)
       return -EOPNOTSUPP;
   ```
2. In `bitland_mifs_wmi_resume()` (do not fail device PM resume if the saved profile is disallowed
   under the current power source):
   ```c
   int ret = laptop_profile_set(data->pp_dev, data->saved_profile);
   if (ret == -EOPNOTSUPP) {
       dev_dbg(dev, "Skipping profile %d restore on resume (unsupported on current power source)\n",
               data->saved_profile);
       return 0;
   }
   return ret;
   ```

## Building & Testing Locally on Fedora (via DKMS)

1. Fetch the exact matching Fedora kernel source for your running kernel:
   ```bash
   sudo dnf install kernel-devel dkms rpm-build
   dnf download --source kernel
   rpm2cpio kernel-*.src.rpm | cpio -idmv 'linux-*.tar.xz'
   tar -xf linux-*.tar.xz --wildcards '*/drivers/platform/x86/bitland-mifs-wmi.c'
   ```
2. Apply the two small edits above to `bitland-mifs-wmi.c` in a DKMS source directory
   `/usr/src/bitland-mifs-wmi-1.0/` with a minimal `Makefile`:
   ```makefile
   obj-m := bitland-mifs-wmi.o
   KDIR ?= /lib/modules/$(shell uname -r)/build
   all:
   	$(MAKE) -C $(KDIR) M=$(PWD) modules
   clean:
   	$(MAKE) -C $(KDIR) M=$(PWD) clean
   ```
   and `dkms.conf`:
   ```ini
   PACKAGE_NAME="bitland-mifs-wmi"
   PACKAGE_VERSION="1.0"
   BUILT_MODULE_NAME[0]="bitland-mifs-wmi"
   DEST_MODULE_LOCATION[0]="/updates/dkms"
   AUTOINSTALL="yes"
   ```
3. Build and install:
   ```bash
   sudo dkms add -m bitland-mifs-wmi -v 1.0
   sudo dkms build -m bitland-mifs-wmi -v 1.0
   sudo dkms install -m bitland-mifs-wmi -v 1.0
   ```
   *(If Secure Boot is enabled, sign the built module with your enrolled MOK key before loading.)*

Once loaded, `mifs-powerd` automatically picks up full programmatic `balanced-performance` and
`performance` profile switching in `mifs-powerctl` and the tray menu without any code or config
changes.
