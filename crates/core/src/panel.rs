//! MIPI-DBI style TFT controller behind an 8-bit 8080 bus.
pub const WIDTH: usize = 320;
pub const HEIGHT: usize = 170;
const RAM_W: usize = 320;
const RAM_H: usize = 320;

pub struct Panel {
    pub ram: Vec<u16>,
    cmd: u8,
    params: Vec<u8>,
    col: (u16, u16),
    row: (u16, u16),
    x: u16,
    y: u16,
    hi: Option<u8>,
    pub madctl: u8,
    pub on: bool,
    pub frames: u64,
    pub first_row: usize,
    /// Without its backlight, the panel keeps its image but shows nothing.
    pub backlight: bool,
    pub log: Vec<(u8, Vec<u8>)>,
}

impl Panel {
    pub fn new() -> Panel {
        Panel {
            ram: vec![0; RAM_W * RAM_H],
            cmd: 0,
            params: Vec::new(),
            col: (0, RAM_W as u16 - 1),
            row: (0, RAM_H as u16 - 1),
            x: 0,
            y: 0,
            hi: None,
            madctl: 0,
            on: false,
            frames: 0,
            first_row: 35,
            backlight: true,
            log: Vec::new(),
        }
    }

    pub fn command(&mut self, c: u8) {
        self.finish();
        self.cmd = c;
        self.params.clear();
        self.hi = None;
        match c {
            0x28 => self.on = false,
            0x29 => self.on = true,
            0x2C => {
                self.x = self.col.0;
                self.y = self.row.0;
            }
            _ => {}
        }
    }

    fn finish(&mut self) {
        if self.cmd != 0x2C && self.cmd != 0 && self.log.len() < 400 {
            self.log.push((self.cmd, self.params.clone()));
        }
    }

    pub fn data(&mut self, d: u8) {
        match self.cmd {
            0x2C | 0x3C => match self.hi.take() {
                None => self.hi = Some(d),
                Some(h) => self.pixel((h as u16) << 8 | d as u16),
            },
            _ => {
                self.params.push(d);
                let p = &self.params;
                if p.len() == 4 {
                    let a = (p[0] as u16) << 8 | p[1] as u16;
                    let b = (p[2] as u16) << 8 | p[3] as u16;
                    match self.cmd {
                        0x2A => self.col = (a, b),
                        0x2B => self.row = (a, b),
                        _ => {}
                    }
                }
                if self.cmd == 0x36 && p.len() == 1 {
                    self.madctl = d;
                }
            }
        }
    }

    /// One whole RGB565 pixel in a single bus cycle.
    #[inline(always)]
    pub fn pixel_word(&mut self, v: u16) {
        if self.cmd == 0x2C || self.cmd == 0x3C {
            self.pixel(v);
        } else {
            self.data(v as u8);
        }
    }

    #[inline(always)]
    pub fn pixel(&mut self, v: u16) {
        let (x, y) = (self.x as usize, self.y as usize);
        if x < RAM_W && y < RAM_H {
            self.ram[y * RAM_W + x] = v;
        }
        if self.x >= self.col.1 {
            self.x = self.col.0;
            if self.y >= self.row.1 {
                self.y = self.row.0;
                self.frames += 1;
            } else {
                self.y += 1;
            }
        } else {
            self.x += 1;
        }
    }

    /// RGBA8888 picture of the visible area.
    pub fn render(&self, out: &mut [u8]) {
        if !self.backlight {
            for pixel in out.chunks_exact_mut(4) {
                pixel.copy_from_slice(&[0, 0, 0, 255]);
            }
            return;
        }
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let v = self.ram[(y + self.first_row) * RAM_W + x];
                let o = (y * WIDTH + x) * 4;
                out[o] = ((v >> 11) as u8) << 3 | (v >> 13) as u8;
                out[o + 1] = (((v >> 5) & 63) as u8) << 2 | ((v >> 9) & 3) as u8;
                out[o + 2] = ((v & 31) as u8) << 3 | ((v >> 2) & 7) as u8;
                out[o + 3] = 255;
            }
        }
    }
}
