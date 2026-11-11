//! Rockchip I2C master. I2C0 carries the two CS43131 DACs, each driving one audio channel:
//! a write is [address][MAP 23:16][15:8][7:0][control][data...]. I2C1 carries the real-time
//! clock (see `rtc`).

use crate::rtc::{self, Rtc};
use std::collections::BTreeMap;

const IPD_TX_DONE: u32 = 0x04;
const IPD_RX_DONE: u32 = 0x08;
const IPD_START: u32 = 0x10;
const IPD_STOP: u32 = 0x20;
const IPD_NAK: u32 = 0x40;
const CON_START: u32 = 0x08;
const CON_STOP: u32 = 0x10;
const MAP_HEADER: usize = 4;
/// MRXRADDR: register sent before a read, when its bit 24 is set.
const MRXRADDR: usize = 0x0C / 4;
const ADDRESS_VALID: u32 = 1 << 24;

/// Bus addresses of the left and right DAC, with the R/W bit clear.
pub const DAC_ADDRESSES: [u8; 2] = [0x60, 0x66];

#[derive(Default)]
pub struct Dac {
    pub regs: BTreeMap<u32, u8>,
    pointer: u32,
}

/// PCM volume register of a chip running one channel.
const PCM_VOLUME: u32 = 0x090002;
const VOLUME_MUTED: u8 = 0xFF;
/// Headphone gain register, and its value on the high setting.
const HP_GAIN: u32 = 0x080000;
const HP_GAIN_HIGH: u8 = 0x31;
/// Assumed step between the two settings, about 6 dB: not measured on a real player.
const HIGH_GAIN_FACTOR: f32 = 2.0;

impl Dac {
    /// Linear gain of the chip: 0.5 dB of attenuation per step of its digital volume, and
    /// the headphone amplifier's gain setting.
    pub fn gain(&self) -> f32 {
        let amplifier = if self.reg(HP_GAIN) == HP_GAIN_HIGH { HIGH_GAIN_FACTOR } else { 1.0 };
        match self.reg(PCM_VOLUME) {
            VOLUME_MUTED => 0.0,
            v => amplifier * 10f32.powf(-(v as f32) * 0.5 / 20.0),
        }
    }

    fn new() -> Dac {
        let mut d = Dac::default();
        // Device identification reads as CS43131.
        d.regs.insert(0x010000, 0x43);
        d.regs.insert(0x010001, 0x13);
        d.regs.insert(0x010002, 0x10);
        d
    }

    pub fn reg(&self, map: u32) -> u8 {
        self.regs.get(&map).copied().unwrap_or(0)
    }

    fn receive(&mut self, bytes: &[u8], log: &mut Vec<(u8, u32, u8)>, address: u8) {
        if bytes.len() < MAP_HEADER {
            return;
        }
        let map = (bytes[0] as u32) << 16 | (bytes[1] as u32) << 8 | bytes[2] as u32;
        self.pointer = map;
        for (i, b) in bytes[MAP_HEADER..].iter().enumerate() {
            self.regs.insert(map + i as u32, *b);
            if log.len() < 20_000 {
                log.push((address, map + i as u32, *b));
            }
        }
    }

    fn send(&mut self) -> u8 {
        let v = self.reg(self.pointer);
        self.pointer += 1;
        v
    }
}

pub struct I2c {
    regs: [u32; 8],
    tx: [u32; 8],
    rx: [u32; 8],
    pub ipd: u32,
    pub dacs: [Dac; 2],
    has_dacs: bool,
    pub log: Vec<(u8, u32, u8)>,
    pub transfers: u64,
    /// Raised after any DAC register write, so gains can be refreshed.
    pub dirty: bool,
    pub rtc: Option<Rtc>,
    /// Emulated seconds, kept up to date by the SoC for the clock.
    pub now: f64,
}

impl I2c {
    /// I2C0 has the DACs, I2C1 the clock.
    pub fn new(has_dacs: bool) -> I2c {
        I2c {
            regs: [0; 8],
            tx: [0; 8],
            rx: [0; 8],
            ipd: 0,
            dacs: [Dac::new(), Dac::new()],
            has_dacs,
            log: Vec::new(),
            transfers: 0,
            dirty: false,
            rtc: (!has_dacs).then(Rtc::new),
            now: 0.0,
        }
    }

    pub fn irq_active(&self) -> bool {
        self.ipd & self.regs[0x18 / 4] != 0
    }

    pub fn read(&self, off: u32) -> u32 {
        match off {
            0x1C => self.ipd,
            0x100..=0x11F => self.tx[((off - 0x100) / 4) as usize],
            0x200..=0x21F => self.rx[((off - 0x200) / 4) as usize],
            o if o < 0x20 => self.regs[(o / 4) as usize],
            _ => 0,
        }
    }

    pub fn write(&mut self, off: u32, v: u32) {
        match off {
            0x00 => {
                self.regs[0] = v & !(CON_START | CON_STOP);
                if v & CON_START != 0 {
                    self.ipd |= IPD_START;
                }
                if v & CON_STOP != 0 {
                    self.ipd |= IPD_STOP;
                }
            }
            0x10 => {
                self.regs[4] = v;
                self.transmit(v as usize);
            }
            0x14 => {
                self.regs[5] = v;
                self.receive(v as usize);
            }
            0x1C => self.ipd &= !v,
            0x100..=0x11F => self.tx[((off - 0x100) / 4) as usize] = v,
            o if o < 0x20 => self.regs[(o / 4) as usize] = v,
            _ => {}
        }
    }

    fn dac_index(&self, address: u8) -> Option<usize> {
        if !self.has_dacs {
            return None;
        }
        DAC_ADDRESSES.iter().position(|a| *a == address & 0xFE)
    }

    fn transmit(&mut self, count: usize) {
        self.transfers += 1;
        let bytes: Vec<u8> = (0..count.min(32)).map(|i| (self.tx[i / 4] >> ((i % 4) * 8)) as u8).collect();
        let Some(address) = bytes.first().copied() else { return };
        if address == rtc::ADDRESS {
            if let Some(clock) = self.rtc.as_mut() {
                clock.receive(&bytes[1..], self.now);
                self.ipd |= IPD_TX_DONE;
                return;
            }
        }
        match self.dac_index(address) {
            Some(i) => {
                let mut log = core::mem::take(&mut self.log);
                self.dacs[i].receive(&bytes[1..], &mut log, address);
                self.log = log;
                self.dirty = true;
                self.ipd |= IPD_TX_DONE;
            }
            None => self.ipd |= IPD_NAK,
        }
    }

    fn receive(&mut self, count: usize) {
        self.transfers += 1;
        let address = self.regs[0x08 / 4] as u8;
        let register = self.regs[MRXRADDR];
        if address & 0xFE == rtc::ADDRESS {
            if let Some(clock) = self.rtc.as_mut() {
                if register & ADDRESS_VALID != 0 {
                    clock.point(register as u8);
                }
                self.rx = [0; 8];
                for n in 0..count.min(32) {
                    self.rx[n / 4] |= (clock.send(self.now) as u32) << ((n % 4) * 8);
                }
                self.ipd |= IPD_RX_DONE;
                return;
            }
        }
        match self.dac_index(address) {
            Some(i) => {
                self.rx = [0; 8];
                for n in 0..count.min(32) {
                    let b = self.dacs[i].send() as u32;
                    self.rx[n / 4] |= b << ((n % 4) * 8);
                }
                self.ipd |= IPD_RX_DONE;
            }
            None => self.ipd |= IPD_NAK,
        }
    }
}
