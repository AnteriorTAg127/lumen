# 里程碑 F：协作与远程

> 目标：让 Lumen 从"一个人一台机器"变成"一个人多台机器、几个人同一套上下文"。三件事按依赖顺序落地：**设备配对 → 会话同步 → 远程执行**。

## 1. 为什么是这三件事

前面五个里程碑把单机能力做齐了（对话、工具、上下文、记忆、编排、成本治理）。真实使用的痛点变成：

- 家里台式机与笔记本各有一份 `~/.lumen`，同一个话题要重新讲一遍；
- 团队里想把一次排障的完整对话交给同事，现在只能导出 markdown（丢结构、丢工具调用、丢附件）；
- 想在笔记本上让台式机跑一条命令（那台机器才有 GPU / 内网权限），只能 SSH 过去手工搬。

对应三条能力：**认得出对方**（配对）、**搬得动上下文**（同步）、**借得到算力**（远程执行）。

## 2. 安全模型（先定这个，其余都服从它）

| 资产 | 存放位置 | 说明 |
| --- | --- | --- |
| 设备密钥 | 各自机器 `devices/<id>.key`（0600） | 32 字节随机；**只在本机明文**，对端只存 `sha256` |
| 设备登记 | 每台机器 `devices` 表 | id、名字、平台、密钥哈希、能力、最后在线时间、撤销时间 |
| 配对码 | 被配对端 `pairing_codes` 表 | 6 位数字、10 分钟、一次性、错误 5 次即作废 |
| 同步包 | 导出端生成，导入端消费 | AES-256-GCM，密钥 = `HKDF-SHA256(设备密钥, "lumen-sync-v1")` |
| 远程调用 | 每次一个短期票据 | HMAC-SHA256(设备密钥, method|path|body_sha256|ts|nonce)，5 分钟有效 |

三条铁律：

1. **默认关闭**：不配对就没有任何入站信任；`LUMEN_ALLOW_REMOTE=1` 才监听非回环地址（沿用现有行为）。
2. **权限最小**：设备有 `scopes`（`sync` / `remote_tools` / `admin`），配对时按最小集合发放，界面可随时收回。
3. **可审计**：所有跨设备动作写 `device_events`（谁、调了什么、结果、耗时），与本地 trace 同源展示。

## 3. 数据模型（迁移 v5，`SCHEMA_VERSION = 5`）

```sql
CREATE TABLE devices (
  id            TEXT PRIMARY KEY,              -- dev_<uuid>
  name          TEXT NOT NULL,
  platform      TEXT NOT NULL DEFAULT '',      -- linux-x86_64 / windows-x86_64 / ...
  role          TEXT NOT NULL DEFAULT 'peer',  -- self | peer
  secret_hash   TEXT NOT NULL,                 -- sha256(设备密钥)；self 行可以为空串
  scopes        TEXT NOT NULL DEFAULT '[]',    -- JSON 数组
  base_url      TEXT NOT NULL DEFAULT '',      -- peer 的 http://host:port
  last_seen_at  TEXT,
  revoked_at    TEXT,
  meta          TEXT NOT NULL DEFAULT '{}',
  created_at    TEXT NOT NULL,
  updated_at    TEXT NOT NULL
);

CREATE TABLE pairing_codes (
  code        TEXT PRIMARY KEY,     -- 6 位数字
  created_at  TEXT NOT NULL,
  expires_at  TEXT NOT NULL,
  attempts    INTEGER NOT NULL DEFAULT 0,
  consumed_at TEXT,
  device_id   TEXT
);

CREATE TABLE sync_bundles (
  id            TEXT PRIMARY KEY,   -- sync_<uuid>
  session_id    TEXT NOT NULL,
  direction     TEXT NOT NULL,      -- export | import
  peer_id       TEXT,
  bytes         INTEGER NOT NULL DEFAULT 0,
  sha256        TEXT NOT NULL DEFAULT '',
  status        TEXT NOT NULL,      -- ready | applied | failed
  message       TEXT,
  created_at    TEXT NOT NULL
);

CREATE TABLE sync_conflicts (
  id          TEXT PRIMARY KEY,
  session_id  TEXT NOT NULL,
  entity      TEXT NOT NULL,   -- message | block | document
  entity_id   TEXT NOT NULL,
  local_json  TEXT NOT NULL,
  remote_json TEXT NOT NULL,
  resolution  TEXT NOT NULL DEFAULT 'pending', -- pending | local | remote | merged | dismissed
  created_at  TEXT NOT NULL,
  resolved_at TEXT
);

CREATE TABLE device_events (
  id           TEXT PRIMARY KEY,
  device_id    TEXT NOT NULL,
  direction    TEXT NOT NULL,   -- in | out
  action       TEXT NOT NULL,   -- pair | sync_export | sync_import | tool_call
  target       TEXT NOT NULL DEFAULT '',
  status       TEXT NOT NULL,   -- ok | denied | error
  detail       TEXT NOT NULL DEFAULT '',
  duration_ms  INTEGER NOT NULL DEFAULT 0,
  created_at   TEXT NOT NULL
);

CREATE INDEX idx_devices_last_seen ON devices(last_seen_at DESC);
CREATE INDEX idx_sync_bundles_session ON sync_bundles(session_id, created_at DESC);
CREATE INDEX idx_sync_conflicts_pending ON sync_conflicts(session_id, resolution);
CREATE INDEX idx_device_events_device ON device_events(device_id, created_at DESC);
```

