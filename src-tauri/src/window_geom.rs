//! Window geometry: persisted across restarts, read/written directly via
//! `GetWindowPlacement`/`SetWindowPlacement` instead of any Tauri-level
//! window API or `tauri-plugin-window-state`.
//!
//! PORTABLE REFERENCE COPY — adapt the two spots marked ADAPT below
//! (app name in the storage path; the `MIN_W`/`MIN_H`/`DEFAULT_GEOMETRY`
//! constants to match your `tauri.conf.json`). Everything else should work
//! unmodified in any Tauri 2.x Windows app. See ../README.md for the full
//! story of why this exists — short version: `window.set_size()`,
//! `is_maximized()`, and `tauri-plugin-window-state` all operate on a
//! window's *current* state and have real side effects/caching bugs on
//! Windows; this reads/writes the OS's own `WINDOWPLACEMENT` struct
//! directly, which is the only thing that's correct across
//! maximize/minimize/restore transitions.
//!
//! Cargo.toml needs (add to whatever `windows` crate features you already
//! have — DO NOT add a second `windows` dependency with a different
//! version pin if one already exists; reuse the existing one and just add
//! these features to it):
//! ```toml
//! windows = { version = "0.58", features = [
//!     "Win32_Foundation",
//!     "Win32_UI_WindowsAndMessaging",
//!     "Win32_Graphics_Gdi",
//! ] }
//! ```
//! (Any 0.5x/0.6x version works — see the `hwnd_of` comment below for why
//! version mismatches with Tauri's own `windows` dependency don't matter.)

use serde::{Deserialize, Serialize};
use std::mem::size_of;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL,
    MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowPlacement, IsWindowVisible, SetWindowPlacement, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, SW_SHOWNORMAL,
    WINDOWPLACEMENT, WINDOWPLACEMENT_FLAGS, WPF_RESTORETOMAXIMIZED,
};

// ADAPT: keep in sync with tauri.conf.json's window minWidth/minHeight/width/height (logical px).
const MIN_W: i32 = 960;
const MIN_H: i32 = 600;
const MIN_GRAB_W: i32 = 64;
const MIN_GRAB_H: i32 = 36;
const DEFAULT_GEOMETRY: WindowGeometry = WindowGeometry { x: 0, y: 0, width: 1300, height: 920, maximized: false };

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct WindowGeometry {
    /// Outer rect of the *restored* ("normal") window, physical px, screen coordinates.
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub maximized: bool,
}

fn sanitize_scaled(g: WindowGeometry, work: (i32, i32, i32, i32), scale: f64) -> WindowGeometry {
    let (wx, wy, ww, wh) = work;
    let s = if scale.is_finite() { scale.clamp(1.0, 4.0) } else { 1.0 };
    let min_w = ((MIN_W as f64) * s).round() as i32;
    let min_h = ((MIN_H as f64) * s).round() as i32;
    let (mut w, mut h) = (g.width, g.height);
    if w <= 0 || h <= 0 {
        w = ((DEFAULT_GEOMETRY.width as f64) * s).round() as i32;
        h = ((DEFAULT_GEOMETRY.height as f64) * s).round() as i32;
    }
    w = w.min(ww).max(min_w.min(ww));
    h = h.min(wh).max(min_h.min(wh));
    let x = g.x.clamp(wx, wx + (ww - w).max(0));
    let y = g.y.clamp(wy, wy + (wh - h).max(0));
    WindowGeometry { x, y, width: w, height: h, maximized: g.maximized }
}

fn has_usable_overlap(g: WindowGeometry, work: (i32, i32, i32, i32)) -> bool {
    let (wx, wy, ww, wh) = work;
    let ix1 = g.x.max(wx);
    let iy1 = g.y.max(wy);
    let ix2 = g.x.saturating_add(g.width).min(wx.saturating_add(ww));
    let iy2 = g.y.saturating_add(g.height).min(wy.saturating_add(wh));
    let inter_w = ix2 - ix1;
    let inter_h = iy2 - iy1;
    let req_w = MIN_GRAB_W.min(ww.max(1));
    let req_h = MIN_GRAB_H.min(wh.max(1));
    inter_w >= req_w && inter_h >= req_h && g.y >= wy - 8
}

