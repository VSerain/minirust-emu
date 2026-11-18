//! Memory map and peripherals of the RKnano SoC.
use crate::accel::{Imdct, LpcAccel, Synth};
use crate::bluetooth::Bluetooth;
use crate::cpu::Bus;
use crate::disk::Disk;
use crate::dma::{Dmac, CHANNELS};
use crate::i2c::I2c;
use crate::image::Image;
use crate::mailbox::Mailbox;
use crate::mmc::{CardKind, Mmc};
use crate::panel::Panel;
use crate::usb::Otg;
use crate::vfat::{FileSource, VolumeBuilder};
use std::collections::BTreeMap;

pub const GPIO_BASE: [u32; 3] = [0x4016_0000, 0x4017_0000, 0x5003_0000];
pub const UART_BASE: u32 = 0x400C_0000;
pub const UART1_BASE: u32 = 0x400B_0000;
pub const ADC_BASE: u32 = 0x400D_0000;
pub const CRU_BASE: u32 = 0x4018_0000;
pub const DMAC_BASE: u32 = 0x6000_0000;
pub const SD_BASE: u32 = 0x6002_0000;
pub const EMMC_BASE: u32 = 0x6003_0000;
pub const VOP_BASE: u32 = 0x6007_0000;
pub const USB_BASE: u32 = 0x6008_0000;
pub const MAILBOX_BASE: u32 = 0x4011_0000;
pub const I2S1_BASE: u32 = 0x4003_0000;
pub const I2C0_BASE: u32 = 0x4004_0000;
pub const I2C1_BASE: u32 = 0x4005_0000;
pub const LPC_BASE: u32 = 0x0106_0000;
pub const IMDCT_BASE: u32 = 0x6001_0000;
pub const SYNTH_BASE: u32 = 0x6005_0000;
pub const HIGH_DMAC_BASE: u32 = 0x0107_0000;
const I2S_TXDR: u32 = I2S1_BASE + 0x24;
/// Audio PLL registers inside the ACODEC block.
const ACODEC_PLL: u32 = 0x4009_0200;
const HIGH_DMA_CYCLES_PER_WORD: u64 = 2;

/// Pin levels driven from outside the SoC, per GPIO port.
#[derive(Default)]
pub struct Gpio {
    pub data: u32,
    pub dir: u32,
    pub input: u32,
}

/// Physical keys on the resistor ladder (mid-band ADC readings).
pub const KEY_NONE: u32 = 1023;
/// GPIO2.6: the firmware holds this high to stay powered.
const POWER_HOLD: u32 = 1 << 6;
/// GPIO2.7 powers the Bluetooth module.
const BT_POWER: u32 = 1 << 7;
/// GPIO0.11: card detect, low when a card is in the slot.
pub const SD_DETECT: u32 = 1 << 11;
/// LBA of the user volume's MBR on the 8 GB internal storage.
pub const USER_MBR_LBA: u32 = 0xA6000;
/// Données de notre firmware (réglages, médiathèque) : après l'index de l'origine, avant le
/// volume utilisateur (`firmware/src/engine/storage/layout.rs`, zone système de 128 Mo).
pub const PRIVATE_LBA: u32 = 0x9A000;
pub const USER_PART_OFFSET: u32 = 0x40;

pub const RAM0_BASE: u32 = 0x0300_0000;
/// 640 Ko, mesurés sur un vrai lecteur par le firmware de diagnostic (au-delà : faute).
pub const RAM0_SIZE: usize = 0xA_0000;
pub const RAM1_BASE: u32 = 0x0100_0000;
pub const RAM1_SIZE: usize = 0x6_0000;

/// The two hardware revisions sold as the Echo Mini.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Variant {
    /// 8 GB eMMC, firmware `HIFIECxx.IMG`.
    Emmc8G,
    /// 512 MB SD NAND on the same host controller, firmware `MINIVxx.IMG`.
    SdNand512M,
}

impl Variant {
    pub fn sectors(self) -> u32 {
        match self {
            Variant::Emmc8G => 15_269_888,
            Variant::SdNand512M => 1_000_000,
        }
    }

    fn card(self) -> CardKind {
        match self {
            Variant::Emmc8G => CardKind::Emmc,
            Variant::SdNand512M => CardKind::Sd,
        }
    }
}

#[derive(Default, Clone, Copy)]
pub struct Touch {
    pub reads: u64,
    pub writes: u64,
    pub first_pc: u32,
    pub last_pc: u32,
    pub last_write: u32,
}

/// Ce que contient la BSS au saut dans le firmware : le chargeur ne l'efface pas.
const BSS_LEFTOVER: u8 = 0xA5;

