/* ---------- экран «Папки» ---------- */
const F = { acc: -1, rootFiles: null, nodes: new Map(), kids: new Map(), files: new Map(), fileLimit: new Map(), open: new Set(), pending: new Map(), root: '', disk: null, err: null, loaded: false, busy: false, rootEdit: false };
const parentOf = (p) => (p.includes('/') ? p.slice(0, p.lastIndexOf('/')) : '');
async function loadKids(path) {
  try {
    const r = await api('GET', '/api/tree?files=1&account=' + F.acc + '&path=' + encodeURIComponent(path));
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
    if (inherited(path) !== null) continue; // decided by an ancestor: the parent's action covers it
    if (p.want) { if (n.state === 'none') ops.add.push({ n, p }); else if (n.state === 'excluded' && n.exclusion_root) ops.include.push({ n, p }); }
    else if (n.link_root) ops.remove.push({ n, p });
    else if (n.state === 'synced' || n.state === 'partial') ops.exclude.push({ n, p });
  }
  return ops;
}
function nodeChip(n) {
  const p = F.pending.get(n.path);
  if (p) {
    if (p.want && n.state === 'none') return h('span', { class: 'chip info', text: t('Будет добавлена') });
    if (p.want) return h('span', { class: 'chip info', text: t('Будет включена') });
    return h('span', { class: 'chip info', text: n.link_root ? t('Будет убрана') : t('Будет исключена') });
  }
  const i = inherited(n.path);
  if (i === true) return h('span', { class: 'chip info', text: t('Войдёт в добавляемую') });
  if (i === false) return h('span', { class: 'chip', text: t('Уйдёт вместе с папкой') });
  switch (n.state) {
    case 'synced': return h('span', { class: 'chip ok', text: t('Синхронизировано') });
    case 'partial': return n.contains_links ? h('span', { class: 'chip warn', text: n.picked ? t('Отмечено файлов: {picked}', { picked: n.picked }) : t('Есть связи внутри') }) : h('span', { class: 'chip warn', text: t('Часть: исключено {excluded_count}', { excluded_count: n.excluded_count }) });
    case 'excluded': return n.exclusion_root ? h('span', { class: 'chip', text: t('Исключена') }) : h('span', { class: 'muted', style: 'font-size:13px', text: t('Исключена выше') });
    default: return h('span', { class: 'muted', style: 'font-size:13px', text: t('Не синхронизируется') });
  }
}
/* файлы папки: галочка отмечает файл для синхронизации или снимает отметку. В подключённой папке снятая галочка
   исключает файл; в неподключённой первая отметка создаёт связь «только отмеченные файлы» этой папки (без подпапок) */
