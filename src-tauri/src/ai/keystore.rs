use super::compat::{self, Protocol};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::{Mutex, OnceLock};
use std::{collections::BTreeMap, path::PathBuf};
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AiSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_provider")]
    pub provider: String, // "google" | "openai_compat"
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default = "default_openai_base_url")]
    pub openai_base_url: String,
    #[serde(default = "default_openai_model")]
    pub openai_model: String,
    #[serde(default)]
    pub openai_models: Vec<String>,
    #[serde(default = "default_anthropic_base_url")]
    pub anthropic_base_url: String,
    #[serde(default = "default_anthropic_model")]
    pub anthropic_model: String,
    #[serde(default)]
    pub anthropic_models: Vec<String>,
    #[serde(default = "default_execution_mode")]
    pub execution_mode: String, // "confirm" (Mode 1) | "auto_safe" (Mode 2) | "full_agent" (Mode 3)
    #[serde(default)]
    pub full_agent_acknowledged: bool,
    #[serde(default = "default_true")]
    pub mask_user_paths: bool,
    #[serde(default = "default_max_steps")]
    pub max_steps: u32,
}

fn default_provider() -> String {
    "google".to_string()
}

fn default_model() -> String {
    "gemini-3.5-flash-lite".to_string()
}

fn default_openai_base_url() -> String {
    compat::OPENAI_URL.into()
}

fn default_openai_model() -> String {
    compat::OPENAI_MODEL.into()
}

fn default_anthropic_base_url() -> String {
    compat::ANTHROPIC_URL.into()
}
fn default_anthropic_model() -> String {
    compat::ANTHROPIC_MODEL.into()
}

fn default_execution_mode() -> String {
    "confirm".to_string()
}

fn default_true() -> bool {
    true
}

fn default_max_steps() -> u32 {
    6
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: default_provider(),
            model: default_model(),
            models: vec![default_model()],
            openai_base_url: default_openai_base_url(),
            openai_model: default_openai_model(),
            openai_models: vec![default_openai_model()],
            anthropic_base_url: default_anthropic_base_url(),
            anthropic_model: default_anthropic_model(),
            anthropic_models: vec![default_anthropic_model()],
            execution_mode: default_execution_mode(),
            full_agent_acknowledged: false,
            mask_user_paths: true,
            max_steps: default_max_steps(),
        }
    }
}

#[derive(Serialize, Deserialize, Default, Clone)]
struct AiConfigFile {
    #[serde(default)]
    settings: AiSettings,
    #[serde(default)]
    protected_keys_b64: Vec<String>,
    #[serde(default)]
    openai_keys_b64: Vec<String>, // legacy OpenAI key pool
    #[serde(default)]
    endpoint_keys_b64: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiKeySlotInfo {
    pub id: String,
    pub masked: String,
    pub is_primary: bool,
}

#[derive(Clone, Debug)]
struct AiKeySlot {
    id: String,
    plaintext: String,
    masked: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AiConfigInfo {
    pub enabled: bool,
    pub provider: String,
    pub model: String,
    pub models: Vec<String>,
    pub openai_base_url: String,
    pub openai_model: String,
    pub openai_models: Vec<String>,
    #[serde(default = "default_anthropic_base_url")]
    pub anthropic_base_url: String,
    #[serde(default = "default_anthropic_model")]
    pub anthropic_model: String,
    #[serde(default)]
    pub anthropic_models: Vec<String>,
    pub execution_mode: String,
    pub full_agent_acknowledged: bool,
    pub mask_user_paths: bool,
    pub max_steps: u32,
    pub key_configured: bool,
    pub keys: Vec<AiKeySlotInfo>,
    pub openai_keys: Vec<AiKeySlotInfo>,
    pub anthropic_keys: Vec<AiKeySlotInfo>,
    pub load_failed: bool,
}

pub struct AiKeystore {
    inner: Mutex<AiConfigFile>,
    load_failed: bool,
}

static GLOBAL_KEYSTORE: OnceLock<AiKeystore> = OnceLock::new();

pub fn global() -> &'static AiKeystore {
    GLOBAL_KEYSTORE.get_or_init(AiKeystore::load)
}

fn config_path() -> Option<PathBuf> {
    crate::ai::ai_data_dir()
        .ok()
        .map(|d| d.join("ai_config.json"))
}

fn derive_key_id(key: &str) -> String {
    let hash = Sha256::digest(key.as_bytes());
    format!(
        "aikey_{:02x}{:02x}{:02x}{:02x}",
        hash[0], hash[1], hash[2], hash[3]
    )
}

fn mask_key(k: &str) -> String {
    let chars: Vec<char> = k.chars().collect();
    if chars.len() <= 8 {
        return "…****".to_string();
    }
    let head: String = chars.iter().take(4).collect();
    let tail: String = chars
        .iter()
        .rev()
        .take(4)
        .copied()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{head}…{tail}")
}

fn dpapi_protect(data: &[u8]) -> Result<Vec<u8>, String> {
    unsafe {
        let input = CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        CryptProtectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| format!("CryptProtectData failed: {e}"))?;
        let result = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = LocalFree(HLOCAL(output.pbData as *mut _));
        Ok(result)
    }
}

