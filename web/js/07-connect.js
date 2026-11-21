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
      if (C.info.signed_in && !before) { C.started = null; toast(t('Вход выполнен')); poll(true); redrawPage('connect'); }
    } catch { /* повторим на следующем тике */ }
  }, 2000);
}
async function sendClient(body, label) {
  C.busy = true; redrawPage('connect');
  try { await api('POST', '/api/google/client', body); toast(t('Ключи сохранены{v}', { v: label ? ': ' + label : '' })); C.note = null; await loadConnect(); }
  catch (e) { C.note = { err: true, text: e.message }; }
  C.busy = false; redrawPage('connect');
}
async function readFile(file) {
  if (!file) return;
  if (file.size > 1024 * 1024) { C.note = { err: true, text: t('Файл слишком большой для ключей Google.') }; redrawPage('connect'); return; }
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
  try { await api('POST', '/api/google/login/finish', { redirect_url: C.paste }); C.started = null; C.paste = ''; C.note = null; toast(t('Вход выполнен')); await loadConnect(); poll(true); }
  catch (e) { C.note = { err: true, text: e.message }; }
  C.busy = false; redrawPage('connect');
}
async function doLogout() {
  try { await api('POST', '/api/google/logout'); toast(t('Вы вышли из Google')); await loadConnect(); poll(true); } catch (e) { toast(e.message, true); }
}
/* ---------- выбор облака и вход в Dropbox ---------- */
const D = { info: null, loaded: false, started: null, paste: '', keyDraft: '', busy: false, note: null, timer: 0 };
function cloudPicker(active) {
  const tab = (id, text, off) => h('button', { class: 'pill', type: 'button', disabled: !!off, 'aria-pressed': String(active === id), onclick: () => { location.hash = '#/connect?cloud=' + id; }, text });
  return h('div', { class: 'acct-tabs', role: 'group', 'aria-label': t('Облака') }, tab('google', 'Google Drive'), tab('dropbox', 'Dropbox'), tab('onedrive', 'OneDrive · ' + t('скоро'), true));
}
async function loadDropbox() {
  try { D.info = (await api('GET', '/api/clouds')).dropbox; D.loaded = true; } catch (e) { toast(e.message, true); }
  redrawPage('connect');
}
function watchDropbox() {
  clearInterval(D.timer);
  const n0 = D.info ? D.info.accounts.length : 0;
  D.timer = setInterval(async () => {
    if (route() !== 'connect') { clearInterval(D.timer); return; }
    try {
      D.info = (await api('GET', '/api/clouds')).dropbox;
      if (D.info.accounts.length > n0) { clearInterval(D.timer); D.started = null; toast(t('Вход выполнен')); poll(true); redrawPage('connect'); }
    } catch { /* повторим на следующем тике */ }
  }, 2000);
}
async function saveDropboxKey(v) {
  if (!v.trim()) { D.note = { err: true, text: t('Вставьте ключ приложения в поле.') }; redrawPage('connect'); return; }
  D.busy = true; redrawPage('connect');
  try { await api('POST', '/api/settings', { key: 'dropbox-key', value: v.trim() }); toast(t('Ключ сохранён')); D.keyDraft = ''; D.note = null; await loadDropbox(); }
  catch (e) { D.note = { err: true, text: e.message }; }
  D.busy = false; redrawPage('connect');
}
async function startDropbox() {
  D.busy = true; redrawPage('connect');
  try { const r = await api('POST', '/api/dropbox/login/start'); D.started = { url: r.url, redirect: r.redirect }; D.note = null; window.open(r.url, '_blank', 'noopener'); watchDropbox(); }
  catch (e) { D.note = { err: true, text: e.message }; }
  D.busy = false; redrawPage('connect');
}
async function finishDropbox() {
  D.busy = true; redrawPage('connect');
  try { await api('POST', '/api/google/login/finish', { redirect_url: D.paste }); D.started = null; D.paste = ''; D.note = null; toast(t('Вход выполнен')); await loadDropbox(); poll(true); }
  catch (e) { D.note = { err: true, text: e.message }; }
  D.busy = false; redrawPage('connect');
}
function pageDropbox() {
  const head = (sub) => h('div', { class: 'head' }, h('div', null, h('h1', { text: t('Подключение Dropbox') }), h('div', { class: 'sub', text: sub })));
  if (!D.loaded) { loadDropbox(); return [h('main', { class: 'main' }, head(t('Загрузка…')), cloudPicker('dropbox')), null]; }
  const info = D.info, remote = !['127.0.0.1', 'localhost', '[::1]'].includes(location.hostname);
  const keyIn = h('input', { class: 'input', type: 'text', id: 'dbx-key', value: D.keyDraft, oninput: (e) => { D.keyDraft = e.target.value; }, autocomplete: 'off', spellcheck: 'false', placeholder: 'abc123xyz789', 'aria-label': t('App key приложения Dropbox') });
  const pasteIn = h('input', { class: 'input', type: 'text', value: D.paste, placeholder: 'http://127.0.0.1:8484/?code=…&state=…', 'aria-label': t('Адрес после входа'), oninput: (e) => { D.paste = e.target.value; }, onkeydown: (e) => { if (e.key === 'Enter' && D.paste) finishDropbox(); } });
  const how = h('details', { class: 'how' }, h('summary', { text: t('Как получить App key') }), h('ol', null,
    h('li', { text: t('Откройте dropbox.com/developers/apps и нажмите «Create app».') }),
    h('li', { text: t('Выберите «Scoped access» и «Full Dropbox», задайте любое уникальное имя.') }),
    h('li', { text: t('На вкладке «Permissions» отметьте ровно пять прав: account_info.read, files.metadata.read, files.metadata.write, files.content.read, files.content.write. Всё остальное без галочки, особенно весь блок прав рабочей группы (team). Нажмите «Submit».') }),
    h('li', { text: t('На вкладке «Settings» добавьте в «Redirect URIs» два адреса: {a} и {b}. Каждый кнопкой «Add», затем проверьте, что он появился в списке.', { a: info.redirect, b: 'http://127.0.0.1:1/' }) }),
    h('li', { text: t('Скопируйте «App key» с этой вкладки и вставьте сюда. Секрет (App secret) не нужен.') })));
  const step1 = h('div', { class: 'step' }, h('div', { class: 'num-c' + (info.key ? ' done' : ''), text: info.key ? '✓' : '1' }),
    h('div', { class: 'body' }, h('h2', { text: t('Ключ приложения') }),
      info.key ? h('div', null, h('span', { class: 'chip ok', text: t('Ключ сохранён') }), ' ', h('span', { class: 'muted mono', text: `…${info.key_hint}` })) : h('span', { class: 'chip warn', text: t('Ключа ещё нет') }),
      h('div', { class: 'pathrow' }, keyIn, h('button', { class: 'btn', type: 'button', disabled: D.busy, onclick: () => saveDropboxKey(D.keyDraft), text: t('Сохранить') })),
      how));
  const started = D.started && h('div', { class: 'note info', role: 'status' }, h('b', { text: t('Окно входа открыто') }),
    h('div', null, t('Войдите в Dropbox и подтвердите доступ. '), h('a', { href: D.started.url, target: '_blank', rel: 'noopener', text: t('Не открылось? Откройте ссылку.') })),
    h('div', { class: 'muted', style: 'color:inherit', text: remote ? t('Вы открыли интерфейс не на этом компьютере: после входа браузер покажет ошибку «страница недоступна». Это нормально. Скопируйте полный адрес из адресной строки и вставьте ниже.') : t('Если интерфейс открыт на этом же компьютере, вход завершится сам. Если нет, вставьте адрес из адресной строки после входа.') }),
    h('div', { class: 'pathrow' }, pasteIn, h('button', { class: 'btn primary', type: 'button', disabled: D.busy || !D.paste, onclick: finishDropbox, text: t('Завершить вход') })));
  const step2 = h('div', { class: 'step' }, h('div', { class: 'num-c' + (info.accounts.length ? ' done' : ''), text: info.accounts.length ? '✓' : '2' }),
    h('div', { class: 'body' }, h('h2', { text: t('Вход') }),
      info.accounts.map((a) => h('div', null, h('span', { class: 'chip ' + (a.signed_in ? 'ok' : 'warn'), text: a.signed_in ? t('Вход выполнен') : t('Нужен вход') }), ' ', h('b', { text: a.email }))),
      info.accounts.length ? null : h('div', { class: 'muted', text: info.key ? t('Нажмите кнопку: откроется окно Dropbox.') : t('Сначала сохраните ключ приложения.') }),
      h('div', { class: 'pathrow' }, h('button', { class: 'btn primary', type: 'button', disabled: D.busy || !info.key, onclick: startDropbox, text: info.accounts.length ? t('Добавить ещё аккаунт Dropbox') : t('Войти через Dropbox') })),
      started));
  const step3 = h('div', { class: 'step' }, h('div', { class: 'num-c' + (info.accounts.length ? ' done' : ''), text: info.accounts.length ? '✓' : '3' }),
    h('div', { class: 'body' }, h('h2', { text: t('Папки') }),
      h('div', { class: 'muted', text: info.accounts.length ? t('Можно выбирать, что синхронизировать.') : t('После входа выберите папки облака.') }),
      info.accounts.length ? h('div', { class: 'pathrow' }, h('a', { class: 'btn primary', href: '#/folders?account=' + info.accounts[0].id, text: t('Выбрать папки') })) : null));
  const main = h('main', { class: 'main' }, head(t('Ключ приложения и вход в аккаунт. Всё делается здесь, терминал не нужен.')), cloudPicker('dropbox'),
    D.note ? h('div', { class: 'note ' + (D.note.err ? 'err' : 'info'), role: 'alert' }, h('b', { text: t('Не получилось') }), h('div', { text: D.note.text })) : null,
    h('div', { class: 'card sec' }, h('div', { class: 'steps' }, step1, step2, step3)));
  return [main, null];
}
function pageConnect() {
  if (hashParams().get('cloud') === 'dropbox') return pageDropbox();
  if (!C.loaded) { loadConnect(); return [h('main', { class: 'main' }, h('div', { class: 'head' }, h('div', null, h('h1', { text: t('Подключение Google') }), h('div', { class: 'sub', text: t('Загрузка…') })))), h('aside', { class: 'side' })]; }
  const p = hashParams();
  if (p.get('done')) { setTimeout(() => { history.replaceState(null, '', '#/connect'); poll(true); toast(t('Вход выполнен')); }, 0); }
  const info = C.info, remote = !['127.0.0.1', 'localhost', '[::1]'].includes(location.hostname);
  const err = p.get('error') ? { err: true, text: p.get('error') } : C.note;
  const dz = h('label', { class: 'drop', id: 'drop' },
    h('input', { type: 'file', accept: '.json,application/json', 'aria-label': t('Файл ключей Google (JSON)'), onchange: (e) => readFile(e.target.files[0]) }),
    h('b', { text: t('Выберите JSON-файл или перетащите его сюда') }), h('div', { style: 'font-size:13px;margin-top:4px', text: t('client_secret_….json, скачанный из Google Cloud Console') }));
  dz.addEventListener('dragover', (e) => { e.preventDefault(); dz.classList.add('over'); });
  dz.addEventListener('dragleave', () => dz.classList.remove('over'));
  dz.addEventListener('drop', (e) => { e.preventDefault(); dz.classList.remove('over'); readFile(e.dataTransfer.files[0]); });
  const idIn = h('input', { class: 'input', type: 'text', id: 'cid', autocomplete: 'off', spellcheck: 'false', placeholder: '123456-abc.apps.googleusercontent.com', 'aria-label': t('Идентификатор клиента') });
  const secIn = h('input', { class: 'input', type: 'password', id: 'csec', autocomplete: 'off', placeholder: 'GOCSPX-…', 'aria-label': t('Секрет клиента') });
  const pasteIn = h('input', { class: 'input', type: 'text', value: C.paste, placeholder: 'http://127.0.0.1:8484/?code=…&state=…', 'aria-label': t('Адрес после входа'), oninput: (e) => { C.paste = e.target.value; } });
  const how = h('details', { class: 'how' }, h('summary', { text: t('Как получить ключи') }), h('ol', null,
    h('li', { text: t('Откройте console.cloud.google.com и создайте проект (или выберите существующий).') }),
    h('li', { text: t('Включите «Google Drive API»: APIs & Services → Library.') }),
    h('li', { text: t('Настройте экран согласия (OAuth consent screen). Для личного использования переведите приложение в режим «In production»: иначе вход действует всего 7 дней.') }),
    h('li', { text: t('Credentials → Create credentials → OAuth client ID → тип «Desktop app».') }),
    h('li', { text: t('Скачайте JSON (кнопка Download) и загрузите его здесь, либо скопируйте идентификатор и секрет.') })));
  const step1 = h('div', { class: 'step' }, h('div', { class: 'num-c' + (info.client ? ' done' : ''), text: info.client ? '✓' : '1' }),
    h('div', { class: 'body' }, h('h2', { text: t('Ключи Google') }),
      info.client ? h('div', null, h('span', { class: 'chip ok', text: t('Ключи загружены') }), ' ', h('span', { class: 'muted mono', text: `…${info.client_hint}` })) : h('span', { class: 'chip warn', text: t('Ключей ещё нет') }),
      dz,
      h('div', { class: 'eyebrow', text: t('Или введите вручную') }),
      h('div', { class: 'pathrow' }, idIn, secIn, h('button', { class: 'btn', type: 'button', disabled: C.busy, onclick: () => sendClient({ client_id: idIn.value, client_secret: secIn.value }), text: t('Сохранить') })),
      how));
  const started = C.started && h('div', { class: 'note info', role: 'status' }, h('b', { text: t('Окно входа открыто') }),
    h('div', null, t('Войдите в Google и подтвердите доступ. '), h('a', { href: C.started.url, target: '_blank', rel: 'noopener', text: t('Не открылось? Откройте ссылку.') })),
    h('div', { class: 'muted', style: 'color:inherit', text: remote ? t('Вы открыли интерфейс не на этом компьютере: после входа браузер покажет ошибку «страница недоступна». Это нормально. Скопируйте полный адрес из адресной строки и вставьте ниже.') : t('Если интерфейс открыт на этом же компьютере, вход завершится сам. Если нет, вставьте адрес из адресной строки после входа.') }),
    h('div', { class: 'pathrow' }, pasteIn, h('button', { class: 'btn primary', type: 'button', disabled: C.busy || !C.paste, onclick: finishLogin, text: t('Завершить вход') })));
  const step2 = h('div', { class: 'step' }, h('div', { class: 'num-c' + (info.signed_in ? ' done' : ''), text: info.signed_in ? '✓' : '2' }),
    h('div', { class: 'body' }, h('h2', { text: t('Вход') }),
      info.signed_in ? h('div', null, h('span', { class: 'chip ok', text: t('Вход выполнен') }), ' ', h('b', { text: info.email || '' }))
        : h('div', { class: 'muted', text: info.client ? t('Нажмите кнопку: откроется окно Google.') : t('Сначала загрузите ключи.') }),
      h('div', { class: 'pathrow' },
        h('button', { class: 'btn primary', type: 'button', disabled: C.busy || !info.client, onclick: startLogin, text: info.signed_in ? t('Войти заново') : t('Войти через Google') }),
        info.signed_in ? h('button', { class: 'btn danger', type: 'button', onclick: doLogout, text: t('Выйти') }) : null),
      started));
  const step3 = h('div', { class: 'step' }, h('div', { class: 'num-c' + (info.signed_in ? ' done' : ''), text: info.signed_in ? '✓' : '3' }),
    h('div', { class: 'body' }, h('h2', { text: t('Папки') }),
      h('div', { class: 'muted', text: info.signed_in ? t('Можно выбирать, что синхронизировать.') : t('После входа выберите папки Drive.') }),
      info.signed_in ? h('div', { class: 'pathrow' }, h('a', { class: 'btn primary', href: '#/folders', text: t('Выбрать папки') })) : null));
  const main = h('main', { class: 'main' },
    h('div', { class: 'head' }, h('div', null, h('h1', { text: t('Подключение Google') }), h('div', { class: 'sub', text: t('Ключи приложения и вход в аккаунт. Всё делается здесь, терминал не нужен.') }))),
    cloudPicker('google'),
    err ? h('div', { class: 'note ' + (err.err ? 'err' : 'info'), role: 'alert' }, h('b', { text: t('Не получилось') }), h('div', { text: err.text })) : null,
    h('div', { class: 'card sec' }, h('div', { class: 'steps' }, step1, step2, step3)));
  const side = h('aside', { class: 'side' }, h('h2', { text: t('О безопасности') }),
    h('div', { class: 'card' }, h('div', { class: 'eyebrow', text: t('Где хранятся ключи') }),
      h('div', { class: 'muted', style: 'font-size:14px;line-height:1.5', text: t('Файл ключей и токен входа лежат в каталоге настроек программы на этом компьютере и доступны только вашему пользователю. Секрет клиента интерфейс обратно не показывает.') })),
    h('div', { class: 'note info' }, h('b', { text: t('Вход через Tailscale') }), h('div', { text: t('Открыли интерфейс с другого устройства? Google вернёт вас на адрес 127.0.0.1 именно того устройства. Просто скопируйте этот адрес и вставьте его в поле выше.') })));
  return [main, side];
}

