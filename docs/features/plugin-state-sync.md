# 插件状态进同步（已实现）

> 状态：**0.17.0 已落地**（后端 + 测试 + 文档；`lumen plugin sync` CLI 子命令与 smoke 由发布接线统一补）。
> 改动集中在 `crates/lumen-agent/src/sync.rs`、`crates/lumen-api/src/routes/sync.rs`、`crates/lumen-api/src/openapi.rs`。
>
> 背景：`crates/lumen-agent/src/sync.rs` 原来只同步**会话级**数据（会话、消息、记忆、折叠块、附件索引），
> 插件状态（启用情况 + 配置）走本机 `plugin-config/` 与 `plugins/*`，靠 `POST /api/plugins/export` / `import`
> 或 bundle 文件手动搬运。本文说明怎么把它接进设备同步，以及为什么不能照搬会话包。

## 一、为什么不能把插件状态塞进同步包

| 维度 | 会话级同步包 | 插件状态 |
| --- | --- | --- |
| 粒度 | 一次会话 | 整台设备的插件集合 |
| 归属 | 谁导出算谁的 | 插件目录是设备本地事实，配置里有密钥、有路径 |
| 冲突语义 | 消息按 `seq` 三方合并，人可裁决 | 「配置哪边对」没有客观答案，只能按键覆盖或人工选 |
| 体积 | 可能几十 MiB（消息 + 附件索引） | 很小（几百字节 ~ 几 KiB），但**含敏感值** |
| 触发 | 用户主动导出/推送一次会话 | 想「设备一装好就同步过来」，可以自动 |

结论：做成**同一条通道、不同的 payload 类型**——包格式升级到 `LMNSYNC2`，用 `kind` 字段区分
`session` 与 `plugin-state`，密钥派生按 schema 版本分叉。

## 二、包格式（实现）

```
LMNSYNC2 | 12B nonce | AES-256-GCM(kind, json)
json = { "schema": 2, "kind": "plugin-state", "deviceId": "...", "generatedAt": "...",
         "includeSecrets": false,
         "plugins": [ { "id": "probe", "version": "0.1.0", "enabled": true,
                        "minLumen": null, "config": { "endpoint": "http://seed.local" },
                        "redacted": ["api_key"] } ],
         "redacted": ["api_key"] }
```

- 密钥派生：`HKDF-SHA256(secret, salt, info="bundle")`，`schema=2` 用 salt `"lumen-sync-v2"`，
  `schema=1` 保留 `"lumen-sync-v1"`。AAD 取包前 8 字节魔数。
- 解包按魔数选 KDF：`LMNSYNC2` → schema 2，`LMNSYNC1` → schema 1（0.17 老包照读）。
- 明文缺 `kind` 时按 `session` 处理；`kind` 不在 `{session, plugin-state}` 里直接 400，
  文案 `不认识的同步包类型 \`X\`；只支持 session / plugin-state`，不做「猜一下」。
- `plugins[].config` / `redacted` 的语义完全复用 `crates/lumen-plugins/src/bundle.rs`
  （`export` / `import` / `redact_values` / `merge_values`），本章只负责「换个信封」。

## 三、冲突与合并（实现口径）

1. **只对已安装插件生效**：对方包里有、本机没有的插件 → 记入 `skipped`
   （`reason: "本机没有安装这个插件"`），不自动装，安装要过市场校验。
2. **配置按键覆盖**：`merge_values` 语义——包里出现的键覆盖本机，未出现的键保留。
   覆盖后必须过 `save_values` 的类型校验；校验失败会把整次请求打成 400（这是
   `bundle::import` 的既有行为，本次不改 `lumen-plugins`，已在 `docs/API.md` 记为已知取舍）。
3. **密钥默认不传**：`secret = true` 的配置键在导出侧挖掉，包内 `redacted` 记键名；
   导入侧保留本机原值。要连密钥一起同步必须显式 `includeSecrets: true`。
4. **`enabled` 按「导入方优先」**：与标称值不同才调 `set_enabled`，并在 `applied[].enabled`
   里回 `Some(true/false)`；相同则回 `null`（表示「本机本来就是对的，没动」）。
