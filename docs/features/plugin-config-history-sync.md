# 插件配置历史随同步包一起走

> 状态：**0.29.0 已落地**（`lumen-plugins` / `lumen-agent` / API / CLI / smoke / 文档）。
>
> 相关实现：`crates/lumen-plugins/src/config_history.rs`、`crates/lumen-plugins/src/bundle.rs`、
> `crates/lumen-agent/src/sync.rs`、`crates/lumen-api/src/routes/sync.rs`、
> `crates/lumen-server/src/plugin_cli.rs`。

## 一、为什么历史要跟着走

插件配置的历史快照原本只服务本机：`save_values` 每次真的改动配置就追加一份，
设置页能查看、能回滚。但「换一台机器」这个场景把它拆成了两半：

1. 配置值能同步过去，**历史同步不过去**。新机器上只有「当前值」这一版，
   用户在旧机器上误改的那次操作、改之前的正确值，都不存在了；
2. 跨机回滚因此变成不可能。旧机器已经坏掉、或者只是不在手边时，
   另一台机器明明拿到了同一份配置，却没有可退的版本。

历史本身很小（一份快照是一份完整配置，上限 20 份），又恰好是「误配置恢复」的
唯一依据，所以让它跟同步包一起走，代价最低、收益最直接。反过来，如果只同步
当前值，用户在新机器上第一次改错，就再也没有「上一版」可退。

不做的方案：把历史当成「一串配置变更」重放到对端。重放依赖插件清单版本、
依赖中间每一次 `check` 都还能通过，而快照是自包含的整份值；直接搬快照更稳。

## 二、包形状

历史挂在 bundle 与 plugin-state 载荷的顶层，按插件 id 分组：

```json
{
  "history": {
    "cfgdemo": [
      {
        "file": "20261129T201430123Z-a1b2c3.json",
        "capturedAt": "2026-11-29T20:14:30.123Z",
        "values": { "mode": "fast" },
        "redacted": ["api_key"]
      },
      {
        "file": "20261129T201512456Z-d4e5f6.json",
        "capturedAt": "2026-11-29T20:15:12.456Z",
        "values": { "mode": "thorough" },
        "redacted": ["api_key"]
      }
    ]
  }
}
```

- `file` 与磁盘上的快照文件名一致，导入时用它做去重键；
- `capturedAt` 是 RFC 3339（毫秒）时间，用来合并时间线、决定谁该被裁掉；
- `values` 是掩码后的整份配置，`redacted` 列出被挖掉的键名；
- 数组按 `capturedAt` **旧 → 新**排列，和 `list_versions` 的「新 → 旧」相反，
  这样人读包时顺序就是时间顺序；
- 每个插件最多 `MAX_VERSIONS = 20` 条，与磁盘上限一致。导出侧传更大的
  `limit` 也会被压到 20，避免「包里比本机多」。

只有显式打开 `includeHistory`（API/同步）或 `--history`（CLI）时才会出现
`history` 键；旧调用方拿到的包形状完全不变。

## 三、导出：先掩码，再排序

`config_history::export_versions(dir, id, limit)` 读的是
`<data>/plugin-config/history/<id>/`，输出上述条目。关键顺序是：

1. 从 `<data>/plugins/<id>/plugin.toml` 取 `secret = true` 的键名；
2. 按 `(capturedAt, file)` 升序排序，取最后 `min(limit, 20)` 条；
3. 把密钥键从 `values` 里挖掉，键名写进 `redacted`。

第 1 步刻意做成 fail-closed：清单读不到时记一条 `warn`、返回空历史，而不是
「不知道哪些是密钥，就整份导出」。同一个包可能被推到另一台机器、落到磁盘上，
少几条历史远比漏一次明文密钥可接受。

bundle 导出走 `export_versions_with_secrets`，用调用方已经持有的
`PluginManifest`，不再依赖磁盘路径约定；`bundle::export_with_history` 与
`bundle::export` 的差别只有「挂不挂 `history`」，其余字段逐字相同。

## 四、导入：去重、合并、截断、回填

`config_history::import_versions(dir, id, versions)` 的规则按顺序是：

1. **校验插件 id**：只允许 ASCII 字母、数字、`_`、`-`，长度 ≤ 64，挡掉 `../x` 这类路径；
2. **逐条校验形状**：`file` 必须通过快照文件名白名单（不以 `.` 开头、以 `.json`
   结尾、只含 `[A-Za-z0-9._-]`、≤ 64 字符）；`capturedAt` 必须能按 RFC 3339 解析；
   `values` 必须是对象；`redacted` 可省略，但给了就必须是字符串数组。任一条不合法
   直接 `BadRequest`，错误里带条目序号，不做「跳过坏条目继续」；
3. **去重**：本机已有同名 `file` → 跳过；同一批里重复的 `file` 只算一次。
   名字就是内容身份，不比较 `values`；
4. **合并时间线**：把本机已有快照与待写入条目按 `capturedAt` 排序，只保留最新
   `MAX_VERSIONS` 条；本机已有但落到保留区外的文件要删掉，否则磁盘会突破上限；
