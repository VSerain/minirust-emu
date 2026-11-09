// Task manager: one small chart per resource, each on its own scale.
const HISTORY = 120; // 60 s at two reports per second
const SVG = 'http://www.w3.org/2000/svg';

const percent = (v) => `${v.toFixed(0)} %`;
const count = (v) => (v >= 1000 ? `${(v / 1000).toFixed(1)} k/s` : `${v.toFixed(0)} /s`);

const CHARTS = [
  { id: 'core0', title: 'Cœur 0 · système', max: 100, format: percent, value: (r) => r.core0 + r.spin0,
    note: (r) => `dont ${r.spin0.toFixed(0)} % d'attente active` },
  { id: 'core1', title: 'Cœur 1 · décodage', max: 100, format: percent, value: (r) => r.core1 + r.spin1,
    note: (r) => (r.core1On ? `dont ${r.spin1.toFixed(0)} % d'attente active` : 'à l’arrêt') },
  { id: 'ram0', title: 'RAM système', max: 100, format: percent, value: (r) => (r.ram0 * 100) / r.ram0Total,
    note: (r) => `${r.ram0} Ko sur ${r.ram0Total} Ko` },
  { id: 'ram1', title: 'RAM du cœur 1', max: 100, format: percent, value: (r) => (r.ram1 * 100) / r.ram1Total,
    note: (r) => `${r.ram1} Ko sur ${r.ram1Total} Ko` },
  { id: 'io', title: 'Stockage', format: count, value: (r) => r.reads + r.writes,
    note: (r) => `${r.reads.toFixed(0)} lectures, ${r.writes.toFixed(0)} écritures de secteurs` },
  { id: 'irq', title: 'Interruptions', format: count, value: (r) => r.irq,
    note: (r) => `${r.mail.toFixed(0)} messages entre cœurs` },
];

const HARDWARE = [
  ['Images écran', (r) => r.frames],
  ['Blocs DMA', (r) => r.dma],
  ['Jobs IMDCT + synthèse MP3', (r) => r.mp3],
  ['Jobs LPC FLAC', (r) => r.lpc],
  ['Échantillons audio', (r) => r.audio],
];

const scaleMax = (chart, values) => chart.max ?? Math.max(1, ...values) * 1.15;

function buildChart(chart) {
  const card = document.createElement('article');
  card.className = 'chart';
  card.innerHTML = `<header><h3>${chart.title}</h3><strong>–</strong></header><small></small>`;
  const svg = document.createElementNS(SVG, 'svg');
  svg.setAttribute('viewBox', `0 0 ${HISTORY - 1} 100`);
  svg.setAttribute('preserveAspectRatio', 'none');
  svg.setAttribute('role', 'img');
  svg.setAttribute('aria-label', chart.title);
  const make = (name, cls) => {
    const el = document.createElementNS(SVG, name);
    el.setAttribute('class', cls);
    svg.append(el);
    return el;
  };
  const base = make('line', 'grid');
  base.setAttribute('x1', 0);
  base.setAttribute('x2', HISTORY - 1);
  base.setAttribute('y1', 99.5);
  base.setAttribute('y2', 99.5);
  chart.area = make('polygon', 'fill');
  chart.path = make('polyline', 'line');
  chart.cursor = make('line', 'cursor');
  chart.cursor.setAttribute('y1', 0);
  chart.cursor.setAttribute('y2', 100);
  chart.cursor.style.display = 'none';
  card.append(svg);
  chart.value_el = card.querySelector('strong');
  chart.note_el = card.querySelector('small');
  chart.samples = [];
  chart.hover = null;
  svg.addEventListener('pointermove', (e) => {
    const box = svg.getBoundingClientRect();
    chart.hover = Math.round(((e.clientX - box.left) / box.width) * (HISTORY - 1));
    paint(chart);
  });
  svg.addEventListener('pointerleave', () => {
    chart.hover = null;
    paint(chart);
  });
  document.getElementById('charts').append(card);
}

function paint(chart) {
  const { samples } = chart;
  if (samples.length === 0) return;
  const values = samples.map((s) => s.value);
  const top = scaleMax(chart, values);
  const first = HISTORY - samples.length;
  const points = values.map((v, i) => `${first + i},${(100 - (v / top) * 98).toFixed(2)}`);
  chart.path.setAttribute('points', points.join(' '));
  chart.area.setAttribute('points', `${first},100 ${points.join(' ')} ${HISTORY - 1},100`);
  const index = chart.hover === null ? samples.length - 1 : chart.hover - first;
  const shown = samples[Math.min(Math.max(index, 0), samples.length - 1)];
  chart.value_el.textContent = chart.format(shown.value);
  chart.note_el.textContent = chart.hover === null ? shown.note
    : `il y a ${((samples.length - 1 - Math.max(index, 0)) / 2).toFixed(0)} s · ${shown.note}`;
  chart.cursor.style.display = chart.hover === null ? 'none' : '';
  if (chart.hover !== null) {
    chart.cursor.setAttribute('x1', chart.hover);
    chart.cursor.setAttribute('x2', chart.hover);
  }
}

function rows(target, items) {
  target.replaceChildren(...items.map((cells) => {
    const tr = document.createElement('tr');
    cells.forEach(([text, numeric]) => {
      const td = document.createElement('td');
      td.textContent = text;
      if (numeric) td.className = 'num';
      tr.append(td);
    });
    return tr;
  }));
}

CHARTS.forEach(buildChart);

window.showMonitor = (report) => {
  document.getElementById('clock').textContent = `${report.mhz} MHz`;
  for (const chart of CHARTS) {
    chart.samples.push({ value: chart.value(report), note: chart.note(report) });
    if (chart.samples.length > HISTORY) chart.samples.shift();
    paint(chart);
  }
  rows(document.getElementById('tasks'), report.tasks.map((t) => [[t.name], [String(t.core)], [`${t.cpu.toFixed(0)} %`, true]]));
  rows(document.getElementById('bluetooth'), report.bt.map((f) => [[f.out ? 'vers module' : 'du module'], [f.text]]));
  rows(document.getElementById('hardware'), HARDWARE.map(([name, get]) => [[name], [get(report).toFixed(0), true]]));
};