/// Pure — no Win32, no window handle, unit-testable without a display.
#[cfg_attr(not(test), allow(dead_code))]
fn sanitize(g: WindowGeometry, work: (i32, i32, i32, i32)) -> WindowGeometry {
    sanitize_scaled(g, work, 1.0)
}

fn hwnd_of(win: &tauri::WebviewWindow) -> Option<HWND> {
    // Tauri's own `windows` crate dependency version and this module's may
    // differ (e.g. Tauri 2.11 pins `windows = "0.61"`, this module might be
    // written against 0.58 because that's what an existing WFP/COM/etc.
    // integration in the same project already pins). That's fine: HWND in
    // every `windows-rs` version is `pub struct HWND(pub *mut c_void)` — a
    // transparent newtype around the same OS handle value, not a type with
    // version-specific layout — so copying the raw pointer across versions
    // is a valid, safe conversion. Verify this assumption against your
    // actual Cargo.lock (`grep -A2 'name = "windows"' Cargo.lock`) before
    // trusting it blindly; it has held for every 0.5x/0.6x pair tested.
    win.hwnd().ok().map(|h| HWND(h.0))
}

fn work_area_for(r: RECT) -> Option<(i32, i32, i32, i32)> {
    unsafe {
        let mut hm = MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST);
        if hm.is_invalid() {
            hm = MonitorFromRect(&RECT::default(), MONITOR_DEFAULTTOPRIMARY);
        }
        if hm.is_invalid() {
            return None;
        }
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(hm, &mut mi).as_bool() {
            return None;
        }
        let w = mi.rcWork;
        Some((w.left, w.top, w.right - w.left, w.bottom - w.top))
    }
}

/// `WINDOWPLACEMENT.rcNormalPosition` is in "workspace" coordinates, which
/// only differ from screen coordinates when the taskbar is docked to the
/// top or left edge of the primary monitor — offset by the primary
/// monitor's work-area origin to convert between the two.
fn workspace_origin() -> (i32, i32) {
    work_area_for(RECT::default()).map(|(x, y, _, _)| (x, y)).unwrap_or((0, 0))
}

/// Reads the window's current placement directly from the OS. Correct
/// whether the window is currently maximized, minimized, or restored —
/// unlike querying `outer_size()`/`is_maximized()`, there's no window state
/// this can be caught mid-transition for.
pub fn read(win: &tauri::WebviewWindow) -> Option<WindowGeometry> {
    let hwnd = hwnd_of(win)?;
    let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    unsafe { GetWindowPlacement(hwnd, &mut wp).ok()? };
    let (ox, oy) = workspace_origin();
    let r = wp.rcNormalPosition;
    Some(WindowGeometry {
        x: r.left + ox,
        y: r.top + oy,
        width: r.right - r.left,
        height: r.bottom - r.top,
        maximized: wp.showCmd == SW_SHOWMAXIMIZED.0 as u32
            || (wp.showCmd == SW_SHOWMINIMIZED.0 as u32 && wp.flags.0 & WPF_RESTORETOMAXIMIZED.0 != 0),
    })
}

