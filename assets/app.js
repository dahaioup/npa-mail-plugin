// NPA 邮箱 Web 页面逻辑（原生 JS，无框架）。
const state = {
  accounts: [],
  accountId: null,
  folder: 'INBOX',
  messages: [],
  selectedUid: null,
  counts: {},
  settings: {},
};

const $ = (id) => document.getElementById(id);

async function api(path, options) {
  const res = await fetch(path, options);
  const text = await res.text();
  let data = {};
  try { data = text ? JSON.parse(text) : {}; } catch (e) { data = { error: text }; }
  if (!res.ok) throw new Error(data.error || res.statusText);
  return data;
}

function toast(msg, isError) {
  const el = $('toast');
  el.textContent = msg;
  el.classList.toggle('err', !!isError);
  el.classList.remove('hidden');
  clearTimeout(el._timer);
  el._timer = setTimeout(() => el.classList.add('hidden'), 4000);
}

function fmtDate(ts) {
  if (!ts) return '';
  const d = new Date(ts * 1000);
  if (isNaN(d.getTime())) return '';
  const now = new Date();
  const sameDay = d.toDateString() === now.toDateString();
  return sameDay
    ? d.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' })
    : d.toLocaleString('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit' });
}

async function loadState() {
  const data = await api('/api/state');
  state.accounts = data.accounts || [];
  state.counts = data.counts || {};
  state.settings = data.settings || {};
  renderAccounts();
  if (!state.accountId && state.accounts.length) {
    selectAccount(state.accounts[0].id);
  } else {
    renderFolders();
  }
}

function countFor(accountId, folder) {
  const c = state.counts[`${accountId}:${folder}`];
  return c ? { total: c[0], unread: c[1] } : { total: 0, unread: 0 };
}

function renderAccounts() {
  const box = $('accounts');
  box.innerHTML = '';
  for (const acc of state.accounts) {
    const div = document.createElement('div');
    div.className = 'account' + (acc.id === state.accountId ? ' active' : '');
    const unread = state.accounts
      .filter((a) => a.id === acc.id)
      .map((a) => Object.entries(state.counts)
        .filter(([k]) => k.startsWith(a.id + ':'))
        .reduce((sum, [, v]) => sum + (v[1] || 0), 0))[0] || 0;
    div.innerHTML = `<span title="${acc.email}">${escapeHtml(acc.name || acc.email)}</span>`;
    if (unread) {
      const b = document.createElement('span');
      b.className = 'badge';
      b.textContent = unread;
      div.appendChild(b);
    }
    div.onclick = () => selectAccount(acc.id);
    box.appendChild(div);
  }
  renderComposeAccounts();
}

function renderFolders() {
  const box = $('folders');
  box.innerHTML = '';
  if (!state.accountId) return;
  const acc = state.accounts.find((a) => a.id === state.accountId);
  const names = state.folders || (acc ? [acc.inbox || 'INBOX'] : ['INBOX']);
  for (const name of names) {
    const div = document.createElement('div');
    div.className = 'folder' + (name === state.folder ? ' active' : '');
    const c = countFor(state.accountId, name);
    div.innerHTML = `<span>${escapeHtml(name)}</span>`;
    if (c.unread) {
      const b = document.createElement('span');
      b.className = 'badge';
      b.textContent = c.unread;
      div.appendChild(b);
    }
    div.onclick = () => { state.folder = name; loadMessages(); };
    box.appendChild(div);
  }
}

async function selectAccount(id) {
  state.accountId = id;
  state.folder = 'INBOX';
  renderAccounts();
  await loadFolders();
  await loadMessages();
}

async function loadFolders() {
  if (!state.accountId) return;
  try {
    const data = await api(`/api/accounts/${state.accountId}/folders`);
    state.folders = data.folders || [];
  } catch (e) {
    state.folders = ['INBOX'];
  }
  renderFolders();
}

