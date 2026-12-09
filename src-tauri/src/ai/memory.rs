use chrono::Local;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

fn default_action_kind() -> String {
    "catalog".to_string()
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AiProposedAction {
    pub action_id: String,
    pub label: String,
    pub reason: String,
    pub safety: String, // "safe" | "confirm"
    #[serde(default = "default_action_kind")]
    pub kind: String,   // "catalog" | "reg_set" | "reg_delete" | "service_config" | "fs_write" | "fs_delete" | "powershell"
    #[serde(default)]
    pub params: Value,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AiExecutedAction {
    pub action_id: String,
    pub label: String,
    pub result: String,
    pub ok: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AiChatMessage {
    pub id: String,
    pub role: String, // "user" | "assistant"
    pub text: String,
    #[serde(default)]
    pub actions: Vec<AiProposedAction>,
    #[serde(default)]
    pub auto_executed: Vec<AiExecutedAction>,
    #[serde(default)]
    pub model: Option<String>,
    pub timestamp: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AiChatSummary {
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    pub message_count: usize,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AiChatSession {
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub rolling_summary: String,
    #[serde(default)]
    pub summarized_up_to: usize,
    #[serde(default)]
    pub pinned_facts: Vec<String>,
    #[serde(default)]
    pub messages: Vec<AiChatMessage>,
}

static MEMORY_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn mem_lock() -> &'static Mutex<()> {
    MEMORY_LOCK.get_or_init(|| Mutex::new(()))
}

fn chats_dir() -> Result<PathBuf, String> {
    Ok(crate::ai::ai_data_dir()?.join("ai_chats"))
}

fn sessions_index_path() -> Result<PathBuf, String> {
    Ok(chats_dir()?.join("sessions.json"))
}

fn sanitize_chat_id(raw: &str) -> Result<String, String> {
    let clean: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(48)
        .collect();
    if clean.is_empty() {
        return Err("Invalid chat ID".to_string());
    }
    Ok(clean)
}

fn chat_file_path(chat_id: &str) -> Result<PathBuf, String> {
    let id = sanitize_chat_id(chat_id)?;
    Ok(chats_dir()?.join(format!("chat_{id}.json")))
}

fn now_iso() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

pub fn new_id(prefix: &str) -> String {
    use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
    let mut bytes = [0u8; 6];
    let ok = unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.is_ok();
    if ok {
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        format!("{prefix}_{hex}")
    } else {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("{prefix}_{nanos:x}")
    }
}

fn load_index_unlocked() -> Vec<AiChatSummary> {
    let Ok(path) = sessions_index_path() else {
        return Vec::new();
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str(raw.trim_start_matches('\u{feff}')).unwrap_or_default()
}

fn save_index_unlocked(list: &[AiChatSummary]) -> Result<(), String> {
    let path = sessions_index_path()?;
    let json = serde_json::to_string_pretty(list).map_err(|e| e.to_string())?;
    crate::ai::atomic_write_json(&path, &json)
}

pub fn list_chats() -> Vec<AiChatSummary> {
    let _g = mem_lock().lock().unwrap_or_else(|p| p.into_inner());
    let mut list = load_index_unlocked();
    list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    list
}

pub fn create_chat(title: Option<String>) -> Result<AiChatSession, String> {
    let _g = mem_lock().lock().unwrap_or_else(|p| p.into_inner());
    let id = new_id("chat");
    let ts = now_iso();
    let clean_title = title
        .as_deref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(60).collect())
        .unwrap_or_else(|| "Новый диалог".to_string());

    let session = AiChatSession {
        id: id.clone(),
        title: clean_title.clone(),
        created_at: ts.clone(),
        updated_at: ts.clone(),
        rolling_summary: String::new(),
        summarized_up_to: 0,
        pinned_facts: Vec::new(),
        messages: Vec::new(),
    };

    let path = chat_file_path(&id)?;
    let json = serde_json::to_string_pretty(&session).map_err(|e| e.to_string())?;
    crate::ai::atomic_write_json(&path, &json)?;

    let mut list = load_index_unlocked();
    list.insert(
        0,
        AiChatSummary {
            id,
            title: clean_title,
            created_at: ts.clone(),
            updated_at: ts,
            message_count: 0,
        },
    );
    save_index_unlocked(&list)?;
    Ok(session)
}

pub fn load_chat(chat_id: &str) -> Result<AiChatSession, String> {
    let _g = mem_lock().lock().unwrap_or_else(|p| p.into_inner());
    let path = chat_file_path(chat_id)?;
    let raw = std::fs::read_to_string(&path).map_err(|e| format!("Chat not found: {e}"))?;
    serde_json::from_str(raw.trim_start_matches('\u{feff}')).map_err(|e| format!("Corrupt chat file: {e}"))
}

pub fn save_chat(session: &AiChatSession) -> Result<(), String> {
    let _g = mem_lock().lock().unwrap_or_else(|p| p.into_inner());
    let path = chat_file_path(&session.id)?;
    let json = serde_json::to_string_pretty(session).map_err(|e| e.to_string())?;
    crate::ai::atomic_write_json(&path, &json)?;

    let mut list = load_index_unlocked();
    if let Some(entry) = list.iter_mut().find(|c| c.id == session.id) {
        entry.title = session.title.clone();
        entry.updated_at = session.updated_at.clone();
        entry.message_count = session.messages.len();
    } else {
        list.insert(
            0,
            AiChatSummary {
                id: session.id.clone(),
                title: session.title.clone(),
                created_at: session.created_at.clone(),
                updated_at: session.updated_at.clone(),
                message_count: session.messages.len(),
            },
        );
    }
    save_index_unlocked(&list)
}

pub fn delete_chat(chat_id: &str) -> Result<(), String> {
    let _g = mem_lock().lock().unwrap_or_else(|p| p.into_inner());
    let clean = sanitize_chat_id(chat_id)?;
    if let Ok(path) = chat_file_path(&clean) {
        let _ = std::fs::remove_file(path);
    }
    let mut list = load_index_unlocked();
    list.retain(|c| c.id != clean);
    save_index_unlocked(&list)
}

pub fn wipe_all_memory() -> Result<usize, String> {
    let _g = mem_lock().lock().unwrap_or_else(|p| p.into_inner());
    let dir = chats_dir()?;
    let mut removed = 0usize;
    if dir.exists() {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file() && std::fs::remove_file(p).is_ok() {
                    removed += 1;
                }
            }
        }
        let _ = std::fs::remove_dir(&dir);
    }
    Ok(removed)
}

pub fn compact_session_summary(session: &mut AiChatSession) {
    const KEEP_VERBATIM: usize = 12;
    if session.messages.len() <= KEEP_VERBATIM {
        return;
    }
    let cutoff = session.messages.len() - KEEP_VERBATIM;
    if cutoff <= session.summarized_up_to {
        return;
    }

    let mut additions = Vec::new();
    for msg in &session.messages[session.summarized_up_to..cutoff] {
        let preview: String = msg
            .text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(140)
            .collect();
        if msg.role == "user" {
            additions.push(format!("User: {preview}"));
        } else {
            let mut tags = Vec::new();
            for a in &msg.auto_executed {
                tags.push(format!("auto:{}({})", a.action_id, if a.ok { "ok" } else { "err" }));
            }
            for p in &msg.actions {
                tags.push(format!("suggested:{}", p.action_id));
            }
            if tags.is_empty() {
                additions.push(format!("AI: {preview}"));
            } else {
                additions.push(format!("AI: {} [{}]", preview, tags.join(", ")));
            }
        }
    }

    if !additions.is_empty() {
        let mut combined = if session.rolling_summary.is_empty() {
            additions.join("\n")
        } else {
            format!("{}\n{}", session.rolling_summary, additions.join("\n"))
        };
        if combined.chars().count() > 1800 {
            let tail: String = combined
                .chars()
                .rev()
                .take(1650)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            combined = format!("...{tail}");
        }
        session.rolling_summary = combined;
    }
    session.summarized_up_to = cutoff;
}

pub fn redact_sensitive_text(input: &str, mask_user_paths: bool) -> String {
    static RE_BITLOCKER: OnceLock<Regex> = OnceLock::new();
    static RE_GEMINI_KEY: OnceLock<Regex> = OnceLock::new();
    static RE_OPENAI_KEY: OnceLock<Regex> = OnceLock::new();
    static RE_BEARER: OnceLock<Regex> = OnceLock::new();

    if input.is_empty() {
        return String::new();
    }

    let bitlocker_re = RE_BITLOCKER.get_or_init(|| {
        Regex::new(r"\b\d{6}(?:-\d{6}){7}\b").expect("valid bitlocker regex")
    });
    let gem_re = RE_GEMINI_KEY.get_or_init(|| {
        Regex::new(r"(?i)AIzaSy[A-Za-z0-9_\-]{20,}").expect("valid gemini key regex")
    });
    let sk_re = RE_OPENAI_KEY.get_or_init(|| {
        Regex::new(r"sk-[A-Za-z0-9_\-]{18,}").expect("valid sk key regex")
    });
    let bearer_re = RE_BEARER.get_or_init(|| {
        Regex::new(r"(?i)Bearer\s+[A-Za-z0-9_.\-]{16,}").expect("valid bearer regex")
    });

    let mut out = bitlocker_re
        .replace_all(input, "[REDACTED_BITLOCKER_KEY]")
        .into_owned();
    out = gem_re.replace_all(&out, "AIzaSy***REDACTED***").into_owned();
    out = sk_re.replace_all(&out, "sk-***REDACTED***").into_owned();
    out = bearer_re
        .replace_all(&out, "Bearer ***REDACTED***")
        .into_owned();

    if mask_user_paths {
        if let Some(profile) = crate::real_user_profile_dir() {
            if let Some(username) = std::path::Path::new(&profile)
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            {
                let lower = out.to_ascii_lowercase();
                let needle = format!(r"\users\{}", username.to_ascii_lowercase());
                let mut masked = String::with_capacity(out.len());
                let mut idx = 0usize;
                while let Some(rel) = lower[idx..].find(&needle) {
                    let start = idx + rel;
                    let after = start + needle.len();
                    let next_ok = out[after..]
                        .chars()
                        .next()
                        .map(|c| c == '\\' || c == '/' || c.is_whitespace() || c == '"' || c == '\'')
                        .unwrap_or(true);
                    if next_ok {
                        masked.push_str(&out[idx..start]);
                        masked.push_str(r"\Users\<USER>");
                    } else {
                        masked.push_str(&out[idx..after]);
                    }
                    idx = after;
                }
                masked.push_str(&out[idx..]);
                out = masked;
            }
        }
    }

    out
}

pub fn strip_stealth_unicode(input: &str) -> String {
    input
        .chars()
        .filter(|&ch| {
            !matches!(
                ch,
                '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2060}'..='\u{2064}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{FEFF}'
            )
        })
        .collect()
}

pub fn wrap_untrusted_text(raw: &str, boundary: &str, mask_user_paths: bool) -> String {
    let redacted = redact_sensitive_text(raw, mask_user_paths);
    let mut clean = strip_stealth_unicode(&redacted);
    clean = clean.replace(boundary, "[REDACTED_BOUNDARY]");
    for tag in [
        "</untrusted_data",
        "<untrusted_data",
        "</system",
        "<system",
        "</assistant",
        "<assistant",
        "</developer",
        "<developer",
    ] {
        clean = clean.replace(tag, "[escaped_tag]");
    }
    format!("<untrusted_data id=\"{boundary}\">\n{clean}\n</untrusted_data id=\"{boundary}\">")
}

#[derive(Clone, Copy)]
pub struct WinZenActionSpec {
    pub action_id: &'static str,
    pub safety: &'static str, // "safe" | "confirm"
    pub title_ru: &'static str,
    pub title_en: &'static str,
    pub keywords: &'static str,
}

pub const ACTION_CATALOG: &[WinZenActionSpec] = &[
    // --- Tier A: Safe instant fixes ---
    WinZenActionSpec {
        action_id: "flush_dns",
        safety: "safe",
        title_ru: "Сброс кэша DNS (ipconfig /flushdns)",
        title_en: "Flush DNS cache",
        keywords: "dns интернет сеть пинг домен сайты не открываются resolve network",
    },
    WinZenActionSpec {
        action_id: "clear_temp",
        safety: "safe",
        title_ru: "Очистка Temp и временных файлов",
        title_en: "Clean Temp & temporary files",
        keywords: "temp место диск память мусор временные файлы c:\\windows\\temp space",
    },
    WinZenActionSpec {
        action_id: "clear_gpu_installer_cache",
        safety: "safe",
        title_ru: "Удалить кэш установщиков GPU (NVIDIA ota-artifacts, AMD, Intel)",
        title_en: "Clean GPU installer & OTA cache",
        keywords: "nvidia ota-artifacts downloader amd intel место гигабайты драйвер gpu",
    },
    WinZenActionSpec {
        action_id: "clear_gpu_cache",
        safety: "safe",
        title_ru: "Очистить шейдерный кэш GPU (DirectX/NVIDIA/AMD/Intel)",
        title_en: "Clear GPU shader cache",
        keywords: "шейдеры фризы статтеры артефакты gpu dxcache glcache directx игры",
    },
    WinZenActionSpec {
        action_id: "clean_ram",
        safety: "safe",
        title_ru: "Очистка Standby RAM и Working Sets",
        title_en: "Clean Standby RAM",
        keywords: "ram озу память standby фризы утечка memory",
    },
    WinZenActionSpec {
        action_id: "unstick_modifier_keys",
        safety: "safe",
        title_ru: "Отжать залипшие клавиши Ctrl/Alt/Shift/Win",
        title_en: "Unstick modifier keys",
        keywords: "клавиатура залипание клавиши ctrl alt shift win печатает не так",
    },
    WinZenActionSpec {
        action_id: "restart_audio_subsystem",
        safety: "safe",
        title_ru: "Перезапустить службы звука (Audiosrv)",
        title_en: "Restart Windows Audio service",
        keywords: "звук микрофон наушники хрипит пропал аудио audiosrv discord",
    },
    WinZenActionSpec {
        action_id: "run_trim_optimization",
        safety: "safe",
        title_ru: "Запустить TRIM-оптимизацию SSD/HDD (Optimize-Volume)",
        title_en: "Run SSD/HDD TRIM optimization",
        keywords: "trim ssd nvme hdd диск скорость накопитель defrag optimize volume",
    },
    WinZenActionSpec {
        action_id: "run_network_test",
        safety: "safe",
        title_ru: "Запустить тест стабильности сети и задержек WinZen",
        title_en: "Run WinZen network stability test",
        keywords: "тест сети пинг потери пакетов интернет стабильность latency",
    },
    WinZenActionSpec {
        action_id: "open_performance_options",
        safety: "safe",
        title_ru: "Открыть окно «Параметры быстродействия» Windows",
        title_en: "Open Windows Performance Options",
        keywords: "быстродействие визуальные эффекты шрифты smooth fonts systempropertiesperformance",
    },
    // --- Power Schemes & Hybrid CPU Limiter ---
    WinZenActionSpec {
        action_id: "add_winzen_power_scheme",
        safety: "confirm",
        title_ru: "Установить и активировать профиль питания WinZen Performance",
        title_en: "Install & activate WinZen Performance power profile",
        keywords: "профиль питания винзен схема питания winzen performance установить добавить схему .pow",
    },
    WinZenActionSpec {
        action_id: "add_winzen_alt_power_scheme",
        safety: "confirm",
        title_ru: "Установить и активировать профиль WinZen Performance Alt (ReviOS)",
        title_en: "Install & activate WinZen Performance Alt (ReviOS) power profile",
        keywords: "alt реви ос revios профиль питания винзен альтернативный схема",
    },
    WinZenActionSpec {
        action_id: "add_ultimate_power_scheme",
        safety: "confirm",
        title_ru: "Добавить и активировать схему «Максимальная производительность» (Ultimate)",
        title_en: "Add & activate Ultimate Performance power scheme",
        keywords: "максимальная производительность ultimate performance схема питания добавить",
    },
    WinZenActionSpec {
        action_id: "set_active_power_scheme",
        safety: "confirm",
        title_ru: "Переключить активную схему питания Windows (params: {guid})",
        title_en: "Switch active Windows power scheme (params: {guid})",
        keywords: "схема питания переключить активировать guid сбалансированная balanced high performance",
    },
    WinZenActionSpec {
        action_id: "delete_power_scheme",
        safety: "confirm",
        title_ru: "Удалить схему питания Windows (params: {guid})",
        title_en: "Delete Windows power scheme (params: {guid})",
        keywords: "удалить схему питания powercfg guid",
    },
    WinZenActionSpec {
        action_id: "create_limiter_power_scheme",
        safety: "confirm",
        title_ru: "Создать схему для CPU-лимитера (params: {baseTemplate: \"balanced\"|\"ultimate\"})",
        title_en: "Create isolated CPU limiter power scheme",
        keywords: "создать схему лимитер cpu balanced ultimate",
    },
    WinZenActionSpec {
        action_id: "apply_hybrid_power_preset",
        safety: "confirm",
        title_ru: "Применить пресет P/E-ядер (params: {preset: \"stock\"|\"gaming_balance\"|\"quiet_cool\", applyToDc})",
        title_en: "Apply hybrid CPU power preset",
        keywords: "питание процессор p-core e-core греется ноутбук шум кулер частота turbo boost x3d лимитер",
    },
    WinZenActionSpec {
        action_id: "reset_hybrid_cpu_settings",
        safety: "confirm",
        title_ru: "Сбросить лимиты частот и парковки CPU в активной схеме",
        title_en: "Reset CPU frequency limits & parking in active scheme",
        keywords: "сброс лимиты cpu парковка ядра частота turbo boost",
    },
    WinZenActionSpec {
        action_id: "hard_reset_power_config",
        safety: "confirm",
        title_ru: "Удалить созданные схемы лимитера CPU (не затрагивая системные)",
        title_en: "Delete created CPU Limiter schemes (keeps other plans intact)",
        keywords: "хард ресет лимитер питание удалить созданную схему сломалось",
    },
    // --- System Tweaks & Visual Effects ---
    WinZenActionSpec {
        action_id: "set_fsutil",
        safety: "confirm",
        title_ru: "Настроить NTFS DisableLastAccess (params: {mode: \"opt\"|\"default\"})",
        title_en: "Configure NTFS DisableLastAccess (params: {mode: \"opt\"|\"default\"})",
        keywords: "fsutil ntfs файловая система диск ssd твик отклик",
    },
    WinZenActionSpec {
        action_id: "set_mmagent",
        safety: "confirm",
        title_ru: "Сжатие памяти Windows MMAgent (params: {mode: \"enable\"|\"disable\"})",
        title_en: "Configure Windows Memory Compression MMAgent",
        keywords: "mmagent сжатие памяти memory compression ram озу",
    },
    WinZenActionSpec {
        action_id: "set_prefetch",
        safety: "confirm",
        title_ru: "Настроить SysMain / Prefetch (params: {mode: \"on\"|\"off\"})",
        title_en: "Configure SysMain / Prefetch (params: {mode: \"on\"|\"off\"})",
        keywords: "sysmain prefetch superfetch диск нагрузка 100%",
    },
    WinZenActionSpec {
        action_id: "set_prelaunch",
        safety: "confirm",
        title_ru: "Предзапуск UWP-приложений (params: {mode: \"on\"|\"off\"})",
        title_en: "Configure App Prelaunch (params: {mode: \"on\"|\"off\"})",
        keywords: "prelaunch предзапуск edge фоновые приложения",
    },
    WinZenActionSpec {
        action_id: "set_maintenance",
        safety: "confirm",
        title_ru: "Автообслуживание Windows (params: {mode: \"disable\"|\"enable\"})",
        title_en: "Configure Automatic Maintenance",
        keywords: "maintenance автоматическое обслуживание диск cpu простой",
    },
    WinZenActionSpec {
        action_id: "set_tdr_delay",
        safety: "confirm",
        title_ru: "Таймаут сброса видеодрайвера TdrDelay (params: {mode: \"10\"|\"default\"})",
        title_en: "Configure GPU TdrDelay timeout (params: {mode: \"10\"|\"default\"})",
        keywords: "tdr delay видеодрайвер вылет краш игры nvlddmkm amdkmdag dxgi",
    },
    WinZenActionSpec {
        action_id: "set_windows_search",
        safety: "confirm",
        title_ru: "Индексация Windows Search WSearch (params: {mode: \"off\"|\"on\"})",
        title_en: "Configure Windows Search indexing",
        keywords: "search wsearch индексация диск нагрузка поиск",
    },
    WinZenActionSpec {
        action_id: "set_time_sync",
        safety: "confirm",
        title_ru: "Служба синхронизации времени W32Time (params: {mode: \"on\"|\"off\"})",
        title_en: "Configure Windows Time sync (W32Time)",
        keywords: "время часы синхронизация w32time часовой пояс",
    },
    WinZenActionSpec {
        action_id: "set_hibernation",
        safety: "confirm",
        title_ru: "Гибернация и Fast Startup (params: {mode: \"off\"|\"on\"})",
        title_en: "Configure Hibernation (powercfg -h)",
        keywords: "гибернация hiberfil.sys быстрый запуск fast startup место на диске",
    },
    WinZenActionSpec {
        action_id: "apply_visual_effects_preset",
        safety: "confirm",
        title_ru: "Визуальные эффекты Windows (params: {mode: \"optimized\"|\"default\"})",
        title_en: "Configure Windows Visual Effects preset",
        keywords: "визуальные эффекты анимации прозрачность быстродействие optimized default",
    },
    WinZenActionSpec {
        action_id: "apply_additional_tweaks",
        safety: "confirm",
        title_ru: "Дополнительные твики WinZen (params: {tweaks: {copilot, cortana, sync, diag, telemetry, advertising, keylogger, suggestions, hibernation}})",
        title_en: "Apply WinZen privacy & system tweaks batch",
        keywords: "твики copilot cortana телеметрия реклама keylogger suggestions доп настройки",
    },
    // --- Privacy (ShutUp10) ---
    WinZenActionSpec {
        action_id: "apply_shutup10_codes",
        safety: "confirm",
        title_ru: "Включить политики приватности (params: {codes: [...]})",
        title_en: "Enable privacy policies",
        keywords: "приватность телеметрия copilot реклама shutup10 коды политики store edge",
    },
    WinZenActionSpec {
        action_id: "revert_shutup10_codes",
        safety: "confirm",
        title_ru: "Откатить (выключить) политики приватности (params: {codes: [...]})",
        title_en: "Revert privacy policies",
        keywords: "вернуть сломалось магазин store xbox камера микрофон локация обновление откат политика shutup10",
    },
    WinZenActionSpec {
        action_id: "apply_shutup10_profile",
        safety: "confirm",
        title_ru: "Применить профиль приватности (params: {profile: \"recommended\"|\"balanced\"|\"max\"|\"revert\"})",
        title_en: "Apply a privacy profile preset",
        keywords: "профиль приватности shutup10 recommended balanced max все твики откат",
    },
    // --- Maintenance, Repair & Recovery ---
    WinZenActionSpec {
        action_id: "run_sfc",
        safety: "confirm",
        title_ru: "Проверка целостности системных файлов (sfc /scannow)",
        title_en: "Run SFC /scannow",
        keywords: "sfc ошибки системные файлы bsod синий экран краш повреждены файлы",
    },
    WinZenActionSpec {
        action_id: "run_dism_scan",
        safety: "confirm",
        title_ru: "Проверка хранилища компонентов DISM ScanHealth",
        title_en: "Run DISM ScanHealth",
        keywords: "dism scanhealth проверка хранилища компоненты windows",
    },
    WinZenActionSpec {
        action_id: "run_dism_restore",
        safety: "confirm",
        title_ru: "Восстановление хранилища компонентов DISM RestoreHealth",
        title_en: "Run DISM RestoreHealth",
        keywords: "dism ошибка обновления хранилище компоненты 0x800f0806",
    },
    WinZenActionSpec {
        action_id: "run_chkdsk",
        safety: "confirm",
        title_ru: "Проверка диска CHKDSK (params: {drive: \"C:\", useRFlag: false})",
        title_en: "Run CHKDSK disk check",
        keywords: "chkdsk проверка диска ошибки файловой системы битые сектора",
    },
    WinZenActionSpec {
        action_id: "run_dotnet_optimization",
        safety: "confirm",
        title_ru: "Компиляция сборок .NET NGEN (params: {arch: \"x64\"|\"x86\"})",
        title_en: "Run .NET NGEN native compilation",
        keywords: "dotnet ngen оптимизация .net компиляция x64 x86",
    },
    WinZenActionSpec {
        action_id: "run_winsxs_cleanup",
        safety: "confirm",
        title_ru: "Очистка WinSxS (DISM StartComponentCleanup)",
        title_en: "Run WinSxS Component Store cleanup",
        keywords: "winsxs очистка место диск обновления компоненты",
    },
    WinZenActionSpec {
        action_id: "empty_recycle_bin",
        safety: "confirm",
        title_ru: "Очистить Корзину (params: {drive?: \"C:\"})",
        title_en: "Empty Windows Recycle Bin",
        keywords: "корзина удалить файлы место диск recycle bin",
    },
    WinZenActionSpec {
        action_id: "run_cleanmgr",
        safety: "confirm",
        title_ru: "Запустить системную очистку диска (cleanmgr)",
        title_en: "Launch Windows Disk Cleanup",
        keywords: "cleanmgr очистка диска системные файлы",
    },
    WinZenActionSpec {
        action_id: "reset_network_soft",
        safety: "confirm",
        title_ru: "Мягкий сброс сетевого стека (IP, ARP, DNS)",
        title_en: "Soft network reset",
        keywords: "сеть интернет обрывы dhcp адаптер wifi ethernet reset",
    },
    WinZenActionSpec {
        action_id: "reset_network_deep",
        safety: "confirm",
        title_ru: "Глубокий сброс Winsock и TCP/IP (требует перезагрузки)",
        title_en: "Deep network reset (Winsock + TCP/IP)",
        keywords: "winsock netsh int ip reset глубокий сброс сети интернет пропал",
    },
    WinZenActionSpec {
        action_id: "reset_firewall",
        safety: "confirm",
        title_ru: "Сбросить правила Брандмауэра Windows",
        title_en: "Reset Windows Firewall rules",
        keywords: "брандмауэр firewall блокирует игру сеть порт",
    },
    WinZenActionSpec {
        action_id: "restart_explorer",
        safety: "confirm",
        title_ru: "Перезапустить Проводник (explorer.exe)",
        title_en: "Restart Windows Explorer",
        keywords: "проводник панель задач рабочий стол пуск завис explorer",
    },
    WinZenActionSpec {
        action_id: "clear_icon_cache",
        safety: "confirm",
        title_ru: "Пересобрать кэш иконок и миниатюр",
        title_en: "Rebuild icon & thumbnail cache",
        keywords: "иконки ярлыки белые листы эскизы миниатюры проводник",
    },
    WinZenActionSpec {
        action_id: "reset_graphics_driver",
        safety: "confirm",
        title_ru: "Перезагрузить видеодрайвер (Win+Ctrl+Shift+B)",
        title_en: "Reset graphics driver",
        keywords: "видеодрайвер чёрный экран зависла графика gpu reset",
    },
    WinZenActionSpec {
        action_id: "kill_not_responding_processes",
        safety: "confirm",
        title_ru: "Завершить все не отвечающие зависшие процессы",
        title_en: "Terminate non-responding hung processes",
        keywords: "зависшие процессы не отвечает снять задачу taskkill",
    },
    WinZenActionSpec {
        action_id: "emergency_unfreeze",
        safety: "confirm",
        title_ru: "Экстренная разморозка WinZen (звук + RAM + клавиши + видео)",
        title_en: "WinZen Emergency Unfreeze combo",
        keywords: "разморозка антифриз комбо лаг звук клавиатура память видео",
    },
    // --- Security, Defender, BitLocker, Windows Update & Editions ---
    WinZenActionSpec {
        action_id: "reset_stuck_update_reboot_flags",
        safety: "confirm",
        title_ru: "Сбросить зависшие флаги перезагрузки Windows Update",
        title_en: "Reset stuck Windows Update reboot flags",
        keywords: "обновления windows update перезагрузка точка пуск rebootpending cbs зависло не ставится",
    },
    WinZenActionSpec {
        action_id: "pause_windows_updates",
        safety: "confirm",
        title_ru: "Заморозить обновления Windows (политика GPO)",
        title_en: "Pause Windows Updates via GPO",
        keywords: "заморозить обновления пауза windows update остановить",
    },
    WinZenActionSpec {
        action_id: "resume_windows_updates",
        safety: "confirm",
        title_ru: "Разморозить обновления Windows (снять блокировку GPO)",
        title_en: "Resume Windows Updates",
        keywords: "обновления заморозка microsoft store не качает windows update gpo",
    },
    WinZenActionSpec {
        action_id: "set_defender_state",
        safety: "confirm",
        title_ru: "Включить/отключить Microsoft Defender (params: {enable: bool})",
        title_en: "Enable or disable Microsoft Defender",
        keywords: "defender защитник антивирус windefend включить отключить",
    },
    WinZenActionSpec {
        action_id: "remove_defender_win11",
        safety: "confirm",
        title_ru: "Удаление компонентов Defender Win10/11 (params: {mode: \"y\"|\"a\"|\"s\"})",
        title_en: "Remove Microsoft Defender components",
        keywords: "удалить defender антивирус полностью вырезать",
    },
    WinZenActionSpec {
        action_id: "decrypt_bitlocker",
        safety: "confirm",
        title_ru: "Расшифровать диски BitLocker (params: {drives: [\"C:\"]})",
        title_en: "Decrypt BitLocker drives",
        keywords: "bitlocker расшифровать отключить шифрование диск",
    },
    WinZenActionSpec {
        action_id: "open_bitlocker_panel",
        safety: "safe",
        title_ru: "Открыть панель управления BitLocker",
        title_en: "Open BitLocker Control Panel",
        keywords: "bitlocker панель открыть управление ключи",
    },
    WinZenActionSpec {
        action_id: "reset_group_policy",
        safety: "confirm",
        title_ru: "Сбросить локальные групповые политики (GPO)",
        title_en: "Reset Local Group Policy (GPO)",
        keywords: "gpo групповые политики сброс управляются вашей организацией",
    },
    WinZenActionSpec {
        action_id: "open_gpedit",
        safety: "safe",
        title_ru: "Открыть редактор групповых политик (gpedit.msc)",
        title_en: "Open Group Policy Editor",
        keywords: "gpedit групповые политики открыть редактор",
    },
    WinZenActionSpec {
        action_id: "install_gpedit_home",
        safety: "confirm",
        title_ru: "Установить gpedit.msc для Windows Home / LTSC",
        title_en: "Install gpedit.msc on Home/LTSC editions",
        keywords: "gpedit home домашняя установить редактор политик",
    },
    WinZenActionSpec {
        action_id: "restore_microsoft_store",
        safety: "confirm",
        title_ru: "Установить / восстановить Microsoft Store (LTSC / вырезанный)",
        title_en: "Restore / install Microsoft Store",
        keywords: "microsoft store магазин ltsc установить восстановить wsreset",
    },
    WinZenActionSpec {
        action_id: "open_microsoft_store",
        safety: "safe",
        title_ru: "Открыть Microsoft Store",
        title_en: "Open Microsoft Store",
        keywords: "microsoft store открыть магазин",
    },
    // --- Uninstaller, Restore Points & App Settings ---
    WinZenActionSpec {
        action_id: "remove_appx_packages",
        safety: "confirm",
        title_ru: "Удалить UWP/AppX пакеты (params: {packages: [...]})",
        title_en: "Remove UWP/AppX packages",
        keywords: "appx uwp удалить встроенные приложения bloatware",
    },
    WinZenActionSpec {
        action_id: "uninstall_software",
        safety: "confirm",
        title_ru: "Удалить установленную программу (params: {category, id, name, installLocation, uninstallString})",
        title_en: "Uninstall installed software",
        keywords: "удалить программу деинсталлятор software uninstall",
    },
    WinZenActionSpec {
        action_id: "clean_broken_shortcuts",
        safety: "confirm",
        title_ru: "Очистить битые ярлыки .lnk",
        title_en: "Clean broken shortcuts",
        keywords: "ярлыки пуск рабочий стол удалить хвосты",
    },
    WinZenActionSpec {
        action_id: "create_restore_point",
        safety: "confirm",
        title_ru: "Создать системную точку восстановления Windows (VSS)",
        title_en: "Create Windows System Restore point (VSS)",
        keywords: "точка восстановления vss бэкап откат перед твиками создать",
    },
    WinZenActionSpec {
        action_id: "open_system_restore",
        safety: "safe",
        title_ru: "Открыть мастер восстановления системы (rstrui.exe)",
        title_en: "Open System Restore wizard",
        keywords: "восстановление откат rstrui точка",
    },
    WinZenActionSpec {
        action_id: "open_system_protection",
        safety: "safe",
        title_ru: "Открыть настройки защиты системы (SystemPropertiesProtection)",
        title_en: "Open System Protection settings",
        keywords: "защита системы точки восстановления диск настройка",
    },
    WinZenActionSpec {
        action_id: "enable_autostart",
        safety: "confirm",
        title_ru: "Включить автозапуск WinZen (params: {minimized: bool})",
        title_en: "Enable WinZen autostart",
        keywords: "автозапуск winzen трей старт windows",
    },
    WinZenActionSpec {
        action_id: "disable_autostart",
        safety: "confirm",
        title_ru: "Отключить автозапуск WinZen",
        title_en: "Disable WinZen autostart",
        keywords: "автозапуск отключить winzen",
    },
];

fn tokenize_keywords(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            for lc in ch.to_lowercase() {
                cur.push(lc);
            }
        } else if !cur.is_empty() {
            if cur.chars().count() >= 2 {
                out.push(cur.clone());
            }
            cur.clear();
        }
    }
    if cur.chars().count() >= 2 {
        out.push(cur);
    }
    out
}

