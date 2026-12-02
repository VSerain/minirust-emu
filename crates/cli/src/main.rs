//! Headless runner used to bring the firmware up.
use minirust_emu_core::machine::Machine;
use minirust_emu_core::soc::Variant;
use minirust_emu_core::vfat::{FileSource, VolumeBuilder};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Serves file contents straight from a host folder.
struct HostFiles(Vec<PathBuf>);

impl FileSource for HostFiles {
    fn read(&mut self, file: u32, offset: u64, out: &mut [u8]) {
        if std::env::var_os("FILELOG").is_some() {
            eprintln!("host read file={file} off={offset:#x} len={:#x}", out.len());
        }
        if let Ok(mut f) = std::fs::File::open(&self.0[file as usize]) {
            let _ = f.seek(SeekFrom::Start(offset));
            let mut n = 0;
            while n < out.len() {
                match f.read(&mut out[n..]) {
                    Ok(0) | Err(_) => break,
                    Ok(k) => n += k,
                }
            }
        }
    }
}

fn scan(root: &Path, dir: &Path, b: &mut VolumeBuilder, files: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            scan(root, &p, b, files);
        } else if let Ok(md) = e.metadata() {
            let rel = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            b.add(&rel, md.len(), files.len() as u32);
            files.push(p);
        }
    }
}

fn folder(dir: &str, label: &str) -> (VolumeBuilder, Box<dyn FileSource>) {
    let mut b = VolumeBuilder::new(label);
    let mut files = Vec::new();
    scan(Path::new(dir), Path::new(dir), &mut b, &mut files);
    (b, Box::new(HostFiles(files)))
}

const CAPTURE_STEP: u64 = 500;
const CAPTURE_BUDGET: u64 = 750_000_000;

