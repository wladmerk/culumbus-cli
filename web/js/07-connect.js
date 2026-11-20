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

