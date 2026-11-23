//! USB controller: Synopsys DWC2 (OTG) in device mode, at 0x60080000, interrupt 5, used
//! without its DMA (the firmware moves every word through the FIFOs), plus a simulated PC
//! that enumerates the device, then reads its bulk IN endpoints and feeds its bulk OUT ones.
//!
//! Only what a device driver needs is modelled: reset and enumeration interrupts, the shared
//! receive FIFO with its status words, the per-endpoint transmit FIFOs, transfer sizes and
//! completions. Every access is also logged (REPL `usblog`).
use std::collections::{BTreeMap, VecDeque};

const GAHBCFG: u32 = 0x008;
const GRSTCTL: u32 = 0x010;
const GINTSTS: u32 = 0x014;
const GINTMSK: u32 = 0x018;
const GRXSTSR: u32 = 0x01C;
const GRXSTSP: u32 = 0x020;
const GNPTXSTS: u32 = 0x02C;
const DCTL: u32 = 0x804;
const DSTS: u32 = 0x808;
const DIEPMSK: u32 = 0x810;
const DOEPMSK: u32 = 0x814;
const DAINT: u32 = 0x818;
const DAINTMSK: u32 = 0x81C;
const DIEPEMPMSK: u32 = 0x834;
const DIEPCTL: u32 = 0x900;
const DOEPCTL: u32 = 0xB00;
const EP_STRIDE: u32 = 0x20;
const EP_INT: u32 = 0x08;
const EP_SIZE: u32 = 0x10;
const DTXFSTS: u32 = 0x18;
const FIFO_FIRST: u32 = 0x1000;
const FIFO_STRIDE: u32 = 0x1000;
const ENDPOINTS: usize = 16;

/// GRSTCTL: core soft reset, RX and TX FIFO flushes, IN token queue flush (all clear
/// themselves), AHB idle (always).
const SELF_CLEARING: u32 = 1 << 0 | 1 << 3 | 1 << 4 | 1 << 5;
const AHB_IDLE: u32 = 1 << 31;
/// GAHBCFG: global interrupt enable.
const GLOBAL_INTERRUPTS: u32 = 1 << 0;
/// GINTSTS bits: latched ones are cleared by writing 1, derived ones follow the endpoints.
const RXFLVL: u32 = 1 << 4;
const NPTXFE: u32 = 1 << 5;
const USBSUSP: u32 = 1 << 11;
const USBRST: u32 = 1 << 12;
const ENUMDNE: u32 = 1 << 13;
const IEPINT: u32 = 1 << 18;
const OEPINT: u32 = 1 << 19;
const DERIVED: u32 = RXFLVL | NPTXFE | IEPINT | OEPINT;
/// DCTL: soft disconnect.
const SOFT_DISCONNECT: u32 = 1 << 1;
/// Endpoint control: enable, disable, set NAK, clear NAK, STALL.
const EPENA: u32 = 1 << 31;
const EPDIS: u32 = 1 << 30;
const SNAK: u32 = 1 << 27;
const CNAK: u32 = 1 << 26;
const STALL: u32 = 1 << 21;
/// Endpoint interrupts.
const XFER_COMPLETE: u32 = 1 << 0;
const EP_DISABLED: u32 = 1 << 1;
const SETUP_DONE: u32 = 1 << 3;
const TX_FIFO_EMPTY: u32 = 1 << 7;
/// Receive status: packet kinds.
const OUT_DATA: u32 = 2;
const OUT_COMPLETE: u32 = 3;
const SETUP_COMPLETE: u32 = 4;
const SETUP_DATA: u32 = 6;
/// Free space announced in the transmit FIFOs, in words.
const TX_FIFO_WORDS: u32 = 0x200;
const LOG_LIMIT: usize = 50_000;

/// Simulated PC timing, in seconds. A real PC leaves the bus idle a few ms (the device sees
/// a suspend) before its reset: the stock firmware waits for both to say « a PC is there ».
const SUSPEND_AFTER: f64 = 0.05;
const RESET_AFTER: f64 = 0.10;
const ENUM_AFTER: f64 = 0.01;
const FIRST_REQUEST_AFTER: f64 = 0.05;
const REQUEST_GAP: f64 = 0.002;
const REQUEST_TIMEOUT: f64 = 1.0;

