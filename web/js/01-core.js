'use strict';
/* culumbus: веб-интерфейс. Без сборки и зависимостей. Все данные от демона через /api/*.
   Текст, пришедший от демона (имена файлов и т. п.), вставляется только как текст, никогда как HTML. */
(() => {
const app = document.getElementById('app');

/* ---------- утилиты ---------- */
const SVGNS = 'http://www.w3.org/2000/svg';
// тот же значок, что у вкладки браузера и AppImage
const LOGO = "data:image/svg+xml,%3Csvg%20xmlns='http://www.w3.org/2000/svg'%20viewBox='0%200%2032%2032'%3E%3Crect%20width='32'%20height='32'%20rx='9'%20fill='%234B50D6'/%3E%3Cg%20fill='%23fff'%3E%3Ccircle%20cx='11'%20cy='17.6'%20r='4.4'/%3E%3Ccircle%20cx='16.2'%20cy='14.2'%20r='5.6'/%3E%3Ccircle%20cx='21.6'%20cy='17.4'%20r='4.6'/%3E%3Crect%20x='11'%20y='17.2'%20width='10.8'%20height='4.8'/%3E%3C/g%3E%3Cg%20fill='none'%20stroke='%234B50D6'%20stroke-width='1.7'%20stroke-linecap='round'%20stroke-linejoin='round'%3E%3Cpath%20d='M13.6%2020.6v-5M11.8%2017.2l1.8-1.9%201.8%201.9'/%3E%3Cpath%20d='M18.8%2015.4v5M17%2018.8l1.8%201.9%201.8-1.9'/%3E%3C/g%3E%3C/svg%3E";
function h(tag, a, ...kids) {
  const e = document.createElement(tag);
  if (a) for (const [k, v] of Object.entries(a)) {
    if (v == null || v === false) continue;
    if (k === 'class') e.className = v;
    else if (k === 'text') e.textContent = v;
    else if (k.startsWith('on')) { (e._ev ||= {})[k.slice(2)] = v; e.addEventListener(k.slice(2), v); }
    else e.setAttribute(k, v === true ? '' : v);
  }
  for (const c of kids.flat()) {
    if (c == null || c === false) continue;
    e.append(c.nodeType ? c : document.createTextNode(String(c)));
  }
  return e;
}
const ICONS = {
  status: ['M12 3a9 9 0 1 0 0 18a9 9 0 0 0 0-18', 'M8 12.5l2.7 2.7L16 9.5'],
  folder: ['M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z'],
  list: ['M5 6h14M5 12h14M5 18h9'],
  gear: ['M12 9a3 3 0 1 0 0 6a3 3 0 0 0 0-6', 'M12 3v3M12 18v3M3 12h3M18 12h3M5.6 5.6l2.1 2.1M16.3 16.3l2.1 2.1M18.4 5.6l-2.1 2.1M7.7 16.3l-2.1 2.1'],
  down: ['M12 4v11M7 11l5 5 5-5M5 20h14'],
  up: ['M12 20V9M7 13l5-5 5 5M5 4h14'],
  trash: ['M4 7h16', 'M10 11v6M14 11v6', 'M6 7l1 13h10l1-13', 'M9 7V4h6v3'],
  swap: ['M7 7h11l-3-3M17 17H6l3 3'],
  alert: ['M12 3l10 18H2z', 'M12 10v5', 'M12 18v.5'],
  file: ['M6 3h8l4 4v14H6z', 'M14 3v4h4'],
  help: ['M12 3a9 9 0 1 0 0 18a9 9 0 0 0 0-18', 'M9.5 9.5a2.5 2.5 0 1 1 3.6 2.2c-.7.4-1.1.9-1.1 1.8', 'M12 16.8v.2'],
  plus: ['M12 5v14M5 12h14'],
  chev: ['M9 6l6 6-6 6'],
  pause: ['M8 5v14M16 5v14'],
  play: ['M7 4l13 8-13 8z'],
  sync: ['M20 11a8 8 0 0 0-14.5-3.5M4 4v4h4', 'M4 13a8 8 0 0 0 14.5 3.5M20 20v-4h-4'],
};
function icon(name, size = 20) {
  const s = document.createElementNS(SVGNS, 'svg');
  for (const [k, v] of Object.entries({ width: size, height: size, viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', 'stroke-width': 2, 'stroke-linecap': 'round', 'stroke-linejoin': 'round', 'aria-hidden': 'true' })) s.setAttribute(k, v);
  for (const d of ICONS[name] || []) { const p = document.createElementNS(SVGNS, 'path'); p.setAttribute('d', d); s.append(p); }
  return s;
}
/* ---------- облака и аккаунты ---------- */
const PROV = { google: ['Google Drive', 'G'], dropbox: ['Dropbox', 'D'], onedrive: ['OneDrive', 'O'] };
const accounts = () => (S.st && S.st.accounts) || [];
const acctById = (id) => accounts().find((a) => a.id === id);
const provName = (p) => (PROV[p] || [p])[0];
const acctName = (a) => `${provName(a.provider)} · ${a.label || a.email}`;
const acctState = (a) => (!a.signed_in || a.state === 'needs_reauth' ? 'warn' : a.state === 'error' ? 'err' : 'ok');
const acctStateText = (a) => (acctState(a) === 'warn' ? t('Нужен вход') : acctState(a) === 'err' ? t('Ошибка') : t('Работает'));
/* значок облака: буква на цветном круге (цвет задаёт класс cl-google, cl-dropbox, cl-onedrive) */
function cloudMark(provider) { return h('span', { class: 'cl-mark cl-' + provider, 'aria-hidden': 'true', title: provName(provider), text: (PROV[provider] || ['', '?'])[1] }); }
function bytes(n) {
  if (n == null) return '—';
  const u = [t('Б'), t('КБ'), t('МБ'), t('ГБ'), t('ТБ')];
  let v = n, i = 0;
  while (v >= 1024 && i < 4) { v /= 1024; i++; }
  return (i === 0 ? String(Math.round(v)) : v.toFixed(v >= 100 ? 0 : 1).replace('.', LANG === 'en' ? '.' : ',')) + ' ' + u[i];
}
// ru: три формы; en, de: две ("one|other" в словаре по первой русской форме)
function plural(n, f) {
  if (LANG !== 'ru') { const p = (t(f[0]) || '').split('|'); return p.length > 1 ? (n === 1 ? p[0] : p[1]) : f[0]; }
  const m = n % 100, d = n % 10;
  if (m > 10 && m < 20) return f[2];
  if (d === 1) return f[0];
  return d >= 2 && d <= 4 ? f[1] : f[2];
}
const count = (n, f) => `${nf.format(n)} ${plural(n, f)}`;
function ago(ts) {
  const d = Math.max(0, Math.round(Date.now() / 1000 - ts));
  if (d < 90) return t('{d} с назад', { d: d });
  if (d < 5400) return t('{v} мин назад', { v: Math.round(d / 60) });
  if (d < 172800) return t('{v} ч назад', { v: Math.round(d / 3600) });
  return new Date(ts * 1000).toLocaleDateString(LOCALES[LANG]);
}
function when(ts) {
  const d = new Date(ts * 1000), now = new Date();
  const hm = d.toLocaleTimeString(LOCALES[LANG], { hour: '2-digit', minute: '2-digit' });
  const day = (x) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const diff = Math.round((day(now) - day(d)) / 864e5);
  if (diff === 0) return t('сегодня {hm}', { hm: hm });
  if (diff === 1) return t('вчера {hm}', { hm: hm });
  return d.toLocaleDateString(LOCALES[LANG], { day: '2-digit', month: '2-digit' }) + ' ' + hm;
}
let toastTimer = 0;
function toast(msg, isErr) {
  document.querySelector('.toast')?.remove();
  const el = h('div', { class: 'toast' + (isErr ? ' err' : ''), role: 'status', text: msg });
  document.body.append(el);
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.remove(), 4500);
}

/* ---------- выбор папки на диске ---------- */
function pickDir(start, title) {
  return new Promise((resolve) => {
    let data = null, hidden = false;
    const bg = h('div', { class: 'modal-bg', onclick: (e) => { if (e.target === bg) done(null); } });
    const onkey = (e) => { if (e.key === 'Escape') done(null); };
    const done = (v) => { document.removeEventListener('keydown', onkey); bg.remove(); resolve(v); };
    document.addEventListener('keydown', onkey);
    async function load(path) {
      try { data = await api('GET', '/api/fs?' + new URLSearchParams({ path: path || '', hidden: hidden ? '1' : '' })); } catch (e) { toast(e.message, true); if (!data) { done(null); return; } }
      draw();
    }
    async function mkdir() {
      const name = window.prompt(t('Название новой папки'));
      if (!name || !name.trim()) return;
      try { const r = await api('POST', '/api/fs/mkdir', { path: data.path, name }); await load(r.path); } catch (e) { toast(e.message, true); }
    }
    function draw() {
      const list = h('div', { class: 'list', role: 'list' },
        data.dirs.length ? data.dirs.map((d) => h('button', { class: 'dir', type: 'button', role: 'listitem', onclick: () => load(d.path) }, icon('folder', 18), d.name))
          : h('div', { class: 'muted', style: 'padding:14px', text: t('Подпапок нет. Можно выбрать эту папку или создать новую.') }));
      const dlg = h('div', { class: 'modal', role: 'dialog', 'aria-modal': 'true', 'aria-label': title },
        h('div', { class: 'mh' }, h('h2', { text: title }), h('div', { class: 'crumb', text: data.path }),
          h('div', { class: 'tools' },
            h('button', { class: 'btn sm', type: 'button', disabled: !data.parent, onclick: () => load(data.parent), text: t('↑ Вверх') }),
            h('button', { class: 'btn sm', type: 'button', onclick: () => load(data.home), text: t('Домой') }),
            h('button', { class: 'btn sm', type: 'button', onclick: mkdir, text: t('Новая папка') }),
            h('label', null, h('input', { type: 'checkbox', checked: hidden, onchange: (e) => { hidden = e.target.checked; load(data.path); } }), t('скрытые')))),
        list,
        h('div', { class: 'mf' }, data.writable ? null : h('span', { class: 'warn', text: t('В эту папку нельзя писать') }),
          h('button', { class: 'btn', type: 'button', onclick: () => done(null), text: t('Отмена') }),
          h('button', { class: 'btn primary', type: 'button', id: 'pick-ok', disabled: !data.writable, onclick: () => done(data.path), text: t('Выбрать эту папку') })));
      bg.replaceChildren(dlg);
    }
    document.body.append(bg);
    load(start && start.startsWith('/') ? start : '');
  });
}

/* ---------- сообщить о проблеме ---------- */
function reportDialog(title0) {
  const R = { title: title0 || '', note: '', paths: false, res: null };
  const bg = h('div', { class: 'modal-bg', onclick: (e) => { if (e.target === bg) done(); } });
  const onkey = (e) => { if (e.key === 'Escape') done(); };
  const done = () => { document.removeEventListener('keydown', onkey); bg.remove(); };
  document.addEventListener('keydown', onkey);
  async function build() {
    try { R.res = await api('POST', '/api/report', { title: R.title, note: R.note, with_paths: R.paths }); } catch (e) { toast(e.message, true); return; }
    const pre = bg.querySelector('#rep-text');
    if (pre) pre.value = `# ${R.res.title}\n\n${R.res.body}`;
    const gh = bg.querySelector('#rep-gh'); if (gh) gh.hidden = !R.res.gh;
  }
  const full = () => `# ${R.res.title}\n\n${R.res.body}`;
  async function copy() {
    try { await navigator.clipboard.writeText(full()); toast(t('Отчёт скопирован')); } catch (e) { bg.querySelector('#rep-text').select(); toast(t('Выделено: нажмите Ctrl+C'), true); }
  }
  async function save() {
    try { const r = await api('POST', '/api/report/save', { text: full() }); toast(t('Сохранено: ') + r.path); } catch (e) { toast(e.message, true); }
  }
  async function submit() {
    if (!R.res || !confirm(t('Создать обращение в ') + R.res.repo + t(' от вашего аккаунта GitHub (через gh) с этим текстом?'))) return;
    try { const r = await api('POST', '/api/report/submit', { title: R.title, note: R.note, with_paths: R.paths }); toast(t('Обращение создано: ') + r.url); window.open(r.url, '_blank', 'noopener'); } catch (e) { toast(e.message, true); }
  }
  function openGh() { if (R.res) window.open(R.res.url, '_blank', 'noopener'); }
  const title = h('input', { class: 'input', type: 'text', id: 'rep-title', placeholder: t('Коротко: что не так (необязательно)'), 'aria-label': t('Заголовок'), value: title0 || '', oninput: (e) => { R.title = e.target.value; } });
  const note = h('textarea', { class: 'input', id: 'rep-note', rows: 3, placeholder: t('Что делали, что ожидали и что получилось'), 'aria-label': t('Описание'), oninput: (e) => { R.note = e.target.value; } });
  const rebuild = () => build();
  title.addEventListener('change', rebuild); note.addEventListener('change', rebuild);
  const dlg = h('div', { class: 'modal wide', role: 'dialog', 'aria-modal': 'true', 'aria-label': t('Сообщить о проблеме') },
    h('div', { class: 'mh' }, h('h2', { text: t('Сообщить о проблеме') }),
      h('div', { class: 'muted', style: 'font-size:13px;line-height:1.5', text: t('Ниже текст, который уйдёт в обращение на GitHub. Токены, ключи, почта и домашняя папка уже вычищены. Ничего не отправляется, пока вы сами не нажмёте кнопку на странице GitHub.') }),
      title, note,
      h('label', { class: 'opt', style: 'font-size:13px' }, h('input', { type: 'checkbox', onchange: (e) => { R.paths = e.target.checked; build(); } }), t('Оставить имена файлов и папок (по умолчанию скрыты)'))),
    h('textarea', { class: 'input rep-text', id: 'rep-text', readonly: true, rows: 12, 'aria-label': t('Текст отчёта'), value: t('Собираю отчёт…') }),
    h('div', { class: 'mf' },
      h('button', { class: 'btn', type: 'button', onclick: done, text: t('Закрыть') }),
      h('button', { class: 'btn', type: 'button', onclick: save, text: t('Сохранить файлом') }),
      h('button', { class: 'btn', type: 'button', onclick: copy, text: t('Копировать') }),
      h('button', { class: 'btn primary', type: 'button', id: 'rep-open', onclick: openGh, text: t('Открыть на GitHub') }),
      h('button', { class: 'btn', type: 'button', id: 'rep-gh', hidden: true, onclick: submit, text: t('Отправить через gh') })));
  bg.append(dlg);
  document.body.append(bg);
  build();
}

/* ---------- API ---------- */
class AuthError extends Error {}
async function api(method, path, body) {
  let r;
  try {
    r = await fetch(path, { method, credentials: 'same-origin', headers: { 'X-Culumbus': '1', 'Content-Type': 'application/json' }, body: body ? JSON.stringify(body) : undefined });
  } catch (e) { throw new Error(t('нет связи с демоном')); }
  if (r.status === 401) throw new AuthError();
  const txt = await r.text();
  let j;
  try { j = JSON.parse(txt); } catch { j = { ok: false, error: txt.slice(0, 200) }; }
  if (!r.ok || j.ok === false) throw new Error(j.error || t('ошибка {status}', { status: r.status }));
  return j;
}

/* ---------- тема ---------- */
const THEMES = [['light', T('Светлая'), T('Светлая тема')], ['dark', T('Тёмная'), T('Тёмная тема')], ['system', T('Авто'), T('Как в системе')]];
function getTheme() { try { return localStorage.getItem('culumbus-theme') || localStorage.getItem('gdsync-theme') || 'system'; } catch { return 'system'; } }
function setTheme(theme) {
  try { localStorage.setItem('culumbus-theme', theme); } catch { /* нет хранилища: тема только на сессию */ }
  document.documentElement.dataset.theme = theme;
  render(true);
}
document.documentElement.dataset.theme = getTheme();

