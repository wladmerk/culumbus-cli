'use strict';
/* culumbus: веб-интерфейс. Без сборки и зависимостей. Все данные от демона через /api/*.
   Текст, пришедший от демона (имена файлов и т. п.), вставляется только как текст, никогда как HTML. */
(() => {
const app = document.getElementById('app');

/* ---------- утилиты ---------- */
const SVGNS = 'http://www.w3.org/2000/svg';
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
const nf = new Intl.NumberFormat('ru-RU');
function bytes(n) {
  if (n == null) return '—';
  const u = ['Б', 'КБ', 'МБ', 'ГБ', 'ТБ'];
  let v = n, i = 0;
  while (v >= 1024 && i < 4) { v /= 1024; i++; }
  return (i === 0 ? String(Math.round(v)) : v.toFixed(v >= 100 ? 0 : 1).replace('.', ',')) + ' ' + u[i];
}
function plural(n, f) {
  const m = n % 100, d = n % 10;
  if (m > 10 && m < 20) return f[2];
  if (d === 1) return f[0];
  return d >= 2 && d <= 4 ? f[1] : f[2];
}
const count = (n, f) => `${nf.format(n)} ${plural(n, f)}`;
function ago(ts) {
  const d = Math.max(0, Math.round(Date.now() / 1000 - ts));
  if (d < 90) return `${d} с назад`;
  if (d < 5400) return `${Math.round(d / 60)} мин назад`;
  if (d < 172800) return `${Math.round(d / 3600)} ч назад`;
  return new Date(ts * 1000).toLocaleDateString('ru-RU');
}
function when(ts) {
  const d = new Date(ts * 1000), t = new Date();
  const hm = d.toLocaleTimeString('ru-RU', { hour: '2-digit', minute: '2-digit' });
  const day = (x) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const diff = Math.round((day(t) - day(d)) / 864e5);
  if (diff === 0) return `сегодня ${hm}`;
  if (diff === 1) return `вчера ${hm}`;
  return d.toLocaleDateString('ru-RU', { day: '2-digit', month: '2-digit' }) + ' ' + hm;
}
let toastTimer = 0;
function toast(msg, isErr) {
  document.querySelector('.toast')?.remove();
  const t = h('div', { class: 'toast' + (isErr ? ' err' : ''), role: 'status', text: msg });
  document.body.append(t);
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => t.remove(), 4500);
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
      const name = window.prompt('Название новой папки');
      if (!name || !name.trim()) return;
      try { const r = await api('POST', '/api/fs/mkdir', { path: data.path, name }); await load(r.path); } catch (e) { toast(e.message, true); }
    }
    function draw() {
      const list = h('div', { class: 'list', role: 'list' },
        data.dirs.length ? data.dirs.map((d) => h('button', { class: 'dir', type: 'button', role: 'listitem', onclick: () => load(d.path) }, icon('folder', 18), d.name))
          : h('div', { class: 'muted', style: 'padding:14px', text: 'Подпапок нет. Можно выбрать эту папку или создать новую.' }));
      const dlg = h('div', { class: 'modal', role: 'dialog', 'aria-modal': 'true', 'aria-label': title },
        h('div', { class: 'mh' }, h('h2', { text: title }), h('div', { class: 'crumb', text: data.path }),
          h('div', { class: 'tools' },
            h('button', { class: 'btn sm', type: 'button', disabled: !data.parent, onclick: () => load(data.parent), text: '↑ Вверх' }),
            h('button', { class: 'btn sm', type: 'button', onclick: () => load(data.home), text: 'Домой' }),
            h('button', { class: 'btn sm', type: 'button', onclick: mkdir, text: 'Новая папка' }),
            h('label', null, h('input', { type: 'checkbox', checked: hidden, onchange: (e) => { hidden = e.target.checked; load(data.path); } }), 'скрытые'))),
        list,
        h('div', { class: 'mf' }, data.writable ? null : h('span', { class: 'warn', text: 'В эту папку нельзя писать' }),
          h('button', { class: 'btn', type: 'button', onclick: () => done(null), text: 'Отмена' }),
          h('button', { class: 'btn primary', type: 'button', id: 'pick-ok', disabled: !data.writable, onclick: () => done(data.path), text: 'Выбрать эту папку' })));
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
    try { await navigator.clipboard.writeText(full()); toast('Отчёт скопирован'); } catch (e) { bg.querySelector('#rep-text').select(); toast('Выделено: нажмите Ctrl+C', true); }
  }
  async function save() {
    try { const r = await api('POST', '/api/report/save', { text: full() }); toast('Сохранено: ' + r.path); } catch (e) { toast(e.message, true); }
  }
  async function submit() {
    if (!R.res || !confirm('Создать обращение в ' + R.res.repo + ' от вашего аккаунта GitHub (через gh) с этим текстом?')) return;
    try { const r = await api('POST', '/api/report/submit', { title: R.title, note: R.note, with_paths: R.paths }); toast('Обращение создано: ' + r.url); window.open(r.url, '_blank', 'noopener'); } catch (e) { toast(e.message, true); }
  }
  function openGh() { if (R.res) window.open(R.res.url, '_blank', 'noopener'); }
  const title = h('input', { class: 'input', type: 'text', id: 'rep-title', placeholder: 'Коротко: что не так (необязательно)', 'aria-label': 'Заголовок', value: title0 || '', oninput: (e) => { R.title = e.target.value; } });
  const note = h('textarea', { class: 'input', id: 'rep-note', rows: 3, placeholder: 'Что делали, что ожидали и что получилось', 'aria-label': 'Описание', oninput: (e) => { R.note = e.target.value; } });
  const rebuild = () => build();
  title.addEventListener('change', rebuild); note.addEventListener('change', rebuild);
  const dlg = h('div', { class: 'modal wide', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'Сообщить о проблеме' },
    h('div', { class: 'mh' }, h('h2', { text: 'Сообщить о проблеме' }),
      h('div', { class: 'muted', style: 'font-size:13px;line-height:1.5', text: 'Ниже текст, который уйдёт в обращение на GitHub. Токены, ключи, почта и домашняя папка уже вычищены. Ничего не отправляется, пока вы сами не нажмёте кнопку на странице GitHub.' }),
      title, note,
      h('label', { class: 'opt', style: 'font-size:13px' }, h('input', { type: 'checkbox', onchange: (e) => { R.paths = e.target.checked; build(); } }), 'Оставить имена файлов и папок (по умолчанию скрыты)')),
    h('textarea', { class: 'input rep-text', id: 'rep-text', readonly: true, rows: 12, 'aria-label': 'Текст отчёта', value: 'Собираю отчёт…' }),
    h('div', { class: 'mf' },
      h('button', { class: 'btn', type: 'button', onclick: done, text: 'Закрыть' }),
      h('button', { class: 'btn', type: 'button', onclick: save, text: 'Сохранить файлом' }),
      h('button', { class: 'btn', type: 'button', onclick: copy, text: 'Копировать' }),
      h('button', { class: 'btn primary', type: 'button', id: 'rep-open', onclick: openGh, text: 'Открыть на GitHub' }),
      h('button', { class: 'btn', type: 'button', id: 'rep-gh', hidden: true, onclick: submit, text: 'Отправить через gh' })));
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
  } catch (e) { throw new Error('нет связи с демоном'); }
  if (r.status === 401) throw new AuthError();
  const txt = await r.text();
  let j;
  try { j = JSON.parse(txt); } catch { j = { ok: false, error: txt.slice(0, 200) }; }
  if (!r.ok || j.ok === false) throw new Error(j.error || `ошибка ${r.status}`);
  return j;
}

/* ---------- тема ---------- */
const THEMES = [['light', 'Светлая', 'Светлая тема'], ['dark', 'Тёмная', 'Тёмная тема'], ['system', 'Авто', 'Как в системе']];
function getTheme() { try { return localStorage.getItem('culumbus-theme') || localStorage.getItem('gdsync-theme') || 'system'; } catch { return 'system'; } }
function setTheme(t) {
  try { localStorage.setItem('culumbus-theme', t); } catch { /* нет хранилища: тема только на сессию */ }
  document.documentElement.dataset.theme = t;
  render(true);
}
document.documentElement.dataset.theme = getTheme();

/* ---------- состояние страницы ---------- */
const S = { st: null, log: [], logAt: 0, passes: -1, offline: false, auth: false, nextAt: 0, lastKey: '' };

