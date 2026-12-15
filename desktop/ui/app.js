(() => {
  'use strict';

  const tauri = window.__TAURI__;
  const invoke = (...args) => tauri.core.invoke(...args);
  const openUrl = (url) => tauri.opener.openUrl(url);
  const revealPath = (path) => tauri.opener.revealItemInDir(path);
  const $ = (selector) => document.querySelector(selector);
  const dashboard = window.Splat3Dashboard;
  const records = window.Splat3Records;
  const analysis = window.Splat3Analysis;
  const cards = window.Splat3OverlayCard;

  // Windows 上换成系统自己的叫法：凭据管理器、系统托盘、文件资源管理器。
  if (/Windows/i.test(navigator.userAgent)) {
    document.querySelectorAll('[data-windows]').forEach((node) => {
      node.textContent = node.dataset.windows;
    });
  }

  // 鼠标点开的下拉框也算 :focus-visible，不改选项就关掉菜单、或者筛选后重新聚焦时，焦点框会一直留着。
  // 记下最近一次用的是鼠标还是键盘；用鼠标时样式里不给下拉框画焦点框，按键后再画。
  const setInput = (mode) => {
    if (document.documentElement.dataset.input !== mode) document.documentElement.dataset.input = mode;
  };
  document.addEventListener('pointerdown', () => setInput('pointer'), true);
  document.addEventListener('keydown', (event) => {
    if (!event.metaKey && !event.ctrlKey && !event.altKey) setInput('keyboard');
  }, true);

  const VIEWS = {
    overview: ['总览', '近期状态、战力走势与常用配置概览。'],
    battles: ['对战', '各规则表现、连胜连败胜率、击倒与死亡分布及对局时长统计。'],
    weapons: ['武器', '各武器表现、挑战战力，以及对手武器、副武器与特殊武器统计。'],
    stages: ['场地', '各场地胜率、近期轮换记录与武器表现。'],
    salmon: ['鲑鱼跑', '各期打工、评级表现、头目鲑鱼、特殊波次、个人贡献与累计击倒数量。'],
    log: ['对战记录', '全部对局记录，点击任意记录查看详情。'],
    obs: ['其他工具', '用于直播推流的 OBS 数据卡片等附加工具。'],
    settings: ['设置', '账号管理、界面模式、数据导出、网络代理、日志目录与开机启动。'],
  };
  const VIEW_KEY = 'splat3-view';
  const APP_MODE_KEY = 'splat3-app-mode';
  const SIMPLE_VIEWS = ['obs', 'settings'];
  const OBS_SELECTION_KEY = 'splat3-obs-card-selection';
  const OBS_TRANSPARENCY_KEY = 'splat3-obs-card-transparency';
  // 卡片默认背景 #383838（overlay-card.css），透明度只改它的 alpha。
  const OBS_CARD_RGB = '56, 56, 56';
  const OBS_EMPTY = {
    overlay: '登录并同步历史后显示最近活动卡片。',
    'bankara-match': '同步蛮颓开放或挑战记录后显示最近比赛。',
    'x-match': '同步 X 比赛记录后显示最近比赛。',
    'salmon-run': '同步打工历史后显示鲑鱼跑卡片。',
    'defeat-counts': '同步鲑鱼跑记录后显示累计击倒数。',
    'current-defeat-counts': '同步打工历史后显示本期击倒数。',
  };

  const app = {
    mode: 'standard',
    view: 'overview',
    accounts: [],
    accountsLoaded: false,
    accountPlayer: null,
    activeAccountId: null,
    facts: { accountId: null, status: 'idle', error: null, loadedAt: 0 },
    lastCompletedSyncAt: null,
    lastStoppedSync: null,
    syncStatus: null,
    authorizing: false,
    authError: null,
    // 最近一次获取 SplatNet 权限失败的账号和原因，页面顶部的账号提醒用；重试或获取成功后清掉。
    authFailure: null,
    serviceOrigin: null,
    serviceRunning: false,
    obs: { catalog: [], selected: ['overlay'], active: 'overlay', copiedUrl: null, copiedCss: null, transparency: 0, states: null, latest: null, dataError: false },
  };
  const share = window.Splat3Share.init(() => {
    const data = dashboard.records();
    return {
      data,
      view: app.view,
      mode: data.mode,
      name: app.accountPlayer?.name || app.accounts.find((account) => account.account_id === app.activeAccountId)?.display_name || '',
      // 打工分享图的救援图标按物种区分，取 OBS 预览已经读到的最近一场打工。
      species: app.obs.states?.overlay?.salmon_run?.species ?? null,
    };
  }, { invoke, revealPath });
  let factsRequest = 0;
  let overlayRequest = 0;

  function el(tag, props = {}, children = []) {
    const node = document.createElement(tag);
    for (const [key, value] of Object.entries(props)) {
      if (key === 'text') node.textContent = value;
      else if (key === 'class') node.className = value;
      else node.setAttribute(key, value);
    }
    for (const child of [].concat(children)) if (child != null) node.append(child);
    return node;
  }
  // 原生 append / replaceChildren 会把 null 写成文字，先过滤掉空项。
  const present = (...items) => items.filter((item) => item != null);
  const pad2 = (value) => String(value).padStart(2, '0');
  const fmtClock = (ms) => { const d = new Date(ms); return `${pad2(d.getHours())}:${pad2(d.getMinutes())}`; };

  const message = $('#message');
  const messageText = $('#message-text');
  const messageReveal = $('#message-reveal');
  const messageClose = $('#message-close');
  let messagePath = null;
  // 传入 path 时提示后面带「在访达中显示」，例如导出完成后打开导出文件所在的文件夹。
  // 错误提示会一直留着，右侧带关闭按钮。
  function setMessage(value, error = false, path = null) {
    message.setAttribute('role', error ? 'alert' : 'status');
    message.setAttribute('aria-live', error ? 'assertive' : 'polite');
    messageText.textContent = value;
    message.title = value;
    const motionHelper = typeof window !== 'undefined' ? window.Splat3Motion : null;
    if (value) {
      if (motionHelper) motionHelper.showElement(message);
      else message.hidden = false;
    } else if (motionHelper) {
      void motionHelper.hideElement(message);
    } else {
      message.hidden = true;
    }
    message.classList.toggle('is-error', error);
    messagePath = path;
    messageReveal.hidden = !path;
    messageClose.hidden = !error;
    if (value && error) message.scrollIntoView({ block: 'nearest' });
  }
  messageClose.addEventListener('click', () => setMessage(''));

  // 登录和授权失败的原始错误偏技术化：归纳成一句原因和下一步怎么做，原始信息放在「详细信息」里。
  // relogin 表示 Nintendo 登录本身已失效或这次登录链接用不了，需要重新走登录流程。
  function explainAuthError(raw) {
    const text = String(raw ?? '').trim();
    // 自动刷新失败时后端在前面套了一句通用的“请检查网络”，按里面真正的原因归类。
    const probe = text.replace(/^SplatNet token 自动刷新失败，请检查网络或稍后重试：/, '').toLowerCase();
    const has = (...keys) => keys.some((key) => probe.includes(key.toLowerCase()));
    if (has('另一个 Nintendo 账号')) {
      return { summary: '登录的不是同一个 Nintendo 账号', hint: '请在浏览器中切换为要重新登录的账号后再试。', relogin: true };
    }
    if (has('已失效，请重新登录', '登录状态已失效', '需要重新登录', '本地登录信息已损坏', 'session token 已失效')) {
      return { summary: 'Nintendo 登录状态已失效', hint: '需要重新登录 Nintendo 账号才能继续同步，本地已保存的数据不受影响。', relogin: true };
    }
    if (has('请粘贴 Nintendo', 'relative url', 'invalid url', 'empty host', 'missing state', 'missing session token code', 'empty session token code')) {
      return { summary: '粘贴的链接不正确', hint: '请在 Nintendo 登录页右键点击“选择此人”按钮，选择“复制链接地址”，再重新获取登录链接后粘贴。', relogin: true };
    }
    if (has('state did not match', 'no nintendo login is pending')) {
      return { summary: '登录链接已过期或不是本次登录生成的', hint: '每个登录链接只能使用一次，请重新获取登录链接后再试。', relogin: true };
    }
    if (has('Nintendo session') && has('invalid_grant', 'HTTP 400')) {
      return { summary: '登录链接已过期或已被使用', hint: '请重新获取登录链接，并在完成登录后尽快粘贴。', relogin: true };
    }
    if (has('尚未使用 Splatoon 3 在线服务')) {
      return { summary: '该账号还没有使用过 Splatoon 3 在线服务', hint: '请先在 Switch 上用这个账号进入 Splatoon 3 并连接一次网络后再试。' };
    }
    if (has('Membership', '9403')) {
      return { summary: 'Nintendo Switch Online 会员可能已过期', hint: '请确认账号的 Nintendo Switch Online 会员仍然有效后再试。' };
    }
    if (has('HTTP 429', 'rate limit', 'too many')) {
      return { summary: '请求过于频繁', hint: '认证服务暂时限制了请求，请等待几分钟后再试。' };
    }
    if (has('代理')) {
      return { summary: '网络代理无法使用', hint: '请在设置中检查网络代理地址和端口，或暂时关闭代理后再试。' };
    }
    if (has('f 参数服务', 'nxapi')) {
      return { summary: '第三方认证服务（nxapi）暂时不可用', hint: '这通常是服务端临时故障或网络问题，请稍后重试；网络受限时可在设置中配置代理。' };
    }
    if (has('请求失败', 'request failed', '连接', 'timed out', 'timeout', 'error sending request', 'dns', 'network', '网络')) {
      return { summary: '网络连接失败', hint: '请检查网络连接，网络受限时可在设置中配置代理后重试。' };
    }
    if (has('HTTP 5')) {
      return { summary: '服务暂时不可用', hint: 'Nintendo 或认证服务返回了服务器错误，请稍后重试。' };
    }
    return { summary: '授权未能完成', hint: '请稍后重试；多次失败时可在设置中打开日志目录查看详细原因。' };
  }
  // 原因、下一步和可展开的原始错误，账号提醒和登录提示共用。
  function authErrorContent(title, raw) {
    const info = explainAuthError(raw);
    const detail = String(raw ?? '').trim();
    return {
      info,
      nodes: present(
        el('strong', { class: 'alert-title', text: title }),
        el('span', { class: 'alert-body', text: `${info.summary}。${info.hint}` }),
        detail ? el('details', { class: 'alert-detail' }, [el('summary', { text: '详细信息' }), el('code', { text: detail })]) : null,
      ),
    };
  }
  messageReveal.addEventListener('click', async () => {
    if (!messagePath) return;
    try {
      await revealPath(messagePath);
    } catch (error) {
      setMessage(`无法打开所在位置：${String(error)}`, true);
    }
  });

  // 关闭窗口：第一次询问是否在后台运行，之后直接在后台运行。
  const closePrompt = $('#background-close-prompt');
  let closePromptAcknowledged = false;
  try {
    closePromptAcknowledged = localStorage.getItem('splat3-close-prompt-acknowledged') === 'true';
  } catch {}
  function acknowledgeClosePrompt() {
    closePromptAcknowledged = true;
    try {
      localStorage.setItem('splat3-close-prompt-acknowledged', 'true');
    } catch {}
  }
  const motion = window.Splat3Motion;
  motion.setupDialog(closePrompt);
  tauri.event.listen('main-close-requested', async () => {
    if (closePrompt.open) return;
    if (closePromptAcknowledged) {
      try {
        await invoke('hide_main_window');
      } catch (error) {
        setMessage(`隐藏主窗口失败：${String(error)}`, true);
      }
      return;
    }
    closePrompt.showModal();
  }).catch((error) => setMessage(`初始化窗口关闭提示失败：${String(error)}`, true));
  $('#cancel-close').addEventListener('click', () => motion.closeDialog(closePrompt));
  $('#hide-to-background').addEventListener('click', async () => {
    acknowledgeClosePrompt();
    await motion.closeDialog(closePrompt);
    try {
      await invoke('hide_main_window');
    } catch (error) {
      setMessage(`隐藏主窗口失败：${String(error)}`, true);
    }
  });
  $('#exit-from-close').addEventListener('click', async () => {
    acknowledgeClosePrompt();
    await motion.closeDialog(closePrompt);
    try {
      await invoke('exit_app');
    } catch (error) {
      setMessage(`退出应用失败：${String(error)}`, true);
    }
  });

  // 外观
  const themeSwitch = $('#theme-switch');
  const themeCycle = $('#theme-cycle');
  const THEME_CHOICES = ['system', 'light', 'dark'];
  const THEME_LABELS = { system: '外观：系统', light: '外观：浅色', dark: '外观：深色' };
  const THEME_SHORT = { system: '系统', light: '浅色', dark: '深色' };
  const THEME_ICONS = {
    system: '<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 3a9 9 0 0 1 0 18z" fill="currentColor" stroke="none"/></svg>',
    light: '<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="4"/><path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41"/></svg>',
    dark: '<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z"/></svg>',
  };
  function applyThemeChoice(choice) {
    try {
      if (choice === 'system') localStorage.removeItem('splat3-theme');
      else localStorage.setItem('splat3-theme', choice);
    } catch {}
    if (choice === 'system') document.documentElement.removeAttribute('data-theme');
    else document.documentElement.setAttribute('data-theme', choice);
  }
  function syncThemeSwitch() {
    const choice = document.documentElement.getAttribute('data-theme') || 'system';
    for (const button of themeSwitch.querySelectorAll('button[data-theme-choice]')) {
      button.setAttribute('aria-pressed', String(button.getAttribute('data-theme-choice') === choice));
    }
    if (themeCycle) {
      if (app.mode === 'simple') {
        themeCycle.innerHTML = THEME_ICONS[choice] || THEME_ICONS.system;
      } else {
        themeCycle.textContent = THEME_SHORT[choice] || '系统';
      }
      themeCycle.title = `${THEME_LABELS[choice] || '外观：系统'}（点击切换）`;
      themeCycle.setAttribute('aria-label', `${THEME_LABELS[choice] || '外观：系统'}，点击切换`);
    }
  }
  function onThemeChange() {
    dashboard.onThemeChange();
    syncThemeSwitch();
    renderDataView();
  }
  themeSwitch.addEventListener('click', (event) => {
    const button = event.target.closest('button[data-theme-choice]');
    if (!button) return;
    applyThemeChoice(button.getAttribute('data-theme-choice'));
  });
  themeCycle?.addEventListener('click', () => {
    const current = document.documentElement.getAttribute('data-theme') || 'system';
    const next = THEME_CHOICES[(THEME_CHOICES.indexOf(current) + 1) % THEME_CHOICES.length];
    applyThemeChoice(next);
  });
  new MutationObserver(onThemeChange).observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });
  matchMedia('(prefers-color-scheme: light)').addEventListener('change', onThemeChange);
  syncThemeSwitch();

  // 极窄窗口（≤ 640px）左侧导航抽屉
  const sidebarEl = $('#sidebar');
  const navBackdrop = $('#nav-backdrop');
  const navDrawerOpen = $('#nav-drawer-open');
  const navDrawerClose = $('#nav-drawer-close');
  function setNavDrawer(open) {
    if (!sidebarEl) return;
    const active = Boolean(open);
    sidebarEl.classList.toggle('is-drawer-open', active);
    navDrawerOpen?.setAttribute('aria-expanded', String(active));
    if (navBackdrop) {
      if (active) motion.showElement(navBackdrop);
      else void motion.hideElement(navBackdrop);
    }
    if (active) {
      requestAnimationFrame(() => motion.syncSegmentedIndicators?.(sidebarEl, { immediate: true }));
      navDrawerClose?.focus();
    }
  }
  navDrawerOpen?.addEventListener('click', () => setNavDrawer(!sidebarEl.classList.contains('is-drawer-open')));
  navDrawerClose?.addEventListener('click', () => { setNavDrawer(false); navDrawerOpen?.focus(); });
  navBackdrop?.addEventListener('click', () => { setNavDrawer(false); navDrawerOpen?.focus(); });
  $('#mobile-account')?.addEventListener('click', () => setNavDrawer(true));
  document.addEventListener('keydown', (event) => {
    if (event.key === 'Escape' && sidebarEl?.classList.contains('is-drawer-open')) {
      setNavDrawer(false);
      navDrawerOpen?.focus();
    }
  });
  matchMedia('(max-width: 640px)').addEventListener('change', (event) => {
    if (!event.matches && sidebarEl?.classList.contains('is-drawer-open')) setNavDrawer(false);
  });

  // 开机启动：开关的状态以系统登录项为准，每次打开设置页时重新读取。
  const autostartToggle = $('#autostart');
  const settingsMessage = $('#settings-message');
  function setSettingsMessage(text, error = Boolean(text)) {
    settingsMessage.textContent = text;
    settingsMessage.hidden = !text;
    settingsMessage.classList.toggle('is-error', Boolean(text) && error);
    settingsMessage.classList.toggle('is-success', Boolean(text) && !error);
  }
  async function refreshAutostart() {
    try {
      autostartToggle.checked = await invoke('get_autostart');
      autostartToggle.disabled = false;
    } catch (error) {
      setSettingsMessage(String(error));
    }
  }
  autostartToggle.addEventListener('change', async () => {
    const enabled = autostartToggle.checked;
    autostartToggle.disabled = true;
    setSettingsMessage('');
    try {
      autostartToggle.checked = await invoke('set_autostart', { enabled });
    } catch (error) {
      autostartToggle.checked = !enabled;
      setSettingsMessage(String(error));
    } finally {
      autostartToggle.disabled = false;
    }
  });

  // 数据导出位置：默认是下载文件夹，「更改」打开系统的文件夹选择窗口。
  const exportDirectory = $('#export-directory');
  const exportDirectoryButton = $('#export-directory-button');
  async function refreshExportDirectory() {
    try {
      exportDirectory.textContent = await invoke('get_export_directory');
    } catch (error) {
      setSettingsMessage(String(error));
    }
  }
  exportDirectoryButton.addEventListener('click', async () => {
    exportDirectoryButton.disabled = true;
    setSettingsMessage('');
    try {
      const directory = await invoke('choose_export_directory');
      if (directory) exportDirectory.textContent = directory;
    } catch (error) {
      setSettingsMessage(String(error));
    } finally {
      exportDirectoryButton.disabled = false;
    }
  });

  const logDirectory = $('#log-directory');
  const openLogDirectoryButton = $('#open-log-directory-button');
  let logDirectoryPath = null;
  async function refreshLogDirectory() {
    logDirectoryPath = null;
    logDirectory.textContent = '读取中…';
    openLogDirectoryButton.disabled = true;
    try {
      logDirectoryPath = await invoke('get_log_directory');
      logDirectory.textContent = logDirectoryPath;
    } catch (error) {
      logDirectory.textContent = '读取失败';
      setSettingsMessage(`读取日志目录失败：${String(error)}`);
    } finally {
      openLogDirectoryButton.disabled = !logDirectoryPath;
    }
  }
  openLogDirectoryButton.addEventListener('click', async () => {
    if (!logDirectoryPath) return;
    openLogDirectoryButton.disabled = true;
    setSettingsMessage('');
    try {
      await invoke('open_log_directory');
    } catch (error) {
      setSettingsMessage(`打开日志目录失败：${String(error)}`);
    } finally {
      openLogDirectoryButton.disabled = !logDirectoryPath;
    }
  });

  // 网络代理：弹窗编辑，保存后更新 Rust 网络客户端和本地设置。
  const proxyDialog = $('#proxy-dialog');
  const proxyEnabled = $('#proxy-enabled');
  const proxyAddress = $('#proxy-address');
  const proxySummary = $('#network-proxy-summary');
  const proxySettingsButton = $('#proxy-settings-button');
  const proxyTestButton = $('#proxy-test-button');
  const proxySaveButton = $('#proxy-save-button');
  const proxyDialogStatus = $('#proxy-dialog-status');
  let proxyBusy = false;

  function renderProxySummary(settings) {
    proxySummary.textContent = settings.enabled
      ? `已启用 · ${settings.address}`
      : '未启用自定义代理';
  }

  function setProxyDialogStatus(text, kind = '') {
    proxyDialogStatus.textContent = text;
    proxyDialogStatus.hidden = !text;
    proxyDialogStatus.classList.toggle('is-error', kind === 'error');
    proxyDialogStatus.classList.toggle('is-success', kind === 'success');
  }

  function updateProxyFormState() {
    proxyAddress.disabled = proxyBusy || !proxyEnabled.checked;
    proxyAddress.required = proxyEnabled.checked;
    proxyEnabled.disabled = proxyBusy;
    proxyTestButton.disabled = proxyBusy || !proxyEnabled.checked || !proxyAddress.value.trim();
    proxySaveButton.disabled = proxyBusy;
    $('#proxy-dialog-cancel').disabled = proxyBusy;
  }

  async function refreshNetworkProxySettings() {
    proxySettingsButton.disabled = true;
    try {
      renderProxySummary(await invoke('get_network_proxy_settings'));
    } catch (error) {
      proxySummary.textContent = '读取失败';
      setSettingsMessage(`读取网络代理设置失败：${String(error)}`);
    } finally {
      proxySettingsButton.disabled = false;
    }
  }

  proxySettingsButton.addEventListener('click', async () => {
    proxySettingsButton.disabled = true;
    setSettingsMessage('');
    setProxyDialogStatus('');
    try {
      const settings = await invoke('get_network_proxy_settings');
      proxyEnabled.checked = settings.enabled;
      proxyAddress.value = settings.address;
      updateProxyFormState();
      proxyDialog.showModal();
      proxyDialog.focus({ preventScroll: true });
    } catch (error) {
      setSettingsMessage(`读取网络代理设置失败：${String(error)}`);
    } finally {
      proxySettingsButton.disabled = false;
    }
  });

  proxyEnabled.addEventListener('change', updateProxyFormState);
  proxyAddress.addEventListener('input', updateProxyFormState);
  motion.setupDialog(proxyDialog, { canClose: () => !proxyBusy });
  $('#proxy-dialog-cancel').addEventListener('click', () => motion.closeDialog(proxyDialog));

  proxyTestButton.addEventListener('click', async () => {
    if (!proxyAddress.reportValidity()) return;
    proxyBusy = true;
    updateProxyFormState();
    setProxyDialogStatus('正在检测代理端口…');
    try {
      const result = await invoke('test_network_proxy', {
        settings: { enabled: true, address: proxyAddress.value },
      });
      setProxyDialogStatus(result, 'success');
    } catch (error) {
      setProxyDialogStatus(String(error), 'error');
    } finally {
      proxyBusy = false;
      updateProxyFormState();
    }
  });

  proxySaveButton.addEventListener('click', async () => {
    if (proxyEnabled.checked && !proxyAddress.reportValidity()) return;
    proxyBusy = true;
    updateProxyFormState();
    setProxyDialogStatus('正在保存…');
    try {
      const settings = await invoke('save_network_proxy_settings', {
        settings: { enabled: proxyEnabled.checked, address: proxyAddress.value },
      });
      renderProxySummary(settings);
      await motion.closeDialog(proxyDialog);
      setSettingsMessage('网络代理设置已保存。', false);
    } catch (error) {
      setProxyDialogStatus(String(error), 'error');
    } finally {
      proxyBusy = false;
      updateProxyFormState();
    }
  });

  // 应用更新：后台发现新版本时提示，点按钮才下载安装并重启，不会自动安装。
  const updateButton = $('#update-button');
  const settingsNav = $('#nav button[data-view="settings"]');
  const update = { version: null, busy: false };
  function renderUpdate(label) {
    updateButton.textContent = label ?? (update.version ? `更新到 ${update.version}` : '检查更新');
    updateButton.className = update.version ? 'button-primary' : 'ghost';
    updateButton.disabled = update.busy;
    settingsNav.classList.toggle('has-update', Boolean(update.version));
  }
  function updateFound(info) {
    update.version = info?.version ?? null;
    if (!update.busy) renderUpdate();
  }
  invoke('get_app_version').then((version) => { $('#app-version').textContent = version; }).catch(() => {});
  tauri.event.listen('update-available', (event) => updateFound(event.payload));
  tauri.event.listen('update-progress', (event) => {
    const { downloaded, total } = event.payload || {};
    renderUpdate(total ? `正在下载 ${Math.min(99, Math.floor((downloaded / total) * 100))}%` : '正在下载…');
  });
  updateButton.addEventListener('click', async () => {
    if (update.busy) return;
    update.busy = true;
    setSettingsMessage('');
    let label;
    try {
      if (update.version) {
        renderUpdate('正在下载…');
        // 安装完成后应用自动重启。
        await invoke('install_update');
      } else {
        renderUpdate('正在检查…');
        const info = await invoke('check_for_update');
        update.version = info?.version ?? null;
        if (!info) label = '已是最新版本';
      }
    } catch (error) {
      setSettingsMessage(String(error));
    } finally {
      update.busy = false;
      renderUpdate(label);
      if (label) setTimeout(() => { if (!update.busy && !update.version) renderUpdate(); }, 3000);
    }
  });

  // 界面模式：标准模式显示完整数据分析面板；简单模式仅显示 OBS 卡片与对应地址设置。
  // 首次打开尚未选择时弹窗引导选择，之后可在设置页随时切换。
  const appModeSwitch = $('#app-mode-switch');
  const appModeHint = $('#app-mode-hint');
  const modeSetupDialog = $('#mode-setup-dialog');
  const modeSetupOptions = $('#mode-setup-options');
  const modeSetupConfirm = $('#mode-setup-confirm');
  const isSimpleMode = () => app.mode === 'simple';
  function savedAppMode() {
    try {
      const value = localStorage.getItem(APP_MODE_KEY);
      if (value === 'simple' || value === 'standard') return value;
    } catch {}
    return null;
  }
  function viewMeta(view) {
    if (view === 'obs' && isSimpleMode()) {
      return ['OBS 卡片', '预览直播数据卡片并复制对应的 OBS 浏览器来源地址与样式。'];
    }
    return VIEWS[view];
  }
  function applyAppMode(mode, { persist = true, navigate = true, resizeWindow = true } = {}) {
    const next = mode === 'simple' ? 'simple' : 'standard';
    const simple = next === 'simple';
    app.mode = next;
    document.documentElement.setAttribute('data-app-mode', next);
    if (persist) {
      try {
        localStorage.setItem(APP_MODE_KEY, next);
      } catch {}
    }
    if (resizeWindow) {
      invoke('set_window_mode', { mode: next }).catch(() => {});
    }
    for (const node of document.querySelectorAll('#nav [data-standard-only], #nav button[data-view]')) {
      const view = node.getAttribute('data-view');
      if (!view || !SIMPLE_VIEWS.includes(view)) node.hidden = simple;
    }
    const obsNav = $('#nav button[data-view="obs"]');
    if (obsNav) obsNav.textContent = simple ? 'OBS 卡片' : '其他工具';
    const obsSection = $('#view-obs');
    if (obsSection) obsSection.setAttribute('aria-label', simple ? 'OBS 卡片' : '其他工具');
    if (appModeSwitch) {
      for (const button of appModeSwitch.querySelectorAll('button[data-app-mode-choice]')) {
        button.setAttribute('aria-pressed', String(button.getAttribute('data-app-mode-choice') === next));
      }
    }
    if (appModeHint) {
      appModeHint.textContent = simple
        ? '当前为简单模式，以 OBS 卡片为主，窗口自动适配紧凑尺寸。'
        : '当前为标准模式，显示完整数据分析面板与 OBS 卡片。';
    }
    syncThemeSwitch();
    if (accountButton) renderAccountDisplay();
    if (navigate) {
      if (simple && !SIMPLE_VIEWS.includes(app.view)) {
        goTo('obs');
      } else if (app.view === 'obs') {
        const [title, sub] = viewMeta('obs');
        $('#page-title').textContent = title;
        $('#page-sub').textContent = sub;
        requestAnimationFrame(fitObsPreview);
      }
    }
  }
  appModeSwitch?.addEventListener('click', (event) => {
    const button = event.target.closest('button[data-app-mode-choice]');
    if (!button) return;
    const choice = button.getAttribute('data-app-mode-choice');
    if (choice === app.mode) return;
    applyAppMode(choice);
  });

  let pendingAppMode = 'standard';
  function syncModeSetupSelection() {
    for (const button of modeSetupOptions.querySelectorAll('button[data-mode-choice]')) {
      const selected = button.getAttribute('data-mode-choice') === pendingAppMode;
      button.classList.toggle('is-selected', selected);
      button.setAttribute('aria-checked', String(selected));
    }
    modeSetupConfirm.textContent = pendingAppMode === 'simple' ? '进入简单模式' : '进入标准模式';
  }
  async function confirmModeSetup() {
    const chosen = pendingAppMode;
    await motion.closeDialog(modeSetupDialog);
    applyAppMode(chosen);
    if (chosen === 'simple') requestAnimationFrame(fitObsPreview);
  }
  if (modeSetupDialog) {
    motion.setupDialog(modeSetupDialog, { canClose: () => false, lightDismiss: false });
    modeSetupOptions?.addEventListener('click', (event) => {
      const button = event.target.closest('button[data-mode-choice]');
      if (!button) return;
      pendingAppMode = button.getAttribute('data-mode-choice') === 'simple' ? 'simple' : 'standard';
      syncModeSetupSelection();
    });
    modeSetupOptions?.addEventListener('dblclick', (event) => {
      const button = event.target.closest('button[data-mode-choice]');
      if (!button) return;
      pendingAppMode = button.getAttribute('data-mode-choice') === 'simple' ? 'simple' : 'standard';
      syncModeSetupSelection();
      void confirmModeSetup();
    });
    modeSetupOptions?.addEventListener('keydown', (event) => {
      if (!['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown'].includes(event.key)) return;
      event.preventDefault();
      pendingAppMode = pendingAppMode === 'simple' ? 'standard' : 'simple';
      syncModeSetupSelection();
      modeSetupOptions.querySelector(`button[data-mode-choice="${pendingAppMode}"]`)?.focus();
    });
    modeSetupConfirm?.addEventListener('click', () => {
      void confirmModeSetup();
    });
  }
  function openModeSetupDialog() {
    if (!modeSetupDialog || modeSetupDialog.open) return;
    pendingAppMode = 'standard';
    syncModeSetupSelection();
    modeSetupDialog.showModal();
    modeSetupDialog.focus({ preventScroll: true });
  }

  // 页面切换。每个页面各自记住滚动位置，切回来时回到原处。
  const scrollPositions = {};
  let hasInitializedView = false;
  function showView(view) {
    // 账号管理并进了设置页，旧的 #accounts 链接也打开设置。
    if (view === 'accounts') view = 'settings';
    if (!VIEWS[view]) view = 'overview';
    if (isSimpleMode() && !SIMPLE_VIEWS.includes(view)) view = 'obs';
    const previous = app.view;
    const isNavigation = hasInitializedView && Boolean(previous && previous !== view);
    hasInitializedView = true;
    if (previous !== view) scrollPositions[previous] = window.scrollY;
    app.view = view;
    // 重新打开应用时回到这一页。
    try {
      localStorage.setItem(VIEW_KEY, view);
    } catch {}
    const commitView = () => {
      for (const button of document.querySelectorAll('#nav button[data-view]')) {
        if (button.getAttribute('data-view') === view) button.setAttribute('aria-current', 'page');
        else button.removeAttribute('aria-current');
      }
      for (const section of document.querySelectorAll('.main > .view')) {
        section.hidden = section.id !== `view-${view}`;
        section.classList.remove('is-entering', 'is-view-entering');
      }
      const activeViewEl = document.getElementById(`view-${view}`);
      if (!isNavigation) {
        activeViewEl?.classList.add('is-entering');
      } else if (activeViewEl) {
        activeViewEl.classList.add('is-view-entering');
        activeViewEl.addEventListener('animationend', () => activeViewEl.classList.remove('is-view-entering'), { once: true });
      }
      const [title, sub] = viewMeta(view);
      $('#page-title').textContent = title;
      $('#page-sub').textContent = sub;
      dashboard.hideTip();
      $('#filters').hidden = true;
      $('#share-button').hidden = !['overview', 'battles', 'weapons', 'stages', 'salmon'].includes(view);
      dashboard.setModeScope(view === 'salmon' ? 'salmon' : ['battles', 'weapons', 'stages'].includes(view) ? 'battles' : 'all');
      if (previous !== view) records.close();
      if (view === 'overview') renderOverview();
      else if (analysis.VIEWS.includes(view)) renderAnalysis(view);
      else if (view === 'log') renderLog();
      else if (view === 'obs') {
        renderObsPreview();
        refreshOverlayStates();
      } else if (view === 'settings') {
        requestAnimationFrame(() => motion.syncSegmentedIndicators?.(document.getElementById('view-settings'), { immediate: true }));
        refreshAutostart();
        refreshExportDirectory();
        refreshLogDirectory();
        refreshNetworkProxySettings();
        refreshAccounts().catch((error) => setMessage(String(error), true));
      }
      if (previous !== view) window.scrollTo(0, scrollPositions[view] ?? 0);
      motion.applySiblingStagger(document.getElementById(`view-${view}`));
    };
    commitView();
    if (isNavigation) {
      $('#page-title')?.focus({ preventScroll: true });
    }
  }
  $('#nav').addEventListener('click', (event) => {
    const button = event.target.closest('button[data-view]');
    if (!button) return;
    if (sidebarEl?.classList.contains('is-drawer-open')) setNavDrawer(false);
    let view = button.getAttribute('data-view');
    if (isSimpleMode() && view === 'settings' && app.view === 'settings') view = 'obs';
    if (location.hash !== `#${view}`) location.hash = view;
    else showView(view);
  });
  $('#recent-more').addEventListener('click', () => goTo('log'));
  window.addEventListener('hashchange', () => showView(location.hash.slice(1)));
  function goTo(view) {
    if (location.hash !== `#${view}`) location.hash = view;
    else showView(view);
  }

  // 总览、分析页和对战记录共用的提示：账号、数据整理和读取失败等状态；没有提示时才绘制页面。
  function dataNotice() {
    if (!app.accountsLoaded) return { title: '正在读取账号…' };
    if (!app.activeAccountId) {
      return {
        title: '尚未添加账号',
        body: '添加 Nintendo 账号并完成首次同步后，即可在此查看对战与打工数据。',
        action: { label: '添加账号', run: startLogin },
      };
    }
    if (app.facts.accountId === app.activeAccountId && app.facts.status === 'error') {
      return { title: '读取历史数据失败', body: app.facts.error, action: { label: '重试', run: () => loadFacts({ force: true }) } };
    }
    if (app.facts.accountId !== app.activeAccountId || app.facts.status !== 'ready') {
      return { title: '正在整理历史数据…', body: '首次打开时需为全部历史记录建立索引，记录较多时可能需要片刻。' };
    }
    if (!dashboard.hasRecords()) return { title: '暂无对战或打工记录', body: '数据同步完成后将在此展示，可在左下角查看同步进度。' };
    return null;
  }
  function showDataNotice(status, content) {
    const notice = dataNotice();
    status.hidden = !notice;
    content.hidden = Boolean(notice);
    $('#filters').hidden = Boolean(notice);
    if (!notice) return false;
    const action = notice.action ? el('button', { type: 'button', class: 'button-primary', text: notice.action.label }) : null;
    if (action) action.addEventListener('click', notice.action.run);
    status.replaceChildren(...present(el('strong', { text: notice.title }), notice.body ? el('span', { text: notice.body }) : null, action));
    return true;
  }
  function renderOverview() {
    if (!showDataNotice($('#overview-status'), $('#overview-content'))) dashboard.render();
  }
  function renderLog() {
    if (!showDataNotice($('#log-status'), $('#log-content'))) records.render();
  }
  function renderAnalysis(view) {
    if (!showDataNotice($(`#${view}-status`), $(`#${view}-content`))) analysis.render(view);
  }
  // 重新绘制时页面会先变短，浏览器随之把滚动位置往上收，画完也不会回去。画之前撑住当前页面的
  // 高度，画完放开，再回到原来的位置：数据更新、换筛选、窗口变宽变窄时都停在原处。
  function keepScroll(render) {
    const view = document.querySelector('.main > .view:not([hidden])');
    const top = window.scrollY;
    if (view) view.style.minHeight = `${view.offsetHeight}px`;
    try {
      render();
    } finally {
      if (view) view.style.minHeight = '';
      if (window.scrollY !== top) window.scrollTo(0, top);
    }
  }
  function renderDataView() {
    keepScroll(() => {
      if (app.view === 'overview') renderOverview();
      else if (analysis.VIEWS.includes(app.view)) renderAnalysis(app.view);
      else if (app.view === 'log') renderLog();
      // 击倒数卡片的预览用数据面板的数据，读到新数据时一起刷新。
      else if (app.view === 'obs') renderObsPreview();
    });
  }
  dashboard.onFiltersChange(renderDataView);
  // 总览里点最近的一场：就在总览上打开这一条的详情，不切换页面。
  dashboard.onOpenRecord((kind, id) => records.show(kind, id));

  async function loadFacts({ force = false } = {}) {
    const accountId = app.activeAccountId;
    if (!accountId) {
      app.facts = { accountId: null, status: 'idle', error: null, loadedAt: 0 };
      dashboard.setData(null);
      share.close();
      renderDataView();
      return;
    }
    const firstLoad = app.facts.accountId !== accountId || app.facts.status !== 'ready';
    if (!force && app.facts.accountId === accountId && app.facts.status === 'loading') return;
    const requestId = ++factsRequest;
    if (firstLoad) {
      app.facts = { accountId, status: 'loading', error: null, loadedAt: 0 };
      renderDataView();
    }
    try {
      const facts = await invoke('get_dashboard_facts', { accountId });
      if (requestId !== factsRequest) return;
      dashboard.setData(facts);
      void refreshAccountPlayer(facts, accountId, requestId);
      app.facts = { accountId, status: 'ready', error: null, loadedAt: Date.now() };
    } catch (error) {
      if (requestId !== factsRequest) return;
      // 已有数据时保留旧图表，OBS 预览仍显示本次读取失败。
      if (firstLoad) app.facts = { accountId, status: 'error', error: String(error), loadedAt: 0 };
      else app.facts.error = String(error);
    }
    renderDataView();
  }

  // 账号
  const accountButton = $('#account-button');
  const accountMenu = $('#account-menu');
  const accountInitial = (name) => Array.from(String(name || '').trim())[0] || '?';
  const accountSummary = (account) => `${account.history_battle_count} 场对战 · ${account.history_coop_count} 场打工`;
  const activeAccount = () => app.accounts.find((account) => account.active) || null;

  const accountPlayers = new Map();
  const accountPlayerRequests = new Map();
  const accountHistorySignature = (account) => [account.history_fetched_at_ms, account.history_battle_count, account.history_coop_count].join('|');

  // 取最近一次游戏活动中的本人名牌，不受面板的时间范围和模式筛选影响。
  async function loadAccountPlayer(facts, accountId) {
    let latest = null;
    for (const [kind, rows] of [['battle', facts.battles], ['coop', facts.coop]]) {
      for (const row of rows || []) {
        if (row.played_at_ms != null && (!latest || row.played_at_ms > latest.time)) {
          latest = { kind, id: row.id, time: row.played_at_ms };
        }
      }
    }
    const raw = latest ? await invoke('get_history_record', { accountId, recordType: latest.kind, recordId: latest.id }) : null;
    const detail = window.Splat3RecordDetail;
    return raw ? (latest.kind === 'battle'
      ? detail.battleDetail(raw).teams[0]?.players.find((player) => player.me)
      : detail.shiftDetail(raw).members.find((player) => player.me)) : null;
  }

  async function refreshAccountPlayer(facts, accountId, requestId) {
    try {
      const player = await loadAccountPlayer(facts, accountId);
      if (accountId !== app.activeAccountId || requestId !== factsRequest) return;
      app.accountPlayer = player;
      const account = activeAccount();
      if (account) accountPlayers.set(accountId, { signature: accountHistorySignature(account), player });
      renderAccountDisplay();
      updateAccountMenuPlates();
    } catch {
      // 暂时读不到归档时保留当前名牌，首次读取则使用账号名称。
    }
  }

  function renderAccountItem(button, account) {
    const player = account.active ? app.accountPlayer : accountPlayers.get(account.account_id)?.player;
    const name = player?.name || account.display_name;
    button.replaceChildren(records.nameplate(name, player?.nameplate));
    button.setAttribute('aria-label', `${name}，Nintendo 账号 ${account.display_name}${account.active ? '，当前账号' : ''}`);
    button.title = `Nintendo 账号：${account.display_name}`;
  }

  function updateAccountMenuPlates() {
    for (const button of accountMenu.querySelectorAll('[data-account]')) {
      const account = app.accounts.find((item) => item.account_id === button.getAttribute('data-account'));
      if (account) renderAccountItem(button, account);
    }
  }

  // 菜单展开时按需读取其他账号；用同步时间缓存，不在每次展开时重复读取历史。
  async function loadAccountMenuPlates() {
    await Promise.allSettled(app.accounts.filter((account) => !account.active).map(async (account) => {
      const id = account.account_id;
      const signature = accountHistorySignature(account);
      if (accountPlayers.get(id)?.signature === signature || accountPlayerRequests.has(id)) return;
      const request = (async () => {
        const facts = await invoke('get_dashboard_facts', { accountId: id });
        const player = await loadAccountPlayer(facts, id);
        const current = app.accounts.find((item) => item.account_id === id);
        if (!current || accountHistorySignature(current) !== signature) return;
        accountPlayers.set(id, { signature, player });
        updateAccountMenuPlates();
      })();
      accountPlayerRequests.set(id, request);
      try { await request; } finally { accountPlayerRequests.delete(id); }
    }));
  }

  function renderAccountDisplay() {
    const active = activeAccount();
    const player = app.accountPlayer;
    const name = active ? player?.name || active.display_name : '未添加账号';
    if (isSimpleMode()) {
      accountButton.classList.remove('has-nameplate');
      accountButton.replaceChildren(
        el('span', { class: 'account-simple-name', text: name }),
        el('span', { class: 'account-caret', 'aria-hidden': 'true' }),
      );
    } else {
      accountButton.classList.toggle('has-nameplate', Boolean(active));
      accountButton.replaceChildren(...(active ? [
        records.nameplate(name, player?.nameplate),
        el('span', { class: 'account-caret', 'aria-hidden': 'true' }),
      ] : present(
        el('span', { class: active ? 'avatar' : 'avatar is-idle', 'aria-hidden': 'true', text: active ? accountInitial(active.display_name) : '+' }),
        el('span', { class: 'account-text' }, [
          el('strong', { text: active ? active.display_name : '未添加账号' }),
          active ? null : el('small', { text: '添加 Nintendo 账号' }),
        ]),
        el('span', { class: 'account-caret', 'aria-hidden': 'true' }),
      )));
    }
    accountButton.setAttribute('aria-label', active ? `当前账号 ${name}，切换账号` : '添加账号');
    const mobileAccount = $('#mobile-account');
    if (mobileAccount) {
      mobileAccount.classList.toggle('has-nameplate', Boolean(active));
      mobileAccount.replaceChildren(active
        ? records.nameplate(name, player?.nameplate)
        : el('span', { class: 'avatar is-idle', 'aria-hidden': 'true', text: '+' }));
      mobileAccount.setAttribute('aria-label', active ? `当前账号 ${name}，打开菜单` : '添加账号，打开菜单');
    }
  }

  function renderAccountSwitcher() {
    renderAccountDisplay();
    const items = app.accounts.map((account) => {
      const button = el('button', {
        type: 'button',
        class: 'account-item',
        role: 'menuitemradio',
        'aria-checked': String(account.active),
        'data-account': account.account_id,
      });
      renderAccountItem(button, account);
      return button;
    });
    accountMenu.replaceChildren(...present(
      el('div', { class: 'account-menu-title', text: '切换账号' }),
      ...items,
      items.length ? el('div', { class: 'account-menu-divider', role: 'separator' }) : null,
      el('button', { type: 'button', class: 'account-action', role: 'menuitem', 'data-account-action': 'add', text: '添加账号' }),
      el('button', { type: 'button', class: 'account-action', role: 'menuitem', 'data-account-action': 'manage', text: '管理账号' }),
    ));
  }
  function setAccountMenu(open) {
    if (open) motion.showElement(accountMenu);
    else void motion.hideElement(accountMenu);
    accountButton.setAttribute('aria-expanded', String(open));
    if (open) void loadAccountMenuPlates();
    if (open) (accountMenu.querySelector('[aria-checked="true"]') || accountMenu.querySelector('button'))?.focus();
  }
  accountButton.addEventListener('click', () => setAccountMenu(accountMenu.hidden || accountMenu.hasAttribute('data-closing')));
  accountMenu.addEventListener('click', (event) => {
    const item = event.target.closest('[data-account]');
    const action = event.target.closest('[data-account-action]');
    if (item) {
      setAccountMenu(false);
      accountButton.focus();
      if (item.getAttribute('aria-checked') !== 'true') switchAccount(item.getAttribute('data-account'));
    } else if (action) {
      setAccountMenu(false);
      if (action.getAttribute('data-account-action') === 'add') startLogin();
      else goTo('settings');
    }
  });
  document.addEventListener('click', (event) => {
    if (!accountMenu.hidden && !event.target.closest('.account-switcher')) setAccountMenu(false);
  });
  document.addEventListener('keydown', (event) => {
    if (event.key === 'Escape' && !accountMenu.hidden) {
      setAccountMenu(false);
      accountButton.focus();
    }
  });

  async function switchAccount(accountId) {
    try {
      await invoke('set_active_account', { accountId });
      await refreshAccounts();
    } catch (error) {
      setMessage(String(error), true);
    }
  }

  // 导出在后台进行，期间账号列表可能重画：按账号记下正在导出的，按钮保持不可点。
  const exporting = new Set();
  function accountActionButton(label, run, className = 'ghost') {
    const button = el('button', { type: 'button', class: className, text: label });
    button.addEventListener('click', () => run(button));
    return button;
  }
  function renderAccountList() {
    const list = $('#account-list');
    if (!app.accounts.length) {
      list.replaceChildren(el('p', { class: 'account-empty', text: '尚未添加账号，请点击“添加账号”开始使用。' }));
      return;
    }
    list.replaceChildren(...app.accounts.map((account) => {
      const id = account.account_id;
      const name = account.display_name;
      const actions = el('div', { class: 'account-row-actions' });
      if (account.active) actions.append(el('span', { class: 'account-badge', text: '当前' }));
      else actions.append(accountActionButton('使用', () => switchAccount(id)));
      if (account.login_expired) {
        actions.append(accountActionButton('重新登录', () => startRelogin(id)));
      } else if (account.splatnet_ready === false || (account.active && account.splatnet_ready === null)) {
        actions.append(accountActionButton('获取权限', (button) => refreshPermission(id, button)));
      }
      const exportButton = accountActionButton('导出', (button) => exportAccount(id, button));
      exportButton.disabled = exporting.has(id);
      actions.append(exportButton);
      actions.append(accountActionButton('导入', (button) => chooseImportFile(id, button)));
      actions.append(accountActionButton('删除', () => openDeleteDialog(id, name)));
      const problem = account.login_expired
        ? '登录状态已失效，请重新登录'
        : app.authFailure?.accountId === id && account.splatnet_ready !== true
          ? `授权失败：${explainAuthError(app.authFailure.error).summary}`
          : null;
      return el('div', { class: problem ? 'account-row has-problem' : 'account-row' }, [
        el('span', { class: account.active ? 'avatar' : 'avatar is-idle', 'aria-hidden': 'true', text: accountInitial(name) }),
        el('span', { class: 'account-text' }, present(
          el('strong', { text: name }),
          el('small', { text: accountSummary(account) }),
          problem ? el('small', { class: 'account-problem', text: problem }) : null,
        )),
        actions,
      ]);
    }));
  }

  // 获取 SplatNet 权限：设置页账号列表里的「获取权限」、侧栏的「等待授权」、账号提醒和登录之后共用。
  // 当前账号授权失败时由页面顶部的账号提醒说明原因和下一步，其他账号用提示条说明。
  async function refreshPermission(accountId, button = null, message = '正在使用已保存的 Nintendo 登录信息获取 SplatNet 权限…', { firstSync = false } = {}) {
    if (app.authorizing) return;
    app.authorizing = true;
    app.authError = null;
    if (app.authFailure?.accountId === accountId) app.authFailure = null;
    if (button) button.disabled = true;
    renderSyncStatus(app.syncStatus);
    setMessage(message);
    try {
      await invoke('refresh_splatnet_tokens', { accountId });
    } catch (error) {
      app.authError = String(error);
      app.authFailure = { accountId, error: app.authError };
      if (accountId === app.activeAccountId) {
        setMessage('');
      } else {
        const { summary, hint } = explainAuthError(app.authError);
        const name = app.accounts.find((account) => account.account_id === accountId)?.display_name;
        setMessage(`${name ? `“${name}”` : ''}SplatNet 授权失败：${summary}。${hint}\n${app.authError}`, true);
      }
      if (button) button.disabled = false;
      // Nintendo 登录状态失效时，账号会被标成需要重新登录；重新读取账号列表，「重新登录」才会出现。
      try { await refreshAccounts(); } catch { /* 下次刷新状态时再读 */ }
      return;
    } finally {
      app.authorizing = false;
      renderSyncStatus(app.syncStatus);
    }
    try {
      await refreshAccounts();
      setMessage(firstSync ? 'SplatNet 权限获取成功，正在进行首次历史同步…' : 'SplatNet 权限获取成功，正在同步历史…');
      const summary = await invoke('sync_history', { accountId });
      await refreshAccounts();
      setMessage(`${firstSync ? '首次' : ''}历史同步完成：新增 ${summary.added_battle_count} 条对战、${summary.added_coop_count} 条打工。`);
      await loadFacts({ force: true });
    } catch (error) {
      setMessage(`SplatNet 权限已获取，但历史同步失败：${String(error)}`, true);
      if (button) button.disabled = false;
    }
  }

  async function exportAccount(accountId, button) {
    if (exporting.has(accountId)) return;
    exporting.add(accountId);
    button.disabled = true;
    setMessage('正在导出…');
    try {
      const path = await invoke('export_history', { accountId });
      setMessage(`历史数据已导出：${path}`, false, path);
    } catch (error) {
      setMessage(`导出历史数据失败：${String(error)}`, true);
    } finally {
      exporting.delete(accountId);
      renderAccountList();
    }
  }

  // 导入：读入本应用导出的 .json.gz，本地已有的记录不会重复写入。
  const importInput = $('#import-file');
  let importTarget = null;
  let importing = false;
  function chooseImportFile(accountId, button) {
    if (importing) return;
    importTarget = { accountId, button };
    importInput.value = '';
    importInput.click();
  }
  importInput.addEventListener('change', async () => {
    const file = importInput.files?.[0];
    const target = importTarget;
    importTarget = null;
    if (!file || !target || importing) return;
    importing = true;
    target.button.disabled = true;
    setMessage('正在导入…');
    try {
      const archive = new Uint8Array(await file.arrayBuffer());
      const summary = await invoke('import_history', archive, { headers: { 'Account-Id': target.accountId } });
      await refreshAccounts();
      const { added_battle_count: battles, added_coop_count: coop, skipped_count: skipped } = summary;
      setMessage(battles + coop
        ? `导入完成：新增 ${battles} 条对战、${coop} 条打工${skipped ? `，${skipped} 条本地已有` : ''}。`
        : '导入完成：文件中的记录均已存在于本地。');
      if (target.accountId === app.activeAccountId) {
        await loadFacts({ force: true });
        refreshOverlayStates();
      }
    } catch (error) {
      setMessage(`导入历史数据失败：${String(error)}`, true);
    } finally {
      importing = false;
      target.button.disabled = false;
    }
  });

  // 删除账号：默认只移除登录信息、保留本地数据；勾选后一并删除，并提示先导出一份备份。
  const deleteDialog = $('#delete-account-dialog');
  const deleteLocalData = $('#delete-local-data');
  const deleteConfirm = $('#delete-account-confirm');
  const deleteExport = $('#delete-export-button');
  const deleteReveal = $('#delete-export-reveal');
  const deleteStatus = $('#delete-account-status');
  let deleteTarget = null;

  function setDeleteStatus(text, error = false) {
    deleteStatus.textContent = text;
    deleteStatus.hidden = !text;
    deleteStatus.classList.toggle('is-error', error);
  }
  function renderDeleteDialog() {
    const withData = deleteLocalData.checked;
    $('#delete-export').hidden = !withData;
    deleteConfirm.textContent = withData ? '删除账号和数据' : '删除账号';
    deleteExport.textContent = deleteTarget?.exportPath ? '重新导出' : '导出数据';
    deleteReveal.hidden = !deleteTarget?.exportPath;
  }
  function openDeleteDialog(accountId, name) {
    deleteTarget = { id: accountId, name: name || '此账号', exportPath: null };
    $('#delete-account-title').textContent = `删除账号“${deleteTarget.name}”`;
    deleteLocalData.checked = false;
    setDeleteStatus('');
    renderDeleteDialog();
    deleteDialog.showModal();
  }
  deleteLocalData.addEventListener('change', renderDeleteDialog);
  deleteExport.addEventListener('click', async () => {
    const target = deleteTarget;
    if (!target) return;
    deleteExport.disabled = true;
    deleteConfirm.disabled = true;
    setDeleteStatus('正在导出…');
    try {
      target.exportPath = await invoke('export_history', { accountId: target.id });
      if (deleteTarget === target) setDeleteStatus(`已导出：${target.exportPath}`);
    } catch (error) {
      if (deleteTarget === target) setDeleteStatus(`导出失败：${String(error)}`, true);
    } finally {
      deleteExport.disabled = false;
      deleteConfirm.disabled = false;
      if (deleteTarget === target) renderDeleteDialog();
    }
  });
  deleteReveal.addEventListener('click', async () => {
    try {
      await revealPath(deleteTarget.exportPath);
    } catch (error) {
      setDeleteStatus(`无法打开所在位置：${String(error)}`, true);
    }
  });
  motion.setupDialog(deleteDialog, { canClose: () => !deleteConfirm.disabled, lightDismiss: false });
  $('#delete-account-cancel').addEventListener('click', () => motion.closeDialog(deleteDialog));
  deleteDialog.addEventListener('close', () => {
    deleteTarget = null;
  });
  deleteConfirm.addEventListener('click', async () => {
    const target = deleteTarget;
    if (!target) return;
    const withData = deleteLocalData.checked;
    deleteConfirm.disabled = true;
    deleteExport.disabled = true;
    setDeleteStatus(withData ? '正在删除账号和本地数据…' : '正在删除账号…');
    try {
      await invoke('remove_account', { accountId: target.id, deleteLocalData: withData });
      await motion.closeDialog(deleteDialog);
      setMessage(withData ? `已删除“${target.name}”及其本地数据。` : `已删除“${target.name}”，本地数据已保留。`);
      await refreshAccounts();
    } catch (error) {
      setDeleteStatus(`删除失败：${String(error)}`, true);
    } finally {
      deleteConfirm.disabled = false;
      deleteExport.disabled = false;
    }
  });

  async function refreshAccounts() {
    const accounts = await invoke('list_accounts');
    app.accounts = accounts;
    for (const id of accountPlayers.keys()) {
      if (!accounts.some((account) => account.account_id === id)) accountPlayers.delete(id);
    }
    app.accountsLoaded = true;
    const activeId = accounts.find((account) => account.active)?.account_id ?? null;
    const changed = activeId !== app.activeAccountId;
    app.activeAccountId = activeId;
    if (changed) {
      app.accountPlayer = null;
      share.close();
    }
    renderAccountSwitcher();
    renderAccountList();
    renderAccountAlert();
    if (!accountMenu.hidden) void loadAccountMenuPlates();
    if (changed) {
      app.obs.latest = null;
      app.obs.states = null;
      app.obs.dataError = false;
      loadFacts();
      refreshOverlayStates();
    }
    renderDataView();
  }

  // 添加账号；Nintendo 登录状态失效后的重新登录也走这里。
  const loginButton = $('#login');
  const pastePanel = $('#paste-panel');
  const pasteHint = $('#paste-hint');
  const loginLink = $('#login-link');
  const authenticateButton = $('#authenticate');
  // 重新登录的账号 { id, name }，添加账号时为 null。consentTarget 是确认框里这次要登录的，
  // loginTarget 是已经打开登录页、等着粘贴链接的那次。
  let consentTarget = null;
  let loginTarget = null;
  function startLogin() {
    goTo('settings');
    if (!loginButton.disabled) loginButton.click();
  }
  // 重新登录：登录同一个 Nintendo 账号，原地换上新的登录信息，不用删除账号，本地数据不动。
  function startRelogin(accountId) {
    const account = app.accounts.find((item) => item.account_id === accountId);
    if (!account) return;
    goTo('settings');
    if (!loginButton.disabled) openLoginConsent({ id: accountId, name: account.display_name });
  }
  // nxapi 的使用要求：登录前说明哪些数据会发给第三方服务，用户确认后才开始。
  const loginConsent = $('#login-consent');
  function openLoginConsent(target) {
    consentTarget = target;
    loginConsent.showModal();
    loginConsent.focus({ preventScroll: true });
  }
  $('#login-consent-link').addEventListener('click', (event) => {
    event.preventDefault();
    void openUrl(event.currentTarget.href);
  });
  document.querySelectorAll('.settings-external-link').forEach((link) => {
    link.addEventListener('click', (event) => {
      event.preventDefault();
      void openUrl(link.href).catch((error) => setSettingsMessage(`打开链接失败：${String(error)}`));
    });
  });
  motion.setupDialog(loginConsent);
  $('#login-consent-cancel').addEventListener('click', () => motion.closeDialog(loginConsent));
  $('#login-consent-accept').addEventListener('click', () => {
    void motion.closeDialog(loginConsent);
    void beginLogin(consentTarget);
  });
  loginButton.addEventListener('click', () => openLoginConsent(null));
  // 登录流程本身的失败就写在账号卡片里、登录按钮下面：用户此时正看着这里，顶部提示条容易被忽略。
  const loginStatus = $('#login-status');
  function clearLoginStatus() {
    loginStatus.hidden = true;
    loginStatus.replaceChildren();
  }
  function showLoginError(title, error, target) {
    const { nodes } = authErrorContent(title, error);
    const retry = el('button', { type: 'button', class: 'button-primary', text: '重新获取登录链接' });
    retry.addEventListener('click', () => {
      if (target) startRelogin(target.id);
      else openLoginConsent(null);
    });
    const dismiss = el('button', { type: 'button', class: 'ghost', text: '关闭' });
    dismiss.addEventListener('click', clearLoginStatus);
    loginStatus.replaceChildren(
      el('div', { class: 'alert-text' }, nodes),
      el('div', { class: 'alert-actions' }, [retry, dismiss]),
    );
    loginStatus.hidden = false;
    setMessage('');
    loginStatus.scrollIntoView({ block: 'center', behavior: matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth' });
    retry.focus({ preventScroll: true });
  }
  async function beginLogin(target) {
    loginButton.disabled = true;
    clearLoginStatus();
    setMessage('正在打开 Nintendo 登录页面…');
    try {
      const url = await invoke('begin_nintendo_login', { accountId: target?.id ?? null });
      loginTarget = target;
      await openUrl(url);
      const who = target ? `“${target.name}”` : '';
      pasteHint.textContent = `在浏览器中完成登录${who}后，右键点击“选择此人”按钮，复制链接地址并粘贴至下方。`;
      motion.showElement(pastePanel);
      loginLink.focus();
      setMessage(`请在浏览器中登录${who}，并复制“选择此人”按钮的链接地址。`);
    } catch (error) {
      showLoginError('无法打开 Nintendo 登录页面', error, target);
    } finally {
      loginButton.disabled = false;
    }
  }
  function closePastePanel() {
    void motion.hideElement(pastePanel);
    loginLink.value = '';
    loginLink.removeAttribute('aria-invalid');
    loginTarget = null;
  }
  $('#cancel-login').addEventListener('click', async () => {
    const action = loginTarget ? '重新登录' : '添加账号';
    closePastePanel();
    try {
      await invoke('cancel_nintendo_login');
      setMessage(`已取消${action}。`);
    } catch (error) {
      setMessage(`取消${action}失败：${String(error)}`, true);
    }
  });
  loginLink.addEventListener('input', () => loginLink.removeAttribute('aria-invalid'));
  async function authenticateNintendoAccount() {
    if (authenticateButton.disabled) return;
    const callbackUrl = loginLink.value.trim();
    if (!callbackUrl) {
      // 还没粘贴：提示写在粘贴框里，框标红，不收起这次登录。
      loginLink.setAttribute('aria-invalid', 'true');
      pasteHint.textContent = '请先粘贴 Nintendo“选择此人”按钮的链接地址：在登录页右键点击该按钮，选择“复制链接地址”。';
      loginLink.focus();
      return;
    }
    const target = loginTarget;
    authenticateButton.disabled = true;
    clearLoginStatus();
    setMessage('正在认证 Nintendo Account 并生成 SplatNet 凭据…');
    let accountId;
    try {
      accountId = await invoke('complete_nintendo_login', { callbackUrl });
    } catch (error) {
      // 认证一次就用掉了这次登录，同一个链接不能再试：收起粘贴框，提示重新获取登录链接。
      closePastePanel();
      showLoginError(target ? `“${target.name}”重新登录失败` : '添加账号失败', error, target);
      authenticateButton.disabled = false;
      return;
    }
    closePastePanel();
    authenticateButton.disabled = false;
    // 先读一次账号和同步状态：重新登录的账号换下「重新登录」，新账号成为当前账号，再获取 SplatNet 权限并同步。
    // 授权失败时页面顶部的账号提醒会说明原因，并给出重试或重新登录。
    try {
      await refreshAccounts();
      await refreshSyncStatus();
    } catch { /* 账号列表稍后随同步状态刷新 */ }
    if (target) {
      await refreshPermission(accountId, null, `已重新登录“${target.name}”，正在获取 SplatNet 权限…`);
    } else {
      await refreshPermission(accountId, null, 'Nintendo Account 登录成功，正在获取 SplatNet 权限并开始首次历史同步…', { firstSync: true });
    }
  }
  authenticateButton.addEventListener('pointerdown', (event) => {
    if (event.button === 0) {
      event.preventDefault();
      void authenticateNintendoAccount();
    }
  });
  authenticateButton.addEventListener('click', () => {
    void authenticateNintendoAccount();
  });

  // 同步状态
  function syncSummary(status) {
    if (!status || (status.state === 'idle' && !status.account_id)) return { text: '未添加账号', tone: 'is-idle' };
    if (['preparing', 'syncing', 'refreshing'].includes(status.state)) {
      return { text: status.progress_total > 0 ? `同步中 ${status.progress_completed}/${status.progress_total}` : '同步中…', tone: 'is-busy' };
    }
    // Nintendo 登录状态失效：这段文字本身就是按钮，点一下重新登录这个账号。
    if (app.accounts.some((account) => account.account_id === status.account_id && account.login_expired)) {
      return { text: '需要重新登录', tone: 'is-error', relogin: true };
    }
    if (status.state === 'completed') return { text: status.completed_at_ms ? `已同步 · ${fmtClock(status.completed_at_ms)}` : '已同步', tone: '' };
    if (status.state === 'error') return { text: '同步失败', tone: 'is-error' };
    if (!status.message?.includes('权限')) return { text: '等待同步', tone: 'is-idle' };
    // 等待授权时，这段文字本身就是按钮，点一下获取 SplatNet 权限。
    if (app.authorizing) return { text: '正在授权…', tone: 'is-busy' };
    if (app.authError) return { text: '授权失败', tone: 'is-error', authorize: true };
    return { text: '等待授权', tone: 'is-idle', authorize: true };
  }
  function obsSyncFailed(status) {
    return Boolean(app.activeAccountId && status?.state === 'error'
      && (!status.account_id || status.account_id === app.activeAccountId));
  }

  function renderSyncStatus(status) {
    const obsErrorChanged = obsSyncFailed(app.syncStatus) !== obsSyncFailed(status);
    app.syncStatus = status;
    const summary = syncSummary(status);
    if (!summary.authorize && !app.authorizing) app.authError = null;
    const foot = $('#sidebar-sync');
    // 每秒都会刷新状态；内容没变时不重画，免得按钮在点击时被换掉。
    const signature = [summary.text, summary.tone, summary.authorize || summary.relogin ? status.account_id : ''].join('|');
    if (foot.dataset.signature !== signature) {
      foot.dataset.signature = signature;
      const dot = el('span', { class: `status-dot ${summary.tone}`.trim(), 'aria-hidden': 'true' });
      if (summary.authorize || summary.relogin) {
        const button = el('button', { type: 'button', class: 'sync-auth', text: summary.text });
        button.addEventListener('click', () => {
          if (summary.relogin) startRelogin(status.account_id);
          else void refreshPermission(status.account_id, button);
        });
        foot.replaceChildren(dot, button);
      } else {
        foot.replaceChildren(dot, document.createTextNode(summary.text));
      }
    }
    foot.title = summary.relogin
      ? 'Nintendo 登录状态已失效，点击重新登录'
      : (summary.authorize && app.authError) || status?.error || status?.message || '';
    foot.classList.toggle('is-error', summary.tone === 'is-error');
    // 有账号、已获取权限、当前没在同步时，可以立即同步一次。
    const busy = ['preparing', 'syncing', 'refreshing'].includes(status?.state);
    const canSyncNow = Boolean(status?.account_id) && !busy && !summary.relogin && !status?.message?.includes('权限');
    $('#sync-now').hidden = !canSyncNow;
    const mobileSync = $('#mobile-sync');
    if (mobileSync) {
      const mobileHidden = !status?.account_id && !summary.relogin && !summary.authorize;
      mobileSync.hidden = mobileHidden;
      mobileSync.classList.toggle('is-error', summary.tone === 'is-error');
      const mobileText = summary.relogin ? '重新登录' : summary.authorize ? '授权' : busy ? '同步中' : '同步';
      const mobileSig = `${mobileText}|${summary.tone}|${canSyncNow ? 1 : 0}`;
      if (mobileSync.dataset.signature !== mobileSig) {
        mobileSync.dataset.signature = mobileSig;
        mobileSync.replaceChildren(
          el('span', { class: `status-dot ${summary.tone}`.trim(), 'aria-hidden': 'true' }),
          document.createTextNode(mobileText),
        );
      }
      mobileSync.disabled = busy;
      mobileSync.title = foot.title || summary.text;
      mobileSync.onclick = () => {
        if (summary.relogin) startRelogin(status.account_id);
        else if (summary.authorize) void refreshPermission(status.account_id, mobileSync);
        else if (canSyncNow) void requestSync('manual');
      };
    }
    renderAccountAlert();
    if (obsErrorChanged && app.view === 'obs') renderObsPreview();
  }

  // 账号提醒：当前账号登录失效、授权失败或还没有权限时，在每一页顶部常驻显示原因和处理按钮，
  // 侧栏里只有一行小字时很容易错过。关闭后同一个问题不再出现，问题变了或解决后再出现。
  const accountAlert = $('#account-alert');
  let dismissedAlert = null;
  function accountAlertState() {
    const account = activeAccount();
    if (!account || app.authorizing) return null;
    const id = account.account_id;
    const name = account.display_name;
    const relogin = { label: '重新登录', primary: true, run: () => startRelogin(id) };
    const authorize = (label, primary) => ({ label, primary, run: (button) => refreshPermission(id, button) });
    if (account.login_expired) {
      return {
        key: `relogin|${id}`,
        tone: 'is-error',
        nodes: [
          el('strong', { class: 'alert-title', text: `“${name}”的 Nintendo 登录状态已失效` }),
          el('span', { class: 'alert-body', text: '需要重新登录才能继续同步对战与打工记录，本地已保存的数据不受影响。' }),
        ],
        actions: [relogin],
      };
    }
    if (account.splatnet_ready === true) {
      if (app.authFailure?.accountId === id) app.authFailure = null;
      return null;
    }
    const status = app.syncStatus?.account_id === id ? app.syncStatus : null;
    // 手动获取权限失败，或者后台同步时自动刷新 SplatNet 凭据失败（账号随之被标为没有权限）。
    const failure = app.authFailure?.accountId === id ? app.authFailure.error : status?.state === 'error' && account.splatnet_ready === false ? status.error : null;
    if (failure) {
      const { info, nodes } = authErrorContent('SplatNet 授权失败', failure);
      return {
        key: `auth|${id}|${failure}`,
        tone: 'is-error',
        nodes,
        actions: info.relogin ? [relogin, authorize('重试授权', false)] : [authorize('重试授权', true), { ...relogin, primary: false }],
      };
    }
    if (account.splatnet_ready === false && status?.message?.includes('权限')) {
      return {
        key: `permission|${id}`,
        tone: 'is-warning',
        nodes: [
          el('strong', { class: 'alert-title', text: '尚未获取 SplatNet 权限' }),
          el('span', { class: 'alert-body', text: '获取权限后才会开始同步对战与打工记录。' }),
        ],
        actions: [authorize('获取权限', true)],
      };
    }
    return null;
  }
  function renderAccountAlert() {
    const state = accountAlertState();
    const visible = state && state.key !== dismissedAlert ? state : null;
    // 有需要处理的登录问题时，账号按钮和「设置」上加一个红点。
    const attention = state?.tone === 'is-error';
    accountButton.classList.toggle('needs-attention', attention);
    $('#nav button[data-view="settings"]').classList.toggle('needs-attention', attention);
    // 每秒都会刷新状态；内容没变时不重画，免得按钮在点击时被换掉。
    const signature = visible?.key ?? '';
    if (accountAlert.dataset.signature === signature) return;
    accountAlert.dataset.signature = signature;
    accountAlert.hidden = !visible;
    if (!visible) {
      accountAlert.replaceChildren();
      return;
    }
    accountAlert.className = `account-alert ${visible.tone}`;
    const buttons = visible.actions.map((action) => {
      const button = el('button', { type: 'button', class: action.primary ? 'button-primary' : 'ghost', text: action.label });
      button.addEventListener('click', () => action.run(button));
      return button;
    });
    const close = el('button', { type: 'button', class: 'message-close', 'aria-label': '暂时隐藏此提醒', title: '暂时隐藏此提醒', text: '×' });
    close.addEventListener('click', () => {
      dismissedAlert = visible.key;
      renderAccountAlert();
    });
    accountAlert.replaceChildren(
      el('span', { class: 'alert-icon', 'aria-hidden': 'true', text: '!' }),
      el('div', { class: 'alert-text' }, visible.nodes),
      el('div', { class: 'alert-actions' }, buttons),
      close,
    );
  }
  // reason 写进同步日志：manual 是“立即同步”，window_focus 是窗口回到前台。
  async function requestSync(reason) {
    try {
      await invoke('request_sync', { reason });
    } catch (error) {
      setMessage(String(error), true);
    }
    void refreshSyncStatus();
  }
  $('#sync-now').addEventListener('click', () => {
    void requestSync('manual');
  });
  // 窗口回到前台时，距上次同步超过 1 分钟就立即同步一次，打开就能看到最新数据。
  const FOCUS_SYNC_AFTER_MS = 60000;
  window.addEventListener('focus', () => {
    if (app.lastCompletedSyncAt && Date.now() - app.lastCompletedSyncAt > FOCUS_SYNC_AFTER_MS) void requestSync('window_focus');
  });
  async function refreshSyncStatus() {
    try {
      const status = await invoke('get_sync_status');
      renderSyncStatus(status);
      const completedAt = status?.completed_at_ms || null;
      if (status?.state === 'completed' && completedAt && completedAt !== app.lastCompletedSyncAt) {
        app.lastCompletedSyncAt = completedAt;
        await refreshAccounts();
        // 有新记录或已有记录更新过才重新读取面板数据；读取失败过、或者过了零点（“今天”“近 7 天”跟着日期变）也读一次。
        const added = (status.added_battle_count || 0) + (status.added_coop_count || 0);
        if (added > 0 || status.records_updated) await loadFacts({ force: true });
        else if (app.facts.error || app.facts.status !== 'ready' || new Date(app.facts.loadedAt).toDateString() !== new Date().toDateString()) await loadFacts();
        refreshOverlayStates();
      }
      // 同步失败或停下等待权限时，账号可能刚被标为需要重新获取权限；重新读取账号列表，「获取权限」才会出现。
      const stopped = ['error', 'idle'].includes(status?.state)
        ? [status.state, status.account_id, status.message, status.error].join('|')
        : null;
      if (stopped && stopped !== app.lastStoppedSync) {
        app.lastStoppedSync = stopped;
        await refreshAccounts();
      }
    } catch (error) {
      renderSyncStatus({ state: 'error', message: String(error), error: String(error) });
    }
  }

  // OBS 服务
  const serviceToggle = $('#obs-service-toggle');
  function renderServiceStatus(status) {
    const running = status?.state === 'running';
    const starting = status?.state === 'starting';
    const failed = status?.state === 'error';
    app.serviceRunning = running;
    if (status?.url) {
      try {
        app.serviceOrigin = new URL(status.url).origin;
      } catch {}
    }
    const host = app.serviceOrigin ? new URL(app.serviceOrigin).host : '';
    const label = running ? '运行中' : starting ? '启动中…' : failed ? '出错' : '已停止';
    const tone = running ? '' : starting ? 'is-busy' : failed ? 'is-error' : 'is-idle';

    const foot = $('#sidebar-obs');
    const address = running ? host : '';
    const signature = `${label}|${address}`;
    if (foot.dataset.signature !== signature) {
      foot.dataset.signature = signature;
      foot.replaceChildren(...present(
        el('span', { class: `status-dot ${tone}`.trim(), 'aria-hidden': 'true' }),
        document.createTextNode(`OBS ${label}`),
        address ? el('span', { class: 'sidebar-obs-address font-number', text: address }) : null,
      ));
      foot.classList.toggle('is-error', failed);
      foot.title = address;
    }

    $('#obs-service-state').replaceChildren(...present(
      el('span', { class: `status-dot ${tone}`.trim(), 'aria-hidden': 'true' }),
      document.createTextNode(label),
      host ? el('span', { class: 'service-addr font-number', text: host }) : null,
    ));
    serviceToggle.hidden = false;
    serviceToggle.textContent = running || starting ? '停止服务' : '启动服务';
    serviceToggle.className = running || starting ? 'ghost' : 'button-primary';
    serviceToggle.disabled = starting;
    const warning = $('#obs-url-warning');
    warning.hidden = running || starting;
    warning.textContent = failed ? (status?.error || status?.message || 'OBS 服务出错') : '服务已停止，OBS 中的卡片将暂停更新。';
    warning.classList.toggle('is-error', failed);
    renderObsUrl();
  }
  async function refreshServiceStatus() {
    try {
      renderServiceStatus(await invoke('get_overlay_service_status'));
    } catch (error) {
      renderServiceStatus({ state: 'error', error: String(error) });
    }
  }
  serviceToggle.addEventListener('click', async () => {
    serviceToggle.disabled = true;
    try {
      renderServiceStatus(await invoke(app.serviceRunning ? 'stop_overlay_service' : 'start_overlay_service'));
    } catch (error) {
      renderServiceStatus({ state: 'error', error: String(error) });
    }
  });

  // OBS 数据卡片
  const obsCardOf = (id) => app.obs.catalog.find((card) => card.id === id);
  const isDefeatCountCard = (id) => id === 'defeat-counts' || id === 'current-defeat-counts';
  const obsOrdered = (ids) => app.obs.catalog.map((card) => card.id).filter((id) => ids.includes(id));
  // 地址带参数的数据卡片能合进同一个地址；自动、时钟这类地址独立的卡片只能单选。
  const obsStandalone = (id) => !obsCardOf(id)?.route.includes('?');

  // 击倒数卡片显示哪些鲑鱼（item.key 的列表，null 表示全部）存在应用设置里，OBS 页面轮询数据时一起取：
  // 在预览里点鲑鱼切换后，OBS 里同一个地址几秒内就更新，不用重新复制地址。
  let obsDefeatSelection = null;
  let obsDefeatVersion = 0;
  const obsDefeatItems = () => cards?.defeatCountItems(dashboard.coopRecord(), records.imageSrc) || { enemies: [], bosses: [] };
  const obsSelectedDefeats = () => cards?.selectedDefeatItems(obsDefeatItems(), obsDefeatSelection) || { enemies: [], bosses: [] };
  const defeatKeys = (items) => [...items.enemies, ...items.bosses].map((item) => item.key);
  async function loadObsDefeatSelection() {
    const version = obsDefeatVersion;
    try {
      const saved = await invoke('get_obs_defeat_selection');
      // 读取期间又点了鲑鱼时，以新的选择为准。
      if (version !== obsDefeatVersion) return;
      obsDefeatSelection = Array.isArray(saved) ? saved : null;
    } catch (error) {
      setMessage(`读取击倒数卡片设置失败：${String(error)}`, true);
    }
    renderObsUrl();
    renderObsPreview();
  }
  function setObsDefeatSelection(keys) {
    obsDefeatVersion += 1;
    obsDefeatSelection = keys;
    renderObsUrl();
    renderObsPreview();
    invoke('save_obs_defeat_selection', { selection: keys }).catch((error) => {
      setMessage(`保存击倒数卡片设置失败：${String(error)}`, true);
      // 换回实际存着的选择，和 OBS 里显示的一致。
      loadObsDefeatSelection();
    });
  }
  // 至少留一种鲑鱼；全部选上时存成 null，以后记录里多了新鲑鱼也会显示。
  function toggleObsDefeat(key) {
    const shown = defeatKeys(obsSelectedDefeats());
    const next = shown.includes(key) ? shown.filter((value) => value !== key) : [...shown, key];
    if (!next.length) return;
    setObsDefeatSelection(defeatKeys(obsDefeatItems()).every((value) => next.includes(value)) ? null : next);
  }

  function normalizeSelection(ids) {
    const known = obsOrdered(ids || []);
    if (!known.length || known.includes('overlay')) return ['overlay'];
    const standalone = known.find(obsStandalone);
    return standalone ? [standalone] : known;
  }
  function saveSelection() {
    try {
      localStorage.setItem(OBS_SELECTION_KEY, JSON.stringify(app.obs.selected));
    } catch {}
  }
  async function loadObsCatalog() {
    const response = await fetch('./obs-cards.json', { cache: 'no-store' });
    if (!response.ok) throw new Error(`读取 OBS 卡片配置失败（HTTP ${response.status}）`);
    const catalog = await response.json();
    if (!Array.isArray(catalog) || catalog.some((card) => !card.id || !card.optionLabel || !card.route || !card.width || !card.height)) {
      throw new Error('OBS 卡片配置无效');
    }
    app.obs.catalog = catalog;
    let saved = null;
    try {
      saved = JSON.parse(localStorage.getItem(OBS_SELECTION_KEY) || 'null');
    } catch {}
    app.obs.selected = normalizeSelection(Array.isArray(saved) ? saved : null);
    app.obs.active = app.obs.selected[app.obs.selected.length - 1];
    renderObsOptions();
    renderObsUrl();
    renderObsPreview();
  }

  function renderObsOptions() {
    const box = $('#obs-options');
    if (box.childElementCount !== app.obs.catalog.length) {
      box.replaceChildren(...app.obs.catalog.map((card) => el('label', { class: 'obs-option', 'data-obs-card': card.id }, [
        el('input', { type: 'checkbox', value: card.id, 'data-obs-card-option': '' }),
        el('span', { text: card.optionLabel }),
      ])));
    }
    for (const option of box.querySelectorAll('.obs-option')) {
      const selected = app.obs.selected.includes(option.getAttribute('data-obs-card'));
      option.classList.toggle('is-selected', selected);
      option.querySelector('input').checked = selected;
    }
  }

  // 自动、时钟与其他类型互斥；至少保留一项，全部取消时回到自动；勾选哪种就预览哪种。
  function toggleObsCard(id, checked) {
    if (checked) {
      app.obs.selected = obsStandalone(id) ? [id] : obsOrdered([...app.obs.selected.filter((item) => !obsStandalone(item)), id]);
      app.obs.active = id;
    } else {
      app.obs.selected = normalizeSelection(app.obs.selected.filter((item) => item !== id));
      if (!app.obs.selected.includes(app.obs.active)) app.obs.active = app.obs.selected[0];
    }
    app.obs.copiedUrl = null;
    saveSelection();
    renderObsOptions();
    renderObsUrl();
    renderObsPreview();
  }
  $('#obs-options').addEventListener('change', (event) => {
    const input = event.target.closest('input[type="checkbox"]');
    if (input) toggleObsCard(input.value, input.checked);
  });

  function selectedObsRoute() {
    const standalone = app.obs.selected.find(obsStandalone);
    if (standalone) return obsCardOf(standalone).route;
    const keys = app.obs.selected
      .flatMap((id) => Array.from(new URL(obsCardOf(id).route, 'http://localhost').searchParams.keys()));
    return `/overlay?${keys.join('&')}`;
  }
  // 建议尺寸是卡片目录里的高分辨率尺寸。击倒数卡片的宽度按全部鲑鱼都显示时算（和卡片逻辑尺寸高 64 同样放大），
  // OBS 页面也按这个宽度缩放：在预览里隐藏或显示鲑鱼时，来源尺寸不用改，卡片高度也不变。
  const DEFEAT_CARD_HEIGHT = 64;
  function obsSourceSize(card) {
    const all = isDefeatCountCard(card.id) && cards ? obsDefeatItems() : null;
    if (!all || !(all.enemies.length || all.bosses.length)) return [card.width, card.height];
    return [cards.defeatCountWidth(all) * card.height / DEFEAT_CARD_HEIGHT, card.height];
  }
  function renderObsUrl() {
    const box = $('#obs-url');
    const card = obsCardOf(app.obs.active) || app.obs.catalog[0];
    if (!card) {
      box.replaceChildren();
      return;
    }
    const route = selectedObsRoute();
    const url = app.serviceOrigin ? new URL(route, app.serviceOrigin).href : route;
    const copy = el('button', { type: 'button', class: `button-primary${app.obs.copiedUrl === url ? ' is-copied' : ''}`, 'data-copy-overlay-url': '', text: app.obs.copiedUrl === url ? '已复制' : '复制' });
    copy.disabled = !app.serviceOrigin;
    copy.addEventListener('click', async () => {
      if (await copyText(url, copy, '复制 OBS 地址失败', () => { if (app.obs.copiedUrl === url) app.obs.copiedUrl = null; })) app.obs.copiedUrl = url;
    });
    box.replaceChildren(el('code', { text: url }), copy);
    const [width, height] = obsSourceSize(card);
    $('#obs-size-hint').textContent = `建议将浏览器来源宽高设为 ${width} × ${height}。`
      + (isDefeatCountCard(card.id) ? '增减显示项后自动同步，无需修改地址或尺寸。' : '');
  }
  const copyTimers = new WeakMap();
  async function copyText(text, button, failure, onReset) {
    try {
      if (navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(text);
      } else {
        const input = document.createElement('textarea');
        input.value = text;
        input.style.position = 'fixed';
        input.style.opacity = '0';
        document.body.appendChild(input);
        input.focus();
        input.select();
        document.execCommand('copy');
        input.remove();
      }
      button.textContent = '已复制';
      button.classList.add('is-copied');
      clearTimeout(copyTimers.get(button));
      copyTimers.set(button, setTimeout(() => {
        button.classList.remove('is-copied');
        if (button.textContent === '已复制') button.textContent = '复制';
        onReset?.();
      }, 2000));
      return true;
    } catch (error) {
      button.textContent = '复制失败';
      button.classList.remove('is-copied');
      setMessage(`${failure}：${String(error)}`, true);
      return false;
    }
  }

  // 卡片背景透明度：生成一行给 OBS “自定义 CSS” 用的样式，预览同步显示效果。
  const obsBackground = (transparency) => `rgba(${OBS_CARD_RGB}, ${(100 - transparency) / 100})`;
  const obsBackgroundCss = (transparency) => `:root {\n  --obs-card-background: ${obsBackground(transparency)};\n}`;
  function loadObsTransparency() {
    let saved = 0;
    try {
      saved = Number(localStorage.getItem(OBS_TRANSPARENCY_KEY) ?? 0);
    } catch {}
    app.obs.transparency = Number.isFinite(saved) ? Math.min(100, Math.max(0, Math.round(saved))) : 0;
  }
  function renderObsTransparency() {
    const value = app.obs.transparency;
    const css = obsBackgroundCss(value);
    $('#obs-transparency').value = String(value);
    $('#obs-transparency-value').textContent = `${value}%`;
    $('#obs-preview').style.setProperty('--obs-card-background', obsBackground(value));
    const copy = el('button', { type: 'button', class: `button-primary${app.obs.copiedCss === css ? ' is-copied' : ''}`, 'data-copy-overlay-css': '', text: app.obs.copiedCss === css ? '已复制' : '复制' });
    copy.addEventListener('click', async () => {
      if (await copyText(css, copy, '复制 CSS 失败', () => { if (app.obs.copiedCss === css) app.obs.copiedCss = null; })) app.obs.copiedCss = css;
    });
    $('#obs-css').replaceChildren(el('code', { text: css }), copy);
  }
  $('#obs-transparency').addEventListener('input', (event) => {
    app.obs.transparency = Number(event.target.value);
    renderObsTransparency();
  });
  $('#obs-transparency').addEventListener('change', () => {
    try {
      localStorage.setItem(OBS_TRANSPARENCY_KEY, String(app.obs.transparency));
    } catch {}
  });

  function obsLatestTimes(states) {
    const time = (value) => {
      const parsed = Date.parse(value ?? '');
      return Number.isFinite(parsed) ? parsed : null;
    };
    return {
      'bankara-match': time(states?.bankaraMatch?.selected?.played_time),
      'x-match': time(states?.xMatch?.selected?.played_time),
      'salmon-run': time(states?.overlay?.salmon_run?.played_time),
    };
  }
  async function refreshOverlayStates() {
    const accountId = app.activeAccountId;
    if (!accountId) {
      app.obs.states = null;
      dashboard.setSalmonRun(null);
      renderObsPreview();
      return;
    }
    const requestId = ++overlayRequest;
    try {
      const [overlay, xMatch, bankaraMatch] = await Promise.all([
        invoke('get_overlay_state', { accountId }),
        invoke('get_overlay_state', { accountId, matchType: 'xmatch' }),
        invoke('get_overlay_state', { accountId, matchType: 'bankaramatch' }),
      ]);
      if (requestId !== overlayRequest || accountId !== app.activeAccountId) return;
      const states = { overlay, xMatch, bankaraMatch };
      const latest = obsLatestTimes(states);
      // 多选时，所选类型里有新记录就把预览切过去，和 OBS 里的切换一致。
      if (app.obs.latest && !app.obs.selected.includes('overlay')) {
        const fresh = app.obs.selected
          .filter((id) => latest[id] != null && (app.obs.latest[id] == null || latest[id] > app.obs.latest[id]))
          .sort((a, b) => latest[b] - latest[a]);
        if (fresh.length) app.obs.active = fresh[0];
      }
      app.obs.latest = latest;
      app.obs.states = states;
      app.obs.dataError = false;
      dashboard.setSalmonRun(overlay?.salmon_run);
    } catch {
      if (requestId !== overlayRequest || accountId !== app.activeAccountId) return;
      app.obs.dataError = true;
    }
    renderObsPreview();
  }

  function renderObsPreview() {
    const card = obsCardOf(app.obs.active);
    const box = $('#obs-preview');
    if (!card) {
      box.replaceChildren();
      return;
    }
    $('#obs-preview-title').textContent = isDefeatCountCard(card.id) ? `预览：${card.optionLabel}（点击图标可显示或隐藏）` : `预览：${card.optionLabel}`;
    const [width, height] = obsSourceSize(card);
    $('#obs-preview-size').textContent = `卡片尺寸：${width} × ${height}`;
    let preview = box.querySelector('.overlay-preview');
    if (!preview || preview.dataset.card !== card.id) {
      preview = el('div', { class: 'overlay-preview', 'data-card': card.id }, el('div', { class: 'overlay-preview__viewport' }, el('div', { class: 'overlay-preview__scale' })));
      box.replaceChildren(preview);
    }
    const scale = preview.querySelector('.overlay-preview__scale');
    const states = app.obs.states;
    const dataError = card.id !== 'clock' && (
      activeAccount()?.login_expired || obsSyncFailed(app.syncStatus)
      || (card.id === 'defeat-counts'
        ? app.facts.accountId === app.activeAccountId && app.facts.error
        : app.obs.dataError)
    );
    let hasData = false;
    if (card.id === 'clock') {
      // 时钟不需要账号数据，直接显示本机时间。
      hasData = Boolean(cards?.updateClock(scale));
    } else if (!dataError && isDefeatCountCard(card.id)) {
      // 累计击倒数用「鲑鱼跑记录」；本期击倒数沿用鲑鱼跑卡片对最近一期的分组。
      // 图片走本地图片缓存；换账号后等新账号的数据读完再显示。
      const factsReady = app.facts.status === 'ready' && app.facts.accountId === app.activeAccountId;
      const source = card.id === 'defeat-counts'
        ? dashboard.coopRecord()
        : states?.overlay?.salmon_run?.defeat_counts;
      const roster = card.id === 'current-defeat-counts' ? dashboard.coopRecord() : null;
      hasData = Boolean((card.id === 'defeat-counts' ? factsReady : source)
        && cards?.updateDefeatCounts(scale, source, records.imageSrc, undefined, roster));
    } else if (!dataError && cards && states) {
      if (card.id === 'overlay') {
        const type = cards.updateAuto(scale, states.overlay, records.imageSrc);
        hasData = type === 'salmon-run' ? Boolean(states.overlay?.salmon_run) : Boolean(states.overlay?.selected);
      } else if (card.id === 'salmon-run') {
        hasData = cards.updateSalmonRun(scale, states.overlay);
      } else if (card.id === 'x-match') {
        hasData = cards.update(scale, states.xMatch, records.imageSrc);
      } else if (card.id === 'bankara-match') {
        hasData = cards.update(scale, states.bankaraMatch, records.imageSrc);
      }
    }
    let empty = box.querySelector('.obs-empty');
    if (!hasData) {
      if (!empty) {
        empty = el('div', { class: 'obs-empty' });
        box.append(empty);
      }
      const text = dataError ? cards.dataErrorText
        : app.activeAccountId ? OBS_EMPTY[card.id] : '添加账号并同步后显示卡片预览。';
      const addAccount = !dataError && !app.activeAccountId && app.accountsLoaded
        ? el('button', { type: 'button', class: 'button-primary', text: '添加账号' })
        : null;
      if (addAccount) addAccount.addEventListener('click', startLogin);
      empty.replaceChildren(...present(el('span', { text }), addAccount));
      preview.hidden = true;
      return;
    }
    empty?.remove();
    preview.hidden = false;
    if (isDefeatCountCard(card.id)) {
      // 预览显示全部鲑鱼，OBS 里不显示的调暗；点一下（或按回车、空格）切换。
      const keys = new Set(defeatKeys(obsSelectedDefeats()));
      for (const cell of scale.querySelectorAll('[data-defeat-key]')) {
        const shown = keys.has(cell.dataset.defeatKey);
        const name = cell.querySelector('img')?.alt || cell.title;
        const last = shown && keys.size === 1;
        cell.classList.toggle('is-unselected', !shown);
        cell.setAttribute('role', 'button');
        cell.setAttribute('tabindex', '0');
        cell.setAttribute('aria-pressed', String(shown));
        cell.setAttribute('aria-label', name);
        // 只剩一种时不能再隐藏，卡片不会变空。
        cell.setAttribute('aria-disabled', String(last));
        cell.title = last ? `${name}（至少显示一种）` : `${name}（点击${shown ? '隐藏' : '显示'}）`;
        cell.onclick = () => toggleObsDefeat(cell.dataset.defeatKey);
        cell.onkeydown = (event) => {
          if (event.key !== 'Enter' && event.key !== ' ') return;
          event.preventDefault();
          toggleObsDefeat(cell.dataset.defeatKey);
        };
      }
      renderObsUrl();
    }
    fitObsPreview();
    if (card.id === 'clock') scheduleObsClock();
  }
  // 时钟预览每到整秒刷新；离开这一页或换成其他卡片后停下。
  let obsClockTimer = 0;
  function scheduleObsClock() {
    clearTimeout(obsClockTimer);
    obsClockTimer = setTimeout(() => {
      const scale = $('#obs-preview .overlay-preview[data-card="clock"] .overlay-preview__scale');
      if (app.view !== 'obs' || !scale) return;
      cards.updateClock(scale);
      scheduleObsClock();
    }, 1000 - (Date.now() % 1000));
  }
  const supportsZoom = Boolean(window.CSS?.supports?.('zoom', '1.5'));
  function fitObsPreview() {
    const stage = $('#obs-preview');
    const preview = stage?.querySelector('.overlay-preview');
    const viewport = preview?.querySelector('.overlay-preview__viewport');
    const scale = preview?.querySelector('.overlay-preview__scale');
    const card = preview?.querySelector('.overlay-card, .salmon-run-card, .clock-card, .defeat-count-card');
    if (!stage || !viewport || !scale || !card) return;
    if (supportsZoom) scale.style.zoom = '';
    const simple = isSimpleMode();
    const maxScale = simple && !isDefeatCountCard(preview.dataset.card) ? 2.5 : 1;
    const widthRatio = scale.offsetWidth > 0 && preview.clientWidth > 0 ? preview.clientWidth / scale.offsetWidth : 1;
    let heightRatio = Infinity;
    if (simple && scale.offsetHeight > 0 && stage.clientHeight > 0) {
      const style = getComputedStyle(stage);
      const innerHeight = stage.clientHeight - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom);
      if (innerHeight > 0) heightRatio = innerHeight / scale.offsetHeight;
    }
    const ratio = Math.max(0.1, Math.min(maxScale, widthRatio, heightRatio));
    if (supportsZoom) {
      scale.style.transform = '';
      scale.style.zoom = String(ratio);
      viewport.style.height = '';
    } else {
      scale.style.zoom = '';
      scale.style.transform = `scale(${ratio})`;
      viewport.style.height = `${Math.ceil(scale.offsetHeight * ratio)}px`;
    }
  }

  // 标题栏贴住窗口顶部时（top: -1px，露出的部分少了一像素）加上底色和分隔线。
  const topbar = $('.topbar');
  new IntersectionObserver(([entry]) => topbar.classList.toggle('is-stuck', entry.intersectionRatio < 1), { threshold: [1] }).observe(topbar);

  // 窗口宽度变化时重新绘制图表
  let lastWidth = 0;
  let resizeFrame = 0;
  new ResizeObserver((entries) => {
    const width = Math.round(entries[0].contentRect.width);
    if (width === lastWidth) return;
    lastWidth = width;
    cancelAnimationFrame(resizeFrame);
    resizeFrame = requestAnimationFrame(() => keepScroll(() => {
      if (app.view === 'overview') renderOverview();
      else if (analysis.VIEWS.includes(app.view)) renderAnalysis(app.view);
      else if (app.view === 'obs') fitObsPreview();
    }));
  }).observe($('.main'));
  let obsResizeFrame = 0;
  new ResizeObserver(() => {
    if (app.view !== 'obs') return;
    cancelAnimationFrame(obsResizeFrame);
    obsResizeFrame = requestAnimationFrame(fitObsPreview);
  }).observe($('#obs-preview'));

  const initialSavedMode = savedAppMode();
  applyAppMode(initialSavedMode || 'standard', { persist: false, navigate: false, resizeWindow: Boolean(initialSavedMode) });
  let lastView = null;
  try {
    lastView = localStorage.getItem(VIEW_KEY);
  } catch {}
  showView(location.hash.slice(1) || lastView || (isSimpleMode() ? 'obs' : 'overview'));
  if (!initialSavedMode) openModeSetupDialog();
  renderSyncStatus(null);
  loadObsTransparency();
  renderObsTransparency();
  // 字体加载完再画一次当前页面，场地名等标签的宽度按实际字体计算。
  document.fonts?.ready.then(() => {
    renderDataView();
  });
  loadObsCatalog().catch((error) => setMessage(String(error), true));
  loadObsDefeatSelection();
  refreshAccounts().catch((error) => {
    app.accountsLoaded = true;
    setMessage(String(error), true);
    renderDataView();
  });
  refreshSyncStatus();
  refreshServiceStatus();
  window.setInterval(refreshSyncStatus, 1000);
  window.setInterval(refreshServiceStatus, 2000);
  window.setInterval(() => {
    if (app.view === 'obs') refreshOverlayStates();
  }, 5000);
})();
