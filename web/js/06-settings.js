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
  const cur = ST.cfg[key].value, list = opts.some(([v]) => v === cur) ? opts : [...opts, [cur, cur + t(' с')]];
  const id = 'f-' + key;
  const sel = h('select', { class: 'select', id, onchange: (e) => saveSetting(key, e.target.value) }, list.map(([v, t]) => h('option', { value: v, selected: v === cur, text: t })));
  return h('div', { class: 'field' }, h('label', { class: 'lab', for: id, text: label }), sel, hint ? h('div', { class: 'hint', text: hint }) : null);
}
async function ignoreAdd(input) {
  const p = input.value.trim(); if (!p) return;
  try { await api('POST', '/api/ignore', { pattern: p }); toast(t('Правило добавлено')); input.value = ''; await loadSettings(); } catch (e) { toast(e.message, true); }
}
async function ignoreRemove(p) { try { await api('POST', '/api/ignore/remove', { pattern: p }); toast(t('Правило удалено')); await loadSettings(); } catch (e) { toast(e.message, true); } }
async function ignoreCheck(path) {
  ST.check = path;
  try { ST.checkRes = path.trim() ? await api('GET', '/api/ignore/check?path=' + encodeURIComponent(path.trim())) : null; } catch (e) { ST.checkRes = null; toast(e.message, true); }
  redrawPage('settings');
}
/* аккаунты облаков: состояние, повторный вход, выход */
async function cloudLogout(a) {
  if (!window.confirm(t('Выйти из аккаунта «{name}»?\nСвязи и файлы останутся, синхронизация этого аккаунта остановится до нового входа.', { name: acctName(a) }))) return;
  try { await api('POST', '/api/google/logout', { account: a.id }); toast(t('Вы вышли из Google')); poll(true); } catch (e) { toast(e.message, true); }
}
function cloudsCard() {
  const accs = accounts();
  return h('div', { class: 'card' }, h('div', { class: 'eyebrow', text: t('Облака') }),
    accs.length ? accs.map((a) => h('div', { class: 'kv', style: 'align-items:center;gap:8px' },
      h('span', { style: 'display:flex;align-items:center;gap:8px;min-width:0' }, cloudMark(a.provider), h('span', { style: 'overflow:hidden;text-overflow:ellipsis', text: a.label || a.email })),
      h('span', { style: 'display:flex;align-items:center;gap:8px' }, h('span', { class: acctState(a) + '-t', text: acctStateText(a) }),
        a.provider === 'google' ? h('a', { class: 'linkbtn', href: '#/connect', text: acctState(a) === 'ok' ? t('Ключи и вход') : t('Войти заново') }) : null,
        a.signed_in && a.provider === 'google' ? h('button', { class: 'linkbtn', type: 'button', style: 'color:var(--err)', onclick: () => cloudLogout(a), text: t('Выйти') }) : null)))
      : h('div', { class: 'muted', style: 'font-size:13px', text: t('Аккаунтов пока нет.') }),
    h('a', { class: 'btn', href: '#/connect' }, icon('plus', 16), t('Добавить облако')),
    h('div', { class: 'muted', style: 'font-size:13px;margin-top:8px', text: t('Сейчас доступен Google Drive. Dropbox и OneDrive появятся позже.') }));
}
function pageSettings() {
  if (!ST.loaded) {
    loadSettings();
    return [h('main', { class: 'main' }, h('div', { class: 'head' }, h('div', null, h('h1', { text: t('Настройки') }), h('div', { class: 'sub', text: t('Загрузка…') })))), h('aside', { class: 'side' })];
  }
  const st = S.st, linksN = st ? st.totals.links : 0, ign = ST.ign;
  const fmt = ST.cfg['docs-format'].value;
  const choice = (v, title, sub) => h('label', { class: 'choice' + (fmt === v ? ' on' : ''), style: linksN ? 'opacity:.7;cursor:default' : '' },
    h('div', { style: 'display:flex;gap:10px;align-items:flex-start' }, h('input', { type: 'radio', name: 'fmt', checked: fmt === v, disabled: linksN > 0, onchange: () => saveSetting('docs-format', v) }),
      h('span', null, h('b', { text: title }), h('br'), h('span', { class: 'muted', style: 'font-size:12px', text: sub }))));
  const defs = ST.allDefaults ? ign.defaults : ign.defaults.slice(0, 9);
  const ruleIn = h('input', { class: 'input', type: 'text', id: 'rule-in', placeholder: '*.log', 'aria-label': t('Новое правило'), onkeydown: (e) => { if (e.key === 'Enter') ignoreAdd(e.target); } });
  const chkIn = h('input', { class: 'input', type: 'text', id: 'chk-in', value: ST.check, placeholder: 'docs/.~lock.report.docx#', 'aria-label': t('Путь для проверки'), onkeydown: (e) => { if (e.key === 'Enter') ignoreCheck(e.target.value); } });
  const res = ST.checkRes && (ST.checkRes.ignored
    ? h('div', { class: 'note warn', role: 'status' }, h('b', { text: t('Игнорируется правилом {rule}', { rule: ST.checkRes.rule }) }))
    : h('div', { class: 'note info', role: 'status' }, h('b', { text: t('Не игнорируется') })));
  const main = h('main', { class: 'main' },
    h('div', { class: 'head' }, h('div', null, h('h1', { text: t('Настройки') }), h('div', { class: 'sub', text: t('Как часто проверять Drive, в каком формате хранить Google-документы и что не синхронизировать.') }))),
    h('section', { class: 'card sec' }, h('h2', { text: t('Синхронизация') }),
      h('div', { class: 'two' },
        selectField(t('Проверять Drive каждые'), 'poll-interval', [['12', t('12 секунд')], ['30', t('30 секунд')], ['60', t('1 минуту')], ['300', t('5 минут')]], t('Изменения на диске замечаются сразу.')),
        selectField(t('Ждать после правки документа в облаке'), 'quiet-period', [['10', t('10 секунд')], ['30', t('30 секунд')], ['60', t('1 минуту')]], t('Google ещё досохраняет документ после закрытия.'))),
      h('div', { class: 'field' }, h('div', { class: 'lab', text: t('Google-документы на диске') }),
        h('div', { class: 'two' }, choice('office', 'Microsoft Office', '.docx, .xlsx, .pptx'), choice('opendocument', 'OpenDocument', '.odt, .ods, .odp')),
        h('div', { class: 'hint', text: linksN ? t('Сменить формат можно только пока нет подключённых папок.') : t('Ярлыки вместо файлов не создаются.') }))),
    h('section', { class: 'card sec' },
      h('div', { class: 'section-head' }, h('h2', { text: t('Оформление') })),
      h('div', { class: 'theme', role: 'group', 'aria-label': t('Тема оформления'), style: 'max-width:360px' }, THEMES.map(([id, label, full]) => h('button', { type: 'button', title: t(full), 'aria-label': t(full), 'aria-pressed': String(getTheme() === id), onclick: () => setTheme(id), text: t(label) }))),
      h('div', { class: 'muted', style: 'font-size:13px', text: t('Авто берёт тему из системы. Выбор запоминается в этом браузере.') }),
      selectField(t('Язык интерфейса'), 'lang', LANGS.map(([v, n]) => [v, v === 'auto' ? t(n) : n]), t('Действует и для меню значка в трее.'))),
    h('section', { class: 'card sec' },
      h('div', { class: 'section-head' }, h('h2', { text: t('Запуск') }),
        h('label', { class: 'opt' }, h('input', { type: 'checkbox', checked: !!ST.autostart, onchange: async (e) => { try { const r = await api('POST', '/api/autostart', { enabled: e.target.checked }); ST.autostart = r.enabled; toast(r.enabled ? t('Будет запускаться при входе в систему') : t('Автозапуск выключен')); } catch (err) { toast(err.message, true); ST.autostart = !e.target.checked; } redrawPage('settings'); } }), h('b', { text: t('Запускать при входе в систему') }))),
      h('div', { class: 'muted', style: 'line-height:1.5', text: t('Синхронизация стартует сама после входа в сеанс. Если установлена служба systemd, включается она, иначе автозапуск окна приложения в фоне.') })),
    h('section', { class: 'card sec' },
      h('div', { class: 'section-head' }, h('h2', { text: t('Значок в трее') }),
        h('label', { class: 'opt' }, h('input', { type: 'checkbox', checked: ST.cfg.tray.value === 'on', onchange: (e) => saveSetting('tray', e.target.checked ? 'on' : 'off', e.target.checked ? t('Значок включён') : t('Значок выключен')) }), h('b', { text: t('Показывать значок') }))),
      h('div', { class: 'muted', style: 'line-height:1.5', text: t('Значок в панели показывает состояние: галочка, идёт синхронизация, пауза, проблема (красная метка). Клик открывает этот интерфейс, в меню есть «Синхронизировать сейчас» и «Пауза». На GNOME нужно расширение AppIndicator, на Hyprland панель с модулем tray (например waybar).') }),
      selectField(t('Цвет значка'), 'tray-style', [['auto', t('Как тема рабочего стола')], ['light', t('Светлый (для тёмной панели)')], ['dark', t('Тёмный (для светлой панели)')], ['color', t('Цветной')]], t('Чёрно-белый значок сам подстраивается под тему. Красная метка проблемы остаётся красной.'))),
    h('section', { class: 'card sec' },
      h('div', { class: 'section-head' }, h('h2', { text: t('Игнорируемые файлы') }),
        h('label', { class: 'opt' }, h('input', { type: 'checkbox', checked: ign.defaults_on, onchange: (e) => saveSetting('ignore-defaults', e.target.checked ? 'on' : 'off') }), h('b', { text: t('Встроенный список') }))),
      h('div', { class: 'muted', style: 'line-height:1.5', text: t('Эти файлы не загружаются и не скачиваются, и ничего с ними не удаляется. Удобно для временных файлов редакторов.') }),
      h('div', { class: 'chips', style: 'opacity:' + (ign.defaults_on ? 1 : .5) }, defs.map((d) => h('span', { class: 'pat', text: d })),
        ign.defaults.length > 9 ? h('button', { class: 'linkbtn', type: 'button', onclick: () => { ST.allDefaults = !ST.allDefaults; redrawPage('settings'); }, text: ST.allDefaults ? t('свернуть') : t('и ещё {v}', { v: ign.defaults.length - 9 }) }) : null),
      h('div', { class: 'hr' }, h('label', { class: 'lab muted', style: 'font-weight:800;font-size:13px', for: 'rule-in', text: t('Ваши правила (шаблон как в gitignore)') }),
        h('div', { class: 'pathrow' }, ruleIn, h('button', { class: 'btn primary', type: 'button', onclick: () => ignoreAdd(ruleIn), text: t('Добавить') })),
        ign.rules.map((r) => h('div', { class: 'rule' }, h('b', { text: r }), h('button', { class: 'linkbtn', style: 'color:var(--err)', type: 'button', 'aria-label': t('Удалить правило {r}', { r: r }), onclick: () => ignoreRemove(r), text: t('Удалить') }))),
        h('div', { class: 'muted', style: 'font-size:12px', text: t('Примеры: *.log на любой глубине, /build только в корне папки, cache/ только папки, !keep.log вернуть файл.') })),
      h('div', { class: 'hr' }, h('label', { class: 'lab muted', style: 'font-weight:800;font-size:13px', for: 'chk-in', text: t('Проверить путь') }),
        h('div', { class: 'pathrow' }, chkIn, h('button', { class: 'btn', type: 'button', onclick: () => ignoreCheck(chkIn.value), text: t('Проверить') })), res)));
  const acc = st && st.account;
  const email = acc && acc.email && acc.email.includes('@') ? acc.email : '';
  const side = h('aside', { class: 'side' }, h('h2', { text: t('Доступ') }),
    h('div', { class: 'card' }, h('div', { class: 'eyebrow', text: t('Учётная запись Google') }),
      h('div', { class: 'copy' }, h('div', { class: 'avatar', text: email ? email.slice(0, 2).toUpperCase() : 'G' }), h('div', { class: 'm' }, h('div', { class: 'a', text: acc && acc.signed_in ? t('Вход выполнен') : t('Вход не выполнен') }), h('div', { class: 'b', text: email || '' }))),
      h('div', { class: 'muted', style: 'font-size:13px', text: t('Полный доступ к Google Drive. Вход действует, пока вы не выйдете.') }),
      h('a', { class: 'btn', href: '#/connect', text: acc && acc.signed_in ? t('Ключи и вход') : t('Подключить Google') })),
    h('div', { class: 'card' }, h('div', { class: 'eyebrow', text: t('Доступ к этому интерфейсу') }),
      h('div', { class: 'ok-t' }, h('span', { class: 'dot' }), `${ST.cfg['ui-listen'].value}:${ST.cfg['ui-port'].value}`),
      h('div', { class: 'muted', style: 'font-size:13px;line-height:1.5', text: t('Интерфейс слушает только этот компьютер. Чтобы открыть его с других ваших устройств, опубликуйте его через Tailscale (tailscale serve) и добавьте имя в настройку ui-hosts. В интернет он не выставляется.') }),
      h('div', { class: 'kv' }, h('span', { text: t('Токен доступа') }), h('span', { class: 'mono', text: '~/.config/culumbus/ui-token' }))),
    h('div', { class: 'card' }, h('div', { class: 'eyebrow', text: t('Что-то не работает?') }),
      h('div', { class: 'muted', style: 'font-size:13px;line-height:1.5', text: t('Соберём отчёт без паролей, почты и имён файлов. Вы прочитаете его и сами решите, отправлять ли на GitHub.') }),
      h('button', { class: 'btn', type: 'button', id: 'report-btn', onclick: reportDialog, text: t('Сообщить о проблеме') })),
    cloudsCard());
  return [main, side];
}