fn dpapi_unprotect(data: &[u8]) -> Result<Vec<u8>, String> {
    unsafe {
        let input = CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| format!("CryptUnprotectData failed: {e}"))?;
        let result = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = LocalFree(HLOCAL(output.pbData as *mut _));
        Ok(result)
    }
}

pub fn base_for(settings: &AiSettings, protocol: Protocol) -> &str {
    match protocol {
        Protocol::OpenAi => &settings.openai_base_url,
        Protocol::Anthropic => &settings.anthropic_base_url,
    }
}

fn endpoint_scope(protocol: Protocol, base: &str) -> String {
    format!("{} {base}", protocol.id())
}

fn normalize_model_ids(primary: &str, models: &[String], default: &str) -> Vec<String> {
    let mut clean: Vec<String> = Vec::new();
    for candidate in models {
        let id = candidate.trim();
        if !id.is_empty() && !clean.iter().any(|x| x == id) {
            clean.push(id.into());
        }
    }
    let primary = primary.trim();
    if clean.is_empty() {
        clean.push(if primary.is_empty() { default } else { primary }.into());
    }
    clean
}

fn normalize_settings(s: &mut AiSettings) {
    s.provider = Protocol::parse(&s.provider)
        .map_or("google", Protocol::id)
        .into();
    s.execution_mode = match s.execution_mode.trim().to_ascii_lowercase().as_str() {
        "auto_safe" => "auto_safe".to_string(),
        "full_agent" if s.full_agent_acknowledged => "full_agent".to_string(),
        _ => "confirm".to_string(),
    };
    s.max_steps = s.max_steps.clamp(2, 12);

    let mut clean_models = Vec::new();
    for m in &s.models {
        let t = m.trim().trim_start_matches("models/");
        if !t.is_empty()
            && !clean_models
                .iter()
                .any(|x: &String| x.eq_ignore_ascii_case(t))
        {
            clean_models.push(t.to_string());
        }
    }
    let primary = s.model.trim().trim_start_matches("models/");
    if !primary.is_empty() && !clean_models.iter().any(|x| x.eq_ignore_ascii_case(primary)) {
        clean_models.insert(0, primary.to_string());
    }
    if clean_models.is_empty() {
        clean_models.push(default_model());
    }
    s.model = clean_models[0].clone();
    s.models = clean_models;

    s.openai_base_url = compat::normalize_base(&s.openai_base_url, compat::OPENAI_URL)
        .unwrap_or_else(|_| default_openai_base_url());
    s.anthropic_base_url = compat::normalize_base(&s.anthropic_base_url, compat::ANTHROPIC_URL)
        .unwrap_or_else(|_| default_anthropic_base_url());
    s.openai_models = normalize_model_ids(&s.openai_model, &s.openai_models, compat::OPENAI_MODEL);
    s.openai_model = s.openai_models[0].clone();
    s.anthropic_models = normalize_model_ids(
        &s.anthropic_model,
        &s.anthropic_models,
        compat::ANTHROPIC_MODEL,
    );
    s.anthropic_model = s.anthropic_models[0].clone();
}

