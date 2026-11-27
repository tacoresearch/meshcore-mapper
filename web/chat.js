// Chat view: every known channel and direct-message conversation, read-only.
//
// URL hash keeps the selection: #chat, #chat/ch/<idx>, #chat/dm/<12-hex sender prefix>.

import { auth, fullyLoggedIn, onAuthChange, openLoginDialog, post, refreshAuth } from './auth.js';

const REFRESH_MS = 20_000;
const FAST_MS = 2_000; // while one of our messages is still on its way
const $ = (sel) => document.querySelector(sel);
let thread = null;
let visible = false;

// Everything here comes from other people's radios: always escape.
export const esc = (s) =>
  String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);

function ago(ts) {
  if (!ts) return '';
  const s = Date.now() / 1000 - ts;
  if (s < 60) return 'now';
  for (const [u, n] of [['d', 86400], ['h', 3600], ['m', 60]]) if (s >= n) return `${Math.round(s / n)}${u}`;
}

const dayFmt = new Intl.DateTimeFormat(undefined, { weekday: 'short', month: 'short', day: 'numeric', year: 'numeric' });
const timeFmt = new Intl.DateTimeFormat(undefined, { hour: 'numeric', minute: '2-digit' });

// Stable color per sender name, so the same person reads the same in a busy channel.
function senderColor(name) {
  let h = 0;
  for (const ch of name) h = (h * 31 + ch.codePointAt(0)) >>> 0;
  return `hsl(${h % 360} 60% ${matchMedia('(prefers-color-scheme: dark)').matches ? 68 : 38}%)`;
}

let timer = null;
let current = null; // { kind: 'ch'|'dm', id }

