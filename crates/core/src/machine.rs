//! Ties the cores and the SoC together.
use crate::cpu::{Cpu, Halt};
use crate::image::Image;
use crate::monitor::Monitor;
use crate::soc::{Soc, Variant, KEY_NONE, RAM1_BASE};

/// GPIO2.5, active high.
pub const POWER_KEY: u32 = 1 << 5;
/// Instructions the power key stays down after reset: past the firmware's
/// hold check, short of its long-press shutdown.
const BOOT_HOLD: u64 = 150_000_000;
const SAVE_LBA: u32 = 0x42000;
const SAVE_SECTORS: u32 = 16;
const SAVE_SEED_LIMIT: u64 = 100_000_000;
const BATCH: u64 = 32;
/// Longest the power key stays held at start-up, however little the firmware executes. The
/// stock firmware is past its check by about 1.3 s; a firmware that sleeps would otherwise
/// see the key held, and the other keys masked, for longer than a person holds it.
const BOOT_HOLD_SECONDS: f64 = 1.5;
/// Above this, SysTick is a free-running counter rather than a 10 ms tick.
const MAX_TICK_RELOAD: u32 = 0x40_0000;
const IRQ_EMMC: u32 = 3;
const IRQ_SD: u32 = 4;
const IRQ_DMAC: u32 = 6;
const IRQ_ADC: u32 = 20;
const IRQ_UART1: u32 = 25;
const IRQ_I2C0: u32 = 31;
const IRQ_I2C1: u32 = 30;
const IRQ_HIGH_DMAC: u32 = 40;
const IRQ_IMDCT: u32 = 7;
const IRQ_SYNTH: u32 = 1;
const IRQ_MAILBOX: u32 = 9;
const IRQ_USB: u32 = 5;

/// Where the time went since power on, for comparing firmwares: exact, unlike the
/// sampled `Monitor`. Times in emulated seconds.
#[derive(Default, Clone, Copy)]
pub struct Usage {
    pub seconds: f64,
    /// Time each core spent executing, busy-waiting included, rather than asleep (WFI).
    pub busy0: f64,
    pub busy1: f64,
    /// Time core 1 was out of reset.
    pub core1_on: f64,
    /// Integral of the core clock, in MHz × s: divided by `seconds`, the mean frequency.
    pub mhz_seconds: f64,
    /// Busy cycles of both cores, in millions: the work done, whatever the clock.
    pub busy_mcycles: f64,
    pub backlight: f64,
}

pub struct Machine {
    pub usage: Usage,
    pub cpu0: Cpu,
    pub cpu1: Cpu,
    pub soc: Soc,
    pub img: Image,
    pub variant: Variant,
    pub core1_starts: u32,
    pub monitor: Monitor,
    /// Debug: record core 1's taken branches as (from, to, r0).
    pub trace_core1: bool,
    /// Emulated cycles charged per instruction. Above 1 keeps emulated time
    /// level with real time on a host too slow to reach the core clock.
    pub cycles_per_instruction: u64,
    pub flow1: Vec<(u32, u32, u32)>,
    auto_power: bool,
}

/// Front-panel controls.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Key {
    Power,
    VolDown,
    VolUp,
    Play,
    Menu,
    Back,
}

impl Key {
    pub fn from_index(i: u32) -> Option<Key> {
        Some(match i {
            0 => Key::Power,
            1 => Key::VolDown,
            2 => Key::VolUp,
            3 => Key::Play,
            4 => Key::Menu,
            5 => Key::Back,
            _ => return None,
        })
    }

    /// Mid-band reading on the resistor ladder (ADC channel 1).
    fn ladder(self) -> u32 {
        match self {
            Key::VolDown => 125,
            Key::VolUp => 35,
            Key::Play => 260,
            Key::Menu => 365,
            Key::Back => 500,
            Key::Power => KEY_NONE,
        }
    }
}

