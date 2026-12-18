/* AutoGUI Companion status & 3-tab settings panel (Tauri v2 global API, no bundler). */
const { invoke } = window.__TAURI__.core;

function $(id) { return document.getElementById(id); }
function setText(id, text) {
  const el = $(id);
  if (el && el.textContent !== text) el.textContent = text;
}

const I18N = {
  zh: {
    appTitle: 'AutoGUI 伴侣',
    settingsOpen: '设置',
    settingsBack: '← 返回',
    privacyTitle: '隐私保护',
    privScreen: '全屏模式 · 整个桌面',
    privScreenDetail: '全屏模式会共享整个桌面画面，涉及敏感应用时建议切换回私有窗口绑定。',
    privBound: '私有模式 · 仅限绑定窗口',
    privBoundDetail: '仅捕获已绑定的单个窗口；密码框已自动涂黑且绝不读取内容。',
    privIdle: '私有模式 · 未截屏',
    privIdleDetail: '未绑定目标窗口，当前不会采集任何屏幕内容。',
    pausedTitle: 'Agent 操作已暂停。',
    pausedHint: '重新调用 gui_bind_session 即可恢复授权。',
    connection: '连接状态',
    agent: '接入客户端',
    agentWaiting: '等待连接',
    agentConnected: '已连接客户端（来自 MCP 初始化）',
    agentNone: '尚无 MCP 客户端连接',
    mode: '运行模式',
    modes: {
      'dry-run': '演练 (dry-run)',
      background: '后台 (background)',
      drive: '接管 (drive)',
      guide: '引导 (guide)',
    },
    target: '绑定窗口',
    targetNone: '未绑定',
    untitled: '(无标题)',
    drive: '键鼠接管',
    driveOn: '允许接管：开',
    driveOff: '允许接管：关',
    workspace: '防遮挡',
    guardBehind: '后台压底',
    guardSplit: '左右分屏',
    guardOff: '关闭',
    stop: '紧急停止',
    showNumbers: '控件编号',
    hideNumbers: '隐藏',
    activity: '最近活动',
    noActivity: '暂无操作记录。',
    noBadges: '未显示编号',
    badgesLeft: (n, s) => `${n} 个编号 · 剩余 ${s} 秒`,
    active: '运行中',
    stopped: '已暂停',
    pendingApproval: '等待审批',
    mcpPrefix: 'MCP 接口：',
    mcpOff: 'MCP 接口：未启动',
    tabRules: (n) => `应用规则 (${n})`,
    tabDefaults: '全局默认',
    tabGeneral: '通用',
    rulesHead: '按应用 / 窗口规则（自上而下优先匹配）',
    rulesTip: '审批弹窗里点「本应用以后放行」也会自动记在这里，随时可开关或删除。',
    newRule: '+ 新增规则',
    fillCurrent: '当前',
    fApp: '目标程序',
    fTitle: '窗口标题包含（可选）',
    fMatcher: '匹配对象',
    fAction: '执行策略',
    fKw: '按钮名称包含',
    fGuard: '该应用防遮挡（可选）',
    addSubmit: '添加并立即生效',
    cancel: '取消',
    rulesEmpty: '还没有应用规则。你可以点右上角新增，或直接用下方模板一键添加：',
    tplWechat: '+ 微信发消息免审',
    tplCheckout: '+ 浏览器收银台必确认',
    tplPaint: '+ 画图 3D 左右分屏',
    matchers: {
      send: '发送类消息',
      any_click: '全部点击',
      control_name: '按钮含',
      delete: '删除类',
      payment: '支付类',
      shortcut: '高危快捷键',
    },
    actions: { allow: '放行', confirm: '确认', deny: '禁止' },
    guards: { behind: '压底', split: '分屏', off: '关保护' },
    allApps: '全部程序',
    titleBadge: (s) => `标题含「${s}」`,
    presets: '快捷预设（未命中应用规则时的兜底）',
    presetBalanced: '日常推荐',
    presetSafeSend: '拦截发消息',
    presetStrict: '严格模式',
    rules: '全局默认需要弹窗确认的操作',
    optPayment: '支付 / 转账 / 下单',
    subPayment: '支付、付款、购买、转账、pay、buy、checkout…',
    optDelete: '删除 / 清空 / 格式化',
    subDelete: '删除、移除、清空、delete、remove、Shift+Delete…',
    optSend: '发送 / 回复 / 发布消息',
    subSend: '微信发送、提交、发布、回复、转发、send、submit…',
    optShortcuts: '高危系统快捷键',
    subShortcuts: 'Alt+F4、Win+*、Ctrl+Shift+Esc',
    optNormal: '普通按钮点击 (press #N)',
    subNormal: '关闭后，普通按钮/链接点击将直接执行',
    ruleFloor: '安全底线：密码框与 Ctrl+Alt+Delete 始终硬拒绝，不可通过任何规则绕过。',
    prefs: '工作区与交互偏好',
    prefLang: '界面语言 / Language',
    prefGuard: '默认防遮挡模式',
    prefTimeout: '审批弹窗超时 (秒)',
    prefTol: 'Drive 接管灵敏度',
    saveBtn: '保存通用设置',
    resetBtn: '恢复全部默认',
    stopNotice: (c, k) => `已紧急停止：取消 ${c} 项待审批，释放 ${k} 个按住的键。`,
    numbersShown: (n) => `已显示 ${n} 个控件编号（持续 20 秒）。`,
    numbersEmpty: '当前窗口未找到可交互控件。',
    driveEnabledMsg: '已允许键鼠接管 (Drive)。随时动鼠标或连按两次 Esc 立即抢回控制权。',
    driveDisabledMsg: '已关闭键鼠接管（已释放所有按住的按键/鼠标）。',
    guardHints: {
      behind: '防遮挡：后台压底 — 目标窗口保持非最大化并压在你当前窗口后面，不抢打字焦点。',
      split: '防遮挡：左右分屏 — 当前窗口居左、目标窗口居右，禁止最大化。',
      off: '防遮挡：已关闭 — 目标窗口可正常最大化或置顶。',
    },
    savedMsg: '设置已保存并立即生效。',
    resetMsg: '已恢复全部默认设置并生效。',
    needKw: '选择「按钮名包含」时请填写关键词。',
    noBoundApp: '当前尚未绑定任何窗口，请直接手动输入程序名（如 WeChat.exe）。',
    ruleAdded: '规则已添加并立即生效。',
  },
  en: {
    appTitle: 'AutoGUI Companion',
    settingsOpen: 'Settings',
    settingsBack: '← Back',
    privacyTitle: 'Privacy',
    privScreen: 'screen · whole desktop',
    privScreenDetail: 'Screen scope shares the full desktop. Prefer a Private bind for sensitive apps.',
    privBound: 'private · bound window only',
    privBoundDetail: 'Only the bound window is captured. Password fields are masked in frames and never read.',
    privIdle: 'private · nothing captured',
    privIdleDetail: 'No target bound, so no screen content is being captured.',
    pausedTitle: 'Agent actions are paused.',
    pausedHint: 'Re-bind with gui_bind_session to re-authorize.',
    connection: 'Connection',
    agent: 'Agent',
    agentWaiting: 'Waiting for agent',
    agentConnected: 'connected agent (set from MCP initialize)',
    agentNone: 'no MCP client has initialized yet',
    mode: 'Mode',
    modes: { 'dry-run': 'dry-run', background: 'background', drive: 'drive', guide: 'guide' },
    target: 'Target',
    targetNone: 'No target bound',
    untitled: '(untitled)',
    drive: 'Drive',
    driveOn: 'Allow Drive: ON',
    driveOff: 'Allow Drive: OFF',
    workspace: 'Workspace',
    guardBehind: 'Behind',
    guardSplit: 'Split',
    guardOff: 'Off',
    stop: 'STOP',
    showNumbers: 'Number controls',
    hideNumbers: 'Hide',
    activity: 'Recent activity',
    noActivity: 'No activity yet.',
    noBadges: 'no numbered badges',
    badgesLeft: (n, s) => `${n} badges · ${s}s left`,
    active: 'active',
    stopped: 'stopped',
    pendingApproval: 'approval waiting',
    mcpPrefix: 'MCP HTTP: ',
    mcpOff: 'MCP HTTP: off',
    tabRules: (n) => `App Rules (${n})`,
    tabDefaults: 'Defaults',
    tabGeneral: 'General',
    rulesHead: 'Per-app / window rules (top-to-bottom priority)',
    rulesTip: 'Clicking "Always allow in this app" in an approval popup also saves a rule here.',
    newRule: '+ Add rule',
    fillCurrent: 'Current',
    fApp: 'Target app',
    fTitle: 'Window title contains (optional)',
    fMatcher: 'Match',
    fAction: 'Action',
    fKw: 'Button name contains',
    fGuard: 'App workspace override (optional)',
    addSubmit: 'Add & apply',
    cancel: 'Cancel',
    rulesEmpty: 'No app rules yet. Click "+ Add rule" above or pick a starter template:',
    tplWechat: '+ Allow WeChat Send',
    tplCheckout: '+ Confirm Edge Checkout',
    tplPaint: '+ Paint 3D Split-Screen',
    matchers: {
      send: 'Send/Reply',
      any_click: 'Any click',
      control_name: 'Button',
      delete: 'Delete',
      payment: 'Payment',
      shortcut: 'Shortcut',
    },
    actions: { allow: 'Allow', confirm: 'Confirm', deny: 'Deny' },
    guards: { behind: 'Behind', split: 'Split', off: 'Off' },
    allApps: 'Any app',
    titleBadge: (s) => `title~"${s}"`,
    presets: 'Quick presets (fallback when no app rule matches)',
    presetBalanced: 'Balanced',
    presetSafeSend: 'Confirm Send',
    presetStrict: 'Strict',
    rules: 'Global default confirmation rules',
    optPayment: 'Payment / Transfer / Checkout',
    subPayment: 'pay, buy, checkout, transfer, 支付, 转账…',
    optDelete: 'Delete / Erase / Format',
    subDelete: 'delete, remove, format, Shift+Delete, 删除, 清空…',
    optSend: 'Send / Reply / Publish',
    subSend: 'send, submit, reply, publish, 发送, 回复…',
    optShortcuts: 'High-risk system shortcuts',
    subShortcuts: 'Alt+F4, Win+*, Ctrl+Shift+Esc',
    optNormal: 'Ordinary clicks (press #N)',
    subNormal: 'Uncheck to run regular button/link clicks without a popup',
    ruleFloor: 'Hard safety floor: password fields and Ctrl+Alt+Delete are always blocked.',
    prefs: 'Workspace & interaction',
    prefLang: 'Language / 界面语言',
    prefGuard: 'Default Workspace Guard',
    prefTimeout: 'Approval timeout (s)',
    prefTol: 'Drive takeover tolerance',
    saveBtn: 'Save general',
    resetBtn: 'Reset all',
    stopNotice: (c, k) => `Stopped: cancelled ${c} approval(s), released ${k} held key(s).`,
    numbersShown: (n) => `Showing ${n} numbered control(s) for 20 s.`,
    numbersEmpty: 'No interactive controls found to number.',
    driveEnabledMsg: 'Drive mode allowed (mouse/keyboard). Move mouse or press Esc twice to take over anytime.',
    driveDisabledMsg: 'Drive mode disabled (held input released).',
    guardHints: {
      behind: 'Workspace Guard: Behind — target stays un-maximized behind your active window and never steals focus.',
      split: 'Workspace Guard: Split — active window on the left, target tiled on the right (never maximized).',
      off: 'Workspace Guard: Off — target window may maximize or take foreground.',
    },
    savedMsg: 'Settings saved and applied.',
    resetMsg: 'All defaults restored and applied.',
    needKw: 'Please enter a button keyword for "Button name contains".',
    noBoundApp: 'No bound window yet; type an executable name directly (e.g. WeChat.exe).',
    ruleAdded: 'Rule added and applied.',
  },
};

