//! A FAT32 volume synthesised from a file listing. Only metadata lives in
//! memory; file contents are fetched from the host when a sector is read.

use crate::disk::SECTOR;
use std::collections::BTreeMap;

/// FAT32 needs at least this many clusters, or readers take it for FAT16.
const MIN_FAT32_CLUSTERS: u32 = 65_525;
const RESERVED: u32 = 32;
const NFATS: u32 = 2;
const EOC: u32 = 0x0FFF_FFFF;
const ATTR_DIR: u8 = 0x10;
const ATTR_LFN: u8 = 0x0F;
const ATTR_VOLUME: u8 = 0x08;
const MAX_FILE: u64 = 0xFFFF_FFFF;

/// Supplies file contents on demand.
pub trait FileSource {
    fn read(&mut self, file: u32, offset: u64, out: &mut [u8]);
}

#[derive(Default)]
struct Dir {
    subdirs: BTreeMap<String, Dir>,
    /// name -> (size, host file id, first cluster)
    files: BTreeMap<String, (u64, u32, u32)>,
    cluster: u32,
    clusters: u32,
    entries: u32,
}

#[derive(Clone, Copy)]
enum Extent {
    Dir(u32),
    File(u32),
}

pub struct VolumeBuilder {
    root: Dir,
    label: [u8; 11],
    pub skipped: u32,
}

pub struct Volume {
    /// Sector count of the whole volume.
    pub sectors: u32,
    hidden: u32,
    spc: u32,
    fat_sectors: u32,
    data_start: u32,
    clusters_total: u32,
    label: [u8; 11],
    extents: Vec<(u32, u32, Extent)>,
    dirs: Vec<Vec<u8>>,
}

fn utf16_units(name: &str) -> Vec<u16> {
    name.encode_utf16().collect()
}

fn short_char(c: char) -> Option<u8> {
    let u = c.to_ascii_uppercase();
    if u.is_ascii_alphanumeric() || "$%'-_@~`!(){}^#&".contains(u) {
        Some(u as u8)
    } else {
        None
    }
}

/// Stem and extension squeezed into 8.3 form, without the numeric tail.
fn short_base(name: &str) -> ([u8; 8], [u8; 3], usize) {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i + 1..]),
        _ => (name, ""),
    };
    let mut s = [b' '; 8];
    let mut n = 0;
    for c in stem.chars().filter_map(short_char).take(8) {
        s[n] = c;
        n += 1;
    }
    let mut e = [b' '; 3];
    for (i, c) in ext.chars().filter_map(short_char).take(3).enumerate() {
        e[i] = c;
    }
    (s, e, n)
}

fn checksum(short: &[u8; 11]) -> u8 {
    short.iter().fold(0u8, |sum, b| (sum >> 1 | sum << 7).wrapping_add(*b))
}

fn lfn_count(name: &str) -> u32 {
    (utf16_units(name).len() as u32 + 12) / 13
}

fn push_entry(out: &mut Vec<u8>, short: &[u8; 11], attr: u8, cluster: u32, size: u32) {
    let mut e = [0u8; 32];
    e[..11].copy_from_slice(short);
    e[11] = attr;
    // 2024-01-01 00:00:00
    let date: u16 = (44 << 9) | (1 << 5) | 1;
    e[16..18].copy_from_slice(&date.to_le_bytes());
    e[18..20].copy_from_slice(&date.to_le_bytes());
    e[24..26].copy_from_slice(&date.to_le_bytes());
    e[20..22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
    e[26..28].copy_from_slice(&(cluster as u16).to_le_bytes());
    e[28..32].copy_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&e);
}

fn push_lfn(out: &mut Vec<u8>, name: &str, sum: u8) {
    let units = utf16_units(name);
    let n = (units.len() + 12) / 13;
    for seq in (0..n).rev() {
        let mut e = [0xFFu8; 32];
        e[0] = (seq as u8 + 1) | if seq == n - 1 { 0x40 } else { 0 };
        e[11] = ATTR_LFN;
        e[12] = 0;
        e[13] = sum;
        e[26] = 0;
        e[27] = 0;
        const SLOTS: [usize; 13] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
        for (i, slot) in SLOTS.iter().enumerate() {
            let k = seq * 13 + i;
            let u: u16 = match k.cmp(&units.len()) {
                core::cmp::Ordering::Less => units[k],
                core::cmp::Ordering::Equal => 0,
                core::cmp::Ordering::Greater => 0xFFFF,
            };
            e[*slot..*slot + 2].copy_from_slice(&u.to_le_bytes());
        }
        out.extend_from_slice(&e);
    }
}

impl VolumeBuilder {
    pub fn new(label: &str) -> Self {
        let mut l = [b' '; 11];
        for (i, b) in label.bytes().take(11).enumerate() {
            l[i] = b;
        }
        VolumeBuilder { root: Dir::default(), label: l, skipped: 0 }
    }

