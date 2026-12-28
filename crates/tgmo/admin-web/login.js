(() => {
  'use strict';

  const status = document.getElementById('login-status');

  function showError(message) {
    status.textContent = message;
    status.className = 'login-status is-error';
  }

  async function readError(response) {
    try {
      const body = await response.json();
      if (body && typeof body.message === 'string') {
        return body.message;
      }
    } catch (_) {
      // Fall through to the generic message.
    }
    return '登录失败，请重新获取链接。';
  }

  async function boot() {
    const fragment = new URLSearchParams(window.location.hash.slice(1));
    const token = fragment.get('token');
    // Remove the bearer token from the address/history before making a request.
    window.history.replaceState(null, '', window.location.pathname);

    if (token) {
      try {
        const response = await fetch('/api/admin/auth/exchange', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          cache: 'no-store',
          body: JSON.stringify({ token }),
        });
        if (!response.ok) {
          showError(await readError(response));
          return;
        }
        window.location.replace('/');
      } catch (_) {
        showError('无法连接 Admin Web，请稍后重试。');
      }
      return;
    }

    try {
      const response = await fetch('/api/admin/me', { cache: 'no-store' });
      if (response.ok) {
        window.location.replace('/');
        return;
      }
      status.textContent = '请通过 TGMO Bot 获取一次性管理员登录链接。';
    } catch (_) {
      showError('无法连接 Admin Web，请稍后重试。');
    }
  }

  boot();
})();
