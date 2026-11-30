use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::thread;

use anyhow::{anyhow, Context, Result};
use crossbeam_channel::{unbounded, Receiver};
use flate2::read::DeflateDecoder;

use super::device_switcher::RecordingEndpoint;
use super::engine::AudioDeviceInventory;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const OFFICIAL_VBCABLE_PAGE_URL: &str = "https://vb-audio.com/Cable/";
pub const OFFICIAL_VBCABLE_DOWNLOAD_PREFIX: &str = "https://download.vb-audio.com/Download_CABLE/";
pub const OFFICIAL_VBCABLE_FALLBACK_ZIP: &str =
    "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip";

const MAX_HTML_BYTES: usize = 512 * 1024;
const MAX_ZIP_BYTES: usize = 50 * 1024 * 1024;
const MAX_EXTRACTED_TOTAL_BYTES: u64 = 100 * 1024 * 1024;

/// Category of virtual audio cable currently active on the operating system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VirtualCableKind {
    None,
    VoxClixNative,
    VbAudioCable,
    OtherVirtual,
}

impl VirtualCableKind {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::None => "Belum terpasang",
            Self::VoxClixNative => "VoxClix Virtual Audio Cable (Native)",
            Self::VbAudioCable => "VB-Audio Virtual Cable (WHQL)",
            Self::OtherVirtual => "Virtual Audio Device",
        }
    }
}

/// Discovered custom `VoxClix Virtual Audio Cable` driver package on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomDriverPackage {
    pub inf_path: PathBuf,
    pub sys_path: PathBuf,
    pub cat_path: Option<PathBuf>,
    pub has_compiled_sys: bool,
}

/// Snapshot of virtual audio cable driver presence, source location, and OS driver store status.
#[derive(Clone, Debug)]
pub struct DriverStatusSnapshot {
    pub active_kind: VirtualCableKind,
    pub active_playback_name: Option<String>,
    pub active_capture_name: Option<String>,
    pub custom_package: Option<CustomDriverPackage>,
    pub custom_source_dir: Option<PathBuf>,
    pub voxclix_oem_inf: Option<String>,
    pub wdk_available: bool,
}

/// Streaming progress / completion updates from background driver installer jobs.
#[derive(Clone, Debug)]
pub enum DriverTaskEvent {
    Progress(String),
    Finished {
        ok: bool,
        message: String,
        needs_reboot: bool,
    },
}

/// Classifies which virtual audio cable driver is active from enumerated playback & capture endpoints.
pub fn classify_virtual_cable(
    outputs: &[String],
    endpoints: &[RecordingEndpoint],
) -> VirtualCableKind {
    let has_match = |needles: &[&str]| -> bool {
        outputs.iter().any(|name| {
            let low = name.to_ascii_lowercase();
            needles.iter().any(|n| low.contains(n))
        }) || endpoints.iter().any(|ep| {
            let low = ep.name.to_ascii_lowercase();
            needles.iter().any(|n| low.contains(n))
        })
    };

    if has_match(&["voxclix cable", "voxclix virtual", "voxclix"]) {
        VirtualCableKind::VoxClixNative
    } else if has_match(&["vb-audio", "cable input", "cable output"]) {
        VirtualCableKind::VbAudioCable
    } else if has_match(&["blackhole", "virtual audio", "virtual"]) {
        VirtualCableKind::OtherVirtual
    } else {
        VirtualCableKind::None
    }
}

/// Finds the first matching virtual capture endpoint friendly name for display.
pub fn find_virtual_capture_name(endpoints: &[RecordingEndpoint]) -> Option<String> {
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
        if let Some(ep) = endpoints
            .iter()
            .find(|e| e.name.to_ascii_lowercase().contains(kw))
        {
            return Some(ep.name.clone());
        }
    }
    None
}

/// Locates a custom `VoxClix Virtual Audio Cable` driver package (`voxclix_vac.inf` + `voxclix_vac.sys`)
/// across candidate application and repository directories.
pub fn find_custom_driver_package(search_roots: &[PathBuf]) -> Option<CustomDriverPackage> {
    let mut best_source_only: Option<CustomDriverPackage> = None;

    for root in search_roots {
        let candidates = [
            root.join("driver").join("dist").join("x64"),
            root.join("driver").join("x64"),
            root.join("driver"),
        ];
        for dir in candidates {
            let inf = dir.join("voxclix_vac.inf");
            if !inf.is_file() {
                continue;
            }
            let sys = dir.join("voxclix_vac.sys");
            let cat = dir.join("voxclix_vac.cat");
            let has_sys = sys.is_file();
            let pkg = CustomDriverPackage {
                inf_path: inf,
                sys_path: sys,
                cat_path: cat.is_file().then_some(cat),
                has_compiled_sys: has_sys,
            };
            if has_sys {
                return Some(pkg);
            }
            if best_source_only.is_none() {
                best_source_only = Some(pkg);
            }
        }
    }

    best_source_only
}

/// Finds the `driver/` source folder containing `voxclix_vac.cpp` and `build_driver.ps1`.
pub fn find_custom_driver_source_dir(search_roots: &[PathBuf]) -> Option<PathBuf> {
    for root in search_roots {
        let dir = root.join("driver");
        if dir.join("voxclix_vac.cpp").is_file() && dir.join("voxclix_vac.inf").is_file() {
            return Some(dir);
        }
    }
    None
}