pub struct Soc {
    pub ram0: Vec<u8>,
    pub ram1: Vec<u8>,
    /// Backing store for registers without a dedicated model.
    pub regs: BTreeMap<u32, u32>,
    pub touched: BTreeMap<u32, Touch>,
    pub pc: u32,
    pub trace_mmio: bool,
    /// Exploration mode: per (core, register, code address), reads, writes and
    /// the last value written.
    pub record: bool,
    /// Watched RAM range [lo, hi): writes counted per core, with the lowest and highest
    /// address each core touched (REPL `watch` / `watched`).
    pub watch: (u32, u32),
    pub watch_hits: [(u64, u32, u32); 2],
    pub access: BTreeMap<(u8, u32, u32), (u64, u64, u32)>,
    pub log: Vec<String>,
    /// Accesses outside the RAM and outside every block the stock firmware uses: on the real
    /// player they may fault or do nothing, where the emulator keeps the value. Per (core,
    /// address): code address of the first one, reads, writes.
    pub unknown: BTreeMap<(u8, u32), (u32, u64, u64)>,
    /// State of the registers written through a mask (GRF pin functions, CRU clock gates
    /// and resets): the top half picks the bits, the bottom half gives them.
    pub masked: BTreeMap<u32, u16>,
    /// Peripherals used while the real chip would not let them work: pin left as GPIO,
    /// clock gated. The emulator runs them anyway; see `check_hardware`.
    pub warnings: std::collections::BTreeSet<&'static str>,
    pub gpio: [Gpio; 3],
    pub emmc: Mmc,
    pub sd: Mmc,
    pub panel: Panel,
    pub uart_out: Vec<u8>,
    pub adc_ctrl: u32,
    pub adc_battery: u32,
    pub adc_key: u32,
    /// The system DMA controller and the one on core 1's bus.
    pub dmacs: [Dmac; 2],
    pub lpc: LpcAccel,
    pub imdct: Imdct,
    pub synth: Synth,
    pub vop_log: Vec<(u8, u32)>,
    pub vop_con_hist: BTreeMap<u32, u64>,
    pub mailbox: Mailbox,
    /// Memory a message pointed at, taken as it was sent; see `Soc::record`.
    pub mail_snapshots: Vec<[u32; 12]>,
    pub bluetooth: Bluetooth,
    pub i2c0: I2c,
    pub i2c1: I2c,
    /// Emulated time in core clock cycles, and that clock's frequency.
    i2s_cru_div: u32,
    high_dma_busy: [Option<u64>; CHANNELS],
    /// When firmware dropped the power rail, ending a clean shutdown.
    pub power_off_at: Option<u64>,
    pub cycles: u64,
    pub cpu_hz: u64,
    /// True while a USB cable is plugged in.
    pub usb_cable: bool,
    pub otg: Otg,
    /// Log reads too when tracing.
    pub trace_reads: bool,
    /// Emulated seconds, accumulated so clock changes cannot make time jump.
    pub seconds: f64,
    /// Interleaved stereo samples leaving the I2S port.
    pub audio: Vec<i16>,
    pub audio_rate: u32,
    /// Samples sent to the I2S port so far.
    pub audio_samples: u64,
    /// Per DMA channel: when the block now playing has drained.
    i2s_busy: [Option<u64>; CHANNELS],
    /// Set when firmware moves core 1 in or out of reset (true = released).
    pub core1_reset_event: Option<bool>,
    panel_wr: bool,
}

impl Soc {
    #[inline(always)]
    fn note_watch(&mut self, core: u8, a: u32) {
        if a >= self.watch.0 && a < self.watch.1 {
            let hit = &mut self.watch_hits[(core & 1) as usize];
            hit.0 += 1;
            hit.1 = hit.1.min(a);
            hit.2 = hit.2.max(a);
        }
    }
}

impl Soc {
    pub fn new(img: &Image, variant: Variant) -> Self {
        let mut gpio: [Gpio; 3] = Default::default();
        gpio[0].input |= SD_DETECT;
        Soc {
            gpio,
            emmc: Mmc::internal(variant.card(), Disk::internal(img, variant.sectors())),
            sd: Mmc::new(CardKind::None, Disk::blank(0)),
            panel: Panel::new(),
            uart_out: Vec::new(),
            adc_ctrl: 0,
            adc_battery: 800,
            adc_key: KEY_NONE,
            dmacs: Default::default(),
            lpc: LpcAccel::default(),
            imdct: Imdct::new(),
            synth: Synth::new(),
            vop_log: Vec::new(),
            vop_con_hist: BTreeMap::new(),
            mailbox: Mailbox::default(),
            mail_snapshots: Vec::new(),
            bluetooth: Bluetooth::default(),
            i2c0: I2c::new(true),
            i2c1: I2c::new(false),
            i2s_cru_div: 4,
            high_dma_busy: [None; CHANNELS],
            power_off_at: None,
            cycles: 0,
            cpu_hz: 96_000_000,
            usb_cable: false,
            otg: Otg::default(),
            trace_reads: true,
            seconds: 0.0,
            audio: Vec::new(),
            audio_rate: 44_100,
            audio_samples: 0,
            i2s_busy: [None; CHANNELS],
            core1_reset_event: None,
            panel_wr: false,
            ram0: vec![0; RAM0_SIZE],
            ram1: vec![0; RAM1_SIZE],
            // Le chargeur de la puce laisse le cœur sur la PLL (CRU 0x10 bit 0) : l'origine
            // le teste et repasse sur le quartz avant de reprogrammer la PLL. Une séquence qui
            // l'oublie éteint la PLL qui fait tourner le cœur, et fige le vrai lecteur.
            regs: BTreeMap::from([(CRU_BASE + 0x10, 1)]),
            touched: BTreeMap::new(),
            pc: 0,
            trace_mmio: false,
            record: false,
            watch: (0, 0),
            watch_hits: [(0, u32::MAX, 0); 2],
            access: BTreeMap::new(),
            log: Vec::new(),
            unknown: BTreeMap::new(),
            masked: BTreeMap::new(),
            warnings: std::collections::BTreeSet::new(),
        }
    }

