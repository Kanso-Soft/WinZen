use crate::ai::memory::{redact_sensitive_text, wrap_untrusted_text};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use winreg::enums::*;
use winreg::RegKey;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CustomAiOp {
    pub kind: String, // "reg_set" | "reg_delete" | "service_config" | "fs_write" | "fs_delete" | "powershell"
    #[serde(default)]
    pub params: Value,
}

fn expand_env_path(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut out = trimmed.to_string();
    for (var, val_res) in [
        ("%LOCALAPPDATA%", std::env::var("LOCALAPPDATA")),
        ("%APPDATA%", std::env::var("APPDATA")),
        ("%USERPROFILE%", std::env::var("USERPROFILE")),
        ("%TEMP%", std::env::var("TEMP")),
        ("%WINDIR%", std::env::var("WINDIR")),
        ("%PROGRAMDATA%", std::env::var("PROGRAMDATA")),
    ] {
        if let Ok(v) = val_res {
            let lower = out.to_ascii_lowercase();
            let v_lower = var.to_ascii_lowercase();
            if let Some(pos) = lower.find(&v_lower) {
                out.replace_range(pos..pos + var.len(), &v);
            }
        }
    }
    out
}

pub fn check_sensitive_path(raw_path: &str) -> Result<PathBuf, String> {
    let expanded = expand_env_path(raw_path);
    if expanded.is_empty() {
        return Err("Path cannot be empty".to_string());
    }
    let norm = expanded.replace('/', "\\").to_ascii_lowercase();

    // Always protect WinZen's own API keystore and high-value OS / browser secrets.
    const BLOCKED_SUBSTRINGS: &[&str] = &[
        "winzen\\ai_config.json",
        "system32\\config\\sam",
        "system32\\config\\security",
        "\\login data",
        "\\cookies",
        "\\local state",
        "\\key4.db",
        "\\logins.json",
        "\\.ssh\\id_",
        "\\ntuser.dat",
    ];
    for needle in BLOCKED_SUBSTRINGS {
        if norm.contains(needle) {
            return Err(format!("Access blocked for sensitive credential path matching '{needle}'"));
        }
    }
    Ok(PathBuf::from(expanded))
}

fn is_dangerous_delete_target(path: &Path) -> bool {
    let s = path
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase();
    if s.len() <= 3 && s.ends_with(':') {
        return true;
    }
    if matches!(
        s.as_str(),
        "c:\\windows"
            | "c:\\windows\\system32"
            | "c:\\windows\\syswow64"
            | "c:\\program files"
            | "c:\\program files (x86)"
            | "c:\\programdata"
            | "c:\\users"
    ) {
        return true;
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        if s == profile.replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase() {
            return true;
        }
    }
    false
}

pub fn parse_reg_hive(raw: &str) -> Result<(winreg::HKEY, &'static str), String> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "HKLM" | "HKEY_LOCAL_MACHINE" => Ok((HKEY_LOCAL_MACHINE, "HKLM")),
        "HKCU" | "HKEY_CURRENT_USER" => Ok((HKEY_CURRENT_USER, "HKCU")),
        "HKCR" | "HKEY_CLASSES_ROOT" => Ok((HKEY_CLASSES_ROOT, "HKCR")),
        "HKU" | "HKEY_USERS" => Ok((HKEY_USERS, "HKU")),
        _ => Err(format!("Unsupported registry root '{raw}'. Use HKLM, HKCU, HKCR, or HKU.")),
    }
}

fn backup_reg_key_before_mutation(hive_short: &str, subkey: &str) {
    let Ok(base) = crate::ai::ai_data_dir() else {
        return;
    };
    let dir = base.join("ai_reg_backups");
    let _ = std::fs::create_dir_all(&dir);
    let ts = Local::now().format("%Y%m%d_%H%M%S").to_string();
    let safe_name: String = subkey
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(40)
        .collect();
    let dest = dir.join(format!("{ts}_{hive_short}_{safe_name}.reg"));
    let full_key = format!("{hive_short}\\{}", subkey.trim_matches('\\'));
    let _ = Command::new("reg")
        .args(["export", &full_key, &dest.to_string_lossy(), "/y"])
        .creation_flags(crate::CREATE_NO_WINDOW)
        .output();
}