    /// Add a file by its path relative to the volume root, `/` separated.
    pub fn add(&mut self, path: &str, size: u64, id: u32) {
        if size > MAX_FILE {
            self.skipped += 1;
            return;
        }
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let Some((name, dirs)) = parts.split_last() else { return };
        let mut d = &mut self.root;
        for p in dirs {
            d = d.subdirs.entry((*p).to_string()).or_default();
        }
        d.files.insert((*name).to_string(), (size, id, 0));
    }

    /// Lay the tree out. `sectors` is the volume size, `hidden` its LBA on disk.
    pub fn build(mut self, sectors: u32, hidden: u32) -> Volume {
        // Cluster count and FAT size depend on each other: iterate to a fixed point.
        // 4 KiB clusters where they fit, as the firmware formats the 8 GB model.
        let spc = if sectors / 8 > MIN_FAT32_CLUSTERS + 2048 { 8 } else { 1 };
        let cluster_bytes = spc * SECTOR as u32;
        let mut fat_sectors = 1;
        loop {
            let clusters = (sectors - RESERVED - NFATS * fat_sectors) / spc;
            let need = (clusters + 2 + 127) / 128;
            if need <= fat_sectors {
                break;
            }
            fat_sectors = need;
        }
        let data_start = RESERVED + NFATS * fat_sectors;
        let clusters_total = (sectors - data_start) / spc;

        let mut next = 2u32;
        let mut extents = Vec::new();
        let mut dirs: Vec<Vec<u8>> = Vec::new();
        size_dir(&mut self.root, true, cluster_bytes);
        assign_dirs(&mut self.root, &mut next);
        let mut files = Vec::new();
        assign_files(&mut self.root, &mut next, &mut files, cluster_bytes);
        emit_dir(&self.root, 0, true, &self.label, &mut dirs, &mut extents, cluster_bytes);
        for (first, count, id) in files {
            extents.push((first, count, Extent::File(id)));
        }
        extents.sort_by_key(|e| e.0);
        Volume { sectors, hidden, spc, fat_sectors, data_start, clusters_total, label: self.label, extents, dirs }
    }
}

fn entries_for(name: &str) -> u32 {
    lfn_count(name) + 1
}

fn size_dir(d: &mut Dir, root: bool, cluster_bytes: u32) {
    let mut n = if root { 1 } else { 2 };
    for name in d.files.keys() {
        n += entries_for(name);
    }
    for (name, s) in d.subdirs.iter_mut() {
        n += entries_for(name);
        size_dir(s, false, cluster_bytes);
    }
    d.entries = n;
    // A terminating zero entry is always available.
    d.clusters = ((n + 1) * 32 + cluster_bytes - 1) / cluster_bytes;
}

fn assign_dirs(d: &mut Dir, next: &mut u32) {
    d.cluster = *next;
    *next += d.clusters;
    for s in d.subdirs.values_mut() {
        assign_dirs(s, next);
    }
}

fn assign_files(d: &mut Dir, next: &mut u32, out: &mut Vec<(u32, u32, u32)>, cluster_bytes: u32) {
    for (size, id, cluster) in d.files.values_mut() {
        let n = ((*size + cluster_bytes as u64 - 1) / cluster_bytes as u64) as u32;
        if n > 0 {
            *cluster = *next;
            out.push((*next, n, *id));
            *next += n;
        }
    }
    for s in d.subdirs.values_mut() {
        assign_files(s, next, out, cluster_bytes);
    }
}

fn emit_dir(
    d: &Dir,
    parent: u32,
    root: bool,
    label: &[u8; 11],
    dirs: &mut Vec<Vec<u8>>,
    extents: &mut Vec<(u32, u32, Extent)>,
    cluster_bytes: u32,
) {
    let mut out = Vec::with_capacity((d.clusters * cluster_bytes) as usize);
    if root {
        push_entry(&mut out, label, ATTR_VOLUME, 0, 0);
    } else {
        let mut dot = [b' '; 11];
        dot[0] = b'.';
        push_entry(&mut out, &dot, ATTR_DIR, d.cluster, 0);
        dot[1] = b'.';
        push_entry(&mut out, &dot, ATTR_DIR, parent, 0);
    }
    let mut used: BTreeMap<[u8; 11], ()> = BTreeMap::new();
    let mut unique = |name: &str| -> [u8; 11] {
        let (s, e, len) = short_base(name);
        for n in 1u32.. {
            let tail = format!("~{n}");
            let keep = len.min(8 - tail.len()).max(1);
            let mut short = [b' '; 11];
            short[..keep].copy_from_slice(&s[..keep]);
            if len == 0 {
                short[0] = b'_';
            }
            short[keep..keep + tail.len()].copy_from_slice(tail.as_bytes());
            short[8..].copy_from_slice(&e);
            if used.insert(short, ()).is_none() {
                return short;
            }
        }
        unreachable!()
    };
    for (name, sub) in &d.subdirs {
        let short = unique(name);
        push_lfn(&mut out, name, checksum(&short));
        push_entry(&mut out, &short, ATTR_DIR, sub.cluster, 0);
    }
    for (name, (size, _, cluster)) in &d.files {
        let short = unique(name);
        push_lfn(&mut out, name, checksum(&short));
        push_entry(&mut out, &short, 0x20, *cluster, *size as u32);
    }
    out.resize((d.clusters * cluster_bytes) as usize, 0);
    let idx = dirs.len() as u32;
    dirs.push(out);
    extents.push((d.cluster, d.clusters, Extent::Dir(idx)));
    for sub in d.subdirs.values() {
        emit_dir(sub, d.cluster, false, label, dirs, extents, cluster_bytes);
    }
}