    /// What the boot ROM does: place modules 0 and 1 (the resident kernel and
    /// the init overlay `main` calls straight away), return the entry (SP, PC).
    /// Their BSS is left dirty, as on the real player.
    pub fn boot_load(&mut self, img: &Image) -> (u32, u32) {
        for m in img.modules.iter().take(2) {
            let code = img.slice(m.code_load, m.code_len).to_vec();
            let data = img.slice(m.data_load, m.data_len).to_vec();
            self.poke(m.code_exec, &code);
            self.poke(m.data_exec, &data);
            // Le chargeur ne remet pas la BSS à zéro : l'origine le fait elle-même dans son
            // premier code. Un motif non nul fait échouer ici un firmware qui l'oublierait.
            self.poke(m.bss_exec, &vec![BSS_LEFTOVER; m.bss_len as usize]);
        }
        let m = img.modules[0];
        let sp = self.peek32(m.data_exec);
        let pc = self.peek32(m.data_exec + 4);
        (sp, pc)
    }

    pub fn poke(&mut self, addr: u32, bytes: &[u8]) {
        for (i, b) in bytes.iter().enumerate() {
            if let Some(p) = self.ram_mut(addr + i as u32) {
                *p = *b;
            }
        }
    }

    pub fn peek32(&self, a: u32) -> u32 {
        let mut v = 0;
        for i in 0..4 {
            v |= (self.ram_ref(a + i).copied().unwrap_or(0) as u32) << (i * 8);
        }
        v
    }

    #[inline(always)]
    fn ram_ref(&self, a: u32) -> Option<&u8> {
        let o = a.wrapping_sub(RAM0_BASE) as usize;
        if o < RAM0_SIZE {
            return Some(&self.ram0[o]);
        }
        let o = a.wrapping_sub(RAM1_BASE) as usize;
        if o < RAM1_SIZE {
            return Some(&self.ram1[o]);
        }
        None
    }

    #[inline(always)]
    fn ram_mut(&mut self, a: u32) -> Option<&mut u8> {
        let o = a.wrapping_sub(RAM0_BASE) as usize;
        if o < RAM0_SIZE {
            return Some(&mut self.ram0[o]);
        }
        let o = a.wrapping_sub(RAM1_BASE) as usize;
        if o < RAM1_SIZE {
            return Some(&mut self.ram1[o]);
        }
        None
    }

    /// Modelled registers. `None` falls through to the generic register file.
    fn model_read(&mut self, a: u32) -> Option<u32> {
        if a == GRF_USB_STATUS {
            let base = self.regs.get(&a).copied().unwrap_or(0);
            return Some(if self.usb_cable { base | USB_VBUS } else { base & !USB_VBUS });
        }
        let (base, off) = (a & 0xFFFF_0000, a & 0xFFFF);
        Some(match base {
            EMMC_BASE => self.emmc.read(off),
            SD_BASE => self.sd.read(off),
            DMAC_BASE => self.dmacs[0].read(off),
            HIGH_DMAC_BASE => self.dmacs[1].read(off),
            LPC_BASE => self.lpc.read(off),
            IMDCT_BASE => self.imdct.read(off),
            SYNTH_BASE => self.synth.read(off),
            MAILBOX_BASE => self.mailbox.read(off),
            UART1_BASE => self.bluetooth.read(off),
            USB_BASE => {
                self.otg.now = self.seconds;
                self.otg.pc = self.pc;
                self.otg.read(off)
            }
            I2C0_BASE => self.i2c0.read(off),
            I2C1_BASE => {
                self.i2c1.now = self.seconds;
                self.i2c1.read(off)
            }
            I2S1_BASE if off == 0x20 => 0, // CLR bits clear themselves
            CRU_BASE if off == 4 || off == 0x14 => {
                // PLL control words: bit 10 reports lock.
                self.regs.get(&a).copied().unwrap_or(0) | 1 << 10
            }
            UART_BASE => match off {
                0x14 => 0x60, // LSR: transmitter empty
                0x7C => 0x06, // USR: TX FIFO not full and empty
                _ => return None,
            },
            ADC_BASE => match off {
                0x00 => {
                    if self.adc_ctrl & 7 == 0 {
                        self.adc_battery
                    } else {
                        self.adc_key
                    }
                }
                0x04 => 0,
                0x08 => self.adc_ctrl,
                _ => return None,
            },
            _ => {
                for (i, b) in GPIO_BASE.iter().enumerate() {
                    if base == *b {
                        let g = &self.gpio[i];
                        return match off {
                            0x00 => Some(g.data),
                            0x04 => Some(g.dir),
                            0x50 => Some((g.data & g.dir) | (g.input & !g.dir)),
                            _ => None,
                        };
                    }
                }
                return None;
            }
        })
    }