let lang = 'zh';
let noticeTimer = null;
let driveConsent = false;
let workspaceGuard = 'behind';
let settingsOpen = false;
let activeTab = 'rules';
let currentBoundExe = '';
let settingsCache = null;

function t() { return I18N[lang] || I18N.zh; }

function applyStaticLabels() {
  const L = t();
  document.documentElement.lang = lang === 'en' ? 'en' : 'zh-CN';
  setText('app-title', L.appTitle);
  setText('toggle-settings', settingsOpen ? L.settingsBack : L.settingsOpen);
  setText('lbl-privacy', L.privacyTitle);
  setText('lbl-paused-title', L.pausedTitle);
  setText('lbl-paused-hint', L.pausedHint);
  setText('lbl-connection', L.connection);
  setText('lbl-agent', L.agent);
  setText('lbl-mode', L.mode);
  setText('lbl-target', L.target);
  setText('lbl-drive', L.drive);
  setText('lbl-workspace', L.workspace);
  setText('guard-behind', L.guardBehind);
  setText('guard-split', L.guardSplit);
  setText('guard-off', L.guardOff);
  setText('stop', L.stop);
  setText('show-numbers', L.showNumbers);
  setText('hide-numbers', L.hideNumbers);
  setText('lbl-activity', L.activity);

  const ruleCount = (settingsCache?.approval_policy?.app_rules || []).length;
  setText('tab-rules', L.tabRules(ruleCount));
  setText('tab-defaults', L.tabDefaults);
  setText('tab-general', L.tabGeneral);
  setText('lbl-rules-head', L.rulesHead);
  setText('lbl-rules-tip', L.rulesTip);
  setText('btn-new-rule', L.newRule);
  setText('rule-fill-current', L.fillCurrent);
  setText('lbl-f-app', L.fApp);
  setText('lbl-f-title', L.fTitle);
  setText('lbl-f-matcher', L.fMatcher);
  setText('lbl-f-action', L.fAction);
  setText('lbl-f-kw', L.fKw);
  setText('lbl-f-guard', L.fGuard);
  setText('rule-add-submit', L.addSubmit);
  setText('rule-add-cancel', L.cancel);
  setText('lbl-rules-empty', L.rulesEmpty);
  setText('tpl-wechat', L.tplWechat);
  setText('tpl-checkout', L.tplCheckout);
  setText('tpl-paint', L.tplPaint);

  setText('lbl-presets', L.presets);
  setText('preset-balanced', L.presetBalanced);
  setText('preset-safe-send', L.presetSafeSend);
  setText('preset-strict', L.presetStrict);
  setText('lbl-rules', L.rules);
  setText('lbl-opt-payment', L.optPayment);
  setText('sub-opt-payment', L.subPayment);
  setText('lbl-opt-delete', L.optDelete);
  setText('sub-opt-delete', L.subDelete);
  setText('lbl-opt-send', L.optSend);
  setText('sub-opt-send', L.subSend);
  setText('lbl-opt-shortcuts', L.optShortcuts);
  setText('sub-opt-shortcuts', L.subShortcuts);
  setText('lbl-opt-normal', L.optNormal);
  setText('sub-opt-normal', L.subNormal);
  setText('lbl-rule-floor', L.ruleFloor);
  setText('lbl-prefs', L.prefs);
  setText('lbl-pref-lang', L.prefLang);
  setText('lbl-pref-guard', L.prefGuard);
  setText('lbl-pref-timeout', L.prefTimeout);
  setText('lbl-pref-tol', L.prefTol);
  setText('settings-save', L.saveBtn);
  setText('settings-reset', L.resetBtn);
}

