# 模型、模态与能力绑定

Lumen 的模型列表不是「一堆可以聊天的模型」，而是一张带用途标签的目录。这份文档说明为什么要分模态、能力绑定怎么存、决策链路怎么走。

## 为什么分模态

一个提供商常常同时提供对话模型、嵌入模型、图像/音乐/视频生成模型，甚至决策（judge）模型。它们的请求协议、计费单位、返回值形状完全不同：

- 对话模型走 SSE，返回 message 与 tool call；
- 嵌入模型一次返回一批向量；
- 图像/音乐/视频生成是「提交任务 → 轮询/回调」；
- 决策模型一次回答一组结构化问题，没有对话流。

如果都塞进同一条对话路由，用户会在选模型时看到一堆永远不能聊天的 id，路由也会在某些模型上莫名失败。所以 `ModelSpec` 带一个 `modality`：

```rust
pub enum ModelModality { Chat, Embedding, Image, Audio, Music, Video, Decision, Rerank }
```

`chat` 是默认值——旧配置、旧数据库里没有这个字段的记录反序列化后仍是 `chat`，不需要迁移。`/api/models` 会把 `modality` 一起吐出来，前端据此分组、筛选。

### 猜测而不是强制

拉远程模型列表时（`POST /api/providers/{id}/discover-models`）拿到的只有 id 与名字，没有用途。`ModelModality::guess` 按 id 关键词猜一次：

| 模态 | 关键词 |
| --- | --- |
| `embedding` | `embed`、`bge-`、`gte-`、`e5-`、`text-embedding`、`nomic` |
| `music` | `music`、`suno`、`udio`、`ace-step`、`song` |
| `video` | `video`、`veo`、`sora`、`kling`、`runway`、`pika`、`hailuo`、`seedance`、`wan2` |
| `image` | `dall-e`、`dalle`、`flux`、`sdxl`、`stable-diffusion`、`imagen`、`seedream`、`midjourney`、`image` |
| `audio` | `tts`、`whisper`、`speech`、`audio`、`voice`、`asr` |
| `rerank` | `rerank` |
| `decision` | `decision`、`judge`、`jev-` |

猜测只是省手工，猜错了可以改——保存提供商时 `models[].modality` 是权威值。

## 能力绑定

`AppSettings.capabilities` 六个槽位：

```json
{
  "decision": {"providerId": "prov_x", "modelId": "typesafe/jev-1.13"},
  "music": null,
  "video": {"providerId": "prov_y", "modelId": "veo-3.1"},
  "image": null,
  "embedding": null,
  "rerank": null
}
```

规则：

1. **槽位只影响能力工具，不参与对话选路**。对话仍然按人设 / 路由策略挑 `chat` 模型。
2. `null` 表示不启用。工具遇到空槽会给一条可执行的提示（「到设置 → 能力模型里绑定」），而不是静默走默认模型。
3. `PATCH /api/settings` 对 `capabilities` 逐键深合并：只想改 `video` 就只传 `video`。
4. 知识库的远程嵌入开关（`settings.knowledge.remoteEmbed`）与 `capabilities.embedding` 是同一件事的两种入口，前端两个面板会互相同步。

## 决策链路（Jev）

Jev 的决策 API 是「一次请求回答一组问题」：

```
POST {base}/decisions
Authorization: Bearer <KEY>
{"model":"typesafe/jev-1.13","state":{...},
 "questions":{"is_bug":{"type":"noul","instructions":"..."},
              "team":{"type":"choice","instructions":"...","criteria":["billing","infra"]}}}
```

响应统一 `{code,message,data}`，`code == 0` 才是成功；上限是单次 1–40 问、96 KB、每账户 5 并发 / 60 次每分钟。

Lumen 侧：

- `ProviderKind::Jev`（`baseUrl` 默认 `https://jevapi.net/api/v1`），`discover-models` 对它返回空清单——Jev 没有模型目录接口，模型 id 手填。
- `crates/lumen-llm/src/decision.rs::decide` 负责组包、鉴权、超时（90s）、错误分类（401/402/429 都走既有的 `classify_http_failure`），并在请求体超 96 KB 时先丢掉可选的 `context` 字段再试一次。
- `decision_ask` 工具（`crates/lumen-tools/src/decision_tools.rs`）把工具入参翻成 `Question`：`noul` / `choice` / `score` / `text`，校验 id 唯一、`criteria` 至少两项、题数 ≤ 40，再把 `data` 原样回灌。工具是 `read_only`，不写库、不占上下文。

把 Jev 提供商当成 chat 模型使用会直接失败（「Jev 决策 API 不提供对话流」）——这是刻意的：宁可给一句明确的话，也不要在协议不匹配时给出奇怪的超时。

## 前端

- `/models`「模型与能力」页：左侧提供商栏（含停用标记与模型数）、模态 chips（带计数）、搜索、卡片/紧凑两视图、拉取模型列表弹窗（已存在的 id 置灰）、设为默认、移除（页内确认框）。只有 `chat` 模态能「设为默认」。
- 「设置 → 能力模型」：六个槽位各一行，优先列同模态模型，没有就列其它模型兜底（并标注它的真实模态），保存走 `PATCH /api/settings` 的 `capabilities`。
- 模态配色只在 `web/src/pages/models/models.css` 的 `[data-modality]` 上设一次，卡片徽标、chips、hover 边框都继承。

## 已知边界

- 音乐/视频/图像生成本轮只打通了「模态 + 绑定 + 目录」，还没有对应的生成工具（各家提交/轮询协议差异大，值得单独一轮）。
- `discover-models` 对 Anthropic 不分页（`limit=1000` 一次拿完）。
- 上下文窗口/最大输出依赖上游返回，Jev 与部分站点为 null，前端回落 32768 / 8192。