    fn model_write(&mut self, a: u32, v: u32) -> bool {
        let (base, off) = (a & 0xFFFF_0000, a & 0xFFFF);
        if a == PWM_CONTROL {
            self.panel.backlight = v & PWM_ENABLE != 0;
        }
        match base {
            EMMC_BASE => self.emmc.write(off, v),
            SD_BASE => self.sd.write(off, v),
            DMAC_BASE => self.dmacs[0].write(off, v),
            HIGH_DMAC_BASE => self.dmacs[1].write(off, v),
            LPC_BASE => self.lpc.write(off, v),
            IMDCT_BASE => self.imdct.write(off, v),
            SYNTH_BASE => self.synth.write(off, v),
            MAILBOX_BASE => {
                let before = self.mailbox.log.len();
                self.mailbox.write(off, v);
                if self.record && self.mailbox.log.len() != before {
                    let snapshot = std::array::from_fn(|word| self.peek32(v.wrapping_add(word as u32 * 4)));
                    self.mail_snapshots.push(snapshot);
                }
            }
            UART1_BASE => self.bluetooth.write(off, v, self.cycles),
            USB_BASE => {
                self.otg.now = self.seconds;
                self.otg.pc = self.pc;
                self.otg.write(off, v)
            }
            I2C0_BASE => self.i2c0.write(off, v),
            I2C1_BASE => {
                self.i2c1.now = self.seconds;
                self.i2c1.write(off, v)
            }
            I2S1_BASE if off == 0x24 => self.i2s_sample(v),
            CRU_BASE if off == 0x20 && v >> 16 & 0x7F == 0x7F => {
                // I2S clock divider, with its write enable in the top half.
                self.i2s_cru_div = v & 0x7F;
                return false;
            }
            CRU_BASE if off == 0xCC && v & (1 << 18) != 0 => {
                // CAL_CORE soft reset: bit 2 with its write enable in bit 18.
                self.core1_reset_event = Some(v & 4 == 0);
                return false;
            }
            VOP_BASE if off == 0x28 => {
                if self.vop_log.len() < 3000 {
                    self.vop_log.push((0, v));
                }
                self.panel.command(v as u8)
            }
            VOP_BASE if off == 0x2C => {
                if self.vop_log.len() < 3000 {
                    self.vop_log.push((1, v));
                }
                let con = self.regs.get(&VOP_BASE).copied().unwrap_or(0);
                *self.vop_con_hist.entry(con).or_insert(0) += 1;
                if self.vop_wide(con) {
                    self.panel.pixel_word(v as u16);
                } else {
                    self.panel.data(v as u8);
                }
            }
            UART_BASE if off == 0 && self.regs.get(&(UART_BASE + 0x0C)).copied().unwrap_or(0) & 0x80 == 0 => {
                self.uart_out.push(v as u8)
            }
            ADC_BASE if off == 8 => {
                // Conversions finish at once: a rising START flags completion.
                let started = v & 0x10 != 0 && self.adc_ctrl & 0x10 == 0;
                self.adc_ctrl = if started { v | 0x40 } else { v };
            }
            b if b == GPIO_BASE[0] && off == 0 => {
                self.gpio[0].data = v;
                self.panel_bus(v);
            }
            _ => {
                for (i, b) in GPIO_BASE.iter().enumerate() {
                    if base == *b {
                        match off {
                            0x00 => {
                                // GPIO2.6 holds the power rail on.
                                if i == 2 {
                                    if self.gpio[2].data & POWER_HOLD != 0 && v & POWER_HOLD == 0 {
                                        self.power_off_at = Some(self.cycles);
                                    }
                                }
                                self.gpio[i].data = v;
                                if i == 2 {
                                    self.bluetooth.set_power(v & BT_POWER != 0, self.cycles);
                                }
                            }
                            0x04 => self.gpio[i].dir = v,
                            _ => return false,
                        }
                        return true;
                    }
                }
                return false;
            }
        }
        true
    }

    /// ADC control: bit 5 enables the interrupt, bit 6 is its status.
    pub fn adc_irq_active(&self) -> bool {
        self.adc_ctrl & 0x60 == 0x60
    }

    pub fn lpc_jobs(&self) -> u64 {
        self.lpc.jobs
    }

    /// Mount a host folder in the microSD slot.
    pub fn insert_sd(&mut self, sectors: u32, b: VolumeBuilder, src: Box<dyn FileSource>) {
        let mut disk = Disk::blank(sectors);
        disk.mount(0, 2048, b, src);
        self.sd = Mmc::new(CardKind::Sd, disk);
        self.gpio[0].input &= !SD_DETECT;
    }

    /// Insert a card holding a raw disk image (any file system: exFAT, FAT16...).
    pub fn insert_sd_disk(&mut self, disk: Disk) {
        self.sd = Mmc::new(CardKind::Sd, disk);
        self.gpio[0].input &= !SD_DETECT;
    }

    /// Take the card out of the slot.
    pub fn eject_sd(&mut self) {
        self.sd = Mmc::new(CardKind::None, Disk::blank(0));
        self.gpio[0].input |= SD_DETECT;
    }

    /// Back the internal user volume with a host folder.
    pub fn mount_internal(&mut self, b: VolumeBuilder, src: Box<dyn FileSource>) {
        self.emmc.disk.mount(USER_MBR_LBA, USER_PART_OFFSET, b, src);
    }

    /// Bus width selected in VOP_MCU_CON.
    #[inline(always)]
    fn vop_wide(&self, con: u32) -> bool {
        con & 6 != 0
    }

