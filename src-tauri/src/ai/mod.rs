//! WinZen AI Copilot: Universal LLM diagnostics, multi-tier chat memory, and safe Windows repair.
//!
//! Security & privacy invariants:
//! - DPAPI-encrypted multi-key storage + universal provider support (Gemini & OpenAI-compatible).
//! - Default execution mode ("confirm") runs ONLY read-only tools automatically and returns interactive
//!   action cards requiring explicit user confirmation; optional "auto_safe" mode permits AI to auto-run
//!   non-destructive cleanup/network/audio recovery commands within WinZen's allowlist (never arbitrary shell).
//! - Two-layer secret & PII redaction: masks API keys, 48-digit BitLocker recovery keys, and user paths.
//! - CSPRNG `<untrusted_data>` delimiters around OS logs/events against prompt injection.

pub mod agent;
pub mod client;
pub mod compat;
pub mod keystore;
pub mod memory;
pub mod os_tools;

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn atomic_write_json(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Failed to create dir: {e}"))?;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let ext = format!("json.{}.{}.{}.tmp", std::process::id(), nanos, seq);
    let tmp = path.with_extension(ext);

    let res = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        std::io::Write::write_all(&mut f, content.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res.map_err(|e| format!("Failed to write {}: {e}", path.display()))
}

pub fn ai_data_dir() -> Result<std::path::PathBuf, String> {
    let base = crate::trusted_local_app_data();
    if base.trim().is_empty() {
        return Err("Unable to resolve LocalAppData directory".to_string());
    }
    Ok(std::path::PathBuf::from(base).join("winzen"))
}
