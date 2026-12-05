# 收尾交接（2026-12-05）

项目暂停。这份文件写给「下次打开它的人」——包括三个月后的我。

## 停在哪

| 项 | 值 |
| --- | --- |
| 最后发布 | **0.111.0**，tag `v0.111.0-v88`，已推送 |
| 工作区 | 干净（`git status` 无改动） |
| CI / Release | 七 job 全绿 + 三产物（linux-musl 19.37 MB / linux-gnu 19.20 MB / windows.zip 20.30 MB） |
| 门禁基线 | tests 1185 · smoke 685 · e2e 1133（66 组）· clippy `-D warnings` · fmt · tsc · `pnpm build` |
| 服务 | 已停（`7787` 不再监听，`~/.local/share/lumen/lumen.lock` 已释放） |
| 数据 | `/home/baifeng/.local/share/lumen`（`lumen.db` 12 条会话 / 19 条记忆 / 1 个插件 / 2 个提供商） |
| 磁盘 | `target` 13 G，根分区 52 G used / 146 G 可用 |

## 下次怎么起来

```bash
cd /home/baifeng/dsh/rust/rust-chat
cargo build --release                       # 或直接用上次的 target/release/lumen
LUMEN_HOST=0.0.0.0 LUMEN_PORT=7787 LUMEN_OPEN=0 nohup ./target/release/lumen > /tmp/lumen-serve.log 2>&1 &
curl -s localhost:7787/api/health           # {"name":"lumen","ok":true,"version":"0.111.0"}
```

前端改动后要先 `pnpm --dir web build`，再 `touch crates/lumen-webui/src/lib.rs` 让 `rust-embed` 重新打包（否则二进制里还是旧页面）。

## 没做完的两件事（都不是代码）

`docs/requirements-matrix.md` 里 29 条需求 27 done / 2 partial：

1. **Windows 真机跑测** —— 脚本已写好：`scripts/verify-windows.ps1`，十六项（CLI、起服务、第二个实例退出码 3、硬杀后接管、技能与候选读写、`lumen skill` 读同一份数据、`doctor --json` 形状…）。默认在临时目录自建自删，`-Keep` 保留现场。在 Windows 上跑一遍即可闭合。
2. **NFS/CIFS 上 `flock` 的真实验证** —— `doctor` 已有 `data.dir-fs` 一项（网络盘会给 warn），但「两个宿主同时写同一个网络盘」只在代码层推理过，没在真机上撞过。

## 半成品

`docs/wip/0.112.0-tool-spiral.patch`（85 KB，13 个文件）—— 0.112.0「一轮里工具打转统计」的未完成改动：`ToolSpiral{message_id,calls,distinct,worst,repeats}` + `tool_spiral_of` 纯函数 + `GET /api/session-schedules/{id}/spiral?message=` + 透视卡展示。**没提交、没打 tag**；已跑过的：`cargo build -p lumen-store` / `-p lumen-api` 通过，`openapi` 13、`session_schedules` 27、`schedules_store` 78 三个测试文件全绿，`tsc --noEmit`、`pnpm build`、`node --check` 干净，e2e 单跑过 214 项 0 失败；**没跑过**：workspace 级 clippy、整套 `cargo test`、release 冒烟。要用就：

```bash
git apply docs/wip/0.112.0-tool-spiral.patch
cargo fmt --all && CARGO_BUILD_JOBS=2 cargo test --workspace && pnpm --dir web exec tsc --noEmit
```

不想用就删掉它，`v0.111.0-v88` 是完整可发布状态。

## 五天做了什么（一句话版）

从「能对话的本地工作台」做到「有插件生态、技能自我管理、定时任务与失败恢复」的一百多个版本：每次一个可发布切片、跑完门禁、打 tag、推送、等 CI 全绿。踩过的坑都写在 `docs/audit-user-requests.md`（七十四节复核）与 `docs/features/*.md` 里，其中最贵的几条：

- `target/debug` 会涨到 60–77 G，每轮收尾必须 `cargo clean --profile dev`；
- 加迁移必改 `crates/lumen-store/tests/presets_store.rs` 的 head 断言，加字段必改 `#[cfg(test)]` 构造器；
- Windows 上 `Path::is_absolute()` 对 `/data` 返回 false，跨平台路径判断要按字符串分量比；
- `rust-embed` 编译期内嵌前端，改完页面不 `touch` 就不生效（调试时可 `LUMEN_WEB_DIR="$PWD/web/dist"` 绕过）；
- e2e 端口用 `PORT=`（不是 `--port`），冒烟前先查 7813/7814 有没有孤儿 `http.server`。

## 为什么停

需求已经做到 27/29，剩下两条要另一台机器；继续往下做，做的是「更好的诊断面板」而不是「还没拿到的东西」。边际价值在下降，机器也连续转了八天。停在这里是干净的：一个已发布、CI 全绿、有交接文档的状态。