    /// Bit-banged 8080 bus on GPIO0: data 23:16, WR 24, D/C 25.
    #[inline(always)]
    fn panel_bus(&mut self, v: u32) {
        let wr = v >> 24 & 1 != 0;
        if wr && !self.panel_wr {
            let d = (v >> 16) as u8;
            if v >> 25 & 1 != 0 {
                self.panel.data(d);
            } else {
                self.panel.command(d);
            }
        }
        self.panel_wr = wr;
    }

    /// Move data for every enabled channel whose peripheral side is ready.
    pub fn dma_tick(&mut self) {
        for d in 0..2 {
            if self.dmacs[d].enabled == 0 {
                continue;
            }
            for n in 0..CHANNELS {
                if self.dmacs[d].enabled >> n & 1 != 0 {
                    self.dma_channel(d, n);
                }
            }
        }
    }

    fn dma_ready(&self, c: &crate::dma::Channel) -> bool {
        let fifo = |a: u32, b: u32| a & 0xFFFF_0000 == b && a & 0xFFFF >= 0x200;
        if c.sar == LPC_BASE + 0xA0 {
            return self.lpc.output_ready();
        }
        let need = (c.ctl_hi & 0xFFF) as usize;
        if fifo(c.sar, EMMC_BASE) {
            return self.emmc.fifo_len() >= need.min(1);
        }
        if fifo(c.sar, SD_BASE) {
            return self.sd.fifo_len() >= need.min(1);
        }
        if fifo(c.dar, EMMC_BASE) {
            return self.emmc.write_armed();
        }
        if fifo(c.dar, SD_BASE) {
            return self.sd.write_armed();
        }
        true
    }

    /// One FIFO word: 32-bit mode holds one left-justified channel sample,
    /// 16-bit mode packs both channels.
    fn i2s_sample(&mut self, v: u32) {
        let txcr = self.regs.get(&I2S1_BASE).copied().unwrap_or(0);
        self.audio_samples += 1;
        if txcr & 0x1F == 0x1F {
            self.audio.push((v >> 16) as i16);
        } else {
            self.audio.push(v as i16);
            self.audio.push((v >> 16) as i16);
        }
    }

    /// Sample rate from the clock tree: audio PLL / CRU divider / I2S dividers.
    fn update_audio_rate(&mut self) {
        let reg = |s: &Soc, a: u32| s.regs.get(&a).copied().unwrap_or(0);
        let b = reg(self, ACODEC_PLL + 0x08);
        let c = reg(self, ACODEC_PLL + 0x0C);
        let d = reg(self, ACODEC_PLL + 0x10) >> 4 & 0xF;
        // Output of each setting in the firmware's PLL tables, in kHz.
        let pll_khz: u64 = match (b, c, d) {
            (0x30, 0x32, 8) => 20_480,
            (0x60, 0x32, 8) => 40_960,
            (0x60, 0x19, 8) => 81_920,
            (0x12, 0x19, 3) => 28_224,
            (0x24, 0x19, 3) => 56_448,
            (0x49, 0x19, 3) => 112_896,
            (0x18, 0x19, 0xA) => 30_720,
            (0x30, 0x19, 0xA) => 61_440,
            (0x30, 0x19, 9) => 122_880,
            _ => return,
        };
        let ckr = reg(self, I2S1_BASE + 0x08);
        let mdiv = (ckr >> 16 & 0xFF) as u64 + 1;
        let tsd = (ckr & 0xFF) as u64 + 1;
        let rate = pll_khz * 1000 / (self.i2s_cru_div as u64 + 1) / mdiv / tsd;
        if rate != 0 {
            self.audio_rate = rate as u32;
        }
    }

    /// Emulated cycles the I2S port takes to shift out `words` FIFO words.
    fn i2s_duration(&self, words: u32) -> u64 {
        let txcr = self.regs.get(&I2S1_BASE).copied().unwrap_or(0);
        let frames = if txcr & 0x1F == 0x1F { words as u64 / 2 } else { words as u64 };
        frames * self.cpu_hz / self.audio_rate.max(1) as u64
    }

    /// Load the next linked-list item into the channel registers.
    fn dma_load_item(&mut self, d: usize, n: usize, item: u32) {
        let l = item & !3;
        let (src, dst, next, lo, hi) =
            (self.peek32(l), self.peek32(l + 4), self.peek32(l + 8), self.peek32(l + 12), self.peek32(l + 16));
        let ch = &mut self.dmacs[d].ch[n];
        ch.sar = src;
        ch.dar = dst;
        ch.llp = next;
        ch.ctl_lo = lo;
        ch.ctl_hi = hi;
    }