async function loadMessages() {
  if (!state.accountId) return;
  const params = new URLSearchParams({
    folder: state.folder,
    limit: state.settings.page_size || 50,
    offset: 0,
  });
  if ($('unread-only').checked) params.set('unread_only', 'true');
  const q = $('search').value.trim();
  if (q) params.set('search', q);
  $('list-header').textContent = `${state.folder} · 加载中…`;
  try {
    const data = await api(`/api/accounts/${state.accountId}/messages?${params}`);
    state.messages = data.messages || [];
  } catch (e) {
    toast(e.message, true);
    state.messages = [];
  }
  renderMessages();
}

function renderMessages() {
  const box = $('messages');
  box.innerHTML = '';
  const acc = state.accounts.find((a) => a.id === state.accountId);
  const c = countFor(state.accountId, state.folder);
  $('list-header').innerHTML =
    `<span>${escapeHtml(state.folder)} · ${c.total} 封</span><span>${escapeHtml(acc ? acc.email : '')}</span>`;
  for (const m of state.messages) {
    const div = document.createElement('div');
    div.className = 'msg' + (m.read ? '' : ' unread') + (m.uid === state.selectedUid ? ' active' : '');
    div.innerHTML = `
      <div class="row1">
        <span class="subject">${m.flagged ? '<span class="star">★</span>' : ''}${escapeHtml(m.subject || '(无主题)')}</span>
        <span class="date">${fmtDate(m.date)}</span>
      </div>
      <div class="row1">
        <span class="from">${escapeHtml(m.from_name || m.from_addr)}</span>
      </div>
      <div class="snippet">${escapeHtml(m.snippet || '')}</div>`;
    div.onclick = () => openMessage(m.uid);
    box.appendChild(div);
  }
  if (!state.messages.length) {
    box.innerHTML = '<div class="msg" style="cursor:default;color:var(--muted)">这里还没有邮件</div>';
  }
}

async function openMessage(uid) {
  state.selectedUid = uid;
  renderMessages();
  const box = $('detail');
  box.classList.remove('empty');
  box.innerHTML = '<div class="meta">加载中…</div>';
  try {
    const data = await api(
      `/api/accounts/${state.accountId}/message?folder=${encodeURIComponent(state.folder)}&uid=${uid}`);
    const m = data.message;
    const atts = Array.isArray(m.attachments) ? m.attachments : [];
    box.innerHTML = `
      <h2>${escapeHtml(m.subject || '(无主题)')}</h2>
      <div class="meta">
        发件人：${escapeHtml(m.from)}<br>
        收件人：${escapeHtml(m.to || '')}<br>
        时间：${fmtDate(m.date)} · 附件 ${atts.length} 个
      </div>
      <div class="msg-actions">
        <button id="btn-read">${m.read ? '标记未读' : '标为已读'}</button>
        <button id="btn-flag">${m.flagged ? '取消星标' : '加星标'}</button>
        <button id="btn-reply">回复</button>
      </div>
      <div class="body" id="body"></div>
      <div id="attachments"></div>`;
    const body = $('body');
    if (m.html) {
      body.innerHTML = m.html;
      // 远程图片默认不加载（防追踪）；cid: 图片已由服务端换成插件地址，保留
      body.querySelectorAll('img').forEach((img) => {
        const src = img.getAttribute('src') || '';
        if (!src || src.startsWith('data:') || src.startsWith('/')) return;
        if (!state.settings.load_remote_images) img.removeAttribute('src');
        img.setAttribute('loading', 'lazy');
      });
    } else {
      body.innerHTML = `<pre>${escapeHtml(m.text || '')}</pre>`;
    }
    renderAttachments(atts);
    $('btn-read').onclick = () => markMessage(uid, { read: !(state.detailMsg && state.detailMsg.read) });
    $('btn-flag').onclick = () => markMessage(uid, { flagged: !(state.detailMsg && state.detailMsg.flagged) });
    $('btn-reply').onclick = () => {
      openCompose({
        to: [extractEmail(m.from)],
        subject: (m.subject || '').startsWith('Re:') ? m.subject : `Re: ${m.subject || ''}`,
      });
    };
    state.detailMsg = m;
    if (!m.read) markMessage(uid, { read: true }, true);
  } catch (e) {
    box.innerHTML = `<div class="meta">打开失败：${escapeHtml(e.message)}</div>`;
  }
}

