// Settings view (only for a logged-in user; the server refuses /api/settings otherwise).

import { post, refreshAuth } from './auth.js';
import { esc } from './chat.js';

const $ = (sel) => document.querySelector(sel);
let pollTimer = null;
let visible = false;

const when = (ts) => (ts ? new Date(ts * 1000).toLocaleString() : '-');

function dl(rows) {
  return rows.map(([k, v]) => `<dt>${esc(k)}</dt><dd>${v}</dd>`).join('');
}

function renderImport(last) {
  const el = $('#import-status');
  const btn = $('#import-contacts');
  const busy = last && (last.status === 'queued' || last.status === 'running');
  btn.disabled = !!busy;
  btn.textContent = busy ? 'Importing…' : 'Import contacts from radio';
  if (!last) {
    el.innerHTML = '<span class="muted">No import yet.</span>';
    return busy;
  }
  const r = last.result || {};
  if (last.status === 'queued') el.innerHTML = '⏳ Waiting for the radio…';
  else if (last.status === 'running') el.innerHTML = `⏳ Reading the contact list… ${r.contacts ?? ''}`;
  else if (last.status === 'done')
    el.innerHTML =
      `✓ Imported <b>${r.contacts}</b> contact${r.contacts === 1 ? '' : 's'} on ${esc(when(last.done_at))}: ` +
      `<b>${r.new}</b> new on the map, ${r.updated} updated with newer information, ${r.unchanged} already up to date; ` +
      `${r.with_location} share a location.` +
      (r.expected != null && r.expected !== r.contacts ? ` <span class="error-text">(the radio announced ${r.expected})</span>` : '');
  else el.innerHTML = `<span class="error-text">✗ Import failed: ${esc(last.error || 'unknown error')}</span>`;
  return busy;
}

async function load() {
  const res = await fetch('api/settings', { credentials: 'same-origin' });
  if (res.status === 401 || res.status === 403) {
    await refreshAuth(); // the view switcher sends logged-out users back to the map
    return;
  }
  const d = await res.json();
  $('#set-radio').innerHTML = dl([
    ['Node', esc(d.radio.name || '-')],
    ['Radio', esc(d.radio.settings || '-')],
    ['Public key', `<code>${esc((d.radio.pubkey || '').slice(0, 16))}…</code>`],
  ]);
  $('#set-nodes').innerHTML = dl([
    ['Nodes in the database', esc(d.nodes.total)],
    ['Heard live (adverts)', esc(d.nodes.heard_live)],
    ['From the contact list', esc(d.nodes.from_contacts)],
    ['…of which never heard live', esc(d.nodes.contacts_only)],
  ]);
  const busy = renderImport(d.last_import);
  clearTimeout(pollTimer);
  if (visible) pollTimer = setTimeout(load, busy ? 1500 : 15000);
}

export function showSettings() {
  visible = true;
  // Never arrive with a password already in the form (a browser may have filled it).
  const form = $('#set-password');
  form.reset();
  form.current.readOnly = true;
  load().catch((e) => console.error('settings load failed', e));
}

export function hideSettings() {
  visible = false;
  clearTimeout(pollTimer);
}

export function initSettings() {
  $('#import-contacts').addEventListener('click', async () => {
    $('#import-contacts').disabled = true;
    try {
      await post('api/radio/import-contacts');
    } catch (e) {
      $('#import-status').innerHTML = `<span class="error-text">${esc(e.message)}</span>`;
    }
    load();
  });

  const form = $('#set-password');
  // Read-only until the user deliberately taps it, so nothing auto-fills it on page load.
  form.querySelectorAll('[data-no-autofill]').forEach((input) => {
    const unlock = () => { input.readOnly = false; };
    input.addEventListener('pointerdown', unlock);
    input.addEventListener('focus', unlock);
    input.addEventListener('blur', () => { if (!input.value) input.readOnly = true; });
  });
  form.addEventListener('submit', async (e) => {
    e.preventDefault();
    const err = form.querySelector('.error');
    const ok = form.querySelector('.ok');
    err.hidden = ok.hidden = true;
    if (form.new.value !== form.confirm.value) {
      err.textContent = 'The two new passwords do not match.';
      err.hidden = false;
      return;
    }
    const btn = form.querySelector('[type=submit]');
    btn.disabled = true;
    try {
      await post('api/password', { current: form.current.value, new: form.new.value });
      form.reset();
      ok.textContent = '✓ Password changed. Other browsers have been logged out.';
      ok.hidden = false;
    } catch (ex) {
      err.textContent = ex.message;
      err.hidden = false;
    } finally {
      btn.disabled = false;
    }
  });
}