function notice(text, isError) {
  const el = $('conn-error');
  el.textContent = text;
  el.className = isError ? 'notice error' : 'notice';
  clearTimeout(noticeTimer);
  noticeTimer = setTimeout(() => el.classList.add('hidden'), 4500);
}

function fmtTime(at) {
  try { return new Date(at).toLocaleTimeString([], { hour12: false }); } catch { return ''; }
}

function render(s) {
  const nextLang = s.language === 'en' ? 'en' : 'zh';
  if (nextLang !== lang) {
    lang = nextLang;
    applyStaticLabels();
  }
  const L = t();
  const st = s.state || {};

  setText('agent', st.active_agent || L.agentWaiting);
  setText('agent-state', st.active_agent ? L.agentConnected : L.agentNone);
  const rawMode = st.mode || 'dry-run';
  setText('mode', L.modes[rawMode] || rawMode);
  const modeEl = $('mode');
  if (modeEl.dataset.mode !== rawMode) modeEl.dataset.mode = rawMode;

  if (st.bound_process) {
    const b = st.bound_process;
    const exe = String(b.executable || '').split(/[\\/]/).pop() || b.executable || '';
    currentBoundExe = exe;
    setText('target', exe + ' — ' + (b.window_title || L.untitled));
    setText('target-sub', 'PID ' + b.pid);
  } else {
    currentBoundExe = '';
    setText('target', L.targetNone);
    setText('target-sub', '');
  }

  driveConsent = !!s.drive_consent;
  const driveBtn = $('toggle-drive');
  if (driveBtn) {
    driveBtn.textContent = driveConsent ? L.driveOn : L.driveOff;
    driveBtn.className = driveConsent ? 'pill pill-warn' : 'btn-ghost';
  }

  workspaceGuard = s.workspace_guard || 'behind';
  for (const mode of ['behind', 'split', 'off']) {
    const btn = $('guard-' + mode);
    if (!btn) continue;
    btn.classList.toggle('active', workspaceGuard === mode);
    btn.classList.toggle('active-off', workspaceGuard === 'off' && mode === 'off');
  }

  const priv = $('privacy');
  if (st.capture_scope === 'screen') {
    priv.className = 'pill pill-warn';
    setText('privacy', L.privScreen);
    setText('privacy-detail', L.privScreenDetail);
  } else if (st.bound_process) {
    priv.className = 'pill pill-ok';
    setText('privacy', L.privBound);
    setText('privacy-detail', L.privBoundDetail);
  } else {
    priv.className = 'pill pill-idle';
    setText('privacy', L.privIdle);
    setText('privacy-detail', L.privIdleDetail);
  }

  if (st.paused) {
    $('session').className = 'pill pill-danger';
    setText('session', L.stopped);
    $('paused-banner').classList.remove('hidden');
    setText('pause-reason', st.pause_reason || '');
  } else {
    $('session').className = 'pill pill-ok';
    setText('session', L.active);
    $('paused-banner').classList.add('hidden');
  }

  const pf = $('pending-flag');
  if (s.approval_pending) {
    pf.className = 'pill pill-warn';
    setText('pending-flag', L.pendingApproval);
  } else {
    pf.className = 'hidden';
  }

  setText('mcp', s.mcp ? L.mcpPrefix + s.mcp : L.mcpOff);

  const nums = s.numbers || [];
  setText(
    'numbers-info',
    nums.length > 0 ? L.badgesLeft(nums.length, Math.ceil((s.numbers_remaining_ms || 0) / 1000)) : L.noBadges
  );

  const list = $('activity');
  list.replaceChildren();
  const acts = (s.activity || []).slice(-12).reverse();
  if (acts.length === 0) {
    const li = document.createElement('li');
    li.className = 'muted';
    li.textContent = L.noActivity;
    list.appendChild(li);
  }
  for (const a of acts) {
    const li = document.createElement('li');
    const tEl = document.createElement('span');
    tEl.className = 'act-time';
    tEl.textContent = fmtTime(a.at);
    const kEl = document.createElement('span');
    kEl.className = 'act-kind';
    kEl.textContent = String(a.kind || '');
    const xEl = document.createElement('span');
    xEl.className = 'act-text';
    xEl.textContent = String(a.text || '');
    li.append(tEl, kEl, xEl);
    list.appendChild(li);
  }
}

