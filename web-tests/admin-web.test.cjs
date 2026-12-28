const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const { JSDOM, VirtualConsole } = require('jsdom');

const root = path.join(__dirname, '..');
const indexHtml = fs.readFileSync(
  path.join(root, 'crates/tgmo/admin-web/index.html'),
  'utf8',
);
const loginHtml = fs.readFileSync(
  path.join(root, 'crates/tgmo/admin-web/login.html'),
  'utf8',
);
const adminJs = fs.readFileSync(
  path.join(root, 'crates/tgmo/admin-web/admin.js'),
  'utf8',
);
const loginJs = fs.readFileSync(
  path.join(root, 'crates/tgmo/admin-web/login.js'),
  'utf8',
);

function jsonResponse(payload, status = 200) {
  return {
    status,
    ok: status >= 200 && status < 300,
    async json() {
      return payload;
    },
    async text() {
      return JSON.stringify(payload);
    },
  };
}

function emptyResponse() {
  return {
    status: 204,
    ok: true,
    async text() {
      return '';
    },
  };
}

async function waitFor(predicate, message, timeoutMs = 3000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (predicate()) {
      return;
    }
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  throw new Error(message || 'timed out waiting for UI update');
}

function createWindow(markup, url) {
  const virtualConsole = new VirtualConsole();
  const dom = new JSDOM(markup, {
    url,
    runScripts: 'outside-only',
    pretendToBeVisual: true,
    virtualConsole,
  });
  return dom.window;
}

test('Admin Web login exchanges a fragment token and removes it from the URL', async () => {
  const window = createWindow(loginHtml, 'https://admin.test/login#token=synthetic-login-token');
  const calls = [];
  window.fetch = async (requestPath, options = {}) => {
    calls.push({
      path: requestPath,
      method: options.method || 'GET',
      body: options.body ? JSON.parse(options.body) : null,
    });
    return jsonResponse({
      admin_user_id: 1,
      csrf_token: 'csrf-token',
      expires_at: '2026-12-28T12:00:00Z',
    });
  };

  window.eval(loginJs);
  await waitFor(
    () => calls.length === 1,
    'login token was not exchanged',
  );
  assert.equal(calls[0].path, '/api/admin/auth/exchange');
  assert.equal(calls[0].method, 'POST');
  assert.deepEqual(calls[0].body, { token: 'synthetic-login-token' });
  assert.equal(window.location.hash, '');
  assert.equal(window.location.pathname, '/login');
});