5. **覆盖即冲突**（0.19 补上，见「八、覆盖即冲突」）：配置或启用状态真的被改动时写一条
   `entity="plugin"` 的 `sync_conflicts`，`import` 响应里用 `conflicts` 报条数，协作页可裁决。
   原先那句「草案里的冲突行这次没做」已经过期：表迁移 v7 放开了 `entity` 白名单与
   `session_id` 可空，插件冲突和消息冲突共用一个池子。

## 四、接口（实现）

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `POST` | `/api/sync/plugin-state/export` | body `{peerId?, includeSecrets?}`，返回 `{sealedBase64, plugins, redacted, peer}` |
| `POST` | `/api/sync/plugin-state/import` | body `{sealedBase64, dryRun?}`，返回 `{applied, skipped, dryRun, conflicts}` |
| `POST` | `/api/sync/plugin-state/push` | body `{deviceId, includeSecrets?}`，现导现推对端 `/api/sync/plugin-state/import` |
| `POST` | `/api/sync/conflicts/{id}/apply` | body `{resolution}`，返回 `{id, resolution, applied}`；插件冲突的裁决入口 |

- 四条都登记进 `openapi.rs`（tag `sync`）。
- `push` 的取舍：**不落盘**。会话包那条路（`export` → `sync_bundles` → `push(bundleId, deviceId)`）
  需要先导出再按 id 推送；插件状态包只有几 KiB、随时可以重导，所以这里省掉 `data_dir/sync/*.lumen`
  与历史表，直接 `export_plugin_state(peer)` → POST。对端地址取设备行的 `baseUrl`，
  鉴权沿用会话包推送：共享密钥封包，不带额外令牌头，30 s 超时。
  审计写一条 `deviceEvents`（`action="sync_export"`，`detail` 记 `plugin-state → {url}：HTTP {status}`）。
- 签名（`lumen-agent`）：
  - `export_plugin_state(&self, host: &PluginHost, peer: Option<&str>, include_secrets: bool) -> Result<PluginStateExport>`
  - `import_plugin_state(&self, host: &PluginHost, sealed: &[u8], dry_run: bool) -> Result<PluginStateImport>`
  - `push_plugin_state(&self, host: &PluginHost, device_id: &str, include_secrets: bool) -> Result<Value>`
  - `resolve_plugin_conflict(&self, host: &PluginHost, conflict_id: &str, resolution: &str) -> Result<Value>`
  - `host` 由 API 层传入（`&state.plugins`）：`lumen-agent` 只依赖 `lumen-plugins`（已核实无环），
    `SyncService` 仍不持有 `PluginHost`，测试里可以塞临时目录的 host。

## 五、落点（完成情况）

1. `crates/lumen-agent/src/sync.rs`：`MAGIC = b"LMNSYNC2"` + `MAGIC_V1`、`SYNC_SCHEMA = 2`、
   `KIND_SESSION` / `KIND_PLUGIN_STATE`、`derive_key(secret, schema)`、`seal_as(schema, …)`、
   `package_version(sealed)`、`open` 按魔数选 KDF；`PluginStateExport` / `PluginStateImport` /
   `PluginStateApplied` / `PluginStateSkipped`（全 `rename_all = "camelCase"`）；
   `SyncEnvelope.kind`（`#[serde(default = "kind_session")]`）。✅
2. `crates/lumen-api/src/routes/sync.rs`：三条路由 + `openapi.rs` 登记。✅
3. `crates/lumen-server/src/plugin_cli.rs`：`PluginSync` 子命令组。⏳ 由发布接线统一补（不在本次文件边界内）。
4. 测试：`crates/lumen-agent/tests/plugin_state_sync.rs`。✅
5. smoke：+4（导出可解、密钥不出现在密文里、dry-run 不改状态、未知 kind → 400）。⏳ 同上（`scripts/` 有人在动）。
6. 文档：`docs/API.md`「### 插件状态同步（plugin-state）」✅；README / `collaboration.md` 留给接线。