function extractEmail(text) {
  const m = /<([^>]+)>/.exec(text || '');
  return (m ? m[1] : (text || '')).trim();
}

/** 顶部操作按钮的文案跟着邮件状态走。 */
function refreshDetailButtons() {
  const m = state.detailMsg;
  if (!m) return;
  const rb = $('btn-read');
  const fb = $('btn-flag');
  if (rb) rb.textContent = m.read ? '标记未读' : '标为已读';
  if (fb) fb.textContent = m.flagged ? '取消星标' : '加星标';
}

function fmtSize(n) {
  if (!n && n !== 0) return '';
  if (n < 1024) return n + ' B';
  if (n < 1024 * 1024) return (n / 1024).toFixed(1) + ' KB';
  return (n / 1024 / 1024).toFixed(2) + ' MB';
}

/** 附件区：可预览的给「新标签预览」，其余给「新标签打开」（浏览器会下载）。 */
function renderAttachments(atts) {
  const box = $('attachments');
  if (!box) return;
  if (!atts || !atts.length) {
    box.innerHTML = '';
    return;
  }
  const items = atts
    .map((a) => {
      const name = escapeHtml(a.name || `附件 ${a.idx + 1}`);
      const mime = escapeHtml(a.mime || '');
      const label = escapeHtml(typeLabel(a));
      const size = fmtSize(a.size);
      const preview = a.previewable
        ? `<a class="att-open" href="${a.url}" target="_blank" rel="noopener">预览</a>`
        : `<a class="att-open" href="${a.url}" target="_blank" rel="noopener">打开</a>`;
      return `<div class="att">
        <span class="att-name" title="${name}">${name}</span>
        <span class="att-meta" title="${mime}">${label}${size ? ' · ' + size : ''}</span>
        ${preview}
        <a class="att-dl" href="${a.download_url}">下载</a>
      </div>`;
    })
    .join('');
  box.innerHTML = `<div class="att-list"><div class="att-title">附件（${atts.length}）</div>${items}</div>`;
}

/** 友好的类型标签：优先用扩展名，没有就用 mime 的子类型。 */
function typeLabel(a) {
  const name = a.name || '';
  const m = /\.([A-Za-z0-9]{1,8})$/.exec(name);
  if (m) return m[1].toUpperCase();
  const mime = a.mime || '';
  const sub = mime.split('/')[1] || '';
  return (sub.split(/[;+]/)[0] || '文件').toUpperCase();
}

async function markMessage(uid, flags, quiet) {
  try {
    await api('/api/mark', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ account_id: state.accountId, folder: state.folder, uid, ...flags }),
    });
    const m = state.messages.find((x) => x.uid === uid);
    if (m) Object.assign(m, flags);
    if (state.detailMsg && state.detailMsg.uid === uid) Object.assign(state.detailMsg, flags);
    renderMessages();
    await loadState();
    refreshDetailButtons();
    if (!quiet) toast('已标记');
  } catch (e) {
    if (!quiet) toast(e.message, true);
  }
}

async function syncNow() {
  if (!state.accountId) return;
  const btn = $('btn-sync');
  btn.disabled = true;
  try {
    const data = await api('/api/sync', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ account_id: state.accountId, folder: state.folder }),
    });
    toast(`同步完成，新增 ${data.report.new_count} 封`);
    await loadState();
    await loadMessages();
  } catch (e) {
    toast(e.message, true);
  } finally {
    btn.disabled = false;
  }
}

/* ---------- 写邮件 ---------- */

