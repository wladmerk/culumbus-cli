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