async function refresh() {
  try {
    const s = await invoke('companion_state');
    if (s) render(s);
  } catch (e) {
    notice(String(e), true);
  }
}

// ---- Settings logic ----

function switchTab(tab) {
  activeTab = tab;
  for (const name of ['rules', 'defaults', 'general']) {
    $('tab-' + name).classList.toggle('active', name === tab);
    $('panel-' + name).classList.toggle('hidden', name !== tab);
  }
}

function renderRulesList() {
  const L = t();
  const rules = settingsCache?.approval_policy?.app_rules || [];
  setText('tab-rules', L.tabRules(rules.length));
  const ul = $('rules-list');
  ul.replaceChildren();
  $('rules-empty').classList.toggle('hidden', rules.length > 0);

  rules.forEach((r, idx) => {
    const li = document.createElement('li');
    li.className = 'rule-item' + (r.enabled ? '' : ' rule-disabled');

    const toggle = document.createElement('input');
    toggle.type = 'checkbox';
    toggle.checked = !!r.enabled;
    toggle.addEventListener('change', async () => {
      r.enabled = toggle.checked;
      await persistSettings(L.savedMsg);
    });

    const body = document.createElement('div');
    body.className = 'rule-body';

    const top = document.createElement('div');
    top.className = 'rule-top';
    const appSpan = document.createElement('strong');
    appSpan.textContent = (!r.app || r.app === '*') ? L.allApps : r.app;
    top.appendChild(appSpan);

    const actPill = document.createElement('span');
    actPill.className = 'rule-pill rule-act-' + (r.action || 'confirm');
    actPill.textContent = L.actions[r.action] || r.action;
    top.appendChild(actPill);

    if (r.workspace_guard) {
      const gPill = document.createElement('span');
      gPill.className = 'rule-pill rule-guard';
      gPill.textContent = L.guards[r.workspace_guard] || r.workspace_guard;
      top.appendChild(gPill);
    }

    const sub = document.createElement('div');
    sub.className = 'rule-sub';
    const parts = [];
    if (r.title_contains) parts.push(L.titleBadge(r.title_contains));
    if (r.matcher === 'control_name') {
      parts.push(`${L.matchers.control_name}「${r.keyword}」`);
    } else {
      parts.push(L.matchers[r.matcher] || r.matcher);
    }
    sub.textContent = parts.join(' · ');

    body.append(top, sub);

    const ctrls = document.createElement('div');
    ctrls.className = 'rule-ctrls';
    if (idx > 0) {
      const up = document.createElement('button');
      up.className = 'btn-tiny';
      up.textContent = '↑';
      up.title = lang === 'en' ? 'Move up (higher priority)' : '上移（提高优先级）';
      up.addEventListener('click', async () => {
        const arr = settingsCache.approval_policy.app_rules;
        [arr[idx - 1], arr[idx]] = [arr[idx], arr[idx - 1]];
        await persistSettings(L.savedMsg);
      });
      ctrls.appendChild(up);
    }
    const del = document.createElement('button');
    del.className = 'btn-tiny btn-tiny-del';
    del.textContent = '×';
    del.title = lang === 'en' ? 'Delete rule' : '删除规则';
    del.addEventListener('click', async () => {
      settingsCache.approval_policy.app_rules.splice(idx, 1);
      await persistSettings(L.savedMsg);
    });
    ctrls.appendChild(del);

    li.append(toggle, body, ctrls);
    ul.appendChild(li);
  });
}