async function toggleFile(n, on) {
  try {
    await api('POST', '/api/files/select', { drive_path: n.path, on, account: F.acc });
    toast(on ? t('Файл «{name}» синхронизируется', { name: n.name }) : t('Файл «{name}» больше не синхронизируется: на компьютере и в Drive он остаётся как есть', { name: n.name }));
    await reloadTree(); poll(true);
  } catch (e) { toast(e.message, true); }
  redrawFolders();
}
async function selectAllFiles(path, on) {
  try {
    const r = await api('POST', '/api/files/select-all', { folder: path, on, account: F.acc });
    toast(on ? t('Отмечено файлов: {picked}. Файлы, которые появятся в папке позже, отмечайте отдельно.', { picked: r.picked }) : t('Отметки сняты: файлы на компьютере и в Drive остались как есть'));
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
        h('span', { class: 'muted', style: 'font-size:13px', text: t('Файлов: {v}, отмечено {v2}', { v: nf.format(all.length), v2: nf.format(picked) }) }),
        h('button', { class: 'linkbtn', type: 'button', disabled: F.busy, onclick: () => selectAllFiles(path, true), text: t('Отметить все') }),
        picked ? h('button', { class: 'linkbtn', type: 'button', disabled: F.busy, onclick: () => selectAllFiles(path, false), text: t('Снять все') }) : null)));
  }
  all.slice(0, lim).forEach((n) => {
    const dis = F.busy || (n.state === 'excluded' && !n.exclusion_root);
    const cb = h('input', { type: 'checkbox', disabled: dis, 'aria-label': t('Синхронизировать файл {name}', { name: n.name }), onchange: (e) => toggleFile(n, e.target.checked) });
    cb.checked = n.state === 'synced';
    out.push(h('div', { class: 'tr sub filerow', style: pad },
      h('div', { class: 'cell-name' }, h('span', { class: 'chev-sp' }),
        h('label', { class: dis ? 'dis' : '' }, cb, h('span', { class: 'nm', style: 'min-width:0;font-weight:500', text: n.name }))),
      h('div', { class: 'num', text: '' }), h('div', { class: 'num', text: bytes(n.size) }),
      h('div', null, n.state === 'excluded' ? h('span', { class: 'chip', text: n.exclusion_root ? t('Исключён') : t('Исключён выше') }) : n.state === 'none' ? h('span', { class: 'muted', style: 'font-size:13px', text: t('не синхронизируется') }) : null)));
  });
  if (all.length > lim) out.push(h('div', { class: 'tr', style: pad }, h('button', { class: 'linkbtn', type: 'button', onclick: () => { F.fileLimit.set(path, lim + 200); redrawFolders(); }, text: t('Показать ещё файлы ({v})', { v: all.length - lim }) })));
}
function treeRows(path, depth, out) {
  const kids = F.kids.get(path);
  if (!kids) { out.push(h('div', { class: 'tr last', style: `padding-left:${8 + depth * 24}px` }, h('span', { class: 'muted', text: t('Загрузка…') }))); return; }
  kids.forEach((cp) => {
    const n = F.nodes.get(cp), open = F.open.has(cp), dis = isDisabled(n);
    const cb = h('input', { type: 'checkbox', disabled: dis, 'aria-label': t('Синхронизировать {name}', { name: n.name }), onchange: () => toggle(n) });
    cb.checked = curChecked(n);
    cb.indeterminate = !F.pending.has(cp) && n.state === 'partial' && inherited(cp) === null;
    const chev = (n.has_children || n.has_files)
      ? h('button', { class: 'chev', type: 'button', 'aria-expanded': String(open), 'aria-label': t(open ? T('Свернуть {name}') : T('Развернуть {name}'), { name: n.name }), onclick: () => toggleOpen(cp) }, icon('chev', 16))
      : h('span', { class: 'chev-sp' });
    const outside = n.local && F.root && !(n.local === F.root || n.local.startsWith(F.root + '/'));
    out.push(h('div', { class: 'tr' + (depth ? ' sub' : ''), style: `padding-left:${8 + depth * 24}px` },
      h('div', { class: 'cell-name' }, chev,
        h('label', { class: dis ? 'dis' : '' }, cb, h('span', { style: 'min-width:0' }, h('span', { class: 'nm', style: 'display:block', text: n.name }),
          n.local ? h('span', { class: 'loc', style: 'display:block', title: n.local, text: n.local + (outside ? t(' · вне корня') : '') }) : null))),
      h('div', { class: 'num', text: nf.format(n.files) }),
      h('div', { class: 'num' + (n.size >= 5 * 2 ** 30 ? ' huge' : ''), text: bytes(n.size) }),
      h('div', null, nodeChip(n))));
    if (open) { treeRows(cp, depth + 1, out); fileRows(cp, depth + 1, out); }
  });
  if (!kids.length && !(F.files.get(path) || []).length) out.push(h('div', { class: 'tr last', style: `padding-left:${8 + depth * 24}px` }, h('span', { class: 'muted', text: t('Папок нет') })));
}
async function saveRoot(v) {
  try { const r = await api('POST', '/api/settings', { key: 'root', value: v, account: F.acc }); F.root = r.value; F.rootEdit = false; toast(t('Корневая папка сохранена')); reloadTree(); } catch (e) { toast(e.message, true); }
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
  for (const { n } of ops.remove) await run(t('убрана {path}', { path: n.path }), () => api('POST', '/api/links/remove', { drive_path: n.path, account: F.acc }));
  for (const { n } of ops.exclude) await run(t('исключена {path}', { path: n.path }), () => api('POST', '/api/exclude', { drive_path: n.path, account: F.acc }));
  for (const { n, p } of ops.add) await run(t('добавлена {path}', { path: n.path }), () => api('POST', '/api/links', { drive_path: n.path, local_dir: p.mode === 'custom' ? p.local.trim() : '', account: F.acc }));
  for (const { n } of ops.include) await run(t('включена {path}', { path: n.path }), () => api('POST', '/api/include', { drive_path: n.path, account: F.acc }));
  F.pending.clear(); F.busy = false;
  toast(bad.length ? t('Не всё получилось: {v}', { v: bad[0] }) : t('Готово: {length} {v}', { length: done.length, v: plural(done.length, [T('изменение'), T('изменения'), T('изменений')]) }), bad.length > 0);
  await reloadTree();
  poll(true);
}
function foldersSide() {
  const ops = classify(), total = ops.add.reduce((s, { n }) => s + n.size, 0) + ops.include.reduce((s, { n }) => s + n.size, 0);
  const any = ops.remove.length + ops.exclude.length + ops.add.length + ops.include.length;
  const parts = [h('h2', { text: t('Изменения') })];
  if (!any) {
    parts.push(h('div', { class: 'card' }, h('div', { class: 'eyebrow', text: t('Как это работает') }),
      h('div', { class: 'muted', style: 'line-height:1.5', text: t('Отметьте папки Drive, которые нужно держать на этом компьютере, и нажмите «Применить». Подпапки внутри синхронизируемой папки можно исключить: снимите с них галочку.') })));
    parts.push(h('div', { class: 'note info' }, h('b', { text: t('Снятие галочки безопасно') }), h('div', { text: t('Файлы на диске и в Drive остаются как есть, папка просто перестаёт синхронизироваться. Вернуть её можно в любой момент.') })));
    return h('aside', { class: 'side' }, parts);
  }
  const lines = [];
  ops.add.forEach(({ n }) => lines.push(['up', t('Добавить «{path}»', { path: n.path }), t('{v} файлов, {v2}', { v: nf.format(n.files), v2: bytes(n.size) })]));
  ops.include.forEach(({ n }) => lines.push(['up', t('Включить «{path}»', { path: n.path }), bytes(n.size)]));
  ops.exclude.forEach(({ n }) => lines.push(['trash', t('Исключить «{path}»', { path: n.path }), t('файлы останутся как есть')]));
  ops.remove.forEach(({ n }) => lines.push(['trash', t('Убрать «{path}»', { path: n.path }), t('файлы останутся как есть')]));
  parts.push(h('div', { class: 'card' }, h('div', { class: 'eyebrow', text: t('После «Применить»') }),
    h('div', { class: 'ops' }, lines.map(([ic, a, b]) => h('div', { class: 'op' }, icon(ic, 18), h('div', null, h('b', { text: a }), h('div', { class: 'muted', style: 'font-size:12px', text: b }))))),
    total ? h('div', { class: 'kv' }, h('span', { text: t('Будет скачано') }), h('b', { text: bytes(total) })) : null,
    F.disk != null ? h('div', { class: 'kv' }, h('span', { text: t('Свободно на диске') }), h('b', { text: bytes(F.disk) })) : null,
    h('button', { class: 'btn primary', id: 'apply', type: 'button', disabled: F.busy || !addsReady(), onclick: applyChanges, text: F.busy ? t('Применяю…') : t('Применить') }),
    h('button', { class: 'btn', type: 'button', disabled: F.busy, onclick: () => { F.pending.clear(); redrawFolders(); }, text: t('Отменить') })));
  if (F.disk != null && total > F.disk) parts.push(h('div', { class: 'note err', role: 'alert' }, h('b', { text: t('Не хватит места') }), h('div', { text: t('Свободного места меньше, чем нужно для загрузки.') })));
  else if (total >= 2 ** 30) parts.push(h('div', { class: 'note warn' }, h('b', { text: t('Большая загрузка') }), h('div', { text: t('Первая загрузка займёт заметное время. Подпапки, которые не нужны на этом компьютере, можно исключить заранее: снимите с них галочки.') })));
  ops.add.forEach(({ n, p }) => {
    const rootPath = F.root ? `${F.root}/${n.path}` : '';
    const inp = h('input', { class: 'input', type: 'text', 'aria-label': t('Папка на диске для {name}', { name: n.name }), placeholder: t('/mnt/data/папка'), value: p.local, disabled: p.mode !== 'custom', oninput: (e) => { p.local = e.target.value; refreshApply(); } });
    parts.push(h('div', { class: 'card' }, h('div', { class: 'eyebrow', text: t('Куда сохранить «{name}»', { name: n.name }) }),
      h('label', { class: 'opt' }, h('input', { type: 'radio', name: 'where-' + n.path, checked: p.mode === 'root', onchange: () => { p.mode = 'root'; redrawFolders(); } }),
        h('span', null, h('b', { text: t('В корневую папку') }), h('small', { text: rootPath || t('корневая папка не задана: задайте её вверху или выберите свою') }))),
      h('label', { class: 'opt' }, h('input', { type: 'radio', name: 'where-' + n.path, checked: p.mode === 'custom', onchange: () => { p.mode = 'custom'; redrawFolders(); } }),
        h('span', null, h('b', { text: t('В другую папку на диске') }), h('small', { text: t('любая, вне корня; путь начинается с /') }))),
      h('div', { class: 'pathrow' }, inp, h('button', { class: 'btn sm', type: 'button', onclick: async () => { const v = await pickDir(p.local || F.root, t('Куда сохранить «{name}»', { name: n.name })); if (v) { p.mode = 'custom'; p.local = v; redrawFolders(); } }, text: t('Выбрать…') })),
      h('div', { class: 'muted', style: 'font-size:12px;line-height:1.5', text: t('Папка не должна лежать внутри другой синхронизируемой. Если в ней уже есть такие же файлы, они принимаются без скачивания.') })));
  });
  return h('aside', { class: 'side' }, parts);
}
async function toggleRootFiles(on) {
  try {
    await api('POST', '/api/rootfiles', { enabled: on, account: F.acc });
    toast(on ? t('Файлы корня диска синхронизируются') : t('Синхронизация файлов корня выключена'));
    await reloadTree(); poll(true);
  } catch (e) { toast(e.message, true); }
  redrawFolders();
}
async function toggleRootFile(f, on) {
  try {
    await api('POST', on ? '/api/include' : '/api/exclude', { drive_path: f.path, account: F.acc });
    toast(on ? t('Файл «{name}» снова синхронизируется', { name: f.name }) : t('Файл «{name}» исключён: на компьютере и в Drive он остаётся как есть', { name: f.name }));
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
      h('div', { class: 'grow' }, h('b', { text: t('Файлы из корня диска') }),
        h('div', { class: 'muted', style: 'font-size:13px;line-height:1.5', text: noRoot && !rf.enabled
          ? t('Сначала задайте корневую папку (вверху справа): файлы корня будут лежать в ней.')
          : t('Файлы, которые лежат прямо в корне {cloud}, вне папок: {v} шт., {v2}. На компьютере они появятся прямо в {v3}, подпапки корня эта галочка не трогает.', { cloud: (PROV[(acctById(F.acc) || {}).provider] || PROV.google)[0], v: nf.format(rf.count), v2: bytes(rf.size), v3: rf.local_dir || F.root }) + (off ? t(' Исключено файлов: {off}.', { off: off }) : '') }))),
    rf.enabled && files.length ? h('button', { class: 'linkbtn', type: 'button', style: 'margin:0 0 4px 52px', onclick: () => { F.rfOpen = !F.rfOpen; redrawFolders(); }, text: F.rfOpen ? t('Скрыть список файлов') : t('Выбрать файлы…') }) : null,
    list);
}
/* вкладка аккаунта: из адреса (#/folders?account=N), иначе прежняя; при одном аккаунте он и открыт, при нескольких «Все» */
function hashAcc() {
  const m = /[?&]account=(\d+)/.exec(location.hash);
  return m ? +m[1] : null;
}
function chooseAcc() {
  const accs = accounts(), want = hashAcc();
  if (want != null && (want === 0 || acctById(want))) return want;
  if (accs.length === 1) return accs[0].id;
  if (F.acc === 0 || acctById(F.acc)) return F.acc;
  return accs.length ? 0 : -1;
}
function resetFolders(acc) {
  clearTimeout(F.retry);
  Object.assign(F, { acc, rootFiles: null, nodes: new Map(), kids: new Map(), files: new Map(), fileLimit: new Map(), open: new Set(), pending: new Map(), err: null, loaded: false, rootEdit: false });
}
function acctTabs() {
  const accs = accounts();
  if (accs.length < 2) return null;
  const tab = (id, text) => h('button', { class: 'pill', type: 'button', 'aria-pressed': String(F.acc === id), onclick: () => { location.hash = '#/folders?account=' + id; }, text });
  return h('div', { class: 'acct-tabs', role: 'group', 'aria-label': t('Облака') }, tab(0, t('Все')), accs.map((a) => tab(a.id, acctName(a))));
}
/* вкладка «Все»: связи всех облаков одним списком */
function allLinksCard() {
  const links = (S.st && S.st.links_list) || [];
  const rows = links.map((l) => {
    const [cls, label] = linkState(l), a = acctById(l.account);
    return h('a', { class: 'row', href: '#/folders?account=' + l.account, style: 'color:inherit;text-decoration:none' },
      h('div', { class: 'tile' }, a ? cloudMark(a.provider) : icon('folder', 22)),
      h('div', { class: 'grow' }, h('div', { class: 't', text: l.drive_path === '/' ? t('Файлы корня Drive') : l.drive_path }), h('div', { class: 's', text: (a ? acctName(a) + ' · ' : '') + l.local_dir })),
      h('div', { class: 'size', text: bytes(l.size) }), h('span', { class: 'chip ' + cls, text: label }));
  });
  return h('div', { class: 'card' }, rows.length ? h('div', { class: 'rows' }, rows) : h('div', { class: 'empty', text: t('Папки ещё не добавлены. Откройте вкладку облака и отметьте папки.') }));
}
function pageFolders() {
  const want = chooseAcc();
  if (want !== F.acc) resetFolders(want);
  if (F.acc < 0) {
    return [h('main', { class: 'main' }, h('div', { class: 'head' }, h('div', null, h('h1', { text: t('Папки') }))),
      h('div', { class: 'empty' }, t('Сначала подключите облако. '), h('a', { href: '#/connect', text: t('Добавить облако') }))), null];
  }
  if (F.acc === 0) {
    return [h('main', { class: 'main' }, h('div', { class: 'head' }, h('div', null, h('h1', { text: t('Папки') }), h('div', { class: 'sub', text: t('Связи всех облаков. Выберите вкладку облака, чтобы отметить папки.') }))), acctTabs(), allLinksCard()), null];
  }
  if (!F.loaded) { F.loaded = true; loadKids('').then(redrawFolders); }
  const rows = [];
  if (F.kids.has('')) treeRows('', 0, rows);
  const root = F.rootEdit
    ? (() => { const i = h('input', { class: 'input', type: 'text', value: F.root, 'aria-label': t('Корневая папка'), placeholder: '/home/user/GoogleDrive' }); return h('div', { class: 'rootbar' }, h('span', { class: 'k', text: t('Корень') }), i, h('button', { class: 'btn sm', type: 'button', onclick: async () => { const v = await pickDir(i.value || F.root, t('Корневая папка')); if (v) i.value = v; }, text: t('Выбрать…') }), h('button', { class: 'btn sm primary', type: 'button', onclick: () => saveRoot(i.value.trim()), text: t('Сохранить') }), h('button', { class: 'btn sm', type: 'button', onclick: () => { F.rootEdit = false; redrawFolders(); }, text: t('Отмена') })); })()
    : h('div', { class: 'rootbar' }, h('span', { class: 'k', text: t('Корень') }), h('span', { class: 'v', text: F.root || t('не задан') }), h('button', { class: 'linkbtn', type: 'button', onclick: () => { F.rootEdit = true; redrawFolders(); }, text: F.root ? t('Изменить') : t('Задать') }));
  const main = h('main', { class: 'main' },
    h('div', { class: 'head' }, h('div', null, h('h1', { text: t('Папки') }), h('div', { class: 'sub', text: t('Отметьте папки облака, которые нужно держать на этом компьютере.') })), root),
    acctTabs(),
    F.err ? h('div', { class: 'note err', role: 'alert' }, h('b', { text: t('Не удалось загрузить дерево') }), h('div', { text: F.err })) : null,
    rootFilesCard(),
    h('div', { class: 'card', style: 'padding:8px 8px 12px' }, h('div', { class: 'table tree' }, h('div', { style: 'min-width:620px' },
      h('div', { class: 'tr h', style: 'padding-left:8px' }, h('div', { text: t('Папка облака') }), h('div', { class: 'num', text: t('Файлов') }), h('div', { class: 'num', text: t('Размер') }), h('div', { text: t('Состояние') })),
      rows.length ? rows : h('div', { class: 'tr last' }, h('span', { class: 'muted', text: F.err ? '' : t('Загрузка…') }))))));
  return [main, foldersSide()];
}
