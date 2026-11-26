//! ARMv7-M (Cortex-M3) Thumb-2 interpreter with NVIC, SysTick and the
//! exception model. System control space accesses are handled here; every
//! other address goes through the `Bus` trait.

pub trait Bus {
    fn read8(&mut self, core: u8, addr: u32) -> u8;
    fn read16(&mut self, core: u8, addr: u32) -> u16;
    fn read32(&mut self, core: u8, addr: u32) -> u32;
    fn write8(&mut self, core: u8, addr: u32, val: u8);
    fn write16(&mut self, core: u8, addr: u32, val: u16);
    fn write32(&mut self, core: u8, addr: u32, val: u32);
}

const MAX_EXC: usize = 16 + 96;
const EXC_NMI: usize = 2;
const EXC_HARDFAULT: usize = 3;
const EXC_USAGE: usize = 6;
const EXC_SVC: usize = 11;
const EXC_PENDSV: usize = 14;
const EXC_SYSTICK: usize = 15;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Halt {
    Running,
    /// The core sits in WFI/WFE until an interrupt arrives.
    Sleeping,
    /// Held in reset or not started.
    Stopped,
    /// Executed an instruction the interpreter cannot run.
    Crashed,
}

pub struct Cpu {
    pub id: u8,
    pub r: [u32; 16],
    pub n: bool,
    pub z: bool,
    pub c: bool,
    pub v: bool,
    pub q: bool,
    pub it: u8,
    pub primask: bool,
    pub faultmask: bool,
    pub basepri: u8,
    pub control: u32,
    sp_other: u32,
    pub exc: u16,
    pub halt: Halt,
    next_pc: u32,
    exc_return: Option<u32>,
    excl_addr: Option<u32>,
    event: bool,
    pub cycles: u64,
    pub instret: u64,

    pub vtor: u32,
    aircr: u32,
    scr: u32,
    ccr: u32,
    shcsr: u32,
    cfsr: u32,
    hfsr: u32,
    mmfar: u32,
    bfar: u32,
    prigroup: u32,
    pub enabled: [u32; 4],
    pending: [u32; 4],
    active: [u32; 4],
    prio: [u8; MAX_EXC],
    any_pending: bool,
    pub syst_ctrl: u32,
    pub syst_load: u32,
    syst_val: u32,
    syst_acc: u64,
    pub reset_request: bool,
    pub last_fault: Option<String>,
    /// Exceptions taken so far.
    pub interrupts: u64,
}

#[inline(always)]
fn bit(v: u32, n: u32) -> u32 {
    (v >> n) & 1
}
#[inline(always)]
fn bits(v: u32, hi: u32, lo: u32) -> u32 {
    (v >> lo) & ((1u32 << (hi - lo + 1)).wrapping_sub(1))
}
#[inline(always)]
fn sext(v: u32, width: u32) -> u32 {
    let s = 32 - width;
    (((v << s) as i32) >> s) as u32
}

#[inline(always)]
fn add_c(a: u32, b: u32, cin: bool) -> (u32, bool, bool) {
    let u = a as u64 + b as u64 + cin as u64;
    let r = u as u32;
    let s = (a as i32 as i64) + (b as i32 as i64) + cin as i64;
    (r, u >> 32 != 0, s != r as i32 as i64)
}

/// Shift type: 0 LSL, 1 LSR, 2 ASR, 3 ROR, 4 RRX.
#[inline(always)]
fn shift_c(v: u32, ty: u32, n: u32, cin: bool) -> (u32, bool) {
    if ty == 4 {
        return ((v >> 1) | ((cin as u32) << 31), v & 1 != 0);
    }
    if n == 0 {
        return (v, cin);
    }
    match ty {
        0 => {
            if n < 32 {
                (v << n, (v >> (32 - n)) & 1 != 0)
            } else if n == 32 {
                (0, v & 1 != 0)
            } else {
                (0, false)
            }
        }
        1 => {
            if n < 32 {
                (v >> n, (v >> (n - 1)) & 1 != 0)
            } else if n == 32 {
                (0, v >> 31 != 0)
            } else {
                (0, false)
            }
        }
        2 => {
            if n < 32 {
                (((v as i32) >> n) as u32, (v >> (n - 1)) & 1 != 0)
            } else {
                let s = ((v as i32) >> 31) as u32;
                (s, s != 0)
            }
        }
        _ => {
            let m = n & 31;
            let r = v.rotate_right(m);
            (r, r >> 31 != 0)
        }
    }
}

/// Decode an immediate shift field into (type, amount).
#[inline(always)]
fn decode_imm_shift(ty: u32, imm: u32) -> (u32, u32) {
    match ty {
        0 => (0, imm),
        1 => (1, if imm == 0 { 32 } else { imm }),
        2 => (2, if imm == 0 { 32 } else { imm }),
        _ => {
            if imm == 0 {
                (4, 1)
            } else {
                (3, imm)
            }
        }
    }
}

#[inline(always)]
fn thumb_expand_imm(imm12: u32, cin: bool) -> (u32, bool) {
    if imm12 >> 10 == 0 {
        let b = imm12 & 0xFF;
        let v = match (imm12 >> 8) & 3 {
            0 => b,
            1 => (b << 16) | b,
            2 => (b << 24) | (b << 8),
            _ => (b << 24) | (b << 16) | (b << 8) | b,
        };
        (v, cin)
    } else {
        let u = 0x80 | (imm12 & 0x7F);
        let r = u.rotate_right(imm12 >> 7);
        (r, r >> 31 != 0)
    }
}

impl Cpu {
    pub fn new(id: u8) -> Self {
        Cpu {
            id,
            r: [0; 16],
            n: false,
            z: false,
            c: false,
            v: false,
            q: false,
            it: 0,
            primask: false,
            faultmask: false,
            basepri: 0,
            control: 0,
            sp_other: 0,
            exc: 0,
            halt: Halt::Stopped,
            next_pc: 0,
            exc_return: None,
            excl_addr: None,
            event: false,
            cycles: 0,
            instret: 0,
            vtor: 0,
            aircr: 0,
            scr: 0,
            ccr: 0x200,
            shcsr: 0,
            cfsr: 0,
            hfsr: 0,
            mmfar: 0,
            bfar: 0,
            prigroup: 0,
            enabled: [0; 4],
            pending: [0; 4],
            active: [0; 4],
            prio: [0; MAX_EXC],
            any_pending: false,
            syst_ctrl: 0,
            syst_load: 0,
            syst_val: 0,
            syst_acc: 0,
            reset_request: false,
            last_fault: None,
            interrupts: 0,
        }
    }

    /// Start execution as the boot ROM would hand over to firmware.
    pub fn start(&mut self, sp: u32, pc: u32) {
        self.r[13] = sp;
        self.r[14] = 0xFFFF_FFFF;
        self.r[15] = pc & !1;
        self.halt = Halt::Running;
    }

    pub fn xpsr(&self) -> u32 {
        let mut v = (self.n as u32) << 31
            | (self.z as u32) << 30
            | (self.c as u32) << 29
            | (self.v as u32) << 28
            | (self.q as u32) << 27
            | 1 << 24
            | self.exc as u32;
        let it = self.it as u32;
        v |= (it & 3) << 25 | (it >> 2) << 10;
        v
    }

    fn set_xpsr(&mut self, v: u32) {
        self.n = v >> 31 & 1 != 0;
        self.z = v >> 30 & 1 != 0;
        self.c = v >> 29 & 1 != 0;
        self.v = v >> 28 & 1 != 0;
        self.q = v >> 27 & 1 != 0;
        self.it = (((v >> 25) & 3) | (((v >> 10) & 0x3F) << 2)) as u8;
    }

