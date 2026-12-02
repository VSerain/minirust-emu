#!/usr/bin/env python3
"""Differential test: random Thumb-2 instructions, Unicorn vs minirust-emu-core."""
import random, struct, subprocess, sys, collections
import numpy as np
from unicorn import *
from unicorn.arm_const import *
from capstone import Cs, CS_ARCH_ARM, CS_MODE_THUMB, CS_MODE_MCLASS

BASE, SIZE = 0x01000000, 0x10000
N = int(sys.argv[1]) if len(sys.argv) > 1 else 200000
BIN = sys.argv[2]
random.seed(int(sys.argv[3]) if len(sys.argv) > 3 else 1)
pattern = bytes(((i * 2654435761) & 0xFFFFFFFF) >> 13 & 0xFF for i in range(SIZE))
PAT = np.frombuffer(pattern, dtype=np.uint8)
cs = Cs(CS_ARCH_ARM, CS_MODE_THUMB | CS_MODE_MCLASS)
SKIP = ('svc', 'bkpt', 'udf', 'wfi', 'wfe', 'sev', 'cps', 'msr', 'mrs', 'it', 'ldrex', 'strex',
        'clrex', 'ldrt', 'strt', 'ldrbt', 'strbt', 'ldrht', 'strht', 'ldrsbt', 'ldrsht', 'pld', 'pli',
        'yield', 'nop', 'dmb', 'dsb', 'isb', 'hint')
REGS = [UC_ARM_REG_R0 + i for i in range(13)]
def fresh():
    u = Uc(UC_ARCH_ARM, UC_MODE_THUMB | UC_MODE_MCLASS)
    u.ctl_set_cpu_model(UC_CPU_ARM_CORTEX_M3)
    u.mem_map(BASE, SIZE)
    return u
uc = fresh()

def rnd_reg():
    k = random.random()
    if k < .55:
        return BASE + 0x1000 + random.randrange(0, 0x5000) * 2 // 2 & ~3
    if k < .7:
        return random.choice([0, 1, 2, 31, 32, 33, 0x7FFFFFFF, 0x80000000, 0xFFFFFFFF])
    return random.getrandbits(32)

def rnd_code():
    while True:
        k = random.random()
        h = random.getrandbits(16)
        if k < .6:
            h = 0xE800 | (h & 0x17FF)
            if (h >> 11) < 0x1D:
                continue
            raw = struct.pack('<HH', h, random.getrandbits(16))
        else:
            if h >> 11 >= 0x1D:
                continue
            raw = struct.pack('<H', h)
        ins = list(cs.disasm(raw, BASE + 0x8000, 1))
        if not ins or ins[0].size != len(raw):
            continue
        m = ins[0].mnemonic.split('.')[0]
        if raw[1] & 0xEC == 0xEC and len(raw) == 4:
            continue  # coprocessor / FP space
        if m.startswith(('v', 'q', 'uq', 'sh', 'uh', 'smla', 'smlsd', 'smus', 'smuad', 'smmul', 'smmla', 'smmls', 'smlaw',
                         'smul', 'sadd', 'ssub', 'uadd', 'usub', 'sasx', 'ssax', 'uasx', 'usax', 'sel', 'usad', 'usada',
                         'pkh', 'sxta', 'uxta', 'sxtb16', 'uxtb16', 'ssat16', 'usat16', 'crc', 'sha', 'aes', 'ldc', 'stc',
                         'cdp', 'mcr', 'mrc', 'lda', 'stl', 'sg', 'tt', 'bxj', 'hvc', 'smc', 'eret', 'dbg', 'sev', 'setend')) and m not in ('smull', 'smlal'):
            continue
        if m in SKIP or m.startswith('it') or ('pc' in ins[0].op_str and m.startswith(('ldm', 'pop', 'stm', 'push'))):
            continue
        return raw + b'\x00\xbf' * ((8 - len(raw)) // 2), ins[0]

cases, expected, descs = [], [], []
BATCH = 2048
CODE0 = 0x8000
while len(cases) < N:
    uc = fresh()
    batch = [rnd_code() for _ in range(BATCH)]
    img = bytearray(pattern)
    for i, (code, _) in enumerate(batch):
        img[CODE0 + i * 8:CODE0 + i * 8 + 8] = code
    base_mem = np.frombuffer(bytes(img), dtype=np.uint8)
    uc.mem_write(BASE, bytes(img))
    for i, (code, ins) in enumerate(batch):
        pc = BASE + CODE0 + i * 8
        regs = [rnd_reg() for _ in range(13)]
        sp = BASE + 0x6000 + random.randrange(0, 0x400) * 4
        fl = random.getrandbits(4) << 28
        for r, v in zip(REGS, regs):
            uc.reg_write(r, v)
        uc.reg_write(UC_ARM_REG_SP, sp)
        uc.reg_write(UC_ARM_REG_LR, 0x01001001)
        uc.reg_write(UC_ARM_REG_XPSR, fl | 1 << 24)
        ok = True
        try:
            uc.emu_start(pc | 1, 0, count=1)
        except UcError:
            ok = False
        mem = np.frombuffer(bytes(uc.mem_read(BASE, SIZE)), dtype=np.uint8)
        changed = np.nonzero(mem != base_mem)[0].tolist()
        s_ = 0
        for a_ in changed:
            s_ = (s_ * 31 + (a_ ^ (int(mem[a_]) << 16))) & 0xFFFFFFFF
            uc.mem_write(BASE + a_, bytes([int(base_mem[a_])]))
        # record every slot so batches stay aligned with the Rust side
        out = [uc.reg_read(UC_ARM_REG_R0 + k) for k in range(13)] + [uc.reg_read(UC_ARM_REG_SP), uc.reg_read(UC_ARM_REG_LR), uc.reg_read(UC_ARM_REG_PC)]
        x = uc.reg_read(UC_ARM_REG_XPSR) & 0xF0000000
        cases.append(struct.pack('<13I', *regs) + struct.pack('<II', sp, fl) + code + struct.pack('<I', pc))
        expected.append((out, x, s_) if ok else None)
        descs.append(f'{ins.bytes.hex()} {ins.mnemonic} {ins.op_str}')

res = subprocess.run([BIN], input=b''.join(cases), capture_output=True).stdout
bad, crash = collections.Counter(), collections.Counter()
ex = {}
skipped = 0
for i, e in enumerate(expected):
    if e is None:
        skipped += 1
        continue
    out, x, s = e
    g = struct.unpack_from('<19I', res, i * 76)
    m = descs[i].split()[1]
    if g[18]:
        crash[m] += 1
        ex.setdefault('C' + m, descs[i])
        continue
    diff = [k for k in range(16) if g[k] != out[k]]
    if g[16] != x:
        diff.append('flags')
    if g[17] != s:
        diff.append('mem')
    if diff:
        bad[m] += 1
        if m not in ex:
            ex[m] = f'{descs[i]} diff={diff} in={[hex(v) for v in struct.unpack_from("<14I", cases[i])]} fl={struct.unpack_from("<I", cases[i], 56)[0]>>28:x} got={[hex(g[k]) if k != "x" else 0 for k in diff if isinstance(k, int)]} exp={[hex(out[k]) for k in diff if isinstance(k, int)]} gf={g[16]>>28:x} ef={x>>28:x}'
print('cases', len(expected) - skipped, 'skipped', skipped, 'mismatch', sum(bad.values()), 'crash', sum(crash.values()))
for m, c in bad.most_common(25):
    print(' ', c, ex[m])
for m, c in crash.most_common(25):
    print('  CRASH', c, ex['C' + m])