pub fn fs_list_dir(raw_path: &str, max_entries: usize, boundary: &str, mask_paths: bool) -> Value {
    let path = match check_sensitive_path(raw_path) {
        Ok(p) => p,
        Err(e) => return json!({ "error": e }),
    };
    let entries = match std::fs::read_dir(&path) {
        Ok(rd) => rd,
        Err(e) => return json!({ "error": format!("Failed to list '{}': {e}", path.display()) }),
    };
    let cap = max_entries.clamp(10, 200);
    let mut rows = Vec::new();
    let mut total = 0usize;
    for item in entries.flatten() {
        total += 1;
        if rows.len() >= cap {
            continue;
        }
        let name = item.file_name().to_string_lossy().to_string();
        let meta = item.metadata().ok();
        let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let size = if is_dir {
            0
        } else {
            meta.as_ref().map(|m| m.len()).unwrap_or(0)
        };
        rows.push(json!({
            "name": name,
            "type": if is_dir { "dir" } else { "file" },
            "size_bytes": size,
        }));
    }
    let raw = serde_json::to_string(&json!({
        "path": path.to_string_lossy(),
        "total_seen": total,
        "truncated": total > rows.len(),
        "entries": rows
    }))
    .unwrap_or_default();
    json!({ "listing": wrap_untrusted_text(&raw, boundary, mask_paths) })
}

pub fn fs_read_file(
    raw_path: &str,
    start_line: usize,
    line_count: usize,
    boundary: &str,
    mask_paths: bool,
) -> Value {
    let path = match check_sensitive_path(raw_path) {
        Ok(p) => p,
        Err(e) => return json!({ "error": e }),
    };
    let meta = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(e) => return json!({ "error": format!("Cannot stat '{}': {e}", path.display()) }),
    };
    if !meta.is_file() {
        return json!({ "error": "Target is not a regular file" });
    }
    if meta.len() > 2 * 1024 * 1024 {
        return json!({ "error": "File exceeds 2 MB safety limit for AI text inspection" });
    }
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => return json!({ "error": format!("Cannot read '{}': {e}", path.display()) }),
    };

    let text = if bytes.starts_with(&[0xFF, 0xFE]) {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else {
        if bytes.iter().take(1024).any(|&b| b == 0) {
            return json!({ "error": "Binary file cannot be read as text" });
        }
        String::from_utf8_lossy(&bytes).into_owned()
    };

    let all_lines: Vec<&str> = text.lines().collect();
    let start_idx = start_line.saturating_sub(1).min(all_lines.len());
    let count = line_count.clamp(10, 220);
    let end_idx = (start_idx + count).min(all_lines.len());
    let mut slice_out = String::new();
    for (offset, line) in all_lines[start_idx..end_idx].iter().enumerate() {
        if slice_out.len() > 14_000 {
            break;
        }
        slice_out.push_str(&format!("{}: {}\n", start_idx + offset + 1, line));
    }

    json!({
        "total_lines": all_lines.len(),
        "start_line": start_idx + 1,
        "end_line": end_idx,
        "content": wrap_untrusted_text(&slice_out, boundary, mask_paths)
    })
}

pub fn reg_read_key(root: &str, subkey: &str, boundary: &str, mask_paths: bool) -> Value {
    let (hkey, hive_name) = match parse_reg_hive(root) {
        Ok(h) => h,
        Err(e) => return json!({ "error": e }),
    };
    let clean_sub = subkey.trim().trim_matches('\\');
    if clean_sub.is_empty() {
        return json!({ "error": "Registry subkey path cannot be empty" });
    }
    let key = match RegKey::predef(hkey).open_subkey_with_flags(clean_sub, KEY_READ) {
        Ok(k) => k,
        Err(e) => return json!({ "error": format!("Cannot open {hive_name}\\{clean_sub}: {e}") }),
    };

    let subkeys: Vec<String> = key.enum_keys().flatten().take(100).collect();
    let mut values = Vec::new();
    for item in key.enum_values().flatten().take(120) {
        let (name, val) = item;
        let low = name.to_ascii_lowercase();
        let val_repr = if low.contains("password")
            || low.contains("secret")
            || low.contains("apikey")
            || low.contains("token")
        {
            "[REDACTED_SECRET_VALUE]".to_string()
        } else {
            format!("{val:?}")
        };
        values.push(json!({
            "name": if name.is_empty() { "(Default)" } else { &name },
            "type": format!("{:?}", val.vtype),
            "value": val_repr,
        }));
    }

    let raw = serde_json::to_string(&json!({
        "key": format!("{hive_name}\\{clean_sub}"),
        "subkeys": subkeys,
        "values": values
    }))
    .unwrap_or_default();
    json!({ "registry": wrap_untrusted_text(&raw, boundary, mask_paths) })
}