    #[inline(always)]
    fn rr(&self, n: u32) -> u32 {
        if n == 15 {
            self.r[15].wrapping_add(4)
        } else {
            self.r[n as usize]
        }
    }

    #[inline(always)]
    fn set_nz(&mut self, v: u32) {
        self.n = v >> 31 != 0;
        self.z = v == 0;
    }

    #[inline(always)]
    fn cond(&self, c: u32) -> bool {
        let b = match c >> 1 {
            0 => self.z,
            1 => self.c,
            2 => self.n,
            3 => self.v,
            4 => self.c && !self.z,
            5 => self.n == self.v,
            6 => self.n == self.v && !self.z,
            _ => return true,
        };
        if c & 1 != 0 {
            !b
        } else {
            b
        }
    }

    #[inline(always)]
    fn in_it(&self) -> bool {
        self.it & 0xF != 0
    }

    #[inline(always)]
    fn it_advance(&mut self) {
        if self.it & 7 == 0 {
            self.it = 0;
        } else {
            self.it = (self.it & 0xE0) | ((self.it << 1) & 0x1F);
        }
    }

    /// Interworking branch; also the point where EXC_RETURN is recognised.
    #[inline(always)]
    fn bx(&mut self, v: u32) {
        if self.exc != 0 && v >= 0xF000_0000 {
            self.exc_return = Some(v);
        } else {
            self.next_pc = v & !1;
        }
    }

    #[inline(always)]
    fn write_reg(&mut self, d: u32, v: u32) {
        if d == 15 {
            self.next_pc = v & !1;
        } else {
            self.r[d as usize] = v;
        }
    }

    // ---- memory, with the system control space intercepted ----

    #[inline(always)]
    fn ld32<B: Bus>(&mut self, b: &mut B, a: u32) -> u32 {
        if a >= 0xE000_0000 {
            return self.scs_read(a);
        }
        b.read32(self.id, a)
    }
    #[inline(always)]
    fn ld16<B: Bus>(&mut self, b: &mut B, a: u32) -> u32 {
        if a >= 0xE000_0000 {
            return (self.scs_read(a & !3) >> ((a & 2) * 8)) & 0xFFFF;
        }
        b.read16(self.id, a) as u32
    }
    #[inline(always)]
    fn ld8<B: Bus>(&mut self, b: &mut B, a: u32) -> u32 {
        if a >= 0xE000_0000 {
            return (self.scs_read(a & !3) >> ((a & 3) * 8)) & 0xFF;
        }
        b.read8(self.id, a) as u32
    }
    #[inline(always)]
    fn st32<B: Bus>(&mut self, b: &mut B, a: u32, v: u32) {
        if a >= 0xE000_0000 {
            self.scs_write(a, v);
            return;
        }
        b.write32(self.id, a, v)
    }
    #[inline(always)]
    fn st16<B: Bus>(&mut self, b: &mut B, a: u32, v: u32) {
        if a >= 0xE000_0000 {
            let sh = (a & 2) * 8;
            let old = self.scs_read(a & !3);
            self.scs_write(a & !3, (old & !(0xFFFF << sh)) | ((v & 0xFFFF) << sh));
            return;
        }
        b.write16(self.id, a, v as u16)
    }
    #[inline(always)]
    fn st8<B: Bus>(&mut self, b: &mut B, a: u32, v: u32) {
        if a >= 0xE000_0000 {
            if (0xE000_E400..0xE000_E500).contains(&a) {
                let i = (a - 0xE000_E400) as usize;
                if 16 + i < MAX_EXC {
                    self.prio[16 + i] = v as u8;
                }
            } else if (0xE000_ED18..0xE000_ED24).contains(&a) {
                self.prio[(a - 0xE000_ED14) as usize] = v as u8;
            } else {
                let sh = (a & 3) * 8;
                let old = self.scs_read(a & !3);
                self.scs_write(a & !3, (old & !(0xFF << sh)) | ((v & 0xFF) << sh));
            }
            return;
        }
        b.write8(self.id, a, v as u8)
    }

    // ---- NVIC / SCS ----

    #[inline(always)]
    pub fn set_irq(&mut self, irq: u32) {
        self.set_exc_pending(irq as usize + 16);
    }

    /// Drive a level-sensitive interrupt line: dropping it cancels a pending
    /// request that has not been taken yet.
    #[inline(always)]
    pub fn irq_line(&mut self, irq: u32, level: bool) {
        if level {
            self.set_irq(irq);
        } else {
            self.clear_exc_pending(irq as usize + 16);
        }
    }

    #[inline(always)]
    fn set_exc_pending(&mut self, e: usize) {
        self.pending[e >> 5] |= 1 << (e & 31);
        self.any_pending = true;
    }

    fn clear_exc_pending(&mut self, e: usize) {
        self.pending[e >> 5] &= !(1 << (e & 31));
    }

    #[inline(always)]
    fn is_active(&self, e: usize) -> bool {
        self.active[e >> 5] >> (e & 31) & 1 != 0
    }

    pub fn irq_enabled(&self, irq: u32) -> bool {
        let e = irq as usize + 16;
        self.enabled[e >> 5] >> (e & 31) & 1 != 0
    }

    fn exc_enabled(&self, e: usize) -> bool {
        if e < 16 {
            return true;
        }
        self.enabled[e >> 5] >> (e & 31) & 1 != 0
    }

    fn group_prio(&self, e: usize) -> i32 {
        match e {
            1 => -3,
            EXC_NMI => -2,
            EXC_HARDFAULT => -1,
            _ => {
                let mask = !((2u32 << self.prigroup) - 1) & 0xFF;
                (self.prio[e] as u32 & mask) as i32
            }
        }
    }

    fn exec_prio(&self) -> i32 {
        let mut p = 256i32;
        for w in 0..4 {
            let mut m = self.active[w];
            while m != 0 {
                let i = m.trailing_zeros() as usize;
                m &= m - 1;
                p = p.min(self.group_prio(w * 32 + i));
            }
        }
        if self.basepri != 0 {
            let mask = !((2u32 << self.prigroup) - 1) & 0xFF;
            p = p.min((self.basepri as u32 & mask) as i32);
        }
        if self.primask {
            p = p.min(0);
        }
        if self.faultmask {
            p = p.min(-1);
        }
        p
    }

    fn best_pending(&self) -> Option<(usize, i32)> {
        let mut best: Option<(usize, i32)> = None;
        for w in 0..4 {
            let mut m = self.pending[w];
            while m != 0 {
                let i = m.trailing_zeros() as usize;
                m &= m - 1;
                let e = w * 32 + i;
                if !self.exc_enabled(e) {
                    continue;
                }
                let p = self.group_prio(e);
                if best.map_or(true, |(_, bp)| p < bp) {
                    best = Some((e, p));
                }
            }
        }
        best
    }

