//! C ABI exported to the browser; no bindgen needed.
use minirust_emu_core::machine::{Key, Machine};
use minirust_emu_core::panel::{HEIGHT, WIDTH};
use minirust_emu_core::soc::Variant;
use minirust_emu_core::vfat::{FileSource, VolumeBuilder};

extern "C" {
    /// Provided by the worker: copy part of a host file into wasm memory.
    fn host_read(volume: u32, file: u32, offset_lo: u32, offset_hi: u32, dst: *mut u8, len: u32);
}

/// File contents come from the File objects held by the worker.
struct JsFiles(u32);

impl FileSource for JsFiles {
    fn read(&mut self, file: u32, offset: u64, out: &mut [u8]) {
        unsafe { host_read(self.0, file, offset as u32, (offset >> 32) as u32, out.as_mut_ptr(), out.len() as u32) }
    }
}

static mut BUILDER: Option<VolumeBuilder> = None;
static mut MACHINE: Option<Machine> = None;
static mut FRAME: [u8; WIDTH * HEIGHT * 4] = [0; WIDTH * HEIGHT * 4];

fn machine() -> Option<&'static mut Machine> {
    unsafe { (*core::ptr::addr_of_mut!(MACHINE)).as_mut() }
}

/// Reserve `len` bytes the page can copy the firmware into.
#[no_mangle]
pub extern "C" fn echo_alloc(len: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(len);
    let p = v.as_mut_ptr();
    core::mem::forget(v);
    p
}

/// Take ownership of a buffer from `echo_alloc` and boot it. Returns 0 on success.
#[no_mangle]
pub extern "C" fn echo_boot(ptr: *mut u8, len: usize, model: u32) -> i32 {
    let bytes = unsafe { Vec::from_raw_parts(ptr, len, len) };
    let variant = if model == 512 { Variant::SdNand512M } else { Variant::Emmc8G };
    match Machine::new(bytes, variant) {
        Ok(m) => {
            unsafe { *core::ptr::addr_of_mut!(MACHINE) = Some(m) };
            0
        }
        Err(_) => 1,
    }
}

/// Run `n` instructions; returns how many actually ran.
#[no_mangle]
pub extern "C" fn echo_run(n: u32) -> u32 {
    machine().map_or(0, |m| m.run(n as u64) as u32)
}

/// A button of the simulated Bluetooth headset, as the frame the module would send.
#[no_mangle]
pub extern "C" fn echo_bt_frame(a: u32, b: u32, c: u32, d: u32) {
    if let Some(m) = machine() {
        let now = m.soc.cycles;
        m.soc.bluetooth.from_headset(&[a as u8, b as u8, c as u8, d as u8], now);
    }
}

/// True while the simulated headset is connected.
#[no_mangle]
pub extern "C" fn echo_bt_connected() -> u32 {
    machine().map_or(0, |m| m.soc.bluetooth.is_connected() as u32)
}

#[no_mangle]
pub extern "C" fn echo_bt_gain() -> f32 {
    machine().map_or(1.0, |m| m.soc.bluetooth.gain())
}

/// Drops what the firmware wrote to the user volume: a new folder replaces it.
#[no_mangle]
pub extern "C" fn echo_forget_user_volume() {
    if let Some(m) = machine() {
        m.soc.emmc.disk.forget(minirust_emu_core::soc::USER_MBR_LBA, u32::MAX);
    }
}

/// Sets the real-time clock, in seconds since 2000-01-01 (local time).
#[no_mangle]
pub extern "C" fn echo_set_rtc(seconds: f64) {
    if let Some(m) = machine() {
        let now = m.soc.seconds;
        if let Some(rtc) = m.soc.i2c1.rtc.as_mut() {
            rtc.set(seconds as i64, now);
        }
    }
}

/// Plugs or unplugs the USB cable.
#[no_mangle]
pub extern "C" fn echo_usb(plugged: u32) {
    if let Some(m) = machine() {
        m.soc.usb_cable = plugged != 0;
    }
}

#[no_mangle]
pub extern "C" fn echo_key(key: u32, down: u32) {
    if let (Some(m), Some(k)) = (machine(), Key::from_index(key)) {
        m.set_key(k, down != 0);
    }
}

/// Render the panel and return a pointer to RGBA pixels.
#[no_mangle]
pub extern "C" fn echo_frame() -> *const u8 {
    let f = unsafe { &mut *core::ptr::addr_of_mut!(FRAME) };
    if let Some(m) = machine() {
        m.soc.panel.render(f);
    }
    f.as_ptr()
}

#[no_mangle]
pub extern "C" fn echo_width() -> u32 {
    WIDTH as u32
}

#[no_mangle]
pub extern "C" fn echo_height() -> u32 {
    HEIGHT as u32
}

/// Panel frames completed so far, for spotting a stalled display.
#[no_mangle]
pub extern "C" fn echo_panel_frames() -> u32 {
    machine().map_or(0, |m| m.soc.panel.frames as u32)
}

#[no_mangle]
pub extern "C" fn echo_pc() -> u32 {
    machine().map_or(0, |m| m.cpu0.r[15])
}

fn builder() -> &'static mut Option<VolumeBuilder> {
    unsafe { &mut *core::ptr::addr_of_mut!(BUILDER) }
}