/// Scripted control over stdin, one command per line, for the explorer.
/// Answers each command with a line starting `ok` so callers can stay in step.
fn repl(m: &mut Machine) {
    use std::io::{BufRead, Write};
    m.soc.record = true;
    m.soc.emmc.trace_on = true;
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let (mut i2c_seen, mut mail_seen, mut uart_seen, mut mmc_seen) = (0, 0, 0, 0);
    for line in stdin.lock().lines().map_while(Result::ok) {
        let f: Vec<&str> = line.split_whitespace().collect();
        let mut note = String::new();
        match f.first().copied() {
            Some("run") => {
                m.run(f[1].parse().unwrap());
            }
            // wait SECONDS: run for that much emulated time, whatever the clock and the sleeps.
            Some("wait") => run_for(m, f[1].parse().unwrap()),
            // hold KEY SECONDS: press a key for that much emulated time, then release it.
            Some("hold") => {
                let k = minirust_emu_core::machine::Key::from_index(f[1].parse().unwrap()).unwrap();
                m.set_key(k, true);
                run_for(m, f[2].parse().unwrap());
                m.set_key(k, false);
            }
            // pc: where core 0 is, and whether it sleeps.
            // pcsample SECONDS FILE: where core 0 runs, sampled every 2000 cycles, as
            // « address count » lines (map them to functions with nm).
            Some("pcsample") => {
                let seconds: f64 = f[1].parse().unwrap();
                let end = m.soc.seconds + seconds;
                let mut counts: std::collections::BTreeMap<u32, u64> = Default::default();
                while m.soc.seconds < end {
                    m.run(2000);
                    *counts.entry(m.cpu0.r[15]).or_default() += 1;
                }
                let o: String = counts.iter().map(|(pc, n)| format!("{pc:08x} {n}\n")).collect();
                std::fs::write(f[2], o).unwrap();
            }
            Some("pc") => note = format!(" {:08x} {:?}", m.cpu0.r[15], m.cpu0.halt),
            // minsp STEPS: step core 0 and report the lowest stack pointer, with the call
            // chain at that moment (return addresses found on the stack, for addr2line).
            Some("minsp") => {
                let limit: u64 = f[1].parse().unwrap();
                let (mut low, mut at, mut words) = (u32::MAX, 0, Vec::new());
                for _ in 0..limit {
                    let sp = m.cpu0.r[13];
                    if sp < low && sp > 0x0300_0000 {
                        low = sp;
                        at = m.cpu0.r[15];
                        words = (0..1200).map(|i| m.soc.peek32(sp + 4 * i)).filter(|w| (0x0305_0001..0x0307_8000).contains(w) && w & 1 == 1).collect();
                    }
                    m.run(1);
                }
                note = format!(" low {low:08x} pc {at:08x} chain {}", words.iter().map(|w| format!("{w:08x}")).collect::<Vec<_>>().join(" "));
            }
            // catch STEPS: step core 0 until its PC leaves the firmware (below 0x01000000),
            // then print the last states (pc lr sp exception primask) leading there.
            Some("catch") => {
                let limit: u64 = f[1].parse().unwrap();
                let mut last: std::collections::VecDeque<String> = Default::default();
                let mut caught = false;
                for _ in 0..limit {
                    let state = format!("{:08x} lr {:08x} sp {:08x} exc {} pm {} r0 {:08x} r1 {:08x} r2 {:08x} r3 {:08x}",
                        m.cpu0.r[15], m.cpu0.r[14], m.cpu0.r[13], m.cpu0.exc, m.cpu0.primask, m.cpu0.r[0], m.cpu0.r[1], m.cpu0.r[2], m.cpu0.r[3]);
                    if last.back() != Some(&state) {
                        last.push_back(state);
                        if last.len() > 400 { last.pop_front(); }
                    }
                    if m.cpu0.r[15] < 0x0100_0000 { caught = true; break; }
                    m.run(1);
                }
                note = format!(" caught={caught}\n{}", last.iter().cloned().collect::<Vec<_>>().join("\n"));
            }
            // usage: cumulated counters since power on, as JSON (see tools/perfdiff.py).
            Some("usage") => note = format!(" {}", usage_json(&m)),
            Some("press") => {
                let k = minirust_emu_core::machine::Key::from_index(f[1].parse().unwrap()).unwrap();
                m.set_key(k, true);
                m.run(f.get(2).map_or(30_000_000, |s| s.parse().unwrap()));
                m.set_key(k, false);
            }
            Some("shot") => {
                let mut px = vec![0u8; 320 * 170 * 4];
                m.soc.panel.render(&mut px);
                let mut o = b"P6\n320 170\n255\n".to_vec();
                for c in px.chunks(4) {
                    o.extend_from_slice(&c[..3]);
                }
                std::fs::write(f[1], o).unwrap();
            }
            Some("trace") => {
                let mut o = String::from("{\"access\":[");
                for ((core, a, pc), (r, w, v)) in &m.soc.access {
                    o += &format!("[{core},{a},{pc},{r},{w},{v}],");
                }
                m.soc.access.clear();
                if o.ends_with(',') { o.pop(); }
                o += "],\"i2c\":[";
                for (a, map, v) in &m.soc.i2c0.log[i2c_seen..] {
                    o += &format!("[{a},{map},{v}],");
                }
                i2c_seen = m.soc.i2c0.log.len();
                if o.ends_with(',') { o.pop(); }
                o += "],\"mail\":[";
                for (d, n, c, v) in &m.soc.mailbox.log[mail_seen..] {
                    o += &format!("[{d},{n},{c},{v}],");
                }
                mail_seen = m.soc.mailbox.log.len();
                if o.ends_with(',') { o.pop(); }
                o += "],\"mmc\":[";
                let tr = &m.soc.emmc.trace;
                for l in tr.iter().skip(mmc_seen) {
                    o += &format!("\"{l}\",");
                }
                mmc_seen = tr.len();
                if o.ends_with(',') { o.pop(); }
                let u = String::from_utf8_lossy(&m.soc.uart_out[uart_seen..]).replace(['\\', '"', '\n', '\r'], " ");
                uart_seen = m.soc.uart_out.len();
                let bt: Vec<String> = m.soc.bluetooth.log.iter().map(|f| format!("{}{}", if f.to_module { ">" } else { "<" }, f.text())).collect();
                m.soc.bluetooth.log.clear();
                o += &format!("],\"bt\":\"{}\"", bt.join(" "));
                o += &format!(",\"uart\":\"{u}\",\"pc\":{},\"pc1\":{},\"halt\":\"{:?}\",\"hz\":{},\"seconds\":{:.3},\"off\":{},\"fault\":\"{}\"}}\n",
                    m.cpu0.r[15], m.cpu1.r[15], m.cpu0.halt, m.soc.cpu_hz, m.soc.seconds, m.soc.power_off_at.is_some(),
                    m.cpu0.last_fault.clone().unwrap_or_default());
                std::fs::write(f[1], o).unwrap();
            }
            // capture FILE COUNT: log inter-core messages with the memory they point at.
            Some("capture") => {
                let mut o = String::new();
                let mut left: usize = f[2].parse().unwrap();
                let mut seen = 0;
                let mut budget = CAPTURE_BUDGET;
                while left > 0 && budget > 0 {
                    m.run(CAPTURE_STEP);
                    budget -= CAPTURE_STEP;
                    for (index, &(dir, channel, command, data)) in m.soc.mailbox.log.iter().enumerate().skip(seen) {
                        o += &format!("{} ch{channel} cmd{command} {data:08x}:", if dir == 0 { "A>B" } else { "B>A" });
                        for word in m.soc.mail_snapshots[index] {
                            o += &format!(" {word:08x}");
                        }
                        if channel == 1 && dir == 1 && command == 5 {
                            let pcm = m.soc.peek32(data + 0x1C);
                            o += " pcm:";
                            for word in 8..16 {
                                o += &format!(" {:08x}", m.soc.peek32(pcm + word * 4));
                            }
                        }
                        o.push('\n');
                        left = left.saturating_sub(1);
                    }
                    seen = m.soc.mailbox.log.len();
                }
                std::fs::write(f[1], o).unwrap();
            }
            // audio FILE: save what the DACs received so far as raw 16-bit stereo.
            Some("audio") => {
                let pcm: Vec<u8> = m.soc.audio.iter().flat_map(|v| v.to_le_bytes()).collect();
                std::fs::write(f[1], pcm).unwrap();
            }
            // key INDEX 0|1: hold or release a key without running.
            Some("key") => {
                let k = minirust_emu_core::machine::Key::from_index(f[1].parse().unwrap()).unwrap();
                m.set_key(k, f[2] == "1");
            }
            // dump ADDRESS BYTES FILE: save memory to a file.
            Some("dump") => {
                let start = u32::from_str_radix(f[1].trim_start_matches("0x"), 16).unwrap();
                let words: Vec<u8> = (0..f[2].parse::<u32>().unwrap() / 4).flat_map(|w| m.soc.peek32(start + w * 4).to_le_bytes()).collect();
                std::fs::write(f[3], words).unwrap();
            }
            // peek ADDRESS WORDS: print memory, in hexadecimal.
            Some("peek") => {
                let start = u32::from_str_radix(f[1].trim_start_matches("0x"), 16).unwrap();
                for word in 0..f[2].parse::<u32>().unwrap() {
                    note += &format!(" {:08x}", m.soc.peek32(start + word * 4));
                }
            }
            // mmio 0|1: log every register access, in order; mmlog FILE writes the log.
            Some("mmio") => {
                m.soc.trace_mmio = f[1] == "1";
                m.soc.trace_reads = false;
            }
            Some("mmlog") => {
                std::fs::write(f[1], m.soc.log.join("\n")).unwrap();
                m.soc.log.clear();
            }
            // battery RAW: set the battery ADC reading, in 0..1023.
            Some("battery") => m.soc.adc_battery = f[1].parse().unwrap(),
            // gpio PORT PIN 0|1: drive an input pin.
            Some("gpio") => {
                let (port, pin): (usize, u32) = (f[1].parse().unwrap(), f[2].parse().unwrap());
                if f[3] == "1" {
                    m.soc.gpio[port].input |= 1 << pin;
                } else {
                    m.soc.gpio[port].input &= !(1 << pin);
                }
            }
            // sdin DIR: insert a microSD card holding that folder, while running.
            Some("sdin") => {
                let (b, src) = folder(f[1], "SD");
                m.soc.insert_sd(4 * 1024 * 1024 * 2, b, src);
            }
            // sdraw FILE: insert a microSD card holding a raw disk image (exFAT, FAT16...).
            Some("sdraw") => {
                let bytes = std::fs::read(f[1]).unwrap();
                let mut disk = minirust_emu_core::disk::Disk::blank((bytes.len() / 512) as u32);
                for (lba, sector) in bytes.chunks_exact(512).enumerate() {
                    if sector.iter().any(|b| *b != 0) {
                        disk.write(lba as u32, sector);
                    }
                }
                disk.writes = 0;
                m.soc.insert_sd_disk(disk);
            }
            // watch LO HI: count RAM writes in [LO, HI) per core; watched prints the counts.
            Some("watch") => {
                let hex = |t: &str| u32::from_str_radix(t.trim_start_matches("0x"), 16).unwrap();
                m.soc.watch = (hex(f[1]), hex(f[2]));
                m.soc.watch_hits = [(0, u32::MAX, 0); 2];
            }
            Some("watched") => {
                for (core, (count, lo, hi)) in m.soc.watch_hits.iter().enumerate() {
                    note += &format!(" core{core}: {count} writes {lo:08x}..{hi:08x}");
                }
            }
            // nvic: interrupts enabled on core 0.
            Some("nvic") => {
                let e = m.cpu0.enabled;
                // Indexed by exception number: IRQ n is bit n + 16.
                let on: Vec<String> = (16..128).filter(|n| e[n / 32] >> (n % 32) & 1 != 0).map(|n| (n - 16).to_string()).collect();
                note = format!(" {}", on.join(","));
            }
            // usblog FILE: every access to the USB controller so far.
            Some("usblog") => std::fs::write(f[1], m.soc.otg.log_text()).unwrap(),
            // serial FILE: append what the PC received on the USB serial port since last time.
            Some("serial") => {
                use std::io::Write;
                let bytes = m.soc.otg.take_serial();
                note = format!(" {} octets", bytes.len());
                std::fs::OpenOptions::new().create(true).append(true).open(f[1]).unwrap().write_all(&bytes).unwrap();
            }
            // type TEXT...: the PC sends this line on the USB serial port.
            Some("type") => {
                let line = format!("{}\n", f[1..].join(" "));
                m.soc.otg.send_to_device(line.as_bytes());
            }
            // sendfile FILE: the PC sends these raw bytes on the USB serial port.
            Some("sendfile") => {
                let bytes = std::fs::read(f[1]).unwrap();
                for chunk in bytes.chunks(512) {
                    m.soc.otg.send_to_device(chunk);
                }
                note = format!(" {} octets", bytes.len());
            }
            // msc HEX: the PC sends these bytes (a CBW, or data) to the mass storage endpoint.
            Some("msc") => {
                let hex: String = f[1..].concat();
                let bytes: Vec<u8> = (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()).collect();
                m.soc.otg.send_to_storage(&bytes);
            }
            // mscget FILE: append, as hex, what the PC received from the mass storage endpoint.
            Some("mscget") => {
                let bytes = m.soc.otg.take_storage();
                note = format!(" {} octets", bytes.len());
                let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
                std::fs::OpenOptions::new().create(true).append(true).open(f[1]).unwrap().write_all(format!("{hex}\n").as_bytes()).unwrap();
            }
            // usbhost FILE: what the simulated PC saw.
            Some("usbhost") => std::fs::write(f[1], m.soc.otg.host_log.join("\n")).unwrap(),
            // sdout: take the microSD card out.
            Some("sdout") => m.soc.eject_sd(),
            // usb 0|1: plug or unplug the USB cable.
            Some("usb") => m.soc.usb_cable = f[1] == "1",
            // bt TEXT: send a frame from the simulated headset.
            Some("bt") => {
                let now = m.soc.cycles;
                m.soc.bluetooth.from_headset(f[1].as_bytes(), now);
            }
            // record 0|1: turn the access diagnostics off, to time what the browser runs.
            Some("record") => m.soc.record = f[1] == "1",
            // stats: instructions executed so far by each core.
            Some("stats") => note = format!(" {} {}", m.cpu0.instret, m.cpu1.instret),
            // save FILE: write the internal memory, to boot again from it with --load-state.
            Some("save") => std::fs::write(f[1], m.soc.emmc.disk.export(0, u32::MAX)).unwrap(),
            // touched FILE: every address outside the RAM read or written so far, with the code
            // that did it; ramuse FILE: for each 4 KB of RAM, whether it holds anything.
            Some("touched") => {
                let mut o = String::new();
                for (a, t) in &m.soc.touched {
                    o += &format!("{a:08x} r={} w={} last={:08x} first_pc={:08x} last_pc={:08x}\n", t.reads, t.writes, t.last_write, t.first_pc, t.last_pc);
                }
                std::fs::write(f[1], o).unwrap();
            }
            // unknown FILE: accesses outside the RAM and every block the stock firmware uses.
            Some("unknown") => {
                let mut o = String::new();
                for ((core, a), (pc, r, w)) in &m.soc.unknown {
                    o += &format!("[{core}] {a:08x} r={r} w={w} first_pc={pc:08x}\n");
                }
                note = format!(" {}", m.soc.unknown.len());
                std::fs::write(f[1], o).unwrap();
            }
            Some("ramuse") => {
                let mut o = String::new();
                for (base, ram) in [(minirust_emu_core::soc::RAM0_BASE, &m.soc.ram0), (minirust_emu_core::soc::RAM1_BASE, &m.soc.ram1)] {
                    for (i, page) in ram.chunks(4096).enumerate() {
                        let used = page.iter().any(|b| *b != 0);
                        o += &format!("{:08x} {}\n", base + i as u32 * 4096, used as u8);
                    }
                }
                std::fs::write(f[1], o).unwrap();
            }
            // warnings: peripherals used in a way the real chip would refuse (see check_hardware).
            Some("warnings") => note = m.soc.warnings.iter().map(|w| format!(" | {w}")).collect(),
            // rtc: print the clock, in seconds since 2000-01-01.
            Some("rtc") => note = format!(" {}", m.soc.i2c1.rtc.as_ref().unwrap().seconds(m.soc.seconds)),
            Some("quit") | None => break,
            Some(other) => note = format!(" unknown {other}"),
        }
        let mut out = stdout.lock();
        writeln!(out, "ok{note}").unwrap();
        out.flush().unwrap();
    }
}

