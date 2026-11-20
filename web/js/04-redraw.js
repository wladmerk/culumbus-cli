/* перерисовать только содержимое страницы (каркас и меню остаются); для экранов, которые сами хранят состояние */
/* перерисовка не должна сбрасывать прокрутку: узлы заменяются новыми, их scrollTop обнулился бы */
/* Обновление на месте: приводит `a` к виду `b`, сохраняя сами узлы (фокус, прокрутку, анимации). Полная замена
   дерева каждую секунду во время синхронизации давала мерцание, особенно в окне на WebKitGTK. */
function morph(a, b) {
  if (a.nodeType === 3 || b.nodeType === 3) {
    if (a.nodeType === b.nodeType) { if (a.data !== b.data) a.data = b.data; return a; }
    a.replaceWith(b); return b;
  }
  if (a.nodeName !== b.nodeName) { a.replaceWith(b); return b; }
  for (const n of a.getAttributeNames()) if (!b.hasAttribute(n)) a.removeAttribute(n);
  for (const n of b.getAttributeNames()) if (a.getAttribute(n) !== b.getAttribute(n)) a.setAttribute(n, b.getAttribute(n));
  if (a._ev) for (const [k, f] of Object.entries(a._ev)) a.removeEventListener(k, f);
  a._ev = b._ev;
  if (b._ev) for (const [k, f] of Object.entries(b._ev)) a.addEventListener(k, f);
  const ac = [...a.childNodes], bc = [...b.childNodes];
  for (let i = 0; i < bc.length; i++) { if (i < ac.length) morph(ac[i], bc[i]); else a.append(bc[i]); }
  while (a.childNodes.length > bc.length) a.lastChild.remove();
  const live = document.activeElement === a;
  if (a.nodeName === 'INPUT') {
    if (a.type === 'checkbox' || a.type === 'radio') a.checked = b.checked;
    else if (!live) a.value = b.getAttribute('value') || '';
  } else if (a.nodeName === 'TEXTAREA') { if (!live) a.value = b.value; }
  else if (a.nodeName === 'SELECT') { if (!live) a.selectedIndex = b.selectedIndex; }
  return a;
}
function keepScroll(fn) {
  const sel = ['.main', '.side', '.nav', '.shell'];
  const saved = sel.map((q) => [q, document.querySelector(q)?.scrollTop || 0]);
  const wy = window.scrollY;
  fn();
  for (const [q, v] of saved) { const el = document.querySelector(q); if (el && v) el.scrollTop = v; }
  if (wy) window.scrollTo(0, wy);
}
function redrawPage(page) {
  if (route() !== page) return;
  const m = document.querySelector('.main');
  if (!m) return;
  const [nm, ns] = PAGES[page]();
  keepScroll(() => {
    morph(m, nm);
    const sd = document.querySelector('.side');
    if (ns) { if (sd) morph(sd, ns); else document.querySelector('.main').after(ns); } else if (sd) sd.remove();
  });
}
const redrawFolders = () => redrawPage('folders');

