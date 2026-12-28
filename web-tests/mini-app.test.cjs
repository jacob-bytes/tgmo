const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const { JSDOM } = require('jsdom');

const root = path.join(__dirname, '..');
const html = fs.readFileSync(path.join(root, 'crates/tgmo/web/index.html'), 'utf8');
const appJs = fs.readFileSync(path.join(root, 'crates/tgmo/web/app.js'), 'utf8');

const merchants = Array.from({ length: 21 }, (_, index) => ({
  id: 100 + index,
  slug: `merchant-${index + 1}`,
  name: `Merchant ${String(index + 1).padStart(2, '0')}`,
}));
const kumo = { id: 100, slug: 'kumo', name: 'Kumo Cloud' };
merchants[0] = kumo;

const source = {
  id: 200,
  merchant_id: 100,
  merchant_name: 'Kumo Cloud',
  label: 'Tokyo',
  health: 'healthy',
  last_success_at: '2026-12-27T12:00:00Z',
};
const offers = [
  {
    id: 301,
    name: 'Alpha VPS',
    url: 'https://merchant.example/store/alpha',
    stock_state: 'in_stock',
    stock_quantity: 3,
    last_verified_at: '2026-12-27T12:00:00Z',
    price_text: '$10.00 USD',
  },
  {
    id: 302,
    name: 'Beta VPS',
    url: 'https://merchant.example/store/beta',
    stock_state: 'out_of_stock',
    stock_quantity: 0,
    last_verified_at: '2026-12-27T11:00:00Z',
    price_text: '$8.00 USD',
  },
];
const history = [
  {
    observed_at: '2026-12-27T12:00:00Z',
    stock_state: 'in_stock',
    stock_quantity: 3,
    price_text: '$10.00 USD',
  },
  {
    observed_at: '2026-12-27T10:00:00Z',
    stock_state: 'out_of_stock',
    stock_quantity: 0,
    price_text: '$9.00 USD',
  },
];

function jsonResponse(payload, status = 200) {
  return {
    status,
    ok: status >= 200 && status < 300,
    async json() {
      return payload;
    },
  };
}

function installMockFetch(window, requests) {
  window.fetch = async (requestPath) => {
    const url = new URL(requestPath, 'https://tgmo.test');
    const pathname = url.pathname;
    const params = url.searchParams;
    requests.push(url);
    if (pathname === '/api/me') {
      return jsonResponse({
        registered: true,
        is_admin: false,
        user_id: 1,
        first_name: 'Test',
        username: 'tester',
      });
    }
    if (pathname === '/api/subscriptions') {
      return jsonResponse([]);
    }
    if (pathname === '/api/catalog/merchants') {
      const query = (params.get('q') || '').toLowerCase();
      const limit = Number(params.get('limit') || 50);
      const offset = Number(params.get('offset') || 0);
      const filtered = query
        ? merchants.filter(
            (merchant) =>
              merchant.name.toLowerCase().includes(query) ||
              merchant.slug.toLowerCase().includes(query),
          )
        : merchants;
      return jsonResponse(filtered.slice(offset, offset + limit));
    }
    if (pathname === '/api/catalog/merchants/100') {
      return jsonResponse({ merchant: kumo, sources: [{ id: 200, label: 'Tokyo' }] });
    }
    if (pathname === '/api/catalog/sources/200') {
      const query = (params.get('q') || '').toLowerCase();
      const status = params.get('status') || 'all';
      const filtered = offers.filter(
        (offer) =>
          (!query ||
            offer.name.toLowerCase().includes(query) ||
            String(offer.id).includes(query)) &&
          (status === 'all' || offer.stock_state === status),
      );
      return jsonResponse({
        source,
        offers: filtered.slice(0, Number(params.get('limit') || 50)),
      });
    }
    if (pathname === '/api/catalog/offers/301') {
      return jsonResponse({ offer: offers[0], history });
    }
    return jsonResponse({ code: 'not_found', message: 'not found' }, 404);
  };
}