## 六、边界

- 不自动安装插件（安全边界同市场：摘要校验 + `min_lumen`）。
- 不同步 `plugins/` 目录本身（wasm 二进制走市场或手工安装）。
- 不把密钥写进日志：`redacted` 只记键名；`deviceEvents` 的 `detail` 只有 URL 与 HTTP 状态。

## 七、实测

环境：仓库 `/home/baifeng/dsh/rust/rust-chat`，版本 0.17.0，临时数据目录 `mktemp -d`，端口 7843（推送对端 7844），
插件 `probe` 带两个 `[[config]]`（`endpoint` 普通、`api_key` 为 `secret = true`）。

**1) 导出（默认抹密钥）** — `curl -sS -X POST localhost:7843/api/sync/plugin-state/export -d '{"includeSecrets":false}'`：

```json
{"peer":null,"plugins":1,"redacted":["api_key"],"sealedBase64":"TE1OU1lOQzJfFLIIJ7k1S53c…"}
```

- `sealedBase64` 解出来 348 字节，前 8 字节是 `LMNSYNC2`；对密文与明文各搜一次 `sk-live-…`，命中 **0** 次。
- 用该实例的 `secret.key`（`HKDF-SHA256` + salt `lumen-sync-v2`、AAD 魔数）解开，明文为：

```json
{"deviceId":"dev_169acf6e…","generatedAt":"2026-11-29T05:53:34.347Z","includeSecrets":false,
 "kind":"plugin-state","schema":2,
 "plugins":[{"config":{"endpoint":"http://seed.local"},"enabled":true,"id":"probe",
             "minLumen":null,"redacted":["api_key"],"version":"0.1.0"}],
 "redacted":["api_key"]}
```

**2) 导入（`dryRun: true`）** 与 **正式导入**：先把本机 `plugin-config/probe.json` 改成
`{"endpoint":"http://mutated.local","api_key":"sk-local-only"}`，再导入上面那个包：

```json
{"applied":[{"configKeys":["endpoint"],"enabled":null,"dryRun":true,"id":"probe"}],"skipped":[]}
{"applied":[{"configKeys":["endpoint"],"enabled":null,"dryRun":false,"id":"probe"}],"skipped":[]}
```

导入后 `plugin-config/probe.json` = `{"api_key":"sk-local-only","endpoint":"http://seed.local"}`：
`endpoint` 回到包里的值，`api_key` 保留本机值（包里只有键名）。

**3) 推送**（实例 A 7843 → 实例 B 7844，B 的 `secret.key` 与 A 里登记的 `meta.syncKey` 相同）：

```json
{"deviceId":"dev_c7f40c4ff192413a8ca5be3605c3f6ab","ok":true,"plugins":1,"redacted":["api_key"],
 "remote":{"applied":[{"configKeys":["endpoint"],"enabled":null,"id":"probe"}],"dryRun":false,"skipped":[]}}
```

B 的 `plugin-config/probe.json` 从 `{"api_key":"sk-b-local","endpoint":"http://b.local"}`
变成 `{"api_key":"sk-b-local","endpoint":"http://seed.local"}` —— 端点被 A 覆盖，密钥没随包走。

**4) `LMNSYNC1` 兼容**：把 A 导出的会话包（`LMNSYNC2`/`schema=2`/`kind=session`）解密后降级重封成
`LMNSYNC1` + salt `lumen-sync-v1` + `schema=1`、删掉 `kind`（723 字节），再打回服务端：

```json
{"sessionId":"s_03449f9cf07443c297fc90e1783fedf1","created":true,"messages":0,"skipped":0,
 "blocks":0,"memories":0,"conflicts":0,"source":{…}}
```

`POST /api/sync/import` 返回 200（老包照读，新建副本）。同一个包误投 plugin-state 入口：

```json
{"error":"不认识的同步包类型 `session`；只支持 session / plugin-state（这是会话包，请走 POST /api/sync/import）","code":"bad_request"}
```

`kind:"bogus"` 的包 → 400 `不认识的同步包类型 \`bogus\`；只支持 session / plugin-state`。

