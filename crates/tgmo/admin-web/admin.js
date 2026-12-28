(() => {
  'use strict';

  const state = {
    csrfToken: '',
    status: null,
    toastTimer: null,
  };

  const elements = {
    identity: document.getElementById('admin-identity'),
    message: document.getElementById('global-message'),
    toast: document.getElementById('toast'),
    merchants: document.getElementById('merchants'),
    sources: document.getElementById('sources'),
    channels: document.getElementById('channels'),
    channelForm: document.getElementById('channel-form'),
    channelNotice: document.getElementById('channel-verification-notice'),
    queue: document.getElementById('queue'),
    audit: document.getElementById('audit'),
    merchantForm: document.getElementById('merchant-form'),
    sourceForm: document.getElementById('source-form'),
    preview: document.getElementById('preview'),
  };

  function el(tag, attributes = {}, ...children) {
    const node = document.createElement(tag);
    for (const [key, value] of Object.entries(attributes)) {
      if (value === undefined || value === null || value === false) {
        continue;
      }
      if (key === 'text') {
        node.textContent = String(value);
      } else if (key === 'class') {
        node.className = value;
      } else if (key.startsWith('on') && typeof value === 'function') {
        node.addEventListener(key.slice(2), value);
      } else if (value === true) {
        node.setAttribute(key, '');
      } else {
        node.setAttribute(key, String(value));
      }
    }
    for (const child of children) {
      if (child === undefined || child === null || child === false) {
        continue;
      }
      node.append(child);
    }
    return node;
  }

  function button(label, className, onClick, options = {}) {
    const node = el('button', {
      type: 'button',
      class: `btn ${className}`,
      text: label,
      ...options,
    });
    if (onClick) {
      node.addEventListener('click', (event) => onClick(event, node));
    }
    return node;
  }

  function showMessage(message, tone = 'error') {
    elements.message.hidden = !message;
    elements.message.textContent = message || '';
    elements.message.className = `notice notice-${tone}`;
  }

  function toast(message) {
    window.clearTimeout(state.toastTimer);
    elements.toast.textContent = message;
    elements.toast.classList.add('is-visible');
    state.toastTimer = window.setTimeout(() => elements.toast.classList.remove('is-visible'), 2800);
  }

  function replaceChildren(container, ...children) {
    if (!container) {
      return;
    }
    container.replaceChildren(...children.filter(Boolean));
  }

  async function responseError(response) {
    try {
      const body = await response.json();
      if (body && typeof body.message === 'string') {
        return body.message;
      }
    } catch (_) {
      // Fall through to a generic message.
    }
    return `请求失败（HTTP ${response.status}）`;
  }

  async function api(path, options = {}) {
    const method = (options.method || 'GET').toUpperCase();
    const headers = {};
    if (options.body !== undefined) {
      headers['Content-Type'] = 'application/json';
    }
    if (method !== 'GET' && state.csrfToken) {
      headers['X-CSRF-Token'] = state.csrfToken;
    }
    const response = await fetch(path, {
      method,
      headers,
      credentials: 'same-origin',
      cache: 'no-store',
      body: options.body === undefined ? undefined : JSON.stringify(options.body),
    });
    if (response.status === 401) {
      window.location.replace('/login');
      throw new Error('会话已过期');
    }
    if (!response.ok) {
      throw new Error(await responseError(response));
    }
    if (response.status === 204) {
      return null;
    }
    const text = await response.text();
    return text ? JSON.parse(text) : null;
  }

  async function runAction(buttonNode, task) {
    if (buttonNode && buttonNode.disabled) {
      return;
    }
    if (buttonNode) {
      buttonNode.disabled = true;
      buttonNode.classList.add('is-busy');
    }
    showMessage('');
    try {
      await task();
    } catch (error) {
      showMessage(error.message || '操作失败，请稍后重试。');
    } finally {
      if (buttonNode && buttonNode.isConnected) {
        buttonNode.disabled = false;
        buttonNode.classList.remove('is-busy');
      }
    }
  }

  function formatTime(value) {
    if (!value) {
      return '从未';
    }
    const date = new Date(value);
    return Number.isNaN(date.getTime())
      ? String(value)
      : date.toLocaleString(undefined, {
          year: 'numeric',
          month: '2-digit',
          day: '2-digit',
          hour: '2-digit',
          minute: '2-digit',
          second: '2-digit',
          timeZoneName: 'short',
        });
  }

  function badge(text, tone = 'neutral') {
    return el('span', { class: `badge badge-${tone}`, text });
  }

  function healthTone(health) {
    if (health === 'healthy') {
      return 'good';
    }
    if (health === 'blocked') {
      return 'bad';
    }
    return 'warn';
  }

  function targetKindLabel(kind) {
    if (kind === 'merchant') {
      return '商家';
    }
    if (kind === 'source' || kind === 'category') {
      return '数据源/品类';
    }
    if (kind === 'offer') {
      return '商品';
    }
    return String(kind);
  }

  function safeUrl(value) {
    try {
      const url = new URL(value);
      return url.protocol === 'http:' || url.protocol === 'https:' ? url.href : null;
    } catch (_) {
      return null;
    }
  }

  function renderSummary(status) {
    const sources = status.sources || [];
    const enabled = sources.filter((source) => source.enabled).length;
    const unhealthy = sources.filter((source) => source.health !== 'healthy').length;
    document.getElementById('stat-merchants').textContent = String((status.merchants || []).length);
    document.getElementById('stat-sources').textContent = `${enabled} / ${sources.length}`;
    document.getElementById('stat-source-alerts').textContent = String(unhealthy);
    document.getElementById('stat-queue').textContent = `${status.queue.pending} / ${status.queue.dead}`;
    document.getElementById('stat-channels').textContent = String((status.channels || []).length);
  }

  function renderMerchants(status) {
    const merchants = status.merchants || [];
    document.getElementById('merchants-note').textContent = `${merchants.length} 个`;
    if (!merchants.length) {
      replaceChildren(elements.merchants, el('p', { class: 'empty', text: '还没有商家。' }));
      return;
    }
    replaceChildren(
      elements.merchants,
      ...merchants.map((merchant) => {
        const toggle = button(merchant.enabled ? '停用' : '启用', 'btn-quiet', (_, node) =>
          runAction(node, async () => {
            await api(`/api/admin/merchants/${encodeURIComponent(merchant.slug)}/enabled`, {
              method: 'POST',
              body: { enabled: !merchant.enabled },
            });
            toast(merchant.enabled ? '商家已停用' : '商家已启用');
            await loadStatus();
          }),
        );
        const remove = button('删除', 'btn-danger', (_, node) =>
          runAction(node, async () => {
            const expected = window.prompt(
              `删除商家会级联删除数据源、订阅和投递。请输入 slug「${merchant.slug}」确认删除：`,
            );
            if (expected === null) {
              return;
            }
            if (expected.trim() !== merchant.slug) {
              throw new Error('slug 不匹配，未删除商家。');
            }
            await api(`/api/admin/merchants/${encodeURIComponent(merchant.slug)}`, {
              method: 'DELETE',
              body: { confirm_slug: expected.trim() },
            });
            toast('商家已删除');
            await loadStatus();
          }),
        );
        return el(
          'article',
          { class: 'card' },
          el(
            'div',
            { class: 'card-head' },
            el('h3', { text: merchant.name }),
            badge(merchant.enabled ? '启用' : '停用', merchant.enabled ? 'good' : 'neutral'),
          ),
          el('p', {
            class: 'card-meta',
            text: `#${merchant.id} · ${merchant.slug} · ${merchant.adapter_key} · ${merchant.source_count} 个数据源`,
          }),
          el('div', { class: 'card-actions' }, toggle, remove),
        );
      }),
    );
  }

  function sourceCard(source) {
    const url = safeUrl(source.url);
    const interval = el('input', {
      type: 'number',
      min: '1',
      max: '86400',
      value: String(source.interval_seconds),
      'aria-label': `数据源 ${source.id} 间隔秒数`,
    });
    const urlInput = el('input', {
      type: 'url',
      maxlength: '2048',
      value: source.url,
      'aria-label': `数据源 ${source.id} URL`,
    });
    const saveInterval = button('保存间隔', 'btn-secondary', (_, node) =>
      runAction(node, async () => {
        await api(`/api/admin/sources/${source.id}/interval`, {
          method: 'POST',
          body: { interval_seconds: Number(interval.value) },
        });
        toast('检查间隔已更新');
        await loadStatus();
      }),
    );
    const saveUrl = button('保存 URL', 'btn-secondary', (_, node) =>
      runAction(node, async () => {
        await api(`/api/admin/sources/${source.id}/url`, {
          method: 'POST',
          body: { url: urlInput.value.trim() },
        });
        toast('数据源 URL 已更新');
        await loadStatus();
      }),
    );
    const toggle = button(source.enabled ? '停用' : '启用', 'btn-quiet', (_, node) =>
      runAction(node, async () => {
        await api(`/api/admin/sources/${source.id}/enabled`, {
          method: 'POST',
          body: { enabled: !source.enabled },
        });
        toast(source.enabled ? '数据源已停用' : '数据源已启用');
        await loadStatus();
      }),
    );
    const remove = button('删除', 'btn-danger', (_, node) =>
      runAction(node, async () => {
        if (!window.confirm(`删除数据源 #${source.id}（${source.merchant_name} / ${source.label}）？`)) {
          return;
        }
        await api(`/api/admin/sources/${source.id}`, {
          method: 'DELETE',
          body: { confirm: true },
        });
        toast('数据源已删除');
        await loadStatus();
      }),
    );
    return el(
      'article',
      { class: 'card source-card' },
      el(
        'div',
        { class: 'card-head' },
        el('h3', { text: `${source.merchant_name} / ${source.label}` }),
        el('span', { class: 'badge-row' },
          badge(source.enabled ? '启用' : '停用', source.enabled ? 'good' : 'neutral'),
          badge(source.health, healthTone(source.health)),
        ),
      ),
      el('p', {
        class: 'card-meta',
        text: `#${source.id} · 最近成功 ${formatTime(source.last_success_at)} · 最近尝试 ${formatTime(source.last_attempt_at)} · 连续失败 ${source.consecutive_failures} · 抖动 ${source.jitter_seconds}s`,
      }),
      source.last_error_kind
        ? el('p', { class: 'card-error', text: `最近错误：${source.last_error_kind}` })
        : null,
      url
        ? el('a', { class: 'source-url', href: url, target: '_blank', rel: 'noopener noreferrer', text: source.url })
        : el('span', { class: 'source-url', text: source.url }),
      el(
        'div',
        { class: 'source-fields' },
        el('label', {}, el('span', { text: '间隔（秒）' }), interval),
        el('label', {}, el('span', { text: 'URL' }), urlInput),
      ),
      el('div', { class: 'card-actions' }, toggle, saveInterval, saveUrl, remove),
    );
  }

  function renderSources(status) {
    const sources = status.sources || [];
    document.getElementById('sources-note').textContent = `${sources.length} 个`;
    const select = elements.sourceForm.querySelector('select[name="slug"]');
    const current = select.value;
    select.replaceChildren(
      ...(status.merchants || []).map((merchant) =>
        el('option', { value: merchant.slug, text: `${merchant.name} (${merchant.slug})` }),
      ),
    );
    if (Array.from(select.options).some((option) => option.value === current)) {
      select.value = current;
    }
    if (!sources.length) {
      replaceChildren(elements.sources, el('p', { class: 'empty', text: '还没有数据源。' }));
      return;
    }
    replaceChildren(elements.sources, ...sources.map(sourceCard));
  }

  function renderChannels(status) {
    const verificationAvailable = Boolean(status.channel_verification_available);
    elements.channelNotice.hidden = verificationAvailable;
    elements.channelNotice.textContent = verificationAvailable
      ? ''
      : '未配置 TELEGRAM_BOT_TOKEN：当前可以查看、解绑和停用频道；绑定新频道和重新启用频道需要为 Admin Web 进程配置 Bot Token。';
    for (const control of elements.channelForm.querySelectorAll('input, select, button')) {
      control.disabled = !verificationAvailable;
    }
    const groups = new Map();
    for (const binding of status.channels || []) {
      const existing = groups.get(binding.channel_chat_id);
      if (existing) {
        existing.bindings.push(binding);
        existing.channel_enabled = binding.channel_enabled;
        existing.permission_ok = binding.permission_ok;
      } else {
        groups.set(binding.channel_chat_id, {
          channel_chat_id: binding.channel_chat_id,
          title: binding.title,
          channel_enabled: binding.channel_enabled,
          permission_ok: binding.permission_ok,
          bindings: [binding],
        });
      }
    }
    if (!groups.size) {
      replaceChildren(elements.channels, el('p', { class: 'empty', text: '还没有频道绑定。' }));
      return;
    }
    replaceChildren(
      elements.channels,
      ...Array.from(groups.values()).map((group) => {
        const toggle = button(
          group.channel_enabled ? '停用频道' : '启用频道',
          group.channel_enabled ? 'btn-quiet' : 'btn-secondary',
          (_, node) =>
            runAction(node, async () => {
              if (
                group.channel_enabled &&
                !window.confirm(
                  `停用频道「${group.title}」？该频道尚未发送的待投递通知会被取消。`,
                )
              ) {
                return;
              }
              await api(`/api/admin/channels/${group.channel_chat_id}/enabled`, {
                method: 'POST',
                body: { enabled: !group.channel_enabled },
              });
              toast(group.channel_enabled ? '频道已停用' : '频道已启用');
              await loadStatus();
            }),
        );
        if (!group.channel_enabled && !verificationAvailable) {
          toggle.disabled = true;
        }
        const bindings = group.bindings.map((binding) =>
          el(
            'div',
            { class: 'channel-binding' },
            el('span', {
              class: 'binding-target',
              text: `#${binding.binding_id} · ${targetKindLabel(binding.target_kind)} / ${binding.target_title}`,
            }),
            button('解绑', 'btn-quiet', (_, node) =>
              runAction(node, async () => {
                if (
                  !window.confirm(
                    `解除频道「${group.title}」与「${binding.target_title}」的绑定？`,
                  )
                ) {
                  return;
                }
                await api(`/api/admin/channels/bindings/${binding.binding_id}`, {
                  method: 'DELETE',
                  body: { confirm: true },
                });
                toast('频道绑定已解除');
                await loadStatus();
              }),
            ),
          ),
        );
        return el(
          'article',
          { class: 'card channel-card' },
          el(
            'div',
            { class: 'card-head' },
            el('h3', { text: group.title }),
            el(
              'span',
              { class: 'badge-row' },
              badge(group.channel_enabled ? '启用' : '停用', group.channel_enabled ? 'good' : 'neutral'),
              badge(group.permission_ok ? '权限正常' : '需检查', group.permission_ok ? 'good' : 'bad'),
            ),
          ),
          el('p', {
            class: 'card-meta',
            text: `${group.channel_chat_id} · ${group.bindings.length} 条绑定`,
          }),
          el('div', { class: 'card-actions' }, toggle),
          el('div', { class: 'channel-bindings' }, ...bindings),
        );
      }),
    );
  }

  function renderQueue(status) {
    const queue = status.queue;
    replaceChildren(
      elements.queue,
      el('div', { class: 'queue-grid' },
        el('span', { text: '待发送' }), el('strong', { text: String(queue.pending) }),
        el('span', { text: '发送中' }), el('strong', { text: String(queue.sending) }),
        el('span', { text: '死信' }), el('strong', { text: String(queue.dead) }),
        el('span', { text: '已取消' }), el('strong', { text: String(queue.canceled) }),
        el('span', { text: '管理员告警待发送' }), el('strong', { text: String(queue.admin_alerts_pending) }),
        el('span', { text: '管理员告警死信' }), el('strong', { text: String(queue.admin_alerts_dead) }),
        el('span', { text: '最早待发送' }), el('strong', { text: formatTime(queue.oldest_pending_at) }),
      ),
    );
  }

  function renderAudit(status) {
    const audit = status.audit || [];
    if (!audit.length) {
      replaceChildren(elements.audit, el('p', { class: 'empty', text: '还没有管理员操作记录。' }));
      return;
    }
    replaceChildren(
      elements.audit,
      ...audit.map((entry) =>
        el(
          'div',
          { class: 'compact-row' },
          el(
            'div',
            {},
            el('strong', { text: entry.action }),
            el('p', {
              text: `管理员 #${entry.admin_user_id} · ${entry.target_type} ${entry.target_id} · ${formatTime(entry.created_at)}`,
            }),
            entry.details &&
            typeof entry.details === 'object' &&
            !Array.isArray(entry.details) &&
            Object.keys(entry.details).length
              ? el(
                  'details',
                  { class: 'audit-details' },
                  el('summary', { text: '查看详情' }),
                  el('pre', { text: JSON.stringify(entry.details, null, 2) }),
                )
              : null,
          ),
        ),
      ),
    );
  }

  function renderStatus(status) {
    state.status = status;
    renderSummary(status);
    renderMerchants(status);
    renderSources(status);
    renderChannels(status);
    renderQueue(status);
    renderAudit(status);
  }

  function renderPreview(preview) {
    elements.preview.hidden = false;
    const offers = (preview.offers || []).map((offer) =>
      el(
        'li',
        { class: 'preview-offer' },
        el('strong', { text: offer.name }),
        el('span', {
          text: [offer.external_id, offer.price_text, offer.stock_quantity !== null ? `数量 ${offer.stock_quantity}` : null]
            .filter(Boolean)
            .join(' · '),
        }),
        badge(offer.stock_state, offer.stock_state === 'in_stock' ? 'good' : offer.stock_state === 'out_of_stock' ? 'warn' : 'bad'),
      ),
    );
    replaceChildren(
      elements.preview,
      el('h3', { text: `试运行结果：识别到 ${preview.total_offers} 个商品` }),
      offers.length ? el('ul', { class: 'preview-list' }, ...offers) : el('p', { class: 'empty', text: '没有可识别的商品。' }),
      preview.total_warnings
        ? el('p', { class: 'preview-warning', text: `警告 ${preview.total_warnings} 条${preview.warnings.length ? `：${preview.warnings.join('；')}` : ''}` })
        : null,
      el('p', { class: 'muted', text: '试运行不会创建商家、数据源或投递。' }),
    );
  }

  async function loadStatus() {
    try {
      const status = await api('/api/admin/status');
      renderStatus(status);
    } catch (error) {
      if (error.message !== '会话已过期') {
        showMessage(error.message || '加载管理状态失败。');
      }
    }
  }

  async function boot() {
    try {
      const me = await api('/api/admin/me');
      state.csrfToken = me.csrf_token;
      elements.identity.textContent = `管理员 #${me.admin_user_id}`;
      await loadStatus();
    } catch (error) {
      if (error.message !== '会话已过期') {
        showMessage(error.message || '无法加载管理员会话。');
      }
    }
  }

  function bindEvents() {
    document.getElementById('refresh-button').addEventListener('click', (event) =>
      runAction(event.currentTarget, loadStatus),
    );
    document.getElementById('logout-button').addEventListener('click', (event) =>
      runAction(event.currentTarget, async () => {
        await api('/api/admin/logout', { method: 'POST' });
        window.location.replace('/login');
      }),
    );
    document.getElementById('revoke-all-button').addEventListener('click', (event) =>
      runAction(event.currentTarget, async () => {
        if (
          !window.confirm(
            '退出所有浏览器会话？其他已登录的 Admin Web 页面也会立即失效。',
          )
        ) {
          return;
        }
        await api('/api/admin/sessions/revoke-all', { method: 'POST' });
        window.location.replace('/login');
      }),
    );
    document.getElementById('preview-button').addEventListener('click', (event) =>
      runAction(event.currentTarget, async () => {
        const url = elements.merchantForm.elements.url.value.trim();
        if (!url) {
          throw new Error('请先填写数据源 URL。');
        }
        const preview = await api('/api/admin/test-source', { method: 'POST', body: { url } });
        renderPreview(preview);
      }),
    );
    elements.merchantForm.addEventListener('submit', (event) => {
      event.preventDefault();
      const submit = elements.merchantForm.querySelector('button[type="submit"]');
      runAction(submit, async () => {
        const form = elements.merchantForm.elements;
        const id = await api('/api/admin/merchants', {
          method: 'POST',
          body: {
            slug: form.slug.value.trim(),
            name: form.name.value.trim(),
            url: form.url.value.trim(),
            label: form.label.value.trim() || null,
          },
        });
        elements.merchantForm.reset();
        elements.preview.hidden = true;
        toast(`商家 #${id.id} 已添加`);
        await loadStatus();
      });
    });
    elements.sourceForm.addEventListener('submit', (event) => {
      event.preventDefault();
      const submit = elements.sourceForm.querySelector('button[type="submit"]');
      runAction(submit, async () => {
        const form = elements.sourceForm.elements;
        const slug = form.slug.value;
        if (!slug) {
          throw new Error('请先添加商家。');
        }
        const id = await api(`/api/admin/merchants/${encodeURIComponent(slug)}/sources`, {
          method: 'POST',
          body: { url: form.url.value.trim(), label: form.label.value.trim() || null },
        });
        form.url.value = '';
        form.label.value = '';
        toast(`数据源 #${id.id} 已添加`);
        await loadStatus();
      });
    });
    elements.channelForm.addEventListener('submit', (event) => {
      event.preventDefault();
      const submit = elements.channelForm.querySelector('button[type="submit"]');
      runAction(submit, async () => {
        const form = elements.channelForm.elements;
        const channelId = Number(form.channel_chat_id.value.trim());
        const targetId = Number(form.target_id.value.trim());
        if (!Number.isSafeInteger(channelId) || channelId >= 0) {
          throw new Error('频道 ID 必须是负数数字 ID。');
        }
        if (!Number.isSafeInteger(targetId) || targetId <= 0) {
          throw new Error('目标 ID 必须是正整数。');
        }
        const id = await api('/api/admin/channels/bind', {
          method: 'POST',
          body: {
            channel_chat_id: channelId,
            target_kind: form.target_kind.value,
            target_id: targetId,
          },
        });
        elements.channelForm.reset();
        toast(`频道绑定 #${id.id} 已创建`);
        await loadStatus();
      });
    });
  }

  bindEvents();
  boot();
})();
