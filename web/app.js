// Mesh reach map. Map setup ported from taco-analyzer src/routes/map/+page.svelte:
// MapLibre v6 + self-hosted Protomaps PMTiles, fonts and sprites. No third-party tile server.
//
// maplibre-gl v6 has named exports only; there is no default export.
import * as ml from './vendor/maplibre-gl.mjs';
import { layoutRoute } from './route-layout.js';
import { hideChat, onChatHashChange, showChat } from './chat.js';
import { fullyLoggedIn, initAuth, onAuthChange, post } from './auth.js';
import { hideSettings, initSettings, showSettings } from './settings.js';
import { describeReadings, hideTelemetry, onTelemetryHashChange, showTelemetry } from './telemetry.js';

// MapLibre v6 loads its worker relative to its own bundle unless told otherwise. Must be
// set before the first Map is constructed (taco-analyzer hit this as net::ERR_FAILED).
ml.setWorkerUrl(new URL('./vendor/maplibre-gl-worker.mjs', import.meta.url).href);

const REFRESH_MS = 60_000;
const BASEMAP = 'pmtiles:///tiles/basemap.pmtiles';
const css = getComputedStyle(document.documentElement);
const cssVar = (n) => css.getPropertyValue(n).trim();
const TYPE_COLORS = { repeater: cssVar('--repeater'), chat: cssVar('--chat'), room: cssVar('--room'), sensor: cssVar('--sensor') };
const LINK_COLOR = cssVar('--link');
const ACCENT = cssVar('--accent');
const DARK = matchMedia('(prefers-color-scheme: dark)').matches;

const $ = (sel) => document.querySelector(sel);

// Node names, routes and messages come from other people's radios: always escape.
const esc = (s) =>
  String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);

function ago(ts) {
  if (!ts) return '-';
  const s = Date.now() / 1000 - ts;
  if (s < 60) return 'just now';
  for (const [u, n] of [['d', 86400], ['h', 3600], ['m', 60]]) if (s >= n) return `${Math.round(s / n)}${u} ago`;
}

function typeBadge(t) {
  return `<span class="type" style="background:${TYPE_COLORS[t] || '#6b7280'}">${esc(t)}</span>`;
}

function routeText(n) {
  if (n.source === 'contacts' && !n.route_known) return "from the radio's contact list (route unknown)";
  const route = n.route.length ? `${esc(n.name)} → ${n.route.map(esc).join(' → ')} → you` : 'direct';
  return n.source === 'contacts' ? `${route} <i>(contact list)</i>` : n.route.length ? route : 'heard directly';
}

const fc = (features) => ({ type: 'FeatureCollection', features });

let map, popup, data = null;
let selected = null; // { key, detail, routeIdx }
// The route card opens small (name and one summary line); "…" shows the route, the trace
// button and the rest. Stays open across refreshes of the same node; a new node starts small.
let cardExpanded = false;
// Expanded card: which tab (Message | Route | Telemetry). Kept across nodes, so checking several
// nodes' telemetry stays one tap each. Message exists only for companions (repeaters and room
// servers do not take direct messages); for other nodes the card falls back to Route.
let cardTab = 'message';
const dmCache = new Map(); // key -> { at, thread } recent DMs for the Message tab

// ------------------------------------------------------------------ overview layers

function nodeFeatures(d) {
  return fc(
    d.nodes.map((n) => ({
      type: 'Feature',
      geometry: { type: 'Point', coordinates: [n.lon, n.lat] },
      properties: { pubkey: n.pubkey, name: n.name, type: n.type, color: TYPE_COLORS[n.type] || '#6b7280' },
    })),
  );
}

function linkFeatures(d) {
  const max = Math.max(1, ...d.links.map((l) => l.count));
  return fc(
    d.links.map((l) => ({
      type: 'Feature',
      geometry: { type: 'LineString', coordinates: [l.a, l.b] },
      properties: { count: l.count, weight: Math.log1p(l.count) / Math.log1p(max) },
    })),
  );
}

function homeFeature(d) {
  return fc(d.home ? [{ type: 'Feature', geometry: { type: 'Point', coordinates: [d.home.lon, d.home.lat] }, properties: {} }] : []);
}

// ------------------------------------------------------------------ route view

const HOP_TEXT = {
  located: 'repeater',
  'no-location': 'repeater, location not shared',
  ambiguous: 'several repeaters share this ID',
  unknown: 'repeater not heard advertising yet',
};

function hopLabel(h) {
  if (h.status === 'ambiguous') return h.names.join(' | ');
  if (h.names.length) return h.names[0];
  return `#${h.hash}`;
}

// The stops of one route, origin first and home last, ready for layoutRoute().
function routeStops(detail, route) {
  const n = detail.node;
  const stops = [
    { kind: 'origin', label: n.name || n.pubkey.slice(0, 12), status: n.lat == null ? 'no-location' : 'located', lat: n.lat, lon: n.lon, sub: n.lat == null ? 'location not shared' : n.node_type },
    ...route.hops.map((h, i) => ({ kind: 'hop', n: i + 1, label: hopLabel(h), status: h.status, lat: h.lat, lon: h.lon, sub: `${HOP_TEXT[h.status]} · ID ${h.hash}` })),
  ];
  if (detail.home) stops.push({ kind: 'home', label: 'you', status: 'located', lat: detail.home.lat, lon: detail.home.lon, sub: 'listening node' });
  return layoutRoute(stops);
}