**5) 测试与静态检查**

- `cargo test -p lumen-agent --test plugin_state_sync` → **6 passed**（往返含启用状态回滚、密钥抹除、
  未知 kind、`LMNSYNC1` 兼容、未安装插件 `skipped` + `dryRun` 不落盘、导出结构 camelCase）。
- `cargo test -p lumen-api sync` → 1 passed（`sync_export_and_import_roundtrip`，`schema` 断言同步到 2）。
- `cargo clippy -p lumen-agent -p lumen-api --all-targets -- -D warnings` → 无告警。
- 实测结束按 `pkill -x lumen`（不用 `-f`）收尾，无残留实例。

已知取舍与遗留：

- `bundle::import` 里 `save_values` 校验失败会整次 400（不是单条 `skipped`）；本次不改 `lumen-plugins`。
- CLI（`lumen plugin sync export|import --dry-run`）、smoke 四条、README 一句话，交给发布接线。

## 八、覆盖即冲突

导入（非 `dryRun`）**真的改动了本机已有配置或启用状态**时，逐条写一条同步冲突，和消息冲突
共用 `sync_conflicts` 表与裁决入口，协作页「冲突」栏里与消息冲突并排显示。

**冲突行形状**（`sessionId` 为空串，库里落 `NULL`——插件状态是设备级事实，不属于会话）：

```json
{"id":"cf_2a91…","sessionId":"","entity":"plugin","entityId":"probe",
 "local":{"enabled":true,"config":{"endpoint":"http://local.local","api_key":"••••","retries":5}},
 "remote":{"enabled":false,"config":{"endpoint":"http://seed.local"}},
 "resolution":"pending","createdAt":"2026-11-29T06:10:00.000Z","resolvedAt":null}
```

- `local` 是**导入前**的本机值，`remote` 是包里那份；两边都按清单把 `secret = true` 的键
  （以及 `redacted` 里记的键名）换成 `••••`，所以冲突列表不会漏密钥。
- 「真的改动」按**生效值**算：清单默认值补齐后与导入前比较，只差一个「本来就等于默认值」的键
  不算改动，避免噪音。
- 值没变不写冲突；`dryRun` 一条都不写；单条写失败只 `warn!(plugin, error)`，导入照旧成功，
  条数报在 `PluginStateImport.conflicts`（camelCase 同名字段）。

**裁决语义**（`POST /api/sync/conflicts/{id}/apply`，签名 `resolve_plugin_conflict`）：

| `resolution` | 本机落盘 | 返回 `applied` |
| --- | --- | --- |
| `local` | 什么都不写，只把冲突标成 `local`（保留本机当前值） | `false` |
| `remote` | 把 `remote` 里的 `enabled` 与 `config` 写回本机 | 真的写了才 `true` |
| `merged` | 只标状态（插件配置没有三方合并语义） | `false` |
| `dismissed` | 只标状态，本机保持导入后的值 | `false` |

写回的约束：

- 逐键过 `PluginManifest::from_dir` 的清单校验（`PluginConfigField::check`），不在清单里的键
  与类型不符的值只 `warn` 跳过，不会让整条裁决失败。
- `••••` 一律跳过、保留本机当前值：导出侧挖掉的密钥不会随包回来，也绝不会被写进
  `plugin-config/<id>.json`。
- 插件在裁决前被卸掉 → `host.get` 报 404（`entityId` 由导入侧按已装插件生成）。
- 非 `plugin` 冲突走 `/apply` 会 400，文案指回 `/resolve`；`/resolve` 的旧语义不变（任何实体
  都只改状态，不写插件配置）。

这套复用不是白捡的：`sync_conflicts` 是 v7 迁移重建过的表（`crates/lumen-store/src/migrate_v7.rs`）——
`entity` 白名单补了 `'plugin'`、`session_id` 改成可空（插件冲突落 `NULL`，读出来还原空串），
并补了 `(entity, resolution)` 索引，「只查插件冲突」才不用全表扫。历史行原样搬过去，
会话级冲突仍随会话 `ON DELETE CASCADE` 删。