    fn scs_read(&mut self, a: u32) -> u32 {
        match a {
            0xE000_E004 => 3,
            0xE000_E010 => {
                let v = self.syst_ctrl;
                self.syst_ctrl &= !(1 << 16);
                v
            }
            0xE000_E014 => self.syst_load,
            0xE000_E018 => self.syst_val,
            // STCALIB : sur le vrai lecteur, référence déclarée mais sous 50 kHz (le diagnostic
            // affiche « REF 0.0 MHZ ») et mesure impossible ; valeur exacte encore inconnue.
            0xE000_E01C => 0x4000_0000 | 24_000_000 / 100,
            // DWT_CTRL, relevé sur le vrai lecteur : quatre comparateurs, et ni compteur de
            // cycles (NOCYCCNT) ni compteurs de profil.
            0xE000_1000 => 0x4F00_0000,
            0xE000_E100..=0xE000_E10C => self.ext_word(&self.enabled.clone(), a - 0xE000_E100),
            0xE000_E180..=0xE000_E18C => self.ext_word(&self.enabled.clone(), a - 0xE000_E180),
            0xE000_E200..=0xE000_E20C => self.ext_word(&self.pending.clone(), a - 0xE000_E200),
            0xE000_E280..=0xE000_E28C => self.ext_word(&self.pending.clone(), a - 0xE000_E280),
            0xE000_E300..=0xE000_E30C => self.ext_word(&self.active.clone(), a - 0xE000_E300),
            0xE000_E400..=0xE000_E4FF => {
                let i = 16 + (a - 0xE000_E400) as usize;
                let mut v = 0;
                for k in 0..4 {
                    if i + k < MAX_EXC {
                        v |= (self.prio[i + k] as u32) << (k * 8);
                    }
                }
                v
            }
            // Cortex-M3 r2p0, lu sur un vrai lecteur par le firmware de diagnostic.
            0xE000_ED00 => 0x412F_C230,
            0xE000_ED04 => {
                let mut v = self.exc as u32;
                if self.pending[0] >> EXC_PENDSV & 1 != 0 {
                    v |= 1 << 28;
                }
                if self.pending[0] >> EXC_SYSTICK & 1 != 0 {
                    v |= 1 << 26;
                }
                if let Some((e, _)) = self.best_pending() {
                    v |= (e as u32) << 12;
                    if e >= 16 {
                        v |= 1 << 22;
                    }
                }
                v
            }
            0xE000_ED08 => self.vtor,
            0xE000_ED0C => 0xFA05_0000 | self.prigroup << 8,
            0xE000_ED10 => self.scr,
            0xE000_ED14 => self.ccr,
            0xE000_ED18..=0xE000_ED20 => {
                let i = (a - 0xE000_ED14) as usize;
                u32::from_le_bytes([self.prio[i], self.prio[i + 1], self.prio[i + 2], self.prio[i + 3]])
            }
            0xE000_ED24 => self.shcsr,
            0xE000_ED28 => self.cfsr,
            0xE000_ED2C => self.hfsr,
            0xE000_ED34 => self.mmfar,
            0xE000_ED38 => self.bfar,
            _ => 0,
        }
    }

    fn ext_word(&self, set: &[u32; 4], off: u32) -> u32 {
        // Interrupt n lives at exception n + 16: realign the bitmap.
        let w = (off / 4) as usize;
        let lo = set[w] >> 16;
        let hi = if w + 1 < 4 { set[w + 1] << 16 } else { 0 };
        lo | hi
    }

    fn ext_apply(set: &mut [u32; 4], off: u32, v: u32, on: bool) {
        let w = (off / 4) as usize;
        let lo = v << 16;
        let hi = v >> 16;
        if on {
            set[w] |= lo;
            if w + 1 < 4 {
                set[w + 1] |= hi;
            }
        } else {
            set[w] &= !lo;
            if w + 1 < 4 {
                set[w + 1] &= !hi;
            }
        }
    }

    fn scs_write(&mut self, a: u32, v: u32) {
        match a {
            0xE000_E010 => {
                self.syst_ctrl = (self.syst_ctrl & (1 << 16)) | (v & 7);
                if v & 1 != 0 && self.syst_val == 0 {
                    self.syst_val = self.syst_load;
                }
            }
            0xE000_E014 => self.syst_load = v & 0xFF_FFFF,
            0xE000_E018 => {
                self.syst_val = 0;
                self.syst_ctrl &= !(1 << 16);
            }
            0xE000_E100..=0xE000_E10C => {
                Self::ext_apply(&mut self.enabled, a - 0xE000_E100, v, true);
                self.any_pending = true;
            }
            0xE000_E180..=0xE000_E18C => Self::ext_apply(&mut self.enabled, a - 0xE000_E180, v, false),
            0xE000_E200..=0xE000_E20C => {
                Self::ext_apply(&mut self.pending, a - 0xE000_E200, v, true);
                self.any_pending = true;
            }
            0xE000_E280..=0xE000_E28C => Self::ext_apply(&mut self.pending, a - 0xE000_E280, v, false),
            0xE000_E400..=0xE000_E4FF => {
                let i = 16 + (a - 0xE000_E400) as usize;
                for k in 0..4 {
                    if i + k < MAX_EXC {
                        self.prio[i + k] = (v >> (k * 8)) as u8;
                    }
                }
            }
            0xE000_EF00 => {
                self.set_exc_pending(16 + (v & 0x1FF) as usize);
            }
            0xE000_ED04 => {
                if v >> 31 & 1 != 0 {
                    self.set_exc_pending(EXC_NMI);
                }
                if v >> 28 & 1 != 0 {
                    self.set_exc_pending(EXC_PENDSV);
                }
                if v >> 27 & 1 != 0 {
                    self.clear_exc_pending(EXC_PENDSV);
                }
                if v >> 26 & 1 != 0 {
                    self.set_exc_pending(EXC_SYSTICK);
                }
                if v >> 25 & 1 != 0 {
                    self.clear_exc_pending(EXC_SYSTICK);
                }
            }
            0xE000_ED08 => self.vtor = v & 0xFFFF_FF80,
            0xE000_ED0C => {
                if v >> 16 == 0x05FA {
                    self.prigroup = (v >> 8) & 7;
                    self.aircr = v;
                    if v & 4 != 0 {
                        self.reset_request = true;
                    }
                }
            }
            0xE000_ED10 => self.scr = v,
            0xE000_ED14 => self.ccr = v,
            0xE000_ED18..=0xE000_ED20 => {
                let i = (a - 0xE000_ED14) as usize;
                self.prio[i..i + 4].copy_from_slice(&v.to_le_bytes());
            }
            0xE000_ED24 => self.shcsr = v,
            0xE000_ED28 => self.cfsr &= !v,
            0xE000_ED2C => self.hfsr &= !v,
            _ => {}
        }
    }

    /// Advance SysTick. The counter runs from the core clock.
    #[inline(always)]
    pub fn tick_systick(&mut self, cycles: u64) {
        if self.syst_ctrl & 1 == 0 {
            return;
        }
        self.syst_acc += cycles;
        let reload = self.syst_load as u64 + 1;
        let cur = self.syst_val as u64;
        if self.syst_acc <= cur {
            self.syst_val = (cur - self.syst_acc) as u32;
            self.syst_acc = 0;
            return;
        }
        let over = self.syst_acc - cur;
        self.syst_acc = 0;
        self.syst_val = (reload - 1 - ((over - 1) % reload)) as u32;
        self.syst_ctrl |= 1 << 16;
        if self.syst_ctrl & 2 != 0 {
            self.set_exc_pending(EXC_SYSTICK);
        }
    }

    // ---- exception entry and return ----