fn unprotect_slots(encoded: &[String]) -> Vec<AiKeySlot> {
    let mut slots = Vec::new();
    for b64 in encoded {
        if let Ok(blob) = B64.decode(b64.trim()) {
            if let Ok(plain_bytes) = dpapi_unprotect(&blob) {
                if let Ok(key_str) = String::from_utf8(plain_bytes) {
                    let k = key_str.trim().to_string();
                    if !k.is_empty() {
                        let id = derive_key_id(&k);
                        if !slots.iter().any(|s: &AiKeySlot| s.id == id) {
                            slots.push(AiKeySlot {
                                id,
                                masked: mask_key(&k),
                                plaintext: k,
                            });
                        }
                    }
                }
            }
        }
    }
    slots
}

impl AiKeystore {
    pub fn load() -> Self {
        let mut load_failed = false;
        let mut file: AiConfigFile = match config_path() {
            None => AiConfigFile::default(),
            Some(path) => match std::fs::read_to_string(&path) {
                Ok(content) => match serde_json::from_str(content.trim_start_matches('\u{feff}')) {
                    Ok(f) => f,
                    Err(_) => {
                        load_failed = true;
                        AiConfigFile::default()
                    }
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => AiConfigFile::default(),
                Err(_) => {
                    load_failed = true;
                    AiConfigFile::default()
                }
            },
        };
        let legacy_base =
            compat::normalize_base(&file.settings.openai_base_url, compat::OPENAI_URL).ok();
        normalize_settings(&mut file.settings);
        if let Some(base) = legacy_base {
            if !file.openai_keys_b64.is_empty() {
                file.endpoint_keys_b64
                    .entry(endpoint_scope(Protocol::OpenAi, &base))
                    .or_default()
                    .append(&mut file.openai_keys_b64);
            }
        }
        Self {
            inner: Mutex::new(file),
            load_failed,
        }
    }

    fn persist_locked(file: &AiConfigFile) -> Result<(), String> {
        let path = config_path().ok_or_else(|| "Unable to resolve config path".to_string())?;
        let json = serde_json::to_string_pretty(file).map_err(|e| e.to_string())?;
        crate::ai::atomic_write_json(&path, &json)
    }

    pub fn settings(&self) -> AiSettings {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .settings
            .clone()
    }

    fn pool<'a>(
        file: &'a AiConfigFile,
        protocol: Option<Protocol>,
        base: Option<&str>,
    ) -> &'a [String] {
        if let Some(protocol) = protocol {
            let scope = endpoint_scope(
                protocol,
                base.unwrap_or_else(|| base_for(&file.settings, protocol)),
            );
            file.endpoint_keys_b64
                .get(&scope)
                .map(Vec::as_slice)
                .unwrap_or_default()
        } else {
            &file.protected_keys_b64
        }
    }

    pub fn keys(&self, protocol: Option<Protocol>, base: Option<&str>) -> Vec<String> {
        let file = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let mut keys: Vec<_> = unprotect_slots(Self::pool(&file, protocol, base))
            .into_iter()
            .map(|slot| slot.plaintext)
            .collect();
        if keys.is_empty() && protocol.is_some() && base.is_some_and(compat::is_loopback) {
            keys.push(String::new());
        }
        keys
    }

    fn slot_info(pool: &[String]) -> Vec<AiKeySlotInfo> {
        unprotect_slots(pool)
            .into_iter()
            .enumerate()
            .map(|(i, slot)| AiKeySlotInfo {
                id: slot.id,
                masked: slot.masked,
                is_primary: i == 0,
            })
            .collect()
    }

    pub fn info(&self) -> AiConfigInfo {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let settings = &guard.settings;
        let keys = Self::slot_info(Self::pool(&guard, None, None));
        let openai_keys = Self::slot_info(Self::pool(&guard, Some(Protocol::OpenAi), None));
        let anthropic_keys = Self::slot_info(Self::pool(&guard, Some(Protocol::Anthropic), None));
        let key_configured = match Protocol::parse(&settings.provider) {
            Some(Protocol::OpenAi) => {
                !openai_keys.is_empty() || compat::is_loopback(&settings.openai_base_url)
            }
            Some(Protocol::Anthropic) => {
                !anthropic_keys.is_empty() || compat::is_loopback(&settings.anthropic_base_url)
            }
            None => !keys.is_empty(),
        };
        AiConfigInfo {
            enabled: settings.enabled,
            provider: settings.provider.clone(),
            model: settings.model.clone(),
            models: settings.models.clone(),
            openai_base_url: settings.openai_base_url.clone(),
            openai_model: settings.openai_model.clone(),
            openai_models: settings.openai_models.clone(),
            anthropic_base_url: settings.anthropic_base_url.clone(),
            anthropic_model: settings.anthropic_model.clone(),
            anthropic_models: settings.anthropic_models.clone(),
            execution_mode: settings.execution_mode.clone(),
            full_agent_acknowledged: settings.full_agent_acknowledged,
            mask_user_paths: settings.mask_user_paths,
            max_steps: settings.max_steps,
            key_configured,
            keys,
            openai_keys,
            anthropic_keys,
            load_failed: self.load_failed,
        }
    }

    fn update(
        &self,
        change: impl FnOnce(&mut AiConfigFile) -> Result<(), String>,
    ) -> Result<AiConfigInfo, String> {
        if self.load_failed {
            return Err(
                "AI settings could not be read at launch; refusing to overwrite them.".into(),
            );
        }
        {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            let mut next = guard.clone();
            change(&mut next)?;
            Self::persist_locked(&next)?;
            *guard = next;
        }
        Ok(self.info())
    }

    pub fn set_settings(&self, mut next: AiSettings) -> Result<AiConfigInfo, String> {
        next.openai_base_url = compat::normalize_base(&next.openai_base_url, compat::OPENAI_URL)?;
        next.anthropic_base_url =
            compat::normalize_base(&next.anthropic_base_url, compat::ANTHROPIC_URL)?;
        normalize_settings(&mut next);
        self.update(|file| {
            file.settings = next;
            Ok(())
        })
    }

    fn pool_mut<'a>(file: &'a mut AiConfigFile, provider: Option<&str>) -> &'a mut Vec<String> {
        let protocol = Protocol::parse(provider.unwrap_or(&file.settings.provider));
        if let Some(protocol) = protocol {
            let scope = endpoint_scope(protocol, base_for(&file.settings, protocol));
            file.endpoint_keys_b64.entry(scope).or_default()
        } else {
            &mut file.protected_keys_b64
        }
    }

    pub fn add_key(&self, raw_key: &str, provider: Option<&str>) -> Result<AiConfigInfo, String> {
        let key = raw_key.trim();
        if key.len() < 8 || key.chars().any(char::is_control) {
            return Err("Invalid API key format.".into());
        }
        self.update(|file| {
            let pool = Self::pool_mut(file, provider);
            if !unprotect_slots(pool)
                .iter()
                .any(|slot| slot.plaintext == key)
            {
                pool.push(B64.encode(dpapi_protect(key.as_bytes())?));
            }
            file.settings.enabled = true;
            Ok(())
        })
    }

    pub fn remove_key(&self, key_id: &str, provider: Option<&str>) -> Result<AiConfigInfo, String> {
        self.update(|file| {
            Self::pool_mut(file, provider).retain(|encoded| {
                !unprotect_slots(std::slice::from_ref(encoded))
                    .iter()
                    .any(|slot| slot.id == key_id)
            });
            Ok(())
        })
    }

    pub fn clear_keys(&self, provider: Option<&str>) -> Result<AiConfigInfo, String> {
        self.update(|file| {
            Self::pool_mut(file, provider).clear();
            Ok(())
        })
    }
}
