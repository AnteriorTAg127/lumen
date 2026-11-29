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

## 生成协议：一套工具，五种形状

图像、语音、音乐、视频四个工具（`image_generate` / `audio_generate` / `music_generate` / `video_generate`）都只认能力槽位，协议由**类别 + base URL + 模型名**共同决定。判定只有一处：`crates/lumen-llm/src/media.rs` 的 `protocol_for(&Provider, model)`（不带模型的 `protocol(&Provider)` 走同一套规则、只是少看模型名）。

| 顺序 | 条件 | 形状 | 谁用 |
| --- | --- | --- | --- |
| 1 | base 含 `suno` | Suno | Suno 官方与 sunoapi 系中转（base 常写成 `https://xxx/suno`） |
| 2 | base 含 `generativelanguage.googleapis.com`，或模型名以 `veo` 开头 | Veo | Gemini 原生（默认 base 就命中）、Vertex / Veo 中转 |
| 3 | base 含 `klingai` / `kling` | Kling | 可灵官方与中转 |
| 4 | `kind == minimax` | MiniMax | MiniMax 原生 |
| 5 | 其余 | OpenAI 兼容 | OpenAI 及兼容网关 |

第 2 条是唯一「看模型名」的分支：`veo-*` 走 Veo 形状，其余 `suno-*` 之类的名字不触发任何分支——Suno 形状只认 base，因为中转站的路径才是可靠信号。

OpenAI 兼容与 MiniMax 两套老形状：

| 能力 | `open_ai`（及兼容网关） | `minimax` |
| --- | --- | --- |
| 图像 | `POST {base}/images/generations` → `data[].b64_json` 或 `url` | 同路径，`size: "auto"` + `aspect_ratio` + `response_format: "url"` |
| 语音 | `POST {base}/audio/speech`，响应是二进制音频 | `POST {base}/t2a_v2` → `data.audio` 是 hex，解码后落盘 |
| 音乐 | `POST {base}/music/generations`（或 `id + status` 轮询） | `POST {base}/music_generation`，`output_format: "hex"` |
| 视频 | `POST {base}/videos/generations` + 轮询 | `POST {base}/video_generation` → `GET {base}/query/video_generation/{task_id}` |

音乐 / 视频的三套厂商原生形状：

| 形状 | 提交 | 轮询 / 取结果 | 成功判据 | 已知坑 |
| --- | --- | --- | --- | --- |
| Suno | `POST {root}/api/v1/generate`，`{prompt, tags, title, make_instrumental: false, wait_audio: true}` | `GET {root}/api/v1/music/{id}`；404 说明这家只提供 `GET {root}/api/v1/feed?ids={id}`，自动切过去 | 响应里出现 `audio_url`（数组或 `{data:[...]}` 都认） | 多数中转 `wait_audio: true` 就同步回结果，**不能攥着 id 死等**；歌词放 `prompt`、风格放 `tags`，给了歌词时描述退到 `tags`；官方状态写 `complete` 而非 `completed`，这里已归一 |
| Veo | `POST {root}/v1beta/models/{model}:predictLongRunning`，header `x-goog-api-key`，body `{instances:[{prompt, image?}], parameters:{aspectRatio, durationSeconds, sampleCount}}` → `{name}` | `GET {root}/v1beta/{name}`（`name` 形如 `operations/...`）到 `done: true`，再 `GET response.generateVideoResponse.generatedSamples[0].video.uri` 拿 mp4 字节 | `done == true` 且能取到 `video.uri` | 时长只认 4–8 秒，超出按区间 clamp；Gemini 的默认 base 自带 `/v1beta`，拼端点前先退掉再统一补；`instances[].image` 只收内联 `bytesBase64Encoded`，给 http(s) 链接时先下回来再 base64；`sampleCount` 固定 1 |
| Kling（可灵） | `POST {root}/v1/videos/text2video`（带图改 `/v1/videos/image2video`），header `Authorization: Bearer`，body `{model_name, prompt, duration, aspect_ratio, mode}` → `{data:{task_id}}` | `GET {root}/v1/videos/text2video/{task_id}` | `data.task_status == succeed` 且 `data.task_result.videos[0].url` 可用 | `duration` 只认字符串 `"5"` / `"10"`（给数字会被判参数错），超过 5 秒按 10 秒要；官方用 AK/SK 现签 JWT，这里按中转站的 Bearer 写，走官方直连要自己加签名分支；`mode` 只有 `std` / `pro`，模型名带 `pro` 才给专业档 |

