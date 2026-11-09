//! Audio accelerators next to core 1.

use crate::mpeg_window::SYNTH_WINDOW;
use std::collections::VecDeque;

const STATUS_DONE: u32 = 0x8000;
const JOB_START: u32 = 3;
const JOB_LENGTH_SHIFT: u32 = 15;

/// FLAC linear-prediction restorer at 0x01060000. Samples stream in through
/// one DMA channel and restored samples stream out through another.
#[derive(Default)]
pub struct LpcAccel {
    regs: [u32; 32],
    coefficients: [u32; 32],
    input: Vec<i32>,
    output: VecDeque<u32>,
    length: u32,
    done: bool,
    pub jobs: u64,
}

impl LpcAccel {
    pub fn output_ready(&self) -> bool {
        !self.output.is_empty()
    }

    pub fn read(&mut self, off: u32) -> u32 {
        match off {
            0x08 => self.regs[2] | if self.done { STATUS_DONE } else { 0 },
            0xA0 => self.output.pop_front().unwrap_or(0),
            0xB000..=0xB07F => self.coefficients[((off - 0xB000) / 4) as usize],
            o if o < 0x80 => self.regs[(o / 4) as usize],
            _ => 0,
        }
    }

    pub fn write(&mut self, off: u32, v: u32) {
        match off {
            0x0C => {
                self.regs[3] = v;
                if v & 3 == JOB_START {
                    self.length = (v & 0x0FFF_FFFF) >> JOB_LENGTH_SHIFT;
                    self.input.clear();
                    self.output.clear();
                    self.done = false;
                }
            }
            0x40 => {
                self.input.push(v as i32);
                if self.input.len() as u32 >= self.length {
                    self.run();
                }
            }
            0xB000..=0xB07F => self.coefficients[((off - 0xB000) / 4) as usize] = v,
            o if o < 0x80 => self.regs[(o / 4) as usize] = v,
            _ => {}
        }
    }

    fn run(&mut self) {
        let lpc = self.regs[0x2C / 4];
        let order = (lpc >> 16 & 0xFF) as usize;
        let shift = lpc >> 8 & 0x3F;
        let mut s = core::mem::take(&mut self.input);
        for i in order..s.len() {
            let mut sum = 0i64;
            // The coefficient table is stored oldest tap first.
            for t in 0..order {
                sum += self.coefficients[order - 1 - t] as i32 as i64 * s[i - 1 - t] as i64;
            }
            s[i] = s[i].wrapping_add((sum >> shift) as i32);
        }
        self.output.extend(s.iter().map(|v| *v as u32));
        self.done = true;
        self.jobs += 1;
    }
}

const IMDCT_OUTPUT_SCALE: f64 = 4096.0;
/// Scheduler slices before a job reports completion. The drivers update their
/// bookkeeping right after starting a job, so the interrupt must come later.
const IMDCT_LATENCY: u32 = 4;
const SYNTH_LATENCY: u32 = 8;

/// MP3 long-block IMDCT at 0x60010000: 18 coefficients in, 36 samples out at
/// +0x48. Writing the last input word starts it, and IRQ 7 reports the result.
pub struct Imdct {
    input: [i32; 18],
    output: [i32; 36],
    table: Vec<f64>,
    busy: u32,
    pub done: bool,
    pub jobs: u64,
}

impl Imdct {
    pub fn new() -> Imdct {
        let mut table = Vec::with_capacity(36 * 18);
        for i in 0..36 {
            for k in 0..18 {
                let a = core::f64::consts::PI / 72.0 * (2 * i + 1 + 18) as f64 * (2 * k + 1) as f64;
                table.push(a.cos());
            }
        }
        Imdct { input: [0; 18], output: [0; 36], table, busy: 0, done: false, jobs: 0 }
    }

    pub fn read(&self, off: u32) -> u32 {
        if (0x48..0x48 + 36 * 4).contains(&off) {
            return self.output[((off - 0x48) / 4) as usize] as u32;
        }
        0
    }

