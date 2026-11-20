/* ---------- языки ---------- */
const T = (s) => s; // помечает строку в таблице: ключ перевода, переводится при показе через t()
// Ключ перевода — русская строка. Нет перевода: показывается сама строка. Словари: i18n-en.js, i18n-de.js.
const LOCALES = { ru: 'ru-RU', en: 'en-GB', de: 'de-DE' };
const LANGS = [['auto', T('Как в системе')], ['ru', 'Русский'], ['en', 'English'], ['de', 'Deutsch']];
let LANG_SETTING = 'auto', LANG = 'ru';
let nf = new Intl.NumberFormat(LOCALES.ru);
function resolveLang(v) {
  if (v === 'ru' || v === 'en' || v === 'de') return v;
  const n = ((navigator.languages && navigator.languages[0]) || navigator.language || 'en').slice(0, 2).toLowerCase();
  return n === 'ru' || n === 'de' ? n : 'en';
}
function setLang(v) {
  LANG_SETTING = v || 'auto';
  LANG = resolveLang(LANG_SETTING);
  document.documentElement.lang = LANG;
  nf = new Intl.NumberFormat(LOCALES[LANG]);
}
function t(s, v) {
  const d = LANG === 'ru' ? null : LANG === 'de' ? DICT_DE : DICT_EN;
  let r = (d && d[s]) || s;
  if (v) r = r.replace(/\{(\w+)\}/g, (m, k) => (k in v ? v[k] : m));
  return r;
}