/// Sanitizes `g` against the monitor its rect would land on, then applies it
/// and shows the window in a single atomic `SetWindowPlacement` call — no
/// separate set_size()-then-maximize() sequence, so there's no window
/// mid-transition for stale/hostile geometry to poison.
///
/// CALLER MUST ALSO CALL `window.show()` (the ordinary Tauri method)
/// immediately after this, even though the window is already visible on
/// screen at this point. This raw call bypasses Tauri/tao's own internal
/// "is this window visible" cache; without the follow-up `window.show()`
/// to re-sync it, a LATER `window.hide()` (e.g. in a close-to-tray handler)
/// can return `Ok(())` without the window actually disappearing, because
/// tao's cached state disagrees with the real OS state and short-circuits.
/// This bit a real app in production — see ../README.md's "Round 4".
pub fn apply_and_show(win: &tauri::WebviewWindow, g: WindowGeometry) {
    let Some(hwnd) = hwnd_of(win) else { return };
    // `g` comes straight from a user-writable JSON file at this point —
    // `sanitize()` below is the real safety net, but it needs a `want` rect
    // to even find the right monitor, and building that rect with plain `+`
    // on attacker/hand-editor-controlled i32 values can overflow (panics in
    // a debug build, on the main thread inside setup() — the app fails to
    // start; wraps to garbage in release). Pre-clamp to a range no real
    // monitor or saved position could legitimately exceed, wide enough to
    // never affect a normal value, before doing any arithmetic on it. Found
    // the hard way in production via a plain security review, not the
    // window-slide bug hunt itself — easy to skip if copying this file by
    // hand instead of wholesale.
    const SANE: i32 = 200_000;
    let gx = g.x.clamp(-SANE, SANE);
    let gy = g.y.clamp(-SANE, SANE);
    let gw = g.width.clamp(0, SANE);
    let gh = g.height.clamp(0, SANE);
    let want = RECT { left: gx, top: gy, right: gx.saturating_add(gw.max(1)), bottom: gy.saturating_add(gh.max(1)) };
    let Some(work) = work_area_for(want) else { return };
    let scale = win.scale_factor().unwrap_or(1.0);
    let g = sanitize_scaled(WindowGeometry { x: gx, y: gy, width: gw, height: gh, maximized: g.maximized }, work, scale);
    let (ox, oy) = workspace_origin();
    let wp = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        flags: WINDOWPLACEMENT_FLAGS(0),
        showCmd: if g.maximized { SW_SHOWMAXIMIZED.0 as u32 } else { SW_SHOWNORMAL.0 as u32 },
        ptMinPosition: Default::default(),
        ptMaxPosition: Default::default(),
        rcNormalPosition: RECT {
            left: g.x.saturating_sub(ox),
            top: g.y.saturating_sub(oy),
            right: g.x.saturating_sub(ox).saturating_add(g.width),
            bottom: g.y.saturating_sub(oy).saturating_add(g.height),
        },
    };
    unsafe {
        let _ = SetWindowPlacement(hwnd, &wp);
    }
}

/// Checks whether the window's current on-screen rect actually lands on any
/// connected monitor, and if not, re-snaps it through `apply_and_show`'s own
/// MONITOR_DEFAULTTONEAREST + `sanitize` logic. `apply_and_show` at startup
/// already goes through that snap-to-nearest path for a JSON file that could
/// be arbitrarily stale; this covers the same problem happening live — a
/// monitor gets disconnected, or the arrangement/primary changes, while the
/// window is hidden in the tray or merely minimized (which never re-persists
/// geometry at all, see minimize_app). Without this, the next tray "Show"
/// restores a rect on a monitor that no longer exists and the window becomes
/// silently unreachable — no visible title bar anywhere to drag it back.
///
/// Returns `true` if it had to move the window. CALLER MUST ALSO CALL
/// `window.show()` afterward when this returns `true` — same contract as
/// `apply_and_show`, since this calls that internally.
pub fn ensure_on_screen(win: &tauri::WebviewWindow) -> bool {
    let Some(g) = read(win) else { return false };
    let rect = RECT {
        left: g.x,
        top: g.y,
        right: g.x.saturating_add(g.width.max(1)),
        bottom: g.y.saturating_add(g.height.max(1)),
    };
    let on_monitor = unsafe { !MonitorFromRect(&rect, MONITOR_DEFAULTTONULL).is_invalid() };
    let on_screen = on_monitor
        && work_area_for(rect).is_some_and(|work| g.maximized || has_usable_overlap(g, work));
    if on_screen {
        return false;
    }
    apply_and_show(win, g);
    true
}