5. **回填密钥**：`redacted` 里的键用本机**当前**配置值插回 `values` 再落盘。
   包里的那些键是掩码后的，不能拿 `••••` 覆盖真实密钥；
6. **落盘**：`write_private`（0600、`fsync`）+ 同目录 `rename`，返回真正写入的条数。

`dry_run` 的导入不进入这一步：`bundle::import_with_history` 只在非 dry-run 时
调用它，响应里的 `historyEntries` 恒为 0。

## 五、安全边界

- **历史里的密钥一律掩码**，与 `includeSecrets` 无关。当前值可以按用户显式要求
  连密钥一起走，但历史是「自动留下的副本」，默认带明文等于把同步包变成凭据仓库。
  导入后密钥键保留目标机当前值；目标机还没设过，就保持缺省。
- **不打包、不覆盖对方 `secret.key`**。同步包只用共享密钥封装，`secret.key` 是
  设备身份，永远不进 bundle；导入只解包，不写密钥文件。
- **`dry-run` 不落盘**：不写历史文件、不删超限文件，也不改配置与启用状态。
- **路径安全**：插件 id 与文件名都过白名单，历史目录固定为
  `<data>/plugin-config/history/<id>/`，不接受调用方给目录。
- **文件权限**：新快照 0600；先写 `.xxx.tmp` 再 `rename`，中断不会留下半个 JSON。
- **超限裁剪只按时间**：合并后保留最新 20 条，不因为「对方的看起来更重要」而破例。

## 六、冲突与失败策略

- 历史不是配置本身：同一 `file` 已存在就跳过，不产生冲突行；
- 不同版本按 `capturedAt` 合并，总量仍受 20 条约束；
- **单个插件的历史失败只 `warn`**：`bundle::import_with_history` 逐插件调用
  `import_versions`，某个插件的历史形状坏掉时记日志、继续下一个；该插件的配置
  是否 `applied` 不受影响，`Report.history_entries` 只累计成功的条数；
- `history` 整个字段不是对象时是包级形状错误，返回 400；
- 历史导入发生在配置导入之后，所以「同步包里的配置」先落盘，历史里掩码的键
  回填到的就是这份新配置——与目标机当前值一致，不会回填成旧值。

## 七、接口与命令行

API（三条 `plugin-state` 路由）：

| 路由 | 新增字段 | 语义 |
| --- | --- | --- |
| `POST /api/sync/plugin-state/export` | `includeHistory`（默认 false） | 响应多一个 `history` 计数 |
| `POST /api/sync/plugin-state/import` | `includeHistory`（默认 false） | 响应多一个 `historyEntries` |
| `POST /api/sync/plugin-state/push` | `includeHistory`（默认 false） | 推送时把该开关转给对端的 import |

`bundle` 导出/导入（`POST /api/plugins/export`、`/import`）不新增查询参数：
需要历史时走 `lumen_plugins::bundle::export_with_history`，导入侧
`bundle::import` 默认合并包里出现的 `history`（没有该键时行为不变）。

CLI：

```bash
lumen plugin sync export --out sync.b64 --history
lumen plugin sync import sync.b64 --history
lumen plugin sync import - --history --dry-run   # 仍从 stdin 读 base64
```

`-` 的语义保持：export 的 `-` 只把 base64 打到 stdout（便于管道），import 的 `-`
从 stdin 读；`--history` 只是多带/多收历史，不改变输入输出格式。

## 八、测试与实测

- `crates/lumen-plugins/tests/config_history_sync.rs`：导出掩码与旧→新顺序、
  导入去重（已有文件与批内重复）、25 条合并后只留最新 20 条、坏形状逐条报错、
  掩码键用本机值回填；
- `crates/lumen-agent/tests/plugin_state_sync.rs`：完整 seal/open 往返后
  `history >= 2`、`historyEntries >= 2`、导入的历史里密钥是本机值、回滚到最旧一版
  能拿到源机器的 `endpoint`；以及 `includeHistory` 不打开时两侧都不写快照；
- smoke：带历史导出 JSON 里 `history >= 1`、删一份快照后导入 `historyEntries >= 1`、
  带 `dryRun` 的导入不改变历史文件数。

## 九、边界

- 不改 `lumen-store`：历史一直是文件，没有新表；
- 不改前端：本轮的入口是 API/CLI，设置页的「导入时带上历史」复选框后续接；
- 不做快照合并/压缩：20 份 × 几十个键，收益抵不上「历史可读」；
- 不跨插件：每个插件的历史独立，某个插件失败不影响别的插件；
- 不把历史当审计：不记改动人、不记来源设备，只记「什么时间、什么值」。

留档之外还能比：某个插件的两份快照之间、或一份快照与本机当前配置之间，可以要一份逐键差异——
`GET /api/plugins/{id}/config/history/{file}/diff?against=current|<文件名>`（缺省 `current`，
读的是磁盘上的真值而不是最新快照），CLI 是
`lumen plugin config-history <id> --diff <file> [--against <file>|current]`；`file` 不在列表里是 404，
`against` 认不出是 400，不会静默当成 `current`。
边界：差异只比文本，`••••` 不还原——所以「看差异」与「回滚」是两件事，回滚时掩码键仍按本机当前值写回。