const GET_DESCRIPTOR: u8 = 6;
const SET_ADDRESS: u8 = 5;
const SET_CONFIGURATION: u8 = 9;
const DEVICE: u8 = 1;
const CONFIGURATION: u8 = 2;
const STRING: u8 = 3;
const ENDPOINT: u8 = 5;
const INTERFACE: u8 = 4;
const CLASS_CDC: u8 = 2;
const CLASS_CDC_DATA: u8 = 0x0A;
const CLASS_STORAGE: u8 = 0x08;
const SET_LINE_CODING: u8 = 0x20;
const SET_CONTROL_LINE_STATE: u8 = 0x22;
const ADDRESS: u16 = 5;

struct RxEntry {
    status: u32,
    data: Vec<u8>,
}

#[derive(Clone)]
struct Request {
    setup: [u8; 8],
    /// Data sent by the PC in the data stage (OUT requests).
    out: Vec<u8>,
    name: String,
}

impl Request {
    fn new(setup: [u8; 8], name: &str) -> Request {
        Request { setup, out: Vec::new(), name: name.into() }
    }
    fn length(&self) -> usize {
        u16::from_le_bytes([self.setup[6], self.setup[7]]) as usize
    }
    fn device_to_host(&self) -> bool {
        self.setup[0] & 0x80 != 0
    }
}

fn get_descriptor(kind: u8, index: u8, length: u16, name: &str) -> Request {
    let l = length.to_le_bytes();
    let language = if kind == STRING && index != 0 { [0x09, 0x04] } else { [0, 0] };
    Request::new([0x80, GET_DESCRIPTOR, index, kind, language[0], language[1], l[0], l[1]], name)
}

#[derive(PartialEq, Clone, Copy, Debug)]
enum Stage {
    DataIn,
    DataOut,
    StatusIn,
    StatusOut,
}

/// What the simulated PC is doing.
enum Host {
    Unplugged,
    Connected { since: f64, suspended: bool },
    Reset { at: f64 },
    Requests { next_at: f64 },
    Running { request: Request, stage: Stage, received: Vec<u8>, started: f64, sent_out: bool },
    Configured,
}

pub struct Otg {
    regs: BTreeMap<u32, u32>,
    gintsts: u32,
    in_int: [u32; ENDPOINTS],
    out_int: [u32; ENDPOINTS],
    rx: VecDeque<RxEntry>,
    /// Entry whose status word was popped, being read from the FIFO.
    reading: Option<(Vec<u8>, usize)>,
    tx: [Vec<u8>; ENDPOINTS],
    host: Host,
    queue: VecDeque<Request>,
    /// Bulk endpoints found in the configuration descriptor (CDC data interface).
    bulk_in: Option<usize>,
    bulk_out: Option<usize>,
    /// Bulk endpoints of a mass storage interface (class 08), if any.
    storage_in: Option<usize>,
    storage_out: Option<usize>,
    /// Bytes the PC received on each IN endpoint after configuration, and waiting OUT data.
    pub received: [Vec<u8>; ENDPOINTS],
    pending_out: [VecDeque<Vec<u8>>; ENDPOINTS],
    /// A packet already went to this OUT endpoint since the firmware last enabled it: the
    /// controller takes one transfer per enable, not one per tick.
    out_used: [bool; ENDPOINTS],
    /// (write?, offset, value, seconds) for each access, up to `LOG_LIMIT`.
    pub log: Vec<(bool, u32, u32, f64, u32)>,
    /// What the simulated PC saw, one line per event.
    pub host_log: Vec<String>,
    pub now: f64,
    /// Instruction that made the current access, for the log.
    pub pc: u32,
}

impl Default for Otg {
    fn default() -> Otg {
        Otg {
            regs: BTreeMap::new(),
            gintsts: 0,
            in_int: [0; ENDPOINTS],
            out_int: [0; ENDPOINTS],
            rx: VecDeque::new(),
            reading: None,
            tx: Default::default(),
            host: Host::Unplugged,
            queue: VecDeque::new(),
            bulk_in: None,
            bulk_out: None,
            storage_in: None,
            storage_out: None,
            received: Default::default(),
            pending_out: Default::default(),
            out_used: [false; ENDPOINTS],
            log: Vec::new(),
            host_log: Vec::new(),
            now: 0.0,
            pc: 0,
        }
    }
}