/// Start describing a volume; follow with `echo_volume_add` calls.
#[no_mangle]
pub extern "C" fn echo_volume_begin() {
    *builder() = Some(VolumeBuilder::new("ECHO MINI"));
}

#[no_mangle]
pub extern "C" fn echo_volume_add(path: *const u8, path_len: usize, size_lo: u32, size_hi: u32, id: u32) {
    let bytes = unsafe { core::slice::from_raw_parts(path, path_len) };
    if let (Some(b), Ok(p)) = (builder().as_mut(), core::str::from_utf8(bytes)) {
        b.add(p, (size_hi as u64) << 32 | size_lo as u64, id);
    }
}

/// Attach the described volume. `slot` 0 is internal storage, 1 the microSD
/// slot, which takes `sd_sectors` as the card size.
#[no_mangle]
pub extern "C" fn echo_volume_mount(slot: u32, sd_sectors: u32) {
    if let (Some(m), Some(b)) = (machine(), builder().take()) {
        let src = Box::new(JsFiles(slot));
        if slot == 0 {
            m.soc.mount_internal(b, src);
        } else {
            m.soc.insert_sd(sd_sectors, b, src);
        }
    }
}

/// Generate default settings. Only needed when no saved state was restored.
#[no_mangle]
pub extern "C" fn echo_seed_settings() {
    if let Some(m) = machine() {
        m.seed_save_block();
    }
}

static mut EXPORT: Vec<u8> = Vec::new();

/// Serialise written internal sectors in `[lo, hi)`; read with `echo_export_ptr`.
#[no_mangle]
pub extern "C" fn echo_export(lo: u32, hi: u32) -> u32 {
    let e = unsafe { &mut *core::ptr::addr_of_mut!(EXPORT) };
    *e = machine().map_or(Vec::new(), |m| m.soc.emmc.disk.export(lo, hi));
    e.len() as u32
}

#[no_mangle]
pub extern "C" fn echo_export_ptr() -> *const u8 {
    unsafe { (*core::ptr::addr_of!(EXPORT)).as_ptr() }
}

/// Restore sectors; takes ownership of a buffer from `echo_alloc`.
#[no_mangle]
pub extern "C" fn echo_import(ptr: *mut u8, len: usize) {
    let bytes = unsafe { Vec::from_raw_parts(ptr, len, len) };
    if let Some(m) = machine() {
        m.soc.emmc.disk.import(&bytes);
    }
}

/// Writes to internal storage so far, to spot when a save is due.
#[no_mangle]
pub extern "C" fn echo_disk_writes() -> u32 {
    machine().map_or(0, |m| m.soc.emmc.disk.writes as u32)
}

#[no_mangle]
pub extern "C" fn echo_sd_eject() {
    if let Some(m) = machine() {
        m.soc.eject_sd();
    }
}

static mut AUDIO_OUT: Vec<i16> = Vec::new();

/// Take the samples produced since the last call; returns the sample count.
#[no_mangle]
pub extern "C" fn echo_audio_take() -> u32 {
    let out = unsafe { &mut *core::ptr::addr_of_mut!(AUDIO_OUT) };
    out.clear();
    if let Some(m) = machine() {
        core::mem::swap(out, &mut m.soc.audio);
    }
    out.len() as u32
}

#[no_mangle]
pub extern "C" fn echo_audio_ptr() -> *const i16 {
    unsafe { (*core::ptr::addr_of!(AUDIO_OUT)).as_ptr() }
}

#[no_mangle]
pub extern "C" fn echo_audio_rate() -> u32 {
    machine().map_or(44_100, |m| m.soc.audio_rate)
}

/// Emulated time in seconds.
#[no_mangle]
pub extern "C" fn echo_time() -> f64 {
    machine().map_or(0.0, |m| m.soc.seconds)
}

/// Cycles charged per instruction, raised when the host is too slow.
#[no_mangle]
pub extern "C" fn echo_set_cpi(cpi: u32) {
    if let Some(m) = machine() {
        m.cycles_per_instruction = cpi.max(1) as u64;
    }
}

static mut REPORT: String = String::new();

/// Refresh the resource report; read it through `echo_monitor_ptr`.
#[no_mangle]
pub extern "C" fn echo_monitor() -> u32 {
    let r = unsafe { &mut *core::ptr::addr_of_mut!(REPORT) };
    *r = machine().map_or(String::new(), |m| m.monitor_report());
    r.len() as u32
}

#[no_mangle]
pub extern "C" fn echo_monitor_ptr() -> *const u8 {
    unsafe { (*core::ptr::addr_of!(REPORT)).as_ptr() }
}

/// Empty the media library but keep the other settings.
#[no_mangle]
pub extern "C" fn echo_clear_library() {
    if let Some(m) = machine() {
        m.clear_library();
    }
}

/// True once firmware has cut its own power after a clean shutdown.
#[no_mangle]
pub extern "C" fn echo_powered_off() -> u32 {
    machine().map_or(0, |m| m.soc.power_off_at.is_some() as u32)
}

#[no_mangle]
pub extern "C" fn echo_set_language(language: u32) {
    if let Some(m) = machine() {
        m.set_language(language as u8);
    }
}

/// Linear gain the DAC of `channel` (0 left, 1 right) applies to its samples.
#[no_mangle]
pub extern "C" fn echo_dac_gain(channel: u32) -> f32 {
    machine().map_or(1.0, |m| m.soc.i2c0.dacs[channel as usize & 1].gain())
}
