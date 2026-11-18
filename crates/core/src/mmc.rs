//! DesignWare Mobile Storage host with an attached eMMC or SD card.
use crate::disk::{Disk, SECTOR};
use std::collections::VecDeque;

const INT_CD: u32 = 1 << 2;
const INT_DTO: u32 = 1 << 3;
const INT_TXDR: u32 = 1 << 4;
const INT_RXDR: u32 = 1 << 5;
const INT_RTO: u32 = 1 << 8;

#[derive(PartialEq, Clone, Copy)]
pub enum CardKind {
    None,
    Emmc,
    Sd,
}

pub struct Mmc {
    pub kind: CardKind,
    pub disk: Disk,
    regs: [u32; 64],
    fifo: VecDeque<u32>,
    write_buf: Vec<u8>,
    write_lba: Option<u32>,
    rca: u32,
    app_cmd: bool,
    pub trace: Vec<String>,
    pub trace_on: bool,
    /// Carte SD de 2 Go ou moins (SDSC) : ACMD41 répond sans le bit CCS, et les commandes de
    /// lecture et d'écriture prennent une adresse en octets. C'est le cas de la mémoire
    /// interne du vrai 512 Mo : lue en secteurs, elle rendait des zéros et des 0xFF.
    pub byte_addressed: bool,
}

impl Mmc {
    pub fn new(kind: CardKind, disk: Disk) -> Mmc {
        let mut regs = [0; 64];
        regs[0x4C / 4] = 0x00FF_0000 | 0x0F << 16;
        Mmc {
            kind,
            disk,
            regs,
            fifo: VecDeque::new(),
            write_buf: Vec::new(),
            write_lba: None,
            rca: 1,
            app_cmd: false,
            trace: Vec::new(),
            trace_on: false,
            byte_addressed: false,
        }
    }

    /// La mémoire interne : en SD (le 512 Mo), c'est une SDSC adressée en octets.
    pub fn internal(kind: CardKind, disk: Disk) -> Mmc {
        let mut mmc = Mmc::new(kind, disk);
        mmc.byte_addressed = kind == CardKind::Sd;
        mmc
    }

    /// Adresse reçue par une commande de lecture ou d'écriture, rendue en secteur.
    fn sector_of(&self, arg: u32) -> u32 {
        if self.byte_addressed {
            arg / SECTOR as u32
        } else {
            arg
        }
    }

    pub fn fifo_len(&self) -> usize {
        self.fifo.len()
    }

    pub fn write_armed(&self) -> bool {
        self.write_lba.is_some()
    }

    pub fn irq_active(&self) -> bool {
        self.regs[0] & 0x10 != 0 && self.rintsts() & self.regs[0x24 / 4] != 0
    }

    fn rintsts(&self) -> u32 {
        let mut v = self.regs[0x44 / 4];
        if self.fifo.len() >= 16 {
            v |= INT_RXDR;
        }
        if self.write_lba.is_some() {
            v |= INT_TXDR;
        }
        v
    }

    pub fn read(&mut self, off: u32) -> u32 {
        match off {
            0x40 => self.rintsts() & self.regs[0x24 / 4],
            0x44 => self.rintsts(),
            0x48 => {
                let n = self.fifo.len() as u32;
                let mut s = (n.min(0x1FFF)) << 17;
                if n == 0 {
                    s |= 1 << 2;
                }
                s | 1 << 8 // data_3 status: card present
            }
            0x50 => (self.kind == CardKind::None) as u32,
            0x5C => self.regs[0x20 / 4],
            0x60 => self.regs[0x20 / 4],
            o if o >= 0x200 => self.fifo.pop_front().unwrap_or(0),
            o => self.regs[(o / 4) as usize & 63],
        }
    }

    pub fn write(&mut self, off: u32, v: u32) {
        match off {
            0x00 => {
                self.regs[0] = v & !7;
                if v & 2 != 0 {
                    self.fifo.clear();
                    self.write_buf.clear();
                }
            }
            0x2C => {
                self.regs[0x2C / 4] = v & !(1 << 31);
                if v >> 31 != 0 && v & (1 << 21) == 0 {
                    self.command(v);
                }
            }
            0x44 => self.regs[0x44 / 4] &= !v,
            o if o >= 0x200 => self.fifo_write(v),
            o => self.regs[(o / 4) as usize & 63] = v,
        }
    }

    fn fifo_write(&mut self, v: u32) {
        // Drivers may prefill the FIFO before issuing the write command.
        self.write_buf.extend_from_slice(&v.to_le_bytes());
        self.commit_write();
    }

