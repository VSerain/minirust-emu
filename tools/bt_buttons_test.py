#!/usr/bin/env python3
"""Checks the player's buttons while a Bluetooth headset is connected, in the emulator.

usage: bt_buttons_test.py IMAGE.IMG PAIRED.state [--elf FIRMWARE.elf]

PAIRED.state is the internal memory of a player paired with the emulated headset
(« Casque Emulateur »), saved with the REPL's `save` command: the firmware reconnects to it
at start-up. The same tone tracks as screen_off_test.py are played; each button is pressed
with the screen on, then again with the screen off, and its effect checked in the sound
produced and in the frames sent to the Bluetooth module (`CY` carries the headset volume).
The headset's own buttons are simulated too.
"""
import argparse, json, os, subprocess, sys, tempfile
import numpy as np
from screen_off_test import Emulator, make_tones, timeline, summary, POWER, MINUS, PLUS, OK, RATE, WINDOW


def main():
    ap = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    ap.add_argument('image')
    ap.add_argument('state')
    ap.add_argument('--elf')
    a = ap.parse_args()

    work = tempfile.mkdtemp(prefix='bt_buttons_')
    music = os.path.join(work, 'music')
    os.makedirs(music)
    make_tones(music)
    emu = Emulator(a.image, music, ['--load-state', a.state])
    results = []
    frames = []

    def check(name, ok, detail=''):
        results.append(bool(ok))
        print(f'  [{"OK" if ok else "ÉCHEC"}] {name}' + (f' — {detail}' if detail else ''))

    def bt(label):
        """Trames échangées avec le module depuis l'appel précédent."""
        emu.send(f'trace {work}/t.json')
        text = json.load(open(f'{work}/t.json'))['bt']
        frames.append((label, text))
        return text

    def volumes(text):
        return [f for f in text.split() if f.startswith('>CY')]

    def levels(text):
        """Niveaux envoyés au casque : `>CY0<XX>` porte le niveau en hexadécimal."""
        return [int(f[5:7], 16) for f in volumes(text) if f[4:5] == '<']

    emu.wait(4)
    connect = bt('démarrage')
    check('le casque se reconnecte au démarrage', '<CLOK' in connect or '<CHOK' in connect, connect[-60:])
    for key in [PLUS, PLUS, OK, OK, OK]:
        emu.tap(key, 1.5)
    emu.wait(1)
    start = bt('lecture')
    check('volume envoyé au casque au lancement', volumes(start), ' '.join(volumes(start)))

    for screen in ('allumé', 'éteint'):
        print(f'\nÉcran {screen} :')
        if screen == 'éteint':
            emu.tap(POWER, 1)
            bt('extinction')
        m0 = emu.mark(f'{screen} départ')
        emu.tap(OK, 2)
        m1 = emu.mark(f'{screen} pause')
        pause = bt('pause')
        out = (m1['audio'] - m0['audio']) / 2 / RATE
        check('Lecture : pause', out < 0.6, f'{out:.2f} s de son ; trames {" ".join(volumes(pause)) or "aucune"}')
        emu.tap(OK, 2)
        m2 = emu.mark(f'{screen} reprise')
        resume = bt('reprise')
        check('Lecture : reprise', (m2['audio'] - m1['audio']) / 2 / RATE > 1.2, f'trames {" ".join(volumes(resume)) or "aucune"}')
        # Le volume part à 30, la limite par défaut : Moins d'abord, puis Plus. Les clics sont
        # espacés pour ne pas faire un double clic. Écran allumé, le premier clic ouvre
        # l'écran de volume sans rien changer, comme l'origine.
        if screen == 'allumé':
            emu.tap(MINUS, 0.8)
        emu.tap(MINUS, 3.5 if screen == 'allumé' else 1.5)
        down = levels(bt('volume moins'))
        if screen == 'allumé':
            emu.tap(PLUS, 0.8)
        emu.tap(PLUS, 3.5 if screen == 'allumé' else 1.5)
        up = levels(bt('volume plus'))
        check('Moins puis Plus : volume du casque baissé puis remonté',
              down and up and down[-1] < up[-1], f'envoyé {down} puis {up}')
        emu.mark(f'{screen} avant suivant')
        emu.double(PLUS, 2.5)
        emu.mark(f'{screen} suivant')
        emu.double(MINUS, 2.5)
        emu.mark(f'{screen} précédent')
        emu.send('bt CB00')
        emu.wait(2.5)
        emu.mark(f'{screen} casque suivant')
        emu.send('bt CA00')
        emu.wait(2.5)
        emu.mark(f'{screen} casque précédent')
        emu.send('bt CC00')
        emu.wait(2)
        emu.mark(f'{screen} casque pause')
        emu.send('bt CC00')
        emu.wait(2)
        emu.mark(f'{screen} casque reprise')
        bt(f'fin {screen}')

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
    print('\nSon produit :')
    for first, second in zip(order, order[1:]):
        print(f'  {first} → {second} : {summary(timeline(pcm, marks[first]["audio"], marks[second]["audio"]))}')

    def tone_after(label, before):
        t = [x for x in timeline(pcm, marks[before]['audio'], marks[label]['audio'])[-4:]]
        return t

    print('\nChangements de morceau :')
    for screen in ('allumé', 'éteint'):
        for label, before, what in [('suivant', 'avant suivant', 'double Plus (précédent)'), ('précédent', 'suivant', 'double Moins (suivant)'),
                                    ('casque suivant', 'précédent', 'casque, suivant'), ('casque précédent', 'casque suivant', 'casque, précédent')]:
            prev = tone_after(f'{screen} {before}', order[order.index(f'{screen} {before}') - 1])
            now = tone_after(f'{screen} {label}', f'{screen} {before}')
            changed = bool(now) and bool(prev) and now[-1] not in (0, -1) and now[-1] != prev[-1]
            check(f'écran {screen}, {what} : le morceau change', changed, f'{summary(prev[-1:])} → {summary(now)}')
        p = marks[f'{screen} casque pause']['audio'] - marks[f'{screen} casque précédent']['audio']
        r = marks[f'{screen} casque reprise']['audio'] - marks[f'{screen} casque pause']['audio']
        check(f'écran {screen}, casque lecture/pause', p / 2 / RATE < 0.6 and r / 2 / RATE > 1.0,
              f'{p / 2 / RATE:.1f} s de son en pause, {r / 2 / RATE:.1f} s après reprise')
    if underruns is not None:
        check('aucune coupure comptée par le firmware', underruns == 0, f'{underruns}')
    print('\nTrames Bluetooth :')
    for label, text in frames:
        print(f'  {label} : {text[-120:] or "-"}')
    print(f'\n{sum(results)}/{len(results)} vérifications réussies')
    sys.exit(0 if all(results) else 1)


if __name__ == '__main__':
    main()
