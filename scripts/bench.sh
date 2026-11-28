#!/usr/bin/env bash
# 性能基准：在本机跑一组可复现的端到端测量，输出 Markdown 表格。
#
# 用法：
#   scripts/bench.sh                     # 用 target/release/lumen，若不存在则先构建
#   BIN=target/debug/lumen scripts/bench.sh
#   PORT=7899 ROUNDS=5 scripts/bench.sh
#   OUT=docs/bench.md scripts/bench.sh   # 同时写入文件
#
# 测的是"用户能感觉到的那些数字"，不做微基准：
#   1. 冷启动到 /api/health 可用的时间
#   2. 首个 token 延迟（Mock 提供商，排除网络）
#   3. 生成速度 tokens/s
#   4. 会话列表（500 条会话）
#   5. 记忆检索（500 条记忆，中文查询）
#   6. 知识库检索（200 分片）
#   7. 上下文状态查询（1 个 200 消息的会话）
#   8. 常驻内存与二进制体积
set -euo pipefail

cd "$(dirname "$0")/.."

PORT="${PORT:-7899}"
ROUNDS="${ROUNDS:-5}"
BIN="${BIN:-target/release/lumen}"
OUT="${OUT:-}"

if [[ ! -x "$BIN" ]]; then
  echo "==> 未找到 $BIN，先构建 release"
  pnpm --dir web build >/dev/null
  cargo build --release -p lumen-server
  BIN=target/release/lumen
fi

DATA_DIR="$(mktemp -d)"
LOG="$DATA_DIR/server.log"
URL="http://127.0.0.1:$PORT/api"

cleanup() {
  if [[ -n "${PID:-}" ]] && kill -0 "$PID" 2>/dev/null; then
    kill "$PID" 2>/dev/null || true
    wait "$PID" 2>/dev/null || true
  fi
  rm -rf "$DATA_DIR"
}
trap cleanup EXIT

ms_now() { python3 -c 'import time;print(int(time.time()*1000))'; }

# 等待 health 可用，返回毫秒耗时
wait_health() {
  local start
  start=$(ms_now)
  for _ in $(seq 1 600); do
    if curl -fsS -o /dev/null "$URL/health" 2>/dev/null; then
      echo $(( $(ms_now) - start ))
      return 0
    fi
    sleep 0.01
  done
  echo "-1"
  return 1
}

percentile() {
  # $1 = 文件（每行一个数字），$2 = 百分位（如 95）
  python3 - "$1" "$2" <<'PY'
import sys
vals = sorted(float(line) for line in open(sys.argv[1]) if line.strip())
p = float(sys.argv[2])
if not vals:
    print("0")
else:
    idx = min(len(vals) - 1, max(0, round(p / 100 * (len(vals) - 1))))
    print(f"{vals[idx]:.1f}")
PY
}

median() { percentile "$1" 50; }

echo "==> 启动服务（$BIN，端口 $PORT）"
START_MS=$(ms_now)
LUMEN_DATA_DIR="$DATA_DIR" LUMEN_PORT="$PORT" LUMEN_OPEN=0 \
  RUST_LOG=lumen=warn nohup "$BIN" >"$LOG" 2>&1 &
PID=$!
COLD_MS=$(wait_health)
if [[ "$COLD_MS" == "-1" ]]; then
  echo "服务未起来，日志：" >&2
  tail -20 "$LOG" >&2
  exit 1
fi

json() { python3 -c 'import json,sys;d=json.load(sys.stdin);print(eval(sys.argv[1],{"d":d}))' "$1"; }

api_get() { curl -fsS "$URL$1"; }
api_post() { curl -fsS -X POST "$URL$1" -H 'content-type: application/json' -d "$2"; }

# ---------- 造数据 ----------
echo "==> 准备数据（500 会话 / 500 记忆 / 200 分片 / 200 消息会话）"
cat >"$DATA_DIR/seed.py" <<'PY'
import json, subprocess, sys, time

url, data_dir = sys.argv[1], sys.argv[2]

def call(method, path, body=None, raw=False):
    args = ["curl", "-fsS", "-X", method, f"{url}{path}"]
    if body is not None:
        args += ["-H", "content-type: application/json", "-d", json.dumps(body, ensure_ascii=False)]
    out = subprocess.run(args, capture_output=True, check=True).stdout
    if raw or not out.strip():
        return None
    return json.loads(out)