/// Collects candidate base directories relative to the executable and current working directory.
pub fn default_driver_search_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            roots.push(dir.to_path_buf());
            if let Some(parent) = dir.parent() {
                roots.push(parent.to_path_buf());
                if let Some(grandparent) = parent.parent() {
                    roots.push(grandparent.to_path_buf());
                }
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if !roots.contains(&cwd) {
            roots.push(cwd);
        }
    }
    roots
}

/// Parses the newest official `VBCABLE_Driver_Pack*.zip` URL from VB-Audio's HTML page.
/// Strictly restricts returned URLs to `https://download.vb-audio.com/Download_CABLE/`.
pub fn extract_official_vbcable_zip_url(html: &str) -> Option<String> {
    let mut best: Option<(u32, String)> = None;
    let mut rest = html;

    while let Some(idx) = rest.find(OFFICIAL_VBCABLE_DOWNLOAD_PREFIX) {
        let slice = &rest[idx..];
        let end = slice
            .find(|c: char| c == '"' || c == '\'' || c.is_whitespace() || c == '<' || c == '>')
            .unwrap_or(slice.len());
        let candidate = &slice[..end];
        if candidate.starts_with(OFFICIAL_VBCABLE_DOWNLOAD_PREFIX)
            && candidate.to_ascii_lowercase().ends_with(".zip")
            && candidate.contains("VBCABLE_Driver_Pack")
        {
            let digits: String = candidate
                .rsplit('/')
                .next()
                .unwrap_or("")
                .chars()
                .filter(|c| c.is_ascii_digit())
                .collect();
            let ver = digits.parse::<u32>().unwrap_or(0);
            let replace = match &best {
                Some((best_ver, _)) => ver > *best_ver,
                None => true,
            };
            if replace {
                best = Some((ver, candidate.to_string()));
            }
        }
        rest = &slice[end.max(1)..];
    }

    best.map(|(_, url)| url)
}

/// Splits an `https://host/path` URL into `(host, path)`. Rejects non-HTTPS URLs.
pub fn parse_https_url(url: &str) -> Result<(String, String)> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| anyhow!("URL harus menggunakan HTTPS: {url}"))?;
    let (host, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if host.is_empty() || host.contains(char::is_whitespace) || host.contains('@') {
        return Err(anyhow!("Host HTTPS tidak valid: {url}"));
    }
    Ok((host.to_string(), path.to_string()))
}

/// Parses `pnputil /enum-drivers` output to find the published `oemXX.inf` for `voxclix_vac.inf`.
pub fn parse_pnputil_voxclix_oem_inf(output: &str) -> Option<String> {
    let mut current_published: Option<String> = None;

    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            current_published = None;
            continue;
        }
        if let Some((key, val)) = line.split_once(':') {
            let k = key.trim().to_ascii_lowercase();
            let v = val.trim();
            if k.contains("published name") {
                current_published = Some(v.to_string());
            } else if k.contains("original name") && v.eq_ignore_ascii_case("voxclix_vac.inf") {
                if let Some(oem) = current_published.clone() {
                    if is_valid_oem_inf_name(&oem) {
                        return Some(oem);
                    }
                }
            }
        }
    }
    None
}

/// Validates that a driver store name strictly matches `oem<digits>.inf`.
pub fn is_valid_oem_inf_name(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    if let Some(rest) = low.strip_prefix("oem").and_then(|s| s.strip_suffix(".inf")) {
        !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit())
    } else {
        false
    }
}

/// Lightweight driver status inspection safe for app startup: spawns ZERO child processes.
pub fn inspect_driver_status(
    inventory: &AudioDeviceInventory,
    endpoints: &[RecordingEndpoint],
) -> DriverStatusSnapshot {
    inspect_driver_status_inner(inventory, endpoints, false)
}

/// Full driver status inspection that optionally queries Windows Driver Store when custom driver
/// management is active in Settings.
pub fn inspect_driver_status_full(
    inventory: &AudioDeviceInventory,
    endpoints: &[RecordingEndpoint],
) -> DriverStatusSnapshot {
    inspect_driver_status_inner(inventory, endpoints, true)
}

fn inspect_driver_status_inner(
    inventory: &AudioDeviceInventory,
    endpoints: &[RecordingEndpoint],
    query_driver_store: bool,
) -> DriverStatusSnapshot {
    let roots = default_driver_search_roots();
    let custom_package = find_custom_driver_package(&roots);
    let custom_source_dir = find_custom_driver_source_dir(&roots);
    let active_kind = classify_virtual_cable(&inventory.outputs, endpoints);
    let active_capture_name = find_virtual_capture_name(endpoints);

    let should_query_store = query_driver_store
        && (active_kind == VirtualCableKind::VoxClixNative
            || custom_package
                .as_ref()
                .map(|p| p.has_compiled_sys)
                .unwrap_or(false));

    let voxclix_oem_inf = if should_query_store {
        query_installed_voxclix_oem_inf()
    } else {
        None
    };

    DriverStatusSnapshot {
        active_kind,
        active_playback_name: inventory.detected_virtual_output.clone(),
        active_capture_name,
        custom_package,
        custom_source_dir,
        voxclix_oem_inf,
        wdk_available: detect_windows_wdk_installed(),
    }
}

#[cfg(target_os = "windows")]
fn hidden_command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