三种形状共用的约定：

- 失败态一律把上游 message 带出来（`status: failed`、`task_status: failed`、Google 的 `{error:{message}}`、非 0 的 `code`）；
- 认不出的响应给 `未知形状` 错误，附 500 字截断原文，不猜；
- `ext` / `mime` 从结果 URL 后缀与下载响应的 `Content-Type` 推（mp3 / mp4 / wav / m4a / webm / mov…），推不出才按能力类别兜底；
- 下载产物时只在同主机带密钥：Veo 的 `uri` 常指向另一个存储域名。

`crates/lumen-llm/src/util.rs` 提供 `root()`（去掉 `/v1`）与 `vendor_url()`（按根路径拼原生端点），避免 base 写不写版本号都掉路径。

落地时的几个兜底（都是为了避免到上游才 400）：

- MiniMax 视频只认 `480P/768P/2K`：`720P` → `768P`，`1080P/1440P/2160P` → `2K`，给 `1280x720` 时按高度归档；
- 纯文生视频的 `adaptive` 画幅退回 `16:9`，图生视频才允许 `adaptive`；
- `duration` 按厂商区间 clamp（MiniMax 视频 4–15 秒，Veo 4–8 秒，可灵 5 / 10 秒）；
- MiniMax 图像非幂等：失败不自动重试，避免重复计费。

**中转站与官方字段可能不同**——同一个 `suno` 前缀下，有的站用 `/api/v1/generate`，有的把结果塞进 `{code,data}`、有的回 `clip_id` 而不是 `id`。遇到新变体时按需在 `src/media.rs` 的 `protocol_for()` 里加分支（或给对应形状补一个字段别名），工具层与前端不用改。

模型清单方面，MiniMax 没有完整的 `/models` 目录接口，`crates/lumen-llm/src/discover.rs::discover_minimax` 先试标准 `/models`，再用内置表补齐 H3 家族与 `speech-2.8-*`、`music-3.0` 等。

## 前端

- `/models`「模型与能力」页：左侧提供商栏（含停用标记与模型数）、模态 chips（带计数）、搜索、卡片/紧凑两视图、拉取模型列表弹窗（已存在的 id 置灰）、设为默认、移除（页内确认框）。只有 `chat` 模态能「设为默认」。
- 「设置 → 能力模型」：七个槽位各一行（决策 / 图像 / 语音 / 音乐 / 视频 / 嵌入 / 重排），优先列同模态模型，没有就列其它模型兜底（并标注它的真实模态），保存走 `PATCH /api/settings` 的 `capabilities`。
- 模态配色只在 `web/src/pages/models/models.css` 的 `[data-modality]` 上设一次，卡片徽标、chips、hover 边框都继承。

## 已知边界

- 生成工具实现了「OpenAI 兼容」「MiniMax 原生」「Suno」「Veo」「Kling」五套协议；判定在 `src/media.rs::protocol_for()`，新厂商要么命中 base / 模型名规则，要么再加一个分支。图像与语音仍只有 OpenAI 兼容与 MiniMax 两种形状，判成 Suno / Veo / 可灵时给配置错误。
- MiniMax 的 `music_generation` 付费接口自 2026-08-20 起对新用户关闭，免费档也已下线，音乐能力需要账号有额度或自托管。
- `discover-models` 对 Anthropic 不分页（`limit=1000` 一次拿完）。
- 上下文窗口/最大输出依赖上游返回，Jev 与部分站点为 null，前端回落 32768 / 8192。
