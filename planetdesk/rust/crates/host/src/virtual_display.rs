//! Virtual monitor support through the open-source Virtual Display Driver.
//!
//! The driver (MIT, <https://github.com/VirtualDrivers/Virtual-Display-Driver>)
//! is installed by `tools/install-virtual-display-driver.ps1`; its binaries are
//! never vendored into this repository. The host talks to the installed driver
//! through the two interfaces it publishes:
//!
//! * `C:\VirtualDisplayDriver\vdd_settings.xml` for the monitor count and the
//!   mode list the driver advertises (custom tablet resolutions/refresh rates).
//! * the control named pipe `\\.\pipe\MTTVirtualDisplayPipe`, where
//!   `SETDISPLAYCOUNT <n>` updates that XML and `RELOAD_DRIVER` asks the driver
//!   to rebuild its adapter and monitors.
//!
//! A settings change only reaches the driver when the display device restarts,
//! so the module restarts `Root\MttVDD` through the configuration manager. That
//! needs the host to run elevated once; a non-elevated host reports a clear
//! error instead of silently pretending a monitor exists.
//!
//! Everything here is best effort by design: a machine without the driver keeps
//! working on its physical display, and the controller is told why.

#[cfg(windows)]
pub use imp::{add, ensure_installed, is_virtual_device, remove, supported, VirtualMonitor};

#[cfg(not(windows))]
pub use stub::{add, ensure_installed, is_virtual_device, remove, supported, VirtualMonitor};

#[cfg(not(windows))]
mod stub {
    use anyhow::{bail, Result};

    #[derive(Debug, Clone, Default)]
    pub struct VirtualMonitor {
        pub device_name: String,
        pub width: u32,
        pub height: u32,
        pub refresh_hz: u32,
    }

    pub fn add(_width: u32, _height: u32, _refresh_hz: u32) -> Result<VirtualMonitor> {
        bail!("virtual displays are only supported on the Windows host")
    }

    pub fn remove() -> Result<()> {
        Ok(())
    }

    pub fn supported() -> bool {
        false
    }

    pub fn ensure_installed() -> Result<()> {
        Ok(())
    }

    pub fn is_virtual_device(_name: &str) -> bool {
        false
    }
}