    fn take_exception<B: Bus>(&mut self, b: &mut B, e: usize) {
        self.interrupts += 1;
        let ret = self.r[15];
        let mut sp = self.r[13];
        let align = (self.ccr & 0x200 != 0) && (sp & 4 != 0);
        sp = sp.wrapping_sub(32);
        if align {
            sp &= !7;
        } else if self.ccr & 0x200 != 0 {
            sp &= !7;
        }
        let mut psr = self.xpsr();
        if align {
            psr |= 1 << 9;
        }
        let frame = [self.r[0], self.r[1], self.r[2], self.r[3], self.r[12], self.r[14], ret, psr];
        for (i, v) in frame.iter().enumerate() {
            b.write32(self.id, sp.wrapping_add(i as u32 * 4), *v);
        }
        self.r[13] = sp;
        let lr = if self.exc != 0 {
            0xFFFF_FFF1
        } else if self.control & 2 != 0 {
            0xFFFF_FFFD
        } else {
            0xFFFF_FFF9
        };
        // Handlers always run on the main stack.
        if self.exc == 0 && self.control & 2 != 0 {
            core::mem::swap(&mut self.r[13], &mut self.sp_other);
        }
        self.r[14] = lr;
        self.exc = e as u16;
        self.it = 0;
        self.clear_exc_pending(e);
        self.active[e >> 5] |= 1 << (e & 31);
        let vec = b.read32(self.id, self.vtor.wrapping_add(e as u32 * 4));
        self.r[15] = vec & !1;
        self.excl_addr = None;
        self.cycles += 12;
    }

    fn do_exc_return<B: Bus>(&mut self, b: &mut B, v: u32) {
        let e = self.exc as usize;
        self.active[e >> 5] &= !(1 << (e & 31));
        if e != EXC_NMI {
            self.faultmask = false;
        }
        let to_thread = v & 8 != 0;
        let use_psp = v & 4 != 0;
        // Pick the stack holding the frame.
        if to_thread && use_psp && self.control & 2 == 0 {
            core::mem::swap(&mut self.r[13], &mut self.sp_other);
            self.control |= 2;
        } else if to_thread && use_psp {
            core::mem::swap(&mut self.r[13], &mut self.sp_other);
        } else if to_thread {
            self.control &= !2;
        }
        let sp = self.r[13];
        let mut f = [0u32; 8];
        for (i, w) in f.iter_mut().enumerate() {
            *w = b.read32(self.id, sp.wrapping_add(i as u32 * 4));
        }
        let mut nsp = sp.wrapping_add(32);
        if f[7] & (1 << 9) != 0 {
            nsp |= 4;
        }
        self.r[13] = nsp;
        self.r[0] = f[0];
        self.r[1] = f[1];
        self.r[2] = f[2];
        self.r[3] = f[3];
        self.r[12] = f[4];
        self.r[14] = f[5];
        self.r[15] = f[6] & !1;
        self.set_xpsr(f[7]);
        self.exc = if to_thread { 0 } else { (f[7] & 0x1FF) as u16 };
        self.any_pending = true;
        self.excl_addr = None;
        self.cycles += 12;
    }

    fn fault(&mut self, why: String) {
        self.last_fault = Some(why);
        self.cfsr |= 1 << 16;
        self.set_exc_pending(if self.exc == 0 { EXC_USAGE } else { EXC_HARDFAULT });
    }

    /// True if an exception would wake or preempt now.
    #[inline(always)]
    pub fn wants_irq(&self) -> bool {
        self.any_pending
    }

    #[inline(always)]
    fn check_interrupts<B: Bus>(&mut self, b: &mut B) {
        if !self.any_pending {
            return;
        }
        match self.best_pending() {
            None => self.any_pending = false,
            Some((e, p)) => {
                let cur = self.exec_prio();
                if self.halt == Halt::Sleeping {
                    self.halt = Halt::Running;
                }
                if p < cur {
                    self.take_exception(b, e);
                } else {
                    self.any_pending = false;
                    // Anything masked is reconsidered when the mask changes.
                }
            }
        }
    }

    /// Run one instruction (or one interrupt entry check).
    #[inline(always)]
    pub fn step<B: Bus>(&mut self, b: &mut B) {
        self.check_interrupts(b);
        if self.halt != Halt::Running {
            self.cycles += 1;
            return;
        }
        let pc = self.r[15];
        let hw1 = b.read16(self.id, pc) as u32;
        self.instret += 1;
        self.cycles += 1;
        let wide = hw1 >> 11 >= 0x1D;
        let in_it = self.in_it();
        let mut hw2 = 0;
        if wide {
            hw2 = b.read16(self.id, pc.wrapping_add(2)) as u32;
            self.next_pc = pc.wrapping_add(4);
        } else {
            self.next_pc = pc.wrapping_add(2);
        }
        if in_it && !self.cond((self.it >> 4) as u32) {
            self.it_advance();
            self.r[15] = self.next_pc;
            return;
        }
        let before_it = self.it;
        if wide {
            self.exec32(b, hw1, hw2);
        } else {
            self.exec16(b, hw1);
        }
        if let Some(v) = self.exc_return.take() {
            self.do_exc_return(b, v);
            return;
        }
        if in_it || (before_it == self.it && before_it != 0) {
            self.it_advance();
        }
        self.r[15] = self.next_pc;
    }

    #[inline(always)]
    fn undefined(&mut self, pc: u32, hw1: u32, hw2: u32) {
        self.fault(format!("undefined instruction {:04x} {:04x} at {:08x}", hw1, hw2, pc));
        self.next_pc = pc;
        self.halt = Halt::Crashed;
    }