impl Machine {
    /// The firmware formats the user volume whenever the SAVE block is missing,
    /// which would hide a mounted folder. Let a throwaway machine write its
    /// default SAVE block, then keep that copy.
    pub fn seed_save_block(&mut self) {
        let Ok(mut scratch) = Machine::new(self.img.bytes.clone(), self.variant) else { return };
        let last = SAVE_LBA + SAVE_SECTORS - 1;
        let mut ran = 0;
        while scratch.soc.emmc.disk.peek(last).is_none() && ran < SAVE_SEED_LIMIT {
            ran += scratch.run(100_000);
        }
        for lba in SAVE_LBA..=last {
            if let Some(s) = scratch.soc.emmc.disk.peek(lba) {
                let copy = *s;
                self.soc.emmc.disk.write(lba, &copy);
            }
        }
    }

    /// Core 1's reset line and the mailbox interrupts of both cores.
    #[inline(always)]
    fn service_core1(&mut self) {
        match self.soc.core1_reset_event.take() {
            Some(true) => {
                self.cpu1 = Cpu::new(1);
                let sp = self.soc.peek32(RAM1_BASE);
                let pc = self.soc.peek32(RAM1_BASE + 4);
                self.cpu1.start(sp, pc);
                self.core1_starts += 1;
            }
            Some(false) => self.cpu1.halt = Halt::Stopped,
            None => {}
        }
        let (a, b) = (self.soc.mailbox.irq_core0(), self.soc.mailbox.irq_core1());
        for n in 0..4 {
            self.cpu0.irq_line(IRQ_MAILBOX + n, a >> n & 1 != 0);
            self.cpu1.irq_line(IRQ_MAILBOX + n, b >> n & 1 != 0);
        }
    }

    /// Resource usage since the last call, as JSON.
    pub fn monitor_report(&mut self) -> String {
        self.monitor.report(&self.cpu0, &self.cpu1, &self.soc, &self.img)
    }

    /// Set the interface language in the SAVE block.
    pub fn set_language(&mut self, language: u8) {
        if let Some(s) = self.soc.emmc.disk.peek(SAVE_LBA) {
            let mut sector = *s;
            sector[0x10] = language;
            self.soc.emmc.disk.write(SAVE_LBA, &sector);
        }
    }

    /// Empty the media library, keeping the other settings. The SAVE block
    /// holds its track counts and resume position next to them. The byte after
    /// those belongs to the firmware: changing it can make it format the volume.
    pub fn clear_library(&mut self) {
        // L'index de l'origine seulement : nos propres données suivent les réglages.
        self.soc.emmc.disk.forget(SAVE_LBA + SAVE_SECTORS, crate::soc::PRIVATE_LBA);
        if let Some(s) = self.soc.emmc.disk.peek(SAVE_LBA) {
            let mut sector = *s;
            sector[0x2E..0x40].fill(0);
            sector[0x40..0x42].fill(0xFF);
            self.soc.emmc.disk.write(SAVE_LBA, &sector);
        }
    }

    pub fn set_key(&mut self, key: Key, down: bool) {
        if key == Key::Power {
            self.auto_power = false;
            if down {
                self.soc.gpio[2].input |= POWER_KEY;
            } else {
                self.soc.gpio[2].input &= !POWER_KEY;
            }
        } else {
            self.soc.adc_key = if down { key.ladder() } else { KEY_NONE };
        }
    }

    pub fn new(bytes: Vec<u8>, variant: Variant) -> Result<Machine, String> {
        let img = Image::parse(bytes)?;
        let mut soc = Soc::new(&img, variant);
        let (sp, pc) = soc.boot_load(&img);
        let mut cpu0 = Cpu::new(0);
        cpu0.vtor = img.modules[0].data_exec;
        cpu0.start(sp, pc);
        // The player only stays on if the power key is held through the
        // firmware's start-up check.
        soc.gpio[2].input |= POWER_KEY;
        Ok(Machine { usage: Usage::default(), cpu0, cpu1: Cpu::new(1), soc, img, variant, core1_starts: 0, monitor: Monitor::new(), trace_core1: false, cycles_per_instruction: 1, flow1: Vec::new(), auto_power: true })
    }

