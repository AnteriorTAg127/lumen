# 里程碑 D：插件生态

> 目标：让第三方插件**能被发现、被安装、被审查、被升级**。WASM 沙箱和 ABI 已经在 M1 完成，这一版补的是"生态侧"：仓库格式、命令行、能力授权、版本与完整性。

## 1. 现状与缺口

| 已有 | 缺口 |
| --- | --- |
| `plugin.toml` 清单（id/name/version/permissions/tools） | 没有统一的仓库索引，无法"按名字装" |
| `POST /api/plugins/install`（传路径） | 命令行没有入口；安装时不展示权限与哈希 |
| 权限 `kv` / `log` / `http` 在宿主侧强制 | 安装前没有"这次要什么权限"的确认环节 |
| `version` 字段有 semver 校验 | 没有与 Lumen 版本的兼容约束，也没有升级路径 |
| wasm 文件无校验 | 装进来的字节没有任何完整性记录 |

## 2. 仓库格式（registry）

一个仓库就是一个目录（本地路径或 Git 仓库根），必须含 `index.json`：

```json
{
  "schema": 1,
  "name": "lumen-plugins",
  "generatedAt": "2026-11-28T03:00:00Z",
  "plugins": [
    {
      "id": "hello",
      "name": "Hello 示例插件",
      "version": "0.1.0",
      "description": "演示 KV 与日志权限的最小插件",
      "author": "Lumen",
      "permissions": ["kv", "log"],
      "tools": ["hello_greet", "hello_counter"],
      "minLumen": "0.4.0",
      "sha256": "9f2c…",
      "path": "hello"
    }
  ]
}
```

- `path` 相对仓库根，指向插件目录（含 `plugin.toml` 与 wasm）；
- `sha256` 对 **wasm 字节**取摘要，安装时校验；不匹配直接拒绝（除非 `--allow-hash-mismatch`，并打印警告）；
- `minLumen` 与当前版本比较，不满足时拒绝安装并说明需要的最低版本；
- `index.json` 可以用 `lumen plugin index <dir>` 从目录树生成（按 `plugin.toml` 汇总），供仓库作者提交。

## 3. 命令行

`lumen plugin <子命令>`，与 `lumen serve`（默认行为）共存：不带子命令时仍是启动服务。

| 命令 | 作用 |
| --- | --- |
| `lumen plugin list [--json]` | 列出已安装插件：id、版本、状态、启用、工具数、权限 |
| `lumen plugin info <id>` | 详情：路径、清单、工具签名、权限、KV 键数量、上次错误 |
| `lumen plugin install <path>` | 从本地目录安装；打印权限清单并请求确认（`--yes` 跳过） |
| `lumen plugin install <id> --repo <dir>` | 从仓库按 id 安装：读 `index.json`、校验 sha256 与 minLumen、再安装 |
| `lumen plugin remove <id> [--yes]` | 卸载（删除插件目录与 KV） |
| `lumen plugin enable <id>` / `disable <id>` | 启停（写库，下次启动生效；宿主热重载见 §5） |
| `lumen plugin verify <path>` | 只校验不安装：清单合法性、wasm 是否能实例化、权限表、工具能否枚举 |
| `lumen plugin index <dir> [--out index.json]` | 扫描目录生成仓库索引（含 sha256） |

所有子命令都接受 `--data-dir`（默认与 serve 一致），避免和服务进程抢同一个库时误操作——写操作会拿 SQLite 的 IMMEDIATE 事务，冲突时提示"服务正在运行，先停服务再改插件"。

## 4. 能力授权

安装时打印：

```text
插件 hello 0.1.0 请求以下权限：
  kv   读写本插件自己的键值空间（plugin_kv）
  log  向宿主日志写入
未请求：http（对外网络）、fs（工作区文件）
继续安装？[y/N]
```

- `--yes` 用于脚本；CI 里安装示例插件也走 `--yes`；
- 权限集合写入数据库 `plugins.manifest`，`GET /api/plugins` 返回；前端设置页展示为徽标；
- 权限是**上限**：宿主按清单授予，插件运行期调用未授予的 op 会收到错误码，而不是静默失败。

这条上限后来补成了硬闸门：v8 迁移的 `plugin_grants` 记「当前授予」，宿主在**加载期**拿声明集合去比，
`http` 这类风险能力没授予就不实例化——插件落 `status="blocked"`、工具不进工具表、
`GET /api/plugins/{id}/pages` 回 409，但详情仍 200，好让界面说清「缺哪一项授权」。
这也是为什么「安装时勾过权限」不再算数：装完改 `plugin.toml` 再重载，走的还是同一道闸门。

## 5. 版本、升级与热重载

- 升级 = 同 id 覆盖安装：先校验新版本 semver 更高（`--force` 可降级），备份旧目录到 `<plugins>/<id>.bak`，安装成功后删除备份；失败则回滚；
- `lumen plugin install` 在服务运行时只写磁盘并给出提示，下次启动生效；
- HTTP API `POST /api/plugins/reload` 已支持热重载（重新扫描 + 重建工具表），前端设置页有按钮；CLI 只负责落盘。
- 版本比较统一走 `compare_versions`（`crates/lumen-plugins/src/registry.rs`）：任一边不是合法 semver 就返回
  `None`，调用方按「无法比较」处理——既不当升级也不当降级，落回原来的覆盖安装行为，而不是拒绝安装。
- 市场安装先算计划再动手：`plan_install_report` 把待装闭包按依赖拓扑排成 `order`，挡路的放进
  `already` / `version_issues` / `missing` 而不是报错，所以 `GET /api/plugins/market/plan` 能先回答
  「要装哪几个、哪个不满足」；`withDependencies` 再照这个顺序逐个装。
- 签名信任在同一条路上裁决：`signature_verdict` / `verify_entry_trusted` 先按当前公钥验、再按退役公钥验，
  只有当前密钥列表非空才强制（`enforced`）；强制时未签名或 keyId 对不上的包 `allows_install()` 为假，
  市场与安装一起 400；不强制时放行，理由留在 `detail` 里。

## 6. 落地清单

| 项 | 文件 |
| --- | --- |
| 仓库索引读写与 sha256 | `crates/lumen-plugins/src/registry.rs` |
| CLI 子命令 | `crates/lumen-server/src/plugin_cli.rs`、`crates/lumen-server/src/main.rs`（`Option<Command>`） |
| 权限展示 | `crates/lumen-plugins/src/manifest.rs`（`Permissions::describe()` 中文说明） |
| 示例仓库 | `plugins/index.json` + `scripts/build-plugins.sh` 生成索引 |
| 文档 | README「插件」章节补仓库与 CLI；`docs/API.md` 不变（未新增端点） |

## 7. 验收

- `lumen plugin index plugins` 生成含 sha256 的 `index.json`；
- `lumen plugin verify plugins/hello` 输出清单、权限、工具与校验结果；
- `lumen plugin install hello --repo plugins --yes` 在空数据目录装好，`lumen plugin list` 能看到；
- 篡改 `index.json` 的 sha256 后安装被拒；
- `lumen plugin install <旧版本>` 在已装新版本时被拒，`--force` 可降级；
- `scripts/smoke.sh` 增加 4 项：CLI index/install/list/remove（临时数据目录，串行执行）。
