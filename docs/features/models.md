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
| `video` | `video`、`veo`、`sora`、`kling`、`runway`、`pika`、`hailuo`、`seedance`、`wan2`、`minimax-h3`、`h3-`（带 `image` 的型号先归到 image） |
| `image` | `dall-e`、`dalle`、`flux`、`sdxl`、`stable-diffusion`、`imagen`、`seedream`、`midjourney`、`image` |
| `audio` | `tts`、`whisper`、`speech`、`audio`、`voice`、`asr` |
| `rerank` | `rerank` |
| `decision` | `decision`、`judge`、`jev-` |

猜测只是省手工，猜错了可以改——保存提供商时 `models[].modality` 是权威值。

## 能力绑定

`AppSettings.capabilities` 七个槽位：

```json
{
  "decision": {"providerId": "prov_x", "modelId": "typesafe/jev-1.13"},
  "music": null,
  "video": {"providerId": "prov_y", "modelId": "veo-3.1"},
  "image": null,
  "audio": {"providerId": "prov_z", "modelId": "speech-2.8-hd"},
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

## 生成协议：一套工具，两套形状

图像、语音、音乐、视频四个工具（`image_generate` / `audio_generate` / `music_generate` / `video_generate`）都只认能力槽位，协议由提供商的**类别**决定：

| 能力 | `open_ai`（及兼容网关） | `minimax` |
| --- | --- | --- |
| 图像 | `POST {base}/images/generations` → `data[].b64_json` 或 `url` | 同路径，`size: "auto"` + `aspect_ratio` + `response_format: "url"` |
| 语音 | `POST {base}/audio/speech`，响应是二进制音频 | `POST {base}/t2a_v2` → `data.audio` 是 hex，解码后落盘 |
| 音乐 | `POST {base}/music/generations`（或 `id + status` 轮询） | `POST {base}/music_generation`，`output_format: "hex"` |
| 视频 | `POST {base}/videos/generations` + 轮询 | `POST {base}/video_generation` → `GET {base}/query/video_generation/{task_id}` |

`crates/lumen-llm/src/media.rs` 里的 `GenProtocol` + `protocol(&Provider)` 就是分派点；`crates/lumen-llm/src/util.rs` 提供 `root()`（去掉 `/v1`）与 `vendor_url()`（按根路径拼 MiniMax 的 `/v1/...`、`/v2/...`），避免 base 写不写版本号都掉路径。

落地时的几个兜底（都是为了避免到上游才 400）：

- MiniMax 视频只认 `480P/768P/2K`：`720P` → `768P`，`1080P/1440P/2160P` → `2K`，给 `1280x720` 时按高度归档；
- 纯文生视频的 `adaptive` 画幅退回 `16:9`，图生视频才允许 `adaptive`；
- `duration` 按厂商区间 clamp（MiniMax 视频 4–15 秒）；
- MiniMax 图像非幂等：失败不自动重试，避免重复计费。

模型清单方面，MiniMax 没有完整的 `/models` 目录接口，`crates/lumen-llm/src/discover.rs::discover_minimax` 先试标准 `/models`，再用内置表补齐 H3 家族与 `speech-2.8-*`、`music-3.0` 等。

## 前端

- `/models`「模型与能力」页：左侧提供商栏（含停用标记与模型数）、模态 chips（带计数）、搜索、卡片/紧凑两视图、拉取模型列表弹窗（已存在的 id 置灰）、设为默认、移除（页内确认框）。只有 `chat` 模态能「设为默认」。
- 「设置 → 能力模型」：七个槽位各一行（决策 / 图像 / 语音 / 音乐 / 视频 / 嵌入 / 重排），优先列同模态模型，没有就列其它模型兜底（并标注它的真实模态），保存走 `PATCH /api/settings` 的 `capabilities`。
- 模态配色只在 `web/src/pages/models/models.css` 的 `[data-modality]` 上设一次，卡片徽标、chips、hover 边框都继承。

## 已知边界

- 生成工具只实现「OpenAI 兼容」与「MiniMax 原生」两套协议；其它厂商（Suno 官方、Veo 官方、可灵官方）要各自再补一层映射，工具与页面不用改。
- MiniMax 的 `music_generation` 付费接口自 2026-08-20 起对新用户关闭，免费档也已下线，音乐能力需要账号有额度或自托管。
- `discover-models` 对 Anthropic 不分页（`limit=1000` 一次拿完）。
- 上下文窗口/最大输出依赖上游返回，Jev 与部分站点为 null，前端回落 32768 / 8192。