fn ep_of(off: u32, base: u32) -> Option<(usize, u32)> {
    if off < base || off >= base + EP_STRIDE * ENDPOINTS as u32 {
        return None;
    }
    Some((((off - base) / EP_STRIDE) as usize, (off - base) % EP_STRIDE))
}

impl Otg {
    fn reg(&self, off: u32) -> u32 {
        self.regs.get(&off).copied().unwrap_or(0)
    }

    fn note(&mut self, write: bool, off: u32, v: u32) {
        if self.log.len() < LOG_LIMIT {
            self.log.push((write, off, v, self.now, self.pc));
        }
    }

    fn say(&mut self, text: String) {
        self.host_log.push(format!("{:9.4} {text}", self.now));
    }

    fn daint(&self) -> u32 {
        let in_mask = self.reg(DIEPMSK);
        let out_mask = self.reg(DOEPMSK);
        let empty_mask = self.reg(DIEPEMPMSK);
        let mut bits = 0;
        for n in 0..ENDPOINTS {
            let empty = if empty_mask >> n & 1 != 0 { TX_FIFO_EMPTY } else { 0 };
            if self.in_int[n] & (in_mask | empty) != 0 {
                bits |= 1 << n;
            }
            if self.out_int[n] & out_mask != 0 {
                bits |= 1 << (16 + n);
            }
        }
        bits
    }

    fn gintsts(&self) -> u32 {
        let daint = self.daint() & self.reg(DAINTMSK);
        let mut v = self.gintsts | NPTXFE;
        if !self.rx.is_empty() {
            v |= RXFLVL;
        }
        if daint & 0xFFFF != 0 {
            v |= IEPINT;
        }
        if daint >> 16 != 0 {
            v |= OEPINT;
        }
        v
    }

    /// Level of interrupt line 5.
    pub fn irq_active(&self) -> bool {
        self.reg(GAHBCFG) & GLOBAL_INTERRUPTS != 0 && self.gintsts() & self.reg(GINTMSK) != 0
    }

    pub fn read(&mut self, off: u32) -> u32 {
        let v = match off {
            GRSTCTL => AHB_IDLE,
            GINTSTS => self.gintsts(),
            GRXSTSR => self.rx.front().map_or(0, |e| e.status),
            GRXSTSP => self.pop_status(),
            GNPTXSTS => 0x0008_0000 | TX_FIFO_WORDS,
            DSTS => 0, // high speed, frame 0
            DAINT => self.daint(),
            o if o >= FIFO_FIRST => self.pop_word(),
            o => match (ep_of(o, DIEPCTL), ep_of(o, DOEPCTL)) {
                (Some((n, EP_INT)), _) => self.in_int[n],
                (Some((n, DTXFSTS)), _) => {
                    let used = (self.tx[n].len() as u32).div_ceil(4);
                    TX_FIFO_WORDS.saturating_sub(used)
                }
                (_, Some((n, EP_INT))) => self.out_int[n],
                _ => self.reg(o),
            },
        };
        self.note(false, off, v);
        v
    }

    pub fn write(&mut self, off: u32, v: u32) {
        self.note(true, off, v);
        match off {
            GRSTCTL => {
                if v & 1 << 4 != 0 {
                    self.rx.clear();
                    self.reading = None;
                }
                if v & 1 << 5 != 0 {
                    let which = (v >> 6 & 0x1F) as usize;
                    for n in 0..ENDPOINTS {
                        if which == 0x10 || which == n {
                            self.tx[n].clear();
                        }
                    }
                }
                self.regs.insert(off, v & !SELF_CLEARING);
            }
            GINTSTS => self.gintsts &= !(v & !DERIVED),
            o if o >= FIFO_FIRST => {
                let n = ((o - FIFO_FIRST) / FIFO_STRIDE) as usize;
                if n < ENDPOINTS {
                    self.tx[n].extend_from_slice(&v.to_le_bytes());
                    self.in_int[n] &= !TX_FIFO_EMPTY;
                    self.send_in(n);
                }
            }
            o => match (ep_of(o, DIEPCTL), ep_of(o, DOEPCTL)) {
                (Some((n, EP_INT)), _) => self.in_int[n] &= !v,
                (_, Some((n, EP_INT))) => self.out_int[n] &= !v,
                (Some((n, 0)), _) => {
                    let mut c = v & !(CNAK | SNAK | EPDIS);
                    if v & EPDIS != 0 {
                        c &= !EPENA;
                        self.in_int[n] |= EP_DISABLED;
                    }
                    self.regs.insert(o, c);
                    if c & EPENA != 0 {
                        self.send_in(n);
                    }
                }
                (_, Some((n, 0))) => {
                    if v & EPENA != 0 {
                        self.out_used[n] = false;
                    }
                    let mut c = v & !(CNAK | SNAK | EPDIS);
                    if v & EPDIS != 0 {
                        c &= !EPENA;
                        self.out_int[n] |= EP_DISABLED;
                    }
                    self.regs.insert(o, c);
                }
                _ => {
                    self.regs.insert(o, v);
                }
            },
        }
    }

