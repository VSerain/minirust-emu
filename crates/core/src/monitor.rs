//! Resource usage sampling for the task manager view.
use crate::cpu::{Cpu, Halt};
use crate::image::Image;
use crate::soc::{Soc, RAM1_SIZE};

/// Slices between two samples of where the cores are running.
const SAMPLE_EVERY: u32 = 16;
const BIN_SHIFT: u32 = 8;
const CODE_BASE: u32 = 0x0305_0000;
const CODE_BINS: usize = 0xC00;
/// A core whose PC moved less than this between samples is spinning.
const SPIN_RANGE: u32 = 24;
/// RAM sizes reported for the SoC.
const SYSTEM_RAM_KB: u32 = 640;
const CORE1_RAM_KB: u32 = 384;
const BT_FRAMES_SHOWN: usize = 8;

const NAMES: [(usize, &str); 12] = [
    (0, "Noyau"),
    (1, "Init"),
    (73, "Décodeur MP3"),
    (74, "Décodeur WMA"),
    (75, "Décodeur AAC"),
    (76, "Décodeur WAV"),
    (77, "Décodeur OGG"),
    (78, "Décodeur FLAC"),
    (79, "Décodeur ALAC"),
    (80, "Décodeur APE"),
    (81, "Décodeur DFF"),
    (82, "Décodeur DSF"),
];

#[derive(Default, Clone, Copy)]
struct CoreLoad {
    active: u32,
    spinning: u32,
    idle: u32,
    last_pc: u32,
}

impl CoreLoad {
    #[inline(always)]
    fn sample(&mut self, cpu: &Cpu) {
        let pc = cpu.r[15];
        if cpu.halt != Halt::Running {
            self.idle += 1;
        } else if pc.abs_diff(self.last_pc) < SPIN_RANGE {
            self.spinning += 1;
        } else {
            self.active += 1;
        }
        self.last_pc = pc;
    }

    /// Percent active and percent spinning since the last report.
    fn take(&mut self) -> (f64, f64) {
        let total = (self.active + self.spinning + self.idle).max(1) as f64;
        let r = (self.active as f64 * 100.0 / total, self.spinning as f64 * 100.0 / total);
        self.active = 0;
        self.spinning = 0;
        self.idle = 0;
        r
    }
}

pub struct Monitor {
    countdown: u32,
    core0: CoreLoad,
    core1: CoreLoad,
    bins: Vec<u32>,
    last: [u64; 9],
    last_seconds: f64,
}

fn escape(name: &str) -> String {
    name.replace('"', "'")
}

fn module_name(index: usize) -> String {
    NAMES.iter().find(|n| n.0 == index).map_or(format!("Module {index}"), |n| n.1.to_string())
}

impl Monitor {
    pub fn new() -> Monitor {
        Monitor {
            countdown: SAMPLE_EVERY,
            core0: CoreLoad::default(),
            core1: CoreLoad::default(),
            bins: vec![0; CODE_BINS],
            last: [0; 9],
            last_seconds: 0.0,
        }
    }

    #[inline(always)]
    pub fn tick(&mut self, cpu0: &Cpu, cpu1: &Cpu) {
        self.countdown -= 1;
        if self.countdown != 0 {
            return;
        }
        self.countdown = SAMPLE_EVERY;
        self.core0.sample(cpu0);
        self.core1.sample(cpu1);
        let bin = (cpu0.r[15].wrapping_sub(CODE_BASE) >> BIN_SHIFT) as usize;
        if bin < CODE_BINS {
            self.bins[bin] += 1;
        }
    }

    /// Which loaded module holds `addr`: several overlays share each window,
    /// so the bytes in RAM decide.
    fn resident_module(img: &Image, soc: &Soc, addr: u32) -> Option<usize> {
        for (i, m) in img.modules.iter().enumerate() {
            if m.code_len == 0 || addr < m.code_exec || addr >= m.code_exec + m.code_len {
                continue;
            }
            let probe = (addr - m.code_exec) & !3;
            let image = img.slice(m.code_load + probe, 4);
            let word = u32::from_le_bytes([image[0], image[1], image[2], image[3]]);
            if word == soc.peek32(m.code_exec + probe) {
                return Some(i);
            }
        }
        None
    }

