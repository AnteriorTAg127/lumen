#!/usr/bin/env bash
# Lumen 端到端冒烟：起一个临时实例，跑一遍关键接口与 SSE 流程。
#
# 用法：
#   bash scripts/smoke.sh                # 用 target/debug/lumen
#   BIN=target/release/lumen bash scripts/smoke.sh
#   PORT=7810 bash scripts/smoke.sh
#
# 依赖：curl、python3。退出码非 0 表示有断言失败。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="${BIN:-$ROOT/target/debug/lumen}"
PORT="${PORT:-7810}"
DATA_DIR="${DATA_DIR:-$(mktemp -d /tmp/lumen-smoke-XXXXXX)}"
TOKEN="${TOKEN:-}"
BASE="http://127.0.0.1:$PORT/api"
AUTH=()
[[ -n "$TOKEN" ]] && AUTH=(-H "Authorization: Bearer $TOKEN")

PASS=0
FAIL=0
say() { printf '\033[36m▸ %s\033[0m\n' "$*"; }
ok() { PASS=$((PASS + 1)); printf '  \033[32m✓\033[0m %s\n' "$*"; }
bad() { FAIL=$((FAIL + 1)); printf '  \033[31m✗\033[0m %s\n' "$*"; }
check() { if [[ "$1" == "$2" ]]; then ok "$3"; else bad "$3（期望 $2，实际 $1）"; fi; }

[[ -x "$BIN" ]] || { echo "找不到可执行文件：$BIN（先 cargo build -p lumen-server）" >&2; exit 1; }

export LUMEN_DATA_DIR="$DATA_DIR" LUMEN_PORT="$PORT" LUMEN_HOST=127.0.0.1
# 台账落库按秒跑，冒烟里才等得起（真机默认 60 秒）。
export LUMEN_STATS_FLUSH_SECS=1
[[ -n "$TOKEN" ]] && export LUMEN_TOKEN="$TOKEN"
"$BIN" >"$DATA_DIR/server.log" 2>&1 &
PID=$!
cleanup() { kill "$PID" 2>/dev/null || true; wait "$PID" 2>/dev/null || true; }
# 收尾只认这一处 trap：远程插件仓库的两个 `python3 -m http.server`（7813/7814）与
# doctor webhook 桩（7897）都是本脚本起的，必须一起收掉——之前的写法在脚本后段被
# 第二个 `trap … EXIT` 覆盖，前者起的那两个 server 会活成孤儿继续占端口。
kill_all() {
  cleanup
  local pid
  for pid in "${HTTP_PID:-}" "${BAD_PID:-}"; do
    [[ -n "$pid" ]] && kill "$pid" 2>/dev/null || true
  done
  # 桩的 pid 只能从端口反查（python 由函数体里内联脚本起，变量在子 shell 里）。
  if declare -F kill_doctor_hook >/dev/null 2>&1; then kill_doctor_hook; fi
  return 0
}
trap kill_all EXIT

# 用同一个 DATA_DIR 重启实例：页面动作令牌落库之后，「没确认的」与「已裁决的」
# 都必须跨进程保持原样——这是 0.75.0 唯一的行为变化，所以冒烟里真重启一次。
restart_server() {
  kill "$PID" 2>/dev/null || true
  wait "$PID" 2>/dev/null || true
  "$BIN" >>"$DATA_DIR/server.log" 2>&1 &
  PID=$!
  for _ in $(seq 1 100); do
    curl -fsS "$BASE/health" >/dev/null 2>&1 && return 0
    sleep 0.2
  done
  echo "重启后服务没起来，日志：" >&2
  tail -40 "$DATA_DIR/server.log" >&2
  exit 1
}

say "等待 $BASE 就绪（数据目录 $DATA_DIR）"
for _ in $(seq 1 100); do
  curl -fsS "$BASE/health" >/dev/null 2>&1 && break
  sleep 0.2
done
curl -fsS "$BASE/health" >/dev/null || { echo "服务没起来，日志：" >&2; tail -40 "$DATA_DIR/server.log" >&2; exit 1; }

# 表达式里可以直接用 d（解析后的 JSON）与 json 模块（例如 json.loads(d["content"])）。
json() { python3 -c 'import json,sys;d=json.load(sys.stdin);print(eval(sys.argv[1],{"d":d,"json":json}))' "$1"; }

# ---------- 审批日志 ----------
say "审批日志"
check "$(curl -fsS "${AUTH[@]}" "$BASE/audit" | json 'isinstance(d, list) and len(d) == 0')" \
  "True" "初始审批日志是空数组（还没有任何审批或授权）"

# ---------- meta ----------
say "健康检查与元信息"
HEALTH_OK=$(curl -fsS "$BASE/health" | json 'd["ok"]')
check "$HEALTH_OK" "True" "GET /health"
META=$(curl -fsS "${AUTH[@]}" "$BASE/meta")
TOOLS=$(echo "$META" | json 'd["toolCount"]')
[[ "$TOOLS" -ge 20 ]] && ok "内置工具 $TOOLS 个" || bad "工具数量异常：$TOOLS"
echo "$META" | grep -q '"contextManagement":true' && ok "上下文管理能力已开启" || bad "缺少 contextManagement"

# ---------- 会话 ----------
say "会话生命周期"
SID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"冒烟测试"}' | json 'd["id"]')
[[ "$SID" == s_* ]] && ok "创建会话 $SID" || bad "会话 ID 异常：$SID"
TITLE=$(curl -fsS "${AUTH[@]}" -X PATCH "$BASE/sessions/$SID" -H 'content-type: application/json' \
  -d '{"title":"冒烟测试·改"}' | json 'd["title"]')
check "$TITLE" "冒烟测试·改" "重命名会话"

# ---------- 流式回合 ----------
say "发送消息（SSE）"
SSE1="$DATA_DIR/turn1.sse"
curl -fsS -N "${AUTH[@]}" -X POST "$BASE/sessions/$SID/messages" -H 'content-type: application/json' \
  -d '{"text":"现在几点了？"}' >"$SSE1"
grep -q 'event: turn_started' "$SSE1" && ok "收到 turn_started" || bad "缺少 turn_started"
grep -q 'event: turn_finished' "$SSE1" && ok "收到 turn_finished" || bad "缺少 turn_finished"
grep -q '"type":"usage"' "$SSE1" && ok "收到 usage 事件" || bad "缺少 usage 事件"
grep -q 'time_now' "$SSE1" && ok "内置工具 time_now 被调用" || bad "未看到 time_now 工具调用"

MSGS=$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$SID/messages")
ROLES=$(echo "$MSGS" | json '",".join(m["role"] for m in d)')
case "$ROLES" in
  user,assistant*) ok "消息序列 $ROLES" ;;
  *) bad "消息序列异常：$ROLES" ;;
esac

say "重新生成：复用最后一条用户消息"
AID=$(echo "$MSGS" | json '[m["id"] for m in d if m["role"]=="assistant"][-1]')
curl -fsS -N "${AUTH[@]}" -X POST "$BASE/sessions/$SID/regenerate" -H 'content-type: application/json' \
  -d "{\"messageId\":\"$AID\"}" >"$DATA_DIR/turn2.sse"
AFTER=$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$SID/messages")
USERS=$(echo "$AFTER" | json 'sum(1 for m in d if m["role"]=="user")')
check "$USERS" "1" "重新生成没有复制用户消息"
DUP=$(echo "$AFTER" | json 'sum(1 for m in d if m["role"]=="user" and "工具" in (m["parts"][0].get("text") or ""))')
check "$DUP" "0" "没有把助手回答当成用户输入"

# ---------- 上下文 ----------
say "上下文管理"
curl -fsS -N "${AUTH[@]}" -X POST "$BASE/sessions/$SID/messages" -H 'content-type: application/json' \
  -d '{"text":"记住我喜欢深色主题"}' >"$DATA_DIR/turn3.sse"
CTX=$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$SID/context")
echo "$CTX" | grep -q '"percent"' && ok "GET /context 返回用量百分比" || bad "context 缺少 percent"
BLOCK=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions/$SID/compact" -H 'content-type: application/json' \
  -d '{"keepRecent":1,"focus":"冒烟"}' | json 'd["block"]["ref"]')
[[ "$BLOCK" == b* ]] && ok "手动折叠生成 $BLOCK" || bad "折叠失败：$BLOCK"
BLOCKS=$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$SID/blocks" | json 'len(d)')
check "$BLOCKS" "1" "块列表返回 1 个块"
curl -fsS "${AUTH[@]}" "$BASE/sessions/$SID/blocks" | grep -q '"ordinal":1' && ok "块序号正确" || bad "块序号异常"
curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions/$SID/context/decompress" -H 'content-type: application/json' \
  -d "{\"blockRef\":\"$BLOCK\"}" | grep -q '"restored"' && ok "解压 $BLOCK" || bad "解压失败"
curl -fsS "${AUTH[@]}" "$BASE/sessions/$SID/system-prompt" | grep -q '"prompt"' && ok "系统提示可取" || bad "system-prompt 异常"

# ---------- 记忆 ----------
say "记忆"
MID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/memory" -H 'content-type: application/json' \
  -d '{"content":"冒烟测试偏好：深色主题","scope":"global","kind":"preference","importance":0.8}' | json 'd["id"]')
[[ "$MID" == mem_* ]] && ok "写入记忆 $MID" || bad "记忆 ID 异常：$MID"
curl -fsS "${AUTH[@]}" "$BASE/memory/search?q=深色主题" | grep -q "冒烟测试偏好" && ok "记忆检索命中" || bad "记忆检索未命中"
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/memory/$MID" >/dev/null && ok "删除记忆" || bad "删除记忆失败"

# ---------- 工具与插件 ----------
say "工具与插件"
curl -fsS "${AUTH[@]}" "$BASE/tools" | grep -q '"fs_read"' && ok "工具列表含 fs_read" || bad "工具列表异常"
curl -fsS "${AUTH[@]}" -X POST "$BASE/tools/time_now/call" -H 'content-type: application/json' \
  -d '{"arguments":{}}' | grep -q '"isError":false' && ok "试运行 time_now" || bad "time_now 试运行失败"
curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/scan" >/dev/null && ok "插件扫描可用" || bad "插件扫描失败"

# 插件热加载：把仓库里的示例插件拷进临时插件目录，扫描后应当能直接调用。
PLUGIN_SRC="$ROOT/plugins/hello"
if [[ -f "$PLUGIN_SRC/hello.wasm" ]]; then
  mkdir -p "$DATA_DIR/plugins/hello"
  cp "$PLUGIN_SRC/plugin.toml" "$PLUGIN_SRC/hello.wasm" "$PLUGIN_SRC/page.html" "$DATA_DIR/plugins/hello/"
  curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/scan" >/dev/null
  curl -fsS "${AUTH[@]}" "$BASE/tools" | grep -q '"hello_greet"' && ok "插件工具已注册" || bad "插件工具没有注册"
  curl -fsS "${AUTH[@]}" -X POST "$BASE/tools/hello_greet/call" -H 'content-type: application/json' \
    -d '{"arguments":{"name":"YG"}}' | grep -q 'YG' && ok "插件工具调用成功" || bad "插件工具调用失败"

  # 页面动作：只读工具直接执行；会改动机器的工具走宿主界面两步确认。
  check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/hello/pages" \
    | json 'd["pages"][0]["name"] == "overview" and d["pages"][0]["actions"] == ["hello_greet", "hello_counter"] and d["pages"][0]["confirm"] == ["hello_counter"]')" \
    "True" "页面列表带 actions 与 confirm"
  check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/hello/pages/overview/actions/hello_greet" \
    -H 'content-type: application/json' -d '{"args":{"name":"YG"}}' \
    | json 'd["ok"] is True and d["isError"] is False and d["page"] == "overview" and "YG" in d["content"]')" \
    "True" "页面动作调用只读工具返回内容"
  PAGE_ACTION_BAD=$(curl -sS -o "$DATA_DIR/page-action-bad.json" -w '%{http_code}' \
    "${AUTH[@]}" -X POST "$BASE/plugins/hello/pages/overview/actions/hello_nope" \
    -H 'content-type: application/json' -d '{}')
  check "$PAGE_ACTION_BAD/$(json '("没有声明动作" in str(d.get("error", "")))' <"$DATA_DIR/page-action-bad.json")" \
    "400/True" "未声明的页面动作返回 400"

  # 非只读动作：首发 202 只发令牌，不执行（确认后 count 必须是 1，不是 2）。
  PAGE_ACTION_202=$(curl -sS -o "$DATA_DIR/page-action-202.json" -w '%{http_code}' \
    "${AUTH[@]}" -X POST "$BASE/plugins/hello/pages/overview/actions/hello_counter" \
    -H 'content-type: application/json' -d '{"args":{}}')
  AID=$(json 'd["approvalId"]' <"$DATA_DIR/page-action-202.json")
  check "$PAGE_ACTION_202/$(json 'd.get("needsApproval") is True and isinstance(d.get("approvalId"), str) and d.get("expiresInSec") == 120' <"$DATA_DIR/page-action-202.json")" \
    "202/True" "非只读动作返回 202 + approvalId（未执行）"
  PAGE_ACTION_CONFIRM=$(curl -sS -o "$DATA_DIR/page-action-confirm.json" -w '%{http_code}' \
    "${AUTH[@]}" -X POST "$BASE/plugins/hello/pages/overview/actions/hello_counter/confirm" \
    -H 'content-type: application/json' -d "{\"approvalId\":\"$AID\",\"approve\":true}")
  check "$PAGE_ACTION_CONFIRM/$(json 'd.get("ok") is True and d.get("display", {}).get("count") == 1' <"$DATA_DIR/page-action-confirm.json")" \
    "200/True" "confirm 允许后执行，且 202 确实没执行过"
  # 令牌一次性：「已经裁决过」现在写在库里的 resolved_at 上，重放回 410（不是 400）。
  PAGE_ACTION_REPLAY=$(curl -sS -o "$DATA_DIR/page-action-replay.json" -w '%{http_code}' \
    "${AUTH[@]}" -X POST "$BASE/plugins/hello/pages/overview/actions/hello_counter/confirm" \
    -H 'content-type: application/json' -d "{\"approvalId\":\"$AID\",\"approve\":true}")
  check "$PAGE_ACTION_REPLAY/$(python3 -c 'import json,sys; print(json.load(sys.stdin).get("code"))' <"$DATA_DIR/page-action-replay.json")" \
    "410/gone" "同一令牌重放返回 410（已裁决是库里的事实）"

  # 取消：回 {ok:false,cancelled:true}，工具不执行（count 仍为 1）。
  curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/hello/pages/overview/actions/hello_counter" \
    -H 'content-type: application/json' -d '{"args":{}}' >"$DATA_DIR/page-action-cancel-202.json"
  CANCEL_AID=$(json 'd["approvalId"]' <"$DATA_DIR/page-action-cancel-202.json")
  check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/hello/pages/overview/actions/hello_counter/confirm" \
    -H 'content-type: application/json' -d "{\"approvalId\":\"$CANCEL_AID\",\"approve\":false}" \
    | json 'd.get("ok") is False and d.get("cancelled") is True')" \
    "True" "confirm 取消返回 cancelled:true（不执行）"

  # 宿主侧账本：GET 看得见所有挂着的令牌；撤不存在的号是 404；上面的令牌都消耗完了，列表应为空。
  check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/page-actions/pending" \
    | json 'isinstance(d, dict) and isinstance(d.get("items"), list) and d.get("ttlMs") == 120000 and d.get("max") == 50')" \
    "True" "待确认动作账本可读（对象 + items 数组）"
  PAGE_PENDING_404=$(curl -sS -o "$DATA_DIR/page-pending-404.json" -w '%{http_code}' \
    "${AUTH[@]}" -X POST "$BASE/plugins/page-actions/pa_smoke_unknown/cancel" \
    -H 'content-type: application/json' -d '{}')
  check "$PAGE_PENDING_404/$(json '"不存在或已处理" in str(d.get("error", ""))' <"$DATA_DIR/page-pending-404.json")" \
    "404/True" "撤回不存在的确认号返回 404"
  check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/page-actions/pending" \
    | json 'isinstance(d.get("items"), list) and len(d["items"]) == 0')" \
    "True" "令牌消耗完后账本 items 为空（GET 不伪造条目）"

  # 0.75.0：令牌落库。重启之后「没确认的」还能确认，「已裁决的」仍是 410。
  curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/hello/pages/overview/actions/hello_counter" \
    -H 'content-type: application/json' -d '{"args":{}}' >"$DATA_DIR/persist-202.json"
  PERSIST_AID=$(json 'd["approvalId"]' <"$DATA_DIR/persist-202.json")
  restart_server
  check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/page-actions/pending" \
    | json "any(item.get('id') == '$PERSIST_AID' and (item.get('remainingMs') or 0) > 0 for item in d['items'])")" \
    "True" "重启后 pending 仍能看到未确认的令牌"
  PERSIST_CONFIRM=$(curl -sS -o "$DATA_DIR/persist-confirm.json" -w '%{http_code}' \
    "${AUTH[@]}" -X POST "$BASE/plugins/hello/pages/overview/actions/hello_counter/confirm" \
    -H 'content-type: application/json' -d "{\"approvalId\":\"$PERSIST_AID\",\"approve\":true}")
  check "$PERSIST_CONFIRM/$(json 'd.get("ok") is True' <"$DATA_DIR/persist-confirm.json")" \
    "200/True" "重启后 confirm 仍能执行（令牌跨进程有效）"
  restart_server
  PERSIST_REPLAY=$(curl -sS -o "$DATA_DIR/persist-replay.json" -w '%{http_code}' \
    "${AUTH[@]}" -X POST "$BASE/plugins/hello/pages/overview/actions/hello_counter/confirm" \
    -H 'content-type: application/json' -d "{\"approvalId\":\"$PERSIST_AID\",\"approve\":true}")
  check "$PERSIST_REPLAY/$(json 'd.get("code") == "gone"' <"$DATA_DIR/persist-replay.json")" \
    "410/True" "已裁决的令牌重启后仍是 410（不是 400）"

  # 过期：等 120 秒不现实，直接改库里的 expires_at —— 过期判据就是这一列。
  curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/hello/pages/overview/actions/hello_counter" \
    -H 'content-type: application/json' -d '{"args":{}}' >"$DATA_DIR/expire-202.json"
  EXPIRE_AID=$(json 'd["approvalId"]' <"$DATA_DIR/expire-202.json")
  python3 -c 'import datetime,sqlite3,sys
db, token = sys.argv[1], sys.argv[2]
past = (datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(seconds=30))
past = past.strftime("%Y-%m-%dT%H:%M:%S.%f")[:-3] + "Z"
conn = sqlite3.connect(db, timeout=10)
with conn:
    conn.execute("UPDATE page_action_tokens SET expires_at = ? WHERE id = ?", (past, token))
' "$DATA_DIR/lumen.db" "$EXPIRE_AID"
  EXPIRE_CONFIRM=$(curl -sS -o "$DATA_DIR/expire-confirm.json" -w '%{http_code}' \
    "${AUTH[@]}" -X POST "$BASE/plugins/hello/pages/overview/actions/hello_counter/confirm" \
    -H 'content-type: application/json' -d "{\"approvalId\":\"$EXPIRE_AID\",\"approve\":true}")
  check "$EXPIRE_CONFIRM/$(json 'd.get("code") == "gone" and ("过期" in str(d.get("error")) or "已失效" in str(d.get("error")))' <"$DATA_DIR/expire-confirm.json")" \
    "410/True" "过期的令牌 confirm 返回 410（文案点明过期）"

  # 0.53.0：唯一裁决入口。按 id 前缀分流：pa_ → 页面动作，其余 → 工具审批。
  curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/hello/pages/overview/actions/hello_counter" \
    -H 'content-type: application/json' -d '{"args":{}}' >"$DATA_DIR/unified-202.json"
  UNIFIED_AID=$(json 'd["approvalId"]' <"$DATA_DIR/unified-202.json")
  check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/approvals/resolve" \
    -H 'content-type: application/json' -d "{\"id\":\"$UNIFIED_AID\",\"decision\":\"allow\"}" \
    | json 'd.get("state") == "resolved" and d.get("source") == "page" and d.get("decision") == "allow"')" \
    "True" "统一裁决入口可裁决页面动作（200 resolved/page）"
  UNIFIED_404=$(curl -sS -o "$DATA_DIR/unified-404.json" -w '%{http_code}' \
    "${AUTH[@]}" -X POST "$BASE/approvals/resolve" \
    -H 'content-type: application/json' -d '{"id":"pa_smoke_unknown","decision":"allow"}')
  check "$UNIFIED_404/$(json 'd.get("code") == "not_found"' <"$DATA_DIR/unified-404.json")" \
    "404/True" "统一裁决入口对未知号返回 404 not_found"
  UNIFIED_400=$(curl -sS -o "$DATA_DIR/unified-400.json" -w '%{http_code}' \
    "${AUTH[@]}" -X POST "$BASE/approvals/resolve" \
    -H 'content-type: application/json' -d '{"id":"pa_smoke_unknown","decision":"maybe"}')
  check "$UNIFIED_400/$(json '"decision" in str(d.get("error", ""))' <"$DATA_DIR/unified-400.json")" \
    "400/True" "统一裁决入口拒绝非法 decision（400）"

  # 0.66.0：批量裁决。逐条复用同一段 resolve_one，整批 HTTP 固定 200；
  # 只有「请求本身不成立」（空 / 超限 / note 配 allow / 页面动作要 always）才整批 400。
  curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/hello/pages/overview/actions/hello_counter" \
    -H 'content-type: application/json' -d '{"args":{}}' >"$DATA_DIR/batch-202.json"
  BATCH_AID=$(json 'd["approvalId"]' <"$DATA_DIR/batch-202.json")
  curl -fsS "${AUTH[@]}" -X POST "$BASE/approvals/resolve-batch" \
    -H 'content-type: application/json' \
    -d "{\"ids\":[\"$BATCH_AID\",\"pa_smoke_missing\"],\"decision\":\"allow\"}" >"$DATA_DIR/batch-mixed.json"
  check "$(json "d['summary']['total'] == 2 and d['summary']['ok'] == 1 and d['summary']['failed'] == 1 and len(d['results']) == d['summary']['total'] and [r['id'] for r in d['results']] == ['$BATCH_AID', 'pa_smoke_missing'] and d['results'][0].get('ok') is True and d['results'][0].get('source') == 'page' and d['results'][0].get('decision') == 'allow' and d['summary']['byCode'] == {'not_found': 1, 'gone': 0, 'bad_request': 0, 'internal': 0}" <"$DATA_DIR/batch-mixed.json")" \
    "True" "批量裁决：summary 与 results 长度一致，顺序与请求一致（页面动作那条确实放行）"
  # 「有一条不存在」不该把整批变成 404：状态仍是 200，失败只落在 results[].code。
  BATCH_MIXED_STATUS=$(curl -sS -o "$DATA_DIR/batch-mixed-200.json" -w '%{http_code}' \
    "${AUTH[@]}" -X POST "$BASE/approvals/resolve-batch" \
    -H 'content-type: application/json' -d '{"ids":["pa_smoke_missing"],"decision":"allow"}')
  check "$BATCH_MIXED_STATUS/$(json "d['results'][0].get('ok') is False and d['results'][0].get('code') == 'not_found' and d['results'][0].get('error') and d['summary']['failed'] == 1 and d['summary']['ok'] == 0" <"$DATA_DIR/batch-mixed-200.json")" \
    "200/True" "不存在的 id 只在 results 里报 not_found，HTTP 仍是 200"
  BATCH_EMPTY=$(curl -sS -o "$DATA_DIR/batch-empty.json" -w '%{http_code}' \
    "${AUTH[@]}" -X POST "$BASE/approvals/resolve-batch" \
    -H 'content-type: application/json' -d '{"ids":[],"decision":"allow"}')
  check "$BATCH_EMPTY/$(json '"ids" in str(d.get("error", ""))' <"$DATA_DIR/batch-empty.json")" \
    "400/True" "批量裁决：ids 为空返回 400"
  python3 -c 'import json;print(json.dumps({"ids":["pa_smoke_bulk_%03d" % i for i in range(201)],"decision":"allow"}))' \
    >"$DATA_DIR/batch-201.json"
  BATCH_201=$(curl -sS -o "$DATA_DIR/batch-201-resp.json" -w '%{http_code}' \
    "${AUTH[@]}" -X POST "$BASE/approvals/resolve-batch" \
    -H 'content-type: application/json' --data @"$DATA_DIR/batch-201.json")
  check "$BATCH_201/$(json '"200" in str(d.get("error", ""))' <"$DATA_DIR/batch-201-resp.json")" \
    "400/True" "批量裁决：ids 201 条返回 400"
  curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/hello/pages/overview/actions/hello_counter" \
    -H 'content-type: application/json' -d '{"args":{}}' >"$DATA_DIR/batch-always-202.json"
  BATCH_ALWAYS_AID=$(json 'd["approvalId"]' <"$DATA_DIR/batch-always-202.json")
  BATCH_ALWAYS=$(curl -sS -o "$DATA_DIR/batch-always.json" -w '%{http_code}' \
    "${AUTH[@]}" -X POST "$BASE/approvals/resolve-batch" \
    -H 'content-type: application/json' \
    -d "{\"ids\":[\"$BATCH_ALWAYS_AID\"],\"decision\":\"allow\",\"scope\":\"always\"}")
  check "$BATCH_ALWAYS/$(json '"一次性" in str(d.get("error", ""))' <"$DATA_DIR/batch-always.json")" \
    "400/True" "scope=always 且含页面动作 → 整批 400（文案说明令牌是一次性的）"
  # 整批被拒时校验发生在执行之前，令牌没被消费——撤回它，别给后面的账本留垃圾。
  curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/page-actions/$BATCH_ALWAYS_AID/cancel" \
    -H 'content-type: application/json' -d '{}' >/dev/null

  # 0.74.0：单条入口对齐批量的语义——页面动作 + always 强校验 400，且校验在取令牌之前。
  curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/hello/pages/overview/actions/hello_counter" \
    -H 'content-type: application/json' -d '{"args":{}}' >"$DATA_DIR/always-reject-202.json"
  ALWAYS_REJECT_AID=$(json 'd["approvalId"]' <"$DATA_DIR/always-reject-202.json")
  UNIFIED_ALWAYS=$(curl -sS -o "$DATA_DIR/unified-always.json" -w '%{http_code}' \
    "${AUTH[@]}" -X POST "$BASE/approvals/resolve" \
    -H 'content-type: application/json' \
    -d "{\"id\":\"$ALWAYS_REJECT_AID\",\"decision\":\"allow\",\"scope\":\"always\"}")
  check "$UNIFIED_ALWAYS/$(json '"一次性" in str(d.get("error", "")) and "once" in str(d.get("error", ""))' <"$DATA_DIR/unified-always.json")" \
    "400/True" "单条 always 且页面动作 → 400（文案说明令牌一次性、请改用 once）"
  # 被拒的请求不能把用户的待确认动作吃掉：账本里必须还看得见这个号。
  check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/page-actions/pending" \
    | json "any(item.get('id') == '$ALWAYS_REJECT_AID' for item in d['items'])")" \
    "True" "被拒的 always 没有消费令牌（账本里还在）"
  # 同一个号改用 once 仍能裁决成功，并在裁决后从账本里消失（证明它真的被用掉了）。
  check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/approvals/resolve" \
    -H 'content-type: application/json' \
    -d "{\"id\":\"$ALWAYS_REJECT_AID\",\"decision\":\"allow\",\"scope\":\"once\"}" \
    | json 'd.get("state") == "resolved" and d.get("source") == "page"')/$(curl -fsS "${AUTH[@]}" "$BASE/plugins/page-actions/pending" \
    | json "not any(item.get('id') == '$ALWAYS_REJECT_AID' for item in d['items'])")" \
    "True/True" "同一令牌改用 once 裁决成功，随后从账本消失"

  # 会话归属：mock 回合里调 hello_greet（插件内部 host_call("log")），
  # 这些行必须记到触发它的那一轮会话上，而不是恒为 NULL。
  LOG_SID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
    -d '{"title":"插件日志会话"}' | json 'd["id"]')
  curl -fsS -N "${AUTH[@]}" -X POST "$BASE/sessions/$LOG_SID/messages" \
    -H 'content-type: application/json' -d '{"text":"向 YG 打个招呼"}' >"$DATA_DIR/turn-plugin-log.sse"
  grep -q 'hello_greet' "$DATA_DIR/turn-plugin-log.sse" && ok "回合调用了 hello_greet" || bad "回合没调到 hello_greet"
  LOGS=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/hello/logs?sessionId=$LOG_SID")
  check "$(echo "$LOGS" | json "d['total'] >= 1 and all(e['sessionId'] == '$LOG_SID' for e in d['entries']) and any(s['id'] == '$LOG_SID' and s['title'] == '插件日志会话' for s in d['sessions'])")" \
    "True" "插件日志带本轮会话 id，sessions 含标题"
  LOG_TOTAL=$(echo "$LOGS" | json 'd["total"]')
  check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/log-counts?sessionId=$LOG_SID" \
    | json "d['counts'].get('hello', 0) == $LOG_TOTAL")" \
    "True" "log-counts?sessionId= 只数该会话"
  check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/log-counts?sessionId=__none__" | json 'len(d["counts"]) == 0')" \
    "True" "未知会话没有日志计数"
  check "$("$BIN" plugin logs hello --data-dir "$DATA_DIR" --session "$LOG_SID" --limit 5 2>/dev/null \
    | grep -q "会话\[${LOG_SID:0:12}\]" && echo yes || echo no)" "yes" "CLI --session 显示会话短 id"
  SESSION_SUMMARIES=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/hello/logs/sessions")
  check "$(echo "$SESSION_SUMMARIES" | json "any(s['sessionId'] == '$LOG_SID' and s['total'] > 0 for s in d['sessions'])")" \
    "True" "/logs/sessions 至少一条会话且 total > 0"
  check "$(echo "$SESSION_SUMMARIES" | json "all(s['warn'] + s['error'] <= s['total'] for s in d['sessions']) and d['orphan']['warn'] + d['orphan']['error'] <= d['orphan']['total']")" \
    "True" "/logs/sessions 的 warn+error 不超过 total"

  # 时间范围：since 是严格 RFC3339，非法输入是 400；orphan 与会话一样受 since 收窄，
  # 但它是单独聚合的——会话再多也不会把「未归属」挤掉。
  LOG_FUTURE=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/hello/logs?limit=5&since=2999-01-01T00:00:00.000Z")
  check "$(echo "$LOG_FUTURE" | json 'd["total"] == 0 and len(d["entries"]) == 0 and len(d["sessions"]) == 0')" \
    "True" "since 未来时间过滤掉所有日志"
  LOG_BAD=$(curl -sS -o "$DATA_DIR/since-invalid.json" -w '%{http_code}' \
    "${AUTH[@]}" "$BASE/plugins/hello/logs?since=yesterday")
  check "$LOG_BAD/$(json 'd["error"]' <"$DATA_DIR/since-invalid.json")" \
    "400/since 需要 RFC3339 时间" "非法 since 返回 400"
  SINCE_SESSIONS=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/hello/logs/sessions?since=2000-01-01T00:00:00.000Z")
  check "$(echo "$SINCE_SESSIONS" | json "d['orphan']['total'] >= 1 and all(s['sessionId'] for s in d['sessions'])")" \
    "True" "/logs/sessions?since= 的 orphan 仍在且不占会话位"
else
  ok "跳过插件调用（未构建 hello.wasm）"
fi

# 能力授权闸门：装了声明 `http` 的插件但没授权 → 扫得出来但 blocked、工具不注册；
# 授权即生效（不用重启进程），撤销立刻回到 blocked。
say "插件能力授权"
NET_DIR="$DATA_DIR/plugins/netdemo"
mkdir -p "$NET_DIR"
cat > "$NET_DIR/plugin.toml" <<'TOML'
id = "netdemo"
name = "网络演示"
version = "0.1.0"
description = "冒烟用：声明 http 但默认不授予"
wasm = "hello.wasm"
permissions = ["http", "kv"]

[[tools]]
name = "netdemo_ping"
description = "探针（未授权时不该注册）"
read_only = true
dangerous = false
parameters = { type = "object", properties = {}, required = [] }
TOML
if [[ -f "$PLUGIN_SRC/hello.wasm" ]]; then
  cp "$PLUGIN_SRC/hello.wasm" "$NET_DIR/hello.wasm"
  curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/scan" >/dev/null
  check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/netdemo" | json 'd["status"]')" \
    "blocked" "声明 http 未授权时状态为 blocked"
  check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/netdemo/grants" | json '"http" in d["pending"]')" \
    "True" "grants.pending 含 http"
  check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/netdemo/grants" \
    -H 'content-type: application/json' -d '{"capability":"http","grant":true}' | json 'd["plugin"]["status"]')" \
    "loaded" "授权 http 后立即 loaded"
  check "$(curl -fsS "${AUTH[@]}" "$BASE/audit?kind=plugin&subject=netdemo:http" \
    | json 'any(e["kind"] == "plugin" and e["action"] == "grant" and e["subject"] == "netdemo:http" for e in d)')" \
    "True" "授权后审批日志能查到 plugin/grant"
  check "$(curl -fsS "${AUTH[@]}" "$BASE/audit?kind=plugin" | json 'len(d) >= 1 and all(e["kind"] == "plugin" for e in d)')" \
    "True" "?kind=plugin 过滤生效"
  check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/netdemo/grants" \
    -H 'content-type: application/json' -d '{"capability":"http","grant":false}' | json 'd["plugin"]["status"]')" \
    "blocked" "撤销 http 后再次 blocked"
else
  ok "跳过能力授权（未构建 hello.wasm）"
fi

# 插件斜杠指令（AstrBot「Star 注册命令」的对等物）：`/hello 参数` 直接跑插件工具，
# 一个模型请求都不发。这里只看三件能稳定断言的事实：接口列得出来、CLI 列得出来、
# 发 `/hello` 之后助手消息来自插件且统计里的 promptTokens 不增长。
say "插件指令"
CMD_DIR="$DATA_DIR/plugins/cmddemo"
mkdir -p "$CMD_DIR"
python3 - "$CMD_DIR" <<'CMD_PY'
import json, pathlib, sys

target = pathlib.Path(sys.argv[1])
reply = json.dumps({"message": "指令冒烟：你好"}, ensure_ascii=False, separators=(",", ":"))
raw = reply.encode()
# WAT 的 data 段只吃字节转义，中文按 UTF-8 逐字节写成 \XX
escaped = "".join("\\%02x" % byte for byte in raw)
(target / "cmddemo.wasm").write_text(
    '(module\n'
    '  (memory (export "memory") 2)\n'
    '  (data (i32.const 2048) "%s")\n'
    '  (func (export "lumen_alloc") (param i32) (result i32) (i32.const 4096))\n'
    '  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64)\n'
    '    (i64.or (i64.shl (i64.const 2048) (i64.const 32)) (i64.extend_i32_u (i32.const %d)))))\n'
    % (escaped, len(raw))
)
(target / "plugin.toml").write_text(
    'id = "cmddemo"\nname = "指令演示"\nversion = "0.1.0"\nwasm = "cmddemo.wasm"\n\n'
    '[[tools]]\nname = "cmddemo_hello"\ndescription = "返回固定问候"\n\n'
    '[[commands]]\nname = "hello"\ndescription = "打个招呼"\ntool = "cmddemo_hello"\n'
)
CMD_PY
curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/scan" >/dev/null && ok "指令插件已扫描" || bad "指令插件扫描失败"
check "$(curl -fsS "${AUTH[@]}" "$BASE/commands" | json 'd["pluginAvailable"] is True and any(i["name"] == "hello" and i["plugin"] == "cmddemo" and i["tool"] == "cmddemo_hello" for i in d["items"])')" \
  "True" "GET /api/commands 列出 hello 指令"
check "$("$BIN" plugin commands --data-dir "$DATA_DIR" 2>/dev/null | grep -c '/hello')" "1" "CLI plugin commands 列出 hello 指令"
CSID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"指令冒烟"}' | json 'd["id"]')
PT_BEFORE=$(curl -fsS "${AUTH[@]}" "$BASE/stats?days=7" | json 'd["lifetime"]["promptTokens"]')
curl -fsS -N "${AUTH[@]}" -X POST "$BASE/sessions/$CSID/messages" -H 'content-type: application/json' \
  -d '{"text":"/hello 世界"}' >"$DATA_DIR/command.sse"
check "$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$CSID/messages" | grep -c '指令冒烟：你好')" "1" \
  "发 /hello 后会话里出现插件输出的助手消息"
PT_AFTER=$(curl -fsS "${AUTH[@]}" "$BASE/stats?days=7" | json 'd["lifetime"]["promptTokens"]')
check "$((PT_AFTER - PT_BEFORE))" "0" "指令回合不增加 promptTokens"

# 参数模板：`args` 按位置映射成具名入参；给少了回用法行、不调工具。
ARG_DIR="$DATA_DIR/plugins/argdemo"
mkdir -p "$ARG_DIR"
python3 - "$ARG_DIR" <<'ARG_PY'
import pathlib, sys

target = pathlib.Path(sys.argv[1])
# echo 插件：把宿主写进 guest 的 args 原样回传，用来录制工具入参。
(target / "argdemo.wasm").write_text(
    '(module\n'
    '  (memory (export "memory") 2)\n'
    '  (func (export "lumen_alloc") (param i32) (result i32) (i32.const 4096))\n'
    '  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64)\n'
    '    (i64.or (i64.shl (i64.extend_i32_u (local.get 2)) (i64.const 32))\n'
    '            (i64.extend_i32_u (local.get 3)))))\n'
)
(target / "plugin.toml").write_text(
    'id = "argdemo"\nname = "参数演示"\nversion = "0.1.0"\nwasm = "argdemo.wasm"\n\n'
    '[[tools]]\nname = "argdemo_deploy"\ndescription = "回显部署参数"\n\n'
    '[[commands]]\nname = "deploy"\ndescription = "部署到环境"\ntool = "argdemo_deploy"\n'
    'args = ["env", "replicas"]\n'
)
ARG_PY
curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/scan" >/dev/null || bad "参数指令插件扫描失败"
check "$(curl -fsS "${AUTH[@]}" "$BASE/commands" | json 'any(i["name"] == "deploy" and i["plugin"] == "argdemo" and i["args"] == ["env", "replicas"] for i in d["items"])')" \
  "True" "GET /api/commands 带 args 参数模板"
ASID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"参数指令冒烟"}' | json 'd["id"]')
curl -fsS -N "${AUTH[@]}" -X POST "$BASE/sessions/$ASID/messages" -H 'content-type: application/json' \
  -d '{"text":"/deploy staging 2"}' >"$DATA_DIR/command-args.sse"
curl -fsS "${AUTH[@]}" "$BASE/sessions/$ASID/messages" >"$DATA_DIR/command-args.json"
check "$(python3 - "$DATA_DIR/command-args.json" <<'ARG_CHECK'
import json, sys

messages = json.load(open(sys.argv[1]))
texts = [part.get("text") or "" for message in messages for part in (message.get("parts") or [])]
payloads = [json.loads(text) for text in texts if text.startswith("{")]
hit = [payload for payload in payloads if payload.get("env") == "staging"]
print(bool(hit) and hit[-1].get("replicas") == "2" and hit[-1].get("args") == ["staging", "2"]
      and hit[-1].get("raw") == "staging 2")
ARG_CHECK
)" "True" "带参数指令把 env/replicas/args 传给工具"
curl -fsS -N "${AUTH[@]}" -X POST "$BASE/sessions/$ASID/messages" -H 'content-type: application/json' \
  -d '{"text":"/deploy staging"}' >"$DATA_DIR/command-usage.sse"
check "$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$ASID/messages" | grep -c '用法：/deploy <env> <replicas>')" "1" \
  "少参数回用法行"

# 插件钩子（借鉴 AstrBot 的事件模型，Lumen 做 tool.before / tool.after / turn.before / turn.after）：
# 声明的钩子会出现在插件列表里；tool.before 返回 deny 时这次工具调用直接失败，
# 失败文案进工具结果（模型看得见），删掉声明后同一调用恢复正常。
say "插件钩子"
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins" | json 'isinstance(next((p["hooks"] for p in d if p["id"] == "hello"), []), list)')" \
  "True" "插件列表每项带 hooks 数组"
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/hello/hooks" | json 'd.get("id") == "hello" and isinstance(d.get("hooks"), list)')" \
  "True" "插件钩子声明接口返回数组"
check "$(curl -sS "${AUTH[@]}" -o /dev/null -w '%{http_code}' -X POST "$BASE/plugins/hello/hooks/tool.before/try" \
  -H 'content-type: application/json' -d '{}')" \
  "400" "试跑未声明的钩子返回 400"

HOOK_DIR="$DATA_DIR/plugins/hookdemo"
mkdir -p "$HOOK_DIR"
python3 - "$HOOK_DIR" <<'PY'
import json, pathlib, sys

target = pathlib.Path(sys.argv[1])
reply = json.dumps({"action": "deny", "reason": "冒烟钩子拒绝"}, ensure_ascii=False, separators=(",", ":"))
raw = reply.encode()
# WAT 的 data 段只吃字节转义，中文按 UTF-8 逐字节写成 \XX
escaped = "".join("\\%02x" % byte for byte in raw)
(target / "hookdemo.wasm").write_text(
    '(module\n'
    '  (memory (export "memory") 2)\n'
    '  (data (i32.const 2048) "%s")\n'
    '  (func (export "lumen_alloc") (param i32) (result i32) (i32.const 4096))\n'
    '  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64)\n'
    '    (i64.or (i64.shl (i64.const 2048) (i64.const 32)) (i64.extend_i32_u (i32.const %d)))))\n'
    % (escaped, len(raw))
)
(target / "plugin.toml").write_text(
    'id = "hookdemo"\nname = "钩子演示"\nversion = "0.1.0"\nwasm = "hookdemo.wasm"\n\n'
    '[[hooks]]\nname = "tool.before"\nreads = ["tool.name"]\n'
)
PY
curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/scan" >/dev/null && ok "钩子插件已扫描" || bad "钩子插件扫描失败"

# 声明即边界（0.40）：声明了 reads 的钩子在 hookDetails 里带 enforced=true；
# 裁剪只影响载荷，`deny` 判定照旧（下面这条会话的拒绝消息就是证据）。
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins" | json 'next(p for p in d if p["id"] == "hookdemo")["hookDetails"][0]["enforced"]')" \
  "True" "hookDetails 标出受约束的钩子（声明了 reads）"
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins" | json 'next(p for p in d if p["id"] == "hookdemo")["hookDetails"][0]["reads"]')" \
  "['tool.name']" "hookDetails 回读声明的 reads"

# 加载警告：清单说得不对（声明 notify，实际是 gate）不该挡住加载，但必须能在界面上看到。
# 空数组不序列化，所以「没有告警」的插件根本不会带这个键。
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/hello" | json 'isinstance(d.get("warnings", []), list) and d.get("warnings", []) == []')" \
  "True" "没有声明问题时插件不带 warnings（空数组不序列化）"
cp "$HOOK_DIR/plugin.toml" "$DATA_DIR/hookdemo.toml.bak"
printf 'kind = "notify"\n' >>"$HOOK_DIR/plugin.toml"
curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/scan" >/dev/null || bad "带告警的插件扫描失败"
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins" | json 'isinstance(next(p for p in d if p["id"] == "hookdemo")["warnings"], list) and next(p for p in d if p["id"] == "hookdemo")["status"] == "loaded" and "tool.before" in next(p for p in d if p["id"] == "hookdemo")["warnings"][0] and "notify" in next(p for p in d if p["id"] == "hookdemo")["warnings"][0]')" \
  "True" "声明与实际不符时带非空 warnings，插件仍是 loaded"
mv "$DATA_DIR/hookdemo.toml.bak" "$HOOK_DIR/plugin.toml"
curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/scan" >/dev/null || bad "还原 hookdemo 清单后扫描失败"

HSID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"钩子冒烟"}' | json 'd["id"]')
curl -fsS -N "${AUTH[@]}" -X POST "$BASE/sessions/$HSID/messages" -H 'content-type: application/json' \
  -d '{"text":"现在几点了？"}' >"$DATA_DIR/hook-deny.sse"
check "$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$HSID/messages" | grep -c '被插件 hookdemo 拒绝：冒烟钩子拒绝')" \
  "1" "tool.before 拒绝时工具结果带拒绝原因"

# 删掉钩子声明后同一会话再问一次：不再被拦，工具正常拿到结果
python3 - "$HOOK_DIR/plugin.toml" <<'PY'
import pathlib, sys

pathlib.Path(sys.argv[1]).write_text(
    'id = "hookdemo"\nname = "钩子演示"\nversion = "0.1.0"\nwasm = "hookdemo.wasm"\n'
)
PY
curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/scan" >/dev/null
curl -fsS -N "${AUTH[@]}" -X POST "$BASE/sessions/$HSID/messages" -H 'content-type: application/json' \
  -d '{"text":"现在几点了？"}' >"$DATA_DIR/hook-allow.sse"
check "$(grep -c '被插件 hookdemo 拒绝' "$DATA_DIR/hook-allow.sse")" "0" "删掉钩子后不再拦截"
grep -q '"isError":false' "$DATA_DIR/hook-allow.sse" && ok "删掉钩子后工具调用恢复正常" || bad "删掉钩子后工具调用仍失败"

# 回合级钩子（turn.before）：note 只追加进本轮 <runtime_state> 动态段，不碰 system、
# 不阻断回合、也不影响工具调用与健康检查。这里断言「装上了」和「不添乱」；
# note 是否真被模型看见需要真实上游，冒烟的 mock 只保证链路上不炸。
say "回合钩子"
TDIR="$DATA_DIR/plugins/turndemo"
mkdir -p "$TDIR"
python3 - "$TDIR" <<'PY'
import json, pathlib, sys

target = pathlib.Path(sys.argv[1])
reply = json.dumps({"action": "allow", "note": "冒烟提示：用户喜欢简短回答"},
                   ensure_ascii=False, separators=(",", ":"))
raw = reply.encode()
escaped = "".join("\\%02x" % byte for byte in raw)
(target / "turndemo.wasm").write_text(
    '(module\n'
    '  (memory (export "memory") 2)\n'
    '  (data (i32.const 2048) "%s")\n'
    '  (func (export "lumen_alloc") (param i32) (result i32) (i32.const 4096))\n'
    '  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64)\n'
    '    (i64.or (i64.shl (i64.const 2048) (i64.const 32)) (i64.extend_i32_u (i32.const %d)))))\n'
    % (escaped, len(raw))
)
(target / "plugin.toml").write_text(
    'id = "turndemo"\nname = "回合提示演示"\nversion = "0.1.0"\nwasm = "turndemo.wasm"\n\n'
    '[[hooks]]\nname = "turn.before"\n'
)
PY
curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/scan" >/dev/null && ok "回合钩子插件已扫描" || bad "回合钩子插件扫描失败"
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins" | json '"turn.before" in next((p["hooks"] for p in d if p["id"] == "turndemo"), [])')" \
  "True" "插件列表的 hooks 含 turn.before"

TSID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"回合钩子冒烟"}' | json 'd["id"]')
curl -fsS -N "${AUTH[@]}" -X POST "$BASE/sessions/$TSID/messages" -H 'content-type: application/json' \
  -d '{"text":"现在几点了？"}' >"$DATA_DIR/turn-note.sse"
grep -q '"isError":false' "$DATA_DIR/turn-note.sse" && ok "turn.before 的 note 不影响工具调用" || bad "turn.before 影响了工具调用"
check "$(curl -fsS "$BASE/health" | json 'd["ok"]')" "True" "turn.before 不影响健康检查"

# 这个插件没声明 writes = ["turn.note"]：note 必须被丢弃（不标受约束 + 服务端 warn），
# 但回合照常走完 —— 写回裁剪不是「插件报错」。
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins" | json 'next(p for p in d if p["id"] == "turndemo")["hookDetails"][0]["enforced"]')" \
  "False" "没声明 writes 的钩子不标受约束"
[[ "$(grep -c '没声明写权限' "$DATA_DIR/server.log" || true)" -ge 1 ]] \
  && ok "未声明 turn.note 的写回被忽略并记 warn" || bad "未声明 turn.note 的写回没有被丢弃"
[[ "$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$TSID/messages" | grep -c '冒烟提示' || true)" -eq 0 ]] \
  && ok "被丢弃的 note 没有进会话" || bad "被丢弃的 note 进了会话"

# 收尾：这个插件留着会让后面每一轮都多一段提示，删掉还原环境。
rm -rf "$TDIR"
curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/scan" >/dev/null

# 体检门禁：`reads` 里的未知字段是 Error（裁剪按字段名逐字比对，写错等于没声明），
# `lumen plugin validate` 因此退出码 1；同一份清单把字段改对就通过。
LINT_DIR="$DATA_DIR/lint-badreads"
mkdir -p "$LINT_DIR"
printf '\0asm\1\0\0\0' > "$LINT_DIR/lintdemo.wasm"
cat > "$LINT_DIR/plugin.toml" <<'TOML'
id = "lintdemo"
name = "体检演示"
version = "0.1.0"
wasm = "lintdemo.wasm"

[[hooks]]
name = "tool.before"
description = "看一眼工具名"
reads = ["tool.nope"]
TOML
set +e
"$BIN" plugin validate "$LINT_DIR" >"$DATA_DIR/lint-badreads.log" 2>&1
LINT_CODE=$?
set -e
check "$LINT_CODE" "1" "未知 reads 让 plugin validate 退出码 1"
grep -q '未知字段 `tool.nope`' "$DATA_DIR/lint-badreads.log" && ok "体检指出未知字段与可用字段" || bad "体检没有指出未知字段"
sed -i 's/"tool.nope"/"tool.name"/' "$LINT_DIR/plugin.toml"
set +e
"$BIN" plugin validate "$LINT_DIR" >/dev/null 2>&1
LINT_OK_CODE=$?
set -e
check "$LINT_OK_CODE" "0" "reads 改对后 plugin validate 通过"

# 插件配置（借鉴 AstrBot `_conf_schema.json`）：声明 → 宿主渲染 → 校验 → 落盘
CFG_DIR="$DATA_DIR/plugins/cfgdemo"
mkdir -p "$CFG_DIR"
if [[ -f "$PLUGIN_SRC/hello.wasm" ]]; then cp "$PLUGIN_SRC/hello.wasm" "$CFG_DIR/cfgdemo.wasm"; else printf '\0asm\1\0\0\0' > "$CFG_DIR/cfgdemo.wasm"; fi
cat > "$CFG_DIR/plugin.toml" <<'TOML'
id = "cfgdemo"
name = "配置演示"
version = "0.1.0"
wasm = "cfgdemo.wasm"

[[config]]
key = "api_key"
kind = "string"
label = "API Key"
secret = true

[[config]]
key = "mode"
kind = "select"
label = "运行模式"
default = "fast"
options = ["fast", "thorough"]
TOML
curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/scan" >/dev/null
curl -fsS "${AUTH[@]}" "$BASE/plugins/cfgdemo/config" | grep -q '"key":"mode"' && ok "插件配置声明可读" || bad "插件配置声明读取失败"
curl -fsS "${AUTH[@]}" "$BASE/plugins/cfgdemo/config" | grep -q '"hasValue":false' && ok "密钥默认未设置" || bad "密钥 hasValue 异常"
curl -sS "${AUTH[@]}" -o /dev/null -w '%{http_code}' -X PUT "$BASE/plugins/cfgdemo/config" -H 'content-type: application/json' -d '{"values":{"mode":"slow"}}' | grep -q '400' && ok "非法枚举被拒" || bad "非法枚举没有被拒"
curl -fsS "${AUTH[@]}" -X PUT "$BASE/plugins/cfgdemo/config" -H 'content-type: application/json' -d '{"values":{"api_key":"sk-smoke","mode":"thorough"}}' | grep -q '"mode":"thorough"' && ok "插件配置可保存" || bad "插件配置保存失败"
curl -fsS "${AUTH[@]}" "$BASE/plugins/cfgdemo/config" | grep -q '"api_key","kind"' && ok "配置回读含字段" || bad "配置回读异常"
curl -fsS "${AUTH[@]}" "$BASE/plugins/cfgdemo/config" | grep -q 'sk-smoke' && bad "密钥被回显" || ok "密钥不回显"
check "$("$BIN" plugin config-get cfgdemo --data-dir "$DATA_DIR" 2>/dev/null | grep -c '运行模式\|mode')" "1" "CLI 读取插件配置"
check "$("$BIN" plugin config-set cfgdemo mode=thorough --data-dir "$DATA_DIR" 2>/dev/null | grep -c '已保存')" "1" "CLI 保存插件配置"
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/cfgdemo/config" | grep -c '"mode":"thorough"')" "1" "CLI 写入后接口可见"
check "$("$BIN" plugin config-set cfgdemo bogus=1 --data-dir "$DATA_DIR" 2>&1 | grep -c '没有配置项')" "1" "CLI 拒绝未知配置项"
check "$("$BIN" plugin config-set cfgdemo mode=slow --data-dir "$DATA_DIR" 2>&1 | grep -c '需要 select')" "1" "CLI 按类型校验枚举"
curl -sS "${AUTH[@]}" -o /dev/null -w '%{http_code}' "$BASE/plugins/nope/config" | grep -q '404' && ok "未知插件配置 404" || bad "未知插件配置未 404"
# 配置历史与回滚：每次改值自动留档，能查、能退回去（密钥在历史里也不回显）
curl -fsS "${AUTH[@]}" -X PUT "$BASE/plugins/cfgdemo/config" -H 'content-type: application/json' -d '{"values":{"api_key":"sk-smoke-2","mode":"fast"}}' >/dev/null
CFG_HIST="$(curl -fsS "${AUTH[@]}" "$BASE/plugins/cfgdemo/config/history")"
check "$(printf '%s' "$CFG_HIST" | json 'len(d["versions"]) >= 2')" "True" "插件配置历史至少两条"
CFG_OLD="$(printf '%s' "$CFG_HIST" | json 'd["versions"][1]["file"]')"
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/cfgdemo/config/history/$CFG_OLD" | json 'd["values"]["api_key"] == "••••"')" "True" "历史版本里密钥已掩码"
# 差异视图：历史为空时 diff 返回 404（新建的空插件没有任何快照）
DIFF_DIR="$DATA_DIR/plugins/diffempty"
mkdir -p "$DIFF_DIR"
if [[ -f "$PLUGIN_SRC/hello.wasm" ]]; then cp "$PLUGIN_SRC/hello.wasm" "$DIFF_DIR/diffempty.wasm"; else printf '\0asm\1\0\0\0' > "$DIFF_DIR/diffempty.wasm"; fi
cat > "$DIFF_DIR/plugin.toml" <<'TOML'
id = "diffempty"
name = "差异演示"
version = "0.1.0"
wasm = "diffempty.wasm"

[[config]]
key = "mode"
kind = "select"
default = "fast"
options = ["fast", "thorough"]
TOML
curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/scan" >/dev/null
check "$(curl -sS "${AUTH[@]}" -o /dev/null -w '%{http_code}' "$BASE/plugins/diffempty/config/history/20200101T000000000Z-aaaaaa.json/diff")" "404" "历史为空时 diff 404"
CFG_NEW="$(printf '%s' "$CFG_HIST" | json 'd["versions"][0]["file"]')"
# 密钥那两版的值本来就换了：差异里应当出现 api_key，但两侧都是 ••••，看不出明文
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/cfgdemo/config/history/$CFG_NEW/diff?against=$CFG_OLD" | json 'any(c["key"] == "mode" and c["before"] == "thorough" and c["after"] == "fast" for c in d["diff"]["changes"]) and any(c["key"] == "api_key" and c["before"] == "••••" and c["after"] == "••••" for c in d["diff"]["changes"])')" "True" "diff 接口给出逐键差异"
check "$("$BIN" plugin config-history cfgdemo --diff "$CFG_NEW" --against "$CFG_OLD" --data-dir "$DATA_DIR" 2>/dev/null | grep -c 'mode:')" "1" "CLI 历史差异列出改动的键"
check "$(curl -sS "${AUTH[@]}" -o /dev/null -w '%{http_code}' "$BASE/plugins/cfgdemo/config/history/$CFG_NEW/diff?against=nope.json")" "400" "diff 对照不存在的版本 400"
curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/cfgdemo/config/rollback" -H 'content-type: application/json' -d "{\"file\":\"$CFG_OLD\"}" >/dev/null
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/cfgdemo/config" | json 'd["values"]["mode"] == "thorough"')" "True" "回滚后配置回到旧值"

# 插件日志：插件调 host_call("log") 时宿主除写 tracing 外还落一份进库，
# 进程重启后仍能查；这里是「调用 → 查得到 → 汇总看得到 → CLI 看得到 → 清得掉」的整条链路。
say "插件日志"
LOG_DIR="$DATA_DIR/plugins/logdemo"
mkdir -p "$LOG_DIR"
python3 - "$LOG_DIR" <<'PYLOG'
import json, pathlib, sys

target = pathlib.Path(sys.argv[1])


def wat(raw: bytes) -> str:
    # WAT 数据段只认反斜杠十六进制转义：中文与引号都按字节写，避免引号截断字符串。
    return "".join("\\%02x" % byte for byte in raw)


# 一次调用写两行：一条 info、一条 warn。级别过滤要和「不等值」的语义对上，
# 只有一行的 fixture 证明不了 ≥warn 到底筛掉了谁——info 必须是真实存在且被筛掉的那条。
info = json.dumps({"level": "info", "message": "冒烟日志：开始探测"},
                  ensure_ascii=False, separators=(",", ":")).encode()
warn = json.dumps({"level": "warn", "message": "冒烟日志：kv 写入被拒"},
                  ensure_ascii=False, separators=(",", ":")).encode()
ok = b'{"ok":true}'
(target / "logdemo.wasm").write_text(
    '(module\n'
    '  (import "lumen" "host_call" (func $host_call (param i32 i32 i32 i32 i32 i32) (result i32)))\n'
    '  (memory (export "memory") 2)\n'
    '  (data (i32.const 1024) "log")\n'
    '  (data (i32.const 1040) "%s")\n'
    '  (data (i32.const 1400) "%s")\n'
    '  (data (i32.const 3000) "%s")\n'
    '  (func (export "lumen_alloc") (param i32) (result i32) (i32.const 4096))\n'
    '  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64)\n'
    '    (local $rc i32)\n'
    '    (local $rc2 i32)\n'
    '    (local.set $rc (call $host_call (i32.const 1024) (i32.const 3)\n'
    '      (i32.const 1040) (i32.const %d) (i32.const 3000) (i32.const 512)))\n'
    '    (local.set $rc2 (call $host_call (i32.const 1024) (i32.const 3)\n'
    '      (i32.const 1400) (i32.const %d) (i32.const 3000) (i32.const 512)))\n'
    '    (if (result i64)\n'
    '      (i32.or (i32.lt_s (local.get $rc) (i32.const 0)) (i32.lt_s (local.get $rc2) (i32.const 0)))\n'
    '      (then (i64.const 0))\n'
    '      (else (i64.or (i64.shl (i64.const 3000) (i64.const 32))\n'
    '        (i64.extend_i32_u (local.get $rc2)))))))\n'
    % (wat(info), wat(warn), wat(ok), len(info), len(warn))
)
(target / "plugin.toml").write_text(
    'id = "logdemo"\nname = "日志演示"\nversion = "0.1.0"\nwasm = "logdemo.wasm"\n'
    'permissions = ["log"]\n\n'
    '[[tools]]\nname = "logdemo_probe"\ndescription = "写一条日志"\n'
    'read_only = true\ndangerous = false\n'
    'parameters = { type = "object", properties = {}, required = [] }\n'
)
PYLOG
curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/scan" >/dev/null
curl -fsS "${AUTH[@]}" -X POST "$BASE/tools/logdemo_probe/call" -H 'content-type: application/json' \
  -d '{"arguments":{}}' >/dev/null
# 两条都进了库：`entries` 与 `items` 是同一份，顺手确认旧键还在（老客户端不炸）。
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/logdemo/logs" | json 'len(d["entries"]) >= 2 and d["items"] == d["entries"] and any(e["level"] == "warn" and "kv 写入被拒" in e["message"] for e in d["entries"]) and any(e["level"] == "info" for e in d["entries"])')" \
  "True" "插件 host_call(\"log\") 落库后能查到（info + warn 两行）"
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/log-counts" | json 'd["counts"].get("logdemo", 0) >= 1')" \
  "True" "日志条数汇总含该插件"
check "$("$BIN" plugin logs logdemo --data-dir "$DATA_DIR" 2>/dev/null | grep -c 'warn')" \
  "1" "CLI 能读插件日志"
# 0.58 的过滤（都走服务端，DELETE 之前做——之后没有行可筛）：
# 1) `level=warn` 是阈值：info 被筛掉，而 `levels` 仍是全量（不是被筛后的计数）；
# 2) 非法级别是 400，且文案点名可选值；
# 3) `since`/`until` 是闭区间：全包窗口拿到两行，2000 年那段空窗拿到 0 行、未来 `since` 也是 0。
LOG_FILTERED=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/logdemo/logs?level=warn")
check "$(echo "$LOG_FILTERED" | json 'd["total"] >= 1 and len(d["items"]) >= 1 and all(e["level"] in ("warn", "error") for e in d["items"]) and "info" not in [e["level"] for e in d["items"]] and d["levels"]["info"] >= 1 and d["levels"]["warn"] >= 1 and d["levels"]["warn"] + d["levels"]["error"] >= d["total"]')" \
  "True" "level=warn 只回 ≥warn（info 被筛掉），levels 统计全量"
LOG_BAD_LEVEL=$(curl -sS -o "$DATA_DIR/level-invalid.json" -w '%{http_code}' \
  "${AUTH[@]}" "$BASE/plugins/logdemo/logs?level=verbose")
check "$LOG_BAD_LEVEL/$(json 'd["error"]' <"$DATA_DIR/level-invalid.json")" \
  "400/未知的日志级别：verbose（可选 debug / info / warn / error）" "非法 level 返回 400 并点名可选值"
LOG_WIDE=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/logdemo/logs?since=2000-01-01T00:00:00.000Z&until=2999-01-01T00:00:00.000Z" | json 'd["total"]')
LOG_NARROW=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/logdemo/logs?since=2000-01-01T00:00:00.000Z&until=2000-01-01T00:00:00.000Z" | json 'd["total"]')
LOG_FUTURE=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/logdemo/logs?since=2999-01-01T00:00:00.000Z" | json 'd["total"]')
check "$(python3 -c 'import sys; w, n, f = map(int, sys.argv[1:4]); print("ok" if w >= 2 and n == 0 and f == 0 else f"wide={w} narrow={n} future={f}")' "$LOG_WIDE" "$LOG_NARROW" "$LOG_FUTURE")" \
  "ok" "since/until 时间窗在服务端生效（全包 ≥2，空窗 0，未来 0）"
# 0.59 的跨插件聚合（同样在 DELETE 之前做——聚合读的就是这张表）：
# 1) 默认形状：`items` / `levels` 四级键 / `plugins` tally 四键 / `hasMore`，且 `(at, id)` 严格降序；
# 2) `plugin=logdemo` 生效：明细只剩它、tally 也只剩它，且 tally 吃阈值（`total == warn + error`）
#    而 `levels` 不吃阈值（info 仍是全量）；`plugin=` 空串等同于不筛；
# 3) 非法级别复用单插件版的 400 与文案。
AGG_ALL=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/logs")
check "$(echo "$AGG_ALL" | json 'len(d["items"]) >= 1 and set(d["levels"]) == {"debug","info","warn","error"} and len(d["plugins"]) >= 1 and all(set(t) == {"id","total","warn","error"} for t in d["plugins"]) and d["hasMore"] in (True, False) and all(t["total"] >= t["warn"] + t["error"] for t in d["plugins"]) and all((x["at"], x["id"]) >= (y["at"], y["id"]) for x, y in zip(d["items"], d["items"][1:]))')" \
  "True" "跨插件聚合端点：items/levels/plugins/hasMore 形状与 (at,id) 降序"
AGG_ONE=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/logs?plugin=logdemo&level=warn")
AGG_EMPTY=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/logs?plugin=")
check "$(python3 -c '
import json, sys
one, allr, empty = map(json.loads, sys.argv[1:4])
ok = (
    len(one["items"]) >= 1
    and all(e["pluginId"] == "logdemo" and e["level"] in ("warn", "error") for e in one["items"])
    and [t["id"] for t in one["plugins"]] == ["logdemo"]
    and one["plugins"][0]["warn"] >= 1
    and one["plugins"][0]["total"] == one["plugins"][0]["warn"] + one["plugins"][0]["error"]
    and one["levels"]["info"] >= 1
    and [x["id"] for x in empty["items"]] == [x["id"] for x in allr["items"]]
)
print("ok" if ok else json.dumps({"one": one["items"][:2], "plugins": one["plugins"], "levels": one["levels"], "empty": len(empty["items"]), "all": len(allr["items"])}, ensure_ascii=False))
' "$AGG_ONE" "$AGG_ALL" "$AGG_EMPTY")" \
  "ok" "plugin=logdemo 只回该插件、tally 吃阈值而 levels 不吃、plugin= 空串等同不筛"
AGG_BAD=$(curl -sS -o "$DATA_DIR/aggregate-level-invalid.json" -w '%{http_code}' \
  "${AUTH[@]}" "$BASE/plugins/logs?level=verbose")
check "$AGG_BAD/$(json 'd["error"]' <"$DATA_DIR/aggregate-level-invalid.json")" \
  "400/未知的日志级别：verbose（可选 debug / info / warn / error）" "聚合端点的非法 level 也是 400 并点名可选值"
# 导出会话维度：直接给 logdemo 塞两条分属不同会话的日志。走 HTTP 写入接口拿不到
# 指定 session（那个字段由宿主在工具调用里填），所以这里直接写库——和上面 logall 的
# 造数手法一样。`at` 比已有日志新，按 `at DESC` 排在最前，断言好读。
python3 - "$DATA_DIR/lumen.db" <<'PY'
import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
for log_id, message, at, session_id in [
    ("smoke-export-session-a", "导出会话标记-A", "2026-04-01T00:00:01.000Z", "s_export_a"),
    ("smoke-export-session-b", "导出会话标记-B", "2026-04-01T00:00:02.000Z", "s_export_b"),
]:
    db.execute(
        "INSERT OR REPLACE INTO plugin_logs (id, plugin_id, level, message, at, session_id)"
        " VALUES (?, 'logdemo', 'info', ?, ?, ?)",
        (log_id, message, at, session_id),
    )
db.commit()
PY

# 导出留档（同样在 DELETE 之前做——导出读的是同一张表）：
# 1) 缺省 CSV：`content-type` 是 text/csv，正文以 UTF-8 BOM 开头（没有 BOM，Excel 会按本地代码页读，中文全乱码）；
# 2) 表头固定五列（列序就是契约，页面与文档都按这个顺序）；
# 3) `format=json` 是「数据」不是「视图」：有 exportedAt/count/hasMore/items，**没有** levels/plugins tally；
# 4) 非法 format 复用 400，`code` 是 bad_request。
# CSV 正文不能用 `json()` 读（那个 helper 只喂 JSON），所以直接 `curl -s` 落盘看字节。
EXPORT_HEADERS="$DATA_DIR/plugin-logs-export.headers"
EXPORT_CSV="$DATA_DIR/plugin-logs-export.csv"
curl -fsS "${AUTH[@]}" -D "$EXPORT_HEADERS" -o "$EXPORT_CSV" "$BASE/plugins/logs/export"
check "$(python3 -c '
import sys
body = open(sys.argv[1], "rb").read()
head = open(sys.argv[2], "r", encoding="utf-8", errors="replace").read().lower()
ok = "content-type: text/csv" in head and "charset=utf-8" in head and body.startswith(b"\xef\xbb\xbf")
print("ok" if ok else f"head={head!r} body={body[:12]!r}")
' "$EXPORT_CSV" "$EXPORT_HEADERS")" \
  "ok" "导出默认 CSV：content-type 含 text/csv，正文首字节是 UTF-8 BOM"
check "$(python3 -c '
import sys
raw = open(sys.argv[1], "rb").read()
# 按 CRLF 切第一行，再按 utf-8-sig 解码（顺带吃掉 BOM）。
print(raw.split(b"\r\n", 1)[0].decode("utf-8-sig"))
' "$EXPORT_CSV")" \
  "at,plugin,level,session,message" "CSV 第一行是固定表头 at,plugin,level,session,message"
EXPORT_JSON=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/logs/export?format=json")
check "$(echo "$EXPORT_JSON" | json 'isinstance(d["exportedAt"], str) and d["exportedAt"].endswith("Z") and d["count"] == len(d["items"]) and d["count"] >= 1 and d["hasMore"] in (True, False) and set(d["filters"]) == {"session","level","since","until","plugin","search"} and all(set(i) == {"id","pluginId","level","message","at","sessionId"} for i in d["items"]) and "levels" not in d and "plugins" not in d')" \
  "True" "导出 format=json：exportedAt/count/hasMore/items，且不带 levels/plugins 视图"
EXPORT_BAD=$(curl -sS -o "$DATA_DIR/export-format-invalid.json" -w '%{http_code}' \
  "${AUTH[@]}" "$BASE/plugins/logs/export?format=xml")
check "$EXPORT_BAD/$(json 'd["code"]' <"$DATA_DIR/export-format-invalid.json")" \
  "400/bad_request" "导出的非法 format 返回 400 且 code 是 bad_request"
# 会话维度（三项）：`session=` 只导该会话的那一行（HTTP 与 CLI 各一次），不带
# `session` 时两条会话标记都在——证明它是「收窄」而不是「换了个数据源」。
SESSION_CSV=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/logs/export?session=s_export_a")
check "$(printf '%s' "$SESSION_CSV" | python3 -c '
import sys
rows = [line for line in sys.stdin.buffer.read().split(b"\r\n") if line]
body = [row.decode("utf-8-sig").split(",") for row in rows[1:]]
hit = [row for row in body if "导出会话标记-A" in row[4]]
ok = len(body) == 1 and len(hit) == 1 and hit[0][3] == "s_export_a"
print("ok" if ok else repr(body))
')" \
  "ok" "HTTP 导出 ?session=s_export_a 只有该会话的一条，session 列就是 s_export_a"
check "$(python3 -c '
import sys
rows = [line for line in open(sys.argv[1], "rb").read().split(b"\r\n") if line]
body = [row.decode("utf-8-sig").split(",") for row in rows[1:]]
sessions = [row[3] for row in body]
ok = sessions.count("s_export_a") == 1 and sessions.count("s_export_b") == 1
print("ok" if ok else sessions)
' "$EXPORT_CSV")" \
  "ok" "不带 session 的导出仍含两个会话各一行（会话是收窄，不是换源）"
check "$("$BIN" plugin logs-export --data-dir "$DATA_DIR" --session s_export_a --format csv --out - 2>/dev/null \
  | python3 -c '
import sys
rows = [line for line in sys.stdin.buffer.read().split(b"\r\n") if line]
body = [row.decode("utf-8-sig").split(",") for row in rows[1:]]
hit = [row for row in body if "导出会话标记-A" in row[4]]
ok = len(body) == 1 and len(hit) == 1 and hit[0][3] == "s_export_a"
print("ok" if ok else repr(body))
')" \
  "ok" "CLI --session s_export_a 只导该会话的一条（与 HTTP 逐字同口径）"
# CLI 对等物 `lumen plugin logs-export`：和上面的 HTTP 导出同口径，只是交付方式不同。
# 三项各钉一件事：
# 1) `--out <file>` 的干净字节：前三字节是 UTF-8 BOM、首行是固定五列表头（od 不解释编码，
#    最不容易自欺）；
# 2) `--format json --out -` 的 stdout 必须是**纯 JSON**：截断提示走 stderr，所以
#    `json.load(sys.stdin)` 能直接吃掉（`|` 这一层就是断言本身）；
# 3) 非法 format 是**参数错误**：退出码 2，stderr 里点名 csv 与 json。
# smoke 开了 `set -euo pipefail`，断言「预期失败」要 `set +e` 取 `$?` 再 `set -e`。
CLI_EXPORT_CSV="/tmp/lumen-smoke-logs-export.$$.csv"
set +e
"$BIN" plugin logs-export --data-dir "$DATA_DIR" --format csv --out "$CLI_EXPORT_CSV" >/dev/null 2>&1
CLI_EXPORT_CSV_CODE=$?
set -e
check "$CLI_EXPORT_CSV_CODE" "0" "CLI logs-export --format csv 退出码 0"
check "$(od -An -tx1 -N3 "$CLI_EXPORT_CSV" | tr -d ' \n')" "efbbbf" \
  "CLI 导出的 CSV 前三字节是 UTF-8 BOM（ef bb bf）"
check "$(python3 -c '
import sys
raw = open(sys.argv[1], "rb").read()
print(raw.split(b"\r\n", 1)[0].decode("utf-8-sig"))
' "$CLI_EXPORT_CSV")" \
  "at,plugin,level,session,message" "CLI 导出的 CSV 首行是固定表头（与 HTTP 导出逐字一致）"
rm -f "$CLI_EXPORT_CSV"
check "$("$BIN" plugin logs-export --data-dir "$DATA_DIR" --format json --out - 2>/dev/null \
  | python3 -c 'import json,sys
d = json.load(sys.stdin)
print("ok" if all(k in d for k in ("exportedAt","filters","count","hasMore","items")) else sorted(d))')" \
  "ok" "CLI --format json --out - 的 stdout 是纯 JSON，含 exportedAt/filters/count/hasMore/items"
set +e
CLI_EXPORT_BAD=$("$BIN" plugin logs-export --data-dir "$DATA_DIR" --format xml 2>&1 >/dev/null)
CLI_EXPORT_BAD_CODE=$?
set -e
check "$CLI_EXPORT_BAD_CODE" "2" "CLI --format xml 是参数错误，退出码 2"
check "$(echo "$CLI_EXPORT_BAD" | grep -c 'csv' || true)" "1" \
  "CLI 非法 format 的 stderr 提到 csv"
check "$(echo "$CLI_EXPORT_BAD" | grep -c 'json' || true)" "1" \
  "CLI 非法 format 的 stderr 提到 json"
# 导出顺手落一份「这份文件是什么」的旁挂元数据（`--meta` / HTTP `?meta=1`）：
# CSV 里塞注释行会破坏 Excel 的表头假设，所以口径单独一个文件，靠 sha256 和正文绑在一起。
# 四项：
# 1) 不带值的 `--meta` 写出两个文件，meta 里 `count` 与 CSV 的**数据行**数一致
#    （表头不算数据行：CSV 的 CRLF 记录数 = count + 1）；
# 2) meta 里 `file.sha256` 与 `sha256sum` 导出文件的结果逐字相同；
# 3) `--format json --meta` 是参数错误（退出码 2）：JSON 正文自带 filters，不需要旁挂；
# 4) HTTP `?meta=1&format=json` 是 400，理由同上。
# 顺带钉住两件不变量：`?meta=1` **不改 CSV 正文字节**（与不带 meta 的那份 cmp 相同）、
# 缺省请求不带 `x-lumen-meta-sha256`（meta 是关的）。
CLI_EXPORT_META_CSV="/tmp/lumen-smoke-logs-meta.$$.csv"
CLI_EXPORT_META_PATH="/tmp/lumen-smoke-logs-meta.$$.meta.json"
CLI_EXPORT_META_JSON="/tmp/lumen-smoke-logs-meta.$$.json"
rm -f "$CLI_EXPORT_META_CSV" "$CLI_EXPORT_META_PATH" "$CLI_EXPORT_META_JSON"
set +e
"$BIN" plugin logs-export --data-dir "$DATA_DIR" --format csv \
  --out "$CLI_EXPORT_META_CSV" --meta >/dev/null 2>&1
CLI_EXPORT_META_CODE=$?
set -e
check "$CLI_EXPORT_META_CODE" "0" "CLI logs-export --meta 退出码 0"
check "$(test -s "$CLI_EXPORT_META_CSV" && test -s "$CLI_EXPORT_META_PATH" && echo ok || echo missing)" \
  "ok" "CLI --meta（不带值）写 <out 去扩展名>.meta.json，两个文件都有内容"
check "$(python3 -c '
import json, sys
raw = open(sys.argv[1], "rb").read()
meta = json.load(open(sys.argv[2]))
# 表头那一行也算一条 CRLF 记录，所以数据行 = CRLF 数 - 1。
data_rows = raw.count(b"\r\n") - 1
ok = (
    meta["kind"] == "lumen.plugin-logs.export"
    and meta["version"] == 1
    and meta["format"] == "csv"
    and meta["count"] == data_rows
    and isinstance(meta["hasMore"], bool)
    and set(meta["filters"]) == {"session", "level", "since", "until", "plugin", "search", "limit"}
    and meta["file"]["name"] == sys.argv[3]
)
print("ok" if ok else json.dumps({"count": meta["count"], "dataRows": data_rows, "file": meta["file"]}, ensure_ascii=False))
' "$CLI_EXPORT_META_CSV" "$CLI_EXPORT_META_PATH" "$(basename "$CLI_EXPORT_META_CSV")")" \
  "ok" "meta 的 count == CSV 数据行数（不含表头），filters 七键齐全，file.name 是导出文件名"
CLI_EXPORT_META_SHA="$(sha256sum "$CLI_EXPORT_META_CSV" | cut -d' ' -f1)"
check "$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["file"]["sha256"])' \
  "$CLI_EXPORT_META_PATH")" \
  "$CLI_EXPORT_META_SHA" "meta 的 file.sha256 与 sha256sum 导出文件的结果逐字相同"
check "$(python3 -c 'import json,sys
m = json.load(open(sys.argv[1]))
print("ok" if m["file"]["bytes"] == len(open(sys.argv[2], "rb").read()) else m["file"]["bytes"])' \
  "$CLI_EXPORT_META_PATH" "$CLI_EXPORT_META_CSV")" \
  "ok" "meta 的 file.bytes 就是导出文件的字节数"
set +e
CLI_EXPORT_META_JSON_ERR=$("$BIN" plugin logs-export --data-dir "$DATA_DIR" --format json \
  --out - --meta 2>&1 >/dev/null)
CLI_EXPORT_META_JSON_CODE=$?
set -e
check "$CLI_EXPORT_META_JSON_CODE" "2" "CLI --format json --meta 是参数错误，退出码 2"
check "$(echo "$CLI_EXPORT_META_JSON_ERR" | grep -c 'csv' || true)" "1" \
  "该参数错误的 stderr 说明 meta 只对 csv 生效"
rm -f "$CLI_EXPORT_META_CSV" "$CLI_EXPORT_META_PATH"
EXPORT_META_JSON_HTTP=$(curl -sS -o "$DATA_DIR/export-meta-json.json" -w '%{http_code}' \
  "${AUTH[@]}" "$BASE/plugins/logs/export?meta=1&format=json")
check "$EXPORT_META_JSON_HTTP/$(json 'd["code"]' <"$DATA_DIR/export-meta-json.json")" \
  "400/bad_request" "HTTP ?meta=1&format=json 返回 400（meta 只对 csv 生效）"
EXPORT_META_HEADERS="$DATA_DIR/plugin-logs-export-meta.headers"
EXPORT_META_CSV="$DATA_DIR/plugin-logs-export-meta.csv"
curl -fsS "${AUTH[@]}" -D "$EXPORT_META_HEADERS" -o "$EXPORT_META_CSV" \
  "$BASE/plugins/logs/export?meta=1"
check "$(python3 -c '
import re, sys
head = open(sys.argv[1], "r", encoding="utf-8", errors="replace").read().lower()
print("ok" if re.search(r"x-lumen-meta-sha256: *[0-9a-f]{64}\r?\n", head) else head)
' "$EXPORT_META_HEADERS")" \
  "ok" "HTTP ?meta=1 的 CSV 响应带 x-lumen-meta-sha256（64 位十六进制）"
check "$(cmp -s "$EXPORT_META_CSV" "$EXPORT_CSV" && echo same || echo differs)" \
  "same" "meta=1 不改正文：与不带 meta 的那份 CSV 逐字节相同"
check "$(grep -ci 'x-lumen-meta-sha256' "$EXPORT_HEADERS" || true)" "0" \
  "缺省不带 x-lumen-meta-sha256（meta 是关的）"
# 按内容搜索（同样在 DELETE 之前做——搜的是同一张表）：
# 1) 单插件 `?search=` 只回命中行、`total` 吃搜索、`levels` 不吃（四张卡仍是全量）；
# 2) 大小写不敏感（`KV` 与 `kv` 同一批），`%` / `_` 按字面匹配（`search=%25` 一条都不该命中，
#    否则说明 `%` 被当成通配符送进了 LIKE）；
# 3) 聚合 `?search=` 与单插件同一份口径：明细只剩命中行、tally 吃搜索、`levels` 不吃；
# 4) CLI `--grep` 命中/不命中。
LOG_SEARCH_HIT=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/logdemo/logs?search=KV")
check "$(echo "$LOG_SEARCH_HIT" | json 'd["total"] == 1 and len(d["items"]) == 1 and "kv 写入被拒" in d["items"][0]["message"] and d["search"] == "KV" and d["searchTruncated"] is False and d["levels"]["info"] >= 1')" \
  "True" "单插件 search= 只回命中行，total 吃搜索，levels 不吃"
LOG_SEARCH_PCT=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/logdemo/logs?search=%25")
check "$(echo "$LOG_SEARCH_PCT" | json 'd["total"] == 0 and d["items"] == [] and d["levels"]["warn"] >= 1')" \
  "True" "search=%25（字面量 %）一条都不命中：通配符被转义了"
AGG_SEARCH=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/logs?search=kv")
AGG_SEARCH_UPPER=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/logs?search=KV")
# 基准 levels 要**当场再取**：导出会话那两条 fixture 是在 AGG_ALL 之后写的，
# 拿旧快照比会把「fixture 多了两行」误报成「levels 吃了 search」。
AGG_SEARCH_ALL=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/logs")
check "$(python3 -c '
import json, sys
hit, upper, allr = map(json.loads, sys.argv[1:4])
ok = (
    len(hit["items"]) == 1
    and all("kv" in e["message"].lower() for e in hit["items"])
    and [x["id"] for x in upper["items"]] == [x["id"] for x in hit["items"]]
    and [t["id"] for t in hit["plugins"]] == ["logdemo"]
    and sum(t["total"] for t in hit["plugins"]) == len(hit["items"])
    and hit["levels"] == allr["levels"]
)
print("ok" if ok else json.dumps({"hit": hit["items"], "upper": upper["items"], "plugins": hit["plugins"], "levels": hit["levels"], "all": allr["levels"]}, ensure_ascii=False))
' "$AGG_SEARCH" "$AGG_SEARCH_UPPER" "$AGG_SEARCH_ALL")" \
  "ok" "聚合 search= 只回命中行（大小写不敏感）；tally 吃搜索、levels 不吃"
check "$("$BIN" plugin logs logdemo --data-dir "$DATA_DIR" --grep 'kv 写入' 2>/dev/null | grep -c 'kv 写入被拒')" \
  "1" "CLI --grep 只回命中的那一行"
check "$("$BIN" plugin logs logdemo --data-dir "$DATA_DIR" --grep '没有这段文字' 2>/dev/null | grep -c 'kv 写入被拒' || true)" \
  "0" "CLI --grep 不命中时一行都没有"

# `--all`（一次导出当前筛选下的全部历史）：`until` 一窗一窗往前推、一窗一份文件。
# 造数：直接往 `plugin_logs` 里插 7 行（插件 id `logall`，和上面 `sync_conflicts`
# 那条同一个手法：服务在跑也照写）。**只插在这个位置**是有讲究的：放前面会让
# 「`levels` 不吃 search」那条断言（比的是插数之前取的那份 `levels`）当场变红。
# 用 `--plugin logall` 把它们隔离出来，于是「7 行」是个硬数字，不会被别的检查顺手
# 写进库里的日志搅乱；7 条时间戳互不相同（每毫秒一条），`--limit 3` 就正好切成
# 3+3+1——「同一毫秒跨两窗」那种情形由 unit test 钉（`millisecond_boundary_is_never_split`）。
# 五项各钉一件事：
# 1) 退出码 0 且真的分出 3 份；
# 2) 每份都是**完整** CSV：各有一行表头（拼起来才不会「中间又冒出一次表头」）；
# 3) 三份数据行合计 7、无重复无遗漏（message 里的唯一标记各出现一次）；
# 4) stderr 的汇总行把「3 份」「7 行」说清楚；
# 5) 两个参数错误：`--all --out -`（多份 CSV 拼到 stdout 会重复表头）与
#    `--all --meta <显式路径>`（多份没法共用一个路径）。
python3 - "$DATA_DIR" <<'PYALLLOGS'
import sqlite3, sys
db = sqlite3.connect(sys.argv[1] + "/lumen.db")
db.execute("DELETE FROM plugin_logs WHERE plugin_id = 'logall'")
rows = [
    ("al1", "2026-03-01T00:00:07.000Z", "翻页导出标记-01"),
    ("al2", "2026-03-01T00:00:06.000Z", "翻页导出标记-02"),
    ("al3", "2026-03-01T00:00:05.000Z", "翻页导出标记-03"),
    ("al4", "2026-03-01T00:00:04.000Z", "翻页导出标记-04"),
    ("al5", "2026-03-01T00:00:03.000Z", "翻页导出标记-05"),
    ("al6", "2026-03-01T00:00:02.000Z", "翻页导出标记-06"),
    ("al7", "2026-03-01T00:00:01.000Z", "翻页导出标记-07"),
]
# 用编号占位符把「时间戳进 at、标记进 message」写死：位置参数一错，`at` 里就会
# 装进中文标记，导出时游标推不动（那条路会明说「at 不是定长毫秒串」而不是转圈）。
db.executemany(
    "INSERT INTO plugin_logs (id, plugin_id, level, message, at, session_id)"
    " VALUES (?1, 'logall', 'info', ?3, ?2, NULL)",
    rows,
)
db.commit()
PYALLLOGS
CLI_ALL_PREFIX="/tmp/lumen-smoke-logs-all.$$"
rm -f "$CLI_ALL_PREFIX"-part*.csv "$CLI_ALL_PREFIX".csv
set +e
CLI_ALL_ERR=$("$BIN" plugin logs-export --data-dir "$DATA_DIR" --limit 3 --all \
  --plugin logall --out "$CLI_ALL_PREFIX.csv" 2>&1 >/dev/null)
CLI_ALL_CODE=$?
set -e
CLI_ALL_PARTS=$( { ls "$CLI_ALL_PREFIX"-part*.csv 2>/dev/null || true; } | wc -l)
CLI_ALL_PARTS=${CLI_ALL_PARTS// /}
check "$CLI_ALL_CODE/$CLI_ALL_PARTS" "0/3" \
  "CLI --all 退出码 0，且 7 行按 --limit 3 切成 3 份"
check "$(for f in "$CLI_ALL_PREFIX"-part*.csv; do grep -c 'at,plugin,level,session,message' "$f"; done | tr '\n' ' ')" \
  "1 1 1 " "每份 CSV 都自带表头（每份恰好 1 行，Excel 里能单独打开）"
check "$(python3 - "$CLI_ALL_PREFIX" <<'PYALLPARTS'
import glob, re, sys
parts = sorted(glob.glob(sys.argv[1] + "-part*.csv"))
per_part, marks = [], []
for path in parts:
    lines = [line for line in open(path, "rb").read().decode("utf-8-sig").split("\r\n") if line]
    per_part.append(len(lines) - 1)
    marks.extend(re.findall(r"翻页导出标记-0[1-7]", "\n".join(lines[1:])))
want = [f"翻页导出标记-0{i}" for i in range(1, 8)]
print(per_part, len(marks), sorted(marks) == want)
PYALLPARTS
)" "[3, 3, 1] 7 True" "三份数据行 3+3+1=7，且 7 个唯一标记各出现一次（不重不漏）"
check "$(echo "$CLI_ALL_ERR" | grep -c '3 份、7 行' || true)" "1" \
  "stderr 汇总行写明「3 份、7 行」"
set +e
CLI_ALL_STDOUT_ERR=$("$BIN" plugin logs-export --data-dir "$DATA_DIR" --limit 3 --all \
  --plugin logall --out - 2>&1 >/dev/null)
CLI_ALL_STDOUT_CODE=$?
CLI_ALL_META_ERR=$("$BIN" plugin logs-export --data-dir "$DATA_DIR" --limit 3 --all \
  --plugin logall --out "$CLI_ALL_PREFIX.one.csv" --meta "$CLI_ALL_PREFIX.meta.json" 2>&1 >/dev/null)
CLI_ALL_META_CODE=$?
set -e
check "$CLI_ALL_STDOUT_CODE/$CLI_ALL_META_CODE/$(echo "$CLI_ALL_STDOUT_ERR" | grep -c 'stdout' || true)" \
  "2/2/1" "CLI --all 的 --out - 与显式 --meta 都是参数错误（退出码 2，stderr 说明 stdout 装不下多份）"
rm -f "$CLI_ALL_PREFIX"-part*.csv "$CLI_ALL_PREFIX".one.csv "$CLI_ALL_PREFIX.meta.json"
python3 - "$DATA_DIR" <<'PYALLCLEAN'
import sqlite3, sys
db = sqlite3.connect(sys.argv[1] + "/lumen.db")
db.execute("DELETE FROM plugin_logs WHERE plugin_id = 'logall'")
db.commit()
PYALLCLEAN

curl -fsS "${AUTH[@]}" -X DELETE "$BASE/plugins/logdemo/logs" >/dev/null
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/logdemo/logs" | json 'd["total"] == 0 and d["entries"] == []')" \
  "True" "清空后日志为空"

# 插件清单体检：只读目录，不安装、不建库；接口与 CLI 共用同一套规则
check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/validate" -H 'content-type: application/json' \
  -d '{"dir":"plugins/cfgdemo"}' | json 'd["ok"] is True and all(i["level"] == "warning" for i in d["issues"])')" \
  "True" "插件清单体检：cfgdemo 只有警告"
check "$(curl -sS "${AUTH[@]}" -o /dev/null -w '%{http_code}' -X POST "$BASE/plugins/validate" \
  -H 'content-type: application/json' -d '{"dir":"plugins/absent-plugin"}')" "400" "体检不存在的目录 400"
check "$("$BIN" plugin validate "$CFG_DIR" 2>/dev/null | grep -c '工具')" "1" "CLI 插件清单体检"

# 插件市场：仓库索引 → 摘要/最低版本校验 → 安装
MKT_REPO="$DATA_DIR/market-repo"
mkdir -p "$MKT_REPO/hello" "$MKT_REPO/future" "$MKT_REPO/httpdemo"
cp "$PLUGIN_SRC/plugin.toml" "$PLUGIN_SRC/hello.wasm" "$MKT_REPO/hello/" 2>/dev/null || true
cp "$PLUGIN_SRC/page.html" "$MKT_REPO/hello/" 2>/dev/null || true
printf 'id = "future"\nname = "未来插件"\nversion = "9.0.0"\nmin_lumen = "99.0.0"\nwasm = "future.wasm"\n' > "$MKT_REPO/future/plugin.toml"
printf '\0asm\1\0\0\0' > "$MKT_REPO/future/future.wasm"
# 播种一个要联网的插件：市场条目必须把能力与页面摊在安装之前
printf 'id = "httpdemo"\nname = "联网演示"\nversion = "0.2.0"\nwasm = "httpdemo.wasm"\npermissions = ["http", "kv"]\n\n[[pages]]\nname = "overview"\ntitle = "概览"\nentry = "overview.html"\n\n[[hooks]]\nname = "tool.before"\n' > "$MKT_REPO/httpdemo/plugin.toml"
printf '\0asm\1\0\0\0' > "$MKT_REPO/httpdemo/httpdemo.wasm"
"$BIN" plugin index "$MKT_REPO" --name smoke-market --data-dir "$DATA_DIR" >/dev/null 2>&1
MKT_JSON="$(curl -fsS "${AUTH[@]}" "$BASE/plugins/market?repo=$MKT_REPO")"
printf '%s' "$MKT_JSON" | json 'all("permissions" in p for p in d["plugins"]) and any("pages" in p and p["pages"] for p in d["plugins"])' | grep -q 'True' && ok "市场条目带 permissions / pages 字段" || bad "市场条目缺 permissions / pages 字段"
printf '%s' "$MKT_JSON" | json 'any(p["id"] == "httpdemo" and "http" in p["permissions"] for p in d["plugins"])' | grep -q 'True' && ok "声明 http 的条目 permissions 含 http" || bad "http 能力没有进市场条目"
printf '%s' "$MKT_JSON" | grep -q '"compatible":false' && ok "市场标出最低版本不兼容" || bad "市场兼容标记异常"
curl -sS "${AUTH[@]}" -o /dev/null -w '%{http_code}' -X POST "$BASE/plugins/market/install" -H 'content-type: application/json' -d "{\"repo\":\"$MKT_REPO\",\"id\":\"future\"}" | grep -q '400' && ok "低版本插件被拒装" || bad "低版本插件没有被拒"
curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/market/install" -H 'content-type: application/json' -d "{\"repo\":\"$MKT_REPO\",\"id\":\"hello\"}" | grep -q '"id":"hello"' && ok "市场安装插件成功" || bad "市场安装失败"
curl -sS "${AUTH[@]}" -o /dev/null -w '%{http_code}' "$BASE/plugins/market?repo=/nonexistent" | grep -q '400' && ok "不存在的仓库 400" || bad "不存在的仓库未 400"

# 带依赖安装：GET /market/plan 先算账，withDependencies 时按计划顺序连带装。
# 用真 wasm（hello.wasm）造仓库：这条要真的装进宿主并在 /api/plugins 里出现。
say "带依赖安装"
PLAN_REPO="$DATA_DIR/market-plan"
rm -rf "$PLAN_REPO"
mkdir -p "$PLAN_REPO/base" "$PLAN_REPO/kit" "$PLAN_REPO/needy"
for plan_id in base kit needy; do
  cp "$PLUGIN_SRC/plugin.toml" "$PLUGIN_SRC/hello.wasm" "$PLUGIN_SRC/page.html" "$PLAN_REPO/$plan_id/" 2>/dev/null || true
done
python3 - "$PLAN_REPO" <<'PYPLAN'
import pathlib, sys
root = pathlib.Path(sys.argv[1])
# (名字, 版本, 追加的依赖段)：kit 欠 base >=0.2.0，needy 欠一个仓库里根本没有的 ghost
specs = {
    "base": ("基础插件", "0.3.0", ""),
    "kit": ("套件插件", "1.0.0", '\n[dependencies]\nbase = ">=0.2.0"\n'),
    "needy": ("缺依赖演示", "0.3.0", '\n[dependencies]\nghost = "*"\n'),
}
for plugin_id, (name, version, extra) in specs.items():
    path = root / plugin_id / "plugin.toml"
    lines = []
    header = True  # 只改清单头部：往下是 [[tools]]/[[pages]]，那里的 name 是工具名/页面名
    for line in path.read_text().splitlines():
        if line.startswith("["):
            header = False
        if header and line.startswith("id = "):
            line = f'id = "{plugin_id}"'
        elif header and line.startswith("name = "):
            line = f'name = "{name}"'
        elif header and line.startswith("version = "):
            line = f'version = "{version}"'
        lines.append(line)
    path.write_text("\n".join(lines) + extra + "\n")
PYPLAN
"$BIN" plugin index "$PLAN_REPO" --name smoke-market-plan --data-dir "$DATA_DIR" >/dev/null 2>&1
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/market/plan?repo=$PLAN_REPO&id=kit" | json '(d["order"], d["already"], d["blocked"]["reason"])')" \
  "(['base', 'kit'], [], None)" "market/plan 给出安装顺序：base → kit（没有挡路的）"
check "$(curl -sS "${AUTH[@]}" -X POST "$BASE/plugins/market/install" -H 'content-type: application/json' \
  -d "{\"repo\":\"$PLAN_REPO\",\"id\":\"needy\",\"withDependencies\":true}" | json '(d["code"], "仓库里没有" in d["error"])')" \
  "('bad_request', True)" "缺依赖时 withDependencies 安装 400 且文案含「仓库里没有」"
check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/market/install" -H 'content-type: application/json' \
  -d "{\"repo\":\"$PLAN_REPO\",\"id\":\"kit\",\"withDependencies\":true}" | json '(d["id"], d["installed"], d["already"])')" \
  "('kit', ['base', 'kit'], [])" "带依赖安装成功：installed 按顺序列出 base → kit"
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins" | json 'sorted(p["id"] for p in d if p["id"] in ("base", "kit"))')" \
  "['base', 'kit']" "装完后 /api/plugins 里 base 与 kit 都在"

# 一键升级：先按 0.1.0 装两个插件，再把仓库推到 0.2.0，dryRun 只算、真跑按依赖序升、坏摘要不中断。
say "一键升级"
UP_REPO="$DATA_DIR/market-upgrade"
rm -rf "$UP_REPO" && mkdir -p "$UP_REPO/alpha" "$UP_REPO/beta"
for up_id in alpha beta; do
  cp "$PLUGIN_SRC/plugin.toml" "$PLUGIN_SRC/hello.wasm" "$PLUGIN_SRC/page.html" "$UP_REPO/$up_id/" 2>/dev/null || true
done
# 只改清单头部（往下 [[tools]]/[[pages]] 里的 name 不动），再重建索引
up_seed() {
  python3 - "$UP_REPO" "$1" <<'PYUP'
import pathlib, sys
root, version = pathlib.Path(sys.argv[1]), sys.argv[2]
for plugin_id, name in (("alpha", "甲插件"), ("beta", "乙插件")):
    path = root / plugin_id / "plugin.toml"
    header, lines = True, []
    for line in path.read_text().splitlines():
        if line.startswith("["):
            header = False
        if header and line.startswith("id = "):
            line = f'id = "{plugin_id}"'
        elif header and line.startswith("name = "):
            line = f'name = "{name}"'
        elif header and line.startswith("version = "):
            line = f'version = "{version}"'
        lines.append(line)
    path.write_text("\n".join(lines) + "\n")
PYUP
  "$BIN" plugin index "$UP_REPO" --name smoke-upgrade --data-dir "$DATA_DIR" >/dev/null 2>&1
}
up_seed 0.1.0
for up_id in alpha beta; do
  curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/market/install" -H 'content-type: application/json' \
    -d "{\"repo\":\"$UP_REPO\",\"id\":\"$up_id\"}" >/dev/null
done
up_seed 0.2.0
UP_DRY="$(curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/market/upgrade-all" -H 'content-type: application/json' \
  -d "{\"repo\":\"$UP_REPO\",\"dryRun\":true}")"
check "$(printf '%s' "$UP_DRY" | json '(d["summary"]["candidates"], d["dryRun"], [i["toVersion"] for i in d["upgraded"]])')" \
  "(2, True, ['0.2.0', '0.2.0'])" "upgrade-all dryRun：2 个候选，都不装"
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins" | json 'sorted(p["version"] for p in d if p["id"] in ("alpha", "beta"))')" \
  "['0.1.0', '0.1.0']" "dryRun 之后本机版本不变"
check "$("$BIN" plugin market upgrade "$UP_REPO" --dry-run --data-dir "$DATA_DIR" 2>/dev/null | grep -c '可升级')" \
  "1" "CLI market upgrade --dry-run 输出含「可升级」"
check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/market/upgrade-all" -H 'content-type: application/json' \
  -d "{\"repo\":\"$UP_REPO\"}" | json '(d["summary"]["upgraded"], d["summary"]["failed"])')" \
  "(2, 0)" "真升级：两个都成功"
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/market?repo=$UP_REPO" | json 'sorted((p["installedVersion"], p["hasUpdate"]) for p in d["plugins"])')" \
  "[('0.2.0', False), ('0.2.0', False)]" "升级后 installedVersion 变成 0.2.0、hasUpdate 归位"
# 坏摘要：先按好文件建索引，再把 wasm 写坏——摘要对不上，只该这一个失败
up_seed 0.3.0
# 摘要只覆盖清单里 wasm 指向的那个文件（hello.wasm），所以坏的是它
printf 'not a wasm' > "$UP_REPO/beta/hello.wasm"
UP_BROKEN="$(curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/market/upgrade-all" -H 'content-type: application/json' \
  -d "{\"repo\":\"$UP_REPO\"}")"
check "$(printf '%s' "$UP_BROKEN" | json '(d["summary"]["candidates"], d["summary"]["upgraded"], d["summary"]["failed"], [i["ok"] for i in d["upgraded"]], any("摘要不匹配" in (i["error"] or "") for i in d["upgraded"]))')" \
  "(2, 1, 1, [True, False], True)" "坏摘要进 failed，另一个照常升级"
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins" | json 'sorted((p["id"], p["version"]) for p in d if p["id"] in ("alpha", "beta"))')" \
  "[('alpha', '0.3.0'), ('beta', '0.2.0')]" "失败一个不影响另一个：alpha 0.3.0、beta 留在 0.2.0"

# 插件签名链：keygen → index --sign → verify；改一个字节就失败；信任策略在安装口上裁决
say "插件签名"
SIG_KEYS="$DATA_DIR/signing-keys"
SIG_REPO="$DATA_DIR/market-signed"
rm -rf "$SIG_REPO" && mkdir -p "$SIG_REPO"
cp -R "$MKT_REPO/hello" "$SIG_REPO/hello"
"$BIN" plugin keygen --out "$SIG_KEYS" >/dev/null 2>&1
"$BIN" plugin index "$SIG_REPO" --name smoke-signed --sign "$SIG_KEYS/signing.key" --data-dir "$DATA_DIR" >/dev/null 2>&1
SIG_KEY_ID=$(cut -c1-16 "$SIG_KEYS/signing.pub")
# 注意：不能 `verify | grep -q`——grep 提前退出会让 verify 吃到 SIGPIPE，pipefail 下整条断言假失败
if SIG_VERIFY=$("$BIN" plugin verify "$SIG_REPO/index.json" --pub "$SIG_KEYS/signing.pub" 2>&1); then
  check "$(printf '%s' "$SIG_VERIFY" | grep -c "签名有效（keyId $SIG_KEY_ID")" "1" \
    "签名链：keygen → index --sign → verify 通过（keyId $SIG_KEY_ID）"
else
  bad "签名链验签失败：$SIG_VERIFY"
fi

TAMPERED="$DATA_DIR/index-tampered.json"
python3 - "$SIG_REPO/index.json" "$TAMPERED" <<'PYIN'
import json, pathlib, sys
data = json.loads(pathlib.Path(sys.argv[1]).read_text())
data["name"] = "tampered"
pathlib.Path(sys.argv[2]).write_text(json.dumps(data, ensure_ascii=False))
PYIN
if "$BIN" plugin verify "$TAMPERED" --pub "$SIG_KEYS/signing.pub" >/dev/null 2>&1; then
  bad "篡改索引后 verify 竟然通过了"
else
  check "$?" "1" "篡改索引后 verify 退出码 1"
fi

# 信任列表里塞一把无关公钥：签名看得到但不可信，安装必须 400 且文案提到「签名」
"$BIN" plugin keygen --out "$DATA_DIR/other-keys" >/dev/null 2>&1
OTHER_PUB=$(tr -d '\n' < "$DATA_DIR/other-keys/signing.pub")
curl -fsS "${AUTH[@]}" -X PATCH "$BASE/settings" -H 'content-type: application/json' \
  -d "{\"plugins\":{\"trustedKeys\":[\"$OTHER_PUB\"]}}" >/dev/null
check "$(curl -sS "${AUTH[@]}" -X POST "$BASE/plugins/market/install" -H 'content-type: application/json' \
  -d "{\"repo\":\"$SIG_REPO\",\"id\":\"hello\"}" | json '(d["code"], "签名" in d["error"])')" \
  "('bad_request', True)" "信任公钥不匹配：安装 400 且文案含「签名」"
curl -fsS "${AUTH[@]}" -X PATCH "$BASE/settings" -H 'content-type: application/json' -d '{"plugins":{"trustedKeys":[]}}' >/dev/null

# 升级语义：条目带已装版本与 hasUpdate；upgrade=true 才覆盖更高版本，降级一律 400
MKT_LOW="$DATA_DIR/market-low"
MKT_HIGH="$DATA_DIR/market-high"
for dir in "$MKT_LOW" "$MKT_HIGH"; do
  mkdir -p "$dir/updemo"
  cp "$PLUGIN_SRC/plugin.toml" "$PLUGIN_SRC/hello.wasm" "$PLUGIN_SRC/page.html" "$dir/updemo/" 2>/dev/null || true
  sed -i 's/^id = "hello"/id = "updemo"/' "$dir/updemo/plugin.toml"
done
# 同一份清单只改版本号：低版本 0.1.0 → 高版本 0.2.0
python3 - "$MKT_LOW/updemo/plugin.toml" 0.1.0 "$MKT_HIGH/updemo/plugin.toml" 0.2.0 <<'PY'
import pathlib, sys
for path, version in ((sys.argv[1], sys.argv[2]), (sys.argv[3], sys.argv[4])):
    file = pathlib.Path(path)
    lines = [f'version = "{version}"' if line.startswith('version = ') else line for line in file.read_text().splitlines()]
    file.write_text('\n'.join(lines) + '\n')
PY
"$BIN" plugin index "$MKT_LOW" --name smoke-market-low --data-dir "$DATA_DIR" >/dev/null 2>&1
"$BIN" plugin index "$MKT_HIGH" --name smoke-market-high --data-dir "$DATA_DIR" >/dev/null 2>&1
curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/market/install" -H 'content-type: application/json' -d "{\"repo\":\"$MKT_LOW\",\"id\":\"updemo\"}" >/dev/null 2>&1
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/market?repo=$MKT_HIGH" | json '[(p["installedVersion"], p["hasUpdate"]) for p in d["plugins"] if p["id"] == "updemo"][0]')" "('0.1.0', True)" "市场条目带已装版本与 hasUpdate"
check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/market/install" -H 'content-type: application/json' -d "{\"repo\":\"$MKT_HIGH\",\"id\":\"updemo\",\"upgrade\":true}" | json '(d["version"], d["upgradedFrom"])')" "('0.2.0', '0.1.0')" "upgrade=true 覆盖升级到 0.2.0"
check "$(curl -sS "${AUTH[@]}" -X POST "$BASE/plugins/market/install" -H 'content-type: application/json' -d "{\"repo\":\"$MKT_LOW\",\"id\":\"updemo\"}" | json '(d["code"], "不降级" in d["error"])')" "('bad_request', True)" "已装高版本再装低版本 400 不降级"
curl -sS "${AUTH[@]}" -o /dev/null -X DELETE "$BASE/plugins/updemo" || true

# 插件依赖（清单里的 [dependencies]）：装之前先看顺序；缺依赖不加载（状态 error），
# 但不影响改配置；CLI 能直接看依赖树。
say "插件依赖"
DEP_REPO="$DATA_DIR/market-deps"
rm -rf "$DEP_REPO"
mkdir -p "$DEP_REPO/base" "$DEP_REPO/web"
printf '\0asm\1\0\0\0' > "$DEP_REPO/base/base.wasm"
printf '\0asm\1\0\0\0' > "$DEP_REPO/web/web.wasm"
cat > "$DEP_REPO/base/plugin.toml" <<'TOML'
id = "base"
name = "基础插件"
version = "0.2.0"
wasm = "base.wasm"
TOML
cat > "$DEP_REPO/web/plugin.toml" <<'TOML'
id = "web"
name = "Web 插件"
version = "1.0.0"
wasm = "web.wasm"

[dependencies]
base = ">=0.2.0"
TOML
"$BIN" plugin index "$DEP_REPO" --name smoke-deps --data-dir "$DATA_DIR" >/dev/null 2>&1
check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/install-order" -H 'content-type: application/json' \
  -d "{\"repo\":\"$DEP_REPO\"}" | json '(isinstance(d["order"], list), d["order"], d["errors"])')" \
  "(True, ['base', 'web'], [])" "install-order 预览：先 base 后 web"

# 缺依赖的插件：列表里照样看得到，状态是 error、原因写在 lastError 里
NEEDY_DIR="$DATA_DIR/plugins/depneedy"
mkdir -p "$NEEDY_DIR"
printf '\0asm\1\0\0\0' > "$NEEDY_DIR/depneedy.wasm"
cat > "$NEEDY_DIR/plugin.toml" <<'TOML'
id = "depneedy"
name = "缺依赖演示"
version = "0.3.0"
wasm = "depneedy.wasm"

[dependencies]
ghost = "*"

[[config]]
key = "greeting"
kind = "string"
label = "问候语"
default = "hi"
TOML
curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/scan" >/dev/null
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins" | json 'next(((p["status"], "缺少依赖" in (p.get("lastError") or "")) for p in d if p["id"] == "depneedy"), None)')" \
  "('error', True)" "缺依赖的插件不加载并写明原因"
check "$(curl -fsS "${AUTH[@]}" -X PUT "$BASE/plugins/depneedy/config" -H 'content-type: application/json' \
  -d '{"values":{"greeting":"yo"}}' | json 'd["values"]["greeting"]')" "yo" "缺依赖不影响读写配置"
"$BIN" plugin deps depneedy --data-dir "$DATA_DIR" 2>/dev/null | grep -q 'ghost \*.*✗' \
  && ok "CLI 依赖树列出依赖并标未安装" || bad "CLI 依赖树没有列出依赖"

# 依赖图（环检测与可视化的数据源）：播种一对互相依赖的插件，接口要报环，
# 扫描时仍然 status=error——「两边都装了」不等于「装得起来」。
CYC_A="$DATA_DIR/plugins/cycle_a"
CYC_B="$DATA_DIR/plugins/cycle_b"
mkdir -p "$CYC_A" "$CYC_B"
printf '\0asm\1\0\0\0' > "$CYC_A/cycle_a.wasm"
printf '\0asm\1\0\0\0' > "$CYC_B/cycle_b.wasm"
printf 'id = "cycle_a"\nname = "环 A"\nversion = "1.0.0"\nwasm = "cycle_a.wasm"\n\n[dependencies]\ncycle_b = "*"\n' > "$CYC_A/plugin.toml"
printf 'id = "cycle_b"\nname = "环 B"\nversion = "1.0.0"\nwasm = "cycle_b.wasm"\n\n[dependencies]\ncycle_a = "*"\n' > "$CYC_B/plugin.toml"
curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/scan" >/dev/null
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/graph" | json '(all(k in d for k in ("nodes", "edges", "order", "cycles", "missing")), [c for c in d["cycles"] if "cycle_a" in c])')" \
  "(True, [['cycle_a', 'cycle_b', 'cycle_a']])" \
  "GET /plugins/graph 给出 nodes / edges / cycles，cycle_a 在环上"
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins" | json '[(p["status"], "检测到依赖环" in (p.get("lastError") or "")) for p in d if p["id"] in ("cycle_a", "cycle_b")]')" \
  "[('error', True), ('error', True)]" "成环的插件加载期仍是 error"

# 插件页面（借鉴 AstrBot plugin pages）：[[pages]] 声明 → 宿主用 sandbox iframe 提供
PAGE_PLUGIN="$DATA_DIR/plugins/pagedemo"
mkdir -p "$PAGE_PLUGIN"
if [[ -f "$PLUGIN_SRC/hello.wasm" ]]; then cp "$PLUGIN_SRC/hello.wasm" "$PAGE_PLUGIN/pagedemo.wasm"; else printf '\0asm\1\0\0\0' > "$PAGE_PLUGIN/pagedemo.wasm"; fi
cat > "$PAGE_PLUGIN/plugin.toml" <<'TOML'
id = "pagedemo"
name = "页面演示"
version = "0.1.0"
wasm = "pagedemo.wasm"

[[pages]]
name = "overview"
title = "示例页面"
entry = "page.html"
TOML
printf '<!doctype html><meta charset="utf-8"><p id="demo">hi from plugin</p>' > "$PAGE_PLUGIN/page.html"
curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/scan" >/dev/null
curl -fsS "${AUTH[@]}" "$BASE/plugins/pagedemo/pages" | grep -q '"entry":"page.html"' && ok "插件页面清单可读" || bad "插件页面清单异常"
curl -fsS "${AUTH[@]}" -D "$DATA_DIR/page.hdr" -o "$DATA_DIR/page.body" "$BASE/plugins/pagedemo/pages/overview"
grep -q 'hi from plugin' "$DATA_DIR/page.body" && grep -qi 'sandbox allow-scripts' "$DATA_DIR/page.hdr" && ok "插件页面带 CSP sandbox" || bad "插件页面缺少 CSP"
curl -sS "${AUTH[@]}" -o /dev/null -w '%{http_code}' "$BASE/plugins/pagedemo/pages/nope" | grep -q '404' && ok "未知插件页面 404" || bad "未知插件页面未 404"
curl -sS "${AUTH[@]}" -o /dev/null -w '%{http_code}' "$BASE/plugins/pagedemo/pages/overview" | grep -q '200' && ok "插件页面可访问" || bad "插件页面访问失败"

# 插件页面命令行：list 列声明、export 落盘、越界路径被拒
PAGE_TMP="$DATA_DIR/cli-page.html"
SYNC_PKG="$DATA_DIR/sync-state.b64"
"$BIN" plugin sync export --out "$SYNC_PKG" --data-dir "$DATA_DIR" >/dev/null 2>&1
check "$(base64 -d "$SYNC_PKG" 2>/dev/null | head -c 8)" "LMNSYNC2" "CLI 导出插件状态同步包"
check "$(grep -c 'sk-cli' "$SYNC_PKG")" "0" "同步包默认抹掉密钥"
# 只认 cfgdemo 那一行：同步包里的插件数量会随其他用例增减，数「配置」总行数会假失败
check "$("$BIN" plugin sync import "$SYNC_PKG" --dry-run --data-dir "$DATA_DIR" 2>/dev/null | grep -c 'cfgdemo.*配置')" "1" "CLI 导入同步包（试运行）"
check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sync/plugin-state/export" -H 'content-type: application/json' -d '{"includeSecrets":false}' | python3 -c 'import json,sys;d=json.load(sys.stdin);print(len(d["sealedBase64"])>100 and d["redacted"])' | grep -c 'api_key')" "1" "接口导出同步包并标注被抹字段"
# 配置历史随同步包走：includeHistory 导出 → 删一份快照 → 导入补回；预演不落盘
CFG_HIST_DIR="$DATA_DIR/plugin-config/history/cfgdemo"
HIST_EXPORT=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sync/plugin-state/export" -H 'content-type: application/json' -d '{"includeHistory":true}')
check "$(printf '%s' "$HIST_EXPORT" | json 'd["history"] >= 1')" "True" "接口导出同步包带配置历史"
HIST_SEALED=$(printf '%s' "$HIST_EXPORT" | json 'd["sealedBase64"]')
rm -f "$CFG_HIST_DIR/$(ls "$CFG_HIST_DIR" | sort | head -n1)"
HIST_IMPORT=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sync/plugin-state/import" -H 'content-type: application/json' -d "{\"sealedBase64\":\"$HIST_SEALED\",\"includeHistory\":true}")
check "$(printf '%s' "$HIST_IMPORT" | json 'd["historyEntries"] >= 1')" "True" "导入同步包补回配置历史"
rm -f "$CFG_HIST_DIR/$(ls "$CFG_HIST_DIR" | sort | head -n1)"
HIST_LEFT=$(ls "$CFG_HIST_DIR" | wc -l | tr -d ' ')
curl -fsS "${AUTH[@]}" -X POST "$BASE/sync/plugin-state/import" -H 'content-type: application/json' -d "{\"sealedBase64\":\"$HIST_SEALED\",\"includeHistory\":true,\"dryRun\":true}" >/dev/null
check "$(ls "$CFG_HIST_DIR" | wc -l | tr -d ' ')" "$HIST_LEFT" "带历史的导入预演不落盘"
# 插件状态覆盖 → 冲突 → 裁决（0.20.0）：覆盖本机配置时留一条 entity=plugin 的待裁决
curl -fsS "${AUTH[@]}" -X PUT "$BASE/plugins/cfgdemo/config" -H 'content-type: application/json' -d '{"values":{"mode":"fast"}}' >/dev/null
CONFLICT_PKG=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sync/plugin-state/export" -H 'content-type: application/json' -d '{"includeSecrets":false}' | json 'd["sealedBase64"]')
curl -fsS "${AUTH[@]}" -X PUT "$BASE/plugins/cfgdemo/config" -H 'content-type: application/json' -d '{"values":{"mode":"thorough"}}' >/dev/null
CONFLICTS_N=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sync/plugin-state/import" -H 'content-type: application/json' -d "{\"sealedBase64\":\"$CONFLICT_PKG\"}" | json 'd["conflicts"]')
check "$CONFLICTS_N" "1" "插件状态覆盖记下一条冲突"
CONFLICT_ID=$(curl -fsS "${AUTH[@]}" "$BASE/sync/conflicts?pendingOnly=true" | json 'next((c["id"] for c in d if c["entity"] == "plugin" and c["entityId"] == "cfgdemo"), "")')
check "$([[ -n "$CONFLICT_ID" ]] && echo 1 || echo 0)" "1" "冲突行带 entity=plugin"
check "$(curl -fsS "${AUTH[@]}" "$BASE/sync/conflicts?pendingOnly=true" | json 'next((c["remote"]["config"]["mode"] for c in d if c["entity"] == "plugin" and c["entityId"] == "cfgdemo"), "")')" "fast" "冲突里对方值是包里那份"
check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sync/conflicts/$CONFLICT_ID/apply" -H 'content-type: application/json' -d '{"resolution":"remote"}' | json 'd["resolution"]')" "remote" "裁决 remote 被记录"
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/cfgdemo/config" | json 'd["values"]["mode"]')" "fast" "裁决后配置回到包里那份"
check "$(curl -sS "${AUTH[@]}" -o /dev/null -w '%{http_code}' -X POST "$BASE/sync/conflicts/$CONFLICT_ID/apply" -H 'content-type: application/json' -d '{"resolution":"local"}')" "409" "已裁决的冲突再处理返回 409"
check "$("$BIN" plugin page list pagedemo --data-dir "$DATA_DIR" 2>/dev/null | grep -c 'overview')" "1" "CLI 列出插件页面"
"$BIN" plugin page export pagedemo overview --out "$PAGE_TMP" --data-dir "$DATA_DIR" >/dev/null 2>&1
check "$(grep -Eqi '<!doctype|E2E|page' "$PAGE_TMP" && echo 1 || echo 0)" "1" "CLI 导出插件页面"
PAGE_BAD_RC=0
PAGE_BAD="$("$BIN" plugin page export pagedemo ../lumen.db --out "$DATA_DIR/cli-page-bad.html" --data-dir "$DATA_DIR" 2>&1)" || PAGE_BAD_RC=$?
check "$(grep -q '页面' <<<"$PAGE_BAD" && [[ "$PAGE_BAD_RC" -ne 0 ]] && echo 1 || echo 0)" "1" "CLI 拒绝越界页面路径"

# 插件状态打包（启发自 DSH「补丁行 + 可回滚」）：导出启用与配置，导入只对齐已装插件
curl -fsS "${AUTH[@]}" -X PUT "$BASE/plugins/cfgdemo/config" -H 'content-type: application/json' -d '{"values":{"mode":"fast"}}' >/dev/null
BUNDLE_JSON=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/export")
grep -q '"format":"lumen-plugins/1"' <<<"$BUNDLE_JSON" && ok "导出 bundle 格式正确" || bad "导出格式异常"
grep -q '"id":"cfgdemo"' <<<"$BUNDLE_JSON" && ok "导出含已装插件" || bad "导出缺少插件"
grep -q 'sk-smoke' <<<"$BUNDLE_JSON" && bad "导出泄漏密钥" || ok "导出默认抹掉密钥"
grep -q '"redacted":\["api_key"\]' <<<"$BUNDLE_JSON" && ok "导出标注被抹掉的键" || bad "导出未标注 redacted"
curl -fsS "${AUTH[@]}" -X PUT "$BASE/plugins/cfgdemo/config" -H 'content-type: application/json' -d '{"values":{"mode":"thorough"}}' >/dev/null
curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/import" -H 'content-type: application/json' -d "{\"bundle\":$BUNDLE_JSON,\"dryRun\":true}" | grep -q '"dryRun":true' && ok "导入预演不落盘" || bad "导入预演异常"
curl -fsS "${AUTH[@]}" "$BASE/plugins/cfgdemo/config" | grep -q '"mode":"thorough"' && ok "预演确实没改配置" || bad "预演改了配置"
curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/import" -H 'content-type: application/json' -d "{\"bundle\":$BUNDLE_JSON}" | grep -q '"applied"' && ok "导入执行成功" || bad "导入失败"
curl -fsS "${AUTH[@]}" "$BASE/plugins/cfgdemo/config" | grep -q '"mode":"fast"' && ok "导入恢复了配置" || bad "导入没有恢复配置"
curl -sS "${AUTH[@]}" -X POST "$BASE/plugins/import" -H 'content-type: application/json' -d '{"bundle":{"format":"other/9","plugins":[]}}' | grep -q 'bundle 格式' && ok "未知 bundle 格式被拒" || bad "未知格式未被拒"

# 远程仓库：repo 是 http(s) 时，索引与插件文件都从网上取，摘要对不上就拒
REMOTE_PORT=7813
BAD_PORT=7814
python3 -m http.server "$REMOTE_PORT" --bind 127.0.0.1 --directory "$MKT_REPO" >"$DATA_DIR/http.log" 2>&1 &
HTTP_PID=$!
cp -r "$MKT_REPO" "$DATA_DIR/bad-repo"
python3 -c "import json,pathlib,sys; p=pathlib.Path(sys.argv[1]); d=json.loads(p.read_text()); [e.update(sha256='0'*64) for e in d['plugins'] if e['id']=='hello']; p.write_text(json.dumps(d))" "$DATA_DIR/bad-repo/index.json"
python3 -m http.server "$BAD_PORT" --bind 127.0.0.1 --directory "$DATA_DIR/bad-repo" >"$DATA_DIR/http-bad.log" 2>&1 &
BAD_PID=$!
sleep 1
curl -fsS "${AUTH[@]}" "$BASE/plugins/market?repo=http://127.0.0.1:$REMOTE_PORT" | grep -q '"compatible":false' && ok "远程仓库索引可读取" || bad "远程索引读取失败"
curl -fsS "${AUTH[@]}" -X POST "$BASE/plugins/market/install" -H 'content-type: application/json' -d "{\"repo\":\"http://127.0.0.1:$REMOTE_PORT\",\"id\":\"hello\"}" | grep -q '"id":"hello"' && ok "远程仓库安装成功" || bad "远程安装失败"
curl -fsS "${AUTH[@]}" "$BASE/plugins/hello/pages" | grep -q '"entry":"page.html"' && ok "远程安装带来插件页面" || bad "远程安装缺少页面"
curl -sS "${AUTH[@]}" -X POST "$BASE/plugins/market/install" -H 'content-type: application/json' -d "{\"repo\":\"http://127.0.0.1:$BAD_PORT\",\"id\":\"hello\"}" | grep -q '摘要不匹配' && ok "摘要不匹配被拒" || bad "摘要不匹配未被拒"
curl -sS "${AUTH[@]}" -o /dev/null -w '%{http_code}' "$BASE/plugins/market?repo=http://127.0.0.1:$REMOTE_PORT/nonexistent.json" | grep -q '400' && ok "远程索引缺失转 400" || bad "远程缺索引未失败"
CLI_DATA="$DATA_DIR/cli-remote"
check "$("$BIN" plugin install hello --repo "http://127.0.0.1:$REMOTE_PORT" --data-dir "$CLI_DATA" --yes 2>/dev/null | grep -c '已安装')" "1" "CLI 也能从远程仓库安装"
check "$("$BIN" plugin list --data-dir "$CLI_DATA" 2>/dev/null | grep -c 'hello')" "1" "CLI 远程安装后列表可见"
check "$("$BIN" plugin install hello --repo "http://127.0.0.1:$BAD_PORT" --data-dir "$CLI_DATA" --yes 2>&1 | grep -c '摘要不匹配')" "1" "CLI 远程安装同样校验摘要"

# ---------- 审批 ----------
say "工具审批（Ask / ReadOnly）"
# 0.56.0：GET /approvals 已删除（读待确认只剩收件箱）。旧路径必须**真的** 404——
# 不是 405（路由还在、只是方法不对），也不是空数组。
LEGACY_APPROVALS=$(curl -sS "${AUTH[@]}" -o "$DATA_DIR/legacy-approvals.json" -w '%{http_code}' "$BASE/approvals")
check "$LEGACY_APPROVALS/$(json 'd.get("code") == "not_found" and "items" not in d and "deprecated" not in d' <"$DATA_DIR/legacy-approvals.json")" \
  "404/True" "GET /approvals 已删除（404 not_found，不是 405 / 空数组）"
check "$(curl -fsS "${AUTH[@]}" "$BASE/approvals/inbox?source=tool" \
  | json 'd.get("source") == "tool" and isinstance(d.get("items"), list) and all(i.get("source") == "tool" for i in d["items"])')" \
  "True" "收件箱是唯一读路径（inbox?source=tool，items 只含工具审批）"
APPROVE_SSE="$DATA_DIR/approve.sse"
AID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' -d '{"title":"审批测试"}' | json 'd["id"]')
curl -sS -N --max-time 40 "${AUTH[@]}" -X POST "$BASE/sessions/$AID/messages" -H 'content-type: application/json' \
  -d '{"text":"跑个命令：echo lumen-approval","approvalMode":"ask"}' >"$APPROVE_SSE" 2>&1 &
CURL_PID=$!
REQ_ID=""
for _ in $(seq 1 50); do
  REQ_ID=$(curl -fsS "${AUTH[@]}" "$BASE/approvals/inbox?source=tool" | json '(d["items"][0]["id"] if d.get("items") else "")')
  [[ -n "$REQ_ID" ]] && break
  sleep 0.2
done
[[ -n "$REQ_ID" ]] && ok "Ask 模式挂起审批 $REQ_ID" || bad "没有等到审批请求"
if [[ -n "$REQ_ID" ]]; then
  curl -fsS "${AUTH[@]}" -X POST "$BASE/approvals/$REQ_ID" -H 'content-type: application/json' \
    -d '{"decision":"allow"}' | grep -q '"resolved":true' && ok "审批放行" || bad "审批放行失败"
fi
wait $CURL_PID 2>/dev/null || true
grep -q '"type":"approvalRequired"' "$APPROVE_SSE" && ok "SSE 下发 approvalRequired" || bad "SSE 缺少 approvalRequired"
grep -q '"type":"approvalResolved"' "$APPROVE_SSE" && ok "SSE 下发 approvalResolved" || bad "SSE 缺少 approvalResolved"
grep -q 'lumen-approval' "$APPROVE_SSE" && ok "命令真实执行（输出回传）" || bad "命令没有执行"
grep -q '"type":"turnFinished"' "$APPROVE_SSE" && ok "审批后回合正常收尾" || bad "回合未收尾"

# 两阶段写入：暂存 → 审批（带 diff）→ 提交
say "两阶段写入（暂存 → 审批 → 提交）"
WID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' -d '{"title":"写入测试"}' | json 'd["id"]')
WRITE_SSE="$DATA_DIR/write.sse"
curl -sS -N --max-time 40 "${AUTH[@]}" -X POST "$BASE/sessions/$WID/messages" -H 'content-type: application/json' \
  -d '{"text":"帮我写个文件 notes/smoke.md","approvalMode":"ask"}' >"$WRITE_SSE" 2>&1 &
CURL_PID=$!
WREQ_ID=""
for _ in $(seq 1 50); do
  WREQ_ID=$(curl -fsS "${AUTH[@]}" "$BASE/approvals/inbox?source=tool" | json '(d["items"][0]["id"] if d.get("items") else "")')
  [[ -n "$WREQ_ID" ]] && break
  sleep 0.2
done
[[ -n "$WREQ_ID" ]] && ok "写入前挂起审批" || bad "没有等到写入审批"
grep -q '"preview"' "$WRITE_SSE" && ok "审批请求带 diff 预览" || bad "审批请求缺少 preview"
grep -q 'stageId' "$WRITE_SSE" && ok "预览含 stageId" || bad "预览缺少 stageId"
DIFF_TEXT=$(python3 - "$WRITE_SSE" <<'PYEOF'
import json, sys
path = sys.argv[1]
diff = ""
for line in open(path, encoding="utf-8", errors="replace"):
    if not line.startswith("data: "):
        continue
    try:
        payload = json.loads(line[6:])
    except Exception:
        continue
    preview = payload.get("request", {}).get("preview")
    if preview and preview.get("diff"):
        diff = preview["diff"]
        break
plus = sum(1 for l in diff.splitlines() if l.startswith("+") and not l.startswith("+++"))
print(diff and f"plus={plus}" or "")
PYEOF
)
[[ "$DIFF_TEXT" == plus=* ]] && ok "预览含 unified diff（$DIFF_TEXT 行新增）" || bad "预览没有 diff 内容"
if [[ -n "$WREQ_ID" ]]; then
  curl -fsS "${AUTH[@]}" -X POST "$BASE/approvals/$WREQ_ID" -H 'content-type: application/json' \
    -d '{"decision":"allow"}' | grep -q '"resolved":true' && ok "写入审批放行" || bad "写入审批放行失败"
fi
wait $CURL_PID 2>/dev/null || true
if [[ -f "$DATA_DIR/workspace/notes/smoke.md" ]]; then
  ok "审批后文件已提交"
  grep -q 'Mock' "$DATA_DIR/workspace/notes/smoke.md" && ok "提交内容正确" || bad "提交内容不符"
else
  bad "文件没有落到工作区"
fi
grep -q '"kind":"committed"' "$WRITE_SSE" && ok "工具结果标记为 committed" || bad "工具结果没有 committed 标记"
STAGE_LEFT=$(ls -1 "$DATA_DIR/staging" 2>/dev/null | wc -l | tr -d ' ')
[[ "$STAGE_LEFT" == "0" ]] && ok "暂存目录已清理" || bad "暂存残留 $STAGE_LEFT 个文件"

RO_SSE="$DATA_DIR/readonly.sse"
RID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' -d '{"title":"只读测试"}' | json 'd["id"]')
curl -sS -N --max-time 40 "${AUTH[@]}" -X POST "$BASE/sessions/$RID/messages" -H 'content-type: application/json' \
  -d '{"text":"跑个命令：echo nope","approvalMode":"readonly"}' >"$RO_SSE" 2>&1
grep -q '"type":"toolFinished"' "$RO_SSE" && ok "ReadOnly 模式走到工具收尾事件" || bad "ReadOnly 模式缺少 toolFinished"
grep -q '"isError":true' "$RO_SSE" && ok "ReadOnly 拒绝执行写操作" || bad "ReadOnly 没有拒绝危险工具"
grep -qE '只读|审批模式|不允许' "$RO_SSE" && ok "拒绝原因已回传" || bad "没有说明拒绝原因"

curl -fsS "${AUTH[@]}" "$BASE/plugins" | grep -q '\[' && ok "插件列表可取" || bad "插件列表异常"

# ---------- 文件 ----------
say "文件"
# 缓存结构 / 用量统计 / 记忆节奏（里程碑 P）：前缀稳定、lifetime、合并与降频
say "缓存与记忆：lifetime 统计、模型发现、记忆合并与抽取节奏"

check "$(curl -fsS "${AUTH[@]}" "$BASE/stats?days=7" | json '"lifetime" in d and "cacheHitRate" in d["lifetime"]')" "True" "用量统计含 lifetime 累计"
check "$(curl -fsS "${AUTH[@]}" "$BASE/stats?days=7" | json 'd["requests"] >= 1')" "True" "用量事件已落库"
check "$(curl -fsS "${AUTH[@]}" "$BASE/settings" | json 'd["memoryExtractEvery"] == 4 and abs(d["memoryMinImportance"] - 0.45) < 0.001')" "True" "记忆节奏默认值"

MEM_A=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/memory" -H 'content-type: application/json' \
  -d '{"content":"电玩小子计划今天下午折腾服务器，部署 MiniMax H3 模型。","kind":"fact","importance":0.8}' | json 'd["id"]')
MEM_B=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/memory" -H 'content-type: application/json' \
  -d '{"content":"电玩小子 今天下午会折腾服务器，部署 Mini Max H3 模型。","kind":"fact","importance":0.7}' | json 'd["id"]')
check "$MEM_A" "$MEM_B" "近似记忆合并为同一条"
check "$(curl -fsS "${AUTH[@]}" "$BASE/memory/search?q=MiniMax&limit=10" | json 'len(d) >= 1')" "True" "合并后仍可检索"

if [[ -n "${REAL_PROVIDER:-}" ]]; then
  check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/providers/$REAL_PROVIDER/discover-models" -H 'content-type: application/json' -d '{}' | json 'd["count"] >= 1')" "True" "拉取远程模型列表"
else
  check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/providers/prov_mock/discover-models" -H 'content-type: application/json' -d '{}' | json 'd["count"] >= 1')" "True" "拉取模型列表（mock）"
fi
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X POST "$BASE/providers/prov_nope/discover-models" -H 'content-type: application/json' -d '{}')" "404" "未知提供商拉取模型返回 404"

printf 'lumen smoke' >"$DATA_DIR/note.txt"
FID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/files" -F "file=@$DATA_DIR/note.txt" | json 'd["id"]')
[[ "$FID" == f_* ]] && ok "上传 $FID" || bad "上传失败：$FID"
check "$(curl -fsS "${AUTH[@]}" "$BASE/files/$FID")" "lumen smoke" "下载内容一致"

# ---------- 统计 / 搜索 / 导出 ----------
say "统计、搜索、导出"
curl -fsS "${AUTH[@]}" "$BASE/stats?days=7" | grep -q '"cacheHitRate"' && ok "全局统计含缓存命中率" || bad "统计异常"
curl -fsS "${AUTH[@]}" "$BASE/sessions/$SID/stats" | grep -q '"requests"' && ok "会话统计" || bad "会话统计异常"
HITS=$(curl -fsS "${AUTH[@]}" "$BASE/search?q=%E5%87%A0%E7%82%B9" | json 'len(d)')
[[ "$HITS" -ge 1 ]] && ok "跨会话搜索命中 $HITS 条" || bad "搜索没有命中"
curl -fsS "${AUTH[@]}" "$BASE/sessions/$SID/export?format=markdown" | grep -q '几点' && ok "导出 markdown" || bad "导出异常"
FORK=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions/$SID/fork" -H 'content-type: application/json' -d '{}' | json 'd["id"]')
[[ "$FORK" == s_* ]] && ok "分叉会话 $FORK" || bad "分叉失败"
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/sessions/$FORK" >/dev/null && ok "删除分叉" || bad "删除分叉失败"

# ---------- 设置与 404 ----------
say "设置与错误处理"
curl -fsS "${AUTH[@]}" -X PATCH "$BASE/settings" -H 'content-type: application/json' \
  -d '{"theme":"dark","compactKeepRecent":8}' | grep -q '"compactKeepRecent":8' && ok "PATCH 设置生效" || bad "设置未生效"
CODE=$(curl -s -o "$DATA_DIR/404.json" -w '%{http_code}' "${AUTH[@]}" "$BASE/nope")
check "$CODE" "404" "未知接口返回 404"
grep -q '"code":"not_found"' "$DATA_DIR/404.json" && ok "404 是 JSON 错误体" || bad "404 不是 JSON 错误体"

# ---------- 会话预设 ----------
say "会话预设"
PRESET_PROV=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/providers" -H 'content-type: application/json' \
  -d '{"name":"预设演示提供商","kind":"open_ai","models":[{"id":"preset-demo-1","displayName":"Preset Demo 1"}]}' | json 'd["id"]')
[[ "$PRESET_PROV" == prov_* ]] && ok "建临时提供商 $PRESET_PROV" || bad "临时提供商创建失败：$PRESET_PROV"

P2=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/presets" -H 'content-type: application/json' \
  -d '{"name":"快速问答","temperature":0.2,"maxTokens":2048}' | json 'd["preset"]["id"]')
P1_BODY=$(printf '{"name":"深度研究","providerId":"%s","modelId":"preset-demo-1","allowedTools":["read_file","write_file"],"promptTemplate":"research-v3"}' "$PRESET_PROV")
P1_RESP=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/presets" -H 'content-type: application/json' -d "$P1_BODY")
P1=$(echo "$P1_RESP" | json 'd["preset"]["id"]')
[[ "$P1" == pres_* && "$P2" == pres_* ]] && ok "建两条预设（$P1 / $P2）" || bad "预设创建失败：$P1 / $P2"
# 模板名来自灰度实验，本机不认识也照存，只在 notice 里提示一句。
check "$(echo "$P1_RESP" | json 'd["notice"].startswith("已保存「深度研究」") and "未知" in d["notice"]')" \
  "True" "未知提示词模板只提示、不报错"

LIST=$(curl -fsS "${AUTH[@]}" "$BASE/presets")
# 排序改成「用过的在前、各自按最近使用」，两条都还没套用过，这里只对账集合与计数初值；
# 排序本身由后面的 useCount 断言与单元测试覆盖。
check "$(echo "$LIST" | json 'd["count"] == 2 and sorted(p["name"] for p in d["items"]) == ["快速问答","深度研究"] and all(p["useCount"] == 0 and p["lastUsedAt"] is None for p in d["items"])')" \
  "True" "GET /presets count 正确且新预设 useCount=0 / lastUsedAt=null"
check "$(echo "$LIST" | json '0 < d["items"][0]["temperature"] < 1')" "True" "列表保留各自采样参数"

CODE=$(curl -s -o "$DATA_DIR/preset-dup.json" -w '%{http_code}' "${AUTH[@]}" -X POST "$BASE/presets" \
  -H 'content-type: application/json' -d '{"name":"  快速问答  "}')
check "$CODE" "409" "重名预设（trim 后同名）返回 409"
grep -q '"code":"conflict"' "$DATA_DIR/preset-dup.json" && ok "409 带 code:conflict" || bad "409 缺 code:conflict"

# 改名：旧名不再指向它，但按 id 仍能读到新名字（“旧 id 验仍在”）。
RENAMED=$(curl -fsS "${AUTH[@]}" -X PATCH "$BASE/presets/$P1" -H 'content-type: application/json' \
  -d '{"name":"深度研究v2"}' | json 'd["preset"]["name"]')
check "$RENAMED" "深度研究v2" "PATCH 改名"
check "$(curl -fsS "${AUTH[@]}" "$BASE/presets/$P1" | json 'd["name"]')" "深度研究v2" "改名后按旧 id 仍读得到（新名字）"

# 套用到会话：物化人格 + 会话指针 + provider/model 落地。
PSID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"预设落地"}' | json 'd["id"]')
PROV_BEFORE=$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$PSID" | json 'd.get("providerId")')
# 先看后套：预览列出将改变的字段，且完全不落库（meta / updatedAt 都不动）。
PREVIEW=$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$PSID/preset/$P1/preview")
check "$(echo "$PREVIEW" | json 'len(d["changes"]) >= 2 and any(c["field"] == "modelId" for c in d["changes"])')" \
  "True" "预览列出将改变的字段（≥2 条，含 modelId）"
check "$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$PSID" | json '(d.get("meta") or {}).get("presetId")')" \
  "None" "预览不落库：会话 meta.presetId 仍为空"
CODE=$(curl -s -o "$DATA_DIR/preset-preview-missing.json" -w '%{http_code}' "${AUTH[@]}" \
  "$BASE/sessions/$PSID/preset/pres_nope/preview")
check "$CODE" "404" "预览不存在的预设 → 404"
APPLIED=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions/$PSID/preset" -H 'content-type: application/json' \
  -d "{\"presetId\":\"$P1\"}")
check "$(echo "$APPLIED" | json 'd["session"]["personaId"] == d["persona"]["id"] and d["persona"]["id"].startswith("preset:pres_")')" \
  "True" "套用后会话指向物化人格"
check "$(echo "$APPLIED" | json 'd["persona"]["name"] == "预设 · 深度研究v2"')" "True" "物化人格名「预设 · 深度研究v2」"
check "$(echo "$APPLIED" | json 'd["persona"]["allowedTools"] == ["read_file","write_file"]')" "True" "工具白名单落到人格上"
AFTER_PROV=$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$PSID" | json 'd["providerId"]')
[[ "$AFTER_PROV" == "$PRESET_PROV" && "$AFTER_PROV" != "$PROV_BEFORE" ]] \
  && ok "provider_id 变了：$PROV_BEFORE → $AFTER_PROV" || bad "provider_id 未变：$PROV_BEFORE → $AFTER_PROV"
check "$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$PSID" | json 'd["modelId"]')" "preset-demo-1" "model_id 来自预设"
check "$(echo "$APPLIED" | json 'd["notice"].startswith("已套用「深度研究v2」") and "模型 preset-demo-1" in d["notice"]')" \
  "True" "notice 说清改了哪几项"
check "$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$PSID" | json 'd["meta"].get("presetId")')" "$P1" "会话 meta 记下 presetId"
# 使用计数：真正落库的套用才 +1，并回填最近使用时间。
check "$(curl -fsS "${AUTH[@]}" "$BASE/presets/$P1" | json 'd["useCount"] == 1 and isinstance(d["lastUsedAt"], str) and d["lastUsedAt"].endswith("Z")')" \
  "True" "套用一次后 useCount=1 且 lastUsedAt 非空"

# 再套一次同一条预设：人格原地刷新，不新增人格。
PERSONA_COUNT=$(curl -fsS "${AUTH[@]}" "$BASE/personas" | json 'sum(1 for p in d if p["id"].startswith("preset:"))')
curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions/$PSID/preset" -H 'content-type: application/json' \
  -d "{\"presetId\":\"$P1\"}" >/dev/null
check "$(curl -fsS "${AUTH[@]}" "$BASE/personas" | json 'sum(1 for p in d if p["id"].startswith("preset:"))')" \
  "$PERSONA_COUNT" "重复套用只刷新人格、不新增"
check "$(curl -fsS "${AUTH[@]}" "$BASE/presets/$P1" | json 'd["useCount"]')" "2" "再套一次 useCount=2"

# 计数只记「真正落库的套用」：预览不增、撤销也不回退（计数是历史事实，不是会话状态）。
curl -fsS "${AUTH[@]}" "$BASE/sessions/$PSID/preset/$P1/preview" >"$DATA_DIR/preset-count-preview.json"
curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions/$PSID/preset/undo" >/dev/null
check "$(curl -fsS "${AUTH[@]}" "$BASE/presets/$P1" | json 'd["useCount"]')/$(cat "$DATA_DIR/preset-count-preview.json" | json 'd["notice"].startswith("将套用")')" \
  "2/True" "预览与撤销都不增计数（撤销后仍是 2）"

# --- 生命周期 1：新建会话时直接套用（与上面走同一段 apply_preset_to_session）---
NEWSID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d "{\"title\":\"预设直建\",\"presetId\":\"$P1\"}" | json 'd["id"]')
NEWSESSION=$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$NEWSID")
check "$(echo "$NEWSESSION" | json 'd["personaId"] == "preset:" + d["meta"].get("presetId","")')" \
  "True" "带 presetId 建会话：personaId 即 preset:<id>"
check "$(echo "$NEWSESSION" | json 'd["meta"].get("presetId")')" "$P1" "带 presetId 建会话：meta.presetId 落库"
check "$(echo "$NEWSESSION" | json 'd["modelId"]')" "preset-demo-1" "带 presetId 建会话：model 来自预设"

CODE=$(curl -s -o "$DATA_DIR/preset-missing.json" -w '%{http_code}' "${AUTH[@]}" -X POST "$BASE/sessions" \
  -H 'content-type: application/json' -d '{"title":"不该建出来","presetId":"pres_nope"}')
check "$CODE" "404" "presetId 不存在返回 404（不静默忽略）"
grep -q '"code":"not_found"' "$DATA_DIR/preset-missing.json" && ok "404 是 JSON not_found" \
  || bad "404 缺 not_found：$(cat "$DATA_DIR/preset-missing.json")"

# --- 生命周期 2：复制（名字自动加「副本」编号）---
COPY1=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/presets/$P1/duplicate")
COPY1_ID=$(echo "$COPY1" | json 'd["preset"]["id"]')
check "$(echo "$COPY1" | json 'd["preset"]["name"] == "深度研究v2 副本" and d["notice"] == "已复制为「深度研究v2 副本」"')" \
  "True" "复制得到「深度研究v2 副本」"
COPY2=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/presets/$P1/duplicate")
COPY2_ID=$(echo "$COPY2" | json 'd["preset"]["id"]')
check "$(echo "$COPY2" | json 'd["preset"]["name"] == "深度研究v2 副本 2"')" \
  "True" "再复制一次得到「深度研究v2 副本 2」"
# 复制只搬配方：不物化人格（人格数仍是刚才那个）。
check "$(curl -fsS "${AUTH[@]}" "$BASE/personas" | json 'sum(1 for p in d if p["id"].startswith("preset:"))')" \
  "$PERSONA_COUNT" "复制不物化人格"

# --- 生命周期 3：导出配方 ---
curl -sS -D "$DATA_DIR/preset-headers.txt" -o "$DATA_DIR/preset-export.json" "${AUTH[@]}" "$BASE/presets/$P1/export"
check "$(python3 -c 'import json,sys;d=json.load(open(sys.argv[1]));p=d["preset"];print(d["format"] == "lumen-preset/1" and "exportedAt" in d and "id" not in p and "createdAt" not in p and "updatedAt" not in p and p["name"] == "深度研究v2")' \
  "$DATA_DIR/preset-export.json")" "True" "导出是 lumen-preset/1 配方，且不含 id/时间戳"
grep -qi 'content-disposition: attachment; filename="lumen-preset-v2.json"' "$DATA_DIR/preset-headers.txt" \
  && ok "导出文件名 slug 只取 ASCII：lumen-preset-v2.json" || bad "导出 content-disposition 不对：$(tr -d '\r' <"$DATA_DIR/preset-headers.txt" | grep -i content-disposition)"

# --- 生命周期 4：导入（重名默认 409，renameOnConflict 改名成功，非法字段 400）---
CODE=$(curl -s -o "$DATA_DIR/preset-import-dup.json" -w '%{http_code}' "${AUTH[@]}" -X POST "$BASE/presets/import" \
  -H 'content-type: application/json' --data-binary @"$DATA_DIR/preset-export.json")
check "$CODE" "409" "导入重名默认 409"
IMPORT_BODY=$(python3 -c 'import json,sys;d=json.load(open(sys.argv[1]));d["renameOnConflict"]=True;print(json.dumps(d,ensure_ascii=False))' \
  "$DATA_DIR/preset-export.json")
IMPORTED=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/presets/import" -H 'content-type: application/json' --data-binary "$IMPORT_BODY")
IMPORTED_ID=$(echo "$IMPORTED" | json 'd["preset"]["id"]')
check "$(echo "$IMPORTED" | json 'd["renamed"] is True and d["preset"]["name"] == "深度研究v2 副本 3" and d["preset"]["id"].startswith("pres_")')" \
  "True" "renameOnConflict 导入成功且 renamed:true（「深度研究v2 副本 3」）"
CODE=$(curl -s -o "$DATA_DIR/preset-bad-temp.json" -w '%{http_code}' "${AUTH[@]}" -X POST "$BASE/presets/import" \
  -H 'content-type: application/json' -d '{"format":"lumen-preset/1","preset":{"name":"坏温度","temperature":9}}')
check "$CODE" "400" "导入非法温度返回 400"
grep -q 'temperature' "$DATA_DIR/preset-bad-temp.json" && ok "400 点名 temperature 字段" \
  || bad "400 没点名字段：$(cat "$DATA_DIR/preset-bad-temp.json")"

# --- 生命周期 5：撤销最近一次套用（只回退一步）---
# 留底 / 还原 / 没得撤三件事各一条；撤销只回退一步，所以冲突 409 的字段名交给
# 单元测试（preset_undo.rs）钉，冒烟只验「能撤」与「撤完就没得撤」。
say "撤销预设"
USID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"撤销一次"}' | json 'd["id"]')
UMODEL_BEFORE=$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$USID" | json 'json.dumps(d["modelId"])')
UAPPLIED=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions/$USID/preset" -H 'content-type: application/json' \
  -d "{\"presetId\":\"$P1\"}")
check "$(echo "$UAPPLIED" | json 'json.dumps(d["session"]["meta"]["presetUndo"]["before"]["modelId"])')" \
  "$UMODEL_BEFORE" "留底：presetUndo.before.modelId 与套用前一致"
curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions/$USID/preset/undo" >"$DATA_DIR/preset-undone.json"
check "$(cat "$DATA_DIR/preset-undone.json" | json 'json.dumps(d["session"]["modelId"]) + "/" + str((d["session"].get("meta") or {}).get("presetId") is None)')" \
  "$UMODEL_BEFORE/True" "撤销后 meta.presetId 不存在且 modelId 回到原值"
NSID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"没套过"}' | json 'd["id"]')
CODE=$(curl -s -o "$DATA_DIR/preset-undo-none.json" -w '%{http_code}' "${AUTH[@]}" \
  -X POST "$BASE/sessions/$NSID/preset/undo")
check "$CODE/$(grep -c '没有可撤销的预设套用' "$DATA_DIR/preset-undo-none.json" || true)" \
  "409/1" "没套过的会话撤销 → 409 且文案点明没有可撤销的套用"
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/sessions/$USID" >/dev/null
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/sessions/$NSID" >/dev/null

curl -fsS "${AUTH[@]}" -X DELETE "$BASE/sessions/$NEWSID" >/dev/null
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/presets/$COPY1_ID" >/dev/null
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/presets/$COPY2_ID" >/dev/null
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/presets/$IMPORTED_ID" >/dev/null

curl -fsS "${AUTH[@]}" -X DELETE "$BASE/presets/$P2" >/dev/null && ok "删除预设 $P2" || bad "删除预设失败"
CODE=$(curl -s -o "$DATA_DIR/preset-gone.json" -w '%{http_code}' "${AUTH[@]}" "$BASE/presets/$P2")
check "$CODE" "404" "删除后 GET 预设 404"
grep -q '"code":"not_found"' "$DATA_DIR/preset-gone.json" && ok "404 是 JSON not_found" || bad "404 缺 not_found"

curl -fsS "${AUTH[@]}" -X DELETE "$BASE/sessions/$PSID" >/dev/null
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/presets/$P1" >/dev/null
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/providers/$PRESET_PROV" >/dev/null

# ---------- 预设技能白名单（0.69.0） ----------
say "预设技能白名单"
curl -fsS "${AUTH[@]}" -X PUT "$BASE/skills/alpha-one" -H 'content-type: application/json' \
  -d '{"description":"白名单内的技能","body":"## 步骤\n1. 照做。"}' >/dev/null
curl -fsS "${AUTH[@]}" -X PUT "$BASE/skills/beta-two" -H 'content-type: application/json' \
  -d '{"description":"白名单外的技能","body":"## 步骤\n1. 不用。"}' >/dev/null
SP=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/presets" -H 'content-type: application/json' \
  -d '{"name":"技能白名单预设","skills":["alpha-one"]}' | json 'd["preset"]["id"]')
check "$(curl -fsS "${AUTH[@]}" "$BASE/presets/$SP" | json 'd["skills"]')" "['alpha-one']" "预设回读 skills 白名单"
SPSID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d "{\"title\":\"白名单会话\",\"presetId\":\"$SP\"}" | json 'd["id"]')
check "$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$SPSID" | json 'd["meta"]["skills"]')" "['alpha-one']" \
  "套用预设后会话 meta.skills 落库"
SLIST=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/tools/skill_list/call" -H 'content-type: application/json' \
  -d "{\"sessionId\":\"$SPSID\",\"arguments\":{}}")
check "$(echo "$SLIST" | json 'sorted(s["name"] for s in d["display"]["skills"]) == ["alpha-one"] and d["display"]["total"] >= 2 and d["display"]["matched"] == 1')" \
  "True" "skill_list 只列白名单内（total 全量、matched 过滤后）"
# 工具调用的 HTTP 契约是「200 + isError」，拒绝本身是 Error::bad_request。
DENIED=$(curl -sS "${AUTH[@]}" -X POST "$BASE/tools/skill_read/call" \
  -H 'content-type: application/json' \
  -d "{\"sessionId\":\"$SPSID\",\"arguments\":{\"name\":\"beta-two\"}}")
check "$(echo "$DENIED" | json 'd["isError"] is True and "不在本会话的技能白名单里" in d["content"]')" \
  "True" "白名单外 skill_read 被拒（200 + isError，文案含白名单）"
curl -fsS "${AUTH[@]}" -X PATCH "$BASE/presets/$SP" -H 'content-type: application/json' \
  -d '{"skills":[]}' >/dev/null
curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions/$SPSID/preset" -H 'content-type: application/json' \
  -d "{\"presetId\":\"$SP\"}" >/dev/null
check "$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$SPSID" | json '"skills" not in d["meta"]')" \
  "True" "skills 改空后重新套用：meta 移除 skills（不限）"
# 会话自己也能设白名单：与预设写同一个 meta.skills，后写覆盖先写。
check "$(curl -fsS "${AUTH[@]}" -X PATCH "$BASE/sessions/$SPSID" -H 'content-type: application/json' \
  -d '{"skills":["alpha-one"]}' | json 'd["meta"]["skills"]')" "['alpha-one']" \
  "PATCH 会话 skills：写进 meta.skills"
curl -fsS "${AUTH[@]}" -X PATCH "$BASE/sessions/$SPSID" -H 'content-type: application/json' \
  -d '{"skills":[]}' >/dev/null
check "$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$SPSID" | json '"skills" not in d["meta"]')" \
  "True" "PATCH 会话 skills:[]：meta 移除 skills 键（不限）"
CODE=$(curl -s -o "$DATA_DIR/session-skills-bad.json" -w '%{http_code}' "${AUTH[@]}" \
  -X PATCH "$BASE/sessions/$SPSID" -H 'content-type: application/json' -d '{"skills":["Bad-Name"]}')
check "$CODE" "400" "PATCH 会话 skills 非法名返回 400"
grep -q '技能名不合法' "$DATA_DIR/session-skills-bad.json" && ok "400 文案含「技能名不合法」" \
  || bad "400 文案不对：$(cat "$DATA_DIR/session-skills-bad.json")"
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/sessions/$SPSID" >/dev/null
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/presets/$SP" >/dev/null
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/skills/alpha-one" >/dev/null
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/skills/beta-two" >/dev/null

# ---------- 预设连同技能一起走（lumen-preset/2） ----------
say "预设连同技能一起走"
curl -fsS "${AUTH[@]}" -X PUT "$BASE/skills/bundle-one" -H 'content-type: application/json' \
  -d '{"description":"随预设打包的技能","body":"## 步骤\n1. 打包带走。"}' >/dev/null
BP=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/presets" -H 'content-type: application/json' \
  -d '{"name":"技能打包预设","skills":["bundle-one"]}' | json 'd["preset"]["id"]')
BUNDLE=$(curl -fsS "${AUTH[@]}" "$BASE/presets/$BP/export?withSkills=1")
check "$(echo "$BUNDLE" | json 'd["format"] == "lumen-preset/2" and len(d["skills"]) == 1 and d["skills"][0]["name"] == "bundle-one" and "打包带走" in d["skills"][0]["content"] and "skillsOmitted" not in d')" \
  "True" "带 withSkills 导出：format /2、skills 与白名单等长、正文在内"
# 导入 /2：本机已有 bundle-one，缺省 rename 落到 bundle-one-2，预设白名单跟着改。
IMPORT_BUNDLE=$(echo "$BUNDLE" | python3 -c 'import json,sys;d=json.load(sys.stdin);d["preset"]["name"]="技能打包导入";print(json.dumps(d,ensure_ascii=False))')
RENAMED=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/presets/import" -H 'content-type: application/json' --data-binary "$IMPORT_BUNDLE")
check "$(echo "$RENAMED" | json 'd["skills"]["renamed"] == 1 and d["skills"]["names"] == ["bundle-one-2"] and d["preset"]["skills"] == ["bundle-one-2"]')" \
  "True" "导入 rename：技能落地 bundle-one-2，预设白名单同步改"
SKIP_BODY=$(echo "$IMPORT_BUNDLE" | python3 -c 'import json,sys;d=json.load(sys.stdin);d["preset"]["name"]="技能跳过导入";d["skillConflict"]="skip";print(json.dumps(d,ensure_ascii=False))')
SKIPPED=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/presets/import" -H 'content-type: application/json' --data-binary "$SKIP_BODY")
check "$(echo "$SKIPPED" | json 'd["skills"]["skipped"] == 1 and d["skills"]["renamed"] == 0 and d["skills"]["names"] == ["bundle-one"]')" \
  "True" "导入 skip：跳过已存在的 bundle-one，计数单列"
OVER_BODY=$(echo "$IMPORT_BUNDLE" | python3 -c 'import json,sys;d=json.load(sys.stdin);d["preset"]["name"]="技能覆盖导入";d["skillConflict"]="overwrite";d["skills"][0]["content"]="## 覆盖后\n1. 新正文。";print(json.dumps(d,ensure_ascii=False))')
OVERWRITTEN=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/presets/import" -H 'content-type: application/json' --data-binary "$OVER_BODY")
check "$(echo "$OVERWRITTEN" | json 'd["skills"]["overwritten"] == 1 and d["skills"]["names"] == ["bundle-one"]')/$(curl -fsS "${AUTH[@]}" "$BASE/skills/bundle-one" | json '"覆盖后" in d["body"]')" \
  "True/True" "导入 overwrite：同名覆盖正文，白名单保持原名"
check "$(curl -fsS "${AUTH[@]}" "$BASE/presets/$BP/export" | json 'd["format"] == "lumen-preset/1" and "skills" not in d and "skillsOmitted" not in d')" \
  "True" "/1 兼容：不带 withSkills 的导出不变（无技能正文键）"
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/presets/$BP" >/dev/null
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/presets/$(echo "$RENAMED" | json 'd["preset"]["id"]')" >/dev/null
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/presets/$(echo "$SKIPPED" | json 'd["preset"]["id"]')" >/dev/null
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/presets/$(echo "$OVERWRITTEN" | json 'd["preset"]["id"]')" >/dev/null
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/skills/bundle-one" >/dev/null
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/skills/bundle-one-2" >/dev/null

# ---------- 插件市场定期检查（默认关闭；只出建议、不装、不落库） ----------
say "插件市场定期检查：只出建议"
LAST=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/market/upgrade-plan/last")
check "$(echo "$LAST" | json 'd["enabled"] is False and d["everyHours"] == 0 and d["checkedAt"] is None and d["nextCheckAt"] is None and d["sources"] == [] and d["summary"] == {"upgradable": 0, "blocked": 0, "sources": 0}')" \
  "True" "GET /plugins/market/upgrade-plan/last 默认形状：关闭、没跑过、空源列表"
CODE=$(curl -s -o "$DATA_DIR/interval-bad.json" -w '%{http_code}' "${AUTH[@]}" -X PATCH "$BASE/settings" \
  -H 'content-type: application/json' -d '{"plugins":{"autoUpgrade":{"checkEveryHours":999}}}')
check "$CODE" "400" "非法检查间隔（999 小时）返回 400"
grep -q '检查间隔只支持 0–168 小时' "$DATA_DIR/interval-bad.json" && ok "400 文案写明合法区间" \
  || bad "400 文案不对：$(cat "$DATA_DIR/interval-bad.json")"
check "$(curl -fsS "${AUTH[@]}" "$BASE/settings" | json 'd["plugins"]["autoUpgrade"].get("checkEveryHours") in (None, 0)')" \
  "True" "非法值没有写进设置（关着时这个键根本不出现）"
check "$(curl -fsS "${AUTH[@]}" -X PATCH "$BASE/settings" -H 'content-type: application/json' \
  -d '{"plugins":{"autoUpgrade":{"checkEveryHours":6}}}' | json 'd["plugins"]["autoUpgrade"]["checkEveryHours"]')" \
  "6" "合法检查间隔（每 6 小时）落盘"
check "$(curl -fsS "${AUTH[@]}" "$BASE/plugins/market/upgrade-plan/last" | json 'd["enabled"] and d["everyHours"] == 6 and d["checkedAt"] is None')" \
  "True" "last 跟着设置变成「开着、每 6 小时、还没跑过」"
# 还原成关闭：后面的用例不该被后台检查打扰。
curl -fsS "${AUTH[@]}" -X PATCH "$BASE/settings" -H 'content-type: application/json' \
  -d '{"plugins":{"autoUpgrade":{"checkEveryHours":0}}}' >/dev/null

# ---------- SPA ----------
say "内嵌前端"
CODE=$(curl -s -o "$DATA_DIR/index.html" -w '%{http_code}' "http://127.0.0.1:$PORT/")
check "$CODE" "200" "GET / 返回 SPA"
grep -qi '<div id="root"' "$DATA_DIR/index.html" && ok "index.html 含挂载点" || bad "index.html 异常"
CODE=$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$PORT/assets/missing-file.js")
check "$CODE" "404" "缺失静态资源返回 404（不回退 index.html）"

# ---------- MCP ----------
say "MCP 服务配置、发现与调用"
MCP_FIXTURE="$ROOT/crates/lumen-mcp/tests/fixtures/mcp_echo.py"
MCP_CONFIG=$(python3 -c 'import json,sys; print(json.dumps({"mcpServers":{"echo":{"command":sys.executable,"args":[sys.argv[1]]}}}))' "$MCP_FIXTURE")
curl -fsS "${AUTH[@]}" -X PUT "$BASE/mcp/config" -H 'content-type: application/json' \
  --data-binary "$MCP_CONFIG" >/dev/null
MCP_STATUS=""
for _ in $(seq 1 50); do
  MCP_STATUS=$(curl -fsS "${AUTH[@]}" "$BASE/mcp/servers" | json 'any(s["name"] == "echo" and s["status"] == "connected" and s["toolCount"] >= 1 for s in d)')
  [[ "$MCP_STATUS" == "True" ]] && break
  sleep 0.1
done
check "$MCP_STATUS" "True" "MCP echo 已连接且发现工具"
check "$(curl -fsS "${AUTH[@]}" "$BASE/tools" | json 'any(t["name"] == "mcp__echo__ping" and t["source"]["type"] == "mcp" for t in d)')" \
  "True" "工具注册表提供 MCP ping"
MCP_RESULT=$(curl -sS "${AUTH[@]}" -X POST "$BASE/tools/mcp__echo__ping/call" \
  -H 'content-type: application/json' -d '{"arguments":{}}' | json 'd.get("content") if d.get("isError") is False else d')
check "$MCP_RESULT" "pong" "MCP ping 返回 pong"
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X DELETE "$BASE/mcp/servers/echo")" \
  "204" "删除 MCP echo"
check "$(curl -fsS "${AUTH[@]}" "$BASE/tools" | json 'any(t["name"] == "mcp__echo__ping" for t in d)')" \
  "False" "删除后工具从注册表消失"

# ---------- 多智能体编排 ----------
say "编排：根会话、工作流、任务板与运行"
ROOT=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/teams/roots" -H 'content-type: application/json' \
  -d "{\"title\":\"冒烟编排\",\"workspaceDir\":\"$DATA_DIR/workspace\"}" | json 'd["id"]')
check "$([[ "$ROOT" == s_* ]] && echo yes)" "yes" "创建编排根会话"
WF=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/workflows" -H 'content-type: application/json' \
  -d "{\"rootSessionId\":\"$ROOT\",\"name\":\"冒烟流水线\",\"source\":\"export default async function () {}\"}" | json 'd["id"]')
check "$([[ -n "$WF" ]] && echo yes)" "yes" "创建工作流"
for title in 收集资料 整理结论; do
  curl -fsS "${AUTH[@]}" -X POST "$BASE/teams/tasks" -H 'content-type: application/json' \
    -d "{\"rootSessionId\":\"$ROOT\",\"title\":\"$title\",\"description\":\"$title\",\"writeScopes\":[]}" >/dev/null
done
check "$(curl -fsS "${AUTH[@]}" "$BASE/teams/tasks?root=$ROOT" | json 'len(d)')" "2" "任务板写入两个任务"
RID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/teams/runs" -H 'content-type: application/json' \
  -d "{\"rootSessionId\":\"$ROOT\",\"workflowId\":\"$WF\",\"maxRounds\":3,\"budgetMicrousd\":500000}" | json 'd["id"]')
check "$([[ -n "$RID" ]] && echo yes)" "yes" "创建编排运行"
curl -fsS -N "${AUTH[@]}" -X POST "$BASE/teams/runs/$RID/start" > "$DATA_DIR/teams.sse"
grep -q 'run_started' "$DATA_DIR/teams.sse" && ok "编排 SSE 有 run_started" || bad "编排 SSE 缺 run_started"
grep -q 'run_finished' "$DATA_DIR/teams.sse" && ok "编排 SSE 有 run_finished" || bad "编排 SSE 缺 run_finished"
RUN_VIEW=$(curl -fsS "${AUTH[@]}" "$BASE/teams/runs/$RID")
check "$(printf '%s' "$RUN_VIEW" | json 'd["run"]["status"]')" "completed" "运行跑完并置为 completed"
check "$(printf '%s' "$RUN_VIEW" | json 'd["tasks"]["completed"]')" "2" "两个任务都完成"
check "$(printf '%s' "$RUN_VIEW" | json '"budget" in d and "spentMicrousd" in d["budget"]')" "True" "运行详情含预算摘要"
check "$(curl -fsS "${AUTH[@]}" "$BASE/teams/runs/$RID/events" | json 'any(e["kind"] == "run_finished" for e in d["events"])')" "True" "运行事件持久化 run_finished"
check "$(curl -fsS "${AUTH[@]}" "$BASE/teammates?root=$ROOT" | json 'len(d) >= 1')" "True" "队友记录存在"
check "$(curl -fsS "${AUTH[@]}" "$BASE/sessions" | json 'all(s["id"] != "'"$ROOT"'" or True for s in d)')" "True" "内部会话不报错"

# ---------- 知识库 ----------
say "知识库：入库、分片、检索与统计"
DOC=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/documents" \
  -F "text=台风路径集合预报在 48 小时内更稳，超过 72 小时要看概率分布。" \
  -F "title=冒烟知识文档" -F "format=txt" | json 'd["id"]')
check "$([[ "$DOC" == doc_* ]] && echo yes)" "yes" "上传文本文档"
READY=""
for _ in $(seq 1 60); do
  READY=$(curl -fsS "${AUTH[@]}" "$BASE/documents/$DOC" | json 'd["status"] in ("ready", "degraded")')
  [[ "$READY" == "True" ]] && break
  sleep 0.15
done
check "$READY" "True" "文档索引完成"
check "$(curl -fsS "${AUTH[@]}" "$BASE/documents/$DOC/chunks" | json 'len(d) >= 1')" "True" "文档分片可读"
check "$(curl -fsS "${AUTH[@]}" "$BASE/knowledge/search?q=%E5%8F%B0%E9%A3%8E&topK=3" | json 'any(r["chunk"]["documentId"] == "'"$DOC"'" for r in d)')" "True" "混合检索命中该文档"
check "$(curl -fsS "${AUTH[@]}" "$BASE/knowledge/stats" | json 'd["documentCount"] >= 1 and d["embeddingCount"] >= 1')" "True" "知识统计含文档与向量"
DOC_DEL=$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X DELETE "$BASE/documents/$DOC")
check "$([[ "$DOC_DEL" == 200 || "$DOC_DEL" == 204 ]] && echo ok)" "ok" "删除文档（$DOC_DEL）"
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" "$BASE/documents/$DOC")" "404" "删除后文档 404"

# ---------- 成本与可靠性 ----------
say "成本与可靠性：路由、预算、Prompt、Trace"
RULE=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/routing-rules" -H 'content-type: application/json' \
  -d '{"name":"冒烟规则","enabled":true,"priority":10,"sessionId":null,"personaId":null,"taskTags":["smoke"],
       "minInputTokens":null,"maxInputTokens":null,"maxAttemptMicrousd":null,
       "strategy":{"primary":{"providerId":"prov_mock","modelId":"lumen-mock"},"fallbacks":[]}}' | json 'd["id"]')
check "$([[ "$RULE" == route_* ]] && echo yes)" "yes" "创建路由规则"
check "$(curl -fsS "${AUTH[@]}" "$BASE/routing-rules" | json 'any(r["id"] == "'"$RULE"'" for r in d)')" "True" "规则出现在列表"
check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/routing-rules/resolve" -H 'content-type: application/json' \
  -d '{"taskTags":["smoke"]}' | json 'd["rule"]["id"] == "'"$RULE"'" and d["candidates"][0]["modelId"] == "lumen-mock"')" "True" "规则解析命中主候选"
RULE_PATCH=$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X PATCH "$BASE/routing-rules/$RULE" \
  -H 'content-type: application/json' -d '{"priority":20,"enabled":false}')
check "$RULE_PATCH" "200" "更新规则"
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X DELETE "$BASE/routing-rules/$RULE")" "200" "删除规则"
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" "$BASE/routing-rules/$RULE")" "404" "删除后规则 404"

BUDGET=$(curl -fsS "${AUTH[@]}" -X PUT "$BASE/budgets/session" -H 'content-type: application/json' \
  -d '{"sessionId":"'"$SID"'","enabled":true,"limitUsd":2,"limitTokens":200000,"warnPercent":80,"action":"warn"}')
check "$(printf '%s' "$BUDGET" | json 'd["scope"] == "session" and d["limitMicrousd"] == 2000000')" "True" "写入会话预算（1 USD = 1e6 microUSD）"
check "$(curl -fsS "${AUTH[@]}" "$BASE/budgets?sessionId=$SID" | json 'len(d["items"]) >= 1')" "True" "预算列表含水位数"
check "$(curl -fsS "${AUTH[@]}" "$BASE/budgets?sessionId=$SID" | json 'any(i["scope"] == "session" and i["sessionId"] == "'"$SID"'" for i in d["items"])')" "True" "预算状态按会话可读"
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X PUT "$BASE/budgets/session" \
  -H 'content-type: application/json' -d '{"enabled":true}')" "400" "session 预算缺 sessionId 回 400"

curl -fsS "${AUTH[@]}" -X POST "$BASE/prompt-templates" -H 'content-type: application/json' \
  -d '{"name":"smoke-tpl","content":"你是 {{persona_name}}，今天是 {{today}}。请用中文回答。","variables":[{"name":"persona_name","kind":"string","required":false,"default":null},{"name":"today","kind":"string","required":false,"default":null}]}' > "$DATA_DIR/tpl.json"
TPL_V=$(json 'd["version"]' < "$DATA_DIR/tpl.json")
check "$([[ "${TPL_V:-0}" -ge 1 ]] 2>/dev/null && echo yes)" "yes" "创建模板版本（v$TPL_V）"
check "$(curl -fsS "${AUTH[@]}" "$BASE/prompt-templates/smoke-tpl/$TPL_V" | json 'd["name"] == "smoke-tpl"')" "True" "读取模板版本"
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X PATCH "$BASE/prompt-templates/smoke-tpl/$TPL_V" \
  -H 'content-type: application/json' -d '{"enabled":true}')" "200" "启用模板版本"
check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/prompt-templates/preview" -H 'content-type: application/json' \
  -d '{"name":"smoke-tpl","version":'"$TPL_V"',"vars":{},"sessionId":"'"$SID"'"}' | json '"今天" in d["rendered"]')" "True" "模板预览渲染系统变量"
check "$(curl -fsS "${AUTH[@]}" -X PUT "$BASE/prompt-templates/smoke-tpl/release" -H 'content-type: application/json' \
  -d '{"stableVersion":'"$TPL_V"',"canaryVersion":null,"canaryPercent":0,"expectedRevision":0}' | json 'str(d["stableVersion"]) == "'"$TPL_V"'" and d["revision"] == 1')" "True" "发布模板"
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X PUT "$BASE/prompt-templates/smoke-tpl/release" \
  -H 'content-type: application/json' -d '{"stableVersion":'"$TPL_V"',"canaryVersion":null,"canaryPercent":0,"expectedRevision":0}')" "409" "发布 revision 冲突回 409"
check "$(curl -fsS "${AUTH[@]}" -X PUT "$BASE/prompt-bindings/sessions/$SID" -H 'content-type: application/json' \
  -d '{"templateName":"smoke-tpl","version":null,"vars":{}}' | json 'd["templateName"] == "smoke-tpl"')" "True" "绑定会话模板"
check "$(curl -fsS "${AUTH[@]}" "$BASE/prompt-bindings?scope=sessions&id=$SID" | json 'len(d) == 1')" "True" "绑定列表按目标过滤"
check "$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$SID/system-prompt" | json '"你是 " in d["prompt"] and "smoke-tpl" not in d["prompt"]')" "True" "模板参与 system prompt 渲染"
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X DELETE "$BASE/prompt-bindings/sessions/$SID")" "200" "解绑模板"

check "$(curl -fsS "${AUTH[@]}" "$BASE/traces?sessionId=$SID&limit=10" | json '"items" in d')" "True" "Trace 列表可分页"
TRACE=$(curl -fsS "${AUTH[@]}" "$BASE/traces?sessionId=$SID&limit=1" | json 'd["items"][0]["id"] if d["items"] else ""')
check "$([[ -n "$TRACE" ]] && echo yes)" "yes" "存在本会话 trace"
check "$(curl -fsS "${AUTH[@]}" "$BASE/traces/$TRACE" | json '"trace" in d and "spans" in d and len(d["spans"]) >= 1')" "True" "Trace 详情含 span"
check "$(curl -fsS "${AUTH[@]}" "$BASE/traces/$TRACE" | json 'all(s["name"] in ("route","admit","backoff","dispatch","first_token","stream","settle","tool","compact","memory") for s in d["spans"])')" "True" "span 都在白名单内"
check "$(curl -fsS "${AUTH[@]}" "$BASE/stats/reliability?days=7" | json 'all(k in d for k in ("window","providers","turns","budgets","slowTraces"))')" "True" "可靠性统计字段齐全"
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" "$BASE/traces?status=nope")" "400" "非法 trace 状态回 400"
check "$(curl -fsS "${AUTH[@]}" "$BASE/provider-health" | json 'len(d) >= 1')" "True" "提供商健康列表"
check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/maintenance/recover" | json '"traces" in d and "health" in d and "inflight" in d')" "True" "维护恢复返回计数"
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" "$BASE/attempts/att_missing")" "404" "未知尝试 404"
check "$(curl -fsS "${AUTH[@]}" "$BASE/attempts?sessionId=$SID&limit=5" | json 'isinstance(d, list)')" "True" "尝试账本列表"


# ---------------------------------------------------------------------------
# 图片输入（里程碑 H）：内联图片能进请求体、非法类型与超量被拒
# ---------------------------------------------------------------------------
say "图片输入（内联 base64 校验）"
PNG_B64='iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAF/gH+2rVbAAAAAElFTkSuQmCC'
IMG_BODY=$(python3 - "$PNG_B64" <<'PYIMG'
import json, sys
b64 = sys.argv[1]
print(json.dumps({
    "text": "",
    "parts": [{"type": "image", "mime": "image/png", "data": "data:image/png;base64," + b64, "name": "dot.png"}],
}))
PYIMG
)
IMG_SSE=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions/$SID/messages" -H 'content-type: application/json' -d "$IMG_BODY")
check "$(printf '%s' "$IMG_SSE" | grep -c 'turnFinished')" "1" "带图消息被接受"
check "$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$SID/messages" | json 'any(p.get("type") == "image" for m in d for p in (m.get("parts") or []))')" "True" "图片 part 落库"
BAD_MIME=$(python3 - <<'PYBAD'
import json
print(json.dumps({"text": "", "parts": [{"type": "image", "mime": "image/svg+xml", "data": "data:image/svg+xml;base64,PHN2Zy8+", "name": "x.svg"}]}))
PYBAD
)
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X POST "$BASE/sessions/$SID/messages" -H 'content-type: application/json' -d "$BAD_MIME")" "400" "非法图片类型被拒"
MANY_IMGS=$(python3 - "$PNG_B64" <<'PYMANY'
import json, sys
b64 = sys.argv[1]
print(json.dumps({"text": "", "parts": [{"type": "image", "mime": "image/png", "data": "data:image/png;base64," + b64, "name": f"dot{i}.png"} for i in range(7)]}))
PYMANY
)
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X POST "$BASE/sessions/$SID/messages" -H 'content-type: application/json' -d "$MANY_IMGS")" "400" "超过 6 张图片被拒"

# ---------------------------------------------------------------------------
# 插件生态（里程碑 D）：仓库索引、校验、安装、列表、卸载
# ---------------------------------------------------------------------------
say "插件 CLI：索引、校验、安装、列表、卸载"
PLUGIN_DATA=$(mktemp -d)
check "$("$BIN" plugin index plugins --out "$PLUGIN_DATA/index.json" 2>/dev/null | grep -c '已生成索引')" "1" "CLI 生成仓库索引"
check "$(grep -c '"sha256"' "$PLUGIN_DATA/index.json")" "1" "索引含 wasm 摘要"
check "$("$BIN" plugin verify plugins/hello 2>/dev/null | grep -c 'hello_greet')" "1" "CLI 校验插件清单与工具"
cp -r plugins "$PLUGIN_DATA/repo"
check "$("$BIN" plugin install hello --repo "$PLUGIN_DATA/repo" --yes --data-dir "$PLUGIN_DATA/data" 2>/dev/null | grep -c '已安装')" "1" "CLI 从仓库安装插件"
check "$("$BIN" plugin list --json --data-dir "$PLUGIN_DATA/data" 2>/dev/null | json 'any(p["id"] == "hello" for p in d)')" "True" "CLI 列表含已装插件"
check "$("$BIN" plugin disable hello --data-dir "$PLUGIN_DATA/data" >/dev/null 2>&1; "$BIN" plugin list --data-dir "$PLUGIN_DATA/data" 2>/dev/null | grep -c '否')" "1" "CLI 停用后列表显示未启用"
check "$("$BIN" plugin remove hello --yes --data-dir "$PLUGIN_DATA/data" 2>/dev/null | grep -c '已卸载')" "1" "CLI 卸载插件"
rm -rf "$PLUGIN_DATA"

# ---------------------------------------------------------------------------
# 插件市场多仓库收藏：PATCH 设置 → 探测 → CLI 列表
# ---------------------------------------------------------------------------
say "插件市场：多仓库收藏与可达性"
MARKET_REPO="$DATA_DIR/smoke-market"
MARKET_MISSING="$DATA_DIR/smoke-market-missing"
rm -rf "$MARKET_REPO" "$MARKET_MISSING"
mkdir -p "$MARKET_REPO"
"$BIN" plugin index "$MARKET_REPO" --name "冒烟插件源" >/dev/null 2>&1 || bad "生成本地插件源索引失败"
REPO_BODY=$(python3 -c 'import json,sys; print(json.dumps({"plugins":{"marketRepos":[sys.argv[1],sys.argv[2]]}}))' "$MARKET_REPO" "$MARKET_MISSING")
curl -fsS "${AUTH[@]}" -X PATCH "$BASE/settings" -H 'content-type: application/json' -d "$REPO_BODY" >/dev/null
MARKET_REPOS=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/market/repos")
check "$(printf '%s' "$MARKET_REPOS" | json 'len(d["repos"]) == 2 and d["repos"][0]["reachable"] and d["repos"][0]["name"] == "冒烟插件源"')" \
  "True" "PATCH 保存两个仓库后探测返回两条，本地源可达"
check "$(printf '%s' "$MARKET_REPOS" | json 'd["repos"][1]["reachable"] is False and bool(d["repos"][1]["error"])')" \
  "True" "不存在的路径 reachable:false 且带 error"
CLI_REPOS=$("$BIN" plugin market repos --data-dir "$DATA_DIR" 2>/dev/null)
printf '%s' "$CLI_REPOS" | grep -q "冒烟插件源" && ok "CLI plugin market repos 输出含仓库名" || bad "CLI plugin market repos 未列出收藏仓库"
# 源健康巡检：summary 由服务端算，坏源只影响 reachable，不算进可达
MARKET_HEALTH=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/market/health")
check "$(printf '%s' "$MARKET_HEALTH" | json 'd["summary"]["total"] == 2 and len(d["repos"]) == 2')" \
  "True" "健康巡检：summary.total 等于收藏数"
check "$(printf '%s' "$MARKET_HEALTH" | json 'd["summary"]["reachable"] == 1 and d["repos"][1]["reachable"] is False')" \
  "True" "健康巡检：坏源不计入 reachable"
CLI_HEALTH=$("$BIN" plugin market health --data-dir "$DATA_DIR" 2>/dev/null)
if printf '%s' "$CLI_HEALTH" | grep -q '可达' && printf '%s' "$CLI_HEALTH" | grep -q '不可达'; then \
  ok "CLI plugin market health 输出含可达/不可达"; else bad "CLI plugin market health 未打印可达性"; fi

# ---------------------------------------------------------------------------
# 运行诊断（里程碑 G）：表规模、悬挂任务、体积与健康判据
# ---------------------------------------------------------------------------
DIAG=$(curl -fsS "${AUTH[@]}" "$BASE/diagnostics")
check "$(printf '%s' "$DIAG" | json 'd["counts"]["schemaVersion"] >= 4')" "True" "诊断：schema 版本"
check "$(printf '%s' "$DIAG" | json 'd["counts"]["sessions"] >= 3 and d["counts"]["messages"] > 0')" "True" "诊断：会话与消息计数"
check "$(printf '%s' "$DIAG" | json 'd["counts"]["contextBlocks"] >= 0 and d["counts"]["memories"] >= 1')" "True" "诊断：上下文块与记忆计数"
check "$(printf '%s' "$DIAG" | json 'd["storage"]["dbBytes"] > 0 and d["storage"]["dataDir"] != ""')" "True" "诊断：存储体积"
check "$(printf '%s' "$DIAG" | json 'd["integrations"]["tools"] >= 27 and d["integrations"]["plugins"] >= 0')" "True" "诊断：集成状态"
check "$(printf '%s' "$DIAG" | json '"residentBytes" in d["process"] and "threads" in d["process"]')" "True" "诊断：进程指标"
check "$(printf '%s' "$DIAG" | json 'd["counts"]["tracesRunning"] == 0 and d["counts"]["attemptsOpen"] == 0')" "True" "健康：无悬挂回合与尝试"
check "$(printf '%s' "$DIAG" | json 'd["counts"]["healthOpen"] == 0')" "True" "健康：无熔断中的提供商"
if [[ -n "$TOKEN" ]]; then
  check "$(curl -sS -o /dev/null -w '%{http_code}' "$BASE/diagnostics")" "401" "诊断端点需要令牌"
fi


# ---------------------------------------------------------------------------
# 协作与远程（里程碑 F）：配对、设备、同步包、冲突、远程票据
# ---------------------------------------------------------------------------
say "协作与远程：配对、设备、同步、远程工具"
PAIR=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/pair/codes" -H 'content-type: application/json' -d '{"ttlSecs":600}')
PAIR_CODE=$(printf '%s' "$PAIR" | json 'd["code"]')
check "$(printf '%s' "$PAIR_CODE" | wc -c | tr -d ' ')" "6" "配对码为 6 位"
PEER_HASH=$(python3 -c 'print("a"*64)')
CLAIM_BODY=$(python3 - "$PAIR_CODE" "$PEER_HASH" <<'PYCLAIM'
import json, sys
code, secret_hash = sys.argv[1], sys.argv[2]
print(json.dumps({
    "code": code,
    "name": "冒烟对端",
    "platform": "linux-x86_64",
    "secretHash": secret_hash,
    "baseUrl": "http://127.0.0.1:7899",
    "syncKey": "0123456789abcdef0123456789abcdef",
}))
PYCLAIM
)
GRANT=$(curl -fsS -X POST "$BASE/pair/claim" -H 'content-type: application/json' -d "$CLAIM_BODY")
PEER_ID=$(printf '%s' "$GRANT" | json 'd["deviceId"]')
check "$(printf '%s' "$GRANT" | json '"sync" in d["scopes"] and "remote_tools" in d["scopes"]')" "True" "claim 授予同步与远程能力"
check "$(curl -sS -o /dev/null -w '%{http_code}' -X POST "$BASE/pair/claim" -H 'content-type: application/json' -d "$CLAIM_BODY")" "409" "配对码不可重复使用"
check "$(curl -fsS "${AUTH[@]}" "$BASE/devices" | json 'len(d["devices"]) == 2 and d["pendingConflicts"] == 0')" "True" "设备列表含本机与对端"
check "$(curl -fsS "${AUTH[@]}" "$BASE/devices/self" | json 'd["device"]["role"] == "self" and d["serverUrl"].startswith("http")')" "True" "本机身份带角色与服务地址"
check "$(curl -fsS "${AUTH[@]}" -X PATCH "$BASE/devices/$PEER_ID" -H 'content-type: application/json' -d '{"name":"冒烟对端-改名"}' | json 'd["device"]["name"] == "冒烟对端-改名"')" "True" "设备改名"
check "$(curl -fsS "${AUTH[@]}" -X PUT "$BASE/devices/$PEER_ID/remote-tools" -H 'content-type: application/json' -d '{"tools":["time_now","fs_read"]}' | json 'd["remoteTools"] == ["fs_read","time_now"]')" "True" "设置对端远程工具"
check "$(curl -fsS "${AUTH[@]}" "$BASE/remote/tools" | json '"fs_read" in d["defaults"] and "time_now" in d["available"]')" "True" "远程工具清单"
check "$(curl -sS -o /dev/null -w '%{http_code}' -X POST "$BASE/remote/tools/time_now/call" -H 'content-type: application/json' -d '{"arguments":{}}')" "401" "无票据的远程调用被拒"
check "$(curl -fsS "${AUTH[@]}" "$BASE/sync/info" | json 'd["schema"] == 2 and len(d["secretFingerprint"]) == 12')" "True" "同步信息含指纹"
EXPORT=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sync/export" -H 'content-type: application/json' -d "{\"sessionId\":\"$SID\"}")
BUNDLE_ID=$(printf '%s' "$EXPORT" | json 'd["bundleId"]')
check "$(printf '%s' "$EXPORT" | json 'd["bytes"] > 100 and len(d["sha256"]) == 64')" "True" "导出同步包"
BUNDLE_B64=$(curl -fsS "${AUTH[@]}" "$BASE/sync/bundles/$BUNDLE_ID/download" | base64 -w0)
IMPORT_BODY=$(python3 - "$BUNDLE_B64" <<'PYIMP'
import json, sys
print(json.dumps({"bundleBase64": sys.argv[1]}))
PYIMP
)
IMPORTED=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sync/import" -H 'content-type: application/json' -d "$IMPORT_BODY")
IMPORT_SID=$(printf '%s' "$IMPORTED" | json 'd["sessionId"]')
check "$(printf '%s' "$IMPORTED" | json 'd["created"] and d["messages"] > 0 and len(d["sessionId"]) > 2')" "True" "导入同步包新建会话"
MERGE_BODY=$(python3 - "$BUNDLE_B64" "$IMPORT_SID" <<'PYMERGE'
import json, sys
print(json.dumps({"bundleBase64": sys.argv[1], "mergeInto": sys.argv[2]}))
PYMERGE
)
check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sync/import" -H 'content-type: application/json' -d "$MERGE_BODY" | json 'd["skipped"] > 0 and d["conflicts"] == 0')" "True" "重复导入全部跳过"
check "$(curl -fsS "${AUTH[@]}" "$BASE/sync/bundles?sessionId=$SID&limit=5" | json 'isinstance(d, list) and len(d) >= 1')" "True" "同步包列表"
check "$(curl -fsS "${AUTH[@]}" "$BASE/sync/conflicts?pendingOnly=true" | json 'isinstance(d, list)')" "True" "冲突列表"
CONFLICT_ID=$(python3 - "$DATA_DIR" "$SID" <<'PYCONFLICT'
import sqlite3, sys, uuid
db = sqlite3.connect(sys.argv[1] + "/lumen.db")
cid = "cf_" + uuid.uuid4().hex
db.execute(
    "INSERT INTO sync_conflicts (id, session_id, entity, entity_id, local_json, remote_json, resolution, created_at)"
    " VALUES (?,?,?,?,?,?, 'pending', '2026-11-28T00:00:00.000Z')",
    (cid, sys.argv[2], "message", "seq:2", '{"text":"本地"}', '{"text":"远端"}'),
)
db.commit()
print(cid)
PYCONFLICT
)
check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sync/conflicts/$CONFLICT_ID/resolve" -H 'content-type: application/json' -d '{"resolution":"dismissed"}' | json 'd["resolution"] == "dismissed"')" "True" "冲突可标记为忽略"
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X POST "$BASE/sync/conflicts/$CONFLICT_ID/resolve" -H 'content-type: application/json' -d '{"resolution":"bogus"}')" "400" "非法裁决被拒"
# 冲突历史清理（0.21.0）：计数、prune 只清 1 小时前、CLI 计数
STATS_BEFORE=$(curl -fsS "${AUTH[@]}" "$BASE/sync/conflicts/stats")
check "$(printf '%s' "$STATS_BEFORE" | json 'isinstance(d["pending"], int) and isinstance(d["resolved"], int)')" "True" "冲突计数含 pending/resolved"
PENDING_BEFORE=$(printf '%s' "$STATS_BEFORE" | json 'd["pending"]')
PRUNED=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sync/conflicts/prune" -H 'content-type: application/json' -d '{"olderThanDays":0}')
check "$(printf '%s' "$PRUNED" | PENDING_BEFORE="$PENDING_BEFORE" python3 -c 'import json,os,sys;d=json.load(sys.stdin);print(d["removed"] >= 0 and d["pending"] == int(os.environ["PENDING_BEFORE"]) and d["olderThanDays"] == 0 and d["dryRun"] is False)')" "True" "清理已裁决（removed ≥ 0，pending 不变）"
check "$("$BIN" plugin sync stats --data-dir "$DATA_DIR" 2>/dev/null | grep -c '待裁决')" "1" "CLI 冲突计数含「待裁决」"
check "$(curl -fsS "${AUTH[@]}" "$BASE/device-events?limit=10" | json 'isinstance(d, list) and len(d) >= 2')" "True" "设备审计事件"
check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/devices/$PEER_ID/revoke" | json 'd["device"]["revokedAt"] is not None')" "True" "撤销对端设备"
check "$(curl -fsS "${AUTH[@]}" "$BASE/devices" | json 'len(d["devices"]) == 1')" "True" "撤销后对端从列表消失"
SELF_ID=$(curl -fsS "${AUTH[@]}" "$BASE/devices/self" | json 'd["device"]["id"]')
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X DELETE "$BASE/devices/$SELF_ID")" "400" "本机身份不可删除"

# ---- 模型模态与能力模型 ----------------------------------------------------
check "$(curl -fsS "${AUTH[@]}" "$BASE/models" | json 'len(d) > 0 and "modality" in d[0]["spec"] and d[0]["spec"]["modality"] == "chat"')" "True" "模型清单带 modality"
check "$(curl -fsS "${AUTH[@]}" "$BASE/tools" | json 'any(t["name"] == "decision_ask" for t in d)')" "True" "内置决策工具已注册"
check "$(curl -fsS "${AUTH[@]}" -X PATCH "$BASE/settings" -H 'content-type: application/json' -d '{"capabilities":{"decision":{"providerId":"prov_smoke","modelId":"typesafe/jev-1.13"},"video":{"providerId":"prov_smoke","modelId":"veo-3.1"}}}' | json 'd["capabilities"]["decision"]["modelId"] == "typesafe/jev-1.13" and d["capabilities"]["video"]["modelId"] == "veo-3.1" and d["capabilities"]["music"] is None')" "True" "能力模型可绑定并保留空槽"
JEV=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/providers" -H 'content-type: application/json' -d '{"name":"Jev 冒烟","kind":"jev","models":[{"id":"typesafe/jev-1.13","displayName":"Jev 1.13","contextWindow":128000,"maxOutput":2048,"modality":"decision"}]}')
JEV_ID=$(printf '%s' "$JEV" | json 'd["id"]')
check "$(printf '%s' "$JEV" | json 'd["kind"] == "jev" and d["models"][0]["modality"] == "decision"')" "True" "Jev 提供商与决策模型落库"
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X POST "$BASE/providers/$JEV_ID/discover-models" -H 'content-type: application/json' -d '{}')" "200" "Jev 提供商可拉取（空清单）"
check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/providers/$JEV_ID/discover-models" -H 'content-type: application/json' -d '{}' | json 'd["count"] == 0')" "True" "Jev 无对话模型清单"
check "$(curl -fsS "${AUTH[@]}" -X PATCH "$BASE/settings" -H 'content-type: application/json' -d '{"capabilities":{"decision":null,"video":null}}' | json 'd["capabilities"]["decision"] is None')" "True" "能力模型可清空"
check "$(curl -fsS "${AUTH[@]}" -X DELETE "$BASE/providers/$JEV_ID" | json 'd["ok"]')" "True" "清理 Jev 提供商"

# ---- 生成类工具与技能库 ----------------------------------------------------
check "$(curl -fsS "${AUTH[@]}" "$BASE/tools" | json 'all(any(t["name"] == n for t in d) for n in ("image_generate","music_generate","video_generate","audio_generate","skill_list","skill_search","skill_read","skill_write","skill_delete","skill_draft","skill_drafts"))')" "True" "生成与技能工具已注册（含候选技能三件套）"
check "$(curl -fsS "${AUTH[@]}" "$BASE/tools" | json 'all(any(t["name"] == n and t["dangerous"] is False for t in d) for n in ("skill_search","skill_draft","skill_drafts"))')" "True" "候选技能工具不走审批（采纳权在人，不在 tools）"
check "$(curl -fsS "${AUTH[@]}" "$BASE/tools" | json '[t for t in d if t["name"] == "skill_delete"][0]["dangerous"]')" "False" "删除技能不再走审批（有 confirm 兜底）"
SKILL_ROOT=$(curl -fsS "${AUTH[@]}" "$BASE/skills" | json 'd["root"]')
check "$(printf '%s' "$SKILL_ROOT" | grep -q '/skills$' && echo True || echo False)" "True" "技能根目录"
check "$(curl -fsS "${AUTH[@]}" -X PUT "$BASE/skills/smoke-skill" -H 'content-type: application/json' -d '{"description":"冒烟用技能：描述里带冒号，验证引号转义","body":"## 步骤\n1. 读一遍。","allowedTools":"fs_read"}' | json 'd["skill"]["summary"]["name"] == "smoke-skill" and d["skill"]["body"].startswith("## 步骤")')" "True" "新建技能"
check "$(curl -fsS "${AUTH[@]}" "$BASE/skills?query=smoke" | json 'len(d["items"]) == 1 and d["items"][0]["description"].endswith("验证引号转义")')" "True" "技能可按名字过滤且描述完整"
check "$(curl -fsS "${AUTH[@]}" -X PATCH "$BASE/skills/smoke-skill" -H 'content-type: application/json' -d '{"enabled":false}' | json 'd["skill"]["summary"]["enabled"] is False and d["skill"]["body"].startswith("## 步骤")')" "True" "停用技能保留正文"
check "$(curl -fsS "${AUTH[@]}" "$BASE/skills?enabledOnly=true" | json 'all(item["enabled"] for item in d["items"])')" "True" "只看启用过滤"
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X PUT "$BASE/skills/Bad-Name" -H 'content-type: application/json' -d '{"body":"x"}')" "400" "非法技能名被拒"
check "$(curl -fsS "${AUTH[@]}" -X DELETE "$BASE/skills/smoke-skill" | json 'd["deleted"] == "smoke-skill"')" "True" "删除技能"
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" "$BASE/skills/smoke-skill")" "404" "删掉的技能读不到"

# ---------- 技能检索索引（0.79.0） ----------
say "技能检索索引"
# 空 q 是 400，不是「返回全部」；`/skills/search` 也必须先于 `/skills/{name}` 匹配。
check "$(curl -sS -o "$DATA_DIR/skills-search-empty.json" -w '%{http_code}' "${AUTH[@]}" "$BASE/skills/search?q=%20%20")" "400" "空 q 返回 400"
grep -q 'q 不能为空' "$DATA_DIR/skills-search-empty.json" && ok "400 文案含「q 不能为空」" \
  || bad "400 文案不对：$(cat "$DATA_DIR/skills-search-empty.json")"
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" "$BASE/skills/index")" "200" "GET /skills/index"
# 只在本段出现的两篇：一篇正文命中，一篇说明命中（说明命中应该排在前面）。
curl -fsS "${AUTH[@]}" -X PUT "$BASE/skills/search-body" -H 'content-type: application/json' \
  -d '{"description":"检索用：正文命中","body":"## 步骤\n1. 先跑构建流程再发版。"}' >/dev/null
curl -fsS "${AUTH[@]}" -X PUT "$BASE/skills/search-field" -H 'content-type: application/json' \
  -d '{"description":"构建流程说明","body":"## 步骤\n1. 这里没有那个词。"}' >/dev/null
SEARCH=$(curl -fsS "${AUTH[@]}" "$BASE/skills/search?q=%E6%9E%84%E5%BB%BA%E6%B5%81%E7%A8%8B&limit=5")
# 不复用数据目录里的其他技能：只要求这两篇都在，且说明命中排第一。
check "$(echo "$SEARCH" | json 'd["query"] == "构建流程" and d["total"] >= 2 and any(h["name"] == "search-body" for h in d["hits"]) and any(h["name"] == "search-field" for h in d["hits"]) and [h["name"] for h in d["hits"]].index("search-field") < [h["name"] for h in d["hits"]].index("search-body")')" \
  "True" "搜「构建流程」：两篇命中，说明命中排在正文命中之前"
check "$(echo "$SEARCH" | json 'all(set(h) == {"name","description","enabled","score","lines"} for h in d["hits"]) and isinstance(d["scanned"], int) and isinstance(d["refreshed"], int) and d["partial"] is False')" \
  "True" "search 响应字段齐全（query/total/scanned/refreshed/partial/hits）"
# 同字不同词：AND 语义下「构建脚本」不该命中「构建流程」。
check "$(curl -fsS "${AUTH[@]}" "$BASE/skills/search?q=%E6%9E%84%E5%BB%BA%E8%84%9A%E6%9C%AC" | json 'd["total"] == 0 and d["hits"] == []')" \
  "True" "搜「构建脚本」不命中「构建流程」"
# 索引体检：六个 camelCase 字段齐全，且 docs 跟着库走（别的段建过技能，不钉死条数）。
check "$(curl -fsS "${AUTH[@]}" "$BASE/skills/index" | json 'all(k in d for k in ("docs","tokens","postings","droppedDocs","droppedTokens","refreshed")) and d["docs"] >= 2 and d["tokens"] > 0 and d["postings"] > 0')" \
  "True" "GET /skills/index 字段齐全且 docs 覆盖刚建的两篇"
# 刚 refresh 过：再搜一次应是纯查表。
check "$(curl -fsS "${AUTH[@]}" "$BASE/skills/search?q=search-body" | json 'd["refreshed"] == 0 and d["total"] == 1')" \
  "True" "目录没变：refreshed 为 0（命中进程内缓存）"
# 改正文（字节数也变）：指纹刷新才会重读，新词立刻可搜。
curl -fsS "${AUTH[@]}" -X PUT "$BASE/skills/search-body" -H 'content-type: application/json' \
  -d '{"description":"检索用：正文命中","body":"## 步骤\n1. 先跑构建流程再发版，末尾补一句冒烟检查。"}' >/dev/null
REFRESHED=$(curl -fsS "${AUTH[@]}" "$BASE/skills/search?q=%E5%86%92%E7%83%9F%E6%A3%80%E6%9F%A5" | json 'd["refreshed"]')
check "$([ "${REFRESHED:-0}" -ge 1 ] && echo True || echo False)" "True" "改技能正文后 refreshed 变正面（实际 $REFRESHED）"
check "$(curl -fsS "${AUTH[@]}" "$BASE/skills/search?q=%E5%86%92%E7%83%9F%E6%A3%80%E6%9F%A5" | json 'd["refreshed"] == 0 and d["total"] == 1 and d["hits"][0]["name"] == "search-body"')" \
  "True" "新内容可搜，第二次又回 refreshed 0"
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/skills/search-body" >/dev/null
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/skills/search-field" >/dev/null

# ---------- 技能使用台账（0.80.0） ----------
say "技能使用台账"
# 只读接口：台账由程序写（提示词挑中 / 检索命中 / skill_read 成功），刻意没有 HTTP
# 写入口，所以 smoke 只断言「读的形状 + 参数校验」；写侧由 API 测试直接调 store。
check "$(curl -fsS "${AUTH[@]}" "$BASE/skills/usage" | json 'd["days"] == 7 and isinstance(d["since"], str) and all(k in d["totals"] for k in ("picked","searched","read","skills","gaps")) and isinstance(d["gaps"], list)')" \
  "True" "GET /skills/usage 缺省 7 天、since 与 totals 五键齐全、gaps 是数组"
check "$(curl -fsS "${AUTH[@]}" "$BASE/skills/usage?days=1" | json 'd["days"] == 1 and len(str(d["since"])) == 10')" \
  "True" "days=1 只看今天"
USAGE_BAD=$(curl -sS -o "$DATA_DIR/skills-usage-bad.json" -w '%{http_code}' "${AUTH[@]}" "$BASE/skills/usage?days=abc")
check "$USAGE_BAD" "400" "days 非整数返回 400"
grep -q 'days 必须是 1–365 的整数' "$DATA_DIR/skills-usage-bad.json" && ok "400 文案含「days 必须是 1–365 的整数」" \
  || bad "400 文案不对：$(cat "$DATA_DIR/skills-usage-bad.json")"
# 每条恰好八键：前端按固定列渲染，多一列少一列都算契约破坏（空台账时恒真）。
check "$(curl -fsS "${AUTH[@]}" "$BASE/skills/usage" | json 'isinstance(d["items"], list) and all(set(item) == {"skill","picked","searched","read","blocked","unread","lastAt","firstSeenAt"} for item in d["items"])')" \
  "True" "items 是数组且每条 8 键（含 blocked、派生 unread 与首见 firstSeenAt）"
# 复盘（0.81.0）：空台账的 gaps 必须是空数组（不是 null），totals.gaps/newcomers 为 0。
check "$(curl -fsS "${AUTH[@]}" "$BASE/skills/usage" | json 'd["gaps"] == [] and d["totals"]["gaps"] == 0 and d["totals"]["newcomers"] == 0')" \
  "True" "空台账 gaps 是空数组且 totals.gaps/newcomers 为 0"
# 写侧没有 HTTP 入口，只能直接对库插行。造一对缺口：
# - gap-smoke：今天才进首见表 → newcomer（「还没轮到」）
# - gap-stale：2020 年就登记过 → stale（「一直被跳过」）
python3 - "$DATA_DIR/lumen.db" <<'PYGAP'
import datetime, sqlite3, sys
day = datetime.datetime.now(datetime.timezone.utc).date().isoformat()
now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.000Z")
db = sqlite3.connect(sys.argv[1])
db.executemany(
    "INSERT INTO skill_usage_daily (day, skill, picked, searched, read, last_at)"
    " VALUES (?, ?, ?, 0, 0, '2026-01-01T00:00:00.000Z')",
    [(day, "gap-smoke", 3), (day, "gap-stale", 1)],
)
db.executemany(
    "INSERT INTO skill_registry (skill, first_seen_at, last_seen_at) VALUES (?, ?, ?)",
    [("gap-smoke", now, now), ("gap-stale", "2020-01-01T00:00:00.000Z", "2020-01-01T00:00:00.000Z")],
)
db.commit()
PYGAP
USAGE_GAP=$(curl -fsS "${AUTH[@]}" "$BASE/skills/usage")
check "$(printf '%s' "$USAGE_GAP" | json 'd["gaps"] == [{"skill":"gap-smoke","picked":3,"read":0,"gap":3,"kind":"newcomer","thinDescription":False},{"skill":"gap-stale","picked":1,"read":0,"gap":1,"kind":"stale","thinDescription":False}] and d["totals"]["gaps"] == 2 and d["totals"]["newcomers"] == 1 and d["totals"]["skills"] == 2')" \
  "True" "直插两条缺口后 gaps 按 gap 降序带 kind、totals.gaps=2/newcomers=1"
check "$(printf '%s' "$USAGE_GAP" | json 'len(d["gaps"]) == 2 and all(g["kind"] in ("newcomer","stale") for g in d["gaps"])')" \
  "True" "gaps[].kind 存在且取值在 newcomer/stale 内"
check "$(printf '%s' "$USAGE_GAP" | json 'isinstance(d["totals"]["newcomers"], int)')" \
  "True" "totals.newcomers 是整数"
check "$(printf '%s' "$USAGE_GAP" | json 'any(i["skill"] == "gap-smoke" and i["unread"] == i["picked"] - i["read"] == 3 for i in d["items"])')" \
  "True" "items 里 unread 等于 picked-read（3-0）"
check "$("$BIN" skill usage --data-dir "$DATA_DIR" 2>/dev/null | grep -c '新来的 1 个（窗口内才出现，还没轮到）：gap-smoke(3)')" \
  "1" "lumen skill usage 人读版打出「新来的」段"
check "$("$BIN" skill usage --data-dir "$DATA_DIR" 2>/dev/null | grep -c '一直被跳过的 1 个：gap-stale(1)')" \
  "1" "lumen skill usage 人读版把老技能放进「一直被跳过」段"

# 0.84.0：描述太短是复盘里的一个**已知原因**——同一把 12 字尺子（0.83.0 的
# thinDescription），这里由服务端一次性从技能库算出，落到每条 gap 上。
# 造一个只有两个字的技能进复盘：它自己的 gap 是 2（gap-smoke 3 / gap-thin 2 / gap-stale 1）。
mkdir -p "$DATA_DIR/skills/gap-thin"
printf '%s\n' '---' 'name: gap-thin' 'description: 起草' '---' '' '正文' >"$DATA_DIR/skills/gap-thin/SKILL.md"
python3 - "$DATA_DIR/lumen.db" <<'PYTHIN'
import datetime, sqlite3, sys
day = datetime.datetime.now(datetime.timezone.utc).date().isoformat()
now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.000Z")
db = sqlite3.connect(sys.argv[1])
db.execute(
    "INSERT INTO skill_usage_daily (day, skill, picked, searched, read, last_at)"
    " VALUES (?, 'gap-thin', 2, 0, 0, '2026-01-01T00:00:00.000Z')",
    (day,),
)
db.execute(
    "INSERT INTO skill_registry (skill, first_seen_at, last_seen_at) VALUES ('gap-thin', ?, ?)",
    (now, now),
)
db.commit()
PYTHIN
USAGE_THIN=$(curl -fsS "${AUTH[@]}" "$BASE/skills/usage")
check "$(printf '%s' "$USAGE_THIN" | json 'next(g["thinDescription"] for g in d["gaps"] if g["skill"] == "gap-thin") is True and all(g["thinDescription"] is False for g in d["gaps"] if g["skill"] != "gap-thin")')" \
  "True" "薄描述技能进 gap 时 gaps[].thinDescription 为 true，其余技能为 false"
check "$(printf '%s' "$USAGE_THIN" | json 'd["totals"]["thinGaps"] == 1 and d["totals"]["gaps"] >= d["totals"]["thinGaps"]')" \
  "True" "totals.thinGaps 数全部 gap 里的薄描述（这里 1，且不超过 gaps）"

# 0.85.0：薄但缺口小的技能排在 20 条之外，页面上就是「不存在」。`thinOnly=1` 只换名单
# （只留薄缺口，上限放到 50 条），`totals` 是分母、不跟着视图走 —— 断言各钉一头。
USAGE_ONLY_THIN=$(curl -fsS "${AUTH[@]}" "$BASE/skills/usage?days=7&thinOnly=1")
check "$(printf '%s' "$USAGE_ONLY_THIN" | json '[g["skill"] for g in d["gaps"]] == ["gap-thin"] and d["thinOnly"] is True')" \
  "True" "thinOnly=1 只回薄缺口（gap-smoke/gap-stale 被滤掉）并回显 thinOnly"
check "$(printf '%s' "$USAGE_ONLY_THIN" | json 'd["totals"]["gaps"] == 3 and d["totals"]["thinGaps"] == 1')" \
  "True" "thinOnly=1 时 totals.gaps 仍是 3、totals.thinGaps 仍是 1（分母不跟着筛）"
USAGE_ONLY_TOTALS=$(printf '%s' "$USAGE_ONLY_THIN" | json 'json.dumps(d["totals"], sort_keys=True)')
check "$USAGE_ONLY_TOTALS" "$(printf '%s' "$USAGE_THIN" | json 'json.dumps(d["totals"], sort_keys=True)')" \
  "thinOnly=1 与不筛的 totals 逐字相同（整对象相等，新增字段也不会漏比）"
USAGE_ONLY_BAD=$(curl -sS -o "$DATA_DIR/skills-usage-thin-bad.json" -w '%{http_code}' "${AUTH[@]}" "$BASE/skills/usage?thinOnly=yes")
check "$USAGE_ONLY_BAD" "400" "thinOnly 非 1/0 返回 400"
grep -q 'thinOnly 只能是 1 / 0 / true / false' "$DATA_DIR/skills-usage-thin-bad.json" && ok "400 文案含四个合法字面量" \
  || bad "400 文案不对：$(cat "$DATA_DIR/skills-usage-thin-bad.json")"

# 0.86.0：名单能翻页。台账只有 3 条 gap，`limit=2` 正好切成 2 + 1 —— 用「两页拼起来
# 等于不分页」和「越界回空不是 400」两头夹住分页逻辑，再钉一条参数校验的文案。
USAGE_PAGE_ONE=$(curl -fsS "${AUTH[@]}" "$BASE/skills/usage?days=7&limit=2&offset=0")
USAGE_PAGE_TWO=$(curl -fsS "${AUTH[@]}" "$BASE/skills/usage?days=7&limit=2&offset=2")
USAGE_PAGED_OK=$(python3 - "$USAGE_PAGE_ONE" "$USAGE_PAGE_TWO" "$USAGE_THIN" <<'PY'
import json, sys

one, two, whole = (json.loads(body) for body in sys.argv[1:4])
paged = [gap["skill"] for gap in one["gaps"] + two["gaps"]]
print(paged == [gap["skill"] for gap in whole["gaps"]] and one["hasMore"] is True)
PY
)
check "$USAGE_PAGED_OK" "True" \
  "limit=2 的 offset=0 / offset=2 两页拼起来 = 不分页的整份名单（第一页 hasMore=true）"
check "$(printf '%s' "$USAGE_PAGE_TWO" | json 'd["hasMore"] is False and d["offset"] == 2 and d["limit"] == 2 and d["matched"] == 3')" \
  "True" "最后一页（offset=2）hasMore=false，limit/offset/matched 原样回显"
check "$(curl -fsS "${AUTH[@]}" "$BASE/skills/usage?days=7&limit=2&offset=30" | json 'd["gaps"] == [] and d["hasMore"] is False and d["matched"] == 3')" \
  "True" "越界 offset=30 回空数组 + hasMore=false，仍是 200（matched 说一共 3 条）"
USAGE_PAGE_BAD=$(curl -sS -o "$DATA_DIR/skills-usage-page-bad.json" -w '%{http_code}' "${AUTH[@]}" "$BASE/skills/usage?limit=0")
check "$USAGE_PAGE_BAD" "400" "limit=0 返回 400（分页参数不静默兜底）"
grep -q 'limit 必须是 1–200 的整数' "$DATA_DIR/skills-usage-page-bad.json" && ok "400 文案是「limit 必须是 1–200 的整数」" \
  || bad "limit 的 400 文案不对：$(cat "$DATA_DIR/skills-usage-page-bad.json")"

# 0.89.0：台账多一列「被白名单挡掉」。写侧仍然没有 HTTP 入口，这里照旧直改库，
# 但用的是**与真实 UPSERT 同一条**累加语句（`blocked = blocked + excluded.blocked`）：
# 两次插入必须得到 2，写成覆盖就会是 1——这一项钉的就是「逐列累加，不是 REPLACE」。
say "技能使用台账：被白名单挡掉（0.89.0）"
python3 - "$DATA_DIR/lumen.db" <<'PYBLOCK'
import datetime, sqlite3, sys
day = datetime.datetime.now(datetime.timezone.utc).date().isoformat()
db = sqlite3.connect(sys.argv[1])
for _ in range(2):
    db.execute(
        "INSERT INTO skill_usage_daily (day, skill, picked, searched, read, blocked, last_at)"
        " VALUES (?, 'block-smoke', 0, 0, 0, 1, '2026-01-01T00:00:00.000Z')"
        " ON CONFLICT(day, skill) DO UPDATE SET blocked = blocked + excluded.blocked",
        (day,),
    )
db.commit()
PYBLOCK
USAGE_BLOCK=$(curl -fsS "${AUTH[@]}" "$BASE/skills/usage")
# ① 每行都带 blocked（空台账时也成立：字段恒在，不是条件下发）。
check "$(printf '%s' "$USAGE_BLOCK" | json 'isinstance(d["items"], list) and all(isinstance(i["blocked"], int) and i["blocked"] >= 0 for i in d["items"])')" \
  "True" "items[].blocked 存在且是 >=0 的整数（每行都带，不是条件字段）"
# ② 造两次 blocked → 读到 2（累加，不是覆盖）。
check "$(printf '%s' "$USAGE_BLOCK" | json 'next(i["blocked"] for i in d["items"] if i["skill"] == "block-smoke") == 2 and next(i["picked"] for i in d["items"] if i["skill"] == "block-smoke") == 0')" \
  "True" "同一天两次 blocked → items 读到 2，且 picked 仍是 0（两列互不覆盖）"
# ③ totals.blocked 等于各行之和——分母不能另算一份。
check "$(printf '%s' "$USAGE_BLOCK" | json 'd["totals"]["blocked"] == sum(i["blocked"] for i in d["items"])')" \
  "True" "totals.blocked 等于 items 各行 blocked 之和"
# blocked 不进 gap：block-smoke 的 picked/read 都是 0，不该出现在复盘名单里。
check "$(printf '%s' "$USAGE_BLOCK" | json 'all(g["skill"] != "block-smoke" for g in d["gaps"])')" \
  "True" "blocked 不算「挑中没读」：block-smoke 不进 gaps"


# 候选技能（draft）：模型只能提，采纳/丢弃只由人（页面或 HTTP）。四项覆盖
# 「建 → 采纳 → 同名 409 → 非法名 400」。
DRAFT_CREATED=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/skills/drafts" -H 'content-type: application/json' \
  -d '{"name":"smoke-draft","description":"候选：冒烟用","body":"## 步骤\n1. 先提后采纳。","proposedBy":"session:smoke"}')
DRAFT_LISTED=$(curl -fsS "${AUTH[@]}" "$BASE/skills/drafts")
check "$(printf '%s' "$DRAFT_CREATED" | json 'd["name"] == "smoke-draft" and d["proposedBy"] == "session:smoke"' >/dev/null && printf '%s' "$DRAFT_LISTED" | json 'd["count"] == 1 and d["items"][0]["name"] == "smoke-draft" and d["items"][0]["description"] == "候选：冒烟用"' >/dev/null && echo True || echo False)" "True" "写候选技能并出现在候选列表"

DRAFT_PROMOTED=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/skills/drafts/smoke-draft/promote" -H 'content-type: application/json' -d '{}')
DRAFT_LEFT=$(curl -fsS "${AUTH[@]}" "$BASE/skills/drafts")
SKILL_AFTER=$(curl -fsS "${AUTH[@]}" "$BASE/skills?query=smoke-draft")
check "$(printf '%s' "$DRAFT_PROMOTED" | json 'd["promoted"] is True and d["skill"]["summary"]["name"] == "smoke-draft" and d["skill"]["frontmatter"]["proposed-by"] == "session:smoke"' >/dev/null && printf '%s' "$SKILL_AFTER" | json 'len(d["items"]) == 1 and d["items"][0]["enabled"] is True' >/dev/null && printf '%s' "$DRAFT_LEFT" | json 'd["count"] == 0' >/dev/null && echo True || echo False)" "True" "采纳后技能进清单、候选消失"

curl -fsS "${AUTH[@]}" -X POST "$BASE/skills/drafts" -H 'content-type: application/json' \
  -d '{"name":"smoke-taken","description":"会被同名技能挡住","body":"候选正文"}' >/dev/null
curl -fsS "${AUTH[@]}" -X PUT "$BASE/skills/smoke-taken" -H 'content-type: application/json' \
  -d '{"description":"先占位的真技能","body":"真正文"}' >/dev/null
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X POST "$BASE/skills/drafts/smoke-taken/promote" -H 'content-type: application/json' -d '{}')" "409" "同名技能已存在时采纳默认 409"
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/skills/drafts/smoke-taken" >/dev/null
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/skills/smoke-taken" >/dev/null

check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X POST "$BASE/skills/drafts" -H 'content-type: application/json' -d '{"name":"Bad-Name","body":"x"}')" "400" "非法候选名被拒"

# 沉睡分档与批量清理：分档看 `updatedAt`（多久没动），不看 `proposedAt`；
# 清理只由人触发，模型没有 purge 工具。四项覆盖「bucket 过滤 → 非法 bucket 400 →
# purge dryRun 只算不删 → purge 真删」，名字带时间戳避免和别的段撞车。
DRAFT_STAMP=$(date +%s)
DRAFT_OLD="smoke-old-$DRAFT_STAMP"
DRAFT_FRESH="smoke-fresh-$DRAFT_STAMP"
for draft_name in "$DRAFT_OLD" "$DRAFT_FRESH"; do
  curl -fsS "${AUTH[@]}" -X POST "$BASE/skills/drafts" -H 'content-type: application/json' \
    -d "{\"name\":\"$draft_name\",\"description\":\"分档候选\",\"body\":\"正文\",\"proposedBy\":\"session:smoke\"}" >/dev/null
done
# 把老候选的 updated-at 改成 45 天前：frontmatter 是扁平 key: value 文本，直接改行即可。
python3 - "$DATA_DIR/skill-drafts/$DRAFT_OLD.md" <<'BACKDATE'
import datetime, pathlib, sys
path = pathlib.Path(sys.argv[1])
stamp = (datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(days=45)).strftime(
    "%Y-%m-%dT%H:%M:%S.000Z"
)
lines = path.read_text(encoding="utf-8").splitlines()
out = [f"updated-at: {stamp}" if line.startswith("updated-at:") else line for line in lines]
path.write_text("\n".join(out) + "\n", encoding="utf-8")
BACKDATE

DRAFT_FRESH_LIST=$(curl -fsS "${AUTH[@]}" "$BASE/skills/drafts?bucket=fresh")
DRAFT_SLEEPING_LIST=$(curl -fsS "${AUTH[@]}" "$BASE/skills/drafts?bucket=sleeping")
check "$(printf '%s' "$DRAFT_FRESH_LIST" | json 'd["count"] == 1 and d["items"][0]["name"] == "'"$DRAFT_FRESH"'" and d["items"][0]["bucket"] == "fresh" and d["items"][0]["ageDays"] == 0' >/dev/null && printf '%s' "$DRAFT_SLEEPING_LIST" | json 'd["count"] == 1 and d["items"][0]["name"] == "'"$DRAFT_OLD"'" and d["items"][0]["bucket"] == "sleeping" and d["items"][0]["ageDays"] >= 45' >/dev/null && echo True || echo False)" "True" "候选按 updatedAt 分档：?bucket=fresh / sleeping 能过滤"

check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" "$BASE/skills/drafts?bucket=zombie")" "400" "非法 bucket 被拒"

DRAFT_DRY=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/skills/drafts/purge" -H 'content-type: application/json' -d '{"olderThanDays":30,"dryRun":true}')
DRAFT_AFTER_DRY=$(curl -fsS "${AUTH[@]}" "$BASE/skills/drafts")
check "$(printf '%s' "$DRAFT_DRY" | json 'd["matched"] == 1 and d["deleted"] == 0 and d["names"] == ["'"$DRAFT_OLD"'"]' >/dev/null && printf '%s' "$DRAFT_AFTER_DRY" | json 'd["count"] == 2' >/dev/null && echo True || echo False)" "True" "purge dryRun 报 matched 但不删"

DRAFT_PURGED=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/skills/drafts/purge" -H 'content-type: application/json' -d '{"olderThanDays":30}')
DRAFT_AFTER_PURGE=$(curl -fsS "${AUTH[@]}" "$BASE/skills/drafts")
check "$(printf '%s' "$DRAFT_PURGED" | json 'd["matched"] == 1 and d["deleted"] == 1' >/dev/null && printf '%s' "$DRAFT_AFTER_PURGE" | json 'd["count"] == 1 and d["items"][0]["name"] == "'"$DRAFT_FRESH"'"' >/dev/null && echo True || echo False)" "True" "purge 真删后候选少一条"
# 同一条信息在终端里也要能看见：`lumen skill drafts` 读的是同一份磁盘目录，
# 两条断言覆盖「分档过滤」与「非法分档退出码 2」。
DRAFT_CLI_JSON=$("$BIN" skill --data-dir "$DATA_DIR" drafts --bucket fresh --json)
# 这一档里可能还有别的候选（前面的段建过），所以断言「都在 fresh 档、且包含自己那条」，
# 不钉死条数——钉死条数会被无关夹具的增减弄红。
check "$(printf '%s' "$DRAFT_CLI_JSON" | json 'all(i["bucket"] == "fresh" for i in d["items"]) and any(i["name"] == "'"$DRAFT_FRESH"'" for i in d["items"])')" \
  "True" "CLI skill drafts --bucket fresh：只列这一档"
set +e
"$BIN" skill --data-dir "$DATA_DIR" drafts --bucket zombie >/dev/null 2>&1
DRAFT_CLI_BAD=$?
set -e
check "$DRAFT_CLI_BAD" "2" "CLI skill drafts：非法分档退出码 2"

curl -fsS "${AUTH[@]}" -X DELETE "$BASE/skills/drafts/$DRAFT_FRESH" >/dev/null || true
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/skills/smoke-draft" >/dev/null



# ---- 出网与代理 ------------------------------------------------------------
check "$(curl -fsS "${AUTH[@]}" "$BASE/network" | json 'isinstance(d["usesProxy"], bool) and d["connectTimeoutSecs"] >= 3 and d["defaultProbeUrl"].startswith("http")')" "True" "出网状态可读"
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X PATCH "$BASE/settings" -H 'content-type: application/json' -d '{"network":{"proxy":"ftp://127.0.0.1:1"}}')" "400" "非法代理被拒"
check "$(curl -fsS "${AUTH[@]}" -X PATCH "$BASE/settings" -H 'content-type: application/json' -d '{"network":{"proxy":"direct","noProxy":"localhost,127.0.0.1","connectTimeoutSecs":25}}' | json 'd["network"]["proxy"] == "direct" and d["network"]["connectTimeoutSecs"] == 25')" "True" "代理设置可保存并立即生效"
check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/network/test" -H 'content-type: application/json' -d "{\"url\":\"$BASE/health\"}" | json 'd["ok"] is True and d["status"] == 200 and d["latencyMs"] >= 0')" "True" "探测本机回环成功"
check "$(curl -fsS "${AUTH[@]}" -X PATCH "$BASE/settings" -H 'content-type: application/json' -d '{"network":{"proxy":null,"noProxy":null,"connectTimeoutSecs":20}}' | json 'd["network"]["proxy"] is None')" "True" "代理可恢复跟随环境变量"

# ---- 配置字段类型与审计游标分页 ------------------------------------------------
# 0.37.0：配置项从四种扩到九种（text / int / float / json / file 是新的），校验在清单纯函数里，
# 所以这里既验「声明能被读成带边界的元数据」，也验「每个新类型的非法值都被挡在落盘之前」。
KIND_DIR="$DATA_DIR/plugins/kinddemo"
mkdir -p "$KIND_DIR"
if [[ -f "$PLUGIN_SRC/hello.wasm" ]]; then cp "$PLUGIN_SRC/hello.wasm" "$KIND_DIR/kinddemo.wasm"; else printf '\0asm\1\0\0\0' > "$KIND_DIR/kinddemo.wasm"; fi
mkdir -p "$KIND_DIR/templates"
printf '你好\n' > "$KIND_DIR/templates/prompt.tpl"
cat > "$KIND_DIR/plugin.toml" <<'TOML'
id = "kinddemo"
name = "配置类型示例"
version = "0.1.0"
description = "冒烟：九种配置项类型"
wasm = "kinddemo.wasm"

[[config]]
key = "prompt"
type = "text"
description = "提示词"
max_chars = 2000

[[config]]
key = "retries"
type = "int"
description = "重试次数"
min = 1
max = 5
default = 3

[[config]]
key = "ratio"
type = "float"
description = "采样比例"
min = 0.0
max = 1.0
default = 0.5

[[config]]
key = "hosts"
type = "json"
description = "允许的主机"
max_bytes = 4096

[[config]]
key = "template"
type = "file"
description = "模板文件"

# AstrBot 的 _conf_schema.json 用 dict / list 两个名字：它们是 json 的受限别名
# （dict 只收对象、list 只收数组），保留原名是为了界面能照抄别人的清单。
[[config]]
key = "limits"
type = "dict"
description = "限额，键是 min / max"
max_bytes = 4096

[[config]]
key = "tags"
type = "list"
description = "标签数组"
TOML
KIND_JSON=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/kinddemo/config")
check "$(printf '%s' "$KIND_JSON" | json 'any(f["kind"] == "int" and f["min"] == 1 and f["max"] == 5 for f in d["fields"])')" "True" "整数配置项暴露 min/max"
check "$(printf '%s' "$KIND_JSON" | json 'any(f["kind"] == "text" and f["maxChars"] == 2000 for f in d["fields"])')" "True" "多行文本配置项暴露 maxChars"
check "$(printf '%s' "$KIND_JSON" | json 'any(f["kind"] == "json" and f["maxBytes"] == 4096 for f in d["fields"])')" "True" "结构化配置项暴露 maxBytes"
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X PUT "$BASE/plugins/kinddemo/config" -H 'content-type: application/json' -d '{"values":{"retries":1.5}}')" "400" "整数配置项拒绝浮点"
check "$(curl -sS "${AUTH[@]}" -X PUT "$BASE/plugins/kinddemo/config" -H 'content-type: application/json' -d '{"values":{"template":"../lumen.db"}}' | json 'd["code"] == "bad_request" and ".." in d["error"]')" "True" "文件配置项拒绝目录外路径"
check "$(curl -sS -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X PUT "$BASE/plugins/kinddemo/config" -H 'content-type: application/json' -d '{"values":{"hosts":"not-json"}}')" "400" "结构化配置项拒绝非对象"
check "$(curl -fsS "${AUTH[@]}" -X PUT "$BASE/plugins/kinddemo/config" -H 'content-type: application/json' -d '{"values":{"prompt":"第一行\n第二行","retries":3,"ratio":1,"hosts":{"a":["b"]},"template":"templates/prompt.tpl"}}' | json 'd["values"]["prompt"].count("\n") == 1 and d["values"]["ratio"] == 1.0 and d["values"]["hosts"] == {"a": ["b"]}')" "True" "九种类型的合法值都能落盘（换行保留、float 归一）"

AUDIT_PAGE=$(curl -fsS "${AUTH[@]}" "$BASE/audit/page?limit=1")
check "$(printf '%s' "$AUDIT_PAGE" | json 'isinstance(d["items"], list) and "nextCursor" in d and isinstance(d["total"], int)')" "True" "审计分页返回 items/nextCursor/total"
AUDIT_CURSOR=$(printf '%s' "$AUDIT_PAGE" | json 'd["nextCursor"]')
AUDIT_FIRST=$(printf '%s' "$AUDIT_PAGE" | json 'd["items"][0]["id"] if d["items"] else -1')
if [[ "$AUDIT_CURSOR" != "None" && "$AUDIT_CURSOR" != "null" ]]; then
  check "$(curl -fsS "${AUTH[@]}" "$BASE/audit/page?limit=1&cursor=$AUDIT_CURSOR" | json "d['items'][0]['id'] < $AUDIT_FIRST if d['items'] else True")" "True" "游标翻页严格往前（nextCursor 不重不漏）"
else
  ok "审计库为空，游标翻页跳过（只验形状）"
fi
check "$(curl -fsS "${AUTH[@]}" "$BASE/audit" | json 'isinstance(d, list)')" "True" "老接口 /audit 仍返回数组（兼容）"
check "$(printf '%s' "$KIND_JSON" | json 'any(f["kind"] == "dict" and f["maxBytes"] == 4096 for f in d["fields"]) and any(f["kind"] == "list" for f in d["fields"])')" \
  "True" "AstrBot 的 dict / list 别名保留原名（不折叠成 json）"
check "$(curl -sS "${AUTH[@]}" -X PUT "$BASE/plugins/kinddemo/config" -H 'content-type: application/json' -d '{"values":{"limits":[]}}' | json 'd["code"] == "bad_request" and "dict" in d["error"]')" \
  "True" "dict 只收 JSON 对象（数组被拒）"

AUDIT_TOTAL=$("$BIN" audit --total --data-dir "$DATA_DIR" 2>/dev/null)
# —— 数据目录独占 + 两段式台账 ——
LOCK_JSON=$(cat "$DATA_DIR/lumen.lock" 2>/dev/null || true)
check "$(printf '%s' "$LOCK_JSON" | json 'd["pid"] > 0 and len(d["instance"]) == 12 and "." in d["heartbeatAt"]')" "True" "数据目录锁记录了 pid / instance / heartbeatAt"
set +e
LUMEN_DATA_DIR="$DATA_DIR" LUMEN_PORT=7845 LUMEN_HOST=127.0.0.1 "$BIN" >"$DATA_DIR/second.log" 2>&1
SECOND_STATUS=$?
set -e
check "$SECOND_STATUS" "3" "同一个数据目录起第二个宿主被拒（退出码 3）"
check "$(grep -c '数据目录已有宿主在跑' "$DATA_DIR/second.log")" "1" "被拒时说明是谁在跑"
check "$(grep -c 'LUMEN_ALLOW_MULTI=1' "$DATA_DIR/second.log")" "1" "被拒时给了并行跑的办法"
# 台账：上面对 hello_greet 至少调过一次，flush 周期 1 秒，等两轮再看按天表。
sleep 2.5
HISTORY=$(curl -fsS "${AUTH[@]}" "$BASE/plugins/hello/stats/history?days=7")
check "$(printf '%s' "$HISTORY" | json 'isinstance(d["rows"], list) and any(r["calls"] >= 1 for r in d["rows"])')" "True" "按天台账落库（calls ≥ 1）"
check "$(printf '%s' "$HISTORY" | json 'all(isinstance(r["maxMs"], (int, float)) and r["maxMs"] >= 0 for r in d["rows"])')" "True" "按天台账带 maxMs（窗口最大值，不是差值）"

check "$(printf '%s' "$AUDIT_TOTAL" | grep -q '^共 [0-9]* 条$' && echo True || echo False)" "True" "CLI audit --total 只打印总数"
set +e
"$BIN" audit --all --limit 2 --data-dir "$DATA_DIR" >/dev/null 2>&1
ALL_LIMIT_STATUS=$?
set -e
check "$ALL_LIMIT_STATUS" "2" "CLI audit --all 与 --limit 互斥（退出码 2）"

# 远程体检：doctor --remote 走 HTTP 读这个正在跑的宿主，渲染与本地共用同一个函数。
say "远程体检"
DOCTOR_ARGS=(--remote "http://127.0.0.1:$PORT")
[[ -n "$TOKEN" ]] && DOCTOR_ARGS+=(--token "$TOKEN")
DOCTOR_REMOTE=$("$BIN" doctor "${DOCTOR_ARGS[@]}" 2>&1) || true
check "$(printf '%s' "$DOCTOR_REMOTE" | grep -c '来源：http://127.0.0.1:'"$PORT"'（远程宿主）')" "1" "CLI doctor --remote 输出指认来源（远程宿主）"
set +e
"$BIN" doctor --remote "http://127.0.0.1:$PORT" --fix >/dev/null 2>&1
REMOTE_FIX_STATUS=$?
set -e
check "$REMOTE_FIX_STATUS" "2" "CLI doctor --remote 与 --fix 互斥（退出码 2）"

# 会话引用体检（0.73.0）：会话的 meta.presetId / meta.skills 指向已经不存在的东西时，doctor 只报告不动手。
say "会话引用体检"
check "$("$BIN" doctor --json --data-dir "$DATA_DIR" 2>/dev/null | json 'all(any(c["id"] == i and c["fixable"] is False for c in d["checks"]) for i in ("sessions.preset-missing", "sessions.skill-missing"))')" \
  "True" "CLI doctor --json 带两项会话引用体检且都标 fixable:false"
# 临时库：一条会话写着已经删掉的预设（pres_dead…），预设名只存在会话侧的 meta.presetName。
DEAD_DIR=$(mktemp -d /tmp/lumen-doctor-refs-XXXXXX)
"$BIN" doctor --json --data-dir "$DEAD_DIR" >/dev/null 2>&1 || true
python3 - "$DEAD_DIR/lumen.db" <<'DEADMETA'
import json, sqlite3, sys
conn = sqlite3.connect(sys.argv[1])
conn.execute(
    "INSERT INTO sessions(id,title,created_at,updated_at,meta) VALUES(?,?,?,?,?)",
    ("s_ref_smoke", "引用了删掉的预设", "2026-12-01T00:00:00Z", "2026-12-01T00:00:00Z",
     json.dumps({"presetId": "pres_dead00000001", "presetName": "深度研究"}, ensure_ascii=False)),
)
conn.commit()
DEADMETA
check "$("$BIN" doctor --json --data-dir "$DEAD_DIR" 2>/dev/null | json 'next(c["level"] for c in d["checks"] if c["id"] == "sessions.preset-missing") + ":" + str("深度研究" in next(c["detail"] for c in d["checks"] if c["id"] == "sessions.preset-missing"))')" \
  "warn:True" "悬空 presetId 报 warn，detail 用会话侧的预设名聚合"
# --fix 只打一行「跳过（需人工确认）」，会话表一个字节都不动。
DOCTOR_SKIP=$("$BIN" doctor --fix --data-dir "$DEAD_DIR" 2>&1 || true)
check "$(printf '%s' "$DOCTOR_SKIP" | grep -c '跳过（需人工确认）：sessions.preset-missing'):$(python3 -c 'import json,sqlite3,sys;print(json.loads(sqlite3.connect(sys.argv[1]).execute("SELECT meta FROM sessions WHERE id = ?", ("s_ref_smoke",)).fetchone()[0]).get("presetId"))' "$DEAD_DIR/lumen.db")" \
  "1:pres_dead00000001" "--fix 对会话引用只报告（跳过行），不改会话 meta"
rm -rf "$DEAD_DIR"

# 缺失技能清单（0.73.0 的第四件产物）：会话白名单里的名字在磁盘上找不到时，`--fix` 顺手落一份
# `exports/skills-missing.md`。它不是一项修复：写不进去只 warn，退出码照旧看十五项检查。
say "缺失技能清单"
MISS_DIR=$(mktemp -d /tmp/lumen-doctor-missing-XXXXXX)
"$BIN" doctor --json --data-dir "$MISS_DIR" >/dev/null 2>&1 || true
# `pdf` 是真技能（`<data>/skills/<name>/SKILL.md`），它不该被算成缺失。
mkdir -p "$MISS_DIR/skills/pdf"
printf '%s\n' '---' 'name: pdf' '---' '正文' >"$MISS_DIR/skills/pdf/SKILL.md"
python3 - "$MISS_DIR/lumen.db" <<'MISSMETA'
import json, sqlite3, sys
conn = sqlite3.connect(sys.argv[1])
rows = [
    ("s_miss_smoke_1", "缺一个技能的会话", {"skills": ["pdf", "ocr"]}),
    ("s_miss_smoke_2", "缺两个技能的会话", {"skills": ["ocr", "sheet"]}),
]
conn.executemany(
    "INSERT INTO sessions(id,title,created_at,updated_at,meta) VALUES(?,?,?,?,?)",
    [
        (sid, title, "2026-12-01T00:00:00Z", "2026-12-01T00:00:00Z",
         json.dumps(meta, ensure_ascii=False))
        for sid, title, meta in rows
    ],
)
conn.commit()
MISSMETA
MISS_MD="$MISS_DIR/exports/skills-missing.md"
# 先试跑：`--dry-run` 只回一句「会写哪儿」，一个字节都不落盘。
set +e
"$BIN" doctor --fix --dry-run --json --data-dir "$MISS_DIR" >"$MISS_DIR/dry.json" 2>"$MISS_DIR/dry.err"
DRY_STATUS=$?
set -e
check "$DRY_STATUS" "0" "doctor --fix --dry-run --json 退出码 0（技能缺失只是 warn）"
check "$(test -f "$MISS_MD" && echo True || echo False)" "False" "--dry-run 不建缺失技能清单"
check "$(grep -c '缺失技能清单：--dry-run，没有写' "$MISS_DIR/dry.err")" "1" "--dry-run 在 stderr 说明没写文件"
check "$(json 'next(c["level"] for c in d["checks"] if c["id"] == "sessions.skill-missing")' <"$MISS_DIR/dry.json")" "warn" "两个会话缺技能是 warn"
check "$(json '"withSkills=1" in next(c["remedy"] for c in d["checks"] if c["id"] == "sessions.skill-missing")' <"$MISS_DIR/dry.json")" "True" "JSON 里带了可照抄的 remedy（导出带正文的预设）"

# 真跑：stdout 仍是那份报告（脚本可以照旧 `| jq`），清单那句走 stderr。
set +e
"$BIN" doctor --fix --json --data-dir "$MISS_DIR" >"$MISS_DIR/fix.json" 2>"$MISS_DIR/fix.err"
MISS_STATUS=$?
set -e
check "$MISS_STATUS" "0" "doctor --fix --json 退出码 0（清单不属于退出码）"
check "$(json 'd["checks"][0]["id"] == "data-dir" and len(d["checks"]) == 15' <"$MISS_DIR/fix.json")" "True" "--fix --json 的 stdout 仍是完整报告：十五项定义里 schedules.failing 与 schedules.empty-streak 都没有对应任务时不占行（13）+ 两条按需出现的技能体检（MISS_DIR 里 pdf 没 description 且一次事件都没有）"
check "$(grep -c '缺失技能清单：已写入' "$MISS_DIR/fix.err")" "1" "--fix --json 把清单提示写到 stderr"
check "$(grep -c 'exports/skills-missing.md' "$MISS_DIR/fix.err"):$(grep -c '2 个会话 · 3 个技能' "$MISS_DIR/fix.err")" "1:1" "stderr 那句点名文件与统计"
check "$(test -f "$MISS_MD" && echo True || echo False)" "True" "--fix 建了 exports/skills-missing.md"
check "$(grep -c '^# 缺失技能清单$' "$MISS_MD")" "1" "清单有一级标题"
check "$(grep -c '^| 会话 | 标题 | 缺失技能 |$' "$MISS_MD")" "1" "清单是「会话 / 标题 / 缺失技能」表"
check "$(grep -c '^| s_miss_smoke_1 | 缺一个技能的会话 | ocr |$' "$MISS_MD")" "1" "一行一个会话：id、标题、缺失技能"
check "$(grep -c '^| s_miss_smoke_2 | 缺两个技能的会话 | ocr、sheet |$' "$MISS_MD")" "1" "同一会话的多个缺失技能并列"
check "$(grep -c '^| s_' "$MISS_MD"):$(grep -c 'pdf' "$MISS_MD")" "2:0" "两个会话两行，还在的 pdf 不进清单"
check "$(grep -c 'presets/{id}/export?withSkills=1' "$MISS_MD"):$(grep -c '按同名新建' "$MISS_MD")" "1:1" "末尾给两条补救路线（导出带正文 / 按同名新建）"
# 同一天再跑一次：覆盖同一份，不堆文件、不追加行。
"$BIN" doctor --fix --data-dir "$MISS_DIR" >/dev/null 2>&1 || true
check "$(ls -1 "$MISS_DIR/exports" | tr -d '\n')" "skills-missing.md" "再跑一次仍然只有一份清单"
check "$(grep -c '^| s_' "$MISS_MD")" "2" "覆盖而不是追加"
# 人读的渲染里，`⇒` 那行就是 remedy（`→` 是 hint）。
MISS_TEXT=$("$BIN" doctor --data-dir "$MISS_DIR" 2>&1 || true)
check "$(printf '%s' "$MISS_TEXT" | grep -c '⇒ 两条路：①')" "1" "文本渲染把 remedy 排成 ⇒ 一行"
# 缺口补上之后：不建新文件，也不删旧文件（删不删是人的决定）。
mkdir -p "$MISS_DIR/skills/ocr" "$MISS_DIR/skills/sheet"
printf '%s\n' '---' 'name: ocr' '---' '正文' >"$MISS_DIR/skills/ocr/SKILL.md"
printf '%s\n' '---' 'name: sheet' '---' '正文' >"$MISS_DIR/skills/sheet/SKILL.md"
CLEAN_TEXT=$("$BIN" doctor --fix --json --data-dir "$MISS_DIR" 2>"$MISS_DIR/clean.err" || true)
check "$(grep -c '缺失技能清单' "$MISS_DIR/clean.err")" "0" "没有缺失项时不再提清单"
check "$(printf '%s' "$CLEAN_TEXT" | json 'next(c["level"] for c in d["checks"] if c["id"] == "sessions.skill-missing")')" "ok" "补上技能后该项回到 ok"
check "$(test -f "$MISS_MD" && echo True || echo False)" "True" "没有缺失项时不删旧清单"
rm -rf "$MISS_DIR"

# 连续空产出（0.101.0）：最近几轮一条 ok 都没有的任务，体检要一眼看见。
# 不真等调度器跑（那要等好几分钟）：直接往运行历史里写 outcome='empty'，
# 这正是「每一轮都成功结束，但什么都没产出」的状态。
say "定时任务连续空产出（体检）"
ES_SID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"空产出冒烟"}' | json 'd["id"]')
es_task() {
  curl -fsS "${AUTH[@]}" -X POST "$BASE/session-schedules" -H 'content-type: application/json' \
    -d "{\"sessionId\":\"$ES_SID\",\"name\":\"$1\",\"prompt\":\"把进展摘成三行\",\"everySecs\":3600}" \
    | json 'd["id"]'
}
es_empty_runs() {
  python3 - "$DATA_DIR" "$@" <<'ESRUNS'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
base = conn.execute("SELECT COUNT(*) FROM session_schedule_runs").fetchone()[0]
rows = []
for n, sid in enumerate(sys.argv[2:]):
    for i in range(3):
        rows.append((f"srun_smoke_es_{base + len(rows)}", sid,
                     f"2026-01-01T00:0{i + 1}:00.000Z", "empty", None, None, 3, "tools"))
conn.executemany(
    "INSERT INTO session_schedule_runs(id,schedule_id,ran_at,outcome,message_id,error,steps,stop_reason)"
    " VALUES(?,?,?,?,?,?,?,?)",
    rows,
)
conn.commit()
print(len(rows))
ESRUNS
}
ES_A=$(es_task "冒烟·空转A")
ES_WROTE=$(es_empty_runs "$ES_A")
check "$ES_WROTE:$(curl -fsS "${AUTH[@]}" "$BASE/doctor" | json '"%s:%d:%s" % (next(c["level"] for c in d["checks"] if c["id"] == "schedules.empty-streak"), next(c["facts"]["streaks"] for c in d["checks"] if c["id"] == "schedules.empty-streak"), "冒烟·空转A" in next(c["detail"] for c in d["checks"] if c["id"] == "schedules.empty-streak"))')" \
  "3:warn:1:True" "3 条 outcome=empty 的运行记录 → schedules.empty-streak 出现且 warn，detail 带任务名"
ES_B=$(es_task "冒烟·空转B")
ES_C=$(es_task "冒烟·空转C")
ES_WROTE=$(es_empty_runs "$ES_B" "$ES_C")
check "$ES_WROTE:$(curl -fsS "${AUTH[@]}" "$BASE/doctor" | json '"%s:%d:%s" % (next(c["level"] for c in d["checks"] if c["id"] == "schedules.empty-streak"), next(c["facts"]["streaks"] for c in d["checks"] if c["id"] == "schedules.empty-streak"), next(c["fixable"] for c in d["checks"] if c["id"] == "schedules.empty-streak"))')" \
  "6:fail:3:False" "再造两个任务后 3 个连续空产出 → fail，fixable:false（--fix 不改用户任务）"
python3 - "$DATA_DIR" "$ES_A" <<'ESOK'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
base = conn.execute("SELECT COUNT(*) FROM session_schedule_runs").fetchone()[0]
conn.execute(
    "INSERT INTO session_schedule_runs(id,schedule_id,ran_at,outcome,message_id,error,steps,stop_reason)"
    " VALUES(?,?,?,?,?,?,?,?)",
    (f"srun_smoke_es_{base}", sys.argv[2], "2026-01-02T00:00:00.000Z", "ok", None, None, 2, "text"),
)
conn.commit()
ESOK
check "$(curl -fsS "${AUTH[@]}" "$BASE/doctor" | json 'str("冒烟·空转A" in next(c["detail"] for c in d["checks"] if c["id"] == "schedules.empty-streak")) + ":" + str(next(c["facts"]["streaks"] for c in d["checks"] if c["id"] == "schedules.empty-streak"))')" \
  "False:2" "补一条 ok 后它从 detail 里消失（不是「再报一次」，是整条不再算）"
for ES_ID in "$ES_A" "$ES_B" "$ES_C"; do
  curl -s -o /dev/null "${AUTH[@]}" -X DELETE "$BASE/session-schedules/$ES_ID"
done
curl -s -o /dev/null "${AUTH[@]}" -X DELETE "$BASE/sessions/$ES_SID"

# 连续 5 轮没产出就自己停（0.102.0）：和上面的体检是两件事——体检只报一行，这里直接
# 把任务停用。也不真等 5 个 tick：先插 4 条 outcome='empty'，再让调度器跑一轮，
# 那一轮只要不是 ok 就凑够 5 轮。为了让这一轮**确定**不是 ok，把会话的 provider 指到
# 一个不存在的 id 上：回合在 `validate_initial` 就返回「没有可用的模型」，不起网络、
# 不重试、不受真实上游影响（这一轮结局是 failed，停因是 error，也顺带验证了停因中文化）。
say "定时任务连续没产出自动暂停"
AP_SID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"自动暂停冒烟"}' | json 'd["id"]')
AP_ID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/session-schedules" -H 'content-type: application/json' \
  -d "{\"sessionId\":\"$AP_SID\",\"name\":\"冒烟·自动暂停\",\"prompt\":\"把进展摘成三行\",\"everySecs\":3600}" \
  | json 'd["id"]')
python3 - "$DATA_DIR" "$AP_ID" "$AP_SID" <<'APSEED'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
base = conn.execute("SELECT COUNT(*) FROM session_schedule_runs").fetchone()[0]
conn.executemany(
    "INSERT INTO session_schedule_runs(id,schedule_id,ran_at,outcome,message_id,error,steps,stop_reason)"
    " VALUES(?,?,?,?,?,?,?,?)",
    [
        (f"srun_smoke_ap_{base + i}", sys.argv[2],
         f"2026-01-01T00:0{i + 1}:00.000Z", "empty", None, None, 3, "tools")
        for i in range(4)
    ],
)
conn.execute("UPDATE sessions SET provider_id = 'prov_missing' WHERE id = ?", (sys.argv[3],))
conn.commit()
APSEED
# 只置到期、不在请求里跑：真正的执行由 15 秒一轮的 tick 干，那也是线上唯一会暂停的时机。
curl -fsS "${AUTH[@]}" -X POST "$BASE/session-schedules/$AP_ID/run" >/dev/null
AP_STATE=""
for _ in $(seq 1 60); do
  AP_STATE=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/$AP_ID")
  [[ "$(printf '%s' "$AP_STATE" | json 'str(d["enabled"])')" == "False" ]] && break
  sleep 0.5
done
check "$(printf '%s' "$AP_STATE" | json 'str(d["enabled"]) + ":" + str("连续 5 轮" in (d["pausedReason"] or "")) + ":" + str("最近一次停在出错" in (d["pausedReason"] or "")) + ":" + str(d["runs"])')" \
  "False:True:True:1" "第 5 轮没产出后任务自己停下：enabled=false、pausedReason 写明「连续 5 轮」与停因，聚合仍照常记了 runs=1"
check "$(curl -fsS "${AUTH[@]}" -X POST "$BASE/session-schedules/$AP_ID/resume" | json 'str(d["enabled"]) + ":" + str(d["pausedReason"])')" \
  "True:None" "POST /resume 之后 enabled 回到 true、pausedReason 清空（恢复路径就是这一个按钮）"
curl -s -o /dev/null "${AUTH[@]}" -X DELETE "$BASE/session-schedules/$AP_ID"
curl -s -o /dev/null "${AUTH[@]}" -X DELETE "$BASE/sessions/$AP_SID"

# 监视模式：--watch 只打印变化。跑两轮（间隔取到下限 5 秒），首轮整表 + 一行说明，
# 第二轮要么「无变化」一行、要么变化行——两种都算过，重点是「不再刷整表」。
say "体检监视模式"
set +e
DOCTOR_WATCH=$(LUMEN_DATA_DIR="$DATA_DIR" "$BIN" doctor --watch --watch-count 2 --interval 5 --data-dir "$DATA_DIR" 2>&1)
WATCH_STATUS=$?
set -e
check "$WATCH_STATUS" "0" "CLI doctor --watch --watch-count 2 正常退出（退出码 0）"
check "$(printf '%s' "$DOCTOR_WATCH" | grep -c '之后只打印变化（每 5 秒')" "1" "CLI doctor --watch 首轮后说明只打印变化"
check "$(printf '%s' "$DOCTOR_WATCH" | grep -qE '无变化（ok [0-9]+ · warn [0-9]+|^(↑|↓|±|\+) ' && echo True || echo False)" "True" "CLI doctor --watch 第二轮是「无变化」或变化行（不再整表）"
set +e
"$BIN" doctor --watch --json >/dev/null 2>&1
WATCH_JSON_STATUS=$?
set -e
check "$WATCH_JSON_STATUS" "2" "CLI doctor --watch 与 --json 互斥（退出码 2）"

# 安静模式：--only-changes 不打印「无变化」（没事的时候一个字都不刷），首轮整表照旧。
set +e
DOCTOR_ONLY=$(LUMEN_DATA_DIR="$DATA_DIR" "$BIN" doctor --watch --only-changes --watch-count 2 --interval 5 --data-dir "$DATA_DIR" 2>&1)
ONLY_STATUS=$?
set -e
check "$ONLY_STATUS" "0" "CLI doctor --watch --only-changes --watch-count 2 正常退出（退出码 0）"
check "$(printf '%s' "$DOCTOR_ONLY" | grep -c '无变化' || true)" "0" "CLI doctor --watch --only-changes 不打印「无变化」"
check "$(printf '%s' "$DOCTOR_ONLY" | grep -c '体检 · ')" "1" "CLI doctor --watch --only-changes 首轮仍是整表"
# --fail-only 与 --json 互斥：退出码 2，且在碰数据目录之前返回。
set +e
"$BIN" doctor --fail-only --json >/dev/null 2>&1
FAIL_ONLY_JSON_STATUS=$?
set -e
check "$FAIL_ONLY_JSON_STATUS" "2" "CLI doctor --fail-only 与 --json 互斥（退出码 2）"

# 推送通道：--webhook 把「变差」POST 出去（只配 --watch，只收 http(s)）。
#
# 怎么构造这一次必推的场景：默认口径是「这一轮比上一轮变差才推」，而 `--watch-count 1`
# 只有首轮——没有上一轮可比，`changes` 只能是空的，也就推不出去（`--webhook-all` 同样要求
# 「这一轮有变化」，两轮都没变化时也不推）。所以这里跑两轮（间隔取下限 5 秒），并在首轮
# 打完之后把 `<data>/exports/` 删掉：`backup` 检查会从 ok（刚写的 0 天备份）掉到 warn
# （`没有 exports/：一份备份都没有`），第二轮必然出现一条 ↓（`Line::Worse`），不带
# `--webhook-all` 也就必然推一次——顺带证明「默认只推变差」这条口径真的成立。
say "体检推送（--webhook）"
HOOK_PORT=7897
# 撞号让位：`PORT` 由调用方给（常见 7891 / 7897），本脚本的 webhook 桩固定 7897。
# 两者相同时桩绑不上端口，推送类断言会集体变红却与功能无关——让出 7898 更省事。
[ "$HOOK_PORT" = "$PORT" ] && HOOK_PORT=7898
HOOK_FILE=$(mktemp /tmp/lumen-doctor-hook-XXXXXX.json)
# 每条 body 追加一行：`$HOOK_FILE` 只留「最后一条」（看形状），这里数「收了几条」（看次数）。
HOOK_POSTS=$(mktemp /tmp/lumen-doctor-hook-XXXXXX.jsonl)
HOOK_LOG=$(mktemp /tmp/lumen-doctor-hook-XXXXXX.log)
: >"$HOOK_FILE"
: >"$HOOK_POSTS"

# 收集器：极简 http.server 子类，只接 POST，body 原样落盘，回 200 + 空体。
# 收尾不靠 `$!`：python 可能起子线程/子进程，用 `ss -ltnp` 取真正在听端口的 pid。
python3 - "$HOOK_PORT" "$HOOK_FILE" "$HOOK_POSTS" >"$HOOK_LOG" 2>&1 <<'PY' &
import http.server
import sys

port, out, posts = int(sys.argv[1]), sys.argv[2], sys.argv[3]


class Hook(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("content-length") or 0))
        with open(out, "wb") as handle:
            handle.write(body)
        with open(posts, "ab") as handle:
            handle.write(body + b"\n")
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", "0")
        self.end_headers()

    def log_message(self, *args):
        pass


http.server.HTTPServer(("127.0.0.1", port), Hook).serve_forever()
PY
HOOK_PID=$!
kill_doctor_hook() {
  local pid
  pid=$(ss -ltnp 2>/dev/null | grep -F ":$HOOK_PORT " | grep -oE 'pid=[0-9]+' | head -1 | cut -d= -f2 || true)
  if [[ -n "${pid:-}" ]]; then kill "$pid" 2>/dev/null || true; fi
  return 0
}
for _ in $(seq 1 100); do
  ss -ltn 2>/dev/null | grep -q ":$HOOK_PORT " && break
  sleep 0.1
done

# 到这一刻为止推了几次：收集器每收一条就多一行。
hook_count() {
  local n
  n=$(wc -l <"$HOOK_POSTS" 2>/dev/null || true)
  echo "$n" | tr -d ' '
}
# 每个场景各数各的：清空「最后一条」与「收了几条」。
hook_reset() { : >"$HOOK_FILE"; : >"$HOOK_POSTS"; }
# 等第 N 轮打完（日志里第 N 个「合计：」出现），最多 20 秒。
wait_round() {
  for _ in $(seq 1 400); do
    [[ "$(grep -c '合计：' "$1" 2>/dev/null || true)" -ge "$2" ]] && return 0
    sleep 0.05
  done
  return 1
}
# 「每轮都在变」的数据目录：后台每秒往 noise.bin 追加 40 KiB，于是 `磁盘占用` 的 detail
# 每轮都不同。去抖要的是「同一个 (id, kind, level) 连续几轮都出现」——真实环境的抖动
# （心跳、WAL checkpoint）太不稳，这里自己造一个，顺便让断言可以精确到次数。
noise_dir() {
  mkdir -p "$1"
  (
    for _ in $(seq 1 120); do
      head -c 40000 /dev/zero >>"$1/noise.bin" || exit 0
      sleep 1
    done
  ) >/dev/null 2>&1 &
  echo $!
}

# 首轮要有一段「新鲜备份」：第二轮删掉它，backup 就会从 ok 掉到 warn。
mkdir -p "$DATA_DIR/exports"
: >"$DATA_DIR/exports/lumen-smoke.tgz"

set +e
"$BIN" doctor --watch --interval 5 --watch-count 2 --data-dir "$DATA_DIR" \
  --webhook "http://127.0.0.1:$HOOK_PORT/hook" >"$DATA_DIR/doctor-webhook.log" 2>&1 &
DOC_HOOK_PID=$!
for _ in $(seq 1 200); do
  grep -q '之后只打印变化' "$DATA_DIR/doctor-webhook.log" && break
  sleep 0.05
done
rm -rf "$DATA_DIR/exports"
wait "$DOC_HOOK_PID"
DOC_HOOK_STATUS=$?
set -e
# 收集器不在这里收：下面几段去抖/节奏的场景还要往同一个收集器推（收尾由 trap 负责）。

check "$DOC_HOOK_STATUS" "0" "CLI doctor --watch --webhook 正常退出（推送不影响退出码）"
check "$(json 'd.get("kind") == "lumen.doctor" and isinstance(d.get("summary"), dict) and all(k in d["summary"] for k in ("ok", "warn", "fail")) and isinstance(d.get("changes"), list) and len(d["changes"]) >= 1 and d.get("source") == "local" and isinstance(d.get("report"), dict)' <"$HOOK_FILE" 2>/dev/null || echo False)" \
  "True" "CLI doctor --watch --webhook 载荷形状正确（kind / summary 三键 / changes 数组）"
check "$(json '",".join(c.get("kind", "") for c in d["changes"]) == "worse" and d["changes"][0].get("id") == "backup" and d["changes"][0].get("level") == "warn"' <"$HOOK_FILE" 2>/dev/null || echo False)" \
  "True" "CLI doctor --watch --webhook 默认只推「变差」（backup ok → warn）"
check "$(grep -c '↗ ' "$DATA_DIR/doctor-webhook.log" || true)" "1" "CLI doctor --watch --webhook 推成功后打一行（且只推一次）"
# 地址不是 http(s)：参数错误，退出码 2，且在碰数据目录之前返回。
set +e
"$BIN" doctor --watch --watch-count 1 --webhook "ftp://x" >/dev/null 2>&1
WEBHOOK_SCHEME_STATUS=$?
set -e
check "$WEBHOOK_SCHEME_STATUS" "2" "CLI doctor --webhook 只认 http(s)（ftp:// 退出码 2）"

# ── 去抖与推送节奏（--webhook-repeat / --webhook-min-interval）────────────────
#
# 去抖 key 是 `(id, kind, level)`，「连续」= 这个三元组在这一轮的差异里出现就 +1、没出现
# 就清零。所以要验证它，得先能稳定造出「同一个三元组连续几轮都出现」——`backup` 的
# ok → warn 之后每轮都是 warn → warn，压根不产生差异，靠它验不了。这里改用「每轮都在变」
# 的数据目录（[`noise_dir`]）：`磁盘占用` 的 detail 每轮都不同，于是每轮都出现同一条
# `± disk`（kind=changed、level=ok）——`changed` 不在默认口径里，所以要带 `--webhook-all`。
say "体检推送去抖（--webhook-repeat / --webhook-min-interval）"

# A. 同一个 key 连续两轮都出现：`--webhook-repeat 1` 只该推第一次（推 1 次而不是 2 次）。
hook_reset
NOISE_A=$(mktemp -d /tmp/lumen-doctor-noise-XXXXXX)
NOISE_WRITER_A=$(noise_dir "$NOISE_A")
LOG_A="$DATA_DIR/doctor-repeat.log"
set +e
"$BIN" doctor --watch --interval 5 --watch-count 3 --data-dir "$NOISE_A" \
  --webhook-all --webhook-repeat 1 \
  --webhook "http://127.0.0.1:$HOOK_PORT/hook" >"$LOG_A" 2>&1
REPEAT_ONE_STATUS=$?
set -e
kill "$NOISE_WRITER_A" 2>/dev/null || true
# 第三段是「前提」：日志里确实有两轮以上出现 `±`，否则上面的 1 次推送说明不了去抖。
check "$REPEAT_ONE_STATUS/$(hook_count)/$(awk '/^± /{n++} END{print (n >= 2 ? 1 : 0)}' "$LOG_A")" \
  "0/1/1" "CLI doctor --webhook-repeat 1：同一项连续两轮都出现，只推第一次"

# B. 中间一轮恢复正常、再变差：那一轮 key 没出现 → 计数清零，第二次变差要再推一次。
#    四轮：ok 基线 →（删 exports）warn →（重建）ok →（再删）warn。默认口径只推变差，
#    所以正确的实现推 2 次；「从不清零」的实现只会推 1 次。
hook_reset
LOG_B="$DATA_DIR/doctor-repeat-reset.log"
mkdir -p "$DATA_DIR/exports"
: >"$DATA_DIR/exports/lumen-smoke.tgz"
set +e
"$BIN" doctor --watch --interval 5 --watch-count 4 --data-dir "$DATA_DIR" \
  --webhook-repeat 1 \
  --webhook "http://127.0.0.1:$HOOK_PORT/hook" >"$LOG_B" 2>&1 &
DOC_RESET_PID=$!
wait_round "$LOG_B" 1
rm -rf "$DATA_DIR/exports"
wait_round "$LOG_B" 2
mkdir -p "$DATA_DIR/exports"
: >"$DATA_DIR/exports/lumen-smoke.tgz"
wait_round "$LOG_B" 3
rm -rf "$DATA_DIR/exports"
wait "$DOC_RESET_PID"
REPEAT_RESET_STATUS=$?
set -e
check "$REPEAT_RESET_STATUS/$(hook_count)" "0/2" "CLI doctor --webhook-repeat 1：中间恢复一轮后再变差，推第 2 次（计数清零）"

# C. `--webhook-min-interval 60`：两轮都有变化，但间隔内只够发一次；被压住的那轮不丢内容，
#    合并进待发队列，并在 stderr 留一行说明（间隔内没有第二次发送机会，所以只断言
#    「1 次推送 + 那行提示」）。
hook_reset
NOISE_C=$(mktemp -d /tmp/lumen-doctor-noise-XXXXXX)
NOISE_WRITER_C=$(noise_dir "$NOISE_C")
LOG_C="$DATA_DIR/doctor-interval.log"
set +e
"$BIN" doctor --watch --interval 5 --watch-count 3 --data-dir "$NOISE_C" \
  --webhook-all --webhook-min-interval 60 \
  --webhook "http://127.0.0.1:$HOOK_PORT/hook" >"$LOG_C" 2>&1
INTERVAL_STATUS=$?
set -e
kill "$NOISE_WRITER_C" 2>/dev/null || true
check "$INTERVAL_STATUS/$(hook_count)/$(grep -c '已合并到下一次推送' "$LOG_C" || true)" \
  "0/1/1" "CLI doctor --webhook-min-interval 60：两轮都有变化也只发 1 次，被压住的那轮合并"

# D/E. 两个新开关都只在有 `--webhook` 时才有意义；间隔越界也是参数错误（都是退出码 2）。
set +e
"$BIN" doctor --watch --watch-count 1 --webhook-repeat 1 >/dev/null 2>&1
REPEAT_WITHOUT_HOOK=$?
"$BIN" doctor --watch --watch-count 1 --webhook "http://127.0.0.1:$HOOK_PORT/hook" \
  --webhook-min-interval 9999 >/dev/null 2>&1
INTERVAL_OUT_OF_RANGE=$?
set -e
check "$REPEAT_WITHOUT_HOOK" "2" "CLI doctor --webhook-repeat 不给 --webhook（退出码 2）"
check "$INTERVAL_OUT_OF_RANGE" "2" "CLI doctor --webhook-min-interval 越界（9999 超出 0–3600，退出码 2）"

rm -rf "$NOISE_A" "$NOISE_C"
kill_doctor_hook
rm -f "$HOOK_FILE" "$HOOK_POSTS" "$HOOK_LOG"


# ---- `lumen skill`：只读地看一眼磁盘技能库 ------------------------------------
# 这条命令的设计前提是「不启服务也能用」，所以它读的就是 $DATA_DIR，而不是上面那个
# 跑在 $PORT 上的宿主。先经 HTTP 建一个自己的夹具（前面那些技能到这里都删掉了），
# 五项覆盖：JSON 形状、人读输出、搜索命中、两种参数错退出码，最后删掉夹具。
curl -fsS "${AUTH[@]}" -X PUT "$BASE/skills/smoke-cli-skill" -H 'content-type: application/json' \
  -d '{"description":"冒烟用技能：CLI 夹具","body":"## 步骤\n1. 读一遍。","allowedTools":"fs_read"}' >/dev/null
SKILL_JSON=$("$BIN" skill --data-dir "$DATA_DIR" list --json)
check "$(printf '%s' "$SKILL_JSON" | json 'd["count"] >= 1 and any(i["name"] == "smoke-cli-skill" and i["enabled"] for i in d["items"])')" \
  "True" "CLI skill list --json：形状与 GET /api/skills 一致"
check "$("$BIN" skill --data-dir "$DATA_DIR" list | grep -c 'smoke-cli-skill')" \
  "1" "CLI skill list：人读表格列出技能名"
check "$("$BIN" skill --data-dir "$DATA_DIR" search 冒烟 | grep -c 'smoke-cli-skill')" \
  "1" "CLI skill search：说明里搜到并打出技能名"

set +e
"$BIN" skill --data-dir "$DATA_DIR" show 'Bad-Name' >/dev/null 2>&1
SKILL_BAD_NAME=$?
"$BIN" skill --data-dir "$DATA_DIR" show 'no-such-skill' >/dev/null 2>&1
SKILL_MISSING=$?
set -e
check "$SKILL_BAD_NAME/$SKILL_MISSING" "2/1" \
  "CLI skill show：非法名退出码 2、不存在退出码 1（脚本能靠退出码分支）"
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/skills/smoke-cli-skill" >/dev/null

# ---- 0.83.0：描述太短是「被挑中却没读过」的头号原因，得能体检出来 ----
# 派生布尔经 HTTP 透出、doctor 有一条 warn、写入侧只拦「空」不拦「短」。
say "技能描述体检（thinDescription / skills.thin-description）"
# 直接写文件造一个没有 description 的技能：store 会回落到正文首行（「正文」2 字）。
mkdir -p "$DATA_DIR/skills/thin-smoke"
printf '%s\n' '---' 'name: thin-smoke' '---' '' '正文' >"$DATA_DIR/skills/thin-smoke/SKILL.md"
check "$(curl -fsS "${AUTH[@]}" "$BASE/skills" | json 'next(i["thinDescription"] for i in d["items"] if i["name"] == "thin-smoke")')" \
  "True" "GET /api/skills 每项带 thinDescription（空描述 → true）"
# 两项各取一次 `/api/doctor`：`json` 把结果按 Python 字面量打出来（不是 JSON），不能回灌。
check "$(curl -fsS "${AUTH[@]}" "$BASE/doctor" | json 'next(c["level"] + "/" + str(c["fixable"]) for c in d["checks"] if c["id"] == "skills.thin-description")')" \
  "warn/False" "doctor 有 skills.thin-description：warn 且 fixable:false（改描述是人的事）"
check "$(curl -fsS "${AUTH[@]}" "$BASE/doctor" | json 'any("lumen skill show" in c["remedy"] and "thin-smoke（2 字）" in c["detail"] for c in d["checks"] if c["id"] == "skills.thin-description")')" \
  "True" "该条 remedy 指向 lumen skill show，detail 点名「thin-smoke（2 字）」"
# 写入侧：空描述 200 + isError（工具调用的 HTTP 契约），短描述照写、只在 display 里标出来。
BLANK=$(curl -sS "${AUTH[@]}" -X POST "$BASE/tools/skill_write/call" \
  -H 'content-type: application/json' -d '{"arguments":{"name":"blank-smoke","description":"   ","body":"正文"}}')
check "$(echo "$BLANK" | json 'd["isError"] is True and "技能描述不能为空" in d["content"]')" \
  "True" "skill_write 空描述被拒，文案说清为什么拦"
SHORT=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/tools/skill_write/call" \
  -H 'content-type: application/json' -d '{"arguments":{"name":"short-smoke","description":"一二三四五六七八九十一","body":"正文"}}')
check "$(echo "$SHORT" | json 'd["display"]["thin_description"] is True')" "True" \
  "skill_write 11 字描述放行，display 里标 thin_description"
# 0.88.0：字数是服务端算好的一等字段（与 thinDescription 同源），列表里跟着描述走。
check "$(curl -fsS "${AUTH[@]}" "$BASE/skills" | json 'next(i["descriptionChars"] for i in d["items"] if i["name"] == "thin-smoke")')" \
  "2" "GET /api/skills 每项带 descriptionChars（空描述回落正文首行 → 2 字）"
curl -fsS "${AUTH[@]}" -X PUT "$BASE/skills/chars-smoke" \
  -H 'content-type: application/json' -d '{"description":"数一数字数","body":"正文"}' >/dev/null
check "$(curl -fsS "${AUTH[@]}" "$BASE/skills" | json 'next(str(i["descriptionChars"]) + "/" + str(i["thinDescription"]) for i in d["items"] if i["name"] == "chars-smoke")')" \
  "5/True" "写 5 字描述后 descriptionChars == 5，thinDescription 仍为 true"
curl -fsS "${AUTH[@]}" -X PUT "$BASE/skills/chars-smoke" \
  -H 'content-type: application/json' -d '{"description":"把一次发布整理成给人看的变更摘要，写清影响面与回滚方式","body":"正文"}' >/dev/null
check "$(curl -fsS "${AUTH[@]}" "$BASE/skills" | json 'next(str(i["descriptionChars"]) + "/" + str(i["thinDescription"]) for i in d["items"] if i["name"] == "chars-smoke")')" \
  "27/False" "改成 27 字后 descriptionChars == 27，且不再是 thin"
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/skills/chars-smoke" >/dev/null
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/skills/short-smoke" >/dev/null
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/skills/thin-smoke" >/dev/null

# ---- 0.91.0：四项计数全是 0 的技能是废条目，得能体检出来 ----
# 「冷」只能靠「库里有、台账里没有」判定：`skill_usage` 的 items 是台账按技能聚合出来的，
# 没事件就没有行，冷技能在 items 里连一行都不占——所以体检拿技能库全量去减「露过面」的名字。
say "冷技能体检（skills.idle）"
# `aa-` 前缀：名字升序排在 smoke 里其他技能之前，detail 的前 5 个里稳定有它们。
for name in aa-idle-cold aa-idle-seen; do
  curl -fsS "${AUTH[@]}" -X PUT "$BASE/skills/$name" \
    -H 'content-type: application/json' \
    -d '{"description":"把一次发布整理成给人看的变更摘要，写清影响面与回滚方式","body":"正文"}' >/dev/null
done
check "$(curl -fsS "${AUTH[@]}" "$BASE/doctor" | json 'next(str(c["level"] in ("warn", "fail")) + ":" + str("aa-idle-cold" in c["detail"]) + ":" + str("aa-idle-seen" in c["detail"]) + ":" + str(c["fixable"]) for c in d["checks"] if c["id"] == "skills.idle")')" \
  "True:True:True:False" "doctor 有 skills.idle：两个新技能都没事件 → warn/fail，detail 点名，且 fixable:false"
# 一次真检索命中：`skill_search` 在命中之后 bump `searched`，aa-idle-seen 就不再是「冷」。
curl -fsS "${AUTH[@]}" -X POST "$BASE/tools/skill_search/call" \
  -H 'content-type: application/json' -d '{"arguments":{"query":"aa-idle-seen"}}' >/dev/null
check "$(curl -fsS "${AUTH[@]}" "$BASE/doctor" | json 'next(str("aa-idle-seen" not in c["detail"]) + ":" + str("aa-idle-cold" in c["detail"]) for c in d["checks"] if c["id"] == "skills.idle")')" \
  "True:True" "被搜到过一次的冷技能离开冷名单（searched 一列就够），没事件的那个还在"
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/skills/aa-idle-cold" >/dev/null
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/skills/aa-idle-seen" >/dev/null

# ---- 0.94.0：数据目录在网络盘上时 flock 不保证互斥，体检要替人说出来 ----
# 真机造不出 NFS/CIFS 挂载点（`mktemp -d` 落在哪个盘由宿主机决定），所以这里不钉具体的
# fstype，只钉三条恒成立的事：① 它是固定项、等级只能是 ok/warn（网络盘上仍然能用，
# 这一项不报 fail）；② `--json` 里 `facts.fstype` 是个非空字符串（非 Linux 是 unknown）；
# ③ 挂载点靠「最长前缀」认：同一个盘上的更深目录给出同一个 fstype（不要求目录本身是挂载点）。
say "数据目录文件系统体检（data.dir-fs）"
check "$(curl -fsS "${AUTH[@]}" "$BASE/doctor" | json 'next(str(c["level"] in ("ok", "warn")) + ":" + str(c["fixable"]) for c in d["checks"] if c["id"] == "data.dir-fs")')" \
  "True:False" "GET /api/doctor 有 data.dir-fs：等级 ok/warn（网络盘只提醒，不判坏）、fixable:false"
check "$("$BIN" doctor --json --data-dir "$DATA_DIR" 2>/dev/null | json 'next(str(isinstance(c["facts"].get("fstype"), str) and c["facts"]["fstype"] != "") + ":" + str(isinstance(c["facts"].get("network"), bool)) for c in d["checks"] if c["id"] == "data.dir-fs")')" \
  "True:True" "CLI doctor --json 的 data.dir-fs 带 facts.fstype（非空字符串）与 facts.network（布尔）"
FS_TOP=$("$BIN" doctor --json --data-dir "$DATA_DIR" 2>/dev/null | json 'next(c["facts"]["fstype"] for c in d["checks"] if c["id"] == "data.dir-fs")')
FS_NESTED=$("$BIN" doctor --json --data-dir "$DATA_DIR/nested-fs-probe" 2>/dev/null | json 'next(c["facts"]["fstype"] for c in d["checks"] if c["id"] == "data.dir-fs")')
check "$([ -n "$FS_TOP" ] && [ "$FS_TOP" = "$FS_NESTED" ] && echo True || echo False)" \
  "True" "同一块盘上的更深目录解析出同一个 fstype（$FS_TOP）——挂载点靠最长前缀认，目标目录不必自己是挂载点"

# ---- 0.92.0：冷技能判据下沉到 store，终端也能一次看全 ----
# 判据（库全量 − 露过面）现在只有一个实现：`lumen_store::idle_skills`。体检 `skills.idle`
# 与 `lumen skill idle` 调的是同一个函数，所以下面这几条同时也是「两条路径同名同单」的证据。
# 两个技能只 PUT 进库、一个事件都没有 → 都是冷的；`gap-thin` 在台账里有 picked，不算。
say "冷技能 CLI（lumen skill idle）"
# 两条描述刻意不同：检索是 AND 语义的倒排索引，description 一模一样时同一个词会同时命中
# 两个技能（`searched` 一起涨），下面「命中一个、只剩另一个」的断言就失去意义了。
curl -fsS "${AUTH[@]}" -X PUT "$BASE/skills/zz-idle-a" \
  -H 'content-type: application/json' \
  -d '{"description":"把一次发布整理成给人看的变更摘要，写清回滚方式","body":"正文"}' >/dev/null
curl -fsS "${AUTH[@]}" -X PUT "$BASE/skills/zz-idle-b" \
  -H 'content-type: application/json' \
  -d '{"description":"起草周报，先把事实列清再写结论","body":"正文"}' >/dev/null
IDLE_HUMAN=$("$BIN" skill --data-dir "$DATA_DIR" idle) && IDLE_RC=0 || IDLE_RC=$?
check "$IDLE_RC" "0" "lumen skill idle 退出码 0（库里有冷技能不是错误）"
check "$(printf '%s\n' "$IDLE_HUMAN" | grep -c '^zz-idle-[ab]  ')" "2" \
  "人读输出逐行点名两个没被看见的技能（每行「名字  描述」）"
check "$(printf '%s\n' "$IDLE_HUMAN" | grep -c '最近 7 天没被看见的 2 个技能')" "1" \
  "首行报总数：最近 7 天没被看见的 2 个技能（默认 --days 7）"
IDLE_JSON=$("$BIN" skill --data-dir "$DATA_DIR" idle --json)
check "$(printf '%s' "$IDLE_JSON" | json 'str(d["total"]) + ":" + ",".join(i["name"] for i in d["idle"]) + ":" + ",".join(sorted(d["idle"][0].keys()))')" \
  "2:zz-idle-a,zz-idle-b:description,name" \
  "--json 的 total==2、名字升序，每项只有 name/description（camelCase）"
check "$(printf '%s' "$IDLE_JSON" | json 'str(d["days"]) + ":" + str(len(d["since"]) == 10)')" \
  "7:True" "--json 回显 days==7，since 是与台账同口径的 UTC 日期"
# 一次真检索命中（`回滚` 只出现在 zz-idle-a 的描述里）：`skill_search` 命中后 bump `searched`，
# zz-idle-a 就不再是冷的；`searched` 一列就够——不必被挑中、也不必被读过。
curl -fsS "${AUTH[@]}" -X POST "$BASE/tools/skill_search/call" \
  -H 'content-type: application/json' -d '{"arguments":{"query":"回滚"}}' >/dev/null
check "$("$BIN" skill --data-dir "$DATA_DIR" idle --json | json 'str(d["total"]) + ":" + ",".join(i["name"] for i in d["idle"])')" \
  "1:zz-idle-b" "被检索命中过一次的 zz-idle-a 离开冷名单，只剩 zz-idle-b"
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/skills/zz-idle-a" >/dev/null
curl -fsS "${AUTH[@]}" -X DELETE "$BASE/skills/zz-idle-b" >/dev/null

# ---- 0.95.0：会话定时任务（存储 + HTTP + CLI 同一套规则）----
# 路径是 `/api/session-schedules` 而不是 `/api/schedules`：后者是 0.94.0 的编排计划
# （teams.rs 里 GET/POST/PATCH 三条，要 rootSessionId + workflowId + cron），同一路径
# 同一方法挂两个 handler 会让 axum 的 matchit 直接 panic。表名同理。
say "会话定时任务（lumen schedule）"
SSID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"定时任务冒烟"}' | json 'd["id"]')
# 60 秒的配方：创建不立刻跑，nextRunAt 必须落在创建时刻之后（不是 <= now）。
SCHED=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/session-schedules" \
  -H 'content-type: application/json' \
  -d "{\"sessionId\":\"$SSID\",\"name\":\"冒烟·每分钟\",\"prompt\":\"把最新一条失败日志摘成三行\",\"everySecs\":60}")
CHECK_ID=$(printf '%s' "$SCHED" | json 'd["id"][:6] + ":" + str(d["everySecs"]) + ":" + str(d["enabled"]) + ":" + str(d["runs"])')
check "$CHECK_ID" "sched_:60:True:0" "POST 建一条 60 秒的（id 前缀 sched_、enabled、runs=0）"
SCHED_ID=$(printf '%s' "$SCHED" | json 'd["id"]')
check "$(printf '%s' "$SCHED" | json 'str(d["nextRunAt"] > d["createdAt"]) + ":" + str(d["lastRunAt"] is None)')" \
  "True:True" "nextRunAt 在创建时刻之后（创建不立刻跑），lastRunAt 还是 null"

check "$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules?session=$SSID" \
  | json 'str(d["count"]) + ":" + d["items"][0]["id"]')" \
  "1:$SCHED_ID" "GET 列表（?session=）能看到同一条，count=1"

SCHED_NEXT=$(printf '%s' "$SCHED" | json 'd["nextRunAt"]')
PATCHED=$(curl -fsS "${AUTH[@]}" -X PATCH "$BASE/session-schedules/$SCHED_ID" \
  -H 'content-type: application/json' -d '{"name":"冒烟·改名"}')
check "$(printf '%s' "$PATCHED" | json 'd["name"]')" "冒烟·改名" "PATCH 改名生效"
check "$(printf '%s' "$PATCHED" | json 'd["nextRunAt"]')" "$SCHED_NEXT" \
  "PATCH 只改名字不动时间表（用户只是改字，不该重置节奏）"

# CLI 与服务端同一个库：`--data-dir` 指过去就能看到刚才 HTTP 建的那条。
CLI_LIST=$("$BIN" schedule --data-dir "$DATA_DIR" list --session "$SSID") && CLI_RC=0 || CLI_RC=$?
check "$CLI_RC" "0" "lumen schedule list 退出码 0"
check "$(printf '%s\n' "$CLI_LIST" | grep -c "^$SCHED_ID  冒烟·改名  每 1 分钟  enabled  下次 ")" "1" \
  "人读输出逐字段对得上：<id>  <name>  每 N 分钟  <enabled|disabled>  下次 <RFC3339>"

# `run` 只置到期：下一次被拉到 now，runs 不动（真正执行归下一轮 tick）。
check "$("$BIN" schedule --data-dir "$DATA_DIR" run "$SCHED_ID" 2>&1)" "已排到下一轮 tick：冒烟·改名" \
  "CLI run 只排进下一轮 tick，并点名是哪一条"
RUN_STATE=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/$SCHED_ID" \
  | json 'str(d["runs"]) + ":" + d["nextRunAt"]')
check "${RUN_STATE%%:*}" "0" "run 之后 runs 仍为 0（只置到期，不算跑过一轮）"
check "$([ "$(printf '%s' "${RUN_STATE#*:}")" \< "$SCHED_NEXT" ] && echo True || echo False)" \
  "True" "run 把 nextRunAt 从 now+60s 拉到 now（早于原来的截止时刻）"

# `--every` 越界是参数错误（退出码 2），不是运行期失败。
"$BIN" schedule --data-dir "$DATA_DIR" add --session "$SSID" --name 越界 --prompt x --every 59 >/dev/null 2>&1 \
  && BAD_RC=0 || BAD_RC=$?
check "$BAD_RC" "2" "lumen schedule add --every 59 退出码 2（越界算参数错）"

check "$(curl -s -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X DELETE "$BASE/session-schedules/$SCHED_ID")" \
  "204" "DELETE 返回 204"
check "$(curl -s -o /dev/null -w '%{http_code}' "${AUTH[@]}" "$BASE/session-schedules/$SCHED_ID")" \
  "404" "删完之后 GET 单条 404"

# ---- 0.95.0：调度器真的跑（tick 15 秒）----
# 不等 60 秒：直接把 next_run_at 拨到过去，剩下交给后台 tick 自己捡起来。
# 写入格式必须与 store 的 `shift` 完全一致（UTC + 毫秒 + Z），否则字典序比较不成立。
say "定时任务调度器（到期的真的跑一轮）"
TICK_SID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"调度器冒烟"}' | json 'd["id"]')
TICK_ID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/session-schedules" \
  -H 'content-type: application/json' \
  -d "{\"sessionId\":\"$TICK_SID\",\"name\":\"冒烟·到点就跑\",\"prompt\":\"把今天的进度整理成三条\",\"everySecs\":60}" \
  | json 'd["id"]')
TICK_BEFORE=$(python3 - "$DATA_DIR" "$TICK_ID" <<'PY'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
conn.execute(
    "UPDATE session_schedules SET next_run_at = '2020-01-01T00:00:00.000Z' WHERE id = ?",
    (sys.argv[2],),
)
conn.commit()
print(conn.execute("SELECT next_run_at FROM session_schedules WHERE id = ?", (sys.argv[2],)).fetchone()[0])
PY
)
check "$TICK_BEFORE" "2020-01-01T00:00:00.000Z" "直接改库把 next_run_at 拨到过去（不用等 60 秒）"

# 最多等 30 秒（tick 15 秒 + 一轮 mock 回合的余量）。
TICK_STATE=""
for _ in $(seq 1 60); do
  TICK_STATE=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/$TICK_ID")
  [[ "$(printf '%s' "$TICK_STATE" | json 'str(d["runs"])')" == "1" ]] && break
  sleep 0.5
done
check "$(printf '%s' "$TICK_STATE" | json 'str(d["runs"]) + ":" + str(d["lastRunAt"] is not None) + ":" + str(d["lastError"] is None)')" \
  "1:True:True" "tick 跑过一轮：runs=1、lastRunAt 有值、lastError 为 null"
check "$(printf '%s' "$TICK_STATE" | json 'str(d["nextRunAt"] > "2020-01-01T00:00:00.000Z")')" \
  "True" "跑完把 nextRunAt 从过去前移（先跑后记）"

TICK_MSGS=$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$TICK_SID/messages")
check "$(printf '%s' "$TICK_MSGS" | json 'any(m["role"]=="user" and "".join(p.get("text","") for p in m.get("parts",[])).startswith("[定时] 冒烟·到点就跑") for m in d)')" \
  "True" "会话里出现以「[定时] 冒烟·到点就跑」开头的 user 消息"
check "$(printf '%s' "$TICK_MSGS" | json '",".join(m["role"] for m in d)')" \
  "user,assistant" "定时回合真的落了一问一答"
check "$(printf '%s' "$TICK_MSGS" | json '[m["meta"].get("scheduleId") for m in d if m["role"]=="user"][0]')" \
  "$TICK_ID" "user 消息的 meta.scheduleId 指向这条任务"
check "$(printf '%s' "$TICK_MSGS" | json '[m["meta"].get("scheduleName") for m in d if m["role"]=="user"][0]')" \
  "冒烟·到点就跑" "user 消息的 meta.scheduleName 记下任务名（改名后仍能说明来历）"
check "$(curl -s -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X DELETE "$BASE/session-schedules/$TICK_ID")" \
  "204" "清理调度器冒烟任务"

# ---- 0.97.0：每跑完一轮，把「这次说了什么」记到任务行上 ----
# 成功轮把 lastSummary / lastMessageId 写上去（并且顺着 id 真能查到那条 assistant 消息）；
# 失败轮不清上一次的产出。失败用「会话被删」造：mock 回合本身不会失败，删会话是调度器
# 唯一一条不需要真实 provider 就能确定失败的路径——它走的正是只写 last_error 的那条收尾
# 分支（`mark_session_schedule_run(id, …, Some("会话已删除"))`），也就是 COALESCE 要防的
# 那次调用。两轮都靠「把 next_run_at 拨到过去 + 等 tick」推动，与上一段同一套办法。
say "定时任务的结果记录（lastSummary / lastMessageId）"
RES_SID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"结果记录冒烟"}' | json 'd["id"]')
RES_ID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/session-schedules" \
  -H 'content-type: application/json' \
  -d "{\"sessionId\":\"$RES_SID\",\"name\":\"冒烟·记住这次说了什么\",\"prompt\":\"把今天的进度整理成三条\",\"everySecs\":60}" \
  | json 'd["id"]')
python3 - "$DATA_DIR" "$RES_ID" <<'RESDUE'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
conn.execute(
    "UPDATE session_schedules SET next_run_at = '2020-01-01T00:00:00.000Z' WHERE id = ?",
    (sys.argv[2],),
)
conn.commit()
RESDUE

RES_STATE=""
for _ in $(seq 1 60); do
  RES_STATE=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/$RES_ID")
  [[ "$(printf '%s' "$RES_STATE" | json 'str(d["runs"])')" == "1" ]] && break
  sleep 0.5
done
check "$(printf '%s' "$RES_STATE" | json 'str(bool(d["lastSummary"]) and "\n" not in d["lastSummary"])')" \
  "True" "成功一轮把摘要记到任务行上（lastSummary 非空、单行）"

# 摘要必须是「最后一条 assistant 消息」的文本压出来的：压平空白、取前 200 个字符、
# 超了补 …；lastMessageId 必须就是那条消息的 id（页面上要能直链过去）。
RES_SUMMARY=$(printf '%s' "$RES_STATE" | json 'd["lastSummary"]')
RES_CHECK=$(curl -fsS "${AUTH[@]}" "$BASE/sessions/$RES_SID/messages" | python3 -c 'import json,sys
sched = json.loads(sys.argv[1])
msgs = json.load(sys.stdin)
assistants = [m for m in msgs if m["role"] == "assistant"]
last = assistants[-1] if assistants else None
flat = " ".join("".join(p.get("text", "") for p in last["parts"]).split()) if last else ""
summary = sched["lastSummary"] or ""
print("%s:%s:%s:%s" % (
    last is not None and sched["lastMessageId"] == last["id"],
    bool(flat) and flat.startswith(summary.rstrip("…")),
    len(flat) > 200 and summary.endswith("…"),
    len(summary) <= 201,
))' "$RES_STATE")
check "$RES_CHECK" "True:True:True:True" \
  "lastMessageId 指向最后一条 assistant，lastSummary 是它压平后的前 200 字符 + …（≤201 字符）"

check "$(curl -s -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X DELETE "$BASE/sessions/$RES_SID")" \
  "200" "删掉会话（下一轮必然失败：会话已删除）"
python3 - "$DATA_DIR" "$RES_ID" <<'RESDUE2'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
conn.execute(
    "UPDATE session_schedules SET next_run_at = '2020-01-01T00:00:00.000Z' WHERE id = ?",
    (sys.argv[2],),
)
conn.commit()
RESDUE2

RES_FAIL=""
for _ in $(seq 1 60); do
  RES_FAIL=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/$RES_ID")
  [[ "$(printf '%s' "$RES_FAIL" | json 'str(d["runs"])')" == "2" ]] && break
  sleep 0.5
done
check "$(printf '%s' "$RES_FAIL" | python3 -c 'import json,sys
d = json.load(sys.stdin)
print("%s:%s:%s" % (d["lastError"], d["lastSummary"] == sys.argv[1], d["enabled"]))' "$RES_SUMMARY")" \
  "会话已删除:True:False" "失败一轮只写 lastError，lastSummary 原样保留（COALESCE），任务自动停用"
check "$(curl -s -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X DELETE "$BASE/session-schedules/$RES_ID")" \
  "204" "清理结果记录冒烟任务"

# ---- 0.99.0：每跑一轮写一条运行历史（ok / empty / failed）----
# 历史是「一行一轮」，与任务行上的 lastSummary/lastMessageId（只保留最近一次）不同：
# 这里要能查到「这一轮跑成了什么」。第一轮成功 → 一条 outcome=ok，且 messageId 与任务行
# 上的 lastMessageId 是同一条；再排一轮 → count 涨到 2，而不是被覆盖。
say "定时任务运行历史（每轮一条）"
HIST_SID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"运行历史冒烟"}' | json 'd["id"]')
HIST_ID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/session-schedules" \
  -H 'content-type: application/json' \
  -d "{\"sessionId\":\"$HIST_SID\",\"name\":\"冒烟·每轮留一条\",\"prompt\":\"把今天的进度整理成三条\",\"everySecs\":60}" \
  | json 'd["id"]')
python3 - "$DATA_DIR" "$HIST_ID" <<'HISTDUE'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
conn.execute(
    "UPDATE session_schedules SET next_run_at = '2020-01-01T00:00:00.000Z' WHERE id = ?",
    (sys.argv[2],),
)
conn.commit()
HISTDUE

HIST_STATE=""
for _ in $(seq 1 60); do
  HIST_STATE=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/$HIST_ID")
  [[ "$(printf '%s' "$HIST_STATE" | json 'str(d["runs"])')" == "1" ]] && break
  sleep 0.5
done
HIST_RUNS=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/$HIST_ID/runs")
check "$(python3 -c 'import json,sys
sched = json.loads(sys.argv[1])
runs = json.loads(sys.argv[2])
item = runs["items"][0]
print("%s:%s:%s:%s" % (
    len(runs["items"]), item["outcome"],
    item["messageId"] == sched["lastMessageId"], item["error"] is None))' \
  "$HIST_STATE" "$HIST_RUNS")" \
  "1:ok:True:True" \
  "GET /session-schedules/{id}/runs：一条 outcome=ok，messageId 就是任务行上的 lastMessageId，不带 error"

# 0.100.0（迁移 v22）：一行还带「跑了几步」与「停在哪」。正常一轮至少一步、
# 有话说（stopReason=text）——否则 v22 的两列只是白加。
check "$(printf '%s' "$HIST_RUNS" | json 'str(d["items"][0]["steps"] >= 1)')" \
  "True" "运行历史第一条 steps >= 1（步数真的落库）"
check "$(printf '%s' "$HIST_RUNS" | json 'str(d["items"][0]["stopReason"] == "text")')" \
  "True" "运行历史第一条 stopReason=text（正常一轮有话说）"

# 同一段提示词再跑一轮：历史是追加，不是覆盖。
python3 - "$DATA_DIR" "$HIST_ID" <<'HISTDUE2'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
conn.execute(
    "UPDATE session_schedules SET next_run_at = '2020-01-01T00:00:00.000Z' WHERE id = ?",
    (sys.argv[2],),
)
conn.commit()
HISTDUE2

for _ in $(seq 1 60); do
  HIST_STATE=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/$HIST_ID")
  [[ "$(printf '%s' "$HIST_STATE" | json 'str(d["runs"])')" == "2" ]] && break
  sleep 0.5
done
HIST_RUNS2=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/$HIST_ID/runs")
check "$(printf '%s' "$HIST_RUNS2" | json 'str(d["count"] >= 2) + ":" + ",".join(i["outcome"] for i in sorted(d["items"], key=lambda i: i["ranAt"]))')" \
  "True:ok,ok" "再跑一轮后 count>=2：历史按轮追加，两条都是 ok"

# limit 越界要响亮地错，不 clamp：静默截断会让客户端按没生效的页长算「还有没有下一轮」。
check "$(curl -s -o /dev/null -w '%{http_code}' "${AUTH[@]}" "$BASE/session-schedules/$HIST_ID/runs?limit=0")" \
  "400" "limit=0 → 400（limit 必须是 1–200 的整数）"
check "$(curl -s -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X DELETE "$BASE/session-schedules/$HIST_ID")" \
  "204" "清理运行历史冒烟任务"
# 删任务连带清历史（表里没有外键，delete_session_schedule 顺手清）：再查是 404，不是空数组——
# `{count:0,items:[]}` 会被误读成「任务还在，只是最近没跑过」。
check "$(curl -s -o /dev/null -w '%{http_code}' "${AUTH[@]}" "$BASE/session-schedules/$HIST_ID/runs")" \
  "404" "删任务后再查运行历史 → 404（不是空数组）"

# ---- 0.102.0：自动暂停与恢复（pausedReason + POST /resume）----
# 调度器判定「连续几轮没有产出」后会把任务停掉并写原因；这里直接写库造出那一刻的
# 状态（2 条 empty + enabled=0 + 原因），再验证 HTTP 侧的两件事：resume 能把它叫醒、
# 人工 PATCH enabled=false 不会留着旧原因。**没有 /pause 路由**：暂停是调度器的判断，
# 人想停就是停用（PATCH）。
say "定时任务自动暂停与恢复"
AP_SID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"自动暂停冒烟"}' | json 'd["id"]')
AP_ID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/session-schedules" -H 'content-type: application/json' \
  -d "{\"sessionId\":\"$AP_SID\",\"name\":\"冒烟·自动暂停\",\"prompt\":\"看一眼构建队列\",\"everySecs\":3600}" \
  | json 'd["id"]')
AP_BEFORE=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/$AP_ID" | json 'd["nextRunAt"]')
AP_PAUSED_STATE=$(python3 - "$DATA_DIR" "$AP_ID" <<'APPAUSE'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
base = conn.execute("SELECT COUNT(*) FROM session_schedule_runs").fetchone()[0]
conn.executemany(
    "INSERT INTO session_schedule_runs(id,schedule_id,ran_at,outcome,message_id,error,steps,stop_reason)"
    " VALUES(?,?,?,?,?,?,?,?)",
    [(f"srun_smoke_ap_{base + i}", sys.argv[2], f"2026-02-01T00:0{i + 1}:00.000Z",
      "empty", None, None, 2, "tools") for i in range(2)],
)
conn.execute(
    "UPDATE session_schedules SET enabled = 0, paused_reason = ? WHERE id = ?",
    ("连续 5 轮没有产出", sys.argv[2]),
)
conn.commit()
row = conn.execute(
    "SELECT enabled, paused_reason FROM session_schedules WHERE id = ?", (sys.argv[2],)
).fetchone()
runs = conn.execute(
    "SELECT COUNT(*) FROM session_schedule_runs WHERE schedule_id = ? AND outcome = 'empty'",
    (sys.argv[2],),
).fetchone()[0]
print(f"{runs}:{row[0]}:{row[1]}")
APPAUSE
)
check "$AP_PAUSED_STATE" "2:0:连续 5 轮没有产出" \
  "2 条 empty + enabled=0 + 原因落库（调度器自动暂停后的状态）"

AP_RESUMED=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/session-schedules/$AP_ID/resume")
check "$(printf '%s' "$AP_RESUMED" | json 'str(d["enabled"]) + ":" + str(d["pausedReason"])')" \
  "True:None" "POST …/resume → enabled=true、pausedReason=null（原因被清掉）"
check "$(printf '%s' "$AP_RESUMED" | json 'd["nextRunAt"]')" "$AP_BEFORE" \
  "恢复不改 nextRunAt（到点就照常跑，没到点保持原节奏）"

check "$(curl -s -o /dev/null -w '%{http_code}' "${AUTH[@]}" \
  -X POST "$BASE/session-schedules/sched_00000000000000000000000000000000/resume")" \
  "404" "未知 id 的 resume → 404（不是幂等成功）"

# 人工停用是「我主动关的」：必须清掉上一次自动暂停的原因，而不是留着旧解释。
python3 - "$DATA_DIR" "$AP_ID" <<'APREASON'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
conn.execute(
    "UPDATE session_schedules SET paused_reason = ? WHERE id = ?",
    ("连续 5 轮没有产出", sys.argv[2]),
)
conn.commit()
APREASON
AP_MANUAL=$(curl -fsS "${AUTH[@]}" -X PATCH "$BASE/session-schedules/$AP_ID" \
  -H 'content-type: application/json' -d '{"enabled":false}')
check "$(printf '%s' "$AP_MANUAL" | json 'str(d["enabled"]) + ":" + str(d["pausedReason"])')" \
  "False:None" "手工 PATCH enabled=false 后 pausedReason 为 null（不是留着旧原因）"

curl -s -o /dev/null "${AUTH[@]}" -X DELETE "$BASE/session-schedules/$AP_ID"
curl -s -o /dev/null "${AUTH[@]}" -X DELETE "$BASE/sessions/$AP_SID"

# ---- 0.103.0：被自动暂停的任务能拿到「为什么、下一步改什么、改成什么样」----
# 端点只读：不恢复、不改库、不调模型。这里先造出「刚被自动暂停」的状态（5 条 empty +
# enabled=0 + 原因），再验证三件事：诊断说得出「5 轮」、草稿只追加一次收敛条件、
# 没被暂停的任务也是 200（是「看建议」，不是「恢复」）。
say "定时任务抢救建议（GET /rescue）"
RS_SID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"抢救建议冒烟"}' | json 'd["id"]')
RS_ID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/session-schedules" -H 'content-type: application/json' \
  -d "{\"sessionId\":\"$RS_SID\",\"name\":\"冒烟·抢救建议\",\"prompt\":\"把今天的构建结果整理成三条\",\"everySecs\":600}" \
  | json 'd["id"]')
RS_SEEDED=$(python3 - "$DATA_DIR" "$RS_ID" <<'RSSEED'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
base = conn.execute("SELECT COUNT(*) FROM session_schedule_runs").fetchone()[0]
conn.executemany(
    "INSERT INTO session_schedule_runs(id,schedule_id,ran_at,outcome,message_id,error,steps,stop_reason)"
    " VALUES(?,?,?,?,?,?,?,?)",
    [(f"srun_smoke_rs_{base + i}", sys.argv[2], f"2026-02-03T00:0{i + 1}:00.000Z",
      "empty", None, None, 8, "max_steps") for i in range(5)],
)
conn.execute(
    "UPDATE session_schedules SET enabled = 0, paused_reason = ? WHERE id = ?",
    ("连续 5 轮没有产出（最近一次停在撞到步数上限），已自动暂停", sys.argv[2]),
)
conn.commit()
print(conn.execute(
    "SELECT COUNT(*) FROM session_schedule_runs WHERE schedule_id = ? AND stop_reason = 'max_steps'",
    (sys.argv[2],),
).fetchone()[0])
RSSEED
)
check "$RS_SEEDED" "5" "5 条 empty/max_steps 历史 + enabled=0 + 原因落库（调度器自动暂停后的状态）"

RS_RESCUE=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/$RS_ID/rescue")
check "$(printf '%s' "$RS_RESCUE" | json '"%s:%d:%d" % (str("5 轮" in d["diagnosis"]["headline"]), len(d["runs"]), len(d["suggestions"]))')" \
  "True:5:2" "GET /session-schedules/{id}/rescue：headline 含「5 轮」、runs 恰好 5 条、suggestions ≥ 2 条（按停因一条 + 间隔一条）"

# 草稿是「原文 + 一行」，不是覆盖；原文里没有收敛条件时 alreadyHasClause=false。
RS_DRAFT=$(printf '%s' "$RS_RESCUE" | json 'd["draftPrompt"]')
check "$(python3 -c 'import sys
draft = sys.argv[1]
print("%s:%s:%s" % ("收敛条件" in draft, draft.endswith("不要重复执行工具。"), draft.startswith("把今天的构建结果整理成三条")))' \
  "$RS_DRAFT")" \
  "True:True:True" "draftPrompt 末尾追加一行收敛条件、原文没被覆盖"

# 把草稿写回任务（前端「用这份草稿」= PATCH prompt），再取：认出已有条件、正文不再变长。
RS_BODY=$(python3 - "$RS_DRAFT" <<'RSBODY'
import json, sys
print(json.dumps({"prompt": sys.argv[1]}))
RSBODY
)
curl -fsS "${AUTH[@]}" -X PATCH "$BASE/session-schedules/$RS_ID" \
  -H 'content-type: application/json' -d "$RS_BODY" >/dev/null
RS_AFTER=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/$RS_ID/rescue")
check "$(python3 -c 'import json,sys
before = json.loads(sys.argv[1]); after = json.loads(sys.argv[2])
print("%s:%s:%s" % (after["alreadyHasClause"], after["draftPrompt"] == before["draftPrompt"],
                    len(after["draftPrompt"]) == len(before["draftPrompt"])))' "$RS_RESCUE" "$RS_AFTER")" \
  "True:True:True" "草稿写回后再取：alreadyHasClause=true、draftPrompt 原样不再变长"

# 没被暂停的任务也回 200（不是 409）：这个端点回答「该改什么」，不负责「恢复」。
RS_CALM_ID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/session-schedules" -H 'content-type: application/json' \
  -d "{\"sessionId\":\"$RS_SID\",\"name\":\"冒烟·没被暂停\",\"prompt\":\"把今天的进度整理成三条\",\"everySecs\":600}" \
  | json 'd["id"]')
RS_CALM_RAW=$(curl -s "${AUTH[@]}" -w $'\n%{http_code}' "$BASE/session-schedules/$RS_CALM_ID/rescue")
RS_CALM_CODE=${RS_CALM_RAW##*$'\n'}
RS_CALM_JSON=${RS_CALM_RAW%$'\n'*}
check "$RS_CALM_CODE:$(printf '%s' "$RS_CALM_JSON" | json 'd["diagnosis"]["headline"]')" \
  "200:这个任务没有被自动暂停" "未暂停任务 → 200 且 headline 是「这个任务没有被自动暂停」（不是 409）"

curl -s -o /dev/null "${AUTH[@]}" -X DELETE "$BASE/session-schedules/$RS_ID"
curl -s -o /dev/null "${AUTH[@]}" -X DELETE "$BASE/session-schedules/$RS_CALM_ID"
curl -s -o /dev/null "${AUTH[@]}" -X DELETE "$BASE/sessions/$RS_SID"

# ---- 0.104.0：改完提示词恢复之后，到底有没有变好 ----
# 一句话的验收：历史里读得到 verdict / baselineRuns / baselineOk（三列）；`resume` 留下
# 「恢复的时刻」recoveredAt；恢复后的**第一轮**把它清回 null，并且自己带上 verdict。
# 恢复前的历史用直接写库造（HTTP 没有写历史的入口），恢复后那一轮交给真 tick——
# 只有真跑一轮，「开关只用一次」才被证明。
say "定时任务恢复后的对比（recoveredAt / verdict）"
RV_SID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"恢复对比冒烟"}' | json 'd["id"]')
RV_ID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/session-schedules" \
  -H 'content-type: application/json' \
  -d "{\"sessionId\":\"$RV_SID\",\"name\":\"冒烟·恢复后有没有变好\",\"prompt\":\"把今天的进度整理成三条\",\"everySecs\":60}" \
  | json 'd["id"]')

# 1) 一条「改动之前」的历史：verdict=better、baseline_runs=5、baseline_ok=0，三项都要读得到。
#    写库而不是走 HTTP：历史没有写入口（`/run` 只置到期），这也是迁移 v24 加的三列。
RV_SEEDED=$(python3 - "$DATA_DIR" "$RV_ID" <<'RVSEED'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
conn.execute(
    "INSERT INTO session_schedule_runs(id,schedule_id,ran_at,outcome,message_id,error,steps,"
    "stop_reason,verdict,baseline_runs,baseline_ok) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
    ("srun_smoke_rv_seed", sys.argv[2], "2020-06-01T00:00:00.000Z", "empty", None, None, 2,
     "tools", "better", 5, 0),
)
conn.commit()
print("inserted")
RVSEED
)
[[ "$RV_SEEDED" == "inserted" ]] || { echo "写历史失败：$RV_SEEDED" >&2; exit 1; }
RV_RUNS=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/$RV_ID/runs")
check "$(printf '%s' "$RV_RUNS" | json \
  'str(d["items"][0]["verdict"]) + ":" + str(d["items"][0]["baselineRuns"]) + ":" + str(d["items"][0]["baselineOk"])')" \
  "better:5:0" \
  "GET /session-schedules/{id}/runs：verdict / baselineRuns / baselineOk 三列都读得到（迁移 v24）"

# 2) 恢复要留下「恢复的时刻」：这是把历史分成「改动前 / 改动后」的唯一分界点。
RV_RESUMED=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/session-schedules/$RV_ID/resume")
check "$(printf '%s' "$RV_RESUMED" | json 'str(bool(d["recoveredAt"])) + ":" + str(d["enabled"])')" \
  "True:True" "POST …/resume → recoveredAt 非空（恢复的时刻落库），enabled=true"

# 3) 恢复后的第一轮：recoveredAt 清回 null，最新一条历史带 verdict 和它的基线。
#    基线是「插入前已有的行」= 那 1 条 empty、0 轮 ok；这一轮 ok → better（1×1 > 0）。
#    不等 60 秒：把 next_run_at 拨到过去，剩下交给后台 tick。
python3 - "$DATA_DIR" "$RV_ID" <<'RVDUE'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
conn.execute(
    "UPDATE session_schedules SET next_run_at = '2020-01-01T00:00:00.000Z' WHERE id = ?",
    (sys.argv[2],),
)
conn.commit()
RVDUE
RV_STATE=""
for _ in $(seq 1 60); do
  RV_STATE=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/$RV_ID")
  [[ "$(printf '%s' "$RV_STATE" | json 'str(d["runs"])')" == "1" ]] && break
  sleep 0.5
done
RV_RUNS2=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/$RV_ID/runs?limit=1")
RV_AFTER=$(printf '%s' "$RV_STATE" | json 'str(d["recoveredAt"] is None) + ":" + str(d["runs"])')
RV_LATEST=$(printf '%s' "$RV_RUNS2" | json \
  'str(d["items"][0]["verdict"]) + ":" + str(d["items"][0]["baselineRuns"]) + ":" + str(d["items"][0]["baselineOk"])')
check "$RV_AFTER:$RV_LATEST" "True:1:better:1:0" \
  "恢复后第一轮：recoveredAt 回到 null，最新历史 verdict=better 且 baseline=1/0（对比只做一次）"

# 4) 恢复正常产出后的那一轮：verdict / outcome / stopReason 落在**同一条**历史行里。
#    判定是调度器在写历史之前算的（基线 1 条 empty、0 轮 ok；这一轮 ok → better），
#    三个字段对得上才叫「判定真的落库了」，而不是事后在页面上贴的标签。
RV_SHAPE=$(printf '%s' "$RV_RUNS2" | json \
  'str(d["items"][0]["verdict"]) + ":" + str(d["items"][0]["outcome"]) + ":" + str(d["items"][0]["stopReason"])')
check "$RV_SHAPE" "better:ok:text" \
  "恢复正常产出的那一轮历史：verdict=better / outcome=ok / stopReason=text 同一条行"

# 5) 对比只做一次：再跑一轮是普通轮（recoveredAt 已是 null），三列该一起回到 null。
#    「没比过」与「比出来是 same」必须分得开，否则 every 轮都在跟一个越来越长的历史比。
python3 - "$DATA_DIR" "$RV_ID" <<'RVDUE2'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
conn.execute(
    "UPDATE session_schedules SET next_run_at = '2020-01-01T00:00:00.000Z' WHERE id = ?",
    (sys.argv[2],),
)
conn.commit()
RVDUE2
RV_STATE2=""
for _ in $(seq 1 60); do
  RV_STATE2=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/$RV_ID")
  [[ "$(printf '%s' "$RV_STATE2" | json 'str(d["runs"])')" == "2" ]] && break
  sleep 0.5
done
RV_ORDINARY=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/$RV_ID/runs?limit=1" | json \
  'str(d["items"][0]["verdict"]) + ":" + str(d["items"][0]["baselineRuns"]) + ":" + str(d["items"][0]["baselineOk"]) + ":" + str(d["items"][0]["outcome"])')
check "$(printf '%s' "$RV_STATE2" | json 'str(d["runs"])')" "2" \
  "再跑一轮：历史照写（runs 1 → 2），对比不因为多跑一轮而消失"
check "$RV_ORDINARY" "None:None:None:ok" \
  "普通轮（没有 recoveredAt）：verdict / baselineRuns / baselineOk 全 null，这一轮照样是 ok"

curl -s -o /dev/null "${AUTH[@]}" -X DELETE "$BASE/session-schedules/$RV_ID"
curl -s -o /dev/null "${AUTH[@]}" -X DELETE "$BASE/sessions/$RV_SID"

# ---- 0.105.0：改之前的提示词还在不在，以及改了两次到底有没有变好 ----
# 0.104.0 能给结论（verdict），但用户被建议「先回退上一版」的时候，库里已经没有上一版了。
# 这一段的验收就两句话：`/rescue` 的 `previousPrompts` 能给出被替换掉的旧文案（最新在前、
# 不含当前这一版），`/attempts` 能把「恢复后的第一轮」串成时间线并给一句该不该再改的话。
say "定时任务提示词历史与恢复尝试时间线"
AT_SID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"提示词历史冒烟"}' | json 'd["id"]')
AT_ID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/session-schedules" \
  -H 'content-type: application/json' \
  -d "{\"sessionId\":\"$AT_SID\",\"name\":\"冒烟·改之前的提示词\",\"prompt\":\"把今天的进度整理成三条\",\"everySecs\":60}" \
  | json 'd["id"]')

# 1) 改两次提示词：历史留下两版旧文案，最新在前，且**不含当前这一版**。
#    当前那一版永远在 schedule.prompt 上，所以「不含当前」是结构性的，不是过滤出来的；
#    这里仍然断言一次，防的是将来有人把历史写成「含当前」。
curl -s -o /dev/null "${AUTH[@]}" -X PATCH "$BASE/session-schedules/$AT_ID" \
  -H 'content-type: application/json' -d '{"prompt":"第二版：只看失败用例"}'
curl -fsS "${AUTH[@]}" -X PATCH "$BASE/session-schedules/$AT_ID" \
  -H 'content-type: application/json' -d '{"prompt":"第三版：只看失败用例并给出复现步骤"}' >/dev/null
AT_RESCUE=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/$AT_ID/rescue")
check "$(printf '%s' "$AT_RESCUE" | json 'str(len(d["previousPrompts"]))')" "2" \
  "GET /session-schedules/{id}/rescue：改两次 → previousPrompts 两条（迁移 v25 的历史表）"
check "$(printf '%s' "$AT_RESCUE" | json \
  'str(d["previousPrompts"][0]["prompt"]) + "|" + str(d["previousPrompts"][1]["prompt"]) + "|" + str(d["schedule"]["prompt"] not in [x["prompt"] for x in d["previousPrompts"]])')" \
  "第二版：只看失败用例|把今天的进度整理成三条|True" \
  "previousPrompts 最新在前、末条是首版原文，且不含当前提示词"

# 2) 两条 worse：「恢复后第一轮」的两行，直接用写库造（HTTP 没有写历史的入口）。
#    时间倒序取最新两条都是 worse → 该建议回退上一版，而不是继续改。
python3 - "$DATA_DIR" "$AT_ID" <<'ATSEED'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
for i, at in enumerate(("2020-06-01T00:00:00.000Z", "2020-06-01T00:01:00.000Z")):
    conn.execute(
        "INSERT INTO session_schedule_runs(id,schedule_id,ran_at,outcome,message_id,error,steps,"
        "stop_reason,verdict,baseline_runs,baseline_ok) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
        ("srun_smoke_at_%d" % i, sys.argv[2], at, "failed", None, "provider 502", 0,
         "error", "worse", 3, 2),
    )
conn.commit()
print("inserted")
ATSEED
AT_ATT=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/$AT_ID/attempts")
check "$(printf '%s' "$AT_ATT" | json \
  'str(len(d["items"])) + ":" + ":".join(str(x["verdict"]) for x in d["items"]) + ":" + str(d["trend"]["attempts"]) + ":" + str(d["trend"]["regressing"])')" \
  "2:worse:worse:2:2" \
  "GET /session-schedules/{id}/attempts：只含带 verdict 的行（最新在前），trend 里两次都记成 worse"
check "$(printf '%s' "$AT_ATT" | json 'str(d["trend"]["latest"]["ranAt"]) + "|" + str(d["trend"]["advice"])')" \
  "2020-06-01T00:01:00.000Z|连续两次更差：改的方向可能错了，先回退上一版提示词再试" \
  "最新两条都 worse → trend.advice 直说「先回退上一版」，latest 与 items[0] 同一条"

# 3) limit 越界先报错：400 排在 404 之前（这里是存在的任务，只验证 400 本身）。
check "$(curl -s -o /dev/null -w '%{http_code}' "${AUTH[@]}" "$BASE/session-schedules/$AT_ID/attempts?limit=0")" \
  "400" "GET …/attempts?limit=0 → 400（limit 必须是 1–50 的整数，不静默 clamp）"

curl -s -o /dev/null "${AUTH[@]}" -X DELETE "$BASE/session-schedules/$AT_ID"
curl -s -o /dev/null "${AUTH[@]}" -X DELETE "$BASE/sessions/$AT_SID"

# ---- 0.106.0：每次恢复用的到底是哪一版提示词 ----
# 版本归属只能靠时间轴：某次恢复用的是历史里第一行 `replaced_at > ran_at` 的 prompt，
# 一版都没换过就是当前的 prompt。所以这里必须真造「改一次提示词、再落一次恢复」的
# 交错时间轴（0.105.0 那批全塞在 2020 年，按新语义会一起落到最早那一版）：
# 第一版一次「变好」→ 改 → 第二版一次「变差」→ 改 → 当前这版连续两次「没变」。
# 于是 current（第 3 版）改了 2 轮没变好、而第 1 版曾经变好过 → advice 必须指回第 1 版。
say "定时任务恢复尝试的提示词版本"
PV_SID=$(curl -fsS "${AUTH[@]}" -H 'content-type: application/json' -X POST "$BASE/sessions" \
  -d '{"title":"提示词版本冒烟"}' | json 'd["id"]')
PV_ID=$(curl -fsS "${AUTH[@]}" -H 'content-type: application/json' -X POST "$BASE/session-schedules" \
  -d "{\"sessionId\":\"$PV_SID\",\"name\":\"版本归属\",\"prompt\":\"第一版：把进度整理成三条\",\"everySecs\":600}" \
  | json 'd["id"]')

PV_SEQ=0
pv_seed() { # pv_seed RAN_AT VERDICT
  PV_SEQ=$((PV_SEQ + 1))
  python3 - "$DATA_DIR" "$PV_ID" "$1" "$2" "srun_smoke_pv_$PV_SEQ" <<'PVSEED'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
conn.execute(
    "INSERT INTO session_schedule_runs(id,schedule_id,ran_at,outcome,message_id,error,steps,"
    "stop_reason,verdict,baseline_runs,baseline_ok) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
    (sys.argv[5], sys.argv[2], sys.argv[3], "ok", None, None, 3, "end_turn",
     sys.argv[4], 3, 2),
)
conn.commit()
PVSEED
}

# 改一次提示词，把它的替换时刻夹在中间：这样「上一版」与「当前版」的恢复时间才分得开。
pv_patch() { # pv_patch PROMPT
  curl -s -o /dev/null "${AUTH[@]}" -H 'content-type: application/json' \
    -X PATCH "$BASE/session-schedules/$PV_ID" -d "{\"prompt\":\"$1\"}"
}
pv_now() { date -u +%Y-%m-%dT%H:%M:%S.%3NZ; }

pv_patch "第二版：只看失败用例"
PV_MID=$(pv_now)
sleep 0.2
pv_patch "第三版：只看失败用例并给出复现步骤"
PV_C1=$(pv_now)
sleep 0.2
PV_C2=$(pv_now)

pv_seed "2001-01-01T00:00:00.000Z" better   # 落在最早那一版（第一行 replaced_at 晚于它）
pv_seed "$PV_MID" worse                     # 落在第二版（第一版已被换掉、当前版还没生效）
pv_seed "$PV_C1" same                       # 当前那一版的两轮
pv_seed "$PV_C2" same

PV_ATT=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/$PV_ID/attempts")
check "$(printf '%s' "$PV_ATT" | json 'str(len(d["items"])) + ":" + str(len(d["versions"])) + ":" + ":".join(str(v["index"]) for v in d["versions"])')" \
  "4:3:0:1:2" \
  "GET …/attempts：versions 覆盖全部 3 版（由旧到新 0/1/2），attempts 仍是最近 4 条"
check "$(printf '%s' "$PV_ATT" | json '":".join(str(x["promptIndex"]) for x in d["items"])')" \
  "2:2:1:0" \
  "items[] 各带 promptIndex：最新两条是当前版 2，中间那条 1，最早那条 0（最新在前）"
check "$(printf '%s' "$PV_ATT" | json 'json.dumps([d["versions"][0][k] for k in ("index","preview","since","attempts","better","same","worse")], ensure_ascii=False) + "|" + str(len(d["versions"][0])) + "|" + str(isinstance(d["versions"][0]["replacedAt"], str)) + "|" + str(d["versions"][2]["replacedAt"] is None)')" \
  '[0, "第一版：把进度整理成三条", null, 1, 1, 0, 0]|11|True|True' \
  "versions[0]：键恒在（since 为 null=不知道起点）、战绩 1 次就变好；当前版 replacedAt 是 null"
check "$(printf '%s' "$PV_ATT" | json 'str(d["trend"]["advice"]) + "|" + str(d["versions"][2]["attempts"])')" \
  "这一版改了 2 轮都没变好，但第 1 版曾经变好过：先回到那一版，再换个角度重写|2" \
  "当前版 2 轮没变好、但第 1 版变好过 → advice 指回第 1 版（不是「别再改提示词了」）"

# 0.107.0：每版自带「相对上一版改了哪几句」。整句换掉就是一条 removed + 一条 added，
# 且删的排在加的前面（界面上红色行在绿色行上面）；相同行不许出现——差异行只回答
# 「改了哪几句」，把没动的上下文抄回来还得人自己找。
check "$(printf '%s' "$PV_ATT" | json 'json.dumps(d["versions"][1]["diff"], ensure_ascii=False)')" \
  '[{"kind": "removed", "text": "第一版：把进度整理成三条"}, {"kind": "added", "text": "第二版：只看失败用例"}]' \
  "versions[1].diff：一条 removed（上一版的原文）+ 一条 added，先删后加"
# 最早那一版没有「上一版」：编一段「全是新加的」会让人以为前面还删过一整版。
check "$(printf '%s' "$PV_ATT" | json 'str(len(d["versions"][0]["diff"])) + ":" + str(d["versions"][0]["diffTruncated"])')" \
  "0:False" \
  "versions[0].diff 是空数组、diffTruncated=false：没有上一版就不编差异"
check "$(printf '%s' "$PV_ATT" | json 'str("diffTruncated" in d["versions"][1]) + ":" + str(isinstance(d["versions"][1]["diffTruncated"], bool)) + ":" + str(len(d["versions"][2]["diff"]))')" \
  "True:True:2" \
  "diffTruncated 是恒在的布尔键；当前版相对第二版也是 2 条变化行（整句换掉）"

curl -s -o /dev/null "${AUTH[@]}" -X DELETE "$BASE/session-schedules/$PV_ID"
curl -s -o /dev/null "${AUTH[@]}" -X DELETE "$BASE/sessions/$PV_SID"

# ---- 0.96.0：定时任务一直在失败，体检与 CLI 都一眼看见 ----
# 不真造一次失败（provider 在这一轮里是 mock，造不出 401）：直接改库写 last_error，
# 这正是「上一次 tick 失败、用户还没修」的状态。另一条健康的任务用来证明 --failing 会过滤。
say "定时任务失败可见性（体检 + CLI）"
FAIL_SID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"失败可见性冒烟"}' | json 'd["id"]')
FAIL_ID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/session-schedules" \
  -H 'content-type: application/json' \
  -d "{\"sessionId\":\"$FAIL_SID\",\"name\":\"冒烟·一直失败\",\"prompt\":\"把最新的报错摘成三行\",\"everySecs\":60}" \
  | json 'd["id"]')
OK_ID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/session-schedules" \
  -H 'content-type: application/json' \
  -d "{\"sessionId\":\"$FAIL_SID\",\"name\":\"冒烟·好好的\",\"prompt\":\"把最新的进度摘成三行\",\"everySecs\":60}" \
  | json 'd["id"]')
python3 - "$DATA_DIR" "$FAIL_ID" <<'FAILERR'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
conn.execute(
    "UPDATE session_schedules SET last_error = ? WHERE id = ?",
    ("provider 401：invalid api key", sys.argv[2]),
)
conn.commit()
print(conn.execute("SELECT last_error FROM session_schedules WHERE id = ?", (sys.argv[2],)).fetchone()[0])
FAILERR

check "$(curl -fsS "${AUTH[@]}" "$BASE/doctor" | json '"%s:%d:%s" % (next(c["level"] for c in d["checks"] if c["id"] == "schedules.failing"), next(c["facts"]["failing"] for c in d["checks"] if c["id"] == "schedules.failing"), next(c["fixable"] for c in d["checks"] if c["id"] == "schedules.failing"))')" \
  "warn:1:False" "GET /api/doctor 出现 schedules.failing：1 条失败 → warn、fixable:false"

# 人读末尾多一行总结；健康的任务不许出现在这一批里（awk 同时数「命中失败那条」与「误入的健康那条」）。
FAIL_CLI=$("$BIN" schedule --data-dir "$DATA_DIR" list --failing)
check "$(printf '%s\n' "$FAIL_CLI" | awk -v id="$FAIL_ID" -v ok="$OK_ID" '
  index($0, id) { hit++ }
  index($0, ok) { bad++ }
  { last = $0 }
  END { printf "%d:%d:%d", hit + 0, bad + 0, (last ~ /^[0-9]+ 条一直在失败（修好后 lumen schedule run <id> 先手动排一次）$/) }')" \
  "1:0:1" "lumen schedule list --failing 只列失败的那条，末尾补一行「N 条一直在失败…」"

# 修好之后（下一轮成功会把 last_error 清回 NULL）这一项就不该再占行。
python3 - "$DATA_DIR" "$FAIL_ID" <<'FAILCLEAR'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
conn.execute("UPDATE session_schedules SET last_error = NULL WHERE id = ?", (sys.argv[2],))
conn.commit()
FAILCLEAR
check "$(curl -fsS "${AUTH[@]}" "$BASE/doctor" | json 'next((c["level"] for c in d["checks"] if c["id"] == "schedules.failing"), "absent")')" \
  "absent" "清空 last_error 之后 schedules.failing 整行不出现（不是 ok）"
curl -s -o /dev/null "${AUTH[@]}" -X DELETE "$BASE/session-schedules/$FAIL_ID"
curl -s -o /dev/null "${AUTH[@]}" -X DELETE "$BASE/session-schedules/$OK_ID"

# ---- 0.108.0：跨任务的「停因与恢复」透视 ----
# 与前面每段都不同，这条端点没有 id：它问的是「我另外几条任务是不是也卡在同一个
# 地方」。前面每一段收尾都删掉了自己的任务（历史随之清空），所以到这里 runs 表是
# 空的，可以断言精确数字：max_steps ×2（都带 verdict=worse）+ empty ×1。
say "跨任务停因透视（GET /insights）"
IN_SID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"跨任务透视冒烟"}' | json 'd["id"]')
IN_ID_A=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/session-schedules" \
  -H 'content-type: application/json' \
  -d "{\"sessionId\":\"$IN_SID\",\"name\":\"冒烟·步数打满 A\",\"prompt\":\"把最新的构建日志摘成三行\",\"everySecs\":3600}" \
  | json 'd["id"]')
IN_ID_B=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/session-schedules" \
  -H 'content-type: application/json' \
  -d "{\"sessionId\":\"$IN_SID\",\"name\":\"冒烟·步数打满 B\",\"prompt\":\"把最新的构建日志摘成五行\",\"everySecs\":3600}" \
  | json 'd["id"]')
IN_ID_C=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/session-schedules" \
  -H 'content-type: application/json' \
  -d "{\"sessionId\":\"$IN_SID\",\"name\":\"冒烟·空产出\",\"prompt\":\"看看有没有新内容\",\"everySecs\":3600}" \
  | json 'd["id"]')
# 时间用「此刻往前几分钟」而不是写死的日期：insights 按最近 30 天聚合，写死的老日期
# 会被窗口挡在外面，测出来只说明「什么都没统计到」。
# 0.109.0 的 targets：两条任务各 2 轮 max_steps（进名单、同轮数按名字升序），
# 一条任务 3 轮 empty（不进名单——empty 指向提示词，不是容量）。
python3 - "$DATA_DIR" "$IN_ID_A" "$IN_ID_B" "$IN_ID_C" <<'INSEED'
import datetime, sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
now = datetime.datetime.utcnow()
def at(minutes):
    return (now - datetime.timedelta(minutes=minutes)).strftime("%Y-%m-%dT%H:%M:%S.000Z")
rows = [
    (sys.argv[2], at(6), "failed", "provider 502", 12, "max_steps", None),
    (sys.argv[2], at(5), "failed", "provider 502", 12, "max_steps", None),
    (sys.argv[3], at(4), "empty", None, 12, "max_steps", None),
    (sys.argv[3], at(3), "empty", None, 12, "max_steps", None),
    (sys.argv[4], at(2), "empty", None, 3, "empty", None),
    (sys.argv[4], at(1), "empty", None, 3, "empty", None),
    (sys.argv[4], at(0), "empty", None, 3, "empty", None),
]
conn.executemany(
    "INSERT INTO session_schedule_runs(id,schedule_id,ran_at,outcome,message_id,error,steps,"
    "stop_reason,verdict,baseline_runs,baseline_ok) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
    [(f"srun_smoke_ins_{i}", r[0], r[1], r[2], None, r[3], r[4], r[5],
      r[6], 4 if r[6] else None, 0 if r[6] else None) for i, r in enumerate(rows)],
)
conn.commit()
INSEED

IN_INSIGHT=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/insights")
check "$(printf '%s' "$IN_INSIGHT" | json 'd["byStopReason"][0]["reason"] + ":" + str(d["byStopReason"][0]["runs"])')" \
  "max_steps:4" "insights 按停因归堆：max_steps 4 轮排在 byStopReason[0]（runs 降序）"
check "$(printf '%s' "$IN_INSIGHT" | json '"%d:%d:%d:%d" % (d["runs"], d["tasks"], d["days"], len(d["byStopReason"]))')" \
  "7:3:30:2" "insights 计数：7 轮 / 3 条任务 / 缺省 30 天 / 两桶（max_steps、empty）"
check "$(printf '%s' "$IN_INSIGHT" | json '0 < len(d["advice"]) <= 3 and any("步数上限" in a for a in d["advice"])')" \
  "True" "insights 顶层 advice 非空（0–3 条）：近一半撞步数上限 → 容量问题，不是措辞问题"
check "$(printf '%s' "$IN_INSIGHT" | json 'len(d["targets"])')" \
  "2" "insights.targets 只列反复撞 max_steps 的任务：两条"
check "$(printf '%s' "$IN_INSIGHT" | json '",".join(t["name"] for t in d["targets"])')" \
  "冒烟·步数打满 A,冒烟·步数打满 B" "insights.targets 顺序：轮数降序、同轮数按名字升序"
check "$(printf '%s' "$IN_INSIGHT" | json '"冒烟·空产出" not in [t["name"] for t in d["targets"]]')" \
  "True" "insights.targets 不含 empty 停因的任务（那是提示词问题，不是容量问题）"
check "$(curl -s -o /dev/null -w '%{http_code}' "${AUTH[@]}" \
  "$BASE/session-schedules/insights?days=0")" \
  "400" "insights?days=0 → 400（窗口参数不静默 clamp）"
for id in "$IN_ID_A" "$IN_ID_B" "$IN_ID_C"; do
  curl -s -o /dev/null "${AUTH[@]}" -X DELETE "$BASE/session-schedules/$id"
done
curl -s -o /dev/null "${AUTH[@]}" -X DELETE "$BASE/sessions/$IN_SID"

# ---- 0.110.0：改完步数上限，到底有没有用 ----
# 上一段收尾把任务连同历史一起删了，所以这里 runs 表又是空的，可以断言精确数字。
# 「没有变更记录 → capacity 为 null」只能放在最前：这个脚本只有一个实例，PATCH 一次
# 之后就没有「从没改过」的状态可看了。
say "步数上限的后续（GET /insights 的 capacity）"
CAP_SID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/sessions" -H 'content-type: application/json' \
  -d '{"title":"容量后续冒烟"}' | json 'd["id"]')
CAP_ID=$(curl -fsS "${AUTH[@]}" -X POST "$BASE/session-schedules" \
  -H 'content-type: application/json' \
  -d "{\"sessionId\":\"$CAP_SID\",\"name\":\"冒烟·原本打满步数\",\"prompt\":\"把仓库里所有测试逐个读一遍\",\"everySecs\":3600}" \
  | json 'd["id"]')
check "$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/insights" | json 'd["capacity"] is None')" \
  "True" "没改过容量 → capacity 为 null（不是 pending）"

# 变更**之前**撞过一次上限：这条任务因此进入「原本撞线」的样本集合。
python3 - "$DATA_DIR" "$CAP_ID" <<'CAPBEFORE'
import datetime, sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
at = (datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(minutes=5)).strftime("%Y-%m-%dT%H:%M:%S.000Z")
conn.execute(
    "INSERT INTO session_schedule_runs(id,schedule_id,ran_at,outcome,message_id,error,steps,"
    "stop_reason,verdict,baseline_runs,baseline_ok) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
    ("srun_smoke_cap_before", sys.argv[2], at, "failed", None, "超过 12 步", 12, "max_steps",
     None, None, None),
)
conn.commit()
CAPBEFORE
check "$(curl -fsS "${AUTH[@]}" -X PATCH "$BASE/settings" -H 'content-type: application/json' \
  -d '{"maxTurnSteps":24}' | json 'd["maxTurnSteps"]')" \
  "24" "PATCH /api/settings 把步数上限从 12 提到 24"
check "$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/insights" \
  | json '"%s:%s:%s:%d" % (d["capacity"]["verdict"], d["capacity"]["field"], d["capacity"]["fromValue"], d["capacity"]["toValue"])')" \
  "pending:maxTurnSteps:12:24" "改完还没跑过 → capacity.verdict == pending（不知道，不是没用）"
check "$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/insights" | json 'd["capacity"]["runs"]')" \
  "0" "pending 的 runs 是 0：变更之后还没有轮次"

# 变更**之后**又撞了一次：调高了也没解决。
#
# 0.111.0 起回访窗口的上界是「下一次改动」（最新一次是 now），未来的时间戳不再
# 属于任何窗口。所以这里等过几十毫秒再写「现在」的轮次——让 ran_at 落在
# changedAt 与 now 之间，而不是把时间戳推到将来。
sleep 0.1
python3 - "$DATA_DIR" "$CAP_ID" <<'CAPHIT'
import datetime, sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
at = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%f")[:-3] + "Z"
conn.execute(
    "INSERT INTO session_schedule_runs(id,schedule_id,ran_at,outcome,message_id,error,steps,"
    "stop_reason,verdict,baseline_runs,baseline_ok) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
    ("srun_smoke_cap_hit", sys.argv[2], at, "failed", None, "超过 24 步", 24, "max_steps",
     None, None, None),
)
conn.commit()
CAPHIT
CAP_INSIGHT=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/insights")
check "$(printf '%s' "$CAP_INSIGHT" | json '"%s:%d:%d" % (d["capacity"]["verdict"], d["capacity"]["runs"], d["capacity"]["stillMaxSteps"])')" \
  "no-effect:1:1" "变更后又撞线 → no-effect；runs=1、stillMaxSteps=1"

# 再造一条成功轮：`runs` 增加，`stillMaxSteps` 不动，结论仍是 no-effect
# （一次没撞不能洗白上一次）。
sleep 0.1
python3 - "$DATA_DIR" "$CAP_ID" <<'CAPOK'
import datetime, sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
at = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%f")[:-3] + "Z"
conn.execute(
    "INSERT INTO session_schedule_runs(id,schedule_id,ran_at,outcome,message_id,error,steps,"
    "stop_reason,verdict,baseline_runs,baseline_ok) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
    ("srun_smoke_cap_ok", sys.argv[2], at, "ok", "msg_smoke_cap_ok", None, 8, "text",
     None, None, None),
)
conn.commit()
CAPOK
check "$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/insights" \
  | json '"%s:%d:%d" % (d["capacity"]["verdict"], d["capacity"]["runs"], d["capacity"]["stillMaxSteps"])')" \
  "no-effect:2:1" "多一轮成功 → runs 增加到 2，stillMaxSteps 仍是 1（结论不因此变好）"

# ---- 0.111.0：连续两次调高都没用之后，承认「步数不是瓶颈」 ----
# 只改过一次时不能下这个结论：一次撞线可能是临时加了个大任务。
check "$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/insights" \
  | json '"%d:%s" % (d["capacity"]["noEffectStreak"], d["capacity"]["advice"])')" \
  "1:None" "只调高一次 → noEffectStreak=1 且 advice 为 null（一次说明不了什么）"

# 第二次调高：24 → 32，然后仍然撞线。
check "$(curl -fsS "${AUTH[@]}" -X PATCH "$BASE/settings" -H 'content-type: application/json' \
  -d '{"maxTurnSteps":32}' | json 'd["maxTurnSteps"]')" \
  "32" "再 PATCH 一次：步数上限 24 → 32"
sleep 0.1
python3 - "$DATA_DIR" "$CAP_ID" <<'CAPSTREAK'
import datetime, sqlite3, sys
conn = sqlite3.connect(sys.argv[1] + "/lumen.db", timeout=10)
at = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%f")[:-3] + "Z"
conn.execute(
    "INSERT INTO session_schedule_runs(id,schedule_id,ran_at,outcome,message_id,error,steps,"
    "stop_reason,verdict,baseline_runs,baseline_ok) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
    ("srun_smoke_cap_streak", sys.argv[2], at, "failed", "msg_smoke_cap_streak", "超过 32 步", 32,
     "max_steps", None, None, None),
)
conn.commit()
CAPSTREAK
CAP_STREAK=$(curl -fsS "${AUTH[@]}" "$BASE/session-schedules/insights")
check "$(printf '%s' "$CAP_STREAK" | json 'd["capacity"]["noEffectStreak"]')" \
  "2" "两次调高都没用 → noEffectStreak=2"
check "$(printf '%s' "$CAP_STREAK" | json '"步数不是瓶颈" in (d["capacity"]["advice"] or "")')" \
  "True" "advice 说「步数不是瓶颈」，并带那两次改动（12 → 24，再 24 → 32）"
check "$(printf '%s' "$CAP_STREAK" | json '"%s|%s" % (d["targets"][0]["scheduleId"], d["targets"][0]["lastMessageId"])')" \
  "$CAP_ID|msg_smoke_cap_streak" "targets[0].lastMessageId 指向最近那轮 max_steps 的消息（可直接点进去）"

curl -s -o /dev/null "${AUTH[@]}" -X DELETE "$BASE/session-schedules/$CAP_ID"
curl -s -o /dev/null "${AUTH[@]}" -X DELETE "$BASE/sessions/$CAP_SID"

printf '\n\033[1m通过 %d 项，失败 %d 项\033[0m（日志：%s/server.log）\n' "$PASS" "$FAIL" "$DATA_DIR" 
[[ "$FAIL" -eq 0 ]]