    #[inline(always)]
    fn exec16<B: Bus>(&mut self, b: &mut B, i: u32) {
        let it = self.in_it();
        match i >> 12 {
            0 | 1 => {
                let op = bits(i, 12, 11);
                let rd = i & 7;
                let rm = bits(i, 5, 3);
                if op < 3 {
                    let (t, n) = decode_imm_shift(op, bits(i, 10, 6));
                    let (r, c) = shift_c(self.r[rm as usize], t, n, self.c);
                    self.r[rd as usize] = r;
                    if !it {
                        self.set_nz(r);
                        self.c = c;
                    }
                } else {
                    let a = self.r[rm as usize];
                    let v = if bit(i, 10) != 0 { bits(i, 8, 6) } else { self.r[bits(i, 8, 6) as usize] };
                    let (r, c, o) =
                        if bit(i, 9) == 0 { add_c(a, v, false) } else { add_c(a, !v, true) };
                    self.r[rd as usize] = r;
                    if !it {
                        self.set_nz(r);
                        self.c = c;
                        self.v = o;
                    }
                }
            }
            2 | 3 => {
                let rd = bits(i, 10, 8) as usize;
                let imm = i & 0xFF;
                match bits(i, 12, 11) {
                    0 => {
                        self.r[rd] = imm;
                        if !it {
                            self.set_nz(imm);
                        }
                    }
                    1 => {
                        let (r, c, o) = add_c(self.r[rd], !imm, true);
                        self.set_nz(r);
                        self.c = c;
                        self.v = o;
                    }
                    2 => {
                        let (r, c, o) = add_c(self.r[rd], imm, false);
                        self.r[rd] = r;
                        if !it {
                            self.set_nz(r);
                            self.c = c;
                            self.v = o;
                        }
                    }
                    _ => {
                        let (r, c, o) = add_c(self.r[rd], !imm, true);
                        self.r[rd] = r;
                        if !it {
                            self.set_nz(r);
                            self.c = c;
                            self.v = o;
                        }
                    }
                }
            }
            4 => {
                if i & 0xFC00 == 0x4000 {
                    self.alu16(i, it);
                } else if i & 0xFC00 == 0x4400 {
                    let rd = (bit(i, 7) << 3) | (i & 7);
                    let rm = bits(i, 6, 3);
                    match bits(i, 9, 8) {
                        0 => {
                            let r = self.rr(rd).wrapping_add(self.rr(rm));
                            self.write_reg(rd, r);
                        }
                        1 => {
                            let (r, c, o) = add_c(self.rr(rd), !self.rr(rm), true);
                            self.set_nz(r);
                            self.c = c;
                            self.v = o;
                        }
                        2 => {
                            let r = self.rr(rm);
                            self.write_reg(rd, r);
                        }
                        _ => {
                            let t = self.rr(rm);
                            if bit(i, 7) != 0 {
                                self.r[14] = self.r[15].wrapping_add(2) | 1;
                            }
                            self.bx(t);
                        }
                    }
                } else {
                    let a = (self.r[15].wrapping_add(4) & !3).wrapping_add((i & 0xFF) * 4);
                    self.r[bits(i, 10, 8) as usize] = self.ld32(b, a);
                }
            }
            5 => {
                let a = self.r[bits(i, 5, 3) as usize].wrapping_add(self.r[bits(i, 8, 6) as usize]);
                let t = (i & 7) as usize;
                match bits(i, 11, 9) {
                    0 => self.st32(b, a, self.r[t]),
                    1 => self.st16(b, a, self.r[t]),
                    2 => self.st8(b, a, self.r[t]),
                    3 => self.r[t] = sext(self.ld8(b, a), 8),
                    4 => self.r[t] = self.ld32(b, a),
                    5 => self.r[t] = self.ld16(b, a),
                    6 => self.r[t] = self.ld8(b, a),
                    _ => self.r[t] = sext(self.ld16(b, a), 16),
                }
            }
            6 => {
                let a = self.r[bits(i, 5, 3) as usize].wrapping_add(bits(i, 10, 6) * 4);
                let t = (i & 7) as usize;
                if bit(i, 11) != 0 {
                    self.r[t] = self.ld32(b, a);
                } else {
                    self.st32(b, a, self.r[t]);
                }
            }
            7 => {
                let a = self.r[bits(i, 5, 3) as usize].wrapping_add(bits(i, 10, 6));
                let t = (i & 7) as usize;
                if bit(i, 11) != 0 {
                    self.r[t] = self.ld8(b, a);
                } else {
                    self.st8(b, a, self.r[t]);
                }
            }
            8 => {
                let a = self.r[bits(i, 5, 3) as usize].wrapping_add(bits(i, 10, 6) * 2);
                let t = (i & 7) as usize;
                if bit(i, 11) != 0 {
                    self.r[t] = self.ld16(b, a);
                } else {
                    self.st16(b, a, self.r[t]);
                }
            }
            9 => {
                let a = self.r[13].wrapping_add((i & 0xFF) * 4);
                let t = bits(i, 10, 8) as usize;
                if bit(i, 11) != 0 {
                    self.r[t] = self.ld32(b, a);
                } else {
                    self.st32(b, a, self.r[t]);
                }
            }
            10 => {
                let d = bits(i, 10, 8) as usize;
                let imm = (i & 0xFF) * 4;
                self.r[d] = if bit(i, 11) == 0 {
                    (self.r[15].wrapping_add(4) & !3).wrapping_add(imm)
                } else {
                    self.r[13].wrapping_add(imm)
                };
            }
            11 => self.misc16(b, i),
            12 => {
                let n = bits(i, 10, 8) as usize;
                let list = i & 0xFF;
                let mut a = self.r[n];
                if bit(i, 11) == 0 {
                    for k in 0..8 {
                        if list >> k & 1 != 0 {
                            self.st32(b, a, self.r[k]);
                            a = a.wrapping_add(4);
                        }
                    }
                    self.r[n] = a;
                } else {
                    for k in 0..8 {
                        if list >> k & 1 != 0 {
                            self.r[k] = self.ld32(b, a);
                            a = a.wrapping_add(4);
                        }
                    }
                    if list >> n & 1 == 0 {
                        self.r[n] = a;
                    }
                }
            }
            13 => {
                let c = bits(i, 11, 8);
                if c == 15 {
                    self.set_exc_pending(EXC_SVC);
                } else if c == 14 {
                    let pc = self.r[15];
                    self.undefined(pc, i, 0);
                } else if self.cond(c) {
                    self.next_pc = self.r[15].wrapping_add(4).wrapping_add(sext(i & 0xFF, 8) << 1);
                }
            }
            14 => {
                self.next_pc = self.r[15].wrapping_add(4).wrapping_add(sext(i & 0x7FF, 11) << 1);
            }
            _ => {}
        }
    }

    #[inline(always)]
    fn alu16(&mut self, i: u32, it: bool) {
        let d = (i & 7) as usize;
        let m = bits(i, 5, 3) as usize;
        let a = self.r[d];
        let v = self.r[m];
        let op = bits(i, 9, 6);
        match op {
            0 | 1 | 12 | 14 | 15 | 13 | 2 | 3 | 4 | 7 => {
                let (r, c) = match op {
                    0 => (a & v, self.c),
                    1 => (a ^ v, self.c),
                    12 => (a | v, self.c),
                    14 => (a & !v, self.c),
                    15 => (!v, self.c),
                    13 => (a.wrapping_mul(v), self.c),
                    2 => shift_c(a, 0, v & 0xFF, self.c),
                    3 => shift_c(a, 1, v & 0xFF, self.c),
                    4 => shift_c(a, 2, v & 0xFF, self.c),
                    _ => shift_c(a, 3, v & 0xFF, self.c),
                };
                self.r[d] = r;
                if !it {
                    self.set_nz(r);
                    self.c = c;
                }
            }
            5 | 6 | 9 => {
                let (r, c, o) = match op {
                    5 => add_c(a, v, self.c),
                    6 => add_c(a, !v, self.c),
                    _ => add_c(!v, 0, true),
                };
                self.r[d] = r;
                if !it {
                    self.set_nz(r);
                    self.c = c;
                    self.v = o;
                }
            }
            8 => {
                let r = a & v;
                self.set_nz(r);
            }
            10 | 11 => {
                let (r, c, o) = if op == 10 { add_c(a, !v, true) } else { add_c(a, v, false) };
                self.set_nz(r);
                self.c = c;
                self.v = o;
            }
            _ => unreachable!(),
        }
    }

    #[inline(always)]
    fn misc16<B: Bus>(&mut self, b: &mut B, i: u32) {
        match bits(i, 11, 8) {
            0 => {
                let imm = (i & 0x7F) * 4;
                self.r[13] = if bit(i, 7) == 0 {
                    self.r[13].wrapping_add(imm)
                } else {
                    self.r[13].wrapping_sub(imm)
                };
            }
            1 | 3 | 9 | 11 => {
                let n = (i & 7) as usize;
                let zero = self.r[n] == 0;
                if zero != (bit(i, 11) != 0) {
                    let off = (bit(i, 9) << 6) | (bits(i, 7, 3) << 1);
                    self.next_pc = self.r[15].wrapping_add(4).wrapping_add(off);
                }
            }
            2 => {
                let m = self.r[bits(i, 5, 3) as usize];
                self.r[(i & 7) as usize] = match bits(i, 7, 6) {
                    0 => sext(m & 0xFFFF, 16),
                    1 => sext(m & 0xFF, 8),
                    2 => m & 0xFFFF,
                    _ => m & 0xFF,
                };
            }
            4 | 5 => {
                let list = (i & 0xFF) | (bit(i, 8) << 14);
                let cnt = list.count_ones();
                let mut a = self.r[13].wrapping_sub(cnt * 4);
                self.r[13] = a;
                for k in 0..15 {
                    if list >> k & 1 != 0 {
                        self.st32(b, a, self.r[k]);
                        a = a.wrapping_add(4);
                    }
                }
            }
            6 => {
                if i & 0xFFE0 == 0xB660 {
                    let on = bit(i, 4) == 0;
                    if self.exc == 0 || true {
                        if bit(i, 1) != 0 {
                            self.primask = !on;
                        }
                        if bit(i, 0) != 0 {
                            self.faultmask = !on;
                        }
                    }
                    self.any_pending = true;
                }
            }
            10 => {
                let m = self.r[bits(i, 5, 3) as usize];
                self.r[(i & 7) as usize] = match bits(i, 7, 6) {
                    0 => m.swap_bytes(),
                    1 => ((m & 0x00FF_00FF) << 8) | ((m >> 8) & 0x00FF_00FF),
                    3 => sext(((m & 0xFF) << 8) | ((m >> 8) & 0xFF), 16),
                    _ => m,
                };
            }
            12 | 13 => {
                let list = (i & 0xFF) | (bit(i, 8) << 15);
                let mut a = self.r[13];
                for k in 0..8 {
                    if list >> k & 1 != 0 {
                        self.r[k] = self.ld32(b, a);
                        a = a.wrapping_add(4);
                    }
                }
                let mut target = None;
                if list >> 15 & 1 != 0 {
                    target = Some(self.ld32(b, a));
                    a = a.wrapping_add(4);
                }
                self.r[13] = a;
                if let Some(t) = target {
                    self.bx(t);
                }
            }
            14 => {} // BKPT
            15 => {
                if i & 0xF == 0 {
                    match bits(i, 7, 4) {
                        2 => self.wfe(),
                        3 => self.wfi(),
                        _ => {}
                    }
                } else {
                    self.it = (i & 0xFF) as u8;
                    // IT itself does not consume a slot of the block.
                    self.r[15] = self.next_pc;
                }
            }
            _ => {}
        }
    }