/// Checks whether the window is currently hidden (not visible on screen).
///
/// Uses Win32 `IsWindowVisible`: a window hidden via `window.hide()` has its
/// `WS_VISIBLE` style bit cleared so `IsWindowVisible` returns `false`.
/// `GetWindowPlacement`'s `showCmd` cannot be used here because Windows preserves
/// the pre-hide showCmd (e.g. `SW_SHOWNORMAL` or `SW_SHOWMAXIMIZED`) rather than
/// reporting `SW_HIDE`. A window minimized to the taskbar retains `WS_VISIBLE`
/// (`IsWindowVisible` is `true`), so this correctly distinguishes tray-hidden
/// from taskbar-minimized.
pub fn is_hidden(win: &tauri::WebviewWindow) -> bool {
    let Some(hwnd) = hwnd_of(win) else { return false };
    unsafe { !IsWindowVisible(hwnd).as_bool() }
}

// --- Persistence -----------------------------------------------------
// ADAPT: point this at wherever your app already keeps its own config/data
// (e.g. `dirs::data_local_dir()` + your app name). Kept minimal and
// self-contained here (no crate-specific `atomic_write` helper) — if your
// project already has one, use it instead of the inline temp-then-rename
// below for consistency.

fn geometry_path() -> Option<std::path::PathBuf> {
    let mut dir = dirs::data_local_dir()?;
    dir.push("winzen");
    Some(dir.join("window_geometry.json"))
}

fn atomic_write(path: &std::path::Path, content: &str) -> std::io::Result<()> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = path.with_extension(format!("json.{}.{}.tmp", std::process::id(), nanos));
    if let Err(e) = std::fs::write(&tmp_path, content) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

/// Loads previously-saved geometry, or `None` on first run / corrupt file.
/// Deliberately does not attempt to import a `tauri-plugin-window-state`
/// file if migrating away from that plugin — its `.window-state.json`
/// format (a saved size/position plus separate `prev_x`/`prev_y` fields)
/// doesn't map cleanly onto a single normal rect, and importing a value
/// from the exact storage this module exists to stop trusting isn't worth
/// the risk. Losing one remembered window position on upgrade is cheap.
pub fn load() -> Option<WindowGeometry> {
    if let Some(path) = geometry_path() {
        if path.exists() {
            if let Ok(content) = std::fs::read_to_string(&path) {
                if let Ok(g) = serde_json::from_str(&content) {
                    return Some(g);
                }
            }
        }
    }
    // Fallback to legacy "WinZen" folder
    let dir = dirs::data_local_dir()?;
    let old_path = dir.join("WinZen").join("window_geometry.json");
    let content = std::fs::read_to_string(old_path).ok()?;
    serde_json::from_str(&content).ok()
}

pub fn save(g: WindowGeometry) {
    let Some(path) = geometry_path() else { return };
    // Don't assume the app's data directory already exists. It's easy for
    // this to work by accident during development (some other part of your
    // app happens to create that same directory first on every real run —
    // an ordering dependency, not a guarantee) and then silently no-op on a
    // genuinely fresh install where nothing else has created it yet before
    // this fires (e.g. on first close-to-tray with no prior save). Cheap
    // and idempotent to just ensure it here directly.
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(content) = serde_json::to_string(&g) {
        let _ = atomic_write(&path, &content);
    }
}

pub fn default_geometry() -> WindowGeometry {
    DEFAULT_GEOMETRY
}