pub fn inspect_runtime_state(filter: &str, boundary: &str, mask_paths: bool) -> Value {
    let clean_filter = filter
        .trim()
        .replace('\'', "")
        .chars()
        .take(40)
        .collect::<String>();
    let ps = format!(
        "$flt = '{clean_filter}'; \
         $drives = Get-PSDrive -PSProvider FileSystem | Select-Object Name,@{{n='FreeGB';e={{[Math]::Round($_.Free/1GB,1)}}}},@{{n='UsedGB';e={{[Math]::Round($_.Used/1GB,1)}}}}; \
         $procs = Get-Process | Where-Object {{ !$flt -or $_.ProcessName -like ('*' + $flt + '*') }} | Sort-Object WorkingSet64 -Descending | Select-Object -First 18 ProcessName,Id,@{{n='MemMB';e={{[Math]::Round($_.WorkingSet64/1MB,1)}}}},@{{n='CPU';e={{[Math]::Round($_.CPU,1)}}}}; \
         $svcs = Get-Service | Where-Object {{ $_.StartType -eq 'Automatic' -and $_.Status -ne 'Running' -and (!$flt -or $_.Name -like ('*' + $flt + '*')) }} | Select-Object -First 20 Name,DisplayName,Status; \
         @{{drives=$drives; topProcesses=$procs; stoppedAutoServices=$svcs}} | ConvertTo-Json -Depth 3 -Compress"
    );

    let out = Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &ps])
        .creation_flags(crate::CREATE_NO_WINDOW)
        .output();

    match out {
        Ok(o) => {
            let txt = String::from_utf8_lossy(&o.stdout).trim().to_string();
            json!({
                "runtime": wrap_untrusted_text(if txt.is_empty() { "{}" } else { &txt }, boundary, mask_paths)
            })
        }
        Err(e) => json!({ "error": e.to_string() }),
    }
}

pub fn fs_write_file(raw_path: &str, content: &str) -> Result<String, String> {
    let path = check_sensitive_path(raw_path)?;
    if is_dangerous_delete_target(&path) {
        return Err("Refusing to overwrite protected OS root path".to_string());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Failed creating parent dir: {e}"))?;
    }
    if path.exists() && path.is_file() {
        let bak = PathBuf::from(format!("{}.winzen.bak", path.display()));
        let _ = std::fs::copy(&path, bak);
    }
    std::fs::write(&path, content.as_bytes()).map_err(|e| format!("Failed writing file: {e}"))?;
    Ok(format!("Written {} byte(s) to {}", content.len(), path.display()))
}

pub fn fs_delete_path(raw_path: &str) -> Result<String, String> {
    let path = check_sensitive_path(raw_path)?;
    if is_dangerous_delete_target(&path) {
        return Err(format!("Blocked destructive delete of protected root '{}'", path.display()));
    }
    if !path.exists() {
        return Err(format!("Path does not exist: {}", path.display()));
    }
    if path.is_dir() {
        std::fs::remove_dir_all(&path).map_err(|e| format!("Failed removing directory: {e}"))?;
        Ok(format!("Deleted directory: {}", path.display()))
    } else {
        std::fs::remove_file(&path).map_err(|e| format!("Failed removing file: {e}"))?;
        Ok(format!("Deleted file: {}", path.display()))
    }
}