    fn dma_channel(&mut self, d: usize, n: usize) {
        if self.dmacs[d].fresh >> n & 1 != 0 {
            // With list mode on, the channel fetches its first block from LLP
            // and ignores the block registers.
            self.dmacs[d].fresh &= !(1 << n);
            let c = self.dmacs[d].ch[n];
            if c.ctl_lo >> 27 & 3 != 0 && c.llp & !3 != 0 {
                self.dma_load_item(d, n, c.llp);
            }
        }
        loop {
            let c = self.dmacs[d].ch[n];
            // Core 1's controller takes real time: its driver checks a flag
            // then sleeps, which an instant completion would slip between.
            if d == 1 {
                if let Some(t) = self.high_dma_busy[n] {
                    if self.cycles < t {
                        return;
                    }
                    self.high_dma_busy[n] = None;
                    if self.dma_block_done(d, n, c) {
                        continue;
                    }
                    return;
                }
            }
            if !self.dma_ready(&c) {
                return;
            }
            if c.dar == I2S_TXDR {
                // Le vrai DMA n'avance vers l'I2S qu'avec son handshake matériel, le n° 2 :
                // relevé sur l'origine (`CFG_LO` bit 10 à 0, `CFG_HI` = 0x1007).
                let hardware = c.cfg_lo >> 10 & 1 == 0;
                if !hardware || c.cfg_hi >> 11 & 0xF != I2S_TX_HANDSHAKE {
                    self.warnings.insert("DMA vers l'I2S sans son handshake materiel n.2 (CFG_LO bit 10, CFG_HI)");
                    return;
                }
                // The port drains at the sample rate, which paces the channel.
                match self.i2s_busy[n] {
                    None => {
                        self.update_audio_rate();
                        let count = c.ctl_hi & 0xFFF;
                        let mut sa = c.sar;
                        for _ in 0..count {
                            let v = self.read32(0, sa);
                            self.i2s_sample(v);
                            sa = sa.wrapping_add(4);
                        }
                        self.dmacs[d].ch[n].sar = sa;
                        self.i2s_busy[n] = Some(self.cycles + self.i2s_duration(count));
                        return;
                    }
                    Some(t) if self.cycles < t => return,
                    Some(_) => self.i2s_busy[n] = None,
                }
                if self.dma_block_done(d, n, c) {
                    continue;
                }
                return;
            }
            let width = 1u32 << ((c.ctl_lo >> 4) & 7).min(2);
            let dwidth = 1u32 << ((c.ctl_lo >> 1) & 7).min(2);
            let count = c.ctl_hi & 0xFFF;
            let bytes = count * width;
            let step = |mode: u32, w: u32| -> i32 {
                match mode {
                    0 => w as i32,
                    1 => -(w as i32),
                    _ => 0,
                }
            };
            let sstep = step((c.ctl_lo >> 9) & 3, width);
            let dstep = step((c.ctl_lo >> 7) & 3, dwidth);
            let (mut sa, mut da) = (c.sar, c.dar);
            if width == dwidth {
                for _ in 0..count {
                    match width {
                        1 => {
                            let v = self.read8(0, sa);
                            self.write8(0, da, v);
                        }
                        2 => {
                            let v = self.read16(0, sa);
                            self.write16(0, da, v);
                        }
                        _ => {
                            let v = self.read32(0, sa);
                            self.write32(0, da, v);
                        }
                    }
                    sa = sa.wrapping_add(sstep as u32);
                    da = da.wrapping_add(dstep as u32);
                }
            } else {
                // Packing between widths goes byte by byte through a buffer.
                let mut buf = Vec::with_capacity(bytes as usize);
                for _ in 0..count {
                    match width {
                        1 => buf.push(self.read8(0, sa)),
                        2 => buf.extend_from_slice(&self.read16(0, sa).to_le_bytes()),
                        _ => buf.extend_from_slice(&self.read32(0, sa).to_le_bytes()),
                    }
                    sa = sa.wrapping_add(sstep as u32);
                }
                for w in buf.chunks(dwidth as usize) {
                    match dwidth {
                        1 => self.write8(0, da, w[0]),
                        2 if w.len() == 2 => self.write16(0, da, u16::from_le_bytes([w[0], w[1]])),
                        4 if w.len() == 4 => self.write32(0, da, u32::from_le_bytes([w[0], w[1], w[2], w[3]])),
                        _ => {}
                    }
                    da = da.wrapping_add(dstep as u32);
                }
            }
            self.dmacs[d].ch[n].sar = sa;
            self.dmacs[d].ch[n].dar = da;
            if d == 1 {
                self.high_dma_busy[n] = Some(self.cycles + count as u64 * HIGH_DMA_CYCLES_PER_WORD);
                return;
            }
            if !self.dma_block_done(d, n, c) {
                return;
            }
        }
    }

    /// Finish a block; true when a linked-list item follows.
    fn dma_block_done(&mut self, d: usize, n: usize, c: crate::dma::Channel) -> bool {
        self.dmacs[d].transfers += 1;
        self.dmacs[d].raw_block |= 1 << n;
        if c.ctl_lo >> 27 & 3 != 0 && c.llp & !3 != 0 {
            self.dma_load_item(d, n, c.llp);
            return true;
        }
        self.dmacs[d].enabled &= !(1 << n);
        self.dmacs[d].raw_tfr |= 1 << n;
        false
    }

    fn masked_bits(&self, a: u32) -> u16 {
        self.masked.get(&a).copied().unwrap_or(0)
    }