    fn pop_status(&mut self) -> u32 {
        let Some(entry) = self.rx.pop_front() else { return 0 };
        let ep = (entry.status & 0xF) as usize;
        match entry.status >> 17 & 0xF {
            SETUP_COMPLETE => self.out_int[ep] |= SETUP_DONE,
            OUT_COMPLETE => {
                self.out_int[ep] |= XFER_COMPLETE;
                let c = self.reg(DOEPCTL + EP_STRIDE * ep as u32);
                self.regs.insert(DOEPCTL + EP_STRIDE * ep as u32, c & !EPENA);
                if ep == 0 {
                    self.out_taken();
                }
            }
            OUT_DATA => {
                // The transfer size counts down as packets arrive.
                let size_reg = DOEPCTL + EP_STRIDE * ep as u32 + EP_SIZE;
                let size = self.reg(size_reg);
                let (bytes_mask, packets_shift) = if ep == 0 { (0x7F, 19) } else { (0x7_FFFF, 19) };
                let bytes = (size & bytes_mask).saturating_sub(entry.data.len() as u32);
                let packets = (size >> packets_shift & 0x3FF).saturating_sub(1);
                self.regs.insert(size_reg, (size & !bytes_mask & !(0x3FF << packets_shift)) | bytes | packets << packets_shift);
            }
            _ => {}
        }
        self.reading = Some((entry.data, 0));
        entry.status
    }

    fn pop_word(&mut self) -> u32 {
        let Some((data, at)) = &mut self.reading else { return 0 };
        let mut word = [0u8; 4];
        for (i, b) in word.iter_mut().enumerate() {
            *b = data.get(*at + i).copied().unwrap_or(0);
        }
        *at += 4;
        u32::from_le_bytes(word)
    }

    fn max_packet(&self, n: usize) -> usize {
        let c = self.reg(DIEPCTL + EP_STRIDE * n as u32);
        if n == 0 {
            [64, 32, 16, 8][(c & 3) as usize]
        } else {
            ((c & 0x7FF) as usize).max(1)
        }
    }

    /// The PC takes the packets of an enabled IN endpoint as soon as they are in its FIFO.
    fn send_in(&mut self, n: usize) {
        let ctl_reg = DIEPCTL + EP_STRIDE * n as u32;
        let size_reg = ctl_reg + EP_SIZE;
        loop {
            let ctl = self.reg(ctl_reg);
            if ctl & EPENA == 0 || !self.host_takes_in(n) {
                return;
            }
            if ctl & STALL != 0 {
                self.host_stalled(n);
                return;
            }
            let size = self.reg(size_reg);
            let (bytes_mask, packets_mask) = if n == 0 { (0x7F, 0x3) } else { (0x7_FFFF, 0x3FF) };
            let left = (size & bytes_mask) as usize;
            let packets = size >> 19 & packets_mask;
            let packet = left.min(self.max_packet(n));
            if packets == 0 || self.tx[n].len() < packet {
                return;
            }
            let data: Vec<u8> = self.tx[n].drain(..packet).collect();
            // Words are padded: the rest of the last word is dropped.
            let pad = (4 - packet % 4) % 4;
            let pad = pad.min(self.tx[n].len());
            self.tx[n].drain(..pad);
            let left = left - packet;
            let packets = packets - 1;
            self.regs.insert(size_reg, (size & !bytes_mask & !(packets_mask << 19)) | left as u32 | packets << 19);
            if self.tx[n].is_empty() {
                self.in_int[n] |= TX_FIFO_EMPTY;
            }
            if packets == 0 {
                self.regs.insert(ctl_reg, self.reg(ctl_reg) & !EPENA);
                self.in_int[n] |= XFER_COMPLETE;
            }
            self.host_got_in(n, data);
            if packets == 0 {
                return;
            }
        }
    }

