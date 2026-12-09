use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use winreg::enums::*;
use winreg::RegKey;

pub const SUB_PROCESSOR_GUID: &str = "54533251-82be-4824-96c1-47b60b740d00";
pub const BALANCED_SCHEME_GUID: &str = "381b4222-f694-41f0-9685-ff5bb260df2e";
pub const HIGH_PERF_SCHEME_GUID: &str = "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c";
pub const ULTIMATE_TEMPLATE_GUID: &str = "e9a42b02-d5df-448d-aa00-03f14749eb61";
pub const WINZEN_LIMITER_BALANCED_GUID: &str = "e4c1c6a2-4b3e-4f2d-9a6b-3d8f1c2e5a81";
pub const WINZEN_LIMITER_ULTIMATE_GUID: &str = "e4c1c6a2-4b3e-4f2d-9a6b-3d8f1c2e5a82";

// Processor power setting GUIDs across Efficiency Classes 0, 1, 2
pub const GUID_PROCFREQMAX_0: &str = "75b0ae3f-bce0-45a7-8c89-c9611c25e100";
pub const GUID_PROCFREQMAX_1: &str = "75b0ae3f-bce0-45a7-8c89-c9611c25e101";
pub const GUID_PROCFREQMAX_2: &str = "75b0ae3f-bce0-45a7-8c89-c9611c25e102";

pub const GUID_PROCTHROTTLEMAX_0: &str = "bc5038f7-23e0-4960-96da-33abaf5935ec";
pub const GUID_PROCTHROTTLEMAX_1: &str = "bc5038f7-23e0-4960-96da-33abaf5935ed";
pub const GUID_PROCTHROTTLEMAX_2: &str = "bc5038f7-23e0-4960-96da-33abaf5935ee";

pub const GUID_PROCTHROTTLEMIN_0: &str = "893dee8e-2bef-41e0-89c6-b55d0929964c";
pub const GUID_PROCTHROTTLEMIN_1: &str = "893dee8e-2bef-41e0-89c6-b55d0929964d";
pub const GUID_PROCTHROTTLEMIN_2: &str = "893dee8e-2bef-41e0-89c6-b55d0929964e";

pub const GUID_CPMINCORES_0: &str = "0cc5b647-c1df-4637-891a-dec35c318583";
pub const GUID_CPMINCORES_1: &str = "0cc5b647-c1df-4637-891a-dec35c318584";

pub const GUID_PERFEPP_0: &str = "36687f9e-e3a5-4dbf-b1dc-15eb381c6863";
pub const GUID_PERFEPP_1: &str = "36687f9e-e3a5-4dbf-b1dc-15eb381c6864";
pub const GUID_PERFEPP_2: &str = "36687f9e-e3a5-4dbf-b1dc-15eb381c6865";

pub const GUID_PERFBOOSTMODE: &str = "be337238-0d82-4146-a960-4f3749d470c7";
pub const GUID_HETEROPOLICY: &str = "7f2f5cfa-f10c-4823-b5e1-e93ae85f46b5";
pub const GUID_SCHEDPOLICY: &str = "93b8b6dc-0698-4d1c-9ee4-0644e900c85d";
pub const GUID_SHORTSCHEDPOLICY: &str = "bae08b81-2d5e-4688-ad6a-13243356654b";