function routeFeatures(stops) {
  const lines = [];
  for (let i = 0; i + 1 < stops.length; i++) {
    const a = stops[i], b = stops[i + 1];
    if (a.lat == null || b.lat == null) continue;
    lines.push({
      type: 'Feature',
      geometry: { type: 'LineString', coordinates: [[a.lon, a.lat], [b.lon, b.lat]] },
      // A leg touching a black box is drawn dashed: we know the order, not the geometry.
      properties: { dashed: a.placed || b.placed },
    });
  }
  const points = stops
    .filter((s) => s.lat != null && s.kind !== 'home')
    .map((s) => ({
      type: 'Feature',
      geometry: { type: 'Point', coordinates: [s.lon, s.lat] },
      properties: { kind: s.kind, placed: s.placed, label: s.kind === 'hop' ? `${s.n}. ${s.label}` : s.label },
    }));
  return { lines: fc(lines), points: fc(points) };
}

function drawRoute() {
  if (!selected?.detail) {
    map.getSource('route-lines').setData(fc([]));
    map.getSource('route-points').setData(fc([]));
    return null;
  }
  const route = selected.detail.routes[selected.routeIdx];
  if (!route) return null;
  const stops = routeStops(selected.detail, route);
  const f = routeFeatures(stops);
  map.getSource('route-lines').setData(f.lines);
  map.getSource('route-points').setData(f.points);
  return stops;
}

function renderRouteCard() {
  const card = $('#route-card');
  if (!selected?.detail) {
    card.hidden = true;
    return;
  }
  const { node, routes } = selected.detail;
  const route = routes[selected.routeIdx];
  const where = node.miles != null ? `${node.miles} mi ${esc(node.dir)}` : 'location not shared';
  const tabs = routes
    .map(
      (r, i) =>
        `<button data-route="${i}" class="${i === selected.routeIdx ? 'active' : ''}" title="heard ${r.heard}x, last ${ago(r.last_heard)}">` +
        `${r.hops.length === 0 ? 'direct' : `${r.hops.length} hop${r.hops.length === 1 ? '' : 's'}`} · ${r.source === 'contacts' ? 'contact list' : `${r.heard}x`}</button>`,
    )
    .join('');
  let body = '';
  if (route) {
    const stops = routeStops(selected.detail, route);
    body =
      `<ol class="hops">` +
      stops
        .map(
          (s) =>
            `<li class="${s.kind} ${s.placed ? 'blackbox' : ''}"><span class="mark"></span>` +
            `<div><b>${esc(s.kind === 'hop' ? s.label : s.label)}</b><div class="muted">${esc(s.sub || '')}${s.placed && s.kind !== 'home' ? ' · drawn at a stand-in position' : ''}</div></div></li>`,
        )
        .join('') +
      `</ol>` +
      (route.source === 'contacts'
        ? `<p class="muted small">The route the radio uses to reach this node, from its contact list (synced ${ago(route.last_heard)}). Not yet heard live.</p>`
        : `<p class="muted small">Heard ${route.heard}x over this route · best SNR ${route.best_snr ?? '-'} · last ${ago(route.last_heard)}</p>`);
  } else {
    body = `<p class="muted">No advert receptions recorded for this node.</p>`;
  }
  const hopsText = route ? (route.hops.length === 0 ? 'direct' : `${route.hops.length} hop${route.hops.length === 1 ? '' : 's'}`) : '? hops';
  const heardText = node.receptions === 0 && node.from_contacts ? 'contact list, not heard live yet' : `heard ${ago(node.last_heard)}`;
  card.classList.toggle('expanded', cardExpanded);
  const tab = cardTabs(node).some(([k]) => k === cardTab) ? cardTab : 'route';
  card.innerHTML =
    `<div class="card-head"><div><b>${esc(node.name || node.pubkey.slice(0, 12))}</b>${typeBadge(node.node_type)}` +
    `<div class="muted small">${where} · ${hopsText} · ${heardText}</div></div>` +
    `<div class="card-btns"><button class="more" title="${cardExpanded ? 'Less' : 'More: messages, route, telemetry'}" aria-expanded="${cardExpanded}">…</button>` +
    `<button class="close" title="close">×</button></div></div>` +
    (cardExpanded
      ? `<div class="muted small">${
          node.receptions === 0 && node.from_contacts ? `last advert ${ago(node.last_heard)}` : `first heard ${ago(node.first_heard)}`
        }</div>` +
        `<div class="card-tabs" role="tablist">` +
        cardTabs(node)
          .map(([k, l]) => `<button role="tab" data-ctab="${k}" aria-selected="${tab === k}" class="${tab === k ? 'active' : ''}">${l}</button>`)
          .join('') +
        `</div>` +
        (tab === 'message'
          ? messageHtml(node)
          : tab === 'route'
            ? (routes.length > 1 ? `<div class="route-tabs">${tabs}</div>` : '') + body + routeJobHtml(selected.detail)
            : telemetryHtml(selected.detail))
      : '');
  card.hidden = false;
}

