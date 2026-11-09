'use strict';
/* gdsync: веб-интерфейс. Без сборки и зависимостей. Все данные от демона через /api/*.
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
    else if (k.startsWith('on')) e.addEventListener(k.slice(2), v);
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

/* ---------- API ---------- */
class AuthError extends Error {}
async function api(method, path, body) {
  let r;
  try {
    r = await fetch(path, { method, credentials: 'same-origin', headers: { 'X-GDSync': '1', 'Content-Type': 'application/json' }, body: body ? JSON.stringify(body) : undefined });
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
function getTheme() { try { return localStorage.getItem('gdsync-theme') || 'system'; } catch { return 'system'; } }
function setTheme(t) {
  try { localStorage.setItem('gdsync-theme', t); } catch { /* нет хранилища: тема только на сессию */ }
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
const route = () => { const r = location.hash.replace(/^#\/?/, '').split('?')[0]; return NAV.some((n) => n[0] === r) ? r : 'status'; };

/* ---------- каркас ---------- */
function shell(page, main, side) {
  const st = S.st, acc = st && st.account;
  const email = acc && acc.email && acc.email.includes('@') ? acc.email : '';
  const initials = email ? email.slice(0, 2).toUpperCase() : acc && acc.signed_in ? 'G' : '—';
  const nav = h('nav', { class: 'nav', 'aria-label': 'Разделы' },
    h('div', { class: 'brand' }, h('div', { class: 'logo', text: 'g' }), 'gdsync'),
    h('div', { class: 'menu' }, NAV.map(([id, title, ic]) => h('a', { href: '#/' + id, 'aria-current': id === page ? 'page' : null }, icon(ic), title))),
    h('div', { class: 'navfoot' },
      h('div', { class: 'account' },
        h('div', { class: 'who' }, h('div', { class: 'avatar', text: initials }), h('div', { class: 'name', text: acc && acc.signed_in ? 'Google Drive' : 'Нет входа' })),
        h('div', { class: 'mail', text: email || (acc && acc.signed_in ? 'Вход выполнен' : 'Вход в Google не выполнен') })),
      h('div', { class: 'theme', role: 'group', 'aria-label': 'Тема оформления' }, THEMES.map(([id, label, full]) => h('button', { type: 'button', title: full, 'aria-label': full, 'aria-pressed': String(getTheme() === id), onclick: () => setTheme(id), text: label })))));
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
  let sub;
  if (!acc.signed_in) sub = 'Вход в Google не выполнен.';
  else if (state === 'needs_reauth') sub = 'Нужно войти в Google заново.';
  else if (st.paused) sub = 'Синхронизация приостановлена.';
  else if (p.active) sub = `Идёт синхронизация${p.link ? ': ' + p.link : ''}.`;
  else if (state === 'error') sub = 'Последняя проверка завершилась ошибкой, программа повторит попытку.';
  else sub = 'Всё синхронизировано.' + (st.last_pass ? ` Последняя проверка Drive ${ago(st.last_pass.time)}.` : '');

  const banners = [];
  if (!acc.signed_in) banners.push(h('div', { class: 'note info', role: 'note' }, h('b', { text: 'Вход в Google не выполнен' }), h('div', { text: 'Без входа синхронизация не работает. Войдите командой `gdsync login` (в интерфейсе вход появится в разделе «Настройки»).' })));
  if (state === 'needs_reauth') banners.push(h('div', { class: 'note err', role: 'alert' }, h('b', { text: 'Доступ к Google закрыт' }), h('div', { text: 'Нужно войти заново: gdsync login.' })));
  const lastErr = st.last_pass && st.last_pass.result && st.last_pass.result.ok === false ? st.last_pass.result.error : null;
  if (lastErr && state !== 'needs_reauth') banners.push(h('div', { class: 'note err', role: 'alert' }, h('b', { text: 'Ошибка прохода' }), h('div', { text: lastErr })));
  for (const l of st.links_list) if (l.last && l.last.guard) banners.push(h('div', { class: 'note warn', role: 'note' }, h('b', { text: `Остановлено защитой: ${l.drive_path}` }), h('div', { text: l.last.guard })));

  const folders = st.links_list.length
    ? h('div', { class: 'rows' }, st.links_list.slice(0, 6).map((l) => {
        const [cls, label] = linkState(l);
        return h('div', { class: 'row' },
          h('div', { class: 'tile' }, icon('folder', 22)),
          h('div', { class: 'grow' }, h('div', { class: 't', text: l.drive_path }), h('div', { class: 's', text: l.local_dir + (l.excluded.length ? ` · исключено: ${l.excluded.length}` : '') })),
          h('div', { class: 'size', text: bytes(l.size) }),
          h('span', { class: 'chip ' + cls, text: label }));
      }))
    : h('div', { class: 'empty' }, 'Папки ещё не добавлены. ', h('a', { href: '#/folders', text: 'Добавить папку' }));

  const rowsLog = S.log.slice(0, 6);
  const cols = 'grid-template-columns: 1.1fr 2.6fr 1fr .9fr';
  const journal = rowsLog.length
    ? h('div', { class: 'table' }, h('div', { class: 'in' },
        h('div', { class: 'tr h', style: cols }, h('div', { text: 'Папка' }), h('div', { text: 'Событие' }), h('div', { text: 'Когда' }), h('div', { text: 'Статус' })),
        rowsLog.map((e, i) => h('div', { class: 'tr' + (i === rowsLog.length - 1 ? ' last' : ''), style: cols },
          h('div', { class: 'b', text: e.link || '—' }), h('div', { text: eventText(e) }), h('div', { class: 'muted', text: when(e.ts) }), levelCell(e.level)))))
    : h('div', { class: 'empty', text: 'Событий пока нет.' });

  const main = h('main', { class: 'main' },
    h('div', { class: 'head' },
      h('div', null, h('h1', { text: 'Состояние' }), h('div', { class: 'sub', text: sub })),
      h('div', { class: 'actions' },
        h('button', { class: 'btn', type: 'button', onclick: () => doPause(st.paused) }, icon(st.paused ? 'play' : 'pause', 18), st.paused ? 'Продолжить' : 'Пауза'),
        h('button', { class: 'btn primary', type: 'button', disabled: st.paused || p.active || !acc.signed_in, onclick: doSync }, icon('sync', 18), 'Синхронизировать сейчас'))),
    banners,
    h('div', { class: 'cards' },
      h('div', { class: 'stat' }, h('div', { class: 'l', text: 'Папок' }), h('div', { class: 'v', text: nf.format(t.links) })),
      h('div', { class: 'stat' }, h('div', { class: 'l', text: 'Элементов' }), h('div', { class: 'v', text: nf.format(t.items) })),
      h('div', { class: 'stat' }, h('div', { class: 'l', text: 'На диске' }), h('div', { class: 'v', text: bytes(t.size) }))),
    h('section', { class: 'rows' }, h('div', { class: 'section-head' }, h('h2', { text: 'Папки' }), h('a', { class: 'more', href: '#/folders', text: 'Все папки' })), folders),
    h('section', { class: 'rows' }, h('div', { class: 'section-head' }, h('h2', { text: 'Последние изменения' }), h('a', { class: 'more', href: '#/journal', text: 'Весь журнал' })), journal));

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
  const feed = S.log.slice(0, 4).map((e) => h('div', { class: 'it' },
    h('div', { class: 'tile solid' }, icon(EVENT_ICON[e.kind] || 'file', 20)),
    h('div', { class: 'm' }, h('div', { class: 'a', text: eventText(e) }), h('div', { class: 'b', text: `${e.link || ''} · ${when(e.ts)}` }))));
  parts.push(h('section', { class: 'feed' }, h('div', { class: 'section-head' }, h('h3', { text: 'Лента' }), h('a', { class: 'more', href: '#/journal', text: 'Все' })), feed.length ? feed : h('div', { class: 'muted', text: 'Пока пусто.' })));
  const big2 = [...st.links_list].sort((a, b) => b.size - a.size).slice(0, 2);
  if (big2.length) parts.push(h('section', { class: 'feed' }, h('h3', { style: 'font-size:18px;font-weight:800', text: 'Крупнейшие папки' }),
    h('div', { class: 'tiles' }, big2.map((l, i) => h('div', { class: i ? 'g' : 'y' }, h('div', { style: 'font-weight:800;font-size:15px;overflow-wrap:anywhere', text: l.drive_path }), h('div', { style: 'font-size:13px', text: `${bytes(l.size)} · ${nf.format(l.items)} эл.` }))))));
  return [main, h('aside', { class: 'side' }, parts)];
}

function pageSoon(title) {
  return [h('main', { class: 'main' }, h('div', { class: 'head' }, h('div', null, h('h1', { text: title }), h('div', { class: 'sub', text: 'Этот раздел готовится.' })))), null];
}

const PAGES = { status: pageStatus, folders: () => pageSoon('Папки'), journal: () => pageSoon('Журнал'), settings: () => pageSoon('Настройки') };

/* ---------- отрисовка и опрос ---------- */
function render(force) {
  const page = route();
  if (S.auth) {
    app.replaceChildren(h('div', { class: 'wrap' }, h('div', { class: 'card', style: 'max-width:34rem;margin:4rem auto' },
      h('h1', { style: 'font-size:26px', text: 'Нужен доступ' }),
      h('div', { text: 'Откройте интерфейс по ссылке с токеном: выполните на этом компьютере' }),
      h('pre', { style: 'background:var(--chip);padding:12px;border-radius:12px;margin:0', text: 'gdsync ui' }))));
    return;
  }
  if (!S.st) { app.replaceChildren(h('div', { class: 'wrap' }, h('div', { class: 'empty', text: S.offline ? 'Нет связи с демоном. Запущен ли он? (gdsync status)' : 'Загрузка…' }))); return; }
  const key = page + '|' + getTheme() + '|' + JSON.stringify({ ...S.st, uptime_s: 0, next_poll_in_s: 0 }) + JSON.stringify(S.log.slice(0, 8)) + S.offline;
  if (!force && key === S.lastKey) { tickCountdown(); return; }
  S.lastKey = key;
  const [main, side] = PAGES[page]();
  const root = shell(page, main, side);
  if (S.offline) root.querySelector('.main')?.prepend(h('div', { class: 'note err', role: 'alert' }, h('b', { text: 'Нет связи с демоном' }), h('div', { text: 'Данные могут быть устаревшими.' })));
  app.replaceChildren(root);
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
