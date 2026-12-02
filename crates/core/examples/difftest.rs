//! Runs single-instruction cases produced by tools/difftest.py and prints the
//! resulting state so it can be compared against Unicorn.
use minirust_emu_core::cpu::{Bus, Cpu};
use std::io::{Read, Write};

const BASE: u32 = 0x0100_0000;
const SIZE: usize = 0x10000;

struct Mem(Vec<u8>);
impl Mem {
    fn i(&self, a: u32) -> usize {
        (a.wrapping_sub(BASE) as usize) % SIZE
    }
}
impl Bus for Mem {
    fn read8(&mut self, _: u8, a: u32) -> u8 { self.0[self.i(a)] }
    fn read16(&mut self, c: u8, a: u32) -> u16 {
        self.read8(c, a) as u16 | (self.read8(c, a + 1) as u16) << 8
    }
    fn read32(&mut self, c: u8, a: u32) -> u32 {
        self.read16(c, a) as u32 | (self.read16(c, a + 2) as u32) << 16
    }
    fn write8(&mut self, _: u8, a: u32, v: u8) { let i = self.i(a); self.0[i] = v; }
    fn write16(&mut self, c: u8, a: u32, v: u16) {
        self.write8(c, a, v as u8); self.write8(c, a + 1, (v >> 8) as u8);
    }
    fn write32(&mut self, c: u8, a: u32, v: u32) {
        self.write16(c, a, v as u16); self.write16(c, a + 2, (v >> 16) as u16);
    }
}

fn main() {
    let mut input = Vec::new();
    std::io::stdin().read_to_end(&mut input).unwrap();
    let pattern: Vec<u8> = (0..SIZE as u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    let rec = 4 * 14 + 4 + 8 + 4;
    let out = std::io::stdout();
    let mut out = out.lock();
    const BATCH: usize = 2048;
    for batch in input.chunks(rec * BATCH) {
        let mut base = pattern.clone();
        for (i, c) in batch.chunks(rec).enumerate() {
            let at = 0x8000 + i * 8;
            base[at..at + 8].copy_from_slice(&c[60..68]);
        }
        for c in batch.chunks(rec) {
            let w = |i: usize| u32::from_le_bytes(c[i * 4..i * 4 + 4].try_into().unwrap());
            let mut m = Mem(base.clone());
            let pc = w(17);
            let mut cpu = Cpu::new(0);
            cpu.start(w(13), pc);
            for i in 0..13 { cpu.r[i] = w(i); }
            let fl = w(14);
            cpu.n = fl >> 31 & 1 != 0; cpu.z = fl >> 30 & 1 != 0;
            cpu.c = fl >> 29 & 1 != 0; cpu.v = fl >> 28 & 1 != 0;
            cpu.r[14] = 0x0100_1001;
            cpu.step(&mut m);
            let crashed = cpu.halt == minirust_emu_core::cpu::Halt::Crashed;
            let mut sum: u32 = 0;
            for (a, (x, y)) in m.0.iter().zip(base.iter()).enumerate() {
                if x != y { sum = sum.wrapping_mul(31).wrapping_add(a as u32 ^ (*x as u32) << 16); }
            }
            let mut o = Vec::with_capacity(80);
            for i in 0..16 { o.extend_from_slice(&cpu.r[i].to_le_bytes()); }
            let f = (cpu.n as u32) << 31 | (cpu.z as u32) << 30 | (cpu.c as u32) << 29 | (cpu.v as u32) << 28;
            o.extend_from_slice(&f.to_le_bytes());
            o.extend_from_slice(&sum.to_le_bytes());
            o.extend_from_slice(&(crashed as u32).to_le_bytes());
            out.write_all(&o).unwrap();
        }
    }
}
