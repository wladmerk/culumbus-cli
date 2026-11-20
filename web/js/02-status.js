/* ---------- состояние страницы ---------- */
const S = { st: null, log: [], logAt: 0, passes: -1, offline: false, auth: false, nextAt: 0, lastKey: '' };

const NAV = [
  ['status', 'Состояние', 'status'],
  ['folders', 'Папки', 'folder'],
  ['journal', 'Журнал', 'list'],
  ['settings', 'Настройки', 'gear'],
  ['help', 'Справка', 'help'],
];
const route = () => { const r = location.hash.replace(/^#\/?/, '').split('?')[0]; return r === 'connect' || NAV.some((n) => n[0] === r) ? r : 'status'; };

/* ---------- каркас ---------- */
function shell(page, main, side) {
  const st = S.st, acc = st && st.account;
  const email = acc && acc.email && acc.email.includes('@') ? acc.email : '';
  const initials = email ? email.slice(0, 2).toUpperCase() : acc && acc.signed_in ? 'G' : '—';
  const nav = h('nav', { class: 'nav', 'aria-label': 'Разделы' },
    h('div', { class: 'brand' }, h('img', { class: 'logo', src: LOGO, alt: '' }), h('div', null, h('div', { text: 'Culumbus' }), st && st.version ? h('div', { class: 'ver', text: 'версия ' + st.version }) : null)),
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

