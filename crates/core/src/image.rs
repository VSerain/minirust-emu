//! RKnano firmware container (`HIFIEC*.IMG` / `MINIV*.IMG`).

pub const LOAD_BASE: u32 = 0x0305_0000;
const TABLE: usize = 0x208;
/// Plus petite longueur de firmware (0x70) vue démarrer sur un vrai lecteur : celle de
/// MINIV400. Les essais plus courts cassaient aussi la copie de l'en-tête : on ne sait pas
/// si la longueur seule compte, d'où cette prudence.
const MIN_FIRMWARE_LENGTH: u32 = 0x1859BC;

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
            .collect::<Vec<Module>>();
        // Toutes les images d'origine annoncent à 0x70 une longueur de firmware qui couvre
        // leurs modules. L'émulateur refuse une longueur qui ne les couvre pas, ou plus courte
        // que la plus petite vue démarrer sur un vrai lecteur.
        let end = modules
            .iter()
            .map(|m| (m.code_load + m.code_len).max(m.data_load + m.data_len).wrapping_sub(LOAD_BASE))
            .max()
            .unwrap_or(0);
        let announced = word(&bytes, 0x70);
        if announced < end || announced < MIN_FIRMWARE_LENGTH {
            return Err(format!(
                "en-tête refusé par le vrai lecteur : longueur du firmware 0x{announced:X} à 0x70, \
                 les modules finissent à 0x{end:X}, minimum essayé 0x{MIN_FIRMWARE_LENGTH:X}"
            ));
        }
        // Copie des 512 premiers octets à l'offset écrit en 0x1F4 : toutes les images d'origine
        // l'ont, et le vrai lecteur ne démarre ni sans elle ni si elle diffère de l'en-tête.
        let copy = word(&bytes, 0x1F4) as usize;
        if copy == 0 || copy + 0x200 > bytes.len() || bytes[copy..copy + 0x200] != bytes[..0x200] {
            return Err(format!(
                "en-tête refusé par le vrai lecteur : pas de copie identique de l'en-tête à 0x{copy:X} (champ 0x1F4)"
            ));
        }
        Ok(Image { bytes, modules })
    }

    pub fn slice(&self, load: u32, len: u32) -> &[u8] {
        let o = file_offset(load);
        &self.bytes[o..o + len as usize]
    }
}
