'use strict';

// Grok Gateway WebUI — thin LAN client for the gateway HTTP RPC + SSE protocol.
// No framework: state in memory, DOM updated in place so lazy refs and drafts survive events.

const TOKEN_KEY = 'grok.gateway.token';
const CLIENT_KEY = 'grok.gateway.clientId';
const WORKSPACE_KEY = 'grok.gateway.workspace';
const REF_CHUNK = 262144;

const COLUMNS = [
  { id: 'needs_you', label: '需要你' },
  { id: 'running', label: '运行中' },
  { id: 'queued', label: '排队中' },
  { id: 'done', label: '已完成' },
  { id: 'failed', label: '失败 / 离线' },
];

const INTERACTION_KIND_LABELS = {
  permission: '权限请求',
  question: '需要回答',
  plan_approval: '计划审批',
  elicitation: 'MCP 请求',
};

const OUTBOX_STATE_LABELS = {
  queued: '排队中',
  sent: '已发送',
  running: '运行中',
  done: '已完成',
  failed: '失败',
  cancelled: '已取消',
};

const INBOX_KIND_LABELS = {
  approval: '审批',
  question: '提问',
  plan_approval: '计划',
  elicitation: 'MCP',
  failure: '失败',
  completed: '完成',
};

const TOOL_STATUS_LABELS = {
  pending: '待执行',
  in_progress: '执行中',
  completed: '已完成',
  failed: '失败',
};

const els = {};
let rafPending = false;
let resyncRetryTimer = null;
let resyncAttempts = 0;
let hiddenAt = 0;

const state = {
  token: '',
  clientId: '',
  conn: 'connecting',
  tab: 'board',
  workspaceFilter: 'all',
  logEpoch: null,
  lastSeq: 0,
  latestSeq: 0,
  bootstrap: null,
  capabilities: {},
  limits: {},
  agentAlive: true,
  sessions: new Map(),
  sessionsRev: 0,
  inbox: new Map(),
  inboxRev: 0,
  outbox: new Map(),
  outboxRev: 0,
  queues: new Map(),
  seenEvents: new Set(),
  resolvedInteractions: new Set(),
  drafts: new Map(),
  pendingActions: new Set(),
  detail: null,
  modal: null,
  stream: null,
  resyncing: false,
  inboxCardCache: new Map(),
  boardScroll: { left: 0, cols: {} },
  clockOffset: 0,
  renderQueued: false,
};

// ── generic helpers ─────────────────────────────────────────────────────────