impl Volume {
    fn extent_at(&self, cluster: u32) -> Option<&(u32, u32, Extent)> {
        let i = self.extents.partition_point(|e| e.0 <= cluster);
        if i == 0 {
            return None;
        }
        let e = &self.extents[i - 1];
        (cluster < e.0 + e.1).then_some(e)
    }

    fn fat_entry(&self, n: u32) -> u32 {
        match n {
            0 => 0x0FFF_FFF8,
            1 => EOC,
            _ => match self.extent_at(n) {
                Some(e) if n + 1 < e.0 + e.1 => n + 1,
                Some(_) => EOC,
                None => 0,
            },
        }
    }

    fn boot_sector(&self, out: &mut [u8]) {
        out[..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
        out[3..11].copy_from_slice(b"MSDOS5.0");
        out[11..13].copy_from_slice(&(SECTOR as u16).to_le_bytes());
        out[13] = self.spc as u8;
        out[14..16].copy_from_slice(&(RESERVED as u16).to_le_bytes());
        out[16] = NFATS as u8;
        out[21] = 0xF8;
        out[24..26].copy_from_slice(&63u16.to_le_bytes());
        out[26..28].copy_from_slice(&255u16.to_le_bytes());
        out[28..32].copy_from_slice(&self.hidden.to_le_bytes());
        out[32..36].copy_from_slice(&self.sectors.to_le_bytes());
        out[36..40].copy_from_slice(&self.fat_sectors.to_le_bytes());
        out[44..48].copy_from_slice(&2u32.to_le_bytes());
        out[48..50].copy_from_slice(&1u16.to_le_bytes());
        out[50..52].copy_from_slice(&6u16.to_le_bytes());
        out[64] = 0x80;
        out[66] = 0x29;
        out[67..71].copy_from_slice(&0x4543_484Fu32.to_le_bytes());
        out[71..82].copy_from_slice(&self.label);
        out[82..90].copy_from_slice(b"FAT32   ");
        out[510] = 0x55;
        out[511] = 0xAA;
    }

    fn fsinfo(&self, out: &mut [u8]) {
        let used: u32 = self.extents.iter().map(|e| e.1).sum();
        let last = self.extents.last().map_or(2, |e| e.0 + e.1);
        out[0..4].copy_from_slice(&0x4161_5252u32.to_le_bytes());
        out[484..488].copy_from_slice(&0x6141_7272u32.to_le_bytes());
        out[488..492].copy_from_slice(&(self.clusters_total - used).to_le_bytes());
        out[492..496].copy_from_slice(&last.to_le_bytes());
        out[510] = 0x55;
        out[511] = 0xAA;
    }

    /// Read one sector, `rel` counted from the start of the volume.
    pub fn read(&self, rel: u32, out: &mut [u8], src: &mut dyn FileSource) {
        out.fill(0);
        if rel < RESERVED {
            match rel {
                0 | 6 => self.boot_sector(out),
                1 | 7 => self.fsinfo(out),
                2 | 8 => {
                    out[510] = 0x55;
                    out[511] = 0xAA;
                }
                _ => {}
            }
            return;
        }
        if rel < self.data_start {
            let first = ((rel - RESERVED) % self.fat_sectors) * 128;
            for i in 0..128 {
                out[i as usize * 4..i as usize * 4 + 4].copy_from_slice(&self.fat_entry(first + i).to_le_bytes());
            }
            return;
        }
        let d = rel - self.data_start;
        let cluster = d / self.spc + 2;
        let Some(&(first, _, kind)) = self.extent_at(cluster) else { return };
        let off = ((cluster - first) as u64 * self.spc as u64 + (d % self.spc) as u64) * SECTOR as u64;
        match kind {
            Extent::Dir(i) => {
                let o = off as usize;
                out.copy_from_slice(&self.dirs[i as usize][o..o + SECTOR]);
            }
            Extent::File(id) => src.read(id, off, out),
        }
    }
}

/// Master boot record with a single FAT32 partition.
pub fn mbr(start: u32, sectors: u32, out: &mut [u8]) {
    out.fill(0);
    let p = 0x1BE;
    out[p + 4] = 0x0C;
    out[p + 8..p + 12].copy_from_slice(&start.to_le_bytes());
    out[p + 12..p + 16].copy_from_slice(&sectors.to_le_bytes());
    out[510] = 0x55;
    out[511] = 0xAA;
}
