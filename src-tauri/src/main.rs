#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]


mod window_geom;
mod hybrid_power;
mod ai;
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::WindowEvent;
use tauri::Manager;
use tauri::Emitter;
use std::process::Command;
use std::os::windows::process::CommandExt;
use serde::Serialize;
use serde_json::{Value, json};
use tauri::command;
use std::fs;
use std::path::Path;
use walkdir::WalkDir;
use regex::Regex;
use std::sync::OnceLock;

fn package_name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_.\-]+$").unwrap())
}

fn power_scheme_list_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})(?:\s+\(([^)]+)\))?").unwrap())
}

fn guid_extract_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})").unwrap())
}

fn guid_exact_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$").unwrap())
}

fn bitlocker_key_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b(\d{6}-\d{6}-\d{6}-\d{6}-\d{6}-\d{6}-\d{6}-\d{6})\b").unwrap())
}

fn bitlocker_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\{[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\}").unwrap())
}

const CREATE_NO_WINDOW: u32 = 0x08000000;
const CREATE_NEW_CONSOLE: u32 = 0x00000010;

// Bundled at compile time so the feature works from any install location without shipping
// a separate .pow file alongside the exe. Fixed GUID lets every launch check "does a scheme
// with exactly this GUID already exist" instead of matching by (locale-dependent) name.
const WINZEN_PERFORMANCE_POW: &[u8] = include_bytes!("../resources/WinZen Performance.pow");
pub(crate) const WINZEN_PERFORMANCE_GUID: &str = "e4c1c6a2-4b3e-4f2d-9a6b-3d8f1c2e5a7b";
const WINZEN_PERF_ALT_POW: &[u8] = include_bytes!("../resources/WinZen Performance Alt.pow");
pub(crate) const WINZEN_PERF_ALT_GUID: &str = "e4c1c6a2-4b3e-4f2d-9a6b-3d8f1c2e5a7c";
const WINZEN_ULTIMATE_TEMPLATE_GUID: &str = "e9a42b02-d5df-448d-aa00-03f14749eb61";
const WINZEN_ULTIMATE_GUID: &str = "e9a42b02-d5df-448d-aa00-03f14749eb62";
const WINZEN_PERF_DESCRIPTION: &str = "WinZen Performance: Ultra-low DPC latency, Core Parking disabled, 100% CPU responsiveness, PCIe ASPM off, and zero disk/USB throttling.";
const WINZEN_PERF_ALT_DESCRIPTION: &str = "WinZen Performance Alt (1:1 ReviOS Revision - Ultra Performance): AC 100% unparked cores, 10%/8% CPU thresholds, balanced battery (DC) defaults.";
const WINZEN_PERF_MARKER_VER: &str = "v2";

/// Silently makes sure the bundled "WinZen Performance" power plan is present, importing it
/// on first run and doing nothing on every run after that. Uses `powercfg` directly (no
/// `cmd.exe` shell involved), so none of the cmd.exe quoting pitfalls elsewhere in this file
/// apply here. Every failure path just returns without touching the UI — this runs on every
/// startup in the background and must never surface an error or block the window.
fn winzen_perf_marker_path() -> Option<String> {
    let marker_dir = std::env::var("LOCALAPPDATA").ok()?;
    if marker_dir.is_empty() {
        return None;
    }
    let new_p = format!(r"{}\winzen\perf_scheme_imported", marker_dir);
    if Path::new(&new_p).exists() {
        return Some(new_p);
    }
    let old_p = format!(r"{}\WinZen\perf_scheme_imported", marker_dir);
    if Path::new(&old_p).exists() {
        return Some(old_p);
    }
    Some(new_p)
}

fn mark_winzen_perf_imported() {
    if let Some(marker_path) = winzen_perf_marker_path() {
        if let Some(dir) = Path::new(&marker_path).parent() {
            let _ = fs::create_dir_all(dir);
        }
        let _ = fs::write(&marker_path, WINZEN_PERF_MARKER_VER);
    }
}

fn get_active_power_scheme_guid() -> Option<String> {
    let output = Command::new("powercfg")
        .arg("/getactivescheme")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = decode_oem_bytes(&output.stdout);
    guid_extract_re().find(&text).map(|m| m.as_str().to_string())
}

fn first_other_power_scheme_guid(exclude_guid: &str) -> Option<String> {
    let balanced = "381b4222-f694-41f0-9685-ff5bb260df2e";
    let list = Command::new("powercfg")
        .arg("/list")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !list.status.success() {
        return None;
    }
    let stdout = decode_oem_bytes(&list.stdout);
    let re = power_scheme_list_re();
    let mut fallback: Option<String> = None;
    for line in stdout.lines() {
        if let Some(caps) = re.captures(line) {
            let guid = caps[1].to_string();
            if guid.eq_ignore_ascii_case(exclude_guid) {
                continue;
            }
            if guid.eq_ignore_ascii_case(balanced) {
                return Some(guid);
            }
            if fallback.is_none() {
                fallback = Some(guid);
            }
        }
    }
    fallback
}

/// GUIDs in `powercfg /list` output are plain ASCII, so this substring check is not subject
/// to the OEM-codepage mojibake that affects the (localized) plan names. Returns `None` if
/// `powercfg` itself couldn't be queried, so callers can tell "definitely absent" apart from
/// "couldn't check".
fn power_scheme_present(target_guid: &str) -> Option<bool> {
    let list = Command::new("powercfg")
        .arg("/list")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !list.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&list.stdout)
            .to_lowercase()
            .contains(&target_guid.to_lowercase()),
    )
}

/// Verifies whether the given power scheme GUID is actually valid in Windows (not just an
/// empty/corrupted registry key produced by a failed import).
fn power_scheme_valid(target_guid: &str) -> bool {
    let output = Command::new("powercfg")
        .args(["-query", target_guid])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    match output {
        Ok(o) => o.status.success(),
        Err(_) => false,
    }
}

// Serializes `import_bundled_perf_scheme`'s two callers (the startup background thread in
// `ensure_winzen_power_scheme` and the manual `add_winzen_power_scheme` button) against each
// other. Without this, clicking the button in the first second or two after launch could run
// concurrently with the startup check: both build the SAME fixed temp path (only the PID
// differs between processes, not between threads of the same one), so the second to call
// `create_new` gets a spurious "already exists" failure, and whichever finishes first could
// `remove_file` the path while the other's `powercfg -import` is still reading it.
static PERF_SCHEME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

use std::sync::atomic::{AtomicBool, Ordering};
static MINIMIZE_TO_TRAY: AtomicBool = AtomicBool::new(true);

fn is_tray_mode_enabled() -> bool {
    use winreg::enums::*;
    winreg::RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\WinZen")
        .and_then(|k| k.get_value::<u32, _>("MinimizeToTray"))
        .map(|v| v != 0)
        .unwrap_or(true)
}

#[command]
fn set_minimize_to_tray(enabled: bool) {
    MINIMIZE_TO_TRAY.store(enabled, Ordering::SeqCst);
    let _ = reg_set_value(r"HKCU\Software\WinZen", "MinimizeToTray", "REG_DWORD", if enabled { "1" } else { "0" });
}

#[command]
fn save_ui_zoom(percent: u32) {
    let clamped = percent.clamp(70, 160);
    let _ = reg_set_value(r"HKCU\Software\WinZen", "UiZoom", "REG_DWORD", &clamped.to_string());
}

#[command]
fn get_ui_zoom() -> u32 {
    use winreg::enums::*;
    winreg::RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\WinZen")
        .and_then(|k| k.get_value::<u32, _>("UiZoom"))
        .unwrap_or(100)
        .clamp(70, 160)
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AutoRestoreSettings {
    pub interval: i32,
    pub last_point_time: u64,
    pub first_run_done: bool,
}

#[command]
fn get_auto_restore_settings() -> AutoRestoreSettings {
    use winreg::enums::*;
    let default_settings = AutoRestoreSettings {
        interval: -1,
        last_point_time: 0,
        first_run_done: false,
    };
    if let Ok(key) = winreg::RegKey::predef(HKEY_CURRENT_USER).open_subkey(r"Software\WinZen") {
        let interval = match key.get_value::<u32, _>("AutoRestoreInterval") {
            Ok(val) => val as i32,
            Err(_) => -1,
        };
        let last_time_str: String = key.get_value("LastRestorePointTime")
            .unwrap_or_else(|_| "0".to_string());
        let last_point_time = last_time_str.parse::<u64>().unwrap_or(0);
        let first_run_done = key.get_value::<u32, _>("FirstRunDone").map(|v| v != 0).unwrap_or(false);
        AutoRestoreSettings {
            interval,
            last_point_time,
            first_run_done,
        }
    } else {
        default_settings
    }
}

#[command]
fn set_auto_restore_settings(interval: i32, last_point_time: Option<u64>, first_run_done: Option<bool>) {
    use winreg::enums::*;
    if let Ok((key, _)) = winreg::RegKey::predef(HKEY_CURRENT_USER).create_subkey(r"Software\WinZen") {
        let _ = key.set_value("AutoRestoreInterval", &(interval as u32));
        if let Some(time) = last_point_time {
            let _ = key.set_value("LastRestorePointTime", &time.to_string());
        }
        if let Some(fr) = first_run_done {
            let v: u32 = if fr { 1 } else { 0 };
            let _ = key.set_value("FirstRunDone", &v);
        }
    }
}

#[command]
fn update_last_restore_point_time(last_point_time: u64) {
    use winreg::enums::*;
    if let Ok((key, _)) = winreg::RegKey::predef(HKEY_CURRENT_USER).create_subkey(r"Software\WinZen") {
        let _ = key.set_value("LastRestorePointTime", &last_point_time.to_string());
    }
}

/// Writes the bundled .pow resource to a throwaway admin-only-writable temp file and imports
/// it under the specified GUID, then removes the temp file.
fn import_bundled_scheme_for_guid(
    pow_bytes: &[u8],
    target_guid: &str,
    scheme_name: &str,
    scheme_desc: &str,
    force_reimport: bool,
) -> Result<(), String> {
    let _guard = match PERF_SCHEME_LOCK.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };

    // Re-check presence and validity UNDER the lock:
    if !force_reimport && power_scheme_valid(target_guid) {
        return Ok(());
    }

    let was_active = get_active_power_scheme_guid()
        .is_some_and(|g| g.eq_ignore_ascii_case(target_guid));

    // Delete any existing/stale scheme before importing the new .pow; if it is currently
    // active, temporarily switch to another scheme so Windows allows `powercfg -delete`.
    if power_scheme_present(target_guid).unwrap_or(false) {
        if was_active {
            if let Some(other_guid) = first_other_power_scheme_guid(target_guid) {
                let _ = Command::new("powercfg")
                    .args(["/setactive", &other_guid])
                    .creation_flags(CREATE_NO_WINDOW)
                    .status();
            }
        }
        let _ = Command::new("powercfg")
            .args(["-delete", target_guid])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }

    let windir = system_root();
    let temp_dir = format!(r"{}\Temp", windir);
    if let Ok(entries) = std::fs::read_dir(&temp_dir) {
        for entry in entries.flatten() {
            if let Ok(file_name) = entry.file_name().into_string() {
                if file_name.starts_with("winzen_perf_") && file_name.ends_with(".pow") {
                    if let Ok(meta) = entry.metadata() {
                        let is_old = meta.modified()
                            .ok()
                            .and_then(|m| m.elapsed().ok())
                            .map(|d| d.as_secs() > 300)
                            .unwrap_or(false);
                        if is_old {
                            let _ = std::fs::remove_file(entry.path());
                        }
                    }
                }
            }
        }
    }

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pow_path = format!(r"{}\Temp\winzen_perf_{}_{}.pow", windir, std::process::id(), nanos);

    let mut f = match std::fs::OpenOptions::new().write(true).create_new(true).open(&pow_path) {
        Ok(f) => f,
        // create_new failing means the file was never ours — nothing to clean up.
        Err(e) => return Err(e.to_string()),
    };
    {
        use std::io::Write;
        if let Err(e) = f.write_all(pow_bytes) {
            drop(f);
            let _ = fs::remove_file(&pow_path);
            return Err(e.to_string());
        }
    }
    drop(f); // Explicitly close file handle so powercfg has exclusive read access!

    let status = Command::new("powercfg")
        .args(["-import", &pow_path, target_guid])
        .creation_flags(CREATE_NO_WINDOW)
        .status();

    let _ = fs::remove_file(&pow_path);

    if status.as_ref().map(|s| s.success()).unwrap_or(false) {
        let _ = Command::new("powercfg")
            .args(["-changename", target_guid, scheme_name, scheme_desc])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        if was_active {
            let _ = Command::new("powercfg")
                .args(["/setactive", target_guid])
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
        Ok(())
    } else {
        match status {
            Ok(_) => Err("powercfg -import failed".into()),
            Err(e) => Err(e.to_string()),
        }
    }
}

fn import_bundled_perf_scheme(force_reimport: bool) -> Result<(), String> {
    import_bundled_scheme_for_guid(
        WINZEN_PERFORMANCE_POW,
        WINZEN_PERFORMANCE_GUID,
        "WinZen Performance",
        WINZEN_PERF_DESCRIPTION,
        force_reimport,
    )
}

/// Silent, best-effort, run on every startup. Uses a versioned marker (`WINZEN_PERF_MARKER_VER`):
/// - If the user already upgraded (`marker == v2`), skips work (only self-healing corrupt keys).
/// - If migrating from an older WinZen build (`marker != v2`) and the scheme is still present,
///   re-imports the updated .pow + ASCII English description cleanly without overwriting active choice.
/// - If the user deliberately deleted the scheme previously, updates the marker and leaves it deleted.
fn ensure_winzen_power_scheme() {
    let marker_path = winzen_perf_marker_path();
    let marker_exists = marker_path.as_deref().is_some_and(|p| Path::new(p).exists());
    let marker_current = marker_path
        .as_deref()
        .and_then(|p| fs::read_to_string(p).ok())
        .is_some_and(|s| s.trim() == WINZEN_PERF_MARKER_VER);

    if marker_current {
        if power_scheme_present(WINZEN_PERFORMANCE_GUID).unwrap_or(false)
            && !power_scheme_valid(WINZEN_PERFORMANCE_GUID)
        {
            let _ = import_bundled_perf_scheme(true);
        }
        return;
    }

    match power_scheme_present(WINZEN_PERFORMANCE_GUID) {
        Some(true) => {
            if import_bundled_perf_scheme(true).is_ok() {
                mark_winzen_perf_imported();
            }
        }
        Some(false) if marker_exists => {
            // Respect user's prior deletion of the scheme on older version; mark migration done.
            mark_winzen_perf_imported();
        }
        Some(false) if import_bundled_perf_scheme(false).is_ok() => {
            mark_winzen_perf_imported();
        }
        Some(false) | None => {} // couldn't query powercfg or import failed — try again next launch
    }
}

fn add_or_activate_bundled_scheme(
    pow_bytes: &[u8],
    target_guid: &str,
    scheme_name: &str,
    scheme_desc: &str,
    update_marker: bool,
    lang: &str,
) -> Result<String, String> {
    let was_valid = power_scheme_valid(target_guid);
    if !was_valid {
        import_bundled_scheme_for_guid(pow_bytes, target_guid, scheme_name, scheme_desc, false)
            .map_err(|_| {
                tr(
                    lang,
                    "Не удалось добавить профиль питания.",
                    "Не вдалося додати профіль живлення.",
                    "Failed to add the power profile.",
                )
            })?;
        if update_marker {
            mark_winzen_perf_imported();
        }
    } else {
        let _ = Command::new("powercfg")
            .args(["-changename", target_guid, scheme_name, scheme_desc])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }

    let activated = Command::new("powercfg")
        .args(["/setactive", target_guid])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    let msg = match (activated, was_valid) {
        (true, true) => tr(
            lang,
            &format!("Профиль {scheme_name} активирован!"),
            &format!("Профіль {scheme_name} активовано!"),
            &format!("{scheme_name} profile activated!"),
        ),
        (true, false) => tr(
            lang,
            &format!("Профиль {scheme_name} добавлен и активирован!"),
            &format!("Профіль {scheme_name} додано та активовано!"),
            &format!("{scheme_name} profile added and activated!"),
        ),
        (false, true) => tr(
            lang,
            &format!("Профиль {scheme_name} уже добавлен."),
            &format!("Профіль {scheme_name} уже додано."),
            &format!("The {scheme_name} profile is already present."),
        ),
        (false, false) => tr(
            lang,
            &format!("Профиль {scheme_name} добавлен!"),
            &format!("Профіль {scheme_name} додано!"),
            &format!("{scheme_name} profile added!"),
        ),
    };
    Ok(msg)
}

/// Manual counterpart to `ensure_winzen_power_scheme`, exposed as a button in Settings next
/// to the power-plan controls — lets the user re-add the bundled "WinZen Performance" plan
/// on demand after deleting it, without needing the .pow file on disk (it's embedded in the
/// binary), and regardless of the one-time startup marker.
#[command]
async fn add_winzen_power_scheme(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        add_or_activate_bundled_scheme(
            WINZEN_PERFORMANCE_POW,
            WINZEN_PERFORMANCE_GUID,
            "WinZen Performance",
            WINZEN_PERF_DESCRIPTION,
            true,
            &lang,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Imports and activates "WinZen Performance Alt" — a 1:1 copy of the ReviOS ("Revision - Ultra Performance")
/// power plan so users can directly compare it side-by-side with WinZen Performance.
#[command]
async fn add_winzen_alt_power_scheme(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        add_or_activate_bundled_scheme(
            WINZEN_PERF_ALT_POW,
            WINZEN_PERF_ALT_GUID,
            "WinZen Performance Alt",
            WINZEN_PERF_ALT_DESCRIPTION,
            false,
            &lang,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Duplicates Windows' built-in hidden "Ultimate Performance" scheme template (`e9a42b02-...eb61`)
/// if not already present (reusing any existing copy instead of creating duplicates) and activates it.
#[command]
async fn add_ultimate_power_scheme(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = match PERF_SCHEME_LOCK.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };

        let mut existing_guid: Option<String> = None;
        if let Ok(list) = Command::new("powercfg")
            .arg("/list")
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            if list.status.success() {
                let stdout = decode_oem_bytes(&list.stdout);
                let re = power_scheme_list_re();
                for line in stdout.lines() {
                    if let Some(caps) = re.captures(line) {
                        let guid = caps[1].to_string();
                        let name_lower = caps.get(2).map(|m| m.as_str().trim().to_lowercase()).unwrap_or_default();
                        if guid.eq_ignore_ascii_case(WINZEN_ULTIMATE_GUID)
                            || name_lower == "ultimate performance"
                            || name_lower == "максимальная производительность"
                            || name_lower == "максимальна продуктивність"
                        {
                            existing_guid = Some(guid);
                            break;
                        }
                    }
                }
            }
        }

        let (target_guid, already_present) = if let Some(guid) = existing_guid {
            (guid, true)
        } else {
            let dup = Command::new("powercfg")
                .args(["-duplicatescheme", WINZEN_ULTIMATE_TEMPLATE_GUID, WINZEN_ULTIMATE_GUID])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            let dup_ok = dup.as_ref().is_ok_and(|o| o.status.success());
            if dup_ok {
                (WINZEN_ULTIMATE_GUID.to_string(), false)
            } else {
                // Fallback without destination GUID in case an older Windows build rejects it
                let fallback = Command::new("powercfg")
                    .args(["-duplicatescheme", WINZEN_ULTIMATE_TEMPLATE_GUID])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output()
                    .map_err(|_| tr(&lang, "Не удалось добавить схему Ultimate Performance.", "Не вдалося додати схему Ultimate Performance.", "Failed to add Ultimate Performance scheme."))?;
                if !fallback.status.success() {
                    return Err(tr(
                        &lang,
                        "Не удалось добавить схему Ultimate Performance (шаблон может отсутствовать в этой редакции Windows).",
                        "Не вдалося додати схему Ultimate Performance (шаблон може бути відсутній у цій редакції Windows).",
                        "Failed to add Ultimate Performance scheme (template may be unavailable in this Windows edition).",
                    ));
                }
                let out_txt = decode_oem_bytes(&fallback.stdout);
                let parsed = guid_extract_re()
                    .find(&out_txt)
                    .map(|m| m.as_str().to_string())
                    .ok_or_else(|| tr(&lang, "Не удалось прочитать GUID созданной схемы Ultimate Performance.", "Не вдалося прочитати GUID створеної схеми Ultimate Performance.", "Failed to parse created Ultimate Performance scheme GUID."))?;
                (parsed, false)
            }
        };

        let activated = Command::new("powercfg")
            .args(["/setactive", &target_guid])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

        if activated {
            if already_present {
                Ok(tr(&lang, "Схема Ultimate Performance активирована!", "Схему Ultimate Performance активовано!", "Ultimate Performance scheme activated!"))
            } else {
                Ok(tr(&lang, "Схема Ultimate Performance добавлена и активирована!", "Схему Ultimate Performance додано та активовано!", "Ultimate Performance scheme added and activated!"))
            }
        } else if already_present {
            Ok(tr(&lang, "Схема Ultimate Performance уже добавлена.", "Схему Ultimate Performance уже додано.", "Ultimate Performance scheme is already present."))
        } else {
            Ok(tr(&lang, "Схема Ultimate Performance добавлена!", "Схему Ultimate Performance додано!", "Ultimate Performance scheme added!"))
        }
    }).await.map_err(|e| e.to_string())?
}

/// Validates a drive-letter string and returns the normalized ("C:") form.
/// Accepts formats like "C:", "c:", "C", "C:\", "C:/".
/// Callers must use the *returned* value, not their original string.
fn normalize_drive(d: &str) -> Option<String> {
    let mut s = d.trim();
    while s.ends_with('\\') || s.ends_with('/') {
        s = &s[..s.len() - 1];
    }
    let s = s.trim();
    if s.len() == 2 && s.ends_with(':') && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        Some(s.to_uppercase())
    } else if s.len() == 1 && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        Some(format!("{}:", s.to_uppercase()))
    } else {
        None
    }
}

/// Returns the Win32 `DriveType` for a normalized ("C:") drive letter: 2=removable,
/// 3=fixed, 4=network, 5=CD-ROM. Returns `None` (fail open — callers should treat this as
/// "couldn't determine, proceed as before") if the query itself fails, rather than blocking
/// an operation over uncertainty about a value that's only meant to catch one specific
/// dangerous case (see `empty_recycle_bin`'s network-drive check).
fn drive_type(drive: &str) -> Option<u32> {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::core::HSTRING;

    let root_path = if drive.ends_with('\\') {
        HSTRING::from(drive)
    } else {
        HSTRING::from(format!("{}\\", drive))
    };
    let dtype = unsafe { GetDriveTypeW(&root_path) };
    if dtype == 0 || dtype == 1 {
        None
    } else {
        Some(dtype)
    }
}

/// `%SystemRoot%` is a plain environment variable, and environment variables do NOT
/// necessarily reset at the UAC elevation boundary: a standard user can persist a same-named
/// override into their own `HKCU\Environment` (e.g. via `setx SystemRoot C:\fake`, which needs
/// no admin rights — it's their own hive) and Windows will fold that into the environment
/// block built for a *fresh elevation of that same account* (split-token UAC keeps the same
/// SID, so it's still "their" HKCU). Any elevated code that later trusts `%SystemRoot%` to
/// build a path it executes (run_dotnet_optimization) or recursively deletes (clear_temp,
/// reset_group_policy) can be pointed at an attacker-controlled directory this way. Reading
/// it from HKLM instead closes that off: writing to `HKLM\...\CurrentVersion` itself requires
/// admin rights, so a standard user has no way to influence what this returns.
fn system_root() -> String {
    use winreg::enums::*;
    winreg::RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
        .and_then(|k| k.get_value::<String, _>("SystemRoot"))
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()))
}

/// The system's non-Unicode (OEM) codepage — what `powercfg` and other narrow-character
/// console tools actually encode their output in. `HKLM\...\Nls\CodePage\OEMCP` is the
/// canonical source (the same value `SetupACP`/console subsystem use), unlike
/// PowerShell's `[CultureInfo]::CurrentCulture.TextInfo.OEMCodePage` — that reflects the
/// *format/display* culture, which can differ from the system locale (e.g. an English
/// display language over a Russian system locale). 866 (Russian) is the fallback purely
/// because that's this codebase's primary non-English target; a read failure here would
/// otherwise silently mis-decode everything downstream instead of visibly failing.
fn oem_codepage() -> u32 {
    use winreg::enums::*;
    if let Ok(k) = winreg::RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SYSTEM\CurrentControlSet\Control\Nls\CodePage")
    {
        if let Ok(s) = k.get_value::<String, _>("OEMCP") {
            if let Ok(cp) = s.trim().parse::<u32>() {
                if cp != 0 {
                    return cp;
                }
            }
        }
    }
    let cp = unsafe { windows::Win32::Globalization::GetOEMCP() };
    if cp != 0 && cp != 65001 {
        return cp;
    }
    866
}

/// The system's ANSI codepage (e.g. 1251 for Cyrillic, 1252 for Western Europe).
fn ansi_codepage() -> u32 {
    use winreg::enums::*;
    if let Ok(k) = winreg::RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SYSTEM\CurrentControlSet\Control\Nls\CodePage")
    {
        if let Ok(s) = k.get_value::<String, _>("ACP") {
            if let Ok(cp) = s.trim().parse::<u32>() {
                if cp != 0 {
                    return cp;
                }
            }
        }
    }
    let cp = unsafe { windows::Win32::Globalization::GetACP() };
    if cp != 0 && cp != 65001 {
        return cp;
    }
    1251
}

/// Decodes raw bytes emitted by console subsystem tools (fsutil, powercfg, manage-bde)
/// using native Win32 MultiByteToWideChar in-memory, without spawning PowerShell or touching disk.
///
/// Order of precedence:
/// 1. Strict UTF-8: if the output is already valid UTF-8 (or pure ASCII), use it directly.
/// 2. System OEM codepage from registry (e.g. 866 on RU Windows, 437 on US Windows).
/// 3. System ANSI codepage from registry (e.g. 1251) if OEM conversion failed.
/// 4. Lossy UTF-8 fallback.
fn decode_oem_bytes(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    // Fast path: if the output is already valid UTF-8, use it immediately.
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }

    let cp = oem_codepage();
    unsafe {
        let len = windows::Win32::Globalization::MultiByteToWideChar(
            cp,
            windows::Win32::Globalization::MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
            bytes,
            None,
        );
        if len > 0 {
            let mut wide: Vec<u16> = vec![0u16; len as usize];
            let written = windows::Win32::Globalization::MultiByteToWideChar(
                cp,
                windows::Win32::Globalization::MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
                bytes,
                Some(&mut wide),
            );
            if written > 0 {
                return String::from_utf16_lossy(&wide[..written as usize]);
            }
        }

        // Secondary fallback: ANSI codepage (e.g. CP1251)
        let acp = ansi_codepage();
        if acp != cp {
            let len = windows::Win32::Globalization::MultiByteToWideChar(
                acp,
                windows::Win32::Globalization::MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
                bytes,
                None,
            );
            if len > 0 {
                let mut wide: Vec<u16> = vec![0u16; len as usize];
                let written = windows::Win32::Globalization::MultiByteToWideChar(
                    acp,
                    windows::Win32::Globalization::MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
                    bytes,
                    Some(&mut wide),
                );
                if written > 0 {
                    return String::from_utf16_lossy(&wide[..written as usize]);
                }
            }
        }
    }

    String::from_utf8_lossy(bytes).into_owned()
}

fn get_process_user_sid() -> Option<String> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::core::PWSTR;

    let mut token = HANDLE::default();
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        if len == 0 {
            let _ = CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        if GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr() as *mut _), len, &mut len).is_err() {
            let _ = CloseHandle(token);
            return None;
        }
        let _ = CloseHandle(token);
        let token_user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut pstr = PWSTR::null();
        if ConvertSidToStringSidW(token_user.User.Sid, &mut pstr).is_ok() && !pstr.is_null() {
            let sid_str = pstr.to_string().ok();
            let _ = LocalFree(HLOCAL(pstr.as_ptr() as _));
            sid_str
        } else {
            None
        }
    }
}

/// The current user's real profile directory, read from
/// `HKLM\...\ProfileList\<SID>\ProfileImagePath` — the same registry-backed source
/// `system_root()` uses for the same reason: unlike `%USERPROFILE%`/`%TEMP%`, this can't be
/// overridden by a same-named value the user persists into their own `HKCU\Environment`
/// (writing to HKLM's ProfileList requires admin rights). Returns `None` if the SID or the
/// registry lookup can't be resolved, so callers can fail open rather than block on it.
fn system_drive() -> String {
    let sr = system_root();
    let d: String = sr.chars().take(2).collect();
    if d.len() == 2 && d.ends_with(':') {
        d
    } else {
        "C:".to_string()
    }
}

fn expand_system_tokens(raw: &str) -> String {
    let sys_drv = system_drive();
    let sys_rt = system_root();
    let mut out = raw.to_string();
    for (pat, rep) in [
        ("%SystemDrive%", sys_drv.as_str()),
        ("%systemdrive%", sys_drv.as_str()),
        ("%SYSTEMDRIVE%", sys_drv.as_str()),
        ("%SystemRoot%", sys_rt.as_str()),
        ("%systemroot%", sys_rt.as_str()),
        ("%SYSTEMROOT%", sys_rt.as_str()),
        ("%windir%", sys_rt.as_str()),
        ("%WINDIR%", sys_rt.as_str()),
    ] {
        if out.contains(pat) {
            out = out.replace(pat, rep);
        }
    }
    out
}

fn real_user_profile_dir() -> Option<String> {
    static CACHED_PROFILE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    CACHED_PROFILE.get_or_init(|| {
        let sid = get_process_user_sid()?;
        use winreg::enums::*;
        let raw_path: String = winreg::RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey(format!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\{}", sid))
            .and_then(|k| k.get_value::<String, _>("ProfileImagePath"))
            .ok()?;

        let expanded = expand_system_tokens(&raw_path);
        Some(expanded.trim_end_matches(['\\', '/']).to_string())
    }).clone()
}

/// Validates that `candidate` is an absolute rooted subpath strictly underneath `base`,
/// rejecting any `..` (`ParentDir`) or `.` (`CurDir`) components so an unprivileged
/// HKCU\Environment override cannot escape via traversal.
fn is_clean_subpath(candidate: &str, base: &str) -> bool {
    use std::path::Component;
    if candidate.trim().is_empty() || base.trim().is_empty() {
        return false;
    }
    let cand_comps: Vec<Component> = Path::new(candidate).components().collect();
    let base_comps: Vec<Component> = Path::new(base).components().collect();
    if cand_comps.len() <= base_comps.len() {
        return false;
    }
    if cand_comps.iter().any(|c| matches!(c, Component::ParentDir | Component::CurDir)) {
        return false;
    }
    base_comps.iter().zip(cand_comps.iter()).all(|(b, c)| {
        b.as_os_str().to_string_lossy().eq_ignore_ascii_case(&c.as_os_str().to_string_lossy())
    })
}

fn trusted_program_data() -> String {
    use winreg::enums::*;
    let from_reg = winreg::RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList")
        .and_then(|k| k.get_value::<String, _>("ProgramData"))
        .ok()
        .map(|s| expand_system_tokens(&s))
        .filter(|s| !s.is_empty() && !s.contains('%'));
    from_reg.unwrap_or_else(|| format!(r"{}\ProgramData", system_drive()))
}

fn trusted_program_files() -> String {
    use winreg::enums::*;
    winreg::RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SOFTWARE\Microsoft\Windows\CurrentVersion")
        .and_then(|k| k.get_value::<String, _>("ProgramFilesDir"))
        .ok()
        .map(|s| expand_system_tokens(&s))
        .filter(|s| !s.is_empty() && !s.contains('%'))
        .unwrap_or_else(|| format!(r"{}\Program Files", system_drive()))
}

fn trusted_program_files_x86() -> String {
    use winreg::enums::*;
    winreg::RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SOFTWARE\Microsoft\Windows\CurrentVersion")
        .and_then(|k| k.get_value::<String, _>("ProgramFilesDir (x86)"))
        .ok()
        .map(|s| expand_system_tokens(&s))
        .filter(|s| !s.is_empty() && !s.contains('%'))
        .unwrap_or_else(|| format!(r"{}\Program Files (x86)", system_drive()))
}

fn trusted_local_app_data() -> String {
    let env_local = std::env::var("LOCALAPPDATA").unwrap_or_default();
    match real_user_profile_dir() {
        Some(profile) if is_clean_subpath(&env_local, &profile) => env_local,
        Some(profile) => format!(r"{}\AppData\Local", profile),
        None => env_local,
    }
}

fn trusted_user_temp() -> String {
    let env_temp = std::env::var("TEMP").unwrap_or_default();
    match real_user_profile_dir() {
        Some(profile) if is_clean_subpath(&env_temp, &profile) => env_temp,
        Some(profile) => format!(r"{}\AppData\Local\Temp", profile),
        None => env_temp,
    }
}

fn monotonic_ms() -> u64 {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetTickCount64() -> u64;
    }
    unsafe { GetTickCount64() }
}

fn monotonic_secs() -> u64 {
    monotonic_ms() / 1000
}

/// Terminal Services session id of this (elevated) process. Used so operations that kill
/// and restart `explorer.exe` by image name only ever target/observe the CURRENT
/// interactive session — `taskkill /im` and `tasklist /FI "IMAGENAME eq ..."` are not
/// session-scoped by default, so on a machine with fast user switching, a second signed-in
/// user, or an RDP session, they'd otherwise reach every session's shell, not just this one.
/// Winlogon (`AutoRestartShell`) races WinZen to restart Explorer after `taskkill /im
/// explorer.exe` — usually within about a second — and the newly-restarted Explorer
/// reopens the exact icon/thumbnail cache files this is trying to delete, so a delete
/// landing in that narrow window fails with a plain sharing violation rather than any
/// real problem. A short bounded retry rides out that window instead of reporting the
/// whole operation as failed over what's really just bad timing.
fn remove_file_retrying(path: &Path) -> std::io::Result<()> {
    let mut last_err = None;
    for attempt in 0..5 {
        match std::fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt < 4 {
                    std::thread::sleep(std::time::Duration::from_millis(150));
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("remove_file failed")))
}

fn current_session_id() -> Option<u32> {
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::Threading::GetCurrentProcessId;
    let mut session_id: u32 = 0;
    unsafe {
        let pid = GetCurrentProcessId();
        ProcessIdToSessionId(pid, &mut session_id).ok()?;
    }
    Some(session_id)
}

/// Windows Home has no BitLocker (only the separate "Device Encryption" feature, managed
/// from Settings, not `manage-bde`/the BitLocker Control Panel applet) — `manage-bde.exe`
/// simply doesn't exist there. Checking for the binary up front, instead of letting each
/// caller find out the hard way, avoids two bad outcomes: a blank/confusing dialog from
/// `check_bitlocker_status`, and `decrypt_bitlocker` permanently writing a machine-wide
/// registry policy (disabling the one encryption feature that edition *does* have) before
/// discovering the actual decrypt was never going to work.
fn manage_bde_available() -> bool {
    Path::new(&format!(r"{}\System32\manage-bde.exe", system_root())).exists()
}

fn bitlocker_unavailable_message(lang: &str) -> String {
    tr(
        lang,
        "BitLocker недоступен в этой редакции Windows (например, Windows Home). Доступна только функция \"Шифрование устройства\" в Параметрах Windows.",
        "BitLocker недоступний у цій редакції Windows (наприклад, Windows Home). Там доступна лише функція \"Шифрування пристрою\" у Параметрах Windows.",
        "BitLocker isn't available on this edition of Windows (e.g. Windows Home). Only \"Device Encryption\" in Windows Settings is available there.",
    )
}

/// Resolves an "HKLM"/"HKCU"/... hive name to the actual root key. Every registry tweak in
/// this file used to shell out as `cmd /c reg add ...` — one or two process spawns per value,
/// with all the cmd.exe quoting hazards that come with building a command-line string. Going
/// through `winreg` directly is faster, immune to that whole bug class, and gives real
/// per-key `io::Error`s instead of an opaque process exit code.
fn reg_root(hive: &str) -> Result<winreg::RegKey, String> {
    use winreg::enums::*;
    let hkey = match hive.to_uppercase().as_str() {
        "HKCU" | "HKEY_CURRENT_USER" => HKEY_CURRENT_USER,
        "HKLM" | "HKEY_LOCAL_MACHINE" => HKEY_LOCAL_MACHINE,
        "HKCR" | "HKEY_CLASSES_ROOT" => HKEY_CLASSES_ROOT,
        "HKU" | "HKEY_USERS" => HKEY_USERS,
        "HKCC" | "HKEY_CURRENT_CONFIG" => HKEY_CURRENT_CONFIG,
        _ => return Err(format!("Unknown registry hive: {}", hive)),
    };
    Ok(winreg::RegKey::predef(hkey))
}

/// Splits `"HKLM\Some\Nested\Path"` into `("HKLM", "Some\Nested\Path")`.
fn split_reg_path(full_path: &str) -> Result<(&str, &str), String> {
    let full_path = full_path.trim_start_matches('\\');
    full_path
        .split_once('\\')
        .ok_or_else(|| format!("Malformed registry path: {}", full_path))
}

/// Equivalent of `reg add <path> /v <value_name> /t <reg_type> /d <value> /f`.
/// Supports REG_DWORD, REG_SZ, REG_EXPAND_SZ, and REG_BINARY.
fn reg_set_value(full_path: &str, value_name: &str, reg_type: &str, value: &str) -> Result<(), String> {
    let (hive, subkey) = split_reg_path(full_path)?;
    let root = reg_root(hive)?;
    let (key, _) = root.create_subkey(subkey).map_err(|e| e.to_string())?;
    match reg_type {
        "REG_DWORD" => {
            let v: u32 = value.parse().map_err(|_| format!("Invalid DWORD value '{}' for {}", value, value_name))?;
            key.set_value(value_name, &v).map_err(|e| e.to_string())
        }
        "REG_SZ" => key.set_value(value_name, &value).map_err(|e| e.to_string()),
        "REG_EXPAND_SZ" => {
            let mut wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes = unsafe {
                std::slice::from_raw_parts(wide.as_mut_ptr() as *const u8, wide.len() * 2).to_vec()
            };
            let reg_val = winreg::RegValue {
                bytes,
                vtype: winreg::enums::REG_EXPAND_SZ,
            };
            key.set_raw_value(value_name, &reg_val).map_err(|e| e.to_string())
        }
        "REG_BINARY" => {
            let bytes: Result<Vec<u8>, _> = value
                .split(|c: char| c.is_whitespace() || c == ',' || c == '-')
                .filter(|s| !s.is_empty())
                .map(|s| u8::from_str_radix(s.trim_start_matches("0x"), 16))
                .collect();
            let bytes = bytes.map_err(|e| format!("Invalid hex binary data: {}", e))?;
            let reg_val = winreg::RegValue {
                bytes,
                vtype: winreg::enums::REG_BINARY,
            };
            key.set_raw_value(value_name, &reg_val).map_err(|e| e.to_string())
        }
        other => Err(format!("Unsupported registry type: {}", other)),
    }
}

/// Reads a REG_BINARY registry value as raw bytes, returning None if missing or wrong type.
fn reg_get_binary(full_path: &str, value_name: &str) -> Option<Vec<u8>> {
    let (hive, subkey) = split_reg_path(full_path).ok()?;
    let root = reg_root(hive).ok()?;
    let key = root.open_subkey_with_flags(subkey, winreg::enums::KEY_READ).ok()?;
    let raw = key.get_raw_value(value_name).ok()?;
    Some(raw.bytes)
}

/// Deletes a registry value, treating "already absent" as success.
fn reg_delete_value_lenient(full_path: &str, value_name: &str) -> Result<(), String> {
    let (hive, subkey) = split_reg_path(full_path)?;
    let root = reg_root(hive)?;
    let key = match root.open_subkey_with_flags(subkey, winreg::enums::KEY_SET_VALUE) {
        Ok(k) => k,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    match key.delete_value(value_name) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Reads a DWORD registry value, returning None if missing or on error.
fn reg_get_dword(full_path: &str, value_name: &str) -> Option<u32> {
    let (hive, subkey) = split_reg_path(full_path).ok()?;
    let root = reg_root(hive).ok()?;
    let key = root.open_subkey_with_flags(subkey, winreg::enums::KEY_READ).ok()?;
    key.get_value(value_name).ok()
}

/// Reads a String (REG_SZ / REG_EXPAND_SZ) registry value, returning None if missing or on error.
fn reg_get_sz(full_path: &str, value_name: &str) -> Option<String> {
    let (hive, subkey) = split_reg_path(full_path).ok()?;
    let root = reg_root(hive).ok()?;
    let key = root.open_subkey_with_flags(subkey, winreg::enums::KEY_READ).ok()?;
    key.get_value(value_name).ok()
}

static EXPLORER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static HYBRID_POWER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static CURRENT_WINDOW_EFFECT: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

/// Enables SeTakeOwnershipPrivilege on the current process token, takes ownership of an
/// HKLM registry key owned by TrustedInstaller, grants Administrators Full Control, and
/// deletes the subkey tree. Used exclusively for stuck CBS reboot-pending keys when
/// standard KEY_ALL_ACCESS returns PermissionDenied.
fn take_hklm_key_ownership_and_delete(full_path: &str) -> Result<(), String> {
    let (hive, subkey) = split_reg_path(full_path)?;
    if !hive.eq_ignore_ascii_case("HKLM") && !hive.eq_ignore_ascii_case("HKEY_LOCAL_MACHINE") {
        return Err("Ownership elevation restricted to HKLM".into());
    }
    let esc_subkey = subkey.trim().replace('\'', "''");
    if esc_subkey.is_empty() {
        return Err("Empty registry subkey".into());
    }
    let ps_script = format!(
        r#"
$ErrorActionPreference = 'Stop'
Add-Type -Namespace WinZenSec -Name Priv -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("advapi32.dll", SetLastError=true)]
public static extern bool OpenProcessToken(IntPtr ProcessHandle, uint DesiredAccess, out IntPtr TokenHandle);
[System.Runtime.InteropServices.DllImport("advapi32.dll", SetLastError=true, CharSet=System.Runtime.InteropServices.CharSet.Unicode)]
public static extern bool LookupPrivilegeValue(string lpSystemName, string lpName, out long lpLuid);
[System.Runtime.InteropServices.StructLayout(System.Runtime.InteropServices.LayoutKind.Sequential)]
public struct TOKEN_PRIVILEGES {{ public int PrivilegeCount; public long Luid; public int Attributes; }}
[System.Runtime.InteropServices.DllImport("advapi32.dll", SetLastError=true)]
public static extern bool AdjustTokenPrivileges(IntPtr TokenHandle, bool DisableAll, ref TOKEN_PRIVILEGES NewState, int BufferLength, IntPtr PreviousState, IntPtr ReturnLength);
[System.Runtime.InteropServices.DllImport("kernel32.dll")]
public static extern IntPtr GetCurrentProcess();
'@
$tok = [IntPtr]::Zero
if ([WinZenSec.Priv]::OpenProcessToken([WinZenSec.Priv]::GetCurrentProcess(), 0x28, [ref]$tok)) {{
    $luid = 0L
    if ([WinZenSec.Priv]::LookupPrivilegeValue($null, "SeTakeOwnershipPrivilege", [ref]$luid)) {{
        $tp = New-Object WinZenSec.Priv+TOKEN_PRIVILEGES
        $tp.PrivilegeCount = 1; $tp.Luid = $luid; $tp.Attributes = 2
        [WinZenSec.Priv]::AdjustTokenPrivileges($tok, $false, [ref]$tp, 0, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null
    }}
}}
$admins = New-Object System.Security.Principal.SecurityIdentifier("S-1-5-32-544")
$key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey('{0}', [Microsoft.Win32.RegistryKeyPermissionCheck]::ReadWriteSubTree, [System.Security.AccessControl.RegistryRights]::TakeOwnership)
if ($null -eq $key) {{ exit 0 }}
$acl = $key.GetAccessControl()
$acl.SetOwner($admins)
$key.SetAccessControl($acl)
$key.Close()
$key2 = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey('{0}', [Microsoft.Win32.RegistryKeyPermissionCheck]::ReadWriteSubTree, [System.Security.AccessControl.RegistryRights]::ChangePermissions)
$acl2 = $key2.GetAccessControl()
$rule = New-Object System.Security.AccessControl.RegistryAccessRule($admins, [System.Security.AccessControl.RegistryRights]::FullControl, ([System.Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [System.Security.AccessControl.InheritanceFlags]::ObjectInherit), [System.Security.AccessControl.PropagationFlags]::None, [System.Security.AccessControl.AccessControlType]::Allow)
$acl2.SetAccessRule($rule)
$key2.SetAccessControl($acl2)
$key2.Close()
Remove-Item -LiteralPath 'HKLM:\{0}' -Recurse -Force
"#,
        esc_subkey
    );
    let out = Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &ps_script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(decode_oem_bytes(&out.stderr).trim().to_string())
    }
}

/// Same as `reg_delete_value_lenient`, but deletes an entire registry subkey tree recursively.
fn reg_delete_tree_lenient(full_path: &str) -> Result<(), String> {
    let (hive, subkey) = split_reg_path(full_path)?;
    let (parent_path, child_name) = match subkey.rfind('\\') {
        Some(idx) => (&subkey[..idx], &subkey[idx + 1..]),
        None => ("", subkey),
    };
    let root = reg_root(hive)?;
    let parent = if parent_path.is_empty() {
        root
    } else {
        match root.open_subkey_with_flags(parent_path, winreg::enums::KEY_ALL_ACCESS) {
            Ok(k) => k,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.to_string()),
        }
    };
    match parent.delete_subkey_all(child_name) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Выбирает русскую или английскую строку в зависимости от языка интерфейса.
static ACTIVE_LANG: std::sync::RwLock<String> = std::sync::RwLock::new(String::new());

struct TrayMenuHandles {
    show: MenuItem<tauri::Wry>,
    combo: MenuItem<tauri::Wry>,
    gpu: MenuItem<tauri::Wry>,
    ram_standby: MenuItem<tauri::Wry>,
    ram_deep: MenuItem<tauri::Wry>,
    explorer: MenuItem<tauri::Wry>,
    audio: MenuItem<tauri::Wry>,
    keys: MenuItem<tauri::Wry>,
    hung: MenuItem<tauri::Wry>,
    quit: MenuItem<tauri::Wry>,
}

static TRAY_MENU_HANDLES: OnceLock<TrayMenuHandles> = OnceLock::new();

fn normalize_lang(lang: &str) -> &'static str {
    match lang.trim().to_ascii_lowercase().as_str() {
        "ru" => "ru",
        "uk" => "uk",
        "en" => "en",
        _ => "en",
    }
}

fn lang_from_lang_id(lang_id: u16) -> &'static str {
    match lang_id & 0x3FF {
        0x19 => "ru", // LANG_RUSSIAN
        0x22 => "uk", // LANG_UKRAINIAN
        _ => "en",
    }
}

fn get_active_lang() -> String {
    if let Ok(guard) = ACTIVE_LANG.read() {
        if !guard.is_empty() {
            return guard.clone();
        }
    }
    "en".to_string()
}

fn update_tray_menu_texts(lang: &str) {
    if let Some(h) = TRAY_MENU_HANDLES.get() {
        let _ = h.show.set_text(tr(lang, "Показать WinZen", "Показати WinZen", "Show WinZen"));
        let _ = h.combo.set_text(tr(lang, "🚀 Комплексный сброс", "🚀 Комплексне скидання", "🚀 Emergency Unfreeze"));
        let _ = h.gpu.set_text(tr(lang, "🎮 Сброс видеодрайвера (Win+Ctrl+Shift+B)", "🎮 Скидання відеодрайвера (Win+Ctrl+Shift+B)", "🎮 Reset GPU Driver (Win+Ctrl+Shift+B)"));
        let _ = h.ram_standby.set_text(tr(lang, "⚡ Очистить кэш Standby (Игровой / 0 МБ)", "⚡ Очистити кеш Standby (Ігровий / 0 МБ)", "⚡ Purge Standby Cache (Gaming / 0 MB)"));
        let _ = h.ram_deep.set_text(tr(lang, "🧹 Глубокая очистка RAM (Standby + Процессы)", "🧹 Глибоке очищення RAM (Standby + Процеси)", "🧹 Deep RAM Cleanup (Standby + Processes)"));
        let _ = h.explorer.set_text(tr(lang, "🔄 Перезапустить Проводник", "🔄 Перезапустити Провідник", "🔄 Restart Explorer"));
        let _ = h.audio.set_text(tr(lang, "🔊 Перезапустить Звук", "🔊 Перезапустити Звук", "🔊 Restart Audio"));
        let _ = h.keys.set_text(tr(lang, "⌨️ Сброс «залипших» клавиш (SendInput)", "⌨️ Скидання «залиплих» клавіш (SendInput)", "⌨️ Unstick Modifier Keys (SendInput)"));
        let _ = h.hung.set_text(tr(lang, "🛑 Снять зависшие («Не отвечает»)", "🛑 Зняти завислі («Не відповідає»)", "🛑 Kill Hung Processes (Not Responding)"));
        let _ = h.quit.set_text(tr(lang, "Выход", "Вихід", "Quit"));
    }
}

fn tr(lang: &str, ru: &str, uk: &str, en: &str) -> String {
    match lang {
        "ru" => ru.to_string(),
        "uk" => uk.to_string(),
        _ => en.to_string(),
    }
}

// The -Wait on spawn_console_task only serializes tasks that are already sequenced
// through the same JS await loop (the "run selected cleanups" batch). It does nothing
// to stop the user from clicking a *different* button (e.g. "SFC Scannow") while another
// elevated console (e.g. "DISM RestoreHealth") is still open — two independent Tauri
// commands, two independent elevated consoles, hitting the same servicing store at once.
// This process-wide lock closes that gap for every spawn_console_task caller.
static CONSOLE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static POLICY_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static DEFENDER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn acquire_policy_lock() -> std::sync::MutexGuard<'static, ()> {
    POLICY_LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

fn try_acquire_defender_lock(lang: &str) -> Result<std::sync::MutexGuard<'static, ()>, String> {
    match DEFENDER_LOCK.try_lock() {
        Ok(g) => Ok(g),
        Err(std::sync::TryLockError::WouldBlock) => Err(format!("{}{}", BUSY_SENTINEL, tr(
            lang,
            "Операция с Защитником Windows уже выполняется. Дождитесь завершения.",
            "Операція із Захисником Windows уже виконується. Дочекайтеся завершення.",
            "A Windows Defender operation is already running. Wait for it to finish.",
        ))),
        Err(std::sync::TryLockError::Poisoned(p)) => Ok(p.into_inner()),
    }
}

/// Unix-epoch seconds until which a scheduled reboot (currently only reset_network's
/// "hard" mode) makes starting anything new on the CONSOLE_LOCK path unsafe, 0 when none
/// is pending. A plain deadline instead of holding CONSOLE_LOCK itself for the wait,
/// because `std::sync::MutexGuard` is `!Send` and can't be handed off to a thread that
/// outlives the function call that scheduled the reboot — this is checked by
/// `acquire_console_lock` itself, so every caller gets the protection for free.
static REBOOT_DEADLINE_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Запускает системную задачу с заголовком и телом команды.
///
/// `silent = false`: открывает видимую elevated-консоль (для длительных операций
/// с живым прогрессом, где окно действительно нужно, или где может понадобиться
/// нажатие клавиши — CHKDSK всегда вызывает эту функцию с `silent = false`, так как
/// на занятом диске он может спросить в консоли Y/N, а ответить на это в скрытом
/// окне нечем).
///
/// `silent = true`: выполняет то же тело команды напрямую, без видимого окна и без
/// повторного запроса прав — процесс приложения уже элевирован через app.manifest
/// (`requireAdministrator`), так что отдельный `-Verb RunAs` не нужен.
/// Tries to take `CONSOLE_LOCK`. Used both by `spawn_console_task` itself and by other
/// mutating commands that don't go through it directly (`clear_icon_cache`, `clear_temp`,
/// `reset_network`) but still touch shared system state — the servicing store, the desktop
/// shell, or the network stack — that a concurrent SFC/DISM/WinSxS/.NET/BitLocker operation
/// could conflict with. See `spawn_console_task_locked` for the variant to call once you
/// already hold the guard this returns (avoids the self-deadlock-avoidance false rejection
/// that calling `spawn_console_task` a second time from within an already-locked section
/// would otherwise hit).
/// The `__BUSY__` prefix is a stable sentinel the frontend's queueing system matches on
/// (`err.startsWith('__BUSY__')`, mirroring the existing `__CANCELLED__` sentinel for
/// dismissed file dialogs) to decide whether a failure means "retry later" rather than "show
/// an error". Before this, the frontend matched the raw RU/EN message TEXT — which works
/// today, but silently breaks the moment anyone edits this string's wording, with no compiler
/// or type system connecting the two call sites. The prefix is stripped before the message is
/// ever shown to a user.
const BUSY_SENTINEL: &str = "__BUSY__";

fn acquire_console_lock(lang: &str) -> Result<std::sync::MutexGuard<'static, ()>, String> {
    let deadline = REBOOT_DEADLINE_EPOCH.load(std::sync::atomic::Ordering::SeqCst);
    if deadline != 0 {
        let now = monotonic_secs();
        if now < deadline {
            // Deliberately NOT the __BUSY__ sentinel: the frontend auto-queues and retries
            // __BUSY__ once a second, which here would just mean it starts running right as
            // the machine reboots out from under it — a real, non-retryable error is the
            // correct outcome while a reboot is this imminent.
            return Err(tr(
                lang,
                "Запланирована перезагрузка после сброса сети. Дождитесь её завершения.",
                "Заплановано перезавантаження після скидання мережі. Дочекайтеся його завершення.",
                "A reboot is pending from the network reset. Wait for it to complete.",
            ));
        }
        REBOOT_DEADLINE_EPOCH.store(0, std::sync::atomic::Ordering::SeqCst);
    }
    match CONSOLE_LOCK.try_lock() {
        Ok(g) => Ok(g),
        Err(std::sync::TryLockError::WouldBlock) => Err(format!("{}{}", BUSY_SENTINEL, tr(
            lang,
            "Другая системная операция уже выполняется. Дождитесь её завершения.",
            "Інша системна операція вже виконується. Дочекайтеся її завершення.",
            "Another maintenance task is already running. Wait for it to finish.",
        ))),
        // A prior task's thread panicked while holding the lock: recover the lock rather
        // than leaving every future console task permanently rejected.
        Err(std::sync::TryLockError::Poisoned(p)) => Ok(p.into_inner()),
    }
}

fn is_system_operation_active() -> bool {
    let deadline = REBOOT_DEADLINE_EPOCH.load(std::sync::atomic::Ordering::SeqCst);
    if deadline != 0 {
        let now = monotonic_secs();
        if now < deadline {
            return true;
        }
    }
    if ACTIVE_CHILD_PID.load(std::sync::atomic::Ordering::SeqCst) != 0 {
        return true;
    }
    if IS_COMBO_UNFREEZING.load(std::sync::atomic::Ordering::SeqCst) {
        return true;
    }
    for lock in [&CONSOLE_LOCK, &PERF_SCHEME_LOCK, &DEFENDER_LOCK, &POLICY_LOCK, &EXPLORER_LOCK, &HYBRID_POWER_LOCK] {
        if matches!(lock.try_lock(), Err(std::sync::TryLockError::WouldBlock)) {
            return true;
        }
    }
    false
}

static ABORT_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn spawn_console_task(lang: &str, title_ru: &str, title_uk: &str, title_en: &str, color: &str, body: &str, silent: bool) -> Result<(), String> {
    let entry_epoch = ABORT_EPOCH.load(std::sync::atomic::Ordering::SeqCst);
    let _guard = acquire_console_lock(lang)?;
    if ABORT_EPOCH.load(std::sync::atomic::Ordering::SeqCst) != entry_epoch {
        return Err("__CANCELLED__".into());
    }
    spawn_console_task_locked_with_epoch(lang, title_ru, title_uk, title_en, color, body, silent, Some(entry_epoch))
}

static ACTIVE_CHILD_PID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static ABORT_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static WAS_ABORTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

struct ActiveChildGuard {
    pid: u32,
}
impl ActiveChildGuard {
    fn spawn_and_track_with_epoch(mut cmd: Command, entry_epoch: u64) -> std::io::Result<(std::process::Child, Self)> {
        use std::sync::atomic::Ordering::SeqCst;
        WAS_ABORTED.store(false, SeqCst);
        if ABORT_EPOCH.load(SeqCst) != entry_epoch {
            ABORT_PENDING.store(false, SeqCst);
            WAS_ABORTED.store(true, SeqCst);
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "Operation aborted before spawn"));
        }
        ABORT_PENDING.store(false, SeqCst);
        let child = cmd.spawn()?;
        let pid = child.id();
        ACTIVE_CHILD_PID.store(pid, SeqCst);
        if ABORT_PENDING.swap(false, SeqCst) || ABORT_EPOCH.load(SeqCst) != entry_epoch {
            WAS_ABORTED.store(true, SeqCst);
            let _ = Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
        Ok((child, ActiveChildGuard { pid }))
    }
}
impl Drop for ActiveChildGuard {
    fn drop(&mut self) {
        // compare_exchange, not a bare store: only clear it if it's still OUR pid. today
        // CONSOLE_LOCK guarantees at most one guard exists at a time, so this is always true
        // in practice — defensive against that invariant ever changing later.
        let _ = ACTIVE_CHILD_PID.compare_exchange(
            self.pid, 0,
            std::sync::atomic::Ordering::SeqCst, std::sync::atomic::Ordering::SeqCst,
        );
    }
}

/// Killing the client process tree after a Cancel click (see abort_active_task /
/// ActiveChildGuard) does NOT stop DISM/SFC's underlying servicing engine —
/// TrustedInstaller.exe and TiWorker.exe keep running an already-started CBS transaction
/// (verified empirically: killing `cmd.exe -> Dism.exe -> DismHost.exe` mid-`/ScanHealth`
/// left TrustedInstaller.exe/TiWorker.exe alive with CBS.log showing an in-progress
/// transaction). Waiting here (bounded, since it can legitimately take a while) for both
/// to actually go idle BEFORE this function returns — and so before CONSOLE_LOCK is
/// released — stops a follow-up SFC/DISM/WinSxS click from immediately colliding with
/// that still-running work and surfacing as a generic, confusing failure.
fn is_servicing_process_running() -> bool {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    let snapshot = match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) } {
        Ok(s) => s,
        Err(_) => return false,
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = false;
    if unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok() {
        loop {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            let name_lower = name.to_lowercase();
            if name_lower == "trustedinstaller.exe" || name_lower == "tiworker.exe" {
                found = true;
                break;
            }
            if unsafe { Process32NextW(snapshot, &mut entry) }.is_err() {
                break;
            }
        }
    }
    let _ = unsafe { windows::Win32::Foundation::CloseHandle(snapshot) };
    found
}

fn wait_for_servicing_engine_idle() {
    for _ in 0..6 {
        if !is_servicing_process_running() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

fn is_windows_update_reboot_pending() -> bool {
    use winreg::enums::*;
    let hklm = winreg::RegKey::predef(HKEY_LOCAL_MACHINE);
    if hklm.open_subkey(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootPending").is_ok() {
        return true;
    }
    if hklm.open_subkey(r"SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Auto Update\RebootRequired").is_ok() {
        return true;
    }
    false
}

fn spawn_console_task_locked(lang: &str, title_ru: &str, title_uk: &str, title_en: &str, color: &str, body: &str, silent: bool) -> Result<(), String> {
    spawn_console_task_locked_with_epoch(lang, title_ru, title_uk, title_en, color, body, silent, None)
}

#[allow(clippy::too_many_arguments)]
fn spawn_console_task_locked_with_epoch(lang: &str, title_ru: &str, title_uk: &str, title_en: &str, color: &str, body: &str, silent: bool, epoch_opt: Option<u64>) -> Result<(), String> {
    let entry_epoch = epoch_opt.unwrap_or_else(|| ABORT_EPOCH.load(std::sync::atomic::Ordering::SeqCst));
    if silent {
        let mut cmd = Command::new("cmd");
        cmd.arg("/c").raw_arg(body).creation_flags(CREATE_NO_WINDOW);
        let (mut child, _pid_guard) = match ActiveChildGuard::spawn_and_track_with_epoch(cmd, entry_epoch) {
            Ok(v) => v,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                wait_for_servicing_engine_idle();
                return Err("__CANCELLED__".into());
            }
            Err(e) => return Err(e.to_string()),
        };
        let status = child.wait().map_err(|e| e.to_string())?;
        return if status.success() {
            Ok(())
        } else if WAS_ABORTED.swap(false, std::sync::atomic::Ordering::SeqCst) {
            wait_for_servicing_engine_idle();
            Err("__CANCELLED__".into())
        } else {
            let code = status.code().unwrap_or(-1);
            if code == -2146498554 || code == 0x800f0806u32 as i32 {
                Err(tr(
                    lang,
                    "Не удалось выполнить операцию: ожидается перезагрузка после обновлений Windows (код 0x800f0806). Перезагрузите компьютер.",
                    "Не вдалося виконати операцію: очікується перезавантаження після оновлень Windows (код 0x800f0806). Перезавантажте комп'ютер.",
                    "Operation failed: a reboot is pending after Windows updates (error 0x800f0806). Please restart your PC.",
                ))
            } else if code == -2144272343 || code == 0x80310029u32 as i32 {
                Err(tr(
                    lang,
                    "Не удалось отключить BitLocker: для дисков данных включена автоматическая разблокировка (код 0x80310029). Очистите привязки авторазблокировки или расшифруйте диски данных.",
                    "Не вдалося вимкнути BitLocker: для дисків даних увімкнено автоматичне розблокування (код 0x80310029). Очистьте прив'язки авторозблокування або розшифруйте диски даних.",
                    "Failed to disable BitLocker: auto-unlock is enabled for data drives (code 0x80310029). Clear auto-unlock associations or decrypt data drives first.",
                ))
            } else {
                Err(tr(
                    lang,
                    &format!("Операция завершилась с кодом ошибки {}.", code),
                    &format!("Операція завершилася з кодом помилки {}.", code),
                    &format!("The operation finished with error code {}.", code),
                ))
            }
        };
    }

    let title = match lang { "ru" => title_ru, "uk" => title_uk, _ => title_en };
    // Write the real exit code of `body` to a temp file BEFORE `pause`.
    // This way, even if the user closes the window with the X button (which
    // kills cmd.exe and returns a non-zero exit code), Rust can still read
    // the file to determine whether the actual operation succeeded.
    //
    // `std::env::temp_dir()` is the current user's own %TEMP% — writable by any other
    // MEDIUM-IL process running as that same user (no elevation or env-var spoofing
    // needed, unlike the %SystemRoot%/%TEMP% cases fixed elsewhere in this file). A
    // PID-only filename is exactly as guessable as those were: a same-user process could
    // pre-plant `winzen_rc_<pid>.txt` containing "0" ahead of time, then wait for the user
    // to close the console with the X (a normal, expected action per the comment above,
    // not an edge case) — WinZen would read the attacker's planted "0" and report success
    // for SFC/DISM/CHKDSK/.NET/BitLocker operations that may have actually failed or never
    // finished. Mixing in a nanosecond timestamp (same fix already applied to
    // run_network_test's .bat and import_bundled_perf_scheme's .pow) makes the exact path
    // impossible to predict ahead of the specific invocation, and creating it here with
    // `create_new` — rather than letting cmd.exe's `>` redirect be the first thing to touch
    // it — establishes that WinZen itself owns this exact path before the script ever runs,
    // instead of silently trusting whatever cmd.exe's overwrite lands on.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let rc_file = std::env::temp_dir().join(format!("winzen_rc_{}_{}.txt", std::process::id(), nanos));
    if std::fs::OpenOptions::new().write(true).create_new(true).open(&rc_file).is_err() {
        return Err(tr(lang, "Не удалось подготовить временный файл.", "Не вдалося підготувати тимчасовий файл.", "Failed to prepare a temp file."));
    }
    let rc_path_str = rc_file.to_string_lossy().to_string();
    let script = format!(
        "chcp 65001>nul & color {} & echo === {} === & {} & set rc=!errorlevel! & echo !rc!>\"{}\" & echo. & pause & exit /b !rc!",
        color, title, body, rc_path_str
    );
    let mut cmd = Command::new("cmd");
    cmd.arg("/v:on").arg("/c").raw_arg(&script).creation_flags(CREATE_NEW_CONSOLE);
    // rc_file was already created above (create_new) to claim the path before the script
    // runs — on either of these two rare early-return paths (spawn itself failing, or wait()
    // erroring) it must still be cleaned up here, since none of the normal completion paths
    // below get a chance to run.
    let (mut child, _pid_guard) = match ActiveChildGuard::spawn_and_track_with_epoch(cmd, entry_epoch) {
        Ok(v) => v,
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
            let _ = std::fs::remove_file(&rc_file);
            return Err("__CANCELLED__".into());
        }
        Err(e) => { let _ = std::fs::remove_file(&rc_file); return Err(e.to_string()); }
    };
    let status = match child.wait() {
        Ok(s) => s,
        Err(e) => {
            let _ = std::fs::remove_file(&rc_file);
            return Err(e.to_string());
        }
    };

    // If cmd exited normally (user pressed Enter on pause), trust exit code.
    if status.success() {
        let _ = std::fs::remove_file(&rc_file);
        return Ok(());
    }

    // A deliberate Cancel click is reported precisely (WAS_ABORTED), rather than guessed at
    // from the rc file below — the script never reached its own errorlevel-writing line, so
    // the file's content (if any) can't distinguish "killed by us" from "crashed on its own".
    if WAS_ABORTED.swap(false, std::sync::atomic::Ordering::SeqCst) {
        let _ = std::fs::remove_file(&rc_file);
        wait_for_servicing_engine_idle();
        return Err("__CANCELLED__".into());
    }

    // Window was closed (either with X while paused, or Enter on a non-zero exit) — check the temp file
    if let Ok(contents) = std::fs::read_to_string(&rc_file) {
        let _ = std::fs::remove_file(&rc_file);
        if let Ok(code) = contents.trim().parse::<i32>() {
            if code == 0 {
                return Ok(());
            }
            if code == -2146498554 || code == 0x800f0806u32 as i32 {
                return Err(tr(
                    lang,
                    "Не удалось выполнить операцию: ожидается перезагрузка после обновлений Windows (код 0x800f0806). Перезагрузите компьютер.",
                    "Не вдалося виконати операцію: очікується перезавантаження після оновлень Windows (код 0x800f0806). Перезавантажте комп'ютер.",
                    "Operation failed: a reboot is pending after Windows updates (error 0x800f0806). Please restart your PC.",
                ));
            }
            if code == -2144272343 || code == 0x80310029u32 as i32 {
                return Err(tr(
                    lang,
                    "Не удалось отключить BitLocker: для дисков данных включена автоматическая разблокировка (код 0x80310029). Очистите привязки авторазблокировки или расшифруйте диски данных.",
                    "Не вдалося вимкнути BitLocker: для дисків даних увімкнено автоматичне розблокування (код 0x80310029). Очистьте прив'язки авторозблокування або розшифруйте диски даних.",
                    "Failed to disable BitLocker: auto-unlock is enabled for data drives (code 0x80310029). Clear auto-unlock associations or decrypt data drives first.",
                ));
            }
            return Err(tr(
                lang,
                &format!("Операция завершилась с кодом ошибки {}.", code),
                &format!("Операція завершилася з кодом помилки {}.", code),
                &format!("The operation finished with error code {}.", code),
            ));
        }
    }

    let _ = std::fs::remove_file(&rc_file);
    Err(tr(lang, "Окно операции было закрыто пользователем или процесс прерван.", "Вікно операції було закрито користувачем або процес перервано.", "The operation window was closed by the user or the process was interrupted."))
}

#[command]
async fn abort_active_task(lang: String) -> Result<String, String> {
    // `taskkill /T /F` walks and terminates a whole process tree — not instant, and this
    // codebase's own established rule is that anything that can block belongs in
    // spawn_blocking, since Tauri does not auto-offload sync command handlers here.
    tauri::async_runtime::spawn_blocking(move || {
        use std::sync::atomic::Ordering::SeqCst;
        ABORT_EPOCH.fetch_add(1, SeqCst);
        ABORT_PENDING.store(true, SeqCst);
        let pid = ACTIVE_CHILD_PID.swap(0, SeqCst);
        if pid != 0 {
            WAS_ABORTED.store(true, SeqCst);
            let _ = Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
        Ok(tr(&lang, "Операция прервана пользователем", "Операцію перервано користувачем", "Operation aborted by user"))
    }).await.map_err(|e| e.to_string())?
}

#[command]
fn get_system_language() -> String {
    unsafe {
        let lang_id = windows::Win32::Globalization::GetUserDefaultUILanguage();
        lang_from_lang_id(lang_id).to_string()
    }
}

#[command]
fn set_app_language(lang: String) {
    let norm = normalize_lang(&lang).to_string();
    if let Ok(mut guard) = ACTIVE_LANG.write() {
        *guard = norm.clone();
    }
    update_tray_menu_texts(&norm);
}

#[command]
fn check_admin() -> bool {
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows::Win32::Foundation::CloseHandle;

    unsafe {
        let mut token = windows::Win32::Foundation::HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_ok() {
            let mut elevation = TOKEN_ELEVATION::default();
            let mut ret_len = 0u32;
            let success = GetTokenInformation(
                token,
                TokenElevation,
                Some(&mut elevation as *mut _ as *mut _),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut ret_len,
            ).is_ok();
            let _ = CloseHandle(token);
            if success {
                return elevation.TokenIsElevated != 0;
            }
        }
    }
    false
}

/// Detects the "over-the-shoulder UAC" scenario: a standard user launches WinZen, gets the
/// UAC prompt, and satisfies it with a *different* administrator account's credentials.
/// WinZen's process token then belongs to that other admin — so every `HKCU`-scoped tweak
/// (telemetry/privacy settings, temp/icon/GPU cache clearing) silently lands in the ADMIN's
/// profile, not the profile of the person actually sitting at the keyboard, while still
/// reporting "success". This only ever returns a mismatch to warn about — never redirects
/// where tweaks are written — so getting the detection wrong just means a missed warning,
/// not a behavior change; see the code comment below for why that matters here specifically.
///
/// Deliberately fails open (returns `Ok(None)`, i.e. "no mismatch, don't warn") on every path
/// where the check itself can't be completed, rather than assuming a mismatch: an earlier fix
/// in this codebase (get_power_schemes) switched to a WMI class that turned out to not be
/// registered on every machine and silently broke a working feature. Win32_ComputerSystem is
/// a far more fundamental, universally-present WMI class than that one was, but the failure
/// mode here is chosen to be "no warning shown" either way, never "wrongly claims a mismatch".
fn current_process_token_domain_user() -> Option<(String, String)> {
    #[link(name = "advapi32")]
    extern "system" {
        fn GetTokenInformation(
            token_handle: *mut std::ffi::c_void,
            token_information_class: u32,
            token_information: *mut std::ffi::c_void,
            token_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
        fn LookupAccountSidW(
            lp_system_name: *const u16,
            lp_sid: *mut std::ffi::c_void,
            lp_name: *mut u16,
            cch_name: *mut u32,
            lp_referenced_domain_name: *mut u16,
            cch_referenced_domain_name: *mut u32,
            pe_use: *mut u32,
        ) -> i32;
    }

    unsafe {
        let mut token: *mut std::ffi::c_void = std::ptr::null_mut();
        // TOKEN_QUERY (0x0008)
        if anti_lag_ffi::OpenProcessToken(anti_lag_ffi::GetCurrentProcess(), 0x0008, &mut token) == 0 {
            return None;
        }
        let mut needed: u32 = 0;
        let _ = GetTokenInformation(token, 1 /* TokenUser */, std::ptr::null_mut(), 0, &mut needed);
        if needed < std::mem::size_of::<usize>() as u32 {
            anti_lag_ffi::CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        if GetTokenInformation(
            token,
            1,
            buf.as_mut_ptr() as *mut std::ffi::c_void,
            needed,
            &mut needed,
        ) == 0
        {
            anti_lag_ffi::CloseHandle(token);
            return None;
        }
        let sid_ptr = *(buf.as_ptr() as *const *mut std::ffi::c_void);
        let mut name_len: u32 = 256;
        let mut dom_len: u32 = 256;
        let mut name_buf = vec![0u16; name_len as usize];
        let mut dom_buf = vec![0u16; dom_len as usize];
        let mut sid_use: u32 = 0;
        let ok = LookupAccountSidW(
            std::ptr::null(),
            sid_ptr,
            name_buf.as_mut_ptr(),
            &mut name_len,
            dom_buf.as_mut_ptr(),
            &mut dom_len,
            &mut sid_use,
        );
        anti_lag_ffi::CloseHandle(token);
        if ok == 0 {
            return None;
        }
        let user = String::from_utf16_lossy(&name_buf[..name_len as usize])
            .trim_end_matches('\0')
            .to_string();
        let domain = String::from_utf16_lossy(&dom_buf[..dom_len as usize])
            .trim_end_matches('\0')
            .to_string();
        if user.is_empty() {
            None
        } else {
            Some((domain, user))
        }
    }
}

#[command]
fn check_profile_mismatch() -> Result<Option<Value>, String> {
    use windows::Win32::System::RemoteDesktop::{
        WTSDomainName, WTSFreeMemory, WTSQuerySessionInformationW, WTSUserName,
        WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION,
    };
    use windows::core::PWSTR;

    let Some((elevated_domain, elevated_user)) = current_process_token_domain_user() else {
        return Ok(None);
    };

    let query_wts = |info_class| unsafe {
        let mut buffer: PWSTR = PWSTR::null();
        let mut bytes_returned: u32 = 0;
        if WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            WTS_CURRENT_SESSION,
            info_class,
            &mut buffer as *mut _ as *mut _,
            &mut bytes_returned,
        )
        .is_ok()
            && !buffer.is_null()
        {
            let val = buffer.to_string().unwrap_or_default();
            WTSFreeMemory(buffer.0 as *mut _);
            val
        } else {
            String::new()
        }
    };

    let interactive_user = query_wts(WTSUserName);
    let interactive_domain = query_wts(WTSDomainName);

    if interactive_user.is_empty() {
        return Ok(None);
    }

    let user_matches = interactive_user.eq_ignore_ascii_case(&elevated_user);
    let domain_matches = interactive_domain.is_empty()
        || elevated_domain.is_empty()
        || interactive_domain.eq_ignore_ascii_case(&elevated_domain);

    if user_matches && domain_matches {
        return Ok(None);
    }

    let elevated = if elevated_domain.is_empty() {
        elevated_user
    } else {
        format!("{}\\{}", elevated_domain, elevated_user)
    };
    let interactive = if interactive_domain.is_empty() {
        interactive_user
    } else {
        format!("{}\\{}", interactive_domain, interactive_user)
    };
    Ok(Some(json!({
        "elevatedUser": elevated,
        "interactiveUser": interactive,
    })))
}



#[command]
async fn remove_appx_packages(packages: Vec<String>, lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        // Get-AppxProvisionedPackage/Remove-AppxProvisionedPackage are DISM online-image
        // operations — the same underlying CBS/servicing store SFC, DISM proper, and WinSxS
        // cleanup all touch. Running AppX removal concurrently with any of those risks the
        // classic "another servicing operation is in progress" (0x800f0806) failure.
        let _guard = acquire_console_lock(&lang)?;
        let name_re = package_name_re();
        for p in &packages {
            if !name_re.is_match(p) {
                return Err(tr(&lang, &format!("Некорректное имя пакета: {}", p), &format!("Некоректне ім'я пакета: {}", p), &format!("Invalid package name: {}", p)));
            }
        }

        let mut args = String::new();
        for (i, p) in packages.iter().enumerate() {
            if i > 0 { args.push(','); }
            args.push_str(&format!("'{}'", p));
        }

        // -ErrorAction SilentlyContinue swallows per-package failures, so the PowerShell
        // process's own exit code stays 0 no matter what actually happened. Instead of
        // reporting `packages.len()` unconditionally, have the script check whether each
        // package is genuinely gone afterwards and report the real count.
        //
        // `Get-AppxProvisionedPackage -Online` is a DISM online-image query — 2-8 seconds
        // per call, not a cheap local lookup like `Get-AppxPackage`. The old script called
        // it 3 times PER PACKAGE (twice inside the before/after presence check, once in the
        // removal pipeline itself), so selecting 25 apps meant ~75 DISM enumerations and
        // 5-10 minutes with no progress feedback. Querying it once before the loop and once
        // after — filtering that cached snapshot by name instead of re-querying DISM each
        // time — cuts that down to exactly 2 enumerations no matter how many packages are
        // selected.
        let ps_script = format!(r#"
            $apps = @({})
            $matchesProv = {{ param($pkg, $prov) $prov | Where-Object {{($_.DisplayName -like "*$pkg*") -or ($_.PackageName -like "*$pkg*")}} }}
            $provBefore = Get-AppxProvisionedPackage -Online -ErrorAction SilentlyContinue
            $wasPresent = @{{}}
            foreach ($pkg in $apps) {{
                $wasPresent[$pkg] = [bool](Get-AppxPackage "*$pkg*" -ErrorAction SilentlyContinue) `
                    -or [bool](Get-AppxPackage "*$pkg*" -AllUsers -ErrorAction SilentlyContinue) `
                    -or [bool](& $matchesProv $pkg $provBefore)
                $pkgs = @(Get-AppxPackage "*$pkg*" -AllUsers -ErrorAction SilentlyContinue)
                foreach ($p in $pkgs) {{
                    if ($p.InstallLocation) {{
                        Get-Process -ErrorAction SilentlyContinue | Where-Object {{
                            try {{ $_.Path -and $_.Path.StartsWith($p.InstallLocation, [System.StringComparison]::OrdinalIgnoreCase) }} catch {{ $false }}
                        }} | Stop-Process -Force -ErrorAction SilentlyContinue
                    }}
                }}
                Get-AppxPackage "*$pkg*" | Remove-AppxPackage -ErrorAction SilentlyContinue
                Get-AppxPackage "*$pkg*" -AllUsers | Remove-AppxPackage -AllUsers -ErrorAction SilentlyContinue
                & $matchesProv $pkg $provBefore | Remove-AppxProvisionedPackage -Online -ErrorAction SilentlyContinue | Out-Null
            }}
            $provAfter = Get-AppxProvisionedPackage -Online -ErrorAction SilentlyContinue
            $removed = 0
            foreach ($pkg in $apps) {{
                $stillPresent = [bool](Get-AppxPackage "*$pkg*" -ErrorAction SilentlyContinue) `
                    -or [bool](Get-AppxPackage "*$pkg*" -AllUsers -ErrorAction SilentlyContinue) `
                    -or [bool](& $matchesProv $pkg $provAfter)
                if ($wasPresent[$pkg] -and -not $stillPresent) {{ $removed++ }}
            }}
            Write-Output $removed
        "#, args);

        let output = Command::new("powershell")
            .args(["-NoProfile", "-Command", &ps_script])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| e.to_string())?;

        if !output.status.success() {
            return Err(tr(&lang, "Не удалось удалить пакеты.", "Не вдалося видалити пакети.", "Failed to remove packages."));
        }
        let removed: usize = String::from_utf8_lossy(&output.stdout)
            .trim()
            .lines()
            .last()
            .and_then(|l| l.trim().parse().ok())
            .unwrap_or(0);

        wait_for_servicing_engine_idle();

        Ok(tr(&lang, &format!("Удалено пакетов: {}", removed), &format!("Видалено пакетів: {}", removed), &format!("Packages removed: {}", removed)))
    }).await.map_err(|e| e.to_string())?
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct InstalledSoftwareItem {
    pub id: String,
    pub name: String,
    pub publisher: String,
    pub version: String,
    pub install_date: String,
    pub size_mb: f64,
    pub category: String, // "win32", "uwp", "update"
    pub install_location: String,
    pub uninstall_string: Option<String>,
    pub quiet_uninstall_string: Option<String>,
    pub is_msi: bool,
    pub icon: Option<String>,
}

fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn unix_secs_to_date_string(secs: u64) -> String {
    let days = (secs / 86400) as i64;
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{:04}-{:02}-{:02}", y, m, d)
}

fn get_folder_size_mb(path: &std::path::Path) -> f64 {
    let mut total_bytes = 0u64;
    let mut count = 0;
    for entry in walkdir::WalkDir::new(path).max_depth(6).into_iter().filter_map(|e| e.ok()) {
        if entry.file_type().is_file() {
            if let Ok(meta) = entry.metadata() {
                total_bytes += meta.len();
                count += 1;
                if count > 15_000 {
                    break;
                }
            }
        }
    }
    if total_bytes > 0 {
        let mb = (total_bytes as f64) / (1024.0 * 1024.0);
        if mb < 0.1 {
            0.1
        } else {
            ((mb * 10.0).round()) / 10.0
        }
    } else {
        0.0
    }
}

fn is_safe_app_dir(path: &std::path::Path) -> bool {
    use std::path::Component;
    if !path.is_dir() {
        return false;
    }
    let components: Vec<_> = path.components().collect();
    if components.iter().any(|c| matches!(c, Component::ParentDir | Component::CurDir)) {
        return false;
    }
    let normal_count = components.iter().filter(|c| matches!(c, Component::Normal(_))).count();
    if normal_count < 1 {
        return false;
    }
    let norm = path.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
    let unsafe_suffixes = [
        r"\windows", r"\system32", r"\syswow64",
        r"\program files", r"\program files (x86)",
        r"\programdata", r"\users",
        r"\appdata", r"\appdata\local", r"\appdata\roaming",
        r"\windowsapps", r"\desktop", r"\documents", r"\downloads"
    ];
    for suffix in unsafe_suffixes {
        if norm.ends_with(suffix) {
            return false;
        }
    }
    true
}

fn expand_env_vars(path: &str) -> String {
    let mut res = expand_system_tokens(path);
    let vars = [
        ("ProgramFiles", trusted_program_files()),
        ("ProgramFiles(x86)", trusted_program_files_x86()),
        ("ProgramW6432", trusted_program_files()),
        ("ProgramData", trusted_program_data()),
        ("LOCALAPPDATA", trusted_local_app_data()),
    ];
    for (var, val) in &vars {
        if !val.is_empty() {
            for pat in [format!("%{}%", var), format!("%{}%", var.to_lowercase()), format!("%{}%", var.to_uppercase())] {
                if res.contains(&pat) {
                    res = res.replace(&pat, val);
                }
            }
        }
    }
    for var in ["APPDATA", "USERPROFILE"] {
        if let Ok(val) = std::env::var(var) {
            for pat in [format!("%{}%", var), format!("%{}%", var.to_lowercase()), format!("%{}%", var.to_uppercase())] {
                if res.contains(&pat) {
                    res = res.replace(&pat, &val);
                }
            }
        }
    }
    res
}

fn parse_display_icon(raw: &str) -> (String, i32) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (String::new(), 0);
    }
    if let Some(without_prefix) = trimmed.strip_prefix('"') {
        if let Some(end_quote) = without_prefix.find('"') {
            let path = &without_prefix[..end_quote];
            let rest = without_prefix[end_quote + 1..].trim();
            let idx = if let Some(comma_rest) = rest.strip_prefix(',') {
                comma_rest.trim().parse::<i32>().unwrap_or(0)
            } else {
                0
            };
            return (path.to_string(), idx);
        }
    }
    if let Some(comma_pos) = trimmed.rfind(',') {
        let (p, i) = trimmed.split_at(comma_pos);
        if let Ok(idx) = i[1..].trim().parse::<i32>() {
            return (p.trim().trim_matches('"').to_string(), idx);
        }
    }
    (trimmed.trim_matches('"').to_string(), 0)
}

unsafe fn hicon_to_base64_bmp(hicon: windows::Win32::UI::WindowsAndMessaging::HICON) -> Option<String> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{
        GetDC, ReleaseDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
        BI_RGB, DIB_RGB_COLORS, HGDIOBJ, HDC,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO};

    let mut icon_info = ICONINFO::default();
    if GetIconInfo(hicon, &mut icon_info).is_err() {
        return None;
    }

    struct GdiGuard(HGDIOBJ);
    impl Drop for GdiGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                let _ = unsafe { DeleteObject(self.0) };
            }
        }
    }
    let _color_guard = GdiGuard(HGDIOBJ(icon_info.hbmColor.0));
    let _mask_guard = GdiGuard(HGDIOBJ(icon_info.hbmMask.0));

    let hdc = GetDC(HWND::default());
    if hdc.is_invalid() {
        return None;
    }
    struct DcGuard(HDC);
    impl Drop for DcGuard {
        fn drop(&mut self) {
            let _ = unsafe { ReleaseDC(HWND::default(), self.0) };
        }
    }
    let _dc_guard = DcGuard(hdc);

    let target_bmp = if !icon_info.hbmColor.is_invalid() {
        icon_info.hbmColor
    } else {
        icon_info.hbmMask
    };

    let mut bmp_meta = BITMAP::default();
    let obj_ok = GetObjectW(
        HGDIOBJ(target_bmp.0),
        std::mem::size_of::<BITMAP>() as i32,
        Some(&mut bmp_meta as *mut _ as *mut _),
    ) > 0;
    let (width, height) = if obj_ok && bmp_meta.bmWidth > 0 && bmp_meta.bmHeight != 0 {
        let raw_h = if icon_info.hbmColor.is_invalid() {
            (bmp_meta.bmHeight.abs() / 2).max(1)
        } else {
            bmp_meta.bmHeight.abs()
        };
        (bmp_meta.bmWidth.clamp(16, 256), raw_h.clamp(16, 256))
    } else {
        (32i32, 32i32)
    };
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: (width * height * 4) as u32,
            ..Default::default()
        },
        bmiColors: [windows::Win32::Graphics::Gdi::RGBQUAD::default()],
    };

    let mut pixels = vec![0u8; (width * height * 4) as usize];

    let lines = GetDIBits(
        hdc,
        target_bmp,
        0,
        height as u32,
        Some(pixels.as_mut_ptr() as *mut _),
        &mut bmi,
        DIB_RGB_COLORS,
    );

    if lines == 0 {
        return None;
    }

    let mut has_alpha = false;
    for chunk in pixels.as_chunks::<4>().0 {
        if chunk[3] != 0 {
            has_alpha = true;
            break;
        }
    }

    if !has_alpha && !icon_info.hbmMask.is_invalid() && !icon_info.hbmColor.is_invalid() {
        let mut mask_bmi = bmi;
        let mut mask_pixels = vec![0u8; (width * height * 4) as usize];
        if GetDIBits(
            hdc,
            icon_info.hbmMask,
            0,
            height as u32,
            Some(mask_pixels.as_mut_ptr() as *mut _),
            &mut mask_bmi,
            DIB_RGB_COLORS,
        ) > 0 {
            for (p, m) in pixels.as_chunks_mut::<4>().0.iter_mut().zip(mask_pixels.as_chunks::<4>().0) {
                let is_transparent = m[0] > 0 || m[1] > 0 || m[2] > 0;
                p[3] = if is_transparent { 0 } else { 255 };
            }
        } else {
            for chunk in pixels.as_chunks_mut::<4>().0 {
                chunk[3] = 255;
            }
        }
    } else if !has_alpha {
        for chunk in pixels.as_chunks_mut::<4>().0 {
            chunk[3] = 255;
        }
    }

    let file_header_size = 14usize;
    let info_header_size = 40usize;
    let data_offset = file_header_size + info_header_size;
    let total_size = data_offset + pixels.len();

    let mut bmp_data = Vec::with_capacity(total_size);
    bmp_data.extend_from_slice(b"BM");
    bmp_data.extend_from_slice(&(total_size as u32).to_le_bytes());
    bmp_data.extend_from_slice(&0u16.to_le_bytes());
    bmp_data.extend_from_slice(&0u16.to_le_bytes());
    bmp_data.extend_from_slice(&(data_offset as u32).to_le_bytes());

    bmp_data.extend_from_slice(&(40u32).to_le_bytes());
    bmp_data.extend_from_slice(&(width).to_le_bytes());
    bmp_data.extend_from_slice(&(height).to_le_bytes());
    bmp_data.extend_from_slice(&(1u16).to_le_bytes());
    bmp_data.extend_from_slice(&(32u16).to_le_bytes());
    bmp_data.extend_from_slice(&(0u32).to_le_bytes());
    bmp_data.extend_from_slice(&(pixels.len() as u32).to_le_bytes());
    bmp_data.extend_from_slice(&(0u32).to_le_bytes());
    bmp_data.extend_from_slice(&(0u32).to_le_bytes());
    bmp_data.extend_from_slice(&(0u32).to_le_bytes());
    bmp_data.extend_from_slice(&(0u32).to_le_bytes());

    bmp_data.extend_from_slice(&pixels);

    let b64 = base64_encode(&bmp_data);
    Some(format!("data:image/bmp;base64,{}", b64))
}

fn extract_win32_icon(display_icon: &str, install_loc: &str, uninstall_str: &str, app_name: &str) -> Option<String> {
    use windows::Win32::UI::Shell::{ExtractIconExW, SHGetFileInfoW, SHGFI_ICON, SHGFI_LARGEICON, SHFILEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::DestroyIcon;
    use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
    use windows::core::PCWSTR;

    let get_hicon_from_path = |path_str: &str, index: i32| -> Option<windows::Win32::UI::WindowsAndMessaging::HICON> {
        let p = std::path::Path::new(path_str);
        if !p.exists() {
            return None;
        }

        let wpath: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
        let mut large_icon = windows::Win32::UI::WindowsAndMessaging::HICON::default();
        let mut small_icon = windows::Win32::UI::WindowsAndMessaging::HICON::default();

        let count = unsafe {
            ExtractIconExW(
                PCWSTR(wpath.as_ptr()),
                index,
                Some(&mut large_icon),
                Some(&mut small_icon),
                1,
            )
        };

        if count > 0 && !large_icon.is_invalid() {
            if !small_icon.is_invalid() {
                let _ = unsafe { DestroyIcon(small_icon) };
            }
            return Some(large_icon);
        } else if count > 0 && !small_icon.is_invalid() {
            return Some(small_icon);
        }

        let mut shfi = SHFILEINFOW::default();
        let res = unsafe {
            SHGetFileInfoW(
                PCWSTR(wpath.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(0),
                Some(&mut shfi),
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON,
            )
        };

        if res != 0 && !shfi.hIcon.is_invalid() {
            return Some(shfi.hIcon);
        }

        None
    };

    let try_read_image_file = |path_str: &str| -> Option<String> {
        let p = std::path::Path::new(path_str);
        if p.is_file() {
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
            if ext == "ico" || ext == "png" || ext == "bmp" {
                if let Ok(bytes) = std::fs::read(p) {
                    if !bytes.is_empty() && bytes.len() < 2_000_000 {
                        let mime = if ext == "ico" {
                            "image/x-icon"
                        } else if ext == "png" {
                            "image/png"
                        } else {
                            "image/bmp"
                        };
                        return Some(format!("data:{};base64,{}", mime, base64_encode(&bytes)));
                    }
                }
            }
        }
        None
    };

    // 1. Try DisplayIcon
    if !display_icon.trim().is_empty() {
        let (raw_path, icon_idx) = parse_display_icon(display_icon);
        let path = expand_env_vars(&raw_path);
        if !path.is_empty() {
            if let Some(data_url) = try_read_image_file(&path) {
                return Some(data_url);
            }
            if let Some(hicon) = get_hicon_from_path(&path, icon_idx) {
                let res = unsafe { hicon_to_base64_bmp(hicon) };
                let _ = unsafe { DestroyIcon(hicon) };
                if res.is_some() {
                    return res;
                }
            }
        }
    }

    // 2. Try InstallLocation (find main .exe)
    if !install_loc.trim().is_empty() {
        let loc_path = expand_env_vars(install_loc.trim().trim_matches('"'));
        let dir = std::path::Path::new(&loc_path);
        if dir.is_dir() {
            let clean_name: String = app_name.chars().filter(|c| c.is_alphanumeric() || *c == ' ' || *c == '-' || *c == '_').collect();
            let candidate = dir.join(format!("{}.exe", clean_name.trim()));
            if candidate.is_file() {
                if let Some(hicon) = get_hicon_from_path(&candidate.to_string_lossy(), 0) {
                    let res = unsafe { hicon_to_base64_bmp(hicon) };
                    let _ = unsafe { DestroyIcon(hicon) };
                    if res.is_some() {
                        return res;
                    }
                }
            }

            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.filter_map(|e| e.ok()) {
                    let p = entry.path();
                    if p.is_file() {
                        if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
                            if ext.eq_ignore_ascii_case("exe") {
                                let fname = p.file_name().and_then(|f| f.to_str()).unwrap_or("").to_lowercase();
                                if !fname.contains("unins") && !fname.contains("setup") && !fname.contains("update") && !fname.contains("crash") {
                                    if let Some(hicon) = get_hicon_from_path(&p.to_string_lossy(), 0) {
                                        let res = unsafe { hicon_to_base64_bmp(hicon) };
                                        let _ = unsafe { DestroyIcon(hicon) };
                                        if res.is_some() {
                                            return res;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 3. Try UninstallString (extract first .exe path)
    if !uninstall_str.trim().is_empty() {
        let (raw_path, _) = parse_display_icon(uninstall_str);
        let path = expand_env_vars(&raw_path);
        if !path.is_empty() && path.to_lowercase().ends_with(".exe") && !path.to_lowercase().contains("msiexec") {
            if let Some(hicon) = get_hicon_from_path(&path, 0) {
                let res = unsafe { hicon_to_base64_bmp(hicon) };
                let _ = unsafe { DestroyIcon(hicon) };
                if res.is_some() {
                    return res;
                }
            }
        }
    }

    None
}

fn extract_uwp_icon(install_loc: &str) -> Option<String> {
    if install_loc.trim().is_empty() {
        return None;
    }
    let base_dir = std::path::Path::new(install_loc.trim());
    if !base_dir.is_dir() {
        return None;
    }

    let read_png_as_b64 = |p: &std::path::Path| -> Option<String> {
        if p.is_file() {
            if let Ok(bytes) = std::fs::read(p) {
                if !bytes.is_empty() && bytes.len() < 1_500_000 {
                    return Some(format!("data:image/png;base64,{}", base64_encode(&bytes)));
                }
            }
        }
        None
    };

    // 1. Try reading AppxManifest.xml to find exact Logo path
    let manifest_path = base_dir.join("AppxManifest.xml");
    if manifest_path.is_file() {
        if let Ok(content) = std::fs::read_to_string(&manifest_path) {
            let mut logo_rel_paths = Vec::new();
            for pattern in &["Square44x44Logo=\"", "Square150x150Logo=\"", "<Logo>"] {
                if let Some(idx) = content.find(pattern) {
                    let start = idx + pattern.len();
                    let end_char = if pattern.ends_with('"') { '"' } else { '<' };
                    if let Some(end) = content[start..].find(end_char) {
                        let path_sub = &content[start..start + end];
                        if !path_sub.trim().is_empty() {
                            logo_rel_paths.push(path_sub.trim().to_string());
                        }
                    }
                }
            }

            for rel in logo_rel_paths {
                let candidate = base_dir.join(&rel);
                if let Some(b64) = read_png_as_b64(&candidate) {
                    return Some(b64);
                }

                let rel_path = std::path::Path::new(&rel);
                let parent = rel_path.parent().map(|p| base_dir.join(p)).unwrap_or_else(|| base_dir.to_path_buf());
                let stem = rel_path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                if !stem.is_empty() && parent.is_dir() {
                    if let Ok(entries) = std::fs::read_dir(&parent) {
                        for entry in entries.filter_map(|e| e.ok()) {
                            let p = entry.path();
                            if p.is_file() {
                                let fname = p.file_name().and_then(|f| f.to_str()).unwrap_or("");
                                if fname.starts_with(stem) && fname.ends_with(".png") {
                                    if let Some(b64) = read_png_as_b64(&p) {
                                        return Some(b64);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. Scan Assets or images folder
    let search_dirs = [base_dir.join("Assets"), base_dir.join("images"), base_dir.to_path_buf()];
    for dir in &search_dirs {
        if dir.is_dir() {
            if let Ok(entries) = std::fs::read_dir(dir) {
                let mut best_match: Option<std::path::PathBuf> = None;
                for entry in entries.filter_map(|e| e.ok()) {
                    let p = entry.path();
                    if p.is_file() {
                        let fname = p.file_name().and_then(|f| f.to_str()).unwrap_or("").to_lowercase();
                        if fname.ends_with(".png") {
                            if fname.contains("44x44") || fname.contains("applist") {
                                return read_png_as_b64(&p);
                            } else if (fname.contains("logo") || fname.contains("square")) && best_match.is_none() {
                                best_match = Some(p);
                            }
                        }
                    }
                }
                if let Some(bm) = best_match {
                    if let Some(b64) = read_png_as_b64(&bm) {
                        return Some(b64);
                    }
                }
            }
        }
    }

    None
}

#[command]
async fn get_installed_software(category: String, lang: String) -> Result<Vec<InstalledSoftwareItem>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut items = Vec::new();
        let cat = category.to_lowercase();

        // 1. WIN32 REGISTRY SCAN (Clean-Room implementation of BCU registry sweep)
        if cat == "all" || cat == "win32" {
            let roots = [
                (winreg::enums::HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
                (winreg::enums::HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
                (winreg::enums::HKEY_CURRENT_USER, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
            ];

            let mut seen_apps = std::collections::HashSet::new();

            for (hive, path) in roots {
                let root_key = winreg::RegKey::predef(hive);
                let uninstall_key = match root_key.open_subkey(path) {
                    Ok(k) => k,
                    Err(_) => continue,
                };

                for subkey_name in uninstall_key.enum_keys().filter_map(|x| x.ok()) {
                    let subkey = match uninstall_key.open_subkey(&subkey_name) {
                        Ok(k) => k,
                        Err(_) => continue,
                    };

                    // Check SystemComponent (Filter out internal Windows dependencies)
                    if let Ok(sys_comp) = subkey.get_value::<u32, _>("SystemComponent") {
                        if sys_comp == 1 {
                            continue;
                        }
                    }

                    // Check ParentKeyName (Filter out sub-patches)
                    if let Ok(parent) = subkey.get_value::<String, _>("ParentKeyName") {
                        if !parent.trim().is_empty() {
                            continue;
                        }
                    }

                    // DisplayName is mandatory
                    let display_name: String = match subkey.get_value("DisplayName") {
                        Ok(s) => s,
                        Err(_) => continue,
                    };
                    let name = display_name.trim().to_string();
                    if name.is_empty() {
                        continue;
                    }

                    let uninstall_str: String = subkey.get_value::<String, _>("UninstallString").unwrap_or_default();
                    let quiet_uninstall_str: Option<String> = subkey.get_value::<String, _>("QuietUninstallString").ok().filter(|s: &String| !s.trim().is_empty());
                    let is_msi = subkey.get_value::<u32, _>("WindowsInstaller").map(|v| v == 1).unwrap_or(false)
                        || uninstall_str.to_lowercase().contains("msiexec");

                    if uninstall_str.trim().is_empty() && !is_msi {
                        continue;
                    }

                    let uninstall_str = if uninstall_str.trim().is_empty() && is_msi {
                        format!("MsiExec.exe /X {}", subkey_name)
                    } else {
                        uninstall_str
                    };

                    let publisher: String = subkey.get_value::<String, _>("Publisher").unwrap_or_default().trim().to_string();
                    let version: String = subkey.get_value::<String, _>("DisplayVersion").unwrap_or_default().trim().to_string();
                    let install_date_raw: String = subkey.get_value::<String, _>("InstallDate").unwrap_or_default().trim().to_string();
                    let install_location: String = subkey.get_value::<String, _>("InstallLocation").unwrap_or_default().trim().to_string();

                    let size_kb: u32 = subkey.get_value::<u32, _>("EstimatedSize").unwrap_or(0);
                    let mut size_mb = if size_kb > 0 { ((size_kb as f64) / 1024.0 * 10.0).round() / 10.0 } else { 0.0 };

                    let display_icon: String = subkey.get_value::<String, _>("DisplayIcon").unwrap_or_default();

                    let resolve_app_dir = |p: &std::path::Path| -> Option<std::path::PathBuf> {
                        let parent = if p.is_file() { p.parent()? } else { p };
                        let mut app_dir = parent.to_path_buf();
                        if let Some(name) = app_dir.file_name().and_then(|f| f.to_str()) {
                            let n_lower = name.to_lowercase();
                            if matches!(n_lower.as_str(), "bin" | "app" | "x64" | "x86" | "win64" | "release" | "uninstall") {
                                if let Some(grandparent) = app_dir.parent() {
                                    if is_safe_app_dir(grandparent) {
                                        app_dir = grandparent.to_path_buf();
                                    }
                                }
                            }
                        }
                        if is_safe_app_dir(&app_dir) {
                            Some(app_dir)
                        } else {
                            None
                        }
                    };

                    // Fallback: If size_mb is 0, estimate from InstallLocation, DisplayIcon, or UninstallString
                    if size_mb <= 0.0 {
                        let loc_p = std::path::Path::new(&install_location);
                        if !install_location.trim().is_empty() && is_safe_app_dir(loc_p) {
                            size_mb = get_folder_size_mb(loc_p);
                        } else if !display_icon.trim().is_empty() {
                            let (raw_p, _) = parse_display_icon(&display_icon);
                            let exp_p = expand_env_vars(&raw_p);
                            if let Some(app_dir) = resolve_app_dir(std::path::Path::new(&exp_p)) {
                                size_mb = get_folder_size_mb(&app_dir);
                            }
                        }
                        if size_mb <= 0.0 && !uninstall_str.trim().is_empty() {
                            let (_, _, uninst_parent) = parse_command_line(&uninstall_str);
                            if let Some(parent) = uninst_parent {
                                if let Some(app_dir) = resolve_app_dir(&parent) {
                                    size_mb = get_folder_size_mb(&app_dir);
                                }
                            }
                        }
                    }

                    // Fallback: If install_date is empty, read directory or file creation time
                    let mut install_date = if install_date_raw.len() == 8 && install_date_raw.chars().all(|c| c.is_ascii_digit()) {
                        format!("{}-{}-{}", &install_date_raw[0..4], &install_date_raw[4..6], &install_date_raw[6..8])
                    } else {
                        install_date_raw
                    };

                    if install_date.trim().is_empty() {
                        let loc_p = std::path::Path::new(&install_location);
                        if !install_location.trim().is_empty() && loc_p.exists() {
                            if let Ok(meta) = std::fs::metadata(loc_p) {
                                if let Ok(time) = meta.created().or_else(|_| meta.modified()) {
                                    if let Ok(dur) = time.duration_since(std::time::UNIX_EPOCH) {
                                        install_date = unix_secs_to_date_string(dur.as_secs());
                                    }
                                }
                            }
                        } else if !display_icon.trim().is_empty() {
                            let (raw_p, _) = parse_display_icon(&display_icon);
                            let exp_p = expand_env_vars(&raw_p);
                            let path_obj = std::path::Path::new(&exp_p);
                            if path_obj.exists() {
                                if let Ok(meta) = std::fs::metadata(path_obj) {
                                    if let Ok(time) = meta.created().or_else(|_| meta.modified()) {
                                        if let Ok(dur) = time.duration_since(std::time::UNIX_EPOCH) {
                                            install_date = unix_secs_to_date_string(dur.as_secs());
                                        }
                                    }
                                }
                            }
                        }
                        if install_date.trim().is_empty() && !uninstall_str.trim().is_empty() {
                            let (uninst_exe, _, uninst_parent) = parse_command_line(&uninstall_str);
                            let uninst_p = std::path::Path::new(&uninst_exe);
                            if uninst_p.exists() {
                                if let Ok(meta) = std::fs::metadata(uninst_p) {
                                    if let Ok(time) = meta.created().or_else(|_| meta.modified()) {
                                        if let Ok(dur) = time.duration_since(std::time::UNIX_EPOCH) {
                                            install_date = unix_secs_to_date_string(dur.as_secs());
                                        }
                                    }
                                }
                            } else if let Some(parent) = uninst_parent {
                                if parent.exists() {
                                    if let Ok(meta) = std::fs::metadata(&parent) {
                                        if let Ok(time) = meta.created().or_else(|_| meta.modified()) {
                                            if let Ok(dur) = time.duration_since(std::time::UNIX_EPOCH) {
                                                install_date = unix_secs_to_date_string(dur.as_secs());
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    let dedup_key = format!("{}|{}", name.to_lowercase(), version.to_lowercase());
                    if !seen_apps.insert(dedup_key) {
                        continue;
                    }

                    let icon = extract_win32_icon(&display_icon, &install_location, &uninstall_str, &name);

                    items.push(InstalledSoftwareItem {
                        id: subkey_name,
                        name,
                        publisher,
                        version,
                        install_date,
                        size_mb,
                        category: "win32".to_string(),
                        install_location,
                        uninstall_string: if uninstall_str.is_empty() { None } else { Some(uninstall_str) },
                        quiet_uninstall_string: quiet_uninstall_str,
                        is_msi,
                        icon,
                    });
                }
            }

            items.sort_by_key(|a| a.name.to_lowercase());
        }

        // 2. UWP SCAN (Friendly localized names + System App exclusion + AppxManifest parsing)
        if cat == "all" || cat == "uwp" {
            let ps_script = r#"
                [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new();
                $startMap = @{};
                Get-StartApps -ErrorAction SilentlyContinue | Where-Object { $_.AppID -like "*!*" } | ForEach-Object {
                    $family = $_.AppID.Split('!')[0].Trim();
                    if ($family -and -not $startMap.ContainsKey($family)) {
                        $startMap[$family] = $_.Name.Trim();
                    }
                };

                $pkgs = Get-AppxPackage -ErrorAction SilentlyContinue | Where-Object {
                    -not $_.IsFramework -and
                    -not $_.IsResourcePackage -and
                    -not $_.NonRemovable -and
                    ($_.InstallLocation -notlike "*\SystemApps*") -and
                    ($_.SignatureKind -ne 'System')
                };

                $results = @();
                foreach ($p in $pkgs) {
                    $friendlyName = "";
                    if ($p.PackageFamilyName -and $startMap.ContainsKey($p.PackageFamilyName)) {
                        $friendlyName = $startMap[$p.PackageFamilyName];
                    }
                    
                    $cleanPub = "";
                    if ($p.InstallLocation -and (Test-Path (Join-Path $p.InstallLocation "AppxManifest.xml"))) {
                        try {
                            [xml]$m = Get-Content (Join-Path $p.InstallLocation "AppxManifest.xml") -Raw;
                            if (-not $friendlyName -or $friendlyName -like "ms-resource:*") {
                                $d = $m.Package.Properties.DisplayName;
                                if ($d -and $d -notlike "ms-resource:*") {
                                    $friendlyName = $d;
                                }
                            }
                            $pub = $m.Package.Properties.PublisherDisplayName;
                            if ($pub) {
                                $cleanPub = $pub;
                            }
                        } catch {}
                    }

                    if (-not $friendlyName) {
                        $raw = $p.Name;
                        if ($raw.Contains('.')) {
                            $parts = $raw.Split('.');
                            $friendlyName = $parts[$parts.Length - 1];
                        } else {
                            $friendlyName = $raw;
                        }
                    }

                    if (-not $cleanPub) {
                        $cleanPub = $p.Publisher;
                        if ($cleanPub -like "CN=*") {
                            $cleanPub = ($cleanPub -replace '^CN=', '').Split(',')[0];
                        }
                    }

                    $results += [PSCustomObject]@{
                        Name = $friendlyName;
                        PackageFullName = $p.PackageFullName;
                        Publisher = $cleanPub;
                        Version = $p.Version;
                        InstallLocation = $p.InstallLocation;
                    };
                }
                $results | ConvertTo-Json -Compress
            "#;
            if let Ok(output) = Command::new("powershell")
                .args(["-NoProfile", "-Command", ps_script])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
            {
                if output.status.success() {
                    let out_str = String::from_utf8_lossy(&output.stdout);
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&out_str) {
                        let array = if val.is_array() {
                            val.as_array().cloned().unwrap_or_default()
                        } else if val.is_object() {
                            vec![val]
                        } else {
                            vec![]
                        };

                        for obj in array {
                            let name = obj.get("Name").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                            let full_name = obj.get("PackageFullName").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                            let pub_str = obj.get("Publisher").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                            let ver = obj.get("Version").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                            let loc = obj.get("InstallLocation").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();

                            if name.is_empty() || full_name.is_empty() {
                                continue;
                            }

                            let clean_pub = if let Some(stripped) = pub_str.strip_prefix("CN=") {
                                stripped.split(',').next().unwrap_or(&pub_str).to_string()
                            } else {
                                pub_str
                            };

                            let (uwp_date, uwp_size) = if !loc.is_empty() && std::path::Path::new(&loc).exists() {
                                let p = std::path::Path::new(&loc);
                                let d = std::fs::metadata(p).ok()
                                    .and_then(|m| m.created().or_else(|_| m.modified()).ok())
                                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                                    .map(|dur| unix_secs_to_date_string(dur.as_secs()))
                                    .unwrap_or_default();
                                let sz = if is_safe_app_dir(p) { get_folder_size_mb(p) } else { 0.0 };
                                (d, sz)
                            } else {
                                (String::new(), 0.0)
                            };

                            let icon = extract_uwp_icon(&loc);

                            items.push(InstalledSoftwareItem {
                                id: full_name,
                                name,
                                publisher: clean_pub,
                                version: ver,
                                install_date: uwp_date,
                                size_mb: uwp_size,
                                category: "uwp".to_string(),
                                install_location: loc,
                                uninstall_string: None,
                                quiet_uninstall_string: None,
                                is_msi: false,
                                icon,
                            });
                        }
                    }
                }
            }
        }

        // 3. UPDATES (KB) SCAN
        if cat == "all" || cat == "updates" {
            let ps_script = r#"
                [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new();
                Get-HotFix -ErrorAction SilentlyContinue |
                Select-Object HotFixID, Description, @{Name="InstalledOn"; Expression={ if ($_.InstalledOn) { ([datetime]$_.InstalledOn).ToString("yyyy-MM-dd") } else { "" } }} |
                ConvertTo-Json -Compress
            "#;
            if let Ok(output) = Command::new("powershell")
                .args(["-NoProfile", "-Command", ps_script])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
            {
                if output.status.success() {
                    let out_str = String::from_utf8_lossy(&output.stdout);
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&out_str) {
                        let array = if val.is_array() {
                            val.as_array().cloned().unwrap_or_default()
                        } else if val.is_object() {
                            vec![val]
                        } else {
                            vec![]
                        };

                        for obj in array {
                            let kb_id = obj.get("HotFixID").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                            let desc = obj.get("Description").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                            let date = obj.get("InstalledOn").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();

                            if kb_id.is_empty() {
                                continue;
                            }

                            let clean_date = date.split(' ').next().unwrap_or(&date).to_string();

                            items.push(InstalledSoftwareItem {
                                id: kb_id.clone(),
                                name: format!("Windows Update ({})", kb_id),
                                publisher: "Microsoft Corporation".to_string(),
                                version: desc,
                                install_date: clean_date,
                                size_mb: 0.0,
                                category: "update".to_string(),
                                install_location: "".to_string(),
                                uninstall_string: None,
                                quiet_uninstall_string: None,
                                is_msi: false,
                                icon: None,
                            });
                        }
                    }
                }
            }
        }

        let _ = lang;
        Ok(items)
    }).await.map_err(|e| e.to_string())?
}

fn extract_target_from_lnk_bytes(bytes: &[u8]) -> Option<String> {
    // 1. Try ASCII scan
    let mut i = 0;
    while i + 3 < bytes.len() {
        if bytes[i].is_ascii_alphabetic() && bytes[i + 1] == b':' && bytes[i + 2] == b'\\' {
            let start = i;
            let mut end = start + 3;
            while end < bytes.len() && bytes[end] >= 32 && bytes[end] <= 126 && bytes[end] != b'"' && bytes[end] != b'<' && bytes[end] != b'>' && bytes[end] != b'|' {
                end += 1;
            }
            if let Ok(s) = std::str::from_utf8(&bytes[start..end]) {
                if s.to_lowercase().ends_with(".exe") {
                    return Some(s.to_string());
                }
            }
        }
        i += 1;
    }

    // 2. Try UTF-16LE scan
    let mut i = 0;
    while i + 5 < bytes.len() {
        if bytes[i].is_ascii_alphabetic() && bytes[i + 1] == 0 && bytes[i + 2] == b':' && bytes[i + 3] == 0 && bytes[i + 4] == b'\\' && bytes[i + 5] == 0 {
            let mut end = i;
            let mut u16_chars = Vec::new();
            while end + 1 < bytes.len() {
                let code = u16::from_le_bytes([bytes[end], bytes[end + 1]]);
                if code == 0 || code < 32 || code == b'"' as u16 || code == b'<' as u16 || code == b'>' as u16 || code == b'|' as u16 {
                    break;
                }
                u16_chars.push(code);
                end += 2;
            }
            if let Ok(s) = String::from_utf16(&u16_chars) {
                if s.to_lowercase().ends_with(".exe") {
                    return Some(s);
                }
            }
        }
        i += 1;
    }

    None
}

fn resolve_lnk_target_com(lnk_path: &Path) -> Option<String> {
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED, STGM_READ,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink, SLGP_RAWPATH};
    use windows::core::{Interface, HSTRING};

    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let should_uninit = hr.is_ok();
        let _guard = ComGuard(should_uninit);

        let shell_link: IShellLinkW =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = shell_link.cast().ok()?;
        let path_w = HSTRING::from(lnk_path.as_os_str());
        persist.Load(&path_w, STGM_READ).ok()?;

        let mut buf = [0u16; 1024];
        if shell_link
            .GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)
            .is_err()
        {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let raw = String::from_utf16_lossy(&buf[..end]).trim().to_string();
        if raw.is_empty() {
            None
        } else {
            Some(expand_env_vars(&raw))
        }
    }
}

fn resolve_lnk_target(lnk_path: &Path) -> Option<String> {
    if let Some(target) = resolve_lnk_target_com(lnk_path) {
        return Some(target);
    }
    std::fs::read(lnk_path)
        .ok()
        .and_then(|bytes| extract_target_from_lnk_bytes(&bytes))
}

fn target_drive_is_fixed(target: &str) -> bool {
    let b = target.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        let drv = format!("{}:", (b[0] as char).to_ascii_uppercase());
        return matches!(drive_type(&drv), Some(3)); // DRIVE_FIXED
    }
    false
}

fn known_public_desktop_dir() -> Option<std::path::PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_PublicDesktop, SHGetKnownFolderPath, KNOWN_FOLDER_FLAG};

    unsafe {
        let pwstr = SHGetKnownFolderPath(&FOLDERID_PublicDesktop, KNOWN_FOLDER_FLAG(0), None).ok()?;
        let res = pwstr.to_string().ok().filter(|s| !s.trim().is_empty());
        CoTaskMemFree(Some(pwstr.0 as *const _));
        res.map(std::path::PathBuf::from)
    }
}

fn get_all_shortcut_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs = Vec::new();
    let push_if_dir = |list: &mut Vec<std::path::PathBuf>, p: std::path::PathBuf| {
        if p.is_dir() && !list.contains(&p) {
            list.push(p);
        }
    };

    if let Some(profile) = real_user_profile_dir() {
        let p = Path::new(&profile);
        push_if_dir(
            &mut dirs,
            p.join(r"AppData\Roaming\Microsoft\Windows\Start Menu\Programs"),
        );
        push_if_dir(&mut dirs, p.join("Desktop"));
        push_if_dir(&mut dirs, p.join(r"Documents\Start Menu\Programs"));
    }

    let progdata = trusted_program_data();
    if !progdata.is_empty() {
        push_if_dir(
            &mut dirs,
            Path::new(&progdata).join(r"Microsoft\Windows\Start Menu\Programs"),
        );
    }

    if let Some(pub_desk) = known_public_desktop_dir() {
        push_if_dir(&mut dirs, pub_desk);
    } else {
        let sys_drive = system_drive();
        if !sys_drive.is_empty() {
            push_if_dir(
                &mut dirs,
                std::path::PathBuf::from(format!(r"{}\Users\Public\Desktop", sys_drive)),
            );
        }
    }

    dirs
}

fn cleanup_software_leftovers(name: &str, install_location: &str) -> usize {
    let clean_name = name.trim().to_lowercase();
    let clean_loc = install_location.trim().trim_matches('"').to_lowercase();
    let mut cleaned_count = 0;

    let search_dirs = get_all_shortcut_dirs();
    for base in &search_dirs {
        if !base.is_dir() {
            continue;
        }
        for entry in walkdir::WalkDir::new(base).into_iter().filter_map(|e| e.ok()) {
            let p = entry.path();
            if p.is_file() {
                let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
                if ext == "lnk" || ext == "url" {
                    let fname = p.file_stem().and_then(|f| f.to_str()).unwrap_or("").to_lowercase();
                    let parent_name = p.parent().and_then(|pr| pr.file_name()).and_then(|f| f.to_str()).unwrap_or("").to_lowercase();

                    let mut should_delete = false;
                    if let Some(target) = resolve_lnk_target(p) {
                        let t_lower = target.to_lowercase();
                        let target_exists = std::path::Path::new(&target).exists();

                        if (!clean_loc.is_empty() && t_lower.starts_with(&clean_loc))
                            || (target_drive_is_fixed(&target) && !target_exists && (fname.contains(&clean_name) || parent_name.contains(&clean_name)))
                        {
                            should_delete = true;
                        }
                    } else if !clean_name.is_empty()
                            && (fname.contains(&clean_name) || parent_name.contains(&clean_name))
                            && !clean_loc.is_empty()
                        && !std::path::Path::new(&clean_loc).exists()
                    {
                        should_delete = true;
                    }

                    if should_delete && std::fs::remove_file(p).is_ok() {
                        cleaned_count += 1;
                        if let Some(parent) = p.parent() {
                            if parent != base {
                                let _ = std::fs::remove_dir(parent);
                            }
                        }
                    }
                }
            }
        }
    }

    if !clean_loc.is_empty() {
        let loc_path = std::path::Path::new(&clean_loc);
        let normal_count = loc_path.components().filter(|c| matches!(c, std::path::Component::Normal(_))).count();
        if normal_count >= 2 && is_safe_app_dir(loc_path) {
            let mut has_exe = false;
            for entry in walkdir::WalkDir::new(loc_path).into_iter().filter_map(|e| e.ok()) {
                if entry.path().is_file() {
                    if let Some(ext) = entry.path().extension().and_then(|e| e.to_str()) {
                        if ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("dll") {
                            has_exe = true;
                            break;
                        }
                    }
                }
            }
            if !has_exe {
                let _ = std::fs::remove_dir_all(loc_path);
                cleaned_count += 1;
            }
        }
    }

    cleaned_count
}

#[command]
async fn clean_broken_shortcuts(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut cleaned = 0;
        let search_dirs = get_all_shortcut_dirs();

        for base in &search_dirs {
            if !base.is_dir() {
                continue;
            }
            for entry in walkdir::WalkDir::new(base).into_iter().filter_map(|e| e.ok()) {
                let p = entry.path();
                if p.is_file() {
                    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
                    if ext == "lnk" {
                        if let Some(target) = resolve_lnk_target(p) {
                            if target.to_ascii_lowercase().ends_with(".exe")
                                && target_drive_is_fixed(&target)
                                && !std::path::Path::new(&target).exists()
                                && std::fs::remove_file(p).is_ok()
                            {
                                cleaned += 1;
                                if let Some(parent) = p.parent() {
                                    if parent != base {
                                        let _ = std::fs::remove_dir(parent);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        Ok(tr(
            &lang,
            &format!("Очищено битых ярлыков и хвостов: {}", cleaned),
            &format!("Очищено битих ярликів і хвостів: {}", cleaned),
            &format!("Cleaned broken shortcuts and leftovers: {}", cleaned),
        ))
    }).await.map_err(|e| e.to_string())?
}

fn parse_command_line(cmd: &str) -> (String, Vec<String>, Option<std::path::PathBuf>) {
    let expanded = expand_env_vars(cmd.trim());
    let trimmed = expanded.trim();
    if trimmed.is_empty() {
        return (String::new(), Vec::new(), None);
    }

    let mut exe = String::new();
    let mut args = Vec::new();

    if let Some(without_quote) = trimmed.strip_prefix('"') {
        if let Some(end_idx) = without_quote.find('"') {
            exe = without_quote[..end_idx].to_string();
            let remainder = without_quote[end_idx + 1..].trim();
            if !remainder.is_empty() {
                args = remainder.split_whitespace().map(|s| s.to_string()).collect();
            }
        } else {
            exe = trimmed.trim_matches('"').to_string();
        }
    } else {
        let lower = trimmed.to_ascii_lowercase();
        let mut matched_split: Option<usize> = None;
        for (idx, ch) in trimmed.char_indices() {
            if ch.is_whitespace() {
                let candidate = trimmed[..idx].trim();
                let cand_lower = candidate.to_ascii_lowercase();
                if Path::new(candidate).is_file()
                    || cand_lower.ends_with(".exe")
                    || cand_lower.ends_with(".msi")
                    || cand_lower.ends_with(".bat")
                    || cand_lower.ends_with(".cmd")
                {
                    matched_split = Some(idx);
                    if Path::new(candidate).is_file() {
                        break;
                    }
                }
            }
        }
        if let Some(split_at) = matched_split {
            exe = trimmed[..split_at].trim().to_string();
            let rest = trimmed[split_at..].trim();
            if !rest.is_empty() {
                args = rest.split_whitespace().map(|s| s.to_string()).collect();
            }
        } else if Path::new(trimmed).is_file()
            || lower.ends_with(".exe")
            || lower.ends_with(".msi")
            || lower.ends_with(".bat")
            || lower.ends_with(".cmd")
        {
            exe = trimmed.to_string();
        } else {
            let parts: Vec<&str> = trimmed.split_whitespace().collect();
            if !parts.is_empty() {
                exe = parts[0].to_string();
                args = parts[1..].iter().map(|s| s.to_string()).collect();
            }
        }
    }

    let parent_dir = std::path::Path::new(&exe).parent().map(|p| p.to_path_buf());
    (exe, args, parent_dir)
}

#[command]
async fn uninstall_software(
    app: tauri::AppHandle,
    category: String,
    id: String,
    name: Option<String>,
    install_location: Option<String>,
    uninstall_string: Option<String>,
    lang: String
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cat = category.to_lowercase();
        if cat == "win32" {
            let clean_id = id.trim().to_string();
            if clean_id.is_empty() {
                return Err(tr(&lang, "Не указан идентификатор программы.", "Не вказано ідентифікатор програми.", "Program identifier is missing."));
            }
            let raw_cmd = uninstall_string.ok_or_else(|| {
                tr(&lang, "Строка деинсталляции для этой программы не найдена.", "Рядок деінсталяції для цієї програми не знайдено.", "Uninstall string for this program was not found.")
            })?;

            // Expand %ENV% vars and normalize MSI /I switch on token boundaries only
            let mut final_cmd = expand_env_vars(&raw_cmd).trim().to_string();
            if final_cmd.to_ascii_lowercase().contains("msiexec") {
                static RE_I: OnceLock<Regex> = OnceLock::new();
                static RE_X: OnceLock<Regex> = OnceLock::new();
                let re_i = RE_I.get_or_init(|| Regex::new(r"(?i)(^|\s)/[Ii]($|\s)").unwrap());
                let re_x = RE_X.get_or_init(|| Regex::new(r"(?i)(^|\s)/[Xx]($|\s)").unwrap());
                if re_i.is_match(&final_cmd) {
                    final_cmd = re_i.replace(&final_cmd, "${1}/x${2}").to_string();
                } else if !re_x.is_match(&final_cmd) {
                    final_cmd.push_str(" /x");
                }
            }

            let clean_install_loc = install_location
                .as_deref()
                .map(|l| expand_env_vars(l).trim().trim_matches('"').to_string())
                .unwrap_or_default();

            let (uninst_exe, _, uninst_parent) = parse_command_line(&final_cmd);

            // Check if this is an orphaned entry whose uninstaller and files are completely missing from disk
            let exe_exists = !uninst_exe.is_empty() && std::path::Path::new(&uninst_exe).exists();
            let loc_exists = !clean_install_loc.is_empty() && std::path::Path::new(&clean_install_loc).exists();

            if !exe_exists && !loc_exists && !final_cmd.to_ascii_lowercase().contains("msiexec") {
                let roots = [
                    (winreg::enums::HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
                    (winreg::enums::HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
                    (winreg::enums::HKEY_CURRENT_USER, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
                ];
                let mut deleted = false;
                for (hive, path) in roots {
                    let root = winreg::RegKey::predef(hive);
                    if let Ok(uninstall_key) = root.open_subkey_with_flags(path, winreg::enums::KEY_ALL_ACCESS) {
                        if uninstall_key.delete_subkey_all(&clean_id).is_ok() {
                            deleted = true;
                        }
                    }
                }
                if deleted {
                    let _ = app.emit("software-uninstalled", serde_json::json!({
                        "id": clean_id,
                        "name": name.unwrap_or_else(|| clean_id.clone()),
                        "category": "win32",
                        "leftovers_count": 0
                    }));
                    return Ok(tr(
                        &lang,
                        "Файлы программы уже отсутствуют на диске. Осиротевшая запись успешно удалена из реестра Windows.",
                        "Файли програми вже відсутні на диску. Осиротілий запис успішно видалено з реєстру Windows.",
                        "Program files were already absent from disk. Orphaned entry was successfully removed from the Windows registry.",
                    ));
                }
            }

            let mut cmd = Command::new("cmd");
            cmd.creation_flags(CREATE_NO_WINDOW);
            cmd.raw_arg(format!("/S /C \"{}\"", final_cmd));

            if let Some(ref dir) = uninst_parent {
                if dir.is_dir() {
                    cmd.current_dir(dir);
                }
            } else if !clean_install_loc.is_empty() {
                let p = std::path::Path::new(&clean_install_loc);
                if p.is_dir() {
                    cmd.current_dir(p);
                }
            }

            let status = cmd.spawn();

            match status {
                Ok(_) => {
                    let app_handle = app.clone();
                    let id_clone = clean_id.clone();
                    let name_clone = name.unwrap_or_else(|| id_clone.clone());
                    let loc_clone = clean_install_loc;

                    std::thread::spawn(move || {
                        use std::time::{Duration, Instant};
                        let start = Instant::now();
                        let timeout = Duration::from_secs(300);
                        let mut was_uninstalled = false;

                        while start.elapsed() < timeout {
                            std::thread::sleep(Duration::from_millis(1500));

                            let roots = [
                                (winreg::enums::HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
                                (winreg::enums::HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
                                (winreg::enums::HKEY_CURRENT_USER, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
                            ];
                            let mut key_found = false;
                            for (hive, path) in roots {
                                let root = winreg::RegKey::predef(hive);
                                if let Ok(uninstall_key) = root.open_subkey(path) {
                                    if uninstall_key.open_subkey(&id_clone).is_ok() {
                                        key_found = true;
                                        break;
                                    }
                                }
                            }

                            let loc_gone = if !loc_clone.is_empty() {
                                let p = std::path::Path::new(&loc_clone);
                                !p.exists() || (p.is_dir() && std::fs::read_dir(p).map(|mut r| r.next().is_none()).unwrap_or(true))
                            } else {
                                false
                            };

                            if !key_found || loc_gone {
                                std::thread::sleep(Duration::from_millis(1000));
                                was_uninstalled = true;
                                break;
                            }
                        }

                        if was_uninstalled {
                            let cleaned = cleanup_software_leftovers(&name_clone, &loc_clone);
                            let _ = app_handle.emit("software-uninstalled", serde_json::json!({
                                "id": id_clone,
                                "name": name_clone,
                                "category": "win32",
                                "leftovers_count": cleaned
                            }));
                        }
                    });

                    Ok(tr(
                        &lang,
                        "Деинсталлятор запущен. WinZen отслеживает процесс и автоматически удалит программу из списка и очистит остатки.",
                        "Деінсталятор запущено. WinZen відстежує процес та автоматично прибере програму зі списку й очистить залишки.",
                        "Uninstaller launched. WinZen is monitoring removal and will automatically remove it from the list and clean leftovers.",
                    ))
                },
                Err(e) => Err(format!("{}: {}", tr(&lang, "Ошибка запуска деинсталлятора", "Помилка запуску деінсталятора", "Failed to launch uninstaller"), e)),
            }
        } else if cat == "uwp" {
            let _lock = acquire_console_lock(&lang)?;
            let pkg_name = id.trim();
            if pkg_name.is_empty() {
                return Err(tr(&lang, "Не указан пакет приложения.", "Не вказано пакет програми.", "Package name not specified."));
            }

            let loc_str = install_location
                .as_deref()
                .map(|s| expand_env_vars(s).trim().trim_matches('"').to_string())
                .unwrap_or_default();
            let esc_pkg = pkg_name.replace('\'', "''");
            let esc_loc = loc_str.replace('\'', "''");
            let ps_script = format!(r#"
                $loc = '{1}'
                $pkg = '{0}'
                if ($loc -and (Test-Path -LiteralPath $loc)) {{
                    Get-Process -ErrorAction SilentlyContinue | Where-Object {{
                        try {{ $_.Path -and $_.Path.StartsWith($loc, [System.StringComparison]::OrdinalIgnoreCase) }} catch {{ $false }}
                    }} | Stop-Process -Force -ErrorAction SilentlyContinue
                }}
                Remove-AppxPackage -Package $pkg -ErrorAction SilentlyContinue
                Remove-AppxPackage -Package $pkg -AllUsers -ErrorAction SilentlyContinue
                Get-AppxPackage -Name $pkg -AllUsers -ErrorAction SilentlyContinue | Remove-AppxPackage -AllUsers -ErrorAction SilentlyContinue
                Get-AppxProvisionedPackage -Online -ErrorAction SilentlyContinue | Where-Object {{ $_.PackageName -eq $pkg -or $_.DisplayName -eq $pkg }} | Remove-AppxProvisionedPackage -Online -ErrorAction SilentlyContinue | Out-Null
                $stillThere = Get-AppxPackage -AllUsers -ErrorAction SilentlyContinue | Where-Object {{ $_.PackageFullName -eq $pkg -or $_.Name -eq $pkg }}
                if ($stillThere) {{ exit 2 }}
            "#, esc_pkg, esc_loc);

            let output = Command::new("powershell")
                .args(["-NoProfile", "-Command", &ps_script])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .map_err(|e| e.to_string())?;

            if !output.status.success() {
                return Err(tr(&lang, "Не удалось удалить пакет приложения.", "Не вдалося видалити пакет програми.", "Failed to remove application package."));
            }

            let name_str = name.unwrap_or_else(|| pkg_name.to_string());
            let cleaned = cleanup_software_leftovers(&name_str, &loc_str);

            // Clean isolated package data in %LOCALAPPDATA%\Packages using delimiter-safe family matching
            let localappdata = trusted_local_app_data();
            if !localappdata.is_empty() {
                let pkg_parts: Vec<&str> = pkg_name.split('_').collect();
                let family_name = pkg_parts.first().copied().unwrap_or(pkg_name);
                let publisher_id = if pkg_parts.len() >= 5 { pkg_parts.last().copied() } else { None };
                let packages_dir = std::path::PathBuf::from(format!(r"{}\Packages", localappdata));
                if packages_dir.is_dir() && !family_name.is_empty() {
                    let expected_exact = publisher_id.map(|p| format!("{}_{}", family_name, p));
                    let prefix_with_delim = format!("{}_", family_name);
                    if let Ok(entries) = std::fs::read_dir(&packages_dir) {
                        for entry in entries.filter_map(|e| e.ok()) {
                            let fname = entry.file_name().to_string_lossy().to_string();
                            let matched = if let Some(ref exact) = expected_exact {
                                fname.eq_ignore_ascii_case(exact)
                            } else {
                                fname.to_ascii_lowercase().starts_with(&prefix_with_delim.to_ascii_lowercase())
                            };
                            if matched {
                                let _ = std::fs::remove_dir_all(entry.path());
                            }
                        }
                    }
                }
            }

            let _ = app.emit("software-uninstalled", serde_json::json!({
                "id": pkg_name,
                "name": name_str,
                "category": "uwp",
                "leftovers_count": cleaned
            }));

            Ok(tr(&lang, "Приложение Windows успешно удалено и очищено!", "Програму Windows успішно видалено та очищено!", "Windows App successfully removed and cleaned!"))
        } else if cat == "update" {
            let _lock = acquire_console_lock(&lang)?;
            static RE_KB: OnceLock<Regex> = OnceLock::new();
            static RE_DIGITS: OnceLock<Regex> = OnceLock::new();
            let re_kb = RE_KB.get_or_init(|| Regex::new(r"(?i)kb(\d+)").unwrap());
            let re_digits = RE_DIGITS.get_or_init(|| Regex::new(r"\d+").unwrap());
            let kb_num = re_kb
                .captures(&id)
                .and_then(|c| c.get(1))
                .or_else(|| re_digits.find(&id))
                .map(|m| m.as_str().to_string())
                .ok_or_else(|| {
                    tr(&lang, "Неверный номер обновления KB.", "Некоректний номер оновлення KB.", "Invalid KB update number.")
                })?;

            // Try DISM first, fallback to wusa.exe
            let dism_script = format!(r#"
                $pkg = Get-WindowsPackage -Online -ErrorAction SilentlyContinue | Where-Object {{ $_.PackageName -like "*KB{0}*" -or $_.PackageName -like "*{0}*" }} | Select-Object -First 1
                if ($pkg) {{
                    Remove-WindowsPackage -Online -PackageName $pkg.PackageName -NoRestart -ErrorAction Stop
                    exit 0
                }}
                exit 1
            "#, kb_num);

            let dism_res = Command::new("powershell")
                .args(["-NoProfile", "-Command", &dism_script])
                .creation_flags(CREATE_NO_WINDOW)
                .output();

            match dism_res {
                Ok(out) if out.status.success() => {
                    let _ = app.emit("software-uninstalled", serde_json::json!({
                        "id": id,
                        "name": format!("KB{}", kb_num),
                        "category": "update",
                        "leftovers_count": 0
                    }));
                    Ok(tr(
                        &lang,
                        &format!("Удаление обновления KB{} выполнено.", kb_num),
                        &format!("Видалення оновлення KB{} виконано.", kb_num),
                        &format!("Windows Update KB{} removed.", kb_num),
                    ))
                }
                _ => {
                    let mut wusa_child = Command::new("wusa.exe")
                        .args(["/uninstall", &format!("/kb:{}", kb_num), "/norestart"])
                        .spawn()
                        .map_err(|_| tr(&lang, "Не удалось запустить удаление обновления.", "Не вдалося запустити видалення оновлення.", "Failed to launch update removal."))?;

                    let app_clone = app.clone();
                    let id_clone = id.clone();
                    let kb_clone = kb_num.clone();
                    std::thread::spawn(move || {
                        if let Ok(status) = wusa_child.wait() {
                            if status.success() {
                                let _ = app_clone.emit("software-uninstalled", serde_json::json!({
                                    "id": id_clone,
                                    "name": format!("KB{}", kb_clone),
                                    "category": "update",
                                    "leftovers_count": 0
                                }));
                            }
                        }
                    });

                    Ok(tr(
                        &lang,
                        &format!("Запущен мастер удаления обновления KB{}.", kb_num),
                        &format!("Запущено майстер видалення оновлення KB{}.", kb_num),
                        &format!("Windows Update removal wizard for KB{} launched.", kb_num),
                    ))
                }
            }
        } else {
            Err(tr(&lang, "Неизвестная категория для удаления.", "Невідома категорія для видалення.", "Unknown category for uninstall."))
        }
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn set_fsutil(mode: String, lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let val = if mode == "opt" { "1" } else { "2" };
        let status = Command::new("fsutil")
            .args(["behavior", "set", "disablelastaccess", val])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map_err(|e| e.to_string())?;
        if !status.success() {
            return Err(tr(&lang, "Не удалось применить настройки файловой системы.", "Не вдалося застосувати налаштування файлової системи.", "Failed to apply file system settings."));
        }
        Ok(tr(&lang, "Настройки файловой системы применены.", "Налаштування файлової системи застосовано.", "File system settings applied."))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn set_mmagent(mode: String, lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let inner = if mode == "enable" { "Enable-MMAgent -MemoryCompression" } else { "Disable-MMAgent -MemoryCompression" };
        // MMAgent cmdlets raise non-terminating errors by default, which leave the process
        // exit code at 0 even on failure — `-ErrorAction Stop` promotes the error so it can
        // actually be detected below.
        let cmd = format!("{} -ErrorAction Stop", inner);
        let status = Command::new("powershell")
            .args(["-NoProfile", "-Command", &cmd])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map_err(|e| e.to_string())?;
        if !status.success() {
            return Err(tr(&lang, "Не удалось настроить сжатие памяти.", "Не вдалося налаштувати стиснення пам'яті.", "Failed to configure memory compression."));
        }
        Ok(tr(&lang, "Сжатие памяти настроено.", "Стиснення пам'яті налаштовано.", "Memory compression configured."))
    }).await.map_err(|e| e.to_string())?
}

fn sc_query_service_running(service_name: &str) -> Result<bool, String> {
    let sc_exe = std::path::PathBuf::from(system_root()).join("System32").join("sc.exe");
    let out = Command::new(sc_exe)
        .args(["query", service_name])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;
    let text = decode_oem_bytes(&out.stdout);
    if !out.status.success() {
        return Err(text.trim().to_string());
    }
    Ok(text.lines().any(|l| l.contains("RUNNING") || l.contains(": 4 ")))
}

#[command]
async fn set_prefetch(mode: String, lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (val, start_type) = if mode == "on" { ("3", "auto") } else { ("0", "disabled") };
        reg_set_value(r"HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management\PrefetchParameters", "EnablePrefetcher", "REG_DWORD", val)
            .map_err(|_| tr(&lang, "Не удалось настроить Prefetch.", "Не вдалося налаштувати Prefetch.", "Failed to configure Prefetch."))?;

        let sc_exe = std::path::PathBuf::from(system_root()).join("System32").join("sc.exe");
        let cfg_status = Command::new(sc_exe)
            .args(["config", "SysMain", "start=", start_type])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map_err(|e| e.to_string())?;
        if !cfg_status.success() {
            return Err(tr(&lang, "Не удалось изменить тип запуска службы SysMain.", "Не вдалося змінити тип запуску служби SysMain.", "Failed to update SysMain startup type."));
        }

        let net_exe = std::path::PathBuf::from(system_root()).join("System32").join("net.exe");
        let want_running = mode == "on";
        let net_arg = if want_running { "start" } else { "stop" };
        let net_out = Command::new(net_exe)
            .args([net_arg, "SysMain"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| e.to_string())?;

        if !net_out.status.success() {
            let is_running = sc_query_service_running("SysMain").unwrap_or(!want_running);
            if is_running != want_running {
                let err = decode_oem_bytes(&net_out.stderr);
                return Err(format!("SysMain {} failed: {}", net_arg, err.trim()));
            }
        }

        Ok(tr(&lang, "Служба Prefetch (SysMain) настроена.", "Службу Prefetch (SysMain) налаштовано.", "Prefetch (SysMain) service configured."))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn set_prelaunch(mode: String, lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let inner = if mode == "on" { "Enable-MMAgent -ApplicationPrelaunch" } else { "Disable-MMAgent -ApplicationPrelaunch" };
        let cmd = format!("{} -ErrorAction Stop", inner);
        let status = Command::new("powershell")
            .args(["-NoProfile", "-Command", &cmd])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map_err(|e| e.to_string())?;
        if !status.success() {
            return Err(tr(&lang, "Не удалось настроить Application Prelaunch.", "Не вдалося налаштувати Application Prelaunch.", "Failed to configure Application Prelaunch."));
        }
        Ok(tr(&lang, "Application Prelaunch настроен.", "Application Prelaunch налаштовано.", "Application Prelaunch configured."))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn set_maintenance(mode: String, lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let val = if mode == "disable" { "1" } else { "0" };
        reg_set_value(r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Schedule\Maintenance", "MaintenanceDisabled", "REG_DWORD", val)
            .map_err(|_| tr(&lang, "Не удалось настроить автоматическое обслуживание.", "Не вдалося налаштувати автоматичне обслуговування.", "Failed to configure automatic maintenance."))?;
        Ok(tr(&lang, "Автоматическое обслуживание настроено.", "Автоматичне обслуговування налаштовано.", "Automatic maintenance configured."))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn set_tdr_delay(mode: String, lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if mode == "10" {
            reg_set_value(r"HKLM\SYSTEM\CurrentControlSet\Control\GraphicsDrivers", "TdrDelay", "REG_DWORD", "10")
                .map_err(|e| e.to_string())?;
        } else {
            let _ = reg_delete_value_lenient(r"HKLM\SYSTEM\CurrentControlSet\Control\GraphicsDrivers", "TdrDelay");
        }
        Ok(tr(&lang, "Время отклика видеодрайвера настроено.", "Час відгуку відеодрайвера налаштовано.", "GPU driver timeout detection configured."))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn set_windows_search(mode: String, lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let status = if mode == "off" {
            let s = Command::new("sc").args(["config", "WSearch", "start=", "disabled"]).creation_flags(CREATE_NO_WINDOW).status().map_err(|e| e.to_string())?;
            Command::new("net").args(["stop", "WSearch"]).creation_flags(CREATE_NO_WINDOW).status().unwrap_or_default();
            s
        } else {
            let s = Command::new("sc").args(["config", "WSearch", "start=", "delayed-auto"]).creation_flags(CREATE_NO_WINDOW).status().map_err(|e| e.to_string())?;
            Command::new("net").args(["start", "WSearch"]).creation_flags(CREATE_NO_WINDOW).status().unwrap_or_default();
            s
        };
        if !status.success() {
            return Err(tr(&lang, "Не удалось настроить Windows Search.", "Не вдалося налаштувати Windows Search.", "Failed to configure Windows Search."));
        }
        Ok(tr(&lang, "Windows Search настроен.", "Windows Search налаштовано.", "Windows Search configured."))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn set_time_sync(mode: String, lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if mode == "on" {
            let sc_status = Command::new("sc").args(["config", "W32Time", "start=", "auto"]).creation_flags(CREATE_NO_WINDOW).status().map_err(|e| e.to_string())?;
            if !sc_status.success() {
                return Err(tr(&lang, "Не удалось настроить синхронизацию времени.", "Не вдалося налаштувати синхронізацію часу.", "Failed to configure time synchronization."));
            }
            Command::new("net").args(["start", "W32Time"]).creation_flags(CREATE_NO_WINDOW).status().unwrap_or_default();
            // try/catch + explicit `exit 1`, not just `$ErrorActionPreference = 'Stop'`:
            // powershell.exe's own process exit code does not reliably reflect an unhandled
            // terminating error at the top of a -Command script, so relying on `status()`
            // alone without this would let a failed Register-ScheduledTask still report
            // "success" — the same silent-success bug class fixed elsewhere in this file.
            let ps_script = r#"
                try {
                    $Action = New-ScheduledTaskAction -Execute "w32tm" -Argument "/resync";
                    $Trigger = New-ScheduledTaskTrigger -AtLogon;
                    $Principal = New-ScheduledTaskPrincipal -UserId "NT AUTHORITY\SYSTEM" -LogonType ServiceAccount -RunLevel Highest;
                    $Settings = New-ScheduledTaskSettingsSet -Compatibility Win8;
                    $Settings.Hidden = $true;
                    if (Get-ScheduledTask -TaskName "TaskTime" -ErrorAction SilentlyContinue) {
                        Set-ScheduledTask -TaskName "TaskTime" -Action $Action -Trigger $Trigger -Principal $Principal -Settings $Settings -ErrorAction Stop | Out-Null
                    } else {
                        Register-ScheduledTask -TaskName "TaskTime" -Action $Action -Trigger $Trigger -Principal $Principal -Settings $Settings -ErrorAction Stop | Out-Null
                    }
                } catch {
                    exit 1
                }
            "#;
            let status = Command::new("powershell").args(["-NoProfile", "-Command", ps_script]).creation_flags(CREATE_NO_WINDOW).status().map_err(|e| e.to_string())?;
            if !status.success() {
                return Err(tr(&lang, "Не удалось создать задачу синхронизации времени.", "Не вдалося створити завдання синхронізації часу.", "Failed to create the time-sync scheduled task."));
            }
        } else {
            Command::new("net").args(["stop", "W32Time"]).creation_flags(CREATE_NO_WINDOW).status().unwrap_or_default();
            let sc_status = Command::new("sc").args(["config", "W32Time", "start=", "disabled"]).creation_flags(CREATE_NO_WINDOW).status().map_err(|e| e.to_string())?;
            if !sc_status.success() {
                return Err(tr(&lang, "Не удалось настроить синхронизацию времени.", "Не вдалося налаштувати синхронізацію часу.", "Failed to configure time synchronization."));
            }
            let ps_script = r#"
                try {
                    if (Get-ScheduledTask -TaskName "TaskTime" -ErrorAction SilentlyContinue) {
                        Unregister-ScheduledTask -TaskName "TaskTime" -Confirm:$false -ErrorAction Stop
                    }
                } catch {
                    exit 1
                }
            "#;
            let status = Command::new("powershell").args(["-NoProfile", "-Command", ps_script]).creation_flags(CREATE_NO_WINDOW).status().map_err(|e| e.to_string())?;
            if !status.success() {
                return Err(tr(&lang, "Не удалось удалить задачу синхронизации времени.", "Не вдалося видалити завдання синхронізації часу.", "Failed to remove the time-sync scheduled task."));
            }
        }
        Ok(tr(&lang, "Синхронизация времени настроена.", "Синхронізацію часу налаштовано.", "Time synchronization configured."))
    }).await.map_err(|e| e.to_string())?
}

fn hiberfil_path() -> std::path::PathBuf {
    let sys_drive: String = system_root().chars().take(2).collect();
    let drive = if sys_drive.len() == 2 && sys_drive.ends_with(':') {
        sys_drive
    } else {
        "C:".to_string()
    };
    std::path::PathBuf::from(format!(r"{}\hiberfil.sys", drive))
}

fn is_hibernation_off() -> bool {
    let hiber_enabled = reg_get_dword(r"HKLM\SYSTEM\CurrentControlSet\Control\Power", "HibernateEnabled").unwrap_or(1);
    hiber_enabled == 0 || !hiberfil_path().exists()
}

#[command]
async fn set_hibernation(mode: String, lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let flag = if mode == "off" { "off" } else { "on" };
        let output = Command::new("powercfg")
            .args(["-h", flag])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| e.to_string())?;
        if !output.status.success() {
            let err_detail = {
                let se = decode_oem_bytes(&output.stderr).trim().to_string();
                if !se.is_empty() { se } else { decode_oem_bytes(&output.stdout).trim().to_string() }
            };
            let base = if mode == "on" {
                tr(
                    &lang,
                    "Не удалось включить гибернацию (возможно, она не поддерживается прошивкой/VM).",
                    "Не вдалося увімкнути гібернацію (можливо, вона не підтримується прошивкою/VM).",
                    "Failed to enable hibernation (system firmware or VM may not support it).",
                )
            } else {
                tr(&lang, "Не удалось изменить состояние гибернации.", "Не вдалося змінити стан гібернації.", "Failed to change hibernation state.")
            };
            return Err(if err_detail.is_empty() { base } else { format!("{} ({})", base, err_detail) });
        }
        Ok(if mode == "off" {
            tr(&lang, "Гибернация отключена (hiberfil.sys удалён).", "Гібернацію вимкнено (hiberfil.sys видалено).", "Hibernation disabled (hiberfil.sys removed).")
        } else {
            tr(&lang, "Гибернация включена.", "Гібернацію увімкнено.", "Hibernation enabled.")
        })
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn run_sfc(lang: String, silent: Option<bool>) -> Result<String, String> {
    let silent = silent.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        spawn_console_task(&lang, "ПРОВЕРКА SFC", "ПЕРЕВІРКА SFC", "SFC SCAN", "0A", "sfc /scannow", silent)?;
        Ok(tr(&lang, "Проверка SFC завершена.", "Перевірку SFC завершено.", "SFC scan complete."))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn run_dism_scan(lang: String, silent: Option<bool>) -> Result<String, String> {
    let silent = silent.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        spawn_console_task(&lang, "ПРОВЕРКА DISM (ScanHealth)", "ПЕРЕВІРКА DISM (ScanHealth)", "DISM SCAN (ScanHealth)", "0B", "DISM /Online /Cleanup-Image /ScanHealth", silent)?;
        Ok(tr(&lang, "Проверка DISM завершена.", "Перевірку DISM завершено.", "DISM scan complete."))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn run_dism_restore(lang: String, silent: Option<bool>) -> Result<String, String> {
    let silent = silent.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        spawn_console_task(&lang, "ВОССТАНОВЛЕНИЕ DISM (RestoreHealth)", "ВІДНОВЛЕННЯ DISM (RestoreHealth)", "DISM RESTORE (RestoreHealth)", "0B", "DISM /Online /Cleanup-Image /RestoreHealth", silent)?;
        Ok(tr(&lang, "Восстановление DISM завершено.", "Відновлення DISM завершено.", "DISM restore complete."))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn run_chkdsk(drive: String, use_r_flag: bool, lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let drive = match normalize_drive(&drive) {
            Some(d) => d,
            None => return Err(tr(&lang, "Некорректное имя диска", "Некоректне ім'я диска", "Invalid drive letter")),
        };
        let mut args = format!("chkdsk {}", drive);
        args.push_str(" /f");
        // Comparing against the REAL system drive (not a hardcoded "C:") matters on any
        // machine where Windows doesn't live on C: (multi-boot, OEM image with a shuffled
        // recovery partition) — `/x` force-dismounts the target volume, and dismounting the
        // live system volume out from under a running OS is a much worse failure mode than
        // dismounting a plain data drive.
        let sys_drive = system_drive();
        if !drive.eq_ignore_ascii_case(&sys_drive) {
            args.push_str(" /x");
        }
        if use_r_flag {
            args.push_str(" /r");
        }
        // Deliberately never silent: on a locked/in-use drive CHKDSK can prompt with a
        // Y/N question in the console (schedule check on next reboot) — a hidden window
        // has no way to answer that, so this would hang forever waiting for a keypress.
        spawn_console_task(&lang, "ПРОВЕРКА ДИСКА (CHKDSK)", "ПЕРЕВІРКА ДИСКА (CHKDSK)", "DISK CHECK (CHKDSK)", "0E", &args, false)?;
        Ok(tr(&lang, "Проверка диска CHKDSK завершена.", "Перевірку диска CHKDSK завершено.", "Disk check CHKDSK complete."))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn run_dotnet_optimization(arch: Option<String>, force: Option<bool>, lang: String, silent: Option<bool>) -> Result<String, String> {
    let force = force.unwrap_or(true);
    let silent = silent.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        let arch = if arch.as_deref() == Some("x86") { "x86" } else { "x64" };
        let windir = system_root();
        let folder = if arch == "x64" { "Framework64" } else { "Framework" };

        let ngen_v4 = format!(r"{}\Microsoft.NET\{}\v4.0.30319\ngen.exe", windir, folder);
        let ngen_v2 = format!(r"{}\Microsoft.NET\{}\v2.0.50727\ngen.exe", windir, folder);

        // `ngen update /force` is not a real ngen option — verified against `ngen /?`: the
        // only documented modifier for `update` is `[/queue]`. Running the invalid form
        // fails immediately with a usage dump (exit code 127), silently in the pre-fix
        // visible-console path (masked by the `pause`-always-succeeds bug fixed in
        // spawn_console_task_locked) and correctly-but-confusingly in silent mode. `/queue`
        // plus a trailing executeQueuedItems is the closest real equivalent to "do it more
        // thoroughly, now": queue the update jobs instead of compiling synchronously, then
        // immediately execute whatever just got queued in the same run instead of leaving
        // it for some future invocation to pick up.
        let update_cmd = if force { "update /queue" } else { "update" };
        let force_suffix = |exe: &str| if force { format!(" & \"{}\" executeQueuedItems", exe) } else { String::new() };

        let mut body = String::from("set rc_ngen=0");
        let mut has_any = false;
        if Path::new(&ngen_v4).exists() {
            body.push_str(&format!(
                " & echo [v4.0.30319] & \"{}\" executeQueuedItems & \"{}\" {}{} & if !errorlevel! neq 0 set rc_ngen=!errorlevel!",
                ngen_v4, ngen_v4, update_cmd, force_suffix(&ngen_v4)
            ));
            has_any = true;
        }
        if Path::new(&ngen_v2).exists() {
            if has_any { body.push_str(" & echo."); }
            body.push_str(&format!(
                " & echo [v2.0.50727] & \"{}\" executeQueuedItems & \"{}\" {}{} & if !errorlevel! neq 0 if !rc_ngen! equ 0 set rc_ngen=!errorlevel!",
                ngen_v2, ngen_v2, update_cmd, force_suffix(&ngen_v2)
            ));
            has_any = true;
        }
        if has_any {
            body.push_str(" & exit /b !rc_ngen!");
        }
        let found = has_any;

        if !found {
            return Err(tr(
                &lang,
                &format!("Утилита ngen.exe не найдена ни для одной версии .NET ({})", arch),
                &format!("Утиліта ngen.exe не знайдена для жодної версії .NET ({})", arch),
                &format!("ngen.exe not found for any .NET version ({})", arch),
            ));
        }

        let title_ru = format!("ОПТИМИЗАЦИЯ .NET ({})", arch);
        let title_uk = format!("ОПТИМІЗАЦІЯ .NET ({})", arch);
        let title_en = format!(".NET OPTIMIZATION ({})", arch);
        spawn_console_task(&lang, &title_ru, &title_uk, &title_en, "0D", &body, silent)?;

        Ok(tr(
            &lang,
            &format!("Оптимизация .NET Framework ({}) завершена.", arch),
            &format!("Оптимізацію .NET Framework ({}) завершено.", arch),
            &format!(".NET Framework ({}) optimization complete.", arch),
        ))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn run_winsxs_cleanup(lang: String, silent: Option<bool>) -> Result<String, String> {
    let silent = silent.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        if is_windows_update_reboot_pending() {
            return Err(tr(
                &lang,
                "В системе ожидается перезагрузка после установки обновлений Windows. Перезагрузите компьютер перед очисткой WinSxS (иначе DISM блокирует операцию кодом 0x800f0806).",
                "У системі очікується перезавантаження після встановлення оновлень Windows. Перезавантажте комп'ютер перед очищенням WinSxS (інакше DISM блокує операцію кодом 0x800f0806).",
                "A system reboot is pending after Windows updates. Please restart your PC before cleaning WinSxS (otherwise DISM blocks the operation with error 0x800f0806).",
            ));
        }
        spawn_console_task(&lang, "ОЧИСТКА WinSxS", "ОЧИЩЕННЯ WinSxS", "WinSxS CLEANUP", "0C", "Dism.exe /online /Cleanup-Image /StartComponentCleanup /ResetBase", silent)?;
        Ok(tr(&lang, "Очистка WinSxS завершена.", "Очищення WinSxS завершено.", "WinSxS cleanup complete."))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn clear_temp(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        // %SystemRoot%\Temp is DISM's default scratch directory (and is also used by
        // SFC/CBS and Windows Update). Wiping it while a console-lock-guarded servicing
        // operation is mid-run risks deleting files it still has open (best case: a
        // spuriously failed operation; worse: a partially-committed store). Taking the
        // same lock other mutating commands use serializes this against them.
        let _guard = acquire_console_lock(&lang)?;

        // %TEMP% is exactly the same env-var-spoofing risk %SystemRoot% was (see
        // system_root()'s doc comment): a standard user can persist their own override into
        // `HKCU\Environment` with no admin rights needed, and it carries into a fresh
        // elevation of that same account. Pointing TEMP at an arbitrary directory would turn
        // this into an elevated recursive delete of whatever that directory is. Only trust
        // the env var's TEMP if it actually resolves under the user's REAL profile
        // directory (read from HKLM, not spoofable the same way) — otherwise fall back to
        // the profile-relative default a real Windows TEMP always is.
        let user_temp = trusted_user_temp();

        let temp_paths = vec![
            user_temp,
            format!(r"{}\Temp", system_root()),
        ];
        let mut total_deleted = 0;

        for path in temp_paths {
            if path.is_empty() { continue; }
            let p = Path::new(&path);
            if p.exists() {
                for entry in WalkDir::new(p).min_depth(1).contents_first(true).into_iter().filter_map(|e| e.ok()) {
                    let ft = entry.file_type();
                    if ft.is_file() {
                        if let Ok(md) = entry.metadata() {
                            let size = md.len();
                            if fs::remove_file(entry.path()).is_ok() {
                                total_deleted += size;
                            }
                        }
                    } else if ft.is_dir() {
                        let _ = fs::remove_dir(entry.path());
                    } else if ft.is_symlink() {
                        let _ = fs::remove_file(entry.path()).or_else(|_| fs::remove_dir(entry.path()));
                    }
                }
            }
        }

        let mb_freed = (total_deleted as f64) / (1024.0 * 1024.0);
        Ok(format!("{:.2}", mb_freed))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn clear_gpu_cache(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        // Same env-var-spoofing risk %TEMP% has (see clear_temp) — trust LOCALAPPDATA only
        // if it actually resolves under the real profile dir (read from HKLM), otherwise
        // fall back to the profile-relative path a real LOCALAPPDATA always is.
        let localappdata = trusted_local_app_data();
        if localappdata.is_empty() { return Err(tr(&lang, "LOCALAPPDATA не найден", "LOCALAPPDATA не знайдено", "LOCALAPPDATA not found")); }

        let cache_paths = vec![
            format!(r"{}\NVIDIA\GLCache", localappdata),
            format!(r"{}\NVIDIA\DXCache", localappdata),
            format!(r"{}\NVIDIA Corporation\NV_Cache", localappdata),
            format!(r"{}\AMD\DxCache", localappdata),
            format!(r"{}\AMD\GlCache", localappdata),
            format!(r"{}\D3DSCache", localappdata),
            format!(r"{}\Intel\ShaderCache", localappdata),
            format!(r"{}\Intel\GfxCache", localappdata),
        ];

        let mut deleted_files = 0;
        for path in cache_paths {
            let p = std::path::Path::new(&path);
            if p.exists() {
                for entry in walkdir::WalkDir::new(p).min_depth(1).contents_first(true).into_iter().filter_map(|e| e.ok()) {
                    let ft = entry.file_type();
                    if ft.is_file() && fs::remove_file(entry.path()).is_ok() {
                        deleted_files += 1;
                    } else if ft.is_dir() {
                        let _ = fs::remove_dir(entry.path());
                    } else if ft.is_symlink() && (fs::remove_file(entry.path()).or_else(|_| fs::remove_dir(entry.path())).is_ok()) {
                        deleted_files += 1;
                    }
                }
            }
        }
        Ok(format!("{}", deleted_files))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn clear_gpu_installer_cache(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = acquire_console_lock(&lang)?;
        let program_data = trusted_program_data();
        let sys_drive = system_drive();

        let mut target_paths: Vec<String> = Vec::new();
        if !program_data.is_empty() {
            target_paths.push(format!(r"{}\NVIDIA Corporation\NVIDIA app\UpdateFramework\ota-artifacts", program_data));
            target_paths.push(format!(r"{}\NVIDIA Corporation\Downloader", program_data));
            target_paths.push(format!(r"{}\Intel\DSA\Downloads", program_data));
        }
        if !sys_drive.is_empty() {
            target_paths.push(format!(r"{}\NVIDIA", sys_drive));
            target_paths.push(format!(r"{}\AMD", sys_drive));
            target_paths.push(format!(r"{}\Intel\Logs", sys_drive));
        }

        let mut deleted_files = 0u64;
        let mut total_bytes = 0u64;

        for path in target_paths {
            let p = Path::new(&path);
            let Ok(root_meta) = fs::symlink_metadata(p) else { continue };
            if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
                continue;
            }
            for entry in WalkDir::new(p).min_depth(1).contents_first(true).into_iter().filter_map(|e| e.ok()) {
                let ft = entry.file_type();
                if ft.is_file() {
                    let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    if fs::remove_file(entry.path()).is_ok() {
                        deleted_files += 1;
                        total_bytes += size;
                    }
                } else if ft.is_dir() {
                    let _ = fs::remove_dir(entry.path());
                } else if ft.is_symlink() && fs::remove_file(entry.path()).or_else(|_| fs::remove_dir(entry.path())).is_ok() {
                    deleted_files += 1;
                }
            }
        }

        let mb = (total_bytes as f64) / (1024.0 * 1024.0);
        let size_str = if mb >= 1024.0 {
            format!("{:.2} GB", mb / 1024.0)
        } else {
            format!("{:.2} MB", mb)
        };

        Ok(tr(
            &lang,
            &format!("Очищен кэш установщиков GPU (NVIDIA/AMD/Intel): удалено {} файл(ов), освобождено {}.", deleted_files, size_str),
            &format!("Очищено кеш інсталяторів GPU (NVIDIA/AMD/Intel): видалено {} файл(ів), звільнено {}.", deleted_files, size_str),
            &format!("Cleaned GPU installer cache (NVIDIA/AMD/Intel): removed {} file(s), freed {}.", deleted_files, size_str),
        ))
    }).await.map_err(|e| e.to_string())?
}

fn is_explorer_running(session_id: Option<u32>) -> bool {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;

    let snapshot = match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) } {
        Ok(s) => s,
        Err(_) => return false,
    };

    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };

    let mut found = false;
    if unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok() {
        loop {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if name.eq_ignore_ascii_case("explorer.exe") {
                if let Some(target_sid) = session_id {
                    let mut proc_sid = 0u32;
                    if unsafe { ProcessIdToSessionId(entry.th32ProcessID, &mut proc_sid) }.is_ok() && proc_sid == target_sid {
                        found = true;
                        break;
                    }
                } else {
                    found = true;
                    break;
                }
            }
            if unsafe { Process32NextW(snapshot, &mut entry) }.is_err() {
                break;
            }
        }
    }
    let _ = unsafe { windows::Win32::Foundation::CloseHandle(snapshot) };
    found
}

fn kill_explorer_shell(session_id: Option<u32>) -> Result<(), String> {
    let mut taskkill_args = vec!["/im".to_string(), "explorer.exe".to_string(), "/f".to_string()];
    if let Some(sid) = session_id {
        taskkill_args.push("/fi".to_string());
        taskkill_args.push(format!("SESSION eq {}", sid));
    }
    let _ = Command::new("taskkill")
        .args(&taskkill_args)
        .creation_flags(CREATE_NO_WINDOW)
        .status();

    // CRITICAL: `taskkill /f` is asynchronous in the Windows kernel.
    // Wait until explorer.exe has ACTUALLY terminated before returning,
    // otherwise downstream restart checks will detect the dying process and skip restart!
    for _ in 0..25 {
        if !is_explorer_running(session_id) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    std::thread::sleep(std::time::Duration::from_millis(150));
    Ok(())
}

fn restart_explorer_shell(session_id: Option<u32>) -> Result<(), String> {
    // If Winlogon's AutoRestartShell already brought it back, we're done
    if is_explorer_running(session_id) {
        return Ok(());
    }

    let task_name = format!("WinZenExplorerRestart_{}", std::process::id());
    let mut restarted = false;

    // 1. Try de-elevated restart via Task Scheduler (Medium IL in current interactive session).
    // Note: Do NOT pass /ru or /z here! On Windows 10/11:
    // - /ru without password causes Access Denied (error code 1)
    // - /z with /sc once causes XML schema failure (missing EndBoundary attribute)
    let created = Command::new("schtasks")
        .args(["/create", "/tn", &task_name, "/tr", "explorer.exe", "/sc", "once",
                "/st", "00:00", "/it", "/rl", "limited", "/f"])
        .stdin(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status();

    if matches!(created, Ok(s) if s.success()) {
        let _ = Command::new("schtasks")
            .args(["/run", "/tn", &task_name])
            .stdin(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();

        for _ in 0..25 {
            std::thread::sleep(std::time::Duration::from_millis(200));
            if is_explorer_running(session_id) {
                restarted = true;
                break;
            }
        }

        let _ = Command::new("schtasks")
            .args(["/delete", "/tn", &task_name, "/f"])
            .stdin(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }

    // 2. Direct spawn fallback if scheduled task didn't bring it up
    if !restarted {
        let _ = Command::new("explorer.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();

        for _ in 0..15 {
            std::thread::sleep(std::time::Duration::from_millis(200));
            if is_explorer_running(session_id) {
                restarted = true;
                break;
            }
        }
    }

    // 3. Last-ditch cmd.exe start fallback
    if !restarted {
        let _ = Command::new("cmd")
            .args(["/c", "start explorer.exe"])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }

    Ok(())
}

#[allow(clippy::upper_case_acronyms)]
mod anti_lag_ffi {
    #[repr(C)]
    pub struct MEMORYSTATUSEX {
        pub dw_length: u32,
        pub dw_memory_load: u32,
        pub ull_total_phys: u64,
        pub ull_avail_phys: u64,
        pub ull_total_page_file: u64,
        pub ull_avail_page_file: u64,
        pub ull_total_virtual: u64,
        pub ull_avail_virtual: u64,
        pub ull_avail_extended_virtual: u64,
    }

    #[repr(C)]
    pub struct LUID {
        pub low_part: u32,
        pub high_part: i32,
    }

    #[repr(C)]
    pub struct LUID_AND_ATTRIBUTES {
        pub luid: LUID,
        pub attributes: u32,
    }

    #[repr(C)]
    pub struct TOKEN_PRIVILEGES {
        pub privilege_count: u32,
        pub privileges: [LUID_AND_ATTRIBUTES; 1],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct KEYBDINPUT {
        pub w_vk: u16,
        pub w_scan: u16,
        pub dw_flags: u32,
        pub time: u32,
        pub dw_extra_info: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct INPUT {
        pub r#type: u32, // 1 = INPUT_KEYBOARD
        #[cfg(target_arch = "x86_64")]
        pub _pad: u32,
        pub ki: KEYBDINPUT,
        #[cfg(target_arch = "x86_64")]
        pub _tail: [u8; 8],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct MSG {
        pub hwnd: *mut std::ffi::c_void,
        pub message: u32,
        #[cfg(target_arch = "x86_64")]
        pub _pad1: u32,
        pub w_param: usize,
        pub l_param: isize,
        pub time: u32,
        pub pt_x: i32,
        pub pt_y: i32,
        pub _l_private: u32,
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn keybd_event(b_vk: u8, b_scan: u8, dw_flags: u32, dw_extra_info: usize);
        pub fn SendInput(c_inputs: u32, p_inputs: *const INPUT, cb_size: i32) -> u32;
        pub fn RegisterHotKey(h_wnd: *mut std::ffi::c_void, id: i32, fs_modifiers: u32, vk: u32) -> i32;
        pub fn UnregisterHotKey(h_wnd: *mut std::ffi::c_void, id: i32) -> i32;
        pub fn GetMessageW(lp_msg: *mut MSG, h_wnd: *mut std::ffi::c_void, w_msg_filter_min: u32, w_msg_filter_max: u32) -> i32;
        pub fn PeekMessageW(lp_msg: *mut MSG, h_wnd: *mut std::ffi::c_void, w_msg_filter_min: u32, w_msg_filter_max: u32, w_remove_msg: u32) -> i32;
        pub fn PostThreadMessageW(id_thread: u32, msg: u32, w_param: usize, l_param: isize) -> i32;
        pub fn GetAsyncKeyState(v_key: i32) -> i16;
    }

    #[repr(C)]
    #[derive(Default, Debug, Clone, Copy)]
    pub struct SYSTEM_MEMORY_LIST_INFORMATION {
        pub zero_page_count: usize,
        pub free_page_count: usize,
        pub modified_page_count: usize,
        pub modified_no_write_page_count: usize,
        pub bad_page_count: usize,
        pub page_count_by_priority: [usize; 8],
        pub repurposed_pages_by_priority: [usize; 8],
        pub modified_page_count_page_file: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GlobalMemoryStatusEx(lp_buffer: *mut MEMORYSTATUSEX) -> i32;
        pub fn GetCurrentProcess() -> *mut std::ffi::c_void;
        pub fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
        pub fn SetSystemFileCacheSize(
            minimum_file_cache_size: usize,
            maximum_file_cache_size: usize,
            flags: u32,
        ) -> i32;
        pub fn GetCurrentThreadId() -> u32;
        pub fn GetLastError() -> u32;
        pub fn SetLastError(dw_err_code: u32);
    }

    #[link(name = "advapi32")]
    extern "system" {
        pub fn OpenProcessToken(process_handle: *mut std::ffi::c_void, desired_access: u32, token_handle: *mut *mut std::ffi::c_void) -> i32;
        pub fn LookupPrivilegeValueW(system_name: *const u16, name: *const u16, luid: *mut LUID) -> i32;
        pub fn AdjustTokenPrivileges(
            token_handle: *mut std::ffi::c_void,
            disable_all: i32,
            new_state: *const TOKEN_PRIVILEGES,
            buffer_length: u32,
            previous_state: *mut std::ffi::c_void,
            return_length: *mut u32,
        ) -> i32;
    }

    #[link(name = "ntdll")]
    extern "system" {
        pub fn NtSetSystemInformation(
            system_information_class: u32,
            system_information: *const std::ffi::c_void,
            system_information_length: u32,
        ) -> i32;
        pub fn NtQuerySystemInformation(
            system_information_class: u32,
            system_information: *mut std::ffi::c_void,
            system_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }
}

fn get_available_memory_mb() -> u64 {
    let mut status = anti_lag_ffi::MEMORYSTATUSEX {
        dw_length: std::mem::size_of::<anti_lag_ffi::MEMORYSTATUSEX>() as u32,
        ..unsafe { std::mem::zeroed() }
    };
    unsafe {
        if anti_lag_ffi::GlobalMemoryStatusEx(&mut status) != 0 {
            status.ull_avail_phys / (1024 * 1024)
        } else {
            0
        }
    }
}

fn get_standby_memory_mb() -> u64 {
    let mut mem_info = anti_lag_ffi::SYSTEM_MEMORY_LIST_INFORMATION::default();
    let mut ret_len = 0u32;
    unsafe {
        let status = anti_lag_ffi::NtQuerySystemInformation(
            80, // SystemMemoryListInformation
            &mut mem_info as *mut _ as *mut std::ffi::c_void,
            std::mem::size_of::<anti_lag_ffi::SYSTEM_MEMORY_LIST_INFORMATION>() as u32,
            &mut ret_len,
        );
        if status == 0 {
            let standby_pages: usize = mem_info.page_count_by_priority.iter().sum();
            ((standby_pages as u64) * 4096) / (1024 * 1024)
        } else {
            0
        }
    }
}

fn enable_privilege(privilege_name: &str) -> bool {
    unsafe {
        let mut token: *mut std::ffi::c_void = std::ptr::null_mut();
        // TOKEN_ADJUST_PRIVILEGES (0x0020) | TOKEN_QUERY (0x0008) = 0x0028
        if anti_lag_ffi::OpenProcessToken(anti_lag_ffi::GetCurrentProcess(), 0x0028, &mut token) == 0 {
            return false;
        }
        let priv_w: Vec<u16> = privilege_name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut luid = anti_lag_ffi::LUID { low_part: 0, high_part: 0 };
        if anti_lag_ffi::LookupPrivilegeValueW(std::ptr::null(), priv_w.as_ptr(), &mut luid) == 0 {
            anti_lag_ffi::CloseHandle(token);
            return false;
        }
        let tp = anti_lag_ffi::TOKEN_PRIVILEGES {
            privilege_count: 1,
            privileges: [anti_lag_ffi::LUID_AND_ATTRIBUTES {
                luid,
                attributes: 0x00000002, // SE_PRIVILEGE_ENABLED
            }],
        };
        anti_lag_ffi::SetLastError(0);
        let res = anti_lag_ffi::AdjustTokenPrivileges(token, 0, &tp, 0, std::ptr::null_mut(), std::ptr::null_mut());
        let last_err = anti_lag_ffi::GetLastError();
        anti_lag_ffi::CloseHandle(token);
        res != 0 && last_err == 0
    }
}

fn unstick_modifier_keys_core() {
    unsafe {
        // SendInput forced KEYUP batch for modifier keys:
        // VK_LWIN (0x5B), VK_RWIN (0x5C), VK_CONTROL (0x11), VK_LCONTROL (0xA2), VK_RCONTROL (0xA3),
        // VK_MENU (Alt, 0x12), VK_LMENU (0xA4), VK_RMENU (0xA5), VK_SHIFT (0x10), VK_LSHIFT (0xA0), VK_RSHIFT (0xA1)
        let keys: [u16; 11] = [0x5B, 0x5C, 0x11, 0xA2, 0xA3, 0x12, 0xA4, 0xA5, 0x10, 0xA0, 0xA1];
        let mut inputs = Vec::with_capacity(keys.len());

        for &vk in &keys {
            let mut ki = anti_lag_ffi::KEYBDINPUT {
                w_vk: vk,
                w_scan: 0,
                dw_flags: 0x0002, // KEYEVENTF_KEYUP
                time: 0,
                dw_extra_info: 0,
            };
            if vk == 0x5B || vk == 0x5C || vk == 0xA3 || vk == 0xA5 {
                ki.dw_flags |= 0x0001; // KEYEVENTF_EXTENDEDKEY
            }
            inputs.push(anti_lag_ffi::INPUT {
                r#type: 1, // INPUT_KEYBOARD
                #[cfg(target_arch = "x86_64")]
                _pad: 0,
                ki,
                #[cfg(target_arch = "x86_64")]
                _tail: [0; 8],
            });
        }

        anti_lag_ffi::SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<anti_lag_ffi::INPUT>() as i32,
        );

        // Also broadcast via keybd_event as universal secondary insurance
        for &vk in &keys {
            anti_lag_ffi::keybd_event(vk as u8, 0, 0x0002 /* KEYEVENTF_KEYUP */, 0);
            if vk == 0x5B || vk == 0x5C || vk == 0xA3 || vk == 0xA5 {
                anti_lag_ffi::keybd_event(vk as u8, 0, 0x0001 /* KEYEVENTF_EXTENDEDKEY */ | 0x0002, 0);
            }
        }
    }
}

fn reset_graphics_driver_core() {
    unsafe {
        unstick_modifier_keys_core();

        // Win + Ctrl + Shift + B
        anti_lag_ffi::keybd_event(0x5B, 0, 0x0001, 0); // LWin down
        anti_lag_ffi::keybd_event(0x11, 0, 0, 0);      // Ctrl down
        anti_lag_ffi::keybd_event(0x10, 0, 0, 0);      // Shift down
        anti_lag_ffi::keybd_event(0x42, 0, 0, 0);      // 'B' down

        std::thread::sleep(std::time::Duration::from_millis(50));

        anti_lag_ffi::keybd_event(0x42, 0, 0x0002, 0); // 'B' up
        anti_lag_ffi::keybd_event(0x10, 0, 0x0002, 0); // Shift up
        anti_lag_ffi::keybd_event(0x11, 0, 0x0002, 0); // Ctrl up
        anti_lag_ffi::keybd_event(0x5B, 0, 0x0001 | 0x0002, 0); // LWin up
    }
}

fn purge_standby_cache_core() -> Result<(), String> {
    enable_privilege("SeProfileSingleProcessPrivilege");
    enable_privilege("SeIncreaseQuotaPrivilege");

    unsafe {
        // Step 1: Flush system file cache working set into the Standby list.
        // Calling SetSystemFileCacheSize with usize::MAX flushes the file cache working set.
        let _ = anti_lag_ffi::SetSystemFileCacheSize(usize::MAX, usize::MAX, 0);

        // Step 2: Purge Priority 0 (SysMain / background prefetch) Standby list.
        // Command 5 = MemoryPurgeLowPriorityStandbyList (crucial for purging Standby to 0 MB on Win 10/11).
        let cmd_low: u32 = 5;
        let res_low = anti_lag_ffi::NtSetSystemInformation(
            80, // SystemMemoryListInformation
            &cmd_low as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );

        // Step 3: Purge Priority 1..7 Standby list completely into the Free/Zeroed list.
        // Command 4 = MemoryPurgeStandbyList.
        let cmd_standby: u32 = 4;
        let res_standby = anti_lag_ffi::NtSetSystemInformation(
            80, // SystemMemoryListInformation
            &cmd_standby as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );

        if res_standby != 0 && res_low != 0 {
            return Err(format!("NtSetSystemInformation Standby status: normal=0x{:08X}, low=0x{:08X}", res_standby, res_low));
        }
    }
    Ok(())
}

fn purge_working_sets_core() -> Result<(), String> {
    enable_privilege("SeProfileSingleProcessPrivilege");
    enable_privilege("SeIncreaseQuotaPrivilege");

    unsafe {
        // Command 2 = MemoryEmptyWorkingSets.
        // Trims working sets of all running processes into standby / compressed memory (zRAM).
        let cmd_ws: u32 = 2;
        let res_ws = anti_lag_ffi::NtSetSystemInformation(
            80, // SystemMemoryListInformation
            &cmd_ws as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );

        if res_ws != 0 {
            return Err(format!("NtSetSystemInformation WorkingSets status: 0x{:08X}", res_ws));
        }
    }
    Ok(())
}

fn restart_audio_subsystem_core() -> Result<(), String> {
    let net_exe = std::path::PathBuf::from(system_root()).join("System32").join("net.exe");

    let _ = Command::new(&net_exe)
        .args(["stop", "AudioEndpointBuilder", "/y"])
        .creation_flags(CREATE_NO_WINDOW)
        .status();

    let ep_out = Command::new(&net_exe)
        .args(["start", "AudioEndpointBuilder"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;
    if !ep_out.status.success() && !sc_query_service_running("AudioEndpointBuilder").unwrap_or(false) {
        return Err(format!(
            "Failed to start AudioEndpointBuilder: {}",
            decode_oem_bytes(&ep_out.stderr).trim()
        ));
    }

    let audio_out = Command::new(&net_exe)
        .args(["start", "Audiosrv"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;
    if !audio_out.status.success() && !sc_query_service_running("Audiosrv").unwrap_or(false) {
        return Err(format!(
            "Failed to start Audiosrv: {}",
            decode_oem_bytes(&audio_out.stderr).trim()
        ));
    }

    Ok(())
}

fn kill_not_responding_processes_core() -> Result<bool, String> {
    let output = Command::new("taskkill")
        .args(["/F", "/FI", "STATUS eq NOT RESPONDING"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;

    let stdout = decode_oem_bytes(&output.stdout);
    let lower = stdout.to_lowercase();
    let is_info = lower.contains("info") || lower.contains("инфо") || lower.contains("інфо") || lower.contains("відомост") || lower.contains("немає завдань") || lower.contains("keine aufgaben") || lower.contains("aucun proces");
    let found = !is_info && (stdout.contains("SUCCESS") || stdout.contains("УСПЕХ") || stdout.contains("УСПІХ") || lower.contains("успішно") || lower.contains("pid") || lower.contains("erfolgreich") || lower.contains("réussie") || lower.contains("correcto"));
    Ok(found)
}

fn clean_ram_core(standby: bool, working_sets: bool) -> Result<u64, String> {
    if !standby && !working_sets {
        return Ok(0);
    }

    let standby_before = get_standby_memory_mb();
    let avail_before = get_available_memory_mb();

    if working_sets {
        purge_working_sets_core()?;
        if standby {
            // Settling delay so kernel MM worker threads finish page transitions to Standby
            std::thread::sleep(std::time::Duration::from_millis(150));
            purge_standby_cache_core()?;
        }
    } else if standby {
        purge_standby_cache_core()?;
    }

    let standby_after = get_standby_memory_mb();
    let avail_after = get_available_memory_mb();

    let avail_freed = avail_after.saturating_sub(avail_before);
    let standby_freed = standby_before.saturating_sub(standby_after);

    let total_freed = if working_sets {
        avail_freed.max(standby_freed)
    } else {
        standby_freed.max(avail_freed)
    };

    Ok(total_freed)
}

fn restart_explorer_core() -> Result<(), String> {
    let _exp_guard = EXPLORER_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let sid = current_session_id();
    kill_explorer_shell(sid)?;
    restart_explorer_shell(sid)?;
    Ok(())
}

fn default_true() -> bool {
    true
}

#[derive(serde::Deserialize, serde::Serialize, Debug, Clone, PartialEq)]
pub struct ComboConfig {
    pub unstick_keys: bool,
    pub kill_hung: bool,
    pub reset_gpu: bool,
    pub restart_audio: bool,
    pub restart_explorer: bool,
    pub clean_ram: bool,
    #[serde(default = "default_true")]
    pub ram_standby: bool,
    #[serde(default = "default_true")]
    pub ram_working_sets: bool,
}

impl Default for ComboConfig {
    fn default() -> Self {
        Self {
            unstick_keys: true,
            kill_hung: true,
            reset_gpu: true,
            restart_audio: true,
            restart_explorer: true,
            clean_ram: true,
            ram_standby: true,
            ram_working_sets: true,
        }
    }
}

#[derive(serde::Deserialize, serde::Serialize, Debug, Clone, PartialEq)]
pub struct HotkeyConfig {
    pub enabled: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub vk_code: u32,
    pub display: String,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            ctrl: true,
            alt: false,
            shift: true,
            win: false,
            vk_code: 0x7B, // VK_F12
            display: "Ctrl + Shift + F12".to_string(),
        }
    }
}

const WM_RELOAD_HOTKEY: u32 = 0x0400 + 101; // WM_USER + 101
const WM_PAUSE_HOTKEY: u32 = 0x0400 + 102;  // WM_USER + 102
const HOTKEY_ID: i32 = 0x575A; // 'WZ' = WinZen Hotkey ID

static HOTKEY_THREAD_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static HOTKEY_RECORDING_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static CURRENT_COMBO_CONFIG: std::sync::RwLock<Option<ComboConfig>> = std::sync::RwLock::new(None);
static CURRENT_HOTKEY_CONFIG: std::sync::RwLock<Option<HotkeyConfig>> = std::sync::RwLock::new(None);

fn load_persisted_combo_config() -> ComboConfig {
    if let Ok(root) = reg_root("HKCU") {
        if let Ok(key) = root.open_subkey(r"Software\WinZen") {
            if let Ok(json_str) = key.get_value::<String, _>("ComboSettingsJson") {
                if let Ok(cfg) = serde_json::from_str::<ComboConfig>(&json_str) {
                    return cfg;
                }
            }
        }
    }
    ComboConfig::default()
}

fn save_persisted_combo_config(cfg: &ComboConfig) {
    if let Ok(json_str) = serde_json::to_string(cfg) {
        let _ = reg_set_value(r"HKCU\Software\WinZen", "ComboSettingsJson", "REG_SZ", &json_str);
    }
}

fn is_reserved_system_hotkey(cfg: &HotkeyConfig) -> bool {
    let vk = cfg.vk_code;
    let ctrl = cfg.ctrl;
    let alt = cfg.alt;
    let shift = cfg.shift;
    let win = cfg.win;

    // Win + Shift + S (Windows Snipping Tool / Screenshot) - NEVER hijack
    if win && shift && vk == 0x53 { return true; }
    // Win + L (Lock screen)
    if win && vk == 0x4C { return true; }
    // Win + D (Desktop)
    if win && vk == 0x44 { return true; }
    // Win + E (Explorer)
    if win && vk == 0x45 { return true; }
    // Win + R (Run dialog)
    if win && vk == 0x52 { return true; }
    // Win + X (Power user menu)
    if win && vk == 0x58 { return true; }
    // Win + I (Windows Settings)
    if win && vk == 0x49 { return true; }
    // Win + G (Xbox Game Bar)
    if win && vk == 0x47 { return true; }
    // Win + V (Clipboard history)
    if win && vk == 0x56 { return true; }
    // Win + Tab
    if win && vk == 0x09 { return true; }
    // Ctrl + Shift + Esc (Task Manager)
    if ctrl && shift && vk == 0x1B { return true; }
    // Alt + Tab
    if alt && vk == 0x09 { return true; }
    // Alt + F4
    if alt && vk == 0x73 { return true; }
    // Win + Ctrl + Shift + B (Internal GPU driver reset sequence)
    if win && ctrl && shift && vk == 0x42 { return true; }

    false
}

fn is_valid_key_binding(cfg: &HotkeyConfig) -> bool {
    if cfg.vk_code == 0 || is_reserved_system_hotkey(cfg) {
        return false;
    }
    let is_special_key = (cfg.vk_code >= 0x70 && cfg.vk_code <= 0x87) // F1..F24
        || cfg.vk_code == 0x13 // VK_PAUSE
        || cfg.vk_code == 0x91 // VK_SCROLL
        || cfg.vk_code == 0x2C; // VK_SNAPSHOT

    // Special keys may be registered alone or with modifiers.
    // Regular keys (A..Z, 0..9, etc.) REQUIRE at least one modifier key.
    is_special_key || cfg.ctrl || cfg.alt || cfg.shift || cfg.win
}

fn load_persisted_hotkey_config() -> HotkeyConfig {
    if let Ok(root) = reg_root("HKCU") {
        if let Ok(key) = root.open_subkey(r"Software\WinZen") {
            if let Ok(json_str) = key.get_value::<String, _>("ComboHotkeyJson") {
                if let Ok(cfg) = serde_json::from_str::<HotkeyConfig>(&json_str) {
                    if is_valid_key_binding(&cfg) {
                        return cfg;
                    } else {
                        // Auto-heal invalid plain-character hotkeys or reserved keys back to Ctrl+Shift+F12,
                        // preserving user's enabled/disabled toggle!
                        let default_cfg = HotkeyConfig {
                            enabled: cfg.enabled,
                            ..Default::default()
                        };
                        save_persisted_hotkey_config(&default_cfg);
                        return default_cfg;
                    }
                }
            }
        }
    }
    HotkeyConfig::default()
}

fn save_persisted_hotkey_config(cfg: &HotkeyConfig) {
    if let Ok(json_str) = serde_json::to_string(cfg) {
        let _ = reg_set_value(r"HKCU\Software\WinZen", "ComboHotkeyJson", "REG_SZ", &json_str);
    }
}

static IS_COMBO_UNFREEZING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static LAST_HOTKEY_TIMESTAMP_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static WAITING_FOR_PHYSICAL_RELEASE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static HOTKEY_RELEASE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static HOTKEY_RELOAD_ACK: std::sync::Mutex<Option<std::sync::mpsc::SyncSender<Result<(), String>>>> = std::sync::Mutex::new(None);

fn is_hotkey_physically_pressed(cfg: &HotkeyConfig) -> bool {
    unsafe {
        if cfg.vk_code != 0 && (anti_lag_ffi::GetAsyncKeyState(cfg.vk_code as i32) as u16 & 0x8000) != 0 {
            return true;
        }
        if cfg.ctrl && (anti_lag_ffi::GetAsyncKeyState(0x11) as u16 & 0x8000) != 0 {
            return true;
        }
        if cfg.alt && (anti_lag_ffi::GetAsyncKeyState(0x12) as u16 & 0x8000) != 0 {
            return true;
        }
        if cfg.shift && (anti_lag_ffi::GetAsyncKeyState(0x10) as u16 & 0x8000) != 0 {
            return true;
        }
        if cfg.win && ((anti_lag_ffi::GetAsyncKeyState(0x5B) as u16 & 0x8000) != 0 || (anti_lag_ffi::GetAsyncKeyState(0x5C) as u16 & 0x8000) != 0) {
            return true;
        }
    }
    false
}

struct ComboUnfreezeGuard;
impl Drop for ComboUnfreezeGuard {
    fn drop(&mut self) {
        LAST_HOTKEY_TIMESTAMP_MS.store(monotonic_ms(), Ordering::SeqCst);
        IS_COMBO_UNFREEZING.store(false, Ordering::SeqCst);
    }
}

fn start_hotkey_listener(app: tauri::AppHandle) {
    let mut msg: anti_lag_ffi::MSG = unsafe { std::mem::zeroed() };
    unsafe {
        anti_lag_ffi::PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, 0);
    }

    let tid = unsafe { anti_lag_ffi::GetCurrentThreadId() };
    HOTKEY_THREAD_ID.store(tid, Ordering::SeqCst);

    let initial_hotkey = CURRENT_HOTKEY_CONFIG.read().unwrap_or_else(|p| p.into_inner()).clone().unwrap_or_else(load_persisted_hotkey_config);
    if initial_hotkey.enabled && is_valid_key_binding(&initial_hotkey) {
        let mut fs_modifiers = 0x4000; // MOD_NOREPEAT
        if initial_hotkey.ctrl { fs_modifiers |= 0x0002; }
        if initial_hotkey.alt { fs_modifiers |= 0x0001; }
        if initial_hotkey.shift { fs_modifiers |= 0x0004; }
        if initial_hotkey.win { fs_modifiers |= 0x0008; }
        unsafe {
            let ok = anti_lag_ffi::RegisterHotKey(std::ptr::null_mut(), HOTKEY_ID, fs_modifiers, initial_hotkey.vk_code);
            if ok == 0 {
                eprintln!("WinZen: initial RegisterHotKey failed for vk={}", initial_hotkey.vk_code);
            }
            let mut flush_msg: anti_lag_ffi::MSG = std::mem::zeroed();
            while anti_lag_ffi::PeekMessageW(&mut flush_msg, std::ptr::null_mut(), 0x0312, 0x0312, 1) > 0 {}
        }
    }

    LAST_HOTKEY_TIMESTAMP_MS.store(monotonic_ms(), Ordering::SeqCst);

    while unsafe { anti_lag_ffi::GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
        if msg.message == 0x0312 /* WM_HOTKEY */ && msg.w_param == HOTKEY_ID as usize {
            if HOTKEY_RECORDING_MODE.load(Ordering::SeqCst) || WAITING_FOR_PHYSICAL_RELEASE.load(Ordering::SeqCst) {
                continue;
            }

            let now = monotonic_ms();
            let last = LAST_HOTKEY_TIMESTAMP_MS.load(Ordering::SeqCst);
            if now.saturating_sub(last) < 5000 {
                continue;
            }
            if IS_COMBO_UNFREEZING.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
                continue;
            }

            let app_clone = app.clone();
            std::thread::spawn(move || {
                let _guard = ComboUnfreezeGuard;
                let lang = get_active_lang();
                let cfg = CURRENT_COMBO_CONFIG.read().unwrap_or_else(|p| p.into_inner()).clone().unwrap_or_else(load_persisted_combo_config);
                let res = emergency_unfreeze_steps(Some(cfg), &lang);
                let toast_msg = match res {
                    Ok(extra) => {
                        let info = if extra != "OK" && !extra.is_empty() { format!(" ({})", extra) } else { String::new() };
                        format!("{}{}", tr(&lang, "Сброс выполнен", "Скидання виконано", "Emergency reset executed"), info)
                    }
                    Err(e) => format!("{}: {}", tr(&lang, "Ошибка сброса", "Помилка скидання", "Reset error"), e),
                };
                let _ = app_clone.emit("tray-action-toast", toast_msg);
            });
        } else if msg.message == WM_PAUSE_HOTKEY {
            unsafe {
                anti_lag_ffi::UnregisterHotKey(std::ptr::null_mut(), HOTKEY_ID);
                let mut flush_msg: anti_lag_ffi::MSG = std::mem::zeroed();
                while anti_lag_ffi::PeekMessageW(&mut flush_msg, std::ptr::null_mut(), 0x0312, 0x0312, 1) > 0 {}
            }
        } else if msg.message == WM_RELOAD_HOTKEY {
            unsafe {
                anti_lag_ffi::UnregisterHotKey(std::ptr::null_mut(), HOTKEY_ID);
            }

            let hotkey_cfg = CURRENT_HOTKEY_CONFIG.read().unwrap_or_else(|p| p.into_inner()).clone().unwrap_or_else(load_persisted_hotkey_config);
            let reg_result: Result<(), String> = if hotkey_cfg.enabled && is_valid_key_binding(&hotkey_cfg) {
                let mut fs_modifiers = 0x4000;
                if hotkey_cfg.ctrl { fs_modifiers |= 0x0002; }
                if hotkey_cfg.alt { fs_modifiers |= 0x0001; }
                if hotkey_cfg.shift { fs_modifiers |= 0x0004; }
                if hotkey_cfg.win { fs_modifiers |= 0x0008; }
                let reg_ok = unsafe {
                    let ok = anti_lag_ffi::RegisterHotKey(std::ptr::null_mut(), HOTKEY_ID, fs_modifiers, hotkey_cfg.vk_code);
                    let mut flush_msg: anti_lag_ffi::MSG = std::mem::zeroed();
                    while anti_lag_ffi::PeekMessageW(&mut flush_msg, std::ptr::null_mut(), 0x0312, 0x0312, 1) > 0 {}
                    ok != 0
                };
                if !reg_ok {
                    WAITING_FOR_PHYSICAL_RELEASE.store(false, Ordering::SeqCst);
                    Err("RegisterHotKey failed (combination is already in use by another application or Windows)".into())
                } else {
                    let gen = HOTKEY_RELEASE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
                    if is_hotkey_physically_pressed(&hotkey_cfg) {
                        WAITING_FOR_PHYSICAL_RELEASE.store(true, Ordering::SeqCst);
                        let cfg_clone = hotkey_cfg.clone();
                        std::thread::spawn(move || {
                            let start = std::time::Instant::now();
                            while start.elapsed().as_secs() < 10 {
                                if HOTKEY_RELEASE_GEN.load(Ordering::SeqCst) != gen {
                                    return;
                                }
                                if !is_hotkey_physically_pressed(&cfg_clone) {
                                    break;
                                }
                                std::thread::sleep(std::time::Duration::from_millis(50));
                            }
                            if HOTKEY_RELEASE_GEN.load(Ordering::SeqCst) == gen {
                                LAST_HOTKEY_TIMESTAMP_MS.store(monotonic_ms(), Ordering::SeqCst);
                                WAITING_FOR_PHYSICAL_RELEASE.store(false, Ordering::SeqCst);
                            }
                        });
                    } else {
                        LAST_HOTKEY_TIMESTAMP_MS.store(monotonic_ms(), Ordering::SeqCst);
                        WAITING_FOR_PHYSICAL_RELEASE.store(false, Ordering::SeqCst);
                    }
                    Ok(())
                }
            } else {
                HOTKEY_RELEASE_GEN.fetch_add(1, Ordering::SeqCst);
                WAITING_FOR_PHYSICAL_RELEASE.store(false, Ordering::SeqCst);
                Ok(())
            };
            if let Ok(mut ack_slot) = HOTKEY_RELOAD_ACK.lock() {
                if let Some(tx) = ack_slot.take() {
                    let _ = tx.send(reg_result);
                }
            }
        }
    }
}

fn emergency_unfreeze_core(config: Option<ComboConfig>, lang: &str) -> Result<String, String> {
    let now = monotonic_ms();
    let last = LAST_HOTKEY_TIMESTAMP_MS.load(Ordering::SeqCst);
    if now.saturating_sub(last) < 5000 {
        return Err(tr(lang, "Подождите 5 секунд перед следующим сбросом", "Зачекайте 5 секунд перед наступним скиданням", "Please wait 5 seconds before next reset"));
    }

    if IS_COMBO_UNFREEZING.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        return Err(tr(lang, "Сброс уже выполняется", "Скидання вже виконується", "Emergency reset is already running"));
    }
    let _guard = ComboUnfreezeGuard;
    emergency_unfreeze_steps(config, lang)
}

fn emergency_unfreeze_steps(config: Option<ComboConfig>, lang: &str) -> Result<String, String> {
    let cfg = config.unwrap_or_else(|| {
        CURRENT_COMBO_CONFIG.read().ok().and_then(|c| c.clone()).unwrap_or_else(load_persisted_combo_config)
    });

    let mut actions_done: Vec<&str> = Vec::new();

    if cfg.unstick_keys {
        unstick_modifier_keys_core();
        actions_done.push(match lang { "ru" => "Клавиши", "uk" => "Клавіші", _ => "Keys" });
    }

    if cfg.kill_hung {
        let _ = kill_not_responding_processes_core();
        actions_done.push(match lang { "ru" => "Процессы", "uk" => "Процеси", _ => "Processes" });
    }

    if cfg.reset_gpu {
        reset_graphics_driver_core();
        actions_done.push("GPU");
    }

    if cfg.restart_audio {
        let _ = restart_audio_subsystem_core();
        actions_done.push(match lang { "ru" => "Звук", "uk" => "Звук", _ => "Audio" });
    }

    if cfg.restart_explorer {
        let _ = restart_explorer_core();
        actions_done.push(match lang { "ru" => "Проводник", "uk" => "Провідник", _ => "Explorer" });
        // Allow Explorer and shell services a settling delay to finish re-initializing desktop,
        // icons, and taskbar before sweeping their startup file cache from Standby and trimming RAM
        std::thread::sleep(std::time::Duration::from_millis(400));
    }

    let mut freed_mb = 0;
    if cfg.clean_ram {
        let standby = cfg.ram_standby;
        let working_sets = cfg.ram_working_sets;
        if standby || working_sets {
            freed_mb = clean_ram_core(standby, working_sets).unwrap_or(0);
            let tag = match (standby, working_sets) {
                (true, true) => "RAM",
                (true, false) => "Standby",
                (false, true) => "zRAM",
                (false, false) => "",
            };
            if !tag.is_empty() {
                actions_done.push(tag);
            }
        }
    }

    if actions_done.is_empty() {
        return Ok(tr(lang, "Ничего не выбрано", "Нічого не обрано", "Nothing selected"));
    }

    let summary = actions_done.join("+");
    if freed_mb > 0 {
        Ok(format!("{}: +{} MB RAM", summary, freed_mb))
    } else {
        Ok(summary)
    }
}

#[command]
async fn reset_graphics_driver(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        reset_graphics_driver_core();
        Ok(tr(&lang, "Видеодрайвер перезапущен (Win+Ctrl+Shift+B)", "Відеодрайвер перезапущено (Win+Ctrl+Shift+B)", "Graphics driver reset (Win+Ctrl+Shift+B)"))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn clean_ram(standby: Option<bool>, working_sets: Option<bool>, lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let do_standby = standby.unwrap_or(true);
        let do_ws = working_sets.unwrap_or(true);

        if !do_standby && !do_ws {
            return Err(tr(
                &lang,
                "Не выбран ни один компонент для очистки (выберите Standby или Рабочие наборы)",
                "Не обрано жодного компонента для очищення (оберіть Standby або Робочі набори)",
                "No memory component selected for cleaning (select Standby or Working Sets)",
            ));
        }

        match clean_ram_core(do_standby, do_ws) {
            Ok(freed) => {
                let mode_desc = match (do_standby, do_ws) {
                    (true, true) => tr(&lang, "Standby + Рабочие наборы", "Standby + Робочі набори", "Standby + Working Sets"),
                    (true, false) => tr(&lang, "Кэш Standby и системы (в 0 МБ)", "Кеш Standby і системи (до 0 МБ)", "Standby & System Cache (to 0 MB)"),
                    (false, true) => tr(&lang, "Рабочие наборы процессов", "Робочі набори процесів", "Process Working Sets"),
                    (false, false) => String::new(),
                };
                if freed > 0 {
                    Ok(tr(
                        &lang,
                        &format!("Освобождено {} МБ RAM ({})", freed, mode_desc),
                        &format!("Звільнено {} МБ RAM ({})", freed, mode_desc),
                        &format!("Freed {} MB RAM ({})", freed, mode_desc),
                    ))
                } else {
                    Ok(tr(
                        &lang,
                        &format!("Очистка RAM успешно выполнена ({})", mode_desc),
                        &format!("Очищення RAM успішно виконано ({})", mode_desc),
                        &format!("RAM cleanup completed successfully ({})", mode_desc),
                    ))
                }
            }
            Err(e) => Err(tr(&lang, &format!("Ошибка очистки RAM: {}", e), &format!("Помилка очищення RAM: {}", e), &format!("RAM clean error: {}", e))),
        }
    }).await.map_err(|e| e.to_string())?
}

#[derive(serde::Serialize, Clone, Debug)]
pub struct RamInfo {
    pub total_mb: u64,
    pub used_mb: u64,
    pub avail_mb: u64,
    pub cache_mb: u64,
    pub percent_used: u32,
}

#[command]
async fn get_ram_info() -> Result<RamInfo, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut status = anti_lag_ffi::MEMORYSTATUSEX {
            dw_length: std::mem::size_of::<anti_lag_ffi::MEMORYSTATUSEX>() as u32,
            ..unsafe { std::mem::zeroed() }
        };
        let (total_mb, avail_mb, percent_used) = unsafe {
            if anti_lag_ffi::GlobalMemoryStatusEx(&mut status) != 0 {
                let total = status.ull_total_phys / (1024 * 1024);
                let avail = status.ull_avail_phys / (1024 * 1024);
                (total, avail, status.dw_memory_load)
            } else {
                (0, 0, 0)
            }
        };
        let used_mb = total_mb.saturating_sub(avail_mb);
        let cache_mb = get_standby_memory_mb();

        Ok(RamInfo {
            total_mb,
            used_mb,
            avail_mb,
            cache_mb,
            percent_used,
        })
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn restart_explorer(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        restart_explorer_core()?;
        Ok(tr(&lang, "Проводник успешно перезапущен", "Провідник успішно перезапущено", "Explorer successfully restarted"))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn restart_audio_subsystem(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        restart_audio_subsystem_core()?;
        Ok(tr(&lang, "Аудиоподсистема успешно перезапущена", "Аудіопідсистему успішно перезапущено", "Audio subsystem successfully restarted"))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn kill_not_responding_processes(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let killed = kill_not_responding_processes_core()?;
        if killed {
            Ok(tr(&lang, "Зависшие процессы успешно завершены", "Завислі процеси успішно завершено", "Not responding processes successfully terminated"))
        } else {
            Ok(tr(&lang, "Зависших процессов не обнаружено", "Завислих процесів не виявлено", "No hung/not-responding processes found"))
        }
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn unstick_modifier_keys(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        unstick_modifier_keys_core();
        Ok(tr(&lang, "Залипшие клавиши-модификаторы сброшены", "Залиплі клавіші-модифікатори скинуто", "Stuck modifier keys successfully released"))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn emergency_unfreeze(config: Option<ComboConfig>, lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let res = emergency_unfreeze_core(config, &lang)?;
        let extra = if res != "OK" && !res.is_empty() { format!(" ({})", res) } else { String::new() };
        Ok(format!("{}{}", tr(&lang, "Сброс выполнен", "Скидання виконано", "Emergency reset executed"), extra))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn get_combo_settings() -> Result<serde_json::Value, String> {
    let combo = CURRENT_COMBO_CONFIG.read().unwrap_or_else(|p| p.into_inner()).clone().unwrap_or_else(load_persisted_combo_config);
    let hotkey = CURRENT_HOTKEY_CONFIG.read().unwrap_or_else(|p| p.into_inner()).clone().unwrap_or_else(load_persisted_hotkey_config);
    Ok(serde_json::json!({
        "combo": combo,
        "hotkey": hotkey,
    }))
}

#[command]
async fn set_combo_settings(combo: ComboConfig, mut hotkey: HotkeyConfig) -> Result<(), String> {
    if !is_valid_key_binding(&hotkey) {
        let was_enabled = hotkey.enabled;
        hotkey = HotkeyConfig::default();
        hotkey.enabled = was_enabled;
    }
    save_persisted_combo_config(&combo);
    save_persisted_hotkey_config(&hotkey);

    if let Ok(mut c) = CURRENT_COMBO_CONFIG.write() {
        *c = Some(combo);
    }
    if let Ok(mut h) = CURRENT_HOTKEY_CONFIG.write() {
        *h = Some(hotkey);
    }

    let tid = HOTKEY_THREAD_ID.load(Ordering::SeqCst);
    if tid != 0 {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
        if let Ok(mut slot) = HOTKEY_RELOAD_ACK.lock() {
            *slot = Some(tx);
        }
        let posted = unsafe {
            anti_lag_ffi::PostThreadMessageW(tid, WM_RELOAD_HOTKEY, 0, 0) != 0
        };
        if posted {
            if let Ok(res) = rx.recv_timeout(std::time::Duration::from_millis(800)) {
                res?;
            }
        }
    }

    Ok(())
}

#[command]
async fn set_hotkey_recording(recording: bool) -> Result<(), String> {
    HOTKEY_RECORDING_MODE.store(recording, Ordering::SeqCst);
    let tid = HOTKEY_THREAD_ID.load(Ordering::SeqCst);
    if tid != 0 {
        let msg = if recording { WM_PAUSE_HOTKEY } else { WM_RELOAD_HOTKEY };
        unsafe {
            anti_lag_ffi::PostThreadMessageW(tid, msg, 0, 0);
        }
    }
    Ok(())
}

#[command]
async fn clear_icon_cache(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        // Without this, two concurrent clicks race: both pick a task_name keyed only on
        // std::process::id() (same for both, since it's the same process), so the second
        // call's `/create /f` silently overwrites the first's task, the first's poll loop
        // then deletes what the second is depending on, and whichever call's poll times out
        // falls back to an elevated `start explorer.exe` — defeating the whole de-elevation
        // dance below and leaving the desktop/taskbar running as admin until logoff. Taking
        // the same lock spawn_console_task uses also stops this from racing SFC/DISM/WinSxS,
        // which don't expect Explorer to vanish mid-operation either.
        let _guard = acquire_console_lock(&lang)?;

        // Scoped to the current interactive session wherever possible.
        let session_id = current_session_id();
        let _ = kill_explorer_shell(session_id);

        // Explorer is already killed at this point — if the delete step below fails,
        // we still MUST restart Explorer before returning, or the user is left staring
        // at a blank desktop with no taskbar. `delete_ok` is captured instead of
        // propagating an error immediately, so the restart logic further down always runs.
        //
        // This used to be a single `cmd /c "attrib ... & del ... & del ... & del ..."`
        // chain trusting %userprofile%/%localappdata% directly — two problems: (1) cmd's
        // `&`-chaining only preserves the LAST command's exit code, and a `del` against a
        // non-matching wildcard exits 0, so the whole "did it fail" check downstream was
        // dead code that could basically never fire; (2) trusting the raw env vars for an
        // elevated recursive-ish delete is the same spoofing risk clear_temp was hardened
        // against (see real_user_profile_dir's doc comment) — a standard user's own
        // HKCU\Environment override would carry into this elevated process unchanged.
        // Deleting per-file in Rust and checking what's actually left afterwards avoids
        // both: it doesn't matter what any single delete's status was, only whether the
        // targets are actually gone.
        let profile = real_user_profile_dir()
            .unwrap_or_else(|| std::env::var("USERPROFILE").unwrap_or_default());
        let icon_cache_db = format!(r"{}\AppData\Local\IconCache.db", profile);
        let explorer_dir = format!(r"{}\AppData\Local\Microsoft\Windows\Explorer", profile);

        // IconCache.db doesn't exist at all on newer Windows builds (replaced by the
        // per-DPI iconcache_*.db files under Explorer\ below) — attrib/remove failing
        // because the file was never there isn't a failure.
        let _ = Command::new("attrib").args(["-h", &icon_cache_db]).creation_flags(CREATE_NO_WINDOW).status();
        let _ = remove_file_retrying(Path::new(&icon_cache_db));

        let mut wildcard_delete_failed = false;
        if let Ok(entries) = std::fs::read_dir(&explorer_dir) {
            for entry in entries.filter_map(|e| e.ok()) {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if (name.starts_with("iconcache") || name.starts_with("thumbcache"))
                    && remove_file_retrying(&entry.path()).is_err()
                {
                    wildcard_delete_failed = true;
                }
            }
        }
        let delete_ok = !Path::new(&icon_cache_db).exists() && !wildcard_delete_failed;

        restart_explorer_shell(session_id)?;

        if !delete_ok {
            return Err(tr(
                &lang,
                "Не удалось очистить кэш иконок.",
                "Не вдалося очистити кеш іконок.",
                "Failed to clear the icon cache.",
            ));
        }

        Ok(tr(&lang, "Кэш иконок очищен", "Кеш іконок очищено", "Icon cache cleared"))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn reset_stuck_update_reboot_flags(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = acquire_console_lock(&lang)?;

        // 1. Stop all Windows Update related services
        let stop_services = ["UsoSvc", "wuauserv", "bits", "dosvc", "WaaSMedicSvc"];
        for svc in &stop_services {
            let _ = Command::new("net")
                .args(["stop", svc, "/y"])
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }

        // 2. Kill orchestrator workers and notification tray processes holding store.db
        let kill_procs = ["MoUsoCoreWorker.exe", "MusNotification.exe", "usoclient.exe"];
        for proc_name in &kill_procs {
            let _ = Command::new("taskkill")
                .args(["/im", proc_name, "/f"])
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }

        // 3. Clear the Update Orchestrator database (store.db) and logs
        let program_data = trusted_program_data();
        let update_store = format!(r"{}\USOPrivate\UpdateStore", program_data);
        let _ = std::fs::remove_dir_all(&update_store);

        let uso_user_logs = format!(r"{}\USOShared\Logs\User", program_data);
        if let Ok(entries) = std::fs::read_dir(&uso_user_logs) {
            for entry in entries.filter_map(|e| e.ok()) {
                let _ = std::fs::remove_file(entry.path());
            }
        }

        // 4. Clear pending reboot and power override registry keys
        let keys_to_delete = [
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Auto Update\RebootRequired",
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Auto Update\Power",
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Orchestrator\RebootRequired",
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Reporting\RebootWatch",
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootPending",
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootInProgress",
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\PackagesPending",
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Orchestrator\InstallAtShutdown",
        ];

        for key_path in &keys_to_delete {
            if let Err(err) = reg_delete_tree_lenient(key_path) {
                if key_path.contains(r"Component Based Servicing\") {
                    let _ = take_hklm_key_ownership_and_delete(key_path);
                } else {
                    eprintln!("Failed to delete {}: {}", key_path, err);
                }
            }
        }

        let _ = reg_delete_value_lenient(
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Orchestrator\Diagnostics",
            "UpdateStateSnippet",
        );

        // 5. Clear temporary update downloads cache
        let sys_root = system_root();
        let download_dir = format!(r"{}\SoftwareDistribution\Download", sys_root);
        if let Ok(entries) = std::fs::read_dir(&download_dir) {
            for entry in entries.filter_map(|e| e.ok()) {
                let path = entry.path();
                if path.is_dir() {
                    let _ = std::fs::remove_dir_all(&path);
                } else {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }

        // 6. Restart update services
        let start_services = ["bits", "dosvc", "wuauserv", "UsoSvc"];
        for svc in &start_services {
            let _ = Command::new("net")
                .args(["start", svc])
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }

        // 7. Restart Start Menu UI host and Explorer shell
        let _ = Command::new("taskkill")
            .args(["/im", "StartMenuExperienceHost.exe", "/f"])
            .creation_flags(CREATE_NO_WINDOW)
            .status();

        let session_id = current_session_id();
        let _ = kill_explorer_shell(session_id);
        restart_explorer_shell(session_id)?;

        Ok(tr(
            &lang,
            "Флаги зависшей перезагрузки обновлений сброшены. Меню Пуск и Проводник обновлены.",
            "Прапори завислого перезавантаження оновлень скинуто. Меню Пуск і Провідник оновлено.",
            "Stuck update reboot flags cleared. Start menu and Explorer refreshed.",
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[command]
async fn empty_recycle_bin(drive: Option<String>, lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        // CHKDSK (with /f or /x) can take exclusive access to a volume — deleting from that
        // same volume's Recycle Bin while it's mid-check would otherwise just fail with a
        // confusing "volume in use" style error instead of a clean, understandable queue.
        let _guard = acquire_console_lock(&lang)?;
        let drive_input = drive.unwrap_or_else(|| "C:".to_string());
        let drive = match normalize_drive(&drive_input) {
            Some(d) => d,
            None => return Err(tr(&lang, "Некорректное имя диска", "Некоректне ім'я диска", "Invalid drive letter")),
        };

        if drive_type(&drive).is_none() {
            return Err(tr(
                &lang,
                "Указанный диск не найден или не подключён.",
                "Вказаний диск не знайдено або не підключено.",
                "The specified drive was not found or is not connected.",
            ));
        }

        // A mapped network drive's $Recycle.bin lives on the SERVER and holds a per-SID
        // folder for EVERY user of that share, not just this one — `rd /s /q` there deletes
        // other people's already-deleted files, not just the current user's. Refuse it
        // outright rather than let "empty my recycle bin" turn into deleting a coworker's.
        if matches!(drive_type(&drive), Some(4)) {
            return Err(tr(
                &lang,
                "Это сетевой диск — корзина на нём общая для всех пользователей сервера, WinZen её не трогает.",
                "Це мережевий диск — кошик на ньому спільний для всіх користувачів сервера, WinZen його не чіпає.",
                "This is a network drive — its Recycle Bin is shared by every user of that server, so WinZen won't touch it.",
            ));
        }

        // Uses the official Win32 Shell API (SHEmptyRecycleBinW) rather than shelling out to
        // `cmd /c rd /s /q`:
        // 1. Preserves NTFS ACLs and folder security descriptors on `$Recycle.bin`.
        // 2. Automatically updates the desktop Recycle Bin icon (full -> empty).
        // 3. Handles locked files and Shell change notifications cleanly.
        let root = format!("{}\\\0", drive);
        let root_w: Vec<u16> = root.encode_utf16().collect();
        // SHERB_NOCONFIRMATION = 0x00000001, SHERB_NOPROGRESSUI = 0x00000002, SHERB_NOSOUND = 0x00000004
        let flags = 0x00000001 | 0x00000002 | 0x00000004;
        let res = unsafe {
            windows::Win32::UI::Shell::SHEmptyRecycleBinW(
                windows::Win32::Foundation::HWND::default(),
                windows::core::PCWSTR::from_raw(root_w.as_ptr()),
                flags,
            )
        };
        if let Err(e) = res {
            let code = e.code().0 as u32;
            // When the Recycle Bin is already empty, Windows Shell API returns:
            // - 0x8000FFFF (E_UNEXPECTED / Catastrophic failure on Windows 10/11 with SHERB_NOCONFIRMATION)
            // - 0x80070002 (HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND))
            // - 0x80004005 (E_FAIL)
            // - 0x80070003 (HRESULT_FROM_WIN32(ERROR_PATH_NOT_FOUND))
            if !matches!(code, 0x8000FFFF | 0x80070002 | 0x80004005 | 0x80070003) {
                return Err(tr(
                    &lang,
                    &format!("Ошибка очистки корзины на диске {}: {}", drive, e),
                    &format!("Помилка очищення кошика на диску {}: {}", drive, e),
                    &format!("Failed to empty Recycle Bin on drive {}: {}", drive, e),
                ));
            }
        }

        Ok(tr(
            &lang,
            &format!("Корзина на диске {} очищена", drive),
            &format!("Кошик на диску {} очищено", drive),
            &format!("Recycle Bin on drive {} emptied", drive),
        ))
    }).await.map_err(|e| e.to_string())?
}

#[command]
fn run_cleanmgr(lang: String) -> Result<String, String> {
    // WinZen's whole process is already elevated via app.manifest, so routing this through
    // `powershell -Command "Start-Process ... -Verb RunAs"` bought nothing but a redundant
    // PowerShell spawn — cleanmgr.exe just inherits our own elevated token directly.
    let exe = format!(r"{}\System32\cleanmgr.exe", system_root());
    Command::new(&exe)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| tr(&lang, &format!("Ошибка запуска cleanmgr: {}", e), &format!("Помилка запуску cleanmgr: {}", e), &format!("Failed to start cleanmgr: {}", e)))?;
    Ok(tr(&lang, "Очистка диска запущена", "Очищення диска запущено", "Disk Cleanup started"))
}

#[command]
fn run_trim_optimization(lang: String) -> Result<String, String> {
    let exe = format!(r"{}\System32\dfrgui.exe", system_root());
    Command::new(&exe)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| tr(&lang, &format!("Ошибка запуска dfrgui: {}", e), &format!("Помилка запуску dfrgui: {}", e), &format!("Failed to start dfrgui: {}", e)))?;
    Ok(tr(&lang, "Оптимизация запущена", "Оптимізацію запущено", "Optimization started"))
}

#[command]
async fn apply_additional_tweaks(tweaks: Value, lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
    let _policy_guard = acquire_policy_lock();
    let mut cmds = vec![];
    let mut deletes: Vec<(&str, &str)> = vec![];

    if let Some(copilot) = tweaks.get("copilot").and_then(|v| v.as_bool()) {
        if copilot {
            cmds.push(vec![r"HKLM\SOFTWARE\Policies\Microsoft\Windows\WindowsCopilot", "TurnOffWindowsCopilot", "REG_DWORD", "1"]);
            cmds.push(vec![r"HKLM\SOFTWARE\Policies\Microsoft\Windows\WindowsCopilot", "AllowBingChat", "REG_DWORD", "0"]);
            cmds.push(vec![r"HKLM\SOFTWARE\Policies\Microsoft\Windows\WindowsCopilot", "AllowCopilotFeedback", "REG_DWORD", "0"]);
            cmds.push(vec![r"HKLM\SOFTWARE\Policies\Microsoft\AI", "DisableAI", "REG_DWORD", "1"]);
            cmds.push(vec![r"HKLM\SOFTWARE\Policies\Microsoft\Paint", "AllowAIFeatures", "REG_DWORD", "0"]);
            cmds.push(vec![r"HKCU\Software\Policies\Microsoft\Windows\WindowsCopilot", "TurnOffWindowsCopilot", "REG_DWORD", "1"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced", "ShowCopilotButton", "REG_DWORD", "0"]);
        } else {
            deletes.push((r"HKLM\SOFTWARE\Policies\Microsoft\Windows\WindowsCopilot", "TurnOffWindowsCopilot"));
            deletes.push((r"HKLM\SOFTWARE\Policies\Microsoft\Windows\WindowsCopilot", "AllowBingChat"));
            deletes.push((r"HKLM\SOFTWARE\Policies\Microsoft\Windows\WindowsCopilot", "AllowCopilotFeedback"));
            deletes.push((r"HKLM\SOFTWARE\Policies\Microsoft\AI", "DisableAI"));
            deletes.push((r"HKLM\SOFTWARE\Policies\Microsoft\Paint", "AllowAIFeatures"));
            deletes.push((r"HKCU\Software\Policies\Microsoft\Windows\WindowsCopilot", "TurnOffWindowsCopilot"));
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced", "ShowCopilotButton", "REG_DWORD", "1"]);
        }
    }
    if let Some(cortana) = tweaks.get("cortana").and_then(|v| v.as_bool()) {
        if cortana {
            cmds.push(vec![r"HKLM\SOFTWARE\Policies\Microsoft\Windows\Windows Search", "AllowCortana", "REG_DWORD", "0"]);
        } else {
            deletes.push((r"HKLM\SOFTWARE\Policies\Microsoft\Windows\Windows Search", "AllowCortana"));
        }
    }
    if let Some(sync) = tweaks.get("sync").and_then(|v| v.as_bool()) {
        if sync {
            cmds.push(vec![r"HKLM\Software\Policies\Microsoft\Windows\SettingSync", "DisableSettingSync", "REG_DWORD", "1"]);
            cmds.push(vec![r"HKLM\Software\Policies\Microsoft\Windows\SettingSync", "DisableSettingSyncUserOverride", "REG_DWORD", "1"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\SettingSync", "SyncPolicy", "REG_DWORD", "0"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\SettingSync\Groups\Personalization", "Enabled", "REG_DWORD", "0"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\SettingSync\Groups\BrowserSettings", "Enabled", "REG_DWORD", "0"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\SettingSync\Groups\Credentials", "Enabled", "REG_DWORD", "0"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\SettingSync\Groups\Language", "Enabled", "REG_DWORD", "0"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\SettingSync\Groups\Accessibility", "Enabled", "REG_DWORD", "0"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\SettingSync\Groups\Windows", "Enabled", "REG_DWORD", "0"]);
        } else {
            deletes.push((r"HKLM\Software\Policies\Microsoft\Windows\SettingSync", "DisableSettingSync"));
            deletes.push((r"HKLM\Software\Policies\Microsoft\Windows\SettingSync", "DisableSettingSyncUserOverride"));
            deletes.push((r"HKCU\Software\Microsoft\Windows\CurrentVersion\SettingSync", "SyncPolicy"));
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\SettingSync\Groups\Personalization", "Enabled", "REG_DWORD", "1"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\SettingSync\Groups\BrowserSettings", "Enabled", "REG_DWORD", "1"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\SettingSync\Groups\Credentials", "Enabled", "REG_DWORD", "1"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\SettingSync\Groups\Language", "Enabled", "REG_DWORD", "1"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\SettingSync\Groups\Accessibility", "Enabled", "REG_DWORD", "1"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\SettingSync\Groups\Windows", "Enabled", "REG_DWORD", "1"]);
        }
    }
    if let Some(diag) = tweaks.get("diag").and_then(|v| v.as_bool()) {
        if diag {
            cmds.push(vec![r"HKLM\SOFTWARE\Policies\Microsoft\Windows\AppPrivacy", "LetAppsAccessDiagnosticInfo", "REG_DWORD", "2"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\diagnosticInfo", "Value", "REG_SZ", "Deny"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\appDiagnostics", "Value", "REG_SZ", "Deny"]);
        } else {
            deletes.push((r"HKLM\SOFTWARE\Policies\Microsoft\Windows\AppPrivacy", "LetAppsAccessDiagnosticInfo"));
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\diagnosticInfo", "Value", "REG_SZ", "Allow"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\appDiagnostics", "Value", "REG_SZ", "Allow"]);
        }
    }
    if let Some(telemetry) = tweaks.get("telemetry").and_then(|v| v.as_bool()) {
        if telemetry {
            cmds.push(vec![r"HKLM\SOFTWARE\Policies\Microsoft\Windows\DataCollection", "AllowTelemetry", "REG_DWORD", "0"]);
            cmds.push(vec![r"HKLM\SOFTWARE\Policies\Microsoft\Windows\DataCollection", "AllowDeviceNameInTelemetry", "REG_DWORD", "0"]);
            cmds.push(vec![r"HKLM\SOFTWARE\Policies\Microsoft\SQMClient\Windows", "CEIPEnable", "REG_DWORD", "0"]);
            cmds.push(vec![r"HKLM\SOFTWARE\Policies\Microsoft\Windows\Windows Error Reporting", "Disabled", "REG_DWORD", "1"]);
            cmds.push(vec![r"HKLM\SOFTWARE\Policies\Microsoft\Windows\System", "EnableActivityFeed", "REG_DWORD", "0"]);
        } else {
            deletes.push((r"HKLM\SOFTWARE\Policies\Microsoft\Windows\DataCollection", "AllowTelemetry"));
            deletes.push((r"HKLM\SOFTWARE\Policies\Microsoft\Windows\DataCollection", "AllowDeviceNameInTelemetry"));
            deletes.push((r"HKLM\SOFTWARE\Policies\Microsoft\SQMClient\Windows", "CEIPEnable"));
            deletes.push((r"HKLM\SOFTWARE\Policies\Microsoft\Windows\Windows Error Reporting", "Disabled"));
            deletes.push((r"HKLM\SOFTWARE\Policies\Microsoft\Windows\System", "EnableActivityFeed"));
        }
    }
    if let Some(advertising) = tweaks.get("advertising").and_then(|v| v.as_bool()) {
        if advertising {
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\AdvertisingInfo", "Enabled", "REG_DWORD", "0"]);
            cmds.push(vec![r"HKLM\SOFTWARE\Policies\Microsoft\Windows\AdvertisingInfo", "DisabledByGroupPolicy", "REG_DWORD", "1"]);
        } else {
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\AdvertisingInfo", "Enabled", "REG_DWORD", "1"]);
            deletes.push((r"HKLM\SOFTWARE\Policies\Microsoft\Windows\AdvertisingInfo", "DisabledByGroupPolicy"));
        }
    }
    if let Some(keylogger) = tweaks.get("keylogger").and_then(|v| v.as_bool()) {
        if keylogger {
            cmds.push(vec![r"HKCU\Software\Microsoft\Input\TIPC", "Enabled", "REG_DWORD", "0"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\InputPersonalization", "RestrictImplicitTextCollection", "REG_DWORD", "1"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\InputPersonalization", "RestrictImplicitInkCollection", "REG_DWORD", "1"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\InputPersonalization\TrainedDataStore", "HarvestContacts", "REG_DWORD", "0"]);
        } else {
            cmds.push(vec![r"HKCU\Software\Microsoft\Input\TIPC", "Enabled", "REG_DWORD", "1"]);
            deletes.push((r"HKCU\Software\Microsoft\InputPersonalization", "RestrictImplicitTextCollection"));
            deletes.push((r"HKCU\Software\Microsoft\InputPersonalization", "RestrictImplicitInkCollection"));
            cmds.push(vec![r"HKCU\Software\Microsoft\InputPersonalization\TrainedDataStore", "HarvestContacts", "REG_DWORD", "1"]);
        }
    }
    if let Some(suggestions) = tweaks.get("suggestions").and_then(|v| v.as_bool()) {
        if suggestions {
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager", "SystemPaneSuggestionsEnabled", "REG_DWORD", "0"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager", "SoftLandingEnabled", "REG_DWORD", "0"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager", "SubscribedContent-338389Enabled", "REG_DWORD", "0"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager", "SubscribedContent-338393Enabled", "REG_DWORD", "0"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager", "SubscribedContent-353437Enabled", "REG_DWORD", "0"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\UserProfile\ExtensionManagers\UserEngagement\UserSettingState", "UserProfileEngagement_ShowPreExperienceHighlights", "REG_DWORD", "0"]);
        } else {
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager", "SystemPaneSuggestionsEnabled", "REG_DWORD", "1"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager", "SoftLandingEnabled", "REG_DWORD", "1"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager", "SubscribedContent-338389Enabled", "REG_DWORD", "1"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager", "SubscribedContent-338393Enabled", "REG_DWORD", "1"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager", "SubscribedContent-353437Enabled", "REG_DWORD", "1"]);
            cmds.push(vec![r"HKCU\Software\Microsoft\UserProfile\ExtensionManagers\UserEngagement\UserSettingState", "UserProfileEngagement_ShowPreExperienceHighlights", "REG_DWORD", "1"]);
        }
    }
    let mut success = 0;
    let mut failed = 0;
    if let Some(hiber_off) = tweaks.get("hibernation").and_then(|v| v.as_bool()) {
        let flag = if hiber_off { "off" } else { "on" };
        match Command::new("powercfg").args(["-h", flag]).creation_flags(CREATE_NO_WINDOW).status() {
            Ok(s) if s.success() => success += 1,
            _ => failed += 1,
        }
    }

    for (path, name) in deletes {
        match reg_delete_value_lenient(path, name) {
            Ok(()) => success += 1,
            Err(_) => failed += 1,
        }
    }

    for cmd in cmds {
        match reg_set_value(cmd[0], cmd[1], cmd[2], cmd[3]) {
            Ok(()) => success += 1,
            Err(_) => failed += 1,
        }
    }

    if success == 0 && failed == 0 {
        return Err(tr(&lang, "Не выбрано ни одной настройки.", "Не обрано жодного налаштування.", "No settings were selected."));
    }
    if success == 0 {
        return Err(tr(&lang, "Не удалось применить ни одну из выбранных настроек. Проверьте права администратора.", "Не вдалося застосувати жодне з обраних налаштувань. Перевірте права адміністратора.", "Failed to apply any of the selected settings. Check administrator rights."));
    }
    Ok(tr(
        &lang,
        &format!("Выбранные конфигурации применены: {} успешно, {} с ошибками.", success, failed),
        &format!("Обрані конфігурації застосовано: {} успішно, {} із помилками.", success, failed),
        &format!("Selected configurations applied: {} succeeded, {} failed.", success, failed),
    ))
    }).await.map_err(|e| e.to_string())?
}




#[command]
fn run_network_test(lang: String) -> Result<String, String> {
    // Раньше исход пинга определялся поиском английских фраз ("Request timed out" и т.п.)
    // в выводе ping — на русской Windows у ping локализованный вывод, и эти фразы никогда
    // не совпадали, из-за чего таймауты молча засчитывались как успех. Теперь используется
    // %errorlevel% самого ping — это не зависит от языка системы.
    let bat_content = r#"@echo off
cd /d "%~dp0"
chcp 65001 >nul
setlocal enabledelayedexpansion
title Ping monitor: google.com
color 0A
set "start_time=%date% %time%"
set /a success_count=0
set /a error_count=0
echo ------------------------------- >> %~dpn0.log
echo [INFO] Test started at %start_time% >> %~dpn0.log
echo ------------------------------- >> %~dpn0.log
echo [INFO] Test started at %start_time%
:loop
ping -n 1 -w 1500 1.1.1.1 >nul || ping -n 1 -w 1500 google.com >nul
if !errorlevel! == 0 (
    set /a success_count+=1
    echo [OK] Ping successful at !date! !time!
    echo [OK] Ping successful at !date! !time! >> %~dpn0.log
) else (
    set /a error_count+=1
    echo [ERROR] Ping failed at !date! !time!
    echo [ERROR] Ping failed at !date! !time! >> %~dpn0.log
)
:wait
choice /C QY /N /T 1 /D Y >nul
if errorlevel 2 goto loop
if errorlevel 1 goto end
:end
set "end_time=%date% %time%"
echo.
echo [INFO] Test ended at %end_time%
echo [INFO] Test ended at %end_time% >> %~dpn0.log
echo ---------------------------------
echo         FINAL REPORT
echo ---------------------------------
echo Start Time : %start_time%
echo End Time   : %end_time%
echo Errors     : %error_count%
echo ---------------------------------
echo Start Time : %start_time% >> %~dpn0.log
echo End Time   : %end_time% >> %~dpn0.log
echo Errors     : %error_count% >> %~dpn0.log
echo --------------------------------- >> %~dpn0.log
start notepad.exe %~dpn0.log
del /f /q "%~f0"
exit /b
"#;
    // WinZen's whole process runs elevated (High IL). %SystemRoot%\Temp is only protected
    // from *reading* other users' files, not from *creating* new ones (BUILTIN\Users has
    // Write+AppendData there) — a predictable filename lets an unprivileged process
    // pre-plant/replace net_test.bat between this write and the spawn below and get
    // arbitrary code executed with our elevated token. create_new() below refuses to write
    // through anything an attacker may have pre-created (including a symlink/junction), and
    // mixing the PID with a nanosecond timestamp (rather than the PID alone) keeps the name
    // from repeating across reboots when PIDs get recycled — the .bat also deletes itself
    // above once the interactive ping loop ends, so nothing accumulates in the meantime.
    // The log file the script writes to (`%~dpn0.log`, i.e. the .bat's own path with a .log
    // extension) inherits this same unpredictable name instead of a fixed "ping_log.txt" —
    // otherwise the elevated cmd's writes, and the elevated Notepad opened on it afterwards,
    // would both be pointed at whatever a lower-integrity process pre-planted at that fixed
    // path in the same shared %SystemRoot%\Temp directory.
    let windir = system_root();
    // Clean up orphaned .bat and .log files from prior runs in %SystemRoot%\Temp
    // (e.g. if the user closed the ping cmd window via the "X" button instead of 'Q',
    // or past .log files that never got deleted).
    let temp_dir = format!(r"{}\Temp", windir);
    if let Ok(entries) = std::fs::read_dir(&temp_dir) {
        for entry in entries.flatten() {
            if let Ok(file_name) = entry.file_name().into_string() {
                if file_name.starts_with("net_test_") && (file_name.ends_with(".bat") || file_name.ends_with(".log")) {
                    if let Ok(meta) = entry.metadata() {
                        let is_old = meta.modified()
                            .ok()
                            .and_then(|m| m.elapsed().ok())
                            .map(|d| d.as_secs() > 300)
                            .unwrap_or(false);
                        if is_old {
                            let _ = std::fs::remove_file(entry.path());
                        }
                    }
                }
            }
        }
    }

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let bat_path = format!(r"{}\Temp\net_test_{}_{}.bat", windir, std::process::id(), nanos);
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&bat_path)
            .map_err(|e| e.to_string())?;
        f.write_all(bat_content.as_bytes()).map_err(|e| e.to_string())?;
    }

    // Explicit "" title: if system_root() ever contained a space, Rust would quote
    // bat_path, and `start` treats a quoted first argument as its window-title parameter
    // instead of the command to run unless an explicit (even empty) title precedes it.
    Command::new("cmd")
        .args(["/c", "start", "", "cmd.exe", "/c", &bat_path])
        .spawn()
        .map_err(|e| e.to_string())?;

    Ok(tr(&lang, "Тест сети запущен", "Тест мережі запущено", "Network test started"))
}

#[command]
async fn reset_network(mode: String, lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
    // "hard" mode ends in a forced reboot — without this, it could fire in the middle of a
    // SFC/DISM/WinSxS/.NET servicing operation running on the console-lock path, and hard-
    // rebooting mid-DISM (especially mid-/ResetBase) is a well-known way to end up with a
    // wedged component store that then needs its own repair. This blocks the *reset* on
    // that lock too, not just the reboot, since "full"/"hard" netsh resets touching the
    // network stack while something else is mid-operation is its own (smaller) hazard.
    let _guard = acquire_console_lock(&lang)?;
    // Explicit allow-list instead of "anything not 'full' is 'hard'" — the latter meant a
    // typo, a stale frontend build, or a missing field would silently trigger the more
    // destructive branch (which ends in a forced reboot), not the safer default.
    let mode = match mode.as_str() {
        "soft" | "full" => "full",
        "hard" => "hard",
        _ => return Err(tr(&lang, "Некорректный режим сброса сети.", "Некоректний режим скидання мережі.", "Invalid network reset mode.")),
    };

    // Выполняем команды напрямую (процесс приложения уже элевирован через app.manifest),
    // без временного .bat и без видимого консольного окна.
    // ipconfig /release, /renew и nbtstat -RR намеренно исключены: на машинах с VPN/TAP-адаптерами
    // в состоянии "среда передачи недоступна" эти команды подолгу ждут ответа и создают
    // впечатление, что сброс завис. netcfg -d в Windows 10/11 не существует и просто выводит ошибку.
    // `netsh int ip reset all` and `netsh interface ipv4 reset` (verified on this
    // machine, `netsh int ip reset ?` -> "Параметры: нет") both hit the same `ip`
    // netsh context under two aliased names — `all` is not a valid parameter for
    // `reset` on Win10 1709+, so the `int ip reset all` form always failed, and even
    // fixed to drop `all` it would just run the same reset a second time. Each
    // protocol context is reset exactly once below, via its non-deprecated name.
    let commands: &[&[&str]] = if mode == "full" {
        &[
            &["netsh", "winsock", "reset"],
            &["netsh", "interface", "ipv4", "reset"],
            &["netsh", "interface", "ipv6", "reset"],
            &["netsh", "interface", "tcp", "reset"],
            &["netsh", "winhttp", "reset", "proxy"],
            &["ipconfig", "/flushdns"],
            &["ipconfig", "/registerdns"],
        ]
    } else {
        &[
            // `netsh interface reset all` doesn't exist as a command at all — verified:
            // "Команда interface reset all не найдена." (exit 1), so this line always
            // silently added one to `failed` and did nothing. Replaced with the real
            // per-protocol reset commands (also used by the "full" branch above).
            &["netsh", "interface", "ipv4", "reset"],
            &["netsh", "interface", "ipv6", "reset"],
            &["netsh", "winsock", "reset"],
            &["route", "-f"],
            &["ipconfig", "/registerdns"],
        ]
    };

    let mut success = 0;
    let mut failed = 0;
    for cmd in commands {
        let status = Command::new(cmd[0])
            .args(&cmd[1..])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        match status {
            Ok(s) if s.success() => success += 1,
            _ => failed += 1,
        }
    }

    if mode == "hard" && success > 0 {
        // Плановая перезагрузка через 60 секунд (было 15 — мало времени среагировать):
        // shutdown.exe сам покажет системное уведомление Windows с возможностью отмены
        // (shutdown /a), окно консоли не нужно.
        // Only schedule it if at least one reset command actually succeeded — rebooting the
        // user's machine when every single netsh call failed achieves nothing but downtime.
        let reboot_msg = tr(&lang, "WinZen: глубокий сброс сети завершен, перезагрузка через 60 секунд", "WinZen: глибоке скидання мережі завершено, перезавантаження через 60 секунд", "WinZen: deep network reset complete, restarting in 60 seconds");
        let _ = Command::new("shutdown")
            .args(["/r", "/t", "60", "/c", &reboot_msg])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        // The comment above claims this whole function is guarded against racing SFC/DISM/
        // WinSxS — true only up to the moment this function RETURNS, which is right now,
        // instantly releasing `_guard` (MutexGuard is !Send, so it can't be handed to a
        // thread that outlives this call to keep holding it). That would otherwise leave
        // the entire 60-second countdown wide open for one of those to start and then get
        // hard-rebooted out from under mid-operation. REBOOT_DEADLINE is a second, cheap
        // gate every acquire_console_lock call also checks — set it to "now + 60s" so
        // nothing new can start during the countdown even after this guard is gone.
        REBOOT_DEADLINE_EPOCH.store(
            monotonic_secs() + 60,
            std::sync::atomic::Ordering::SeqCst,
        );
        return Ok(tr(
            &lang,
            &format!("Глубокий сброс сети выполнен: {} успешно, {} с ошибками. Перезагрузка через 60 секунд для применения изменений.", success, failed),
            &format!("Глибоке скидання мережі виконано: {} успішно, {} із помилками. Перезавантаження через 60 секунд для застосування змін.", success, failed),
            &format!("Deep network reset complete: {} succeeded, {} failed. Restarting in 60 seconds to apply changes.", success, failed),
        ));
    }

    if mode == "hard" {
        return Err(tr(
            &lang,
            "Глубокий сброс сети не выполнен: все команды завершились с ошибкой. Перезагрузка отменена.",
            "Глибоке скидання мережі не виконано: усі команди завершилися з помилкою. Перезавантаження скасовано.",
            "Deep network reset failed: every command errored out. Reboot was not scheduled.",
        ));
    }

    Ok(tr(
        &lang,
        &format!("Сброс сети выполнен: {} успешно, {} с ошибками.", success, failed),
        &format!("Скидання мережі виконано: {} успішно, {} із помилками.", success, failed),
        &format!("Network reset complete: {} succeeded, {} failed.", success, failed),
    ))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn reset_firewall(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        // reset_network already takes this lock for its own netsh calls — a firewall reset
        // running concurrently with a network reset is two independent `netsh` processes
        // fighting over the same network stack configuration.
        let _guard = acquire_console_lock(&lang)?;
        let status = Command::new("netsh")
            .args(["advfirewall", "reset"])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map_err(|e| tr(&lang, &format!("Ошибка сброса брандмауэра: {}", e), &format!("Помилка скидання брандмауера: {}", e), &format!("Failed to reset firewall: {}", e)))?;
        if !status.success() {
            return Err(tr(&lang, "Не удалось сбросить брандмауэр.", "Не вдалося скинути брандмауер.", "Failed to reset the firewall."));
        }
        Ok(tr(&lang, "Брандмауэр Windows (Firewall) успешно сброшен к настройкам по умолчанию", "Брандмауер Windows (Firewall) успішно скинуто до налаштувань за замовчуванням", "Windows Firewall successfully reset to default settings"))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn flush_dns(lang: Option<String>) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let lang = lang.unwrap_or_else(|| "en".to_string());
        let status = Command::new("ipconfig")
            .arg("/flushdns")
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map_err(|e| e.to_string())?;
        if status.success() {
            Ok(tr(&lang, "Кэш сопоставителя DNS успешно очищен.", "Кеш DNS-розпізнавача успішно очищено.", "Successfully flushed the DNS Resolver Cache."))
        } else {
            Err(tr(&lang, "Не удалось очистить кэш сопоставителя DNS.", "Не вдалося очистити кеш DNS-розпізнавача.", "Failed to flush DNS Resolver Cache."))
        }
    }).await.map_err(|e| e.to_string())?
}

#[derive(Serialize)]
struct PowerScheme {
    name: String,
    guid: String,
    protected: bool,
}

/// Windows' built-in power plans keep these exact GUIDs on every machine (Microsoft-documented
/// constants), except "Ultimate Performance" — that one only exists as a hidden template until
/// `powercfg -duplicatescheme` copies it under a fresh, machine-specific GUID, so a duplicated
/// Ultimate Performance plan is NOT caught by this list and can be deleted like a custom one.
/// That's an acceptable gap: the four schemes here are the ones present, and thus deletable by
/// mistake, on essentially every Windows installation.
const SYSTEM_POWER_SCHEME_GUIDS: &[&str] = &[
    "381b4222-f694-41f0-9685-ff5bb260df2e", // Balanced / Сбалансированная
    "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c", // High performance / Высокая производительность
    "a1841308-3541-4fab-bc81-f71556f20b4a", // Power saver / Экономия энергии
    "e9a42b02-d5df-448d-aa00-03f14749eb61", // Ultimate Performance (undupelicated template)
];

fn is_system_power_scheme(guid: &str) -> bool {
    let guid = guid.to_lowercase();
    SYSTEM_POWER_SCHEME_GUIDS.iter().any(|g| *g == guid)
}

#[command]
async fn get_power_schemes(lang: String) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let output = Command::new("powercfg")
            .arg("/list")
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err(tr(&lang, "Не удалось получить список схем питания.", "Не вдалося отримати список схем живлення.", "Failed to get the list of power plans."));
        }

        let stdout = decode_oem_bytes(&output.stdout);
        // The name group is optional: a scheme with no name at all (no FriendlyName set —
        // can happen after importing a corrupt/empty .pow, or various edge cases) prints
        // with nothing in parentheses, not empty parentheses, so a regex that required them
        // silently dropped that scheme from the list entirely, made it impossible to select
        // or delete from the UI, and — if it happened to be the *active* one — left `active`
        // empty, which the frontend renders as the wrong plan appearing selected.
        // A bare "36 hex-or-dash characters" pattern isn't actually GUID-shaped — it also
        // matches the separator line `powercfg /list` prints (35 dashes on this machine,
        // one character from matching outright on another locale/build), which would turn
        // that line into a phantom power scheme rendered as a selectable/deletable plan.
        // Case-insensitive: powercfg's own output is lowercase, but a scheme imported from
        // a third-party tweaker's .pow file can carry an uppercase GUID, and this regex
        // (unlike delete_power_scheme's, which already accepts both) would otherwise just
        // silently drop that scheme out of the list instead of showing it.
        let re = power_scheme_list_re();

        let mut schemes = vec![];
        let mut active = String::new();

        for line in stdout.lines() {
            if let Some(caps) = re.captures(line) {
                let guid = caps[1].to_string();
                let mut name = caps.get(2).map(|m| m.as_str().to_string()).unwrap_or_else(|| {
                    if guid.eq_ignore_ascii_case(WINZEN_PERFORMANCE_GUID) {
                        "WinZen Performance".to_string()
                    } else if guid.eq_ignore_ascii_case(WINZEN_PERF_ALT_GUID) {
                        "WinZen Performance Alt".to_string()
                    } else {
                        guid.clone()
                    }
                });
                if schemes.iter().any(|s: &PowerScheme| s.name == name) {
                    name = format!("{} ({})", name, &guid[..8]);
                }
                if line.trim_end().ends_with('*') {
                    active = guid.clone();
                }
                let protected = is_system_power_scheme(&guid);
                schemes.push(PowerScheme { name, guid, protected });
            }
        }

        // Auto-heal ONLY a genuinely dangling reference — the active GUID was parsed
        // successfully (so we're confident about which scheme Windows claims is active)
        // but doesn't match ANY scheme actually listed, e.g. ActivePowerScheme still
        // pointing at something since deleted. Deliberately does NOT trigger just because
        // the active scheme lacks a display name (the `s.name == s.guid` fallback from the
        // optional-name regex above) — a nameless scheme is not a broken one, it still has
        // real, working power settings, and forcibly switching a user's active plan away
        // from something that's functioning correctly just because it was never given a
        // friendly name would be a far more disruptive "fix" than the cosmetic display gap
        // it would be solving. Also does NOT trigger on an empty `active` (no `*` marker
        // found at all) — that's just as likely to be our own parsing missing the marker as
        // it is a real absence of any active scheme, and forcing a scheme switch based on
        // uncertainty about our OWN parsing is presumptuous.
        if !active.is_empty() && !schemes.iter().any(|s| s.guid == active) {
            let balanced_guid = "381b4222-f694-41f0-9685-ff5bb260df2e";
            if schemes.iter().any(|s| s.guid == balanced_guid) {
                let _ = Command::new("powercfg")
                    .args(["/setactive", balanced_guid])
                    .creation_flags(CREATE_NO_WINDOW)
                    .status();
                active = balanced_guid.to_string();
            }
        }

        if schemes.is_empty() {
            return Err(tr(&lang, "Не найдено ни одной схемы питания.", "Не знайдено жодної схеми живлення.", "No power plans were found."));
        }

        Ok(json!({
            "schemes": schemes,
            "active": active
        }))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn set_active_power_scheme(guid: String, lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let status = Command::new("powercfg")
            .args(["/setactive", &guid])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map_err(|e| e.to_string())?;
        if !status.success() {
            return Err(tr(&lang, "Не удалось активировать схему питания.", "Не вдалося активувати схему живлення.", "Failed to activate the power plan."));
        }
        Ok(tr(&lang, "Схема успешно активирована!", "Схему успішно активовано!", "Power plan activated!"))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn import_power_scheme(lang: String) -> Result<String, String> {
    // Опирается на диалог выбора файла — время ожидания пользователя не ограничено,
    // поэтому обязательно уходит в отдельный поток.
    tauri::async_runtime::spawn_blocking(move || {
        // `rfd` runs the dialog in-process instead of shelling out to a PowerShell WinForms
        // script (as this used to) — no separate OEM-encoding concern for the returned path,
        // and no orphaned `powershell.exe` left holding an open dialog if the user closes
        // WinZen while it's up (the old approach's dialog process had no parent to die with).
        let Some(path) = rfd::FileDialog::new().add_filter("Power Scheme", &["pow"]).pick_file() else {
            return Err("__CANCELLED__".into());
        };
        let file_path = path.to_string_lossy().into_owned();

        // A file literally named ".pow" (empty stem) would otherwise rename the imported
        // scheme to an empty string via -changename below.
        let file_name = path.file_stem().filter(|s| !s.is_empty())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| tr(&lang, "Импортированная схема", "Імпортована схема", "Imported scheme"));
        let output = Command::new("powercfg")
            .args(["-import", &file_path])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err(tr(&lang, "Не удалось импортировать файл схемы питания.", "Не вдалося імпортувати файл схеми живлення.", "Failed to import the power scheme file."));
        }

        let stdout = decode_oem_bytes(&output.stdout);
        // Case-insensitive for the same reason as get_power_schemes' regex — powercfg's own
        // output is lowercase, but a hand-authored/edited .pow file's -import output isn't
        // guaranteed to be, and this used to just report "failed to read GUID" instead.
        let re = guid_extract_re();
        if let Some(caps) = re.captures(&stdout) {
            let guid = caps[1].to_string();
            Command::new("powercfg")
                .args(["-changename", &guid, &file_name])
                .creation_flags(CREATE_NO_WINDOW)
                .status()
                .map_err(|e| e.to_string())?;
            Ok(tr(&lang, "Профиль успешно импортирован", "Профіль успішно імпортовано", "Profile imported successfully"))
        } else {
            Err(tr(&lang, "Не удалось прочитать GUID после импорта", "Не вдалося прочитати GUID після імпорту", "Failed to read GUID after import"))
        }
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn export_power_scheme(guid: String, lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        // Same rationale as import_power_scheme — see comment there.
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Power Scheme", &["pow"])
            .set_file_name("scheme.pow")
            .save_file()
        else {
            return Err("__CANCELLED__".into());
        };
        let file_path = path.to_string_lossy().into_owned();

        let status = Command::new("powercfg")
            .args(["-export", &file_path, &guid])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map_err(|e| e.to_string())?;
        if !status.success() {
            return Err(tr(&lang, "Не удалось сохранить профиль питания.", "Не вдалося зберегти профіль живлення.", "Failed to save the power profile."));
        }
        Ok(tr(&lang, "Профиль сохранен!", "Профіль збережено!", "Profile saved!"))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn delete_power_scheme(guid: String, lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = match PERF_SCHEME_LOCK.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };

        if !guid_exact_re().is_match(&guid) {
            return Err(tr(&lang, "Некорректный идентификатор схемы.", "Некоректний ідентифікатор схеми.", "Invalid scheme identifier."));
        }
        if is_system_power_scheme(&guid) {
            return Err(tr(&lang, "Нельзя удалить системную схему Windows.", "Не можна видалити системну схему Windows.", "System Windows power plans can't be deleted."));
        }

        // Only switch away from the scheme being deleted if it's ACTUALLY the currently
        // active one. This used to run `/setactive Balanced` unconditionally before every
        // single delete — silently kicking the user's REAL active power plan (whatever it
        // was: High Performance, a custom scheme, anything) back to Balanced even when
        // deleting a completely unrelated, inactive scheme. `/getactivescheme`'s GUID is
        // plain ASCII, safe to match directly without the OEM-codepage concerns that apply
        // to plan names.
        if let Ok(active_output) = Command::new("powercfg")
            .arg("/getactivescheme")
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            let active_text = decode_oem_bytes(&active_output.stdout);
            let guid_re = guid_extract_re();
            let is_currently_active = guid_re
                .find(&active_text)
                .is_some_and(|m| m.as_str().eq_ignore_ascii_case(&guid));
            if is_currently_active {
                let _ = Command::new("powercfg")
                    .args(["/setactive", "381b4222-f694-41f0-9685-ff5bb260df2e"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .status();
            }
        }

        let status = Command::new("powercfg")
            .args(["-delete", &guid])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map_err(|e| e.to_string())?;

        if !status.success() {
            return Err(tr(&lang, "Не удалось удалить схему питания.", "Не вдалося видалити схему живлення.", "Failed to delete the power plan."));
        }

        // Best-effort cleanup, only attempted AFTER powercfg itself reported success: some
        // garbage-imported schemes (e.g. from a corrupt/empty .pow) can leave a phantom
        // registry subkey behind even once powercfg says the delete succeeded. Never run
        // this when the delete failed — that would silently wipe registry data powercfg had
        // its own reason not to remove.
        let hklm = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE);
        if let Ok(schemes_key) = hklm.open_subkey_with_flags(r"SYSTEM\CurrentControlSet\Control\Power\User\PowerSchemes", winreg::enums::KEY_WRITE) {
            let _ = schemes_key.delete_subkey_all(&guid);
        }

        Ok(tr(&lang, "Схема питания удалена", "Схему живлення видалено", "Power plan deleted"))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn get_hybrid_power_config(
    scheme_guid: Option<String>,
    lang: String,
) -> Result<hybrid_power::HybridPowerState, String> {
    tauri::async_runtime::spawn_blocking(move || {
        hybrid_power::get_hybrid_power_config(scheme_guid, &lang)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[command]
async fn apply_hybrid_power_config(
    req: hybrid_power::ApplyHybridPowerRequest,
    lang: String,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        hybrid_power::apply_hybrid_power_config(req, &lang)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[command]
async fn apply_hybrid_power_preset(
    scheme_guid: Option<String>,
    preset: String,
    apply_to_dc: bool,
    lang: String,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        hybrid_power::apply_hybrid_power_preset(scheme_guid, preset, apply_to_dc, &lang)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[command]
async fn reset_hybrid_cpu_settings(
    scheme_guid: Option<String>,
    lang: String,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        hybrid_power::reset_hybrid_cpu_settings(scheme_guid, &lang)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[command]
async fn hard_reset_power_config(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || hybrid_power::hard_reset_power_config(&lang))
        .await
        .map_err(|e| e.to_string())?
}

#[command]
async fn create_limiter_power_scheme(
    base_template: String,
    lang: String,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        hybrid_power::create_limiter_power_scheme(&base_template, &lang)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[command]
fn ai_get_config() -> ai::keystore::AiConfigInfo {
    ai::keystore::global().info()
}

#[command]
fn ai_set_settings(settings: ai::keystore::AiSettings) -> Result<ai::keystore::AiConfigInfo, String> {
    ai::keystore::global().set_settings(settings)
}

#[command]
fn ai_add_api_key(key: String, provider: Option<String>) -> Result<ai::keystore::AiConfigInfo, String> {
    ai::keystore::global().add_key(&key, provider.as_deref())
}

#[command]
fn ai_remove_api_key(key_id: String, provider: Option<String>) -> Result<ai::keystore::AiConfigInfo, String> {
    ai::keystore::global().remove_key(&key_id, provider.as_deref())
}

#[command]
fn ai_clear_api_keys(provider: Option<String>) -> Result<ai::keystore::AiConfigInfo, String> {
    ai::keystore::global().clear_keys(provider.as_deref())
}

fn ai_endpoint(
    provider: Option<String>, base_url: Option<String>,
) -> Result<(Option<ai::compat::Protocol>, Option<String>, Vec<String>), String> {
    let store = ai::keystore::global();
    let settings = store.settings();
    let protocol = ai::compat::Protocol::parse(provider.as_deref().unwrap_or(&settings.provider));
    let base = protocol.map(|p| {
        let saved = ai::keystore::base_for(&settings, p);
        ai::compat::normalize_base(base_url.as_deref().unwrap_or(saved), saved)
    }).transpose()?;
    let keys = store.keys(protocol, base.as_deref());
    if keys.is_empty() {
        return Err("Add an API key for this endpoint first.".into());
    }
    Ok((protocol, base, keys))
}

#[command]
async fn ai_list_models(
    provider: Option<String>,
    base_url: Option<String>,
) -> Result<Vec<ai::client::ModelOption>, String> {
    let (protocol, base, keys) = ai_endpoint(provider, base_url)?;
    let client = ai::client::build_probe_http_client().map_err(|e| e.to_string())?;
    let mut last_err = String::from("No API key responded.");
    for key in keys {
        let result = match (protocol, base.as_deref()) {
            (Some(protocol), Some(base)) => ai::client::list_compatible_models(&client, protocol, base, &key).await,
            _ => ai::client::list_gemini_models(&client, &key).await,
        };
        match result {
            Ok(mut models) => {
                models.sort_by(|a, b| a.id.cmp(&b.id));
                return Ok(models);
            }
            Err(e @ (ai::client::LlmError::Unauthorized(_) | ai::client::LlmError::RateLimited(_))) => {
                last_err = e.to_string();
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(last_err)
}

#[command]
async fn ai_probe_models(
    models: Vec<String>,
    provider: Option<String>,
    base_url: Option<String>,
) -> Result<Vec<ai::client::ModelProbeResult>, String> {
    let (protocol, base, keys) = ai_endpoint(provider, base_url)?;
    if let (Some(protocol), Some(base)) = (protocol, base.as_deref()) {
        Ok(ai::client::probe_compatible_models(protocol, base, &keys, &models).await)
    } else {
        let client = ai::client::build_http_client().map_err(|e| e.to_string())?;
        Ok(ai::client::probe_gemini_models(&client, &keys, &models).await)
    }
}

#[command]
fn ai_list_chats() -> Vec<ai::memory::AiChatSummary> {
    ai::memory::list_chats()
}

#[command]
fn ai_create_chat(title: Option<String>) -> Result<ai::memory::AiChatSession, String> {
    ai::memory::create_chat(title)
}

#[command]
fn ai_load_chat(chat_id: String) -> Result<ai::memory::AiChatSession, String> {
    ai::memory::load_chat(&chat_id)
}

#[command]
fn ai_delete_chat(chat_id: String) -> Result<(), String> {
    ai::memory::delete_chat(&chat_id)
}

#[command]
fn ai_wipe_all_memory() -> Result<usize, String> {
    ai::memory::wipe_all_memory()
}

#[command]
async fn ai_send_message(
    app: tauri::AppHandle,
    run_id: String,
    chat_id: Option<String>,
    user_text: String,
    lang: String,
) -> Result<ai::agent::AiSendResponse, String> {
    ai::agent::send_message(app, run_id, chat_id, user_text, lang).await
}

#[command]
async fn ai_execute_proposed_op(op: ai::os_tools::CustomAiOp) -> Result<String, String> {
    ai::os_tools::execute_custom_op(&op).await
}

#[repr(C)]
#[allow(clippy::upper_case_acronyms)]
struct ANIMATIONINFO {
    cb_size: u32,
    i_min_animate: i32,
}

#[link(name = "user32")]
extern "system" {
    fn SystemParametersInfoW(
        ui_action: u32,
        ui_param: u32,
        pv_param: *mut std::ffi::c_void,
        f_win_ini: u32,
    ) -> i32;
    fn SendMessageTimeoutW(
        h_wnd: isize,
        msg: u32,
        w_param: usize,
        l_param: isize,
        fu_flags: u32,
        u_timeout: u32,
        lpdw_result: *mut usize,
    ) -> isize;
}

#[command]
async fn apply_visual_effects_preset(mode: String, lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let is_opt = mode == "optimized";

        // 1. Registry configurations
        let reg_ops = if is_opt {
            vec![
                (r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\VisualEffects", "VisualFXSetting", "REG_DWORD", "3"),
                (r"HKCU\Control Panel\Desktop\WindowMetrics", "MinAnimate", "REG_SZ", "0"),
                (r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced", "TaskbarAnimations", "REG_DWORD", "0"),
                (r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced", "IconsOnly", "REG_DWORD", "0"),
                (r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced", "ListviewAlphaSelect", "REG_DWORD", "1"),
                (r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced", "ListviewShadow", "REG_DWORD", "0"),
                (r"HKCU\Software\Microsoft\Windows\DWM", "EnableAeroPeek", "REG_DWORD", "1"),
                (r"HKCU\Software\Microsoft\Windows\DWM", "AlwaysHibernateThumbnails", "REG_DWORD", "1"),
                (r"HKCU\Control Panel\Desktop", "DragFullWindows", "REG_SZ", "1"),
                (r"HKCU\Control Panel\Desktop", "FontSmoothing", "REG_SZ", "2"),
                (r"HKCU\Control Panel\Desktop", "FontSmoothingType", "REG_DWORD", "2"),
                (r"HKCU\Control Panel\Desktop", "UserPreferencesMask", "REG_BINARY", "90 12 07 80 10 00 00 00"),
            ]
        } else {
            vec![
                (r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\VisualEffects", "VisualFXSetting", "REG_DWORD", "0"),
                (r"HKCU\Control Panel\Desktop\WindowMetrics", "MinAnimate", "REG_SZ", "1"),
                (r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced", "TaskbarAnimations", "REG_DWORD", "1"),
                (r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced", "IconsOnly", "REG_DWORD", "0"),
                (r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced", "ListviewAlphaSelect", "REG_DWORD", "1"),
                (r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced", "ListviewShadow", "REG_DWORD", "1"),
                (r"HKCU\Software\Microsoft\Windows\DWM", "EnableAeroPeek", "REG_DWORD", "1"),
                (r"HKCU\Software\Microsoft\Windows\DWM", "AlwaysHibernateThumbnails", "REG_DWORD", "0"),
                (r"HKCU\Control Panel\Desktop", "DragFullWindows", "REG_SZ", "1"),
                (r"HKCU\Control Panel\Desktop", "FontSmoothing", "REG_SZ", "2"),
                (r"HKCU\Control Panel\Desktop", "FontSmoothingType", "REG_DWORD", "2"),
                (r"HKCU\Control Panel\Desktop", "UserPreferencesMask", "REG_BINARY", "9E 1E 07 80 12 00 00 00"),
            ]
        };

        for (path, name, rtype, val) in reg_ops {
            let _ = reg_set_value(path, name, rtype, val);
        }

        // 2. Realtime Win32 SystemParametersInfo updates & DWM broadcast
        unsafe {
            let mut anim = ANIMATIONINFO {
                cb_size: std::mem::size_of::<ANIMATIONINFO>() as u32,
                i_min_animate: if is_opt { 0 } else { 1 },
            };
            let _ = SystemParametersInfoW(0x0049, anim.cb_size, &mut anim as *mut _ as *mut std::ffi::c_void, 3);
            #[allow(clippy::manual_dangling_ptr)]
            let val_ptr = if is_opt { std::ptr::null_mut() } else { 1 as *mut std::ffi::c_void };
            let _ = SystemParametersInfoW(0x1013, 0, val_ptr, 3); // SPI_SETMENUFADE
            let _ = SystemParametersInfoW(0x1019, 0, val_ptr, 3); // SPI_SETTOOLTIPFADE
            let _ = SystemParametersInfoW(0x1005, 0, val_ptr, 3); // SPI_SETCOMBOBOXANIMATION
            let _ = SystemParametersInfoW(0x1007, 0, val_ptr, 3); // SPI_SETLISTBOXSMOOTHSCROLLING
            let _ = SystemParametersInfoW(0x1043, 0, val_ptr, 3); // SPI_SETCLIENTAREAANIMATION
            let _ = SystemParametersInfoW(0x1015, 0, val_ptr, 3); // SPI_SETSELECTIONFADE
            #[allow(clippy::manual_dangling_ptr)]
            let _ = SystemParametersInfoW(0x1025, 0, 1 as *mut std::ffi::c_void, 3); // SPI_SETDROPSHADOW = 1
            let _ = SystemParametersInfoW(0x0025, 1, std::ptr::null_mut(), 3); // SPI_SETDRAGFULLWINDOWS = 1
            let _ = SystemParametersInfoW(0x004B, 1, std::ptr::null_mut(), 3); // SPI_SETFONTSMOOTHING = 1

            let mut result: usize = 0;
            let _ = SendMessageTimeoutW(-1, 0x001A, 0, 0, 2, 1000, &mut result);
        }

        if is_opt {
            Ok(tr(
                &lang,
                "⚡ Оптимизированный пресет визуальных эффектов (База) успешно применен!",
                "⚡ Оптимізований пресет візуальних ефектів (База) успішно застосовано!",
                "⚡ Optimized visual effects preset (Base) successfully applied!",
            ))
        } else {
            Ok(tr(
                &lang,
                "🔄 Заводские визуальные эффекты Windows по умолчанию восстановлены.",
                "🔄 Заводські візуальні ефекти Windows за замовчуванням відновлено.",
                "🔄 Default Windows visual effects successfully restored.",
            ))
        }
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn get_visual_effects_status() -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let hkcu = match winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER).open_subkey(r"Control Panel\Desktop\WindowMetrics") {
            Ok(k) => k,
            Err(_) => return Ok("default".to_string()),
        };
        let min_animate: String = hkcu.get_value("MinAnimate").unwrap_or_else(|_| "1".to_string());
        
        let adv = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
            .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced")
            .ok();
        let taskbar_anim: u32 = adv.and_then(|k| k.get_value("TaskbarAnimations").ok()).unwrap_or(1);

        if min_animate == "0" && taskbar_anim == 0 {
            Ok("optimized".to_string())
        } else {
            Ok("default".to_string())
        }
    }).await.map_err(|e| e.to_string())?
}

#[command]
fn open_performance_options(lang: String) -> Result<String, String> {
    Command::new("SystemPropertiesPerformance.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| tr(&lang, &format!("Ошибка запуска параметров быстродействия: {}", e), &format!("Помилка запуску параметрів швидкодії: {}", e), &format!("Failed to open Performance Options: {}", e)))?;
    Ok(tr(&lang, "Параметры быстродействия открыты", "Параметри швидкодії відкрито", "Performance Options opened"))
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct BitlockerProtectorEntry {
    pub drive: String,
    pub success: bool,
    pub recovery_passwords: Vec<String>,
    pub key_ids: Vec<String>,
    pub raw_output: String,
    pub message: String,
    pub has_any_protector: bool,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct BitlockerProtectorsReport {
    pub drives: Vec<BitlockerProtectorEntry>,
    pub all_keys: Vec<String>,
    pub clipboard_text: String,
}

fn parse_bitlocker_protectors(raw: &str) -> (Vec<String>, Vec<String>) {
    let re_key = bitlocker_key_re();
    let re_id = bitlocker_id_re();

    let mut keys = Vec::new();
    for cap in re_key.captures_iter(raw) {
        if let Some(m) = cap.get(1) {
            let key = m.as_str().to_string();
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
    }

    let mut ids = Vec::new();
    for cap in re_id.captures_iter(raw) {
        if let Some(m) = cap.get(0) {
            let id = m.as_str().to_string();
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }

    (keys, ids)
}

fn copy_to_clipboard_core(text: &str) -> Result<(), String> {
    if text.is_empty() {
        return Ok(());
    }
    use std::io::Write;
    let mut child = Command::new("clip")
        .stdin(std::process::Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| e.to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    let _ = child.wait();
    Ok(())
}

#[command]
fn copy_to_clipboard(text: String) -> Result<(), String> {
    copy_to_clipboard_core(&text)
}

#[command]
async fn get_bitlocker_protectors(drives: Vec<String>, lang: String) -> Result<BitlockerProtectorsReport, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if !manage_bde_available() {
            return Err(bitlocker_unavailable_message(&lang));
        }

        let mut target_drives = Vec::new();
        for d in &drives {
            if let Some(nd) = normalize_drive(d) {
                if !target_drives.contains(&nd) {
                    target_drives.push(nd);
                }
            }
        }

        if target_drives.is_empty() {
            return Err(tr(&lang, "Не выбрано ни одного диска.", "Не обрано жодного диска.", "No drives were selected."));
        }

        let is_single = target_drives.len() == 1;
        let mut entries = Vec::with_capacity(target_drives.len());
        let mut all_keys = Vec::new();

        for drive in &target_drives {
            let output = Command::new("manage-bde")
                .args(["-protectors", "-get", drive])
                .creation_flags(CREATE_NO_WINDOW)
                .output();

            let (full_raw, is_ok) = match output {
                Ok(out) => {
                    let stdout = decode_oem_bytes(&out.stdout).trim().to_string();
                    let stderr = decode_oem_bytes(&out.stderr).trim().to_string();
                    let raw = if !stdout.is_empty() && !stderr.is_empty() {
                        format!("{}\n{}", stdout, stderr)
                    } else if !stdout.is_empty() {
                        stdout
                    } else {
                        stderr
                    };
                    (raw, out.status.success())
                }
                Err(e) => (format!("Error executing manage-bde: {}", e), false),
            };

            let (keys, ids) = parse_bitlocker_protectors(&full_raw);
            for k in &keys {
                if !all_keys.contains(k) {
                    all_keys.push(k.clone());
                }
            }

            let has_keys = !keys.is_empty();
            let has_any_protector = has_keys
                || full_raw.to_lowercase().contains("tpm")
                || full_raw.to_lowercase().contains("numerical password")
                || full_raw.to_lowercase().contains("числовой пароль")
                || full_raw.to_lowercase().contains("password")
                || full_raw.to_lowercase().contains("пароль");

            let message = if has_keys {
                tr(&lang, &format!("Найдено ключей восстановления: {}", keys.len()), &format!("Знайдено ключів відновлення: {}", keys.len()), &format!("Recovery keys found: {}", keys.len()))
            } else if has_any_protector {
                tr(&lang, "Диск защищен BitLocker (TPM/пароль), но 48-значный числовой ключ не задан.", "Диск захищено BitLocker (TPM/пароль), але 48-значний числовий ключ не задано.", "Drive is protected by BitLocker (TPM/password), but numerical recovery key is not configured.")
            } else {
                tr(&lang, "Шифрование не активно или ключи не найдены.", "Шифрування не активне або ключі не знайдені.", "BitLocker is not active or no key protectors found.")
            };

            entries.push(BitlockerProtectorEntry {
                drive: drive.clone(),
                success: is_ok && (has_keys || has_any_protector),
                recovery_passwords: keys,
                key_ids: ids,
                raw_output: full_raw,
                message,
                has_any_protector,
            });
        }

        let clipboard_text = if is_single {
            let entry = &entries[0];
            if !entry.recovery_passwords.is_empty() {
                if entry.recovery_passwords.len() == 1 {
                    entry.recovery_passwords[0].clone()
                } else {
                    format!("[{}]\n{}", entry.drive, entry.recovery_passwords.join("\n"))
                }
            } else {
                format!("[{}] {}", entry.drive, entry.message)
            }
        } else {
            let mut lines = Vec::new();
            lines.push(tr(
                &lang,
                "=== Ключи восстановления BitLocker (WinZen) ===",
                "=== Ключі відновлення BitLocker (WinZen) ===",
                "=== BitLocker Recovery Keys (WinZen) ===",
            ));
            for entry in &entries {
                lines.push(format!("\n[{}]", entry.drive));
                if !entry.recovery_passwords.is_empty() {
                    for (idx, k) in entry.recovery_passwords.iter().enumerate() {
                        let id_str = entry.key_ids.get(idx).map(|id| format!(" (ID: {})", id)).unwrap_or_default();
                        lines.push(format!(
                            "  {}: {}{}",
                            tr(&lang, "Ключ восстановления", "Ключ відновлення", "Recovery Key"),
                            k,
                            id_str
                        ));
                    }
                } else {
                    lines.push(format!("  {}", entry.message));
                }
            }
            lines.join("\n")
        };

        let _ = copy_to_clipboard_core(&clipboard_text);

        Ok(BitlockerProtectorsReport {
            drives: entries,
            all_keys,
            clipboard_text,
        })
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn add_bitlocker_recovery_password(drive: String, lang: String) -> Result<BitlockerProtectorEntry, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if !manage_bde_available() {
            return Err(bitlocker_unavailable_message(&lang));
        }
        let drive = match normalize_drive(&drive) {
            Some(d) => d,
            None => return Err(tr(&lang, "Некорректное имя диска", "Некоректне ім'я диска", "Invalid drive letter")),
        };

        // Safety guard: never add protectors to an unencrypted drive.
        // On Windows 11, adding protectors pre-provisions BitLocker on unencrypted drives,
        // causing Windows to try to turn on encryption with TPM and pop up errors on every boot!
        if let Ok(st) = Command::new("manage-bde").args(["-status", &drive]).creation_flags(CREATE_NO_WINDOW).output() {
            let st_txt = decode_oem_bytes(&st.stdout).to_lowercase();
            let is_unprotected = (st_txt.contains("fully decrypted") || st_txt.contains("полностью расшифровано") || st_txt.contains("повністю розшифровано") || st_txt.contains("vollständig entschlüsselt") || st_txt.contains("entièrement déchiffré") || st_txt.contains("totalmente descifrado"))
                || (st_txt.contains("protection off") || st_txt.contains("защита отключена") || st_txt.contains("захист вимкнено") || st_txt.contains("schutz deaktiviert") || st_txt.contains("schutz aus") || st_txt.contains("désactivée") || st_txt.contains("desactivada"))
                || (st_txt.contains("0.0%") || st_txt.contains("0,0%") || st_txt.contains("0.0 %") || st_txt.contains("0,0 %") || st_txt.contains(" 0%") || st_txt.contains(": 0%"));
            let is_protected = st_txt.contains("protection on") || st_txt.contains("защита включена") || st_txt.contains("захист увімкнено") || st_txt.contains("schutz aktiviert") || st_txt.contains("schutz ein") || st_txt.contains("activée") || st_txt.contains("activada")
                || st_txt.contains("100.0%") || st_txt.contains("100,0%") || st_txt.contains("100%");
            if is_unprotected && !is_protected {
                return Err(tr(
                    &lang,
                    "Диск не зашифрован (защита BitLocker выключена). Нельзя создавать ключ для незашифрованного диска, иначе Windows начнет навязывать BitLocker при перезагрузке.",
                    "Диск не зашифровано (захист BitLocker вимкнено). Не можна створювати ключ для незашифрованого диска, інакше Windows почне нав'язувати BitLocker після перезавантаження.",
                    "Drive is not encrypted (BitLocker is off). Cannot generate a recovery key for an unencrypted drive as it initiates BitLocker pre-provisioning on boot.",
                ));
            }
        }

        let output = Command::new("manage-bde")
            .args(["-protectors", "-add", &drive, "-RecoveryPassword"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| e.to_string())?;

        let stdout = decode_oem_bytes(&output.stdout).trim().to_string();
        let stderr = decode_oem_bytes(&output.stderr).trim().to_string();
        let full_raw = if !stdout.is_empty() && !stderr.is_empty() {
            format!("{}\n{}", stdout, stderr)
        } else if !stdout.is_empty() {
            stdout
        } else {
            stderr
        };

        let (keys, ids) = parse_bitlocker_protectors(&full_raw);
        let success = output.status.success() && !keys.is_empty();
        let message = if success {
            tr(&lang, "Новый 48-значный ключ восстановления успешно создан и добавлен к диску.", "Новий 48-значний ключ відновлення успішно створено та додано до диска.", "New 48-digit recovery key created and added to drive.")
        } else {
            tr(&lang, &format!("Не удалось создать ключ: {}", full_raw), &format!("Не вдалося створити ключ: {}", full_raw), &format!("Failed to create recovery key: {}", full_raw))
        };

        if let Some(first_key) = keys.first() {
            let _ = copy_to_clipboard_core(first_key);
        }

        Ok(BitlockerProtectorEntry {
            drive,
            success,
            recovery_passwords: keys.clone(),
            key_ids: ids,
            raw_output: full_raw,
            message,
            has_any_protector: !keys.is_empty(),
        })
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn check_bitlocker_status(drive: String, lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if !manage_bde_available() {
            return Err(bitlocker_unavailable_message(&lang));
        }
        let drive = match normalize_drive(&drive) {
            Some(d) => d,
            None => return Err(tr(&lang, "Некорректное имя диска", "Некоректне ім'я диска", "Invalid drive letter")),
        };
        let output = Command::new("manage-bde")
            .args(["-status", &drive])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| e.to_string())?;
        let stdout = decode_oem_bytes(&output.stdout).trim().to_string();
        if !output.status.success() || stdout.is_empty() {
            return Err(tr(&lang, "Не удалось получить статус BitLocker для этого диска.", "Не вдалося отримати статус BitLocker для цього диска.", "Failed to get BitLocker status for this drive."));
        }
        Ok(stdout)
    }).await.map_err(|e| e.to_string())?
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BitlockerVolumeAction {
    /// Encrypted / protected / encrypting / locked / unknown state -> run `manage-bde -off`.
    Decrypt,
    /// Decryption was paused -> run `manage-bde -resume`.
    ResumeDecrypt,
    /// Decryption is already actively running in the background -> skip `-off` to avoid 0x80310059.
    AlreadyDecrypting,
    /// Provably unencrypted (0%, no AES cipher, protection off, unlocked) or unsupported volume.
    SkipAlreadyDecrypted,
}

/// Parses the percentage from `manage-bde -status` indented property lines (`0,0%`, `100.0%`, `%0,0`).
fn parse_bitlocker_percentage(raw: &str) -> Option<f64> {
    for line in raw.lines() {
        // Property lines in `manage-bde -status` are indented and follow `Label: value`.
        // Requiring leading whitespace prevents volume labels like `[100% Disk]` from matching.
        if !line.starts_with(' ') && !line.starts_with('\t') {
            continue;
        }
        let Some((_, rhs)) = line.rsplit_once(':') else {
            continue;
        };
        let trimmed = rhs.trim();
        let Some(num_part) = trimmed
            .strip_suffix('%')
            .or_else(|| trimmed.strip_prefix('%'))
            .map(str::trim)
        else {
            continue;
        };
        if num_part.is_empty()
            || !num_part.chars().all(|c| c.is_ascii_digit() || c == '.' || c == ',')
        {
            continue;
        }
        if let Ok(pct) = num_part.replace(',', ".").parse::<f64>() {
            return Some(pct);
        }
    }
    None
}

/// Classifies a single volume's `manage-bde -status <drive>` output without false skips on
/// "Waiting for Activation" (Protection Off while >0% encrypted) or locked/unknown volumes.
fn classify_bitlocker_status_output(
    status_ok: bool,
    stdout: &str,
    stderr: &str,
    multi_drive_mode: bool,
) -> BitlockerVolumeAction {
    if !status_ok || stdout.trim().is_empty() {
        // In "All Drives" mode, skip unready media (empty card readers) or non-BitLocker volumes.
        if multi_drive_mode {
            let err_lower = format!("{}\n{}", stdout, stderr).to_lowercase();
            if err_lower.contains("0x80070015")
                || err_lower.contains("0x80310008")
                || err_lower.contains("0x80310018")
                || err_lower.contains("not supported")
                || err_lower.contains("does not support")
                || err_lower.contains("cannot be locked")
                || err_lower.contains("not activated")
                || err_lower.contains("не поддерживается")
                || err_lower.contains("не підтримується")
                || err_lower.contains("device is not ready")
                || err_lower.contains("устройство не готово")
                || err_lower.contains("пристрій не готовий")
            {
                return BitlockerVolumeAction::SkipAlreadyDecrypted;
            }
        }
        return BitlockerVolumeAction::Decrypt;
    }

    let mut props_lower = String::new();
    let mut has_aes_cipher = false;
    let mut is_locked = false;
    for line in stdout.lines() {
        if !line.starts_with(' ') && !line.starts_with('\t') {
            continue;
        }
        if let Some((_, rhs)) = line.rsplit_once(':') {
            let vt = rhs.trim();
            let vl = vt.to_lowercase();
            if matches!(
                vl.as_str(),
                "locked" | "заблокировано" | "заблоковано" | "gesperrt" | "verrouillé" | "bloqueado"
            ) {
                is_locked = true;
            }
            let vu = vt.to_ascii_uppercase();
            if vu.contains("AES 128")
                || vu.contains("AES 256")
                || vu.contains("XTS-AES")
                || vu.contains("AES-CBC")
            {
                has_aes_cipher = true;
            }
            props_lower.push_str(&vl);
            props_lower.push('\n');
        }
    }

    if props_lower.contains("decryption paused")
        || props_lower.contains("расшифровка приостановлена")
        || props_lower.contains("дешифрование приостановлено")
        || props_lower.contains("розшифрування призупинено")
        || props_lower.contains("entschlüsselung angehalten")
        || props_lower.contains("entschlüsselung pausiert")
        || props_lower.contains("déchiffrement suspendu")
        || props_lower.contains("déchiffrement en pause")
        || props_lower.contains("descifrado en pausa")
    {
        return BitlockerVolumeAction::ResumeDecrypt;
    }

    if props_lower.contains("decryption in progress")
        || props_lower.contains("идет расшифровка")
        || props_lower.contains("выполняется расшифровка")
        || props_lower.contains("выполняется дешифрование")
        || props_lower.contains("розшифрування триває")
        || props_lower.contains("триває розшифрування")
        || props_lower.contains("виконується дешифрування")
        || props_lower.contains("entschlüsselung wird ausgeführt")
        || props_lower.contains("déchiffrement en cours")
        || props_lower.contains("descifrado en curso")
    {
        return BitlockerVolumeAction::AlreadyDecrypting;
    }

    let is_protection_on = props_lower.contains("protection on")
        || props_lower.contains("защита включена")
        || props_lower.contains("захист увімкнено")
        || props_lower.contains("schutz aktiviert")
        || props_lower.contains("schutz ein")
        || props_lower.contains("protection activée")
        || props_lower.contains("protección activada");

    if is_protection_on || is_locked || has_aes_cipher {
        return BitlockerVolumeAction::Decrypt;
    }

    match parse_bitlocker_percentage(stdout) {
        Some(pct) if pct > 0.001 => BitlockerVolumeAction::Decrypt,
        Some(_) => BitlockerVolumeAction::SkipAlreadyDecrypted,
        None => BitlockerVolumeAction::Decrypt,
    }
}

fn inspect_bitlocker_drive(drive: &str, multi_drive_mode: bool) -> BitlockerVolumeAction {
    // Win32 DriveType: 4 = network, 5 = CD-ROM, 6 = RAM disk cannot be BitLocker volumes.
    if matches!(drive_type(drive), Some(4..=6)) {
        return BitlockerVolumeAction::SkipAlreadyDecrypted;
    }

    let output = match Command::new("manage-bde")
        .args(["-status", drive])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        Ok(o) => o,
        Err(_) => return BitlockerVolumeAction::Decrypt,
    };

    let stdout = decode_oem_bytes(&output.stdout);
    let stderr = decode_oem_bytes(&output.stderr);
    classify_bitlocker_status_output(output.status.success(), &stdout, &stderr, multi_drive_mode)
}

/// Restores BDESVC from Disabled (Start=4) back to Manual/Demand (Start=3) before running
/// `manage-bde -off/-resume` so previously disabled service state doesn't fail decryption.
fn ensure_bdesvc_not_disabled() {
    use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ};
    if let Ok(key) = winreg::RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(r"SYSTEM\CurrentControlSet\Services\BDESVC", KEY_READ)
    {
        if matches!(key.get_value::<u32, _>("Start"), Ok(4)) {
            let _ = Command::new("sc")
                .args(["config", "BDESVC", "start=", "demand"])
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
    }
}

/// Blocks Windows auto-encryption without disabling BDESVC (which `manage-bde` and background
/// decryption/recovery across reboots depend on).
fn disable_bitlocker_auto_encrypt_policies() {
    let _ = reg_set_value(
        r"HKLM\SOFTWARE\Policies\Microsoft\FVE",
        "PreventDeviceEncryption",
        "REG_DWORD",
        "1",
    );
    for task in [
        r"\Microsoft\Windows\BitLocker\BitLocker Encrypt All Drives",
        r"\Microsoft\Windows\BitLocker\BitLocker MDM policy Refresh",
    ] {
        let _ = Command::new("schtasks")
            .args(["/change", "/tn", task, "/disable"])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
}

#[command]
async fn decrypt_bitlocker(drives: Vec<String>, lang: String, silent: Option<bool>) -> Result<String, String> {
    let silent = silent.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        let mut normalized_drives = Vec::with_capacity(drives.len());
        for d in &drives {
            match normalize_drive(d) {
                Some(nd) => {
                    if !normalized_drives.contains(&nd) {
                        normalized_drives.push(nd);
                    }
                }
                None => return Err(tr(&lang, &format!("Некорректное имя диска: {}", d), &format!("Некоректне ім'я диска: {}", d), &format!("Invalid drive letter: {}", d))),
            }
        }
        let drives = normalized_drives;
        if drives.is_empty() {
            return Err(tr(&lang, "Не выбрано ни одного диска.", "Не обрано жодного диска.", "No drives were selected."));
        }

        // Checked before touching anything else: on an edition without BitLocker (Home),
        // proceeding further used to permanently write a machine-wide registry policy
        // (below) and then fail anyway — disabling the one encryption feature that edition
        // *does* have (automatic Device Encryption) for an operation that was never going
        // to succeed.
        if !manage_bde_available() {
            return Err(bitlocker_unavailable_message(&lang));
        }

        // Acquired before any policy/registry write so a rejected call (another console task
        // already running) leaves machine state untouched. spawn_console_task_locked skips
        // re-acquiring since we hold `_guard` here.
        let _guard = acquire_console_lock(&lang)?;

        // Pre-filter via `manage-bde -status` so unencrypted drives in "All Drives" mode don't
        // trigger spurious errors from `manage-bde -off` and active decryptions aren't aborted.
        let multi_drive_mode = drives.len() > 1;
        let mut pending: Vec<(String, BitlockerVolumeAction)> = Vec::new();
        let mut already_decrypting_count = 0usize;
        for d in &drives {
            match inspect_bitlocker_drive(d, multi_drive_mode) {
                BitlockerVolumeAction::SkipAlreadyDecrypted => {}
                BitlockerVolumeAction::AlreadyDecrypting => already_decrypting_count += 1,
                action @ (BitlockerVolumeAction::Decrypt | BitlockerVolumeAction::ResumeDecrypt) => {
                    pending.push((d.clone(), action));
                }
            }
        }

        disable_bitlocker_auto_encrypt_policies();

        if pending.is_empty() {
            if already_decrypting_count > 0 {
                return Ok(tr(
                    &lang,
                    "Дешифровка BitLocker уже выполняется в фоне.",
                    "Дешифрування BitLocker уже виконується у фоні.",
                    "BitLocker decryption is already in progress in the background.",
                ));
            }
            return if drives.len() == 1 {
                Ok(tr(
                    &lang,
                    &format!("Диск {} не зашифрован (BitLocker не активен).", drives[0]),
                    &format!("Диск {} не зашифровано (BitLocker не активний).", drives[0]),
                    &format!("Drive {} is not encrypted (BitLocker is not active).", drives[0]),
                ))
            } else {
                Ok(tr(
                    &lang,
                    "Все выбранные диски уже расшифрованы (BitLocker не активен).",
                    "Усі обрані диски вже розшифровано (BitLocker не активний).",
                    "All selected drives are already decrypted (BitLocker is not active).",
                ))
            };
        }

        ensure_bdesvc_not_disabled();

        let sys_drive = system_root().chars().take(2).collect::<String>().to_uppercase();

        // Order data drives first, then system OS drive last.
        // BitLocker refuses to decrypt the OS drive while secondary data drives are still
        // dependent on its keys for auto-unlock.
        let mut ordered_targets = Vec::with_capacity(pending.len());
        for item in &pending {
            if item.0 != sys_drive {
                ordered_targets.push(item.clone());
            }
        }
        for item in &pending {
            if item.0 == sys_drive {
                ordered_targets.push(item.clone());
            }
        }

        // Note: Do NOT call `manage-bde -protectors -delete` immediately after `-off`, and do
        // NOT stop/disable BDESVC. `manage-bde -off` runs asynchronously and automatically removes
        // all key protectors once decryption completes; stopping BDESVC mid-conversion breaks
        // active monitoring, future `manage-bde` commands, and reboot recovery.
        if silent {
            let mut success = 0usize;
            let mut failed = 0usize;
            let mut last_err_code: Option<i32> = None;

            for (drive, action) in &ordered_targets {
                if *action == BitlockerVolumeAction::Decrypt && *drive == sys_drive {
                    // Clear auto-unlock keys on OS volume first so Windows doesn't reject with 0x80310029.
                    let _ = Command::new("manage-bde")
                        .args(["-autounlock", "-ClearAllKeys", drive])
                        .creation_flags(CREATE_NO_WINDOW)
                        .status();
                }
                let flag = match action {
                    BitlockerVolumeAction::ResumeDecrypt => "-resume",
                    _ => "-off",
                };
                let status = Command::new("manage-bde")
                    .args([flag, drive])
                    .creation_flags(CREATE_NO_WINDOW)
                    .status();
                match status {
                    Ok(s) if s.success() => success += 1,
                    Ok(s) => {
                        failed += 1;
                        if let Some(code) = s.code() {
                            last_err_code = Some(code);
                        }
                    }
                    Err(_) => failed += 1,
                }
            }
            if success == 0 && already_decrypting_count == 0 {
                if last_err_code == Some(-2144272343) || last_err_code == Some(0x80310029u32 as i32) {
                    return Err(tr(
                        &lang,
                        "Не удалось отключить BitLocker: для дисков данных включена автоматическая разблокировка (код 0x80310029). Очистите привязки авторазблокировки или расшифруйте диски данных.",
                        "Не вдалося вимкнути BitLocker: для дисків даних увімкнено автоматичне розблокування (код 0x80310029). Очистьте прив'язки авторозблокування або розшифруйте диски даних.",
                        "Failed to disable BitLocker: auto-unlock is enabled for data drives (code 0x80310029). Clear auto-unlock associations or decrypt data drives first.",
                    ));
                }
                return Err(tr(&lang, "Не удалось запустить дешифровку ни для одного диска.", "Не вдалося запустити дешифрування для жодного диска.", "Failed to start decryption for any drive."));
            }

            let total_active = success + already_decrypting_count;
            Ok(tr(
                &lang,
                &format!("Дешифровка BitLocker запущена: {} успешно, {} с ошибками.", total_active, failed),
                &format!("Дешифрування BitLocker запущено: {} успішно, {} із помилками.", total_active, failed),
                &format!("BitLocker decryption started: {} succeeded, {} failed.", total_active, failed),
            ))
        } else {
            // Preserve the exact non-zero exit code across all `manage-bde` commands without letting
            // any trailing cleanup overwrite `!errorlevel!`.
            let drive_label = tr(&lang, "Диск", "Диск", "Drive");
            let mut body = String::from("set bde_rc=0");
            for (idx, (drive, action)) in ordered_targets.iter().enumerate() {
                if idx > 0 {
                    body.push_str(" & echo.");
                }
                if *action == BitlockerVolumeAction::Decrypt && *drive == sys_drive {
                    body.push_str(&format!(
                        " & echo {} {} & manage-bde -autounlock -ClearAllKeys {} >nul 2>&1 & manage-bde -off {} & (if !errorlevel! neq 0 set bde_rc=!errorlevel!)",
                        drive_label, drive, drive, drive
                    ));
                } else if *action == BitlockerVolumeAction::ResumeDecrypt {
                    body.push_str(&format!(
                        " & echo {} {} & manage-bde -resume {} & (if !errorlevel! neq 0 set bde_rc=!errorlevel!)",
                        drive_label, drive, drive
                    ));
                } else {
                    body.push_str(&format!(
                        " & echo {} {} & manage-bde -off {} & (if !errorlevel! neq 0 set bde_rc=!errorlevel!)",
                        drive_label, drive, drive
                    ));
                }
            }
            body.push_str(" & (if !bde_rc! equ 0 (call ) else (cmd /c exit /b !bde_rc!))");
            spawn_console_task_locked(&lang, "ОТКЛЮЧЕНИЕ BitLocker", "ВИМКНЕННЯ BitLocker", "DISABLING BitLocker", "0C", &body, silent)?;
            Ok(tr(&lang, "Дешифровка BitLocker запущена (выполняется в фоне).", "Дешифрування BitLocker запущено (виконується у фоні).", "BitLocker decryption started (running in background)."))
        }
    }).await.map_err(|e| e.to_string())?
}

#[command]
fn open_bitlocker_panel(lang: String) -> Result<String, String> {
    if manage_bde_available() {
        let exe = format!(r"{}\System32\control.exe", system_root());
        Command::new(&exe)
            .arg("/name")
            .arg("Microsoft.BitLockerDriveEncryption")
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| e.to_string())?;
    } else {
        // The BitLocker Control Panel applet isn't registered on editions without
        // BitLocker (Home) — `control /name ...` would still "successfully" launch
        // control.exe itself and report "Panel opened" while showing the user an empty
        // "This item is not available" page. Point at the Home-equivalent feature instead.
        Command::new("cmd")
            .args(["/c", "start", "", "ms-settings:deviceencryption"])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    Ok(tr(&lang, "Панель открыта", "Панель відкрито", "Panel opened"))
}

fn windows_product_version_for_build(current_build: u32) -> &'static str {
    // Microsoft leaves ProductName as "Windows 10 ..." in HKLM\...\CurrentVersion
    // even on Windows 11 (build >= 22000), so ProductName cannot be trusted.
    if current_build < 22000 { "Windows 10" } else { "Windows 11" }
}

#[command]
async fn pause_windows_updates(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let _policy_guard = acquire_policy_lock();
        #[repr(C)]
        #[allow(clippy::upper_case_acronyms)]
        struct SYSTEMTIME {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            milliseconds: u16,
        }
        extern "system" {
            fn GetSystemTime(lpSystemTime: *mut SYSTEMTIME);
        }

        let st = unsafe {
            let mut st = std::mem::zeroed::<SYSTEMTIME>();
            GetSystemTime(&mut st);
            st
        };
        let start_time = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            st.year, st.month, st.day, st.hour, st.minute, st.second
        );
        let end_time = "2099-12-31T23:59:59Z";

        // Read current OS DisplayVersion and build number (Windows 10 vs Windows 11)
        let cur_ver_key = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
            .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");

        let (display_ver, current_build) = if let Ok(ref k) = cur_ver_key {
            let dv = k.get_value::<String, _>("DisplayVersion").unwrap_or_else(|_| "22H2".to_string());
            let cb = k.get_value::<String, _>("CurrentBuild").ok().and_then(|b| b.parse::<u32>().ok()).unwrap_or(19045);
            (dv, cb)
        } else {
            ("22H2".to_string(), 19045)
        };

        let product_version = windows_product_version_for_build(current_build);

        let mut errors = Vec::new();

        // 1. Group Policy - TargetReleaseVersion (Microsoft Enterprise Freeze)
        let gpo_wu = r"HKLM\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate";
        if let Err(e) = reg_set_value(gpo_wu, "TargetReleaseVersion", "REG_DWORD", "1") {
            errors.push(format!("TargetReleaseVersion: {}", e));
        }
        if let Err(e) = reg_set_value(gpo_wu, "TargetReleaseVersionInfo", "REG_SZ", &display_ver) {
            errors.push(format!("TargetReleaseVersionInfo: {}", e));
        }
        if let Err(e) = reg_set_value(gpo_wu, "ProductVersion", "REG_SZ", product_version) {
            errors.push(format!("ProductVersion: {}", e));
        }

        // 2. Group Policy - AutoUpdate (AU) Policy: NoAutoUpdate & AUOptions = 2 (Notify only)
        let gpo_au = r"HKLM\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU";
        if let Err(e) = reg_set_value(gpo_au, "NoAutoUpdate", "REG_DWORD", "1") {
            errors.push(format!("NoAutoUpdate: {}", e));
        }
        if let Err(e) = reg_set_value(gpo_au, "AUOptions", "REG_DWORD", "2") {
            errors.push(format!("AUOptions: {}", e));
        }
        if let Err(e) = reg_set_value(gpo_au, "ScheduledInstallDay", "REG_DWORD", "0") {
            errors.push(format!("ScheduledInstallDay: {}", e));
        }

        // 3. UX Settings - Legal 10-year limit override and pause timestamps
        let u_path = r"HKLM\SOFTWARE\Microsoft\WindowsUpdate\UX\Settings";
        let _ = reg_set_value(u_path, "FlightSettingsMaxPauseDays", "REG_DWORD", "3650");
        let ux_entries = [
            ("PauseFeatureUpdatesStartTime", start_time.as_str()),
            ("PauseFeatureUpdatesEndTime", end_time),
            ("PauseQualityUpdatesStartTime", start_time.as_str()),
            ("PauseQualityUpdatesEndTime", end_time),
            ("PauseUpdatesStartTime", start_time.as_str()),
            ("PauseUpdatesExpiryTime", end_time),
        ];
        for (key, val) in ux_entries {
            let _ = reg_set_value(u_path, key, "REG_SZ", val);
        }

        // 4. Delivery Optimization P2P ban to prevent background peer downloading
        let do_path = r"HKLM\SOFTWARE\Policies\Microsoft\Windows\DeliveryOptimization";
        let _ = reg_set_value(do_path, "DODownloadMode", "REG_DWORD", "0");

        if errors.len() >= 3 {
            return Err(tr(
                &lang,
                "Не удалось применить политики заморозки. Проверьте права администратора.",
                "Не вдалося застосувати політики заморожування. Перевірте права адміністратора.",
                "Failed to apply update freeze policies. Check administrator rights.",
            ));
        }

        Ok(tr(
            &lang,
            "Обновления заморожены",
            "Оновлення заморожено",
            "Updates frozen",
        ))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn resume_windows_updates(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let _policy_guard = acquire_policy_lock();
        // 1. Remove AU Policies
        let gpo_au = r"HKLM\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU";
        let _ = reg_delete_value_lenient(gpo_au, "NoAutoUpdate");
        let _ = reg_delete_value_lenient(gpo_au, "AUOptions");
        let _ = reg_delete_value_lenient(gpo_au, "ScheduledInstallDay");

        // 2. Remove TargetReleaseVersion GPO
        let gpo_wu = r"HKLM\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate";
        let _ = reg_delete_value_lenient(gpo_wu, "TargetReleaseVersion");
        let _ = reg_delete_value_lenient(gpo_wu, "TargetReleaseVersionInfo");
        let _ = reg_delete_value_lenient(gpo_wu, "ProductVersion");

        // 3. Remove UX Settings pause keys
        let u_path = r"HKLM\SOFTWARE\Microsoft\WindowsUpdate\UX\Settings";
        let _ = reg_delete_value_lenient(u_path, "PauseFeatureUpdatesStartTime");
        let _ = reg_delete_value_lenient(u_path, "PauseFeatureUpdatesEndTime");
        let _ = reg_delete_value_lenient(u_path, "PauseQualityUpdatesStartTime");
        let _ = reg_delete_value_lenient(u_path, "PauseQualityUpdatesEndTime");
        let _ = reg_delete_value_lenient(u_path, "PauseUpdatesStartTime");
        let _ = reg_delete_value_lenient(u_path, "PauseUpdatesExpiryTime");
        let _ = reg_delete_value_lenient(u_path, "FlightSettingsMaxPauseDays");

        // 4. Remove DeliveryOptimization override
        let do_path = r"HKLM\SOFTWARE\Policies\Microsoft\Windows\DeliveryOptimization";
        let _ = reg_delete_value_lenient(do_path, "DODownloadMode");

        Ok(tr(
            &lang,
            "Заморозка снята",
            "Заморожування знято",
            "Updates resumed",
        ))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn reset_group_policy(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        // `gpupdate /force` re-reads (now-empty) policy templates — running this at the same
        // time as another CONSOLE_LOCK-guarded operation that also writes machine policy
        // could have its own writes stepped on. Doesn't fully close the race against
        // apply_additional_tweaks (those don't take this lock either,
        // a larger change), but stops it from overlapping with anything that does.
        let _guard = acquire_console_lock(&lang)?;
        let windir = system_root();
        let gp_path = format!(r"{}\System32\GroupPolicy", windir);
        let gpu_path = format!(r"{}\System32\GroupPolicyUsers", windir);

        // A missing directory (ErrorKind::NotFound) is normal — this machine may never
        // have had per-user policy data. Only a real failure (locked file, permissions)
        // should stop us from reporting success.
        let is_real_failure = |r: &std::io::Result<()>| matches!(r, Err(e) if e.kind() != std::io::ErrorKind::NotFound);
        let gp_result = fs::remove_dir_all(&gp_path);
        let gpu_result = fs::remove_dir_all(&gpu_path);

        Command::new("gpupdate")
            .arg("/force")
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map_err(|e| e.to_string())?;

        if is_real_failure(&gp_result) || is_real_failure(&gpu_result) {
            return Err(tr(
                &lang,
                "Не удалось полностью удалить файлы политик (возможно, заняты другим процессом). Попробуйте после перезагрузки.",
                "Не вдалося повністю видалити файли політик (можливо, зайняті іншим процесом). Спробуйте після перезавантаження.",
                "Failed to fully delete the policy files (they may be locked by another process). Try again after a restart.",
            ));
        }

        Ok(tr(&lang, "Политики сброшены", "Політики скинуто", "Policies reset"))
    }).await.map_err(|e| e.to_string())?
}

#[command]
fn open_gpedit(lang: String) -> Result<String, String> {
    // gpedit.msc doesn't exist on Home editions. `mmc.exe gpedit.msc` still launches mmc.exe
    // itself successfully (so `.spawn()` alone can't tell), leaving the user with a green
    // "opened" toast next to an MMC error box saying the snap-in can't be found.
    let msc = format!(r"{}\System32\gpedit.msc", system_root());
    if !Path::new(&msc).exists() {
        return Err(tr(
            &lang,
            "Редактор локальной групповой политики недоступен в этой редакции Windows (например, Windows Home).",
            "Редактор локальної групової політики недоступний у цій редакції Windows (наприклад, Windows Home).",
            "The Local Group Policy Editor isn't available on this edition of Windows (e.g. Windows Home).",
        ));
    }
    let mmc = format!(r"{}\System32\mmc.exe", system_root());
    Command::new(&mmc)
        .arg(&msc)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(tr(&lang, "gpedit открыт", "gpedit відкрито", "gpedit opened"))
}

#[derive(serde::Serialize)]
struct EditionComponentsStatus {
    gpedit_installed: bool,
    store_installed: bool,
    os_caption: String,
    edition_id: String,
    is_home_edition: bool,
    is_ltsc_edition: bool,
}

#[command]
fn get_edition_components_status() -> Result<EditionComponentsStatus, String> {
    use winreg::enums::*;
    let windir = system_root();
    let gpedit_installed = std::path::Path::new(&format!(r"{}\System32\gpedit.msc", windir)).exists();

    // Check Microsoft Store in AppxAllUserStore
    let mut store_installed = false;
    if let Ok(hklm) = winreg::RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Appx\AppxAllUserStore\Applications")
    {
        for key in hklm.enum_keys().flatten() {
            if key.contains("Microsoft.WindowsStore") {
                store_installed = true;
                break;
            }
        }
    }
    if !store_installed {
        let sys_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
        let windows_apps = format!(r"{}\Program Files\WindowsApps", sys_drive);
        if let Ok(entries) = std::fs::read_dir(&windows_apps) {
            for entry in entries.flatten() {
                if entry.file_name().to_string_lossy().contains("Microsoft.WindowsStore") {
                    store_installed = true;
                    break;
                }
            }
        }
    }

    // Read OS info
    let (os_caption, edition_id) = {
        let mut name = String::from("Windows");
        let mut ed = String::new();
        if let Ok(key) = winreg::RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
        {
            if let Ok(val) = key.get_value::<String, _>("ProductName") {
                name = val;
            }
            if let Ok(val) = key.get_value::<String, _>("EditionID") {
                ed = val;
            }
        }
        (name, ed)
    };

    let name_lower = os_caption.to_lowercase();
    let ed_lower = edition_id.to_lowercase();
    let is_home_edition = ed_lower.contains("core") || name_lower.contains("home");
    let is_ltsc_edition = ed_lower.contains("enterprises") || ed_lower.contains("iotenterprises") || name_lower.contains("ltsc");

    Ok(EditionComponentsStatus {
        gpedit_installed,
        store_installed,
        os_caption,
        edition_id,
        is_home_edition,
        is_ltsc_edition,
    })
}

#[command]
async fn install_gpedit_home(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let windir = system_root();
        let packages_dir = format!(r"{}\servicing\Packages", windir);

        let mut mum_files: Vec<String> = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&packages_dir) {
            for entry in entries.flatten() {
                let fname = entry.file_name().to_string_lossy().to_string();
                if (fname.starts_with("Microsoft-Windows-GroupPolicy-ClientExtensions-Package~")
                    || fname.starts_with("Microsoft-Windows-GroupPolicy-ClientTools-Package~")
                    || fname.starts_with("Microsoft-Windows-GroupPolicy-ClientTools-merged-Package~"))
                    && fname.ends_with(".mum")
                {
                    mum_files.push(entry.path().to_string_lossy().to_string());
                }
            }
        }

        if mum_files.is_empty() {
            return Err(tr(
                &lang,
                "Пакеты Group Policy не найдены в хранилище компонентов Windows (%SystemRoot%\\servicing\\Packages).",
                "Пакети Group Policy не знайдені у сховищі компонентів Windows (%SystemRoot%\\servicing\\Packages).",
                "Group Policy packages not found in Windows servicing store (%SystemRoot%\\servicing\\Packages).",
            ));
        }

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let bat_path = std::path::PathBuf::from(format!(r"{}\Temp\winzen_gpedit_{}_{}.bat", windir, std::process::id(), nanos));

        let mut bat_content = String::from("@echo off\r\nchcp 65001 >nul\r\n");
        bat_content.push_str("echo ============================================================\r\n");
        bat_content.push_str(&format!("echo   {}\r\n", tr(&lang, "Установка Редактора групповых политик (gpedit.msc)", "Встановлення Редактора групових політик (gpedit.msc)", "Installing Local Group Policy Editor (gpedit.msc)")));
        bat_content.push_str("echo ============================================================\r\necho.\r\n");

        for pkg in &mum_files {
            bat_content.push_str(&format!("dism.exe /Online /NoRestart /Add-Package:\"{}\"\r\n", pkg));
        }

        bat_content.push_str("\r\necho.\r\n");
        bat_content.push_str(&format!("if exist \"{}\\System32\\gpedit.msc\" (\r\n", windir));
        bat_content.push_str(&format!("    echo [OK] {}\r\n", tr(&lang, "gpedit.msc успешно установлен в System32!", "gpedit.msc успішно встановлено до System32!", "gpedit.msc successfully installed into System32!")));
        bat_content.push_str(") else (\r\n");
        bat_content.push_str(&format!("    echo [!] {}\r\n", tr(&lang, "Установка пакетов завершена. Если gpedit.msc не появился, перезагрузите ПК.", "Встановлення пакетів завершено. Якщо gpedit.msc не з'явився, перезавантажте ПК.", "Package installation finished. If gpedit.msc does not appear, please reboot your PC.")));
        bat_content.push_str(")\r\n");
        bat_content.push_str("del /f /q \"%~f0\" >nul 2>&1\r\n");

        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&bat_path)
                .map_err(|e| e.to_string())?;
            f.write_all(bat_content.as_bytes()).map_err(|e| e.to_string())?;
        }

        let body = format!("call \"{}\"", bat_path.to_string_lossy());
        spawn_console_task(&lang, "УСТАНОВКА GPEDIT.MSC (WINDOWS HOME)", "ВСТАНОВЛЕННЯ GPEDIT.MSC (WINDOWS HOME)", "INSTALL GPEDIT.MSC (WINDOWS HOME)", "0B", &body, false)?;

        let gpedit_msc = format!(r"{}\System32\gpedit.msc", windir);
        if std::path::Path::new(&gpedit_msc).exists() {
            Ok(tr(
                &lang,
                "Редактор групповых политик (gpedit.msc) успешно установлен в систему!",
                "Редактор групових політик (gpedit.msc) успішно встановлено в систему!",
                "Group Policy Editor (gpedit.msc) successfully installed!",
            ))
        } else {
            Ok(tr(
                &lang,
                "Пакеты DISM установлены. Пожалуйста, перезагрузите компьютер для завершения регистрации gpedit.msc.",
                "Пакети DISM встановлено. Будь ласка, перезавантажте комп'ютер для завершення реєстрації gpedit.msc.",
                "DISM packages installed. Please restart your PC to complete gpedit.msc registration.",
            ))
        }
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn restore_microsoft_store(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let windir = system_root();
        let wsreset_path = format!(r"{}\System32\wsreset.exe", windir);
        if !std::path::Path::new(&wsreset_path).exists() {
            return Err(tr(
                &lang,
                "Утилита wsreset.exe не найдена в System32.",
                "Утиліту wsreset.exe не знайдено в System32.",
                "wsreset.exe utility not found in System32.",
            ));
        }

        let title_ru = "ВОССТАНОВЛЕНИЕ MICROSOFT STORE (LTSC / WSRESET -I)";
        let title_uk = "ВІДНОВЛЕННЯ MICROSOFT STORE (LTSC / WSRESET -I)";
        let title_en = "RESTORE MICROSOFT STORE (LTSC / WSRESET -I)";

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let bat_path = std::path::PathBuf::from(format!(r"{}\Temp\winzen_store_{}_{}.bat", windir, std::process::id(), nanos));

        let mut bat_content = String::from("@echo off\r\nchcp 65001 >nul\r\n");
        bat_content.push_str("echo ============================================================\r\n");
        bat_content.push_str(&format!("echo   {}\r\n", tr(&lang, "Восстановление Microsoft Store через wsreset -i", "Відновлення Microsoft Store через wsreset -i", "Restoring Microsoft Store via wsreset -i")));
        bat_content.push_str("echo ============================================================\r\necho.\r\n");
        bat_content.push_str(&format!("echo {}\r\n", tr(&lang, "Инициализация службы AppX и отправка команды wsreset -i...", "Ініціалізація служби AppX і надсилання команди wsreset -i...", "Initializing AppX deployment service and running wsreset -i...")));
        bat_content.push_str(&format!("start /wait \"\" \"{}\" -i\r\n\r\n", wsreset_path));
        bat_content.push_str(&format!("echo [OK] {}\r\n", tr(&lang, "Команда wsreset -i успешно передана в подсистему Windows.", "Команду wsreset -i успішно передано до підсистеми Windows.", "Command wsreset -i successfully dispatched to Windows subsystem.")));
        bat_content.push_str(&format!("echo {}\r\n", tr(&lang, "Служба развертывания AppX загружает и регистрирует Microsoft.WindowsStore и библиотеки в фоне.", "Служба розгортання AppX завантажує та реєструє Microsoft.WindowsStore і бібліотеки у фоні.", "AppX deployment service is downloading and registering Microsoft.WindowsStore and libraries in the background.")));
        bat_content.push_str(&format!("echo {}\r\n", tr(&lang, "Обычно появление ярлыка Microsoft Store в меню «Пуск» занимает от 1 до 3 минут.", "Зазвичай поява ярлика Microsoft Store у меню «Пуск» триває від 1 до 3 хвилин.", "Usually Microsoft Store shortcut appears in Start menu within 1 to 3 minutes.")));
        bat_content.push_str("del /f /q \"%~f0\" >nul 2>&1\r\n");

        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&bat_path)
                .map_err(|e| e.to_string())?;
            f.write_all(bat_content.as_bytes()).map_err(|e| e.to_string())?;
        }

        let body = format!("call \"{}\"", bat_path.to_string_lossy());
        spawn_console_task(&lang, title_ru, title_uk, title_en, "0B", &body, false)?;

        Ok(tr(
            &lang,
            "Команда wsreset -i выполнена! Загрузка и установка Microsoft Store идёт в фоне (значок появится в меню «Пуск» через 1–3 минуты).",
            "Команду wsreset -i виконано! Завантаження та встановлення Microsoft Store триває у фоні (значок з'явиться в меню «Пуск» за 1–3 хвилини).",
            "Command wsreset -i executed! Microsoft Store is installing in the background (will appear in Start menu in 1–3 minutes).",
        ))
    }).await.map_err(|e| e.to_string())?
}

#[command]
fn open_microsoft_store(lang: String) -> Result<String, String> {
    Command::new("cmd")
        .args(["/c", "start", "ms-windows-store:"])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(tr(&lang, "Microsoft Store открыт.", "Microsoft Store відкрито.", "Microsoft Store opened."))
}

// Раньше открывала отдельное консольное окно только чтобы показать одну строку вывода.
// Теперь результат захватывается напрямую и показывается в модальном окне приложения
// (как check_bitlocker_status) — без лишнего консольного окна.
#[command]
async fn check_fsutil_status(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let output = Command::new("fsutil")
            .args(["behavior", "query", "disablelastaccess"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| tr(&lang, &format!("Ошибка проверки: {}", e), &format!("Помилка перевірки: {}", e), &format!("Check failed: {}", e)))?;
        let stdout = decode_oem_bytes(&output.stdout).trim().to_string();
        if !output.status.success() || stdout.is_empty() {
            return Err(tr(&lang, "Не удалось получить статус fsutil.", "Не вдалося отримати статус fsutil.", "Failed to get fsutil status."));
        }
        Ok(stdout)
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn check_mmagent_status(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        // Get-MMAgent is a real PowerShell cmdlet, not an external console-subsystem tool —
        // its Format-List/Out-String output is native .NET text with no OEM-codepage
        // decoding concern (that issue is specific to C-runtime tools like fsutil/powercfg
        // writing raw bytes). Only needed a status check, not an encoding fix.
        let output = Command::new("powershell")
            .args(["-NoProfile", "-Command", "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-MMAgent | Format-List | Out-String"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| tr(&lang, &format!("Ошибка проверки: {}", e), &format!("Помилка перевірки: {}", e), &format!("Check failed: {}", e)))?;
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !output.status.success() || stdout.is_empty() {
            return Err(tr(&lang, "Не удалось получить статус MMAgent.", "Не вдалося отримати статус MMAgent.", "Failed to get MMAgent status."));
        }
        Ok(stdout)
    }).await.map_err(|e| e.to_string())?
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct DefenderStatus {
    pub status: String, // "enabled", "disabled", "removed"
    pub is_win11: bool,
    pub tamper_protection: bool,
    pub memory_integrity: bool,
    pub windefend_start: Option<u32>,
}

#[command]
async fn get_defender_status() -> Result<DefenderStatus, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let is_win11 = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
            .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
            .and_then(|k| k.get_value::<String, _>("CurrentBuild").or_else(|_| k.get_value::<String, _>("CurrentBuildNumber")))
            .ok()
            .and_then(|b| b.parse::<u32>().ok())
            .map(|build| build >= 22000)
            .unwrap_or(false);

        let windefend_path = r"HKLM\SYSTEM\CurrentControlSet\Services\WinDefend";
        let windefend_start = reg_get_dword(windefend_path, "Start");

        let prog_files = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_string());
        let msmpeng_exists = Path::new(&format!(r"{}\Windows Defender\MsMpEng.exe", prog_files)).exists();
        let is_removed = windefend_start.is_none() || !msmpeng_exists;

        // Check Memory Integrity (HVCI)
        let hvci_val = reg_get_dword(
            r"HKLM\SYSTEM\CurrentControlSet\Control\DeviceGuard\Scenarios\HypervisorEnforcedCodeIntegrity",
            "Enabled",
        ).unwrap_or(0);
        let memory_integrity = hvci_val == 1;

        // Check Tamper Protection
        // In registry: HKLM\SOFTWARE\Microsoft\Windows Defender\Features -> TamperProtection
        // 5 or 1 = ON, 0 or 4 = OFF
        let tamper_val = reg_get_dword(r"HKLM\SOFTWARE\Microsoft\Windows Defender\Features", "TamperProtection");
        let tamper_protection = match tamper_val {
            Some(5) | Some(1) => true,
            Some(0) | Some(4) => false,
            _ => false,
        };

        let status = if is_removed {
            "removed".to_string()
        } else {
            let gpo_disable_antispyware = reg_get_dword(r"HKLM\SOFTWARE\Policies\Microsoft\Windows Defender", "DisableAntiSpyware").unwrap_or(0);
            let gpo_disable_realtime = reg_get_dword(r"HKLM\SOFTWARE\Policies\Microsoft\Windows Defender\Real-Time Protection", "DisableRealtimeMonitoring").unwrap_or(0);
            let service_disabled = windefend_start == Some(4);

            if service_disabled || gpo_disable_antispyware == 1 || gpo_disable_realtime == 1 {
                "disabled".to_string()
            } else {
                "enabled".to_string()
            }
        };

        Ok(DefenderStatus {
            status,
            is_win11,
            tamper_protection,
            memory_integrity,
            windefend_start,
        })
    }).await.map_err(|e| e.to_string())?
}

#[command]
fn open_defender_uri(target: String) -> Result<(), String> {
    let uri = match target.as_str() {
        "threat" => "windowsdefender://Threatsettings",
        "coreisolation" => "windowsdefender://coreisolation",
        _ => "windowsdefender://Threatsettings",
    };
    let _ = Command::new("cmd")
        .args(["/c", "start", "", uri])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
    Ok(())
}

#[command]
async fn set_defender_state(enable: bool, lang: String, app: tauri::AppHandle) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let _def_guard = try_acquire_defender_lock(&lang)?;
        let emit_step = |step: u32, total: u32, msg_ru: &str, msg_uk: &str, msg_en: &str| {
            let msg = match lang.as_str() { "ru" => msg_ru, "uk" => msg_uk, _ => msg_en };
            let _ = app.emit(
                "defender-progress",
                serde_json::json!({
                    "step": step,
                    "total": total,
                    "percent": (step * 100) / total,
                    "message": format!("[{}/{}] {}", step, total, msg)
                }),
            );
        };

        let prog_files = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_string());
        let msmpeng_exists = Path::new(&format!(r"{}\Windows Defender\MsMpEng.exe", prog_files)).exists();
        let windefend_exists = reg_get_dword(r"HKLM\SYSTEM\CurrentControlSet\Services\WinDefend", "Start").is_some();
        if !msmpeng_exists || !windefend_exists {
            return Err(tr(
                &lang,
                "Защитник Windows вырезан из операционной системы.",
                "Захисник Windows вирізано з операційної системи.",
                "Windows Defender is removed from the operating system.",
            ));
        }

        if enable {
            emit_step(1, 3, "Включение и настройка автозапуска служб ядра...", "Увімкнення та налаштування автозапуску служб ядра...", "Configuring and enabling kernel services...");
            let services = [
                ("WinDefend", "auto", "2"),
                ("WdFilter", "boot", "0"),
                ("WdNisSvc", "demand", "3"),
                ("WdNisDrv", "demand", "3"),
                ("Sense", "demand", "3"),
            ];
            for (svc, sc_start, reg_start) in services {
                let svc_path = format!(r"HKLM\SYSTEM\CurrentControlSet\Services\{}", svc);
                if reg_get_dword(&svc_path, "Start").is_some() {
                    let _ = Command::new("sc")
                        .args(["config", svc, "start=", sc_start])
                        .creation_flags(CREATE_NO_WINDOW)
                        .status();
                    let _ = reg_set_value(
                        &svc_path,
                        "Start",
                        "REG_DWORD",
                        reg_start,
                    );
                }
            }

            emit_step(2, 3, "Снятие запрещающих групповых политик GPO...", "Зняття заборонних групових політик GPO...", "Removing GPO restriction policies...");
            let root_gpo = r"HKLM\SOFTWARE\Policies\Microsoft\Windows Defender";
            let _ = reg_delete_value_lenient(root_gpo, "DisableAntiSpyware");
            let _ = reg_delete_value_lenient(root_gpo, "DisableRoutinelyTakingAction");
            let _ = reg_delete_value_lenient(root_gpo, "ServiceKeepAlive");
            let _ = reg_delete_value_lenient(root_gpo, "PUAProtection");

            let rt_gpo = r"HKLM\SOFTWARE\Policies\Microsoft\Windows Defender\Real-Time Protection";
            let _ = reg_delete_value_lenient(rt_gpo, "DisableRealtimeMonitoring");
            let _ = reg_delete_value_lenient(rt_gpo, "DisableBehaviorMonitoring");
            let _ = reg_delete_value_lenient(rt_gpo, "DisableOnAccessProtection");
            let _ = reg_delete_value_lenient(rt_gpo, "DisableScanOnRealtimeEnable");
            let _ = reg_delete_value_lenient(rt_gpo, "DisableIOAVProtection");

            let spy_gpo = r"HKLM\SOFTWARE\Policies\Microsoft\Windows Defender\Spynet";
            let _ = reg_delete_value_lenient(spy_gpo, "DisableBlockAtFirstSeen");
            let _ = reg_delete_value_lenient(spy_gpo, "SpynetReporting");
            let _ = reg_delete_value_lenient(spy_gpo, "SubmitSamplesConsent");

            let sig_gpo = r"HKLM\SOFTWARE\Policies\Microsoft\Windows Defender\Signature Updates";
            let _ = reg_delete_value_lenient(sig_gpo, "UpdateOnStartUp");
            let _ = reg_delete_value_lenient(sig_gpo, "DisableUpdateOnStartupWithoutEngine");

            emit_step(3, 3, "Запуск службы WinDefend...", "Запуск служби WinDefend...", "Starting WinDefend service...");
            let _ = Command::new("net")
                .args(["start", "WinDefend"])
                .creation_flags(CREATE_NO_WINDOW)
                .status();

            Ok(tr(
                &lang,
                "Защитник Windows успешно включен.",
                "Захисник Windows успішно увімкнено.",
                "Windows Defender successfully enabled.",
            ))
        } else {
            let tamper_val = reg_get_dword(r"HKLM\SOFTWARE\Microsoft\Windows Defender\Features", "TamperProtection");
            if matches!(tamper_val, Some(5) | Some(1)) {
                return Err(tr(
                    &lang,
                    "Ядро Windows блокирует отключение: активна «Защита от подделки» (Tamper Protection). Отключите её в Центре безопасности Windows (кнопка выше) и повторите попытку.",
                    "Ядро Windows блокує вимкнення: активний «Захист від підробки» (Tamper Protection). Вимкніть його в Центрі безпеки Windows (кнопка вище) та повторіть спробу.",
                    "Windows kernel blocks modification: Tamper Protection is active. Please turn it off in Windows Security (button above) and try again.",
                ));
            }

            emit_step(1, 3, "Применение запрещающих групповых политик GPO...", "Застосування заборонних групових політик GPO...", "Applying GPO restriction policies...");
            let root_gpo = r"HKLM\SOFTWARE\Policies\Microsoft\Windows Defender";
            let _ = reg_set_value(root_gpo, "DisableAntiSpyware", "REG_DWORD", "1");
            let _ = reg_set_value(root_gpo, "DisableRoutinelyTakingAction", "REG_DWORD", "1");
            let _ = reg_set_value(root_gpo, "ServiceKeepAlive", "REG_DWORD", "0");

            let rt_gpo = r"HKLM\SOFTWARE\Policies\Microsoft\Windows Defender\Real-Time Protection";
            let _ = reg_set_value(rt_gpo, "DisableRealtimeMonitoring", "REG_DWORD", "1");
            let _ = reg_set_value(rt_gpo, "DisableBehaviorMonitoring", "REG_DWORD", "1");
            let _ = reg_set_value(rt_gpo, "DisableOnAccessProtection", "REG_DWORD", "1");
            let _ = reg_set_value(rt_gpo, "DisableScanOnRealtimeEnable", "REG_DWORD", "1");
            let _ = reg_set_value(rt_gpo, "DisableIOAVProtection", "REG_DWORD", "1");

            let spy_gpo = r"HKLM\SOFTWARE\Policies\Microsoft\Windows Defender\Spynet";
            let _ = reg_set_value(spy_gpo, "DisableBlockAtFirstSeen", "REG_DWORD", "1");
            let _ = reg_set_value(spy_gpo, "SpynetReporting", "REG_DWORD", "0");
            let _ = reg_set_value(spy_gpo, "SubmitSamplesConsent", "REG_DWORD", "2");

            let sig_gpo = r"HKLM\SOFTWARE\Policies\Microsoft\Windows Defender\Signature Updates";
            let _ = reg_set_value(sig_gpo, "UpdateOnStartUp", "REG_DWORD", "0");
            let _ = reg_set_value(sig_gpo, "DisableUpdateOnStartupWithoutEngine", "REG_DWORD", "1");

            emit_step(2, 3, "Остановка и отключение служб ядра WinDefend, WdFilter...", "Зупинка та вимкнення служб ядра WinDefend, WdFilter...", "Stopping and disabling WinDefend kernel services...");
            let services = ["WinDefend", "WdFilter", "WdNisSvc", "WdNisDrv", "Sense"];
            for svc in services {
                let svc_path = format!(r"HKLM\SYSTEM\CurrentControlSet\Services\{}", svc);
                if reg_get_dword(&svc_path, "Start").is_some() {
                    let _ = Command::new("sc")
                        .args(["config", svc, "start=", "disabled"])
                        .creation_flags(CREATE_NO_WINDOW)
                        .status();
                    let _ = reg_set_value(
                        &svc_path,
                        "Start",
                        "REG_DWORD",
                        "4",
                    );
                }
            }

            let _ = Command::new("net").args(["stop", "WinDefend", "/y"]).creation_flags(CREATE_NO_WINDOW).status();
            let _ = Command::new("net").args(["stop", "WdNisSvc", "/y"]).creation_flags(CREATE_NO_WINDOW).status();
            let _ = Command::new("net").args(["stop", "Sense", "/y"]).creation_flags(CREATE_NO_WINDOW).status();

            emit_step(3, 3, "Завершено!", "Завершено!", "Completed!");
            Ok(tr(
                &lang,
                "Защитник Windows успешно отключен. Для полного применения рекомендуется перезагрузка.",
                "Захисник Windows успішно вимкнено. Для повного застосування рекомендується перезавантаження.",
                "Windows Defender successfully disabled. A system restart is recommended to finalize.",
            ))
        }
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn remove_defender_win11(mode: Option<String>, lang: String, app: tauri::AppHandle) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let _def_guard = try_acquire_defender_lock(&lang)?;
        let raw_mode = mode.as_deref().unwrap_or("y").to_lowercase();
        let op_mode = match raw_mode.as_str() {
            "y" | "all" | "full" => "y",
            "a" | "antivirus" | "antivirus_only" | "disable" => "a",
            "s" | "files" | "files_only" | "leftovers" => "s",
            _ => "y",
        };

        let emit_step = |step: u32, total: u32, msg_ru: &str, msg_uk: &str, msg_en: &str| {
            let msg = match lang.as_str() { "ru" => msg_ru, "uk" => msg_uk, _ => msg_en };
            let _ = app.emit(
                "defender-progress",
                serde_json::json!({
                    "step": step,
                    "total": total,
                    "percent": (step * 100) / total,
                    "message": format!("[{}/{}] {}", step, total, msg)
                }),
            );
        };

        // All security scheduled tasks to unregister
        let tasks = [
            r"\Microsoft\Windows\Windows Defender\Windows Defender Cache Maintenance",
            r"\Microsoft\Windows\Windows Defender\Windows Defender Cleanup",
            r"\Microsoft\Windows\Windows Defender\Windows Defender Scheduled Scan",
            r"\Microsoft\Windows\Windows Defender\Windows Defender Verification",
            r"\Microsoft\Windows\ExploitGuard\ExploitGuard Scheduled Runner",
        ];

        // Folder purger via takeown + icacls + recursive remove (Clean Room implementation)
        let purge_target_folder = |folder_path: &str| {
            let p = Path::new(folder_path);
            if p.exists() {
                let script = format!(
                    r#"
                    $ErrorActionPreference = 'SilentlyContinue'
                    $p = "{}"
                    if (Test-Path -LiteralPath $p) {{
                        & takeown.exe /f $p /r /d y 2>$null
                        & icacls.exe $p /grant "*S-1-5-32-544:F" /t /c /q 2>$null
                        Remove-Item -LiteralPath $p -Recurse -Force -ErrorAction SilentlyContinue 2>$null
                    }}
                    "#,
                    folder_path
                );
                let _ = Command::new("powershell")
                    .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
                    .creation_flags(CREATE_NO_WINDOW)
                    .status();
            }
        };

        // =========================================================================
        // MODE 3: PURGE RESIDUAL DEFENDER FOLDERS (Clean-Room file purge)
        // =========================================================================
        if op_mode == "s" {
            emit_step(1, 6, "Завершение остаточных процессов ядра для снятия блокировок файлов...", "Завершення залишкових процесів ядра для зняття блокувань файлів...", "Terminating residual background processes to release locks...");
            let lock_procs = ["MsMpEng.exe", "MpCmdRun.exe", "NisSrv.exe", "smartscreen.exe", "SecHealthUI.exe", "SecurityHealthService.exe"];
            for proc in lock_procs {
                let _ = Command::new("taskkill").args(["/f", "/im", proc]).creation_flags(CREATE_NO_WINDOW).status();
            }

            let prog_data = trusted_program_data();
            let prog_files = trusted_program_files();
            let prog_files_x86 = trusted_program_files_x86();

            emit_step(2, 6, "Зачистка папки ProgramData\\Microsoft\\Windows Defender...", "Зачистка папки ProgramData\\Microsoft\\Windows Defender...", "Purging ProgramData\\Microsoft\\Windows Defender folder...");
            purge_target_folder(&format!(r"{}\Microsoft\Windows Defender", prog_data));

            emit_step(3, 6, "Зачистка папки Program Files\\Windows Defender...", "Зачистка папки Program Files\\Windows Defender...", "Purging Program Files\\Windows Defender folder...");
            purge_target_folder(&format!(r"{}\Windows Defender", prog_files));

            emit_step(4, 6, "Зачистка папки Program Files (x86)\\Windows Defender...", "Зачистка папки Program Files (x86)\\Windows Defender...", "Purging Program Files (x86)\\Windows Defender folder...");
            purge_target_folder(&format!(r"{}\Windows Defender", prog_files_x86));

            emit_step(5, 6, "Зачистка папки Windows Defender Advanced Threat Protection...", "Зачистка папки Windows Defender Advanced Threat Protection...", "Purging Windows Defender Advanced Threat Protection folder...");
            purge_target_folder(&format!(r"{}\Windows Defender Advanced Threat Protection", prog_files));

            emit_step(6, 6, "Зачистка дисковых папок завершена успешно!", "Зачистка дискових папок успішно завершена!", "Residual folder purge completed successfully!");
            return Ok(tr(
                &lang,
                "Остаточные папки и файлы Защитника Windows успешно удалены с диска!",
                "Залишкові папки та файли Захисника Windows успішно видалено з диска!",
                "Residual Windows Defender folders and files successfully purged from disk!",
            ));
        }

        // =========================================================================
        // MODES 1 & 2: PREREQUISITE CHECK (Tamper Protection)
        // =========================================================================
        let tamper_val = reg_get_dword(r"HKLM\SOFTWARE\Microsoft\Windows Defender\Features", "TamperProtection");
        if matches!(tamper_val, Some(5) | Some(1)) {
            return Err(tr(
                &lang,
                "Ядро Windows блокирует удаление: активна «Защита от подделки» (Tamper Protection). Отключите её в Центре безопасности Windows (кнопка 1 выше) и повторите попытку.",
                "Ядро Windows блокує видалення: активний «Захист від підробки» (Tamper Protection). Вимкніть його в Центрі безпеки Windows (кнопка 1 вище) та повторіть спробу.",
                "Windows kernel blocks removal: Tamper Protection is active. Please turn it off in Windows Security (button 1 above) and try again.",
            ));
        }

        // Helper for Antivirus GPO lockdown (Shared by Mode 1 and Mode 2)
        let apply_antivirus_gpo = || {
            let root_gpo = r"HKLM\SOFTWARE\Policies\Microsoft\Windows Defender";
            let _ = reg_set_value(root_gpo, "DisableAntiSpyware", "REG_DWORD", "1");
            let _ = reg_set_value(root_gpo, "DisableRoutinelyTakingAction", "REG_DWORD", "1");
            let _ = reg_set_value(root_gpo, "ServiceKeepAlive", "REG_DWORD", "0");
            let _ = reg_set_value(root_gpo, "AllowFastServiceStartup", "REG_DWORD", "0");
            let _ = reg_set_value(root_gpo, "DisableLocalAdminMerge", "REG_DWORD", "1");
            let _ = reg_set_value(root_gpo, "PUAProtection", "REG_DWORD", "0");

            let rt_gpo = r"HKLM\SOFTWARE\Policies\Microsoft\Windows Defender\Real-Time Protection";
            let _ = reg_set_value(rt_gpo, "DisableRealtimeMonitoring", "REG_DWORD", "1");
            let _ = reg_set_value(rt_gpo, "DisableBehaviorMonitoring", "REG_DWORD", "1");
            let _ = reg_set_value(rt_gpo, "DisableOnAccessProtection", "REG_DWORD", "1");
            let _ = reg_set_value(rt_gpo, "DisableScanOnRealtimeEnable", "REG_DWORD", "1");
            let _ = reg_set_value(rt_gpo, "DisableIOAVProtection", "REG_DWORD", "1");

            let spy_gpo = r"HKLM\SOFTWARE\Policies\Microsoft\Windows Defender\Spynet";
            let _ = reg_set_value(spy_gpo, "DisableBlockAtFirstSeen", "REG_DWORD", "1");
            let _ = reg_set_value(spy_gpo, "SpynetReporting", "REG_DWORD", "0");
            let _ = reg_set_value(spy_gpo, "SubmitSamplesConsent", "REG_DWORD", "2");

            let sig_gpo = r"HKLM\SOFTWARE\Policies\Microsoft\Windows Defender\Signature Updates";
            let _ = reg_set_value(sig_gpo, "SignatureDisableNotification", "REG_DWORD", "1");
            let _ = reg_set_value(sig_gpo, "RealtimeSignatureDelivery", "REG_DWORD", "0");
            let _ = reg_set_value(sig_gpo, "ForceUpdateFromMU", "REG_DWORD", "0");
            let _ = reg_set_value(sig_gpo, "DisableScheduledSignatureUpdateOnBattery", "REG_DWORD", "1");
            let _ = reg_set_value(sig_gpo, "UpdateOnStartUp", "REG_DWORD", "0");
            let _ = reg_set_value(sig_gpo, "DisableUpdateOnStartupWithoutEngine", "REG_DWORD", "1");
            let _ = reg_set_value(sig_gpo, "DisableScanOnUpdate", "REG_DWORD", "1");

            let notif_gpo = r"HKLM\SOFTWARE\Policies\Microsoft\Windows Defender Security Center\Notifications";
            let _ = reg_set_value(notif_gpo, "DisableEnhancedNotifications", "REG_DWORD", "1");
            let _ = reg_set_value(notif_gpo, "DisableNotifications", "REG_DWORD", "1");

            let sec_center = r"HKLM\SOFTWARE\Microsoft\Security Center";
            let _ = reg_set_value(sec_center, "FirstRunDisabled", "REG_DWORD", "1");
            let _ = reg_set_value(sec_center, "AntiVirusOverride", "REG_DWORD", "1");
            let _ = reg_set_value(sec_center, "FirewallOverride", "REG_DWORD", "1");

            let _ = reg_delete_tree_lenient(r"HKLM\SYSTEM\CurrentControlSet\Control\WMI\Autologger\DefenderAuditLogger");
            let _ = reg_delete_tree_lenient(r"HKLM\SYSTEM\CurrentControlSet\Control\WMI\Autologger\DefenderApiLogger");

            let _ = reg_set_value(r"HKLM\SOFTWARE\Policies\Microsoft\Windows\System", "EnableSmartScreen", "REG_DWORD", "0");
            let _ = reg_set_value(r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer", "SmartScreenEnabled", "REG_SZ", "Off");

            // Shell context menus & handlers
            let _ = reg_delete_tree_lenient(r"HKCR\*\shellex\ContextMenuHandlers\EPP");
            let _ = reg_delete_tree_lenient(r"HKCR\Directory\shellex\ContextMenuHandlers\EPP");
            let _ = reg_delete_tree_lenient(r"HKCR\Drive\shellex\ContextMenuHandlers\EPP");
            let _ = reg_delete_tree_lenient(r"HKCR\Folder\shell\WindowsDefender");
            let _ = reg_delete_tree_lenient(r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\ShellServiceObjects\{900c0763-5cad-4a34-bc1f-40cd513679d5}");
            let _ = reg_delete_tree_lenient(r"HKLM\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Explorer\ShellServiceObjects\{900c0763-5cad-4a34-bc1f-40cd513679d5}");

            let _ = reg_delete_value_lenient(r"HKCU\SOFTWARE\Microsoft\Windows\CurrentVersion\Run", "Windows Defender");
            let _ = reg_delete_value_lenient(r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Run", "WindowsDefender");
            let _ = reg_delete_value_lenient(r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run", "Windows Defender");
        };

        // =========================================================================
        // MODE 2: REMOVE ANTIVIRUS ONLY (Clean-Room implementation)
        // Keeps Windows Security App (SecHealthUI) and SecurityHealthService
        // =========================================================================
        if op_mode == "a" {
            emit_step(1, 6, "Завершение процессов антивируса MsMpEng, NisSrv, SmartScreen...", "Завершення процесів антивірусу MsMpEng, NisSrv, SmartScreen...", "Terminating antivirus engine processes...");
            for proc in ["smartscreen.exe", "MsMpEng.exe", "MpCmdRun.exe", "NisSrv.exe"] {
                let _ = Command::new("taskkill").args(["/f", "/im", proc]).creation_flags(CREATE_NO_WINDOW).status();
            }

            emit_step(2, 6, "Остановка и удаление служб ядра Defender (SecurityHealthService сохраняется)...", "Зупинка та видалення служб ядра Defender (SecurityHealthService зберігається)...", "Stopping and purging Defender antivirus services...");
            let av_services = [
                "WinDefend", "WdFilter", "WdBoot", "WdNisSvc", "WdNisDrv",
                "Sense", "SgrmBroker", "SgrmAgent", "MsSecCore", "MsSecFlt",
                "MsSecWfp", "webthreatdefsvc", "webthreatdefusersvc", "whesvc",
                "PlutonHsp2", "PlutonHeci", "Hsp",
            ];
            for svc in av_services {
                let _ = Command::new("sc").args(["config", svc, "start=", "disabled"]).creation_flags(CREATE_NO_WINDOW).status();
                let _ = Command::new("sc").args(["stop", svc]).creation_flags(CREATE_NO_WINDOW).status();
                let _ = Command::new("sc").args(["delete", svc]).creation_flags(CREATE_NO_WINDOW).status();
                let _ = reg_delete_tree_lenient(&format!(r"HKLM\SYSTEM\CurrentControlSet\Services\{}", svc));
            }

            emit_step(3, 6, "Применение блокирующих политик GPO для антивируса...", "Застосування блокуючих політик GPO для антивірусу...", "Enforcing antivirus restriction GPO policies...");
            apply_antivirus_gpo();
            // In Mode 2, ensure Windows Security page in Settings is NOT hidden so dashboard stays accessible
            let _ = reg_delete_value_lenient(r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\Explorer", "SettingsPageVisibility");

            emit_step(4, 6, "Удаление задач планировщика Windows Defender...", "Видалення завдань планувальника Windows Defender...", "Deleting scheduled scan tasks from Task Scheduler...");
            for t in tasks {
                let _ = Command::new("schtasks").args(["/change", "/tn", t, "/disable"]).creation_flags(CREATE_NO_WINDOW).status();
                let _ = Command::new("schtasks").args(["/delete", "/tn", t, "/f"]).creation_flags(CREATE_NO_WINDOW).status();
            }
            let _ = reg_delete_tree_lenient(r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Schedule\TaskCache\Tree\Microsoft\Windows\Windows Defender");

            emit_step(5, 6, "Зачистка папок антивирусного движка ProgramData и Program Files...", "Зачистка папок антивірусного рушія ProgramData та Program Files...", "Purging antivirus engine folders...");
            let prog_data = trusted_program_data();
            let prog_files = trusted_program_files();
            purge_target_folder(&format!(r"{}\Microsoft\Windows Defender", prog_data));
            purge_target_folder(&format!(r"{}\Windows Defender", prog_files));

            emit_step(6, 6, "Антивирус успешно вырезан (Приложение «Безопасность Windows» сохранено)!", "Антивірус успішно вирізаний (Програму «Безпека Windows» збережено)!", "Antivirus removed successfully (Security dashboard preserved)!");
            return Ok(tr(
                &lang,
                "Антивирус Windows Defender успешно вырезан! Приложение «Безопасность Windows» сохранено для открытия параметров. Рекомендуется перезагрузить ПК.",
                "Антивірус Windows Defender успішно вирізано! Програму «Безпека Windows» збережено для відкриття параметрів. Рекомендується перезавантажити ПК.",
                "Windows Defender Antivirus successfully removed! Windows Security App is preserved. A system restart is recommended.",
            ));
        }

        // =========================================================================
        // MODE 1: COMPLETE REMOVAL (Clean-Room implementation)
        // Antivirus + Windows Security App (SecHealthUI) + SecurityHealthService
        // =========================================================================
        emit_step(1, 7, "Завершение всех процессов безопасности и Центра безопасности...", "Завершення всіх процесів безпеки та Центру безпеки...", "Terminating all security and health processes...");
        let all_procs = [
            "smartscreen.exe",
            "SecHealthUI.exe",
            "SecurityHealthSystray.exe",
            "SecurityHealthService.exe",
            "MsMpEng.exe",
            "MpCmdRun.exe",
            "NisSrv.exe",
        ];
        for proc in all_procs {
            let _ = Command::new("taskkill").args(["/f", "/im", proc]).creation_flags(CREATE_NO_WINDOW).status();
        }

        emit_step(2, 7, "Удаление и деинициализация UWP-пакета Центра безопасности (SecHealthUI)...", "Видалення та деініціалізація UWP-пакета Центру безпеки (SecHealthUI)...", "Removing Security Center UWP app (SecHealthUI)...");
        let ps_script = r#"
            $ErrorActionPreference = 'SilentlyContinue'
            Get-AppxProvisionedPackage -Online | Where-Object { $_.PackageName -like '*SecHealthUI*' } | ForEach-Object {
                $pName = $_.PackageName
                $pkg = Get-AppxPackage -AllUsers -Name $_.DisplayName -ErrorAction SilentlyContinue
                if ($pkg -and $pkg.PackageFamilyName) {
                    $fam = $pkg.PackageFamilyName
                    & dism.exe /online /set-nonremovableapppolicy /packagefamily:$fam /nonremovable:0 2>$null
                    New-Item -Path "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Appx\AppxAllUserStore\Deprovisioned\$fam" -Force 2>$null | Out-Null
                }
                Remove-AppxProvisionedPackage -Online -PackageName $pName -AllUsers -ErrorAction SilentlyContinue 2>$null | Out-Null
            }
            Get-AppxPackage -AllUsers -Name '*SecHealthUI*' -ErrorAction SilentlyContinue | ForEach-Object {
                $fullName = $_.PackageFullName
                $fam = $_.PackageFamilyName
                if ($fam) {
                    & dism.exe /online /set-nonremovableapppolicy /packagefamily:$fam /nonremovable:0 2>$null
                }
                Remove-AppxPackage -Package $fullName -AllUsers -ErrorAction SilentlyContinue 2>$null | Out-Null
            }
        "#;
        let _ = Command::new("powershell")
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", ps_script])
            .creation_flags(CREATE_NO_WINDOW)
            .status();

        emit_step(3, 7, "Остановка и удаление служб Defender, SecurityHealthService и wscsvc...", "Зупинка та видалення служб Defender, SecurityHealthService та wscsvc...", "Stopping and purging Defender, SecurityHealthService, and wscsvc...");
        let all_services = [
            "WinDefend", "WdFilter", "WdBoot", "WdNisSvc", "WdNisDrv",
            "SecurityHealthService", "SgrmBroker", "SgrmAgent", "MsSecCore",
            "MsSecFlt", "MsSecWfp", "webthreatdefsvc", "webthreatdefusersvc",
            "whesvc", "wscsvc", "Sense", "PlutonHsp2", "PlutonHeci", "Hsp",
        ];
        for svc in all_services {
            let _ = Command::new("sc").args(["config", svc, "start=", "disabled"]).creation_flags(CREATE_NO_WINDOW).status();
            let _ = Command::new("sc").args(["stop", svc]).creation_flags(CREATE_NO_WINDOW).status();
            let _ = Command::new("sc").args(["delete", svc]).creation_flags(CREATE_NO_WINDOW).status();
            let _ = reg_delete_tree_lenient(&format!(r"HKLM\SYSTEM\CurrentControlSet\Services\{}", svc));
        }

        emit_step(4, 7, "Применение блокирующих политик GPO и скрытие страницы в Параметрах...", "Застосування блокуючих політик GPO та приховування сторінки в Параметрах...", "Enforcing GPO lockdown and hiding Windows Security Settings page...");
        apply_antivirus_gpo();
        let _ = reg_set_value(
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\Explorer",
            "SettingsPageVisibility",
            "REG_SZ",
            "hide:windowsdefender;",
        );
        let _ = reg_delete_tree_lenient(r"HKLM\SOFTWARE\Microsoft\Windows Security Health");
        let _ = reg_delete_tree_lenient(r"HKCU\Software\Microsoft\Windows Security Health");
        let _ = reg_set_value(r"HKCU\Software\Microsoft\Windows Security Health\State", "Disabled", "REG_DWORD", "1");
        let _ = reg_set_value(r"HKLM\SOFTWARE\Microsoft\Windows Security Health\Platform", "Registered", "REG_DWORD", "0");

        let clsid_paths = [
            r"HKCR\CLSID\{BB64F8A7-BEE7-4E1A-AB8D-7D8273F7FDB6}",
            r"HKCR\WOW6432Node\CLSID\{BB64F8A7-BEE7-4E1A-AB8D-7D8273F7FDB6}",
            r"HKLM\SOFTWARE\Classes\CLSID\{BB64F8A7-BEE7-4E1A-AB8D-7D8273F7FDB6}",
            r"HKLM\SOFTWARE\Classes\WOW6432Node\CLSID\{BB64F8A7-BEE7-4E1A-AB8D-7D8273F7FDB6}",
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\ControlPanel\NameSpace\{BB64F8A7-BEE7-4E1A-AB8D-7D8273F7FDB6}",
            r"HKLM\SOFTWARE\WOW6432Node\Classes\CLSID\{BB64F8A7-BEE7-4E1A-AB8D-7D8273F7FDB6}",
            r"HKLM\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Explorer\ControlPanel\NameSpace\{BB64F8A7-BEE7-4E1A-AB8D-7D8273F7FDB6}",
            r"HKCR\DesktopBackground\Shell\WindowsSecurity",
        ];
        for cp in clsid_paths {
            let _ = reg_delete_tree_lenient(cp);
        }
        let _ = reg_delete_value_lenient(r"HKCU\SOFTWARE\Microsoft\Windows\CurrentVersion\Run", "SecurityHealth");
        let _ = reg_delete_value_lenient(r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Run", "SecurityHealth");
        let _ = reg_delete_value_lenient(r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run", "SecurityHealth");

        let toast_maint = r"HKCU\SOFTWARE\Microsoft\Windows\CurrentVersion\Notifications\Settings\Windows.SystemToast.SecurityAndMaintenance";
        let _ = reg_set_value(toast_maint, "Enabled", "REG_DWORD", "0");

        emit_step(5, 7, "Удаление задач планировщика Defender...", "Видалення завдань планувальника Defender...", "Deleting scheduled tasks from Task Scheduler...");
        for t in tasks {
            let _ = Command::new("schtasks").args(["/change", "/tn", t, "/disable"]).creation_flags(CREATE_NO_WINDOW).status();
            let _ = Command::new("schtasks").args(["/delete", "/tn", t, "/f"]).creation_flags(CREATE_NO_WINDOW).status();
        }
        let _ = reg_delete_tree_lenient(r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Schedule\TaskCache\Tree\Microsoft\Windows\Windows Defender");

        emit_step(6, 7, "Зачистка всех остаточных папок в ProgramData и Program Files...", "Зачистка всіх залишкових папок у ProgramData та Program Files...", "Purging all residual folders in ProgramData and Program Files...");
        let prog_data = trusted_program_data();
        let prog_files = trusted_program_files();
        let prog_files_x86 = trusted_program_files_x86();
        purge_target_folder(&format!(r"{}\Microsoft\Windows Defender", prog_data));
        purge_target_folder(&format!(r"{}\Windows Defender", prog_files));
        purge_target_folder(&format!(r"{}\Windows Defender", prog_files_x86));
        purge_target_folder(&format!(r"{}\Windows Defender Advanced Threat Protection", prog_files));

        emit_step(7, 7, "Защитник Windows 11 и Центр безопасности полностью вырезаны!", "Захисник Windows 11 і Центр безпеки повністю вирізані!", "Windows 11 Defender and Security Center completely removed!");
        Ok(tr(
            &lang,
            "Защитник Windows 11 и Центр безопасности полностью вырезаны из системы! Для полного применения изменений рекомендуется перезагрузить компьютер.",
            "Захисник Windows 11 та Центр безпеки повністю вирізані із системи! Для повного застосування змін рекомендується перезавантажити комп'ютер.",
            "Windows 11 Defender and Windows Security App completely removed from system! A system reboot is recommended.",
        ))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn get_system_settings_status() -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let mut map = serde_json::Map::new();

        // 1. fsutil
        if let Some(v) = reg_get_dword(r"HKLM\SYSTEM\CurrentControlSet\Control\FileSystem", "NtfsDisableLastAccessUpdate") {
            map.insert("fsutil".to_string(), serde_json::json!(if (v & 1) == 1 { "opt" } else { "stock" }));
        }

        // 2. tdr
        if let Some(v) = reg_get_dword(r"HKLM\SYSTEM\CurrentControlSet\Control\GraphicsDrivers", "TdrDelay") {
            map.insert("tdr".to_string(), serde_json::json!(if v >= 10 { "10" } else { "remove" }));
        } else {
            map.insert("tdr".to_string(), serde_json::json!("remove"));
        }

        // 3. maintenance
        if let Some(v) = reg_get_dword(r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Schedule\Maintenance", "MaintenanceDisabled") {
            map.insert("maintenance".to_string(), serde_json::json!(if v == 1 { "disable" } else { "stock" }));
        } else {
            map.insert("maintenance".to_string(), serde_json::json!("stock"));
        }

        // 4. prefetch
        let pf = reg_get_dword(r"HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management\PrefetchParameters", "EnablePrefetcher");
        let sm = reg_get_dword(r"HKLM\SYSTEM\CurrentControlSet\Services\SysMain", "Start");
        if pf == Some(0) || sm == Some(4) {
            map.insert("prefetch".to_string(), serde_json::json!("off"));
        } else {
            map.insert("prefetch".to_string(), serde_json::json!("on"));
        }

        // 5. search
        if let Some(v) = reg_get_dword(r"HKLM\SYSTEM\CurrentControlSet\Services\WSearch", "Start") {
            map.insert("search".to_string(), serde_json::json!(if v == 4 { "off" } else { "on" }));
        }

        // 6. timesync
        if let Some(v) = reg_get_dword(r"HKLM\SYSTEM\CurrentControlSet\Services\W32Time", "Start") {
            map.insert("timesync".to_string(), serde_json::json!(if v == 2 { "on" } else { "off" }));
        }

        // 7 & 8: MMAgent (MemoryCompression & ApplicationPrelaunch)
        let ps_out = Command::new("powershell")
            .args(["-NoProfile", "-Command", "try { $m = Get-MMAgent -ErrorAction Stop; [PSCustomObject]@{ mc = [int]$m.MemoryCompression; ap = [int]$m.ApplicationPrelaunch } | ConvertTo-Json -Compress } catch { '{}' }"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        if let Ok(out) = ps_out {
            if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&out.stdout) {
                if let Some(mc) = val.get("mc").and_then(|v| v.as_i64()) {
                    map.insert("mmagent".to_string(), serde_json::json!(if mc == 1 { "enable" } else { "disable" }));
                }
                if let Some(ap) = val.get("ap").and_then(|v| v.as_i64()) {
                    map.insert("prelaunch".to_string(), serde_json::json!(if ap == 1 { "on" } else { "off" }));
                }
            }
        }

        // 9. hibernation
        let hiber_off = is_hibernation_off();
        map.insert("hibernation".to_string(), serde_json::json!(if hiber_off { "off" } else { "on" }));

        Ok(serde_json::Value::Object(map))
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn get_privacy_settings_status() -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let mut map = serde_json::Map::new();

        // 1. copilot (TurnOffWindowsCopilot == 1)
        let copilot_off = reg_get_dword(r"HKLM\SOFTWARE\Policies\Microsoft\Windows\WindowsCopilot", "TurnOffWindowsCopilot") == Some(1)
            || reg_get_dword(r"HKCU\Software\Policies\Microsoft\Windows\WindowsCopilot", "TurnOffWindowsCopilot") == Some(1);
        map.insert("copilot".to_string(), serde_json::json!(copilot_off));

        // 2. cortana (AllowCortana == 0)
        let cortana_off = reg_get_dword(r"HKLM\SOFTWARE\Policies\Microsoft\Windows\Windows Search", "AllowCortana") == Some(0);
        map.insert("cortana".to_string(), serde_json::json!(cortana_off));

        // 3. sync (DisableSettingSync == 1)
        let sync_off = reg_get_dword(r"HKLM\Software\Policies\Microsoft\Windows\SettingSync", "DisableSettingSync") == Some(1);
        map.insert("sync".to_string(), serde_json::json!(sync_off));

        // 4. diag (LetAppsAccessDiagnosticInfo == 2 or ConsentStore Deny)
        let diag_off = reg_get_dword(r"HKLM\SOFTWARE\Policies\Microsoft\Windows\AppPrivacy", "LetAppsAccessDiagnosticInfo") == Some(2)
            || reg_get_sz(r"HKCU\Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\diagnosticInfo", "Value").as_deref() == Some("Deny");
        map.insert("diag".to_string(), serde_json::json!(diag_off));

        // 5. hibernation (<SystemDrive>\hiberfil.sys does not exist or disabled)
        let hiber_off = is_hibernation_off();
        map.insert("hibernation".to_string(), serde_json::json!(hiber_off));

        // 8. telemetry master (AllowTelemetry == 0)
        let telemetry_off = reg_get_dword(r"HKLM\SOFTWARE\Policies\Microsoft\Windows\DataCollection", "AllowTelemetry") == Some(0);
        map.insert("telemetry".to_string(), serde_json::json!(telemetry_off));

        // 9. advertising ID (AdvertisingInfo Enabled == 0)
        let advertising_off = reg_get_dword(r"HKCU\Software\Microsoft\Windows\CurrentVersion\AdvertisingInfo", "Enabled") == Some(0)
            || reg_get_dword(r"HKLM\SOFTWARE\Policies\Microsoft\Windows\AdvertisingInfo", "DisabledByGroupPolicy") == Some(1);
        map.insert("advertising".to_string(), serde_json::json!(advertising_off));

        // 10. keylogger / typing insights (TIPC Enabled == 0)
        let keylogger_off = reg_get_dword(r"HKCU\Software\Microsoft\Input\TIPC", "Enabled") == Some(0);
        map.insert("keylogger".to_string(), serde_json::json!(keylogger_off));

        // 11. start menu suggestions (ContentDeliveryManager SystemPaneSuggestionsEnabled == 0)
        let suggestions_off = reg_get_dword(r"HKCU\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager", "SystemPaneSuggestionsEnabled") == Some(0);
        map.insert("suggestions".to_string(), serde_json::json!(suggestions_off));

        Ok(serde_json::Value::Object(map))
    }).await.map_err(|e| e.to_string())?
}

#[command]
fn get_available_drives() -> Vec<String> {
    use windows::Win32::Storage::FileSystem::GetLogicalDrives;
    let mask = unsafe { GetLogicalDrives() };
    let mut drives = Vec::new();
    for i in 0..26 {
        if (mask & (1 << i)) != 0 {
            let letter = (b'A' + i as u8) as char;
            drives.push(format!("{}:", letter));
        }
    }
    drives
}

#[command]
fn close_app(window: tauri::Window) {
    window.close().unwrap_or_default();
}

#[command]
fn minimize_app(window: tauri::Window) {
    window.minimize().unwrap_or_default();
}

#[command]
fn start_dragging(window: tauri::Window) {
    window.start_dragging().unwrap_or_default();
}

#[command]
async fn toggle_maximize_app(window: tauri::WebviewWindow) -> Result<bool, String> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{IsZoomed, ShowWindow, SW_MAXIMIZE, SW_RESTORE};

    let hwnd = window.hwnd().ok().map(|h| HWND(h.0));
    let is_max = if let Some(h) = hwnd {
        unsafe { IsZoomed(h).as_bool() }
    } else {
        window.is_maximized().unwrap_or(false)
    };

    if is_max {
        if let Some(h) = hwnd {
            unsafe { let _ = ShowWindow(h, SW_RESTORE); };
        }
        let _ = window.unmaximize();
        Ok(false)
    } else {
        if let Some(h) = hwnd {
            unsafe { let _ = ShowWindow(h, SW_MAXIMIZE); };
        }
        let _ = window.maximize();
        Ok(true)
    }
}

#[command]
fn is_app_maximized(window: tauri::WebviewWindow) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::IsZoomed;

    if let Ok(raw) = window.hwnd() {
        unsafe { IsZoomed(HWND(raw.0)).as_bool() }
    } else {
        window.is_maximized().unwrap_or(false)
    }
}

#[command]
async fn create_restore_point(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        // Checkpoint-Computer creates a VSS snapshot — if the user's "Skip" button on the
        // auto-backup overlay just hides the loading UI while this keeps running in the
        // background (which it does; Skip doesn't cancel it), a heavy Temp/WinSxS cleanup
        // started right after could have its mid-flight filesystem state caught by the
        // snapshot, or the snapshot itself could fail/timeout contending with it. Taking the
        // lock here means any such operation queues (via __BUSY__) until the snapshot
        // actually finishes, instead of racing it.
        let _guard = acquire_console_lock(&lang)?;
        // Best-effort: lifts Windows' default 24h cooldown between restore points so
        // Checkpoint-Computer below doesn't silently no-op if one was made recently. A
        // failure here (e.g. the policy key is locked down) shouldn't block the restore
        // point attempt itself, matching the original script's non-terminating `reg add`.
        // The prior value (or its absence) is captured so it can be put back after this
        // single Checkpoint-Computer call — leaving the cooldown permanently at 0 would be
        // a lasting system-policy change nobody asked for: every future installer/Windows-
        // Update-triggered restore point would then also skip the cooldown, churning
        // shadow-copy storage and evicting older restore points faster.
        const RESTORE_FREQ_PATH: &str = r"HKLM\Software\Microsoft\Windows NT\CurrentVersion\SystemRestore";
        const RESTORE_FREQ_NAME: &str = "SystemRestorePointCreationFrequency";
        let prior_freq: Option<u32> = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
            .open_subkey(r"Software\Microsoft\Windows NT\CurrentVersion\SystemRestore")
            .ok()
            .and_then(|k| k.get_value::<u32, _>(RESTORE_FREQ_NAME).ok());
        let _ = reg_set_value(RESTORE_FREQ_PATH, RESTORE_FREQ_NAME, "REG_DWORD", "0");

        // `Enable-ComputerRestore -Drive "C:\"` assumed the system drive is always C: — on a
        // multi-boot machine or a recovery-partition-shuffled OEM image where Windows lives
        // on a different letter, this silently enabled System Restore on the WRONG volume
        // and Checkpoint-Computer then failed. system_root()'s first two characters are the
        // actual system drive letter this Windows installation is running from.
        let sys_drive = system_root().chars().take(2).collect::<String>();
        let success_msg = tr(&lang, "Точка восстановления успешно создана", "Точку відновлення успішно створено", "Restore point created successfully");
        let script = format!(r#"
            [Console]::OutputEncoding = [System.Text.Encoding]::UTF8
            $OutputEncoding = [System.Text.Encoding]::UTF8
            try {{
                Enable-ComputerRestore -Drive '{}\' -ErrorAction SilentlyContinue
                Checkpoint-Computer -Description "WinZen Backup" -RestorePointType "MODIFY_SETTINGS" -ErrorAction Stop
                Write-Output "{}"
            }} catch {{
                Write-Error $_.Exception.Message
                exit 1
            }}
        "#, sys_drive, success_msg);

        let output = Command::new("powershell")
            .args(["-NoProfile", "-Command", &script])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| tr(&lang, &format!("Ошибка запуска: {}", e), &format!("Помилка запуску: {}", e), &format!("Failed to start: {}", e)))?;

        // Restore whatever was there before, regardless of whether Checkpoint-Computer
        // itself succeeded — this cooldown override was only ever meant to cover this one
        // attempt.
        match prior_freq {
            Some(v) => { let _ = reg_set_value(RESTORE_FREQ_PATH, RESTORE_FREQ_NAME, "REG_DWORD", &v.to_string()); }
            None => { let _ = reg_delete_value_lenient(RESTORE_FREQ_PATH, RESTORE_FREQ_NAME); }
        }

        if output.status.success() {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            if now > 0 {
                update_last_restore_point_time(now);
            }
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
        }
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn open_system_restore(lang: String) -> Result<String, String> {
    let exe = format!(r"{}\System32\rstrui.exe", system_root());
    Command::new(&exe)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| tr(&lang, &format!("Ошибка запуска: {}", e), &format!("Помилка запуску: {}", e), &format!("Failed to start: {}", e)))?;
    Ok(tr(&lang, "Восстановление системы запущено", "Відновлення системи запущено", "System Restore launched"))
}

#[command]
async fn open_system_protection(lang: String) -> Result<String, String> {
    let exe = format!(r"{}\System32\SystemPropertiesProtection.exe", system_root());
    Command::new(&exe)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| tr(&lang, &format!("Ошибка запуска: {}", e), &format!("Помилка запуску: {}", e), &format!("Failed to start: {}", e)))?;
    Ok(tr(&lang, "Свойства защиты системы открыты", "Властивості захисту системи відкрито", "System Protection properties opened"))
}

#[command]
fn open_url(url: String) -> Result<(), String> {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err("Only HTTPS and HTTP URLs are permitted".into());
    }
    let wide_url: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    let wide_op: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        windows::Win32::UI::Shell::ShellExecuteW(
            None,
            windows::core::PCWSTR::from_raw(wide_op.as_ptr()),
            windows::core::PCWSTR::from_raw(wide_url.as_ptr()),
            None,
            None,
            windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        );
    }
    Ok(())
}

#[command]
async fn export_profile(json_data: String, lang: String) -> Result<String, String> {
    // Диалог сохранения файла ждёт пользователя неограниченное время.
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("WinZen Profile", &["json"])
            .set_file_name("winzen_profile.json")
            .save_file()
        {
            std::fs::write(&path, json_data).map_err(|e| tr(&lang, &format!("Ошибка записи: {}", e), &format!("Помилка запису: {}", e), &format!("Failed to write: {}", e)))?;
            Ok(path.to_string_lossy().into_owned())
        } else {
            Err("__CANCELLED__".into())
        }
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn import_profile(lang: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("WinZen Profile", &["json"])
            .pick_file()
        {
            std::fs::read_to_string(&path).map_err(|e| tr(&lang, &format!("Ошибка чтения: {}", e), &format!("Помилка читання: {}", e), &format!("Failed to read: {}", e)))
        } else {
            Err("__CANCELLED__".into())
        }
    }).await.map_err(|e| e.to_string())?
}

#[command]
fn is_dev_mode() -> bool {
    if cfg!(debug_assertions) {
        return true;
    }
    if let Ok(exe_path) = std::env::current_exe() {
        let path_str = exe_path.to_string_lossy().to_lowercase();
        if path_str.contains(r"target\debug") || path_str.contains("target/debug") {
            return true;
        }
    }
    false
}

fn cleanup_dev_autostart_entries() {
    let schtasks_path = format!(r"{}\System32\schtasks.exe", system_root());

    // 1. Delete legacy dev task RunWinZen (which pointed to target\debug\winzen.exe)
    let _ = Command::new(&schtasks_path)
        .args(["/delete", "/tn", "RunWinZen", "/f"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    // 2. Inspect WinZen_Autostart: if it points to target\debug or dev path, delete it
    if let Ok(query) = Command::new(&schtasks_path)
        .args(["/query", "/tn", "WinZen_Autostart", "/fo", "LIST", "/v"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        if query.status.success() {
            let text = String::from_utf8_lossy(&query.stdout).to_lowercase();
            if text.contains(r"target\debug") || text.contains("target/debug") || text.contains("rustroverprojects") {
                let _ = Command::new(&schtasks_path)
                    .args(["/delete", "/tn", "WinZen_Autostart", "/f"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output();
            }
        }
    }

    // 3. Inspect Registry Run keys (HKCU & HKLM) for any WinZen dev path
    for hkey_str in &[r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", r"HKLM\Software\Microsoft\Windows\CurrentVersion\Run"] {
        if let Ok(reg_out) = Command::new("reg")
            .args(["query", hkey_str, "/v", "WinZen"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            if reg_out.status.success() {
                let val = String::from_utf8_lossy(&reg_out.stdout).to_lowercase();
                if val.contains(r"target\debug") || val.contains("target/debug") || val.contains("rustroverprojects") {
                    let _ = Command::new("reg")
                        .args(["delete", hkey_str, "/v", "WinZen", "/f"])
                        .creation_flags(CREATE_NO_WINDOW)
                        .output();
                }
            }
        }
    }
}

#[command]
async fn enable_autostart(minimized: Option<bool>, lang: Option<String>) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        if is_dev_mode() {
            let l = lang.unwrap_or_else(|| "en".to_string());
            return Err(tr(
                &l,
                "Автозапуск отключен в режиме разработки (доступен только в релизном билде)",
                "Автозапуск вимкнено в режимі розробки (доступний лише в релізній збірці)",
                "Autostart is disabled in development mode (available only in release build)",
            ));
        }

        cleanup_dev_autostart_entries();

        let exe_path = std::env::current_exe().map_err(|e| e.to_string())?;
        let exe_path_str = exe_path.to_str().ok_or("Invalid exe path")?;

        let should_minimize = minimized.unwrap_or_else(is_tray_mode_enabled);
        let tr_cmd = if should_minimize {
            format!("\"{}\" --minimized", exe_path_str)
        } else {
            format!("\"{}\"", exe_path_str)
        };

        let schtasks_path = format!(r"{}\System32\schtasks.exe", system_root());
        let output = Command::new(&schtasks_path)
            .args([
                "/create",
                "/tn", "WinZen_Autostart",
                "/tr", &tr_cmd,
                "/sc", "onlogon",
                "/rl", "highest",
                "/f"
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| e.to_string())?;

        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let err = if err.is_empty() {
                String::from_utf8_lossy(&output.stdout).trim().to_string()
            } else {
                err
            };
            return Err(if err.is_empty() { format!("schtasks failed with {}", output.status) } else { err });
        }
        Ok(())
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn disable_autostart() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(|| {
        cleanup_dev_autostart_entries();

        let schtasks_path = format!(r"{}\System32\schtasks.exe", system_root());
        let query = Command::new(&schtasks_path)
            .args(["/query", "/tn", "WinZen_Autostart"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| e.to_string())?;
        if !query.status.success() {
            // Task does not exist — already disabled
            return Ok(());
        }

        let output = Command::new(&schtasks_path)
            .args(["/delete", "/tn", "WinZen_Autostart", "/f"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| e.to_string())?;

        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let err = if err.is_empty() {
                String::from_utf8_lossy(&output.stdout).trim().to_string()
            } else {
                err
            };
            return Err(if err.is_empty() { format!("schtasks failed with {}", output.status) } else { err });
        }
        Ok(())
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn check_autostart() -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(|| {
        cleanup_dev_autostart_entries();

        if is_dev_mode() {
            return Ok(false);
        }

        let schtasks_path = format!(r"{}\System32\schtasks.exe", system_root());
        let output = Command::new(&schtasks_path)
            .args(["/query", "/tn", "WinZen_Autostart", "/fo", "LIST", "/v"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| e.to_string())?;

        if !output.status.success() {
            return Ok(false);
        }

        let stdout_str = String::from_utf8_lossy(&output.stdout).to_lowercase();
        if stdout_str.contains(r"target\debug") || stdout_str.contains("target/debug") || stdout_str.contains("rustroverprojects") {
            let _ = Command::new(&schtasks_path)
                .args(["/delete", "/tn", "WinZen_Autostart", "/f"])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            return Ok(false);
        }

        Ok(true)
    }).await.map_err(|e| e.to_string())?
}

macro_rules! apply_vibrancy_mode {
    ($win:expr, $mode:expr) => {{
        use window_vibrancy::{apply_acrylic, apply_mica, clear_acrylic, clear_mica};
        let _ = clear_acrylic($win);
        let _ = clear_mica($win);
        match $mode {
            "acrylic" => apply_acrylic($win, Some((10, 11, 22, 170))).map_err(|e| e.to_string()),
            "none" | "off" => Ok(()),
            _ => {
                if let Err(e) = apply_mica($win, Some(true)) {
                    apply_acrylic($win, Some((10, 11, 22, 170))).map_err(|_| e.to_string())
                } else {
                    Ok(())
                }
            }
        }
    }};
}

#[command]
fn set_window_effect(window: tauri::Window, effect: String) -> Result<String, String> {
    if let Ok(mut guard) = CURRENT_WINDOW_EFFECT.write() {
        *guard = Some(effect.clone());
    }
    apply_vibrancy_mode!(&window, effect.as_str())?;
    Ok("Effect applied".into())
}

#[command]
async fn write_log(msg: String) {
    let _ = tauri::async_runtime::spawn_blocking(move || {
        use std::fs::OpenOptions;
        use std::io::Write;
        let localappdata = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| "C:\\Temp".into());
        let log_dir = format!(r"{}\winzen", localappdata);
        let _ = fs::create_dir_all(&log_dir);
        let log_file = format!(r"{}\winzen.log", log_dir);
        
        // Если лог-файл стал больше 2 МБ, очищаем его
        if let Ok(metadata) = std::fs::metadata(&log_file) {
            if metadata.len() > 2 * 1024 * 1024 {
                let _ = std::fs::remove_file(&log_file);
            }
        }
        
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log_file) {
            let _ = writeln!(file, "{}", msg);
        }
    }).await;
}

fn migrate_legacy_data() {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let local_path = std::path::PathBuf::from(&local);
        let target_dir = local_path.join("winzen");
        let marker_file = target_dir.join(".migration_complete");

        if marker_file.exists() {
            return;
        }

        let legacy_old = local_path.join("WinZen");
        let legacy_com = local_path.join("com.winzen.dev");

        let _ = fs::create_dir_all(&target_dir);

        // 1. Copy files from legacy WinZen folder (perf_scheme_imported, window_geometry.json, winzen.log)
        if legacy_old.exists() {
            if let Ok(entries) = fs::read_dir(&legacy_old) {
                for entry in entries.flatten() {
                    let Ok(ft) = entry.file_type() else { continue; };
                    if ft.is_symlink() { continue; }
                    let src = entry.path();
                    if ft.is_file() {
                        let dst = target_dir.join(entry.file_name());
                        if !dst.exists() {
                            let _ = fs::copy(&src, &dst);
                        }
                    }
                }
            }
        }

        // 2. Copy EBWebView from legacy com.winzen.dev if target doesn't have it
        let old_eb = legacy_com.join("EBWebView");
        let new_eb = target_dir.join("EBWebView");
        if old_eb.exists() && !new_eb.exists() {
            let _ = fs::create_dir_all(&new_eb);
            copy_dir_recursive(&old_eb, &new_eb);
        }

        let _ = fs::write(&marker_file, "1");
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    if let Ok(entries) = fs::read_dir(src) {
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else { continue; };
            if ft.is_symlink() {
                continue; // Skip symlinks/junctions to prevent recursion loops and path escapes
            }
            let path = entry.path();
            let dest_path = dst.join(entry.file_name());
            if ft.is_dir() {
                let _ = fs::create_dir_all(&dest_path);
                copy_dir_recursive(&path, &dest_path);
            } else if ft.is_file() && !dest_path.exists() {
                let _ = fs::copy(&path, &dest_path);
            }
        }
    }
}


// ============================================================================
// WINDOWS PRIVACY POLICIES (115 TOGGLES ENGINE)
// ============================================================================

#[derive(Serialize, serde::Deserialize, Clone, Debug)]
pub struct ShutUp10RegKey {
    pub root: String,
    pub key: String,
    pub value_type: String,
    pub value_name: String,
    #[serde(default)]
    pub enable_cmd: String,
    #[serde(default)]
    pub enable_val: String,
    #[serde(default)]
    pub disable_cmd: String,
    #[serde(default)]
    pub disable_val: String,
    #[serde(default)]
    pub default_val: String,
    #[serde(default)]
    pub ignore_status: bool,
}

#[derive(Serialize, serde::Deserialize, Clone, Debug)]
pub struct ShutUp10Action {
    pub r#type: String,
    pub cmd: String,
    pub val: String,
}

#[derive(Serialize, serde::Deserialize, Clone, Debug)]
pub struct ShutUp10Setting {
    pub code: String,
    pub category_id: String,
    pub category_ru: String,
    #[serde(default)]
    pub category_uk: String,
    #[serde(default)]
    pub category_en: String,
    pub setting_id: String,
    pub title_ru: String,
    #[serde(default)]
    pub title_uk: String,
    #[serde(default)]
    pub title_en: String,
    pub desc_ru: String,
    #[serde(default)]
    pub desc_uk: String,
    #[serde(default)]
    pub desc_en: String,
    pub recommendation: String,
    pub reg_keys: Vec<ShutUp10RegKey>,
    pub actions: Vec<ShutUp10Action>,
    #[serde(default)]
    pub services: Vec<String>,
    #[serde(default)]
    pub tasks: Vec<String>,
    #[serde(default)]
    pub enabled: bool,
}

static SHUTUP10_DB: OnceLock<Vec<ShutUp10Setting>> = OnceLock::new();
static CURRENT_USER_SID: OnceLock<String> = OnceLock::new();
static OFFICE_MAJOR_VERSION: OnceLock<String> = OnceLock::new();

fn get_current_user_sid() -> &'static str {
    CURRENT_USER_SID.get_or_init(|| {
        if let Ok(out) = Command::new("whoami")
            .args(["/user", "/fo", "csv", "/nh"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            let s = String::from_utf8_lossy(&out.stdout);
            if let Some(last_col) = s.trim().split(',').next_back() {
                let sid = last_col.trim().trim_matches('"');
                if sid.starts_with("S-1-") {
                    return sid.to_string();
                }
            }
        }
        String::new()
    })
}

/// Ported 1:1 from `OOSoftware.ShutUp10.Lib.Engine.WinSys.Office`:
/// Reads `VersionToReport` or `Path` from ClickToRun / InstallRoot, falling back to `"16"`.
fn get_office_major_version() -> &'static str {
    OFFICE_MAJOR_VERSION.get_or_init(|| {
        let hklm = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE);
        let paths = [
            r"SOFTWARE\Microsoft\Office\ClickToRun\Configuration",
            r"SOFTWARE\Microsoft\Office\Common\InstallRoot",
        ];
        for p in paths {
            if let Ok(key) = hklm.open_subkey_with_flags(p, winreg::enums::KEY_READ) {
                if let Ok(ver) = key.get_value::<String, _>("VersionToReport") {
                    if let Some(major) = ver.split('.').next() {
                        if !major.is_empty() && major.chars().all(|c| c.is_ascii_digit()) {
                            return major.to_string();
                        }
                    }
                }
                if let Ok(path_str) = key.get_value::<String, _>("Path") {
                    if let Some(idx) = path_str.rfind(r"\Office") {
                        let after = &path_str[idx + 7..];
                        if after.len() >= 2 && after[..2].chars().all(|c| c.is_ascii_digit()) {
                            return after[..2].to_string();
                        }
                    }
                }
            }
        }
        "16".to_string()
    })
}

fn resolve_shutup10_reg_path(root: &str, key: &str) -> Option<String> {
    let mut resolved = key.trim_start_matches("$\"").trim_matches('"').to_string();
    if resolved.contains("{UserSID}") {
        let sid = get_current_user_sid();
        if sid.is_empty() {
            return None;
        }
        resolved = resolved.replace("{UserSID}", sid);
    }
    if resolved.contains("{Office.OfficeMajorVersion}") {
        resolved = resolved.replace("{Office.OfficeMajorVersion}", get_office_major_version());
    }
    Some(format!("{}\\{}", root, resolved))
}

fn is_shutup10_policy_path(subkey: &str) -> bool {
    let lower = subkey.to_ascii_lowercase();
    lower.starts_with(r"software\policies\")
        || lower.starts_with(r"software\microsoft\windows\currentversion\policies\")
}

/// Ported 1:1 from `OORegistry.TryDeleteEmptyPolicyAncestors`:
/// Deletes empty policy subkeys up the hierarchy so Windows Settings does not display
/// "Some of these settings are managed by your organization" after reverting policies.
fn try_delete_empty_policy_ancestors(hive: &str, subkey: &str) {
    if !is_shutup10_policy_path(subkey) {
        return;
    }
    let Ok(root) = reg_root(hive) else {
        return;
    };
    let mut current = subkey.to_string();
    while is_shutup10_policy_path(&current) {
        let is_empty = match root.open_subkey_with_flags(&current, winreg::enums::KEY_READ) {
            Ok(k) => k.enum_values().next().is_none() && k.enum_keys().next().is_none(),
            Err(_) => false,
        };
        if !is_empty {
            break;
        }
        if root.delete_subkey(&current).is_err() {
            break;
        }
        if let Some(idx) = current.rfind('\\') {
            current.truncate(idx);
        } else {
            break;
        }
    }
}

/// Cleans up any forced `DnsOverHttpsMode` policy under `HKLM\SOFTWARE\Policies\Microsoft\Edge`
/// to prevent hijacking the browser's DNS resolution mode or breaking internal/corporate DNS resolvers.
fn update_edge_dns_over_https_mode() {
    let _ = reg_delete_value_lenient(r"HKLM\SOFTWARE\Policies\Microsoft\Edge", "DnsOverHttpsMode");
    try_delete_empty_policy_ancestors("HKLM", r"SOFTWARE\Policies\Microsoft\Edge");
}

fn load_shutup10_db() -> &'static Vec<ShutUp10Setting> {
    SHUTUP10_DB.get_or_init(|| {
        let json_bytes = include_bytes!("../resources/shutup10_database.json");
        match serde_json::from_slice(json_bytes) {
            Ok(db) => db,
            Err(e) => {
                eprintln!("[SHUTUP10] ERROR parsing shutup10_database.json: {e}");
                Vec::new()
            }
        }
    })
}

fn check_shutup10_setting_enabled(s: &ShutUp10Setting) -> bool {
    if s.reg_keys.is_empty() {
        return false;
    }
    let mut checked_any = false;
    for rk in &s.reg_keys {
        if rk.ignore_status {
            continue;
        }
        let Some(full_path) = resolve_shutup10_reg_path(&rk.root, &rk.key) else {
            return false;
        };
        checked_any = true;

        let en_cmd = if rk.enable_cmd.is_empty() {
            s.actions
                .iter()
                .find(|a| a.r#type == "Neutral")
                .map(|a| a.cmd.as_str())
                .unwrap_or("Edit")
        } else {
            rk.enable_cmd.as_str()
        };

        let en_val = if rk.enable_cmd.is_empty() {
            s.actions
                .iter()
                .find(|a| a.r#type == "Neutral")
                .map(|a| a.val.as_str())
                .unwrap_or("0")
        } else {
            rk.enable_val.as_str()
        };

        match en_cmd {
            "Delete" => {
                let exists = match rk.value_type.as_str() {
                    "DWord" => reg_get_dword(&full_path, &rk.value_name).is_some(),
                    _ => reg_get_sz(&full_path, &rk.value_name).is_some(),
                };
                if exists {
                    return false;
                }
            }
            "EditAnd" => {
                let Some(actual) = reg_get_dword(&full_path, &rk.value_name) else {
                    return false;
                };
                let mask: u32 = en_val.parse().unwrap_or(0);
                if (mask & actual) != actual {
                    return false;
                }
            }
            "EditOr" => {
                let Some(actual) = reg_get_dword(&full_path, &rk.value_name) else {
                    return false;
                };
                let mask: u32 = en_val.parse().unwrap_or(0);
                if (actual & mask) != mask {
                    return false;
                }
            }
            _ => match rk.value_type.as_str() {
                "DWord" => {
                    let expected_num: u32 = en_val.parse().unwrap_or(0);
                    if reg_get_dword(&full_path, &rk.value_name) != Some(expected_num) {
                        return false;
                    }
                }
                "String" | "ExpandString" => {
                    let Some(actual) = reg_get_sz(&full_path, &rk.value_name) else {
                        return false;
                    };
                    if !actual.eq_ignore_ascii_case(en_val) {
                        return false;
                    }
                }
                "Binary" => {
                    let expected_bytes: Vec<u8> = en_val
                        .split(|c: char| c.is_whitespace() || c == ',' || c == '-')
                        .filter(|s| !s.is_empty())
                        .filter_map(|s| u8::from_str_radix(s.trim_start_matches("0x"), 16).ok())
                        .collect();
                    let Some(actual) = reg_get_binary(&full_path, &rk.value_name) else {
                        return false;
                    };
                    if expected_bytes.is_empty() || actual != expected_bytes {
                        return false;
                    }
                }
                _ => {
                    if reg_get_dword(&full_path, &rk.value_name).is_none() {
                        return false;
                    }
                }
            },
        }
    }
    checked_any
}

#[command]
async fn get_shutup10_database() -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let db = load_shutup10_db();
        let mut list = Vec::with_capacity(db.len());

        for item in db {
            let mut item_clone = item.clone();
            item_clone.enabled = check_shutup10_setting_enabled(item);
            list.push(item_clone);
        }

        serde_json::to_value(list).map_err(|e| e.to_string())
    }).await.map_err(|e| e.to_string())?
}

pub const LITE_CODES: &[&str] = &[
    "A001", "A002", "A003", "A005", "P007", "P025", "P023", "P082", "P084", "C002",
    "C013", "C007", "C008", "C009", "C010", "C011", "C015", "L001", "L003", "L008",
    "K001", "K002", "K005", "M022", "M004", "M005", "M026", "M028", "M032",
    "M033", "M034", "D001", "D002", "D003", "D104", "P001", "P002", "P003", "P004",
    "P005", "P008", "P026", "P027", "P028", "P065", "P066", "P067", "P070", "P069",
    "P095", "P096", "M025", "M029", "M030", "M031", "S001", "S002", "S003", "Y001",
    "Y002", "Y003", "Y004", "Y005", "Y006", "Y007", "M016", "U001",
    "U004", "U006", "U007", "U008", "C101", "C204", "C205", "C102", "C104", "C103",
    "C206", "C207", "C208", "C209", "C210", "C211", "M006", "W001", "W011",
];

fn apply_shutup10_setting_internal(s: &ShutUp10Setting, enable: bool) -> Result<(), String> {
    let mut touched_edge_hklm = false;
    let mut first_err: Option<String> = None;
    for rk in &s.reg_keys {
        let Some(full_path) = resolve_shutup10_reg_path(&rk.root, &rk.key) else {
            continue;
        };
        if rk.root.eq_ignore_ascii_case("HKLM")
            && rk.key.eq_ignore_ascii_case(r"SOFTWARE\Policies\Microsoft\Edge")
        {
            touched_edge_hklm = true;
        }
        let reg_type_str = match rk.value_type.as_str() {
            "DWord" => "REG_DWORD",
            "Binary" => "REG_BINARY",
            "ExpandString" => "REG_EXPAND_SZ",
            _ => "REG_SZ",
        };

        let (cmd, val) = if enable {
            if !rk.enable_cmd.is_empty() {
                (rk.enable_cmd.as_str(), rk.enable_val.as_str())
            } else {
                let act = s.actions.iter().find(|a| a.r#type == "Neutral");
                (
                    act.map(|a| a.cmd.as_str()).unwrap_or("Edit"),
                    act.map(|a| a.val.as_str()).unwrap_or("0"),
                )
            }
        } else if !rk.disable_cmd.is_empty() {
            (rk.disable_cmd.as_str(), rk.disable_val.as_str())
        } else {
            let act = s.actions.iter().find(|a| a.r#type == "FactoryDefault");
            (
                act.map(|a| a.cmd.as_str()).unwrap_or("Delete"),
                act.map(|a| a.val.as_str()).unwrap_or(""),
            )
        };

        let write_res = match cmd {
            "Delete" => {
                let res = reg_delete_value_lenient(&full_path, &rk.value_name);
                if res.is_ok() {
                    if let Ok((hive, subkey)) = split_reg_path(&full_path) {
                        try_delete_empty_policy_ancestors(hive, subkey);
                    }
                }
                res
            }
            "EditAnd" => {
                let def_num: u32 = rk.default_val.parse().unwrap_or(0);
                let cur = reg_get_dword(&full_path, &rk.value_name).unwrap_or(def_num);
                let mask: u32 = val.parse().unwrap_or(0xFFFF_FFFF);
                let new_val = (cur & mask).to_string();
                reg_set_value(&full_path, &rk.value_name, "REG_DWORD", &new_val)
            }
            "EditOr" => {
                let def_num: u32 = rk.default_val.parse().unwrap_or(0);
                let cur = reg_get_dword(&full_path, &rk.value_name).unwrap_or(def_num);
                let mask: u32 = val.parse().unwrap_or(0);
                let new_val = (cur | mask).to_string();
                reg_set_value(&full_path, &rk.value_name, "REG_DWORD", &new_val)
            }
            _ => reg_set_value(&full_path, &rk.value_name, reg_type_str, val),
        };
        if let Err(e) = write_res {
            if !rk.ignore_status && first_err.is_none() {
                first_err = Some(format!("{}\\{}: {}", full_path, rk.value_name, e));
            }
        }
    }

    if touched_edge_hklm {
        update_edge_dns_over_https_mode();
    }

    for svc in &s.services {
        let start_mode = if enable { "disabled" } else { "auto" };
        let _ = Command::new("sc.exe")
            .args(["config", svc, &format!("start={}", start_mode)])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }

    match first_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

#[command]
async fn toggle_shutup10_setting(code: String, enable: bool, lang: Option<String>) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let _policy_guard = acquire_policy_lock();
        let lang_str = lang.as_deref().unwrap_or("en");
        let db = load_shutup10_db();
        let matches: Vec<&ShutUp10Setting> = db.iter().filter(|s| s.code == code).collect();
        if matches.is_empty() {
            return Err(tr(
                lang_str,
                &format!("Параметр {} не найден", code),
                &format!("Параметр {} не знайдено", code),
                &format!("Setting {} not found", code),
            ));
        }

        for s in matches {
            apply_shutup10_setting_internal(s, enable)?;
        }

        Ok(if enable {
            tr(lang_str, "Настройка применена", "Налаштування застосовано", "Setting applied")
        } else {
            tr(lang_str, "Настройка сброшена", "Налаштування скинуто", "Setting reset")
        })
    }).await.map_err(|e| e.to_string())?
}

#[command]
async fn apply_shutup10_batch(codes: Vec<String>, enable: bool, lang: Option<String>) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let _policy_guard = acquire_policy_lock();
        let lang_str = lang.as_deref().unwrap_or("en");
        let db = load_shutup10_db();
        let code_set: std::collections::HashSet<String> = codes.into_iter().collect();
        let mut count = 0;
        let mut first_err: Option<String> = None;

        for s in db {
            if code_set.contains(&s.code) {
                let currently_on = check_shutup10_setting_enabled(s);
                if currently_on != enable {
                    match apply_shutup10_setting_internal(s, enable) {
                        Ok(()) => count += 1,
                        Err(e) => {
                            if first_err.is_none() {
                                first_err = Some(format!("{}: {}", s.code, e));
                            }
                        }
                    }
                }
            }
        }

        if count == 0 {
            if let Some(err) = first_err {
                return Err(err);
            }
        }

        Ok(tr(
            lang_str,
            &format!("Обновлено параметров: {}", count),
            &format!("Оновлено параметрів: {}", count),
            &format!("Updated parameters: {}", count),
        ))
    }).await.map_err(|e| e.to_string())?
}



#[command]
async fn apply_shutup10_profile(profile: String, lang: Option<String>) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let _policy_guard = acquire_policy_lock();
        let lang_str = lang.as_deref().unwrap_or("en");
        let db = load_shutup10_db();
        let lite_codes: std::collections::HashSet<&'static str> = LITE_CODES.iter().copied().collect();
        let target_set: std::collections::HashSet<&str> = match profile.as_str() {
            "LITE" => lite_codes.into_iter().collect(),
            "HARD" => db.iter().map(|s| s.code.as_str()).collect(),
            "RESET" | "ALL_OFF" => std::collections::HashSet::new(),
            _ => return Err(tr(
                lang_str,
                &format!("Неизвестный профиль: {}", profile),
                &format!("Невідомий профіль: {}", profile),
                &format!("Unknown profile: {}", profile),
            )),
        };

        let is_reset = profile == "RESET" || profile == "ALL_OFF";
        let mut count = 0;
        let mut first_err: Option<String> = None;

        for s in db {
            let code_str = s.code.as_str();
            let should_be_on = !is_reset && target_set.contains(code_str);
            let currently_on = check_shutup10_setting_enabled(s);
            if should_be_on {
                if !currently_on {
                    match apply_shutup10_setting_internal(s, true) {
                        Ok(()) => count += 1,
                        Err(e) => if first_err.is_none() { first_err = Some(format!("{}: {}", s.code, e)); },
                    }
                }
            } else if currently_on {
                match apply_shutup10_setting_internal(s, false) {
                    Ok(()) => {
                        if is_reset { count += 1; }
                    }
                    Err(e) => if first_err.is_none() { first_err = Some(format!("{}: {}", s.code, e)); },
                }
            }
        }

        if count == 0 {
            if let Some(err) = first_err {
                return Err(err);
            }
        }

        if is_reset {
            Ok(tr(
                lang_str,
                "Все параметры политик приватности сброшены",
                "Усі параметри політик приватності скинуто",
                "All privacy policy parameters reset to Windows defaults",
            ))
        } else {
            Ok(tr(
                lang_str,
                &format!("Применён профиль {} (активировано {} параметров)", profile, count),
                &format!("Застосовано профіль {} (активовано {} параметрів)", profile, count),
                &format!("Applied profile {} ({} parameters enabled)", profile, count),
            ))
        }
    }).await.map_err(|e| e.to_string())?
}

fn init_process_job_object() {
    unsafe {
        use windows::Win32::System::JobObjects::{
            CreateJobObjectW, SetInformationJobObject, AssignProcessToJobObject,
            JobObjectExtendedLimitInformation, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;

        if let Ok(job) = CreateJobObjectW(None, None) {
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

            let res = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );

            if res.is_ok() {
                let cur = GetCurrentProcess();
                let _ = AssignProcessToJobObject(job, cur);
            }
            let _ = job;
        }
    }
}

fn init_app_user_model_id() {
    unsafe {
        use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
        use windows::core::w;
        let _ = SetCurrentProcessExplicitAppUserModelID(w!("KansoSoft.WinZen.1.0"));
    }
}

fn main() {
    init_app_user_model_id();
    init_process_job_object();
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--cleanup-dev-autostart") {
        cleanup_dev_autostart_entries();
        return;
    }

    migrate_legacy_data();
    // WebView2 (Chromium) has no default cap on its own disk cache (GPU shader cache, V8
    // code cache, network temp files) — over months of use %LOCALAPPDATA%\WinZen\EBWebView
    // grows to several GB with nothing ever evicting it. Setting this before the webview is
    // created caps it at 1 GB (data) / 256 MB (media); Chromium LRU-evicts past that on its
    // own. `is_none()` respects an operator-set override rather than clobbering it, and this
    // must run before Tauri's Builder creates the webview environment, so it's the first
    // thing main() does.
    if std::env::var_os("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").is_none() {
        std::env::set_var(
            "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
            "--disk-cache-size=1073741824 --media-cache-size=268435456",
        );
    }

    let app = tauri::Builder::default()
        // Two copies of WinZen would both take the (process-local) CONSOLE_LOCK and race
        // `ensure_winzen_power_scheme`, plus nothing stops both from running SFC/DISM
        // against the same servicing store at once — the exact scenario CONSOLE_LOCK exists
        // to prevent, just across processes instead of within one. Must be registered before
        // any other plugin/setup per tauri-plugin-single-instance's own requirement.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            use tauri::Manager;
            if app.get_webview_window("main").is_some() {
                // show_window (not a bare unminimize()+set_focus()) — after close-to-tray
                // the window is HIDDEN, not minimized, and unminimize() is just
                // set_minimized(false); it can't undo hide(), so a second launch while the
                // app sits in the tray used to silently do nothing.
                show_window(app);
            }
            // Else: the plugin's cross-process listener raced .setup() and arrived before
            // the main window exists yet. Nothing to do here — .setup() unconditionally
            // shows the window itself once it's created, so this second-launch signal
            // doesn't need to be remembered or acted on separately.
        }))
                .on_window_event(|window, event| {
            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    // Saved unconditionally, BEFORE hide()/prevent_close() — not just when
                    // minimize-to-tray is on. With minimize-to-tray OFF, the window is about
                    // to be destroyed and RunEvent::Exit's own save_current call runs too
                    // late to find a live window/HWND to read from, so geometry was silently
                    // never persisted at all for anyone with that setting off. And even when
                    // minimize-to-tray IS on, reading placement before hide() (rather than
                    // after, as this used to) avoids depending on whether a hidden window's
                    // GetWindowPlacement still reports its pre-hide showCmd — window_geom's
                    // own docs only guarantee that for rcNormalPosition, not showCmd.
                    if let Some(webview_window) = window.get_webview_window("main") {
                        window_geom::save_current(&webview_window);
                    }
                    let minimize = MINIMIZE_TO_TRAY.load(Ordering::SeqCst);
                    if minimize {
                        api.prevent_close();
                        schedule_debounced_trim(window.app_handle());
                        let _ = window.hide();
                    } else if is_system_operation_active() {
                        // Same protection as tray "quit": refusing to exit while a system
                        // operation is active prevents orphaning elevated child processes
                        // (cmd.exe/servicing tools) and releasing CONSOLE_LOCK prematurely.
                        api.prevent_close();
                        let _ = window.emit("quit-blocked", ());
                    }
                }
                // WindowEvent::Focused does not need to call wv.set_size() or
                // window.set_size(). Calling wv.set_size() during window restore
                // animations passes transient 0x0 sizes and freezes WebView2
                // composition (causing a blank white/black screen). WebView2 in
                // Tauri 2.x automatically tracks parent client bounds via
                // DirectComposition natively.
                //
                // HOWEVER: If msedgewebview2.exe was killed while the window was
                // minimized to the Taskbar (or in background), unminimizing via Taskbar
                // focus does NOT route through show_window(). We inspect child
                // processes here to auto-resurrect dead WebView2 instances.
                WindowEvent::Focused(focused) => {
                    if *focused {
                        cancel_scheduled_trim();
                        if !has_live_webview_process() {
                            restart_webview_window(window.app_handle());
                        }
                    }
                }
                // Live window interaction (Round 10): if window was already focused and open when
                // msedgewebview2.exe crashed, any move or resize immediately triggers recovery:
                WindowEvent::Moved(_) | WindowEvent::Resized(_) if !has_live_webview_process() => {
                    restart_webview_window(window.app_handle());
                }
                _ => {}
            }
        })
        .setup(|app| {
            std::thread::spawn(ensure_winzen_power_scheme);
            std::thread::spawn(cleanup_dev_autostart_entries);
            let args: Vec<String> = std::env::args().collect();
            let is_minimized_arg = args.contains(&"--minimized".to_string());
            let tray_enabled = is_tray_mode_enabled();
            MINIMIZE_TO_TRAY.store(tray_enabled, Ordering::SeqCst);

            // WinZen starts hidden in the tray ONLY if launched with --minimized AND tray is enabled:
            if !(is_minimized_arg && tray_enabled) {
                show_window(app.handle());
            }

            use tauri::Manager;
            if let Some(w) = app.get_webview_window("main") {
                let eff = CURRENT_WINDOW_EFFECT.read().ok().and_then(|g| g.clone()).unwrap_or_else(|| "mica".into());
                let _ = apply_vibrancy_mode!(&w, eff.as_str());
            }

            // Best-effort: Shell_NotifyIcon (what TrayIconBuilder::build calls under the
            // hood) can genuinely fail if the shell isn't ready yet — autostart racing
            // Explorer's own startup, or right after clear_icon_cache has just killed and
            // is mid-restart of Explorer. None of this should crash .setup() and take the
            // whole app down via the `?`/`.unwrap()` this used to rely on — the main window
            // works fully on its own even without a tray icon.
            if let Some(icon) = app.default_window_icon().cloned() {
                let init_lang = get_active_lang();
                let show_i = MenuItem::with_id(app, "show", tr(&init_lang, "Показать WinZen", "Показати WinZen", "Show WinZen"), true, None::<&str>);
                let sep1 = PredefinedMenuItem::separator(app);
                let combo_i = MenuItem::with_id(app, "tray_combo", tr(&init_lang, "🚀 Комплексный сброс", "🚀 Комплексне скидання", "🚀 Emergency Unfreeze"), true, None::<&str>);
                let gpu_i = MenuItem::with_id(app, "tray_gpu", tr(&init_lang, "🎮 Сброс видеодрайвера (Win+Ctrl+Shift+B)", "🎮 Скидання відеодрайвера (Win+Ctrl+Shift+B)", "🎮 Reset GPU Driver (Win+Ctrl+Shift+B)"), true, None::<&str>);
                let ram_standby_i = MenuItem::with_id(app, "tray_ram_standby", tr(&init_lang, "⚡ Очистить кэш Standby (Игровой / 0 МБ)", "⚡ Очистити кеш Standby (Ігровий / 0 МБ)", "⚡ Purge Standby Cache (Gaming / 0 MB)"), true, None::<&str>);
                let ram_deep_i = MenuItem::with_id(app, "tray_ram_deep", tr(&init_lang, "🧹 Глубокая очистка RAM (Standby + Процессы)", "🧹 Глибоке очищення RAM (Standby + Процеси)", "🧹 Deep RAM Cleanup (Standby + Processes)"), true, None::<&str>);
                let explorer_i = MenuItem::with_id(app, "tray_explorer", tr(&init_lang, "🔄 Перезапустить Проводник", "🔄 Перезапустити Провідник", "🔄 Restart Explorer"), true, None::<&str>);
                let audio_i = MenuItem::with_id(app, "tray_audio", tr(&init_lang, "🔊 Перезапустить Звук", "🔊 Перезапустити Звук", "🔊 Restart Audio"), true, None::<&str>);
                let keys_i = MenuItem::with_id(app, "tray_keys", tr(&init_lang, "⌨️ Сброс «залипших» клавиш (SendInput)", "⌨️ Скидання «залиплих» клавіш (SendInput)", "⌨️ Unstick Modifier Keys (SendInput)"), true, None::<&str>);
                let hung_i = MenuItem::with_id(app, "tray_hung", tr(&init_lang, "🛑 Снять зависшие («Не отвечает»)", "🛑 Зняти завислі («Не відповідає»)", "🛑 Kill Hung Processes (Not Responding)"), true, None::<&str>);
                let sep2 = PredefinedMenuItem::separator(app);
                let quit_i = MenuItem::with_id(app, "quit", tr(&init_lang, "Выход", "Вихід", "Quit"), true, None::<&str>);

                if let (Ok(show_i), Ok(sep1), Ok(combo_i), Ok(gpu_i), Ok(ram_standby_i), Ok(ram_deep_i), Ok(explorer_i), Ok(audio_i), Ok(keys_i), Ok(hung_i), Ok(sep2), Ok(quit_i)) = (
                    show_i, sep1, combo_i, gpu_i, ram_standby_i, ram_deep_i, explorer_i, audio_i, keys_i, hung_i, sep2, quit_i,
                ) {
                    let _ = TRAY_MENU_HANDLES.set(TrayMenuHandles {
                        show: show_i.clone(),
                        combo: combo_i.clone(),
                        gpu: gpu_i.clone(),
                        ram_standby: ram_standby_i.clone(),
                        ram_deep: ram_deep_i.clone(),
                        explorer: explorer_i.clone(),
                        audio: audio_i.clone(),
                        keys: keys_i.clone(),
                        hung: hung_i.clone(),
                        quit: quit_i.clone(),
                    });
                    if let Ok(menu) = Menu::with_items(
                        app,
                        &[
                            &show_i,
                            &sep1,
                            &combo_i,
                            &gpu_i,
                            &ram_standby_i,
                            &ram_deep_i,
                            &explorer_i,
                            &audio_i,
                            &keys_i,
                            &hung_i,
                            &sep2,
                            &quit_i,
                        ],
                    ) {
                        let _ = TrayIconBuilder::new()
                            .tooltip("WinZen")
                            .icon(icon)
                            .menu(&menu)
                            .on_menu_event(|app, event| match event.id.as_ref() {
                                "quit" => {
                                    // Exiting mid-operation orphans the child (Rust doesn't
                                    // kill children on drop/exit, and there's no Job Object
                                    // here) — in silent mode that's a detached, invisible
                                    // cmd.exe+servicing-tool pair, CONSOLE_LOCK dies with
                                    // this process so an immediate relaunch could start a
                                    // SECOND conflicting operation against the same store,
                                    // and reflexively taskkilling it here first would hit
                                    // the exact same problem abort_active_task already has
                                    // for DISM/WinSxS (killing the client doesn't stop
                                    // TrustedInstaller/TiWorker's already-started work) —
                                    // so this refuses to exit at all while something is
                                    // active, rather than guessing at a "safe" kill.
                                    if is_system_operation_active() {
                                        show_window(app);
                                        let _ = app.emit("quit-blocked", ());
                                    } else {
                                        app.exit(0);
                                    }
                                }
                                "show" => { show_window(app); }
                                "tray_combo" => {
                                    let app_handle = app.clone();
                                    std::thread::spawn(move || {
                                        let lang = get_active_lang();
                                        let res = emergency_unfreeze_core(None, &lang);
                                        let msg = match res {
                                            Ok(extra) => {
                                                let info = if extra != "OK" { format!(" ({})", extra) } else { String::new() };
                                                format!("{}{}", tr(&lang, "Комплексный сброс выполнен", "Комплексне скидання виконано", "Emergency reset executed"), info)
                                            }
                                            Err(e) => format!("{}: {}", tr(&lang, "Ошибка сброса", "Помилка скидання", "Reset error"), e),
                                        };
                                        let _ = app_handle.emit("tray-action-toast", msg);
                                    });
                                }
                                "tray_gpu" => {
                                    let app_handle = app.clone();
                                    std::thread::spawn(move || {
                                        let lang = get_active_lang();
                                        reset_graphics_driver_core();
                                        let _ = app_handle.emit("tray-action-toast", tr(&lang, "Видеодрайвер перезапущен (Win+Ctrl+Shift+B)", "Відеодрайвер перезапущено (Win+Ctrl+Shift+B)", "Graphics driver reset (Win+Ctrl+Shift+B)"));
                                    });
                                }
                                "tray_ram_standby" => {
                                    let app_handle = app.clone();
                                    std::thread::spawn(move || {
                                        let lang = get_active_lang();
                                        let msg = match clean_ram_core(true, false) {
                                            Ok(freed) if freed > 0 => tr(
                                                &lang,
                                                &format!("Освобождено {} МБ (Кэш Standby и системы очищен в 0 МБ)", freed),
                                                &format!("Звільнено {} МБ (Кеш Standby та системи очищено в 0 МБ)", freed),
                                                &format!("Freed {} MB (Standby & System Cache purged to 0 MB)", freed),
                                            ),
                                            Ok(_) => tr(&lang, "Кэш Standby и системы успешно очищен в 0 МБ", "Кеш Standby та системи успішно очищено в 0 МБ", "Standby & System Cache purged to 0 MB"),
                                            Err(e) => format!("{}: {}", tr(&lang, "Ошибка очистки Standby", "Помилка очищення Standby", "Standby cleanup error"), e),
                                        };
                                        let _ = app_handle.emit("tray-action-toast", msg);
                                    });
                                }
                                "tray_ram_deep" | "tray_ram" => {
                                    let app_handle = app.clone();
                                    std::thread::spawn(move || {
                                        let lang = get_active_lang();
                                        let msg = match clean_ram_core(true, true) {
                                            Ok(freed) if freed > 0 => tr(
                                                &lang,
                                                &format!("Освобождено {} МБ RAM (Standby + Процессы)", freed),
                                                &format!("Звільнено {} МБ RAM (Standby + Процеси)", freed),
                                                &format!("Freed {} MB RAM (Standby + Processes)", freed),
                                            ),
                                            Ok(_) => tr(&lang, "Кэш Standby и рабочие наборы процессов успешно очищены", "Кеш Standby та робочі набори процесів успішно очищено", "Standby Cache & Process Working Sets cleaned"),
                                            Err(e) => format!("{}: {}", tr(&lang, "Ошибка очистки RAM", "Помилка очищення RAM", "RAM cleanup error"), e),
                                        };
                                        let _ = app_handle.emit("tray-action-toast", msg);
                                    });
                                }
                                "tray_explorer" => {
                                    let app_handle = app.clone();
                                    std::thread::spawn(move || {
                                        let lang = get_active_lang();
                                        let msg = match restart_explorer_core() {
                                            Ok(_) => tr(&lang, "Проводник перезапущен", "Провідник перезапущено", "Explorer restarted"),
                                            Err(e) => format!("{}: {}", tr(&lang, "Ошибка перезапуска Проводника", "Помилка перезапуску Провідника", "Explorer restart error"), e),
                                        };
                                        let _ = app_handle.emit("tray-action-toast", msg);
                                    });
                                }
                                "tray_audio" => {
                                    let app_handle = app.clone();
                                    std::thread::spawn(move || {
                                        let lang = get_active_lang();
                                        let msg = match restart_audio_subsystem_core() {
                                            Ok(_) => tr(&lang, "Аудиоподсистема перезапущена", "Аудіопідсистему перезапущено", "Audio subsystem restarted"),
                                            Err(e) => format!("{}: {}", tr(&lang, "Ошибка перезапуска звука", "Помилка перезапуску звуку", "Audio restart error"), e),
                                        };
                                        let _ = app_handle.emit("tray-action-toast", msg);
                                    });
                                }
                                "tray_keys" => {
                                    let app_handle = app.clone();
                                    std::thread::spawn(move || {
                                        let lang = get_active_lang();
                                        unstick_modifier_keys_core();
                                        let _ = app_handle.emit("tray-action-toast", tr(&lang, "Залипшие клавиши-модификаторы сброшены (SendInput)", "Залиплі клавіші-модифікатори скинуто (SendInput)", "Stuck modifier keys released (SendInput)"));
                                    });
                                }
                                "tray_hung" => {
                                    let app_handle = app.clone();
                                    std::thread::spawn(move || {
                                        let lang = get_active_lang();
                                        let msg = match kill_not_responding_processes_core() {
                                            Ok(true) => tr(&lang, "Зависшие процессы завершены", "Завислі процеси завершено", "Hung processes terminated"),
                                            Ok(false) => tr(&lang, "Зависших процессов не обнаружено", "Завислих процесів не виявлено", "No hung processes found"),
                                            Err(e) => format!("{}: {}", tr(&lang, "Ошибка завершения процессов", "Помилка завершення процесів", "Error terminating processes"), e),
                                        };
                                        let _ = app_handle.emit("tray-action-toast", msg);
                                    });
                                }
                                _ => {}
                            })
                            .on_tray_icon_event(move |tray, event| {
                                if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                                    show_window(tray.app_handle());
                                }
                            })
                            .build(app);
                    }
                }
            }

            #[cfg(target_os = "windows")]
            {
                let hotkey_handle = app.handle().clone();
                std::thread::spawn(move || {
                    start_hotkey_listener(hotkey_handle);
                });
                let watchdog_handle = app.handle().clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(2));
                    loop {
                        std::thread::sleep(std::time::Duration::from_millis(800));
                        if IS_RESTARTING_UI.load(std::sync::atomic::Ordering::SeqCst) {
                            continue;
                        }
                        if let Some(window) = watchdog_handle.get_webview_window("main") {
                            if !window_geom::is_hidden(&window)
                                && window.is_visible().unwrap_or(false)
                                && !has_live_webview_process()
                            {
                                std::thread::sleep(std::time::Duration::from_millis(250));
                                if IS_RESTARTING_UI.load(std::sync::atomic::Ordering::SeqCst) {
                                    continue;
                                }
                                if !has_live_webview_process() {
                                    restart_webview_window(&watchdog_handle);
                                }
                            }
                        }
                    }
                });
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_shutup10_database,
            toggle_shutup10_setting,
            apply_shutup10_batch,
            apply_shutup10_profile,
            set_minimize_to_tray,
            save_ui_zoom,
            get_ui_zoom,
            get_auto_restore_settings,
            set_auto_restore_settings,
            update_last_restore_point_time,
            get_system_language,
            set_app_language,
            check_admin,
            check_profile_mismatch,
            remove_appx_packages,
            get_installed_software,
            uninstall_software,
            clean_broken_shortcuts,
            set_fsutil,
            set_mmagent,
            set_prefetch,
            set_prelaunch,
            set_maintenance,
            set_tdr_delay,
            set_windows_search,
            set_time_sync,
            set_hibernation,
            run_sfc,
            run_dism_scan,
            run_dism_restore,
            run_chkdsk,
            run_dotnet_optimization,
            run_winsxs_cleanup,
            clear_temp,
            clear_gpu_cache,
            clear_gpu_installer_cache,
            clear_icon_cache,
            reset_stuck_update_reboot_flags,
            empty_recycle_bin,
            run_cleanmgr,
            run_trim_optimization,
            apply_additional_tweaks,
            run_network_test,
            reset_network,
            reset_firewall,
            flush_dns,
            get_power_schemes,
            set_active_power_scheme,
            import_power_scheme,
            export_power_scheme,
            add_winzen_power_scheme,
            add_winzen_alt_power_scheme,
            add_ultimate_power_scheme,
            delete_power_scheme,
            get_hybrid_power_config,
            apply_hybrid_power_config,
            apply_hybrid_power_preset,
            reset_hybrid_cpu_settings,
            hard_reset_power_config,
            create_limiter_power_scheme,
            check_bitlocker_status,
            get_bitlocker_protectors,
            add_bitlocker_recovery_password,
            copy_to_clipboard,
            decrypt_bitlocker,
            open_bitlocker_panel,
            pause_windows_updates,
            resume_windows_updates,
            reset_group_policy,
            open_gpedit,
            install_gpedit_home,
            restore_microsoft_store,
            open_microsoft_store,
            get_edition_components_status,
            check_fsutil_status,
            check_mmagent_status,
            get_defender_status,
            open_defender_uri,
            set_defender_state,
            remove_defender_win11,
            get_system_settings_status,
            get_privacy_settings_status,
            get_available_drives,
            close_app,
            minimize_app,
            start_dragging,
            toggle_maximize_app,
            is_app_maximized,
            create_restore_point,
            open_system_restore,
            open_system_protection,
            export_profile,
            import_profile,
            set_window_effect,
            write_log,
            abort_active_task,
            reset_graphics_driver,
            clean_ram,
            get_ram_info,
            restart_explorer,
            restart_audio_subsystem,
            kill_not_responding_processes,
            unstick_modifier_keys,
            emergency_unfreeze,
            get_combo_settings,
            set_combo_settings,
            set_hotkey_recording,
            apply_visual_effects_preset,
            get_visual_effects_status,
            open_performance_options,
            enable_autostart,
            disable_autostart,
            check_autostart,
            is_dev_mode,
            open_url,
            ai_get_config,
            ai_set_settings,
            ai_add_api_key,
            ai_remove_api_key,
            ai_clear_api_keys,
            ai_list_models,
            ai_probe_models,
            ai_list_chats,
            ai_create_chat,
            ai_load_chat,
            ai_delete_chat,
            ai_wipe_all_memory,
            ai_send_message,
            ai_execute_proposed_op
        ])
        .build(tauri::generate_context!());

    let app = match app {
        Ok(app) => app,
        Err(e) => {
            let active_lang = get_active_lang();
            let msg = match active_lang.as_str() {
                "ru" => format!(
                    "Для работы графического интерфейса WinZen необходим компонент Microsoft Edge WebView2 Runtime.\n\n\
                    Компонент не найден или повреждён в системе:\n{e}\n\n\
                    Открыть официальную страницу Microsoft для скачивания WebView2 прямо сейчас?"
                ),
                "uk" => format!(
                    "Для роботи графічного інтерфейсу WinZen потрібен компонент Microsoft Edge WebView2 Runtime.\n\n\
                    Компонент не знайдено або він пошкоджений у системі:\n{e}\n\n\
                    Відкрити офіційну сторінку Microsoft для завантаження WebView2 просто зараз?"
                ),
                _ => format!(
                    "WinZen requires Microsoft Edge WebView2 Runtime for its user interface.\n\n\
                    Component missing or corrupted:\n{e}\n\n\
                    Open the official Microsoft WebView2 download page now?"
                ),
            };
            let title: Vec<u16> = "WinZen".encode_utf16().chain(std::iter::once(0)).collect();
            let msg_w: Vec<u16> = msg.encode_utf16().chain(std::iter::once(0)).collect();

            let res = unsafe {
                windows::Win32::UI::WindowsAndMessaging::MessageBoxW(
                    None,
                    windows::core::PCWSTR::from_raw(msg_w.as_ptr()),
                    windows::core::PCWSTR::from_raw(title.as_ptr()),
                    windows::Win32::UI::WindowsAndMessaging::MB_YESNO | windows::Win32::UI::WindowsAndMessaging::MB_ICONERROR,
                )
            };

            if res == windows::Win32::UI::WindowsAndMessaging::IDYES {
                let op: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
                let url: Vec<u16> = "https://go.microsoft.com/fwlink/p/?LinkId=2124703"
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();

                unsafe {
                    windows::Win32::UI::Shell::ShellExecuteW(
                        None,
                        windows::core::PCWSTR::from_raw(op.as_ptr()),
                        windows::core::PCWSTR::from_raw(url.as_ptr()),
                        None,
                        None,
                        windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
                    );
                }
            }
            panic!("error while running tauri application: {e}");
        }
    };

    app.run(|app_handle, event| match event {
        // CRITICAL: When the window is destroyed during UI restart (restart_webview_window),
        // all windows are temporarily gone (windows.is_empty() == true).
        // Tauri emits RunEvent::ExitRequested with code: None.
        // If api.prevent_exit() is NOT called, Tao sets ControlFlow::Exit and
        // immediately kills the entire process!
        tauri::RunEvent::ExitRequested { code, api, .. } => {
            if code.is_none() {
                let is_restarting = IS_RESTARTING_UI.load(Ordering::SeqCst);
                let minimize = MINIMIZE_TO_TRAY.load(Ordering::SeqCst);
                if is_restarting || minimize {
                    api.prevent_exit();
                }
            }
        }
        tauri::RunEvent::Exit => {
            use tauri::Manager;
            if let Some(window) = app_handle.get_webview_window("main") {
                window_geom::save_current(&window);
            }
        }
        _ => {}
    });
}

/// Checks whether the app has at least one active child process running msedgewebview2.exe.
/// If AnVir Task Manager or user forcefully killed msedgewebview2.exe, this returns false.
fn has_live_webview_process() -> bool {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    static APP_START: OnceLock<std::time::Instant> = OnceLock::new();
    if APP_START.get_or_init(std::time::Instant::now).elapsed() < std::time::Duration::from_secs(5) {
        return true;
    }

    static LAST_CHECK_MS: AtomicU64 = AtomicU64::new(0);
    static LAST_RESULT: AtomicBool = AtomicBool::new(true);

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let last = LAST_CHECK_MS.load(Ordering::Relaxed);

    // Throttle checks to at most once every 1000ms: prevents taking full OS process snapshots
    // dozens of times per second during window resize/move events.
    if now_ms.saturating_sub(last) < 1000 {
        return LAST_RESULT.load(Ordering::Relaxed);
    }

    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::GetCurrentProcessId;

    let current_pid = unsafe { GetCurrentProcessId() };
    let snapshot = match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) } {
        Ok(s) => s,
        Err(_) => return true, // Fail open if snapshot can't be created
    };

    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };

    let mut found = false;
    if unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok() {
        loop {
            if entry.th32ParentProcessID == current_pid {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if name.to_lowercase().contains("msedgewebview2.exe") {
                    found = true;
                    break;
                }
            }
            if unsafe { Process32NextW(snapshot, &mut entry) }.is_err() {
                break;
            }
        }
    }
    let _ = unsafe { windows::Win32::Foundation::CloseHandle(snapshot) };

    LAST_CHECK_MS.store(now_ms, Ordering::Relaxed);
    LAST_RESULT.store(found, Ordering::Relaxed);
    found
}

static IS_RESTARTING_UI: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Fully destroys any dead/zombie window and spins up a brand new WebviewWindow
/// with a fresh WebView2 engine, restoring saved geometry.
fn restart_webview_window(app_handle: &tauri::AppHandle) {
    use tauri::Manager;

    if IS_RESTARTING_UI.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        return; // Guard against duplicate concurrent restart triggers
    }

    // 1. Remember the current active URL from the old window (if still alive)
    let remembered_url = app_handle
        .get_webview_window("main")
        .and_then(|w| w.url().ok())
        .map(tauri::WebviewUrl::External);

    // 2. Destroy the old window (saving current geometry first so an open window is restored at the exact same position)
    if let Some(old_win) = app_handle.get_webview_window("main") {
        window_geom::save_current(&old_win);
        let _ = old_win.destroy();
    }

    let app = app_handle.clone();
    std::thread::spawn(move || {
        struct ResetGuard;
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                IS_RESTARTING_UI.store(false, Ordering::SeqCst);
            }
        }
        let _guard = ResetGuard;

        // 3. Wait for the event loop to process WindowEvent::Destroyed and clean
        // up the "main" label from Tauri's internal window/webview registry.
        let wait_start = std::time::Instant::now();
        while app.get_webview_window("main").is_some() && wait_start.elapsed() < std::time::Duration::from_secs(2) {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }

        // Brief settling delay so WebView2/COM finishes releasing OS handles
        std::thread::sleep(std::time::Duration::from_millis(50));

        let geometry = window_geom::load().unwrap_or_else(window_geom::default_geometry);

        // 4. Resolve URL: preserve active route -> devUrl in dev/debug -> WebviewUrl::default()
        let target_url = remembered_url.unwrap_or_else(|| {
            #[cfg(any(dev, debug_assertions))]
            if let Some(ref dev_url) = app.config().build.dev_url {
                return tauri::WebviewUrl::External(dev_url.clone());
            }
            tauri::WebviewUrl::default()
        });

        let builder = tauri::WebviewWindowBuilder::new(
            &app,
            "main",
            target_url,
        )
        .title("WinZen")
        .inner_size(geometry.width as f64, geometry.height as f64)
        .min_inner_size(960.0, 600.0)
        .resizable(true)
        .fullscreen(false)
        .decorations(false)
        .transparent(true)
        .visible(false);

        match builder.build() {
            Ok(new_win) => {
                window_geom::apply_and_show(&new_win, geometry);
                let _ = new_win.show();
                let eff = CURRENT_WINDOW_EFFECT.read().ok().and_then(|g| g.clone()).unwrap_or_else(|| "mica".into());
                let _ = apply_vibrancy_mode!(&new_win, eff.as_str());
                let _ = new_win.set_focus();
            }
            Err(e) => {
                eprintln!("Failed to recreate WebviewWindow: {}", e);
                let active_lang = get_active_lang();
                let msg = match active_lang.as_str() {
                    "ru" => format!(
                        "Ошибка восстановления окна интерфейса WinZen (WebView2):\n{e}\n\n\
                        Возможно, компонент WebView2 был повреждён или удалён во время работы программы."
                    ),
                    "uk" => format!(
                        "Помилка відновлення вікна інтерфейсу WinZen (WebView2):\n{e}\n\n\
                        Можливо, компонент WebView2 було пошкоджено або видалено під час роботи програми."
                    ),
                    _ => format!(
                        "Failed to restore WinZen UI window (WebView2):\n{e}\n\n\
                        The WebView2 runtime may have been corrupted or uninstalled while running."
                    ),
                };
                let title: Vec<u16> = "WinZen Error".encode_utf16().chain(std::iter::once(0)).collect();
                let msg_w: Vec<u16> = msg.encode_utf16().chain(std::iter::once(0)).collect();
                unsafe {
                    windows::Win32::UI::WindowsAndMessaging::MessageBoxW(
                        None,
                        windows::core::PCWSTR::from_raw(msg_w.as_ptr()),
                        windows::core::PCWSTR::from_raw(title.as_ptr()),
                        windows::Win32::UI::WindowsAndMessaging::MB_OK | windows::Win32::UI::WindowsAndMessaging::MB_ICONERROR,
                    );
                }
            }
        }
    });
}

static TRAY_TRIM_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn cancel_scheduled_trim() {
    TRAY_TRIM_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

fn schedule_debounced_trim(app: &tauri::AppHandle) {
    let gen = TRAY_TRIM_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let app_handle = app.clone();

    std::thread::spawn(move || {
        // Debounce 400ms to ignore rapid minimize / unminimize clicks
        std::thread::sleep(std::time::Duration::from_millis(400));

        // Abort if another event bumped the generation (e.g. window restored/focused)
        if TRAY_TRIM_GENERATION.load(std::sync::atomic::Ordering::SeqCst) != gen {
            return;
        }

        // Abort if window is already visible or being restored
        if let Some(window) = app_handle.get_webview_window("main") {
            if let Ok(visible) = window.is_visible() {
                if visible {
                    return;
                }
            }
        }

        trim_all_tray_memory();
    });
}

/// Trims Working Set physical memory for all WebView2 child processes (msedgewebview2.exe
/// renderer, GPU, utility, v8) and the host WinZen process when minimized to tray.
/// Reclaims ~100-150 MB of physical RAM down to ~5-12 MB without destroying the window.
fn trim_all_tray_memory() {
    use std::collections::HashSet;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, OpenProcess, SetProcessWorkingSetSize,
        PROCESS_QUERY_INFORMATION, PROCESS_SET_QUOTA,
    };

    unsafe {
        let current_pid = GetCurrentProcessId();
        let snapshot = match CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
            Ok(s) => s,
            Err(_) => return,
        };

        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };

        let mut all_procs: Vec<(u32, u32, String)> = Vec::new();
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                let pid = entry.th32ProcessID;
                let ppid = entry.th32ParentProcessID;
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase();
                all_procs.push((pid, ppid, name));
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);

        // Recursively collect all descendant PIDs of any depth
        let mut descendants: HashSet<u32> = HashSet::new();
        let mut current_level = vec![current_pid];
        while !current_level.is_empty() {
            let mut next_level = Vec::new();
            for (pid, ppid, _) in &all_procs {
                if current_level.contains(ppid) && !descendants.contains(pid) {
                    descendants.insert(*pid);
                    next_level.push(*pid);
                }
            }
            current_level = next_level;
        }

        // 1. Trim all descendant processes (msedgewebview2.exe)
        for (pid, _, name) in &all_procs {
            if descendants.contains(pid) && (name.contains("msedgewebview2") || name.contains("webview")) {
                if let Ok(h_proc) = OpenProcess(PROCESS_SET_QUOTA | PROCESS_QUERY_INFORMATION, false, *pid) {
                    let _ = SetProcessWorkingSetSize(h_proc, usize::MAX, usize::MAX);
                    let _ = CloseHandle(h_proc);
                }
            }
        }

        // 2. Safely trim host process working set
        let cur_handle = GetCurrentProcess();
        let _ = SetProcessWorkingSetSize(cur_handle, usize::MAX, usize::MAX);
    }
}

/// Shows the window. Used for: initial launch, tray icon click, "Show" menu
/// item, single-instance second launch — one function, one code path.
///
/// Only reapplies the last SAVED geometry when the window is actually
/// `SW_HIDE` (`window_geom::is_hidden`) — the ONE state `save_current` is
/// ever called right before (CloseRequested's minimize-to-tray handler,
/// immediately before `window.hide()`).
fn show_window(app_handle: &tauri::AppHandle) {
    cancel_scheduled_trim();
    use tauri::Manager;
    let Some(window) = app_handle.get_webview_window("main") else {
        restart_webview_window(app_handle);
        return;
    };

    // 1. If window doesn't exist or its underlying WebView2 process was killed:
    if !has_live_webview_process() {
        restart_webview_window(app_handle);
        return;
    }

    if window_geom::is_hidden(&window) {
        let geometry = window_geom::load().unwrap_or_else(window_geom::default_geometry);
        window_geom::apply_and_show(&window, geometry);
    } else {
        // Already visible, or merely OS-minimized via the taskbar — its own
        // current placement (e.g. maximized) is authoritative and must not
        // be clobbered by a possibly-stale saved geometry.
        let _ = window.unminimize();
    }
    // Covers a monitor disconnect/arrangement change that happened while the window sat
    // hidden in the tray or merely minimized:
    if window_geom::ensure_on_screen(&window) {
        let _ = window.show();
    }
    let _ = window.show();
    let eff = CURRENT_WINDOW_EFFECT.read().ok().and_then(|g| g.clone()).unwrap_or_else(|| "mica".into());
    let _ = apply_vibrancy_mode!(&window, eff.as_str());
    let _ = window.set_focus();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_drive() {
        assert_eq!(normalize_drive("C:"), Some("C:".into()));
        assert_eq!(normalize_drive("c:"), Some("C:".into()));
        assert_eq!(normalize_drive("C"), Some("C:".into()));
        assert_eq!(normalize_drive("c"), Some("C:".into()));
        assert_eq!(normalize_drive("C:\\"), Some("C:".into()));
        assert_eq!(normalize_drive("c:/"), Some("C:".into()));
        assert_eq!(normalize_drive("  d:\\  "), Some("D:".into()));
        assert_eq!(normalize_drive(""), None);
        assert_eq!(normalize_drive("1:"), None);
        assert_eq!(normalize_drive("CD:"), None);
        assert_eq!(normalize_drive("C:\\Windows"), None);
        assert_eq!(normalize_drive("../"), None);
    }

    #[test]
    fn test_regex_patterns() {
        assert!(package_name_re().is_match("Microsoft.WindowsCalculator_8wekyb3d8bbwe"));
        assert!(!package_name_re().is_match("Invalid package; rm -rf"));

        let sample_guid = "381b4222-f694-41f0-9685-ff5bb260df2e";
        assert!(guid_exact_re().is_match(sample_guid));
        assert!(guid_exact_re().is_match("E4C1C6A2-4B3E-4F2D-9A6B-3D8F1C2E5A7B"));
        assert!(!guid_exact_re().is_match("not-a-guid"));
        assert!(!guid_exact_re().is_match("381b4222-f694-41f0-9685-ff5bb260df2e-extra"));

        let line = "Power Scheme GUID: 381b4222-f694-41f0-9685-ff5bb260df2e  (Balanced) *";
        let caps = power_scheme_list_re().captures(line).unwrap();
        assert_eq!(&caps[1], "381b4222-f694-41f0-9685-ff5bb260df2e");
        assert_eq!(caps.get(2).unwrap().as_str(), "Balanced");

        let extracted = guid_extract_re().captures("Active GUID: 381b4222-f694-41f0-9685-ff5bb260df2e").unwrap();
        assert_eq!(&extracted[1], "381b4222-f694-41f0-9685-ff5bb260df2e");
    }

    #[test]
    fn test_anti_lag_struct_sizes() {
        assert_eq!(std::mem::size_of::<anti_lag_ffi::MEMORYSTATUSEX>(), 64);
        assert_eq!(std::mem::size_of::<anti_lag_ffi::LUID>(), 8);
        #[cfg(target_arch = "x86_64")]
        assert_eq!(std::mem::size_of::<anti_lag_ffi::INPUT>(), 40);
        #[cfg(target_arch = "x86_64")]
        assert_eq!(std::mem::size_of::<anti_lag_ffi::MSG>(), 48);
        #[cfg(target_arch = "x86_64")]
        assert_eq!(std::mem::size_of::<anti_lag_ffi::SYSTEM_MEMORY_LIST_INFORMATION>(), 176);
    }

    #[test]
    fn test_parse_bitlocker_protectors() {
        let sample_ru = "Том C: [Windows]\nВсе предохранители ключей\n    Числовой пароль:\n      Идентификатор: {5B94AC07-A595-46D9-8E2E-2A0D8D70B9F7}\n      Пароль:\n        123456-789012-345678-901234-567890-123456-789012-345678\n    TPM:\n      Идентификатор: {89750D9E-C0BD-42E1-BAFF-3E9EEACAC9C7}";
        let (keys_ru, ids_ru) = parse_bitlocker_protectors(sample_ru);
        assert_eq!(keys_ru, vec!["123456-789012-345678-901234-567890-123456-789012-345678"]);
        assert_eq!(ids_ru.len(), 2);
        assert_eq!(ids_ru[0], "{5B94AC07-A595-46D9-8E2E-2A0D8D70B9F7}");

        let sample_en = "Volume C: [Windows]\nAll Key Protectors\n    Numerical Password:\n      ID: {11111111-2222-3333-4444-555555555555}\n      Password:\n        654321-210987-876543-432109-098765-654321-210987-876543";
        let (keys_en, ids_en) = parse_bitlocker_protectors(sample_en);
        assert_eq!(keys_en, vec!["654321-210987-876543-432109-098765-654321-210987-876543"]);
        assert_eq!(ids_en, vec!["{11111111-2222-3333-4444-555555555555}"]);

        let sample_none = "ОШИБКА: Предохранители ключа не найдены.";
        let (keys_none, ids_none) = parse_bitlocker_protectors(sample_none);
        assert!(keys_none.is_empty());
        assert!(ids_none.is_empty());
    }

    #[cfg(target_arch = "x86_64")]
    const _: () = {
        assert!(std::mem::size_of::<anti_lag_ffi::MEMORYSTATUSEX>() == 64);
        assert!(std::mem::size_of::<anti_lag_ffi::LUID>() == 8);
        assert!(std::mem::size_of::<anti_lag_ffi::INPUT>() == 40);
        assert!(std::mem::size_of::<anti_lag_ffi::MSG>() == 48);
        assert!(std::mem::size_of::<anti_lag_ffi::SYSTEM_MEMORY_LIST_INFORMATION>() == 176);
    };

    #[test]
    fn test_hotkey_validation() {
        let invalid_r = HotkeyConfig {
            enabled: true,
            ctrl: false,
            alt: false,
            shift: false,
            win: false,
            vk_code: 0x52, // 'R'
            display: "R".into(),
        };
        assert!(!is_valid_key_binding(&invalid_r));

        let valid_ctrl_r = HotkeyConfig {
            enabled: true,
            ctrl: true,
            alt: false,
            shift: false,
            win: false,
            vk_code: 0x52,
            display: "Ctrl + R".into(),
        };
        assert!(is_valid_key_binding(&valid_ctrl_r));

        assert!(is_valid_key_binding(&HotkeyConfig::default()));

        let f12_alone = HotkeyConfig {
            enabled: true,
            ctrl: false,
            alt: false,
            shift: false,
            win: false,
            vk_code: 0x7B, // VK_F12
            display: "F12".into(),
        };
        assert!(is_valid_key_binding(&f12_alone));

        // Snipping tool Win + Shift + S must NEVER be allowed
        let reserved_snipping = HotkeyConfig {
            enabled: true,
            ctrl: false,
            alt: false,
            shift: true,
            win: true,
            vk_code: 0x53, // 'S'
            display: "Win + Shift + S".into(),
        };
        assert!(!is_valid_key_binding(&reserved_snipping));

        // Lock screen Win + L must NEVER be allowed
        let reserved_win_l = HotkeyConfig {
            enabled: true,
            ctrl: false,
            alt: false,
            shift: false,
            win: true,
            vk_code: 0x4C, // 'L'
            display: "Win + L".into(),
        };
        assert!(!is_valid_key_binding(&reserved_win_l));

        // Task Manager Ctrl + Shift + Esc must NEVER be allowed
        let reserved_taskmgr = HotkeyConfig {
            enabled: true,
            ctrl: true,
            alt: false,
            shift: true,
            win: false,
            vk_code: 0x1B, // Esc
            display: "Ctrl + Shift + Esc".into(),
        };
        assert!(!is_valid_key_binding(&reserved_taskmgr));

        // Disabled config with valid binding is a valid key binding!
        let disabled_valid = HotkeyConfig {
            enabled: false,
            ctrl: true,
            alt: false,
            shift: true,
            win: false,
            vk_code: 0x7B,
            display: "Ctrl + Shift + F12".into(),
        };
        assert!(is_valid_key_binding(&disabled_valid));
    }

    #[test]
    fn test_working_set_trim() {
        use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};

        // 1. Allocate and dirty heap memory
        let mut test_buf: Vec<u8> = vec![0u8; 8 * 1024 * 1024];
        for (i, b) in test_buf.iter_mut().enumerate() {
            *b = (i % 255) as u8;
        }

        // 2. Execute working set trim via the app's trim_all_tray_memory
        trim_all_tray_memory();

        // 3. Directly verify that SetProcessWorkingSetSize succeeds on current process
        unsafe {
            let cur = GetCurrentProcess();
            let res = SetProcessWorkingSetSize(cur, usize::MAX, usize::MAX);
            assert!(res.is_ok(), "SetProcessWorkingSetSize must succeed on host process");
        }

        std::hint::black_box(test_buf[0]);
    }

    #[test]
    fn test_animationinfo_struct_size() {
        assert_eq!(std::mem::size_of::<ANIMATIONINFO>(), 8);
    }

    #[test]
    fn test_visual_effects_status() {
        tauri::async_runtime::block_on(async {
            let status = get_visual_effects_status().await;
            assert!(status.is_ok());
            let val = status.unwrap();
            assert!(val == "optimized" || val == "default");
        });
    }

    #[test]
    fn test_apply_and_revert_visual_effects() {
        tauri::async_runtime::block_on(async {
            let res = apply_visual_effects_preset("optimized".to_string(), "ru".to_string()).await;
            assert!(res.is_ok());
            let status = get_visual_effects_status().await.unwrap();
            assert_eq!(status, "optimized");

            let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
            let metrics = hkcu.open_subkey(r"Control Panel\Desktop\WindowMetrics").unwrap();
            let min_anim: String = metrics.get_value("MinAnimate").unwrap();
            assert_eq!(min_anim, "0");

            let adv = hkcu.open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced").unwrap();
            let taskbar_anim: u32 = adv.get_value("TaskbarAnimations").unwrap();
            assert_eq!(taskbar_anim, 0);
        });
    }

    #[test]
    fn test_shutup10_database_integrity() {
        let db = load_shutup10_db();
        assert_eq!(db.len(), 113, "Database must contain exactly 113 unique working privacy settings");

        let mut seen = std::collections::HashSet::new();
        for s in db {
            assert!(seen.insert(s.code.as_str()), "Duplicate setting code: {}", s.code);
            assert!(!s.category_ru.is_empty() && !s.category_uk.is_empty() && !s.category_en.is_empty(), "Empty category for {}", s.code);
            assert!(!s.title_ru.is_empty() && !s.title_uk.is_empty() && !s.title_en.is_empty(), "Empty title for {}", s.code);
            assert!(!s.desc_ru.is_empty() && !s.desc_uk.is_empty() && !s.desc_en.is_empty(), "Empty desc for {}", s.code);
            assert!(!s.title_ru.contains("#COPILOT#") && !s.desc_ru.contains("#COPILOT#"), "Unreplaced #COPILOT# in {}", s.code);
            assert!(!s.desc_ru.contains("<sb>") && !s.desc_ru.contains("<u>"), "Unstripped XAML tag in {}", s.code);
            for rk in &s.reg_keys {
                assert!(!rk.key.starts_with("$\""), "Broken C# interpolated string prefix in {}: {}", s.code, rk.key);
            }
        }

        assert_eq!(LITE_CODES.len(), 86);
        for &code in LITE_CODES {
            assert!(seen.contains(code), "Profile code {} missing from database", code);
        }

        let s003 = db.iter().find(|s| s.code == "S003").unwrap();
        assert_eq!(s003.reg_keys.len(), 3);
        assert_eq!(s003.reg_keys[0].enable_val, "4");
        assert_eq!(s003.reg_keys[0].disable_val, "2");
        assert!(!s003.reg_keys[0].ignore_status);
        assert_eq!(s003.reg_keys[1].enable_val, "4");
        assert_eq!(s003.reg_keys[1].disable_val, "3");
        assert!(s003.reg_keys[1].ignore_status);
        assert_eq!(s003.reg_keys[2].enable_val, "0");
        assert_eq!(s003.reg_keys[2].disable_val, "1");
        assert!(s003.reg_keys[2].ignore_status);

        let p001 = db.iter().find(|s| s.code == "P001").unwrap();
        assert_eq!(p001.recommendation, "Recommended");
    }

    #[test]
    fn test_defender_status_serialization() {
        let status = DefenderStatus {
            status: "removed".to_string(),
            is_win11: true,
            tamper_protection: false,
            memory_integrity: false,
            windefend_start: None,
        };
        let json = serde_json::to_string(&status).expect("Failed to serialize DefenderStatus");
        assert!(json.contains("\"status\":\"removed\""));
        assert!(json.contains("\"is_win11\":true"));
        assert!(json.contains("\"tamper_protection\":false"));
        assert!(json.contains("\"memory_integrity\":false"));
        assert!(json.contains("\"windefend_start\":null"));
    }

    #[test]
    fn test_installed_software_icon_extraction() {
        tauri::async_runtime::block_on(async {
            let res = get_installed_software("win32".to_string(), "ru".to_string()).await;
            assert!(res.is_ok(), "Win32 scan failed");
            let items = res.unwrap();
            assert!(!items.is_empty(), "Should find installed Win32 software");
            let with_icons = items.iter().filter(|i| i.icon.is_some()).count();
            assert!(with_icons > 0, "At least some Win32 apps must have extracted icons");

            let sample = items.iter().find(|i| i.icon.is_some()).unwrap();
            let icon_str = sample.icon.as_ref().unwrap();
            assert!(
                icon_str.starts_with("data:image/bmp;base64,") ||
                icon_str.starts_with("data:image/png;base64,") ||
                icon_str.starts_with("data:image/x-icon;base64,"),
                "Invalid icon data URL: {}",
                &icon_str[..30.min(icon_str.len())]
            );
        });
    }

    #[test]
    fn test_extract_target_from_lnk_bytes() {
        let dummy_lnk = b"\x00\x00\x00\x00C:\\Program Files\\TestApp\\test.exe\x00\x00extra";
        let target = extract_target_from_lnk_bytes(dummy_lnk);
        assert_eq!(target, Some(r"C:\Program Files\TestApp\test.exe".to_string()));

        let dummy_invalid = b"just some text without drive path";
        assert_eq!(extract_target_from_lnk_bytes(dummy_invalid), None);
    }

    #[test]
    fn test_auto_restore_settings_serde_and_logic() {
        let settings = AutoRestoreSettings {
            interval: -1,
            last_point_time: 1789396668282,
            first_run_done: true,
        };
        let json = serde_json::to_string(&settings).expect("serialize");
        assert!(json.contains(r#""interval":-1"#));
        assert!(json.contains(r#""lastPointTime":1789396668282"#));
        assert!(json.contains(r#""firstRunDone":true"#));

        let de: AutoRestoreSettings = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(de.interval, -1);
        assert_eq!(de.last_point_time, 1789396668282);
        assert!(de.first_run_done);
    }

    #[test]
    fn test_live_toggle_shutup10_and_rollback() {
        if !check_admin() {
            println!("\n[SKIP] test_live_toggle_shutup10_and_rollback: requires Administrator privileges (non-elevated process).");
            return;
        }
        tauri::async_runtime::block_on(async {
            let code = "A001".to_string(); // Disable recordings of user activity
            let reg_path = r"HKLM\SOFTWARE\Policies\Microsoft\Windows\System";
            let val_name = "EnableActivityFeed";

            println!("\n=======================================================");
            println!("  LIVE SHUTUP10 TWEAK WRITE & ROLLBACK VERIFICATION");
            println!("=======================================================");

            // 1. Snapshot original state before tweak
            let orig_val = reg_get_dword(reg_path, val_name);
            println!("[STEP 1: BEFORE] Registry {reg_path}\\{val_name} = {:?}", orig_val);

            // 2. Apply tweak through WinZen IPC handler
            let res_apply = toggle_shutup10_setting(code.clone(), true, Some("en".to_string())).await;
            assert!(res_apply.is_ok(), "Failed to apply A001 tweak: {:?}", res_apply);
            println!("[STEP 2: APPLY] WinZen toggle_shutup10_setting({code}, true) -> {:?}", res_apply.unwrap());

            // 3. Empirically verify live Windows registry state
            let live_applied = reg_get_dword(reg_path, val_name);
            println!("[STEP 3: LIVE REGISTRY] Actual value in Windows = {:?}", live_applied);
            assert_eq!(live_applied, Some(0), "Registry value must be 0 after applying A001");

            // 4. Rollback tweak through WinZen IPC handler
            let res_rollback = toggle_shutup10_setting(code.clone(), false, Some("en".to_string())).await;
            assert!(res_rollback.is_ok(), "Failed to rollback A001 tweak: {:?}", res_rollback);
            println!("[STEP 4: ROLLBACK] WinZen toggle_shutup10_setting({code}, false) -> {:?}", res_rollback.unwrap());

            // 5. Empirically verify that live Windows registry value was deleted / reverted
            let live_reverted = reg_get_dword(reg_path, val_name);
            println!("[STEP 5: VERIFY ROLLBACK] Value after rollback = {:?}", live_reverted);
            assert_eq!(live_reverted, orig_val, "Registry state after rollback must match original state");
            println!("[RESULT: SUCCESS] Tweak was written to live Windows registry and cleanly restored!");
            println!("=======================================================\n");
        });
    }
    #[test]
    fn test_tr_and_system_language_mapping() {
        assert_eq!(lang_from_lang_id(0x0422), "uk"); // uk-UA
        assert_eq!(lang_from_lang_id(0x0419), "ru"); // ru-RU
        assert_eq!(lang_from_lang_id(0x0409), "en"); // en-US
        assert_eq!(lang_from_lang_id(0x0407), "en"); // de-DE fallback -> en

        assert_eq!(tr("ru", "РУ", "УК", "EN"), "РУ");
        assert_eq!(tr("uk", "РУ", "УК", "EN"), "УК");
        assert_eq!(tr("en", "РУ", "УК", "EN"), "EN");
        assert_eq!(tr("fr", "РУ", "УК", "EN"), "EN");
    }

    #[test]
    fn test_windows_product_version_and_lite_safety() {
        assert_eq!(windows_product_version_for_build(19045), "Windows 10");
        assert_eq!(windows_product_version_for_build(22000), "Windows 11");
        assert_eq!(windows_product_version_for_build(26300), "Windows 11");

        // M027 (Disable RDP) must never live in LITE_CODES (risk of remote lockout),
        // while still existing in the database for explicit / HARD opt-in.
        assert!(!LITE_CODES.contains(&"M027"));
        let db = load_shutup10_db();
        assert!(db.iter().any(|s| s.code == "M027"));

        let hp = hiberfil_path();
        assert!(hp.to_string_lossy().ends_with(r":\hiberfil.sys"));
    }

    #[test]
    fn test_live_additional_tweaks_preserves_shutup10_c008() {
        if !check_admin() {
            println!("[SKIP] test_live_additional_tweaks_preserves_shutup10_c008: requires Administrator");
            return;
        }
        tauri::async_runtime::block_on(async {
            let search_pol = r"HKLM\SOFTWARE\Policies\Microsoft\Windows\Windows Search";
            let dc_pol = r"HKLM\SOFTWARE\Policies\Microsoft\Windows\DataCollection";
            let orig_c008 = reg_get_dword(search_pol, "DisableWebSearch");
            let orig_tel = reg_get_dword(dc_pol, "AllowTelemetry");

            let _ = toggle_shutup10_setting("C008".to_string(), true, Some("en".to_string())).await.unwrap();
            assert_eq!(reg_get_dword(search_pol, "DisableWebSearch"), Some(1));

            let tweaks = serde_json::json!({ "telemetry": true });
            let _ = apply_additional_tweaks(tweaks, "en".to_string()).await.unwrap();
            assert_eq!(
                reg_get_dword(search_pol, "DisableWebSearch"),
                Some(1),
                "apply_additional_tweaks must never clobber ShutUp10 C008"
            );

            // Restore baseline cleanly
            if let Some(v) = orig_c008 {
                let _ = reg_set_value(search_pol, "DisableWebSearch", "REG_DWORD", &v.to_string());
            } else {
                let _ = toggle_shutup10_setting("C008".to_string(), false, Some("en".to_string())).await;
            }
            if let Some(v) = orig_tel {
                let _ = reg_set_value(dc_pol, "AllowTelemetry", "REG_DWORD", &v.to_string());
            } else {
                let _ = reg_delete_value_lenient(dc_pol, "AllowTelemetry");
            }
        });
    }

    #[test]
    fn test_live_pause_and_resume_windows_updates() {
        if !check_admin() {
            println!("[SKIP] test_live_pause_and_resume_windows_updates: requires Administrator");
            return;
        }
        tauri::async_runtime::block_on(async {
            let wu_pol = r"HKLM\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate";
            let au_pol = r"HKLM\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU";
            let orig_trv = reg_get_dword(wu_pol, "TargetReleaseVersion");
            let orig_pv = reg_get_sz(wu_pol, "ProductVersion");
            let orig_nau = reg_get_dword(au_pol, "NoAutoUpdate");

            let _ = pause_windows_updates("en".to_string()).await.unwrap();
            assert_eq!(reg_get_dword(wu_pol, "TargetReleaseVersion"), Some(1));
            assert_eq!(reg_get_dword(au_pol, "NoAutoUpdate"), Some(1));

            let build_num = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
                .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
                .ok()
                .and_then(|k| k.get_value::<String, _>("CurrentBuild").ok())
                .and_then(|b| b.parse::<u32>().ok())
                .unwrap_or(19045);
            assert_eq!(
                reg_get_sz(wu_pol, "ProductVersion").as_deref(),
                Some(windows_product_version_for_build(build_num))
            );

            let _ = resume_windows_updates("en".to_string()).await.unwrap();
            assert_eq!(reg_get_dword(wu_pol, "TargetReleaseVersion"), orig_trv);
            assert_eq!(reg_get_sz(wu_pol, "ProductVersion"), orig_pv);
            assert_eq!(reg_get_dword(au_pol, "NoAutoUpdate"), orig_nau);
        });
    }

    #[test]
    fn test_live_additional_tweaks_all_8_symmetry() {
        if !check_admin() {
            println!("[SKIP] test_live_additional_tweaks_all_8_symmetry: requires Administrator");
            return;
        }
        tauri::async_runtime::block_on(async {
            let before = get_privacy_settings_status().await.unwrap();
            let all_on = serde_json::json!({
                "copilot": true, "cortana": true, "sync": true, "diag": true,
                "telemetry": true, "advertising": true, "keylogger": true, "suggestions": true
            });
            let _ = apply_additional_tweaks(all_on, "en".to_string()).await.unwrap();
            let active = get_privacy_settings_status().await.unwrap();
            for k in ["copilot", "cortana", "sync", "diag", "telemetry", "advertising", "keylogger", "suggestions"] {
                assert_eq!(active[k], serde_json::json!(true), "Quick privacy key {} failed to apply", k);
            }

            // Restore exact original boolean state for each of the 8 toggles
            let restore = serde_json::json!({
                "copilot": before["copilot"].as_bool().unwrap_or(false),
                "cortana": before["cortana"].as_bool().unwrap_or(false),
                "sync": before["sync"].as_bool().unwrap_or(false),
                "diag": before["diag"].as_bool().unwrap_or(false),
                "telemetry": before["telemetry"].as_bool().unwrap_or(false),
                "advertising": before["advertising"].as_bool().unwrap_or(false),
                "keylogger": before["keylogger"].as_bool().unwrap_or(false),
                "suggestions": before["suggestions"].as_bool().unwrap_or(false),
            });
            let _ = apply_additional_tweaks(restore, "en".to_string()).await.unwrap();
            let restored = get_privacy_settings_status().await.unwrap();
            for k in ["copilot", "cortana", "sync", "diag", "telemetry", "advertising", "keylogger", "suggestions"] {
                assert_eq!(restored[k], before[k], "Quick privacy key {} failed to restore", k);
            }
        });
    }

    #[test]
    fn test_live_core_system_tweaks_symmetry() {
        if !check_admin() {
            println!("[SKIP] test_live_core_system_tweaks_symmetry: requires Administrator");
            return;
        }
        tauri::async_runtime::block_on(async {
            let before = get_system_settings_status().await.unwrap();
            let orig_tdr = before["tdr"].as_str().unwrap_or("remove").to_string();
            let orig_maint = before["maintenance"].as_str().unwrap_or("stock").to_string();
            let orig_fs = before["fsutil"].as_str().unwrap_or("stock").to_string();
            let orig_mm = before["mmagent"].as_str().unwrap_or("enable").to_string();
            let orig_pre = before["prelaunch"].as_str().unwrap_or("on").to_string();

            set_tdr_delay("10".to_string(), "en".to_string()).await.unwrap();
            set_maintenance("disable".to_string(), "en".to_string()).await.unwrap();
            set_fsutil("opt".to_string(), "en".to_string()).await.unwrap();
            set_mmagent("disable".to_string(), "en".to_string()).await.unwrap();
            set_prelaunch("off".to_string(), "en".to_string()).await.unwrap();

            let mid = get_system_settings_status().await.unwrap();
            assert_eq!(mid["tdr"], "10");
            assert_eq!(mid["maintenance"], "disable");
            assert_eq!(mid["fsutil"], "opt");
            assert_eq!(mid["mmagent"], "disable");
            assert_eq!(mid["prelaunch"], "off");

            // Restore exact original VM state
            set_tdr_delay(orig_tdr, "en".to_string()).await.unwrap();
            set_maintenance(orig_maint, "en".to_string()).await.unwrap();
            set_fsutil(orig_fs, "en".to_string()).await.unwrap();
            set_mmagent(orig_mm, "en".to_string()).await.unwrap();
            set_prelaunch(orig_pre, "en".to_string()).await.unwrap();

            let after = get_system_settings_status().await.unwrap();
            for k in ["tdr", "maintenance", "fsutil", "mmagent", "prelaunch"] {
                assert_eq!(after[k], before[k], "Core tweak {} failed to restore baseline", k);
            }
        });
    }

    #[test]
    fn test_bitlocker_status_classification() {
        let decrypted_ru_locale = r#"Volume D: [100% CAESAR Locked]
[Data Volume]

    Size:                 931,51 GB
    BitLocker Version:    None
    Conversion Status:    Fully Decrypted
    Percentage Encrypted: 0,0%
    Encryption Method:    None
    Protection Status:    Protection Off
    Lock Status:          Unlocked
    Key Protectors:       None Found
"#;
        assert_eq!(parse_bitlocker_percentage(decrypted_ru_locale), Some(0.0));
        assert_eq!(
            classify_bitlocker_status_output(true, decrypted_ru_locale, "", true),
            BitlockerVolumeAction::SkipAlreadyDecrypted
        );

        let waiting_for_activation = r#"Volume C: [Windows]
    Conversion Status:    Used Space Only Encrypted
    Percentage Encrypted: 18,4%
    Encryption Method:    XTS-AES 128
    Protection Status:    Protection Off
    Lock Status:          Unlocked
"#;
        assert_eq!(parse_bitlocker_percentage(waiting_for_activation), Some(18.4));
        assert_eq!(
            classify_bitlocker_status_output(true, waiting_for_activation, "", true),
            BitlockerVolumeAction::Decrypt
        );

        let encrypting_from_zero = r#"Volume E:
    Conversion Status:    Выполняется шифрование
    Зашифровано (%):      0,0%
    Метод шифрования:     XTS-AES 256
    Состояние защиты:     Защита отключена
"#;
        assert_eq!(
            classify_bitlocker_status_output(true, encrypting_from_zero, "", false),
            BitlockerVolumeAction::Decrypt
        );

        let locked_volume = r#"Volume F:
    Conversion Status:    Unknown
    Percentage Encrypted: Unknown
    Lock Status:          Locked
"#;
        assert_eq!(parse_bitlocker_percentage(locked_volume), None);
        assert_eq!(
            classify_bitlocker_status_output(true, locked_volume, "", true),
            BitlockerVolumeAction::Decrypt
        );

        let actively_decrypting = r#"Volume C:
    Состояние преобразования: Выполняется расшифровка
    Зашифровано (%):          64,2%
    Метод шифрования:         XTS-AES 128
"#;
        assert_eq!(
            classify_bitlocker_status_output(true, actively_decrypting, "", true),
            BitlockerVolumeAction::AlreadyDecrypting
        );

        let paused_decryption = r#"Volume C:
    Conversion Status:    Decryption Paused
    Percentage Encrypted: 42.0%
    Encryption Method:    XTS-AES 128
"#;
        assert_eq!(
            classify_bitlocker_status_output(true, paused_decryption, "", true),
            BitlockerVolumeAction::ResumeDecrypt
        );

        let empty_reader_err = "ERROR: An error occurred (code 0x80070015):\nThe device is not ready.";
        assert_eq!(
            classify_bitlocker_status_output(false, empty_reader_err, "", true),
            BitlockerVolumeAction::SkipAlreadyDecrypted
        );
        assert_eq!(
            classify_bitlocker_status_output(false, empty_reader_err, "", false),
            BitlockerVolumeAction::Decrypt
        );
    }
}