function el(tag, attrs, ...children) {
  const node = document.createElement(tag);
  if (attrs) {
    for (const [key, value] of Object.entries(attrs)) {
      if (value === null || value === undefined || value === false) continue;
      if (key === 'class') {
        node.className = value;
      } else if (key === 'dataset') {
        for (const [dk, dv] of Object.entries(value)) {
          if (dv !== null && dv !== undefined) node.dataset[dk] = String(dv);
        }
      } else if (key === 'text') {
        node.textContent = String(value);
      } else if (key === 'value') {
        node.value = String(value);
      } else if (key === 'checked') {
        node.checked = !!value;
      } else if (key === 'disabled') {
        node.disabled = !!value;
      } else if (key === 'open') {
        node.open = !!value;
      } else if (key.startsWith('on') && typeof value === 'function') {
        node.addEventListener(key.slice(2), value);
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

function appendChildren(node, children) {
  for (const child of children) {
    if (child === null || child === undefined || child === false) continue;
    if (Array.isArray(child)) {
      appendChildren(node, child);
    } else if (child instanceof Node) {
      node.appendChild(child);
    } else {
      node.appendChild(document.createTextNode(String(child)));
    }
  }
}

function clear(node) {
  while (node.firstChild) node.firstChild.remove();
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function randomHex(bytes) {
  const arr = new Uint8Array(bytes);
  if (window.crypto && window.crypto.getRandomValues) {
    window.crypto.getRandomValues(arr);
  } else {
    for (let i = 0; i < arr.length; i++) arr[i] = Math.floor(Math.random() * 256);
  }
  return Array.from(arr, (b) => b.toString(16).padStart(2, '0')).join('');
}

function formatBytes(n) {
  const value = Number(n) || 0;
  if (value < 1024) return `${value} B`;
  if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)} KB`;
  return `${(value / (1024 * 1024)).toFixed(1)} MB`;
}

function serverNow() {
  return Date.now() + (state.clockOffset || 0);
}

function relativeTime(ms) {
  if (!ms) return '';
  const diff = serverNow() - Number(ms);
  if (diff < 60000) return '刚刚';
  if (diff < 3600000) return `${Math.floor(diff / 60000)} 分钟前`;
  if (diff < 86400000) return `${Math.floor(diff / 3600000)} 小时前`;
  return `${Math.floor(diff / 86400000)} 天前`;
}

function workspaceLabel(ws) {
  if (!ws) return '默认';
  const parts = String(ws).split(/[\\/]+/).filter(Boolean);
  return parts.length ? parts[parts.length - 1] : String(ws);
}

function storageGet(key) {
  try {
    return window.localStorage.getItem(key);
  } catch {
    return null;
  }
}

function storageSet(key, value) {
  try {
    window.localStorage.setItem(key, value);
  } catch {
    // ignore storage failures (private mode)
  }
}

function storageRemove(key) {
  try {
    window.localStorage.removeItem(key);
  } catch {
    // ignore
  }
}

function parseTokenInput(raw) {
  let value = String(raw || '').trim();
  if (!value) return '';
  const hashAt = value.indexOf('#token=');
  if (hashAt >= 0) {
    value = value.slice(hashAt + 7);
  } else {
    const queryAt = value.indexOf('?token=');
    if (queryAt >= 0) value = value.slice(queryAt + 7);
  }
  const amp = value.indexOf('&');
  if (amp >= 0) value = value.slice(0, amp);
  try {
    value = decodeURIComponent(value);
  } catch {
    // keep raw
  }
  return value.trim();
}

function loadOrCreateClientId() {
  let id = storageGet(CLIENT_KEY);
  if (!id) {
    id = `web-${randomHex(6)}`;
    storageSet(CLIENT_KEY, id);
  }
  return id;
}

// ── RPC client ──────────────────────────────────────────────────────────────

class ApiError extends Error {
  constructor(code, message, data, status) {
    super(message || code || 'request failed');
    this.code = code || 'UNKNOWN';
    this.data = data || null;
    this.status = status || 0;
  }
}

function isPairingVisible() {
  return !els.pairing.classList.contains('hidden');
}

async function rawRpc(method, params, timeoutMs) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs || 20000);
  let resp;
  try {
    resp = await fetch(`/v1/rpc/${encodeURIComponent(method)}`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        Authorization: `Bearer ${state.token}`,
        'X-Client-Id': state.clientId,
      },
      body: JSON.stringify(params || {}),
      signal: controller.signal,
      cache: 'no-store',
    });
  } catch (err) {
    const aborted = controller.signal.aborted;
    throw new ApiError('NETWORK', aborted ? '请求超时' : '网络错误');
  } finally {
    clearTimeout(timer);
  }
  let data = null;
  try {
    data = await resp.json();
  } catch {
    data = null;
  }
  if (!resp.ok || !data || data.ok === false) {
    const errObj = data && data.error ? data.error : {};
    const code = errObj.code || (resp.status === 401 ? 'UNAUTHORIZED' : `HTTP_${resp.status}`);
    const message = errObj.message || resp.statusText || '请求失败';
    if (code === 'UNAUTHORIZED' && !isPairingVisible()) {
      showPairing('令牌无效或已更换，请重新配对');
    }
    throw new ApiError(code, message, errObj.data, resp.status);
  }
  return data.result;
}

function rpc(method, params, opts) {
  const timeoutMs = (opts && opts.timeoutMs) || 20000;
  return rawRpc(method, params, timeoutMs);
}

function newCommandId() {
  return `${state.clientId}-${Date.now().toString(36)}-${randomHex(4)}`;
}

async function rpcWrite(method, params, opts) {
  const options = opts || {};
  const payload = Object.assign({}, params || {});
  const commandId = payload.command_id || newCommandId();
  payload.command_id = commandId;
  const timeoutMs = options.timeoutMs || 35000;
  const maxRetries = options.retries === undefined ? 1 : options.retries;
  let attempt = 0;
  for (;;) {
    try {
      return await rawRpc(method, payload, timeoutMs);
    } catch (err) {
      if (err.code === 'NETWORK' && attempt < maxRetries) {
        attempt += 1;
        await sleep(350 * attempt);
        continue;
      }
      throw err;
    }
  }
}

// ── SSE client ──────────────────────────────────────────────────────────────

class EventStream {
  constructor(opts) {
    this.urlFn = opts.url;
    this.onEvent = opts.onEvent;
    this.onResync = opts.onResync;
    this.onOpen = opts.onOpen;
    this.onState = opts.onState;
    this.onUnauthorized = opts.onUnauthorized;
    this.stopped = true;
    this.paused = false;
    this.connected = false;
    this.connecting = false;
    this.attempts = 0;
    this.controller = null;
    this.retryTimer = null;
  }

  start() {
    this.stopped = false;
    this.paused = false;
    this.attempts = 0;
    this.connect();
  }

  stop() {
    this.stopped = true;
    this.paused = false;
    this.connected = false;
    this.connecting = false;
    clearTimeout(this.retryTimer);
    this.retryTimer = null;
    if (this.controller) {
      try {
        this.controller.abort();
      } catch {
        // ignore
      }
      this.controller = null;
    }
  }

  pause() {
    if (this.stopped) return;
    this.paused = true;
    this.connected = false;
    this.connecting = false;
    clearTimeout(this.retryTimer);
    this.retryTimer = null;
    if (this.controller) {
      try {
        this.controller.abort();
      } catch {
        // ignore
      }
      this.controller = null;
    }
  }

  resume() {
    if (this.stopped) return;
    this.paused = false;
    this.attempts = 0;
    clearTimeout(this.retryTimer);
    this.retryTimer = null;
    this.connect();
  }

  nudge() {
    if (this.stopped || this.paused || this.connected || this.connecting) return;
    clearTimeout(this.retryTimer);
    this.retryTimer = null;
    this.connect();
  }

  scheduleRetry() {
    if (this.stopped || this.paused) return;
    this.attempts += 1;
    this.onState && this.onState('reconnecting');
    const base = Math.min(15000, 800 * Math.pow(1.8, Math.min(this.attempts - 1, 6)));
    const delay = Math.round(base * (0.75 + Math.random() * 0.5));
    clearTimeout(this.retryTimer);
    this.retryTimer = setTimeout(() => {
      this.retryTimer = null;
      this.connect();
    }, delay);
  }

  async connect() {
    if (this.stopped || this.paused || this.connecting || this.connected) return;
    this.connecting = true;
    const controller = new AbortController();
    this.controller = controller;
    const stale = () => this.controller !== controller;
    this.onState && this.onState(this.attempts === 0 ? 'connecting' : 'reconnecting');
    let resp;
    try {
      resp = await fetch(this.urlFn(), {
        headers: { Authorization: `Bearer ${state.token}` },
        signal: controller.signal,
        cache: 'no-store',
      });
    } catch (err) {
      if (stale()) return;
      this.connecting = false;
      this.controller = null;
      if (this.stopped || this.paused) return;
      this.scheduleRetry();
      return;
    }
    if (stale()) return;
    if (resp.status === 401 || resp.status === 403) {
      this.connecting = false;
      this.controller = null;
      this.connected = false;
      if (resp.status === 401) {
        this.stopped = true;
        if (this.onUnauthorized) {
          this.onUnauthorized();
        } else if (!isPairingVisible()) {
          showPairing('令牌无效或已更换，请重新配对');
        }
      } else {
        this.scheduleRetry();
      }
      return;
    }
    if (!resp.ok || !resp.body) {
      this.connecting = false;
      this.controller = null;
      this.scheduleRetry();
      return;
    }
    this.connecting = false;
    this.connected = true;
    this.attempts = 0;
    if (this.onOpen) this.onOpen();
    const reader = resp.body.getReader();
    const decoder = new TextDecoder();
    let buffer = '';
    try {
      for (;;) {
        const chunk = await reader.read();
        if (chunk.done) break;
        buffer += decoder.decode(chunk.value, { stream: true });
        buffer = buffer.replace(/\r\n/g, '\n');
        let idx;
        while ((idx = buffer.indexOf('\n\n')) >= 0) {
          const raw = buffer.slice(0, idx);
          buffer = buffer.slice(idx + 2);
          this.handleFrame(raw);
          if (this.stopped || this.paused || stale()) {
            try {
              reader.cancel();
            } catch {
              // ignore
            }
            return;
          }
        }
      }
    } catch {
      // connection dropped
    }
    if (stale()) return;
    this.connected = false;
    this.controller = null;
    if (this.stopped || this.paused) return;
    this.scheduleRetry();
  }

  handleFrame(raw) {
    let eventType = 'message';
    let id = null;
    const dataLines = [];
    for (const line of raw.split('\n')) {
      if (!line || line.startsWith(':')) continue;
      const colon = line.indexOf(':');
      const field = colon === -1 ? line : line.slice(0, colon);
      let value = colon === -1 ? '' : line.slice(colon + 1);
      if (value.startsWith(' ')) value = value.slice(1);
      if (field === 'event') eventType = value;
      else if (field === 'data') dataLines.push(value);
      else if (field === 'id') id = value;
    }
    if (!dataLines.length) return;
    const dataText = dataLines.join('\n');
    if (eventType === 'resync') {
      let data = {};
      try {
        data = JSON.parse(dataText);
      } catch {
        data = {};
      }
      this.onResync && this.onResync(data);
      return;
    }
    let payload;
    try {
      payload = JSON.parse(dataText);
    } catch {
      return;
    }
    this.onEvent && this.onEvent(eventType, payload, id);
  }
}

// ── connection management ───────────────────────────────────────────────────

function setConn(value) {
  state.conn = value;
  if (!els.connPill) return;
  els.connPill.dataset.state = value;
  const labels = {
    online: '在线',
    connecting: '连接中',
    reconnecting: '重连中',
    paused: '已暂停',
    offline: '离线',
  };
  els.connText.textContent = labels[value] || value;
  const pill = els.connPill;
  pill.title = value === 'online' ? '事件流已连接' : '正在与网关同步';
}

function startGlobalStream() {
  stopGlobalStream();
  const stream = new EventStream({
    url: () =>
      `/v1/events?category=control&since=${encodeURIComponent(String(state.lastSeq))}&epoch=${encodeURIComponent(state.logEpoch || '')}`,
    onOpen: () => setConn('online'),
    onState: (phase) => {
      if (state.conn === 'paused') return;
      setConn(phase === 'connecting' ? 'connecting' : 'reconnecting');
    },
    onEvent: (type, env) => {
      if (typeof env.seq === 'number' && env.seq > state.lastSeq) state.lastSeq = env.seq;
      handleEnvelope(env, 'global');
    },
    onResync: (data) => {
      fullResync(`resync:${(data && data.reason) || 'unknown'}`);
    },
    onUnauthorized: () => {
      setConn('offline');
      showPairing('令牌无效或已更换，请重新配对');
    },
  });
  state.stream = stream;
  stream.start();
}

function stopGlobalStream() {
  if (state.stream) {
    state.stream.stop();
    state.stream = null;
  }
}

function startDetailStream(detail) {
  stopDetailStream(detail);
  const sid = detail.sessionId;
  const stream = new EventStream({
    url: () =>
      `/v1/sessions/${encodeURIComponent(sid)}/events?since=${encodeURIComponent(String(detail.streamSeq))}&epoch=${encodeURIComponent(detail.epoch || state.logEpoch || '')}`,
    onEvent: (type, env) => {
      if (typeof env.seq === 'number' && env.seq > detail.streamSeq) detail.streamSeq = env.seq;
      handleEnvelope(env, 'detail');
    },
    onResync: () => {
      if (state.detail === detail) reloadDetail(sid);
    },
    onUnauthorized: () => {
      setConn('offline');
      showPairing('令牌无效或已更换，请重新配对');
    },
  });
  detail.stream = stream;
  stream.start();
}

function stopDetailStream(detail) {
  if (detail && detail.stream) {
    detail.stream.stop();
    detail.stream = null;
  }
}

function pauseAllStreams() {
  if (state.stream) state.stream.pause();
  if (state.detail && state.detail.stream) state.detail.stream.pause();
}

function resumeAllStreams() {
  let pending = false;
  for (const s of [state.stream, state.detail && state.detail.stream]) {
    if (!s) continue;
    const needsConnect = !s.connected && !s.connecting;
    s.resume();
    if (needsConnect) pending = true;
  }
  if (pending) setConn('connecting');
  else if (state.stream) setConn('online');
}

function scheduleResyncRetry(reason) {
  resyncAttempts += 1;
  setConn('reconnecting');
  clearTimeout(resyncRetryTimer);
  const delay = Math.round(
    Math.min(15000, 900 * Math.pow(1.8, Math.min(resyncAttempts, 6))) * (0.8 + Math.random() * 0.4),
  );
  resyncRetryTimer = setTimeout(() => {
    resyncRetryTimer = null;
    if (document.hidden) return;
    fullResync(reason);
  }, delay);
}

async function fullResync(reason) {
  if (!state.token || state.resyncing) return;
  state.resyncing = true;
  try {
    stopGlobalStream();
    if (state.detail) stopDetailStream(state.detail);
    if (!document.hidden) setConn('connecting');
    const res = await rawRpc('bootstrap', {}, 15000);
    applyBootstrap(res);
    resyncAttempts = 0;
    startGlobalStream();
    if (state.detail && !document.hidden) {
      reloadDetail(state.detail.sessionId);
    }
    scheduleRender();
  } catch (err) {
    if (err.code === 'UNAUTHORIZED') {
      state.resyncing = false;
      return;
    }
    scheduleResyncRetry(reason);
  }
  state.resyncing = false;
}

// ── state application (bootstrap + events) ──────────────────────────────────

function applySessionsQuery(query) {
  const sessions = (query && query.sessions) || [];
  state.sessions = new Map();
  for (const s of sessions) state.sessions.set(s.session_id, s);
  if (query && typeof query.rev === 'number') state.sessionsRev = query.rev;
}

function applyInboxQuery(query) {
  const items = (query && query.items) || [];
  state.inbox = new Map();
  for (const item of items) {
    if (item.status === 'archived') continue;
    if (item.interaction_id && state.resolvedInteractions.has(item.interaction_id)) continue;
    state.inbox.set(item.id, item);
  }
  if (query && typeof query.rev === 'number') state.inboxRev = query.rev;
}

function applyOutboxQuery(query) {
  const items = (query && query.items) || [];
  state.outbox = new Map();
  for (const item of items) state.outbox.set(item.id, item);
  if (query && typeof query.rev === 'number') state.outboxRev = query.rev;
}

function applyBootstrap(res) {
  const clockOffset = typeof res.server_time_ms === 'number' ? res.server_time_ms - Date.now() : 0;
  const epochChanged = state.logEpoch !== res.log_epoch;
  state.bootstrap = res;
  state.clockOffset = clockOffset;
  state.logEpoch = res.log_epoch || state.logEpoch;
  state.latestSeq = res.latest_seq || 0;
  state.lastSeq = res.latest_seq || 0;
  state.agentAlive = res.agent_alive !== false;
  state.capabilities = res.capabilities || {};
  state.limits = res.limits || {};
  if (epochChanged) state.seenEvents.clear();
  applySessionsQuery(res.sessions);
  applyInboxQuery(res.inbox);
  applyOutboxQuery(res.outbox);
  const storedFilter = storageGet(WORKSPACE_KEY);
  if (storedFilter && storedFilter !== 'all') {
    state.workspaceFilter = storedFilter;
  }
  if (state.workspaceFilter !== 'all') {
    const workspaces = computeWorkspaces();
    if (!workspaces.some((w) => w.workspace === state.workspaceFilter)) {
      state.workspaceFilter = 'all';
    }
  }
}

function applySessionsUpdated(payload) {
  if (!payload) return;
  if (typeof payload.rev === 'number') state.sessionsRev = Math.max(state.sessionsRev, payload.rev);
  for (const s of payload.upserted || []) {
    state.sessions.set(s.session_id, s);
    const d = state.detail;
    if (d && d.sessionId === s.session_id) {
      d.summary = s;
      d.activeTurnId = s.active_turn_id || null;
      if (!s.active_turn_id) d.cancelRequested = false;
      updateDetailHeader();
      updateDetailComposer();
      if (d.ui) renderDetailQueue();
    }
  }
  for (const id of payload.removed || []) {
    state.sessions.delete(id);
    if (state.detail && state.detail.sessionId === id) closeSession();
  }
}

function applyInboxUpdated(payload) {
  if (!payload) return;
  if (typeof payload.rev === 'number') state.inboxRev = Math.max(state.inboxRev, payload.rev);
  for (const id of payload.removed || []) {
    state.inbox.delete(id);
  }
  for (const item of payload.upserted || []) {
    if (state.resolvedInteractions.has(item.interaction_id || '')) continue;
    if (item.status === 'archived') {
      state.inbox.delete(item.id);
      continue;
    }
    state.inbox.set(item.id, item);
    const d = state.detail;
    if (d && d.sessionId === item.session_id && item.interaction && item.interaction.status === 'pending') {
      d.interactions.set(item.interaction.id, item.interaction);
      renderDetailInteractions();
      updateDetailHeader();
      updateDetailComposer();
    }
  }
}

function applyOutboxUpdated(payload) {
  if (!payload) return;
  if (typeof payload.rev === 'number') state.outboxRev = Math.max(state.outboxRev, payload.rev);
  const item = payload.item;
  if (!item) return;
  state.outbox.set(item.id, item);
}

function applyQueueUpdated(payload) {
  if (!payload || !payload.session_id) return;
  const items = payload.items || [];
  state.queues.set(payload.session_id, items);
  const d = state.detail;
  if (d && d.sessionId === payload.session_id) {
    d.queue = items;
    if (payload.active_turn_id !== undefined) {
      d.activeTurnId = payload.active_turn_id || null;
    }
    renderDetailQueue();
    updateDetailHeader();
    updateDetailComposer();
  }
}

function rememberEvent(id) {
  state.seenEvents.add(id);
  if (state.seenEvents.size > 4096) {
    let removed = 0;
    for (const value of state.seenEvents) {
      state.seenEvents.delete(value);
      removed += 1;
      if (removed >= 512) break;
    }
  }
}

function markInteractionResolved(id) {
  if (!id) return;
  state.resolvedInteractions.add(id);
  if (state.resolvedInteractions.size > 1024) {
    const first = state.resolvedInteractions.values().next().value;
    if (first !== undefined) state.resolvedInteractions.delete(first);
  }
}

function handleEnvelope(env, source) {
  if (!env || typeof env !== 'object') return;
  if (env.event_id) {
    if (state.seenEvents.has(env.event_id)) return;
    rememberEvent(env.event_id);
  }
  const kind = env.type || env.kind;
  const payload = env.payload || {};
  applyGlobalEvent(kind, payload, env);
  if (state.detail && env.session_id && env.session_id === state.detail.sessionId) {
    applyDetailEvent(kind, payload, env, source);
  }
  scheduleRender();
}

function applyGlobalEvent(kind, payload) {
  switch (kind) {
    case 'sessions.updated':
      applySessionsUpdated(payload);
      break;
    case 'inbox.updated':
      applyInboxUpdated(payload);
      break;
    case 'outbox.updated':
      applyOutboxUpdated(payload);
      break;
    case 'queue.updated':
      applyQueueUpdated(payload);
      break;
    case 'agent.exited':
      state.agentAlive = false;
      toast(`Agent 进程已退出：${payload.reason || ''}`, 'error', 6000);
      if (state.detail) {
        updateDetailHeader();
        updateDetailComposer();
      }
      break;
    default:
      break;
  }
}

function applyDetailEvent(kind, payload, env, source) {
  const d = state.detail;
  if (!d) return;
  const fresh = typeof env.seq === 'number' && env.seq > d.baseSeq;
  switch (kind) {
    case 'message.user': {
      if (!fresh || !payload.entry_id) break;
      markLiveSettled(d);
      appendUserEntry(d, payload, env.seq);
      break;
    }
    case 'text.delta':
    case 'thinking.delta': {
      if (!fresh || !payload.entry_id) break;
      appendDelta(d, payload, kind === 'thinking.delta', env.seq);
      break;
    }
    case 'tool.call.start':
    case 'tool.call.update': {
      if (!fresh || !payload.entry_id || !payload.tool) break;
      markLiveSettled(d);
      upsertToolEntry(d, payload, env.seq);
      break;
    }
    case 'turn.started': {
      if (!fresh) break;
      d.activeTurnId = payload.turn_id || null;
      d.cancelRequested = false;
      updateDetailHeader();
      updateDetailComposer();
      renderDetailQueue();
      break;
    }
    case 'turn.completed':
    case 'turn.failed':
    case 'turn.cancelled': {
      if (!fresh) break;
      markLiveSettled(d);
      const activeMatches = !d.activeTurnId || !payload.turn_id || d.activeTurnId === payload.turn_id;
      if (activeMatches) {
        d.activeTurnId = null;
        d.cancelRequested = false;
      }
      const turnKey = payload.turn_id || `seq-${env.seq}`;
      if ((kind === 'turn.failed' || payload.status === 'failed') && !d.noticedFailures.has(turnKey)) {
        d.noticedFailures.add(turnKey);
        appendDetailNotice(d, `回合失败：${payload.error || payload.stop_reason || '未知错误'}`, 'entry-error');
      }
      updateDetailHeader();
      updateDetailComposer();
      renderDetailQueue();
      break;
    }
    case 'approval.required':
    case 'question.required':
    case 'elicitation.required': {
      const inter = payload.interaction;
      if (!inter || inter.status !== 'pending') break;
      if (state.resolvedInteractions.has(inter.id)) break;
      d.interactions.set(inter.id, inter);
      renderDetailInteractions();
      updateDetailHeader();
      updateDetailComposer();
      break;
    }
    case 'approval.resolved':
    case 'question.resolved':
    case 'elicitation.resolved': {
      const id = payload.interaction_id || payload.approval_id;
      if (!id) break;
      markInteractionResolved(id);
      if (d.interactions.delete(id)) {
        renderDetailInteractions();
        updateDetailHeader();
        updateDetailComposer();
      }
      break;
    }
    case 'agent.exited': {
      markLiveSettled(d);
      d.activeTurnId = null;
      updateDetailComposer();
      updateDetailHeader();
      break;
    }
    default:
      break;
  }
}

// ── detail loading & rendering ──────────────────────────────────────────────

async function openSession(sessionId) {
  if (state.detail && state.detail.sessionId === sessionId) return;
  closeSession();
  const backdrop = el('div', { class: 'session-backdrop' });
  const panel = el('div', {
    class: 'session-panel',
    role: 'dialog',
    'aria-modal': 'true',
    tabindex: '-1',
  });
  backdrop.appendChild(panel);

  const titleEl = el('h2', { class: 'panel-title' }, '加载中…');
  const renameBtn = el('button', { class: 'icon-btn small', type: 'button', title: '重命名', 'aria-label': '重命名' }, '✎');
  const closeBtn = el('button', { class: 'icon-btn small', type: 'button', title: '关闭', 'aria-label': '关闭' }, '✕');
  const subEl = el('div', { class: 'panel-sub' });
  const badgesEl = el('div', { class: 'panel-badges' });
  const errorEl = el('div', { class: 'panel-last-error hidden' });
  const header = el(
    'div',
    { class: 'panel-header' },
    el(
      'div',
      { class: 'panel-title-wrap' },
      el('div', { class: 'panel-title-row' }, titleEl, renameBtn),
      subEl,
      badgesEl,
      errorEl,
    ),
    closeBtn,
  );

  const transcriptEl = el('div', { class: 'transcript', role: 'log', 'aria-live': 'polite' });
  const backBtn = el('button', { class: 'back-to-bottom hidden', type: 'button' }, '回到底部');
  const transcriptWrap = el('div', { class: 'transcript-wrap' }, transcriptEl, backBtn);
  const interactionsEl = el('div', { class: 'detail-interactions' });
  const queueEl = el('div', { class: 'queue-bar hidden' });

  const composerInput = el('textarea', {
    class: 'composer-input',
    rows: '1',
    placeholder: '输入消息…',
    'aria-label': '消息',
  });
  const hintEl = el('span', { class: 'composer-hint' });
  const stopBtn = el('button', { class: 'btn small ghost hidden', type: 'button' }, '停止');
  const queueBtn = el('button', { class: 'btn small hidden', type: 'button' }, '排队');
  const sendBtn = el('button', { class: 'btn primary', type: 'button' }, '发送');
  const composerEl = el(
    'div',
    { class: 'composer' },
    composerInput,
    el(
      'div',
      { class: 'composer-actions' },
      hintEl,
      el('div', { class: 'composer-buttons' }, stopBtn, queueBtn, sendBtn),
    ),
  );

  panel.append(header, transcriptWrap, interactionsEl, queueEl, composerEl);

  const d = {
    sessionId,
    backdrop,
    panel,
    summary: state.sessions.get(sessionId) || null,
    baseSeq: 0,
    streamSeq: 0,
    epoch: state.logEpoch || '',
    latestSeq: 0,
    entries: new Map(),
    entryOrder: [],
    olderCursor: null,
    hasOlder: false,
    loadingOlder: false,
    olderRow: null,
    interactions: new Map(),
    cardEls: new Map(),
    queue: [],
    activeTurnId: null,
    refContent: new Map(),
    refLoading: new Map(),
    refErrors: new Map(),
    follow: true,
    loading: true,
    loadToken: {},
    stream: null,
    noticedFailures: new Set(),
    composerBusy: false,
    cancelBusy: false,
    cancelRequested: false,
    drafts: state.drafts,
    ui: {
      header,
      titleEl,
      renameBtn,
      closeBtn,
      subEl,
      badgesEl,
      errorEl,
      transcriptEl,
      transcriptWrap,
      backBtn,
      interactionsEl,
      queueEl,
      composerEl,
      composerInput,
      hintEl,
      stopBtn,
      queueBtn,
      sendBtn,
    },
  };
  state.detail = d;
  els.overlay.append(backdrop);

  backdrop.addEventListener('click', (e) => {
    if (e.target === backdrop) closeSession();
  });
  closeBtn.addEventListener('click', () => closeSession());
  renameBtn.addEventListener('click', () => startRename());
  transcriptEl.addEventListener('scroll', () => {
    const dist = transcriptEl.scrollHeight - transcriptEl.scrollTop - transcriptEl.clientHeight;
    d.follow = dist < 80;
    backBtn.classList.toggle('hidden', d.follow);
  });
  backBtn.addEventListener('click', () => {
    d.follow = true;
    scrollToBottom(d);
    backBtn.classList.add('hidden');
  });
  setupComposer(d);
  updateDetailHeader();
  updateDetailComposer();
  await loadDetail(d);
  panel.focus({ preventScroll: true });
}

function closeSession() {
  const d = state.detail;
  if (!d) return;
  stopDetailStream(d);
  state.detail = null;
  if (d.backdrop) d.backdrop.remove();
  state.inboxCardCache.clear();
  scheduleRender();
}

function reloadDetail(sessionId) {
  const d = state.detail;
  if (!d || d.sessionId !== sessionId) return;
  stopDetailStream(d);
  loadDetail(d).catch(() => {});
}

async function loadDetail(d) {
  const token = {};
  d.loadToken = token;
  d.loading = true;
  renderDetailLoading(d);
  let res;
  try {
    res = await rpc(
      'session.attach',
      { session_id: d.sessionId, message_limit: 10, byte_budget: 200000 },
      { timeoutMs: 20000 },
    );
  } catch (err) {
    if (state.detail !== d || d.loadToken !== token) return;
    d.loading = false;
    if (err.code === 'SESSION_NOT_FOUND') {
      toast('会话不存在', 'error');
      closeSession();
      return;
    }
    renderDetailError(d, err);
    return;
  }
  if (state.detail !== d || d.loadToken !== token) return;
  d.loading = false;
  applyAttach(d, res);
  startDetailStream(d);
}

function applyAttach(d, res) {
  const snapshot = res.snapshot || { messages: [], refs: [], latest_seq: res.latest_seq || 0 };
  const summary = res.session || d.summary;
  if (summary) {
    d.summary = summary;
    state.sessions.set(summary.session_id, summary);
  }
  d.epoch = snapshot.log_epoch || res.log_epoch || state.logEpoch || '';
  d.baseSeq = typeof snapshot.latest_seq === 'number' ? snapshot.latest_seq : (res.latest_seq || 0);
  d.streamSeq = d.baseSeq;
  d.latestSeq = d.baseSeq;
  d.activeTurnId = summary && summary.active_turn_id ? summary.active_turn_id : null;
  d.cancelRequested = summary ? !!summary.cancelling : false;
  d.entries = new Map();
  d.entryOrder = [];
  d.interactions = new Map();
  d.cardEls = new Map();
  d.queue = res.queue || [];
  d.olderRow = null;
  d.hasOlder = false;
  d.olderCursor = snapshot.next_before_seq == null ? null : snapshot.next_before_seq;
  d.loadingOlder = false;
  d.noticedFailures = new Set();

  const tr = d.ui.transcriptEl;
  clear(tr);
  d.ui.interactionsEl && clear(d.ui.interactionsEl);
  d.ui.interactionsEl.classList.add('hidden');
  if (snapshot.has_older && snapshot.next_before_seq != null) {
    d.hasOlder = true;
    d.olderRow = el(
      'div',
      { class: 'older-row' },
      el('button', { class: 'btn small', type: 'button' }, '加载更早消息'),
    );
    const btn = d.olderRow.querySelector('button');
    btn.addEventListener('click', () => loadOlder(d));
    tr.appendChild(d.olderRow);
  }
  for (const raw of snapshot.messages || []) {
    const entry = normalizeSnapshotEntry(raw);
    if (d.entries.has(entry.id)) continue;
    d.entries.set(entry.id, entry);
    d.entryOrder.push(entry.id);
    tr.appendChild(createEntryNode(d, entry));
  }
  for (const inter of res.interactions || []) {
    if (inter && inter.status === 'pending' && !state.resolvedInteractions.has(inter.id)) {
      d.interactions.set(inter.id, inter);
    }
  }
  d.ui.interactionsEl.classList.remove('hidden');
  renderDetailInteractions();
  renderDetailQueue();
  updateDetailHeader();
  updateDetailComposer();
  d.follow = true;
  scrollToBottomSoon(d);
}

function normalizeSnapshotEntry(raw) {
  const entry = {
    id: raw.id,
    seq: raw.seq,
    turn_id: raw.turn_id,
    kind: raw.kind,
    text: raw.text,
    text_ref: raw.text_ref || null,
    text_bytes: raw.text_bytes || 0,
    text_truncated: !!raw.text_truncated,
    live: !!raw.live,
    tool: raw.tool || null,
    created_at_ms: raw.created_at_ms,
  };
  if (entry.text_truncated && entry.text_ref) {
    // keep preview; full text loaded lazily on demand
  }
  return entry;
}

function renderDetailLoading(d) {
  const tr = d.ui.transcriptEl;
  clear(tr);
  tr.appendChild(
    el(
      'div',
      { class: 'empty-state' },
      el('span', { class: 'spinner large' }),
      el('div', {}, '正在加载会话…'),
    ),
  );
}

function renderDetailError(d, err) {
  const tr = d.ui.transcriptEl;
  clear(tr);
  const retry = el('button', { class: 'btn', type: 'button' }, '重试');
  retry.addEventListener('click', () => loadDetail(d));
  tr.appendChild(
    el(
      'div',
      { class: 'empty-state' },
      el('h3', {}, '加载失败'),
      el('div', {}, describeError(err)),
      retry,
    ),
  );
}

function updateDetailHeader() {
  const d = state.detail;
  if (!d) return;
  const s = d.summary || state.sessions.get(d.sessionId);
  const ui = d.ui;
  ui.titleEl.textContent = s ? (s.title || '未命名会话') : d.sessionId;
  const metaParts = [];
  if (s && s.cwd) metaParts.push(s.cwd);
  if (s && s.model) metaParts.push(s.model);
  ui.subEl.textContent = metaParts.join(' · ');
  clear(ui.badgesEl);
  if (s) {
    ui.badgesEl.append(sessionStatusBadge(s, d.activeTurnId));
    if (s.queue_len > 0) {
      ui.badgesEl.append(el('span', { class: 'badge accent' }, `队列 ${s.queue_len}`));
    }
    if (s.pending_count > 0) {
      ui.badgesEl.append(el('span', { class: 'badge warn' }, `待处理 ${s.pending_count}`));
    }
    if (s.last_turn_outcome && !d.activeTurnId) {
      ui.badgesEl.append(
        el('span', { class: 'badge muted' }, outcomeLabel(s.last_turn_outcome)),
      );
    }
  }
  if (s && s.last_error) {
    ui.errorEl.textContent = s.last_error;
    ui.errorEl.classList.remove('hidden');
  } else {
    ui.errorEl.textContent = '';
    ui.errorEl.classList.add('hidden');
  }
}

function updateDetailComposer() {
  const d = state.detail;
  if (!d) return;
  const s = d.summary || state.sessions.get(d.sessionId);
  const running = !!d.activeTurnId;
  const offline = !state.agentAlive || (s && s.online === false);
  const ui = d.ui;
  ui.sendBtn.textContent = running ? '插话' : '发送';
  ui.sendBtn.disabled = d.composerBusy || !!offline;
  ui.queueBtn.classList.toggle('hidden', !running);
  ui.queueBtn.disabled = d.composerBusy || !!offline;
  ui.stopBtn.classList.toggle('hidden', !running);
  const cancelling = d.cancelRequested || (s && s.cancelling);
  ui.stopBtn.textContent = cancelling ? '停止中…' : '停止';
  ui.stopBtn.disabled = d.cancelBusy || !!cancelling || !!offline;
  if (offline) {
    ui.hintEl.textContent = !state.agentAlive ? 'Agent 进程未运行' : '会话离线';
  } else if (running) {
    ui.hintEl.textContent = '插话立即注入当前回合 · 排队稍后发送';
  } else {
    ui.hintEl.textContent = 'Enter 发送 · Shift+Enter 换行';
  }
}

function setupComposer(d) {
  const ui = d.ui;
  ui.composerInput.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
      e.preventDefault();
      submitComposer(d, 'primary');
    }
  });
  ui.sendBtn.addEventListener('click', () => submitComposer(d, 'primary'));
  ui.queueBtn.addEventListener('click', () => submitComposer(d, 'queue'));
  ui.stopBtn.addEventListener('click', () => cancelActiveTurn(d));
  ui.composerInput.addEventListener('focus', () => {
    if (window.innerWidth <= 760 && window.visualViewport) {
      setTimeout(() => ui.composerInput.scrollIntoView({ block: 'nearest' }), 150);
    }
  });
}

async function submitComposer(d, mode) {
  if (d.composerBusy) return;
  const ui = d.ui;
  const text = ui.composerInput.value.trim();
  if (!text) {
    toast('请输入消息', '');
    ui.composerInput.focus();
    return;
  }
  if (!state.agentAlive) {
    toast('Agent 进程未运行', 'error');
    return;
  }
  const s = d.summary || state.sessions.get(d.sessionId);
  if (s && s.online === false) {
    toast('会话离线', 'error');
    return;
  }
  let method = 'turn.submit';
  if (mode === 'primary' && d.activeTurnId) method = 'turn.steer';
  if (mode === 'queue') method = 'turn.submit';
  d.composerBusy = true;
  updateDetailComposer();
  try {
    await rpcWrite(method, { session_id: d.sessionId, text }, { timeoutMs: 30000 });
    if (ui.composerInput.value.trim() === text) ui.composerInput.value = '';
    d.composerBusy = false;
    updateDetailComposer();
    ui.composerInput.focus();
  } catch (err) {
    d.composerBusy = false;
    updateDetailComposer();
    handleActionError(err, '发送失败');
  }
}

async function cancelActiveTurn(d) {
  if (d.cancelBusy) return;
  d.cancelBusy = true;
  updateDetailComposer();
  try {
    await rpcWrite('turn.cancel', { session_id: d.sessionId }, { timeoutMs: 15000 });
    d.cancelRequested = true;
    toast('已请求停止', '');
  } catch (err) {
    handleActionError(err, '停止失败');
  } finally {
    d.cancelBusy = false;
    updateDetailComposer();
  }
}

function scrollToBottom(d) {
  const tr = d.ui.transcriptEl;
  tr.scrollTop = tr.scrollHeight;
  d.ui.backBtn.classList.add('hidden');
}

function scrollToBottomSoon(d) {
  if (!d.follow) return;
  requestAnimationFrame(() => {
    if (state.detail !== d) return;
    scrollToBottom(d);
  });
}

async function loadOlder(d) {
  if (d.loadingOlder || !d.hasOlder) return;
  if (d.olderCursor == null) {
    d.hasOlder = false;
    updateOlderRow(d);
    return;
  }
  d.loadingOlder = true;
  updateOlderRow(d);
  const tr = d.ui.transcriptEl;
  const prevHeight = tr.scrollHeight;
  const prevTop = tr.scrollTop;
  try {
    const res = await rpc(
      'events.older',
      {
        session_id: d.sessionId,
        before_seq: d.olderCursor,
        limit: 20,
        byte_budget: 200000,
      },
      { timeoutMs: 20000 },
    );
    if (state.detail !== d) return;
    const anchor = d.olderRow;
    for (const raw of res.entries || []) {
      const entry = normalizeSnapshotEntry(raw);
      if (d.entries.has(entry.id)) continue;
      d.entries.set(entry.id, entry);
      const node = createEntryNode(d, entry);
      if (anchor && anchor.parentNode === tr) tr.insertBefore(node, anchor);
      else tr.appendChild(node);
    }
    d.hasOlder = !!res.has_more && res.next_before_seq != null;
    d.olderCursor = res.next_before_seq == null ? null : res.next_before_seq;
    d.loadingOlder = false;
    updateOlderRow(d);
    const newHeight = tr.scrollHeight;
    tr.scrollTop = prevTop + (newHeight - prevHeight);
    d.follow = false;
    d.ui.backBtn.classList.remove('hidden');
  } catch (err) {
    d.loadingOlder = false;
    updateOlderRow(d);
    if (state.detail === d) handleActionError(err, '加载历史失败');
  }
}

function updateOlderRow(d) {
  const tr = d.ui.transcriptEl;
  if (d.hasOlder) {
    let row = d.olderRow;
    if (!row) {
      row = el('div', { class: 'older-row' });
      d.olderRow = row;
      tr.prepend(row);
    }
    clear(row);
    const btn = el(
      'button',
      { class: 'btn small', type: 'button' },
      d.loadingOlder ? '加载中…' : '加载更早消息',
    );
    btn.disabled = d.loadingOlder;
    btn.addEventListener('click', () => loadOlder(d));
    row.appendChild(btn);
  } else if (d.olderRow && d.olderRow.parentNode === tr) {
    clear(d.olderRow);
    d.olderRow.appendChild(el('span', { class: 'view-sub' }, '已到最早'));
  }
}

function newEntry(entry) {
  return entry;
}

function resolveEntryText(d, entry) {
  if (entry.text_truncated && entry.text_ref) {
    const cached = d.refContent.get(entry.text_ref.ref_id);
    if (cached !== undefined) {
      entry.text = cached;
      entry.text_truncated = false;
      entry.text_ref = null;
    }
  }
}

function createEntryNode(d, entry) {
  resolveEntryText(d, entry);
  const kind = entry.kind;
  if (kind === 'user') {
    const textEl = el('div', { class: 'entry-text' }, entry.text || '');
    const wrap = el('div', { class: 'entry-body-wrap' }, textEl);
    const node = el(
      'div',
      { class: 'entry entry-user', dataset: { entryId: entry.id } },
      el('div', { class: 'entry-role' }, '你'),
      wrap,
    );
    entry._node = node;
    entry._textEl = textEl;
    setupEntryTextExtra(d, entry, textEl);
    return node;
  }
  if (kind === 'assistant') {
    const textEl = el('div', { class: 'entry-text' }, entry.text || '');
    const node = el(
      'div',
      {
        class: `entry entry-assistant${entry.live ? ' live' : ''}`,
        dataset: { entryId: entry.id },
      },
      el('div', { class: 'entry-role' }, '助手'),
      textEl,
    );
    entry._node = node;
    entry._textEl = textEl;
    setupEntryTextExtra(d, entry, textEl);
    return node;
  }
  if (kind === 'thinking') {
    const label = entry.live ? '思考中…' : '思考过程';
    const labelEl = el('span', {}, label);
    const textEl = el('div', { class: 'entry-text' }, entry.text || '');
    const node = el(
      'details',
      { class: 'entry entry-thinking', dataset: { entryId: entry.id } },
      el('summary', {}, labelEl),
      textEl,
    );
    entry._node = node;
    entry._textEl = textEl;
    entry._summaryLabel = labelEl;
    setupEntryTextExtra(d, entry, textEl);
    return node;
  }
  if (kind === 'tool') {
    return createToolNode(d, entry);
  }
  const textEl = el('div', { class: 'entry-text' }, entry.text || '');
  const node = el(
    'div',
    { class: 'entry', dataset: { entryId: entry.id || '' } },
    el('div', { class: 'entry-role' }, String(kind || '')),
    textEl,
  );
  entry._node = node;
  entry._textEl = textEl;
  return node;
}

function setupEntryTextExtra(d, entry, textEl) {
  if (!entry.text_truncated) return;
  const ref = entry.text_ref;
  const row = el('div', { class: 'ref-row' });
  if (ref) {
    const cached = d.refContent.get(ref.ref_id);
    if (cached !== undefined) {
      entry.text = cached;
      entry.text_truncated = false;
      entry.text_ref = null;
      textEl.textContent = cached;
      return;
    }
    const sizeSpan = el('span', {}, `预览 · 完整 ${formatBytes(entry.text_bytes || ref.size_bytes)}`);
    const btn = el(
      'button',
      { class: 'btn small ghost', type: 'button' },
      d.refLoading.has(ref.ref_id) ? '加载中…' : '展开全文',
    );
    btn.disabled = d.refLoading.has(ref.ref_id);
    btn.addEventListener('click', () => {
      d.refErrors.delete(ref.ref_id);
      const pending = loadRefContent(d, ref);
      btn.disabled = true;
      btn.textContent = '加载中…';
      pending
        .then((text) => {
          entry.text = text;
          entry.text_truncated = false;
          entry.text_ref = null;
          textEl.textContent = text;
          row.remove();
          if (state.detail === d && d.follow) scrollToBottomSoon(d);
        })
        .catch((err) => {
          const msg = refErrorMessage(err);
          d.refErrors.set(ref.ref_id, msg);
          btn.disabled = false;
          btn.textContent = '重试加载全文';
          let errEl = row.querySelector('.entry-error');
          if (!errEl) {
            errEl = el('span', { class: 'entry-error' });
            row.prepend(errEl);
          }
          errEl.textContent = msg;
          toast(msg, 'error');
        });
    });
    row.append(sizeSpan, btn);
  } else {
    row.append(el('span', {}, '内容较长，仅显示预览（回合结束后可展开全文）'));
  }
  entry._node.appendChild(row);
}

function loadRefContent(d, refMeta) {
  if (d.refContent.has(refMeta.ref_id)) return Promise.resolve(d.refContent.get(refMeta.ref_id));
  if (d.refLoading.has(refMeta.ref_id)) return d.refLoading.get(refMeta.ref_id);
  const promise = (async () => {
    let offset = 0;
    let complete = false;
    const parts = [];
    let guard = 0;
    while (!complete) {
      guard += 1;
      if (guard > 64) throw new ApiError('REF_TOO_LARGE', '内容过大，无法展开');
      const res = await rpc(
        'refs.get',
        {
          ref_id: refMeta.ref_id,
          hash: refMeta.hash,
          offset,
          limit: REF_CHUNK,
        },
        { timeoutMs: 20000 },
      );
      parts.push(res.content || '');
      complete = !!res.complete || res.next_offset === null || res.next_offset === undefined;
      if (!complete) {
        offset = res.next_offset;
        if (typeof offset !== 'number') break;
      }
    }
    const text = parts.join('');
    d.refContent.set(refMeta.ref_id, text);
    return text;
  })();
  d.refLoading.set(refMeta.ref_id, promise);
  promise
    .catch(() => {})
    .finally(() => {
      d.refLoading.delete(refMeta.ref_id);
    });
  return promise;
}

function refErrorMessage(err) {
  const code = err && err.code;
  if (code === 'REF_GONE') return '完整内容已过期，无法展开';
  if (code === 'REF_HASH_MISMATCH') return '内容校验失败（ref hash 不一致）';
  if (code === 'NETWORK') return '网络异常，展开失败';
  return describeError(err);
}

function markLiveSettled(d, exceptId) {
  for (const entry of d.entries.values()) {
    if (entry.id === exceptId) continue;
    if (!entry.live) continue;
    entry.live = false;
    if (entry._node) entry._node.classList.remove('live');
    if (entry.kind === 'thinking' && entry._summaryLabel) {
      entry._summaryLabel.textContent = '思考过程';
    }
  }
}

function appendUserEntry(d, payload, seq) {
  const id = payload.entry_id;
  if (!id || d.entries.has(id)) return;
  const entry = {
    id,
    seq,
    turn_id: payload.turn_id,
    kind: 'user',
    text: payload.text || '',
    created_at_ms: payload.created_at_ms || serverNow(),
  };
  d.entries.set(id, entry);
  d.entryOrder.push(id);
  const node = createEntryNode(d, entry);
  d.ui.transcriptEl.appendChild(node);
  if (d.follow) scrollToBottomSoon(d);
}

function appendDelta(d, payload, thinking, seq) {
  const id = payload.entry_id;
  const text = payload.text || '';
  let entry = d.entries.get(id);
  if (!entry) {
    markLiveSettled(d, id);
    entry = {
      id,
      seq,
      turn_id: payload.turn_id,
      kind: thinking ? 'thinking' : 'assistant',
      text: '',
      live: true,
      created_at_ms: serverNow(),
    };
    d.entries.set(id, entry);
    d.entryOrder.push(id);
    const node = createEntryNode(d, entry);
    d.ui.transcriptEl.appendChild(node);
  } else {
    if (!entry.live) {
      entry.live = true;
      if (entry._node) entry._node.classList.add('live');
    }
  }
  entry.text = (entry.text || '') + text;
  if (entry._textEl) entry._textEl.textContent = entry.text;
  if (entry.kind === 'thinking' && entry._summaryLabel) {
    entry._summaryLabel.textContent = '思考中…';
  }
  if (!d.activeTurnId && payload.turn_id) {
    d.activeTurnId = payload.turn_id;
    updateDetailHeader();
    updateDetailComposer();
  }
  if (d.follow) scrollToBottomSoon(d);
}

function appendDetailNotice(d, message, cls) {
  const node = el('div', { class: 'entry' }, el('div', { class: cls }, message));
  d.ui.transcriptEl.appendChild(node);
  if (d.follow) scrollToBottomSoon(d);
}

function toolStatusBadge(status) {
  const label = TOOL_STATUS_LABELS[status] || status || '未知';
  let cls = 'badge muted';
  if (status === 'completed') cls = 'badge ok';
  else if (status === 'failed') cls = 'badge danger';
  else if (status === 'in_progress' || status === 'pending') cls = 'badge warn';
  return el('span', { class: cls }, label);
}

function createToolNode(d, entry) {
  const tool = entry.tool || {};
  const titleEl = el('span', { class: 'tool-title' }, tool.title || tool.tool_call_id || 'tool');
  let badge = toolStatusBadge(tool.status);
  const summary = el('summary', {}, titleEl, badge);
  const bodyEl = el('div', { class: 'tool-body' });
  const card = el(
    'details',
    { class: 'tool-card', dataset: { entryId: entry.id } },
    summary,
    bodyEl,
  );
  entry._node = card;
  entry._titleEl = titleEl;
  entry._summaryBadge = badge;
  entry._summary = summary;
  entry._bodyEl = bodyEl;
  fillToolBody(d, entry, bodyEl);
  card.addEventListener('toggle', () => {
    if (card.open) loadToolRefs(d, entry);
  });
  return card;
}

function applyToolNode(d, entry) {
  const tool = entry.tool || {};
  if (entry._titleEl) {
    entry._titleEl.textContent = tool.title || tool.tool_call_id || 'tool';
  }
  if (entry._summary && entry._summaryBadge) {
    const nextBadge = toolStatusBadge(tool.status);
    entry._summaryBadge.replaceWith(nextBadge);
    entry._summaryBadge = nextBadge;
  }
  if (entry._bodyEl) {
    fillToolBody(d, entry, entry._bodyEl);
  }
  if (entry._node && entry._node.open) loadToolRefs(d, entry);
}

function fillToolBody(d, entry, bodyEl) {
  const tool = entry.tool || {};
  clear(bodyEl);
  const hasInput =
    tool.input_truncated || (tool.input_bytes && tool.input_bytes > 0) || !!tool.input_preview;
  if (hasInput) {
    bodyEl.appendChild(el('div', { class: 'tool-section-label' }, '输入'));
    const loadedIn = tool.input_ref ? d.refContent.get(tool.input_ref.ref_id) : undefined;
    bodyEl.appendChild(
      el(
        'pre',
        { class: 'tool-pre' },
        loadedIn !== undefined ? loadedIn : tool.input_preview || '（无）',
      ),
    );
    if (tool.input_truncated) {
      if (tool.input_ref) {
        if (loadedIn === undefined) {
          appendToolRefRow(d, entry, tool.input_ref, tool.input_bytes, '加载完整输入', bodyEl);
        }
      } else {
        bodyEl.appendChild(el('div', { class: 'ref-row' }, '输入较长，仅显示预览'));
      }
    }
  }
  bodyEl.appendChild(el('div', { class: 'tool-section-label' }, '输出'));
  const loadedOut = tool.output_ref ? d.refContent.get(tool.output_ref.ref_id) : undefined;
  bodyEl.appendChild(
    el(
      'pre',
      { class: 'tool-pre' },
      loadedOut !== undefined ? loadedOut : tool.output_preview || '（无输出）',
    ),
  );
  if (tool.output_truncated) {
    if (tool.output_ref) {
      if (loadedOut === undefined) {
        appendToolRefRow(d, entry, tool.output_ref, tool.output_bytes, '加载完整输出', bodyEl);
      }
    } else {
      bodyEl.appendChild(
        el('div', { class: 'ref-row' }, '输出较长，仅显示预览（回合结束后可查看完整内容）'),
      );
    }
  }
}

function appendToolRefRow(d, entry, refMeta, bytes, label, bodyEl) {
  const row = el('div', { class: 'ref-row' });
  const err = d.refErrors.get(refMeta.ref_id);
  const loading = d.refLoading.has(refMeta.ref_id);
  if (err) row.appendChild(el('span', { class: 'entry-error' }, err));
  row.appendChild(el('span', {}, `预览 · 完整 ${formatBytes(bytes)}`));
  const btn = el(
    'button',
    { class: 'btn small ghost', type: 'button' },
    loading ? '加载中…' : err ? '重试' : label,
  );
  btn.disabled = loading;
  btn.addEventListener('click', () => loadToolRef(d, entry, refMeta));
  row.appendChild(btn);
  bodyEl.appendChild(row);
}

function loadToolRef(d, entry, refMeta) {
  if (d.refLoading.has(refMeta.ref_id)) return;
  d.refErrors.delete(refMeta.ref_id);
  if (d.refContent.has(refMeta.ref_id)) return;
  const pending = loadRefContent(d, refMeta);
  applyToolNode(d, entry);
  pending
    .then(() => {
      if (state.detail === d && d.entries.get(entry.id)) {
        entry.tool = entry.tool || {};
        applyToolNode(d, entry);
      }
    })
    .catch((err) => {
      d.refErrors.set(refMeta.ref_id, refErrorMessage(err));
      if (state.detail === d && d.entries.get(entry.id)) {
        applyToolNode(d, entry);
      }
    });
}

function loadToolRefs(d, entry) {
  const tool = entry.tool || {};
  for (const ref of [tool.input_ref, tool.output_ref]) {
    if (!ref) continue;
    if (d.refContent.has(ref.ref_id) || d.refLoading.has(ref.ref_id) || d.refErrors.has(ref.ref_id)) {
      continue;
    }
    loadToolRef(d, entry, ref);
  }
}

function upsertToolEntry(d, payload, seq) {
  const id = payload.entry_id;
  const tool = payload.tool;
  let entry = d.entries.get(id);
  if (!entry) {
    entry = {
      id,
      seq,
      turn_id: payload.turn_id,
      kind: 'tool',
      tool,
      created_at_ms: serverNow(),
    };
    d.entries.set(id, entry);
    d.entryOrder.push(id);
    const node = createEntryNode(d, entry);
    d.ui.transcriptEl.appendChild(node);
  } else {
    entry.tool = tool;
    if (!entry._node) {
      const node = createEntryNode(d, entry);
      d.ui.transcriptEl.appendChild(node);
    } else if (entry._node.classList && entry._node.classList.contains('tool-card')) {
      applyToolNode(d, entry);
    } else {
      const node = createEntryNode(d, entry);
      entry._node.replaceWith(node);
    }
  }
  if (d.follow) scrollToBottomSoon(d);
}

// ── interactions (permission / question / plan / elicitation) ───────────────

function getDraft(interactionId) {
  let draft = state.drafts.get(interactionId);
  if (!draft) {
    draft = { sel: {}, freeformOn: {}, freeform: {}, feedback: '', elicitValues: {} };
    state.drafts.set(interactionId, draft);
  }
  if (!draft.elicitValues) draft.elicitValues = {};
  return draft;
}

function expiryText(expiresAt) {
  if (!expiresAt) return '';
  const left = expiresAt - serverNow();
  if (left <= 0) return '已过期';
  const total = Math.floor(left / 1000);
  const m = Math.floor(total / 60);
  const s = total % 60;
  return `剩余 ${m}:${String(s).padStart(2, '0')}`;
}

function buildInteractionCard(interaction) {
  const draft = getDraft(interaction.id);
  const card = el('div', { class: 'interaction-card', dataset: { interactionId: interaction.id } });
  const kindLabel = INTERACTION_KIND_LABELS[interaction.kind] || interaction.kind;
  card.appendChild(
    el(
      'div',
      { class: 'interaction-head' },
      el('span', { class: 'badge warn' }, kindLabel),
      el('span', { class: 'interaction-title' }, interaction.title || kindLabel),
      el(
        'span',
        { class: 'interaction-expiry', dataset: { expires: String(interaction.expires_at_ms || 0) } },
        expiryText(interaction.expires_at_ms),
      ),
    ),
  );
  if (interaction.summary && interaction.summary !== interaction.title) {
    card.appendChild(el('div', { class: 'interaction-summary' }, interaction.summary));
  }
  if (interaction.detail) {
    card.appendChild(el('pre', { class: 'interaction-detail' }, interaction.detail));
  }
  if (interaction.kind === 'plan_approval' && interaction.plan_content) {
    card.appendChild(
      el(
        'pre',
        { class: 'interaction-detail plan-content' },
        interaction.plan_content + (interaction.plan_truncated ? '\n…（已截断）' : ''),
      ),
    );
  }
  if (interaction.kind === 'question') {
    (interaction.questions || []).forEach((q, idx) => {
      card.appendChild(buildQuestionBlock(interaction, q, idx, draft));
    });
  }
  if (interaction.kind === 'elicitation') {
    const form = buildElicitationForm(interaction, draft);
    if (form) card.appendChild(form);
  }

  const actions = el('div', { class: 'interaction-actions' });
  if (interaction.kind === 'permission') {
    const options = interaction.options || [];
    for (const opt of options) {
      let cls = 'btn';
      if (opt.kind && opt.kind.startsWith('allow')) cls = 'btn primary';
      else if (opt.kind && opt.kind.startsWith('reject')) cls = 'btn danger';
      const btn = el('button', { class: cls, type: 'button' }, opt.name || opt.option_id);
      btn.addEventListener('click', () => respondPermission(interaction, opt));
      actions.appendChild(btn);
    }
  } else if (interaction.kind === 'question') {
    const submitBtn = el('button', { class: 'btn primary', type: 'button' }, '提交回答');
    submitBtn.addEventListener('click', () => submitQuestion(interaction, draft));
    const cancelBtn = el('button', { class: 'btn ghost', type: 'button' }, '取消');
    cancelBtn.addEventListener('click', () =>
      respondGeneric(interaction, { decision: 'cancel' }, '取消提问失败'),
    );
    actions.append(submitBtn, cancelBtn);
  } else if (interaction.kind === 'plan_approval') {
    const feedback = el('textarea', {
      class: 'feedback-input',
      placeholder: '可选：告诉 Agent 如何修改计划',
      'aria-label': '计划反馈',
    });
    feedback.value = draft.feedback || '';
    feedback.addEventListener('input', () => {
      draft.feedback = feedback.value;
    });
    card.appendChild(feedback);
    const approveBtn = el('button', { class: 'btn primary', type: 'button' }, '批准计划');
    approveBtn.addEventListener('click', () =>
      respondGeneric(interaction, { decision: 'approve' }, '批准失败'),
    );
    const rejectBtn = el('button', { class: 'btn danger', type: 'button' }, '拒绝并反馈');
    rejectBtn.addEventListener('click', () =>
      respondGeneric(
        interaction,
        { decision: 'reject', feedback: draft.feedback || undefined },
        '拒绝失败',
      ),
    );
    const cancelBtn = el('button', { class: 'btn ghost', type: 'button' }, '取消');
    cancelBtn.addEventListener('click', () =>
      respondGeneric(interaction, { decision: 'cancel' }, '取消失败'),
    );
    actions.append(approveBtn, rejectBtn, cancelBtn);
  } else if (interaction.kind === 'elicitation') {
    const view = interaction.elicitation || {};
    if (view.mode === 'url' && view.url) {
      const link = el('a', { class: 'btn small', href: view.url, target: '_blank', rel: 'noopener noreferrer' }, '打开链接');
      actions.appendChild(link);
    }
    const acceptBtn = el('button', { class: 'btn primary', type: 'button' }, '同意');
    acceptBtn.addEventListener('click', () => submitElicitation(interaction, draft));
    const declineBtn = el('button', { class: 'btn danger', type: 'button' }, '拒绝');
    declineBtn.addEventListener('click', () =>
      respondGeneric(interaction, { decision: 'decline' }, '拒绝失败'),
    );
    const cancelBtn = el('button', { class: 'btn ghost', type: 'button' }, '取消');
    cancelBtn.addEventListener('click', () =>
      respondGeneric(interaction, { decision: 'cancel' }, '取消失败'),
    );
    actions.append(acceptBtn, declineBtn, cancelBtn);
  }
  card.appendChild(actions);
  return card;
}

function buildQuestionBlock(interaction, q, qIdx, draft) {
  const multi = !!q.multi_select;
  const sel =
    draft.sel[qIdx] instanceof Set ? draft.sel[qIdx] : new Set(draft.sel[qIdx] || []);
  draft.sel[qIdx] = sel;
  const container = el('div', { class: 'form-field' });
  container.appendChild(el('div', { class: 'interaction-title' }, q.question));
  if (multi) {
    container.appendChild(el('div', { class: 'field-hint' }, '可多选'));
  }
  const optionsEl = el('div', { class: 'interaction-options' });
  const previewEl = el('pre', { class: 'option-preview hidden' });
  const groupName = `q-${interaction.id}-${qIdx}`;

  const refreshPreview = () => {
    if (multi || sel.size !== 1) {
      previewEl.classList.add('hidden');
      previewEl.textContent = '';
      return;
    }
    const label = Array.from(sel)[0];
    const opt = (q.options || []).find((o) => o.label === label);
    if (opt && opt.preview) {
      previewEl.textContent = opt.preview;
      previewEl.classList.remove('hidden');
    } else {
      previewEl.classList.add('hidden');
      previewEl.textContent = '';
    }
  };

  let freeInput = null;
  let freeCheck = null;
  const freeOnChange = () => {
    if (freeCheck.checked) {
      draft.freeformOn[qIdx] = true;
      if (!multi) {
        sel.clear();
        draft.sel[qIdx] = sel;
      }
    } else {
      draft.freeformOn[qIdx] = false;
    }
    refreshPreview();
  };

  for (const opt of q.options || []) {
    const input = el('input', { type: multi ? 'checkbox' : 'radio', name: groupName });
    input.checked = sel.has(opt.label);
    input.addEventListener('change', () => {
      if (multi) {
        if (input.checked) sel.add(opt.label);
        else sel.delete(opt.label);
      } else {
        sel.clear();
        if (input.checked) sel.add(opt.label);
        draft.freeformOn[qIdx] = false;
        if (freeCheck) freeCheck.checked = false;
      }
      draft.sel[qIdx] = sel;
      refreshPreview();
    });
    const main = el(
      'div',
      { class: 'option-main' },
      el('div', { class: 'option-label' }, opt.label),
      opt.description ? el('div', { class: 'option-desc' }, opt.description) : null,
    );
    optionsEl.appendChild(el('label', { class: 'option-row' }, input, main));
  }

  freeCheck = el('input', { type: multi ? 'checkbox' : 'radio', name: groupName });
  freeCheck.checked = !!draft.freeformOn[qIdx];
  freeInput = el('input', {
    type: 'text',
    placeholder: '自定义回答…',
    'aria-label': '自定义回答',
  });
  freeInput.value = draft.freeform[qIdx] || '';
  freeInput.addEventListener('input', () => {
    draft.freeform[qIdx] = freeInput.value;
    if (freeInput.value.trim()) {
      if (!freeCheck.checked) {
        freeCheck.checked = true;
        draft.freeformOn[qIdx] = true;
        if (!multi) {
          sel.clear();
          draft.sel[qIdx] = sel;
          optionsEl.querySelectorAll('input[type="radio"]').forEach((node) => {
            if (node !== freeCheck) node.checked = false;
          });
        }
        refreshPreview();
      }
    }
  });
  freeCheck.addEventListener('change', freeOnChange);
  const freeMain = el(
    'div',
    { class: 'option-main' },
    el('div', { class: 'option-label' }, '其他（自定义）'),
    freeInput,
  );
  optionsEl.appendChild(el('label', { class: 'option-row' }, freeCheck, freeMain));
  optionsEl.appendChild(previewEl);
  container.appendChild(optionsEl);
  refreshPreview();
  return container;
}

function buildElicitationForm(interaction, draft) {
  const view = interaction.elicitation;
  if (!view) return null;
  if (view.mode === 'url') {
    const wrap = el('div', { class: 'interaction-detail' });
    wrap.textContent = view.url ? `请在浏览器完成：${view.url}` : '请在外部完成该请求。';
    return wrap;
  }
  const schema = view.requested_schema || {};
  const properties = schema && typeof schema.properties === 'object' ? schema.properties : {};
  const required = Array.isArray(schema.required) ? schema.required : [];
  const keys = Object.keys(properties);
  const wrap = el('div', { class: 'interaction-options' });
  if (!keys.length) {
    wrap.appendChild(el('div', { class: 'field-hint' }, '该请求无表单字段，可直接同意。'));
    return wrap;
  }
  for (const key of keys) {
    const prop = properties[key] || {};
    const isRequired = required.includes(key);
    const title = prop.title || key;
    const field = el('div', { class: 'form-field' });
    field.appendChild(el('label', {}, isRequired ? `${title} *` : title));
    const current = draft.elicitValues[key];
    if (Array.isArray(prop.enum)) {
      const select = el('select', {});
      if (!isRequired) select.appendChild(el('option', { value: '' }, '（不设置）'));
      for (const optionValue of prop.enum) {
        select.appendChild(el('option', { value: String(optionValue) }, String(optionValue)));
      }
      if (current !== undefined && current !== null) select.value = String(current);
      else if (prop.default !== undefined && prop.default !== null) {
        select.value = String(prop.default);
        draft.elicitValues[key] = String(prop.default);
      }
      select.addEventListener('change', () => {
        draft.elicitValues[key] = select.value;
      });
      field.appendChild(select);
    } else if (prop.type === 'boolean') {
      const check = el('input', { type: 'checkbox' });
      if (current === true) check.checked = true;
      else if (current === false) check.checked = false;
      else if (prop.default === true) {
        check.checked = true;
        draft.elicitValues[key] = true;
      }
      check.addEventListener('change', () => {
        draft.elicitValues[key] = check.checked;
      });
      field.appendChild(el('label', { class: 'option-row' }, check, el('span', {}, title)));
    } else {
      const input = el('input', {
        type: prop.type === 'number' || prop.type === 'integer' ? 'number' : 'text',
      });
      if (current !== undefined && current !== null) input.value = String(current);
      else if (prop.default !== undefined && prop.default !== null) {
        input.value = String(prop.default);
        draft.elicitValues[key] = String(prop.default);
      }
      input.addEventListener('input', () => {
        draft.elicitValues[key] = input.value;
      });
      field.appendChild(input);
    }
    if (prop.description) field.appendChild(el('div', { class: 'field-hint' }, prop.description));
    wrap.appendChild(field);
  }
  return wrap;
}

function setInteractionBusy(id, busy) {
  document.querySelectorAll('.interaction-card').forEach((card) => {
    if (card.dataset.interactionId !== id) return;
    card.querySelectorAll('button').forEach((btn) => {
      if (busy) {
        btn.dataset.prevDisabled = btn.disabled ? '1' : '0';
        btn.disabled = true;
      } else if (btn.dataset.prevDisabled !== undefined) {
        btn.disabled = btn.dataset.prevDisabled === '1';
        delete btn.dataset.prevDisabled;
      }
    });
  });
}

function removeInteractionLocal(id) {
  markInteractionResolved(id);
  for (const [itemId, item] of Array.from(state.inbox.entries())) {
    if (item.interaction_id === id) state.inbox.delete(itemId);
  }
  const d = state.detail;
  if (d && d.interactions.delete(id)) {
    renderDetailInteractions();
    updateDetailHeader();
    updateDetailComposer();
  }
  scheduleRender();
}

async function respondPermission(interaction, opt) {
  const key = `interaction:${interaction.id}`;
  if (state.pendingActions.has(key)) return;
  state.pendingActions.add(key);
  setInteractionBusy(interaction.id, true);
  try {
    await rpcWrite(
      'approval.respond',
      {
        approval_id: interaction.id,
        option_id: opt.option_id,
        turn_epoch: interaction.turn_epoch,
      },
      { timeoutMs: 20000 },
    );
    removeInteractionLocal(interaction.id);
  } catch (err) {
    handleActionError(err, '提交审批失败');
  } finally {
    state.pendingActions.delete(key);
    setInteractionBusy(interaction.id, false);
  }
}

async function respondGeneric(interaction, payload, errorPrefix) {
  const key = `interaction:${interaction.id}`;
  if (state.pendingActions.has(key)) return;
  state.pendingActions.add(key);
  setInteractionBusy(interaction.id, true);
  try {
    const params = Object.assign(
      { interaction_id: interaction.id, turn_epoch: interaction.turn_epoch },
      payload,
    );
    await rpcWrite('interaction.respond', params, { timeoutMs: 20000 });
    removeInteractionLocal(interaction.id);
  } catch (err) {
    handleActionError(err, errorPrefix || '提交失败');
  } finally {
    state.pendingActions.delete(key);
    setInteractionBusy(interaction.id, false);
  }
}

function collectQuestionResponse(interaction, draft) {
  const answers = {};
  const annotations = {};
  let answered = 0;
  (interaction.questions || []).forEach((q, idx) => {
    const sel = draft.sel[idx] instanceof Set ? Array.from(draft.sel[idx]) : [];
    const notes = (draft.freeform[idx] || '').trim();
    const useFreeform = !!draft.freeformOn[idx] && notes.length > 0;
    if (!sel.length && !useFreeform) return;
    answered += 1;
    let labels;
    if (!sel.length && useFreeform) labels = ['Other'];
    else labels = sel.slice();
    answers[q.question] = labels;
    const ann = {};
    if (useFreeform) ann.notes = notes;
    if (!q.multi_select && sel.length === 1) {
      const opt = (q.options || []).find((o) => o.label === sel[0]);
      if (opt && opt.preview) ann.preview = opt.preview;
    }
    if (ann.notes !== undefined || ann.preview !== undefined) {
      annotations[q.question] = ann;
    }
  });
  if (!answered) return null;
  return {
    answers,
    annotations: Object.keys(annotations).length ? annotations : null,
  };
}

async function submitQuestion(interaction, draft) {
  const collected = collectQuestionResponse(interaction, draft);
  if (!collected) {
    toast('请先选择或填写至少一个回答', '');
    return;
  }
  const payload = { decision: 'accept', answers: collected.answers };
  if (collected.annotations) payload.annotations = collected.annotations;
  await respondGeneric(interaction, payload, '提交回答失败');
}

function collectElicitationContent(interaction, draft) {
  const view = interaction.elicitation || {};
  if (view.mode === 'url') return {};
  const schema = view.requested_schema || {};
  const properties = schema && typeof schema.properties === 'object' ? schema.properties : {};
  const required = Array.isArray(schema.required) ? schema.required : [];
  const values = draft.elicitValues || {};
  const content = {};
  const missing = [];
  for (const key of Object.keys(properties)) {
    const prop = properties[key] || {};
    const raw = values[key];
    if (prop.type === 'boolean') {
      if (raw === true || raw === false) content[key] = raw;
      else if (required.includes(key)) missing.push(prop.title || key);
      continue;
    }
    if (raw === undefined || raw === null || String(raw).trim() === '') {
      if (required.includes(key)) missing.push(prop.title || key);
      continue;
    }
    if (prop.type === 'number' || prop.type === 'integer') {
      const num = Number(raw);
      if (Number.isNaN(num)) {
        missing.push(prop.title || key);
        continue;
      }
      content[key] = prop.type === 'integer' ? Math.trunc(num) : num;
    } else {
      content[key] = raw;
    }
  }
  if (missing.length) {
    throw new Error(`请填写必填字段：${missing.join('、')}`);
  }
  return content;
}

async function submitElicitation(interaction, draft) {
  let content;
  try {
    content = collectElicitationContent(interaction, draft);
  } catch (err) {
    toast(describeError(err), 'error');
    return;
  }
  await respondGeneric(interaction, { decision: 'accept', content }, '提交请求失败');
}

function renderDetailInteractions() {
  const d = state.detail;
  if (!d) return;
  const box = d.ui.interactionsEl;
  const pending = Array.from(d.interactions.values())
    .filter((i) => i && i.status === 'pending' && !state.resolvedInteractions.has(i.id))
    .sort((a, b) => (a.created_at_ms || 0) - (b.created_at_ms || 0));
  for (const [id, rec] of Array.from(d.cardEls.entries())) {
    if (!pending.some((p) => p.id === id)) {
      rec.remove();
      d.cardEls.delete(id);
    }
  }
  pending.forEach((inter, idx) => {
    let node = d.cardEls.get(inter.id);
    if (!node) {
      node = buildInteractionCard(inter);
      d.cardEls.set(inter.id, node);
    }
    const target = box.children[idx] || null;
    if (target !== node) box.insertBefore(node, target);
  });
  box.classList.remove('hidden');
}

function renderDetailQueue() {
  const d = state.detail;
  if (!d || !d.ui) return;
  const bar = d.ui.queueEl;
  clear(bar);
  const items = d.queue || [];
  if (!items.length) {
    bar.classList.add('hidden');
    return;
  }
  bar.classList.remove('hidden');
  const allKey = `runall:${d.sessionId}`;
  const allBusy = state.pendingActions.has(allKey);
  const allBtn = el(
    'button',
    { class: 'btn small', type: 'button' },
    allBusy ? '处理中…' : `全部立即发送 (${items.length})`,
  );
  allBtn.disabled = allBusy || !state.agentAlive;
  allBtn.addEventListener('click', () => runAllNow(d.sessionId));
  bar.appendChild(el('div', { class: 'queue-head' }, el('span', {}, `队列 ${items.length}`), allBtn));
  const list = el('div', { class: 'queue-items' });
  for (const item of items) {
    const key = `runnow:${item.id}`;
    const busy = state.pendingActions.has(key);
    const btn = el(
      'button',
      { class: 'btn small', type: 'button' },
      busy ? '发送中…' : '立即发送',
    );
    btn.disabled = busy || !state.agentAlive;
    btn.addEventListener('click', () => runNow(item.id));
    list.appendChild(
      el(
        'div',
        { class: 'queue-chip' },
        el(
          'span',
          { class: 'queue-chip-text', title: item.text_preview || '' },
          item.text_preview || item.command_id || item.id,
        ),
        btn,
      ),
    );
  }
  bar.appendChild(list);
}

// ── actions on queues / outbox / inbox ──────────────────────────────────────

function refreshTransientUi() {
  if (state.detail) renderDetailQueue();
  scheduleRender();
}

async function runNow(outboxId) {
  const key = `runnow:${outboxId}`;
  if (state.pendingActions.has(key)) return;
  state.pendingActions.add(key);
  refreshTransientUi();
  try {
    await rpcWrite('queue.run_now', { outbox_id: outboxId }, { timeoutMs: 30000 });
  } catch (err) {
    handleActionError(err, '立即发送失败');
  } finally {
    state.pendingActions.delete(key);
    refreshTransientUi();
  }
}

async function runAllNow(sessionId) {
  const key = `runall:${sessionId}`;
  if (state.pendingActions.has(key)) return;
  state.pendingActions.add(key);
  refreshTransientUi();
  try {
    await rpcWrite('queue.run_all', { session_id: sessionId }, { timeoutMs: 30000 });
  } catch (err) {
    handleActionError(err, '全部发送失败');
  } finally {
    state.pendingActions.delete(key);
    refreshTransientUi();
  }
}

async function refreshInbox() {
  const res = await rpc('inbox.query', { include_archived: false, limit: 200 }, { timeoutMs: 15000 });
  applyInboxQuery(res);
  scheduleRender();
}

async function refreshOutbox() {
  const res = await rpc('outbox.query', { limit: 200 }, { timeoutMs: 15000 });
  applyOutboxQuery(res);
  scheduleRender();
}

async function refreshLists() {
  try {
    const [sessionsRes, inboxRes, outboxRes] = await Promise.all([
      rpc('sessions.list', {}, { timeoutMs: 15000 }),
      rpc('inbox.query', { include_archived: false, limit: 200 }, { timeoutMs: 15000 }),
      rpc('outbox.query', { limit: 200 }, { timeoutMs: 15000 }),
    ]);
    applySessionsQuery(sessionsRes);
    applyInboxQuery(inboxRes);
    applyOutboxQuery(outboxRes);
    if (state.detail) {
      const s = state.sessions.get(state.detail.sessionId);
      if (s) {
        state.detail.summary = s;
        state.detail.activeTurnId = s.active_turn_id || null;
        updateDetailHeader();
        updateDetailComposer();
      }
    }
    scheduleRender();
  } catch (err) {
    if (err.code !== 'UNAUTHORIZED') toast(`刷新失败：${describeError(err)}`, 'error');
  }
}

function removeInboxForInteraction(id) {
  for (const [itemId, item] of Array.from(state.inbox.entries())) {
    if (item.interaction_id === id) state.inbox.delete(itemId);
  }
}

function handleActionError(err, prefix) {
  const code = (err && err.code) || '';
  let msg = describeError(err);
  if (code === 'NETWORK') {
    msg = '网络异常，请稍后重试';
  } else if (
    code === 'APPROVAL_ALREADY_RESOLVED' ||
    code === 'APPROVAL_EXPIRED' ||
    code === 'APPROVAL_GONE'
  ) {
    const data = (err && err.data) || {};
    const iid = data.interaction_id || data.approval_id;
    if (iid) {
      markInteractionResolved(iid);
      removeInboxForInteraction(iid);
      const d = state.detail;
      if (d && d.interactions.delete(iid)) {
        renderDetailInteractions();
        updateDetailHeader();
        updateDetailComposer();
      }
    }
    refreshInbox().catch(() => {});
    msg = code === 'APPROVAL_EXPIRED' ? '该请求已过期' : '该请求已由其他设备处理';
  } else if (
    code === 'OUTBOX_NOT_QUEUED' ||
    code === 'TURN_NOT_ACTIVE' ||
    code === 'QUEUE_EMPTY' ||
    code === 'SESSION_OFFLINE' ||
    code === 'NO_ACTIVE_TURN'
  ) {
    refreshLists();
    if (code === 'QUEUE_EMPTY') msg = '队列为空';
    else if (code === 'NO_ACTIVE_TURN') msg = '当前没有运行中的回合';
    else if (code === 'OUTBOX_NOT_QUEUED') msg = '该消息已不在队列中';
    else if (code === 'SESSION_OFFLINE') msg = '会话离线';
    else msg = '回合状态已变化';
  } else if (code === 'STALE_REVISION') {
    refreshLists();
    msg = '会话已被其他设备更新，请重试';
  } else if (code === 'DIGEST_MISMATCH') {
    msg = '命令冲突（command_id 已用于不同请求）';
  } else if (code === 'AGENT_UNAVAILABLE') {
    state.agentAlive = false;
  }
  toast(`${prefix ? `${prefix}：` : ''}${msg}`, 'error', 4200);
  return msg;
}

// ── main views ──────────────────────────────────────────────────────────────

function computeWorkspaces(sessions) {
  const map = new Map();
  for (const s of sessions) {
    if (s.archived) continue;
    const ws = s.workspace || s.cwd || 'default';
    let entry = map.get(ws);
    if (!entry) {
      entry = { workspace: ws, waiting: 0, total: 0 };
      map.set(ws, entry);
    }
    entry.total += 1;
    if (s.status === 'waiting_approval' || s.status === 'waiting_input') entry.waiting += 1;
  }
  return Array.from(map.values()).sort((a, b) => a.workspace.localeCompare(b.workspace));
}

function sessionStatusBadge(s, activeTurnOverride) {
  let status = s.status;
  if (activeTurnOverride && s.online && (status === 'idle' || status === 'queued')) {
    status = 'running';
  }
  if (s.online === false || status === 'offline') {
    return el('span', { class: 'badge danger' }, '离线');
  }
  switch (status) {
    case 'waiting_approval':
      return el('span', { class: 'badge warn' }, '等待审批');
    case 'waiting_input':
      return el('span', { class: 'badge warn' }, '等待回答');
    case 'running':
      return el('span', { class: 'badge accent' }, '运行中');
    case 'queued':
      return el('span', { class: 'badge muted' }, '排队中');
    case 'error':
      return el('span', { class: 'badge danger' }, '失败');
    default:
      if (s.last_turn_outcome === 'done') return el('span', { class: 'badge ok' }, '已完成');
      return el('span', { class: 'badge muted' }, '空闲');
  }
}

function outcomeLabel(outcome) {
  if (outcome === 'done') return '上一回合完成';
  if (outcome === 'failed') return '上一回合失败';
  if (outcome === 'cancelled') return '上一回合已取消';
  return outcome || '';
}

function buildSessionCard(s) {
  const needsYou = s.column === 'needs_you';
  const card = el('div', {
    class: `card${needsYou ? ' needs-you' : ''}${s.online === false ? ' offline' : ''}`,
    role: 'button',
    tabindex: '0',
    dataset: { sessionId: s.session_id },
  });
  card.appendChild(el('div', { class: 'card-title' }, s.title || '未命名会话'));
  const metaParts = [workspaceLabel(s.workspace || s.cwd || '')];
  if (s.model) metaParts.push(s.model);
  card.appendChild(el('div', { class: 'card-meta' }, metaParts.join(' · ')));
  const isFailed = s.column === 'failed' && s.last_error;
  const summaryText = isFailed ? s.last_error : s.last_turn_summary || '';
  if (summaryText) {
    card.appendChild(
      el('div', { class: isFailed ? 'card-error' : 'card-summary' }, summaryText),
    );
  }
  const badges = el('div', { class: 'badge-row' });
  badges.appendChild(sessionStatusBadge(s));
  if (s.queue_len > 0) badges.appendChild(el('span', { class: 'badge accent' }, `队列 ${s.queue_len}`));
  if (s.pending_count > 0) {
    badges.appendChild(el('span', { class: 'badge warn' }, `待处理 ${s.pending_count}`));
  }
  if (s.cancelling) badges.appendChild(el('span', { class: 'badge muted' }, '停止中'));
  card.appendChild(badges);
  const footer = el('div', { class: 'card-footer' }, el('span', {}, relativeTime(s.updated_at_ms)));
  if (needsYou) {
    const reasons = s.attention_reasons || [];
    footer.appendChild(
      el(
        'span',
        { class: 'badge warn' },
        reasons.includes('approval') ? '等待审批' : reasons.includes('input') ? '等待回答' : '需要你',
      ),
    );
  }
  card.appendChild(footer);
  card.addEventListener('click', () => openSession(s.session_id));
  card.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      openSession(s.session_id);
    }
  });
  return card;
}

function renderBoard() {
  const view = els.view;
  clear(view);
  const root = el('div', { class: 'view-inner board-inner' });
  const allSessions = Array.from(state.sessions.values()).filter((s) => !s.archived);
  const needsYouCount = allSessions.filter((s) => s.column === 'needs_you').length;
  const header = el(
    'div',
    { class: 'view-header' },
    el('h2', { class: 'view-title' }, '看板'),
    el(
      'span',
      { class: 'view-sub' },
      allSessions.length
        ? `${allSessions.length} 个会话 · ${needsYouCount} 个需要你`
        : '还没有会话',
    ),
    el(
      'div',
      { class: 'view-header-actions' },
      el(
        'button',
        {
          class: 'btn small',
          type: 'button',
          onclick: () => {
            refreshLists();
          },
        },
        '刷新',
      ),
    ),
  );
  root.appendChild(header);
  if (!allSessions.length) {
    const newBtn = el('button', { class: 'btn primary', type: 'button' }, '新建会话');
    newBtn.addEventListener('click', () => openNewSessionModal());
    root.appendChild(
      el(
        'div',
        { class: 'empty-state' },
        el('h3', {}, '还没有会话'),
        el('div', {}, '新建一个会话，Agent 的进展和待办会实时同步到这里。'),
        newBtn,
      ),
    );
    view.appendChild(root);
    return;
  }
  const workspaces = computeWorkspaces(allSessions);
  if (state.workspaceFilter !== 'all' && !workspaces.some((w) => w.workspace === state.workspaceFilter)) {
    state.workspaceFilter = 'all';
  }
  const chips = el('div', { class: 'chips' });
  const allChip = el(
    'button',
    { class: `chip${state.workspaceFilter === 'all' ? ' active' : ''}`, type: 'button' },
    `全部 ${allSessions.length}`,
  );
  allChip.addEventListener('click', () => setWorkspaceFilter('all'));
  chips.appendChild(allChip);
  for (const ws of workspaces) {
    const chip = el(
      'button',
      {
        class: `chip${state.workspaceFilter === ws.workspace ? ' active' : ''}`,
        type: 'button',
        title: ws.workspace,
      },
      ws.waiting > 0 ? el('span', { class: 'chip-dot' }) : null,
      `${workspaceLabel(ws.workspace)} ${ws.total}`,
    );
    chip.addEventListener('click', () => setWorkspaceFilter(ws.workspace));
    chips.appendChild(chip);
  }
  root.appendChild(el('div', { class: 'chips-row' }, chips));

  const filtered = allSessions.filter(
    (s) => state.workspaceFilter === 'all' || (s.workspace || s.cwd || 'default') === state.workspaceFilter,
  );
  if (!filtered.length) {
    const clearBtn = el('button', { class: 'btn', type: 'button' }, '查看全部会话');
    clearBtn.addEventListener('click', () => setWorkspaceFilter('all'));
    root.appendChild(
      el(
        'div',
        { class: 'empty-state' },
        el('h3', {}, '该工作区暂无会话'),
        clearBtn,
      ),
    );
    view.appendChild(root);
    return;
  }
  const columnsEl = el('div', { class: 'board-columns' });
  for (const def of COLUMNS) {
    const colSessions = filtered
      .filter((s) => s.column === def.id)
      .sort((a, b) => {
        if (def.id === 'needs_you') {
          const rank = (a.attention_rank || 9) - (b.attention_rank || 9);
          if (rank !== 0) return rank;
        }
        return (b.updated_at_ms || 0) - (a.updated_at_ms || 0);
      });
    const body = el('div', { class: 'column-body' });
    if (!colSessions.length) {
      body.appendChild(el('div', { class: 'board-empty-hint' }, '暂无'));
    } else {
      for (const s of colSessions) body.appendChild(buildSessionCard(s));
    }
    body.addEventListener('scroll', () => {
      state.boardScroll.cols[def.id] = body.scrollTop;
    });
    const column = el(
      'div',
      { class: 'board-column', dataset: { col: def.id } },
      el(
        'div',
        { class: 'column-head' },
        el('span', {}, def.label),
        el('span', { class: 'count' }, String(colSessions.length)),
      ),
      body,
    );
    columnsEl.appendChild(column);
  }
  let restoringScroll = true;
  columnsEl.addEventListener('scroll', () => {
    if (restoringScroll) return;
    state.boardScroll.left = columnsEl.scrollLeft;
  });
  root.appendChild(columnsEl);
  view.appendChild(root);
  // restore scroll positions after layout
  requestAnimationFrame(() => {
    columnsEl.scrollLeft = state.boardScroll.left || 0;
    columnsEl.querySelectorAll('.board-column').forEach((col) => {
      const colId = col.dataset.col;
      const body = col.querySelector('.column-body');
      if (body && state.boardScroll.cols[colId]) body.scrollTop = state.boardScroll.cols[colId];
    });
    requestAnimationFrame(() => {
      restoringScroll = false;
    });
  });
}

function setWorkspaceFilter(value) {
  state.workspaceFilter = value;
  storageSet(WORKSPACE_KEY, value);
  scheduleRender();
}

function kindBadge(kind) {
  const labels = INBOX_KIND_LABELS;
  let cls = 'badge muted';
  if (kind === 'approval' || kind === 'plan_approval') cls = 'badge warn';
  else if (kind === 'question' || kind === 'elicitation') cls = 'badge accent';
  else if (kind === 'failure') cls = 'badge danger';
  else if (kind === 'completed') cls = 'badge ok';
  return el('span', { class: cls }, labels[kind] || kind || '');
}

function stateBadge(value, labels) {
  let cls = 'badge muted';
  if (value === 'done' || value === 'ok') cls = 'badge ok';
  else if (value === 'failed' || value === 'error') cls = 'badge danger';
  else if (value === 'running' || value === 'sent') cls = 'badge accent';
  else if (value === 'queued') cls = 'badge warn';
  return el('span', { class: cls }, labels[value] || value || '');
}

function buildInboxItemNode(item) {
  const card = el('div', { class: `item-card${item.action_required ? ' action' : ''}` });
  const head = el('div', { class: 'item-head' });
  head.appendChild(kindBadge(item.kind));
  const sessBtn = el('button', { class: 'item-session', type: 'button' }, item.session_title || item.session_id);
  sessBtn.addEventListener('click', () => openSession(item.session_id));
  head.appendChild(sessBtn);
  head.appendChild(el('span', { class: 'item-time' }, relativeTime(item.updated_at_ms || item.created_at_ms)));
  card.appendChild(head);
  if (item.title) card.appendChild(el('div', { class: 'item-title' }, item.title));
  if (item.summary) card.appendChild(el('div', { class: 'item-summary' }, item.summary));
  if (item.interaction && item.interaction.status === 'pending') {
    card.appendChild(buildInteractionCard(item.interaction));
  } else {
    const actions = el('div', { class: 'item-actions' });
    const openBtn = el('button', { class: 'btn small', type: 'button' }, '打开会话');
    openBtn.addEventListener('click', () => openSession(item.session_id));
    const archiveBtn = el('button', { class: 'btn small ghost', type: 'button' }, '归档');
    archiveBtn.addEventListener('click', () => archiveInboxItem(item, archiveBtn));
    actions.append(openBtn, archiveBtn);
    card.appendChild(actions);
  }
  return card;
}

async function archiveInboxItem(item, btn) {
  const key = `archive:${item.id}`;
  if (state.pendingActions.has(key)) return;
  state.pendingActions.add(key);
  btn.disabled = true;
  try {
    await rpcWrite('inbox.archive', { item_id: item.id }, { timeoutMs: 15000 });
    state.inbox.delete(item.id);
    scheduleRender();
  } catch (err) {
    btn.disabled = false;
    if (err.code === 'INBOX_ITEM_NOT_FOUND') {
      state.inbox.delete(item.id);
      scheduleRender();
    } else {
      handleActionError(err, '归档失败');
    }
  } finally {
    state.pendingActions.delete(key);
  }
}

function renderInbox() {
  const view = els.view;
  clear(view);
  const root = el('div', { class: 'view-inner' });
  const items = Array.from(state.inbox.values()).sort(
    (a, b) =>
      (a.attention_rank || 9) - (b.attention_rank || 9) ||
      (b.updated_at_ms || 0) - (a.updated_at_ms || 0),
  );
  const actionCount = items.filter((i) => i.action_required).length;
  root.appendChild(
    el(
      'div',
      { class: 'view-header' },
      el('h2', { class: 'view-title' }, '收件箱'),
      el(
        'span',
        { class: 'view-sub' },
        items.length ? `${items.length} 条 · ${actionCount} 条需要处理` : '暂无待办',
      ),
      el(
        'div',
        { class: 'view-header-actions' },
        el(
          'button',
          {
            class: 'btn small',
            type: 'button',
            onclick: () => {
              refreshLists();
            },
          },
          '刷新',
        ),
      ),
    ),
  );
  if (!items.length) {
    root.appendChild(
      el(
        'div',
        { class: 'empty-state' },
        el('h3', {}, '收件箱为空'),
        el('div', {}, 'Agent 需要确认、提问或完成回合时，会出现在这里。'),
      ),
    );
    view.appendChild(root);
    return;
  }
  const scroll = el('div', { class: 'scroll-inner' });
  const list = el('div', { class: 'list' });
  const currentIds = new Set(items.map((i) => i.id));
  for (const id of Array.from(state.inboxCardCache.keys())) {
    if (!currentIds.has(id)) {
      const cached = state.inboxCardCache.get(id);
      if (cached && cached.node) cached.node.remove();
      state.inboxCardCache.delete(id);
    }
  }
  const orderedNodes = [];
  for (const item of items) {
    const sig = [
      item.kind,
      item.updated_at_ms,
      item.status,
      item.title,
      item.summary,
      item.session_title,
      item.interaction ? item.interaction.id : '',
      item.action_required ? '1' : '0',
    ].join('|');
    let cached = state.inboxCardCache.get(item.id);
    if (!cached || cached.sig !== sig) {
      const node = buildInboxItemNode(item);
      if (cached && cached.node) cached.node.remove();
      cached = { node, sig };
      state.inboxCardCache.set(item.id, cached);
    }
    orderedNodes.push(cached.node);
  }
  orderedNodes.forEach((node, idx) => {
    const target = list.children[idx] || null;
    if (target !== node) list.insertBefore(node, target);
  });
  scroll.appendChild(list);
  root.appendChild(scroll);
  view.appendChild(root);
}

function renderOutbox() {
  const view = els.view;
  clear(view);
  const root = el('div', { class: 'view-inner' });
  const items = Array.from(state.outbox.values()).sort(
    (a, b) => (b.created_at_ms || 0) - (a.created_at_ms || 0),
  );
  const queuedCount = items.filter((i) => i.state === 'queued').length;
  root.appendChild(
    el(
      'div',
      { class: 'view-header' },
      el('h2', { class: 'view-title' }, '发件箱'),
      el(
        'span',
        { class: 'view-sub' },
        items.length ? `${items.length} 条消息 · ${queuedCount} 条排队中` : '暂无发送记录',
      ),
      el(
        'div',
        { class: 'view-header-actions' },
        el(
          'button',
          {
            class: 'btn small',
            type: 'button',
            onclick: () => {
              refreshLists();
            },
          },
          '刷新',
        ),
      ),
    ),
  );
  if (!items.length) {
    root.appendChild(
      el(
        'div',
        { class: 'empty-state' },
        el('h3', {}, '发件箱为空'),
        el('div', {}, '从会话里发送的消息会显示在这里，包括排队与插话状态。'),
      ),
    );
    view.appendChild(root);
    return;
  }
  const scroll = el('div', { class: 'scroll-inner' });
  const list = el('div', { class: 'list' });
  for (const item of items) {
    const card = el('div', { class: 'item-card' });
    const head = el('div', { class: 'item-head' });
    head.appendChild(stateBadge(item.state, OUTBOX_STATE_LABELS));
    if (item.delivery === 'steer' || item.steered) {
      head.appendChild(el('span', { class: 'badge accent' }, '插话'));
    }
    if (item.can_steer && item.state === 'queued') {
      head.appendChild(el('span', { class: 'badge muted' }, '可插话'));
    }
    const sessBtn = el(
      'button',
      { class: 'item-session', type: 'button' },
      item.session_title || item.session_id,
    );
    sessBtn.addEventListener('click', () => openSession(item.session_id));
    head.appendChild(sessBtn);
    head.appendChild(el('span', { class: 'item-time' }, relativeTime(item.created_at_ms)));
    card.appendChild(head);
    card.appendChild(el('div', { class: 'item-title' }, item.text_preview || '（空消息）'));
    if (item.error) card.appendChild(el('div', { class: 'item-summary' }, item.error));
    const actions = el('div', { class: 'item-actions' });
    if (item.state === 'queued') {
      const key = `runnow:${item.id}`;
      const busy = state.pendingActions.has(key);
      const runBtn = el('button', { class: 'btn small primary', type: 'button' }, busy ? '发送中…' : '立即发送');
      runBtn.disabled = busy || !state.agentAlive;
      runBtn.addEventListener('click', () => runNow(item.id));
      actions.appendChild(runBtn);
    }
    const openBtn = el('button', { class: 'btn small ghost', type: 'button' }, '打开会话');
    openBtn.addEventListener('click', () => openSession(item.session_id));
    actions.appendChild(openBtn);
    card.appendChild(actions);
    list.appendChild(card);
  }
  scroll.appendChild(list);
  root.appendChild(scroll);
  view.appendChild(root);
}

// ── shell rendering: tabs, badges, menu, modals, pairing, toast ─────────────

function scheduleRender() {
  if (state.renderQueued) return;
  state.renderQueued = true;
  requestAnimationFrame(() => {
    state.renderQueued = false;
    renderAll();
  });
}

function setBadge(node, count) {
  if (count > 0) {
    node.textContent = count > 99 ? '99+' : String(count);
    node.classList.remove('hidden');
  } else {
    node.textContent = '';
    node.classList.add('hidden');
  }
}

function renderAll() {
  updateTabs();
  updateBadges();
  if (!els.pairing.classList.contains('hidden')) return;
  els.newBtn.classList.toggle('hidden', !state.token);
  if (state.tab === 'board') renderBoard();
  else if (state.tab === 'inbox') renderInbox();
  else renderOutbox();
}

function updateTabs() {
  els.tabs.querySelectorAll('.tab').forEach((tab) => {
    const active = tab.dataset.tab === state.tab;
    tab.classList.toggle('active', active);
    tab.setAttribute('aria-selected', active ? 'true' : 'false');
  });
}

function updateBadges() {
  const sessions = Array.from(state.sessions.values()).filter((s) => !s.archived);
  const needsYou = sessions.filter((s) => s.column === 'needs_you').length;
  const inboxAction = Array.from(state.inbox.values()).filter((i) => i.action_required).length;
  const queued = Array.from(state.outbox.values()).filter((o) => o.state === 'queued').length;
  setBadge(els.badgeBoard, needsYou);
  setBadge(els.badgeInbox, inboxAction);
  setBadge(els.badgeOutbox, queued);
}

function toast(message, kind, ms) {
  if (!els.toastRoot) return;
  const node = el('div', { class: `toast${kind ? ` ${kind}` : ''}` }, String(message || ''));
  els.toastRoot.appendChild(node);
  const ttl = typeof ms === 'number' ? ms : 3200;
  setTimeout(() => {
    node.remove();
  }, ttl);
}

function describeError(err) {
  if (!err) return '未知错误';
  if (err.code === 'NETWORK') return err.message || '网络异常';
  return err.message || err.code || String(err);
}

function closeMenu() {
  els.menu.classList.add('hidden');
}

function openNewSessionModal() {
  closeMenu();
  if (state.modal) state.modal.close();
  const titleInput = el('input', { type: 'text', maxlength: '120', placeholder: '新会话' });
  const cwdInput = el('input', {
    type: 'text',
    placeholder: '默认：网关工作目录',
    autocapitalize: 'off',
    spellcheck: 'false',
  });
  const errorEl = el('div', { class: 'pairing-error' });
  const createBtn = el('button', { class: 'btn primary', type: 'button' }, '创建');
  const cancelBtn = el('button', { class: 'btn ghost', type: 'button' }, '取消');
  const modal = el(
    'div',
    { class: 'modal', role: 'dialog', 'aria-modal': 'true' },
    el('h3', {}, '新建会话'),
    el('div', { class: 'field' }, el('label', {}, '标题（可选）'), titleInput),
    el(
      'div',
      { class: 'field' },
      el('label', {}, '工作目录（可选）'),
      cwdInput,
      el('div', { class: 'field-hint' }, '留空使用网关默认目录'),
    ),
    errorEl,
    el('div', { class: 'modal-actions' }, cancelBtn, createBtn),
  );
  const backdrop = el('div', { class: 'modal-backdrop' }, modal);
  const close = () => {
    backdrop.remove();
    if (state.modal && state.modal.backdrop === backdrop) state.modal = null;
  };
  backdrop.addEventListener('click', (e) => {
    if (e.target === backdrop) close();
  });
  cancelBtn.addEventListener('click', close);
  const submit = async () => {
    if (state.pendingActions.has('session:create')) return;
    const params = {};
    const title = titleInput.value.trim();
    if (title) params.title = title;
    const cwd = cwdInput.value.trim();
    if (cwd) params.cwd = cwd;
    state.pendingActions.add('session:create');
    createBtn.disabled = true;
    errorEl.textContent = '';
    try {
      const res = await rpcWrite('session.create', params, { timeoutMs: 40000 });
      const summary = res && res.session;
      if (summary) state.sessions.set(summary.session_id, summary);
      close();
      if (summary) openSession(summary.session_id);
      scheduleRender();
    } catch (err) {
      createBtn.disabled = false;
      errorEl.textContent = describeError(err);
    } finally {
      state.pendingActions.delete('session:create');
    }
  };
  createBtn.addEventListener('click', submit);
  titleInput.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') {
      e.preventDefault();
      submit();
    }
  });
  els.overlay.appendChild(backdrop);
  state.modal = { backdrop, close };
  setTimeout(() => titleInput.focus(), 0);
}

function startRename() {
  const d = state.detail;
  if (!d) return;
  const s = d.summary || state.sessions.get(d.sessionId);
  if (!s || d.ui.renaming) return;
  d.ui.renaming = true;
  const titleEl = d.ui.titleEl;
  const input = el('input', { class: 'rename-input', type: 'text', maxlength: '120' });
  input.value = s.title || '';
  titleEl.replaceWith(input);
  input.focus();
  input.select();
  let done = false;
  const finish = async (save) => {
    if (done) return;
    done = true;
    const value = input.value.trim();
    d.ui.renaming = false;
    if (!save || !value || value === (s.title || '')) {
      input.replaceWith(titleEl);
      updateDetailHeader();
      return;
    }
    try {
      const res = await rpcWrite(
        'session.rename',
        { session_id: d.sessionId, title: value, expected_version: s.rev },
        { timeoutMs: 15000 },
      );
      if (res && res.session) {
        state.sessions.set(res.session.session_id, res.session);
        d.summary = res.session;
      }
      input.replaceWith(titleEl);
      updateDetailHeader();
      scheduleRender();
    } catch (err) {
      input.replaceWith(titleEl);
      updateDetailHeader();
      handleActionError(err, '重命名失败');
    }
  };
  input.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') {
      e.preventDefault();
      finish(true);
    } else if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      finish(false);
    }
  });
  input.addEventListener('blur', () => {
    finish(true);
  });
}

function showPairing(message) {
  state.token = '';
  storageRemove(TOKEN_KEY);
  stopGlobalStream();
  if (state.detail) {
    stopDetailStream(state.detail);
    if (state.detail.backdrop) state.detail.backdrop.remove();
    state.detail = null;
  }
  clearTimeout(resyncRetryTimer);
  resyncRetryTimer = null;
  setConn('offline');
  els.pairing.classList.remove('hidden');
  els.pairingError.textContent = message || '';
  els.newBtn.classList.add('hidden');
  setTimeout(() => {
    try {
      els.pairingInput.focus();
    } catch {
      // ignore
    }
  }, 0);
}

function hidePairing() {
  els.pairing.classList.add('hidden');
  els.pairingError.textContent = '';
  els.pairingInput.value = '';
}

async function handlePairingSubmit(event) {
  event.preventDefault();
  const token = parseTokenInput(els.pairingInput.value);
  if (!token) {
    els.pairingError.textContent = '请输入配对链接或令牌';
    return;
  }
  state.token = token;
  saveToken(token);
  els.pairingError.textContent = '连接中…';
  try {
    const res = await rawRpc('bootstrap', {}, 15000);
    hidePairing();
    applyBootstrap(res);
    resyncAttempts = 0;
    startGlobalStream();
    scheduleRender();
  } catch (err) {
    if (err.code === 'UNAUTHORIZED') {
      state.token = '';
      storageRemove(TOKEN_KEY);
      els.pairingError.textContent = '令牌无效，请检查配对链接或 gateway-token';
    } else if (err.code === 'NETWORK') {
      els.pairingError.textContent = '无法连接网关，请检查地址与局域网连接';
    } else {
      els.pairingError.textContent = describeError(err);
    }
  }
}

function saveToken(token) {
  storageSet(TOKEN_KEY, token);
}

function cleanTokenFromUrl() {
  try {
    const url = new URL(window.location.href);
    if (url.hash.startsWith('#token=')) {
      url.hash = '';
      window.history.replaceState(null, '', url.pathname + url.search + url.hash);
    }
  } catch {
    // ignore
  }
}

// ── global event bindings ───────────────────────────────────────────────────

function bindEvents() {
  els.tabs.addEventListener('click', (e) => {
    const tab = e.target.closest('.tab');
    if (!tab) return;
    state.tab = tab.dataset.tab;
    updateTabs();
    scheduleRender();
  });
  els.menuBtn.addEventListener('click', (e) => {
    e.stopPropagation();
    els.menu.classList.toggle('hidden');
  });
  document.addEventListener('click', (e) => {
    if (els.menu.classList.contains('hidden')) return;
    if (!els.menu.contains(e.target) && e.target !== els.menuBtn) closeMenu();
  });
  els.menu.addEventListener('click', (e) => {
    const btn = e.target.closest('button[data-action]');
    if (!btn) return;
    const action = btn.dataset.action;
    closeMenu();
    if (action === 'refresh') {
      refreshLists().then(() => toast('已刷新', ''));
    } else if (action === 'new-session') {
      openNewSessionModal();
    } else if (action === 'change-token') {
      showPairing('');
    }
  });
  els.newBtn.addEventListener('click', () => openNewSessionModal());
  els.pairingForm.addEventListener('submit', handlePairingSubmit);
  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') {
      if (state.modal) {
        e.preventDefault();
        state.modal.close();
        return;
      }
      if (!els.menu.classList.contains('hidden')) {
        closeMenu();
        return;
      }
      if (state.detail) {
        e.preventDefault();
        closeSession();
      }
    }
  });
  document.addEventListener('visibilitychange', () => {
    if (!state.token) return;
    if (document.hidden) {
      hiddenAt = Date.now();
      if (state.conn === 'online' || state.conn === 'connecting' || state.conn === 'reconnecting') {
        setConn('paused');
      }
      pauseAllStreams();
      clearTimeout(resyncRetryTimer);
      resyncRetryTimer = null;
    } else {
      const hiddenFor = hiddenAt ? Date.now() - hiddenAt : 0;
      const prevConn = state.conn;
      hiddenAt = 0;
      if (!state.bootstrap || hiddenFor > 15000 || prevConn === 'offline') {
        fullResync('visible');
      } else {
        resumeAllStreams();
      }
    }
  });
  window.addEventListener('online', () => {
    if (!state.token) return;
    if (state.conn === 'offline') {
      fullResync('online');
      return;
    }
    if (state.stream) state.stream.nudge();
    if (state.detail && state.detail.stream) state.detail.stream.nudge();
  });
  window.addEventListener('offline', () => {
    if (!state.token) return;
    if (state.conn !== 'paused' && state.conn !== 'offline') setConn('reconnecting');
  });
  setupViewportHeight();
  setInterval(updateExpiryLabels, 1000);
}

function updateExpiryLabels() {
  const now = serverNow();
  document.querySelectorAll('.interaction-expiry').forEach((node) => {
    const exp = Number(node.dataset.expires || 0);
    if (!exp) return;
    const left = exp - now;
    if (left <= 0) {
      node.textContent = '已过期';
      return;
    }
    const total = Math.floor(left / 1000);
    const m = Math.floor(total / 60);
    const s = total % 60;
    node.textContent = `剩余 ${m}:${String(s).padStart(2, '0')}`;
  });
}

function setupViewportHeight() {
  if (!window.visualViewport) return;
  const apply = () => {
    const vv = window.visualViewport;
    if (!vv) return;
    const keyboardOpen = window.innerWidth <= 760 && vv.height < window.innerHeight - 120;
    if (keyboardOpen) {
      document.documentElement.style.setProperty('--app-h', `${Math.round(vv.height)}px`);
    } else {
      document.documentElement.style.removeProperty('--app-h');
    }
  };
  window.visualViewport.addEventListener('resize', apply);
  window.visualViewport.addEventListener('scroll', apply);
}

// ── boot ────────────────────────────────────────────────────────────────────

async function init() {
  els.app = document.getElementById('app');
  els.tabs = document.getElementById('tabs');
  els.view = document.getElementById('view');
  els.connPill = document.getElementById('conn-pill');
  els.connText = document.getElementById('conn-text');
  els.newBtn = document.getElementById('new-session-btn');
  els.menuBtn = document.getElementById('menu-btn');
  els.menu = document.getElementById('menu');
  els.overlay = document.getElementById('overlay-root');
  els.toastRoot = document.getElementById('toast-root');
  els.pairing = document.getElementById('pairing');
  els.pairingForm = document.getElementById('pairing-form');
  els.pairingInput = document.getElementById('pairing-input');
  els.pairingError = document.getElementById('pairing-error');
  els.badgeBoard = document.getElementById('badge-board');
  els.badgeInbox = document.getElementById('badge-inbox');
  els.badgeOutbox = document.getElementById('badge-outbox');

  state.clientId = loadOrCreateClientId();
  const savedWorkspace = storageGet(WORKSPACE_KEY);
  if (savedWorkspace && savedWorkspace !== 'all') state.workspaceFilter = savedWorkspace;

  bindEvents();
  setConn('connecting');

  const hashToken = parseTokenInput(window.location.hash);
  if (hashToken) {
    state.token = hashToken;
    saveToken(hashToken);
    cleanTokenFromUrl();
  } else {
    const stored = storageGet(TOKEN_KEY);
    if (stored) state.token = stored;
  }

  if (!state.token) {
    showPairing('');
    return;
  }
  hidePairing();
  setConn('connecting');
  await fullResync('initial');
}

init().catch((err) => {
  console.error('gateway init failed', err);
  if (els.pairing && !state.token) showPairing('初始化失败');
});