    /// Run up to `n` instructions on core 0; stops early on a crash.
    pub fn run(&mut self, n: u64) -> u64 {
        let mut done = 0;
        while done < n {
            self.run_core0();
            if self.cpu1.halt != Halt::Stopped {
                self.run_core1();
            }
            done += BATCH;
            let ticks = BATCH * self.cycles_per_instruction;
            self.soc.cycles += ticks;
            let dt = ticks as f64 / self.soc.cpu_hz as f64;
            self.soc.seconds += dt;
            self.account(dt);
            self.cpu0.tick_systick(ticks);
            self.cpu1.tick_systick(ticks);
            // SysTick is programmed for a 10 ms tick at the current clock.
            if self.cpu0.syst_load != 0 && self.cpu0.syst_load < MAX_TICK_RELOAD {
                self.soc.cpu_hz = (self.cpu0.syst_load as u64 + 1) * 100;
            }
            self.service_core1();
            self.monitor.tick(&self.cpu0, &self.cpu1);
            // A firmware that sleeps while it waits executes few instructions: time counts too.
            if (self.cpu0.instret > BOOT_HOLD || self.soc.seconds > BOOT_HOLD_SECONDS) && self.auto_power {
                self.auto_power = false;
                self.soc.gpio[2].input &= !POWER_KEY;
            }
            self.soc.dma_tick();
            self.cpu0.irq_line(IRQ_EMMC, self.soc.emmc.irq_active());
            self.cpu0.irq_line(IRQ_SD, self.soc.sd.irq_active());
            self.cpu0.irq_line(IRQ_ADC, self.soc.adc_irq_active());
            self.cpu0.irq_line(IRQ_DMAC, self.soc.dmacs[0].irq_active());
            let now = self.soc.cycles;
            self.soc.bluetooth.tick(now);
            self.cpu0.irq_line(IRQ_UART1, self.soc.bluetooth.irq_active());
            self.cpu0.irq_line(IRQ_I2C0, self.soc.i2c0.irq_active());
            self.cpu0.irq_line(IRQ_I2C1, self.soc.i2c1.irq_active());
            let (seconds, cable) = (self.soc.seconds, self.soc.usb_cable);
            self.soc.otg.tick(seconds, cable);
            self.cpu0.irq_line(IRQ_USB, self.soc.otg.irq_active());
            self.cpu1.irq_line(IRQ_HIGH_DMAC, self.soc.dmacs[1].irq_active());
            self.soc.imdct.tick();
            self.soc.synth.tick();
            self.cpu1.irq_line(IRQ_IMDCT, self.soc.imdct.done);
            self.cpu1.irq_line(IRQ_SYNTH, self.soc.synth.done);
            if self.cpu0.halt == Halt::Crashed {
                break;
            }
        }
        done
    }

    #[inline(always)]
    fn account(&mut self, dt: f64) {
        let u = &mut self.usage;
        let mhz = self.soc.cpu_hz as f64 / 1e6;
        u.seconds += dt;
        u.mhz_seconds += dt * mhz;
        if self.cpu0.halt == Halt::Running {
            u.busy0 += dt;
            u.busy_mcycles += dt * mhz;
        }
        if self.cpu1.halt == Halt::Running {
            u.busy1 += dt;
            u.busy_mcycles += dt * mhz;
        }
        if self.cpu1.halt != Halt::Stopped {
            u.core1_on += dt;
        }
        if self.soc.panel.backlight {
            u.backlight += dt;
        }
    }

    #[inline(always)]
    fn run_core0(&mut self) {
        // A sleeping core only needs its wake-up check.
        if self.cpu0.halt != Halt::Running {
            self.cpu0.step(&mut self.soc);
            return;
        }
        for _ in 0..BATCH {
            self.soc.pc = self.cpu0.r[15];
            self.cpu0.step(&mut self.soc);
        }
    }

    #[inline(always)]
    fn run_core1(&mut self) {
        if self.cpu1.halt != Halt::Running {
            self.cpu1.step(&mut self.soc);
            return;
        }
        for _ in 0..BATCH {
            let before = self.cpu1.r[15];
            self.soc.pc = before;
            self.cpu1.step(&mut self.soc);
            if self.trace_core1 {
                let after = self.cpu1.r[15];
                if after.wrapping_sub(before) > 4 {
                    self.flow1.push((before, after, self.cpu1.r[0]));
                }
            }
        }
        if self.cpu1.halt == Halt::Crashed {
            self.cpu1.halt = Halt::Stopped;
        }
    }
}