    fn commit_write(&mut self) {
        if self.write_lba.is_some() && self.write_buf.len() >= self.regs[0x20 / 4] as usize {
            let mut lba = self.write_lba.take().unwrap();
            let buf = core::mem::take(&mut self.write_buf);
            for s in buf.chunks_exact(SECTOR) {
                self.disk.write(lba, s);
                lba += 1;
            }
            self.regs[0x44 / 4] |= INT_DTO;
        }
    }

    fn respond(&mut self, r: u32) {
        self.regs[0x30 / 4] = r;
        self.regs[0x44 / 4] |= INT_CD;
    }

    fn respond_long(&mut self, r: [u32; 4]) {
        self.regs[0x30 / 4..0x30 / 4 + 4].copy_from_slice(&r);
        self.regs[0x44 / 4] |= INT_CD;
    }

    fn timeout(&mut self) {
        self.regs[0x44 / 4] |= INT_RTO | INT_CD;
    }

    fn push_bytes(&mut self, data: &[u8]) {
        for w in data.chunks_exact(4) {
            self.fifo.push_back(u32::from_le_bytes([w[0], w[1], w[2], w[3]]));
        }
        self.regs[0x44 / 4] |= INT_DTO;
    }

    fn command(&mut self, c: u32) {
        let cmd = c & 63;
        let arg = self.regs[0x28 / 4];
        if self.trace_on {
            self.trace.push(format!("CMD{cmd} arg={arg:08x} bytcnt={:x}", self.regs[0x20 / 4]));
        }
        if self.kind == CardKind::None {
            self.timeout();
            return;
        }
        let acmd = core::mem::take(&mut self.app_cmd);
        let sd = self.kind == CardKind::Sd;
        let tran = 0x900;
        match (cmd, acmd) {
            (0, _) => self.regs[0x44 / 4] |= INT_CD,
            (1, _) if !sd => self.respond(0xC0FF_8080),
            (2, _) => self.respond_long([0x1234_5678, 0x4543_484F, 0x4D49_4E49, 0x0015_0100]),
            (3, _) => {
                if sd {
                    self.respond(self.rca << 16 | 0x500);
                } else {
                    self.rca = arg >> 16;
                    self.respond(0x500);
                }
            }
            (6, true) => self.respond(tran),
            (6, false) if !sd => self.respond(tran),
            (6, false) => {
                // SWITCH_FUNC status block: high speed supported and selected.
                let mut st = [0u8; 64];
                st[13] = 0x03;
                st[16] = 0x01;
                self.push_bytes(&st);
                self.respond(tran);
            }
            (7, _) => self.respond(0x700),
            (8, _) if sd => self.respond(arg & 0xFFF),
            (8, _) => {
                // EXT_CSD
                let mut e = [0u8; 512];
                e[212..216].copy_from_slice(&self.disk.sectors.to_le_bytes());
                e[192] = 8; // revision
                e[196] = 0x57; // card type
                e[226] = 0; // boot size
                self.push_bytes(&e);
                self.respond(tran);
            }
            (9, _) => {
                if sd {
                    let c_size = (self.disk.sectors / 1024).saturating_sub(1);
                    self.respond_long([0, c_size << 16 & 0xFFFF_0000, (c_size >> 16) & 0x3F, 0x4000_0000]);
                } else {
                    self.respond_long([0, 0, 0x0FFF_0000, 0xD000_0000]);
                }
            }
            (12, _) => self.respond(tran),
            (13, _) => self.respond(tran),
            (16, _) => self.respond(tran),
            (17, _) | (18, _) => {
                let n = (self.regs[0x20 / 4] as usize + SECTOR - 1) / SECTOR;
                let mut buf = vec![0u8; SECTOR];
                for i in 0..n {
                    self.disk.read(self.sector_of(arg) + i as u32, &mut buf);
                    let b = buf.clone();
                    self.push_bytes(&b);
                }
                self.respond(tran);
            }
            (19, _) => {
                self.write_buf.clear();
                self.timeout();
            }
            (23, _) => self.respond(tran),
            (24, _) | (25, _) => {
                self.write_lba = Some(self.sector_of(arg));
                self.respond(tran);
                self.commit_write();
            }
            (41, true) if sd => self.respond(if self.byte_addressed { 0x80FF_8000 } else { 0xC0FF_8000 }),
            (42, true) if sd => self.respond(tran),
            (13, true) if sd => {
                self.push_bytes(&[0u8; 64]);
                self.respond(tran);
            }
            (51, true) if sd => {
                self.push_bytes(&[0x02, 0x35, 0x80, 0, 0, 0, 0, 0]);
                self.respond(tran);
            }
            (55, _) if sd => {
                self.app_cmd = true;
                self.respond(0x120);
            }
            _ => self.timeout(),
        }
    }
}
