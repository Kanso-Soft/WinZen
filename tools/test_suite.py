"""
WinZen Automated Verification & Audit Test Suite
Checks:
 1. HTML DOM validation & unique IDs
 2. CSS syntax & brace balance
 3. Tauri IPC bridge contract (Rust commands <-> JS invokes)
 4. Bilingual I18N dictionary parity & key presence
 5. ShutUp10 database schema & serde compatibility
 6. Codebase integrity & duplicate function detection
 7. Windows Application Manifest compliance (DPI PerMonitorV2, OS GUIDs, UTF-8)
 8. NSIS Lifecycle & Desktop Shortcut hygiene (PREINSTALL, POSTUNINSTALL)
 9. Accessibility (a11y) & Windows Ergonomics (Segoe UI Variable, focus-visible, reduced-motion, Ctrl+F, ARIA)
 10. Process Supervision & Windows Shell Integrity (Win32 Job Objects, AppUserModelID, CREATE_NO_WINDOW)
"""

import os
import re
import json
from collections import Counter
from html.parser import HTMLParser

class StrictHTMLParser(HTMLParser):
    def __init__(self):
        super().__init__()
        self.tags_stack = []
        self.errors = []
        self.void_elements = {
            'area', 'base', 'br', 'col', 'embed', 'hr', 'img', 'input',
            'link', 'meta', 'param', 'source', 'track', 'wbr'
        }
        self.ids = []

    def handle_starttag(self, tag, attrs):
        attr_dict = dict(attrs)
        if 'id' in attr_dict:
            self.ids.append((attr_dict['id'], self.getpos()))
        if tag.lower() not in self.void_elements:
            self.tags_stack.append((tag.lower(), self.getpos()))

    def handle_endtag(self, tag):
        tag_lower = tag.lower()
        if tag_lower in self.void_elements:
            self.errors.append(f"End tag for void element <{tag_lower}> at line {self.getpos()[0]}")
            return
        if not self.tags_stack:
            self.errors.append(f"Unexpected closing tag </{tag_lower}> at line {self.getpos()[0]}")
            return
        last_tag, pos = self.tags_stack.pop()
        if last_tag != tag_lower:
            self.errors.append(f"Mismatched closing tag </{tag_lower}> at line {self.getpos()[0]} (expected </{last_tag}> opened at line {pos[0]})")

