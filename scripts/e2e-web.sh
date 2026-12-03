#!/usr/bin/env bash
# Lumen 真实浏览器端到端：临时实例 + 种子数据 + headless Chromium 走三十六个页面做 DOM 断言。
#
# 用法：
#   bash scripts/e2e-web.sh
#   BIN=target/release/lumen PORT=7811 OUT=/tmp/lumen-e2e bash scripts/e2e-web.sh
#   CHROME_BIN=/usr/bin/chromium bash scripts/e2e-web.sh
#
# 默认不联网：只用内置的 mock 提供商。退出码透传 scripts/e2e-web.mjs。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="${BIN:-$ROOT/target/debug/lumen}"
PORT="${PORT:-7811}"
DATA_DIR="${DATA_DIR:-$(mktemp -d /tmp/lumen-e2e-XXXXXX)}"
OUT="${OUT:-/tmp/lumen-e2e}"
BASE_URL="http://127.0.0.1:$PORT"
BASE="$BASE_URL/api"

PASS=0
FAIL=0
say() { printf '\033[36m▸ %s\033[0m\n' "$*"; }
ok() { PASS=$((PASS + 1)); printf '  \033[32m✓\033[0m %s\n' "$*"; }
bad() { FAIL=$((FAIL + 1)); printf '  \033[31m✗\033[0m %s\n' "$*"; }
die() { printf '\033[31m✗ %s\033[0m\n' "$*" >&2; exit 1; }

[[ -x "$BIN" ]] || die "找不到可执行文件：$BIN（先 cargo build -p lumen-server）"
command -v node >/dev/null 2>&1 || die "找不到 node（e2e-web.mjs 需要 Node 24+）"

json() { python3 -c 'import json,sys;d=json.load(sys.stdin);print(eval(sys.argv[1],{"d":d}))' "$1"; }

mkdir -p "$OUT"
export LUMEN_DATA_DIR="$DATA_DIR" LUMEN_PORT="$PORT" LUMEN_HOST=127.0.0.1
"$BIN" >"$DATA_DIR/server.log" 2>&1 &
PID=$!
# 浏览器那一段由 node 起 Chromium（detached 进程组，临时 profile 目录名带自己的 pid）。
# 收尾只认本次的 pid：node、它的 Chromium 进程组、以及上面这个临时 lumen；
# 绝不按名字去杀常驻实例（例如 7787 上的 release lumen）。
NODE_PID=''
cleanup() {
  local status=$?
  trap - EXIT
  if [[ -n "$NODE_PID" ]]; then
    kill "$NODE_PID" 2>/dev/null || true
    wait "$NODE_PID" 2>/dev/null || true
    pkill -f "lumen-e2e-chrome-${NODE_PID}-" 2>/dev/null || true
  fi
  kill "$PID" 2>/dev/null || true
  wait "$PID" 2>/dev/null || true
  if [[ -n "${MARKET_HTTP_PID:-}" ]]; then
    kill "$MARKET_HTTP_PID" 2>/dev/null || true
    wait "$MARKET_HTTP_PID" 2>/dev/null || true
  fi
  exit "$status"
}
trap cleanup EXIT

# 本机没有外网：Chromium 的库与字体配置都在 /tmp 下，存在才加。
if [[ -z "${FONTCONFIG_FILE:-}" && -f /tmp/fc-lumen.conf ]]; then export FONTCONFIG_FILE=/tmp/fc-lumen.conf; fi
# Chromium 的库目录换过几次（/tmp 下的解包目录会被清掉），这里按候选顺序找：
# 显式 `LUMEN_CHROME_LIBS` → /tmp 旧解包 → safefusion-rs 的缓存目录。
LIB_DIR=""
for candidate in \
  "${LUMEN_CHROME_LIBS:-}" \
  /tmp/lumen-browser.JMKYfy/lib/usr/lib/x86_64-linux-gnu \
  /home/baifeng/dsh/rust/safefusion-rs/web/node_modules/.cache/embedding-visual/chrome-libs/usr/lib/x86_64-linux-gnu; do
  if [[ -n "$candidate" && -d "$candidate" ]]; then LIB_DIR="$candidate"; break; fi
done
if [[ -n "$LIB_DIR" ]]; then
  # nss 子目录只在部分解包布局里有；拼一条不存在的路径会让 ld.so 只是跳过它，无害。
  export LD_LIBRARY_PATH="$LIB_DIR:$LIB_DIR/nss:${LD_LIBRARY_PATH:-}"
  echo "Chromium 库目录：$LIB_DIR"
else
  echo "没找到 Chromium 库目录（可用 LUMEN_CHROME_LIBS 指定）" >&2
fi

say "等待 $BASE 就绪（数据目录 $DATA_DIR）"
for _ in $(seq 1 100); do
  curl -fsS "$BASE/health" >/dev/null 2>&1 && break
  sleep 0.2
done
curl -fsS "$BASE/health" >/dev/null || { echo "服务没起来，日志：" >&2; tail -40 "$DATA_DIR/server.log" >&2; exit 1; }

# ---------- 播种 ----------
say "播种：提供商 / 技能 / 会话 / 人设 / Prompt 模板"
PROVIDERS=$(curl -fsS "$BASE/providers")
printf '%s' "$PROVIDERS" | grep -q '"id":"prov_mock"' && ok "内置 mock 提供商存在" || die "没有 prov_mock，无法离线播种"

SKILL_BODY=$(python3 - <<'PY'
import json
print(json.dumps({
    "description": "E2E 演示技能",
    "body": "## E2E 步骤\n1. 打开页面。\n2. 断言正文与类名。",
    "allowedTools": "fs_read",
}, ensure_ascii=False))
PY
)
curl -fsS -X PUT "$BASE/skills/e2e-demo" -H 'content-type: application/json' --data-binary "$SKILL_BODY" >"$DATA_DIR/skill.json"
grep -q '"name":"e2e-demo"' "$DATA_DIR/skill.json" && ok "写入技能 e2e-demo" || die "写入技能失败"

SID=$(curl -fsS -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"e2e","providerId":"prov_mock"}' | json 'd["id"]')
[[ "$SID" == s_* ]] && ok "创建会话 $SID" || die "创建会话失败：$SID"
curl -fsS -N -X POST "$BASE/sessions/$SID/messages" -H 'content-type: application/json' \
  -d '{"text":"ping","providerId":"prov_mock"}' | tail -2 >"$DATA_DIR/turn.sse"
grep -q 'turnFinished' "$DATA_DIR/turn.sse" && ok "mock 回合收尾" || die "回合没有收尾，见 $DATA_DIR/turn.sse"

curl -fsS "$BASE/traces?limit=5" | json 'len(d["items"]) >= 1' | grep -q True \
  && ok "GET /traces 有记录" || die "trace 没有落库"
curl -fsS "$BASE/stats?days=7" | json '"lifetime" in d' | grep -q True \
  && ok "GET /stats 有 lifetime" || die "stats 缺少 lifetime"

