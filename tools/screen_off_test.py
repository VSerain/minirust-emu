#!/usr/bin/env python3
"""Checks playback with the screen off, in the emulator.

usage: screen_off_test.py IMAGE.IMG [--elf FIRMWARE.elf] [--shots DIR] [--stock]

Makes three tone tracks (01: 440 Hz 10 s, 02: 660 Hz 10 s, 03: 880 Hz 60 s) in a temporary
internal memory, starts the first one, turns the screen off, and drives the player blind:
track changes on their own, pause and resume, previous and next, volume, seeking, then
wakes the screen and waits for it to turn itself off. The sound produced tells which track
plays at each moment, so each step is checked by ear, so to speak: the tone heard, silence
when paused, no gap otherwise. Also checked: nothing sent to the panel and the backlight off
while the screen is off, and, with `--elf`, the firmware's own underrun counter.

`--stock` adapts the key timing to the original firmware (it indexes for longer at start-up,
and its screen sleeps by then), for comparison.
"""
import argparse, json, os, subprocess, sys, tempfile
import numpy as np

POWER, MINUS, PLUS, OK, MENU, BACK = range(6)
RATE = 48000
TONES = {440: '01', 660: '02', 880: '03'}
WINDOW = 0.25
TAP = 0.1


class Emulator:
    def __init__(self, image, internal, extra=()):
        self.p = subprocess.Popen(['./target/release/minirust-emu', image, '0', '--repl', '--internal', internal, *extra],
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1)
        self.marks = []

    def send(self, line):
        self.p.stdin.write(line + '\n')
        self.p.stdin.flush()
        reply = self.p.stdout.readline()
        if not reply.startswith('ok'):
            raise SystemExit(f'émulateur arrêté sur {line!r} : {reply!r}')
        return reply[2:].strip()

    def wait(self, s):
        self.send(f'wait {s}')

    def tap(self, key, after=0.6):
        self.send(f'hold {key} {TAP}')
        self.wait(after)

    def double(self, key, after=0.8):
        self.send(f'hold {key} {TAP}')
        self.wait(0.12)
        self.send(f'hold {key} {TAP}')
        self.wait(after)

    def hold(self, key, seconds, after=0.6):
        self.send(f'hold {key} {seconds}')
        self.wait(after)

    def usage(self):
        return json.loads(self.send('usage'))

    def mark(self, label):
        u = self.usage()
        self.marks.append((label, u))
        return u

    def i2c(self, path):
        self.send(f'trace {path}')
        return json.load(open(path))['i2c']


def make_tones(folder):
    for frequency, name in TONES.items():
        seconds = 60 if name == '03' else 10
        subprocess.run(['ffmpeg', '-loglevel', 'error', '-y', '-f', 'lavfi', '-i',
                        f'sine=frequency={frequency}:sample_rate={RATE}:duration={seconds}', '-ac', '2',
                        '-c:a', 'libmp3lame', '-b:a', '192k', f'{folder}/{name}.mp3'], check=True)


def tone_of(chunk):
    """440, 660, 880, 0 for silence, or -1 for something else."""
    if np.sqrt(np.mean(chunk.astype(np.float64) ** 2)) < 200:
        return 0
    spectrum = np.abs(np.fft.rfft(chunk * np.hanning(len(chunk))))
    peak = np.argmax(spectrum) * RATE / len(chunk)
    for f in TONES:
        if abs(peak - f) < 15:
            return f
    return -1


def timeline(pcm, start, end):
    """Tones in successive windows between two sample counters (stereo samples)."""
    left = pcm[0::2]
    a, b = start // 2, end // 2
    step = int(WINDOW * RATE)
    return [tone_of(left[i:i + step]) for i in range(a, b - step + 1, step)]


def summary(tones):
    out = []
    for t in tones:
        name = {0: 'silence', -1: '?'}.get(t, f'{t} Hz')
        if out and out[-1][0] == name:
            out[-1][1] += WINDOW
        else:
            out.append([name, WINDOW])
    return ' → '.join(f'{n} ({d:.1f} s)' for n, d in out)