    /// The codec image core 1 is running, recognised by its reset vector.
    fn core1_module(img: &Image, soc: &Soc) -> Option<usize> {
        let pc = soc.peek32(0x0100_0004);
        img.modules.iter().enumerate().skip(73).take(10).find_map(|(i, m)| {
            let v = img.slice(m.code_load + 4, 4);
            (u32::from_le_bytes([v[0], v[1], v[2], v[3]]) == pc).then_some(i)
        })
    }

    fn resident_kb(ram: &[u8]) -> u32 {
        ram.chunks(1024).filter(|c| c.iter().any(|b| *b != 0)).count() as u32
    }

    /// A JSON report of everything since the previous call.
    pub fn report(&mut self, cpu0: &Cpu, cpu1: &Cpu, soc: &Soc, img: &Image) -> String {
        let (c0, s0) = self.core0.take();
        let (c1, s1) = self.core1.take();
        let dt = (soc.seconds - self.last_seconds).max(1e-3);
        self.last_seconds = soc.seconds;
        let now = [
            soc.emmc.disk.reads + soc.sd.disk.reads,
            soc.emmc.disk.writes + soc.sd.disk.writes,
            soc.panel.frames,
            soc.dmacs[0].transfers + soc.dmacs[1].transfers,
            soc.mailbox.messages,
            cpu0.interrupts + cpu1.interrupts,
            soc.imdct.jobs + soc.synth.jobs,
            soc.lpc_jobs(),
            soc.audio_samples,
        ];
        let mut rate = [0.0; 9];
        for i in 0..9 {
            rate[i] = now[i].saturating_sub(self.last[i]) as f64 / dt;
            self.last[i] = now[i];
        }

        let mut shares: Vec<(usize, u32)> = Vec::new();
        let mut total = 0;
        for (bin, count) in self.bins.iter_mut().enumerate() {
            if *count == 0 {
                continue;
            }
            total += *count;
            let addr = CODE_BASE + ((bin as u32) << BIN_SHIFT) + 0x80;
            let module = Self::resident_module(img, soc, addr).unwrap_or(usize::MAX);
            match shares.iter_mut().find(|s| s.0 == module) {
                Some(s) => s.1 += *count,
                None => shares.push((module, *count)),
            }
            *count = 0;
        }
        shares.sort_by_key(|s| std::cmp::Reverse(s.1));
        let mut tasks = String::new();
        for (module, count) in shares.iter().take(6) {
            let name = if *module == usize::MAX { "Code inconnu".to_string() } else { module_name(*module) };
            let pct = *count as f64 * (c0 + s0) / total.max(1) as f64;
            tasks += &format!("{{\"name\":\"{}\",\"core\":0,\"cpu\":{:.1}}},", escape(&name), pct.min(100.0));
        }
        let codec = Self::core1_module(img, soc);
        if cpu1.halt != Halt::Stopped {
            let name = codec.map_or("Cœur 1".to_string(), module_name);
            tasks += &format!("{{\"name\":\"{}\",\"core\":1,\"cpu\":{:.1}}},", escape(&name), c1 + s1);
        }
        tasks.pop();
        let mut frames = String::new();
        for f in soc.bluetooth.log.iter().rev().take(BT_FRAMES_SHOWN) {
            frames += &format!("{{\"out\":{},\"text\":\"{}\"}},", f.to_module, f.text());
        }
        frames.pop();

        format!(
            "{{\"mhz\":{:.0},\"core0\":{c0:.1},\"spin0\":{s0:.1},\"core1\":{c1:.1},\"spin1\":{s1:.1},\"core1On\":{},\
\"ram0\":{},\"ram0Total\":{SYSTEM_RAM_KB},\"ram1\":{},\"ram1Total\":{CORE1_RAM_KB},\
\"reads\":{:.0},\"writes\":{:.0},\"frames\":{:.0},\"dma\":{:.0},\"mail\":{:.0},\"irq\":{:.0},\"mp3\":{:.0},\"lpc\":{:.0},\"audio\":{:.0},\"tasks\":[{tasks}],\"bt\":[{frames}]}}",
            soc.cpu_hz / 1_000_000,
            cpu1.halt != Halt::Stopped,
            Self::resident_kb(&soc.ram0[..(SYSTEM_RAM_KB as usize) * 1024]),
            Self::resident_kb(&soc.ram1[..RAM1_SIZE]),
            rate[0], rate[1], rate[2], rate[3], rate[4], rate[5], rate[6], rate[7], rate[8],
        )
    }
}