function cardTabs(node) {
  return [...(node.node_type === 'chat' ? [['message', 'Message']] : []), ['route', 'Route'], ['telemetry', 'Telemetry']];
}

// Message tab: the last few direct messages with this node, and the way into the conversation.
function messageHtml(node) {
  const prefix = node.pubkey.slice(0, 12);
  const name = node.name || 'this node';
  const cached = dmCache.get(node.pubkey);
  if (!cached || Date.now() - cached.at > 20_000) loadDms(node.pubkey, prefix);
  const msgs = (cached?.thread?.messages || []).slice(-3);
  const list = !cached?.thread
    ? '<p class="small muted">Loading…</p>'
    : msgs.length
      ? `<div class="dm-peek">${msgs.map((m) => `<div class="${m.mine ? 'mine' : ''}"><span class="muted small">${
          m.mine ? 'you' : esc(name)} · ${ago(m.received_at)}</span><div>${esc(m.text)}</div></div>`).join('')}</div>`
      : '<p class="small muted">No direct messages with this node yet.</p>';
  return `${list}<p><a class="btn primary" href="#chat/dm/${esc(prefix)}">${msgs.length ? 'Open conversation' : `Message ${esc(name)}`}</a></p>`;
}

async function loadDms(key, prefix) {
  dmCache.set(key, { at: Date.now(), thread: dmCache.get(key)?.thread ?? null, loading: true });
  try {
    const res = await fetch(`api/chat?dm=${prefix}`);
    const thread = res.ok ? await res.json() : { messages: [] }; // 404: no conversation yet
    dmCache.set(key, { at: Date.now(), thread });
  } catch {
    dmCache.set(key, { at: Date.now(), thread: { messages: [] } });
  }
  if (selected?.key === key && cardExpanded) renderRouteCard();
}

// ------------------------------------------------------------------ trace / find route

const snrClass = (snr) => (snr >= 5 ? 'good' : snr >= -5 ? 'ok' : 'weak');

function routeJobHtml(detail) {
  if (!fullyLoggedIn()) return '';
  const action = detail.node.route_action; // 'trace' (repeater, route known) or 'discover'
  const j = detail.route_job;
  const busy = j && (j.status === 'queued' || j.status === 'running');
  const label = busy ? (action === 'trace' ? 'Tracing…' : 'Finding route…') : action === 'trace' ? 'Trace route' : 'Find route';
  const help = action === 'trace'
    ? 'Sends a probe along the known route and back; each repeater reports how well it heard the previous one.'
    : 'Asks the node for its route (flooded request). After that, repeaters can be traced.';
  let result = '';
  if (j && busy) {
    result = `<p class="small muted">⏳ ${j.stage === 'sent' ? 'Sent, waiting for the answer…' : 'Waiting for the radio…'}</p>`;
  } else if (j && j.status === 'failed') {
    result = `<p class="small error-text">✗ ${esc(j.kind === 'trace' ? 'Trace' : 'Route search')} failed: ${esc(j.error)}</p>`;
  } else if (j && j.status === 'done' && j.legs) {
    result =
      `<p class="small muted">Trace ${ago(j.done_at)}: signal per link (SNR, dB)</p><ol class="legs">` +
      j.legs.map((l) => `<li><span>${esc(l.from)} → ${esc(l.to)}</span><b class="snr ${snrClass(l.snr)}">${l.snr}</b></li>`).join('') +
      '</ol>';
  } else if (j && j.status === 'done' && j.kind === 'discover') {
    const r = j.out_path;
    result = r == null
      ? `<p class="small muted">Route search ${ago(j.done_at)}: the node answered, but no route was returned.</p>`
      : `<p class="small">✓ Route found ${ago(j.done_at)}: ${r.length ? `you → ${r.map(esc).join(' → ')} → ${esc(detail.node.name || 'node')}` : 'direct, no repeaters'}</p>`;
  }
  if (j && j.status === 'done' && j.late_s) result += `<p class="small muted">The answer came late, after ${j.late_s} s.</p>`;
  return `<div class="route-job"><button class="btn primary" data-route-job title="${help}" ${busy ? 'disabled' : ''}>${label}</button>${result}</div>`;
}

// ------------------------------------------------------------------ telemetry (node card)
// Asking is a one-off: the answer is shown here and not stored. "Log every hour" stores it
// (and the answers after it) and adds the node to the Telemetry tab.