    pub fn write(&mut self, off: u32, v: u32) {
        if off < 0x48 {
            self.input[(off / 4) as usize] = v as i32;
            if off == 0x44 {
                self.run();
            }
        } else if off == 0x80C {
            self.done = false;
        }
    }

    fn run(&mut self) {
        for i in 0..36 {
            let row = &self.table[i * 18..i * 18 + 18];
            let sum: f64 = row.iter().zip(self.input.iter()).map(|(c, x)| c * *x as f64).sum();
            // The window stage that follows multiplies by Q12 factors.
            self.output[i] = (sum / IMDCT_OUTPUT_SCALE) as i32;
        }
        self.busy = IMDCT_LATENCY;
        self.jobs += 1;
    }

    /// Advance one scheduler slice.
    #[inline(always)]
    pub fn tick(&mut self) {
        if self.busy != 0 {
            self.busy -= 1;
            self.done = self.busy == 0;
        }
    }
}

/// MPEG polyphase synthesis at 0x60050000: 32 subband samples in, 32 PCM
/// samples out in the same window, with the V history kept per channel.
pub struct Synth {
    input: [i32; 32],
    output: [i32; 32],
    v: [Vec<f64>; 2],
    matrix: Vec<f64>,
    channel: usize,
    busy: u32,
    pub done: bool,
    pub jobs: u64,
    pub peak_input: i32,
}

/// Subband samples are fixed point with 28 fractional bits.
const SUBBAND_ONE: f64 = (1u32 << 28) as f64;

impl Synth {
    pub fn new() -> Synth {
        let mut matrix = Vec::with_capacity(64 * 32);
        for i in 0..64 {
            for k in 0..32 {
                let a = core::f64::consts::PI / 64.0 * (16 + i) as f64 * (2 * k + 1) as f64;
                matrix.push(a.cos());
            }
        }
        Synth {
            input: [0; 32],
            output: [0; 32],
            v: [vec![0.0; 1024], vec![0.0; 1024]],
            matrix,
            channel: 0,
            busy: 0,
            done: false,
            jobs: 0,
            peak_input: 0,
        }
    }

    pub fn read(&self, off: u32) -> u32 {
        if off < 0x80 {
            return self.output[(off / 4) as usize] as u32;
        }
        0
    }

    pub fn write(&mut self, off: u32, v: u32) {
        if off < 0x80 {
            self.input[(off / 4) as usize] = v as i32;
            if off == 0x7C {
                self.run();
            }
        } else if off == 0x804 {
            self.channel = (v & 1) as usize;
        } else if off == 0x810 {
            self.done = false;
        }
    }

    fn run(&mut self) {
        for s in self.input {
            self.peak_input = self.peak_input.max(s.saturating_abs());
        }
        let v = &mut self.v[self.channel];
        v.copy_within(0..960, 64);
        for i in 0..64 {
            let row = &self.matrix[i * 32..i * 32 + 32];
            v[i] = row.iter().zip(self.input.iter()).map(|(c, s)| c * *s as f64).sum::<f64>() / SUBBAND_ONE;
        }
        for j in 0..32 {
            let mut sum = 0.0;
            for i in 0..8 {
                sum += v[i * 128 + j] * SYNTH_WINDOW[i * 64 + j] as f64;
                sum += v[i * 128 + 96 + j] * SYNTH_WINDOW[i * 64 + 32 + j] as f64;
            }
            self.output[j] = (sum * 32768.0).clamp(-32768.0, 32767.0) as i32;
        }
        self.busy = SYNTH_LATENCY;
        self.jobs += 1;
    }

    /// Advance one scheduler slice.
    #[inline(always)]
    pub fn tick(&mut self) {
        if self.busy != 0 {
            self.busy -= 1;
            self.done = self.busy == 0;
        }
    }
}