    fn wfi(&mut self) {
        self.halt = Halt::Sleeping;
        self.any_pending = true;
    }

    fn wfe(&mut self) {
        if self.event {
            self.event = false;
        } else {
            self.halt = Halt::Sleeping;
            self.any_pending = true;
        }
    }

    #[inline(always)]
    fn dp_op(&mut self, op: u32, a: u32, v: u32, s: bool, carry: bool) -> Option<u32> {
        let (r, c, o, arith) = match op {
            0 => (a & v, carry, self.v, false),
            1 => (a & !v, carry, self.v, false),
            2 => (a | v, carry, self.v, false),
            3 => (a | !v, carry, self.v, false),
            4 => (a ^ v, carry, self.v, false),
            8 => {
                let (r, c, o) = add_c(a, v, false);
                (r, c, o, true)
            }
            10 => {
                let (r, c, o) = add_c(a, v, self.c);
                (r, c, o, true)
            }
            11 => {
                let (r, c, o) = add_c(a, !v, self.c);
                (r, c, o, true)
            }
            13 => {
                let (r, c, o) = add_c(a, !v, true);
                (r, c, o, true)
            }
            14 => {
                let (r, c, o) = add_c(!a, v, true);
                (r, c, o, true)
            }
            _ => return None,
        };
        if s {
            self.set_nz(r);
            self.c = c;
            if arith {
                self.v = o;
            }
        }
        Some(r)
    }

    fn exec32<B: Bus>(&mut self, b: &mut B, h: u32, l: u32) {
        let pc = self.r[15];
        match bits(h, 12, 11) {
            1 => {
                if bit(h, 10) != 0 {
                    // Coprocessor space: nothing on a Cortex-M3.
                    self.undefined(pc, h, l);
                } else if bit(h, 9) != 0 {
                    // Data processing, shifted register.
                    let op = bits(h, 8, 5);
                    let s = bit(h, 4) != 0;
                    let rn = h & 15;
                    let rd = bits(l, 11, 8);
                    let rm = l & 15;
                    let imm = (bits(l, 14, 12) << 2) | bits(l, 7, 6);
                    let (t, n) = decode_imm_shift(bits(l, 5, 4), imm);
                    let (v, carry) = shift_c(self.rr(rm), t, n, self.c);
                    let a = if rn == 15 && (op == 2 || op == 3) {
                        0
                    } else {
                        self.rr(rn)
                    };
                    let test = rd == 15 && s && matches!(op, 0 | 4 | 8 | 13);
                    match self.dp_op(op, a, v, s, carry) {
                        Some(r) => {
                            if !test {
                                self.write_reg(rd, r);
                            }
                        }
                        None => self.undefined(pc, h, l),
                    }
                } else if bit(h, 6) != 0 {
                    self.dual_excl(b, h, l);
                } else {
                    self.ldm_stm(b, h, l);
                }
            }
            2 => {
                if bit(l, 15) != 0 {
                    self.branch_misc(h, l);
                } else if bit(h, 9) != 0 {
                    self.dp_plain(h, l);
                } else {
                    let op = bits(h, 8, 5);
                    let s = bit(h, 4) != 0;
                    let rn = h & 15;
                    let rd = bits(l, 11, 8);
                    let imm12 = (bit(h, 10) << 11) | (bits(l, 14, 12) << 8) | (l & 0xFF);
                    let (v, carry) = thumb_expand_imm(imm12, self.c);
                    let a = if rn == 15 && (op == 2 || op == 3) {
                        0
                    } else {
                        self.rr(rn)
                    };
                    let test = rd == 15 && s && matches!(op, 0 | 4 | 8 | 13);
                    match self.dp_op(op, a, v, s, carry) {
                        Some(r) => {
                            if !test {
                                self.write_reg(rd, r);
                            }
                        }
                        None => self.undefined(pc, h, l),
                    }
                }
            }
            3 => {
                if bit(h, 10) != 0 {
                    self.undefined(pc, h, l);
                } else if bit(h, 9) == 0 {
                    self.load_store(b, h, l);
                } else if bit(h, 8) == 0 {
                    self.dp_reg(h, l);
                } else if bit(h, 7) == 0 {
                    // Multiply.
                    let rd = bits(l, 11, 8) as usize;
                    let ra = bits(l, 15, 12);
                    let a = self.r[(h & 15) as usize];
                    let m = self.r[(l & 15) as usize];
                    let p = a.wrapping_mul(m);
                    self.r[rd] = match bits(l, 5, 4) {
                        0 if ra == 15 => p,
                        0 => self.r[ra as usize].wrapping_add(p),
                        _ => self.r[ra as usize].wrapping_sub(p),
                    };
                } else {
                    self.long_mul(h, l);
                }
            }
            _ => self.undefined(pc, h, l),
        }
    }

    fn long_mul(&mut self, h: u32, l: u32) {
        let rn = self.r[(h & 15) as usize];
        let rm = self.r[(l & 15) as usize];
        let lo = bits(l, 15, 12) as usize;
        let hi = bits(l, 11, 8) as usize;
        match bits(h, 6, 4) {
            0 => {
                let p = (rn as i32 as i64).wrapping_mul(rm as i32 as i64) as u64;
                self.r[lo] = p as u32;
                self.r[hi] = (p >> 32) as u32;
            }
            1 => {
                self.r[hi] = if rm == 0 {
                    0
                } else {
                    (rn as i32).wrapping_div(rm as i32) as u32
                };
            }
            2 => {
                let p = rn as u64 * rm as u64;
                self.r[lo] = p as u32;
                self.r[hi] = (p >> 32) as u32;
            }
            3 => {
                self.r[hi] = if rm == 0 { 0 } else { rn / rm };
            }
            4 => {
                let acc = ((self.r[hi] as u64) << 32) | self.r[lo] as u64;
                let p = ((rn as i32 as i64).wrapping_mul(rm as i32 as i64) as u64).wrapping_add(acc);
                self.r[lo] = p as u32;
                self.r[hi] = (p >> 32) as u32;
            }
            6 => {
                let acc = ((self.r[hi] as u64) << 32) | self.r[lo] as u64;
                let p = (rn as u64 * rm as u64).wrapping_add(acc);
                self.r[lo] = p as u32;
                self.r[hi] = (p >> 32) as u32;
            }
            _ => {
                let pc = self.r[15];
                self.undefined(pc, h, l);
            }
        }
    }