function populateSettings(view) {
  settingsCache = JSON.parse(JSON.stringify((view && view.settings) || {}));
  if (!settingsCache.approval_policy) settingsCache.approval_policy = {};
  if (!Array.isArray(settingsCache.approval_policy.app_rules)) settingsCache.approval_policy.app_rules = [];
  const p = settingsCache.approval_policy;
  lang = settingsCache.language === 'en' ? 'en' : 'zh';
  applyStaticLabels();

  $('opt-payment').checked = p.confirm_payment !== false;
  $('opt-delete').checked = p.confirm_delete !== false;
  $('opt-send').checked = p.confirm_send !== false;
  $('opt-shortcuts').checked = p.confirm_shortcuts !== false;
  $('opt-normal-click').checked = p.confirm_normal_click !== false;

  $('opt-lang').value = lang;
  $('opt-guard').value = settingsCache.workspace_guard || 'behind';
  $('opt-timeout-s').value = String(Math.round((settingsCache.approval_timeout_ms || 20000) / 1000));
  $('opt-tolerance').value = settingsCache.pointer_tolerance || 'standard';
  if (view && view.settings_file) setText('settings-path', view.settings_file);

  renderRulesList();
}

async function persistSettings(msg) {
  if (!settingsCache) return;
  try {
    const view = await invoke('companion_save_settings', { settings: settingsCache });
    populateSettings(view);
    if (msg) notice(msg, false);
  } catch (e) {
    notice(String(e), true);
  }
}

