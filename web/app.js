// Mesh reach map. Map setup ported from taco-analyzer src/routes/map/+page.svelte:
// MapLibre v6 + self-hosted Protomaps PMTiles, fonts and sprites. No third-party tile server.
//
// maplibre-gl v6 has named exports only; there is no default export.
import * as ml from './vendor/maplibre-gl.mjs';
import { layoutRoute } from './route-layout.js';
import { hideChat, onChatHashChange, showChat } from './chat.js';
import { initAuth } from './auth.js';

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
  return n.route.length ? `${esc(n.name)} → ${n.route.map(esc).join(' → ')} → you` : 'heard directly';
}

const fc = (features) => ({ type: 'FeatureCollection', features });

let map, popup, data = null;
let selected = null; // { key, detail, routeIdx }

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
        `${r.hops.length === 0 ? 'direct' : `${r.hops.length} hop${r.hops.length === 1 ? '' : 's'}`} · ${r.heard}x</button>`,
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
      `<p class="muted small">Heard ${route.heard}x over this route · best SNR ${route.best_snr ?? '-'} · last ${ago(route.last_heard)}</p>`;
  } else {
    body = `<p class="muted">No advert receptions recorded for this node.</p>`;
  }
  card.innerHTML =
    `<div class="card-head"><div><b>${esc(node.name || node.pubkey.slice(0, 12))}</b>${typeBadge(node.node_type)}` +
    `<div class="muted small">${where} · first heard ${ago(node.first_heard)}</div></div>` +
    `<button class="close" title="close">×</button></div>` +
    (routes.length > 1 ? `<div class="route-tabs">${tabs}</div>` : '') +
    body +
    // Companion (chat) nodes can receive direct messages; repeaters and rooms need logins of their own.
    (node.node_type === 'chat'
      ? `<p><a class="btn" href="#chat/dm/${esc(node.pubkey.slice(0, 12))}">Message ${esc(node.name || 'this node')}</a></p>`
      : '');
  card.hidden = false;
}

function fitStops(stops) {
  const pts = (stops || []).filter((s) => s.lat != null);
  if (pts.length < 2) return;
  const b = new ml.LngLatBounds();
  pts.forEach((s) => b.extend([s.lon, s.lat]));
  map.fitBounds(b, { padding: { top: 60, bottom: 60, left: 60, right: 60 }, maxZoom: 13 });
}

async function select(key, { fly = true, keepRoute = false } = {}) {
  if (!key) return;
  try {
    const res = await fetch(`api/node?key=${encodeURIComponent(key)}`);
    if (!res.ok) throw new Error(`api/node returned ${res.status}`);
    const detail = await res.json();
    const routeIdx = keepRoute && selected?.key === key ? Math.min(selected.routeIdx, detail.routes.length - 1) : 0;
    selected = { key, detail, routeIdx: Math.max(0, routeIdx) };
  } catch (e) {
    console.error('select failed', e);
    return;
  }
  const stops = drawRoute();
  renderRouteCard();
  highlightRows();
  if (fly) fitStops(stops);
}

function clearSelection() {
  selected = null;
  drawRoute();
  renderRouteCard();
  highlightRows();
}

function highlightRows() {
  document.querySelectorAll('tr.row').forEach((tr) => tr.classList.toggle('selected', tr.dataset.key === selected?.key));
}

// ------------------------------------------------------------------ side panel