#[cfg(windows)]
mod imp {
    use anyhow::{anyhow, bail, Context, Result};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use windows::core::PCWSTR;
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Disable_DevNode, CM_Enable_DevNode, CM_Get_DevNode_Status, CM_Locate_DevNodeW,
        SetupDiCallClassInstaller, SetupDiCreateDeviceInfoList, SetupDiCreateDeviceInfoW,
        SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
        SetupDiGetDeviceInstanceIdW, SetupDiGetDeviceRegistryPropertyW,
        SetupDiSetDeviceRegistryPropertyW, UpdateDriverForPlugAndPlayDevicesW,
        CM_DEVNODE_STATUS_FLAGS, CM_DISABLE_UI_NOT_OK, CM_LOCATE_DEVNODE_NORMAL, CM_PROB,
        CM_PROB_DISABLED, CR_SUCCESS, DICD_GENERATE_ID, DIF_REGISTERDEVICE, DIGCF_PRESENT,
        GUID_DEVCLASS_DISPLAY, INSTALLFLAG_FORCE, SPDRP_HARDWAREID, SP_DEVINFO_DATA,
    };

    // The MIT-licensed VirtualDrivers package (see vdd/LICENSE). Bundling it
    // lets the host install the driver itself, so users never run a script.
    const DRIVER_FILES: [(&str, &[u8]); 3] = [
        ("MttVDD.inf", include_bytes!("../vdd/MttVDD.inf")),
        ("MttVDD.cat", include_bytes!("../vdd/MttVDD.cat")),
        ("MttVDD.dll", include_bytes!("../vdd/MttVDD.dll")),
    ];
    const HARDWARE_ID: &str = "Root\\MttVDD";
    const DEFAULT_CONFIG: &str = include_str!("../vdd/vdd_settings.xml");
    use windows::Win32::Graphics::Gdi::{
        ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplaySettingsW, CDS_UPDATEREGISTRY,
        DEVMODEW, DISPLAY_DEVICEW, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISP_CHANGE_SUCCESSFUL,
        DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH, ENUM_CURRENT_SETTINGS,
    };

    const DEFAULT_SETTINGS: &str = r"C:\VirtualDisplayDriver\vdd_settings.xml";
    const MARKER: &str = "<!-- planetdesk-virtual-display -->";

    /// One monitor this host created. Dropped (or [`remove`]d) at session end.
    #[derive(Debug, Clone, Default)]
    pub struct VirtualMonitor {
        pub device_name: String,
        pub width: u32,
        pub height: u32,
        pub refresh_hz: u32,
    }

    /// What we changed in the driver config, so removal can put it back.
    struct Added {
        settings_path: std::path::PathBuf,
        original_count: u32,
        mode_block: String,
        device_name: String,
    }

    static ADDED: OnceLock<Mutex<Option<Added>>> = OnceLock::new();

    fn added_cell() -> &'static Mutex<Option<Added>> {
        ADDED.get_or_init(|| Mutex::new(None))
    }

    fn settings_path() -> std::path::PathBuf {
        std::env::var_os("PD_VDD_SETTINGS")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(DEFAULT_SETTINGS))
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn device_name_string(raw: &[u16]) -> String {
        let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
        String::from_utf16_lossy(&raw[..end])
    }

    /// Says whether a display looks like the Virtual Display Driver output.
    pub fn is_virtual_device(name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        lower.contains("virtual display") || lower.contains("vdd") || lower.contains("mttvdd")
    }

    /// Usable once the driver device exists. [`ensure_installed`] creates it.
    pub fn supported() -> bool {
        find_driver_instance().is_ok()
    }

    /// Installs the bundled driver when it is missing, then parks the device
    /// disabled so no extra monitor exists outside a session. Needs the host
    /// to run elevated, which it already must to add monitors.
    pub fn ensure_installed() -> Result<()> {
        let path = settings_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        if !path.is_file() {
            std::fs::write(&path, DEFAULT_CONFIG)
                .with_context(|| format!("write {}", path.display()))?;
        }
        if find_driver_instance().is_ok() {
            // Already installed: make sure no virtual monitor survives a
            // reboot or a crashed session. It only exists while a session asks.
            if added_cell().lock().map(|g| g.is_none()).unwrap_or(false) {
                set_device_enabled(false)?;
            }
            return Ok(());
        }
        let dir = std::path::PathBuf::from(
            std::env::var_os("ProgramData").unwrap_or_else(|| "C:\\ProgramData".into()),
        )
        .join("PlanetDesk")
        .join("VirtualDisplayDriver");
        std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        for (name, bytes) in DRIVER_FILES {
            std::fs::write(dir.join(name), bytes).with_context(|| format!("write {name}"))?;
        }
        let inf = dir.join("MttVDD.inf");
        let inf_text = inf.display().to_string();
        tracing::info!(inf = %inf_text, "installing the virtual display driver");
        let status = std::process::Command::new("pnputil")
            .args(["/add-driver", &inf_text])
            .stdout(std::process::Stdio::null())
            .status()
            .context("run pnputil")?;
        if !status.success() {
            bail!("pnputil could not add the virtual display driver ({status}); run the host as administrator");
        }
        unsafe {
            let set = SetupDiCreateDeviceInfoList(Some(&GUID_DEVCLASS_DISPLAY), None)
                .context("create device info list")?;
            let mut info = SP_DEVINFO_DATA {
                cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            let name = wide("MttVDD");
            let result = (|| -> Result<()> {
                SetupDiCreateDeviceInfoW(
                    set,
                    PCWSTR(name.as_ptr()),
                    &GUID_DEVCLASS_DISPLAY,
                    PCWSTR::null(),
                    None,
                    DICD_GENERATE_ID,
                    Some(&mut info),
                )
                .context("create the virtual display device")?;
                let ids: Vec<u8> = HARDWARE_ID
                    .encode_utf16()
                    .chain([0, 0])
                    .flat_map(u16::to_le_bytes)
                    .collect();
                SetupDiSetDeviceRegistryPropertyW(set, &mut info, SPDRP_HARDWAREID, Some(&ids))
                    .context("set the virtual display hardware id")?;
                SetupDiCallClassInstaller(DIF_REGISTERDEVICE, set, Some(&info)).context(
                    "register the virtual display device (run the host as administrator)",
                )?;
                Ok(())
            })();
            let _ = SetupDiDestroyDeviceInfoList(set);
            result?;
            let hwid = wide(HARDWARE_ID);
            let inf_w = wide(&inf_text);
            UpdateDriverForPlugAndPlayDevicesW(
                None,
                PCWSTR(hwid.as_ptr()),
                PCWSTR(inf_w.as_ptr()),
                INSTALLFLAG_FORCE,
                None,
            )
            .context("bind the virtual display driver")?;
        }
        // Starting the driver adds its default monitor; park it until a session asks.
        std::thread::sleep(Duration::from_millis(1500));
        set_device_enabled(false)?;
        tracing::info!("virtual display driver installed");
        Ok(())
    }

    /// All display devices Windows currently has attached to the desktop.
    fn attached_display_names() -> Vec<String> {
        let mut out = Vec::new();
        let mut index = 0u32;
        loop {
            let mut device = DISPLAY_DEVICEW {
                cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            let ok = unsafe { EnumDisplayDevicesW(PCWSTR::null(), index, &mut device, 0) };
            if !ok.as_bool() {
                break;
            }
            index += 1;
            if device.StateFlags.0 & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP.0 == 0 {
                continue;
            }
            out.push(device_name_string(&device.DeviceName));
        }
        out
    }

    /// Finds the virtual monitor Windows just attached. Newly appeared names are
    /// preferred; the driver's own device string is the fallback.
    fn wait_for_virtual(before: &[String], timeout: Duration) -> Result<String> {
        let deadline = Instant::now() + timeout;
        let mut last;
        loop {
            let now = attached_display_names();
            last = now.clone();
            if let Some(name) = now.iter().find(|n| !before.contains(n)) {
                return Ok(name.clone());
            }
            if let Some(name) = now.iter().find(|n| virtual_display_name(n)) {
                return Ok(name.clone());
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        bail!(
            "the virtual display driver did not attach a monitor (attached: {})",
            last.join(", ")
        )
    }

    /// Reads the friendly device string for a `\\.\DISPLAYn` name.
    fn virtual_display_name(device_name: &str) -> bool {
        let mut index = 0u32;
        loop {
            let mut device = DISPLAY_DEVICEW {
                cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            let ok = unsafe { EnumDisplayDevicesW(PCWSTR::null(), index, &mut device, 0) };
            if !ok.as_bool() {
                return false;
            }
            index += 1;
            let name = device_name_string(&device.DeviceName);
            if name == device_name {
                let desc = device_name_string(&device.DeviceString);
                let id = device_name_string(&device.DeviceID);
                return is_virtual_device(&desc) || is_virtual_device(&id);
            }
        }
    }

    fn set_display_mode(device_name: &str, width: u32, height: u32, refresh_hz: u32) -> Result<()> {
        let name = wide(device_name);
        let mut mode = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let ok = unsafe {
            EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode)
        };
        if !ok.as_bool() {
            bail!("could not read the current mode of {device_name}");
        }
        mode.dmPelsWidth = width;
        mode.dmPelsHeight = height;
        mode.dmDisplayFrequency = refresh_hz;
        mode.dmFields |= DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
        let change = unsafe {
            ChangeDisplaySettingsExW(
                PCWSTR(name.as_ptr()),
                Some(&mode),
                None,
                CDS_UPDATEREGISTRY,
                None,
            )
        };
        if change != DISP_CHANGE_SUCCESSFUL {
            bail!("ChangeDisplaySettingsExW({device_name}) failed: {change:?}");
        }
        Ok(())
    }

    fn config_text(path: &std::path::Path) -> Result<String> {
        let bytes = std::fs::read(path)
            .with_context(|| format!("read virtual display settings {}", path.display()))?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn count_from_config(xml: &str) -> Option<u32> {
        let start = xml.find("<count>")? + "<count>".len();
        let end = xml[start..].find("</count>")? + start;
        xml[start..end].trim().parse().ok()
    }

    fn replace_count(xml: &str, count: u32) -> String {
        let Some(start) = xml.find("<count>").map(|i| i + "<count>".len()) else {
            return xml.to_string();
        };
        let Some(end) = xml[start..].find("</count>").map(|i| i + start) else {
            return xml.to_string();
        };
        let indent: String = xml[..start]
            .chars()
            .rev()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        format!("{}{}{}{}", &xml[..start], indent, count, &xml[end..])
    }

    fn mode_block(width: u32, height: u32, refresh_hz: u32) -> String {
        format!(
            "        {MARKER}\n        <resolution>\n            <width>{width}</width>\n            <height>{height}</height>\n            <refresh_rate>{refresh_hz}</refresh_rate>\n        </resolution>\n"
        )
    }

    fn insert_mode(xml: &str, block: &str) -> String {
        if xml.contains(MARKER) {
            return xml.to_string();
        }
        // First in the list, because the driver uses the first mode as the
        // monitor's preferred one.
        match xml.find("<resolutions>") {
            Some(at) => {
                let mut at = at + "<resolutions>".len();
                if xml[at..].starts_with('\n') {
                    at += 1;
                }
                format!("{}{}{}", &xml[..at], block, &xml[at..])
            }
            None => format!("{xml}\n{block}"),
        }
    }

    /// Drops a mode block a crashed session left behind.
    fn strip_marked(xml: &str) -> String {
        let Some(at) = xml.find(MARKER) else {
            return xml.to_string();
        };
        let line_start = xml[..at].rfind('\n').map(|i| i + 1).unwrap_or(at);
        let Some(end) = xml[at..].find("</resolution>") else {
            return xml.to_string();
        };
        let mut end = at + end + "</resolution>".len();
        if xml[end..].starts_with('\n') {
            end += 1;
        }
        format!("{}{}", &xml[..line_start], &xml[end..])
    }

    fn remove_mode(xml: &str, block: &str) -> String {
        if !xml.contains(block) {
            return xml.to_string();
        }
        xml.replacen(block, "", 1)
    }

    fn locate_device() -> Result<(String, u32)> {
        let instance = find_driver_instance()?;
        let instance_w = wide(&instance);
        let mut devinst = 0u32;
        let status = unsafe {
            CM_Locate_DevNodeW(
                &mut devinst,
                PCWSTR(instance_w.as_ptr()),
                CM_LOCATE_DEVNODE_NORMAL,
            )
        };
        if status != CR_SUCCESS {
            bail!("CM_Locate_DevNodeW({instance}) failed: {:?}", status);
        }
        Ok((instance, devinst))
    }

    fn device_disabled(devinst: u32) -> bool {
        let mut flags = CM_DEVNODE_STATUS_FLAGS(0);
        let mut problem = CM_PROB(0);
        let status = unsafe { CM_Get_DevNode_Status(&mut flags, &mut problem, devinst, 0) };
        status == CR_SUCCESS && problem == CM_PROB_DISABLED
    }

    /// Enables or disables the driver device. The driver reads
    /// `vdd_settings.xml` only while starting, and a disabled device has no
    /// monitors at all, which is the idle state we want.
    fn set_device_enabled(enabled: bool) -> Result<()> {
        let (instance, devinst) = locate_device()?;
        let disabled = device_disabled(devinst);
        if !disabled {
            let status = unsafe { CM_Disable_DevNode(devinst, CM_DISABLE_UI_NOT_OK) };
            if status != CR_SUCCESS {
                bail!(
                    "could not disable {instance} ({status:?}); run the PlanetDesk host as administrator"
                );
            }
            if enabled {
                std::thread::sleep(Duration::from_millis(500));
            }
        }
        if enabled {
            let status = unsafe { CM_Enable_DevNode(devinst, 0) };
            if status != CR_SUCCESS {
                bail!("could not enable {instance} ({status:?})");
            }
        }
        Ok(())
    }

    /// Finds the device instance id of `Root\MttVDD` (e.g. `ROOT\MTTVDD\0000`).
    fn find_driver_instance() -> Result<String> {
        unsafe {
            let set = SetupDiGetClassDevsW(
                Some(&GUID_DEVCLASS_DISPLAY),
                PCWSTR::null(),
                None,
                DIGCF_PRESENT,
            )
            .context("enumerate display devices")?;
            let mut found = None;
            let mut index = 0u32;
            loop {
                let mut info = SP_DEVINFO_DATA {
                    cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                    ..Default::default()
                };
                if SetupDiEnumDeviceInfo(set, index, &mut info).is_err() {
                    break;
                }
                index += 1;
                let mut buf = [0u16; 256];
                if SetupDiGetDeviceInstanceIdW(set, &info, Some(&mut buf), None).is_ok() {
                    let id = device_name_string(&buf);
                    // Installers name the node either ROOT\MTTVDD\n or
                    // ROOT\DISPLAY\n, so the hardware id is the reliable match.
                    let mut hw = [0u8; 512];
                    let hw_ok = SetupDiGetDeviceRegistryPropertyW(
                        set,
                        &info,
                        SPDRP_HARDWAREID,
                        None,
                        Some(&mut hw),
                        None,
                    )
                    .is_ok();
                    let hw_ids: Vec<u16> = hw
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    let hw_text = String::from_utf16_lossy(&hw_ids).to_ascii_lowercase();
                    let lower = id.to_ascii_lowercase();
                    if lower.contains("mttvdd") || (hw_ok && hw_text.contains("mttvdd")) {
                        found = Some(id);
                        break;
                    }
                }
            }
            let _ = SetupDiDestroyDeviceInfoList(set);
            found.ok_or_else(|| {
                anyhow!(
                    "Virtual Display Driver is not installed; run tools/install-virtual-display-driver.ps1"
                )
            })
        }
    }

    /// Adds one monitor at the requested mode and returns its device name.
    pub fn add(width: u32, height: u32, refresh_hz: u32) -> Result<VirtualMonitor> {
        let width = width.clamp(320, 7680);
        let height = height.clamp(200, 4320);
        let refresh_hz = refresh_hz.clamp(24, 240);

        let path = settings_path();
        if !path.is_file() {
            bail!(
                "Virtual Display Driver settings not found at {}; run tools/install-virtual-display-driver.ps1",
                path.display()
            );
        }

        let mut guard = added_cell()
            .lock()
            .map_err(|_| anyhow!("virtual display state lock poisoned"))?;
        if let Some(existing) = guard.as_ref() {
            // The previous session ended without cleanup. Put the config back
            // before adding our monitor again.
            let _ = restore_config(existing);
            *guard = None;
        }

        // Start from a disabled device so its monitors list is empty.
        let _ = set_device_enabled(false);
        let before = attached_display_names();
        let original = config_text(&path)?;
        let original_count = count_from_config(&original).unwrap_or(1);
        let block = mode_block(width, height, refresh_hz);
        // Exactly one monitor: the one this session asked for.
        let updated = insert_mode(&replace_count(&strip_marked(&original), 1), &block);
        std::fs::write(&path, updated.as_bytes())
            .with_context(|| format!("write {}", path.display()))?;

        if let Err(e) = set_device_enabled(true) {
            // Put the config back so a failed attempt leaves no trace.
            let _ = std::fs::write(&path, original.as_bytes());
            return Err(e);
        }
        let device_name = match wait_for_virtual(&before, Duration::from_secs(8)) {
            Ok(name) => name,
            Err(e) => {
                let _ = std::fs::write(&path, original.as_bytes());
                return Err(e);
            }
        };

        // Windows may pick a default mode after arrival. Ask for the tablet's
        // exact mode so games see 1920x1200@120, not 1024x768.
        if let Err(e) = set_display_mode(&device_name, width, height, refresh_hz) {
            tracing::warn!(error = %e, monitor = %device_name, "could not set virtual display mode");
        }

        *guard = Some(Added {
            settings_path: path,
            original_count,
            mode_block: block,
            device_name: device_name.clone(),
        });
        tracing::info!(monitor = %device_name, width, height, refresh_hz, "virtual monitor added");
        Ok(VirtualMonitor {
            device_name,
            width,
            height,
            refresh_hz,
        })
    }

    fn restore_config(added: &Added) -> Result<()> {
        let xml = config_text(&added.settings_path)?;
        let xml = remove_mode(&xml, &added.mode_block);
        let xml = replace_count(&xml, added.original_count);
        std::fs::write(&added.settings_path, xml.as_bytes())
            .with_context(|| format!("write {}", added.settings_path.display()))?;
        Ok(())
    }

    /// Removes the monitor this module added and restores the driver config.
    pub fn remove() -> Result<()> {
        let mut guard = added_cell()
            .lock()
            .map_err(|_| anyhow!("virtual display state lock poisoned"))?;
        let Some(added) = guard.take() else {
            return Ok(());
        };
        let restore = restore_config(&added);
        let restart = set_device_enabled(false);
        tracing::info!(monitor = %added.device_name, "virtual monitor removed");
        restore?;
        restart
    }

    /// Kept for diagnostics: the mode list currently loaded by the driver.
    #[allow(dead_code)]
    pub fn settings_path_display() -> String {
        settings_path().display().to_string()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const XML: &str = r#"<vdd_settings>
    <count>1</count>
    <resolutions>
        <resolution>
            <width>1920</width>
            <height>1080</height>
            <refresh_rate>60</refresh_rate>
        </resolution>
    </resolutions>
</vdd_settings>
"#;

        #[test]
        fn reads_and_rewrites_monitor_count() {
            assert_eq!(count_from_config(XML), Some(1));
            let updated = replace_count(XML, 2);
            assert_eq!(count_from_config(&updated), Some(2));
            assert!(updated.contains("    <count>2</count>"));
        }

        #[test]
        fn inserts_and_removes_one_mode_block() {
            let block = mode_block(1920, 1200, 120);
            let added = insert_mode(&replace_count(XML, 2), &block);
            assert_eq!(count_from_config(&added), Some(2));
            assert_eq!(added.matches(MARKER).count(), 1);
            assert!(added.contains("<width>1920</width>"));
            assert!(added.contains("<height>1200</height>"));
            assert!(added.contains("<refresh_rate>120</refresh_rate>"));
            // Adding twice must not duplicate the entry.
            assert_eq!(insert_mode(&added, &block), added);

            let restored = remove_mode(&replace_count(&added, 1), &block);
            assert!(!restored.contains(MARKER));
            assert_eq!(count_from_config(&restored), Some(1));
            assert!(restored.contains("<refresh_rate>60</refresh_rate>"));
        }

        #[test]
        fn recognises_virtual_device_names() {
            assert!(is_virtual_device("MttVDD"));
            assert!(is_virtual_device("Virtual Display"));
            assert!(is_virtual_device(r"ROOT\MTTVDD\0000"));
            assert!(!is_virtual_device(r"\\.\DISPLAY1"));
            assert!(!is_virtual_device(r"\\.\DISPLAY7"));
        }
    }
}