    fn dp_plain(&mut self, h: u32, l: u32) {
        let op = bits(h, 8, 4);
        let rn = h & 15;
        let rd = bits(l, 11, 8);
        let imm12 = (bit(h, 10) << 11) | (bits(l, 14, 12) << 8) | (l & 0xFF);
        let imm3 = bits(l, 14, 12);
        let imm2 = bits(l, 7, 6);
        match op {
            0 => {
                let base = if rn == 15 { self.rr(15) & !3 } else { self.r[rn as usize] };
                self.write_reg(rd, base.wrapping_add(imm12));
            }
            10 => {
                let base = if rn == 15 { self.rr(15) & !3 } else { self.r[rn as usize] };
                self.write_reg(rd, base.wrapping_sub(imm12));
            }
            4 => self.write_reg(rd, ((h & 15) << 12) | imm12),
            12 => {
                let v = (self.r[rd as usize] & 0xFFFF) | ((((h & 15) << 12) | imm12) << 16);
                self.write_reg(rd, v);
            }
            16 | 18 | 24 | 26 => {
                let shift_type = if bit(h, 5) != 0 { 2 } else { 0 };
                let n = (imm3 << 2) | imm2;
                let (t, n) = decode_imm_shift(shift_type, n);
                let (v, _) = shift_c(self.r[rn as usize], t, n, self.c);
                let sat = l & 31;
                let (r, q) = if op < 24 {
                    let w = sat + 1;
                    let max = (1i64 << (w - 1)) - 1;
                    let min = -(1i64 << (w - 1));
                    let x = v as i32 as i64;
                    (x.clamp(min, max) as u32, x < min || x > max)
                } else {
                    let max = (1i64 << sat) - 1;
                    let x = v as i32 as i64;
                    (x.clamp(0, max) as u32, x < 0 || x > max)
                };
                self.write_reg(rd, r);
                if q {
                    self.q = true;
                }
            }
            20 | 28 => {
                let lsb = (imm3 << 2) | imm2;
                let w = (l & 31) + 1;
                let v = self.r[rn as usize] >> lsb;
                let mask = if w >= 32 { u32::MAX } else { (1u32 << w) - 1 };
                let r = if op == 20 { sext(v & mask, w) } else { v & mask };
                self.write_reg(rd, r);
            }
            22 => {
                let lsb = (imm3 << 2) | imm2;
                let msb = l & 31;
                if msb >= lsb {
                    let w = msb - lsb + 1;
                    let mask = (if w >= 32 { u32::MAX } else { (1u32 << w) - 1 }) << lsb;
                    let src = if rn == 15 { 0 } else { self.r[rn as usize] << lsb };
                    let r = (self.r[rd as usize] & !mask) | (src & mask);
                    self.write_reg(rd, r);
                }
            }
            _ => {
                let pc = self.r[15];
                self.undefined(pc, h, l);
            }
        }
    }

    fn branch_misc(&mut self, h: u32, l: u32) {
        let pc = self.r[15];
        let j1 = bit(l, 13);
        let j2 = bit(l, 11);
        let s = bit(h, 10);
        if l & 0x5000 == 0x4000 {
            self.undefined(pc, h, l);
        } else if l & 0x5000 == 0x5000 || l & 0x5000 == 0x1000 {
            let i1 = 1 ^ (j1 ^ s);
            let i2 = 1 ^ (j2 ^ s);
            let off = sext((s << 24) | (i1 << 23) | (i2 << 22) | ((h & 0x3FF) << 12) | ((l & 0x7FF) << 1), 25);
            if l & 0x4000 != 0 {
                self.r[14] = pc.wrapping_add(4) | 1;
            }
            self.next_pc = pc.wrapping_add(4).wrapping_add(off);
        } else if bits(h, 9, 7) != 7 {
            let c = bits(h, 9, 6);
            if self.cond(c) {
                let off =
                    sext((s << 20) | (j2 << 19) | (j1 << 18) | ((h & 0x3F) << 12) | ((l & 0x7FF) << 1), 21);
                self.next_pc = pc.wrapping_add(4).wrapping_add(off);
            }
        } else {
            match bits(h, 10, 4) {
                0x38 | 0x39 => self.msr(h & 15, l & 0xFF),
                0x3A => match l & 0xFF {
                    2 => self.wfe(),
                    3 => self.wfi(),
                    _ => {}
                },
                0x3B => {
                    if bits(l, 7, 4) == 2 {
                        self.excl_addr = None;
                    }
                }
                0x3E | 0x3F => {
                    let v = self.mrs(l & 0xFF);
                    self.write_reg(bits(l, 11, 8), v);
                }
                _ => self.undefined(pc, h, l),
            }
        }
    }

    fn mrs(&mut self, sys: u32) -> u32 {
        match sys {
            0..=7 => {
                let x = self.xpsr();
                let mut v = 0;
                if sys & 1 != 0 {
                    v |= x & 0x1FF;
                }
                if sys & 4 == 0 {
                    v |= x & 0xF800_0000;
                }
                v
            }
            8 => {
                if self.control & 2 != 0 && self.exc == 0 {
                    self.sp_other
                } else {
                    self.r[13]
                }
            }
            9 => {
                if self.control & 2 != 0 && self.exc == 0 {
                    self.r[13]
                } else {
                    self.sp_other
                }
            }
            16 => self.primask as u32,
            17 | 18 => self.basepri as u32,
            19 => self.faultmask as u32,
            20 => self.control & 3,
            _ => 0,
        }
    }

    fn msr(&mut self, rn: u32, sys: u32) {
        let v = self.r[rn as usize];
        match sys {
            0..=3 => {
                self.n = v >> 31 & 1 != 0;
                self.z = v >> 30 & 1 != 0;
                self.c = v >> 29 & 1 != 0;
                self.v = v >> 28 & 1 != 0;
                self.q = v >> 27 & 1 != 0;
            }
            8 => {
                if self.control & 2 != 0 && self.exc == 0 {
                    self.sp_other = v;
                } else {
                    self.r[13] = v;
                }
            }
            9 => {
                if self.control & 2 != 0 && self.exc == 0 {
                    self.r[13] = v;
                } else {
                    self.sp_other = v;
                }
            }
            16 => {
                self.primask = v & 1 != 0;
                self.any_pending = true;
            }
            17 => self.basepri = v as u8,
            18 => {
                let n = v as u8;
                if n != 0 && (n < self.basepri || self.basepri == 0) {
                    self.basepri = n;
                }
            }
            19 => self.faultmask = v & 1 != 0,
            20 => {
                if self.exc == 0 && (v ^ self.control) & 2 != 0 {
                    core::mem::swap(&mut self.r[13], &mut self.sp_other);
                }
                if self.exc == 0 {
                    self.control = v & 3;
                } else {
                    self.control = (self.control & 2) | (v & 1);
                }
            }
            _ => {}
        }
        self.any_pending = true;
    }

