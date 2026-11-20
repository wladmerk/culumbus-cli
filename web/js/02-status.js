/* ---------- состояние страницы ---------- */
const S = { st: null, log: [], logAt: 0, passes: -1, offline: false, auth: false, nextAt: 0, lastKey: '' };

const NAV = [
  ['status', T('Состояние'), 'status'],
  ['folders', T('Папки'), 'folder'],
  ['journal', T('Журнал'), 'list'],
  ['settings', T('Настройки'), 'gear'],
  ['help', T('Справка'), 'help'],
];
const route = () => { const r = location.hash.replace(/^#\/?/, '').split('?')[0]; return r === 'connect' || NAV.some((n) => n[0] === r) ? r : 'status'; };

/* ---------- каркас ---------- */
function cloudsBlock(initials, email, acc) {
  const accs = accounts();
  if (!accs.length) {
    return h('div', { class: 'account' },
      h('div', { class: 'who' }, h('div', { class: 'avatar', text: initials }), h('div', { class: 'name', text: acc && acc.signed_in ? 'Google Drive' : t('Нет входа') })),
      h('div', { class: 'mail', text: email || (acc && acc.signed_in ? t('Вход выполнен') : t('Вход в Google не выполнен')) }));
  }
  return h('div', { class: 'clouds' }, h('div', { class: 'cl-h', text: t('Облака') }),
    accs.map((a) => h('a', { class: 'cl-item', href: '#/folders?account=' + a.id, title: acctName(a) },
      cloudMark(a.provider), h('span', { class: 'cl-name', text: a.label || a.email }),
      h('span', { class: 'dot ' + acctState(a), role: 'img', 'aria-label': acctStateText(a), title: acctStateText(a) }))),
    h('a', { class: 'cl-add', href: '#/connect' }, icon('plus', 16), t('Добавить облако')));
}

function shell(page, main, side) {
  const st = S.st, acc = st && st.account;
  const email = acc && acc.email && acc.email.includes('@') ? acc.email : '';
  const initials = email ? email.slice(0, 2).toUpperCase() : acc && acc.signed_in ? 'G' : '—';
  const nav = h('nav', { class: 'nav', 'aria-label': t('Разделы') },
    h('div', { class: 'brand' }, h('img', { class: 'logo', src: LOGO, alt: '' }), h('div', null, h('div', { text: 'Culumbus' }), st && st.version ? h('div', { class: 'ver', text: t('версия ') + st.version }) : null)),
    h('div', { class: 'menu' }, NAV.map(([id, title, ic]) => h('a', { href: '#/' + id, 'aria-current': id === page || (page === 'connect' && id === 'settings') ? 'page' : null }, icon(ic), t(title)))),
    h('div', { class: 'navfoot' }, cloudsBlock(initials, email, acc)));
  return h('div', { class: 'wrap' }, h('div', { class: 'shell' + (side ? '' : ' noside') }, nav, main, side));
}

/* ---------- экран «Состояние» ---------- */
function linkState(l) {
  const st = S.st, p = st.progress;
  if (p.active && p.link === l.drive_path) return ['info', t('Идёт: {done}/{v}', { done: p.done, v: p.total || '…' })];
  if (st.paused) return ['', t('Пауза')];
  const r = l.last;
  if (!r) return ['', t('Ожидание')];
  if (r.error) return ['err', t('Ошибка')];
  if (r.guard) return ['warn', t('Остановлено защитой')];
  if (r.errors && r.errors.length) return ['err', t('Есть ошибки')];
  return ['ok', t('Синхронизировано')];
}
const KIND_LABEL = { download: T('Скачано'), upload: T('Загружено'), trash_cloud: T('Убрано в корзину Drive'), trash_local: T('Убрано в корзину'), rename: T('Переименовано'), conflict: T('Конфликты'), conflict_copy: T('Сохранены копии'), adopt: T('Принято без пересылки') };
const EVENT_ICON = { download: 'down', upload: 'up', trash_cloud: 'trash', trash_local: 'trash', rename: 'swap', conflict: 'alert', conflict_copy: 'file', adopt: 'status', guard: 'alert', error: 'alert' };
const linkName = (l) => (l === '/' ? t('Файлы корня Drive') : l || '—');
function eventText(e) {
  const d = e.detail ? ` (${e.detail})` : '';
  const p = e.path || '';
  const more = !p && /^and (\d+) more/.exec(e.detail || '');
  if (more) return t('{v}: и ещё {v2} таких же за этот проход', { v: KIND_LABEL[e.kind] ? t(KIND_LABEL[e.kind]) : e.kind, v2: nf.format(+more[1]) });
  switch (e.kind) {
    case 'download': return p ? t('Скачано: {p}{d}', { p: p, d: d }) : t('Скачано: {detail}', { detail: e.detail });
    case 'upload': return p ? t('Загружено: {p}{d}', { p: p, d: d }) : t('Загружено: {detail}', { detail: e.detail });
    case 'trash_cloud': return t('Убрано в корзину Drive: {p}', { p: p });
    case 'trash_local': return t('Убрано в корзину: {p}', { p: p });
    case 'rename': return t('Переименовано: {detail}', { detail: e.detail });
    case 'conflict': return t('Конфликт: {p}. {detail}', { p: p, detail: e.detail });
    case 'conflict_copy': return t('Сохранена копия: {p}', { p: p });
    case 'adopt': return p ? t('Принято без пересылки: {p}', { p: p }) : t('Принято без пересылки: {detail}', { detail: e.detail });
    case 'guard': return t('Остановлено защитой: {detail}', { detail: e.detail });
    case 'error': return t('Ошибка{v}{v2}', { v: p ? ': ' + p : '', v2: e.detail ? ' (' + e.detail + ')' : '' });
    default: return `${e.kind}: ${p}`;
  }
}
const levelCell = (lv) => lv === 'error' ? h('span', { class: 'err-t', text: t('Ошибка') }) : lv === 'warn' ? h('span', { class: 'warn-t', text: t('Внимание') }) : h('span', { class: 'ok-t', text: t('Готово') });

async function doPause(paused) {
  try { await api('POST', paused ? '/api/resume' : '/api/pause'); toast(paused ? t('Синхронизация возобновлена') : t('Синхронизация приостановлена')); poll(true); } catch (e) { toast(e.message, true); }
}
async function doSync() {
  try { await api('POST', '/api/sync', {}); toast(t('Проверка запущена')); poll(true); } catch (e) { toast(e.message, true); }
}

function pageStatus() {
  const st = S.st, p = st.progress, tot = st.totals, acc = st.account;
  const state = st.state;

  const banners = [];
  if (!acc.signed_in) banners.push(h('div', { class: 'note info', role: 'note' }, h('b', { text: t('Вход в Google не выполнен') }), h('div', null, t('Без входа синхронизация не работает. '), h('a', { href: '#/connect', text: t('Подключить Google') }), '.')));
  if (st.crash) banners.push(h('div', { class: 'note err', role: 'alert' }, h('b', { text: t('Программа аварийно остановила проход') }),
    h('div', { text: t('{v} (версия {version}): {message}. Демон продолжает работать. Отчёт поможет это исправить.', { v: when(st.crash.ts), version: st.crash.version, message: st.crash.message }) }),
    h('div', { style: 'display:flex;gap:8px;margin-top:8px' },
      h('button', { class: 'btn sm primary', type: 'button', onclick: () => reportDialog(t('Авария: ') + st.crash.message), text: t('Сообщить о проблеме') }),
      h('button', { class: 'btn sm', type: 'button', onclick: async () => { try { await api('POST', '/api/crash/dismiss'); poll(true); } catch (e) { toast(e.message, true); } }, text: t('Скрыть') }))));
  if (state === 'needs_reauth') banners.push(h('div', { class: 'note err', role: 'alert' }, h('b', { text: t('Доступ к Google закрыт') }), h('div', null, h('a', { href: '#/connect', text: t('Войти заново') }), '.')));
  const lastErr = st.last_pass && st.last_pass.result && st.last_pass.result.ok === false ? st.last_pass.result.error : null;
  if (lastErr && state !== 'needs_reauth') banners.push(h('div', { class: 'note err', role: 'alert' }, h('b', { text: t('Ошибка прохода') }), h('div', { text: lastErr })));
  if (st.pending_conflicts > 0) banners.push(h('div', { class: 'note warn', role: 'alert' }, h('b', { text: t('Конфликтов ждёт вашего решения: {pending_conflicts}', { pending_conflicts: st.pending_conflicts }) }), h('div', null, t('Файл изменён и на компьютере, и в облаке; пока вы не выберете версию, он не трогается. '), h('a', { href: '#/journal', text: t('Выбрать версию') }), '.')));
  for (const l of st.links_list) if (l.last && l.last.guard) banners.push(h('div', { class: 'note warn', role: 'note' }, h('b', { text: t('Остановлено защитой: {drive_path}', { drive_path: l.drive_path }) }), h('div', { text: l.last.guard })));

  const rfRow = st.root_files && st.root_files.enabled
    ? h('div', { class: 'row' }, h('div', { class: 'tile' }, icon('file', 22)),
        h('div', { class: 'grow' }, h('div', { class: 't', text: t('Файлы корня Drive') }), h('div', { class: 's', text: st.root_files.enabled })),
        h('div', { class: 'size', text: '' }), h('span', { class: 'chip ok', text: t('Включено') }))
    : null;
  const topLinks = st.links_list.filter((l) => !l.drive_path.includes('/')); // только папки из корня Drive, без вложенных
  const nested = st.links_list.length - topLinks.length;
  const folders = (st.links_list.length || rfRow)
    ? h('div', { class: 'rows' }, topLinks.map((l) => {
        const [cls, label] = linkState(l);
        const ac = accounts().length > 1 ? acctById(l.account) : null;
        return h('div', { class: 'row' },
          h('div', { class: 'tile' }, ac ? cloudMark(ac.provider) : icon('folder', 22)),
          h('div', { class: 'grow' }, h('div', { class: 't', text: l.drive_path }), h('div', { class: 's', text: l.local_dir + (l.files_only ? t(' · только отмеченные файлы: {picked}', { picked: l.picked }) : '') + (l.excluded.length ? t(' · исключено: {length}', { length: l.excluded.length }) : '') })),
          h('div', { class: 'size', text: bytes(l.size) }),
          h('span', { class: 'chip ' + cls, text: label }));
      }), rfRow, nested ? h('a', { class: 'muted', style: 'padding:6px 4px;font-size:13px', href: '#/folders', text: t('и ещё вложенных: {nested} (на странице «Папки»)', { nested: nested }) }) : null)
    : h('div', { class: 'empty' }, t('Папки ещё не добавлены. '), h('a', { href: '#/folders', text: t('Добавить папку') }));

  const main = h('main', { class: 'main' },
    h('div', { class: 'head' },
      h('div', null, h('h1', { text: t('Состояние') })),
      h('div', { class: 'actions' },
        h('button', { class: 'btn', type: 'button', onclick: () => doPause(st.paused) }, icon(st.paused ? 'play' : 'pause', 18), st.paused ? t('Продолжить') : t('Пауза')),
        h('button', { class: 'btn primary' + (p.active ? ' busy' : ''), type: 'button', disabled: st.paused || p.active || !acc.signed_in, 'aria-busy': p.active ? 'true' : null, onclick: doSync }, icon('sync', 18), t('Синхронизировать сейчас')))),
    banners,
    h('div', { class: 'cards' },
      h('div', { class: 'stat' }, h('div', { class: 'l', text: t('Папок') }), h('div', { class: 'v', text: nf.format(tot.links) })),
      h('div', { class: 'stat' }, h('div', { class: 'l', text: t('Элементов') }), h('div', { class: 'v', text: nf.format(tot.items) })),
      h('div', { class: 'stat' }, h('div', { class: 'l', text: t('На диске') }), h('div', { class: 'v', text: bytes(tot.size) }))),
    h('section', { class: 'rows' }, h('div', { class: 'section-head' }, h('h2', { text: t('Папки') }), h('a', { class: 'more', href: '#/folders', text: t('Все папки') })), folders));

  /* правая панель */
  const dot = state === 'error' || state === 'needs_reauth' ? 'err' : st.paused ? 'idle' : '';
  const dstate = st.paused ? t('Пауза') : state === 'needs_reauth' ? t('Нужен вход') : state === 'error' ? t('Ошибка, повтор') : p.active ? t('Синхронизирует') : t('Работает');
  const big = st.paused ? t('Приостановлено') : p.active ? t('Идёт синхронизация') : state === 'error' || state === 'needs_reauth' ? t('Есть проблема') : t('Всё синхронизировано');
  const summary = h('div', { class: 'card' },
    h('div', { class: 'kv' }, h('span', { text: t('Демон') }), h('b', null, h('span', { class: 'dot ' + dot }), dstate)),
    h('div', { class: 'big', text: big }),
    h('div', { class: 'kv' }, h('span', { text: t('Следит за') }), h('span', { text: count(st.watching, [T('папкой'), T('папками'), T('папками')]) })),
    h('div', { class: 'kv' }, h('span', { text: t('Проверка Drive каждые') }), h('span', { text: t('{poll_interval} с', { poll_interval: st.poll_interval }) })),
    h('div', { class: 'kv' }, h('span', { text: t('Следующая через') }), h('span', { id: 'countdown', text: st.paused ? '—' : t('{v} с', { v: Math.max(0, Math.round(S.nextAt - Date.now() / 1000)) }) })),
    h('div', { class: 'kv' }, h('span', { text: t('Свободно на диске') }), h('span', { text: bytes(tot.disk_free) })),
    h('div', { class: 'kv' }, h('span', { text: t('Побеждает при конфликте') }), h('span', { text: st.settings.conflict === 'local' ? t('этот компьютер') : t('облако') })));

  const parts = [h('h2', { text: t('Сводка') }), summary];
  const big2 = [...st.links_list].sort((a, b) => b.size - a.size).slice(0, 2);
  if (big2.length) parts.push(h('section', { class: 'feed' }, h('h3', { style: 'font-size:18px;font-weight:800', text: t('Крупнейшие папки') }),
    h('div', { class: 'tiles' }, big2.map((l, i) => h('div', { class: i ? 'g' : 'y' }, h('div', { style: 'font-weight:800;font-size:15px;overflow-wrap:anywhere', text: l.drive_path }), h('div', { style: 'font-size:13px', text: t('{v} · {v2} эл.', { v: bytes(l.size), v2: nf.format(l.items) }) }))))));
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
      h('div', { class: 'eyebrow', text: p.phase === 'listing' ? t('Читаю список Drive') : p.phase === 'scanning' ? t('Сравниваю папки') : t('Идёт синхронизация') }),
      h('div', { style: 'display:flex;align-items:center;gap:16px' },
        h('div', { class: 'ring' }, ring, h('div', { class: 'c', text: p.total ? Math.round(frac * 100) + '%' : '…' })),
        h('div', { style: 'min-width:0' }, h('div', { style: 'font-weight:800;overflow-wrap:anywhere', text: p.link || 'Drive' }), h('div', { class: 'muted', text: p.total ? t('{v} из {v2}', { v: nf.format(p.done), v2: nf.format(p.total) }) : '' }))),
      p.current ? h('div', { class: 'muted', style: 'font-size:13px;overflow-wrap:anywhere', text: p.current }) : null));
  }
  return [main, h('aside', { class: 'side' }, parts)];
}

function pageSoon(title) {
  return [h('main', { class: 'main' }, h('div', { class: 'head' }, h('div', null, h('h1', { text: title }), h('div', { class: 'sub', text: t('Этот раздел готовится.') })))), null];
}

