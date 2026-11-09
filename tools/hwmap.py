#!/usr/bin/env python3
"""Turns explorer traces into docs/HARDWARE_MAP.md.
usage: hwmap.py IMG OUT.md TOUR_DIR:LOG [TOUR_DIR:LOG ...]
"""
import collections, json, os, re, struct, sys

BLOCKS = [
    (0x40030000, 'I2S1 (audio)'), (0x40040000, 'I2C0 (DAC)'), (0x40050000, 'I2C1'), (0x40060000, 'I2C2'),
    (0x40090000, 'ACODEC / PLL audio'), (0x400B0000, 'UART1 (Bluetooth)'), (0x400C0000, 'UART debug'), (0x400D0000, 'SARADC'), (0x400F0000, 'PWM'),
    (0x40110000, 'Mailbox'), (0x40120000, 'Bloc 0x4012'), (0x40160000, 'GPIO0'), (0x40170000, 'GPIO1'), (0x40180000, 'CRU'),
    (0x50010000, 'GRF'), (0x50020000, 'PMU ?'), (0x50030000, 'GPIO2'), (0x60000000, 'DMAC'), (0x60010000, 'IMDCT'),
    (0x60020000, 'SD'), (0x60030000, 'eMMC'), (0x60050000, 'Synthese MPEG'), (0x60070000, 'VOP (ecran)'),
    (0x01060000, 'LPC FLAC'), (0x01070000, 'DMA coeur 1'),
]
NAMES = dict((b, n) for b, n in BLOCKS)


def block(a):
    return NAMES.get(a & 0xFFFF0000, f'Inconnu 0x{a >> 16:04X}')


img = open(sys.argv[1], 'rb').read()
row = struct.unpack_from('<8I', img, 0x208)
code = img[0x200 + row[0] - 0x03050000:][:row[2]]


def function_of(pc):
    """Nearest function prologue before pc in the resident code."""
    if not 0x03050000 <= pc < 0x03050000 + len(code):
        return None
    o = (pc - 0x03050000) & ~1
    for back in range(0, 0x600, 2):
        i = o - back
        if i < 0:
            break
        h = code[i] | code[i + 1] << 8
        if h & 0xFF00 == 0xB500 or h == 0xE92D:
            return 0x03050000 + i
    return None


steps = []
for spec in sys.argv[3:]:
    d, log = spec.split(':')
    labels = {}
    for line in open(log):
        m = re.match(r'(\d{3}) (.*?) (\d+) MHz', line)
        if m:
            labels[m.group(1)] = m.group(2)
    for name in sorted(labels):
        p = f'{d}/{name}.json'
        if os.path.exists(p):
            try:
                steps.append((os.path.basename(d), name, labels[name], json.load(open(p))))
            except ValueError:
                pass

regs = collections.defaultdict(lambda: {'r': 0, 'w': 0, 'last': 0, 'funcs': collections.Counter(), 'steps': set()})
for tour, name, label, t in steps:
    for core, a, pc, r, w, v in t['access']:
        e = regs[a]
        e['r'] += r
        e['w'] += w
        if w:
            e['last'] = v
        f = function_of(pc)
        e['funcs'][(core, f if f else pc, f is None)] += r + w
        e['steps'].add((tour, name))

total = len(steps)
background = {a for a, e in regs.items() if len(e['steps']) > total * 0.5}

o = ['# Cartographie matérielle', '',
     'Généré par `tools/hwmap.py` à partir de visites automatiques du firmware d\'origine.',
     f'{total} actions observées, {len(regs)} registres touchés.', '',
     'Les adresses de fonctions sont estimées (prologue le plus proche). Une adresse marquée `*` est dans un overlay.',
     '', '## Par action', '',
     'Blocs et registres touchés en plus de l\'activité de fond (registres vus dans plus de la moitié des actions).', '',
     '| Action | Blocs | I2C DAC | Mailbox | Stockage |', '|---|---|---|---|---|']
for tour, name, label, t in steps:
    blocks = collections.Counter()
    for core, a, pc, r, w, v in t['access']:
        if a not in background:
            blocks[block(a)] += r + w
    dac = len(t['i2c'])
    mail = len(t['mail'])
    disk = len(t['mmc'])
    txt = ', '.join(k for k, _ in blocks.most_common(5)) or '-'
    o.append(f'| {label} | {txt} | {dac or ""} | {mail or ""} | {disk or ""} |')

o += ['', '## Par périphérique', '']
for base, title in BLOCKS + [(None, 'Autres')]:
    items = [(a, e) for a, e in sorted(regs.items()) if (a & 0xFFFF0000) == base or (base is None and (a & 0xFFFF0000) not in NAMES)]
    if not items:
        continue
    o += [f'### {title}' + (f' `0x{base:08X}`' if base else ''), '', '| Registre | Lectures | Écritures | Dernière valeur | Fonctions |', '|---|---|---|---|---|']
    for a, e in items:
        fs = ', '.join(f'c{c}:`{f:08X}`' + ('*' if ov else '') for (c, f, ov), _ in e['funcs'].most_common(3))
        o.append(f'| `0x{a:08X}` | {e["r"]} | {e["w"]} | `0x{e["last"]:08X}` | {fs} |')
    o.append('')

dac = collections.Counter()
for *_, t in steps:
    for a, m, v in t['i2c']:
        dac[m] += 1
o += ['## Registres DAC écrits', '', '| MAP | Écritures |', '|---|---|'] + [f'| `0x{m:06X}` | {c} |' for m, c in sorted(dac.items())] + ['']
mail = collections.Counter()
for *_, t in steps:
    for d, n, c, v in t['mail']:
        mail[('A→B' if d == 0 else 'B→A', n, c)] += 1
o += ['## Messages entre cœurs', '', '| Sens | Canal | Commande | Nombre |', '|---|---|---|---|'] + [f'| {a} | {b} | {c} | {k} |' for (a, b, c), k in sorted(mail.items())] + ['']
open(sys.argv[2], 'w').write('\n'.join(o))
print(total, 'actions', len(regs), 'registres', len(o), 'lignes')
print('inconnus:', sorted({hex(a >> 16) for a in regs if (a & 0xFFFF0000) not in NAMES}))
