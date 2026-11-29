#!/usr/bin/env node
/**
 * Lumen 真实浏览器端到端：用 CDP 驱动 headless Chromium，逐页做 DOM 断言并截图。
 *
 * 用法：
 *   node scripts/e2e-web.mjs --base http://127.0.0.1:7811 --out /tmp/lumen-e2e
 *   CHROME_BIN=/usr/bin/chromium node scripts/e2e-web.mjs
 *
 * 零第三方依赖：Node 24 自带 fetch 与 WebSocket。
 * 退出码非 0 表示有断言失败；失败时 console / exception 记在 <out>/runtime.log。
 */
import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { join } from 'node:path';

const c = { cyan: '\u001b[36m', green: '\u001b[32m', red: '\u001b[31m', bold: '\u001b[1m', reset: '\u001b[0m' };
const say = text => console.log(`${c.cyan}▸ ${text}${c.reset}`);
const ok = text => console.log(`  ${c.green}✓${c.reset} ${text}`);
const bad = text => console.log(`  ${c.red}✗${c.reset} ${text}`);
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

// ---------- 参数 ----------
function parseArgs(argv) {
  const args = { base: 'http://127.0.0.1:7811', out: '/tmp/lumen-e2e', chrome: '', marketRepo: '' };
  for (let index = 0; index < argv.length; index += 1) {
    const key = argv[index];
    const value = argv[index + 1];
    if (key === '--base' && value) { args.base = value.replace(/\/$/, ''); index += 1; }
    else if (key === '--out' && value) { args.out = value; index += 1; }
    else if (key === '--chrome' && value) { args.chrome = value; index += 1; }
    else if (key === '--market-repo' && value) { args.marketRepo = value; index += 1; }
    else if (key === '--help' || key === '-h') {
      console.log('用法: node scripts/e2e-web.mjs [--base URL] [--out DIR] [--chrome PATH] [--market-repo DIR]');
      process.exit(0);
    }
  }
  return args;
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

async function evaluate(cdp, expression) {
  const result = await cdp.send('Runtime.evaluate', {
    expression, awaitPromise: true, returnByValue: true, userGesture: true,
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
async function pollChecks(cdp, expression, timeout = 15000) {
  const deadline = Date.now() + timeout;
  let snapshot = { checks: [] };
  while (true) {
    const value = await evaluate(cdp, expression);
    if (value && Array.isArray(value.checks)) {
      snapshot = value;
      if (value.checks.length > 0 && value.checks.every(check => check.pass)) return snapshot;
    }
    if (Date.now() >= deadline) return snapshot;
    await sleep(250);
  }
}

// ---------- 十二个页面的断言 ----------
// 每个表达式都在页面里执行，返回 { checks: [{ name, pass, detail }] }。
const pageChecks = (providerName, marketRepo = '') => [
  {
    key: 'skills',
    path: '/skills',
    title: '技能页',
    expression: `(() => {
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
      return { checks };
    })()`,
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
      const config = [...document.querySelectorAll('details')].find(node => (node.textContent || '').includes('插件配置'));
      // 原生 <details> 只有点 summary 才会展开，点容器本身什么都不发生。
      if (config && !config.open) config.querySelector('summary')?.click();
      const fields = document.querySelectorAll('.plugin-config-field');
      add('插件配置表单渲染 ≥ 3 项', fields.length >= 3, \`\${fields.length} 项\`);
      const secret = [...document.querySelectorAll('.plugin-config-field input[type=password]')];
      add('密钥字段用 password 且不回显', secret.length === 1 && secret[0].value === '',
        \`\${secret.length} 个 password\`);
      const pageButton = [...document.querySelectorAll('button')].find(node => (node.textContent || '').includes('示例页面'));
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
  },
  {
    key: 'settings-market',
    path: '/settings',
    // 仓库路径走 URL query 传给页面（settings?marketRepo=…），表达式里从 location.search 取；
    // 面板本身把地址存 localStorage，所以这里用原生 setter + input 事件写进受控输入框，
    // 等价于人手敲进去，之后「读取索引」才会用上这个值。
    url: `/settings?marketRepo=${encodeURIComponent(marketRepo)}`,
    title: '设置页 · 插件市场',
    expression: `(() => {
      const repo = (new URLSearchParams(location.search).get('marketRepo') || '').trim();
      const text = () => document.body.innerText.replace(/\\s+/g, ' ');
      const checks = [];
      const add = (name, pass, detail) => checks.push({ name, pass: !!pass, detail: detail ?? '' });
      const tab = [...document.querySelectorAll('[role=tab]')].find(node => (node.textContent || '').trim() === '插件');
      add('设置页有「插件」选项卡', !!tab);
      if (tab && !tab.classList.contains('selected')) tab.click();
      const panel = document.querySelector('.plugin-market');
      add('插件市场面板渲染（含「插件市场」字样）', !!panel && text().includes('插件市场'),
        panel ? '' : '没有 .plugin-market');
      const input = panel && panel.querySelector('input[aria-label="插件仓库地址"]');
      if (input && repo && !window.__e2eMarketFilled) {
        const setValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
        setValue.call(input, repo);
        input.dispatchEvent(new Event('input', { bubbles: true }));
        window.__e2eMarketFilled = true;
      }
      add('仓库地址输入框写入了执行器传入的路径', !!input && input.value === repo,
        input ? (input.value || '（空）') : '没有找到输入框');
      const items = [...document.querySelectorAll('.plugin-market-list li')];
      const loadButton = panel && [...panel.querySelectorAll('button')].find(node => (node.textContent || '').includes('读取索引'));
      // 受控输入的 state 要等上一轮输入事件落地，所以「填地址」与「点读取索引」拆成两次轮询。
      if (window.__e2eMarketFilled && !items.length && loadButton && !loadButton.disabled) loadButton.click();
      const names = items.map(node => (node.querySelector('strong')?.textContent || '').trim());
      add('「读取索引」后列出两条市场条目', items.length === 2, names.join(' / ') || '没有条目');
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
      if (buttonOf(hello) && buttonOf(hello).disabled === false
        && (buttonOf(hello).textContent || '').trim() === '安装' && !window.__e2eMarketInstallClicked) {
        window.__e2eMarketInstallClicked = true;
        buttonOf(hello).click();
      }
      const notice = panel && panel.querySelector('[role=status]');
      const installed = (!!notice && (notice.textContent || '').includes('已安装'))
        || (!!buttonOf(hello) && (buttonOf(hello).textContent || '').includes('重新安装'));
      add('安装 hello 后出现成功提示或按钮变「重新安装」', installed,
        notice ? (notice.textContent || '').trim()
          : (buttonOf(hello) ? (buttonOf(hello).textContent || '').trim() : '没有反馈'));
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
];

// ---------- 主流程 ----------
async function main() {
  const args = parseArgs(process.argv.slice(2));
  mkdirSync(args.out, { recursive: true });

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
  const logLines = [`# Lumen e2e-web 运行时日志 ${new Date().toISOString()}`, `base=${args.base} chrome=${chrome}`, ''];
  let pass = 0;
  let fail = 0;
  let stopped = false;
  const stop = async () => { if (stopped) return; stopped = true; await browser.close(); };
  process.on('SIGINT', () => { stop().finally(() => process.exit(130)); });
  process.on('SIGTERM', () => { stop().finally(() => process.exit(143)); });

  try {
    for (const page of pageChecks(providerName, args.marketRepo)) {
      const target = page.url ?? page.path;
      say(`${target} · ${page.title}`);
      const errors = [];
      const seen = new Set();
      const record = line => { if (!seen.has(line)) { seen.add(line); errors.push(line); } };
      const { cdp, targetId } = await openPage(browser.port, `${args.base}${target}`);
      try {
        cdp.on('Runtime.exceptionThrown', params => {
          const details = params.exceptionDetails ?? {};
          record(`exception: ${details.exception?.description ?? details.text ?? '未知异常'}`);
        });
        cdp.on('Log.entryAdded', params => {
          if (params.entry?.level === 'error') record(`log[${params.entry.source}]: ${params.entry.text}`);
        });
        cdp.on('Runtime.consoleAPICalled', params => {
          if (params.type !== 'error') return;
          const text = (params.args ?? []).map(arg => arg.value ?? arg.description ?? arg.unserializableValue ?? '').join(' ');
          record(`console.error: ${text}`);
        });
        await cdp.send('Runtime.enable');
        await cdp.send('Page.enable');
        await cdp.send('Log.enable');
        await cdp.send('Emulation.setDeviceMetricsOverride', {
          width: 1440, height: 1000, deviceScaleFactor: 1, mobile: false,
        });
        await cdp.send('Page.navigate', { url: `${args.base}${target}` });

        const ready = await waitForDom(cdp);
        if (!ready) record('页面 15 秒内没有进入可断言状态（readyState / 主容器）');

        const snapshot = await pollChecks(cdp, page.expression);
        const checks = [...(snapshot.checks ?? [])];
        if (!ready) checks.push({ name: '页面就绪', pass: false, detail: '超时' });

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
    await stop();
  }

  writeFileSync(join(args.out, 'runtime.log'),
    [...logLines, `通过 ${pass} 项，失败 ${fail} 项`, `截图目录：${args.out}`, ''].join('\n'));
  console.log(`\n${c.bold}通过 ${pass} 项，失败 ${fail} 项${c.reset}（截图：${args.out}，日志：${join(args.out, 'runtime.log')}）`);
  process.exit(fail === 0 ? 0 : 1);
}

await main();