/// Run until `seconds` more of emulated time have passed, or the firmware crashes.
fn run_for(m: &mut Machine, seconds: f64) {
    let end = m.soc.seconds + seconds;
    while m.soc.seconds < end {
        if m.run(100_000) == 0 || m.cpu0.halt == minirust_emu_core::cpu::Halt::Crashed {
            break;
        }
    }
}

/// Cumulated usage counters, for comparing firmwares over the same emulated time.
fn usage_json(m: &Machine) -> String {
    let u = &m.usage;
    let s = &m.soc;
    let resident_kb = |ram: &[u8]| ram.chunks(1024).filter(|c| c.iter().any(|b| *b != 0)).count();
    // Clock gates written open (a set bit stops a clock), over the 8 gate registers.
    let open_clocks: u32 = (0..8).map(|i| s.masked.get(&(0x4018_0080 + 4 * i)).map_or(16, |v| v.count_zeros())).sum();
    format!(
        "{{\"seconds\":{:.4},\"busy0\":{:.4},\"busy1\":{:.4},\"core1_on\":{:.4},\"mhz_seconds\":{:.2},\"busy_mcycles\":{:.2},\"backlight\":{:.4},\"instr0\":{},\"instr1\":{},\"irq\":{},\"reads\":{},\"writes\":{},\"frames\":{},\"dma\":{},\"mail\":{},\"i2c\":{},\"audio\":{},\"ram0_kb\":{},\"ram1_kb\":{},\"open_clocks\":{},\"mhz\":{}}}",
        u.seconds, u.busy0, u.busy1, u.core1_on, u.mhz_seconds, u.busy_mcycles, u.backlight,
        m.cpu0.instret, m.cpu1.instret, m.cpu0.interrupts + m.cpu1.interrupts,
        s.emmc.disk.reads + s.sd.disk.reads, s.emmc.disk.writes + s.sd.disk.writes, s.panel.frames,
        s.dmacs[0].transfers + s.dmacs[1].transfers, s.mailbox.messages, s.i2c0.transfers + s.i2c1.transfers,
        s.audio_samples, resident_kb(&s.ram0), resident_kb(&s.ram1), open_clocks, s.cpu_hz / 1_000_000,
    )
}

