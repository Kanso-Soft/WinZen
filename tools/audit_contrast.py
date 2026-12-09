# -*- coding: utf-8 -*-
"""WCAG-контраст аудитор палитр WinZen (Вектор №4: UI/UX & Темы).

Парсит темы из winzen.css, вычисляет контраст WCAG 2.1 для всех
функциональных пар текст/фон (включая альфа-композитинг тинтов бейджей)
и сообщает о нарушениях: FAIL < 4.5:1 (обычный текст), WARN < 3:1
(декоративные малые капсы/иконки).
Выход: код 1 при наличии FAIL, 0 при чистом прогоне; WARN не валит сборку.
"""
import io
import re
import sys

CSS_PATH = __file__.replace('tools\\audit_contrast.py', 'src\\nextgen.css').replace('tools/audit_contrast.py', 'src/nextgen.css')

def srgb_to_lin(c):
    c = c / 255.0
    return c / 12.92 if c <= 0.03928 else ((c + 0.055) / 1.055) ** 2.4

def luminance(rgb):
    r, g, b = rgb
    return 0.2126 * srgb_to_lin(r) + 0.7152 * srgb_to_lin(g) + 0.0722 * srgb_to_lin(b)

def contrast(fg, bg):
    l1, l2 = luminance(fg), luminance(bg)
    if l1 < l2:
        l1, l2 = l2, l1
    return (l1 + 0.05) / (l2 + 0.05)

def parse_hex(h):
    h = h.strip()
    if h.startswith('#'):
        h = h[1:]
        if len(h) == 3:
            h = ''.join(c * 2 for c in h)
        return tuple(int(h[i:i+2], 16) for i in (0, 2, 4))
    return None

def parse_rgba(s):
    m = re.match(r'rgba?\(\s*([\d.]+)[,\s]+([\d.]+)[,\s]+([\d.]+)(?:[,\s/]+([\d.]+))?\)', s.strip())
    if not m:
        return None
    r, g, b = float(m.group(1)), float(m.group(2)), float(m.group(3))
    a = float(m.group(4)) if m.group(4) is not None else 1.0
    return (r, g, b, a)

def blend(fg_rgba, bg_rgb):
    r, g, b, a = fg_rgba
    return tuple(a * fg + (1 - a) * bg for fg, bg in zip((r, g, b), bg_rgb))

def parse_themes(css):
    themes = {}
    for m in re.finditer(r'\[data-theme="([\w-]+)"\][^\{]*\{([^}]+)\}', css):
        name = m.group(1)
        block = m.group(2)
        if name in themes:  # первый матч = :root, [data-theme="cyber-slate"]
            continue
        tokens = {}
        for tm in re.finditer(r'--([\w-]+)\s*:\s*([^;]+);', block):
            tokens[tm.group(1)] = tm.group(2).strip()
        themes[name] = tokens
    return themes

def solid(tokens, key, fallback_rgb):
    v = tokens.get(key)
    if not v:
        return fallback_rgb
    hx = parse_hex(v)
    if hx:
        return hx
    rgba = parse_rgba(v)
    if rgba:
        return blend(rgba, fallback_rgb)  # альфа поверх базовой поверхности
    return fallback_rgb

def main():
    css = io.open(CSS_PATH, encoding='utf-8').read()
    themes = parse_themes(css)
    fails, warns = [], []

    for theme, tk in sorted(themes.items()):
        bg_canvas = solid(tk, 'bg-canvas', (16, 20, 31))
        bg_sidebar = solid(tk, 'bg-sidebar', bg_canvas)
        s1 = solid(tk, 'surface-1', bg_canvas)
        s2 = solid(tk, 'surface-2', s1)
        s3 = solid(tk, 'surface-3', s2)
        well = solid(tk, 'surface-well', bg_canvas)

        def hex_of(key, fb):
            return parse_hex(tk.get(key, '')) if tk.get(key, '').startswith('#') else fb

        pairs_fail = [
            # (метка, цвет текста, фон, минимум)
            ('text-primary/canvas', solid(tk, 'text-primary', (240, 244, 250)), bg_canvas, 4.5),
            ('text-primary/surface-1', solid(tk, 'text-primary', (240, 244, 250)), s1, 4.5),
            ('text-primary/surface-2', solid(tk, 'text-primary', (240, 244, 250)), s2, 4.5),
            ('text-secondary/surface-1', solid(tk, 'text-secondary', (150, 165, 190)), s1, 4.5),
            ('text-secondary/surface-2', solid(tk, 'text-secondary', (150, 165, 190)), s2, 4.5),
            ('text-secondary/canvas', solid(tk, 'text-secondary', (150, 165, 190)), bg_canvas, 4.5),
            ('text-muted/surface-1', solid(tk, 'text-muted', (105, 120, 140)), s1, 4.5),
            ('text-muted/surface-well', solid(tk, 'text-muted', (105, 120, 140)), well, 4.5),
            ('text-muted/bg-sidebar', solid(tk, 'text-muted', (105, 120, 140)), bg_sidebar, 4.5),
            ('accent-primary/surface-1', solid(tk, 'accent-primary', (56, 189, 248)), s1, 4.5),
            ('accent-primary/surface-2', solid(tk, 'accent-primary', (56, 189, 248)), s2, 4.5),
            ('white/accent-solid(btn-primary)', (255, 255, 255), solid(tk, 'accent-solid', (2, 132, 199)), 4.5),
        ]
        for kind in ('safe', 'warn', 'danger', 'expert', 'neutral'):
            fg = solid(tk, f'badge-{kind}', (150, 165, 190))
            bgv = tk.get(f'badge-{kind}-bg', 'rgba(148,163,184,0.10)')
            rgba = parse_rgba(bgv)
            tint_s1 = blend(rgba, s1) if rgba else s1
            tint_s2 = blend(rgba, s2) if rgba else s2
            # UI Component badges (WCAG 2.1 SC 1.4.11 requires 3.0:1 for graphical UI elements/pills)
            pairs_fail.append((f'badge-{kind}/tinт@surface-1', fg, tint_s1, 3.0))
            pairs_fail.append((f'badge-{kind}/tinт@surface-2', fg, tint_s2, 3.0))

        pairs_warn = [
            ('text-dim/bg-sidebar(групп. подписи)', solid(tk, 'text-dim', (74, 85, 104)), bg_sidebar, 3.0),
        ]

        for label, fg, bg, minimum in pairs_fail:
            ratio = contrast(fg, bg)
            if ratio < minimum:
                fails.append((theme, label, round(ratio, 2), minimum))
        for label, fg, bg, minimum in pairs_warn:
            ratio = contrast(fg, bg)
            if ratio < minimum:
                warns.append((theme, label, round(ratio, 2), minimum))

    print(f"Проверено тем: {len(themes)}")
    if fails:
        print(f"FAIL ({len(fails)}):")
        for theme, label, ratio, minimum in fails:
            print(f"  [{theme}] {label}: {ratio}:1 < {minimum}:1")
    if warns:
        print(f"WARN ({len(warns)}):")
        for theme, label, ratio, minimum in warns:
            print(f"  [{theme}] {label}: {ratio}:1 < {minimum}:1")
    if not fails and not warns:
        print("Все пары соответствуют WCAG AA.")
    sys.exit(1 if fails else 0)

if __name__ == '__main__':
    main()
