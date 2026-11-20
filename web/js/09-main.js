const PAGES = { status: pageStatus, folders: pageFolders, journal: pageJournal, settings: pageSettings, help: pageHelp, connect: pageConnect };
const SELF = new Set(['folders', 'settings', 'connect']); // экраны, которые сами хранят состояние и не перерисовываются по опросу

/* ---------- отрисовка и опрос ---------- */
function render(force) {
  const page = route();
  if (S.auth) {
    app.replaceChildren(h('div', { class: 'wrap' }, h('div', { class: 'card', style: 'max-width:34rem;margin:4rem auto' },
      h('h1', { style: 'font-size:26px', text: t('Нужен доступ') }),
      h('div', { text: t('Откройте интерфейс по свежей ссылке: выполните на этом компьютере') }),
      h('pre', { style: 'background:var(--chip);padding:12px;border-radius:12px;margin:0', text: 'culumbus ui' }))));
    return;
  }
  if (!S.st) { app.replaceChildren(h('div', { class: 'wrap' }, h('div', { class: 'empty', text: S.offline ? t('Нет связи с демоном. Запущен ли он? (culumbus status)') : t('Загрузка…') }))); return; }
  if (SELF.has(page) && S.drawn === page && !force) return; // эти экраны перерисовывают себя сами: ввод не должен теряться
  const key = page + '|' + getTheme() + '|' + JSON.stringify({ ...S.st, uptime_s: 0, next_poll_in_s: 0 }) + JSON.stringify(S.log.slice(0, 8)) + S.offline;
  if (!force && key === S.lastKey) { tickCountdown(); return; }
  S.lastKey = key;
  const [main, side] = PAGES[page]();
  const samePage = S.drawn === page;
  S.drawn = page;
  const root = shell(page, main, side);
  if (S.offline) root.querySelector('.main')?.prepend(h('div', { class: 'note err', role: 'alert' }, h('b', { text: t('Нет связи с демоном') }), h('div', { text: t('Данные могут быть устаревшими.') })));
  if (samePage && app.firstElementChild) keepScroll(() => morph(app.firstElementChild, root)); else app.replaceChildren(root);
}
function tickCountdown() {
  const el = document.getElementById('countdown');
  if (el && S.st && !S.st.paused) el.textContent = t('{v} с', { v: Math.max(0, Math.round(S.nextAt - Date.now() / 1000)) });
}
let pollTimer = 0, polling = false;
async function poll(now) {
  if (polling && !now) return;
  polling = true;
  clearTimeout(pollTimer);
  try {
    S.st = await api('GET', '/api/status');
    if (S.st.lang !== LANG_SETTING) setLang(S.st.lang);
    S.nextAt = Date.now() / 1000 + (S.st.next_poll_in_s || 0);
    S.offline = false; S.auth = false;
    const busy = S.st.progress.active;
    if (route() === 'journal' && J.loaded && !J.loading) freshJournal();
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