function parseHash() {
  const m = location.hash.match(/^#chat\/(ch|dm)\/([0-9a-f]+)$/i);
  return m ? { kind: m[1], id: m[2].toLowerCase() } : null;
}

// Phones show either the list or one conversation; wide screens show both side by side.
const phone = () => matchMedia('(max-width: 800px)').matches;
function markThreadOpen() {
  document.querySelector('#view-chat').classList.toggle('has-thread', !!parseHash());
}

async function loadList() {
  const d = await (await fetch('api/chats')).json();
  const sel = parseHash();
  const isActive = (kind, id) => sel && sel.kind === kind && sel.id === String(id);

  const chans = d.channels
    .map(
      (c) => `<a class="conv ${isActive('ch', c.idx) ? 'active' : ''}" href="#chat/ch/${c.idx}">
        <div class="top"><span class="name"># ${esc(c.name)}<span class="count">${c.messages}</span></span><span class="when">${ago(c.last_at)}</span></div>
        <div class="preview">${c.last_text ? esc(c.last_text) : 'no messages yet'}</div></a>`,
    )
    .join('');

  const locked = d.encrypted
    .map(
      (c) => `<div class="conv locked" title="Channel traffic encrypted with a key this radio doesn't have">
        <div class="top"><span class="name">🔒 channel ID ${esc(c.hash)}</span><span class="when">${ago(c.last_at)}</span></div>
        <div class="preview">${c.packets} packet${c.packets === 1 ? '' : 's'} heard, can't be read</div></div>`,
    )
    .join('');

  const dms = d.dms
    .map(
      (c) => `<a class="conv ${isActive('dm', c.prefix) ? 'active' : ''}" href="#chat/dm/${esc(c.prefix)}">
        <div class="top"><span class="name">${esc(c.name)}<span class="count">${c.messages}</span></span><span class="when">${ago(c.last_at)}</span></div>
        <div class="preview">${esc(c.last_text ?? '')}</div></a>`,
    )
    .join('');

  $('#chat-list').innerHTML =
    `<div id="advert-bar"></div>` +
    `<h3>Channels</h3>${chans || '<p class="hint muted">No channels configured on the radio.</p>'}` +
    `<h3>Direct messages</h3>${dms || '<p class="hint muted">No direct messages to this node yet.</p>'}` +
    (locked ? `<h3>Heard, not readable</h3><p class="hint muted">Other channels on the air. Adding their key to the radio would make them readable.</p>${locked}` : '');

  renderAdvert();

  // Nothing chosen yet: open the busiest channel, else the latest DM.
  // (replaceState does not fire hashchange; the caller loads the thread next.)
  // Wide screens open the first conversation; on phones the list itself is the first screen.
  if (!sel && !phone()) {
    const first = d.channels[0] ? `#chat/ch/${d.channels[0].idx}` : d.dms[0] ? `#chat/dm/${d.dms[0].prefix}` : null;
    if (first) {
      history.replaceState(null, '', first);
      return loadList(); // re-render with the selection highlighted
    }
  }
}

async function loadThread() {
  const sel = parseHash();
  if (!sel) {
    renderCompose();
    schedule(REFRESH_MS);
    return;
  }
  const box = $('#chat-messages');
  const same = current && current.kind === sel.kind && current.id === sel.id;
  const atBottom = box.scrollHeight - box.scrollTop - box.clientHeight < 40;
  current = sel;

  const q = sel.kind === 'ch' ? `channel=${encodeURIComponent(sel.id)}` : `dm=${encodeURIComponent(sel.id)}`;
  const res = await fetch(`api/chat?${q}`);
  if (!res.ok) {
    $('#chat-title').innerHTML = '<span class="muted">Conversation not found</span>';
    box.innerHTML = '';
    thread = null;
    renderCompose();
    return;
  }
  const t = await res.json();
  thread = t;
  $('#chat-title').innerHTML =
    `<a href="#chat" class="back only-phone" aria-label="Back to conversations">←</a><span>` +
    (t.kind === 'channel' ? `# ${esc(t.title)}` : `<button class="who-link" data-who="title">${esc(t.title)}</button>`) + '</span>' +
    `<span class="sub">${t.kind === 'channel' ? 'channel' : 'direct messages'} · ${t.messages.length} message${t.messages.length === 1 ? '' : 's'}</span>`;

  let lastDay = '';
  box.innerHTML = t.messages.length
    ? t.messages
        .map((m) => {
          const when = new Date(m.received_at * 1000);
          const day = dayFmt.format(when);
          const sep = day !== lastDay ? `<div class="day">${esc(day)}</div>` : '';
          lastDay = day;
          if (m.mine) return sep + mineBubble(m, when, t.kind);
          const who = m.sender ?? 'unknown sender';
          const i = t.messages.indexOf(m);
          const meta = [timeFmt.format(when), m.snr != null ? `SNR ${m.snr}` : null, m.hops >= 0 ? (m.hops === 0 ? 'direct' : `${m.hops} hop${m.hops === 1 ? '' : 's'}`) : null]
            .filter(Boolean)
            .join(' · ');
          return (
            sep +
            `<div class="msg-in"><div class="bubble">${whoHtml(m, who, i)}` +
            `<div class="text">${esc(m.text)}</div><div class="meta">${esc(meta)}</div></div>` +
            (m.sender ? `<button class="reply" data-reply="${i}" title="Reply to ${esc(m.sender)}" aria-label="Reply to ${esc(m.sender)}">${REPLY_ICON}</button>` : '') +
            '</div>'
          );
        })
        .join('')
    : '<p class="muted">No messages yet.</p>';

  renderCompose();
  // Jump to the newest message on open; on refresh, only follow if already at the bottom.
  if (!same || atBottom) box.scrollTop = box.scrollHeight;
  schedule(t.pending ? FAST_MS : REFRESH_MS);
}

// ------------------------------------------------------------------ sender names
// Each name links to its node: on the map when it has a location, otherwise a card with what is
// known. Channel messages carry only a name, so the server matches it to the node heard most
// recently under that name.

function whoHtml(m, who, i) {
  const style = `color:${senderColor(who)}`;
  if (!m.sender) return `<div class="who" style="${style}">${esc(who)}</div>`;
  const n = m.node;
  const tip = !n ? 'Not on the map: tap for details'
    : n.located ? `Show ${who} on the map${n.matches > 1 ? ` (${n.matches} nodes use this name; the most recently heard one)` : ''}`
    : 'Location unknown: tap for details';
  return `<div class="who"><button class="who-link" data-who="${i}" style="${style}" title="${esc(tip)}">${esc(who)}${
    n && n.located ? '' : ' <span class="who-noloc" aria-hidden="true">?</span>'}</button></div>`;
}

const TYPE_NAMES = { chat: 'companion', repeater: 'repeater', room: 'room server', sensor: 'sensor' };

function showSender(name, node) {
  if (node && node.located) {
    location.hash = `#map/node/${node.key}`;
    return;
  }
  const mine = (thread?.messages || []).filter((m) => !m.mine && (thread.kind === 'dm' || m.sender === name));
  const last = mine[mine.length - 1];
  const rows = [];
  if (node) {
    rows.push(['Type', TYPE_NAMES[node.type] || node.type]);
    rows.push(['Key', `${node.key.slice(0, 12)}…`]);
    const when = ago(node.last_heard);
    rows.push([node.heard_live ? 'Last heard' : 'Last advert', `${when === 'now' ? 'just now' : `${when} ago`}${node.heard_live ? '' : ' (contact list)'}`]);
    if (node.matches > 1) rows.push(['Name', `used by ${node.matches} nodes; this is the most recently heard`]);
  } else if (thread?.kind === 'dm' && thread.prefix) {
    rows.push(['Key', `starts with ${thread.prefix}`]);
  }
  rows.push([thread?.kind === 'dm' ? 'Messages' : 'Messages here', String(mine.length)]);
  if (last) {
    rows.push(['Last message', new Date(last.received_at * 1000).toLocaleString()]);
    const sig = [last.snr != null ? `SNR ${last.snr}` : null, last.hops >= 0 ? (last.hops === 0 ? 'direct' : `${last.hops} hop${last.hops === 1 ? '' : 's'}`) : null].filter(Boolean).join(' · ');
    if (sig) rows.push(['Heard', sig]);
  }
  const note = node
    ? 'Location unknown: this node has not shared its position, so it is not drawn on the map.'
    : "Not on the map: no advert from this name has been heard and it is not in the radio's contact list, so its location is unknown. It will appear once its advert is heard.";
  const dlg = $('#dlg-sender');
  dlg.querySelector('.sender-body').innerHTML =
    `<h2>${esc(name)}</h2><p class="small muted">📍 ${esc(note)}</p>` +
    `<dl class="sender-facts">${rows.map(([k, v]) => `<dt>${esc(k)}</dt><dd>${esc(v)}</dd>`).join('')}</dl>`;
  const link = $('#sender-list');
  link.hidden = !node;
  if (node) link.href = `#map/node/${node.key}`;
  dlg.showModal();
}

$('#sender-list').addEventListener('click', () => $('#dlg-sender').close());

document.addEventListener('click', (e) => {
  const b = e.target.closest('.who-link[data-who]');
  if (!b || !thread) return;
  if (b.dataset.who === 'title') return showSender(thread.title, thread.node);
  const m = thread.messages[Number(b.dataset.who)];
  if (m) showSender(m.sender, m.node);
});

// ------------------------------------------------------------------ reply
// The reply arrow beside a message. In a channel it starts the message with "@[Name] ", the
// mention format MeshCore apps use; in a DM the box is already addressed, so it just opens it.
const REPLY_ICON =
  '<svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true"><path d="M9 6 L4 11 L9 16 M4 11 H14 A6 6 0 0 1 20 17 V19" ' +
  'fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/></svg>';

function reply(m) {
  const form = $('#compose form');
  if (!form) return openLoginDialog(); // read-only until logged in
  const box = form.text;
  if (thread?.kind === 'channel') {
    const rest = box.value.replace(/^@\[[^\]]*\]\s*/, ''); // replying to someone else replaces the mention
    box.value = `@[${m.sender}] ${rest}`;
  }
  box.focus();
  box.setSelectionRange(box.value.length, box.value.length);
  updateCounter();
}