    /// Track masked registers, and note the uses the real chip would refuse. Gates count as
    /// open until written, GRF pins as GPIO (their state after reset).
    fn check_hardware(&mut self, a: u32, v: u32) {
        if (GRF_BASE..GRF_BASE + 0x100).contains(&a) || (CRU_GATES..CRU_RESETS_END).contains(&a) {
            let mask = (v >> 16) as u16;
            let old = self.masked_bits(a);
            self.masked.insert(a, old & !mask | v as u16 & mask);
            if a == CRU_BASE + 0xCC && mask & 4 != 0 && v & 4 == 0 && self.masked_bits(CRU_BASE + 0x8C) & 0x1FF != 0 {
                self.warnings.insert("coeur 1 demarre sans l'horloge de sa RAM (CRU 0x8C bits 0-8)");
            }
            return;
        }
        let problem = match a {
            // Panel commands only: pixels are too frequent to check.
            _ if a == VOP_BASE + 0x28 => (self.masked_bits(GRF_BASE + 0x08) != 0x5555 || self.masked_bits(GRF_BASE + 0x0C) & 0xF != 5)
                .then_some("ecran utilise sans ses broches de bus (GRF 0x08 / 0x0C, GPIO0.16-25)"),
            PWM_CONTROL if v & PWM_ENABLE != 0 => (self.masked_bits(GRF_BASE + 0x40) >> 8 & 3 != 1)
                .then_some("retroeclairage sans sa broche PWM (GRF 0x40, GPIO2.4)"),
            _ if a == I2S1_BASE + 0x1C && v & 1 != 0 => (self.masked_bits(CRU_BASE + 0x84) & 0b1101 != 0)
                .then_some("I2S lancee sans ses horloges (CRU 0x84 bits 0, 2, 3)"),
            _ if a == ADC_BASE + 8 && v & 0x10 != 0 => (self.masked_bits(CRU_BASE + 0x80) & 1 << 10 != 0)
                .then_some("SARADC lance sans son horloge (CRU 0x80 bit 10)"),
            _ => None,
        };
        if let Some(problem) = problem {
            self.warnings.insert(problem);
        }
    }

    /// Count an access outside the known blocks; a firmware walking through memory would add
    /// one entry per word, so the list stops growing at `UNKNOWN_LIMIT` addresses.
    fn note_unknown(&mut self, core: u8, a: u32, write: bool) {
        if self.unknown.len() >= UNKNOWN_LIMIT && !self.unknown.contains_key(&(core, a)) {
            return;
        }
        let e = self.unknown.entry((core, a)).or_insert((self.pc, 0, 0));
        if write {
            e.2 += 1;
        } else {
            e.1 += 1;
        }
    }

    fn mmio_read(&mut self, core: u8, a: u32) -> u32 {
        if !known_block(a) {
            // Nothing answers there: reads give 0, like missing memory.
            self.note_unknown(core, a, false);
            return 0;
        }
        let v = match self.model_read(a) {
            Some(v) => v,
            None => self.regs.get(&a).copied().unwrap_or(0),
        };
        let pc = self.pc;
        // Diagnostics only: this path is too hot to pay for them during normal running.
        if self.record {
            let t = self.touched.entry(a).or_default();
            if t.reads == 0 && t.writes == 0 {
                t.first_pc = pc;
            }
            t.reads += 1;
            t.last_pc = pc;
            self.access.entry((core, a, pc)).or_default().0 += 1;
        }
        if self.trace_mmio && a < TRACE_BELOW && self.trace_reads {
            self.log.push(format!("[{core}] {pc:08x} R {a:08x} = {v:08x}"));
        }
        v
    }

    fn mmio_write(&mut self, core: u8, a: u32, v: u32) {
        let pc = self.pc;
        if !known_block(a) {
            // Nothing answers there: the write is lost.
            self.note_unknown(core, a, true);
            return;
        }
        if self.record {
            let t = self.touched.entry(a).or_default();
            if t.reads == 0 && t.writes == 0 {
                t.first_pc = pc;
            }
            t.writes += 1;
            t.last_write = v;
            let e = self.access.entry((core, a, pc)).or_default();
            e.1 += 1;
            e.2 = v;
        }
        self.check_hardware(a, v);
        if !self.model_write(a, v) {
            self.regs.insert(a, v);
        }
        // Les registres des contrôleurs de stockage (pas leur FIFO) aussi : peu nombreux.
        let storage = (a & 0xFFFE_0000 == 0x6002_0000) && a & 0xFFFF < 0x100;
        // Le DMA du cœur 0 aussi : sa configuration (handshake, sens) ne se voit pas ailleurs.
        let dma = a & 0xFFFF_F000 == 0x6000_0000;
        // Les réglages du VOP, sans le flot des commandes et des pixels.
        let vop = a & 0xFFFF_0000 == VOP_BASE && !matches!(a & 0xFFFF, 0x00 | 0x28 | 0x2C);
        if self.trace_mmio && (a < TRACE_BELOW || storage || dma || vop) {
            self.log.push(format!("[{core}] {pc:08x} W {a:08x} = {v:08x} @{:.4}", self.seconds));
        }
    }
}

const UNKNOWN_LIMIT: usize = 4096;
/// Numéro de handshake de l'émission I2S1 sur le DMA du cœur 0.
const I2S_TX_HANDSHAKE: u32 = 2;
const GRF_BASE: u32 = 0x5001_0000;
/// CRU clock gates, then soft resets: a set bit stops the clock or holds the block.
const CRU_GATES: u32 = CRU_BASE + 0x80;
const CRU_RESETS_END: u32 = CRU_BASE + 0xD0;

