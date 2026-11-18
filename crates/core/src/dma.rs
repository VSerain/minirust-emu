//! DesignWare AHB DMA controller (DW_ahb_dmac), 8 channels, 88-byte stride.
pub const CHANNELS: usize = 8;

#[derive(Clone, Copy)]
pub struct Channel {
    pub sar: u32,
    pub dar: u32,
    pub llp: u32,
    pub ctl_lo: u32,
    pub ctl_hi: u32,
    pub cfg_lo: u32,
    pub cfg_hi: u32,
}

/// Valeurs de reset du contrôleur : handshake logiciel des deux côtés (`CFG_LO` bits 10 et
/// 11), périphériques 0. Un firmware qui ne règle pas le handshake d'un transfert vers l'I2S
/// le voit ici rester bloqué, comme sur le vrai lecteur.
pub const CFG_LO_RESET: u32 = 0x0000_0E00;
pub const CFG_HI_RESET: u32 = 0x0000_0004;
/// `CTL_LO` bit 0 : sans lui, le canal ne lève aucune interruption.
pub const INT_EN: u32 = 1;

impl Default for Channel {
    fn default() -> Channel {
        Channel { sar: 0, dar: 0, llp: 0, ctl_lo: 0, ctl_hi: 0, cfg_lo: CFG_LO_RESET, cfg_hi: CFG_HI_RESET }
    }
}

#[derive(Default)]
pub struct Dmac {
    pub ch: [Channel; CHANNELS],
    pub enabled: u32,
    pub raw_tfr: u32,
    pub raw_block: u32,
    pub mask_tfr: u32,
    pub mask_block: u32,
    pub cfg: u32,
    pub transfers: u64,
    /// Channels enabled but not started, whose first block may be a list item.
    pub fresh: u32,
}

fn masked(old: u32, v: u32) -> u32 {
    let we = (v >> 8) & 0xFF;
    (old & !we) | (v & we)
}

impl Dmac {
    /// Canaux dont `CTL_LO` autorise les interruptions.
    fn interrupting(&self) -> u32 {
        (0..CHANNELS).filter(|n| self.ch[*n].ctl_lo & INT_EN != 0).fold(0, |m, n| m | 1 << n)
    }

    pub fn irq_active(&self) -> bool {
        ((self.raw_tfr & self.mask_tfr) | (self.raw_block & self.mask_block)) & self.interrupting() != 0
    }

    pub fn read(&self, off: u32) -> u32 {
        if off < 0x2C0 {
            let c = &self.ch[(off / 0x58) as usize & 7];
            return match off % 0x58 {
                0x00 => c.sar,
                0x08 => c.dar,
                0x10 => c.llp,
                0x18 => c.ctl_lo,
                0x1C => c.ctl_hi,
                0x40 => c.cfg_lo,
                0x44 => c.cfg_hi,
                _ => 0,
            };
        }
        match off {
            0x2C0 => self.raw_tfr,
            0x2C8 => self.raw_block,
            0x2E8 => self.raw_tfr & self.mask_tfr,
            0x2F0 => self.raw_block & self.mask_block,
            0x310 => self.mask_tfr,
            0x318 => self.mask_block,
            0x360 => {
                ((self.raw_tfr & self.mask_tfr != 0) as u32) | ((self.raw_block & self.mask_block != 0) as u32) << 1
            }
            0x398 => self.cfg,
            0x3A0 => self.enabled,
            _ => 0,
        }
    }

    pub fn write(&mut self, off: u32, v: u32) {
        if off < 0x2C0 {
            let c = &mut self.ch[(off / 0x58) as usize & 7];
            match off % 0x58 {
                0x00 => c.sar = v,
                0x08 => c.dar = v,
                0x10 => c.llp = v,
                0x18 => c.ctl_lo = v,
                0x1C => c.ctl_hi = v,
                0x40 => c.cfg_lo = v,
                0x44 => c.cfg_hi = v,
                _ => {}
            }
            return;
        }
        match off {
            0x310 => self.mask_tfr = masked(self.mask_tfr, v),
            0x318 => self.mask_block = masked(self.mask_block, v),
            0x338 => self.raw_tfr &= !v,
            0x340 => self.raw_block &= !v,
            0x398 => self.cfg = v,
            0x3A0 => {
                let before = self.enabled;
                self.enabled = masked(before, v);
                self.fresh |= self.enabled & !before;
            }
            _ => {}
        }
    }
}
