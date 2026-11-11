#!/usr/bin/env python3
"""Compare the hardware state left by two firmwares, from `mmlog` traces of the emulator.

usage: hwdiff.py STOCK.txt [STOCK2.txt...] -- OURS.txt [OURS2.txt...]

Traces come from the REPL (`mmio 1`, run, `mmlog FILE`); give several per firmware, in
order, to cover a longer run. The emulator ignores clock gates and pin functions, so a
firmware can work there and not on the player: this lists
- the clocks and resets (CRU) the stock firmware opens and the other leaves closed, with
  the time and code address of the stock write;
- the other registers whose final state differs. GRF and CRU gates are written through a
  mask (top half picks the bits), so their state is rebuilt write by write.
"""
import re, sys

LINE = re.compile(r'\[(\d)\] (\w+) W (\w+) = (\w+)(?: @([\d.]+))?')
CRU_GATES = range(0x40180080, 0x401800D0, 4)


def masked(a):
    return 0x50010000 <= a < 0x50020000 or a in CRU_GATES


def replay(paths):
    state, opened = {}, {}
    for path in paths:
        for line in open(path):
            m = LINE.match(line)
            if not m:
                continue
            a, v = int(m[3], 16), int(m[4], 16)
            if masked(a):
                mask = v >> 16
                old = state.get(a, 0)
                new = (old & ~mask | v & 0xFFFF & mask) & 0xFFFF
                for bit in range(16):
                    if old >> bit & 1 and not new >> bit & 1:
                        opened[(a, bit)] = (m[5], m[2])
                state[a] = new
            else:
                state[a] = v
    return state, opened


def main():
    args = sys.argv[1:]
    split = args.index('--')
    stock, stock_opened = replay(args[:split])
    ours, _ = replay(args[split + 1:])
    print('Horloges ou resets ouverts par l\'origine, fermés ici :')
    for a in CRU_GATES:
        closed = ours.get(a, 0) & ~stock.get(a, 0)
        for bit in range(16):
            if closed >> bit & 1:
                when, pc = stock_opened.get((a, bit), ('?', '?'))
                print(f'  {a:08x} bit {bit:2}  (origine : {when} s, pc {pc})')
    print('Autres registres d\'état différent (hors 0x6000_0000 et au-delà, non tracés) :')
    for a in sorted(set(stock) | set(ours)):
        if a in CRU_GATES or 0x40180000 <= a < 0x40180080:
            continue
        if stock.get(a) != ours.get(a):
            fmt = lambda x: f'{x:08x}' if x is not None else '   -    '
            print(f'  {a:08x} origine {fmt(stock.get(a))}  ici {fmt(ours.get(a))}')


main()