function telemetryHtml(detail) {
  const t = detail.telemetry;
  if (!t) return '';
  const prefix = detail.node.pubkey.slice(0, 12);
  const j = t.job;
  const busy = j && (j.status === 'queued' || j.status === 'running');
  let result = '';
  if (j && busy) result = `<p class="small muted">⏳ ${j.stage === 'sent' ? 'Asked, waiting for the answer…' : 'Waiting for the radio…'}</p>`;
  else if (j && j.status === 'failed') result = `<p class="small error-text">✗ ${esc(j.error)}</p>`;
  else if (j && j.status === 'done') {
    const rows = describeReadings(j.readings || []);
    result = rows.length
      ? `<p class="small muted">Answer ${ago(j.done_at)}${j.late_s ? ` (late, after ${j.late_s} s)` : ''}:</p>` +
        `<dl class="telem-vals">${rows.map(([k, v]) => `<dt>${esc(k)}</dt><dd>${esc(v)}</dd>`).join('')}</dl>`
      : `<p class="small muted">It answered ${ago(j.done_at)}, but shared no readings.</p>`;
  }
  const buttons = fullyLoggedIn()
    ? `<button class="btn" data-telem="ask" ${busy ? 'disabled' : ''}>${busy ? 'Asking…' : 'Request telemetry'}</button> ` +
      `<button class="btn" data-telem="log">${t.watched ? 'Stop logging' : 'Log every hour'}</button>`
    : '';
  const notes = [
    t.watched ? `Logged every ${Math.round((t.interval_s || 3600) / 60)} minutes.` : null,
    !t.in_contacts ? "Not in the radio's contact list at the last import; the radio can only ask its contacts." : null,
  ].filter(Boolean).map((x) => `<p class="small muted">${esc(x)}</p>`).join('');
  const link = t.watched || t.logged_readings
    ? `<p class="small"><a href="#telemetry/${esc(prefix)}">Open in the Telemetry tab</a></p>` : '';
  const loggedOut = fullyLoggedIn() ? '' : '<p class="small muted">Log in to ask this node for its telemetry.</p>';
  const intro = '<p class="small muted">Battery and sensors, if the node shares them. Asking does not store anything; ' +
    '"Log every hour" does, and adds it to the Telemetry tab.</p>';
  return `<div class="telem-box">${intro}<div class="telem-btns">${buttons}</div>${loggedOut}${result}${notes}${link}</div>`;
}

let telemTimer = null;
async function pollTelemetry(key) {
  clearTimeout(telemTimer);
  if (!selected || selected.key !== key) return;
  await select(key, { fly: false, keepRoute: true });
  const j = selected?.detail.telemetry?.job;
  if (j && (j.status === 'queued' || j.status === 'running')) telemTimer = setTimeout(() => pollTelemetry(key), 1500);
}

async function telemetryAction(what) {
  if (!selected) return;
  const key = selected.key;
  try {
    if (what === 'ask') await post('api/radio/telemetry', { key });
    else await post('api/telemetry/watch', { key, on: !selected.detail.telemetry.watched });
  } catch (e) {
    selected.detail.telemetry.job = { status: 'failed', error: e.message };
    return renderRouteCard();
  }
  pollTelemetry(key);
}

let routeJobTimer = null;
async function startRouteJob() {
  if (!selected) return;
  const key = selected.key;
  try {
    await post('api/radio/trace', { key });
  } catch (e) {
    selected.detail.route_job = { status: 'failed', kind: selected.detail.node.route_action, error: e.message };
    return renderRouteCard();
  }
  pollRouteJob(key);
}

async function pollRouteJob(key) {
  clearTimeout(routeJobTimer);
  if (!selected || selected.key !== key) return;
  await select(key, { fly: false, keepRoute: true }); // refreshes routes and the job state
  const j = selected?.detail.route_job;
  if (j && (j.status === 'queued' || j.status === 'running')) routeJobTimer = setTimeout(() => pollRouteJob(key), 1500);
}

function fitStops(stops) {
  const pts = (stops || []).filter((s) => s.lat != null);
  if (pts.length < 2) return;
  const b = new ml.LngLatBounds();
  pts.forEach((s) => b.extend([s.lon, s.lat]));
  map.fitBounds(b, { padding: { top: 60, bottom: 60, left: 60, right: 60 }, maxZoom: 13 });
}

async function select(key, { fly = true, keepRoute = false, center = false } = {}) {
  if (!key) return;
  try {
    const res = await fetch(`api/node?key=${encodeURIComponent(key)}`);
    if (!res.ok) throw new Error(`api/node returned ${res.status}`);
    const detail = await res.json();
    const routeIdx = keepRoute && selected?.key === key ? Math.min(selected.routeIdx, detail.routes.length - 1) : 0;
    if (selected?.key !== key) cardExpanded = false;
    selected = { key, detail, routeIdx: Math.max(0, routeIdx) };
  } catch (e) {
    console.error('select failed', e);
    return;
  }
  const stops = drawRoute();
  renderRouteCard();
  highlightRows();
  if (center) centerOn(selected.detail.node);
  else if (fly) fitStops(stops);
}

function clearSelection() {
  selected = null;
  drawRoute();
  renderRouteCard();
  highlightRows();
}

function highlightRows() {
  document.querySelectorAll('.row[data-key]').forEach((r) => r.classList.toggle('selected', r.dataset.key === selected?.key));
}

// ------------------------------------------------------------------ side panel

