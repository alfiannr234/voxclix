use std::sync::{Mutex, OnceLock};

use anyhow::{anyhow, Result};

/// OS audio capture (recording) endpoint metadata used for auto-switching default microphone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingEndpoint {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

static ACTIVE_RESTORE_ID: OnceLock<Mutex<Option<String>>> = OnceLock::new();

fn restore_slot() -> &'static Mutex<Option<String>> {
    ACTIVE_RESTORE_ID.get_or_init(|| Mutex::new(None))
}

/// Registers the original default microphone endpoint ID so panic/Ctrl+C/exit hooks can restore it.
pub fn register_active_restore(original_id: String) {
    if let Ok(mut guard) = restore_slot().lock() {
        *guard = Some(original_id);
    }
}

/// Clears any pending auto-restore endpoint ID after a manual or normal restoration.
pub fn clear_active_restore() {
    if let Ok(mut guard) = restore_slot().lock() {
        *guard = None;
    }
}

/// Restores the original default recording endpoint if one is currently registered.
pub fn restore_if_active() -> Result<bool> {
    let maybe_id = {
        let mut guard = restore_slot()
            .lock()
            .map_err(|_| anyhow!("Restore state lock poisoned"))?;
        guard.take()
    };

    if let Some(original_id) = maybe_id {
        set_default_recording_endpoint(&original_id)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Finds the best matching virtual microphone capture endpoint by explicit ID or well-known driver names.
pub fn find_virtual_mic_endpoint(
    endpoints: &[RecordingEndpoint],
    preferred_id: Option<&str>,
) -> Option<RecordingEndpoint> {
    if let Some(pref) = preferred_id.filter(|s| !s.is_empty()) {
        if let Some(found) = endpoints.iter().find(|ep| ep.id == pref) {
            return Some(found.clone());
        }
    }

    let keywords = [
        "voxclix cable output",
        "voxclix virtual",
        "voxclix",
        "cable output",
        "vb-audio",
        "blackhole",
        "virtual",
    ];
    for kw in keywords {
        if let Some(found) = endpoints
            .iter()
            .find(|ep| ep.name.to_ascii_lowercase().contains(kw))
        {
            return Some(found.clone());
        }
    }
    None
}

/// Lists all active OS recording endpoints.
pub fn list_recording_endpoints() -> Result<Vec<RecordingEndpoint>> {
    platform::list_recording_endpoints()
}

/// Returns the current OS default recording endpoint.
pub fn get_default_recording_endpoint() -> Result<RecordingEndpoint> {
    platform::get_default_recording_endpoint()
}

/// Switches the OS default recording endpoint across all audio roles.
pub fn set_default_recording_endpoint(endpoint_id: &str) -> Result<()> {
    platform::set_default_recording_endpoint(endpoint_id)
}

#[cfg(target_os = "windows")]
#[allow(non_snake_case)]
mod platform {
    use super::RecordingEndpoint;
    use anyhow::{anyhow, Context, Result};
    use std::ffi::c_void;
    use windows::core::{interface, GUID, HRESULT, HSTRING, IUnknown, IUnknown_Vtbl, PCWSTR, PWSTR};
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
    use windows::Win32::Media::Audio::{
        eCapture, eCommunications, eConsole, eMultimedia, ERole, IMMDevice, IMMDeviceEnumerator,
        MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED, STGM_READ,
    };

    const CLSID_POLICY_CONFIG_CLIENT: GUID =
        GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

    // Undocumented Windows Core Audio policy COM interface; methods must match C++ vtable slot order.
    #[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
    unsafe trait IPolicyConfig: IUnknown {
        unsafe fn GetMixFormat(&self, device_id: PCWSTR, format: *mut *mut c_void) -> HRESULT;
        unsafe fn GetDeviceFormat(
            &self,
            device_id: PCWSTR,
            default: i32,
            format: *mut *mut c_void,
        ) -> HRESULT;
        unsafe fn ResetDeviceFormat(&self, device_id: PCWSTR) -> HRESULT;
        unsafe fn SetDeviceFormat(
            &self,
            device_id: PCWSTR,
            endpoint_format: *mut c_void,
            mix_format: *mut c_void,
        ) -> HRESULT;
        unsafe fn GetProcessingPeriod(
            &self,
            device_id: PCWSTR,
            default: i32,
            default_period: *mut i64,
            min_period: *mut i64,
        ) -> HRESULT;
        unsafe fn SetProcessingPeriod(&self, device_id: PCWSTR, period: *const i64) -> HRESULT;
        unsafe fn GetShareMode(&self, device_id: PCWSTR, mode: *mut c_void) -> HRESULT;
        unsafe fn SetShareMode(&self, device_id: PCWSTR, mode: *const c_void) -> HRESULT;
        unsafe fn GetPropertyValue(
            &self,
            device_id: PCWSTR,
            key: *const c_void,
            value: *mut c_void,
        ) -> HRESULT;
        unsafe fn SetPropertyValue(
            &self,
            device_id: PCWSTR,
            key: *const c_void,
            value: *const c_void,
        ) -> HRESULT;
        unsafe fn SetDefaultEndpoint(&self, device_id: PCWSTR, role: ERole) -> HRESULT;
        unsafe fn SetEndpointVisibility(&self, device_id: PCWSTR, visible: i32) -> HRESULT;
    }

    struct ComGuard {
        should_uninit: bool,
    }

    impl ComGuard {
        fn init() -> Result<Self> {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr.is_ok() {
                Ok(Self {
                    should_uninit: true,
                })
            } else if hr == RPC_E_CHANGED_MODE {
                // Thread is already COM-initialized (e.g., STA from GUI framework); reuse without uninit.
                Ok(Self {
                    should_uninit: false,
                })
            } else {
                Err(anyhow!("CoInitializeEx failed: {:?}", hr))
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                unsafe { CoUninitialize() };
            }
        }
    }

    fn read_device_info(device: &IMMDevice, default_id: Option<&str>) -> Result<RecordingEndpoint> {
        unsafe {
            let pwstr: PWSTR = device.GetId().context("IMMDevice::GetId failed")?;
            let id = pwstr.to_string().unwrap_or_default();
            CoTaskMemFree(Some(pwstr.0 as *const c_void));

            let store = device
                .OpenPropertyStore(STGM_READ)
                .context("IMMDevice::OpenPropertyStore failed")?;
            let prop = store
                .GetValue(&PKEY_Device_FriendlyName)
                .context("IPropertyStore::GetValue(FriendlyName) failed")?;
            let name = prop.to_string();

            let is_default = default_id.map_or(false, |d| d == id);
            Ok(RecordingEndpoint {
                id,
                name: if name.trim().is_empty() {
                    "Perangkat Audio Tanpa Nama".to_string()
                } else {
                    name
                },
                is_default,
            })
        }
    }

    pub fn list_recording_endpoints() -> Result<Vec<RecordingEndpoint>> {
        let _com = ComGuard::init()?;
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .context("Failed to create MMDeviceEnumerator")?;

            let default_id = enumerator
                .GetDefaultAudioEndpoint(eCapture, eConsole)
                .ok()
                .and_then(|dev| {
                    let pwstr = dev.GetId().ok()?;
                    let s = pwstr.to_string().ok();
                    CoTaskMemFree(Some(pwstr.0 as *const c_void));
                    s
                });

            let collection = enumerator
                .EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)
                .context("EnumAudioEndpoints(eCapture) failed")?;
            let count = collection.GetCount().context("GetCount failed")?;

            let mut endpoints = Vec::with_capacity(count as usize);
            for idx in 0..count {
                if let Ok(device) = collection.Item(idx) {
                    if let Ok(info) = read_device_info(&device, default_id.as_deref()) {
                        endpoints.push(info);
                    }
                }
            }
            Ok(endpoints)
        }
    }

    pub fn get_default_recording_endpoint() -> Result<RecordingEndpoint> {
        let _com = ComGuard::init()?;
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .context("Failed to create MMDeviceEnumerator")?;
            let default_dev = enumerator
                .GetDefaultAudioEndpoint(eCapture, eConsole)
                .context("No active default recording device found")?;
            let mut info = read_device_info(&default_dev, None)?;
            info.is_default = true;
            Ok(info)
        }
    }

    pub fn set_default_recording_endpoint(endpoint_id: &str) -> Result<()> {
        if endpoint_id.trim().is_empty() {
            return Err(anyhow!("Endpoint ID cannot be empty"));
        }
        let _com = ComGuard::init()?;
        unsafe {
            let policy_config: IPolicyConfig =
                CoCreateInstance(&CLSID_POLICY_CONFIG_CLIENT, None, CLSCTX_ALL)
                    .context("Failed to instantiate CPolicyConfigClient")?;

            let id_hstring = HSTRING::from(endpoint_id);
            let id_ptr = PCWSTR(id_hstring.as_ptr());

            for role in [eConsole, eMultimedia, eCommunications] {
                let hr = policy_config.SetDefaultEndpoint(id_ptr, role);
                hr.ok().with_context(|| {
                    format!("IPolicyConfig::SetDefaultEndpoint failed for role {:?}", role)
                })?;
            }
            Ok(())
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::RecordingEndpoint;
    use anyhow::{anyhow, Context, Result};
    use std::process::Command;

    pub fn list_recording_endpoints() -> Result<Vec<RecordingEndpoint>> {
        let default_name = get_default_recording_endpoint()
            .map(|ep| ep.id)
            .unwrap_or_default();

        let output = Command::new("pactl")
            .args(["list", "short", "sources"])
            .output()
            .context("Failed to execute `pactl list short sources`")?;
        if !output.status.success() {
            return Err(anyhow!(
                "pactl returned non-zero status: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut endpoints = Vec::new();
        for line in stdout.lines() {
            let mut parts = line.split('\t');
            let _idx = parts.next();
            if let Some(name) = parts.next() {
                if name.ends_with(".monitor") {
                    continue;
                }
                endpoints.push(RecordingEndpoint {
                    id: name.to_string(),
                    name: name.to_string(),
                    is_default: name == default_name,
                });
            }
        }
        Ok(endpoints)
    }

    pub fn get_default_recording_endpoint() -> Result<RecordingEndpoint> {
        let output = Command::new("pactl")
            .args(["get-default-source"])
            .output()
            .context("Failed to execute `pactl get-default-source`")?;
        if !output.status.success() {
            return Err(anyhow!(
                "pactl get-default-source failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        let id = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if id.is_empty() {
            return Err(anyhow!("No default PulseAudio/PipeWire source found"));
        }
        Ok(RecordingEndpoint {
            name: id.clone(),
            id,
            is_default: true,
        })
    }

    pub fn set_default_recording_endpoint(endpoint_id: &str) -> Result<()> {
        let output = Command::new("pactl")
            .args(["set-default-source", endpoint_id])
            .output()
            .context("Failed to execute `pactl set-default-source`")?;
        if !output.status.success() {
            return Err(anyhow!(
                "pactl set-default-source failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::RecordingEndpoint;
    use anyhow::{anyhow, Result};
    use coreaudio_sys::*;
    use std::ffi::CStr;
    use std::mem::{size_of, zeroed};
    use std::ptr::null;

    fn get_device_name(device_id: AudioDeviceID) -> String {
        unsafe {
            let address = AudioObjectPropertyAddress {
                mSelector: kAudioObjectPropertyName,
                mScope: kAudioObjectPropertyScopeGlobal,
                mElement: kAudioObjectPropertyElementMaster,
            };
            let mut cf_name: CFStringRef = null();
            let mut size = size_of::<CFStringRef>() as u32;
            let status = AudioObjectGetPropertyData(
                device_id,
                &address,
                0,
                null(),
                &mut size,
                (&mut cf_name as *mut CFStringRef).cast(),
            );
            if status != 0 || cf_name.is_null() {
                return format!("AudioDevice {device_id}");
            }
            let mut buf = [0i8; 256];
            let ok = CFStringGetCString(
                cf_name,
                buf.as_mut_ptr(),
                buf.len() as isize,
                kCFStringEncodingUTF8,
            );
            CFRelease(cf_name.cast());
            if ok != 0 {
                CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
            } else {
                format!("AudioDevice {device_id}")
            }
        }
    }

    fn device_has_input(device_id: AudioDeviceID) -> bool {
        unsafe {
            let address = AudioObjectPropertyAddress {
                mSelector: kAudioDevicePropertyStreamConfiguration,
                mScope: kAudioDevicePropertyScopeInput,
                mElement: kAudioObjectPropertyElementMaster,
            };
            let mut size = 0u32;
            if AudioObjectGetPropertyDataSize(device_id, &address, 0, null(), &mut size) != 0
                || size == 0
            {
                return false;
            }
            let mut raw = vec![0u8; size as usize];
            if AudioObjectGetPropertyData(
                device_id,
                &address,
                0,
                null(),
                &mut size,
                raw.as_mut_ptr().cast(),
            ) != 0
            {
                return false;
            }
            let list = &*(raw.as_ptr() as *const AudioBufferList);
            list.mNumberBuffers > 0
        }
    }

    pub fn list_recording_endpoints() -> Result<Vec<RecordingEndpoint>> {
        let default_id = get_default_recording_endpoint().ok().map(|e| e.id);
        unsafe {
            let address = AudioObjectPropertyAddress {
                mSelector: kAudioHardwarePropertyDevices,
                mScope: kAudioObjectPropertyScopeGlobal,
                mElement: kAudioObjectPropertyElementMaster,
            };
            let mut size = 0u32;
            let status = AudioObjectGetPropertyDataSize(
                kAudioObjectSystemObject,
                &address,
                0,
                null(),
                &mut size,
            );
            if status != 0 {
                return Err(anyhow!("CoreAudio device enumeration failed: {status}"));
            }
            let count = size as usize / size_of::<AudioDeviceID>();
            let mut ids = vec![0 as AudioDeviceID; count];
            let status = AudioObjectGetPropertyData(
                kAudioObjectSystemObject,
                &address,
                0,
                null(),
                &mut size,
                ids.as_mut_ptr().cast(),
            );
            if status != 0 {
                return Err(anyhow!("CoreAudio device read failed: {status}"));
            }

            let mut out = Vec::new();
            for dev_id in ids {
                if device_has_input(dev_id) {
                    let id_str = dev_id.to_string();
                    out.push(RecordingEndpoint {
                        is_default: default_id.as_deref() == Some(&id_str),
                        id: id_str,
                        name: get_device_name(dev_id),
                    });
                }
            }
            Ok(out)
        }
    }

    pub fn get_default_recording_endpoint() -> Result<RecordingEndpoint> {
        unsafe {
            let address = AudioObjectPropertyAddress {
                mSelector: kAudioHardwarePropertyDefaultInputDevice,
                mScope: kAudioObjectPropertyScopeGlobal,
                mElement: kAudioObjectPropertyElementMaster,
            };
            let mut dev_id: AudioDeviceID = zeroed();
            let mut size = size_of::<AudioDeviceID>() as u32;
            let status = AudioObjectGetPropertyData(
                kAudioObjectSystemObject,
                &address,
                0,
                null(),
                &mut size,
                (&mut dev_id as *mut AudioDeviceID).cast(),
            );
            if status != 0 {
                return Err(anyhow!("CoreAudio default input query failed: {status}"));
            }
            Ok(RecordingEndpoint {
                id: dev_id.to_string(),
                name: get_device_name(dev_id),
                is_default: true,
            })
        }
    }

    pub fn set_default_recording_endpoint(endpoint_id: &str) -> Result<()> {
        let mut dev_id: AudioDeviceID = endpoint_id
            .parse()
            .map_err(|_| anyhow!("Invalid CoreAudio device ID: {endpoint_id}"))?;
        unsafe {
            let address = AudioObjectPropertyAddress {
                mSelector: kAudioHardwarePropertyDefaultInputDevice,
                mScope: kAudioObjectPropertyScopeGlobal,
                mElement: kAudioObjectPropertyElementMaster,
            };
            let status = AudioObjectSetPropertyData(
                kAudioObjectSystemObject,
                &address,
                0,
                null(),
                size_of::<AudioDeviceID>() as u32,
                (&mut dev_id as *mut AudioDeviceID).cast(),
            );
            if status != 0 {
                return Err(anyhow!("CoreAudio set default input failed: {status}"));
            }
            Ok(())
        }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
mod platform {
    use super::RecordingEndpoint;
    use anyhow::{anyhow, Result};

    pub fn list_recording_endpoints() -> Result<Vec<RecordingEndpoint>> {
        Ok(Vec::new())
    }

    pub fn get_default_recording_endpoint() -> Result<RecordingEndpoint> {
        Err(anyhow!("Unsupported platform for device switching"))
    }

    pub fn set_default_recording_endpoint(_endpoint_id: &str) -> Result<()> {
        Err(anyhow!("Unsupported platform for device switching"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_virtual_mic_prefers_explicit_id_then_known_drivers() {
        let eps = vec![
            RecordingEndpoint {
                id: "mic-1".into(),
                name: "Microphone (Realtek Audio)".into(),
                is_default: true,
            },
            RecordingEndpoint {
                id: "vac-1".into(),
                name: "CABLE Output (VB-Audio Virtual Cable)".into(),
                is_default: false,
            },
            RecordingEndpoint {
                id: "bh-1".into(),
                name: "BlackHole 2ch".into(),
                is_default: false,
            },
        ];

        let preferred = find_virtual_mic_endpoint(&eps, Some("bh-1")).unwrap();
        assert_eq!(preferred.id, "bh-1");

        let auto = find_virtual_mic_endpoint(&eps, None).unwrap();
        assert_eq!(auto.id, "vac-1");

        let only_real = vec![eps[0].clone()];
        assert!(find_virtual_mic_endpoint(&only_real, None).is_none());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_read_only_endpoint_enumeration_succeeds() {
        // Strictly read-only query; never modifies the system default microphone.
        let eps = list_recording_endpoints().expect("Core Audio endpoint listing should succeed");
        if !eps.is_empty() {
            let def = get_default_recording_endpoint().expect("Default endpoint should be readable");
            assert!(!def.id.is_empty());
            assert!(!def.name.is_empty());
        }
    }
}