/// 64 KB blocks outside the RAM that the stock firmware reads or writes, so that exist on
/// the real player. Anything else reads 0 and drops writes, instead of keeping them as a
/// lenient register file would.
fn known_block(a: u32) -> bool {
    matches!(
        a >> 16,
        0x0000 // boot ROM, read by the stock firmware
            | 0x0106 | 0x0107 // core 1: LPC accelerator, its DMA
            | 0x4003 | 0x4004 | 0x4005 | 0x4009 | 0x400B | 0x400C | 0x400D | 0x400F
            | 0x4011 | 0x4012 | 0x4016 | 0x4017 | 0x4018
            | 0x5001 | 0x5002 | 0x5003
            | 0x6000 | 0x6001 | 0x6002 | 0x6003 | 0x6005 | 0x6007 | 0x6008
    )
}

/// The display and audio engines are far too busy to log.
const TRACE_BELOW: u32 = 0x6000_0000;
/// GRF status register, and its bit for 5 V on the USB connector.
const GRF_USB_STATUS: u32 = 0x5001_00E8;
const USB_VBUS: u32 = 1 << 1;
/// Backlight PWM control register, and its run bit.
const PWM_CONTROL: u32 = 0x400F_000C;
const PWM_ENABLE: u32 = 1;

impl Bus for Soc {
    #[inline(always)]
    fn read8(&mut self, core: u8, a: u32) -> u8 {
        if let Some(p) = self.ram_ref(a) {
            return *p;
        }
        if core == 1 && (a as usize) < RAM1_SIZE {
            return self.ram1[a as usize];
        }
        (self.mmio_read(core, a & !3) >> ((a & 3) * 8)) as u8
    }
    #[inline(always)]
    fn read16(&mut self, core: u8, a: u32) -> u16 {
        let o = a.wrapping_sub(RAM0_BASE) as usize;
        if o + 1 < RAM0_SIZE {
            return u16::from_le_bytes([self.ram0[o], self.ram0[o + 1]]);
        }
        let o = a.wrapping_sub(RAM1_BASE) as usize;
        if o + 1 < RAM1_SIZE {
            return u16::from_le_bytes([self.ram1[o], self.ram1[o + 1]]);
        }
        if core == 1 && (a as usize) + 1 < RAM1_SIZE {
            let o = a as usize;
            return u16::from_le_bytes([self.ram1[o], self.ram1[o + 1]]);
        }
        (self.mmio_read(core, a & !3) >> ((a & 2) * 8)) as u16
    }
    #[inline(always)]
    fn read32(&mut self, core: u8, a: u32) -> u32 {
        let o = a.wrapping_sub(RAM0_BASE) as usize;
        if o + 3 < RAM0_SIZE {
            return u32::from_le_bytes(self.ram0[o..o + 4].try_into().unwrap());
        }
        let o = a.wrapping_sub(RAM1_BASE) as usize;
        if o + 3 < RAM1_SIZE {
            return u32::from_le_bytes(self.ram1[o..o + 4].try_into().unwrap());
        }
        if core == 1 && (a as usize) + 3 < RAM1_SIZE {
            let o = a as usize;
            return u32::from_le_bytes(self.ram1[o..o + 4].try_into().unwrap());
        }
        self.mmio_read(core, a)
    }
    #[inline(always)]
    fn write8(&mut self, core: u8, a: u32, v: u8) {
        self.note_watch(core, a);
        if let Some(p) = self.ram_mut(a) {
            *p = v;
            return;
        }
        if core == 1 && (a as usize) < RAM1_SIZE {
            self.ram1[a as usize] = v;
            return;
        }
        let sh = (a & 3) * 8;
        let old = self.regs.get(&(a & !3)).copied().unwrap_or(0);
        self.mmio_write(core, a & !3, (old & !(0xFF << sh)) | ((v as u32) << sh));
    }
    #[inline(always)]
    fn write16(&mut self, core: u8, a: u32, v: u16) {
        self.note_watch(core, a);
        let o = a.wrapping_sub(RAM0_BASE) as usize;
        if o + 1 < RAM0_SIZE {
            self.ram0[o..o + 2].copy_from_slice(&v.to_le_bytes());
            return;
        }
        let o = a.wrapping_sub(RAM1_BASE) as usize;
        if o + 1 < RAM1_SIZE {
            self.ram1[o..o + 2].copy_from_slice(&v.to_le_bytes());
            return;
        }
        if core == 1 && (a as usize) + 1 < RAM1_SIZE {
            let o = a as usize;
            self.ram1[o..o + 2].copy_from_slice(&v.to_le_bytes());
            return;
        }
        let sh = (a & 2) * 8;
        let old = self.regs.get(&(a & !3)).copied().unwrap_or(0);
        self.mmio_write(core, a & !3, (old & !(0xFFFF << sh)) | ((v as u32) << sh));
    }
    #[inline(always)]
    fn write32(&mut self, core: u8, a: u32, v: u32) {
        self.note_watch(core, a);
        let o = a.wrapping_sub(RAM0_BASE) as usize;
        if o + 3 < RAM0_SIZE {
            self.ram0[o..o + 4].copy_from_slice(&v.to_le_bytes());
            return;
        }
        let o = a.wrapping_sub(RAM1_BASE) as usize;
        if o + 3 < RAM1_SIZE {
            self.ram1[o..o + 4].copy_from_slice(&v.to_le_bytes());
            return;
        }
        if core == 1 && (a as usize) + 3 < RAM1_SIZE {
            let o = a as usize;
            self.ram1[o..o + 4].copy_from_slice(&v.to_le_bytes());
            return;
        }
        self.mmio_write(core, a, v);
    }
}