# 设置页的人设 / Prompt 模板面板：各播种一条，断言列表与详情不是空态。
PERSONA_BODY=$(python3 - <<'PY'
import json
print(json.dumps({
    "name": "E2E 人设",
    "description": "端到端播种的人设",
    "systemPrompt": "你是 E2E 助手：先给结论，再补细节。",
    "temperature": 0.5,
}, ensure_ascii=False))
PY
)
curl -fsS -X POST "$BASE/personas" -H 'content-type: application/json' --data-binary "$PERSONA_BODY" >"$DATA_DIR/persona.json"
grep -q '"name":"E2E 人设"' "$DATA_DIR/persona.json" \
  && ok "写入人设 E2E 人设" || die "写入人设失败：$(cat "$DATA_DIR/persona.json")"
curl -fsS "$BASE/personas" | json '"E2E 人设" in [p["name"] for p in d]' | grep -q True \
  && ok "GET /personas 可见 E2E 人设" || die "人设没有落库"

TEMPLATE_BODY=$(python3 - <<'PY'
import json
print(json.dumps({
    "name": "e2e-prompt",
    "content": "你是 E2E 助手，回答保持简短，先给结论再补细节。",
}, ensure_ascii=False))
PY
)
curl -fsS -X POST "$BASE/prompt-templates" -H 'content-type: application/json' --data-binary "$TEMPLATE_BODY" >"$DATA_DIR/template.json"
grep -q '"name":"e2e-prompt"' "$DATA_DIR/template.json" \
  && ok "写入 Prompt 模板 e2e-prompt（v1）" || die "写入模板失败：$(cat "$DATA_DIR/template.json")"
curl -fsS "$BASE/prompt-templates" | json '"e2e-prompt" in [v["name"] for v in d["versions"]]' | grep -q True \
  && ok "GET /prompt-templates 可见 e2e-prompt" || die "模板没有落库"

# 带配置与页面的插件：设置页的「插件配置」表单与「示例页面」iframe 都靠它
PLUGIN_DIR="$DATA_DIR/plugins/e2edemo"
mkdir -p "$PLUGIN_DIR"
cp "$ROOT/plugins/hello/hello.wasm" "$PLUGIN_DIR/hello.wasm"
cat > "$PLUGIN_DIR/plugin.toml" <<'TOML'
id = "e2edemo"
name = "E2E Demo"
version = "0.1.0"
description = "E2E 播种的插件：配置表单 + 自带页面"
wasm = "hello.wasm"
permissions = ["kv", "log"]

[[tools]]
name = "e2edemo_ping"
description = "回显"
op = "log"

# 钩子：工具调用前的拦截点。设置页「插件详情 → 钩子」的两条断言靠它，
# 徽标文案是「工具调用前」，容器类名是 .plugin-hooks。
[[hooks]]
name = "tool.before"

[[config]]
key = "mode"
type = "select"
options = ["fast", "thorough"]
default = "fast"
label = "运行模式"

[[config]]
key = "api_key"
type = "string"
secret = true
default = ""

[[config]]
key = "retries"
type = "number"
default = 3