document.addEventListener('click', (e) => {
  const b = e.target.closest('.reply[data-reply]');
  if (!b || !thread) return;
  const m = thread.messages[Number(b.dataset.reply)];
  if (m) reply(m);
});

// ------------------------------------------------------------------ sent messages

const STATUS = {
  queued: '⏳ waiting to send',
  sending: '⏳ sending',
  sent: '✓ sent',
  delivered: '✓✓ delivered',
  failed: '✗ not sent',
};

function mineBubble(m, when, kind) {
  let status = STATUS[m.status] || m.status;
  if (m.status === 'sent' && kind === 'dm') status = `✓ sent${m.route ? ` (${m.route})` : ''}, waiting for confirmation`;
  if (m.status === 'sent' && kind === 'channel') status = '✓ sent (channels have no delivery confirmation)';
  if (m.status === 'delivered' && m.rtt_ms != null) status += ` · ${m.rtt_ms} ms`;
  if (m.status === 'failed' && m.error) status += `: ${m.error}`;
  if (m.attempts > 1 && m.status !== 'failed') status += ` · try ${m.attempts}`;
  return (
    `<div class="bubble mine ${esc(m.status)}" title="sent as ${esc(m.sender)}">` +
    `<div class="text">${esc(m.text)}</div><div class="meta">${esc(timeFmt.format(when))} · ${esc(status)}</div></div>`
  );
}

