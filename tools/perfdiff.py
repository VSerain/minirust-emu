#!/usr/bin/env python3
"""Compare the CPU and memory use of two firmwares on the same actions, in the emulator.

usage: perfdiff.py [--internal DIR] [--scale X] [--json FILE] [--shots DIR] ORIGINAL.IMG OURS.IMG

Both images go through the same scenarios, timed in emulated seconds (not instructions,
which would favour the slower clock): start-up, idle home screen, menu browsing, playback
screen on and off, pause. For each, the difference of the emulator's `usage` counters over
the measured window. `--scale` stretches the measured windows (1 = about 2 minutes of
emulated time per firmware; the original takes several minutes of host time).

What it can and cannot say about battery life: the emulator counts the work of the cores
exactly (busy time, clock, busy cycles), and the activity that wakes the other blocks
(storage, display, interrupts). It knows nothing of the power drawn by each: the screen
backlight, the DACs and the amplifier, identical in both firmwares, probably dominate. A
lower CPU work means a longer battery life only in proportion to the CPU's share.
"""
import argparse, json, subprocess, sys
from concurrent.futures import ThreadPoolExecutor

POWER, MINUS, PLUS, OK, MENU, BACK = range(6)
TAP = 0.1
LONG = 0.8
SETTLE = 40


def scenarios(scale):
    """(name, setup steps, measured steps). A step is ('wait', s) or ('key', key, hold, after)."""
    def keys(*seq, gap):
        return [('key', k, TAP, gap) for k in seq]
    return [
        ('Démarrage (10 s)', [], [('wait', 10)]),
        # Le premier démarrage indexe la mémoire : même attente pour les deux, assez longue
        # pour que chacun ait fini et que l'écran se soit éteint (délai par défaut 30 s). Le
        # bouton marche le rallume alors chez les deux.
        ('Accueil au repos', [('wait', SETTLE), ('check',)] + keys(POWER, gap=1), [('wait', 12)]),
        # De l'onglet Musique : Fichiers, mémoire interne, son dossier, premier morceau. La
        # fenêtre finit avant que l'écran ne s'éteigne de lui-même.
        ('Lecture MP3, écran allumé', keys(PLUS, PLUS, OK, OK, OK, OK, gap=1.5) + [('wait', 1)],
         [('wait', 15)]),
        ('Lecture MP3, écran éteint', keys(POWER, gap=1), [('wait', 30 * scale)]),
        ('Pause, écran éteint', keys(OK, gap=1), [('wait', 15 * scale)]),
        # Écran rallumé, Retour maintenu : retour à l'accueil, onglet Musique, puis les
        # réglages du système et un sous-menu.
        ('Parcours des menus', keys(POWER, gap=1) + [('key', BACK, LONG, 1.5)],
         keys(MINUS, MINUS, OK, MINUS, MINUS, MINUS, OK, MINUS, PLUS, BACK, PLUS, PLUS, OK, BACK, BACK, gap=0.7)
         + [('wait', 4 * scale)]),
    ]


class Emulator:
    def __init__(self, image, internal):
        cmd = ['./target/release/minirust-emu', image, '0', '--repl']
        if internal:
            cmd += ['--internal', internal]
        self.p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1)

    def send(self, line):
        self.p.stdin.write(line + '\n')
        self.p.stdin.flush()
        reply = self.p.stdout.readline()
        if not reply.startswith('ok'):
            raise SystemExit(f'émulateur arrêté sur {line!r} : {reply!r}')
        return reply[2:].strip()

    def check_quiet(self, window=2):
        """Vérifie que le stockage et le cœur 0 sont calmes, sinon la mesure n'a pas de sens."""
        a = self.usage()
        self.send(f'wait {window}')
        b = self.usage()
        self.quiet = (b['reads'] - a['reads']) / window < 50 and (b['busy0'] - a['busy0']) / window < 0.5

    def step(self, s):
        if s[0] == 'check':
            self.check_quiet()
        elif s[0] == 'wait':
            self.send(f'wait {s[1]}')
        else:
            _, key, hold, after = s
            self.send(f'hold {key} {hold}')
            self.send(f'wait {after}')

    def usage(self):
        return json.loads(self.send('usage'))

    def close(self):
        self.p.stdin.write('quit\n')
        self.p.stdin.close()
        self.p.wait()