#[cfg(target_os = "windows")]
fn query_installed_voxclix_oem_inf() -> Option<String> {
    let out = hidden_command("pnputil.exe")
        .arg("/enum-drivers")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    parse_pnputil_voxclix_oem_inf(&text)
}

#[cfg(not(target_os = "windows"))]
fn query_installed_voxclix_oem_inf() -> Option<String> {
    None
}

#[cfg(target_os = "windows")]
fn detect_windows_wdk_installed() -> bool {
    let kits_inc = Path::new(r"C:\Program Files (x86)\Windows Kits\10\Include");
    let Ok(entries) = fs::read_dir(kits_inc) else {
        return false;
    };
    entries
        .flatten()
        .any(|e| e.path().join("km").join("portcls.h").is_file())
}

#[cfg(not(target_os = "windows"))]
fn detect_windows_wdk_installed() -> bool {
    false
}

/// Formats UAC elevation errors into clean, human-readable Indonesian messages.
pub fn format_elevation_error(stderr: &str, exit_code: Option<i32>, fallback: &str) -> String {
    let low = stderr.to_ascii_lowercase();
    if low.contains("canceled by the user")
        || low.contains("cancelled by the user")
        || low.contains("1223")
        || low.contains("0x800704c7")
    {
        return "Instalasi dibatalkan karena izin Administrator (UAC) tidak diberikan. Klik 'Yes' pada jendela UAC untuk melanjutkan.".to_string();
    }
    let first_line = stderr
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('+') && !l.starts_with("At line:"))
        .unwrap_or("");
    if first_line.is_empty() {
        match exit_code {
            Some(code) => format!("{fallback} (kode keluar {code})."),
            None => fallback.to_string(),
        }
    } else {
        format!("{fallback}: {first_line}")
    }
}

/// Extracts a standard ZIP archive safely into `dest_dir` using pure Rust + `flate2`.
/// Supports Stored (0) and Deflate (8) entries and blocks Zip-Slip path traversal.
pub fn extract_zip_safely(zip_bytes: &[u8], dest_dir: &Path) -> Result<()> {
    const EOCD_SIG: u32 = 0x0605_4b50;
    const CD_SIG: u32 = 0x0201_4b50;
    const LFH_SIG: u32 = 0x0403_4b50;

    if zip_bytes.len() < 22 {
        return Err(anyhow!("Arsip ZIP tidak valid atau terlalu kecil."));
    }

    let min_eocd = zip_bytes.len().saturating_sub(22 + 65_535);
    let mut eocd_pos = None;
    for pos in (min_eocd..=zip_bytes.len() - 22).rev() {
        if read_u32_le(zip_bytes, pos) == Some(EOCD_SIG) {
            eocd_pos = Some(pos);
            break;
        }
    }
    let eocd_pos = eocd_pos.ok_or_else(|| anyhow!("End of Central Directory ZIP tidak ditemukan."))?;

    let entry_count = read_u16_le(zip_bytes, eocd_pos + 10)
        .ok_or_else(|| anyhow!("Header EOCD ZIP rusak."))? as usize;
    let cd_size = read_u32_le(zip_bytes, eocd_pos + 12)
        .ok_or_else(|| anyhow!("Header EOCD ZIP rusak."))? as usize;
    let cd_offset = read_u32_le(zip_bytes, eocd_pos + 16)
        .ok_or_else(|| anyhow!("Header EOCD ZIP rusak."))? as usize;

    let cd_end = cd_offset
        .checked_add(cd_size)
        .ok_or_else(|| anyhow!("Offset Central Directory ZIP overflow."))?;
    if cd_end > zip_bytes.len() {
        return Err(anyhow!("Central Directory ZIP melebihi ukuran file."));
    }

    fs::create_dir_all(dest_dir)
        .with_context(|| format!("Gagal membuat folder ekstrak: {}", dest_dir.display()))?;

    let mut cursor = cd_offset;
    let mut total_written: u64 = 0;

    for _ in 0..entry_count {
        if cursor + 46 > cd_end || read_u32_le(zip_bytes, cursor) != Some(CD_SIG) {
            return Err(anyhow!("Entry Central Directory ZIP rusak."));
        }
        let method = read_u16_le(zip_bytes, cursor + 10).unwrap_or(0);
        let compressed_size = read_u32_le(zip_bytes, cursor + 20).unwrap_or(0) as usize;
        let uncompressed_size = read_u32_le(zip_bytes, cursor + 24).unwrap_or(0) as u64;
        let name_len = read_u16_le(zip_bytes, cursor + 28).unwrap_or(0) as usize;
        let extra_len = read_u16_le(zip_bytes, cursor + 30).unwrap_or(0) as usize;
        let comment_len = read_u16_le(zip_bytes, cursor + 32).unwrap_or(0) as usize;
        let local_header_offset = read_u32_le(zip_bytes, cursor + 42).unwrap_or(0) as usize;

        let name_start = cursor + 46;
        let name_end = name_start + name_len;
        if name_end + extra_len + comment_len > cd_end {
            return Err(anyhow!("Nama file di dalam arsip ZIP melebihi batas."));
        }
        let raw_name = std::str::from_utf8(&zip_bytes[name_start..name_end])
            .map_err(|_| anyhow!("Nama entry ZIP bukan UTF-8 valid."))?;
        cursor = name_end + extra_len + comment_len;

        let rel_path = sanitize_zip_entry_path(raw_name)?;
        if rel_path.as_os_str().is_empty() {
            continue;
        }
        let out_path = dest_dir.join(&rel_path);

        if raw_name.ends_with('/') || raw_name.ends_with('\\') {
            fs::create_dir_all(&out_path)?;
            continue;
        }

        if local_header_offset + 30 > zip_bytes.len()
            || read_u32_le(zip_bytes, local_header_offset) != Some(LFH_SIG)
        {
            return Err(anyhow!("Local File Header ZIP rusak untuk {raw_name}."));
        }
        let lfh_name_len = read_u16_le(zip_bytes, local_header_offset + 26).unwrap_or(0) as usize;
        let lfh_extra_len = read_u16_le(zip_bytes, local_header_offset + 28).unwrap_or(0) as usize;
        let data_start = local_header_offset
            .checked_add(30 + lfh_name_len + lfh_extra_len)
            .ok_or_else(|| anyhow!("Offset data ZIP overflow."))?;
        let data_end = data_start
            .checked_add(compressed_size)
            .ok_or_else(|| anyhow!("Ukuran data terkompresi ZIP overflow."))?;
        if data_end > zip_bytes.len() {
            return Err(anyhow!("Data terkompresi ZIP terpotong untuk {raw_name}."));
        }

        total_written = total_written
            .checked_add(uncompressed_size)
            .ok_or_else(|| anyhow!("Ukuran total hasil ekstrak terlalu besar."))?;
        if total_written > MAX_EXTRACTED_TOTAL_BYTES {
            return Err(anyhow!("Ukuran total ekstrak arsip melebihi batas keamanan 100 MB."));
        }

        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let slice = &zip_bytes[data_start..data_end];
        let mut out_file = fs::File::create(&out_path)
            .with_context(|| format!("Gagal membuat file ekstrak: {}", out_path.display()))?;

        match method {
            0 => {
                io::copy(&mut io::Cursor::new(slice), &mut out_file)?;
            }
            8 => {
                let mut decoder = DeflateDecoder::new(slice);
                let mut limited = (&mut decoder).take(MAX_EXTRACTED_TOTAL_BYTES + 1);
                let copied = io::copy(&mut limited, &mut out_file)?;
                if copied > MAX_EXTRACTED_TOTAL_BYTES {
                    return Err(anyhow!("Entry ZIP melampaui batas ukuran aman."));
                }
            }
            other => {
                return Err(anyhow!(
                    "Metode kompresi ZIP tidak didukung ({other}) pada {raw_name}."
                ));
            }
        }
    }

    Ok(())
}