// ------------------------------------------------------------------ compose

const utf8 = new TextEncoder();

function renderCompose() {
  const el = $('#compose');
  const a = auth();
  if (!current || !thread) {
    el.innerHTML = '';
    return;
  }
  if (!a.logged_in || a.must_change) {
    el.innerHTML = `<span class="muted small">Read-only. <button class="link" id="compose-login">Log in</button> to send.</span>`;
    $('#compose-login').addEventListener('click', openLoginDialog);
    return;
  }
  if (el.querySelector('form')?.dataset.key === `${current.kind}/${current.id}`) {
    el.querySelector('.limit').dataset.max = thread.max_bytes;
    updateCounter();
    return; // keep what the user is typing across refreshes
  }
  const where = thread.kind === 'channel' ? `# ${thread.title} (everyone on this channel)` : thread.title;
  el.innerHTML =
    `<form data-key="${esc(current.kind)}/${esc(current.id)}">` +
    `<textarea name="text" rows="2" placeholder="Message ${esc(where)}" required></textarea>` +
    `<div class="row"><span class="limit muted small" data-max="${thread.max_bytes}"></span>` +
    `<span class="send-error small" hidden></span>` +
    `<button type="submit" class="btn primary">Send</button></div></form>`;
  const form = el.querySelector('form');
  form.text.addEventListener('input', updateCounter);
  form.text.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      form.requestSubmit();
    }
  });
  form.addEventListener('submit', onSend);
  updateCounter();
}

function updateCounter() {
  const form = $('#compose form');
  if (!form) return;
  const lim = form.querySelector('.limit');
  const n = utf8.encode(form.text.value.trim()).length;
  const max = Number(lim.dataset.max);
  lim.textContent = `${n} / ${max} bytes`;
  lim.classList.toggle('over', n > max);
  form.querySelector('[type=submit]').disabled = n === 0 || n > max;
}

