//! RKnano firmware container (`HIFIEC*.IMG` / `MINIV*.IMG`).

pub const LOAD_BASE: u32 = 0x0305_0000;
const TABLE: usize = 0x208;

#[derive(Clone, Copy, Debug)]
pub struct Module {
    pub code_load: u32,
    pub code_exec: u32,
    pub code_len: u32,
    pub data_load: u32,
    pub data_exec: u32,
    pub data_len: u32,
    pub bss_exec: u32,
    pub bss_len: u32,
}

pub struct Image {
    pub bytes: Vec<u8>,
    pub modules: Vec<Module>,
}

fn word(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

/// File offset of an address in the firmware load space.
pub fn file_offset(load: u32) -> usize {
    0x200 + load.wrapping_sub(LOAD_BASE) as usize
}

impl Image {
    pub fn parse(bytes: Vec<u8>) -> Result<Image, String> {
        if bytes.len() < 0x1000 || &bytes[0x1F8..0x200] != b"RKnanoFW" {
            return Err("not an RKnanoFW image".into());
        }
        let count = word(&bytes, 0x204) as usize;
        if count == 0 || TABLE + count * 32 > bytes.len() {
            return Err(format!("bad module count {count}"));
        }
        let modules = (0..count)
            .map(|i| {
                let o = TABLE + i * 32;
                Module {
                    code_load: word(&bytes, o),
                    code_exec: word(&bytes, o + 4),
                    code_len: word(&bytes, o + 8),
                    data_load: word(&bytes, o + 12),
                    data_exec: word(&bytes, o + 16),
                    data_len: word(&bytes, o + 20),
                    bss_exec: word(&bytes, o + 24),
                    bss_len: word(&bytes, o + 28),
                }
            })
            .collect();
        Ok(Image { bytes, modules })
    }

    pub fn slice(&self, load: u32, len: u32) -> &[u8] {
        let o = file_offset(load);
        &self.bytes[o..o + len as usize]
    }
}