fn sanitize_zip_entry_path(raw: &str) -> Result<PathBuf> {
    if raw.contains('\0') {
        return Err(anyhow!("Path arsip ZIP mengandung karakter null."));
    }
    let normalized = raw.replace('\\', "/");
    let mut clean = PathBuf::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(anyhow!("Path tidak aman di dalam arsip ZIP ditolak: {raw}"));
            }
        }
    }
    Ok(clean)
}

fn read_u16_le(buf: &[u8], offset: usize) -> Option<u16> {
    let b: [u8; 2] = buf.get(offset..offset + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(b))
}

fn read_u32_le(buf: &[u8], offset: usize) -> Option<u32> {
    let b: [u8; 4] = buf.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(b))
}

/// Opens a directory in the operating system's native file explorer.
pub fn open_folder_in_file_manager(path: &Path) -> Result<()> {
    if !path.exists() {
        return Err(anyhow!("Folder tidak ditemukan: {}", path.display()));
    }
    #[cfg(target_os = "windows")]
    {
        Command::new("explorer.exe")
            .arg(path)
            .spawn()
            .map_err(|e| anyhow!("Gagal membuka File Explorer: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(path)
            .spawn()
            .map_err(|e| anyhow!("Gagal membuka Finder: {e}"))?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(path)
            .spawn()
            .map_err(|e| anyhow!("Gagal membuka file manager: {e}"))?;
        Ok(())
    }
}

/// Installs the compiled custom `VoxClix Virtual Audio Cable` driver (`voxclix_vac.inf` + `.sys`)
/// using native Win32 `ShellExecuteExW` (`runas`) on `pnputil.exe` on a background thread.
pub fn spawn_install_custom_driver(pkg: CustomDriverPackage) -> Receiver<DriverTaskEvent> {
    let (tx, rx) = unbounded();
    thread::spawn(move || {
        if !pkg.has_compiled_sys || !pkg.sys_path.is_file() {
            let _ = tx.send(DriverTaskEvent::Finished {
                ok: false,
                message: "Binary voxclix_vac.sys belum dikompilasi. Jalankan driver\\build_driver.ps1 dengan Visual Studio + WDK terlebih dahulu, atau gunakan tombol Pasang Driver WHQL (1-Klik).".to_string(),
                needs_reboot: false,
            });
            return;
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = tx.send(DriverTaskEvent::Finished {
                ok: false,
                message: "Instalasi driver WDM .inf hanya berlaku di Windows.".to_string(),
                needs_reboot: false,
            });
            return;
        }

        #[cfg(target_os = "windows")]
        {
            let _ = tx.send(DriverTaskEvent::Progress(
                "Meminta izin Administrator (UAC) untuk memasang VoxClix Virtual Audio Cable..."
                    .to_string(),
            ));

            let args = format!("/add-driver \"{}\" /install", pkg.inf_path.display());
            match run_elevated_windows(Path::new("pnputil.exe"), &args, None) {
                Ok(0) => {
                    let _ = tx.send(DriverTaskEvent::Finished {
                        ok: true,
                        message: "Paket driver VoxClix Virtual Audio Cable berhasil ditambahkan ke Windows Driver Store. Muat ulang perangkat atau restart PC bila endpoint belum muncul.".to_string(),
                        needs_reboot: true,
                    });
                }
                Ok(code) => {
                    let message = format_elevation_error(
                        "",
                        Some(code as i32),
                        "Gagal memasang driver VoxClix (pastikan driver bertanda tangan WHQL atau PC berada di Test Signing Mode)",
                    );
                    let _ = tx.send(DriverTaskEvent::Finished {
                        ok: false,
                        message,
                        needs_reboot: false,
                    });
                }
                Err(err) => {
                    let message = format_elevation_error(
                        &err.to_string(),
                        None,
                        "Gagal menjalankan pnputil",
                    );
                    let _ = tx.send(DriverTaskEvent::Finished {
                        ok: false,
                        message,
                        needs_reboot: false,
                    });
                }
            }
        }
    });
    rx
}

/// Removes an installed `VoxClix Virtual Audio Cable` (`oemXX.inf`) from Windows Driver Store.
pub fn spawn_uninstall_custom_driver(oem_inf: String) -> Receiver<DriverTaskEvent> {
    let (tx, rx) = unbounded();
    thread::spawn(move || {
        if !is_valid_oem_inf_name(&oem_inf) {
            let _ = tx.send(DriverTaskEvent::Finished {
                ok: false,
                message: format!("Nama paket driver tidak valid: {oem_inf}"),
                needs_reboot: false,
            });
            return;
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = tx.send(DriverTaskEvent::Finished {
                ok: false,
                message: "Penghapusan driver .inf hanya berlaku di Windows.".to_string(),
                needs_reboot: false,
            });
            return;
        }

        #[cfg(target_os = "windows")]
        {
            let _ = tx.send(DriverTaskEvent::Progress(format!(
                "Meminta izin Administrator (UAC) untuk mencopot {oem_inf}..."
            )));

            let args = format!("/delete-driver {oem_inf} /uninstall /force");
            match run_elevated_windows(Path::new("pnputil.exe"), &args, None) {
                Ok(0) => {
                    let _ = tx.send(DriverTaskEvent::Finished {
                        ok: true,
                        message: format!("Driver VoxClix ({oem_inf}) berhasil dicopot."),
                        needs_reboot: false,
                    });
                }
                Ok(code) => {
                    let message = format_elevation_error(
                        "",
                        Some(code as i32),
                        "Pencopotan driver dibatalkan atau gagal",
                    );
                    let _ = tx.send(DriverTaskEvent::Finished {
                        ok: false,
                        message,
                        needs_reboot: false,
                    });
                }
                Err(err) => {
                    let message = format_elevation_error(
                        &err.to_string(),
                        None,
                        "Pencopotan driver dibatalkan atau gagal",
                    );
                    let _ = tx.send(DriverTaskEvent::Finished {
                        ok: false,
                        message,
                        needs_reboot: false,
                    });
                }
            }
        }
    });
    rx
}

/// 1-click official WHQL Virtual Audio Cable setup directly inside VoxClix (Windows).
/// Uses native WinHTTP HTTPS download, pure-Rust ZIP extraction, native WinVerifyTrust
/// Authenticode verification, and native Win32 ShellExecuteExW (`runas`) without any PowerShell.
pub fn spawn_install_whql_cable_one_click() -> Receiver<DriverTaskEvent> {
    let (tx, rx) = unbounded();
    thread::spawn(move || {
        #[cfg(not(target_os = "windows"))]
        {
            let _ = tx.send(DriverTaskEvent::Finished {
                ok: false,
                message: "Instalasi otomatis WHQL hanya berlaku di Windows. Di macOS gunakan BlackHole 2ch; di Linux gunakan virtual sink PipeWire/PulseAudio.".to_string(),
                needs_reboot: false,
            });
            return;
        }

        #[cfg(target_os = "windows")]
        {
            let _ = tx.send(DriverTaskEvent::Progress(
                "Memeriksa versi resmi terbaru driver virtual WHQL...".to_string(),
            ));

            let zip_url = fetch_latest_official_vbcable_url()
                .unwrap_or_else(|| OFFICIAL_VBCABLE_FALLBACK_ZIP.to_string());

            if !zip_url.starts_with(OFFICIAL_VBCABLE_DOWNLOAD_PREFIX) {
                let _ = tx.send(DriverTaskEvent::Finished {
                    ok: false,
                    message: "URL unduhan ditolak karena bukan server resmi VB-Audio.".to_string(),
                    needs_reboot: false,
                });
                return;
            }

            let staging_dir = std::env::temp_dir().join("VoxClixDriverSetup");
            let extract_dir = staging_dir.join("extracted");

            let _ = tx.send(DriverTaskEvent::Progress(
                "Mengunduh paket driver virtual resmi bertanda tangan WHQL...".to_string(),
            ));

            let zip_bytes = match winhttp_https_get(&zip_url, MAX_ZIP_BYTES) {
                Ok(bytes) => bytes,
                Err(err) => {
                    let _ = tx.send(DriverTaskEvent::Finished {
                        ok: false,
                        message: format!(
                            "Gagal mengunduh driver WHQL (periksa koneksi internet Anda): {err}"
                        ),
                        needs_reboot: false,
                    });
                    return;
                }
            };

            let _ = tx.send(DriverTaskEvent::Progress(
                "Mengekstrak dan memverifikasi tanda tangan digital installer...".to_string(),
            ));

            if extract_dir.exists() {
                let _ = fs::remove_dir_all(&extract_dir);
            }
            if let Err(err) = extract_zip_safely(&zip_bytes, &extract_dir) {
                let _ = tx.send(DriverTaskEvent::Finished {
                    ok: false,
                    message: format!("Gagal mengekstrak arsip driver WHQL: {err}"),
                    needs_reboot: false,
                });
                return;
            }

            let setup_exe = {
                let x64 = extract_dir.join("VBCABLE_Setup_x64.exe");
                if x64.is_file() {
                    x64
                } else {
                    extract_dir.join("VBCABLE_Setup.exe")
                }
            };

            if !setup_exe.is_file() {
                let _ = tx.send(DriverTaskEvent::Finished {
                    ok: false,
                    message: "Installer VBCABLE_Setup_x64.exe tidak ditemukan di dalam arsip."
                        .to_string(),
                    needs_reboot: false,
                });
                return;
            }

            if let Err(err) = verify_authenticode_signature(&setup_exe) {
                let _ = tx.send(DriverTaskEvent::Finished {
                    ok: false,
                    message: format!("Verifikasi tanda tangan digital installer gagal: {err}"),
                    needs_reboot: false,
                });
                return;
            }

            let _ = tx.send(DriverTaskEvent::Progress(
                "Tanda tangan digital valid. Klik 'Install Driver' pada jendela installer (UAC)..."
                    .to_string(),
            ));

            match run_elevated_windows(&setup_exe, "", setup_exe.parent()) {
                Ok(0) => {
                    let _ = tx.send(DriverTaskEvent::Finished {
                        ok: true,
                        message: "Installer driver virtual WHQL selesai dijalankan. Daftar perangkat audio diperbarui otomatis (restart PC jika CABLE Input/Output belum muncul).".to_string(),
                        needs_reboot: true,
                    });
                }
                Ok(code) => {
                    let message = format_elevation_error(
                        "",
                        Some(code as i32),
                        "Gagal menjalankan installer driver virtual",
                    );
                    let _ = tx.send(DriverTaskEvent::Finished {
                        ok: false,
                        message,
                        needs_reboot: false,
                    });
                }
                Err(err) => {
                    let message = format_elevation_error(
                        &err.to_string(),
                        None,
                        "Gagal membuka installer driver virtual",
                    );
                    let _ = tx.send(DriverTaskEvent::Finished {
                        ok: false,
                        message,
                        needs_reboot: false,
                    });
                }
            }
        }
    });
    rx
}

#[cfg(target_os = "windows")]
fn fetch_latest_official_vbcable_url() -> Option<String> {
    let bytes = winhttp_https_get(OFFICIAL_VBCABLE_PAGE_URL, MAX_HTML_BYTES).ok()?;
    let html = String::from_utf8_lossy(&bytes);
    extract_official_vbcable_zip_url(&html)
}

#[cfg(target_os = "windows")]
fn to_wide_null(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(target_os = "windows")]
struct WinHttpHandle(*mut core::ffi::c_void);

#[cfg(target_os = "windows")]
impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = windows::Win32::Networking::WinHttp::WinHttpCloseHandle(self.0);
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn winhttp_https_get(url: &str, max_bytes: usize) -> Result<Vec<u8>> {
    use core::ffi::c_void;
    use windows::core::{w, PCWSTR};
    use windows::Win32::Networking::WinHttp::{
        WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
        WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
        INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    };

    let (host, path) = parse_https_url(url)?;
    let host_w = to_wide_null(&host);
    let path_w = to_wide_null(&path);

    unsafe {
        let session = WinHttpOpen(
            w!("VoxClix/0.1"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err(anyhow!("WinHttpOpen gagal: {}", windows::core::Error::from_win32()));
        }
        let _session_guard = WinHttpHandle(session);

        let connect = WinHttpConnect(
            session,
            PCWSTR(host_w.as_ptr()),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        );
        if connect.is_null() {
            return Err(anyhow!("WinHttpConnect gagal: {}", windows::core::Error::from_win32()));
        }
        let _connect_guard = WinHttpHandle(connect);

        let request = WinHttpOpenRequest(
            connect,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            core::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if request.is_null() {
            return Err(anyhow!(
                "WinHttpOpenRequest gagal: {}",
                windows::core::Error::from_win32()
            ));
        }
        let _request_guard = WinHttpHandle(request);

        WinHttpSendRequest(request, None, None, 0, 0, 0)
            .map_err(|e| anyhow!("WinHttpSendRequest gagal: {e}"))?;
        WinHttpReceiveResponse(request, core::ptr::null_mut())
            .map_err(|e| anyhow!("WinHttpReceiveResponse gagal: {e}"))?;

        let mut status_code: u32 = 0;
        let mut status_len: u32 = core::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status_code as *mut u32).cast::<c_void>()),
            &mut status_len,
            core::ptr::null_mut(),
        )
        .map_err(|e| anyhow!("WinHttpQueryHeaders gagal: {e}"))?;

        if !(200..=299).contains(&status_code) {
            return Err(anyhow!("Server mengembalikan status HTTP {status_code}."));
        }

        let mut body = Vec::new();
        loop {
            let mut avail: u32 = 0;
            WinHttpQueryDataAvailable(request, &mut avail)
                .map_err(|e| anyhow!("WinHttpQueryDataAvailable gagal: {e}"))?;
            if avail == 0 {
                break;
            }
            let chunk_len = (avail as usize).min(64 * 1024);
            if body.len().saturating_add(chunk_len) > max_bytes {
                return Err(anyhow!("Ukuran respons melebihi batas keamanan."));
            }
            let start = body.len();
            body.resize(start + chunk_len, 0);
            let mut read_bytes: u32 = 0;
            WinHttpReadData(
                request,
                body[start..].as_mut_ptr().cast::<c_void>(),
                chunk_len as u32,
                &mut read_bytes,
            )
            .map_err(|e| anyhow!("WinHttpReadData gagal: {e}"))?;
            body.truncate(start + read_bytes as usize);
            if read_bytes == 0 {
                break;
            }
        }
        Ok(body)
    }
}

#[cfg(target_os = "windows")]
fn verify_authenticode_signature(file_path: &Path) -> Result<()> {
    use core::ffi::c_void;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HANDLE, HWND};
    use windows::Win32::Security::WinTrust::{
        WinVerifyTrust, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0,
        WINTRUST_FILE_INFO, WTD_CHOICE_FILE, WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE,
        WTD_STATEACTION_VERIFY, WTD_UI_NONE,
    };

    let path_wide = to_wide_null(&file_path.to_string_lossy());
    let mut file_info = WINTRUST_FILE_INFO {
        cbStruct: core::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(path_wide.as_ptr()),
        hFile: HANDLE::default(),
        pgKnownSubject: core::ptr::null_mut(),
    };

    let mut data = WINTRUST_DATA {
        cbStruct: core::mem::size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 {
            pFile: &mut file_info,
        },
        dwStateAction: WTD_STATEACTION_VERIFY,
        ..Default::default()
    };

    let mut action_guid = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let status = unsafe {
        WinVerifyTrust(
            HWND::default(),
            &mut action_guid,
            (&mut data as *mut WINTRUST_DATA).cast::<c_void>(),
        )
    };

    // Always close WinTrust state handle cleanly.
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    unsafe {
        let _ = WinVerifyTrust(
            HWND::default(),
            &mut action_guid,
            (&mut data as *mut WINTRUST_DATA).cast::<c_void>(),
        );
    }

    if status == 0 {
        Ok(())
    } else {
        Err(anyhow!(
            "Tanda tangan Authenticode tidak valid (kode 0x{:08X}).",
            status as u32
        ))
    }
}

