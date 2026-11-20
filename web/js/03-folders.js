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