async function waitFor(predicate, message) {
  for (let attempt = 0; attempt < 200; attempt += 1) {
    if (predicate()) {
      return;
    }
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  throw new Error(message || 'timed out waiting for UI update');
}

test('Mini App boots, paginates, searches, filters offers, and opens history', async () => {
  const dom = new JSDOM(html, {
    url: 'https://tgmo.test/',
    runScripts: 'outside-only',
    pretendToBeVisual: true,
  });
  const { window } = dom;
  const requests = [];
  window.scrollTo = () => {};
  window.matchMedia = () => ({ matches: false, addEventListener() {}, removeEventListener() {} });
  window.requestAnimationFrame = (callback) => window.setTimeout(callback, 0);
  window.Telegram = {
    WebApp: {
      initData: 'synthetic-init-data',
      colorScheme: 'light',
      themeParams: {},
      ready() {},
      expand() {},
      onEvent() {},
      BackButton: { onClick() {}, show() {}, hide() {} },
      HapticFeedback: { notificationOccurred() {} },
    },
  };
  installMockFetch(window, requests);

  window.eval(appJs);
  const view = window.document.getElementById('view');
  await waitFor(
    () => view.textContent.includes('选择要盯的商家') && view.textContent.includes('Merchant 02'),
    'explore view did not render',
  );
  assert.equal(view.querySelectorAll('.list-card').length, 20);
  assert.ok(view.textContent.includes('已显示 20+ 个'));
  assert.ok(requests.some((url) => url.pathname === '/api/catalog/merchants' && url.searchParams.get('limit') === '21'));

  const loadMore = Array.from(view.querySelectorAll('button')).find(
    (button) => button.textContent.trim() === '加载更多',
  );
  assert.ok(loadMore, 'load-more button must be present');
  loadMore.click();
  await waitFor(
    () => view.textContent.includes('Merchant 21'),
    'second merchant page did not render',
  );
  assert.equal(view.querySelectorAll('.list-card').length, 21);

  const search = view.querySelector('input[placeholder="搜索商家名称或 slug"]');
  assert.ok(search, 'merchant search input must be present');
  search.value = 'Kumo';
  search.closest('form').dispatchEvent(
    new window.Event('submit', { bubbles: true, cancelable: true }),
  );
  await waitFor(
    () => view.textContent.includes('Kumo Cloud') && !view.textContent.includes('Merchant 21'),
    'merchant search did not filter the list',
  );
  assert.ok(
    requests.some(
      (url) => url.pathname === '/api/catalog/merchants' && url.searchParams.get('q') === 'Kumo',
    ),
  );

  const merchantCard = Array.from(view.querySelectorAll('.list-card')).find((button) =>
    button.textContent.includes('Kumo Cloud'),
  );
  assert.ok(merchantCard, 'filtered merchant card must be present');
  merchantCard.click();
  await waitFor(
    () => view.textContent.includes('选择品类') && view.textContent.includes('Tokyo'),
    'merchant detail did not render',
  );
  const sourceCard = Array.from(view.querySelectorAll('.list-card')).find((button) =>
    button.textContent.includes('Tokyo'),
  );
  assert.ok(sourceCard, 'source card must be present');
  sourceCard.click();
  await waitFor(
    () => view.textContent.includes('Alpha VPS') && view.textContent.includes('Beta VPS'),
    'source detail did not render',
  );
  assert.ok(view.querySelector('input[placeholder="搜索商品名称或外部 ID"]'));
  assert.ok(view.querySelector('select[aria-label="库存状态"]'));
  assert.ok(view.querySelector('select[aria-label="排序"]'));

  const statusSelect = view.querySelector('select[aria-label="库存状态"]');
  statusSelect.value = 'in_stock';
  statusSelect.dispatchEvent(new window.Event('change', { bubbles: true }));
  await waitFor(
    () => view.textContent.includes('Alpha VPS') && !view.textContent.includes('Beta VPS'),
    'stock filter did not update offers',
  );
  assert.ok(
    requests.some(
      (url) =>
        url.pathname === '/api/catalog/sources/200' &&
        url.searchParams.get('status') === 'in_stock',
    ),
  );

  const historyButton = Array.from(view.querySelectorAll('button')).find(
    (button) => button.textContent.trim() === '历史',
  );
  assert.ok(historyButton, 'offer history button must be present');
  historyButton.click();
  await waitFor(
    () => view.textContent.includes('商品历史') && view.textContent.includes('历史记录'),
    'offer history did not render',
  );
  assert.ok(view.textContent.includes('$10.00 USD'));
  assert.ok(view.textContent.includes('$9.00 USD'));
  assert.equal(view.querySelectorAll('.history-item').length, 2);
  assert.ok(view.textContent.includes('库存 缺货 → 有货'));
  assert.ok(view.textContent.includes('价格 $9.00 USD → $10.00 USD'));
  assert.ok(view.textContent.includes('基线'));
  assert.equal(view.querySelectorAll('.history-change').length, 3);
});

test('Subscriptions can be searched, filtered, and unsubscribed with undo', async () => {
  const subscriptions = [
    {
      id: 1,
      enabled: true,
      target_kind: 'merchant',
      target_id: 100,
      title: 'Kumo Cloud',
      available: true,
    },
    {
      id: 2,
      enabled: false,
      target_kind: 'source',
      target_id: 200,
      title: 'Tokyo',
      available: true,
    },
    {
      id: 3,
      enabled: true,
      target_kind: 'offer',
      target_id: 301,
      title: 'Alpha VPS',
      available: false,
    },
  ];
  const dom = new JSDOM(html, {
    url: 'https://tgmo.test/',
    runScripts: 'outside-only',
    pretendToBeVisual: true,
  });
  const { window } = dom;
  window.scrollTo = () => {};
  window.confirm = () => true;
  window.matchMedia = () => ({ matches: false, addEventListener() {}, removeEventListener() {} });
  window.requestAnimationFrame = (callback) => window.setTimeout(callback, 0);
  window.Telegram = {
    WebApp: {
      initData: 'synthetic-init-data',
      colorScheme: 'light',
      themeParams: {},
      ready() {},
      expand() {},
      onEvent() {},
      BackButton: { onClick() {}, show() {}, hide() {} },
      HapticFeedback: { notificationOccurred() {} },
    },
  };
  window.fetch = async (requestPath, options = {}) => {
    const url = new URL(requestPath, 'https://tgmo.test');
    const method = options.method || 'GET';
    if (url.pathname === '/api/me') {
      return jsonResponse({
        registered: true,
        is_admin: false,
        user_id: 1,
        first_name: 'Test',
        username: 'tester',
      });
    }
    if (url.pathname === '/api/subscriptions' && method === 'GET') {
      return jsonResponse(subscriptions);
    }
    if (url.pathname === '/api/subscriptions' && method === 'POST') {
      const body = JSON.parse(options.body);
      const existing = subscriptions.find(
        (item) =>
          item.target_kind === body.target_kind && item.target_id === body.target_id,
      );
      if (existing) {
        return jsonResponse({ id: existing.id });
      }
      const id = Math.max(0, ...subscriptions.map((item) => item.id)) + 1;
      subscriptions.push({
        id,
        enabled: true,
        target_kind: body.target_kind,
        target_id: body.target_id,
        title: body.target_kind === 'merchant' && body.target_id === 100 ? 'Kumo Cloud' : 'Restored',
        available: true,
      });
      return jsonResponse({ id });
    }
    const deleteMatch = /^\/api\/subscriptions\/(\d+)$/.exec(url.pathname);
    if (deleteMatch && method === 'PATCH') {
      const item = subscriptions.find((entry) => entry.id === Number(deleteMatch[1]));
      if (item) {
        const body = JSON.parse(options.body);
        item.enabled = Boolean(body.enabled);
      }
      return jsonResponse(item || {});
    }
    if (deleteMatch && method === 'DELETE') {
      const index = subscriptions.findIndex((item) => item.id === Number(deleteMatch[1]));
      if (index >= 0) {
        subscriptions.splice(index, 1);
      }
      return { status: 204, ok: true, async json() { return null; } };
    }
    if (url.pathname === '/api/catalog/merchants') {
      return jsonResponse([]);
    }
    return jsonResponse({ code: 'not_found', message: 'not found' }, 404);
  };

  window.eval(appJs);
  const view = window.document.getElementById('view');
  await waitFor(() => view.textContent.includes('还没有可用商家'), 'explore view did not render');
  window.document.getElementById('tab-subs').click();
  await waitFor(
    () => view.textContent.includes('我的订阅') && view.textContent.includes('Kumo Cloud'),
    'subscriptions did not render',
  );
  assert.equal(view.querySelectorAll('.subscription-card').length, 3);

  const search = view.querySelector('input[placeholder="搜索订阅标题或 ID"]');
  assert.ok(search, 'subscription search input must be present');
  search.value = 'Kumo';
  search.closest('form').dispatchEvent(
    new window.Event('submit', { bubbles: true, cancelable: true }),
  );
  await waitFor(
    () => view.textContent.includes('Kumo Cloud') && !view.textContent.includes('Tokyo'),
    'subscription search did not filter',
  );

  const status = view.querySelector('select[aria-label="订阅状态"]');
  assert.ok(status, 'subscription status filter must be present');
  status.value = 'paused';
  status.dispatchEvent(new window.Event('change', { bubbles: true }));
  await waitFor(
    () => view.textContent.includes('没有符合条件的订阅'),
    'combined subscription filters should have no results',
  );
  const clear = Array.from(view.querySelectorAll('button')).find(
    (button) => button.textContent.trim() === '清除筛选',
  );
  assert.ok(clear, 'clear filters action must be present');
  clear.click();
  await waitFor(
    () => view.textContent.includes('Tokyo') && view.textContent.includes('Alpha VPS'),
    'clearing subscription filters did not restore the list',
  );
  const pausedStatus = view.querySelector('select[aria-label="订阅状态"]');
  pausedStatus.value = 'paused';
  pausedStatus.dispatchEvent(new window.Event('change', { bubbles: true }));
  await waitFor(
    () => view.textContent.includes('Tokyo') && !view.textContent.includes('Kumo Cloud'),
    'paused subscription filter did not work',
  );

  const allStatus = view.querySelector('select[aria-label="订阅状态"]');
  allStatus.value = 'all';
  allStatus.dispatchEvent(new window.Event('change', { bubbles: true }));
  await waitFor(() => view.textContent.includes('Kumo Cloud'), 'status all did not restore');
  const searchAgain = view.querySelector('input[placeholder="搜索订阅标题或 ID"]');
  searchAgain.value = 'Kumo';
  searchAgain.closest('form').dispatchEvent(
    new window.Event('submit', { bubbles: true, cancelable: true }),
  );
  await waitFor(() => view.textContent.includes('Kumo Cloud'), 'Kumo search failed');
  const kumoCard = Array.from(view.querySelectorAll('.subscription-card')).find((card) =>
    card.textContent.includes('Kumo Cloud'),
  );
  const removeButton = Array.from(kumoCard.querySelectorAll('button')).find(
    (button) => button.textContent.trim() === '取消订阅',
  );
  assert.ok(removeButton, 'unsubscribe button must be present');
  removeButton.click();
  await waitFor(
    () => !view.textContent.includes('Kumo Cloud'),
    'unsubscribing did not remove the card',
  );
  const undo = window.document.querySelector('.toast .toast-action');
  assert.equal(undo.textContent.trim(), '撤销');
  undo.click();
  await waitFor(
    () => view.textContent.includes('Kumo Cloud'),
    'undoing unsubscribe did not restore the subscription',
  );

  const pauseAll = Array.from(view.querySelectorAll('button')).find((button) =>
    button.textContent.includes('暂停全部'),
  );
  assert.ok(pauseAll, 'pause-all action must be present');
  pauseAll.click();
  await waitFor(
    () => subscriptions.every((subscription) => !subscription.enabled),
    'pause-all did not pause every enabled subscription',
  );
  const resumeAll = Array.from(view.querySelectorAll('button')).find((button) =>
    button.textContent.includes('恢复全部'),
  );
  assert.ok(resumeAll, 'resume-all action must be present');
  resumeAll.click();
  await waitFor(
    () => subscriptions.every((subscription) => subscription.enabled),
    'resume-all did not restore every subscription',
  );
});
