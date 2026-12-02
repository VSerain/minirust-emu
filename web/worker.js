// Runs the emulator off the main thread. FileReaderSync lets the firmware's
// sector reads pull file contents synchronously from the chosen folders.
/// From 1970-01-01 to 2000-01-01, the clock chip's epoch.
const SECONDS_1970_TO_2000 = 946684800;
const SLICE = 200000;
const RUN_MS = 12;
const MAX_CPI = 12;
const MAX_LAG_S = 0.25;
const FRAME_MS = 33;
const IDLE_MS = 2;
const SAVE_EVERY_MS = 2000;
// Internal storage: settings first, then the media library index, which
// refers to files by position, then the user volume.
const SAVE_LBA = 0x42000;
const LIBRARY_LBA = 0x42010;
const USER_VOLUME_LBA = 0xa6000;
// Our firmware's settings and media library (firmware/src/engine/storage/layout.rs): after
// the stock index, before the user volume. Saved with the settings, at every change.
const PRIVATE_LBA = 0x9a000;
const RECORD_BYTES = 516;
const LANGUAGE_OFFSET = 4 + 0x10; // in the first SAVE sector record
const SHUTDOWN_LIMIT_MS = 8000;
const POWER_KEY = 0;
const LBA_END = 0xffffffff;

let wasm = null;
let running = false;
let volumes = [[], []];
let executed = 0;
let window0 = 0;
let windowCount = 0;
const reader = new FileReaderSync();
const encoder = new TextEncoder();
const channel = new MessageChannel();
channel.port1.onmessage = loop;

function hostRead(volume, file, offsetLo, offsetHi, dst, len) {
  const offset = offsetHi * 4294967296 + (offsetLo >>> 0);
  const out = new Uint8Array(wasm.memory.buffer, dst, len);
  const entry = volumes[volume][file];
  if (!entry) {
    out.fill(0);
    return;
  }
  const part = new Uint8Array(reader.readAsArrayBuffer(entry.slice(offset, offset + len)));
  out.fill(0);
  out.set(part);
}

function openStore() {
  return new Promise((resolve, reject) => {
    const open = indexedDB.open('echo-mini', 1);
    open.onupgradeneeded = () => open.result.createObjectStore('state');
    open.onsuccess = () => resolve(open.result);
    open.onerror = () => reject(open.error);
  });
}