const NAV = [
  ['status', 'Состояние', 'status'],
  ['folders', 'Папки', 'folder'],
  ['journal', 'Журнал', 'list'],
  ['settings', 'Настройки', 'gear'],
];
const route = () => { const r = location.hash.replace(/^#\/?/, '').split('?')[0]; return r === 'connect' || NAV.some((n) => n[0] === r) ? r : 'status'; };

/* ---------- каркас ---------- */
function shell(page, main, side) {
  const st = S.st, acc = st && st.account;
  const email = acc && acc.email && acc.email.includes('@') ? acc.email : '';
  const initials = email ? email.slice(0, 2).toUpperCase() : acc && acc.signed_in ? 'G' : '—';
  const nav = h('nav', { class: 'nav', 'aria-label': 'Разделы' },
    h('div', { class: 'brand' }, h('div', { class: 'logo', text: 'C' }), h('div', null, h('div', { text: 'Culumbus' }), st && st.version ? h('div', { class: 'ver', text: 'версия ' + st.version }) : null)),
    h('div', { class: 'menu' }, NAV.map(([id, title, ic]) => h('a', { href: '#/' + id, 'aria-current': id === page || (page === 'connect' && id === 'settings') ? 'page' : null }, icon(ic), title))),
    h('div', { class: 'navfoot' },
      h('div', { class: 'account' },
        h('div', { class: 'who' }, h('div', { class: 'avatar', text: initials }), h('div', { class: 'name', text: acc && acc.signed_in ? 'Google Drive' : 'Нет входа' })),
        h('div', { class: 'mail', text: email || (acc && acc.signed_in ? 'Вход выполнен' : 'Вход в Google не выполнен') }))));
  return h('div', { class: 'wrap' }, h('div', { class: 'shell' + (side ? '' : ' noside') }, nav, main, side));
}

/* ---------- экран «Состояние» ---------- */
function linkState(l) {
  const st = S.st, p = st.progress;
  if (p.active && p.link === l.drive_path) return ['info', `Идёт: ${p.done}/${p.total || '…'}`];
  if (st.paused) return ['', 'Пауза'];
  const r = l.last;
  if (!r) return ['', 'Ожидание'];
  if (r.error) return ['err', 'Ошибка'];
  if (r.guard) return ['warn', 'Остановлено защитой'];
  if (r.errors && r.errors.length) return ['err', 'Есть ошибки'];
  return ['ok', 'Синхронизировано'];
}
const KIND_LABEL = { download: 'Скачано', upload: 'Загружено', trash_cloud: 'Убрано в корзину Drive', trash_local: 'Убрано в корзину', rename: 'Переименовано', conflict: 'Конфликты', conflict_copy: 'Сохранены копии', adopt: 'Принято без пересылки' };
const EVENT_ICON = { download: 'down', upload: 'up', trash_cloud: 'trash', trash_local: 'trash', rename: 'swap', conflict: 'alert', conflict_copy: 'file', adopt: 'status', guard: 'alert', error: 'alert' };
const linkName = (l) => (l === '/' ? 'Файлы корня Drive' : l || '—');
function eventText(e) {
  const d = e.detail ? ` (${e.detail})` : '';
  const p = e.path || '';
  const more = !p && /^and (\d+) more/.exec(e.detail || '');
  if (more) return `${KIND_LABEL[e.kind] || e.kind}: и ещё ${nf.format(+more[1])} таких же за этот проход`;
  switch (e.kind) {
    case 'download': return p ? `Скачано: ${p}${d}` : `Скачано: ${e.detail}`;
    case 'upload': return p ? `Загружено: ${p}${d}` : `Загружено: ${e.detail}`;
    case 'trash_cloud': return `Убрано в корзину Drive: ${p}`;
    case 'trash_local': return `Убрано в корзину: ${p}`;
    case 'rename': return `Переименовано: ${e.detail}`;
    case 'conflict': return `Конфликт: ${p}. ${e.detail}`;
    case 'conflict_copy': return `Сохранена копия: ${p}`;
    case 'adopt': return p ? `Принято без пересылки: ${p}` : `Принято без пересылки: ${e.detail}`;
    case 'guard': return `Остановлено защитой: ${e.detail}`;
    case 'error': return `Ошибка${p ? ': ' + p : ''}${e.detail ? ' (' + e.detail + ')' : ''}`;
    default: return `${e.kind}: ${p}`;
  }
}
const levelCell = (lv) => lv === 'error' ? h('span', { class: 'err-t', text: 'Ошибка' }) : lv === 'warn' ? h('span', { class: 'warn-t', text: 'Внимание' }) : h('span', { class: 'ok-t', text: 'Готово' });

async function doPause(paused) {
  try { await api('POST', paused ? '/api/resume' : '/api/pause'); toast(paused ? 'Синхронизация возобновлена' : 'Синхронизация приостановлена'); poll(true); } catch (e) { toast(e.message, true); }
}
async function doSync() {
  try { await api('POST', '/api/sync', {}); toast('Проверка запущена'); poll(true); } catch (e) { toast(e.message, true); }
}

function pageStatus() {
  const st = S.st, p = st.progress, t = st.totals, acc = st.account;
  const state = st.state;

  const banners = [];
  if (!acc.signed_in) banners.push(h('div', { class: 'note info', role: 'note' }, h('b', { text: 'Вход в Google не выполнен' }), h('div', null, 'Без входа синхронизация не работает. ', h('a', { href: '#/connect', text: 'Подключить Google' }), '.')));
  if (st.crash) banners.push(h('div', { class: 'note err', role: 'alert' }, h('b', { text: 'Программа аварийно остановила проход' }),
    h('div', { text: `${when(st.crash.ts)} (версия ${st.crash.version}): ${st.crash.message}. Демон продолжает работать. Отчёт поможет это исправить.` }),
    h('div', { style: 'display:flex;gap:8px;margin-top:8px' },
      h('button', { class: 'btn sm primary', type: 'button', onclick: () => reportDialog('Авария: ' + st.crash.message), text: 'Сообщить о проблеме' }),
      h('button', { class: 'btn sm', type: 'button', onclick: async () => { try { await api('POST', '/api/crash/dismiss'); poll(true); } catch (e) { toast(e.message, true); } }, text: 'Скрыть' }))));
  if (state === 'needs_reauth') banners.push(h('div', { class: 'note err', role: 'alert' }, h('b', { text: 'Доступ к Google закрыт' }), h('div', null, h('a', { href: '#/connect', text: 'Войти заново' }), '.')));
  const lastErr = st.last_pass && st.last_pass.result && st.last_pass.result.ok === false ? st.last_pass.result.error : null;
  if (lastErr && state !== 'needs_reauth') banners.push(h('div', { class: 'note err', role: 'alert' }, h('b', { text: 'Ошибка прохода' }), h('div', { text: lastErr })));
  if (st.pending_conflicts > 0) banners.push(h('div', { class: 'note warn', role: 'alert' }, h('b', { text: `Конфликтов ждёт вашего решения: ${st.pending_conflicts}` }), h('div', null, 'Файл изменён и на компьютере, и в облаке; пока вы не выберете версию, он не трогается. ', h('a', { href: '#/journal', text: 'Выбрать версию' }), '.')));
  for (const l of st.links_list) if (l.last && l.last.guard) banners.push(h('div', { class: 'note warn', role: 'note' }, h('b', { text: `Остановлено защитой: ${l.drive_path}` }), h('div', { text: l.last.guard })));

  const rfRow = st.root_files && st.root_files.enabled
    ? h('div', { class: 'row' }, h('div', { class: 'tile' }, icon('file', 22)),
        h('div', { class: 'grow' }, h('div', { class: 't', text: 'Файлы корня Drive' }), h('div', { class: 's', text: st.root_files.enabled })),
        h('div', { class: 'size', text: '' }), h('span', { class: 'chip ok', text: 'Включено' }))
    : null;
  const topLinks = st.links_list.filter((l) => !l.drive_path.includes('/')); // только папки из корня Drive, без вложенных
  const nested = st.links_list.length - topLinks.length;
  const folders = (st.links_list.length || rfRow)
    ? h('div', { class: 'rows' }, topLinks.map((l) => {
        const [cls, label] = linkState(l);
        return h('div', { class: 'row' },
          h('div', { class: 'tile' }, icon('folder', 22)),
          h('div', { class: 'grow' }, h('div', { class: 't', text: l.drive_path }), h('div', { class: 's', text: l.local_dir + (l.files_only ? ` · только отмеченные файлы: ${l.picked}` : '') + (l.excluded.length ? ` · исключено: ${l.excluded.length}` : '') })),
          h('div', { class: 'size', text: bytes(l.size) }),
          h('span', { class: 'chip ' + cls, text: label }));
      }), rfRow, nested ? h('a', { class: 'muted', style: 'padding:6px 4px;font-size:13px', href: '#/folders', text: `и ещё вложенных: ${nested} (на странице «Папки»)` }) : null)
    : h('div', { class: 'empty' }, 'Папки ещё не добавлены. ', h('a', { href: '#/folders', text: 'Добавить папку' }));

  const main = h('main', { class: 'main' },
    h('div', { class: 'head' },
      h('div', null, h('h1', { text: 'Состояние' })),
      h('div', { class: 'actions' },
        h('button', { class: 'btn', type: 'button', onclick: () => doPause(st.paused) }, icon(st.paused ? 'play' : 'pause', 18), st.paused ? 'Продолжить' : 'Пауза'),
        h('button', { class: 'btn primary' + (p.active ? ' busy' : ''), type: 'button', disabled: st.paused || p.active || !acc.signed_in, 'aria-busy': p.active ? 'true' : null, onclick: doSync }, icon('sync', 18), 'Синхронизировать сейчас'))),
    banners,
    h('div', { class: 'cards' },
      h('div', { class: 'stat' }, h('div', { class: 'l', text: 'Папок' }), h('div', { class: 'v', text: nf.format(t.links) })),
      h('div', { class: 'stat' }, h('div', { class: 'l', text: 'Элементов' }), h('div', { class: 'v', text: nf.format(t.items) })),
      h('div', { class: 'stat' }, h('div', { class: 'l', text: 'На диске' }), h('div', { class: 'v', text: bytes(t.size) }))),
    h('section', { class: 'rows' }, h('div', { class: 'section-head' }, h('h2', { text: 'Папки' }), h('a', { class: 'more', href: '#/folders', text: 'Все папки' })), folders));

  /* правая панель */
  const dot = state === 'error' || state === 'needs_reauth' ? 'err' : st.paused ? 'idle' : '';
  const dstate = st.paused ? 'Пауза' : state === 'needs_reauth' ? 'Нужен вход' : state === 'error' ? 'Ошибка, повтор' : p.active ? 'Синхронизирует' : 'Работает';
  const big = st.paused ? 'Приостановлено' : p.active ? 'Идёт синхронизация' : state === 'error' || state === 'needs_reauth' ? 'Есть проблема' : 'Всё синхронизировано';
  const summary = h('div', { class: 'card' },
    h('div', { class: 'kv' }, h('span', { text: 'Демон' }), h('b', null, h('span', { class: 'dot ' + dot }), dstate)),
    h('div', { class: 'big', text: big }),
    h('div', { class: 'kv' }, h('span', { text: 'Следит за' }), h('span', { text: count(st.watching, ['папкой', 'папками', 'папками']) })),
    h('div', { class: 'kv' }, h('span', { text: 'Проверка Drive каждые' }), h('span', { text: `${st.poll_interval} с` })),
    h('div', { class: 'kv' }, h('span', { text: 'Следующая через' }), h('span', { id: 'countdown', text: st.paused ? '—' : `${Math.max(0, Math.round(S.nextAt - Date.now() / 1000))} с` })),
    h('div', { class: 'kv' }, h('span', { text: 'Свободно на диске' }), h('span', { text: bytes(t.disk_free) })),
    h('div', { class: 'kv' }, h('span', { text: 'Побеждает при конфликте' }), h('span', { text: st.settings.conflict === 'local' ? 'этот компьютер' : 'облако' })));

  const parts = [h('h2', { text: 'Сводка' }), summary];
  const big2 = [...st.links_list].sort((a, b) => b.size - a.size).slice(0, 2);
  if (big2.length) parts.push(h('section', { class: 'feed' }, h('h3', { style: 'font-size:18px;font-weight:800', text: 'Крупнейшие папки' }),
    h('div', { class: 'tiles' }, big2.map((l, i) => h('div', { class: i ? 'g' : 'y' }, h('div', { style: 'font-weight:800;font-size:15px;overflow-wrap:anywhere', text: l.drive_path }), h('div', { style: 'font-size:13px', text: `${bytes(l.size)} · ${nf.format(l.items)} эл.` }))))));
  if (p.active) {
    const frac = p.total ? p.done / p.total : 0, R = 34, C = 2 * Math.PI * R;
    const ring = document.createElementNS(SVGNS, 'svg');
    for (const [k, v] of Object.entries({ width: 84, height: 84, viewBox: '0 0 84 84' })) ring.setAttribute(k, v);
    for (const [col, off] of [['var(--chip)', 0], ['var(--accent)', C * (1 - frac)]]) {
      const c = document.createElementNS(SVGNS, 'circle');
      for (const [k, v] of Object.entries({ cx: 42, cy: 42, r: R, fill: 'none', stroke: col, 'stroke-width': 7, 'stroke-linecap': 'round', 'stroke-dasharray': C, 'stroke-dashoffset': off })) c.setAttribute(k, v);
      ring.append(c);
    }
    parts.push(h('div', { class: 'card' },
      h('div', { class: 'eyebrow', text: p.phase === 'listing' ? 'Читаю список Drive' : p.phase === 'scanning' ? 'Сравниваю папки' : 'Идёт синхронизация' }),
      h('div', { style: 'display:flex;align-items:center;gap:16px' },
        h('div', { class: 'ring' }, ring, h('div', { class: 'c', text: p.total ? Math.round(frac * 100) + '%' : '…' })),
        h('div', { style: 'min-width:0' }, h('div', { style: 'font-weight:800;overflow-wrap:anywhere', text: p.link || 'Drive' }), h('div', { class: 'muted', text: p.total ? `${nf.format(p.done)} из ${nf.format(p.total)}` : '' }))),
      p.current ? h('div', { class: 'muted', style: 'font-size:13px;overflow-wrap:anywhere', text: p.current }) : null));
  }
  return [main, h('aside', { class: 'side' }, parts)];
}

function pageSoon(title) {
  return [h('main', { class: 'main' }, h('div', { class: 'head' }, h('div', null, h('h1', { text: title }), h('div', { class: 'sub', text: 'Этот раздел готовится.' })))), null];
}

/* ---------- экран «Папки» ---------- */
const F = { rootFiles: null, nodes: new Map(), kids: new Map(), files: new Map(), fileLimit: new Map(), open: new Set(), pending: new Map(), root: '', disk: null, err: null, loaded: false, busy: false, rootEdit: false };
const parentOf = (p) => (p.includes('/') ? p.slice(0, p.lastIndexOf('/')) : '');
async function loadKids(path) {
  try {
    const r = await api('GET', '/api/tree?files=1&path=' + encodeURIComponent(path));
    F.root = r.root || ''; F.disk = r.disk_free; F.err = null;
    if (path === '' && r.root_files) F.rootFiles = r.root_files;
    F.kids.set(path, r.children.filter((c) => c.folder).map((c) => { F.nodes.set(c.path, c); return c.path; }));
    F.files.set(path, r.children.filter((c) => !c.folder).map((c) => { F.nodes.set(c.path, c); return c.path; }));
  } catch (e) {
    F.err = e.message;
    if (/loading/.test(e.message)) { F.err = null; clearTimeout(F.retry); F.retry = setTimeout(async () => { if (route() === 'folders') { await reloadTree(); redrawPage('folders'); } }, 3000); }
  }
}
async function reloadTree() {
  const open = ['', ...F.open];
  F.nodes.clear(); F.kids.clear(); F.files.clear();
  for (const p of open) await loadKids(p);
  redrawFolders();
}
/* что решил пользователь для родителя: добавить связь (дети входят) или убрать её (дети выходят) */
function inherited(path) {
  for (let a = parentOf(path); a; a = parentOf(a)) {
    const p = F.pending.get(a), n = F.nodes.get(a);
    if (p && n) { if (p.want && n.state === 'none') return true; if (!p.want && n.link_root) return false; }
  }
  return null;
}
const origChecked = (n) => n.state === 'synced' || (n.state === 'partial' && !n.contains_links);
function curChecked(n) {
  const p = F.pending.get(n.path);
  if (p) return p.want;
  const i = inherited(n.path);
  return i !== null ? i : origChecked(n);
}
const isDisabled = (n) => F.busy || inherited(n.path) !== null || (n.state === 'excluded' && !n.exclusion_root) || (n.state === 'partial' && n.contains_links);
function toggle(n) {
  const want = !curChecked(n);
  if (want === origChecked(n)) F.pending.delete(n.path); else F.pending.set(n.path, { want, mode: 'root', local: '' });
  redrawFolders();
}
async function toggleOpen(path) {
  if (F.open.has(path)) F.open.delete(path);
  else { F.open.add(path); if (!F.kids.has(path)) { redrawFolders(); await loadKids(path); } }
  redrawFolders();
}
/* какие действия за этим стоят */
function classify() {
  const ops = { remove: [], exclude: [], add: [], include: [] };
  for (const [path, p] of F.pending) {
    const n = F.nodes.get(path); if (!n) continue;
    if (p.want) { if (n.state === 'none') ops.add.push({ n, p }); else if (n.state === 'excluded' && n.exclusion_root) ops.include.push({ n, p }); }
    else if (n.link_root) ops.remove.push({ n, p });
    else if (n.state === 'synced' || n.state === 'partial') ops.exclude.push({ n, p });
  }
  return ops;
}
function nodeChip(n) {
  const p = F.pending.get(n.path);
  if (p) {
    if (p.want && n.state === 'none') return h('span', { class: 'chip info', text: 'Будет добавлена' });
    if (p.want) return h('span', { class: 'chip info', text: 'Будет включена' });
    return h('span', { class: 'chip info', text: n.link_root ? 'Будет убрана' : 'Будет исключена' });
  }
  const i = inherited(n.path);
  if (i === true) return h('span', { class: 'chip info', text: 'Войдёт в добавляемую' });
  if (i === false) return h('span', { class: 'chip', text: 'Уйдёт вместе с папкой' });
  switch (n.state) {
    case 'synced': return h('span', { class: 'chip ok', text: 'Синхронизировано' });
    case 'partial': return n.contains_links ? h('span', { class: 'chip warn', text: n.picked ? `Отмечено файлов: ${n.picked}` : 'Есть связи внутри' }) : h('span', { class: 'chip warn', text: `Часть: исключено ${n.excluded_count}` });
    case 'excluded': return n.exclusion_root ? h('span', { class: 'chip', text: 'Исключена' }) : h('span', { class: 'muted', style: 'font-size:13px', text: 'Исключена выше' });
    default: return h('span', { class: 'muted', style: 'font-size:13px', text: 'Не синхронизируется' });
  }
}
/* файлы папки: галочка отмечает файл для синхронизации или снимает отметку. В подключённой папке снятая галочка
   исключает файл; в неподключённой первая отметка создаёт связь «только отмеченные файлы» этой папки (без подпапок) */
async function toggleFile(n, on) {
  try {
    await api('POST', '/api/files/select', { drive_path: n.path, on });
    toast(on ? `Файл «${n.name}» синхронизируется` : `Файл «${n.name}» больше не синхронизируется: на компьютере и в Drive он остаётся как есть`);
    await reloadTree(); poll(true);
  } catch (e) { toast(e.message, true); }
  redrawFolders();
}
async function selectAllFiles(path, on) {
  try {
    const r = await api('POST', '/api/files/select-all', { folder: path, on });
    toast(on ? `Отмечено файлов: ${r.picked}. Файлы, которые появятся в папке позже, отмечайте отдельно.` : 'Отметки сняты: файлы на компьютере и в Drive остались как есть');
    await reloadTree(); poll(true);
  } catch (e) { toast(e.message, true); }
  redrawFolders();
}
function fileRows(path, depth, out) {
  const all = (F.files.get(path) || []).map((p) => F.nodes.get(p));
  if (!all.length) return;
  const lim = F.fileLimit.get(path) || 100, pad = `padding-left:${8 + depth * 24}px`;
  const parent = F.nodes.get(path);
  // у папки, которую подключили целиком, файлы исключают по одному; иначе можно отметить сразу все
  const whole = parent && (parent.state === 'synced' || parent.state === 'excluded' || (parent.state === 'partial' && !parent.contains_links));
  if (!whole) {
    const picked = all.filter((n) => n.state === 'synced').length;
    out.push(h('div', { class: 'tr sub filerow', style: pad },
      h('div', { style: 'grid-column:1/-1;display:flex;align-items:baseline;gap:14px;white-space:nowrap;min-width:0' },
        h('span', { class: 'muted', style: 'font-size:13px', text: `Файлов: ${nf.format(all.length)}, отмечено ${nf.format(picked)}` }),
        h('button', { class: 'linkbtn', type: 'button', disabled: F.busy, onclick: () => selectAllFiles(path, true), text: 'Отметить все' }),
        picked ? h('button', { class: 'linkbtn', type: 'button', disabled: F.busy, onclick: () => selectAllFiles(path, false), text: 'Снять все' }) : null)));
  }
  all.slice(0, lim).forEach((n) => {
    const dis = F.busy || (n.state === 'excluded' && !n.exclusion_root);
    const cb = h('input', { type: 'checkbox', disabled: dis, 'aria-label': `Синхронизировать файл ${n.name}`, onchange: (e) => toggleFile(n, e.target.checked) });
    cb.checked = n.state === 'synced';
    out.push(h('div', { class: 'tr sub filerow', style: pad },
      h('div', { class: 'cell-name' }, h('span', { class: 'chev-sp' }),
        h('label', { class: dis ? 'dis' : '' }, cb, h('span', { class: 'nm', style: 'min-width:0;font-weight:500', text: n.name }))),
      h('div', { class: 'num', text: '' }), h('div', { class: 'num', text: bytes(n.size) }),
      h('div', null, n.state === 'excluded' ? h('span', { class: 'chip', text: n.exclusion_root ? 'Исключён' : 'Исключён выше' }) : n.state === 'none' ? h('span', { class: 'muted', style: 'font-size:13px', text: 'не синхронизируется' }) : null)));
  });
  if (all.length > lim) out.push(h('div', { class: 'tr', style: pad }, h('button', { class: 'linkbtn', type: 'button', onclick: () => { F.fileLimit.set(path, lim + 200); redrawFolders(); }, text: `Показать ещё файлы (${all.length - lim})` })));
}
function treeRows(path, depth, out) {
  const kids = F.kids.get(path);
  if (!kids) { out.push(h('div', { class: 'tr last', style: `padding-left:${8 + depth * 24}px` }, h('span', { class: 'muted', text: 'Загрузка…' }))); return; }
  kids.forEach((cp) => {
    const n = F.nodes.get(cp), open = F.open.has(cp), dis = isDisabled(n);
    const cb = h('input', { type: 'checkbox', disabled: dis, 'aria-label': `Синхронизировать ${n.name}`, onchange: () => toggle(n) });
    cb.checked = curChecked(n);
    cb.indeterminate = !F.pending.has(cp) && n.state === 'partial' && inherited(cp) === null;
    const chev = (n.has_children || n.has_files)
      ? h('button', { class: 'chev', type: 'button', 'aria-expanded': String(open), 'aria-label': `${open ? 'Свернуть' : 'Развернуть'} ${n.name}`, onclick: () => toggleOpen(cp) }, icon('chev', 16))
      : h('span', { class: 'chev-sp' });
    const outside = n.local && F.root && !(n.local === F.root || n.local.startsWith(F.root + '/'));
    out.push(h('div', { class: 'tr' + (depth ? ' sub' : ''), style: `padding-left:${8 + depth * 24}px` },
      h('div', { class: 'cell-name' }, chev,
        h('label', { class: dis ? 'dis' : '' }, cb, h('span', { style: 'min-width:0' }, h('span', { class: 'nm', style: 'display:block', text: n.name }),
          n.local ? h('span', { class: 'loc', style: 'display:block', title: n.local, text: n.local + (outside ? ' · вне корня' : '') }) : null))),
      h('div', { class: 'num', text: nf.format(n.files) }),
      h('div', { class: 'num' + (n.size >= 5 * 2 ** 30 ? ' huge' : ''), text: bytes(n.size) }),
      h('div', null, nodeChip(n))));
    if (open) { treeRows(cp, depth + 1, out); fileRows(cp, depth + 1, out); }
  });
  if (!kids.length && !(F.files.get(path) || []).length) out.push(h('div', { class: 'tr last', style: `padding-left:${8 + depth * 24}px` }, h('span', { class: 'muted', text: 'Папок нет' })));
}
async function saveRoot(v) {
  try { const r = await api('POST', '/api/settings', { key: 'root', value: v }); F.root = r.value; F.rootEdit = false; toast('Корневая папка сохранена'); reloadTree(); } catch (e) { toast(e.message, true); }
}
function addsReady() {
  return classify().add.every(({ p }) => (p.mode === 'root' ? !!F.root : !!p.local.trim().startsWith('/')));
}
function refreshApply() { const b = document.getElementById('apply'); if (b) b.disabled = F.busy || !addsReady(); }
async function applyChanges() {
  const ops = classify();
  F.busy = true; redrawFolders();
  const done = [], bad = [];
  const run = async (label, f) => { try { await f(); done.push(label); } catch (e) { bad.push(`${label}: ${e.message}`); } };
  for (const { n } of ops.remove) await run(`убрана ${n.path}`, () => api('POST', '/api/links/remove', { drive_path: n.path }));
  for (const { n } of ops.exclude) await run(`исключена ${n.path}`, () => api('POST', '/api/exclude', { drive_path: n.path }));
  for (const { n, p } of ops.add) await run(`добавлена ${n.path}`, () => api('POST', '/api/links', { drive_path: n.path, local_dir: p.mode === 'custom' ? p.local.trim() : '' }));
  for (const { n } of ops.include) await run(`включена ${n.path}`, () => api('POST', '/api/include', { drive_path: n.path }));
  F.pending.clear(); F.busy = false;
  toast(bad.length ? `Не всё получилось: ${bad[0]}` : `Готово: ${done.length} ${plural(done.length, ['изменение', 'изменения', 'изменений'])}`, bad.length > 0);
  await reloadTree();
  poll(true);
}
function foldersSide() {
  const ops = classify(), total = ops.add.reduce((s, { n }) => s + n.size, 0) + ops.include.reduce((s, { n }) => s + n.size, 0);
  const any = ops.remove.length + ops.exclude.length + ops.add.length + ops.include.length;
  const parts = [h('h2', { text: 'Изменения' })];
  if (!any) {
    parts.push(h('div', { class: 'card' }, h('div', { class: 'eyebrow', text: 'Как это работает' }),
      h('div', { class: 'muted', style: 'line-height:1.5', text: 'Отметьте папки Drive, которые нужно держать на этом компьютере, и нажмите «Применить». Подпапки внутри синхронизируемой папки можно исключить: снимите с них галочку.' })));
    parts.push(h('div', { class: 'note info' }, h('b', { text: 'Снятие галочки безопасно' }), h('div', { text: 'Файлы на диске и в Drive остаются как есть, папка просто перестаёт синхронизироваться. Вернуть её можно в любой момент.' })));
    return h('aside', { class: 'side' }, parts);
  }
  const lines = [];
  ops.add.forEach(({ n }) => lines.push(['up', `Добавить «${n.path}»`, `${nf.format(n.files)} файлов, ${bytes(n.size)}`]));
  ops.include.forEach(({ n }) => lines.push(['up', `Включить «${n.path}»`, bytes(n.size)]));
  ops.exclude.forEach(({ n }) => lines.push(['trash', `Исключить «${n.path}»`, 'файлы останутся как есть']));
  ops.remove.forEach(({ n }) => lines.push(['trash', `Убрать «${n.path}»`, 'файлы останутся как есть']));
  parts.push(h('div', { class: 'card' }, h('div', { class: 'eyebrow', text: 'После «Применить»' }),
    h('div', { class: 'ops' }, lines.map(([ic, a, b]) => h('div', { class: 'op' }, icon(ic, 18), h('div', null, h('b', { text: a }), h('div', { class: 'muted', style: 'font-size:12px', text: b }))))),
    total ? h('div', { class: 'kv' }, h('span', { text: 'Будет скачано' }), h('b', { text: bytes(total) })) : null,
    F.disk != null ? h('div', { class: 'kv' }, h('span', { text: 'Свободно на диске' }), h('b', { text: bytes(F.disk) })) : null,
    h('button', { class: 'btn primary', id: 'apply', type: 'button', disabled: F.busy || !addsReady(), onclick: applyChanges, text: F.busy ? 'Применяю…' : 'Применить' }),
    h('button', { class: 'btn', type: 'button', disabled: F.busy, onclick: () => { F.pending.clear(); redrawFolders(); }, text: 'Отменить' })));
  if (F.disk != null && total > F.disk) parts.push(h('div', { class: 'note err', role: 'alert' }, h('b', { text: 'Не хватит места' }), h('div', { text: 'Свободного места меньше, чем нужно для загрузки.' })));
  else if (total >= 2 ** 30) parts.push(h('div', { class: 'note warn' }, h('b', { text: 'Большая загрузка' }), h('div', { text: 'Первая загрузка займёт заметное время. Подпапки, которые не нужны на этом компьютере, можно исключить заранее: снимите с них галочки.' })));
  ops.add.forEach(({ n, p }) => {
    const rootPath = F.root ? `${F.root}/${n.path}` : '';
    const inp = h('input', { class: 'input', type: 'text', 'aria-label': `Папка на диске для ${n.name}`, placeholder: '/mnt/data/папка', value: p.local, disabled: p.mode !== 'custom', oninput: (e) => { p.local = e.target.value; refreshApply(); } });
    parts.push(h('div', { class: 'card' }, h('div', { class: 'eyebrow', text: `Куда сохранить «${n.name}»` }),
      h('label', { class: 'opt' }, h('input', { type: 'radio', name: 'where-' + n.path, checked: p.mode === 'root', onchange: () => { p.mode = 'root'; redrawFolders(); } }),
        h('span', null, h('b', { text: 'В корневую папку' }), h('small', { text: rootPath || 'корневая папка не задана: задайте её вверху или выберите свою' }))),
      h('label', { class: 'opt' }, h('input', { type: 'radio', name: 'where-' + n.path, checked: p.mode === 'custom', onchange: () => { p.mode = 'custom'; redrawFolders(); } }),
        h('span', null, h('b', { text: 'В другую папку на диске' }), h('small', { text: 'любая, вне корня; путь начинается с /' }))),
      h('div', { class: 'pathrow' }, inp, h('button', { class: 'btn sm', type: 'button', onclick: async () => { const v = await pickDir(p.local || F.root, `Куда сохранить «${n.name}»`); if (v) { p.mode = 'custom'; p.local = v; redrawFolders(); } }, text: 'Выбрать…' })),
      h('div', { class: 'muted', style: 'font-size:12px;line-height:1.5', text: 'Папка не должна лежать внутри другой синхронизируемой. Если в ней уже есть такие же файлы, они принимаются без скачивания.' })));
  });
  return h('aside', { class: 'side' }, parts);
}
async function toggleRootFiles(on) {
  try {
    await api('POST', '/api/rootfiles', { enabled: on });
    toast(on ? 'Файлы корня диска синхронизируются' : 'Синхронизация файлов корня выключена');
    await reloadTree(); poll(true);
  } catch (e) { toast(e.message, true); }
  redrawFolders();
}
async function toggleRootFile(f, on) {
  try {
    await api('POST', on ? '/api/include' : '/api/exclude', { drive_path: f.path });
    toast(on ? `Файл «${f.name}» снова синхронизируется` : `Файл «${f.name}» исключён: на компьютере и в Drive он остаётся как есть`);
    await reloadTree(); poll(true);
  } catch (e) { toast(e.message, true); }
  redrawFolders();
}
function rootFilesCard() {
  const rf = F.rootFiles;
  if (!rf) return null;
  const noRoot = !F.root;
  const cb = h('input', { type: 'checkbox', checked: rf.enabled, disabled: noRoot && !rf.enabled, onchange: (e) => toggleRootFiles(e.target.checked) });
  const files = rf.files || [];
  const off = files.filter((f) => f.excluded).length;
  const list = rf.enabled && F.rfOpen && files.length
    ? h('div', { class: 'rflist' }, files.map((f) => h('label', { class: 'rffile' },
        h('input', { type: 'checkbox', checked: !f.excluded, onchange: (e) => toggleRootFile(f, e.target.checked) }),
        h('span', { class: 'n', text: f.name }), h('span', { class: 'muted', text: bytes(f.size) }))))
    : null;
  return h('div', { class: 'card rootcard' },
    h('label', { class: 'rootfiles' }, cb,
      h('div', { class: 'grow' }, h('b', { text: 'Файлы из корня диска' }),
        h('div', { class: 'muted', style: 'font-size:13px;line-height:1.5', text: noRoot && !rf.enabled
          ? 'Сначала задайте корневую папку (вверху справа): файлы корня будут лежать в ней.'
          : `Файлы, которые лежат прямо в корне Google Drive, вне папок: ${nf.format(rf.count)} шт., ${bytes(rf.size)}. На компьютере они появятся прямо в ${rf.local_dir || F.root}, подпапки корня эта галочка не трогает.` + (off ? ` Исключено файлов: ${off}.` : '') }))),
    rf.enabled && files.length ? h('button', { class: 'linkbtn', type: 'button', style: 'margin:0 0 4px 52px', onclick: () => { F.rfOpen = !F.rfOpen; redrawFolders(); }, text: F.rfOpen ? 'Скрыть список файлов' : 'Выбрать файлы…' }) : null,
    list);
}
function pageFolders() {
  if (!F.loaded) { F.loaded = true; loadKids('').then(redrawFolders); }
  const rows = [];
  if (F.kids.has('')) treeRows('', 0, rows);
  const root = F.rootEdit
    ? (() => { const i = h('input', { class: 'input', type: 'text', value: F.root, 'aria-label': 'Корневая папка', placeholder: '/home/user/GoogleDrive' }); return h('div', { class: 'rootbar' }, h('span', { class: 'k', text: 'Корень' }), i, h('button', { class: 'btn sm', type: 'button', onclick: async () => { const v = await pickDir(i.value || F.root, 'Корневая папка'); if (v) i.value = v; }, text: 'Выбрать…' }), h('button', { class: 'btn sm primary', type: 'button', onclick: () => saveRoot(i.value.trim()), text: 'Сохранить' }), h('button', { class: 'btn sm', type: 'button', onclick: () => { F.rootEdit = false; redrawFolders(); }, text: 'Отмена' })); })()
    : h('div', { class: 'rootbar' }, h('span', { class: 'k', text: 'Корень' }), h('span', { class: 'v', text: F.root || 'не задан' }), h('button', { class: 'linkbtn', type: 'button', onclick: () => { F.rootEdit = true; redrawFolders(); }, text: F.root ? 'Изменить' : 'Задать' }));
  const main = h('main', { class: 'main' },
    h('div', { class: 'head' }, h('div', null, h('h1', { text: 'Папки' }), h('div', { class: 'sub', text: 'Отметьте папки Google Drive, которые нужно держать на этом компьютере.' })), root),
    F.err ? h('div', { class: 'note err', role: 'alert' }, h('b', { text: 'Не удалось загрузить дерево' }), h('div', { text: F.err })) : null,
    rootFilesCard(),
    h('div', { class: 'card', style: 'padding:8px 8px 12px' }, h('div', { class: 'table tree' }, h('div', { style: 'min-width:620px' },
      h('div', { class: 'tr h', style: 'padding-left:8px' }, h('div', { text: 'Папка Drive' }), h('div', { class: 'num', text: 'Файлов' }), h('div', { class: 'num', text: 'Размер' }), h('div', { text: 'Состояние' })),
      rows.length ? rows : h('div', { class: 'tr last' }, h('span', { class: 'muted', text: F.err ? '' : 'Загрузка…' }))))));
  return [main, foldersSide()];
}
/* перерисовать только содержимое страницы (каркас и меню остаются); для экранов, которые сами хранят состояние */
/* перерисовка не должна сбрасывать прокрутку: узлы заменяются новыми, их scrollTop обнулился бы */
/* Обновление на месте: приводит `a` к виду `b`, сохраняя сами узлы (фокус, прокрутку, анимации). Полная замена
   дерева каждую секунду во время синхронизации давала мерцание, особенно в окне на WebKitGTK. */
function morph(a, b) {
  if (a.nodeType === 3 || b.nodeType === 3) {
    if (a.nodeType === b.nodeType) { if (a.data !== b.data) a.data = b.data; return a; }
    a.replaceWith(b); return b;
  }
  if (a.nodeName !== b.nodeName) { a.replaceWith(b); return b; }
  for (const n of a.getAttributeNames()) if (!b.hasAttribute(n)) a.removeAttribute(n);
  for (const n of b.getAttributeNames()) if (a.getAttribute(n) !== b.getAttribute(n)) a.setAttribute(n, b.getAttribute(n));
  if (a._ev) for (const [k, f] of Object.entries(a._ev)) a.removeEventListener(k, f);
  a._ev = b._ev;
  if (b._ev) for (const [k, f] of Object.entries(b._ev)) a.addEventListener(k, f);
  const ac = [...a.childNodes], bc = [...b.childNodes];
  for (let i = 0; i < bc.length; i++) { if (i < ac.length) morph(ac[i], bc[i]); else a.append(bc[i]); }
  while (a.childNodes.length > bc.length) a.lastChild.remove();
  const live = document.activeElement === a;
  if (a.nodeName === 'INPUT') {
    if (a.type === 'checkbox' || a.type === 'radio') a.checked = b.checked;
    else if (!live) a.value = b.getAttribute('value') || '';
  } else if (a.nodeName === 'TEXTAREA') { if (!live) a.value = b.value; }
  else if (a.nodeName === 'SELECT') { if (!live) a.selectedIndex = b.selectedIndex; }
  return a;
}
function keepScroll(fn) {
  const sel = ['.main', '.side', '.nav', '.shell'];
  const saved = sel.map((q) => [q, document.querySelector(q)?.scrollTop || 0]);
  const wy = window.scrollY;
  fn();
  for (const [q, v] of saved) { const el = document.querySelector(q); if (el && v) el.scrollTop = v; }
  if (wy) window.scrollTo(0, wy);
}
function redrawPage(page) {
  if (route() !== page) return;
  const m = document.querySelector('.main');
  if (!m) return;
  const [nm, ns] = PAGES[page]();
  keepScroll(() => {
    morph(m, nm);
    const sd = document.querySelector('.side');
    if (ns) { if (sd) morph(sd, ns); else document.querySelector('.main').after(ns); } else if (sd) sd.remove();
  });
}
const redrawFolders = () => redrawPage('folders');

/* ---------- экран «Журнал» ---------- */
const J = { pending: [], filter: 'all', events: [], next: null, loaded: false, loading: false, copies: [], cdir: '', attention: [], top: 0, view: 'events', ncopies: 12 };
const JPAGE = 10, JMORE = 25; // журнал короткий: десять последних событий, дальше по кнопке
const JF = [['all', 'Все', {}], ['load', 'Загрузки', { kind: 'download,upload' }], ['del', 'Удаления', { kind: 'trash_cloud,trash_local' }], ['conf', 'Конфликты', { kind: 'conflict,conflict_copy' }], ['err', 'Ошибки', { problems: '1' }]];
async function loadJournal(more) {
  if (J.loading) return;
  J.loading = true;
  try {
    const q = new URLSearchParams({ limit: String(more ? JMORE : JPAGE), ...JF.find((x) => x[0] === J.filter)[2] });
    if (more && J.next) q.set('before', J.next);
    const r = await api('GET', '/api/log?' + q);
    J.events = more ? J.events.concat(r.events) : r.events; J.next = r.next;
    if (!more) J.top = r.events.length ? r.events[0].id : 0;
    J.attention = await loadAttention();
    const c = await api('GET', '/api/conflicts'); J.copies = c.copies; J.cdir = c.dir; J.pending = c.pending || [];
    J.loaded = true;
  } catch (e) { toast(e.message, true); }
  J.loading = false;
  redrawPage('journal');
}
// «Требуют внимания»: проблемы только за последние сутки (старые остаются в журнале, но не висят карточкой)
const loadAttention = async () => (await api('GET', '/api/log?problems=1&limit=8&since=' + Math.floor(Date.now() / 1000 - 86400))).events.filter((e) => !/^waiting for your decision/.test(e.detail || '')).slice(0, 5); // ждущие решения конфликты показывает своя карточка
// живое обновление: подтягиваем только новые события и дописываем сверху
async function freshJournal() {
  if (J.loading || !J.loaded || route() !== 'journal') return;
  try {
    if (S.st && S.st.pending_conflicts !== J.pending.length) { const c = await api('GET', '/api/conflicts'); J.pending = c.pending || []; redrawPage('journal'); }
    const q = new URLSearchParams({ limit: '50', after: String(J.top), ...JF.find((x) => x[0] === J.filter)[2] });
    const r = await api('GET', '/api/log?' + q);
    if (!r.events.length) return;
    J.events = r.events.concat(J.events); J.top = r.events[0].id;
    if (r.events.some((e) => e.level !== 'ok')) J.attention = await loadAttention();
    redrawPage('journal');
  } catch { /* повторим на следующем опросе */ }
}
const JCLEAR = { all: [{}, 'весь журнал'], load: [{ kind: 'download,upload' }, 'загрузки'], del: [{ kind: 'trash_cloud,trash_local' }, 'удаления'], conf: [{ kind: 'conflict,conflict_copy' }, 'записи о конфликтах'], err: [{ problems: true }, 'ошибки и предупреждения'] };
async function clearJournal(id) {
  const [params, what] = JCLEAR[id];
  if (!window.confirm(`Очистить: ${what}?\nУдаляются только записи журнала. Файлы и синхронизация не затрагиваются.`)) return;
  try {
    const r = await api('POST', '/api/log/clear', params);
    toast(`Удалено записей: ${r.cleared}`);
    J.loaded = false; await loadJournal(false); S.logAt = 0; poll(true);
  } catch (e) { toast(e.message, true); }
}
const CHOICE_LABEL = { cloud: 'версия из облака', local: 'версия с этого компьютера', both: 'обе версии' };
async function resolveConflict(dp, choice) {
  try {
    await api('POST', '/api/conflicts/resolve', { drive_path: dp, choice });
    toast(`Выбрано: ${CHOICE_LABEL[choice]}`);
    J.loaded = false; await loadJournal(false); poll(true);
  } catch (e) { toast(e.message, true); }
}
function pendingCard() {
  if (!J.pending.length) return null;
  return h('div', { class: 'note warn', role: 'alert' },
    h('b', { text: 'Ждут вашего решения' }),
    h('div', { text: 'Эти файлы изменены и на компьютере, и в облаке. Пока вы не выберете, они не трогаются. Проигравшая версия сохраняется в отдельную папку.' }),
    J.pending.map((c) => h('div', { class: 'pend' },
      h('div', { class: 'pt', text: c.drive_path }),
      h('div', { class: 'ps', text: `на компьютере: ${c.local_size != null ? bytes(c.local_size) : 'нет'}${c.local_mtime ? ', ' + when(c.local_mtime) : ''} · в облаке: ${c.cloud_size != null ? bytes(c.cloud_size) : 'нет'}${c.cloud_modified ? ', ' + when(c.cloud_modified) : ''}` }),
      c.choice
        ? h('div', { class: 'ps', text: `Выбрано: ${CHOICE_LABEL[c.choice]}. Применится при ближайшем проходе.` })
        : h('div', { class: 'pbtns' },
            h('button', { class: 'btn sm', type: 'button', onclick: () => resolveConflict(c.drive_path, 'cloud'), text: 'Оставить облако' }),
            h('button', { class: 'btn sm', type: 'button', onclick: () => resolveConflict(c.drive_path, 'local'), text: 'Оставить этот компьютер' }),
            h('button', { class: 'btn sm', type: 'button', onclick: () => resolveConflict(c.drive_path, 'both'), text: 'Оставить обе' })))));
}
async function restoreCopy(c) {
  if (!window.confirm(`Вернуть эту копию на место?\nТекущий файл не пропадёт: он сам сохранится как новая копия. Вернувшийся файл потом синхронизируется как обычная правка.`)) return;
  try { await api('POST', '/api/conflicts/restore', { ts: c.ts, side: c.side, path: c.path }); toast('Копия возвращена на место'); J.loaded = false; await loadJournal(false); } catch (e) { toast(e.message, true); }
}
async function clearCopies() {
  if (!window.confirm('Сохранённые копии проигравших версий будут перемещены в корзину.\nЭто файлы, которые программа сберегла перед заменой. Продолжить?')) return;
  try { const r = await api('POST', '/api/conflicts/clear'); toast(`Убрано в корзину: ${r.removed}`); J.loaded = false; await loadJournal(false); } catch (e) { toast(e.message, true); }
}
async function setSetting(key, value, msg) {
  try { await api('POST', '/api/settings', { key, value }); toast(msg || 'Сохранено'); await poll(true); return true; } catch (e) { toast(e.message, true); return false; }
}
function eventsView(rows, cols) {
  return h('div', { style: 'display:flex;flex-direction:column;gap:20px' },
    h('div', { class: 'chips', role: 'group', 'aria-label': 'Фильтр событий' }, JF.map(([id, label]) => h('button', { class: 'pill', type: 'button', 'aria-pressed': String(J.filter === id), onclick: () => { J.filter = id; J.loaded = false; J.next = null; loadJournal(false); }, text: label })),
      J.events.length ? h('button', { class: 'pill', type: 'button', style: 'margin-left:auto', onclick: () => clearJournal(J.filter), text: J.filter === 'all' ? 'Очистить журнал' : `Очистить: ${JF.find((x) => x[0] === J.filter)[1].toLowerCase()}` }) : null),
    h('div', { class: 'card', style: 'padding:8px 8px 8px' }, h('div', { class: 'table' }, h('div', { class: 'in', style: 'min-width:640px' },
      h('div', { class: 'tr h', style: cols }, h('div', { text: 'Когда' }), h('div', { text: 'Папка' }), h('div', { text: 'Событие' }), h('div', { text: 'Статус' })),
      rows.length ? rows : h('div', { class: 'tr last' }, h('span', { class: 'muted', text: J.loading ? 'Загрузка…' : 'Событий нет.' }))))),
    J.next ? h('div', null, h('button', { class: 'btn', type: 'button', disabled: J.loading, onclick: () => loadJournal(true), text: J.loading ? 'Загрузка…' : 'Показать ещё' })) : null);
}
// проигравшие версии, которые программа сберегла перед заменой: та же таблица, что и у журнала
function copiesView() {
  const cols = 'grid-template-columns: 130px 2.6fr 1.3fr 90px 130px';
  const list = J.copies.slice(0, J.ncopies);
  const rows = list.map((c, i) => h('div', { class: 'tr' + (i === list.length - 1 ? ' last' : ''), style: cols },
    h('div', { class: 'muted', text: when(c.ts) }), h('div', { class: 'b', style: 'overflow-wrap:anywhere', text: c.path }),
    h('div', { text: c.side === 'local' ? 'с этого компьютера' : 'из облака' }), h('div', { class: 'muted', text: bytes(c.size) }),
    c.restorable ? h('button', { class: 'linkbtn', type: 'button', onclick: () => restoreCopy(c), text: 'Восстановить' }) : h('span')));
  return h('div', { style: 'display:flex;flex-direction:column;gap:20px' },
    h('div', { class: 'muted', style: 'font-size:13px;line-height:1.5', text: 'Версия, которую программа сохранила перед заменой. Пустые файлы (0 Б) восстанавливать не нужно: они затрут рабочий файл.' + (J.cdir ? ' Папка: ' + J.cdir : '') }),
    h('div', { class: 'card', style: 'padding:8px 8px 8px' }, h('div', { class: 'table' }, h('div', { class: 'in', style: 'min-width:640px' },
      h('div', { class: 'tr h', style: cols }, h('div', { text: 'Когда' }), h('div', { text: 'Файл' }), h('div', { text: 'Версия' }), h('div', { text: 'Размер' }), h('div')),
      rows.length ? rows : h('div', { class: 'tr last' }, h('span', { class: 'muted', text: 'Копий пока нет: конфликтов не было.' }))))),
    h('div', { style: 'display:flex;gap:8px;flex-wrap:wrap' },
      J.copies.length > J.ncopies ? h('button', { class: 'btn', type: 'button', onclick: () => { J.ncopies += 25; redrawPage('journal'); }, text: `Показать ещё (${J.copies.length - J.ncopies})` }) : null,
      J.copies.length ? h('button', { class: 'btn danger', type: 'button', onclick: clearCopies, text: 'Убрать копии в корзину' }) : null));
}
function pageJournal() {
  if (!J.loaded && !J.loading) loadJournal(false);
  const cols = 'grid-template-columns: 130px 1.1fr 2.6fr 120px';
  const rows = J.events.map((e, i) => h('div', { class: 'tr' + (i === J.events.length - 1 && !J.next ? ' last' : ''), style: cols },
    h('div', { class: 'muted', text: when(e.ts) }), h('div', { class: 'b', text: linkName(e.link) }), h('div', { text: eventText(e) }), levelCell(e.level)));
  const main = h('main', { class: 'main' },
    h('div', { class: 'head' }, h('div', null, h('h1', { text: 'Журнал' }), h('div', { class: 'sub', text: 'Что программа сделала с файлами. Удаления идут только в корзину, ничего не стирается насовсем.' }))),
    pendingCard(),
    (J.filter === 'all' && J.attention.length) ? h('div', { class: 'note warn', role: 'alert' },
      h('b', { text: 'Требуют внимания' }),
      J.attention.slice(0, 5).map((e) => h('div', { text: `${when(e.ts)} · ${linkName(e.link)} · ${eventText(e)}` })),
      h('div', null, h('button', { class: 'btn sm', type: 'button', onclick: () => clearJournal('err'), text: 'Убрать из списка' }))) : null,
    h('div', { class: 'chips', role: 'group', 'aria-label': 'Раздел' },
      h('button', { class: 'pill', type: 'button', 'aria-pressed': String(J.view === 'events'), onclick: () => { J.view = 'events'; redrawPage('journal'); }, text: 'События' }),
      h('button', { class: 'pill', type: 'button', 'aria-pressed': String(J.view === 'copies'), onclick: () => { J.view = 'copies'; redrawPage('journal'); }, text: J.copies.length ? `Сохранённые копии (${J.copies.length})` : 'Сохранённые копии' })),
    J.view === 'copies' ? copiesView() : eventsView(rows, cols));
  const win = S.st ? S.st.settings.conflict : 'cloud';
  const opt = (v, label, off) => h('label', { class: 'opt', style: off ? 'opacity:.6;cursor:default' : '' },
    h('input', { type: 'radio', name: 'win', checked: win === v, disabled: !!off, onchange: () => setSetting('conflict', v, 'Политика конфликтов сохранена').then(() => redrawPage('journal')) }),
    h('span', null, h('b', { text: label }), off ? h('small', { text: 'скоро' }) : null));
  const side = h('aside', { class: 'side' }, h('h2', { text: 'Конфликты' }),
    h('div', { class: 'card' }, h('div', { class: 'eyebrow', text: 'Если файл изменён с двух сторон' }),
      h('div', { style: 'display:flex;flex-direction:column;gap:12px' }, opt('cloud', 'Побеждает облако'), opt('local', 'Побеждает этот компьютер'), opt('ask', 'Спрашивать каждый раз')),
      h('div', { class: 'muted', style: 'font-size:13px;line-height:1.5', text: 'Проигравшая версия всегда сохраняется в отдельную папку, прежде чем её заменят.' })));
  return [main, side];
}

/* ---------- экран «Настройки» ---------- */
const ST = { cfg: null, ign: null, check: '', checkRes: null, allDefaults: false, loaded: false };
async function loadSettings() {
  try {
    ST.cfg = (await api('GET', '/api/settings')).settings;
    ST.ign = await api('GET', '/api/ignore');
    ST.autostart = (await api('GET', '/api/autostart')).enabled;
    ST.loaded = true;
  } catch (e) { toast(e.message, true); }
  redrawPage('settings');
}
async function saveSetting(key, value, msg) { if (await setSetting(key, value, msg)) await loadSettings(); else redrawPage('settings'); }
function selectField(label, key, opts, hint) {
  const cur = ST.cfg[key].value, list = opts.some(([v]) => v === cur) ? opts : [...opts, [cur, cur + ' с']];
  const id = 'f-' + key;
  const sel = h('select', { class: 'select', id, onchange: (e) => saveSetting(key, e.target.value) }, list.map(([v, t]) => h('option', { value: v, selected: v === cur, text: t })));
  return h('div', { class: 'field' }, h('label', { class: 'lab', for: id, text: label }), sel, hint ? h('div', { class: 'hint', text: hint }) : null);
}
async function ignoreAdd(input) {
  const p = input.value.trim(); if (!p) return;
  try { await api('POST', '/api/ignore', { pattern: p }); toast('Правило добавлено'); input.value = ''; await loadSettings(); } catch (e) { toast(e.message, true); }
}
async function ignoreRemove(p) { try { await api('POST', '/api/ignore/remove', { pattern: p }); toast('Правило удалено'); await loadSettings(); } catch (e) { toast(e.message, true); } }
async function ignoreCheck(path) {
  ST.check = path;
  try { ST.checkRes = path.trim() ? await api('GET', '/api/ignore/check?path=' + encodeURIComponent(path.trim())) : null; } catch (e) { ST.checkRes = null; toast(e.message, true); }
  redrawPage('settings');
}
function pageSettings() {
  if (!ST.loaded) {
    loadSettings();
    return [h('main', { class: 'main' }, h('div', { class: 'head' }, h('div', null, h('h1', { text: 'Настройки' }), h('div', { class: 'sub', text: 'Загрузка…' })))), h('aside', { class: 'side' })];
  }
  const st = S.st, linksN = st ? st.totals.links : 0, ign = ST.ign;
  const fmt = ST.cfg['docs-format'].value;
  const choice = (v, title, sub) => h('label', { class: 'choice' + (fmt === v ? ' on' : ''), style: linksN ? 'opacity:.7;cursor:default' : '' },
    h('div', { style: 'display:flex;gap:10px;align-items:flex-start' }, h('input', { type: 'radio', name: 'fmt', checked: fmt === v, disabled: linksN > 0, onchange: () => saveSetting('docs-format', v) }),
      h('span', null, h('b', { text: title }), h('br'), h('span', { class: 'muted', style: 'font-size:12px', text: sub }))));
  const defs = ST.allDefaults ? ign.defaults : ign.defaults.slice(0, 9);
  const ruleIn = h('input', { class: 'input', type: 'text', id: 'rule-in', placeholder: '*.log', 'aria-label': 'Новое правило', onkeydown: (e) => { if (e.key === 'Enter') ignoreAdd(e.target); } });
  const chkIn = h('input', { class: 'input', type: 'text', id: 'chk-in', value: ST.check, placeholder: 'docs/.~lock.report.docx#', 'aria-label': 'Путь для проверки', onkeydown: (e) => { if (e.key === 'Enter') ignoreCheck(e.target.value); } });
  const res = ST.checkRes && (ST.checkRes.ignored
    ? h('div', { class: 'note warn', role: 'status' }, h('b', { text: `Игнорируется правилом ${ST.checkRes.rule}` }))
    : h('div', { class: 'note info', role: 'status' }, h('b', { text: 'Не игнорируется' })));
  const main = h('main', { class: 'main' },
    h('div', { class: 'head' }, h('div', null, h('h1', { text: 'Настройки' }), h('div', { class: 'sub', text: 'Как часто проверять Drive, в каком формате хранить Google-документы и что не синхронизировать.' }))),
    h('section', { class: 'card sec' }, h('h2', { text: 'Синхронизация' }),
      h('div', { class: 'two' },
        selectField('Проверять Drive каждые', 'poll-interval', [['12', '12 секунд'], ['30', '30 секунд'], ['60', '1 минуту'], ['300', '5 минут']], 'Изменения на диске замечаются сразу.'),
        selectField('Ждать после правки документа в облаке', 'quiet-period', [['10', '10 секунд'], ['30', '30 секунд'], ['60', '1 минуту']], 'Google ещё досохраняет документ после закрытия.')),
      h('div', { class: 'field' }, h('div', { class: 'lab', text: 'Google-документы на диске' }),
        h('div', { class: 'two' }, choice('office', 'Microsoft Office', '.docx, .xlsx, .pptx'), choice('opendocument', 'OpenDocument', '.odt, .ods, .odp')),
        h('div', { class: 'hint', text: linksN ? 'Сменить формат можно только пока нет подключённых папок.' : 'Ярлыки вместо файлов не создаются.' }))),
    h('section', { class: 'card sec' },
      h('div', { class: 'section-head' }, h('h2', { text: 'Оформление' })),
      h('div', { class: 'theme', role: 'group', 'aria-label': 'Тема оформления', style: 'max-width:360px' }, THEMES.map(([id, label, full]) => h('button', { type: 'button', title: full, 'aria-label': full, 'aria-pressed': String(getTheme() === id), onclick: () => setTheme(id), text: label }))),
      h('div', { class: 'muted', style: 'font-size:13px', text: 'Авто берёт тему из системы. Выбор запоминается в этом браузере.' })),
    h('section', { class: 'card sec' },
      h('div', { class: 'section-head' }, h('h2', { text: 'Запуск' }),
        h('label', { class: 'opt' }, h('input', { type: 'checkbox', checked: !!ST.autostart, onchange: async (e) => { try { const r = await api('POST', '/api/autostart', { enabled: e.target.checked }); ST.autostart = r.enabled; toast(r.enabled ? 'Будет запускаться при входе в систему' : 'Автозапуск выключен'); } catch (err) { toast(err.message, true); ST.autostart = !e.target.checked; } redrawPage('settings'); } }), h('b', { text: 'Запускать при входе в систему' }))),
      h('div', { class: 'muted', style: 'line-height:1.5', text: 'Синхронизация стартует сама после входа в сеанс. Если установлена служба systemd, включается она, иначе автозапуск окна приложения в фоне.' })),
    h('section', { class: 'card sec' },
      h('div', { class: 'section-head' }, h('h2', { text: 'Значок в трее' }),
        h('label', { class: 'opt' }, h('input', { type: 'checkbox', checked: ST.cfg.tray.value === 'on', onchange: (e) => saveSetting('tray', e.target.checked ? 'on' : 'off', e.target.checked ? 'Значок включён' : 'Значок выключен') }), h('b', { text: 'Показывать значок' }))),
      h('div', { class: 'muted', style: 'line-height:1.5', text: 'Значок в панели показывает состояние: галочка, идёт синхронизация, пауза, проблема (красная метка). Клик открывает этот интерфейс, в меню есть «Синхронизировать сейчас» и «Пауза». На GNOME нужно расширение AppIndicator, на Hyprland панель с модулем tray (например waybar).' }),
      selectField('Цвет значка', 'tray-style', [['auto', 'Как тема рабочего стола'], ['light', 'Светлый (для тёмной панели)'], ['dark', 'Тёмный (для светлой панели)'], ['color', 'Цветной']], 'Чёрно-белый значок сам подстраивается под тему. Красная метка проблемы остаётся красной.')),
    h('section', { class: 'card sec' },
      h('div', { class: 'section-head' }, h('h2', { text: 'Игнорируемые файлы' }),
        h('label', { class: 'opt' }, h('input', { type: 'checkbox', checked: ign.defaults_on, onchange: (e) => saveSetting('ignore-defaults', e.target.checked ? 'on' : 'off') }), h('b', { text: 'Встроенный список' }))),
      h('div', { class: 'muted', style: 'line-height:1.5', text: 'Эти файлы не загружаются и не скачиваются, и ничего с ними не удаляется. Удобно для временных файлов редакторов.' }),
      h('div', { class: 'chips', style: 'opacity:' + (ign.defaults_on ? 1 : .5) }, defs.map((d) => h('span', { class: 'pat', text: d })),
        ign.defaults.length > 9 ? h('button', { class: 'linkbtn', type: 'button', onclick: () => { ST.allDefaults = !ST.allDefaults; redrawPage('settings'); }, text: ST.allDefaults ? 'свернуть' : `и ещё ${ign.defaults.length - 9}` }) : null),
      h('div', { class: 'hr' }, h('label', { class: 'lab muted', style: 'font-weight:800;font-size:13px', for: 'rule-in', text: 'Ваши правила (шаблон как в gitignore)' }),
        h('div', { class: 'pathrow' }, ruleIn, h('button', { class: 'btn primary', type: 'button', onclick: () => ignoreAdd(ruleIn), text: 'Добавить' })),
        ign.rules.map((r) => h('div', { class: 'rule' }, h('b', { text: r }), h('button', { class: 'linkbtn', style: 'color:var(--err)', type: 'button', 'aria-label': `Удалить правило ${r}`, onclick: () => ignoreRemove(r), text: 'Удалить' }))),
        h('div', { class: 'muted', style: 'font-size:12px', text: 'Примеры: *.log на любой глубине, /build только в корне папки, cache/ только папки, !keep.log вернуть файл.' })),
      h('div', { class: 'hr' }, h('label', { class: 'lab muted', style: 'font-weight:800;font-size:13px', for: 'chk-in', text: 'Проверить путь' }),
        h('div', { class: 'pathrow' }, chkIn, h('button', { class: 'btn', type: 'button', onclick: () => ignoreCheck(chkIn.value), text: 'Проверить' })), res)));
  const acc = st && st.account;
  const email = acc && acc.email && acc.email.includes('@') ? acc.email : '';
  const side = h('aside', { class: 'side' }, h('h2', { text: 'Доступ' }),
    h('div', { class: 'card' }, h('div', { class: 'eyebrow', text: 'Учётная запись Google' }),
      h('div', { class: 'copy' }, h('div', { class: 'avatar', text: email ? email.slice(0, 2).toUpperCase() : 'G' }), h('div', { class: 'm' }, h('div', { class: 'a', text: acc && acc.signed_in ? 'Вход выполнен' : 'Вход не выполнен' }), h('div', { class: 'b', text: email || '' }))),
      h('div', { class: 'muted', style: 'font-size:13px', text: 'Полный доступ к Google Drive. Вход действует, пока вы не выйдете.' }),
      h('a', { class: 'btn', href: '#/connect', text: acc && acc.signed_in ? 'Ключи и вход' : 'Подключить Google' })),
    h('div', { class: 'card' }, h('div', { class: 'eyebrow', text: 'Доступ к этому интерфейсу' }),
      h('div', { class: 'ok-t' }, h('span', { class: 'dot' }), `${ST.cfg['ui-listen'].value}:${ST.cfg['ui-port'].value}`),
      h('div', { class: 'muted', style: 'font-size:13px;line-height:1.5', text: 'Интерфейс слушает только этот компьютер. Чтобы открыть его с других ваших устройств, опубликуйте его через Tailscale (tailscale serve) и добавьте имя в настройку ui-hosts. В интернет он не выставляется.' }),
      h('div', { class: 'kv' }, h('span', { text: 'Токен доступа' }), h('span', { class: 'mono', text: '~/.config/culumbus/ui-token' }))),
    h('div', { class: 'card' }, h('div', { class: 'eyebrow', text: 'Что-то не работает?' }),
      h('div', { class: 'muted', style: 'font-size:13px;line-height:1.5', text: 'Соберём отчёт без паролей, почты и имён файлов. Вы прочитаете его и сами решите, отправлять ли на GitHub.' }),
      h('button', { class: 'btn', type: 'button', id: 'report-btn', onclick: reportDialog, text: 'Сообщить о проблеме' })),
    h('div', { class: 'note info' }, h('b', { text: 'Облака' }), h('div', { text: 'Позже сюда добавятся WebDAV, Dropbox и OneDrive.' })));
  return [main, side];
}

/* ---------- экран «Подключение Google» ---------- */
const C = { info: null, loaded: false, started: null, paste: '', busy: false, timer: 0, note: null };
function hashParams() { return new URLSearchParams(location.hash.split('?')[1] || ''); }
async function loadConnect() {
  try { C.info = await api('GET', '/api/google'); C.loaded = true; } catch (e) { toast(e.message, true); }
  redrawPage('connect');
}
function watchConnect() {
  clearInterval(C.timer);
  C.timer = setInterval(async () => {
    if (route() !== 'connect') { clearInterval(C.timer); return; }
    try {
      const before = C.info && C.info.signed_in;
      C.info = await api('GET', '/api/google');
      if (C.info.signed_in && !before) { C.started = null; toast('Вход выполнен'); poll(true); redrawPage('connect'); }
    } catch { /* повторим на следующем тике */ }
  }, 2000);
}
async function sendClient(body, label) {
  C.busy = true; redrawPage('connect');
  try { await api('POST', '/api/google/client', body); toast(`Ключи сохранены${label ? ': ' + label : ''}`); C.note = null; await loadConnect(); }
  catch (e) { C.note = { err: true, text: e.message }; }
  C.busy = false; redrawPage('connect');
}
async function readFile(file) {
  if (!file) return;
  if (file.size > 1024 * 1024) { C.note = { err: true, text: 'Файл слишком большой для ключей Google.' }; redrawPage('connect'); return; }
  sendClient({ json: await file.text() }, file.name);
}
async function startLogin() {
  C.busy = true; redrawPage('connect');
  try { const r = await api('POST', '/api/google/login/start'); C.started = { url: r.url, redirect: r.redirect }; C.note = null; window.open(r.url, '_blank', 'noopener'); watchConnect(); }
  catch (e) { C.note = { err: true, text: e.message }; }
  C.busy = false; redrawPage('connect');
}
async function finishLogin() {
  C.busy = true; redrawPage('connect');
  try { await api('POST', '/api/google/login/finish', { redirect_url: C.paste }); C.started = null; C.paste = ''; C.note = null; toast('Вход выполнен'); await loadConnect(); poll(true); }
  catch (e) { C.note = { err: true, text: e.message }; }
  C.busy = false; redrawPage('connect');
}
async function doLogout() {
  try { await api('POST', '/api/google/logout'); toast('Вы вышли из Google'); await loadConnect(); poll(true); } catch (e) { toast(e.message, true); }
}
function pageConnect() {
  if (!C.loaded) { loadConnect(); return [h('main', { class: 'main' }, h('div', { class: 'head' }, h('div', null, h('h1', { text: 'Подключение Google' }), h('div', { class: 'sub', text: 'Загрузка…' })))), h('aside', { class: 'side' })]; }
  const p = hashParams();
  if (p.get('done')) { setTimeout(() => { history.replaceState(null, '', '#/connect'); poll(true); toast('Вход выполнен'); }, 0); }
  const info = C.info, remote = !['127.0.0.1', 'localhost', '[::1]'].includes(location.hostname);
  const err = p.get('error') ? { err: true, text: p.get('error') } : C.note;
  const dz = h('label', { class: 'drop', id: 'drop' },
    h('input', { type: 'file', accept: '.json,application/json', 'aria-label': 'Файл ключей Google (JSON)', onchange: (e) => readFile(e.target.files[0]) }),
    h('b', { text: 'Выберите JSON-файл или перетащите его сюда' }), h('div', { style: 'font-size:13px;margin-top:4px', text: 'client_secret_….json, скачанный из Google Cloud Console' }));
  dz.addEventListener('dragover', (e) => { e.preventDefault(); dz.classList.add('over'); });
  dz.addEventListener('dragleave', () => dz.classList.remove('over'));
  dz.addEventListener('drop', (e) => { e.preventDefault(); dz.classList.remove('over'); readFile(e.dataTransfer.files[0]); });
  const idIn = h('input', { class: 'input', type: 'text', id: 'cid', autocomplete: 'off', spellcheck: 'false', placeholder: '123456-abc.apps.googleusercontent.com', 'aria-label': 'Идентификатор клиента' });
  const secIn = h('input', { class: 'input', type: 'password', id: 'csec', autocomplete: 'off', placeholder: 'GOCSPX-…', 'aria-label': 'Секрет клиента' });
  const pasteIn = h('input', { class: 'input', type: 'text', value: C.paste, placeholder: 'http://127.0.0.1:8484/?code=…&state=…', 'aria-label': 'Адрес после входа', oninput: (e) => { C.paste = e.target.value; } });
  const how = h('details', { class: 'how' }, h('summary', { text: 'Как получить ключи' }), h('ol', null,
    h('li', { text: 'Откройте console.cloud.google.com и создайте проект (или выберите существующий).' }),
    h('li', { text: 'Включите «Google Drive API»: APIs & Services → Library.' }),
    h('li', { text: 'Настройте экран согласия (OAuth consent screen). Для личного использования переведите приложение в режим «In production»: иначе вход действует всего 7 дней.' }),
    h('li', { text: 'Credentials → Create credentials → OAuth client ID → тип «Desktop app».' }),
    h('li', { text: 'Скачайте JSON (кнопка Download) и загрузите его здесь, либо скопируйте идентификатор и секрет.' })));
  const step1 = h('div', { class: 'step' }, h('div', { class: 'num-c' + (info.client ? ' done' : ''), text: info.client ? '✓' : '1' }),
    h('div', { class: 'body' }, h('h2', { text: 'Ключи Google' }),
      info.client ? h('div', null, h('span', { class: 'chip ok', text: 'Ключи загружены' }), ' ', h('span', { class: 'muted mono', text: `…${info.client_hint}` })) : h('span', { class: 'chip warn', text: 'Ключей ещё нет' }),
      dz,
      h('div', { class: 'eyebrow', text: 'Или введите вручную' }),
      h('div', { class: 'pathrow' }, idIn, secIn, h('button', { class: 'btn', type: 'button', disabled: C.busy, onclick: () => sendClient({ client_id: idIn.value, client_secret: secIn.value }), text: 'Сохранить' })),
      how));
  const started = C.started && h('div', { class: 'note info', role: 'status' }, h('b', { text: 'Окно входа открыто' }),
    h('div', null, 'Войдите в Google и подтвердите доступ. ', h('a', { href: C.started.url, target: '_blank', rel: 'noopener', text: 'Не открылось? Откройте ссылку.' })),
    h('div', { class: 'muted', style: 'color:inherit', text: remote ? 'Вы открыли интерфейс не на этом компьютере: после входа браузер покажет ошибку «страница недоступна». Это нормально. Скопируйте полный адрес из адресной строки и вставьте ниже.' : 'Если интерфейс открыт на этом же компьютере, вход завершится сам. Если нет, вставьте адрес из адресной строки после входа.' }),
    h('div', { class: 'pathrow' }, pasteIn, h('button', { class: 'btn primary', type: 'button', disabled: C.busy || !C.paste, onclick: finishLogin, text: 'Завершить вход' })));
  const step2 = h('div', { class: 'step' }, h('div', { class: 'num-c' + (info.signed_in ? ' done' : ''), text: info.signed_in ? '✓' : '2' }),
    h('div', { class: 'body' }, h('h2', { text: 'Вход' }),
      info.signed_in ? h('div', null, h('span', { class: 'chip ok', text: 'Вход выполнен' }), ' ', h('b', { text: info.email || '' }))
        : h('div', { class: 'muted', text: info.client ? 'Нажмите кнопку: откроется окно Google.' : 'Сначала загрузите ключи.' }),
      h('div', { class: 'pathrow' },
        h('button', { class: 'btn primary', type: 'button', disabled: C.busy || !info.client, onclick: startLogin, text: info.signed_in ? 'Войти заново' : 'Войти через Google' }),
        info.signed_in ? h('button', { class: 'btn danger', type: 'button', onclick: doLogout, text: 'Выйти' }) : null),
      started));
  const step3 = h('div', { class: 'step' }, h('div', { class: 'num-c' + (info.signed_in ? ' done' : ''), text: info.signed_in ? '✓' : '3' }),
    h('div', { class: 'body' }, h('h2', { text: 'Папки' }),
      h('div', { class: 'muted', text: info.signed_in ? 'Можно выбирать, что синхронизировать.' : 'После входа выберите папки Drive.' }),
      info.signed_in ? h('div', { class: 'pathrow' }, h('a', { class: 'btn primary', href: '#/folders', text: 'Выбрать папки' })) : null));
  const main = h('main', { class: 'main' },
    h('div', { class: 'head' }, h('div', null, h('h1', { text: 'Подключение Google' }), h('div', { class: 'sub', text: 'Ключи приложения и вход в аккаунт. Всё делается здесь, терминал не нужен.' }))),
    err ? h('div', { class: 'note ' + (err.err ? 'err' : 'info'), role: 'alert' }, h('b', { text: 'Не получилось' }), h('div', { text: err.text })) : null,
    h('div', { class: 'card sec' }, h('div', { class: 'steps' }, step1, step2, step3)));
  const side = h('aside', { class: 'side' }, h('h2', { text: 'О безопасности' }),
    h('div', { class: 'card' }, h('div', { class: 'eyebrow', text: 'Где хранятся ключи' }),
      h('div', { class: 'muted', style: 'font-size:14px;line-height:1.5', text: 'Файл ключей и токен входа лежат в каталоге настроек программы на этом компьютере и доступны только вашему пользователю. Секрет клиента интерфейс обратно не показывает.' })),
    h('div', { class: 'note info' }, h('b', { text: 'Вход через Tailscale' }), h('div', { text: 'Открыли интерфейс с другого устройства? Google вернёт вас на адрес 127.0.0.1 именно того устройства. Просто скопируйте этот адрес и вставьте его в поле выше.' })));
  return [main, side];
}

const PAGES = { status: pageStatus, folders: pageFolders, journal: pageJournal, settings: pageSettings, connect: pageConnect };
const SELF = new Set(['folders', 'settings', 'connect']); // экраны, которые сами хранят состояние и не перерисовываются по опросу

/* ---------- отрисовка и опрос ---------- */
function render(force) {
  const page = route();
  if (S.auth) {
    app.replaceChildren(h('div', { class: 'wrap' }, h('div', { class: 'card', style: 'max-width:34rem;margin:4rem auto' },
      h('h1', { style: 'font-size:26px', text: 'Нужен доступ' }),
      h('div', { text: 'Откройте интерфейс по ссылке с токеном: выполните на этом компьютере' }),
      h('pre', { style: 'background:var(--chip);padding:12px;border-radius:12px;margin:0', text: 'culumbus ui' }))));
    return;
  }
  if (!S.st) { app.replaceChildren(h('div', { class: 'wrap' }, h('div', { class: 'empty', text: S.offline ? 'Нет связи с демоном. Запущен ли он? (culumbus status)' : 'Загрузка…' }))); return; }
  if (SELF.has(page) && S.drawn === page && !force) return; // эти экраны перерисовывают себя сами: ввод не должен теряться
  const key = page + '|' + getTheme() + '|' + JSON.stringify({ ...S.st, uptime_s: 0, next_poll_in_s: 0 }) + JSON.stringify(S.log.slice(0, 8)) + S.offline;
  if (!force && key === S.lastKey) { tickCountdown(); return; }
  S.lastKey = key;
  const [main, side] = PAGES[page]();
  const samePage = S.drawn === page;
  S.drawn = page;
  const root = shell(page, main, side);
  if (S.offline) root.querySelector('.main')?.prepend(h('div', { class: 'note err', role: 'alert' }, h('b', { text: 'Нет связи с демоном' }), h('div', { text: 'Данные могут быть устаревшими.' })));
  if (samePage && app.firstElementChild) keepScroll(() => morph(app.firstElementChild, root)); else app.replaceChildren(root);
}
function tickCountdown() {
  const el = document.getElementById('countdown');
  if (el && S.st && !S.st.paused) el.textContent = `${Math.max(0, Math.round(S.nextAt - Date.now() / 1000))} с`;
}
let pollTimer = 0, polling = false;
async function poll(now) {
  if (polling && !now) return;
  polling = true;
  clearTimeout(pollTimer);
  try {
    S.st = await api('GET', '/api/status');
    S.nextAt = Date.now() / 1000 + (S.st.next_poll_in_s || 0);
    S.offline = false; S.auth = false;
    const busy = S.st.progress.active;
    if (route() === 'journal' && J.loaded && !J.loading) freshJournal();
    if (S.st.passes !== S.passes || busy || Date.now() - S.logAt > 10000) {
      S.log = (await api('GET', '/api/log?limit=8')).events;
      S.passes = S.st.passes; S.logAt = Date.now();
    }
  } catch (e) {
    if (e instanceof AuthError) S.auth = true; else S.offline = true;
  }
  render();
  polling = false;
  pollTimer = setTimeout(poll, S.st && S.st.progress.active ? 1000 : 2500);
}
window.addEventListener('hashchange', () => render(true));
document.addEventListener('visibilitychange', () => { if (!document.hidden) poll(true); });
setInterval(tickCountdown, 1000);
poll(true);
})();