async function onSend(e) {
  e.preventDefault();
  const form = e.target;
  const err = form.querySelector('.send-error');
  const btn = form.querySelector('[type=submit]');
  btn.disabled = true;
  err.hidden = true;
  const body = { text: form.text.value.trim() };
  if (current.kind === 'ch') body.channel = Number(current.id);
  else body.dm = current.id;
  try {
    await post('api/send', body);
    form.text.value = '';
    updateCounter();
    await loadThread();
    $('#chat-messages').scrollTop = $('#chat-messages').scrollHeight;
    loadList();
  } catch (ex) {
    err.textContent = ex.message;
    err.hidden = false;
    if (ex.status === 401 || ex.status === 403) refreshAuth();
  } finally {
    updateCounter();
  }
}

// ------------------------------------------------------------------ refresh loop

function schedule(ms) {
  if (!visible) return;
  clearTimeout(timer);
  timer = setTimeout(refresh, ms);
}

async function refresh() {
  markThreadOpen();
  try {
    await loadList();
    await loadThread();
  } catch (e) {
    console.error('chat refresh failed', e);
    schedule(REFRESH_MS);
  }
}

export function showChat() {
  visible = true;
  refresh();
}

export function hideChat() {
  visible = false;
  clearTimeout(timer);
  timer = null;
}

export function onChatHashChange() {
  refresh();
}

onAuthChange(() => { renderCompose(); renderAdvert(); });

// ------------------------------------------------------------------ advert
// "Advert" announces this node, like the phone app's button: zero hop reaches only radios in
// direct range; flood is passed on by every repeater, so the whole mesh hears it (and it costs
// everyone airtime, so the server allows one every 5 minutes).
const advert = { choosing: false, busy: false, msg: '', error: false };

function renderAdvert() {
  const bar = $('#advert-bar');
  if (!bar) return;
  if (!fullyLoggedIn()) {
    bar.innerHTML = '';
    return;
  }
  const status = advert.msg ? `<p class="small ${advert.error ? 'error-text' : 'muted'}">${esc(advert.msg)}</p>` : '';
  bar.innerHTML = advert.choosing
    ? `<p class="small muted">Announce this node to:</p>
       <div class="advert-choices">
         <button class="btn" data-advert="zero" title="Only radios in direct range hear it">Zero hop<span>nearby only</span></button>
         <button class="btn" data-advert="flood" title="Every repeater passes it on">Flood<span>whole network</span></button>
         <button class="btn" data-advert="cancel">Cancel</button>
       </div>${status}`
    : `<button class="btn" data-advert="open" ${advert.busy ? 'disabled' : ''}>${advert.busy ? 'Sending advert…' : 'Send advert'}</button>${status}`;
}

async function sendAdvert(flood) {
  Object.assign(advert, { choosing: false, busy: true, msg: '', error: false });
  renderAdvert();
  try {
    const r = await post('api/radio/advert', { flood });
    let j = { status: 'queued' };
    for (let i = 0; i < 20 && (j.status === 'queued' || j.status === 'running'); i++) {
      await new Promise((res) => setTimeout(res, 1000));
      const res = await fetch(`api/radio/job?id=${r.id}`);
      if (res.ok) j = await res.json();
    }
    const what = flood ? 'Flood advert' : 'Zero-hop advert';
    if (j.status === 'done') Object.assign(advert, { msg: `✓ ${what} sent ${new Date().toLocaleTimeString()}` });
    else if (j.status === 'failed') Object.assign(advert, { msg: `✗ ${what} failed: ${j.error}`, error: true });
    else Object.assign(advert, { msg: `${what} is queued; the radio is busy.` });
  } catch (e) {
    Object.assign(advert, { msg: `✗ ${e.message}`, error: true });
  }
  advert.busy = false;
  renderAdvert();
}

$('#chat-list').addEventListener('click', (e) => {
  const b = e.target.closest('[data-advert]');
  if (!b) return;
  const a = b.dataset.advert;
  if (a === 'open') Object.assign(advert, { choosing: true, msg: '', error: false });
  else if (a === 'cancel') advert.choosing = false;
  else return sendAdvert(a === 'flood');
  renderAdvert();
});
