//! Inter-core mailbox: four channels each way, command + data word, with one
//! status bit per channel that raises IRQ 9+n on the receiving core. Firmware
//! always writes the command first, so the data write is what signals.
//!
//! A message only latches on a channel its receiver has enabled (`+0x00` towards core 1,
//! `+0x28` towards core 0). The real player showed it: a firmware that never enabled the
//! channels towards core 0 never saw core 1's « ready », while this model used to deliver it.

#[derive(Default)]
pub struct Mailbox {
    pub a2b_en: u32,
    pub a2b_status: u32,
    pub b2a_en: u32,
    pub b2a_status: u32,
    pub a2b_cmd: [u32; 4],
    pub a2b_data: [u32; 4],
    pub b2a_cmd: [u32; 4],
    pub b2a_data: [u32; 4],
    pub log: Vec<(u8, u8, u32, u32)>,
    /// Messages sent in either direction.
    pub messages: u64,
}

impl Mailbox {
    pub fn read(&self, off: u32) -> u32 {
        match off {
            0x00 => self.a2b_en,
            0x04 => self.a2b_status,
            0x08..=0x24 => {
                let n = ((off - 8) / 8) as usize;
                if off & 4 == 0 { self.a2b_cmd[n] } else { self.a2b_data[n] }
            }
            0x28 => self.b2a_en,
            0x2C => self.b2a_status,
            0x30..=0x4C => {
                let n = ((off - 0x30) / 8) as usize;
                if off & 4 == 0 { self.b2a_cmd[n] } else { self.b2a_data[n] }
            }
            _ => 0,
        }
    }

    pub fn write(&mut self, off: u32, v: u32) {
        match off {
            0x00 => self.a2b_en = v,
            0x04 => self.a2b_status &= !v,
            0x08..=0x24 => {
                let n = ((off - 8) / 8) as usize;
                if off & 4 == 0 {
                    self.a2b_cmd[n] = v;
                } else {
                    self.a2b_data[n] = v;
                    self.a2b_status |= 1 << n & self.a2b_en;
                    self.messages += 1;
                    if self.log.len() < 200_000 {
                        self.log.push((0, n as u8, self.a2b_cmd[n], v));
                    }
                }
            }
            0x28 => self.b2a_en = v,
            0x2C => self.b2a_status &= !v,
            0x30..=0x4C => {
                let n = ((off - 0x30) / 8) as usize;
                if off & 4 == 0 {
                    self.b2a_cmd[n] = v;
                } else {
                    self.b2a_data[n] = v;
                    self.b2a_status |= 1 << n & self.b2a_en;
                    self.messages += 1;
                    if self.log.len() < 200_000 {
                        self.log.push((1, n as u8, self.b2a_cmd[n], v));
                    }
                }
            }
            _ => {}
        }
    }

    /// Channels with a pending, enabled interrupt towards core 1.
    pub fn irq_core1(&self) -> u32 {
        self.a2b_status & self.a2b_en
    }

    /// Channels with a pending, enabled interrupt towards core 0.
    pub fn irq_core0(&self) -> u32 {
        self.b2a_status & self.b2a_en
    }
}
