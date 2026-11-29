#!/usr/bin/env bash
# Lumen 真实浏览器端到端：临时实例 + 种子数据 + headless Chromium 走十四个页面做 DOM 断言。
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
cleanup() { kill "$PID" 2>/dev/null || true; wait "$PID" 2>/dev/null || true; }
trap cleanup EXIT

# 本机没有外网：Chromium 的库与字体配置都在 /tmp 下，存在才加。
if [[ -z "${FONTCONFIG_FILE:-}" && -f /tmp/fc-lumen.conf ]]; then export FONTCONFIG_FILE=/tmp/fc-lumen.conf; fi
LIB_DIR=/tmp/lumen-browser.JMKYfy/lib/usr/lib/x86_64-linux-gnu
if [[ -d "$LIB_DIR" ]]; then
  export LD_LIBRARY_PATH="$LIB_DIR:$LIB_DIR/nss:${LD_LIBRARY_PATH:-}"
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
curl -fsS -X POST "$BASE/plugins/scan" | grep -q '"id":"e2edemo"' && ok "扫描到插件 e2edemo" || die "插件播种失败"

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
#   hello  —— plugins/hello 原样拷来（plugin.toml 里 id 本来就是 hello），用来走真实安装；
#   future —— min_lumen = "99.0.0"，用来断言「需要 Lumen ≥」标记与禁用的安装按钮。
# 仓库地址经 --market-repo 交给 e2e-web.mjs，再作为 URL query（settings?marketRepo=…）传给页面。
MARKET_REPO="$DATA_DIR/market-repo"
mkdir -p "$MARKET_REPO/hello" "$MARKET_REPO/future"
cp "$ROOT/plugins/hello/plugin.toml" "$ROOT/plugins/hello/hello.wasm" "$ROOT/plugins/hello/page.html" "$MARKET_REPO/hello/"
cp "$ROOT/plugins/hello/hello.wasm" "$MARKET_REPO/future/hello.wasm"
cat > "$MARKET_REPO/future/plugin.toml" <<'TOML'
id = "future"
name = "Future 插件"
version = "1.0.0"
description = "E2E 市场仓库：要求更高的 Lumen 版本"
wasm = "hello.wasm"
permissions = ["log"]
min_lumen = "99.0.0"
TOML
"$BIN" plugin index "$MARKET_REPO" --name e2e-market >"$DATA_DIR/market-index.log" 2>&1 \
  || { cat "$DATA_DIR/market-index.log" >&2; die "生成市场索引失败"; }
grep -q '2 个插件' "$DATA_DIR/market-index.log" \
  && ok "生成市场索引 e2e-market（2 个插件：hello / future）" \
  || { cat "$DATA_DIR/market-index.log" >&2; die "市场索引里不是 2 个插件"; }

MARKET_JSON=$(curl -fsS -G "$BASE/plugins/market" --data-urlencode "repo=$MARKET_REPO")
printf '%s' "$MARKET_JSON" | json 'd["name"] == "e2e-market"' | grep -q True \
  && ok "GET /plugins/market?repo=… 返回索引 e2e-market" \
  || die "市场索引名不对：$(printf '%s' "$MARKET_JSON" | head -c 300)"
printf '%s' "$MARKET_JSON" | json 'sorted(p["id"] for p in d["plugins"]) == ["future", "hello"]' | grep -q True \
  && ok "索引含 hello 与 future 两条" \
  || die "市场条目不对：$(printf '%s' "$MARKET_JSON" | head -c 300)"
printf '%s' "$MARKET_JSON" | json 'next(p for p in d["plugins"] if p["id"] == "hello")["compatible"] is True' | grep -q True \
  && ok "hello 标记为可安装（compatible）" || die "hello 被标成不兼容"
printf '%s' "$MARKET_JSON" | json 'next(p for p in d["plugins"] if p["id"] == "future")["compatible"] is False' | grep -q True \
  && ok "future 标记为不兼容（min_lumen 99.0.0）" || die "future 没有被标成不兼容"

printf '\n\033[1m播种：通过 %d 项，失败 %d 项\033[0m\n' "$PASS" "$FAIL"

# ---------- 浏览器 ----------
say "真实浏览器：十四个页面"
CHROME_ARGS=(--base "$BASE_URL" --out "$OUT" --market-repo "$MARKET_REPO")
[[ -n "${CHROME_BIN:-}" ]] && CHROME_ARGS+=(--chrome "$CHROME_BIN")
set +e
node "$ROOT/scripts/e2e-web.mjs" "${CHROME_ARGS[@]}"
STATUS=$?
set -e
exit "$STATUS"