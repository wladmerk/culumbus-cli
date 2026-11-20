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