function renderComposeAccounts() {
  const sel = $('compose-from');
  sel.innerHTML = '';
  for (const acc of state.accounts) {
    const opt = document.createElement('option');
    opt.value = acc.id;
    opt.textContent = `${acc.name || ''} <${acc.email}>`;
    sel.appendChild(opt);
  }
}

function openCompose(prefill) {
  $('compose-status').textContent = '';
  if (prefill) {
    $('compose-to').value = (prefill.to || []).join(', ');
    $('compose-subject').value = prefill.subject || '';
  }
  $('compose-modal').classList.remove('hidden');
}

async function sendMail() {
  const to = $('compose-to').value.split(/[,;，；]/).map((s) => s.trim()).filter(Boolean);
  const cc = $('compose-cc').value.split(/[,;，；]/).map((s) => s.trim()).filter(Boolean);
  const body = {
    account_id: $('compose-from').value,
    to,
    cc,
    subject: $('compose-subject').value,
    body: $('compose-body').value,
  };
  if (!body.account_id) { toast('没有可用的发件账号', true); return; }
  if (!to.length) { toast('收件人不能为空', true); return; }
  $('compose-send').disabled = true;
  try {
    await api('/api/send', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    });
    toast('邮件已发送');
    $('compose-modal').classList.add('hidden');
    $('compose-to').value = '';
    $('compose-cc').value = '';
    $('compose-subject').value = '';
    $('compose-body').value = '';
  } catch (e) {
    $('compose-status').textContent = e.message;
    toast(e.message, true);
  } finally {
    $('compose-send').disabled = false;
  }
}

/* ---------- 账号管理 ---------- */

function openAccounts() {
  const box = $('account-list');
  box.innerHTML = '';
  for (const acc of state.accounts) {
    const div = document.createElement('div');
    div.className = 'item';
    div.innerHTML = `<span>${escapeHtml(acc.name || '')} &lt;${escapeHtml(acc.email)}&gt;<br>
      <small style="color:var(--muted)">IMAP ${escapeHtml(acc.imap_host)}:${acc.imap_port}
      · SMTP ${escapeHtml(acc.smtp_host)}:${acc.smtp_port}
      ${acc.has_imap_password ? '· 已有密码' : '· 未设密码'}</small></span>`;
    const del = document.createElement('button');
    del.textContent = '删除';
    del.onclick = async () => {
      if (!confirm(`删除账号 ${acc.email}？`)) return;
      try {
        await api(`/api/accounts/${acc.id}`, { method: 'DELETE' });
        if (state.accountId === acc.id) state.accountId = null;
        await loadState();
        toast('账号已删除');
      } catch (e) { toast(e.message, true); }
    };
    div.appendChild(del);
    box.appendChild(div);
  }
  $('account-modal').classList.remove('hidden');
}

// ---- 参数设置 ----

function openSettings() {
  const s = state.settings || {};
  $('set-poll').value = s.poll_interval_secs ?? 60;
  $('set-notify-timeout').value = s.notify_timeout_secs ?? 3600;
  $('set-notify-enabled').checked = s.notify_enabled !== false;
  $('set-page-size').value = s.page_size ?? 50;
  $('set-remote-images').checked = !!s.load_remote_images;
  $('settings-status').textContent = '';
  $('settings-modal').classList.remove('hidden');
}

async function saveSettings() {
  const body = {
    poll_interval_secs: Number($('set-poll').value || 60),
    notify_timeout_secs: Number($('set-notify-timeout').value || 3600),
    notify_enabled: $('set-notify-enabled').checked,
    page_size: Number($('set-page-size').value || 50),
    load_remote_images: $('set-remote-images').checked,
  };
  try {
    const data = await api('/api/settings', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    });
    state.settings = data.settings || state.settings;
    $('settings-status').textContent = '已保存并生效';
    toast('参数已保存');
    await loadState();
    setTimeout(() => $('settings-modal').classList.add('hidden'), 600);
  } catch (e) {
    $('settings-status').textContent = e.message;
    toast(e.message, true);
  }
}

