# 里程碑 H：交互深化

> 目标：把"能用"变成"顺手"。这一版不加新的能力域，只把已有的能力（会话、上下文、工具、成本、知识）放到更快的手边。

## 1. 现状与缺口

| 已有能力 | 现在的入口 | 缺口 |
| --- | --- | --- |
| 会话切换 | 侧栏点击 | 会话多了只能滚；没有键盘直达 |
| 全库搜索 | 侧栏搜索框 → `/api/search` | 结果只能点开看，不能"跳过去并高亮" |
| 上下文折叠 | 检查器「上下文」Tab | 折叠/展开要点进去，对话中没有提示 |
| 工具与审批 | 对话内工具卡片、审批弹窗 | 审批弹窗不能键盘操作 |
| 图片 | 后端支持 `parts[].image`（三家适配器都实现） | 前端不能贴图、不能看大图 |
| 语音 | 无 | 没有语音输入/朗读 |
| 快捷键 | 仅输入框 `Enter` | 没有统一体系，也没有说明页 |

## 2. 五件事

### 2.1 命令面板（`Cmd/Ctrl + K`）

一个输入框做四类事，按前缀区分，模糊匹配（子序列 + 高亮）：

| 输入 | 结果 |
| --- | --- |
| `>` 或空 | 动作：新建会话、切换主题、打开设置/统计/成本/编排/知识库、压缩上下文、导出会话、刷新模型列表 |
| 会话标题片段 | 会话（本地列表，实时过滤） |
| `/` 前缀 | 全库消息搜索（调 `GET /api/search?q=`），命中项显示角色、片段、`m00012` 式序号 |
| `@` 前缀 | 记忆（调 `GET /api/memory/search`），可一键插入到输入框 |

键盘：`↑/↓` 选择、`Enter` 执行、`Esc` 关闭、`Tab` 在"动作/会话/搜索"之间切分组；无鼠标可用。

选中搜索结果后：打开对应会话、滚动到该消息、短暂高亮（2 秒淡出）。

### 2.2 快捷键体系

| 键 | 行为 |
| --- | --- |
| `Cmd/Ctrl+K` | 打开命令面板 |
| `Cmd/Ctrl+Enter` | 发送当前输入 |
| `Enter` / `Shift+Enter` | 发送 / 换行（可在设置里改成"Enter 换行"） |
| `Esc` | 依次关闭：命令面板 → 弹窗 → 侧栏抽屉 |
| `Cmd/Ctrl+B` | 折叠/展开左侧会话栏 |
| `Cmd/Ctrl+J` | 折叠/展开右侧检查器 |
| `Cmd/Ctrl+,` | 打开设置 |
| `Alt+↑` / `Alt+↓` | 上一个 / 下一个会话 |
| `?`（输入框外） | 快捷键说明弹窗 |

输入框内不劫持除上述以外的按键；`?` 与 `Alt+↑/↓` 在输入框聚焦时不触发。

### 2.3 图片输入与查看

- 粘贴（`Cmd/Ctrl+V`）或拖拽到对话区 → 生成待发送附件，显示缩略图 + 尺寸 + 可删除；
- 发送时转成 `parts: [{type:"image", mime, data:"data:image/png;base64,…", name}]`，与文字一起提交；
- 消息里的图片渲染成缩略图（最大 240px 高），点击打开灯箱：左右切图、`Esc` 关闭、滚轮缩放；
- 前端限制：单张 ≤ 8 MB、每条 ≤ 6 张、类型 `png/jpeg/webp/gif`——与后端校验一致，超限即时提示，不发请求；
- 后端 `/api/sessions/{id}/messages` 的 body 上限放宽到 32 MB（原 2 MB 会让贴图直接 413）。

### 2.4 语音

不做云端 TTS/STT（要额外密钥与费用），用浏览器原生能力：

- **语音输入**：`webkitSpeechRecognition`（Chrome/Edge/Safari），中文 `zh-CN`，边说边写进输入框；不支持时按钮隐藏并提示"当前浏览器不支持语音输入"；
- **朗读回复**：`speechSynthesis`，按段落朗读，语速/音色取系统默认；朗读中按钮变「停止」；
- 两者都是本地能力，不产生网络请求，也不改后端接口。

### 2.5 引用与消息操作

- 助手/用户消息悬浮操作条：复制、引用、朗读、重新生成（助手）、删除；
- 「引用」把消息内容以 `> 引用：…` 形式插到输入框并聚焦；
- 消息头显示 `m00012` 形式的锚点序号（复制后可被 `search_context` 式的引用描述使用）。

## 3. 落地清单