/// `YYYY-MM-DDTHH:MM:SS` to seconds since 2000-01-01.
fn parse_date(text: &str) -> Option<i64> {
    let f: Vec<i64> = text.split(|c: char| !c.is_ascii_digit()).filter(|s| !s.is_empty()).map(|s| s.parse().ok()).collect::<Option<_>>()?;
    let [year, month, day, hour, minute, second] = f[..] else { return None };
    Some(minirust_emu_core::rtc::to_seconds(year, month, day, hour, minute, second))
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = args.get(1).expect("usage: minirust-emu IMG [instructions]");
    let n: u64 = args.get(2).map_or(5_000_000, |s| s.parse().unwrap());
    let trace = args.iter().any(|a| a == "--mmio");
    let name = Path::new(path).file_name().map_or(String::new(), |n| n.to_string_lossy().to_uppercase());
    let variant = if name.starts_with("MINI") || args.iter().any(|a| a == "--512") {
        Variant::SdNand512M
    } else {
        Variant::Emmc8G
    };
    if !args.iter().any(|a| a == "--repl") {
        println!("variant {variant:?}");
    }
    let mut m = Machine::new(std::fs::read(path).unwrap(), variant).unwrap();
    m.soc.trace_mmio = trace;
    m.trace_core1 = args.iter().any(|a| a == "--flow1");
    if let Some(i) = args.iter().position(|a| a == "--seed-save") {
        let d = std::fs::read(&args[i + 1]).unwrap();
        for (k, c) in d.chunks(512).enumerate() { m.soc.emmc.disk.write(0x42000 + k as u32, c); }
    }
    // --rtc 2026-11-11T15:30:00: time of the real-time clock at power on (default 2026-01-01 12:00).
    if let Some(i) = args.iter().position(|a| a == "--rtc") {
        let seconds = parse_date(&args[i + 1]).expect("--rtc AAAA-MM-JJTHH:MM:SS");
        m.soc.i2c1.rtc.as_mut().unwrap().set(seconds, 0.0);
    }
    if let Some(i) = args.iter().position(|a| a == "--sd") {
        let (b, src) = folder(&args[i + 1], "SD");
        m.soc.insert_sd(32 * 1024 * 1024 * 2, b, src);
    }
    match args.iter().position(|a| a == "--load-state") {
        Some(i) => {
            m.soc.emmc.disk.import(&std::fs::read(&args[i + 1]).unwrap());
            if args.iter().any(|a| a == "--clear-library") { m.clear_library(); }
        }
        None => m.seed_save_block(),
    }
    let dir = args.iter().position(|a| a == "--internal").map(|i| args[i + 1].clone());
    let (b, src) = match &dir {
        Some(d) => folder(d, "ECHO MINI"),
        None => (VolumeBuilder::new("ECHO MINI"), Box::new(HostFiles(Vec::new())) as Box<dyn FileSource>),
    };
    m.soc.mount_internal(b, src);
    m.soc.emmc.trace_on = true;
    if !args.iter().any(|a| a == "--repl") {
        println!("entry pc={:08x} sp={:08x}, {} modules", m.cpu0.r[15], m.cpu0.r[13], m.img.modules.len());
    }
    let t = std::time::Instant::now();
    // --keys "instret:key:down,..." with key 0 power,1 vol-,2 vol+,3 play,4 menu,5 back
    let mut script: Vec<(u64, u32, bool)> = Vec::new();
    if let Some(i) = args.iter().position(|a| a == "--keys") {
        for e in args[i + 1].split(',') {
            let f: Vec<&str> = e.split(':').collect();
            script.push((f[0].parse().unwrap(), f[1].parse().unwrap(), f[2] == "1"));
        }
    }
    if args.iter().any(|a| a == "--repl") {
        repl(&mut m);
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--boot-cpi") {
        m.cycles_per_instruction = args[i + 1].parse().unwrap();
    }
    let mut done = 0;
    if let Some(i) = args.iter().position(|a| a == "--cpi") {
        // Boot normally, then charge as the browser does on a slow host.
        done += m.run(950_000_000);
        m.cycles_per_instruction = args[i + 1].parse().unwrap();
    }
    if let Some(i) = args.iter().position(|a| a == "--sd-at") {
        let at: u64 = args[i + 1].parse().unwrap();
        done += m.run(at);
        let (b, src) = folder(&args[i + 2], "SD");
        m.soc.insert_sd(4 * 1024 * 1024 * 2, b, src);
    }
    for (at, k, d) in &script {
        done += m.run(at.saturating_sub(done));
        m.set_key(minirust_emu_core::machine::Key::from_index(*k).unwrap(), *d);
    }
    if let Some(i) = args.iter().position(|a| a == "--tail") {
        // Run to a point, then keep the last PCs before a crash.
        let at: u64 = args[i + 1].parse().unwrap();
        done += m.run(at.saturating_sub(done));
        let mut ring = std::collections::VecDeque::new();
        for _ in 0..200_000 {
            ring.push_back((m.cpu0.r[15], m.cpu0.r[13], m.cpu0.r[14], m.cpu0.exc));
            if ring.len() > 40 { ring.pop_front(); }
            m.soc.pc = m.cpu0.r[15];
            m.cpu0.step(&mut m.soc);
            m.cpu0.tick_systick(1);
            if m.cpu0.halt == minirust_emu_core::cpu::Halt::Crashed { break; }
        }
        for (p, sp, lr, e) in ring { println!("tail {p:08x} sp={sp:08x} lr={lr:08x} exc={e}"); }
        return;
    }
    let mut hist = std::collections::BTreeMap::<u32, u64>::new();
    let profile = args.iter().any(|a| a == "--profile");
    while done < n {
        let stop_err = args.iter().any(|a| a == "--stop-open");
        if stop_err && m.soc.mailbox.log.iter().any(|e| e.0 == 1 && e.1 == 1) { break; }
        let step = (n - done).min(if profile || stop_err { 100_000 } else { n });
        done += m.run(step);
        if profile {
            *hist.entry(m.cpu0.r[15] & !0xFF).or_insert(0) += 1;
        }
    }
    println!("keys: adc={} min={} raw={:x} cur={:x} prev={:x} flags={:x}", m.soc.peek32(0x0301bfa4 + 12) >> 16, m.soc.peek32(0x0301bfa4 + 16) & 0xFFFF, m.soc.peek32(0x0301bfa4 + 52), m.soc.peek32(0x0301bfa4 + 56), m.soc.peek32(0x0301bfa4 + 60), m.soc.peek32(0x0301bfa4 + 68));
    if profile {
        let mut v: Vec<_> = hist.into_iter().collect();
        v.sort_by_key(|x| std::cmp::Reverse(x.1));
        for (a, c) in v.iter().take(16) { println!("hot {a:08x} {c}"); }
    }
    let dt = t.elapsed().as_secs_f64();
    println!("ran {done} in {dt:.2}s ({:.1} MIPS) halt={:?}", done as f64 / dt / 1e6, m.cpu0.halt);
    println!("pc={:08x} lr={:08x} sp={:08x} exc={}", m.cpu0.r[15], m.cpu0.r[14], m.cpu0.r[13], m.cpu0.exc);
    println!("primask={} basepri={} faultmask={} systick ctrl={:x} load={:x} instret={} regs={:08x?}", m.cpu0.primask, m.cpu0.basepri, m.cpu0.faultmask, m.cpu0.syst_ctrl, m.cpu0.syst_load, m.cpu0.instret, &m.cpu0.r[..13]);
    println!("core1: starts={} halt={:?} pc={:08x} lr={:08x} sp={:08x} instret={} fault={:?}", m.core1_starts, m.cpu1.halt, m.cpu1.r[15], m.cpu1.r[14], m.cpu1.r[13], m.cpu1.instret, m.cpu1.last_fault);
    for i in 0..96u32 {
        if m.cpu1.irq_enabled(i) {
            println!("core1 irq {i} -> {:08x}", m.soc.peek32(m.cpu1.vtor + (16 + i) * 4));
        }
    }
    println!("core1 vtor {:08x}", m.cpu1.vtor);
    let mb = &m.soc.mailbox.log;
    println!("mailbox {} msgs:", mb.len());
    let ctl: Vec<_> = mb.iter().filter(|e| e.1 != 2).collect();
    for (d, n, c, v) in ctl.iter().skip(ctl.len().saturating_sub(14)).copied() { println!("  {} ch{n} cmd={c} data={v:08x}", if *d == 0 { "A>B" } else { "B>A" }); }
    if let Some(i) = args.iter().position(|a| a == "--dump") {
        for spec in args[i + 1].split(',') {
            let (a, n) = spec.split_once(':').unwrap();
            let a = u32::from_str_radix(a, 16).unwrap();
            let n: u32 = n.parse().unwrap();
            let mut l = String::new();
            for k in 0..n { l += &format!("{:08x} ", m.soc.peek32(a + k * 4)); }
            println!("dump {a:08x}: {l}");
        }
    }
    if m.trace_core1 {
        let f = &m.flow1;
        println!("flow1 {} branches", f.len());
        let mut prev = 0;
        let mut text = String::new();
        for (a, b, r) in f.iter() {
            if *a != prev { text += &format!("  {a:06x} -> {b:06x} r0={r:08x}\n"); }
            prev = *a;
        }
        std::fs::write("flow1.txt", text).unwrap();
    }
    if let Some(i) = args.iter().position(|a| a == "--text") {
        for spec in args[i + 1].split(',') {
            let (a, n) = spec.split_once(':').unwrap();
            let a = u32::from_str_radix(a, 16).unwrap();
            let n: u32 = n.parse().unwrap();
            let b: Vec<u8> = (0..n).map(|k| (m.soc.peek32(a + k) & 0xFF) as u8).collect();
            println!("text {a:08x}: {}", String::from_utf8_lossy(&b).replace('\0', "|"));
        }
    }
    if let Some(i) = args.iter().position(|a| a == "--wav") {
        let pcm: Vec<u8> = m.soc.audio.iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut o = Vec::new();
        o.extend_from_slice(b"RIFF");
        o.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
        o.extend_from_slice(b"WAVEfmt ");
        o.extend_from_slice(&16u32.to_le_bytes());
        o.extend_from_slice(&[1, 0, 2, 0]);
        o.extend_from_slice(&m.soc.audio_rate.to_le_bytes());
        o.extend_from_slice(&(m.soc.audio_rate * 4).to_le_bytes());
        o.extend_from_slice(&[4, 0, 16, 0]);
        o.extend_from_slice(b"data");
        o.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
        o.extend_from_slice(&pcm);
        std::fs::write(&args[i + 1], o).unwrap();
        println!("audio {} samples", m.soc.audio.len());
    }
    println!("monitor {}", m.monitor_report());
    println!("audio rate {} imdct {} synth {} max input {}", m.soc.audio_rate, m.soc.imdct.jobs, m.soc.synth.jobs, m.soc.synth.peak_input);
    println!("dma1 enabled={:x} raw={:x} mask={:x}", m.soc.dmacs[1].enabled, m.soc.dmacs[1].raw_tfr, m.soc.dmacs[1].mask_tfr);
    for l in [0x010224bc_u32, 0x010224ec] { println!("lli {l:08x}: {:08x} {:08x} {:08x} {:08x} {:08x}", m.soc.peek32(l), m.soc.peek32(l + 4), m.soc.peek32(l + 8), m.soc.peek32(l + 12), m.soc.peek32(l + 16)); }
    print!("stack:");
    for i in 0..96 {
        let v = m.soc.peek32(m.cpu0.r[13] + i * 4);
        if v & 1 == 1 && (0x0305_0000..0x030A_0000).contains(&v) { print!(" {:08x}", v - 1); }
    }
    println!();
    if let Some(f) = &m.cpu0.last_fault {
        println!("fault: {f}");
    }
    for l in m.soc.log.iter().take(4000) {
        println!("{l}");
    }
    println!("--- uart ({} bytes)\n{}", m.soc.uart_out.len(), String::from_utf8_lossy(&m.soc.uart_out));
    println!("--- emmc reads={} writes={}", m.soc.emmc.disk.reads, m.soc.emmc.disk.writes);
    let tr = &m.soc.emmc.trace;
    println!("{} commands, last:", tr.len());
    for l in tr.iter().skip(tr.len().saturating_sub(14)) { println!("{l}"); }
    println!("--- panel on={} frames={} madctl={:02x}", m.soc.panel.on, m.soc.panel.frames, m.soc.panel.madctl);
    for (c, p) in m.soc.panel.log.iter().take(60) { println!("  {c:02x} {p:02x?}"); }
    println!("--- vop first writes");
    let mut line = String::new();
    for (k, v) in m.soc.vop_log.iter().take(420) {
        if *k == 0 { println!("{line}"); line = format!("C{v:02x}:"); } else { line += &format!(" {v:x}"); }
    }
    println!("{}", &line[..line.len().min(200)]);
    if let Some(p0) = m.soc.vop_log.iter().position(|x| *x == (0, 0x2C)) {
        println!("after first RAMWR: {:x?}", &m.soc.vop_log[p0..(p0 + 24).min(m.soc.vop_log.len())]);
    }
    if let Some(i) = args.iter().position(|a| a == "--shot") {
        let mut px = vec![0u8; 320 * 170 * 4];
        m.soc.panel.render(&mut px);
        let mut o = format!("P6\n320 170\n255\n").into_bytes();
        for c in px.chunks(4) { o.extend_from_slice(&c[..3]); }
        std::fs::write(&args[i + 1], o).unwrap();
    }
    println!("vop con hist {:x?}", m.soc.vop_con_hist);
    for (l, c) in m.soc.emmc.disk.written_runs().iter().take(40) {
        let h = m.soc.emmc.disk.peek(*l).unwrap();
        println!("run lba={l:#x} n={c} head={:02x?} sig={:02x}{:02x}", &h[..16], h[510], h[511]);
    }
    if let Some(h) = m.soc.emmc.disk.peek(0xa6000) { println!("mbr part: {:02x?}", &h[0x1BE..0x1CE]); }
    if let Some(h) = m.soc.emmc.disk.peek(0xa6040) { println!("bpb: {:02x?}", &h[..0x60]); }
    if let Some(i) = args.iter().position(|a| a == "--save-state") {
        std::fs::write(&args[i + 1], m.soc.emmc.disk.export(0, u32::MAX)).unwrap();
        println!("sd writes {} runs {:?}", m.soc.sd.disk.writes, &m.soc.sd.disk.written_runs()[..m.soc.sd.disk.written_runs().len().min(6)]);
    }
    if let Some(i) = args.iter().position(|a| a == "--dump-save") {
        let mut o = Vec::new();
        for l in 0x42000..0x42010 { o.extend_from_slice(m.soc.emmc.disk.peek(l).map_or(&[0u8; 512], |x| x)); }
        std::fs::write(&args[i + 1], o).unwrap();
    }
    println!("--- vtor={:08x}", m.cpu0.vtor);
    let dflt = m.soc.peek32(m.cpu0.vtor + 8);
    for i in 0..112 {
        let v = m.soc.peek32(m.cpu0.vtor + i * 4);
        let en = i >= 16 && m.cpu0.irq_enabled(i - 16);
        if v != dflt || en { println!("  exc {i} irq {} -> {v:08x} enabled={en}", i as i32 - 16); }
    }
    println!("power off at cycle {:?} of {}", m.soc.power_off_at, m.soc.cycles);
    println!("i2c transfers {} {} writes {}", m.soc.i2c0.transfers, m.soc.i2c1.transfers, m.soc.i2c0.log.len());
    let il = &m.soc.i2c0.log;
    let vols: Vec<String> = il.iter().filter(|e| e.1 >> 8 == 0x0900 || e.1 >> 8 == 0x0800).map(|e| format!("{:02x}:{:06x}={:02x}", e.0, e.1, e.2)).collect();
    println!("dac vol {}", vols[vols.len().saturating_sub(40)..].join(" "));
    println!("format blocked {}", m.soc.emmc.disk.format_blocked);
    println!("mailbox total {}", m.soc.mailbox.messages);
    let seq: Vec<String> = m.soc.mailbox.log.iter().filter(|e| e.1 == 1 && e.0 == 1 && e.2 != 5).map(|e| e.2.to_string()).collect();
    println!("open replies {}", seq.join(" "));
    println!("--- touched registers ({})", m.soc.touched.len());
    for (a, t) in &m.soc.touched {
        println!("{a:08x} r={:<8} w={:<8} last={:08x} first_pc={:08x} last_pc={:08x}", t.reads, t.writes, t.last_write, t.first_pc, t.last_pc);
    }
}
