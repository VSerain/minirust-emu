#!/usr/bin/env python3
"""Drives the emulator through a tour, saving a screen and a hardware trace per step.

usage: explore.py TOUR.txt OUT_DIR IMG [minirust-emu options...]
Tour lines: `key_name[!][@N] [label]` (`!` long press, `@N` capture N million instructions
after the release instead of the usual delay), `wait N` (millions of instructions), `audio FILE` (raw 16-bit
stereo received by the DACs so far), `touched FILE` (addresses outside the RAM accessed so far),
`ramuse FILE` (which 4 KB pages of RAM hold data), `unknown FILE` (accesses outside the RAM
and every block the stock firmware uses), `save FILE` (internal memory, for --load-state) or `# comment`.
"""
import json, os, subprocess, sys, zlib, struct

KEYS = {'power': 0, 'moins': 1, 'plus': 2, 'ok': 3, 'menu': 4, 'retour': 5}
STEP = 230_000_000
HOLD = 30_000_000


def png(ppm, path, scale=1):
    parts = open(ppm, 'rb').read().split(b'\n', 3)
    w, h = map(int, parts[1].split())
    px = parts[3]
    rows = b''.join(b'\0' + px[y * w * 3:(y + 1) * w * 3] for y in range(h))
    def ch(t, b):
        return struct.pack('>I', len(b)) + t + b + struct.pack('>I', zlib.crc32(t + b))
    open(path, 'wb').write(b'\x89PNG\r\n\x1a\n' + ch(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 2, 0, 0, 0)) + ch(b'IDAT', zlib.compress(rows)) + ch(b'IEND', b''))


def main():
    tour, out, img = sys.argv[1:4]
    os.makedirs(out, exist_ok=True)
    cmd = ['./target/release/minirust-emu', img, '0', '--repl'] + sys.argv[4:]
    p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1)

    def send(line):
        p.stdin.write(line + '\n')
        p.stdin.flush()
        r = p.stdout.readline()
        if not r.startswith('ok'):
            raise SystemExit(f'emulator stopped on {line!r}: {r!r}')

    steps = []
    n = 0
    def snapshot(label):
        nonlocal n
        name = f'{n:03d}'
        send(f'shot {out}/{name}.ppm')
        send(f'trace {out}/{name}.json')
        png(f'{out}/{name}.ppm', f'{out}/{name}.png')
        t = json.load(open(f'{out}/{name}.json'))
        steps.append({'n': n, 'label': label, 'halt': t['halt'], 'off': t['off'], 'fault': t['fault'], 'hz': t['hz']})
        print(name, label, t['hz'] // 1000000, 'MHz', t['halt'], t['fault'][:60], flush=True)
        n += 1

    send('run 1000000000')
    snapshot('boot')
    for raw in open(tour):
        line = raw.split('#')[0].strip()
        if not line:
            continue
        word, _, rest = line.partition(' ')
        if word == 'save':
            send(f'save {rest.strip()}')
            continue
        if word in ('audio', 'touched', 'ramuse', 'unknown'):
            send(f'{word} {out}/{rest.strip()}')
            continue
        if word == 'wait':
            send(f'run {int(float(rest.split()[0]) * 1000000)}')
            snapshot('attente ' + rest)
            continue
        word, _, after = word.partition('@')
        long_press = word.endswith('!')
        key = word.rstrip('!')
        send(f'press {KEYS[key]} {300_000_000 if long_press else HOLD}')
        send(f'run {int(float(after) * 1000000) if after else STEP}')
        snapshot(rest or word)
    json.dump(steps, open(f'{out}/steps.json', 'w'), ensure_ascii=False, indent=1)
    p.stdin.write('quit\n')
    p.stdin.close()


main()