    fn ldm_stm<B: Bus>(&mut self, b: &mut B, h: u32, l: u32) {
        let pc = self.r[15];
        let op = bits(h, 8, 7);
        let load = bit(h, 4) != 0;
        let wback = bit(h, 5) != 0;
        let n = (h & 15) as usize;
        if op != 1 && op != 2 {
            self.undefined(pc, h, l);
            return;
        }
        let list = l & 0xFFFF;
        let cnt = list.count_ones();
        let base = self.r[n];
        let (mut a, fin) = if op == 1 {
            (base, base.wrapping_add(cnt * 4))
        } else {
            let s = base.wrapping_sub(cnt * 4);
            (s, s)
        };
        if load {
            let mut target = None;
            for k in 0..16 {
                if list >> k & 1 != 0 {
                    let v = self.ld32(b, a);
                    a = a.wrapping_add(4);
                    if k == 15 {
                        target = Some(v);
                    } else {
                        self.r[k] = v;
                    }
                }
            }
            if wback && list >> n & 1 == 0 {
                self.r[n] = fin;
            }
            if let Some(t) = target {
                self.bx(t);
            }
        } else {
            for k in 0..15 {
                if list >> k & 1 != 0 {
                    self.st32(b, a, self.r[k]);
                    a = a.wrapping_add(4);
                }
            }
            if wback {
                self.r[n] = fin;
            }
        }
    }

    fn dual_excl<B: Bus>(&mut self, b: &mut B, h: u32, l: u32) {
        let pc = self.r[15];
        let n = h & 15;
        let t = bits(l, 15, 12) as usize;
        let p = bit(h, 8) != 0;
        let u = bit(h, 7) != 0;
        let w = bit(h, 5) != 0;
        let load = bit(h, 4) != 0;
        if !p && !w {
            if !u {
                // LDREX / STREX
                let a = self.r[n as usize].wrapping_add((l & 0xFF) * 4);
                if load {
                    self.r[t] = self.ld32(b, a);
                    self.excl_addr = Some(a);
                } else {
                    let d = bits(l, 11, 8) as usize;
                    if self.excl_addr.take() == Some(a) {
                        self.st32(b, a, self.r[t]);
                        self.r[d] = 0;
                    } else {
                        self.r[d] = 1;
                    }
                }
                return;
            }
            let op = bits(l, 7, 4);
            if load && op < 2 {
                // TBB / TBH
                let base = self.rr(n);
                let m = self.r[(l & 15) as usize];
                let off = if op == 0 {
                    self.ld8(b, base.wrapping_add(m))
                } else {
                    self.ld16(b, base.wrapping_add(m << 1))
                };
                self.next_pc = pc.wrapping_add(4).wrapping_add(off * 2);
                return;
            }
            let a = self.r[n as usize];
            match (load, op) {
                (true, 4) => {
                    self.r[t] = self.ld8(b, a);
                    self.excl_addr = Some(a);
                }
                (true, 5) => {
                    self.r[t] = self.ld16(b, a);
                    self.excl_addr = Some(a);
                }
                (false, 4) | (false, 5) => {
                    let d = (l & 15) as usize;
                    if self.excl_addr.take() == Some(a) {
                        if op == 4 {
                            self.st8(b, a, self.r[t]);
                        } else {
                            self.st16(b, a, self.r[t]);
                        }
                        self.r[d] = 0;
                    } else {
                        self.r[d] = 1;
                    }
                }
                _ => self.undefined(pc, h, l),
            }
            return;
        }
        // LDRD / STRD
        let t2 = bits(l, 11, 8) as usize;
        let imm = (l & 0xFF) * 4;
        let base = if n == 15 { self.rr(15) & !3 } else { self.r[n as usize] };
        let off = if u { base.wrapping_add(imm) } else { base.wrapping_sub(imm) };
        let a = if p { off } else { base };
        if load {
            let v1 = self.ld32(b, a);
            let v2 = self.ld32(b, a.wrapping_add(4));
            self.r[t] = v1;
            self.r[t2] = v2;
        } else {
            self.st32(b, a, self.r[t]);
            self.st32(b, a.wrapping_add(4), self.r[t2]);
        }
        if w {
            self.r[n as usize] = off;
        }
    }

    fn load_store<B: Bus>(&mut self, b: &mut B, h: u32, l: u32) {
        let pc = self.r[15];
        let size = bits(h, 6, 5);
        let signed = bit(h, 8) != 0;
        let load = bit(h, 4) != 0;
        let n = h & 15;
        let t = bits(l, 15, 12);
        if size == 3 {
            self.undefined(pc, h, l);
            return;
        }
        let (addr, wb): (u32, Option<u32>);
        if n == 15 {
            if !load {
                self.undefined(pc, h, l);
                return;
            }
            let base = self.rr(15) & !3;
            let imm = l & 0xFFF;
            addr = if bit(h, 7) != 0 { base.wrapping_add(imm) } else { base.wrapping_sub(imm) };
            wb = None;
        } else {
            let base = self.r[n as usize];
            if bit(h, 7) != 0 {
                addr = base.wrapping_add(l & 0xFFF);
                wb = None;
            } else if bit(l, 11) != 0 {
                let imm = l & 0xFF;
                let p = bit(l, 10) != 0;
                let u = bit(l, 9) != 0;
                let w = bit(l, 8) != 0;
                let off = if u { base.wrapping_add(imm) } else { base.wrapping_sub(imm) };
                addr = if p { off } else { base };
                wb = if w { Some(off) } else { None };
            } else {
                let m = self.r[(l & 15) as usize];
                addr = base.wrapping_add(m << bits(l, 5, 4));
                wb = None;
            }
        }
        if load {
            if t == 15 && size != 2 {
                return; // PLD / PLI hints
            }
            let v = match (size, signed) {
                (0, false) => self.ld8(b, addr),
                (0, true) => sext(self.ld8(b, addr), 8),
                (1, false) => self.ld16(b, addr),
                (1, true) => sext(self.ld16(b, addr), 16),
                _ => self.ld32(b, addr),
            };
            if let Some(x) = wb {
                self.r[n as usize] = x;
            }
            if t == 15 {
                self.bx(v);
            } else {
                self.r[t as usize] = v;
            }
        } else {
            let v = self.r[t as usize];
            match size {
                0 => self.st8(b, addr, v),
                1 => self.st16(b, addr, v),
                _ => self.st32(b, addr, v),
            }
            if let Some(x) = wb {
                self.r[n as usize] = x;
            }
        }
    }

    fn dp_reg(&mut self, h: u32, l: u32) {
        let pc = self.r[15];
        let rn = h & 15;
        let rd = bits(l, 11, 8) as usize;
        let rm = l & 15;
        let op = bits(h, 7, 4);
        let op2 = bits(l, 7, 4);
        if op < 8 && op2 == 0 {
            let s = bit(h, 4) != 0;
            let (r, c) = shift_c(self.r[rn as usize], bits(h, 6, 5), self.r[rm as usize] & 0xFF, self.c);
            self.r[rd] = r;
            if s {
                self.set_nz(r);
                self.c = c;
            }
        } else if op < 6 && op2 >= 8 {
            let v = self.r[rm as usize].rotate_right(bits(l, 5, 4) * 8);
            let e = match op {
                0 => sext(v & 0xFFFF, 16),
                1 => v & 0xFFFF,
                4 => sext(v & 0xFF, 8),
                5 => v & 0xFF,
                _ => {
                    self.undefined(pc, h, l);
                    return;
                }
            };
            self.r[rd] = if rn == 15 { e } else { self.r[rn as usize].wrapping_add(e) };
        } else if op == 9 && op2 & 12 == 8 {
            let m = self.r[rm as usize];
            self.r[rd] = match op2 & 3 {
                0 => m.swap_bytes(),
                1 => ((m & 0x00FF_00FF) << 8) | ((m >> 8) & 0x00FF_00FF),
                2 => m.reverse_bits(),
                _ => sext(((m & 0xFF) << 8) | ((m >> 8) & 0xFF), 16),
            };
        } else if op == 11 && op2 == 8 {
            self.r[rd] = self.r[rm as usize].leading_zeros();
        } else {
            self.undefined(pc, h, l);
        }
    }
}