`self` 行在首次启动时写入（`role='self'`），用于界面显示本机身份与生成密钥。

## 4. 设备配对

### 4.1 流程（两端都是 Lumen，无中心服务）

```
被配对端（台式机）                         配对端（笔记本）
lumen pair:serve                          lumen pair http://desk:7787 --name 笔记本
  POST /api/pair/codes                    → 输入 8 位码（或 --code 直接给）
  返回 {code, expiresAt}                    POST /api/pair/claim {code, name, platform, secretHash, scopes}
                                            ← {deviceId, peer:{id,name,platform,baseUrl}, scopes}
  界面自动刷新设备列表                       写入 devices 表（两台机器各一条 peer 行）
```

- 配对码 6 位数字（避开易混字符，只从 `23456789` 取），10 分钟过期，一次性；
- 错误尝试 5 次后该码作废（防爆破），并写 `device_events(action='pair', status='denied')`；
- 配对成功后双方各存对方的 `id + base_url + 名称`，密钥**不传给对方**（对方只拿哈希）；
- 双向确认：配对端拿到 `peer.id` 后调一次 `GET /api/devices/self` 校验，失败则回滚本地写入。

### 4.2 CLI

| 命令 | 作用 |
| --- | --- |
| `lumen pair serve [--ttl 600]` | 生成配对码并打印，等对方来认领（前台，Ctrl-C 结束） |
| `lumen pair <url> --name <名字> [--code <码>] [--scopes sync,remote_tools]` | 向对端发起配对；不给 `--code` 时交互输入 |
| `lumen device list [--json]` | 已配对设备、能力、最后在线、是否撤销 |
| `lumen device revoke <id>` | 撤销（删本地登记 + 通知对端尽力删除） |

### 4.3 端点

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| POST | `/api/pair/codes` | 生成本机配对码（需已登录本机） |
| POST | `/api/pair/claim` | 用配对码登记一台设备（**免登录**，只认码 + 限速） |
| GET | `/api/devices` | 设备列表（含 self） |
| GET | `/api/devices/self` | 本机身份（id/name/platform/scopes/baseUrl） |
| PATCH | `/api/devices/{id}` | 改名、改 scopes、改 baseUrl |
| DELETE | `/api/devices/{id}` | 撤销并删除 |
| GET | `/api/device-events` | 审计流水（`?deviceId=&limit=`） |

## 5. 会话同步

### 5.1 同步包（自包含）

导出把一次会话打成 zip（复用已有 `zip` 依赖），内含：

```
manifest.json           # 版本、导出端、会话元信息、条目清单与 sha256
session.json            # Session 行
messages.jsonl          # 逐条 Message（保持 seq 顺序）
blocks.json              # 上下文折叠块
documents/               # 本次会话引用到的文档正文 + 分片元信息
attachments/             # 图片/文件（按 sha256 命名，天然去重）
memory.json              # 与会话相关（session scope）的记忆
```

- `manifest.json` 里每个文件带 sha256，导入前先整体校验；
- 整个 zip 用 AES-256-GCM 加密（密钥来自设备密钥派生），文件名加 `.lumensync`；
- `keepContent=false` 的文档只带元信息（正文不导出），导入端标 `bodyMissing`。

### 5.2 合并规则（重要）

同步是**追加式合并**，永不静默丢消息：