def measure(image, internal, scale, label, shots):
    emu = Emulator(image, internal)
    results = []
    for n, (name, setup, measured) in enumerate(scenarios(scale)):
        for s in setup:
            emu.step(s)
        before = emu.usage()
        for s in measured:
            emu.step(s)
        after = emu.usage()
        if shots:
            emu.send(f'shot {shots}/{label}_{n}.ppm')
        results.append((name, before, after))
        print(f'  [{label}] {name} : fait', file=sys.stderr, flush=True)
    if not getattr(emu, 'quiet', True):
        print(f'  [{label}] ATTENTION : encore actif après {SETTLE} s de repos, l\'accueil est faussé', file=sys.stderr, flush=True)
    emu.close()
    return results


def metrics(before, after):
    d = {k: after[k] - before[k] for k in after}
    t = max(d['seconds'], 1e-9)
    return {
        'Fréquence moyenne (MHz)': d['mhz_seconds'] / t,
        'Cœur 0 occupé (%)': 100 * d['busy0'] / t,
        'Cœur 1 occupé (%)': 100 * d['busy1'] / t,
        'Travail CPU (M cycles/s)': d['busy_mcycles'] / t,
        'Interruptions (/s)': d['irq'] / t,
        'Secteurs lus (/s)': d['reads'] / t,
        'Secteurs écrits (/s)': d['writes'] / t,
        'Envois à l\'écran (/s)': d['frames'] / t,
        'Échanges I2C (/s)': d['i2c'] / t,
        'Rétroéclairage allumé (%)': 100 * d['backlight'] / t,
        'Horloges ouvertes (fin)': after['open_clocks'],
        'RAM système (Ko, fin)': after['ram0_kb'],
        'RAM cœur 1 (Ko, fin)': after['ram1_kb'],
    }


def fmt(v):
    return f'{v:,.1f}'.replace(',', ' ') if abs(v) < 1e5 else f'{v:,.0f}'.replace(',', ' ')


def main():
    ap = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    ap.add_argument('original')
    ap.add_argument('ours')
    ap.add_argument('--internal', help='dossier servant de mémoire interne (avec au moins un MP3)')
    ap.add_argument('--scale', type=float, default=1.0)
    ap.add_argument('--json', help='enregistre les mesures brutes')
    ap.add_argument('--shots', help="dossier où garder l'écran à la fin de chaque scénario, pour vérifier le parcours")
    a = ap.parse_args()

    with ThreadPoolExecutor(2) as pool:
        jobs = [pool.submit(measure, img, a.internal, a.scale, lbl, a.shots) for img, lbl in ((a.original, 'origine'), (a.ours, 'nous'))]
        original, ours = (j.result() for j in jobs)

    report = []
    total = {'origine': 0.0, 'nous': 0.0, 'secondes': 0.0}
    for (name, b0, a0), (_, b1, a1) in zip(original, ours):
        m0, m1 = metrics(b0, a0), metrics(b1, a1)
        report.append({'scenario': name, 'origine': m0, 'nous': m1})
        seconds = a0['seconds'] - b0['seconds']
        total['origine'] += m0['Travail CPU (M cycles/s)'] * seconds
        total['nous'] += m1['Travail CPU (M cycles/s)'] * seconds
        total['secondes'] += seconds
        print(f'\n## {name}  ({seconds:.0f} s)\n')
        print(f'| {"Mesure":<28} | {"Origine":>10} | {"Nous":>10} | {"Écart":>8} |')
        print(f'|{"-" * 30}|{"-" * 12}|{"-" * 12}|{"-" * 10}|')
        for k in m0:
            x, y = m0[k], m1[k]
            gap = f'{100 * (y - x) / x:+.0f} %' if x else ('=' if y == 0 else 'nouveau')
            print(f'| {k:<28} | {fmt(x):>10} | {fmt(y):>10} | {gap:>8} |')

    ratio = total['nous'] / total['origine'] if total['origine'] else float('nan')
    print(f'\n## Bilan\n')
    print(f'Travail CPU sur l\'ensemble ({total["secondes"]:.0f} s par firmware) : '
          f'{total["origine"]:,.0f} M cycles pour l\'origine, {total["nous"]:,.0f} pour nous, '
          f'soit {100 * (ratio - 1):+.0f} %.'.replace(',', ' '))
    print('Ce chiffre ne vaut gain d\'autonomie qu\'au prorata de la part du processeur dans la '
          'consommation : rétroéclairage, DAC et ampli, identiques des deux côtés, pèsent sans doute plus.')
    if a.json:
        json.dump({'scenarios': report, 'raw': {'origine': original, 'nous': ours}}, open(a.json, 'w'), ensure_ascii=False, indent=1)


main()
