// Telemetry view: this radio's own sensors (battery, temperatures, humidity, pressure, ...),
// read by the logger every 10 minutes. Layout after the Meshtastic app's environment screen:
// time-range buttons, then charts, then the newest readings as a list. Unlike that screen,
// each measurement gets its own small chart: one scale per chart, never two units on one axis.

import { fullyLoggedIn, onAuthChange, post } from './auth.js';
import { esc } from './chat.js';

const $ = (sel) => document.querySelector(sel);
const REFRESH_MS = 60_000;
const RANGES = [['1h', '1H'], ['24h', '24H'], ['1w', '1W'], ['2w', '2W'], ['1m', '1M'], ['all', 'All']];
let range = '24h';
let profile = null; // 12-hex node prefix from #telemetry/<prefix>; null = this radio
let data = null;
let timer = null;
let visible = false;
let reading = { busy: false, msg: '', error: false };

// ------------------------------------------------------------------ names and units

const NAMES = {
  storage_used: 'Storage used',
  voltage: 'Voltage',
  temperature: 'Temperature',
  humidity: 'Humidity',
  pressure: 'Air pressure',
  altitude: 'Altitude',
  analog_input: 'Analog input',
  analog_output: 'Analog output',
  generic: 'Generic sensor',
  luminosity: 'Light',
  current: 'Current',
  power: 'Power',
  percentage: 'Percentage',
  concentration: 'Concentration',
};

// Channel 1 is the radio itself (MeshCore puts its battery voltage and chip temperature there);
// channel 0 is what the logger adds (storage); 2+ are attached sensors.
function label(s, all) {
  if (s.channel === 1 && s.metric === 'voltage') return 'Battery';
  if (s.channel === 1 && s.metric === 'temperature') return 'Radio chip temperature';
  const base = NAMES[s.metric] || s.metric.replace(/_/g, ' ');
  const twins = all.filter((o) => o.metric === s.metric && o.channel > 1).length;
  return twins > 1 ? `${base} (sensor ${s.channel})` : base;
}

const isTemp = (s) => s.unit === '°C';
const cToF = (c) => (c * 9) / 5 + 32;

// The value a chart plots (temperatures in °F, the unit used on this site's map in miles).
const plotValue = (s, v) => (isTemp(s) ? cToF(v) : v);
const plotUnit = (s) => (isTemp(s) ? '°F' : s.unit);

const DECIMALS = { voltage: 2, current: 3, pressure: 1, humidity: 1, temperature: 1, storage_used: 0, altitude: 0, generic: 0 };
function fmt(s, v, withBoth = false) {
  if (v == null) return '-';
  const d = DECIMALS[s.metric] ?? 1;
  if (isTemp(s)) return withBoth ? `${cToF(v).toFixed(1)} °F / ${v.toFixed(1)} °C` : `${cToF(v).toFixed(1)} °F`;
  return `${v.toFixed(d)}${s.unit ? (s.unit === '%' ? '%' : ` ${s.unit}`) : ''}`;
}

// Rough charge level of a single lithium cell from its voltage (no load). An estimate only:
// the curve depends on the cell, its temperature and the load.
const LIPO = [[3.0, 0], [3.3, 5], [3.6, 20], [3.7, 40], [3.8, 60], [3.9, 75], [4.0, 85], [4.1, 91], [4.2, 100]];
function batteryPct(v) {
  if (v <= LIPO[0][0]) return 0;
  for (let i = 1; i < LIPO.length; i++) {
    const [v1, p1] = LIPO[i];
    const [v0, p0] = LIPO[i - 1];
    if (v <= v1) return Math.round(p0 + ((v - v0) / (v1 - v0)) * (p1 - p0));
  }
  return 100;
}

// For the map's node card: readings as [label, text] pairs, named the same way as on this page.
export function describeReadings(values) {
  return values.map((v) => [label(v, values), fmt(v, v.value, true)]);
}