async function setSettingsOpen(open) {
  settingsOpen = open;
  $('status-view').classList.toggle('hidden', open);
  $('settings-view').classList.toggle('hidden', !open);
  setText('toggle-settings', open ? t().settingsBack : t().settingsOpen);
  if (open) {
    try {
      const view = await invoke('companion_get_settings');
      populateSettings(view);
      switchTab(activeTab);
    } catch (e) {
      notice(String(e), true);
    }
  } else {
    $('rule-form').classList.add('hidden');
    await refresh();
  }
}

async function addRuleObj(rule) {
  if (!settingsCache) return;
  const list = settingsCache.approval_policy.app_rules;
  list.unshift({
    id: 'r-' + Date.now().toString(36) + '-' + Math.floor(Math.random() * 1000),
    enabled: true,
    app: rule.app || '*',
    title_contains: rule.title_contains || '',
    matcher: rule.matcher || 'any_click',
    keyword: rule.keyword || '',
    action: rule.action || 'confirm',
    workspace_guard: rule.workspace_guard || null,
  });
  await persistSettings(t().ruleAdded);
}

// ---- Event bindings ----

$('stop').addEventListener('click', async () => {
  try {
    const out = await invoke('companion_stop');
    notice(t().stopNotice(out.cancelled_approvals, (out.released_keys || []).length), false);
    await refresh();
  } catch (e) { notice(String(e), true); }
});

