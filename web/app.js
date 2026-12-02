const $ = (id) => document.getElementById(id);
const ctx = $('screen').getContext('2d');
const worker = new Worker('worker.js?v=21');

const KEYBOARD = { ArrowUp: 2, ArrowDown: 1, Enter: 3, m: 4, M: 4, Escape: 5, Backspace: 5, p: 0, P: 0 };
const CAPACITY = { 8192: 7.3e9, 512: 450e6 };
const SD_MIN_BYTES = 1 << 30;
const SD_SPARE_BYTES = 256 * 1024 * 1024;
const MAX_FILE_BYTES = 0xffffffff;

const state = { ready: false, firmware: null, firmwareId: '', internal: [], sd: null, running: false };

/** One audio context, opened from the first user gesture so browsers allow it. */
const sound = { context: null, node: null, gain: null, volume: 0.8, ready: null, rate: 0 };

function openSound() {
  if (sound.ready) return sound.ready;
  sound.context = new AudioContext({ latencyHint: 'playback' });
  sound.ready = sound.context.audioWorklet.addModule('audio-worklet.js').then(() => {
    sound.node = new AudioWorkletNode(sound.context, 'echo-output', { outputChannelCount: [2] });
    sound.gain = sound.context.createGain();
    sound.gain.gain.value = sound.volume;
    sound.node.connect(sound.gain).connect(sound.context.destination);
  });
  return sound.ready;
}

function refreshSoundState() {
  if (sound.context?.state !== 'running') $('sound').textContent = 'Clique sur la page pour activer';
  else if (sound.rate) $('sound').textContent = `${(sound.rate / 1000).toFixed(1)} kHz`;
  else $('sound').textContent = 'Prêt';
}

/**
 * The DACs attenuate from full scale into a headphone amplifier, which a computer lacks.
 * The common level is compressed (half its decibels), so the whole volume range stays
 * audible up to full scale; the difference between channels stays exact, for the balance.
 */
function outputGains([left, right]) {
  const common = Math.max(left, right);
  if (common === 0) return [0, 0];
  const scale = Math.min(1, Math.sqrt(common)) / common / 32768;
  return [left * scale, right * scale];
}

/** What the buttons of the simulated headset send, as the Bluetooth module would. */
const HEADSET_FRAMES = { previous: 'CA00', play: 'CC00', next: 'CB00' };

function showOutput(bluetooth) {
  $('audio-out').textContent = bluetooth ? 'Casque Bluetooth' : 'Jack';
  $('bt-state').textContent = bluetooth ? 'Connecté' : 'Non connecté';
  for (const button of document.querySelectorAll('[data-bt]')) button.disabled = !bluetooth;
}

for (const button of document.querySelectorAll('[data-bt]')) {
  button.addEventListener('click', () => worker.postMessage({ type: 'bt-frame', frame: HEADSET_FRAMES[button.dataset.bt] }));
}

$('usb').addEventListener('click', () => {
  const plugged = $('usb').getAttribute('aria-pressed') !== 'true';
  $('usb').setAttribute('aria-pressed', String(plugged));
  $('usb').textContent = plugged ? 'Débrancher' : 'Brancher';
  $('usb-state').textContent = plugged ? 'Branché' : 'Débranché';
  worker.postMessage({ type: 'usb', plugged });
});

function playSamples({ samples, rate, gains }) {
  sound.rate = rate;
  refreshSoundState();
  if (!sound.node) return;
  const floats = new Float32Array(samples.length);
  const [left, right] = outputGains(gains);
  for (let i = 0; i < samples.length; i += 2) {
    floats[i] = samples[i] * left;
    floats[i + 1] = samples[i + 1] * right;
  }
  sound.node.port.postMessage({ samples: floats, rate }, [floats.buffer]);
}

for (const type of ['pointerdown', 'keydown']) {
  addEventListener(type, () => {
    openSound().then(() => sound.context.resume()).then(refreshSoundState);
  }, true);
}