function ago(ts) {
  if (!ts) return 'never';
  const s = Date.now() / 1000 - ts;
  if (s < 60) return 'just now';
  for (const [u, n] of [['d', 86400], ['h', 3600], ['min', 60]]) if (s >= n) return `${Math.round(s / n)} ${u} ago`;
}

// ------------------------------------------------------------------ chart

let W = 640; // set to the chart's on-screen width at each render, so text is never stretched
const H = 150;

// Width available to one chart: the page, minus its padding, split into one or two columns
// (matching .t-charts in app.css), minus the card's own padding.
function measureWidth() {
  const el = $('#telemetry');
  const pad = matchMedia('(max-width: 600px)').matches ? 12 : 16;
  const inner = el.clientWidth - 2 * pad;
  const cols = inner >= 850 ? 2 : 1;
  W = Math.max(260, Math.floor((inner - (cols - 1) * 10) / cols - 26));
}
const PAD = { l: 52, r: 12, t: 10, b: 24 };

// Smallest vertical span per measurement (in the plotted unit), so sensor noise is not blown up
// to fill the chart and a steady reading looks steady.
const MIN_SPAN = { voltage: 0.1, temperature: 2, humidity: 4, pressure: 4, altitude: 10, storage_used: 5, current: 0.05 };
function niceRange(lo, hi, metric) {
  const min = MIN_SPAN[metric] ?? Math.max(Math.abs(hi) * 0.05, 1);
  if (hi - lo < min) {
    const mid = (lo + hi) / 2;
    return [mid - min / 2, mid + min / 2];
  }
  const pad = (hi - lo) * 0.1;
  return [lo - pad, hi + pad];
}

function timeTicks(t0, t1) {
  const span = t1 - t0;
  // Within 12 h the time alone is clear; up to 2 days the weekday tells today from yesterday.
  const fmtT = span <= 12 * 3600
    ? new Intl.DateTimeFormat(undefined, { hour: 'numeric', minute: '2-digit' })
    : span <= 2 * 86400
      ? new Intl.DateTimeFormat(undefined, { weekday: 'short', hour: 'numeric' })
      : new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' });
  const steps = W < 420 ? [0, 0.5, 1] : [0, 0.25, 0.5, 0.75, 1]; // fewer labels on a phone
  return steps.map((f) => {
    const t = t0 + f * span;
    return { t, text: fmtT.format(new Date(t * 1000)), last: f === 1 };
  });
}

function chartSvg(s, idx) {
  const pts = s.points.map(([t, v]) => [t, plotValue(s, v)]);
  const t0 = data.from;
  const t1 = data.to;
  const vals = pts.map((p) => p[1]);
  const [lo, hi] = niceRange(Math.min(...vals), Math.max(...vals), s.metric);
  const x = (t) => PAD.l + ((t - t0) / (t1 - t0 || 1)) * (W - PAD.l - PAD.r);
  const y = (v) => PAD.t + (1 - (v - lo) / (hi - lo)) * (H - PAD.t - PAD.b);
  // Break the line where readings are missing (logger stopped, radio away), instead of
  // drawing a straight line across the gap.
  const gap = Math.max(data.interval_s, data.bucket_s) * 2.5;
  let d = '';
  pts.forEach(([t, v], i) => {
    const move = i === 0 || t - pts[i - 1][0] > gap;
    d += `${move ? 'M' : 'L'}${x(t).toFixed(1)},${y(v).toFixed(1)}`;
  });
  // Lone points (a reading between two gaps) get a dot so they are visible.
  const lone = pts.filter(([t], i) => (i === 0 || t - pts[i - 1][0] > gap) && (i === pts.length - 1 || pts[i + 1][0] - t > gap));
  const grid = [lo + (hi - lo) * 0.1, (lo + hi) / 2, hi - (hi - lo) * 0.1];
  const d0 = DECIMALS[s.metric] ?? 1;
  return `<svg class="tchart" viewBox="0 0 ${W} ${H}" width="${W}" height="${H}" data-i="${idx}" role="img"
      aria-label="${esc(label(s, data.series))} over the selected range">
    ${grid.map((g) => `<line class="grid" x1="${PAD.l}" x2="${W - PAD.r}" y1="${y(g)}" y2="${y(g)}"/>
      <text class="ylab" x="${PAD.l - 6}" y="${y(g) + 4}" text-anchor="end">${g.toFixed(Math.min(d0, 2))}</text>`).join('')}
    ${timeTicks(t0, t1).map((k, i) => `<text class="xlab" x="${x(k.t)}" y="${H - 6}" text-anchor="${i === 0 ? 'start' : k.last ? 'end' : 'middle'}">${esc(k.text)}</text>`).join('')}
    <path class="line" d="${d}"/>
    ${lone.map(([t, v]) => `<circle class="dot" cx="${x(t)}" cy="${y(v)}" r="3"/>`).join('')}
    <line class="cross" y1="${PAD.t}" y2="${H - PAD.b}" visibility="hidden"/>
    <circle class="hover" r="4" visibility="hidden"/>
  </svg>`;
}

