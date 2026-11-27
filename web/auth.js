// Login for the send features. Viewing needs no login.
//
// The server decides everything (session cookie is HttpOnly); this module only shows state
// and the two dialogs. A login with the default password must change it before sending:
// the change dialog cannot be skipped except by logging out again.

const $ = (sel) => document.querySelector(sel);

let state = { logged_in: false, must_change: false };
const listeners = new Set();

export const auth = () => state;
export const onAuthChange = (fn) => listeners.add(fn);

// Every POST carries this header; the server refuses POSTs without it (cross-site protection).
export async function post(path, body) {
  const res = await fetch(path, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'X-Requested-With': 'meshcore-mapper' },
    body: JSON.stringify(body ?? {}),
    credentials: 'same-origin',
  });
  let data = {};
  try {
    data = await res.json();
  } catch {}
  if (!res.ok) throw Object.assign(new Error(data.error || `request failed (${res.status})`), { status: res.status });
  return data;
}

export const fullyLoggedIn = () => state.logged_in && !state.must_change;

function render() {
  // Settings (including changing the password) exist only for a logged-in user.
  $('#auth-btn').textContent = fullyLoggedIn() ? 'Log out' : 'Log in';
  $('#nav-settings').hidden = !fullyLoggedIn();
  listeners.forEach((fn) => fn(state));
}

export async function refreshAuth() {
  try {
    state = await (await fetch('api/auth', { credentials: 'same-origin' })).json();
  } catch {
    state = { logged_in: false, must_change: false };
  }
  render();
  // Logged in earlier with the default password and closed the page: finish the change now.
  if (state.logged_in && state.must_change) openPasswordDialog({ forced: true });
}

// ------------------------------------------------------------------ dialogs

let loginPassword = ''; // kept only until the forced change completes

function showError(form, msg) {
  const p = form.querySelector('.error');
  p.textContent = msg || '';
  p.hidden = !msg;
}

function openLoginDialog() {
  const dlg = $('#dlg-login');
  const form = dlg.querySelector('form');
  form.reset();
  showError(form, '');
  dlg.showModal();
  form.password.focus();
}

function openPasswordDialog({ forced }) {
  const dlg = $('#dlg-password');
  const form = dlg.querySelector('form');
  form.reset();
  showError(form, '');
  dlg.dataset.forced = forced ? '1' : '';
  dlg.querySelector('.forced-note').hidden = !forced;
  // In the forced flow the user just typed the current password; don't ask again.
  const needCurrent = !(forced && loginPassword);
  form.current.closest('label').hidden = !needCurrent;
  form.current.required = needCurrent;
  dlg.querySelector('.cancel').textContent = forced ? 'Log out' : 'Cancel';
  dlg.showModal();
  (needCurrent ? form.current : form.new).focus();
}

async function logout() {
  try {
    await post('api/logout');
  } catch {}
  loginPassword = '';
  await refreshAuth();
}

// ------------------------------------------------------------------ show/hide password

const EYE =
  '<svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true"><path fill="none" stroke="currentColor" stroke-width="2" d="M1 12s4-7 11-7 11 7 11 7-4 7-11 7S1 12 1 12z"/><circle cx="12" cy="12" r="3" fill="none" stroke="currentColor" stroke-width="2"/></svg>';
const EYE_OFF =
  '<svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true"><path fill="none" stroke="currentColor" stroke-width="2" d="M1 12s4-7 11-7c2.2 0 4.1.7 5.7 1.7M23 12s-4 7-11 7c-2.2 0-4.1-.7-5.7-1.7"/><circle cx="12" cy="12" r="3" fill="none" stroke="currentColor" stroke-width="2"/><path stroke="currentColor" stroke-width="2" d="M3 3l18 18"/></svg>';

/** Give each *new* password input an eye button that shows/hides what was typed.
 *  Not on current-password fields (login, "Current password"): a password manager fills those,
 *  and an eye there would reveal the stored password to anyone looking at the screen. */
export function addPasswordToggles(root = document) {
  root.querySelectorAll('input[type=password][autocomplete="new-password"]:not([data-pw-toggle])').forEach((input) => {
    input.dataset.pwToggle = '1';
    // While visible, stop the phone keyboard from "correcting" the password.
    input.setAttribute('autocapitalize', 'off');
    input.setAttribute('autocorrect', 'off');
    input.spellcheck = false;
    const wrap = document.createElement('span');
    wrap.className = 'pw-wrap';
    input.replaceWith(wrap);
    wrap.appendChild(input);
    const btn = document.createElement('button');
    btn.type = 'button'; // never submits the form
    btn.className = 'pw-eye';
    const set = (shown) => {
      input.type = shown ? 'text' : 'password';
      btn.innerHTML = shown ? EYE_OFF : EYE;
      btn.setAttribute('aria-label', shown ? 'Hide password' : 'Show password');
      btn.setAttribute('aria-pressed', String(shown));
      btn.title = shown ? 'Hide password' : 'Show password';
    };
    set(false);
    btn.addEventListener('click', () => {
      set(input.type === 'password');
      input.focus();
    });
    wrap.appendChild(btn);
    // Hide again whenever the form is reset (after a save, or when a dialog reopens).
    input.form?.addEventListener('reset', () => set(false));
  });
}

export function initAuth() {
  addPasswordToggles();
  $('#auth-btn').addEventListener('click', () => (state.logged_in && !state.must_change ? logout() : openLoginDialog()));

  const loginForm = $('#dlg-login form');
  loginForm.addEventListener('submit', async (e) => {
    e.preventDefault();
    const btn = loginForm.querySelector('[type=submit]');
    btn.disabled = true;
    try {
      const r = await post('api/login', { password: loginForm.password.value });
      loginPassword = loginForm.password.value;
      $('#dlg-login').close();
      state = { logged_in: true, must_change: r.must_change };
      if (r.must_change) {
        render();
        openPasswordDialog({ forced: true });
      } else {
        loginPassword = '';
        render();
      }
    } catch (err) {
      showError(loginForm, err.message);
    } finally {
      btn.disabled = false;
    }
  });
  $('#dlg-login .cancel').addEventListener('click', () => $('#dlg-login').close());

  const pwDlg = $('#dlg-password');
  const pwForm = pwDlg.querySelector('form');
  pwForm.addEventListener('submit', async (e) => {
    e.preventDefault();
    if (pwForm.new.value !== pwForm.confirm.value) return showError(pwForm, 'The two new passwords do not match.');
    const btn = pwForm.querySelector('[type=submit]');
    btn.disabled = true;
    try {
      const current = pwForm.current.closest('label').hidden ? loginPassword : pwForm.current.value;
      await post('api/password', { current, new: pwForm.new.value });
      loginPassword = '';
      pwDlg.close();
      await refreshAuth();
    } catch (err) {
      showError(pwForm, err.message);
    } finally {
      btn.disabled = false;
    }
  });
  pwDlg.querySelector('.cancel').addEventListener('click', () => {
    pwDlg.close();
    if (pwDlg.dataset.forced) logout(); // can't keep a default-password session
  });
  // Esc on the forced dialog also counts as giving up.
  pwDlg.addEventListener('cancel', () => {
    if (pwDlg.dataset.forced) logout();
  });

  refreshAuth();
}

export { openLoginDialog };
