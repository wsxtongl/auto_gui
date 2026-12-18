/* Transparent click-through overlay: renders gui_annotate items and numbered badges. */
const { invoke } = window.__TAURI__.core;
const SVG_NS = 'http://www.w3.org/2000/svg';

const layer = document.getElementById('layer');
let lastKey = '';
let lastView = null;

function oneOf(value, allowed, fallback) {
  return allowed.includes(value) ? value : fallback;
}

function cssColor(color, fallback) {
  return (typeof color === 'string' && /^#[0-9a-fA-F]{3,8}$/.test(color)) ? color : fallback;
}

function rgba(hex, alpha) {
  let h = hex.slice(1);
  if (h.length === 3 || h.length === 4) h = h.split('').map(c => c + c).join('');
  const r = parseInt(h.slice(0, 2), 16);
  const g = parseInt(h.slice(2, 4), 16);
  const b = parseInt(h.slice(4, 6), 16);
  const a = h.length >= 8 ? parseInt(h.slice(6, 8), 16) / 255 : 1;
  return `rgba(${r},${g},${b},${(a * alpha).toFixed(3)})`;
}

function arrowSvg(w, h, color) {
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('class', 'ann-arrow-svg');
  svg.setAttribute('viewBox', `0 0 ${w} ${h}`);
  svg.setAttribute('preserveAspectRatio', 'none');
  const x1 = w * 0.06;
  const y1 = h * 0.9;
  const x2 = w * 0.86;
  const y2 = h * 0.16;
  const dx = x2 - x1;
  const dy = y2 - y1;
  const len = Math.hypot(dx, dy) || 1;
  const ux = dx / len;
  const uy = dy / len;
  const head = Math.max(8, Math.min(w, h) * 0.16);
  const tipX = x2 + ux * head * 0.5;
  const tipY = y2 + uy * head * 0.5;
  const bx = tipX - ux * head;
  const by = tipY - uy * head;
  const px = -uy;
  const py = ux;
  const half = head * 0.45;

  const line = document.createElementNS(SVG_NS, 'line');
  line.setAttribute('x1', x1);
  line.setAttribute('y1', y1);
  line.setAttribute('x2', bx);
  line.setAttribute('y2', by);
  line.setAttribute('stroke', color);
  line.setAttribute('stroke-width', Math.max(2.5, Math.min(w, h) * 0.06));
  line.setAttribute('stroke-linecap', 'round');
  svg.appendChild(line);

  const headEl = document.createElementNS(SVG_NS, 'polygon');
  headEl.setAttribute('points',
    `${tipX},${tipY} ${bx + px * half},${by + py * half} ${bx - px * half},${by - py * half}`);
  headEl.setAttribute('fill', color);
  svg.appendChild(headEl);
  return svg;
}

function buildAnnotation(item, dpr, originX, originY) {
  const r = Array.isArray(item.rect) ? item.rect : [0, 0, 0, 0];
  const [rx, ry, rw, rh] = r;
  const x = rx - originX;
  const y = ry - originY;
  const el = document.createElement('div');
  const op = oneOf(item.op, ['box', 'circle', 'arrow', 'step', 'label', 'card'], 'box');
  el.className = 'ann ann-' + op;
  el.dataset.drawId = item.draw_id || '';
  el.dataset.op = op;
  el.style.left = (x / dpr) + 'px';
  el.style.top = (y / dpr) + 'px';
  el.style.width = (rw / dpr) + 'px';
  el.style.height = (rh / dpr) + 'px';

  const color = cssColor(item.color, '#38bdf8');
  const text = typeof item.text === 'string' ? item.text : '';

  if (op === 'box') {
    el.style.borderColor = color;
    el.style.background = rgba(color, 0.12);
  } else if (op === 'circle') {
    el.style.borderColor = color;
    el.style.background = rgba(color, 0.1);
  } else if (op === 'arrow') {
    el.appendChild(arrowSvg(Math.max(1, rw), Math.max(1, rh), color));
  } else if (op === 'step') {
    el.style.background = color;
    el.textContent = text || '•';
  } else if (op === 'label') {
    el.style.color = color;
    el.textContent = text || '';
  } else if (op === 'card') {
    el.style.borderColor = color;
    el.textContent = text || '';
  }
  return el;
}

function buildBadge(badge, dpr, originX, originY) {
  const r = Array.isArray(badge.rect) ? badge.rect : [0, 0, 0, 0];
  const [rx, ry, rw, rh] = r;
  const el = document.createElement('div');
  el.className = 'badge';
  el.dataset.refId = String(badge.ref_id);
  el.textContent = String(badge.number);
  el.title = [badge.role, badge.name].filter(Boolean).join(' — ');
  const left = (rx - originX) / dpr + 2;
  const top = (ry - originY) / dpr + 2;
  // Keep the badge inside the control's top-left area when it fits, clamped to the viewport.
  el.style.left = Math.max(2, Math.min(left, window.innerWidth - 28)) + 'px';
  el.style.top = Math.max(2, Math.min(top, window.innerHeight - 28)) + 'px';
  void rw;
  void rh;
  return el;
}

function render(view) {
  const dpr = window.devicePixelRatio || 1;
  const originX = Number(view.origin_x) || 0;
  const originY = Number(view.origin_y) || 0;
  const items = view.items || [];
  const numbers = view.numbers || [];
  const key = JSON.stringify({ items, numbers, dpr, originX, originY, w: window.innerWidth, h: window.innerHeight });
  if (key === lastKey) return;
  lastKey = key;
  lastView = view;
  layer.replaceChildren();
  for (const item of items) layer.appendChild(buildAnnotation(item, dpr, originX, originY));
  for (const badge of numbers) layer.appendChild(buildBadge(badge, dpr, originX, originY));
}

async function refresh() {
  try {
    const view = await invoke('overlay_state');
    if (view) render(view);
  } catch (e) {
    /* window may be tearing down */
  }
}

async function init() {
  try {
    await invoke('overlay_ready');
  } catch (e) { /* ignore */ }
  refresh();
  setInterval(refresh, 90);
  window.addEventListener('resize', () => { lastKey = ''; });
}

init();