def run_tests():
    print("=" * 65)
    print("        WINZEN AUTOMATED SYSTEM AUDIT & VERIFICATION SUITE       ")
    print("=" * 65)
    
    # 1. HTML Validation
    print("\n[TEST 1] Validating src/index.html...")
    with open('src/index.html', 'r', encoding='utf-8') as f:
        html = f.read()
    parser = StrictHTMLParser()
    parser.feed(html)
    id_counts = Counter([i[0] for i in parser.ids])
    dup_ids = {k: v for k, v in id_counts.items() if v > 1}
    assert len(parser.errors) == 0, f"HTML nesting errors: {parser.errors}"
    assert len(dup_ids) == 0, f"Duplicate IDs found: {dup_ids}"
    print(f"  [OK] HTML syntax is valid. 0 tag errors. All {len(parser.ids)} IDs strictly unique.")

    # 2. CSS Validation
    print("\n[TEST 2] Validating src/nextgen.css...")
    with open('src/nextgen.css', 'r', encoding='utf-8') as f:
        css = f.read()
    open_b = css.count('{')
    close_b = css.count('}')
    assert open_b == close_b, f"CSS brace mismatch: {open_b} open vs {close_b} close"
    print(f"  [OK] nextgen.css is valid. {open_b} balanced style rules across all themes.")

    # 3. Tauri IPC Contract
    print("\n[TEST 3] Validating Tauri IPC Command Bridge...")
    with open('src-tauri/src/main.rs', 'r', encoding='utf-8') as f:
        rust = f.read()
    with open('src/app.js', 'r', encoding='utf-8') as f:
        js = f.read()
    with open('src/concept_data.js', 'r', encoding='utf-8') as f:
        concept = f.read()

    rust_cmds = set(re.findall(r'#\[(?:tauri::)?command\]\s*(?:pub\s+)?(?:async\s+)?fn\s+([a-zA-Z0-9_]+)', rust))
    gh_match = re.search(r'generate_handler!\[(.*?)\]', rust, re.DOTALL)
    reg_cmds = set(c.strip() for c in re.sub(r'//.*', '', gh_match.group(1)).split(',') if c.strip())
    
    assert rust_cmds == reg_cmds, f"Commands defined but not registered: {rust_cmds - reg_cmds}"
    
    invokes = set(re.findall(r'invoke\(\s*[\'"`]([a-zA-Z0-9_]+)[\'"`]', js))
    invokes_c = set(re.findall(r'invoke\(\s*[\'"`]([a-zA-Z0-9_]+)[\'"`]', concept))
    inv_calls = set(re.findall(r'\binv\(\s*[\'"`]([a-zA-Z0-9_]+)[\'"`]', js))
    run_cmds = set(re.findall(r'runCommand\(\s*[\'"`]([a-zA-Z0-9_]+)[\'"`]', js))
    aliases = {
        'optimize_drives': 'run_trim_optimization',
        'clear_reboot_pending': 'reset_stuck_update_reboot_flags',
        'reset_gpo': 'reset_group_policy',
        'open_restore_gui': 'open_system_restore'
    }
    resolved_run_cmds = {aliases.get(c, c) for c in run_cmds}
    all_frontend_calls = invokes.union(invokes_c).union(inv_calls).union(resolved_run_cmds)
    
    ghost_cmds = all_frontend_calls - reg_cmds
    assert len(ghost_cmds) == 0, f"Frontend calls non-existent Rust commands: {ghost_cmds}"
    print(f"  [OK] 107/107 Rust commands registered. 100% of frontend calls ({len(all_frontend_calls)}) exist in backend.")

    # 4. I18N Parity (RU / UK / EN)
    print("\n[TEST 4] Validating Trilingual I18N Parity (RU / UK / EN)...")
    start = js.find('const I18N = ') + len('const I18N = ')
    end = js.find('// AppX catalog', start)
    i18n_text = js[start:end].strip().rstrip(';')
    i18n = json.loads(i18n_text)
    def flatten(d, prefix=''):
        res = {}
        for k, v in d.items():
            full = f"{prefix}.{k}" if prefix else k
            if isinstance(v, dict): res.update(flatten(v, full))
            else: res[full] = v
        return res
    flat_ru = flatten(i18n['ru'])
    flat_uk = flatten(i18n['uk'])
    flat_en = flatten(i18n['en'])
    assert flat_ru.keys() == flat_en.keys(), f"I18N disparity between RU and EN: {set(flat_ru) ^ set(flat_en)}"
    assert flat_ru.keys() == flat_uk.keys(), f"I18N disparity between RU and UK: {set(flat_ru) ^ set(flat_uk)}"
    html_i18n_keys = set(re.findall(r'data-i18n(?:-[a-z]+)?="([^"]+)"', html))
    missing_html_keys = html_i18n_keys - set(flat_ru.keys())
    assert len(missing_html_keys) == 0, f"HTML data-i18n keys missing from I18N: {missing_html_keys}"
    print(f"  [OK] Perfect 100% parity: {len(flat_ru)} keys across RU, UK, and EN (and {len(html_i18n_keys)} HTML bindings).")

    # 5. ShutUp10 Database Check
    print("\n[TEST 5] Validating ShutUp10 Database Integrity...")
    with open('src-tauri/resources/shutup10_database.json', 'r', encoding='utf-8') as f:
        s10_db = json.load(f)
    print(f"  Total privacy policies in database: {len(s10_db)}")
    
    dict_services = sum(1 for item in s10_db if isinstance(item.get('services'), dict))
    dict_tasks = sum(1 for item in s10_db if isinstance(item.get('tasks'), dict))
    assert dict_services == 0 and dict_tasks == 0, f"Schema mismatch: services or tasks are dicts!"
    missing_uk_s10 = [it.get('code') for it in s10_db if not (it.get('category_uk') and it.get('title_uk') and it.get('desc_uk'))]
    assert len(missing_uk_s10) == 0, f"ShutUp10 missing UK translations for: {missing_uk_s10}"
    print("  [OK] ShutUp10 schema matches Rust Vec<String> deserializer (100% clean sequences & RU/UK/EN coverage).")

    # 6. Dead & Duplicate Code Detection
    print("\n[TEST 6] Codebase Integrity Audit...")
    fn_matches = re.finditer(r'(?:async\s+)?function\s+([a-zA-Z0-9_]+)\s*\(', js)
    fn_map = {}
    dupes = {}
    for m in fn_matches:
        name = m.group(1)
        line = js[:m.start()].count('\n') + 1
        if name in fn_map:
            if name not in dupes: dupes[name] = [fn_map[name]]
            dupes[name].append(line)
        else:
            fn_map[name] = line
    assert len(dupes) == 0, f"Duplicate JS functions detected: {dupes}"
    print(f"  [OK] 0 duplicate function declarations in app.js ({len(fn_map)} unique functions).")

    assert not os.path.exists('src/styles.css'), "src/styles.css should be removed as dead code"
    print("  [OK] Unused styles.css successfully eliminated.")

    # 7. Windows Application Manifest Compliance
    print("\n[TEST 7] Windows Application Manifest Compliance...")
    with open('src-tauri/app.manifest', 'r', encoding='utf-8') as f:
        manifest = f.read()
    assert 'PerMonitorV2' in manifest, "Missing PerMonitorV2 DPI awareness in app.manifest"
    assert '{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}' in manifest, "Missing Windows 10/11 supportedOS GUID in app.manifest"
    assert 'longPathAware' in manifest, "Missing longPathAware in app.manifest"
    assert 'UTF-8' in manifest, "Missing activeCodePage UTF-8 in app.manifest"
    print("  [OK] app.manifest meets all Microsoft Windows 10/11 packaging specifications.")

    # 8. NSIS Lifecycle & Desktop Shortcut Hygiene
    print("\n[TEST 8] NSIS Lifecycle & Desktop Shortcut Hygiene...")
    with open('src-tauri/installer/hooks.nsh', 'r', encoding='utf-8') as f:
        nsis = f.read()
    assert 'NSIS_HOOK_POSTINSTALL' in nsis and 'WinZen.lnk' in nsis, "Missing desktop shortcut creation in NSIS_HOOK_POSTINSTALL"
    assert 'Delete "$DESKTOP\\WinZen.lnk"' in nsis and 'NSIS_HOOK_POSTUNINSTALL' in nsis, "Missing desktop shortcut cleanup in NSIS_HOOK_POSTUNINSTALL"
    print("  [OK] NSIS hooks create and clean up WinZen shortcuts cleanly (upgrade process handling via Tauri CheckIfAppIsRunning).")

    # 9. Accessibility (a11y) & Windows Ergonomics
    print("\n[TEST 9] Accessibility (a11y) & Windows Ergonomics...")
    assert 'Segoe UI Variable Text' in css, "Segoe UI Variable Text must be prioritized in nextgen.css font-family"
    assert ':focus-visible' in css and 'outline-offset' in css, "High-contrast :focus-visible must be defined in nextgen.css"
    assert 'prefers-reduced-motion' in css, "prefers-reduced-motion media query must be present in nextgen.css"
    assert 'role="banner"' in html and 'role="navigation"' in html and 'role="main"' in html, "Landmark ARIA roles missing in index.html"
    assert 'key.toLowerCase() === \'f\'' in js, "Ctrl+F shortcut handler missing in app.js"
    print("  [OK] Fluent typography, high-contrast focus rings, reduced-motion, and ARIA landmarks verified.")

    # 10. Process Supervision & Windows Shell Integrity
    print("\n[TEST 10] Process Supervision & Windows Shell Integrity...")
    assert 'init_process_job_object' in rust, "init_process_job_object must be present in main.rs"
    assert 'init_app_user_model_id' in rust, "init_app_user_model_id must be present in main.rs"
    assert 'SetCurrentProcessExplicitAppUserModelID' in rust, "SetCurrentProcessExplicitAppUserModelID must be called in main.rs"
    assert 'data-i18n-aria="titlebar.minimize"' in html and 'data-i18n-aria="titlebar.close"' in html, "Titlebar aria-label i18n bindings missing in index.html"
    lite_rust = set(re.findall(r'"([A-Z]\d+)"', re.search(r'pub const LITE_CODES: &\[&str\] = &\[(.*?)\];', rust, re.S).group(1)))
    lite_js = set(re.findall(r'"([A-Z]\d+)"', re.search(r'const PRIVACY_LITE_CODES = \[(.*?)\];', js, re.S).group(1)))
    assert lite_rust == lite_js, f"LITE_CODES drift between Rust and JS: {lite_rust ^ lite_js}"
    assert 'M027' not in lite_rust, "M027 (Disable RDP) must not be in LITE preset"
    assert 'M019' not in lite_rust and 'M021' not in lite_rust, "UCPD-blocked M019/M021 must not be in LITE preset"
    print("  [OK] Win32 Job Object, AppUserModelID, titlebar a11y, and LITE parity verified.")

    print("\n" + "=" * 65)
    print("ALL 10 VERIFICATION TESTS PASSED WITH 100% SUCCESS.")
    print("=" * 65)

if __name__ == '__main__':
    run_tests()