$('show-numbers').addEventListener('click', async () => {
  try {
    const badges = await invoke('numbered_show');
    notice(badges.length > 0 ? t().numbersShown(badges.length) : t().numbersEmpty, badges.length === 0);
    await refresh();
  } catch (e) { notice(String(e), true); }
});

$('hide-numbers').addEventListener('click', async () => {
  try { await invoke('numbered_hide'); await refresh(); } catch (e) { notice(String(e), true); }
});

$('toggle-drive').addEventListener('click', async () => {
  try {
    const enabled = await invoke('companion_set_drive_consent', { enabled: !driveConsent });
    notice(enabled ? t().driveEnabledMsg : t().driveDisabledMsg, false);
    await refresh();
  } catch (e) { notice(String(e), true); }
});

for (const mode of ['behind', 'split', 'off']) {
  $('guard-' + mode).addEventListener('click', async () => {
    try {
      const applied = await invoke('companion_set_workspace_guard', { guard: mode });
      notice(t().guardHints[applied] || applied, false);
      await refresh();
    } catch (e) { notice(String(e), true); }
  });
}

$('toggle-settings').addEventListener('click', () => setSettingsOpen(!settingsOpen));
for (const tab of ['rules', 'defaults', 'general']) {
  $('tab-' + tab).addEventListener('click', () => switchTab(tab));
}

$('btn-new-rule').addEventListener('click', () => {
  const form = $('rule-form');
  form.classList.toggle('hidden');
  if (!form.classList.contains('hidden')) {
    if (!$('rule-app').value && currentBoundExe) $('rule-app').value = currentBoundExe;
    $('rule-app').focus();
  }
});