    // ---- The simulated PC ----

    /// Plug or unplug the cable, and advance the PC. Call often.
    pub fn tick(&mut self, now: f64, cable: bool) {
        self.now = now;
        let connected = cable && self.reg(DCTL) & SOFT_DISCONNECT == 0 && self.reg(GAHBCFG) != 0;
        if !connected {
            if !matches!(self.host, Host::Unplugged) {
                self.say("PC: déconnecté".into());
            }
            self.host = Host::Unplugged;
            return;
        }
        match &mut self.host {
            Host::Unplugged => {
                self.host = Host::Connected { since: now, suspended: false };
                self.say("PC: le périphérique se connecte".into());
            }
            Host::Connected { since, suspended } if !*suspended && now - *since > SUSPEND_AFTER => {
                *suspended = true;
                self.gintsts |= USBSUSP;
                self.say("PC: bus au repos (suspend)".into());
            }
            Host::Connected { since, .. } if now - *since > RESET_AFTER => {
                self.gintsts |= USBRST;
                self.rx.clear();
                self.host = Host::Reset { at: now };
                self.say("PC: reset USB".into());
            }
            Host::Reset { at } if now - *at > ENUM_AFTER => {
                self.gintsts |= ENUMDNE;
                self.say("PC: fin d'énumération de vitesse (high speed)".into());
                self.queue = VecDeque::from(vec![
                    get_descriptor(DEVICE, 0, 64, "GET_DESCRIPTOR appareil (64)"),
                    Request::new([0x00, SET_ADDRESS, ADDRESS as u8, 0, 0, 0, 0, 0], "SET_ADDRESS 5"),
                    get_descriptor(DEVICE, 0, 18, "GET_DESCRIPTOR appareil"),
                    get_descriptor(CONFIGURATION, 0, 9, "GET_DESCRIPTOR configuration (9)"),
                ]);
                self.host = Host::Requests { next_at: now + FIRST_REQUEST_AFTER };
            }
            Host::Requests { next_at } if now >= *next_at => match self.queue.pop_front() {
                Some(request) => self.start(request),
                None => {
                    self.say("PC: configuré".into());
                    self.host = Host::Configured;
                }
            },
            Host::Running { started, request, .. } if now - *started > REQUEST_TIMEOUT => {
                let name = request.name.clone();
                self.say(format!("PC: {name} : pas de réponse"));
                self.host = Host::Requests { next_at: now + REQUEST_GAP };
            }
            Host::Running { .. } => self.advance_request(),
            Host::Configured => {
                for ep in [self.bulk_out, self.storage_out].into_iter().flatten() {
                    let ctl = self.reg(DOEPCTL + EP_STRIDE * ep as u32);
                    if ctl & EPENA != 0 && !self.out_used[ep] {
                        if let Some(data) = self.pending_out[ep].pop_front() {
                            self.out_used[ep] = true;
                            self.push_out(ep, data);
                        }
                    }
                }
                for ep in [self.bulk_in, self.storage_in].into_iter().flatten() {
                    self.send_in(ep);
                }
            }
            _ => {}
        }
    }

    fn start(&mut self, request: Request) {
        self.say(format!("PC: {} [{}]", request.name, hex(&request.setup)));
        self.rx.push_back(RxEntry { status: SETUP_DATA << 17 | 8 << 4, data: request.setup.to_vec() });
        self.rx.push_back(RxEntry { status: SETUP_COMPLETE << 17, data: Vec::new() });
        let stage = if request.length() == 0 {
            Stage::StatusIn
        } else if request.device_to_host() {
            Stage::DataIn
        } else {
            Stage::DataOut
        };
        self.host = Host::Running { request, stage, received: Vec::new(), started: self.now, sent_out: false };
    }