def main():
    ap = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    ap.add_argument('image')
    ap.add_argument('--elf', help='ELF du firmware, pour lire son compteur de coupures')
    ap.add_argument('--shots', help="dossier où garder l'écran au rallumage")
    ap.add_argument('--stock', action='store_true')
    a = ap.parse_args()

    work = tempfile.mkdtemp(prefix='screen_off_')
    music = os.path.join(work, 'music')
    os.makedirs(music)
    make_tones(music)
    emu = Emulator(a.image, music)
    results = []

    def check(name, ok, detail=''):
        results.append(bool(ok))
        print(f'  [{"OK" if ok else "ÉCHEC"}] {name}' + (f' — {detail}' if detail else ''))

    # Démarrage, puis lecture du premier morceau : Fichiers, mémoire interne, morceau.
    if a.stock:
        emu.wait(40)
        emu.tap(POWER, 1)
        oks = 3
    else:
        emu.wait(3)
        oks = 3
    for key in [PLUS, PLUS] + [OK] * oks:
        emu.tap(key, 1.5)
    emu.wait(1)

    emu.mark('allumé')
    emu.tap(POWER, 0.4)
    off = emu.mark('éteint')
    emu.wait(21)
    emu.mark('enchaînement')
    emu.tap(OK, 3)
    emu.mark('pause')
    emu.tap(OK, 3)
    emu.mark('reprise')
    emu.double(MINUS, 3)
    emu.mark('précédent')
    emu.double(PLUS, 3)
    emu.mark('suivant')
    before_volume = emu.i2c(f'{work}/t1.json')
    emu.tap(PLUS, 3)
    volume_writes = [e for e in emu.i2c(f'{work}/t2.json') if e[1] in (0x090001, 0x090002)]
    emu.mark('volume')
    emu.hold(PLUS, 1.5, 2)
    emu.mark('avance')
    emu.tap(POWER, 1)
    on = emu.mark('rallumé')
    if a.shots:
        os.makedirs(a.shots, exist_ok=True)
        emu.send(f'shot {a.shots}/rallume.ppm')
    emu.wait(35)
    emu.mark('extinction auto')
    underruns = None
    if a.elf:
        nm = subprocess.run(['arm-none-eabi-nm', a.elf], capture_output=True, text=True).stdout
        sym = next((l.split()[0] for l in nm.splitlines() if 'health9UNDERRUNS' in l), None)
        if sym:
            underruns = int(emu.send(f'peek 0x{sym} 1').split()[0], 16)
    emu.send(f'audio {work}/pcm.raw')
    emu.p.stdin.write('quit\n')
    emu.p.stdin.close()
    emu.p.wait()

    pcm = np.fromfile(f'{work}/pcm.raw', dtype=np.int16)
    marks = dict(emu.marks)
    order = [m[0] for m in emu.marks]

    def span(first, second):
        return timeline(pcm, marks[first]['audio'], marks[second]['audio'])

    print('\nSon produit, étape par étape :')
    for first, second in zip(order, order[1:]):
        print(f'  {first} → {second} : {summary(span(first, second))}')

    print('\nVérifications :')
    seq = [t for t in span('éteint', 'enchaînement') if t]
    changes = [t for i, t in enumerate(seq) if i == 0 or t != seq[i - 1]]
    gaps = sum(1 for t in span('éteint', 'enchaînement')[1:] if t == 0)
    check('les morceaux s\'enchaînent écran éteint (440 → 660 → 880)', changes[:3] == [440, 660, 880], f'vu {changes}')
    check('aucun silence pendant l\'enchaînement', gaps <= 1, f'{gaps * WINDOW:.2f} s de silence')
    # En pause, la sortie s'arrête : moins d'une demi-seconde de son sur les 3 s d'attente.
    out = (marks['pause']['audio'] - marks['enchaînement']['audio']) / 2 / RATE
    check('Lecture met en pause', out < 0.8, f'{out:.2f} s de son après l\'appui')
    resumed = span('pause', 'reprise')[2:]
    check('Lecture reprend le même morceau', resumed and all(t == 880 for t in resumed), summary(resumed))
    previous = span('reprise', 'précédent')[-4:]
    # Mode de touches par défaut, comme l'origine : double Moins = suivant, double Plus =
    # précédent. Depuis le 03, le suivant boucle sur le 01.
    check('double Moins : morceau suivant (boucle sur 01)', all(t == 440 for t in previous), summary(previous))
    following = span('précédent', 'suivant')[-4:]
    check('double Plus : morceau précédent (boucle sur 03)', all(t == 880 for t in following), summary(following))
    check('Plus : le volume change', bool(volume_writes), f'{len(volume_writes)} écritures du volume dans les DAC')
    sought = span('volume', 'avance')
    check('Plus maintenu : le son continue', all(t == 880 for t in sought[-4:]), summary(sought[-4:]))
    # Jusqu'à l'appui qui rallume : la seconde qui suit compte le redessin de l'écran rallumé.
    last_dark = marks['avance']
    dark = {k: last_dark[k] - off[k] for k in ('frames', 'backlight', 'seconds')}
    check('rien n\'est envoyé à l\'écran éteint', dark['frames'] == 0, f'{dark["frames"]} envois')
    check('rétroéclairage éteint', dark['backlight'] < 0.6, f'{dark["backlight"]:.1f} s allumé sur {dark["seconds"]:.0f} s')
    end = marks['extinction auto']
    lit = end['backlight'] - on['backlight']
    check('l\'écran se rallume puis s\'éteint seul au bout de 30 s', 28 < lit < 33, f'allumé {lit:.1f} s sur 35')
    tail = [t for t in span('rallumé', 'extinction auto') if t]
    check('le son continue écran rallumé puis éteint', len(tail) > 0.8 * 35 / WINDOW, f'{len(tail) * WINDOW:.0f} s de son')
    if underruns is not None:
        check('aucune coupure comptée par le firmware', underruns == 0, f'{underruns}')
    print(f'\n{sum(results)}/{len(results)} vérifications réussies')
    sys.exit(0 if all(results) else 1)


if __name__ == '__main__':
    main()