/// Reads current placement and saves it, if the window handle is still
/// valid. Safe to call from `WindowEvent::CloseRequested` (before or after
/// `window.hide()` — GetWindowPlacement reads the same rcNormalPosition
/// either way) and from `RunEvent::Exit`. NOT safe to call synchronously
/// from a callback if you're not sure it runs on/near the window's own
/// message-loop thread — GetWindowPlacement itself is a simple,
/// non-message-sending read and is safe there; it was suspected (wrongly,
/// in the end) of causing a hang during this bug hunt, so it's worth
/// verifying with the debugging playbook if anything seems to freeze after
/// adding a call here, rather than assuming.
pub fn save_current(win: &tauri::WebviewWindow) {
    if let Some(g) = read(win) {
        save(g);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: (i32, i32, i32, i32) = (0, 0, 2560, 1392);

    #[test]
    fn oversized_and_offscreen_clamped_into_work_area() {
        let g = WindowGeometry { x: -8, y: -8, width: 3800, height: 2900, maximized: true };
        let s = sanitize(g, WORK);
        assert_eq!(s, WindowGeometry { x: 0, y: 0, width: 2560, height: 1392, maximized: true });
    }

    #[test]
    fn oversized_not_maximized_clamped_too() {
        let g = WindowGeometry { x: -1728, y: 289, width: 3800, height: 2400, maximized: false };
        let s = sanitize(g, WORK);
        assert!(s.width <= WORK.2 && s.height <= WORK.3);
        assert!(s.x >= WORK.0 && s.x + s.width <= WORK.0 + WORK.2);
        assert!(s.y >= WORK.1 && s.y + s.height <= WORK.1 + WORK.3);
    }

    #[test]
    fn far_off_screen_position_nudged_on_screen() {
        let g = WindowGeometry { x: -32000, y: -32000, width: 160, height: 28, maximized: false };
        let s = sanitize(g, WORK);
        assert_eq!(s.x, 0);
        assert_eq!(s.y, 0);
        assert_eq!(s.width, MIN_W);
        assert_eq!(s.height, MIN_H);
    }

    #[test]
    fn zero_or_negative_size_falls_back_to_default() {
        for g in [
            WindowGeometry { x: 0, y: 0, width: 0, height: 0, maximized: false },
            WindowGeometry { x: 0, y: 0, width: -100, height: 900, maximized: false },
        ] {
            let s = sanitize(g, WORK);
            assert_eq!(s.width, DEFAULT_GEOMETRY.width);
            assert_eq!(s.height, DEFAULT_GEOMETRY.height);
        }
    }

    #[test]
    fn work_area_smaller_than_minimum_still_fits() {
        let small_work = (0, 0, 640, 480);
        let g = WindowGeometry { x: 0, y: 0, width: 1600, height: 900, maximized: false };
        let s = sanitize(g, small_work);
        assert_eq!(s.width, 640);
        assert_eq!(s.height, 480);
    }

    #[test]
    fn well_formed_geometry_passes_through_unchanged() {
        let g = WindowGeometry { x: 100, y: 100, width: 1600, height: 900, maximized: false };
        assert_eq!(sanitize(g, WORK), g);
    }

    #[test]
    fn scaled_dpi_and_sliver_overlap_checks() {
        let g = WindowGeometry { x: 10, y: 10, width: 1000, height: 650, maximized: false };
        let scaled = sanitize_scaled(g, (0, 0, 3840, 2160), 1.5);
        assert_eq!(scaled.width, 1440);
        assert_eq!(scaled.height, 900);

        // Only 4px poking into work area is not usable
        let sliver = WindowGeometry { x: 2556, y: 100, width: 1200, height: 800, maximized: false };
        assert!(!has_usable_overlap(sliver, WORK));

        // Titlebar top dragged way above work area is not usable
        let buried_top = WindowGeometry { x: 200, y: -40, width: 1200, height: 800, maximized: false };
        assert!(!has_usable_overlap(buried_top, WORK));

        let usable = WindowGeometry { x: 200, y: 0, width: 1200, height: 800, maximized: false };
        assert!(has_usable_overlap(usable, WORK));
    }
}