    /// OUT stages need the firmware to arm endpoint 0 first.
    fn advance_request(&mut self) {
        let armed = self.reg(DOEPCTL) & EPENA != 0;
        // A reply the firmware queued before the PC reached that stage goes now.
        if let Host::Running { stage: Stage::DataIn | Stage::StatusIn, .. } = &self.host {
            self.send_in(0);
            return;
        }
        let Host::Running { request, stage, sent_out, .. } = &mut self.host else { return };
        if *sent_out || !armed {
            return;
        }
        match *stage {
            Stage::DataOut => {
                let data = request.out.clone();
                *sent_out = true;
                self.push_out(0, data);
            }
            Stage::StatusOut => {
                *sent_out = true;
                self.push_out(0, Vec::new());
            }
            _ => {}
        }
    }

    fn push_out(&mut self, ep: usize, data: Vec<u8>) {
        let len = data.len() as u32;
        self.rx.push_back(RxEntry { status: OUT_DATA << 17 | len << 4 | ep as u32, data });
        self.rx.push_back(RxEntry { status: OUT_COMPLETE << 17 | ep as u32, data: Vec::new() });
    }

    fn host_takes_in(&self, n: usize) -> bool {
        match &self.host {
            Host::Running { stage, .. } if n == 0 => matches!(stage, Stage::DataIn | Stage::StatusIn),
            Host::Configured => Some(n) == self.bulk_in || Some(n) == self.storage_in || n == 0,
            _ => false,
        }
    }

    fn host_stalled(&mut self, n: usize) {
        if let Host::Running { request, .. } = &self.host {
            let name = request.name.clone();
            self.say(format!("PC: {name} : STALL (point {n})"));
            self.host = Host::Requests { next_at: self.now + REQUEST_GAP };
        }
    }

    fn host_got_in(&mut self, n: usize, data: Vec<u8>) {
        if n != 0 {
            self.received[n].extend_from_slice(&data);
            return;
        }
        let now = self.now;
        let Host::Running { request, stage, received, sent_out, .. } = &mut self.host else { return };
        match *stage {
            Stage::DataIn => {
                received.extend_from_slice(&data);
                if data.len() < 64 || received.len() >= request.length() {
                    *stage = Stage::StatusOut;
                    *sent_out = false;
                }
            }
            Stage::StatusIn => {
                let (request, received) = (request.clone(), received.clone());
                self.host = Host::Requests { next_at: now + REQUEST_GAP };
                self.finish(request, received);
            }
            _ => {}
        }
    }

    /// The firmware took an OUT packet of endpoint 0: a data stage or the final status.
    fn out_taken(&mut self) {
        let now = self.now;
        let Host::Running { request, stage, received, sent_out, .. } = &mut self.host else { return };
        if !*sent_out {
            return;
        }
        match *stage {
            Stage::DataOut => {
                *stage = Stage::StatusIn;
                *sent_out = false;
            }
            Stage::StatusOut => {
                let (request, received) = (request.clone(), received.clone());
                self.host = Host::Requests { next_at: now + REQUEST_GAP };
                self.finish(request, received);
            }
            _ => {}
        }
    }