function say(text, isError = false) {
  $('message').textContent = text;
  $('message').classList.toggle('error', isError);
}

function formatBytes(n) {
  if (n >= 1e9) return `${(n / 1e9).toFixed(1)} Go`;
  if (n >= 1e6) return `${(n / 1e6).toFixed(0)} Mo`;
  return `${Math.ceil(n / 1e3)} Ko`;
}

function model() {
  return Number(document.querySelector('input[name=model]:checked').value);
}

function setModel(value) {
  document.querySelector(`input[name=model][value="${value}"]`).checked = true;
}

function refreshButton() {
  $('restart').disabled = !(state.ready && state.firmware);
}

async function chooseFirmware(file, quiet = false) {
  if (!file) return;
  const name = file.name.toUpperCase();
  if (name.startsWith('MINI')) setModel(512);
  else if (name.startsWith('HIFI')) setModel(8192);
  state.firmware = await file.arrayBuffer();
  state.firmwareId = `${file.name}:${file.size}`;
  $('fw-name').textContent = file.name;
  $('fw-info').textContent = formatBytes(file.size);
  refreshButton();
  if (!quiet) start();
}

/** Turns a directory input's FileList into paths relative to the chosen folder. */
function readFolder(input) {
  const files = [];
  let skipped = 0;
  for (const file of input.files) {
    const path = file.webkitRelativePath.split('/').slice(1).join('/');
    if (file.size > MAX_FILE_BYTES) skipped += 1;
    else files.push({ path, file });
  }
  const label = input.files[0]?.webkitRelativePath.split('/')[0] ?? '';
  return { files, label, skipped };
}

function describe(files, label, skipped) {
  const total = files.reduce((sum, f) => sum + f.file.size, 0);
  const extra = skipped ? ` · ${skipped} ignoré(s), plus de 4 Go` : '';
  return `${label} · ${files.length} fichiers · ${formatBytes(total)}${extra}`;
}

function sdSectors() {
  const total = state.sd.reduce((sum, f) => sum + f.file.size, 0);
  return Math.ceil(Math.max(total + SD_SPARE_BYTES, SD_MIN_BYTES) / 512);
}

/** Identifies a folder's contents, so saved writes only return to the same files. */
function folderId(files) {
  let hash = 0x811c9dc5;
  for (const { path, file } of files) {
    for (const c of `${path}:${file.size};`) {
      hash = Math.imul(hash ^ c.charCodeAt(0), 0x01000193);
    }
  }
  return (hash >>> 0).toString(16);
}

function libraryId() {
  return `${folderId(state.internal)}:${state.sd ? folderId(state.sd) : 'none'}`;
}

const IMAGE_MARK_AT = 0x1f8;
const IMAGE_MARK = 'RKnanoFW';

/**
 * The player's loader installs an image left at the root of the internal storage on the
 * next start, before any firmware runs: the emulated boot goes straight to the firmware,
 * so that step lives here. It serves any firmware, stock or not.
 */
async function installUpdate() {
  const entry = state.internal.find(({ path }) => /^[^/]+\.img$/i.test(path));
  if (!entry) return;
  // On the player the loader deletes the file: here it stays, so it only counts once.
  const id = `${entry.file.name}:${entry.file.size}`;
  if (id === state.firmwareId || id === state.installed) return;
  const mark = await entry.file.slice(IMAGE_MARK_AT, IMAGE_MARK_AT + IMAGE_MARK.length).text();
  if (mark !== IMAGE_MARK) return;
  state.installed = id;
  say(`Mise à jour du firmware : ${entry.file.name}…`);
  await chooseFirmware(entry.file, true);
}