async function saveAccount() {
  const body = {
    email: $('acc-email').value.trim(),
    name: $('acc-name').value.trim(),
    imap_host: $('acc-imap-host').value.trim(),
    imap_port: Number($('acc-imap-port').value || 993),
    imap_tls: $('acc-imap-tls').value,
    imap_user: $('acc-imap-user').value.trim(),
    imap_password: $('acc-imap-pass').value,
    smtp_host: $('acc-smtp-host').value.trim(),
    smtp_port: Number($('acc-smtp-port').value || 465),
    smtp_tls: $('acc-smtp-tls').value,
    smtp_user: $('acc-smtp-user').value.trim(),
    smtp_password: $('acc-smtp-pass').value,
    notify: $('acc-notify').checked,
  };
  try {
    await api('/api/accounts', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    });
    $('account-status').textContent = '已保存';
    $('acc-imap-pass').value = '';
    $('acc-smtp-pass').value = '';
    await loadState();
    toast('账号已保存');
  } catch (e) {
    $('account-status').textContent = e.message;
    toast(e.message, true);
  }
}

/* ---------- 事件流 ---------- */

function connectEvents() {
  const es = new EventSource('/api/events');
  es.onmessage = async (ev) => {
    let data;
    try { data = JSON.parse(ev.data); } catch (e) { return; }
    if (data.type === 'new_mail') {
      toast(`新邮件：${data.subject || '(无主题)'}`);
      if (data.account_id === state.accountId) { await loadState(); await loadMessages(); }
    } else if (data.type === 'error') {
      toast(data.message, true);
    }
  };
  es.onerror = () => { /* 浏览器会自动重连 */ };
}

/* ---------- 工具 ---------- */

function escapeHtml(s) {
  return String(s == null ? '' : s).replace(/[&<>"']/g, (c) => ({
    '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;',
  }[c]));
}

async function applyDeepLink() {
  const params = new URLSearchParams(location.search);
  const account = params.get('account');
  const folder = params.get('folder');
  const uid = params.get('uid');
  if (!account) return;
  const acc = state.accounts.find((a) => a.id === account);
  if (!acc) return;
  await selectAccount(acc.id);
  if (folder) {
    state.folder = folder;
    renderFolders();
    await loadMessages();
  }
  if (uid) await openMessage(Number(uid));
}

$('btn-sync').onclick = syncNow;
$('btn-compose').onclick = () => openCompose();
$('btn-accounts').onclick = openAccounts;
$('btn-settings').onclick = openSettings;
$('settings-cancel').onclick = () => $('settings-modal').classList.add('hidden');
$('settings-save').onclick = saveSettings;
$('compose-cancel').onclick = () => $('compose-modal').classList.add('hidden');
$('compose-send').onclick = sendMail;
$('account-cancel').onclick = () => $('account-modal').classList.add('hidden');
$('account-save').onclick = saveAccount;
$('account-form-wrap').addEventListener('toggle', (e) => {
  if (!e.target.open) return;
  const acc = state.accounts.find((a) => a.id === state.accountId);
  if (!acc) return;
  $('acc-email').value = acc.email;
  $('acc-name').value = acc.name || '';
  $('acc-imap-host').value = acc.imap_host;
  $('acc-imap-port').value = acc.imap_port;
  $('acc-imap-tls').value = acc.imap_tls;
  $('acc-imap-user').value = acc.imap_user || '';
  $('acc-smtp-host').value = acc.smtp_host;
  $('acc-smtp-port').value = acc.smtp_port;
  $('acc-smtp-tls').value = acc.smtp_tls;
  $('acc-smtp-user').value = acc.smtp_user || '';
  $('acc-notify').checked = acc.notify;
});
$('search').addEventListener('input', () => {
  clearTimeout(window._searchTimer);
  window._searchTimer = setTimeout(loadMessages, 300);
});
$('unread-only').onchange = loadMessages;

(async function boot() {
  await loadState();
  await applyDeepLink();
  connectEvents();
})();