# 会话：一条 SQL 太麻烦，走 API；500 个足够测列表
for i in range(500):
    call("POST", "/sessions", {"title": f"基准会话 {i}"})

for i in range(500):
    call("POST", "/memory", {
        "content": f"基准记忆 {i}：用户偏好使用 Rust 写服务端，倾向 local-first 与可离线演示。",
        "scope": "global",
        "kind": "preference",
        "importance": 0.5,
    })

# 一个长会话，用来测上下文状态
sid = call("POST", "/sessions", {"title": "长对话基准"})["id"]
for i in range(20):
    # 这个端点回 SSE，不解析
    call("POST", f"/sessions/{sid}/messages", {"text": f"第 {i} 轮：请记住基准编号 {i}，并回复一句确认。"}, raw=True)

# 知识库：一篇长中文文档拆成 200 段
body = "\n\n".join(
    f"第 {i} 段：台风路径集合预报在 {i} 小时内更稳定，超过 72 小时要看概率分布与集合离散度。"
    for i in range(200)
)
call("POST", "/documents", None) if False else None
import urllib.request
boundary = "----lumenbench"
parts = []
def field(name, value):
    parts.append(f"--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")
field("title", "基准知识文档")
field("format", "txt")
field("text", body)
payload = "".join(parts).encode() + f"--{boundary}--\r\n".encode()
req = urllib.request.Request(
    f"{url}/documents",
    data=payload,
    headers={"content-type": f"multipart/form-data; boundary={boundary}"},
    method="POST",
)
with urllib.request.urlopen(req) as resp:
    doc = json.loads(resp.read())

# 等索引完成
for _ in range(300):
    d = call("GET", f"/documents/{doc['id']}")
    if d.get("status") in ("ready", "degraded"):
        break
    time.sleep(0.1)

print(json.dumps({"session_id": sid, "document_id": doc["id"]}, ensure_ascii=False))
PY
SEED_JSON=$(python3 "$DATA_DIR/seed.py" "$URL" "$DATA_DIR")
LONG_SID=$(printf '%s' "$SEED_JSON" | json 'd["session_id"]')
DOC_ID=$(printf '%s' "$SEED_JSON" | json 'd["document_id"]')

# ---------- 计时 ----------
TMP="$DATA_DIR/times"
mkdir -p "$TMP"

measure() {
  # measure <name> <n> <cmd...>
  local name="$1" n="$2"
  shift 2
  : >"$TMP/$name"
  for _ in $(seq 1 "$n"); do
    local start end
    start=$(ms_now)
    "$@" >/dev/null 2>&1
    end=$(ms_now)
    echo $((end - start)) >>"$TMP/$name"
  done
}

echo "==> 计时（每项 $ROUNDS 轮）"
measure sessions_list "$ROUNDS" api_get "/sessions?limit=200"
measure memory_search "$ROUNDS" api_get "/memory/search?q=%E5%81%8F%E5%A5%BD%20Rust&limit=20"
measure knowledge_search "$ROUNDS" api_get "/knowledge/search?q=%E5%8F%B0%E9%A3%8E%20%E9%9B%86%E5%90%88&topK=10"
measure context_status "$ROUNDS" api_get "/sessions/$LONG_SID/context"
measure diagnostics "$ROUNDS" api_get "/diagnostics"
measure stats "$ROUNDS" api_get "/stats?days=7"

# 首 token 与 tok/s：读 SSE 里第一个 text_delta 的时间戳
TTFT_FILE="$TMP/ttft"
TOKPS_FILE="$TMP/tokps"
: >"$TTFT_FILE"
: >"$TOKPS_FILE"
for _ in $(seq 1 "$ROUNDS"); do
  SID=$(api_post /sessions '{"title":"生成基准"}' | json 'd["id"]')
  python3 - "$URL" "$SID" "$TTFT_FILE" "$TOKPS_FILE" <<'PY'
import json, sys, time, urllib.request