// Hover / touch: nearest reading in time, with a crosshair and its value.
function onPointer(e) {
  const svg = e.target.closest('svg.tchart');
  if (!svg || !data) return;
  const s = data.series[Number(svg.dataset.i)];
  const box = svg.getBoundingClientRect();
  const fx = ((e.clientX - box.left) / box.width) * W;
  const t = data.from + ((fx - PAD.l) / (W - PAD.l - PAD.r)) * (data.to - data.from);
  let best = null;
  for (const p of s.points) if (!best || Math.abs(p[0] - t) < Math.abs(best[0] - t)) best = p;
  if (!best) return;
  const vals = s.points.map((p) => plotValue(s, p[1]));
  const [lo, hi] = niceRange(Math.min(...vals), Math.max(...vals), s.metric);
  const px = PAD.l + ((best[0] - data.from) / (data.to - data.from || 1)) * (W - PAD.l - PAD.r);
  const py = PAD.t + (1 - (plotValue(s, best[1]) - lo) / (hi - lo)) * (H - PAD.t - PAD.b);
  const cross = svg.querySelector('.cross');
  cross.setAttribute('x1', px);
  cross.setAttribute('x2', px);
  cross.setAttribute('visibility', 'visible');
  const dot = svg.querySelector('.hover');
  dot.setAttribute('cx', px);
  dot.setAttribute('cy', py);
  dot.setAttribute('visibility', 'visible');
  const tip = svg.parentElement.querySelector('.ttip');
  const when = new Date(best[0] * 1000).toLocaleString(undefined, { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' });
  tip.innerHTML = `<b>${esc(fmt(s, best[1], true))}</b> <span class="muted">${esc(when)}${data.bucket_s > data.interval_s * 1.5 ? ' (average)' : ''}</span>`;
  tip.hidden = false;
}

function onLeave(e) {
  const svg = e.target.closest('svg.tchart');
  if (!svg) return;
  svg.querySelector('.cross').setAttribute('visibility', 'hidden');
  svg.querySelector('.hover').setAttribute('visibility', 'hidden');
  svg.parentElement.querySelector('.ttip').hidden = true;
}

// ------------------------------------------------------------------ page

function render() {
  const el = $('#telemetry');
  measureWidth();
  if (!data) {
    el.innerHTML = '<p class="muted">Loading…</p>';
    return;
  }
  const series = data.series;
  const battery = series.find((s) => s.channel === 1 && s.metric === 'voltage');
  const n = data.node;
  const every = Math.round(data.interval_s / 60);
  const about = n.self
    ? `This radio's own sensors, read every ${every} minutes over the logger's link (no radio airtime).`
    : n.watched
      ? `Logged: asked over the mesh every ${every} minutes. It answers only while it allows telemetry requests.`
      : 'Not logged any more; the history below is kept.';
  const profiles = data.profiles.length > 1
    ? `<label class="t-profile"><span class="muted small">Show</span> <select id="t-profile">${data.profiles
        .map((p) => `<option value="${esc(p.self ? '' : p.node)}" ${p.node === n.node ? 'selected' : ''}>${esc(p.name)}${
          p.self ? ' (this radio)' : p.watched ? '' : ' (stopped)'}</option>`).join('')}</select></label>`
    : '';
  const buttons = !fullyLoggedIn() ? ''
    : n.self
      ? `<button class="btn" id="t-read" ${reading.busy ? 'disabled' : ''}>${reading.busy ? 'Reading…' : 'Read now'}</button>`
      : `<button class="btn" id="t-read" ${reading.busy ? 'disabled' : ''}>${reading.busy ? 'Asking…' : 'Request now'}</button>` +
        ` <button class="btn" id="t-watch">${n.watched ? 'Stop logging' : 'Log every hour'}</button>`;
  const head =
    profiles +
    `<header class="t-head"><div><h2>${esc(n.name || 'This radio')}</h2>` +
    `<div class="muted small">${esc(about)} Last reading ${esc(ago(data.last_at))}.</div></div>` +
    `<div class="t-btns">${buttons}</div></header>` +
    (reading.msg ? `<p class="small ${reading.error ? 'error-text' : 'muted'}">${esc(reading.msg)}</p>` : '') +
    `<div class="t-ranges" role="group" aria-label="Time range">${RANGES.map(([k, l]) =>
      `<button class="${k === range ? 'active' : ''}" data-range="${k}" aria-pressed="${k === range}">${k === range ? '✓ ' : ''}${l}</button>`).join('')}</div>`;

  if (!data.last_at) {
    el.innerHTML = head + (n.self
      ? `<p class="muted">No readings yet. The logger reads the radio's sensors every ${every} minutes, ` +
        'the first one a minute after it starts.</p>'
      : '<p class="muted">No readings logged yet. The first request goes out within a minute of starting to log; ' +
        'nothing is stored if the node does not answer.</p>');
    return;
  }

  // Most useful first: battery, then the environment, then the radio's own details.
  const rank = (s) => {
    if (s === battery) return 0;
    const i = ['temperature', 'humidity', 'pressure'].indexOf(s.metric);
    if (i >= 0 && s.channel > 1) return 1 + i;
    if (s.channel === 1) return 10;
    return s.metric === 'storage_used' ? 30 : 20;
  };
  const order = [...series].sort((a, b) => rank(a) - rank(b) || a.channel - b.channel);
  const tiles = order
    .filter((s) => s.latest)
    .map((s) => {
      const extra = s === battery ? `<span class="muted"> ≈${batteryPct(s.latest.value)}%</span>` : '';
      return `<div class="t-tile"><span class="muted small">${esc(label(s, series))}</span><b>${esc(fmt(s, s.latest.value))}</b>${extra}</div>`;
    })
    .join('');

  const charts = order
    .map((s) => {
      const i = series.indexOf(s);
      const body = s.points.length
        ? chartSvg(s, i) + '<div class="ttip small" hidden></div>'
        : '<p class="muted small">No readings in this range.</p>';
      return `<section class="card t-chart"><h3>${esc(label(s, series))} <span class="muted small">${esc(plotUnit(s))}</span></h3>${body}</section>`;
    })
    .join('');

  const when = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' });
  const list = data.readings
    .map((r) => {
      const vals = r.values
        .map((v) => {
          const s = series.find((o) => o.channel === v.channel && o.metric === v.metric) || v;
          return `<span><span class="muted">${esc(label(s, series))}</span> ${esc(fmt(v, v.value))}</span>`;
        })
        .join('');
      return `<div class="card t-reading"><b>${esc(when.format(new Date(r.at * 1000)))}</b><div class="t-vals">${vals}</div></div>`;
    })
    .join('');

  el.innerHTML =
    head +
    `<div class="t-tiles">${tiles}</div>` +
    `<div class="t-charts">${charts}</div>` +
    `<h3 class="t-sub">Latest readings</h3>` +
    `<p class="muted small">Battery charge (≈%) is estimated from the voltage of a single lithium cell.</p>` +
    `<div class="t-list">${list}</div>`;
}

async function load() {
  clearTimeout(timer);
  try {
    const res = await fetch(`api/telemetry?range=${range}${profile ? `&node=${profile}` : ''}`);
    if (!res.ok) throw new Error(`api/telemetry returned ${res.status}`);
    data = await res.json();
  } catch (e) {
    console.error(e);
  }
  if (visible) render();
  if (visible) timer = setTimeout(load, REFRESH_MS);
}

async function readNow() {
  reading = { busy: true, msg: '', error: false };
  render();
  try {
    const remote = data && !data.node.self;
    const r = await post('api/radio/telemetry', remote ? { key: data.node.key } : {});
    let j = { status: 'queued' };
    // A node elsewhere on the mesh can take a while to answer (the listener waits at least 20 s).
    for (let i = 0; i < (remote ? 60 : 20) && (j.status === 'queued' || j.status === 'running'); i++) {
      await new Promise((res) => setTimeout(res, 1000));
      const res = await fetch(`api/radio/job?id=${r.id}`);
      if (res.ok) j = await res.json();
    }
    if (j.status === 'done' && remote && !(j.readings || []).length)
      reading = { busy: false, msg: 'It answered, but shared no readings.', error: false };
    else if (j.status === 'done') reading = { busy: false, msg: '✓ New reading stored.', error: false };
    else if (j.status === 'failed') reading = { busy: false, msg: `✗ ${j.error}`, error: true };
    else reading = { busy: false, msg: 'Queued; the radio is busy. It will appear shortly.', error: false };
  } catch (e) {
    reading = { busy: false, msg: `✗ ${e.message}`, error: true };
  }
  await load();
}

$('#telemetry').addEventListener('click', (e) => {
  const r = e.target.closest('[data-range]');
  if (r) {
    range = r.dataset.range;
    return load();
  }
  if (e.target.closest('#t-read')) readNow();
  if (e.target.closest('#t-watch') && data?.node.key) {
    post('api/telemetry/watch', { key: data.node.key, on: !data.node.watched })
      .then(load)
      .catch((err) => {
        reading = { busy: false, msg: `✗ ${err.message}`, error: true };
        render();
      });
  }
});
$('#telemetry').addEventListener('change', (e) => {
  if (e.target.id === 't-profile') location.hash = e.target.value ? `#telemetry/${e.target.value}` : '#telemetry';
});

// #telemetry/<12-hex prefix> picks whose telemetry is shown.
export function onTelemetryHashChange() {
  const m = location.hash.match(/^#telemetry\/([0-9a-f]{12})$/);
  const next = m ? m[1] : null;
  if (next === profile && data) return;
  profile = next;
  reading = { busy: false, msg: '', error: false };
  data = null;
  render();
  load();
}
$('#telemetry').addEventListener('pointermove', onPointer);
$('#telemetry').addEventListener('pointerdown', onPointer);
$('#telemetry').addEventListener('pointerleave', onLeave, true);

onAuthChange(() => visible && render());
let resizeTimer = null;
addEventListener('resize', () => {
  clearTimeout(resizeTimer);
  resizeTimer = setTimeout(() => visible && data && render(), 150);
});

export function showTelemetry() {
  visible = true;
  onTelemetryHashChange();
  if (data) {
    render();
    load();
  }
}

export function hideTelemetry() {
  visible = false;
  clearTimeout(timer);
}