// The node browser under the map: search, filters, sort, list. The inputs keep their state
// across the 60 s refresh; only the list is re-rendered.
const filters = { q: '', type: '', source: '', sort: 'distance' };
const SORTS = {
  distance: (a, b) => (b.miles ?? -1) - (a.miles ?? -1),
  hops: (a, b) => (b.min_hops ?? -1) - (a.min_hops ?? -1),
  recent: (a, b) => (b.receptions ? b.last_heard : 0) - (a.receptions ? a.last_heard : 0) || (b.last_heard ?? 0) - (a.last_heard ?? 0),
  name: (a, b) => a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }),
};
const heardWithin = (n, s) => n.receptions > 0 && Date.now() / 1000 - n.last_heard <= s;

function filteredNodes(d) {
  const q = filters.q.trim().toLowerCase();
  return [...d.nodes, ...d.unlocated]
    .filter((n) => !q || n.name.toLowerCase().includes(q))
    .filter((n) => !filters.type || n.type === filters.type)
    .filter((n) =>
      filters.source === 'live' ? n.receptions > 0
        : filters.source === 'hour' ? heardWithin(n, 3600)
        : filters.source === 'day' ? heardWithin(n, 86400)
        : filters.source === 'contacts' ? n.receptions === 0 && n.source === 'contacts'
        : filters.source === 'noloc' ? n.lat == null
        : true)
    .sort(SORTS[filters.sort] || SORTS.distance);
}

function renderList() {
  if (!data) return;
  const list = filteredNodes(data);
  const total = data.nodes.length + data.unlocated.length;
  $('#list-summary').textContent = list.length === total ? `${total} nodes` : `${list.length} of ${total} nodes`;
  const scroll = $('#node-list').scrollTop;
  $('#node-list').innerHTML = list.length
    ? list
        .map(
          (n) => `<button class="row node-row" data-key="${esc(n.pubkey)}">
            <span class="nr-main"><span class="nr-name">${esc(n.name)}</span>${typeBadge(n.type)}</span>
            <span class="nr-meta">${n.miles != null ? `${n.miles} mi ${esc(n.dir ?? '')}` : 'no location'} · ${
              n.min_hops != null ? `${n.min_hops} hop${n.min_hops === 1 ? '' : 's'}` : '? hops'} · ${
              n.receptions ? `heard ${ago(n.last_heard)}` : 'contact list'}</span>
            <span class="route">${routeText(n)}</span></button>`,
        )
        .join('')
    : `<p class="empty">No nodes match.</p>`;
  $('#node-list').scrollTop = scroll;
  highlightRows();
}

function renderPanel(d) {
  $('#station').textContent = d.self?.name ? `${d.self.name} · ${d.self.radio || ''}` : '';
  const st = d.stats;
  const live = [...d.nodes, ...d.unlocated].filter((n) => n.receptions > 0).length;
  $('#stats').textContent = `${st.nodes} nodes · ${live} heard live · ${st.packets} packets`;
  renderList();
  $('#updated').textContent = `updated ${new Date(d.generated_at * 1000).toLocaleTimeString()}`;
}

// Centre the map on one node, zoomed in. On phones the route card sits at the bottom of the map,
// so the node is centred in the space above it.
function centerOn(n) {
  if (!n || n.lat == null) return;
  map.resize(); // the map may just have come back from being hidden during a search
  const phone = matchMedia('(max-width: 800px)').matches;
  const card = $('#route-card');
  const below = phone && !card.hidden ? card.offsetHeight + 16 : 0; // keep it clear of the card
  map.flyTo({ center: [n.lon, n.lat], zoom: Math.max(map.getZoom(), 12), padding: { top: 0, bottom: below, left: 0, right: 0 }, duration: 800 });
}

async function refresh(first) {
  const res = await fetch('api/map');
  if (!res.ok) throw new Error(`api/map returned ${res.status}`);
  data = await res.json();
  map.getSource('nodes').setData(nodeFeatures(data));
  map.getSource('links').setData(linkFeatures(data));
  map.getSource('home').setData(homeFeature(data));
  renderPanel(data);
  if (selected) select(selected.key, { fly: false, keepRoute: true });

  if (first) {
    const pts = data.nodes.map((n) => [n.lon, n.lat]);
    if (data.home) pts.push([data.home.lon, data.home.lat]);
    if (pts.length > 1) {
      const b = new ml.LngLatBounds();
      pts.forEach((p) => b.extend(p));
      map.fitBounds(b, { padding: 60, maxZoom: 11, duration: 0 });
    } else if (data.home) {
      map.jumpTo({ center: [data.home.lon, data.home.lat], zoom: 8 });
    }
  }
}

function showError(err) {
  $('#overlay-loading').hidden = true;
  $('#overlay-error').hidden = false;
  $('#error-message').textContent = err.message || String(err);
  console.error('Map failed to initialise:', err);
}

// A dark square with a white dot: a repeater whose location we do not know.
function blackBoxImage() {
  const px = 44; // drawn at 2x for sharpness
  const c = document.createElement('canvas');
  c.width = c.height = px;
  const g = c.getContext('2d');
  g.fillStyle = '#111827';
  g.strokeStyle = ACCENT;
  g.lineWidth = 4;
  g.beginPath();
  g.roundRect(4, 4, px - 8, px - 8, 6);
  g.fill();
  g.stroke();
  g.fillStyle = '#ffffff';
  g.beginPath();
  g.arc(px / 2, px / 2, 5, 0, Math.PI * 2);
  g.fill();
  return { image: g.getImageData(0, 0, px, px), pixelRatio: 2 };
}