#[cfg(target_os = "windows")]
fn run_elevated_windows(exe: &Path, args: &str, working_dir: Option<&Path>) -> Result<u32> {
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let exe_w = to_wide_null(&exe.to_string_lossy());
    let args_w = to_wide_null(args);
    let dir_w = working_dir.map(|d| to_wide_null(&d.to_string_lossy()));

    let mut info = SHELLEXECUTEINFOW {
        cbSize: core::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe_w.as_ptr()),
        lpParameters: if args.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(args_w.as_ptr())
        },
        lpDirectory: match &dir_w {
            Some(w) => PCWSTR(w.as_ptr()),
            None => PCWSTR::null(),
        },
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };

    unsafe {
        ShellExecuteExW(&mut info)
            .map_err(|e| anyhow!("ShellExecuteExW gagal ({:#x}): {e}", e.code().0 as u32))?;

        let mut exit_code: u32 = 0;
        if !info.hProcess.is_invalid() {
            let _ = WaitForSingleObject(info.hProcess, INFINITE);
            let _ = GetExitCodeProcess(info.hProcess, &mut exit_code);
            let _ = CloseHandle(info.hProcess);
        }
        Ok(exit_code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::DeflateEncoder;
    use flate2::Compression;
    use std::io::Write;

    #[test]
    fn classifies_voxclix_native_above_vb_cable() {
        let outputs = vec![
            "Speakers (Realtek)".to_string(),
            "CABLE Input (VB-Audio Virtual Cable)".to_string(),
            "VoxClix Cable Input (VoxClix Virtual Audio Cable)".to_string(),
        ];
        assert_eq!(
            classify_virtual_cable(&outputs, &[]),
            VirtualCableKind::VoxClixNative
        );

        let vb_only = vec!["CABLE Input (VB-Audio Virtual Cable)".to_string()];
        assert_eq!(
            classify_virtual_cable(&vb_only, &[]),
            VirtualCableKind::VbAudioCable
        );

        let none = vec!["Speakers (Realtek)".to_string()];
        assert_eq!(classify_virtual_cable(&none, &[]), VirtualCableKind::None);
    }

    #[test]
    fn extracts_newest_official_vbcable_url_and_rejects_untrusted_hosts() {
        let html = r#"
            <a href="https://evil.example.com/VBCABLE_Driver_Pack99.zip">fake</a>
            <a href="https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack43.zip">old</a>
            <a href="https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip">new</a>
        "#;
        assert_eq!(
            extract_official_vbcable_zip_url(html).as_deref(),
            Some("https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip")
        );

        let untrusted_only = r#"<a href="https://other.site/VBCABLE_Driver_Pack50.zip">x</a>"#;
        assert_eq!(extract_official_vbcable_zip_url(untrusted_only), None);
    }

    #[test]
    fn parses_https_url_and_rejects_non_https() {
        let (host, path) = parse_https_url("https://download.vb-audio.com/Download_CABLE/a.zip")
            .expect("valid https");
        assert_eq!(host, "download.vb-audio.com");
        assert_eq!(path, "/Download_CABLE/a.zip");
        assert!(parse_https_url("http://vb-audio.com/Cable/").is_err());
    }

    #[test]
    fn parses_pnputil_output_for_voxclix_oem_inf() {
        let sample = r#"
Microsoft PnP Utility

Published Name:     oem11.inf
Original Name:      realtek.inf
Provider Name:      Realtek

Published Name:     oem42.inf
Original Name:      voxclix_vac.inf
Provider Name:      VoxClix
Class Name:         MEDIA
"#;
        assert_eq!(
            parse_pnputil_voxclix_oem_inf(sample).as_deref(),
            Some("oem42.inf")
        );
        assert!(is_valid_oem_inf_name("oem42.inf"));
        assert!(!is_valid_oem_inf_name("oem42.inf && calc"));
        assert!(!is_valid_oem_inf_name("voxclix_vac.inf"));
    }

    #[test]
    fn discovers_complete_and_source_only_custom_driver_packages() {
        let temp = std::env::temp_dir().join("voxclix_drv_pkg_test");
        let _ = fs::remove_dir_all(&temp);
        let src_dir = temp.join("driver");
        let dist_dir = src_dir.join("dist").join("x64");
        fs::create_dir_all(&dist_dir).unwrap();

        fs::write(src_dir.join("voxclix_vac.inf"), "; inf").unwrap();
        let pkg_src = find_custom_driver_package(&[temp.clone()]).expect("source inf found");
        assert!(!pkg_src.has_compiled_sys);

        fs::write(dist_dir.join("voxclix_vac.inf"), "; inf").unwrap();
        fs::write(dist_dir.join("voxclix_vac.sys"), b"MZ").unwrap();
        let pkg_full = find_custom_driver_package(&[temp.clone()]).expect("compiled pkg found");
        assert!(pkg_full.has_compiled_sys);
        assert_eq!(pkg_full.sys_path, dist_dir.join("voxclix_vac.sys"));

        let _ = fs::remove_dir_all(&temp);
    }

    #[test]
    fn formats_uac_cancel_without_powershell_stacktrace() {
        let err = "ShellExecuteExW gagal (0x800704c7): The operation was canceled by the user.";
        let formatted = format_elevation_error(err, None, "Gagal");
        assert!(formatted.contains("dibatalkan"));
        assert!(!formatted.contains("At line:"));
    }

    fn build_minimal_zip(entries: &[(&str, u16, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();

        for (name, method, raw) in entries {
            let payload: Vec<u8> = match *method {
                0 => raw.to_vec(),
                8 => {
                    let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
                    enc.write_all(raw).unwrap();
                    enc.finish().unwrap()
                }
                _ => panic!("unsupported test method"),
            };

            let lfh_offset = out.len() as u32;
            let name_bytes = name.as_bytes();
            // Local file header
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes()); // version
            out.extend_from_slice(&0u16.to_le_bytes()); // flags
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // time
            out.extend_from_slice(&0u16.to_le_bytes()); // date
            out.extend_from_slice(&0u32.to_le_bytes()); // crc
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // extra
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(&payload);

            // Central directory header
            cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&method.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes()); // extra
            cd.extend_from_slice(&0u16.to_le_bytes()); // comment
            cd.extend_from_slice(&0u16.to_le_bytes()); // disk
            cd.extend_from_slice(&0u16.to_le_bytes()); // internal attr
            cd.extend_from_slice(&0u32.to_le_bytes()); // external attr
            cd.extend_from_slice(&lfh_offset.to_le_bytes());
            cd.extend_from_slice(name_bytes);
        }

        let cd_offset = out.len() as u32;
        let cd_size = cd.len() as u32;
        out.extend_from_slice(&cd);

        // End of central directory
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn extracts_stored_and_deflated_zip_entries_and_blocks_zip_slip() {
        let temp = tempfile::tempdir().unwrap();
        let good_zip = build_minimal_zip(&[
            ("readme.txt", 0, b"hello stored"),
            ("sub/driver.txt", 8, b"hello deflated voxclix payload"),
        ]);
        extract_zip_safely(&good_zip, temp.path()).unwrap();
        assert_eq!(
            fs::read_to_string(temp.path().join("readme.txt")).unwrap(),
            "hello stored"
        );
        assert_eq!(
            fs::read_to_string(temp.path().join("sub").join("driver.txt")).unwrap(),
            "hello deflated voxclix payload"
        );

        let evil_zip = build_minimal_zip(&[("../escape.exe", 0, b"bad")]);
        assert!(extract_zip_safely(&evil_zip, temp.path()).is_err());
    }
}
