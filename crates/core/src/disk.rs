//! Block storage: sparse sectors over a lazily generated base layout.
use crate::image::Image;
use crate::vfat::{mbr, FileSource, Volume, VolumeBuilder};
use std::collections::HashMap;

pub const SECTOR: usize = 512;
pub const FIRMWARE_START: u32 = 0x2000;
pub const SYSTEM_MIB: u32 = 128;
pub const IDB_MAGIC: u32 = 0xFCDC_8C3B;

pub struct Disk {
    pub sectors: u32,
    written: HashMap<u32, Box<[u8; SECTOR]>>,
    firmware: Vec<u8>,
    slot_sectors: u32,
    /// (LBA of the MBR, partition offset, volume) when a host folder is mounted.
    volume: Option<(u32, u32, Volume)>,
    source: Option<Box<dyn FileSource>>,
    /// The firmware tried to format a mounted folder.
    pub format_blocked: bool,
    pub reads: u64,
    pub writes: u64,
}

impl Disk {
    pub fn blank(sectors: u32) -> Disk {
        Disk { sectors, written: HashMap::new(), firmware: Vec::new(), slot_sectors: 0, volume: None, source: None, format_blocked: false, reads: 0, writes: 0 }
    }

    /// Internal storage as the factory lays it out: ID blocks, then the
    /// firmware in both slots, then the user volume.
    pub fn internal(img: &Image, sectors: u32) -> Disk {
        let mut d = Disk::blank(sectors);
        d.firmware = img.bytes.clone();
        d.slot_sectors = SYSTEM_MIB * 0x800 / 2;
        let mut idb = [0u8; SECTOR * 2];
        idb[0..4].copy_from_slice(&IDB_MAGIC.to_le_bytes());
        idb[0x202..0x204].copy_from_slice(&(SYSTEM_MIB as u16).to_le_bytes());
        idb[0x20A..0x20E].copy_from_slice(b"NANO");
        for copy in 0..5u32 {
            let lba = 0x40 + copy * 0x400;
            d.write(lba, &idb[..SECTOR]);
            d.write(lba + 1, &idb[SECTOR..]);
        }
        d
    }

    /// Present a host folder as the FAT32 volume described by an MBR at `base`.
    /// The volume's own LBA 0 is relative to that MBR, as the firmware formats it.
    pub fn mount(&mut self, base: u32, part: u32, builder: VolumeBuilder, source: Box<dyn FileSource>) {
        let vol = builder.build(self.sectors - base - part, 0);
        self.volume = Some((base, part, vol));
        self.source = Some(source);
    }

    /// Serialise written sectors with `lo <= lba < hi` as (lba, 512 bytes) records.
    pub fn export(&self, lo: u32, hi: u32) -> Vec<u8> {
        let mut keys: Vec<u32> = self.written.keys().copied().filter(|l| (lo..hi).contains(l)).collect();
        keys.sort_unstable();
        let mut out = Vec::with_capacity(keys.len() * (SECTOR + 4));
        for l in keys {
            out.extend_from_slice(&l.to_le_bytes());
            out.extend_from_slice(&self.written[&l][..]);
        }
        out
    }

    /// Drop written sectors with `lo <= lba < hi`.
    pub fn forget(&mut self, lo: u32, hi: u32) {
        self.written.retain(|l, _| !(lo..hi).contains(l));
    }

    /// Restore sectors saved by `export`.
    pub fn import(&mut self, data: &[u8]) {
        for r in data.chunks_exact(SECTOR + 4) {
            let lba = u32::from_le_bytes([r[0], r[1], r[2], r[3]]);
            self.write(lba, &r[4..]);
        }
    }

    /// Runs of sectors written so far, as (first LBA, count).
    pub fn written_runs(&self) -> Vec<(u32, u32)> {
        let mut k: Vec<u32> = self.written.keys().copied().collect();
        k.sort_unstable();
        let mut v: Vec<(u32, u32)> = Vec::new();
        for l in k {
            match v.last_mut() {
                Some(r) if r.0 + r.1 == l => r.1 += 1,
                _ => v.push((l, 1)),
            }
        }
        v
    }

    pub fn peek(&self, lba: u32) -> Option<&[u8; SECTOR]> {
        self.written.get(&lba).map(|b| &**b)
    }

    pub fn user_start(&self) -> u32 {
        FIRMWARE_START + SYSTEM_MIB * 0x800
    }

    pub fn read(&mut self, lba: u32, out: &mut [u8]) {
        self.reads += 1;
        if let Some(s) = self.written.get(&lba) {
            out.copy_from_slice(&s[..]);
            return;
        }
        if let Some((base, part, vol)) = &self.volume {
            if lba == *base {
                mbr(*part, vol.sectors, out);
                return;
            }
            if lba >= base + part && lba - base - part < vol.sectors {
                if let Some(src) = self.source.as_deref_mut() {
                    vol.read(lba - base - part, out, src);
                    return;
                }
            }
        }
        out.fill(0);
        if lba >= FIRMWARE_START && self.slot_sectors != 0 {
            let rel = lba - FIRMWARE_START;
            let in_slot = rel % self.slot_sectors;
            if rel / self.slot_sectors < 2 {
                let o = in_slot as usize * SECTOR;
                if o + SECTOR <= self.firmware.len() {
                    out.copy_from_slice(&self.firmware[o..o + SECTOR]);
                }
            }
        }
    }

    pub fn write(&mut self, lba: u32, data: &[u8]) {
        self.writes += 1;
        if let Some((base, _, vol)) = &self.volume {
            let (base, end) = (*base, base + vol.sectors + 0x40);
            // A new partition table means a format, which would hide the
            // mounted folder: undo what it wrote and ignore the rest.
            if lba == base {
                self.format_blocked = true;
                self.written.retain(|l, _| !(base..end).contains(l));
            }
            if self.format_blocked && (base..end).contains(&lba) {
                return;
            }
        }
        let mut s = Box::new([0u8; SECTOR]);
        s.copy_from_slice(data);
        self.written.insert(lba, s);
    }
}
