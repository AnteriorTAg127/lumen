# Lumen Web

Lumen 的本地优先工作台前端，使用 Vite 5、React 18 和严格模式 TypeScript。默认中文界面。

## 开发与构建

在项目根目录执行：

```bash
cd web
pnpm install
pnpm dev
```

建议使用 Node 24。开发服务器将 `/api` 转发到 `http://127.0.0.1:7787`。如果首次访问时后端不可达，工作台会使用内置数据；如果后端已经启动，只需刷新重新探测。认证失败等 API 错误会正常显示，而不是静默切换。要明确使用演示数据：

```bash
VITE_MOCK=1 pnpm dev
```

浏览器演示：打开「探索工具调用」，按 Ctrl/⌘ + Enter 发送；审批窗口可用 Enter 批准或 Esc 拒绝。右侧检查器可查看工具参数、结果和用量。「写一段代码」演示 Markdown 代码高亮与复制。演示数据保存在浏览器，插件和非 Mock 提供商连接仅模拟。

真实后端联调（从项目根目录启动已有 Rust 二进制）：

```bash
LUMEN_DATA_DIR=/tmp/lumen-fe LUMEN_PORT=7796 ./target/debug/lumen
# 另一终端
cd web
LUMEN_API_TARGET=http://127.0.0.1:7796 pnpm dev --port 5199
```

在真实模式里可选后端内置 Mock 模型，在无外部 API Key 的情况下验证 SSE、统计及工具执行。问「现在几点」会调用 `time_now`；在设置页安装 `plugins/hello` 的绝对目录路径后，发「用 hello_greet 向 Lumen 打个招呼」可验证 WASM 工具。

```bash
pnpm build   # 执行 TypeScript 检查并输出 dist/
pnpm preview # 本地预览构建产物
```

Vite 以 `base: './'` 生成相对资源路径；保留 `dist/` 供 Rust 通过 `rust-embed` 打包。上线时 `/`、`/stats`、`/settings` 需由后端返回同一 HTML，对 `/api/*` 仍走 API 路由。外观默认跟随系统，通过 `color-scheme` 随设备浅色／深色设置实时切换；右上角可选择跟随系统或固定主题，偏好保存在 `lumen_theme`。通用设置的「保存」也会写入服务端 `theme` 字段。真实请求读取 `lumen_token`，非空时带 Bearer 认证。

## 代码结构

- `src/App.tsx`：导航、主题、会话生命周期和侧栏框架。
- `src/pages/`：对话、统计、设置。
- `src/components/`：欢迎区、消息、审批弹窗、侧栏与检查器。
- `src/store/`：会话、对话流及界面状态；仅用 React。
- `src/lib/api.ts` / `src/lib/types.ts`：与 `../docs/API.md` 对齐的端点、类型和传输层；调用与浏览器 Mock 共用同一套 DTO。
- `src/lib/sse.ts` / `src/lib/mock*.ts`：POST SSE 解码、演示数据与模拟回合；不需要外部网络。
- `src/styles/tokens.css` / `src/styles/global.css`：主题令牌和布局样式。

## 设计令牌

- 背景、侧栏、面板由 `--bg`、`--sidebar`、`--aside`、`--surface` 定义；`--line` 与 `--soft-line` 用于 1px 描边。
- 浅色以暖白为底，深色使用暖石墨色；鼠尾草绿 `--accent` 用于选中和焦点，主要按钮使用 `--primary-bg` 与 `--primary-text`，数据色带使用 `--spectrum`。
- `--space` 为 4px 基准，`--radius` 为 16px 外层圆角，`--glass-layer` 为输入面板底色；`--ease` 统一 150ms 过渡，系统减弱动效设置优先。
- 正文优先 Inter，代码和数字优先 JetBrains Mono，未安装时回退到系统字体；数字统一等宽排列。构建不依赖外部字体请求。
- 桌面端会话栏 260px、检查器 320px、对话内容最大 880px；窄屏两侧改为抽屉。