$('rule-add-cancel').addEventListener('click', () => $('rule-form').classList.add('hidden'));

$('rule-fill-current').addEventListener('click', () => {
  if (currentBoundExe) {
    $('rule-app').value = currentBoundExe;
  } else {
    notice(t().noBoundApp, true);
  }
});

$('rule-matcher').addEventListener('change', () => {
  $('rule-kw-row').classList.toggle('hidden', $('rule-matcher').value !== 'control_name');
});

$('rule-add-submit').addEventListener('click', async () => {
  const matcher = $('rule-matcher').value;
  const kw = $('rule-keyword').value.trim();
  if (matcher === 'control_name' && !kw) {
    notice(t().needKw, true);
    return;
  }
  await addRuleObj({
    app: $('rule-app').value.trim() || '*',
    title_contains: $('rule-title').value.trim(),
    matcher,
    keyword: matcher === 'control_name' ? kw : '',
    action: $('rule-action').value,
    workspace_guard: $('rule-guard').value || null,
  });
  $('rule-title').value = '';
  $('rule-keyword').value = '';
  $('rule-guard').value = '';
  $('rule-form').classList.add('hidden');
});

$('tpl-wechat').addEventListener('click', () => addRuleObj({
  app: 'WeChat.exe', matcher: 'send', action: 'allow',
}));
$('tpl-checkout').addEventListener('click', () => addRuleObj({
  app: 'msedge.exe', title_contains: '收银台', matcher: 'any_click', action: 'confirm',
}));
$('tpl-paint').addEventListener('click', () => addRuleObj({
  app: 'PaintStudio.View.exe', matcher: 'any_click', action: 'allow', workspace_guard: 'split',
}));

// Global default presets & checkboxes (instant save)
async function applyDefaultFlags(flags) {
  if (!settingsCache) return;
  Object.assign(settingsCache.approval_policy, flags);
  await persistSettings(t().savedMsg);
}

$('preset-balanced').addEventListener('click', () => applyDefaultFlags({
  confirm_payment: true, confirm_delete: true, confirm_send: false, confirm_shortcuts: true, confirm_normal_click: false,
}));
$('preset-safe-send').addEventListener('click', () => applyDefaultFlags({
  confirm_payment: true, confirm_delete: true, confirm_send: true, confirm_shortcuts: true, confirm_normal_click: false,
}));
$('preset-strict').addEventListener('click', () => applyDefaultFlags({
  confirm_payment: true, confirm_delete: true, confirm_send: true, confirm_shortcuts: true, confirm_normal_click: true,
}));

const FLAG_MAP = [
  ['opt-payment', 'confirm_payment'],
  ['opt-delete', 'confirm_delete'],
  ['opt-send', 'confirm_send'],
  ['opt-shortcuts', 'confirm_shortcuts'],
  ['opt-normal-click', 'confirm_normal_click'],
];
for (const [id, key] of FLAG_MAP) {
  $(id).addEventListener('change', () => applyDefaultFlags({ [key]: $(id).checked }));
}

$('settings-save').addEventListener('click', async () => {
  if (!settingsCache) return;
  const timeoutSec = Math.min(60, Math.max(3, Number($('opt-timeout-s').value) || 20));
  settingsCache.language = $('opt-lang').value === 'en' ? 'en' : 'zh';
  settingsCache.workspace_guard = $('opt-guard').value || 'behind';
  settingsCache.approval_timeout_ms = timeoutSec * 1000;
  settingsCache.pointer_tolerance = $('opt-tolerance').value || 'standard';
  await persistSettings(t().savedMsg);
});

$('settings-reset').addEventListener('click', async () => {
  try {
    const view = await invoke('companion_reset_settings');
    populateSettings(view);
    notice(t().resetMsg, false);
  } catch (e) { notice(String(e), true); }
});

weakLog('main-ready');
function weakLog(event) {
  try { invoke('ui_log', { event, detail: null }); } catch { /* ignore */ }
}

applyStaticLabels();
refresh();
setInterval(refresh, 400);