test('Admin Web renders status, previews a source, adds a merchant, and updates an interval', async () => {
  const status = {
    server_time: '2026-12-28T00:00:00Z',
    merchants: [
      {
        id: 1,
        slug: 'kumo',
        name: 'Kumo Cloud',
        adapter_key: 'whmcs',
        enabled: true,
        source_count: 1,
      },
    ],
    sources: [
      {
        id: 7,
        merchant_id: 1,
        merchant_name: 'Kumo Cloud',
        url: 'https://shop.example/store',
        label: '主商品列表',
        interval_seconds: 300,
        jitter_seconds: 30,
        health: 'healthy',
        enabled: true,
        last_attempt_at: '2026-12-27T23:55:00Z',
        last_success_at: '2026-12-27T23:55:00Z',
        consecutive_failures: 0,
        last_error_kind: null,
      },
    ],
    channels: [
      {
        binding_id: 3,
        channel_chat_id: -1001234567890,
        title: 'TGMO Deals',
        channel_enabled: true,
        permission_ok: true,
        target_kind: 'merchant',
        target_title: 'Kumo Cloud',
      },
    ],
    queue: {
      pending: 2,
      sending: 0,
      dead: 1,
      canceled: 4,
      admin_alerts_pending: 0,
      admin_alerts_sending: 0,
      admin_alerts_dead: 0,
      oldest_pending_at: '2026-12-27T23:50:00Z',
    },
    audit: [
      {
        id: 9,
        admin_user_id: 1,
        action: 'merchant.add',
        target_type: 'merchant',
        target_id: 'kumo',
        details: { merchant_id: 1, slug: 'kumo' },
        created_at: '2026-12-27T23:00:00Z',
      },
    ],
    channel_verification_available: true,
  };
  const window = createWindow(indexHtml, 'https://admin.test/');
  window.confirm = () => true;
  const calls = [];
  window.fetch = async (requestPath, options = {}) => {
    const url = new URL(requestPath, 'https://admin.test');
    const method = options.method || 'GET';
    const body = options.body ? JSON.parse(options.body) : null;
    calls.push({ path: url.pathname, method, headers: options.headers || {}, body });
    if (url.pathname === '/api/admin/me') {
      return jsonResponse({
        admin_user_id: 1,
        csrf_token: 'csrf-token',
        expires_at: '2026-12-28T12:00:00Z',
      });
    }
    if (url.pathname === '/api/admin/status') {
      return jsonResponse(status);
    }
    if (url.pathname === '/api/admin/test-source') {
      return jsonResponse({
        total_offers: 1,
        offers: [
          {
            external_id: '101',
            name: 'Alpha VPS',
            url: 'https://shop.example/product/101',
            stock_state: 'in_stock',
            stock_quantity: 2,
            price_text: '$5.00 USD',
          },
        ],
        warnings: [],
        total_warnings: 0,
      });
    }
    if (url.pathname === '/api/admin/merchants' && method === 'POST') {
      status.merchants.push({
        id: 2,
        slug: body.slug,
        name: body.name,
        adapter_key: 'whmcs',
        enabled: true,
        source_count: 1,
      });
      return jsonResponse({ id: 2 });
    }
    if (url.pathname === '/api/admin/sources/7/interval' && method === 'POST') {
      status.sources[0].interval_seconds = body.interval_seconds;
      return emptyResponse();
    }
    if (url.pathname === '/api/admin/channels/bind' && method === 'POST') {
      const bindingId =
        Math.max(0, ...status.channels.map((channel) => channel.binding_id)) + 1;
      status.channels.push({
        binding_id: bindingId,
        channel_chat_id: body.channel_chat_id,
        title: 'TGMO Deals',
        channel_enabled: true,
        permission_ok: true,
        target_kind: body.target_kind,
        target_title: body.target_id === 1 ? 'Kumo Cloud' : 'Web Demo',
      });
      return jsonResponse({ id: bindingId });
    }
    const channelToggleMatch = /^\/api\/admin\/channels\/(-?\d+)\/enabled$/.exec(url.pathname);
    if (channelToggleMatch && method === 'POST') {
      const channelId = Number(channelToggleMatch[1]);
      for (const channel of status.channels) {
        if (channel.channel_chat_id === channelId) {
          channel.channel_enabled = Boolean(body.enabled);
        }
      }
      return emptyResponse();
    }
    const unbindMatch = /^\/api\/admin\/channels\/bindings\/(\d+)$/.exec(url.pathname);
    if (unbindMatch && method === 'DELETE') {
      const index = status.channels.findIndex(
        (channel) => channel.binding_id === Number(unbindMatch[1]),
      );
      if (index >= 0) {
        status.channels.splice(index, 1);
      }
      return emptyResponse();
    }
    if (url.pathname === '/api/admin/sessions/revoke-all' && method === 'POST') {
      return emptyResponse();
    }
    return jsonResponse({ code: 'not_found', message: 'not found' }, 404);
  };

  window.eval(adminJs);
  const document = window.document;
  await waitFor(
    () =>
      document.getElementById('admin-identity').textContent === '管理员 #1' &&
      document.getElementById('sources').textContent.includes('主商品列表'),
    'Admin Web status did not render',
  );
  assert.equal(document.getElementById('stat-merchants').textContent, '1');
  assert.ok(document.getElementById('channels').textContent.includes('TGMO Deals'));
  assert.equal(document.getElementById('stat-queue').textContent, '2 / 1');
  assert.ok(document.getElementById('audit').textContent.includes('merchant.add'));
  assert.ok(document.getElementById('audit').textContent.includes('"slug": "kumo"'));

  const merchantForm = document.getElementById('merchant-form');
  merchantForm.elements.slug.value = 'web-demo';
  merchantForm.elements.name.value = 'Web Demo';
  merchantForm.elements.url.value = 'https://merchant.example/store';
  merchantForm.elements.label.value = 'Main';
  document.getElementById('preview-button').click();
  await waitFor(
    () => document.getElementById('preview').textContent.includes('Alpha VPS'),
    'test-source preview did not render',
  );
  const previewCall = calls.find((call) => call.path === '/api/admin/test-source');
  assert.equal(previewCall.headers['X-CSRF-Token'], 'csrf-token');
  assert.deepEqual(previewCall.body, { url: 'https://merchant.example/store' });
  assert.ok(document.getElementById('preview').textContent.includes('试运行不会创建商家'));

  merchantForm.dispatchEvent(
    new window.Event('submit', { bubbles: true, cancelable: true }),
  );
  await waitFor(
    () => document.getElementById('toast').textContent.includes('商家 #2 已添加'),
    'adding a merchant did not complete',
  );
  const addCall = calls
    .filter((call) => call.path === '/api/admin/merchants' && call.method === 'POST')
    .at(-1);
  assert.equal(addCall.headers['X-CSRF-Token'], 'csrf-token');
  assert.deepEqual(addCall.body, {
    slug: 'web-demo',
    name: 'Web Demo',
    url: 'https://merchant.example/store',
    label: 'Main',
  });
  await waitFor(
    () => document.getElementById('merchants').textContent.includes('Web Demo'),
    'the new merchant was not reloaded into the list',
  );

  const intervalInput = document.querySelector('input[aria-label="数据源 7 间隔秒数"]');
  intervalInput.value = '600';
  const intervalButton = Array.from(document.querySelectorAll('.source-card button')).find(
    (button) => button.textContent.trim() === '保存间隔',
  );
  intervalButton.click();
  await waitFor(
    () =>
      calls.some(
        (call) =>
          call.path === '/api/admin/sources/7/interval' &&
          call.body &&
          call.body.interval_seconds === 600,
      ),
    'saving a source interval did not send the expected request',
  );
  const intervalCall = calls.find((call) => call.path === '/api/admin/sources/7/interval');
  assert.equal(intervalCall.headers['X-CSRF-Token'], 'csrf-token');

  const channelForm = document.getElementById('channel-form');
  channelForm.elements.channel_chat_id.value = '-1001234567890';
  channelForm.elements.target_kind.value = 'merchant';
  channelForm.elements.target_id.value = '2';
  channelForm.dispatchEvent(
    new window.Event('submit', { bubbles: true, cancelable: true }),
  );
  await waitFor(
    () =>
      calls.some(
        (call) =>
          call.path === '/api/admin/channels/bind' &&
          call.body &&
          call.body.target_id === 2,
      ),
    'binding a channel did not send the expected request',
  );
  assert.equal(status.channels.length, 2);
  await waitFor(
    () => document.querySelectorAll('.channel-binding').length === 2,
    'the channel binding was not reloaded into the list',
  );

  const disableChannel = Array.from(document.querySelectorAll('#channels button')).find(
    (button) => button.textContent.trim() === '停用频道',
  );
  disableChannel.click();
  await waitFor(
    () =>
      status.channels.every((channel) => !channel.channel_enabled) &&
      calls.some(
        (call) =>
          call.path === '/api/admin/channels/-1001234567890/enabled' &&
          call.body &&
          call.body.enabled === false,
      ) &&
      Array.from(document.querySelectorAll('#channels button')).some(
        (button) => button.textContent.trim() === '启用频道',
      ),
    'disabling a channel did not send the expected request',
  );
  const enableChannel = Array.from(document.querySelectorAll('#channels button')).find(
    (button) => button.textContent.trim() === '启用频道',
  );
  assert.ok(enableChannel, 'disabled channel should show an enable action');
  enableChannel.click();
  await waitFor(
    () =>
      status.channels.every((channel) => channel.channel_enabled) &&
      calls.some(
        (call) =>
          call.path === '/api/admin/channels/-1001234567890/enabled' &&
          call.body &&
          call.body.enabled === true,
      ) &&
      Array.from(document.querySelectorAll('#channels button')).some(
        (button) => button.textContent.trim() === '停用频道',
      ),
    'enabling a channel did not send the expected request',
  );

  const kumoBinding = Array.from(document.querySelectorAll('.channel-binding')).find(
    (binding) => binding.textContent.includes('Kumo Cloud'),
  );
  assert.ok(kumoBinding, 'the existing channel binding must be rendered');
  const unbindButton = kumoBinding.querySelector('button');
  unbindButton.click();
  await waitFor(
    () =>
      calls.some(
        (call) =>
          call.method === 'DELETE' &&
          call.path === '/api/admin/channels/bindings/3' &&
          call.body &&
          call.body.confirm === true,
      ),
    'unbinding a channel did not send the expected request',
  );
  await waitFor(
    () => document.querySelectorAll('.channel-binding').length === 1,
    'the unbound channel binding was not removed from the list',
  );

  document.getElementById('revoke-all-button').click();
  await waitFor(
    () =>
      calls.some(
        (call) =>
          call.path === '/api/admin/sessions/revoke-all' && call.method === 'POST',
      ),
    'revoke-all did not send the expected request',
  );
});
