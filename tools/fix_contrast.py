# -*- coding: utf-8 -*-
"""Автофиксер WCAG-контраста палитр WinZen (зелёная зона, Вектор №4).

Алгоритмически доводит токены тем из winzen.css до норм:
  --accent-solid  : белый текст >= 5.2:1 (запас на hover brightness 1.12)
  --text-muted    : >= 4.6:1 на худшей из поверхностей (surface-1/well/sidebar)
  --text-dim      : >= 3.2:1 на sidebar (малые капсы групп)
  --badge-*       : >= 4.6:1 на тинте над surface-1 и surface-2
Смешение: текстовые токены тянутся к --text-primary темы, solid — к чёрному,
бейджи — к белому; шаг 2%, значение снапится к hex. Правки вносятся только
внутри блока соответствующей темы.
"""
import io
import re

BASE = __file__.rsplit('tools', 1)[0]
CSS_PATH = BASE + 'src\\nextgen.css'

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
    h = h[1:]
    if len(h) == 3:
        h = ''.join(c * 2 for c in h)
    return tuple(int(h[i:i+2], 16) for i in (0, 2, 4))

def to_hex(rgb):
    return '#' + ''.join(f'{max(0, min(255, round(c))):02x}' for c in rgb)

def parse_rgba(s):
    m = re.match(r'rgba?\(\s*([\d.]+)[,\s]+([\d.]+)[,\s]+([\d.]+)(?:[,\s/]+([\d.]+))?\)', s.strip())
    if not m:
        return None
    a = float(m.group(4)) if m.group(4) is not None else 1.0
    return (float(m.group(1)), float(m.group(2)), float(m.group(3)), a)

def blend(fg, bg, t):
    return tuple(f + (b - f) * t for f, b in zip(fg, bg))

def parse_themes(css):
    out = []
    for m in re.finditer(r'(\[data-theme="([\w-]+)"\]|:root,\s*\n\s*\[data-theme="cyber-slate"\])[^\{]*\{([^}]+)\}', css):
        name = m.group(2) or 'cyber-slate'
        out.append((name, m.start(3), m.end(3), m.group(3)))
    return out

def mix_until(color, target, bg, minimum, direction='auto'):
    """Ищет t (0..0.9, шаг 0.02): mix(color,target,t) проходит контраст."""
    for step in range(1, 46):
        t = step * 0.02
        cand = blend(color, target, t)
        if contrast(cand, bg) >= minimum:
            return cand
    return None

def main():
    css = io.open(CSS_PATH, encoding='utf-8').read()
    themes = parse_themes(css)
    changes = []

    for name, s, e, block in themes:
        tk = dict(re.findall(r'--([\w-]+)\s*:\s*([^;]+);', block))

        def rgb_of(key, fb):
            v = tk.get(key, '')
            if v.startswith('#'):
                return parse_hex(v)
            rgba = parse_rgba(v)
            if rgba:
                canvas = parse_hex(tk['bg-canvas'])
                r, g, b, a = rgba
                return tuple(a * c + (1 - a) * cb for c, cb in zip((r, g, b), canvas))
            return fb

        s1 = rgb_of('surface-1', (30, 34, 44))
        s2 = rgb_of('surface-2', s1)
        well = rgb_of('surface-well', parse_hex(tk['bg-canvas']))
        sidebar = rgb_of('bg-sidebar', parse_hex(tk['bg-canvas']))
        text_primary = rgb_of('text-primary', (240, 244, 250))
        worst_text_bg = max([s1, well, sidebar], key=luminance)  # светлее фон — ниже контраст

        def fix_token(token, start, target, bgs, minimum):
            cur_hex = tk.get(token, '')
            if not cur_hex.startswith('#'):
                return
            cur = parse_hex(cur_hex)
            worst_bg = max(bgs, key=luminance)
            if contrast(cur, worst_bg) >= minimum:
                return
            fixed = mix_until(cur, target, worst_bg, minimum)
            if fixed is None:
                changes.append((name, token, cur_hex, None))
                return
            changes.append((name, token, cur_hex, to_hex(fixed)))

        # 1. accent-solid: белый текст >= 5.2 (запас под hover brightness 1.12)
        fix_token('accent-solid', None, (0, 0, 0), [(255, 255, 255)], 5.2)
        # 2. text-muted >= 4.6 на худшей поверхности
        fix_token('text-muted', None, text_primary, [s1, well, sidebar], 4.6)
        # 3. text-dim >= 3.2 на sidebar
        fix_token('text-dim', None, text_primary, [sidebar], 3.2)
        # 4. бейджи >= 4.6 на тинтах над s1 и s2
        for kind in ('safe', 'warn', 'danger', 'expert', 'neutral'):
            bgv = tk.get(f'badge-{kind}-bg', '')
            rgba = parse_rgba(bgv)
            tints = []
            for surf in (s1, s2):
                if rgba:
                    r, g, b, a = rgba
                    tints.append(tuple(a * c + (1 - a) * cs for c, cs in zip((r, g, b), surf)))
                else:
                    tints.append(surf)
            fix_token(f'badge-{kind}', None, (255, 255, 255), tints, 4.6)

    if not changes:
        print('Изменений не требуется.')
        return

    # Применить замены строго внутри блоков тем (с конца, чтобы офсеты не съехали)
    for name, token, old, new in sorted(changes, key=lambda c: -css.find(f'--{c[1]}: {c[2]};')):
        if new is None:
            print(f'!! [{name}] --{token}: не удалось подобрать значение')
            continue
        pat = f'--{token}: {old};'
        idx = css.find(pat)
        if idx == -1:
            print(f'!! [{name}] не найдено {pat}')
            continue
        css = css[:idx] + f'--{token}: {new};' + css[idx + len(pat):]
        print(f'[{name}] --{token}: {old} -> {new}')

    io.open(CSS_PATH, 'w', encoding='utf-8', newline='\n').write(css)
    print(f'Всего правок: {len(changes)}')

if __name__ == '__main__':
    main()