    /// A control request went through: note it, and plan what follows.
    fn finish(&mut self, request: Request, received: Vec<u8>) {
        let shown = if received.is_empty() { String::new() } else { format!(" -> {} octets : {}", received.len(), hex(&received)) };
        self.say(format!("PC: {} ok{shown}", request.name));
        let kind = request.setup[3];
        if request.setup[1] != GET_DESCRIPTOR {
            return;
        }
        match kind {
            DEVICE if received.len() >= 18 && request.length() == 18 => {
                for (index, name) in [(received[14], "fabricant"), (received[15], "produit"), (received[16], "numéro de série")] {
                    if index != 0 {
                        self.queue.push_back(get_descriptor(STRING, index, 255, &format!("GET_DESCRIPTOR texte {index} ({name})")));
                    }
                }
            }
            CONFIGURATION if received.len() >= 4 && request.length() == 9 => {
                let total = u16::from_le_bytes([received[2], received[3]]);
                self.queue.push_front(get_descriptor(CONFIGURATION, 0, total, "GET_DESCRIPTOR configuration"));
            }
            CONFIGURATION => self.read_configuration(&received),
            STRING if request.setup[2] != 0 => {
                let text: String = char::decode_utf16(received.get(2..).unwrap_or(&[]).chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])))
                    .map(|c| c.unwrap_or('?'))
                    .collect();
                self.say(format!("PC:   texte « {text} »"));
            }
            _ => {}
        }
    }

    /// Finds the CDC data endpoints, then configures the device.
    fn read_configuration(&mut self, bytes: &[u8]) {
        let value = bytes.get(5).copied().unwrap_or(1);
        let mut at = 0;
        let mut class = 0;
        let mut control_interface = None;
        while at + 2 <= bytes.len() && bytes[at] >= 2 {
            let d = &bytes[at..(at + bytes[at] as usize).min(bytes.len())];
            match d[1] {
                INTERFACE if d.len() >= 6 => {
                    class = d[5];
                    self.say(format!("PC:   interface {} classe {:02x}", d[2], class));
                    if class == CLASS_CDC {
                        control_interface = Some(d[2]);
                    }
                }
                ENDPOINT if d.len() >= 6 => {
                    let address = d[2];
                    let n = (address & 0xF) as usize;
                    let size = u16::from_le_bytes([d[4], d[5]]);
                    self.say(format!("PC:   point {} {} type {} taille {}", n, if address & 0x80 != 0 { "IN" } else { "OUT" }, d[3] & 3, size));
                    if class == CLASS_CDC_DATA && d[3] & 3 == 2 {
                        if address & 0x80 != 0 {
                            self.bulk_in = Some(n);
                        } else {
                            self.bulk_out = Some(n);
                        }
                    }
                    if class == CLASS_STORAGE && d[3] & 3 == 2 {
                        if address & 0x80 != 0 {
                            self.storage_in = Some(n);
                        } else {
                            self.storage_out = Some(n);
                        }
                    }
                }
                _ => {}
            }
            at += bytes[at] as usize;
        }
        self.queue.push_back(Request::new([0x00, SET_CONFIGURATION, value, 0, 0, 0, 0, 0], "SET_CONFIGURATION"));
        if let Some(interface) = control_interface {
            let mut line = Request::new([0x21, SET_LINE_CODING, 0, 0, interface, 0, 7, 0], "SET_LINE_CODING 115200 8N1");
            line.out = vec![0x00, 0xC2, 0x01, 0x00, 0, 0, 8];
            self.queue.push_back(line);
            self.queue.push_back(Request::new([0x21, SET_CONTROL_LINE_STATE, 3, 0, interface, 0, 0, 0], "SET_CONTROL_LINE_STATE DTR RTS"));
        }
    }

    /// Data typed on the PC side, for the bulk OUT endpoint.
    pub fn send_to_device(&mut self, data: &[u8]) {
        if let Some(ep) = self.bulk_out {
            self.pending_out[ep].push_back(data.to_vec());
        }
    }

    /// Bytes for the mass storage bulk OUT endpoint (a CBW, or data), one packet per 512 bytes.
    pub fn send_to_storage(&mut self, data: &[u8]) {
        if let Some(ep) = self.storage_out {
            for chunk in data.chunks(512) {
                self.pending_out[ep].push_back(chunk.to_vec());
            }
        }
    }

    /// Everything the PC received on the mass storage bulk IN endpoint, since the last call.
    pub fn take_storage(&mut self) -> Vec<u8> {
        self.storage_in.map(|ep| std::mem::take(&mut self.received[ep])).unwrap_or_default()
    }

    /// Everything the PC received on the bulk IN endpoint, since the last call.
    pub fn take_serial(&mut self) -> Vec<u8> {
        self.bulk_in.map(|ep| std::mem::take(&mut self.received[ep])).unwrap_or_default()
    }

    /// The access log as text, consecutive identical accesses folded into one line.
    pub fn log_text(&self) -> String {
        let mut out = String::new();
        let mut i = 0;
        while i < self.log.len() {
            let (write, off, v, t, pc) = self.log[i];
            let mut n = 1;
            while i + n < self.log.len() && self.log[i + n].0 == write && self.log[i + n].1 == off && self.log[i + n].2 == v {
                n += 1;
            }
            let repeat = if n > 1 { format!(" x{n}") } else { String::new() };
            out += &format!("{t:9.4} {pc:08x} {} {off:04x} = {v:08x}{repeat}\n", if write { 'W' } else { 'R' });
            i += n;
        }
        out
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ")
}