[[pages]]
name = "overview"
title = "示例页面"
entry = "page.html"
TOML
# 页面跑在 sandbox="allow-scripts" 的不透明源里（宿主 CSP：default-src 'none' + 内联 style/script），
# 所以只能内联样式与脚本、不能引外部资源；数据一律 postMessage 向宿主索取，再写成可断言的 DOM：
#   · #e2e-sessions li[data-id] —— 会话标题与条数（sessions 键）
#   · #e2e-stats[data-requests][data-cache-hit] —— 「请求 N 次 · 命中率 P%」（stats 键）
#   · #e2e-probe[data-probe-*] —— 安全边界探针：白名单外的 key 被拒、config 只回结构、self 对照成功
#   · #e2e-error —— 只在请求失败时出现，e2e 断言它必须不存在
cat > "$PLUGIN_DIR/page.html" <<'HTML'
<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<title>E2E Demo 页面</title>
<style>
  :root { color-scheme: dark; }
  body { margin: 0; padding: 16px 18px; font: 14px/1.65 system-ui, sans-serif; background: #11151b; color: #e6edf3; }
  h3 { margin: 0 0 4px; font-size: 15px; }
  h4 { margin: 14px 0 4px; font-size: 12px; color: #8b97a8; letter-spacing: .08em; text-transform: uppercase; }
  .muted { color: #7d8899; font-size: 12px; }
  ul { margin: 0; padding-left: 20px; }
  li { color: #b9c4d4; }
  li b { color: #e6edf3; font-weight: 500; }
  #e2e-stats { margin: 0; font-variant-numeric: tabular-nums; }
  #e2e-probe { margin: 0; color: #7d8899; font-size: 11px; word-break: break-all; }
  #e2e-error { margin: 10px 0 0; color: #ff7b72; }
</style>
</head>
<body>
  <h3 id="title">E2E Demo 页面</h3>
  <p id="self" class="muted">等待宿主…</p>

  <h4>会话（只读元数据）</h4>
  <ul id="e2e-sessions"></ul>

  <h4>累计用量</h4>
  <p id="e2e-stats">等待宿主…</p>

  <h4>安全边界探针</h4>
  <p id="e2e-probe">等待探针…</p>

<script>
  let seq = 0;
  const pending = new Map();
  // 探针要拿到**整个回包**（ok / error / data），而 ask() 只把成功后的 data 交给调用方；
  // 所以探针走独立等待表，超时也由自己记成 'timeout' 而不是抛异常。
  const probeWaiters = new Map();

  // 失败痕迹单独建节点：成功路径下 DOM 里不存在 #e2e-error，断言才能靠「不存在」判通。
  const ensureError = message => {
    let node = document.getElementById('e2e-error');
    if (!node) {
      node = document.createElement('p');
      node.id = 'e2e-error';
      document.body.append(node);
    }
    node.textContent = message;
  };

  const ask = key => new Promise((resolve, reject) => {
    const requestId = (++seq).toString(36);
    pending.set(requestId, { resolve, reject });
    parent.postMessage({ type: 'lumen:request', requestId, key }, '*');
    setTimeout(() => {
      if (!pending.delete(requestId)) return;
      reject(new Error('宿主没有响应 ' + key));
    }, 5000);
  });

  // 探针专用：拿到完整回包（不 ok 也解析），5 秒没有回应就记 timeout。
  const request = key => new Promise(resolve => {
    const requestId = 'probe-' + (++seq).toString(36);
    const timer = setTimeout(() => {
      if (probeWaiters.delete(requestId)) resolve({ timeout: true });
    }, 5000);
    probeWaiters.set(requestId, envelope => { clearTimeout(timer); resolve(envelope); });
    parent.postMessage({ type: 'lumen:request', requestId, key }, '*');
  });

  addEventListener('message', event => {
    const data = event.data;
    if (!data) return;
    if (data.type === 'lumen:init') {
      document.getElementById('title').textContent =
        'E2E Demo 页面 · ' + data.plugin.id + ' v' + data.plugin.version;
      return;
    }
    if (data.type !== 'lumen:data') return;
    const waiter = probeWaiters.get(data.requestId);
    if (waiter) { probeWaiters.delete(data.requestId); waiter(data); return; }
    const slot = pending.get(data.requestId);
    if (!slot) return;
    pending.delete(data.requestId);
    if (data.ok) slot.resolve(data.data);
    else slot.reject(new Error(String(data.error ?? data.data ?? '读取失败')));
  });

  const loadSelf = async () => {
    try {
      const self = await ask('self');
      document.getElementById('self').textContent =
        '插件 ' + self.id + ' · ' + self.name + ' · v' + self.version;
    } catch (cause) { ensureError(cause.message); }
  };

  const loadSessions = async () => {
    try {
      const sessions = await ask('sessions');
      const list = document.getElementById('e2e-sessions');
      list.replaceChildren(...sessions.map(session => {
        const item = document.createElement('li');
        item.dataset.id = session.id;
        item.dataset.pinned = session.pinned ? '1' : '0';
        const title = document.createElement('b');
        title.textContent = session.title || '（无标题）';
        item.append(title, ' · ' + session.messageCount + ' 条消息');
        return item;
      }));
      if (!sessions.length) {
        const empty = document.createElement('li');
        empty.className = 'muted';
        empty.textContent = '还没有会话';
        list.append(empty);
      }
    } catch (cause) { ensureError(cause.message); }
  };

  const loadStats = async () => {
    try {
      const stats = await ask('stats');
      const host = document.getElementById('e2e-stats');
      const rate = Number(stats.cacheHitRate) || 0;
      host.dataset.requests = String(stats.requests ?? 0);
      host.dataset.cacheHit = String(rate);
      host.textContent = '请求 ' + (stats.requests ?? 0) + ' 次 · 命中率 ' + (rate * 100).toFixed(1) + '%';
    } catch (cause) { ensureError(cause.message); }
  };

  // —— 安全边界探针：宿主对白名单外 key 必须明着拒（ok:false），对 config 只回结构、绝不明文。
  //    结果写成 data-probe-* 属性 + 一行 JSON，e2e 在子帧隔离世界里读。
  const PLANTED_SECRET = 'sk-e2e-secret';
  const runProbe = async () => {
    const node = document.getElementById('e2e-probe');
    const result = {
      unsupportedOk: '',
      unsupportedError: '',
      configOk: '',
      configHasSecret: '',
      configHasValueFlag: '',
      selfOk: '',
    };

    // ① 白名单外的 key：必须拿到 ok:false 与「不支持的 key」文案；没有回应也如实记 timeout。
    const unsupported = await request('secrets');
    if (unsupported.timeout) result.unsupportedOk = 'timeout';
    else {
      result.unsupportedOk = String(unsupported.ok === true);
      result.unsupportedError = String(unsupported.error ?? unsupported.data ?? '');
    }

    // ② 合法 config：只回 { key, kind, label, hasValue }；页面自己扫整个回包有没有密钥字面量。
    const config = await request('config');
    if (config.timeout) result.configOk = 'timeout';
    else {
      result.configOk = String(config.ok === true);
      const fields = Array.isArray(config.data) ? config.data : [];
      const item = fields.find(field => field && field.key === 'api_key');
      result.configHasValueFlag = String(!!item && typeof item.hasValue === 'boolean');
      const carriesSecret = value => value === PLANTED_SECRET
        || (Array.isArray(value) && value.some(carriesSecret))
        || (value && typeof value === 'object' && Object.values(value).some(carriesSecret));
      result.configHasSecret =
        String(carriesSecret(config.data) || JSON.stringify(config).includes(PLANTED_SECRET));
    }

    // ③ 合法对照：self 必须成功，证明桥本身是活的、上面的拒绝不是「整体失灵」。
    const self = await request('self');
    result.selfOk = self.timeout ? 'timeout' : String(self.ok === true);

    node.dataset.probeUnsupportedOk = result.unsupportedOk;
    node.dataset.probeUnsupportedError = result.unsupportedError;
    node.dataset.probeConfigOk = result.configOk;
    node.dataset.probeConfigHasSecret = result.configHasSecret;
    node.dataset.probeConfigHasValueFlag = result.configHasValueFlag;
    node.dataset.probeSelfOk = result.selfOk;
    node.dataset.probeDone = 'true';
    node.textContent = JSON.stringify({
      'probe-unsupported-ok': result.unsupportedOk,
      'probe-unsupported-error': result.unsupportedError,
      'probe-config-ok': result.configOk,
      'probe-config-has-secret': result.configHasSecret,
      'probe-config-has-value-flag': result.configHasValueFlag,
      'probe-self-ok': result.selfOk,
    });
  };

  loadSelf();
  loadSessions();
  loadStats();
  runProbe();
</script>
</body>
</html>
HTML

# /plugins 独立插件页的夹具：本机多装两个插件，浏览器组跑完（after）就把 hello 卸载，
# 免得设置页「首张卡」「示例页面」的全局查找与市场组的安装态被它抢走。
#   · hello —— 原样播种官方示例插件：permissions kv+log、工具 hello_greet、页面 overview。
#     插件页的左栏选中、工具小节、权限审计（写日志 / 可写本地键值 / 无网络徽标）都断言它。
HELLO_DIR="$DATA_DIR/plugins/hello"
mkdir -p "$HELLO_DIR"
cp "$ROOT/plugins/hello/plugin.toml" "$ROOT/plugins/hello/hello.wasm" "$ROOT/plugins/hello/page.html" "$HELLO_DIR/"
#   · pagedemo —— hello 的重命名副本，专供「页面动作桥」断言：清单里带 [[pages]] actions = ["hello_greet"]。
#     工具名保持 hello_greet 不是偷懒：page.html 里硬编码了它（宿主报回来的 actions 不含它就把按钮禁掉），
#     hello.wasm 的 lumen_invoke 也按 op == "hello_greet" 分发，改名两边都得跟着改。
PAGEDEMO_DIR="$DATA_DIR/plugins/pagedemo"
mkdir -p "$PAGEDEMO_DIR"
cp "$ROOT/plugins/hello/plugin.toml" "$ROOT/plugins/hello/hello.wasm" "$ROOT/plugins/hello/page.html" "$PAGEDEMO_DIR/"
# 只改 id 与显示名：id 要跟目录名一致，name 不能叫「Hello 插件」（插件页左栏、设置页都按名字找 hello）。
sed -i 's/^id = "hello"/id = "pagedemo"/; s/^name = "Hello 插件"/name = "Page Demo 插件"/' "$PAGEDEMO_DIR/plugin.toml"
#   · warndemo —— 必然产生加载警告：[[hooks]] 声明 kind = "gate"，但 tool.after 的实际能力是 notify；
#     reads 里的 tool.secret 也不在钩子字段白名单（HOOK_FIELDS）里。声明写错只出 warnings、不挡加载，
#     所以它 status 仍是 loaded —— 「加载警告」区块断言的就是这条边界。
WARNDEMO_DIR="$DATA_DIR/plugins/warndemo"
mkdir -p "$WARNDEMO_DIR"
cp "$ROOT/plugins/hello/hello.wasm" "$WARNDEMO_DIR/hello.wasm"
cat > "$WARNDEMO_DIR/plugin.toml" <<'TOML'
id = "warndemo"
name = "Warn Demo 插件"
version = "0.1.0"
description = "E2E 播种的插件：钩子 kind 与实际能力不符 + reads 里有未知字段，给「加载警告」区块当靶子"
wasm = "hello.wasm"
permissions = ["log"]

[[hooks]]
name = "tool.after"
kind = "gate"
reads = ["tool.secret"]
TOML
#   注意：hello / pagedemo / warndemo 三个目录各有一份 hello.wasm，是三个独立插件（宿主的 wasm 按目录加载）。
#   · netprobe —— 只申请 http + time、不声明工具/页面：权限审计里必须出现「可访问网络」危险色。
NETPROBE_DIR="$DATA_DIR/plugins/netprobe"
mkdir -p "$NETPROBE_DIR"
cp "$ROOT/plugins/hello/hello.wasm" "$NETPROBE_DIR/hello.wasm"
cat > "$NETPROBE_DIR/plugin.toml" <<'TOML'
id = "netprobe"
name = "Net Probe 插件"
version = "0.1.0"
description = "E2E 播种的插件：只申请 http + time 权限，给权限审计的危险色当靶子"
wasm = "hello.wasm"
permissions = ["http", "time"]
TOML
# 依赖关系图的夹具（都拷 hello.wasm：这组插件只用来「画图」，wasm 导出与清单声明对不上不影响 UI 断言）：
#   · graphbase / graphweb —— 无环链 graphweb → graphbase：布局把被依赖的排左边，
#     浏览器组断言 graphbase 的 x 小于 graphweb 的 x；
#   · cycle_a ↔ cycle_b    —— 互相依赖：两个节点标危险色，右侧写「检测到依赖环：cycle_a → cycle_b → cycle_a」；
#   · graphmissing         —— [dependencies] nosuch = ">=1.0.0"（本机没有）：卡片底部出现「缺依赖」行。
# 这几个都必须落在插件目录里才有图可画，所以和 hello/netprobe 一起扫进本机。
GRAPH_DIR="$DATA_DIR/plugins"
for dir in graphbase graphweb cycle_a cycle_b graphmissing; do
  mkdir -p "$GRAPH_DIR/$dir"
  cp "$ROOT/plugins/hello/hello.wasm" "$GRAPH_DIR/$dir/hello.wasm"
done
cat > "$GRAPH_DIR/graphbase/plugin.toml" <<'TOML'
id = "graphbase"
name = "Graph Base 插件"
version = "0.1.0"
description = "E2E 播种的插件：依赖图最左边的底座，被 graphweb 依赖（无环）"
wasm = "hello.wasm"
TOML
cat > "$GRAPH_DIR/graphweb/plugin.toml" <<'TOML'
id = "graphweb"
name = "Graph Web 插件"
version = "0.1.0"
description = "E2E 播种的插件：依赖 graphbase，依赖图里应当排在它右边"
wasm = "hello.wasm"

[dependencies]
graphbase = "*"
TOML
cat > "$GRAPH_DIR/cycle_a/plugin.toml" <<'TOML'
id = "cycle_a"
name = "Cycle A 插件"
version = "0.1.0"
description = "E2E 播种的插件：和 cycle_b 互相依赖，依赖图里是环的一端"
wasm = "hello.wasm"

[dependencies]
cycle_b = "*"
TOML
cat > "$GRAPH_DIR/cycle_b/plugin.toml" <<'TOML'
id = "cycle_b"
name = "Cycle B 插件"
version = "0.1.0"
description = "E2E 播种的插件：和 cycle_a 互相依赖，依赖图里是环的另一端"
wasm = "hello.wasm"

[dependencies]
cycle_a = "*"
TOML
cat > "$GRAPH_DIR/graphmissing/plugin.toml" <<'TOML'
id = "graphmissing"
name = "Graph Missing 插件"
version = "0.1.0"
description = "E2E 播种的插件：依赖本机没有的 nosuch，依赖图底部要出现「缺依赖」行"
wasm = "hello.wasm"

[dependencies]
nosuch = ">=1.0.0"
TOML
PROBE_SCAN=$(curl -fsS -X POST "$BASE/plugins/scan")
printf '%s' "$PROBE_SCAN" | grep -q '"id":"e2edemo"' && ok "扫描到插件 e2edemo" || die "插件播种失败"
printf '%s' "$PROBE_SCAN" | grep -q '"id":"hello"' && ok "插件页夹具就绪：hello（kv+log）" || die "hello 插件播种失败"
printf '%s' "$PROBE_SCAN" | grep -q '"id":"netprobe"' && ok "插件页夹具就绪：netprobe（http+time）" || die "netprobe 插件播种失败"
printf '%s' "$PROBE_SCAN" | json 'next((p for p in d if p["id"] == "pagedemo"), {}).get("status") == "loaded" and any("hello_greet" in (page.get("actions") or []) for page in (next((p for p in d if p["id"] == "pagedemo"), {}).get("manifest") or {}).get("pages") or [])' | grep -q True \
  && ok "页面动作夹具就绪：pagedemo 的 overview 页声明 actions = [hello_greet]" \
  || die "pagedemo 没带页面动作：$(printf '%s' "$PROBE_SCAN" | json 'next((p for p in d if p["id"] == "pagedemo"), {})')"
PROBE_PLUGINS=$(curl -fsS "$BASE/plugins")
printf '%s' "$PROBE_PLUGINS" | json 'len(next((p for p in d if p["id"] == "warndemo"), {}).get("warnings") or []) >= 2 and any("tool.secret" in w for w in next((p for p in d if p["id"] == "warndemo"), {}).get("warnings") or []) and any("kind" in w for w in next((p for p in d if p["id"] == "warndemo"), {}).get("warnings") or [])' | grep -q True \
  && ok "加载警告夹具就绪：warndemo 的 warnings ≥ 2 条（kind 不符 + 未知字段 tool.secret）" \
  || die "warndemo 的 warnings 不够：$(printf '%s' "$PROBE_PLUGINS" | json 'next((p for p in d if p["id"] == "warndemo"), {})')"
printf '%s' "$PROBE_PLUGINS" | json 'not (next((p for p in d if p["id"] == "pagedemo"), {}).get("warnings") or [])' | grep -q True \
  && ok "加载警告夹具对照：pagedemo 没有 warnings（同一份 hello.wasm + page.html，清单没写错）" \
  || die "pagedemo 不该有 warnings：$(printf '%s' "$PROBE_PLUGINS" | json 'next((p for p in d if p["id"] == "pagedemo"), {})')"
printf '%s' "$PROBE_SCAN" | json 'next(p for p in d if p["id"] == "graphweb")["status"] == "loaded"' | grep -q True \
  && ok "依赖图夹具：graphweb 依赖 graphbase 且加载成功（无环链）" \
  || die "graphweb 没加载：$(printf '%s' "$PROBE_SCAN" | json 'next((p for p in d if p["id"] == "graphweb"), {})')"
printf '%s' "$PROBE_SCAN" | json '"检测到依赖环" in (next(p for p in d if p["id"] == "cycle_a")["lastError"] or "") and "cycle_a → cycle_b → cycle_a" in (next(p for p in d if p["id"] == "cycle_a")["lastError"] or "")' | grep -q True \
  && ok "依赖图夹具：cycle_a ↔ cycle_b 互相依赖被判成环（status=error + 闭环文案）" \
  || die "cycle_a 的 lastError 不对：$(printf '%s' "$PROBE_SCAN" | json 'next((p for p in d if p["id"] == "cycle_a"), {})')"
printf '%s' "$PROBE_SCAN" | json '"缺少依赖" in (next(p for p in d if p["id"] == "graphmissing")["lastError"] or "") and "nosuch >=1.0.0" in (next(p for p in d if p["id"] == "graphmissing")["lastError"] or "")' | grep -q True \
  && ok "依赖图夹具：graphmissing 缺 nosuch >=1.0.0（status=error）" \
  || die "graphmissing 的 lastError 不对：$(printf '%s' "$PROBE_SCAN" | json 'next((p for p in d if p["id"] == "graphmissing"), {})')"
PROBE_GRAPH=$(curl -fsS "$BASE/plugins/graph")
printf '%s' "$PROBE_GRAPH" | json 'set(["graphbase", "graphweb", "cycle_a", "cycle_b", "graphmissing"]) <= set(d["nodes"])' | grep -q True \
  && ok "GET /plugins/graph 的 nodes 含 graphbase / graphweb / cycle_a / cycle_b / graphmissing" \
  || die "依赖图节点不对：$(printf '%s' "$PROBE_GRAPH" | json 'd["nodes"]')"
printf '%s' "$PROBE_GRAPH" | json '["cycle_a", "cycle_b", "cycle_a"] in d["cycles"] and ["graphweb", "graphbase"] in d["edges"]' | grep -q True \
  && ok "GET /plugins/graph 给出闭环 cycle_a → cycle_b → cycle_a 与边 graphweb → graphbase" \
  || die "依赖图的环/边不对：$(printf '%s' "$PROBE_GRAPH" | json '{k: d[k] for k in ("edges", "cycles")}')"
printf '%s' "$PROBE_GRAPH" | json '["graphmissing", "nosuch >=1.0.0"] in d["missing"]' | grep -q True \
  && ok "GET /plugins/graph 的 missing 含 graphmissing → nosuch >=1.0.0" \
  || die "依赖图的 missing 不对：$(printf '%s' "$PROBE_GRAPH" | json 'd["missing"]')"

# 审批日志播种：netprobe 声明 http + time，http 是高风险能力、首次加载默认 pending。
# 走真实的授权接口 grant → revoke → grant，状态每次都真的变，因此恰好落三条
# netprobe:http 事件（set_grant 只在状态变化时写审计，重复授权不会多写）。
curl -fsS -X POST "$BASE/plugins/netprobe/grants" -H 'content-type: application/json' \
  --data-binary '{"capability":"http","grant":true}' >"$DATA_DIR/grant-1.json"
curl -fsS -X POST "$BASE/plugins/netprobe/grants" -H 'content-type: application/json' \
  --data-binary '{"capability":"http","grant":false}' >"$DATA_DIR/grant-2.json"
curl -fsS -X POST "$BASE/plugins/netprobe/grants" -H 'content-type: application/json' \
  --data-binary '{"capability":"http","grant":true}' >"$DATA_DIR/grant-3.json"
AUDIT_HTTP=$(curl -fsS "$BASE/audit?kind=plugin&subject=netprobe%3Ahttp&limit=10")
printf '%s' "$AUDIT_HTTP" | json 'len(d) == 3 and [r["action"] for r in d] == ["grant", "revoke", "grant"]' | grep -q True \
  && ok "审计播种：netprobe:http 有 grant → revoke → grant 三条真实事件" \
  || die "审计播种失败：$(printf '%s' "$AUDIT_HTTP" | json '[(r["action"], r["note"]) for r in d]')"
AUDIT_SUM=$(curl -fsS "$BASE/audit/summary?kind=plugin&subject=netprobe%3Ahttp&days=1")
printf '%s' "$AUDIT_SUM" | json 'd["totals"]["total"] == 3 and d["totals"]["grant"] == 2 and d["totals"]["revoke"] == 1' | grep -q True \
  && ok "审计播种：summary 合计 3（grant 2 / revoke 1）" \
  || die "审计 summary 不对：$(printf '%s' "$AUDIT_SUM" | json 'd["totals"]')"

# 密钥字段写成固定字面量：插件页桥的探针要断言「宿主只回 hasValue、绝不明文」，
# 所以这个值必须可预期（页面脚本里也硬编码同一串）。把入口的 mode 一起写，顺带证明多字段保存。
curl -fsS -X PUT "$BASE/plugins/e2edemo/config" -H 'content-type: application/json' \
  --data-binary '{"values":{"mode":"thorough","api_key":"sk-e2e-secret"}}' >"$DATA_DIR/plugin-config.json"
PLUGIN_CONFIG=$(curl -fsS "$BASE/plugins/e2edemo/config")
printf '%s' "$PLUGIN_CONFIG" | json 'next(f for f in d["fields"] if f["key"] == "api_key")["hasValue"] is True' | grep -q True \
  && ok "插件 api_key 已设为固定测试密钥（GET 只回 hasValue=true）" || die "插件配置播种失败：$(cat "$DATA_DIR/plugin-config.json")"
# 反向断言：GET 配置（宿主表单与页面桥的数据源）里不能出现密钥字面量。
if printf '%s' "$PLUGIN_CONFIG" | grep -q 'sk-e2e-secret'; then die "GET /plugins/e2edemo/config 回显了密钥明文"; fi
ok "GET /plugins/e2edemo/config 不回显密钥明文"

# 插件市场仓库：设置页「插件市场」面板读 <repo>/index.json。
#   hello   —— plugins/hello 原样拷来（plugin.toml 里 id 本来就是 hello），用来走真实安装 / 卸载 / 升级；
#   future  —— min_lumen = "99.0.0"，用来断言「需要 Lumen ≥」标记与禁用的安装按钮；
#   depdemo —— [dependencies] kit = ">=0.1.0"：用来断言依赖渲染 + 依赖就绪后可装；
#   kit     —— depdemo 的依赖目标（0.1.0），下面会真装进本机，depdemo 才不算「缺依赖」；
#   depbad  —— [dependencies] nope = ">=9.0.0"：本机没装 nope，市场里因此出现「缺依赖」条目并禁装；
#   nope    —— 只放在仓库里（9.0.0）当 depbad 的依赖目标：这样「预览安装顺序」能排出真实先后
#              （仓库里补不上依赖时 install-order 会整体报错、order 为空，就没顺序可断言了）。
#   webtool —— permissions = ["http", "kv"]、带一个 [[pages]]：市场条目要出现红色「可访问网络」徽标，
#              点「安装」先弹「该插件会访问网络」确认层（取消 / 仍要安装两条路都要走）。
# 索引用 `plugin keygen` 生成的钥匙签名：信任列表为空 → 胶囊是「已签名 · …（未强制校验）」，
# 把公钥写进 plugins.trustedKeys → 「（可信）」；换成一把外来公钥 → 「签名不可信」且禁装。
# 仓库地址与两把公钥经 --market-repo / --trusted-key / --foreign-key 交给 e2e-web.mjs。
MARKET_REPO="$DATA_DIR/market-repo"
KEYS_DIR="$DATA_DIR/market-keys"
FOREIGN_KEYS="$DATA_DIR/market-keys-foreign"
mkdir -p "$MARKET_REPO/hello" "$MARKET_REPO/future" "$MARKET_REPO/depdemo" \
  "$MARKET_REPO/kit" "$MARKET_REPO/depbad" "$MARKET_REPO/nope" "$MARKET_REPO/webtool"
cp "$ROOT/plugins/hello/plugin.toml" "$ROOT/plugins/hello/hello.wasm" "$ROOT/plugins/hello/page.html" "$MARKET_REPO/hello/"
for dir in future depdemo kit depbad nope webtool; do cp "$ROOT/plugins/hello/hello.wasm" "$MARKET_REPO/$dir/hello.wasm"; done
# webtool 的页面入口也要真实存在：装完它会被真的加载，页面文件缺了安装就会失败。
cp "$ROOT/plugins/hello/page.html" "$MARKET_REPO/webtool/page.html"
cat > "$MARKET_REPO/webtool/plugin.toml" <<'TOML'
id = "webtool"
name = "Web Tool 插件"
version = "1.0.0"
description = "E2E 市场仓库：申请 http + kv，装之前必须过一层网络确认"
wasm = "hello.wasm"
permissions = ["http", "kv"]

[[pages]]
name = "netlab"
title = "网络测试页"
entry = "page.html"
TOML
cat > "$MARKET_REPO/future/plugin.toml" <<'TOML'
id = "future"
name = "Future 插件"
version = "1.0.0"
description = "E2E 市场仓库：要求更高的 Lumen 版本"
wasm = "hello.wasm"
permissions = ["log"]
min_lumen = "99.0.0"
TOML
cat > "$MARKET_REPO/kit/plugin.toml" <<'TOML'
id = "kit"
name = "Kit 依赖包"
version = "0.1.0"
description = "E2E 市场仓库：depdemo 的依赖目标"
wasm = "hello.wasm"
permissions = ["log"]
TOML
cat > "$MARKET_REPO/depdemo/plugin.toml" <<'TOML'
id = "depdemo"
name = "Dep Demo 插件"
version = "1.0.0"
description = "E2E 市场仓库：声明依赖 kit >=0.1.0"
wasm = "hello.wasm"
permissions = ["log"]

[dependencies]
kit = ">=0.1.0"
TOML
cat > "$MARKET_REPO/depbad/plugin.toml" <<'TOML'
id = "depbad"
name = "Dep Bad 插件"
version = "1.0.0"
description = "E2E 市场仓库：依赖 nope >=9.0.0（本机没装）"
wasm = "hello.wasm"
permissions = ["log"]

[dependencies]
nope = ">=9.0.0"
TOML
cat > "$MARKET_REPO/nope/plugin.toml" <<'TOML'
id = "nope"
name = "NoPe 依赖包"
version = "9.0.0"
description = "E2E 市场仓库：只当 depbad 的依赖目标，不装进本机"
wasm = "hello.wasm"
permissions = ["log"]
TOML

"$BIN" plugin keygen --out "$KEYS_DIR" >"$DATA_DIR/market-keygen.log" 2>&1 \
  || { cat "$DATA_DIR/market-keygen.log" >&2; die "生成仓库签名钥匙失败"; }
MARKET_PUB=$(tr -d '[:space:]' < "$KEYS_DIR/signing.pub")
grep -qxE '[0-9a-f]{64}' <<<"$MARKET_PUB" \
  && ok "生成仓库签名钥匙（keyId ${MARKET_PUB:0:16}）" \
  || die "signing.pub 不是 64 位小写 hex：$MARKET_PUB"
# 另一把完全无关的钥匙：把它当信任公钥，本仓库的签名就应当被判成「不可信」。
"$BIN" plugin keygen --out "$FOREIGN_KEYS" >"$DATA_DIR/market-keygen-foreign.log" 2>&1 \
  || { cat "$DATA_DIR/market-keygen-foreign.log" >&2; die "生成外来钥匙失败"; }
FOREIGN_PUB=$(tr -d '[:space:]' < "$FOREIGN_KEYS/signing.pub")

"$BIN" plugin index "$MARKET_REPO" --name e2e-market --sign "$KEYS_DIR/signing.key" >"$DATA_DIR/market-index.log" 2>&1 \
  || { cat "$DATA_DIR/market-index.log" >&2; die "生成市场索引失败"; }
grep -q '7 个插件' "$DATA_DIR/market-index.log" \
  && ok "生成市场索引 e2e-market（7 个插件：hello / future / depdemo / kit / depbad / nope / webtool）" \
  || { cat "$DATA_DIR/market-index.log" >&2; die "市场索引里不是 7 个插件"; }
grep -q "已签名 keyId ${MARKET_PUB:0:16}" "$DATA_DIR/market-index.log" \
  && ok "市场索引已用 ed25519 签名（keyId ${MARKET_PUB:0:16}）" \
  || { cat "$DATA_DIR/market-index.log" >&2; die "索引没有签名成功"; }

# 远程市场：同一个仓库用 http 暴露出来，验证 repo 传 http(s) 地址这条路
# （索引与插件文件都从网上取，走的是 lumen_llm::net 的同一个客户端，所以代理设置同样生效）。
# 端口从 7893 往上找一个没人占的；python 的 http.server 只做静态文件，够用。
MARKET_PORT=7893
while python3 - "$MARKET_PORT" <<'PROBE'
import socket, sys
sock = socket.socket()
sock.settimeout(0.2)
sys.exit(0 if sock.connect_ex(("127.0.0.1", int(sys.argv[1]))) == 0 else 1)
PROBE
do MARKET_PORT=$((MARKET_PORT + 1)); done
python3 -m http.server "$MARKET_PORT" --bind 127.0.0.1 --directory "$MARKET_REPO" \
  >"$DATA_DIR/market-http.log" 2>&1 &
MARKET_HTTP_PID=$!
MARKET_URL="http://127.0.0.1:$MARKET_PORT"
for _ in 1 2 3 4 5 6 7 8 9 10; do
  curl -fsS -o /dev/null "$MARKET_URL/index.json" && break
  sleep 0.2
done
REMOTE_JSON=$(curl -fsS -G "$BASE/plugins/market" --data-urlencode "repo=$MARKET_URL")
printf '%s' "$REMOTE_JSON" | json 'd["name"] == "e2e-market" and len(d["plugins"]) == 7' | grep -q True \
  && ok "GET /plugins/market?repo=<http 地址> 从 $MARKET_URL 读到同一份索引" \
  || die "远程市场索引读不到：$(printf '%s' "$REMOTE_JSON" | head -c 300)"
printf '%s' "$REMOTE_JSON" | json 'any(p["id"] == "hello" and p["compatible"] for p in d["plugins"])' | grep -q True \
  && ok "远程条目 hello 标记为可安装（compatible）" \
  || die "远程条目 hello 不可安装：$(printf '%s' "$REMOTE_JSON" | head -c 300)"

MARKET_JSON=$(curl -fsS -G "$BASE/plugins/market" --data-urlencode "repo=$MARKET_REPO")
printf '%s' "$MARKET_JSON" | json 'd["name"] == "e2e-market"' | grep -q True \
  && ok "GET /plugins/market?repo=… 返回索引 e2e-market" \
  || die "市场索引名不对：$(printf '%s' "$MARKET_JSON" | head -c 300)"
printf '%s' "$MARKET_JSON" | json 'sorted(p["id"] for p in d["plugins"]) == ["depbad", "depdemo", "future", "hello", "kit", "nope", "webtool"]' | grep -q True \
  && ok "索引含 7 条：hello / future / depdemo / kit / depbad / nope / webtool" \
  || die "市场条目不对：$(printf '%s' "$MARKET_JSON" | head -c 300)"
printf '%s' "$MARKET_JSON" | json 'next(p for p in d["plugins"] if p["id"] == "hello")["compatible"] is True' | grep -q True \
  && ok "hello 标记为可安装（compatible）" || die "hello 被标成不兼容"
printf '%s' "$MARKET_JSON" | json 'next(p for p in d["plugins"] if p["id"] == "future")["compatible"] is False' | grep -q True \
  && ok "future 标记为不兼容（min_lumen 99.0.0）" || die "future 没有被标成不兼容"

# 签名状态的第一态：信任列表还是空的（plugins.trustedKeys 默认 []），索引自己的签名有效。
MARKET_KEY_ID="${MARKET_PUB:0:16}"
printf '%s' "$MARKET_JSON" | json "d['signature']['signed'] is True and d['signature']['keyId'] == '$MARKET_KEY_ID'" | grep -q True \
  && ok "市场响应 signature.signed=true · keyId=$MARKET_KEY_ID（与 signing.pub 的前 16 位一致）" \
  || die "签名状态不对：$(printf '%s' "$MARKET_JSON" | json 'd["signature"]')"
printf '%s' "$MARKET_JSON" | json "d['signature']['enforced'] is False and d['signature']['trusted'] is False and '未强制校验' in d['signature']['label']" | grep -q True \
  && ok "信任列表为空时胶囊是「已签名 · …（未强制校验）」（enforced=false · trusted=false）" \
  || die "空信任列表的签名状态不对：$(printf '%s' "$MARKET_JSON" | json 'd["signature"]')"

# 依赖语义：depdemo 声明 kit >=0.1.0；depbad 声明 nope >=9.0.0，而本机没有 nope。
printf '%s' "$MARKET_JSON" | json 'next(p for p in d["plugins"] if p["id"] == "depdemo")["dependencies"] == {"kit": ">=0.1.0"}' | grep -q True \
  && ok "depdemo 在市场条目里声明依赖 kit >=0.1.0" \
  || die "depdemo 的 dependencies 不对：$(printf '%s' "$MARKET_JSON" | json 'next(p for p in d["plugins"] if p["id"] == "depdemo")')"
printf '%s' "$MARKET_JSON" | json 'any("nope >=9.0.0" in m for m in next(p for p in d["plugins"] if p["id"] == "depbad")["missingDependencies"])' | grep -q True \
  && ok "depbad 的市场条目带 missingDependencies（nope >=9.0.0（当前未安装））" \
  || die "depbad 没有被判缺依赖：$(printf '%s' "$MARKET_JSON" | json 'next(p for p in d["plugins"] if p["id"] == "depbad")')"

# 能力面（安装前）：webtool 申请 http + kv 并带一个页面，浏览器组据此断言红色「可访问网络」徽标与确认层。
printf '%s' "$MARKET_JSON" | json 'next(p for p in d["plugins"] if p["id"] == "webtool")["permissions"] == ["http", "kv"]' | grep -q True \
  && ok "webtool 在市场条目里申请 http + kv（安装前能力徽标的数据源）" \
  || die "webtool 的 permissions 不对：$(printf '%s' "$MARKET_JSON" | json 'next((p for p in d["plugins"] if p["id"] == "webtool"), {})')"
printf '%s' "$MARKET_JSON" | json 'next(p for p in d["plugins"] if p["id"] == "webtool")["pages"] == ["netlab"]' | grep -q True \
  && ok "webtool 的市场条目声明一个页面 netlab（界面行会写「界面：netlab」）" \
  || die "webtool 的 pages 不对：$(printf '%s' "$MARKET_JSON" | json 'next((p for p in d["plugins"] if p["id"] == "webtool"), {})')"

# depdemo 的依赖目标真装进本机：装完 kit，depdemo 的 missingDependencies 才会空。
INSTALL_KIT=$(curl -fsS -X POST "$BASE/plugins/install" -H 'content-type: application/json' \
  --data-binary "{\"path\":\"$MARKET_REPO/kit\"}")
printf '%s' "$INSTALL_KIT" | json 'd["id"] == "kit" and d["status"] == "loaded"' | grep -q True \
  && ok "从市场仓库装依赖目标 kit（status=loaded）" \
  || die "kit 安装失败：$(printf '%s' "$INSTALL_KIT" | head -c 300)"
MARKET_JSON=$(curl -fsS -G "$BASE/plugins/market" --data-urlencode "repo=$MARKET_REPO")
printf '%s' "$MARKET_JSON" | json 'next(p for p in d["plugins"] if p["id"] == "depdemo")["missingDependencies"] == []' | grep -q True \
  && ok "kit 装好后 depdemo 的 missingDependencies 为空（市场里可装）" \
  || die "depdemo 仍被判缺依赖：$(printf '%s' "$MARKET_JSON" | json 'next(p for p in d["plugins"] if p["id"] == "depdemo")')"

# depbad 不走安装接口（装完核对依赖会回滚并报错），按真实运维路径落盘再扫描：
# 目录留着、库里记 status=error + lastError，插件列表里就是「加载失败」+ 缺谁。
mkdir -p "$DATA_DIR/plugins/depbad"
cp "$MARKET_REPO/depbad/plugin.toml" "$MARKET_REPO/depbad/hello.wasm" "$DATA_DIR/plugins/depbad/"
SCAN_JSON=$(curl -fsS -X POST "$BASE/plugins/scan")
printf '%s' "$SCAN_JSON" | json 'next(p for p in d if p["id"] == "depbad")["status"] == "error"' | grep -q True \
  && ok "depbad 落盘后扫描成 status=error（依赖不满足就不加载）" \
  || die "depbad 没进列表或状态不对：$(printf '%s' "$SCAN_JSON" | head -c 300)"
printf '%s' "$SCAN_JSON" | json '"缺少依赖" in (next(p for p in d if p["id"] == "depbad")["lastError"] or "")' | grep -q True \
  && ok "depbad 的 lastError 写明缺少依赖 nope >=9.0.0" \
  || die "depbad 的 lastError 不对：$(printf '%s' "$SCAN_JSON" | json 'next(p for p in d if p["id"] == "depbad")')"

# 预览顺序：仓库里放 nope 9.0.0 之后，拓扑排序能排出真实先后（依赖在前），不会整体报错。
ORDER_JSON=$(curl -fsS -X POST "$BASE/plugins/install-order" -H 'content-type: application/json' \
  --data-binary "{\"repo\":\"$MARKET_REPO\"}")
printf '%s' "$ORDER_JSON" | json 'd["errors"] == [] and d["order"].index("kit") < d["order"].index("depdemo") and d["order"].index("nope") < d["order"].index("depbad")' | grep -q True \
  && ok "install-order 预览排出真实顺序（kit 在 depdemo 前 · nope 在 depbad 前）" \
  || die "install-order 预览不对：$(printf '%s' "$ORDER_JSON" | head -c 400)"

# 插件斜杠指令：聊天页输入 `/` 拉 GET /api/commands 渲染 `.composer-commands` 面板，
# 点条目填 `/name `，发送时由 host.run_command 直接调插件工具（不走模型）。
# wasm 直接用现成的 hello：hello_greet 是真实工具、返回固定问候文本，断言不用猜错误文案。
# 但 id / name 必须另起：市场里的 hello（名字「Hello 插件」）在设置页会被装上再卸掉，
# 那条断言要「卸载后卡片消失」，本机同 id 或同名前缀会让它永远为假。
PLUGIN_DIR="$DATA_DIR/plugins/cmddemo"
mkdir -p "$PLUGIN_DIR"
cp "$ROOT/plugins/hello/hello.wasm" "$PLUGIN_DIR/hello.wasm"
cat > "$PLUGIN_DIR/plugin.toml" <<'TOML'
id = "cmddemo"
name = "指令演示插件"
version = "0.1.0"
description = "E2E 播种的插件：声明斜杠指令 /greet → hello_greet"
wasm = "hello.wasm"
permissions = ["kv", "log"]

# 指令只能指向本清单声明过的工具（manifest 校验），所以 hello_greet 要在这里声明一遍；
# 参数声明不参与校验，指令 payload 是 {"text": …, "args": […]}，greet 落到默认名字「世界」。
[[tools]]
name = "hello_greet"
description = "向指定名字打招呼"
read_only = true
dangerous = false
parameters = { type = "object", properties = { name = { type = "string", description = "名字" } }, required = [] }

[[commands]]
name = "greet"
description = "用 hello_greet 打招呼"
tool = "hello_greet"
TOML
SCAN_PLUGINS=$(curl -fsS -X POST "$BASE/plugins/scan")
printf '%s' "$SCAN_PLUGINS" | grep -q '"id":"e2edemo"' && ok "扫描到插件 e2edemo" || die "插件播种失败"
printf '%s' "$SCAN_PLUGINS" | grep -q '"id":"cmddemo"' && ok "扫描到插件 cmddemo（声明斜杠指令 /greet）" \
  || die "指令插件没有加载：$(printf '%s' "$SCAN_PLUGINS" | head -c 300)"
COMMANDS_JSON=$(curl -fsS "$BASE/commands")
printf '%s' "$COMMANDS_JSON" | json 'any(c["name"] == "greet" and c["tool"] == "hello_greet" and c["plugin"] == "cmddemo" for c in d["items"])' | grep -q True \
  && ok "GET /commands 列出 greet → hello_greet（plugin=cmddemo）" \
  || die "GET /commands 里没有 greet：$(printf '%s' "$COMMANDS_JSON" | head -c 300)"

# /greet 那轮专门用一个空会话：它一条历史回合都没有，跑完 requests=1、promptTokens=0
# 才能干净地证明「斜杠指令不走模型」。播种会话 e2e 里已经有 mock 回合，token 不为 0。
CMD_SID=$(curl -fsS -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"e2e-commands","providerId":"prov_mock"}' | json 'd["id"]')
[[ "$CMD_SID" == s_* ]] && ok "创建指令会话 $CMD_SID（空会话，专供斜杠指令回合）" \
  || die "创建指令会话失败：$CMD_SID"

printf '\n\033[1m播种：通过 %d 项，失败 %d 项\033[0m\n' "$PASS" "$FAIL"

# ---------- 浏览器 ----------
PAGES=$(grep -cE "^    key: '" "$ROOT/scripts/e2e-web.mjs")
say "真实浏览器：$PAGES 个页面组"
CHROME_ARGS=(--base "$BASE_URL" --out "$OUT" --market-repo "$MARKET_REPO" --market-url "$MARKET_URL"
  --trusted-key "$MARKET_PUB" --foreign-key "$FOREIGN_PUB" --cmd-session "$CMD_SID"
  --page-plugin pagedemo --warn-plugin warndemo)
[[ -n "${CHROME_BIN:-}" ]] && CHROME_ARGS+=(--chrome "$CHROME_BIN")
# 透传额外参数给 node 侧（例如 `--only skills-drafts` 只跑一组、`--verbose` 打细节）。
# 以前这里固定拼参数、不接 "$@"，于是「只跑一组」只能绕开本脚本直接调 node——
# 那也意味着绕开了本脚本的播种与收尾断言。透传即可。
[[ "$#" -gt 0 ]] && CHROME_ARGS+=("$@")
set +e
node "$ROOT/scripts/e2e-web.mjs" "${CHROME_ARGS[@]}" &
NODE_PID=$!
wait "$NODE_PID"
STATUS=$?
# node 已经回收：立刻清掉 NODE_PID，免得 EXIT trap 里的 kill 撞上被复用的 pid；
# 后面的收尾检查用 NODE_PROFILE 去匹配 Chromium 的临时 profile 目录名。
NODE_PROFILE="$NODE_PID"
NODE_PID=''
set -e

# 收尾断言：node 的 Chromium（detached 进程组）与临时 lumen 都不该留在机器上。
sleep 0.5
CHROME_LEFTOVER=$(pgrep -f "lumen-e2e-chrome-${NODE_PROFILE}-" || true)
if [[ -n "$CHROME_LEFTOVER" ]]; then
  printf '  \033[31m✗\033[0m e2e 结束后还留着 Chromium：%s\n' "$(tr '\n' ' ' <<<"$CHROME_LEFTOVER")"
  STATUS=1
else
  printf '  \033[32m✓\033[0m 收尾：Chromium（临时 profile lumen-e2e-chrome-%s-*）已全部退出\n' "$NODE_PROFILE"
fi
kill "$PID" 2>/dev/null || true
wait "$PID" 2>/dev/null || true
if kill -0 "$PID" 2>/dev/null; then
  printf '  \033[31m✗\033[0m 临时 lumen 进程还活着（pid %s）\n' "$PID"
  STATUS=1
else
  printf '  \033[32m✓\033[0m 收尾：临时 lumen 已退出（pid %s，数据目录 %s）\n' "$PID" "$DATA_DIR"
fi
exit "$STATUS"