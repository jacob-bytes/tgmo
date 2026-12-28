(() => {
  'use strict';

  const tg = window.Telegram && window.Telegram.WebApp ? window.Telegram.WebApp : null;

  const ICONS = {
    'arrow-left':
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M19 12H5"/><path d="m12 19-7-7 7-7"/></svg>',
    'chevron-right':
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="m9 18 6-6-6-6"/></svg>',
    'external-link':
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M15 3h6v6"/><path d="M10 14 21 3"/><path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/></svg>',
    alert:
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M10.3 3.7 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.7a2 2 0 0 0-3.4 0Z"/><path d="M12 9v4"/><path d="M12 17h.01"/></svg>',
    refresh:
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a9 9 0 1 1-2.64-6.36"/><path d="M21 3v6h-6"/></svg>',
    package:
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="m7.5 4.27 9 5.15"/><path d="M21 8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16Z"/><path d="m3.3 7 8.7 5 8.7-5"/><path d="M12 22V12"/></svg>',
    layers:
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="m12 2 9 5-9 5-9-5 9-5Z"/><path d="m3 12 9 5 9-5"/><path d="m3 17 9 5 9-5"/></svg>',
    bookmark:
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M19 21l-7-4-7 4V5a2 2 0 0 1 2-2h10a2 2 0 0 1 2 2z"/></svg>',
    check:
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m5 12 4 4L19 6"/></svg>',
    plus:
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M12 5v14"/><path d="M5 12h14"/></svg>',
    play:
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="m7 4 13 8-13 8V4Z"/></svg>',
    pause:
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M8 5v14"/><path d="M16 5v14"/></svg>',
    trash:
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M3 6h18"/><path d="M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"/><path d="M19 6l-1 14a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2L5 6"/><path d="M10 11v6"/><path d="M14 11v6"/></svg>',
    clock:
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/></svg>',
    shield:
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10Z"/><path d="m9 12 2 2 4-4"/></svg>',
    'message-circle':
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M21 11.5a8.4 8.4 0 0 1-9 8.4 8.5 8.5 0 0 1-3.8-.9L3 21l1.9-4.8A8.4 8.4 0 0 1 3.6 11.5a8.4 8.4 0 0 1 8.4-8.4h.5a8.4 8.4 0 0 1 8.5 8.4Z"/></svg>',
    smartphone:
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="6" y="2" width="12" height="20" rx="2"/><path d="M12 18h.01"/></svg>',
    'wifi-off':
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="m2 2 20 20"/><path d="M8.5 16.5a5 5 0 0 1 7 0"/><path d="M5 12.5a10 10 0 0 1 5.2-2.4"/><path d="M15.8 10.2A10 10 0 0 1 19 12.5"/><path d="M2 8.8a15 15 0 0 1 4.2-2.5"/><path d="M10.7 5.1A15 15 0 0 1 22 8.8"/><path d="M12 20h.01"/></svg>',
    store:
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M3 9 4.5 4h15L21 9"/><path d="M4 9v11h16V9"/><path d="M9 20v-6h6v6"/></svg>',
  };

  const appEl = document.getElementById('app');
  const viewEl = document.getElementById('view');
  const userChipEl = document.getElementById('user-chip');
  const toastEl = document.getElementById('toast');
  const tabs = {
    explore: document.getElementById('tab-explore'),
    subscriptions: document.getElementById('tab-subs'),
  };
  const PAGE_SIZE = 20;

  const state = {
    initData: tg ? tg.initData || '' : '',
    me: null,
    subscriptions: [],
    current: { name: 'explore', q: '', limit: PAGE_SIZE },
    history: [],
    loadTicket: 0,
    gated: true,
    toastTimer: 0,
    telegramBound: false,
  };

  function appendChildren(node, children) {
    for (const child of children) {
      if (child === null || child === undefined || child === false) {
        continue;
      }
      if (Array.isArray(child)) {
        appendChildren(node, child);
      } else if (child instanceof Node) {
        node.appendChild(child);
      } else {
        node.appendChild(document.createTextNode(String(child)));
      }
    }
  }

  function el(tag, props, ...children) {
    const node = document.createElement(tag);
    if (props) {
      for (const [key, value] of Object.entries(props)) {
        if (value === false || value === null || value === undefined) {
          continue;
        }
        if (key === 'class') {
          node.className = value;
        } else if (key === 'text') {
          node.textContent = value;
        } else if (key === 'dataset') {
          Object.assign(node.dataset, value);
        } else if (key.startsWith('on') && typeof value === 'function') {
          node.addEventListener(key.slice(2).toLowerCase(), value);
        } else if (value === true) {
          node.setAttribute(key, '');
        } else {
          node.setAttribute(key, String(value));
        }
      }
    }
    appendChildren(node, children);
    return node;
  }

  function fragment(...children) {
    const node = document.createDocumentFragment();
    appendChildren(node, children);
    return node;
  }

  function icon(name, extraClass = '') {
    const node = document.createElement('span');
    node.className = 'icon' + (extraClass ? ` ${extraClass}` : '');
    node.setAttribute('aria-hidden', 'true');
    node.innerHTML = ICONS[name] || '';
    return node;
  }

  function isLightHex(value) {
    const match = /^#?([0-9a-f]{3}|[0-9a-f]{6})$/i.exec(value || '');
    if (!match) {
      return null;
    }
    let hex = match[1];
    if (hex.length === 3) {
      hex = hex
        .split('')
        .map((character) => character + character)
        .join('');
    }
    const channel = (offset) => parseInt(hex.slice(offset, offset + 2), 16) / 255;
    const linear = (value) =>
      value <= 0.04045 ? value / 12.92 : Math.pow((value + 0.055) / 1.055, 2.4);
    const luminance =
      0.2126 * linear(channel(0)) + 0.7152 * linear(channel(2)) + 0.0722 * linear(channel(4));
    return luminance > 0.45;
  }

  function applyTelegramTheme() {
    const root = document.documentElement;
    if (!tg) {
      const prefersDark =
        window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)').matches;
      root.dataset.theme = prefersDark ? 'dark' : 'light';
      return;
    }
    const params = tg.themeParams || {};
    const mapping = {
      bg_color: '--tg-bg',
      secondary_bg_color: '--tg-secondary-bg',
      text_color: '--tg-text',
      hint_color: '--tg-hint',
      link_color: '--tg-link',
      destructive_text_color: '--tg-destructive',
    };
    for (const [prop, cssVar] of Object.entries(mapping)) {
      const value = params[prop];
      if (typeof value === 'string' && value.trim()) {
        root.style.setProperty(cssVar, value.trim());
      }
    }
    let theme = tg.colorScheme === 'dark' ? 'dark' : tg.colorScheme === 'light' ? 'light' : null;
    if (!theme) {
      const light = isLightHex(params.bg_color);
      theme = light === null ? 'light' : light ? 'light' : 'dark';
    }
    root.dataset.theme = theme;
  }

  function formatTime(value) {
    if (!value) {
      return '—';
    }
    const date = new Date(value);
    if (Number.isNaN(date.getTime())) {
      return '—';
    }
    try {
      return new Intl.DateTimeFormat(undefined, {
        year: 'numeric',
        month: 'short',
        day: 'numeric',
        hour: '2-digit',
        minute: '2-digit',
        timeZoneName: 'short',
      }).format(date);
    } catch (_) {
      return date.toISOString().replace('T', ' ').replace(/\.\d{3}Z$/, ' UTC');
    }
  }

  function statusInfo(value) {
    if (value === 'in_stock') {
      return { label: '有货', className: 'status-in' };
    }
    if (value === 'out_of_stock') {
      return { label: '缺货', className: 'status-out' };
    }
    return { label: '未知', className: 'status-unknown' };
  }

  function targetKindLabel(value) {
    if (value === 'merchant') {
      return '整个商家';
    }
    if (value === 'source') {
      return '品类';
    }
    if (value === 'offer') {
      return '商品';
    }
    return value || '目标';
  }

  function safeHttpUrl(value) {
    try {
      const url = new URL(value);
      return url.protocol === 'http:' || url.protocol === 'https:' ? url.toString() : null;
    } catch (_) {
      return null;
    }
  }

  function initial(value) {
    const characters = Array.from(String(value || '').trim());
    return characters.length ? characters[0].toUpperCase() : '?';
  }

  function showToast(message, action) {
    window.clearTimeout(state.toastTimer);
    const children = [el('span', { class: 'toast-message', text: message })];
    if (action) {
      const actionButton = el('button', {
        class: 'toast-action',
        type: 'button',
        text: action.label,
        onclick: async () => {
          actionButton.disabled = true;
          try {
            await action.onClick();
          } catch (error) {
            handleActionError(error);
          }
        },
      });
      children.push(actionButton);
    }
    toastEl.replaceChildren(...children);
    toastEl.classList.toggle('has-action', Boolean(action));
    toastEl.classList.add('is-visible');
    state.toastTimer = window.setTimeout(() => {
      toastEl.classList.remove('is-visible');
    }, action ? 6000 : 2800);
  }

  function hapticSuccess() {
    try {
      if (tg && tg.HapticFeedback && typeof tg.HapticFeedback.notificationOccurred === 'function') {
        tg.HapticFeedback.notificationOccurred('success');
      }
    } catch (_) {
      // Haptics are optional.
    }
  }

  function confirmDialog(message) {
    return new Promise((resolve) => {
      if (tg && typeof tg.showConfirm === 'function') {
        try {
          tg.showConfirm(message, (confirmed) => resolve(Boolean(confirmed)));
          return;
        } catch (_) {
          // Fall through to the browser confirm below.
        }
      }
      resolve(window.confirm(message));
    });
  }

  async function api(path, options = {}) {
    const headers = { 'X-Telegram-Init-Data': state.initData };
    const request = { method: options.method || 'GET', headers };
    if (options.body !== undefined) {
      headers['Content-Type'] = 'application/json';
      request.body = JSON.stringify(options.body);
    }
    let response;
    try {
      response = await fetch(path, request);
    } catch (_) {
      const error = new Error('网络连接失败，请检查网络后重试');
      error.code = 'network';
      throw error;
    }
    if (response.status === 204) {
      return null;
    }
    let payload = null;
    try {
      payload = await response.json();
    } catch (_) {
      payload = null;
    }
    if (!response.ok) {
      const error = new Error((payload && payload.message) || '请求失败，请稍后重试');
      error.status = response.status;
      error.code = payload && payload.code;
      throw error;
    }
    return payload;
  }

  function setUserChip(me) {
    if (!me) {
      userChipEl.replaceChildren();
      userChipEl.hidden = true;
      return;
    }
    const name = me.first_name || me.username || 'Telegram 用户';
    userChipEl.replaceChildren(
      el('span', { class: 'user-avatar', 'aria-hidden': 'true', text: initial(name) }),
      el('span', { class: 'user-name', text: name }),
    );
    userChipEl.title = me.is_admin ? `${name}（管理员）` : name;
    userChipEl.hidden = false;
  }

  function setGated(gated) {
    state.gated = gated;
    appEl.classList.toggle('is-gated', gated);
  }

  function updateActiveTab() {
    const active = state.current.name === 'subscriptions' ? 'subscriptions' : 'explore';
    for (const [name, button] of Object.entries(tabs)) {
      if (name === active) {
        button.setAttribute('aria-current', 'page');
      } else {
        button.removeAttribute('aria-current');
      }
    }
  }

  function updateBackButtonVisibility() {
    if (!tg || !tg.BackButton) {
      return;
    }
    if (!state.gated && state.history.length > 0) {
      tg.BackButton.show();
    } else {
      tg.BackButton.hide();
    }
  }

  function pageHeader({ eyebrow, title, subtitle, back = false }) {
    const children = [];
    if (back) {
      children.push(
        el(
          'button',
          {
            class: 'back-button',
            type: 'button',
            'aria-label': '返回上一页',
            onclick: goBack,
          },
          icon('arrow-left'),
          el('span', { text: '返回' }),
        ),
      );
    }
    if (eyebrow) {
      children.push(el('p', { class: 'eyebrow', text: eyebrow }));
    }
    children.push(el('h1', { class: 'page-title', text: title }));
    if (subtitle) {
      children.push(el('p', { class: 'page-subtitle', text: subtitle }));
    }
    return el('header', { class: 'page-head' }, ...children);
  }

  function sectionHead(title, note) {
    return el(
      'div',
      { class: 'section-head' },
      el('h2', { class: 'section-title', text: title }),
      note ? el('span', { class: 'section-note', text: note }) : null,
    );
  }

  function makeButton({ label, onClick, variant = 'primary', iconName, ariaLabel, compact = false }) {
    const props = {
      class: `btn btn-${variant}${compact ? ' btn-compact' : ''}`,
      type: 'button',
      'aria-label': ariaLabel,
    };
    if (onClick) {
      props.onclick = onClick;
    }
    return el(
      'button',
      props,
      iconName ? icon(iconName) : null,
      el('span', { class: 'btn-label', text: label }),
    );
  }

  function makeLinkButton({ label, href, iconName }) {
    return el(
      'a',
      {
        class: 'btn btn-subtle btn-compact',
        href,
        target: '_blank',
        rel: 'noopener noreferrer',
        onclick: (event) => {
          const url = safeHttpUrl(href);
          if (url && tg && typeof tg.openLink === 'function') {
            event.preventDefault();
            tg.openLink(url);
          }
        },
      },
      icon(iconName),
      el('span', { class: 'btn-label', text: label }),
    );
  }

  function notice({ tone = 'warning', iconName = 'alert', text }) {
    return el(
      'div',
      {
        class: `notice notice-${tone}`,
        role: tone === 'danger' || tone === 'warning' ? 'alert' : 'status',
      },
      icon(iconName),
      el('div', { class: 'notice-text', text }),
    );
  }

  function emptyState({ iconName, title, text, actionLabel, actionIcon, onAction }) {
    return el(
      'div',
      { class: 'empty-state' },
      el('span', { class: 'empty-icon' }, icon(iconName)),
      el('h2', { class: 'empty-title', text: title }),
      el('p', { class: 'empty-text', text }),
      actionLabel && onAction
        ? makeButton({ label: actionLabel, iconName: actionIcon, onClick: onAction })
        : null,
    );
  }

  function skeletonCard() {
    return el(
      'div',
      { class: 'card skeleton-card', 'aria-hidden': 'true' },
      el('div', { class: 'skeleton skeleton-avatar' }),
      el(
        'div',
        { class: 'skeleton-lines' },
        el('div', { class: 'skeleton skeleton-line long' }),
        el('div', { class: 'skeleton skeleton-line short' }),
      ),
    );
  }

  function showLoading() {
    viewEl.setAttribute('aria-busy', 'true');
    viewEl.replaceChildren(
      el(
        'div',
        { class: 'view-stack' },
        el('span', { class: 'sr-only', text: '加载中' }),
        el('div', { class: 'skeleton skeleton-eyebrow', 'aria-hidden': 'true' }),
        el('div', { class: 'skeleton skeleton-title', 'aria-hidden': 'true' }),
        el('div', { class: 'skeleton skeleton-subtitle', 'aria-hidden': 'true' }),
        skeletonCard(),
        skeletonCard(),
        skeletonCard(),
      ),
    );
  }

  function setButtonBusy(button, busy) {
    if (!button) {
      return;
    }
    const label = button.querySelector('.btn-label');
    if (busy) {
      if (label) {
        button.dataset.idleLabel = label.textContent || '';
        label.textContent = '处理中…';
      }
      button.disabled = true;
      button.classList.add('is-busy');
      button.setAttribute('aria-busy', 'true');
    } else {
      if (label && button.dataset.idleLabel) {
        label.textContent = button.dataset.idleLabel;
      }
      button.disabled = false;
      button.classList.remove('is-busy');
      button.removeAttribute('aria-busy');
    }
  }

  async function runAction(button, task) {
    if (button && button.disabled) {
      return;
    }
    setButtonBusy(button, true);
    try {
      await task();
    } catch (error) {
      handleActionError(error);
    } finally {
      if (button && button.isConnected) {
        setButtonBusy(button, false);
      }
    }
  }

  function targetSubscriptionButton(kind, id, emptyLabel, subscriptions) {
    const subscription = subscriptions.find(
      (item) => item.target_kind === kind && item.target_id === id,
    );
    if (subscription && subscription.enabled) {
      return makeButton({
        label: '已订阅 · 管理',
        iconName: 'check',
        variant: 'subtle',
        ariaLabel: '已订阅，管理订阅',
        onClick: () => switchTab('subscriptions'),
      });
    }
    if (subscription && !subscription.enabled) {
      return makeButton({
        label: '恢复订阅',
        iconName: 'refresh',
        variant: 'primary',
        ariaLabel: '恢复订阅',
        onClick: (event) => subscribeTarget(kind, id, event.currentTarget),
      });
    }
    return makeButton({
      label: emptyLabel,
      iconName: 'plus',
      variant: 'primary',
      onClick: (event) => subscribeTarget(kind, id, event.currentTarget),
    });
  }

  function subscribeTarget(kind, id, button) {
    return runAction(button, async () => {
      await api('/api/subscriptions', {
        method: 'POST',
        body: { target_kind: kind, target_id: id },
      });
      showToast('已订阅，补货时会通知你');
      hapticSuccess();
      await loadCurrent({ preserveScroll: true, focus: false });
    });
  }

  function toggleSubscription(subscription, button) {
    return runAction(button, async () => {
      await api(`/api/subscriptions/${subscription.id}`, {
        method: 'PATCH',
        body: { enabled: !subscription.enabled },
      });
      showToast(subscription.enabled ? '已暂停该订阅' : '已恢复该订阅');
      await loadCurrent({ preserveScroll: true, focus: false });
    });
  }

  function setAllSubscriptions(enabled, button) {
    const targets = state.subscriptions.filter(
      (subscription) => subscription.enabled !== enabled,
    );
    if (!targets.length) {
      return;
    }
    return runAction(button, async () => {
      for (const subscription of targets) {
        await api(`/api/subscriptions/${subscription.id}`, {
          method: 'PATCH',
          body: { enabled },
        });
      }
      showToast(`已${enabled ? '恢复' : '暂停'} ${targets.length} 条订阅`);
      hapticSuccess();
      await loadCurrent({ preserveScroll: true, focus: false });
    });
  }

  async function removeSubscription(subscription, button) {
    const confirmed = await confirmDialog(`取消订阅「${subscription.title}」？`);
    if (!confirmed) {
      return;
    }
    await runAction(button, async () => {
      await api(`/api/subscriptions/${subscription.id}`, { method: 'DELETE' });
      showToast('已取消订阅', {
        label: '撤销',
        onClick: async () => {
          await api('/api/subscriptions', {
            method: 'POST',
            body: {
              target_kind: subscription.target_kind,
              target_id: subscription.target_id,
            },
          });
          showToast('已恢复订阅');
          hapticSuccess();
          await loadCurrent({ preserveScroll: true, focus: false });
        },
      });
      await loadCurrent({ preserveScroll: true, focus: false });
    });
  }

  function handleActionError(error) {
    if (error.status === 401) {
      setUserChip(null);
      renderGate('登录已过期', '请关闭 Mini App 后重新打开。', { iconName: 'shield' });
      return;
    }
    if (error.status === 403 && error.code === 'not_registered') {
      setUserChip(null);
      renderGate('需要先注册', '请先在 Bot 私聊中发送 /start，然后点重试。', {
        iconName: 'message-circle',
        actionLabel: '已发送 /start，重试',
        onAction: boot,
      });
      return;
    }
    showToast(error.message || '操作失败，请稍后重试');
  }

  function switchTab(name) {
    if (state.gated) {
      return;
    }
    state.history = [];
    state.current = { name, q: '', limit: PAGE_SIZE };
    loadCurrent();
  }

  function openView(view) {
    if (state.gated) {
      return;
    }
    state.history.push({ view: state.current, scroll: window.scrollY });
    state.current = view;
    loadCurrent();
  }

  function goBack() {
    if (state.gated) {
      return;
    }
    const previous = state.history.pop();
    if (!previous) {
      return;
    }
    state.current = previous.view;
    loadCurrent({ scrollTo: previous.scroll });
  }

  function pageLimit(view) {
    const limit = Number(view.limit);
    return Number.isInteger(limit) && limit > 0 ? Math.min(limit, 200) : PAGE_SIZE;
  }

  async function fetchViewData(view) {
    const limit = pageLimit(view);
    if (view.name === 'explore') {
      const params = new URLSearchParams({ limit: String(limit + 1) });
      const query = (view.q || '').trim();
      if (query) {
        params.set('q', query);
      }
      const [merchantRows, subscriptions] = await Promise.all([
        api(`/api/catalog/merchants?${params.toString()}`),
        api('/api/subscriptions'),
      ]);
      return {
        merchants: merchantRows.slice(0, limit),
        hasMore: merchantRows.length > limit,
        subscriptions,
      };
    }
    if (view.name === 'subscriptions') {
      return { subscriptions: await api('/api/subscriptions') };
    }
    if (view.name === 'merchant') {
      const [detail, subscriptions] = await Promise.all([
        api(`/api/catalog/merchants/${view.id}`),
        api('/api/subscriptions'),
      ]);
      return { detail, subscriptions };
    }
    if (view.name === 'source') {
      const params = new URLSearchParams({
        limit: String(limit + 1),
        status: view.status || 'all',
        sort: view.sort || 'recent',
      });
      const query = (view.q || '').trim();
      if (query) {
        params.set('q', query);
      }
      const [detail, subscriptions] = await Promise.all([
        api(`/api/catalog/sources/${view.id}?${params.toString()}`),
        api('/api/subscriptions'),
      ]);
      const hasMore = detail.offers.length > limit;
      if (hasMore) {
        detail.offers = detail.offers.slice(0, limit);
      }
      return { detail, subscriptions, hasMore };
    }
    if (view.name === 'offer') {
      const [detail, subscriptions] = await Promise.all([
        api(`/api/catalog/offers/${view.id}`),
        api('/api/subscriptions'),
      ]);
      return { offer: detail.offer, history: detail.history, subscriptions };
    }
    throw new Error('未知页面');
  }

  function merchantCard(merchant) {
    return el(
      'button',
      {
        class: 'list-card',
        type: 'button',
        onclick: () => openView({ name: 'merchant', id: merchant.id }),
      },
      el('span', { class: 'avatar', 'aria-hidden': 'true', text: initial(merchant.name) }),
      el(
        'span',
        { class: 'list-card-body' },
        el('span', { class: 'list-card-title', text: merchant.name }),
        el('span', { class: 'list-card-meta', text: '查看品类与商品' }),
      ),
      el('span', { class: 'list-chevron' }, icon('chevron-right')),
    );
  }

  function sourceCard(source) {
    return el(
      'button',
      {
        class: 'list-card',
        type: 'button',
        onclick: () => openView({ name: 'source', id: source.id }),
      },
      el('span', { class: 'icon-tile', 'aria-hidden': 'true' }, icon('layers')),
      el(
        'span',
        { class: 'list-card-body' },
        el('span', { class: 'list-card-title', text: source.label }),
        el('span', { class: 'list-card-meta', text: '查看商品与库存' }),
      ),
      el('span', { class: 'list-chevron' }, icon('chevron-right')),
    );
  }

  function offerCard(offer, subscriptions) {
    const status = statusInfo(offer.stock_state);
    const meta = [];
    if (offer.price_text) {
      meta.push(el('span', { class: 'meta-item', text: offer.price_text }));
    }
    if (offer.stock_quantity !== null && offer.stock_quantity !== undefined) {
      meta.push(el('span', { class: 'meta-item', text: `库存 ${offer.stock_quantity}` }));
    }
    meta.push(
      el('span', {
        class: 'meta-item',
        text: `最近确认 ${formatTime(offer.last_verified_at)}`,
      }),
    );
    const actions = [];
    const url = safeHttpUrl(offer.url);
    if (url) {
      actions.push(makeLinkButton({ label: '商品页', href: url, iconName: 'external-link' }));
    }
    actions.push(
      makeButton({
        label: '历史',
        iconName: 'clock',
        variant: 'subtle',
        compact: true,
        ariaLabel: `查看 ${offer.name} 的历史记录`,
        onClick: () => openView({ name: 'offer', id: offer.id }),
      }),
    );
    actions.push(targetSubscriptionButton('offer', offer.id, '订阅', subscriptions));
    return el(
      'article',
      { class: 'card offer-card' },
      el(
        'div',
        { class: 'offer-head' },
        el('h3', { class: 'offer-title', text: offer.name }),
        el(
          'span',
          { class: `status-badge ${status.className}` },
          el('span', { class: 'status-dot', 'aria-hidden': 'true' }),
          status.label,
        ),
      ),
      el('div', { class: 'offer-meta' }, ...meta),
      el('div', { class: 'offer-actions' }, ...actions),
    );
  }

  function historyCard(item, previous, isBaseline) {
    const status = statusInfo(item.stock_state);
    const details = [];
    if (item.price_text) {
      details.push(item.price_text);
    }
    if (item.stock_quantity !== null && item.stock_quantity !== undefined) {
      details.push(`数量 ${item.stock_quantity}`);
    }
    const changes = [];
    if (previous) {
      if (previous.stock_state !== item.stock_state) {
        changes.push({
          tone: 'stock',
          text: `库存 ${statusInfo(previous.stock_state).label} → ${status.label}`,
        });
      }
      const previousPrice = previous.price_text || '未标注';
      const currentPrice = item.price_text || '未标注';
      if (previousPrice !== currentPrice) {
        changes.push({
          tone: 'price',
          text: `价格 ${previousPrice} → ${currentPrice}`,
        });
      }
    } else if (isBaseline) {
      changes.push({ tone: 'baseline', text: '基线' });
    }
    return el(
      'article',
      { class: 'history-item' },
      el('div', { class: 'history-time', text: formatTime(item.observed_at) }),
      el(
        'div',
        { class: 'history-side' },
        el(
          'div',
          { class: 'history-detail' },
          el(
            'span',
            { class: `status-badge ${status.className}` },
            el('span', { class: 'status-dot', 'aria-hidden': 'true' }),
            status.label,
          ),
          details.length
            ? el('span', { class: 'meta-item', text: details.join(' · ') })
            : null,
        ),
        ...changes.map((change) =>
          el('span', {
            class: `history-change history-change-${change.tone}`,
            text: change.text,
          }),
        ),
      ),
    );
  }

  function subscriptionCard(subscription) {
    let status;
    if (!subscription.enabled) {
      status = { label: '已暂停', className: 'status-paused' };
    } else if (!subscription.available) {
      status = { label: '目标不可用', className: 'status-unavailable' };
    } else {
      status = { label: '启用中', className: 'status-active' };
    }
    const toggleButton = makeButton({
      label: subscription.enabled ? '暂停' : '恢复',
      iconName: subscription.enabled ? 'pause' : 'play',
      variant: subscription.enabled ? 'subtle' : 'primary',
      compact: true,
      ariaLabel: `${subscription.enabled ? '暂停' : '恢复'}订阅：${subscription.title}`,
      onClick: (event) => toggleSubscription(subscription, event.currentTarget),
    });
    const removeButton = makeButton({
      label: '取消订阅',
      iconName: 'trash',
      variant: 'danger',
      compact: true,
      ariaLabel: `取消订阅：${subscription.title}`,
      onClick: (event) => removeSubscription(subscription, event.currentTarget),
    });
    return el(
      'article',
      { class: 'card subscription-card' },
      el(
        'div',
        { class: 'subscription-head' },
        el('h3', { class: 'subscription-title', text: subscription.title }),
        el(
          'span',
          { class: `status-badge ${status.className}` },
          el('span', { class: 'status-dot', 'aria-hidden': 'true' }),
          status.label,
        ),
      ),
      el(
        'div',
        { class: 'subscription-meta' },
        el('span', { class: 'meta-item', text: targetKindLabel(subscription.target_kind) }),
        el('span', { class: 'meta-item', text: `订阅 #${subscription.id}` }),
      ),
      el('div', { class: 'subscription-actions' }, toggleButton, removeButton),
    );
  }

  function catalogSearch({ value, placeholder, onSubmit }) {
    const input = el('input', {
      type: 'search',
      class: 'search-input',
      placeholder,
      'aria-label': placeholder,
      autocomplete: 'off',
      value: value || '',
    });
    return el(
      'form',
      {
        class: 'catalog-search',
        role: 'search',
        onsubmit: (event) => {
          event.preventDefault();
          onSubmit(input.value.trim());
        },
      },
      input,
      el(
        'button',
        { class: 'btn btn-primary btn-compact', type: 'submit' },
        el('span', { class: 'btn-label', text: '搜索' }),
      ),
    );
  }

  function catalogSelect({ label, value, options, onChange }) {
    const select = el(
      'select',
      {
        class: 'filter-select',
        'aria-label': label,
        onchange: (event) => onChange(event.currentTarget.value),
      },
      ...options.map(([optionValue, optionLabel]) =>
        el('option', {
          value: optionValue,
          selected: optionValue === value,
          text: optionLabel,
        }),
      ),
    );
    return el(
      'label',
      { class: 'filter-field' },
      el('span', { class: 'filter-label', text: label }),
      select,
    );
  }

  function loadMoreControl(hasMore, onLoadMore) {
    if (!hasMore) {
      return null;
    }
    return el(
      'div',
      { class: 'load-more' },
      makeButton({
        label: '加载更多',
        iconName: 'plus',
        variant: 'subtle',
        onClick: onLoadMore,
      }),
    );
  }

  function renderExplore(data, view) {
    const query = (view.q || '').trim();
    const search = catalogSearch({
      value: view.q || '',
      placeholder: '搜索商家名称或 slug',
      onSubmit: (value) => {
        view.q = value;
        view.limit = PAGE_SIZE;
        loadCurrent({ focus: false });
      },
    });
    const list = data.merchants.length
      ? el(
          'section',
          { class: 'section' },
          sectionHead(
            '商家',
            data.hasMore ? `已显示 ${data.merchants.length}+ 个` : `${data.merchants.length} 个`,
          ),
          el('div', { class: 'stack' }, ...data.merchants.map(merchantCard)),
          loadMoreControl(data.hasMore, () => {
            view.limit = pageLimit(view) + PAGE_SIZE;
            loadCurrent({ preserveScroll: true, focus: false });
          }),
        )
      : el(
          'div',
          { class: 'section' },
          emptyState({
            iconName: 'store',
            title: query ? '没有匹配的商家' : '还没有可用商家',
            text: query
              ? `没有名称或 slug 匹配“${query}”的商家。`
              : '管理员添加商家后，它们会出现在这里。',
            actionLabel: query ? '清除搜索' : '刷新',
            actionIcon: 'refresh',
            onAction: () => {
              if (query) {
                view.q = '';
                view.limit = PAGE_SIZE;
              }
              loadCurrent({ focus: false });
            },
          }),
        );
    return fragment(
      pageHeader({
        eyebrow: '库存监控',
        title: '选择要盯的商家',
        subtitle: '只在明确确认的「缺货 → 有货」时通知你。',
      }),
      el('div', { class: 'catalog-tools' }, search),
      list,
      el('p', {
        class: 'footnote',
        text: '监控只反映轮询时的页面信息，不保证下单时仍有货。首次发现只建立基线，不会误报补货。',
      }),
    );
  }

  function renderMerchant(data) {
    const { detail } = data;
    return fragment(
      pageHeader({
        back: state.history.length > 0,
        eyebrow: '商家',
        title: detail.merchant.name,
        subtitle: '选择品类查看商品，或直接订阅整个商家。',
      }),
      el(
        'div',
        { class: 'sb-actions' },
        targetSubscriptionButton('merchant', detail.merchant.id, '订阅整个商家', data.subscriptions),
      ),
      detail.sources.length
        ? el(
            'section',
            { class: 'section' },
            sectionHead('品类', `${detail.sources.length} 个`),
            el('div', { class: 'stack' }, ...detail.sources.map(sourceCard)),
          )
        : el(
            'div',
            { class: 'section' },
            emptyState({
              iconName: 'layers',
              title: '暂无可用品类',
              text: '这个商家还没有可浏览的品类。',
            }),
          ),
      el('p', {
        class: 'footnote',
        text: '订阅整个商家会接收该商家所有品类的补货通知。',
      }),
    );
  }

  function sourceHealthNotice(source) {
    if (source.health === 'healthy' && source.last_success_at) {
      return el(
        'p',
        { class: 'meta-line' },
        icon('clock'),
        el('span', { text: `数据源正常 · 最近成功 ${formatTime(source.last_success_at)}` }),
      );
    }
    let text = '数据源状态异常，以下为上一次确认状态，可能已经过期。';
    if (source.health === 'blocked') {
      text = '数据源当前访问受限，以下为上一次确认状态，可能已经过期。';
    } else if (source.health === 'degraded') {
      text = '数据源解析异常，以下为上一次确认状态，可能已经过期。';
    } else if (!source.last_success_at) {
      text = '数据源尚未成功完成检查，以下状态可能不完整。';
    }
    return notice({ tone: 'warning', iconName: 'alert', text });
  }

  function renderSource(data, view) {
    const { detail } = data;
    const query = (view.q || '').trim();
    const status = view.status || 'all';
    const hasFilter = Boolean(query) || status !== 'all';
    const clearFilters = () => {
      view.q = '';
      view.status = 'all';
      view.sort = 'recent';
      view.limit = PAGE_SIZE;
      loadCurrent({ focus: false });
    };
    const tools = el(
      'div',
      { class: 'catalog-tools' },
      catalogSearch({
        value: view.q || '',
        placeholder: '搜索商品名称或外部 ID',
        onSubmit: (value) => {
          view.q = value;
          view.limit = PAGE_SIZE;
          loadCurrent({ focus: false });
        },
      }),
      el(
        'div',
        { class: 'filter-row' },
        catalogSelect({
          label: '库存状态',
          value: status,
          options: [
            ['all', '全部'],
            ['in_stock', '有货'],
            ['out_of_stock', '缺货'],
            ['unknown', '未知'],
          ],
          onChange: (value) => {
            view.status = value;
            view.limit = PAGE_SIZE;
            loadCurrent({ preserveScroll: true, focus: false });
          },
        }),
        catalogSelect({
          label: '排序',
          value: view.sort || 'recent',
          options: [
            ['recent', '最近确认'],
            ['name', '名称 A–Z'],
            ['name_desc', '名称 Z–A'],
            ['stock', '有货优先'],
            ['quantity', '库存数量'],
          ],
          onChange: (value) => {
            view.sort = value;
            view.limit = PAGE_SIZE;
            loadCurrent({ preserveScroll: true, focus: false });
          },
        }),
      ),
    );
    return fragment(
      pageHeader({
        back: state.history.length > 0,
        eyebrow: detail.source.merchant_name,
        title: detail.source.label,
        subtitle: '查看确认库存，并订阅关注的商品。',
      }),
      el(
        'div',
        { class: 'sb-actions' },
        targetSubscriptionButton('source', detail.source.id, '订阅该品类', data.subscriptions),
      ),
      tools,
      el(
        'section',
        { class: 'section' },
        sourceHealthNotice(detail.source),
        sectionHead(
          '商品',
          data.hasMore ? `已显示 ${detail.offers.length}+ 个` : `${detail.offers.length} 个`,
        ),
        detail.offers.length
          ? el(
              'div',
              { class: 'stack' },
              ...detail.offers.map((offer) => offerCard(offer, data.subscriptions)),
              loadMoreControl(data.hasMore, () => {
                view.limit = pageLimit(view) + PAGE_SIZE;
                loadCurrent({ preserveScroll: true, focus: false });
              }),
            )
          : emptyState({
              iconName: 'package',
              title: hasFilter ? '没有符合条件的商品' : '暂无可识别商品',
              text: hasFilter
                ? '调整搜索词、库存状态或排序后重试。'
                : '这个品类下还没有可浏览的商品。',
              actionLabel: hasFilter ? '清除筛选' : undefined,
              actionIcon: hasFilter ? 'refresh' : undefined,
              onAction: hasFilter ? clearFilters : undefined,
            }),
      ),
      el('p', {
        class: 'footnote',
        text: '监控只反映轮询时的页面信息，不保证下单时仍有货。',
      }),
    );
  }

  function renderOffer(data) {
    const { offer } = data;
    const status = statusInfo(offer.stock_state);
    const meta = [];
    if (offer.price_text) {
      meta.push(el('span', { class: 'meta-item', text: offer.price_text }));
    }
    if (offer.stock_quantity !== null && offer.stock_quantity !== undefined) {
      meta.push(el('span', { class: 'meta-item', text: `库存 ${offer.stock_quantity}` }));
    }
    meta.push(
      el('span', {
        class: 'meta-item',
        text: `最近确认 ${formatTime(offer.last_verified_at)}`,
      }),
    );
    const actions = [];
    const url = safeHttpUrl(offer.url);
    if (url) {
      actions.push(makeLinkButton({ label: '商品页', href: url, iconName: 'external-link' }));
    }
    actions.push(targetSubscriptionButton('offer', offer.id, '订阅', data.subscriptions));
    return fragment(
      pageHeader({
        back: state.history.length > 0,
        eyebrow: '商品历史',
        title: offer.name,
        subtitle: '查看确认库存与价格变化时间线。',
      }),
      el('div', { class: 'sb-actions' }, ...actions),
      el(
        'section',
        { class: 'section' },
        el(
          'article',
          { class: 'card offer-card' },
          el(
            'div',
            { class: 'offer-head' },
            el('h3', { class: 'offer-title', text: offer.name }),
            el(
              'span',
              { class: `status-badge ${status.className}` },
              el('span', { class: 'status-dot', 'aria-hidden': 'true' }),
              status.label,
            ),
          ),
          el('div', { class: 'offer-meta' }, ...meta),
        ),
      ),
      el(
        'section',
        { class: 'section' },
        sectionHead('历史记录', `${data.history.length} 条`),
        data.history.length
          ? el(
              'div',
              { class: 'history-list' },
              ...data.history.map((item, index) =>
                historyCard(
                  item,
                  data.history[index + 1],
                  index === data.history.length - 1 && data.history.length < 100,
                ),
              ),
            )
          : emptyState({
              iconName: 'clock',
              title: '暂无历史记录',
              text: '下一次确认的库存或价格变化会出现在这里。',
            }),
      ),
      el('p', {
        class: 'footnote',
        text: '历史记录只保存在 TGMO 数据库中，不代表商家的完整库存或价格历史。',
      }),
    );
  }

  function renderSubscriptions(data, view) {
    const query = (view.q || '').trim().toLowerCase();
    const status = view.status || 'all';
    const hasFilter = Boolean(query) || status !== 'all';
    const filtered = data.subscriptions.filter((subscription) => {
      const matchesQuery =
        !query ||
        subscription.title.toLowerCase().includes(query) ||
        String(subscription.id).includes(query);
      const matchesStatus =
        status === 'all' ||
        (status === 'enabled' && subscription.enabled) ||
        (status === 'paused' && !subscription.enabled) ||
        (status === 'unavailable' && !subscription.available);
      return matchesQuery && matchesStatus;
    });
    const clearFilters = () => {
      view.q = '';
      view.status = 'all';
      loadCurrent({ focus: false });
    };
    const tools = data.subscriptions.length
      ? el(
          'div',
          { class: 'catalog-tools' },
          catalogSearch({
            value: view.q || '',
            placeholder: '搜索订阅标题或 ID',
            onSubmit: (value) => {
              view.q = value;
              loadCurrent({ focus: false });
            },
          }),
          el(
            'div',
            { class: 'filter-row' },
            catalogSelect({
              label: '订阅状态',
              value: status,
              options: [
                ['all', '全部'],
                ['enabled', '启用中'],
                ['paused', '已暂停'],
                ['unavailable', '目标不可用'],
              ],
              onChange: (value) => {
                view.status = value;
                loadCurrent({ preserveScroll: true, focus: false });
              },
            }),
          ),
        )
      : null;
    const batchActions = data.subscriptions.length
      ? (() => {
          const pausable = data.subscriptions.filter((subscription) => subscription.enabled).length;
          const resumable = data.subscriptions.length - pausable;
          const pauseAll = makeButton({
            label: `暂停全部${pausable ? ` (${pausable})` : ''}`,
            iconName: 'pause',
            variant: 'subtle',
            compact: true,
            onClick: (event) => setAllSubscriptions(false, event.currentTarget),
          });
          pauseAll.disabled = !pausable;
          const resumeAll = makeButton({
            label: `恢复全部${resumable ? ` (${resumable})` : ''}`,
            iconName: 'play',
            variant: 'subtle',
            compact: true,
            onClick: (event) => setAllSubscriptions(true, event.currentTarget),
          });
          resumeAll.disabled = !resumable;
          return el('div', { class: 'bulk-actions' }, pauseAll, resumeAll);
        })()
      : null;
    return fragment(
      pageHeader({
        eyebrow: '个人订阅',
        title: '我的订阅',
        subtitle: '暂停、恢复或取消你的补货通知。',
      }),
      tools,
      batchActions,
      data.subscriptions.length
        ? filtered.length
          ? el(
              'section',
              { class: 'section' },
              sectionHead(
                '订阅列表',
                hasFilter
                  ? `${filtered.length} / ${data.subscriptions.length} 条`
                  : `${filtered.length} 条`,
              ),
              el(
                'div',
                { class: 'stack' },
                ...filtered.map(subscriptionCard),
              ),
            )
          : el(
              'div',
              { class: 'section' },
              emptyState({
                iconName: 'bookmark',
                title: '没有符合条件的订阅',
                text: '调整搜索词或订阅状态后重试。',
                actionLabel: '清除筛选',
                actionIcon: 'refresh',
                onAction: clearFilters,
              }),
            )
        : emptyState({
            iconName: 'bookmark',
            title: '还没有订阅',
            text: '去商家页挑选一个商家、品类或具体商品。',
            actionLabel: '去浏览商家',
            actionIcon: 'chevron-right',
            onAction: () => switchTab('explore'),
          }),
      el('p', {
        class: 'footnote',
        text: '取消订阅后，尚未发送的相关通知会被取消；已经加入的 Telegram 频道不受影响。',
      }),
    );
  }

  function renderView(view, data) {
    if (view.name === 'explore') {
      viewEl.replaceChildren(renderExplore(data, view));
    } else if (view.name === 'subscriptions') {
      viewEl.replaceChildren(renderSubscriptions(data, view));
    } else if (view.name === 'merchant') {
      viewEl.replaceChildren(renderMerchant(data));
    } else if (view.name === 'source') {
      viewEl.replaceChildren(renderSource(data, view));
    } else if (view.name === 'offer') {
      viewEl.replaceChildren(renderOffer(data));
    }
  }

  function renderGate(title, message, options = {}) {
    state.loadTicket += 1;
    setGated(true);
    state.history = [];
    updateBackButtonVisibility();
    const card = el(
      'section',
      { class: 'gate-card', role: 'status' },
      el('span', { class: 'empty-icon' }, icon(options.iconName || 'shield')),
      el('p', { class: 'eyebrow', text: 'TGMO' }),
      el('h1', { class: 'page-title', text: title }),
      el('p', { class: 'page-subtitle', text: message }),
    );
    if (options.actionLabel && options.onAction) {
      card.appendChild(
        el(
          'div',
          { class: 'gate-actions' },
          makeButton({
            label: options.actionLabel,
            iconName: options.actionIcon || 'refresh',
            onClick: options.onAction,
          }),
        ),
      );
    }
    viewEl.replaceChildren(card);
    viewEl.setAttribute('aria-busy', 'false');
    viewEl.focus({ preventScroll: true });
  }

  function handleLoadError(error) {
    if (error.status === 401) {
      setUserChip(null);
      renderGate('登录已过期', '请关闭 Mini App 后重新打开。', { iconName: 'shield' });
      return;
    }
    if (error.status === 403 && error.code === 'not_registered') {
      setUserChip(null);
      renderGate('需要先注册', '请先在 Bot 私聊中发送 /start，然后点重试。', {
        iconName: 'message-circle',
        actionLabel: '已发送 /start，重试',
        onAction: boot,
      });
      return;
    }
    const header = pageHeader({
      back: state.history.length > 0,
      eyebrow: 'TGMO',
      title: '加载失败',
      subtitle: '暂时无法读取数据，请稍后再试。',
    });
    viewEl.replaceChildren(
      fragment(
        header,
        emptyState({
          iconName: 'wifi-off',
          title: '无法加载内容',
          text: error.message || '请检查网络后重试。',
          actionLabel: '重试',
          actionIcon: 'refresh',
          onAction: () => loadCurrent({ preserveScroll: true }),
        }),
      ),
    );
    viewEl.setAttribute('aria-busy', 'false');
    viewEl.focus({ preventScroll: true });
  }

  async function loadCurrent(options = {}) {
    if (state.gated) {
      return;
    }
    const view = state.current;
    const previousScroll = window.scrollY;
    const ticket = ++state.loadTicket;
    updateActiveTab();
    updateBackButtonVisibility();
    showLoading();
    try {
      const data = await fetchViewData(view);
      if (ticket !== state.loadTicket || state.gated) {
        return;
      }
      if (Array.isArray(data.subscriptions)) {
        state.subscriptions = data.subscriptions;
      }
      renderView(view, data);
      viewEl.setAttribute('aria-busy', 'false');
      if (options.focus !== false) {
        viewEl.focus({ preventScroll: true });
      }
      const targetScroll =
        typeof options.scrollTo === 'number'
          ? options.scrollTo
          : options.preserveScroll
            ? previousScroll
            : 0;
      if (targetScroll > 0) {
        window.requestAnimationFrame(() => window.scrollTo(0, targetScroll));
      } else {
        window.scrollTo(0, 0);
      }
    } catch (error) {
      if (ticket !== state.loadTicket) {
        return;
      }
      viewEl.setAttribute('aria-busy', 'false');
      handleLoadError(error);
    }
  }

  function handleBootError(error) {
    if (error.status === 401) {
      setUserChip(null);
      renderGate('登录已过期', '请关闭 Mini App 后重新打开。', { iconName: 'shield' });
      return;
    }
    renderGate('暂时无法连接', error.message || '请检查网络后重试。', {
      iconName: 'wifi-off',
      actionLabel: '重试',
      onAction: boot,
    });
  }

  function bindTelegramOnce() {
    if (!tg || state.telegramBound) {
      return;
    }
    state.telegramBound = true;
    if (tg.BackButton && typeof tg.BackButton.onClick === 'function') {
      tg.BackButton.onClick(goBack);
    }
    if (typeof tg.onEvent === 'function') {
      tg.onEvent('themeChanged', applyTelegramTheme);
    }
  }

  function bindStaticHandlers() {
    tabs.explore.addEventListener('click', () => switchTab('explore'));
    tabs.subscriptions.addEventListener('click', () => switchTab('subscriptions'));
  }

  async function boot() {
    applyTelegramTheme();
    if (!tg) {
      setUserChip(null);
      renderGate(
        '请在 Telegram 中打开',
        '此页面是 Telegram Mini App，请从 Bot 菜单或 Mini App 链接打开。',
        { iconName: 'smartphone' },
      );
      return;
    }
    try {
      tg.ready();
      tg.expand();
    } catch (_) {
      // The SDK may be partially available in browser previews.
    }
    bindTelegramOnce();
    state.initData = tg.initData || '';
    if (!state.initData) {
      setUserChip(null);
      renderGate('无法获取登录信息', '请关闭后重新打开 Mini App。', { iconName: 'shield' });
      return;
    }
    setGated(true);
    showLoading();
    try {
      const me = await api('/api/me');
      state.me = me;
      setUserChip(me);
      if (!me.registered) {
        renderGate('先在 Bot 里发送 /start', '这个 Mini App 需要你先与 Bot 建立私聊。发送 /start 后点重试。', {
          iconName: 'message-circle',
          actionLabel: '已发送 /start，重试',
          onAction: boot,
        });
        return;
      }
      state.history = [];
      state.current = { name: 'explore', q: '', limit: PAGE_SIZE };
      setGated(false);
      await loadCurrent();
    } catch (error) {
      handleBootError(error);
    }
  }

  bindStaticHandlers();
  boot();
})();