// ------------------------------------------------------------------ map

function init() {
  // Teaches MapLibre to read pmtiles:// URLs with HTTP range requests, so only the tiles in
  // view are downloaded.
  const protocol = new pmtiles.Protocol();
  ml.addProtocol('pmtiles', protocol.tile);
  const flavor = basemaps.namedFlavor(DARK ? 'dark' : 'light');

  map = new ml.Map({
    container: 'map',
    // Everything is served from this host: basemap, glyphs, sprites.
    style: {
      version: 8,
      glyphs: location.origin + '/tiles/fonts/{fontstack}/{range}.pbf',
      sprite: location.origin + '/tiles/sprites/' + (DARK ? 'dark' : 'light'),
      sources: {
        protomaps: {
          type: 'vector',
          url: BASEMAP,
          attribution: '<a href="https://openstreetmap.org/copyright">&copy; OpenStreetMap</a>',
        },
      },
      layers: basemaps.layers('protomaps', flavor, { lang: 'en' }),
    },
    center: [-72.7, 42.3],
    zoom: 6,
    maxZoom: 18,
    attributionControl: { compact: true },
  });

  map.addControl(new ml.NavigationControl({ showCompass: false }), 'top-right');
  map.addControl(new ml.ScaleControl({ unit: 'imperial' }), 'bottom-right');

  // Style and tile errors otherwise fail silently and just look like an empty grey map.
  map.on('error', (e) => console.error('MapLibre error:', e.error));

  map.on('load', async () => {
    const { image, pixelRatio } = blackBoxImage();
    map.addImage('blackbox', image, { pixelRatio });

    for (const id of ['links', 'route-lines', 'route-points', 'nodes', 'home']) map.addSource(id, { type: 'geojson', data: fc([]) });

    map.addLayer({
      id: 'links', type: 'line', source: 'links', layout: { 'line-cap': 'round' },
      paint: { 'line-color': LINK_COLOR, 'line-opacity': 0.55, 'line-width': ['interpolate', ['linear'], ['get', 'weight'], 0, 1.2, 1, 6] },
    });
    map.addLayer({
      id: 'route-solid', type: 'line', source: 'route-lines', filter: ['==', ['get', 'dashed'], false],
      layout: { 'line-cap': 'round', 'line-join': 'round' }, paint: { 'line-color': ACCENT, 'line-width': 4 },
    });
    map.addLayer({
      id: 'route-dashed', type: 'line', source: 'route-lines', filter: ['==', ['get', 'dashed'], true],
      layout: { 'line-join': 'round' }, paint: { 'line-color': ACCENT, 'line-width': 3, 'line-dasharray': [2, 1.5] },
    });
    map.addLayer({
      id: 'nodes', type: 'circle', source: 'nodes',
      paint: {
        'circle-color': ['get', 'color'], 'circle-stroke-color': '#ffffff', 'circle-stroke-width': 2,
        'circle-radius': ['interpolate', ['linear'], ['zoom'], 5, 5, 10, 8, 14, 11],
      },
    });
    // Located stops on the selected route: an orange ring around the node dot.
    map.addLayer({
      id: 'route-rings', type: 'circle', source: 'route-points', filter: ['==', ['get', 'placed'], false],
      paint: { 'circle-color': 'rgba(0,0,0,0)', 'circle-stroke-color': ACCENT, 'circle-stroke-width': 3, 'circle-radius': ['interpolate', ['linear'], ['zoom'], 5, 9, 10, 12, 14, 15] },
    });
    map.addLayer({
      id: 'node-labels', type: 'symbol', source: 'nodes', minzoom: 8,
      layout: { 'text-field': ['get', 'name'], 'text-font': ['Noto Sans Medium'], 'text-size': 12, 'text-offset': [0, 1.2], 'text-anchor': 'top' },
      paint: { 'text-color': DARK ? '#e5e7eb' : '#111827', 'text-halo-color': DARK ? '#0f172a' : '#ffffff', 'text-halo-width': 1.5 },
    });
    map.addLayer({
      id: 'home', type: 'circle', source: 'home',
      paint: { 'circle-color': '#111827', 'circle-stroke-color': '#facc15', 'circle-stroke-width': 3, 'circle-radius': 8 },
    });
    // Black boxes and route labels on top of everything.
    map.addLayer({
      id: 'route-blackboxes', type: 'symbol', source: 'route-points', filter: ['==', ['get', 'placed'], true],
      layout: { 'icon-image': 'blackbox', 'icon-allow-overlap': true, 'icon-ignore-placement': true },
    });
    map.addLayer({
      id: 'route-labels', type: 'symbol', source: 'route-points',
      layout: {
        'text-field': ['get', 'label'],
        'text-font': ['Noto Sans Medium'],
        'text-size': 12,
        'text-offset': [0, 1.5],
        'text-anchor': 'top',
        'text-optional': true,
      },
      paint: { 'text-color': ACCENT, 'text-halo-color': DARK ? '#0f172a' : '#ffffff', 'text-halo-width': 1.5 },
    });

    popup = new ml.Popup({ closeButton: false, closeOnClick: false, offset: 12 });
    // Touch screens have no hover: a popup opened by a tap never closed. A tap selects instead.
    const canHover = matchMedia('(hover: hover)').matches;
    map.on('mouseenter', 'nodes', (e) => {
      const f = e.features?.[0];
      if (!f || !canHover) return;
      map.getCanvas().style.cursor = 'pointer';
      const n = data.nodes.find((x) => x.pubkey === f.properties.pubkey);
      if (!n) return;
      popup
        .setLngLat(f.geometry.coordinates)
        .setHTML(
          `<div>${esc(n.name)}${typeBadge(n.type)}</div>` +
            `<div class="popup-sub">${n.miles ?? '?'} mi ${esc(n.dir ?? '')} · ${n.min_hops ?? '?'} hops · ${
              n.receptions ? `heard ${esc(n.receptions)}x · ${ago(n.last_heard)}` : `contact list · last advert ${ago(n.last_heard)}`
            }</div>` +
            `<div class="popup-sub">click to show its route</div>`,
        )
        .addTo(map);
    });
    map.on('mouseleave', 'nodes', () => {
      map.getCanvas().style.cursor = '';
      popup.remove();
    });
    map.on('click', 'nodes', (e) => select(e.features?.[0]?.properties?.pubkey));

    try {
      await refresh(true);
      $('#overlay-loading').hidden = true;
      mapReady = true;
      if (pendingNode) select(pendingNode, { center: true }); // opened via #map/node/<key>
      pendingNode = null;
    } catch (err) {
      showError(err);
      return;
    }
    setInterval(() => refresh(false).catch((e) => console.error('refresh failed', e)), REFRESH_MS);
  });
}