| 实体 | 键 | 冲突判定 | 处理 |
| --- | --- | --- | --- |
| Session | `id` | 同 id 标题/设置不同 | 取 `updatedAt` 较新者，另一份进 `sync_conflicts` |
| Message | `id` | 同 id 内容不同（哈希不一致） | 保留本地，远端进 `sync_conflicts`（`entity='message'`） |
| Message | `id` 本地不存在 | — | 按 (seq, createdAt) 插入并重排 seq |
| Block | `id` | 同 id 摘要不同 | 同上，记冲突 |
| Document | `contentHash` | 同哈希不同 id | 视为同一文档，复用本地 id（不重复入库） |
| Memory | `contentHash` | 同内容 | 合并 importance 取大，scope 取更宽 |
| Plugin | `id` | 导入真的改了本机配置/启用状态 | 留下 `entity='plugin'` 冲突（`sessionId` 空，设备级），协作页逐条选「本机 / 对方」 |

- 导入后为会话打 `meta.syncedFrom = {deviceId, at}`，界面显示来源徽标；
- 冲突不阻塞导入：先全部落库，再在「协作」页列出待处理冲突，逐条选 本地/远端/合并；
- 冲突解决调 `POST /api/sync/conflicts/{id}/resolve {resolution}`，`merged` 需带 `content`；
- 插件冲突单独走 `POST /api/sync/conflicts/{id}/apply {resolution}`：`local` 只标记（保留本机当前值），
  `remote` 把包里那份配置与启用状态真的写回本机（逐键过清单校验，`••••` 占位不写回），
  `merged`/`dismissed` 只标记；`/resolve` 语义不变（任何实体都只改状态）。

### 5.3 端点

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| POST | `/api/sync/export` | `{sessionIds[], includeDocuments?, includeAttachments?}` → 返回 `.lumensync` 字节流（`application/octet-stream`） |
| POST | `/api/sync/import` | multipart 上传 `.lumensync` → `{sessionId, applied:{messages,blocks,documents,memories}, conflicts:[…]}` |
| GET | `/api/sync/bundles` | 导出/导入历史 |
| GET | `/api/sync/conflicts` | 待处理冲突（`?sessionId=`） |
| POST | `/api/sync/conflicts/{id}/resolve` | 解决冲突（只改状态） |
| POST | `/api/sync/conflicts/{id}/apply` | 裁决插件状态冲突（`remote` 会真的写回本机插件配置） |
| POST | `/api/sync/push` | `{deviceId, sessionIds[]}` 直接推到已配对设备（服务端内部完成 export→POST→import） |
| POST | `/api/sync/pull` | `{deviceId, sessionIds[]}` 从对端拉取 |

### 5.4 推送/拉取的方向

- `push`：本机导出 → `POST {peer.baseUrl}/api/sync/import`（带 HMAC 票据）→ 对端返回统计；
- `pull`：先 `POST {peer}/api/sync/export` 拿到字节流 → 本机导入；
- 两端版本不一致时拒绝（`manifest.schemaVersion` 高于本机 → 400 提示升级）。

## 6. 远程执行

### 6.1 定位

不是"远程 shell"，而是**把工具调用代理到已配对设备**：模型在本机决定调 `remote__<device>__shell`，本机把参数发给对端，对端用它自己的审批与人设白名单执行，结果回传。

- 工具名：`remote__{deviceId}__{toolName}`，在工具注册表里作为动态源出现（`ToolSource::Remote { deviceId, tool }`）；
- 只有 `scopes` 含 `remote_tools` 的设备可被远程执行；
- 对端的 `ApprovalMode` 生效（默认 `ask`）：远端挂起审批 → 对端界面弹窗 → 用户决定 → 结果回传，本机 SSE 显示「等待对端批准」；
- 只代理 `read_only` 或显式 allowlist 的工具；写文件/`shell` 需要在 `devices.meta.remoteTools` 里显式开（默认 `["fs_read","fs_list","fs_grep","fs_glob","time_now"]`）。

### 6.2 调用链

```
本机 agent → registry.call("remote__dev_1__fs_read")
  → RemoteTools::call
    → POST {peer}/api/remote/invoke  (HMAC 票据, body: {tool, args, sessionRef, approvalMode})
      → 对端校验票据 + scope + allowlist
      → 对端 ToolRegistry.call（走自己的审批）
      → 返回 {content, display, isError, durationMs}
  → 包成 ToolOutput，display 加 {kind:"remote", deviceId, tool, durationMs}
```