async function start() {
  if (!state.ready) return;
  await installUpdate();
  if (!state.firmware) return;
  const total = state.internal.reduce((sum, f) => sum + f.file.size, 0);
  if (total > CAPACITY[model()]) {
    say(`Ce dossier (${formatBytes(total)}) dépasse la mémoire interne de ce modèle.`, true);
    return;
  }
  say('Démarrage…');
  worker.postMessage({
    type: 'boot',
    firmware: state.firmware.slice(0),
    model: model(),
    internal: state.internal,
    sd: state.sd,
    sdSectors: state.sd ? sdSectors() : 0,
    firmwareId: state.firmwareId,
    volumeId: folderId(state.internal),
    libraryId: libraryId(),
  });
}

/** Cards change while the player runs, as on the hardware. */
function changeCard() {
  if (!state.running) return;
  const id = libraryId();
  if (state.sd) worker.postMessage({ type: 'sd-insert', files: state.sd, sectors: sdSectors(), libraryId: id });
  else worker.postMessage({ type: 'sd-eject', libraryId: id });
  say('Carte changée : accepte la mise à jour de la médiathèque proposée par le lecteur.');
}

worker.onmessage = ({ data }) => {
  if (data.type === 'ready') {
    state.ready = true;
    refreshButton();
    if (state.firmware && !state.running) start();
  } else if (data.type === 'booted') {
    state.running = true;
    state.off = false;
    $('placeholder').hidden = true;
    $('restart').textContent = 'Redémarrer';
    say(data.restored ? 'Réglages restaurés, démarrage du lecteur…' : 'Démarrage du lecteur…');
  } else if (data.type === 'saved') {
    $('saved').textContent = `Enregistré à ${new Date().toLocaleTimeString()}`;
  } else if (data.type === 'cleared') {
    $('saved').textContent = 'Aucune sauvegarde';
    say('Sauvegarde effacée.');
    start();
  } else if (data.type === 'frame') {
    ctx.putImageData(new ImageData(data.pixels, data.width, data.height), 0, 0);
    showOutput(data.bluetooth);
    if (data.executed > 2e8 && $('message').textContent.includes('émarrage')) say('');
    $('speed').textContent = `${data.mips.toFixed(0)} MIPS × ${data.cpi}`;
    $('count').textContent = `${(data.executed / 1e6).toFixed(0)} M`;
  } else if (data.type === 'shutting-down') {
    say('Extinction propre du lecteur…');
  } else if (data.type === 'off') {
    state.running = false;
    state.off = true;
    ctx.fillRect(0, 0, 320, 170);
    say('Lecteur éteint. Appuie sur marche/arrêt pour le rallumer.');
  } else if (data.type === 'monitor') {
    window.showMonitor?.(data.report);
  } else if (data.type === 'audio') {
    playSamples(data);
  } else if (data.type === 'error') {
    say(data.message, true);
  }
};

function pressKey(key, down, element) {
  if (state.off && key === 0 && down) {
    state.off = false;
    start();
    return;
  }
  worker.postMessage({ type: 'key', key, down });
  element?.classList.toggle('pressed', down);
}

for (const button of document.querySelectorAll('[data-key]')) {
  const key = Number(button.dataset.key);
  button.addEventListener('pointerdown', (e) => {
    button.setPointerCapture(e.pointerId);
    pressKey(key, true, button);
  });
  for (const type of ['pointerup', 'pointercancel']) {
    button.addEventListener(type, () => pressKey(key, false, button));
  }
}

for (const [type, down] of [['keydown', true], ['keyup', false]]) {
  addEventListener(type, (e) => {
    const key = KEYBOARD[e.key];
    if (key === undefined || e.repeat || e.target.matches?.('input')) return;
    e.preventDefault();
    pressKey(key, down, document.querySelector(`[data-key="${key}"]`));
  });
}

$('firmware').addEventListener('change', (e) => chooseFirmware(e.target.files[0]));