// ------------------------------------------------------------------ events

$('#legend-toggle').addEventListener('click', () => {
  const open = $('#legend').classList.toggle('open');
  $('#legend-toggle').setAttribute('aria-expanded', String(open));
  $('#legend-toggle').textContent = open ? 'Close legend' : 'Legend';
});

$('#panel').addEventListener('click', (e) => {
  const row = e.target.closest('.row[data-key]');
  if (!row) return;
  if (isPhone()) setSheet(false); // show the map before flying to the node
  select(row.dataset.key, { center: true }); // centre and zoom the map on it
});

$('#route-card').addEventListener('click', (e) => {
  if (e.target.closest('.close')) return clearSelection();
  const ct = e.target.closest('[data-ctab]');
  if (ct) {
    cardTab = ct.dataset.ctab;
    return renderRouteCard();
  }
  if (e.target.closest('.more')) {
    cardExpanded = !cardExpanded;
    return renderRouteCard();
  }
  if (e.target.closest('[data-route-job]')) return startRouteJob();
  const tb = e.target.closest('[data-telem]');
  if (tb) return telemetryAction(tb.dataset.telem);
  const b = e.target.closest('[data-route]');
  if (b && selected) {
    selected.routeIdx = Number(b.dataset.route);
    fitStops(drawRoute());
    renderRouteCard();
  }
});

document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape' && currentView === 'map') clearSelection();
});

$('#node-search').addEventListener('input', (e) => { filters.q = e.target.value; renderList(); });
$('#f-type').addEventListener('change', (e) => { filters.type = e.target.value; renderList(); });
$('#f-source').addEventListener('change', (e) => { filters.source = e.target.value; renderList(); });
$('#f-sort').addEventListener('change', (e) => { filters.sort = e.target.value; renderList(); });
// Keyboard "search" key on phones: close the keyboard so the list is visible.
$('#node-search').addEventListener('keydown', (e) => { if (e.key === 'Enter') e.target.blur(); });

// Phones: the node browser is a sheet over the map. Collapsed, the map gets the screen and only
// the handle and search box show; open, the list takes most of the screen. Tapping the search
// box opens it (the results then sit above the keyboard); picking a node closes it so the map
// and the route card are in view.
const isPhone = () => matchMedia('(max-width: 800px)').matches;
function setSheet(open) {
  const v = $('#view-map');
  if (v.classList.contains('sheet-open') === open) return;
  v.classList.toggle('sheet-open', open);
  const t = $('#sheet-toggle');
  t.setAttribute('aria-expanded', String(open));
  t.setAttribute('aria-label', open ? 'Hide the node list' : 'Show the node list');
  if (!open && document.activeElement === $('#node-search')) $('#node-search').blur();
  map?.resize();
}
$('#sheet-toggle').addEventListener('click', () => setSheet(!$('#view-map').classList.contains('sheet-open')));
$('#node-search').addEventListener('focus', () => { if (isPhone()) setSheet(true); });
// A swipe on the handle (or the search box area) works too: up opens, down closes.
let swipeY = null;
$('#panel .panel-head').addEventListener('touchstart', (e) => { swipeY = e.touches[0].clientY; }, { passive: true });
$('#panel .panel-head').addEventListener('touchend', (e) => {
  if (swipeY == null || !isPhone()) return;
  const dy = e.changedTouches[0].clientY - swipeY;
  swipeY = null;
  if (Math.abs(dy) > 40) setSheet(dy < 0);
});

