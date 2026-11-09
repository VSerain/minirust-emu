//! Simulated Bluetooth module on UART1. It has its own stack on the real player;
//! the SoC only exchanges short ASCII frames with it, which are logged here.
use std::collections::VecDeque;

const IER_RX: u32 = 1;
const LSR_DATA_READY: u32 = 1;
const LSR_TX_EMPTY: u32 = 0x60;
const USR_TX_READY: u32 = 0x06;
const USR_RX_READY: u32 = 0x08;
const IIR_NONE: u32 = 1;
const IIR_RX: u32 = 4;
/// Emulated cycles between a command and its answer.
const REPLY_DELAY: u64 = 500_000;
const SCAN_DELAY: u64 = 40_000_000;
const COMMAND_BYTES: usize = 5;
const ADDRESS_COMMAND_BYTES: usize = 10;
const MAX_LOG: usize = 64;
/// Headset volume until the player sends one, and the level where a step is 0.5 dB from 0.
const DEFAULT_VOLUME: u8 = 100;
const FULL_SCALE_LEVEL: f32 = 125.0;

/// Devices the simulated scan finds.
const DEVICES: [(&[u8; 6], &str); 2] =
    [(b"\x11\x22\x33\x44\x55\x66", "Casque Emulateur"), (b"\xAA\xBB\xCC\xDD\xEE\x01", "Enceinte Emulateur")];

#[derive(Clone)]
pub struct Frame {
    /// True when sent by the SoC to the module.
    pub to_module: bool,
    pub bytes: Vec<u8>,
}

impl Frame {
    /// Printable form: ASCII kept, other bytes in hexadecimal.
    pub fn text(&self) -> String {
        let mut s = String::new();
        for b in &self.bytes {
            match *b {
                0x20..=0x7E if *b != b'"' && *b != b'\\' => s.push(*b as char),
                _ => s += &format!("<{b:02X}>"),
            }
        }
        s
    }
}

#[derive(Default)]
pub struct Bluetooth {
    volume: u8,
    regs: [u32; 8],
    powered: bool,
    command: Vec<u8>,
    rx: VecDeque<u8>,
    queue: VecDeque<(u64, Vec<u8>)>,
    connected: Option<usize>,
    pub log: VecDeque<Frame>,
    pub frames: u64,
}

impl Bluetooth {
    fn record(&mut self, to_module: bool, bytes: Vec<u8>) {
        self.frames += 1;
        if self.log.len() == MAX_LOG {
            self.log.pop_front();
        }
        self.log.push_back(Frame { to_module, bytes });
    }

    pub fn irq_active(&self) -> bool {
        !self.rx.is_empty() && self.regs[1] & IER_RX != 0
    }

    /// The module's power switch, GPIO2.7.
    pub fn set_power(&mut self, on: bool, now: u64) {
        if on && !self.powered {
            self.queue.push_back((now + REPLY_DELAY, b"CV1".to_vec()));
        }
        if !on {
            self.queue.clear();
            self.rx.clear();
            self.connected = None;
        }
        self.powered = on;
    }

    /// Release answers that are due.
    pub fn tick(&mut self, now: u64) {
        while self.queue.front().is_some_and(|f| f.0 <= now) {
            let (_, bytes) = self.queue.pop_front().unwrap();
            self.rx.extend(&bytes);
            self.record(false, bytes);
        }
    }

    pub fn read(&mut self, off: u32) -> u32 {
        match off {
            0x00 => self.rx.pop_front().unwrap_or(0) as u32,
            0x04 => self.regs[1],
            0x08 => {
                if self.irq_active() {
                    IIR_RX
                } else {
                    IIR_NONE
                }
            }
            0x14 => LSR_TX_EMPTY | (!self.rx.is_empty()) as u32 * LSR_DATA_READY,
            0x7C => USR_TX_READY | (!self.rx.is_empty()) as u32 * USR_RX_READY,
            0x84 => self.rx.len() as u32,
            o if o < 0x20 => self.regs[(o / 4) as usize],
            _ => 0,
        }
    }

    pub fn write(&mut self, off: u32, v: u32, now: u64) {
        match off {
            // While the divisor latch is open, this offset is not the data port.
            0x00 if self.regs[3] & 0x80 == 0 => self.byte(v as u8, now),
            o if o < 0x20 => self.regs[(o / 4) as usize] = v,
            _ => {}
        }
    }

    fn byte(&mut self, b: u8, now: u64) {
        if self.command.is_empty() && b != b'C' {
            return;
        }
        self.command.push(b);
        let needed = match self.command.get(1) {
            Some(b'L') | Some(b'H') => ADDRESS_COMMAND_BYTES,
            _ => COMMAND_BYTES,
        };
        if self.command.len() == needed {
            let c = core::mem::take(&mut self.command);
            self.record(true, c.clone());
            self.answer(&c, now);
        }
    }

    /// A frame from the headset: its play, pause and track buttons.
    pub fn from_headset(&mut self, bytes: &[u8], now: u64) {
        self.reply(now, bytes.to_vec());
    }

    /// True while a headset is connected: the sound then goes to it.
    pub fn is_connected(&self) -> bool {
        self.connected.is_some()
    }

    /// Linear gain of the headset, from the volume the player last sent it.
    pub fn gain(&self) -> f32 {
        let volume = if self.volume == 0 { DEFAULT_VOLUME } else { self.volume };
        10f32.powf(-(FULL_SCALE_LEVEL - volume as f32) * 0.5 / 20.0)
    }

    fn reply(&mut self, at: u64, bytes: Vec<u8>) {
        self.queue.push_back((at, bytes));
    }

    fn device_frame(prefix: &[u8], index: usize) -> Vec<u8> {
        let (address, name) = DEVICES[index];
        let mut f = prefix.to_vec();
        f.extend_from_slice(format!("{:02}", 6 + name.len()).as_bytes());
        f.extend_from_slice(address);
        f.extend_from_slice(name.as_bytes());
        f
    }

    fn answer(&mut self, c: &[u8], now: u64) {
        let at = now + REPLY_DELAY;
        match c[1] {
            b'S' => {
                for i in 0..DEVICES.len() {
                    self.reply(at + SCAN_DELAY * (i as u64 + 1), Self::device_frame(b"CS", i));
                }
                self.reply(at + SCAN_DELAY * 3, b"CSEN".to_vec());
            }
            b'Q' => match self.connected {
                Some(i) => self.reply(at, Self::device_frame(b"CQO", i)),
                None => self.reply(at, b"CQI".to_vec()),
            },
            b'L' | b'H' => {
                let device = DEVICES.iter().position(|d| d.0[..] == c[4..10]);
                self.connected = device;
                let ok: &[u8] = if c[1] == b'L' { b"CLOK" } else { b"CHOK" };
                let failed: &[u8] = if c[1] == b'L' { b"CLER" } else { b"CHER" };
                self.reply(at, if device.is_some() { ok.to_vec() } else { failed.to_vec() });
            }
            b'Y' => self.volume = c[3],
            b'T' => {
                self.connected = None;
                self.reply(at, b"CTOK".to_vec());
            }
            _ => {}
        }
    }
}