function renderPanel(d) {
  $('#station').textContent = d.self?.name ? `${d.self.name} · ${d.self.radio || ''}` : '';
  const st = d.stats;
  $('#stats').innerHTML = [['nodes', st.nodes], ['with location', st.located], ['packets', st.packets]]
    .map(([k, v]) => `<div class="stat"><b>${esc(v)}</b><span>${esc(k)}</span></div>`)
    .join('');

  const far = [...d.nodes].sort((a, b) => (b.miles ?? 0) - (a.miles ?? 0));
  $('#tab-far').innerHTML = far.length
    ? `<table><thead><tr><th>node</th><th class="num">mi</th><th class="num">hops</th><th class="num">heard</th></tr></thead><tbody>${far
        .map(
          (n) => `<tr class="row" data-key="${esc(n.pubkey)}">
            <td>${esc(n.name)}${typeBadge(n.type)}<div class="route">${routeText(n)}</div></td>
            <td class="num">${n.miles ?? '-'} ${esc(n.dir ?? '')}</td>
            <td class="num">${n.min_hops ?? '-'}</td>
            <td class="num">${ago(n.last_heard)}</td></tr>`,
        )
        .join('')}</tbody></table>`
    : `<p class="empty">No nodes with a shared location heard yet. Adverts appear here as they arrive.</p>`;

  const hops = [...d.unlocated].sort((a, b) => (b.min_hops ?? 0) - (a.min_hops ?? 0));
  $('#tab-hops').innerHTML = hops.length
    ? `<table><thead><tr><th>node</th><th class="num">hops</th><th class="num">heard</th></tr></thead><tbody>${hops
        .map(
          (n) => `<tr class="row" data-key="${esc(n.pubkey)}"><td>${esc(n.name)}${typeBadge(n.type)}<div class="route">${routeText(n)}</div></td>
            <td class="num">${n.min_hops ?? '-'}</td><td class="num">${ago(n.last_heard)}</td></tr>`,
        )
        .join('')}</tbody></table>`
    : `<p class="empty">Every node heard so far shares a location.</p>`;

  highlightRows();
  $('#updated').textContent = `updated ${new Date(d.generated_at * 1000).toLocaleTimeString()}`;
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
    map.on('mouseenter', 'nodes', (e) => {
      const f = e.features?.[0];
      if (!f) return;
      map.getCanvas().style.cursor = 'pointer';
      const n = data.nodes.find((x) => x.pubkey === f.properties.pubkey);
      if (!n) return;
      popup
        .setLngLat(f.geometry.coordinates)
        .setHTML(
          `<div>${esc(n.name)}${typeBadge(n.type)}</div>` +
            `<div class="popup-sub">${n.miles ?? '?'} mi ${esc(n.dir ?? '')} · ${n.min_hops ?? '?'} hops · heard ${esc(n.receptions)}x · ${ago(n.last_heard)}</div>` +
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
    } catch (err) {
      showError(err);
      return;
    }
    setInterval(() => refresh(false).catch((e) => console.error('refresh failed', e)), REFRESH_MS);
  });
}

// ------------------------------------------------------------------ events

$('#panel').addEventListener('click', (e) => {
  const tr = e.target.closest('tr.row');
  if (tr) select(tr.dataset.key);
});

$('#route-card').addEventListener('click', (e) => {
  if (e.target.closest('.close')) return clearSelection();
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

document.querySelectorAll('#tabs button').forEach((b) =>
  b.addEventListener('click', () => {
    document.querySelectorAll('#tabs button').forEach((x) => x.classList.toggle('active', x === b));
    for (const t of ['far', 'hops']) $(`#tab-${t}`).hidden = t !== b.dataset.tab;
  }),
);

// ------------------------------------------------------------------ Map / Chat views

let currentView = null;

function applyView() {
  const view = location.hash.startsWith('#chat') ? 'chat' : 'map';
  if (view === currentView) {
    if (view === 'chat') onChatHashChange();
    return;
  }
  currentView = view;
  $('#view-map').hidden = view !== 'map';
  $('#view-chat').hidden = view !== 'chat';
  document.querySelectorAll('#views a').forEach((a) => a.classList.toggle('active', a.dataset.view === view));
  if (view === 'chat') {
    showChat();
  } else {
    hideChat();
    // The map was laid out while hidden (zero size); let it measure again.
    map?.resize();
  }
}

// Clicking "Chat" while already in a conversation keeps that conversation.
document.querySelector('#views a[data-view="chat"]').addEventListener('click', (e) => {
  if (currentView === 'chat') e.preventDefault();
});

window.addEventListener('hashchange', applyView);
initAuth();
applyView();

try {
  init();
} catch (err) {
  showError(err);
}