- 票据：`X-Lumen-Device`、`X-Lumen-Ts`、`X-Lumen-Nonce`、`X-Lumen-Signature`；对端用 5 分钟窗口 + nonce 去重（内存 LRU 4096）；
- 超时：单次 120 秒，超时返回 `isError: true`（不自动重试，避免远端重复副作用）；
- 事件：复用 `toolStarted/toolFinished`，`display.kind='remote'`，另加 `RemoteApprovalPending`（前端显示"等待对端"）。

### 6.3 端点

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| POST | `/api/remote/invoke` | 接收远程工具调用（设备票据认证，非浏览器会话） |
| GET | `/api/remote/tools` | 本机对外开放的工具清单与 allowlist |
| PATCH | `/api/devices/{id}` | `meta.remoteTools` 增删允许的工具 |

## 7. 前端（协作页）

- 侧栏新增「协作」入口（`Page='collab'`）；
- **设备** Tab：本机身份卡（名称/平台/设备 id/最后在线）、配对码生成（大字 6 位 + 倒计时 + 复制）、已配对设备卡（在线点、scopes 徽标、最后在线、撤销）、配对引导（两端命令各一段可复制）；
- **同步** Tab：会话多选 → 导出下载 / 推送到设备 / 从设备拉取；历史列表（方向、字节、状态、时间）；冲突列表（左侧本地、右侧远端、逐条选本地/远端/合并）；插件状态冲突同一列表里带「插件」徽标，两栏展示 `enabled` 与配置键值（密钥显示 `••••`），按钮文案为「保留本机 / 用对方」，走 `/apply`；
- **审计** Tab：`device_events` 流水（方向、动作、目标、状态、耗时），支持按设备筛选；
- 远程执行结果在对话里显示为带设备徽标的工具卡片（`remote · 台式机`），等待对端批准时显示脉冲状态。

## 8. 落地清单

| 步骤 | 内容 | 验收 |
| --- | --- | --- |
| F1 | 迁移 v5 + `crates/lumen-store/src/devices.rs`（设备/配对码/审计）+ 配对端点 + `lumen pair`/`lumen device` CLI | 两台本地实例互相配对成功；错误码 5 次作废；撤销后调用 403 |
| F2 | 同步包导出/导入 + 合并 + 冲突表 + `/api/sync/*` | 同一会话双向互推两次不产生重复消息；冲突可见可解；加密包无法被明文读出 |
| F3 | 远程工具代理（`ToolSource::Remote` + `DynamicTools`）+ 票据校验 + allowlist + 前端设备徽标 | 本机调 `remote__dev__fs_read` 拿到对端文件内容；写工具默认被拒；票据过期/重放被拒 |
| F4 | 前端「协作」页三 Tab + README/API 文档 + smoke 断言 | `tsc`/`pnpm build` 通过；smoke 新增 ≥14 项；截图浅/深/移动 |

## 9. 验收标准

- `cargo test --workspace` 全绿（新增 devices/sync/remote 测试 ≥20 个）；
- `scripts/smoke.sh` ≥146 项全绿（新增配对 4、同步 5、远程 3、审计 2）；
- `cargo clippy --workspace --all-targets -- -D warnings` 零告警；
- 两台实例（7787/7788）真实配对、互推一个会话、远程读一个文件，全部通过；
- 版本 **0.8.0**，tag `v0.8.0-f`。

## 10. 风险与取舍

| 风险 | 处理 |
| --- | --- |
| 配对码被爆破 | 6 位 + 10 分钟 + 5 次上限 + 每 IP 限速 10 次/分钟 |
| 同步包泄露 | 必须加密；密钥不落盘到对端；导入前校验每文件 sha256 |
| 远程执行成为后门 | 默认只读白名单、默认 `ask` 审批、写工具需显式开启、全量审计 |
| seq 冲突 | 导入后按 (createdAt, 原 seq, id) 重排并整体重写受影响会话的 seq |
| 大包内存 | 导出流式写临时文件后返回（不整体进内存），单包上限 512 MB |
| 版本错配 | `manifest.schemaVersion` > 本机 → 拒绝并提示升级；低于本机走迁移兼容 |

本轮不做：中心化 relay（需要服务器与账号体系）、多人实时协同编辑（CRDT）、跨设备模型凭据共享（安全边界太模糊）。