// ------------------------------------------------------------------ Map / Chat views

let currentView = null;

// #map/node/<key>: open a node (from a name in the chat). Centres the map on it when it has a
// location; otherwise it is just picked in the list. The hash then goes back to #map, so a
// reload does not fly there again; the browser's back button still returns to the chat.
let mapReady = false;
let pendingNode = null; // a node asked for before the map and its layers were ready
function openNodeFromHash() {
  const m = location.hash.match(/^#map\/node\/([0-9a-f]{64})$/);
  if (!m) return;
  history.replaceState(null, '', '#map');
  if (mapReady) select(m[1], { center: true });
  else pendingNode = m[1];
}

function applyView() {
  const h = location.hash;
  const view = h.startsWith('#chat') ? 'chat' : h.startsWith('#settings') ? 'settings' : h.startsWith('#telemetry') ? 'telemetry' : 'map';
  if (view === currentView) {
    if (view === 'chat') onChatHashChange();
    if (view === 'map') openNodeFromHash();
    if (view === 'telemetry') onTelemetryHashChange();
    return;
  }
  currentView = view;
  for (const v of ['map', 'chat', 'settings', 'telemetry']) $(`#view-${v}`).hidden = v !== view;
  document.querySelectorAll('#views a').forEach((a) => a.classList.toggle('active', a.dataset.view === view));
  if (view === 'chat') showChat();
  else hideChat();
  if (view === 'settings') showSettings();
  else hideSettings();
  if (view === 'telemetry') showTelemetry();
  else hideTelemetry();
  // The map was laid out while hidden (zero size); let it measure again.
  if (view === 'map') {
    map?.resize();
    openNodeFromHash();
  }
}

// Settings exist only while logged in: leaving the session (logout, expiry) leaves the view.
onAuthChange(() => {
  if (currentView === 'settings' && !fullyLoggedIn()) location.hash = '#map';
  if (selected) renderRouteCard(); // show or hide the trace button
});

// Clicking "Chat" while already in a conversation keeps that conversation.
document.querySelector('#views a[data-view="chat"]').addEventListener('click', (e) => {
  if (currentView === 'chat') e.preventDefault();
});

// Fit the page to the area visible above the phone keyboard (works in Firefox, which ignores
// the viewport meta's interactive-widget, and in Chrome). Without it the chat box and the end of
// the conversation sat behind the keyboard and the browser toolbar.
function fitToVisibleArea() {
  const vv = window.visualViewport;
  if (!vv) return;
  const box = document.querySelector('#chat-messages');
  const atBottom = box && box.scrollHeight - box.scrollTop - box.clientHeight < 40;
  document.documentElement.style.setProperty('--app-h', `${Math.round(vv.height)}px`);
  if (vv.offsetTop) window.scrollTo(0, 0); // keep the top bar in place
  if (atBottom) box.scrollTop = box.scrollHeight; // keep the newest message in view while typing
}
window.visualViewport?.addEventListener('resize', fitToVisibleArea);
window.visualViewport?.addEventListener('scroll', fitToVisibleArea);
fitToVisibleArea();

// Diagnostics for phone layouts: open the page with ?debug=1 to see what the browser reports.
if (new URLSearchParams(location.search).has('debug')) {
  const d = document.createElement('div');
  d.style.cssText = 'position:fixed;top:0;left:0;z-index:99999;background:#000c;color:#0f0;font:12px monospace;padding:4px 6px;pointer-events:none;white-space:pre';
  document.body.appendChild(d);
  let events = 0;
  const show = (why) => {
    const vv = window.visualViewport;
    const box = document.querySelector('#compose')?.getBoundingClientRect();
    d.textContent =
      `${navigator.userAgent.match(/(Firefox|Chrome)\/[\d.]+/)?.[0] || '?'}  ev:${events} ${why}\n` +
      `inner ${innerWidth}x${innerHeight}  client ${document.documentElement.clientHeight}\n` +
      `vv ${vv ? `${Math.round(vv.width)}x${Math.round(vv.height)} top ${Math.round(vv.offsetTop)} scale ${vv.scale}` : 'none'}\n` +
      `body ${Math.round(document.body.getBoundingClientRect().height)}  --app-h ${getComputedStyle(document.documentElement).getPropertyValue('--app-h') || '-'}\n` +
      `compose ${box ? `${Math.round(box.top)}-${Math.round(box.bottom)}` : '-'}  scrollY ${Math.round(scrollY)}`;
  };
  window.visualViewport?.addEventListener('resize', () => { events++; show('vv-resize'); });
  window.addEventListener('resize', () => { events++; show('win-resize'); });
  setInterval(() => show(''), 500);
}

window.addEventListener('hashchange', applyView);
initAuth();
initSettings();
applyView();

try {
  init();
} catch (err) {
  showError(err);
}
