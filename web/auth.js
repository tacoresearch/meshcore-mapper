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

function render() {
  const btn = $('#auth-btn');
  const chg = $('#auth-change');
  if (state.logged_in && !state.must_change) {
    btn.textContent = 'Log out';
    chg.hidden = false;
  } else {
    btn.textContent = 'Log in';
    chg.hidden = true;
  }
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

export function initAuth() {
  $('#auth-btn').addEventListener('click', () => (state.logged_in && !state.must_change ? logout() : openLoginDialog()));
  $('#auth-change').addEventListener('click', () => openPasswordDialog({ forced: false }));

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
