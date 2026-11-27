# Lumen 桌面壳

此目录是独立的 Tauri 2 Cargo 工程，不属于 Lumen 主 workspace。工作台前端和 API 由 sidecar `lumen` 提供；本目录仅包含原生桌面集成、启动/错误页和桌面偏好页。

从仓库根目录运行 [build-desktop.sh](../scripts/build-desktop.sh)，构建原生 Linux GNU 或 Windows MSVC 产物。用 `--bundle` 生成安装包，用 `--skip-web` 复用现有前端。前置依赖和产物路径见[构建指南](../docs/BUILD.md#桌面应用tauri)。

- 从托盘打开工作台设置或「桌面偏好」，后者可设置快捷键、开机自启、关闭到托盘、通知及快捷键唤起置顶。默认快捷键为 `Ctrl+Alt+Space`，默认不开启开机自启。
- 深链格式为 `lumen://session/{id}`。二次启动转发到现有窗口；系统需要先注册对应 URI 协议。
- 服务错误页保留最近 200 行 stderr。应用退出时会清理子进程；从托盘或错误页重启会生成新 token。
- 原生应用的启动和打包需要目标平台的系统库；只验证 token、端口、轮询策略及深链解析可运行 `cargo test --manifest-path desktop/src-tauri/Cargo.toml --no-default-features`。默认功能下的 Cargo 构建有编译期 sidecar 文件依赖，运行构建脚本准备产物。

当前回合结束通知根据会话消息的最终持久化状态轮询，可能比回复完成稍晚。安装包、WebView 和各桌面集成应在对应原生 GUI 环境验证；浏览器版不依赖桌面壳。