async function storeRequest(mode, action) {
  const db = await openStore();
  return new Promise((resolve, reject) => {
    const request = action(db.transaction('state', mode).objectStore('state'));
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

const storeGet = (key) => storeRequest('readonly', (s) => s.get(key));
const storePut = (key, value) => storeRequest('readwrite', (s) => s.put(value, key));
const storeClear = () => storeRequest('readwrite', (s) => s.clear());

function exportRange(lo, hi) {
  const len = wasm.echo_export(lo, hi);
  return new Uint8Array(wasm.memory.buffer, wasm.echo_export_ptr(), len).slice();
}

function importBytes(bytes) {
  const p = wasm.echo_alloc(bytes.length);
  new Uint8Array(wasm.memory.buffer, p, bytes.length).set(bytes);
  wasm.echo_import(p, bytes.length);
}

let keys = null;
let savedWrites = 0;
let lastSave = 0;

/** Persist settings and the user volume as the firmware runs. */
async function saveState() {
  if (!keys || !wasm) return;
  const writes = wasm.echo_disk_writes();
  if (writes === savedWrites) return;
  savedWrites = writes;
  // A restart can replace or clear `keys` while this waits.
  const { settings, volume: volumeKey } = keys;
  const system = exportRange(0, LIBRARY_LBA);
  const own = exportRange(PRIVATE_LBA, USER_VOLUME_LBA);
  const both = new Uint8Array(system.length + own.length);
  both.set(system);
  both.set(own, system.length);
  await storePut(settings, both);
  const volume = exportRange(USER_VOLUME_LBA, LBA_END);
  // A rewritten partition table means a format: it must never replace a folder.
  const formatted = volume.length >= 4 && new DataView(volume.buffer).getUint32(0, true) === USER_VOLUME_LBA;
  if (!formatted) await storePut(volumeKey, volume);
  postMessage({ type: 'saved' });
}

/**
 * The media library only becomes consistent when the firmware shuts down
 * cleanly, so this is the one moment it is worth keeping.
 */
async function saveLibrary() {
  if (!keys) return;
  const { library } = keys;
  savedWrites = -1;
  await saveState();
  await storePut(library, {
    index: exportRange(LIBRARY_LBA, USER_VOLUME_LBA),
    save: exportRange(SAVE_LBA, LIBRARY_LBA),
  });
}

/** Hold the power key until the firmware has finished and cut its power. */
async function cleanShutdown() {
  if (!running) return;
  running = false;
  postMessage({ type: 'shutting-down' });
  wasm.echo_key(POWER_KEY, 1);
  const start = performance.now();
  while (!wasm.echo_powered_off() && performance.now() - start < SHUTDOWN_LIMIT_MS) {
    wasm.echo_run(SLICE);
  }
  wasm.echo_key(POWER_KEY, 0);
  if (wasm.echo_powered_off()) await saveLibrary();
  else await saveState();
}

async function load() {
  const { instance } = await WebAssembly.instantiateStreaming(fetch('minirust-emu.wasm', { cache: 'no-store' }), {
    env: { host_read: hostRead },
  });
  wasm = instance.exports;
  postMessage({ type: 'ready' });
}

function describeVolume(slot, files) {
  wasm.echo_volume_begin();
  volumes[slot] = files.map((f) => f.file);
  files.forEach((f, id) => {
    const bytes = encoder.encode(f.path);
    const p = wasm.echo_alloc(bytes.length);
    new Uint8Array(wasm.memory.buffer, p, bytes.length).set(bytes);
    wasm.echo_volume_add(p, bytes.length, f.file.size >>> 0, Math.floor(f.file.size / 4294967296), id);
  });
}

async function boot({ firmware, model, internal, sd, sdSectors, firmwareId, volumeId, libraryId }) {
  await cleanShutdown();
  keys = null;
  const bytes = new Uint8Array(firmware);
  const p = wasm.echo_alloc(bytes.length);
  new Uint8Array(wasm.memory.buffer, p, bytes.length).set(bytes);
  if (wasm.echo_boot(p, bytes.length, model) !== 0) {
    postMessage({ type: 'error', message: "Ce fichier n'est pas un firmware RKnano valide." });
    return;
  }
  const base = `${firmwareId}:${model}`;
  const settingsKey = `settings2:${base}`;
  const volumeKey = `volume2:${base}:${volumeId}`;
  const settings = await storeGet(settingsKey);
  if (settings?.length) {
    importBytes(settings);
  } else {
    wasm.echo_seed_settings();
    // Earlier saves can hold a damaged state: only the language is carried over.
    const old = (await storeGet(`settings:${base}`)) ?? (await storeGet(`system:${base}`));
    if (old?.length) wasm.echo_set_language(old[settingsSaveOffset(old) + LANGUAGE_OFFSET]);
  }
  describeVolume(0, internal);
  wasm.echo_volume_mount(0, 0);
  // Sectors written over a different folder would corrupt its file system.
  const volume = await storeGet(volumeKey);
  if (volume) importBytes(volume);
  if (sd) insertCard(sd, sdSectors);
  keys = { base, settings: settingsKey, volume: volumeKey };
  await useLibrary(libraryId, settings);
  savedWrites = wasm.echo_disk_writes();
  lastSave = performance.now();
  executed = 0;
  windowCount = 0;
  window0 = performance.now();
  clock0 = window0;
  emulated0 = 0;
  cpi = 3;
  wasm.echo_set_cpi(cpi);
  // The player's clock chip starts at the computer's local time.
  const now = new Date();
  wasm.echo_set_rtc(now.getTime() / 1000 - now.getTimezoneOffset() * 60 - SECONDS_1970_TO_2000);
  running = true;
  lastFrame = 0;
  postMessage({ type: 'booted', restored: Boolean(settings?.length) });
  channel.port2.postMessage(0);
}

const libraryKey = (libraryId) => `library2:${keys.base}:${libraryId}`;

/** The index only makes sense for the exact storage contents it was built on. */
async function useLibrary(libraryId, settings) {
  wasm.echo_clear_library();
  keys.library = libraryKey(libraryId);
  const stored = await storeGet(keys.library);
  if (stored?.index?.length) {
    // Its SAVE block may predate a language change made on other storage.
    if (settings?.length) stored.save[LANGUAGE_OFFSET] = settings[settingsSaveOffset(settings) + LANGUAGE_OFFSET];
    importBytes(stored.index);
    importBytes(stored.save);
  }
  savedWrites = wasm.echo_disk_writes();
}

function settingsSaveOffset(records) {
  const view = new DataView(records.buffer, records.byteOffset, records.byteLength);
  for (let o = 0; o + RECORD_BYTES <= records.length; o += RECORD_BYTES) {
    if (view.getUint32(o, true) === SAVE_LBA) return o;
  }
  return 0;
}

function insertCard(files, sectors) {
  describeVolume(1, files);
  wasm.echo_volume_mount(1, sectors);
}

let lastFrame = 0;

function sendFrame(now) {
  const w = wasm.echo_width();
  const h = wasm.echo_height();
  const ptr = wasm.echo_frame();
  const pixels = new Uint8ClampedArray(wasm.memory.buffer, ptr, w * h * 4).slice();
  const elapsed = now - window0;
  const mips = elapsed > 0 ? windowCount / elapsed / 1000 : 0;
  if (elapsed > 1000) {
    window0 = now;
    windowCount = 0;
  }
  const bluetooth = wasm.echo_bt_connected() !== 0;
  postMessage({ type: 'frame', pixels, width: w, height: h, mips, cpi, executed, bluetooth }, [pixels.buffer]);
}

const MONITOR_MS = 500;
const decoder = new TextDecoder();
let lastMonitor = 0;

function sendMonitor() {
  const len = wasm.echo_monitor();
  if (len === 0) return;
  const text = decoder.decode(new Uint8Array(wasm.memory.buffer, wasm.echo_monitor_ptr(), len));
  postMessage({ type: 'monitor', report: JSON.parse(text) });
}

let clock0 = 0;
let emulated0 = 0;
let cpi = 3;
let lastTune = 0;

/** Emulated time follows the wall clock, so audio keeps its speed and pitch. */
function behindBy(now) {
  return (now - clock0) / 1000 - (wasm.echo_time() - emulated0);
}

function sendAudio() {
  const n = wasm.echo_audio_take();
  if (n === 0) return;
  const samples = new Int16Array(wasm.memory.buffer, wasm.echo_audio_ptr(), n).slice();
  // Connected, the sound leaves through the headset: the jack's DACs no longer matter.
  const bluetooth = wasm.echo_bt_connected() !== 0;
  const headset = wasm.echo_bt_gain();
  const gains = bluetooth ? [headset, headset] : [wasm.echo_dac_gain(0), wasm.echo_dac_gain(1)];
  postMessage({ type: 'audio', samples, rate: wasm.echo_audio_rate(), gains }, [samples.buffer]);
}

function tuneSpeed(now) {
  if (now - lastTune < 500) return;
  lastTune = now;
  const lag = behindBy(now);
  if (lag > 0.05 && cpi < MAX_CPI) cpi += 1;
  else if (lag < 0 && cpi > 1) cpi -= 1;
  wasm.echo_set_cpi(cpi);
  if (Math.abs(lag) > MAX_LAG_S) {
    // Too far off to recover smoothly: restart the comparison from here.
    clock0 = now;
    emulated0 = wasm.echo_time();
  }
}

function loop() {
  if (!running) {
    return;
  }
  const start = performance.now();
  while (behindBy(performance.now()) > 0 && performance.now() - start < RUN_MS) {
    const ran = wasm.echo_run(SLICE);
    executed += ran;
    windowCount += ran;
    if (ran === 0) {
      break;
    }
  }
  if (wasm.echo_powered_off()) {
    // The player switched itself off, from its menu or a long power press.
    running = false;
    sendAudio();
    sendFrame(performance.now());
    saveLibrary().then(() => postMessage({ type: 'off' }));
    return;
  }
  const now = performance.now();
  sendAudio();
  tuneSpeed(now);
  if (now - lastFrame >= FRAME_MS) {
    lastFrame = now;
    sendFrame(now);
  }
  if (now - lastMonitor >= MONITOR_MS) {
    lastMonitor = now;
    sendMonitor();
  }
  if (now - lastSave >= SAVE_EVERY_MS) {
    lastSave = now;
    saveState();
  }
  // Ahead of the clock, the player is asleep: leave the processor to the audio thread.
  if (behindBy(performance.now()) > 0) channel.port2.postMessage(0);
  else setTimeout(loop, IDLE_MS);
}

onmessage = async ({ data }) => {
  if (data.type === 'boot') {
    boot(data);
  } else if (data.type === 'sd-insert') {
    insertCard(data.files, data.sectors);
    keys.library = libraryKey(data.libraryId);
  } else if (data.type === 'sd-eject') {
    wasm.echo_sd_eject();
    volumes[1] = [];
    keys.library = libraryKey(data.libraryId);
  } else if (data.type === 'clear') {
    keys = null;
    running = false;
    await storeClear();
    postMessage({ type: 'cleared' });
  } else if (data.type === 'key' && wasm) {
    wasm.echo_key(data.key, data.down ? 1 : 0);
  } else if (data.type === 'bt-frame' && wasm) {
    const [a, b, c, d] = [...data.frame].map((letter) => letter.charCodeAt(0));
    wasm.echo_bt_frame(a, b, c, d);
  } else if (data.type === 'internal-swap' && wasm) {
    // The PC side of a USB session: the player reads the new contents once unplugged.
    describeVolume(0, data.files);
    wasm.echo_volume_mount(0, 0);
    wasm.echo_forget_user_volume();
  } else if (data.type === 'usb' && wasm) {
    wasm.echo_usb(data.plugged ? 1 : 0);
  } else if (data.type === 'stop') {
    running = false;
  }
};

addEventListener('unhandledrejection', (e) => {
  postMessage({ type: 'error', message: `Erreur interne : ${e.reason}` });
});

load().catch((e) => postMessage({ type: 'error', message: String(e) }));
