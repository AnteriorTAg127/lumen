#!/usr/bin/env node
/**
 * Lumen 真实浏览器端到端：用 CDP 驱动 headless Chromium，逐页做 DOM 断言并截图。
 *
 * 用法：
 *   node scripts/e2e-web.mjs --base http://127.0.0.1:7811 --out /tmp/lumen-e2e
 *   node scripts/e2e-web.mjs --only schedules,schedules-narrow --port 7931
 *   CHROME_BIN=/usr/bin/chromium node scripts/e2e-web.mjs
 *
 * 零第三方依赖：Node 24 自带 fetch 与 WebSocket。
 * 退出码非 0 表示有断言失败；失败时 console / exception 记在 <out>/runtime.log。
 */
import { spawn } from 'node:child_process';
import { cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { join } from 'node:path';

const c = { cyan: '\u001b[36m', green: '\u001b[32m', red: '\u001b[31m', bold: '\u001b[1m', reset: '\u001b[0m' };
const say = text => console.log(`${c.cyan}▸ ${text}${c.reset}`);
const ok = text => console.log(`  ${c.green}✓${c.reset} ${text}`);
const bad = text => console.log(`  ${c.red}✗${c.reset} ${text}`);
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

// ---------- 参数 ----------
function parseArgs(argv) {
  const args = { base: 'http://127.0.0.1:7811', out: '/tmp/lumen-e2e', chrome: '', marketRepo: '', marketUrl: '', trustedKey: '', foreignKey: '', cmdSession: '', pagePlugin: 'pagedemo', warnPlugin: 'warndemo', traceSession: '', only: '' };
  for (let index = 0; index < argv.length; index += 1) {
    const key = argv[index];
    const value = argv[index + 1];
    if (key === '--only' && value) { args.only = value; index += 1; }
    else if (key === '--port' && value) { args.base = `http://127.0.0.1:${value}`; index += 1; }
    else if (key === '--base' && value) { args.base = value.replace(/\/$/, ''); index += 1; }
    else if (key === '--out' && value) { args.out = value; index += 1; }
    else if (key === '--chrome' && value) { args.chrome = value; index += 1; }
    else if (key === '--market-repo' && value) { args.marketRepo = value; index += 1; }
    else if (key === '--market-url' && value) { args.marketUrl = value; index += 1; }
    else if (key === '--trusted-key' && value) { args.trustedKey = value; index += 1; }
    else if (key === '--foreign-key' && value) { args.foreignKey = value; index += 1; }
    else if (key === '--cmd-session' && value) { args.cmdSession = value; index += 1; }
    else if (key === '--page-plugin' && value) { args.pagePlugin = value; index += 1; }
    else if (key === '--warn-plugin' && value) { args.warnPlugin = value; index += 1; }
    else if (key === '--trace-session' && value) { args.traceSession = value; index += 1; }
    else if (key === '--help' || key === '-h') {
      console.log('用法: node scripts/e2e-web.mjs [--base URL | --port N] [--out DIR] [--chrome PATH] [--market-repo DIR] [--market-url URL] [--trusted-key HEX] [--foreign-key HEX] [--cmd-session ID] [--page-plugin ID] [--warn-plugin ID] [--trace-session ID] [--only PAGE_KEY]');
      process.exit(0);
    }
  }
  return args;
}

// ---------- 升级用市场仓库 ----------
/**
 * 复制一份市场仓库、把 hello 的版本抬一个 minor，专门用来验「有更新 → 升级到 x.y.z」。
 * 只改 plugin.toml 与 index.json 里的版本号，wasm 原样带走，所以摘要不变、验签照旧通过。
 * 仓库不存在时返回空值，升级页的断言会如实报「没有升级仓库」，不会静默放过。
 */
function buildUpgradeRepo(repo) {
  const empty = { repo: '', version: '' };
  if (!repo || !existsSync(join(repo, 'index.json'))) return empty;
  const target = `${repo}-upgrade`;
  rmSync(target, { recursive: true, force: true });
  cpSync(repo, target, { recursive: true });
  const indexFile = join(target, 'index.json');
  const index = JSON.parse(readFileSync(indexFile, 'utf8'));
  const entry = (index.plugins ?? []).find(item => item.id === 'hello');
  if (!entry) return empty;
  const parts = String(entry.version ?? '0.1.0').split('.');
  const version = `${Number(parts[0]) || 0}.${(Number(parts[1]) || 0) + 1}.0`;
  entry.version = version;
  index.name = 'e2e-market-upgrade';
  writeFileSync(indexFile, `${JSON.stringify(index, null, 2)}\n`);
  const manifestFile = join(target, entry.path ?? 'hello', 'plugin.toml');
  if (existsSync(manifestFile)) {
    const manifest = readFileSync(manifestFile, 'utf8').replace(/^version\s*=\s*".*"$/m, `version = "${version}"`);
    writeFileSync(manifestFile, manifest);
  }
  return { repo: target, version };
}

// ---------- Chromium 探测 ----------
function which(binary) {
  for (const dir of (process.env.PATH ?? '').split(':')) {
    if (!dir) continue;
    const candidate = join(dir, binary);
    if (existsSync(candidate)) return candidate;
  }
  return undefined;
}

/** 顺序：显式参数 → CHROME_BIN → playwright headless shell（版本号最高）→ PATH 上的 chromium。 */
function findChrome(explicit) {
  if (explicit && existsSync(explicit)) return explicit;
  if (process.env.CHROME_BIN && existsSync(process.env.CHROME_BIN)) return process.env.CHROME_BIN;
  const cache = join(homedir(), '.cache', 'ms-playwright');
  if (existsSync(cache)) {
    const versions = readdirSync(cache)
      .map(name => ({ name, match: /^chromium_headless_shell-(\d+)$/.exec(name) }))
      .filter(entry => entry.match)
      .sort((left, right) => Number(right.match[1]) - Number(left.match[1]));
    for (const { name } of versions) {
      const binary = join(cache, name, 'chrome-headless-shell-linux64', 'chrome-headless-shell');
      if (existsSync(binary)) return binary;
    }
  }
  for (const name of ['chromium', 'google-chrome', 'chromium-browser']) {
    const found = which(name);
    if (found) return found;
  }
  return undefined;
}

// ---------- 启动 / CDP ----------
const profiles = [];
process.on('exit', () => {
  for (const dir of profiles) {
    try { rmSync(dir, { recursive: true, force: true }); } catch { /* 临时目录，忽略 */ }
  }
});

async function launchChrome(binary) {
  // 目录名带 pid：并发的另一次运行不会互相踩。
  const profile = mkdtempSync(join(tmpdir(), `lumen-e2e-chrome-${process.pid}-`));
  profiles.push(profile);
  const child = spawn(binary, [
    '--headless=new', '--no-sandbox', '--disable-dev-shm-usage',
    '--remote-debugging-port=0', `--user-data-dir=${profile}`,
    '--hide-scrollbars', '--mute-audio', '--no-first-run', 'about:blank',
  ], { stdio: ['ignore', 'ignore', 'pipe'], detached: true });
  const endpoint = await new Promise((resolve, reject) => {
    let buffer = '';
    const timer = setTimeout(() => reject(new Error('Chromium 20 秒内没有打印 DevTools 地址')), 20000);
    child.stderr.on('data', chunk => {
      buffer += chunk.toString();
      const match = /DevTools listening on (ws:\/\/\S+)/.exec(buffer);
      if (match) { clearTimeout(timer); resolve(match[1]); }
    });
    child.once('exit', code => { clearTimeout(timer); reject(new Error(`Chromium 提前退出（code ${code}）`)); });
  });
  const port = new URL(endpoint).port;
  const close = async () => {
    const removeProfile = () => {
      const index = profiles.indexOf(profile);
      if (index >= 0) profiles.splice(index, 1);
      try { rmSync(profile, { recursive: true, force: true }); } catch { /* 临时目录，忽略 */ }
    };
    if (child.exitCode !== null || child.signalCode !== null) { removeProfile(); return; }
    const exited = new Promise(resolve => child.once('exit', resolve));
    // detached：杀整个进程组，连带 zygote / renderer 一起走，profile 才不会被补写。
    try { process.kill(-child.pid, 'SIGKILL'); }
    catch { try { child.kill('SIGKILL'); } catch { /* 已经退出 */ } }
    await Promise.race([exited, new Promise(resolve => setTimeout(resolve, 2000))]);
    await new Promise(resolve => setTimeout(resolve, 200));
    removeProfile();
  };
  return { child, endpoint, port, profile, close };
}

class Cdp {
  constructor(socket) {
    this.socket = socket;
    this.seq = 0;
    this.pending = new Map();
    this.handlers = new Map();
    socket.onmessage = event => {
      const message = JSON.parse(event.data);
      if (message.id && this.pending.has(message.id)) {
        const settle = this.pending.get(message.id);
        this.pending.delete(message.id);
        settle(message);
        return;
      }
      if (!message.method) return;
      for (const handler of this.handlers.get(message.method) ?? []) {
        try { handler(message.params ?? {}); } catch { /* 监听器自身的问题不该中断流程 */ }
      }
    };
  }
  static async connect(url) {
    const socket = new WebSocket(url);
    await new Promise((resolve, reject) => {
      socket.onopen = resolve;
      socket.onerror = () => reject(new Error(`连不上 CDP：${url}`));
    });
    return new Cdp(socket);
  }
  on(method, handler) {
    const list = this.handlers.get(method) ?? [];
    list.push(handler);
    this.handlers.set(method, list);
  }
  send(method, params = {}) {
    return new Promise((resolve, reject) => {
      const id = ++this.seq;
      this.pending.set(id, message => message.error
        ? reject(new Error(`${method}: ${message.error.message}`))
        : resolve(message.result));
      this.socket.send(JSON.stringify({ id, method, params }));
    });
  }
  close() {
    try { this.socket.close(); } catch { /* 已经断开 */ }
  }
}

async function openPage(port, url) {
  // 新版本 Chromium 要求 PUT 才会新建标签页。
  const response = await fetch(`http://127.0.0.1:${port}/json/new?${url}`, { method: 'PUT' });
  const target = await response.json();
  const cdp = await Cdp.connect(target.webSocketDebuggerUrl);
  return { cdp, targetId: target.id };
}

async function evaluate(cdp, expression, contextId) {
  const result = await cdp.send('Runtime.evaluate', {
    expression, awaitPromise: true, returnByValue: true, userGesture: true,
    // 不传 contextId 就是页面主世界；传的是 Page.createIsolatedWorld 建出来的子帧世界。
    ...(contextId ? { contextId } : {}),
  });
  if (result.exceptionDetails) {
    const detail = result.exceptionDetails.exception?.description ?? result.exceptionDetails.text ?? '未知异常';
    throw new Error(`页面脚本异常：${detail}`);
  }
  return result.result?.value;
}

async function waitForDom(cdp, timeout = 15000) {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    const ready = await evaluate(cdp,
      "document.readyState === 'complete' && !!document.querySelector('main, .section-page, .chat-page')");
    if (ready === true) return true;
    await sleep(150);
  }
  return false;
}

/** 数据是异步拉的：轮询断言表达式，直到全部通过或超时，返回最后一次快照。 */
async function pollChecks(cdp, expression, timeout = 15000, contextId) {
  const deadline = Date.now() + timeout;
  let snapshot = { checks: [] };
  while (true) {
    const value = await evaluate(cdp, expression, contextId);
    if (value && Array.isArray(value.checks)) {
      snapshot = value;
      if (value.checks.length > 0 && value.checks.every(check => check.pass)) return snapshot;
    }
    if (Date.now() >= deadline) return snapshot;
    await sleep(250);
  }
}

/**
 * 在帧树里深度找第一个满足条件的帧（含主帧）。
 * 插件页 iframe 没有 allow-same-origin：宿主 JS 读不到它的 document，
 * 但它仍是同一渲染进程里的子帧，所以 CDP 的 Page.getFrameTree 能列出、Page.createIsolatedWorld 能进。
 */
function findFrame(node, predicate) {
  if (!node) return undefined;
  if (node.frame && predicate(node.frame)) return node.frame;
  for (const child of node.childFrames ?? []) {
    const found = findFrame(child, predicate);
    if (found) return found;
  }
  return undefined;
}

/** 等插件页 iframe 出现在帧树里，并在它的文档上开一个隔离世界（DOM 与主世界共享，命名空间独立）。 */
async function attachPluginFrame(cdp, frameUrlPart, timeout = 10000) {
  const deadline = Date.now() + timeout;
  let last = '';
  while (Date.now() < deadline) {
    const { frameTree } = await cdp.send('Page.getFrameTree');
    const frame = findFrame(frameTree, item => (item.url || '').includes(frameUrlPart));
    if (frame) {
      const world = await cdp.send('Page.createIsolatedWorld', {
        frameId: frame.id, worldName: 'lumen-e2e-bridge',
      });
      return { frame, contextId: world.executionContextId };
    }
    last = JSON.stringify(frameTree).slice(0, 300);
    await sleep(150);
  }
  throw new Error(`10 秒内没有在帧树里找到 ${frameUrlPart}（最后帧树：${last}）`);
}

/** 点第一个文案包含 label 且未被禁用的按钮；点不到（还没渲染 / 正忙）返回 false，由调用方下一轮重试。 */
function clickButtonContaining(cdp, label) {
  return evaluate(cdp, `(() => {
    const button = [...document.querySelectorAll('button')]
      .find(node => (node.textContent || '').includes(${JSON.stringify(label)}));
    if (!button || button.disabled) return false;
    button.click();
    return true;
  })()`);
}

/**
 * CDP 真实鼠标点：moved → pressed → released 全走 Input 域，浏览器自己派发 mousedown/up/click。
 * 坐标来自页面里 getBoundingClientRect + elementFromPoint 的命中结果，不调用 el.click()。
 */
async function dispatchRealClick(cdp, x, y) {
  await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
  await cdp.send('Input.dispatchMouseEvent', {
    type: 'mousePressed', x, y, button: 'left', buttons: 1, clickCount: 1,
  });
  await cdp.send('Input.dispatchMouseEvent', {
    type: 'mouseReleased', x, y, button: 'left', buttons: 0, clickCount: 1,
  });
}

/**
 * 浏览器级连接：只为了拿下载事件。
 * behavior=deny 表示不落盘、也不建下载目录，但 eventsEnabled 仍会推 Browser.downloadWillBegin，
 * 里面的建议文件名足以证明「这次点击真的触发了下载」，比断言提示文案更硬。
 */
async function attachBrowserEvents(endpoint) {
  const cdp = await Cdp.connect(endpoint);
  const downloads = [];
  cdp.on('Browser.downloadWillBegin', params => downloads.push(params));
  let behaviorError = '';
  try {
    await cdp.send('Browser.setDownloadBehavior', { behavior: 'deny', eventsEnabled: true });
  } catch (error) {
    behaviorError = error.message;
  }
  return { downloads, behaviorError, close: () => cdp.close() };
}

/**
 * 挑一个「真的有阶段行」的会话来跑轨迹页。
 *
 * 轨迹页不认 ?session= 时会落到列表里的第一个会话（web/src/pages/traces/TracesPage.tsx:74-92），
 * 而播种出来的那一轮 mock 回合在另一个会话里：钉不住会话，瀑布就是空的，「点第二个 span」无从谈起。
 * 判定只用 API 事实：逐会话取轨迹、逐轨迹取阶段，第一个 ≥2 段阶段的会话胜出。
 * 读不到就返回空串，页面按默认会话打开，断言会如实报「没有阶段行」，不会静默放过。
 * 注意 /api/traces 的参数叫 sessionId（camelCase + deny_unknown_fields，写 session= 会 400）。
 */
async function pickTraceSession(base, explicit) {
  if (explicit) return explicit;
  try {
    const sessions = await (await fetch(`${base}/api/sessions`)).json();
    const rows = Array.isArray(sessions) ? sessions : (sessions.items ?? []);
    for (const row of rows) {
      const id = row && row.id;
      if (!id) continue;
      const list = await (await fetch(`${base}/api/traces?sessionId=${encodeURIComponent(id)}&limit=5`)).json();
      const items = Array.isArray(list) ? list : (list.items ?? []);
      for (const item of items) {
        const traceId = item && (item.id ?? item.traceId);
        if (!traceId) continue;
        const detail = await (await fetch(`${base}/api/traces/${encodeURIComponent(traceId)}`)).json();
        const spans = (detail && detail.spans) || [];
        if (spans.length >= 2) return id;
      }
    }
  } catch {
    // 读不到就当没有：页面照常打开，断言会报「瀑布里没有阶段行」。
  }
  return '';
}

/**
 * 给瀑布造一条「父阶段 → 子阶段」的关系。
 *
 * 折叠按钮只在 hasChildren 时才渲染（web/src/pages/traces/Waterfall.tsx:60-95），而真实回放里
 * 每个阶段都是顶层：宿主唯一的构造点是 crates/lumen-agent/src/governance.rs:343，parent_id 恒为 None。
 * 也就是说「点 twisty 折叠」这条交互在纯种子数据下永远点不到。为了让它真跑，这里往临时库里补一个
 * 子阶段（挂在跨度最大的那个顶层阶段下），一次 INSERT OR IGNORE，同一份库重复跑不会插第二条。
 * 库路径取自 LUMEN_DATA_DIR（scripts/e2e-web.sh:33 导出它）；没有库就如实返回「没播种」。
 */
async function seedNestedTraceSpan(sessionId) {
  if (!sessionId) return { ok: false, detail: '没有会话 id，跳过子阶段播种' };
  const dir = process.env.LUMEN_DATA_DIR || '';
  if (!dir) return { ok: false, detail: 'LUMEN_DATA_DIR 没导出，跳过子阶段播种' };
  const file = join(dir, 'lumen.db');
  if (!existsSync(file)) return { ok: false, detail: `库里没有 ${file}` };
  let DatabaseSync;
  try {
    ({ DatabaseSync } = await import('node:sqlite'));
  } catch (error) {
    return { ok: false, detail: `node:sqlite 不可用：${error.message}` };
  }
  const db = new DatabaseSync(file);
  try {
    db.exec('PRAGMA busy_timeout=5000');
    const traces = db.prepare('SELECT id FROM traces WHERE session_id = ? ORDER BY created_at DESC, id DESC LIMIT 5').all(sessionId);
    const parentOf = db.prepare(`SELECT id, name, start_offset_ms FROM trace_spans
      WHERE trace_id = ? AND parent_id IS NULL ORDER BY duration_ms DESC, start_offset_ms ASC LIMIT 1`);
    const insert = db.prepare(`INSERT OR IGNORE INTO trace_spans
      (id, trace_id, parent_id, name, start_offset_ms, duration_ms, status, attrs_json, created_at, updated_at)
      VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`);
    const stamp = new Date().toISOString();
    const done = [];
    for (const row of traces) {
      const parent = parentOf.get(row.id);
      if (!parent) continue;
      // id 固定（同一份库里幂等）；非 32 位十六进制也没关系，主键是 TEXT，页面只拿 name 显示。
      const id = `e2e-child-${row.id.slice(0, 20)}`;
      const outcome = insert.run(id, row.id, parent.id, 'tool', (parent.start_offset_ms || 0) + 1, 120, 'ok',
        JSON.stringify({ tool: 'hello_greet', step: 0, seeded: 'e2e-narrow' }), stamp, stamp);
      if (outcome && outcome.changes) done.push(`${row.id.slice(0, 8)} 的 ${parent.name} → tool`);
    }
    return {
      ok: done.length > 0,
      count: traces.length,
      detail: done.length
        ? `补了 ${done.length} 个子阶段（${done.join('；')}）`
        : `这 ${traces.length} 条轨迹里没有能挂子阶段的顶层阶段`,
    };
  } catch (error) {
    return { ok: false, detail: `写库失败：${error.message}` };
  } finally {
    try { db.close(); } catch { /* 关不掉不影响断言 */ }
  }
}

/**
 * 「重新量坐标 → elementFromPoint 命中校验 → CDP 真鼠标点」的固定套路。
 *
 * script 在页面里执行，必须返回 {x, y, inside, hit}；inside=false 时不派发事件，把挡住它的元素带回去。
 * 每次点击前都重跑一遍 script 而不是复用旧坐标：清零/授权会插一条 .plugins-banner 横幅、
 * 浮层会把内容下推，旧坐标会点到别的元素上（0.53 的收件箱卡就是这么红的）。
 */
/**
 * 播种一条会话预设（幂等）。
 *
 * 设置页与聊天页两组断言都要「列表里至少有一条」，而 e2e 的临时数据目录每次都是空的；
 * 在这里用真 HTTP 建一条，比让页面自己走「新建」流程稳定（表单字段多、又会被下一组
 * 用例的改名改写）。名字固定，重跑时先查再建，避免 409 也让断言不依赖顺序。
 */
async function seedPreset(base) {
  const name = 'E2E 预设种子';
  try {
    const list = await (await fetch(`${base}/api/presets`)).json();
    const hit = (list.items || []).find(row => row.name === name);
    if (hit) return { id: hit.id, name: hit.name, reused: true };
    const response = await fetch(`${base}/api/presets`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        name,
        description: 'e2e 播种：一套可复用的会话起点',
        systemPrompt: '你是 e2e 播种的助手，回答简短。',
        temperature: 0.6,
        topP: 1,
        maxTokens: 2048,
        approval: 'ask',
        allowedTools: [],
        memoryScope: 'session',
        timeAwareness: true,
        autoCompact: true,
      }),
    });
    const body = await response.json().catch(() => null);
    return {
      id: body && body.preset ? body.preset.id : null,
      name,
      status: response.status,
      ok: response.ok,
    };
  } catch (error) {
    // 后端还没这条路由时（旧二进制），让断言按它自己的话红，不要把整趟跑挂掉。
    return { error: String(error) };
  }
}

async function seedPreviewPreset(base) {
  // 预览组专用播种：技能白名单与提示词模板都是「新会话上一定与 null 不同」的字段，
  // 所以真实后端会稳定给出 ≥2 行差异；不指定 provider/model —— 那会让预设跟随会话，模型行消失。
  const name = 'E2E 预览种子';
  const payload = {
    name,
    description: 'e2e 播种：套用预设预览用',
    systemPrompt: '你是 e2e 预览种子，回答简短。',
    temperature: 0.5,
    topP: 1,
    maxTokens: 2048,
    approval: 'ask',
    allowedTools: [],
    skills: ['e2e-skill', 'other-skill'],
    memoryScope: 'session',
    timeAwareness: true,
    autoCompact: true,
    promptTemplate: '预览种子模板',
  };
  try {
    const list = await (await fetch(`${base}/api/presets`)).json();
    const hit = (list.items || []).find(row => row.name === name);
    if (hit) {
      // 同名预设可能是上一趟跑留下的旧库：PATCH 补齐字段，保证差异行数是确定的。
      await fetch(`${base}/api/presets/${encodeURIComponent(hit.id)}`, {
        method: 'PATCH',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(payload),
      });
      return { id: hit.id, name: hit.name, reused: true };
    }
    const response = await fetch(`${base}/api/presets`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(payload),
    });
    const body = await response.json().catch(() => null);
    return {
      id: body && body.preset ? body.preset.id : null,
      name,
      status: response.status,
      ok: response.ok,
    };
  } catch (error) {
    // 后端还没这条路由时（旧二进制），让断言按它自己的话红，不要把整趟跑挂掉。
    return { error: String(error) };
  }
}

async function seedSkill(base, name = 'e2e-skill') {
  try {
    // 技能路由只有 PUT /api/skills/{name}（没有 POST /api/skills）：同名覆盖，天然幂等。
    const response = await fetch(`${base}/api/skills/${encodeURIComponent(name)}`, {
      method: 'PUT',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ description: 'e2e 播种：技能白名单用', body: 'e2e 播种的技能正文，仅供技能白名单断言。', enabled: true }),
    });
    const body = await response.json().catch(() => null);
    return {
      name,
      status: response.status,
      ok: response.ok,
      detail: body && body.notice ? String(body.notice) : '',
    };
  } catch (error) {
    // 旧二进制没有技能路由时，让下游断言按「找不到复选框」红，不要把整趟跑挂掉。
    return { name, error: String(error) };
  }
}

/**
 * 技能检索组的播种：两条技能的中文正文只差一个双字（构建流程 / 构建脚本）。
 * 查询「构建流程」在 AND 语义下只该命中前一条——这是 tokenize + AND 的可观察行为。
 */
async function seedSearchSkillPair(base) {
  const flow = 'e2e-search-flow';
  const script = 'e2e-search-script';
  const put = async (name, description, body) => {
    const response = await fetch(`${base}/api/skills/${encodeURIComponent(name)}`, {
      method: 'PUT',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ description, body, enabled: true }),
    });
    return { name, status: response.status, ok: response.ok };
  };
  try {
    const flowRow = await put(flow, '构建流程的固定步骤', '## 构建流程\n1. 先跑 lint，再跑单测。\n2. 两条都绿才允许合并。');
    const scriptRow = await put(script, '构建脚本的位置说明', '## 构建脚本\n构建脚本放在 scripts/build.sh，别在正文里写死路径。');
    return {
      base, flow, script,
      ok: flowRow.ok && scriptRow.ok,
      detail: `${flow}=${flowRow.status} · ${script}=${scriptRow.status}`,
    };
  } catch (error) {
    return { base, flow, script, ok: false, detail: `PUT 失败：${error.message}` };
  }
}

/** 收尾：两条播种技能都删掉，别留在数据目录里污染后续运行。 */
async function cleanSearchSkillPair(seed) {
  if (!seed || !seed.flow) return;
  for (const name of [seed.flow, seed.script]) {
    await fetch(`${seed.base}/api/skills/${encodeURIComponent(name)}`, { method: 'DELETE' }).catch(() => null);
  }
}

/**
 * demo 组的前置（0.87.0）：`/skills?demo=1` 一进来就会自动选上清单第一条——mock 里的 `code-review`——
 * 详情那一枪走的是**真** `GET /api/skills/code-review`：`api.readSkill` 没有 mock 分支
 * （`web/src/lib/api.ts` 不在这一片的文件清单里，也不该为了演示在页面上再开一条读取路径）。
 * 临时数据目录里没有这颗技能，浏览器就把响应记成 `log[network]: … 404`，整组的
 * 「无 console / 异常」门禁会因此判红。所以先在临时库里写出一颗同名技能，组后再删掉：
 * 404 从源头消失，就不用给这两组开 `allowErrors` 白名单——白名单会把真事故一起放进来。
 */
async function seedDemoSelectedSkill(base) {
  const name = 'code-review';
  try {
    const response = await fetch(`${base}/api/skills/${encodeURIComponent(name)}`, {
      method: 'PUT',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        description: '审查改动：先读 diff，再挑问题，最后给结论',
        body: '## 审查改动\n1. 先看测试覆盖，再看实现。\n2. 只提能落地的意见。',
        enabled: true,
      }),
    });
    return { base, name, ok: response.ok, detail: `${name}=${response.status}` };
  } catch (error) {
    return { base, name, ok: false, detail: `PUT 失败：${error.message}` };
  }
}

/** 收尾：把上面那颗临时技能删掉，别留在数据目录里污染后续组（例如技能数、台账分母）。 */
async function cleanDemoSelectedSkill(seed) {
  if (!seed || !seed.name) return;
  await fetch(`${seed.base}/api/skills/${encodeURIComponent(seed.name)}`, { method: 'DELETE' }).catch(() => null);
}

/**
 * 技能使用台账组的播种：两条名字带固定前缀的技能，从没被提示词挑中 / 检索到 / 读过。
 * 台账是程序写的、没有用户写入口，所以「没用过」只能用刚建出来的技能来验：
 * 它们不该出现在 `/api/skills/usage` 的 items 里，左栏也应当直说「没被用上」。
 */
const USAGE_SKILL_NAMES = ['e2e-usage-alpha', 'e2e-usage-beta'];
/**
 * 0.91.0「冷技能」专用的那颗：建出来、**不搜、不读、也不进任何回合**——
 * 台帐里就查不到它，页面必须把它标成「没被用过」。
 *
 * 为什么不复用上面那两条：它们已经挂在「台账小字 = 7 天：没被用上」那几条断言上，
 * 名字一旦被别处引用，改一处就得追着改两套文案。这颗只服务一件事，
 * 断言里可以放心写死「这颗必须带 data-skill-idle」。
 */
const IDLE_SKILL_NAME = 'e2e-idle-gamma';

async function seedUsageSkills(base) {
  const put = async name => {
    const response = await fetch(`${base}/api/skills/${encodeURIComponent(name)}`, {
      method: 'PUT',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        description: 'e2e 播种：技能使用台账用',
        body: '## 台账\n这条技能只用来验证「没被用上」的标注，没被挑中、没被检索、没被读过。',
        enabled: true,
      }),
    });
    return { name, status: response.status, ok: response.ok };
  };
  try {
    const rows = [];
    for (const name of [...USAGE_SKILL_NAMES, IDLE_SKILL_NAME]) rows.push(await put(name));
    return {
      base,
      names: [...USAGE_SKILL_NAMES, IDLE_SKILL_NAME],
      idle: IDLE_SKILL_NAME,
      ok: rows.every(row => row.ok),
      detail: rows.map(row => `${row.name}=${row.status}`).join(' · '),
    };
  } catch (error) {
    return { base, names: [...USAGE_SKILL_NAMES, IDLE_SKILL_NAME], idle: IDLE_SKILL_NAME, ok: false, detail: `PUT 失败：${error.message}` };
  }
}

/** 台账组收尾：两条播种技能都删掉（404 不算错，别的组可能已经收过）。 */
async function cleanUsageSkills(seed) {
  if (!seed || !seed.base) return;
  for (const name of seed.names ?? []) {
    await fetch(`${seed.base}/api/skills/${encodeURIComponent(name)}`, { method: 'DELETE' }).catch(() => null);
  }
}

/**
 * 0.92.0「从诊断到修」组的播种：一颗**冷**技能——建出来、不搜、不读、也不进任何回合，
 * 所以台账里查不到它，左栏必须标「没被用过」，那正是这组要一路点到描述框里的入口。
 *
 * 为什么不复用 `e2e-idle-gamma`：那颗挂在 0.91.0 那组的两条断言上（左栏小字、开关数字），
 * 收尾时机也不同（那组跑完就删）。这组要把它**点进深链再改地址**，共用会让两组互相踩。
 */
const FOCUS_SKILL_NAME = 'e2e-idle-focus';
/** 深链指向一个不存在的名字时，右栏该说的是「没有这个技能」。 */
const FOCUS_MISSING_NAME = 'e2e-no-such-skill';

async function seedFocusSkill(base) {
  try {
    const response = await fetch(`${base}/api/skills/${encodeURIComponent(FOCUS_SKILL_NAME)}`, {
      method: 'PUT',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        description: 'e2e 播种：从诊断到修',
        body: '## 从诊断到修\n这条技能只用来验证「点一下落到描述框」，没被挑中、没被检索、没被读过。',
        enabled: true,
      }),
    });
    return {
      base,
      name: FOCUS_SKILL_NAME,
      missing: FOCUS_MISSING_NAME,
      ok: response.ok,
      detail: `${FOCUS_SKILL_NAME}=${response.status}`,
    };
  } catch (error) {
    return { base, name: FOCUS_SKILL_NAME, missing: FOCUS_MISSING_NAME, ok: false, detail: `PUT 失败：${error.message}` };
  }
}

/**
 * 0.93.0「加进会话白名单」组的播种：一颗冷技能 + 一条**别的**技能 + 两个会话。
 *
 * 为什么要两把技能：`PATCH /api/sessions/{id}` 收的是**整数组**，直接传 `[name]` 会把
 * 人既有的白名单全删掉。所以「甲」会话先放 `keep`，点完必须看到 `[keep, name]`——
 * 这是这版最容易出的错，也是这组存在的理由。
 *
 * 为什么「乙」会话一开始就含它：浮层要给「已在白名单」的灰行，那颗按钮 disabled，
 * 不点也不该消失（点下去什么都没变，比灰着更让人以为坏了）。
 */
const WHITELIST_SKILL_NAME = 'e2e-whitelist-cold';
const WHITELIST_KEEP_NAME = 'e2e-whitelist-keep';

async function seedWhitelistSkill(base) {
  const json = { 'content-type': 'application/json' };
  const put = (name, description) => fetch(`${base}/api/skills/${encodeURIComponent(name)}`, {
    method: 'PUT', headers: json,
    body: JSON.stringify({ description, body: `## ${name}\n播种：只给「加进会话白名单」那组用。`, enabled: true }),
  });
  const makeSession = async (title, skills) => {
    const created = await (await fetch(`${base}/api/sessions`, { method: 'POST', headers: json, body: JSON.stringify({ title }) })).json();
    if (skills && skills.length) {
      await fetch(`${base}/api/sessions/${created.id}`, { method: 'PATCH', headers: json, body: JSON.stringify({ skills }) });
    }
    return created;
  };
  try {
    await put(WHITELIST_SKILL_NAME, 'e2e 播种：还没被任何人用过');
    await put(WHITELIST_KEEP_NAME, 'e2e 播种：白名单里本来就有的那一条');
    const stamp = Date.now().toString(36).slice(-5);
    const openTitle = `e2e 白名单 甲 ${stamp}`;
    const hasTitle = `e2e 白名单 乙 ${stamp}`;
    const open = await makeSession(openTitle, [WHITELIST_KEEP_NAME]);
    const has = await makeSession(hasTitle, [WHITELIST_SKILL_NAME]);
    return {
      base, name: WHITELIST_SKILL_NAME, keep: WHITELIST_KEEP_NAME,
      openId: open.id, hasId: has.id, titles: { open: openTitle, has: hasTitle },
      ok: Boolean(open.id && has.id), detail: `甲=${open.id} 乙=${has.id}`,
    };
  } catch (error) {
    return { base, name: WHITELIST_SKILL_NAME, keep: WHITELIST_KEEP_NAME, ok: false, detail: `播种失败：${error.message}` };
  }
}

/** 收尾：删两个会话与两颗技能（404 不算错）。 */
async function cleanWhitelistSkill(seed) {
  if (!seed || !seed.base) return;
  for (const id of [seed.openId, seed.hasId]) {
    if (id) await fetch(`${seed.base}/api/sessions/${id}`, { method: 'DELETE' }).catch(() => null);
  }
  for (const name of [seed.name, seed.keep]) {
    if (name) await fetch(`${seed.base}/api/skills/${encodeURIComponent(name)}`, { method: 'DELETE' }).catch(() => null);
  }
}

/** 收尾：删掉播种技能（404 不算错，别的组可能已经收过）。 */
async function cleanFocusSkill(seed) {
  if (!seed || !seed.base || !seed.name) return;
  await fetch(`${seed.base}/api/skills/${encodeURIComponent(seed.name)}`, { method: 'DELETE' }).catch(() => null);
}

/**
 * 0.86.0 分页组的播种：把「薄缺口」补到 60 条，量复盘条的「还有 N 条 · 再取 50」能不能一页页翻完。
 *
 * 台账（`skill_usage_daily`）**没有写入口**——计数是程序观测的结果，不是用户能填的表单
 * （见 crates/lumen-store/src/skill_usage.rs 的「没有 HTTP 写入口」）。所以造缺口只有两条路：
 *
 * 1. 真跑几十轮提示词装配，每轮把这批技能都写进 `<runtime_state>`——慢，而且会把 picked
 *    记进别的组也在读的同一份台账；
 * 2. 直接往**测试实例**的 lumen.db 里写台账行（形状与程序写的一模一样：按天一行、picked=1、
 *    read=0）。
 *
 * 这里选 2：零依赖（Node 24 自带 `node:sqlite`），而且只写 `LUMEN_DATA_DIR` 指向的临时目录
 * （e2e-web.sh 用 mktemp 建的，跑完就删）。技能本体仍然走正规的 `PUT /api/skills/<name>`：
 * 「描述短不短」是后端的判据（< 12 字），那一条不能靠写库伪造。
 */
const THIN_PAGE_TOTAL = 60;             // 目标：60 条薄缺口（> 50，必然跨页）
const THIN_PAGE_PREFIX = 'e2e-thin-';
const THIN_PAGE_DESCRIPTION = 'E2E薄';   // 3 个字，远短于后端 `THIN_DESCRIPTION_CHARS`（12）

/** 播种技能本体：描述只有 3 个字 → 后端 `list()` 会把它判成 thinDescription。 */
async function seedThinPageSkills(base, names) {
  const rows = [];
  for (const name of names) {
    try {
      const response = await fetch(`${base}/api/skills/${encodeURIComponent(name)}`, {
        method: 'PUT',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({
          description: THIN_PAGE_DESCRIPTION,
          body: '## 分页\n这条技能只用来演示复盘条翻页，没有别的用途。',
          enabled: true,
        }),
      });
      rows.push({ name, status: response.status, ok: response.ok });
    } catch (error) {
      rows.push({ name, status: String(error.message), ok: false });
    }
  }
  const bad = rows.filter(row => !row.ok);
  return {
    ok: bad.length === 0,
    names: [...names],
    detail: `${rows.length - bad.length}/${rows.length} 条 PUT 成功`
      + (bad.length ? ` · 失败：${bad.map(row => `${row.name}=${row.status}`).join(' ')}` : ''),
  };
}

/**
 * 台账行：今天（UTC，和后端 `since` 同一把尺子）各写一行 picked=1 / read=0。
 * `ON CONFLICT` 覆盖而不是累加：这组的期望值是「正好 N 条薄缺口、每条 gap=1」，
 * 重跑时不能因为上一次的残留把 gap 越堆越大（gap 只影响排序，不影响条数，但期望值要稳）。
 */
async function seedThinPageLedger(names) {
  const dir = process.env.LUMEN_DATA_DIR;
  if (!dir) return { ok: false, detail: '没有 LUMEN_DATA_DIR（这组要从 scripts/e2e-web.sh 跑），跳过写库' };
  const file = join(dir, 'lumen.db');
  if (!existsSync(file)) return { ok: false, detail: `台账库还没建出来：${file}` };
  let sqlite = null;
  try { sqlite = await import('node:sqlite'); } catch (error) {
    return { ok: false, detail: `这个 Node 没有 node:sqlite：${error.message}` };
  }
  const db = new sqlite.DatabaseSync(file);
  try {
    db.exec('PRAGMA busy_timeout = 5000');
    db.exec(`DELETE FROM skill_usage_daily WHERE skill LIKE '${THIN_PAGE_PREFIX}%'`);
    db.exec(`DELETE FROM skill_registry WHERE skill LIKE '${THIN_PAGE_PREFIX}%'`);
    const day = new Date().toISOString().slice(0, 10);
    const at = new Date().toISOString();
    const insert = db.prepare(`INSERT INTO skill_usage_daily (day, skill, picked, searched, read, last_at)
      VALUES (?, ?, 1, 0, 0, ?)
      ON CONFLICT(day, skill) DO UPDATE SET picked = 1, searched = 0, read = 0, last_at = excluded.last_at`);
    for (const name of names) insert.run(day, name, at);
    return { ok: true, detail: `${names.length} 行写入 ${file}（day=${day}，picked=1 / read=0）` };
  } catch (error) {
    return { ok: false, detail: `写 ${file} 失败：${error.message}` };
  } finally {
    try { db.close(); } catch { /* 已经关了 */ }
  }
}

/** 收尾：播种的技能与台账行都清掉，别把 60 条假缺口留给后面的页组。 */
async function cleanThinPage(seed) {
  if (!seed) return { ok: true, detail: '没有播种结果' };
  for (const name of seed.names ?? []) {
    await fetch(`${seed.base}/api/skills/${encodeURIComponent(name)}`, { method: 'DELETE' }).catch(() => null);
  }
  const dir = process.env.LUMEN_DATA_DIR;
  let ledger = '跳过（没有 LUMEN_DATA_DIR）';
  if (dir && existsSync(join(dir, 'lumen.db'))) {
    try {
      const sqlite = await import('node:sqlite');
      const db = new sqlite.DatabaseSync(join(dir, 'lumen.db'));
      try {
        db.exec('PRAGMA busy_timeout = 5000');
        db.exec(`DELETE FROM skill_usage_daily WHERE skill LIKE '${THIN_PAGE_PREFIX}%'`);
        db.exec(`DELETE FROM skill_registry WHERE skill LIKE '${THIN_PAGE_PREFIX}%'`);
        ledger = '台账行已删';
      } finally { try { db.close(); } catch { /* 已经关了 */ } }
    } catch (error) { ledger = `台账清理失败：${error.message}`; }
  }
  return { ok: true, names: seed.names ?? [], detail: `${(seed.names ?? []).length} 条技能已删 · ${ledger}` };
}

async function clickWithScript(cdp, script) {
  const spot = await evaluate(cdp, `(() => { ${script} })()`);
  if (!spot) return { ok: false, detail: '坐标脚本没有返回结果' };
  if (spot.missing) return { ok: false, detail: spot.missing };
  if (!spot.inside) return { ok: false, spot, detail: `命中点被「${spot.hit || '别的元素'}」挡住` };
  await dispatchRealClick(cdp, spot.x, spot.y);
  return { ok: true, spot };
}

/**
 * 0.71 起：带技能白名单的预设点「导出」会先弹「导出会话预设」浮层（勾选框默认勾上），
 * 确认后才下发文件。这里等它出现并点确认；没弹出（预设没有技能）就原样返回，
 * 不让旧的「一键直下」断言因为多一步确认而假红。
 */
async function confirmPresetExportIfAsked(cdp) {
  const present = () => evaluate(cdp, `(() => !!document.querySelector('[data-preset-export-confirm]'))()`);
  for (let attempt = 0; attempt < 15 && !(await present()); attempt += 1) await sleep(100);
  if (!(await present())) return { asked: false, ok: true };
  const spot = await clickWithScript(cdp, `
    const button = document.querySelector('[data-preset-export-confirm]');
    if (!button) return { missing: '浮层确认按钮不见了' };
    button.scrollIntoView({ block: 'center' });
    const rect = button.getBoundingClientRect();
    const x = Math.round(rect.x + rect.width / 2);
    const y = Math.round(rect.y + rect.height / 2);
    const hit = document.elementFromPoint(x, y);
    return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
      hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
  return { asked: true, ok: spot.ok, detail: spot.detail, spot };
}

// ---------- 三十八个页面的断言 ----------
// 每个表达式都在页面里执行，返回 { checks: [{ name, pass, detail }] }。
// 需要 CDP 事件（下载、文件选择器）或真实交互的页面另带 after({ cdp, downloads })，返回额外断言。

/** 聊天页地址：?session= 钉死到播种出来的空会话，免得斜杠指令那轮写进别人的会话。 */
const chatPathFor = id => (id ? `/?session=${encodeURIComponent(id)}` : '/');
/** 会话头「技能白名单」浮层的锚点选择器（ChatPage.tsx 里的 role=dialog + aria-label）。 */
const DIALOG_SELECTOR = 'div[role=dialog][aria-label="会话技能白名单"]';

// 候选技能页组的播种：两条草稿（一条用来采纳、一条用来丢弃）。
// 顺序不能反：`POST /api/skills/drafts` 在同名真技能已存在时本身就回 409，
// 所以草稿先进库，再造同名技能逼出「要用草稿覆盖它吗？」的二次确认。
async function seedDrafts({ base }) {
      const stamp = Date.now().toString(36);
      const keep = `e2e-draft-${stamp}-a`;
      const drop = `e2e-draft-${stamp}-b`;
      const seed = { ok: true, base, keep, drop, detail: '' };
      for (const [name, marker] of [[keep, 'E2E-DRAFT-MARKER-A'], [drop, 'E2E-DRAFT-MARKER-B']]) {
        try {
          const response = await fetch(`${base}/api/skills/drafts`, {
            method: 'POST',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify({
              name,
              description: `e2e 播种的候选技能 ${name}`,
              body: `# ${marker}\n\ne2e 播种的候选正文：只用来验证「查看」浮层的原文展示与采纳后的落盘。\n`,
              proposedBy: 'session:s_e2e',
              sourceSession: 's_e2e',
            }),
          });
          if (!response.ok) { seed.ok = false; seed.detail = `POST /api/skills/drafts → HTTP ${response.status}`; }
        } catch (error) {
          seed.ok = false;
          seed.detail = `POST /api/skills/drafts 失败：${String(error)}`;
        }
      }
      try {
        // 候选存好之后再造一个同名真技能（反过来不行：同名技能存在时 POST 候选本身就 409）。
        // 这样直接点「采纳」会撞 409，逼出「技能已存在，要用草稿覆盖它吗？」。
        const response = await fetch(`${base}/api/skills/${encodeURIComponent(keep)}`, {
          method: 'PUT',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ description: 'e2e 播种：占位技能（等候选覆盖）', body: 'E2E-SKILL-ORIGINAL-BODY', enabled: true }),
        });
        if (!response.ok) { seed.ok = false; seed.detail = `PUT /api/skills/{name} → HTTP ${response.status}`; }
      } catch (error) {
        seed.ok = false;
        seed.detail = `PUT /api/skills/{name} 失败：${String(error)}`;
      }
      return seed;
}

// 收尾：采纳出来的技能和两条候选都删干净（断言中途失败也照删）。
async function cleanDrafts(base, keep, drop) {
  try {
    if (base && keep) await fetch(`${base}/api/skills/${encodeURIComponent(keep)}`, { method: 'DELETE' });
    for (const name of [keep, drop]) {
      if (base && name) await fetch(`${base}/api/skills/drafts/${encodeURIComponent(name)}`, { method: 'DELETE' });
    }
  } catch { /* 清理失败不该把断言结果弄红 */ }
}

/**
 * 沉睡分档的播种：走 HTTP 建 3 条候选，再把其中一条 frontmatter 的 `updated-at:` 改到 40 天前。
 *
 * 为什么不改文件 mtime：后端把 `updated-at` 当分档与清理的**权威值**
 * （crates/lumen-store/src/skills.rs:897-906，缺这一行才退回 mtime），
 * 而 HTTP 新建候选写入的就是「此刻」——线上建不出 40 天前的草稿，只能建完改这一行。
 * 数据目录取自 LUMEN_DATA_DIR（scripts/e2e-web.sh:33 导出）；拿不到就如实返回「没播种」。
 */
async function seedAgingDrafts({ base }) {
  const stamp = Date.now().toString(36);
  const names = [`e2e-age-${stamp}-a`, `e2e-age-${stamp}-b`, `e2e-age-${stamp}-c`];
  const seed = { ok: true, base, names, sleepy: names[2], detail: '' };
  for (const name of names) {
    try {
      const response = await fetch(`${base}/api/skills/drafts`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({
          name,
          description: `e2e 沉睡分档的候选 ${name}`,
          body: '# E2E-AGE-MARKER\n\n用来验证「沉睡」分档与「清理 30 天没动的候选」。\n',
          proposedBy: 'session:s_e2e',
          sourceSession: 's_e2e',
        }),
      });
      if (!response.ok) { seed.ok = false; seed.detail += `POST ${name} → HTTP ${response.status}；`; }
    } catch (error) {
      seed.ok = false;
      seed.detail += `POST ${name} 失败：${String(error)}；`;
    }
  }
  const dir = process.env.LUMEN_DATA_DIR || process.env.DATA_DIR || '';
  if (!dir) { seed.ok = false; seed.detail += '没有 LUMEN_DATA_DIR，改不了 updated-at；'; return seed; }
  try {
    const file = join(dir, 'skill-drafts', `${seed.sleepy}.md`);
    const source = readFileSync(file, 'utf8');
    if (!/^updated-at:/m.test(source)) {
      seed.ok = false;
      seed.detail += `${file} 里没有 updated-at: 行；`;
    } else {
      // 与后端 iso_from_mtime 同款：毫秒 + `Z` 的 RFC3339（time::parse_iso 认这个格式）。
      const at = new Date(Date.now() - 40 * 86_400_000).toISOString();
      writeFileSync(file, source.replace(/^updated-at:.*$/m, `updated-at: ${at}`));
    }
  } catch (error) {
    seed.ok = false;
    seed.detail += `改 updated-at 失败：${String(error)}；`;
  }
  return seed;
}

/** 沉睡组的收尾：把还剩的候选都删掉（沉睡那条多半已被 purge 删过，404 不算错）。 */
async function cleanAgingDrafts(base, names = []) {
  const removed = [];
  for (const name of names) {
    if (!base || !name) continue;
    try {
      await fetch(`${base}/api/skills/drafts/${encodeURIComponent(name)}`, { method: 'DELETE' });
      removed.push(name);
    } catch { /* 清理失败不该把断言结果弄红 */ }
  }
  return removed;
}

const pageChecks = (providerName, marketRepo = '', upgrade = { repo: '', version: '' },
  keys = { trusted: '', foreign: '', base: '', cmdSession: '', marketUrl: '', pagePlugin: 'pagedemo', warnPlugin: 'warndemo', traceSession: '' }) => [
  {
    // 插件斜杠指令（聊天页）：输入 `/` → GET /api/commands → `.composer-commands` 面板。
    // 这一组没法用纯 DOM 表达式断言：输入框是受控组件（直接写 value 再派发 input 会被 React 丢掉）、
    // 条目把应用指令挂在 onMouseDown 上（click 不触发）、Escape 与 Enter 都要求焦点真在输入框里。
    // 所以交互全放在 after 里用 CDP 键鼠事件做（全选 → 退格 → 插入文本 = 真实敲键），逐条打印实测值。
    key: 'commands-panel',
    path: chatPathFor(keys.cmdSession),
    title: '聊天页 · 插件斜杠指令',
    timeout: 20000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const area = document.querySelector('textarea[aria-label="输入消息"]');
      const messages = document.querySelectorAll('.message-stack .message').length;
      const loading = !!document.querySelector('.flow-status');
      // ?session= 指向播种的空会话：一条消息都没有，跑完 requests=1 / promptTokens=0 才干净。
      // 「加载骨架还在」时不能开始打字：那会儿的首个 input 会让位给取数后的重渲染。
      add('聊天页可交互：输入框可用、目标会话已就绪且没有消息',
        !!area && !area.disabled && messages === 0 && !loading,
        (area ? (area.disabled ? 'textarea 被禁用' : 'textarea 可用') : '没有 textarea[aria-label=输入消息]')
        + ' · 消息 ' + messages + ' 条 · 载入中：' + (loading ? '是' : '否'));
      return { checks };
    })()`,
    after: async ({ cdp }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const sessionId = keys.cmdSession || '';

      // 像用户一样改输入框：全选 → 退格 → 插入文本，全是 CDP 的真实编辑动作。
      // 直接写 .value 再派发 input 在页面首帧会被 React 静默丢掉（首屏取数后的重渲染把值刷回空），
      // 而「退格清空 + 插入」保证值一定真的变了，受控组件的 onChange 与重渲染都稳定跟上。
      const type = async value => {
        const focused = await evaluate(cdp, `(() => {
          const area = document.querySelector('textarea[aria-label="输入消息"]');
          if (!area) return false;
          area.focus();
          area.select();
          return document.activeElement === area;
        })()`);
        if (!focused) return null;
        for (const phase of ['rawKeyDown', 'keyUp']) {
          await cdp.send('Input.dispatchKeyEvent', {
            type: phase, key: 'Backspace', code: 'Backspace', windowsVirtualKeyCode: 8, nativeVirtualKeyCode: 8,
          });
        }
        if (value) await cdp.send('Input.insertText', { text: value });
        return evaluate(cdp, `(() => {
          const area = document.querySelector('textarea[aria-label="输入消息"]');
          return area ? area.value : null;
        })()`);
      };
      const composer = () => evaluate(cdp, `(() => {
        const area = document.querySelector('textarea[aria-label="输入消息"]');
        if (!area) return null;
        return { value: area.value, focused: document.activeElement === area, disabled: area.disabled };
      })()`);
      // 面板快照：每行是 `/{name}` + 说明 + 插件 id（见 ChatPage.tsx 的 .composer-command-*）。
      const panel = () => evaluate(cdp, `(() => {
        const box = document.querySelector('.composer-commands');
        if (!box) return null;
        return {
          role: box.getAttribute('role') || '',
          label: box.getAttribute('aria-label') || '',
          rows: [...box.querySelectorAll('.composer-command')].map(row => ({
            name: (row.querySelector('.composer-command-name')?.textContent || '').trim(),
            desc: (row.querySelector('.composer-command-desc')?.textContent || '').trim(),
            plugin: (row.querySelector('.composer-command-plugin')?.textContent || '').trim(),
          })),
        };
      })()`);
      // 面板由异步的 GET /api/commands 驱动、开关都走 React 渲染：统一轮询，别睡固定时长。
      const waitPanel = async predicate => {
        const deadline = Date.now() + 8000;
        let last;
        while (Date.now() < deadline) {
          last = await panel();
          if (predicate(last)) return last;
          await sleep(150);
        }
        return last;
      };
      const describe = rows => (rows || []).map(row => `${row.name} — ${row.desc} · ${row.plugin}`).join(' / ') || '没有条目';

      // ① 输入 `/` → 面板出现，且含播种的 /greet（说明 / / 插件 id 三段都渲染出来了）。
      await type('/');
      const opened = await waitPanel(snapshot => !!snapshot && snapshot.rows.length > 0);
      add('输入 / 后 .composer-commands 出现且列出 /greet（名称 — 说明 · 插件 id）',
        !!opened && opened.role === 'listbox' && opened.label === '插件指令'
        && opened.rows.some(row => row.name === '/greet' && row.plugin === 'cmddemo'),
        opened
          ? `role=${opened.role || '缺失'} · aria-label=${opened.label || '缺失'} · ${opened.rows.length} 项：${describe(opened.rows)}`
          : '8 秒内没有 .composer-commands 面板');

      // ② `/gr` 只剩前缀匹配项；再输入一定不命中的 `/zz`，面板必须自己消失（证明真在按前缀过滤）。
      await type('/gr');
      const filtered = await waitPanel(snapshot => !!snapshot && snapshot.rows.length > 0
        && snapshot.rows.every(row => row.name.startsWith('/gr')));
      const matched = (filtered?.rows ?? []).map(row => row.name);
      await type('/zz');
      const noMatch = await waitPanel(snapshot => !snapshot);
      add('输入 /gr 后只剩匹配项（改输入 /zz 无命中则面板消失）',
        matched.length > 0 && matched.every(name => name.startsWith('/gr')) && !noMatch,
        `/gr → ${matched.length} 项：${matched.join(' / ') || '（空）'}；/zz → ${noMatch ? '面板还在' : '面板消失'}`
        + `（面板每项都以 /gr 开头：${matched.length > 0 && matched.every(name => name.startsWith('/gr')) ? '是' : '否'}）`);

      // ③ Escape 只关面板：焦点与输入内容都保留，也不该落下「已停止」之类的停止痕迹。
      await type('/gr');
      const beforeEscape = await waitPanel(snapshot => !!snapshot && snapshot.rows.length > 0);
      const wired = await composer();
      // 真键盘事件：面板的 Escape 分支挂在 textarea 的 onKeyDown 上，焦点不在输入框里就走另一条分支。
      await cdp.send('Input.dispatchKeyEvent', {
        type: 'rawKeyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27,
      });
      await cdp.send('Input.dispatchKeyEvent', {
        type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27,
      });
      const afterEscape = await waitPanel(snapshot => !snapshot);
      const kept = await composer();
      const body = (await evaluate(cdp, "(document.body.innerText || '').replace(/\\s+/g, ' ')")) || '';
      const sideEffects = ['已停止', '已请求停止', '正在等待确认'].filter(word => body.includes(word));
      add('Escape 关掉面板、输入框保留 /gr 且没有停止类副作用',
        !!beforeEscape && wired?.focused === true && !afterEscape && kept?.value === '/gr' && kept?.focused === true
        && sideEffects.length === 0,
        `面板 ${beforeEscape ? '开着' : '没开'} → ${afterEscape ? '还开着' : '已关闭'}`
        + ` · Escape 前焦点${wired?.focused ? '在输入框' : '不在输入框'} · 之后输入框=${JSON.stringify(kept?.value ?? '')}`
        + ` · 停止类文案：${sideEffects.length ? sideEffects.join(' / ') : '无'}`);

      // ④ 点条目（onMouseDown，不是 click）→ 输入框变成 `/greet `，末尾留一个空格。
      await type('/gr');
      await waitPanel(snapshot => !!snapshot && snapshot.rows.length > 0);
      const spot = await evaluate(cdp, `(() => {
        const row = [...document.querySelectorAll('.composer-command')]
          .find(node => (node.querySelector('.composer-command-name')?.textContent || '').trim() === '/greet');
        if (!row) return null;
        const rect = row.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return {
          x, y,
          hit: hit ? String(hit.className || hit.tagName) : '',
          inside: !!hit && (hit === row || row.contains(hit)),
        };
      })()`);
      let route = '没有可点的 /greet 条目';
      let applied = null;
      if (spot) {
        if (spot.inside) {
          // CDP 真实鼠标：命中点就是条目本身，测的是用户真的点得到。
          await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: spot.x, y: spot.y });
          await cdp.send('Input.dispatchMouseEvent', {
            type: 'mousePressed', x: spot.x, y: spot.y, button: 'left', buttons: 1, clickCount: 1,
          });
          await cdp.send('Input.dispatchMouseEvent', {
            type: 'mouseReleased', x: spot.x, y: spot.y, button: 'left', buttons: 0, clickCount: 1,
          });
          route = `CDP 真实鼠标 (${spot.x},${spot.y})，命中 ${spot.hit}`;
        } else {
          // 被浮层挡住时退化成直接派发 mousedown：事件语义相同，只是不再证明命中目标。
          await evaluate(cdp, `(() => {
            const row = [...document.querySelectorAll('.composer-command')]
              .find(node => (node.querySelector('.composer-command-name')?.textContent || '').trim() === '/greet');
            if (!row) return false;
            row.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0 }));
            return true;
          })()`);
          route = `合成 mousedown（(${spot.x},${spot.y}) 命中 ${spot.hit || '未知元素'}，不是条目）`;
        }
        const deadline = Date.now() + 4000;
        while (Date.now() < deadline) {
          const state = await composer();
          if (state?.value === '/greet ') { applied = state; break; }
          await sleep(100);
        }
        applied ??= await composer();
      }
      const afterClickPanel = await panel();
      add('点 /greet 条目把输入框填成 "/greet "（末尾一个空格）',
        !!spot && applied?.value === '/greet ' && !afterClickPanel,
        `点击路径：${route} · 输入框=${JSON.stringify(applied?.value ?? '')}`
        + ` · 面板${afterClickPanel ? '还开着' : '已关闭'}`);

      // ⑤ 补齐 `/greet 世界` 后回车发送：助手气泡里是 hello_greet 的真实返回（问候文案）。
      const typed = await type('/greet 世界');
      const panelBeforeSend = await panel();
      await cdp.send('Input.dispatchKeyEvent', {
        type: 'keyDown', key: 'Enter', code: 'Enter', text: '\r', unmodifiedText: '\r',
        windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13,
      });
      await cdp.send('Input.dispatchKeyEvent', {
        type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13,
      });
      const waitReply = async () => {
        const deadline = Date.now() + 15000;
        let last;
        while (Date.now() < deadline) {
          last = await evaluate(cdp, `(() => {
            const stack = document.querySelector('.message-stack');
            return {
              streaming: !!document.querySelector('[aria-label="正在生成"]'),
              alerts: [...document.querySelectorAll('[role=alert], .message-error')].map(node => (node.textContent || '').trim()),
              messages: [...(stack ? stack.querySelectorAll('.message') : [])].map(node => ({
                role: node.classList.contains('message-assistant') ? 'assistant'
                  : node.classList.contains('message-user') ? 'user' : 'other',
                // 只取正文（助手是 .assistant-content 里的 .markdown，用户是 .user-bubble）：
                // 气泡头「Lumen 23:51 m00002 Trace」那行界面装饰不算助手说的话。
                text: (((node.classList.contains('message-assistant')
                  ? node.querySelector('.assistant-content .markdown')
                  : node.querySelector('.user-bubble')) || node).innerText || '').replace(/\\s+/g, ' ').trim(),
              })),
            };
          })()`);
          const reply = (last?.messages ?? []).find(message => message.role === 'assistant');
          if (reply && reply.text.includes('你好，世界！') && !last.streaming) return last;
          await sleep(200);
        }
        return last;
      };
      const reply = await waitReply();
      const said = (reply?.messages ?? []).find(message => message.role === 'user');
      const answer = (reply?.messages ?? []).find(message => message.role === 'assistant');
      add('发送 /greet 世界 后助手气泡出现 hello_greet 的真实返回（你好，世界！）',
        typed === '/greet 世界' && !panelBeforeSend && !!said && !!answer
        && said.text.includes('/greet 世界') && answer.text.includes('你好，世界！')
        && (reply?.messages ?? []).length === 2 && (reply?.alerts ?? []).length === 0,
        `输入框=${JSON.stringify(typed)} · 面板${panelBeforeSend ? '还开着' : '已关闭'}`
        + ` · 消息 ${(reply?.messages ?? []).length} 条（${(reply?.messages ?? []).map(message => message.role).join(' / ') || '无'}）`
        + ` · 助手正文=${JSON.stringify((answer?.text ?? '').slice(0, 160))}`);

      // ⑥ 这一轮没走模型：会话 stats 里只有一条 0 token 的用量记录（plugin-command）。
      if (!sessionId) {
        add('这一轮没走模型：会话 stats 的 promptTokens=0 且 requests ≥ 1', false,
          '没有 --cmd-session（scripts/e2e-web.sh 播种的空会话 id），拿不到干净会话的 stats');
        return checks;
      }
      let stats = null;
      let statsError = '';
      try {
        const response = await fetch(`${keys.base}/api/sessions/${encodeURIComponent(sessionId)}/stats`);
        stats = await response.json();
        if (!response.ok) statsError = `HTTP ${response.status} ${JSON.stringify(stats).slice(0, 120)}`;
      } catch (error) { statsError = error.message; }
      add('这一轮没走模型：会话 stats 的 promptTokens=0 且 requests ≥ 1',
        !!stats && !statsError && stats.promptTokens === 0 && stats.completionTokens === 0
        && Number(stats.requests) >= 1,
        statsError
          ? `GET /api/sessions/${sessionId}/stats 失败：${statsError}`
          : `GET /api/sessions/${sessionId}/stats → promptTokens=${stats?.promptTokens}`
            + ` completionTokens=${stats?.completionTokens} requests=${stats?.requests}`);

      return checks;
    },
  },
  {
    key: 'skills',
    path: '/skills',
    title: '技能页',
    expression: `(async () => {
      const text = document.body.innerText.replace(/\\s+/g, ' ');
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const textarea = document.querySelector('textarea');
      const save = [...document.querySelectorAll('button')].find(button => (button.textContent || '').includes('保存'));
      add('正文含「技能」', text.includes('技能'));
      add('列出已播种技能 e2e-demo', text.includes('e2e-demo'));
      add('.skills-layout 存在', !!document.querySelector('.skills-layout'));
      add('编辑器 textarea 含「E2E 步骤」', textarea && textarea.value.includes('E2E 步骤'),
        textarea ? '' : '没有找到 textarea');
      add('保存按钮初始 disabled', save ? save.disabled === true : false,
        save ? \`disabled=\${save.disabled}\` : '没有找到保存按钮');

      // 「描述太短」提示（0.83.0）：判据在后端（description trim 后 < 12 字符），所以真值只从
      // GET /api/skills 的 thinDescription 取，DOM 里数条数。旧后端还没有这个字段时，下面每条都
      // 按「没有短描述技能」退化：期望 0 个元素——一样是断言，不是跳过。
      let skillBody = null;
      try {
        const response = await fetch('/api/skills');
        skillBody = response.ok ? await response.json() : null;
      } catch { skillBody = null; }
      add('GET /api/skills 可在页面里读到（thinDescription 的真值来源）', !!skillBody,
        skillBody ? '' : '请求失败或非 2xx');
      const apiItems = skillBody && Array.isArray(skillBody.items) ? skillBody.items : [];
      const thinNames = apiItems.filter(item => item && item.thinDescription === true).map(item => item.name);
      const thinNodes = [...document.querySelectorAll('[data-skill-thin]')];
      const domThin = thinNodes.map(node => node.getAttribute('data-skill-thin') || '');
      const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
      const rowNames = [...document.querySelectorAll('.skills-item:not(.is-ghost)')]
        .map(row => clean(row.querySelector('.skills-item-head b')));
      add('提示条数 = API 里 thinDescription===true 的条数', domThin.length === thinNames.length,
        'dom=' + domThin.length + ' · api=' + thinNames.length
        + (thinNames.length ? '（' + thinNames.join(' | ') + '）' : ''));
      add('提示与短描述技能名一一对应',
        domThin.length === thinNames.length && domThin.every(name => thinNames.includes(name)),
        'dom=' + (domThin.join(' | ') || '无') + ' · api=' + (thinNames.join(' | ') || '无'));
      add('每条提示都落在同名的清单行里（同一行不重复）',
        domThin.every(name => rowNames.filter(row => row === name).length === 1),
        domThin.map(name => name + '×' + rowNames.filter(row => row === name).length).join(' · ') || '（没有提示）');
      add('提示文案固定为「描述太短，模型难判断何时该用」',
        thinNodes.every(node => clean(node) === '描述太短，模型难判断何时该用'),
        thinNodes.map(clean).join(' | ') || '（没有提示）');
      add('没有短描述技能时提示元素数为 0（后端未落地时安全退化）',
        thinNames.length > 0 || thinNodes.length === 0,
        'dom=' + thinNodes.length + ' · api=' + thinNames.length);
      return { checks };
    })()`,
  },
  {
    // 0.88.0：编辑器描述字数（实时计数 + 保存前的「偏短 / 空」提示）。
    //
    // 为什么单独开一组、而不是塞进上面的 `skills` 组：那组是「首屏快照」——假设右栏停在被播种的
    // 已有技能上，改一处就会牵动它的 8 条断言；而计数必须真的打字才能验证（受控输入只吃
    // `Input.insertText`，`expression` 里没有 CDP），交互只能放 `after`。单独一组还能用
    // `--only skills-editor-desc` 单独跑，改字数显示时不必等整趟四十多组。
    //
    // 这组全程待在「新建技能」草稿态：计数是纯前端草稿状态，不落盘（没有 PUT /api/skills），
    // 所以不需要播种；收尾只防御性删掉一个「万一上一趟被打断留下」的同名技能，并回读清单确认
    // 没有 `e2e-desc-*` 残留。末尾把描述改回 5 个汉字，让本组截图（1440×1000）正好是
    // 「输入 5 字」这个状态。
    key: 'skills-editor-desc',
    path: '/skills',
    title: '技能编辑器 · 描述字数（实时计数 / 偏短 / 空）',
    timeout: 25000,
    before: async ({ base }) => {
      // 上一趟若在「保存」之后被打断，可能留下这个测试名：先清掉，收尾断言才不会被历史数据打红。
      try { await fetch(`${base}/api/skills/e2e-desc-editor`, { method: 'DELETE' }); } catch { /* 本来就没有 */ }
      return { base, ok: true };
    },
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail === undefined ? '' : String(detail) });
      const input = document.querySelector('[data-skill-desc-input]');
      const counts = [...document.querySelectorAll('[data-skill-desc-count]')];
      const node = counts[0];
      const countText = node ? (node.textContent || '').replace(/\\s+/g, ' ').trim() : '';
      const chars = input ? Array.from(input.value).length : -1;
      const warn = document.querySelector('[data-skill-desc-warn]');
      add('编辑器里有描述输入框 [data-skill-desc-input]', !!input);
      // 首屏自动选中了播种技能（e2e-demo），右栏就是编辑态：计数该在，且全页只有这一处。
      add('编辑态只有一个描述计数（列表行 / 只读浮层都没有）', counts.length === 1, counts.length + ' 个');
      add('计数紧跟在描述输入框之后', !!input && !!node
        && !!(input.compareDocumentPosition(node) & Node.DOCUMENT_POSITION_FOLLOWING));
      add('计数长在编辑器里，不在清单行里', !!node && !!node.closest('.skills-editor')
        && !document.querySelector('.skills-items [data-skill-desc-count]'));
      add('文案是「N / 12 字 · 再写 M 个字…」（N = 输入框的码点数）',
        !!node && countText.startsWith(chars + ' / 12 字 · 再写 '), '文案=' + countText + ' · 码点=' + chars);
      add('首屏那条描述不够 12 字：data-skill-desc-thin="true" 且带「模型就更容易判断」',
        !!node && node.getAttribute('data-skill-desc-thin') === 'true'
        && countText.includes('模型就更容易判断何时该用'), node ? node.getAttribute('data-skill-desc-thin') : '缺节点');
      add('保存按钮旁有「描述偏短」提示，且就在 .skills-actions 里',
        !!warn && (warn.textContent || '').includes('描述偏短，保存后模型仍难判断')
        && !!warn.closest('.skills-actions'));
      return { checks };
    })()`,
    after: async ({ cdp, seed }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail === undefined || detail === null ? '' : String(detail) });
      const base = (seed && seed.base) || '';

      // 计数是 React 状态派生出来的：打字后要等它跟上，别在两次 render 之间读 DOM。
      const snapshot = () => evaluate(cdp, `(() => {
        const input = document.querySelector('[data-skill-desc-input]');
        const count = document.querySelector('[data-skill-desc-count]');
        const warn = document.querySelector('[data-skill-desc-warn]');
        const heading = document.querySelector('.skills-editor h2');
        return {
          heading: heading ? (heading.textContent || '').trim() : '',
          value: input ? input.value : null,
          chars: input ? Array.from(input.value).length : -1,
          units: input ? input.value.length : -1,
          count: count ? (count.textContent || '').replace(/\\s+/g, ' ').trim() : '',
          thin: count ? count.getAttribute('data-skill-desc-thin') : null,
          warn: warn ? (warn.textContent || '').replace(/\\s+/g, ' ').trim() : '',
          warnKind: warn ? warn.getAttribute('data-skill-desc-warn-kind') : null,
          warns: document.querySelectorAll('[data-skill-desc-warn]').length,
        };
      })()`);
      const waitCount = async (predicate, timeout = 7000) => {
        const deadline = Date.now() + timeout;
        let snap = await snapshot();
        while (Date.now() < deadline && !predicate(snap)) { await sleep(120); snap = await snapshot(); }
        return snap;
      };
      // 像用户一样改描述框：聚焦 → 全选 → 退格 → 插入文本（受控组件不吃直接写 value）。
      const pressKey = async (key, code, virtualKeyCode) => {
        const payload = { key, code, windowsVirtualKeyCode: virtualKeyCode, nativeVirtualKeyCode: virtualKeyCode };
        await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', ...payload });
        await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', ...payload });
      };
      const typeDesc = async text => {
        const focused = await evaluate(cdp, `(() => {
          const input = document.querySelector('[data-skill-desc-input]');
          if (!input) return false;
          input.focus();
          input.select();
          return document.activeElement === input;
        })()`);
        if (!focused) return false;
        await pressKey('Backspace', 'Backspace', 8);
        if (text) await cdp.send('Input.insertText', { text });
        return true;
      };

      const spot = await clickWithScript(cdp, `
        const button = [...document.querySelectorAll('button')].find(node => (node.textContent || '').includes('新建技能'));
        if (!button) return { missing: '找不到「新建技能」按钮' };
        button.scrollIntoView({ block: 'center' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      add('点「新建技能」进入草稿态', spot.ok, spot.ok ? '' : spot.detail);
      if (!spot.ok) return checks;

      const blank = await waitCount(snap => snap.heading === '新建技能' && snap.value === '');
      add('新建态：标题是「新建技能」、描述框为空', blank.heading === '新建技能' && blank.value === '',
        'heading=' + blank.heading + ' · value=' + JSON.stringify(blank.value));
      add('空描述：计数显示「0 / 12 字」', blank.count.startsWith('0 / 12 字'), blank.count);
      add('空描述：data-skill-desc-thin="true"', blank.thin === 'true', blank.thin);
      add('空描述：保存旁提示是「描述不能为空」', blank.warn === '描述不能为空' && blank.warnKind === 'empty' && blank.warns === 1,
        blank.warn + ' · kind=' + blank.warnKind + ' · ' + blank.warns + ' 处');

      add('描述框可以聚焦并输入', await typeDesc('一二三四五'));
      const five = await waitCount(snap => snap.chars === 5);
      add('输入 5 个汉字：计数含「5 / 12 字」', five.count.includes('5 / 12 字'), five.count);
      add('输入 5 个汉字：data-skill-desc-thin="true"', five.thin === 'true', five.thin);
      add('输入 5 个汉字：警告是「描述偏短，保存后模型仍难判断」（只有一处）',
        five.warn === '描述偏短，保存后模型仍难判断' && five.warnKind === 'thin' && five.warns === 1,
        five.warn + ' · ' + five.warns + ' 处');
      add('输入 5 个汉字：仍写着「再写 7 个字」（12 - 5）', five.count.includes('再写 7 个字'), five.count);

      // 码点口径：3 个 emoji 在 UTF-16 里是 6 个 code unit，界面上必须是 3 字。
      await typeDesc('😀😀😀');
      const emoji = await waitCount(snap => snap.chars === 3 && snap.units === 6);
      add('按码点数：3 个 emoji =「3 / 12 字」（value.length 会是 6）',
        emoji.chars === 3 && emoji.units === 6 && emoji.count.includes('3 / 12 字'),
        '码点=' + emoji.chars + ' · value.length=' + emoji.units + ' · ' + emoji.count);

      await typeDesc('一二三四五六七八九十一二三');
      const thirteen = await waitCount(snap => snap.chars === 13);
      add('输入 13 个汉字：文案变成「13 字」', thirteen.count === '13 字', thirteen.count);
      add('输入 13 个汉字：data-skill-desc-thin="false"', thirteen.thin === 'false', thirteen.thin);
      add('输入 13 个汉字：警告消失', thirteen.warns === 0 && thirteen.warn === '', thirteen.warns + ' 处 · ' + JSON.stringify(thirteen.warn));

      await typeDesc('');
      const cleared = await waitCount(snap => snap.chars === 0);
      add('清空：计数回到「0 / 12 字」', cleared.count.startsWith('0 / 12 字'), cleared.count);
      add('清空：警告回到「描述不能为空」', cleared.warn === '描述不能为空' && cleared.warnKind === 'empty', cleared.warn);

      await typeDesc('一二三四五六七八九十一');
      const eleven = await waitCount(snap => snap.chars === 11);
      add('11 个汉字（正好差 1）：仍是 thin', eleven.thin === 'true', eleven.thin);
      add('11 个汉字：计数含「11 / 12 字 · 再写 1 个字」', eleven.count.includes('11 / 12 字 · 再写 1 个字'), eleven.count);

      // 不对称口径的护栏：显示不 trim（尾随空格照样进数字），判定 trim（空格不凑字数）。
      await typeDesc('一二三四五六七八九十一 ');
      const spaced = await waitCount(snap => snap.chars === 12);
      add('11 字 + 1 个尾随空格：数字走到「12 / 12 字」，但仍 thin、警告还在',
        spaced.count.includes('12 / 12 字') && spaced.thin === 'true' && spaced.warn !== '',
        spaced.count + ' · thin=' + spaced.thin + ' · 警告=' + JSON.stringify(spaced.warn));

      // 回到 5 个汉字收尾：本组截图（1440×1000）就是「输入 5 字」的状态。
      await typeDesc('一二三四五');
      const back = await waitCount(snap => snap.chars === 5);
      add('改回 5 个汉字：计数与警告都回到 5 字那一档',
        back.count.includes('5 / 12 字') && back.thin === 'true' && back.warn.startsWith('描述偏短'),
        back.count + ' · thin=' + back.thin);

      // ≤720px：计数与「偏短」警告都只许折行，不许横向溢出（`.skill-desc-warn` 独占一行）。
      // 视口压到 700 再量 scrollWidth，比看截图靠谱；量完恢复 1440×1000，让本组截图仍是默认版式。
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 700, height: 1000, deviceScaleFactor: 1, mobile: false });
      await sleep(400);
      const narrow = await evaluate(cdp, `(() => {
        const node = document.querySelector('[data-skill-desc-count]');
        const warn = document.querySelector('[data-skill-desc-warn]');
        const field = node ? node.closest('.skills-field') : null;
        const actions = warn ? warn.closest('.skills-actions') : null;
        return {
          count: node ? { overflow: node.scrollWidth - node.clientWidth, lines: Math.round(node.getBoundingClientRect().height) } : null,
          warn: warn ? { overflow: warn.scrollWidth - warn.clientWidth, width: Math.round(warn.getBoundingClientRect().width) } : null,
          field: field ? field.scrollWidth - field.clientWidth : -1,
          actions: actions ? actions.scrollWidth - actions.clientWidth : -1,
          actionsWidth: actions ? Math.round(actions.clientWidth) : -1,
          page: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          text: node ? (node.textContent || '').trim() : '',
        };
      })()`);
      add('≤720px：计数 / 警告 / 字段都不横向溢出，页面也不出横向滚动条',
        !!narrow.count && narrow.count.overflow <= 0 && !!narrow.warn && narrow.warn.overflow <= 0
        && narrow.field <= 0 && narrow.actions <= 0 && narrow.page <= 0,
        JSON.stringify(narrow));
      add('≤720px：警告独占一行（宽度铺满操作栏，不和按钮挤）',
        !!narrow.warn && narrow.actionsWidth > 0 && Math.abs(narrow.warn.width - narrow.actionsWidth) <= 2,
        JSON.stringify({ warnWidth: narrow.warn && narrow.warn.width, actionsWidth: narrow.actionsWidth }));
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 1000, deviceScaleFactor: 1, mobile: false });
      await sleep(300);
      const restored = await waitCount(snap => snap.chars === 5 && snap.thin === 'true');
      add('恢复 1440×1000 后计数仍是「5 / 12 字」（截图即此状态）', restored.count.includes('5 / 12 字'), restored.count);

      // 这组没有保存任何东西（纯草稿态 UI）：只防御性清掉同名残留并回读清单。
      try { await fetch(`${base}/api/skills/e2e-desc-editor`, { method: 'DELETE' }); } catch { /* 本来就没有 */ }
      try {
        const list = await (await fetch(`${base}/api/skills`)).json();
        const stray = (list.items || []).map(item => item.name).filter(name => String(name).startsWith('e2e-desc-'));
        add('收尾：技能清单里没有 e2e-desc-* 残留', stray.length === 0, stray.join(' / ') || '（无）');
      } catch (error) {
        add('收尾：技能清单里没有 e2e-desc-* 残留', false, String(error));
      }
      return checks;
    },
  },
  {
    // 候选技能：模型提、人裁决。播种两件事——一条同名技能（逼出 409 覆盖确认）和两条候选
    // （一条采纳、一条丢弃），跑完在 after 里把技能和残留候选都清掉。
    key: 'skills-drafts',
    path: '/skills',
    // 这条组会故意点一次「采纳」撞 409（验证「要用草稿覆盖它吗？」），
    // 浏览器把这记成 network error，属于断言的一部分。
    allowErrors: ['status of 409'],
    title: '技能页 · 候选技能',
    before: seedDrafts,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail === undefined ? '' : String(detail) });
      const panel = document.querySelector('[data-skill-drafts]');
      const text = (panel ? panel.innerText : '').replace(/\\s+/g, ' ');
      const rows = [...document.querySelectorAll('[data-draft-name]')];
      const seeded = rows.filter(row => (row.getAttribute('data-draft-name') || '').startsWith('e2e-draft-'));
      const badge = document.querySelector('[data-draft-count]');
      const badgeCount = badge ? Number(badge.getAttribute('data-draft-count')) : NaN;
      const labels = ['查看', '采纳', '丢弃'];
      add('候选技能面板可见', !!panel);
      add('标题与说明齐全', text.includes('候选技能') && text.includes('模型沉淀的草稿，采纳后才进入技能清单'), text.slice(0, 70));
      add('播种的候选行可见', seeded.length >= 2, seeded.length + ' 行');
      add('每行都有查看/采纳/丢弃', seeded.length > 0 && seeded.every(row => labels.every(label => [...row.querySelectorAll('button')].some(button => (button.textContent || '').includes(label)))));
      add('数量徽标 ≥ 2', Number.isFinite(badgeCount) && badgeCount >= 2, badge ? 'data-draft-count=' + badgeCount : '没有徽标');
      add('查看浮层默认关闭', !document.querySelector('[data-draft-view]'));

      // 沉睡分档：四个 chip 的计数全部来自页头那一次全量拉取（切换只在前端过滤，不再打接口）。
      const chips = [...document.querySelectorAll('[data-draft-bucket]')];
      const chipOf = key => chips.find(chip => chip.getAttribute('data-draft-bucket') === key);
      const chipCount = key => {
        const node = chipOf(key) ? chipOf(key).querySelector('[data-draft-bucket-count]') : null;
        return node ? Number(String(node.textContent || '').replace(/[^0-9]/g, '')) : NaN;
      };
      const buckets = ['all', 'fresh', 'stale', 'sleeping'];
      const counts = Object.fromEntries(buckets.map(key => [key, chipCount(key)]));
      add('四个分档 chip 都在', buckets.every(key => !!chipOf(key)), chips.map(chip => chip.getAttribute('data-draft-bucket')).join(' / '));
      add('chip 文案是全部/新鲜/陈旧/沉睡',
        buckets.every(key => !!chipOf(key) && (chipOf(key).textContent || '').includes({ all: '全部', fresh: '新鲜', stale: '陈旧', sleeping: '沉睡' }[key])),
        chips.map(chip => (chip.textContent || '').trim()).join(' / '));
      add('三档计数之和 = 全部', Number.isFinite(counts.all) && counts.fresh + counts.stale + counts.sleeping === counts.all,
        '新鲜 ' + counts.fresh + ' + 陈旧 ' + counts.stale + ' + 沉睡 ' + counts.sleeping + ' / 全部 ' + counts.all);
      add('全部计数与徽标一致', Number.isFinite(counts.all) && counts.all === badgeCount, counts.all + ' / 徽标 ' + badgeCount);
      add('每行都写着「N 天没动」', seeded.length > 0 && seeded.every(row => {
        const age = row.querySelector('[data-draft-age]');
        return !!age && /^\\d+ 天没动$/.test(String(age.textContent || '').trim());
      }), seeded.map(row => { const age = row.querySelector('[data-draft-age]'); return age ? age.textContent.trim() : '（没有年龄）'; }).join(' / '));
      const purge = document.querySelector('[data-drafts-purge="30"]');
      add('卡底有「清理 30 天没动的候选」', !!purge && (purge.textContent || '').includes('清理 30 天没动的候选'),
        purge ? (purge.textContent || '').trim() : '没有 [data-drafts-purge="30"]');
      const list = panel ? panel.querySelector('.skill-drafts-list') : null;
      const foot = purge ? purge.closest('.skill-drafts-foot') : null;
      add('清理按钮在列表之后的卡底', !!foot && (!list || !!(list.compareDocumentPosition(foot) & Node.DOCUMENT_POSITION_FOLLOWING)),
        foot ? 'foot 在列表之后' : '按钮不在 .skill-drafts-foot 里');
      return { checks };
    })()`,
    after: async ({ cdp, seed }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail === undefined ? '' : String(detail) });
      const keep = (seed && seed.keep) || '';
      const drop = (seed && seed.drop) || '';
      const base = (seed && seed.base) || '';
      add('候选技能播种成功', !!(seed && seed.ok), (seed && seed.detail) || `${keep} / ${drop}`);
      if (!seed || !seed.ok || !keep || !drop) return checks;

      const waitFor = async (expression, timeout = 8000) => {
        const deadline = Date.now() + timeout;
        while (Date.now() < deadline) {
          if ((await evaluate(cdp, expression)) === true) return true;
          await sleep(150);
        }
        return false;
      };
      const selector = (value) => {
        const quoted = JSON.stringify(value);
        return `const button = document.querySelector(${quoted});
          if (!button) return { missing: '找不到 ' + ${quoted} + '（可能已经被点掉或列表还没刷完）' };
          button.scrollIntoView({ block: 'center' });
          const rect = button.getBoundingClientRect();
          const x = Math.round(rect.x + rect.width / 2);
          const y = Math.round(rect.y + rect.height / 2);
          const hit = document.elementFromPoint(x, y);
          const inside = !!hit && (hit === button || button.contains(hit));
          return { x, y, inside, hit: hit ? (hit.tagName + ' ' + (hit.className || '')) : '' };`;
      };
      const clickAt = async (target, label) => {
        const spot = await clickWithScript(cdp, selector(target));
        add(label, spot.ok, spot.ok ? '' : spot.detail);
        return spot.ok;
      };
      const badgeCount = async () => evaluate(cdp, `(() => { const node = document.querySelector('[data-draft-count]'); return node ? Number(node.getAttribute('data-draft-count')) : -1; })()`);
      const toastText = async () => evaluate(cdp, `(() => { const node = document.querySelector('.skills-toast'); return node ? node.innerText.replace(/\\\\s+/g, ' ') : ''; })()`);

      // 1) 查看：开浮层 → 读到 Markdown 原文 → 关掉。
      await clickAt(`[data-draft-open="${keep}"]`, '点「查看」');
      const shown = await waitFor(`(() => { const node = document.querySelector('[data-draft-view] .skill-drafts-source'); return !!node && node.textContent.includes('E2E-DRAFT-MARKER-A'); })()`);
      add('浮层展示草稿原文', shown, shown ? '' : '浮层里没有 E2E-DRAFT-MARKER-A');
      await clickAt('[data-draft-view-close]', '点「关闭」');
      add('关闭后浮层消失', await waitFor(`(() => !document.querySelector('[data-draft-view]'))()`));

      // 2) 采纳：同名技能已存在 → 409 → 覆盖确认 → 候选消失 + 落成真技能。
      await clickAt(`[data-draft-promote="${keep}"]`, '点「采纳」');
      const asked = await waitFor(`(() => !!document.querySelector('[data-draft-overwrite]'))()`);
      add('同名技能存在时弹覆盖确认', asked);
      const askedText = asked ? await evaluate(cdp, `(() => { const node = document.querySelector('[data-draft-overwrite]'); const modal = node ? node.closest('.modal') : null; return modal ? modal.innerText.replace(/\\\\s+/g, ' ') : ''; })()`) : '';
      add('覆盖确认文案', typeof askedText === 'string' && askedText.includes('技能已存在，要用草稿覆盖它吗？'), askedText);
      if (asked) await clickAt('[data-draft-overwrite]', '点「覆盖采纳」');
      add('采纳后候选行消失', await waitFor(`(() => !document.querySelector('[data-draft-name="${keep}"]'))()`));
      const toast = await toastText();
      add('采纳 toast 出现', typeof toast === 'string' && toast.includes('已采纳为技能 ' + keep), toast);
      try {
        const list = await (await fetch(`${base}/api/skills`)).json();
        const hit = (list.items || []).some(item => item.name === keep);
        add('GET /api/skills 出现该技能', hit, hit ? keep : '技能清单里没有 ' + keep);
        const detail = await (await fetch(`${base}/api/skills/${encodeURIComponent(keep)}`)).json();
        const overwritten = typeof detail.body === 'string' && detail.body.includes('E2E-DRAFT-MARKER-A');
        add('技能正文被草稿覆盖', overwritten, overwritten ? '' : '正文里没有 E2E-DRAFT-MARKER-A');
      } catch (error) {
        add('GET /api/skills 出现该技能', false, String(error));
      }
      // 采纳换的是同一个技能的正文：编辑器必须跟着刷新。否则人看见的还是旧基线，
      // 下一次保存就把草稿内容覆盖回去——这条断言就是防这个回归的。
      const pane = await evaluate(cdp, `(() => { const node = document.querySelector('.skills-main textarea'); return node ? node.value : ''; })()`);
      add('编辑器正文已刷新为草稿内容', typeof pane === 'string' && pane.includes('E2E-DRAFT-MARKER-A'), String(pane).slice(0, 60));

      // 3) 丢弃：二次确认 → 候选少一条。
      const before = await badgeCount();
      await clickAt(`[data-draft-discard="${drop}"]`, '点「丢弃」');
      const confirmShown = await waitFor(`(() => !!document.querySelector('[data-draft-discard-confirm]'))()`);
      add('丢弃弹出二次确认', confirmShown);
      if (confirmShown) await clickAt('[data-draft-discard-confirm]', '点「确认丢弃」');
      add('丢弃后候选行消失', await waitFor(`(() => !document.querySelector('[data-draft-name="${drop}"]'))()`));
      const after = await badgeCount();
      add('数量徽标减一', Number.isFinite(before) && Number.isFinite(after) && after === before - 1, before + ' → ' + after);
      try {
        const drafts = await (await fetch(`${base}/api/skills/drafts`)).json();
        const names = (drafts.items || []).map(item => item.name);
        add('丢弃后不在候选列表里', !names.includes(drop), names.length + ' 条候选');
      } catch (error) {
        add('丢弃后不在候选列表里', false, String(error));
      }

      // 4) 分档筛选：计数来自页头那一次全量拉取，点 chip 只是前端过滤，不会重新发请求。
      //    这里只验证「看得见的行 == 那一档的计数」，批量清理留给 skills-drafts-aging 组。
      const snapshot = async () => evaluate(cdp, `(() => {
        const rows = [...document.querySelectorAll('[data-draft-name]')];
        const chip = document.querySelector('[data-draft-bucket-count="sleeping"]');
        const empty = document.querySelector('[data-drafts-empty]');
        return {
          rows: rows.length,
          names: rows.map(row => row.getAttribute('data-draft-name')),
          buckets: rows.map(row => row.getAttribute('data-draft-bucket-of')),
          marked: rows.filter(row => { const mark = row.querySelector('.skill-draft-sleeping'); return !!mark && mark.textContent.includes('沉睡'); }).length,
          want: chip ? Number(chip.textContent.replace(/[^0-9]/g, '')) : -1,
          total: (() => { const node = document.querySelector('[data-draft-bucket-count="all"]'); return node ? Number(node.textContent.replace(/[^0-9]/g, '')) : -1; })(),
          empty: empty ? empty.getAttribute('data-drafts-empty') + '|' + empty.textContent.split(/\\s+/).join(' ') : '',
        };
      })()`);
      await clickAt('[data-draft-bucket="sleeping"]', '点「沉睡」分档');
      const sleeping = await snapshot();
      add('点「沉睡」后行数 = 沉睡档计数', sleeping.rows === sleeping.want, sleeping.rows + ' 行 / chip ' + sleeping.want);
      add('筛选后每行都属于沉睡档', sleeping.buckets.every(bucket => bucket === 'sleeping'), sleeping.buckets.join(' / ') || '（没有行）');
      add('沉睡行带「沉睡」文字标记', sleeping.rows === sleeping.marked, sleeping.marked + ' / ' + sleeping.rows + ' 行带标记');
      // 两种空态不能混：整块没有候选说「还没有候选技能」，分档为空必须说「这一档没有」。
      const emptyOk = sleeping.rows > 0
        ? sleeping.empty === ''
        : sleeping.total === 0
          ? sleeping.empty.startsWith('all|') && sleeping.empty.includes('还没有候选技能')
          : sleeping.empty.startsWith('sleeping|') && sleeping.empty.includes('这一档没有候选');
      add('空态文案与档位一致', emptyOk, sleeping.empty + '（全部 ' + sleeping.total + '）');
      await clickAt('[data-draft-bucket="all"]', '点「全部」分档');
      const back = await snapshot();
      add('切回「全部」后行数恢复', back.rows >= sleeping.rows, sleeping.rows + ' → ' + back.rows + ' 行');
      add('「全部」覆盖筛选里的每一行', sleeping.names.every(name => back.names.includes(name)), back.names.join(' / '));

      await cleanDrafts(base, keep, drop);
      return checks;
    },
  },
  {
    // 沉睡分档与批量清理：HTTP 建不出「40 天没动的候选」，所以 before 里建完直接改
    // skill-drafts/<name>.md 的 `updated-at:` 行（后端以它为准，见 crates/lumen-store/src/skills.rs:897）。
    // 桌面视口即可：窄屏的版式（chip 换行、按钮不压字）由 skills-drafts-narrow 那组管。
    key: 'skills-drafts-aging',
    path: '/skills',
    title: '技能页 · 沉睡分档与批量清理',
    timeout: 20000,
    before: seedAgingDrafts,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail === undefined ? '' : String(detail) });
      const panel = document.querySelector('[data-skill-drafts]');
      const rows = [...document.querySelectorAll('[data-draft-name]')].filter(row => (row.getAttribute('data-draft-name') || '').startsWith('e2e-age-'));
      const chipOf = key => document.querySelector('[data-draft-bucket="' + key + '"]');
      const countOf = key => {
        const node = chipOf(key) ? chipOf(key).querySelector('[data-draft-bucket-count]') : null;
        return node ? Number(String(node.textContent || '').replace(/[^0-9]/g, '')) : NaN;
      };
      const counts = { all: countOf('all'), fresh: countOf('fresh'), stale: countOf('stale'), sleeping: countOf('sleeping') };
      const sleepingRows = rows.filter(row => row.getAttribute('data-draft-bucket-of') === 'sleeping');
      const ages = rows.map(row => { const node = row.querySelector('[data-draft-age]'); return node ? String(node.textContent || '').trim() : ''; });
      const purge = document.querySelector('[data-drafts-purge="30"]');
      add('候选面板可见', !!panel);
      add('三条播种候选都可见', rows.length === 3, rows.length + ' 行');
      add('四个 chip 计数齐全', ['all', 'fresh', 'stale', 'sleeping'].every(key => Number.isFinite(counts[key])), JSON.stringify(counts));
      add('三档计数之和 = 全部', counts.fresh + counts.stale + counts.sleeping === counts.all,
        counts.fresh + ' + ' + counts.stale + ' + ' + counts.sleeping + ' / 全部 ' + counts.all);
      add('改过 updated-at 的那条落在「沉睡」', sleepingRows.length === 1,
        sleepingRows.map(row => row.getAttribute('data-draft-name')).join(' / ') || '（没有沉睡行）');
      add('沉睡档计数 ≥ 1', counts.sleeping >= 1, '沉睡 ' + counts.sleeping);
      add('每行都写着「N 天没动」', rows.length === 3 && ages.every(age => /\\d+ 天没动/.test(age)), ages.join(' / '));
      add('那条写着 30 天以上没动', ages.some(age => Number(age.split(' ')[0]) >= 30), ages.join(' / '));
      add('沉睡行有「沉睡」文字标记', sleepingRows.length === 1 && (() => {
        const mark = sleepingRows[0].querySelector('.skill-draft-sleeping');
        return !!mark && mark.textContent.includes('沉睡');
      })());
      add('清理按钮可用', !!purge && !purge.disabled && (purge.textContent || '').includes('清理 30 天没动的候选'),
        purge ? (purge.textContent || '').trim() : '没有 [data-drafts-purge="30"]');
      return { checks };
    })()`,
    after: async ({ cdp, seed }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail === undefined ? '' : String(detail) });
      const base = (seed && seed.base) || '';
      const names = (seed && seed.names) || [];
      const sleepy = (seed && seed.sleepy) || '';
      add('沉睡候选播种成功（含改 updated-at）', !!(seed && seed.ok), (seed && seed.detail) || names.join(' / '));

      const waitFor = async (expression, timeout = 8000) => {
        const deadline = Date.now() + timeout;
        while (Date.now() < deadline) {
          if ((await evaluate(cdp, expression)) === true) return true;
          await sleep(150);
        }
        return false;
      };
      const selector = (value) => {
        const quoted = JSON.stringify(value);
        return `const button = document.querySelector(${quoted});
          if (!button) return { missing: '找不到 ' + ${quoted} + '（可能已经被点掉或列表还没刷完）' };
          button.scrollIntoView({ block: 'center' });
          const rect = button.getBoundingClientRect();
          const x = Math.round(rect.x + rect.width / 2);
          const y = Math.round(rect.y + rect.height / 2);
          const hit = document.elementFromPoint(x, y);
          const inside = !!hit && (hit === button || button.contains(hit));
          return { x, y, inside, hit: hit ? (hit.tagName + ' ' + (hit.className || '')) : '' };`;
      };
      const clickAt = async (target, label) => {
        const spot = await clickWithScript(cdp, selector(target));
        add(label, spot.ok, spot.ok ? '' : spot.detail);
        return spot.ok;
      };

      if (seed && seed.ok) {
        // 1) 点「沉睡」：只剩那条 40 天没动的（计数与行来自同一次全量拉取，切换不发请求）。
        await clickAt('[data-draft-bucket="sleeping"]', '点「沉睡」分档');
        const filtered = await evaluate(cdp, `(() => {
          const rows = [...document.querySelectorAll('[data-draft-name]')];
          const chip = document.querySelector('[data-draft-bucket-count="sleeping"]');
          return {
            names: rows.map(row => row.getAttribute('data-draft-name')),
            marked: rows.filter(row => { const mark = row.querySelector('.skill-draft-sleeping'); return !!mark && mark.textContent.includes('沉睡'); }).length,
            ages: rows.map(row => { const node = row.querySelector('[data-draft-age]'); return node ? String(node.textContent || '').trim() : ''; }),
            want: chip ? Number(String(chip.textContent || '').replace(/[^0-9]/g, '')) : -1,
          };
        })()`);
        add('点「沉睡」只剩那一行', filtered.names.length === 1 && filtered.names[0] === sleepy, filtered.names.join(' / '));
        add('筛选行数 = 沉睡档计数', filtered.names.length === filtered.want, filtered.names.length + ' 行 / chip ' + filtered.want);
        add('剩下的那条写着「N 天没动」', /\d+ 天没动/.test(filtered.ages[0] || '') && Number((filtered.ages[0] || '0 天没动').split(' ')[0]) >= 30,
          filtered.ages.join(' / '));
        add('剩下的那条带「沉睡」标记', filtered.marked === 1, filtered.marked + ' 行带标记');
        // 换到空的「陈旧」档：这时整块明明有 3 条候选，空态必须说「这一档没有」，不能说「没有候选」。
        await clickAt('[data-draft-bucket="stale"]', '点空档「陈旧」');
        const staleEmpty = await evaluate(cdp, `(() => {
          const node = document.querySelector('[data-drafts-empty]');
          return {
            rows: document.querySelectorAll('[data-draft-name]').length,
            bucket: node ? node.getAttribute('data-drafts-empty') : '',
            text: node ? String(node.textContent || '').trim() : '',
          };
        })()`);
        add('空档文案说的是「这一档没有」而不是「没有候选」',
          staleEmpty.rows === 0 && staleEmpty.bucket === 'stale'
          && staleEmpty.text.includes('这一档没有候选') && !staleEmpty.text.includes('还没有候选技能'),
          staleEmpty.bucket + '（' + staleEmpty.rows + ' 行）· ' + staleEmpty.text.slice(0, 60));
        await clickAt('[data-draft-bucket="all"]', '点「全部」分档');
        add('切回「全部」三条都回来', await waitFor(`(() => document.querySelectorAll('[data-draft-name]').length >= 3)()`));

        // 2) 清理的第一步：dryRun 只问「会删哪些」，一条都不动。
        await clickAt('[data-drafts-purge="30"]', '点「清理 30 天没动的候选」');
        const preview = await waitFor(`(() => !!document.querySelector('[data-drafts-purge-names]'))()`);
        add('dryRun 打开确认浮层', preview);
        const listed = preview ? await evaluate(cdp, `(() => {
          const list = document.querySelector('[data-drafts-purge-names]');
          const modal = list ? list.closest('.modal') : null;
          return {
            names: list ? [...list.querySelectorAll('li code')].map(node => String(node.textContent || '').trim()) : [],
            more: list ? [...list.querySelectorAll('.skill-drafts-purge-more')].map(node => String(node.textContent || '').trim()) : [],
            text: modal ? String(modal.textContent || '') : '',
          };
        })()`) : { names: [], more: [], text: '' };
        add('浮层列出要删的名字', listed.names.includes(sleepy), listed.names.join(' / '));
        add('浮层说清将删几条', listed.text.includes('要清掉') && listed.text.includes('天没动的候选'), listed.text.slice(0, 90));
        try {
          const drafts = await (await fetch(`${base}/api/skills/drafts`)).json();
          const remaining = (drafts.items || []).map(item => item.name);
          add('dryRun 没删东西（GET 里还在）', remaining.includes(sleepy), remaining.length + ' 条候选');
        } catch (error) {
          add('dryRun 没删东西（GET 里还在）', false, String(error));
        }
        add('dryRun 也没把行从列表里抹掉', await evaluate(cdp, `(() => !!document.querySelector('[data-draft-name="${sleepy}"]'))()`));

        // 3) 确认后真删：行消失、toast、接口里也没有了。
        await clickAt('[data-drafts-purge-confirm]', '点「清理 N 个」');
        add('确认后行消失', await waitFor(`(() => !document.querySelector('[data-draft-name="${sleepy}"]'))()`));
        const toast = await evaluate(cdp, `(() => { const node = document.querySelector('.skills-toast'); return node ? String(node.textContent || '') : ''; })()`);
        add('清理 toast 出现', typeof toast === 'string' && toast.includes('已清理') && toast.includes('个候选'), toast);
        try {
          const all = await (await fetch(`${base}/api/skills/drafts`)).json();
          add('GET /api/skills/drafts 不再有它', !(all.items || []).some(item => item.name === sleepy), (all.items || []).length + ' 条候选');
          const sleeping = await (await fetch(`${base}/api/skills/drafts?bucket=sleeping`)).json();
          add('GET ?bucket=sleeping 也不再有它', !(sleeping.items || []).some(item => item.name === sleepy), (sleeping.count ?? 0) + ' 条沉睡候选');
        } catch (error) {
          add('GET /api/skills/drafts 不再有它', false, String(error));
        }
        // 4) 计数随刷新归位：沉睡档归零。
        add('沉睡 chip 计数归零', await waitFor(`(() => {
          const node = document.querySelector('[data-draft-bucket-count="sleeping"]');
          return !!node && Number(String(node.textContent || '').replace(/[^0-9]/g, '')) === 0;
        })()`));
      }

      const removed = await cleanAgingDrafts(base, names);
      add('收尾：残留候选已清理', true, removed.length ? `已尝试删除 ${removed.join(' / ')}` : '没有播种结果');
      return checks;
    },
  },
  {
    // 窄屏（390×844）：候选面板的按钮不能把卡片顶出屏幕。只查版式，动作流程交给上面那组。
    key: 'skills-drafts-narrow',
    path: '/skills',
    title: '技能页 · 候选技能（窄屏）',
    viewport: { width: 390, height: 844 },
    before: seedDrafts,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const panel = document.querySelector('[data-skill-drafts]');
      const rows = [...document.querySelectorAll('[data-draft-name]')].filter(row => (row.getAttribute('data-draft-name') || '').startsWith('e2e-draft-'));
      const box = panel ? panel.getBoundingClientRect() : null;
      const buttons = rows.flatMap(row => [...row.querySelectorAll('button')]);
      const escaped = buttons.filter(button => {
        const rect = button.getBoundingClientRect();
        return !box || rect.right > box.right + 1 || rect.left < box.left - 1;
      });
      add('窄屏下面板可见', !!panel && rows.length >= 2, rows.length + ' 行');
      add('每行三个按钮都在', buttons.length >= rows.length * 3, buttons.length + ' 个按钮');
      add('按钮没有溢出面板', buttons.length > 0 && escaped.length === 0, escaped.map(button => (button.textContent || '').trim()).join(' / '));
      add('页面没有横向滚动', document.documentElement.scrollWidth <= window.innerWidth + 1, document.documentElement.scrollWidth + ' / ' + window.innerWidth);
      return { checks };
    })()`,
    after: async ({ seed }) => {
      const keep = seed?.keep ?? '';
      await cleanDrafts(seed?.base ?? '', keep, seed?.drop ?? '');
      return [{ name: '收尾清理', pass: true, detail: keep ? `已清理 ${keep}` : '没有播种结果' }];
    },
  },
  {
    key: 'models',
    path: '/models',
    title: '模型与能力页',
    expression: `(() => {
      const text = document.body.innerText.replace(/\\s+/g, ' ');
      const providerName = ${JSON.stringify(providerName)};
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const cards = document.querySelectorAll('.models-card, .model-card').length
        ? document.querySelectorAll('.models-card, .model-card')
        : document.querySelectorAll('[class*=model-card]');
      const chips = [...(document.querySelectorAll('.models-chip').length
        ? document.querySelectorAll('.models-chip')
        : document.querySelectorAll('[class*=models-chip]'))].map(chip => (chip.textContent || '').trim());
      add('正文含「提供商」', text.includes('提供商'));
      add(\`正文含提供商名 \${providerName}\`, text.includes(providerName));
      add('模型卡片数量 ≥ 1', cards.length >= 1, \`\${cards.length} 张\`);
      add('至少一个模态 chip 含「对话」', chips.some(chip => chip.includes('对话')), chips.join(' / ') || '没有 chip');
      return { checks };
    })()`,
  },
  {
    key: 'traces',
    path: '/traces',
    title: '回合轨迹页',
    expression: `(() => {
      const text = document.body.innerText.replace(/\\s+/g, ' ');
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const items = document.querySelectorAll('.traces-item').length
        ? document.querySelectorAll('.traces-item')
        : document.querySelectorAll('[class*=traces-item]');
      const kpis = document.querySelectorAll('.trace-kpi').length
        ? document.querySelectorAll('.trace-kpi')
        : document.querySelectorAll('[class*=trace-kpi]:not(.trace-kpis)');
      add('正文含「回合轨迹」', text.includes('回合轨迹'));
      add('轨迹列表项数量 ≥ 1', items.length >= 1, \`\${items.length} 条\`);
      add('trace-kpi 数量 ≥ 6', kpis.length >= 6, \`\${kpis.length} 个\`);
      return { checks };
    })()`,
  },
  {
    key: 'stats',
    path: '/stats',
    title: '用量统计页',
    expression: `(() => {
      const text = document.body.innerText.replace(/\\s+/g, ' ');
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      add('正文含「缓存」', text.includes('缓存'));
      add('正文含缓存命中率百分比', text.includes('%'), (text.match(/\\d+(\\.\\d+)?%/g) || []).slice(0, 3).join(' '));
      return { checks };
    })()`,
  },
  {
    // 窄屏（手机宽度）下的插件页：390×844。断点写在 CSS 里，但「断点生效」只能在浏览器里量：
    // 这里量的是「有没有横向溢出」与「列表与详情是否真的纵向堆叠」，不看类名对不对。
    key: 'plugins-narrow',
    path: '/plugins',
    title: '插件页 · 窄屏（390×844）',
    viewport: { width: 390, height: 844, mobile: true },
    timeout: 20000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const box = node => node ? node.getBoundingClientRect() : null;
      const page = document.querySelector('.plugins-page');
      add('插件页骨架存在', !!page);
      add('视口确实被压到 390 宽', window.innerWidth <= 420, 'innerWidth=' + window.innerWidth);
      const doc = document.documentElement;
      add('没有横向溢出（scrollWidth 不超过视口）',
        doc.scrollWidth <= window.innerWidth + 2, 'scrollWidth=' + doc.scrollWidth + ' · innerWidth=' + window.innerWidth);
      const rail = document.querySelector('.plugins-rail');
      const detail = document.querySelector('.plugins-detail');
      add('清单与详情都渲染了', !!rail && !!detail);
      const rb = box(rail); const db = box(detail);
      if (rb && db) {
        const stacked = db.top >= rb.bottom - 4 || db.left <= rb.left + 4;
        add('窄屏下清单与详情纵向堆叠（或详情占满一行）', stacked,
          'rail=' + Math.round(rb.top) + '/' + Math.round(rb.bottom) + ' · detail=' + Math.round(db.left) + '/' + Math.round(db.top));
      } else {
        add('窄屏下清单与详情纵向堆叠（或详情占满一行）', false, '缺少 rail 或 detail');
      }
      const items = [...document.querySelectorAll('.plugins-item')];
      add('清单条目可点（至少两个）', items.length >= 2, 'items=' + items.length);
      const first = items.find(node => !node.classList.contains('is-active')) || items[0];
      if (first && !document.querySelector('.plugins-item.is-active')) first.click();
      add('详情区有实际内容（高度 > 200）', !!db && db.height > 200, 'height=' + (db ? Math.round(db.height) : 0));
      return { checks };
    })()`,
  },
  {
    // 插件详情页的窄屏（390×844）真实交互。上一组只量骨架与堆叠，这里按三处真东西：
    // ① 运行时台账的「清零」；② 能力授权的开关（撤销 → 待授权 → 授予 → 复原）；③ 「页面预览」浮层。
    //
    // 台账只活在宿主内存里，且只给「真跑过的插件」留行，所以 before 里先让 e2edemo 跑一次钩子试跑
    // （POST /api/plugins/e2edemo/hooks/tool.before/try），否则「清零」按钮根本不存在，断言会点空。
    // 顺序按「预览 → 清零 → 授权开关」排：撤销 kv 会让插件当场卸掉（.plugins-pages 里的「预览」
    // 跟着消失，页面区的提示变成「还有能力没授权」），所以预览必须先做；授权放最后并复原，
    // 后面的页组还能照常用 e2edemo。
    key: 'plugins-detail-narrow',
    url: '/plugins?plugin=e2edemo',
    title: '插件详情页 · 窄屏（390×844）· 台账清零 / 能力授权 / 页面预览',
    viewport: { width: 390, height: 844, mobile: true },
    timeout: 25000,
    before: async ({ base }) => {
      // 钩子试跑用空载荷：只要宿主记一次运行，台账就有行。e2edemo 的 tool.before 拿不到工具名会
      // 返回「工具错误: 未知工具: hook」，但那也是「跑过一次」（failures=1），台账照样出现。
      try {
        const response = await fetch(`${base}/api/plugins/e2edemo/hooks/tool.before/try`, {
          method: 'POST', headers: { 'content-type': 'application/json' }, body: '{}',
        });
        const payload = await response.json().catch(() => ({}));
        return {
          ok: response.ok,
          detail: `POST /api/plugins/e2edemo/hooks/tool.before/try → ${response.status} · allowed=${payload.allowed} · ${String(payload.error ?? '').slice(0, 60)}`,
        };
      } catch (error) {
        return { ok: false, detail: `台账播种失败：${error.message}` };
      }
    },
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
      const page = document.querySelector('.plugins-page');
      const detail = document.querySelector('.plugins-detail');
      add('插件页骨架与详情区都在（.plugins-page / .plugins-detail）', !!page && !!detail);
      add('详情页钉在 e2edemo 上（标题含 E2E Demo）',
        clean(detail && detail.querySelector('h2')).includes('E2E Demo'), clean(detail && detail.querySelector('h2')).slice(0, 40));
      add('视口确实被压到 390 宽', window.innerWidth <= 420, 'innerWidth=' + window.innerWidth);
      const doc = document.documentElement;
      add('没有横向溢出（scrollWidth 不超过视口）',
        doc.scrollWidth <= window.innerWidth + 2, 'scrollWidth=' + doc.scrollWidth + ' · innerWidth=' + window.innerWidth);
      // 台账按「跑过的插件」排，前面的页组里 cmddemo / hello 也可能留了行，所以不能假定 e2edemo 是第一行。
      const rows = [...document.querySelectorAll('.runtime-ledger .runtime-ledger-row')]
        .filter(node => !node.classList.contains('runtime-ledger-head'));
      const ledgerRow = rows.find(node => clean(node).includes('e2edemo'));
      const reset = ledgerRow ? ledgerRow.querySelector('button') : null;
      add('运行时台账里有 e2edemo 的行与「清零」按钮（钩子试跑确实留下了记录）',
        !!ledgerRow && !!reset,
        'rows=' + rows.length + ' · e2edemo 行=' + (ledgerRow ? JSON.stringify(clean(ledgerRow).slice(0, 44)) : '无')
          + ' · 全部=' + rows.map(node => clean(node).slice(0, 12)).join(' / ') + ' · 按钮=' + (reset ? JSON.stringify(clean(reset)) : '无'));
      const kv = document.querySelector('.grants-row[data-capability="kv"]');
      add('能力授权卡里 kv 有徽标与开关按钮',
        !!kv && !!kv.querySelector('.grants-badge') && !!kv.querySelector('button'),
        kv ? '徽标=' + clean(kv.querySelector('.grants-badge')) + ' · 按钮=' + JSON.stringify(kv.querySelector('button') ? kv.querySelector('button').getAttribute('aria-label') : '') : '没有 kv 行');
      const pages = [...document.querySelectorAll('.plugins-pages button')].map(node => node.getAttribute('aria-label') || clean(node));
      add('「插件页面」区有可点的预览按钮', pages.length >= 1, pages.join(' / ') || '没有 .plugins-pages button');
      return { checks };
    })()`,
    after: async ({ cdp, seed }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      // 一次性闸门：pollChecks 会重复求值，after 也可能被 debug 重跑；开关只允许点一次（点两次点回去）。
      const budge = `const memory = window.__e2ePluginsDetail || (window.__e2ePluginsDetail = { preview: 0, reset: 0, grant: 0 });`;
      const seedNote = seed ? ` · 播种 ${seed.ok ? 'ok' : '失败'}（${seed.detail}）` : '';

      // ---------- ③ 页面预览：先开（撤销 kv 之后这个按钮就没了） ----------
      const openName = '点「预览」真的打开插件页面浮层（.plugin-page-backdrop + iframe 指向该插件的页面）';
      const preview = await clickWithScript(cdp, `${budge}
        const button = document.querySelector('.plugins-pages button');
        if (!button) return { missing: '没有 .plugins-pages button（插件页面区没渲染）' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        const inside = !!hit && (hit === button || button.contains(hit));
        const go = inside && memory.preview === 0;
        if (go) memory.preview = 1;
        return { x, y, inside, go, hit: hit ? String(hit.className || hit.tagName) : '',
          label: button.getAttribute('aria-label') || (button.textContent || '').trim() };`);
      if (!preview.ok || (preview.spot && !preview.spot.go)) {
        add(openName, false, preview.ok ? '浮层已经开过了（闸门挡住重复点击）' : preview.detail + seedNote);
      } else {
        const opened = await pollChecks(cdp, `(() => {
          const backdrop = document.querySelector('.plugin-page-backdrop');
          const frame = document.querySelector('.plugin-page-backdrop iframe');
          const src = frame ? (frame.getAttribute('src') || '') : '';
          const shell = document.querySelector('.plugin-page-shell');
          const rect = backdrop ? backdrop.getBoundingClientRect() : null;
          return { checks: [{
            name: ${JSON.stringify(openName)},
            pass: !!backdrop && !!shell && !!frame && src.includes('/api/plugins/e2edemo/pages/'),
            detail: '点了 ' + ${JSON.stringify(preview.spot.label)} + ' → 浮层=' + (backdrop ? '有' : '无')
              + ' · 面板=' + (shell ? '有' : '无')
              + ' · iframe src=' + (src || '—')
              + ' · rect=' + (rect ? Math.round(rect.width) + '×' + Math.round(rect.height) : '—'),
          }]};
        })()`, 8000);
        if (opened.checks.length) checks.push(...opened.checks);
        else add(openName, false, '8 秒内没有读到浮层断言结果');
      }

      // 浮层里没有能读的东西（iframe 是 sandbox=allow-scripts，没有 allow-same-origin），
      // 所以这里只断「宿主这一侧」：Escape 会不会关、关掉之后有没有留下 overflow:hidden。
      const hadOverlay = await evaluate(cdp, `!!document.querySelector('.plugin-page-backdrop')`);
      if (hadOverlay) {
        // 真键盘 Escape（不是 el.dispatchEvent 造假事件）。
        for (const phase of ['rawKeyDown', 'keyUp']) {
          await cdp.send('Input.dispatchKeyEvent', {
            type: phase, key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27,
          });
        }
      }
      await sleep(350);
      const afterEscape = await evaluate(cdp, `(() => {
        const backdrop = document.querySelector('.plugin-page-backdrop');
        const style = document.body.getAttribute('style') || '';
        return {
          overlay: !!backdrop,
          overflow: (document.body.style.overflow || '') + '|' + (getComputedStyle(document.body).overflow || ''),
          inline: style.slice(0, 80),
        };
      })()`);
      // 这一条是「当前发行版的性格」，不是理想行为：PluginPage 没绑 Escape，也没有 body 锁，
      // 所以按 Escape 之后浮层还在。写成断言是为了让「以后谁真加了快捷键」在这里被看见，
      // 而不是让 e2e 一直假装它已经能关。
      add('Escape 不关闭预览浮层（当前发行版只认「关闭插件页面」这一条路，body 也没有被锁 overflow）',
        !!afterEscape && afterEscape.overlay === true && !afterEscape.overflow.startsWith('hidden'),
        afterEscape
          ? 'Escape 派发后浮层=' + (afterEscape.overlay ? '还在' : '已关')
            + ' · body overflow=' + afterEscape.overflow + ' · inline style=' + (afterEscape.inline || '（空）')
          : '读不到 body 状态');

      // 真按钮关闭：命中点会落在按钮里的 SVG <path> 上，所以校验用 contains 而不是严格相等。
      const closeName = '点「关闭插件页面」关掉浮层，且 body 没有残留 overflow: hidden';
      const closed = await clickWithScript(cdp, `
        const button = document.querySelector('.plugin-page-backdrop [aria-label="关闭插件页面"]');
        if (!button) return { missing: '浮层里没有 aria-label="关闭插件页面" 的按钮' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)), hit: hit ? String(hit.tagName + '.' + hit.className) : '' };`);
      if (!closed.ok) {
        add(closeName, false, closed.detail);
      } else {
        const gone = await pollChecks(cdp, `(() => {
          const backdrop = document.querySelector('.plugin-page-backdrop');
          const inline = document.body.getAttribute('style') || '';
          const computed = getComputedStyle(document.body).overflow || '';
          return { checks: [{
            name: ${JSON.stringify(closeName)},
            pass: !backdrop && !inline.includes('overflow') && computed !== 'hidden',
            detail: '点了关闭（命中 ' + ${JSON.stringify(closed.spot ? closed.spot.hit : '')} + '）→ 浮层=' + (backdrop ? '还在' : '已消失')
              + ' · body inline style=' + (inline || '（空）') + ' · computed overflow=' + computed,
          }]};
        })()`, 6000);
        if (gone.checks.length) checks.push(...gone.checks);
        else add(closeName, false, '6 秒内没有读到关闭结果');
      }

      // ---------- ① 运行时台账清零 ----------
      const resetName = '点台账的「清零」后 e2edemo 那一行消失、台账改口「还没有调用记录」，横幅给出确认话术';
      const before = await evaluate(cdp, `(() => {
        const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
        const rows = [...document.querySelectorAll('.runtime-ledger .runtime-ledger-row')]
          .filter(node => !node.classList.contains('runtime-ledger-head'));
        return {
          rows: rows.map(node => clean(node.querySelector('code') || node).slice(0, 20)),
          banner: clean(document.querySelector('.plugins-banner')),
        };
      })()`);
      const resetClick = await clickWithScript(cdp, `${budge}
        const rows = [...document.querySelectorAll('.runtime-ledger .runtime-ledger-row')]
          .filter(node => !node.classList.contains('runtime-ledger-head'));
        const row = rows.find(node => ((node.textContent || '')).includes('e2edemo')) || rows[0];
        const button = row ? row.querySelector('button') : null;
        if (!button) return { missing: '台账里没有可点的「清零」按钮' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        const inside = !!hit && (hit === button || button.contains(hit));
        const go = inside && memory.reset === 0;
        if (go) memory.reset = 1;
        return { x, y, inside, go, hit: hit ? String(hit.className || hit.tagName) : '', text: (button.textContent || '').trim() };`);
      if (!resetClick.ok) {
        add(resetName, false, resetClick.detail);
      } else {
        const cleared = await pollChecks(cdp, `(() => {
          const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
          const rows = [...document.querySelectorAll('.runtime-ledger .runtime-ledger-row')]
            .filter(node => !node.classList.contains('runtime-ledger-head'));
          const names = rows.map(node => clean(node.querySelector('code') || node).slice(0, 20));
          const empty = clean(document.querySelector('.runtime-ledger .plugins-empty-line'));
          const banner = clean(document.querySelector('.plugins-banner'));
          // 台账是「所有跑过的插件」共用一张表：前面的页组让 cmddemo 也留了行，
          // 所以判据是「e2edemo 那一行消失」，全表空了才要求出现「还没有调用记录」。
          return { checks: [{
            name: ${JSON.stringify(resetName)},
            pass: !names.some(name => name.includes('e2edemo')) && banner.includes('已清零')
              && (names.length > 0 || empty.includes('还没有调用记录')),
            detail: '点「清零」前 ' + ${JSON.stringify(JSON.stringify(before ? before.rows : []))} + ' → 点后 '
              + JSON.stringify(names) + ' · e2edemo 行=' + (names.some(name => name.includes('e2edemo')) ? '还在' : '已消失')
              + ' · 空态=' + JSON.stringify(empty) + ' · 横幅=' + JSON.stringify(banner),
          }]};
        })()`, 8000);
        if (cleared.checks.length) checks.push(...cleared.checks);
        else add(resetName, false, '8 秒内没有读到清零结果');
      }

      // ---------- ② 能力授权开关（走两遍：撤销 → 复原） ----------
      const revokeName = '点 kv 的「撤销」后徽标从「默认授予」变「待授权」，且 POST /api/plugins/e2edemo/grants 真的发出去了';
      const grantName = '点回去（「授予」）后徽标还原成「默认授予」，插件重新加载（页面预览按钮回来）';
      const mark = await evaluate(cdp, `performance.getEntriesByType('resource').filter(e => e.name.includes('/api/plugins/e2edemo/grants')).length`);
      const kvSpot = which => `${budge}
        const row = document.querySelector('.grants-row[data-capability="kv"]');
        const button = row ? row.querySelector('button') : null;
        if (!button) return { missing: '没有 kv 的授权开关按钮' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        const inside = !!hit && (hit === button || button.contains(hit));
        const go = inside && memory.grant === 0;
        if (go) memory.grant = 1;
        return { x, y, inside, go, hit: hit ? String(hit.className || hit.tagName) : '',
          badge: (row.querySelector('.grants-badge').textContent || '').trim(),
          label: button.getAttribute('aria-label') || '' };`;
      const revoke = await clickWithScript(cdp, kvSpot('revoke'));
      if (!revoke.ok) {
        add(revokeName, false, revoke.detail);
        add(grantName, false, '撤销那一步没点成');
      } else {
        const flipped = await pollChecks(cdp, `(() => {
          const row = document.querySelector('.grants-row[data-capability="kv"]');
          const button = row ? row.querySelector('button') : null;
          const badge = row ? (row.querySelector('.grants-badge').textContent || '').trim() : '';
          const posts = performance.getEntriesByType('resource').filter(e => e.name.includes('/api/plugins/e2edemo/grants')).length;
          const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
          return { checks: [{
            name: ${JSON.stringify(revokeName)},
            pass: badge === '待授权' && posts > ${JSON.stringify(mark)} && !!button,
            detail: '点前徽标=' + ${JSON.stringify(revoke.spot.badge)} + '（' + ${JSON.stringify(revoke.spot.label)} + '）→ 点后=' + badge
              + ' · 按钮=' + JSON.stringify(button ? button.getAttribute('aria-label') : '')
              + ' · /api/plugins/e2edemo/grants 资源数 ' + ${JSON.stringify(mark)} + ' → ' + posts
              + ' · 横幅=' + JSON.stringify(clean(document.querySelector('.plugins-banner')))
              + ' · 预览按钮=' + document.querySelectorAll('.plugins-pages button').length + ' 个',
          }]};
        })()`, 8000);
        if (flipped.checks.length) checks.push(...flipped.checks);
        else add(revokeName, false, '8 秒内没有读到撤销结果');

        const grant = await clickWithScript(cdp, kvSpot('grant'));
        if (!grant.ok) {
          add(grantName, false, grant.detail);
        } else {
          const restored = await pollChecks(cdp, `(() => {
            const row = document.querySelector('.grants-row[data-capability="kv"]');
            const badge = row ? (row.querySelector('.grants-badge').textContent || '').trim() : '';
            const banner = ((document.querySelector('.plugins-banner') || {}).textContent || '').replace(/\\s+/g, ' ').trim();
            const pages = document.querySelectorAll('.plugins-pages button').length;
            return { checks: [{
              name: ${JSON.stringify(grantName)},
              pass: badge === '默认授予' && pages >= 1,
              detail: '点前徽标=' + ${JSON.stringify(grant.spot.badge)} + ' → 点后=' + badge
                + ' · 预览按钮=' + pages + ' 个 · 横幅=' + JSON.stringify(banner),
            }]};
          })()`, 8000);
          if (restored.checks.length) checks.push(...restored.checks);
          else add(grantName, false, '8 秒内没有读到复原结果');
        }
      }
      return checks;
    },
  },
  {
    // 跨插件日志聚合：四张计数卡 + 按插件 tally + 合并表；空态也要能看清「是被筛挡住了还是真没有」。
    key: 'logs-page',
    path: '/logs',
    title: '插件日志 · 跨插件聚合',
    timeout: 25000,
    // 续导引导条只在 `hasMore` 为真时给「下一段」：先用页面动作往 pagedemo 写 205 条真实日志
    // （hello_greet 是只读工具，直接执行；日志经同一张 plugin_logs 表落库），让这页的首屏
    // 200 条之后确实还有更早的。不改 e2e-web.sh，也不 mock 列表。
    before: async ({ base }) => {
      const names = Array.from({ length: 205 }, (_, index) => `seed-${index + 1}`);
      let okCount = 0;
      let failed = 0;
      let detail = '';
      // 小批并发：每次动作都会进 wasm 调一次工具 + 写一行日志，串行 205 次太慢，全并发又没礼貌。
      for (let start = 0; start < names.length; start += 10) {
        const batch = names.slice(start, start + 10);
        const results = await Promise.all(batch.map(name => fetch(
          `${base}/api/plugins/pagedemo/pages/overview/actions/hello_greet`,
          {
            method: 'POST',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ args: { name } }),
          },
        ).then(async response => ({ status: response.status, body: await response.text() }))
          .catch(error => ({ status: 0, body: error.message }))));
        for (const result of results) {
          if (result.status === 200) okCount += 1;
          else {
            failed += 1;
            detail = `status=${result.status} body=${String(result.body).slice(0, 120)}`;
          }
        }
      }
      return { ok: okCount, failed, detail };
    },
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail === undefined ? '' : detail });
      const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
      add('侧栏有「插件日志」且当前页高亮',
        [...document.querySelectorAll('.side-link')].some(node => clean(node).includes('插件日志') && node.getAttribute('aria-current') === 'page'));
      const cards = [...document.querySelectorAll('.logs-cards .logs-card')];
      add('四张级别计数卡都在', cards.length === 4, 'cards=' + cards.length);
      if (cards.length === 4) {
        const labels = cards.map(clean).join('|');
        add('计数卡覆盖 debug/info/warn/error', ['debug', 'info', 'warn', 'error'].every(word => labels.toLowerCase().includes(word)), labels.slice(0, 90));
      }
      // 等级与时间都是同一排 chip（中间有 .logs-chip-sep 分隔），不是 <select>：
      // 5 档阈值（全部级别 / ≥debug / ≥info / ≥warn / 仅 error）+ 4 档时间窗。
      const chips = [...document.querySelectorAll('.logs-filters .logs-chip')];
      const chipText = chips.map(clean).join('|');
      add('聚合页有等级阈值 chip 五档',
        ['全部级别', '≥ debug', '≥ info', '≥ warn', '仅 error'].every(word => chipText.includes(word)),
        chipText.slice(0, 120));
      add('聚合页有时间范围 chip 四档',
        ['1 小时', '24 小时', '7 天'].every(word => chipText.includes(word)) && chips.length >= 8,
        'chips=' + chips.length);
      const table = document.querySelector('.logs-table');
      const empty = document.querySelector('.logs-empty');
      add('要么给表要么给明确空态', !!table || !!empty, table ? 'table' : (empty ? clean(empty).slice(0, 60) : 'neither'));

      // 搜索框：真写一次（React 受控 input 要走 native setter + input 事件），
      // 只写一次（pollChecks 会重跑这段），之后每轮只观察 URL 与清空按钮。
      const box = document.querySelector('input[aria-label="按消息内容搜索"]');
      add('聚合页有消息内容搜索框', !!box, box ? 'placeholder=' + box.placeholder : 'missing');
      if (box) {
        window.__e2eLogsSearch = window.__e2eLogsSearch || { typed: false };
        const state = window.__e2eLogsSearch;
        if (!state.typed && !location.search.includes('q=')) {
          const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
          setter.call(box, 'error');
          box.dispatchEvent(new Event('input', { bubbles: true }));
          state.typed = true;
        }
        const typedNow = box.value;
        add('搜索词进了地址栏（防抖后 ?q=error）', location.search.includes('q=error'),
          'value=' + typedNow + ' · search=' + location.search.slice(0, 60));
        add('非空时出现清空按钮', !!document.querySelector('button[aria-label="清空搜索"]'));
      }
      return { checks };
    })()`,
    // 导出：两个按钮在筛选条右侧（`LogFilters` 的 extra 槽）。点 CSV 走
    // Browser.downloadWillBegin（deny 行为，不落盘），文件名由服务端 Content-Disposition 决定。
    after: async ({ cdp, downloads, behaviorError, seed }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail === undefined ? '' : detail });
      const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

      const spot = await evaluate(cdp, `(() => {
        const cleanText = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
        const buttons = [...document.querySelectorAll('.log-filters-extra .logs-export')];
        return {
          count: buttons.length,
          labels: buttons.map(cleanText),
          hasCsv: buttons.some(node => node.getAttribute('data-format') === 'csv'),
          hasJson: buttons.some(node => node.getAttribute('data-format') === 'json'),
        };
      })()`);
      add('筛选条右侧有 CSV / JSON 两个导出按钮',
        spot.count === 2 && spot.hasCsv && spot.hasJson,
        'count=' + spot.count + ' · ' + JSON.stringify(spot.labels));

      const mark = downloads.length;
      const clicked = await evaluate(cdp, `(() => {
        const csv = document.querySelector('.log-filters-extra .logs-export[data-format="csv"]');
        if (!csv) return { ok: false, detail: '没有 CSV 按钮' };
        csv.click();
        return { ok: true, text: (csv.textContent || '').trim() };
      })()`);
      let hit;
      const deadline = Date.now() + 8000;
      while (clicked.ok && Date.now() < deadline) {
        hit = downloads.slice(mark)
          .find(item => /^lumen-plugin-logs-\d{4}-\d{2}-\d{2}\.csv$/.test(item.suggestedFilename || ''));
        if (hit) break;
        await sleep(120);
      }
      add('点「导出 CSV」触发了 lumen-plugin-logs-<日期>.csv 下载',
        !!hit,
        hit ? hit.suggestedFilename
          : (behaviorError || (clicked.ok
            ? '8 秒内没有 Browser.downloadWillBegin（按钮=' + JSON.stringify(clicked.text) + '）'
            : clicked.detail)));

      // 续导引导条：前面那条表达式把搜索词写成 q=error，先清掉，等第一页（200 条，hasMore=true）回来。
      // 引导条只读列表事实（hasMore + 最早一行的 at），所以这里不 mock 任何响应。
      const cleared = await evaluate(cdp, `(() => {
        const button = document.querySelector('button[aria-label="清空搜索"]');
        if (!button) return { ok: false, detail: '没有清空搜索按钮 · search=' + location.search };
        button.click();
        return { ok: true, detail: 'cleared' };
      })()`);
      const seeded = seed && typeof seed.ok === 'number' ? `播种 ${seed.ok} 条${seed.failed ? `（失败 ${seed.failed}：${seed.detail || ''}）` : ''}` : '没有播种结果';
      const hint = await pollChecks(cdp, `(() => {
        const node = document.querySelector('.logs-window-hint');
        const cleanText = value => ((value && value.textContent) || '').replace(/\\s+/g, ' ').trim();
        const text = cleanText(node);
        const copy = node ? node.querySelector('button[data-clipboard]') : null;
        const clipboard = copy ? (copy.getAttribute('data-clipboard') || '') : '';
        const exportButton = node ? node.querySelector('.logs-window-export') : null;
        const query = node ? node.querySelector('.logs-window-query') : null;
        return { checks: [{
          name: '列表未到最早时出现续导引导条：写明「更早的还没加载」、给出 ?until=<最早 at> 与「接着导更早的」按钮',
          pass: !!node && node.getAttribute('data-boundary') === 'older'
            && text.includes('更早的还没加载')
            && text.includes('?until=')
            && !!exportButton && cleanText(exportButton) === '接着导更早的'
            && !!query && (query.getAttribute('data-next-until') || '').length > 0,
          detail: node
            ? cleanText(node).slice(0, 200)
            : ('没有 .logs-window-hint · search=' + location.search + ' · 行数=' + document.querySelectorAll('.logs-row').length),
        }] };
      })()`, 12000);
      const hintCheck = hint.checks[0];
      add(hintCheck.name, hintCheck.pass, `${hintCheck.detail} · ${seeded} · 清空=${cleared.ok ? 'ok' : cleared.detail}`);

      // 复制按钮：`data-clipboard` 必须是完整命令（含 --until），点一下后要么写进剪贴板（copied），
      // 要么浏览器拒绝后 fallback 把命令选中（manual）。不断言剪贴板内容——headless 的权限不可靠。
      const triggered = await evaluate(cdp, `(() => {
        const button = document.querySelector('.logs-window-hint button[data-clipboard]');
        if (!button) return { ok: false, detail: '没有复制按钮' };
        const command = button.getAttribute('data-clipboard') || '';
        if (button.getAttribute('data-copy-state') !== 'idle') {
          return { ok: true, detail: '已经点过：state=' + button.getAttribute('data-copy-state') + ' · 命令=' + command };
        }
        button.click();
        return { ok: true, detail: '已点击 · 命令=' + command };
      })()`);
      const copied = await pollChecks(cdp, `(() => {
        const node = document.querySelector('.logs-window-hint');
        const button = node ? node.querySelector('button[data-clipboard]') : null;
        const state = button ? button.getAttribute('data-copy-state') : '';
        const label = button ? ((button.textContent || '').replace(/\\s+/g, ' ').trim()) : '';
        const command = button ? (button.getAttribute('data-clipboard') || '') : '';
        const text = ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
        return { checks: [{
          name: '「复制」按钮带着含 --until 的完整命令；点击后进入 copied 或 manual（「已选中，按 ⌘/Ctrl+C」）状态',
          pass: !!button && command.includes('--until')
            && (state === 'copied' || state === 'manual')
            && label !== '复制'
            && (state !== 'manual' || text.includes('已选中')),
          detail: 'state=' + state + ' · 按钮=' + JSON.stringify(label) + ' · 命令=' + command,
        }] };
      })()`, 5000);
      const copyCheck = copied.checks[0];
      add(copyCheck.name, copyCheck.pass, `${copyCheck.detail} · 点击=${triggered.ok ? triggered.detail.slice(0, 100) : triggered.detail}`);
      return checks;
    },
  },
  {
    // 运行时证据：台账（内存累计 + 按天留存）与钩子调用记录。这三块都是 0.46/0.47 新增的，
    // 断言只钉「宿主有没有把这三份视图渲染出来、结构对不对」，不依赖具体流量数字。
    key: 'plugins-runtime',
    // 单插件日志卡的搜索框（0.61）：与聚合页同一套交互，但 URL 键是 ?logSearch=，
    // 因为插件详情页会把整个 query 原样带给别的 tab，共用 ?q= 会互相覆盖。
    url: `/plugins?plugin=${keys.pagePlugin}`,
    title: '插件页 · 运行时证据（台账 / 按天台账 / 钩子调用记录）',
    timeout: 25000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail === undefined ? '' : detail });
      const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
      const ledger = document.querySelector('.runtime-ledger');
      add('运行时台账表格存在', !!ledger);
      if (ledger) {
        const head = [...ledger.querySelectorAll('th, [role=columnheader]')].map(clean).join('|');
        add('台账表头含「调用 / 失败 / 钩子」', ['调用', '失败', '钩子'].every(word => head.includes(word)), head.slice(0, 80));
        add('台账有清零入口', !!ledger.querySelector('button'));
      }
      const history = document.querySelector('.stats-history');
      add('按天台账卡片存在', !!history);
      if (history) {
        const chips = [...history.querySelectorAll('.stats-history-chip')].map(clean);
        add('按天台账有三个窗口 chip', chips.length === 3, chips.join('/'));
        const hasTable = !!history.querySelector('.stats-history-table');
        const hasEmpty = /还没有落库记录|正在读/.test(clean(history));
        add('按天台账要么给表要么给明确空态', hasTable || hasEmpty, hasTable ? 'table' : clean(history).slice(0, 60));
      }
      const hookLog = document.querySelector('.hook-log');
      add('钩子调用记录存在', !!hookLog);
      if (hookLog) {
        add('钩子记录标题与说明齐全', clean(hookLog).includes('调用记录') && /只记形状|不存/.test(clean(hookLog)));
        const empty = !!hookLog.querySelector('.hook-log-empty');
        const table = !!hookLog.querySelector('.hook-log-table');
        add('钩子记录要么给表要么给空态', empty || table, empty ? 'empty' : 'table');
        add('钩子记录有刷新与清空按钮',
          !!hookLog.querySelector('[aria-label="刷新钩子调用记录"]') && !!hookLog.querySelector('[aria-label="清空钩子调用记录"]'));
      }
      // 日志按等级/时间过滤：控件在、选项全、地址栏跟着变（数据有没有另说，空态也要能筛）。
      const levelPick = document.querySelector('[aria-label="按等级筛选日志（阈值：≥ 该级别）"]');
      add('日志有等级阈值下拉', !!levelPick);
      if (levelPick) {
        const values = [...levelPick.options].map(option => option.value);
        add('等级下拉含 all/debug/info/warn/error 五档',
          ['all', 'debug', 'info', 'warn', 'error'].every(value => values.includes(value)), values.join('/'));
      }
      const rangeGroup = document.querySelector('.plugin-logs-time-chips');
      const rangeKeys = rangeGroup ? [...rangeGroup.querySelectorAll('button')].map(node => clean(node)) : [];
      add('日志有四个时间范围 chip',
        !!rangeGroup && rangeKeys.length === 4, rangeKeys.join('/'));
      // 单插件日志卡的搜索框（0.61）：真写一次，URL 键必须是 ?logSearch=。
      const cardSearch = document.querySelector('input[aria-label="按消息内容搜索插件日志"]');
      add('单插件日志卡有搜索框', !!cardSearch, cardSearch ? 'placeholder=' + cardSearch.placeholder : 'missing');
      if (cardSearch) {
        window.__e2ePluginLogSearch = window.__e2ePluginLogSearch || { typed: false };
        const state = window.__e2ePluginLogSearch;
        if (!state.typed && !location.search.includes('logSearch=')) {
          const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
          setter.call(cardSearch, 'kv');
          cardSearch.dispatchEvent(new Event('input', { bubbles: true }));
          state.typed = true;
        }
        add('插件日志搜索词进地址栏（防抖后 ?logSearch=kv）',
          location.search.includes('logSearch=kv'), 'search=' + location.search.slice(0, 70));
        add('插件日志搜索框非空时有清空按钮', !!document.querySelector('button[aria-label="清空搜索"]'));
      }
      // 单插件日志卡的导出（0.62）：与 /logs 页同一套类名与 data-format，
      // 区别是 URL 里带 plugin=<当前插件>，且不带会话/游标。
      const cardExport = [...document.querySelectorAll('.log-filters-extra.plugin-logs-export .logs-export')];
      add('单插件日志卡有 CSV / JSON 两个导出按钮',
        cardExport.length === 2
          && cardExport.some(node => node.getAttribute('data-format') === 'csv')
          && cardExport.some(node => node.getAttribute('data-format') === 'json'),
        'count=' + cardExport.length + ' · ' + cardExport.map(clean).join('/'));
      // 崩溃记录里的调用栈：没有崩溃时不该凭空出现一个空的 details。
      const crashStack = document.querySelector('.plugins-crash-stack');
      const crashBlock = document.querySelector('.plugins-crash');
      add('没有崩溃记录时不出调用栈', !crashStack && !crashBlock,
        crashBlock ? 'crash=' + clean(crashBlock).slice(0, 40) : 'clean');
      return { checks };
    })()`,
    // 导出（插件卡）：点 CSV 走 Browser.downloadWillBegin。这里只断言「下载发生了、
    // 文件名对」——筛选是否正确由后端单测与冒烟覆盖，e2e 不重复造一份 CSV 解析器。
    after: async ({ cdp, downloads, behaviorError }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail === undefined ? '' : detail });
      const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
      const mark = downloads.length;
      const clicked = await evaluate(cdp, `(() => {
        const csv = document.querySelector('.log-filters-extra.plugin-logs-export .logs-export[data-format="csv"]');
        if (!csv) return { ok: false, detail: '没有插件卡的 CSV 按钮' };
        csv.click();
        return { ok: true, text: (csv.textContent || '').trim() };
      })()`);
      let hit;
      const deadline = Date.now() + 8000;
      while (clicked.ok && Date.now() < deadline) {
        hit = downloads.slice(mark)
          .find(item => /^lumen-plugin-logs-\d{4}-\d{2}-\d{2}\.csv$/.test(item.suggestedFilename || ''));
        if (hit) break;
        await sleep(120);
      }
      add('插件卡点「导出 CSV」也触发下载',
        !!hit,
        hit ? hit.suggestedFilename
          : (behaviorError || (clicked.ok
            ? '8 秒内没有 Browser.downloadWillBegin（按钮=' + JSON.stringify(clicked.text) + '）'
            : clicked.detail)));
      return checks;
    },
  },
  {
    // 技能检索面板：真的建两条中文技能，搜「构建流程」验证 AND 语义只命中一条，
    // 再验命中行高亮、点整条打开右侧详情、两种空态、索引底栏，以及「空查询不发请求」。
    // 播种放在导航前：首帧加载时左栏列表与检索索引都能看到这两条真实技能。
    key: 'skills-search',
    path: '/skills',
    title: '技能检索 · 桌面（搜索 / 高亮 / 空态）',
    timeout: 25000,
    before: async ({ base }) => seedSearchSkillPair(base),
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const input = document.querySelector('input[data-skill-search]');
      const stats = document.querySelector('[data-skill-index-stats]');
      const idle = document.querySelector('[data-skill-search-empty="idle"]');
      add('检索输入框带 data-skill-search', !!input, input ? 'placeholder=' + input.placeholder : '没有 input[data-skill-search]');
      add('placeholder 是「搜技能名、说明或正文…」', !!input && input.placeholder === '搜技能名、说明或正文…',
        input ? input.placeholder : '缺输入框');
      add('未搜索时是 idle 空态', !!idle && (idle.textContent || '').includes('输入关键词开始搜索'),
        idle ? (idle.textContent || '').trim() : '缺 idle 空态');
      add('未搜索时没有结果容器', !document.querySelector('[data-skill-search-results]'));
      add('索引底栏已拉到数字', !!stats && /索引\\s*\\d+\\s*篇\\s*·\\s*\\d+\\s*词\\s*·\\s*\\d+\\s*倒排项/.test(stats.textContent || ''),
        stats ? (stats.textContent || '').replace(/\\s+/g, ' ').trim() : '缺底栏（/api/skills/index 没有返回）');
      return { checks };
    })()`,
    after: async ({ cdp, seed }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail == null ? '' : String(detail) });
      if (!seed || !seed.ok) {
        add('播种两条中文技能（构建流程 / 构建脚本）', false, seed ? seed.detail : '没有播种结果');
        return checks;
      }
      const snapshot = () => evaluate(cdp, `(() => {
        const input = document.querySelector('input[data-skill-search]');
        const box = document.querySelector('[data-skill-search-results]');
        const hits = [...document.querySelectorAll('[data-skill-search-hit]')];
        const summary = document.querySelector('[data-skill-search-summary]');
        const stats = document.querySelector('[data-skill-index-stats]');
        const idle = document.querySelector('[data-skill-search-empty="idle"]');
        const none = document.querySelector('[data-skill-search-empty="none"]');
        const area = document.querySelector('.skills-main textarea');
        const main = document.querySelector('.skills-main');
        return {
          value: input ? input.value : null,
          results: !!box,
          names: hits.map(node => node.getAttribute('data-skill-search-hit')),
          marks: [...document.querySelectorAll('[data-skill-search-hit] mark')].map(node => (node.textContent || '')),
          summary: summary ? (summary.textContent || '').replace(/\\s+/g, ' ').trim() : '',
          stats: stats ? (stats.textContent || '').replace(/\\s+/g, ' ').trim() : '',
          idle: idle ? (idle.textContent || '').trim() : '',
          none: none ? (none.textContent || '').trim() : '',
          detailBody: area ? area.value : '',
          detailText: main ? (main.textContent || '').replace(/\\s+/g, ' ').trim().slice(0, 180) : '',
        };
      })()`);
      const waitFor = async (predicate, timeout = 9000) => {
        const deadline = Date.now() + timeout;
        let snap = await snapshot();
        while (Date.now() < deadline) {
          if (predicate(snap)) return snap;
          await sleep(200);
          snap = await snapshot();
        }
        return snap;
      };
      const pressKey = async (key, code, virtualKeyCode, text) => {
        const payload = { key, code, windowsVirtualKeyCode: virtualKeyCode, nativeVirtualKeyCode: virtualKeyCode };
        await cdp.send('Input.dispatchKeyEvent', text === undefined
          ? { type: 'rawKeyDown', ...payload }
          : { type: 'keyDown', ...payload, text, unmodifiedText: text });
        await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', ...payload });
      };
      // 像用户一样改输入框：聚焦 → 全选 → 退格 → 插入文本（受控组件不吃直接写 value）。
      const type = async (value, { enter = false } = {}) => {
        const focused = await evaluate(cdp, `(() => {
          const input = document.querySelector('input[data-skill-search]');
          if (!input) return false;
          input.focus();
          input.select();
          return document.activeElement === input;
        })()`);
        if (!focused) return false;
        await pressKey('Backspace', 'Backspace', 8);
        if (value) await cdp.send('Input.insertText', { text: value });
        if (enter) await pressKey('Enter', 'Enter', 13, '\\r');
        return true;
      };
      try {
        // 1) AND 语义：只含「构建脚本」的那条缺「流程」双字，必须被挡掉。
        const typed = await type('构建流程');
        const searched = await waitFor(snap => snap.names.includes(seed.flow));
        add('键入「构建流程」后出现命中', typed && searched.names.includes(seed.flow),
          `输入=${typed ? 'ok' : '输入框不可聚焦'} · hits=${searched.names.join(' | ') || '无'}`);
        add('结果里没有 e2e-search-script（AND 语义挡掉只含「构建脚本」的那条）',
          !searched.names.includes(seed.script), `hits=${searched.names.join(' | ') || '无'}`);
        add('只命中一条', searched.names.length === 1, `hits=${searched.names.join(' | ') || '无'}`);
        add('摘要文案「N 个命中 · 扫了 N 篇 · 索引重读 N 篇」',
          /^\d+ 个命中 · 扫了 \d+ 篇 · 索引重读 \d+ 篇/.test(searched.summary), searched.summary || '缺摘要');
        add('命中行用 <mark> 高亮查询词「构建流程」',
          searched.marks.length >= 1 && searched.marks.join('').includes('构建流程'),
          `marks=${searched.marks.join(' | ') || '无'}`);

        // 2) 点整条 → 复用页面已有的「选中技能」打开右侧详情：编辑器正文里能读到播种文本。
        const clicked = await clickWithScript(cdp, `
          const hit = document.querySelector('[data-skill-search-hit="${seed.flow}"]');
          if (!hit) return { missing: '检索结果里没有 ${seed.flow}' };
          hit.scrollIntoView({ block: 'center' });
          const rect = hit.getBoundingClientRect();
          const x = Math.round(rect.x + rect.width / 2);
          const y = Math.round(rect.y + rect.height / 2);
          const top = document.elementFromPoint(x, y);
          return { x, y, inside: !!top && (top === hit || hit.contains(top)), hit: top ? (top.className || top.tagName) : '' };
        `);
        const opened = clicked.ok ? await waitFor(snap => snap.detailBody.includes('构建流程')) : { detailBody: '', detailText: '' };
        add('点检索命中能打开右侧详情（正文含「构建流程」）',
          !!clicked.ok && opened.detailBody.includes('构建流程'),
          clicked.ok ? `正文=${opened.detailBody.replace(/\s+/g, ' ').slice(0, 60) || '空'}` : clicked.detail);

        // 3) 清空 → idle 空态，结果容器整个撤掉（不是渲染空列表）。
        await type('');
        const idle = await waitFor(snap => !snap.results && !!snap.idle);
        add('清空查询显示 idle 空态', idle.idle.includes('输入关键词开始搜索'), idle.idle || '缺 idle 空态');
        add('清空查询后结果容器不渲染', !idle.results);

        // 4) 有查询但没命中 → none 空态，文案带回查询词。
        await type('零命中词zzz');
        const none = await waitFor(snap => !!snap.none);
        add('无命中显示 none 空态', none.none.includes('没有匹配「零命中词zzz」的技能'), none.none || '缺 none 空态');
        add('无命中时结果容器不渲染', !none.results);

        // 5) 负向：空输入回车不该发 /api/skills/search。先清 Resource Timing 缓冲，
        //    再看这一小段时间里有没有该路径的资源条目（fetch 一定会留条目）。
        await evaluate(cdp, "performance.clearResourceTimings(); 'cleared'");
        const cleared = await type('', { enter: true });
        await sleep(900); // 盖住 250ms 防抖与 Enter 立即搜两条路径
        const requests = await evaluate(cdp, `performance.getEntriesByType('resource')
          .map(entry => entry.name)
          .filter(name => name.includes('/api/skills/search'))`);
        add('空输入回车不发检索请求（资源条目里没有 /api/skills/search）',
          cleared && Array.isArray(requests) && requests.length === 0,
          `requests=${(requests || []).join(', ') || '无'}`);
        return checks;
      } finally {
        await cleanSearchSkillPair(seed);
      }
    },
  },
  {
    // 技能页窄屏：竖屏手机上左清单 + 右编辑器要让位成上下堆叠，且不能横向溢出。
    // 断言只看布局事实（有没有溢出、两块是否都还在、编辑器是否够高），不看具体技能内容。
    key: 'skills-narrow',
    path: '/skills',
    title: '技能页 · 窄屏（390×844）',
    viewport: { width: 390, height: 844, mobile: true },
    timeout: 20000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const box = node => node ? node.getBoundingClientRect() : null;
      add('技能页骨架存在', !!document.querySelector('.skills-page'));
      add('视口确实被压到 390 宽', window.innerWidth <= 420, 'innerWidth=' + window.innerWidth);
      const doc = document.documentElement;
      add('没有横向溢出（scrollWidth 不超过视口）',
        doc.scrollWidth <= window.innerWidth + 2, 'scrollWidth=' + doc.scrollWidth + ' · innerWidth=' + window.innerWidth);
      // 「描述太短」提示：一行小字也得老实待在视口里——窄屏只截断，不换行、不把整页撑宽。
      // 没有短描述技能时（旧后端 / 后端还没落地）这一条只验整页不溢出，条数 0 在桌面组里单列断言。
      const thin = [...document.querySelectorAll('[data-skill-thin]')];
      const firstThin = thin[0] || null;
      const thinRect = box(firstThin);
      add('「描述太短」提示不导致横向溢出（scrollWidth ≤ innerWidth+2）',
        doc.scrollWidth <= window.innerWidth + 2 && (!thinRect || thinRect.right <= window.innerWidth + 2),
        'scrollWidth=' + doc.scrollWidth + ' · innerWidth=' + window.innerWidth + ' · thin=' + thin.length
        + (thinRect ? ' · firstRight=' + Math.round(thinRect.right) : ''));
      if (firstThin) {
        add('窄屏提示保持单行（nowrap，不用换行撑高）', getComputedStyle(firstThin).whiteSpace === 'nowrap',
          'white-space=' + getComputedStyle(firstThin).whiteSpace + ' · height=' + Math.round(thinRect.height));
      }
      const list = document.querySelector('.skills-list');
      const main = document.querySelector('.skills-main');
      add('清单与编辑器都渲染了', !!list && !!main);
      const lb = box(list); const mb = box(main);
      if (lb && mb) {
        const stacked = mb.top >= lb.bottom - 4 || mb.left <= lb.left + 4;
        add('窄屏下清单与编辑器纵向堆叠', stacked,
          'list=' + Math.round(lb.top) + '/' + Math.round(lb.bottom) + ' · main=' + Math.round(mb.left) + '/' + Math.round(mb.top));
        add('编辑器有可用高度（> 260）', mb.height > 260, 'height=' + Math.round(mb.height));
      } else {
        add('窄屏下清单与编辑器纵向堆叠', false, '缺少 list 或 main');
        add('编辑器有可用高度（> 260）', false, '缺少 list 或 main');
      }
      const items = [...document.querySelectorAll('.skills-item:not(.is-ghost)')];
      add('清单条目可点（至少一条）', items.length >= 1, 'items=' + items.length);
      if (items[0] && !document.querySelector('.skills-item.is-active')) items[0].click();
      add('编辑器里有正文区域', !!document.querySelector('.skills-main textarea, .skills-main .skills-editor'));
      return { checks };
    })()`,
  },
  {
    // 顶栏「N 个描述太短」统计（0.87.0）。`?demo=1` 把前端整页切回 mock：种子里 62 条薄技能
    // （doc-draft / quick-note + 60 条专门翻页的 demo-thin-*），所以这一组不播种、也不 fetch `/api/skills`——
    // demo 下页面读的是 mock，拿真接口的数字来对照只会是两套数据互相打架。
    // 真值只有 DOM 里那两处：顶栏的 `data-skills-thin-summary` 与条目上的 `[data-skill-thin]`；
    // 它们必须逐条数得上，否则就是「统计一套判据、标记另一套判据」。
    key: 'skills-thin-overview',
    path: '/skills?demo=1',
    title: '技能页 · 描述太短概览（demo，顶栏统计与条目标记同口径）',
    timeout: 20000,
    // demo 页面会自动选中 mock 清单第一条并读它的详情（走真接口），临时库里先种出这颗，见 helper 注释。
    before: async ({ base }) => seedDemoSelectedSkill(base),
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail === undefined ? '' : String(detail) });
      const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
      const summaryNodes = [...document.querySelectorAll('[data-skills-thin-summary]')];
      const summary = summaryNodes[0];
      add('顶栏统计只渲染一个', summaryNodes.length === 1, 'nodes=' + summaryNodes.length);
      add('顶栏统计元素存在', !!summary, summary ? 'text=' + clean(summary) : '缺少 .skills-thin-summary');
      const items = [...document.querySelectorAll('.skills-item:not(.is-ghost)')];
      add('清单先加载出了技能（非空才会显示统计）', items.length > 0, 'items=' + items.length);
      const marks = [...document.querySelectorAll('[data-skill-thin]')];
      const markParents = new Set(marks.map(node => node.closest('.skills-item')));
      add('每个薄条目都带标记（标记都挂在清单条目里）', marks.length > 0 && markParents.size === marks.length,
        'marks=' + marks.length + ' · 宿主条目=' + markParents.size);
      const count = summary ? summary.getAttribute('data-skills-thin-summary') : null;
      add('统计数字等于页面上薄标记的个数', count !== null && count === String(marks.length),
        'data-skills-thin-summary=' + count + ' · [data-skill-thin]=' + marks.length);
      add('数字 > 0（demo 种子确实有薄技能）', Number(count) > 0, 'count=' + count);
      const text = clean(summary);
      add('文案说的是「描述」', /描述/.test(text), 'text=' + text);
      add('文案里有条数（3 个描述太短 这种）', new RegExp(count + ' 个描述太短').test(text), 'text=' + text);
      add('文案带判据括注（不到 12 字）', /不到 12 字/.test(text), 'text=' + text);
      // 数字必须和清单里真的薄条目一一对应：逐条数一遍，而不是信顶栏那个 attribute。
      const thinInList = items.filter(item => !!item.querySelector('[data-skill-thin]')).length;
      add('逐条数出来的薄条目数也等于顶栏数字', String(thinInList) === count, 'list=' + thinInList + ' · 顶栏=' + count);
      // 条目标记与「同一条目里没有第二套判据」：标记只出现在数据说薄的条目上，
      // 这里顺手确认标记文本是那句固定人话（不是前端算出来的字符数）。
      add('薄标记文案固定（不带动数字）', marks.every(node => /描述太短/.test(clean(node))), 'sample=' + clean(marks[0]));
      return { checks };
    })()`,
    // 负向（不新增页面状态）：把 mock 的演示布尔整体关掉，再看顶栏改不改口「描述都够长」。
    // 拨开关之后必须逼清单重取一次——`thinCount` 只数手里那份 `items`；点「只看启用」两次
    // 正好触发两次 listSkills（demo 里全部技能都启用，清单内容不变，变的只有薄标记）。
    after: async ({ cdp, seed }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail === undefined ? '' : String(detail) });
      const snapshot = () => evaluate(cdp, `(() => {
        const summary = document.querySelector('[data-skills-thin-summary]');
        const marks = document.querySelectorAll('[data-skill-thin]').length;
        return {
          present: !!summary,
          value: summary ? summary.getAttribute('data-skills-thin-summary') : null,
          text: summary ? (summary.textContent || '').replace(/\\s+/g, ' ').trim() : '',
          marks,
          rows: document.querySelectorAll('.skills-item:not(.is-ghost)').length,
        };
      })()`);
      const toggle = async () => {
        const chip = `[...document.querySelectorAll('.skills-list-bar .skills-chip')].find(node => (node.textContent || '').includes('只看启用'))`;
        const first = await evaluate(cdp, `(() => { const chip = ${chip}; if (chip) chip.click(); return !!chip; })()`);
        if (!first) return false;
        await sleep(250);
        await evaluate(cdp, `(() => { const chip = ${chip}; if (chip) chip.click(); return !!chip; })()`);
        return true;
      };
      const waitUntil = async (predicate, timeout = 12000) => {
        const deadline = Date.now() + timeout;
        let last = null;
        while (Date.now() < deadline) {
          last = await snapshot();
          if (last && predicate(last)) return last;
          await sleep(200);
        }
        return last;
      };
      const before = await snapshot();
      add('负向前置：demo 页面本来有薄技能', !!before && before.marks > 0 && Number(before.value) > 0,
        before ? 'count=' + before.value + ' · marks=' + before.marks : '取不到快照');
      await evaluate(cdp, 'window.__lumenThinSuppressed = true');
      const toggled = await toggle();
      add('能触发清单重取（只看启用 切两下）', toggled, toggled ? '' : '找不到 .skills-chip');
      const none = await waitUntil(state => state && state.present && state.value === '0' && state.marks === 0 && state.rows > 0);
      add('负向：全部够长时顶栏改口「描述都够长」',
        !!none && none.value === '0' && /描述都够长/.test(none.text) && /12 字/.test(none.text),
        none ? 'count=' + none.value + ' · text=' + none.text : '取不到快照');
      add('负向：条目上一颗薄标记都不剩（顶栏与标记同一判据）', !!none && none.marks === 0 && none.rows > 0,
        none ? 'marks=' + none.marks + ' · rows=' + none.rows : '取不到快照');
      // 还原：截图与后续组都该看到 demo 原本的样子。
      await evaluate(cdp, 'window.__lumenThinSuppressed = false');
      await toggle();
      const back = await waitUntil(state => state && Number(state.value) > 0 && state.marks > 0);
      add('还原开关后顶栏回到 demo 的薄条数（截图拍到的是正向状态）',
        !!back && Number(back.value) === back.marks && Number(back.value) > 0,
        back ? 'count=' + back.value + ' · marks=' + back.marks : '取不到快照');
      add('前置的临时详情技能已种进临时库（否则详情那一枪是 404）', !!seed && seed.ok, seed ? seed.detail : '没有播种结果');
      await cleanDemoSelectedSkill(seed);
      return checks;
    },
  },
  {
    // 同一份 demo 数据在 390×844 下：顶栏统计允许折到第二行，但不许把整页撑出横向滚动。
    // 条目上的小字是 nowrap + 省略号，顶栏这条刻意反过来（white-space: normal）——
    // 这条断言就是在守这个差别。
    key: 'skills-thin-narrow',
    path: '/skills?demo=1',
    title: '技能页 · 描述太短概览窄屏（390×844 换行不溢出）',
    viewport: { width: 390, height: 844, mobile: true },
    timeout: 20000,
    // 同上一组：demo 页面读详情走真接口，临时库里先种出第一条技能，组后删掉。
    before: async ({ base }) => seedDemoSelectedSkill(base),
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail === undefined ? '' : String(detail) });
      add('视口确实是 390 宽（<= 420）', window.innerWidth <= 420, 'innerWidth=' + window.innerWidth);
      add('整页没有横向溢出（scrollWidth <= innerWidth + 2）',
        document.documentElement.scrollWidth <= window.innerWidth + 2,
        'scrollWidth=' + document.documentElement.scrollWidth + ' · innerWidth=' + window.innerWidth);
      const summary = document.querySelector('[data-skills-thin-summary]');
      add('窄屏下顶栏统计仍在', !!summary, summary ? '' : '缺少 .skills-thin-summary');
      if (summary) {
        const rect = summary.getBoundingClientRect();
        const style = getComputedStyle(summary);
        add('顶栏统计不越过视口右边界', rect.right <= window.innerWidth + 2,
          'right=' + Math.round(rect.right) + ' · innerWidth=' + window.innerWidth);
        add('顶栏统计自身没有横向溢出（scrollWidth <= clientWidth + 2）',
          summary.scrollWidth <= summary.clientWidth + 2,
          'scrollWidth=' + summary.scrollWidth + ' · clientWidth=' + summary.clientWidth);
        add('窄屏允许换行（white-space 不是 nowrap）', style.whiteSpace !== 'nowrap',
          'white-space=' + style.whiteSpace + ' · height=' + Math.round(rect.height));
        add('宽度被限制在卡片内（max-width 生效）', rect.width <= summary.parentElement.clientWidth + 2,
          'width=' + Math.round(rect.width) + ' · parent=' + Math.round(summary.parentElement.clientWidth));
        const marks = document.querySelectorAll('[data-skill-thin]').length;
        add('窄屏下统计数字仍等于条目标记数',
          summary.getAttribute('data-skills-thin-summary') === String(marks),
          'count=' + summary.getAttribute('data-skills-thin-summary') + ' · marks=' + marks);
      }
      return { checks };
    })()`,
    // 这一组只看布局，收尾只负责把临时技能删掉（下一组要看到干净的分母）。
    after: async ({ seed }) => {
      await cleanDemoSelectedSkill(seed);
      return [{ name: '收尾：临时详情技能已删除', pass: !!seed && seed.ok, detail: seed ? seed.detail : '没有播种结果' }];
    },
  },
  {
    // 技能检索的窄屏组：390×844 下搜索出结果，摘要与索引底栏要能换行、整页仍不横向溢出。
    // 单独成组（而不是塞进 skills-narrow）：检索要有命中才看得到摘要，得有自己的一份中文播种。
    key: 'skills-search-narrow',
    path: '/skills',
    title: '技能检索 · 窄屏（390×844 换行不溢出）',
    viewport: { width: 390, height: 844, mobile: true },
    timeout: 25000,
    before: async ({ base }) => seedSearchSkillPair(base),
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const panel = document.querySelector('.skills-search-panel');
      const input = document.querySelector('input[data-skill-search]');
      const stats = document.querySelector('[data-skill-index-stats]');
      add('窄屏下检索面板渲染了', !!panel);
      add('窄屏下检索输入框可聚焦', !!input);
      add('窄屏下索引底栏有数字', !!stats && /\\d+/.test(stats.textContent || ''),
        stats ? (stats.textContent || '').replace(/\\s+/g, ' ').trim() : '缺底栏');
      if (panel) {
        const rect = panel.getBoundingClientRect();
        add('窄屏下检索面板不超出视口', rect.right <= window.innerWidth + 2,
          'right=' + Math.round(rect.right) + ' · innerWidth=' + window.innerWidth);
      }
      add('窄屏下没有横向溢出（scrollWidth 不超过视口）',
        document.documentElement.scrollWidth <= window.innerWidth + 2,
        'scrollWidth=' + document.documentElement.scrollWidth + ' · innerWidth=' + window.innerWidth);
      return { checks };
    })()`,
    after: async ({ cdp, seed }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail == null ? '' : String(detail) });
      if (!seed || !seed.ok) {
        add('窄屏播种两条中文技能', false, seed ? seed.detail : '没有播种结果');
        return checks;
      }
      const snapshot = () => evaluate(cdp, `(() => {
        const input = document.querySelector('input[data-skill-search]');
        const hits = [...document.querySelectorAll('[data-skill-search-hit]')];
        const summary = document.querySelector('[data-skill-search-summary]');
        const stats = document.querySelector('[data-skill-index-stats]');
        const range = node => {
          if (!node) return null;
          const rect = node.getBoundingClientRect();
          return { left: Math.round(rect.left), right: Math.round(rect.right), height: Math.round(rect.height) };
        };
        const wrap = node => node ? getComputedStyle(node).flexWrap : '';
        return {
          results: !!document.querySelector('[data-skill-search-results]'),
          names: hits.map(node => node.getAttribute('data-skill-search-hit')),
          summary: summary ? (summary.textContent || '').replace(/\\s+/g, ' ').trim() : '',
          stats: stats ? (stats.textContent || '').replace(/\\s+/g, ' ').trim() : '',
          summaryBox: range(summary),
          statsBox: range(stats),
          summaryWrap: wrap(summary),
          statsWrap: wrap(stats),
          docWidth: document.documentElement.scrollWidth,
          innerWidth: window.innerWidth,
          hitRight: hits.length ? Math.round(Math.max(...hits.map(node => node.getBoundingClientRect().right))) : 0,
        };
      })()`);
      const waitFor = async (predicate, timeout = 9000) => {
        const deadline = Date.now() + timeout;
        let snap = await snapshot();
        while (Date.now() < deadline) {
          if (predicate(snap)) return snap;
          await sleep(200);
          snap = await snapshot();
        }
        return snap;
      };
      const type = async value => {
        const focused = await evaluate(cdp, `(() => {
          const input = document.querySelector('input[data-skill-search]');
          if (!input) return false;
          input.focus();
          input.select();
          return document.activeElement === input;
        })()`);
        if (!focused) return false;
        for (const phase of ['rawKeyDown', 'keyUp']) {
          await cdp.send('Input.dispatchKeyEvent', {
            type: phase, key: 'Backspace', code: 'Backspace', windowsVirtualKeyCode: 8, nativeVirtualKeyCode: 8,
          });
        }
        if (value) await cdp.send('Input.insertText', { text: value });
        return true;
      };
      try {
        const typed = await type('构建流程');
        const snap = await waitFor(state => state.names.includes(seed.flow));
        add('窄屏下键入「构建流程」出命中', typed && snap.names.includes(seed.flow),
          `输入=${typed ? 'ok' : '输入框不可聚焦'} · hits=${snap.names.join(' | ') || '无'}`);
        add('窄屏下只命中一条（AND 语义没被丢）', snap.names.length === 1, `hits=${snap.names.join(' | ') || '无'}`);
        add('窄屏下摘要文案完整', /^\d+ 个命中 · 扫了 \d+ 篇 · 索引重读 \d+ 篇/.test(snap.summary), snap.summary || '缺摘要');
        add('窄屏摘要可换行（flex-wrap: wrap）', snap.summaryWrap === 'wrap', `flex-wrap=${snap.summaryWrap || '无'}`);
        add('窄屏索引底栏可换行（flex-wrap: wrap）', snap.statsWrap === 'wrap', `flex-wrap=${snap.statsWrap || '无'}`);
        const inside = box => !!box && box.left >= -2 && box.right <= snap.innerWidth + 2;
        add('窄屏摘要与底栏都没越出视口', inside(snap.summaryBox) && inside(snap.statsBox),
          `summary=${JSON.stringify(snap.summaryBox)} · stats=${JSON.stringify(snap.statsBox)} · innerWidth=${snap.innerWidth}`);
        add('窄屏命中卡不越出视口', snap.hitRight <= snap.innerWidth + 2, `hitRight=${snap.hitRight} · innerWidth=${snap.innerWidth}`);
        add('窄屏出结果后整页仍无横向溢出', snap.docWidth <= snap.innerWidth + 2,
          'scrollWidth=' + snap.docWidth + ' · innerWidth=' + snap.innerWidth);
        return checks;
      } finally {
        await cleanSearchSkillPair(seed);
      }
    },
  },
  {
    // 技能使用台账（桌面）：左栏每条技能下面都要有一行小字说明这 7 天有没有被用上。
    // 播种的两条从来没被挑中 / 检索 / 读过，所以断言点是「直说没被用上」而不是「三个计数都是 0」；
    // 接口本身在 after 里单独 GET 一次，验 200 + totals 四键（列表里看不到合计）。
    key: 'skills-usage',
    path: '/skills',
    title: '技能使用台账 · 桌面（没被用上也要标出来）',
    timeout: 25000,
    before: async ({ base }) => seedUsageSkills(base),
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
      const names = ${JSON.stringify(USAGE_SKILL_NAMES)};
      const rows = [...document.querySelectorAll('.skills-item:not(.is-ghost)')];
      const find = name => rows.find(node => clean(node.querySelector('.skills-item-head b')) === name);
      const lines = names.map(name => {
        const row = find(name);
        const usage = row ? row.querySelector('.skills-item-usage') : null;
        return { name, row: !!row, text: clean(usage), state: usage ? usage.getAttribute('data-skill-usage') : null };
      });
      add('左栏出现两条播种技能', lines.every(line => line.row),
        lines.map(line => line.name + '=' + (line.row ? '有' : '无')).join(' · '));
      add('两行都标出「7 天：没被用上」', lines.every(line => line.text === '7 天：没被用上'),
        lines.map(line => line.name + '：' + (line.text || '（还没有台账小字）')).join(' | '));
      add('台账小字的 data-skill-usage 是 unused', lines.every(line => line.state === 'unused'),
        lines.map(line => line.name + '=' + (line.state ?? '无')).join(' · '));
      // 0.89.0 多出来的「挡掉」列：表头得真的在表头行里（不是靠某处写了两个字），
      // 每个数据行也得有自己的格子。这一组跑的是**全新实例**：台账里一条 blocked 都没有
      // （0.89.0 之前的后端更是连这个字段都不给），两种情况下这一列都必须是「—」而不是「0」，
      // 解释句也不该出现——顺带把「undefined 不崩」钉在真实 DOM 上。
      const ledger = document.querySelector('[data-skill-usage-ledger]');
      add('台账表格出现', !!ledger, ledger ? '有 [data-skill-usage-ledger]' : '没有台账表格');
      const head = document.querySelector('th[data-skill-usage-blocked]');
      add('表头有「挡掉」这一列', !!head && clean(head) === '挡掉',
        head ? '文本=' + clean(head) : '没有 th[data-skill-usage-blocked]');
      const bodyRows = ledger ? [...ledger.querySelectorAll('tbody tr')] : [];
      const cells = bodyRows.map(row => row.querySelector('td[data-skill-usage-row-blocked]'));
      add('每一行都有「挡掉」格子', bodyRows.length > 0 && cells.every(Boolean),
        bodyRows.length + ' 行 · 缺格子 ' + cells.filter(node => !node).length + ' 个');
      const texts = cells.map(node => clean(node));
      // 老后端：items 里没有 blocked 字段 → 前端按 0 处理。「—」是「这里没有数」，
      // 写成「0」就等于替后端宣称「一次都没挡过」，而前端此刻根本不知道。
      add('没有挡掉记录时（blocked 为 0 或字段缺失）「挡掉」显示「—」而不是 0',
        texts.length > 0 && texts.every(text => text === '—'),
        texts.length ? texts.slice(0, 6).join(' ') + (texts.length > 6 ? ' …' : '') : '没有数据行');
      add('没有挡掉记录时 totals.blocked 默认 0（解释句不渲染）',
        !document.querySelector('[data-skill-usage-blocked-hint]')
        && ledger && ledger.getAttribute('data-skill-usage-blocked-total') === '0',
        ledger ? 'data-skill-usage-blocked-total=' + ledger.getAttribute('data-skill-usage-blocked-total')
          + ' · hint=' + (document.querySelector('[data-skill-usage-blocked-hint]') ? '在' : '无') : '没有台账表格');
      // 0.90.0：台账时间窗可切 1 / 7 / 30 天。静态部分是「三颗都在、默认档是 7、当前档的两个标记
      // 同时成立」——aria-pressed 给读屏，data-active 给断言和样式；两者不一致就是真的坏了。
      const chips = [...document.querySelectorAll('[data-skill-usage-days]')];
      const chipOf = key => chips.find(node => node.getAttribute('data-skill-usage-days') === String(key)) || null;
      const chipView = key => {
        const node = chipOf(key);
        return node ? {
          text: clean(node),
          pressed: node.getAttribute('aria-pressed'),
          active: node.getAttribute('data-active'),
          disabled: node.disabled === true,
        } : null;
      };
      const three = [1, 7, 30].map(chipView);
      add('台账标题行有三档时间窗（1 / 7 / 30 天）',
        three.every(view => view)
        && three[0].text === '1 天' && three[1].text === '7 天' && three[2].text === '30 天',
        chips.length ? chips.map(node => node.getAttribute('data-skill-usage-days') + '=' + clean(node)).join(' · ')
          : '一颗都没有');
      add('三档装在标题行里（不是在卡片外面）',
        chips.length === 3 && chips.every(node => ledger && ledger.querySelector('.skills-usage-head').contains(node)),
        chips.length ? 'chip 数=' + chips.length : '没有 chip');
      const defaultChip = chipView(7);
      add('默认档是 7 天（aria-pressed="true" 且 data-active="true"）',
        !!defaultChip && defaultChip.pressed === 'true' && defaultChip.active === 'true',
        defaultChip ? 'pressed=' + defaultChip.pressed + ' · active=' + defaultChip.active : '没有 7 天那颗');
      add('另外两档默认不选中',
        [1, 30].every(key => { const view = chipView(key); return view && view.pressed === 'false' && view.active === 'false'; }),
        [1, 30].map(key => { const view = chipView(key); return key + '天 pressed=' + (view ? view.pressed : '缺'); }).join(' · '));
      // 进入页面时 URL 上没有 usageDays，默认档回落 7：档位只认 URL 一处，不该在自己身上写死并留在地址栏。
      add('默认档不往 URL 里写 usageDays',
        !new URLSearchParams(location.search).has('usageDays'), 'search=' + (location.search || '（空）'));
      return { checks };
    })()`,
    after: async ({ cdp, seed }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail == null ? '' : String(detail) });
      const waitFor = async (script, tries = 40, gap = 150) => {
        for (let attempt = 0; attempt < tries; attempt += 1) {
          const value = await evaluate(cdp, script);
          if (value) return value;
          await sleep(gap);
        }
        return null;
      };
      if (!seed || !seed.ok) add('播种台账技能（两条做台账 + 一条专门做「冷」）', false, seed ? seed.detail : '没有播种结果');
      else {
        try {
          const response = await fetch(`${seed.base}/api/skills/usage?days=7`);
          const body = await response.json().catch(() => null);
          add('GET /api/skills/usage?days=7 返回 200', response.status === 200, `HTTP ${response.status}`);
          const totals = body && body.totals ? body.totals : {};
          const keys = ['picked', 'searched', 'read', 'skills'];
          add('totals 四键齐全且都是数字', keys.every(key => typeof totals[key] === 'number'),
            keys.map(key => `${key}=${typeof totals[key] === 'number' ? totals[key] : '缺'}`).join(' · '));
          // 0.89.0 的 `blocked` 在两个位置各出现一次。这里只断言「数字或缺失」：
          // 缺失就是 0.89.0 之前的后端，前端按 0 处理并显示「—」（页面那条断言已经在表达式里钉过），
          // 所以缺失不该被算成失败——但也必须把「这次是哪一种」写进 detail，免得以后看不出断言在测谁。
          add('totals.blocked 是数字或缺失（缺失=旧后端，页面落「—」）',
            totals.blocked === undefined || typeof totals.blocked === 'number',
            totals.blocked === undefined ? '缺失 → 整列「—」' : 'blocked=' + totals.blocked);
          add('items 是数组', !!body && Array.isArray(body.items), body ? typeof body.items : '没有响应体');
          const blockedBad = (body && Array.isArray(body.items) ? body.items : [])
            .filter(item => item && item.blocked !== undefined && typeof item.blocked !== 'number');
          add('items[].blocked 是数字或缺失（不会把 undefined 当数字用）', blockedBad.length === 0,
            blockedBad.length ? blockedBad.slice(0, 4).map(item => item.skill).join(' | ') : '全部合规');
          // 刚建出来、从没被用过的技能不该出现在台账里（totals 也不该把它们算进去）。
          const used = (body && Array.isArray(body.items) ? body.items : []).map(item => item && item.skill);
          add('没被用过的技能不出现在台账里', seed.names.every(name => !used.includes(name)),
            used.length ? used.join(' | ') : '（items 为空）');
        } catch (error) {
          add('GET /api/skills/usage?days=7 可访问', false, String(error && error.message ? error.message : error));
        }
      }
      // ---- 0.90.0：台账时间窗（1 / 7 / 30 天）----
      // 判「切过去了」要三条独立证据，缺一条都不算：
      //   ① 网络层：又发了一次台账请求，days 是新档、offset 归零；
      //   ② DOM：当前档那颗 aria-pressed="true"、别的变 false，左栏小字摘要换成「N 天：」，
      //      台账标题与复盘条的「最近 N 天」一起换（这些以前都写死 7）；
      //   ③ 地址栏：?usageDays=N。
      // 只看 ① 会漏掉「请求发了 UI 没跟上」，只看 ② 会漏掉「UI 换了却还在用旧数据」。
      // 网络断言不靠前后差集：某档的首页请求（days=N + 不带 thinOnly）在整份资源计时里只可能有一条，
      // 直接轮询等它出现就够——差集反而会被「上一个动作的请求晚半步才落进缓冲区」咬到，
      // 那是测试自己的竞态，不是页面的问题。
      const usageUrls = async () => (await evaluate(cdp, `performance.getEntriesByType('resource')
        .map(entry => entry.name)
        .filter(name => name.includes('/api/skills/usage'))`)) || [];
      const waitUsageUrl = async (match, tries = 50, gap = 150) => {
        for (let attempt = 0; attempt < tries; attempt += 1) {
          const found = (await usageUrls()).filter(match);
          if (found.length) return found;
          await sleep(gap);
        }
        return null;
      };
      const isDays = (url, days) => new RegExp('[?&]days=' + days + '(&|$)').test(url);
      const isOffsetZero = url => /[?&]offset=0(&|$)/.test(url);
      const isThin = url => /[?&]thinOnly=1(&|$)/.test(url);
      const pageUrl = (url, days) => isDays(url, days) && isOffsetZero(url) && !isThin(url);
      const ledgerState = async () => evaluate(cdp, `(() => {
        const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
        const view = key => {
          const node = document.querySelector('button[data-skill-usage-days="' + key + '"]');
          if (!node) return null;
          return { text: clean(node), pressed: node.getAttribute('aria-pressed'),
            active: node.getAttribute('data-active'), disabled: node.disabled === true };
        };
        const review = document.querySelector('[data-skill-review]');
        return {
          days: ['1', '7', '30'].map(view),
          url: location.search,
          title: clean(document.querySelector('.skills-usage-title')),
          reviewLead: review ? clean(review.querySelector('.skill-review-lead')) : null,
          summary: [...document.querySelectorAll('.skills-item [data-skill-usage]')].map(clean),
          error: (() => { const node = document.querySelector('[data-skill-usage-error]'); return node ? clean(node) : null; })(),
          gaps: document.querySelectorAll('[data-skill-review] [data-skill-gap]').length,
          more: !!document.querySelector('[data-skill-review-more]'),
        };
      })()`);
      /** 点某颗档位 chip（真鼠标事件：chip 在卡片标题行右侧，可能不在视口里）。 */
      const clickDays = async days => clickWithScript(cdp, `
        const button = document.querySelector('button[data-skill-usage-days="${days}"]');
        if (!button) return { missing: '找不到 ' + ${JSON.stringify(String(days))} + ' 天那颗 chip' };
        button.scrollIntoView({ block: 'center' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.left + rect.width / 2);
        const y = Math.round(rect.top + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      /** 等到「这颗 chip 选中 + 摘要全换成 N 天：+ 按钮不再 disabled + 复盘条同档」，返回那一刻的快照。 */
      const waitDays = async (days, tries = 60, gap = 150) => {
        for (let attempt = 0; attempt < tries; attempt += 1) {
          const snap = await ledgerState();
          const chip = snap && snap.days[['1', '7', '30'].indexOf(String(days))];
          if (chip && chip.pressed === 'true' && chip.active === 'true' && !chip.disabled
            && snap.summary.length > 0 && snap.summary.every(text => text.startsWith(days + ' 天：'))
            && (!snap.reviewLead || snap.reviewLead.includes(days + ' 天'))) return snap;
          await sleep(gap);
        }
        return null;
      };
      const defaultSnap = await ledgerState();
      add('默认档是 7 天（aria-pressed="true" 且 data-active="true"，另外两档 false）',
        !!defaultSnap && !!defaultSnap.days[1]
        && defaultSnap.days[1].pressed === 'true' && defaultSnap.days[1].active === 'true'
        && !!defaultSnap.days[0] && defaultSnap.days[0].pressed === 'false' && defaultSnap.days[0].active === 'false'
        && !!defaultSnap.days[2] && defaultSnap.days[2].pressed === 'false' && defaultSnap.days[2].active === 'false',
        defaultSnap ? defaultSnap.days.map(chip => (chip ? chip.text + ' pressed=' + chip.pressed + '/active=' + chip.active : '缺')).join(' · ') : '没读到 chip');
      // ---- 切到 30 天 ----
      const clickThirty = await clickDays(30);
      const snapThirty = await waitDays(30);
      const thirtyHit = await waitUsageUrl(url => pageUrl(url, 30));
      add('点 30 天：又发了一次台账请求，且 days=30、offset 归零',
        !!thirtyHit, thirtyHit ? thirtyHit.join(' | ') : `等不到 days=30&offset=0 的请求（点击${clickThirty.ok ? '成功' : '失败：' + clickThirty.detail}）`);
      add('点 30 天：这一下只重拉首页数据（没顺手拉薄筛）',
        !!thirtyHit && !(await usageUrls()).some(url => isThin(url) && isDays(url, 30)),
        (await usageUrls()).join(' | ') || '（没抓到 URL）');
      add('点 30 天：30 天那颗 aria-pressed="true"、7 天那颗变 false',
        !!snapThirty && snapThirty.days[2].pressed === 'true' && snapThirty.days[2].active === 'true'
        && snapThirty.days[1].pressed === 'false',
        snapThirty ? snapThirty.days.map(chip => chip.text + '→' + chip.pressed + '/' + chip.active).join(' · ') : '30 天那颗始终没选中');
      add('点 30 天：左栏小字摘要变成「30 天：…」（不是写死的 7 天）',
        !!snapThirty && snapThirty.summary.every(text => text.startsWith('30 天：')),
        snapThirty ? snapThirty.summary.join(' | ') || '（没有摘要）' : '没等到 30 天态');
      add('点 30 天：台账标题跟着换成「最近 30 天用过的…」',
        !!snapThirty && /^最近 30 天用过的/.test(snapThirty.title) && !snapThirty.title.includes('7 天'),
        snapThirty ? snapThirty.title : '没读到标题');
      add('点 30 天：复盘条（若有）也不再写死 7 天',
        !!snapThirty && (snapThirty.reviewLead == null || (snapThirty.reviewLead.includes('30 天') && !snapThirty.reviewLead.includes('7 天'))),
        snapThirty ? String(snapThirty.reviewLead) : '没读到复盘条');
      add('点 30 天：URL 记住档位（?usageDays=30）',
        !!snapThirty && /[?&]usageDays=30(&|$)/.test(snapThirty.url),
        snapThirty ? 'search=' + (snapThirty.url || '（空）') : '没等到 30 天态');
      add('切档期间没有冒出错误行（旧数据留着，没有退回空表）',
        !!snapThirty && !snapThirty.error, snapThirty ? String(snapThirty.error) : '没等到 30 天态');
      // ---- 刷新：档位只认 URL 一处，刷新后必须还是 30 天，且首屏请求就带 days=30 ----
      // 整页重载会清空资源计时，所以刷新后的缓冲区里只有新文档发出的请求，直接断言即可。
      await cdp.send('Page.reload', { ignoreCache: false }).catch(() => {});
      await waitForDom(cdp, 10000);
      const snapReload = await waitDays(30, 80);
      const reloadUrls = await usageUrls();
      add('刷新后仍是 30 天：chip 选中且摘要仍是「30 天：…」',
        !!snapReload && snapReload.days[2].pressed === 'true'
        && snapReload.summary.every(text => text.startsWith('30 天：')),
        snapReload ? snapReload.days.map(chip => chip.text + '→' + chip.pressed).join(' · ') + ' ‖ ' + snapReload.summary.join(' | ') : '刷新后回到默认档了');
      add('刷新后 URL 里仍是 usageDays=30',
        !!snapReload && /[?&]usageDays=30(&|$)/.test(snapReload.url),
        snapReload ? 'search=' + (snapReload.url || '（空）') : '没等到 30 天态');
      add('刷新后首屏请求就是 days=30（不是先拉 7 再改）',
        reloadUrls.some(url => pageUrl(url, 30)) && !reloadUrls.some(url => pageUrl(url, 7)),
        reloadUrls.length ? reloadUrls.join(' | ') : '刷新后没有台账请求');
      // ---- 薄筛（复盘条）在 30 天档下：窗口得带进第二个请求，不是写死 7 ----
      const thinFilter = await clickWithScript(cdp, `
        const button = document.querySelector('[data-skill-review-thin]');
        if (!button) return { missing: '这一组没有复盘条的薄筛（薄缺口为 0，复盘条不渲染）' };
        button.scrollIntoView({ block: 'center', inline: 'center' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.left + rect.width / 2);
        const y = Math.round(rect.top + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      // 翻页的前提：复盘条出现第二页按钮（薄缺口 > 50）。翻一页再切档，
      // 才能验「切档把已翻页的名单清空、复盘列表回到第一页」——不然这条断言只是换个说法说 offset=0。
      let pagedFrom = 0;
      let pagedTo = 0;
      if (thinFilter.ok) {
        const thinHit = await waitUsageUrl(url => isThin(url) && isDays(url, 30));
        add('30 天档下打开薄筛：第二个请求也带 days=30（窗口不是写死的 7）',
          !!thinHit && thinHit.every(isOffsetZero),
          thinHit ? thinHit.join(' | ') : '等不到 days=30 且 thinOnly=1 的请求');
        const thinSnap = await waitFor(`(() => {
          const button = document.querySelector('[data-skill-review-thin]');
          if (!button || button.getAttribute('aria-pressed') !== 'true') return null;
          return { gaps: document.querySelectorAll('[data-skill-review] [data-skill-gap]').length,
            more: !!document.querySelector('[data-skill-review-more]') };
        })()`, 60, 150);
        if (thinSnap && thinSnap.more) {
          const paged = await clickWithScript(cdp, `
            const button = document.querySelector('[data-skill-review-more]');
            if (!button) return { missing: '翻页按钮不见了' };
            button.scrollIntoView({ block: 'center', inline: 'center' });
            const rect = button.getBoundingClientRect();
            const x = Math.round(rect.left + rect.width / 2);
            const y = Math.round(rect.top + rect.height / 2);
            const hit = document.elementFromPoint(x, y);
            return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
              hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
          const pagedSnap = await waitFor(`(() => {
            const rows = document.querySelectorAll('[data-skill-review] [data-skill-gap]').length;
            return rows > ${thinSnap.gaps} ? { rows } : null;
          })()`, 60, 150);
          pagedFrom = thinSnap.gaps;
          pagedTo = pagedSnap ? pagedSnap.rows : 0;
          add('薄筛选到第二页（「切档回第一页」的前提）', paged.ok && !!pagedSnap,
            `第一页 ${thinSnap.gaps} 颗 → 翻页后 ${pagedTo || '没变'} 颗（点击${paged.ok ? '成功' : '失败：' + paged.detail}）`);
        }
      } else {
        add('30 天档下打开薄筛：第二个请求也带 days=30（窗口不是写死的 7）', true,
          '这一组实例的薄缺口为 0 → 复盘条不渲染、没有薄筛可点（窗口传播由 0.85 那一组自己验）');
      }
      // ---- 切回 1 天 ----
      const clickOne = await clickDays(1);
      const snapOne = await waitDays(1);
      const oneHit = await waitUsageUrl(url => pageUrl(url, 1));
      add('切回 1 天：请求带 days=1 且 offset 归零（不是拿 30 天的 offset 去续）',
        !!oneHit, oneHit ? oneHit.join(' | ') : `等不到 days=1&offset=0 的请求（点击${clickOne.ok ? '成功' : '失败：' + clickOne.detail}）`);
      add('切回 1 天：左栏摘要变回「1 天：…」、URL 变 usageDays=1',
        !!snapOne && snapOne.summary.every(text => text.startsWith('1 天：')) && /[?&]usageDays=1(&|$)/.test(snapOne.url),
        snapOne ? snapOne.summary.join(' | ') + ' ‖ search=' + (snapOne.url || '（空）') : '没等到 1 天态');
      add('切回 1 天：台账标题变回「最近 1 天用过的…」',
        !!snapOne && /^最近 1 天用过的/.test(snapOne.title) && !snapOne.title.includes('7 天'),
        snapOne ? snapOne.title : '没读到标题');
      add('切回 1 天：复盘条（若有）也跟着换成 1 天',
        !!snapOne && (snapOne.reviewLead == null || (snapOne.reviewLead.includes('1 天') && !snapOne.reviewLead.includes('30 天'))),
        snapOne ? String(snapOne.reviewLead) : '没等到 1 天态');
      if (pagedTo > pagedFrom) {
        add('切回 1 天：已翻页的名单被清空、复盘列表回到第一页',
          !!snapOne && snapOne.gaps <= 50,
          snapOne ? '切档后 ' + snapOne.gaps + ' 颗（翻页时是 ' + pagedTo + ' 颗，第二页那 ' + (pagedTo - pagedFrom) + ' 颗没续在后面）' : '没等到 1 天态');
      } else {
        add('切回 1 天：已翻页的名单被清空、复盘列表回到第一页', !!snapOne && snapOne.gaps <= 50 && !snapOne.more,
          snapOne ? '这一组薄缺口不足一页（本来就在第一页：' + snapOne.gaps + ' 颗、'
            + (snapOne.more ? '还有下一页' : '没有下一页') + '），offset 归零由上面那条请求断言钉住' : '没等到 1 天态');
      }

      // ---- 0.91.0：冷技能（当前窗口内「挑中 / 检索 / 读 / 挡掉」四项全 0）----
      // 判据是**「名字不在 /api/skills/usage 的 items 里」**，所以断言必须在同屏做对照：
      //   · e2e-idle-gamma 从建出来就没有任何事件 → 必须带 data-skill-idle="1" + 「没被用过」；
      //   · e2e-demo 被播种回合挑中过 → 台账里有它的行 → **不许**带这个属性。
      // 只验「有标记」会把「每条都标上」也判成通过，那是这个功能最坏的样子。
      const idleState = async () => evaluate(cdp, `(() => {
        const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
        const rows = [...document.querySelectorAll('.skills-item:not(.is-ghost)')];
        const nameOf = node => clean(node.querySelector('.skills-item-head b'));
        const markOf = node => node.querySelector('.skills-item-idle');
        const usageOf = node => {
          const line = node.querySelector('[data-skill-usage]');
          return line ? line.getAttribute('data-skill-usage') : null;
        };
        const button = document.querySelector('button[data-skills-idle-only]');
        return {
          names: rows.map(nameOf),
          idle: rows.filter(node => node.getAttribute('data-skill-idle') === '1').map(node => ({
            name: nameOf(node),
            mark: clean(markOf(node)),
            title: markOf(node) ? markOf(node).getAttribute('title') : null,
          })),
          used: rows.filter(node => usageOf(node) === 'used').map(node => ({
            name: nameOf(node),
            idleAttr: node.getAttribute('data-skill-idle'),
            mark: !!markOf(node),
          })),
          button: button ? {
            text: clean(button),
            pressed: button.getAttribute('aria-pressed'),
            disabled: button.disabled === true,
            count: button.getAttribute('data-skills-idle-count'),
          } : null,
          empty: clean(document.querySelector('.skills-idle-empty')),
          url: location.search,
        };
      })()`);
      const clickIdleOnly = () => clickWithScript(cdp, `
        const button = document.querySelector('button[data-skills-idle-only]');
        if (!button) return { missing: '找不到「只看没被用过的」开关' };
        if (button.disabled) return { missing: '开关是 disabled 的（台账还没回来，或冷技能为 0）' };
        button.scrollIntoView({ block: 'center' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.left + rect.width / 2);
        const y = Math.round(rect.top + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      // 等「台账到手 + 开关可点 + 至少一条冷的」：标记本身就是「台账到手」的证据（加载中一律不标）。
      const idleReady = await waitFor(`(() => {
        const button = document.querySelector('button[data-skills-idle-only]');
        if (!button || button.disabled === true) return null;
        const rows = [...document.querySelectorAll('.skills-item:not(.is-ghost)')];
        return rows.some(node => node.getAttribute('data-skill-idle') === '1') ? true : null;
      })()`, 60, 150);
      const idleBefore = await idleState();
      add('0.91 台账到手后「只看没被用过的」开关可点（加载中不标，所以它必须等到有冷技能）',
        !!idleReady, idleBefore && idleBefore.button
          ? '文案=' + JSON.stringify(idleBefore.button.text) + ' · disabled=' + idleBefore.button.disabled
            + ' · data-skills-idle-count=' + idleBefore.button.count
          : '页面上没有 button[data-skills-idle-only]');
      const idleRow = idleBefore ? idleBefore.idle.find(row => row.name === seed.idle) : null;
      add('0.91 播种的冷技能（从没被搜/读/挑中）带 data-skill-idle="1" 和「没被用过」',
        !!idleRow && idleRow.mark === '没被用过',
        idleRow ? seed.idle + ' → data-skill-idle="1" · 标记=' + JSON.stringify(idleRow.mark)
          : '左栏没有 ' + (seed ? seed.idle : '(没有播种结果)') + ' 这颗，或它没被标冷；冷名单='
          + (idleBefore ? idleBefore.idle.map(row => row.name).join(' | ') || '（空）' : '没读到'));
      // title 是「判据」的落点：只说「没被用过」会被读成「刚建出来」，得把窗口与四项说明白。
      add('0.91 冷标记的 title 说清「当前 N 天内：没被挑中、没被检索、没被读过」',
        !!idleRow && typeof idleRow.title === 'string'
        && idleRow.title.includes('天内') && idleRow.title.includes('没被挑中') && idleRow.title.includes('没被检索') && idleRow.title.includes('没被读过'),
        idleRow ? String(idleRow.title) : '没有冷标记可读');
      const idleN = idleBefore ? idleBefore.idle.length : 0;
      const idleDigits = idleBefore && idleBefore.button ? (idleBefore.button.text.match(/\d+/) || [null])[0] : null;
      add('0.91 开关文案里的 N 与实际冷技能条数一致',
        !!idleBefore && !!idleBefore.button && Number(idleDigits) === idleN && idleN > 0
        && idleBefore.button.text === `只看没被用过的 ${idleN} 个`
        && idleBefore.button.count === String(idleN),
        idleBefore && idleBefore.button
          ? '文案=' + JSON.stringify(idleBefore.button.text) + ' · 文案里的 N=' + idleDigits
            + ' · DOM 里 data-skill-idle="1" 的条数=' + idleN + ' · data-skills-idle-count=' + idleBefore.button.count
          : '没有开关');
      // 反面：有过事件的技能（台账里有行 → data-skill-usage="used"）绝不能带这个属性。
      // 「有没有属性」而不是「值等不等于 0」——属性只在冷的时候写，这样断言验的是判据本身。
      add('0.91 有过事件的技能没有 data-skill-idle（不是每条都标）',
        !!idleBefore && idleBefore.used.length > 0
        && idleBefore.used.every(row => row.idleAttr === null && row.mark === false)
        && idleBefore.used.length + idleN === idleBefore.names.length,
        idleBefore
          ? '用过的 ' + idleBefore.used.length + ' 条（' + idleBefore.used.map(row => row.name + '→idle=' + String(row.idleAttr)).join(' | ')
            + '）· 冷 ' + idleN + ' 条 · 合计 ' + idleBefore.names.length + ' 条'
          : '没读到左栏');
      // ---- 打开「只看没被用过的」----
      const idleOn = await clickIdleOnly();
      const idleFiltered = await waitFor(`(() => {
        const button = document.querySelector('button[data-skills-idle-only]');
        if (!button || button.getAttribute('aria-pressed') !== 'true') return null;
        const rows = [...document.querySelectorAll('.skills-item:not(.is-ghost)')];
        if (!rows.length) return null;
        if (!rows.every(node => node.getAttribute('data-skill-idle') === '1')) return null;
        return { rows: rows.length };
      })()`, 60, 150);
      const idleAfterOn = await idleState();
      add('0.91 点开关：左栏只剩冷技能', !!idleFiltered && !!idleAfterOn
        && idleAfterOn.names.length === idleN && idleAfterOn.names.length + idleAfterOn.used.length === idleN,
        `点击${idleOn.ok ? '成功（' + idleOn.spot.x + ',' + idleOn.spot.y + '）' : '失败：' + idleOn.detail}`
        + ' · 筛后 ' + (idleAfterOn ? idleAfterOn.names.length : '?') + ' 条（冷 ' + idleN
        + ' 条）· 名单=' + (idleAfterOn ? idleAfterOn.names.join(' | ') : '没读到'));
      add('0.91 点开关：URL 带 idleOnly=1，且既有 usageDays=1 没被丢掉',
        !!idleAfterOn && /[?&]idleOnly=1(&|$)/.test(idleAfterOn.url) && /[?&]usageDays=1(&|$)/.test(idleAfterOn.url),
        idleAfterOn ? 'search=' + (idleAfterOn.url || '（空）') : '没读到 URL');
      // 切档不能把开关丢掉（两个参数各自读写、互不覆盖）：换到 30 天，`idleOnly=1` 得活着。
      const idleClickDays = await clickDays(30);
      const idleDaysThirty = await waitFor(`(() => {
        if (!/[?&]idleOnly=1(&|$)/.test(location.search)) return null;
        if (!/[?&]usageDays=30(&|$)/.test(location.search)) return null;
        const rows = [...document.querySelectorAll('.skills-item:not(.is-ghost)')];
        if (!rows.length) return null;
        return rows.every(node => node.getAttribute('data-skill-idle') === '1') ? { search: location.search } : null;
      })()`, 60, 150);
      add('0.91 筛选中切档：URL 同时留着 idleOnly=1 和 usageDays=30，清单仍是冷的那些',
        !!idleDaysThirty, idleDaysThirty ? 'search=' + idleDaysThirty.search
          : `等不到「idleOnly=1 + usageDays=30 + 全是冷条」的状态（点 30 天${idleClickDays.ok ? '成功' : '失败：' + idleClickDays.detail}）`);
      // ---- 再点一次：恢复 ----
      const idleOff = await clickIdleOnly();
      const idleRestored = await waitFor(`(() => {
        const button = document.querySelector('button[data-skills-idle-only]');
        if (!button || button.getAttribute('aria-pressed') !== 'false') return null;
        if (/[?&]idleOnly=1(&|$)/.test(location.search)) return null;
        const rows = [...document.querySelectorAll('.skills-item:not(.is-ghost)')];
        return rows.length > 0 && rows.some(node => node.getAttribute('data-skill-idle') !== '1')
          ? { rows: rows.length } : null;
      })()`, 60, 150);
      const idleSearchOff = await evaluate(cdp, 'location.search').catch(() => '');
      add('0.91 再点一次：清单恢复全部技能，URL 去掉 idleOnly（usageDays 仍留着）',
        !!idleRestored && /[?&]usageDays=30(&|$)/.test(String(idleSearchOff || ''))
        && !/[?&]idleOnly=1(&|$)/.test(String(idleSearchOff || '')),
        `点击${idleOff.ok ? '成功' : '失败：' + idleOff.detail} · 恢复后 ${idleRestored ? idleRestored.rows : '?'} 条`
        + ' · search=' + (idleSearchOff || '（空）'));

      // 0.89.0「挡掉」的正数分支只能在演示模式下验：真后端的 crates 还没加这个字段，
      // 真实例里永远没有 > 0 的行（上面的表达式已经把「老后端 → 全是 —」钉住了）。
      // `?demo=1` 走 mock（doc-draft 挡 3、code-review 挡 1），这里验数字、`—`、解释句
      // 和「行内小字摘要」四件事，然后切回真实例，别让这一组的截图变成演示数据。
      const demo = await (async () => {
        await cdp.send('Page.navigate', { url: `${seed.base}/skills?demo=1` }).catch(() => {});
        const snapshot = await waitFor(`(() => {
          const ledger = document.querySelector('[data-skill-usage-ledger]');
          if (!ledger) return null;
          const rows = [...ledger.querySelectorAll('tbody tr')];
          if (!rows.length) return null;
          const cells = rows.map(row => {
            const cell = row.querySelector('td[data-skill-usage-row-blocked]');
            return {
              skill: row.getAttribute('data-skill-usage-row'),
              raw: cell ? cell.getAttribute('data-skill-usage-row-blocked') : null,
              text: ((cell && cell.textContent) || '').trim(),
            };
          });
          if (!cells.some(cell => Number(cell.raw) > 0)) return null;
          const hint = document.querySelector('[data-skill-usage-blocked-hint]');
          const head = document.querySelector('th[data-skill-usage-blocked]');
          const usage = [...document.querySelectorAll('.skills-item')].map(item => ({
            name: ((item.querySelector('.skills-item-head b') || {}).textContent || '').trim(),
            text: (((item.querySelector('[data-skill-usage]') || {}).textContent) || '').replace(/\\s+/g, ' ').trim(),
          }));
          return {
            cells, usage,
            head: ((head && head.textContent) || '').trim(),
            hint: hint ? ((hint.textContent) || '').replace(/\\s+/g, ' ').trim() : null,
            total: ledger.getAttribute('data-skill-usage-blocked-total'),
            tableRight: Math.round(ledger.getBoundingClientRect().right),
            innerWidth: window.innerWidth,
          };
        })()`);
        return snapshot;
      })();
      if (!demo) add('演示模式下能打开台账（含 > 0 的「挡掉」行）', false, '等不到 [data-skill-usage-ledger] 里出现 >0 的行');
      else {
        const hits = demo.cells.filter(cell => Number(cell.raw) > 0);
        const zeros = demo.cells.filter(cell => Number(cell.raw) === 0);
        const sum = demo.cells.reduce((total, cell) => total + Number(cell.raw || 0), 0);
        add('演示数据里至少一行「挡掉」> 0', hits.length > 0,
          hits.map(cell => cell.skill + '=' + cell.raw).join(' · ') || '全是 0');
        add('> 0 的格子显示数字而不是「—」', hits.length > 0 && hits.every(cell => /^\d+$/.test(cell.text)),
          hits.map(cell => cell.skill + '→' + JSON.stringify(cell.text)).join(' · '));
        add('0 的行仍显示「—」', zeros.length > 0 && zeros.every(cell => cell.text === '—'),
          zeros.length + ' 行 0 · ' + zeros.slice(0, 4).map(cell => cell.text).join(' '));
        add('演示模式下表头仍是「挡掉」', demo.head === '挡掉', '文本=' + JSON.stringify(demo.head));
        add('台账卡合计 = 各行「挡掉」之和', demo.total === String(sum),
          'data-skill-usage-blocked-total=' + demo.total + ' · 求和=' + sum);
        add('解释句出现且文案含「白名单」', typeof demo.hint === 'string' && demo.hint.includes('白名单'),
          demo.hint == null ? '没有 [data-skill-usage-blocked-hint]' : demo.hint);
        add('> 0 的行内小字摘要含「挡掉 W」，0 的行不含',
          hits.every(cell => demo.usage.some(item => item.text.includes('挡掉 ' + cell.raw)))
          && demo.usage.filter(item => item.text.includes('挡掉') && !hits.some(cell => item.name === cell.skill)).length === 0,
          demo.usage.filter(item => item.text.includes('挡掉')).map(item => item.name + '：' + item.text).join(' | ') || '没有一行带「挡掉」');
        add('演示数据下表格仍不越出视口', demo.tableRight <= demo.innerWidth + 2,
          'right=' + demo.tableRight + ' · innerWidth=' + demo.innerWidth);
      }
      // 切回真实例：这一组的截图与「收尾删除」都发生在真实后端上。
      await cdp.send('Page.navigate', { url: `${seed.base}/skills` }).catch(() => {});
      await waitForDom(cdp, 8000);
      await cleanUsageSkills(seed);
      return checks;
    },
  },
  {
    // 技能使用台账的窄屏组（390×844）：台账那行小字不能把清单或整页推出横向滚动。
    // 列表在窄屏是横向滚动的，只量第一张可见卡里的那一行；被滚出屏幕的第二张卡不算溢出。
    key: 'skills-usage-narrow',
    path: '/skills',
    title: '技能使用台账 · 窄屏（390×844 不溢出）',
    viewport: { width: 390, height: 844, mobile: true },
    timeout: 25000,
    before: async ({ base }) => seedUsageSkills(base),
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
      const names = ${JSON.stringify(USAGE_SKILL_NAMES)};
      const rows = [...document.querySelectorAll('.skills-item:not(.is-ghost)')];
      const find = name => rows.find(node => clean(node.querySelector('.skills-item-head b')) === name);
      add('视口确实被压到 390 宽', window.innerWidth <= 420, 'innerWidth=' + window.innerWidth);
      add('没有横向溢出（scrollWidth 不超过视口）',
        document.documentElement.scrollWidth <= window.innerWidth + 2,
        'scrollWidth=' + document.documentElement.scrollWidth + ' · innerWidth=' + window.innerWidth);
      const lines = names.map(name => {
        const row = find(name);
        const usage = row ? row.querySelector('.skills-item-usage') : null;
        return { name, row: !!row, usage: !!usage, text: clean(usage) };
      });
      add('两条播种技能都有台账小字', lines.every(line => line.usage),
        lines.map(line => line.name + '=' + (line.usage ? '有' : '无')).join(' · '));
      add('窄屏下也标「7 天：没被用上」', lines.every(line => line.text === '7 天：没被用上'),
        lines.map(line => line.name + '：' + (line.text || '无')).join(' | '));
      const first = document.querySelector('.skills-item-usage');
      if (first) {
        const rect = first.getBoundingClientRect();
        add('台账小字右边界不越出视口', rect.right <= window.innerWidth + 2,
          'right=' + Math.round(rect.right) + ' · innerWidth=' + window.innerWidth);
      } else add('台账小字右边界不越出视口', false, '没有 .skills-item-usage');
      // 「描述短」标记是 nowrap 的（四个字不许被拆散），所以窄屏下只能靠 chip 换行让位。
      // 这里量两件事：薄 chip 自己不出视口；标记不出自己那颗 chip 的右边界（没撑破圆角）。
      // 播种技能 e2e-demo 的说明只有 E2E 演示技能 8 个字 → 真实例里一定有薄 chip，所以要求 >0。
      const thinChips = [...document.querySelectorAll('[data-skill-gap-thin="1"]')];
      const marks = [...document.querySelectorAll('.skill-review-thin-mark')];
      const chipRects = thinChips.map(node => node.getBoundingClientRect());
      const spill = marks.filter(node => {
        const mark = node.getBoundingClientRect();
        const chip = node.closest('[data-skill-gap-thin="1"]');
        return !chip || mark.right > chip.getBoundingClientRect().right + 1;
      });
      add('「描述短」标记不导致横向溢出（薄 chip 不越视口、标记不撑出 chip）',
        thinChips.length > 0 && marks.length === thinChips.length
        && chipRects.every(rect => rect.left >= -2 && rect.right <= window.innerWidth + 2)
        && spill.length === 0
        && document.documentElement.scrollWidth <= window.innerWidth + 2,
        '薄 chip ' + thinChips.length + ' 个 · 标记 ' + marks.length + ' 个 · 越界 '
        + spill.length + ' 个 · scrollWidth=' + document.documentElement.scrollWidth
        + ' · innerWidth=' + window.innerWidth + (chipRects.length
          ? ' · ' + chipRects.map(rect => '[' + Math.round(rect.left) + '→' + Math.round(rect.right) + ']').join(' ')
          : ''));
      // 0.89.0 的「挡掉」列在 390 宽下：表头在、每行格子都在、老后端时是「—」，
      // 并且表格只在自己那块容器里换行——wrap 自己不出横向滚动，整页那条 scrollWidth 上面已经量过。
      const usageHead = document.querySelector('th[data-skill-usage-blocked]');
      add('窄屏：表头仍有「挡掉」这一列', !!usageHead && clean(usageHead) === '挡掉',
        usageHead ? '文本=' + clean(usageHead) : '没有 th[data-skill-usage-blocked]');
      const blockedCells = [...document.querySelectorAll('td[data-skill-usage-row-blocked]')];
      add('窄屏：每行仍有「挡掉」格子且 0 显示「—」',
        blockedCells.length > 0 && blockedCells.every(cell => clean(cell) === '—'),
        blockedCells.length ? blockedCells.slice(0, 6).map(cell => clean(cell)).join(' ') : '没有格子');
      const usageWrap = document.querySelector('.skills-usage-table-wrap');
      const usageTable = document.querySelector('.skills-usage-table');
      if (usageWrap && usageTable) {
        const wrapRect = usageWrap.getBoundingClientRect();
        add('窄屏：台账表格在视口内、且靠换行而不是横向滚动',
          wrapRect.left >= -2 && wrapRect.right <= window.innerWidth + 2
          && usageWrap.scrollWidth <= usageWrap.clientWidth + 2,
          'wrap [' + Math.round(wrapRect.left) + '→' + Math.round(wrapRect.right) + ']'
          + ' · clientWidth=' + usageWrap.clientWidth + ' · scrollWidth=' + usageWrap.scrollWidth
          + ' · 视口 ' + window.innerWidth);
      } else {
        add('窄屏：台账表格在视口内、且靠换行而不是横向滚动', false,
          '没有 .skills-usage-table-wrap / .skills-usage-table');
      }
      // 0.90.0：三档时间窗（1 / 7 / 30 天）在 390 宽下也要能全看见、全点到。
      // 标题行是 flex-wrap: wrap 的，窄屏里三颗会掉到标题下面另起一行；这里量的是
      // 「每颗都在视口里 + 组自己不横向溢出 + 组确实允许换行 + 窄屏样式真的生效（高度降了一档）」。
      const dayChips = [...document.querySelectorAll('[data-skill-usage-days]')];
      const dayGroup = document.querySelector('.skills-usage-days');
      const dayRects = dayChips.map(node => {
        const rect = node.getBoundingClientRect();
        return { key: node.getAttribute('data-skill-usage-days'), text: clean(node),
          pressed: node.getAttribute('aria-pressed'), active: node.getAttribute('data-active'),
          left: Math.round(rect.left), right: Math.round(rect.right),
          top: Math.round(rect.top), height: Math.round(rect.height) };
      });
      add('窄屏：三档时间窗都在（1 / 7 / 30 天）',
        dayRects.length === 3 && dayRects.map(rect => rect.text).join('/') === '1 天/7 天/30 天',
        dayRects.length ? dayRects.map(rect => rect.key + '=' + rect.text).join(' · ') : '一颗都没有');
      add('窄屏：三档都在视口内（左右都不越界）',
        dayRects.length === 3 && dayRects.every(rect => rect.left >= -2 && rect.right <= window.innerWidth + 2),
        dayRects.map(rect => rect.key + '天[' + rect.left + '→' + rect.right + ']').join(' ') + ' · 视口 ' + window.innerWidth);
      add('窄屏：三颗互不重叠、也没被压扁',
        dayRects.length === 3
        && dayRects.every(rect => rect.height >= 20)
        && dayRects.slice().sort((a, b) => a.top - b.top || a.left - b.left)
          .every((rect, index, list) => index === 0 || rect.top > list[index - 1].top
            || rect.left >= list[index - 1].right - 1),
        dayRects.map(rect => rect.key + '天 h=' + rect.height).join(' · '));
      if (dayGroup) {
        const groupRect = dayGroup.getBoundingClientRect();
        const style = getComputedStyle(dayGroup);
        add('窄屏：三档那一组自己也不横向溢出（允许换行）',
          groupRect.left >= -2 && groupRect.right <= window.innerWidth + 2
          && dayGroup.scrollWidth <= dayGroup.clientWidth + 2
          && style.flexWrap === 'wrap',
          '组 [' + Math.round(groupRect.left) + '→' + Math.round(groupRect.right) + ']'
          + ' · clientWidth=' + dayGroup.clientWidth + ' · scrollWidth=' + dayGroup.scrollWidth
          + ' · flex-wrap=' + style.flexWrap);
      } else {
        add('窄屏：三档那一组自己也不横向溢出（允许换行）', false, '没有 .skills-usage-days');
      }
      add('窄屏：默认档仍是 7 天',
        dayRects.length === 3 && dayRects[1].pressed === 'true' && dayRects[1].active === 'true'
        && dayRects[0].pressed === 'false' && dayRects[2].pressed === 'false',
        dayRects.map(rect => rect.key + '=' + rect.pressed).join(' · '));
      add('窄屏：三颗时间窗没有把整页顶出横向滚动',
        document.documentElement.scrollWidth <= window.innerWidth + 2,
        'scrollWidth=' + document.documentElement.scrollWidth + ' · innerWidth=' + window.innerWidth);
      // 0.91.0：冷标记（名字后面的「没被用过」）与「只看没被用过的」开关，390 宽下都得待在框里。
      // 标记是 nowrap 的（四个字不许被拆散），所以让位只能由名字那截去省略号——这里量的是
      // 「标记没撑出自己那张卡片」，而不是「标记完整显示」（允许被截，不允许顶出去）。
      const idleNode = find(${JSON.stringify(IDLE_SKILL_NAME)});
      const idleMark = idleNode ? idleNode.querySelector('.skills-item-idle') : null;
      add('窄屏：冷技能带 data-skill-idle="1" 且名字后有「没被用过」',
        !!idleNode && idleNode.getAttribute('data-skill-idle') === '1' && clean(idleMark) === '没被用过',
        idleNode ? 'data-skill-idle=' + String(idleNode.getAttribute('data-skill-idle'))
          + ' · 标记=' + JSON.stringify(clean(idleMark)) : '左栏没有 ' + ${JSON.stringify(IDLE_SKILL_NAME)});
      if (idleMark && idleNode) {
        const markRect = idleMark.getBoundingClientRect();
        const cardRect = idleNode.getBoundingClientRect();
        // 只量「标记没撑出自己那颗卡片」：≤899px 时 「.skills-items」 本来就是横向滚动条，
        // 卡片 right 越过视口是**既有设计**（卡在滚动容器里滑），不是溢出——页级不横向滚动由
        // 上面那条 scrollWidth 断言管。这里再要求标记 right ≤ 视口就等于要求「卡片必须刚好在屏内」，那是错的。
        add('窄屏：冷标记没撑出自己那颗卡片（nowrap 的四个字只许被截、不许顶出去）',
          markRect.width > 0 && markRect.right <= cardRect.right + 1,
          '标记 [' + Math.round(markRect.left) + '→' + Math.round(markRect.right) + '] 宽 ' + Math.round(markRect.width)
          + ' · 卡片 right=' + Math.round(cardRect.right) + ' · 卡片在横向滚动容器内滚动，页级 scrollWidth='
          + document.documentElement.scrollWidth
          + (() => {
            // scrollWidth === 盒宽 ⇒ 没被省略号截断（文字完整，只是窄屏字形本来就窄）。
            const cs = getComputedStyle(idleMark);
            return ' · 自身 scrollWidth=' + idleMark.scrollWidth + ' / 盒宽 ' + Math.round(markRect.width)
              + '（相等=没被省略号截）· maxWidth=' + cs.maxWidth + ' 相对 head ' + Math.round(idleMark.parentElement.getBoundingClientRect().width);
          })());
      } else add('窄屏：冷标记没撑出自己那颗卡片（nowrap 的四个字只许被截、不许顶出去）', false, '没有 .skills-item-idle');
      const idleToggle = document.querySelector('button[data-skills-idle-only]');
      const idleRowBox = document.querySelector('.skills-idle-row');
      if (idleToggle && idleRowBox) {
        const toggleRect = idleToggle.getBoundingClientRect();
        const rowRect = idleRowBox.getBoundingClientRect();
        add('窄屏：开关整颗在视口内，自己那一行也不横向溢出',
          toggleRect.left >= -2 && toggleRect.right <= window.innerWidth + 2
          && rowRect.left >= -2 && rowRect.right <= window.innerWidth + 2
          && idleRowBox.scrollWidth <= idleRowBox.clientWidth + 2
          && document.documentElement.scrollWidth <= window.innerWidth + 2,
          '开关 [' + Math.round(toggleRect.left) + '→' + Math.round(toggleRect.right) + ']'
          + ' · 行 [' + Math.round(rowRect.left) + '→' + Math.round(rowRect.right) + ']'
          + ' · 行 clientWidth=' + idleRowBox.clientWidth + ' scrollWidth=' + idleRowBox.scrollWidth
          + ' · 整页 scrollWidth=' + document.documentElement.scrollWidth + ' · 视口 ' + window.innerWidth);
      } else add('窄屏：开关整颗在视口内，自己那一行也不横向溢出', false,
        '没有 button[data-skills-idle-only] 或 .skills-idle-row');
      return { checks };
    })()`,
    after: async ({ cdp, seed }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail == null ? '' : String(detail) });
      const waitFor = async (script, tries = 40, gap = 150) => {
        for (let attempt = 0; attempt < tries; attempt += 1) {
          const value = await evaluate(cdp, script);
          if (value) return value;
          await sleep(gap);
        }
        return null;
      };
      // 0.85.0「只看描述短」在窄屏也得能被真人点中、且不许把 390 宽的页面顶出横向滚动。
      // 开关在复盘条头部，复盘条可能在折叠线以下，所以先 scrollIntoView 再量坐标（clickWithScript 自己会滚）。
      const state = () => evaluate(cdp, `(() => {
        const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
        const review = document.querySelector('[data-skill-review]');
        const button = review && review.querySelector('[data-skill-review-thin]');
        if (!button) return null;
        const rect = button.getBoundingClientRect();
        const chips = [...review.querySelectorAll('[data-skill-gap]')];
        return {
          pressed: button.getAttribute('aria-pressed'),
          label: clean(button),
          left: Math.round(rect.left), right: Math.round(rect.right),
          innerWidth: window.innerWidth,
          scrollWidth: document.documentElement.scrollWidth,
          chips: chips.length,
          allThin: chips.length > 0
            && chips.every(node => node.getAttribute('data-skill-gap-thin') === '1'),
          emptyThin: !!review.querySelector('.skill-review-empty-thin'),
          more: review.querySelectorAll('.skill-review-more').length,
        };
      })()`);
      const clickFilter = () => clickWithScript(cdp, `
        const button = document.querySelector('[data-skill-review] [data-skill-review-thin]');
        if (!button) return { missing: '复盘条上没有「只看描述短」按钮' };
        button.scrollIntoView({ block: 'center' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      const start = await state();
      if (!start) {
        add('窄屏：没有复盘条，「只看描述短」无处可点（跳过交互）', true, '没有 [data-skill-review]');
      } else {
        const click = await clickFilter();
        add('窄屏：能用真实鼠标点中「只看描述短」', click.ok,
          click.ok ? '坐标 ' + click.spot.x + ',' + click.spot.y : String(click.detail));
        const on = click.ok ? await waitFor(`(() => {
          const button = document.querySelector("[data-skill-review] [data-skill-review-thin]");
          return !!button && button.getAttribute('aria-pressed') === 'true';
        })()`) : null;
        const thinUrls = await waitFor(`(() => {
          const urls = performance.getEntriesByType('resource').map(entry => entry.name)
            .filter(name => name.includes('/api/skills/usage') && name.includes('thinOnly=1'));
          return urls.length ? urls : null;
        })()`);
        const filtered = await state();
        add('窄屏：点一下 → aria-pressed=true，请求带 thinOnly=1，且 390 宽仍无横向溢出',
          !!on && Array.isArray(thinUrls) && thinUrls.length === 1
          && !!filtered && filtered.scrollWidth <= filtered.innerWidth + 2,
          'aria-pressed=' + (filtered ? filtered.pressed : '?')
          + ' · thinOnly=1 请求 ' + (Array.isArray(thinUrls) ? thinUrls.length : 0) + ' 条'
          + ' · scrollWidth=' + (filtered ? filtered.scrollWidth : '?')
          + ' · innerWidth=' + (filtered ? filtered.innerWidth : '?'));
        add('窄屏筛选态：胶囊按钮整颗在视口内，chip 全是薄的（或给出空态结论）',
          !!filtered && filtered.left >= -2 && filtered.right <= filtered.innerWidth + 2
          && (filtered.emptyThin ? filtered.chips === 0 : filtered.allThin && filtered.chips > 0),
          filtered ? '按钮 [' + filtered.left + '→' + filtered.right + '] · 视口 ' + filtered.innerWidth
            + ' · chips=' + filtered.chips + ' · 全薄=' + filtered.allThin
            + ' · 空态=' + filtered.emptyThin : '没有按钮');
        const off = await clickFilter();
        const restored = off.ok ? await waitFor(`(() => {
          const button = document.querySelector("[data-skill-review] [data-skill-review-thin]");
          return !!button && button.getAttribute('aria-pressed') === 'false' ? true : null;
        })()`) : null;
        const back = await state();
        add('窄屏：再点一次关掉筛选，回到 ≤3/组、没有「还有 N 条」，且仍不溢出',
          !!restored && !!back && back.chips <= 3 && back.more === 0 && !back.emptyThin
          && back.scrollWidth <= back.innerWidth + 2,
          back ? 'aria-pressed=' + back.pressed + ' · chips=' + back.chips + ' · 「还有 N 条」'
            + back.more + ' · scrollWidth=' + back.scrollWidth : '没有按钮');
      }
      await cleanUsageSkills(seed);
      add('收尾删除两条播种技能', true, (seed && seed.names ? seed.names : []).join(' · ') || '没有播种结果');
      return checks;
    },
  },
  {
    // 「从诊断到修」（0.92.0）：左栏那个冷标记、台账里没人用的那几行，点一下要落到**能修的地方**——
    // 描述框里，光标已经在里面，旁边还写着「补完要加进白名单」。
    //
    // 为什么用深链进来而不是先点这个再点那个：这一版的核心就是**地址**本身。`?skill=&focus=description`
    // 一进来就该是「选中它 + 详情已加载 + 光标在描述框」，一次性验完；随后的 after 再用真鼠标验
    // 同一条地址能从页面上点出来（左栏冷标记那颗入口），以及口径参数会被原样带走。
    //
    // 不存在的名字（`?skill=e2e-no-such-skill`）在 after 里单独探：前端因此**不发**那次 GET
    // （清单是权威，见 SkillsPage 里详情 effect 的第 2 步），所以这组没有 `allowErrors` 白名单——
    // 白名单会把真事故一起放进来（理由见 seedDemoSelectedSkill 那段注释）。
    //
    // 焦点这组最容易做错的地方：`document.activeElement` 必须**就是**描述框，而且点完别处之后
    // 不能又被拽回去（旧写法用 requestAnimationFrame，详情卸载时「还焦点」会把它抢回来）。
    key: 'skills-idle-focus',
    before: async ({ base }) => seedFocusSkill(base),
    path: '/skills?skill=' + FOCUS_SKILL_NAME + '&focus=description',
    title: '技能「从诊断到修」· 深链落到描述框',
    timeout: 25000,
    expression: `(async () => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
      const NAME = ${JSON.stringify('e2e-idle-focus')};
      const describe = node => (node
        ? String(node.tagName || '').toLowerCase() + (node.hasAttribute && node.hasAttribute('data-skill-desc-input') ? '[data-skill-desc-input]' : '')
        : 'null');
      const item = Array.from(document.querySelectorAll('.skills-item')).find(node => {
        const label = node.querySelector('b');
        return !!label && clean(label) === NAME;
      }) || null;
      const input = document.querySelector('[data-skill-desc-input]');
      const hint = document.querySelector('[data-skill-idle-hint]');
      const fix = document.querySelector('[data-skill-idle-fix="' + NAME + '"]');
      const mark = item ? item.querySelector('.skills-item-idle') : null;
      const href = fix ? String(fix.getAttribute('href')) : '';

      add('深链：左栏选中了地址里点名的技能', !!item && item.getAttribute('aria-pressed') === 'true',
        item ? 'aria-pressed=' + item.getAttribute('aria-pressed') : '左栏里没有 ' + NAME);
      add('深链：光标就落在描述框里（document.activeElement）', !!input && document.activeElement === input,
        'activeElement=' + describe(document.activeElement));
      const box = input ? input.getBoundingClientRect() : null;
      add('深链：描述框整块都在视口内（scrollIntoView block:center 生效）',
        !!box && box.width > 0 && box.top >= 0 && box.bottom <= window.innerHeight,
        box ? 'top=' + Math.round(box.top) + ' · bottom=' + Math.round(box.bottom) + ' · 视口高=' + window.innerHeight
          : '页面上没有描述框');
      add('冷提示出现（data-skill-idle-hint）', !!hint,
        hint ? clean(hint).length + ' 字' : '没有这段提示');
      add('冷提示是 role="note" 而不是 alert', !!hint && hint.getAttribute('role') === 'note',
        hint ? 'role=' + (hint.getAttribute('role') || '（无）') : '没有这段提示');
      add('冷提示长在描述框下面（同一个 field，不是飘到别处）',
        !!hint && !!input && hint.parentElement === input.parentElement,
        hint && input ? 'hint.parentElement===input.parentElement 是 ' + (hint.parentElement === input.parentElement) : '缺一个');
      // 可访问性：输入框被包在 <label> 里，<label> 的文本整个都是它的可访问名字。
      // 所以描述框自己带一个短名字，长的那段用 aria-describedby 挂成 description——
      // 否则聚焦一次要先被念完「描述 清单里显示的一行 0/200 这个技能最近 7 天…」。
      add('描述框的可访问名字没有被整段提示污染（短名字 + aria-describedby）',
        !!input && String(input.getAttribute('aria-label') || '').includes('描述')
          && input.getAttribute('aria-label').length <= 20
          && input.getAttribute('aria-describedby') === (hint ? hint.id : null),
        input ? 'aria-label=' + JSON.stringify(input.getAttribute('aria-label'))
          + ' · aria-describedby=' + JSON.stringify(input.getAttribute('aria-describedby')) : '没有描述框');
      add('描述框指向的那段 description 就是这颗冷提示（id 对得上）',
        !!hint && !!hint.id && hint.id === (input ? input.getAttribute('aria-describedby') : null)
          && document.getElementById(hint.id) === hint,
        hint ? 'id=' + JSON.stringify(hint.id) : '没有提示');
      add('冷提示说了「7 天」这个窗口', !!hint && clean(hint).includes('7 天'),
        hint ? clean(hint).slice(0, 30) + '…' : '');
      add('冷提示说了「什么时候该用」', !!hint && clean(hint).includes('什么时候该用'),
        hint ? clean(hint).slice(-30) : '');
      add('冷提示说了「白名单」——补描述不会让它自动被看见',
        !!hint && clean(hint).includes('白名单'),
        hint ? clean(hint).slice(0, 60) + '…' : '');
      add('左栏仍标着「没被用过」（data-skill-idle + 小字）',
        !!item && item.getAttribute('data-skill-idle') === '1' && !!mark && clean(mark) === '没被用过',
        item ? 'data-skill-idle=' + item.getAttribute('data-skill-idle') + ' · 小字=' + clean(mark) : '没有这一条');
      add('冷标记旁边有入口，且是带 href 的 <a>',
        !!fix && fix.tagName === 'A' && !!href,
        fix ? 'tag=' + fix.tagName + ' · href=' + href : '没有 data-skill-idle-fix');
      add('入口地址带着 skill= 与 focus=description',
        href.includes('skill=' + encodeURIComponent(NAME)) && href.indexOf('focus=description') > 0, href);
      add('入口是同页跳转（target="_self"）', !!fix && fix.getAttribute('target') === '_self',
        fix ? 'target=' + (fix.getAttribute('target') || '（无）') : '');
      return { checks };
    })()`,
    after: async ({ cdp, behaviorError, seed }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const waitFor = async (expression, timeout = 10000) => {
        const until = Date.now() + timeout;
        while (Date.now() < until) {
          const value = await evaluate(cdp, expression);
          if (value) return value;
          await sleep(120);
        }
        return null;
      };
      const NAME = (seed && seed.name) || FOCUS_SKILL_NAME;
      const MISSING = (seed && seed.missing) || FOCUS_MISSING_NAME;
      const go = async path => {
        await cdp.send('Page.navigate', { url: seed.base + path });
        await waitForDom(cdp);
      };
      const pickItem = `Array.from(document.querySelectorAll('.skills-item')).find(node => {
        const label = node.querySelector('b');
        return !!label && label.textContent.trim() === '${NAME}';
      })`;

      // ① 口径参数原样带走：从台账切到 30 天、再拨开「只看没被用过的」，那颗入口仍指向同一条技能，
      //    并且**没有**把这两颗参数丢掉——丢了就等于「去修」顺手把台账切回 7 天、把筛选关掉，
      //    用户改完描述回来看到的是另一个人生的页面。
      await go('/skills?usageDays=30&idleOnly=1');
      const href = await waitFor(`(() => {
        const node = document.querySelector('[data-skill-idle-fix="${NAME}"]');
        return node ? String(node.getAttribute('href')) : null;
      })()`);
      const query = typeof href === 'string' ? href : '';
      add('入口把 ?usageDays=30 与 ?idleOnly=1 原样带回',
        query.includes('usageDays=30') && query.includes('idleOnly=1'), query || '10 秒内没等到入口');
      add('筛选态下入口仍指向这条技能（skill= 与 focus=description 都在）',
        query.includes('skill=' + encodeURIComponent(NAME)) && query.indexOf('focus=description') > 0, query);

      // ② 真鼠标点一下那颗入口：地址要变、左栏要选中、光标要落进描述框（同页 pushState，不整页重载）。
      const clicked = await clickWithScript(cdp, `
        const node = document.querySelector('[data-skill-idle-fix="${NAME}"]');
        if (!node) return { missing: '左栏里没有「去补描述」的入口' };
        node.scrollIntoView({ block: 'center' });
        const rect = node.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === node || node.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      const landed = clicked.ok ? await waitFor(`(() => {
        const input = document.querySelector('[data-skill-desc-input]');
        const item = ${pickItem};
        const search = String(window.location.search);
        if (!input || document.activeElement !== input) return null;
        if (!item || item.getAttribute('aria-pressed') !== 'true') return null;
        if (search.indexOf('skill=') < 0) return null;
        return { search };
      })()`) : null;
      add('真点击入口：地址带上 skill=、左栏选中这条、光标落进描述框', !!landed,
        landed ? 'search=' + landed.search : (clicked.ok ? '点了但 10 秒内没落到描述框' : String(clicked.detail || '')));

      // ③ 焦点只送一次：点别处之后不能再被拽回描述框。
      //    这一条正是 rAF 写法会挂的地方（详情/弹窗卸载时「还焦点」把它抢回去），
      //    所以点完要等一会儿再看：`focusedSkill` 记住送过的名字以后，effect 依赖没变就不会再跑。
      await clickWithScript(cdp, `
        const node = document.querySelector('.skills-editor-head h2');
        if (!node) return { missing: '没有编辑器标题' };
        const rect = node.getBoundingClientRect();
        const x = Math.round(rect.x + Math.min(12, Math.max(2, rect.width / 2)));
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === node || node.contains(hit)),
          hit: hit ? String(hit.tagName) : '' };`);
      await sleep(250);
      const blurred = await evaluate(cdp, `(() => {
        const input = document.querySelector('[data-skill-desc-input]');
        return { focused: !!input && document.activeElement === input,
          tag: document.activeElement ? String(document.activeElement.tagName) : 'null' };
      })()`);
      await sleep(500);
      const stillAway = await evaluate(cdp, `(() => {
        const input = document.querySelector('[data-skill-desc-input]');
        return !!input && document.activeElement !== input;
      })()`);
      add('焦点只送一次：点别处之后光标不会被拽回描述框',
        !!blurred && blurred.focused === false && stillAway === true,
        '点后 focused=' + (blurred ? blurred.focused : '?') + ' · 再等 500ms 仍在别处=' + stillAway);

      // ④ 地址写错了名字：右栏说「没有这个技能」，而且不崩、不抛。
      //    前端这时**不**发那次 GET（清单里没有这个名字就不发），所以控制台不会多一条 404——
      //    整组的「无 console / 异常」门禁因此是真的绿，而不是被白名单放过的绿。
      await go('/skills?skill=' + encodeURIComponent(MISSING) + '&focus=description');
      const panel = await waitFor(`(() => {
        const node = document.querySelector('[data-skill-missing]');
        if (!node) return null;
        return { text: node.textContent.replace(/\\s+/g, ' ').trim(), attr: node.getAttribute('data-skill-missing') };
      })()`);
      add('不存在的名字：右栏说「没有这个技能」', !!panel && panel.text.includes('没有这个技能'),
        panel ? panel.text.slice(0, 44) : '10 秒内没有 data-skill-missing');
      add('不存在的名字：面板点名了地址里那个名字', !!panel && panel.attr === MISSING,
        panel ? 'data-skill-missing=' + panel.attr : '没有面板');
      add('不存在的名字：没有退化成「没有匹配的技能」',
        await evaluate(cdp, `(() => !document.querySelector('.skills-empty:not([data-skill-missing])'))()`),
        '通用空态是否出现');
      add('不存在的名字：没有触发下载 / 文件选择器这类行为错误', !behaviorError,
        behaviorError ? String(behaviorError) : '空');

      // ⑤ 窄屏 390×844：不溢出、提示看得见、光标仍在框里。
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 2, mobile: true });
      await go('/skills?skill=' + encodeURIComponent(NAME) + '&focus=description');
      const narrow = await waitFor(`(() => {
        const input = document.querySelector('[data-skill-desc-input]');
        const hint = document.querySelector('[data-skill-idle-hint]');
        if (!input || !hint) return null;
        if (document.activeElement !== input) return null;
        const rect = hint.getBoundingClientRect();
        return {
          innerWidth: window.innerWidth,
          scrollWidth: document.documentElement.scrollWidth,
          hintWidth: Math.round(rect.width),
          hintVisible: rect.width > 0 && rect.height > 0 && rect.top >= 0 && rect.bottom <= window.innerHeight,
          focused: document.activeElement === input,
        };
      })()`);
      add('窄屏 390：页级不横向溢出（scrollWidth === 390）',
        !!narrow && narrow.scrollWidth <= narrow.innerWidth + 2,
        narrow ? 'scrollWidth=' + narrow.scrollWidth + ' · innerWidth=' + narrow.innerWidth : '窄屏下 10 秒内没到「提示 + 光标」的状态');
      add('窄屏 390：冷提示可见（在视口内、有尺寸）', !!narrow && narrow.hintVisible,
        narrow ? '提示宽=' + narrow.hintWidth + 'px' : '没有提示');
      add('窄屏 390：光标仍在描述框里', !!narrow && narrow.focused,
        narrow ? String(narrow.focused) : '');

      // 收尾：把播种技能删掉（技能数、台账分母都别留一颗假技能给后面的组）。
      const removed = await fetch(seed.base + '/api/skills/' + encodeURIComponent(NAME), { method: 'DELETE' })
        .then(response => ({ status: response.status, ok: response.ok }))
        .catch(error => ({ status: 0, ok: false, detail: error.message }));
      add('收尾删除播种技能', removed.ok || removed.status === 404, NAME + '=' + removed.status);
      return checks;
    },
  },
  {
    key: 'skills-whitelist-add',
    before: async ({ base }) => seedWhitelistSkill(base),
    path: '/skills?idleOnly=1',
    title: '技能页·把冷技能加进会话白名单',
    timeout: 25000,
    expression: `(async () => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
      const waitFor = async (fn, timeout = 10000) => {
        const until = Date.now() + timeout;
        while (Date.now() < until) { const value = fn(); if (value) return value; await new Promise(r => setTimeout(r, 120)); }
        return null;
      };
      const NAME = "e2e-whitelist-cold";
      const entry = document.querySelector('[data-skill-whitelist-add="' + NAME + '"]');
      add('冷技能那行有「加进会话…」这颗按钮', !!entry, entry ? 'tag=' + entry.tagName : '没有 data-skill-whitelist-add');
      add('它是 <button>，不是伪装成按钮的链接', !!entry && entry.tagName === 'BUTTON', entry ? entry.tagName : '');
      add('按钮的可访问名字带技能名与「白名单」',
        !!entry && String(entry.getAttribute('aria-label') || '').includes(NAME)
          && String(entry.getAttribute('aria-label') || '').includes('白名单'),
        entry ? JSON.stringify(entry.getAttribute('aria-label')) : '');
      if (entry) entry.click();
      const dialog = await waitFor(() => document.querySelector('[data-skill-whitelist="' + NAME + '"]'));
      add('点开后有浮层（data-skill-whitelist = 技能名）', !!dialog, dialog ? 'ok' : '没有浮层');
      add('浮层是 role="dialog" + aria-modal="true"',
        !!dialog && dialog.getAttribute('role') === 'dialog' && dialog.getAttribute('aria-modal') === 'true',
        dialog ? 'role=' + dialog.getAttribute('role') + ' · aria-modal=' + dialog.getAttribute('aria-modal') : '');
      add('标题写着这个技能名', !!dialog && clean(dialog.querySelector('.skill-whitelist-lead')).includes(NAME),
        dialog ? clean(dialog.querySelector('.skill-whitelist-lead')) : '');
      const note = dialog ? dialog.querySelector('.skill-whitelist-note') : null;
      add('说明里写了「空白等于不限」——白名单是收窄，不是追加权限', !!note && clean(note).includes('不限'), note ? clean(note) : '');
      add('说明里写了「显式收窄」', !!note && clean(note).includes('收窄'), note ? clean(note) : '');
      const rows = await waitFor(() => {
        const list = dialog ? Array.from(dialog.querySelectorAll('[data-skill-whitelist-session]')) : [];
        return list.length >= 2 ? list : null;
      }) || [];
      add('会话清单非空（两个播种会话都在）', rows.length >= 2, rows.length + ' 行');
      const hasRow = rows.find(row => row.getAttribute('data-skill-whitelist-has') === '1');
      const openRow = rows.find(row => row.getAttribute('data-skill-whitelist-has') !== '1');
      add('已含该技能的会话那行标了「已在白名单」', !!hasRow && clean(hasRow).includes('已在白名单'), hasRow ? clean(hasRow) : '没有那一行');
      add('「已在白名单」那行是 disabled（点了也不会有变化）', !!hasRow && hasRow.disabled === true, hasRow ? 'disabled=' + hasRow.disabled : '');
      add('另一行可点（不是全灰）', !!openRow && openRow.disabled === false, openRow ? 'disabled=' + openRow.disabled : '没有可点的那一行');
      const title = openRow ? clean(openRow.querySelector('.skill-whitelist-title')) : '';
      if (openRow) openRow.click();
      const toast = await waitFor(() => {
        const node = document.querySelector('.skills-toast');
        return node && clean(node).includes('已加进') ? node : null;
      });
      add('点完有 toast 说「已加进「<会话标题>」」', !!toast && clean(toast).includes('已加进') && clean(toast).includes(title),
        toast ? clean(toast) : '没有成功提示（title=' + title + '）');
      add('toast 说明了「下一轮对话就会出现在提示词里」', !!toast && clean(toast).includes('下一轮'), toast ? clean(toast) : '');
      add('成功后浮层自己收起', !document.querySelector('[data-skill-whitelist]'),
        document.querySelector('[data-skill-whitelist]') ? '还开着' : '已收起');
      return { checks };
    })()`,
    after: async ({ cdp, behaviorError, seed }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      add('页面没有未捕获异常', !behaviorError, behaviorError ? String(behaviorError).slice(0, 200) : '');
      if (!seed || !seed.ok) {
        add('播种成功', false, (seed && seed.detail) || '没有 seed');
        await cleanWhitelistSkill(seed);
        return checks;
      }
      try {
        const sessions = await (await fetch(`${seed.base}/api/sessions`)).json();
        const open = sessions.find(item => item.id === seed.openId);
        const has = sessions.find(item => item.id === seed.hasId);
        const openSkills = (open && open.meta && Array.isArray(open.meta.skills)) ? open.meta.skills : [];
        const hasSkills = (has && has.meta && Array.isArray(has.meta.skills)) ? has.meta.skills : [];
        add('回读：甲会话的白名单里多了这颗技能', openSkills.includes(seed.name), JSON.stringify(openSkills));
        add('回读：甲会话原有的那条**没被顶掉**（PATCH 是整数组替换，必须是并集）', openSkills.includes(seed.keep), JSON.stringify(openSkills));
        add('回读：乙会话没有被改动（仍是它原来那份）', hasSkills.length === 1 && hasSkills[0] === seed.name, JSON.stringify(hasSkills));
      } catch (error) {
        add('回读会话失败', false, error.message);
      }
      await cleanWhitelistSkill(seed);
      return checks;
    },
  },

  {
    // 技能复盘条（桌面）：页头下方那条「最近 N 天：M 个技能被挑中却没读过」。
    //
    // 数据从哪来：这组不另造回合，也没有可复用的「POST 一条消息 + 等 SSE」helper
    // （聊天组走的是 CDP 真实敲键）。但 e2e-web.sh 的播种里已经跑过一轮 mock 对话（"ping"）：
    // 提示词装配（crates/lumen-agent/src/prompt.rs 的 render_skills）会把启用的技能写进
    // <runtime_state> 并记 `picked`，而没有任何 `skill_read`，所以播种技能 e2e-demo 天然就是
    // 一条 gap（picked ≥ 1 / read 0），复盘条在真实实例里本来就该出现。
    //
    // 断言是「数据驱动」的：先 GET 同一份台账，再按 totals.gaps 判定 DOM 该有还是没有。
    // 这样空实例（没有 picked）不会被硬拗成假通过，也不会把「该出现却没出现」放过。
    key: 'skills-usage-review',
    // 播种放在 after 里（要等旧断言跑完才补 60 条薄缺口），所以 before 只把 base 传下去。
    before: async ({ base }) => ({ ok: true, base }),
    path: '/skills',
    title: '技能复盘条 · 桌面（被挑中却没读过）',
    timeout: 25000,
    expression: `(async () => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
      const review = document.querySelector('[data-skill-review]');
      let body = null;
      try {
        const response = await fetch('/api/skills/usage?days=7');
        body = response.ok ? await response.json() : null;
      } catch { body = null; }
      add('GET /api/skills/usage?days=7 可在页面里读到', !!body, body ? '' : '请求失败或非 2xx');
      if (!body) return { checks };
      const gaps = Array.isArray(body.gaps) ? body.gaps : null;
      const total = body.totals && typeof body.totals.gaps === 'number' ? body.totals.gaps : null;
      // 分组靠 totals.newcomers：旧后端（0.81.0）没有这个字段时这里是 null，下面会如实报缺，不静默跳过。
      const newcomers = body.totals && typeof body.totals.newcomers === 'number' ? body.totals.newcomers : null;
      // 「描述短」是 0.84.0 的字段：gaps[].thinDescription + totals.thinGaps（全量、截断前）。
      // 旧后端没有它们时这里是 null / undefined，下面的断言会如实报红，不静默跳过。
      const thinTotal = body.totals && typeof body.totals.thinGaps === 'number' ? body.totals.thinGaps : null;
      add('gaps 是数组、totals.gaps / totals.newcomers / totals.thinGaps 都是数字',
        !!gaps && typeof total === 'number' && typeof newcomers === 'number' && typeof thinTotal === 'number',
        'gaps=' + (gaps ? gaps.length + ' 条' : typeof body.gaps)
        + ' · totals.gaps=' + String(total) + ' · totals.newcomers=' + String(newcomers)
        + ' · totals.thinGaps=' + String(thinTotal));
      add('gaps[].thinDescription 每条都是布尔（旧后端为 undefined）',
        !!gaps && gaps.every(item => typeof item.thinDescription === 'boolean'),
        gaps ? gaps.map(item => item.skill + '=' + String(item.thinDescription)).join(' · ') || '（gaps 为空）'
          : String(body.gaps));
      if (!gaps || typeof total !== 'number' || typeof newcomers !== 'number') return { checks };
      add('gaps 只含 gap>0 的行、条数 = min(totals.gaps, 20)、按 gap 降序同分名字升序',
        gaps.length === Math.min(total, 20)
        && gaps.every(item => item.gap === item.picked - item.read && item.gap > 0)
        // 0.84.0 起同分时「描述短」的排在前面（后端 gaps_from），再按名字升序——这里同步这条口径，
        // 不然一旦出现同分，旧断言会把正确排序判成失败。
        && gaps.every((item, index) => index === 0
          || gaps[index - 1].gap > item.gap
          || (gaps[index - 1].gap === item.gap && Number(gaps[index - 1].thinDescription === true)
            > Number(item.thinDescription === true))
          || (gaps[index - 1].gap === item.gap
            && Number(gaps[index - 1].thinDescription === true) === Number(item.thinDescription === true)
            && gaps[index - 1].skill < item.skill)),
        'gaps=' + gaps.map(item => item.skill + '(' + item.gap + (item.thinDescription === true ? ',薄' : '') + ')').join(' · '));
      // 分组判据只有两个值：多出第三个值说明后端口径漂了，页面会把它当 stale 兜底。
      add('gaps[].kind 只出现 newcomer / stale 两个值',
        gaps.every(item => item.kind === 'newcomer' || item.kind === 'stale'),
        gaps.map(item => item.skill + '=' + String(item.kind)).join(' · ') || '（gaps 为空）');

      // 无 gap：整块不渲染，也不许留空占位。
      if (total === 0) {
        add('无 gap 时整块不渲染（没有 [data-skill-review]）', !review,
          review ? '却出现了：' + clean(review).slice(0, 120) : '没有复盘条');
        return { checks };
      }

      add('有 gap 时复盘条出现', !!review, review ? clean(review).slice(0, 160) : '没有 [data-skill-review]');
      if (!review) return { checks };
      const lead = clean(review.querySelector('.skill-review-lead'));
      add('首行是「最近 N 天：M 个技能被挑中却没读过」（M = totals.gaps）',
        new RegExp('^最近 ' + body.days + ' 天：' + total + ' 个技能被挑中却没读过$').test(lead), JSON.stringify(lead));
      // 0.85.0 的视图开关：默认关着；只有筛选态才有的两块（「还有 N 条」/空态结论）此刻都不许出现。
      const filterButton = review.querySelector('[data-skill-review-thin]');
      add('复盘条头部有「只看描述短」开关，默认 aria-pressed=false、标签不带条数',
        !!filterButton && filterButton.getAttribute('aria-pressed') === 'false'
        && clean(filterButton) === '只看描述短',
        filterButton
          ? 'aria-pressed=' + filterButton.getAttribute('aria-pressed')
            + ' · 标签=' + JSON.stringify(clean(filterButton))
          : '没有 [data-skill-review-thin]');
      add('筛选态才有的元素默认都不在（.skill-review-more / .skill-review-empty-thin 都不渲染）',
        !review.querySelector('.skill-review-more') && !review.querySelector('.skill-review-empty-thin'),
        'more=' + review.querySelectorAll('.skill-review-more').length
        + ' · empty-thin=' + review.querySelectorAll('.skill-review-empty-thin').length);

      const groupOf = kind => review.querySelector('[data-skill-gap-group="' + kind + '"]');
      const chipsOf = kind => {
        const group = groupOf(kind);
        return group ? [...group.querySelectorAll('[data-skill-gap]')] : [];
      };
      const titleOf = kind => {
        const group = groupOf(kind);
        return group ? clean(group.querySelector('.skill-review-group-title')) : '';
      };
      const textOf = nodes => nodes.map(node => clean(node)).join(' · ');
      // 名单里的两组（gaps 已被 20 条截断，所以「名单里有几条」不等于全量）。
      const seenNew = gaps.filter(item => item.kind === 'newcomer');
      const seenStale = gaps.filter(item => item.kind !== 'newcomer');
      const staleTotal = total - newcomers;
      // chip 文案 = name(gap)，描述短的再挂一个「描述短」后缀（同一个 chip，不是第二颗）。
      // 后缀前面不加空格（JSX 换行被吃掉），clean() 也只压空白，所以期望值就是紧跟着拼接。
      const chipText = item => item.skill + '(' + item.gap + ')' + (item.thinDescription === true ? '描述短' : '');
      const wantNew = seenNew.slice(0, 3).map(chipText);
      const wantStale = seenStale.slice(0, 3).map(chipText);
      // 「渲染出来的薄条数」= 每组前 3 条里的薄条数之和（页面就是这么 slice 的）。
      // 这是**看得见**的口径，和 totals.thinGaps（截断前全量）是两回事——组标题的提示用这个数。
      const thinShown = list => list.slice(0, 3).filter(item => item.thinDescription === true).length;
      const wantThinNew = seenNew.length ? thinShown(seenNew) : 0;
      const wantThinStale = seenStale.length ? thinShown(seenStale) : 0;
      const wantThinChips = wantThinNew + wantThinStale;
      // 组标题右侧那句提示的期望文案（标题本体 + 空格 + 「N 条描述短」；用 trim 兜空白差异）。
      const titleExpect = (base, thinCount) => ({ base, hint: thinCount ? thinCount + ' 条描述短' : '' });
      const titleMatches = (text, base, thinCount) => text === base
        ? thinCount === 0
        : (text.startsWith(base) && text.slice(base.length).trim() === thinCount + ' 条描述短');

      // 新来的：标题里的个数是全量（totals.newcomers），chips 只取前三个。
      // 期望 chip 数 = min(newcomers, 3)，再被名单长度兜一次（20 条截断可能把 newcomer 挡在半路）。
      if (newcomers > 0) {
        const chips = chipsOf('newcomer');
        const want = Math.min(newcomers, 3, seenNew.length);
        const wantTitle = '新来的 ' + newcomers + ' 个（还没轮到）';
        add('totals.newcomers>0：「新来的 N 个（还没轮到）」组在、chip 数 = min(newcomers,3)、形如 name(gap)',
          !!groupOf('newcomer')
          && titleMatches(titleOf('newcomer'), wantTitle, wantThinNew)
          && chips.length === want
          && textOf(chips) === wantNew.join(' · '),
          '组=' + (groupOf('newcomer') ? '有' : '无') + ' · 标题=' + JSON.stringify(titleOf('newcomer'))
          + '（期望 ' + JSON.stringify(titleExpect(wantTitle, wantThinNew))
          + '）· chips=' + (textOf(chips) || '无') + ' · 期望 ' + want + ' 个（newcomers='
          + newcomers + ' / 名单里 ' + seenNew.length + ' 条）');
      } else {
        add('totals.newcomers==0：「新来的」组不渲染（空组不留壳）', !groupOf('newcomer'),
          groupOf('newcomer') ? '却出现了：' + clean(groupOf('newcomer')).slice(0, 100) : '没有该组');
      }

      // 一直被跳过的：全量 = totals.gaps - totals.newcomers。
      // 20 条截断若把 stale 全挡光，页面也渲染不出这一组——那时按「不该有」判。
      if (staleTotal > 0 && seenStale.length > 0) {
        const chips = chipsOf('stale');
        const want = Math.min(staleTotal, 3, seenStale.length);
        const wantTitle = '一直被跳过的 ' + staleTotal + ' 个';
        add('stale 全量>0：「一直被跳过的 M 个」组在、chip 数 = min(M,3)、形如 name(gap)',
          !!groupOf('stale')
          && titleMatches(titleOf('stale'), wantTitle, wantThinStale)
          && chips.length === want
          && textOf(chips) === wantStale.join(' · '),
          '组=' + (groupOf('stale') ? '有' : '无') + ' · 标题=' + JSON.stringify(titleOf('stale'))
          + '（期望 ' + JSON.stringify(titleExpect(wantTitle, wantThinStale))
          + '）· chips=' + (textOf(chips) || '无') + ' · 期望 ' + want + ' 个（M='
          + staleTotal + ' / 名单里 ' + seenStale.length + ' 条）');
      } else {
        add('stale 全量为 0（或被 20 条截断挡光）：「一直被跳过的」组不渲染', !groupOf('stale'),
          groupOf('stale') ? '却出现了：' + clean(groupOf('stale')).slice(0, 100)
            : '没有该组（M=' + staleTotal + ' / 名单里 ' + seenStale.length + ' 条）');
      }

      // 「描述短」标记：数的是 DOM，期望值是「每组前 3 条里的薄条数之和」——
      // 不是 totals.thinGaps（全量）：被 20 条截断、或每组只渲染 3 条，都能让两者不等。
      // e2e-demo（说明只有 E2E 演示技能 8 个字）在真实例里天然是薄 gap，所以这里不为 0。
      // 先取全部 chip 再分「薄的 / 普通的」：下面三条断言共用同一批节点（顺序取文档序）。
      const allChips = [...review.querySelectorAll('[data-skill-gap]')];
      const thinChips = [...review.querySelectorAll('[data-skill-gap-thin="1"]')];
      const wantThinNames = [...seenNew.slice(0, 3), ...seenStale.slice(0, 3)]
        .filter(item => item.thinDescription === true).map(item => item.skill).sort();
      add('带 data-skill-gap-thin="1" 的 chip 数 = 每组前 3 条里的薄条数之和（min(该组薄数,3) 口径）',
        thinChips.length === wantThinChips
        && thinChips.map(chip => chip.getAttribute('data-skill-gap')).sort().join('|') === wantThinNames.join('|'),
        '标记 chip=' + thinChips.length + ' 个' + (thinChips.length ? '（' + textOf(thinChips) + '）' : '')
        + ' · 期望 ' + wantThinChips + ' 个（新来的 ' + wantThinNew + ' / 一直被跳过的 ' + wantThinStale
        + ' · totals.thinGaps=' + String(thinTotal) + ' 是全量，不参与这条）');
      add('带标记的 chip 文本里都含「描述短」（属性与文案成对，不是只有属性）',
        thinChips.length === wantThinChips && thinChips.every(chip => clean(chip).includes('描述短')),
        thinChips.length ? thinChips.map(chip => clean(chip)).join(' · ') : '没有带标记的 chip');
      // 只有薄的才有这个属性：普通 chip 上不许出现（属性是解释的入口，不是装饰）。
      const plainChips = [...review.querySelectorAll('[data-skill-gap]:not([data-skill-gap-thin])')];
      add('普通 chip 没有 data-skill-gap-thin 属性（只有薄的才带）',
        plainChips.every(chip => !chip.hasAttribute('data-skill-gap-thin'))
        && plainChips.length + thinChips.length === allChips.length,
        '普通 ' + plainChips.length + ' 个 · 薄 ' + thinChips.length + ' 个 · 合计 ' + allChips.length);
      // 组标题右侧的提示：只在有薄条的那一组出现，数字 = 该组渲染出来的薄条数。
      const hintOf = kind => {
        const group = groupOf(kind);
        const hint = group ? group.querySelector('.skill-review-thin-hint') : null;
        return { node: !!hint, text: clean(hint) };
      };
      const newHint = hintOf('newcomer');
      const staleHint = hintOf('stale');
      if (thinTotal > 0) {
        add('totals.thinGaps>0：至少一个组标题右侧带「N 条描述短」（且每组数字 = 该组渲染条数）',
          (!!groupOf('newcomer') && newHint.node === (wantThinNew > 0)) 
          && (!groupOf('newcomer') || newHint.text === (wantThinNew ? wantThinNew + ' 条描述短' : ''))
          && (!groupOf('stale') || staleHint.node === (wantThinStale > 0))
          && (!groupOf('stale') || staleHint.text === (wantThinStale ? wantThinStale + ' 条描述短' : ''))
          && (newHint.node || staleHint.node),
          '新来的提示=' + JSON.stringify(newHint.text) + '（期望 ' + wantThinNew + '） · 一直被跳过的提示='
          + JSON.stringify(staleHint.text) + '（期望 ' + wantThinStale + '） · totals.thinGaps=' + String(thinTotal));
      } else {
        add('totals.thinGaps==0：整页没有 .skill-review-thin-hint（也没有薄 chip）',
          !review.querySelector('.skill-review-thin-hint') && thinChips.length === 0,
          '提示 ' + review.querySelectorAll('.skill-review-thin-hint').length + ' 个 · 薄 chip '
          + thinChips.length + ' 个');
      }

      add('两组 chip 合计 ≤ 6（每组最多 3 个）', allChips.length <= 6,
        'chips=' + allChips.length + ' · ' + (textOf(allChips) || '无'));
      // 位置：复盘条在页头之下、技能列表之上（同一批节点按文档序取第一个）。
      const order = [...document.querySelectorAll('[data-skill-review], .skills-layout')];
      add('复盘条排在技能列表之上', order.length >= 2 && order[0] === review,
        order.map(node => node.hasAttribute('data-skill-review') ? '复盘条' : '列表').join(' → ') || '没有节点');
      // 同一份台账也渲染在左栏小字里：第一颗 chip 的技能那行必须写着「读 0」。
      const firstGap = allChips.length ? allChips[0].getAttribute('data-skill-gap') : '';
      const row = [...document.querySelectorAll('.skills-item:not(.is-ghost)')]
        .find(node => clean(node.querySelector('.skills-item-head b')) === firstGap);
      const usage = row ? clean(row.querySelector('.skills-item-usage')) : '';
      add('左栏同一技能的小字也写着「读 0」（一次请求喂两处）',
        !!row && /读 0$/.test(usage) || (!!row && /读 0\\b/.test(usage)),
        firstGap + ' → ' + (usage || '（这一行不在当前清单里）'));
      // 「每块仍在视口内」：复盘条本体与两个组（存在才算）都不许横向越界，也都要落在可见高度里。
      const boxes = [review, groupOf('newcomer'), groupOf('stale')].filter(Boolean)
        .map(node => node.getBoundingClientRect());
      add('复盘条与两个组都在视口内（左右不越界、整体在可见高度里）',
        boxes.every(rect => rect.left >= -2 && rect.right <= window.innerWidth + 2
          && rect.top >= -2 && rect.bottom <= window.innerHeight + 2),
        boxes.map(rect => '[' + Math.round(rect.left) + ',' + Math.round(rect.top) + ' → '
          + Math.round(rect.right) + ',' + Math.round(rect.bottom) + ']').join(' · ')
        + ' · 视口=' + window.innerWidth + 'x' + window.innerHeight);
      return { checks };
    })()`,
    // 0.85.0「只看描述短」的切换是**交互**，而上面那段 expression 会被 pollChecks 反复求值
    // （第一次全 pass 才停），把点击塞进去会重复点、来回翻转，所以开关断言全放在这里。
    //
    // 「请求 URL」的取法：`performance.getEntriesByType('resource')`，不用 Network.requestWillBeSent。
    // 理由：CDP 监听只能在 after 里挂，而「点一下才发请求」发生在挂监听之前——监听器只听见未来；
    // resource timing 已经在页面里留了完整 URL（含 query），一次 evaluate 就能拿到这个页面发过的
    // 全部 /api/skills/usage 请求，而且不需要我自己再 fetch 一遍（自己 fetch 会凭空造出一条
    // thinOnly=1 记录，把「点击触发」这个因果搅浑）。
    after: async ({ cdp, seed }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail == null ? '' : String(detail) });
      const waitFor = async (script, tries = 40, gap = 150) => {
        for (let attempt = 0; attempt < tries; attempt += 1) {
          const value = await evaluate(cdp, script);
          if (value) return value;
          await sleep(gap);
        }
        return null;
      };
      // 复盘条的一份快照。组标题只取「本体」：右侧那句「N 条描述短」筛选态会被撤掉，
      // 拿整段文本比会把「提示消失」误判成「totals 变了」——这里要证的是全量数字不动。
      const SNAPSHOT = `(() => {
        const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
        const review = document.querySelector('[data-skill-review]');
        if (!review) return null;
        const baseTitle = kind => {
          const group = review.querySelector('[data-skill-gap-group="' + kind + '"]');
          if (!group) return null;
          const title = group.querySelector('.skill-review-group-title');
          if (!title) return null;
          const clone = title.cloneNode(true);
          clone.querySelectorAll('.skill-review-thin-hint').forEach(node => node.remove());
          return clean(clone);
        };
        const button = review.querySelector('[data-skill-review-thin]');
        const chips = [...review.querySelectorAll('[data-skill-gap]')];
        return {
          pressed: button ? button.getAttribute('aria-pressed') : 'missing',
          label: clean(button),
          lead: clean(review.querySelector('.skill-review-lead')),
          newcomerTitle: baseTitle('newcomer'),
          staleTitle: baseTitle('stale'),
          chips: chips.map(node => node.getAttribute('data-skill-gap')),
          allThin: chips.length > 0
            && chips.every(node => node.getAttribute('data-skill-gap-thin') === '1'),
          hints: review.querySelectorAll('.skill-review-thin-hint').length,
          more: review.querySelectorAll('.skill-review-more').length,
          emptyThin: clean(review.querySelector('.skill-review-empty-thin')),
        };
      })()`;
      const GROUPS = `(() => {
        const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
        const of = kind => {
          const group = document.querySelector('[data-skill-gap-group="' + kind + '"]');
          if (!group) return null;
          return {
            chips: [...group.querySelectorAll('[data-skill-gap]')].map(node => node.getAttribute('data-skill-gap')),
            more: clean(group.querySelector('.skill-review-more')),
          };
        };
        return { newcomer: of('newcomer'), stale: of('stale') };
      })()`;
      const usageRequests = () => evaluate(cdp, `(() => performance.getEntriesByType('resource')
        .map(entry => entry.name)
        .filter(name => name.includes('/api/skills/usage')))()`);
      const clickFilter = async () => clickWithScript(cdp, `
        const button = document.querySelector('[data-skill-review] [data-skill-review-thin]');
        if (!button) return { missing: '复盘条上没有「只看描述短」按钮' };
        button.scrollIntoView({ block: 'center' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);

      const before = await evaluate(cdp, SNAPSHOT);
      if (!before) {
        // 空实例（totals.gaps === 0）复盘条整块不渲染——开关在块里，也就无处可点。
        // 上面的 expression 已经断言过「整块不该出现」，这里如实记一笔跳过，不假通过交互。
        add('空实例：复盘条不存在，「只看描述短」无处可点（跳过交互）', true, '没有 [data-skill-review]');
        return checks;
      }
      add('点之前开关是关的（aria-pressed=false，标签只有「只看描述短」）',
        before.pressed === 'false' && before.label === '只看描述短',
        'aria-pressed=' + before.pressed + ' · 标签=' + JSON.stringify(before.label));
      if (before.pressed !== 'false') return checks;

      const click = await clickFilter();
      add('能用真实鼠标点中「只看描述短」（命中点没被别的元素挡住）',
        click.ok, click.ok ? '坐标 ' + click.spot.x + ',' + click.spot.y : String(click.detail));
      if (!click.ok) return checks;
      const pressedOn = await waitFor(`(() => {
        const button = document.querySelector("[data-skill-review] [data-skill-review-thin]");
        return !!button && button.getAttribute('aria-pressed') === 'true';
      })()`);
      add('点一下 → aria-pressed 变成 true（筛选态生效）', !!pressedOn, pressedOn ? 'aria-pressed=true' : '等了 6s 仍是 false');

      // 点击对应的那次请求：从 resource timing 里找 thinOnly=1 的那条（页面自己发的，不是我补的）。
      const thinUrls = await waitFor(`(() => {
        const urls = performance.getEntriesByType('resource').map(entry => entry.name)
          .filter(name => name.includes('/api/skills/usage') && name.includes('thinOnly=1'));
        return urls.length ? urls : null;
      })()`);
      const thinUrl = Array.isArray(thinUrls) && thinUrls.length ? thinUrls[thinUrls.length - 1] : '';
      let parsed = null;
      try { parsed = thinUrl ? new URL(thinUrl) : null; } catch { parsed = null; }
      add('点击发出的请求就是 /api/skills/usage?days=7&thinOnly=1（服务端筛，不是前端本地过滤）',
        !!parsed && parsed.pathname === '/api/skills/usage'
        && parsed.searchParams.get('days') === '7' && parsed.searchParams.get('thinOnly') === '1',
        thinUrl || '（resource timing 里没有 thinOnly=1 的请求）');
      add('一次点击只发一趟薄视图请求（不是每帧轮询 / 不是双击发两趟）',
        Array.isArray(thinUrls) && thinUrls.length === 1,
        'thinOnly=1 的请求 ' + (Array.isArray(thinUrls) ? thinUrls.length : 0) + ' 条');

      // 拿服务端薄视图当期望值（这条 fetch 发生在上面 URL 断言之后，不会污染「点击触发」的因果）。
      const thinBody = await evaluate(cdp, `(async () => {
        try {
          const response = await fetch('/api/skills/usage?days=7&thinOnly=1');
          return response.ok ? await response.json() : { error: response.status };
        } catch (error) { return { error: String(error) }; }
      })()`);
      const thinGaps = thinBody && Array.isArray(thinBody.gaps) ? thinBody.gaps : [];
      add('薄视图接口回显 thinOnly=true，且 gaps 里每条都是 thinDescription=true（服务端真筛了）',
        !!thinBody && thinBody.thinOnly === true
        && thinGaps.every(item => item.thinDescription === true),
        thinBody && thinBody.error ? '请求失败：' + thinBody.error
          : 'thinOnly=' + String(thinBody && thinBody.thinOnly) + ' · gaps='
            + thinGaps.map(item => item.skill + (item.thinDescription === true ? ',薄' : ',非薄')).join(' · ') || '（gaps 为空）');
      // 契约：totals 是分母，不许跟着筛选跳。接口层逐字段对一次，DOM 层（标题文字）再对一次。
      const thinFull = await evaluate(cdp, `(async () => {
        try {
          const response = await fetch('/api/skills/usage?days=7');
          return response.ok ? await response.json() : { error: response.status };
        } catch (error) { return { error: String(error) }; }
      })()`);
      const totalsKeys = ['picked', 'searched', 'read', 'skills', 'gaps', 'newcomers', 'thinGaps'];
      const totalsText = body => body && body.totals
        ? totalsKeys.map(key => key + '=' + body.totals[key]).join(' · ') : '（没有 totals）';
      add('薄视图的 totals 与全量逐字段相等（thinOnly 只换名单，不动分母）',
        !!thinFull && !!thinFull.totals && !!thinBody && !!thinBody.totals
        && totalsKeys.every(key => thinFull.totals[key] === thinBody.totals[key]),
        '全量 ' + totalsText(thinFull) + ' · 薄视图 ' + totalsText(thinBody));

      // 筛选态该渲染的名单：服务端薄视图里该组的**全部**条目。
      // 0.85.0 是「每组前 8 条 + 组内收一个『还有 N 条』」，0.86.0 把收口挪到复盘条末尾的
      // 翻页按钮上（一页 50 颗一页页翻），所以组内不再截断、组里也不再有自己的「还有 N 条」。
      const expectGroup = kind => {
        const list = thinGaps.filter(item => (kind === 'newcomer'
          ? item.kind === 'newcomer' : item.kind !== 'newcomer'));
        return { names: list.map(item => item.skill) };
      };
      const wantNew = expectGroup('newcomer');
      const wantStale = expectGroup('stale');
      const wantNames = [...wantNew.names, ...wantStale.names].join('|');
      // 等 DOM 真的换成服务端那份（不是切换瞬间那个「全量里能看见的薄条」兜底）。
      const settled = await waitFor(`(() => {
        const review = document.querySelector('[data-skill-review]');
        if (!review) return null;
        const names = [...review.querySelectorAll('[data-skill-gap]')]
          .map(node => node.getAttribute('data-skill-gap')).join('|');
        return names === ${JSON.stringify('PLACEHOLDER')} ? names : null;
      })()`.replace('"PLACEHOLDER"', JSON.stringify(wantNames)));
      const after = await evaluate(cdp, SNAPSHOT);
      const groupsOn = await evaluate(cdp, GROUPS);
      add('筛选态 chip 名单 = 服务端薄视图里该组前 8 条（顺序也一致）', !!settled,
        (after ? after.chips.join(' · ') : '?') + ' · 期望 ' + (wantNames || '（空）'));
      if (thinGaps.length === 0) {
        // 一条薄缺口都没有：块仍要在（「没有薄缺口」是结论），组内给一行空态文案。
        add('薄视图为空时整块仍渲染，并给出「没有描述太短的缺口」（不像是筛选把数据弄丢了）',
          !!after && after.emptyThin === '没有描述太短的缺口' && after.chips.length === 0,
          after ? '空态文案=' + JSON.stringify(after.emptyThin) + ' · chips=' + after.chips.length
            : '复盘条不见了');
        add('薄视图为空时不渲染任何组（空组不留壳）', !groupsOn.newcomer && !groupsOn.stale,
          '新来的组=' + (groupsOn.newcomer ? '有' : '无') + ' · 一直被跳过的组='
          + (groupsOn.stale ? '有' : '无'));
      } else {
        add('筛选态所有 chip 都带 data-skill-gap-thin="1"（整排都是薄的，没有漏网的普通 chip）',
          !!after && after.allThin,
          after ? 'chips=' + after.chips.length + ' · 带标记的=' + (after.allThin ? '全部' : '不是全部') : '复盘条不见了');
        add('筛选态没有「没有描述太短的缺口」空态文案（有薄条时不该出现结论行）',
          !!after && after.emptyThin === '', after ? JSON.stringify(after.emptyThin) : '复盘条不见了');
      }
      const groupOk = (group, want) => {
        if (!want.names.length) return group === null;            // 该组没有薄 gap：整组不渲染
        return !!group && group.chips.join('|') === want.names.join('|')
          && group.more === '';                                   // 0.86.0：组内不再收口
      };
      add('筛选态一页全摊开：组内 chip = 服务端薄视图里该组的全部条目（0.86.0 翻页挪到条末）',
        (thinGaps.length === 0 ? !groupsOn.newcomer && !groupsOn.stale : groupOk(groupsOn.newcomer, wantNew))
        && (thinGaps.length === 0 || groupOk(groupsOn.stale, wantStale)),
        '新来的=' + (groupsOn.newcomer
          ? groupsOn.newcomer.chips.length + ' 颗 · ' + JSON.stringify(groupsOn.newcomer.more) : '无组')
        + ' · 一直被跳过的=' + (groupsOn.stale
          ? groupsOn.stale.chips.length + ' 颗 · ' + JSON.stringify(groupsOn.stale.more) : '无组')
        + ' · 期望 新来的 ' + wantNew.names.length + ' 颗 · 一直被跳过的 ' + wantStale.names.length + ' 颗');
      // 筛选态整排都是薄的，「N 条描述短」这句提示没有信息量，必须撤掉；组标题里的全量数字不许变。
      add('筛选态组标题右侧的「N 条描述短」全部撤掉（整排都是薄的，提示没信息量）',
        !!after && after.hints === 0, after ? '提示节点 ' + after.hints + ' 个' : '复盘条不见了');
      add('开关打开后首行（totals.gaps）与组标题的全量数字一字不变（totals 不随筛选跳变）',
        !!after && after.lead === before.lead
        && (after.newcomerTitle === null ? wantNew.names.length === 0 : after.newcomerTitle === before.newcomerTitle)
        && (after.staleTitle === null ? wantStale.names.length === 0 : after.staleTitle === before.staleTitle),
        '首行 ' + JSON.stringify(before.lead) + ' → ' + JSON.stringify(after && after.lead)
        + ' · 新来的 ' + JSON.stringify(before.newcomerTitle) + ' → ' + JSON.stringify(after && after.newcomerTitle)
        + ' · 一直被跳过的 ' + JSON.stringify(before.staleTitle) + ' → ' + JSON.stringify(after && after.staleTitle));
      add('筛选态按钮标签带当前视图条数（只看描述短 · N 条）',
        !!after && after.label === '只看描述短 · ' + thinGaps.length + ' 条',
        after ? JSON.stringify(after.label) + ' · 期望 ' + JSON.stringify('只看描述短 · ' + thinGaps.length + ' 条') : '复盘条不见了');

      // 再点一次：回到全量视图，且不许为了「回去」再拉一趟全量（那份一直在内存里）。
      const requestsBeforeOff = ((await usageRequests()) || []).length;
      const clickOff = await clickFilter();
      add('再点一次能关掉筛选（真实鼠标）', clickOff.ok,
        clickOff.ok ? '坐标 ' + clickOff.spot.x + ',' + clickOff.spot.y : String(clickOff.detail));
      const pressedOff = await waitFor(`(() => {
        const button = document.querySelector("[data-skill-review] [data-skill-review-thin]");
        return !!button && button.getAttribute('aria-pressed') === 'false';
      })()`);
      add('再点一次 → aria-pressed 回到 false（恢复全量视图）', !!pressedOff,
        pressedOff ? 'aria-pressed=false' : '等了 6s 仍是 true');
      const restored = await evaluate(cdp, SNAPSHOT);
      const groupsOff = await evaluate(cdp, GROUPS);
      const requestsAfterOff = ((await usageRequests()) || []).length;
      add('关掉筛选后 chip 名单与点开之前一模一样（顺序也一致）',
        !!restored && restored.chips.join('|') === before.chips.join('|'),
        (restored ? restored.chips.join(' · ') : '?') + ' · 点开之前 ' + before.chips.join(' · '));
      add('关掉后每组回到 ≤3 颗、没有「还有 N 条」、没有空态结论（原行为一字不差）',
        !!restored && !restored.emptyThin && restored.more === 0
        && (!groupsOff.newcomer || (groupsOff.newcomer.chips.length <= 3 && !groupsOff.newcomer.more))
        && (!groupsOff.stale || (groupsOff.stale.chips.length <= 3 && !groupsOff.stale.more)),
        '新来的=' + (groupsOff.newcomer ? groupsOff.newcomer.chips.length + ' 颗' : '无组')
        + ' · 一直被跳过的=' + (groupsOff.stale ? groupsOff.stale.chips.length + ' 颗' : '无组')
        + ' · 「还有 N 条」节点 ' + (restored ? restored.more : '?') + ' 个');
      add('关掉时复用已有的全量数据：没有再发一趟 /api/skills/usage',
        requestsAfterOff === requestsBeforeOff,
        '关之前 ' + requestsBeforeOff + ' 条 · 关之后 ' + requestsAfterOff + ' 条');
      add('关掉后「N 条描述短」提示与点开之前一致（回到原行为）',
        !!restored && restored.hints === before.hints,
        (restored ? restored.hints : '?') + ' 个 · 点开之前 ' + before.hints + ' 个');

      // ------------------------------------------ 0.86.0：薄缺口多到一页装不下也得能看完
      //
      // 这一段**故意排在旧断言之后**：一播种 60 条薄缺口，上面那几条「筛选态一页全摊开」
      // 「关掉之后回到 ≤3 颗」的期望值就全变了——先播种等于把旧断言变成自欺。所以顺序是
      // 旧断言全部跑完 → 补数据 → 重载页面 → 量翻页。
      //
      // 数据怎么来：台账（`skill_usage_daily`）没有写入口，所以技能本体走 `PUT /api/skills`
      // （描述 3 个字，够短），台账行直接写测试实例的 lumen.db（见上面 seedThinPageLedger 的注释）。
      const thinBase = seed && seed.base ? seed.base : '';
      let baseThin = 0;
      let baseThinDetail = '没有播种上下文（before 没跑？）';
      if (thinBase) {
        try {
          const response = await fetch(`${thinBase}/api/skills/usage?days=7&thinOnly=1`);
          const payload = response.ok ? await response.json() : null;
          baseThin = payload
            ? (typeof payload.matched === 'number' ? payload.matched
              : (Array.isArray(payload.gaps) ? payload.gaps.length : 0))
            : 0;
          baseThinDetail = payload
            ? `matched=${String(payload.matched)} · hasMore=${String(payload.hasMore)}`
              + ` · gaps=${Array.isArray(payload.gaps) ? payload.gaps.length : '?'}`
            : `HTTP ${response.status}`;
        } catch (error) { baseThinDetail = `请求失败：${error.message}`; }
      }
      // 目标是「整屏正好 60 条薄缺口」：实例里本来就有一条（播种回合挑中的 e2e-demo），
      // 所以补 59 条。期望值只认这一个数——「写着 60、实际 61」的断言等于没断言。
      const wantThinTotal = Math.max(THIN_PAGE_TOTAL, baseThin + 1);
      const thinNames = Array.from({ length: wantThinTotal - baseThin },
        (_, index) => `${THIN_PAGE_PREFIX}${String(index + 1).padStart(2, '0')}`);
      const putSeed = await seedThinPageSkills(thinBase, thinNames);
      const ledgerSeed = await seedThinPageLedger(thinNames);
      add('播种：把薄缺口补到 60 条（技能走 PUT、台账行直接写测试实例的 lumen.db）',
        !!thinBase && putSeed.ok && ledgerSeed.ok,
        `播种前 ${baseThin} 条（${baseThinDetail}）· ${putSeed.detail} · ${ledgerSeed.detail}`);

      try {
        // 重载：页面是在播种之前加载的，不重载看不见这 60 条。重载顺带清掉 resource timing，
        // 下面「offset 从 0 到 50」的取证就只数这一次的请求。
        await cdp.send('Page.reload', { ignoreCache: false });
        let fresh = null;
        for (let attempt = 0; attempt < 80 && !fresh; attempt += 1) {
          await sleep(150);
          try { fresh = await evaluate(cdp, SNAPSHOT); } catch { fresh = null; }  // 导航中上下文会被销毁
          if (fresh && fresh.pressed !== 'false') fresh = null;
        }
        add('重载后复盘条回到默认态（筛选关着、全量视图）',
          !!fresh && fresh.pressed === 'false' && fresh.chips.length <= 6,
          fresh ? `aria-pressed=${fresh.pressed} · chips=${fresh.chips.length}` : '重载后 12s 内没有复盘条');
        if (!fresh) return checks;

        const reopen = await clickFilter();
        add('分页：真实鼠标再点开「只看描述短」', reopen.ok,
          reopen.ok ? `坐标 ${reopen.spot.x},${reopen.spot.y}` : String(reopen.detail));
        if (!reopen.ok) return checks;

        // 第一页：chip 数 = min(总条数, 50)、按钮在（`<button>`，不是 0.85.0 的 span）。
        // 为什么等「正好 50 颗」而不是「有 chip 有按钮就行」：请求在路上时页面先退化成
        // 「全量那 20 条里的薄条」，那几帧里也有 chip——早早取样会把兜底当第一页
        // （第一版就是这么假通过的）。按钮现在只在服务端那一页到手后才渲染，两个条件一起等。
        const firstPageSize = Math.min(wantThinTotal, 50);
        const page1 = await waitFor(`(() => {
          const review = document.querySelector('[data-skill-review]');
          const button = document.querySelector('[data-skill-review-more]');
          if (!review || !button) return null;
          const chips = [...review.querySelectorAll('[data-skill-gap]')];
          if (chips.length !== ${firstPageSize}) return null;
          const flat = text => String(text || '').replace(/\\s+/g, ' ').trim();
          return {
            chips: chips.length,
            allThin: chips.every(node => node.getAttribute('data-skill-gap-thin') === '1'),
            label: flat(button.textContent),
            disabled: button.disabled === true,
            tag: String(button.tagName),
            attr: button.getAttribute('data-skill-review-more') !== null,
          };
        })()`);
        const wantLabel = page1 ? `还有 ${Math.max(wantThinTotal - page1.chips, 0)} 条 · 再取 50` : '（没有第一页）';
        add('第一页最多 50 颗、整排都是薄缺口，末尾的「还有 N 条」是能点的 <button> 而不是 span',
          !!page1 && page1.chips > 0 && page1.chips <= 50 && page1.allThin
          && page1.tag === 'BUTTON' && page1.attr && page1.disabled === false,
          page1 ? `chips=${page1.chips} · 全薄=${page1.allThin} · 元素=${page1.tag}`
            + ` · data-skill-review-more=${page1.attr} · disabled=${page1.disabled}`
            : '12s 内没有 [data-skill-review-more]');
        add('按钮文案把「还有几条」和「这次再取几条」都说出来（N = matched − 已渲染，页长 50）',
          !!page1 && page1.label === wantLabel,
          page1 ? JSON.stringify(page1.label) + ' · 期望 ' + JSON.stringify(wantLabel) : '没有按钮');

        const thinPaging = async () => {
          const urls = (await usageRequests()) || [];
          return urls.filter(name => name.includes('thinOnly=1')).map(name => {
            try {
              const url = new URL(name);
              return { limit: url.searchParams.get('limit'), offset: url.searchParams.get('offset'), name };
            } catch { return null; }
          }).filter(Boolean);
        };
        const pageOneRequests = await thinPaging();
        add('第一页的请求带 limit=50&offset=0（分页参数是页面自己发的，不是这里补的）',
          pageOneRequests.length === 1
          && pageOneRequests[0].limit === '50' && pageOneRequests[0].offset === '0',
          pageOneRequests.map(item => `offset=${item.offset}&limit=${item.limit}`).join(' · ') || '没有 thinOnly=1 请求');

        // 点「还有 N 条 · 再取 50」：追加第二页。
        const clickMore = await clickWithScript(cdp, `
          const button = document.querySelector('[data-skill-review-more]');
          if (!button) return { missing: '复盘条上没有翻页按钮' };
          button.scrollIntoView({ block: 'center' });
          const rect = button.getBoundingClientRect();
          const x = Math.round(rect.x + rect.width / 2);
          const y = Math.round(rect.y + rect.height / 2);
          const hit = document.elementFromPoint(x, y);
          return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
            hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
        add('能用真实鼠标点中翻页按钮（命中点没被别的元素挡住）', clickMore.ok,
          clickMore.ok ? `坐标 ${clickMore.spot.x},${clickMore.spot.y}` : String(clickMore.detail));

        const lastPage = await waitFor(`(() => {
          const review = document.querySelector('[data-skill-review]');
          if (!review) return null;
          const chips = [...review.querySelectorAll('[data-skill-gap]')];
          const button = document.querySelector('[data-skill-review-more]');
          const error = review.querySelector('.skill-review-more-error');
          // 还在取：按钮还在、也没有错误行 → 继续等。
          if (button && !error) return null;
          const flat = text => String(text || '').replace(/\\s+/g, ' ').trim();
          return {
            chips: chips.length,
            thin: chips.filter(node => node.getAttribute('data-skill-gap-thin') === '1').length,
            button: !!button,
            error: error ? flat(error.textContent) : '',
          };
        })()`, 80, 200);
        add('点一下就把下一页**追加**进来：chip 数增加、最后正好 60 颗、仍然全是薄缺口',
          !!lastPage && lastPage.chips === wantThinTotal && lastPage.thin === wantThinTotal,
          lastPage ? `chips=${lastPage.chips}（其中薄 ${lastPage.thin}）· 期望 ${wantThinTotal}`
            : '16s 后还在「正在取…」');
        add('翻到最后一页按钮就消失（hasMore=false），也没有留下错误行（已渲染的一颗不丢）',
          !!lastPage && lastPage.button === false && lastPage.error === '',
          lastPage ? `按钮还在=${lastPage.button} · 错误行=${JSON.stringify(lastPage.error)}` : '没有终态');

        const pageTwoRequests = await thinPaging();
        add('第二页请求的 offset 从 0 递增到 50（翻的是下一页，不是从头再来）',
          pageTwoRequests.length === 2
          && pageTwoRequests[0].offset === '0' && pageTwoRequests[1].offset === '50'
          && pageTwoRequests[1].limit === '50',
          pageTwoRequests.map(item => `offset=${item.offset}&limit=${item.limit}`).join(' → ') || '没有 thinOnly=1 请求');
        add('两页之间只发了两趟请求（翻页不是每帧重发、也不是轮询）',
          pageTwoRequests.length === 2, `${pageTwoRequests.length} 条 thinOnly=1 请求`);

        // 关掉筛选 → 再打开：**分页累积必须清零**。
        // 不清零的话，下次点开「只看描述短」会把上一轮的 61 颗当成第一页：按钮上写着
        // 「还有 0 条」却还挂着半个名单，或者更糟——`offset` 从 61 起跳，中间那段永远看不见
        // （比如期间又冒出新薄缺口，它们排在中段，翻页直接从 61 开始就整段漏掉）。
        // 所以关掉时连 `usageThin` 一起丢掉，再打开必须重新 `offset=0` 取一趟。
        const closeAgain = await clickFilter();
        add('分页之后还能正常关掉筛选（真实鼠标）', closeAgain.ok,
          closeAgain.ok ? `坐标 ${closeAgain.spot.x},${closeAgain.spot.y}` : String(closeAgain.detail));
        const backToFull = closeAgain.ok ? await waitFor(SNAPSHOT, 40, 150) : null;
        add('关掉后回到只取一次的全量视图（aria-pressed=false、每组 ≤3 颗，累到的 61 颗不留在屏上）',
          !!backToFull && backToFull.pressed === 'false' && backToFull.chips.length <= 6,
          backToFull ? `aria-pressed=${backToFull.pressed} · chips=${backToFull.chips.length}` : '1 秒内没回到全量态');

        const reopenAgain = await clickFilter();
        const freshPage = reopenAgain.ok ? await waitFor(`(() => {
          const review = document.querySelector('[data-skill-review]');
          const button = document.querySelector('[data-skill-review-more]');
          if (!review || !button) return null;
          const chips = [...review.querySelectorAll('[data-skill-gap]')];
          if (chips.length !== ${firstPageSize}) return null;
          return { chips: chips.length, label: String(button.textContent || '').replace(/\\s+/g, ' ').trim() };
        })()`) : null;
        add('再打开时从第一页重新取（累积清零：又是 50 颗 + 「还有 N 条」，不是上一轮剩下的 61 颗）',
          !!freshPage && freshPage.label === wantLabel,
          freshPage ? `chips=${freshPage.chips} · ${JSON.stringify(freshPage.label)}` : '没有重新取到第一页');

        const pageThreeRequests = await thinPaging();
        add('重新打开确实又发了一趟 offset=0（复用的是「重取」而不是上一轮的缓存）',
          pageThreeRequests.length === 3 && pageThreeRequests[2].offset === '0'
          && pageThreeRequests[2].limit === '50',
          pageThreeRequests.map(item => `offset=${item.offset}&limit=${item.limit}`).join(' → ') || '没有 thinOnly=1 请求');

        // 负向：把手里的 limit 抠成 201，服务端必须 400。
        // 这一枪在 **Node 侧** 打：从页面发 4xx 会在 DevTools 里留一条 `Failed to load resource`，
        // 这组没有 allowErrors 白名单，console 门禁会把有意的探测判成事故。
        const rejectOne = async query => {
          try {
            const response = await fetch(`${thinBase}/api/skills/usage?days=7&${query}`);
            const payload = await response.json().catch(() => null);
            const message = payload
              ? (typeof payload.error === 'string' ? payload.error
                : (payload.error && typeof payload.error.message === 'string' ? payload.error.message : ''))
              : '';
            return { status: response.status, message };
          } catch (error) { return { status: 0, message: `请求失败：${error.message}` }; }
        };
        const limitBad = await rejectOne('thinOnly=1&limit=201&offset=0');
        add('limit=201 被拒：400「limit 必须是 1–200 的整数」（在 Node 侧发，页面不留 4xx）',
          limitBad.status === 400 && limitBad.message.includes('limit 必须是 1–200 的整数'),
          `HTTP ${limitBad.status} · ${JSON.stringify(limitBad.message)}`);
        const offsetBad = await rejectOne('thinOnly=1&limit=50&offset=');
        add('offset 空串被拒：400「offset 必须是 ≥0 的整数」（分页参数不静默当 0）',
          offsetBad.status === 400 && offsetBad.message.includes('offset 必须是 ≥0 的整数'),
          `HTTP ${offsetBad.status} · ${JSON.stringify(offsetBad.message)}`);
      } finally {
        const cleanedUp = await cleanThinPage({ base: thinBase, names: putSeed.names ?? thinNames });
        add('收尾：播种技能与台账行都删掉（60 条假缺口不留给后面的页组）', cleanedUp.ok, cleanedUp.detail);
      }
      return checks;
    },
  },
  {
    // 模型页窄屏（390×844）：既量布局（无横向溢出 / 卡片可见 / 模态 chip 行不越界），也量真实交互。
    // 交互为什么点「移除」而不是「设为默认」：播种数据里只有一张卡，且它已经是默认模型，
    // 「设为默认」是 disabled（点了也没反应，等于假通过）；「移除」会打开该模型的详情确认弹窗，
    // 弹窗里带 displayName + id，能证明「点的是第一张卡、弹的是这张卡」；点「取消」收尾，不改任何数据。
    key: 'models-narrow',
    path: '/models',
    title: '模型页 · 窄屏（390×844）',
    viewport: { width: 390, height: 844, mobile: true },
    timeout: 20000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const box = node => node ? node.getBoundingClientRect() : null;
      const shown = node => { const rect = box(node); return !!rect && rect.width > 0 && rect.height > 0; };
      const page = document.querySelector('.models-page');
      const shell = document.querySelector('.models-shell');
      const main = document.querySelector('.models-main');
      add('模型页骨架存在（.models-page / .models-shell / .models-main）', !!page && !!shell && !!main,
        'page=' + (page ? '有' : '无') + ' · shell=' + (shell ? '有' : '无') + ' · main=' + (main ? '有' : '无'));
      add('视口确实被压到 390 宽', window.innerWidth <= 420, 'innerWidth=' + window.innerWidth);
      const doc = document.documentElement;
      add('没有横向溢出（scrollWidth 不超过视口）',
        doc.scrollWidth <= window.innerWidth + 2, 'scrollWidth=' + doc.scrollWidth + ' · innerWidth=' + window.innerWidth);
      const cards = [...document.querySelectorAll('.models-grid .models-card:not(.models-card-skeleton)')];
      const visibleCards = cards.filter(shown);
      add('模型卡片至少一张可见（.models-card，排除加载骨架）',
        visibleCards.length >= 1, 'cards=' + cards.length + ' · visible=' + visibleCards.length);
      const chips = document.querySelector('.models-chips');
      const chipButtons = chips ? [...chips.querySelectorAll('button')] : [];
      const chipRect = box(chips);
      add('模态筛选 chip 行存在（.models-chips：全部 + 各模态）',
        !!chips && chipButtons.length >= 3,
        'chips=' + chipButtons.length + ' · 前两个=' + chipButtons.slice(0, 2).map(node => (node.textContent || '').trim()).join(' / '));
      // 行内横滚是允许的（.settings-tabs 同款做法），但不许把页面顶宽：右边界必须留在视口里，
      // 页面级 scrollWidth 由上面那条单独管，这里不重复判 overflow。
      add('chip 行不出页面（右边界留在视口内；行内横滚与否交给 CSS）',
        !!chipRect && chipRect.right <= window.innerWidth + 2 && chipRect.left >= -1,
        'left=' + Math.round(chipRect ? chipRect.left : 0) + ' · right=' + Math.round(chipRect ? chipRect.right : 0)
          + ' · innerWidth=' + window.innerWidth
          + ' · 行内 ' + (chips ? chips.scrollWidth : 0) + '/' + (chips ? chips.clientWidth : 0));
      const defaultCard = visibleCards.find(card => card.querySelector('.models-default'));
      add('卡片上有选中态（默认模型带 .models-default 徽标）', !!defaultCard,
        defaultCard ? '默认卡片=' + ((defaultCard.querySelector('h3') || {}).textContent || '').trim() : '没有 .models-default');
      return { checks };
    })()`,
    // 交互部分：卡片在折叠线以下，先把「移除」滚到视口中间再取中心 + elementFromPoint 命中，
    // 命中目标就是按钮本身才派发 CDP 鼠标事件（被遮挡就如实报错，不退化成 el.click()）。
    after: async ({ cdp }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const spot = await evaluate(cdp, `(() => {
        const card = [...document.querySelectorAll('.models-grid .models-card')]
          .find(node => !node.classList.contains('models-card-skeleton'));
        if (!card) return null;
        const button = [...card.querySelectorAll('button')]
          .find(node => (node.getAttribute('aria-label') || '').startsWith('移除模型'));
        if (!button) return null;
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return {
          x, y,
          label: button.getAttribute('aria-label') || '',
          title: ((card.querySelector('h3') || {}).textContent || '').trim(),
          id: ((card.querySelector('.models-id') || {}).textContent || '').trim(),
          hit: hit ? String(hit.className || hit.tagName) : '',
          inside: !!hit && (hit === button || button.contains(hit)),
        };
      })()`);
      const dialogName = '真鼠标点第一张卡片的「移除」后出现该模型的详情弹窗（role=dialog · 「移除模型」· 含模型 ID）';
      const closeName = '点「取消」关掉弹窗，模型卡片没被删掉（只读收尾）';
      if (!spot) {
        add(dialogName, false, '找不到第一张卡片上的「移除」按钮');
        add(closeName, false, '没有走到点击');
        return checks;
      }
      if (!spot.inside) {
        add(dialogName, false, '命中点被别的元素挡住（' + spot.hit + '），没有派发鼠标事件');
        add(closeName, false, '没有走到点击');
        return checks;
      }
      await dispatchRealClick(cdp, spot.x, spot.y);
      const dialog = await pollChecks(cdp, `(() => {
        const node = document.querySelector('.modal-overlay .modal.models-dialog[role=dialog]');
        const title = node ? (((node.querySelector('h2') || {}).textContent) || '').trim() : '';
        const copy = node ? (((node.querySelector('.models-dialog-copy') || {}).textContent) || '') : '';
        const hasId = copy.includes(${JSON.stringify(spot.id)});
        return { checks: [{
          name: ${JSON.stringify(dialogName)},
          pass: !!node && title === '移除模型' && hasId && copy.includes(${JSON.stringify(spot.title)}),
          detail: 'dialog=' + (node ? '有' : '无') + ' · 标题=' + JSON.stringify(title)
            + ' · 命中 ' + ${JSON.stringify(spot.label)} + ' (${spot.x},${spot.y}) · 含模型 ' + ${JSON.stringify(spot.id)} + '：' + (hasId ? '是' : '否'),
        }]};
      })()`, 8000);
      if (dialog.checks.length) checks.push(...dialog.checks);
      else add(dialogName, false, '8 秒内没有读到弹窗断言结果');
      const cancel = await evaluate(cdp, `(() => {
        const node = document.querySelector('.modal-overlay .modal.models-dialog[role=dialog]');
        if (!node) return null;
        const button = [...node.querySelectorAll('button')].find(item => (item.textContent || '').trim() === '取消');
        if (!button) return null;
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, hit: hit ? String(hit.className || hit.tagName) : '', inside: !!hit && (hit === button || button.contains(hit)) };
      })()`);
      if (cancel && cancel.inside) await dispatchRealClick(cdp, cancel.x, cancel.y);
      const closed = await pollChecks(cdp, `(() => {
        const node = document.querySelector('.modal-overlay .modal.models-dialog');
        const cards = document.querySelectorAll('.models-grid .models-card:not(.models-card-skeleton)').length;
        return { checks: [{
          name: ${JSON.stringify(closeName)},
          pass: !node && cards >= 1,
          detail: '弹窗=' + (node ? '还在' : '已关') + ' · 卡片=' + cards + ' 张'
            + ' · 取消点=' + ${cancel && cancel.inside ? "'CDP 鼠标'" : "'没点到（被遮挡或没找到）'"},
        }]};
      })()`, 5000);
      if (closed.checks.length) checks.push(...closed.checks);
      else add(closeName, false, '5 秒内没有读到收尾断言结果');
      return checks;
    },
  },
  {
    // 协作页窄屏（390×844）：四个 tab 复用 .settings-tabs（自带 overflow:auto，横向滚动留在行内），
    // 所以页面级只量 documentElement.scrollWidth；tab 能不能切、切完容器在不在，都在这里切一遍看。
    key: 'collab-narrow',
    path: '/collab',
    title: '协作页 · 窄屏（390×844）',
    viewport: { width: 390, height: 844, mobile: true },
    timeout: 20000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
      add('协作页骨架存在（.collab-page / .page-inner）',
        !!document.querySelector('.collab-page') && !!document.querySelector('.collab-page .page-inner'));
      add('视口确实被压到 390 宽', window.innerWidth <= 420, 'innerWidth=' + window.innerWidth);
      const doc = document.documentElement;
      add('没有横向溢出（scrollWidth 不超过视口）',
        doc.scrollWidth <= window.innerWidth + 2, 'scrollWidth=' + doc.scrollWidth + ' · innerWidth=' + window.innerWidth);
      const tabs = [...document.querySelectorAll('.collab-tabs [role=tab]')];
      const labels = tabs.map(clean);
      add('四个 tab 都在且可点（设备 / 配对 / 同步 / 冲突）',
        tabs.length === 4 && ['设备', '配对', '同步', '冲突'].every(word => labels.some(label => label.startsWith(word)))
          && tabs.every(item => !item.disabled),
        'tabs=' + tabs.length + ' · ' + (labels.join(' / ') || '无'));
      const conflictTab = tabs.find(item => clean(item).startsWith('冲突'));
      if (conflictTab && conflictTab.getAttribute('aria-selected') !== 'true') conflictTab.click();
      add('点「冲突」后该 tab 变成选中态',
        !!conflictTab && conflictTab.getAttribute('aria-selected') === 'true' && conflictTab.classList.contains('selected'),
        conflictTab ? 'aria-selected=' + conflictTab.getAttribute('aria-selected') + ' · class=' + conflictTab.className : '没有「冲突」tab');
      const toolbar = document.querySelector('.collab-toolbar');
      const container = document.querySelector('.collab-conflicts');
      add('切到「冲突」后容器出现（.collab-toolbar / .collab-conflicts）',
        !!toolbar && !!container, 'toolbar=' + (toolbar ? '有' : '无') + ' · conflicts=' + (container ? '有' : '无'));
      const items = document.querySelectorAll('.collab-conflict');
      const empty = document.querySelector('.collab-empty');
      const emptyCard = document.querySelector('.collab-card');
      add('空态文案或冲突列表二者其一存在',
        (!!empty && clean(emptyCard).includes('没有待处理的冲突')) || items.length > 0,
        '空态=' + (empty ? JSON.stringify(clean(empty).slice(0, 40)) : '无') + ' · 列表=' + items.length + ' 条');
      return { checks };
    })()`,
  },
  {
    // 设置页窄屏（390×844）：左边 7 个 tab 排成一行，行自带 overflow:auto，页面不该被顶宽。
    // 关键坑在「看不看得见」：tabpanel 用 hidden 挂起、通用面板要等 settings 异步取回来才渲染，
    // 所以标题一律 scrollIntoView 之后读 getBoundingClientRect（display:none 的节点 height=0，骗不过去）；
    // 只查 textContent 会把「DOM 里有值但被 display:none 藏起来」当成通过。
    key: 'settings-narrow',
    path: '/settings',
    title: '设置页 · 窄屏（390×844）',
    viewport: { width: 390, height: 844, mobile: true },
    timeout: 20000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
      add('设置页骨架存在（.settings-page / .settings-tabs）',
        !!document.querySelector('.settings-page') && !!document.querySelector('.settings-tabs'));
      add('视口确实被压到 390 宽', window.innerWidth <= 420, 'innerWidth=' + window.innerWidth);
      const doc = document.documentElement;
      add('没有横向溢出（scrollWidth 不超过视口）',
        doc.scrollWidth <= window.innerWidth + 2, 'scrollWidth=' + doc.scrollWidth + ' · innerWidth=' + window.innerWidth);
      const tabs = [...document.querySelectorAll('.settings-tabs [role=tab]')];
      const labels = tabs.map(clean);
      const row = tabs.length ? tabs[0].closest('.settings-tabs') : null;
      const rowRect = row ? row.getBoundingClientRect() : null;
      // 0.67.0 起多了「会话预设」Tab：这里断言的是「顺序与数量都对」，而不是「恰好 7 个」，
      // 再加 Tab 时把词表补上就行，别为了让它变绿去删断言。
      const TAB_ORDER = ['提供商', '人设', '会话预设', '通用', '插件', 'MCP 服务', 'Prompt 模板', '关于'];
      add('左侧设置 tab 列表可见（' + TAB_ORDER.length + ' 个 tab 按顺序，第一排不出视口）',
        tabs.length === TAB_ORDER.length && !!rowRect && rowRect.height > 0 && rowRect.right <= window.innerWidth + 2
          && TAB_ORDER.every((word, index) => labels[index] === word),
        'tabs=' + tabs.length + ' · ' + (labels.join(' / ') || '无')
          + (rowRect ? ' · 行 right=' + Math.round(rowRect.right) : ''));
      const general = tabs.find(item => clean(item) === '通用');
      if (general && general.getAttribute('aria-selected') !== 'true') general.click();
      add('点「通用」后该 tab 选中',
        !!general && general.getAttribute('aria-selected') === 'true' && general.classList.contains('selected'),
        general ? 'aria-selected=' + general.getAttribute('aria-selected') : '没有「通用」tab');
      const measure = node => {
        if (!node) return null;
        node.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = node.getBoundingClientRect();
        const style = getComputedStyle(node);
        const painted = style.display !== 'none' && style.visibility !== 'hidden';
        return {
          top: Math.round(rect.top), bottom: Math.round(rect.bottom), height: Math.round(rect.height),
          visible: painted && rect.height > 0 && rect.top >= -1 && rect.bottom <= window.innerHeight + 2,
        };
      };
      const heading = (tag, text) => [...document.querySelectorAll('.settings-page ' + tag)].find(node => clean(node) === text);
      const memory = measure(heading('h3', '记忆节奏'));
      add('点「通用」后「记忆节奏」能滚到并真的可见（getBoundingClientRect，不看 textContent）',
        !!memory && memory.visible,
        memory ? 'top=' + memory.top + ' · bottom=' + memory.bottom + ' · height=' + memory.height + ' · 视口=0..' + window.innerHeight
          : 'DOM 里没有 h3「记忆节奏」');
      const network = measure(heading('h2', '网络与代理'));
      add('「网络与代理」能滚到并真的可见（getBoundingClientRect，不看 textContent）',
        !!network && network.visible,
        network ? 'top=' + network.top + ' · bottom=' + network.bottom + ' · height=' + network.height + ' · 视口=0..' + window.innerHeight
          : 'DOM 里没有 h2「网络与代理」');
      const widths = [...document.querySelectorAll('.settings-page input')]
        .map(node => Math.round(node.getBoundingClientRect().width)).filter(width => width > 0);
      add('通用面板的输入框没有被压成 0 宽（可见 input 宽度 > 40）',
        widths.length >= 1 && Math.max(...widths) > 40,
        'inputs=' + widths.length + ' · 最宽=' + (widths.length ? Math.max(...widths) : 0) + ' · 最窄=' + (widths.length ? Math.min(...widths) : 0));
      return { checks };
    })()`,
  },
  {
    // 轨迹页窄屏（390×844）：.traces-grid 在 1080px 断点换成单列，所以「左列表 → 右工作台」必须上下堆叠。
    // 堆叠只量两个 getBoundingClientRect()（工作台顶端不低于列表底端），不去读 media query 文本。
    // 「点了第一条」的证据不看文案：selectTrace 会把 ?trace=<id> 写进地址栏，所以查 location.search。
    // 瀑布有两种合法形态：有阶段行（.waterfall .waterfall-row 与每行一条 .waterfall-bar），
    // 或者 Waterfall 组件自己给的「这条回合没有记录阶段。」（class 是 .trace-empty，不是 .traces-empty——
    // 后者是加载中/详情空态，拿它判空态会把「正在读取阶段与尝试…」当成通过）。
    key: 'traces-narrow',
    url: keys.traceSession ? `/traces?session=${encodeURIComponent(keys.traceSession)}` : '/traces',
    title: '轨迹页 · 窄屏（390×844）· 切轨迹 / 点阶段 / 折叠瀑布 / 导出 JSON',
    viewport: { width: 390, height: 844, mobile: true },
    timeout: 25000,
    // 瀑布的折叠按钮只在「有子阶段」时才画出来，而真实回放的每个阶段都是顶层
    //（宿主只在 crates/lumen-agent/src/governance.rs:343 造 TraceSpan，parent_id 恒为 None），
    // 所以这里往临时库里补一个子阶段，让「点 twisty 折叠父阶段」这条交互真的点得到。
    // 会话钉在 --trace-session（或自动挑一个真有阶段行的会话），否则页面落在空会话上，瀑布是空的。
    before: async () => seedNestedTraceSpan(keys.traceSession),
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
      const box = node => node ? node.getBoundingClientRect() : null;
      add('轨迹页骨架存在（.traces-page / .traces-shell / .traces-hero）',
        !!document.querySelector('.traces-page') && !!document.querySelector('.traces-shell')
          && !!document.querySelector('.traces-hero'),
        'page=' + (document.querySelector('.traces-page') ? '有' : '无')
          + ' · shell=' + (document.querySelector('.traces-shell') ? '有' : '无')
          + ' · hero=' + (document.querySelector('.traces-hero') ? '有' : '无'));
      add('视口确实被压到 390 宽', window.innerWidth <= 420, 'innerWidth=' + window.innerWidth);
      const doc = document.documentElement;
      add('没有横向溢出（scrollWidth 不超过视口）',
        doc.scrollWidth <= window.innerWidth + 2, 'scrollWidth=' + doc.scrollWidth + ' · innerWidth=' + window.innerWidth);
      const list = document.querySelector('.traces-list');
      const bench = document.querySelector('.traces-workbench');
      add('轨迹列表与工作台都渲染了（.traces-list / .traces-workbench）', !!list && !!bench,
        'list=' + (list ? '有' : '无') + ' · workbench=' + (bench ? '有' : '无'));
      const lb = box(list); const bb = box(bench);
      if (lb && bb) {
        add('窄屏下列表与工作台纵向堆叠（工作台顶端不低于列表底端）', bb.top >= lb.bottom - 4,
          'list.top/bottom=' + Math.round(lb.top) + '/' + Math.round(lb.bottom)
            + ' · workbench.left/top=' + Math.round(bb.left) + '/' + Math.round(bb.top)
            + ' · 列表内滚 ' + list.scrollHeight + '/' + list.clientHeight);
      } else {
        add('窄屏下列表与工作台纵向堆叠（工作台顶端不低于列表底端）', false, '缺少 .traces-list 或 .traces-workbench');
      }
      const items = [...document.querySelectorAll('.traces-list .traces-item')];
      const listEmpty = document.querySelector('.traces-list .traces-empty');
      add('列表要么有轨迹项，要么给明确空态（.traces-item / .traces-empty）',
        items.length >= 1 || !!listEmpty,
        'items=' + items.length + ' · 空态=' + (listEmpty ? JSON.stringify(clean(listEmpty)) : '无'));
      if (items.length && !window.__e2eTracesNarrow) {
        const id = clean(items[0].querySelector('code'));
        window.__e2eTracesNarrow = { id };
        items[0].click();
      }
      add('点第一条轨迹后地址栏写上 ?trace=（.traces-item 的 onClick 走 selectTrace）',
        !!window.__e2eTracesNarrow && location.search.includes('trace='),
        '第一条=' + (window.__e2eTracesNarrow ? window.__e2eTracesNarrow.id || '（无 id 文本）' : '没有可点的项')
          + ' · search=' + (location.search || '（空）'));
      const board = document.querySelector('.traces-workbench .trace-board');
      const rows = [...document.querySelectorAll('.traces-workbench .waterfall .waterfall-row')];
      const bars = document.querySelectorAll('.traces-workbench .waterfall .waterfall-bar').length;
      const noSpans = clean(document.querySelector('.traces-workbench .trace-empty'));
      add('轨迹详情出现（.trace-board 带 data-status）', !!board,
        board ? 'data-status=' + (board.getAttribute('data-status') || '无') : '没有 .trace-board');
      add('瀑布有阶段行（.waterfall .waterfall-row 与每行一条 .waterfall-bar）或明确说「没有记录阶段」',
        (rows.length >= 1 && bars >= rows.length) || noSpans.includes('没有记录阶段'),
        'rows=' + rows.length + ' · bars=' + bars + ' · 空态=' + (noSpans ? JSON.stringify(noSpans) : '无'));
      const kpis = [...document.querySelectorAll('.traces-workbench .trace-kpi')];
      const visibleKpis = kpis.filter(node => { const rect = box(node); return !!rect && rect.width > 0 && rect.height > 0; });
      add('工作台的 KPI 卡都还在（.trace-kpi ≥ 6 且可见）',
        kpis.length >= 6 && visibleKpis.length === kpis.length,
        'kpis=' + kpis.length + ' · 可见=' + visibleKpis.length);
      return { checks };
    })()`,
    // 交互部分（真鼠标）：窄屏列表得真的能换轨迹才算「点得通」。种子只造了一轮，条数按实测走：
    // ≥2 条 → 点第二条（data-active 换人 + board 换 id + 地址栏 trace= 同步）；=1 条 → 断言没有可切换的
    // 第二项，且点第一条仍然进详情。两条分支都写成断言，不按假设写死。
    // 证据链刻意用三件套：data-active（点了哪一行）· .trace-id code 里的**全 id**（board 换没换）·
    // location.search（selectTrace 的 history.replaceState 真的写进去了）。列表项脚部的 code 只有 12 位
    // 前缀，只配做前缀比对，不能当全 id 用。
    after: async ({ cdp, downloads }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const branchName = '轨迹列表条数决定分支：只有 1 条时不渲染可切换的第二项，≥2 条才走「点第二条」';
      const switchName = '真鼠标点目标轨迹后详情跟着换（data-active 只剩它 · .trace-board 还在 · 地址栏 ?trace= 是它的全 id）';
      const layoutName = '切换轨迹后窄屏布局没塌（列表与工作台仍纵向堆叠 · 没有横向溢出 · KPI 卡还在）';

      // 幂等闸门 window.__e2eTracesNarrowSwitch：stage 从 listed → clicked 只走一次，重复调用不会重复点。
      const list = await evaluate(cdp, `(() => {
        const memory = window.__e2eTracesNarrowSwitch || (window.__e2eTracesNarrowSwitch = { stage: 'listed' });
        const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
        const items = [...document.querySelectorAll('.traces-list .traces-item')];
        return {
          stage: memory.stage,
          search: location.search || '',
          empty: clean(document.querySelector('.traces-list .traces-empty')),
          rows: items.map((node, index) => ({
            index,
            code: clean(node.querySelector('code')),
            active: node.getAttribute('data-active') === 'true',
            status: node.getAttribute('data-status') || '',
          })),
        };
      })()`);
      const rows = (list && list.rows) || [];
      const count = rows.length;
      const twoPlus = count >= 2;
      const targetIndex = twoPlus ? 1 : 0;
      add(branchName,
        twoPlus ? count >= 2 : count === 1,
        '列表 ' + count + ' 条 · 分支=' + (twoPlus ? '多条：点第 2 条' : count === 1 ? '单条：断言没有第二项、点第 1 条' : '空列表')
          + ' · 行=' + (rows.map(row => row.code + (row.active ? '*' : '') + '/' + row.status).join(' ') || '无')
          + ' · 空态=' + (list ? list.empty || '无' : '—')
          + ' · search=' + (list ? list.search || '（空）' : '—'));
      if (!count) {
        add(switchName, false, '列表里没有 .traces-item，没得点');
        add(layoutName, false, '没有走到切换');
        return checks;
      }

      const spot = await evaluate(cdp, `(() => {
        const memory = window.__e2eTracesNarrowSwitch || (window.__e2eTracesNarrowSwitch = { stage: 'listed' });
        const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
        const items = [...document.querySelectorAll('.traces-list .traces-item')];
        const node = items[${targetIndex}];
        if (!node) return { missing: '没有第 ' + (${targetIndex} + 1) + ' 条轨迹项' };
        node.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = node.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        const inside = !!hit && (hit === node || node.contains(hit));
        if (inside && memory.stage === 'listed') memory.stage = 'clicked';
        return {
          x, y, inside, code: clean(node.querySelector('code')), stage: memory.stage,
          hit: hit ? String(hit.className || hit.tagName) : '',
        };
      })()`);
      if (spot && spot.missing) {
        add(switchName, false, spot.missing);
        add(layoutName, false, '没有走到切换');
        return checks;
      }
      if (!spot.inside) {
        add(switchName, false, '命中点被别的元素挡住（' + spot.hit + '），没有派发鼠标事件');
      } else {
        await dispatchRealClick(cdp, spot.x, spot.y);
      }
      const switched = await pollChecks(cdp, `(() => {
        const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
        const items = [...document.querySelectorAll('.traces-list .traces-item')];
        const active = items.map((node, index) => node.getAttribute('data-active') === 'true' ? index : -1).filter(index => index >= 0);
        const board = document.querySelector('.traces-workbench .trace-board');
        const boardId = board ? clean(board.querySelector('.trace-id code')) : '';
        const code = items[${targetIndex}] ? clean(items[${targetIndex}].querySelector('code')) : '';
        const prefixOk = !!boardId && !!code && boardId.slice(0, code.length) === code;
        const trace = new URLSearchParams(location.search).get('trace') || '';
        const session = new URLSearchParams(location.search).get('session') || '';
        return { checks: [{
          name: ${JSON.stringify(switchName)},
          pass: active.length === 1 && active[0] === ${targetIndex} && !!board && !!board.getAttribute('data-status')
            && !!boardId && trace === boardId && prefixOk && !!session,
          detail: '点了第 ' + (${targetIndex} + 1) + ' 条（code=' + code + '）→ data-active 索引 [' + active.join(',') + ']'
            + ' · board=' + (board ? '有（data-status=' + board.getAttribute('data-status') + '）' : '无')
            + ' · board 全 id=' + (boardId || '—') + ' · 前缀一致=' + (prefixOk ? '是' : '否')
            + ' · 地址栏 trace=' + (trace || '（无）') + ' · session 参数=' + (session ? '有' : '无')
            + ' · search=' + (location.search || '（空）')
            + (${JSON.stringify(twoPlus)} ? '' : ' · 单条分支：没有第二项可切，点它仍进详情'),
        }]};
      })()`, 8000);
      if (switched.checks.length) checks.push(...switched.checks);
      else add(switchName, false, '8 秒内没有读到切换断言结果');

      const layout = await evaluate(cdp, `(() => {
        const list = document.querySelector('.traces-list');
        const bench = document.querySelector('.traces-workbench');
        const board = document.querySelector('.traces-workbench .trace-board');
        const doc = document.documentElement;
        const lb = list ? list.getBoundingClientRect() : null;
        const bb = bench ? bench.getBoundingClientRect() : null;
        return {
          stacking: !!lb && !!bb && bb.top >= lb.bottom - 4,
          listBottom: lb ? Math.round(lb.bottom) : 0,
          benchTop: bb ? Math.round(bb.top) : 0,
          overflow: doc.scrollWidth <= window.innerWidth + 2,
          scrollWidth: doc.scrollWidth,
          innerWidth: window.innerWidth,
          board: !!board,
          status: board ? (board.getAttribute('data-status') || '') : '',
          kpis: document.querySelectorAll('.traces-workbench .trace-kpi').length,
        };
      })()`);
      add(layoutName,
        !!layout && layout.stacking && layout.overflow && layout.board && layout.kpis >= 6,
        layout
          ? 'list.bottom=' + layout.listBottom + ' · workbench.top=' + layout.benchTop + ' · 堆叠=' + (layout.stacking ? '是' : '否')
            + ' · scrollWidth/innerWidth=' + layout.scrollWidth + '/' + layout.innerWidth
            + ' · board=' + (layout.board ? '有（data-status=' + layout.status + '）' : '无') + ' · kpi=' + layout.kpis
          : '布局快照读取失败');

      // ---------- 瀑布里的真交互（0.54）：点第二个阶段 / 折叠父阶段 / 导出 JSON ----------
      // 切轨迹之后阶段是异步拉的，先等行到位；等不到就如实记红，而不是拿 0 行去算比例。
      let rowCount = 0;
      for (let attempt = 0; attempt < 40 && rowCount === 0; attempt += 1) {
        rowCount = await evaluate(cdp, `document.querySelectorAll('.traces-workbench .waterfall .waterfall-row').length`) || 0;
        if (!rowCount) await sleep(200);
      }

      // ④ 点第二个阶段行：属性面板默认停在第一个阶段（TracesPage 的 picked 初值就是 spans[0]），
      // 所以「点第二行」的证据必须是 h2 换了内容 + data-selected 换到第 2 行，而不是「面板存在」。
      const pickName = '真鼠标点瀑布里第二个阶段行，属性面板标题换成该阶段的 name（面板默认停在第一行）';
      const pick = await clickWithScript(cdp, `
        const rows = [...document.querySelectorAll('.traces-workbench .waterfall .waterfall-row')];
        if (rows.length < 2) return { missing: '瀑布只有 ' + rows.length + ' 行，没有第二个阶段可点' };
        const node = rows[1];
        const target = node.querySelector('.waterfall-pick') || node;
        if (!target) return { missing: '第 2 行里没有 .waterfall-pick' };
        node.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = target.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        const label = node.querySelector('.waterfall-pick strong');
        const panel = document.querySelector('.trace-span-detail h2');
        return { x, y, inside: !!hit && (target === hit || target.contains(hit) || node.contains(hit)),
          hit: hit ? String(hit.className || hit.tagName) : '',
          rows: rows.length,
          name: (label ? label.textContent : '').replace(/\\s+/g, ' ').trim(),
          selectedBefore: rows.findIndex(row => row.getAttribute('data-selected') === 'true'),
          panelBefore: (panel ? panel.textContent : '').replace(/\\s+/g, ' ').trim() };`);
      if (!pick.ok) {
        add(pickName, false, pick.detail);
      } else {
        const picked = await pollChecks(cdp, `(() => {
          const rows = [...document.querySelectorAll('.traces-workbench .waterfall .waterfall-row')];
          const selected = rows.findIndex(row => row.getAttribute('data-selected') === 'true');
          const panel = document.querySelector('.trace-span-detail h2');
          const text = (panel ? panel.textContent : '').replace(/\\s+/g, ' ').trim();
          return { checks: [{
            name: ${JSON.stringify(pickName)},
            pass: selected === 1 && !!text && text.includes(${JSON.stringify(pick.spot.name)})
              && text !== ${JSON.stringify(pick.spot.panelBefore)},
            detail: '点了第 2 行「' + ${JSON.stringify(pick.spot.name)} + '」→ data-selected 索引 '
              + ${JSON.stringify(pick.spot.selectedBefore)} + ' → ' + selected
              + ' · 面板标题 ' + JSON.stringify(${JSON.stringify(pick.spot.panelBefore)})
              + ' → ' + JSON.stringify(text) + ' · 瀑布 ' + rows.length + ' 行',
          }]};
        })()`, 6000);
        if (picked.checks.length) checks.push(...picked.checks);
        else add(pickName, false, '6 秒内没有读到阶段选中结果');
      }

      // ⑥ 折叠父阶段：twisty 是 <button class="waterfall-twisty">（只有 hasChildren 才渲染），
      // 折叠后子行整条消失、aria-label 从「折叠 X」变「展开 X」；再点一次要回到原来的行数。
      const foldName = '点父阶段的 twisty 折叠后子阶段行整条消失（行数减少、按钮从「折叠」变「展开」）';
      const unfoldName = '再点「展开」把子阶段放回来（行数与行序都回到折叠前）';
      const fold = await clickWithScript(cdp, `
        const rows = [...document.querySelectorAll('.traces-workbench .waterfall .waterfall-row')];
        const button = [...document.querySelectorAll('.traces-workbench .waterfall-twisty')]
          .find(node => node.tagName === 'BUTTON' && (node.getAttribute('aria-label') || '').startsWith('折叠 '));
        if (!button) return { missing: '瀑布里没有可折叠的父阶段（' + rows.length + ' 行全是顶层，没有 twisty 按钮）' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName + '.' + hit.className) : '',
          label: button.getAttribute('aria-label') || '', rows: rows.length,
          names: rows.map(row => ((row.querySelector('.waterfall-pick strong') || {}).textContent || '').trim()) };`);
      if (!fold.ok) {
        add(foldName, false, fold.detail);
      } else {
        const folded = await pollChecks(cdp, `(() => {
          const rows = [...document.querySelectorAll('.traces-workbench .waterfall .waterfall-row')];
          const button = [...document.querySelectorAll('.traces-workbench .waterfall-twisty')]
            .find(node => node.tagName === 'BUTTON' && (node.getAttribute('aria-label') || '').startsWith('展开 '));
          return { checks: [{
            name: ${JSON.stringify(foldName)},
            pass: rows.length < ${JSON.stringify(fold.spot.rows)} && !!button,
            detail: '点了「' + ${JSON.stringify(fold.spot.label)} + '」→ 行数 ' + ${JSON.stringify(fold.spot.rows)}
              + ' → ' + rows.length + ' · 按钮变成=' + JSON.stringify(button ? button.getAttribute('aria-label') : '（没找到展开按钮）')
              + ' · 现在剩=' + rows.map(row => ((row.querySelector('.waterfall-pick strong') || {}).textContent || '').trim()).join('/'),
          }]};
        })()`, 6000);
        if (folded.checks.length) checks.push(...folded.checks);
        else add(foldName, false, '6 秒内没有读到折叠结果');

        const unfold = await clickWithScript(cdp, `
          const rows = [...document.querySelectorAll('.traces-workbench .waterfall .waterfall-row')];
          const button = [...document.querySelectorAll('.traces-workbench .waterfall-twisty')]
            .find(node => node.tagName === 'BUTTON' && (node.getAttribute('aria-label') || '').startsWith('展开 '));
          if (!button) return { missing: '折叠后找不到「展开」按钮' };
          button.scrollIntoView({ block: 'center', inline: 'nearest' });
          const rect = button.getBoundingClientRect();
          const x = Math.round(rect.x + rect.width / 2);
          const y = Math.round(rect.y + rect.height / 2);
          const hit = document.elementFromPoint(x, y);
          return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
            hit: hit ? String(hit.tagName + '.' + hit.className) : '', rows: rows.length,
            label: button.getAttribute('aria-label') || '' };`);
        const restored = unfold.ok
          ? await pollChecks(cdp, `(() => {
              const rows = [...document.querySelectorAll('.traces-workbench .waterfall .waterfall-row')];
              const names = rows.map(row => ((row.querySelector('.waterfall-pick strong') || {}).textContent || '').trim());
              return { checks: [{
                name: ${JSON.stringify(unfoldName)},
                pass: rows.length === ${JSON.stringify(fold.spot.rows)} && names.join('/') === ${JSON.stringify((fold.spot.names || []).join('/'))},
                detail: '再点「' + ${JSON.stringify(unfold.spot ? unfold.spot.label : '')} + '」→ 行数 '
                  + ${JSON.stringify(unfold.spot ? unfold.spot.rows : 0)} + ' → ' + rows.length
                  + ' · 行序=' + names.join('/') + ' · 与折叠前一致=' + (names.join('/') === ${JSON.stringify((fold.spot.names || []).join('/'))}),
              }]};
            })()`, 6000)
          : { checks: [] };
        if (restored.checks.length) checks.push(...restored.checks);
        else add(unfoldName, false, unfold.ok ? '6 秒内没有读到展开结果' : unfold.detail);
      }

      // ⑤ 导出 JSON：真下载。文件名是 trace-<id>.json —— 没有 lumen- 前缀（和插件/审计导出的
      // 命名规则不一样），所以这里按实测的正则断言，顺手把「有前缀」这个假设钉死在报告里。
      const exportName = '点「导出 JSON」触发真下载，文件名是 trace-<id>.json（注意：没有 lumen- 前缀）';
      const downloadMark = downloads.length;
      const exportClick = await clickWithScript(cdp, `
        const button = [...document.querySelectorAll('.trace-board-actions button')]
          .find(node => (node.textContent || '').includes('导出'));
        if (!button) return { missing: '工作台里没有「导出」按钮' };
        if (button.disabled) return { missing: '「导出」按钮是 disabled（轨迹还没 ready）' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName + '.' + hit.className) : '', text: (button.textContent || '').trim() };`);
      let traceDownload;
      if (exportClick.ok) {
        const exportDeadline = Date.now() + 8000;
        while (Date.now() < exportDeadline) {
          traceDownload = downloads.slice(downloadMark)
            .find(item => /^trace-[0-9a-f]{32}\.json$/.test(item.suggestedFilename || ''));
          if (traceDownload) break;
          await sleep(120);
        }
      }
      add(exportName, !!traceDownload,
        traceDownload ? traceDownload.suggestedFilename
          : (exportClick.ok
            ? '8 秒内没有 Browser.downloadWillBegin（按钮=' + JSON.stringify(exportClick.spot.text) + '）'
            : exportClick.detail));

      // 尝试账本：这一轮是 mock 回合，也该有真尝试行。行是静态 <tr>（没有 onClick），
      // 所以「点尝试行会下载」这种假设在这里不成立，下载只走导出按钮。
      const attemptName = '尝试账本渲染出真尝试（tr[data-outcome] ≥ 1），且行是静态表格（点了不触发下载）';
      const attempts = await evaluate(cdp, `(() => {
        const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
        // 账本小节靠 h2 文本定位：.trace-section 有好几块（阶段瀑布 / 阶段属性 / 尝试账本），
        // 直接抓第一个 h2 会拿到「阶段瀑布」。
        const section = [...document.querySelectorAll('.trace-section')]
          .find(node => clean(node.querySelector('h2')).includes('尝试账本'));
        const rows = section ? [...section.querySelectorAll('tbody tr')] : [];
        return {
          rows: rows.length,
          outcomes: rows.map(row => row.getAttribute('data-outcome') || ''),
          cells: rows.length ? [...rows[0].children].map(cell => clean(cell)) : [],
          empty: section ? clean(section.querySelector('.trace-empty')) : '（没有尝试账本小节）',
          head: section ? clean(section.querySelector('h2')) : '',
        };
      })()`);
      add(attemptName, !!attempts && attempts.rows >= 1 && attempts.outcomes.every(Boolean),
        attempts ? '标题=' + JSON.stringify(attempts.head) + ' · tr=' + attempts.rows
          + ' · outcome=' + (attempts.outcomes.join('/') || '无')
          + ' · 首行单元格=' + JSON.stringify(attempts.cells.join(' | '))
          + ' · 空态=' + JSON.stringify(attempts.empty)
          : '读不到尝试账本');
      return checks;
    },
  },
  {
    // 审批日志页窄屏（390×844）：顶部五张 KPI 卡（1100px 断点先降 3 列、860px 再降 2 列），
    // 下面才是筛选区与账本。这里量四件事：无横向溢出、概览卡可见、时间范围 chip ≥ 3 且真的能切、
    // 「只看被拒绝」点下去列表区还行（并且列表头真的写上「只看拒绝」，不是只翻了个 aria）。
    // 导出按钮、菜单、以及「切范围之后 since 还在」这三件事放在 after 里用真鼠标做（见下面注释）。
    key: 'audit-narrow',
    path: '/audit',
    title: '审批日志页 · 窄屏（390×844）',
    viewport: { width: 390, height: 844, mobile: true },
    timeout: 25000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
      const box = node => node ? node.getBoundingClientRect() : null;
      const shown = node => { const rect = box(node); return !!rect && rect.width > 0 && rect.height > 0; };
      add('审批日志页骨架存在（.audit-page / .audit-shell / .audit-hero）',
        !!document.querySelector('.audit-page') && !!document.querySelector('.audit-shell')
          && !!document.querySelector('.audit-hero'),
        'page=' + (document.querySelector('.audit-page') ? '有' : '无')
          + ' · shell=' + (document.querySelector('.audit-shell') ? '有' : '无')
          + ' · hero=' + (document.querySelector('.audit-hero') ? '有' : '无'));
      add('视口确实被压到 390 宽', window.innerWidth <= 420, 'innerWidth=' + window.innerWidth);
      const doc = document.documentElement;
      add('没有横向溢出（scrollWidth 不超过视口）',
        doc.scrollWidth <= window.innerWidth + 2, 'scrollWidth=' + doc.scrollWidth + ' · innerWidth=' + window.innerWidth);
      const overview = document.querySelector('.audit-overview');
      const kpis = [...document.querySelectorAll('.audit-overview .audit-kpis .audit-kpi')];
      const visibleKpis = kpis.filter(shown);
      add('顶部概览卡存在（.audit-overview 里 5 张 .audit-kpi 都可见）',
        !!overview && kpis.length >= 5 && visibleKpis.length === kpis.length,
        'overview=' + (overview ? '有' : '无') + ' · kpis=' + kpis.length + ' · 可见=' + visibleKpis.length
          + ' · ' + kpis.map(node => Math.round(box(node).width) + '×' + Math.round(box(node).height)).join(' '));
      const rangeChips = [...document.querySelectorAll('.audit-range .audit-chip')];
      const rangeLabels = rangeChips.map(clean);
      add('时间范围 chip ≥ 3 且都可点（.audit-range .audit-chip 无 disabled）',
        rangeChips.length >= 3 && rangeChips.every(node => !node.disabled) && rangeLabels.every(Boolean),
        'chips=' + rangeChips.length + ' · ' + (rangeLabels.join(' / ') || '无'));
      // 地址栏证据必须在点下去的那一瞬间取：applyRange / toggleDenyOnly 都直接 history.replaceState，
      // 但 toggleDenyOnly 用的是本次渲染闭包里的 since。同一任务里先点范围再点「只看被拒绝」，
      // 后者会用旧闭包（since='') 把 since 从地址栏抹掉——所以「since 写进去了」只能在点击瞬间取证，
      // 用点击之后读到的最终 URL 判会假红（第一遍真是这么红的）。
      const evidence = window.__e2eAuditNarrow || (window.__e2eAuditNarrow = {});
      if (!evidence.range) {
        const pick = rangeChips.find(node => node.getAttribute('aria-pressed') !== 'true' && !node.disabled);
        if (pick) {
          evidence.range = clean(pick);
          pick.click();
          evidence.searchAfterRange = location.search;
        }
      }
      const active = rangeChips.find(node => node.getAttribute('aria-pressed') === 'true');
      add('点一个时间范围 chip 之后它变成选中态（aria-pressed / data-active），并在点击瞬间把 since 写进地址栏',
        !!evidence.range && !!active && clean(active) === evidence.range
          && active.getAttribute('data-active') === 'true'
          && String(evidence.searchAfterRange || '').includes('since='),
        '点了=' + (evidence.range || '没有可点的 chip') + ' · 现在选中=' + (active ? clean(active) : '无')
          + ' · 点击瞬间的 search=' + (evidence.searchAfterRange || '（空）'));
      const deny = document.querySelector('.audit-chip-deny');
      add('「只看被拒绝」chip 存在（.audit-chip-deny，文案含「只看被拒绝」）',
        !!deny && clean(deny).includes('只看被拒绝') && !deny.disabled,
        deny ? JSON.stringify(clean(deny)) + ' · aria-pressed=' + deny.getAttribute('aria-pressed') : '没有 .audit-chip-deny');
      if (deny && !window.__e2eAuditDeny) { window.__e2eAuditDeny = true; deny.click(); }
      const list = document.querySelector('.audit-list');
      const head = clean(document.querySelector('.audit-list .audit-list-head'));
      const error = clean(document.querySelector('.audit-error'));
      add('点「只看被拒绝」之后列表区还在、列表头写明「只看拒绝」、且没有错误条',
        !!window.__e2eAuditDeny && !!list && !!document.querySelector('.audit-list .audit-list-head')
          && head.includes('只看拒绝') && !error,
        'list=' + (list ? '有' : '无') + ' · 列表头=' + JSON.stringify(head.slice(0, 60))
          + ' · 错误条=' + (error ? JSON.stringify(error.slice(0, 60)) : '无'));
      return { checks };
    })()`,
    // 收件箱要一条真的待确认页面动作：导航前用 API 播种（pagedemo 是 e2e-web.sh 已经在磁盘上放好的
    // 插件副本，hello_counter 在它的 confirm 名单里），返回 202 拿一次性确认号。不改 e2e-web.sh。
    before: async ({ base }) => {
      const response = await fetch(`${base}/api/plugins/pagedemo/pages/overview/actions/hello_counter`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ args: {} }),
      });
      const payload = await response.json().catch(() => ({}));
      return {
        ok: response.status === 202 && !!payload.approvalId,
        status: response.status,
        approvalId: payload.approvalId ?? '',
        expiresInSec: payload.expiresInSec ?? null,
        detail: JSON.stringify(payload).slice(0, 160),
      };
    },
    // 交互部分（真鼠标）：导出菜单开 → JSON / CSV 两项都在视口内 → 点空白处（实测这页没有 outside-click
    // 监听，菜单不会自己收，所以收起只认「再点触发按钮」这条真路径，空白点击的结果如实写进 detail）→
    // 再真点一个非「全部」的范围 chip（since 必须被重写成新值）→ 再真点「只看被拒绝」，since 仍在
    // （0.51.0 那个「旧闭包把 since 抹掉」的 bug，就在这里一直钉住）→ 待确认卡的「剩 …」与拒绝后消失。
    after: async ({ cdp, seed }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const openName = '真鼠标点「导出」→ .audit-export-menu 展开（role=menu · JSON / CSV 两项都在 DOM 里且 elementFromPoint 命中自己 · aria-expanded=true · 右边缘不出视口）';
      // 这条钉住 0.52.0 修掉的一个真 bug：`.audit-export-menu` 原来是 `position:absolute; right:0`
      // + `min-width:214px`，而 `.audit-export` 只有按钮那么宽、390 宽时又被页头排到最左边，
      // 于是菜单左边缘被顶到视口外（实测 left=−90px，JSON / CSV 文字被切掉），文档 scrollWidth
      // 仍是 390、也没有横向滚动可救。0.52.0 给 ≤620px 加了 `right:auto; left:0` 并夹住
      // `max-width: calc(100vw - 24px)`，所以现在断言的是「完全在视口内」而不是「溢出多少」。
      const menuInViewName = '导出菜单在 390×844 下完全落在视口内（left ≥ −1 且 right ≤ 视口宽 + 1，无横向切字）';
      const closeName = '点空白处 / 再点一次「导出」之后菜单收起（菜单节点消失 · aria-expanded=false）';
      const chipName = '真鼠标点一个非「全部」的时间范围 chip → 它变选中且地址栏 since 被重写成新值';
      const denyName = '再真点「只看被拒绝」→ 地址栏 since 仍在（0.51.0 旧闭包抹掉 since 的回归钉）';

      // 幂等闸门 window.__e2eAuditMenu：opened → blank → closed 只走一遍（重复调用不会把菜单又点开）。
      const trigger = await evaluate(cdp, `(() => {
        const memory = window.__e2eAuditMenu || (window.__e2eAuditMenu = { stage: 'idle' });
        const button = document.querySelector('.audit-export .audit-export-trigger');
        if (!button) return { missing: '没有 .audit-export .audit-export-trigger', stage: memory.stage };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        const inside = !!hit && (hit === button || button.contains(hit));
        const menu = !!document.querySelector('.audit-export-menu');
        const go = inside && !menu && memory.stage === 'idle';
        if (go) memory.stage = 'opened';
        return {
          x, y, inside, go, menu, stage: memory.stage,
          expanded: button.getAttribute('aria-expanded'),
          label: (button.textContent || '').replace(/\\s+/g, ' ').trim(),
          hit: hit ? String(hit.className || hit.tagName) : '',
        };
      })()`);
      if (trigger && trigger.missing) {
        add(openName, false, trigger.missing);
        add(menuInViewName, false, '没有菜单可量位置');
        add(closeName, false, '没有菜单可收');
        add(chipName, false, '没有走到范围 chip');
        add(denyName, false, '没有走到「只看被拒绝」');
        return checks;
      }
      if (trigger.go) await dispatchRealClick(cdp, trigger.x, trigger.y);

      const menu = await pollChecks(cdp, `(() => {
        const node = document.querySelector('.audit-export-menu');
        const button = document.querySelector('.audit-export-trigger');
        const items = node ? [...node.querySelectorAll('[role="menuitem"]')] : [];
        const rows = items.map(item => {
          const r = item.getBoundingClientRect();
          const x = Math.round(r.x + r.width / 2);
          const y = Math.round(r.y + r.height / 2);
          const hit = document.elementFromPoint(x, y);
          return {
            text: ((item.textContent || '') || '').replace(/\\s+/g, ' ').trim(),
            rect: Math.round(r.left) + ',' + Math.round(r.top) + ' ' + Math.round(r.width) + '×' + Math.round(r.height),
            inView: r.width > 0 && r.height > 0 && r.top >= -1 && r.bottom <= window.innerHeight + 2
              && r.left >= -1 && r.right <= window.innerWidth + 2,
            hitSelf: !!hit && (hit === item || item.contains(hit)),
            hit: hit ? String(hit.className || hit.tagName) : '',
          };
        });
        const rect = node ? node.getBoundingClientRect() : null;
        const expanded = button ? button.getAttribute('aria-expanded') : '无按钮';
        const overflow = rect ? Math.max(0, Math.round(-rect.left)) : 0;
        return { checks: [{
          name: ${JSON.stringify(openName)},
          pass: !!node && node.getAttribute('role') === 'menu' && rows.length === 2
            && rows[0].text.startsWith('JSON') && rows[1].text.startsWith('CSV')
            && rows.every(row => row.hitSelf)
            && !!rect && rect.width > 0 && rect.height > 0
            && rect.right <= window.innerWidth + 1 && rect.top >= -1
            && expanded === 'true',
          detail: '菜单=' + (node ? '有（' + rows.length + ' 项）' : '无')
            + ' · ' + rows.map(row => row.text.split(' ')[0] + '=' + row.rect + (row.inView ? ' 在视口' : ' 出视口')
              + (row.hitSelf ? '·命中' : '·命中' + row.hit)).join(' | ')
            + ' · 菜单 rect=' + (rect ? Math.round(rect.left) + ',' + Math.round(rect.top) + ' ' + Math.round(rect.width) + '×' + Math.round(rect.height) : '—')
            + ' · 视口=' + window.innerWidth + '×' + window.innerHeight
            + ' · aria-expanded=' + expanded
            + ' · 点=' + ${JSON.stringify(trigger.go ? trigger.x + ',' + trigger.y : '没派发（命中被挡：' + trigger.hit + '）')},
        }, {
          name: ${JSON.stringify(menuInViewName)},
          pass: !!rect && rect.left >= -1 && rect.right <= window.innerWidth + 1
            && rect.width >= 160,
          detail: 'left=' + (rect ? Math.round(rect.left) : '—') + ' · right=' + (rect ? Math.round(rect.right) : '—')
            + ' · 宽=' + (rect ? Math.round(rect.width) : '—') + 'px'
            + ' · 视口=' + window.innerWidth + '×' + window.innerHeight
            + ' · 文档 scrollWidth=' + document.documentElement.scrollWidth
            + ' · 左溢出=' + overflow + 'px',
        }]};
      })()`, 6000);
      if (menu.checks.length) checks.push(...menu.checks);
      else {
        add(openName, false, '6 秒内没有读到菜单断言结果');
        add(menuInViewName, false, '6 秒内没有读到菜单位置实测值');
      }

      // 空白点击：挑 hero 里不带任何 handler 的文字（点它等于点空白），先如实记下菜单收没收。
      const blank = await evaluate(cdp, `(() => {
        const memory = window.__e2eAuditMenu || (window.__e2eAuditMenu = { stage: 'opened' });
        for (const selector of ['.audit-hero h1', '.audit-hero p', '.audit-kicker']) {
          const node = document.querySelector(selector);
          if (!node) continue;
          const rect = node.getBoundingClientRect();
          if (rect.width < 8 || rect.height < 8) continue;
          const x = Math.round(rect.x + Math.min(rect.width / 2, 40));
          const y = Math.round(rect.y + rect.height / 2);
          const hit = document.elementFromPoint(x, y);
          if (!hit || hit.closest('.audit-export') || hit.closest('[role="menu"]')) continue;
          if (memory.stage === 'opened') memory.stage = 'blank';
          return { x, y, selector, inside: true, hit: String(hit.className || hit.tagName) };
        }
        return { missing: '找不到不在菜单上的空白点' };
      })()`);
      let blankKept = null;
      let closedByToggle = false;
      if (blank && blank.x !== undefined) {
        await dispatchRealClick(cdp, blank.x, blank.y);
        await sleep(400);
        blankKept = await evaluate(cdp, `!!document.querySelector('.audit-export-menu')`);
      }
      // 菜单还开着就走「再点触发按钮」这条真路径收掉；已经收了就不再多点一下（多点会又把它打开）。
      if (blankKept) {
        const again = await evaluate(cdp, `(() => {
          const button = document.querySelector('.audit-export-trigger');
          if (!button) return null;
          button.scrollIntoView({ block: 'center', inline: 'nearest' });
          const rect = button.getBoundingClientRect();
          const x = Math.round(rect.x + rect.width / 2);
          const y = Math.round(rect.y + rect.height / 2);
          const hit = document.elementFromPoint(x, y);
          return { x, y, inside: !!hit && (hit === button || button.contains(hit)), hit: hit ? String(hit.className || hit.tagName) : '' };
        })()`);
        if (again && again.inside) {
          await dispatchRealClick(cdp, again.x, again.y);
          closedByToggle = true;
        }
      }
      const closed = await pollChecks(cdp, `(() => {
        const node = document.querySelector('.audit-export-menu');
        const button = document.querySelector('.audit-export-trigger');
        const expanded = button ? button.getAttribute('aria-expanded') : '无按钮';
        return { checks: [{
          name: ${JSON.stringify(closeName)},
          pass: !node && !!button && expanded === 'false' && !button.disabled,
          detail: '菜单=' + (node ? '还在' : '已收起') + ' · aria-expanded=' + expanded
            + ' · 空白点击（' + ${JSON.stringify(blank && blank.selector ? blank.selector : '没找到空白点')} + '）后菜单='
            + ${JSON.stringify(blankKept === null ? '没测到' : blankKept ? '还在（这页没有 outside-click 监听）' : '已收起')}
            + ' · 收起方式=' + ${JSON.stringify(closedByToggle ? '再点「导出」按钮（CDP 鼠标）' : '点空白处就收了')},
        }]};
      })()`, 5000);
      if (closed.checks.length) checks.push(...closed.checks);
      else add(closeName, false, '5 秒内没有读到收起断言结果');

      // 范围 chip：挑一个非「全部」（全部会把 since 写成空串，撞上这条断言就假红）。
      const chip = await evaluate(cdp, `(() => {
        const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
        const chips = [...document.querySelectorAll('.audit-range .audit-chip')];
        const target = chips.find(node => node.getAttribute('aria-pressed') !== 'true' && !node.disabled && clean(node) !== '全部')
          || chips.find(node => node.getAttribute('aria-pressed') !== 'true' && !node.disabled);
        if (!target) return { missing: '没有可点的非选中 chip', labels: chips.map(clean) };
        const before = new URLSearchParams(location.search).get('since') || '';
        target.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = target.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return {
          x, y, before, label: clean(target), labels: chips.map(clean),
          inside: !!hit && (hit === target || target.contains(hit)),
          hit: hit ? String(hit.className || hit.tagName) : '',
          search: location.search || '',
        };
      })()`);
      if (chip && chip.missing) {
        add(chipName, false, chip.missing + ' · 现有=' + (chip.labels || []).join('/'));
      } else if (!chip.inside) {
        add(chipName, false, '范围 chip 命中点被别的元素挡住（' + chip.hit + '），没有派发鼠标事件');
      } else {
        await dispatchRealClick(cdp, chip.x, chip.y);
        const range = await pollChecks(cdp, `(() => {
          const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
          const chips = [...document.querySelectorAll('.audit-range .audit-chip')];
          const active = chips.find(node => node.getAttribute('aria-pressed') === 'true');
          const since = new URLSearchParams(location.search).get('since') || '';
          const stamp = Date.parse(since);
          return { checks: [{
            name: ${JSON.stringify(chipName)},
            pass: !!active && clean(active) === ${JSON.stringify(chip.label)}
              && active.getAttribute('data-active') === 'true'
              && !!since && !Number.isNaN(stamp) && since !== ${JSON.stringify(chip.before)},
            detail: '点了=' + ${JSON.stringify(chip.label)} + ' · 现在选中=' + (active ? clean(active) : '无')
              + ' · 点前 since=' + (${JSON.stringify(chip.before)} || '（空）')
              + ' · 点后 since=' + (since || '（空）')
              + ' · 值变了=' + (since !== ${JSON.stringify(chip.before)} ? '是' : '否')
              + ' · 可解析时间=' + (Number.isNaN(stamp) ? '否' : '是')
              + ' · search=' + (location.search || '（空）'),
          }]};
        })()`, 6000);
        if (range.checks.length) checks.push(...range.checks);
        else add(chipName, false, '6 秒内没有读到范围 chip 断言结果');
      }

      // 「只看被拒绝」：这一次点击是 toggleDenyOnly → syncUrl(当前 since, …)，since 不许被抹掉。
      const deny = await evaluate(cdp, `(() => {
        const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
        const node = document.querySelector('.audit-chip-deny');
        if (!node) return { missing: '没有 .audit-chip-deny' };
        node.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = node.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        // 幂等：after 可能被重跑（pollChecks 重试），第二次不能再点一次把开关点回去。
        const memory = window.__e2eAuditMenu || (window.__e2eAuditMenu = { stage: 'deny' });
        const first = !memory.denyClicked;
        const pressed = node.getAttribute('aria-pressed');
        return {
          x, y, inside: !!hit && (hit === node || node.contains(hit)),
          label: clean(node), pressed, first,
          expected: first ? (pressed === 'true' ? 'false' : 'true') : 'true',
          before: new URLSearchParams(location.search).get('since') || '',
          hit: hit ? String(hit.className || hit.tagName) : '',
        };
      })()`);
      if (deny && deny.missing) {
        add(denyName, false, deny.missing);
      } else if (!deny.inside) {
        add(denyName, false, '「只看被拒绝」命中点被别的元素挡住（' + deny.hit + '），没有派发鼠标事件');
      } else {
        // 收件箱卡是异步拉的，出现时会把列表整体下推；量完坐标再点就可能点到别处
        // （2026-12-01 CI 前的偶发红就是这么来的：坐标 stale，点了没反应）。
        // 所以每次都重新量、点完确认 aria-pressed 真的翻了；最多试三次。
        const readPressed = () => evaluate(cdp, `(() => { const n = document.querySelector('.audit-chip-deny'); return n ? n.getAttribute('aria-pressed') : null; })()`);
        const pressedBefore = await readPressed();
        let pressedNow = pressedBefore;
        for (let attempt = 0; attempt < 3 && pressedNow === pressedBefore; attempt += 1) {
          const target = await evaluate(cdp, `(() => {
            const node = document.querySelector('.audit-chip-deny');
            if (!node) return { missing: '没有 .audit-chip-deny' };
            node.scrollIntoView({ block: 'center', inline: 'nearest' });
            const rect = node.getBoundingClientRect();
            const x = Math.round(rect.x + rect.width / 2);
            const y = Math.round(rect.y + rect.height / 2);
            const hit = document.elementFromPoint(x, y);
            return { x, y, inside: !!hit && (hit === node || node.contains(hit)), hit: hit ? String(hit.className || hit.tagName) : '' };
          })()`);
          if (!target || target.missing || !target.inside) { await sleep(250); continue; }
          await dispatchRealClick(cdp, target.x, target.y);
          await sleep(300);
          pressedNow = await readPressed();
        }
        const toggled = await pollChecks(cdp, `(() => {
          const node = document.querySelector('.audit-chip-deny');
          const since = new URLSearchParams(location.search).get('since') || '';
          const head = ((document.querySelector('.audit-list .audit-list-head') || {}).textContent || '').replace(/\\s+/g, ' ').trim();
          const pressed = node ? node.getAttribute('aria-pressed') : '弹走了';
          return { checks: [{
            name: ${JSON.stringify(denyName)},
            pass: !!since && since === ${JSON.stringify(deny.before)} && !!head
              && pressed !== ${JSON.stringify(pressedBefore)} && pressed === ${JSON.stringify(pressedNow)},
            detail: '点前 since=' + (${JSON.stringify(deny.before)} || '（空）') + ' · 点后 since=' + (since || '（空）')
              + ' · aria-pressed ' + ${JSON.stringify(pressedBefore)} + '→' + pressed
              + ' · 列表头=' + JSON.stringify(head.slice(0, 44))
              + ' · search=' + (location.search || '（空）'),
          }]};
        })()`, 6000);
        if (toggled.checks.length) checks.push(...toggled.checks);
        else add(denyName, false, '6 秒内没有读到「只看被拒绝」断言结果');
      }

      // —— 待确认收件箱（0.53.0）：播种的页面动作要出现，倒计时位要写「剩 …」而不是原始毫秒；
      // 点「拒绝」之后这一行要消失、计数回 0。倒计时用本地 tick，15 秒轮询只补事实，所以这里
      // 只等 DOM 事实，不给它额外时间。
      const inboxName = '待确认卡出现播种的页面动作，且倒计时位写「剩 …」（不是原始毫秒）';
      const inboxDenyName = '真鼠标点「拒绝」→ 该行消失、页面动作计数回到 0';
      const inbox = await pollChecks(cdp, `(() => {
        const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
        const row = document.querySelector('.audit-inbox-row[data-source="page"]');
        const left = row ? row.querySelector('.audit-inbox-left') : null;
        const text = clean(left);
        const title = row ? clean(row.querySelector('.audit-inbox-name')) : '';
        const pill = document.querySelector('.audit-inbox-pill[data-source="page"] b');
        const counts = [...document.querySelectorAll('.audit-inbox-pill')].map(clean).join(' / ');
        return { checks: [{
          name: ${JSON.stringify(inboxName)},
          pass: !!row && !!left && /^(剩 \\d|不自动过期)/.test(text)
            && left.getAttribute('data-expired') !== 'true'
            && !!row.querySelector('.audit-inbox-deny') && !row.querySelector('.audit-inbox-deny').disabled,
          detail: '行=' + (row ? '有（' + JSON.stringify(title) + '）' : '无')
            + ' · 倒计时=' + JSON.stringify(text || '（空）')
            + ' · expired=' + (left ? left.getAttribute('data-expired') : '无')
            + ' · 计数=' + (counts || '无')
            + ${JSON.stringify(` · 播种=${JSON.stringify(seed ? { status: seed.status, approvalId: seed.approvalId, expiresInSec: seed.expiresInSec, ok: seed.ok } : null)}`)},
        }]};
      })()`, 12000);
      if (inbox.checks.length) checks.push(...inbox.checks);
      else add(inboxName, false, '12 秒内没有读到收件箱断言结果');

      // —— 批量裁决（0.66.0）：勾选 → 批量条出现、计数与勾选一致、清除后消失；
      //  再直连一次空 ids，确认「请求本身不合法」走 400 而不是 200+逐条失败。
      //  这里**故意不点批量允许/拒绝**：下面还有一条「单条拒绝」要消费播种的那一行。
      const pickName = '收件箱能勾选：全选后批量条出现、计数与勾选一致，清除后整条收起';
      const pickApiName = '批量端点对空 ids 回 400（请求不合法 ≠ 逐条失败）';
      const pickStart = await evaluate(cdp, `(() => {
        const box = document.querySelector('.audit-inbox-pickall input');
        if (!box) return { missing: '表头没有全选框' };
        if (box.disabled) return { missing: '全选框是 disabled（当前没有可裁决项）' };
        const rows = document.querySelectorAll('.audit-inbox-pick:not(:disabled)').length;
        box.click();
        return { rows };
      })()`);
      if (!pickStart || pickStart.missing) {
        add(pickName, false, (pickStart && pickStart.missing) || '读不到全选框');
      } else {
        const shown = await pollChecks(cdp, `(() => {
          const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
          const batch = document.querySelector('.audit-inbox-batch');
          const count = clean(document.querySelector('.audit-inbox-batch-count'));
          const checked = document.querySelectorAll('.audit-inbox-pick:checked').length;
          const num = (count.match(/(\\d+)/) || [])[1] || '';
          return { checks: [{
            name: ${JSON.stringify(pickName)},
            pass: !!batch && checked > 0 && Number(num) === checked
              && !!document.querySelector('.audit-inbox-batch-allow')
              && !!document.querySelector('.audit-inbox-batch-deny'),
            detail: '可勾选行=' + ${JSON.stringify(pickStart.rows)} + ' · 复选框选中=' + checked
              + ' · 批量条计数=' + JSON.stringify(count || '（空）')
              + ' · 按钮=' + (document.querySelector('.audit-inbox-batch-allow') ? '有' : '无'),
          }]};
        })()`, 5000);
        const cleared = await evaluate(cdp, `(() => {
          const box = document.querySelector('.audit-inbox-batch-clear');
          if (!box) return { missing: '批量条里没有「清除选择」' };
          box.click();
          return { ok: true };
        })()`);
        const gone = cleared && cleared.ok ? await pollChecks(cdp, `(() => {
          const checked = document.querySelectorAll('.audit-inbox-pick:checked').length;
          return { checks: [{
            name: ${JSON.stringify(pickName)},
            pass: !document.querySelector('.audit-inbox-batch') && checked === 0,
            detail: '清除后批量条=' + (document.querySelector('.audit-inbox-batch') ? '还在' : '已收起')
              + ' · 仍勾选=' + checked,
          }]};
        })()`, 5000) : null;
        if (!shown.checks.length) add(pickName, false, '5 秒内没有读到勾选断言结果');
        else if (!shown.checks[0].pass) checks.push(...shown.checks);
        else if (!gone) add(pickName, false, '批量条里点不到「清除选择」');
        else if (gone.checks.length) checks.push(...gone.checks);
        else add(pickName, false, '5 秒内没有读到「清除后收起」断言结果');
      }
      // 从**页面外**发这次故意失败的请求：页面里发 4xx 会让 Chromium 记一条
      // 「Failed to load resource」console error，最后那条「无 console / 异常」门禁就会挂着。
      const emptyBatch = await fetch(`${keys.base}/api/approvals/resolve-batch`, {
        method: 'POST', headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ ids: [], decision: 'allow' }),
      });
      const emptyBody = await emptyBatch.json().catch(() => null);
      const emptyError = String((emptyBody && emptyBody.error) || '');
      add(pickApiName, emptyBatch.status === 400 && (emptyBody && emptyBody.code) === 'bad_request'
        && emptyError.includes('ids'),
        'status=' + emptyBatch.status + ' · code=' + JSON.stringify((emptyBody && emptyBody.code) || '（空）')
          + ' · error=' + JSON.stringify(emptyError.slice(0, 60)));

      const denyTarget = await evaluate(cdp, `(() => {
        const row = document.querySelector('.audit-inbox-row[data-source="page"]');
        if (!row) return { missing: '没有页面动作行可点' };
        const button = row.querySelector('.audit-inbox-deny');
        if (!button) return { missing: '页面动作行里没有「拒绝」按钮' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return {
          x, y, inside: !!hit && (hit === button || button.contains(hit)),
          disabled: button.disabled, label: ((button.textContent || '') + '').replace(/\\s+/g, ' ').trim(),
          hit: hit ? String(hit.className || hit.tagName) : '',
        };
      })()`);
      if (!denyTarget || denyTarget.missing) {
        add(inboxDenyName, false, (denyTarget && denyTarget.missing) || '读不到「拒绝」按钮');
      } else if (!denyTarget.inside) {
        add(inboxDenyName, false, '「拒绝」命中点被别的元素挡住（' + denyTarget.hit + '），没有派发鼠标事件');
      } else if (denyTarget.disabled) {
        add(inboxDenyName, false, '「拒绝」按钮是 disabled（' + denyTarget.label + '），没法点');
      } else {
        await dispatchRealClick(cdp, denyTarget.x, denyTarget.y);
        const gone = await pollChecks(cdp, `(() => {
          const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
          const row = document.querySelector('.audit-inbox-row[data-source="page"]');
          const pill = document.querySelector('.audit-inbox-pill[data-source="page"] b');
          const error = clean(document.querySelector('.audit-inbox-error'));
          return { checks: [{
            name: ${JSON.stringify(inboxDenyName)},
            pass: !row && clean(pill) === '0' && !error,
            detail: '页面动作行=' + (row ? '还在' : '已消失')
              + ' · 页面动作计数=' + (clean(pill) || '无')
              + ' · 错误条=' + (error ? JSON.stringify(error.slice(0, 50)) : '无')
              + ' · 点了=' + ${JSON.stringify(`${denyTarget.x},${denyTarget.y}`)},
          }]};
        })()`, 12000);
        if (gone.checks.length) checks.push(...gone.checks);
        else add(inboxDenyName, false, '12 秒内没有读到「拒绝后消失」断言结果');
      }
      return checks;
    },
  },
  {
    // 知识库页窄屏（390×844）：.kb-columns 在 1030px 断点换成单列，文档库与索引概览要上下堆叠。
    // 表达式里只量矩形：scrollIntoView 之后量 getBoundingClientRect + elementFromPoint 命中，证明它既在
    // 视口里、也没被别的元素盖住（比只查 disabled 硬）。真点开弹窗、Escape 关闭、点标题量控件都在 after 里。
    // 「向量模型与索引」标题同理：设置页那组踩过的坑在这页也有，h2 在 DOM 里不等于看得见，
    // 所以一律 scrollIntoView({block:'center'}) 之后读 getBoundingClientRect + computedStyle。
    key: 'knowledge-narrow',
    path: '/knowledge',
    title: '知识库页 · 窄屏（390×844）',
    viewport: { width: 390, height: 844, mobile: true },
    timeout: 25000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
      const box = node => node ? node.getBoundingClientRect() : null;
      const shown = node => { const rect = box(node); return !!rect && rect.width > 0 && rect.height > 0; };
      add('知识库骨架存在（.knowledge-page / .kb-page / .kb-hero）',
        !!document.querySelector('.knowledge-page') && !!document.querySelector('.kb-page')
          && !!document.querySelector('.kb-hero'),
        'page=' + (document.querySelector('.knowledge-page') ? '有' : '无')
          + ' · inner=' + (document.querySelector('.kb-page') ? '有' : '无')
          + ' · hero=' + (document.querySelector('.kb-hero') ? '有' : '无'));
      add('视口确实被压到 390 宽', window.innerWidth <= 420, 'innerWidth=' + window.innerWidth);
      const doc = document.documentElement;
      add('没有横向溢出（scrollWidth 不超过视口）',
        doc.scrollWidth <= window.innerWidth + 2, 'scrollWidth=' + doc.scrollWidth + ' · innerWidth=' + window.innerWidth);
      // 两个面板靠 aria-labelledby 认（.kb-panel 是共用类，文档库与索引概览都用它）：
      //   kb-documents → DocumentList，kb-stats → KnowledgeStats。
      const docs = document.querySelector('.kb-columns .kb-panel[aria-labelledby="kb-documents"]');
      const stats = document.querySelector('.kb-columns .kb-panel[aria-labelledby="kb-stats"]');
      add('文档列表与右侧面板都渲染了（[aria-labelledby=kb-documents] / [aria-labelledby=kb-stats]）',
        !!docs && shown(docs) && !!stats && shown(stats),
        'documents=' + (docs ? Math.round(box(docs).width) + '×' + Math.round(box(docs).height) : '无')
          + ' · stats=' + (stats ? Math.round(box(stats).width) + '×' + Math.round(box(stats).height) : '无'));
      const db = box(docs); const sb = box(stats);
      if (db && sb) {
        add('窄屏下文档列表与右侧面板纵向堆叠（面板顶端不低于列表底端）', sb.top >= db.bottom - 4,
          'documents.top/bottom=' + Math.round(db.top) + '/' + Math.round(db.bottom)
            + ' · stats.left/top=' + Math.round(sb.left) + '/' + Math.round(sb.top));
      } else {
        add('窄屏下文档列表与右侧面板纵向堆叠（面板顶端不低于列表底端）', false, '缺少任一 .kb-panel');
      }
      const upload = document.querySelector('.kb-hero .kb-upload') || document.querySelector('button.kb-upload');
      if (upload) upload.scrollIntoView({ block: 'center', inline: 'nearest' });
      const ub = box(upload);
      const style = upload ? getComputedStyle(upload) : null;
      const point = ub ? document.elementFromPoint(
        Math.round(ub.x + ub.width / 2), Math.round(ub.y + ub.height / 2)) : null;
      const hit = !!upload && !!point && (point === upload || upload.contains(point));
      add('「上传」按钮存在且在视口里可点（未 disabled · pointer-events 不是 none · elementFromPoint 命中它自己；不真上传）',
        !!upload && clean(upload).includes('上传') && !upload.disabled
          && !!style && style.pointerEvents !== 'none' && style.visibility !== 'hidden' && style.display !== 'none'
          && !!ub && ub.width > 0 && ub.height > 0
          && ub.top >= -1 && ub.bottom <= window.innerHeight + 2 && ub.left >= -1 && ub.right <= window.innerWidth + 2
          && hit,
        upload
          ? '文案=' + JSON.stringify(clean(upload)) + ' · disabled=' + upload.disabled
            + ' · rect=' + Math.round(ub.left) + ',' + Math.round(ub.top) + ' ' + Math.round(ub.width) + '×' + Math.round(ub.height)
            + ' · 视口=0..' + window.innerWidth + '/0..' + window.innerHeight
            + ' · 命中=' + (point ? String(point.className || point.tagName).slice(0, 40) : '无') + (hit ? '（是它）' : '（不是它）')
          : '没有 button.kb-upload');
      const title = document.querySelector('.kb-panel.kb-embed h2');
      if (title) title.scrollIntoView({ block: 'center', inline: 'nearest' });
      const tb = box(title);
      const tStyle = title ? getComputedStyle(title) : null;
      const painted = !!tStyle && tStyle.display !== 'none' && tStyle.visibility !== 'hidden' && Number(tStyle.opacity || 1) > 0;
      add('「向量模型与索引」标题滚到视口中间后真的可见（量 getBoundingClientRect，不看 textContent）',
        !!title && clean(title) === '向量模型与索引' && painted && !!tb && tb.height > 0
          && tb.top >= -1 && tb.bottom <= window.innerHeight + 2 && tb.width > 0,
        title
          ? '文案=' + JSON.stringify(clean(title)) + ' · rect=' + Math.round(tb.left) + ',' + Math.round(tb.top)
            + ' ' + Math.round(tb.width) + '×' + Math.round(tb.height) + ' · 视口高=' + window.innerHeight
            + ' · 画出来=' + (painted ? '是' : '否')
          : 'DOM 里没有 .kb-embed h2');
      return { checks };
    })()`,
    // 交互部分（真鼠标 + 真键盘）：表达式只量上传按钮的矩形与命中，不真点；这里才真的点开 upload 弹窗，
    // 按 Escape 关掉，再点「向量模型与索引」标题并逐个量 .kb-embed 的表单控件。
    // 全程不碰 .kb-file-input / .kb-dropzone，也绝不点「上传并索引」：一次上传都不会发生。
    // 弹窗真名是 .kb-dialog（<dialog> + showModal，见 web/src/pages/knowledge/shared.tsx），不是 .kb-modal。
    after: async ({ cdp }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const openName = '真鼠标点「上传文档」→ dialog.kb-dialog 弹出（open=true · 标题「上传文档」· 宽度不超出视口）';
      const escapeName = '按 Escape（Input.dispatchKeyEvent 真键盘，不是 el.dispatchEvent）关掉弹窗，页面回到可交互';
      const panelName = '真鼠标点「向量模型与索引」标题后 .kb-embed 仍是展开态（.kb-embed-body 高 > 0 · 6 个控件都在 · 面板不出视口）';
      const fieldsName = '.kb-embed 的 6 个表单控件逐个滚到视口中间后可点（rect 在视口内 + elementFromPoint 命中自身 · 4 个数字输入未 disabled）';

      // 幂等闸门 window.__e2eKnowledgeNarrow：opens / escapes / titleClicks 各只走一次
      // （弹窗已经开着时再点上传按钮只会把它又关掉，所以先用 open 状态短路）。
      const spot = await evaluate(cdp, `(() => {
        const memory = window.__e2eKnowledgeNarrow || (window.__e2eKnowledgeNarrow = { opens: 0, escapes: 0, titleClicks: 0 });
        const open = !!document.querySelector('dialog.kb-dialog[open]');
        const button = document.querySelector('.kb-hero .kb-upload') || document.querySelector('button.kb-upload');
        if (!button) return { missing: '没有 .kb-upload 按钮', open };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        const inside = !!hit && (hit === button || button.contains(hit));
        const go = inside && !open && memory.opens === 0;
        if (go) memory.opens = 1;
        return {
          x, y, inside, go, open,
          label: (button.textContent || '').replace(/\\s+/g, ' ').trim(),
          hit: hit ? String(hit.className || hit.tagName) : '',
        };
      })()`);
      if (spot && spot.missing) {
        add(openName, false, spot.missing);
        add(escapeName, false, '没有弹窗可关');
        add(panelName, false, '没有走到面板');
        add(fieldsName, false, '没有走到面板');
        return checks;
      }
      if (spot.go) await dispatchRealClick(cdp, spot.x, spot.y);

      const opened = await pollChecks(cdp, `(() => {
        const node = document.querySelector('dialog.kb-dialog');
        const rect = node ? node.getBoundingClientRect() : null;
        const title = node ? (((node.querySelector('.kb-dialog-head h2') || {}).textContent) || '').replace(/\\s+/g, ' ').trim() : '';
        const close = node ? (node.querySelector('.kb-icon-button[aria-label="关闭"]') ? '有' : '无') : '—';
        return { checks: [{
          name: ${JSON.stringify(openName)},
          pass: !!node && node.open === true && title === '上传文档' && !!rect && rect.width > 0 && rect.height > 0
            && rect.left >= -1 && rect.right <= window.innerWidth + 1 && !!node.querySelector('.kb-dialog-body'),
          detail: '弹窗=' + (node ? '有' : '无') + ' · open=' + (node ? node.open : '—') + ' · 标题=' + JSON.stringify(title)
            + ' · rect=' + (rect ? Math.round(rect.left) + ',' + Math.round(rect.top) + ' ' + Math.round(rect.width) + '×' + Math.round(rect.height) : '—')
            + ' · 视口=' + window.innerWidth + '×' + window.innerHeight + ' · 关闭按钮=' + close
            + ' · 点=' + ${JSON.stringify(spot.go ? spot.x + ',' + spot.y : '没派发（命中被挡：' + spot.hit + '）')},
        }]};
      })()`, 8000);
      if (opened.checks.length) checks.push(...opened.checks);
      else add(openName, false, '8 秒内没有读到弹窗断言结果');

      // 真键盘 Escape：<dialog> 的 cancel 事件由浏览器发给弹窗（shared.tsx 里 onCancel 里 preventDefault
      // + onClose），所以这里只发 CDP 键事件，绝不 el.dispatchEvent 造一个假 KeyboardEvent。
      const hadDialog = await evaluate(cdp, `!!document.querySelector('dialog.kb-dialog[open]')`);
      if (hadDialog) {
        for (const phase of ['rawKeyDown', 'keyUp']) {
          await cdp.send('Input.dispatchKeyEvent', {
            type: phase, key: 'Escape', code: 'Escape',
            windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27,
          });
        }
        await evaluate(cdp, `(() => { const memory = window.__e2eKnowledgeNarrow; if (memory) memory.escapes += 1; return true; })()`);
      }
      const escaped = await pollChecks(cdp, `(() => {
        const node = document.querySelector('dialog.kb-dialog');
        const button = document.querySelector('.kb-hero .kb-upload') || document.querySelector('button.kb-upload');
        const body = document.querySelector('.kb-page');
        return { checks: [{
          name: ${JSON.stringify(escapeName)},
          pass: !node && !!button && !button.disabled && !!body,
          detail: '弹窗=' + (node ? '还在（open=' + node.open + '）' : '已关')
            + ' · 上传按钮=' + (button ? (button.disabled ? '被禁用' : '可用') : '不见')
            + ' · 页面主体=' + (body ? '在' : '不见')
            + ' · Escape 键=' + ${JSON.stringify(hadDialog ? '已派发 rawKeyDown/keyUp' : '弹窗没开，没派发')}
            + ' · 没有上传任何文件',
        }]};
      })()`, 6000);
      if (escaped.checks.length) checks.push(...escaped.checks);
      else add(escapeName, false, '6 秒内没有读到 Escape 收尾结果');

      // 点「向量模型与索引」：这个 h2 不是折叠开关（没有 aria-expanded、不在 <details> 里），
      // 所以断言写成「点完之后面板仍然是展开态、点击前后高度不变」，而不是假装它被点开了。
      const panelSpot = await evaluate(cdp, `(() => {
        const memory = window.__e2eKnowledgeNarrow || (window.__e2eKnowledgeNarrow = { opens: 0, escapes: 0, titleClicks: 0 });
        const section = document.querySelector('.kb-panel.kb-embed');
        const title = section ? section.querySelector('.kb-section-head h2') : null;
        if (!title) return { missing: '没有 .kb-panel.kb-embed .kb-section-head h2' };
        const body = section.querySelector('.kb-embed-body');
        const beforeHeight = body ? Math.round(body.getBoundingClientRect().height) : 0;
        title.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = title.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        const inside = !!hit && (hit === title || title.contains(hit));
        const go = inside && memory.titleClicks === 0;
        if (go) memory.titleClicks = 1;
        return {
          x, y, inside, go, beforeHeight,
          text: (title.textContent || '').replace(/\\s+/g, ' ').trim(),
          expanded: title.getAttribute('aria-expanded'),
          inDetails: !!title.closest('details'),
          hit: hit ? String(hit.className || hit.tagName) : '',
        };
      })()`);
      if (!panelSpot || panelSpot.missing) {
        add(panelName, false, (panelSpot && panelSpot.missing) || '读不到 .kb-embed 标题');
        add(fieldsName, false, '没有走到面板');
        return checks;
      }
      if (panelSpot.go) await dispatchRealClick(cdp, panelSpot.x, panelSpot.y);
      await sleep(120);
      const audit = await evaluate(cdp, `(() => {
        const section = document.querySelector('.kb-panel.kb-embed');
        const body = section ? section.querySelector('.kb-embed-body') : null;
        const srect = section ? section.getBoundingClientRect() : null;
        const brect = body ? body.getBoundingClientRect() : null;
        const controls = [...(body ? body.querySelectorAll('.kb-embed-grid :is(select, input)') : [])];
        const rows = controls.map(node => {
          node.scrollIntoView({ block: 'center', inline: 'nearest' });
          const r = node.getBoundingClientRect();
          const x = Math.round(r.x + r.width / 2);
          const y = Math.round(r.y + r.height / 2);
          const hit = document.elementFromPoint(x, y);
          const field = node.closest('.kb-field');
          return {
            tag: node.tagName.toLowerCase() + (node.type ? ':' + node.type : ''),
            label: ((field && field.firstChild && field.firstChild.textContent) || '').replace(/\\s+/g, ' ').trim(),
            disabled: !!node.disabled,
            rect: Math.round(r.left) + ',' + Math.round(r.top) + ' ' + Math.round(r.width) + '×' + Math.round(r.height),
            inView: r.width > 0 && r.height > 0 && r.top >= -1 && r.bottom <= window.innerHeight + 2
              && r.left >= -1 && r.right <= window.innerWidth + 2,
            hit: hit ? String(hit.className || hit.tagName) : '',
            hitSelf: !!hit && (hit === node || node.contains(hit)),
          };
        });
        return {
          bodyHeight: brect ? Math.round(brect.height) : 0,
          sectionWidth: srect ? Math.round(srect.width) : 0,
          sectionRight: srect ? Math.round(srect.right) : 0,
          innerWidth: window.innerWidth,
          innerHeight: window.innerHeight,
          controls: rows,
        };
      })()`);
      const controls = (audit && audit.controls) || [];
      const numbers = controls.filter(row => row.tag === 'input:number');
      add(panelName,
        panelSpot.inside && !panelSpot.inDetails && panelSpot.expanded === null
          && !!audit && audit.bodyHeight > 0
          && Math.abs(audit.bodyHeight - panelSpot.beforeHeight) <= 2
          && controls.length === 6 && audit.sectionRight <= audit.innerWidth + 1,
        '标题=' + JSON.stringify(panelSpot.text) + ' · aria-expanded=' + String(panelSpot.expanded)
          + ' · 在 details 里=' + (panelSpot.inDetails ? '是' : '否')
          + ' · 点标题前/后 .kb-embed-body 高=' + panelSpot.beforeHeight + '/' + (audit ? audit.bodyHeight : '—')
          + ' · 控件=' + controls.length + ' 个 · 面板宽=' + (audit ? audit.sectionWidth : '—')
          + ' · 面板右边界=' + (audit ? audit.sectionRight : '—') + ' · 视口宽=' + (audit ? audit.innerWidth : '—')
          + ' · 点=' + (panelSpot.inside ? panelSpot.x + ',' + panelSpot.y : '没派发（命中被挡：' + panelSpot.hit + '）'));
      add(fieldsName,
        controls.length === 6 && controls.every(row => row.inView && row.hitSelf)
          && numbers.length === 4 && numbers.every(row => !row.disabled),
        controls.length
          ? controls.map(row => row.label + '=' + row.rect + (row.inView ? ' 在视口' : ' 出视口')
            + (row.hitSelf ? '·命中' : '·命中' + row.hit) + (row.disabled ? '·disabled' : '')).join(' | ')
            + ' · 数字输入 ' + numbers.length + ' 个，可编辑 ' + numbers.filter(row => !row.disabled).length + ' 个'
            + ' · 视口=' + (audit ? audit.innerWidth + '×' + audit.innerHeight : '—')
          : '没有读到 .kb-embed-grid 里的控件');
      return checks;
    },
  },
  {
    // /cost · 390×844 窄屏（known-gaps.md:64 那条「其余页面只按桌面宽度断言」的缺口之一）。
    // 两块栅格在 620px 断点塌成单列（web/src/pages/cost/cost.css:71-74），
    // 所以这里只量几何：卡片右边界、相邻卡片是否真的上下排、tab 与会话选择框还点不点得到。
    // 结构全走类名（都逐条对过源码）：
    //   .cost-page / .page-inner.cost-stack / header.cost-hero → CostPage.tsx:23-24（会话 select 在 :25）
    //   .settings-tabs.cost-tabs + [role=tabpanel]             → cost/common.tsx:33-35
    //   .cost-metrics（section[aria-label=回合统计]）> 3× .cost-card → cost/Overview.tsx:51-55
    //   .cost-detail-grid > 2× section.page-card.cost-card    → cost/Overview.tsx:58-64
    //   预算面板的 3 个 form.page-card.cost-card.cost-form → cost/Budgets.tsx:47
    // 点 tab 的交互放在 after：pollChecks 会反复求值 expression，表达式里点一下「预算」就把概览面板卸了，
    // 下一轮自己就量不到 .cost-detail-grid —— 那是把自己弄红的写法。
    key: 'cost-narrow',
    path: '/cost',
    title: '成本与可靠性页 · 窄屏（390×844）',
    viewport: { width: 390, height: 844, mobile: true },
    timeout: 25000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const box = node => node ? node.getBoundingClientRect() : null;
      const size = node => { const rect = box(node); return rect ? Math.round(rect.left) + ',' + Math.round(rect.top) + ' ' + Math.round(rect.width) + '×' + Math.round(rect.height) : '无'; };
      const fitsRight = node => { const rect = box(node); return !!rect && rect.width > 0 && rect.height > 0 && rect.right <= window.innerWidth + 2; };
      const hero = document.querySelector('.cost-page .page-inner.cost-stack > .cost-hero');
      add('成本页骨架存在、视口确实被压到 390（.cost-page / .page-inner.cost-stack / .cost-hero）',
        !!document.querySelector('.cost-page') && !!document.querySelector('.cost-page > .page-inner.cost-stack')
          && !!hero && window.innerWidth <= 420,
        'page=' + (document.querySelector('.cost-page') ? '有' : '无')
          + ' · inner=' + (document.querySelector('.page-inner.cost-stack') ? '有' : '无')
          + ' · hero=' + size(hero) + ' · innerWidth=' + window.innerWidth);
      const doc = document.documentElement;
      add('没有横向溢出（scrollWidth 不超过视口）',
        doc.scrollWidth <= window.innerWidth + 2,
        'scrollWidth=' + doc.scrollWidth + ' · innerWidth=' + window.innerWidth);
      const metrics = document.querySelector('.cost-metrics');
      const cards = [...(metrics ? metrics.querySelectorAll('.cost-card') : [])];
      add('「回合统计」卡片区渲染、三张指标卡都在、整块右边界不越界（.cost-metrics > .cost-card）',
        cards.length === 3 && fitsRight(metrics),
        'cards=' + cards.length + ' · metrics=' + size(metrics)
          + ' · 首卡=' + size(cards[0]) + ' · 视口宽=' + window.innerWidth);
      const first = box(cards[0]);
      const second = box(cards[1]);
      const detailCards = [...document.querySelectorAll('.cost-detail-grid > .page-card')];
      const upper = box(detailCards[0]);
      const lower = box(detailCards[1]);
      add('窄屏下栅格塌成一列：三张指标卡逐张下移、「按模型汇总 / 慢 Trace」两块也纵向堆叠',
        !!first && !!second && second.top >= first.bottom - 2
          && detailCards.length === 2 && !!upper && !!lower && lower.top >= upper.bottom - 2
          && fitsRight(detailCards[0]) && fitsRight(detailCards[1]),
        '卡片1 bottom=' + (first ? Math.round(first.bottom) : '—') + ' · 卡片2 top=' + (second ? Math.round(second.top) : '—')
          + ' · 明细块=' + detailCards.length
          + ' · 明细1 bottom=' + (upper ? Math.round(upper.bottom) : '—') + ' · 明细2 top=' + (lower ? Math.round(lower.top) : '—')
          + ' · 明细2=' + size(detailCards[1]));
      const tabs = [...document.querySelectorAll('.cost-tabs [role=tab]')];
      const tabRow = document.querySelector('.cost-tabs');
      const session = document.querySelector('.cost-hero .cost-session select');
      add('关键控件仍可见可点：三个 tab 与会话维度选择框都有尺寸、不越右边界、未被禁用',
        tabs.length === 3 && tabs.every(tab => fitsRight(tab) && !tab.disabled) && fitsRight(tabRow)
          && !!session && !session.disabled && fitsRight(session),
        'tabs=' + (tabs.map(tab => (tab.textContent || '').trim()).join('/') || '无')
          + ' · tab 行=' + size(tabRow)
          + ' · 会话 select=' + size(session) + ' · select.disabled=' + (session ? session.disabled : '—'));
      return { checks };
    })()`,
    after: async ({ cdp }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const clickTab = async label => {
        const clicked = await evaluate(cdp, `(() => {
          const tab = [...document.querySelectorAll('.cost-tabs [role=tab]')].find(node => (node.textContent || '').trim() === ${JSON.stringify('预算')});
          if (!tab) return false;
          tab.click();
          return true;
        })()`);
        await sleep(400);
        return clicked;
      };
      const clickBack = async () => {
        const clicked = await evaluate(cdp, `(() => {
          const tab = [...document.querySelectorAll('.cost-tabs [role=tab]')].find(node => (node.textContent || '').trim() === ${JSON.stringify('概览')});
          if (!tab) return false;
          tab.click();
          return true;
        })()`);
        await sleep(400);
        return clicked;
      };
      const panelState = () => evaluate(cdp, `(() => {
        const tabs = [...document.querySelectorAll('.cost-tabs [role=tab]')];
        const forms = [...document.querySelectorAll('[role=tabpanel] .cost-form')];
        return {
          selected: tabs.filter(node => node.getAttribute('aria-selected') === 'true').map(node => (node.textContent || '').trim()),
          forms: forms.length,
          formsFit: forms.length > 0 && forms.every(node => {
            const rect = node.getBoundingClientRect();
            return rect.width > 0 && rect.height > 0 && rect.right <= window.innerWidth + 2;
          }),
          detailGrid: !!document.querySelector('.cost-detail-grid'),
          innerWidth: window.innerWidth,
        };
      })()`);
      const toBudget = await clickTab('预算');
      const budget = await panelState();
      const toOverview = await clickBack();
      const overview = await panelState();
      add('点「预算」真的切过去（aria-selected=预算、tabpanel 里 3 个 .cost-form 有尺寸且不越右边界），再点回「概览」明细栅格回来',
        toBudget === true && !!budget && budget.selected.length === 1 && budget.selected[0] === '预算'
          && budget.forms === 3 && budget.formsFit
          && toOverview === true && !!overview && overview.selected.length === 1 && overview.selected[0] === '概览'
          && overview.detailGrid,
        '点预算=' + toBudget + ' · selected=' + (budget ? (budget.selected.join('/') || '无') : '读不到')
          + ' · .cost-form=' + (budget ? budget.forms : '—') + '（有尺寸且不越界=' + (budget ? budget.formsFit : '—') + '）'
          + ' · 点回概览=' + toOverview + ' · selected=' + (overview ? (overview.selected.join('/') || '无') : '读不到')
          + ' · 明细栅格回来=' + (overview ? overview.detailGrid : '—')
          + ' · 视口宽=' + (overview ? overview.innerWidth : '—'));
      return checks;
    },
  },
  {
    // /stats · 390×844 窄屏。StatsPage.tsx:31-47 依次是 header.page-intro（内含 .segmented 两个区间按钮）、
    // p.stats-range-note、section.page-card.cache-lifetime（stats/StatsWidgets.tsx:37；两列 minmax(0,1fr) auto 见 stats/stats.css:22）、
    // .stats-widget（:21）、section.page-card.trend-card、最后一个 section.page-card（按模型汇总，
    // 有数据→div.data-scroll[aria-label=按模型汇总表]，空数据→p.panel-empty，加载→div.skeleton）。
    // 「按模型汇总」卡按「里面有 .data-scroll 或 .panel-empty」定位，不数卡片也不认中文标题。
    key: 'stats-narrow',
    path: '/stats',
    title: '用量统计页 · 窄屏（390×844）',
    viewport: { width: 390, height: 844, mobile: true },
    timeout: 25000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const box = node => node ? node.getBoundingClientRect() : null;
      const size = node => { const rect = box(node); return rect ? Math.round(rect.left) + ',' + Math.round(rect.top) + ' ' + Math.round(rect.width) + '×' + Math.round(rect.height) : '无'; };
      const fitsRight = node => { const rect = box(node); return !!rect && rect.width > 0 && rect.height > 0 && rect.right <= window.innerWidth + 2; };
      const cache = document.querySelector('.stats-page section.page-card.cache-lifetime');
      add('统计页骨架存在、视口确实被压到 390（.stats-page / .page-inner / .cache-lifetime）',
        !!document.querySelector('.stats-page') && !!document.querySelector('.stats-page > .page-inner')
          && !!cache && window.innerWidth <= 420,
        'page=' + (document.querySelector('.stats-page') ? '有' : '无') + ' · cache=' + size(cache)
          + ' · innerWidth=' + window.innerWidth);
      const doc = document.documentElement;
      add('没有横向溢出（scrollWidth 不超过视口）',
        doc.scrollWidth <= window.innerWidth + 2,
        'scrollWidth=' + doc.scrollWidth + ' · innerWidth=' + window.innerWidth);
      add('主要内容卡片「总平均缓存命中率」右边界不越界（.cache-lifetime，两列 minmax(0,1fr) auto）',
        fitsRight(cache),
        'cache=' + size(cache) + ' · right=' + (cache ? Math.round(box(cache).right) : '无')
          + ' · 视口宽=' + window.innerWidth
          + ' · 内部 meta 列数=' + (cache ? getComputedStyle(cache.querySelector('.cache-lifetime-meta') || cache).gridTemplateColumns.split(' ').length : '—'));
      const widget = document.querySelector('.stats-page .stats-widget');
      const trend = document.querySelector('.stats-page .trend-card');
      const cacheRect = box(cache);
      const widgetRect = box(widget);
      const trendRect = box(trend);
      add('窄屏下相邻区块纵向堆叠：缓存卡 → 指标区 → 每日用量（后一块顶端不低于前一块底端）',
        !!cacheRect && !!widgetRect && !!trendRect
          && widgetRect.top >= cacheRect.bottom - 2 && trendRect.top >= widgetRect.bottom - 2
          && fitsRight(widget) && fitsRight(trend),
        'cache.bottom=' + (cacheRect ? Math.round(cacheRect.bottom) : '—')
          + ' · widget.top/bottom=' + (widgetRect ? Math.round(widgetRect.top) + '/' + Math.round(widgetRect.bottom) : '—')
          + ' · trend.top=' + (trendRect ? Math.round(trendRect.top) : '—')
          + ' · 指标卡=' + document.querySelectorAll('.stats-page .stats-cards .metric-card').length + ' 张');
      const modelCard = [...document.querySelectorAll('.stats-page section.page-card')]
        .find(node => node.querySelector('.data-scroll, .panel-empty'));
      const table = modelCard ? modelCard.querySelector('.data-scroll') : null;
      const empty = modelCard ? modelCard.querySelector('.panel-empty') : null;
      add('「按模型汇总」卡渲染（表格容器 .data-scroll 或空态 .panel-empty 二选一）且右边界不越界',
        !!modelCard && fitsRight(modelCard) && (!!table !== !!empty),
        'card=' + size(modelCard)
          + ' · 表格容器=' + (table ? Math.round(box(table).width) + '×' + Math.round(box(table).height) + '（表格 ' + table.querySelectorAll('tbody tr').length + ' 行）' : '无')
          + ' · 空态=' + (empty ? '有' : '无')
          + ' · 视口宽=' + window.innerWidth);
      return { checks };
    })()`,
    after: async ({ cdp }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const pressed = () => evaluate(cdp, `(() => [...document.querySelectorAll('.stats-page .segmented button')].map(node => ({
        text: (node.textContent || '').trim(),
        pressed: node.getAttribute('aria-pressed'),
        width: Math.round(node.getBoundingClientRect().width),
        right: Math.round(node.getBoundingClientRect().right),
        innerWidth: window.innerWidth,
      })))()`);
      const click = index => evaluate(cdp, `(() => {
        const buttons = [...document.querySelectorAll('.stats-page .segmented button')];
        if (!buttons[${index}]) return false;
        buttons[${index}].click();
        return true;
      })()`);
      const before = await pressed();
      const to30 = await click(1);
      await sleep(700);
      const thirty = await pressed();
      const settled = await pollChecks(cdp, `(() => {
        const widget = document.querySelector('.stats-page .stats-widget');
        const cache = document.querySelector('.stats-page section.page-card.cache-lifetime');
        const note = document.querySelector('.stats-page .stats-range-note');
        const scrollWidth = document.documentElement.scrollWidth;
        return { checks: [{
          name: '区间切换后不破版',
          pass: !!widget && widget.getAttribute('aria-busy') === 'false' && !!cache && !!note && scrollWidth <= window.innerWidth + 2,
          detail: 'aria-busy=' + (widget ? widget.getAttribute('aria-busy') : '无') + ' · cache=' + (cache ? '在' : '不见')
            + ' · scrollWidth=' + scrollWidth + ' · innerWidth=' + window.innerWidth,
        }]};
      })()`, 8000);
      const back = await click(0);
      await sleep(500);
      const restored = await pressed();
      add('区间切换（近 7 天 → 近 30 天 → 近 7 天）真的生效、aria-pressed 跟着走、切完不破版',
        to30 === true && !!thirty && thirty.length === 2
          && thirty[1].pressed === 'true' && thirty[0].pressed === 'false'
          && thirty.every(row => row.width > 0 && row.right <= row.innerWidth + 2)
          && settled.checks.every(check => check.pass)
          && back === true && !!restored && restored.length === 2
          && restored[0].pressed === 'true' && restored[1].pressed === 'false'
          && restored.every(row => row.width > 0 && row.right <= row.innerWidth + 2),
        '切换前=' + (before ? before.map(row => row.text + ':' + row.pressed).join(' / ') : '读不到')
          + ' · 切到 30 天=' + (to30 === true)
          + ' · 切后=' + (thirty ? thirty.map(row => row.text + ':' + row.pressed + ' w=' + row.width + ' right=' + row.right).join(' / ') : '读不到')
          + ' · 落定检查=' + (settled.checks.map(check => check.detail).join(' | ') || '没读到')
          + ' · 切回 7 天=' + (back === true)
          + ' · 复原=' + (restored ? restored.map(row => row.text + ':' + row.pressed).join(' / ') : '读不到'));
      return checks;
    },
  },
  {
    // /chat · 390×844 窄屏。ChatPage.tsx:600-601 是 div.chat-layout > section.conversation[aria-label=对话]，
    // 它的直接子元素依次是 div.conversation-bar（:604）、div.chat-flow（:644 起，末尾 :674 闭合）、
    // div.composer-wrap（:675）> form.composer.glass（:687）> textarea[aria-label=输入消息]（:699）
    // + div.composer-actions（:706）里的 .attachment-button（:707）、select[aria-label=审批模式]（:717）、
    // button.send-button（:718）。760px 断点把 .composer-wrap/.message-stack 收到 calc(100% - 24px)（global.css:203），
    // 390 下左右抽屉都关（App.tsx:263 起按 matchMedia 取反），所以这条流程是单列。
    key: 'chat-narrow',
    path: '/chat',
    title: '对话页 · 窄屏（390×844）',
    viewport: { width: 390, height: 844, mobile: true },
    timeout: 25000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const box = node => node ? node.getBoundingClientRect() : null;
      const size = node => { const rect = box(node); return rect ? Math.round(rect.left) + ',' + Math.round(rect.top) + ' ' + Math.round(rect.width) + '×' + Math.round(rect.height) : '无'; };
      const fitsRight = node => { const rect = box(node); return !!rect && rect.width > 0 && rect.height > 0 && rect.right <= window.innerWidth + 2; };
      const layout = document.querySelector('.chat-layout');
      const conversation = document.querySelector('.chat-layout > .conversation');
      const bar = document.querySelector('.conversation > .conversation-bar');
      const flow = document.querySelector('.conversation > .chat-flow');
      const wrap = document.querySelector('.conversation > .composer-wrap');
      const form = document.querySelector('.composer-wrap > form.composer');
      add('对话页骨架存在、视口确实被压到 390（.chat-layout / .conversation / .chat-flow / .composer-wrap）',
        !!layout && !!conversation && !!bar && !!flow && !!wrap && !!form && window.innerWidth <= 420
          && layout.getBoundingClientRect().width <= window.innerWidth + 2,
        'layout=' + size(layout) + ' · conversation=' + size(conversation)
          + ' · flow=' + size(flow) + ' · wrap=' + size(wrap) + ' · innerWidth=' + window.innerWidth);
      const doc = document.documentElement;
      add('没有横向溢出（scrollWidth 不超过视口）',
        doc.scrollWidth <= window.innerWidth + 2,
        'scrollWidth=' + doc.scrollWidth + ' · innerWidth=' + window.innerWidth
          + ' · body.scrollWidth=' + document.body.scrollWidth);
      add('输入区整块不越右边界（form.composer.glass 在 390 宽下仍是 100% 内的一个块）',
        fitsRight(form),
        'composer=' + size(form) + ' · right=' + (form ? Math.round(box(form).right) : '无')
          + ' · 视口宽=' + window.innerWidth);
      const barRect = box(bar);
      const flowRect = box(flow);
      const wrapRect = box(wrap);
      add('三段相邻区块纵向堆叠：标题栏 → 消息流 → 输入区（后一块顶端不低于前一块底端）',
        !!barRect && !!flowRect && !!wrapRect
          && flowRect.top >= barRect.bottom - 2 && wrapRect.top >= flowRect.bottom - 2
          && fitsRight(flow) && fitsRight(wrap),
        'bar.bottom=' + (barRect ? Math.round(barRect.bottom) : '—')
          + ' · flow.top/bottom=' + (flowRect ? Math.round(flowRect.top) + '/' + Math.round(flowRect.bottom) : '—')
          + ' · wrap.top=' + (wrapRect ? Math.round(wrapRect.top) : '—')
          + ' · wrap.right=' + (wrapRect ? Math.round(wrapRect.right) : '—'));
      const area = document.querySelector('.composer textarea[aria-label="输入消息"]');
      let hitSelf = false;
      let hitName = '';
      const areaRect = box(area);
      if (areaRect && areaRect.width > 0 && areaRect.height > 0) {
        const x = Math.round(areaRect.left + areaRect.width / 2);
        const y = Math.round(areaRect.top + areaRect.height / 2);
        const hit = document.elementFromPoint(x, y);
        hitSelf = !!hit && (hit === area || area.contains(hit));
        hitName = hit ? String(hit.className || hit.tagName) : '';
      }
      add('关键输入框可点：textarea[aria-label=输入消息] 有尺寸、不越右边界、未禁用、命中测试落在自己身上',
        !!area && !area.disabled && fitsRight(area) && hitSelf,
        'textarea=' + size(area) + ' · disabled=' + (area ? area.disabled : '—')
          + ' · 命中=' + (hitSelf ? '自身' : '被挡：' + hitName));
      // ChatPage.tsx:687-718 的 DOM 顺序是 textarea 在上、div.composer-actions 在下，所以「控件行仍在
      // 输入框下面、且整行没被 form 底边裁掉」才是这条要量的几何关系（不要凭直觉写成「在输入框上方」）。
      const actions = document.querySelector('.composer-actions');
      const attachments = document.querySelector('.composer-actions .attachment-button');
      const approval = document.querySelector('.composer-actions select[aria-label="审批模式"]');
      const send = document.querySelector('.composer-actions button.send-button');
      const actionsRect = box(actions);
      const formRect = box(form);
      const areaRect2 = box(area);
      add('输入区关键控件都还在原位：附件按钮 / 审批模式选择 / 发送按钮都有尺寸、不越右边界、控件行没被 form 底边裁掉',
        !!actions && fitsRight(attachments) && fitsRight(approval) && fitsRight(send) && fitsRight(actions)
          && !!areaRect2 && !!actionsRect && actionsRect.top >= areaRect2.bottom - 2
          && !!formRect && actionsRect.bottom <= formRect.bottom + 2,
        '附件按钮=' + size(attachments) + ' · 审批模式=' + size(approval) + ' · 发送=' + size(send)
          + ' · 控件行=' + size(actions)
          + ' · 控件行在输入框下方=' + (areaRect2 && actionsRect ? actionsRect.top >= areaRect2.bottom - 2 : '—')
          + ' · 控件行底边 vs form 底边=' + (actionsRect && formRect ? Math.round(actionsRect.bottom) + '/' + Math.round(formRect.bottom) : '—')
          + ' · 视口宽=' + window.innerWidth);
      return { checks };
    })()`,
  },
  {
    // /teams · 390×844 窄屏。teams/TeamsPage.tsx:169-179 是 div.teams-page，直接子元素依次
    // header.teams-hero、nav.teams-toggle.teams-mobile-nav[aria-label=编排面板]（运行列表/运行详情/创建与设置，
    // 带 aria-pressed）、Workspace 返回的 div.teams-grid[data-panel=...]。
    // teams.css 末尾 @media (max-width: 767px) 把 .teams-grid 换成 display:block、让 .teams-mobile-nav 显形，
    // 并按 data-panel 只留一栏；数据是空态（没选根会话）也照样渲染 p.teams-empty。
    key: 'teams-narrow',
    path: '/teams',
    title: '团队与编排页 · 窄屏（390×844）',
    viewport: { width: 390, height: 844, mobile: true },
    timeout: 25000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const box = node => node ? node.getBoundingClientRect() : null;
      const size = node => { const rect = box(node); return rect ? Math.round(rect.left) + ',' + Math.round(rect.top) + ' ' + Math.round(rect.width) + '×' + Math.round(rect.height) : '无'; };
      const fitsRight = node => { const rect = box(node); return !!rect && rect.width > 0 && rect.height > 0 && rect.right <= window.innerWidth + 2; };
      const page = document.querySelector('.teams-page');
      const hero = document.querySelector('.teams-page > .teams-hero');
      const nav = document.querySelector('.teams-page > .teams-mobile-nav');
      const grid = document.querySelector('.teams-page > .teams-grid');
      add('编排页骨架存在、视口确实被压到 390（.teams-page / .teams-hero / .teams-mobile-nav / .teams-grid）',
        !!page && !!hero && !!nav && !!grid && window.innerWidth <= 420,
        'page=' + size(page) + ' · hero=' + size(hero) + ' · nav=' + size(nav) + ' · grid=' + size(grid)
          + ' · innerWidth=' + window.innerWidth);
      const doc = document.documentElement;
      add('没有横向溢出（scrollWidth 不超过视口）',
        doc.scrollWidth <= window.innerWidth + 2,
        'scrollWidth=' + doc.scrollWidth + ' · innerWidth=' + window.innerWidth);
      add('主要内容面板 header.teams-hero 右边界不越界',
        fitsRight(hero),
        'hero=' + size(hero) + ' · right=' + (hero ? Math.round(box(hero).right) : '无')
          + ' · 视口宽=' + window.innerWidth);
      const heroRect = box(hero);
      const navRect = box(nav);
      const gridRect = box(grid);
      const navStyle = nav ? getComputedStyle(nav) : null;
      const gridStyle = grid ? getComputedStyle(grid) : null;
      add('窄屏下三段纵向堆叠且栅格塌成一列：hero → 面板切换条 → .teams-grid（display 从 grid 变 block）',
        !!heroRect && !!navRect && !!gridRect
          && navRect.top >= heroRect.bottom - 2 && gridRect.top >= navRect.bottom - 2
          && !!gridStyle && gridStyle.display === 'block' && !!navStyle && navStyle.display === 'flex',
        'hero.bottom=' + (heroRect ? Math.round(heroRect.bottom) : '—')
          + ' · nav.top/display=' + (navRect ? Math.round(navRect.top) : '—') + '/' + (navStyle ? navStyle.display : '—')
          + ' · grid.top/display=' + (gridRect ? Math.round(gridRect.top) : '—') + '/' + (gridStyle ? gridStyle.display : '—')
          + ' · data-panel=' + (grid ? grid.getAttribute('data-panel') : '—'));
      const list = document.querySelector('.teams-grid > .teams-list');
      const empty = document.querySelector('.teams-grid > .teams-list .teams-empty');
      const navButtons = [...document.querySelectorAll('.teams-mobile-nav > button')];
      add('关键面板与控件可用：运行列表可见（空态 .teams-empty 也有尺寸）、切换条三个按钮都点得到',
        fitsRight(list) && fitsRight(empty)
          && navButtons.length === 3 && navButtons.every(button => fitsRight(button) && !button.disabled)
          && navButtons.filter(button => button.getAttribute('aria-pressed') === 'true').length === 1,
        'list=' + size(list) + ' · 空态=' + size(empty)
          + ' · 切换条=' + navButtons.map(button => (button.textContent || '').trim()
            + '(' + Math.round(box(button).width) + '×' + Math.round(box(button).height) + '·pressed=' + button.getAttribute('aria-pressed') + ')').join(' / '));
      return { checks };
    })()`,
    after: async ({ cdp }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const switchPanel = async label => {
        const clicked = await evaluate(cdp, `(() => {
          const button = [...document.querySelectorAll('.teams-mobile-nav > button')]
            .find(node => (node.textContent || '').trim() === ${JSON.stringify('运行详情')});
          if (!button) return false;
          button.click();
          return true;
        })()`);
        await sleep(350);
        return clicked;
      };
      const switchList = async () => {
        const clicked = await evaluate(cdp, `(() => {
          const button = [...document.querySelectorAll('.teams-mobile-nav > button')]
            .find(node => (node.textContent || '').trim() === ${JSON.stringify('运行列表')});
          if (!button) return false;
          button.click();
          return true;
        })()`);
        await sleep(350);
        return clicked;
      };
      const state = () => evaluate(cdp, `(() => {
        const grid = document.querySelector('.teams-grid');
        const detail = document.querySelector('.teams-grid > .teams-detail');
        const list = document.querySelector('.teams-grid > .teams-list');
        const rect = detail ? detail.getBoundingClientRect() : null;
        const buttons = [...document.querySelectorAll('.teams-mobile-nav > button')];
        return {
          panel: grid ? grid.getAttribute('data-panel') : '—',
          detail: !!detail && !!rect && rect.width > 0 && rect.height > 0 && rect.right <= window.innerWidth + 2,
          listDisplay: list ? getComputedStyle(list).display : '—',
          pressed: buttons.filter(node => node.getAttribute('aria-pressed') === 'true').map(node => (node.textContent || '').trim()),
          innerWidth: window.innerWidth,
        };
      })()`);
      const toDetail = await switchPanel('运行详情');
      const detailView = await state();
      const backToList = await switchList();
      const listView = await state();
      add('切换条真的切换单栏：点「运行详情」→ detail 占满且 list 被隐藏、点回「运行列表」→ list 回来',
        toDetail === true && !!detailView && detailView.panel === 'detail' && detailView.detail
          && detailView.listDisplay === 'none' && detailView.pressed.length === 1 && detailView.pressed[0] === '运行详情'
          && backToList === true && !!listView && listView.panel === 'list'
          && listView.listDisplay !== 'none',
        '点运行详情=' + toDetail + ' · data-panel=' + (detailView ? detailView.panel : '—')
          + ' · detail 有尺寸不越界=' + (detailView ? detailView.detail : '—')
          + ' · list display=' + (detailView ? detailView.listDisplay : '—')
          + ' · aria-pressed=' + (detailView ? (detailView.pressed.join('/') || '无') : '—')
          + ' · 点回列表=' + backToList + ' · data-panel=' + (listView ? listView.panel : '—')
          + ' · list display=' + (listView ? listView.listDisplay : '—')
          + ' · 视口宽=' + (listView ? listView.innerWidth : '—'));
      return checks;
    },
  },
  {
    // 页面动作桥（/plugins 的插件页 iframe）：pagedemo 的 overview 页声明了 actions = ["hello_greet"]，
    // iframe 里点「打个招呼」→ postMessage(lumen:action) → 宿主代调只读工具 → 回 lumen:action-result。
    // iframe 是 sandbox="allow-scripts" 的不透明源，宿主 JS 读不到它的 document；
    // 进子帧只能靠 CDP：Page.getFrameTree 找到帧 + Page.createIsolatedWorld 开隔离世界（DOM 与主世界共享），
    // 之后所有求值都带 contextId（见 attachPluginFrame）。
    key: 'plugins-page-action',
    url: `/plugins?plugin=${keys.pagePlugin}`,
    title: '插件页 · 页面动作桥（iframe 内点按钮 → 宿主代调只读工具）',
    timeout: 25000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail === undefined ? '' : detail });
      const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
      const pluginId = ${JSON.stringify(keys.pagePlugin)};
      // ?plugin= 是选的稳定锚点（PluginsPage 读 URLSearchParams 后 setSelectedId），不靠「第一个」。
      const detail = document.querySelector('.plugins-detail');
      const idCell = detail ? clean(detail.querySelector('.plugins-meta dd')) : '';
      const preview = detail
        ? [...detail.querySelectorAll('.plugins-pages button')]
          .find(node => (node.getAttribute('aria-label') || '').includes('overview'))
        : null;
      // 只点一次：浮层里的 iframe 会被重建，重复点等于把动作状态复位。
      if (preview && !document.querySelector('.plugin-page-backdrop')) preview.click();
      const frame = document.querySelector('.plugin-page-frame');
      const src = frame ? (frame.getAttribute('src') || '') : '';
      const sandbox = frame ? frame.getAttribute('sandbox') : '';
      add('选中页面动作插件后点「预览」，.plugin-page-frame 打开它的 overview 页（sandbox=allow-scripts）',
        !!detail && idCell === pluginId && !!preview && !!frame
        && src.includes('/api/plugins/' + pluginId + '/pages/overview') && sandbox === 'allow-scripts',
        'id=' + (idCell || '无') + ' · 预览按钮=' + (preview ? '有' : '无')
        + ' · src=' + (src || '无') + ' · sandbox=' + (sandbox || '无'));
      return { checks };
    })()`,
    // iframe 内的三步：进子帧上下文 → 找 DOM → 点按钮 → 等动作回包落到 #action-status / #action-output。
    after: async ({ cdp }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      let attached;
      try {
        attached = await attachPluginFrame(cdp, `/api/plugins/${keys.pagePlugin}/pages/overview`, 15000);
      } catch (error) {
        add('进入 iframe 的执行上下文，找到 #action-output 与「打个招呼」按钮（未禁用）', false, error.message);
        add('在 iframe 上下文里点一次「打个招呼」按钮', false, '没有拿到子帧 contextId');
        add('点「打个招呼」后 8 秒内 #action-status 以「动作：ok」开头且 #action-output 非空', false, '没有拿到子帧 contextId');
        return checks;
      }
      // ① 子帧 DOM 就位：#action-output 与按钮（真实 id 是 #action-greet，不是任务描述里的 #action-go）。
      const dom = await pollChecks(cdp, `(() => {
        const output = document.querySelector('#action-output');
        const button = document.querySelector('#action-greet');
        const status = document.querySelector('#action-status');
        const label = button ? (button.textContent || '').trim() : '';
        return { checks: [{
          name: '进入 iframe 的执行上下文，找到 #action-output 与「打个招呼」按钮（未禁用）',
          pass: !!output && !!button && label.includes('打个招呼') && button.disabled === false,
          detail: 'output=' + (output ? '有' : '无') + ' · button=' + (button ? '有' : '无')
            + ' · 文案=' + JSON.stringify(label) + ' · disabled=' + (button ? button.disabled : '无')
            + ' · status=' + (status ? JSON.stringify((status.textContent || '').trim()) : '无'),
        }] };
      })()`, 12000, attached.contextId);
      const first = dom.checks[0];
      add(first?.name ?? '进入 iframe 的执行上下文，找到 #action-output 与「打个招呼」按钮（未禁用）',
        !!first?.pass, first?.detail ?? '子帧里没有快照');

      // ② 点按钮：写进 window.__e2ePageAction 保证只点一次（pollChecks 已退出，但异常重跑也幂等）。
      const click = await evaluate(cdp, `(() => {
        const memory = (window.__e2ePageAction = window.__e2ePageAction || {});
        const button = document.querySelector('#action-greet');
        if (!button) return { ok: false, detail: '子帧里没有 #action-greet' };
        if (memory.clicked) return { ok: true, detail: '本轮已经点过（幂等跳过）' };
        button.click();
        memory.clicked = true;
        return { ok: true, detail: '已在子帧上下文里点击 #action-greet' };
      })()`, attached.contextId).catch(error => ({ ok: false, detail: error.message }));
      add('在 iframe 上下文里点一次「打个招呼」按钮', !!click?.ok, click?.detail ?? '没有返回');

      // ③ 动作回包：宿主最多等插件 8s，这里同样给 8s，失败时把两个选择器的当前文本都带进 detail。
      const settled = await pollChecks(cdp, `(() => {
        const status = document.querySelector('#action-status');
        const output = document.querySelector('#action-output');
        const text = status ? (status.textContent || '').trim() : '';
        const body = output ? (output.textContent || '').trim() : '';
        return { checks: [{
          name: '点「打个招呼」后 8 秒内 #action-status 以「动作：ok」开头且 #action-output 非空',
          pass: text.startsWith('动作：ok') && body.length > 0,
          detail: '#action-status=' + JSON.stringify(text) + ' · #action-output=' + JSON.stringify(body.slice(0, 160)),
        }] };
      })()`, 8000, attached.contextId);
      const last = settled.checks[0];
      add(last?.name ?? '点「打个招呼」后 8 秒内 #action-status 以「动作：ok」开头且 #action-output 非空',
        !!last?.pass, last?.detail ?? '子帧里没有快照');
      return checks;
    },
  },
  {
    // 加载警告（详情卡里的 section.plugins-warnings）：warndemo 的清单**故意写错**——
    // [[hooks]] name="tool.after" kind="gate"（tool.after 的实际能力是 notify，只有 tool.before 能 deny）
    // + reads 里带 tool.secret（不在钩子字段白名单）。声明写错只进 warnings、不挡加载，status 仍是 loaded。
    // 对照：pagedemo 用同一份 hello.wasm + page.html，清单没写错，详情里不该出现这个区块。
    key: 'plugins-warnings',
    url: `/plugins?plugin=${keys.warnPlugin}`,
    title: '插件页 · 加载警告',
    timeout: 25000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail === undefined ? '' : detail });
      const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
      const pluginId = ${JSON.stringify(keys.warnPlugin)};
      const detail = document.querySelector('.plugins-detail');
      const idCell = detail ? clean(detail.querySelector('.plugins-meta dd')) : '';
      const warn = detail ? detail.querySelector('.plugins-warnings') : null;
      const heading = warn ? clean(warn.querySelector('h3')) : '';
      const items = warn ? [...warn.querySelectorAll('li')].map(clean) : [];
      add('声明写错的插件详情出现 .plugins-warnings，条数 ≥ 1 且标题含「加载警告」',
        !!detail && idCell === pluginId && !!warn && items.length >= 1 && heading.includes('加载警告'),
        'id=' + (idCell || '无') + ' · 区块=' + (warn ? '有' : '无') + ' · 标题=' + JSON.stringify(heading)
        + ' · ' + items.length + ' 条：' + (items.join(' / ').slice(0, 240) || '无'));
      return { checks };
    })()`,
    // 对照页（清单没写错的 pagedemo）：整页导航过去，等详情卡换成它，再断言没有 .plugins-warnings。
    after: async ({ cdp }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const pluginId = keys.pagePlugin;
      await cdp.send('Page.navigate', { url: `${keys.base}/plugins?plugin=${pluginId}` }).catch(() => {});
      await waitForDom(cdp, 15000);
      const snapshot = await pollChecks(cdp, `(() => {
        const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
        const detail = document.querySelector('.plugins-detail');
        const idCell = detail ? clean(detail.querySelector('.plugins-meta dd')) : '';
        const warn = detail ? detail.querySelectorAll('.plugins-warnings') : null;
        return { checks: [{
          name: '清单没写错的插件详情里不出现 .plugins-warnings',
          pass: !!detail && idCell === ${JSON.stringify(pluginId)} && !!warn && warn.length === 0,
          detail: 'id=' + (idCell || '无') + ' · .plugins-warnings=' + (warn ? warn.length + ' 个' : '没有详情卡'),
        }] };
      })()`, 15000);
      const check = snapshot.checks[0];
      add(check?.name ?? '清单没写错的插件详情里不出现 .plugins-warnings',
        !!check?.pass, check?.detail ?? '没有详情卡');
      return checks;
    },
  },
  {
    // 独立插件页（/plugins）：清单 → 详情 → 配置 → 权限审计 → 预览浮层。
    // 交互全部用幂等 flags（window.__e2ePluginsPage）：pollChecks 每 250ms 重跑一次表达式，
    // 只在「前置状态成立」时点下一步，原生 <details> 只在关闭时点 summary，避免把面板点回去。
    key: 'plugins-page',
    path: '/plugins',
    title: '插件页 · 清单与权限审计',
    timeout: 25000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail === undefined ? '' : detail });
      const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
      const blockByTitle = (root, needle) => [...root.querySelectorAll('.plugins-block')]
        .find(block => clean(block.querySelector('h3')).includes(needle));
      const memory = (window.__e2ePluginsPage = window.__e2ePluginsPage || {});

      // ① 骨架 / 标题 / hero 统计行。真实实现里页头是 .page-intro + .hero-kicker（没有 .plugins-hero 类）。
      const shell = document.querySelector('.plugins-page .page-inner');
      const intro = document.querySelector('.plugins-page .page-intro');
      const kicker = intro ? intro.querySelector('.hero-kicker') : null;
      const heading = intro ? intro.querySelector('h1') : null;
      const stats = intro ? [...intro.querySelectorAll('p')].find(node => clean(node).includes('个插件')) : null;
      add('插件页骨架存在（.plugins-page .page-inner + .page-intro 页头）', !!shell && !!intro,
        (shell ? '有 .page-inner' : '没有 .page-inner') + ' · ' + (intro ? '有 .page-intro' : '没有 .page-intro'));
      add('页头 hero 区带「插件」标签（.hero-kicker）', !!kicker && clean(kicker).includes('插件'), clean(kicker));
      add('标题含「插件」', !!heading && clean(heading).includes('插件'), clean(heading));
      add('hero 统计行含「个插件」', !!stats, clean(stats));

      // ② 左栏清单。
      const rail = document.querySelector('.plugins-rail');
      const items = rail ? [...rail.querySelectorAll('button.plugins-item')] : [];
      const names = items.map(clean);
      add('左栏 .plugins-rail 列出插件且条数 ≥ 2', !!rail && items.length >= 2, items.length + ' 条：' + names.join(' / '));
      add('左栏含播种插件 hello 与 e2edemo',
        names.some(name => name.includes('Hello 插件')) && names.some(name => name.includes('E2E Demo')),
        names.join(' / '));

      // ③ 点 hello 条目 → 右栏详情的工具小节。
      const itemByName = needle => items.find(node => clean(node.querySelector('b')).includes(needle));
      const helloItem = itemByName('Hello 插件');
      if (helloItem && memory.helloClick === undefined) { helloItem.click(); memory.helloClick = true; }
      const helloDetail = [...document.querySelectorAll('.plugins-detail')]
        .find(node => (node.getAttribute('aria-label') || '').includes('Hello 插件'));
      const helloToolBlock = helloDetail ? blockByTitle(helloDetail, '工具') : null;
      const helloTools = helloToolBlock ? [...helloToolBlock.querySelectorAll('ul.plugins-tools li code')].map(clean) : [];
      // 下一步会切到 e2edemo，hello 的详情 DOM 随即消失；证据必须记进幂等记忆再断言，
      // 否则最后一个失败快照会把这段历史断言判红（pollChecks 超时返回的是最后一轮）。
      if (helloToolBlock && helloTools.length > 0) {
        memory.helloHead = clean(helloToolBlock.querySelector('h3'));
        memory.helloTools = helloTools;
      }
      add('选中 hello 后右栏出现「工具」小节标题', !!memory.helloHead,
        memory.helloHead || '没有工具 .plugins-block');
      add('hello 详情列出工具 hello_greet', (memory.helloTools || []).includes('hello_greet'),
        (memory.helloTools || []).join(' / ') || '没有 ul.plugins-tools li code');
      if (memory.helloTools) memory.helloSeen = true;

      // ④ 切到 e2edemo（3 个配置字段）→ 配置小节展开后 ≥3 个字段。
      const demoItem = itemByName('E2E Demo');
      if (memory.helloSeen && demoItem && !memory.demoClick) { demoItem.click(); memory.demoClick = true; }
      const demoDetail = [...document.querySelectorAll('.plugins-detail')]
        .find(node => (node.getAttribute('aria-label') || '').includes('E2E Demo'));
      const configBlock = demoDetail ? blockByTitle(demoDetail, '配置与历史版本') : null;
      add('配置小节「配置与历史版本」存在', !!configBlock,
        configBlock ? clean(configBlock.querySelector('h3')) : '没有配置 .plugins-block');
      const disclosure = configBlock ? configBlock.querySelector('details.settings-plugin-config') : null;
      // 原生 <details> 只有点 summary 才会展开；已展开就不再点，避免来回切换。
      if (disclosure && !disclosure.open) (disclosure.querySelector('summary') || disclosure).click();
      const fields = configBlock ? [...configBlock.querySelectorAll('.plugin-config-field')] : [];
      add('点开 summary 后配置表单字段 ≥ 3', fields.length >= 3, fields.length + ' 个 .plugin-config-field');

      // ⑤ 权限审计：hello（kv+log）不该出现网络徽标；netprobe（http+time）必须出现且带危险色。
      const audit = document.querySelector('section.permission-audit');
      const rows = audit
        ? [...audit.querySelectorAll('.permission-row')].filter(row => row.querySelector('.permission-plugin'))
        : [];
      const rowOf = id => rows.find(row => clean(row.querySelector('.permission-plugin code')) === id);
      const helloRow = rowOf('hello');
      const helloCells = helloRow ? [...helloRow.querySelectorAll('.permission-cell')] : [];
      const helloCell = label => helloCells.find(cell => clean(cell).includes(label));
      add('权限审计 hello 行出现「写日志」', !!helloRow && !!helloCell('写日志'),
        helloRow ? helloCells.map(clean).join(' | ') : '没有 hello 行');
      add('权限审计 hello 行出现「可写本地键值」且带 is-write',
        !!helloCell('可写本地键值') && helloCell('可写本地键值').classList.contains('is-write'),
        helloCell('可写本地键值') ? helloCell('可写本地键值').className : '没有该格');
      add('权限审计 hello 行不出现「可访问网络」红色徽标',
        !!helloRow && !helloCell('可访问网络') && !helloRow.querySelector('.permission-cell.is-network'),
        helloRow ? '网络格：' + (helloCell('可访问网络') ? '有' : '无') : '没有 hello 行');
      const pills = audit ? [...audit.querySelectorAll('.permission-pill')].map(clean) : [];
      add('权限汇总 pill 文本合理（申请网络权限 / 可写本地键值）',
        pills.length >= 3 && pills.some(text => text.includes('申请网络权限')) && pills.some(text => text.includes('可写本地键值')),
        pills.join(' | '));
      const netRow = rowOf('netprobe');
      const netCells = netRow ? [...netRow.querySelectorAll('.permission-cell')] : [];
      const netCell = netCells.find(cell => clean(cell).includes('可访问网络'));
      add('权限审计 netprobe 行出现「可访问网络」', !!netCell,
        netRow ? netCells.map(clean).join(' | ') : '没有 netprobe 行');
      add('netprobe 网络徽标带危险色（.permission-cell.is-network）',
        !!netCell && netCell.classList.contains('is-network'), netCell ? netCell.className : '没有该格');

      // ⑥ 预览：浮层 iframe 的 sandbox / src / 桥状态。
      const previewButton = demoDetail
        ? [...demoDetail.querySelectorAll('.plugins-pages button')]
          .find(node => (node.getAttribute('aria-label') || '').includes('overview'))
        : null;
      // 只点一次：浮层出现后就不再点（按钮本身不是开关，但重复点会重建 iframe）。
      if (previewButton && !document.querySelector('.plugin-page-backdrop')) previewButton.click();
      const backdrop = document.querySelector('.plugin-page-backdrop');
      const frame = document.querySelector('.plugin-page-frame');
      const bridge = document.querySelector('.plugin-page-bridge');
      add('点「预览」后出现 .plugin-page-backdrop 浮层', !!backdrop,
        backdrop ? 'role=' + (backdrop.getAttribute('role') || '') : '没有浮层');
      add('浮层 iframe 带 sandbox === "allow-scripts"',
        !!frame && frame.getAttribute('sandbox') === 'allow-scripts', frame ? frame.getAttribute('sandbox') : '没有 iframe');
      add('浮层 iframe 指向 e2edemo/overview',
        !!frame && (frame.getAttribute('src') || '').includes('/api/plugins/e2edemo/pages/overview'),
        frame ? frame.getAttribute('src') : '没有 iframe');
      add('浮层头部 [data-bridge=ready]（页面真的 postMessage 取到了数据）',
        !!bridge && bridge.getAttribute('data-bridge') === 'ready',
        bridge ? 'data-bridge=' + bridge.getAttribute('data-bridge') : '没有 .plugin-page-bridge');

      // ⑧ 前半：首屏侧栏高亮。
      const current = [...document.querySelectorAll('a[aria-current="page"]')].map(clean).filter(text => text.includes('插件'));
      add('侧栏「插件」入口 aria-current=page', current.length === 1 && current[0] === '插件',
        current.join(' / ') || '没有 aria-current 的插件入口');

      // ⑨ 导出报告：按钮在详情头右上角，选中插件时必须可用（下载行为留给 after 钩子验证）。
      const reportButton = demoDetail ? [...demoDetail.querySelectorAll('.plugins-detail-actions button')]
        .find(node => ((node.textContent) || '').includes('导出报告')) : null;
      add('详情区有「导出报告」按钮且可用', !!reportButton && !reportButton.disabled,
        reportButton ? (reportButton.disabled ? '按钮 disabled' : '可点') : '没找到按钮');

      // ⑩ 全部报告：按钮在 hero 的工具栏里，和「导出状态」同一行（下载行为留给 after 钩子验证）。
      const allButton = [...document.querySelectorAll('.plugins-intro-actions button')]
        .find(node => ((node.textContent) || '').includes('导出全部'));
      add('hero 区有「导出全部」按钮且可用', !!allButton && !allButton.disabled,
        allButton ? (allButton.disabled ? '按钮 disabled' : '可点') : '没找到按钮');
      return { checks };
    })()`,
    // ⑧ 后半 + 夹具收尾：
    //   · hello 是这一组临时播种的（安装时间晚于 e2edemo，设置页首张卡仍是 E2E Demo），
    //     跑完必须卸载，否则设置页「示例页面」按钮的全局查找会可能点到 hello，市场组也会看到「重新安装」；
    //   · 然后整页跳到 /settings，点「插件」tab 的「打开插件页 →」指路链接，断言 pushState 后 pathname === '/plugins'。
    // 没有任何固定 sleep：每一步都轮询 DOM 状态，最多 25 秒。
    after: async ({ cdp, downloads, behaviorError }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });

      // 导出报告是浏览器级下载：DOM 只留一句「已导出报告」，真正的证据是建议文件名。
      // 必须放在卸载 hello / 跳设置页之前——那两步会把详情卡换掉。
      const mark = downloads.length;
      const reportDeadline = Date.now() + 8000;
      let reportClicked = false;
      let reportDownload;
      while (Date.now() < reportDeadline) {
        if (!reportClicked) {
          try { reportClicked = (await clickButtonContaining(cdp, '导出报告')) === true; } catch { /* 下一轮再试 */ }
        }
        reportDownload = downloads.slice(mark)
          .find(item => /^lumen-plugin-.+\.md$/.test(item.suggestedFilename ?? ''));
        if (reportDownload) break;
        await sleep(120);
      }
      const reportNotice = !!reportDownload
        && await evaluate(cdp, "(document.body.innerText || '').includes('已导出报告')");
      add('点「导出报告」触发浏览器下载（lumen-plugin-*.md）', !!reportDownload,
        reportDownload
          ? `${reportDownload.suggestedFilename}${reportNotice ? ' · 页面提示「已导出报告」' : ''}`
          : (behaviorError || (reportClicked ? '8 秒内没有 Browser.downloadWillBegin' : '没有可点的「导出报告」按钮')));

      // 全部报告：hero 区的「导出全部」按钮，文件名 lumen-plugins-all-YYYY-MM-DD.md。
      const allMark = downloads.length;
      const allDeadline = Date.now() + 8000;
      let allClicked = false;
      let allDownload;
      while (Date.now() < allDeadline) {
        if (!allClicked) {
          try { allClicked = (await clickButtonContaining(cdp, '导出全部')) === true; } catch { /* 下一轮再试 */ }
        }
        allDownload = downloads.slice(allMark)
          .find(item => /^lumen-plugins-all-.+\.md$/.test(item.suggestedFilename ?? ''));
        if (allDownload) break;
        await sleep(120);
      }
      const allNotice = !!allDownload
        && await evaluate(cdp, "(document.body.innerText || '').includes('已导出全部报告')");
      add('点「导出全部」触发浏览器下载（lumen-plugins-all-*.md）', !!allDownload,
        allDownload
          ? `${allDownload.suggestedFilename}${allNotice ? ' · 页面提示「已导出全部报告」' : ''}`
          : (behaviorError || (allClicked ? '8 秒内没有 Browser.downloadWillBegin' : '没有可点的「导出全部」按钮')));

      let removed = false;
      let removeDetail = '';
      for (let attempt = 0; attempt < 24 && !removed; attempt += 1) {
        try {
          const result = await evaluate(cdp, `(async () => {
            const response = await fetch('/api/plugins/hello', { method: 'DELETE' });
            return { ok: response.ok || response.status === 404, status: response.status };
          })()`);
          removed = !!result?.ok;
          removeDetail = result ? 'HTTP ' + result.status : '没有返回';
        } catch (error) { removeDetail = error.message; }
        if (!removed) await sleep(250);
      }
      add('夹具收尾：临时 hello 插件已从本机卸载', removed, removeDetail);

      let sawSettings = false;
      let back = false;
      let state = { path: '', tab: false, link: false };
      const deadline = Date.now() + 25000;
      while (Date.now() < deadline && !back) {
        try {
          state = await evaluate(cdp, `(() => {
            const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
            if (location.pathname !== '/settings') {
              location.assign('/settings');
              return { path: location.pathname, tab: false, link: false };
            }
            const tab = [...document.querySelectorAll('[role=tab]')].find(node => clean(node) === '插件');
            if (tab && !tab.classList.contains('selected')) tab.click();
            const link = [...document.querySelectorAll('a[href="/plugins"]')]
              .find(node => clean(node).includes('打开插件页'));
            if (link) link.click();
            return { path: location.pathname, tab: !!tab, link: !!link };
          })()`);
        } catch (error) {
          // 整页导航途中旧执行上下文会被销毁：记下原因继续轮询，不当作断言失败。
          state = { path: state.path, tab: state.tab, link: false };
          await sleep(250);
          continue;
        }
        if (state.path === '/settings') sawSettings = true;
        if (sawSettings && state.path === '/plugins') {
          try { back = (await evaluate(cdp, `!!document.querySelector('.plugins-page .plugins-rail')`)) === true; }
          catch { back = false; }
        }
        if (!back) await sleep(250);
      }
      add('设置页「插件」tab 的指路链接把路径切到 /plugins',
        sawSettings && state.path === '/plugins',
        '看到设置页：' + (sawSettings ? '是' : '否') + ' · 当前路径：' + (state.path || '未知')
        + ' · tab：' + (state.tab ? '有' : '无') + ' · 链接：' + (state.link ? '有' : '无'));

      const sidebar = await evaluate(cdp, `(() => {
        const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
        const current = [...document.querySelectorAll('a[aria-current="page"]')].map(clean).filter(text => text.includes('插件'));
        return { count: current.length, text: current.join(' / ') };
      })()`).catch(error => ({ count: 0, text: error.message }));
      add('回跳后侧栏 aria-current=page 仍指向「插件」',
        sidebar.count === 1 && sidebar.text === '插件', sidebar.text || '没有 aria-current 的插件入口');

      let railNames = [];
      const railDeadline = Date.now() + 10000;
      while (Date.now() < railDeadline) {
        try {
          railNames = await evaluate(cdp, `(() => [...document.querySelectorAll('.plugins-rail button.plugins-item')]
            .map(node => ((node.textContent || '').replace(/\\s+/g, ' ').trim())))()`);
        } catch { railNames = []; }
        if (railNames.length >= 2) break;
        await sleep(250);
      }
      add('卸载 hello 后重进 /plugins，左栏不再列出 Hello 插件',
        railNames.length >= 2 && !railNames.some(name => name.includes('Hello 插件')),
        railNames.join(' / ') || '左栏为空');
      return checks;
    },
  },
  {
    // 依赖关系图（/plugins 页底部的 section.plugins-card.plugins-graph）。播种里放了：
    //   · graphweb → graphbase（无环链）：布局把「被依赖的」放左边（layer = 依赖深度），
    //     所以 graphbase 的 x 一定小于 graphweb 的 x；
    //   · cycle_a ↔ cycle_b：环成员统一塞最右一列，节点文字、边、右侧文案全用危险色；
    //   · graphmissing → nosuch >=1.0.0：卡片底部出现「缺依赖」行。
    // 节点是 <g class="plugins-graph-node[ is-cycle][ is-active]" data-node="…" role="button">，
    // 点它等于选中左栏那个插件（onSelect → setSelectedId），所以 .plugins-item 会带上 is-active。
    key: 'plugins-graph',
    path: '/plugins',
    title: '插件页 · 依赖关系图',
    timeout: 25000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail === undefined ? '' : detail });
      const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
      const memory = (window.__e2eGraphPage = window.__e2eGraphPage || {});
      // 危险色探针：把 --danger 落到真实元素上读计算值。
      // 直接读自定义属性拿到的是 light-dark(#a33c4b, #f19ca3) 原文，没法跟元素的计算色比对。
      const dangerColor = (() => {
        const probe = document.createElement('span');
        probe.style.cssText = 'position:absolute;left:-9999px;top:0;color:var(--danger)';
        document.body.appendChild(probe);
        const value = getComputedStyle(probe).color;
        probe.remove();
        return value;
      })();

      // —— ① 卡片本体。
      const card = document.querySelector('section.plugins-card.plugins-graph');
      const heading = card ? card.querySelector('h2') : null;
      add('插件页出现「依赖关系」卡片（.plugins-card.plugins-graph）',
        !!card && clean(heading).includes('依赖关系'),
        card ? 'h2：' + clean(heading) : '没有 .plugins-graph');

      // —— ② SVG 节点：播种的四个插件都要在图里。
      const svg = card ? card.querySelector('svg[aria-label="插件依赖图"]') : null;
      const nodes = svg ? [...svg.querySelectorAll('g.plugins-graph-node')] : [];
      const ids = nodes.map(node => node.getAttribute('data-node') || '');
      const nodeOf = id => nodes.find(node => node.getAttribute('data-node') === id);
      add('依赖图 SVG 有 ≥3 个节点，且含 graphbase / graphweb / cycle_a / cycle_b',
        !!svg && nodes.length >= 3 && ['graphbase', 'graphweb', 'cycle_a', 'cycle_b'].every(id => ids.includes(id)),
        svg ? nodes.length + ' 个节点：' + ids.join(' / ') : '没有 svg[aria-label="插件依赖图"]');

      // —— ③ 环的视觉：节点带 is-cycle、文字用 --danger、边也标 is-cycle 并挂危险箭头。
      const cycleNodes = nodes.filter(node => node.classList.contains('is-cycle'));
      const cycleEdges = svg ? [...svg.querySelectorAll('path.plugins-graph-edge.is-cycle')] : [];
      const fillOf = id => {
        const node = nodeOf(id);
        const text = node ? node.querySelector('text') : null;
        return text ? getComputedStyle(text).fill : '';
      };
      add('环上节点标危险色（cycle_a / cycle_b 带 .plugins-graph-node.is-cycle，文字 fill 等于 --danger）',
        ['cycle_a', 'cycle_b'].every(id => !!nodeOf(id) && nodeOf(id).classList.contains('is-cycle')
          && fillOf(id) === dangerColor) && cycleEdges.length >= 2,
        '环节点：' + cycleNodes.map(node => node.getAttribute('data-node') || '?').join(' / ')
          + ' · 环边 ' + cycleEdges.length + ' 条 · fill=' + (fillOf('cycle_a') || '空')
          + ' · --danger=' + dangerColor
          + (cycleEdges[0] ? ' · marker-end=' + cycleEdges[0].getAttribute('marker-end') : ''));

      // —— ④ 无环链的方向：被依赖的 graphbase 在 graphweb 左侧。
      const baseBox = nodeOf('graphbase') ? nodeOf('graphbase').getBoundingClientRect() : null;
      const webBox = nodeOf('graphweb') ? nodeOf('graphweb').getBoundingClientRect() : null;
      add('无环链按依赖方向排列：graphbase 在 graphweb 左侧（getBoundingClientRect().x）',
        !!baseBox && !!webBox && baseBox.x < webBox.x,
        baseBox && webBox
          ? 'graphbase.x=' + Math.round(baseBox.x) + ' · graphweb.x=' + Math.round(webBox.x)
            + '（相差 ' + Math.round(webBox.x - baseBox.x) + 'px）'
          : '缺少 graphbase / graphweb 节点');

      // —— ⑤ 右侧说明栏里的环文案。
      const cycles = card ? [...card.querySelectorAll('.plugins-graph-cycles li')].map(clean) : [];
      add('右侧文案含「检测到依赖环：cycle_a → cycle_b → cycle_a」',
        cycles.some(text => text.includes('检测到依赖环') && text.includes('cycle_a → cycle_b → cycle_a')),
        cycles.join(' | ') || '没有 .plugins-graph-cycles li');

      // —— ⑥ 缺依赖行：graphmissing 依赖本机没有的 nosuch。
      const missing = card ? card.querySelector('.plugins-graph-missing') : null;
      const eyebrow = missing ? missing.querySelector('.plugins-graph-eyebrow') : null;
      const missingItems = missing ? [...missing.querySelectorAll('li')].map(clean) : [];
      add('卡片底部「缺依赖」行列出 graphmissing → nosuch >=1.0.0',
        !!missing && clean(eyebrow).includes('缺依赖')
          && missingItems.some(text => text.includes('graphmissing') && text.includes('nosuch >=1.0.0')),
        missing ? '「' + clean(eyebrow) + '」：' + missingItems.join(' | ') : '没有 .plugins-graph-missing');

      // —— ⑦ 点环上节点 → 左栏选中同一个插件。
      // SVG 元素没有 .click()，派发冒泡的 MouseEvent 走 React 的事件委托。
      const pick = nodeOf('cycle_a');
      if (pick && !memory.clicked) {
        memory.clicked = true;
        pick.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, view: window }));
      }
      const active = document.querySelector('.plugins-rail button.plugins-item.is-active');
      const activeName = active ? clean(active.querySelector('b')) : '';
      if (activeName.includes('Cycle A')) memory.activeSeen = activeName;
      add('点环上节点 cycle_a 后左栏对应插件被选中（.plugins-item.is-active）',
        !!memory.activeSeen || activeName.includes('Cycle A'),
        '选中的是：' + (memory.activeSeen || activeName || '没有 .plugins-item.is-active'));

      // —— ⑧ 导出 SVG：按钮在卡片头，图有节点时必须可用（没有节点时禁用才是对的）。
      const exportButton = card ? [...card.querySelectorAll('header button')]
        .find(node => ((node.textContent) || '').includes('导出 SVG')) : null;
      add('依赖图卡片头有「导出 SVG」按钮且可用', !!exportButton && !exportButton.disabled,
        exportButton ? (exportButton.disabled ? '按钮 disabled' : '可点') : '没找到按钮');
      return { checks };
    })()`,
    // 导出是浏览器级行为：DOM 里只有一句「已导出 SVG」的提示，真正的证据是下载事件的建议文件名。
    after: async ({ cdp, downloads, behaviorError }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const mark = downloads.length;
      const deadline = Date.now() + 8000;
      let download;
      let clicked = false;
      while (Date.now() < deadline) {
        if (!clicked) {
          try { clicked = (await clickButtonContaining(cdp, '导出 SVG')) === true; } catch { /* 下一轮再试 */ }
        }
        download = downloads.slice(mark).find(item => /^lumen-plugin-deps-.+\.svg$/.test(item.suggestedFilename ?? ''));
        if (download) break;
        await sleep(120);
      }
      const notice = !!download && await evaluate(cdp, "(document.body.innerText || '').includes('已导出 SVG')");
      add('点「导出 SVG」触发浏览器下载（lumen-plugin-deps-*.svg）', !!download,
        download
          ? `${download.suggestedFilename}${notice ? ' · 页面提示「已导出 SVG」' : ''}`
          : (behaviorError || (clicked ? '8 秒内没有 Browser.downloadWillBegin' : '没有可点的「导出 SVG」按钮')));
      return checks;
    },
  },
  {
    key: 'settings-plugins',
    path: '/settings',
    title: '设置页 · 插件',
    expression: `(() => {
      const text = () => document.body.innerText.replace(/\\s+/g, ' ');
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const tab = [...document.querySelectorAll('[role=tab]')].find(node => (node.textContent || '').trim() === '插件');
      add('设置页有「插件」选项卡', !!tab);
      if (tab && !tab.classList.contains('selected')) tab.click();
      add('插件列表含 E2E Demo', text().includes('E2E Demo'), '');
      // 设置页每张插件卡都有自己的「插件详情 / 插件配置」<details>（播种后列表里有十来个插件），
      // 全局取第一个 details 会撞上别的插件的空配置块，所以所有断言都收敛到 E2E Demo 这张卡里。
      const demoCard = [...document.querySelectorAll('article.plugin-row.settings-plugin')]
        .find(node => (((node.querySelector('strong') || {}).textContent) || '').includes('E2E Demo'));
      const root = demoCard || document;
      add('插件列表里有 E2E Demo 卡片（article.plugin-row.settings-plugin）', !!demoCard,
        demoCard ? '已找到卡片' : '没有 E2E Demo 卡片，退回全页查找');
      // 钩子区块在「插件详情」里：清单里声明了 [[hooks]] name = "tool.before"，
      // 列表端点把它压平成 hooks: ["tool.before"]，前端翻成「工具调用前」。
      const details = [...root.querySelectorAll('details')].find(node => (node.textContent || '').includes('插件详情'));
      if (details && !details.open) details.querySelector('summary')?.click();
      const hooks = root.querySelector('.plugin-hooks');
      add('插件详情出现「工具调用前」钩子徽标', !!hooks && (hooks.textContent || '').includes('工具调用前'),
        hooks ? hooks.textContent.trim() : '没有 .plugin-hooks 容器');
      add('插件详情有 .plugin-hooks 容器', !!hooks);
      const config = [...root.querySelectorAll('details')].find(node => (node.textContent || '').includes('插件配置'));
      // 原生 <details> 只有点 summary 才会展开，点容器本身什么都不发生。
      if (config && !config.open) config.querySelector('summary')?.click();
      const fields = root.querySelectorAll('.plugin-config-field');
      add('插件配置表单渲染 ≥ 3 项', fields.length >= 3, \`\${fields.length} 项\`);
      const secret = [...root.querySelectorAll('.plugin-config-field input[type=password]')];
      add('密钥字段用 password 且不回显', secret.length === 1 && secret[0].value === '',
        \`\${secret.length} 个 password\`);
      const pageButton = [...root.querySelectorAll('button')].find(node => (node.textContent || '').includes('示例页面'));
      add('插件工具栏出现「示例页面」', !!pageButton);
      if (pageButton && !document.querySelector('.plugin-page-frame')) pageButton.click();
      const frame = document.querySelector('.plugin-page-frame');
      add('iframe 打开且指向插件页面', !!frame && (frame.getAttribute('src') || '').includes('/pages/overview'),
        frame ? frame.getAttribute('src') : '没有 iframe');
      add('iframe 带 sandbox=allow-scripts（无 same-origin）', !!frame && frame.getAttribute('sandbox') === 'allow-scripts',
        frame ? frame.getAttribute('sandbox') : '');
      const bridge = document.querySelector('.plugin-page-bridge');
      add('宿主侧能看到桥已连通', !!bridge && bridge.getAttribute('data-bridge') === 'ready',
        bridge ? bridge.textContent : '没有桥状态');
      return { checks };
    })()`,
    // 导出 / 导入是浏览器级行为（下载、文件选择器），DOM 里看不到，只能走 CDP 事件：
    //   · 导出状态 → Browser.downloadWillBegin（deny 行为，不落盘），建议文件名 lumen-plugins-日期.json
    //   · 导入状态 → Page.fileChooserOpened（先拦截对话框，再点按钮）
    // 两次点击都先读 DOM 判按钮可用（action.busy 时按钮是 disabled），点不到就下一轮重试。
    after: async ({ cdp, downloads, behaviorError }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });

      const mark = downloads.length;
      const deadline = Date.now() + 8000;
      let download;
      let exportClicked = false;
      while (Date.now() < deadline) {
        if (!exportClicked) {
          try { exportClicked = (await clickButtonContaining(cdp, '导出状态')) === true; } catch { /* 下一轮再试 */ }
        }
        download = downloads.slice(mark)
          .find(item => /^lumen-plugins-.+\.json$/.test(item.suggestedFilename ?? ''));
        if (download) break;
        await sleep(120);
      }
      const exportNotice = !!download
        && await evaluate(cdp, "(document.body.innerText || '').includes('已导出')");
      add('点「导出状态」触发浏览器下载（lumen-plugins-*.json）', !!download,
        download
          ? `${download.suggestedFilename}${exportNotice ? ' · 页面提示「已导出」' : ''}`
          : (behaviorError || (exportClicked ? '8 秒内没有 Browser.downloadWillBegin' : '没有可点的「导出状态」按钮')));

      const choosers = [];
      cdp.on('Page.fileChooserOpened', params => choosers.push(params));
      let interceptError = '';
      try { await cdp.send('Page.setInterceptFileChooserDialog', { enabled: true }); }
      catch (error) { interceptError = error.message; }
      const input = await evaluate(cdp, `(() => {
        const field = document.querySelector('input[type=file]');
        return field ? { accept: field.getAttribute('accept') || '', hidden: field.hidden === true } : null;
      })()`);
      const chooserDeadline = Date.now() + 8000;
      let importClicked = false;
      while (Date.now() < chooserDeadline && !choosers.length) {
        if (!importClicked) {
          try { importClicked = (await clickButtonContaining(cdp, '导入状态')) === true; } catch { /* 下一轮再试 */ }
        }
        await sleep(120);
      }
      try { await cdp.send('Page.setInterceptFileChooserDialog', { enabled: false }); }
      catch { /* 关拦截失败不影响结论 */ }
      add('点「导入状态」打开文件选择器（DOM 里有 input[type=file]）',
        !!input && /json/.test(input.accept) && choosers.length > 0,
        choosers.length
          ? `fileChooserOpened mode=${choosers[0].mode} · accept="${input?.accept ?? ''}"${input?.hidden ? ' · hidden，由按钮触发' : ''}`
          : (interceptError || (input ? `文件选择器没打开（input accept="${input.accept}"）` : 'DOM 里没有 input[type=file]')));
      return checks;
    },
  },
  {
    // 插件页面桥：宿主 iframe 是 sandbox="allow-scripts" 的不透明源，宿主 JS 读不到它的 document，
    // 所以主世界只负责开抽屉 + 宿主侧断言；页面内部（#e2e-sessions / #e2e-stats / #e2e-error）
    // 由 after 里的 Page.getFrameTree + Page.createIsolatedWorld 拿子帧上下文再断言。
    key: 'plugin-page-bridge',
    path: '/settings',
    title: '设置页 · 插件页面桥',
    timeout: 20000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const tab = [...document.querySelectorAll('[role=tab]')].find(node => (node.textContent || '').trim() === '插件');
      add('设置页有「插件」选项卡', !!tab);
      if (tab && !tab.classList.contains('selected')) tab.click();
      const memory = window.__e2eBridge || (window.__e2eBridge = { clicked: 0 });
      const frame = () => document.querySelector('.plugin-page-frame');
      const pageButton = [...document.querySelectorAll('button')].find(node => (node.textContent || '').includes('示例页面'));
      add('插件卡片出现「示例页面」按钮', !!pageButton);
      // 抽屉是异步挂载的：没开就点一次；1.5 秒还没开再补点一次，避免一次点击落空后干等。
      if (pageButton && !frame() && Date.now() - memory.clicked > 1500) {
        memory.clicked = Date.now();
        pageButton.click();
      }
      const open = frame();
      add('插件页抽屉打开 iframe', !!open, open ? '' : '还没有 .plugin-page-frame');
      add('iframe 的 sandbox 是 allow-scripts（无 same-origin）',
        !!open && open.getAttribute('sandbox') === 'allow-scripts',
        open ? open.getAttribute('sandbox') : '');
      const bridge = document.querySelector('.plugin-page-bridge');
      add('宿主桥已收到过 lumen:request（data-bridge=ready）',
        !!bridge && bridge.getAttribute('data-bridge') === 'ready',
        bridge ? bridge.textContent : '没有桥状态');
      // 反向断言：密钥只应存在宿主后端，宿主 UI（含插件配置表单）不能把它渲染进正文。
      const leaked = (document.body.innerText || '').includes('sk-e2e-secret');
      add('宿主页面正文不含密钥明文 sk-e2e-secret', !leaked,
        leaked ? 'innerText 里出现了密钥字面量' : '');
      return { checks };
    })()`,
    after: async ({ cdp }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      try {
        const { frame, contextId } = await attachPluginFrame(cdp, '/api/plugins/e2edemo/pages/overview');
        add('CDP 帧树找到插件页子帧', true, frame.id + ' · ' + frame.url);
        add('在子帧里开到隔离世界', Number.isInteger(contextId), 'contextId=' + contextId);
        const snapshot = await pollChecks(cdp, `(() => {
          const checks = [];
          const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
          const text = node => (node?.textContent || '').replace(/\\s+/g, ' ').trim();
          const error = document.querySelector('#e2e-error');
          add('子帧里没有 #e2e-error（self / sessions / stats 三个请求都成功）', !error, error ? text(error) : '');
          const items = [...document.querySelectorAll('#e2e-sessions li')];
          const titles = items.map(item => text(item));
          add('会话列表至少 1 条', items.length >= 1, items.length + ' 条');
          add('每条会话项都有 data-id', items.length > 0 && items.every(item => (item.dataset.id || '').length > 0),
            items.map(item => item.dataset.id || '(空)').join(' / ') || '没有会话项');
          add('会话项文本非空且含播种会话标题 e2e', titles.some(title => title.includes('e2e')),
            titles.join(' / ') || '没有会话项');
          const stats = document.querySelector('#e2e-stats');
          const requests = stats?.dataset.requests ?? '';
          const hit = stats?.dataset.cacheHit ?? '';
          add('#e2e-stats 的 data-requests 是数字且 ≥ 1', /^\\d+$/.test(requests) && Number(requests) >= 1,
            requests || '缺失');
          add('#e2e-stats 的 data-cache-hit 是数字', /^\\d+(\\.\\d+)?$/.test(hit), hit || '缺失');
          add('统计文本是「请求 N 次 · 命中率 P%」', /请求 \\d+ 次 · 命中率 \\d+(\\.\\d+)?%/.test(text(stats)),
            text(stats) || '缺失');
          // —— 安全边界探针（#e2e-probe 由页面脚本一次写完，属性名见 e2e-web.sh 的 data-probe-*）
          const probe = document.querySelector('#e2e-probe');
          const attr = name => (probe ? (probe.getAttribute(name) ?? '') : '');
          const show = name => name + '=' + (attr('data-probe-' + name) || '缺失');
          add('#e2e-probe 三个探针都写完', attr('data-probe-done') === 'true',
            probe ? text(probe) : '没有 #e2e-probe');
          add('白名单外 key「secrets」被拒：probe-unsupported-ok=false',
            attr('data-probe-unsupported-ok') === 'false', show('unsupported-ok'));
          add('拒绝文案含「不支持的 key」',
            attr('data-probe-unsupported-error').includes('不支持的 key'),
            show('unsupported-error'));
          add('config 合法请求回 ok:true（probe-config-ok=true）',
            attr('data-probe-config-ok') === 'true', show('config-ok'));
          add('config 回包里没有密钥明文（probe-config-has-secret=false）',
            attr('data-probe-config-has-secret') === 'false', show('config-has-secret'));
          add('api_key 项带 hasValue 标志（probe-config-has-value-flag=true）',
            attr('data-probe-config-has-value-flag') === 'true', show('config-has-value-flag'));
          add('self 合法对照回 ok:true（probe-self-ok=true）',
            attr('data-probe-self-ok') === 'true', show('self-ok'));
          return { checks };
        })()`, 15000, contextId);
        checks.push(...(snapshot.checks ?? []));
        if (!snapshot.checks?.length) checks.push({ name: '子帧 DOM 断言', pass: false, detail: '隔离世界没有返回 checks' });
      } catch (error) {
        add('跨 iframe DOM 断言', false, error.message);
      }
      return checks;
    },
  },
  {
    key: 'settings-market',
    path: '/settings',
    // 仓库路径走 URL query 传给页面（settings?marketRepo=…），表达式里从 location.search 取；
    // 面板本身把地址存 localStorage，所以这里用原生 setter + input 事件写进受控输入框，
    // 等价于人手敲进去，之后「读取索引」才会用上这个值。
    url: `/settings?marketRepo=${encodeURIComponent(marketRepo)}`,
    title: '设置页 · 插件市场',
    // 这一页要连走「填地址 → 读索引 → 装 hello → 卸 hello（市场条目的卸载按钮）→ 自动回安装态」的完整回路。
    // 「安装成功」这类瞬时状态会被下一步动作清掉（重新读索引会把 role=status 清空、按钮变回「安装」），
    // 所以把观测到的事实记在 window 上、断言只增不减；每个动作也用 flags 保证只发生一次，
    // 重复求值（pollChecks 每 250ms 跑一遍）不会重复点。
    timeout: 20000,
    expression: `(() => {
      const repo = (new URLSearchParams(location.search).get('marketRepo') || '').trim();
      const text = () => document.body.innerText.replace(/\\s+/g, ' ').trim();
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const memory = window.__e2eMarket || (window.__e2eMarket = { installSeen: '', flags: {} });
      const flags = memory.flags;
      const tab = [...document.querySelectorAll('[role=tab]')].find(node => (node.textContent || '').trim() === '插件');
      add('设置页有「插件」选项卡', !!tab);
      if (tab && !tab.classList.contains('selected')) tab.click();
      const panel = document.querySelector('.plugin-market');
      add('插件市场面板渲染（含「插件市场」字样）', !!panel && text().includes('插件市场'),
        panel ? '' : '没有 .plugin-market');
      // 0.41 起市场面板是「仓库选择器 + 收藏」：地址从 ?marketRepo= 进来会作为「临时地址」自动读一次索引，
      // 不再有输入框，所以这里断言选择器回显 + 条目自己出现；万一没自动读，兜底点一次「读取索引」。
      const picker = panel && panel.querySelector('.plugin-market-repo-current');
      const pickerText = picker ? (picker.textContent || '').replace(/\\s+/g, ' ').trim() : '';
      const repoName = repo.split('/').filter(Boolean).pop() || repo;
      add('仓库选择器回显执行器传入的地址（临时地址或收藏名）',
        !!picker && (pickerText.includes('临时地址') || pickerText.includes(repoName)),
        pickerText || '没有找到 .plugin-market-repo-current');
      const items = [...document.querySelectorAll('.plugin-market-list li')];
      const loadButton = panel && [...panel.querySelectorAll('button')].find(node => (node.textContent || '').includes('读取索引'));
      if (!items.length && loadButton && !loadButton.disabled && !flags.reloadClicked) {
        flags.reloadClicked = true;
        loadButton.click();
      }
      const names = items.map(node => (node.querySelector('strong')?.textContent || '').trim());
      // 播种阶段往仓库里放了 7 个插件：hello / future / depdemo / kit / depbad / nope / webtool。
      add('「读取索引」后列出七条市场条目', items.length === 7, names.join(' / ') || '没有条目');
      const buttonOf = node => node && [...node.querySelectorAll('button')][0];
      const hello = items.find(node => /Hello/.test(node.querySelector('strong')?.textContent || ''));
      const future = items.find(node => /需要 Lumen ≥/.test(node.textContent || ''));
      add('hello 条目有可用按钮（安装 / 重新安装）', !!buttonOf(hello) && buttonOf(hello).disabled === false,
        buttonOf(hello) ? (buttonOf(hello).textContent || '').trim() : '没有 hello 条目');
      add('future 条目带「需要 Lumen ≥ 99.0.0」标记',
        !!future && (future.textContent || '').includes('需要 Lumen ≥ 99.0.0'),
        future ? (future.textContent || '').replace(/\\s+/g, ' ').trim() : '没有 future 条目');
      add('future 的安装按钮 disabled', !!buttonOf(future) && buttonOf(future).disabled === true,
        buttonOf(future) ? 'disabled=' + buttonOf(future).disabled : '没有 future 条目');
      const notice = panel && panel.querySelector('[role=status]');
      const installLabel = buttonOf(hello) ? (buttonOf(hello).textContent || '').trim() : '';
      if (((!!notice && (notice.textContent || '').includes('已安装')) || installLabel === '重新安装') && !memory.installSeen) {
        memory.installSeen = notice && (notice.textContent || '').includes('已安装')
          ? (notice.textContent || '').trim()
          : '市场按钮已变「重新安装」';
      }
      // 只在文案还是「安装」时点一次；装完按钮会变「重新安装」，不会重复单击。
      // 点过却没看到成功状态（例如后端报错）时，隔 2 秒允许重点一次。
      if (!memory.installSeen && flags.installClicked && panel && panel.querySelector('[role=alert]')
        && Date.now() - (flags.installTried || 0) > 2000) {
        flags.installClicked = false;
      }
      if (!memory.installSeen && !flags.installClicked && buttonOf(hello)
        && buttonOf(hello).disabled === false && installLabel === '安装') {
        flags.installClicked = true;
        flags.installTried = Date.now();
        buttonOf(hello).click();
      }
      add('安装 hello 后出现成功提示或按钮变「重新安装」', !!memory.installSeen,
        memory.installSeen || (notice ? (notice.textContent || '').trim() : (installLabel || '没有反馈')));

      // —— 卸载：市场条目已装时带「卸载」次按钮（插件卡片与市场共用同一个卸载 API），
      // 二次确认弹窗标题「卸载插件」，动作按钮文案是「确认」。确认后列表在前端就地过滤掉卡片。
      const row = [...document.querySelectorAll('article.plugin-row.settings-plugin')]
        .find(node => (node.querySelector('strong')?.textContent || '').includes('Hello 插件'));
      const removeButton = hello && [...hello.querySelectorAll('button')].find(node => (node.textContent || '').trim() === '卸载');
      if (memory.installSeen && removeButton && !flags.uninstallClicked) {
        flags.uninstallClicked = true; removeButton.click();
      }
      const dialog = [...document.querySelectorAll('[role=dialog]')]
        .find(node => (node.querySelector('h2')?.textContent || '').includes('卸载插件'));
      const confirm = dialog && [...dialog.querySelectorAll('button')]
        .find(node => (node.textContent || '').includes('确认'));
      if (flags.uninstallClicked && confirm && !flags.confirmClicked) {
        flags.confirmClicked = true;
        confirm.click();
      }
      if (flags.confirmClicked && !row) flags.gone = true;
      add('卸载 hello 后插件列表里的卡片消失', !!flags.gone,
        flags.gone ? '卡片已从列表移除'
          : dialog ? '二次确认弹窗还开着'
            : flags.confirmClicked ? '卡片还在列表里'
              : flags.uninstallClicked ? '还没看到「确认」按钮' : '尚未发起卸载');

      // —— 卸载成功后前端自己重读一次索引：条目应当自己回到「安装」态，不需要再点「读取索引」。
      const labelNow = buttonOf(hello) ? (buttonOf(hello).textContent || '').trim() : '';
      const reset = !!hello && labelNow === '安装' && !hello.classList.contains('is-installed')
        && !(hello.textContent || '').includes('已安装');
      if (flags.confirmClicked && reset) flags.resetSeen = true;
      add('卸载后市场 hello 条目自动回到「安装」态（不用再点读取索引）', !!flags.resetSeen,
        flags.resetSeen ? '已回到「安装」且没有「已安装」标记'
          : hello ? '当前按钮「' + (labelNow || '空') + '」' + (hello.classList.contains('is-installed') ? ' · 仍带 is-installed' : '')
            : '没有 hello 条目');
      return { checks };
    })()`,
  },
  {
    // 「有更新」这条只靠市场面板本身验：基础仓库（0.1.0）先装好，再切到版本抬了一档的复制仓库，
    // 按钮文案应当变成「升级到 x.y.z」，点完状态行写「已升级 0.1.0 → x.y.z」，最后从条目卸载回安装态。
    // 一连串瞬时状态同样记在 window 上、断言只增不减；每个动作只用 flags 触发一次。
    key: 'settings-market-upgrade',
    path: '/settings',
    url: `/settings?marketRepo=${encodeURIComponent(marketRepo)}&upgradeRepo=${encodeURIComponent(upgrade.repo)}&upgradeVersion=${encodeURIComponent(upgrade.version)}`,
    title: '设置页 · 插件市场升级',
    timeout: 30000,
    expression: `(() => {
      const query = new URLSearchParams(location.search);
      const repo = (query.get('marketRepo') || '').trim();
      const upgradeRepo = (query.get('upgradeRepo') || '').trim();
      const upgradeVersion = (query.get('upgradeVersion') || '').trim();
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const memory = window.__e2eUpgrade
        || (window.__e2eUpgrade = { installed: '', label: '', upgraded: '', removed: '', flags: {} });
      const flags = memory.flags;
      const tab = [...document.querySelectorAll('[role=tab]')].find(node => (node.textContent || '').trim() === '插件');
      if (tab && !tab.classList.contains('selected')) tab.click();
      const panel = document.querySelector('.plugin-market');
      add('升级页的插件市场面板渲染', !!panel);
      if (!panel) return { checks };
      // 0.41 起切换插件源走「+ 添加仓库」弹窗（真实的用户路径），不再有常驻输入框。
      const addRepo = (url, slot, done) => {
        if (!url || done) return;
        const key = 'add_' + slot;
        const dialog = [...document.querySelectorAll('[role=dialog]')]
          .find(node => (node.querySelector('h2')?.textContent || '').includes('添加插件源'));
        if (!dialog) {
          const addBtn = [...panel.querySelectorAll('button')].find(node => (node.textContent || '').includes('添加仓库'));
          if (addBtn && !flags[key + 'Open']) { flags[key + 'Open'] = true; addBtn.click(); }
          return;
        }
        const box = dialog.querySelector('input[type=text]');
        if (box && box.value !== url) {
          const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
          setter.call(box, url);
          box.dispatchEvent(new Event('input', { bubbles: true }));
          return;
        }
        const confirm = [...dialog.querySelectorAll('button')].find(node => (node.textContent || '').trim() === '添加');
        if (confirm && !confirm.disabled) { confirm.click(); flags[key + 'Done'] = true; }
      };
      // 0.54 起策略卡也用了 .settings-help，市场头部那句要限定在 .plugin-market-body 里找。
      const help = () => ((panel.querySelector('.plugin-market-body .settings-help') || panel.querySelector('.settings-help'))?.textContent || '');
      const notice = () => (panel.querySelector('[role=status]')?.textContent || '').trim();
      const alertText = () => (panel.querySelector('[role=alert]')?.textContent || '').trim();
      const items = () => [...panel.querySelectorAll('.plugin-market-list li')];
      const hello = () => items().find(node => /Hello/.test(node.querySelector('strong')?.textContent || ''));
      const mainButton = () => { const item = hello(); return item && [...item.querySelectorAll('button')][0]; };
      const label = () => (mainButton() ? (mainButton().textContent || '').trim() : '');
      const loadButton = [...panel.querySelectorAll('button')].find(node => (node.textContent || '').includes('读取索引'));
      // 受控输入要等输入事件落地，所以读索引按 1.2 秒节流重试，直到面板头部的仓库名换过来。
      const reload = (slot, fresh) => {
        if (fresh || !loadButton || loadButton.disabled) return;
        if (Date.now() - (flags[slot] || 0) <= 1200) return;
        flags[slot] = Date.now();
        loadButton.click();
      };

      // —— ① 基础仓库：装 0.1.0 作为升级起点（面板地址从上一页的 localStorage 继承）
      const baseLoaded = help().includes('e2e-market') && !help().includes('upgrade');
      addRepo(repo, 'base', baseLoaded);
      reload('baseReload', baseLoaded);
      if (baseLoaded && !memory.installed && label() === '安装') mainButton().click();
      if (!memory.installed && (notice().includes('已安装') || label() === '重新安装')) {
        memory.installed = notice().includes('已安装') ? notice() : '市场按钮已变「重新安装」';
      }
      add('装好低版本 hello（0.1.0）作为升级起点', !!memory.installed,
        memory.installed || (alertText() || (label() ? '当前按钮「' + label() + '」' : '还没有市场条目')));

      // —— ② 切到升级仓库（hello 版本抬了一档）
      const upgradedLoaded = help().includes('e2e-market-upgrade');
      if (memory.installed && upgradeRepo && !flags.swapped) addRepo(upgradeRepo, 'upgrade', upgradedLoaded);
      if (upgradedLoaded) flags.swapped = true;
      if (flags.swapped) reload('upgradeReload', upgradedLoaded);

      // —— ③ 有更新时主按钮文案「升级到 x.y.z」
      const expected = '升级到 ' + upgradeVersion;
      if (upgradedLoaded && !memory.label && label() === expected) memory.label = label();
      add('有更新时主按钮文案是「升级到 ' + (upgradeVersion || '?') + '」', !!memory.label,
        memory.label
          || '当前按钮「' + (label() || '空') + '」· 面板「' + (help().slice(0, 48) || '还没读索引') + '」');

      // —— ④ 点升级：状态行写「已升级 0.1.0 → x.y.z」
      if (memory.label && !flags.upgradeClicked) {
        flags.upgradeClicked = true;
        mainButton().click();
      }
      if (flags.upgradeClicked && !memory.upgraded && notice().includes('已升级')) memory.upgraded = notice();
      add('升级成功状态行写「已升级 0.1.0 → ' + (upgradeVersion || '?') + '」', !!memory.upgraded,
        memory.upgraded || (alertText() || notice() || '还没有状态行'));

      // —— ⑤ 升完从条目卸载（市场条目的「卸载」次按钮 → 弹窗「确认」），顺带验自动重读回安装态
      const removeButton = hello() && [...hello().querySelectorAll('button')].find(node => (node.textContent || '').trim() === '卸载');
      if (memory.upgraded && removeButton && !flags.removeClicked) {
        flags.removeClicked = true;
        removeButton.click();
      }
      const dialog = [...document.querySelectorAll('[role=dialog]')]
        .find(node => (node.querySelector('h2')?.textContent || '').includes('卸载插件'));
      const confirmButton = dialog && [...dialog.querySelectorAll('button')].find(node => (node.textContent || '').includes('确认'));
      if (flags.removeClicked && confirmButton && !flags.confirmed) {
        flags.confirmed = true;
        confirmButton.click();
      }
      if (flags.confirmed && label() === '安装' && !(hello()?.textContent || '').includes('已安装')) {
        memory.removed = '已回到「安装」';
      }
      add('升级后从市场条目卸载，自动回到「安装」态', !!memory.removed,
        memory.removed || (dialog ? '二次确认弹窗还开着' : label() ? '当前按钮「' + label() + '」' : '没有 hello 条目'));
      return { checks };
    })()`,
  },
  {
    // 市场条目的「安装前能力徽标 + http 确认层」（MarketPanel 同时复用在设置页与 /plugins）。
    // 播种的 webtool 申请 http + kv 并带一个页面（netlab），所以：
    //   · 能力行里要出现红色「可访问网络」徽标（.plugin-market-cap.is-network，颜色取 --danger）；
    //   · 点「安装」不直接装，先弹 Modal（[role=dialog] 的 h2「该插件会访问网络」）；
    //   · 点「取消」→ 弹窗关掉，插件列表里没有 Web Tool 插件；
    //   · 再点「安装」→「仍要安装」→ 插件列表出现 Web Tool 插件（状态可能是 error，出现即算）。
    // 每个动作只用 flags 触发一次，观测写进 window.__e2eMarketCaps，pollChecks 重跑不会重复点。
    key: 'market-capabilities',
    path: '/settings',
    url: `/settings?marketRepo=${encodeURIComponent(marketRepo)}`,
    title: '设置页 · 市场能力徽标与网络确认层',
    timeout: 45000,
    expression: `(() => {
      const repo = (new URLSearchParams(location.search).get('marketRepo') || '').trim();
      const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail === undefined ? '' : detail });
      const memory = (window.__e2eMarketCaps = window.__e2eMarketCaps || { flags: {} });
      const flags = memory.flags;
      const dangerColor = (() => {
        const probe = document.createElement('span');
        probe.style.cssText = 'position:absolute;left:-9999px;top:0;color:var(--danger)';
        document.body.appendChild(probe);
        const value = getComputedStyle(probe).color;
        probe.remove();
        return value;
      })();

      const tab = [...document.querySelectorAll('[role=tab]')].find(node => clean(node) === '插件');
      add('设置页有「插件」选项卡', !!tab);
      if (tab && !tab.classList.contains('selected')) tab.click();

      const panel = document.querySelector('.plugin-market');
      add('插件市场面板渲染', !!panel, panel ? '' : '没有 .plugin-market');
      if (!panel) return { checks };

      // 0.41 起地址来自 ?marketRepo=，面板挂载就自动读一次索引，不再需要填输入框。
      flags.filled = true;
      const items = () => [...panel.querySelectorAll('.plugin-market-list li')];
      const loadButton = [...panel.querySelectorAll('button')].find(node => clean(node).includes('读取索引'));
      // 受控输入要等 state 落地：填地址与点「读取索引」分两轮，列表空且按钮可点才点。
      if (flags.filled && !items().length && loadButton && !loadButton.disabled) loadButton.click();

      // —— ⑦ 安装前的能力面。
      const rowOf = needle => items().find(node => clean(node.querySelector('strong')).includes(needle));
      const webtool = rowOf('Web Tool 插件');
      const caps = webtool ? webtool.querySelector('p.plugin-market-caps') : null;
      const capOf = label => caps
        ? [...caps.querySelectorAll('span.plugin-market-cap')].find(node => clean(node).includes(label))
        : undefined;
      const netCap = capOf('可访问网络');
      add('webtool 条目的能力行出现「可访问网络」徽标', !!netCap,
        caps ? clean(caps) : (webtool ? 'webtool 条目没有 .plugin-market-caps' : '市场列表里还没有 webtool'));
      const netColor = netCap ? getComputedStyle(netCap).color : '';
      add('「可访问网络」徽标带 is-network 且计算色等于 --danger（红色）',
        !!netCap && netCap.classList.contains('is-network') && netColor === dangerColor,
        'class=' + (netCap ? netCap.className : '无') + ' · color=' + (netColor || '无') + ' · --danger=' + dangerColor);
      add('webtool 能力行同时标出「可写本地键值」（kv）', !!capOf('可写本地键值'),
        caps ? clean(caps) : '没有 .plugin-market-caps');
      const warn = webtool ? webtool.querySelector('p.plugin-market-http-warning') : null;
      const surface = webtool ? webtool.querySelector('small.plugin-market-surface') : null;
      add('webtool 条目带 http 风险提示（role=note）与「页面标识：netlab」',
        !!warn && clean(warn).includes('包括 127.0.0.1 和内网')
          && !!surface && clean(surface).includes('页面标识：netlab'),
        (warn ? clean(warn) : '没有 .plugin-market-http-warning') + ' · '
          + (surface ? clean(surface) : '没有 .plugin-market-surface'));

      const buttonOf = (row, label) => row
        ? [...row.querySelectorAll('button')].find(node => clean(node) === label)
        : undefined;
      const riskDialog = () => [...document.querySelectorAll('[role=dialog]')]
        .find(node => clean(node.querySelector('h2')).includes('该插件会访问网络'));

      // —— ⑧ 前段：第一次点「安装」必须停在确认层，不许直接装。
      if (webtool && !memory.riskSeen && !flags.firstClick) {
        const install = buttonOf(webtool, '安装');
        if (install && !install.disabled) { flags.firstClick = true; install.click(); }
      }
      const dialog = riskDialog();
      if (dialog && !memory.riskSeen) {
        memory.riskSeen = clean(dialog.querySelector('h2'));
        memory.riskCopy = clean(dialog.querySelector('.settings-modal-copy'));
        memory.riskItems = [...dialog.querySelectorAll('.plugin-market-risk-list li')].map(clean);
        memory.riskExtra = clean(dialog.querySelector('p.settings-help'));
      }
      add('点「安装」先弹确认层，标题「该插件会访问网络」', !!memory.riskSeen,
        memory.riskSeen || '没弹出 [role=dialog]');
      add('确认层说明可请求任意 http(s)（含 127.0.0.1 和内网）并列出 http 能力与页面数',
        !!memory.riskCopy && memory.riskCopy.includes('127.0.0.1') && memory.riskCopy.includes('内网')
          && (memory.riskItems || []).some(text => text.includes('http'))
          && (memory.riskExtra || '').includes('个页面'),
        (memory.riskCopy || '没有 .settings-modal-copy') + ' · ' + (memory.riskItems || []).join(' | ')
          + ' · ' + (memory.riskExtra || '没有「还会带来…」行'));

      // —— ⑧ 后段：点「取消」→ 弹窗关掉 + 插件列表里没有 webtool。
      const cancel = dialog ? [...dialog.querySelectorAll('button')].find(node => clean(node) === '取消') : undefined;
      if (dialog && cancel && !flags.cancelClicked) { flags.cancelClicked = true; cancel.click(); }
      if (flags.cancelClicked && !riskDialog()) memory.cancelled = true;
      const pluginCards = [...document.querySelectorAll('article.plugin-row.settings-plugin')];
      const cardNames = pluginCards.map(node => clean(node.querySelector('strong')));
      const hasWebTool = () => cardNames.some(name => name.includes('Web Tool 插件'));
      if (memory.cancelled && cardNames.length && !hasWebTool()) {
        memory.afterCancel = cardNames.slice(0, 8);
        memory.afterCancelDetail = '取消后列表：' + cardNames.join(' / ');
      }
      add('「取消」后确认层关闭，且插件列表里没有 Web Tool 插件',
        !!memory.cancelled && !!memory.afterCancel,
        (memory.cancelled ? '确认层已关闭' : '确认层还开着') + ' · '
          + (memory.afterCancelDetail || ('取消后列表：' + (cardNames.join(' / ') || '（空）'))));

      // —— ⑨ 再点「安装」→「仍要安装」：确认后真的装，插件列表出现 Web Tool 插件。
      if (memory.afterCancel && !flags.secondClick && !hasWebTool()) {
        const install = buttonOf(rowOf('Web Tool 插件'), '安装');
        if (install && !install.disabled) { flags.secondClick = true; install.click(); }
      }
      const dialog2 = riskDialog();
      const keep = dialog2 ? [...dialog2.querySelectorAll('button')].find(node => clean(node).includes('仍要安装')) : undefined;
      if (flags.secondClick && keep && !flags.keepClicked) { flags.keepClicked = true; keep.click(); }
      const webCard = pluginCards.find(node => clean(node.querySelector('strong')).includes('Web Tool 插件'));
      if (flags.keepClicked && webCard && !memory.installed) memory.installed = clean(webCard).slice(0, 160);
      add('再点安装 →「仍要安装」后插件列表出现 Web Tool 插件', !!memory.installed,
        memory.installed || (flags.keepClicked ? '插件列表里还没有 Web Tool 插件' : '还没点「仍要安装」'));
      return { checks };
    })()`,
  },
  {
    // 仓库签名在 UI 上只有一条胶囊，三态全由后端 SignatureVerdict 决定：
    //   · 信任列表为空（enforced=false）→「已签名 · keyId …（未强制校验）」，安装放行（空列表永远兼容）；
    //   · 信任列表里有本仓库公钥 →「已签名 · keyId …（可信）」；
    //   · 信任列表里只有一把外来公钥（enforced=true 且 keyId 对不上）→「签名不可信」+ 安装禁用 + 横幅。
    // 所以「不可信」不能靠清空信任列表制造（清空 = 放行），这里用外来公钥进那一态，最后再把列表清空。
    // 每轮的观测都写进 window.__e2eSignature：pollChecks 每 250ms 重跑一遍，只增不减才不会把结果刷掉。
    key: 'settings-market-signature',
    path: '/settings',
    url: `/settings?marketRepo=${encodeURIComponent(marketRepo)}&trustedKey=${encodeURIComponent(keys.trusted)}&foreignKey=${encodeURIComponent(keys.foreign)}`,
    title: '设置页 · 插件市场签名',
    timeout: 45000,
    expression: `(async () => {
      const query = new URLSearchParams(location.search);
      const repo = (query.get('marketRepo') || '').trim();
      const trustedKey = (query.get('trustedKey') || '').trim();
      const foreignKey = (query.get('foreignKey') || '').trim();
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const tab = [...document.querySelectorAll('[role=tab]')].find(node => (node.textContent || '').trim() === '插件');
      if (tab && !tab.classList.contains('selected')) tab.click();
      const panel = document.querySelector('.plugin-market');
      add('签名页的插件市场面板渲染', !!panel, panel ? '' : '没有 .plugin-market');
      if (!panel) return { checks };
      const memory = window.__e2eSignature
        || (window.__e2eSignature = { noTrust: null, trusted: null, foreign: null, cleared: null, patched: {} });
      // 0.54 起策略卡也用了 .settings-help，市场头部那句要限定在 .plugin-market-body 里找。
      const help = () => ((panel.querySelector('.plugin-market-body .settings-help') || panel.querySelector('.settings-help'))?.textContent || '');
      const capsule = () => {
        const node = panel.querySelector('.plugin-market-signature');
        return node ? node.textContent.replace(/\\s+/g, ' ').trim() : '';
      };
      const capsuleTag = () => panel.querySelector('.plugin-market-signature .settings-tag');
      const items = () => [...panel.querySelectorAll('.plugin-market-list li')];
      const hello = () => items().find(node => /Hello/.test(node.querySelector('strong')?.textContent || ''));
      const installButton = () => { const item = hello(); return item ? [...item.querySelectorAll('button')][0] : undefined; };
      const installDisabled = () => { const button = installButton(); return button ? button.disabled === true : null; };
      // 面板里可能同时有两个 role=alert（请求错误 / 签名横幅），取全部拼起来再判文案。
      const alertText = () => [...panel.querySelectorAll('[role=alert]')]
        .map(node => (node.textContent || '').replace(/\\s+/g, ' ').trim()).filter(Boolean).join(' | ');
      const loadButton = [...panel.querySelectorAll('button')].find(node => (node.textContent || '').includes('读取索引'));
      const loaded = () => help().includes('7 个插件');
      // 换完设置要真的重读一次索引（面板才拿新的 signature 判定），但重跑求值时不能猛点：900ms 节流。
      const reload = () => {
        if (!loadButton || loadButton.disabled) return false;
        if (Date.now() - (memory.patched.reload || 0) < 900) return false;
        memory.patched.reload = Date.now();
        loadButton.click();
        return true;
      };
      const patchTrust = async list => {
        const response = await fetch('/api/settings', {
          method: 'PATCH',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ plugins: { trustedKeys: list } }),
        });
        return response.ok;
      };
      if (!loaded()) reload();

      // —— ① 没设信任时的真实态：胶囊带 keyId、文案「未强制校验」、安装按钮可用。
      if (loaded() && !memory.noTrust) {
        memory.noTrust = {
          label: capsule(),
          warn: (capsuleTag()?.className || '').includes('warn'),
          disabled: installDisabled(),
          alert: alertText(),
        };
      }
      add('市场签名胶囊存在且文案含 keyId ' + (trustedKey.slice(0, 8) || '?') + '…',
        !!memory.noTrust && memory.noTrust.label.includes('keyId') && memory.noTrust.label.includes(trustedKey.slice(0, 8)),
        memory.noTrust ? memory.noTrust.label : '没有 .plugin-market-signature');
      add('信任列表为空时胶囊是「未强制校验」· 安装按钮可用',
        !!memory.noTrust && memory.noTrust.label.includes('未强制校验') && memory.noTrust.disabled === false && !memory.noTrust.alert,
        memory.noTrust
          ? memory.noTrust.label + ' · 按钮 disabled=' + memory.noTrust.disabled
            + (memory.noTrust.alert ? ' · 横幅：' + memory.noTrust.alert.slice(0, 40) : '')
          : '还没读到索引');

      // —— ② 把本仓库的公钥写进 plugins.trustedKeys → 复核后胶囊变「（可信）」。
      if (memory.noTrust && !memory.trusted) {
        if (!memory.patched.trusted) memory.patched.trusted = (await patchTrust([trustedKey])) ? 'done' : 'failed';
        if (memory.patched.trusted === 'done') {
          if (!capsule().includes('（可信）')) reload();
          if (capsule().includes('（可信）')) {
            memory.trusted = { label: capsule(), disabled: installDisabled(), alert: alertText() };
          }
        }
      }
      add('设置本仓库公钥后胶囊变「…（可信）」· 安装按钮仍可用',
        !!memory.trusted && memory.trusted.label.includes('（可信）') && memory.trusted.disabled === false,
        memory.trusted
          ? memory.trusted.label + ' · 按钮 disabled=' + memory.trusted.disabled
          : memory.patched.trusted === 'failed' ? 'PATCH /api/settings 失败' : '当前胶囊：' + (capsule() || '（空）'));

      // —— ③ 只信任一把外来公钥：enforced=true 但 keyId 对不上 →「签名不可信」+ 禁装 + 横幅。
      if (memory.trusted && !memory.foreign) {
        if (!memory.patched.foreign) memory.patched.foreign = (await patchTrust([foreignKey])) ? 'done' : 'failed';
        if (memory.patched.foreign === 'done') {
          if (!capsule().includes('签名不可信')) reload();
          if (capsule().includes('签名不可信')) {
            memory.foreign = {
              label: capsule(),
              warn: (capsuleTag()?.className || '').includes('warn'),
              disabled: installDisabled(),
              alert: alertText(),
            };
          }
        }
      }
      add('信任列表里只有外来公钥时胶囊变「签名不可信」',
        !!memory.foreign && memory.foreign.label.includes('签名不可信') && memory.foreign.warn,
        memory.foreign ? memory.foreign.label : '当前胶囊：' + (capsule() || '（空）'));
      add('签名不可信时安装按钮 disabled 且出现「安装已禁用」横幅',
        !!memory.foreign && memory.foreign.disabled === true && memory.foreign.alert.includes('安装已禁用'),
        memory.foreign
          ? '按钮 disabled=' + memory.foreign.disabled + ' · 横幅：' + (memory.foreign.alert.slice(0, 60) || '（没有横幅）')
          : '还没进不可信态');

      // —— ④ 清空信任列表：回到「未强制校验」，安装按钮恢复可点（后端永远兼容空列表）。
      if (memory.foreign && !memory.cleared) {
        if (!memory.patched.cleared) memory.patched.cleared = (await patchTrust([])) ? 'done' : 'failed';
        if (memory.patched.cleared === 'done') {
          if (!capsule().includes('未强制校验')) reload();
          if (capsule().includes('未强制校验')) {
            memory.cleared = { label: capsule(), disabled: installDisabled(), alert: alertText() };
          }
        }
      }
      add('清空信任列表后胶囊回到「未强制校验」· 安装按钮恢复可点',
        !!memory.cleared && memory.cleared.label.includes('未强制校验') && memory.cleared.disabled === false && !memory.cleared.alert,
        memory.cleared
          ? memory.cleared.label + ' · 按钮 disabled=' + memory.cleared.disabled
          : '当前胶囊：' + (capsule() || '（空）'));
      return { checks };
    })()`,
    // 兜底：不管上面的断言跑成什么样，都把信任列表清空——后面几页要靠干净的设置去装 depdemo。
    after: async () => {
      const checks = [];
      const patch = await fetch(`${keys.base}/api/settings`, {
        method: 'PATCH',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ plugins: { trustedKeys: [] } }),
      });
      const settings = await (await fetch(`${keys.base}/api/settings`)).json();
      const trustedKeys = settings?.plugins?.trustedKeys ?? null;
      checks.push({
        name: '收尾：信任公钥列表已清空（不留给后面的安装断言）',
        pass: patch.ok && Array.isArray(trustedKeys) && trustedKeys.length === 0,
        detail: patch.ok
          ? `GET /api/settings → plugins.trustedKeys=${JSON.stringify(trustedKeys)}`
          : `PATCH /api/settings ${patch.status}`,
      });
      return checks;
    },
  },
  {
    // 「缺依赖」与「预览安装顺序」只靠市场面板验：depdemo 的依赖 kit 已在播种阶段装进本机，所以它可装；
    // depbad 依赖的 nope 没装，条目上就有「缺依赖」标 + 依赖说明 + 禁用按钮。
    // 「预览安装顺序」排的是整个仓库的拓扑序：仓库里放了 nope 9.0.0，所以能真排出
    // nope 在 depbad 前、kit 在 depdemo 前，而不是整体报错（缺依赖时 install-order 会 order 为空）。
    key: 'settings-market-deps',
    path: '/settings',
    url: `/settings?marketRepo=${encodeURIComponent(marketRepo)}`,
    title: '设置页 · 插件市场依赖',
    timeout: 30000,
    expression: `(() => {
      const repo = (new URLSearchParams(location.search).get('marketRepo') || '').trim();
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const tab = [...document.querySelectorAll('[role=tab]')].find(node => (node.textContent || '').trim() === '插件');
      if (tab && !tab.classList.contains('selected')) tab.click();
      const panel = document.querySelector('.plugin-market');
      add('依赖页的插件市场面板渲染', !!panel, panel ? '' : '没有 .plugin-market');
      if (!panel) return { checks };
      const memory = window.__e2eDeps || (window.__e2eDeps = { order: '', installed: '', flags: {} });
      const flags = memory.flags;
      // 0.54 起策略卡也用了 .settings-help，市场头部那句要限定在 .plugin-market-body 里找。
      const help = () => ((panel.querySelector('.plugin-market-body .settings-help') || panel.querySelector('.settings-help'))?.textContent || '');
      const loaded = () => help().includes('7 个插件');
      const loadButton = [...panel.querySelectorAll('button')].find(node => (node.textContent || '').includes('读取索引'));
      if (!loaded() && loadButton && !loadButton.disabled
        && Date.now() - (flags.reload || 0) > 900) {
        flags.reload = Date.now();
        loadButton.click();
      }
      const items = () => [...panel.querySelectorAll('.plugin-market-list li')];
      const cardOf = name => items().find(node => (node.querySelector('strong')?.textContent || '').trim() === name);
      const buttonOf = node => node ? [...node.querySelectorAll('button')][0] : undefined;
      const short = node => node ? (node.textContent || '').replace(/\\s+/g, ' ').trim() : '';
      const depdemo = cardOf('Dep Demo 插件');
      const depbad = cardOf('Dep Bad 插件');
      add('市场面板列出 depdemo 与 depbad 两条依赖相关条目',
        !!depdemo && !!depbad, items().length + ' 条：'
          + items().map(node => (node.querySelector('strong')?.textContent || '').trim()).join(' / '));

      // —— ④ depbad：缺依赖标 + 依赖说明 + 安装按钮禁用。
      const badTag = depbad && [...depbad.querySelectorAll('.settings-tag')]
        .find(node => (node.textContent || '').includes('缺依赖'));
      const badNote = depbad && depbad.querySelector('.plugin-market-deps');
      add('depbad 条目带「缺依赖」标与 nope >=9.0.0 的说明',
        !!badTag && !!badNote && (badNote.textContent || '').includes('nope >=9.0.0'),
        depbad ? short(depbad).slice(0, 120) : '没有 depbad 条目');
      add('depbad 的主按钮 disabled（缺依赖不许装）',
        !!buttonOf(depbad) && buttonOf(depbad).disabled === true,
        buttonOf(depbad) ? '按钮「' + short(buttonOf(depbad)) + '」disabled=' + buttonOf(depbad).disabled : '没有 depbad 条目');

      // —— ⑤ depdemo：依赖已满足，没有「缺依赖」标，主按钮是「安装」且可点。
      // 这里和下面的安装动作在同一次求值里，装完按钮会变「重新安装」，所以先把观测冻在 memory 里再断言。
      const depdemoButton = buttonOf(depdemo);
      const depdemoBlocked = !!depdemo && [...depdemo.querySelectorAll('.settings-tag')]
        .some(node => (node.textContent || '').includes('缺依赖'));
      if (!memory.installable && depdemoButton && depdemoButton.disabled === false
        && short(depdemoButton) === '安装' && !depdemoBlocked) {
        memory.installable = '按钮「安装」disabled=false · 没有「缺依赖」标';
      }
      add('depdemo 依赖已满足（没有「缺依赖」标 · 主按钮「安装」可点）', !!memory.installable,
        memory.installable
          || (depdemoButton
            ? '按钮「' + short(depdemoButton) + '」disabled=' + depdemoButton.disabled
              + (depdemoBlocked ? ' · 仍带「缺依赖」标' : '')
            : '没有 depdemo 条目'));

      // —— ⑥ 点「预览安装顺序」：状态行给出真实顺序，依赖在前。
      const preview = [...panel.querySelectorAll('button')]
        .find(node => (node.textContent || '').includes('预览安装顺序'));
      if (loaded() && preview && !preview.disabled && !memory.order && !flags.previewClicked) {
        flags.previewClicked = true;
        preview.click();
      }
      // role=status 有两个可能的容器：请求提示（notice）与安装顺序（plan），按文案区分。
      const statusTexts = () => [...panel.querySelectorAll('[role=status]')].map(short);
      const planText = () => statusTexts()
        .find(text => text.includes('按这个顺序装') || text.includes('还排不出顺序')) || '';
      const noticeText = () => statusTexts().find(text => !text.includes('按这个顺序装')) || '';
      const orderText = planText();
      if (!memory.order && orderText.includes('按这个顺序装')) memory.order = orderText;
      const kitFirst = memory.order.includes('按这个顺序装：')
        && memory.order.indexOf('kit') >= 0 && memory.order.indexOf('kit') < memory.order.indexOf('depdemo')
        && memory.order.indexOf('nope') >= 0 && memory.order.indexOf('nope') < memory.order.indexOf('depbad');
      add('「预览安装顺序」给出拓扑序（kit 在 depdemo 前 · nope 在 depbad 前）',
        !!kitFirst, memory.order || ('状态行：' + (orderText || '（空）')));

      // —— 装 depdemo：装完按钮变「重新安装」或状态行写「已安装」。
      const main = buttonOf(depdemo);
      if (memory.order && main && main.disabled === false && short(main) === '安装' && !flags.installClicked) {
        flags.installClicked = true;
        main.click();
      }
      // depdemo 声明了依赖，点「安装」会先弹「需要先安装依赖」确认层：确认一次继续装。
      // 依赖都已在播种阶段装好（kit/base），所以计划里只剩它自己。
      const planDialog = document.querySelector('[role=dialog]');
      if (planDialog && !flags.planConfirmed
        && (planDialog.textContent || '').includes('需要先安装依赖')) {
        const go = [...planDialog.querySelectorAll('button')]
          .find(button => /继续安装/.test(button.textContent || '') && !button.disabled);
        if (go) { flags.planConfirmed = true; go.click(); }
      }
      const afterButton = buttonOf(depdemo);
      const notice = noticeText();
      if (!memory.installed && (notice.includes('已安装') || short(afterButton) === '重新安装')) {
        memory.installed = notice.includes('已安装') ? notice : '市场按钮已变「重新安装」';
      }
      add('装 depdemo 后出现成功提示或按钮变「重新安装」', !!memory.installed,
        memory.installed
          || (notice || (afterButton ? '按钮「' + short(afterButton) + '」' : '没有 depdemo 条目')));
      return { checks };
    })()`,
  },
  {
    // 依赖在前端插件卡片里的另一面：已装 depdemo 的「插件详情」里有 dt 依赖 + dd.plugin-deps；
    // depbad 依赖不满足，所以它的状态是「加载失败」，行内 role=alert 写清缺什么。
    key: 'settings-plugins-deps',
    path: '/settings',
    title: '设置页 · 插件依赖详情',
    timeout: 20000,
    expression: `(() => {
      const text = () => document.body.innerText.replace(/\\s+/g, ' ');
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const tab = [...document.querySelectorAll('[role=tab]')].find(node => (node.textContent || '').trim() === '插件');
      if (tab && !tab.classList.contains('selected')) tab.click();
      const cardOf = name => [...document.querySelectorAll('article.plugin-row.settings-plugin')]
        .find(node => (node.querySelector('strong')?.textContent || '').trim().includes(name));
      const short = node => node ? (node.textContent || '').replace(/\\s+/g, ' ').trim() : '';
      const depdemo = cardOf('Dep Demo');
      add('插件列表里有 Dep Demo 插件卡片（已装）', !!depdemo,
        depdemo ? short(depdemo).slice(0, 80) : '没有 Dep Demo 卡片');
      if (!depdemo) return { checks };
      add('Dep Demo 的状态是「已加载」', short(depdemo.querySelector('small')).includes('已加载'),
        short(depdemo.querySelector('small')) || '没有状态行');

      // 详情是 <details>，只有点 summary 才展开；展开时组件才去拉清单里的依赖。
      const details = depdemo.querySelector('details.settings-plugin-details');
      if (details && !details.open) details.querySelector('summary')?.click();
      const depRow = depdemo.querySelector('dd.plugin-deps');
      const depRowText = short(depRow);
      const depSpan = depdemo.querySelector('dd.plugin-deps .plugin-dep code');
      add('插件详情的「依赖」行含 kit 与 >=0.1.0',
        !!depRow && depRowText.includes('kit') && depRowText.includes('>=0.1.0'),
        depRow ? ('dt 依赖 → ' + (depRowText || '（空）')) : '没有 dd.plugin-deps（详情还没展开？）');
      add('依赖 kit 标为已满足（✓ / 「已装 0.1.0」）',
        !!depSpan && short(depSpan).includes('kit >=0.1.0')
          && !!depdemo.querySelector('dd.plugin-deps span[title]'),
        depSpan ? short(depSpan) + ' · ' + short(depdemo.querySelector('dd.plugin-deps span[title]')) : '没有依赖项');

      const depbad = cardOf('Dep Bad');
      add('插件列表里 Dep Bad 的状态是「加载失败」',
        !!depbad && short(depbad.querySelector('small')).includes('加载失败'),
        depbad ? short(depbad.querySelector('small')) : '没有 Dep Bad 卡片');
      const lastError = depbad && depbad.querySelector('.error-label[role=alert]');
      add('Dep Bad 的 lastError 写明缺少依赖 nope >=9.0.0',
        !!lastError && short(lastError).includes('缺少依赖') && short(lastError).includes('nope >=9.0.0'),
        lastError ? short(lastError) : (depbad ? short(depbad).slice(0, 100) : '没有 Dep Bad 卡片'));
      return { checks };
    })()`,
  },
  {
    key: 'settings-network',
    path: '/settings',
    title: '设置页 · 网络与代理',
    expression: `(() => {
      const text = () => document.body.innerText.replace(/\\s+/g, ' ');
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const tab = [...document.querySelectorAll('[role=tab]')].find(node => (node.textContent || '').trim() === '通用');
      add('设置页有「通用」选项卡', !!tab);
      if (tab && !tab.classList.contains('selected')) tab.click();
      add('出现「网络与代理」面板', text().includes('网络与代理'));
      const grid = document.querySelector('.network-grid');
      add('.network-grid 渲染', !!grid);
      const probe = [...document.querySelectorAll('button')].find(node => (node.textContent || '').includes('测一次'));
      add('有「测一次」按钮', !!probe);
      return { checks };
    })()`,
  },
  {
    key: 'settings-providers',
    path: '/settings',
    title: '设置页 · 提供商',
    expression: `(() => {
      const text = () => document.body.innerText.replace(/\\s+/g, ' ');
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const tab = [...document.querySelectorAll('[role=tab]')].find(node => (node.textContent || '').trim() === '提供商');
      add('设置页有「提供商」选项卡', !!tab);
      if (tab && !tab.classList.contains('selected')) tab.click();
      const cards = [...document.querySelectorAll('.provider-list button')].filter(node => node.querySelector('strong'));
      const names = cards.map(node => (node.textContent || '').trim());
      add('提供商列表 ≥ 1 张卡片', cards.length >= 1, names.join(' / ') || '没有卡片');
      add('正文含 Mock 提供商', text().includes('Mock'), text().includes('Mock') ? 'Lumen Mock' : '没有 Mock 字样');
      add('编辑区渲染「协议类型」与保存按钮', text().includes('协议类型')
        && [...document.querySelectorAll('button')].some(node => (node.textContent || '').includes('保存')), '');
      return { checks };
    })()`,
  },
  {
    key: 'settings-personas',
    path: '/settings',
    title: '设置页 · 人设',
    expression: `(() => {
      const text = () => document.body.innerText.replace(/\\s+/g, ' ');
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const tab = [...document.querySelectorAll('[role=tab]')].find(node => (node.textContent || '').trim() === '人设');
      add('设置页有「人设」选项卡', !!tab);
      if (tab && !tab.classList.contains('selected')) tab.click();
      add('正文含「人设列表」', text().includes('人设列表'));
      const cards = [...document.querySelectorAll('.provider-list button')].filter(node => node.querySelector('strong'));
      const names = cards.map(node => (node.textContent || '').trim());
      add('列表含内置 Lumen 与播种的 E2E 人设',
        names.some(name => name.includes('Lumen')) && names.some(name => name.includes('E2E 人设')),
        names.join(' / ') || '列表为空');
      const create = [...document.querySelectorAll('.provider-list button')].find(node => /新建|添加/.test(node.textContent || ''));
      add('出现「新建 / 添加人设」按钮', !!create, create ? (create.textContent || '').trim() : '没有按钮');
      return { checks };
    })()`,
  },
  {
    key: 'settings-prompts',
    path: '/settings',
    title: '设置页 · Prompt 模板',
    expression: `(() => {
      const text = () => document.body.innerText.replace(/\\s+/g, ' ');
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const tab = [...document.querySelectorAll('[role=tab]')].find(node => (node.textContent || '').trim() === 'Prompt 模板');
      add('设置页有「Prompt 模板」选项卡', !!tab);
      if (tab && !tab.classList.contains('selected')) tab.click();
      add('.prompt-settings 渲染', !!document.querySelector('.prompt-settings'));
      add('正文含「Prompt 模板」', text().includes('Prompt 模板'));
      const names = [...document.querySelectorAll('.prompt-settings nav button')].map(node => (node.textContent || '').trim());
      add('模板列表含播种模板 e2e-prompt', names.includes('e2e-prompt'), names.join(' / ') || '模板列表为空');
      const selects = document.querySelectorAll('.prompt-detail select');
      add('详情区渲染版本 / 发布下拉', selects.length >= 1, \`\${selects.length} 个 select\`);
      return { checks };
    })()`,
  },
  {
    key: 'settings-about',
    path: '/settings',
    title: '设置页 · 关于',
    expression: `(() => {
      const text = () => document.body.innerText.replace(/\\s+/g, ' ');
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const tab = [...document.querySelectorAll('[role=tab]')].find(node => (node.textContent || '').trim() === '关于');
      add('设置页有「关于」选项卡', !!tab);
      if (tab && !tab.classList.contains('selected')) tab.click();
      add('正文含「Lumen」', text().includes('Lumen'));
      const version = (text().match(/\\d+\\.\\d+\\.\\d+/) || [''])[0];
      add('正文含版本号 x.y.z', /\\d+\\.\\d+\\.\\d+/.test(text()), version || '没找到版本号');
      add('渲染服务端信息', text().includes('服务端') && text().includes('提供商'),
        version ? \`服务端 \${version}\` : '服务端信息未渲染');
      return { checks };
    })()`,
  },
  {
    key: 'knowledge',
    path: '/knowledge',
    title: '知识库页',
    expression: `(() => {
      const text = document.body.innerText.replace(/\\s+/g, ' ');
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      add('.knowledge-page 或 .page-inner 存在', !!document.querySelector('.knowledge-page, .page-inner'));
      add('正文含「知识库」', text.includes('知识库'));
      return { checks };
    })()`,
  },
  {
    // 审批日志（/audit）：0.35.0 的概览 + 新增的时间预设 / 导出 / 跨页跳转。
    key: 'audit-page',
    path: '/audit',
    title: '审批日志 · 时间范围、导出与跳转',
    timeout: 25000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail === undefined ? '' : detail });
      const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
      const shell = document.querySelector('.audit-page .page-inner');
      const heading = document.querySelector('.audit-hero h1');
      add('审批日志页骨架与标题', !!shell && clean(heading).includes('谁在什么时候批准了什么'),
        clean(heading));
      const kpis = [...document.querySelectorAll('.audit-kpi')];
      const total = kpis.length ? Number(clean(kpis[0].querySelector('b'))) : NaN;
      add('KPI 卡显示总记录数字', kpis.length === 5 && total > 0,
        kpis.length + ' 张 · 总记录 ' + (Number.isFinite(total) ? total : '—'));
      const chart = document.querySelector('.audit-chart');
      const trend = document.querySelector('.audit-trend-panel h2');
      add('14 天趋势柱状图存在', !!chart && !!trend && clean(trend).includes('14 天')
        && document.querySelectorAll('.audit-chart-bar').length >= 1,
        clean(trend) + ' · ' + document.querySelectorAll('.audit-chart-bar').length + ' 根柱');
      const rows = document.querySelectorAll('.audit-table tbody tr');
      add('按对象聚合表格有行', rows.length >= 1, rows.length + ' 行');
      const presets = [...document.querySelectorAll('.audit-range .audit-chip')];
      const labels = presets.map(clean);
      add('时间预设四个选项齐全', ['最近 1 小时', '最近 24 小时', '最近 7 天', '全部'].every(label => labels.includes(label)),
        labels.join(' / '));
      // 导出诊断包是导出菜单旁的独立按钮（菜单项仍是 JSON / CSV 两项，别混进来）。
      const diagButton = [...document.querySelectorAll('.audit-hero-actions button')]
        .find(node => clean(node).includes('导出诊断包'));
      add('有「导出诊断包」按钮且可用', !!diagButton && diagButton.disabled === false,
        diagButton ? clean(diagButton) + ' · disabled=' + diagButton.disabled : '导出菜单旁没有该按钮');
      return { checks };
    })()`,
    after: async ({ cdp, downloads, behaviorError }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail === undefined ? '' : detail });
      const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

      // ⓪ 0.56.0：GET /api/approvals 已删除——真打这个 URL 并断言 404，
      // 读待确认只剩 GET /api/approvals/inbox。
      let legacyStatus = 0;
      let legacyBody = '';
      let legacyNote = '';
      try {
        const response = await fetch(`${keys.base}/api/approvals`);
        legacyStatus = response.status;
        legacyBody = (await response.text()).replace(/\s+/g, ' ').trim().slice(0, 80);
      } catch (error) { legacyNote = error.message; }
      add('GET /api/approvals 已删除（404）', legacyStatus === 404,
        legacyNote || `HTTP ${legacyStatus} · ${legacyBody}`);
      let inboxStatus = 0;
      let inboxCount = -1;
      let inboxOnlyTool = false;
      let inboxNote = '';
      try {
        const response = await fetch(`${keys.base}/api/approvals/inbox?source=tool`);
        inboxStatus = response.status;
        const envelope = await response.json();
        inboxCount = Array.isArray(envelope.items) ? envelope.items.length : -1;
        inboxOnlyTool = Array.isArray(envelope.items) && envelope.source === 'tool'
          && envelope.items.every(item => !!item && item.source === 'tool');
      } catch (error) { inboxNote = error.message; }
      add('收件箱是唯一读路径（inbox?source=tool 200，items 只含 tool）',
        inboxStatus === 200 && inboxOnlyTool,
        inboxNote || `HTTP ${inboxStatus} · items=${inboxCount}`);

      // ① 点聚合表第一行：列表要被筛到该对象，chip 与 URL 都要跟上。
      const before = await evaluate(cdp, "document.querySelectorAll('.audit-list .audit-row').length");
      const clickedSubject = await evaluate(cdp, `(() => {
        const row = document.querySelector('.audit-table tbody tr');
        if (!row) return '';
        const subject = ((row.querySelector('.audit-table-subject') || {}).textContent || '').trim();
        const cell = row.querySelectorAll('td')[2];
        if (cell) cell.click();
        return subject;
      })()`);
      await sleep(1200);
      const filtered = await evaluate(cdp, `(() => {
        const chip = document.querySelector('.audit-chip-subject');
        return {
          count: document.querySelectorAll('.audit-list .audit-row').length,
          text: (document.querySelector('.audit-list') || {}).innerText || '',
          chip: chip ? chip.textContent.trim() : '',
        };
      })()`);
      add('点聚合表行后列表被筛到该对象',
        !!clickedSubject && (filtered.count !== before || filtered.text.includes(clickedSubject))
        && filtered.chip.includes(clickedSubject),
        clickedSubject + ' · ' + before + ' → ' + filtered.count + ' 条');

      // ② 插件记录的 subject 与聚合表都要链到 /plugins?plugin=<冒号前缀>。
      const links = await evaluate(cdp,
        "[...document.querySelectorAll('.audit-list a.audit-link, .audit-table a.audit-link')].map(a => a.getAttribute('href') || '')");
      add('插件记录链接到 /plugins?plugin=netprobe',
        links.some(href => href.indexOf('/plugins?plugin=netprobe') === 0),
        links.filter(href => href.startsWith('/plugins')).slice(0, 3).join(' / '));

      // ③ 导出：先开菜单（React 渲染异步，轮询等菜单），再点 CSV，等 Browser.downloadWillBegin。
      const mark = downloads.length;
      let menuOpen = false;
      let csvClicked = false;
      const trigger = await clickButtonContaining(cdp, '导出');
      for (let i = 0; i < 20 && !menuOpen; i += 1) {
        menuOpen = await evaluate(cdp, "!!document.querySelector('.audit-export-menu [role=menuitem]')") === true;
        if (!menuOpen) await sleep(100);
      }
      for (let i = 0; i < 20 && !csvClicked; i += 1) {
        csvClicked = await clickButtonContaining(cdp, 'CSV') === true;
        if (!csvClicked) await sleep(100);
      }
      let download;
      const deadline = Date.now() + 8000;
      while (Date.now() < deadline) {
        download = downloads.slice(mark)
          .find(item => /^lumen-audit-\d{4}-\d{2}-\d{2}\.(json|csv)$/.test(item.suggestedFilename || ''));
        if (download) break;
        await sleep(120);
      }
      add('导出按钮触发下载且文件名匹配 lumen-audit-日期.(json|csv)', !!download,
        download ? download.suggestedFilename
          : (behaviorError || (trigger ? (csvClicked ? '8 秒内没有 Browser.downloadWillBegin' : '没点到 CSV 菜单项') : '没点到「导出」按钮')));

      // ③½ 导出诊断包：再显式设一次下载行为（deny = 不落盘，但 eventsEnabled 仍推事件），
      // 然后点按钮、等 Browser.downloadWillBegin 给出 lumen-diagnostics-<日期>.json。
      let bundleBehaviorError = '';
      try {
        await cdp.send('Browser.setDownloadBehavior', { behavior: 'deny', eventsEnabled: true });
      } catch (error) {
        bundleBehaviorError = error.message;
      }
      const bundleMark = downloads.length;
      const bundleClicked = await clickButtonContaining(cdp, '导出诊断包');
      let bundleDownload;
      const bundleDeadline = Date.now() + 8000;
      while (Date.now() < bundleDeadline) {
        bundleDownload = downloads.slice(bundleMark)
          .find(item => /^lumen-diagnostics-.+\.json$/.test(item.suggestedFilename || ''));
        if (bundleDownload) break;
        await sleep(120);
      }
      add('「导出诊断包」触发下载且文件名匹配 lumen-diagnostics-日期.json', !!bundleDownload,
        bundleDownload ? bundleDownload.suggestedFilename
          : (bundleBehaviorError || behaviorError
            || (bundleClicked ? '8 秒内没有 Browser.downloadWillBegin' : '没点到「导出诊断包」按钮')));

      // ④ 点「最近 1 小时」：URL 要同步 ?since=，chip 变成当前项。
      const presetClicked = await clickButtonContaining(cdp, '最近 1 小时');
      await sleep(900);
      const preset = await evaluate(cdp, `(() => {
        const active = [...document.querySelectorAll('.audit-range .audit-chip')]
          .find(button => button.getAttribute('data-active') === 'true');
        return { active: active ? active.textContent.trim() : '', search: location.search };
      })()`);
      add('点「最近 1 小时」后 URL 同步 ?since= 且预设高亮',
        !!presetClicked && preset.search.includes('since=') && preset.active === '最近 1 小时',
        preset.active + ' · ' + preset.search);

      // ⑤ 直接打开 /audit?since=<一小时前>：预设要认出来，而不是落到「全部」。
      const since = new Date(Date.now() - 60 * 60 * 1000).toISOString();
      await cdp.send('Page.navigate', { url: keys.base + '/audit?since=' + encodeURIComponent(since) });
      await sleep(700);
      await waitForDom(cdp);
      await sleep(800);
      const direct = await evaluate(cdp, `(() => {
        const active = [...document.querySelectorAll('.audit-range .audit-chip')]
          .find(button => button.getAttribute('data-active') === 'true');
        return { active: active ? active.textContent.trim() : '', search: location.search };
      })()`);
      add('直接打开 /audit?since=… 时「最近 1 小时」预设生效',
        direct.search.includes('since=') && direct.active === '最近 1 小时', direct.active + ' · ' + direct.search);

      // ⑥ 插件链接的目标页要真的按 ?plugin= 选中对应插件（不只是 href 长得对）。
      await cdp.send('Page.navigate', { url: keys.base + '/plugins?plugin=netprobe' });
      await sleep(700);
      await waitForDom(cdp);
      let activePlugin = '';
      for (let i = 0; i < 20; i += 1) {
        activePlugin = await evaluate(cdp,
          "((document.querySelector('.plugins-item.is-active') || {}).textContent || '').replace(/\\s+/g, ' ').trim()");
        if (activePlugin.includes('Net Probe')) break;
        await sleep(150);
      }
      add('审计页插件链接目标 /plugins?plugin=netprobe 真的选中 netprobe',
        activePlugin.includes('Net Probe'), activePlugin || '没有选中的插件');

      // ⑦ 回到全部并重新展开菜单：主流程在 after 之后截图，截到的是「预设 + 菜单 + 表格」。
      await cdp.send('Page.navigate', { url: keys.base + '/audit' });
      await sleep(700);
      await waitForDom(cdp);
      await sleep(700);
      await clickButtonContaining(cdp, '导出');
      let finalMenu = false;
      for (let i = 0; i < 20 && !finalMenu; i += 1) {
        finalMenu = await evaluate(cdp,
          "!!document.querySelector('.audit-export-menu') && document.querySelectorAll('.audit-export-menu [role=menuitem]').length === 2") === true;
        if (!finalMenu) await sleep(100);
      }
      add('导出菜单含 JSON / CSV 两项并保持展开供截图', finalMenu);
      return checks;
    },
  },
  {
    // 远程市场：`marketUrl` 是把同一个仓库用 `python3 -m http.server` 暴露出来的地址。
    // 页面里把 http 地址填进「插件仓库地址」，后端就走 `market_remote`：
    // 先取 `{base}/index.json`，装的时候再逐文件取 plugin.toml / wasm / 页面 html，
    // 装完把临时目录删掉。这条路和本地目录是两套代码，本地那组测不到。
    key: 'settings-market-remote',
    path: '/settings',
    url: `/settings?marketRepo=${encodeURIComponent(keys.marketUrl)}`,
    title: '设置页 · 远程插件市场（http 地址）',
    timeout: 30000,
    expression: `(() => {
      const repo = (new URLSearchParams(location.search).get('marketRepo') || '').trim();
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const memory = window.__e2eMarketRemote || (window.__e2eMarketRemote = { installSeen: '', flags: {} });
      const flags = memory.flags;
      const text = () => document.body.innerText.replace(/\\s+/g, ' ').trim();
      add('执行器传进来的是 http(s) 地址',
        repo.startsWith('http://') || repo.startsWith('https://'), repo || '（空）');
      const tab = [...document.querySelectorAll('[role=tab]')].find(node => (node.textContent || '').trim() === '插件');
      if (tab && !tab.classList.contains('selected')) tab.click();
      const panel = document.querySelector('.plugin-market');
      add('插件市场面板渲染', !!panel && text().includes('插件市场'));
      // 0.41 起市场面板是仓库选择器：http 地址从 ?marketRepo= 进来会显示成「临时地址」并自动读索引。
      const picker = panel && panel.querySelector('.plugin-market-repo-current');
      const pickerText = picker ? (picker.textContent || '').replace(/\\s+/g, ' ').trim() : '';
      add('仓库选择器显示 http 地址（临时地址）', !!picker && (pickerText.includes('临时地址') || pickerText.includes('http')),
        pickerText || '没有找到仓库选择器');
      const items = [...document.querySelectorAll('.plugin-market-list li')];
      const loadButton = panel && [...panel.querySelectorAll('button')].find(node => (node.textContent || '').includes('读取索引'));
      if (!items.length && loadButton && !loadButton.disabled && !flags.reloadClicked) {
        flags.reloadClicked = true;
        loadButton.click();
      }
      const names = items.map(node => (node.querySelector('strong')?.textContent || '').trim());
      add('远程「读取索引」后列出七条条目', items.length === 7, names.join(' / ') || '没有条目');
      const hello = items.find(node => /Hello/.test(node.querySelector('strong')?.textContent || ''));
      const install = hello && [...hello.querySelectorAll('button')][0];
      add('远程条目 hello 可安装', !!install && install.disabled === false,
        install ? (install.textContent || '').trim() : '没有 hello 条目');
      const notice = panel && panel.querySelector('[role=status]');
      const label = install ? (install.textContent || '').trim() : '';
      if ((notice && (notice.textContent || '').includes('已安装')) || label === '重新安装') {
        memory.installSeen = notice && (notice.textContent || '').includes('已安装')
          ? (notice.textContent || '').trim() : '市场按钮已变「重新安装」';
      }
      if (!memory.installSeen && flags.clicked && panel && panel.querySelector('[role=alert]')
        && Date.now() - (flags.tried || 0) > 3000) {
        flags.clicked = false;
      }
      if (!memory.installSeen && !flags.clicked && install && install.disabled === false && label === '安装') {
        flags.clicked = true;
        flags.tried = Date.now();
        install.click();
      }
      add('远程安装 hello 成功（下载并校验后变成已安装）', !!memory.installSeen,
        memory.installSeen || (notice ? (notice.textContent || '').trim() : (label || '没有反馈')));
      return { checks };
    })()`,
  },
  {
    // 0.57.0：审批队列改成「SSE 事件优先、轮询只补 id」。这组证据只能从时间窗里拿：
    // `approvalRequired` 推送插入后，4 秒内不许出现 /api/approvals/inbox 请求
    // （旧的 3 秒整表轮询会把本地条目顶掉、diff 静默降级成裸 JSON）；
    // 10 秒兜底那一次允许发生，但本地条目（含 diff 关键文本）必须原样留着。
    // 交互仍靠 CDP 真键鼠：审批模式是受控 select，输入框也是受控组件。
    key: 'approval-stream-first',
    path: chatPathFor(keys.cmdSession),
    title: '聊天页 · 审批 SSE 事件优先（轮询只补 id）',
    timeout: 25000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const area = document.querySelector('textarea[aria-label="输入消息"]');
      const mode = document.querySelector('select[aria-label="审批模式"]');
      const sync = document.querySelector('.approval-sync');
      add('聊天页就绪：输入框与审批模式选择器都在',
        !!area && !area.disabled && !!mode && !document.querySelector('.approval-diff-modal'),
        (area ? (area.disabled ? 'textarea 被禁用' : 'textarea 可用') : '没有 textarea[aria-label=输入消息]')
        + ' · ' + (mode ? '审批模式可选' : '没有审批模式选择器')
        + ' · 弹窗' + (document.querySelector('.approval-diff-modal') ? '还在（上一页没收尾）' : '干净'));
      add('顶部审批同步指示是 stream / poll / idle 三态之一',
        !!sync && ['stream', 'poll', 'idle'].includes(sync.getAttribute('data-mode') || ''),
        sync ? (sync.textContent || '').trim() + ' · data-mode=' + sync.getAttribute('data-mode') : '没有 .approval-sync');
      return { checks };
    })()`,
    after: async ({ cdp }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass, detail: detail === undefined ? '' : detail });
      const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

      // 网络侧只数一条 URL：轮询兜底拉收件箱。3 秒轮询与 10 秒兜底的差别全在这个时间轴上。
      const inboxAt = [];
      await cdp.send('Network.enable');
      cdp.on('Network.requestWillBeSent', params => {
        if ((params.request?.url || '').includes('/api/approvals/inbox')) inboxAt.push(Date.now());
      });

      const setMode = await evaluate(cdp, `(() => {
        const select = document.querySelector('select[aria-label="审批模式"]');
        if (!select) return '';
        const setter = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value').set;
        setter.call(select, 'ask');
        select.dispatchEvent(new Event('change', { bubbles: true }));
        return select.value;
      })()`);
      add('把审批模式切到「询问审批」', setMode === 'ask', `select=${setMode || '没有选择器'}`);

      // 像用户一样敲：聚焦 → 全选 → 退格 → 插入文本（受控组件不吃直接写 value）。
      const prompt = '写个文件 notes/e2e-approval.md 审批 diff 演示 0.57.0';
      const focused = await evaluate(cdp, `(() => {
        const area = document.querySelector('textarea[aria-label="输入消息"]');
        if (!area) return false;
        area.focus();
        area.select();
        return document.activeElement === area;
      })()`);
      if (focused) {
        for (const phase of ['rawKeyDown', 'keyUp']) {
          await cdp.send('Input.dispatchKeyEvent', {
            type: phase, key: 'Backspace', code: 'Backspace', windowsVirtualKeyCode: 8, nativeVirtualKeyCode: 8,
          });
        }
        await cdp.send('Input.insertText', { text: prompt });
      }
      const typed = await evaluate(cdp,
        "(() => { const area = document.querySelector('textarea[aria-label=\"输入消息\"]'); return area ? area.value : ''; })()");

      // 弹窗快照：有 .approval-diff 就是 preview 渲染（两阶段写入的 diff），只有 .field pre 就是裸 JSON 降级。
      const dialog = () => evaluate(cdp, `(() => {
        const diff = document.querySelector('.approval-diff .file-diff-code');
        const sync = document.querySelector('.approval-sync');
        return {
          open: !!document.querySelector('.approval-diff-modal'),
          hasDiff: !!diff,
          text: (diff ? diff.textContent || '' : '').replace(/\\s+/g, ' ').trim().slice(0, 240),
          bareJson: !diff && !!document.querySelector('.field pre'),
          sync: sync ? sync.getAttribute('data-mode') || '' : '',
          hint: sync ? (sync.textContent || '').trim() : '',
        };
      })()`);

      await cdp.send('Input.dispatchKeyEvent', {
        type: 'keyDown', key: 'Enter', code: 'Enter', text: '\r', unmodifiedText: '\r',
        windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13,
      });
      await cdp.send('Input.dispatchKeyEvent', {
        type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13,
      });

      let appeared;
      const waitDialog = async ms => {
        const deadline = Date.now() + ms;
        while (Date.now() < deadline) {
          appeared = await dialog();
          if (appeared.open && appeared.hasDiff) return appeared;
          await sleep(150);
        }
        return appeared;
      };
      const opened = await waitDialog(20000);
      add('回车触发 shell/写入类工具：approvalRequired 推送后弹窗带着 preview diff 出现（不是裸 JSON）',
        typed === prompt && !!opened?.open && !!opened?.hasDiff && !opened?.bareJson
        && (opened?.text || '').includes('Mock 写入演示'),
        `输入框=${JSON.stringify(typed)} · 弹窗=${opened?.open ? '在' : '没出现'}`
        + ` · diff=${opened?.hasDiff ? '有' : '缺失'} · 裸JSON=${opened?.bareJson ? '是' : '否'}`
        + ` · 正文=${JSON.stringify((opened?.text || '').slice(0, 120))}`);
      add('顶部指示随事件切到「审批事件推送」（stream）',
        opened?.sync === 'stream' && (opened?.hint || '').includes('推送'),
        `data-mode=${opened?.sync || '缺失'} · ${opened?.hint || '没有小字'}`);
      if (!opened?.open) {
        return checks;
      }

      // 时间窗一：弹窗出现后的头 4 秒。旧实现每 3 秒整表替换一次，这里必须一次都没有。
      inboxAt.length = 0;
      const windowStart = Date.now();
      await sleep(4000);
      const early = inboxAt.filter(at => at - windowStart <= 4200).length;
      const atFour = await dialog();
      add('弹窗出现后 4 秒内没有任何 /api/approvals/inbox 请求（3 秒整表轮询已停）',
        early === 0, `4 秒窗口内 ${early} 次请求`);
      add('4 秒后 diff 关键文本仍在：本地条目没有被轮询重置',
        !!atFour?.hasDiff && (atFour?.text || '').includes('Mock 写入演示') && !atFour?.bareJson,
        `diff=${atFour?.hasDiff ? '有' : '丢了'} · 裸JSON=${atFour?.bareJson ? '是' : '否'}`
        + ` · 正文=${JSON.stringify((atFour?.text || '').slice(0, 120))}`);

      // 时间窗二：等 10 秒兜底那一次（只对 id）。它必须发生，而且不许改动本地条目。
      const waitPoll = Date.now() + 18000;
      while (Date.now() < waitPoll && inboxAt.length === 0) await sleep(250);
      const latency = inboxAt.length ? Math.round((inboxAt[0] - windowStart) / 100) / 10 : -1;
      add('10 秒兜底轮询确实发生过（不再是 3 秒节奏）',
        inboxAt.length > 0 && latency > 5,
        inboxAt.length ? `${inboxAt.length} 次 · 首次在弹窗出现后 ${latency}s` : '18 秒内一次都没有（兜底没跑）');
      const afterPoll = await dialog();
      add('兜底轮询之后本地条目原样保留：diff 文本与 stream 指示都没变',
        !!afterPoll?.hasDiff && (afterPoll?.text || '').includes('Mock 写入演示')
        && afterPoll?.sync === 'stream' && !afterPoll?.bareJson,
        `data-mode=${afterPoll?.sync || '缺失'} · diff=${afterPoll?.hasDiff ? '有' : '丢了'}`
        + ` · 正文=${JSON.stringify((afterPoll?.text || '').slice(0, 120))}`);

      // 收尾：拒绝掉这条待确认，回合结束后指示回到 idle（没有待确认就不轮询）。
      const denied = await evaluate(cdp, `(() => {
        const button = [...document.querySelectorAll('.modal-actions button')]
          .find(node => (node.textContent || '').includes('拒绝'));
        if (!button) return false;
        button.click();
        return true;
      })()`);
      let closed = false;
      const until = Date.now() + 15000;
      while (Date.now() < until) {
        closed = await evaluate(cdp, "!document.querySelector('.approval-diff-modal')") === true;
        if (closed) break;
        await sleep(150);
      }
      add('点「拒绝」收尾：弹窗消失，不留待确认挡后续页面', denied && closed,
        `拒绝按钮=${denied ? '点到' : '没找到'} · 弹窗=${closed ? '已关闭' : '还在'}`);
      let idle = '';
      const idleUntil = Date.now() + 20000;
      while (Date.now() < idleUntil) {
        idle = await evaluate(cdp,
          "(() => { const node = document.querySelector('.approval-sync'); return node ? node.getAttribute('data-mode') || '' : ''; })()") || '';
        if (idle === 'idle') break;
        await sleep(200);
      }
      add('回合结束、收件箱清空后指示回到 idle（空闲时不轮询）',
        idle === 'idle' || idle === 'poll',
        `data-mode=${idle || '缺失'}（idle=不轮询；poll=还有别处待确认）`);

      return checks;
    },
  },
  {
    // 会话预设（设置页）：?tab=presets 深链 → 列表 → 真鼠标点「编辑」带出行 name →
    // 改名 → 保存 → 绿色 notice → 刷新后新名字还在。后端 /api/presets 未落地时这一组会红。
    key: 'settings-presets',
    path: '/settings?tab=presets',
    title: '设置页 · 会话预设',
    timeout: 20000,
    before: ({ base }) => seedPreset(base),
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const tab = [...document.querySelectorAll('[role=tab]')].find(node => (node.textContent || '').trim() === '会话预设');
      add('设置页新增「会话预设」Tab，?tab=presets 直接选中它',
        !!tab && tab.getAttribute('aria-selected') === 'true',
        tab ? 'aria-selected=' + tab.getAttribute('aria-selected') : '没有「会话预设」Tab');
      const panel = document.querySelector('[role=tabpanel]:not([hidden])');
      const body = panel ? (panel.innerText || '').replace(/\\s+/g, ' ') : '';
      add('面板存在且带副标题「把常用的模型、人设、工具白名单存成一套」',
        !!panel && body.includes('把常用的模型、人设、工具白名单存成一套，新会话一键套上'),
        panel ? JSON.stringify(body.slice(0, 120)) : '没有可见的 tabpanel');
      const rows = [...document.querySelectorAll('[data-preset-edit]')].map(node => node.closest('[data-preset-id]'));
      add('预设列表 ≥ 1 行（每行带编辑/删除按钮）', rows.length >= 1,
        rows.length + ' 行 · 首个=' + (rows[0] ? rows[0].getAttribute('data-preset-id') : '无'));
      return { checks };
    })()`,
    after: async ({ cdp }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const feedback = async () => evaluate(cdp, `(() => {
        const node = document.querySelector('.settings-feedback');
        return node ? (node.textContent || '').replace(/\\s+/g, ' ').trim() : '';
      })()`);

      // ① 真鼠标点第一行的「编辑」：表单必须带出这一行的 name。
      const edit = await clickWithScript(cdp, `
        const rows = [...document.querySelectorAll('[data-preset-edit]')].map(node => node.closest('[data-preset-id]'));
        if (!rows.length) return { missing: '列表里没有可编辑的预设行' };
        const row = rows[0];
        const button = row.querySelector('[data-preset-edit]');
        row.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        const strong = row.querySelector('strong');
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '',
          name: strong ? (strong.textContent || '').trim() : '',
          presetId: row.getAttribute('data-preset-id') || '' };`);
      add('真鼠标点「编辑」：按钮命中自己', edit.ok, edit.ok ? '命中 ' + JSON.stringify(edit.spot.hit) : edit.detail);
      if (!edit.ok) return checks;

      const nameValue = async () => evaluate(cdp, `(() => {
        const input = document.querySelector('input[aria-label="预设名称"]');
        return input ? input.value : null;
      })()`);
      let loaded = null;
      for (let attempt = 0; attempt < 30 && loaded === null; attempt += 1) {
        loaded = await nameValue();
        if (loaded === null) await sleep(100);
      }
      add('点「编辑」后表单带出该行 name', !!loaded && loaded === edit.spot.name,
        '表单=' + JSON.stringify(loaded || '') + ' · 行=' + JSON.stringify(edit.spot.name));

      // ② 像用户一样改名：聚焦 → 全选 → 退格 → 插入新名字（CDP 真实编辑动作，受控组件才跟得上）。
      const renamed = 'E2E 预设 ' + String(Date.now()).slice(-6);
      const focused = await evaluate(cdp, `(() => {
        const input = document.querySelector('input[aria-label="预设名称"]');
        if (!input) return false;
        input.focus();
        input.select();
        return document.activeElement === input;
      })()`);
      if (focused) {
        for (const phase of ['rawKeyDown', 'keyUp']) {
          await cdp.send('Input.dispatchKeyEvent', { type: phase, key: 'Backspace', code: 'Backspace', windowsVirtualKeyCode: 8, nativeVirtualKeyCode: 8 });
        }
        await cdp.send('Input.insertText', { text: renamed });
      }
      const typed = await nameValue();
      add('改名：输入框真的换成了新名字', typeof typed === 'string' && typed === renamed,
        '值=' + JSON.stringify(typed || ''));

      // ③ 真鼠标点「保存」，等绿色 notice。
      const submit = await clickWithScript(cdp, `
        const form = document.querySelector('form.settings-form');
        if (!form) return { missing: '没有预设表单' };
        const button = form.querySelector('button.primary');
        if (!button) return { missing: '表单里没有保存按钮' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '',
          label: (button.textContent || '').trim() };`);
      add('真鼠标点「保存」：按钮命中自己', submit.ok,
        submit.ok ? '按钮=' + JSON.stringify(submit.spot.label) : submit.detail);
      let noticed = '';
      if (submit.ok) {
        for (let attempt = 0; attempt < 40; attempt += 1) {
          noticed = (await feedback()) || '';
          if (/已保存|已更新|Saved|saved/.test(noticed)) break;
          await sleep(150);
        }
      }
      add('保存后出现「已保存」类 notice', /已保存|已更新|Saved|saved/.test(noticed || ''),
        JSON.stringify(noticed || '（没有 .settings-feedback）'));

      // ④ 刷新页面（列表真从后端重取），新名字必须还在。
      await cdp.send('Page.navigate', { url: keys.base + '/settings?tab=presets' });
      await sleep(700);
      await waitForDom(cdp);
      let persisted = false;
      for (let attempt = 0; attempt < 40 && !persisted; attempt += 1) {
        persisted = await evaluate(cdp, `(() => {
          const names = [...document.querySelectorAll('[data-preset-id] strong')].map(node => (node.textContent || '').trim());
          return names.includes(${JSON.stringify('E2E 预设 ' + String(Date.now()).slice(-6))}) || names.some(name => name.startsWith('E2E 预设'));
        })()`) === true;
        if (!persisted) await sleep(150);
      }
      add('刷新后新名字仍在列表里（落库生效）', persisted,
        '刷新后找不到以「E2E 预设」开头的行');

      // 收尾（尽力而为，不作断言）：把预设名改回原样，别在真库里留下 E2E 痕迹。
      if (edit.spot.presetId && edit.spot.name && edit.spot.name !== renamed) {
        try {
          await fetch(keys.base + '/api/presets/' + encodeURIComponent(edit.spot.presetId), {
            method: 'PATCH',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ name: edit.spot.name }),
          });
        } catch {
          // 恢复失败不影响断言：下一轮会把「E2E 预设 …」当作第一行继续改。
        }
      }
      return checks;
    },
  },
  {
    // 聊天页「套用预设」：会话头按钮 → 浮层 → 点一条 → notice + `预设 · <name>` 徽标 + meta.presetId。
    key: 'chat-presets',
    path: chatPathFor(keys.cmdSession),
    title: '聊天页 · 套用预设',
    timeout: 25000,
    before: ({ base }) => seedPreset(base),
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const button = document.querySelector('.preset-trigger');
      add('会话头有「套用预设」按钮且可用',
        !!button && !button.disabled && (button.textContent || '').includes('套用预设'),
        button ? 'disabled=' + button.disabled + ' · 文案=' + JSON.stringify((button.textContent || '').trim()) : '没有 .preset-trigger');
      return { checks };
    })()`,
    after: async ({ cdp }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const waitFor = async (script, tries = 40, gap = 150) => {
        for (let attempt = 0; attempt < tries; attempt += 1) {
          const value = await evaluate(cdp, script);
          if (value) return value;
          await sleep(gap);
        }
        return 0;
      };
      const escape = async () => {
        for (const phase of ['rawKeyDown', 'keyUp']) {
          await cdp.send('Input.dispatchKeyEvent', { type: phase, key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27 });
        }
      };

      const opened = await clickWithScript(cdp, `
        const button = document.querySelector('.preset-trigger');
        if (!button) return { missing: '没有 .preset-trigger' };
        if (button.disabled) return { missing: '「套用预设」按钮被禁用' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      add('真鼠标点开会话头的「套用预设」浮层', opened.ok, opened.ok ? '命中按钮' : opened.detail);
      if (!opened.ok) return checks;

      const listed = await waitFor(`(() => {
        const menu = document.querySelector('.preset-menu');
        return menu ? menu.querySelectorAll('.preset-option').length : 0;
      })()`);
      add('浮层列出预设条目', listed > 0, listed > 0 ? listed + ' 条' : '没有 .preset-option（后端 /api/presets 未落地时就会这样）');

      if (!listed) {
        const empty = await evaluate(cdp, `(() => {
          const node = document.querySelector('.preset-menu-empty');
          const link = document.querySelector('.preset-menu-link');
          return { text: node ? (node.textContent || '').trim() : '', href: link ? link.getAttribute('href') || '' : '' };
        })()`);
        add('空态给出「去设置建一个」的指引与链接',
          !!empty && empty.text.includes('设置') && empty.href.includes('tab=presets'),
          JSON.stringify(empty || {}));
        const open = await evaluate(cdp, "!!document.querySelector('.preset-menu')");
        await escape();
        const closed = await waitFor("(() => !document.querySelector('.preset-menu'))()", 20, 100);
        add('Escape 关闭浮层', !!open && !!closed, '关前=' + open + ' · 关后=' + (closed ? '已关' : '还在'));
        return checks;
      }

      const pick = await clickWithScript(cdp, `
        const menu = document.querySelector('.preset-menu');
        if (!menu) return { missing: '浮层不在' };
        const option = menu.querySelector('.preset-option');
        if (!option) return { missing: '浮层里没有预设条目' };
        const rect = option.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        const strong = option.querySelector('strong');
        return { x, y, inside: !!hit && (option === hit || option.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '',
          name: strong ? (strong.textContent || '').trim() : '',
          presetId: option.getAttribute('data-preset-id') || '' };`);
      add('真鼠标点一条预设', pick.ok,
        pick.ok ? '点的是 ' + JSON.stringify(pick.spot.name) + '（' + pick.spot.presetId + '）' : pick.detail);
      if (!pick.ok) return checks;

      // 0.71.0 起点条目只开「套用预设预览」弹窗（GET .../preview 不落库），真正写会话要点「确认套用」：
      // 所以这里先等弹窗把差异算完，再用真鼠标点确认，后面「徽标 + toast」的断言才有东西可等。
      const previewDialog = await waitFor(`(() => {
        const node = document.querySelector('div[role=dialog][aria-label="套用预设预览"]');
        if (!node) return 0;
        if (node.querySelector('.preset-preview-loading')) return 0;
        const confirm = node.querySelector('[data-preset-confirm]');
        return confirm ? node.querySelectorAll('[data-preset-change]').length + 1 : 0;
      })()`, 60, 150);
      add('点条目后出现「套用预设预览」弹窗（预览已就绪）', previewDialog > 0,
        previewDialog ? '差异行数 ' + (previewDialog - 1) : '等不到预览弹窗');
      if (!previewDialog) return checks;

      const applyClick = await clickWithScript(cdp, `
        const node = document.querySelector('div[role=dialog][aria-label="套用预设预览"]');
        if (!node) return { missing: '预览弹窗不在' };
        const button = node.querySelector('[data-preset-confirm]');
        if (!button) return { missing: '弹窗里没有 [data-preset-confirm]' };
        if (button.disabled) return { missing: '「确认套用」被禁用' };
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (button === hit || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      add('真鼠标点「确认套用」', applyClick.ok, applyClick.ok ? '命中确认按钮' : applyClick.detail);
      if (!applyClick.ok) return checks;

      // 徽标在「会话本来就带着 meta.presetId」时导航后立刻就在，而 notice 要等套用响应 ——
      // 所以不能拿徽标当「响应到了」的信号，必须等 toast 里真的出现「套用」再断言。
      const applied = await waitFor(`(() => {
        const badge = document.querySelector('.convo-preset-badge');
        if (!badge) return 0;
        const toast = document.querySelector('.toast');
        const text = (badge.textContent || '').replace(/\\s+/g, ' ').trim();
        const note = toast ? (toast.textContent || '').replace(/\\s+/g, ' ').trim() : '';
        if (!note.includes('套用')) return 0;
        return { text, id: badge.getAttribute('data-preset-id') || '', toast: note };
      })()`);
      add('套用后会话头出现「预设 · <name>」徽标',
        !!applied && applied.text.startsWith('预设 ·'),
        applied ? JSON.stringify(applied.text) + ' · data-preset-id=' + applied.id : '等不到 .convo-preset-badge');
      // 后端 notice 形如「已套用「代码审查」：人设、工具白名单 1 个」，mock 是「已套用预设「X」」，
      // 两者唯一的重合词是「套用」，所以这里只认它。
      add('套用后出现 notice 提示（.toast）', !!applied && (applied.toast || '').includes('套用'),
        applied ? JSON.stringify(applied.toast || '') : '没有 .toast');

      // 徽标只是投影：真正生效的证据是后端会话上的 meta.presetId。
      const sessionId = await evaluate(cdp, "new URLSearchParams(location.search).get('session') || ''");
      if (sessionId) {
        try {
          const response = await fetch(keys.base + '/api/sessions/' + encodeURIComponent(sessionId));
          const body = await response.json();
          const meta = body && body.meta && typeof body.meta === 'object' ? body.meta : {};
          add('后端会话 meta.presetId 已写入', meta.presetId === pick.spot.presetId,
            'meta.presetId=' + JSON.stringify(meta.presetId || '') + ' · 期望 ' + JSON.stringify(pick.spot.presetId));
        } catch (error) {
          add('后端会话 meta.presetId 已写入', false, '读取会话失败：' + error.message);
        }
      } else {
        add('后端会话 meta.presetId 已写入', false, 'URL 里没有 ?session=，无法定位会话（请带 --cmd-session 跑）');
      }
      return checks;
    },
  },
  {
    // 「套用预设」改成先看差异再确认：点条目 → GET .../preset/{id}/preview（**不落库**）→ 弹窗列
    // `label` 与 `before → after` → 点「确认套用」才 POST .../preset 写会话。
    // 组间顺序：前面的 `chat-presets` 已经往共享会话写过 meta.presetId，而清它的接口并不存在，
    // 所以播种阶段用 POST /api/sessions 现建一条干净会话，再把它的 id 拼进 path（见运行器对函数式 path 的支持）。
    key: 'chat-preset-preview',
    path: seed => chatPathFor(seed && seed.sessionId ? seed.sessionId : ''),
    title: '聊天页 · 套用预设预览',
    timeout: 25000,
    before: async ({ base }) => {
      const preset = await seedPreviewPreset(base);
      try {
        const response = await fetch(`${base}/api/sessions`, {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({}),
        });
        const body = await response.json().catch(() => null);
        return { ...preset, sessionId: (body && body.id) || '', sessionStatus: response.status, sessionOk: response.ok };
      } catch (error) {
        // 旧二进制没这条路由时，让断言按「URL 里没有 ?session=」红，不要把整趟跑挂掉。
        return { ...preset, sessionId: '', sessionError: String(error) };
      }
    },
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const button = document.querySelector('.preset-trigger');
      add('会话头有「套用预设」按钮且可用',
        !!button && !button.disabled,
        button ? 'disabled=' + button.disabled : '没有 .preset-trigger');
      add('URL 钉在本组新会话上', !!new URLSearchParams(location.search).get('session'),
        location.search || '（没有 ?session=）');
      return { checks };
    })()`,
    after: async ({ cdp, seed }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const waitFor = async (script, tries = 40, gap = 150) => {
        for (let attempt = 0; attempt < tries; attempt += 1) {
          const value = await evaluate(cdp, script);
          if (value) return value;
          await sleep(gap);
        }
        return 0;
      };
      const escape = async () => {
        for (const phase of ['rawKeyDown', 'keyUp']) {
          await cdp.send('Input.dispatchKeyEvent', { type: phase, key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27 });
        }
      };
      // 会话上的真值：徽标只是投影，预览有没有落库只有 GET /api/sessions/{id} 说了算。
      const readMeta = async sessionId => {
        const response = await fetch(keys.base + '/api/sessions/' + encodeURIComponent(sessionId));
        if (!response.ok) throw new Error('HTTP ' + response.status);
        const body = await response.json();
        const meta = body && body.meta && typeof body.meta === 'object' && !Array.isArray(body.meta) ? body.meta : {};
        return { presetId: typeof meta.presetId === 'string' ? meta.presetId : '', skills: Array.isArray(meta.skills) ? meta.skills : [] };
      };
      const presetId = seed && seed.id ? String(seed.id) : '';
      add('播种：预设与干净会话都就位', !!presetId && !!seed && !!seed.sessionId,
        presetId ? '预设 ' + presetId + ' · 会话 ' + JSON.stringify(seed.sessionId) : JSON.stringify(seed || {}));
      const sessionId = await evaluate(cdp, "new URLSearchParams(location.search).get('session') || ''");
      if (!sessionId) {
        add('能定位本组会话', false, 'URL 里没有 ?session=，无法验证后端是否被预览写脏');
        return checks;
      }
      let baseline;
      try {
        baseline = await readMeta(sessionId);
        add('预览前会话没有 presetId', !baseline.presetId, 'meta.presetId=' + JSON.stringify(baseline.presetId));
      } catch (error) {
        add('预览前会话没有 presetId', false, '读取会话失败：' + error.message);
        baseline = { presetId: '__unknown__' };
      }

      const opened = await clickWithScript(cdp, `
        const button = document.querySelector('.preset-trigger');
        if (!button) return { missing: '没有 .preset-trigger' };
        if (button.disabled) return { missing: '「套用预设」按钮被禁用' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      add('真鼠标点开「套用预设」浮层', opened.ok, opened.ok ? '命中按钮' : opened.detail);
      if (!opened.ok) return checks;

      const listed = await waitFor(`(() => {
        const menu = document.querySelector('.preset-menu');
        return menu ? menu.querySelectorAll('.preset-option').length : 0;
      })()`);
      if (!listed) {
        add('浮层列出预设条目', false, '没有 .preset-option（后端 /api/presets 未落地时就会这样）');
        return checks;
      }
      add('浮层列出预设条目', true, listed + ' 条');

      // 真鼠标点「播种出来的那一条」，别碰别的预设：断言里的 presetId 就是它。
      const pick = await clickWithScript(cdp, `
        const menu = document.querySelector('.preset-menu');
        if (!menu) return { missing: '浮层不在' };
        const option = menu.querySelector('.preset-option[data-preset-id=' + ${JSON.stringify(JSON.stringify(presetId))} + ']');
        if (!option) return { missing: '浮层里没有 data-preset-id=' + ${JSON.stringify(presetId)} };
        const rect = option.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (option === hit || option.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      add('真鼠标点一条预设', pick.ok, pick.ok ? '点了 data-preset-id=' + presetId : pick.detail);
      if (!pick.ok) return checks;

      // 弹窗先出「正在算差异…」，等它消失才算预览到手；rows/text 一起取，避免多次 evaluate 之间状态漂移。
      const dialog = await waitFor(`(() => {
        const node = document.querySelector('div[role=dialog][aria-label="套用预设预览"]');
        if (!node) return 0;
        const loading = node.querySelector('.preset-preview-loading');
        if (loading) return 0;
        const rows = [...node.querySelectorAll('[data-preset-change]')];
        return {
          rows: rows.length,
          fields: rows.map(row => row.getAttribute('data-preset-change') || ''),
          text: (node.textContent || '').replace(/\\s+/g, ' ').trim(),
          error: node.querySelector('.preset-preview-error') ? (node.querySelector('.preset-preview-error').textContent || '').trim() : '',
          confirm: !!node.querySelector('[data-preset-confirm]'),
          labels: rows.map(row => (row.querySelector('.preset-preview-field') ? row.querySelector('.preset-preview-field').textContent : '') || ''),
        };
      })()`, 60, 150);
      add('点条目后出现 [role=dialog][aria-label="套用预设预览"]', !!dialog, dialog ? '已出现' : '等不到预览弹窗');
      if (!dialog) {
        add('弹窗内列出至少 1 行 [data-preset-change]', false, '弹窗没出现');
        return checks;
      }
      add('弹窗内列出至少 1 行 [data-preset-change]', dialog.rows >= 1,
        dialog.rows + ' 行 · ' + JSON.stringify(dialog.fields));
      add('弹窗文案含「将套用」或「会改」',
        dialog.text.includes('将套用') || dialog.text.includes('会改'),
        dialog.error ? '弹窗报错：' + dialog.error : JSON.stringify(dialog.text.slice(0, 160)));
      // 只钉「人设 + 技能白名单」：真实后端上预设不指定模型/供应商时模型跟随会话，
      // preview 会如实给出 0 行模型差异，硬钉「模型」行会变成一条伪红的断言。
      add('差异覆盖 人设与技能白名单两类',
        ['personaId', 'skills'].every(field => dialog.fields.includes(field)),
        JSON.stringify(dialog.fields));
      add('弹窗底部有「确认套用」', dialog.confirm, dialog.confirm ? '有 [data-preset-confirm]' : '没有确认按钮');

      // 预览不落库：此时后端会话必须还是原来的样子。
      try {
        const during = await readMeta(sessionId);
        add('预览阶段后端会话未被写入',
          during.presetId === baseline.presetId,
          'meta.presetId=' + JSON.stringify(during.presetId) + ' · 预览前 ' + JSON.stringify(baseline.presetId));
      } catch (error) {
        add('预览阶段后端会话未被写入', false, '读取会话失败：' + error.message);
      }

      // 确认才真写：真鼠标点 [data-preset-confirm]。
      const confirm = await clickWithScript(cdp, `
        const node = document.querySelector('div[role=dialog][aria-label="套用预设预览"]');
        if (!node) return { missing: '弹窗不在' };
        const button = node.querySelector('[data-preset-confirm]');
        if (!button) return { missing: '弹窗里没有 [data-preset-confirm]' };
        if (button.disabled) return { missing: '「确认套用」被禁用：' + JSON.stringify((button.textContent || '').trim()) };
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (button === hit || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      add('真鼠标点「确认套用」', confirm.ok, confirm.ok ? '命中确认按钮' : confirm.detail);
      if (!confirm.ok) return checks;

      const applied = await waitFor(`(() => {
        const node = document.querySelector('div[role=dialog][aria-label="套用预设预览"]');
        const badge = document.querySelector('.convo-preset-badge');
        if (node || !badge) return 0;
        const toast = document.querySelector('.toast');
        return {
          id: badge.getAttribute('data-preset-id') || '',
          text: (badge.textContent || '').replace(/\\s+/g, ' ').trim(),
          toast: toast ? (toast.textContent || '').replace(/\\s+/g, ' ').trim() : '',
        };
      })()`, 60, 150);
      add('确认后弹窗关闭', !!applied, applied ? '弹窗已关' : '弹窗还在（套用可能失败，弹窗内会显示错误）');
      add('会话头出现 .convo-preset-badge 且指向该预设',
        !!applied && applied.id === presetId,
        applied ? 'data-preset-id=' + JSON.stringify(applied.id) + ' · 文案=' + JSON.stringify(applied.text) : '没有徽标');
      add('套用后出现 notice 提示（.toast）', !!applied && applied.toast.includes('套用'),
        applied ? JSON.stringify(applied.toast) : '没有 .toast');
      try {
        const after = await readMeta(sessionId);
        add('确认后后端会话 meta.presetId 等于该预设', after.presetId === presetId,
          'meta.presetId=' + JSON.stringify(after.presetId) + ' · 期望 ' + JSON.stringify(presetId));
      } catch (error) {
        add('确认后后端会话 meta.presetId 等于该预设', false, '读取会话失败：' + error.message);
      }

      // 第二遍：改动已生效，预览应该报「和当前会话一致」或干脆没有差异行。
      const again = await clickWithScript(cdp, `
        const button = document.querySelector('.preset-trigger');
        if (!button) return { missing: '没有 .preset-trigger' };
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      if (!again.ok) {
        add('第二遍：重开浮层并再点同一条预设', false, again.detail);
        return checks;
      }
      const relisted = await waitFor(`(() => {
        const menu = document.querySelector('.preset-menu');
        return menu ? menu.querySelectorAll('.preset-option').length : 0;
      })()`, 20, 100);
      const secondPick = relisted ? await clickWithScript(cdp, `
        const option = document.querySelector('.preset-menu .preset-option[data-preset-id=' + ${JSON.stringify(JSON.stringify(presetId))} + ']');
        if (!option) return { missing: '浮层里没有该预设' };
        const rect = option.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (option === hit || option.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`) : { ok: false, detail: '浮层没列出条目' };
      add('第二遍：重开浮层并再点同一条预设', secondPick.ok, secondPick.ok ? '已点' : secondPick.detail);
      if (!secondPick.ok) return checks;

      const same = await waitFor(`(() => {
        const node = document.querySelector('div[role=dialog][aria-label="套用预设预览"]');
        if (!node) return 0;
        if (node.querySelector('.preset-preview-loading')) return 0;
        const rows = node.querySelectorAll('[data-preset-change]').length;
        const empty = node.querySelector('[data-preset-empty]');
        const text = (node.textContent || '').replace(/\\s+/g, ' ').trim();
        return { rows, text, empty: empty ? (empty.textContent || '').trim() : '' };
      })()`, 40, 150);
      add('第二遍：改动已生效时显示「和当前会话一致」或差异为空',
        !!same && (same.rows === 0 || same.empty.includes('和当前会话一致') || same.text.includes('和当前会话一致')),
        same ? '行数=' + same.rows + ' · ' + JSON.stringify(same.empty || same.text.slice(0, 120)) : '第二个弹窗没出现');

      // 收尾：Escape 关弹窗，焦点回到「套用预设」按钮。
      await escape();
      const closed = await waitFor(`(() => {
        if (document.querySelector('div[role=dialog][aria-label="套用预设预览"]')) return 0;
        const trigger = document.querySelector('.preset-trigger');
        return trigger ? { focused: document.activeElement === trigger } : { focused: false };
      })()`, 30, 100);
      add('Escape 关闭预览弹窗且焦点回到「套用预设」', !!closed && closed.focused,
        closed ? '弹窗已关 · 焦点回按钮=' + closed.focused : '弹窗还在');
      return checks;
    },
  },
  {
    // 聊天页「会话技能白名单」：会话头按钮 → 浮层逐个技能勾选 → 保存 = PATCH /api/sessions/{id} 的 skills；
    // 全不勾提交 [] → 后端把 meta.skills 键删掉（= 不限）。Escape 关闭且焦点回按钮。
    // 断言只用后端真值（GET /api/sessions/{id}），避免拿按钮文案自证。
    key: 'chat-session-skills',
    path: chatPathFor(keys.cmdSession),
    title: '聊天页 · 会话技能白名单',
    timeout: 30000,
    before: async ({ base }) => {
      const first = await seedSkill(base);
      const second = await seedSkill(base, 'e2e-skill-2');
      // 归零：本组按「先勾一个」推进，若前面的组给这个会话留过白名单，点一下只会把已勾的那条取消掉。
      let reset = 'skipped（没带 --cmd-session）';
      if (keys.cmdSession) {
        try {
          const response = await fetch(`${base}/api/sessions/${encodeURIComponent(keys.cmdSession)}`, {
            method: 'PATCH', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ skills: [] }),
          });
          reset = response.ok ? 'ok' : `HTTP ${response.status}`;
        } catch (error) { reset = String(error); }
      }
      return { first, second, reset };
    },
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const trigger = document.querySelector('button[data-session-skills]');
      add('会话头有技能白名单按钮且文案含「技能」',
        !!trigger && (trigger.textContent || '').includes('技能'),
        trigger ? 'disabled=' + trigger.disabled + ' · 文案=' + JSON.stringify((trigger.textContent || '').trim()) : '没有 button[data-session-skills]');
      return { checks };
    })()`,
    after: async ({ cdp, seed }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const dialog = `${DIALOG_SELECTOR}`;
      const waitFor = async (script, tries = 40, gap = 150) => {
        for (let attempt = 0; attempt < tries; attempt += 1) {
          const value = await evaluate(cdp, script);
          if (value) return value;
          await sleep(gap);
        }
        return 0;
      };
      const escape = async () => {
        for (const phase of ['rawKeyDown', 'keyUp']) {
          await cdp.send('Input.dispatchKeyEvent', { type: phase, key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27 });
        }
      };
      const triggerText = () => evaluate(cdp, "(() => { const b = document.querySelector('button[data-session-skills]'); return b ? (b.textContent || '').replace(/\\s+/g, ' ').trim() : ''; })()");
      // 真值从后端取：按钮文案只是投影，meta.skills 才是契约。
      const readSession = async () => {
        const sessionId = await evaluate(cdp, "new URLSearchParams(location.search).get('session') || ''");
        if (!sessionId) return { error: 'URL 里没有 ?session=，定位不到会话（请带 --cmd-session 跑）' };
        try {
          const response = await fetch(keys.base + '/api/sessions/' + encodeURIComponent(sessionId));
          const body = await response.json();
          const meta = body && body.meta && typeof body.meta === 'object' && !Array.isArray(body.meta) ? body.meta : {};
          return {
            skills: Array.isArray(meta.skills) ? meta.skills.slice() : null,
            hasKey: Object.prototype.hasOwnProperty.call(meta, 'skills'),
            raw: meta.skills,
          };
        } catch (error) { return { error: '读取会话失败：' + error.message }; }
      };
      /** 点会话头的技能按钮；顺带做命中测试，被挡住就有话说。 */
      const openPopover = async label => {
        const opened = await clickWithScript(cdp, `
          const button = document.querySelector('button[data-session-skills]');
          if (!button) return { missing: '没有 button[data-session-skills]' };
          if (button.disabled) return { missing: '技能白名单按钮被禁用' };
          button.scrollIntoView({ block: 'center', inline: 'nearest' });
          const rect = button.getBoundingClientRect();
          const x = Math.round(rect.x + rect.width / 2);
          const y = Math.round(rect.y + rect.height / 2);
          const hit = document.elementFromPoint(x, y);
          return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
            hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
        add(label, opened.ok, opened.ok ? '命中按钮' : opened.detail);
        if (!opened.ok) return false;
        // 打开后浮层还要等 /api/skills 回来：保存按钮从「禁用（正在加载）」变回可用才算就绪，
        // 否则紧接着点勾选/保存会撞上加载态（见过串跑时被上游预设拖慢而误判）。
        const settled = await waitFor(`(() => {
          const box = document.querySelector('${dialog}');
          if (!box) return 0;
          const primary = box.querySelector('.session-skills-actions .button.primary');
          return !!primary && !primary.disabled;
        })()`, 60, 120);
        if (!settled) add(label + '：浮层里的「保存」按钮恢复可用', false, '浮层打开了但「保存」一直是禁用的（清单没读完）');
        return !!settled;
      };
      /** 勾选框得等清单渲染出来才存在：先轮询到位，再点。 */
      const tick = async (name, label) => {
        await waitFor(`(() => !!document.querySelector('input[data-session-skill="${name}"]'))()`, 40, 150);
        const picked = await clickWithScript(cdp, `
          const box = document.querySelector('input[data-session-skill="${name}"]');
          if (!box) return { missing: '没有 input[data-session-skill=${name}]' };
          box.scrollIntoView({ block: 'center', inline: 'nearest' });
          const rect = box.getBoundingClientRect();
          const x = Math.round(rect.x + rect.width / 2);
          const y = Math.round(rect.y + rect.height / 2);
          const hit = document.elementFromPoint(x, y);
          return { x, y, inside: !!hit && (hit === box || (hit.tagName === 'LABEL' && hit.contains(box)) || box.closest('label') === hit),
            hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
        add(label, picked.ok, picked.ok ? '命中勾选框' : picked.detail);
        return picked.ok;
      };
      const save = async label => {
        // 保存按钮可能还停在加载态：先等它可用，再按坐标点。
        await waitFor("(() => { const b = document.querySelector('.session-skills-actions .button.primary'); return !!b && !b.disabled; })()", 60, 120);
        const saved = await clickWithScript(cdp, `
          const button = document.querySelector('.session-skills-actions .button.primary');
          if (!button) return { missing: '浮层里没有「保存」按钮' };
          if (button.disabled) return { missing: '「保存」按钮被禁用：' + (button.textContent || '').trim() };
          const rect = button.getBoundingClientRect();
          const x = Math.round(rect.x + rect.width / 2);
          const y = Math.round(rect.y + rect.height / 2);
          const hit = document.elementFromPoint(x, y);
          return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
            hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '',
            text: (button.textContent || '').replace(/\\s+/g, ' ').trim() };`);
        add(label, saved.ok, saved.ok ? '按钮文案=' + JSON.stringify(saved.spot.text) : saved.detail);
        return saved.ok;
      };
      const closed = async () => waitFor(`(() => !document.querySelector('${dialog}'))()`, 40, 100);
      const checkedNow = name => waitFor(`(() => { const box = document.querySelector('input[data-session-skill="${name}"]'); return !!box && box.checked; })()`, 30, 100);

      add('技能播种完成', seed?.first?.ok !== false && seed?.second?.ok !== false,
        JSON.stringify({ first: seed?.first ?? null, second: seed?.second ?? null }));

      // 会话还在 hydrate 时按钮是禁用的（`disabled={!id}`），等它就绪再点，别拿骨架当结论。
      const armed = await waitFor("(() => { const b = document.querySelector('button[data-session-skills]'); return !!b && !b.disabled; })()", 80, 150);
      add('技能按钮已就绪（会话 hydrate 完成、可点）', !!armed,
        armed ? 'enabled=true' : '等不到可点的 button[data-session-skills]');

      // —— 第一轮：勾一个，保存，后端只剩这一条 ——
      if (!(await openPopover('真鼠标点开会话头的技能白名单浮层'))) return checks;
      // 清单要等 /api/skills 回来才渲染：一直轮询到勾选框够 2 个，别把「还在读」当「没有」。
      const listed = await waitFor(`(() => {
        const box = document.querySelector('${dialog}');
        if (!box) return 0;
        const count = box.querySelectorAll('input[data-session-skill]').length;
        if (count < 2) return 0;
        const note = box.querySelector('.session-skills-note');
        return { count,
          note: note ? (note.textContent || '').replace(/\\s+/g, ' ').trim() : '' };
      })()`, 60, 150);
      add('浮层以 role=dialog 出现且至少 2 个技能勾选框', !!listed && listed.count >= 2,
        listed ? listed.count + ' 个 · 说明=' + JSON.stringify(listed.note) : '等不到 ' + dialog);
      add('浮层顶部说明「不勾选 = 不限技能」', !!listed && listed.note.includes('不勾选'), listed ? JSON.stringify(listed.note) : '没有 .session-skills-note');
      if (!listed) return checks;

      await tick('e2e-skill', '真鼠标勾上 e2e-skill');
      const ticked = !!(await checkedNow('e2e-skill'));
      add('勾选框真的变成勾上', ticked, ticked ? 'checked=true' : '还是未勾');
      await save('点「保存」提交白名单');
      const shut1 = !!(await closed());
      add('保存成功后浮层关闭', shut1, shut1 ? '浮层已关' : '浮层还开着（保存多半失败了）');
      const afterFirst = await readSession();
      add("后端 meta.skills 恰为 ['e2e-skill']",
        !!afterFirst.skills && afterFirst.skills.length === 1 && afterFirst.skills[0] === 'e2e-skill',
        afterFirst.error || 'meta.skills=' + JSON.stringify(afterFirst.raw ?? null));
      const text1 = await triggerText();
      add('按钮文案变成「技能 1 项」', text1 === '技能 1 项', JSON.stringify(text1));

      // —— 第二轮：重开仍勾着；再勾第二个 → 提交按字母序的两个 ——
      if (!(await openPopover('再点开浮层'))) return checks;
      const stillChecked = !!(await checkedNow('e2e-skill'));
      add('重开浮层后 e2e-skill 仍勾着（初值读自 meta.skills）', stillChecked,
        stillChecked ? 'checked=true' : '没勾上，说明打开时没按会话现状初始化');
      await tick('e2e-skill-2', '真鼠标再勾一个 e2e-skill-2');
      await save('点「保存」提交两项');
      const shut2 = !!(await closed());
      add('第二次保存后浮层关闭', shut2, shut2 ? '浮层已关' : '浮层还开着');
      const afterSecond = await readSession();
      add("后端 meta.skills 按字母序为 ['e2e-skill','e2e-skill-2']",
        !!afterSecond.skills && JSON.stringify(afterSecond.skills) === JSON.stringify(['e2e-skill', 'e2e-skill-2']),
        afterSecond.error || 'meta.skills=' + JSON.stringify(afterSecond.raw ?? null));
      const text2 = await triggerText();
      add('按钮文案变成「技能 2 项」', text2 === '技能 2 项', JSON.stringify(text2));

      // —— 第三轮：全不勾 → 提交 [] → 键被移除 ——
      if (!(await openPopover('第三次点开浮层'))) return checks;
      await tick('e2e-skill', '取消勾选 e2e-skill');
      await tick('e2e-skill-2', '取消勾选 e2e-skill-2');
      await save('全不勾后点「保存」');
      const shut3 = !!(await closed());
      add('第三次保存后浮层关闭', shut3, shut3 ? '浮层已关' : '浮层还开着');
      const afterThird = await readSession();
      add('后端会话上 meta.skills 键已不存在（= 不限）', afterThird.hasKey === false,
        afterThird.error || ('hasKey=' + afterThird.hasKey + ' · meta.skills=' + JSON.stringify(afterThird.raw ?? null)));
      const text3 = await triggerText();
      add('按钮文案变回「技能不限」', text3 === '技能不限', JSON.stringify(text3));

      // —— 第四轮：Escape 关闭，焦点回按钮 ——
      if (!(await openPopover('第四次点开浮层（测 Escape）'))) return checks;
      const openedBeforeEscape = !!(await waitFor(`(() => !!document.querySelector('${dialog}'))()`, 30, 100));
      add('Escape 前浮层是开着的', openedBeforeEscape, openedBeforeEscape ? 'role=dialog 在' : '浮层没开');
      await escape();
      const shut4 = !!(await closed());
      add('Escape 关闭浮层', shut4, shut4 ? '浮层已关' : '浮层还在');
      const focused = await waitFor("(() => { const b = document.querySelector('button[data-session-skills]'); return !!b && document.activeElement === b; })()", 30, 100);
      add('关闭后焦点回到技能按钮', !!focused,
        focused ? 'activeElement = button[data-session-skills]' : 'activeElement = ' + JSON.stringify(await evaluate(cdp, "(() => { const a = document.activeElement; return a ? a.tagName + '.' + String(a.className || '') : ''; })()")));
      return checks;
    },
  },

  {
    // 新建会话时选预设：侧栏「新建对话」→ 小浮层（role=dialog）→ 键盘选预设 → 真鼠标点「创建」→
    // 会话头出现 `预设 · <name>` 徽标，且后端会话上 meta.presetId 非空。
    key: 'chat-new-session-preset',
    path: chatPathFor(keys.cmdSession),
    title: '聊天页 · 新建会话选预设',
    timeout: 25000,
    // 记下「创建之前有哪些会话」：这一组只该多出一条，靠集合差才能确定「刚建的那一条」，
    // 用 localStorage / ?session= 都会拿到别的组留下的会话。
    before: async ({ base }) => {
      const preset = await seedPreset(base);
      let knownIds = [];
      try {
        const response = await fetch(`${base}/api/sessions`);
        const body = await response.json();
        const rows = Array.isArray(body) ? body : (body && Array.isArray(body.items) ? body.items : []);
        knownIds = rows.map(row => (row && row.id ? String(row.id) : '')).filter(Boolean);
      } catch (error) {
        knownIds = [];
      }
      return { ...preset, knownIds };
    },
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const button = document.querySelector('.new-chat');
      add('侧栏「新建对话」按钮就位', !!button && (button.textContent || '').includes('新建对话'),
        button ? '文案=' + JSON.stringify((button.textContent || '').trim()) : '没有 .new-chat');
      add('打开前没有新建浮层', !document.querySelector('[role=dialog][aria-label="新建会话"]'));
      return { checks };
    })()`,
    after: async ({ cdp, seed }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const waitFor = async (script, tries = 40, gap = 150) => {
        for (let attempt = 0; attempt < tries; attempt += 1) {
          const value = await evaluate(cdp, script);
          if (value) return value;
          await sleep(gap);
        }
        return 0;
      };
      const dialogState = () => evaluate(cdp, `(() => {
        const dialog = document.querySelector('[role=dialog][aria-label="新建会话"]');
        if (!dialog) return null;
        const select = dialog.querySelector('select[aria-label="会话预设"]');
        const input = dialog.querySelector('input[aria-label="会话名称"]');
        return {
          options: select ? [...select.options].map(option => ({ value: option.value, text: (option.textContent || '').trim() })) : [],
          value: select ? select.value : '',
          focused: !!input && document.activeElement === input,
        };
      })()`);

      // ① 真鼠标点「新建对话」：不能直接建会话，得先弹浮层。
      const opened = await clickWithScript(cdp, `
        const button = document.querySelector('.new-chat');
        if (!button) return { missing: '没有 .new-chat' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      add('真鼠标点「新建对话」：按钮命中自己', opened.ok, opened.ok ? '命中按钮' : opened.detail);
      if (!opened.ok) return checks;

      // 浮层一出现就返回会读到「预设还没拉回来 / rAF 还没把焦点送进去」的中间态，所以分别等到位。
      const state = await waitFor(`(() => {
        const dialog = document.querySelector('[role=dialog][aria-label="新建会话"]');
        if (!dialog) return 0;
        const select = dialog.querySelector('select[aria-label="会话预设"]');
        if (!select || select.options.length < 2) return 0;
        return { options: [...select.options].map(option => ({ value: option.value, text: (option.textContent || '').trim() })) };
      })()`);
      const focusOk = state ? await waitFor(`(() => {
        const dialog = document.querySelector('[role=dialog][aria-label="新建会话"]');
        const input = dialog ? dialog.querySelector('input[aria-label="会话名称"]') : null;
        return !!input && document.activeElement === input;
      })()`, 30, 100) : false;
      add('点完出现浮层，role=dialog + aria-label=新建会话', !!state,
        state ? JSON.stringify(state.options.slice(0, 3).map(option => option.text)) : '等不到 [role=dialog][aria-label="新建会话"]');
      if (!state) return checks;
      add('打开时焦点进入标题输入框', !!focusOk, focusOk ? 'activeElement=会话名称' : '焦点不在标题输入框（30×100ms 内没等到）');
      add('预设下拉首项是「不用预设」', !!state.options[0] && state.options[0].text === '不用预设' && state.options[0].value === '',
        '首项=' + JSON.stringify(state.options[0] ? state.options[0].text : ''));
      const listed = state.options.filter(option => option.value);
      add('预设下拉有 ≥1 个非「不用预设」的项', listed.length >= 1,
        listed.length + ' 项 · ' + JSON.stringify(listed.slice(0, 3).map(option => option.text)));

      // ② 真键盘 Escape 关闭：焦点必须回到「新建对话」按钮，再点开继续走创建。
      for (const phase of ['rawKeyDown', 'keyUp']) {
        await cdp.send('Input.dispatchKeyEvent', { type: phase, key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27 });
      }
      const escaped = await waitFor(`(() => !document.querySelector('[role=dialog][aria-label="新建会话"]'))()`, 20, 100);
      add('Escape 关闭新建浮层', !!escaped, escaped ? '已关闭' : '浮层还开着');
      const focusBack = await waitFor(`(() => {
        const button = document.querySelector('.new-chat');
        return !!button && document.activeElement === button;
      })()`, 20, 100);
      add('关闭后焦点回到「新建对话」按钮', !!focusBack, focusBack ? 'activeElement=.new-chat' : '焦点没回按钮');
      const reopened = escaped ? await clickWithScript(cdp, `
        const button = document.querySelector('.new-chat');
        if (!button) return { missing: '没有 .new-chat' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`) : { ok: false, detail: '浮层没关掉，没法重新点开' };
      if (!reopened.ok) { add('再次点开新建浮层', false, reopened.detail); return checks; }
      const back = await waitFor(`(() => {
        const dialog = document.querySelector('[role=dialog][aria-label="新建会话"]');
        return !!dialog && !!dialog.querySelector('select[aria-label="会话预设"]');
      })()`, 20, 100);
      add('再次点开：浮层与预设下拉都回来了', !!back, back ? '已打开' : '重新点开失败');
      if (!back) return checks;

      // ③ 键盘选中一条预设：原生 select 上 ArrowDown 会真正改选中项并触发 change。
      await evaluate(cdp, `(() => {
        const select = document.querySelector('[role=dialog][aria-label="新建会话"] select[aria-label="会话预设"]');
        if (select) select.focus();
      })()`);
      for (const phase of ['rawKeyDown', 'keyUp']) {
        await cdp.send('Input.dispatchKeyEvent', { type: phase, key: 'ArrowDown', code: 'ArrowDown', windowsVirtualKeyCode: 40, nativeVirtualKeyCode: 40 });
      }
      const picked = await waitFor(`(() => {
        const select = document.querySelector('[role=dialog][aria-label="新建会话"] select[aria-label="会话预设"]');
        if (!select || !select.value) return 0;
        const option = select.selectedOptions[0];
        return { value: select.value, text: option ? (option.textContent || '').trim() : '' };
      })()`, 20, 100);
      add('键盘选中一条预设（下拉值非空）', !!picked,
        picked ? JSON.stringify(picked.text) + '（' + picked.value + '）' : 'ArrowDown 之后 select.value 仍是空');

      // ③ 真鼠标点「创建」：走 onCreate/onSelect 那条路，浮层关掉、会话头挂上徽标。
      const created = await clickWithScript(cdp, `
        const dialog = document.querySelector('[role=dialog][aria-label="新建会话"]');
        if (!dialog) return { missing: '浮层不在' };
        const button = [...dialog.querySelectorAll('button')].find(node => (node.textContent || '').trim() === '创建');
        if (!button) return { missing: '浮层里没有「创建」按钮' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      add('真鼠标点「创建」：按钮命中自己', created.ok, created.ok ? '命中创建按钮' : created.detail);
      if (!created.ok) return checks;

      const closed = await waitFor(`(() => !document.querySelector('[role=dialog][aria-label="新建会话"]'))()`, 30, 100);
      add('创建成功后浮层关闭', !!closed, closed ? '已关闭' : '浮层还开着（创建失败会在浮层里留红字）');
      const result = await waitFor(`(() => {
        const badge = document.querySelector('.convo-preset-badge');
        if (!badge) return 0;
        return { text: (badge.textContent || '').replace(/\\s+/g, ' ').trim(), id: badge.getAttribute('data-preset-id') || '' };
      })()`, 60, 150);
      add('会话头出现「预设 · <name>」徽标', !!result && result.text.startsWith('预设 ·'),
        result ? JSON.stringify(result.text) : '等不到 .convo-preset-badge（新会话没被 store 收养或 presetId 丢了）');
      add('徽标的 data-preset-id 非空', !!result && !!result.id, result ? 'data-preset-id=' + JSON.stringify(result.id) : '没有徽标');

      // ④ 徽标只是投影：后端会话上的 meta.presetId 才是证据。
      // 只认「这一组刚建出来的那一条」：集合差 + 预设 id 双重过滤。别的组留下的会话即使
      // 带 presetId 也不能算，否则断言会在错的会话上比对的错的值（曾经就这么红过）。
      let sessionId = '';
      let diffNote = '';
      try {
        const response = await fetch(keys.base + '/api/sessions');
        const body = await response.json();
        const rows = Array.isArray(body) ? body : (body && Array.isArray(body.items) ? body.items : []);
        const known = Array.isArray(seed && seed.knownIds) ? seed.knownIds : [];
        const fresh = rows.filter(row => row && row.id && !known.includes(String(row.id)));
        const hit = fresh.find(row => row.meta && typeof row.meta === 'object' && row.meta.presetId === picked.value)
          || (fresh.length === 1 ? fresh[0] : null);
        sessionId = hit ? String(hit.id) : '';
        diffNote = `列表 ${rows.length} 条 · 创建前 ${known.length} 条 · 新增 ${fresh.length} 条`
          + ` · 带该预设的新增 ${fresh.filter(row => row.meta && row.meta.presetId === picked.value).length} 条`
          + ` · 新增 id ${JSON.stringify(fresh.map(row => row.id))}`;
      } catch (error) {
        sessionId = '';
        diffNote = '读会话列表失败：' + error.message;
      }
      if (!sessionId) {
        add('后端会话 meta.presetId 非空', false, '定位不到刚建的会话（' + (diffNote || '列表里没有新增会话') + '）');
        return checks;
      }
      try {
        const response = await fetch(keys.base + '/api/sessions/' + encodeURIComponent(sessionId));
        const body = await response.json();
        const meta = body && body.meta && typeof body.meta === 'object' ? body.meta : {};
        add('后端会话 meta.presetId 非空', !!meta.presetId,
          'meta.presetId=' + JSON.stringify(meta.presetId || '') + ' · 会话=' + sessionId);
        if (picked && result) {
          add('后端 meta.presetId 与所选预设一致', meta.presetId === picked.value || meta.presetId === result.id,
            'meta.presetId=' + JSON.stringify(meta.presetId || '') + ' · 选中=' + picked.value + ' · 徽标=' + result.id);
        }
      } catch (error) {
        add('后端会话 meta.presetId 非空', false, '读取会话失败：' + error.message);
      }
      return checks;
    },
  },
  {
    // 会话预设生命周期（设置页）：复制第一行 → 「副本」行出现；导出 → Browser.downloadWillBegin；
    // 导入 → DOM.setFileInputFiles 喂临时 JSON → 列表多一行 + notice。
    // 0.69 追加：技能白名单 —— 播种技能 → 勾选保存 → 行详情 1 项 → 再编辑仍勾 → 导出导入仍 1 项。
    key: 'settings-preset-lifecycle',
    path: '/settings?tab=presets',
    title: '设置页 · 预设复制/导出/导入 + 技能白名单',
    timeout: 45000,
    before: async ({ base }) => {
      const preset = await seedPreset(base);
      const skill = await seedSkill(base);
      return { ...preset, skill };
    },
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const rows = document.querySelectorAll('[data-preset-id]').length;
      add('预设列表已加载（≥1 行）', rows >= 1, rows + ' 行');
      add('每行带「复制」与「导出」按钮',
        !!document.querySelector('[data-preset-duplicate]') && !!document.querySelector('[data-preset-export]'),
        '复制=' + !!document.querySelector('[data-preset-duplicate]') + ' · 导出=' + !!document.querySelector('[data-preset-export]'));
      add('面板顶部有「导入预设…」按钮与隐藏 file input',
        !!document.querySelector('[data-preset-import]') && !!document.querySelector('input[data-preset-import-input]'),
        '按钮=' + !!document.querySelector('[data-preset-import]') + ' · input=' + !!document.querySelector('input[data-preset-import-input]'));
      return { checks };
    })()`,
    after: async ({ cdp, downloads, behaviorError, seed }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const waitFor = async (script, tries = 40, gap = 150) => {
        for (let attempt = 0; attempt < tries; attempt += 1) {
          const value = await evaluate(cdp, script);
          if (value) return value;
          await sleep(gap);
        }
        return 0;
      };
      const feedback = async () => evaluate(cdp, `(() => {
        const nodes = [...document.querySelectorAll('.settings-feedback')];
        return nodes.map(node => (node.textContent || '').replace(/\\s+/g, ' ').trim()).filter(Boolean).join(' | ');
      })()`);
      const rows = () => evaluate(cdp, `[...document.querySelectorAll('[data-preset-id]')].map(node => ({
        id: node.getAttribute('data-preset-id') || '',
        name: (node.querySelector('strong') ? (node.querySelector('strong').textContent || '') : '').trim(),
      }))`);

      // ① 复制第一行。
      const beforeRows = await rows();
      const dup = await clickWithScript(cdp, `
        const button = document.querySelector('[data-preset-duplicate]');
        if (!button) return { missing: '列表里没有「复制」按钮' };
        const row = button.closest('[data-preset-id]');
        if (row) row.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        const strong = row ? row.querySelector('strong') : null;
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '',
          name: strong ? (strong.textContent || '').trim() : '' };`);
      add('真鼠标点第一行「复制」：按钮命中自己', dup.ok, dup.ok ? '命中按钮（行=' + JSON.stringify(dup.spot.name) + '）' : dup.detail);
      if (!dup.ok) return checks;

      let copied = 0;
      let copyFeedback = '';
      for (let attempt = 0; attempt < 50 && !copied; attempt += 1) {
        const list = await rows();
        copied = list.find(item => item.name.includes('副本')) ?? 0;
        copyFeedback = await feedback();
        if (!copied) await sleep(150);
      }
      add('复制后列表出现「原名 副本」行', !!copied,
        copied ? JSON.stringify(copied.name) + '（' + copied.id + '）· 行数 ' + beforeRows.length + ' → ' + (await rows()).length
          : '没有含「副本」的行 · 反馈=' + JSON.stringify(copyFeedback || ''));
      add('复制后出现复制结果 notice（.settings-feedback）', /复制|副本/.test(copyFeedback || ''),
        JSON.stringify(copyFeedback || '（没有 .settings-feedback）'));

      // ② 导出：记 mark → 点「导出」→ 断言 Browser.downloadWillBegin 推来的文件名。
      const mark = downloads.length;
      const exp = await clickWithScript(cdp, `
        const button = document.querySelector('[data-preset-export]');
        if (!button) return { missing: '列表里没有「导出」按钮' };
        const row = button.closest('[data-preset-id]');
        if (row) row.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      add('真鼠标点「导出」：按钮命中自己', exp.ok, exp.ok ? '命中按钮' : exp.detail);
      if (exp.ok) {
        const asked = await confirmPresetExportIfAsked(cdp);
        if (asked.asked) add('导出浮层（该预设带技能）已确认', asked.ok, asked.ok ? '命中确认按钮' : asked.detail);
      }
      let download = null;
      if (exp.ok) {
        for (let attempt = 0; attempt < 50 && !download; attempt += 1) {
          download = downloads.slice(mark).find(item => /^lumen-preset-.*\.json$/.test(item.suggestedFilename ?? '')) ?? null;
          if (!download) await sleep(120);
        }
      }
      add('导出触发下载：文件名 lumen-preset-*.json', !!download,
        download ? 'suggestedFilename=' + download.suggestedFilename
          : '8 秒内没有 Browser.downloadWillBegin' + (behaviorError ? ' · ' + behaviorError : ''));

      // ③ 导入：临时 JSON 落到 tmpdir，再用 DOM.setFileInputFiles 直接喂隐藏 input。
      const stamp = String(Date.now()).slice(-6);
      const importName = 'E2E 导入 ' + stamp;
      const importFile = join(tmpdir(), `lumen-preset-e2e-${stamp}.json`);
      writeFileSync(importFile, JSON.stringify({
        format: 'lumen-preset/1',
        exportedAt: new Date().toISOString(),
        preset: {
          name: importName, description: 'e2e 导入用', systemPrompt: '你是 e2e 导入的预设',
          temperature: 0.5, topP: 0.95, maxTokens: 1024, approval: 'ask',
          allowedTools: [], memoryScope: 'session', timeAwareness: true, autoCompact: true,
        },
      }, null, 2));
      let fileNode = 0;
      let fileDetail = '';
      try {
        await cdp.send('DOM.enable');
        const root = await cdp.send('DOM.getDocument', { depth: -1, pierce: true });
        const found = await cdp.send('DOM.querySelector', { nodeId: root.root.nodeId, selector: 'input[data-preset-import-input]' });
        fileNode = found && found.nodeId ? found.nodeId : 0;
        if (fileNode) await cdp.send('DOM.setFileInputFiles', { files: [importFile], nodeId: fileNode });
        else fileDetail = 'DOM.querySelector 没找到 input[data-preset-import-input]';
      } catch (error) {
        fileDetail = 'DOM.setFileInputFiles 失败：' + error.message;
      }
      add('隐藏 file input 收到导入文件（DOM.setFileInputFiles）', !!fileNode,
        fileNode ? 'nodeId=' + fileNode + ' · ' + importFile : fileDetail);

      const countBefore = (await rows()).length;
      let imported = 0;
      let importFeedback = '';
      for (let attempt = 0; attempt < 50 && !imported; attempt += 1) {
        const list = await rows();
        imported = list.find(item => item.name === importName || item.name.startsWith(importName)) ?? 0;
        importFeedback = await feedback();
        if (!imported) await sleep(150);
      }
      const countAfter = (await rows()).length;
      add('导入后列表多出一行（行数 +1）', !!imported && countAfter === countBefore + 1,
        '行数 ' + countBefore + ' → ' + countAfter + ' · 新行=' + (imported ? JSON.stringify(imported.name) : '没找到 ' + importName));
      add('导入后出现导入结果 notice（.settings-feedback）', /导入/.test(importFeedback || ''),
        JSON.stringify(importFeedback || '（没有 .settings-feedback）'));

      // ④ 技能白名单（0.69）：播种预设 + 播种技能 → 编辑勾选 → 保存 → 行详情 1 项 → 再编辑仍勾
      //    → 真点「导出」取 JSON → 改名写临时文件 → DOM.setFileInputFiles 导入 → 新行仍是 1 项。
      const seedPresetId = seed && seed.id ? String(seed.id) : '';
      const seededSkill = seed && seed.skill && seed.skill.name ? String(seed.skill.name) : 'e2e-skill';
      // 每次点击都重跑坐标脚本的原因同文件顶部：浮层推挤后旧坐标会点到别的元素。
      // 会话头/表单里还有内层滚动容器，滚动后布局可能晚一帧才稳定，所以命中失败就重测重试。
      const clickSelector = async selector => {
        const spotScript = `
          const node = document.querySelector(${JSON.stringify(selector)});
          if (!node) return { missing: '找不到 ' + ${JSON.stringify(selector)} };
          node.scrollIntoView({ block: 'center', inline: 'nearest' });
          const rect = node.getBoundingClientRect();
          const x = Math.round(rect.x + rect.width / 2);
          const y = Math.round(rect.y + rect.height / 2);
          const hit = document.elementFromPoint(x, y);
          return { x, y, inside: !!hit && (hit === node || node.contains(hit)),
            hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`;
        let spot = { ok: false, detail: '没有尝试' };
        for (let attempt = 0; attempt < 6; attempt += 1) {
          spot = await clickWithScript(cdp, spotScript);
          if (spot.ok) return spot;
          if (attempt < 5) await sleep(120);
        }
        return spot;
      };
      const rowMeta = id => evaluate(cdp, `(() => {
        const row = document.querySelector('[data-preset-id="' + ${JSON.stringify(id)} + '"]');
        const meta = row ? row.querySelector('.settings-meta') : null;
        return meta ? (meta.textContent || '').replace(/\\s+/g, ' ').trim() : '';
      })()`);
      if (!seedPresetId) {
        add('技能白名单：播种预设可用', false, seed && seed.detail ? seed.detail : 'before 没返回预设 id');
      } else {
        const boxSelector = `[data-preset-skill="${seededSkill}"]`;
        const boxState = () => evaluate(cdp, `(() => {
          const box = document.querySelector(${JSON.stringify(boxSelector)});
          return box ? { checked: !!box.checked, disabled: !!box.disabled } : 0;
        })()`);

        const openEdit = await clickSelector(`[data-preset-edit="${seedPresetId}"]`);
        add('真鼠标点播种行「编辑」：按钮命中自己', openEdit.ok, openEdit.ok ? '命中按钮' : openEdit.detail);
        const listed = await waitFor(`(() => {
          const field = document.querySelector('[data-preset-skills]');
          if (!field) return 0;
          const all = [...field.querySelectorAll('[data-preset-skill]')];
          return { count: all.length, seeded: all.some(box => box.getAttribute('data-preset-skill') === ${JSON.stringify(seededSkill)}) };
        })()`, 40, 100);
        add('表单「技能白名单」区至少列出 1 个技能复选框', !!listed && listed.count >= 1,
          listed ? '复选框 ' + listed.count + ' 个' : '没有 [data-preset-skills] 区');
        add('播种技能出现在白名单里', !!listed && listed.seeded, JSON.stringify(seededSkill));

        let state = await boxState();
        if (state && !state.checked) {
          const pick = await clickSelector(boxSelector);
          add('真鼠标勾选技能复选框：命中自己', pick.ok, pick.ok ? '命中复选框' : pick.detail);
          state = await waitFor(`(() => { const box = document.querySelector(${JSON.stringify(boxSelector)}); return box && box.checked ? { checked: true } : 0; })()`, 30, 100);
        }
        const legendText = await evaluate(cdp, `(() => {
          const field = document.querySelector('[data-preset-skills]');
          const legend = field ? field.querySelector('legend') : null;
          return legend ? (legend.textContent || '').replace(/\\s+/g, ' ').trim() : '';
        })()`);
        add('技能复选框已勾上，表头显示「已选 1 / 32」',
          !!state && state.checked && /已选 1 \/ 32/.test(legendText),
          '勾选=' + (!!state && state.checked) + ' · 表头=' + JSON.stringify(legendText));

        const saveClick = await clickSelector('form.settings-form button.button.primary');
        add('真鼠标点「保存」：按钮命中自己', saveClick.ok, saveClick.ok ? '命中按钮' : saveClick.detail);
        const savedMeta = await waitFor(`(() => {
          const row = document.querySelector('[data-preset-id="${seedPresetId}"]');
          const meta = row ? row.querySelector('.settings-meta') : null;
          const text = meta ? (meta.textContent || '').replace(/\\s+/g, ' ').trim() : '';
          return /技能白名单 1 项/.test(text) ? text : 0;
        })()`, 60, 150);
        add('保存后行详情出现「技能白名单 1 项」', !!savedMeta, savedMeta || ('行详情=' + JSON.stringify(await rowMeta(seedPresetId))));

        // 先切到另一行再切回来：PresetEditor 以 id 为 key，换选中才会用预设里的值重建草稿。
        const otherId = await evaluate(cdp, `(() => {
          const row = [...document.querySelectorAll('[data-preset-id]')].find(node => node.getAttribute('data-preset-id') !== ${JSON.stringify(seedPresetId)});
          return row ? (row.getAttribute('data-preset-id') || '') : '';
        })()`);
        if (otherId) {
          await clickSelector(`[data-preset-edit="${otherId}"]`);
          await waitFor(`(() => { const box = document.querySelector(${JSON.stringify(boxSelector)}); return box && !box.checked ? 1 : 0; })()`, 20, 100);
        }
        const reopen = await clickSelector(`[data-preset-edit="${seedPresetId}"]`);
        add('真鼠标再点该行「编辑」：按钮命中自己', reopen.ok, reopen.ok ? '命中按钮' : reopen.detail);
        const stillChecked = await waitFor(`(() => { const box = document.querySelector(${JSON.stringify(boxSelector)}); return box && box.checked ? { checked: true } : 0; })()`, 40, 100);
        add('重新打开编辑：技能复选框仍勾着', !!stillChecked && stillChecked.checked, '复选框=' + JSON.stringify(await boxState()));

        // 真点「导出」：沿用 ② 的下载事件观测；下载被 deny，JSON 正文另从同一路由取（浏览器里读不到落盘文件）。
        const markSkills = downloads.length;
        const exportClick = await clickSelector(`[data-preset-export="${seedPresetId}"]`);
        add('真鼠标点播种行「导出」：按钮命中自己', exportClick.ok, exportClick.ok ? '命中按钮' : exportClick.detail);
        let skillDownload = null;
        if (exportClick.ok) {
          // 这行刚存过技能白名单：导出会先弹浮层（勾选框默认勾上），确认为「连同技能一起导出」。
          const asked = await confirmPresetExportIfAsked(cdp);
          add('技能行导出会先弹浮层，确认后继续', asked.asked && asked.ok,
            asked.asked ? (asked.ok ? '命中确认按钮' : asked.detail) : '没有出现 [data-preset-export-confirm]');
          for (let attempt = 0; attempt < 50 && !skillDownload; attempt += 1) {
            skillDownload = downloads.slice(markSkills).find(item => /^lumen-preset-.*\.json$/.test(item.suggestedFilename ?? '')) ?? null;
            if (!skillDownload) await sleep(120);
          }
        }
        add('导出触发下载：文件名 lumen-preset-*.json（技能行）', !!skillDownload,
          skillDownload ? 'suggestedFilename=' + skillDownload.suggestedFilename : '8 秒内没有 Browser.downloadWillBegin');

        let exported = null;
        try {
          const response = await fetch(`${keys.base}/api/presets/${encodeURIComponent(seedPresetId)}/export`);
          exported = response.ok ? await response.json() : null;
        } catch {
          exported = null;
        }
        const exportedSkills = exported && exported.preset && Array.isArray(exported.preset.skills) ? exported.preset.skills : null;
        add('导出 JSON 的 skills 是 [播种技能]', !!exportedSkills && exportedSkills.length === 1 && exportedSkills[0] === seededSkill,
          'skills=' + (exportedSkills ? JSON.stringify(exportedSkills) : '读取失败'));

        let skillImported = 0;
        const skillStamp = String(Date.now()).slice(-6);
        const skillImportName = 'E2E 技能导入 ' + skillStamp;
        const skillFile = join(tmpdir(), `lumen-preset-skills-e2e-${skillStamp}.json`);
        if (exported) {
          writeFileSync(skillFile, JSON.stringify({
            ...exported,
            format: 'lumen-preset/1',
            exportedAt: new Date().toISOString(),
            preset: { ...exported.preset, name: skillImportName },
          }, null, 2));
        }
        let skillNode = 0;
        let skillFileDetail = '';
        try {
          const root = await cdp.send('DOM.getDocument', { depth: -1, pierce: true });
          const found = await cdp.send('DOM.querySelector', { nodeId: root.root.nodeId, selector: 'input[data-preset-import-input]' });
          skillNode = found && found.nodeId ? found.nodeId : 0;
          if (skillNode && exported) await cdp.send('DOM.setFileInputFiles', { files: [skillFile], nodeId: skillNode });
          else skillFileDetail = '没找到 input[data-preset-import-input] 或导出失败';
        } catch (error) {
          skillFileDetail = 'DOM.setFileInputFiles 失败：' + error.message;
        }
        for (let attempt = 0; attempt < 50 && !skillImported; attempt += 1) {
          const list = await rows();
          skillImported = list.find(item => item.name === skillImportName) ?? 0;
          if (!skillImported) await sleep(150);
        }
        const importedMeta = skillImported ? await rowMeta(skillImported.id) : '';
        add('导出→导入后新行的技能数仍是 1 项', !!skillImported && /技能白名单 1 项/.test(importedMeta),
          skillImported ? '行详情=' + JSON.stringify(importedMeta) : '没找到新行 ' + skillImportName + (skillFileDetail ? ' · ' + skillFileDetail : ''));

        // 收尾：这条技能导入行也删掉。
        if (skillImported && skillImported.id) {
          try {
            await fetch(keys.base + '/api/presets/' + encodeURIComponent(skillImported.id), { method: 'DELETE' });
          } catch {
            // 删除失败不影响断言。
          }
        }
      }

      // 收尾（尽力而为，不作断言）：删掉这一轮造出来的副本与导入行，别在真库里留 E2E 痕迹。
      for (const row of [copied, imported]) {
        if (!row || !row.id) continue;
        try {
          await fetch(keys.base + '/api/presets/' + encodeURIComponent(row.id), { method: 'DELETE' });
        } catch {
          // 删除失败不影响断言：下一轮还会重新播种。
        }
      }
      return checks;
    },
  },
  {
    // 预设用量：用过几次是「被真正套用过」的历史事实。这里先用 API 造两套全新预设：
    // 页面上两行都写「还没被套用过」；套用其中一套再刷新，同一行变成「用过 1 次」且排到最前。
    // 用 API 套用而不是点按钮：套用本身已由别的组覆盖，这里要的只是那条计数事实。
    key: 'settings-preset-usage',
    path: '/settings?tab=presets',
    title: '设置页 · 会话预设用量',
    expression: `(() => {
      const text = document.body.innerText.replace(/\\s+/g, ' ');
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      add('.settings-preset-list 存在', !!document.querySelector('.settings-preset-list'));
      add('正文含「预设列表」', text.includes('预设列表'));
      const usages = [...document.querySelectorAll('[data-preset-usage]')].map(node => node.textContent.trim());
      add('至少两行「还没被套用过」', usages.filter(text => text === '还没被套用过').length >= 2, JSON.stringify(usages));
      return { checks };
    })()`,
    before: async ({ base }) => {
      const stamp = Date.now().toString(36);
      const name = `E2E 用量 ${stamp}`;
      const created = [];
      for (const label of [`${name} 甲`, `${name} 乙`]) {
        const response = await fetch(`${base}/api/presets`, {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({
            name: label, systemPrompt: '用量测试用，回答一句话。', temperature: 0.5, topP: 1,
            maxTokens: 1024, approval: 'ask', allowedTools: [], skills: [], memoryScope: 'session',
            timeAwareness: true, autoCompact: true,
          }),
        });
        const body = await response.json().catch(() => null);
        if (body && body.preset) created.push({ id: body.preset.id, name: body.preset.name });
      }
      const sessionResponse = await fetch(`${base}/api/sessions`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ title: `用量会话 ${stamp}` }),
      });
      const session = await sessionResponse.json().catch(() => null);
      return { base, created, sessionId: session && session.id ? String(session.id) : '' };
    },
    after: async ({ cdp, seed }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const textOf = async id => evaluate(cdp,
        `(() => { const n = document.querySelector('[data-preset-usage="' + ${JSON.stringify(id)} + '"]'); return n ? n.textContent.trim() : null; })()`);
      const idle = [];
      for (const row of seed.created) idle.push(await textOf(row.id));
      add('新建的预设都写「还没被套用过」',
        idle.length === 2 && idle.every(text => text === '还没被套用过'),
        JSON.stringify(idle));

      const applied = await fetch(`${seed.base}/api/sessions/${seed.sessionId}/preset`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ presetId: seed.created[0].id }),
      }).then(async response => ({ ok: response.ok, status: response.status, body: await response.json().catch(() => null) }));
      add('API 套用一次成功', applied.ok, applied.ok ? `useCount=${(applied.body && applied.body.preset && applied.body.preset.useCount) ?? '?'}` : `HTTP ${applied.status}`);

      // 刷新再看：计数由后端给出，前端只是把它写出来。
      await cdp.send('Page.navigate', { url: `${seed.base}/settings?tab=presets` });
      let used = null;
      for (let attempt = 0; attempt < 40; attempt += 1) {
        used = await textOf(seed.created[0].id);
        if (used && used.startsWith('用过 1 次')) break;
        await sleep(150);
      }
      await sleep(300);
      const stillIdle = await textOf(seed.created[1].id);
      add('套用过的预设写「用过 1 次」并带最近时间', /^用过 1 次 · 最近 /.test(used || ''), String(used));
      add('没被套用的那套仍是「还没被套用过」', stillIdle === '还没被套用过', String(stillIdle));
      // 顺序是契约的一部分：管理表按名字排，套用一次不重排（重排会把正在点的行挪走）。
      const order = await evaluate(cdp, `(() => ({
        ids: Array.from(document.querySelectorAll('.settings-preset')).map(row => row.getAttribute('data-preset-id')),
        names: Array.from(document.querySelectorAll('.settings-preset strong')).map(node => node.textContent.trim()),
      }))()`);
      const names = Array.isArray(order && order.names) ? order.names : [];
      // SQLite 的 `ORDER BY name` 是字节序（UTF-8），等价于码点序；`sort()` 默认就是码点序。
      const sortedNames = [...names].sort();
      add('列表顺序不随用量重排（按名字）', names.length > 1 && names.join('|') === sortedNames.join('|'),
        names.join(' / '));

      // 收尾：删掉这两套预设，别在真库里留 E2E 痕迹（会话也一并删）。
      for (const row of seed.created) {
        await fetch(`${seed.base}/api/presets/${encodeURIComponent(row.id)}`, { method: 'DELETE' }).catch(() => {});
      }
      if (seed.sessionId) await fetch(`${seed.base}/api/sessions/${seed.sessionId}`, { method: 'DELETE' }).catch(() => {});
      return checks;
    },
  },
  {
    // 导出连技能（0.71）：带技能白名单的预设点「导出」不再一键直下，而是先弹轻量浮层问
    // 「连同 N 项技能一起导出」。这里断言：浮层出现、勾选框默认勾上且可来回切、确认后浏览器
    // 真的收到 lumen-preset-*.json 下载事件，并从同一路由读回 `/2` 的正文核对。
    key: 'settings-preset-skill-bundle',
    path: '/settings?tab=presets',
    title: '设置页 · 预设导出连技能',
    timeout: 25000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      add('.settings-preset-list 存在', !!document.querySelector('.settings-preset-list'));
      add('列表里能看到「导出」按钮', !!document.querySelector('[data-preset-export]'));
      add('刚进页面时没有导出浮层', !document.querySelector('div[role=dialog][aria-label="导出会话预设"]'));
      return { checks };
    })()`,
    before: async ({ base }) => {
      const stamp = Date.now().toString(36);
      const skillName = `e2e-bundle-${stamp}`;
      const skillBody = 'e2e 播种：随预设一起导出的技能正文，只在测试里出现。';
      const skill = await fetch(`${base}/api/skills/${encodeURIComponent(skillName)}`, {
        method: 'PUT',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ description: 'e2e 播种：随预设导出', body: skillBody, enabled: true }),
      }).then(async response => ({ ok: response.ok, status: response.status, body: await response.json().catch(() => null) }))
        .catch(error => ({ ok: false, status: 0, body: null, error: String(error) }));
      const fallbackName = `E2E 导出连技能 ${stamp}`;
      const preset = await fetch(`${base}/api/presets`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({
          name: fallbackName, description: 'e2e 播种：导出连技能', systemPrompt: '导出连技能用，回答一句话。',
          temperature: 0.5, topP: 1, maxTokens: 1024, approval: 'ask', allowedTools: [], skills: [skillName],
          memoryScope: 'session', timeAwareness: true, autoCompact: true,
        }),
      }).then(async response => ({ ok: response.ok, status: response.status, body: await response.json().catch(() => null) }))
        .catch(error => ({ ok: false, status: 0, body: null, error: String(error) }));
      return {
        base, skillName, skillBody, skillOk: skill.ok,
        presetId: preset.body && preset.body.preset ? String(preset.body.preset.id) : '',
        presetName: preset.body && preset.body.preset ? String(preset.body.preset.name) : fallbackName,
        presetOk: preset.ok,
        detail: [skill.error, preset.error].filter(Boolean).join(' · '),
      };
    },
    after: async ({ cdp, downloads, behaviorError, seed }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const waitFor = async (script, tries = 40, gap = 150) => {
        for (let attempt = 0; attempt < tries; attempt += 1) {
          const value = await evaluate(cdp, script);
          if (value) return value;
          await sleep(gap);
        }
        return 0;
      };
      // 浮层推挤后旧坐标会点到别的元素，每次点击都重测命中点（同文件其它组）。
      const clickSelector = async selector => {
        const script = `
          const node = document.querySelector(${JSON.stringify(selector)});
          if (!node) return { missing: '找不到 ' + ${JSON.stringify(selector)} };
          node.scrollIntoView({ block: 'center', inline: 'nearest' });
          const rect = node.getBoundingClientRect();
          const x = Math.round(rect.x + rect.width / 2);
          const y = Math.round(rect.y + rect.height / 2);
          const hit = document.elementFromPoint(x, y);
          return { x, y, inside: !!hit && (hit === node || node.contains(hit)),
            hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`;
        let spot = { ok: false, detail: '没有尝试' };
        for (let attempt = 0; attempt < 6; attempt += 1) {
          spot = await clickWithScript(cdp, script);
          if (spot.ok) return spot;
          if (attempt < 5) await sleep(120);
        }
        return spot;
      };
      if (!seed || !seed.presetId) {
        add('播种：技能 + 引用它的预设', false, (seed && seed.detail) || 'before 没返回 presetId');
        return checks;
      }
      add('播种：技能 PUT 与预设 POST 都成功', !!seed.skillOk && !!seed.presetOk,
        'skill=' + seed.skillOk + ' · preset=' + seed.presetOk + ' · ' + seed.skillName);

      const rowReady = await waitFor(`(() => {
        const node = document.querySelector(${JSON.stringify('[data-preset-id="' + seed.presetId + '"]')});
        return node ? { text: (node.innerText || '').replace(/\\s+/g, ' ').trim() } : 0;
      })()`, 60, 150);
      add('页面出现播种的预设行', !!rowReady,
        rowReady ? JSON.stringify((rowReady.text || '').slice(0, 140)) : '没找到预设行 ' + seed.presetId);

      // 记 mark 的时机在点「导出」之前：downloads 数组整趟共享，只认这一段新增的下载。
      const mark = downloads.length;
      const open = await clickSelector(`[data-preset-export="${seed.presetId}"]`);
      add('真鼠标点该行「导出」：按钮命中自己', open.ok, open.ok ? '命中按钮' : open.detail);
      const dialog = await waitFor(`(() => {
        const node = document.querySelector('div[role=dialog][aria-label="导出会话预设"]');
        if (!node) return 0;
        const box = node.querySelector('[data-preset-export-skills]');
        const label = box && box.closest('label') ? (box.closest('label').textContent || '').replace(/\\s+/g, ' ').trim() : '';
        return { box: !!box, checked: box ? !!box.checked : null, label,
          confirm: !!node.querySelector('[data-preset-export-confirm]'),
          overflows: node.scrollWidth > node.clientWidth + 1 };
      })()`, 40, 100);
      add('导出先弹「导出会话预设」浮层', !!dialog && !!dialog.box && !!dialog.confirm,
        dialog ? JSON.stringify(dialog) : '8 秒内浮层没出现');
      add('勾选框默认勾上', !!dialog && dialog.checked === true, 'checked=' + (dialog ? dialog.checked : '?'));
      add('勾选框文字带技能条数', !!dialog && /连同\s*1\s*项技能一起导出/.test(dialog.label || ''),
        dialog ? JSON.stringify(dialog.label) : '浮层没出现');
      add('浮层没有横向溢出', !!dialog && dialog.overflows === false, dialog ? 'overflow=' + dialog.overflows : '浮层没出现');

      const boxState = () => waitFor(`(() => {
        const box = document.querySelector('[data-preset-export-skills]');
        return box ? { checked: !!box.checked } : 0;
      })()`, 20, 100);
      const off = await clickSelector('[data-preset-export-skills]');
      const unchecked = await boxState();
      add('勾选框可以取消勾选', off.ok && !!unchecked && unchecked.checked === false,
        '点击=' + off.ok + ' · 状态=' + JSON.stringify(unchecked));
      const again = await clickSelector('[data-preset-export-skills]');
      const rechecked = await boxState();
      add('再点一次恢复勾选', again.ok && !!rechecked && rechecked.checked === true,
        '点击=' + again.ok + ' · 状态=' + JSON.stringify(rechecked));

      const confirm = await clickSelector('[data-preset-export-confirm]');
      add('真鼠标点「导出」确认：按钮命中自己', confirm.ok, confirm.ok ? '命中按钮' : confirm.detail);
      let download = null;
      if (confirm.ok) {
        for (let attempt = 0; attempt < 50 && !download; attempt += 1) {
          download = downloads.slice(mark).find(item => /^lumen-preset-.*\.json$/.test(item.suggestedFilename ?? '')) ?? null;
          if (!download) await sleep(120);
        }
      }
      add('确认后触发下载：文件名 lumen-preset-*.json', !!download,
        download ? 'suggestedFilename=' + download.suggestedFilename
          : '8 秒内没有 Browser.downloadWillBegin' + (behaviorError ? ' · ' + behaviorError : ''));
      const closed = await waitFor(`(() => !document.querySelector('div[role=dialog][aria-label="导出会话预设"]'))()`, 30, 100);
      add('确认后浮层关闭', !!closed, closed ? '已关闭' : '浮层还开着');

      // 下载被 deny，正文另从同一路由取回：这里核对 `?withSkills=1` 升到 `/2` 且带技能原文。
      let exported = null;
      try {
        const response = await fetch(`${seed.base}/api/presets/${encodeURIComponent(seed.presetId)}/export?withSkills=1`);
        exported = response.ok ? await response.json() : null;
      } catch {
        exported = null;
      }
      const bundle = exported && Array.isArray(exported.skills) ? exported.skills : [];
      const hit = bundle.find(item => item && item.name === seed.skillName);
      add('导出正文是 lumen-preset/2 且带技能正文',
        !!exported && exported.format === 'lumen-preset/2' && !!hit && typeof hit.content === 'string' && hit.content.length > 0,
        exported ? 'format=' + exported.format + ' · skills=' + JSON.stringify(bundle.map(item => item.name))
          : 'GET /api/presets/{id}/export?withSkills=1 读取失败');

      // 收尾：预设与技能都删掉，别在真库（数据目录）里留 E2E 痕迹。
      await fetch(`${seed.base}/api/presets/${encodeURIComponent(seed.presetId)}`, { method: 'DELETE' }).catch(() => {});
      await fetch(`${seed.base}/api/skills/${encodeURIComponent(seed.skillName)}`, { method: 'DELETE' }).catch(() => {});
      return checks;
    },
  },
  {
    // 撤销上次套用：用 API 建一条「创建时就套用预设」的会话（后端在这一步写下 meta.presetUndo），
    // 进页面点「撤销上次套用」→ 徽标与 meta 一起回退、按钮自己消失、notice 落到 toast。
    // 这条路刻意不走 UI 套用：UI 套用已由别的组覆盖，这里要的是「一步可逆」的证据。
    key: 'chat-preset-undo',
    path: seed => chatPathFor(seed.presetSession),
    title: '聊天页 · 撤销上次套用',
    timeout: 25000,
    before: async ({ base }) => {
      const preset = await seedPreset(base);
      const response = await fetch(`${base}/api/sessions`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ title: 'E2E 撤销用例', presetId: preset.id }),
      });
      const session = await response.json().catch(() => null);
      if (!response.ok) throw new Error(`建会话失败：HTTP ${response.status} ${JSON.stringify(session)}`);
      return { preset, base, presetSession: session && session.id ? String(session.id) : '' };
    },
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const undo = document.querySelector('[data-preset-undo]');
      add('会话头有「撤销上次套用」按钮且可用',
        !!undo && !undo.disabled && (undo.textContent || '').includes('撤销上次套用'),
        undo ? 'disabled=' + undo.disabled + ' · 文案=' + JSON.stringify((undo.textContent || '').trim()) : '没有 [data-preset-undo]');
      const badge = document.querySelector('.convo-preset-badge');
      add('撤销前显示「预设 · <name>」徽标',
        !!badge && (badge.textContent || '').includes('预设'),
        badge ? JSON.stringify((badge.textContent || '').trim()) : '没有徽标');
      return { checks };
    })()`,
    after: async ({ cdp, seed }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const waitFor = async (script, tries = 40, gap = 150) => {
        for (let attempt = 0; attempt < tries; attempt += 1) {
          const value = await evaluate(cdp, script);
          if (value) return value;
          await sleep(gap);
        }
        return 0;
      };
      // 建会话与「页面拿到会话」是两条独立的链：这里直接读后端，重试几次以防
      // 打开页面那一刻的瞬时失败（第一版就因为一次读失败把整组判红）。
      const sessionNow = async () => {
        let last = { error: '没发出请求' };
        for (let attempt = 0; attempt < 5; attempt += 1) {
          try {
            const response = await fetch(`${seed.base}/api/sessions/${seed.presetSession}`);
            if (!response.ok) { last = { error: `HTTP ${response.status}` }; }
            else {
              const body = await response.json();
              if (body && body.meta) return body;
              last = { error: '响应里没有 meta', keys: Object.keys(body || {}) };
            }
          } catch (error) {
            last = { error: String(error) };
          }
          await sleep(200);
        }
        return last;
      };

      const before = await sessionNow();
      add('套用后的会话带 meta.presetUndo 快照',
        !!(before && before.meta && before.meta.presetUndo && before.meta.presetUndo.before),
        before && before.meta
          ? JSON.stringify(Object.keys(before.meta))
          : JSON.stringify(before));

      const clicked = await clickWithScript(cdp, `
        const button = document.querySelector('[data-preset-undo]');
        if (!button) return { missing: '没有 [data-preset-undo]' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      add('真鼠标点「撤销上次套用」：按钮命中自己', clicked.ok, clicked.ok ? '命中按钮' : clicked.detail);
      if (!clicked.ok) return checks;

      const gone = await waitFor(`!document.querySelector('[data-preset-undo]')`);
      add('撤销成功后按钮自己消失（会话已无 presetId）', !!gone, gone ? '' : '按钮还在');
      const noBadge = await evaluate(cdp, `(() => {
        const badge = document.querySelector('.convo-preset-badge');
        return { present: !!badge, text: badge ? (badge.textContent || '').trim() : '' };
      })()`);
      add('「预设 · <name>」徽标随之消失', noBadge && !noBadge.present,
        noBadge ? JSON.stringify(noBadge.text) : '读不到 DOM');

      const toast = await evaluate(cdp, `(() => {
        const nodes = [...document.querySelectorAll('.toast')];
        return nodes.map(node => (node.textContent || '').replace(/\s+/g, ' ').trim()).join(' | ');
      })()`);
      add('提示里说明撤销了什么（notice）', /撤销/.test(String(toast)), JSON.stringify(toast));

      const after = await sessionNow();
      const meta = (after && after.meta) || {};
      add('后端会话已移除 meta.presetId / presetUndo',
        !meta.presetId && !meta.presetUndo,
        'meta=' + JSON.stringify(Object.keys(meta)));
      add('技能白名单按快照还原（before.skills 为 null → 键被移除）',
        JSON.stringify(meta.skills ?? null) === 'null',
        'skills=' + JSON.stringify(meta.skills ?? null));
      return checks;
    },
  },

{
    // 定时任务页（0.95.0）。这一组全程用 `?demo=1`：三条种子任务活在页面内存里
    // （mock.sessionSchedules 等五个方法都实现了同一套校验/排序/前移语义），所以不用后端播种；
    // 更关键的是不打真接口——否则 `/run` 会把 next_run_at 拉到当下，服务端 tick 真给某个会话
    // 塞一条 `[定时]` 消息，其它组的消息计数与轨迹断言就会被这一组污染。
    key: 'schedules',
    path: '/schedules?demo=1',
    title: '定时任务 · 列表 / 新建 / 排期 / 启停 / 删除 / 空态',
    timeout: 20000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const clean = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
      const page = document.querySelector('[data-schedules-page]');
      add('定时任务页渲染', !!page, page ? '' : '缺少 section[data-schedules-page]');
      add('标题是「定时任务」', clean(document.querySelector('.schedules-heading h1')) === '定时任务',
        clean(document.querySelector('.schedules-heading h1')));
      const intro = clean(document.querySelector('.schedules-heading p'));
      add('说明写清「每分钟检查、最多同时跑两条」',
        intro.includes('每分钟检查') && intro.includes('最多同时跑两条'), intro.slice(0, 90));
      const nav = document.querySelector('.side-bottom a[href="/schedules"]');
      add('侧栏有「定时任务」入口且当前高亮',
        !!nav && clean(nav) === '定时任务' && nav.getAttribute('aria-current') === 'page',
        nav ? 'text=' + clean(nav) + ' · aria-current=' + nav.getAttribute('aria-current') : '侧栏缺链接');

      const form = document.querySelector('[data-schedule-create]');
      const select = form && form.querySelector('select[aria-label="目标会话"]');
      const nameBox = form && form.querySelector('input[aria-label="任务名称"]');
      const promptBox = form && form.querySelector('textarea[aria-label="提示词"]');
      const everySelect = form && form.querySelector('select[aria-label="间隔"]');
      const flag = form && form.querySelector('.schedules-flag input[type=checkbox]');
      add('新建表单：会话 / 名称 / 提示词 / 间隔 / 先禁用 / 提交 六件齐',
        !!form && !!select && !!nameBox && !!promptBox && !!everySelect && !!flag
          && !!form.querySelector('button[type=submit]'),
        [select, nameBox, promptBox, everySelect, flag].map(node => node ? 'ok' : '缺').join('/'));
      add('会话下拉有选项（演示会话已就位）',
        !!select && select.options.length >= 1, select ? 'options=' + select.options.length : 'missing');
      add('间隔下拉是 7 档常用值',
        !!everySelect && everySelect.options.length === 7,
        everySelect ? [...everySelect.options].map(option => option.textContent).join('/') : 'missing');
      add('默认间隔「每 10 分钟」= 600 秒',
        !!everySelect && everySelect.value === '600', everySelect ? everySelect.value : 'missing');

      const rows = [...document.querySelectorAll('[data-schedule-row]')];
      add('三条种子任务都渲染了', rows.length === 3, 'rows=' + rows.length);
      const ids = rows.map(node => node.getAttribute('data-schedule-row'));
      add('按 nextRunAt 升序（300s 访谈 → 600s 摘要 → 3600s 周报）',
        ids.join(',') === 'sched_demo_interview,sched_demo_digest,sched_demo_weekly', ids.join(','));
      const head = [...document.querySelectorAll('.schedules-head span')].map(clean);
      add('表头六列：名称 / 节奏 / 下次 / 上次 / 状态 / 操作',
        head.join('|') === '名称|节奏|下次|上次 / 次数|状态|操作', head.join('|'));

      const info = rows.map(node => {
        const next = node.querySelector('[data-schedule-next]');
        return {
          id: node.getAttribute('data-schedule-row'),
          name: clean(node.querySelector('.schedules-cell-name strong')),
          session: clean(node.querySelector('.schedules-cell-name small')),
          cadence: clean(node.querySelector('.schedules-every')),
          next: clean(next),
          nextState: next ? next.getAttribute('data-schedule-next') : '',
          last: clean(node.querySelector('.schedules-last')),
          chip: clean(node.querySelector('.schedules-chip')),
          error: clean(node.querySelector('[data-schedule-error]')),
        };
      });
      add('每行都有名称、会话标题小字与节奏文案',
        info.every(row => row.name && row.session && row.cadence),
        info.map(row => row.name + ' @ ' + row.cadence + ' / ' + row.session).join(' ;; '));
      // 本页时间口径：今天只给 HH:mm，跨天补 MM-DD（临近午夜时 3600 秒的种子必然跨天）。
      add('「下次」排成 HH:mm（跨天补 MM-DD，不是空白也不是 ISO 串）',
        info.length === 3 && info.every(row => /^(\\d{2}-\\d{2} )?\\d{2}:\\d{2}$/.test(row.next)), info.map(row => row.next).join('/'));
      // 0.102.0 三态：人开的 / 人按停的 / **系统按停的**。第三条不复用「禁用」——那是人按的。
      add('状态 chip 一启用、一禁用、一「已自动暂停」',
        info.filter(row => row.chip === '启用').length === 1
          && info.filter(row => row.chip === '禁用').length === 1
          && info.filter(row => row.chip === '已自动暂停').length === 1,
        info.map(row => row.id.replace('sched_demo_', '') + '=' + row.chip).join('/'));
      const broken = info.find(row => row.id === 'sched_demo_interview');
      add('lastError 行在名称下方给红字（原样显示）',
        !!broken && /mock 流/.test(broken.error), broken ? broken.error.slice(0, 70) : '没有错误行');
      add('只有带 lastError 的那一行出现错误行',
        info.filter(row => row.error).length === 1, 'errorRows=' + info.filter(row => row.error).length);
      add('「上次 / 次数」两件都有（HH:mm 或跨天 MM-DD HH:mm · N 次）',
        info.every(row => /^(\\d{2}-\\d{2} )?\\d{2}:\\d{2} · \\d+ 次$/.test(row.last)), info.map(row => row.last).join(' / '));
      add('空态此刻不该出现', !document.querySelector('[data-schedules-empty]'));

      // 自动暂停（0.102.0）：种子里的访谈行是调度器连续 5 轮没产出后自己按停的。
      const pausedRow = rows.find(node => node.getAttribute('data-schedule-row') === 'sched_demo_interview');
      const pausedBlock = pausedRow && pausedRow.querySelector('[data-schedule-paused]');
      const pausedText = clean(pausedBlock);
      const pausedTitle = pausedBlock ? String(pausedBlock.getAttribute('title') || '') : '';
      add('自动暂停行：状态写「已自动暂停」，行下有 [data-schedule-paused] 且文本含「连续 5 轮」',
        !!pausedBlock && pausedText.includes('连续 5 轮') && pausedTitle === pausedText,
        pausedBlock ? 'chip=' + clean(pausedRow.querySelector('.schedules-chip')) + ' · ' + pausedText.slice(0, 46) : '缺原因块');
      const resumeButton = pausedRow && pausedRow.querySelector('[data-schedule-resume]');
      add('自动暂停行有 [data-schedule-resume]「恢复运行」，且没有「启用」按钮',
        !!resumeButton && clean(resumeButton) === '恢复运行'
          && !pausedRow.querySelector('[data-schedule-toggle]')
          && ![...pausedRow.querySelectorAll('button')].some(node => clean(node) === '启用'),
        pausedRow ? 'resume=' + clean(resumeButton) + ' · toggle=' + (pausedRow.querySelector('[data-schedule-toggle]') ? '仍在' : '没有') : '缺暂停行');

      // 失败筛选（0.96.0）：两个档位 + 实时计数，失败行按钮叫「重试」。
      const filters = [...document.querySelectorAll('[data-schedules-filter]')];
      const allButton = document.querySelector('[data-schedules-filter="all"]');
      const failingButton = document.querySelector('[data-schedules-filter="failing"]');
      add('筛选条在新建表单与列表之间',
        filters.length === 2 && !!form && !!document.querySelector('.schedules-panel')
          && !!(form.compareDocumentPosition(filters[0]) & Node.DOCUMENT_POSITION_FOLLOWING)
          && !!(filters[0].compareDocumentPosition(document.querySelector('.schedules-panel')) & Node.DOCUMENT_POSITION_FOLLOWING),
        filters.map(node => clean(node)).join(' / '));
      add('默认档位是「全部」（aria-pressed）',
        !!allButton && allButton.getAttribute('aria-pressed') === 'true'
          && !!failingButton && failingButton.getAttribute('aria-pressed') === 'false',
        [allButton, failingButton].map(node => node ? node.getAttribute('aria-pressed') : '缺').join('/'));
      add('「全部 3」与三行任务同数', !!allButton && clean(allButton) === '全部 3', clean(allButton));
      // 口径没动（lastError 非空 且 enabled）：自动暂停的访谈行 enabled=false，所以这一档是 0。
      // 「被系统按停」不是「正在失败」——那一行有自己的原因块和「恢复运行」，混进失败档反而看不见。
      add('「一直在失败 0」：自动暂停的行不算在失败里（口径仍是 lastError + enabled）',
        !!failingButton && clean(failingButton) === '一直在失败 0', clean(failingButton));
      const retryRow = rows.find(node => node.getAttribute('data-schedule-row') === 'sched_demo_interview');
      const okRow = rows.find(node => node.getAttribute('data-schedule-row') === 'sched_demo_digest');
      add('失败行按钮文案是「重试」，正常行仍是「立即执行」',
        !!retryRow && clean(retryRow.querySelector('[data-schedule-run]')) === '重试'
          && !!okRow && clean(okRow.querySelector('[data-schedule-run]')) === '立即执行',
        [retryRow, okRow].map(node => node ? clean(node.querySelector('[data-schedule-run]')) : '缺').join(' / '));
      const errNode = retryRow && retryRow.querySelector('[data-schedule-error]');
      add('失败红字：两行截断 + title 全文 + data-schedule-error',
        !!errNode && getComputedStyle(errNode).webkitLineClamp === '2'
          && errNode.getAttribute('title') === (errNode.textContent || '').trim()
          && /mock 流/.test(errNode.getAttribute('title') || ''),
        errNode ? 'clamp=' + getComputedStyle(errNode).webkitLineClamp + ' · title=' + String(errNode.getAttribute('title') || '').slice(0, 40) : '缺红字');

      // 最近结果（0.97.0）：只有 lastSummary 非空的行才渲染结果块；空结果不留「暂无」占位。
      const resultInfo = rows.map(node => {
        const block = node.querySelector('[data-schedule-result]');
        const text = block && block.querySelector('.schedules-result-text');
        const error = node.querySelector('[data-schedule-error]');
        return {
          id: node.getAttribute('data-schedule-row'),
          has: !!block,
          state: block ? block.getAttribute('data-schedule-result') : '',
          text: clean(text),
          raw: text ? (text.textContent || '') : '',
          title: block ? String(block.getAttribute('title') || '') : '',
          clamp: text ? getComputedStyle(text).webkitLineClamp : '',
          error: !!error,
          errorTop: error ? Math.round(error.getBoundingClientRect().top) : null,
          blockTop: block ? Math.round(block.getBoundingClientRect().top) : null,
        };
      });
      add('有 lastSummary 的两行出现 [data-schedule-result]，无结果的行一个都没有',
        resultInfo.filter(row => row.has).map(row => row.id).join(',') === 'sched_demo_interview,sched_demo_digest'
          && resultInfo.every(row => row.id !== 'sched_demo_weekly' || !row.has),
        resultInfo.map(row => row.id + '=' + (row.has ? '有' : '无')).join(' '));
      add('结果文案以「最近结果：」开头',
        resultInfo.filter(row => row.has).every(row => row.raw.startsWith('最近结果：')),
        resultInfo.filter(row => row.has).map(row => row.raw.slice(0, 20)).join(' / '));
      add('结果块两行截断、title 是全文（含服务端 200 字满的一条）',
        resultInfo.filter(row => row.has).every(row => row.clamp === '2'
          && row.title.length >= 30 && row.raw === '最近结果：' + row.title),
        resultInfo.filter(row => row.has).map(row => 'clamp=' + row.clamp + ' · title=' + row.title.length + ' 字').join(' / '));
      const failureResult = resultInfo.find(row => row.id === 'sched_demo_interview');
      add('失败行红字在上、结果在下，两者都可见',
        !!failureResult && failureResult.has && failureResult.error
          && failureResult.errorTop <= failureResult.blockTop
          && failureResult.raw.length > 60,
        failureResult ? 'errorTop=' + failureResult.errorTop + ' · resultTop=' + failureResult.blockTop + ' · 结果 ' + failureResult.raw.length + ' 字' : '缺失败行');
      return { checks };
    })()`,
    after: async ({ cdp }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail == null ? '' : String(detail) });
      const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
      const waitFor = async (expression, timeout = 8000) => {
        const deadline = Date.now() + timeout;
        while (Date.now() < deadline) {
          const value = await evaluate(cdp, expression);
          if (value) return value;
          await sleep(150);
        }
        return null;
      };
      const name = 'e2e-节奏-' + Date.now().toString(36);
      // ?demo=1 会让 App 首屏自动跑一轮演示对话（App.tsx:120-124 的 demo auto-run），
      // 它请求 fs_write 审批 → 全局 ApprovalDialog 会盖住整页按钮。这里按 Esc 关掉它
      // （Modal 用 document 捕获阶段监听 Escape，dispatch 到 document 就能触发 onClose）。
      const dismiss = async () => {
        for (let attempt = 0; attempt < 12; attempt += 1) {
          const open = await evaluate(cdp, '(() => !!document.querySelector(\'.modal-overlay\'))()');
          if (!open) return true;
          await evaluate(cdp, '(() => { document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })); return true; })()');
          await sleep(200);
          // Esc 万一没生效（焦点被别处抢走 / 显式弹窗），退一步点标题栏的关闭按钮。
          if (await evaluate(cdp, '(() => !!document.querySelector(\'.modal-overlay\'))()')) {
            const clicked = await evaluate(cdp, `(() => {
              const overlay = document.querySelector('.modal-overlay');
              const button = overlay && overlay.querySelector('button[title="关闭弹窗"], .modal header button');
              if (!button) return false;
              button.click();
              return true;
            })()`);
            if (!clicked) return false;
            await sleep(160);
          }
        }
        return false;
      };

      // —— 自动暂停 / 恢复运行（0.102.0）：种子里的访谈行是调度器「连续 5 轮没产出」后自己按停的
      // （enabled=false + pausedReason），人能做的是「恢复运行」，不是「启用」（那是人按停的入口）。
      // 演示模式里那个自动跑的回合会在某个时刻弹出「工具执行审批」浮层（它不是本页的东西，
      // 但会盖住整页）。挡住按钮就按页面上的正常路径关掉它再点一次——不让时序把断言打成假红。
      const clickResume = async () => {
        const tap = () => clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-row="sched_demo_interview"] [data-schedule-resume]');
        if (!button) return { missing: '没有 [data-schedule-resume]' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
        let click = await tap();
        if (!click.ok && /modal-overlay/.test(String(click.detail || ''))) {
          await dismiss();
          click = await tap();
        }
        return click;
      };
      // 行内快照：状态 chip 的文案与 data-schedule-state、原因块在不在、「停用」按钮回没回来、toast 里有什么。
      const interviewState = () => evaluate(cdp, `(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_interview"]');
        if (!row) return null;
        const chip = row.querySelector('.schedules-chip');
        const block = row.querySelector('[data-schedule-paused]');
        const toggle = row.querySelector('[data-schedule-toggle]');
        const resume = row.querySelector('[data-schedule-resume]');
        return {
          chip: chip ? (chip.textContent || '').trim() : '',
          state: chip ? String(chip.getAttribute('data-schedule-state') || '') : '',
          paused: !!block,
          text: block ? (block.textContent || '').replace(/\\s+/g, ' ').trim() : '',
          toggle: toggle ? (toggle.textContent || '').trim() : '',
          resume: resume ? (resume.textContent || '').trim() : '',
          toast: [...document.querySelectorAll('.toast')].map(node => (node.textContent || '').replace(/\\s+/g, ' ').trim()).join(' | '),
        };
      })()`);

      // —— 跨任务透视卡（0.108.0）：页头下面、新建表单上面的一张**只读**卡，
      // 回答「我这些定时任务整体失败在哪儿、哪些失败是改提示词治不好的」。它在上面、动作在下面，
      // 所以先把这张卡验完，再动下面的任务行。
      //
      // **空态（runs === 0）这条故意不验**：要造出来得把演示库那批运行记录临时置零，
      // 而这张卡读的就是同一份记录——置零会连带把后面「6 条历史 / 时间线 / 版本块」的前提一起改掉。
      // 空态的代价大于它守的东西，`data-insights-empty` 那条分支由渲染逻辑自己保证。
      const readInsights = () => evaluate(cdp, `(() => {
        const card = document.querySelector('[data-schedules-insights]');
        if (!card) return null;
        const text = selector => {
          const node = card.querySelector(selector);
          return node ? (node.textContent || '').replace(/\\s+/g, ' ').trim() : '';
        };
        const num = selector => {
          const node = card.querySelector(selector);
          const value = node ? Number((node.textContent || '').trim()) : NaN;
          return Number.isFinite(value) ? value : -1;
        };
        const pressed = card.querySelector('[data-insights-days][aria-pressed="true"]');
        const following = (a, b) => !!(a && b && (a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING));
        const buckets = [...card.querySelectorAll('[data-insights-bucket]')].map(node => {
          const runsNode = node.querySelector('.schedules-insights-runs');
          return {
            key: String(node.getAttribute('data-insights-bucket') || ''),
            regressing: String(node.getAttribute('data-insights-regressing') || ''),
            label: ((node.querySelector('.schedules-insights-label') || {}).textContent || '').trim(),
            runs: Number(String((runsNode || {}).textContent || '').replace(/[^0-9]/g, '')) || 0,
            mix: ((node.querySelector('.schedules-insights-mix') || {}).textContent || '').replace(/\\s+/g, ' ').trim(),
            advice: ((node.querySelector('.schedules-insights-advice') || {}).textContent || '').trim(),
            bars: [...node.querySelectorAll('[data-insights-bar]')].length,
          };
        });
        const rect = card.getBoundingClientRect();
        return {
          title: text('.schedules-insights-title'),
          days: String(card.getAttribute('data-insights-days') || ''),
          pressed: pressed ? String(pressed.getAttribute('data-insights-days') || '') : '',
          runs: num('[data-insights-runs]'),
          tasks: num('[data-insights-tasks]'),
          since: text('.schedules-insights-since'),
          buckets,
          advice: [...card.querySelectorAll('[data-insights-advice] li')].map(node => (node.textContent || '').trim()),
          buttons: [...card.querySelectorAll('button')].map(node => String(node.getAttribute('data-insights-days') || 'other')).sort(),
          afterHero: following(document.querySelector('.schedules-hero'), card),
          beforeForm: following(card, document.querySelector('[data-schedule-create]')),
          beforeFilters: following(card, document.querySelector('.schedules-filters')),
          blank: text('[data-insights-empty]'),
          error: text('.schedules-insights-error'),
          width: Math.round(rect.width),
          inner: window.innerWidth,
        };
      })()`);
      const insightsRequests = () => evaluate(cdp, `(() => ({
        entries: performance.getEntriesByType('resource')
          .map(entry => String(entry.name || ''))
          .filter(name => name.includes('/session-schedules/insights')),
        days: Array.isArray(window.__lumenInsightsDays) ? window.__lumenInsightsDays.slice() : null,
      }))()`);

      const insights30 = await waitFor(`(() => {
        const card = document.querySelector('[data-schedules-insights]');
        if (!card) return null;
        const runs = card.querySelector('[data-insights-runs]');
        return runs && Number((runs.textContent || '').trim()) > 0 ? true : null;
      })()`, 8000);
      const card30 = await readInsights();
      add('跨任务透视卡在页头下面、新建表单上面：标题「近 30 天 · 跨任务透视」，右上三档时间窗',
        !!insights30 && !!card30
          && card30.title.includes('近 30 天') && card30.title.includes('跨任务透视')
          && card30.afterHero && card30.beforeForm && card30.beforeFilters
          // 0.109.0 起卡片里多了一颗 `[data-insights-raise-steps]`（映射成 'other'），
          // 时间窗三档的断言只数「档位」，那颗按钮由下面「提高一档」那组单独验。
          && card30.buttons.filter(value => value !== 'other').join(',') === '30,7,90'.split(',').sort().join(',')
          && card30.pressed === '30',
        card30
          ? card30.title + ' · 档位=' + card30.buttons.join(',') + ' · 按下=' + card30.pressed
            + ' · 位置=' + (card30.afterHero ? 'hero后' : '不在hero后') + '/' + (card30.beforeFilters ? '筛选前' : '不在筛选前')
          : '8 秒内没有 [data-schedules-insights]');

      const bucketsSum = card30 ? card30.buckets.reduce((sum, bucket) => sum + bucket.runs, 0) : -1;
      add('数字行：总轮次 > 0、涉及任务 2 条，且每个停因桶的轮次加起来正好是总数',
        !!card30 && card30.runs > 0 && card30.tasks === 2 && bucketsSum === card30.runs,
        card30
          ? 'runs=' + card30.runs + ' · tasks=' + card30.tasks + ' · 桶合计=' + bucketsSum + ' · 桶=' + card30.buckets.length
          : '读不到数字行');

      const tools30 = (card30 ? card30.buckets : []).find(bucket => bucket.key === 'tools');
      const steps30 = (card30 ? card30.buckets : []).find(bucket => bucket.key === 'max_steps');
      add('每个桶一行：label + 轮次 + 结果小字（正常/没产出常驻；失败与「恢复后」四项为 0 就省略）',
        !!card30 && card30.buckets.length >= 5
          && card30.buckets.every(bucket => bucket.label.length > 0 && bucket.runs > 0)
          && card30.buckets.every(bucket => bucket.mix.includes('正常 ') && bucket.mix.includes('没产出 '))
          && !!tools30 && !tools30.mix.includes('恢复后') && !tools30.mix.includes('失败')
          && !!steps30 && steps30.mix.includes('恢复后') && steps30.mix.includes('更差'),
        card30
          ? card30.buckets.map(bucket => bucket.key + '：' + bucket.mix).join(' | ')
          : '读不到桶');

      const regressing30 = (card30 ? card30.buckets : []).filter(bucket => bucket.regressing === '1');
      add('「恢复后更差」多于变好的那堆带 data-insights-regressing="1"（该行左侧 3px 琥珀竖条，颜色只给这个信号）',
        !!card30 && regressing30.length >= 1
          && regressing30[0].mix.includes('更差') && !regressing30[0].mix.includes('更好'),
        card30
          ? 'regressing=' + regressing30.map(bucket => bucket.key).join(',') + ' · ' + (regressing30[0] || {}).mix
          : '读不到 regressing 桶');

      add('全局建议 ul[data-insights-advice] 至少 1 条，且每条文本非空',
        !!card30 && card30.advice.length >= 1 && card30.advice.every(line => line.length > 0),
        card30 ? card30.advice.length + ' 条：' + card30.advice.join(' | ').slice(0, 120) : '没有建议列表');

      // 0.100.0 之前的历史没有 `stopReason`，后端把它归成 `reason: null` 的一桶——
      // 演示数据里 digest 最老那一轮就是这种（mock.ts 里 `run_demo_digest_1` 故意留 null），
      // 所以这条断言是硬的：少显示一桶 = 少算一轮，结论就跟着错。
      const untagged30 = (card30 ? card30.buckets : []).find(bucket => bucket.key === 'none');
      add('reason 为 null 的那一桶也在：key="none"、label 含「没记录」（历史轮次不能被静默丢掉）',
        !!untagged30 && untagged30.label.includes('没记录') && untagged30.runs > 0,
        untagged30 ? untagged30.label + ' · ' + untagged30.runs + ' 轮' : '演示里没有 null 桶（不该发生）');

      // 切档：点「7 天」必须真的重新请求一次。演示模式（`?demo=1`）**一个接口都不打**，
      // `performance.getEntriesByType('resource')` 里不会出现 `insights?days=7`——
      // 所以两条路都认：真接口跑起来看 resource timing，演示模式下看 mock 侧记的请求天数
      //（`window.__lumenInsightsDays`，0.108.0 的诊断钩子，和 0.98.0 的 `__lumenThinSuppressed` 同一套路）。
      const requestsBefore = await insightsRequests();
      const tap7 = await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedules-insights] [data-insights-days="7"]');
        if (!button) return { missing: '没有「7 天」档位' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      const card7 = await waitFor(`(() => {
        const card = document.querySelector('[data-schedules-insights]');
        if (!card || card.getAttribute('data-insights-days') !== '7') return null;
        const title = card.querySelector('.schedules-insights-title');
        const runs = card.querySelector('[data-insights-runs]');
        const value = runs ? Number((runs.textContent || '').trim()) : -1;
        return { title: title ? (title.textContent || '').replace(/\\s+/g, ' ').trim() : '', runs: value };
      })()`, 5000);
      const requestsAfter = await insightsRequests();
      const askedReal = (requestsAfter ? requestsAfter.entries : []).some(name => name.includes('insights') && name.includes('days=7'));
      const askedMock = !!(requestsAfter && Array.isArray(requestsAfter.days) && requestsAfter.days.includes(7));
      add('切到 7 天：真的重新请求了一次（演示模式看 mock 留痕 / 真接口看 resource timing），标题跟着变成「近 7 天」',
        !!tap7.ok && !!card7 && card7.title.includes('近 7 天') && card7.runs > 0 && (askedReal || askedMock),
        (card7 ? card7.title + ' · runs=' + card7.runs : '5 秒内标题没变')
          + ' · 请求=' + (askedReal ? 'resource(insights?days=7)' : askedMock ? 'mock(7)' : '没有')
          + ' · 之前=' + ((requestsBefore && requestsBefore.days) || []).join(',')
          + ' · 之后=' + ((requestsAfter && requestsAfter.days) || []).join(','));

      add('只读：卡片里除了时间窗三档与「提高一档」，没有别的操作按钮（结论归用户，其余动作在任务行里）',
        !!card30 && card30.buttons.filter(value => value !== 'other').join(',') === '30,7,90'.split(',').sort().join(',')
          && card30.buttons.filter(value => value === 'other').length === 1
          && card30.error === '',
        card30 ? '按钮=' + card30.buttons.join(',') + ' · 错误=' + (card30.error || '无') : '读不到卡片');

      // —— 「该动手的是容量，不是措辞」（0.109.0）：透视卡在桶列表与全局建议之间多了一块名单，
      // 把上面的百分比落回到**具体任务**上，并且只在这一块里给一个写操作（提高一档）。
      // 演示数据里只有晨间摘要撞过两次 8 步上限；访谈摘要（另一条 max_steps 任务）是停用态，
      // 按后端规则不进名单——所以「名单里没有它」也是一条证据，不是巧合。
      const targets109 = () => evaluate(cdp, `(() => {
        const block = document.querySelector('[data-insights-targets]');
        if (!block) return null;
        const following = (a, b) => !!(a && b && (a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING));
        const rows = [...block.querySelectorAll('[data-insights-target]')].map(node => {
          const nameNode = node.querySelector('.schedules-insights-target-name');
          const metaNode = node.querySelector('.schedules-insights-target-meta');
          const rect = node.getBoundingClientRect();
          return {
            id: String(node.getAttribute('data-insights-target') || ''),
            name: nameNode ? (nameNode.textContent || '').trim() : '',
            meta: metaNode ? (metaNode.textContent || '').replace(/\\s+/g, ' ').trim() : '',
            role: String(node.getAttribute('role') || ''),
            tab: String(node.getAttribute('tabindex') || ''),
            width: Math.round(rect.width),
            right: Math.round(rect.right),
            inside: rect.left >= 0 && rect.right <= window.innerWidth,
          };
        });
        const raise = block.querySelector('[data-insights-raise-steps]');
        const stepsNode = block.querySelector('[data-insights-steps]');
        const rect = raise ? raise.getBoundingClientRect() : null;
        const text = (block.querySelector('.schedules-insights-targets-title') || {}).textContent || '';
        const note = (block.querySelector('.schedules-insights-targets-note') || {}).textContent || '';
        return {
          rows,
          title: text.replace(/\\s+/g, ' ').trim(),
          note: note.replace(/\\s+/g, ' ').trim(),
          between: following([...document.querySelectorAll('.schedules-insights-bucket')].pop(), block)
            && following(block, document.querySelector('[data-insights-advice]')),
          steps: stepsNode ? Number((stepsNode.textContent || '').trim()) : null,
          button: raise ? {
            text: (raise.textContent || '').trim(),
            disabled: !!raise.disabled,
            height: rect ? Math.round(rect.height) : 0,
            inside: rect ? (rect.top >= 0 && rect.bottom <= window.innerHeight
              && rect.left >= 0 && rect.right <= window.innerWidth) : false,
          } : null,
          flash: [...document.querySelectorAll('[data-row-flash="1"]')]
            .map(node => String(node.getAttribute('data-schedule-row') || '')),
          scrollWidth: document.documentElement.scrollWidth,
          inner: window.innerWidth,
        };
      })()`);
      // 回访块（0.110.0）：读一次全部需要的面——判定态、那句结论、变更小字（含 ISO title）、
      // advice、以及「夹在名单与建议之间」这个位置。位置用现成的 `following` 判，和名单那条同口径。
      const capacity109 = () => evaluate(cdp, `(() => {
        const block = document.querySelector('[data-insights-capacity]');
        if (!block) return null;
        const verdictNode = block.querySelector('[data-capacity-verdict]');
        const meta = block.querySelector('.schedules-insights-capacity-meta');
        const pick = node => node ? (node.textContent || '').replace(/\\s+/g, ' ').trim() : null;
        // 位置判据在每次 evaluate 里自带一份（注入脚本不共享作用域），和名单那条同一个写法。
        const following = (a, b) => !!(a && b && (a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING));
        const rect = block.getBoundingClientRect();
        return {
          verdict: String(block.getAttribute('data-insights-capacity') || ''),
          spanVerdict: verdictNode ? String(verdictNode.getAttribute('data-capacity-verdict') || '') : null,
          line: pick(block.querySelector('.schedules-insights-capacity-line')),
          meta: pick(meta),
          metaTitle: meta ? String(meta.getAttribute('title') || '') : '',
          title: String(block.getAttribute('title') || ''),
          advice: pick(block.querySelector('[data-capacity-advice]')),
          between: following(document.querySelector('[data-insights-targets]'), block)
            && following(block, document.querySelector('[data-insights-advice]')),
          top: Math.round(rect.top), bottom: Math.round(rect.bottom),
          left: Math.round(rect.left), right: Math.round(rect.right),
          scrollWidth: document.documentElement.scrollWidth,
          inner: window.innerWidth,
        };
      })()`);

      const targetsReady = await waitFor(`(() => !!document.querySelector('[data-insights-targets]'))()`, 4000);
      const targetsBefore = await targets109();
      add('透视卡多了 div[data-insights-targets]：标题「该动手的是容量，不是措辞」+ 小字「反复撞到步数上限」，夹在桶列表与全局建议之间，且至少 1 条任务',
        !!targetsReady && !!targetsBefore && targetsBefore.rows.length >= 1
          && targetsBefore.title === '该动手的是容量，不是措辞'
          && targetsBefore.note.includes('反复撞到步数上限')
          && targetsBefore.note.includes('改提示词不会让它们变好')
          // 位置：先给分布（桶），再给该动手的任务（名单），最后给全局建议。
          && targetsBefore.between,
        targetsBefore
          ? targetsBefore.rows.length + ' 条 · 标题=' + targetsBefore.title + ' · 位置=' + (targetsBefore.between ? '桶后/建议前' : '不对')
            + ' · 小字=' + targetsBefore.note.slice(0, 60)
          : '4 秒内没有 [data-insights-targets]');

      // 点名 → 落到下面那一行：滚动 + 1.5 秒高亮（`data-row-flash="1"` 与 `.schedules-row-flash` 同生共死）。
      // 高亮只活 1.5 秒，所以点完立刻按 1.5 秒窗口等，等到了再读 class——不能先 sleep 再读。
      const tapTarget = await clickWithScript(cdp, `
        const row = document.querySelector('[data-insights-target="sched_demo_digest"]');
        if (!row) return { missing: '名单里没有晨间摘要那条' };
        row.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = row.getBoundingClientRect();
        const x = Math.round(rect.left + Math.min(rect.width - 12, 120));
        const y = Math.round(rect.top + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === row || row.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      const flashed109 = await waitFor(`(() => {
        const node = document.querySelector('[data-schedule-row="sched_demo_digest"][data-row-flash="1"]');
        if (!node) return null;
        return { cls: String(node.className || ''), at: Date.now() };
      })()`, 1500);
      // 平滑滚动还没停，位置另测一次：断言只认「1.5 秒内亮起来」这件事，滚动落点进 detail。
      await sleep(700);
      const settled109 = await evaluate(cdp, `(() => {
        const node = document.querySelector('[data-schedule-row="sched_demo_digest"]');
        if (!node) return null;
        const rect = node.getBoundingClientRect();
        return { top: Math.round(rect.top), bottom: Math.round(rect.bottom), inner: window.innerHeight,
          visible: rect.top < window.innerHeight && rect.bottom > 0 };
      })()`);
      add('点名单里那一行：1.5 秒内滚到下面同一条任务并高亮（data-row-flash="1" + .schedules-row-flash）',
        !!tapTarget.ok && !!flashed109 && flashed109.cls.includes('schedules-row-flash'),
        flashed109
          ? 'class=' + flashed109.cls + ' · 滚动落点=' + (settled109 ? settled109.top + '~' + settled109.bottom + '/' + settled109.inner + (settled109.visible ? ' 在视口' : ' 不在视口') : '读不到')
          : '1.5 秒内没亮 · 点=' + JSON.stringify(tapTarget.detail || tapTarget.spot || ''));

      add('名单按规则来：只列启用中、≥2 轮、按轮数降序、最多 5 条；每行「名字」+「N 轮 · 失败 X · 没产出 Y」（为 0 的段不写）',
        !!targetsBefore && targetsBefore.rows.length <= 5
          && targetsBefore.rows.every(row => row.name.length > 0 && /^\d+ 轮( · 失败 \d+)?( · 没产出 \d+)?$/.test(row.meta))
          && targetsBefore.rows.every(row => Number(row.meta.split(' ')[0]) >= 2)
          && targetsBefore.rows.some(row => row.id === 'sched_demo_digest'
            && row.name.includes('工作台晨间摘要') && row.meta === '2 轮 · 没产出 2')
          // 停用的任务不进名单：访谈摘要也撞过两次上限，但它 `enabled: false`。
          && !targetsBefore.rows.some(row => row.id === 'sched_demo_interview'),
        targetsBefore
          ? targetsBefore.rows.map(row => row.id + '=' + row.name + '｜' + row.meta).join(' ; ')
          : '读不到名单');

      add('每条是一个可点的整行（role=button + tabindex=0），且在卡片宽度内不溢出',
        !!targetsBefore && targetsBefore.rows.every(row => row.role === 'button' && row.tab === '0'
          && row.width > 0 && row.inside),
        targetsBefore ? targetsBefore.rows.map(row => row.id + '：role=' + row.role + '/tab=' + row.tab + '/w=' + row.width).join(' ; ') : '读不到名单');

      // 32 那一档（按钮 disabled + 文案「上限已是 32」）在演示里**不单独造态**：
      // mock 的 `settings.maxTurnSteps` 被 `DEMO_MAX_TURN_STEPS = 8` 钉住（这一组要断言「提到 12」），
      // 而它只能通过这颗按钮往上加；为了造 32 得连点三次，三次的中间态会把上面「提到 12」的断言踩掉。
      // 分支由渲染层 `steps >= STEP_LIMIT_MAX` 一个三元统一保证（tsc 会检查），这里只留说明。
      add('按钮文案带目标值：「把上限提到 12」（演示上限 8），旁边先写「当前上限 8 步」且按钮可点',
        !!targetsBefore && targetsBefore.steps === 8 && !!targetsBefore.button
          && targetsBefore.button.text.includes('把上限提到 12') && !targetsBefore.button.disabled,
        targetsBefore
          ? 'steps=' + targetsBefore.steps + ' · 按钮=' + (targetsBefore.button ? targetsBefore.button.text + (targetsBefore.button.disabled ? '(禁用)' : '') : '无')
          : '读不到按钮');

      // —— 回访块（0.110.0）：回答「上次提高上限到底有没有用」。演示默认 `no-effect`——
      // 8 步提到 12 步之后，变更前就撞过上限的那批任务又跑了 3 轮、其中 1 轮仍在撞。
      // 这一段必须跑在 `tapRaise` 之前：确认之后 mock 会把这条记录改写成 `pending`（真后端也是
      // 保存设置那一刻写一条），后面的断言要的就是那个「刚改完、还没跑过」的状态。
      const capacityReady = await waitFor(`(() => !!document.querySelector('[data-insights-capacity]'))()`, 4000);
      const capacityBefore = await capacity109();
      add('透视卡多了 div[data-insights-capacity]：夹在名单与全局建议之间，演示默认 data-capacity-verdict="no-effect"',
        !!capacityReady && !!capacityBefore && capacityBefore.verdict === 'no-effect'
          && capacityBefore.spanVerdict === 'no-effect' && capacityBefore.between,
        capacityBefore
          ? 'verdict=' + capacityBefore.verdict + '/' + capacityBefore.spanVerdict
            + ' · 位置=' + (capacityBefore.between ? '名单后/建议前' : '不对')
          : '4 秒内没有 [data-insights-capacity]');

      // 数字来自服务端（`stillMaxSteps` / `runs`），界面不自己推：演示里 3 轮里还撞 1 轮。
      const stillHit = (capacityBefore && capacityBefore.line ? capacityBefore.line : '').match(/仍然撞了 (\d+) 次（共 (\d+) 轮）/);
      add('判定句说「仍然撞了 M 次（共 N 轮）」：M/N 就是 stillMaxSteps/runs（1/3），「仍然撞了」与「共」都在',
        !!stillHit && stillHit[1] === '1' && stillHit[2] === '3'
          && capacityBefore.line.includes('仍然撞了') && capacityBefore.line.includes('共'),
        capacityBefore ? '判定句=' + capacityBefore.line : '读不到判定句');

      add('no-effect 带 p[data-capacity-advice]：把话头递给「工具调用没收敛」，而不是「再提一档」',
        !!capacityBefore && !!capacityBefore.advice
          && capacityBefore.advice.includes('问题多半不在步数')
          && capacityBefore.advice.includes('工具调用没收敛')
          && !capacityBefore.advice.includes('再提'),
        capacityBefore ? 'advice=' + (capacityBefore.advice || '无') : '读不到 advice');

      add('title 写明判定口径；小字是「8 步 → 12 步 · MM-DD HH:mm」（自己拼的，不吃 locale），原始 ISO 在 title 里',
        !!capacityBefore
          && capacityBefore.title.includes('只看变更前撞过上限')
          && /^8 步 → 12 步 · \d{2}-\d{2} \d{2}:\d{2}$/.test(capacityBefore.meta || '')
          && /^\d{4}-\d{2}-\d{2}T/.test(capacityBefore.metaTitle),
        capacityBefore
          ? 'title=' + capacityBefore.title.slice(0, 56) + ' · 小字=' + capacityBefore.meta
            + ' · ISO=' + capacityBefore.metaTitle.slice(0, 19)
          : '读不到');

      // —— 连续两次调高都没用（0.111.0）：判定在后端（`noEffectStreak` / `advice`），界面只负责
      // 直说「步数不是瓶颈」并给一个跳去那一轮的出口。这一段同样必须跑在 `tapRaise` 之前：
      // 确认之后 mock 把记录改写成 `pending`（连续计数归零），上面那块结论就该消失。
      const streak109 = () => evaluate(cdp, `(() => {
        const block = document.querySelector('[data-insights-capacity]');
        if (!block) return null;
        const streak = block.querySelector('[data-capacity-streak]');
        const lineNode = block.querySelector('.schedules-insights-capacity-line');
        const link = document.querySelector('[data-insights-target] [data-target-open-run]');
        const rectOf = node => (node ? node.getBoundingClientRect() : null);
        const style = streak ? getComputedStyle(streak) : null;
        const streakRect = rectOf(streak);
        const lineRect = rectOf(lineNode);
        const linkRect = rectOf(link);
        const linkRow = link ? link.closest('[data-insights-target]') : null;
        const rowRect = rectOf(linkRow);
        return {
          blockVerdict: String(block.getAttribute('data-insights-capacity') || ''),
          streak: streak ? {
            text: (streak.textContent || '').replace(/\\s+/g, ' ').trim(),
            value: String(streak.getAttribute('data-capacity-streak') || ''),
            bg: style ? style.backgroundColor : '',
            icon: !!streak.querySelector('svg'),
            top: streakRect ? Math.round(streakRect.top) : 0,
            height: streakRect ? Math.round(streakRect.height) : 0,
            // 位置：结论段必须是这一块里的第一个孩子（压在三态判定之上）。
            beforeLine: !!(streakRect && lineRect && lineRect.top >= streakRect.top)
              && block.firstElementChild === streak,
            parent: String(streak.parentElement && streak.parentElement.getAttribute('data-insights-capacity')),
          } : null,
          link: link ? {
            href: String(link.getAttribute('href') || ''),
            target: String(link.getAttribute('target') || ''),
            rel: String(link.getAttribute('rel') || ''),
            title: String(link.getAttribute('title') || ''),
            text: (link.textContent || '').trim(),
            row: String(linkRow && linkRow.getAttribute('data-insights-target') || ''),
            height: linkRect ? Math.round(linkRect.height) : 0,
            // 在同一行内（行自己带 padding，留 1px 容差）且靠右。
            inRow: !!(linkRect && rowRect) && linkRect.left >= rowRect.left - 1
              && linkRect.right <= rowRect.right + 1
              && linkRect.right >= rowRect.left + rowRect.width / 2,
          } : null,
          links: [...document.querySelectorAll('[data-target-open-run]')].length,
          // 名单里每一行有没有链接 + 下面任务行（含未撞线的）有没有链接：null 分支就靠这个断言。
          rows: [...document.querySelectorAll('[data-insights-target]')].map(node => ({
            id: String(node.getAttribute('data-insights-target') || ''),
            link: !!node.querySelector('[data-target-open-run]'),
          })),
          scheduleRows: [...document.querySelectorAll('[data-schedule-row]')].map(node => ({
            id: String(node.getAttribute('data-schedule-row') || ''),
            link: !!node.querySelector('[data-target-open-run]'),
          })),
          flash: [...document.querySelectorAll('[data-row-flash="1"]')]
            .map(node => String(node.getAttribute('data-schedule-row') || '')),
          scrollY: Math.round(window.scrollY),
          url: String(location.href),
          scrollWidth: document.documentElement.scrollWidth,
          inner: window.innerWidth,
        };
      })()`);

      const streakReady = await waitFor(`(() => !!document.querySelector('[data-capacity-streak]'))()`, 4000);
      const streakBefore = await streak109();
      add('连续两次调高都没用时多出 p[data-capacity-streak]：在 div[data-insights-capacity] 内部最上面（三态判定之前）、琥珀底 + 图标',
        !!streakReady && !!streakBefore && !!streakBefore.streak
          && streakBefore.blockVerdict === 'no-effect'
          && streakBefore.streak.parent === 'no-effect'
          && streakBefore.streak.beforeLine
          && streakBefore.streak.icon
          && !!streakBefore.streak.bg && streakBefore.streak.bg !== 'rgba(0, 0, 0, 0)'
          && !/^rgb\(0, 0, 0\)$/.test(streakBefore.streak.bg),
        streakBefore && streakBefore.streak
          ? 'text=' + streakBefore.streak.text.slice(0, 46) + ' · 位置=' + (streakBefore.streak.beforeLine ? '块首/判定之前' : '不对')
            + ' · 底=' + streakBefore.streak.bg + ' · 图标=' + (streakBefore.streak.icon ? '有' : '无')
          : '4 秒内没有 [data-capacity-streak]');

      // 文案是后端 `advice` 的原话（这里用 mock 里那份演示文案），前端没有第二套判断。
      add('streak 段直接说「步数不是瓶颈」：文案用后端 advice 原样（连续第 2 次），不再由前端另拼一套',
        !!streakBefore && !!streakBefore.streak
          && streakBefore.streak.text.includes('步数不是瓶颈')
          && streakBefore.streak.text.includes('连续 2 次')
          && streakBefore.streak.text.includes('把步花在哪些工具上')
          && streakBefore.streak.value === '2'
          && !streakBefore.streak.text.includes('再提一档'),
        streakBefore && streakBefore.streak ? 'data-capacity-streak=' + streakBefore.streak.value + ' · ' + streakBefore.streak.text : '读不到 streak 段');

      const openRun = streakBefore && streakBefore.link ? streakBefore.link : null;
      add('名单里撞过线那一行右侧有 a[data-target-open-run]=「看那一轮」：href=/?session=welcome&message=msg_demo_digest_run，target=_blank + rel 含 noopener',
        !!openRun
          && /^\/\?session=[^&]+&message=[^&]+$/.test(openRun.href)
          && openRun.href.includes('session=welcome') && openRun.href.includes('message=msg_demo_digest_run')
          && openRun.target === '_blank' && /\bnoopener\b/.test(openRun.rel)
          && openRun.row === 'sched_demo_digest' && openRun.text === '看那一轮',
        openRun
          ? 'href=' + openRun.href + ' · target=' + openRun.target + ' · rel=' + openRun.rel + ' · 行=' + openRun.row
          : '名单里没有 [data-target-open-run]');

      add('链接 title 写明看什么（「把步数花在哪些工具上」），且落在同一行右侧、不把卡片撑出横向滚动',
        !!openRun && !!streakBefore
          && openRun.title.includes('把步数花在哪些工具上')
          && openRun.inRow && openRun.height > 0
          && !!streakBefore.streak && streakBefore.streak.height >= 16
          && streakBefore.scrollWidth <= streakBefore.inner + 2,
        openRun
          ? 'title=' + openRun.title + ' · 行内=' + (openRun.inRow ? '是' : '否') + ' · 高=' + openRun.height
            + ' · scrollWidth=' + (streakBefore ? streakBefore.scrollWidth : '?') + '/' + (streakBefore ? streakBefore.inner : '?')
          : '读不到链接');

      // 点「看那一轮」是要跳走，不是让本页滚到任务行：scrollY 不动、URL 不变、也不亮行。
      // 链接 `target=_blank`，真点会多开一个标签页——那个标签页与这一组的 CDP 会话无关，不影响断言。
      const beforeClick = streakBefore ? { y: streakBefore.scrollY, url: streakBefore.url } : null;
      // `?demo=1` 首屏那轮演示对话会请求审批，全局 ApprovalDialog 可能刚好盖上链接（点被 `div.modal-overlay`
      // 挡住）。按 Esc 关掉再点一次——这是时序假红，不是我们要断言的「点了会滚到任务行」。
      const tapOpenRunScript = `
        const link = document.querySelector('[data-insights-target] [data-target-open-run]');
        if (!link) return { missing: '没有「看那一轮」' };
        link.scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'instant' });
        const rect = link.getBoundingClientRect();
        const x = Math.round(rect.left + rect.width / 2);
        const y = Math.round(rect.top + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, scrollY: Math.round(window.scrollY), url: String(location.href),
          // 这一组前面的断言已经点过任务行、行还亮着（flashRow 的高亮会留一会儿），
          // 所以这里记下点击前的亮点，后面只断言「没有多出新的亮点」。
          flash: [...document.querySelectorAll('[data-row-flash="1"]')]
            .map(node => String(node.getAttribute('data-schedule-row') || '')).join(','),
          inside: !!hit && (hit === link || link.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`;
      let tapOpenRun = await clickWithScript(cdp, tapOpenRunScript);
      if (!tapOpenRun.ok && /modal-overlay/.test(String(tapOpenRun.detail || ''))) {
        await dismiss();
        await sleep(200);
        tapOpenRun = await clickWithScript(cdp, tapOpenRunScript);
      }
      await sleep(600);
      const afterOpenRun = await evaluate(cdp, `(() => ({
        scrollY: Math.round(window.scrollY),
        url: String(location.href),
        flash: [...document.querySelectorAll('[data-row-flash="1"]')]
          .map(node => String(node.getAttribute('data-schedule-row') || '')),
      }))()`);
      // `clickWithScript` 把坐标脚本的返回值放在 `spot` 里（`detail` 只在失败时是一句话）。
      const tapRun = tapOpenRun && tapOpenRun.spot ? tapOpenRun.spot : {};
      add('点「看那一轮」：本页不滚动（scrollY 变化 < 4px）、URL 不变、也不触发整行的 flashRow',
        !!tapOpenRun && !!tapOpenRun.ok && !!tapRun.inside
          && !!afterOpenRun
          && Math.abs((afterOpenRun.scrollY ?? 0) - (tapRun.scrollY ?? 0)) < 4
          && afterOpenRun.url === (beforeClick ? beforeClick.url : '')
          // 亮过的行可能在这 600ms 里自己熄掉（高亮是限时的），所以只断言「没有多出新的亮点」。
          && afterOpenRun.flash.every(id => String(tapRun.flash || '').split(',').includes(id)),
        '点=' + JSON.stringify({ x: tapRun.x, y: tapRun.y, hit: tapRun.hit })
          + ' · scrollY ' + (tapRun.scrollY ?? '?') + '→' + (afterOpenRun ? afterOpenRun.scrollY : '?')
          + ' · URL ' + (afterOpenRun && afterOpenRun.url === (beforeClick ? beforeClick.url : '') ? '没变' : '变了')
          + ' · flash=' + (afterOpenRun ? afterOpenRun.flash.join(',') || '无' : '?')
          + '（点击前 ' + ((tapRun.flash || '无')) + '）');

      // `lastMessageId` 为 null 的行不渲染链接（死链比没有链接更糟）：演示里没撞过步数上限的
      // 那两条任务行一条链接都没有，名单里也只有撞过线的晨间摘要带链接。
      add('lastMessageId 为空的行不渲染「看那一轮」：只有撞过步数上限那条有链接，其余任务行一条都没有',
        !!streakBefore
          && streakBefore.links === 1
          && streakBefore.rows.length > 0
          && streakBefore.rows.every(row => row.link === (row.id === 'sched_demo_digest'))
          && streakBefore.scheduleRows.every(row => !row.link)
          && ['sched_demo_weekly', 'sched_demo_interview']
            .every(id => streakBefore.scheduleRows.some(row => row.id === id && !row.link)),
        streakBefore
          ? '链接=' + streakBefore.links + ' · 名单带链接=' + (streakBefore.rows.filter(row => row.link).map(row => row.id).join(',') || '无')
            + ' · 未撞线行（名单外）带链接=' + (streakBefore.scheduleRows.filter(row => row.link).map(row => row.id).join(',') || '无')
            + ' · 名单行=' + streakBefore.rows.map(row => row.id + (row.link ? '✓链接' : '✗无链接')).join(' ')
          : '读不到名单/任务行');

      // ?demo=1 首屏会自动跑一轮演示对话，它请求审批 → 全局 ApprovalDialog 会在某个时刻盖上整页
      // （「提高一档」这两颗按钮都在卡片与浮层里，正好会被挡住）。照 `clickResume` 的老办法：被挡就按页面
      // 正常路径按 Esc 关掉再点一次——时序造成的假红不是我们想断言的。
      const clickThroughOverlay = async script => {
        let click = await clickWithScript(cdp, script);
        if (!click.ok && /modal-overlay/.test(String(click.detail || ''))) {
          await dismiss();
          await sleep(120);
          click = await clickWithScript(cdp, script);
        }
        return click;
      };
      const tapRaise = await clickThroughOverlay(`
        const button = document.querySelector('[data-insights-raise-steps]');
        if (!button) return { missing: '没有提高一档按钮' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.left + rect.width / 2);
        const y = Math.round(rect.top + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      const dialog109 = await waitFor(`(() => {
        const box = document.querySelector('[data-raise-steps-dialog]');
        if (!box) return null;
        const text = (box.textContent || '').replace(/\\s+/g, ' ').trim();
        const change = box.querySelector('[data-raise-steps-change]');
        const confirm = box.querySelector('[data-raise-steps-confirm]');
        return {
          text,
          change: change ? (change.textContent || '').replace(/\\s+/g, ' ').trim() : '',
          role: String(box.getAttribute('role') || ''),
          confirm: confirm ? (confirm.textContent || '').replace(/\\s+/g, ' ').trim() : '',
        };
      })()`, 4000);
      add('点按钮：浮层写「现在 8 步 → 12 步」，并说清影响面（所有会话的下一轮都生效；在跑的那一轮不变）',
        !!tapRaise.ok && !!dialog109 && dialog109.role === 'dialog'
          && dialog109.change === '现在 8 步 → 12 步'
          && dialog109.text.includes('所有会话的下一轮都生效')
          && dialog109.text.includes('已经在跑的那一轮不变'),
        dialog109 ? dialog109.change + ' · 影响=' + (dialog109.text.includes('所有会话的下一轮都生效') ? '有' : '缺') : '4 秒内没有浮层');

      const tapConfirm = await clickThroughOverlay(`
        const button = document.querySelector('[data-raise-steps-confirm]');
        if (!button) return { missing: '浮层里没有确认按钮' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.left + rect.width / 2);
        const y = Math.round(rect.top + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      const raised109 = await waitFor(`(() => {
        const toast = [...document.querySelectorAll('.toast')]
          .map(node => (node.textContent || '').replace(/\\s+/g, ' ').trim()).join(' | ');
        const button = document.querySelector('[data-insights-raise-steps]');
        const stepsNode = document.querySelector('[data-insights-steps]');
        const value = {
          toast,
          open: !!document.querySelector('[data-raise-steps-dialog]'),
          button: button ? (button.textContent || '').trim() : '',
          disabled: button ? !!button.disabled : null,
          steps: stepsNode ? Number((stepsNode.textContent || '').trim()) : null,
        };
        return value.toast.includes('步数上限已改为 12') && !value.open
          && value.button.includes('把上限提到 16') && value.steps === 12 ? value : null;
      })()`, 6000);
      add('确认：toast「步数上限已改为 12」、浮层关掉，按钮跟着变成「把上限提到 16」（settings 真被 patch、insights 与列表一起重拉）',
        !!tapConfirm.ok && !!raised109,
        raised109
          ? 'toast=' + raised109.toast.slice(0, 60) + ' · 按钮=' + raised109.button + ' · steps=' + raised109.steps
          : '6 秒内没看到 12 / 16 的组合（可能在保存或没重拉）');

      const afterRaise109 = await targets109();
      add('改完重拉：名单还在、当前上限是 12、页面没有横向溢出（重拉没把这块画坏）',
        !!afterRaise109 && afterRaise109.rows.length >= 1 && afterRaise109.steps === 12
          && afterRaise109.rows.some(row => row.id === 'sched_demo_digest')
          && afterRaise109.scrollWidth <= afterRaise109.inner + 2,
        afterRaise109
          ? 'rows=' + afterRaise109.rows.map(row => row.id).join(',') + ' · steps=' + afterRaise109.steps
            + ' · scrollWidth=' + afterRaise109.scrollWidth + '/' + afterRaise109.inner
          : '重拉后读不到名单');

      // 保存 `max_turn_steps` 的那一刻后端就写一条变更记录（`runs = 0`）⇒ 刚改完必然是 `pending`：
      // 这时候说「没用」是编的，说「好了」也是编的。真后端与 mock 同一套语义，断言就钉在这里。
      const capacityAfter = await capacity109();
      add('确认之后回访变 pending：data-capacity-verdict="pending"，结论句换成「改完还没跑过 · 等下一轮」',
        !!capacityAfter && capacityAfter.verdict === 'pending' && capacityAfter.spanVerdict === 'pending'
          && (capacityAfter.line || '').includes('改完还没跑过') && (capacityAfter.line || '').includes('下一轮'),
        capacityAfter
          ? 'verdict=' + capacityAfter.verdict + ' · 判定句=' + capacityAfter.line
          : '改完读不到 [data-insights-capacity]');

      add('刚改完不再给 advice、也不再说「仍然撞了」：结论要等那几条任务真的跑过一轮才说得出口',
        !!capacityAfter && capacityAfter.advice === null
          && !(capacityAfter.line || '').includes('仍然撞了')
          && capacityAfter.title.includes('只看变更前撞过上限'),
        capacityAfter
          ? 'advice=' + (capacityAfter.advice || '无') + ' · 口径还在 title=' + capacityAfter.title.includes('只看变更前撞过上限')
          : '读不到回访块');

      add('pending 的小字还是「8 步 → 12 步」（fromValue 取的是改之前那个值），ISO 原样留在 title',
        !!capacityAfter && /^8 步 → 12 步 · \d{2}-\d{2} \d{2}:\d{2}$/.test(capacityAfter.meta || '')
          && /^\d{4}-\d{2}-\d{2}T/.test(capacityAfter.metaTitle),
        capacityAfter
          ? '小字=' + capacityAfter.meta + ' · ISO=' + capacityAfter.metaTitle.slice(0, 19)
          : '读不到');

      // 0.111.0：`pending` 是「刚改完、一轮都还没跑」，这时候没有「连续两次都没用」这回事——
      // streak 段与 advice 一起撤掉（mock 在 `updateSettings` 里把计数归零，真后端同一套语义）。
      const streakAfter = await evaluate(cdp, `(() => {
        const block = document.querySelector('[data-insights-capacity]');
        return {
          block: !!block,
          verdict: block ? String(block.getAttribute('data-insights-capacity') || '') : '',
          streak: !!document.querySelector('[data-capacity-streak]'),
          text: block ? (block.textContent || '').replace(/\\s+/g, ' ').trim().slice(0, 48) : '',
        };
      })()`);
      add('确认「把上限提到 12」之后 streak 段整条消失：[data-capacity-streak] 不再存在，块回到 pending 三态',
        !!streakAfter && streakAfter.block && streakAfter.verdict === 'pending' && !streakAfter.streak,
        streakAfter
          ? '块=' + (streakAfter.block ? '在' : '没了') + ' · verdict=' + streakAfter.verdict
            + ' · streak=' + (streakAfter.streak ? '还在' : '已撤')
            + ' · 块内首句=' + streakAfter.text.slice(0, 32)
          : '读不到回访块');

      await dismiss();
      const beforeResume = await interviewState();
      add('种子里的访谈行：状态「已自动暂停」+ 原因块两行截断（title 是全文），操作列没有「停用」',
        !!beforeResume && beforeResume.chip === '已自动暂停' && beforeResume.paused
          && beforeResume.text.includes('连续 5 轮') && !beforeResume.toggle && beforeResume.resume === '恢复运行',
        beforeResume ? beforeResume.chip + ' · ' + beforeResume.text.slice(0, 40) + ' · toggle=' + (beforeResume.toggle || '无') : '读不到访谈行');

      // —— 救急浮层（0.103.0）：暂停行多了「看看怎么办」。点开先看「为什么」（停因分布 + 最近几轮），
      // 再拿一份**可编辑**的提示词草稿：改完按「用这份提示词恢复」= PATCH 提示词 + resume 两次调用，
      // 按「只恢复」= 直接 resume。整段必须在下面第一次 clickResume 之前跑（那时访谈行还是「已自动暂停」）。
      const rescueOpen = async () => {
        const tap = () => clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-row="sched_demo_interview"] [data-schedule-rescue]');
        if (!button) return { missing: '没有 [data-schedule-rescue]' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, width: Math.round(rect.width), height: Math.round(rect.height),
          inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
        let click = await tap();
        if (!click.ok && /modal-overlay/.test(String(click.detail || ''))) {
          await dismiss();
          click = await tap();
        }
        return click;
      };
      // 浮层里的按钮走同一套真鼠标：浮层是 fixed 居中的，点得到才算数。
      const tapRescue = selector => clickWithScript(cdp, `
        const button = document.querySelector('${selector}');
        if (!button) return { missing: '浮层里没有 ${selector}' };
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, width: Math.round(rect.width), height: Math.round(rect.height),
          inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      const rescueLoaded = () => waitFor(`(() => {
        const dialog = document.querySelector('[data-schedule-rescue-dialog]');
        const headline = dialog && dialog.querySelector('[data-rescue-headline]');
        return !!headline && (headline.textContent || '').trim() ? true : null;
      })()`, 8000);
      const rescueState = () => evaluate(cdp, `(() => {
        const dialog = document.querySelector('[data-schedule-rescue-dialog]');
        const text = node => ((node && node.textContent) || '').replace(/\\s+/g, ' ').trim();
        const draft = dialog && dialog.querySelector('[data-rescue-draft]');
        return {
          open: !!dialog,
          modal: dialog ? dialog.getAttribute('aria-modal') : '',
          role: dialog ? dialog.getAttribute('role') : '',
          title: dialog ? text(dialog.querySelector('h2')) : '',
          headline: dialog ? text(dialog.querySelector('[data-rescue-headline]')) : '',
          detail: dialog ? text(dialog.querySelector('[data-rescue-detail]')) : '',
          reasons: dialog ? [...dialog.querySelectorAll('[data-rescue-reasons] li')].map(text) : [],
          runs: dialog ? dialog.querySelectorAll('[data-rescue-runs] li').length : 0,
          suggestions: dialog ? [...dialog.querySelectorAll('[data-rescue-suggestions] li')].map(text) : [],
          suggestionTags: dialog ? [...dialog.querySelectorAll('[data-rescue-suggestions] li *')].map(node => String(node.tagName).toLowerCase()) : [],
          draft: draft ? draft.value : '',
          draftRows: draft ? String(draft.getAttribute('rows') || '') : '',
          clauseNote: dialog ? text(dialog.querySelector('[data-rescue-clause-note]')) : '',
          focusRescue: !!document.activeElement && document.activeElement.hasAttribute('data-schedule-rescue'),
          toast: [...document.querySelectorAll('.toast')].map(text).join(' | '),
        };
      })()`);
      // 历史条数从行内「运行历史」里数出来，别在断言里写死数字：浮层里的轮次必须和它对得上。
      const runsToggle = `(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_interview"]');
        const toggle = row && row.querySelector('[data-schedule-runs-toggle]');
        // 面板里的行才是「记录」：操作列的「执行/重试」按钮也带 data-schedule-run=""，
        // 用它做「有没有展开」的判断会永远为真，面板就永远打不开。
        if (toggle && !row.querySelector('li[data-schedule-run]')) toggle.click();
        return true;
      })()`;
      const runsCount = `(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_interview"]');
        if (!row) return null;
        const toggle = row.querySelector('[data-schedule-runs-toggle]');
        const badge = row.querySelector('[data-schedule-runs-count]');
        // 只数面板里的 li：「data-schedule-run」这个属性名同时挂在操作列的「执行/重试」按钮上，
        // 不带 li 前缀会把按钮也当成一条记录（0.105.0 之前访谈行只有一条记录，恰好凑成了 1，没露）。
        const items = row.querySelectorAll('li[data-schedule-run]').length;
        // 按钮上的条数和面板里真的渲染出来的行数必须自己先对上，再拿去做交叉断言：
        // 0.105.0 起访谈行有两条记录，只读面板会在「刚展开、还在渲染」的那一帧读到 0。
        const count = badge ? Number((badge.textContent || '').trim()) : Number.NaN;
        if (!Number.isFinite(count) || count <= 0) return null;
        return items === count ? count : null;
      })()`;
      await evaluate(cdp, runsToggle);
      const historyCount = (await waitFor(runsCount, 6000)) || 0;
      // 收回去：后面那组「运行历史」自己还会展开一次，别让它读到已经开着的面板。
      await evaluate(cdp, runsToggle);
      await sleep(250);

      const openedRescue = await rescueOpen();
      const headlined = await rescueLoaded();
      const rescueA = await rescueState();
      add('暂停行有「看看怎么办」：点开是 role=dialog 浮层，标题「救急：访谈摘要回灌」+ [data-rescue-headline]',
        openedRescue.ok && !!headlined && rescueA.open && rescueA.role === 'dialog' && rescueA.modal === 'true'
          && rescueA.title === '救急：访谈摘要回灌' && rescueA.headline.includes('撞到步数上限')
          && rescueA.detail.length > 10,
        openedRescue.ok
          ? rescueA.title + ' · headline=' + rescueA.headline.slice(0, 46)
          : openedRescue.detail);
      add('停因分布至少一项（「label × count」），最近几轮条数 == 该行运行历史条数（≤5）',
        rescueA.reasons.length >= 1 && rescueA.reasons.every(text => /× \d+$/.test(text))
          && historyCount >= 1 && rescueA.runs === historyCount && rescueA.runs <= 5,
        '历史=' + historyCount + ' · 浮层=' + rescueA.runs + ' · reasons=' + rescueA.reasons.join(' / '));
      add('「可以试试」至少一条，且纯文本渲染（反引号原样，没有 code/strong 元素）',
        rescueA.suggestions.length >= 1 && rescueA.suggestionTags.length === 0
          && rescueA.suggestions.some(text => text.includes('`max_turn_steps`')),
        rescueA.suggestions.length + ' 条 · 首个=' + (rescueA.suggestions[0] || '').slice(0, 60)
          + ' · 子元素=' + (rescueA.suggestionTags.join(',') || '无'));
      add('草稿 textarea：以原 prompt 开头、末尾追加「收敛条件：…」、rows=6（本行原本没有这句）',
        rescueA.draftRows === '6'
          && rescueA.draft.startsWith('把最近一轮访谈记录里的阻力点提炼成三条主题。')
          && rescueA.draft.includes('收敛条件：')
          && rescueA.draft.split('\n').slice(-1)[0].startsWith('收敛条件：')
          && rescueA.clauseNote === '',
        'rows=' + rescueA.draftRows + ' · 草稿 ' + rescueA.draft.length + ' 字 · 末行='
          + rescueA.draft.split('\n').slice(-1)[0].slice(0, 24) + ' · 已有条件提示=' + (rescueA.clauseNote || '无'));

      const cancelTap = await tapRescue('[data-rescue-cancel]');
      const cancelClosed = await waitFor(`(() => !document.querySelector('[data-schedule-rescue-dialog]'))()`, 6000);
      const cancelState = await rescueState();
      add('点「取消」：浮层消失、焦点回到触发按钮（键盘用户不掉回页面顶部）',
        cancelTap.ok && !!cancelClosed && !cancelState.open && cancelState.focusRescue,
        cancelTap.ok ? 'open=' + cancelState.open + ' · 焦点在触发按钮=' + cancelState.focusRescue : cancelTap.detail);

      // 再开一次，点「只恢复」：不动提示词，只把它放回队列——toast 沿用「恢复运行」那条文案。
      const reopenRescue = await rescueOpen();
      const reheadlineRescue = await rescueLoaded();
      const onlyTap = await tapRescue('[data-rescue-only]');
      const onlyDone = await waitFor(`(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_interview"]');
        if (!row) return null;
        const chip = row.querySelector('.schedules-chip');
        return !!chip && (chip.textContent || '').trim() === '启用' && !row.querySelector('[data-schedule-paused]') ? true : null;
      })()`, 8000);
      const onlyState = await rescueState();
      const onlyRow = await interviewState();
      add('「只恢复」：状态变「启用」、[data-schedule-paused] 消失、浮层关闭、toast 含「已恢复」',
        reopenRescue.ok && !!reheadlineRescue && onlyTap.ok && !!onlyDone && !onlyState.open && /已恢复/.test(onlyState.toast),
        onlyRow ? 'chip=' + onlyRow.chip + ' · paused=' + (onlyRow.paused ? '还在' : '没了') + ' · toast=' + onlyState.toast.slice(0, 60) : '读不到行');

      // 「用这份提示词恢复」：刷新回种子（这一行重新是「已自动暂停」），再走两次调用那一路。
      // 演示是内存态，所以**不**断言提示词落库；断言的是「点完浮层关掉 + toast 说提示词已更新」。
      await cdp.send('Page.reload', { ignoreCache: true }).catch(() => {});
      await waitForDom(cdp);
      await dismiss();
      const seededAgain = await waitFor(`(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_interview"]');
        const block = row && row.querySelector('[data-schedule-paused]');
        return !!(block && (block.textContent || '').includes('连续 5 轮'));
      })()`, 8000);
      const applyOpen = await rescueOpen();
      const applyLoaded = await rescueLoaded();
      const applyTap = await tapRescue('[data-rescue-apply]');
      const applyClosed = await waitFor(`(() => !document.querySelector('[data-schedule-rescue-dialog]'))()`, 9000);
      const appliedState = await rescueState();
      add('「用这份提示词恢复」（PATCH 提示词 + resume）：浮层关闭并 toast「提示词已更新」',
        !!seededAgain && applyOpen.ok && !!applyLoaded && applyTap.ok && !!applyClosed
          && !appliedState.open && /提示词已更新/.test(appliedState.toast),
        applyTap.ok
          ? 'open=' + appliedState.open + ' · toast=' + appliedState.toast.slice(0, 70)
          : applyTap.detail);
      // 交还给后面那段既有流程：它假定访谈行在种子态（「已自动暂停」）下被 resume 一次。
      await cdp.send('Page.reload', { ignoreCache: true }).catch(() => {});
      await waitForDom(cdp);
      await dismiss();
      await waitFor(`(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_interview"]');
        return !!row && !!row.querySelector('[data-schedule-paused]');
      })()`, 8000);

      const resumeClick = await clickResume();
      const resumed = await waitFor(`(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_interview"]');
        if (!row) return null;
        const chip = row.querySelector('.schedules-chip');
        if (!chip || (chip.textContent || '').trim() !== '启用') return null;
        return true;
      })()`, 6000);
      const afterResume = await interviewState();
      add('点「恢复运行」（真鼠标命中）：状态回到「启用」、行下原因块消失',
        resumeClick.ok && !!resumed && !!afterResume && afterResume.state === 'on' && !afterResume.paused
          && !afterResume.text,
        !resumeClick.ok ? resumeClick.detail : (afterResume ? 'chip=' + afterResume.chip + ' · paused=' + (afterResume.paused ? '还在' : '没了') : '6 秒内没恢复'));
      add('恢复后「停用」按钮回来，toast 说清「已恢复…下一轮 tick 就会跑，先确认提示词已改」',
        !!afterResume && afterResume.toggle === '停用' && !afterResume.resume
          && /已恢复「访谈摘要回灌」：下一轮 tick 就会跑，先确认提示词已改/.test(afterResume.toast),
        afterResume ? 'toggle=' + (afterResume.toggle || '无') + ' · toast=' + afterResume.toast : '没有恢复态');

      // 演示模式的内存态：刷新即回种子（mock.ts 的 scheduleSeeds() 在模块加载时重建三条）。
      // 所以这里**不**断言「刷新后仍是启用」——那不是演示模式的既定行为，而是会红得没道理的断言。
      // 断言的是「resume 只活在当前会话里、没被写进种子」：刷新后那一行重新是种子的「已自动暂停」，
      // 原因块与文案都回来了。跨刷新的持久化不是这一页的事（真后端由 resume 端点保证）。
      await cdp.send('Page.reload', { ignoreCache: true }).catch(() => {});
      await waitForDom(cdp);
      await dismiss();
      const reloaded = await waitFor(`(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_interview"]');
        const block = row && row.querySelector('[data-schedule-paused]');
        return block && (block.textContent || '').includes('连续 5 轮');
      })()`, 8000);
      const reloadedState = await interviewState();
      add('刷新回到种子：resume 不跨刷新（重新显示「已自动暂停」+ 原因块，带 pausedReason 的种子还在）',
        !!reloaded && !!reloadedState && reloadedState.chip === '已自动暂停' && reloadedState.paused,
        reloadedState ? 'chip=' + reloadedState.chip + ' · ' + reloadedState.text.slice(0, 32) : '刷新后读不到种子');

      // 后面的失败筛选 / 重试 / 启停流程按「访谈行是启用 + 带 lastError」的原形状跑：刷新后再恢复一次。
      await dismiss();
      const again = await clickResume();
      const againDone = again.ok ? await waitFor(`(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_interview"]');
        const chip = row && row.querySelector('.schedules-chip');
        return !!chip && (chip.textContent || '').trim() === '启用' && !row.querySelector('[data-schedule-paused]');
      })()`, 6000) : null;
      if (!againDone) {
        add('刷新后再恢复一次（后续流程依赖启用态）', false, again.detail || '6 秒内没恢复');
        return checks;
      }

      // —— 最近结果（0.97.0）：真鼠标点正文展开/收起；跳转入口只在有 lastMessageId 时出现。
      const resultState = async id => evaluate(cdp, `(() => {
        const row = document.querySelector('[data-schedule-row="${id}"]');
        const block = row && row.querySelector('[data-schedule-result]');
        const text = block && block.querySelector('.schedules-result-text');
        const link = block && block.querySelector('[data-schedule-result-link]');
        return {
          state: block ? block.getAttribute('data-schedule-result') : 'missing',
          height: text ? Math.round(text.getBoundingClientRect().height) : 0,
          chars: text ? (text.textContent || '').length : 0,
          link: !!link,
          href: link ? String(link.getAttribute('href') || '') : '',
          linkTitle: link ? String(link.getAttribute('title') || '') : '',
          linkText: link ? (link.textContent || '').trim() : '',
        };
      })()`);
      const clickResult = async id => clickWithScript(cdp, `
        const target = document.querySelector('[data-schedule-row="${id}"] [data-schedule-result] .schedules-result-text');
        if (!target) return { missing: '没有结果正文' };
        target.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = target.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + Math.min(rect.height / 2, 14));
        const hit = document.elementFromPoint(x, y);
        const block = target.closest('[data-schedule-result]');
        return { x, y, inside: !!hit && !!block && (hit === target || target.contains(hit) || block.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);

      const collapsed = await resultState('sched_demo_interview');
      const expandClick = await clickResult('sched_demo_interview');
      add('真鼠标点「最近结果」正文：命中自己', expandClick.ok, expandClick.ok ? '命中结果正文' : expandClick.detail);
      const expanded = await waitFor(`(() => {
        const block = document.querySelector('[data-schedule-row="sched_demo_interview"] [data-schedule-result]');
        if (!block || block.getAttribute('data-schedule-result') !== 'open') return null;
        const text = block.querySelector('.schedules-result-text');
        const link = block.querySelector('[data-schedule-result-link]');
        return {
          height: text ? Math.round(text.getBoundingClientRect().height) : 0,
          chars: text ? (text.textContent || '').length : 0,
          link: !!link,
          href: link ? String(link.getAttribute('href') || '') : '',
          linkTitle: link ? String(link.getAttribute('title') || '') : '',
          linkText: link ? (link.textContent || '').trim() : '',
        };
      })()`, 4000);
      add('点开结果：data-schedule-result="open"，两行截断放开、高度变大',
        !!expanded && expanded.height > collapsed.height + 4 && expanded.chars >= collapsed.chars,
        expanded ? collapsed.height + 'px → ' + expanded.height + 'px · chars=' + expanded.chars : '4 秒内没展开');
      add('有 lastMessageId 的行展开后给「到对话里看这条」，href 同时带 session 与 message，title 写「跳到那条消息」',
        !!expanded && expanded.link && /session=research/.test(expanded.href) && /message=msg_demo_interview_summary/.test(expanded.href)
          && expanded.linkTitle === '跳到那条消息' && expanded.linkText === '到对话里看这条',
        expanded ? expanded.href + ' · ' + expanded.linkTitle + ' · ' + expanded.linkText : '没有链接');

      const digestCollapsed = await resultState('sched_demo_digest');
      await clickResult('sched_demo_digest');
      const digestOpen = await waitFor(`(() => {
        const block = document.querySelector('[data-schedule-row="sched_demo_digest"] [data-schedule-result]');
        return block && block.getAttribute('data-schedule-result') === 'open'
          ? { link: !!block.querySelector('[data-schedule-result-link]') } : null;
      })()`, 4000);
      add('没有 lastMessageId 的行展开后不出现跳转入口',
        !!digestOpen && digestCollapsed.link === false && digestOpen.link === false,
        digestOpen ? 'link=' + digestOpen.link : '4 秒内没展开');

      await clickResult('sched_demo_interview');
      const collapsedAgain = await waitFor(`(() => {
        const block = document.querySelector('[data-schedule-row="sched_demo_interview"] [data-schedule-result]');
        if (!block || block.getAttribute('data-schedule-result') !== 'preview') return null;
        const text = block.querySelector('.schedules-result-text');
        return { height: text ? Math.round(text.getBoundingClientRect().height) : 0 };
      })()`, 4000);
      add('再点一次收起：回到 preview，高度缩回两行',
        !!collapsedAgain && collapsedAgain.height <= collapsed.height + 2,
        collapsedAgain ? collapsed.height + 'px → ' + collapsedAgain.height + 'px' : '4 秒内没收起');

      // 填表：React 受控输入必须走 native setter + input 事件；select 走 change 事件。
      const filled = await evaluate(cdp, `(() => {
        const form = document.querySelector('[data-schedule-create]');
        const select = form.querySelector('select[aria-label="目标会话"]');
        const nameBox = form.querySelector('input[aria-label="任务名称"]');
        const promptBox = form.querySelector('textarea[aria-label="提示词"]');
        const everySelect = form.querySelector('select[aria-label="间隔"]');
        const setText = (node, value) => {
          const proto = node instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
          Object.getOwnPropertyDescriptor(proto, 'value').set.call(node, value);
          node.dispatchEvent(new Event('input', { bubbles: true }));
        };
        setText(nameBox, ${JSON.stringify(name)});
        setText(promptBox, '只回一句话：OK。');
        Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value').set.call(everySelect, '60');
        everySelect.dispatchEvent(new Event('change', { bubbles: true }));
        return { name: nameBox.value, prompt: promptBox.value, every: everySelect.value, session: select.value };
      })()`);
      add('表单能填进名称 / 提示词 / 60 秒间隔（受控组件值真的变了）',
        !!filled && filled.name === name && filled.prompt === '只回一句话：OK。' && filled.every === '60' && !!filled.session,
        filled ? 'name=' + filled.name + ' · every=' + filled.every + ' · session=' + filled.session : '填表失败');

      await dismiss();
      const submitted = await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-create] button[type=submit]');
        if (!button) return { missing: '没有提交按钮' };
        button.scrollIntoView({ block: 'center' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      add('真鼠标点「新建」：按钮命中自己', submitted.ok, submitted.ok ? '命中按钮' : submitted.detail);
      if (!submitted.ok) return checks;

      const created = await waitFor(`(() => {
        const rows = [...document.querySelectorAll('[data-schedule-row]')];
        const row = rows.find(node => (node.querySelector('.schedules-cell-name strong') || {}).textContent === ${JSON.stringify(name)});
        if (!row) return null;
        const nameBox = document.querySelector('input[aria-label="任务名称"]');
        const promptBox = document.querySelector('textarea[aria-label="提示词"]');
        return {
          id: row.getAttribute('data-schedule-row'),
          total: rows.length,
          first: rows[0].getAttribute('data-schedule-row'),
          next: ((row.querySelector('[data-schedule-next]') || {}).textContent || '').trim(),
          last: ((row.querySelector('.schedules-last') || {}).textContent || '').trim(),
          cleared: !!nameBox && !!promptBox && nameBox.value === '' && promptBox.value === '',
        };
      })()`);
      add('新建成功后列表里出现新行（3 → 4）', !!created && created.total === 4,
        created ? 'rows=' + created.total : '8 秒内没等到新行');
      if (!created) return checks;
      add('新行「下次」立刻有值（60 秒后，HH:mm）', /^\d{2}:\d{2}$/.test(created.next), created.next);
      add('60 秒的任务排到列表最前（按 nextRunAt 重排）', created.first === created.id,
        'first=' + created.first + ' · new=' + created.id);
      add('提交成功后表单清空', created.cleared === true, 'name/prompt 清空：' + created.cleared);

      const before = await evaluate(cdp, `(() => {
        const row = document.querySelector('[data-schedule-row="${created.id}"]');
        if (!row) return null;
        return {
          next: ((row.querySelector('[data-schedule-next]') || {}).textContent || '').trim(),
          last: ((row.querySelector('.schedules-last') || {}).textContent || '').trim(),
        };
      })()`);
      await dismiss();
      const ran = await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-row="${created.id}"] [data-schedule-run]');
        if (!button) return { missing: '没有 [data-schedule-run]' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      add('真鼠标点「立即执行」：按钮命中自己', ran.ok, ran.ok ? '命中按钮' : ran.detail);
      if (!ran.ok) return checks;

      const pending = await waitFor(`(() => {
        const row = document.querySelector('[data-schedule-row="${created.id}"]');
        if (!row) return null;
        const next = row.querySelector('[data-schedule-next]');
        if (!next || next.getAttribute('data-schedule-next') !== 'pending') return null;
        return {
          text: (next.textContent || '').trim(),
          last: ((row.querySelector('.schedules-last') || {}).textContent || '').trim(),
          toast: [...document.querySelectorAll('.toast')].map(node => (node.textContent || '').replace(/\\s+/g, ' ').trim()).join(' | '),
        };
      })()`, 6000);
      add('排期后该行「下次」变成「已排入下一轮 · 15 秒内」',
        !!pending && pending.text === '已排入下一轮 · 15 秒内', pending ? pending.text : '没等到 pending');
      add('toast 出现且说的是「已排入下一轮」（不是「已执行」）',
        !!pending && /已排入下一轮 · 15 秒内执行/.test(pending.toast), pending ? pending.toast : '没有 toast');
      add('排期不动「上次 / 次数」——这一下确实没执行',
        !!pending && !!before && pending.last === before.last, before && pending ? before.last + ' → ' + pending.last : '读不到');

      // 8 秒后页面自己重拉列表：pending 让位给真实排期（mock 的 run 把 nextRunAt 置到当下）。
      const reverted = await waitFor(`(() => {
        const row = document.querySelector('[data-schedule-row="${created.id}"]');
        if (!row) return null;
        const next = row.querySelector('[data-schedule-next]');
        if (!next || next.getAttribute('data-schedule-next') !== 'scheduled') return null;
        return (next.textContent || '').trim();
      })()`, 14000);
      add('8 秒后重新拉列表，状态回到真实排期（HH:mm）',
        !!reverted && /^\d{2}:\d{2}$/.test(reverted), reverted || '14 秒内没回到 scheduled');

      await dismiss();
      const toggled = await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-row="${created.id}"] [data-schedule-toggle]');
        if (!button) return { missing: '没有 [data-schedule-toggle]' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      add('真鼠标点「停用」：按钮命中自己', toggled.ok, toggled.ok ? '命中按钮' : toggled.detail);
      const off = await waitFor(`(() => {
        const row = document.querySelector('[data-schedule-row="${created.id}"]');
        if (!row) return null;
        const chip = (row.querySelector('.schedules-chip') || {}).textContent || '';
        const toggle = (row.querySelector('[data-schedule-toggle]') || {}).textContent || '';
        if (chip.trim() !== '禁用') return null;
        return { chip: chip.trim(), toggle: toggle.trim() };
      })()`, 6000);
      add('停用后 chip 文案变「禁用」，按钮变「启用」',
        !!off && off.chip === '禁用' && off.toggle === '启用', off ? off.chip + ' / ' + off.toggle : '6 秒内没变');

      await dismiss();
      await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-row="${created.id}"] [data-schedule-toggle]');
        if (!button) return { missing: '没有 [data-schedule-toggle]' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      const on = await waitFor(`(() => {
        const row = document.querySelector('[data-schedule-row="${created.id}"]');
        if (!row) return null;
        const chip = ((row.querySelector('.schedules-chip') || {}).textContent || '').trim();
        return chip === '启用' ? chip : null;
      })()`, 6000);
      add('再点一次恢复「启用」', on === '启用', on || '6 秒内没变回启用');

      // 删除走 window.confirm：e2e 里把它替成「确认」，不为一个确认框去点系统弹窗。
      await evaluate(cdp, '(() => { window.confirm = () => true; return true; })()');
      await dismiss();
      const removed = await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-row="${created.id}"] [data-schedule-delete]');
        if (!button) return { missing: '没有 [data-schedule-delete]' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      add('真鼠标点「删除」：按钮命中自己', removed.ok, removed.ok ? '命中按钮' : removed.detail);
      const gone = await waitFor(`(() => {
        if (document.querySelector('[data-schedule-row="${created.id}"]')) return null;
        return document.querySelectorAll('[data-schedule-row]').length;
      })()`, 6000);
      add('确认后该行消失（列表回到 3 条）', gone === 3, 'rows=' + gone);

      // —— 失败筛选与重试（0.96.0）：切档只过滤；档位进 URL；重试同一个接口、不清 lastError。
      const clickFilter = async selector => {
        await dismiss();
        return clickWithScript(cdp, `
          const button = document.querySelector('${selector}');
          if (!button) return { missing: '没有 ${selector}' };
          button.scrollIntoView({ block: 'center' });
          const rect = button.getBoundingClientRect();
          const x = Math.round(rect.x + rect.width / 2);
          const y = Math.round(rect.y + rect.height / 2);
          const hit = document.elementFromPoint(x, y);
          return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
            hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      };

      const failFilterClick = await clickFilter('[data-schedules-filter="failing"]');
      add('真鼠标点「一直在失败」：按钮命中自己', failFilterClick.ok, failFilterClick.ok ? '命中按钮' : failFilterClick.detail);
      const filtered = await waitFor(`(() => {
        const rows = [...document.querySelectorAll('[data-schedule-row]')];
        const button = document.querySelector('[data-schedules-filter="failing"]');
        if (rows.length !== 1 || !button || button.getAttribute('aria-pressed') !== 'true') return null;
        return {
          ids: rows.map(node => node.getAttribute('data-schedule-row')).join(','),
          search: location.search,
          text: (button.textContent || '').replace(/\\s+/g, ' ').trim(),
        };
      })()`, 5000);
      add('切到「一直在失败」后只剩失败那一行（data-schedule-row 数量=1）',
        !!filtered && filtered.ids === 'sched_demo_interview', filtered ? filtered.ids : '5 秒内没过滤出来');
      add('URL 写进 filter=failing，且 ?demo=1 仍在',
        !!filtered && /filter=failing/.test(filtered.search) && /demo=1/.test(filtered.search),
        filtered ? filtered.search : '读不到 location.search');
      add('筛选条在失败档高亮、计数仍是「一直在失败 1」',
        !!filtered && filtered.text === '一直在失败 1', filtered ? filtered.text : '缺按钮');

      // 刷新：同一个 URL 重新导航，档位必须还在（读的是地址栏，不是内存状态）。
      const filteredHref = await evaluate(cdp, '(() => location.href)()');
      await cdp.send('Page.navigate', { url: filteredHref }).catch(() => {});
      await waitForDom(cdp);
      await dismiss();
      // 整页刷新会把前面注入的 window.confirm 垫片一起冲掉，后面删空流程还要点「删除」，重新装回来。
      await evaluate(cdp, '(() => { window.confirm = () => true; return true; })()');
      // 0.102.0：整页重载 = 演示库重新播种，访谈行回来时又是「已自动暂停」。而「一直在失败」的
      // 口径是 `lastError` 非空 **且** `enabled`——暂停行不算在内，所以失败档此刻是空的。
      // 两条规则叠在一起不是 bug：这一段要验的是「档位跟着地址栏恢复」，所以先确认档位还在，
      // 再按页面上的正常路径把访谈行恢复回来（切「全部」→ 点「恢复运行」→ 切回失败档），
      // 后面的重试流程才有的点。
      const persisted = await waitFor(`(() => {
        const button = document.querySelector('[data-schedules-filter="failing"]');
        if (!button || button.getAttribute('aria-pressed') !== 'true') return null;
        return {
          rows: document.querySelectorAll('[data-schedule-row]').length,
          search: location.search,
          empty: Boolean(document.querySelector('[data-schedules-empty]')),
        };
      })()`, 9000);
      add('刷新后档位仍跟着地址栏：filter=failing 还在、按钮仍高亮（此刻失败档为空：暂停行不算失败）',
        !!persisted && /filter=failing/.test(persisted.search) && persisted.rows === 0,
        persisted ? 'rows=' + persisted.rows + ' · ' + persisted.search : '9 秒内没恢复档位');

      await clickFilter('[data-schedules-filter="all"]');
      const resumeTapAfterReload = await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-row="sched_demo_interview"] [data-schedule-resume]');
        if (!button) return { missing: '刷新后访谈行没有 [data-schedule-resume]' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      const reopened = await waitFor(`(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_interview"]');
        const chip = row && row.querySelector('.schedules-chip');
        return !!chip && (chip.textContent || '').trim() === '启用' && !row.querySelector('[data-schedule-paused]');
      })()`, 6000);
      const refiltered = await clickFilter('[data-schedules-filter="failing"]');
      add('刷新回种子后真鼠标点「恢复运行」能把它开回来，失败行重新出现（后续重试流程的点）',
        resumeTapAfterReload.ok && !!reopened && refiltered.ok && !!persisted,
        resumeTapAfterReload.ok
          ? (reopened ? '已恢复' : '6 秒内没恢复') + ' · 失败档点击=' + (refiltered.ok ? 'ok' : refiltered.detail)
          : (persisted ? resumeTapAfterReload.detail : '档位就没恢复'));

      const beforeRetry = await evaluate(cdp, `(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_interview"]');
        if (!row) return null;
        const button = row.querySelector('[data-schedule-run]');
        const error = row.querySelector('[data-schedule-error]');
        return {
          label: button ? (button.textContent || '').replace(/\\s+/g, ' ').trim() : '',
          error: error ? (error.textContent || '').trim() : '',
        };
      })()`);
      add('刷新后失败行按钮仍是「重试」，红字还在',
        !!beforeRetry && beforeRetry.label === '重试' && /mock 流/.test(beforeRetry.error),
        beforeRetry ? beforeRetry.label + ' · ' + beforeRetry.error.slice(0, 40) : '没有失败行');

      await dismiss();
      const retried = await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-row="sched_demo_interview"] [data-schedule-run]');
        if (!button) return { missing: '失败行没有 [data-schedule-run]' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      add('真鼠标点「重试」：按钮命中自己', retried.ok, retried.ok ? '命中按钮' : retried.detail);
      const retriedState = await waitFor(`(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_interview"]');
        if (!row || row.getAttribute('data-schedule-retried') !== '1') return null;
        const error = row.querySelector('[data-schedule-error]');
        const next = row.querySelector('[data-schedule-next]');
        const result = row.querySelector('[data-schedule-result]');
        return {
          retried: row.getAttribute('data-schedule-retried'),
          error: error ? (error.textContent || '').trim() : '',
          errorTitle: error ? String(error.getAttribute('title') || '') : '',
          next: next ? next.getAttribute('data-schedule-next') : '',
          resultBusy: result ? result.getAttribute('aria-busy') : '',
          resultOpacity: result ? getComputedStyle(result).opacity : '',
          toast: [...document.querySelectorAll('.toast')].map(node => (node.textContent || '').replace(/\\s+/g, ' ').trim()).join(' | '),
        };
      })()`, 6000);
      add('重试后该行带 data-schedule-retried="1" 并排入下一轮',
        !!retriedState && retriedState.retried === '1' && retriedState.next === 'pending',
        retriedState ? 'retried=' + retriedState.retried + ' · next=' + retriedState.next : '6 秒内没置位');
      add('toast 写明「已排入下一轮 · 15 秒内重试」',
        !!retriedState && /「访谈摘要回灌」已排入下一轮 · 15 秒内重试/.test(retriedState.toast),
        retriedState ? retriedState.toast : '没有 toast');
      add('重试不清 lastError：红字与 title 全文仍在（证据留给下一轮）',
        !!retriedState && /mock 流/.test(retriedState.error) && /mock 流/.test(retriedState.errorTitle),
        retriedState ? retriedState.error.slice(0, 50) : '读不到红字');
      add('重试中结果块标成上一轮：aria-busy="true" 且淡出（opacity < 1）',
        !!retriedState && retriedState.resultBusy === 'true' && Number(retriedState.resultOpacity) < 1,
        retriedState ? 'aria-busy=' + retriedState.resultBusy + ' · opacity=' + retriedState.resultOpacity : '没有结果块');

      // 切回「全部」：行数必须复原（过滤不是清空），URL 里的档位去掉。
      const backClick = await clickFilter('[data-schedules-filter="all"]');
      add('真鼠标点「全部」：按钮命中自己', backClick.ok, backClick.ok ? '命中按钮' : backClick.detail);
      const restored = await waitFor(`(() => {
        const rows = [...document.querySelectorAll('[data-schedule-row]')];
        const button = document.querySelector('[data-schedules-filter="all"]');
        if (rows.length !== 3 || !button || button.getAttribute('aria-pressed') !== 'true') return null;
        return { rows: rows.length, search: location.search };
      })()`, 5000);
      add('切回「全部」后行数复原为 3', !!restored && restored.rows === 3, restored ? 'rows=' + restored.rows : '5 秒内没复原');
      add('切回「全部」后 URL 去掉 filter=failing', !!restored && !/filter=failing/.test(restored.search),
        restored ? restored.search : '读不到 location.search');

      // 停用一条失败任务：计数实时掉到 0（与后端体检同一口径：停用的不算）。
      await dismiss();
      await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-row="sched_demo_interview"] [data-schedule-toggle]');
        if (!button) return { missing: '失败行没有 [data-schedule-toggle]' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      const zeroCount = await waitFor(`(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_interview"]');
        const button = document.querySelector('[data-schedules-filter="failing"]');
        if (!row || !button) return null;
        const chip = ((row.querySelector('.schedules-chip') || {}).textContent || '').trim();
        if (chip !== '禁用') return null;
        return (button.textContent || '').replace(/\\s+/g, ' ').trim();
      })()`, 6000);
      add('停用失败任务后「一直在失败」实时变 0（不用刷新）',
        zeroCount === '一直在失败 0', zeroCount || '6 秒内没变');

      const emptyFailClick = await clickFilter('[data-schedules-filter="failing"]');
      add('真鼠标点「一直在失败」（此时 0 条）：按钮命中自己', emptyFailClick.ok, emptyFailClick.ok ? '命中按钮' : emptyFailClick.detail);
      const failEmpty = await waitFor(`(() => {
        const node = document.querySelector('[data-schedules-empty="failing"]');
        if (!node) return null;
        return { kind: node.getAttribute('data-schedules-empty'), text: (node.textContent || '').replace(/\\s+/g, ' ').trim(),
          rows: document.querySelectorAll('[data-schedule-row]').length, search: location.search,
          none: !!document.querySelector('[data-schedules-empty="none"]') };
      })()`, 5000);
      add('没有失败任务时给「都在正常跑」专属空态（不是「一条都没有」）',
        !!failEmpty && failEmpty.kind === 'failing' && /都在正常跑/.test(failEmpty.text)
          && failEmpty.rows === 0 && failEmpty.none === false,
        failEmpty ? failEmpty.text.slice(0, 50) : '5 秒内没等到空态');

      await clickFilter('[data-schedules-filter="all"]');
      await waitFor(`(() => document.querySelectorAll('[data-schedule-row]').length === 3)()`, 5000);
      // 重新启用，失败计数回到 1——后面的删空流程仍从三条种子开始。
      await dismiss();
      await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-row="sched_demo_interview"] [data-schedule-toggle]');
        if (!button) return { missing: '失败行没有 [data-schedule-toggle]' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      const oneCount = await waitFor(`(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_interview"]');
        const button = document.querySelector('[data-schedules-filter="failing"]');
        if (!row || !button) return null;
        const chip = ((row.querySelector('.schedules-chip') || {}).textContent || '').trim();
        if (chip !== '启用') return null;
        return (button.textContent || '').replace(/\\s+/g, ' ').trim();
      })()`, 6000);
      add('重新启用后「一直在失败」回到 1', oneCount === '一直在失败 1', oneCount || '6 秒内没变回');

      // —— 运行历史（0.99.0）：展开才去取 /api/session-schedules/{id}/runs?limit=10；结局三态、
      // 「看这条」跳转、失败原因两行截断、空历史、收起即卸载，以及 count 与 items 不撒谎的那条尾巴。
      const runsState = async id => evaluate(cdp, `(() => {
        const row = document.querySelector('[data-schedule-row="${id}"]');
        if (!row) return { missing: '行不在' };
        const toggle = row.querySelector('[data-schedule-runs-toggle]');
        const panel = row.querySelector('[data-schedule-runs]');
        const countNode = row.querySelector('[data-schedule-runs-count]');
        const items = panel ? [...panel.querySelectorAll('[data-schedule-run]')] : [];
        const link = panel ? panel.querySelector('[data-schedule-run="ok"] a') : null;
        const failure = panel ? panel.querySelector('[data-schedule-run="failed"] .schedules-run-error') : null;
        return {
          toggle: !!toggle,
          label: toggle ? (toggle.textContent || '').replace(/\\s+/g, ' ').trim() : '',
          state: toggle ? toggle.getAttribute('data-state') : '',
          expanded: toggle ? toggle.getAttribute('aria-expanded') : '',
          count: countNode ? Number((countNode.textContent || '').trim()) : null,
          panel: !!panel,
          items: items.length,
          outcomes: items.map(node => node.getAttribute('data-schedule-run')),
          chips: items.map(node => {
            const chip = node.querySelector('[data-run-outcome]');
            return chip ? (chip.textContent || '').trim() : '';
          }),
          times: items.map(node => {
            const time = node.querySelector('.schedules-run-time');
            return time ? (time.textContent || '').trim() : '';
          }),
          texts: items.map(node => (node.textContent || '').replace(/\\s+/g, ' ').trim()),
          shapes: items.map(node => {
            const shape = node.querySelector('.schedule-run-shape');
            return shape ? {
              text: (shape.textContent || '').replace(/\\s+/g, ' ').trim(),
              title: String(shape.getAttribute('title') || ''),
              tone: String(shape.getAttribute('data-run-shape') || ''),
              right: Math.round(shape.getBoundingClientRect().right),
              width: Math.round(shape.getBoundingClientRect().width),
            } : null;
          }),
          // 0.104.0：恢复后第一次运行那条的对比结论 chip；其余行必须是 null（没有就不渲染）。
          verdicts: items.map(node => {
            const badge = node.querySelector('[data-run-verdict]');
            return badge ? {
              tone: String(badge.getAttribute('data-run-verdict') || ''),
              text: (badge.textContent || '').replace(/\\s+/g, ' ').trim(),
              title: String(badge.getAttribute('title') || ''),
              first: node.firstElementChild === badge,
            } : null;
          }),
          more: panel ? [...panel.querySelectorAll('[data-schedule-runs-more]')]
            .map(node => (node.textContent || '').replace(/\\s+/g, ' ').trim()) : [],
          empty: panel && panel.querySelector('[data-schedule-runs-empty]')
            ? (panel.querySelector('[data-schedule-runs-empty]').textContent || '').replace(/\\s+/g, ' ').trim() : '',
          link: link ? {
            href: String(link.getAttribute('href') || ''),
            title: String(link.getAttribute('title') || ''),
            text: (link.textContent || '').trim(),
            right: Math.round(link.getBoundingClientRect().right),
          } : null,
          error: failure ? {
            text: (failure.textContent || '').trim(),
            title: String(failure.getAttribute('title') || ''),
            clamp: getComputedStyle(failure).webkitLineClamp,
            height: Math.round(failure.getBoundingClientRect().height),
            scroll: Math.round(failure.scrollHeight),
            line: Math.round(parseFloat(getComputedStyle(failure).lineHeight) || 0),
            right: Math.round(failure.getBoundingClientRect().right),
          } : null,
          right: panel ? Math.round(panel.getBoundingClientRect().right) : 0,
          inner: window.innerWidth,
        };
      })()`);
      /**
       * 真鼠标点某一行的「运行历史」：带上 elementFromPoint 命中判定，别让覆盖层偷偷吃掉点击。
       * 被 `.modal-overlay` 挡住时重试：审批弹窗可能在 `dismiss()` 与这次点击之间冒出来
       *（?demo=1 的演示对话还在后台跑）。被挡住时并没有真的派发点击，所以重试不会把状态点两次。
       */
      const clickRuns = async id => {
        for (let attempt = 0; attempt < 4; attempt += 1) {
          await dismiss();
          const spot = await clickWithScript(cdp, `
            const button = document.querySelector('[data-schedule-row="${id}"] [data-schedule-runs-toggle]');
            if (!button) return { missing: '没有 [data-schedule-runs-toggle]' };
            button.scrollIntoView({ block: 'center', inline: 'nearest' });
            const rect = button.getBoundingClientRect();
            const x = Math.round(rect.x + rect.width / 2);
            const y = Math.round(rect.y + rect.height / 2);
            const hit = document.elementFromPoint(x, y);
            return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
              hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
          if (spot.ok) return spot;
          if (!/modal-overlay/.test(spot.detail || '')) return spot;
          await sleep(150);
        }
        return { ok: false, detail: '连点 4 次都被模态弹窗挡住' };
      };

      /**
       * 点开/收起并**确认状态真的变了**：?demo=1 的演示对话还在后台跑，审批弹窗会不定时冒出来；
       * 被挡住时 `clickWithScript` 根本不派发点击（不会把状态点两次），所以这里可以安全重试。
       */
      const toggleRunsTo = async (id, open) => {
        let last = { ok: false, detail: '一次都没点上' };
        for (let attempt = 0; attempt < 6; attempt += 1) {
          last = await clickRuns(id);
          const landed = await waitFor(`(() => {
            const row = document.querySelector('[data-schedule-row="${id}"]');
            if (!row) return null;
            return Boolean(row.querySelector('[data-schedule-runs]')) === ${open ? 'true' : 'false'};
          })()`, 1800);
          if (landed) return { ok: true, attempts: attempt + 1, detail: last.ok ? '命中按钮' : last.detail };
          if (!/模态弹窗/.test(last.detail || '')) await sleep(120);
        }
        return last;
      };

      const runsBefore = await runsState('sched_demo_digest');
      add('展开前：有「运行历史」按钮，但 DOM 里没有 [data-schedule-runs]（懒加载），也不显示条数',
        !!runsBefore && runsBefore.toggle && runsBefore.panel === false && !/[0-9]/.test(runsBefore.label || ''),
        runsBefore ? 'label=' + JSON.stringify(runsBefore.label) + ' · panel=' + runsBefore.panel : '没有按钮');

      const runsClick = await clickRuns('sched_demo_digest');
      add('真鼠标点「运行历史」：按钮命中自己', runsClick.ok, runsClick.ok ? '命中按钮' : runsClick.detail);
      // 坐标是「量的时候」命中的：?demo=1 的行高每秒都在变（下次执行在倒计时），
      // 布局挪一格点击就打空。所以命中断言之后用 toggleRunsTo 收尾——状态已经对了它一次都不点。
      const openedRuns = await toggleRunsTo('sched_demo_digest', true);
      add('点开后运行历史真的展开了（状态确认式点击）', openedRuns.ok,
        openedRuns.ok ? '展开 · 点击 ' + openedRuns.attempts + ' 次' : openedRuns.detail);
      const runsOpen = await waitFor(`(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_digest"]');
        const panel = row && row.querySelector('[data-schedule-runs]');
        if (!panel || panel.querySelectorAll('[data-schedule-run]').length === 0) return null;
        const toggle = row.querySelector('[data-schedule-runs-toggle]');
        const count = row.querySelector('[data-schedule-runs-count]');
        return { items: panel.querySelectorAll('[data-schedule-run]').length,
          count: count ? Number((count.textContent || '').trim()) : null,
          label: (toggle.textContent || '').replace(/\\s+/g, ' ').trim(),
          expanded: toggle.getAttribute('aria-expanded'),
          state: toggle.getAttribute('data-state'),
          more: !!panel.querySelector('[data-schedule-runs-more]') };
      })()`, 6000);
      // 0.109.0 起是 8 条：晨间摘要为了给「该动手」名单凑够 ≥2 轮，往前补了两轮撞上限的历史。
      add('点开后出现 [data-schedule-runs]，li 数 = min(count, 10)（demo 是 8 条）',
        !!runsOpen && runsOpen.count === 8 && runsOpen.items === Math.min(runsOpen.count, 10) && runsOpen.items === 8,
        runsOpen ? 'items=' + runsOpen.items + ' · count=' + runsOpen.count : '6 秒内没展开');
      add('按钮上补出条数「运行历史 8」，aria-expanded=true / data-state=open',
        !!runsOpen && /运行历史 8$/.test(runsOpen.label) && runsOpen.expanded === 'true' && runsOpen.state === 'open',
        runsOpen ? runsOpen.label + ' · aria-expanded=' + runsOpen.expanded + ' · state=' + runsOpen.state : '没展开');

      const runsDetail = await runsState('sched_demo_digest');
      // 8 轮的顺序固定为 ok,ok,empty,ok,failed,ok,empty,empty：前六条与 0.108.0 一模一样，
      // 两条撞上限（空产出）补在队尾——这样 texts[0] / 第一个 empty 的下标都不动。
      add('三种结局的 chip 文案：成功 4 / 空产出 3 / 失败 1（顺序 ok,ok,empty,ok,failed,ok,empty,empty）',
        !!runsDetail
          && runsDetail.chips.filter(text => text === '成功').length === 4
          && runsDetail.chips.filter(text => text === '空产出').length === 3
          && runsDetail.chips.filter(text => text === '失败').length === 1
          && runsDetail.outcomes.join(',') === 'ok,ok,empty,ok,failed,ok,empty,empty',
        runsDetail ? runsDetail.outcomes.join(',') + ' · ' + runsDetail.chips.join(',') : '读不到列表');
      add('每行时间都是「MM-DD HH:mm」',
        !!runsDetail && runsDetail.times.length === 8
          && runsDetail.times.every(text => /^\d{2}-\d{2} \d{2}:\d{2}$/.test(text)),
        runsDetail ? runsDetail.times.join(' / ') : '读不到时间');
      // 0.100.0：每行在结局 chip 后面补「跑了几步、停在哪」。旧数据没有 stopReason 时退化成「N 步」，
      // 但演示数据必须六种取值都铺得到；这里验最常看的 ok / empty / failed 三条。
      add('第一条 ok 那行带步数与停因：「2 步 · 正常回答」',
        !!runsDetail && !!runsDetail.texts[0] && !!runsDetail.shapes[0]
          && runsDetail.texts[0].includes('步 · ') && runsDetail.texts[0].includes('正常回答')
          && runsDetail.shapes[0].text === '2 步 · 正常回答' && runsDetail.shapes[0].tone === 'text',
        runsDetail && runsDetail.shapes[0] ? runsDetail.shapes[0].text : '第一条 ok 没有元信息');
      const emptyShapeIndex = runsDetail ? runsDetail.outcomes.indexOf('empty') : -1;
      const emptyShape = runsDetail && emptyShapeIndex >= 0 ? runsDetail.shapes[emptyShapeIndex] : null;
      add('空产出那行写「1 步 · 只调了工具」',
        !!runsDetail && emptyShapeIndex >= 0
          && runsDetail.texts[emptyShapeIndex].includes('只调了工具')
          && !!emptyShape && emptyShape.text === '1 步 · 只调了工具' && emptyShape.tone === 'tools',
        emptyShape ? emptyShape.text : '没有 empty 行');
      const failedShapeIndex = runsDetail ? runsDetail.outcomes.indexOf('failed') : -1;
      const failedShape = runsDetail && failedShapeIndex >= 0 ? runsDetail.shapes[failedShapeIndex] : null;
      add('失败那行写「0 步 · 出错」（steps=0 照常显示，不拿「未知」盖掉）',
        !!runsDetail && failedShapeIndex >= 0
          && runsDetail.texts[failedShapeIndex].includes('出错')
          && !!failedShape && failedShape.text === '0 步 · 出错' && failedShape.tone === 'error',
        failedShape ? failedShape.text : '没有 failed 行');
      add('带 messageId 的成功行有「看这条」：href 同时带 session= 与 message=，title 写「跳到那条消息」',
        !!runsDetail && !!runsDetail.link
          && /session=welcome/.test(runsDetail.link.href) && /message=msg_demo_digest_run/.test(runsDetail.link.href)
          && runsDetail.link.title === '跳到那条消息' && runsDetail.link.text === '看这条',
        runsDetail && runsDetail.link
          ? runsDetail.link.href + ' · ' + runsDetail.link.title + ' · ' + runsDetail.link.text
          : '没有链接');
      // 两行截断：`textContent` 永远是全文（line-clamp 只裁显示），所以证明截断要看几何——
      // 盒子高度被压到两行、`scrollHeight` 比它高，且 `title` 就是那段全文。
      add('失败行的错误最多两行（-webkit-line-clamp: 2，盒子不超两行）、title 是整段全文',
        !!runsDetail && !!runsDetail.error && runsDetail.error.text.length > 0
          && runsDetail.error.clamp === '2'
          && runsDetail.error.title === runsDetail.error.text
          && runsDetail.error.height <= runsDetail.error.line * 2 + 3,
        runsDetail && runsDetail.error
          ? 'clamp=' + runsDetail.error.clamp + ' · h=' + runsDetail.error.height + ' / scroll=' + runsDetail.error.scroll
            + ' / line=' + runsDetail.error.line + ' · title ' + runsDetail.error.title.length + ' 字'
          : '失败行没有错误文本');
      add('count === items.length 时不补「另有 N 轮」（不无缘无故说还有更早的）',
        !!runsOpen && runsOpen.more === false && runsDetail.more.length === 0,
        runsDetail ? 'more=' + JSON.stringify(runsDetail.more) : '读不到');

      // 六种停因里 max_steps 最需要解释：访谈摘要那行必须真能在演示里展开看到，
      // 且 title 不是空字符串（「撞到步数上限」旁边要有一句该怎么办）。
      const interviewOpen = await toggleRunsTo('sched_demo_interview', true);
      const interviewMax = await waitFor(`(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_interview"]');
        const panel = row && row.querySelector('[data-schedule-runs]');
        if (!panel) return null;
        const run = panel.querySelector('[data-schedule-run]');
        if (!run) return null;
        const shape = run.querySelector('.schedule-run-shape');
        return {
          items: panel.querySelectorAll('[data-schedule-run]').length,
          text: (run.textContent || '').replace(/\\s+/g, ' ').trim(),
          shape: shape ? (shape.textContent || '').replace(/\\s+/g, ' ').trim() : '',
          title: shape ? String(shape.getAttribute('title') || '') : '',
          tone: shape ? String(shape.getAttribute('data-run-shape') || '') : '',
        };
      })()`, 6000);
      // 0.106.0 起访谈行有**三次**恢复后记录（各用一版提示词：better / same / worse），
      // 这里断言的是最新那一条，所以条数是 3。
      add('访谈那条演示里看得到 max_steps：「8 步 · 撞到步数上限」且 title 指向调高步数上限',
        !!interviewMax && interviewMax.items === 3
          && interviewMax.text.includes('撞到步数上限')
          && interviewMax.shape === '8 步 · 撞到步数上限'
          && interviewMax.tone === 'max_steps' && interviewMax.title.length > 0,
        interviewMax
          ? interviewMax.shape + ' · title=' + interviewMax.title.length + ' 字'
          : '6 秒内没展开 · ' + (interviewOpen.ok ? 'ok' : interviewOpen.detail));

      // 0.104.0：恢复之后「这一轮到底变好了没有」。只有恢复后第一次运行那条带 verdict，
      // 且 chip 在行的最前面；基线轮数不进正文，只进 `title`（行上要短，鼠标放上去才看依据）。
      const digestVerdicts = await runsState('sched_demo_digest');
      const interviewVerdicts = await runsState('sched_demo_interview');
      const betterBadge = digestVerdicts ? digestVerdicts.verdicts[0] : null;
      add('恢复后第一轮（晨间摘要）最前面是「变好了」chip：data-run-verdict="better"，title 写「和恢复前的 5 轮比：其中 0 轮正常」',
        !!betterBadge && betterBadge.tone === 'better' && betterBadge.text === '变好了'
          && betterBadge.first === true
          && betterBadge.title.includes('5') && betterBadge.title.includes('0'),
        betterBadge
          ? betterBadge.tone + ' · ' + betterBadge.text + ' · title=' + JSON.stringify(betterBadge.title)
          : '第一条 ok 行没有 verdict chip');
      const worseBadge = interviewVerdicts ? interviewVerdicts.verdicts[0] : null;
      add('另一个任务（访谈摘要）的恢复后第一轮是「更差了」chip：data-run-verdict="worse"，title 带「5 轮 / 0 轮正常」',
        !!worseBadge && worseBadge.tone === 'worse' && worseBadge.text === '更差了'
          && worseBadge.first === true
          && worseBadge.title.includes('5') && worseBadge.title.includes('0'),
        worseBadge
          ? worseBadge.tone + ' · ' + worseBadge.text + ' · title=' + JSON.stringify(worseBadge.title)
          : '访谈行没有 verdict chip');
      // 「没有就不渲染」：同一张列表里的普通行（晨间摘要那条空产出）DOM 里查不到 [data-run-verdict]，
      // 不补一个「还是一样」——没量过和量过一样是两件事。
      const plainVerdict = await evaluate(cdp, `(() => {
        const panel = document.querySelector('[data-schedule-row="sched_demo_digest"] [data-schedule-runs]');
        const row = panel ? panel.querySelector('[data-schedule-run="empty"]') : null;
        if (!row) return { missing: '没有那条空产出行' };
        return {
          badge: row.querySelector('[data-run-verdict]') === null,
          text: (row.textContent || '').replace(/\\s+/g, ' ').trim(),
        };
      })()`);
      add('没有 verdict 的普通行（晨间摘要「空产出」那条）里 querySelector(\'[data-run-verdict]\') === null（缺省不渲染，也不补「还是一样」）',
        !!plainVerdict && plainVerdict.badge === true,
        plainVerdict && plainVerdict.badge === true
          ? 'querySelector === null · ' + plainVerdict.text.slice(0, 46)
          : (plainVerdict && plainVerdict.missing) || '读不到那条普通行');
      await toggleRunsTo('sched_demo_interview', false);

      const closeClick = await toggleRunsTo('sched_demo_digest', false);
      const runsClosed = await waitFor(`(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_digest"]');
        if (!row || row.querySelector('[data-schedule-runs]')) return null;
        const toggle = row.querySelector('[data-schedule-runs-toggle]');
        return { expanded: toggle.getAttribute('aria-expanded'),
          state: toggle.getAttribute('data-state'),
          label: (toggle.textContent || '').replace(/\\s+/g, ' ').trim() };
      })()`, 5000);
      const closeDiagnostic = runsClosed ? null : await evaluate(cdp, `(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_digest"]');
        const toggle = row && row.querySelector('[data-schedule-runs-toggle]');
        return { panel: !!document.querySelector('[data-schedule-row="sched_demo_digest"] [data-schedule-runs]'),
          expanded: toggle ? toggle.getAttribute('aria-expanded') : '没有按钮',
          state: toggle ? toggle.getAttribute('data-state') : '',
          label: toggle ? (toggle.textContent || '').replace(/\\s+/g, ' ').trim() : '' };
      })()`);
      add('再点一次收起：运行历史块整个卸载（DOM 里查不到 [data-schedule-runs]），条数仍留在按钮上',
        !!runsClosed && runsClosed.expanded === 'false' && runsClosed.state === 'closed'
          && /运行历史 8$/.test(runsClosed.label),
        runsClosed
          ? 'label=' + runsClosed.label + ' · aria-expanded=' + runsClosed.expanded
          : '5 秒内没收起 · click=' + (closeClick.ok ? 'ok' : closeClick.detail) + ' · ' + JSON.stringify(closeDiagnostic));

      // 空历史：周报那条一次都没落过库 → 「还没有跑过」，而不是渲染一个空列表。
      const weeklyClick = await clickRuns('sched_demo_weekly');
      add('真鼠标点另一行的「运行历史」也命中自己', weeklyClick.ok, weeklyClick.ok ? '命中按钮' : weeklyClick.detail);
      const weeklyOpen = await toggleRunsTo('sched_demo_weekly', true);
      const weeklyRuns = await waitFor(`(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_weekly"]');
        const panel = row && row.querySelector('[data-schedule-runs]');
        if (!panel) return null;
        const empty = panel.querySelector('[data-schedule-runs-empty]');
        return { items: panel.querySelectorAll('[data-schedule-run]').length,
          empty: empty ? (empty.textContent || '').replace(/\\s+/g, ' ').trim() : '' };
      })()`, 6000);
      add('没有历史的行展开是「还没有跑过」（data-schedule-runs-empty），不是空列表',
        !!weeklyRuns && weeklyRuns.items === 0 && weeklyRuns.empty === '还没有跑过',
        weeklyRuns
          ? 'items=' + weeklyRuns.items + ' · ' + JSON.stringify(weeklyRuns.empty)
          : '6 秒内没展开 · ' + (weeklyOpen.ok ? 'ok' : weeklyOpen.detail));

      // 行与行互不影响：周报还开着的时候再展开晨间摘要，两边各是各的。
      const reopen = await toggleRunsTo('sched_demo_digest', true);
      const bothOpen = await waitFor(`(() => {
        const digest = document.querySelector('[data-schedule-row="sched_demo_digest"] [data-schedule-runs]');
        const weekly = document.querySelector('[data-schedule-row="sched_demo_weekly"] [data-schedule-runs]');
        if (!digest || !weekly) return null;
        return { digest: digest.querySelectorAll('[data-schedule-run]').length,
          weekly: weekly.querySelectorAll('[data-schedule-run]').length,
          weeklyEmpty: !!weekly.querySelector('[data-schedule-runs-empty]') };
      })()`, 6000);
      add('两行同时展开互不影响：晨间摘要 8 条、周报仍是「还没有跑过」',
        !!bothOpen && bothOpen.digest === 8 && bothOpen.weekly === 0 && bothOpen.weeklyEmpty === true,
        bothOpen
          ? 'digest=' + bothOpen.digest + ' · weekly=' + bothOpen.weekly
          : '6 秒内没都展开 · reopen=' + (reopen.ok ? 'ok/' + reopen.attempts : reopen.detail));

      // 收干净，后面的删空流程按原来的几何走。
      const closeDigest = await toggleRunsTo('sched_demo_digest', false);
      const closeWeekly = await toggleRunsTo('sched_demo_weekly', false);
      const allClosed = await waitFor(`(() => document.querySelectorAll('[data-schedule-runs]').length === 0)()`, 5000);
      add('两行都收起后 DOM 里不再有 [data-schedule-runs]',
        !!allClosed,
        allClosed
          ? 'DOM 干净'
          : '仍有 ' + (await evaluate(cdp, '(() => document.querySelectorAll(\'[data-schedule-runs]\').length)()')) + ' 块展开区'
            + ' · digest=' + (closeDigest.ok ? 'ok' : closeDigest.detail) + ' · weekly=' + (closeWeekly.ok ? 'ok' : closeWeekly.detail));

      // ---------- 0.105.0：恢复过几次、每次结果如何（运行历史之外的第三条事实） ----------
      // 访谈行演示里有三次「恢复后」的记录（0.106.0 起各用一版提示词，结论 better/same/worse），
      // 所以时间线要露出来；晨间摘要只有一次恢复，凑不出趋势，整块不该出现。
      const timeline = await waitFor(`(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_interview"]');
        const box = row && row.querySelector('[data-schedule-attempts]');
        if (!box) return null;
        const dots = [...box.querySelectorAll('i[data-attempt-verdict]')];
        const advice = box.querySelector('[data-schedule-advice]');
        const rollback = box.querySelector('[data-schedule-rollback]');
        const style = getComputedStyle(box);
        return {
          count: Number(box.getAttribute('data-schedule-attempts-count')),
          regressing: Number(box.getAttribute('data-attempts-regressing')),
          dots: dots.length,
          verdicts: dots.map(node => String(node.getAttribute('data-attempt-verdict') || '')),
          titles: dots.map(node => String(node.getAttribute('title') || '')),
          sizes: dots.map(node => {
            const rect = node.getBoundingClientRect();
            return Math.round(rect.width) + 'x' + Math.round(rect.height);
          }),
          advice: advice ? (advice.textContent || '').replace(/\\s+/g, ' ').trim() : '',
          adviceTone: advice ? String(advice.getAttribute('data-advice-tone') || '') : '',
          rollback: rollback ? (rollback.textContent || '').replace(/\\s+/g, ' ').trim() : '',
          column: style.gridColumnStart + '/' + style.gridColumnEnd,
          wrap: style.gridColumnStart === '1' ? getComputedStyle(box.querySelector('ol')).flexWrap : '',
        };
      })()`, 8000);
      add('访谈行有 [data-schedule-attempts]：三次恢复 ⇒ 三个圆点（data-attempt-verdict）',
        !!timeline && timeline.count === 3 && timeline.dots === 3,
        timeline ? 'count=' + timeline.count + ' · dots=' + timeline.dots + ' · ' + timeline.verdicts.join(',') : '8 秒内没出现时间线');
      add('圆点由旧到新排列：最后一个（最新）是 data-attempt-verdict="worse"，title 写「和恢复前 5 轮比（0 轮正常）」',
        !!timeline && timeline.verdicts.length >= 2
          && timeline.verdicts[timeline.verdicts.length - 1] === 'worse'
          && /\d{2}-\d{2} \d{2}:\d{2} · 更差了 · 和恢复前 5 轮比（0 轮正常）/.test(timeline.titles[timeline.titles.length - 1] || ''),
        timeline ? JSON.stringify(timeline.titles) : '没有圆点');
      add('建议是后端原话：含「更差」，并且按 regressing 用红色（data-advice-tone="bad"）',
        !!timeline && timeline.advice.includes('更差') && timeline.adviceTone === 'bad' && timeline.regressing === 1,
        timeline ? 'tone=' + timeline.adviceTone + ' · regressing=' + timeline.regressing + ' · ' + timeline.advice.slice(0, 48) : '没有建议');
      add('时间线整块跨列（grid-column 1/-1）、圆点一行不换行，且给了「回退上一版提示词」按钮',
        !!timeline && timeline.column === '1/-1' && timeline.wrap === 'nowrap'
          && timeline.dots >= 2 && timeline.rollback.includes('回退上一版提示词'),
        timeline ? 'column=' + timeline.column + ' · wrap=' + timeline.wrap + ' · button=' + JSON.stringify(timeline.rollback) : '读不到');
      const noTimeline = await evaluate(cdp, `(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_digest"]');
        return {
          digest: !!(row && row.querySelector('[data-schedule-attempts]')),
          total: document.querySelectorAll('[data-schedule-attempts]').length,
        };
      })()`);
      add('晨间摘要只有一次恢复 ⇒ 没有 [data-schedule-attempts]（整页只有访谈那一条时间线）',
        !!noTimeline && noTimeline.digest === false && noTimeline.total === 1,
        noTimeline ? 'digest=' + noTimeline.digest + ' · total=' + noTimeline.total : '读不到');

      // ---------- 0.106.0：哪一版提示词真的变好过（版本块） ----------
      // 访谈行换过三版提示词，三次恢复各用一版（v1 better / v2 same / v3 worse），
      // 所以版本块要露出来、且 v1 那一行是绿的并带一颗「回到这一版」。
      await dismiss();
      const versionsShot = await evaluate(cdp, `(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_interview"]');
        const box = row && row.querySelector('[data-schedule-versions]');
        if (!row || !box) return null;
        const pick = (node, selector) => node.querySelector(selector);
        const text = node => (node ? (node.textContent || '') : '').replace(/\\s+/g, ' ').trim();
        const rows = [...box.querySelectorAll('[data-schedule-version]')];
        const cells = rows.map(node => {
          const preview = pick(node, '.schedules-version-preview');
          return {
            index: String(node.getAttribute('data-schedule-version')),
            good: node.getAttribute('data-schedule-version-good') === '1',
            current: node.getAttribute('data-schedule-version-current') === '1',
            unused: node.getAttribute('data-schedule-version-unused') === '1',
            tag: text(pick(node, '.schedules-version-tag')),
            tally: text(pick(node, '.schedules-version-tally')),
            preview: text(preview),
            full: preview ? String(preview.getAttribute('title') || '') : '',
            back: !!pick(node, '[data-schedule-version-back]'),
          };
        });
        return {
          rows: rows.length,
          cells,
          digest: !!document.querySelector('[data-schedule-row="sched_demo_digest"] [data-schedule-versions]'),
          total: document.querySelectorAll('[data-schedule-versions]').length,
        };
      })()`);
      add('访谈行的 [data-schedule-versions] 有 3 行（v1/v2/v3，用户看不到 v0），v1 因为变好过带 data-schedule-version-good="1"',
        !!versionsShot && versionsShot.rows === 3
          && versionsShot.cells.map(cell => cell.tag).join(',') === 'v1,v2,v3'
          && versionsShot.cells.map(cell => cell.index).join(',') === '0,1,2'
          && versionsShot.cells[0].good === true
          && versionsShot.cells[1].good === false && versionsShot.cells[2].good === false
          && /1 次 · 1 好/.test(versionsShot.cells[0].tally),
        versionsShot
          ? versionsShot.cells.map(cell => cell.tag + '(' + cell.index + ')=good:' + cell.good + ' ' + cell.tally).join(' / ')
          : '访谈行没有 [data-schedule-versions]');
      add('最新一次恢复用的那一版带 data-schedule-version-current="1"（只有一行带，且是 v3）',
        !!versionsShot && versionsShot.cells.length === 3
          && versionsShot.cells.filter(cell => cell.current).length === 1
          && versionsShot.cells[2].current === true,
        versionsShot
          ? 'current=' + versionsShot.cells.filter(cell => cell.current).map(cell => cell.tag).join(',')
          : '读不到版本行');
      add('晨间摘要只有一次恢复 ⇒ 没有 [data-schedule-versions]（整页只有访谈那一个版本块）',
        !!versionsShot && versionsShot.digest === false && versionsShot.total === 1,
        versionsShot ? 'digest=' + versionsShot.digest + ' · total=' + versionsShot.total : '读不到');
      add('圆点的 title 补了版本号：由旧到新依次是「第 1 / 2 / 3 版提示词」',
        !!timeline && timeline.titles.length === 3
          && timeline.titles[0].includes('第 1 版提示词')
          && timeline.titles[1].includes('第 2 版提示词')
          && timeline.titles[2].includes('第 3 版提示词'),
        timeline ? JSON.stringify(timeline.titles) : '没有圆点');
      add('「回到这一版」只给变好过、且不是当前版的 v1（v2 没赢过、v3 就是当前版，都不给）',
        !!versionsShot && versionsShot.cells.length === 3
          && versionsShot.cells[0].back === true
          && versionsShot.cells[1].back === false && versionsShot.cells[2].back === false,
        versionsShot ? versionsShot.cells.map(cell => cell.tag + '=' + (cell.back ? '有' : '无')).join(' / ') : '读不到版本行');

      // ---------- 0.107.0：版本块里能展开看「这一版相对上一版改了哪几句」 ----------
      // 差异是 mock 现算的（promptVersionsOf → diffLinesOf，行级 LCS），不是硬编码：
      // 演示的三版是「一句 → 补一行『失败的用例单独列。』→ 那行改成『失败的用例单独列，并给复现命令。』」，
      // 所以 v2 恰好一条 added、v3 一条 added + 一条 removed，v1 没有「上一版」⇒ 不给按钮。
      await dismiss();
      const diffFacts = await evaluate(cdp, `(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_interview"]');
        if (!row) return null;
        const cells = [...row.querySelectorAll('[data-schedule-version]')];
        const toggleOf = node => node.querySelector('[data-version-diff-toggle]');
        const noneOf = node => node.querySelector('[data-version-diff-none]');
        return {
          rows: cells.length,
          toggles: cells.map(node => !!toggleOf(node)),
          toggleText: cells.map(node => (toggleOf(node) ? (toggleOf(node).textContent || '').trim() : '')),
          nones: cells.map(node => (noneOf(node) ? String(noneOf(node).getAttribute('data-version-diff-none')) : '')),
          noneText: cells.map(node => (noneOf(node) ? (noneOf(node).textContent || '').trim() : '')),
        };
      })()`);
      add('v2/v3 行有「看改了什么」按钮；v1 没有按钮，而是 data-version-diff-none="first"（它没有上一版，不是「与上一版相同」）',
        !!diffFacts && diffFacts.rows === 3
          && diffFacts.toggles[0] === false && diffFacts.toggles[1] === true && diffFacts.toggles[2] === true
          && diffFacts.toggleText[1] === '看改了什么'
          && diffFacts.nones[0] === 'first' && diffFacts.nones[1] === '' && diffFacts.nones[2] === '',
        diffFacts
          ? 'rows=' + diffFacts.rows + ' · 按钮=' + diffFacts.toggles.join(',') + ' · none=' + diffFacts.nones.join(',')
            + ' · v1 文案=' + diffFacts.noneText[0]
          : '访谈行没有版本块');

      const diffToggle = await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-row="sched_demo_interview"] [data-schedule-version="1"] [data-version-diff-toggle]');
        if (!button) return { missing: 'v2 行没有 [data-version-diff-toggle]' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      const v2Diff = await waitFor(`(() => {
        const box = document.querySelector('[data-schedule-row="sched_demo_interview"] [data-version-diff="1"]');
        if (!box) return null;
        const lines = [...box.querySelectorAll('[data-diff-line]')];
        const text = box.querySelector('.schedules-version-diff-text');
        const style = getComputedStyle(box);
        const toggle = document.querySelector('[data-schedule-row="sched_demo_interview"] [data-schedule-version="1"] [data-version-diff-toggle]');
        return {
          lines: lines.length,
          kinds: lines.map(node => String(node.getAttribute('data-diff-line'))),
          signs: lines.map(node => ((node.querySelector('.schedules-version-diff-sign') || {}).textContent || '').trim()),
          texts: lines.map(node => ((node.querySelector('.schedules-version-diff-text') || {}).textContent || '')),
          family: style.fontFamily,
          maxHeight: parseInt(style.maxHeight, 10) || 0,
          overflowY: style.overflowY,
          wrap: text ? getComputedStyle(text).overflowWrap : '',
          expanded: toggle ? toggle.getAttribute('aria-expanded') : 'no-button',
        };
      })()`, 6000);
      add('点 v2 的「看改了什么」→ [data-version-diff="1"] 出现，added 至少 1 条、前缀 +，文本就是演示里新加的「失败的用例单独列」',
        !!diffToggle.ok && !!v2Diff && v2Diff.lines >= 1
          && v2Diff.kinds.every(kind => kind === 'added')
          && v2Diff.texts.some(text => text.includes('失败的用例单独列'))
          && v2Diff.signs.every(sign => sign === '+')
          && v2Diff.expanded === 'true',
        v2Diff
          ? 'lines=' + v2Diff.lines + ' · ' + v2Diff.kinds.join(',') + ' · 前缀=' + v2Diff.signs.join('')
            + ' · ' + JSON.stringify(v2Diff.texts) + ' · aria-expanded=' + v2Diff.expanded
          : '6 秒内没展开 · ' + (diffToggle.ok ? 'ok' : diffToggle.detail));
      add('差异块等宽字体、超长行 overflow-wrap:anywhere、最多 200px 就自己滚',
        !!v2Diff && /mono/i.test(v2Diff.family) && v2Diff.wrap === 'anywhere'
          && v2Diff.maxHeight === 200 && v2Diff.overflowY === 'auto',
        v2Diff
          ? 'font=' + v2Diff.family + ' · wrap=' + v2Diff.wrap + ' · max-height=' + v2Diff.maxHeight + 'px · overflow-y=' + v2Diff.overflowY
          : '没有展开态');

      const diffToggleAgain = await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-row="sched_demo_interview"] [data-schedule-version="1"] [data-version-diff-toggle]');
        if (!button) return { missing: 'v2 行没有 [data-version-diff-toggle]' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      await waitFor(`(() => !document.querySelector('[data-schedule-row="sched_demo_interview"] [data-version-diff="1"]'))()`, 6000);
      const v2Collapsed = await evaluate(cdp, `(() => {
        const button = document.querySelector('[data-schedule-row="sched_demo_interview"] [data-schedule-version="1"] [data-version-diff-toggle]');
        return {
          gone: !document.querySelector('[data-schedule-row="sched_demo_interview"] [data-version-diff="1"]'),
          expanded: button ? button.getAttribute('aria-expanded') : 'no-button',
        };
      })()`);
      add('再点一次收起：[data-version-diff="1"] 从 DOM 消失，按钮 aria-expanded 回到 false',
        !!diffToggleAgain.ok && !!v2Collapsed && v2Collapsed.gone === true && v2Collapsed.expanded === 'false',
        v2Collapsed ? 'gone=' + v2Collapsed.gone + ' · aria-expanded=' + v2Collapsed.expanded : '读不到');

      const v3Toggle = await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-row="sched_demo_interview"] [data-schedule-version="2"] [data-version-diff-toggle]');
        if (!button) return { missing: 'v3 行没有 [data-version-diff-toggle]' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      const v3Diff = await waitFor(`(() => {
        const box = document.querySelector('[data-schedule-row="sched_demo_interview"] [data-version-diff="2"]');
        if (!box) return null;
        const lines = [...box.querySelectorAll('[data-diff-line]')];
        const truncated = box.querySelector('[data-version-diff-truncated]');
        return {
          kinds: lines.map(node => String(node.getAttribute('data-diff-line'))),
          signs: lines.map(node => ((node.querySelector('.schedules-version-diff-sign') || {}).textContent || '').trim()),
          texts: lines.map(node => ((node.querySelector('.schedules-version-diff-text') || {}).textContent || '')),
          truncated: !!truncated,
          truncatedText: truncated ? (truncated.textContent || '').replace(/\\s+/g, ' ').trim() : '',
        };
      })()`, 6000);
      add('v3 的差异同时有 added 与 removed：removed 是 v2 那行、added 是「失败的用例单独列，并给复现命令。」',
        !!v3Toggle.ok && !!v3Diff
          && v3Diff.kinds.includes('added') && v3Diff.kinds.includes('removed')
          && v3Diff.texts.some(text => text.includes('每条一行，失败的用例单独列。'))
          && v3Diff.texts.some(text => text.includes('并给复现命令'))
          && v3Diff.signs.includes('+') && v3Diff.signs.includes('−'),
        v3Diff
          ? v3Diff.kinds.join(',') + ' · 前缀=' + v3Diff.signs.join('') + ' · ' + JSON.stringify(v3Diff.texts)
          : '6 秒内没展开 · ' + (v3Toggle.ok ? 'ok' : v3Toggle.detail));
      // 截断尾行是**条件断言**：演示里三版都不到 40 行，本来就不该有这一行；
      // 真造一版「改了 40 行以上」的演示会把上面那条「版本块 3 行」顶掉，不值。
      // 所以没有这一行也过，真有就必须说清楚是「只显示前 40 行变化」。
      add('差异被截断时尾行说「只显示前 40 行变化」（演示三版都没到 40 行 ⇒ 条件断言，没有这行也算过）',
        !v3Diff || v3Diff.truncated === false || v3Diff.truncatedText === '只显示前 40 行变化',
        v3Diff ? (v3Diff.truncated ? 'truncated=「' + v3Diff.truncatedText + '」' : '未截断，没有尾行（演示三版都不到 40 行）') : '没有展开态');

      // 展开态跟着「哪一批行」走：版本号是每行自己的下标，换了一批行（这里靠切档把另外两条收掉）
      // 就得清空，否则下一条任务的同号版本会莫名其妙展开着。演示里只有访谈一条任务有版本块，
      // 所以拿档位换整批行来验同一条清空逻辑（换任务走的是同一个 `visibleKey` effect）。
      const diffSwitchOut = await clickFilter('[data-schedules-filter="failing"]');
      const diffSwitched = await waitFor(`(() => {
        if (document.querySelectorAll('[data-schedule-row]').length !== 1) return null;
        return document.querySelectorAll('[data-version-diff]').length === 0;
      })()`, 6000);
      const diffSwitchBack = await clickFilter('[data-schedules-filter="all"]');
      const diffAfterSwitch = await waitFor(`(() => {
        const row = document.querySelector('[data-schedule-row="sched_demo_interview"]');
        if (!row || document.querySelectorAll('[data-schedule-row]').length !== 3) return null;
        return {
          versions: row.querySelectorAll('[data-schedule-version]').length,
          diffs: row.querySelectorAll('[data-version-diff]').length,
          expanded: [...row.querySelectorAll('[data-version-diff-toggle]')].map(node => node.getAttribute('aria-expanded')).join(','),
        };
      })()`, 6000);
      add('切档换掉整批行再切回来：展开态已清空（[data-version-diff] 一个不剩、aria-expanded 全是 false）',
        !!diffSwitchOut.ok && diffSwitched === true && !!diffSwitchBack.ok
          && !!diffAfterSwitch && diffAfterSwitch.versions === 3
          && diffAfterSwitch.diffs === 0 && diffAfterSwitch.expanded === 'false,false',
        diffAfterSwitch
          ? 'versions=' + diffAfterSwitch.versions + ' · diff 块=' + diffAfterSwitch.diffs + ' · aria-expanded=' + diffAfterSwitch.expanded
          : '切回「全部」后没等到 3 行');

      // 点它：浮层里的 `pre` 必须是**这一版**的全文，不是 rescue.previousPrompts[0]（那永远是上一版）。
      const versionBackClick = await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-row="sched_demo_interview"] [data-schedule-version="0"] [data-schedule-version-back]');
        if (!button) return { missing: 'v1 行没有 [data-schedule-version-back]' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      const versionBackDialog = await waitFor(`(() => {
        const box = document.querySelector('[data-schedule-rollback-dialog]');
        if (!box) return null;
        const pre = box.querySelector('[data-schedule-rollback-prompt]');
        const cancel = box.querySelector('[data-schedule-rollback-cancel]');
        return { prompt: pre ? (pre.textContent || '') : '', cancel: !!cancel };
      })()`, 6000);
      const wantV1 = versionsShot ? versionsShot.cells[0].full : '';
      const wantV2 = versionsShot ? versionsShot.cells[1].full : '';
      add('点「回到这一版」→ 浮层 pre 是 **v1 的提示词全文**（不是上一版 v2 的那段）',
        !!versionBackClick.ok && !!versionBackDialog && !!wantV1 && wantV1.length > 10
          && versionBackDialog.prompt === wantV1 && (!!wantV2 ? versionBackDialog.prompt !== wantV2 : true),
        versionBackDialog
          ? 'pre=' + versionBackDialog.prompt.length + ' 字 · 与 v1 一致=' + (versionBackDialog.prompt === wantV1)
            + ' · 与 v2 相同=' + (versionBackDialog.prompt === wantV2)
          : '6 秒内没弹出浮层 · ' + (versionBackClick.ok ? 'ok' : versionBackClick.detail));
      const versionBackCancel = await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-rollback-cancel]');
        if (!button) return { missing: '浮层没有取消按钮' };
        button.scrollIntoView({ block: 'center' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      const versionBackClosed = await waitFor(`(() => document.querySelector('[data-schedule-rollback-dialog]') === null)()`, 4000);
      add('「回到这一版」的取消真的关掉浮层（DOM 里查不到 [data-schedule-rollback-dialog]）',
        !!versionBackCancel.ok && !!versionBackClosed,
        versionBackCancel.ok ? (versionBackClosed ? '已关闭' : '4 秒内没关') : versionBackCancel.detail);

      // 回退：取 rescue.previousPrompts[0] → 确认浮层 → PATCH + resume。
      const openRollback = async () => clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-row="sched_demo_interview"] [data-schedule-rollback]');
        if (!button) return { missing: '访谈行没有回退按钮' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      const rollbackClick = await openRollback();
      const rollbackDialog = await waitFor(`(() => {
        const box = document.querySelector('[data-schedule-rollback-dialog]');
        if (!box) return null;
        const pre = box.querySelector('pre');
        const confirm = box.querySelector('[data-schedule-rollback-confirm]');
        const cancel = box.querySelector('[data-schedule-rollback-cancel]');
        return {
          role: String(box.getAttribute('role') || ''),
          prompt: pre ? (pre.textContent || '') : '',
          maxHeight: pre ? getComputedStyle(pre).maxHeight : '',
          confirm: confirm ? (confirm.textContent || '').replace(/\\s+/g, ' ').trim() : '',
          cancel: !!cancel,
        };
      })()`, 6000);
      add('点「回退上一版提示词」：浮层出现（role=dialog），pre 里是旧提示词全文（非空、≤240px 可滚）',
        !!rollbackClick.ok && !!rollbackDialog && rollbackDialog.role === 'dialog'
          && rollbackDialog.prompt.length > 10 && rollbackDialog.maxHeight === '240px'
          && rollbackDialog.confirm.includes('回退并恢复运行') && rollbackDialog.cancel === true,
        rollbackDialog
          ? 'role=' + rollbackDialog.role + ' · prompt=' + rollbackDialog.prompt.length + ' 字 · maxHeight=' + rollbackDialog.maxHeight
          : '6 秒内没弹出浮层 · ' + (rollbackClick.ok ? 'ok' : rollbackClick.detail));

      // 取消先试一次：浮层不能「关不干净」（留着半开的遮罩会把后面的点击全挡住）。
      const cancelClick = await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-rollback-cancel]');
        if (!button) return { missing: '浮层没有取消按钮' };
        button.scrollIntoView({ block: 'center' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      const cancelled = await waitFor(`(() => document.querySelector('[data-schedule-rollback-dialog]') === null)()`, 4000);
      add('取消真的关掉浮层（DOM 里查不到 [data-schedule-rollback-dialog]）',
        !!cancelClick.ok && !!cancelled,
        cancelClick.ok ? (cancelled ? '已关闭' : '4 秒内没关') : cancelClick.detail);

      // 再来一次：这次点确认。演示模式下 mock 在内存里，刷新页面会回种子——
      // 所以只断言「浮层关闭 + toast 出现」，**不断言刷新后的持久态**（那是后端集成时才成立的事）。
      const reopenRollback = await openRollback();
      const rollbackReopened = await waitFor(`(() => !!document.querySelector('[data-schedule-rollback-confirm]'))()`, 6000);
      const confirmClick = await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-rollback-confirm]');
        if (!button) return { missing: '浮层没有确认按钮' };
        button.scrollIntoView({ block: 'center' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      const rolledBack = await waitFor(`(() => {
        if (document.querySelector('[data-schedule-rollback-dialog]')) return null;
        const toast = document.querySelector('.toast');
        const text = toast ? (toast.textContent || '').replace(/\\s+/g, ' ').trim() : '';
        return text.includes('已回退') ? { text } : null;
      })()`, 8000);
      add('确认「回退并恢复运行」：浮层关闭 + toast 含「已回退」'
        + '（演示模式的 mock 在内存里、刷新会回种子，所以这里不断言刷新后的 enabled 持久态）',
        !!reopenRollback.ok && !!rollbackReopened && !!confirmClick.ok && !!rolledBack,
        rolledBack ? rolledBack.text.slice(0, 90)
          : '8 秒内没等到 toast · reopen=' + (reopenRollback.ok ? 'ok' : reopenRollback.detail)
            + ' · dialog=' + (rollbackReopened ? 'ok' : '没出现') + ' · confirm=' + (confirmClick.ok ? 'ok' : confirmClick.detail));

      // 空态：把剩下三条种子也删掉（mock 全在页面内存里，删完即空）。
      for (const id of ['sched_demo_interview', 'sched_demo_digest', 'sched_demo_weekly']) {
        await dismiss();
        await clickWithScript(cdp, `
          const button = document.querySelector('[data-schedule-row="${id}"] [data-schedule-delete]');
          if (!button) return { missing: '行已不在' };
          button.scrollIntoView({ block: 'center', inline: 'nearest' });
          const rect = button.getBoundingClientRect();
          const x = Math.round(rect.x + rect.width / 2);
          const y = Math.round(rect.y + rect.height / 2);
          const hit = document.elementFromPoint(x, y);
          return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
            hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
        await sleep(180);
      }
      const empty = await waitFor(`(() => {
        const node = document.querySelector('[data-schedules-empty]');
        if (!node) return null;
        return (node.textContent || '').replace(/\\s+/g, ' ').trim();
      })()`, 8000);
      add('删空后给空态说明卡而不是空白',
        !!empty && /还没有定时任务。新建一条，让 Lumen 按节奏自己干活。/.test(empty),
        empty ? empty.slice(0, 80) : '8 秒内没等到空态');
      add('空态时表格整块收掉',
        await evaluate(cdp, '(() => document.querySelectorAll(\'[data-schedule-row]\').length === 0)()'));
      const emptySnapshot = await evaluate(cdp, `(() => ({
        none: !!document.querySelector('[data-schedules-empty="none"]'),
        failing: !!document.querySelector('[data-schedules-empty="failing"]'),
        counts: [...document.querySelectorAll('[data-schedules-filter]')]
          .map(node => (node.textContent || '').replace(/\\s+/g, ' ').trim()),
      }))()`);
      add('删空后计数归零（全部 0 / 一直在失败 0）',
        !!emptySnapshot && emptySnapshot.counts.join('|') === '全部 0|一直在失败 0',
        emptySnapshot ? emptySnapshot.counts.join(' / ') : '读不到筛选条');
      add('一条任务都没有时是「none」空态，不是失败筛选空态',
        !!emptySnapshot && emptySnapshot.none === true && emptySnapshot.failing === false,
        emptySnapshot ? 'none=' + emptySnapshot.none + ' · failing=' + emptySnapshot.failing : '读不到空态');
      return checks;
    },
  },
  {
    // 窄屏（390×844）：表格必须变成卡片，标签靠 `::before { content: attr(data-label) }` 补，
    // 且三个操作按钮在触摸宽度下仍然点得到——这一组顺手用真鼠标点两个按钮证明它不是摆设。
    key: 'schedules-narrow',
    path: '/schedules?demo=1',
    title: '定时任务 · 窄屏 390×844 卡片化',
    viewport: { width: 390, height: 844, mobile: true },
    timeout: 20000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      add('视口确实是 390 宽（<= 420）', window.innerWidth <= 420, 'innerWidth=' + window.innerWidth);
      add('整页没有横向溢出（scrollWidth <= innerWidth + 2）',
        document.documentElement.scrollWidth <= window.innerWidth + 2,
        'scrollWidth=' + document.documentElement.scrollWidth + ' · innerWidth=' + window.innerWidth);
      const head = document.querySelector('.schedules-head');
      add('窄屏隐藏表头', !head || getComputedStyle(head).display === 'none',
        head ? 'display=' + getComputedStyle(head).display : '没有表头');
      const cards = [...document.querySelectorAll('[data-schedule-card]')];
      add('三条任务转成三张卡片', cards.length === 3, 'cards=' + cards.length);
      const card = cards[0];
      if (card) {
        const rect = node => node.getBoundingClientRect();
        const nameCell = card.querySelector('.schedules-cell-name');
        const nextCell = card.querySelector('[data-schedule-next]');
        const actions = card.querySelector('.schedules-actions');
        add('卡片不越过视口右边界', rect(card).right <= window.innerWidth + 2,
          'right=' + Math.round(rect(card).right) + ' · innerWidth=' + window.innerWidth);
        add('名称 / 下次 / 操作纵向排列（一排压一排）',
          !!nameCell && !!nextCell && !!actions
            && rect(nameCell).bottom <= rect(nextCell).top + 2 && rect(nextCell).bottom <= rect(actions).top + 2,
          [nameCell, nextCell, actions].map(node => node ? Math.round(rect(node).top) : 'x').join(' → '));
        const labels = [...card.querySelectorAll('.schedules-cell[data-label]')]
          .map(node => getComputedStyle(node, '::before').content);
        add('每个字段由 data-label 提供左侧标签',
          labels.length >= 3 && labels.every(text => text && text !== 'none' && text !== 'normal'),
          labels.join(' / '));
        // 暂停行比别的行多一颗「看看怎么办」（0.103.0），所以按「有没有原因块」数，不写死 3。
        const expectedButtons = card.querySelector('[data-schedule-paused]') ? 4 : 3;
        add('卡片里的操作按钮都在（暂停行四颗：执行 / 恢复运行 / 看看怎么办 / 删除）',
          card.querySelectorAll('.schedules-actions .button').length === expectedButtons,
          'buttons=' + card.querySelectorAll('.schedules-actions .button').length + ' · 期望=' + expectedButtons);
      }
      // 失败筛选条在 390 宽下必须一行放下、不溢出；卡片里的红字最多两行。
      const filters = [...document.querySelectorAll('[data-schedules-filter]')];
      const bar = document.querySelector('.schedules-filters');
      const filterRects = filters.map(node => node.getBoundingClientRect());
      add('窄屏两个筛选按钮都在且不溢出视口',
        filters.length === 2 && filterRects.every(rect => rect.left >= -1 && rect.right <= window.innerWidth + 2),
        filterRects.map(rect => Math.round(rect.left) + '→' + Math.round(rect.right)).join(' / '));
      add('筛选条自身没有横向溢出，两个按钮同一行',
        !!bar && bar.scrollWidth <= bar.clientWidth + 2
          && filterRects.length === 2 && Math.abs(filterRects[0].top - filterRects[1].top) <= 2,
        bar ? 'scroll=' + bar.scrollWidth + '/' + bar.clientWidth + ' · top=' + filterRects.map(rect => Math.round(rect.top)).join('/') : '没有筛选条');
      const narrowError = cards[0] && cards[0].querySelector('[data-schedule-error]');
      const errorRect = narrowError ? narrowError.getBoundingClientRect() : null;
      const errorLine = narrowError ? parseFloat(getComputedStyle(narrowError).lineHeight) || 0 : 0;
      add('卡片里失败红字可见且最多两行（line-clamp: 2）',
        !!narrowError && !!errorRect && errorRect.width > 10 && errorRect.height > 0
          && getComputedStyle(narrowError).webkitLineClamp === '2'
          && errorRect.height <= errorLine * 2 + 3,
        narrowError && errorRect
          ? 'clamp=' + getComputedStyle(narrowError).webkitLineClamp + ' · h=' + Math.round(errorRect.height) + ' · line=' + errorLine
          : '第一张卡片没有失败红字');

      // 最近结果（0.97.0）：窄屏结果块也必须可见、两行截断、不越卡片右边界。
      const narrowResult = cards[0] && cards[0].querySelector('[data-schedule-result]');
      const narrowText = narrowResult && narrowResult.querySelector('.schedules-result-text');
      const narrowRect = narrowText ? narrowText.getBoundingClientRect() : null;
      const narrowLine = narrowText ? parseFloat(getComputedStyle(narrowText).lineHeight) || 0 : 0;
      add('窄屏：失败卡有最近结果，无结果的那张没有',
        !!narrowResult && !!cards[2] && !cards[2].querySelector('[data-schedule-result]'),
        cards.map(node => node.getAttribute('data-schedule-row') + '=' + (node.querySelector('[data-schedule-result]') ? '有' : '无')).join(' '));
      add('窄屏结果块可见、最多两行、不越过视口右边界',
        !!narrowResult && !!narrowRect && narrowRect.width > 20 && narrowRect.height > 0
          && getComputedStyle(narrowText).webkitLineClamp === '2'
          && narrowRect.height <= narrowLine * 2 + 3
          && narrowResult.getBoundingClientRect().right <= window.innerWidth + 2,
        narrowRect
          ? 'h=' + Math.round(narrowRect.height) + ' · line=' + narrowLine + ' · right=' + Math.round(narrowResult.getBoundingClientRect().right)
          : '第一张卡片没有结果块');
      return { checks };
    })()`,
    after: async ({ cdp }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail == null ? '' : String(detail) });
      const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
      const waitFor = async (expression, timeout = 7000) => {
        const deadline = Date.now() + timeout;
        while (Date.now() < deadline) {
          const value = await evaluate(cdp, expression);
          if (value) return value;
          await sleep(150);
        }
        return null;
      };
      const target = await evaluate(cdp, `(() => {
        const card = document.querySelector('[data-schedule-card]');
        return card ? card.getAttribute('data-schedule-row') : '';
      })()`);
      if (!target) { add('取到一张卡片', false, '没有 [data-schedule-card]'); return checks; }
      // ?demo=1 会让 App 首屏自动跑一轮演示对话（App.tsx:120-124 的 demo auto-run），
      // 它请求 fs_write 审批 → 全局 ApprovalDialog 会盖住整页按钮。这里按 Esc 关掉它
      // （Modal 用 document 捕获阶段监听 Escape，dispatch 到 document 就能触发 onClose）。
      const dismiss = async () => {
        for (let attempt = 0; attempt < 12; attempt += 1) {
          const open = await evaluate(cdp, '(() => !!document.querySelector(\'.modal-overlay\'))()');
          if (!open) return true;
          await evaluate(cdp, '(() => { document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })); return true; })()');
          await sleep(200);
          // Esc 万一没生效（焦点被别处抢走 / 显式弹窗），退一步点标题栏的关闭按钮。
          if (await evaluate(cdp, '(() => !!document.querySelector(\'.modal-overlay\'))()')) {
            const clicked = await evaluate(cdp, `(() => {
              const overlay = document.querySelector('.modal-overlay');
              const button = overlay && overlay.querySelector('button[title="关闭弹窗"], .modal header button');
              if (!button) return false;
              button.click();
              return true;
            })()`);
            if (!clicked) return false;
            await sleep(160);
          }
        }
        return false;
      };

      // —— 回访块（0.110.0）在 390 宽下：三段（判定 / 变更小字 / 建议）竖排、全部换行、不横向溢出。
      // 这一段必须先跑：`pausedShot` 是按卡片位置量的，这里滚到页顶/卡片把视口挪走了，
      // 后面那段自己会 `scrollIntoView`，互不影响。滚动是平滑的，量之前得等一下。
      const capacityNarrowReady = await waitFor(`(() => !!document.querySelector('[data-insights-capacity]'))()`, 4000);
      await evaluate(cdp, `(() => {
        const block = document.querySelector('[data-insights-capacity]');
        if (block) block.scrollIntoView({ block: 'center', inline: 'nearest' });
        return true;
      })()`);
      await sleep(500);
      const narrowCapacity = await evaluate(cdp, `(() => {
        const block = document.querySelector('[data-insights-capacity]');
        if (!block) return null;
        const line = block.querySelector('[data-capacity-verdict]');
        const meta = block.querySelector('.schedules-insights-capacity-meta');
        const advice = block.querySelector('[data-capacity-advice]');
        const r = node => (node ? node.getBoundingClientRect() : null);
        const blockRect = block.getBoundingClientRect();
        const lineRect = r(line);
        const metaRect = r(meta);
        const adviceRect = r(advice);
        const style = node => (node ? getComputedStyle(node) : null);
        return {
          verdict: String(block.getAttribute('data-insights-capacity') || ''),
          line: (line ? line.textContent || '' : '').replace(/\\s+/g, ' ').trim(),
          width: Math.round(blockRect.width),
          left: Math.round(blockRect.left),
          right: Math.round(blockRect.right),
          inView: blockRect.height > 0 && blockRect.top >= -1 && blockRect.bottom <= window.innerHeight + 1
            && blockRect.left >= -1 && blockRect.right <= window.innerWidth + 1,
          // 三段各自一行：前一段的底 ≤ 后一段的顶（竖排），且都没有被压成同一行。
          order: !!lineRect && !!metaRect && !!adviceRect
            && lineRect.bottom <= metaRect.top + 2 && metaRect.bottom <= adviceRect.top + 2,
          heights: [lineRect, metaRect, adviceRect].map(rect => (rect ? Math.round(rect.height) : 0)),
          whites: [line, meta, advice].map(node => (style(node) ? style(node).whiteSpace : '')),
          // 逐段量块级容器（span 是 inline，scrollWidth 恒等 ⇒ 量不出溢出）：段落自己有没有被撑破。
          overflows: [...block.querySelectorAll('p')].map(node => node.scrollWidth - node.clientWidth),
          overflow: document.documentElement.scrollWidth - window.innerWidth,
          inner: window.innerWidth,
        };
      })()`);
      add('窄屏：回访块整个在视口内、没有横向溢出（三段各自都在卡片宽度里）',
        !!capacityNarrowReady && !!narrowCapacity && narrowCapacity.verdict === 'no-effect'
          && narrowCapacity.inView && narrowCapacity.overflow <= 2
          && narrowCapacity.overflows.every(value => value <= 1),
        narrowCapacity
          ? 'verdict=' + narrowCapacity.verdict + ' · left=' + narrowCapacity.left + '→' + narrowCapacity.right
            + '/' + narrowCapacity.inner + ' · 溢出=' + narrowCapacity.overflow
            + ' · 段内溢出=' + narrowCapacity.overflows.join(',')
          : '4 秒内没有 [data-insights-capacity]');

      add('窄屏：三段文字竖排（判定 / 变更小字 / 建议自上而下各占一行，长句换行而不截断）',
        !!narrowCapacity && narrowCapacity.order
          && narrowCapacity.whites.every(value => value === 'normal')
          && narrowCapacity.heights.every(height => height > 0)
          && narrowCapacity.line.includes('仍然撞了'),
        narrowCapacity
          ? '高=' + narrowCapacity.heights.join('/') + ' · white-space=' + narrowCapacity.whites.join('/')
            + ' · 判定=' + narrowCapacity.line.slice(0, 28)
          : '读不到回访块');

      // —— 连续两次没用之后（0.111.0）在 390 宽下：结论段折行、链接 44px 触控高，
      // 两行排布（名字一行、数字 + 链接一行）不把卡片顶出横向滚动。
      // 名单在回访块上面一点，先把名单滚到顶部，让两段同时在 844 的高度里。
      await evaluate(cdp, `(() => {
        const list = document.querySelector('[data-insights-targets]');
        if (list) list.scrollIntoView({ block: 'start', inline: 'nearest' });
        return true;
      })()`);
      await sleep(500);
      const narrowStreak = await evaluate(cdp, `(() => {
        const block = document.querySelector('[data-insights-capacity]');
        const streak = block ? block.querySelector('[data-capacity-streak]') : null;
        const link = document.querySelector('[data-insights-target] [data-target-open-run]');
        const row = link ? link.closest('[data-insights-target]') : null;
        const name = row ? row.querySelector('.schedules-insights-target-name') : null;
        const meta = row ? row.querySelector('.schedules-insights-target-meta') : null;
        const rect = node => (node ? node.getBoundingClientRect() : null);
        const style = node => (node ? getComputedStyle(node) : null);
        const sr = rect(streak);
        const lr = rect(link);
        const nr = rect(name);
        const mr = rect(meta);
        const rowRect = rect(row);
        return {
          hasStreak: !!streak, hasLink: !!link,
          text: (streak ? streak.textContent || '' : '').replace(/\\s+/g, ' ').trim(),
          white: style(streak) ? style(streak).whiteSpace : '',
          lines: streak ? Math.round(streak.clientHeight / (parseFloat(style(streak).lineHeight) || 18)) : 0,
          streakHeight: sr ? Math.round(sr.height) : 0,
          streakOverflow: streak ? streak.scrollWidth - streak.clientWidth : 0,
          streakInView: !!sr && sr.top >= -1 && sr.bottom <= window.innerHeight + 1
            && sr.left >= -1 && sr.right <= window.innerWidth + 1,
          linkHeight: lr ? Math.round(lr.height) : 0,
          linkInView: !!lr && lr.height > 0 && lr.top >= -1 && lr.bottom <= window.innerHeight + 1
            && lr.left >= -1 && lr.right <= window.innerWidth + 1,
          linkBelowName: !!(lr && nr) && lr.top >= nr.bottom - 1,
          // 链接 44px 高、数字 17px 高，两者在 align-items: center 下中心对齐：判「同一行」看竖向重叠。
          metaInline: !!(lr && mr) && lr.top < mr.bottom && lr.bottom > mr.top,
          rowInside: !!rowRect && rowRect.left >= -1 && rowRect.right <= window.innerWidth + 1,
          overflow: document.documentElement.scrollWidth - window.innerWidth,
          inner: window.innerWidth,
        };
      })()`);
      add('窄屏：streak 段整个在视口内、长句折行（white-space: normal，至少两行）、段内与整页都没有横向溢出',
        !!narrowStreak && narrowStreak.hasStreak
          && narrowStreak.text.includes('步数不是瓶颈')
          && narrowStreak.white === 'normal'
          && narrowStreak.lines >= 2 && narrowStreak.streakHeight > 24
          && narrowStreak.streakInView && narrowStreak.streakOverflow <= 1
          && narrowStreak.overflow <= 2,
        narrowStreak
          ? '行数=' + narrowStreak.lines + ' · 高=' + narrowStreak.streakHeight + ' · white-space=' + narrowStreak.white
            + ' · 段内溢出=' + narrowStreak.streakOverflow + ' · 整页溢出=' + narrowStreak.overflow + '/' + narrowStreak.inner
          : '没有 [data-capacity-streak]');

      add('窄屏：「看那一轮」高 ≥44px、在视口内不越界，名字一行 + 数字与链接一行（两行排布，不溢出卡片）',
        !!narrowStreak && narrowStreak.hasLink
          && narrowStreak.linkHeight >= 44 && narrowStreak.linkInView
          && narrowStreak.linkBelowName && narrowStreak.metaInline
          && narrowStreak.rowInside && narrowStreak.overflow <= 2,
        narrowStreak
          ? '链接高=' + narrowStreak.linkHeight + ' · 在视口=' + (narrowStreak.linkInView ? '是' : '否')
            + ' · 名字下一行=' + (narrowStreak.linkBelowName ? '是' : '否')
            + ' · 行内=' + (narrowStreak.rowInside ? '是' : '否') + ' · 溢出=' + narrowStreak.overflow
          : '没有 [data-target-open-run]');

      // —— 自动暂停（0.102.0）：390 宽下原因块不许横向溢出，恢复按钮得是手指能点准的尺寸
      // （44px 是这块屏上的可点下限；桌面端的行内按钮是 30px，那是鼠标尺寸）。
      await dismiss();
      const pausedShot = await evaluate(cdp, `(() => {
        const card = document.querySelector('[data-schedule-row="${target}"]');
        const block = card && card.querySelector('[data-schedule-paused]');
        const text = block && block.querySelector('.schedules-paused-text');
        const button = card && card.querySelector('[data-schedule-resume]');
        if (!block || !button) return null;
        const blockRect = block.getBoundingClientRect();
        const buttonRect = button.getBoundingClientRect();
        return {
          chip: ((card.querySelector('.schedules-chip') || {}).textContent || '').trim(),
          visible: blockRect.height > 0 && blockRect.width > 0
            && blockRect.left >= -1 && blockRect.right <= window.innerWidth + 2,
          left: Math.round(blockRect.left), right: Math.round(blockRect.right),
          width: Math.round(blockRect.width),
          clamp: text ? getComputedStyle(text).webkitLineClamp : '',
          overflow: document.documentElement.scrollWidth - window.innerWidth,
          inside: buttonRect.height > 0 && buttonRect.left >= -1 && buttonRect.right <= window.innerWidth + 2,
        };
      })()`);
      add('窄屏：原因块在视口内、两行截断，整页没有横向溢出',
        !!pausedShot && pausedShot.visible && pausedShot.clamp === '2' && pausedShot.overflow <= 2,
        pausedShot
          ? 'left=' + pausedShot.left + '→' + pausedShot.right + ' · 宽=' + pausedShot.width + ' · clamp=' + pausedShot.clamp
            + ' · 溢出=' + pausedShot.overflow + ' · chip=' + pausedShot.chip
          : '第一张卡片没有原因块');
      // —— 救急浮层（0.103.0）在 390 宽下：占满宽度（inset: 8px）、正文自己滚且不横向溢出、
      // 三颗按钮纵向堆叠且高度 ≥44px（拇指尺寸）。看完就关掉，后面的恢复/停用/重试才点得到卡片。
      const narrowRescueOpen = await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-row="${target}"] [data-schedule-rescue]');
        if (!button) return { missing: '卡片里没有 [data-schedule-rescue]' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      const narrowLoaded = await waitFor(`(() => {
        const dialog = document.querySelector('[data-schedule-rescue-dialog]');
        const headline = dialog && dialog.querySelector('[data-rescue-headline]');
        return !!headline && (headline.textContent || '').trim() ? true : null;
      })()`, 8000);
      const narrowShot = await evaluate(cdp, `(() => {
        const overlay = document.querySelector('.schedules-rescue-overlay');
        const dialog = document.querySelector('[data-schedule-rescue-dialog]');
        if (!overlay || !dialog) return null;
        const body = dialog.querySelector('.schedules-rescue-body');
        const buttons = [...dialog.querySelectorAll('[data-rescue-apply], [data-rescue-only], [data-rescue-cancel]')];
        const rects = buttons.map(node => node.getBoundingClientRect());
        const dialogRect = dialog.getBoundingClientRect();
        return {
          left: Math.round(dialogRect.left), right: Math.round(dialogRect.right),
          width: Math.round(dialogRect.width), innerWidth: window.innerWidth,
          bodyOverflowY: body ? getComputedStyle(body).overflowY : '',
          bodyScroll: body ? body.scrollWidth : 0,
          bodyClient: body ? body.clientWidth : 0,
          heights: rects.map(rect => Math.round(rect.height)),
          widths: rects.map(rect => Math.round(rect.width)),
          tops: rects.map(rect => Math.round(rect.top)),
          pageOverflow: document.documentElement.scrollWidth - window.innerWidth,
        };
      })()`);
      add('窄屏：「看看怎么办」点开浮层，对话框占满宽度（左右各 8px）',
        narrowRescueOpen.ok && !!narrowLoaded && !!narrowShot
          && Math.abs(narrowShot.left - 8) <= 2
          && Math.abs(narrowShot.right - (narrowShot.innerWidth - 8)) <= 2,
        narrowShot
          ? narrowShot.left + '→' + narrowShot.right + ' · 宽=' + narrowShot.width + ' · 视口=' + narrowShot.innerWidth
          : narrowRescueOpen.detail);
      add('窄屏：正文可滚（overflow-y: auto）且不横向溢出（scrollWidth <= clientWidth + 2）',
        !!narrowShot && narrowShot.bodyOverflowY === 'auto'
          && narrowShot.bodyScroll <= narrowShot.bodyClient + 2 && narrowShot.pageOverflow <= 2,
        narrowShot
          ? 'scroll=' + narrowShot.bodyScroll + '/' + narrowShot.bodyClient + ' · overflow-y=' + narrowShot.bodyOverflowY
            + ' · 页面溢出=' + narrowShot.pageOverflow
          : '读不到正文');
      add('窄屏：三颗按钮纵向堆叠、高度各 ≥44px、占满浮层宽度',
        !!narrowShot && narrowShot.heights.length === 3 && narrowShot.heights.every(height => height >= 44)
          && narrowShot.tops[0] < narrowShot.tops[1] && narrowShot.tops[1] < narrowShot.tops[2]
          && narrowShot.widths.every(width => width >= narrowShot.width - 30),
        narrowShot ? '高=' + narrowShot.heights.join('/') + ' · top=' + narrowShot.tops.join('/') + ' · 宽=' + narrowShot.widths.join('/') : '读不到按钮');
      await clickWithScript(cdp, `
        const button = document.querySelector('[data-rescue-cancel]');
        if (!button) return { missing: '没有 [data-rescue-cancel]' };
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      await waitFor(`(() => !document.querySelector('[data-schedule-rescue-dialog]'))()`, 6000);
      await dismiss();

      const resumeTap = await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-row="${target}"] [data-schedule-resume]');
        if (!button) return { missing: '卡片里没有 [data-schedule-resume]' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, width: Math.round(rect.width), height: Math.round(rect.height),
          inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      const resumedNarrow = await waitFor(`(() => {
        const card = document.querySelector('[data-schedule-row="${target}"]');
        const chip = card && card.querySelector('.schedules-chip');
        const enabled = !!chip && (chip.textContent || '').trim() === '启用' && !card.querySelector('[data-schedule-paused]');
        return enabled ? '启用' : null;
      })()`);
      // clickWithScript 只会把坐标脚本的返回值挂在 `spot` 上（外面是 { ok, detail, spot }）。
      const tapBox = (resumeTap.spot || {});
      add('窄屏：恢复按钮在视口内、宽高 ≥ 44px，真鼠标点完状态变「启用」（原因块一起消失）',
        resumeTap.ok && tapBox.width >= 44 && tapBox.height >= 44 && !!pausedShot && pausedShot.inside
          && resumedNarrow === '启用',
        resumeTap.ok
          ? tapBox.width + '×' + tapBox.height + ' · ' + (resumedNarrow ? '已恢复' : '7 秒内没恢复')
          : resumeTap.detail);

      await dismiss();
      const toggled = await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-row="${target}"] [data-schedule-toggle]');
        if (!button) return { missing: '卡片里没有 [data-schedule-toggle]' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      add('窄屏下「停用」按钮真的点得到', toggled.ok, toggled.ok ? '命中按钮' : toggled.detail);
      const flipped = await waitFor(`(() => {
        const card = document.querySelector('[data-schedule-row="${target}"]');
        if (!card) return null;
        const chip = ((card.querySelector('.schedules-chip') || {}).textContent || '').trim();
        return chip === '禁用' ? chip : null;
      })()`);
      add('点完卡片里的 chip 变成「禁用」', flipped === '禁用', flipped || '7 秒内没变');

      await dismiss();
      const ran = await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-row="${target}"] [data-schedule-run]');
        if (!button) return { missing: '卡片里没有 [data-schedule-run]' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      add('窄屏下「重试」按钮真的点得到（失败行的排期按钮）', ran.ok, ran.ok ? '命中按钮' : ran.detail);
      const pending = await waitFor(`(() => {
        const card = document.querySelector('[data-schedule-row="${target}"]');
        if (!card) return null;
        const next = card.querySelector('[data-schedule-next]');
        return next && next.getAttribute('data-schedule-next') === 'pending' ? (next.textContent || '').trim() : null;
      })()`);
      add('点完「下次」变成「已排入下一轮 · 15 秒内」',
        !!pending && /已排入下一轮 · 15 秒内/.test(pending), pending || '7 秒内没变');

      const overflow = await evaluate(cdp, `(() => ({
        scroll: document.documentElement.scrollWidth,
        inner: window.innerWidth,
        toast: !!document.querySelector('.toast'),
      }))()`);
      add('交互后整页仍无横向溢出（scrollWidth <= innerWidth + 2）',
        !!overflow && overflow.scroll <= overflow.inner + 2,
        overflow ? 'scrollWidth=' + overflow.scroll + ' · innerWidth=' + overflow.inner : '读不到');

      // 最近结果（0.97.0）：窄屏点开正文后，块要自然变高，整页不能横向溢出。
      const resultBefore = await evaluate(cdp, `(() => {
        const text = document.querySelector('[data-schedule-row="${target}"] .schedules-result-text');
        return text ? Math.round(text.getBoundingClientRect().height) : 0;
      })()`);
      await dismiss();
      const resultClick = await clickWithScript(cdp, `
        const target = document.querySelector('[data-schedule-row="${target}"] [data-schedule-result] .schedules-result-text');
        if (!target) return { missing: '卡片里没有结果正文' };
        target.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = target.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + Math.min(rect.height / 2, 14));
        const hit = document.elementFromPoint(x, y);
        const block = target.closest('[data-schedule-result]');
        return { x, y, inside: !!hit && !!block && (hit === target || target.contains(hit) || block.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      add('窄屏点结果正文能展开', resultClick.ok, resultClick.ok ? '命中结果正文' : resultClick.detail);
      const narrowOpen = await waitFor(`(() => {
        const block = document.querySelector('[data-schedule-row="${target}"] [data-schedule-result]');
        if (!block || block.getAttribute('data-schedule-result') !== 'open') return null;
        const text = block.querySelector('.schedules-result-text');
        return {
          height: text ? Math.round(text.getBoundingClientRect().height) : 0,
          scroll: document.documentElement.scrollWidth,
          inner: window.innerWidth,
          right: Math.round(block.getBoundingClientRect().right),
          link: !!block.querySelector('[data-schedule-result-link]'),
        };
      })()`);
      add('窄屏展开后结果块自然变高，整页仍无横向溢出',
        !!narrowOpen && narrowOpen.height > resultBefore + 4
          && narrowOpen.scroll <= narrowOpen.inner + 2 && narrowOpen.right <= narrowOpen.inner + 2,
        narrowOpen
          ? 'h=' + resultBefore + '→' + narrowOpen.height + ' · scroll=' + narrowOpen.scroll + '/' + narrowOpen.inner + ' · right=' + narrowOpen.right
          : '7 秒内没展开');
      add('窄屏展开态里带 lastMessageId 的行有跳转入口',
        !!narrowOpen && narrowOpen.link === true, narrowOpen ? 'link=' + narrowOpen.link : '没有展开态');

      // 运行历史（0.99.0）：390 宽下展开也得排得下——时间与 chip 允许换行，但不许把页面顶宽。
      // 晨间摘要那行有 8 轮演示记录（4 成功 / 3 空产出 / 1 失败），是唯一有内容的行。
      await dismiss();
      const runsClick = await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-row="sched_demo_digest"] [data-schedule-runs-toggle]');
        if (!button) return { missing: '卡片里没有 [data-schedule-runs-toggle]' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      add('窄屏下「运行历史」按钮真的点得到', runsClick.ok, runsClick.ok ? '命中按钮' : runsClick.detail);
      const narrowRuns = await waitFor(`(() => {
        const card = document.querySelector('[data-schedule-row="sched_demo_digest"]');
        const panel = card && card.querySelector('[data-schedule-runs]');
        if (!panel || panel.querySelectorAll('[data-schedule-run]').length === 0) return null;
        const runs = [...panel.querySelectorAll('[data-schedule-run]')];
        const chip = node => node.querySelector('[data-run-outcome]');
        const time = node => node.querySelector('.schedules-run-time');
        return {
          items: runs.length,
          times: runs.map(node => (time(node) ? (time(node).textContent || '').trim() : '')),
          outcomes: runs.map(node => node.getAttribute('data-schedule-run')),
          chips: runs.map(node => (chip(node) ? (chip(node).textContent || '').replace(/\\s+/g, ' ').trim() : '')),
          spilled: runs.filter(node => Math.round(node.getBoundingClientRect().right) > window.innerWidth + 2).length,
          shapes: runs.map(node => {
            const shape = node.querySelector('.schedule-run-shape');
            return shape ? {
              text: (shape.textContent || '').replace(/\\s+/g, ' ').trim(),
              right: Math.round(shape.getBoundingClientRect().right),
              wrap: getComputedStyle(shape).whiteSpace,
            } : null;
          }),
          right: Math.round(panel.getBoundingClientRect().right),
          scroll: document.documentElement.scrollWidth,
          inner: window.innerWidth,
        };
      })()`, 7000);
      // 0.109.0 起 8 条（多了两轮撞上限的空产出）：条数与 chip 计数跟着改，其余断言不动。
      add('窄屏展开后有 8 条运行记录，时间是「MM-DD HH:mm」、三种结局 chip 都在',
        !!narrowRuns && narrowRuns.items === 8
          && narrowRuns.times.every(text => /^\d{2}-\d{2} \d{2}:\d{2}$/.test(text))
          && narrowRuns.chips.filter(text => text === '成功').length === 4
          && narrowRuns.chips.filter(text => text === '空产出').length === 3
          && narrowRuns.chips.filter(text => text === '失败').length === 1,
        narrowRuns
          ? 'items=' + narrowRuns.items + ' · ' + narrowRuns.times.join(' / ') + ' · ' + narrowRuns.chips.join(',')
          : '7 秒内没展开');
      add('窄屏展开后整页与运行历史块都不横向溢出（scrollWidth / right <= innerWidth + 2）',
        !!narrowRuns && narrowRuns.scroll <= narrowRuns.inner + 2
          && narrowRuns.right <= narrowRuns.inner + 2 && narrowRuns.spilled === 0,
        narrowRuns
          ? 'scroll=' + narrowRuns.scroll + '/' + narrowRuns.inner + ' · panelRight=' + narrowRuns.right + ' · 越界行=' + narrowRuns.spilled
          : '读不到几何');
      // 0.100.0：元信息（N 步 · 停因）在 390 宽下允许换行，但不许把任何一行顶出视口。
      add('窄屏：每行元信息都在视口内，不横向溢出（scrollWidth <= innerWidth + 2）',
        !!narrowRuns && narrowRuns.shapes.length === 8
          && narrowRuns.shapes.every(shape => !!shape && shape.right <= narrowRuns.inner + 2)
          && narrowRuns.scroll <= narrowRuns.inner + 2,
        narrowRuns
          ? 'scroll=' + narrowRuns.scroll + '/' + narrowRuns.inner + ' · 元信息=' + narrowRuns.shapes.map(shape => shape ? shape.text : 'x').join(' / ')
            + ' · maxRight=' + Math.max(...narrowRuns.shapes.filter(Boolean).map(shape => shape.right))
          : '读不到元信息几何');

      // 恢复时间线（0.105.0）在 390 宽下也得成立：圆点一行放下、不越过卡片右边界，
      // 「回退上一版提示词」按钮是手指能点准的尺寸（≥44px）。这里只量不点——点了会弹确认浮层，
      // 桌面那组已经把「确认 / 取消 / toast」跑过一遍，窄屏只验它够大、且没被别的元素盖住。
      await dismiss();
      const narrowTimeline = await evaluate(cdp, `(() => {
        const card = document.querySelector('[data-schedule-row="sched_demo_interview"]');
        const box = card && card.querySelector('[data-schedule-attempts]');
        if (!card || !box) return null;
        const dots = [...box.querySelectorAll('[data-attempt-verdict]')];
        const list = box.querySelector('ol');
        const button = box.querySelector('[data-schedule-rollback]');
        if (!button) return { missing: '时间线里没有回退按钮', dots: dots.length };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        const cardRect = card.getBoundingClientRect();
        const advice = box.querySelector('[data-schedule-advice]');
        return {
          dots: dots.length,
          last: String(dots[dots.length - 1].getAttribute('data-attempt-verdict') || ''),
          wrap: list ? getComputedStyle(list).flexWrap : '',
          cardRight: Math.round(cardRect.right),
          dotRights: dots.map(node => Math.round(node.getBoundingClientRect().right)),
          width: Math.round(rect.width),
          height: Math.round(rect.height),
          inside: !!hit && (hit === button || button.contains(hit)),
          advice: advice ? (advice.textContent || '').trim() : '',
          scroll: document.documentElement.scrollWidth,
          inner: window.innerWidth,
        };
      })()`);
      add('窄屏：访谈卡有恢复时间线（圆点 ≥2、最后一个是 worse、建议含「更差」），圆点不换行也不越过卡片右边界',
        !!narrowTimeline && narrowTimeline.dots >= 2 && narrowTimeline.last === 'worse'
          && narrowTimeline.wrap === 'nowrap'
          && narrowTimeline.dotRights.every(right => right <= narrowTimeline.cardRight + 2)
          && narrowTimeline.advice.includes('更差')
          && narrowTimeline.scroll <= narrowTimeline.inner + 2,
        narrowTimeline
          ? 'dots=' + narrowTimeline.dots + ' · last=' + narrowTimeline.last + ' · wrap=' + narrowTimeline.wrap
            + ' · ' + narrowTimeline.advice.slice(0, 30)
          : '访谈卡没有时间线');
      const narrowDigestTimeline = await evaluate(cdp,
        `(() => !document.querySelector('[data-schedule-row="sched_demo_digest"] [data-schedule-attempts]'))()`);
      add('窄屏：「回退上一版提示词」≥44px 且命中自己；摘要卡（只有一次恢复）仍然没有时间线',
        !!narrowTimeline && narrowTimeline.height >= 44 && narrowTimeline.inside === true
          && narrowDigestTimeline === true,
        narrowTimeline
          ? 'h=' + narrowTimeline.height + ' · w=' + narrowTimeline.width + ' · inside=' + narrowTimeline.inside
            + ' · 摘要时间线=' + !narrowDigestTimeline
          : '没有回退按钮');

      // ---------- 0.106.0：版本块在 390 宽下也得排得下 ----------
      // 一行放不下「v号 + 预览 + 战绩 + 按钮」，于是折成三排：预览截断、按钮垫底撑 44px。
      // 断言只认两条硬线——行内不横向溢出、按钮够大能点中。
      const narrowVersions = await evaluate(cdp, `(() => {
        const card = document.querySelector('[data-schedule-row="sched_demo_interview"]');
        const box = card && card.querySelector('[data-schedule-versions]');
        if (!box) return null;
        const rows = [...box.querySelectorAll('[data-schedule-version]')];
        const button = box.querySelector('[data-schedule-version-back]');
        if (!button) return { rows: rows.length, missing: 'v1 行没有 [data-schedule-version-back]' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return {
          rows: rows.length,
          scrolls: rows.map(node => node.scrollWidth),
          clients: rows.map(node => node.clientWidth),
          ellipsis: rows.map(node => {
            const preview = node.querySelector('.schedules-version-preview');
            return preview ? getComputedStyle(preview).textOverflow : '';
          }),
          rowRights: rows.map(node => Math.round(node.getBoundingClientRect().right)),
          cardRight: Math.round(card.getBoundingClientRect().right),
          height: Math.round(rect.height),
          width: Math.round(rect.width),
          inside: !!hit && (hit === button || button.contains(hit)),
          scroll: document.documentElement.scrollWidth,
          inner: window.innerWidth,
        };
      })()`);
      const versionsFit = !!narrowVersions && narrowVersions.rows === 3
        && narrowVersions.scrolls.every((width, index) => width <= narrowVersions.clients[index] + 2)
        && narrowVersions.rowRights.every(right => right <= narrowVersions.cardRight + 2)
        && narrowVersions.scroll <= narrowVersions.inner + 2;
      add('窄屏：版本块 3 行，每行 scrollWidth <= clientWidth + 2（预览省略号截断、不横向溢出）',
        versionsFit,
        narrowVersions
          ? 'rows=' + narrowVersions.rows
            + ' · scrollWidth/clientWidth=' + narrowVersions.scrolls.map((width, index) => width + '/' + narrowVersions.clients[index]).join(' ')
            + ' · overflow=' + narrowVersions.ellipsis.join(',')
            + ' · page=' + narrowVersions.scroll + '/' + narrowVersions.inner
          : '访谈卡没有版本块');
      add('窄屏：版本行里的「回到这一版」≥44px 高且命中自己',
        !!narrowVersions && narrowVersions.height >= 44 && narrowVersions.inside === true,
        narrowVersions
          ? (narrowVersions.missing
            ?? ('h=' + narrowVersions.height + ' · w=' + narrowVersions.width + ' · inside=' + narrowVersions.inside))
          : '读不到版本块');
      // ---------- 0.107.0：窄屏展开「看改了什么」也不能把页面顶宽 ----------
      // 提示词里常有长 URL（diff 行按 anywhere 断行），390 宽下这块最容易漏——只认两条硬线：
      // 一个像素都不横向溢出、按钮是手指点得中的 44px。
      await dismiss();
      const narrowDiffOpen = await clickWithScript(cdp, `
        const button = document.querySelector('[data-schedule-row="sched_demo_interview"] [data-schedule-version="1"] [data-version-diff-toggle]');
        if (!button) return { missing: 'v2 行没有 [data-version-diff-toggle]' };
        button.scrollIntoView({ block: 'center', inline: 'nearest' });
        const rect = button.getBoundingClientRect();
        const x = Math.round(rect.x + rect.width / 2);
        const y = Math.round(rect.y + rect.height / 2);
        const hit = document.elementFromPoint(x, y);
        return { x, y, inside: !!hit && (hit === button || button.contains(hit)),
          hit: hit ? String(hit.tagName) + '.' + String(hit.className || '') : '' };`);
      const narrowDiff = await waitFor(`(() => {
        const card = document.querySelector('[data-schedule-row="sched_demo_interview"]');
        const box = card && card.querySelector('[data-version-diff="1"]');
        if (!box) return null;
        const lines = [...box.querySelectorAll('[data-diff-line]')];
        const toggle = card.querySelector('[data-schedule-version="1"] [data-version-diff-toggle]');
        const rect = toggle ? toggle.getBoundingClientRect() : null;
        return {
          lines: lines.length,
          scroll: box.scrollWidth, client: box.clientWidth,
          lineScrolls: lines.map(node => node.scrollWidth),
          lineClients: lines.map(node => node.clientWidth),
          wraps: lines.map(node => {
            const text = node.querySelector('.schedules-version-diff-text');
            return text ? getComputedStyle(text).overflowWrap : '';
          }),
          height: rect ? Math.round(rect.height) : 0,
          width: rect ? Math.round(rect.width) : 0,
          right: Math.round(box.getBoundingClientRect().right),
          cardRight: Math.round(card.getBoundingClientRect().right),
          page: document.documentElement.scrollWidth, inner: window.innerWidth,
        };
      })()`, 6000);
      add('窄屏：展开差异后不横向溢出（diff 块与每一行 scrollWidth <= clientWidth + 2，页面也不溢出）',
        !!narrowDiffOpen.ok && !!narrowDiff && narrowDiff.lines >= 1
          && narrowDiff.scroll <= narrowDiff.client + 2
          && narrowDiff.lineClients.every(width => width > 10)
          && narrowDiff.lineScrolls.every((width, index) => width <= narrowDiff.lineClients[index] + 2)
          && narrowDiff.wraps.every(wrap => wrap === 'anywhere')
          && narrowDiff.right <= narrowDiff.cardRight + 2
          && narrowDiff.page <= narrowDiff.inner + 2,
        narrowDiff
          ? 'lines=' + narrowDiff.lines + ' · 块=' + narrowDiff.scroll + '/' + narrowDiff.client
            + ' · 行=' + narrowDiff.lineScrolls.map((width, index) => width + '/' + narrowDiff.lineClients[index]).join(' ')
            + ' · wrap=' + narrowDiff.wraps.join(',') + ' · right=' + narrowDiff.right + '/' + narrowDiff.cardRight
            + ' · 页面=' + narrowDiff.page + '/' + narrowDiff.inner
          : '6 秒内没展开 · ' + (narrowDiffOpen.ok ? 'ok' : narrowDiffOpen.detail));
      add('窄屏：「看改了什么」按钮 ≥44px 高、撑满版本行宽度、命中自己',
        !!narrowDiffOpen.ok && !!narrowDiff && narrowDiff.height >= 44
          && (narrowDiffOpen.spot || {}).inside === true && narrowDiff.width >= 200,
        narrowDiff
          ? 'h=' + narrowDiff.height + ' · w=' + narrowDiff.width + ' · inside=' + (narrowDiffOpen.spot || {}).inside
          : '读不到按钮尺寸');

      // ---------- 0.108.0：跨任务透视卡在 390 宽下也得站得住 ----------
      // 这一宽上桶行折成两排（label + 轮次在上、结果小字在下），三段比例条整条不画：
      // 5px 的小条在这个宽度上读不出比例，留着只会挤掉小字。只认两条硬线——
      // 卡片不出视口、页面一个像素都不横向溢出。
      await dismiss();
      const narrowInsights = await evaluate(cdp, `(() => {
        const card = document.querySelector('[data-schedules-insights]');
        if (!card) return null;
        card.scrollIntoView({ block: 'start', inline: 'nearest' });
        const rect = card.getBoundingClientRect();
        const buckets = [...card.querySelectorAll('[data-insights-bucket]')];
        const bars = [...card.querySelectorAll('[data-insights-bar]')];
        return {
          visible: rect.height > 0 && rect.width > 0 && rect.left >= -1 && rect.right <= window.innerWidth + 2,
          left: Math.round(rect.left), right: Math.round(rect.right), width: Math.round(rect.width),
          buckets: buckets.length,
          bars: bars.length,
          hidden: bars.length > 0 && bars.every(bar => getComputedStyle(bar.parentElement).display === 'none'),
          // 两排：结果小字整行都落在 label 行的下边（不是同一排，也没被压到上面）。
          stacked: buckets.every(node => {
            const head = node.querySelector('.schedules-insights-bucket-head');
            const mix = node.querySelector('.schedules-insights-mix');
            if (!head || !mix) return false;
            return Math.round(mix.getBoundingClientRect().top) >= Math.round(head.getBoundingClientRect().bottom) - 2;
          }),
          spilled: buckets.filter(node => Math.round(node.getBoundingClientRect().right) > window.innerWidth + 2).length,
          scroll: document.documentElement.scrollWidth, inner: window.innerWidth,
        };
      })()`);
      add('窄屏：透视卡整张在视口内、桶行折成两排（结果小字在 label 行下面）、页面不横向溢出',
        !!narrowInsights && narrowInsights.visible && narrowInsights.buckets >= 2
          && narrowInsights.stacked && narrowInsights.spilled === 0
          && narrowInsights.scroll <= narrowInsights.inner + 2,
        narrowInsights
          ? 'w=' + narrowInsights.width + ' · right=' + narrowInsights.right + '/' + narrowInsights.inner
            + ' · 桶=' + narrowInsights.buckets + ' · 越界桶=' + narrowInsights.spilled
            + ' · 两排=' + narrowInsights.stacked + ' · 页面=' + narrowInsights.scroll + '/' + narrowInsights.inner
          : '没有 [data-schedules-insights]');
      add('窄屏：三段比例条整条 display:none（这个宽度上不画比例，让位给结果小字）',
        !!narrowInsights && narrowInsights.bars >= 3 && narrowInsights.hidden === true,
        narrowInsights
          ? 'bars=' + narrowInsights.bars + ' · hidden=' + narrowInsights.hidden
          : '读不到比例条');

      // ---------- 0.109.0：「该动手的是容量」名单在 390 宽下也得站得住 ----------
      // 名字与数字折两行（名字在上、数字在下），「提高一档」按钮垫底撑 44px。只认两条硬线：
      // 每一行都在视口内、页面一个像素都不横向溢出——长任务名换行而不是把页面顶宽。
      const narrowTargets = await evaluate(cdp, `(() => {
        const block = document.querySelector('[data-insights-targets]');
        if (!block) return null;
        block.scrollIntoView({ block: 'start', inline: 'nearest' });
        const rows = [...block.querySelectorAll('[data-insights-target]')].map(node => {
          const name = node.querySelector('.schedules-insights-target-name');
          const meta = node.querySelector('.schedules-insights-target-meta');
          const rect = node.getBoundingClientRect();
          return {
            id: String(node.getAttribute('data-insights-target') || ''),
            height: Math.round(rect.height),
            left: Math.round(rect.left),
            right: Math.round(rect.right),
            inside: rect.left >= -1 && rect.right <= window.innerWidth + 2,
            stacked: !!(name && meta
              && Math.round(meta.getBoundingClientRect().top) >= Math.round(name.getBoundingClientRect().bottom) - 2),
          };
        });
        const button = block.querySelector('[data-insights-raise-steps]');
        const rect = button ? button.getBoundingClientRect() : null;
        return {
          rows,
          button: button ? {
            text: (button.textContent || '').trim(),
            height: Math.round(rect.height),
            width: Math.round(rect.width),
            right: Math.round(rect.right),
            inside: rect.top >= -1 && rect.bottom <= window.innerHeight + 2
              && rect.left >= -1 && rect.right <= window.innerWidth + 2,
          } : null,
          blockWidth: Math.round(block.getBoundingClientRect().width),
          spilled: rows.filter(row => row.right > window.innerWidth + 2).length,
          scroll: document.documentElement.scrollWidth,
          inner: window.innerWidth,
        };
      })()`);
      add('窄屏：名单每行折成两行（名字在上、数字在下）、都在视口内，页面与每行都不横向溢出',
        !!narrowTargets && narrowTargets.rows.length >= 1
          && narrowTargets.rows.every(row => row.stacked && row.inside)
          && narrowTargets.spilled === 0
          && narrowTargets.scroll <= narrowTargets.inner + 2,
        narrowTargets
          ? narrowTargets.rows.map(row => row.id + '：两排=' + row.stacked + ' · ' + row.left + '~' + row.right + '/' + narrowTargets.inner)
              .join(' ; ') + ' · 页面=' + narrowTargets.scroll + '/' + narrowTargets.inner
          : '没有 [data-insights-targets]');
      add('窄屏：「把上限提到 12」按钮高 ≥44px、在视口内、撑满一块宽度',
        !!narrowTargets && !!narrowTargets.button && narrowTargets.button.height >= 44
          && narrowTargets.button.inside === true
          && narrowTargets.button.width >= narrowTargets.blockWidth - 4,
        narrowTargets && narrowTargets.button
          ? 'h=' + narrowTargets.button.height + ' · w=' + narrowTargets.button.width + '/' + narrowTargets.blockWidth
            + ' · 文案=' + narrowTargets.button.text
          : '读不到提高一档按钮');
      return checks;
    },
  },
  {
    // 聊天页消息定位（0.98.0）：`?message=<id>` 在消息加载完之后**只试一次** ——
    // 找到就 `jump()` 过去（复用 message-jump-flash）、给命中元素打上 `data-message-anchor="1"`、
    // 再把 `message` 从地址栏摘掉；找不到就什么都不做（地址栏原样，没有 toast）。
    // 全程 `?demo=1`：mock.ts 把 research 会话那条 user 消息钉成 id=msg_demo_schedule_digest
    // 且挂了 `meta.scheduleId`，所以「定位」和「定时任务来源徽标」能在同一个页面里一起验。
    key: 'chat-message-anchor',
    path: '/chat?demo=1&session=research',
    title: '对话页 · `?message=` 定位 / 定时任务来源徽标',
    timeout: 25000,
    expression: `(() => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const stack = document.querySelector('.chat-flow .message-stack');
      add('对话页渲染出消息列表（?demo=1 的 research 会话）',
        !!document.querySelector('.chat-layout') && !!stack && stack.querySelectorAll('.message').length >= 2,
        stack ? '消息 ' + stack.querySelectorAll('.message').length + ' 条' : '缺少 .message-stack');
      return { checks };
    })()`,
    after: async ({ cdp }) => {
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      // `args` 是 main() 里的局部变量，页组这里拿不到；`keys.base` 与它同一个值（main 传进来的就是 args.base）。
      const anchorUrl = `${keys.base}/chat?demo=1&session=research&message=msg_demo_schedule_digest`;
      const missingUrl = `${keys.base}/chat?demo=1&session=research&message=msg_not_exist`;
      /**
       * 打开一个地址，抓「定位命中」那一刻的快照。`data-message-anchor` 只活 2 秒
       * （和 message-jump-flash 同一个定时器），所以轮询压到 60ms：抓到就返回，不等它消失。
       */
      const anchorShot = async url => {
        await cdp.send('Page.navigate', { url }).catch(() => {});
        const deadline = Date.now() + 15000;
        while (Date.now() < deadline) {
          let shot = null;
          try {
            shot = await evaluate(cdp, `(() => {
              const node = document.querySelector('[data-message-anchor="1"]');
              if (!node) return null;
              const rect = node.getBoundingClientRect();
              const author = node.querySelector('.message-author');
              const badge = author ? author.querySelector('[data-message-schedule]') : null;
              const search = new URLSearchParams(location.search);
              return {
                id: String(node.getAttribute('data-message-id') || ''),
                user: node.classList.contains('message-user'),
                top: Math.round(rect.top), height: Math.round(rect.height), inner: window.innerHeight,
                badge: badge ? String(badge.textContent || '').trim() : '',
                badgeTitle: badge ? String(badge.getAttribute('title') || '') : '',
                badgeRight: badge ? Math.round(badge.getBoundingClientRect().right) : 0,
                rowRight: author ? Math.round(author.getBoundingClientRect().right) : 0,
                overflow: document.documentElement.scrollWidth - window.innerWidth,
                flash: node.classList.contains('message-jump-flash'),
                session: search.get('session'), demo: search.get('demo'), message: search.get('message'),
                assistants: document.querySelectorAll('.message-assistant [data-message-schedule]').length,
              };
            })()`);
          } catch { shot = null; }  // 导航那一瞬的执行上下文会被销毁，重试即可
          if (shot) return shot;
          await sleep(60);
        }
        return null;
      };
      /** 找不到 id 的那一页：轮询到消息真的渲染出来，再静态读一次地址栏与命中标记。 */
      const missingShot = async () => {
        await cdp.send('Page.navigate', { url: missingUrl }).catch(() => {});
        const deadline = Date.now() + 12000;
        while (Date.now() < deadline) {
          const loaded = await evaluate(cdp, `(() => {
            const stack = document.querySelector('.chat-flow .message-stack');
            return stack ? stack.querySelectorAll('.message').length : 0;
          })()`).catch(() => 0);
          if (loaded >= 2) break;
          await sleep(150);
        }
        // 消息加载完那一拍才会跑定位 effect：再等一会儿，确认它真的没改地址栏。
        await sleep(800);
        return evaluate(cdp, `(() => {
          const stack = document.querySelector('.chat-flow .message-stack');
          return {
            messages: stack ? stack.querySelectorAll('.message').length : 0,
            search: location.search,
            anchor: !!document.querySelector('[data-message-anchor="1"]'),
            flashes: document.querySelectorAll('.message-jump-flash').length,
          };
        })()`);
      };

      const first = await anchorShot(anchorUrl);
      add('打开 ?message=<id>：命中元素带 data-message-anchor="1"，且停在视口里',
        !!first && first.id === 'msg_demo_schedule_digest' && first.height > 0
          && first.top >= 0 && first.top < first.inner,
        first ? 'id=' + first.id + ' · top=' + first.top + ' / inner=' + first.inner + ' · h=' + first.height
          : '15 秒内没出现 data-message-anchor');
      add('定位复用的是 jump() 的高亮动画（命中元素同时带 message-jump-flash）',
        !!first && first.flash === true, first ? 'flash=' + first.flash : '没有命中');
      add('定位后地址栏摘掉 message，session / demo 原样保留',
        !!first && first.message === null && first.session === 'research' && first.demo === '1',
        first ? 'search 里 message=' + first.message + ' · session=' + first.session + ' · demo=' + first.demo : '没有命中');
      add('命中消息的头部有 [data-message-schedule]，文案以「定时任务 · 」开头',
        !!first && first.badge.startsWith('定时任务 · '),
        first ? '「' + first.badge + '」' : '没有命中');
      add('徽标只挂在 user 消息上（assistant 一条都没有），title 说明是定时任务触发的',
        !!first && first.user === true && first.assistants === 0
          && first.badgeTitle === '由定时任务「早报」触发，不是人打的',
        first ? 'user=' + first.user + ' · assistant 徽标 ' + first.assistants + ' 个 · title=「' + first.badgeTitle + '」' : '没有命中');

      const again = await anchorShot(anchorUrl);
      add('再打开一次同一个 id 仍然能定位（不靠页面内「只做一次」的状态）',
        !!again && again.id === 'msg_demo_schedule_digest' && again.top >= 0 && again.top < again.inner,
        again ? 'id=' + again.id + ' · top=' + again.top + ' / inner=' + again.inner : '第二次打开没定位');

      // ≤720px：徽标是单行省略（max-width: 9em），头部行与整页都不许被它撑破。
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 1, mobile: true });
      const narrow = await anchorShot(anchorUrl);
      add('≤720px（390 宽）下徽标仍单行且不撑破头部行 / 整页',
        !!narrow && narrow.badge.startsWith('定时任务 · ') && narrow.badgeRight <= narrow.rowRight + 1
          && narrow.overflow <= 2 && narrow.top >= 0 && narrow.top < narrow.inner,
        narrow ? 'inner=' + narrow.inner + ' · 徽标右缘=' + narrow.badgeRight + ' / 行右缘=' + narrow.rowRight
          + ' · 横向溢出=' + narrow.overflow : '窄屏没定位');
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 1000, deviceScaleFactor: 1, mobile: false });

      const missing = await missingShot();
      add('message=msg_not_exist：页面照常渲染、不打 anchor、地址栏一个字都不改',
        !!missing && missing.messages >= 2 && missing.anchor === false && missing.flashes === 0
          && /session=research/.test(missing.search) && /message=msg_not_exist/.test(missing.search),
        missing ? '消息 ' + missing.messages + ' 条 · anchor=' + missing.anchor + ' · search=' + missing.search : '读不到页面');

      // 截图留在「定位命中」的那一屏上：最后再跳一次，别把 is-not-found 的状态拍进去。
      const final = await anchorShot(anchorUrl);
      add('最后再定位一次（截图停在高亮的那条消息上）',
        !!final && final.id === 'msg_demo_schedule_digest', final ? 'top=' + final.top + ' · h=' + final.height : '没定位');
      return checks;
    },
  },
];

// ---------- 主流程 ----------
async function main() {
  const args = parseArgs(process.argv.slice(2));
  mkdirSync(args.out, { recursive: true });
  // 升级页的夹具：市场仓库复制一份、hello 版本抬一个 minor（e2e-market-upgrade）。
  const upgradeFixture = buildUpgradeRepo(args.marketRepo);
  if (upgradeFixture.repo) say(`升级用市场仓库：${upgradeFixture.repo}（hello → ${upgradeFixture.version}）`);

  const chrome = findChrome(args.chrome);
  if (!chrome) {
    console.error('找不到 Chromium：设置 CHROME_BIN，或安装 chromium / google-chrome。');
    process.exit(2);
  }
  say(`浏览器：${chrome}`);

  let providerName = 'Lumen Mock';
  try {
    const response = await fetch(`${args.base}/api/providers`);
    const providers = await response.json();
    const picked = providers.find(provider => provider.id !== 'prov_mock')
      ?? providers.find(provider => provider.id === 'prov_mock')
      ?? providers[0];
    if (picked?.name) providerName = picked.name;
  } catch (error) {
    console.error(`读取 ${args.base}/api/providers 失败：${error.message}`);
    process.exit(2);
  }

  const browser = await launchChrome(chrome);
  // 浏览器级连接只为收集下载事件；下载行为设成 deny，跑完不留任何下载目录。
  const browserEvents = await attachBrowserEvents(browser.endpoint);
  const logLines = [`# Lumen e2e-web 运行时日志 ${new Date().toISOString()}`, `base=${args.base} chrome=${chrome}`, ''];
  let pass = 0;
  let fail = 0;
  let stopped = false;
  const stop = async () => { if (stopped) return; stopped = true; await browser.close(); };
  process.on('SIGINT', () => { stop().finally(() => process.exit(130)); });
  process.on('SIGTERM', () => { stop().finally(() => process.exit(143)); });

  try {
    // 轨迹页得钉在一个「真有阶段行」的会话上：默认落在第一个会话上，而播种那轮回合在别的会话里。
    // 挑法见 pickTraceSession（读 API 事实，--trace-session 可覆盖）。
    const traceSession = await pickTraceSession(args.base, args.traceSession);
    say(`轨迹页会话：${traceSession || '（没挑到，按默认会话打开）'}`);
    for (const page of pageChecks(providerName, args.marketRepo, upgradeFixture,
      { trusted: args.trustedKey, foreign: args.foreignKey, base: args.base, cmdSession: args.cmdSession,
        marketUrl: args.marketUrl, pagePlugin: args.pagePlugin, warnPlugin: args.warnPlugin, traceSession })
      // `--only KEY[,KEY]` 只跑点名的页组：改前端时没必要把整趟 40 多个页组跑一遍。
      .filter(page => !args.only || args.only.split(',').map(key => key.trim()).includes(page.key))) {
      const errors = [];
      const seen = new Set();
      // 页面组可以用 `allowErrors: ['正则', …]` 声明「这条错误是断言的一部分」：
      // 当前案：skills-drafts 故意点一次「采纳」触发 409，浏览器会把这次响应记成
      // `log[network]: … 409 (Conflict)`，不白名单它就等于把有意的探测判成事故。
      const allowed = (page.allowErrors ?? []).map(pattern => new RegExp(pattern));
      const record = line => {
        if (allowed.some(pattern => pattern.test(line))) return;
        if (!seen.has(line)) { seen.add(line); errors.push(line); }
      };
      // 页面组可以先播种（当前案：审计页收件箱要一条真的待确认页面动作）。
      // 播种放在导航前：收件箱首次加载就能看见它，不用等 15 秒轮询。
      let seed;
      if (typeof page.before === 'function') {
        try {
          seed = await page.before({ base: args.base });
        } catch (error) {
          seed = { ok: false, detail: `播种失败：${error.message}` };
        }
      }
      // 页面组可以让 path 依赖播种结果（当前案：`chat-preset-preview` 先 POST /api/sessions 建一条干净会话，
      // 再把它钉进 `?session=`，因为 chat-presets 已经把 presetId 写进共享会话、且没有清它的接口）。
      const target = page.url ?? (typeof page.path === 'function' ? page.path(seed) : page.path);
      say(`${target} · ${page.title}`);
      const { cdp, targetId } = await openPage(browser.port, `${args.base}${target}`);
      try {
        cdp.on('Runtime.exceptionThrown', params => {
          const details = params.exceptionDetails ?? {};
          record(`exception: ${details.exception?.description ?? details.text ?? '未知异常'}`);
        });
        cdp.on('Log.entryAdded', params => {
          // 带上 URL：`log[network]` 只给一句「Failed to load resource: 404」，不说清是哪一个
          // 请求——排查时要靠猜（这条文案本身就是 0.86.0 那组 404 断言写不下去的原因）。
          const where = params.entry?.url ? ` （${params.entry.url}）` : '';
          if (params.entry?.level === 'error') record(`log[${params.entry.source}]: ${params.entry.text}${where}`);
        });
        cdp.on('Runtime.consoleAPICalled', params => {
          if (params.type !== 'error') return;
          const text = (params.args ?? []).map(arg => arg.value ?? arg.description ?? arg.unserializableValue ?? '').join(' ');
          record(`console.error: ${text}`);
        });
        await cdp.send('Runtime.enable');
        await cdp.send('Page.enable');
        await cdp.send('Log.enable');
        // 每页可以自定义视口（窄屏用例用它把宽度压到 390）；默认仍是 1440×1000。
        const viewport = page.viewport ?? { width: 1440, height: 1000, mobile: false };
        await cdp.send('Emulation.setDeviceMetricsOverride', {
          width: viewport.width,
          height: viewport.height,
          deviceScaleFactor: 1,
          mobile: !!viewport.mobile,
        });
        await cdp.send('Page.navigate', { url: `${args.base}${target}` });

        const ready = await waitForDom(cdp);
        if (!ready) record('页面 15 秒内没有进入可断言状态（readyState / 主容器）');

        const snapshot = await pollChecks(cdp, page.expression, page.timeout ?? 15000);
        const checks = [...(snapshot.checks ?? [])];
        if (!ready) checks.push({ name: '页面就绪', pass: false, detail: '超时' });

        // CDP 事件类断言（下载、文件选择器）只能在页面外观察：DOM 断言稳定后再做交互。
        if (typeof page.after === 'function') {
          try {
            const extra = await page.after({
              cdp,
              downloads: browserEvents.downloads,
              behaviorError: browserEvents.behaviorError,
              seed,
            });
            for (const check of extra) checks.push(check);
          } catch (error) {
            checks.push({ name: `${page.title} 交互断言`, pass: false, detail: error.message });
          }
        }

        let shot = '';
        try {
          const capture = await cdp.send('Page.captureScreenshot', { format: 'png' });
          const file = join(args.out, `${page.key}.png`);
          writeFileSync(file, Buffer.from(capture.data, 'base64'));
          shot = file;
        } catch (error) {
          checks.push({ name: '截图', pass: false, detail: error.message });
        }

        for (const check of checks) {
          if (check.pass) { pass += 1; ok(check.name + (check.detail ? `（${check.detail}）` : '')); }
          else { fail += 1; bad(`${check.name}${check.detail ? `（${check.detail}）` : ''}`); }
        }
        if (errors.length === 0) { pass += 1; ok('无 console / 异常错误'); }
        else {
          fail += 1;
          bad(`控制台或异常发出 ${errors.length} 条错误`);
          for (const line of errors) console.log(`      ${c.red}·${c.reset} ${line}`);
        }
        logLines.push(`## ${page.path}`, `screenshot=${shot || '（无）'}`,
          ...checks.map(check => `${check.pass ? 'PASS' : 'FAIL'} ${check.name}${check.detail ? ` | ${check.detail}` : ''}`),
          ...errors.map(line => `ERROR ${line}`), '');
      } finally {
        cdp.close();
        try { await fetch(`http://127.0.0.1:${browser.port}/json/close/${targetId}`); } catch { /* 标签页已关 */ }
      }
    }
  } finally {
    browserEvents.close();
    await stop();
  }

  writeFileSync(join(args.out, 'runtime.log'),
    [...logLines, `通过 ${pass} 项，失败 ${fail} 项`, `截图目录：${args.out}`, ''].join('\n'));
  console.log(`\n${c.bold}通过 ${pass} 项，失败 ${fail} 项${c.reset}（截图：${args.out}，日志：${join(args.out, 'runtime.log')}）`);
  process.exit(fail === 0 ? 0 : 1);
}

await main();