url, sid, ttft_file, tokps_file = sys.argv[1:5]
body = json.dumps({"text": "用三句话解释集合预报为什么比单一确定性预报更可靠。"}).encode()
req = urllib.request.Request(
    f"{url}/sessions/{sid}/messages",
    data=body,
    headers={"content-type": "application/json"},
    method="POST",
)
start = time.time()
first = None
usage = None
with urllib.request.urlopen(req) as resp:
    for raw in resp:
        line = raw.decode("utf-8", "ignore").strip()
        if not line.startswith("data:"):
            continue
        try:
            event = json.loads(line[5:].strip())
        except json.JSONDecodeError:
            continue
        kind = event.get("type")
        if kind in ("textDelta", "reasoningDelta") and first is None:
            first = time.time()
        if kind == "usage":
            usage = event.get("usage") or event
if first is None:
    first = time.time()
with open(ttft_file, "a") as fh:
    fh.write(f"{(first - start) * 1000:.1f}\n")
if usage:
    completion = usage.get("completionTokens") or 0
    duration_ms = usage.get("durationMs") or 0
    tok_s = usage.get("tokensPerSec") or 0
    if not tok_s and duration_ms:
        tok_s = completion / (duration_ms / 1000)
    with open(tokps_file, "a") as fh:
        fh.write(f"{tok_s:.1f}\n")
PY
done

# ---------- 收尾统计 ----------
RSS_MB=$(api_get /diagnostics | json 'round(d["process"]["residentBytes"] / 1048576, 1)')
THREADS=$(api_get /diagnostics | json 'd["process"]["threads"]')
DB_MB=$(api_get /diagnostics | json 'round(d["storage"]["dbBytes"] / 1048576, 1)')
BIN_MB=$(python3 -c "
import os,sys
print(f'{os.path.getsize(\"$BIN\")/1048576:.1f}')")

report() {
  cat <<EOF
# Lumen 基准（$(date '+%Y-%m-%d %H:%M') 本机）

\`$BIN\`，端口 $PORT，每项 $ROUNDS 轮，数据：500 会话 / 500 记忆 / 200 分片 / 200 消息会话。

| 指标 | 中位数 | p95 | 说明 |
| --- | ---: | ---: | --- |
| 冷启动到可服务 | ${COLD_MS} ms | — | 进程启动到 \`GET /api/health\` 返回 200 |
| 首 token 延迟 | $(median "$TTFT_FILE") ms | $(percentile "$TTFT_FILE" 95) ms | Mock 提供商，含 SSE 建连与首帧 |
| 生成速度 | $(median "$TOKPS_FILE") token/s | — | Mock 提供商报告的 tokensPerSec |
| 会话列表（200 条） | $(median "$TMP/sessions_list") ms | $(percentile "$TMP/sessions_list" 95) ms | \`GET /api/sessions?limit=200\`，共 500 会话 |
| 记忆检索 | $(median "$TMP/memory_search") ms | $(percentile "$TMP/memory_search" 95) ms | 500 条记忆里搜"偏好 Rust" |
| 知识库检索 | $(median "$TMP/knowledge_search") ms | $(percentile "$TMP/knowledge_search" 95) ms | 200 分片混合检索，topK=10 |
| 上下文状态 | $(median "$TMP/context_status") ms | $(percentile "$TMP/context_status" 95) ms | 200 消息会话的 token 统计 |
| 用量统计 | $(median "$TMP/stats") ms | $(percentile "$TMP/stats" 95) ms | 7 天聚合 + 时间线 |
| 诊断端点 | $(median "$TMP/diagnostics") ms | $(percentile "$TMP/diagnostics" 95) ms | 全表计数 + 目录体积 |

| 体积 / 资源 | 值 |
| --- | ---: |
| 二进制 | ${BIN_MB} MB |
| 数据库（含上述数据） | ${DB_MB} MB |
| 常驻内存（RSS） | ${RSS_MB} MB |
| 线程数 | ${THREADS} |

> 这些是本机单机数字，随磁盘、CPU、Mock 分支变化；它的用途是**抓回归**（例如上下文统计从 3 ms 涨到 30 ms），不是绝对性能承诺。
EOF
}

report | tee "$DATA_DIR/bench.md"
if [[ -n "$OUT" ]]; then
  mkdir -p "$(dirname "$OUT")"
  cp "$DATA_DIR/bench.md" "$OUT"
  echo "==> 已写入 $OUT"
fi