pub fn reg_set_value(
    root: &str,
    subkey: &str,
    name: &str,
    val_type: &str,
    value: &Value,
) -> Result<String, String> {
    let (hkey, hive_short) = parse_reg_hive(root)?;
    let clean_sub = subkey.trim().trim_matches('\\');
    if clean_sub.is_empty() {
        return Err("Registry subkey cannot be empty".to_string());
    }
    backup_reg_key_before_mutation(hive_short, clean_sub);

    let (key, _) = RegKey::predef(hkey)
        .create_subkey(clean_sub)
        .map_err(|e| format!("Cannot open/create {hive_short}\\{clean_sub}: {e}"))?;

    let vtype_norm = val_type.trim().to_ascii_uppercase();
    let val_name = name.trim();
    match vtype_norm.as_str() {
        "REG_DWORD" | "DWORD" => {
            let num: u32 = match value {
                Value::Number(n) => n.as_u64().and_then(|x| u32::try_from(x).ok()),
                Value::String(s) => {
                    let st = s.trim();
                    if let Some(hex) = st.strip_prefix("0x").or_else(|| st.strip_prefix("0X")) {
                        u32::from_str_radix(hex, 16).ok()
                    } else {
                        st.parse::<u32>().ok()
                    }
                }
                _ => None,
            }
            .ok_or_else(|| "Invalid REG_DWORD value".to_string())?;
            key.set_value(val_name, &num)
                .map_err(|e| format!("Failed writing DWORD: {e}"))?;
        }
        "REG_QWORD" | "QWORD" => {
            let num: u64 = match value {
                Value::Number(n) => n.as_u64(),
                Value::String(s) => s.trim().parse::<u64>().ok(),
                _ => None,
            }
            .ok_or_else(|| "Invalid REG_QWORD value".to_string())?;
            key.set_value(val_name, &num)
                .map_err(|e| format!("Failed writing QWORD: {e}"))?;
        }
        "REG_MULTI_SZ" | "MULTI_SZ" => {
            let arr: Vec<String> = match value {
                Value::Array(items) => items
                    .iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect(),
                Value::String(s) => s.lines().map(|l| l.to_string()).collect(),
                _ => return Err("Invalid REG_MULTI_SZ value".to_string()),
            };
            key.set_value(val_name, &arr)
                .map_err(|e| format!("Failed writing MULTI_SZ: {e}"))?;
        }
        _ => {
            let text = match value {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            key.set_value(val_name, &text)
                .map_err(|e| format!("Failed writing REG_SZ: {e}"))?;
        }
    }

    Ok(format!("Updated {hive_short}\\{clean_sub}::{val_name}"))
}

pub fn reg_delete_value(root: &str, subkey: &str, name: &str) -> Result<String, String> {
    let (hkey, hive_short) = parse_reg_hive(root)?;
    let clean_sub = subkey.trim().trim_matches('\\');
    let val_name = name.trim();
    if clean_sub.is_empty() || val_name.is_empty() {
        return Err("Subkey and value name are required".to_string());
    }
    backup_reg_key_before_mutation(hive_short, clean_sub);

    let key = RegKey::predef(hkey)
        .open_subkey_with_flags(clean_sub, KEY_SET_VALUE)
        .map_err(|e| format!("Cannot open {hive_short}\\{clean_sub}: {e}"))?;
    key.delete_value(val_name)
        .map_err(|e| format!("Failed deleting registry value '{val_name}': {e}"))?;
    Ok(format!("Deleted {hive_short}\\{clean_sub}::{val_name}"))
}

pub fn manage_windows_service(
    service: &str,
    start_type: Option<&str>,
    state: Option<&str>,
) -> Result<String, String> {
    let clean = service.trim();
    if clean.is_empty()
        || clean.len() > 80
        || !clean
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '$'))
    {
        return Err("Invalid Windows service name".to_string());
    }

    let mut notes = Vec::new();
    if let Some(st) = start_type.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()) {
        let sc_mode = match st.as_str() {
            "auto" | "automatic" => "auto",
            "manual" | "demand" => "demand",
            "disabled" => "disabled",
            _ => return Err("start_type must be 'auto', 'manual', or 'disabled'".to_string()),
        };
        let out = Command::new("sc")
            .args(["config", clean, &format!("start= {sc_mode}")])
            .creation_flags(crate::CREATE_NO_WINDOW)
            .output()
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(format!(
                "sc config failed: {}",
                String::from_utf8_lossy(&out.stdout).trim()
            ));
        }
        notes.push(format!("start={sc_mode}"));
    }

    if let Some(act) = state.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()) {
        match act.as_str() {
            "start" => {
                let _ = Command::new("sc")
                    .args(["start", clean])
                    .creation_flags(crate::CREATE_NO_WINDOW)
                    .output();
                notes.push("started".to_string());
            }
            "stop" => {
                let _ = Command::new("sc")
                    .args(["stop", clean])
                    .creation_flags(crate::CREATE_NO_WINDOW)
                    .output();
                notes.push("stopped".to_string());
            }
            "restart" => {
                let _ = Command::new("sc")
                    .args(["stop", clean])
                    .creation_flags(crate::CREATE_NO_WINDOW)
                    .output();
                std::thread::sleep(Duration::from_millis(600));
                let _ = Command::new("sc")
                    .args(["start", clean])
                    .creation_flags(crate::CREATE_NO_WINDOW)
                    .output();
                notes.push("restarted".to_string());
            }
            _ => return Err("state must be 'start', 'stop', or 'restart'".to_string()),
        }
    }

    if notes.is_empty() {
        return Err("Specify start_type and/or state".to_string());
    }
    Ok(format!("Service {clean}: {}", notes.join(", ")))
}