| 项 | 文件 |
| --- | --- |
| 命令面板 | `web/src/components/CommandPalette.tsx` + `palette.css` |
| 快捷键 | `web/src/lib/shortcuts.ts`（注册/注销、忽略输入框）、`web/src/components/ShortcutHelp.tsx` |
| 图片输入 | `web/src/components/Composer.tsx` 内附件区、`web/src/lib/image.ts`（读文件、压缩到 2048px、base64） |
| 灯箱 | `web/src/components/Lightbox.tsx` |
| 语音 | `web/src/lib/speech.ts`（`recognize()`、`speak()`、能力探测） |
| 引用/操作条 | `web/src/components/MessageView.tsx` 扩展 |
| 后端放宽体限 + 图片校验 | `crates/lumen-api/src/routes/chat.rs`（`MAX_CHAT_BYTES`、`MAX_IMAGE_BYTES`、`validate_images`） |
| Mock 图片回执 | `crates/lumen-llm/src/mock.rs`（`image_digest`） |

## 4. 验收

- `tsc --noEmit`、`pnpm build` 通过；
- `scripts/smoke.sh` 增加：带图消息被接受（Mock 回执提到图片）、非法 mime 400、超 6 张 400；
- 真机截图：命令面板（浅/深）、贴图待发送、灯箱、快捷键说明；
- 键盘走查：只用键盘完成"切会话 → 发消息 → 打开检查器 → 压缩上下文 → 回滚"。

窄屏（390×844）后来单独成组验收，`scripts/e2e-web.mjs` 里共九个 `窄屏` 组：插件页、插件详情页
（台账清零 / 能力授权 / 页面预览）、技能页、模型页、协作页、设置页、轨迹页、审批日志页、知识库页。
从 0.52 起这一档的要求从「看得见」升级成「点得通」——弹窗、导出菜单、轨迹切换都真点，
连「导出菜单在 390 宽下左溢出」这种只有真机宽度才暴露的 bug 也是这么抓到的。

滚动不是「新消息来了就跳到底」：`web/src/pages/ChatPage.tsx` 是粘底状态机，`pinned` 记用户
是否还贴着底、`unread` 记脱离后新增的助手内容条数；`pin()` / `unpin()` 只翻转状态（离底 48 px
以内不算脱离），`stickToBottom()` 是唯一写 `scrollTop` 的入口，`scheduleStick` 保证一帧最多粘一次。
用户往上翻之后新内容不抢滚动，输入框上方出现「回到底部 · N 条」，点它才回落并清零 `unread`。

## 5. 从别处跳进某条消息（0.98.0）

定时任务把结论落回会话之后，「到对话里看这条」要能把人直接放到那条消息上；同一套能力也让
任何外部链接可以用 `?message=<id>` 精确指一条消息，而不是只把人丢进会话底部。

- 只在会话消息加载完之后试一次（`!chat.loading && chat.messages.length > 0`），同一条 id 只试
  一次（`ChatPage.tsx` 的 `anchoredId` ref），所以流式刷新不会把视口反复拽回去；
- 命中就调现成的 `jump(seq)`：滚到视口中央、加 `message-jump-flash` 高亮 2 秒；额外给命中元素
  打上 `data-message-anchor="1"`（同一个 2 秒后撤掉），给 e2e 一个可直接断言的标记；
- 随后 `new URL(location.href)` + `searchParams.delete('message')` 再 `replaceState`：`session` /
  `demo` 等其它参数原样保留，刷新不会重复定位；
- 找不到这条 id 就什么都不做：不 toast、不报错、**地址栏一个字都不改**（`replaceState` 只在
  `chat.messages.find(...)` 命中之后才执行）。会话可能已折叠、消息可能已被删，没有可跳的目标
  就不该假装处理过；
- 定时任务写进会话的 user 消息在 `meta` 上带 `{ scheduleId, scheduleName }`，聊天记录在头部行渲
  `span.message-schedule[data-message-schedule]`：文案「定时任务 · <名字>」，名字缺省退回
  `scheduleId` 前 8 位，`title` 写「由定时任务「<名字>」触发，不是人打的」；只对 user 消息显示，
  assistant 的回复是它引出的，不重复标注；
- 视觉克制：10px、`--dim`、单行省略；≤720px 时上限收到 9em，宁可出省略号也不撑破头部行；
- `/schedules` 的「到对话里看这条」在有 `lastMessageId` 时带上 `&message=`（title「跳到那条消息」），
  没有就只回会话（title「跳到该会话」）；
- `?demo=1` 也能看：mock 把 research 会话那条 user 消息钉成 `msg_demo_schedule_digest` 并挂上
  `sched_demo_digest / 早报`，assistant 那条对上 `sched_demo_interview.lastMessageId`，所以定位和
  「到对话里看这条」在演示数据里都能真跳到东西。

验收：`scripts/e2e-web.mjs` 的 `chat-message-anchor` 组（10 条：定位 / 视口 / 高亮 / 摘参数 /
徽标文案与 title / 只挂 user / 二次打开仍定位 / 390 宽不撑破 / 不存在的 id 不改地址栏 / 末次定位留截图），
外加 `schedules` 组里「href 同时带 session 与 message」一条。