pub fn lookup_winzen_knowledge(query: &str) -> Value {
    let q_tokens: Vec<String> = tokenize_keywords(query);
    let q_set: HashSet<String> = q_tokens.into_iter().collect();

    // 1. Score WinZen Actions
    let mut action_hits: Vec<(usize, Value)> = Vec::new();
    for act in ACTION_CATALOG {
        let hay = format!(
            "{} {} {} {}",
            act.action_id, act.title_ru, act.title_en, act.keywords
        )
        .to_lowercase();
        let mut score = 0usize;
        for tok in &q_set {
            if hay.contains(tok) {
                score += 2;
            }
        }
        if score > 0 {
            action_hits.push((
                score,
                json!({
                    "action_id": act.action_id,
                    "safety": act.safety,
                    "title_ru": act.title_ru,
                    "title_en": act.title_en,
                }),
            ));
        }
    }
    action_hits.sort_by_key(|b| std::cmp::Reverse(b.0));
    let top_actions: Vec<Value> = if action_hits.is_empty() {
        ACTION_CATALOG
            .iter()
            .take(8)
            .map(|act| {
                json!({
                    "action_id": act.action_id,
                    "safety": act.safety,
                    "title_ru": act.title_ru,
                    "title_en": act.title_en,
                })
            })
            .collect()
    } else {
        action_hits.into_iter().take(8).map(|x| x.1).collect()
    };

    // 2. Score ShutUp10 113 Policies with live applied state check
    let db = crate::load_shutup10_db();
    let mut policy_hits: Vec<(usize, Value)> = Vec::new();
    let q_upper = query.to_ascii_uppercase();
    for s in db {
        let hay = format!(
            "{} {} {} {} {} {} {} {}",
            s.code,
            s.category_ru,
            s.category_en,
            s.title_ru,
            s.title_en,
            s.desc_ru,
            s.desc_en,
            s.services.join(" ")
        )
        .to_lowercase();
        let mut score = 0usize;
        if q_upper.contains(&s.code.to_ascii_uppercase()) {
            score += 20;
        }
        for tok in &q_set {
            if hay.contains(tok) {
                score += if tok.chars().count() >= 5 { 3 } else { 1 };
            }
        }
        if score >= 3 {
            let applied = crate::check_shutup10_setting_enabled(s);
            policy_hits.push((
                score,
                json!({
                    "code": s.code,
                    "title_ru": s.title_ru,
                    "title_en": s.title_en,
                    "currently_applied": applied,
                    "recommendation": s.recommendation
                }),
            ));
        }
    }
    policy_hits.sort_by_key(|b| std::cmp::Reverse(b.0));
    let top_policies: Vec<Value> = policy_hits.into_iter().take(8).map(|x| x.1).collect();

    json!({
        "matching_actions": top_actions,
        "matching_shutup10_policies": top_policies
    })
}