pub async fn run_powershell_command(command: &str) -> Result<String, String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Err("PowerShell command cannot be empty".to_string());
    }
    let mut cmd = tokio::process::Command::new("powershell");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        trimmed,
    ]);
    cmd.creation_flags(crate::CREATE_NO_WINDOW);
    cmd.kill_on_drop(true);

    let output = tokio::time::timeout(Duration::from_secs(30), cmd.output())
        .await
        .map_err(|_| "PowerShell execution timed out after 30s".to_string())?
        .map_err(|e| format!("Failed to spawn PowerShell: {e}"))?;

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let combined = match (stdout.is_empty(), stderr.is_empty()) {
        (false, true) => stdout,
        (true, false) => format!("STDERR: {stderr}"),
        (false, false) => format!("{stdout}\nSTDERR: {stderr}"),
        (true, true) => "(completed cleanly with empty output)".to_string(),
    };
    let clean: String = redact_sensitive_text(&combined, true)
        .chars()
        .take(6000)
        .collect();
    if output.status.success() {
        Ok(clean)
    } else {
        Err(clean)
    }
}

pub async fn execute_custom_op(op: &CustomAiOp) -> Result<String, String> {
    let p = &op.params;
    match op.kind.as_str() {
        "reg_set" => {
            let root = p.get("root").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let subkey = p.get("subkey").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let name = p.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let val_type = p.get("valType").or_else(|| p.get("val_type")).and_then(|v| v.as_str()).unwrap_or("REG_SZ").to_string();
            let val = p.get("value").cloned().unwrap_or(Value::Null);
            tauri::async_runtime::spawn_blocking(move || {
                reg_set_value(&root, &subkey, &name, &val_type, &val)
            })
            .await
            .map_err(|e| e.to_string())?
        }
        "reg_delete" => {
            let root = p.get("root").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let subkey = p.get("subkey").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let name = p.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            tauri::async_runtime::spawn_blocking(move || reg_delete_value(&root, &subkey, &name))
                .await
                .map_err(|e| e.to_string())?
        }
        "service_config" => {
            let service = p.get("service").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let start_type = p.get("startType").or_else(|| p.get("start_type")).and_then(|v| v.as_str()).map(|s| s.to_string());
            let state = p.get("state").and_then(|v| v.as_str()).map(|s| s.to_string());
            tauri::async_runtime::spawn_blocking(move || {
                manage_windows_service(&service, start_type.as_deref(), state.as_deref())
            })
            .await
            .map_err(|e| e.to_string())?
        }
        "fs_write" => {
            let path = p.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let content = p.get("content").and_then(|v| v.as_str()).unwrap_or("").to_string();
            tauri::async_runtime::spawn_blocking(move || fs_write_file(&path, &content))
                .await
                .map_err(|e| e.to_string())?
        }
        "fs_delete" => {
            let path = p.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
            tauri::async_runtime::spawn_blocking(move || fs_delete_path(&path))
                .await
                .map_err(|e| e.to_string())?
        }
        "powershell" => {
            let command = p.get("command").and_then(|v| v.as_str()).unwrap_or("");
            run_powershell_command(command).await
        }
        other => Err(format!("Unknown custom AI operation kind: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sensitive_path_blocking() {
        assert!(check_sensitive_path(r"C:\Users\Test\AppData\Local\winzen\ai_config.json").is_err());
        assert!(check_sensitive_path(r"C:\Windows\System32\config\SAM").is_err());
        assert!(check_sensitive_path(r"C:\Users\Test\.ssh\id_ed25519").is_err());
        assert!(check_sensitive_path(r"C:\Windows\Logs\CBS\CBS.log").is_ok());
    }

    #[test]
    fn test_destructive_root_delete_guard() {
        assert!(is_dangerous_delete_target(Path::new(r"C:\")));
        assert!(is_dangerous_delete_target(Path::new(r"C:\Windows\System32")));
        assert!(!is_dangerous_delete_target(Path::new(r"C:\Temp\stale_cache.tmp")));
    }

    #[test]
    fn test_parse_reg_hive_aliases() {
        assert_eq!(parse_reg_hive("hklm").unwrap().1, "HKLM");
        assert_eq!(parse_reg_hive("HKEY_CURRENT_USER").unwrap().1, "HKCU");
        assert!(parse_reg_hive("HKUNKNOWN").is_err());
    }
}
