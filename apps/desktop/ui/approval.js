/* Independent approval preview popup.
 * Strict rules: timeout or focus loss = cancel. The page never auto-approves; an
 * allow decision is only sent from an explicit click on "Allow once" (or "Always allow in
 * this app" for safe categories) and is re-validated in Rust (window label, active
 * confirmation, window focus). */
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

function $(id) { return document.getElementById(id); }
function setText(id, text) {
  const el = $(id);
  if (el && el.textContent !== text) el.textContent = text;
}

const APPR_I18N = {
  zh: {
    title: '是否允许执行此操作？',
    target: '目标窗口',
    confirmId: '确认编号',
    unknownTarget: '未知目标窗口',
    previewMissing: '此目标暂无局部截图预览。',
    previewCaption: '局部截图预览 · 密码框已涂黑',
    countdown: '倒计时结束或本窗口失焦将自动取消',
    rule: '超时或失焦一律视为取消。必须在当前聚焦窗口中手动点击允许，绝不会自动同意。',
    cancel: '取消 (Esc)',
    allow: '允许一次',
    rememberBtn: '本应用以后放行（记住规则）',
    rememberPrefix: '将记住：',
    expired: '已超时 — 自动取消（绝不自动同意）。',
    risks: {
      payment: '资金/支付',
      delete: '删除/破坏',
      send_message: '发送消息',
      credential: '凭据',
      shortcut: '高危快捷键',
      numbered_click: '控件点击',
      drive_action: '键鼠操作',
    },
  },
  en: {
    title: 'Approve this action?',
    target: 'Target app',
    confirmId: 'Confirm ID',
    unknownTarget: 'Unknown target',
    previewMissing: 'No local preview available for this target.',
    previewCaption: 'Local crop preview · password fields masked',
    countdown: 'Auto-cancels when the timer ends or this window loses focus',
    rule: 'Timeout or focus loss counts as Cancel. Approval requires a click in this focused window; nothing is ever auto-approved.',
    cancel: 'Cancel (Esc)',
    allow: 'Allow once',
    rememberBtn: 'Always allow in this app (remember rule)',
    rememberPrefix: 'Saves rule: ',
    expired: 'Expired — cancelling (timeout never approves).',
    risks: {},
  },
};

let lang = 'zh';
let current = null;
let deadline = 0;
let timer = null;
let finished = false;
let hadFocus = false;

function L() { return APPR_I18N[lang] || APPR_I18N.zh; }

function applyLang(next) {
  lang = next === 'en' ? 'en' : 'zh';
  const d = L();
  setText('appr-title', d.title);
  setText('lbl-target', d.target);
  setText('lbl-confirm-id', d.confirmId);
  setText('preview-missing', d.previewMissing);
  setText('preview-caption', d.previewCaption);
  setText('lbl-countdown', d.countdown);
  setText('lbl-rule', d.rule);
  setText('cancel', d.cancel);
  setText('allow', d.allow);
  setText('allow-remember', d.rememberBtn);
}

function logUi(event, detail) {
  try { invoke('ui_log', { event, detail: detail || null }); } catch { /* ignore */ }
}

function setButtonsDisabled(disabled) {
  $('allow').disabled = disabled;
  $('cancel').disabled = disabled;
  const rem = $('allow-remember');
  if (rem) rem.disabled = disabled;
}

function render(req) {
  current = req;
  finished = false;
  applyLang(req.language || 'zh');
  const d = L();
  setText('summary', req.summary || '(no summary)');
  const risk = $('risk');
  const rk = String(req.risk_category || 'action');
  risk.textContent = d.risks[rk] || rk.replace(/_/g, ' ');
  risk.dataset.risk = req.risk_category || '';
  setText('target', req.target_app || d.unknownTarget);
  setText('confirm-id', req.confirm_id || '');
  $('status').textContent = '';

  const remWrap = $('remember-wrap');
  if (req.remember_rule_desc) {
    remWrap.classList.remove('hidden');
    setText('remember-desc', d.rememberPrefix + req.remember_rule_desc);
  } else {
    remWrap.classList.add('hidden');
  }

  const img = $('preview');
  const missing = $('preview-missing');
  if (req.preview_data_url) {
    img.onload = () => {
      logUi('approval-preview-loaded', req.confirm_id);
      invoke('approval_ready').catch(() => {});
    };
    img.onerror = () => {
      img.classList.add('hidden');
      missing.classList.remove('hidden');
      invoke('approval_ready').catch(() => {});
    };
    img.src = req.preview_data_url;
    img.classList.remove('hidden');
    missing.classList.add('hidden');
  } else {
    img.classList.add('hidden');
    missing.classList.remove('hidden');
    invoke('approval_ready').catch(() => {});
  }

  deadline = Date.now() + Math.max(0, Number(req.expires_in_ms) || 0);
  setButtonsDisabled(false);
  $('countdown').classList.remove('expired');
  tick();
  clearInterval(timer);
  timer = setInterval(tick, 100);
}

function tick() {
  if (!current || finished) return;
  const total = Math.max(1, Number(current.expires_in_ms) || 1);
  const remaining = Math.max(0, deadline - Date.now());
  setText('countdown-text', (remaining / 1000).toFixed(1) + 's');
  $('countdown-bar').style.width = Math.min(100, (remaining / total) * 100) + '%';
  if (remaining <= 0) {
    finished = true;
    clearInterval(timer);
    setButtonsDisabled(true);
    $('countdown').classList.add('expired');
    setText('status', L().expired);
    logUi('approval-timeout-visible', current.confirm_id);
  }
}

async function decide(decision, remember = false) {
  if (!current || finished) return;
  finished = true;
  clearInterval(timer);
  setButtonsDisabled(true);
  try {
    await invoke('approval_decide', { decision, remember });
  } catch (e) {
    setText('status', String(e));
  }
}

async function init() {
  applyLang('zh');
  try {
    await listen('approval://show', (event) => {
      if (event.payload) render(event.payload);
    });
  } catch (e) {
    setText('status', String(e));
  }
  $('allow').addEventListener('click', () => decide('allow_once', false));
  $('allow-remember').addEventListener('click', () => decide('allow_once', true));
  $('cancel').addEventListener('click', () => decide('cancel', false));
  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') decide('cancel', false);
  });
  window.addEventListener('focus', () => { hadFocus = true; });
  window.addEventListener('blur', () => {
    if (current && !finished && hadFocus) {
      invoke('approval_focus_lost').catch(() => {});
    }
    hadFocus = false;
  });

  try {
    const pending = await invoke('approval_client_ready');
    if (pending) render(pending);
  } catch (e) {
    setText('status', String(e));
  }
}

init();