const drop = $('drop');
for (const type of ['dragenter', 'dragover']) {
  addEventListener(type, (e) => {
    e.preventDefault();
    drop.classList.add('over');
  });
}
addEventListener('dragleave', (e) => {
  if (!e.relatedTarget) drop.classList.remove('over');
});
addEventListener('drop', (e) => {
  e.preventDefault();
  drop.classList.remove('over');
  chooseFirmware(e.dataTransfer.files[0]);
});

function bindFolder(id, emptyText, emptyValue, onChange) {
  const input = $(id);
  const clear = $(`${id}-clear`);
  input.addEventListener('change', () => {
    const { files, label, skipped } = readFolder(input);
    const size = files.reduce((sum, f) => sum + f.file.size, 0);
    if (id === 'internal' && size > CAPACITY[model()]) {
      input.value = '';
      say(`${label} (${formatBytes(size)}) ne tient pas dans la mémoire interne de ce modèle : utilise la carte microSD.`, true);
      return;
    }
    state[id] = files;
    $(`${id}-info`).textContent = describe(files, label, skipped);
    clear.hidden = false;
    onChange();
  });
  clear.addEventListener('click', () => {
    state[id] = emptyValue;
    input.value = '';
    $(`${id}-info`).textContent = emptyText;
    clear.hidden = true;
    onChange();
  });
}

/** With the USB cable in, the page acts as the PC: the folder changes under the running player. */
function changeInternal() {
  if (state.running && $('usb').getAttribute('aria-pressed') === 'true') {
    worker.postMessage({ type: 'internal-swap', files: state.internal });
    say('Contenu remplacé : débranche le câble USB pour que le lecteur le relise.');
    return;
  }
  start();
}

bindFolder('internal', 'Vide', [], changeInternal);
bindFolder('sd', 'Pas de carte', null, changeCard);

/**
 * A page published with a firmware next to it (the minirust site does this with its latest
 * release) starts that one, unless a firmware was already chosen. `default-firmware.json`
 * names it: `{ "name": "MINIRUST.IMG", "url": "firmware/MINIRUST.IMG.gz", "version": "0.1.0" }`,
 * the image gzipped. Without that file, the page waits for a firmware as before.
 */
async function loadDefaultFirmware() {
  let info;
  try {
    const answer = await fetch('default-firmware.json', { cache: 'no-cache' });
    if (!answer.ok) return;
    info = await answer.json();
  } catch {
    return;
  }
  say(`Chargement de minirust ${info.version}…`);
  try {
    const answer = await fetch(info.url);
    if (!answer.ok) throw new Error(answer.statusText);
    const image = await new Response(answer.body.pipeThrough(new DecompressionStream('gzip'))).blob();
    if (state.firmware) return;
    $('welcome-version').textContent = `minirust ${info.version}`;
    $('welcome').hidden = false;
    await chooseFirmware(new File([image], info.name), true);
    start();
  } catch (error) {
    say(`Le firmware par défaut n'a pas pu être chargé (${error.message}) : dépose un firmware .IMG.`, true);
  }
}

// The welcome button fills the microSD card: no capacity limit there, unlike the internal memory.
$('welcome-music').addEventListener('change', () => {
  const input = $('welcome-music');
  const { files, label, skipped } = readFolder(input);
  if (!files.length) return;
  state.sd = files;
  $('sd-info').textContent = describe(files, label, skipped);
  $('sd-clear').hidden = false;
  if (state.running) changeCard();
  else start();
});

loadDefaultFirmware();

for (const radio of document.querySelectorAll('input[name=model]')) {
  radio.addEventListener('change', start);
}
$('restart').addEventListener('click', start);
$('volume').addEventListener('input', (e) => {
  sound.volume = Number(e.target.value);
  if (sound.gain) sound.gain.gain.value = sound.volume;
});
$('reset').addEventListener('click', () => {
  if (confirm('Effacer les réglages et données enregistrés et repartir de zéro ?')) {
    worker.postMessage({ type: 'clear' });
  }
});