#[link(name = "kernel32")]
extern "system" {
    fn GetLogicalProcessorInformationEx(
        relationship_type: u32,
        buffer: *mut u8,
        returned_length: *mut u32,
    ) -> i32;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoreClassInfo {
    pub efficiency_class: u8,
    pub role: String, // "p_core" | "e_core" | "lp_e_core" | "standard"
    pub physical_cores: u32,
    pub logical_threads: u32,
    pub has_parking: bool,
    pub freq_guid: String,
    pub throttle_max_guid: String,
    pub throttle_min_guid: String,
    pub min_cores_guid: Option<String>,
    pub epp_guid: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CpuTopologyInfo {
    pub cpu_name: String,
    pub base_mhz: u32,
    pub class_count: usize,
    pub is_hybrid: bool,
    pub is_amd: bool,
    pub amd_dual_ccd_x3d: bool,
    pub total_physical_cores: u32,
    pub total_logical_threads: u32,
    pub classes: Vec<CoreClassInfo>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AcDcPair {
    pub ac: u32,
    pub dc: u32,
    pub present: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassPowerValues {
    pub efficiency_class: u8,
    pub freq_max: AcDcPair,
    pub throttle_max: AcDcPair,
    pub throttle_min: AcDcPair,
    pub min_cores: AcDcPair,
    pub epp: AcDcPair,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchedulerPowerValues {
    pub boost_mode: AcDcPair,
    pub hetero_policy: AcDcPair,
    pub sched_policy: AcDcPair,
    pub short_sched_policy: AcDcPair,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HybridPowerState {
    pub topology: CpuTopologyInfo,
    pub target_scheme_guid: String,
    pub target_scheme_name: String,
    pub active_scheme_guid: String,
    pub has_limiter_scheme: bool,
    pub target_is_limiter_scheme: bool,
    pub created_limiter_guids: Vec<String>,
    pub has_baseline: bool,
    pub class_values: Vec<ClassPowerValues>,
    pub scheduler: SchedulerPowerValues,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassPowerPatch {
    pub efficiency_class: u8,
    pub freq_max_mhz: u32,
    pub min_cores_pct: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyHybridPowerRequest {
    pub scheme_guid: Option<String>,
    pub target_mode: String, // "ac" | "dc" | "both"
    pub classes: Vec<ClassPowerPatch>,
    pub boost_mode: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HybridPowerBaseline {
    scheme_guid: String,
    class_values: Vec<ClassPowerValues>,
    scheduler: SchedulerPowerValues,
}

fn hex_val_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"0x([0-9a-fA-F]{1,8})").expect("valid hex regex"))
}

fn powercfg_path() -> PathBuf {
    PathBuf::from(crate::system_root())
        .join("System32")
        .join("powercfg.exe")
}

fn run_powercfg(args: &[&str]) -> Result<String, String> {
    let output = Command::new(powercfg_path())
        .args(args)
        .creation_flags(crate::CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Failed to start powercfg: {}", e))?;
    let stdout = crate::decode_oem_bytes(&output.stdout);
    let stderr = crate::decode_oem_bytes(&output.stderr);
    if !output.status.success() {
        let code = output.status.code().unwrap_or(-1);
        let detail = if !stderr.trim().is_empty() {
            stderr.trim()
        } else {
            stdout.trim()
        };
        return Err(format!("powercfg exited with {}: {}", code, detail));
    }
    Ok(stdout)
}

fn guids_for_class(
    eff_class: u8,
) -> (
    &'static str,
    &'static str,
    &'static str,
    Option<&'static str>,
    &'static str,
) {
    match eff_class {
        0 => (
            GUID_PROCFREQMAX_0,
            GUID_PROCTHROTTLEMAX_0,
            GUID_PROCTHROTTLEMIN_0,
            Some(GUID_CPMINCORES_0),
            GUID_PERFEPP_0,
        ),
        1 => (
            GUID_PROCFREQMAX_1,
            GUID_PROCTHROTTLEMAX_1,
            GUID_PROCTHROTTLEMIN_1,
            Some(GUID_CPMINCORES_1),
            GUID_PERFEPP_1,
        ),
        _ => (
            GUID_PROCFREQMAX_2,
            GUID_PROCTHROTTLEMAX_2,
            GUID_PROCTHROTTLEMIN_2,
            None,
            GUID_PERFEPP_2,
        ),
    }
}

fn read_cpu_registry_info() -> (String, u32) {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let Ok(key) = hklm.open_subkey(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0") else {
        return ("Unknown CPU".to_string(), 3000);
    };
    let name: String = key
        .get_value::<String, _>("ProcessorNameString")
        .unwrap_or_else(|_| "Unknown CPU".to_string())
        .trim()
        .to_string();
    let mhz: u32 = key.get_value::<u32, _>("~MHz").unwrap_or(3000).max(800);
    (name, mhz)
}

fn parse_processor_relationship_buffer(buf: &[u8]) -> Vec<(u8, u32, u32)> {
    // Accumulates (efficiency_class -> (physical_cores, logical_threads))
    let mut map: BTreeMap<u8, (u32, u32)> = BTreeMap::new();
    let mut offset = 0usize;
    let group_affinity_size = std::mem::size_of::<usize>() + 8; // Mask (usize) + Group (u16) + Reserved[3] (6B)

    while offset + 32 <= buf.len() {
        let relationship = u32::from_le_bytes([
            buf[offset],
            buf[offset + 1],
            buf[offset + 2],
            buf[offset + 3],
        ]);
        let size = u32::from_le_bytes([
            buf[offset + 4],
            buf[offset + 5],
            buf[offset + 6],
            buf[offset + 7],
        ]) as usize;

        if size < 32 || offset + size > buf.len() {
            break;
        }

        // RelationProcessorCore == 0
        if relationship == 0 {
            let eff_class = buf[offset + 9];
            let group_count = u16::from_le_bytes([buf[offset + 30], buf[offset + 31]]) as usize;
            let mut threads = 0u32;
            let masks_start = offset + 32;
            let masks_end = offset + size;

            for g in 0..group_count {
                let entry_start = masks_start + g * group_affinity_size;
                let mask_size = std::mem::size_of::<usize>();
                if entry_start + mask_size > masks_end {
                    break;
                }
                let mut mask_val = 0u64;
                for i in 0..mask_size {
                    mask_val |= (buf[entry_start + i] as u64) << (i * 8);
                }
                threads += mask_val.count_ones();
            }
            if threads == 0 {
                // LTP_PC_SMT == 1 means 2 threads on standard x86 cores if mask missing
                threads = if (buf[offset + 8] & 1) != 0 { 2 } else { 1 };
            }

            let entry = map.entry(eff_class).or_insert((0, 0));
            entry.0 += 1;
            entry.1 += threads;
        }

        offset += size;
    }

    map.into_iter()
        .map(|(cls, (phys, log))| (cls, phys, log))
        .collect()
}

pub fn detect_cpu_topology() -> CpuTopologyInfo {
    let (cpu_name, base_mhz) = read_cpu_registry_info();
    let is_amd = cpu_name.to_ascii_lowercase().contains("amd")
        || cpu_name.to_ascii_lowercase().contains("ryzen")
        || cpu_name.to_ascii_lowercase().contains("epyc")
        || cpu_name.to_ascii_lowercase().contains("threadripper");

    let mut len: u32 = 0;
    unsafe {
        GetLogicalProcessorInformationEx(0, std::ptr::null_mut(), &mut len);
    }

    let raw_classes = if len >= 32 {
        let mut buf = vec![0u8; len as usize];
        let mut actual_len = len;
        let ok = unsafe {
            GetLogicalProcessorInformationEx(0, buf.as_mut_ptr(), &mut actual_len)
        };
        if ok != 0 {
            let valid_len = (actual_len as usize).min(buf.len());
            parse_processor_relationship_buffer(&buf[..valid_len])
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    build_topology_from_raw(cpu_name, base_mhz, is_amd, raw_classes)
}

fn build_topology_from_raw(
    cpu_name: String,
    base_mhz: u32,
    is_amd: bool,
    mut raw_classes: Vec<(u8, u32, u32)>,
) -> CpuTopologyInfo {
    if raw_classes.is_empty() {
        let logical = std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(4);
        raw_classes.push((0, (logical / 2).max(1), logical));
    }

    // Sort highest performance class first (e.g. Class 2 -> Class 1 -> Class 0)
    raw_classes.sort_by_key(|b| std::cmp::Reverse(b.0));
    // Collapse >3 classes if exotic silicon ever appears, capping GUID indices at 0..=2
    let mut normalized: Vec<(u8, u32, u32)> = Vec::new();
    for (cls, phys, log) in raw_classes {
        let clamped_cls = cls.min(2);
        if let Some(existing) = normalized.iter_mut().find(|x| x.0 == clamped_cls) {
            existing.1 += phys;
            existing.2 += log;
        } else {
            normalized.push((clamped_cls, phys, log));
        }
    }
    normalized.sort_by_key(|b| std::cmp::Reverse(b.0));

    let class_count = normalized.len();
    let is_hybrid = class_count >= 2;

    let mut total_physical_cores = 0u32;
    let mut total_logical_threads = 0u32;
    let mut classes = Vec::with_capacity(class_count);

    for (idx, (eff_class, phys, log)) in normalized.iter().enumerate() {
        total_physical_cores += *phys;
        total_logical_threads += *log;

        let role = if class_count <= 1 {
            "standard"
        } else if idx == 0 {
            "p_core"
        } else if class_count >= 3 && idx == class_count - 1 {
            "lp_e_core"
        } else {
            "e_core"
        };

        let (freq_g, tmax_g, tmin_g, minc_g, epp_g) = guids_for_class(*eff_class);
        classes.push(CoreClassInfo {
            efficiency_class: *eff_class,
            role: role.to_string(),
            physical_cores: *phys,
            logical_threads: *log,
            has_parking: minc_g.is_some(),
            freq_guid: freq_g.to_string(),
            throttle_max_guid: tmax_g.to_string(),
            throttle_min_guid: tmin_g.to_string(),
            min_cores_guid: minc_g.map(|s| s.to_string()),
            epp_guid: epp_g.to_string(),
        });
    }

    let upper_name = cpu_name.to_ascii_uppercase();
    let amd_dual_ccd_x3d =
        is_amd && upper_name.contains("X3D") && total_physical_cores >= 12;

    CpuTopologyInfo {
        cpu_name,
        base_mhz,
        class_count,
        is_hybrid,
        is_amd,
        amd_dual_ccd_x3d,
        total_physical_cores,
        total_logical_threads,
        classes,
    }
}

pub fn parse_powercfg_query(
    output: &str,
    scheme_guid: &str,
) -> BTreeMap<String, (u32, u32)> {
    let mut map = BTreeMap::new();
    let scheme_lower = scheme_guid.to_ascii_lowercase();
    let guid_re = crate::guid_extract_re();
    let hex_re = hex_val_re();

    let mut current_guid: Option<String> = None;
    let mut current_hexes: Vec<u32> = Vec::new();

    let flush = |g_opt: &mut Option<String>,
                 hexes: &mut Vec<u32>,
                 out: &mut BTreeMap<String, (u32, u32)>| {
        if let Some(g) = g_opt.take() {
            if hexes.len() >= 2 {
                let n = hexes.len();
                out.insert(g, (hexes[n - 2], hexes[n - 1]));
            }
        }
        hexes.clear();
    };

    for line in output.lines() {
        if let Some(m) = guid_re.find(line) {
            let found = m.as_str().to_ascii_lowercase();
            if found != SUB_PROCESSOR_GUID && found != scheme_lower {
                flush(&mut current_guid, &mut current_hexes, &mut map);
                current_guid = Some(found);
                continue;
            }
        }
        if current_guid.is_some() {
            for cap in hex_re.captures_iter(line) {
                if let Some(hex_digits) = cap.get(1) {
                    if let Ok(val) = u32::from_str_radix(hex_digits.as_str(), 16) {
                        current_hexes.push(val);
                    }
                }
            }
        }
    }
    flush(&mut current_guid, &mut current_hexes, &mut map);
    map
}

fn validate_scheme_guid(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_matches(|c| c == '{' || c == '}');
    if !crate::guid_exact_re().is_match(trimmed) {
        return Err("Invalid power scheme GUID format".to_string());
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn limiter_registry_path() -> Result<PathBuf, String> {
    let local_app = crate::trusted_local_app_data();
    if local_app.trim().is_empty() {
        return Err("Unable to resolve LocalAppData directory".to_string());
    }
    Ok(PathBuf::from(local_app).join("winzen").join("limiter_schemes.json"))
}

fn load_tracked_limiter_guids() -> Vec<String> {
    let Ok(path) = limiter_registry_path() else {
        return Vec::new();
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(raw.trim_start_matches('\u{feff}'))
        .unwrap_or_default()
        .into_iter()
        .map(|g| g.trim().to_ascii_lowercase())
        .filter(|g| crate::guid_exact_re().is_match(g))
        .collect()
}

fn save_tracked_limiter_guids(guids: &[String]) {
    let Ok(path) = limiter_registry_path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_string_pretty(guids) {
        let _ = std::fs::write(path, json);
    }
}

pub fn is_known_limiter_guid(guid: &str, tracked: &[String]) -> bool {
    let low = guid.trim().to_ascii_lowercase();
    if crate::is_system_power_scheme(&low)
        || low == crate::WINZEN_PERFORMANCE_GUID
        || low == crate::WINZEN_PERF_ALT_GUID
    {
        return false;
    }
    low == WINZEN_LIMITER_BALANCED_GUID
        || low == WINZEN_LIMITER_ULTIMATE_GUID
        || tracked.iter().any(|g| g == &low)
}

fn list_live_schemes() -> Result<(Vec<(String, String)>, String), String> {
    let active_out = run_powercfg(&["/getactivescheme"])?;
    let active_guid = crate::guid_extract_re()
        .find(&active_out)
        .map(|m| m.as_str().to_ascii_lowercase())
        .ok_or_else(|| "Unable to determine active Windows power scheme".to_string())?;

    let list_out = run_powercfg(&["/list"])?;
    let mut list = Vec::new();
    for line in list_out.lines() {
        if let Some(caps) = crate::power_scheme_list_re().captures(line) {
            let g = caps
                .get(1)
                .map(|m| m.as_str().to_ascii_lowercase())
                .unwrap_or_default();
            let n = caps
                .get(2)
                .map(|m| m.as_str().trim().to_string())
                .unwrap_or_else(|| g.clone());
            if !g.is_empty() {
                list.push((g, n));
            }
        }
    }
    Ok((list, active_guid))
}

fn resolve_target_and_active_scheme(
    requested: Option<String>,
) -> Result<(String, String, String, Vec<String>, bool), String> {
    let (live, active_guid) = list_live_schemes()?;
    let tracked = load_tracked_limiter_guids();
    let live_limiter_guids: Vec<String> = live
        .iter()
        .filter(|(g, _)| is_known_limiter_guid(g, &tracked))
        .map(|(g, _)| g.clone())
        .collect();

    let requested_clean = match requested {
        Some(ref s) if !s.trim().is_empty() => validate_scheme_guid(s).ok(),
        _ => None,
    };

    // Always prefer a dedicated Limiter scheme when any exists so we never touch other plans.
    let chosen_guid = if let Some(ref req_g) = requested_clean {
        if is_known_limiter_guid(req_g, &tracked) && live.iter().any(|(g, _)| g == req_g) {
            req_g.clone()
        } else if is_known_limiter_guid(&active_guid, &tracked) {
            active_guid.clone()
        } else if let Some(first_lim) = live_limiter_guids.first() {
            first_lim.clone()
        } else {
            req_g.clone()
        }
    } else if is_known_limiter_guid(&active_guid, &tracked) {
        active_guid.clone()
    } else if let Some(first_lim) = live_limiter_guids.first() {
        first_lim.clone()
    } else {
        active_guid.clone()
    };

    let target_name = live
        .iter()
        .find(|(g, _)| g == &chosen_guid)
        .map(|(_, n)| n.clone())
        .unwrap_or_else(|| chosen_guid.clone());
    let target_is_limiter = is_known_limiter_guid(&chosen_guid, &tracked)
        && live.iter().any(|(g, _)| g == &chosen_guid);

    Ok((
        chosen_guid,
        target_name,
        active_guid,
        live_limiter_guids,
        target_is_limiter,
    ))
}

fn baseline_dir() -> Result<PathBuf, String> {
    let local_app = crate::trusted_local_app_data();
    if local_app.trim().is_empty() {
        return Err("Unable to resolve LocalAppData directory".to_string());
    }
    let dir = PathBuf::from(local_app).join("winzen").join("power_baselines");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create power baseline directory: {}", e))?;
    Ok(dir)
}

fn baseline_file_path(scheme_guid: &str) -> Result<PathBuf, String> {
    let clean = validate_scheme_guid(scheme_guid)?;
    Ok(baseline_dir()?.join(format!("{}.json", clean)))
}

fn save_baseline_if_missing(
    scheme_guid: &str,
    class_values: &[ClassPowerValues],
    scheduler: &SchedulerPowerValues,
) {
    let Ok(path) = baseline_file_path(scheme_guid) else {
        return;
    };
    if path.exists() {
        return;
    }
    let snapshot = HybridPowerBaseline {
        scheme_guid: scheme_guid.to_ascii_lowercase(),
        class_values: class_values.to_vec(),
        scheduler: scheduler.clone(),
    };
    if let Ok(json) = serde_json::to_string_pretty(&snapshot) {
        let _ = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .and_then(|mut f| std::io::Write::write_all(&mut f, json.as_bytes()));
    }
}

fn load_baseline(scheme_guid: &str) -> Option<HybridPowerBaseline> {
    let path = baseline_file_path(scheme_guid).ok()?;
    let content = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<HybridPowerBaseline>(&content).ok()
}

fn read_pair(map: &BTreeMap<String, (u32, u32)>, guid: &str) -> AcDcPair {
    match map.get(guid) {
        Some(&(ac, dc)) => AcDcPair {
            ac,
            dc,
            present: true,
        },
        None => AcDcPair::default(),
    }
}

fn query_scheme_values(
    topology: &CpuTopologyInfo,
    scheme_guid: &str,
) -> Result<(Vec<ClassPowerValues>, SchedulerPowerValues), String> {
    let q_out = run_powercfg(&["/q", scheme_guid, SUB_PROCESSOR_GUID])?;
    let map = parse_powercfg_query(&q_out, scheme_guid);

    let mut class_values = Vec::with_capacity(topology.classes.len());
    for cls in &topology.classes {
        let min_cores = match &cls.min_cores_guid {
            Some(g) => read_pair(&map, g),
            None => AcDcPair::default(),
        };
        class_values.push(ClassPowerValues {
            efficiency_class: cls.efficiency_class,
            freq_max: read_pair(&map, &cls.freq_guid),
            throttle_max: read_pair(&map, &cls.throttle_max_guid),
            throttle_min: read_pair(&map, &cls.throttle_min_guid),
            min_cores,
            epp: read_pair(&map, &cls.epp_guid),
        });
    }

    let scheduler = SchedulerPowerValues {
        boost_mode: read_pair(&map, GUID_PERFBOOSTMODE),
        hetero_policy: read_pair(&map, GUID_HETEROPOLICY),
        sched_policy: read_pair(&map, GUID_SCHEDPOLICY),
        short_sched_policy: read_pair(&map, GUID_SHORTSCHEDPOLICY),
    };

    Ok((class_values, scheduler))
}

pub fn get_hybrid_power_config(
    scheme_guid: Option<String>,
    _lang: &str,
) -> Result<HybridPowerState, String> {
    let topology = detect_cpu_topology();
    let (target_guid, target_name, active_guid, created_limiter_guids, target_is_limiter_scheme) =
        resolve_target_and_active_scheme(scheme_guid)?;
    let (class_values, scheduler) = query_scheme_values(&topology, &target_guid)?;
    let has_baseline = baseline_file_path(&target_guid)
        .map(|p| p.exists())
        .unwrap_or(false);

    Ok(HybridPowerState {
        topology,
        target_scheme_guid: target_guid,
        target_scheme_name: target_name,
        active_scheme_guid: active_guid,
        has_limiter_scheme: !created_limiter_guids.is_empty(),
        target_is_limiter_scheme,
        created_limiter_guids,
        has_baseline,
        class_values,
        scheduler,
    })
}

fn apply_setting_pair(
    scheme_guid: &str,
    setting_guid: &str,
    mode: &str,
    ac_val: u32,
    dc_val: u32,
) -> Result<(), String> {
    let apply_ac = mode == "ac" || mode == "both";
    let apply_dc = mode == "dc" || mode == "both";

    if apply_ac {
        let v = ac_val.to_string();
        run_powercfg(&["/setacvalueindex", scheme_guid, SUB_PROCESSOR_GUID, setting_guid, &v])?;
    }
    if apply_dc {
        let v = dc_val.to_string();
        run_powercfg(&["/setdcvalueindex", scheme_guid, SUB_PROCESSOR_GUID, setting_guid, &v])?;
    }
    Ok(())
}

fn kick_active_scheduler(active_guid: &str) -> Result<(), String> {
    run_powercfg(&["/setactive", active_guid]).map(|_| ())
}

fn clamp_freq_mhz(val: u32) -> u32 {
    if val == 0 {
        0
    } else {
        val.clamp(800, 10000)
    }
}

fn clamp_patch(patch: &ClassPowerPatch) -> (u32, Option<u32>) {
    let freq = clamp_freq_mhz(patch.freq_max_mhz);
    let minc = patch.min_cores_pct.map(|v| v.clamp(0, 100));
    (freq, minc)
}

pub fn create_limiter_power_scheme(base_template: &str, lang: &str) -> Result<String, String> {
    let _guard = crate::HYBRID_POWER_LOCK
        .lock()
        .map_err(|_| "Power lock poisoned".to_string())?;

    let is_ultimate = base_template.trim().eq_ignore_ascii_case("ultimate");
    let (dest_guid, dest_name, dest_desc, primary_src, fallback_src) = if is_ultimate {
        (
            WINZEN_LIMITER_ULTIMATE_GUID,
            "WinZen CPU Limiter (Ultimate)",
            "Dedicated CPU frequency & Turbo Boost limiter profile cloned from Ultimate Performance.",
            ULTIMATE_TEMPLATE_GUID,
            Some(HIGH_PERF_SCHEME_GUID),
        )
    } else {
        (
            WINZEN_LIMITER_BALANCED_GUID,
            "WinZen CPU Limiter (Balanced)",
            "Dedicated CPU frequency & Turbo Boost limiter profile cloned from Windows Balanced.",
            BALANCED_SCHEME_GUID,
            None,
        )
    };

    let (live, active_guid) = list_live_schemes()?;
    if live.iter().any(|(g, _)| g == dest_guid) {
        if active_guid == dest_guid {
            let fallback_act = live
                .iter()
                .map(|(g, _)| g.as_str())
                .find(|g| *g != dest_guid && *g == BALANCED_SCHEME_GUID)
                .or_else(|| live.iter().map(|(g, _)| g.as_str()).find(|g| *g != dest_guid));
            if let Some(other) = fallback_act {
                let _ = run_powercfg(&["/setactive", other]);
            }
        }
        let _ = run_powercfg(&["/delete", dest_guid]);
    }

    if run_powercfg(&["/duplicatescheme", primary_src, dest_guid]).is_err() {
        if let Some(fb) = fallback_src {
            run_powercfg(&["/duplicatescheme", fb, dest_guid])?;
        } else {
            return Err("Failed to clone Windows Balanced scheme".to_string());
        }
    }

    let _ = run_powercfg(&["-changename", dest_guid, dest_name, dest_desc]);

    let mut tracked = load_tracked_limiter_guids();
    if !tracked.iter().any(|g| g == dest_guid) {
        tracked.push(dest_guid.to_string());
        save_tracked_limiter_guids(&tracked);
    }

    if let Ok(path) = baseline_file_path(dest_guid) {
        let _ = std::fs::remove_file(path);
    }

    kick_active_scheduler(dest_guid)?;

    Ok(crate::tr(
        lang,
        &format!("Создана и активирована изолированная схема «{dest_name}»."),
        &format!("Створено та активовано ізольовану схему «{dest_name}»."),
        &format!("Created and activated isolated limiter scheme \"{dest_name}\"."),
    ))
}

fn require_limiter_target_err(lang: &str) -> String {
    crate::tr(
        lang,
        "Сначала нажмите «Создать схему», чтобы настраивать частоты изолированно и не менять текущий профиль.",
        "Спочатку натисніть «Створити схему», щоб налаштовувати частоти ізольовано та не змінювати поточний профіль.",
        "Click \"Create Limiter Scheme\" first to tune frequencies in an isolated plan without touching your active profile.",
    )
}

pub fn apply_hybrid_power_config(
    req: ApplyHybridPowerRequest,
    lang: &str,
) -> Result<String, String> {
    let _guard = crate::HYBRID_POWER_LOCK
        .lock()
        .map_err(|_| "Power lock poisoned".to_string())?;

    let mode = match req.target_mode.as_str() {
        "ac" | "dc" | "both" => req.target_mode.as_str(),
        _ => "ac",
    };

    let topology = detect_cpu_topology();
    let (target_guid, target_name, active_guid, _, target_is_limiter) =
        resolve_target_and_active_scheme(req.scheme_guid)?;
    if !target_is_limiter {
        return Err(require_limiter_target_err(lang));
    }

    // Save baseline snapshot on first WinZen CPU edit of this scheme
    if let Ok((cur_classes, cur_sched)) = query_scheme_values(&topology, &target_guid) {
        save_baseline_if_missing(&target_guid, &cur_classes, &cur_sched);
    }

    for patch in &req.classes {
        let eff_class = patch.efficiency_class.min(2);
        let (freq_g, tmax_g, _, minc_g, _) = guids_for_class(eff_class);
        let (freq, minc) = clamp_patch(patch);

        apply_setting_pair(&target_guid, freq_g, mode, freq, freq)?;
        // Ensure a stale 50% Windows throttle limit does not mask MHz control
        let _ = apply_setting_pair(&target_guid, tmax_g, mode, 100, 100);
        if let (Some(mg), Some(mv)) = (minc_g, minc) {
            let _ = apply_setting_pair(&target_guid, mg, mode, mv, mv);
        }
    }

    let boost = req.boost_mode.min(4);
    let _ = apply_setting_pair(&target_guid, GUID_PERFBOOSTMODE, mode, boost, boost);

    if target_guid == active_guid {
        kick_active_scheduler(&active_guid)?;
    } else {
        let _ = kick_active_scheduler(&target_guid);
        let _ = kick_active_scheduler(&active_guid);
    }

    Ok(crate::tr(
        lang,
        &format!(
            "Настройки ядер применены для «{}» ({}). Планировщик обновлён.",
            target_name,
            mode.to_ascii_uppercase()
        ),
        &format!(
            "Налаштування ядер застосовано для «{}» ({}). Планувальник оновлено.",
            target_name,
            mode.to_ascii_uppercase()
        ),
        &format!(
            "Core limits applied to \"{}\" ({}). Scheduler refreshed.",
            target_name,
            mode.to_ascii_uppercase()
        ),
    ))
}

fn build_preset_request(
    topology: &CpuTopologyInfo,
    preset: &str,
    scheme_guid: Option<String>,
    apply_to_dc: bool,
) -> Result<ApplyHybridPowerRequest, String> {
    let base = topology.base_mhz.clamp(1800, 4500);
    let target_mode = if apply_to_dc { "both" } else { "ac" }.to_string();

    let (boost, classes) = match preset {
        "stock" => {
            let cls = topology
                .classes
                .iter()
                .map(|c| ClassPowerPatch {
                    efficiency_class: c.efficiency_class,
                    freq_max_mhz: 0,
                    min_cores_pct: if c.has_parking {
                        Some(if topology.amd_dual_ccd_x3d { 50 } else { 100 })
                    } else {
                        None
                    },
                })
                .collect();
            (2, cls)
        }
        "gaming_balance" => {
            let e_cap = ((base as f32 * 0.90).round() as u32).clamp(2400, 3000);
            let lpe_cap = 1600u32;
            let cls = topology
                .classes
                .iter()
                .map(|c| {
                    let (freq, min_c) = match c.role.as_str() {
                        "p_core" => (0, Some(100)),
                        "standard" => (
                            0,
                            Some(if topology.amd_dual_ccd_x3d { 50 } else { 100 }),
                        ),
                        "lp_e_core" => (lpe_cap, Some(20)),
                        _ => (e_cap, Some(50)),
                    };
                    ClassPowerPatch {
                        efficiency_class: c.efficiency_class,
                        freq_max_mhz: freq,
                        min_cores_pct: if c.has_parking { min_c } else { None },
                    }
                })
                .collect();
            (2, cls)
        }
        "quiet_cool" => {
            let p_cap = ((base as f32 * 1.15).round() as u32).clamp(2600, 4000);
            let e_cap = ((base as f32 * 0.75).round() as u32).clamp(1600, 2600);
            let lpe_cap = 1400u32;
            let cls = topology
                .classes
                .iter()
                .map(|c| {
                    let freq = match c.role.as_str() {
                        "p_core" | "standard" => p_cap,
                        "lp_e_core" => lpe_cap,
                        _ => e_cap,
                    };
                    ClassPowerPatch {
                        efficiency_class: c.efficiency_class,
                        freq_max_mhz: freq,
                        min_cores_pct: if c.has_parking { Some(25) } else { None },
                    }
                })
                .collect();
            (3, cls)
        }
        other => return Err(format!("Unknown hybrid power preset: {}", other)),
    };

    Ok(ApplyHybridPowerRequest {
        scheme_guid,
        target_mode,
        classes,
        boost_mode: boost,
    })
}

pub fn apply_hybrid_power_preset(
    scheme_guid: Option<String>,
    preset: String,
    apply_to_dc: bool,
    lang: &str,
) -> Result<String, String> {
    let topology = detect_cpu_topology();
    let req = build_preset_request(&topology, &preset, scheme_guid, apply_to_dc)?;
    apply_hybrid_power_config(req, lang)
}

pub fn reset_hybrid_cpu_settings(
    scheme_guid: Option<String>,
    lang: &str,
) -> Result<String, String> {
    let _guard = crate::HYBRID_POWER_LOCK
        .lock()
        .map_err(|_| "Power lock poisoned".to_string())?;

    let topology = detect_cpu_topology();
    let (target_guid, target_name, active_guid, _, target_is_limiter) =
        resolve_target_and_active_scheme(scheme_guid)?;
    if !target_is_limiter {
        return Err(require_limiter_target_err(lang));
    }

    if let Some(baseline) = load_baseline(&target_guid) {
        for c in &baseline.class_values {
            let (freq_g, tmax_g, tmin_g, minc_g, epp_g) = guids_for_class(c.efficiency_class);
            if c.freq_max.present {
                let _ = apply_setting_pair(
                    &target_guid,
                    freq_g,
                    "both",
                    c.freq_max.ac,
                    c.freq_max.dc,
                );
            }
            if c.throttle_max.present {
                let _ = apply_setting_pair(
                    &target_guid,
                    tmax_g,
                    "both",
                    c.throttle_max.ac,
                    c.throttle_max.dc,
                );
            }
            if c.throttle_min.present {
                let _ = apply_setting_pair(
                    &target_guid,
                    tmin_g,
                    "both",
                    c.throttle_min.ac,
                    c.throttle_min.dc,
                );
            }
            if let Some(mg) = minc_g {
                if c.min_cores.present {
                    let _ = apply_setting_pair(
                        &target_guid,
                        mg,
                        "both",
                        c.min_cores.ac,
                        c.min_cores.dc,
                    );
                }
            }
            if c.epp.present {
                let _ = apply_setting_pair(&target_guid, epp_g, "both", c.epp.ac, c.epp.dc);
            }
        }
        if baseline.scheduler.boost_mode.present {
            let _ = apply_setting_pair(
                &target_guid,
                GUID_PERFBOOSTMODE,
                "both",
                baseline.scheduler.boost_mode.ac,
                baseline.scheduler.boost_mode.dc,
            );
        }
        if baseline.scheduler.hetero_policy.present {
            let _ = apply_setting_pair(
                &target_guid,
                GUID_HETEROPOLICY,
                "both",
                baseline.scheduler.hetero_policy.ac,
                baseline.scheduler.hetero_policy.dc,
            );
        }
        if baseline.scheduler.sched_policy.present {
            let _ = apply_setting_pair(
                &target_guid,
                GUID_SCHEDPOLICY,
                "both",
                baseline.scheduler.sched_policy.ac,
                baseline.scheduler.sched_policy.dc,
            );
        }
        if baseline.scheduler.short_sched_policy.present {
            let _ = apply_setting_pair(
                &target_guid,
                GUID_SHORTSCHEDPOLICY,
                "both",
                baseline.scheduler.short_sched_policy.ac,
                baseline.scheduler.short_sched_policy.dc,
            );
        }
        if let Ok(path) = baseline_file_path(&target_guid) {
            let _ = std::fs::remove_file(path);
        }
    } else {
        for cls in &topology.classes {
            let (freq_g, tmax_g, tmin_g, minc_g, epp_g) = guids_for_class(cls.efficiency_class);
            let _ = apply_setting_pair(&target_guid, freq_g, "both", 0, 0);
            let _ = apply_setting_pair(&target_guid, tmax_g, "both", 100, 100);
            let _ = apply_setting_pair(&target_guid, tmin_g, "both", 5, 5);
            if let Some(mg) = minc_g {
                let fallback_min_cores = if topology.amd_dual_ccd_x3d { 50 } else { 100 };
                let _ = apply_setting_pair(&target_guid, mg, "both", fallback_min_cores, 10);
            }
            let _ = apply_setting_pair(&target_guid, epp_g, "both", 30, 50);
        }
        let _ = apply_setting_pair(&target_guid, GUID_PERFBOOSTMODE, "both", 2, 2);
        if topology.is_hybrid {
            let _ = apply_setting_pair(&target_guid, GUID_HETEROPOLICY, "both", 4, 4);
            let _ = apply_setting_pair(&target_guid, GUID_SCHEDPOLICY, "both", 5, 5);
            let _ = apply_setting_pair(&target_guid, GUID_SHORTSCHEDPOLICY, "both", 5, 5);
        }
    }

    kick_active_scheduler(&target_guid)?;
    if active_guid != target_guid {
        let _ = kick_active_scheduler(&active_guid);
    }

    Ok(crate::tr(
        lang,
        &format!(
            "Лимиты CPU для схемы «{}» сброшены (частоты без ограничений).",
            target_name
        ),
        &format!(
            "Ліміти CPU для схеми «{}» скинуто (частоти без обмежень).",
            target_name
        ),
        &format!(
            "CPU limits reset for \"{}\" (frequency caps cleared).",
            target_name
        ),
    ))
}

pub fn hard_reset_power_config(lang: &str) -> Result<String, String> {
    let _guard = crate::HYBRID_POWER_LOCK
        .lock()
        .map_err(|_| "Power lock poisoned".to_string())?;

    let (live, mut active_guid) = list_live_schemes()?;
    let tracked = load_tracked_limiter_guids();

    let mut targets: Vec<String> = live
        .iter()
        .filter(|(g, _)| is_known_limiter_guid(g, &tracked))
        .map(|(g, _)| g.clone())
        .collect();
    for g in &tracked {
        if is_known_limiter_guid(g, &tracked) && !targets.iter().any(|x| x == g) {
            targets.push(g.clone());
        }
    }

    let mut deleted = 0usize;
    let fallback_active = live
        .iter()
        .map(|(g, _)| g.as_str())
        .find(|g| !is_known_limiter_guid(g, &tracked) && *g == BALANCED_SCHEME_GUID)
        .or_else(|| {
            live.iter()
                .map(|(g, _)| g.as_str())
                .find(|g| !is_known_limiter_guid(g, &tracked))
        })
        .unwrap_or(BALANCED_SCHEME_GUID)
        .to_string();

    for g in &targets {
        let is_live = live.iter().any(|(lg, _)| lg == g);
        if is_live {
            for cls in 0..=2u8 {
                let (freq_g, tmax_g, _, _, _) = guids_for_class(cls);
                let _ = apply_setting_pair(g, freq_g, "both", 0, 0);
                let _ = apply_setting_pair(g, tmax_g, "both", 100, 100);
            }
            let _ = apply_setting_pair(g, GUID_PERFBOOSTMODE, "both", 2, 2);

            if active_guid == *g {
                let _ = run_powercfg(&["/setactive", &fallback_active]);
                active_guid = fallback_active.clone();
            }
            if run_powercfg(&["/delete", g]).is_ok() {
                deleted += 1;
            }
        }
        if let Ok(path) = baseline_file_path(g) {
            let _ = std::fs::remove_file(path);
        }
    }

    save_tracked_limiter_guids(&[]);
    let _ = kick_active_scheduler(&active_guid);

    if deleted == 0 {
        return Ok(crate::tr(
            lang,
            "Созданных схем лимитера не найдено — остальные профили Windows не затронуты.",
            "Створених схем лімітера не знайдено — інші профілі Windows не зачеплені.",
            "No created limiter schemes found — existing Windows and custom profiles were left untouched.",
        ));
    }

    Ok(crate::tr(
        lang,
        &format!("Сброшены и удалены только созданные схемы лимитера ({deleted}). Остальные профили не затронуты."),
        &format!("Скинуто та видалено лише створені схеми лімітера ({deleted}). Інші профілі не зачеплені."),
        &format!("Reset and removed only created limiter scheme(s) ({deleted}). Other profiles were untouched."),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_powercfg_query_ru_and_en() {
        let ru_sample = r#"
GUID схемы питания: 381b4222-f694-41f0-9685-ff5bb260df2e  (Balanced)
  GUID подгруппы: 54533251-82be-4824-96c1-47b60b740d00  (Управление питанием процессора)
    GUID настройки питания: 75b0ae3f-bce0-45a7-8c89-c9611c25e100  (Максимальная частота процессора)
      Минимальное возможное значение: 0x00000000
      Максимальное возможное значение: 0x000f4240
    Текущий индекс настройки питания от сети: 0x000008fc
    Текущий индекс настройки питания от батарей: 0x00000640
    GUID настройки питания: 75b0ae3f-bce0-45a7-8c89-c9611c25e101  (Максимальная частота процессора класса 1)
    Текущий индекс настройки питания от сети: 0x00001388
    Текущий индекс настройки питания от батарей: 0x00000fa0
    GUID настройки питания: be337238-0d82-4146-a960-4f3749d470c7  (Режим усиления производительности)
      Возможный индекс настройки: 0x000
      Возможный индекс настройки: 0x001
      Возможный индекс настройки: 0x002
    Текущий индекс настройки питания от сети: 0x00000002
    Текущий индекс настройки питания от батарей: 0x00000004
"#;
        let parsed = parse_powercfg_query(ru_sample, "381b4222-f694-41f0-9685-ff5bb260df2e");
        assert_eq!(parsed.get(GUID_PROCFREQMAX_0), Some(&(2300, 1600)));
        assert_eq!(parsed.get(GUID_PROCFREQMAX_1), Some(&(5000, 4000)));
        assert_eq!(parsed.get(GUID_PERFBOOSTMODE), Some(&(2, 4)));
    }

    #[test]
    fn test_topology_classification_and_amd_x3d_guard() {
        let two_tier = build_topology_from_raw(
            "Intel(R) Core(TM) i9-14900HX".to_string(),
            2200,
            false,
            vec![(0, 16, 16), (1, 8, 16)],
        );
        assert!(two_tier.is_hybrid);
        assert_eq!(two_tier.class_count, 2);
        assert_eq!(two_tier.classes[0].role, "p_core");
        assert_eq!(two_tier.classes[0].efficiency_class, 1);
        assert_eq!(two_tier.classes[1].role, "e_core");
        assert_eq!(two_tier.classes[1].efficiency_class, 0);
        assert!(!two_tier.amd_dual_ccd_x3d);

        let three_tier = build_topology_from_raw(
            "Intel(R) Core(TM) Ultra 9 285H".to_string(),
            2900,
            false,
            vec![(0, 2, 2), (1, 8, 8), (2, 6, 6)],
        );
        assert_eq!(three_tier.class_count, 3);
        assert_eq!(three_tier.classes[0].role, "p_core");
        assert_eq!(three_tier.classes[0].efficiency_class, 2);
        assert!(!three_tier.classes[0].has_parking);
        assert_eq!(three_tier.classes[1].role, "e_core");
        assert_eq!(three_tier.classes[2].role, "lp_e_core");

        let dual_x3d = build_topology_from_raw(
            "AMD Ryzen 9 7950X3D 16-Core Processor".to_string(),
            4200,
            true,
            vec![(0, 16, 32)],
        );
        assert!(!dual_x3d.is_hybrid);
        assert!(dual_x3d.amd_dual_ccd_x3d);
        assert_eq!(dual_x3d.classes[0].role, "standard");
    }

    #[test]
    fn test_preset_clamps_and_frequency_safety() {
        assert_eq!(clamp_freq_mhz(0), 0);
        assert_eq!(clamp_freq_mhz(150), 800);
        assert_eq!(clamp_freq_mhz(5200), 5200);
        assert_eq!(clamp_freq_mhz(99999), 10000);

        let patched = clamp_patch(&ClassPowerPatch {
            efficiency_class: 1,
            freq_max_mhz: 250,
            min_cores_pct: Some(150),
        });
        assert_eq!(patched, (800, Some(100)));
    }

    #[test]
    fn test_parse_processor_relationship_buffer() {
        // Construct two synthetic RelationProcessorCore records: 1 P-core (eff=1, 2 threads) + 1 E-core (eff=0, 1 thread)
        let entry_size = 32usize + std::mem::size_of::<usize>() + 8;
        let mut buf = vec![0u8; entry_size * 2];

        // Record 0: P-core
        buf[0..4].copy_from_slice(&0u32.to_le_bytes()); // RelationProcessorCore = 0
        buf[4..8].copy_from_slice(&(entry_size as u32).to_le_bytes());
        buf[8] = 1; // Flags: SMT
        buf[9] = 1; // EfficiencyClass = 1
        buf[30..32].copy_from_slice(&1u16.to_le_bytes()); // GroupCount = 1
        buf[32] = 0b0000_0011; // 2 logical threads

        // Record 1: E-core
        let b1 = entry_size;
        buf[b1..b1 + 4].copy_from_slice(&0u32.to_le_bytes());
        buf[b1 + 4..b1 + 8].copy_from_slice(&(entry_size as u32).to_le_bytes());
        buf[b1 + 8] = 0; // Flags: no SMT
        buf[b1 + 9] = 0; // EfficiencyClass = 0
        buf[b1 + 30..b1 + 32].copy_from_slice(&1u16.to_le_bytes());
        buf[b1 + 32] = 0b0000_0100; // 1 logical thread

        let parsed = parse_processor_relationship_buffer(&buf);
        assert_eq!(parsed, vec![(0, 1, 1), (1, 1, 2)]);
    }

    #[test]
    fn test_limiter_scheme_guid_guard() {
        let tracked = vec!["11111111-2222-3333-4444-555555555555".to_string()];
        assert!(is_known_limiter_guid(WINZEN_LIMITER_BALANCED_GUID, &[]));
        assert!(is_known_limiter_guid(WINZEN_LIMITER_ULTIMATE_GUID, &[]));
        assert!(is_known_limiter_guid("11111111-2222-3333-4444-555555555555", &tracked));
        assert!(!is_known_limiter_guid(BALANCED_SCHEME_GUID, &tracked));
        assert!(!is_known_limiter_guid(HIGH_PERF_SCHEME_GUID, &tracked));
        assert!(!is_known_limiter_guid(crate::WINZEN_PERFORMANCE_GUID, &tracked));
        assert!(!is_known_limiter_guid(crate::WINZEN_PERF_ALT_GUID, &tracked));
    }
}
