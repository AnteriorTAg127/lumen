# Lumen 前端联调契约

本文以 Axum handler、Serde 序列化和 `127.0.0.1:7795` 的 Lumen 0.1.0 独立实例为准。OpenAPI 仅作路由索引。表中的 `/api` 路径已经包含基址，勿重复拼接。示例取自独立实例的实际响应；长对象、数组、文本和 SSE 流按需摘录，不代表字段可省略。

## 通用约定

- 同源前端直接调用 `/api`；开发联调可用 Vite 代理。服务端 CORS 为 `permissive`，允许任意来源、方法和请求头，不提供跨源凭据支持。
- 启动令牌（`--token` 或 `LUMEN_TOKEN`）去掉首尾空白后为空则关闭认证。配置令牌后，公开接口为健康检查；已注册的其他 API 使用 `Authorization: Bearer <token>`，`Bearer` 大小写不敏感，值会去首尾空白。**仅 GET** 支持 `?token=`（URL 编码），可解析的 Bearer 头优先，头里的错误令牌不会回退到查询参数。POST SSE 必须传头。401 带 `WWW-Authenticate: Bearer realm="lumen"`。
- JSON 请求使用 `Content-Type: application/json`，JSON 成功响应为裸对象/数组，不包 `data`。新建、更新、删除成功也是 **200**，不是 201/204。表中 `—` 表示该 handler 无请求体或查询参数；路径参数均为必填字符串，按路径段 URL 编码。服务端生成的时间戳是 ISO 8601 UTC、毫秒精度，例如 `2026-11-27T14:08:47.719Z`；统计日期是 `YYYY-MM-DD`。
- ID 当作不透明字符串。生成 ID 以 32 位无连字符 UUID v4 为主体；会话 `s_`、提供商 `prov_`、人设 `persona_`、手动记忆 `mem_`、文件 `f_`（后接保留的扩展名）；消息和上下文块使用无前缀 ID。内置记录及调用方指定的 ID 不遵循生成规则。`m00012`/`b1` 是会话内显示引用，不等于主键。
- `limit`/`offset`/`days` 用十进制整数；分页不是全局约定，只有标注的接口读取这些参数，也不返回总页数。`limit` 下限 1，默认及上限见表；`offset` 默认 0，负数按 0。查询布尔值仅写 `true`/`false`，`1` 实测 400。常规 `Option` 输入未传和 `null` 同义；输出里的可空字段通常明确返回 `null`。未知 JSON 字段通常被 Serde 忽略，拼错字段不等价于校验通过后生效。

### HTTP 错误

```json
{
  "error": "缺少访问令牌：请带上 Authorization: Bearer <token>（SSE 可用 ?token=）",
  "code": "unauthorized",
  "detail": null
}
```


| HTTP | `code` | 来源 |
| --- | --- | --- |
| 400 | `bad_request` | 校验失败或核心 JSON 错误 |
| 400 | `config_error` | 核心配置错误 |
| 401 | `unauthorized` | 令牌缺失或不匹配 |
| 404 | `not_found` | 资源不存在或 API 路径未匹配 |
| 409 | `conflict` | 资源/操作冲突 |
| 502 | `provider_error` | 核心提供商错误（流建立后走 SSE） |
| 500 | `tool_error` | 核心工具错误 |
| 500 | `io_error` | 核心 I/O 错误 |
| 500 | `internal_error` | 核心内部错误，如数据库失败 |

以上是 `ApiError`/认证层 JSON，`detail` 为 `string | null`。Axum 提取器不走该封装：坏查询或 JSON 语法为 400、JSON 与请求类型不匹配为 422、缺少 JSON 媒体类型为 415，实测均为纯文本。不支持的 HTTP 方法由路由层返回 405；非 API 静态错误也不是该 JSON。以下错误栏列业务错误；认证、提取器及内部错误另按本节处理。

## 端点

表中 `字段 : 类型`；所有省略默认值的可选 PATCH 字段默认保留原值，除非另行说明。响应类型见附录。

### Meta

| 方法和路径 | 用途 | 请求 / 查询 | 成功 | 业务错误 |
| --- | --- | --- | --- | --- |
| `GET /api/health` | 健康检查 | — | `Health` | — |
| `GET /api/meta` | 功能、数量概览 | — | `Meta` | 计数失败归零 |
| `GET /api/openapi.json` | OpenAPI 3.1 路由表 | — | OpenAPI 对象 | — |

按上表顺序：

**健康检查**

```json
{
  "name": "lumen",
  "ok": true,
  "uptimeSecs": 161,
  "version": "0.1.0"
}
```

**元信息**

```json
{
  "counts": {
    "memories": 0,
    "plugins": 0,
    "providers": 2,
    "sessions": 0
  },
  "features": {
    "contextManagement": true,
    "wasmPlugins": true
  },
  "name": "lumen",
  "toolCount": 20,
  "version": "0.1.0"
}
```

**OpenAPI**

```json
{
  "openapi": "3.1.0",
  "servers": [
    {
      "url": "/api"
    }
  ],
  "paths": {
    "/api/health": {
      "get": {
        "responses": {
          "200": {
            "description": "JSON"
          },
          "400": {
            "description": "请求参数错误"
          },
          "404": {
            "description": "资源不存在"
          }
        },
        "summary": "健康检查（唯一无需令牌的接口）",
        "tags": [
          "meta"
        ]
      }
    }
  }
}
```


### Providers 和 models

| 方法和路径 | 用途 | 请求 / 查询 | 成功 | 业务错误 |
| --- | --- | --- | --- | --- |
| `GET /api/providers` | 列出提供商（`apiKey` 已脱敏，只留尾 4 位） | — | `Provider[]` | — |
| `POST /api/providers` | 新建或按 ID upsert | `ProviderInput` | `Provider` | 400 `bad_request`：模型为空 |
| `PATCH /api/providers/{id}` | 局部更新 | `ProviderInput` | `Provider` | 404 `not_found`；400 `bad_request`：模型为空 |
| `DELETE /api/providers/{id}` | 删除提供商 | — | `Deleted` | — |
| `POST /api/providers/{id}/test` | 用首个模型探测（45 秒超时） | — | `{ok,latencyMs,message}` | 404 `not_found`；400 `bad_request`：无模型。探测失败仍是 200、`ok:false` |
| `POST /api/providers/{id}/discover-models` | 用已保存的 `kind`/`baseUrl`/`apiKey` 拉远程模型列表（15 秒超时） | 可选 `{apiKey?, baseUrl?, kind?}` 覆盖 | `{providerId,count,models}` | 404 `not_found`；502 `provider_error`：`拉取模型列表失败：…` |
| `POST /api/providers/discover-models` | 不落库，用请求体里的临时配置拉列表 | `{kind?, baseUrl?, apiKey?, name?}` | `{providerId:null,count,models}` | 502 `provider_error`：`拉取模型列表失败：…` |
| `GET /api/models` | 扁平化模型列表（含停用提供商） | — | `ModelRow[]` | — |

`ProviderInput`：

| 字段 | 类型 | 必填 | 创建默认 | 说明 |
| --- | --- | --- | --- | --- |
| `id` | string | 否 | `prov_…` | PATCH 忽略 |
| `name` | string | 否 | 协议名 + ` 提供商` | 空白不更新 |
| `kind` | string | 否 | `open_ai` | `anthropic` / `gemini` / `mock` 精确匹配，其余回落 `open_ai`；PATCH 空白不更新 |
| `baseUrl` | string | 否 | 按协议（见下） | 去首尾空白和末尾 `/`；PATCH 空白不更新 |
| `apiKey` | string | 否 | null | PATCH 空串和 null 保留旧值；需要清空时重建记录。**响应里恒为脱敏值**（形如 `••••••••abcd`，短密钥为 `••••`），前端保存时不要把它回传 |
| `headers` | `Record<string,string>` | 否 | `{}` | 整体替换 |
| `enabled` | boolean | 否 | true | 是否启用 |
| `models` | `ModelSpec[]` | POST 是 | — | 至少一个非空 ID；PATCH 传入则整体替换 |

`baseUrl` 默认值：`open_ai` 为 `https://api.openai.com/v1`，`anthropic` 为 `https://api.anthropic.com`，`gemini` 为 `https://generativelanguage.googleapis.com/v1beta`，`mock` 为 `mock://local`。

模型输入字段：

| 字段 | 类型 | 必填 | 默认 | 说明 |
| --- | --- | --- | --- | --- |
| `id` | string | 是 | — | 模型键；空白记录丢弃 |
| `displayName` | string | 是 | — | 空白值回退到 `id` |
| `contextWindow` / `maxOutput` | 无符号整数 | 否 | 128000 / 8192 | token 数 |
| `priceIn` / `priceOut` / `priceCacheRead` / `priceCacheWrite` | number | 否 | 0 | 美元/百万 token |
| `supportsTools` / `streamUsage` | boolean | 否 | true | 工具能力 / 请求流内用量 |
| `supportsVision` / `supportsCache` / `reasoning` | boolean | 否 | false | 视觉 / 缓存 / 推理能力 |

示例：列表、新建、更新、删除、探测、扁平模型。

**提供商列表**

```json
[
  {
    "id": "prov_mock",
    "name": "Lumen Mock",
    "kind": "mock",
    "baseUrl": "mock://local",
    "apiKey": null,
    "headers": {},
    "enabled": true,
    "models": [
      {
        "id": "lumen-mock",
        "displayName": "Lumen Mock 1.0",
        "contextWindow": 32768,
        "maxOutput": 4096,
        "priceIn": 0.0,
        "priceOut": 0.0,
        "priceCacheRead": 0.0,
        "priceCacheWrite": 0.0,
        "supportsTools": true,
        "supportsVision": true,
        "supportsCache": true,
        "reasoning": true,
        "streamUsage": true
      }
    ],
    "createdAt": "2026-11-27T14:08:47.719Z",
    "updatedAt": "2026-11-27T14:08:47.719Z"
  }
]
```

**新建提供商**

```json
{
  "id": "prov_d82e73e6ed314a7094caa4202659394b",
  "name": "Docs Mock",
  "kind": "mock",
  "baseUrl": "mock://local",
  "apiKey": "dummy-docs-key",
  "headers": {},
  "enabled": true,
  "models": [
    {
      "id": "mock-docs",
      "displayName": "Docs Model",
      "contextWindow": 128,
      "maxOutput": 8192,
      "priceIn": 0.0,
      "priceOut": 0.0,
      "priceCacheRead": 0.0,
      "priceCacheWrite": 0.0,
      "supportsTools": true,
      "supportsVision": false,
      "supportsCache": false,
      "reasoning": false,
      "streamUsage": true
    }
  ],
  "createdAt": "2026-11-27T14:11:29.143Z",
  "updatedAt": "2026-11-27T14:11:29.143Z"
}
```

**更新提供商**

```json
{
  "enabled": true,
  "apiKey": "dummy-docs-key"
}
```

**删除提供商**

```json
{
  "deleted": "prov_d82e73e6ed314a7094caa4202659394b",
  "ok": true
}
```

**连通性测试**

```json
{
  "latencyMs": 917,
  "message": "连接成功：收到：「ping」。\n\n当前这条回复由 **Mock Provider** 生成，用来在没有任何 API Key 的情况下验证整条链路：流式输出、思维链、Token 计数、耗时与速度统计、上下文折叠、记忆检索，都是真实执行的。\n\n本次请求携…",
  "ok": true
}
```

**扁平模型列表**

```json
[
  {
    "enabled": true,
    "kind": "mock",
    "providerId": "prov_mock",
    "providerName": "Lumen Mock",
    "spec": {
      "contextWindow": 32768,
      "displayName": "Lumen Mock 1.0",
      "id": "lumen-mock",
      "maxOutput": 4096,
      "priceCacheRead": 0.0,
      "priceCacheWrite": 0.0,
      "priceIn": 0.0,
      "priceOut": 0.0,
      "reasoning": true,
      "streamUsage": true,
      "supportsCache": true,
      "supportsTools": true,
      "supportsVision": true
    }
  }
]
```


#### 拉取远程模型列表

`kind` 取 `open_ai` / `anthropic` / `gemini` / `jev` / `mock`。`jev` 是 Jev 决策 API（`POST {base}/decisions`），没有对话流、也没有模型清单接口，所以对它调用 `discover-models` 会返回 `{count:0}`，决策模型 id 由用户手填。

两个端点都只读上游、不写库；`POST /api/providers/{id}/discover-models` 复用已保存配置，`POST /api/providers/discover-models` 用于「还没保存」的新建表单。请求体各字段都可省略（省略即用已保存值或协议默认基址），传 `apiKey` 时前端不要回传脱敏值（`••••…` 会被当作未填写）。

上游地址拼接：

| 协议 | 请求 | 鉴权 |
| --- | --- | --- |
| `open_ai` | `{base}/models`（`base` 已含 `/v1` 则直接 `{base}/models`，否则 `{base}/v1/models`） | `Authorization: Bearer` |
| `anthropic` | `{base}/v1/models?limit=1000` | `anthropic-version: 2023-06-01` + `x-api-key` |
| `gemini` | `{base}/v1beta/models` | `x-goog-api-key` |
| `mock` | 不打网络，固定回一个 `lumen-mock` | — |

响应里的 `models` 是 `DiscoveredModel[]`：`{id, displayName, contextWindow|null, maxOutput|null, ownedBy|null}`。Gemini 的 `name` 会去掉 `models/` 前缀，只保留可 `generateContent` 的模型（embedding 之类被过滤）；上游没给容量时为 `null`，前端按协议默认值补齐。

```json
// POST /api/providers/prov_mock/discover-models
{"providerId":"prov_mock","count":1,"models":[{"id":"lumen-mock","displayName":"Lumen Mock 1.0","contextWindow":32768,"maxOutput":4096,"ownedBy":"lumen"}]}
```

```json
// POST /api/providers/discover-models
// {"kind":"open_ai","baseUrl":"http://127.0.0.1:7932","apiKey":"sk-local"}
{"providerId":null,"count":2,"models":[
  {"id":"gpt-x","displayName":"gpt-x","contextWindow":null,"maxOutput":null,"ownedBy":null},
  {"id":"gpt-y","displayName":"gpt-y","contextWindow":null,"maxOutput":null,"ownedBy":null}
]}
```

失败示例（密钥错误，`502`）：

```json
{"error":"拉取模型列表失败：模型提供商鉴权失败（HTTP 401）：Incorrect API key provided: sk-bad-key","code":"provider_error","detail":null}
```


### Personas

| 方法和路径 | 用途 | 请求 / 查询 | 成功 | 业务错误 |
| --- | --- | --- | --- | --- |
| `GET /api/personas` | 列出人设 | — | `Persona[]` | — |
| `POST /api/personas` | 新建或按 ID upsert | `PersonaInput` | `Persona` | 400 `bad_request`：空名称 |
| `PATCH /api/personas/{id}` | 局部更新 | `PersonaInput` | `Persona` | 404 `not_found` |
| `DELETE /api/personas/{id}` | 删除人设 | — | `Deleted` | 400 `bad_request`：内置人设 |
| `POST /api/personas/{id}/default` | 设为默认 | — | `{ok,defaultPersonaId}` | 不校验 ID 是否存在，见已知问题 |

`PersonaInput`：

| 字段 | 类型 | 必填 | 创建默认 | 说明 |
| --- | --- | --- | --- | --- |
| `id` | string | 否 | `persona_…` | PATCH 忽略 |
| `name` | string | POST 是 | — | 非空；PATCH 空白不更新 |
| `description` / `avatar` / `color` | string | 否 | null | 空白不更新 |
| `providerId` / `modelId` | string | 否 | null | 空白不更新 |
| `systemPrompt` | string | 否 | `""` | 去尾部空白，可传空串清除 |
| `temperature` / `topP` | number | 否 | 0.7 / 1 | 分别裁到 [0,2] / [0,1] |
| `maxTokens` | 无符号整数 | 否 | 4096 | 裁到 [1,200000] |
| `approval` | string | 否 | `ask` | `auto` / `ask` / `read_only`，其它非空值映射 `ask` |
| `allowedTools` | string[] | 否 | `[]` | 去空白和空项；空列表不限制工具 |
| `memoryScope` | string | 否 | `session` | `session` / `global`，其它非空值映射 `off` |
| `timeAwareness` / `autoCompact` | boolean | 否 | true | 时间感知 / 自动折叠 |

创建时 `isDefault`、`isBuiltin` 均为 false，非输入字段。示例按上表顺序。

**人设列表**

```json
[
  {
    "id": "persona_default",
    "name": "Lumen",
    "isDefault": true,
    "isBuiltin": true
  }
]
```

**新建人设**

```json
{
  "id": "persona_0775703d2d314f11aeae29d23eb20afb",
  "name": "Docs Persona",
  "description": null,
  "systemPrompt": "",
  "avatar": null,
  "color": null,
  "providerId": null,
  "modelId": null,
  "temperature": 0.7,
  "topP": 1.0,
  "maxTokens": 4096,
  "approval": "ask",
  "allowedTools": [],
  "memoryScope": "session",
  "timeAwareness": true,
  "autoCompact": true,
  "isDefault": false,
  "isBuiltin": false,
  "createdAt": "2026-11-27T14:11:30.117Z",
  "updatedAt": "2026-11-27T14:11:30.117Z"
}
```

**更新人设**

```json
{
  "temperature": 0.4
}
```

**删除人设**

```json
{
  "deleted": "persona_0775703d2d314f11aeae29d23eb20afb",
  "ok": true
}
```

**设为默认**

```json
{
  "defaultPersonaId": "persona_0775703d2d314f11aeae29d23eb20afb",
  "ok": true
}
```


### 会话预设（Agent Presets）

预设是一次「保存下来的会话起点」：人格文本 + 采样参数 + 模型 + 工具白名单 + 提示词模板名 + 工作区。
它不参与回合组装——套用时被**物化**成一条普通人格（`id` 恒为 `preset:<presetId>`），会话只是换了个 `persona_id`。
路由实现见 `crates/lumen-api/src/routes/presets.rs`。

| 方法和路径 | 用途 | 请求 / 查询 | 成功 | 业务错误 |
| --- | --- | --- | --- | --- |
| `GET /api/presets` | 列出预设：用过的在前，各自按最近使用 / 最近更新 | — | `{items: AgentPreset[], count}` | — |
| `POST /api/presets` | 新建预设 | `PresetInput` | `{preset, notice}` | 400 `bad_request`；409 `conflict`：名称已存在 |
| `GET /api/presets/{id}` | 单条预设 | — | `AgentPreset` | 404 `not_found` |
| `PATCH /api/presets/{id}` | 局部更新（只传要改的字段） | `PresetInput` | `{preset, notice}` | 400 `bad_request`；404 `not_found`；409 `conflict` |
| `DELETE /api/presets/{id}` | 删除预设 | — | `{ok, deleted}` | 404 `not_found` |
| `POST /api/presets/{id}/duplicate` | 复制一份（名字自动加「副本」编号） | — | `{preset, notice}` | 404 `not_found`；409 `conflict`：`副本` 1..=20 全被占 |
| `GET /api/presets/{id}/export` | 导出**配方** JSON（不含 id/时间戳） | — | `{format, exportedAt, preset}` + 下载头 | 404 `not_found` |
| `POST /api/presets/import` | 导入配方（整份重新校验） | `{format, preset, renameOnConflict?}` | `{preset, notice, renamed}` | 400 `bad_request`：格式/字段非法；409 `conflict`：重名且 `renameOnConflict=false` |
| `POST /api/sessions/{id}/preset` | 把预设套用到会话 | `{presetId}` | `{session, persona, notice}` | 400 `bad_request`：`presetId` 为空；404 `not_found`：预设或会话不存在 |
| `GET /api/sessions/{id}/preset/{preset_id}/preview` | **预览**套用（只读，不落库） | — | `{notice, applied, changes, persona, personaCreated}` | 404 `not_found`：预设不存在（先判）或会话不存在 |
| `POST /api/sessions/{id}/preset/undo` | **撤销**最近一次套用（只回退一步） | — | `{session, restored, notice}` | 404 `not_found`：会话不存在；409 `conflict`：没有可撤销的套用 / 套用之后又被改过（列出字段名） |

`PresetInput`（= `AgentPreset` 去掉 `id` / `createdAt` / `updatedAt` / `useCount` / `lastUsedAt`）：

| 字段 | 类型 | 必填 | 创建默认 | 说明 |
| --- | --- | --- | --- | --- |
| `name` | string | POST 是 | — | 去首尾空白后 1..=40 **字符**，全局唯一（大小写不折叠） |
| `description` | string | 否 | null | 空白视为清空（PATCH） |
| `systemPrompt` | string | 否 | `""` | 去尾部空白，可传空串 |
| `providerId` / `modelId` | string | 否 | null | 空白视为清空；套用时为空**不动**会话原值 |
| `temperature` / `topP` | number | 否 | 0.7 / 1 | 越界直接 400，**不裁剪** |
| `maxTokens` | 无符号整数 | 否 | 4096 | 越界 400，不裁剪 |
| `approval` | string | 否 | `ask` | `auto` / `ask` / `read_only`；其它非空值 400 |
| `allowedTools` | string[] | 否 | `[]` | 逐项 trim、去空、去重（保序），最多 64 项；空 = 不限制 |
| `skills` | string[] | 否 | `[]` | 技能白名单：逐项 trim、去空、去重（保序），最多 32 项；每项须匹配 `^[a-z0-9][a-z0-9_-]{0,63}$`，否则 400。空 = 不限制 |
| `memoryScope` | string | 否 | `session` | `off` / `session` / `global`；其它值 400 |
| `timeAwareness` / `autoCompact` | boolean | 否 | true | 时间感知 / 自动折叠 |
| `promptTemplate` | string | 否 | null | 模板名；**本机不认识也不报错**，只在 `notice` 里提示（模板是灰度实验，名字可能来自别的机器） |
| `workspaceDir` | string | 否 | null | 必须是绝对路径，否则 400；套用时为空不动会话原值 |

另外两个字段 `useCount` / `lastUsedAt` 是**服务端字段**，不在 `PresetInput` 里：
`POST` / `PATCH` / `import` 的请求体里传了也会被**忽略**（不报错、不生效），只由服务端在
「真正落库的套用」时维护，规则见下面的「使用计数」。

**套用规则**（`POST /api/sessions/{id}/preset`）：

1. 以 `persona_id = "preset:<presetId>"` **物化或刷新**一条人格：已存在就按预设字段覆盖并刷新 `updatedAt`，不存在就新建（`name` 为 `预设 · <预设名>`）。人格是回合组装唯一读取的地方，所以预设只需要写成人格。
2. 会话上写 `personaId`；`providerId` / `modelId` / `workspaceDir` 只在预设非空时覆盖——**空字段不清空会话原值**。
3. 会话 `meta` 记 `presetId`、`presetAppliedAt`（RFC3339），有模板时再记 `promptTemplate`，前端可据此显示「来自哪个预设」；`skills` 非空时写 `meta.skills`，为空时**移除该键**（`skills` 缺失或缺省 = 不限制）。
4. `notice` 只列出**真正变了**的项，例如 `已套用「深度研究」：人设、模型 preset-demo-1、工具白名单 3 个`；什么都没变则为 `已套用「X」：配置无变化`。
5. 预设或会话任一不存在 → 404。重复套用同一条预设只会刷新同一条人格，不新增。
6. 真正写库成功时在会话 `meta.presetUndo` 留一条快照（`before` / `after`），供撤销接口读；预览**不写**这条，所以预览之后直接撤销仍然是 409（见下节）。
7. 这条路由（以及带 `presetId` 建会话）成功落库后，预设的 `useCount` **+1**、`lastUsedAt` 记为当前时刻——这是**唯一**会动这两个字段的入口。

#### 使用计数与最近使用

两个服务端维护的字段，回答「哪些预设是真在用的」：

| 字段 | 类型 | 含义 |
| --- | --- | --- |
| `useCount` | integer | 被**真正套用**（落库到会话）过的次数；新建 / 复制 / 导入都是 `0`，迁移上来的老预设也是 `0`（不回填） |
| `lastUsedAt` | string \| null | 最近一次真正套用的 RFC3339 毫秒时间戳；从没套用过是 `null` |

计数口径（写死在 `mark_preset_used` 的调用点上）：

- **只有真正落库的套用**才 +1：`POST /api/sessions/{id}/preset`，以及 `POST /api/sessions` 带 `presetId`（两者走同一段 `apply_preset_to_session`）。
- **预览不增**：`GET .../preset/{preset_id}/preview` 只走 `plan_preset_to_session`，一行都不写。
- **撤销不回退**：`useCount` 是「这套配方被用过几次」的历史事实，不是会话当前状态；撤销回退的是会话，历史不改（撤销后再套一次就是 `n+1`）。
- **复制 / 导入不继承**：`duplicate` 与 `import` 产生的是新行，`useCount = 0`、`lastUsedAt = null`（导出时这两个字段也会被剥掉，导出的只是「配方」）。
- `PATCH` 改内容**不刷新** `lastUsedAt`（那是「最近被使用」，不是「最近被编辑」）；`updatedAt` 则照旧在改内容时刷新。

**列表顺序**（`GET /api/presets`）：

```sql
ORDER BY name ASC, id ASC
```

**顺序不随用量变化**：这是管理界面里的表，套用一次就重排会让正在点的行从光标下跳走（e2e 真抓到过一次「第二次点同一行、结果点到邻居」）。「最近用过」是挑选场景的诉求——「新建对话」的下拉在客户端按 `useCount` 排一次；表里靠 `useCount` / `lastUsedAt` 两列文字表达，不动顺序。

**先看后套**（`GET /api/sessions/{id}/preset/{preset_id}/preview`）：

1. 与套用共用同一份计算（`plan_preset_to_session`），区别只在最后**不落库**：不写会话 `updatedAt`、不写 `meta`，也**不物化人格**。
2. `notice` 与套用逐字一致，只有前缀不同——预览 `将套用「X」：…`，套用 `已套用「X」：…`；连打两次预览，第二次与第一次逐字段相同，会话与人格列表也都不变。
3. `changes` 是逐字段差异，`field` 稳定（给前端定位控件），`label` 中文（给人看）：

| `field` | `label` | `before` / `after` |
| --- | --- | --- |
| `personaId` | 人设 | `after` 是待物化的 `preset:<presetId>`；`before` 为 `null` 表示会话原来没有人格 |
| `providerId` / `modelId` / `workspaceDir` | 供应商 / 模型 / 工作区 | 预设为空时不出现（空字段不清空会话） |
| `promptTemplate` | 提示词模板 | 字符串；预设为空时不出现 |
| `allowedTools` | 工具白名单 | 数组；`[]` = 不限制 |
| `skills` | 技能白名单 | 非空时 `after` 是数组；**为空且原来有限制时 `after` 是 `null`**（表示移除 `meta.skills` 这个键），不是 `[]` |

4. `before` / `after` 为 `null` 表示「原来没有」/「将被移除」。顺序固定：`personaId` → `providerId` → `modelId` → `workspaceDir` → `promptTemplate` → `allowedTools` → `skills`。
5. `personaCreated: true` 表示那条人格行当前不存在，**套用会新建**；预览本身不建。`persona` 是它的 `id` / `name` 预览（`null` 只会在内部错误时出现）。
6. 预览不列 `meta.presetId` / `meta.presetAppliedAt` 的差异——它们是无条件写的，不算「可选决策」；也不保证套用一定成功（人格写盘失败仍是套用时的错误）。

#### 撤销最近一次套用（`POST /api/sessions/{id}/preset/undo`）

套用成功那一刻，服务端在会话 `meta.presetUndo` 留一条快照，`before` / `after` 各记**七格**：`personaId`、`providerId`、`modelId`、`workspaceDir`、`promptTemplate`、`skills`、`personaAllowedTools`（= 套用前那条人格的 `allowed_tools`；人格当时不存在则为 `null`）。

- `promptTemplate` / `skills` 为 `null` 表示**当时 `meta` 里没有这个键**：它与空数组在协议里同义（都是不限），但还原必须把键删掉才算真的回退。
- `personaAllowedTools` 为 `null` 表示「没有之前」（人格是这次套用新建的），不是「这条人格没有白名单」。

```json
{
  "at": "2026-12-02T07:28:16.201Z",
  "presetId": "pres_a0c8bb3d9db54e95",
  "presetName": "深度研究",
  "before": { "personaId": null, "providerId": "prov_mock", "modelId": "m1", "workspaceDir": null,
              "promptTemplate": null, "skills": null, "personaAllowedTools": ["read_file"] },
  "after":  { "personaId": "preset:pres_a0c8bb3d9db54e95", "providerId": "prov_mock",
              "modelId": "preset-demo-1", "workspaceDir": null, "promptTemplate": "research-v3",
              "skills": ["note"], "personaAllowedTools": ["read_file", "write_file"] }
}
```

撤销的三条规则：

1. **只回退一步**。`meta.presetUndo` 只保存**最近一次**套用的 `before`；再套一次（同一预设或另一条预设）会被新快照覆盖。所以连套两套后撤销 = 回到「第一套套完之后」，不会一路退回建会话时。撤销也**不回到上一个预设**：旧 `presetId` 没被存进快照，撤销后的会话就是**没有预设**的状态。
2. **冲突就 409，不做部分撤销**。逐字段比对当前值与 `after`，但只比对**这次套用真正改过**的格（`before != after`）——预设没碰过的字段（例如只换模型的预设没写 `workspaceDir`，之后人手动改了工作区）不算冲突。任一格不一致就整单拒绝，文案列出字段名：
   `会话在套用之后又改过：模型、技能白名单，无法撤销（请先手动改回或重新套用）`。
   字段名固定，按还原顺序：`人设`、`供应商`、`模型`、`工作区`、`提示词模板`、`工具白名单`、`技能白名单`。冲突时**什么都不写**（半还原的会话比没还原更难收拾）。
3. **孤儿人格不回收**。人格行已经不在了（被删或被合并）就只还原会话、不重建人格；`before.personaAllowedTools` 为 `null` 时也不动人格。这两类情况下 `restored` 里**不会**出现「人设（保留当前人格）」这种含糊条目——要么如实说还原成了谁，要么不提。想清掉那条人格就显式 `DELETE /api/personas/{id}`。

顺利时按 `before` 还原七格（`skills` / `promptTemplate` 为 `null` → 删键），再移除 `meta.presetUndo`、`meta.presetAppliedAt`、`meta.presetId` 三个书签。`restored` 与 `notice` 冒号后逐项一致；值是 `null` 的格记作 `<项>（已清除）`。

```json
{
  "session": { "id": "s_c26651a632594130bcd2b63d9c9bad99", "personaId": null, "modelId": "m1", "meta": {} },
  "restored": ["人设（已清除）", "模型 m1", "提示词模板（已清除）", "技能白名单（已清除）"],
  "notice": "已撤销「深度研究」：人设（已清除）、模型 m1、提示词模板（已清除）、技能白名单（已清除）"
}
```

撤销**不删预设、不删消息**，也不动 `systemPromptOverride` 等预设没写过的字段；它同样**不回退使用计数**——`useCount` / `lastUsedAt` 记的是历史事实，撤销改的是会话状态（见「使用计数」）。从没套过（含 `meta` 为 `null` 的老会话）→ 409 `这个会话没有可撤销的预设套用`。

**技能白名单的三条拒绝语义**（套用后在该会话内生效）：

1. `skill_list` 只列出白名单内的技能；结构化 `display.total` 仍是技能库全量，`display.matched` 是过滤后的条数。
2. `skill_read` / `skill_write` / `skill_delete` 对白名单外的技能名一律 400：`技能 <name> 不在本会话的技能白名单里`（先拒绝、再读写磁盘）。
3. system prompt / 运行时状态里的「可用技能」小节也按白名单过滤，顺序仍是 name 升序。

**预设列表**（`items` 已按上面的规则排好；两个计数字段随每项返回）

```json
{
  "items": [
    {
      "id": "pres_a0c8bb3d9db54e95",
      "name": "深度研究",
      "description": null,
      "systemPrompt": "你是一个严谨的研究助手。",
      "providerId": "prov_mock",
      "modelId": "preset-demo-1",
      "temperature": 0.7,
      "topP": 1.0,
      "maxTokens": 4096,
      "approval": "ask",
      "allowedTools": ["read_file", "write_file"],
      "memoryScope": "session",
      "timeAwareness": true,
      "autoCompact": true,
      "promptTemplate": null,
      "workspaceDir": null,
      "useCount": 3,
      "lastUsedAt": "2026-12-02T07:30:02.113Z",
      "createdAt": "2026-12-02T07:28:14.649Z",
      "updatedAt": "2026-12-02T07:28:14.649Z"
    }
  ],
  "count": 1
}
```

**新建 / 更新预设**

```json
{
  "preset": { "id": "pres_a0c8bb3d9db54e95", "name": "深度研究" },
  "notice": "已保存「深度研究」"
}
```

**套用到会话**

```json
{
  "session": {
    "id": "s_c26651a632594130bcd2b63d9c9bad99",
    "personaId": "preset:pres_a0c8bb3d9db54e95",
    "providerId": "prov_mock",
    "modelId": "preset-demo-1",
    "meta": {
      "presetId": "pres_a0c8bb3d9db54e95",
      "presetAppliedAt": "2026-12-02T07:28:16.201Z",
      "presetUndo": {
        "at": "2026-12-02T07:28:16.201Z",
        "presetId": "pres_a0c8bb3d9db54e95",
        "presetName": "深度研究",
        "before": { "personaId": "p_default", "providerId": null, "modelId": "m1", "workspaceDir": null,
                    "promptTemplate": null, "skills": null, "personaAllowedTools": ["read_file"] },
        "after":  { "personaId": "preset:pres_a0c8bb3d9db54e95", "providerId": "prov_mock",
                    "modelId": "preset-demo-1", "workspaceDir": null, "promptTemplate": null,
                    "skills": null, "personaAllowedTools": ["read_file", "write_file"] }
      }
    }
  },
  "persona": { "id": "preset:pres_a0c8bb3d9db54e95", "name": "预设 · 深度研究" },
  "notice": "已套用「深度研究」：人设、模型 preset-demo-1、工具白名单 2 个"
}
```

#### 建会话时直接套用（`POST /api/sessions` 的 `presetId`）

body 可以多带一个 `presetId`：服务端先建会话，再走**与 `POST /api/sessions/{id}/preset` 完全相同**的那段套用代码（同一个 `apply_preset_to_session`），所以人格物化、`meta`、字段覆盖规则全一致。

- 预设不存在 → **404**，不会静默建出一个「没套上」的会话。
- body 里显式给了 `providerId` / `modelId` / `workspaceDir` 时**以 body 为准**（人刚在界面上选的），预设只在对应字段为空时兜底。
- `personaId` 恒为 `preset:<presetId>`；`meta.presetId`、`meta.presetAppliedAt` 照常落库。
- 响应仍是**裸 `Session`**，形状与不带 `presetId` 时完全一致。`notice`（「已套用…」）在这里没有字段可放，不会出现在响应里；前端要文案可自行按 `meta.presetId` 拼，或再调一次套用接口拿 `notice`。

#### 复制 / 导出 / 导入

三者都只搬运**配方**：不物化人格、不碰密钥（预设里本来也没有）。只有「套用」才会写人格表。

**复制** —— 名字取 `"<原名> 副本"`；被占则 `"<原名> 副本 2"`、`"<原名> 副本 3"`…最多试到 20，仍冲突返回 409。

```json
{ "preset": { "id": "pres_...", "name": "深度研究 副本 2" }, "notice": "已复制为「深度研究 副本 2」" }
```

**导出** —— 默认 `{"format":"lumen-preset/1","exportedAt":"2026-12-02T09:00:00Z","preset":{…}}`。
`preset` 里只有可搬运的配方字段，**没有 `id` / `createdAt` / `updatedAt`**。

查询参数 `withSkills`（只有 `1` / `true` 生效，大小写不敏感，其余值一律当没传）→ 升到 `lumen-preset/2`，
把技能正文一起带走。不带它时输出与 `lumen-preset/1` **逐字节一致**：

```json
{
  "format": "lumen-preset/2",
  "exportedAt": "2026-12-02T09:00:00Z",
  "preset": { "name": "深度研究", "skills": ["alpha-one", "ghost"], "…": "…" },
  "skills": [{ "name": "alpha-one", "content": "---\nname: \"alpha-one\"\n---\n## 步骤\n1. 照做。\n" }],
  "skillsOmitted": ["ghost"]
}
```

- `skills` 按 `preset.skills` 的顺序排，只收**确实存在**的技能；`content` 是 `SKILL.md` 的原文（含 frontmatter），可以直接再导入。
- 名字还在白名单里、但技能目录没了或读不出来 → 进 `skillsOmitted`；**没有缺失时这个键整个不出现**（前端按「键存在与否」判断，不要看空数组）。
- 白名单仍然留在 `preset.skills` 里不动——导出只加正文，不改配方本身。

响应头：

```
content-type: application/json; charset=utf-8
content-disposition: attachment; filename="lumen-preset-<slug>.json"
```

`slug` 取名字里的 ASCII 字母数字（`深度研究 v2` → `v2`），一个都取不到就用 `preset`。

**导入** —— `format` 只认 `lumen-preset/1` 与 `lumen-preset/2`，否则 400 `不认识的预设格式：X（期望 lumen-preset/1 或 lumen-preset/2）`。
`preset` 会**整份重新校验**（名字 1..=40 字符、`temperature` 0..=2、`topP` 0..=1、`maxTokens` 1..=200000、`allowedTools` 去重后 ≤64、`workspaceDir` 绝对路径、枚举取值），非法时 400 且消息点名是哪个字段。请求里的 `id` / `createdAt` / `updatedAt` 读到时忽略；新 id 由服务端生成。

重名时：`renameOnConflict: true` → 按复制的编号规则改名，响应 `renamed: true`；否则（缺省 `false`）→ 409。

```json
{
  "preset": { "id": "pres_...", "name": "深度研究 副本" },
  "notice": "已导入为「深度研究 副本」",
  "renamed": true,
  "skills": { "imported": 1, "renamed": 1, "skipped": 0, "overwritten": 0, "ignored": 1, "names": ["alpha-one-2", "fresh"] }
}
```

`skills` 这个对象 `/1` 与 `/2` 都给（`/1` 恒为全 0、`names: []`），前端不必按格式分叉。

#### 连同技能一起走（`lumen-preset/2`）

预设的 `skills` 只是一串名字，跨机搬过去就是一堆「名字还在、技能没了」（`GET /api/doctor` 的 `sessions.skill-missing` 报的就是这个）。`/2` 把「名字」升级成「名字 + `SKILL.md` 正文」，导入时连正文一起落盘。

请求体在 `/1` 的基础上多两个字段：

| 字段 | 类型 | 必填 | 默认 | 说明 |
| --- | --- | --- | --- | --- |
| `skills` | `SkillBundle[]` | 否 | `[]` | `{"name": "...", "content": "<SKILL.md 原文>"}`；`/1` 里即使出现也不读（旧格式语义就是只搬名字） |
| `skillConflict` | string | 否 | `rename` | 同名技能已存在时：`rename` / `skip` / `overwrite`；其它值 400 |

三条策略的差别：

- `rename` —— 用 `名字-2`、`名字-3`… 找空位（试 20 个编号，全被占则 **409** 并点名是哪个技能）。
- `skip` —— 保留本机已有的，跳过包里这条（正文不动）。
- `overwrite` —— 用包里的正文覆盖本机的同名技能。

**落地顺序**：先写技能、再建预设。预设建失败（重名且 `renameOnConflict: false` 等）时**不回滚**已写的技能——技能是幂等的独立资源，同一个包再导一次就好；为了一次失败的导入删掉用户原有的技能更糟。撞名 409 的判断在写技能**之前**做，所以「注定失败的导入」不会留下技能。

★ 改名/跳过之后，`preset.skills` 会被改成**实际落地的名字**（`overwrite` 保持原名），否则导入完立刻出现 `skill-missing`。响应里的 `skills.names` 就是这份最终名单（顺序同 `preset.skills`）。

校验（任一不成立都 400，消息里点名是哪个技能）：

- 技能名不合法（同 `^[a-z0-9][a-z0-9_-]{0,63}$`，逐项 trim）；
- `content` 为空（全空白也算空）；
- 单个 `content` 超过 **256 KiB**；
- 白名单内技能的正文总量超过 **4 MiB**。

包里 `name` 不在 `preset.skills` 白名单里的条目**不落地**，计入 `skills.ignored`（同一份包里同名重复出现也只认第一条，其余同样算 `ignored`）——不写盘、只报数。

`skills` 对象各计数：`imported`（新写入）、`renamed`（改名后写入）、`skipped`（`skip` 时保留本机未写入）、`overwritten`（`overwrite` 覆盖写入）、`ignored`（未落地的多余条目）、`names`（预设最终引用的技能名）。


### Sessions、todos、export

| 方法和路径 | 用途 | 请求 / 查询 | 成功 | 业务错误 |
| --- | --- | --- | --- | --- |
| `GET /api/sessions` | 会话列表 | `SessionQuery` | `Session[]` | — |
| `POST /api/sessions` | 创建会话 | `SessionInput` | `Session` | 404 `not_found`：`presetId` 不存在；路径仅归一化 |
| `GET /api/sessions/{id}` | 会话详情 | — | `Session` | 404 `not_found` |
| `PATCH /api/sessions/{id}` | 更新会话 | `SessionInput` | `Session` | 404 `not_found` |
| `DELETE /api/sessions/{id}` | 删除会话 | — | `Deleted` | — |
| `POST /api/sessions/{id}/fork` | 分叉 | 可无请求体；`ForkBody` | `Session` | 404 `not_found` |
| `GET /api/sessions/{id}/todos` | 待办列表 | — | `TodoItem[]` | 不查会话存在性 |
| `PUT /api/sessions/{id}/todos` | 完整替换待办 | `TodosBody` | `TodoItem[]` | 404 `not_found` |
| `GET /api/sessions/{id}/export` | 导出会话及全部消息 | `ExportQuery` | `ExportJson` 或 Markdown 下载 | 404 `not_found`；400 `bad_request`：格式不支持 |

| 字段 | 类型 | 必填 | 默认 | 说明 |
| --- | --- | --- | --- | --- |
| `includeArchived` | boolean | 否 | false | `SessionQuery`；是否含归档 |
| `query` | string | 否 | 无过滤 | `SessionQuery`；标题 LIKE，去空白 |
| `limit` / `offset` | integer | 否 | 100 / 0 | `SessionQuery`；最多 500 |
| `title` | string | 否 | `新对话` | CREATE 空白取默认；PATCH 空白不改、截到 120 字符 |
| `personaId` / `providerId` / `modelId` | string | 否 | 设置中的各默认 ID | 空白不更新，PATCH 的 null 不清空 |
| `workspaceDir` | string | 否 | 启动时工作区根 | 相对启动根解析；接受绝对路径，PATCH 空串重置到根 |
| `systemPromptOverride` | string | 否 | null | PATCH 空串清除，null 不改 |
| `presetId` | string | 否 | 无 | **仅新建**：建会话后立刻套用该预设，等价于再调一次 `POST /api/sessions/{id}/preset`；显式 `providerId`/`modelId`/`workspaceDir` 优先，预设只兜底空字段 |
| `archived` | boolean | 否 | PATCH 保留 | 仅 PATCH；写响应 `status: archived/active` |
| `pinned` | boolean | 否 | PATCH 保留 | 仅 PATCH；新建为 false |
| `skills` | string[] | 否 | 不写该键 | **仅 PATCH**：技能白名单，逐项 trim、去空、去重（保序），最多 32 项，每项须匹配 `^[a-z0-9][a-z0-9_-]{0,63}$`，否则 400 `bad_request`（`技能名不合法：…`）。非空写进 `meta.skills`；`[]` 表示不限并**移除该键**；字段缺省保持原值。与预设套用写的是同一个 `meta.skills`，后写覆盖先写 |
| `uptoSeq` | integer | 否 | 全部 | `ForkBody`；复制到该 seq，含该消息 |
| `items` | `TodoItemInput[]` | 否 | `[]` | `TodosBody`；省略即清空，不是增量合并 |
| `items[].content` | string | 否 | `""` | 去空白；空项丢弃 |
| `items[].status` | string | 否 | `pending` | `completed`/`done` → `completed`；`in_progress`/`inProgress`/`doing`/`active` → `in_progress`；其它 → `pending` |
| `format` | string | 否 | `json` | `ExportQuery`；另支持 `markdown`/`md` |

导出设 `Content-Disposition: attachment`，JSON 为 `application/json; charset=utf-8`，Markdown 为 `text/markdown; charset=utf-8`。编辑 `todos` 时用返回列表替换本地缓存，服务端重建位置及条目 ID。示例按端点表顺序；末尾另附 Markdown 摘录。

**会话列表**

```json
[
  {
    "id": "s_6d66df52710245b18fb1dbdcb5153c0c",
    "title": "新对话",
    "personaId": "persona_0775703d2d314f11aeae29d23eb20afb",
    "providerId": "prov_d82e73e6ed314a7094caa4202659394b",
    "modelId": "mock-docs",
    "systemPromptOverride": null,
    "workspaceDir": "/tmp/lumen-docs/workspace",
    "status": "active",
    "pinned": false,
    "parentSessionId": null,
    "forkedFromSeq": null,
    "messageCount": 0,
    "lastMessagePreview": null,
    "createdAt": "2026-11-27T14:11:30.158Z",
    "updatedAt": "2026-11-27T14:11:30.158Z",
    "lastMessageAt": null,
    "meta": null
  }
]
```

**新建会话**

```json
{
  "id": "s_6d66df52710245b18fb1dbdcb5153c0c",
  "title": "新对话",
  "personaId": "persona_0775703d2d314f11aeae29d23eb20afb",
  "providerId": "prov_d82e73e6ed314a7094caa4202659394b",
  "modelId": "mock-docs",
  "systemPromptOverride": null,
  "workspaceDir": "/tmp/lumen-docs/workspace",
  "status": "active",
  "pinned": false,
  "parentSessionId": null,
  "forkedFromSeq": null,
  "messageCount": 0,
  "lastMessagePreview": null,
  "createdAt": "2026-11-27T14:11:30.158Z",
  "updatedAt": "2026-11-27T14:11:30.158Z",
  "lastMessageAt": null,
  "meta": null
}
```

**会话详情**

```json
{
  "id": "s_6d66df52710245b18fb1dbdcb5153c0c",
  "status": "active"
}
```

**更新会话**

```json
{
  "id": "s_6d66df52710245b18fb1dbdcb5153c0c",
  "pinned": true
}
```

**删除会话**

```json
{
  "deleted": "s_839b4f622df44726abff4fe2accc9f81",
  "ok": true
}
```

**分叉**

```json
{
  "id": "s_839b4f622df44726abff4fe2accc9f81",
  "parentSessionId": "s_6d66df52710245b18fb1dbdcb5153c0c",
  "forkedFromSeq": 2,
  "messageCount": 0
}
```

**待办列表**

```json
[
  {
    "id": "f41f418a38a94187b3e4a094486c2197",
    "sessionId": "s_6d66df52710245b18fb1dbdcb5153c0c",
    "content": "对齐契约",
    "status": "in_progress",
    "position": 0,
    "createdAt": "2026-11-27T14:11:36.922Z",
    "updatedAt": "2026-11-27T14:11:36.922Z"
  }
]
```

**替换待办**

```json
[
  {
    "id": "f41f418a38a94187b3e4a094486c2197",
    "sessionId": "s_6d66df52710245b18fb1dbdcb5153c0c",
    "content": "对齐契约",
    "status": "in_progress",
    "position": 0,
    "createdAt": "2026-11-27T14:11:36.922Z",
    "updatedAt": "2026-11-27T14:11:36.922Z"
  }
]
```

**JSON 导出**

```json
{
  "session": {
    "id": "s_6d66df52710245b18fb1dbdcb5153c0c",
    "title": "Docs message"
  },
  "messages": [
    {
      "createdAt": "2026-11-27T14:11:30.262Z",
      "error": null,
      "foldedBlockId": "21e6a37974834f3a8ccdce2c4bf6d7d9",
      "id": "21656afdf0714482bfece143d147bcdc",
      "meta": null,
      "model": null,
      "name": null,
      "parts": [
        {
          "text": "Docs message",
          "type": "text"
        },
        {
          "extracted_text": "file excerpt",
          "mime": "text/plain",
          "name": "docs.txt",
          "path": "docs.txt",
          "size": 0,
          "type": "file"
        }
      ],
      "role": "user",
      "seq": 1,
      "sessionId": "s_6d66df52710245b18fb1dbdcb5153c0c",
      "status": "complete",
      "tokenEstimate": 18,
      "toolCallId": null,
      "toolCalls": [],
      "updatedAt": "2026-11-27T14:11:30.262Z",
      "usage": null
    }
  ],
  "exportedAt": "2026-11-27T14:11:32.269Z"
}
```

**Markdown 导出**

```markdown
# Docs message

- 会话 ID：`s_6d66df52710245b18fb1dbdcb5153c0c`
- 创建时间：2026-11-27T14:11:30.158Z
- 消息数：6
```


### Messages（含 SSE）

| 方法和路径 | 用途 | 请求 / 查询 | 成功 | 业务错误 |
| --- | --- | --- | --- | --- |
| `GET /api/sessions/{id}/messages` | 读取按序排列的消息 | `visibleOnly` | `Message[]` | 404 `not_found` |
| `POST /api/sessions/{id}/messages` | 发送消息 | `ChatBody` | 200 SSE | 404 `not_found`；400 `bad_request`：空输入；409 `conflict`：运行中 |
| `DELETE /api/sessions/{id}/messages/{message_id}` | 删除该消息及之后的消息 | — | `{ok,deleted:number,fromSeq}` | 404 `not_found`；400 `bad_request`：消息不属此会话，或待删除的目标是已折叠用户消息 |
| `POST /api/sessions/{id}/regenerate` | 对指定助手消息重新生成 | `ChatBody` | 200 SSE | 404 `not_found`；400 `bad_request`：缺 ID、跨会话或非助手消息；409 `conflict`：正在生成 |
| `POST /api/sessions/{id}/cancel` | 标记取消并拒绝挂起审批 | — | `{ok,cancelled}` | 不查会话存在性；无运行回合时 `cancelled:false` |

| 字段 | 类型 | 必填 | 默认 | 说明 |
| --- | --- | --- | --- | --- |
| `visibleOnly` | boolean | 否 | false | GET 查询；true 仅返回未折叠消息 |
| `text` | string | 条件 | `""` | 发送时与 `parts` 至少一个非空；重新生成时忽略 |
| `parts` | `ContentPartInput[]` | 条件 | `[]` | 非空 `text` 也作为文本 part；重新生成时忽略 |
| `providerId` / `modelId` | string | 否 | 无本轮覆盖 | 提供商/模型选择 |
| `personaId` | string | 否 | 无本轮覆盖 | 未指定时走会话/默认人设 |
| `approvalMode` | string | 否 | 人设审批；无人设为 `auto` | 解析 `auto`/`ask`/`read_only`（`readonly`、`readOnly`、`read-only` 同样接受）；**其它非空值返回 400**，`auto` 回落人设 |
| `messageId` | string | 重新生成时是 | — | 目标 assistant 的 ID；发送消息时忽略 |

**重新生成的语义（重要）**：服务端以 `messageId` 为锚点向前找到最近一条用户消息，删除「该用户消息及其之后的全部消息」（含目标助手消息、工具消息、后续回合），再用这条用户消息的文本与附件（图片/文件 part）重跑一个回合。所以：

1. 客户端不需要（也不应该）为重新生成提供 `text` / `parts`，提供了也会被忽略；
2. 重新生成后消息 `seq` 会重新编号，客户端应以 SSE 或重新拉取的消息列表为准；
3. 锚点之前的消息与上下文块保持不变；
4. `providerId` / `modelId` / `personaId` / `approvalMode` 可以覆盖本回合，用于「换个模型重答」；
5. 目标消息之前没有用户消息时返回 400 `bad_request`。

`parts[]` 为带 `type` 的联合：`text` / `reasoning` 必填 `text:string`；`image` 必填 `mime:string`、`data:string`（data URL 或 base64），`name:string` 可省略（默认 null）；`file` 必填 `name:string`、`mime:string`、`path:string`，`size` 无符号整数默认 0，**`extracted_text`** 可空字符串字段默认 null。对应输出见附录。响应示例：列表、发送流、删除、重新生成流、取消。

**消息列表**

```json
[
  {
    "createdAt": "2026-11-27T14:11:30.262Z",
    "error": null,
    "foldedBlockId": "21e6a37974834f3a8ccdce2c4bf6d7d9",
    "id": "21656afdf0714482bfece143d147bcdc",
    "meta": null,
    "model": null,
    "name": null,
    "parts": [
      {
        "text": "Docs message",
        "type": "text"
      },
      {
        "extracted_text": "file excerpt",
        "mime": "text/plain",
        "name": "docs.txt",
        "path": "docs.txt",
        "size": 0,
        "type": "file"
      }
    ],
    "role": "user",
    "seq": 1,
    "sessionId": "s_6d66df52710245b18fb1dbdcb5153c0c",
    "status": "complete",
    "tokenEstimate": 18,
    "toolCallId": null,
    "toolCalls": [],
    "updatedAt": "2026-11-27T14:11:30.262Z",
    "usage": null
  }
]
```

**发送消息（单帧）**

```text
event: text_delta
data: {"type":"textDelta","messageId":"7c130d2d195748b8a82c8f04c5a64d03","delta":"收到："}

```

**删除消息**

```json
{
  "deleted": 5,
  "fromSeq": 7,
  "ok": true
}
```

**重新生成（终止帧）**

```text
event: turn_finished
data: {"type":"turnFinished","sessionId":"s_6d66df52710245b18fb1dbdcb5153c0c","messageId":"9e1cfabf43fd4243be05c59ed3017d5d","status":"complete","usage":{"promptTokens":2896,"completionTokens":501,"cachedTokens":0,"cacheWriteTokens":0,"reasoningTokens":73,"totalTokens":3397,"costUsd":0.0,"ttftMs":null,"durationMs":null,"tokensPerSec":null},"error":null,"steps":1}

```

**无运行回合时取消**

```json
{
  "cancelled": false,
  "ok": true
}
```


### Context

| 方法和路径 | 用途 | 请求 / 查询 | 成功 | 业务错误 |
| --- | --- | --- | --- | --- |
| `GET /api/sessions/{id}/context` | 读取上下文状态 | — | `ContextStatus` | 404 `not_found` |
| `POST /api/sessions/{id}/compact` | 手动折叠旧消息 | 可无请求体；`CompactBody` | `{block:CompactBlock,context:ContextStatus}` | 404 `not_found`；400 `bad_request`：没有可折叠消息 |
| `POST /api/sessions/{id}/context/decompress` | 展开一个块 | `DecompressBody` | `{blockRef,restored,context}` | 404 `not_found`；400 `bad_request`：缺 `blockRef` |
| `GET /api/sessions/{id}/context/search` | 搜摘要和消息 | `ContextSearchQuery` | `{query,count,results:ContextHit[]}` | 404 `not_found`；400 `bad_request`：空 `q` |
| `GET /api/sessions/{id}/blocks` | 列出完整上下文块 | `activeOnly` | `ContextBlock[]` | 404 `not_found` |
| `GET /api/blocks/{blockId}` | 单块及内部消息 | — | `{block:ContextBlock,messages:Message[]}` | 404 `not_found` |
| `GET /api/sessions/{id}/system-prompt` | 预览系统提示词 | — | `{prompt:string}` | 404 `not_found` |

| 字段 | 类型 | 必填 | 默认 | 说明 |
| --- | --- | --- | --- | --- |
| `focus` | string | 否 | 无 | 摘要关注点；空白忽略 |
| `keepRecent` | 非负整数 | 否 | 设置 `compactKeepRecent`（初始 12） | 保留最近 N 条可见消息；0 折叠所有可见消息 |
| `blockRef` | string | 是 | — | `bN` 或块 ID，去空白 |
| `q` | string | 是 | — | 查询，去空白后非空 |
| `limit` | integer | 否 | 20 | 路由上限 200，搜索层实际裁到 50 |
| `activeOnly` | boolean | 否 | false | true 仅活动块 |

`tokens.percent` 是百分数而非比例、可大于 100；状态 GET 估算 system token，折叠/展开响应里的 `context.tokens.system` 固定为 0。`ContextStatus.blocks`、`CompactBlock`、`ContextBlock` 不是同一形状。展开恢复消息并删除块；块详情用主键，不用 `bN`。示例按上表顺序。

**上下文状态**

```json
{
  "autoCompact": {
    "enabled": true,
    "keepRecent": 12,
    "threshold": 0.72
  },
  "blocks": [
    {
      "createdAt": "2026-11-27T14:11:31.822Z",
      "endSeq": 4,
      "level": 1,
      "ref": "b1",
      "startSeq": 1,
      "summary": "## 目标",
      "tokens": 141
    }
  ],
  "contextWindow": 128,
  "memory": {
    "count": 0
  },
  "messages": {
    "folded": 4,
    "total": 6,
    "visible": 2
  },
  "sessionId": "s_6d66df52710245b18fb1dbdcb5153c0c",
  "tokens": {
    "blocks": 141,
    "messages": 183,
    "percent": 2085.94,
    "system": 2346,
    "total": 2670
  }
}
```

**手动折叠**

```json
{
  "block": {
    "id": "1b8ae9ae7e8640358750be93533548b6",
    "ref": "b2",
    "tokens": 117,
    "sourceCount": 2,
    "origin": "manual",
    "active": true
  },
  "context": {
    "tokens": {
      "blocks": 258,
      "messages": 0,
      "percent": 201.56,
      "system": 0,
      "total": 258
    },
    "messages": {
      "folded": 6,
      "total": 6,
      "visible": 0
    }
  }
}
```

**展开**

```json
{
  "blockRef": "b2",
  "restored": 2,
  "context": {
    "tokens": {
      "blocks": 141,
      "messages": 183,
      "percent": 253.13,
      "system": 0,
      "total": 324
    },
    "messages": {
      "folded": 4,
      "total": 6,
      "visible": 2
    }
  }
}
```

**上下文搜索**

```json
{
  "count": 4,
  "query": "Docs",
  "results": [
    {
      "endSeq": 4,
      "ref": "b1",
      "seq": 1,
      "sessionId": "s_6d66df52710245b18fb1dbdcb5153c0c",
      "snippet": "## 目标",
      "type": "block"
    },
    {
      "ref": "m00001",
      "seq": 1,
      "sessionId": "s_6d66df52710245b18fb1dbdcb5153c0c",
      "snippet": "## 目标 （自动降级摘要：模型摘要生成失败，以下为原始消息首行）  ## 已完成 - m00001 用户: Docs message[文件 docs.txt] - m00002 助手: 收到：「Docs message」。 - m00003 用户: 现在几点？ - m00004 助手: [调用工具 time_now {}]  ## 关键决策与理由 （无）  ## 产物（文件路径 / 命令 / 结…",
      "type": "message"
    },
    {
      "ref": "m00001",
      "seq": 1,
      "sessionId": "s_6d66df52710245b18fb1dbdcb5153c0c",
      "snippet": "Docs message file excerpt",
      "type": "message"
    },
    {
      "ref": "m00002",
      "seq": 2,
      "sessionId": "s_6d66df52710245b18fb1dbdcb5153c0c",
      "snippet": "这是 Mock 提供商的演示回合。用户问的是「Docs message」，我先说明当前运行状态，再给出可以继续做什么。 收到：「Docs message」。  当前这条回复由 **Mock Provider** 生成，用来在没有任何 API Key 的情况下验证整条链路：流式输出、思维链、Token 计数、耗时与速度统计、上下文折叠、记忆检索，都是真实执行的。  本次请求携带了 **20** 个工…",
      "type": "message"
    }
  ]
}
```

**块列表**

```json
[
  {
    "id": "21e6a37974834f3a8ccdce2c4bf6d7d9",
    "sessionId": "s_6d66df52710245b18fb1dbdcb5153c0c",
    "ordinal": 1,
    "active": true,
    "tokenEstimate": 141
  }
]
```

**单块详情**

```json
{
  "block": {
    "id": "1b8ae9ae7e8640358750be93533548b6",
    "sessionId": "s_6d66df52710245b18fb1dbdcb5153c0c",
    "ordinal": 2,
    "tokenEstimate": 117
  },
  "messages": [
    {
      "createdAt": "2026-11-27T14:11:31.271Z",
      "error": null,
      "foldedBlockId": "1b8ae9ae7e8640358750be93533548b6",
      "id": "cba9d57941bc4e83b63dc225bbe4d49e",
      "meta": null,
      "model": null,
      "name": "time_now",
      "parts": [
        {
          "text": "[time_now 结果]\n当前时间：2026-11-27 22:11:31（星期五，UTC+08:00）\n时区：Asia/Shanghai\nUnix 时间戳：1795788691\nISO：2026-11-27T14:11:31.270Z",
          "type": "text"
        }
      ],
      "role": "tool",
      "seq": 5,
      "sessionId": "s_6d66df52710245b18fb1dbdcb5153c0c",
      "status": "complete",
      "tokenEstimate": 54,
      "toolCallId": "call_mock_time",
      "toolCalls": [],
      "updatedAt": "2026-11-27T14:11:31.271Z",
      "usage": null
    }
  ]
}
```

**系统提示第一行**

```json
{
  "prompt": "你是 Lumen，一个可靠、直接、注重产出的 AI 工作伙伴。"
}
```


### Memory

| 方法和路径 | 用途 | 请求 / 查询 | 成功 | 业务错误 |
| --- | --- | --- | --- | --- |
| `GET /api/memory` | 列出记忆 | `MemoryQuery` | `MemoryItem[]` | — |
| `POST /api/memory` | 新增记忆（近似内容会合并） | `MemoryInput` | `MemoryItem` | 400 `bad_request`：空内容 |
| `PATCH /api/memory/{id}` | 修改记忆 | `MemoryInput` | `MemoryItem` | 404 `not_found`；400 `bad_request`：显式空内容 |
| `DELETE /api/memory/{id}` | 删除记忆 | — | `Deleted` | — |
| `GET /api/memory/search` | 按相关性检索并记录命中 | `MemorySearchQuery` | `MemoryHit[]` | 400 `bad_request`：空 `q` |

| 字段 | 类型 | 必填 | 默认 | 说明 |
| --- | --- | --- | --- | --- |
| `scope` / `scopeRef` / `kind` | string | 否 | 无过滤 | `MemoryQuery`；去空白后精确过滤 |
| `query` | string | 否 | 无过滤 | `MemoryQuery`；内容/标签 LIKE |
| `limit` / `offset` | integer | 否 | 200 / 0 | `MemoryQuery`；最多 500 |
| `q` | string | 是 | — | `MemorySearchQuery`；去空白后非空 |
| `limit` | integer | 否 | 20 | `MemorySearchQuery`；路由最多 200、实际最多 50 |
| `sessionId` | string | 否 | 无会话限定值 | `MemorySearchQuery`；只匹配指定会话的 `session` 记忆，`project` 仍可匹配 |
| `includeGlobal` | boolean | 否 | true | `MemorySearchQuery`；是否纳入 `global` |

| `MemoryInput` 字段 | 类型 | 必填 | 创建默认 | 说明 |
| --- | --- | --- | --- | --- |
| `id` | string | 否 | `mem_…` | PATCH 忽略 |
| `content` | string | POST 是 | — | 去空白后非空 |
| `scope` | string | 否 | `global` | 去空白转小写，无枚举校验；常见 `global` / `session` / `project` |
| `scopeRef` | string | 否 | null | 作用域引用；PATCH 空串清除 |
| `kind` | string | 否 | `fact` | 示例类别 `fact` / `preference` / `decision` / `insight` / `task`，不做枚举校验 |
| `tags` | string[] | 否 | `[]` | 去空白和空项，整组替换 |
| `importance` | number | 否 | 0.5 | 裁到 [0,1] |
| `sourceSessionId` / `sourceMessageId` | string | 否 | null | PATCH 忽略 |
| `expiresAt` | string | 否 | null | PATCH 空串清除；不校验时间格式 |

搜索返回平铺的记忆内容与 `score`，不是 `{entry,score}`；命中计数在取出响应快照后更新。示例按上表顺序。

**写入会合并，不会重复堆叠**：`POST /api/memory` 与自动抽取走同一条路径——先按规范化内容（`content_key`，去掉空白与中英标点、转小写）精确命中；未命中则在最近 300 条里按字符 bigram 的 Dice 相似度找近邻，`≥ 0.85` 视为同一件事：合并标签（并集，最多 8 个）、`importance` 取较大值、`scope` 取更宽者（`global` 优先并清空 `scopeRef`），只有新内容比旧的长 8 个字符以上才替换正文。所以对同一事实反复 `memory_save`（或模型抽取重复）不会产生多条记录。

**记忆列表**

```json
[
  {
    "id": "mem_4261e4f4f56d4d6b9b4d6c34142e14b5",
    "scope": "global",
    "scopeRef": null,
    "kind": "fact",
    "content": "Docs fact",
    "tags": [],
    "importance": 0.5,
    "sourceSessionId": null,
    "sourceMessageId": null,
    "hitCount": 0,
    "lastHitAt": null,
    "createdAt": "2026-11-27T14:11:32.040Z",
    "updatedAt": "2026-11-27T14:11:32.040Z",
    "expiresAt": null
  }
]
```

**新增记忆**

```json
{
  "id": "mem_4261e4f4f56d4d6b9b4d6c34142e14b5",
  "scope": "global",
  "scopeRef": null,
  "kind": "fact",
  "content": "Docs fact",
  "tags": [],
  "importance": 0.5,
  "sourceSessionId": null,
  "sourceMessageId": null,
  "hitCount": 0,
  "lastHitAt": null,
  "createdAt": "2026-11-27T14:11:32.040Z",
  "updatedAt": "2026-11-27T14:11:32.040Z",
  "expiresAt": null
}
```

**修改记忆**

```json
{
  "tags": [
    "docs"
  ],
  "hitCount": 1,
  "lastHitAt": "2026-11-27T14:11:32.069Z"
}
```

**删除记忆**

```json
{
  "deleted": "mem_4261e4f4f56d4d6b9b4d6c34142e14b5",
  "ok": true
}
```

**记忆检索**

```json
[
  {
    "id": "mem_4261e4f4f56d4d6b9b4d6c34142e14b5",
    "scope": "global",
    "scopeRef": null,
    "kind": "fact",
    "content": "Docs fact",
    "tags": [],
    "importance": 0.5,
    "sourceSessionId": null,
    "sourceMessageId": null,
    "hitCount": 0,
    "lastHitAt": null,
    "createdAt": "2026-11-27T14:11:32.040Z",
    "updatedAt": "2026-11-27T14:11:32.040Z",
    "expiresAt": null,
    "score": 2.5
  }
]
```


### Plugins

| 方法和路径 | 用途 | 请求 / 查询 | 成功 | 业务错误 |
| --- | --- | --- | --- | --- |
| `GET /api/plugins` | 插件列表 | — | `PluginInfo[]` | — |
| `GET /api/commands` | 插件斜杠指令（发了就直接跑工具，不进模型） | — | `{items:[{name,description,plugin,tool,args}],pluginAvailable}`；`args` 是参数模板（没声明时为 `[]`）；按 `name` 升序，只含已启用的插件 | 服务里没装插件宿主时 `items:[]` 且 `pluginAvailable:false`，不返回 500 |
| `GET /api/plugins/{id}` | 插件详情 | — | `PluginInfo` | 404 `not_found` |
| `POST /api/plugins/scan` | 扫描插件目录 | — | `PluginInfo[]` | 见宿主错误 |
| `POST /api/plugins/install` | 安装服务端本地插件 | `InstallBody` | `PluginInfo` | 400 `bad_request`/`config_error`；500 `io_error`/`internal_error`/`tool_error` |
| `POST /api/plugins/{id}/enabled` | 启用或停用 | `EnabledBody` | `PluginInfo` | 400 `bad_request`/`config_error`；404 `not_found`；500 宿主错误 |
| `DELETE /api/plugins/{id}` | 卸载插件 | — | `Deleted` | 404 `not_found`；500 宿主错误 |
| `POST /api/plugins/reload` | 重载插件 | — | `PluginInfo[]` | 见宿主错误 |

`PluginInfo.lastCrash` 是崩溃记录（只在内存里，重载即清）：

```jsonc
{ "at": "2026-12-03T07:20:00Z", "kind": "panic", "op": "my_tool",
  "detail": "… at crates/lumen-plugins/src/host.rs:123",
  "argsPreview": "{\"q\":\"…\"}", "stack": ["lumen+0xa2f2a0", "lumen+0xa2ff10", "0x7f3c9a1b2c30"] }
```

`kind` 是 `trap`（wasm 指令级失败，这次调用坏、实例还能用）或 `panic`（宿主线程 panic，
实例会被标成不可用）。`stack` 只有 panic 有，最多 8 帧；release 是 `strip = true` 的，
所以帧里的地址是相对可执行文件的偏移（`lumen+0x…`）而不是函数名——用同一版本、带符号的
二进制跑 `addr2line -f -C -e <lumen> 0xa2f2a0` 才能换回源码位置；版本一变偏移就变。
算不出来的地址（例如 libc 的帧）原样保留成 `0x55d0…`，不会因为折不动而丢帧。

插件声明面（`[[config]]` / `[[pages]]`）与分发：

| 方法和路径 | 用途 | 请求 / 查询 | 成功 |
| --- | --- | --- | --- |
| `GET /api/plugins/{id}/config` | 读取配置项声明与当前值 | — | `{id, fields, values}`；`fields[]` 每项是 `{key, kind, label, description, options, secret, default, hasValue, min, max, maxChars, maxBytes}`：`kind` 取 9 种之一（`string`/`text`/`number`/`int`/`float`/`boolean`/`select`/`json`/`file`），也可以是 AstrBot 写法的 `dict`/`list`——它们是 `json` 的受限别名（`dict` 只收 JSON 对象、`list` 只收 JSON 数组），`kind` 原样回传不折叠成 `json`，前端据此标注「AstrBot 兼容写法」；`min`/`max` 只对 `int`/`float` 有意义，`maxChars`（已按缺省 8000 / 硬顶 20000 算好）只对 `text` 给值、`maxBytes`（16 KiB / 硬顶 64 KiB）对 `json`/`dict`/`list` 给值，不适用的给 `null`；`secret` 字段不进 `values`，只给 `hasValue` |
| `PUT /api/plugins/{id}/config` | 保存配置 | `{values}` | `{id, values}`；未知键 → 400 `插件 \`id\` 没有配置项 \`x\``；类型/范围不符 → 400 `配置项 \`hosts\` 需要 json（对象或数组），收到字符串`（文案指到字段），别名同理：`配置项 \`limits\` 需要 dict（JSON 对象），收到数组` / `配置项 \`tags\` 需要 list（JSON 数组），收到对象`；`file` 按插件目录校验存在性与越界，`../x` 直接 400 |
| `GET /api/plugins/{id}/config/history` | 配置的历史版本（新 → 旧） | — | `{id, versions:[{savedAt, file, keys, changed}]}`；`changed` 是相对上一版变化的键（首版为全部键），最多 20 版 |
| `GET /api/plugins/{id}/config/history/{file}` | 读某一版配置 | `file` 取自列表 | `{id, file, savedAt, values}`；`secret` 字段掩码成 `••••`；文件名非法（含 `../`）或不在列表里 → 400 `bad_request` |
| `POST /api/plugins/{id}/config/rollback` | 回滚到某一版：按当前清单校验后写回，并把自己记成一条新快照 | `{file}` | `{id, values, savedAt}`；`values` 里 `secret` 掩码成 `••••`；旧值过不了当前清单 → 400 `bad_request` |
| `GET /api/plugins/{id}/config/history/{file}/diff` | 某一版配置的逐键差异（对当前或对另一版） | `against` 缺省 `current`，也可给另一份快照的 `file` | `{plugin, diff:{file, other, changes:[{key, before, after, secret}], unchanged}}`；`before` 恒取较早的一侧、`after` 恒取较晚的一侧，某一侧为 `null` 表示该键在这一侧不存在（新增/删除）；`secret:true` 的键两侧值都是 `••••`；`unchanged` 只给键名。`{file}` 不在历史里 → 404；`against` 不是 `current` 又不在历史里 → 400；文件名含 `..` 或不合法 → 400 |
| `GET /api/plugins/{id}/pages` | 插件自带的页面清单 | — | `{id, pages:[{name,title,entry,actions,confirm}]}`；`actions` 是页面可调用的工具名，`confirm` 是需要宿主二次确认的子集 |
| `GET /api/plugins/{id}/pages/{name}` | 取页面 HTML | — | `text/html`，带 `Content-Security-Policy: sandbox allow-scripts; …`；越界 → 404 |
| `POST /api/plugins/{id}/pages/{name}/actions/{tool}` | 执行页面声明的动作 | `{args?, sessionId?}`；`args` 必须是对象，缺省 `{}` | 只读工具：`{plugin,page,tool,ok,content,display?,isError}`；非只读工具：**202** `{needsApproval:true,approvalId,plugin,page,tool,args,spec:{name,description},expiresInSec:120}`，**不执行**；未声明动作 → 400 |
| `POST /api/plugins/{id}/pages/{name}/actions/{tool}/confirm` | 宿主界面的二次确认（令牌一次性、TTL 120 秒、最多 50 条未过期且未裁决的；**令牌落库，重启后 120 秒窗口内仍然有效**） | `{approvalId, approve}` | `approve:true` → 200 `{plugin,page,tool,ok,content,display?,isError}`；`approve:false` → 200 `{ok:false,cancelled:true}`；过期 → 410 `{error:"确认已过期，请重新触发",code:"gone"}`；已裁决（allow/deny/错配消耗都记在库里的 `resolved_at`）→ 410 `{error:"这条待确认已经裁决过，令牌已作废",code:"gone"}`；从未发过（含被容量挤掉）→ 400 `确认令牌不存在或已被使用`；归属不匹配 → 400 `确认令牌与插件/页面/工具不匹配`（错配同样消耗令牌） |
| `GET /api/plugins/{id}/hooks` | 插件声明的钩子（只读清单，和是否已加载无关） | — | `{id, hooks:[{name,label,title,kind,description,reads,writes}]}`；`title` 是钩子点的中文名，`kind` 是**按钩子点推导**的实际能力（`gate` 才拦得住），`label` 与 `title` 同值（历史字段）；没声明时是 `[]` |
| `POST /api/plugins/{id}/hooks/{point}/try` | 试跑一次钩子：真的执行 wasm，但**不执行工具、不写审计** | `{payload?, fromAuditId?, fromSessionId?, toolName?}`；三种取样互斥、`payload` 优先，同时给两种 → 400「只能选一种取样方式」；`toolName` 只配 `fromSessionId`；都不给按钩子点构造默认载荷（`tool.*` 带 `tool/arguments/sessionId`，`turn.*` 带 `userText`） | `{plugin, point, allowed, deniedBy, reason, latencyMs, raw, source, payloadPreview, payloadNote}`；`source` 是 `payload\|audit\|session\|default`，`payloadNote` 说明样本出处（如「会话 3f1c9a2e · 工具 time_now · 消息 m00002」）；`raw` 与 `payloadPreview` 都截断 2000 字符，预览还要脱敏（`sk-…` → `sk-••••`，`key=` / `token=` 的值 → `••••`，敏感字段名整值 → `••••`）；未知 `point` 或插件未声明该钩子 → 400；调用失败按「失败即放行」给 `allowed:true` + `error` |
| `GET /api/plugins/hook-calls?sessionId=&limit=` | 会话里最近几次真实工具调用（给试跑取样选，只读消息表） | `sessionId` 必填；`limit` 1–20，缺省 5 | `{sessionId, calls:[{tool, callId, messageSeq, at, preview}]}`；按工具名去重、保留最新一次，`preview` 与试跑同一套脱敏、截 300 字符；`sessionId` 为空 → 400，会话没有消息 → 400「该会话还没有消息…」 |
| `GET /api/plugins/market?repo=` | 读仓库索引 | `repo` 为本地目录或 `http(s)` 地址 | `{repo,name,generatedAt,currentVersion,signature:{signed,keyId,trusted,verified,enforced,trust,trustKeyPrefix,label,detail},plugins:[…permissions,pages,hooks,hookDetails,tools,dependencies,missingDependencies,installed,compatible,installedVersion,hasUpdate,signed,trust,trustKeyPrefix]}`；`permissions` 是能力名数组，`pages` 是页面名数组，`hooks` 是钩子名数组（老契约），`hookDetails` 是钩子声明面 `[{name,title,kind,description,reads,writes,enforced}]`（索引里只写了名字的钩子仍然落成裸字符串，所以老索引的签名不受影响；`enforced` 由 `reads`/`writes` 是否为空推导，不参与签名），`tools` 是工具**数量**，`dependencies` 是 id → 版本约束；`installedVersion` 是本机已装版本（没装为 `null`），`hasUpdate` 表示已装版本低于仓库版本。`signed` 是仓库级签名状态（同仓库每条一样）；`trust` 是逐条的验签结论：`active`（当前密钥命中）/`retired`（退役密钥命中，可装但建议重签）/`untrusted`（列表非空但都没命中，拒装）/`unverified`（列表为空、未强制）/`unsigned`（索引没签名）；`trustKeyPrefix` 是命中公钥（其余情况是 `keyId`）的前 8 字符 |
| `GET /api/plugins/market/repos` | 列出收藏的插件源并探测可达性 | — | `{repos:[{url,kind,name,reachable,plugins,error,signed,trust,generatedAt,stale,entryIssues}]}`；`kind` 是 `remote` 或 `local`；按设置里的 `marketRepos` 顺序返回；最多 4 个并发探测，远程源单次 20 秒超时；单个源失败只把该条置为 `reachable:false` 并把一句话原因放进 `error`（成功时为 `null`），不影响其它源；收藏为空时是 `[]`。后 5 个字段追加在老 6 个之后：`signed` 是索引带签名、`trust` 是验签档位（`active`/`retired`/`untrusted`/`unverified`，没签名为 `null`）、`generatedAt` 是索引原文（读不到为 `null`）、`stale` 表示生成时间距今 > 7 天或缺失/解析不了（源不可达时固定 `false`）、`entryIssues` 是 `minLumen` 高于当前宿主版本的条目数 |
| `GET /api/plugins/market/health` | 一次巡检所有收藏源：可达性 + 签名档位 + 索引新鲜度 | — | `{checkedAt, repos:[…], summary:{total,reachable,stale,unsigned,trusted}}`；`checkedAt` 是 UTC 毫秒精度 RFC3339；`repos` 与 `/market/repos` 同形同序；`summary` 由服务端汇总：`unsigned` 只数可达的源、`trusted` 含退役密钥命中；收藏为空时 `repos:[]`、各项计数为 0 |
| `GET /api/plugins/market/plan?repo=&id=` | 带依赖安装的预演：会装谁、谁已满足、谁挡住 | `repo` 为本地目录或 `http(s)` 地址，`id` 必填 | `{repo, id, order:[id], already:[id], install:[{id,name,version,description,permissions,tools,minLumen,compatible,sha256,path,dependencies}], blocked:{versionIssues:[{id,requirement,installed}], missing:[{plugin,requirement}], reason}}`；`order` 是这次会装的顺序（被依赖的在前、含目标自己），`already` 是已满足不重装的依赖，`blocked.reason` 是一句可直接显示的原因（没有挡路时为 `null`）；**挡路也返回 200**，前端据此禁用「继续安装」；`id` 不在仓库里、或闭包成环 → 400（环文案「检测到依赖环：a → b → a」） |
| `POST /api/plugins/market/install` | 按索引安装 | `{repo, id, allowHashMismatch?, upgrade?, withDependencies?}`；`upgrade` 默认 `false`，为 `true` 才允许用更高版本覆盖；`withDependencies` 默认 `false`（老行为：只装这一只），为 `true` 时先按 plan 算账、再按 `order` 把缺的依赖一起装（远程仓库每个包都 `materialize` + 摘要校验 + `cleanup`） | `PluginInfo` + `upgradedFrom`（非升级为 `null`）+ `signatureWarning`（仅 `trust=retired` 时是重签提示字符串，其余为 `null`）；`withDependencies` 时另带 `installed:[id]`（这次真装上的，按安装顺序）与 `already:[id]`（本来就满足的依赖）；依赖挡路 → 400，文案形如「插件 `kit` 需要 `ghost *`，仓库里没有」/「本机 `base` 是 0.1.0，不满足 `>=0.2.0`」；带依赖装到一半失败 → 400「按依赖安装失败：第 2/3 个 `kit` 没装上（…）；已经装好：base（不回滚，需要的话手动卸载）」；摘要不符/版本过低 → 400，已装版本高于仓库 → 400 `bad_request`（不降级）；当前密钥列表非空时签名缺失或 keyId 不在任何列表 → 400 `bad_request`，文案以「插件仓库签名校验失败：」开头；命中退役密钥 → 200，允许安装并带 `signatureWarning` |
| `POST /api/plugins/market/upgrade-all` | 一键升级：把已装且仓库有更新的插件按依赖序升完，单个失败不中断 | `{repo, dryRun?, allowHashMismatch?}`；两个布尔默认 `false`；`repo` 是本地目录或 `http(s)` 地址 | `{repo, dryRun, upgraded:[{id,ok,fromVersion,toVersion,error}], skipped:[{id,reason}], summary:{candidates,upgraded,skipped,failed}}`；只处理「本机装了 + 仓库版本更高 + `minLumen` 满足 + 签名可信」的条目，其余进 `skipped` 并给具体理由（「需要 Lumen ≥ 99.0.0（当前 0.41.0）」「本机版本更新（1.2.0 > 1.0.0），不降级」「签名不可信…」「需要先安装依赖 base（一键升级只升已装的，不装新插件）」）；没装过的一律不动；顺序取自 `plan_install` 的拓扑序（被依赖的在前，候选先从已装表摘掉再算）；每个插件各自 `stage`（远程仓库 = `materialize` + 摘要校验 + `cleanup`）→ 安装，谁失败只把谁记成 `ok:false` + `error`，后面的照升；`dryRun` 只算不装（`upgraded` 里照列候选与 `fromVersion`/`toVersion`）；`summary.candidates` 是通过初筛的候选数、`skipped` 是初筛挡下的、`failed` 是 `upgraded` 里 `ok:false` 的条数；`repo` 为空或本地目录不存在 → 400 |
| `GET /api/plugins/market/upgrade-plan?repo=` | 按自动升级策略算一份计划：只出建议，不装不下载 | `repo` 可省（省了就取设置里收藏的第一个源）；本地目录或 `http(s)` 索引 | `{repo, channel, enabled, items:[{id,installedVersion,availableVersion,action,reason}], upgradable, blocked}`；`action` 是 `upgrade`/`skip`/`blocked`，`reason` 是中文理由（`已是最新`/`超出通道（major）`/`超出通道（minor）`/`未签名，策略要求可信`/`依赖缺失：x >=0.2.0`/`需要先升依赖 a`/`补丁版本`/`次版本`/`需要 Lumen ≥ x（当前 y）`）；判定顺序：最新 → 通道（major 恒 skip）→ 策略要求的可信签名 → 本机缺依赖 → `minLumen` → 依赖自己在计划里被挡住（不动点迭代，下游跟着 `blocked`）；只对已装条目出建议；`channel` 是本次生效的通道，`enabled` 是策略开关（关着也照算）；`upgradable`=`action==upgrade` 条数、`blocked`=`action==blocked` 条数；收藏为空且没给 `repo` → 400 |
| `POST /api/plugins/market/upgrade-plan/apply` | 执行策略计划：只装 `action=="upgrade"` 的条目，按依赖拓扑序、单个失败不中断 | `{repo, dryRun?}`；`dryRun` 默认 `false` | `{applied:[{id,from,to}], failed:[{id,error}], skipped}`；顺序与 `upgrade-all` 同一套 `order_candidates`（被依赖的在前），skip/blocked 一律不碰；`skipped` 是计划里 skip+blocked 的条数（含排序阶段挡下的）；`dryRun:true` 走完全同一套判定但不进安装器——`applied` 照列 `from`/`to`，磁盘不动；`repo` 为空 → 400，本地目录不存在 → 400（与 `/market` 同一套文案） |
| `GET /api/plugins/market/upgrade-plan/last` | 上一次「定期检查」的结果：**只读快照，不触发新检查、不装任何东西** | 无 | `{enabled, everyHours, checkedAt, nextCheckAt, sources:[{repo, ok, upgradable, blocked, error?}], summary:{upgradable, blocked, sources}}`；`enabled` 只看 `plugins.autoUpgrade.checkEveryHours`（`0` = 关），`everyHours` 是当前设置；从没跑过 → `checkedAt: null`、`nextCheckAt: null`、`sources: []`（客户端据此显示「未开启自动检查」，不要编时间）；`nextCheckAt` 用**当前**间隔按 `checkedAt + everyHours` 重算，改过间隔后旧值不作数；`error` 只在 `ok:false` 的那个源上出现，单个源失败不影响别的源 |
| `POST /api/plugins/install-order` | 按依赖拓扑序预览安装顺序 | `{repo?}`；缺省用设置里的仓库地址，接受本地目录或 `http(s)` | `{order:[id], missing:[…], errors:[…]}`；同层按 id 字典序，缺失依赖与环在 `missing`/`errors` 里逐条说明，环的文案是「检测到依赖环：a → b → a」 |
| `GET /api/plugins/graph` | 本机插件依赖图（只读） | 无 | `{nodes:[id], edges:[[from,to]], order:[id], cycles:[[id,…]], missing:[[id,label]]}`；`edges` 方向是「依赖方 → 被依赖方」（含自依赖 `a → a`），`order` 是可加载部分的分层拓扑序（被依赖的在前、同层按 id 字典序，环上的插件不在里面），`cycles` 每项是一条闭环路径且首尾同 id（`["a","b","a"]`，自依赖 `["a","a"]`），`missing` 的标签形如 `base >=0.2.0` |
| `GET /api/plugins/export?secrets=` | 导出 `lumen-plugins/1` bundle | 默认抹掉 secret | `{format, exportedAt, lumen, plugins:[{id,version,enabled,minLumen,config,redacted}]}` |
| `POST /api/plugins/import` | 导入 bundle | `{bundle, dryRun?}` | `{dryRun, applied:[{id,enabled,configKeys}], skipped:[{id,reason}]}` |
| `POST /api/plugins/validate` | 插件清单体检（只读目录，不安装、不写库） | `{dir}`；绝对路径，或相对 `data_dir` 的路径 | `{ok,id,version,toolCount,pageCount,configCount,issues:[{level,field,message}]}`；`level` 为 `error`/`warning`，有 `error` 仍返回 200 且 `ok:false`，目录不存在 → 400 `bad_request` |

插件能力授权（声明 ≠ 授权：闸门在加载/启用期，没授权的风险能力不生效）：

| 方法和路径 | 用途 | 请求 / 查询 | 成功 | 业务错误 |
| --- | --- | --- | --- | --- |
| `GET /api/plugins/grants` | 全部插件的能力授权视图 | — | `{items:[{id, declared, granted, pending, status}]}`；`pending` 非空的那批 `status` 就是 `blocked` | — |
| `GET /api/plugins/{id}/grants` | 单个插件的授权视图 | — | `{id, declared, granted, pending}`；`declared` 来自清单，`granted` 是宿主真的会放行的（含默认授予的 `kv`/`log`/`time`），`pending` 是两者之差 | 404 `not_found` |
| `POST /api/plugins/{id}/grants` | 授予或撤销一项能力；成功就地重载该插件（不用重启进程） | `{capability, grant?}`；`grant` 缺省按 `true` | `{id, plugin: PluginInfo, grants: {declared, granted, pending}}`；`plugin.status` 已是重载后的值（`loaded` 或仍 `blocked`） | 400 `bad_request`（`capability` 为空、宿主不认识这个能力、或清单没声明它——授权表不能凭空造权）；404 `not_found` |
| `GET /api/plugins/{id}/grants/events` | 最近 50 条授予/撤销事件（新 → 旧） | — | `{id, events:[{id, pluginId, capability, action, at, note}]}`；`action` 为 `grant`/`revoke`/`auto`（`auto` 是常规能力首次加载自动落库） | 404 `not_found` |

插件运行日志（插件调 `host_call("log")` 时宿主落库的那份，每插件最多留 2000 条）：

| 方法和路径 | 用途 | 请求 / 查询 | 成功 | 业务错误 |
| --- | --- | --- | --- | --- |
| `GET /api/plugins/{id}/logs?sessionId=&level=&since=&until=&limit=&beforeId=&search=` | 最近的运行日志（新 → 旧），可按触发它的回合、等级阈值、时间窗与**消息内容**筛，并往前翻页 | `limit` 缺省 200，任何值都夹到 1–500（SQL 里取 `limit+1` 判 `hasMore`）；`sessionId` 可选，空串/空白等于不筛；`level` 可选，**只收** `debug`/`info`/`warn`/`error`，语义是**阈值**（≥ 该级别，所以 `warn` 同时回 `warn` 与 `error`），其它值 → 400「未知的日志级别：x（可选 debug / info / warn / error）」；`since`/`until` 可选（严格 RFC3339，如 `2026-11-30T00:00:00.000Z`，带时区偏移的会归一成 UTC 毫秒），闭区间 `since <= at <= until`，非法输入 → 400「since 需要 RFC3339 时间」/「until 需要 RFC3339 时间」，`since > until` → 400「since 不能晚于 until」；`beforeId` 可选，取「更早一页」——传上一页最后一条的 `id`，游标不存在时返回空页（不回退到第一页）；`search` 可选，按**消息内容**做子串匹配：**大小写不敏感**（`KV` 与 `kv` 命中同一批；SQLite `LIKE` 的 ASCII 折叠，中文本身没有大小写），输入里的 `%`、`_`、`\` 一律**按字面**匹配（服务端转义后配 `ESCAPE '\'`，所以 `search=%25` 找的是「消息里真的有个百分号」，不是通配符），**空串/纯空白等于不过滤**，两侧空白会被 trim，超过 200 字符**只截断到前 200 个字符而不报错**（用响应里的 `searchTruncated` 告知）；与 `sessionId`/`level`/时间窗/`beforeId` 是 AND 关系 | `{id, items:[{id, pluginId, level, message, at, sessionId}], entries, total, levels:{debug,info,warn,error}, since, until, hasMore, search, searchTruncated, sessions:[{id, title, count}]}`；`items` 与 `entries` 是同一份（后者留给老客户端）；`total` 是**当前筛选**下的条数；`levels` 是该插件**全量**四级计数，`GROUP BY level` 单独跑、不受任何筛选影响（页面用它标「≥ warn（3）」这种「能筛出多少」，`total` 才是「现在显示多少」）；`since`/`until` 回显归一后的实际值（没传为 `null`）；`hasMore` 表示还有更早的行；`search` 回显归一后（trim + 截断）真正生效的词，没传为 `null`；`searchTruncated` 为 `true` 表示原词超过 200 字被截过；**`total` 吃 `search`**（它回答的是「当前筛选下多少条」，翻页时不能退化成全量），而 `levels` 依旧不受任何筛选影响；`level` 只会是四级之一（写入时归一），`message` 最多 2000 字符，`sessionId` 是宿主记录的触发回合（加载期等无回合路径为 `null`，插件自带的 `session_id` 不采信）；`sessions` 是该插件在 `since` 范围内出现过的会话（`LEFT JOIN sessions` 取标题，无标题回落 id 前 12 位，按最近活跃倒序，最多 20 条，不受 `sessionId` 影响） | 400 `bad_request`（`level` 不在四级内、`since`/`until` 非 RFC3339、`since > until`）、404 `not_found` |
| `GET /api/plugins/{id}/logs/sessions?since=` | 按会话汇总该插件的日志（页面下拉与「只看异常」用） | `since` 可选（严格 RFC3339），同时收窄会话组与 orphan 组；非法 `since` 是 400 | `{id, sessions:[{sessionId, title, total, warn, error, firstAt, lastAt}], orphan:{total, warn, error}}`；`sessions` 按最近活跃倒序、最多 20 个；`title` 优先取会话标题，缺失时回落 id 前 12 位；`session_id` 为 `NULL`/空串的日志归到 `orphan`——**单独 `COUNT`/`SUM`，不占 `sessions` 的 20 个名额**，所以会话再多 orphan 也是全量 | 400 `bad_request`（`since` 非 RFC3339）、404 `not_found` |
| `DELETE /api/plugins/{id}/logs` | 清空该插件的日志 | — | `{id, removed}`；日志不是账本，删了不补写（没有按会话删的入口） | 404 `not_found` |
| `GET /api/plugins/log-counts?sessionId=&since=` | 全部插件的日志条数，可按会话与时间范围筛 | `sessionId` 可选，空串/空白等于不筛；`since` 可选（严格 RFC3339）；两者可同时给 | `{counts:{pluginId:n}}`；没有日志（或该会话/该时间范围内没有日志）的插件不出现；非法 `since` 是 400 `{"error":"since 需要 RFC3339 时间","code":"bad_request"}` | 400 `bad_request` |
| `GET /api/plugins/logs?session=&level=&since=&until=&plugin=&beforeId=&limit=&search=` | **跨插件**的同一时间窗：一个页面看全部插件最近的 warn/error（新 → 旧） | `session`/`level`/`since`/`until`/`beforeId`/`limit`/`search` 与单插件版**逐字同义**（同一个阈值级别校验、同一套 RFC3339 归一与「since 不能晚于 until」、同样 `limit+1` 判 `hasMore`、同样游标不存在时返回空页；`search` 同样是大小写不敏感的子串、`%`/`_` 按字面、空串等于不过滤、trim 后按 200 字符截断并由 `searchTruncated` 告知）；多一个 `session`：只留这个会话写的行（参数名与导出端点一致，单插件版叫 `sessionId`），空串/纯空白等于不筛，trim 后超过 64 个字符 → 400「session 最多 64 个字符」，**会话不存在不报 404**（日志是历史事实，删掉的会话也要能查）；多一个 `plugin`：逗号分隔的插件 id（`plugin=a,b`），逐项 trim、丢空串、去重保序、最多取 64 个，**空串/全空白等于不筛**（`plugin=` 与不带一样是全量），未知 id 不报错、只是筛不出东西；静态 `/plugins/logs` 与 `/plugins/{id}/logs` 不冲突 | `{items:[{id, pluginId, level, message, at, sessionId}], levels:{debug,info,warn,error}, plugins:[{id, total, warn, error}], hasMore, session, since, until, search, searchTruncated}`；**故意没有 `total`**——当前筛选下的条数就是 `levels` 里 ≥ 阈值那几级的和，客户端自己加（多返回一个数就多一处会和 `levels` 对不上的地方）；`levels` 吃会话、时间窗与 `plugin` 集合、**既不吃 `level` 阈值也不吃 `search`**（否则切到「≥ warn」时 debug/info 两张卡永远是 0，看不出这个窗口里到底有没有）；`plugins` 是每插件 tally，**吃会话 + 时间窗 + 阈值 + `plugin` 集合 + `search`**（否则「命中 2 条」下面会列着 12 条的插件合计）、忽略 `beforeId`/`limit`（读起来就是「在这个筛选下谁在刷错」），按 `error` → `warn` → `total` → `id` 倒序，选着 `warn` 时 `total` 只数 `warn/error`，`plugin=` 过滤后这一条只剩选中的插件；`hasMore` 只指「还有更早的行」；`session` 回显 trim 后的会话 id（不筛为 `null`） | 400 `bad_request`（`level` 不在四级内、`since`/`until` 非 RFC3339、`since > until`、`session` 超过 64 字符），文案与单插件版一字不差；**未知插件不 404**、**未知会话也不 404**（聚合视图不该因为一个已卸的插件或一个已删的会话整页失败） |
| `GET /api/plugins/logs/export?format=&meta=&session=&level=&since=&until=&plugin=&search=&limit=` | 把**当前筛选下最新的一批**日志导成附件（留档：CSV 丢进 Excel，JSON 连筛选条件一起存） | `format` 只认 `csv`（缺省）与 `json`，首尾空白与大小写不敏感，其它值 400；`meta` 是**布尔**（缺省关，只认 `1`/`true` 与 `0`/`false`，空串等于没传，其它值 400），且**只对 `csv` 生效**——配 `format=json` 是 400「meta 只对 csv 生效（json 自带 filters）」，因为 JSON 正文自己就带着 `exportedAt`/`filters`/`count`/`hasMore`；`session`/`level`/`since`/`until`/`plugin`/`search` 与 `GET /api/plugins/logs` **逐字同义**（同一个校验函数、同一句 400）；`session` 空白等于不筛、trim 后超过 64 个字符 → 400，**会话不存在不报 404**（历史事实）；`limit` **只能往小里给**，缺省与上限都是 5000（超过按 5000，非正数按 1）；`beforeId` **收下但不理**（导出是快照、不续传，传了也不报错）；**不带 `levels`/`plugins` tally** | `content-type` 是 `text/csv; charset=utf-8` 或 `application/json; charset=utf-8`，`content-disposition: attachment; filename="lumen-plugin-logs-<YYYY-MM-DD>.<csv\|json>"`（UTC 日期）；被截断时多一个 `x-lumen-truncated: 1`（没截断就没有这个头）；`meta=1` 且 CSV 时多一个 `x-lumen-meta-sha256: <64 位小写 hex>`，**正文一个字节都不变**（见下文「插件日志导出」）。CSV：UTF-8 BOM + CRLF，表头 `at,plugin,level,session,message`，字段按 RFC4180 转义（双引号包裹 + `""`），`message` 里的换行原样保留，`sessionId` 为空时是空列。JSON：`{exportedAt, filters:{session,level,since,until,plugin,search}, count, hasMore, items:[…与列表 item 同形…]}` | 400 `bad_request`：`format` 不是 `csv`/`json`（文案「format 只能是 csv 或 json（缺省 csv）」）、`meta` 不是 0/1、`meta=1` 配 `format=json`，以及列表那套筛选错误（`level` 未知、`since`/`until` 非 RFC3339、`since > until`、`session` 超 64 字符） |

日志的 `at` 是宿主写入时的 UTC 毫秒串（`2026-11-30T08:01:02.123Z`，定长 24 字符），`since`/`until` 也被归一成同一形状，所以 SQL 里直接做**字符串**比较就等价于时间比较；这是一条硬前提——改写入格式（带偏移、去掉毫秒）必须同时改存储层的比较。翻页用 `beforeId` 游标而不是 `offset`：同一毫秒的多条日志靠 `(at DESC, id DESC)` 里的 `id` 决胜，所以「加载更早」既不重复也不丢行。

跨插件的游标与单插件版同一个语义：`(at, id)` 是全序，`id` 全局唯一、不按插件分段，所以翻页可以跨插件边界——同毫秒的两条（不同插件各一条）也靠 `id` 决胜，既不重复也不丢行；`beforeId` 对应的行已被 2000 条裁剪掉时给空页，不会悄悄回退到第一页。`GET /api/plugins/logs?level=warn&plugin=logdemo,hello` 的响应：

```json
{
  "items": [
    { "id": "01j9z…k2", "pluginId": "logdemo", "level": "warn", "message": "冒烟日志：kv 写入被拒", "at": "2026-11-30T08:01:02.123Z", "sessionId": "01j9z…ab" },
    { "id": "01j9z…j7", "pluginId": "hello", "level": "error", "message": "工具调用失败：timeout", "at": "2026-11-30T08:00:58.004Z", "sessionId": null }
  ],
  "levels": { "debug": 0, "info": 6, "warn": 1, "error": 1 },
  "plugins": [
    { "id": "hello", "total": 1, "warn": 0, "error": 1 },
    { "id": "logdemo", "total": 1, "warn": 1, "error": 0 }
  ],
  "hasMore": false,
  "session": null,
  "since": null,
  "until": null
}
```

`levels` 里 `info: 6` 说明这个窗口还有 6 条 info 被 `level=warn` 挡住了（卡片照常显示它们的条数）；`plugins` 按「谁在刷错」排序，`hello` 在前是因为它的 `error` 数。

#### 插件日志导出

`GET /api/plugins/logs/export` 与 `GET /api/plugins/logs` **共用同一套筛选**（同一个
`aggregate_filter_parts`：`session` 会话、`level` 阈值、`since`/`until` 归一与「不能
倒序」、`plugin` 集合、`search` 口径），差别只在交付方式——列表是给人翻的，导出是给人
留档的：

- **`session=<id>`：导出与前缀筛选同源**。它用的就是列表页「按会话收窄」那一个存储层
  条件（同一个 `normalize_session`、同一条 `session_id = ?`），不是前端先查会话再过滤，
  所以导出的行集合 = 页面上选中该会话时看到的那批。空白等于不筛，`trim` 后超过 64 个
  字符是 400。**会话不存在不报 404**：日志是历史事实，会话删了、归档了，按 id 仍然要
  能导出来（查不到就是 0 行，不是错误）。

- **两种格式**：`format=csv`（缺省）或 `format=json`。CSV 是「丢进 Excel 排序/透视」的
  形状（UTF-8 BOM + CRLF + RFC4180 转义，`message` 里的换行原样保留，不压成空格）；
  JSON 是「连这份档案按什么条件导的都记下来」的形状（`exportedAt` + `filters` +
  `count` + `hasMore` + `items`），`items` 与列表端点的 item 同形同序（新 → 旧）。
- **上限 5000 行**：`limit` 只能往小里给（缺省与上限都是 5000，非正数按 1）。超过上限
  时按 5000 行返回，并在响应头带 `x-lumen-truncated: 1` 说明「还有更多」；没被截断时
  不带这个头——客户端只看头在不在，不用解析正文。上限常量在存储层
  （`PLUGIN_LOG_EXPORT_MAX`），端点的 `EXPORT_ROW_LIMIT` 直接引用它，不另写一个字面量。
- **不接 `beforeId`**：导出给的是「当前筛选下最新的一批」快照，不是可续传的分片。接了
  游标，用户会以为下一个文件能接着上一个导，而页面的「加载更早」是另一套游标——两条
  语义打架，迟早在档案里留个洞。传了也不报错（把列表页地址栏里的 `beforeId` 一起带
  过来是常见路径，不该因此拿不到文件），服务端直接忽略。
- **没有 `levels` / `plugins` tally**：那两块是「视图」，回答「这个窗口里谁在刷错」；
  导出的是「数据」，一张 tally 表混进 CSV 只会多出几行不属于日志的东西。
- 文件名用 UTC 日期（`lumen-plugin-logs-2026-11-30.csv`），与 `GET /api/audit/export`
  的 `lumen-audit-<date>.<ext>` 是同一套写法。
- **`meta=1`：只加一个摘要头，不加第二个文件**（缺省关）。CSV 里塞注释行会破坏
  Excel 的表头假设（第一行必须是列名），所以「这份文件是什么」不能写在正文里；
  但一个 URL 突然下两个文件也不行——浏览器和 `curl -O` 会拦掉第二个，用户手里只剩
  一个没有旁挂的 CSV。于是 HTTP 侧只暴露两样东西：

  | 请求 | 响应 |
  | --- | --- |
  | `GET …/logs/export?meta=1`（CSV） | 正文**逐字节不变**，多一个 `x-lumen-meta-sha256: <hex>` |
  | `GET …/logs/export?meta=1&format=json` | 400「meta 只对 csv 生效（json 自带 filters）」 |
  | `GET …/logs/export?meta=yes` | 400「meta 只能是 1 或 true（缺省关）」 |

  `x-lumen-meta-sha256` 是「这份 CSV 的口径 JSON」的 sha256（小写 hex，64 字符），
  而那份口径 JSON 就是 `format=json` 的正文去掉 `items`：

  ```json
  { "count": 2, "exportedAt": "2026-11-30T08:01:02.123Z",
    "filters": { "level": "warn", "plugin": ["logdemo"], "search": null,
                 "session": null, "since": null, "until": null },
    "hasMore": false }
  ```

  序列化口径（客户端复算时必须照这个来）：**紧凑 JSON**（无空格换行）、**键按字典序**
  排（`count` → `exportedAt` → `filters` → `hasMore`；`filters` 里是 `level` →
  `plugin` → `search` → `session` → `since` → `until`）、**非 ASCII 原样 UTF-8**（不转
  `\uXXXX`）。
  Python 里就是 `json.dumps(obj, separators=(",", ":"), sort_keys=True,
  ensure_ascii=False)`。

  注意一个真实的边界：这枚摘要里含 `exportedAt`，而 CSV 正文里没有它（`content-
  disposition` 的文件名只到**日**），所以单凭一次 CSV 请求**复算不出来**——它的用处
  是「同刻另要了一次 JSON 导出的客户端」和「自己存了 `exportedAt` 的工具」能核对
  口径。真要留档对账请用 CLI 的 `--meta`：它把 `exportedAt`、`filters`、`count`、
  `hasMore` 和 `file.sha256` 一起落进文件，事后不依赖服务端。

#### CLI

`lumen plugin logs-export` 是上面这个端点的对等物。它挂在 `plugin` 下面、和
`logs <id>` **平级**（不是它的子命令）：语义是「按当前筛选导出一份跨插件的留档」，
塞进某个插件下面会让人以为只导那一个。筛选走同一个 `AggregateLogFilter`、同一条 SQL，
所以终端导出的行与页面点导出拿到的行是同一批。

```bash
lumen plugin logs-export                                  # csv → stdout
lumen plugin logs-export --format json | jq .count        # 直接喂管道
lumen plugin logs-export --out logs.csv --session 01j9z…ab --level warn --limit 2000
lumen plugin logs-export --out logs.csv --meta            # 顺手写 logs.meta.json
lumen plugin logs-export --all --out logs.csv            # 整个历史：logs-part01.csv、-part02.csv …
lumen plugin logs-export --all --until 2026-11-30T00:00:00.000Z --out logs.csv   # 从这一段往前导
```

| 参数 | 缺省 | 说明 |
| --- | --- | --- |
| `--format <csv\|json>` | `csv` | 两种格式的正文与 HTTP 端点**逐字一致**（见上一节）；其它值退出码 2 |
| `--out <path>` | `-` | `-` 表示 stdout；其它值是文件路径，写成功后向 stderr 打一行人话 |
| `--meta [<path>]` | 关 | 顺手落一份旁挂元数据（**只对 csv**）。三种形态见下；配 `--format json` 或 `--out -`（不带值）退出码 2 |
| `--session <id>` | 无 | 只导出这个会话写的日志（空白等于不筛；超过 64 字符退出码 2；**会话不存在不报错**，只是 0 行）。配 `--all` 时**每一窗**都带着它，不是只筛第一窗 |
| `--level <all\|debug\|info\|warn\|error>` | `all` | 阈值语义，`all` 等于不筛；大小写不敏感，其它值退出码 2 |
| `--since <RFC3339>` / `--until <RFC3339>` | 无 | 严格 RFC3339，归一成定长 UTC 毫秒串再比较；`since > until` 退出码 2 |
| `--plugin <a,b>` | 无 | `--plugin a,b` 与 `--plugin a --plugin b` 都行（可混用）；去重保序，最多 64 个，超了截断并在 stderr 提示 |
| `--search <text>` | 无 | 大小写不敏感、`%`/`_` 按字面匹配；超过 200 字符截断并在 stderr 提示 |
| `--limit <n>` | `5000` | 夹到 1..=5000（越界按边界，不报错）；截断判定与 HTTP 一样是 `hasMore`；配 `--all` 时是「**每份**最多多少行」 |
| `--all`（别名 `--full`） | 关 | 一次导出**当前筛选下的全部历史**（按 `until` 一窗一窗往前推，一窗一份文件），而不是只导最新一批。见下节 |
| `--max-pages <n>` | `40` | 只配 `--all`：最多写几份（`40 × 5000 = 20 万` 行，与 `--max-rows` 的缺省值互为兜底）；`< 1` 退出码 2，不配 `--all` 也给退出码 2 |
| `--max-rows <n>` | `200000` | 只配 `--all`：累计导到多少行就停；`0` 表示不限；负数或不配 `--all` 退出码 2 |
| `--data-dir <dir>` | 系统用户数据目录 | 同其它 `lumen` 子命令 |

**`--meta` 的三种形态**（旁挂文件名统一是「导出文件主干名 + `.meta.json`」，
`logs.csv` → `logs.meta.json`）：

| 写法 | 落在哪 |
| --- | --- |
| `--meta`（不带值） | `<out 去掉扩展名>.meta.json`，即导出文件旁边 |
| `--meta <path>` | 就是 `<path>`；指向一个**已存在的目录**时，用 `<out 主干名>.meta.json` 落进该目录 |
| `--out - --meta` | **退出码 2**：stdout 旁边没有「旁边」。要给路径就写 `--out - --meta <path>`——正文照样进管道，meta 落文件（`--meta` 指向目录时叫 `lumen-plugin-logs.meta.json`：`-` 当主干名不好看） |

内容（美化过的 JSON，末尾一个换行；`file.sha256` 是**导出文件字节**的 sha256）：

```json
{
  "kind": "lumen.plugin-logs.export",
  "version": 1,
  "exportedAt": "2026-11-30T08:01:02.123Z",
  "format": "csv",
  "filters": { "level": "warn", "since": null, "until": null,
               "plugin": ["logdemo"], "search": null, "session": null,
               "limit": 5000 },
  "count": 2,
  "hasMore": false,
  "file": { "name": "logs.csv", "bytes": 137,
            "sha256": "9fe17fea03b21326cf9dff99df8721e3b2ad161cb99ee37577f5fd03d77753a7" }
}
```

- `count` 是**数据行**数，**不含表头**：`count=2` 的 CSV 有 3 条 CRLF 记录（表头 +
  两条数据）。对账时别用「数 `\n`」——`message` 里原样保留的换行也含 `\n` 与前后的
  `\r\n`（引号内），只有记录分隔符的 CRLF 才是行边界。
- `filters.limit` 是**夹取之后**实际生效的上限（`--limit 999999` 记 5000），不是命令
  行原样那个数；`filters` 其余六键与 JSON 导出 / HTTP 端点逐字同义（都是归一后的值）。
- `file.name` 是导出文件名（`logs.csv`）；`--out - --meta <path>` 时正文进管道、没有
  文件名，这里就记 `"-"`（与 `--out` 的写法一致），`file.sha256` 仍然算的是**那次
  stdout 写出的字节**，所以事后用管道另存的文件能对上。
- 写入**顺序**：先写导出文件 → 回读它算 sha256 → 再写 meta。反过来会得到一份摘要
  和文件对不上的 meta，而这份 meta 的全部意义就是「事后能对上」。
- **失败语义**：导出文件写成功、meta 写失败（目录不存在、没权限、`--meta <path>` 指
  向一个不可写的路径）时退出码 `1`，stderr 明说
  `导出文件已写成功（…），meta 写入失败：…（导出文件保留，没删）`——用户要的是那份
  CSV，不替人做删除。
- 覆盖策略：同路径再跑一次就是**直接覆盖**（和 `--out` 覆盖导出文件一致，不做 `.1`
  轮转）；连续两次导出到同一个 `logs.csv` 时，`logs.meta.json` 也是最后一次的那份，
  两者始终成对。

退出码：

- `0` 成功——含「被截断但文件已写全」：截断时 stderr 多一行
  `… 还有更多日志（已导出前 N 行；收窄 since/until 或降低 limit 继续）`，
  **stdout 的字节不受影响**，退出码仍是 0（`hasMore` 已经写在 JSON 里，脚本按字段分支）。
- `2` 参数错误：`--format` 不认识、`--level` 不认识、`--since`/`--until` 不是 RFC3339、
  `since > until`、`--meta` 配 `--format json`（JSON 正文自带 filters，不需要旁挂）、
  `--out -` 与不带值的 `--meta`（没地方写）、`--all` 真的分出多份时的 `--out -`
  （多份 CSV 拼到管道里会重复表头，见下节）、`--all` 配显式 `--meta <path>`
  （多份没法共用一个路径）、`--max-pages`/`--max-rows` 不配 `--all`。和 clap 自身的
  解析失败同一个码，脚本可以统一「改参数再来」。
- `1` 运行错误：打开库失败、查询失败、`--out` 写不进去（目录不存在、没权限）、
  **导出文件写成功但 meta 写失败**（此时导出文件保留，不替用户删）。

`--out -` 的字节约定：stdout 就是正文本身，**末尾不补换行**。CSV 的最后一条记录以
单个 `CRLF` 收尾（RFC4180 的记录分隔符），JSON 以 `}` 收尾；提示信息一律走 stderr，
所以 `lumen plugin logs-export --format json | python3 -c 'import json,sys;json.load(sys.stdin)'`
不需要任何过滤。数据目录里没有库时不是错误：照样输出「BOM + 表头」（CSV）或
`count: 0` 的 JSON，且**不会**顺手建库。

**`--all`：一次导出完整历史**（一窗一份文件）

不开 `--all` 时导出的是「最新的一批」（≤ `--limit` 行）。加 `--all` 就是同一份筛选下的
**全部历史**：一窗一窗往前推，`--out <path>` 时写成 `<主干>-part01.csv`、`-part02.csv` …
（扩展名随 `--format`）。**每份都是完整 CSV**——自带 UTF-8 BOM 与表头，能单独用 Excel
打开；这不是把一个大文件砍成碎片，而是「按时间窗切好的若干份可独立归档的留档」。

```bash
lumen plugin logs-export --all --out /tmp/logs.csv
#   ✓ 已导出 3 行到 /tmp/logs-part01.csv（csv）
#   ✓ 已导出 3 行到 /tmp/logs-part02.csv（csv）
#   ✓ 已导出 1 行到 /tmp/logs-part03.csv（csv）
#   ✓ 全量导出：3 份、7 行 → /tmp/logs-part01.csv … /tmp/logs-part03.csv
#     时间范围：2026-03-01T00:00:01.000Z ~ 2026-03-01T00:00:07.000Z（最早 ~ 最新，UTC）
#     边界去重：--until 是闭区间，上一窗最后一毫秒的行会被再取一遍，已按 (at, id) 去重 2 行
#     已是当前筛选下的全部历史（没有更早的行了）
```

- **推进方式**：第 1 窗用你给的 `--until`，之后每窗用「本窗最后一行的 `at`」。恰好一窗
  装得下时（历史本来就不多），输出就是 `--out` 那一个路径（不叫 `-part01`），行为和不开
  `--all` 完全一样，`--out -` 也照样能用。
- **为什么按 `(at, id)` 去重、而不是只看 `at`**：`--until` 是**闭区间**
  （`FILTER_WHERE` 里是 `at <= until`），而 SQL 的排序键是 `at DESC, id DESC`。同一毫秒
  有多条日志时，第 N 窗只带走 id 较大的那几条；下一窗用 `until = 这一毫秒` 必然把它们
  **再取一遍**——闭区间表达不了「同一毫秒里 id 更小的那些」。反过来「`at` 减 1 毫秒」当
  严格小于也不行：`until` 归一成定长毫秒串，写不进 `.1229` 这种更细的刻度，同一毫秒里
  没被上一窗带走的行会被**永久漏掉**（重了还能去重，漏了补不回来）。所以窗与窗之间按
  `(at, id)` 去重：`at` 与游标不同的行一律是新行，`at` 相同且 id 已导出的行丢掉。重取的
  行**不占这一份的行数额度**（否则 `--limit 3` 会变成每份 2 行），汇总里会报「已按
  (at, id) 去重 N 行」，那是边界重取，不是重复导出。
- **为什么多份时禁用 stdout**：多份 CSV 依次写进同一个管道，会得到「表头 → 数据 → 又一次
  表头 → 数据」，那不是一份 CSV（Excel 会把第二段表头当成一行数据），JSON 更没法拼。所以
  `--all` 真的分出多份时 `--out -` 是**参数错误 2**（在写出任何字节之前就报，管道不会被
  污染）。
- **`--meta` 与 `--all`**：每份 CSV 各配一份 `<同名>.meta.json`（`count`/`file.name`/
  `sha256` 都是那一份自己的），所以只能用**不带值**的 `--meta`；`--all` 配显式
  `--meta <path>` 是参数错误 2（多份没法共用一个路径）。
- **两个安全阀**：`--max-pages`（缺省 40 份）与 `--max-rows`（缺省 200000 行，`0` = 不限）
  在「筛选写错、历史几十万行」时把这次导出刹住，退出码仍是 `0`（文件都写全了），并在
  stderr 打一份汇总：总行数、份数、最早/最新时间，以及**下一段该用哪个 `--until` 接着导**
  （`--until` 是闭区间，所以给的是本段最后一行 `at` 的**前一毫秒**；某一毫秒正好被窗口
  切开时给的是那一毫秒本身——宁可重也不能漏，重的那几行按 `(at, id)` 去重）：

  ```
  ! 达到 --max-rows（2），仍可能有更早的日志；下一段请用 --until 2026-03-01T00:00:04.999Z 接着导
  ```

  拿那个时间当 `--until` 再跑一次 `--all`，导出的就是更早的一段；把每一段的
  `--until` 串起来，就是一次完整的、可断点续导的历史导出。`--limit` 决定每份多少行，
  `--max-pages` 决定最多几份——要「一次导完」就把两个都往大里调（`--max-pages` 调到
  够大、`--max-rows 0`）。
- **同一毫秒太挤的极端情形**：某一毫秒的行把一窗装满时，这一窗会全是「已导出」的重复行
  （闭区间 `until` 推不动）。实现上会多要几行把重复的额度让出来，所以普通情形照样往前
  走；真撞上「一毫秒超过存储层单次取数上限（5001）行」时，命令会停下并说明「同一毫秒内
  超过 --limit 条日志（at=…），无法用时间窗继续切分，请提高 `--limit`」，退出码仍是 `0`
  （已写的份都留着）。这是数据形状的问题：那一毫秒需要更大的窗口，或者按 `--format json`
  导出后自己按 id 切。

`blocked` 的插件仍然在 `GET /api/plugins` 里（`status: "blocked"`、`lastError` 是「需要授权：…」），但 `GET /api/plugins/{id}/pages` 与页面 HTML 返回 409 `conflict`（插件在，只是没授权），工具、指令、钩子都不注册。风险能力目前只有 `http`；`kv`/`log`/`time` 默认授予。等价 CLI 是 `lumen plugin grants|grant|revoke`，设计见 [`docs/features/plugin-capability-grants.md`](features/plugin-capability-grants.md)。

`PluginInfo.hooks` 列出清单里声明的钩子名（`tool.before` / `tool.after` / `turn.before` / `turn.after`）；`PluginInfo.hookDetails` 是同一批钩子的声明面 `[{name,title,kind,description,reads,writes,enforced}]`：`kind` 按钩子点推导（只有 `tool.before` 是 `gate`），`reads`/`writes` 取自清单、未声明时是 `[]`，`enforced` 为 `true` 表示声明了 `reads` 或 `writes`、宿主会按声明裁剪载荷 / 写回。两个字段都没有声明时是 `[]`（不是 `null`），老服务端可能只给 `hooks`。字段语义、每个钩子点的真实 payload 与「声明即边界」见 [`docs/features/plugin-hook-contract.md`](features/plugin-hook-contract.md)。

`PluginInfo.warnings` 是加载期的「声明与实际不符」清单（`string[]`）：钩子 `kind` 与钩子点的真实能力不符、`reads`/`writes` 里出现白名单外的字段、清单声明了 `[[pages]]` 但 entry 文件不在、`min_lumen` 比较不了（空串 / 非法 semver，宿主按放行处理）、目录里有未声明的 `.wasm` / `.html`。这些**不是**错误：插件照样 `loaded`、工具照样注册（失败走 `status: "error"` + `lastError`）；每次 scan / reload 都从清单与目录重算，不落库也不缓存；空数组**不序列化**，所以没有告警的插件不带这个键（老客户端读到的 JSON 形状不变）。文案逐条给人读，界面上「加载警告」区块直接列出来。

#### 清单里的 `[[commands]]`

`plugin.toml` 多声明一段，`/hello 世界` 就变成「直接跑工具」的快捷方式：

```toml
[[tools]]
name = "hello_greet"
description = "向指定名字打招呼"

[[commands]]
name = "hello"            # 用户打 `/hello 世界`；`^[a-z][a-z0-9_-]{0,31}$`
description = "打个招呼"   # 可选；composer 下拉里跟在名字后面
tool = "hello_greet"      # 必须是同一个清单里已声明的工具
```

要按位置收参数就再加一行 `args = ["env", "replicas"]`（顺序即位置，每项匹配 `^[a-z][a-z0-9_]{0,23}$`，最多 8 个、不能重复）：

一个插件最多 16 条指令，指令名在插件内唯一、并且**全局唯一**：两个插件注册同名指令时按插件 id 字典序先到先得，后者被跳过并记一条 warn（不报错、不影响加载）。

没声明 `args` 时，命中后宿主把参数原样交给工具：`{"text": "<`/hello` 之后的原文>", "args": ["世界"]}`——`args` 按空白切分，`text` 保留内部空白，怎么解释由插件决定。声明了 `args` 的指令改按位置映射：`/deploy staging 2` → `{"env":"staging","replicas":"2","args":["staging","2"],"raw":"staging 2"}`（一律字符串、`raw` 是去首尾空白的原文）；参数少于声明数时**不调用工具**，助手消息直接回 `用法：/deploy <env> <replicas>` 且 `status=error`，多给的词仍进 `args` 不报错。这一轮的事件与普通回合一致（`turn_started` → `message_created` → 文本 → `message_updated` → `usage` → `context_updated` → `turn_finished`），区别只有三处：`usage` 的 tokens 全 0、`providerId`/`modelId` 记成 `plugin-command`、跳过记忆抽取与自动折叠（没有模型输入可抽），`turn.after` 钩子照发。没命中的 `/foo 你好` 不算错误，整句原样进模型。

CLI 等价：`lumen plugin commands [--json]`——与 `GET /api/commands` 同一份结果（只读目录扫描，不建库、不启动服务）。

清单的 `[dependencies]` 声明「我需要哪些插件」：键是插件 id，值是 `*` / `>=1.2.3` / `=1.2.3` 三种约束之一（最多 16 条，不能依赖自己）。加载期依赖不满足的插件 `status="error"`、`lastError` 写「缺少依赖 `x >=1.2.3`（当前未安装）」，但仍出现在列表里；安装时依赖不满足会回滚刚落的目录。仓库索引条目的 `dependencies` 与清单一致，市场响应里另给 `missingDependencies`。

CLI 等价：`lumen plugin page list <id>` / `lumen plugin page export <id> <name> --out <file>`；钩子是 `lumen plugin hooks list <id>` 与 `lumen plugin hooks try <id> <point> [--payload <json> | --from-session <id> [--tool <name>] | --from-audit <id>]`（三种取样互斥，都不给走默认载荷）。
体检等价：`lumen plugin validate <dir> [--json]`——与 `POST /api/plugins/validate` 同一套规则，有 `error` 级问题时退出码 1。

远程仓库的 `repo` 写法与本地目录等价（`https://example.com/plugins` 会读 `<repo>/index.json`）；
索引、`plugin.toml`、wasm 与页面逐一下载，wasm 落盘前用索引里的 `sha256` 校验，临时目录装完即删。
出网走同一套客户端，所以「设置 → 网络与代理」里的代理对它生效。CLI 等价：`lumen plugin install <id> --repo <dir|https://…>`。

**仓库索引格式（`lumen-index/1`）**

```json
{
  "schema": 1,
  "format": "lumen-index/1",
  "name": "plugins",
  "generatedAt": "2026-11-29T11:02:41.518Z",
  "keyId": "9825d929f6d65bd6",
  "signature": "kO3n…（base64，64 字节 ed25519 签名）",
  "plugins": [
    {"id": "hello", "name": "Hello 插件", "version": "0.1.0", "permissions": ["kv", "log"],
     "tools": ["hello_greet"], "dependencies": {"kit": ">=0.1.0"},
     "sha256": "ff43881f10f2…", "path": "hello"}
  ]
}
```

`format` 缺省按 `lumen-index/1` 处理（老索引不带这个字段）。`keyId` 是签名公钥 hex 的前 16 位，用于密钥轮换时辨识；`signature` 是 ed25519 签名，base64 后 88 字符。

**签名对象的规范化字节**：把 `signature` 置为空串 `""`（其余字段含 `keyId` 原样保留），按 `RegistryIndex` 的 `#[derive(Serialize)]` 声明顺序——`schema → format → name → generatedAt → keyId → signature → plugins`——用 `serde_json::to_vec` 序列化成紧凑 JSON（无空格、无换行、不排序键）。字段顺序即协议的一部分：换语言实现时不能依赖 map 的迭代顺序，要按这份序列手写。写盘时的缩进/换行不参与签名，验签方会重新序列化出同一份字节再比对。

`lumen plugin index <dir> --sign <key-file>` 生成签名并写 `keyId`；`lumen plugin keygen [--out <dir>]` 生成 `signing.key`（32 字节私钥 hex，权限 600）/`signing.pub`（32 字节公钥 hex）；`lumen plugin verify <index.json> [--pub <key-file>]` 先验钥匙再验内容（逐条 `sha256`），失败退出码 1。

| 字段 | 类型 | 必填 | 默认 | 说明 |
| --- | --- | --- | --- | --- |
| `path` | string | 是 | — | `InstallBody`；服务端绝对路径或相对插件目录的路径，必须存在 |
| `upgrade` | boolean | 否 | `false` | `MarketInstallBody`；为 `true` 才允许用仓库里的更高版本覆盖本机已装版本，更高→更低一律 400 |
| `enabled` | boolean | 是 | — | `EnabledBody`；false 是有效值 |

示例按端点表顺序，安装例展示插件工具的嵌套 `source`。

**插件列表**

```json
[]
```

**插件详情**

```json
{
  "id": "hello",
  "status": "loaded"
}
```

**扫描插件**

```json
[]
```

**安装插件**

```json
{
  "id": "hello",
  "name": "Hello 插件",
  "version": "0.1.0",
  "enabled": true,
  "kind": "wasm",
  "tools": [
    {
      "name": "hello_greet",
      "description": "向指定名字打招呼",
      "parameters": {
        "properties": {
          "name": {
            "description": "名字",
            "type": "string"
          }
        },
        "required": [
          "name"
        ],
        "type": "object"
      },
      "readOnly": true,
      "dangerous": false,
      "source": {
        "type": "plugin",
        "pluginId": "hello",
        "pluginName": "Hello 插件"
      }
    }
  ],
  "status": "loaded"
}
```

**停用插件**

```json
{
  "id": "hello",
  "enabled": false,
  "status": "disabled"
}
```

**卸载插件**

```json
{
  "deleted": "hello",
  "ok": true
}
```

**重载插件**

```json
[]
```


### 插件运行时台账

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/plugins/stats` | 每个插件的调用 / 失败 / 钩子 / 拒绝 / 超时次数与最近一次错误（宿主机内存，重启清零；没跑过的插件不出现） |
| GET | `/api/plugins/{id}/stats` | 单个插件的台账；没有记录 → 404 |
| POST | `/api/plugins/{id}/stats/reset` | 清零一个插件（幂等，不动插件自己写的日志） |
| GET | `/api/plugins/stats/history?days=14&plugin=hello` | 按天台账：最近 `days` 天（夹在 1..90，默认 14），按 `day` 升序 / 同天按插件升序；`plugin` 省略或空白表示全部 |
| GET | `/api/plugins/{id}/stats/history?days=14` | 单个插件的按天台账，形状同上 |

字段：`id / calls / failures / hookRuns / hookDenials / timeouts / avgMs / maxMs / lastError / lastErrorAt / lastCallAt`。

历史接口返回 `{days, rows:[{pluginId, day, calls, failures, hookRuns, hookDenials, timeouts, avgMs, maxMs, lastError, updatedAt}]}`：
`day` 是 UTC 日期 `YYYY-MM-DD`；`avgMs` 的分母是 `calls + hookRuns`（两位小数）；`days` 回的是**夹取之后**
实际生效的窗口（传 0 → 1，传 999 → 90），不会因为越界报错。

**存储**：历史读的是迁移 v11 建的 `plugin_stats_daily` 表，主键 `(plugin_id, day)`，列
`calls / failures / hook_runs / hook_denials / timeouts / total_micros / max_micros / last_error / updated_at`
（外加上面没有的 `total_micros`，用来重算平均）。宿主每 60 秒把内存台账的**增量**写进来，所以：

- 同一天多次写入是**累加**（`ON CONFLICT … DO UPDATE` 把各计数相加），不是覆盖；
- `max_micros` 取当天最大（`MAX(旧, 新)`），不会被后来的快调用拉低；
- `last_error` 取当天最近一次非空错误（`COALESCE(excluded.last_error, last_error)`）；
- 保留 90 天，宿主每 24 小时修剪一次更早的行；`LUMEN_STATS_FLUSH_SECS=0` 关闭落库（`2` 之类可缩短周期，方便演示/测试）。

清了内存台账（`/stats/reset`）不会删历史行：两者是「当前进程」与「按天趋势」两件事。

### 插件页面动作的待确认

`[[pages]].confirm` 里的非只读动作首发只发令牌（202），需要宿主界面确认；下面两条让宿主能看见并撤回：

令牌与「已裁决」都落在 SQLite 的 `page_action_tokens` 表里（schema v15，UTC RFC3339 时间串）：
**令牌落库，进程重启后仍在 120 秒窗口内有效**，「这个号发过没有 / 裁没裁决」重启后也照样分得清
（400 vs 410 不靠内存标记）。存储层只存 `created_at` / `expires_at` / `resolved_at`，TTL 仍在 API 层算。

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/plugins/page-actions/pending` | `{ ttlMs, max, items[] }`，按发起时间升序；**只列还能裁决的**（已过期、已裁决的行不出现），`remainingMs` 因此不会是 0 |
| POST | `/api/plugins/page-actions/{id}/cancel` | 撤回：作废令牌（`resolved_at` + `resolution="deny"`）并写一条 `deny` 审计（`meta.source = "page"`）；不存在/已裁决 404 `{error:"确认号不存在或已处理",code:"not_found"}`，过期 410 `{error:"确认号已过期",code:"gone"}` |

### Tools

| 方法和路径 | 用途 | 请求 / 查询 | 成功 | 业务错误 |
| --- | --- | --- | --- | --- |
| `GET /api/tools` | 列出进程工具 registry | — | `ToolSpec[]` | — |
| `POST /api/tools/{name}/call` | 直接调用工具 | `ToolCallBody` | `{content,isError,display}` | 404 `not_found`：工具名不存在；404 仍会出现在传了不存在的 `sessionId` 时；500 `tool_error`。工具以输出报告错误时仍是 200、`isError:true` |
| `GET /api/sessions/{id}/tool-calls` | 按开始时间倒序查执行日志 | `limit` | `ToolLog[]` | 不查会话存在性 |

| 字段 | 类型 | 必填 | 默认 | 说明 |
| --- | --- | --- | --- | --- |
| `sessionId` | string | 否 | 空串 | `ToolCallBody`；省略时按临时调用执行（工作区为全局根）。需要会话上下文的工具（memory/todo/context_*）会返回 `isError:true` 并说明原因 |
| `arguments` | JSON 值 | 否 | `{}` | `ToolCallBody`；工具参数依其 schema，不是序列化后的字符串 |
| `limit` | integer | 否 | 100 | 日志查询，最多 200 |

直接调用走工具 registry，不走会话回合的审批或日志编排。示例按端点表顺序。

**内置工具列表**

```json
[
  {
    "name": "fs_read",
    "description": "读取工作区内文本文件，返回带行号的内容。大文件请用 offset/limit 分段读取。",
    "parameters": {
      "additionalProperties": true,
      "properties": {
        "limit": {
          "description": "最多读取行数，默认 300",
          "type": "integer"
        },
        "offset": {
          "description": "起始行号（1 开始），默认 1",
          "type": "integer"
        },
        "path": {
          "description": "相对工作区的路径，例如 src/main.rs",
          "type": "string"
        }
      },
      "required": [
        "path"
      ],
      "type": "object"
    },
    "readOnly": true,
    "dangerous": false,
    "source": {
      "type": "builtin"
    }
  }
]
```

**直接调用**

```json
{
  "content": "当前时间：2026-11-27 22:11:32（星期五，UTC+08:00）\n时区：Asia/Shanghai\nUnix 时间戳：1795788692\nISO：2026-11-27T14:11:32.229Z",
  "display": {
    "iso": "2026-11-27T14:11:32.229Z",
    "local": "2026-11-27 22:11:32",
    "offset": "+08:00",
    "timezone": "Asia/Shanghai",
    "unix": 1795788692,
    "weekday": "星期五"
  },
  "isError": false
}
```

**回合工具日志**

```json
[
  {
    "args": {
      "content": "我喜欢书",
      "importance": 0.7,
      "kind": "fact"
    },
    "callId": "call_mock_memory",
    "durationMs": 1,
    "finishedAt": "2026-11-27T14:11:32.362Z",
    "id": "bf27409e694840d3ba498bb46e701e8d",
    "isError": false,
    "name": "memory_save",
    "result": "已保存记忆 id=63cb7ccbedd748e8a4ad46508b9589ff（scope=session，kind=fact，重要度 0.70）\n内容：我喜欢书",
    "startedAt": "2026-11-27T14:11:32.361Z",
    "status": "ok"
  }
]
```


**决策工具：`decision_ask`**

`GET /api/tools` 里能看到它，`parameters` 是 `{state, questions}`：

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `state` | object / string | 要做判断的状态快照；字符串会被包成 `{"note": …}` |
| `questions` | object | 键是问题 id，值是 `{type, instructions, criteria?}`；`type` 取 `noul`（是非）/ `choice`（单选）/ `score`（1–5 打分）/ `text`（自由文本），后两者必须带 `criteria` 数组（≥2 项） |

题数上限 40、id 不能重复、整体请求体 ≤96 KB。工具走 `settings.capabilities.decision` 绑定的提供商（必须是 `jev` 类别），返回上游 `data` 原文；未绑定时报 `config` 错误并提示去设置里绑。它只读、无副作用，可在 `approvalMode: read_only` 下直接调用。

### Settings

| 方法和路径 | 用途 | 请求 / 查询 | 成功 | 业务错误 |
| --- | --- | --- | --- | --- |
| `GET /api/settings` | 读取应用设置 | — | `AppSettings` | — |
| `PATCH /api/settings` | 深合并应用设置 | JSON 对象，字段均可省略 | `AppSettings` | 400 `bad_request`：非对象、字段类型错误 |

以下是初始化默认值；PATCH 中省略键保留当前值，`null` 仅用于可空字段。`workspaceRoot` 会调用路径解析函数，但没有边界校验或运行时重绑定，见已知问题。

| 字段 | 类型 | 必填 | 初始默认 | 说明 |
| --- | --- | --- | --- | --- |
| `defaultProviderId` / `defaultModelId` / `defaultPersonaId` | string / null | 否 | null | 数据初始化可写内置默认 ID |
| `autoCompactThreshold` | number | 否 | 0.72 | 折叠触发比例 |
| `compactKeepRecent` | 无符号整数 | 否 | 12 | 保留消息数 |
| `memoryEnabled` / `memoryAutoExtract` | boolean | 否 | true | 记忆与自动提取 |
| `memoryExtractEvery` | integer | 否 | 4 | 攒够几个用户回合才抽取一次记忆（1–20） |
| `memoryMinImportance` | number | 否 | 0.45 | 低于此重要度的抽取结果直接丢弃 |
| `capabilities` | object | 否 | 全空 | 能力模型绑定：`{decision,music,video,image,audio,embedding,rerank}`，每项 `{providerId,modelId}` 或 `null`；`PATCH` 时逐键深合并，传 `null` 即解绑 |
| `plugins` | object | 否 | `{trustedKeys:[],retiredKeys:[],marketRepos:[]}` | 插件仓库信任策略与收藏：`{trustedKeys:[hex,…],retiredKeys:[hex,…],marketRepos:[url,…]}`。`trustedKeys`/`retiredKeys` 一行一个 32 字节 ed25519 公钥 hex（`0x` 前缀与大小写都接受，落库前归一化去重，active 优先、同时出现在两栏的钥匙只留在 active）。**`trustedKeys` 空数组 = 不强制签名**（向后兼容），此时 `retiredKeys` 只用于给旧包打标；`trustedKeys` 非空时未签名的仓库与 keyId 不在两栏里的仓库一律拒装。任一元素不是 64 位 hex → 400 `bad_request`。`marketRepos` 是收藏的插件源，落库前会去空白、去重、保序、截到最多 12 条，并且只保留 `http(s)://…` 或 `/` 开头的绝对路径，其余静默丢弃 |
| `plugins.autoUpgrade` | object | 否 | `{enabled:false,channel:"patch",trustRequired:true,checkEveryHours:0}` | 自动升级策略：`{enabled,channel,trustRequired,checkEveryHours}`。`checkEveryHours` 是**定期检查**的间隔（小时）：`0` = 不自动检查，`1..=168` = 每 N 小时给收藏源各算一次建议；超出范围或不是整数 → 400 `bad_request`「检查间隔只支持 0–168 小时（0 表示不自动检查），收到：…」；它只调度「算计划」，结果进 `GET /api/plugins/market/upgrade-plan/last`，一个字节都不装。**关着时不序列化这个键**（缺省 = 关闭，所以 0.57 的默认对象形状不变）；`PATCH` 显式传 `0` 依旧合法，等于关掉。`channel` 只收 `patch` / `minor`（`patch` 只升补丁号、`minor` 也升次版本，major 一律不升），其它值 → 400 `bad_request`「自动升级通道只支持 patch / minor，收到：…」（反序列化时非法值回落 `patch`，老配置文件不会读不出来）；`enabled=false` 只是关掉策略建议，`channel`/`trustRequired` 照旧保留；策略本身不装任何东西，落盘只发生在 `POST /api/plugins/market/upgrade-plan/apply` |
| `network` | object | 否 | 跟随环境变量 | 出网代理：`{proxy,noProxy,connectTimeoutSecs}`。`proxy` 留空跟随环境变量、`direct`/`none` 强制直连、其余必须是 `http(s)://` 或 `socks5(h)://`；地址非法返回 400。保存后立即重建客户端，无需重启 |
| `timeAwareness` / `showReasoning` | boolean | 否 | true | 时间感知与展示推理 |
| `timezone` | string | 否 | `Asia/Shanghai` | 时区 |
| `maxTurnSteps` | 无符号整数 | 否 | 12 | 回合步数设置。**值真的变了**时，服务端会额外往 `capacity_changes` 记一行（字段名、旧值、新值、时刻），供 `/api/session-schedules/insights` 的 `capacity` 回答「调高之后到底有没有用」；值没变的 PATCH 不记账。记账是**旁路**：写失败只打一条 `warn`，设置照常保存成功——缺一条证据不该让人以为设置没生效 |
| `workspaceRoot` | string / null | 否 | null | 工作区根设置 |
| `theme` / `language` | string | 否 | `dark` / `zh-CN` | 外观与语言 |
| `telemetry` | boolean | 否 | false | 遥测设置 |

**读取设置**

```json
{
  "defaultProviderId": "prov_mock",
  "defaultModelId": "lumen-mock",
  "defaultPersonaId": "persona_default",
  "autoCompactThreshold": 0.72,
  "compactKeepRecent": 12,
  "memoryEnabled": true,
  "memoryAutoExtract": false,
  "timeAwareness": true,
  "timezone": "Asia/Shanghai",
  "maxTurnSteps": 12,
  "workspaceRoot": null,
  "theme": "dark",
  "language": "zh-CN",
  "telemetry": false,
  "showReasoning": true
}
```

**更新设置**

```json
{
  "autoCompactThreshold": 0.72,
  "compactKeepRecent": 12,
  "memoryAutoExtract": false
}
```


### Stats 和 search

| 方法和路径 | 用途 | 请求 / 查询 | 成功 | 业务错误 |
| --- | --- | --- | --- | --- |
| `GET /api/sessions/{id}/stats` | 会话统计和上下文用量 | `days` | `SessionStats` | 404 `not_found` |
| `GET /api/stats` | 全局统计，含按模型汇总 | `days` | `StatsReport`（Rust `UsageOverview`） | — |
| `GET /api/search` | 跨会话消息搜索 | `q`、`limit` | `MessageHit[]` | 400 `bad_request`：空 `q` |

| 字段 | 类型 | 必填 | 默认 | 说明 |
| --- | --- | --- | --- | --- |
| `days` | integer | 否 | 7 | 时间序列天数，裁到 [1,365] |
| `q` | string | 是 | — | 搜索词，去空白后非空 |
| `limit` | integer | 否 | 30 | 搜索返回数，上限 200 |

统计的 `cacheHitRate`、`contextUsage` 为比例（与上下文的 `tokens.percent` 不同）。示例按端点表顺序（时间线仅保留最后一日）。

`GET /api/stats` 的顶层字段受 `days` 约束（`days` 参与 SQL 的日期过滤，`timeline` 按日补零）；`lifetime` 是**全生命周期累计**、不受 `days` 影响，用于「总平均缓存命中率」这类长期指标。用量数据来自 `usage_events` 表：每个 LLM 步骤在收到提供商 `usage` 后写一行，因此 `requests` 是"步骤数"而不是"会话数"。

**会话统计**

```json
{
  "sessionId": "s_6d66df52710245b18fb1dbdcb5153c0c",
  "requests": 2,
  "promptTokens": 7730,
  "cachedTokens": 0,
  "cacheWriteTokens": 0,
  "completionTokens": 590,
  "reasoningTokens": 47,
  "costUsd": 0.0,
  "cacheHitRate": 0.0,
  "avgTtftMs": 0.0,
  "avgTokensPerSec": 0.0,
  "contextTokens": 324,
  "contextWindow": 128,
  "contextUsage": 2.53125,
  "timeline": [
    {
      "date": "2026-11-27",
      "promptTokens": 7730,
      "cachedTokens": 0,
      "completionTokens": 590,
      "costUsd": 0.0,
      "requests": 2
    }
  ]
}
```

**全局统计**

```json
{
  "requests": 2,
  "promptTokens": 7730,
  "cachedTokens": 0,
  "cacheWriteTokens": 0,
  "completionTokens": 590,
  "costUsd": 0.0,
  "cacheHitRate": 0.0,
  "avgTokensPerSec": 0.0,
  "timeline": [
    {
      "date": "2026-11-27",
      "promptTokens": 7730,
      "cachedTokens": 0,
      "completionTokens": 590,
      "costUsd": 0.0,
      "requests": 2
    }
  ],
  "lifetime": {
    "requests": 2,
    "promptTokens": 7730,
    "cachedTokens": 0,
    "cacheWriteTokens": 0,
    "completionTokens": 590,
    "costUsd": 0.0,
    "cacheHitRate": 0.0,
    "avgTokensPerSec": 0.0
  },
  "byModel": [
    {
      "providerId": "prov_d82e73e6ed314a7094caa4202659394b",
      "modelId": "mock-docs",
      "requests": 2,
      "promptTokens": 7730,
      "cachedTokens": 0,
      "completionTokens": 590,
      "costUsd": 0.0
    }
  ]
}
```

**全局搜索**

```json
[
  {
    "messageId": "7c130d2d195748b8a82c8f04c5a64d03",
    "sessionId": "s_6d66df52710245b18fb1dbdcb5153c0c",
    "sessionTitle": "Docs message",
    "seq": 2,
    "role": "assistant",
    "snippet": "这是 Mock 提供商的演示回合。用户问的是「Docs message」，我先说明当前运行状态，再给出可以继续做什么。 收到：「Docs message」。  当前这条回复由 **Mock Provider** 生…",
    "createdAt": "2026-11-27T14:11:30.269Z"
  }
]
```


### Files

| 方法和路径 | 用途 | 请求 / 查询 | 成功 | 业务错误 |
| --- | --- | --- | --- | --- |
| `POST /api/files` | 单文件上传 | `multipart/form-data` | `UploadedFile` | 400 `bad_request`：无文件字段、空内容、解析失败或超限；500 `io_error` |
| `GET /api/files/{id}` | 读取/下载文件字节 | `download` | 200 字节流、按扩展名推导 MIME | 400 `bad_request`：非法 ID；404 `not_found`；500 `io_error` |

| 字段 | 类型 | 必填 | 默认 | 说明 |
| --- | --- | --- | --- | --- |
| `file`（推荐字段名） | multipart part | 是 | — | 读取第一段，与字段名无关；缺文件名时 `upload.bin`；上传 MIME 取声明值或猜测 |
| `download` | boolean | 否 | false | GET 查询；true 为 attachment，否则 inline；两者都用文件 ID 作文件名 |

浏览器用 `FormData.append('file', file)`，让浏览器生成含 boundary 的 `Content-Type`。单文件上限 64 MiB：`/files` 路由用 `DefaultBodyLimit::max(64 MiB + 1 MiB)` 解开 Axum 默认的 2 MiB 请求体限制（multipart 边界开销留了 1 MiB 余量），超限返回 400 `bad_request`。下载有 `Cache-Control: public, max-age=31536000, immutable`。下载响应不是 JSON。

**上传响应**

```json
{
  "id": "f_8fceae1dd4d44260b8fc86b982766523.txt",
  "mime": "text/plain",
  "name": "upload.txt",
  "size": 8,
  "url": "/api/files/f_8fceae1dd4d44260b8fc86b982766523.txt"
}
```

**下载响应**

```http
HTTP/1.1 200 OK
content-type: text/plain
content-disposition: attachment; filename="f_8fceae1dd4d44260b8fc86b982766523.txt"
cache-control: public, max-age=31536000, immutable

fixture
```


### Approvals

| 方法和路径 | 用途 | 请求 / 查询 | 成功 | 业务错误 |
| --- | --- | --- | --- | --- |
| `GET /api/approvals/inbox?source=tool` | 当前进程中等待决定的工具审批（**唯一读入口**；旧的 `GET /api/approvals` 已在 0.56.0 删除，现在回 404） | — | `{items,counts,source}` | 400 `bad_request`：`source` 非法 |
| `POST /api/approvals/resolve` | 统一裁决（工具审批与插件页面动作） | `{id,decision,scope?}` | `{id,source,decision,state}` | 400 / 404 / 410（过期）；页面动作（`pa_`）带 `scope=always` 也是 400，且**不消费令牌** |
| `POST /api/approvals/resolve-batch` | 批量裁决：逐条复用同一段逻辑，**固定 200**，单条失败进 `results[].code` | `{ids,decision,scope?,note?}` | `{results,summary}` | 400（整批请求不成立：`ids` 空 / >200 条 / `note` 配 allow / 含 `pa_` 的 `scope=always`） |
| `POST /api/approvals/{id}` | 提交审批决定（旧端点，仍可用） | `DecisionBody` | `{ok,resolved,id,decision,note}` | 400 `bad_request`：缺失或未知决定；404 `not_found`：不存在或已处理 |

| 字段 | 类型 | 必填 | 默认 | 说明 |
| --- | --- | --- | --- | --- |
| `decision` | string | 是 | — | `approve`/`allow`；`deny`/`reject`；`always_allow`/`alwaysAllow`/`always`。响应返回规范值；`always_allow` 仅记在当前进程内的会话 + 工具维度 |
| `note` | string | 否 | null | 去空白；仅回显，不传给工具 |

**活跃审批列表**

```json
[
  {
    "id": "dec25d732739409c81dd891931e1f287",
    "sessionId": "s_1f18657ace834046ad540a6c82fd75fe",
    "callId": "docs_call",
    "tool": "fs_write",
    "arguments": {
      "content": "fixture",
      "path": "docs-fixture.txt"
    },
    "reason": "把内容完整写入工作区内的文件（覆盖），目录不存在会自动创建。",
    "createdAt": "2026-11-27T14:13:04.486Z"
  }
]
```

**提交决定**

```json
{
  "decision": "deny",
  "id": "92fb3b1eb113468d949717f1dd29dc44",
  "note": "docs",
  "ok": true,
  "resolved": true
}
```

**批量裁决（`POST /api/approvals/resolve-batch`）**

收件箱里一次勾了多行时用这个端点。`ids` 必填、非空、最多 200 条，按请求顺序逐条处理，重复的 id 只处理第一次出现的那次。`decision` / `scope` 与单条入口同词表；`note` 只对 `pa_` 页面动作的 deny 有意义（作为撤回理由写审计），配 `allow` 时整批 400。

```jsonc
POST /api/approvals/resolve-batch
{
  "ids": ["pa_915b…", "18b2e4a0f9c3475f8c6d5c2a1b0e9f8d"],
  "decision": "deny",
  "note": "批量驳回：这批是误触"     // 可选；只有 pa_ 页面动作的 deny 会记它
}
```

```json
{
  "results": [
    { "id": "pa_915b…", "ok": true, "source": "page", "decision": "deny" },
    { "id": "18b2e4a0f9c3475f8c6d5c2a1b0e9f8d", "ok": false, "code": "not_found",
      "error": "审批 18b2… 不存在或已处理（可能是等待超时自动拒绝）" }
  ],
  "summary": {
    "total": 2, "ok": 1, "failed": 1,
    "byCode": { "not_found": 1, "gone": 0, "bad_request": 0, "internal": 0 }
  }
}
```

- **200 里为什么混着失败**：批量是「逐条结果的收集」，不是原子事务。已过期的第 3 行不该把同批另外 49 行的成功吞掉——前端拿 `results[].ok` 按行合并、用 `summary` 出汇总条。单条 id 未知/过期/不存在 **不会**把整批变成 404/410/5xx；只有「整批请求本身不成立」才是 400（`ids` 空、超过 200 条、`note` 配 `allow`、`scope=always` 且批次里含页面动作）。
- **与单条的关系**：每条都走单条入口的同一段实现，`source` / `decision` / 错误文案逐字一致；`results` 顺序与请求里的 `ids` 一致（前端可按行号对齐），长度等于去重后的 `ids` 条数，也就是 `summary.total`。
- **`note` 的适用范围**：仅页面动作（`pa_`）的 deny 会把它传给 `PageDecision::Deny { cancel_note }`；工具审批忽略。想给工具审批留话，现在没有这个通道。
- **`scope=always` 与页面动作**：页面动作的令牌是一次性的，没有「这种操作以后都放行」，所以含 `pa_` 的批次带 `always` 直接 400，而不是静默按 `once` 处理（单条入口是同一语义：`pa_` + `always` → 400 且不消费令牌，见「统一裁决」一节）。
- **并发**：同一 id 若被两个请求同时裁决，先到的那个 `ok:true`，后到的在 `results` 里是 `ok:false, code:"not_found"`——语义与单条入口的 404 一致，不是新错误。


### 审批日志

工具审批与插件能力授权共用的只追加账本，倒序返回，**没有删除或修改端点**。

| 方法和路径 | 用途 | 请求 / 查询 | 成功 | 业务错误 |
| --- | --- | --- | --- | --- |
| `GET /api/audit` | 查审批与授权记录（数组，兼容老客户端） | `kind`、`action`、`subject`、`sessionId`、`since`、`limit` | `ApprovalEvent[]` | 400 `bad_request`：`kind` / `action` / `since` 非法 |
| `GET /api/audit/page` | 游标分页的审批日志 | `kind`、`action`、`subject`、`sessionId`、`since`、`limit`、`cursor` | `{ items, nextCursor, total }` | 同上；`cursor` 须为整数 |
| `GET /api/audit/summary` | 审批日志聚合视图 | `kind`、`action`、`subject`、`sessionId`、`since`、`days` | `AuditRollup` | 400 `bad_request`：`kind` / `action` / `since` 非法 |
| `GET /api/audit/export` | 导出审批日志 | `format`、`kind`、`action`、`subject`、`sessionId`、`since` | JSON 或 CSV | 400 `bad_request`：`format` 不是 `json` / `csv`，或过滤条件非法 |

| 查询参数 | 类型 | 必填 | 默认 | 说明 |
| --- | --- | --- | --- | --- |
| `kind` | string | 否 | 全部 | `tool`（工具审批）或 `plugin`（插件能力授权） |
| `subject` | string | 否 | 全部 | 精确匹配：工具名，或 `<pluginId>:<capability>` |
| `sessionId` | string | 否 | 全部 | 工具审批所属会话；插件授权没有会话 |
| `since` | string | 否 | 全部 | 时间下界：RFC3339 或 `YYYY-MM-DD`；SQL `at >= ?`，非法值 400 |
| `limit` | number | 否 | 100 | 上限 500，按 `id` 倒序 |
| `action` | string | 否 | 全部 | `allow` / `deny` / `always` / `grant` / `revoke` / `auto`；`/api/audit/page` 可用，`/api/audit` 不认 |
| `cursor` | number | 否 | 第一页 | 仅 `/api/audit/page`：上一页最后一条的 `id`，下一页取 `id < cursor` |

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `id` | number | 自增主键，越大越新 |
| `kind` | string | `tool` / `plugin` |
| `subject` | string | 工具名或 `<pluginId>:<capability>` |
| `action` | string | `allow` / `deny` / `always` / `grant` / `revoke` / `auto` |
| `actor` | string | `user`；`auto` 默认授予为 `system` |
| `at` | string | ISO-8601 UTC |
| `sessionId` | string \| null | 工具审批的会话 |
| `sessionTitle` | string \| null | `LEFT JOIN sessions` 的标题；会话已删或没有会话时为 `null` |
| `note` | string \| null | 中文备注：允许一次 / 页面授权 / 默认授予 … |
| `meta` | string \| null | **原始** JSON 字符串：`tool`、`callId`、`approvalId`、`pluginId`、`capability` 等；原样保留 |
| `metaView` | object | `meta` 的只读派生，字段见下表 |

`metaView` 解析规则：已知键且类型是字符串才填；`source` 翻成
`页面授权` / `CLI 授权` / `默认授予`；`arguments` 压成一行、超 120 字符截断，
只有 `argumentsBytes` 时显示 `{…} N 字节`（`argumentsTruncated` 为真再补「已截断」）。
认不出的键和类型不对的已知键进 `rawKeys`（排序，不丢弃）；`meta` 不是 JSON 对象时
`rawInvalid=true`，其它字段为空。

| `metaView` 字段 | 类型 | 说明 |
| --- | --- | --- |
| `tool` / `callId` / `mode` / `approvalId` | string \| null | 工具审批的已知键 |
| `capability` / `pluginId` | string \| null | 插件授权的已知键 |
| `grantedAtNote` | string \| null | 由 `source` 翻译的授权来源 |
| `argumentsPreview` | string \| null | 参数的一行预览或字节数摘要 |
| `rawKeys` | string[] | 未解析的键，排序后保留 |
| `rawInvalid` | boolean | `meta` 不是 JSON 对象 |

```json
[
  {
    "id": 42,
    "kind": "plugin",
    "subject": "netdemo:http",
    "action": "grant",
    "actor": "user",
    "at": "2026-11-30T03:20:11.412Z",
    "sessionId": null,
    "sessionTitle": null,
    "note": "页面授权",
    "meta": "{\"pluginId\":\"netdemo\",\"capability\":\"http\",\"source\":\"api\"}",
    "metaView": {
      "tool": null,
      "argumentsPreview": null,
      "callId": null,
      "mode": null,
      "approvalId": null,
      "capability": "http",
      "pluginId": "netdemo",
      "grantedAtNote": "页面授权",
      "rawKeys": [],
      "rawInvalid": false
    }
  }
]
```

`GET /api/audit` 的数组形状是 0.36.0 的兼容承诺：只是每项多了 `sessionTitle` 与
`metaView`，老客户端按原字段读不受影响；它不认 `cursor`（传了 400），需要翻页请用
`/api/audit/page`。

#### 游标分页

`GET /api/audit/page?limit=3&cursor=123` 返回一页并带上过滤后的总数：

```json
{
  "items": [ { "id": 120, "kind": "tool", "subject": "shell", "sessionTitle": "审批详情联调", "metaView": { "tool": "shell", "argumentsPreview": "{\"cmd\":\"echo hi\"}", "rawKeys": [], "rawInvalid": false } } ],
  "nextCursor": 118,
  "total": 8
}
```

- `cursor` 是上一页最后一条的 `id`；SQL 在过滤条件后追加 `AND a.id < ?`，仍按
  `id DESC` 取 `limit` 条（内部多取一条只用于判断 `nextCursor`）；
- `nextCursor=null` 表示到底；`total` 是**过滤后**的总条数，翻页时保持不变；
- 列表页「加载更多」就是带 `nextCursor` 再请求一次，并在列表头显示
  「已加载 N / 共 M 条」。

#### 聚合视图

`GET /api/audit/summary` 与列表共用 `kind` / `subject` / `sessionId` 过滤条件；
`days` 只缩按天窗口（默认 14，范围 1–90），不影响按对象与合计。缺少事件的日期补
`count: 0`，按对象最多 100 条，按动作总数倒序、同数按 `subject` 升序。

| 查询参数 | 类型 | 必填 | 默认 | 说明 |
| --- | --- | --- | --- | --- |
| `kind` | string | 否 | 全部 | `tool` / `plugin`，其它值 400 |
| `subject` | string | 否 | 全部 | 精确匹配工具名或 `<pluginId>:<capability>` |
| `sessionId` | string | 否 | 全部 | 工具审批所属会话 |
| `since` | string | 否 | 全部 | 时间下界；同时给 `days` 时以 `since` 为准，按天窗口从 `since` 当天补到今天（最多 90 天） |
| `days` | number | 否 | 14 | 按天窗口，上限 90；`since` 存在时忽略 |

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `bySubject[]` | array | 按对象聚合，最多 100 条 |
| `bySubject[].subject` | string | 工具名或 `<pluginId>:<capability>` |
| `bySubject[].kind` | string | `tool` / `plugin` |
| `bySubject[].allow` … `.auto` | number | 六类动作各自的次数 |
| `bySubject[].lastAt` | string | 该对象最后一次动作的 ISO-8601 UTC |
| `byDay[]` | array | 从窗口第一天到今天，缺失日期补 0；长度由 `days` 决定，`since` 更早时最多 90 天 |
| `byDay[].day` | string | `YYYY-MM-DD`（UTC） |
| `byDay[].count` / `.deny` | number | 当天总数 / 其中拒绝数 |
| `totals` | object | 过滤后全量合计 |
| `totals.total` … `.auto` | number | 总数与六类动作次数 |
| `totals.firstAt` / `.lastAt` | string \| null | 最早 / 最晚时间；空集合为 `null` |

```json
{
  "bySubject": [
    {
      "subject": "netdemo:http",
      "kind": "plugin",
      "allow": 0,
      "deny": 0,
      "always": 0,
      "grant": 2,
      "revoke": 1,
      "auto": 0,
      "lastAt": "2026-11-30T03:22:10.001Z"
    }
  ],
  "byDay": [
    { "day": "2026-11-17", "count": 0, "deny": 0 },
    { "day": "2026-11-30", "count": 6, "deny": 1 }
  ],
  "totals": {
    "total": 6,
    "allow": 0,
    "deny": 1,
    "always": 0,
    "grant": 2,
    "revoke": 1,
    "auto": 2,
    "firstAt": "2026-11-30T03:20:11.412Z",
    "lastAt": "2026-11-30T03:22:10.001Z"
  }
}
```

保留策略：写入后在同一个事务里裁到最近 5000 条。旧表 `plugin_grant_events` 保留，
`GET /api/plugins/{id}/grants/events` 的契约不变；新表是统一视图的镜像。

#### 导出

`GET /api/audit/export?format=json|csv` 沿用列表的全部过滤条件；`format` 缺省
`json`，其它值 400。两种格式最多导 **5000** 条（`AUDIT_RETAIN`），超出时只保留
最新 5000 条并在响应头带 `x-lumen-truncated: 1`（未截断时不带该头）。

- `format=json`：

```json
{
  "generatedAt": "2026-11-30T05:00:00.000Z",
  "filter": {
    "kind": "plugin",
    "action": null,
    "subject": "netdemo:http",
    "sessionId": null,
    "since": "2026-11-30"
  },
  "items": [
    {
      "id": 42,
      "kind": "plugin",
      "subject": "netdemo:http",
      "action": "grant",
      "actor": "user",
      "at": "2026-11-30T03:20:11.412Z",
      "sessionId": null,
      "note": "页面授权",
      "meta": "{\"pluginId\":\"netdemo\",\"capability\":\"http\"}"
    }
  ]
}
```

- `format=csv`：`Content-Type: text/csv; charset=utf-8`，列为
  `at,kind,subject,action,actor,sessionId,note`，行尾 CRLF、按 RFC 4180 转义；
  **正文以 UTF-8 BOM（`EF BB BF`）开头**，保证 Excel 直接打开中文不乱码。
  空结果也返回 BOM + 表头，调用方不需要额外判空。


### 静态资源和 SPA

这不是 OpenAPI 业务端点。API 前缀之外，GET/HEAD 进入前端资源服务：站点根返回 `index.html`；命中嵌入文件按 MIME 返回，Vite 哈希资源缓存一年且 `immutable`，其它普通资源缓存一小时，入口 `no-cache`。未命中时，最后一段有文件扩展名必须 404（纯文本），无扩展名回退到入口 HTML；若入口资源未构建，回退返回 404 HTML。其它方法返回 405、`Allow: GET, HEAD`。未匹配的 API 路径始终是 JSON 404，不回退 SPA。静态响应没有 JSON 成功结构。

```http
HTTP/1.1 404 Not Found
content-type: text/plain; charset=utf-8

资源不存在：assets/docs-missing.js
```


## SSE 接入

使用 `fetch` **POST JSON**（而非只能 GET 的 `EventSource`）。先判断 HTTP 状态和 `Content-Type: text/event-stream`，再读取 `response.body`；连接成功后的业务错误走 `error` 帧，不再改变 HTTP 200。响应头含 `Cache-Control: no-cache, no-transform`、`Connection: keep-alive`、`X-Accel-Buffering: no`。帧按空行分隔，`event:` 写 snake_case，`data:` 是可解析为 JSON 的字符串。静默 15 秒发送一帧 `heartbeat`，是普通事件，不是 SSE 注释。以下均为实际帧（每个片段保留一个完整帧）。

```text
event: tool_call_delta
data: {"type":"toolCallDelta","messageId":"77e6b403397b4bd3bc6cf7173af79340","index":0,"id":"call_mock_time","name":"time_now","argumentsDelta":""}

```

```text
event: heartbeat
data: {"type":"heartbeat"}

```

```text
event: approval_required
data: {"type":"approvalRequired","request":{"id":"92fb3b1eb113468d949717f1dd29dc44","sessionId":"s_1f18657ace834046ad540a6c82fd75fe","callId":"docs_call","tool":"fs_write","arguments":{"content":"fixture","path":"docs-fixture.txt"},"reason":"把内容完整写入工作区内的文件（覆盖），目录不存在会自动创建。","createdAt":"2026-11-27T14:12:49.052Z"}}

```

```text
event: turn_finished
data: {"type":"turnFinished","sessionId":"s_1f18657ace834046ad540a6c82fd75fe","messageId":"5ff9533720614cfcab24d93e2affe7cc","status":"canceled","usage":{"promptTokens":0,"completionTokens":0,"cachedTokens":0,"cacheWriteTokens":0,"reasoningTokens":0,"totalTokens":0,"costUsd":0.0,"ttftMs":null,"durationMs":null,"tokensPerSec":null},"error":null,"steps":1}

```

```text
event: error
data: {"type":"error","message":"请求无效: 提供商不可用：未找到: 提供商 does-not-exist","code":"bad_request"}

```


### 事件名与字段表

所有列出的字段均存在；可空字段写为 null，而不是省略。`data.type` 是联合类型的判别键。

| `event:` | `data.type` | `data` 的其余字段 |
| --- | --- | --- |
| `turn_started` | `turnStarted` | `turnId:string`、`sessionId:string`、`userMessage:Message` 或 null、`assistantMessageId:string` |
| `message_created` | `messageCreated` | `message:Message` |
| `reasoning_delta` | `reasoningDelta` | `messageId:string`、`delta:string` |
| `text_delta` | `textDelta` | `messageId:string`、`delta:string` |
| `tool_call_delta` | `toolCallDelta` | `messageId:string`、`index:number`、`id:string`、`name:string`、`argumentsDelta:string` |
| `approval_required` | `approvalRequired` | `request:ApprovalRequest` |
| `approval_resolved` | `approvalResolved` | `approvalId:string`、`decision:ApprovalDecision` |
| `tool_started` | `toolStarted` | `callId:string`、`name:string`、`arguments:Json` |
| `tool_finished` | `toolFinished` | `callId:string`、`name:string`、`content:string`、`isError:boolean`、`durationMs:number`、`truncated:boolean` |
| `message_updated` | `messageUpdated` | `message:Message` |
| `usage` | `usage` | `messageId:string`、`usage:Usage` |
| `context_updated` | `contextUpdated` | `usedTokens:number`、`contextWindow:number`、`blocks:number`（块数量） |
| `block_created` | `blockCreated` | `block:ContextBlock` |
| `session_updated` | `sessionUpdated` | `session:Session` |
| `turn_finished` | `turnFinished` | `sessionId:string`、`messageId:string`、`status:TurnStatus`、`usage:Usage` 或 null、`error:string` 或 null、`steps:number` |
| `error` | `error` | `message:string`、`code:string` |
| `heartbeat` | `heartbeat` | 无 |

### 事件顺序、断线与取消

1. 普通回合：`turnStarted → messageCreated(user) → messageCreated(assistant)`，随后 `reasoningDelta` / `textDelta` 按供应商帧到达，由 `messageId` 归并。`turnStarted.userMessage` 与后续用户快照可指同一条消息，使用 ID 去重。
2. 工具分支：`toolCallDelta` 可多次发出，同一助手消息的同一 `index` 下拼接 `argumentsDelta`；标识帧或后续帧的部分字符串可为空。**实际**每步的助手 `messageUpdated → usage` 可以先于工具执行。需审批时先 `approvalRequired → approvalResolved`，通过后才 `toolStarted → messageCreated(tool) → toolFinished`；决定为拒绝时该调用没有 `toolStarted`，但仍有失败工具结果。`ask` 只询问标为 `dangerous` 的工具；审批超时为 300 秒，按拒绝处理。后续模型步可再创建助手消息。
3. 回合收尾：最后一条助手 `messageUpdated → usage → contextUpdated`；触发自动折叠后另发 `blockCreated → contextUpdated`，自动命名成功时另发 `sessionUpdated`，最后是 `turnFinished`。增量中也会有落库快照，快照应替换同 ID 消息而不是再追加；用量可重发且有分步统计，展示回合总量以 `turnFinished.usage` 为准，不叠加所有 `usage` 帧。
4. 验证阶段错误走 HTTP；流内失败可从 `error → turnFinished(status=error)` 开始，后者的 `messageId` 可为空。正常 `status=complete`；取消时回合为 `canceled`，持久化消息为 `cancelled`。只把 `turnFinished` 当作终止帧，发送端都关闭时连接也会结束。
5. 无 SSE `id:`、重放、`Last-Event-ID` 或自动恢复。关闭读取端后，agent 在发现事件接收端关闭时将该回合按取消处理；已写库的消息不会因断线回滚。不要把重发 POST 当作续流：重连先重新 GET 消息/会话，避免重复创建用户消息。显式停止用取消端点，`cancelled:true` 表示已请求停止而非定稿完成；在连接可读时等 `turnFinished`，否则刷新消息确认状态。

### TypeScript 读取示例

将下列函数与附录 `ChatBody` / `ChatEvent` 放在同一模块或导入类型。适用于两个 POST SSE 端点；明确抛出无结束帧的截断错误，不自动重发。回调收到 `event:` 名及 JSON 事件。

```ts
export async function readLumenTurn(
  url: string,
  body: ChatBody,
  onEvent: (event: ChatEvent, eventName: string) => void,
  options: { token?: string; signal?: AbortSignal } = {},
): Promise<Extract<ChatEvent, { type: 'turnFinished' }>> {
  const headers = new Headers({
    'Content-Type': 'application/json',
    Accept: 'text/event-stream',
  });
  if (options.token) headers.set('Authorization', `Bearer ${options.token}`);
  const res = await fetch(url, {
    method: 'POST', headers, body: JSON.stringify(body), signal: options.signal,
  });
  if (!res.ok) {
    const raw = await res.text();
    let message = raw;
    if (res.headers.get('content-type')?.includes('application/json')) {
      try { message = (JSON.parse(raw) as { error?: string }).error ?? raw; }
      catch { /* 保留原始错误体 */ }
    }
    throw new Error(`HTTP ${res.status}: ${message}`);
  }
  if (!res.body || !res.headers.get('content-type')?.startsWith('text/event-stream')) {
    throw new Error('响应不是可读 SSE');
  }
  const reader = res.body.getReader();
  const decoder = new TextDecoder();
  let buffer = '';
  let eventName = 'message';
  let data: string[] = [];
  try {
    for (;;) {
      const { done, value } = await reader.read();
      buffer += done ? decoder.decode() : decoder.decode(value, { stream: true });
      for (;;) {
        const i = buffer.search(/[\r\n]/);
        if (i < 0 || (!done && buffer[i] === '\r' && i === buffer.length - 1)) break;
        const line = buffer.slice(0, i);
        const eol = buffer.startsWith('\r\n', i) ? 2 : 1;
        buffer = buffer.slice(i + eol);
        if (line === '') {
          const name = eventName;
          const payload = data;
          eventName = 'message';
          data = [];
          if (!payload.length) continue;
          const event = JSON.parse(payload.join('\n')) as ChatEvent;
          onEvent(event, name);
          if (event.type === 'turnFinished') return event;
          continue;
        }
        if (line.startsWith(':')) continue;
        const colon = line.indexOf(':');
        const field = colon < 0 ? line : line.slice(0, colon);
        const content = colon < 0 ? '' : line.slice(colon + 1).replace(/^ /, '');
        if (field === 'event') eventName = content;
        if (field === 'data') data.push(content);
      }
      if (done) throw new Error('SSE 已关闭，但未收到 turnFinished；请刷新会话');
    }
  } finally {
    try { await reader.cancel(); } catch { /* abort 时连接已关闭 */ }
    reader.releaseLock();
  }
}
```

## TypeScript 类型附录

字段名以 **线上 JSON** 为准。外层模型使用 camelCase，`ContentPart` / `ToolSource` 的嵌套枚举字段实际保留 snake_case，`PluginInfo.manifest` 和工具参数等自由 JSON 也不会做自动大小写转换。输出中 `null` 字段不要写成必然缺席；`MessageHit.blockRef` 是显式省略的例外。

```ts
export type Json = null | boolean | number | string | Json[] | { [key: string]: Json };
export type IsoUtc = string;
export type ProviderKind = 'open_ai' | 'anthropic' | 'gemini' | 'jev' | 'mock';
export type ModelModality = 'chat' | 'embedding' | 'image' | 'audio' | 'music' | 'video' | 'decision' | 'rerank';
export type ApprovalMode = 'auto' | 'ask' | 'read_only';
export type ApprovalDecision = 'approve' | 'deny' | 'always_allow';
export type MemoryScope = 'off' | 'session' | 'global';
export type Role = 'system' | 'user' | 'assistant' | 'tool';
export type MessageStatus = 'pending' | 'streaming' | 'complete' | 'error' | 'cancelled';
export type TurnStatus = 'complete' | 'error' | 'canceled';
export type TodoStatus = 'pending' | 'in_progress' | 'completed';
export interface Health { ok: boolean; name: string; version: string; uptimeSecs: number }
export interface Meta {
  name: string; version: string;
  features: { wasmPlugins: boolean; contextManagement: boolean };
  counts: { sessions: number; memories: number; plugins: number; providers: number };
  toolCount: number;
}
export interface Deleted { ok: boolean; deleted: string }
export interface Session {
  id: string; title: string; personaId: string | null; providerId: string | null;
  modelId: string | null; systemPromptOverride: string | null; workspaceDir: string | null;
  status: 'active' | 'archived'; pinned: boolean; parentSessionId: string | null;
  forkedFromSeq: number | null; messageCount: number; lastMessagePreview: string | null;
  createdAt: IsoUtc; updatedAt: IsoUtc; lastMessageAt: IsoUtc | null; meta: Json;
}
export type ContentPart =
  | { type: 'text'; text: string }
  | { type: 'reasoning'; text: string }
  | { type: 'image'; mime: string; data: string; name: string | null }
  | { type: 'file'; name: string; mime: string; path: string; size: number; extracted_text: string | null };
export type ContentPartInput =
  | Extract<ContentPart, { type: 'text' | 'reasoning' }>
  | { type: 'image'; mime: string; data: string; name?: string | null }
  | { type: 'file'; name: string; mime: string; path: string; size?: number; extracted_text?: string | null };
export interface ChatBody {
  text?: string | null; parts?: ContentPartInput[] | null;
  providerId?: string | null; modelId?: string | null; personaId?: string | null;
  approvalMode?: ApprovalMode | null; messageId?: string | null;
}
export interface ToolCall { id: string; name: string; arguments: string }
export interface Message {
  id: string; sessionId: string; seq: number; role: Role; parts: ContentPart[];
  toolCalls: ToolCall[]; toolCallId: string | null; name: string | null;
  status: MessageStatus; model: string | null; usage: Usage | null; error: string | null;
  foldedBlockId: string | null; tokenEstimate: number; createdAt: IsoUtc; updatedAt: IsoUtc; meta: Json;
}
export interface Usage {
  promptTokens: number; completionTokens: number; cachedTokens: number;
  cacheWriteTokens: number; reasoningTokens: number; totalTokens: number; costUsd: number;
  ttftMs: number | null; durationMs: number | null; tokensPerSec: number | null;
}
export interface Provider {
  id: string; name: string; kind: ProviderKind; baseUrl: string; apiKey: string | null;
  headers: Record<string, string>; enabled: boolean; models: ModelSpec[];
  createdAt: IsoUtc; updatedAt: IsoUtc;
}
export interface ModelSpec {
  id: string; displayName: string; contextWindow: number; maxOutput: number;
  priceIn: number; priceOut: number; priceCacheRead: number; priceCacheWrite: number;
  supportsTools: boolean; supportsVision: boolean; supportsCache: boolean;
  reasoning: boolean; streamUsage: boolean;
  modality?: ModelModality; // 缺省按 'chat' 处理
}
export interface ModelBinding { providerId: string; modelId: string }
export interface CapabilitySettings {
  decision: ModelBinding | null; music: ModelBinding | null; video: ModelBinding | null;
  image: ModelBinding | null; embedding: ModelBinding | null; rerank: ModelBinding | null;
}
export interface ModelRow {
  providerId: string; providerName: string; kind: ProviderKind; enabled: boolean; spec: ModelSpec;
}
export interface Persona {
  id: string; name: string; description: string | null; systemPrompt: string;
  avatar: string | null; color: string | null; providerId: string | null; modelId: string | null;
  temperature: number; topP: number; maxTokens: number; approval: ApprovalMode;
  allowedTools: string[]; memoryScope: MemoryScope; timeAwareness: boolean; autoCompact: boolean;
  isDefault: boolean; isBuiltin: boolean; createdAt: IsoUtc; updatedAt: IsoUtc;
}
export interface ContextBlock {
  id: string; sessionId: string; ordinal: number; level: number; title: string;
  summary: string; startSeq: number; endSeq: number; tokenEstimate: number; sourceCount: number;
  parentBlockId: string | null; active: boolean; origin: string; createdAt: IsoUtc; updatedAt: IsoUtc;
}
export interface ContextBlockPreview {
  ref: string; level: number; startSeq: number; endSeq: number;
  summary: string; tokens: number; createdAt: IsoUtc;
}
export type CompactBlock = Omit<ContextBlock, 'tokenEstimate' | 'parentBlockId' | 'updatedAt'> & {
  ref: string; tokens: number;
};
export interface ContextStatus {
  sessionId: string; contextWindow: number;
  tokens: { system: number; messages: number; blocks: number; total: number; percent: number };
  messages: { total: number; visible: number; folded: number };
  blocks: ContextBlockPreview[];
  autoCompact: { enabled: boolean; threshold: number; keepRecent: number };
  memory: { count: number };
}
export type ContextHit = { ref: string; snippet: string; seq: number; sessionId: string } & (
  { type: 'block'; endSeq: number } | { type: 'message' }
);
export interface MemoryItem {
  id: string; scope: string; scopeRef: string | null; kind: string; content: string;
  tags: string[]; importance: number; sourceSessionId: string | null; sourceMessageId: string | null;
  hitCount: number; lastHitAt: IsoUtc | null; createdAt: IsoUtc; updatedAt: IsoUtc; expiresAt: string | null;
}
export type MemoryHit = MemoryItem & { score: number };
export interface TodoItem {
  id: string; sessionId: string; content: string; status: TodoStatus; position: number;
  createdAt: IsoUtc; updatedAt: IsoUtc;
}
export type ToolSource =
  | { type: 'builtin' }
  | { type: 'plugin'; pluginId: string; pluginName: string }
  | { type: 'mcp'; server: string; tool: string };
export interface ToolSpec {
  name: string; description: string; parameters: Json; readOnly: boolean; dangerous: boolean; source: ToolSource;
}
export interface ToolLog {
  id: string; callId: string; name: string; args: Json; result: string | null;
  isError: boolean; status: string; startedAt: IsoUtc; finishedAt: IsoUtc | null; durationMs: number | null;
}
export interface PluginInfo {
  id: string; name: string; version: string; description: string | null; author: string | null;
  path: string; enabled: boolean; kind: string; tools: ToolSpec[]; permissions: Json; manifest: Json;
  status: string; lastError: string | null; installedAt: IsoUtc; updatedAt: IsoUtc;
  /** 已声明的钩子名（四个钩子点之一）；没有声明时是 `[]`，不会是 null。旧服务端可能省略该字段。 */
  hooks?: string[];
  /** 同一批钩子的声明面：`kind` 按钩子点推导，`reads`/`writes` 是清单里的声明（可能为空）。旧服务端省略该字段。 */
  hookDetails?: PluginHookDetail[];
  /**
   * 加载期的「声明与实际不符」：钩子 `kind` 与真实能力不符、`reads`/`writes` 越界、
   * 页面入口缺失、`min_lumen` 比较不了、目录里有未声明的文件。
   *
   * 这些不是错误（`status` 仍是 `loaded`）：每次 scan / reload 重算，空数组**不序列化**，
   * 所以没有告警的插件根本没有这个键。旧服务端省略该字段，按 `[]` 处理。
   */
  warnings?: string[];
}
export interface PluginHookDetail {
  name: string; title: string; kind: 'gate' | 'notify';
  description: string | null; reads: string[]; writes: string[];
  /** 声明了 reads / writes：宿主要按声明裁剪载荷与写回。旧服务端省略该字段。 */
  enforced?: boolean;
}
export interface ApprovalRequest {
  id: string; sessionId: string; callId: string; tool: string; arguments: Json; reason: string | null; createdAt: IsoUtc;
}
export interface StatsPoint {
  date: string; promptTokens: number; cachedTokens: number; completionTokens: number; costUsd: number; requests: number;
}
export interface ModelUsage {
  providerId: string; modelId: string; requests: number; promptTokens: number;
  cachedTokens: number; completionTokens: number; costUsd: number;
}
interface StatsBase {
  requests: number; promptTokens: number; cachedTokens: number; cacheWriteTokens: number;
  completionTokens: number; costUsd: number; cacheHitRate: number; avgTokensPerSec: number; timeline: StatsPoint[];
}
export interface StatsReport extends StatsBase { byModel: ModelUsage[] }
export interface SessionStats extends StatsBase {
  sessionId: string; reasoningTokens: number; avgTtftMs: number;
  contextTokens: number; contextWindow: number; contextUsage: number;
}
export interface AppSettings {
  defaultProviderId: string | null; defaultModelId: string | null; defaultPersonaId: string | null;
  autoCompactThreshold: number; compactKeepRecent: number; memoryEnabled: boolean; memoryAutoExtract: boolean;
  memoryExtractEvery: number; memoryMinImportance: number;
  capabilities?: CapabilitySettings;
  timeAwareness: boolean; timezone: string; maxTurnSteps: number; workspaceRoot: string | null;
  theme: string; language: string; telemetry: boolean; showReasoning: boolean;
}
export interface MessageHit {
  messageId: string; sessionId: string; sessionTitle: string; seq: number; role: string;
  snippet: string; createdAt: IsoUtc; blockRef?: string;
}
export interface ExportJson { session: Session; messages: Message[]; exportedAt: IsoUtc }
export interface UploadedFile { id: string; name: string; size: number; mime: string; url: string }
export type ChatEvent =
  | { type: 'turnStarted'; turnId: string; sessionId: string; userMessage: Message | null; assistantMessageId: string }
  | { type: 'messageCreated'; message: Message }
  | { type: 'messageUpdated'; message: Message }
  | { type: 'reasoningDelta'; messageId: string; delta: string }
  | { type: 'textDelta'; messageId: string; delta: string }
  | { type: 'toolCallDelta'; messageId: string; index: number; id: string; name: string; argumentsDelta: string }
  | { type: 'usage'; messageId: string; usage: Usage }
  | { type: 'toolStarted'; callId: string; name: string; arguments: Json }
  | { type: 'toolFinished'; callId: string; name: string; content: string; isError: boolean; durationMs: number; truncated: boolean }
  | { type: 'approvalRequired'; request: ApprovalRequest }
  | { type: 'approvalResolved'; approvalId: string; decision: ApprovalDecision }
  | { type: 'blockCreated'; block: ContextBlock }
  | { type: 'contextUpdated'; usedTokens: number; contextWindow: number; blocks: number }
  | { type: 'sessionUpdated'; session: Session }
  | { type: 'turnFinished'; sessionId: string; messageId: string; status: TurnStatus; usage: Usage | null; error: string | null; steps: number }
  | { type: 'error'; message: string; code: string }
  | { type: 'heartbeat' };
```

## 前端接入与现有类型差异

以下对照 [前端 `types.ts`](<../web/src/lib/types.ts>)；附录是网络层类型，UI 若保留自己的视图模型，请在边界显式转换。

| 前端现状 | 后端联调契约 |
| --- | --- |
| `SendMessage.content/attachments`；附件 `mimeType` | 请求用 `text`/`parts`，附件是 `type:image/file` 的 part、字段 `mime`；文件上传走 multipart，上传响应不是一条完整 `file` part |
| `ApprovalMode` 大写；`Session.approvalMode` | 线上 `auto`/`ask`/`read_only`；会话无此字段，回合请求为 `approvalMode`，人设为 `approval` |
| `Session.archived` | 读取 `status`；PATCH 才传 `archived`。另外 DTO 有计数、时间、父分支、工作区及覆盖提示等字段，ID/时间部分明确可空 |
| `MessagePart` 仅文本和推理；`Message.attachments` | 图片、文件在 `parts`；无独立 `attachments` 字段 |
| `Message.status: done`、缺 `cancelled`；若干字段建模为可缺席 | 消息用 `complete` / `cancelled`；补 `sessionId`、`name`、`model`、`error`、`tokenEstimate`、`updatedAt`、`meta`，区分数组与 null |
| `ToolCall.arguments?: unknown`、`result`、`status` | 消息里的 `arguments` 是必有字符串；该结构无结果或状态，读取 tool 消息、SSE 或日志 |
| `Usage` 全部字段可选、含 `cacheHitRate` | 各计数字段必有，速率/时延显式可空；比率属于 stats DTO |
| `Provider.kind: openai`；`ModelSpec.name` | `open_ai`；模型用 `displayName`；模型列表每项还包在 `spec`，并附提供商信息。`Provider` 有 `apiKey`、`headers`、时间戳 |
| `Persona` 是简化对象 | 网络 DTO 还有描述、头像、颜色、绑定模型、采样参数、审批、工具、记忆和时间设置，见附录 |
| 前端 `ContextBlock.ref/tokens` 通用于所有响应 | 完整块用 `id/ordinal/tokenEstimate`，`ref/tokens` 属于状态预览和手动折叠投影 |
| `ContextStatus.tokens.limit`、`memoryHits` | 顶层 `contextWindow`、`memory.count`；补 `sessionId`、`messages`、`autoCompact` |
| `MemoryItem.text`、scope 只有全局/会话 | 用 `content`，`scope` 是 string（包括 `project`），另有 `scopeRef`、`kind`、标签、命中、来源及过期字段 |
| `ToolSpec` 缺 `source`；`Plugin` 仅有列表卡片字段 | `source` 是带 `type` 的对象；插件 DTO 包含版本、元数据、工具、权限、清单、状态和时间 |
| `GeneralSettings.timeZone/foldThreshold/keepMessages` | `timezone/autoCompactThreshold/compactKeepRecent`；服务端 `theme` 是字符串而非仅 dark/light；PATCH 按键深合并，不包 `general` |
| `Approval.toolName`、`ApprovalDecision.always` | `tool`，还有会话/调用 ID、原因、时间；请求允许 `always`，规范返回值是 `always_allow` |
| `StatsReport.totals/models`；`StatsPoint.tokens`；模型项 `model/turns` | 汇总计数平铺、模型数组 `byModel`；时间点有 `promptTokens/cachedTokens/completionTokens/requests`；模型项 `providerId/modelId/requests` |
| SSE `turnStarted` 无字段；工具事件共用 `messageId/toolCall` | 开始事件带回合/会话/助手 ID 和用户快照；仅工具增量带 `messageId`，执行事件按 `callId` 关联 |
| SSE `approvalRequired.approval`、`approvalResolved` 无决定 | 分别为 `request`、`approvalId` 与 `decision` |
| SSE `contextUpdated.context`、简化的 `turnFinished` 和 `error` | 直接读 `usedTokens/contextWindow/blocks`；终止有 `sessionId/messageId/status/usage/error/steps`；`error` 有 `code` 而非 `messageId` |

联调时：消息提交勿用 `content`；压缩参数用 `keepRecent`、展开用 `blockRef`；批量更新待办用 PUT 全量列表；上传务必用 `FormData`。静态资源带扩展名缺失时应按 404 处理，不要将其解析为 SPA 入口。

## 已知问题

1. **插件热加载（已修）**：registry 现在挂了动态工具源，`POST /api/plugins/install`、`/plugins/{id}/enabled`、DELETE 之后 `/api/tools` 与直接调用**立刻生效**，无需重启（实测安装后工具数 20 → 22、`hello_greet` 返回 `你好，YG！`）。插件删除另有一个运行时别名（给同一路径追加 `/delete`），不在 OpenAPI 表，前端用标准 DELETE 即可。OpenAPI 的 `servers.url` 与 `paths` 都包含 `/api`，生成客户端时勿拼成双前缀；块路径占位名写 `blockId`，handler 用 `block_id`，不改变实际 URL。
2. **审批与取消（代码核对 / 实测）**：显式 `approvalMode: auto` 到 agent 后仍被替换为生效人设的 `approval`，不要把它当作强制跳过确认。审批等待超时走 `deny`，但 `ApprovalHub::wait` 不清理挂起条目；超时后查询仍可出现旧条目，提交时接收端已关闭而返回 404。实测活跃的审批、心跳、提交决定和取消成功；`memory_save` 并未标为 `dangerous`，实测 `ask` 仍直接执行。
   `read_only` 下危险工具不弹审批，直接以 `toolFinished.isError=true` 回传「当前为只读模式，已拒绝执行写入类工具 shell」；`scripts/smoke.sh` 覆盖了 ask 下 `approvalRequired → resolve(allow) → approvalResolved → 命令输出回传` 的完整链路。
3. **断线语义（实测）**：运行中主动断开读取端，重新 GET 时用户消息保留、助手消息为 `cancelled`；与 handler 文件注释所说的“断开不影响回合”不同。
4. **非统一错误体（实测）**：错误字段类型 422、JSON 语法错误 400、缺少 JSON `Content-Type` 415，均为纯文本（Axum 提取器直接产出，未过 `ApiError`）；前端解析失败时按状态码兜底。解压不存在的块返回 JSON 404；缺失静态 JS 返回纯文本 404，SPA 路由仍返回 200 HTML。
5. **提供商密钥脱敏策略**：`GET /api/providers` 与创建/更新响应统一回 `••••••••<尾4位>`。PATCH 传空串或省略 `apiKey` 表示保留原密钥；目前没有“清空密钥”接口，需要清空时删除记录重建。
6. **工作区与默认人设（已部分修复）**：新建会话在未显式传 `workspaceDir` 时改为跟随设置里的 `workspaceRoot`（仍以启动参数为根做相对路径解析，目录不存在会自动创建）；绝对路径仍被接受，路径归一化不是访问控制。`POST /api/personas/{id}/default` 现在先校验人设存在，不存在返回 404 `not_found`。该操作只改人设表的 `isDefault`，不更新 `AppSettings.defaultPersonaId`（创建会话用后者，前端保存默认人设时请同时 PATCH `/settings`）。
7. **上下文与分支快照（实测）**：同一个块在状态、手动折叠和块列表中的字段不同；手动折叠/展开的 `context` 忽略 system token；全局搜索的消息命中省略 `blockRef`。分叉响应实测 `forkedFromSeq:2`、`messageCount:0`，需按消息列表/会话详情刷新派生字段。

## 端到端集成流程

按顺序串起来的最短路径（`api()` 指你封装好的 fetch，`readLumenTurn()` 见上文示例）。

### 1. 建会话

```ts
const settings = await api<AppSettings>("/api/settings");
const session = await api<Session>("/api/sessions", {
  method: "POST",
  body: JSON.stringify({
    title: "新对话",
    personaId: settings.defaultPersonaId,
    providerId: settings.defaultProviderId,
    modelId: settings.defaultModelId,
    // workspaceDir 省略 → 跟随 settings.workspaceRoot / 启动参数
  }),
});
```

拿到 `session.id` 后立刻 `GET /api/sessions/{id}/messages?visibleOnly=true` 拉历史；`messageCount` / `lastMessagePreview` 只用于列表卡片，不要拿来当消息源。

### 2. 发消息 + 消费 SSE

```ts
const controller = new AbortController();
await readLumenTurn(
  `/api/sessions/${session.id}/messages`,
  { text: "帮我看看这个仓库的结构", approvalMode: "ask" },
  (eventName, ev) => {
    switch (ev.type) {
      case "turnStarted":
        setStreaming({ messageId: ev.assistantMessageId, text: "", tools: [] });
        break;
      case "messageCreated":
        upsertMessage(ev.message);        // 按 id 去重，快照替换而不是追加
        break;
      case "textDelta":
        appendDelta(ev.messageId, ev.delta);
        break;
      case "reasoningDelta":
        appendReasoning(ev.messageId, ev.delta);
        break;
      case "toolCallDelta":
        upsertToolCall(ev.id, { name: ev.name, rawArgs: (prev) => prev + ev.argumentsDelta });
        break;
      case "toolStarted":
        markToolRunning(ev.callId, ev.arguments);
        break;
      case "toolFinished":
        markToolDone(ev.callId, ev.content, ev.isError, ev.durationMs);
        break;
      case "approvalRequired":
        queueApproval(ev.request);
        break;
      case "approvalResolved":
        clearApproval(ev.approvalId, ev.decision);
        break;
      case "messageUpdated":
        replaceMessage(ev.message);
        break;
      case "usage":
        setStepUsage(ev.messageId, ev.usage);
        break;
      case "blockCreated":
        refreshContext();                  // 或直接用 ev.block 插入列表
        break;
      case "contextUpdated":
        setContextUsage(ev.usedTokens, ev.contextWindow, ev.blocks);
        break;
      case "sessionUpdated":
        upsertSession(ev.session);          // 自动命名会让标题变化
        break;
      case "error":
        toast.error(ev.message);
        break;
      case "turnFinished":
        finalizeTurn(ev);                   // 只有它代表终止
        break;
      case "heartbeat":
        break;
    }
  },
  controller.signal,
);
```

要点：

- 发送按钮在 `turnFinished` 之前保持 disabled；重复提交会 409。
- 所有 `messageCreated` / `messageUpdated` 都是**完整快照**，用 id 覆盖本地即可，避免增量拼接错乱。
- `usage` 帧可以有多条，展示「本轮总量」以 `turnFinished.usage` 为准。
- `error` 之后仍会收到终止帧；不要把 `error` 当结束条件。
- 取消：`POST /api/sessions/{id}/cancel`（也可以 `controller.abort()` 断开；断开后服务端按取消处理，重连请重新 GET 消息）。

### 3. 工具调用渲染

统一视图模型（历史回放与实时事件都收敛到它）：

```ts
interface ToolCallView {
  callId: string;
  name: string;
  args: unknown;          // 由 argumentsDelta 拼接后 JSON.parse；失败则保留原文
  content?: string;
  isError?: boolean;
  durationMs?: number;
  status: "pending" | "running" | "done";
}
```

- 历史回放来自 `message.toolCalls[]`（`arguments` 是 JSON 字符串）与工具消息（`role: "tool"`，带 `toolCallId`）。
- 实时来自 `toolCallDelta` → `toolStarted` → `toolFinished`，按 `callId` 关联。
- `toolFinished.truncated=true` 表示输出被截断，UI 提醒“已截断”。
- 想给某个工具画自定义卡片（表格/图片），可先 `GET /api/tools` 取 `ToolSpec`，`readOnly` / `dangerous` 用于提示，`parameters`（JSON Schema）用于生成参数表单。
- 需要「重放一次工具调用」时用 `POST /api/tools/{name}/call`（同步返回，不走 SSE）。

### 4. 审批

```ts
// 队列由 approvalRequired 填充；兜底轮询用 GET /api/approvals/inbox?source=tool（建议 2s）
// 旧的 GET /api/approvals 已在 0.56.0 删除，现在回 404。
await api(`/api/approvals/${request.id}`, {
  method: "POST",
  body: JSON.stringify({ decision: "always_allow" }), // approve / deny / always_allow
});
```

- 审批会阻塞该回合；超时按拒绝处理（服务端把挂起条目置为已解决）。
- `always_allow` 的记忆粒度是「会话 + 工具」。
- 提交后服务端会发 `approvalResolved`，本地队列同步出队；提交返回 404 说明已超时/已处理，直接出队即可。
- 注意：显式传 `approvalMode: "auto"` 时仍以人设的 `approval` 为准，不要用它当“强制跳过审批”的开关。

### 5. 上下文面板

```ts
const status = await api<ContextStatus>(`/api/sessions/${id}/context`);
// 占用条：status.tokens.percent（0–100），或自己算 total/contextWindow

const blocks = await api<ContextBlock[]>(`/api/sessions/${id}/blocks`);
// 块内原文：GET /api/blocks/{block.id} → { block, messages }

await api(`/api/sessions/${id}/compact`, {
  method: "POST",
  body: JSON.stringify({ keepRecent: 12, focus: "保留与部署相关的结论" }), // 都可省略
});

await api(`/api/sessions/${id}/context/decompress`, {
  method: "POST",
  body: JSON.stringify({ blockRef: "b3" }), // 也接受 "3" / 块 id
});

const hits = await api<ContextSearchHit[]>(`/api/sessions/${id}/context/search?q=部署&limit=20`);
```

- 状态、折叠、块列表三处的字段投影不同：状态用 `ref`/`tokens`，完整块用 `id`/`tokenEstimate`。
- 自动折叠由 `autoCompactThreshold` / `autoCompact` 触发，收到 `blockCreated` 后刷新即可。
- 被折叠的消息 `foldedBlockId != null`，主对话流里隐藏；`DELETE .../messages/{id}` 对已折叠消息返回 400，先解压。

### 6. 统计与搜索面板

```ts
const overview = await api<UsageOverview>("/api/stats?days=30");
const sessionStats = await api<SessionStats>(`/api/sessions/${id}/stats?days=7`);
const hits = await api<MessageHit[]>("/api/search?q=部署&limit=30");
```

- `timeline` 已补齐连续日期，直接喂图表；`days` 1–365。
- `cacheHitRate` 是 0–1 小数，展示乘 100。
- 搜索命中点击后用 `sessionId + seq` 定位：`GET /api/sessions/{id}/messages` 后在本地按 `seq` 滚动。

### 7. 上下文 / 工具 / 记忆 / 插件如何互相影响

- **人设**决定采样参数、审批模式、允许的工具集、记忆范围、是否自动压缩；会话可以覆盖 provider/model，但人设仍生效。
- **上下文**：一轮对话发给模型的是「系统提示词 + 可见消息 + 生效中的上下文块摘要」。压缩后原文仍在库里（`foldedBlockId` 指向块），解压即恢复。
- **工具**：内置工具与 WASM 插件工具共用 `ToolSpec`；`dangerous` 的工具在 `ask` 模式下弹审批，执行结果写入工具消息与 `/tool-calls` 日志。
- **记忆**：`memoryScope=global` 的记忆跨会话共享并在提示词里注入；`session` 只作用于当前会话（`scopeRef=sessionId`）；`off` 关闭。`memoryEnabled=false` 时不再注入/写入。
- **插件**：安装/启用/禁用会热更新工具表（实测无需重启）；`GET /api/tools` 里 `source.type="plugin"` 的条目即来自插件。插件自身能力受 manifest 权限限制（kv / http / time / random）。
- **分支**：`fork` 复制到指定 seq 的消息，新的消息计数与预览需要重新拉详情；父会话删除不影响分支（`parentSessionId` 只作展示）。

## MCP 服务

MCP 配置默认保存在 `<data-dir>/mcp.json`；环境变量 `LUMEN_MCP_CONFIG` 可覆盖路径。配置兼容 Claude Desktop 的 `mcpServers` 对象，修改后无需重启 Lumen。

| 方法 | 路径 | 请求体 | 成功响应 |
| --- | --- | --- | --- |
| GET | `/api/mcp/servers` | 无 | `200`，按服务名排序的状态数组 |
| POST | `/api/mcp/servers` | `{"name":"echo","command":"python3","args":["/abs/path/mcp_echo.py"]}`；同名替换整条配置 | `200`，该服务的初始状态；启用时异步连接 |
| DELETE | `/api/mcp/servers/{name}` | 无 | `204`；连接终止，配置和工具从列表移除 |
| POST | `/api/mcp/servers/{name}/reload` | 无 | `200`，初始状态；使用当前配置异步重连 |
| GET | `/api/mcp/servers/{name}/tools` | 无 | `200`，`ToolSpec[]`；未连接时为 `[]` |
| GET | `/api/mcp/config` | 无 | `200`，脱敏配置 JSON 文本（`Content-Type: application/json`） |
| PUT | `/api/mcp/config` | 原始 JSON 配置文本（不是包裹后的 JSON 字符串） | `200`，替换后的初始状态数组；校验完成后才会写盘和重建连接 |

配置示例：

```json
{
  "mcpServers": {
    "echo": {
      "command": "python3",
      "args": ["/abs/path/mcp_echo.py"],
      "cwd": "/abs/path",
      "env": {"ECHO_MODE": "demo"},
      "enabled": true,
      "approval": "inherit"
    },
    "internal-api": {
      "url": "http://127.0.0.1:3001/mcp",
      "headers": {"Authorization": "Bearer <token>"},
      "approval": "ask"
    }
  }
}
```

- `name` 只允许 ASCII 字母、数字、`_`、`-`。`command` 和 `url` 二选一；`args`、`cwd`、`env` 为 stdio 配置，`headers` 为 HTTP 配置。`enabled` 默认 `true`。
- `approval` 取 `inherit`（默认）、`auto`、`ask`、`read_only`。服务的 `ask` / `read_only` 可收紧会话策略，`auto` 不会放宽会话已有的限制。`read_only` 同时约束 `/api/tools/{name}/call` 的直接调用。
- `env` 禁止设置 `LUMEN_TOKEN`。读配置时 `env` 和 `headers` 保留键名，值显示为 `********`；同名服务、同一键可以用该占位符保留现有值。启用的 stdio 服务在写入时校验命令是否可执行。
- 状态字段：`name`、`transport`（`stdio` / `http`）、`enabled`、`status`（`connecting` / `connected` / `failed` / `disabled`）、`toolCount`、`lastError`（无错误为 `null`），以及可选的 `stderrTail`（最近 20 行）。连接状态通过此接口查询；内部广播 `mcpServerChanged`，本里程碑未增加对外 SSE 订阅端点。
- 工具采用 `mcp__{server}__{tool}` 命名，特殊字符替换为 `_`，冲突加数字后缀。示例响应为 `{"name":"mcp__echo__ping","description":"MCP 工具 ping","parameters":{"type":"object"},"readOnly":true,"dangerous":false,"source":{"type":"mcp","server":"echo","tool":"ping"}}`；`parameters` 是服务返回的 `inputSchema` 原文。用 `POST /api/tools/mcp__echo__ping/call` 和 `{"arguments":{}}` 调用；成功示例 `{"content":"pong","isError":false,"display":null}`。
- 配置错误返回 `400`（`config_error` 或 `bad_request`），未知服务返回 `404`（`not_found`）；错误响应沿用全局 JSON 错误结构。运行时连接失败不回滚配置，通过 `lastError` 和 `stderrTail` 排查。

## 编排 API

所有成功响应为 `200` 裸 JSON，启动运行例外（SSE）。集合查询要求 `root` 为根会话 ID；创建工作流、计划、运行和任务支持通过 `?root=` 或 `rootSessionId` 指定根会话，同时给出时必须一致。单条工作流、任务及依赖接口可以直接使用路径 ID，或显式带 `root` 以限定根会话。HTTP 上的任务写操作固定记为用户。

| 方法 | 路径 | 请求 / 查询 | 响应 |
| --- | --- | --- | --- |
| GET | `/api/workflows` | `root` | `Workflow[]` |
| POST | `/api/workflows` | `{rootSessionId?,name,source}` | `Workflow` |
| GET | `/api/workflows/{id}` | `root?` | `Workflow` |
| PATCH | `/api/workflows/{id}` | `root?`；`{rootSessionId?,expectedRevision,name?,source?}` | `Workflow` |
| GET | `/api/schedules` | `root` | `Schedule[]` |
| POST | `/api/schedules` | `{rootSessionId?,workflowId,cron,timezone,input?,nextAt}`；`nextAt` 为 RFC 3339 时间 | `Schedule` |
| PATCH | `/api/schedules` | 完整 `Schedule`；`revision` 是当前版本 | `Schedule` |
| POST | `/api/teams/roots` | `{title,workspaceDir}` | `Session` |
| GET | `/api/teams/runs` | `root,status?` | `Run[]` |
| POST | `/api/teams/runs` | `root?`；`CreateRun` | `Run`，初始状态 `queued` |
| GET | `/api/teams/runs/{id}` | — | `RunDetail` |
| POST | `/api/teams/runs/{id}/start` | 无请求体；Bearer 或 `?token=` | `text/event-stream` |
| POST | `/api/teams/runs/{id}/cancel` | — | `{ok:true}`，停止已终止运行是幂等操作 |
| GET | `/api/teams/runs/{id}/tasks` | — | 根会话当前的 `TeamTask[]`，不是该运行的历史快照 |
| GET | `/api/teams/runs/{id}/events` | `after=0`，排除该序号 | `{events:RunEvent[],mailbox:TeamMessage[]}` |
| GET | `/api/teams/runs/{id}/mailbox` | `after=0`，排除该序号 | `TeamMessage[]`，最多 500 条 |
| GET | `/api/teams/tasks` | `root,status?,owner?` | `TeamTask[]` |
| POST | `/api/teams/tasks` | `{rootSessionId?,title,description?,blockedBy?,writeScopes?}` | `TeamTask` |
| GET | `/api/teams/tasks/{id}` | `root?` | `TeamTask` |
| PATCH | `/api/teams/tasks/{id}` | `root?`；`TaskPatch` | `TeamTask` |
| GET | `/api/teams/tasks/{id}/dependencies` | `root?` | `TaskDependency[]` |
| POST | `/api/teams/tasks/{id}/dependencies` | `root?`；`{rootSessionId?,blockedBy,expectedRevision}` | 更新后的 `TeamTask` |
| GET | `/api/teams/tasks/conflicts` | `root` | `ScopeConflict[]`；跨根命中不公开另一任务的 ID 和范围 |
| GET | `/api/teammates` | `root` | `Teammate[]` |
| GET | `/api/teammates/{id}` | — | `Teammate` |

计划接口持久化计划定义及 `nextAt`；当前服务没有自动触发计划的执行器。CAS 失败返回 `409 conflict`；刷新资源后再提交新版本。任务 `claim` 需 `owner`（队友 ID），`block` 需 `blockReason`。依赖、状态转换及作用域冲突由存储层校验。运行事件与信箱共用递增序号：对组合响应可取两数组中最大的已收到 `seq` 作为下次 `after`。内部运行配置不会回传。

启动流使用 15 秒心跳，原生 `ChatEvent` 帧名与聊天 SSE 相同；`run_started` / `run_finished` 另以 `{type:"runStarted"|"runFinished",runEvent}` 发出，最后发送 `turn_finished` 并关闭。子回合事件和持久运行通知由 `session_updated` 的 `session.meta.event` / `session.meta.runEvent` 封装。慢客户端可能漏掉实时增量，可用持久事件查询补齐。断开启动流会请求取消运行。流建立后的异常通过 `error` 事件和终止帧传递；未知运行和重复启动分别在建立流前返回 `404`、`409`（同一运行已有 HTTP 启动流时）。

```bash
curl -sS -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"title":"编排示例","workspaceDir":"."}' "$BASE/api/teams/roots"

curl -sS -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"name":"检查","source":"export default async function (input) { return input; }"}' \
  "$BASE/api/workflows?root=$ROOT_ID"

curl -sS -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d "{\"workflowId\":\"$WORKFLOW_ID\",\"input\":{}}" "$BASE/api/teams/runs?root=$ROOT_ID"

curl -N -X POST -H "Authorization: Bearer $TOKEN" "$BASE/api/teams/runs/$RUN_ID/start"
```

```ts
type RootRecord = { id: string; rootSessionId: string; createdAt: string; updatedAt: string };
type Workflow = RootRecord & { name: string; source: string; revision: number };
type Schedule = RootRecord & {
  workflowId: string; cron: string; timezone: string; input: unknown;
  nextAt: string; paused: boolean; revision: number;
};
type CreateRun = {
  rootSessionId?: string; workflowId: string; input?: unknown; workspaceDir?: string;
  maxRounds?: number; budgetMicrousd?: number; providerId?: string; modelId?: string;
  personaId?: string; allowedTools?: string[]; approvalMode?: "read_only";
};
type RunStatus = "queued" | "running" | "completed" | "blocked" | "failed" | "cancelled";
type RunSpec =
  | { kind: "workflow"; source: string; workflowRevision: number; input: unknown }
  | { kind: "teammate"; prompt: string; opts: Record<string, unknown> }
  | { kind: "goal"; objective: string; acceptance: Array<Record<string, unknown>> };
type Run = RootRecord & {
  workflowId: string | null; scheduleId: string | null; scheduledAt: string | null;
  kind: RunSpec["kind"]; status: RunStatus; workspaceDir: string; spec: RunSpec;
  result: unknown; reasonCode: string | null; round: number; maxRounds: number;
  budgetMicrousd: number; spentMicrousd: number; reservedMicrousd: number;
};
type TaskStatus = "pending" | "in_progress" | "completed" | "blocked" | "failed" | "cancelled";
type RunEvent = { runId: string; seq: number; kind: string; payload: unknown; createdAt: string; updatedAt: string };
type RunDetail = {
  run: Run; tasks: Record<"total" | "pending" | "inProgress" | "completed" | "blocked" | "failed" | "cancelled", number>;
  budget: Pick<Run, "budgetMicrousd" | "spentMicrousd" | "reservedMicrousd"> & { runId: string; availableMicrousd: number };
  events: RunEvent[];
};
type TeamMessage = Omit<RunEvent, "kind" | "payload"> & {
  senderId: string | null; recipientId: string | null; clientMessageId: string;
  text: string; deliveredAt: string | null;
};
type TeamTask = RootRecord & {
  title: string; description: string; owner: string | null; status: TaskStatus;
  writeScopes: string[]; blockedBy: string[]; blockReason: string | null; revision: number;
};
type TaskPatch = { rootSessionId?: string; expectedRevision: number } & (
  | { action: "claim"; owner: string }
  | { action: "block"; blockReason: string }
  | { action: "edit"; title?: string; description?: string; blockedBy?: string[]; writeScopes?: string[] }
  | { action: "release" | "complete" | "unblock" | "fail" | "cancel" }
);
type TaskDependency = Omit<RootRecord, "id"> & { taskId: string; blockedBy: string };
type ScopeConflict = { taskId: string; scope: string; otherTaskId?: string; otherScope?: string };
type Teammate = RootRecord & {
  runId: string; parentId: string | null; sessionId: string; name: string; description: string;
  status: "running" | "inactive" | "failed"; providerId: string; modelId: string;
  allowedTools: string[]; approvalMode: "auto" | "ask" | "read_only";
};
```

## 知识库 API

会话级文档和记忆须显式提供匹配的 `sessionId`；未提供时默认只能访问实例级资源。项目记忆关系需要匹配 `projectRef`，过期端点不可视。检索可同时包含全局文档和指定会话的文档。`documentIds` 是逗号分隔的 ID，最多 16 项；省略表示不按 ID 筛选，空串表示显式空集，不可见的显式 ID 返回 `404`。

| 方法 | 路径 | 请求 / 查询 | 响应 |
| --- | --- | --- | --- |
| POST | `/api/documents` | multipart：`file` 或 `text` + `title`；可选 `sessionId,format,sourceUrl,keepContent` | `Document`；大文档通常先返回 `pending` |
| GET | `/api/documents` | `sessionId?,includeGlobal=true,status?,limit=50,offset=0`；`limit` 1–200 | `Document[]` |
| GET | `/api/documents/{id}` | `sessionId?` | `Document`，含分片进度和错误 |
| DELETE | `/api/documents/{id}` | `sessionId?` | `{ok:true,deleted:id}` |
| GET | `/api/documents/{id}/chunks` | `sessionId?,from=1,limit=5`；`from` 为片段序号，`limit` 1–50 | `DocumentChunks` |
| GET | `/api/knowledge/search` | `q,sessionId?,topK=10,documentIds?`；`topK` 1–50 | `RetrievedChunk[]`（文档 ID 在 `chunk.documentId`） |
| GET | `/api/knowledge/stats` | — | `KnowledgeStats` |
| POST | `/api/knowledge/embed-pending` | `{limit?}`，默认 64，范围 1–256 | `{embedded:number}`，本批写入本地嵌入的条数 |
| POST | `/api/knowledge/cleanup` | — | `KnowledgeJob`；清理排队，由后台执行 |
| GET | `/api/memory/{id}/links` | `sessionId?,projectRef?` | `MemoryLink[]` |
| POST | `/api/memory/links` | `sessionId?,projectRef?`；`{fromMemoryId,toMemoryId,kind}` | `MemoryLink`；重复关系幂等 |
| DELETE | `/api/memory/links/{id}` | `sessionId?,projectRef?` | `{ok:true,deleted:id}` |
| GET | `/api/memory/{id}/neighbors` | `sessionId?,projectRef?,depth=1`；`depth` 1–5 | `MemoryNeighbor[]`，按最短深度去重，最多 200 项 |

上传文件时标题默认用文件名，格式可用 `md`、`txt`、`pdf` 或 `docx` 显式指定，省略时按扩展名推断；纯文本默认为 `txt`。`keepContent` 默认 `false`，`sourceUrl` 仅标记网页来源，服务不会请求该 URL。上传体上限为 65 MiB（含 multipart 开销），单文档还受 `settings.knowledge.maxDocumentBytes` 与 64 MiB 硬上限约束；超限或无效表单返回 `400 bad_request`。远程嵌入沿用知识服务里的启用和来源授权判定，默认离线。

```bash
curl -sS -H "Authorization: Bearer $TOKEN" \
  -F 'title=数据库回归笔记' -F 'text=数据库按确定性检查点恢复。' "$BASE/api/documents"

curl -sS -G -H "Authorization: Bearer $TOKEN" \
  --data-urlencode 'q=检查点' --data-urlencode "documentIds=$DOCUMENT_ID" "$BASE/api/knowledge/search"

curl -sS -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d "{\"fromMemoryId\":\"$MEMORY_A\",\"toMemoryId\":\"$MEMORY_B\",\"kind\":\"supports\"}" \
  "$BASE/api/memory/links"
```

```ts
type DocumentStatus = "pending" | "parsing" | "embedding" | "ready" | "degraded" | "failed" | "deleted";
type Document = {
  id: string; sessionId: string | null; name: string; format: "md" | "txt" | "pdf" | "docx";
  source: "upload" | "workspace_file" | "pasted_text" | "web_page";
  sizeBytes: number; contentHash: string; parserVersion: string; status: DocumentStatus;
  totalChunks: number; indexedChunks: number; errorCode: string | null; errorMessage: string | null;
  createdAt: string; updatedAt: string;
};
type Chunk = {
  id: string; documentId: string; ordinal: number; text: string; tokenEstimate: number;
  page: number | null; headingPath: string[] | null; paragraphStart: number; paragraphEnd: number;
  createdAt: string; updatedAt: string;
};
type DocumentChunks = { documentId: string; documentTitle: string; from: number; nextFrom: number | null; chunks: Chunk[] };
type RetrievedChunk = { chunk: Chunk; score: number; method: "keyword" | "vector" | "hybrid" };
type KnowledgeStats = {
  documentCount: number; chunkCount: number; embeddingCount: number; queueLength: number;
  embeddingDimensions: Record<string, number>; documentStatuses: Record<string, number>; jobStatuses: Record<string, number>;
};
type KnowledgeJob = {
  id: string; documentId: string | null; kind: "ingest" | "reindex";
  status: "queued" | "running" | "done" | "failed" | "canceled";
  targetSpace: string; attempts: number; availableAt: string; progressDone: number;
  progressTotal: number | null; cursor: string | null;
  errorCode: string | null; errorMessage: string | null; createdAt: string; updatedAt: string;
};
type MemoryLink = {
  id: string; fromMemoryId: string; toMemoryId: string;
  kind: "related" | "supports" | "supersedes" | "duplicate"; origin: "manual" | "auto";
  weight: number; createdAt: string; updatedAt: string;
};
type MemoryNeighbor = { memory: MemoryItem; depth: number; via: MemoryLink };
```

## 成本与可靠性

以下接口需要 `Authorization: Bearer <token>`。成功响应为 HTTP 200；错误返回 `{error,code,detail}`。省略可分页列表的 `limit` 时默认 50，上限 200；Trace 列表例外，上限 100。路由规则、提供商健康、模板列表和绑定列表支持 `offset`（默认 0）；尝试账本只支持 `limit`，Trace 使用游标而非 `offset`。预算按固定作用域返回，无分页。

### 路由、预算与尝试账本

| 方法与路径 | 请求或查询 | 200 响应 |
| --- | --- | --- |
| `GET /api/routing-rules` | `limit?`, `offset?` | 排序后的 `RoutingRule[]` |
| `POST /api/routing-rules` | 规则字段（不含 `id` 和时间），`strategy.primary` 指定 `providerId`、`modelId` | 新建 `RoutingRule` |
| `GET /api/routing-rules/{id}` | — | `RoutingRule`；不存在为 404 |
| `PATCH /api/routing-rules/{id}` | 部分规则字段；标签和策略整组替换；可空字段传 `null` 清除 | 更新后的 `RoutingRule` |
| `DELETE /api/routing-rules/{id}` | — | `{ok,deleted}` |
| `POST /api/routing-rules/resolve` | `{sessionId?,personaId?,taskTags?,inputTokens?}` | `{rule,candidates,toolLoop,finalAnswer}`；只读预览，不做预算准入、健康探针或模型请求 |
| `GET /api/budgets` | `sessionId?` | `{items:BudgetView[]}`；不指定会话时只返回日、月预算 |
| `PUT /api/budgets/{scope}` | `{sessionId?,enabled?,limitUsd?,limitTokens?,warnPercent?,action?}`；`session` 必须带 `sessionId` | `BudgetView`；作用域和会话唯一，重复写入保留 ID；至少提供一种上限 |
| `GET /api/provider-health` | `limit?`, `offset?` | `ProviderHealth[]`（仅有健康记录的提供商） |
| `POST /api/provider-health/{providerId}/recover` | 无请求体 | `ProviderHealth`；仅将目标提供商已到期的 `open` 转 `halfOpen`，不干预活跃探针 |
| `GET /api/attempts` | `sessionId?`, `turnId?`, `limit?` | `AttemptRecord[]`，按创建时间、ID 倒序 |
| `GET /api/attempts/{id}` | — | `AttemptRecord`，精确 ID 查询 |

### Prompt 模板与绑定

| 方法与路径 | 请求或查询 | 200 响应 |
| --- | --- | --- |
| `GET /api/prompt-templates` | `name?`, `limit?`, `offset?` | `{versions,releases}`；模板元数据不含 `content`，发布指针按本页出现的名称返回 |
| `POST /api/prompt-templates` | `{name,content,variables?}` | `PromptTemplate`；服务端分配版本，初始为草稿（`enabled:false`） |
| `GET /api/prompt-templates/{name}/{version}` | 版本为正整数 | `PromptTemplate`（含 `content`） |
| `PATCH /api/prompt-templates/{name}/{version}` | `{enabled}` | `PromptTemplate`；被发布或绑定引用的版本不可禁用，返回 409 |
| `PUT /api/prompt-templates/{name}/release` | `{stableVersion,canaryVersion?,canaryPercent?,expectedRevision}` | `PromptRelease`；首次发布传 `expectedRevision:0`，以后使用上次返回的 `revision`；冲突返回 409 |
| `GET /api/prompt-templates/{name}/diff` | `from`, `to`（正整数版本） | `{hunks,variablesAdded,variablesRemoved,variablesChanged}`；变量数组为名称，`hunks` 含 `header` 与 `lines` |
| `POST /api/prompt-templates/preview` | `{name,version,sessionId?,vars?}` | `{rendered}`；可预览草稿，不写入模板、绑定或会话 |
| `GET /api/prompt-bindings` | `scope?`, `id?`, `limit?`, `offset?`；前两个参数成对提供 | `PromptBinding[]` |
| `PUT /api/prompt-bindings/{scope}/{id}` | `{templateName,version?,vars?}`；不指定版本则跟随发布指针 | `PromptBinding` |
| `DELETE /api/prompt-bindings/{scope}/{id}` | `id` 是会话或人设 ID | `{ok,deleted}`；`deleted` 是绑定 ID |

模板校验失败返回 400 `prompt_invalid`，包括未声明变量或参数值与变量类型不符。`vars` 不可覆盖 `session_id`、`persona_name`、`today`、`timezone` 等系统变量。

### Trace、可靠性报表与维护

| 方法与路径 | 请求或查询 | 200 响应 |
| --- | --- | --- |
| `GET /api/traces` | `sessionId?`, `status?`, `from?`, `to?`, `cursor?`, `limit?` | `{items:TraceSummary[],nextCursor:string\|null}` |
| `GET /api/traces/{id}` | — | `{trace,spans,attempts}`；尝试按同一回合查找，最多 200 条；缺失 Trace 为 404 |
| `GET /api/stats/reliability` | `days?=7`（1–30），`top?=10`（1–50），`sessionId?` | `{window,providers,turns,budgets,queue,slowTraces}` |
| `POST /api/maintenance/purge` | 无请求体 | `{traces,inflight,health}`；本操作只清理 Trace，后两项为 0 |
| `POST /api/maintenance/recover` | 无请求体 | `{traces,inflight,health}`；分别计数孤立 Trace、账本遗留项和到期熔断；存在进行中的 HTTP 对话时返回 409 |

Trace 按 `createdAt`、`id` 倒序；`from` 含、`to` 不含（ISO 8601 UTC），查询最早为最近 30 天。游标是无填充 base64url 编码的 JSON `{createdAt,id}`；无下一页时为 `null`。调整过滤条件应清空游标。清理保留策略为 30 天/10 万条，每次最多删除 500 条已终止 Trace，不删除进行中的回合。

报表 `turns` 按窗口内有尝试记录的回合聚合：`total`、`completed`（样本内尝试均已结算）、`successes`（已完成且至少一次成功）、`successRate`（0–1，无分母为 `null`）、`averageRetries`、`averageAttempts`、`byModel`（`providerId,modelId,attempts,tokens,costMicrousd`）。`providers` 每项含 `providerId,health,attempts,successes,failures,retries`。最多读最近 1,000 条匹配尝试，`window.partial=true` 表示可能截断。`slowTraces` 取同窗口、同会话筛选下有耗时的已完成 Trace；`queue` 当前是 `{queued:0,capacity:null,note:"队列限制尚未启用"}`。

### 字段单位与枚举

| 字段或类型 | 单位或可选值 |
| --- | --- |
| `*Microusd`, `costMicrousd` | 整数 micro-USD；`1 USD = 1_000_000` micro-USD |
| `limitUsd` | USD 数字，非负，最多六位小数；写入时转为整数 micro-USD |
| `*Tokens`, `tokens` | 整数 token 数 |
| `canaryPercent` | 整数 percent，0–100；未配置金丝雀时为 0 |
| `warnPercent` | 整数 percent，1–99，默认 80 |
| `percentMicrousd`, `percentTokens` | 预算使用率，百分数（100 表示用满，超支可超过 100）；不可计算时为 `null` |
| `createdAt`, `updatedAt`, `finishedAt`, `from`, `to` | ISO 8601 UTC 时间 |
| `durationMs`, `startOffsetMs` | 持续时间及相对于 Trace 起点的偏移，整数毫秒 |
| `lastFailureAtMs`, `openUntilMs` | Store 健康 DTO 的 Unix 时间戳，毫秒；缺失为 `null` |
| 预算 `scope` / `action` | `day`, `month`, `session` / `block`, `downgrade`, `warn` |
| 熔断 `state` | `closed`, `open`, `halfOpen` |
| Prompt 变量 `kind` / 绑定 `scope` | `string`, `integer`, `boolean` / `personas`, `sessions` |
| Trace `status` | `queued`, `running`, `complete`, `error`, `canceled`, `degraded`；Span `status` 为自由文本 |
| 尝试 `phaseState` / `billSource` | `reserved`, `dispatched`, `settled` / `reported`, `estimated`, `notBilled`（或 `null`）；`phase`、`outcome` 为文本 |
| diff 行 `kind` | `context`, `added`, `removed` |

预算 `spent*` 采用 Store 的占用口径：已结算用量，加未结算尝试中「预留值与已知用量」的较大者。Store 尚无独立预留/估算汇总，`reservedMicrousd`、`reservedTokens`、`accountingSince`、`estimated` 为 `null`，不是零值。`window` 和 `windowKey` 同义，为 UTC 日/月或会话 ID。

### TypeScript 类型

```typescript
type Maybe<T> = T | null;
type ISO8601 = string;
type Json = null | string | boolean | number | Json[] | { [key: string]: Json };
interface Timestamped { createdAt: ISO8601; updatedAt: ISO8601 }
interface ModelRef { providerId: string; modelId: string }
interface CandidateChain { primary: ModelRef; fallbacks: ModelRef[] }
interface RoutingStrategy extends CandidateChain {
  toolLoop: Maybe<CandidateChain>; finalAnswer: Maybe<CandidateChain>;
}
interface RoutingRule extends Timestamped {
  id: string; name: string; enabled: boolean; priority: number;
  sessionId: Maybe<string>; personaId: Maybe<string>; taskTags: string[];
  minInputTokens: Maybe<number>; maxInputTokens: Maybe<number>;
  maxAttemptMicrousd: Maybe<number>; strategy: RoutingStrategy;
}
type BudgetScope = 'day' | 'month' | 'session';
type BudgetAction = 'block' | 'downgrade' | 'warn';
interface Budget extends Timestamped {
  id: string; scope: BudgetScope; sessionId: Maybe<string>; enabled: boolean;
  limitMicrousd: Maybe<number>; limitTokens: Maybe<number>;
  warnPercent: number; action: BudgetAction;
}
interface BudgetStatus {
  scope: BudgetScope; window: string; limitMicrousd: Maybe<number>; limitTokens: Maybe<number>;
  spentMicrousd: number; spentTokens: number; percentMicrousd: Maybe<number>;
  percentTokens: Maybe<number>; action: BudgetAction; exceeded: boolean; warn: boolean;
}
interface BudgetView extends BudgetStatus {
  id: Maybe<string>; sessionId: Maybe<string>; enabled: boolean; windowKey: string;
  warnPercent: number; reservedMicrousd: Maybe<number>; reservedTokens: Maybe<number>;
  accountingSince: Maybe<ISO8601>; estimated: Maybe<boolean>; note: string;
}
interface ProviderHealth extends Timestamped {
  providerId: string; state: 'closed' | 'open' | 'halfOpen'; generation: number;
  consecutiveFailures: number; lastFailureAtMs: Maybe<number>; openUntilMs: Maybe<number>;
  probeAttemptId: Maybe<string>;
}
interface PromptVariable { name: string; kind: 'string' | 'integer' | 'boolean'; required: boolean; default: Maybe<string> }
interface PromptTemplate extends Timestamped {
  name: string; version: number; content: string; variables: PromptVariable[]; enabled: boolean;
}
type PromptTemplateMeta = Omit<PromptTemplate, 'content'>;
interface PromptRelease {
  name: string; stableVersion: number; canaryVersion: Maybe<number>; canaryPercent: number; revision: number;
}
interface PromptBinding extends Timestamped {
  id: string; sessionId: Maybe<string>; personaId: Maybe<string>;
  templateName: string; version: Maybe<number>; vars: Record<string, Json>;
}
type TraceStatus = 'queued' | 'running' | 'complete' | 'error' | 'canceled' | 'degraded';
interface TraceSummary extends Timestamped {
  id: string; sessionId: string; status: TraceStatus; detailKept: boolean;
  durationMs: Maybe<number>; errorCode: Maybe<string>; summary: Json; finishedAt: Maybe<ISO8601>;
}
interface TraceSpan extends Timestamped {
  id: string; traceId: string; parentId: Maybe<string>; name: string;
  startOffsetMs: number; durationMs: number; status: string; attrs: Json;
}
interface AttemptRecord extends Timestamped {
  id: string; turnId: Maybe<string>; sessionId: string; providerId: string; modelId: string;
  step: number; phase: string; retryOf: Maybe<string>; phaseState: 'reserved' | 'dispatched' | 'settled';
  billSource: Maybe<'reported' | 'estimated' | 'notBilled'>;
  usage: Json; quote: Json; outcome: Maybe<string>; errorCode: Maybe<string>;
  dayKey: string; monthKey: string; reservedTokens: number; reservedMicrousd: number;
  usedTokens: number; usedMicrousd: number;
}
```

### curl 实测

所有下列响应片段来自隔离数据目录真实服务；请求携带 `Authorization: Bearer <token>`，写入 JSON 时加 `Content-Type: application/json`。对较大的响应，下表只保留部分实际字段。

| 实测请求 | HTTP | JSON 片段 |
| --- | --- | --- |
| `POST /api/routing-rules` | 200 | `{"id":"route_e50c204f184f4c7ebdbbace8a465bbfd","name":"Cost smoke","priority":10,"strategy":{"primary":{"providerId":"prov_mock","modelId":"lumen-mock"},"fallbacks":[],"toolLoop":null,"finalAnswer":null}}` |
| `PATCH /api/routing-rules/route_e50c204f184f4c7ebdbbace8a465bbfd` | 200 | `{"id":"route_e50c204f184f4c7ebdbbace8a465bbfd","priority":11}` |
| `POST /api/routing-rules/resolve` | 200 | `{"candidates":[{"providerId":"prov_mock","modelId":"lumen-mock"}],"toolLoop":null,"finalAnswer":null}` |
| `GET /api/routing-rules/route_e50c204f184f4c7ebdbbace8a465bbfd` | 404 | `{"error":"未知的路由规则：route_e50c204f184f4c7ebdbbace8a465bbfd","code":"not_found","detail":null}` |
| `PUT /api/budgets/session` | 200 | `{"scope":"session","limitMicrousd":1250000,"limitTokens":100000,"spentTokens":0,"reservedMicrousd":null}` |
| `POST /api/prompt-templates` | 200 | `{"name":"cost-smoke","version":1,"enabled":false,"variables":[{"name":"who","kind":"string","required":true,"default":null}]}` |
| `PATCH /api/prompt-templates/cost-smoke/2` | 200 | `{"name":"cost-smoke","version":2,"enabled":true}` |
| `PUT /api/prompt-templates/cost-smoke/release` | 200 | `{"name":"cost-smoke","stableVersion":2,"revision":1}` |
| `PUT /api/prompt-templates/cost-smoke/release` | 409 | `{"error":"模板发布 revision 不匹配","code":"conflict","detail":null}` |
| `GET /api/prompt-templates/cost-smoke/diff?from=1&to=2` | 200 | `{"hunks":[{"header":"@@ -1 +1 @@","lines":[{"kind":"removed","text":"Hi {{who}}"},{"kind":"added","text":"Hello {{who}}"}]}]}` |
| `POST /api/prompt-templates/preview` | 200 | `{"rendered":"Hello 世界"}` |
| `PUT /api/prompt-bindings/sessions/s_c8aba411373d44d2841e57d3fb2fd21e` | 200 | `{"id":"pbind_3b7dc193b899411f9cb3c83afe43dc3e","templateName":"cost-smoke","version":null,"vars":{"who":"世界"}}` |
| `DELETE /api/prompt-bindings/sessions/s_c8aba411373d44d2841e57d3fb2fd21e` | 200 | `{"ok":true,"deleted":"pbind_3b7dc193b899411f9cb3c83afe43dc3e"}` |
| `GET /api/traces?sessionId=s_c8aba411373d44d2841e57d3fb2fd21e` | 200 | `{"nextCursor":null,"items":[{"id":"218f89b296b444718c4a76967fe1c74b","status":"complete","durationMs":943}]}` |
| `GET /api/traces/218f89b296b444718c4a76967fe1c74b` | 200 | `{"trace":{"id":"218f89b296b444718c4a76967fe1c74b","status":"complete"},"spans":[{"name":"route","startOffsetMs":11}],"attempts":[{"id":"f223e17dd3c645448cee698a825e97f4","phaseState":"settled"}]}` |
| `GET /api/traces?status=unknown` | 400 | `{"error":"status 须为 queued、running、complete、error、canceled 或 degraded","code":"bad_request","detail":null}` |
| `GET /api/attempts/f223e17dd3c645448cee698a825e97f4` | 200 | `{"id":"f223e17dd3c645448cee698a825e97f4","phaseState":"settled","billSource":"reported","outcome":"ok","usedTokens":2971,"usedMicrousd":0}` |
| `POST /api/provider-health/prov_mock/recover` | 200 | `{"providerId":"prov_mock","state":"closed","consecutiveFailures":0}` |
| `GET /api/stats/reliability?days=7&top=10&sessionId=s_c8aba411373d44d2841e57d3fb2fd21e` | 200 | `{"turns":{"averageAttempts":1.0,"averageRetries":0.0,"byModel":[{"attempts":1,"costMicrousd":0,"modelId":"lumen-mock","providerId":"prov_mock","tokens":2971}],"completed":1,"successRate":1.0,"successes":1,"total":1}}` |
| `POST /api/maintenance/purge` | 200 | `{"traces":0,"inflight":0,"health":0}` |
| `POST /api/maintenance/recover` | 200 | `{"traces":0,"inflight":0,"health":0}` |

## 体检（Doctor）

`GET /api/doctor` 需要令牌，只读。它不是「实例整体怎么样」的另一个版本（那是 `GET /api/diagnostics`：体积大、逐项脱敏的诊断包），而是回答**「现在为什么不对劲」**：固定十五项检查，每项一句结论 + 一条可复制的 hint；其中第 3 项 `schedules.failing` 只在真有「最近一轮失败、且仍然启用」的定时任务时出现，第 15 项 `schedules.empty-streak` 只在真有「最近几轮一条产出都没有」的任务时出现（都没有时整行不出现，理由见下）；技能库里一旦有技能，再多两项按需检查 `skills.thin-description`（第 16 项）与 `skills.idle`（第 17 项，见下）。CLI 的 `lumen doctor [--json]` 打的是**同一个函数产出的同一份报告**（`crates/lumen-api/src/routes/doctor.rs::report`），所以页面上看到什么、命令行就打印什么。

CLI 多一个 `lumen doctor --fix [--dry-run]`：报告与上面逐字段相同，只在顶层多一个 `fixes` 数组，列出**只做三件安全动作**的结果（建 `<dataDir>/exports/`、清超龄 `.tmp`、修剪 90 天前的按天台账，见下文）。**端点不提供修复**，`GET /api/doctor` 永远只读。

每个 `checks[]` 还带一个布尔 `fixable`：`false` = **只报告、`--fix` 不碰它**，`--fix` 只多打一行 `跳过（需人工确认）：<id>`，一个字节都不改。目前 `fixable: false` 的是七项：`data.dir-fs`（把数据目录搬到本地盘不是在报告里能做完的事）、`schedules.failing`（失败的是**用户的**任务：要不要继续跑、要不要先停用，只有用户知道）、`schedules.empty-streak`（要改的是提示词与步数预算，那是用户的意图本身）、两项会话引用体检（`sessions.preset-missing` / `sessions.skill-missing`）与两项技能体检（`skills.thin-description` / `skills.idle`）——后两者的「修」是改一句人写的话、或在「删技能」和「补说明 + 加白名单」之间二选一，没有可以自动做的安全动作（体检不替人删技能，同理也不替人动任务、改提示词）。

另有一个**可缺省**的字符串 `remedy`：`fixable` 回答「`--fix` 做不做」，`remedy` 回答「人按哪里就能好」。它比 `hint` 严得多——`hint` 每项都有（解释问题在哪），`remedy` 只在真存在一个「知道按哪儿、按一下就能收敛」的动作时才写，所以现在**只有 `schedules.failing`、`schedules.empty-streak`、那两项会话引用体检与 `skills.thin-description` / `skills.idle` 在非 `ok` 时**带它，其余各项一律不出现这个键（不是 `null`，与 `fixes` 同一个风格：缺键 = 没有）。

```json
{"checks":[{"id":"data-dir","level":"ok","title":"数据目录可写","detail":"写入并删除探针文件成功","hint":"数据目录可写，不用做什么。","facts":{"dir":"…","exists":true,"removed":true},"fixable":true}],"summary":{"ok":11,"warn":1,"fail":0},"generatedAt":"2026-12-01T04:01:27Z","version":"0.73.0"}
```

`summary` 三项相加恒等于 `checks.len()`；`checks` 顺序固定为下表顺序，`id` 是契约（可以按 id 做断言、做前端折叠），`title/detail/hint` 是给人看的，允许改文案。

### 等级语义（写死的三条）

| level | 含义 | 例子 |
| --- | --- | --- |
| `fail` | 现在就坏了，用户已经在受损 | 数据目录写不进；`PRAGMA user_version` 与程序 `SCHEMA_VERSION` 不符；有插件加载 panic |
| `warn` | 能用，但有坑 | 插件申请了 `http` 却未授权；WAL 涨到几百 MB；没做过备份；代理配了但没生效 |
| `ok` | 没事 | 探针写入成功、锁心跳新鲜、库版本自洽 |

**不许**把 warn 当 fail 用（用户没在受损），也**不许**为了页面好看把 warn 压成 ok（坑还在）。

### 十五项检查

| id | 结论来自 | `facts` 关键字段 |
| --- | --- | --- |
| `data-dir` | 往 `<dataDir>` 写 `.doctor-<pid>-<nanos>.tmp` 再删掉 | `dir`,`exists`,`removed` |
| `data.dir-fs` | 读 `/proc/self/mountinfo`，按**最长前缀**找 `<dataDir>` 所在挂载点的 fstype（解 `\040` / `\011` / `\012` / `\134` 转义）；`nfs` / `nfs4` / `cifs` / `smb3` / `smbfs` / `9p` / `fuse.*` → **warn**（`flock` 在这类文件系统上可能不互斥，独占锁的保证变弱），其余 → ok。非 Linux 不读 mountinfo，`fstype` 记 `unknown`、恒 ok。**只报告，`fixable: false`** | `dir`,`fstype`,`network`,`platform` |
| `schedules.failing` | **按需项**：`session_schedules` 里 `last_error` 非空且 `enabled = 1` 的任务（`Store::failing_session_schedules`，`ORDER BY updated_at DESC, id ASC`）；**禁用的不算**（用户已经手动关了，那不是「一直在报错」）。1~2 条 → `warn`，≥3 条 → `fail`（每条都在每个 tick 里重试，token 与配额照烧，而用户以为它在干活）；一条都没有时**不出现这一项**。**只报告，`fixable: false`**，非 `ok` 时带 `remedy` | `failing`,`items[]{id,name,sessionId,error}` |
| `instance-lock` | 解析 `<dataDir>/lumen.lock`：pid 是不是本进程 / 进程是否还在 / 心跳是否 <5 分钟 | `holderPid`,`holderAlive`,`heldByThisProcess`,`heartbeatAt`,`heartbeatAgeSecs` |
| `database` | `PRAGMA user_version` 对 `SCHEMA_VERSION`、`PRAGMA quick_check`、WAL 体积 | `schemaVersion`,`expectedSchemaVersion`,`quickCheck`,`walBytes` |
| `plugins` | 库里那份 `plugins.status`（**不重扫**）：`blocked` / `error` / `last_crash` / 缺依赖，每类最多列 5 条 | `installed`,`loaded`,`blocked[]`,`error[]`,`disabled[]`,`crashes[]`,`missingDependencies[]` |
| `plugin-grants` | 清单声明了 `http` 但库里没有任何授权记录（读 `list_grants`，不触发自动授权） | `httpRequested`,`httpGranted[]`,`httpPending[]` |
| `providers` | 启用中的 chat 提供商、空 `apiKey`、`http://` 明文 baseURL、默认 id 是否真存在 | `providers`,`chatProviders`,`missingApiKey[]`,`insecureBaseUrl[]`,`defaultProviderId`,`defaultProviderUsable` |
| `network` | 只报配置：`usesProxy`、显式代理、环境变量代理（**不探网**） | `proxy`,`usesProxy`,`envProxy`,`description` |
| `disk` | `dataDir` / `lumen.db` / `workspace/` 的体积（>2 GiB 给 warn），**不量 `target/`** | `dataDirBytes`,`databaseBytes`,`workspaceBytes` |
| `backup` | `<dataDir>/exports/` 下的 bundle，最近一份是否 ≤7 天 | `exports`,`bundles`,`latest`,`latestAgeDays` |
| `upgrade` | `plugins.autoUpgrade`：开着 + `trustRequired` + 没有任何信任公钥 = 这个策略装不了任何东西；`detail` 末尾追加一条定期检查事实：`每 N 小时自动检查（上次 …）` 或 `未开启自动检查`（只读快照，体检**不触发**检查） | `enabled`,`channel`,`trustRequired`,`trustedKeys`,`checkEveryHours`,`lastCheckedAt`,`nextCheckAt` |
| `sessions.preset-missing` | 会话 `meta.presetId` 在 `agent_presets` 里查不到（预设被删 / 导入丢了）；1~4 个会话 → warn，≥5 → fail。**只报告，`fixable: false`**，非 `ok` 时带 `remedy` | `sessions`,`missingSessions`,`groups`,`presets[]{id,name,sessions}` |
| `sessions.skill-missing` | 会话 `meta.skills` 里有磁盘上不存在的技能（`<dataDir>/skills/<name>/SKILL.md` 不在，或名字本身不合法）；阈值同上。**只报告，`fixable: false`**，非 `ok` 时带 `remedy` | `sessions`,`missingSessions`,`groups`,`skills[]{id,name,sessions}` |
| `schedules.empty-streak` | **按需项**：`Store::empty_streaks()`——最近 5 轮（`EMPTY_STREAK_WINDOW`）里 `outcome = 'ok'` 为 0、且至少有 3 条（`EMPTY_STREAK_MIN_RUNS`）的 `enabled = 1` 任务；按 `runs DESC, name ASC` 排序。1~2 个 → `warn`，≥3 个 → `fail`（每个都在烧 token 且不会自己好）；一条都没有时**不出现这一项**。**只报告，`fixable: false`**，非 `ok` 时带 `remedy` | `streaks`,`items[]{id,name,sessionId,runs,lastStopReason,lastRanAt,lastError}` |
| `skills.thin-description` | **按需项**：`<dataDir>/skills/` 下每个 `SKILL.md` 的 `description`（缺省回落正文首行）`trim` 后按字符数 < 12；技能库为空时**不出现这一项**。最多 `warn`（描述短不阻止使用），**只报告，`fixable: false`**，非 `ok` 时带 `remedy` | `skills`,`thin`,`threshold`,`items[]{name,chars}` |
| `skills.idle` | **按需项**：最近 7 天的技能台账（`Store::skill_usage(7)`）里 `picked`/`searched`/`read`/`blocked` 四列全 0 的技能（`items` 只含有事件的技能，所以是拿 `SkillStore::list()` 全量减掉露过面的名字）；1~4 个 → `warn`，≥5 → `fail`；技能库为空时**不出现这一项**。**只报告，`fixable: false`**，非 `ok` 时带 `remedy` | `skills`,`idle`,`days`,`since`,`ledgerSkills`,`items[]{name}` |

### 两条会话引用体检怎么计数

两项都只读**一次** `sessions` 表（`Store::list_session_refs`，一条 `SELECT id, meta`，含归档会话与队友内部会话）和**一次** `agent_presets` 表，其余全在内存里分组——几千条会话也是毫秒级，不存在「每个会话查一次预设」的 N+1。

- **计数按会话**：判定等级用的是「有悬空引用的会话数」，不是「悬空引用的条数」。一个会话写了 3 个已经不存在的技能，仍算 1。
- **展示按目标聚合**：`detail` 形如 `3 个会话引用了已删除的预设：深度研究（2）、临时（1）`——按引用数降序，同数按名字升序；名字撞车（两个不同 `presetId` 的 `meta.presetName` 相同）时补 `·` + id 尾 6 位兜底区分（`深度研究·ab12cd（2）`）；最多列 5 个目标，多了以 `等 N 个` 收尾。
- **预设名从会话侧取**：预设那一行已经不存在了，名字只能来自会话的 `meta.presetName`；老会话没写这个名字，就退回显示 `meta.presetId`。
- `meta` 不是对象、`meta.skills` 不是数组、数组里不是字符串——一律当「没写」，不猜也不报错；技能白名单里同一个名字写两遍只算一次。
- 全一致时两项都是 `ok`（`detail` 写「N 个会话的 … 都能查到」），不会因为「没有会话」就报 warn。

### 定时任务失败体检（`schedules.failing`）

0.96.0 加的第三项检查，回答的是「我明明设了定时任务，它到底在干活吗」。`session_schedules.last_error` 由执行记账写：每一轮 tick 成功就清回 `NULL`，失败就留一句摘要（`provider 401：invalid api key`、`模型超时`…）。所以「`last_error` 非空」= **最近一轮是失败的**，不是「历史上失败过」。

- **只读一次库**：`Store::failing_session_schedules(limit)`，一条 `SELECT … WHERE last_error IS NOT NULL AND last_error <> '' AND enabled = 1 ORDER BY updated_at DESC, id ASC LIMIT ?`（`limit` 夹在 `1..=200`）。不在内存里过滤，也不会为每条任务多查一次。
- **禁用的不算**：用户已经手动关掉的，是「我知道它坏了、先停了」——那已经不是问题。把它们算进来，体检会一直红着，用户只能学会无视这一项。
- **`last_error` 是空串也不算**：迁移与老数据里可能存过 `''`，那与 `NULL` 同义。
- **等级**：1~2 条 → `warn`（有坑，但还能修），≥3 条 → `fail`——不是为了吓人，而是这时候**每条任务每个 tick 都在重试**：烧 token、烧配额、可能一直在撞同一个 401，而用户以为它在干活。修好之前 `lumen schedule run <id>` 手动排一次比等 tick 更省。
- **`detail` 列前 5 个**：`名字（错误前 60 字）`，多了以 `等 N 个` 收尾（与两项会话引用体检同一套 `TOP_N` 口径）；`facts.items` 与 `detail` 同一批，也是前 5 条。
- **一条都没有时不出这一项**：与 `skills.thin-description` / `skills.idle` 同策略——「没有失败任务」不是缺陷，给一条「0 条任务失败」只会教人忽略体检。注意 `summary` 三项相加仍恒等于 `checks.len()`，缺项时总数也跟着少一。
- **`fixable: false`**：`--fix` 不碰用户的表。`remedy` 给的是两条路：修好提供商/网络后 `lumen schedule run <id>` 先手动排一次，或者「不想再跑就先停用」（`PATCH {"enabled": false}`）。
- **命令行一半**：`lumen schedule list --failing` 查的是同一个 store 方法，人读输出末尾补一行 `N 条一直在失败（修好后 lumen schedule run <id> 先手动排一次）`。

### 连续空产出体检（`schedules.empty-streak`）

0.101.0 加的第 15 项，回答的是「它每一轮都成功结束了，可到底产出了什么」。`schedules.failing` 看的是 `last_error`（最近一轮**挂了**），这一项看的是运行历史里的 `outcome`（最近几轮**有没有真产出**）——模型把步数全花在调工具上、或者反复重试同一个动作时，任务每轮都"正常结束"，`last_error` 是空的，只有成排的 `empty` 能说明问题。

- **判定在一条 SQL 里**：`Store::empty_streaks()` 用 `ROW_NUMBER() OVER (PARTITION BY schedule_id ORDER BY ran_at DESC, id DESC)` 给每个任务取最近 5 轮（`EMPTY_STREAK_WINDOW = 5`），这些记录里 `outcome = 'ok'` 的条数为 0、且总条数 ≥ 3（`EMPTY_STREAK_MIN_RUNS = 3`）才算；按 `runs DESC, name ASC` 排序。不做「每个任务查一次历史」的 N+1。
- **只看 `enabled = 1`**：停用的任务不该刷屏，理由同 `schedules.failing`。
- **只认 `outcome`，不认 `stop_reason`**：`outcome` 是「这一轮有没有产出」的持久事实，每一行都有值；`stop_reason` 只是解释成因的诊断标签，0.99.0 之前的老行是 `NULL`，而且 `text` / `tools` / `max_steps` 各自语义不同。拿标签当判据会把老记录误判成「没产出」。
- **`error` 不算空产出**：失败轮次在窗口里当然算「非 ok」，但它的病因是失败（`schedules.failing` 管），这一项的 `hint` 专门提醒别混；`detail` 里照实标「出错」，不假装是「调完工具没总结」。
- **等级**：1~2 个 → `warn`；≥3 个 → `fail`——每个任务每个 tick 都照扣 token，而且「连着几轮一条 ok 都没有」不会自己好。
- **`detail` 列前 5 个**：`名字（连续 N 轮无产出 · 停在 <停因中文短标签>）`，超过 5 个补 `等 M 个`（M 是**总数**）；`facts.items` 与 `detail` 同一批，带 `runs`、`lastStopReason`、`lastRanAt`、`lastError`。
- **一条都没有时不出这一项**（同 `schedules.failing`，`summary` 三项相加仍恒等于 `checks.len()`）。
- **`fixable: false`**：要改的是提示词 / 步数预算，`--fix` 不替人改用户的任务。`remedy` 指向 `lumen schedule runs <id>`：先看它最近几轮停在哪儿，改完提示词再 `lumen schedule run <id>` 手动排一次。

```json
{"id":"schedules.empty-streak","level":"warn","title":"定时任务连续空产出",
 "detail":"1 个启用的定时任务最近 5 轮里一条产出都没有（至少 3 轮；每轮都照扣 token，而且不会自己好）：晨报（连续 3 轮无产出 · 停在 调完工具没总结）",
 "hint":"停因 `max_steps` → 调大设置的 `max_turn_steps`（或把任务拆小）；`tools` → 在提示词里要求先给结论、再调工具；`error` 不算空产出，那是失败，先按 `schedules.failing` 修。",
 "remedy":"用 `lumen schedule runs <id>` 看它最近几轮停在哪儿；改完提示词再 `lumen schedule run <id>` 手动排一次。",
 "facts":{"streaks":1,"items":[{"id":"sched_…","name":"晨报","sessionId":"ses_…","runs":3,"lastStopReason":"tools","lastRanAt":"2026-12-05T00:00:00.000Z","lastError":null}]},
 "fixable":false}
```

### 技能描述体检（`skills.thin-description`）

技能清单里只有名字和一句 `description`，模型就是靠这句话判断「什么时候该用它」。描述太短（`trim` 后不足 12 个字符）的技能会被挑中却读不到——它没有足够的信息让人（或模型）判断该不该用。这一项把这类技能**按字数排出来**，仅此而已。

- **字数是字段，不是让你自己数**：`SkillSummary.descriptionChars`（0.88.0）就是这个字符数，`thinDescription` 是它 `< 12` 的结果——两个字段出自**同一次** `trim`（`lumen_store::description_metrics`）。编辑器、CLI、接口一律读字段，不再各自 `chars().count()`：数一遍就是多一套口径，`list` 说 12 字而 `doctor` 说 thin 的那天，没人知道该信谁。
- **口径**：`trim` 后按**字符数**（`chars().count()`，一个汉字算 1），阈值 `THIN_DESCRIPTION_CHARS = 12`（`crates/lumen-store/src/skills.rs`）。不按词：中文没有空格，按词切会把「起草文档」当一个词，而它 4 字显然不够。不按显示宽度：全角半角混排时用户没法自己数。「描述为空」也走同一条回落规则（`description` 缺省时取正文首行），空串必然算 thin。
- **`SkillSummary.thinDescription`**：`GET /api/skills` 的每项、`GET /api/skills/{name}` 的 `summary`、`GET /api/skills/drafts` 的每项都带这个布尔（与同项的 `descriptionChars` 同源），由 store 在解析 frontmatter 时顺带算好（`list()` 不会为一个布尔多读一遍正文）。CLI 的 `lumen skill list --json` 与 HTTP 同名字段 `thinDescription`（0.84.0 起该命令的 JSON 已换成 `serde`，与 `SkillSummary` 逐字段对齐）；表格模式则在名字后紧跟一个 `~`，表尾汇总「N 个技能的描述不到 12 个字」，`thinCount` 只算**这一页**。
- **等级只到 `warn`**：描述短**不阻断使用**，技能照样注入、照样能读；它只是让模型难判断。所以它既不像 `sessions.skill-missing` 那样 1~4 warn / ≥5 fail 分级（那是「引用断了」，断得越多越接近坏掉；这里 5 个和 50 个短描述是同一类问题，升级成 fail 只会逼人删技能），也不会在 `summary` 里出现 `fail`。
- **`fixable: false`**：能修的只有那句话本身，体检不代劳。`remedy` 指向 `lumen skill show <name>` 与 `docs/features/skills.md` 的「描述怎么写」。
- **技能库为空时不出这一项**：「没有技能」不是缺陷，给一条「0 个技能的描述太短」只会教人忽略体检。技能目录**读失败**时按既有风格记一条 `fail`（`读不出技能目录：<系统原话>`）。
- `detail` 按「字符数升序、同分名字升序」列前 5 个 `名字（K 字）`，多了以 `（还有 N 个）` 收尾；`facts.items` 与 `detail` 同一批。

```json
{"id":"skills.thin-description","level":"warn","title":"技能描述够不够模型挑",
 "detail":"3 个技能的描述太短（< 12 字），模型难判断何时该用：standup（2 字）、draft-doc（4 字）、ocr（7 字）",
 "hint":"描述写清「什么时候该用它」，至少 12 个字：先说什么场景触发，再说什么产出。",
 "remedy":"逐个 `lumen skill show <name>` 看一眼，改 description 后在 `/skills` 整篇写回；写法见 `docs/features/skills.md` 的「描述怎么写（12 字门槛的由来）」。这只是警告，不阻断使用。",
 "facts":{"skills":4,"thin":3,"threshold":12,"items":[{"name":"standup","chars":2},{"name":"draft-doc","chars":4},{"name":"ocr","chars":7}]},
 "fixable":false}
```

### 冷技能体检（`skills.idle`）

技能台账（`GET /api/skills/usage`，`Store::skill_usage(days)`）对每个技能记四列：`picked`（被挑进候选清单）、`searched`（出现在检索命中里）、`read`（被 `skill_read` 真读过）、`blocked`（本该进候选、却被白名单挡掉）。**四列在最近 7 天全是 0** 的技能叫「冷技能」：它既没被挑中、也没被搜到、也没被读过，连**挡掉**都没发生过——白名单里根本没提过它。换句话说，这个技能对模型完全不存在，大概率是一条废条目（描述写不到让人想起「什么时候该用它」）。

- **为什么必须用「全量 − 出现过」而不是去 `items` 里找全 0 的行**：`skill_usage` 的 `items` 是 `skill_usage_daily` 按 `skill` 聚合出来的，**没有事件就没有行**。一个冷技能在任何真实数据里都不会以一行 `picked = searched = read = blocked = 0` 的形式存在——那行数据意味着「有人给它记了一笔『什么都没发生』」，而写侧（`bump_skill_usage`）一次只加一列，从不写 0 增量。所以分母取磁盘上的技能库（`SkillStore::list()`，`<dataDir>/skills/*/SKILL.md`），台账只用来**减掉**已经露过面的名字：`冷 = list() 的名字 − items 里四列之和 > 0 的名字`。按 `items` 判，这一项永远报 0 个冷技能——那是最坏的一种谎报 `ok`。
- **窗口固定 7 天**：不跟页面上 1 / 7 / 30 天的开关走。窗口一旦可变，「昨天还 ok、今天 warn」就分不清是技能没人用了还是人把开关拨了；体检的结论要能跨天比较。
- **分档**：1~4 个 → `warn`；≥5 → `fail`（`SKILL_IDLE_WARN_MAX`）。一个悬空引用只是「那一个会话套不回原样」，而技能攒到 5 个没人用，说明库里躺的是一批模型挑不中、也搜不到的条目，值得当坏消息报。0 个 → `ok`（`detail` 写「7 天内每个技能都至少被看见过一次」）。
- **`detail`**：按名字升序列前 5 个（`a、b、c、d、e`），超过 5 个补 `等 N 个`（`N` 是**总数**，不是剩下的条数）。
- **`remedy` 语义**：只有两条路，且都得人来选——**删掉它**，或者**给它补一句能说明「什么时候该用」的描述并加进某个会话/预设的白名单**（先 `lumen skill show <name>` 看正文）。体检不替人删技能，也不替人编那句话，所以 `fixable: false`，`--fix` 只打一行 `跳过（需人工确认）：skills.idle`。
- **技能库为空时不出这一项**：与 `skills.thin-description` 同一条理由，「0 个技能的 0 个冷技能」没有任何可行动的信息，只会教人忽略体检。技能目录 / 台账**读失败**时按既有风格记一条 `fail`。

同一条判据在终端也有一份入口：`lumen skill idle [--days N] [--json]` 调的是同一个 `lumen_store::idle_skills`，只是**不截断到 5 个**（一次看全）、并且空库/没有库时打「还没有技能库」而不是报错（退出码 0，不建库）。

```json
{"id":"skills.idle","level":"warn","title":"有没有从没被看见的技能",
 "detail":"最近 7 天有 2 个技能一次都没被看见（没挑中、没搜到、没读过，也没被白名单挡过）：aa-idle-cold、release-notes",
 "hint":"先 `lumen skill show <name>` 看一眼正文：要么补一句「什么时候该用」并加进某个会话/预设的白名单，要么从 `<dataDir>/skills/<name>/` 删掉它。",
 "remedy":"删掉它，或给它补一句能说明「什么时候该用」的描述并加进某个会话/预设的白名单（`lumen skill show <name>` 先看一眼正文）；只是警告/坏消息，`--fix` 不替人删技能。",
 "facts":{"skills":6,"idle":2,"days":7,"since":"2026-11-27","ledgerSkills":4,"items":[{"name":"aa-idle-cold"},{"name":"release-notes"}]},
 "fixable":false}
```

### 为什么不动会话

这两项**永远不自动修**（`fixable: false`，`--fix` 只打一行 `跳过（需人工确认）：sessions.preset-missing`）。删/改会话是破坏性的：清掉 `meta.presetId` 会把「这个会话套过哪个预设」这段历史抹掉，从 `meta.skills` 里删名字会改掉技能的权限边界，删会话更是不可逆。体检的职责是把不一致**摆出来**，怎么修（重建预设？把技能目录放回去？还是承认这条会话不再需要那个引用）只有人知道。所以这两项给的是 `hint` + `remedy`，不是动作。

`remedy` 与 `hint` 的分工（也是它为什么只在这两项出现）：`hint` 解释病根（「白名单存的是名字，磁盘上少了 `SKILL.md`」），`remedy` 给一条**人当场就能做完**的路。非 `ok` 时这两项各带一条：

```json
{"id":"sessions.skill-missing","level":"warn","title":"会话引用的技能",
 "detail":"2 个会话引用了已删除的技能：ocr（2）、sheet（1）",
 "hint":"把技能放回 `<dataDir>/skills/<name>/SKILL.md`…",
 "remedy":"两条路：①如果这些技能是从别的机器带过来的预设：在那台机器上 `GET /api/presets/{id}/export?withSkills=1` 导出 `lumen-preset/2`，本机导入时连正文一起落地；②否则在 `/skills` 按同名新建（名字必须完全一致——白名单存的是名字）。",
 "facts":{"sessions":2,"missingSessions":2,"groups":2,"skills":[…]}}
```

另一条（`sessions.preset-missing`）是：`预设已被删除：在聊天页「套用预设」重新选一个（会覆盖这条会话的旧引用），或直接清掉该会话的 meta.presetId。` 人读渲染里 `→` 打的是 `hint`、`⇒` 打的是 `remedy`，两条都在 `[warn]`/`[fail]` 下面缩进。

为什么其余各项不给（`data.dir-fs` 与两条按需的技能体检 `skills.thin-description` / `skills.idle` 之外）：`backup` / `providers` / `upgrade` 这些的「下一步」都要人先做取舍（备份能不能停服务、apiKey 填什么、要不要信任公钥），写一条 remedy 只会变成第二句 `hint`。判据是「有没有一个按钮能让这一项收敛」，没有就不写——宁缺勿滥。

### 它刻意不做的事

- **不做出网探测**：`network` 只报配置，要真连通性走 `POST /api/network/test`（hint 直接指过去）。doctor 是给人贴进工单的，不能因为一条代理挂了就卡十秒。
- **不扫描插件目录**：扫描会改写 `plugins.status`，体检不该改被体检的东西；状态取库里的现值（`blocked`/`error` 仍是扫描时的结论）。
- **不改存储层**：只有 `PRAGMA` 与现成的 `Store` 方法（`app_settings` / `list_plugins` / `list_grants` / `call`）。读授权用 `list_grants` 而不是 `grant_view`——后者会顺手写授权记录。
- 十五项检查里唯一的写操作是 `data-dir` 的探针文件（写完立刻删）——「可写」只能这么验，它也是唯一一项必须落到磁盘上的检查。`--fix` 的写只发生在 CLI 那条路上（且只在 `--fix` 打开时）。
- 不包含：`/api/network/test` 式的连通性探测、日志尾部、正在跑的任务列表、用量与计费、插件市场可达性。这些各自有专门的入口，塞进体检会让它从「一眼看结论」变成「再读一份诊断包」。

### CLI

```bash
lumen doctor                    # 人读表：[ok]/[warn]/[fail] + 标题 + detail，warn/fail 下面缩进打 hint
lumen doctor --json             # 原始 JSON，与 GET /api/doctor 逐字段一致
lumen doctor --fix              # 顺手做三件安全动作（见下），报告追加一段「修复」，缺技能时再落一份清单
lumen doctor --fix --dry-run    # 只说会做什么，一个字节都不改
lumen --data-dir /tmp/lumen-check doctor   # 体检别的数据目录（与服务同规则解析）
lumen doctor --remote http://127.0.0.1:7787 --token …   # 读正在跑的宿主（见下）
```

人读表头两行标的是**这一份报告从哪来**：

```text
Lumen 0.73.0 体检 · 12 项检查
来源：/home/me/.lumen（本机）
```

退出码：`0` = 没有 fail 检查**且**没有 `failed` 的修复（有 warn / `skipped` 也算过，便于放进 CI/健康脚本）；`1` = 至少一项 fail、至少一条修复 `failed`，或体检本身跑不起来。CLI 与端点同源，唯一区别是 CLI 会先按设置摆一次出网客户端（`lumen_llm::net::configure`），否则 `network` 项看到的永远是默认直连。

### 监视模式（`--watch`）

`lumen doctor --watch` 把体检从「跑一次」变成「一直看着」：每 `--interval` 秒（默认 **30**，范围 **5–3600**，越界退出码 2）重新采集一次**同一份报告**（本地仍走 `doctor::report`，远程仍走 `GET /api/doctor`），把这一轮与上一轮逐项比较 `checks[]` 的 `(level, title, detail)`，**只打印变化**。比较按 `id` 配对——`id` 是契约，`title` / `detail` 是文案。

```bash
lumen doctor --watch                          # 每 30 秒一轮，Ctrl-C 停
lumen doctor --watch --interval 5             # 5 秒一轮（下限；再短就是在打宿主）
lumen doctor --watch --watch-count 2          # 跑满 2 轮就退出（CI / 冒烟用）
lumen doctor --remote http://127.0.0.1:7787 --watch   # 看远程宿主的变化
LUMEN_TOKEN=… lumen doctor --remote http://127.0.0.1:7787 --watch --interval 60
```

**首轮**是整张表（与不带 `--watch` 逐字相同，含 `来源：` 那行），末尾多一行说明：

```text
Lumen 0.73.0 体检 · 12 项检查
来源：/home/me/.lumen（本机）

[ok]   数据目录可写 — 写入并删除探针文件成功
[warn] 插件自动升级 — 每 6 小时自动检查（上次 2026-12-01T08:00:00Z）
        → 启用自动检查前先确认信任公钥

合计：ok 9 · warn 1 · fail 0（能用，1 处要处理）
之后只打印变化（每 30 秒；Ctrl-C 停）
```

**之后每一轮**只打「这一轮与上一轮不一样的地方」：

| 现场 | 输出 |
| --- | --- |
| 没有任何变化 | `… 12:30:05 无变化（ok 9 · warn 1）`（fail 为 0 时省掉那一段） |
| 等级变好（`fail → warn → ok`） | `↑ 插件自动升级：上次检查失败 → 每 6 小时自动检查（上次 …）` |
| 等级变差 | `↓ 数据库：quick_check 通过 → quick_check 报错` |
| 同级别但说明变了 | `± 实例锁：心跳 3 秒前 → 心跳 8 秒前`（心跳/体积这类每秒都在动的值就会出现这一行） |
| 多了一项 | `+ [warn] 备份：没做过备份` |
| 少了一项 | `- [ok] 磁盘：没有了（上一轮：1 GiB）` |

有变化时最后一行一定是合计：`合计：ok 8 · warn 1 · fail 1（现在就坏了：1 项要修）`。

#### 安静模式：`--only-changes` / `--fail-only`

`tail -f`、定时抓取、CI 日志里最烦的是「没事」也要占一行。两个开关都只裁**打印**，不动 `diff_reports` 的结果、不动退出码、也不动首轮：

```bash
lumen doctor --watch --only-changes                 # 只在变坏时出声
lumen doctor --watch --only-changes --verbose       # 变好也逐项列出来（默认只报一行合计）
lumen doctor --watch --fail-only                    # 只盯 fail
lumen doctor --remote http://127.0.0.1:7787 --watch --fail-only
```

| 这一轮的差异行 | 默认 | `--only-changes` | `--fail-only` |
| --- | --- | --- | --- |
| 无变化 | `… 12:30:05 无变化（ok 9 · warn 1）` | 不打印 | 不打印 |
| `↑` 变好（任意等级） | 逐项 | 压成一行 `↑ 12:30:05 变好：N 项`（`--verbose` 才逐项 + 合计） | 不打印 |
| `↓` 变差，落到 warn | 逐项 | 逐项 | 不打印 |
| `↓` 变差，落到 fail | 逐项 | 逐项 | 逐项 |
| `±` 同级别换说明，等级是 ok/warn | 逐项 | 不打印 | 不打印 |
| `±` 同级别换说明，等级是 fail | 逐项 | 不打印 | 逐项 |
| `+` 新增 warn / fail | 逐项 | 逐项 | 只有 fail |
| `+` 新增 ok | 逐项 | 不打印 | 不打印 |
| `-` 消失的 ok 项 | 逐项 | 逐项 | 不打印 |
| `-` 消失的 warn 项 | 逐项 | 不打印 | 不打印 |
| `-` 消失的 fail 项 | 逐项 | 不打印 | 逐项 |

读法就是三句话：

- **`--only-changes`**：只在「变坏」时出声。变坏 = 等级下降、多了一项 warn/fail、或者少了一项 ok（覆盖面缩水）；变好不逐项，压成一行合计；「同级别换了说明」这种噪声（心跳秒数、WAL 体积）直接吞掉。
- **`--fail-only`**：只在「fail 这件事本身动了」时出声——变差到 fail、fail 项的说明变了、新增 fail、fail 项消失（fail 数从 1 变 0 也算）。warn 级的变差、任何 `↑`、`± ok` 都不打。它盯的是「现在有没有 fail」，不是「fail 什么时候好的」：**从 fail 回到 warn/ok 是静默的**，想看恢复就别开这个开关。
- **两个一起给**：`--fail-only` 更严，`--only-changes` 让位（`Filter::of` 先看 `fail_only`）。

四条边界与 `--watch` 本身一致，值得单独点名：

1. **首轮永远整表**：两个开关都不碰第一轮的十五项表与那行「之后…」说明，否则人不知道基线长什么样。收尾句会按档位改措辞（`之后只在变坏时打印，变好只报一行合计（每 30 秒；Ctrl-C 停）` / `之后只打 fail 相关（…）`），免得安静了几十轮之后以为程序卡住。
2. **退出码不变**：过滤只发生在打印前；哪一轮有 `fail`（或单轮跑不起来）最终退出码仍是 1，与开不开这两个开关无关。
3. **只配 `--watch`**：没有 `--watch` 就给 `--only-changes` / `--fail-only` 是退出码 2（没有「之后」可过滤），且在碰数据目录之前返回；`--json` / `--fix` / `--dry-run` 的互斥沿用原有规则（同样退出码 2）。`--verbose` 只在 `--watch --only-changes` 下改变输出，别处给了不报错、也没有效果。
4. **合计行只在真打了行的时候出现**：安静档静默的一轮连合计都不打——合计就是「没事」的另一种说法，`tail -f` 里一样是噪声。要看每轮计数就别开这两个开关。

四条硬规矩：

1. **出现 `fail` 不会停**：只把退出码记成 1（沿用单轮的 `exit_code`），循环继续跑到 `--watch-count` 用完或 Ctrl-C。停在第一处 fail 上，等于把「后来恢复了」这件事永远藏在屏幕外。
2. **退出码取最坏值**：监视期间任何一轮有 `fail`（或单轮跑不起来），最终退出码就是 1；全都没事才是 0。参数本身冲突仍是 2，且在碰数据目录之前返回。
3. **非 TTY 友好**：不做 ANSI 光标移动、不清屏、不原地刷新，每轮只用 `println!` 追加一两行，每轮结束 `flush` 一次——`| tee doctor.log`、`| grep 变化`、CI 日志里都能读。`--watch` 因此**与 `--json` 互斥**（退出码 2）：`--watch 与 --json 互斥：watch 只支持人读输出…`。要结构化数据就自己轮询 `lumen doctor --json`。
4. **只读**：`--watch` 与 `--fix`（以及只配 `--fix` 的 `--dry-run`）互斥（退出码 2）。每一轮都修一遍没有意义，而且 `--fix` 的报告本来就不重跑检查。

单轮失败（库打不开、远程连不上、401）也不中止：打一行 `✗ …`，下一轮接着看；**同一句错误连续出现**时压成一行 `… 12:30:05 仍然失败（同一原因）`，免得管道里每 30 秒刷同样三行。`--watch-count` 与 `--interval` 单独出现（没有 `--watch`）也是退出码 2——静默忽略比报错更难查。

`--watch-count 0`（默认）是无限；`>0` 跑满 n 轮正常退出，给冒烟与 CI 用。Ctrl-C 走默认 SIGINT（进程当场退出，退出码由 shell 报 130），doctor 不自己装信号处理。

**头一两轮常会出现 `±`**：每一轮都要开一次库才跑检查，SQLite 会顺手做一次 WAL checkpoint，于是 `数据库` / `磁盘占用` 两项的 `detail`（`库 … KiB，WAL …`）会在前两轮抖一次，之后稳定。`实例锁` 的 `心跳 N 秒前` 也是每轮都在变的量——这三项出现 `±` 是正常的，不是噪声没滤掉（滤掉就等于瞒着用户）。要「安静」的监视就等它稳定，或者用 `--interval 300` 这种长间隔。

### 远程读取（`--remote`）

`lumen doctor --remote <url>` 不打本机库，改成 `GET <url>/api/doctor`，用**同一个渲染函数**打印（本地与远程共用 `crates/lumen-server/src/doctor_cli.rs::render` / `render_json`，所以两边的表逐字一致）。

它存在的理由只有一条：`upgrade` 项末尾那句「上次定期检查」是 **serve 进程内存里的快照**（对应 `GET /api/plugins/market/upgrade-plan/last`），另起一个进程开同一个库永远看不到它——「CLI 里那次检查永远是空」就是这么来的。远程读的是**正在跑的那个宿主**，所以看得见。

```bash
lumen doctor --remote http://127.0.0.1:7787                     # 服务端没设令牌
LUMEN_TOKEN=… lumen doctor --remote http://127.0.0.1:7787       # 令牌走环境变量
lumen doctor --remote http://127.0.0.1:7787 --token … --json    # 脚本要 JSON
lumen doctor --remote 127.0.0.1:7787                            # 没有 scheme 时按 http:// 补
```

- **令牌**：`--token` > `LUMEN_TOKEN`（与 serve 同一个变量名）。服务端 `token` 为空时不需要给。
- **地址**：末尾 `/` 去掉后拼 `/api/doctor`；缺 scheme 补 `http://`。
- **不碰本机**：不解数据目录、不开库、不写任何文件（`--data-dir` 在这条路上不起作用）；也不读本机的出网设置，`HTTP(S)_PROXY` 仍会按 reqwest 的默认行为生效。
- **来源行**：人读表第二行换成 `来源：http://127.0.0.1:7787（远程宿主） · 远端版本 0.59.0`；本机模式是 `来源：<dataDir>（本机）`。
- **`--json`**：打的是服务端那份，字段与 `GET /api/doctor` 一致（不含 `fixes`）。
- **超时**：连接 3 秒、整体 10 秒。doctor 是「随叫随到」的那一层，不能因为对面卡住就挂在那儿。
- **退出码**：仍按报告里的 `fail` 算（远程没有修复，所以只看 `fail`）。

#### `--fix` 为什么不能远程

`--remote --fix` 直接退出码 **2**，一句话：`--fix 只支持本地数据目录：诊断包可以远程读，修必须在本机`。三条理由都是硬的：

1. 修复要写**那个**数据目录，而它正被远程那个进程独占（`instance-lock`），并且可能在另一台机器上——本机没有那份数据可修；
2. `GET /api/doctor` 本来就只读，端点不提供修复（`/api/doctor?fix=1` 不是这层的东西，`--fix` 一直是 CLI 的本地行为）；
3. 一条命令同时「读远程」和「修本机」，人一定会以为什么都修好了。要修就在那台机器上跑 `lumen doctor --fix`。

#### 401 怎么处理

| 现象 | 原因 | 怎么办 |
| --- | --- | --- |
| `✗ 401：http://…/api/doctor 拒绝了这次访问（令牌缺失或不对）——用 --token 或 LUMEN_TOKEN 给一个` | 服务端设了 `LUMEN_TOKEN` 而你没给；或者给了但对不上 | `--token <token>`，或先 `export LUMEN_TOKEN=<token>`（`lumen --token <token> doctor --remote …` 也认） |

服务端没设令牌时不会 401（除 `/api/health` 外全部放行），所以「`curl /api/health` 通、远程 doctor 401」基本就是令牌问题。别把令牌写进 shell history 的常驻别名里——`LUMEN_TOKEN` 是给这种情况准备的。

#### 四种失败，四条文案（退出码都是 1）

| 现场 | 文案（`✗` 之后） |
| --- | --- |
| 连不上 | `连不上 <url>：error sending request …（Connection refused (os error 111)）——先确认那边的宿主在跑（curl <url>/api/health）` |
| 401 | `401：<url>/api/doctor 拒绝了这次访问（令牌缺失或不对）——用 --token 或 LUMEN_TOKEN 给一个` |
| 别的非 200 | `<url>/api/doctor 返回 HTTP 500（不是 200）：{"error":"…"}`（响应体压成一行、截到 160 字） |
| 200 但不是报告 | `<url>/api/doctor 返回 200，但内容不是体检报告：不是合法 JSON：…——本机版本 0.59.0，要是那边更新过就一起升级` |

`reqwest` 的 `Display` 只有一句「error sending request」，真正的 `Connection refused` / DNS 错误在 `source` 链上——CLI 把整条链拼进第一行，否则「连不上」等于没说。

#### 读到的是「那个进程的状态」，不是「那台机器的状态」

远程报告里的每一项都带着**读取那一刻、那个进程**的视角，跨进程对比出现差异不是 bug：

- `instance-lock` 的「本进程持锁」指**远程宿主**，不是你手里这条 CLI；
- `plugins` 是远程宿主内存里加载的那份（`plugins_bridge::list`），刚装的插件可能还没被它扫描到；
- `upgrade` 的定期检查快照只有 serve 进程有，本机模式读不到，这正是 `--remote` 的存在理由；
- `summary` 由 CLI 从 `checks` **现算**，不信远端那份 `summary`——这样「合计」与「逐项」在任何时刻都自洽。

所以「本机跑一次 warn、远程跑一次 ok」通常不是矛盾，而是两个时间点／两个进程；`来源：` 那行就是为了让人一眼知道手里这份是谁的。

### `--fix`：只做三件安全动作

`lumen doctor --fix` 在跑完上面十五项**之后**，执行**且仅执行**下表三件事。默认（不带 `--fix`）行为完全不变；`GET /api/doctor` 永远走只读那条，`fixes` 不出现。

| id | 动作 | 什么时候算 `done` | 边界（这些不碰） |
| --- | --- | --- | --- |
| `backup-dir` | `<dataDir>/exports/` 不存在就 `mkdir` | 目录这次真的被创建 | **只建目录**：不生成空 tar、不写占位文件；已经存在就 `skipped` |
| `tmp-cleanup` | 删 `<dataDir>/plugin-config/` 下（含 `history/<id>/`）结尾 `.tmp` 且 mtime **超过 1 小时**的文件 | 至少删掉一个 | 不跟随符号链接、不删目录；1 小时内改过的一律留着（可能正在写）；mtime 读不出来也不动 |
| `prune-stats` | `store.prune_plugin_stats_daily(90)`：删 `plugin_stats_daily` 里 `day < 今天-89 天`（UTC）的行 | 至少删掉一行 | 不改表结构、不 `VACUUM`、不碰别的时间列；`day` 的判定与宿主那个 24 小时修剪循环（`crates/lumen-server/src/main.rs` 的 `STATS_RETAIN_DAYS`）同源 |

三条结果：`done` = 真的改了；`skipped` = 不用做（`--dry-run` 下「会做」也是 `skipped`，`detail` 以 `dry-run：` 开头）；`failed` = 想做但没做成，`detail` 带系统原话。三个动作**互相独立**：一个 `failed` 只多一条记录，另外两个照做。

`--fix` 时 JSON 顶层多两个键（**不带 `--fix` 时连键都不出现**，脚本按「有就是修过」判断）：

```json
{"checks":[…],"summary":{"ok":9,"warn":1,"fail":0},"generatedAt":"2026-12-01T05:02:11Z","version":"0.56.0",
 "fixes":[{"id":"backup-dir","level":"done","title":"创建备份目录","detail":"已创建 /home/me/.lumen/exports","facts":{"path":"/home/me/.lumen/exports","created":true,"exists":true,"dryRun":false}},
          {"id":"tmp-cleanup","level":"skipped","title":"清理临时残留","detail":"没有超过 1 小时的 .tmp（扫到 1 个，1 个还在写）","facts":{"dir":"/home/me/.lumen/plugin-config","removed":0,"wouldRemove":0,"kept":1,"dryRun":false}},
          {"id":"prune-stats","level":"done","title":"修剪按天台账","detail":"已从 plugin_stats_daily 删除 2 行（day < 2026-09-03，保留最近 90 天）","facts":{"keepDays":90,"cutoff":"2026-09-03","removed":2,"wouldRemove":0,"dryRun":false}}],
 "fixesNote":"修复在十五项固定检查之后执行，且做完不重跑检查：上面的结果仍是修复前那一刻的状态（两条按需出现的技能体检 skills.thin-description / skills.idle 不计入那十五项；schedules.failing 与 schedules.empty-streak 没有对应任务时也不占行），下一轮体检才知道修好没有。"}
```

人读模式在「合计」后面追加一段：

```
修复（--fix）：3 项
  注：修复在十五项固定检查之后执行，且做完不重跑检查：上面的结果仍是修复前那一刻的状态（两条按需出现的技能体检 skills.thin-description / skills.idle 不计入那十五项；schedules.failing 与 schedules.empty-streak 没有对应任务时也不占行），下一轮体检才知道修好没有。
[done]    创建备份目录 — 已创建 /home/me/.lumen/exports
[skipped] 清理临时残留 — 没有超过 1 小时的 .tmp（扫到 1 个，1 个还在写）
[done]    修剪按天台账 — 已从 plugin_stats_daily 删除 2 行（day < 2026-09-03，保留最近 90 天）
跳过（需人工确认）：sessions.preset-missing、skills.idle
```

最后那几行是 `fixable: false` 的项（只有非 `ok` 时才出现）：`--fix` 一个字节都不改它们，只报一句「跳过」。见上文「为什么不动会话」。

#### `--fix` 顺手落的缺失技能清单

第四件产物不是 `Fix`，因为它不参与退出码：当 `sessions.skill-missing` 是 `warn`/`fail` 时，`--fix` 在 `<dataDir>/exports/skills-missing.md` 写一份给人看的清单（会话 id、标题、缺失的技能名），末尾附上那两项 `remedy` 的原文，照着敲就行。

```markdown
# 缺失技能清单

`GET /api/doctor` 的 `sessions.skill-missing` 报了 2 个会话、3 个技能：会话的技能白名单里存的是名字，磁盘上 `<dataDir>/skills/<name>/SKILL.md` 已经找不到它了。…

| 会话 | 标题 | 缺失技能 |
| --- | --- | --- |
| s_miss_smoke_1 | 缺一个技能的会话 | ocr |
| s_miss_smoke_2 | 缺两个技能的会话 | ocr、sheet |

## 两条补救路线（挑一条）

1. 如果这些技能是从别的机器带过来的预设：在那台机器上 `GET /api/presets/{id}/export?withSkills=1` 导出 `lumen-preset/2`，本机导入时连正文一起落地。
2. 否则在 `/skills` 按同名新建（名字必须完全一致——白名单存的是名字）。
```

八条边界，全部有测试钉着：

| 现场 | 行为 |
| --- | --- |
| 有缺失项 | 写 `<dataDir>/exports/skills-missing.md`，人读模式在报告末尾追加一行 `缺失技能清单：已写入 <路径>（N 个会话 · M 个技能）` |
| `--json` | 那行提示走 **stderr**，stdout 仍是逐字段不变的那份报告（`lumen doctor --fix --json \| jq` 不会被中文打断） |
| 同一天跑多次 | 文件名固定、覆盖同一份，不堆 `skills-missing-<日期>` 这种文件 |
| `--dry-run` | 只回一句 `--dry-run，没有写 <路径>`，一个字节都不落盘 |
| 没有缺失项 | **不建文件，也不删旧文件**（删不删是人的决定），连提示都没有 |
| 写失败（`exports` 被占、只读盘…） | 只 warn：`写不进 <路径>：<系统原话>（不影响退出码）`，退出码仍只按十五项检查与三条修复算 |
| 读不出会话表 | 什么都不写——那一项自己已经是 `fail`，再补一句「没写清单」只是噪音 |
| `--watch` | 文件照更新，但不把那行提示塞进退化的 diff 流（否则每轮都「有变化」） |

表格里的一格会转义 `|`、换行并截断到 160 字符（技能名来自用户可写的 `meta.skills`）；行顺序跟着会话 `id` 升序，同一份库每次生成的内容除时间戳外一致。

**做完不重跑检查，这是刻意的**：顺序是「先跑十五项 → 再修」，所以报告里的十五项是修复**前**那一刻的状态——`backup` 项可能还在说「没有 exports/」，而 `fixes` 里已经是 `[done]`。重跑会让人以为「修好了、体检通过」，而事实是下一轮体检才知道。

### 刻意不做进 `--fix` 的事

| 动作 | 为什么不做 |
| --- | --- |
| 清陈旧锁 `lumen.lock` | 另一起宿主可能正在启动；删锁 = 两个宿主写同一个库。陈旧锁本来就由下次启动自动接管（`instance-lock` 项的 hint 也这么说），轮不到体检动手 |
| 重建索引 / `ANALYZE` / `VACUUM` | 都是对库的写放大操作，可能跑几分钟；体检是「随叫随到」的那一层，不该有这种耗时和这种权限 |
| 删 `workspace/` 里的旧文件 / 清 `target/` | 那是用户的文件。doctor 没有资格猜哪个能删——「大」不等于「没用」 |
| 迁移库 / 改 `PRAGMA user_version` | 库结构只有一个写入口（启动时的迁移）；体检改版本号等于绕过迁移逻辑 |
| 生成备份（跑 `tar`） | 备份要求「停服务或接受热备不一致」，是用户的决策，不是体检的副作用。`backup-dir` 只负责把目录建出来 |
| 修 `providers` 的 apiKey / 代理 / 自动升级策略 | 都是用户的配置意图（可能故意留空、故意走明文内网）；体检只报，不替人做决定 |
| 改插件授权（`plugin grant`） | 高风险能力的授权必须是人的动作；`--fix` 里放一个「顺手给 http」就是提权后门 |
| 清掉会话的 `meta.presetId` / `meta.skills` 里悬空的名字 | 删/改会话是破坏性的：清引用等于抹掉「这个会话套过哪个预设、被允许用哪些技能」的历史。不一致摆出来就够了，改哪边（重建预设、放回技能目录、还是承认这条会话不再需要）只有人知道 |

判断标准只有一条：**不做这件事，下一轮体检一定会再说一次，而且不做不会更糟，做了也不会替人做决定**。三件入选的动作都满足（空目录、本工具自己写废的 `.tmp`、自己按天攒的旧统计）。

### CLI 推送（`--webhook`）

体检结果默认只留在终端里。`lumen doctor --watch --webhook <url>` 让「变差」离开终端：接告警箱、IM 机器人的入站口，或自己写的十几行收集器。

- **只配 `--watch`**：只跑一轮的体检没有「下一轮」，推一次等于重跑一次 `doctor --json`，所以 `--webhook` / `--webhook-all` / `--webhook-repeat` / `--webhook-min-interval` 单独出现是参数错误（退出码 2）；地址只收 `http://` / `https://`，其它同样 2。
- **何时触发**：每一轮里只要出现「变差」就推一次——`↓` 等级下降（`ok → warn → fail`），或上一轮还是 `fail` 的那一项这一轮整个消失（fail 数看着变少，其实是覆盖面丢了）。变好、同级别换说明、新增项默认不推；`--webhook-all` 放宽成「这一轮只要有变化就推」（「什么都没变」那一轮仍然不推）。
- **载荷**：`{"kind":"lumen.doctor","at":"<ISO>","source":"local"|"remote:<url>","summary":{"ok":n,"warn":n,"fail":n},"changes":[{"kind":"worse|removed|changed|added|better","level":"ok|warn|fail","id":"<check id>","title":"…","detail":"…"}],"report":{…}}`。`changes` 就是这一轮终端打印的那份 `Line` 列表（不另造），`report` 是**这一轮**的完整报告，形状与 `GET /api/doctor` 逐字段相同（远端模式就是远端那份）。
- **失败不打断**：连不上、非 2xx、10 秒超时都只在 stderr 打一行警告然后继续下一轮；退出码仍只按 fail 计数算，推送成不成功不参与。出网走宿主同一套 `net::client()`，代理设置自动生效。
- **地址会脱敏**：日志里只出现 `scheme://host[:port]/path`——`user:pass@` 与 `?query`（常放 token）一律剥掉；发请求仍用原地址。

| 参数 | 取值 | 缺省 | 作用 |
| --- | --- | --- | --- |
| `--webhook-repeat <N>` | 0 起的整数 | `0` | 去抖：同一 `(id, kind, level)` 在**连续 N 轮**里最多推 1 次。`0` = 不去抖；`1` = 同一项要「先恢复、再变差」才会再推；`N>1` = 第 1 次推，之后每 N 轮再提醒一次（「已经持续 N 轮没好」） |
| `--webhook-min-interval <SECS>` | 0–3600（越界 = 参数错误 2） | `0` | 两次推送（失败的尝试也算一次）的最小间隔；被压住的那一轮**不丢内容**，合并进下一次推送 |

**去抖与合并的语义差别**（两个开关治的不是同一种噪音，别混着理解）：

- **`--webhook-repeat` 治「同一项每轮都说一遍」**。去抖 key 是 `(id, kind, level)` 三元组，与 `changes[]` 里的 `id` / `kind` / `level` 逐字相同。「连续」的计数只有一句规则：**这一轮的差异里出现这个三元组就 +1，没出现就清零**——中间那一轮它没出现（恢复了、或者这一轮没有它）就算断，所以「隔了一轮又出现」不会被当成延续。于是 `--webhook-repeat 1` 时同一项要「先恢复、再变差」才会重新推；`--webhook-repeat 3` 时第 1 次推，之后第 4、7… 轮再推。被去抖掉的行**不进** `changes`，`report` 仍是这一轮的全量。
- **`--webhook-min-interval` 治「一分钟里来三炮」**。它是**发送节奏**，不是内容过滤：被压住的那一轮照样算差异、照样进待发队列（同一 key 保留最新一条，早的被晚的替换），等间隔一到的那次推送里一起进 `changes`，并在那一轮的 stderr 打一行「… 已合并到下一次推送（--webhook-min-interval）」。只在「有内容要推却发不出去」时合并；间隔内什么都没发生，下一轮照常从空开始。合并后 `at` 记的是**实际发送**时刻，不是第一次攒下内容的时刻。
- **两者叠加**：先按 key 去抖（谁允许进队列），再按间隔合并（队列什么时候真发出去）。两个参数都缺省时行为与加它们之前逐字相同。

## 运行诊断（Diagnostics）

`GET /api/diagnostics` 需要令牌。一次返回"这台实例现在怎么样"，同时**也是一份可交付的诊断包**：前端「审批日志」页的「导出诊断包」按钮就是把它原样存成 `lumen-diagnostics-<日期>.json` 交给维护者。体积统计会遍历数据目录，别高频轮询（≥30 秒或手动触发）。

**它做了哪些脱敏**（`crates/lumen-api/src/routes/diagnostics.rs`，逐条有测试）：

| 来源 | 处理 |
| --- | --- |
| `provider.apiKey`、`provider.headers` | **完全不输出**（连 `••••` 都不给，避免"这里有密钥"本身成为信息） |
| `provider.baseUrl` | 抹掉 `token=` / `key=` 查询参数，保留其它参数 |
| `AppSettings.network.proxy` | 剥掉 `user:pass@`，留 `host:port`（排查要用） |
| `AppSettings.workspaceRoot`、`plugins.marketRepos` | 绝对路径只留最后一段 |
| `plugins.trustedKeys` / `retiredKeys` | 换成**等长** `••••` 数组：不给公钥，但保留"有没有配信任、是否强制验签" |
| 插件配置 | 按清单 `secret` 标记 → `••••`；嵌套键名命中 `key/token/secret/password/credential/authorization/cookie/signature` → `••••` |
| 任意字符串 | 以 `sk-`/`sk_live_`/`ghp_`/`xoxb-` 开头的 token → `••••`；URL 里的 userinfo 与绝对路径逐段洗 |
| 消息正文 / 文档内容 | 从不查，包里只有计数 |

顶层键（实测 `0.51.0`）：

| 字段 | 类型 | 含义 |
| --- | --- | --- |
| `generatedAt` | string | 生成时刻（UTC） |
| `lumen` | object | `version` / `platform` / `arch` / `uptimeSecs` / `dataDir`（只留末段） |
| `counts` | object | 表规模与悬挂任务：`sessions`/`messages`/`memory`/`memories`/`skills`/`documents`/`chunks`/`embeddings`/`plugins`/`providers`/`traces`/`tracesRunning`/`contextBlocks`/`attemptsOpen`/`jobsPending`/`healthOpen`/`schemaVersion` |
| `storage` | object | `dataDir`(末段) / `dbBytes` / `walBytes` / `shmBytes` / `dataDirBytes` |
| `integrations` | object | `tools` / `plugins` / `pluginsEnabled` / `mcpServers` / `mcpConnected` / `pendingApprovals` |
| `process` | object | `residentBytes` / `threads`（仅 Linux 有值） |
| `providers[]` | array | `id` / `name` / `kind` / `enabled` / `baseUrl`(已洗) / `models`(数量) |
| `settings` | object | 已脱敏的 `AppSettings` |
| `plugins[]` | array | 每个插件的 id / 名称 / 版本 / 状态 / 能力 / 警告数 / 是否崩溃过（不含路径与正文） |
| `grants[]` | array | 能力授权表（无秘密） |
| `stats` | object | 最近 `days` 天的按模型用量聚合（行数受限） |
| `audit` | object | `total` + `byAction` 六类计数 |
| `limits` | object | `maxBundleBytes`(2097152) / `truncated` / `degraded[]`（实际用到的降级档位） |

超过 2 MiB 时按三级降级并在 `limits.degraded` 写明用了哪档：`stats.rows → 200` → `plugins.hooks → 数量` → `stats.rows → []`；`limits.truncated` 同时为 `true`，不会静默截断。

实测响应（`0.50.0`，真实数据目录，节选）：

```json
{
  "generatedAt": "2026-11-30T23:44:41Z",
  "lumen": { "version": "0.50.0", "platform": "linux", "arch": "x86_64", "uptimeSecs": 90, "dataDir": "lumen" },
  "counts": { "sessions": 8, "messages": 161, "memories": 19, "skills": 1, "documents": 7,
              "chunks": 416, "embeddings": 418, "plugins": 1, "providers": 2, "traces": 56,
              "tracesRunning": 0, "contextBlocks": 2, "attemptsOpen": 0, "jobsPending": 0,
              "healthOpen": 0, "schemaVersion": 11 },
  "storage": { "dataDir": "lumen", "dbBytes": 3854336, "walBytes": 49472, "shmBytes": 32768, "dataDirBytes": 4085452 },
  "integrations": { "tools": 38, "plugins": 1, "pluginsEnabled": 1, "mcpServers": 0, "mcpConnected": 0, "pendingApprovals": 0 },
  "process": { "residentBytes": 26198016, "threads": 28 },
  "audit": { "total": 3, "byAction": { "allow": 3, "always": 0, "auto": 0, "deny": 0, "grant": 0, "revoke": 0 } },
  "limits": { "maxBundleBytes": 2097152, "truncated": false, "degraded": [] }
}
```

健康判据（与 `docs/features/engineering.md` 一致）：

| 信号 | 正常 | 异常时怎么办 |
| --- | --- | --- |
| `counts.tracesRunning` | 0 | 跑 `POST /api/maintenance/recover` 收掉悬挂记录 |
| `counts.attemptsOpen` | 0 | 同上；若持续 >0 说明回合被强杀 |
| `counts.jobsPending` | 会周期下降 | 一直不降看 `GET /api/documents/{id}` 的 `status`/`errorMessage` |
| `counts.healthOpen` | 0 或短暂 >0 | 等冷却（30 秒）或 `POST /api/provider-health/{providerId}/recover` |
| `storage.dbBytes` | 平稳增长 | 突然翻倍通常是 trace/attempt 未清理，跑 `POST /api/maintenance/purge` |

## 图片与多模态输入

`POST /api/sessions/{id}/messages` 与 `/regenerate` 接受 `parts` 数组，图片以 **data URL 或裸 base64** 内联：

```json
{
  "text": "这张图里的报错是什么意思？",
  "parts": [
    {
      "type": "image",
      "mime": "image/png",
      "data": "data:image/png;base64,iVBORw0KGgoAAAANSUhEUg...",
      "name": "screenshot.png"
    }
  ]
}
```

服务端校验（`crates/lumen-api/src/routes/chat.rs`）：

| 约束 | 值 | 违反时 |
| --- | --- | --- |
| 请求体大小 | 32 MB | 413（Axum `DefaultBodyLimit`） |
| 单张图片 | ≤ 8 MB（base64 解码后） | 400 `xxx 超过 8 MB 上限（约 N MB）` |
| 每条消息图片数 | ≤ 6 | 400 `一条消息最多带 6 张图片` |
| MIME | `image/png` / `image/jpeg` / `image/webp` / `image/gif` | 400 `不支持的图片类型：…（可选 …）` |
| `text` 与 `parts` | 至少一个非空 | 400 `text 与 parts 至少提供一个` |

字段说明：

- `mime` 与 `data` 里的 `data:<mime>;base64,` 前缀重复时，以 `data` 中的声明为准；
- `name` 只用于展示与错误文案，不参与存储路径；
- 图片随消息持久化在 `messages.parts`（JSON），与文本同一条消息、同一个 `seq`；
- 三家适配器的编码方式：OpenAI 兼容 → `image_url` + data URL；Anthropic → `source.type=base64`；Gemini → `inlineData`；
- Mock 提供商会回执收到几张图片（不解码画面），用于无密钥时验证链路。

前端建议：贴图前用 canvas 把长边压到 2048px 再编码，体积通常能降一个数量级；发送前本地校验，避免走到 413。

## 协作与远程（Devices / Sync / Remote）

跨机协作分三块：**设备配对**（互相信任的两台 Lumen）、**会话同步**（加密同步包导出/导入）、**远程工具**（把对端只读工具挂进本机工具表）。

### 设备与配对

| 方法 | 路径 | 用途 |
|---|---|---|
| GET | `/api/devices` | 设备列表；同时回 `pendingConflicts` |
| GET | `/api/devices/self` | 本机身份（含 `serverUrl`，用于告诉别人怎么连你） |
| POST | `/api/devices` | 手动登记一台对端（配对双方都登记时设备 ID 必须一致） |
| PATCH | `/api/devices/{id}` | 改名、改能力、改地址或 `meta` |
| POST | `/api/devices/{id}/revoke` | 撤销：对端立即失去同步与远程调用能力 |
| DELETE | `/api/devices/{id}` | 删除记录（本机身份 400） |
| GET | `/api/device-events?deviceId=&limit=` | 审计事件（配对、同步、远程调用、撤销） |
| POST | `/api/pair/codes` | 生成 6 位一次性配对码，body 可带 `ttlSecs`（60–3600，默认 600） |
| POST | `/api/pair/claim` | **免令牌**：对端拿配对码来换取设备身份 |

`POST /api/pair/codes` 响应：

```json
{ "code": "772395", "expiresAt": "2026-11-28T04:05:11.367Z", "ttlSecs": 600 }
```

`POST /api/pair/claim` 请求与响应：

```json
// 请求
{ "code": "772395", "name": "笔记本", "platform": "linux-x86_64",
  "secretHash": "<sha256(共享密钥) 的 64 位十六进制>",
  "baseUrl": "http://192.168.1.20:7787", "syncKey": "<48 位共享密钥>" }
// 响应
{ "deviceId": "dev_ca51d12f80ee4c62bef8935416b10645",
  "scopes": ["sync", "remote_tools"],
  "peer": { "id": "dev_5a94a0c5ab2a49528d153d11e084b428", "name": "本机",
            "platform": "linux-x86_64", "scopes": ["sync", "remote_tools", "admin"],
            "baseUrl": "http://127.0.0.1:7787" },
  "pairedAt": "2026-11-28T03:55:11.420Z" }
```

规则：配对码一次性、10 分钟过期、错 5 次作废；`admin` 能力不会通过配对下发；`syncKey` 双方各存一份，是本机与对端之间同步包的密钥来源。

### 同步包

| 方法 | 路径 | 用途 |
|---|---|---|
| GET | `/api/sync/info` | `{schema, device, secretFingerprint, peers, pendingConflicts}` |
| POST | `/api/sync/export` | `{sessionId, peerId?}` → `{bundleId, bytes, sha256, path, createdAt}` |
| GET | `/api/sync/bundles/{id}/download` | 下载 `.lumen` 二进制（`application/octet-stream`） |
| POST | `/api/sync/import` | `{bundleBase64, mergeInto?, titleSuffix?}` → 统计 |
| POST | `/api/sync/push` | `{bundleId, deviceId}`：推送到对端 `/api/sync/import` |
| GET | `/api/sync/bundles?sessionId=&limit=` | 导出/导入历史 |

包格式：默认 `b"LMNSYNC2"` + 12 字节 nonce + AES-256-GCM 密文，密钥 `HKDF-SHA256(共享密钥, "lumen-sync-v2")`，AAD 为魔数；`LMNSYNC1`（`"lumen-sync-v1"`）仍可读，按 `schema=1` 的会话包处理。单包上限 64 MiB，请求体上限 96 MiB。

导入语义：

- 不传 `mergeInto` → **新建会话**（标题加 ` · 导入`，`parentSessionId` 指回源会话，`meta.importedFrom`）。
- 传 `mergeInto` → 按 `seq` 对齐：内容相同计 `skipped`；同 `seq` 但内容不同写一条 `syncConflicts`（`entity="message"`, `entityId="seq:N"`）并保留本地，新 `seq` 追加。
- 记忆按内容去重写为 global；`ContentPart::File` 只保留 `name/mime/size/extracted_text`，不携带本地绝对路径。

导入响应示例：

```json
{ "sessionId": "s_9f0c…", "created": true, "messages": 4, "skipped": 0,
  "blocks": 0, "memories": 1, "conflicts": 0, "source": "bundle" }
```

### 冲突裁决（conflicts）

冲突由导入产生，没有「直接建一条冲突」的接口（`POST /api/sync/conflicts` 不存在，别照猜）。消息冲突（`entity="message"`、`entityId="seq:N"`）和插件状态冲突（`entity="plugin"`、`entityId=<插件 id>`）进的是同一个池子，只有下面五条端点：

| 方法 | 路径 | 请求体 | 作用 | 会不会动数据 |
|---|---|---|---|---|
| GET | `/api/sync/conflicts?sessionId=&pendingOnly=` | — | 冲突列表；`pendingOnly` 默认 `true`，传 `false` 连已裁决的一起返回 | 不改 |
| GET | `/api/sync/conflicts/stats` | — | 计数：`{pending, resolved}` | 不改 |
| POST | `/api/sync/conflicts/prune` | `{olderThanDays, dryRun?}` | 删除阈值之前**已裁决**的历史冲突；`dryRun` 只报会删多少 | 删 `sync_conflicts` 行 |
| POST | `/api/sync/conflicts/{id}/resolve` | `{resolution: "local"\|"remote"\|"merged"\|"dismissed"}` | **只改裁决状态**，任何实体都能用 | 不改，`remote` 也不会写回 |
| POST | `/api/sync/conflicts/{id}/apply` | 同上 | 只服务 `entity="plugin"` 的冲突：`remote` 会把包里那份**写回本机**，`local` 只记状态 | `remote` 时写回该插件的 `enabled` + `config` |

分工要点：

- **`/resolve` 是旧语义，纯记账**：把 `resolution` 从 `pending` 改成给定值并盖 `resolved_at`；`dismissed` 只是移出待处理（协作页不再提示），两边数据都不动。消息冲突只能走它。
- **`/apply` 是 0.20.0 新加的、会落地的那条**：只接受 `entity="plugin"`，别的实体喂进来直接 400 并指回 `/resolve`；`remote` 时按插件清单逐键校验后写回（`"••••"` 掩码一律跳过、保留本机当前值），返回 `{id, resolution, applied}`，`applied` 表示本机状态是否真被改动；`local`/`merged`/`dismissed` 只记状态。
- 两条裁决端点都在 `resolution` 已是终态时返回 **409**（`冲突 xxx 已处理`），重复点不会二次落地。
- 插件状态导入覆盖本机配置时会自动留一条 pending 冲突，所以协作页会看到它。

**保留策略**：

- `pending` 冲突**永远保留**，`prune` 的删除条件固定为 `resolution != 'pending'`（存储层的 `keep_pending` 只是把这条契约显式化，传 `false` 也不会删 pending）。没人裁决的冲突不会被时间清理掉。
- 已裁决冲突由调用方决定保留多久：协作页「清理已裁决」按钮与 CLI `plugin sync prune` 默认 30 天，API 可以传任意 `olderThanDays`；返回 `{removed, pending, resolved, olderThanDays, dryRun}`，`removed` 是本次删除（或 `dryRun` 时预计删除）的行数。
- `olderThanDays=0`（含负数）按「只清 **1 小时前**」处理，避免 `0` 被理解成「全部清空」而误删刚裁决的记录。时间比较走 SQLite `julianday(created_at)`，兼容不同精度/时区的历史时间串。

### 插件状态同步（plugin-state）

插件状态（启用情况 + 配置）走**同一条加密通道**，用明文里的 `kind` 区分载荷类型，所以不需要第二套密钥/配对流程。

| 方法 | 路径 | 用途 |
|---|---|---|
| POST | `/api/sync/plugin-state/export` | `{peerId?, includeSecrets?, includeHistory?}` → `{sealedBase64, plugins, redacted, peer, history}` |
| POST | `/api/sync/plugin-state/import` | `{sealedBase64, dryRun?, includeHistory?}` → `{applied, skipped, dryRun, conflicts, historyEntries}` |
| POST | `/api/sync/plugin-state/push` | `{deviceId, includeSecrets?, includeHistory?}`：**现导现推**到对端 `/api/sync/plugin-state/import` |

裁决插件状态冲突走上面「冲突裁决」表里的 `/apply`。

包格式（`schema=2`）：

```
LMNSYNC2 | 12 字节 nonce | AES-256-GCM({schema:2, kind:"plugin-state", deviceId, generatedAt,
                                          includeSecrets, includeHistory, plugins:[…], redacted:[…],
                                          history:{ "<pluginId>": [{file, capturedAt, values, redacted}] }})
```

- 密钥 `HKDF-SHA256(共享密钥, salt="lumen-sync-v2", info="bundle")`，AAD 为魔数；不传 `peerId` 时用本机 `data_dir/secret.key`，传了就用该配对设备的 `meta.syncKey`（对端才解得开）。
- 兼容：`LMNSYNC1` 老包按 `schema=1` + `kind="session"` + `HKDF(…, "lumen-sync-v1")` 处理，仍可导入；明文缺 `kind` 时当会话包。`kind` 不是 `session`/`plugin-state` → 400，文案带实际值：`不认识的同步包类型 \`bogus\`；只支持 session / plugin-state`。
- **密钥默认不传**：清单里 `secret = true` 的配置键在导出侧挖掉，只有键名进 `redacted`；导入时该键保留本机原值。要连密钥一起同步必须显式 `includeSecrets: true`。
- **配置历史随包**（0.29）：`includeHistory: true` 时每个插件带最多 20 条快照，响应里的 `history` 是条数。历史里的 secret **始终**掩码（不受 `includeSecrets` 影响）；导入侧 `includeHistory: true` 才合并，同名 `file` 跳过、按 `capturedAt` 合并后仍保留最新 20 条，`redacted` 键回填目标机当前值，`dryRun` 不写文件。响应里的 `historyEntries` 是这次真正写入的条数。CLI 对应 `lumen plugin sync export|import --history`。详见 [插件配置历史随同步包](features/plugin-config-history-sync.md)。
- **只对齐已安装插件**：包里出现、本机没装的插件进 `skipped`（`reason: "本机没有安装这个插件"`），不自动安装（插件安装仍要过市场校验）。
- 配置按键覆盖：包里出现的键覆盖本机，未出现的键保留；覆盖后按清单校验类型，失败整条请求 400。
- **覆盖即冲突**：导入（非 `dryRun`）真的改动了本机已有配置或启用状态时，逐条写一条同步冲突，与消息冲突同一个池子、同一套裁决接口：
  - `entity: "plugin"`、`entityId: <插件 id>`、`sessionId: ""`（插件状态是设备级事实，不属于会话；库里 `session_id` 存 `NULL`）。
  - `local: {enabled, config}` 是**导入前**的本机值，`remote: {enabled, config}` 是包里的值；两边的密钥类配置都换成 `"••••"`（`redacted` 里的键名同样占位），所以冲突列表里不会漏出密钥。
  - 值没变（按清单补默认值后比较）不产生冲突；`dryRun` 一条都不写；冲突写入失败只记 `warn`，导入本身照旧成功。响应里的 `conflicts` 是这次写出的条数。
  - 裁决走 `POST /api/sync/conflicts/{id}/apply`：`local` 只标记、本机值不动；`remote` 把 `remote` 那份配置与启用状态写回本机（逐键过清单校验，`"••••"` 一律跳过、保留本机当前值）；`merged`/`dismissed` 只标记。`applied` 表示是否真的改了本机状态。
  - 旧的 `POST /api/sync/conflicts/{id}/resolve` 语义不变（任何实体都只改状态）；把非 `plugin` 冲突喂给 `/apply` 会 400 并指回 `/resolve`。
- `dryRun: true` 只报告会发生什么，不写入 `plugin-config/`、不改启用状态。
- `push` 不落盘：不写 `data_dir/sync/*.lumen`、不写 `syncBundles` 历史（包只有几 KiB，随时可重导）；对端地址取设备行的 `baseUrl`，鉴权同会话包推送（共享密钥封包，不带额外令牌头）。审计写一条 `deviceEvents`（`action="sync_export"`，`detail` 带 HTTP 状态）。

导出（密钥已抹）：

```json
{"sealedBase64":"TE1OU1lOQzJfFLIIJ7k1S53c…","plugins":1,"redacted":["api_key"],"peer":null,"history":2}
```

明文（用本机 `secret.key` 解开后）：`{"schema":2,"kind":"plugin-state","plugins":[{"id":"probe","version":"0.1.0","enabled":true,"config":{"endpoint":"http://seed.local"},"redacted":["api_key"]}],"redacted":["api_key"]}` —— `api_key` 只剩键名。

导入：

```json
{"applied":[{"id":"probe","enabled":null,"configKeys":["endpoint"]}],"skipped":[],"dryRun":false,"conflicts":1,"historyEntries":2}
```

`enabled` 为 `null` 表示本机状态与包里一致、没有改动；`configKeys` 只列包里实际出现的键；`conflicts` 是这次写出的插件状态冲突条数（示例里 1 条：`endpoint` 被覆盖了）。

裁决：

```json
{"id":"cf_2a91…","resolution":"remote","applied":true}
```

推送：

```json
{"ok":true,"deviceId":"dev_c7f4…","plugins":1,"redacted":["api_key"],
 "remote":{"applied":[{"id":"probe","enabled":null,"configKeys":["endpoint"]}],"skipped":[],"dryRun":false,"conflicts":0}}
```

### 远程工具

| 方法 | 路径 | 用途 |
|---|---|---|
| GET | `/api/remote/tools` | `{defaults, available, note}`：默认只读清单与全部可选工具 |
| PUT | `/api/devices/{id}/remote-tools` | `{tools:[…]}`，写进对端 `meta.remoteTools` |
| POST | `/api/remote/tools/{tool}/call` | **免令牌**，靠票据鉴权，供对端调用本机工具 |

请求头（调用方发给被调用方）：`x-lumen-device`（**调用方自己的**设备 ID）、`x-lumen-timestamp`（Unix 秒，±300 s）、`x-lumen-signature`（`HMAC-SHA256(syncKey, "{ts}\n{body}")` 十六进制）。失败统一 401，并写入 `denied` 审计。

对端工具在本机工具表里长这样：`remote__{deviceId}__{tool}`（例如 `remote__dev_ca51…__time_now`），来源标记 `{type:"mcp", server:"remote:笔记本", tool:"time_now"}`，调用一律走审批（`ask`），默认 allowlist 为 `fs_read/fs_list/fs_glob/fs_grep/time_now`。

### CLI

```bash
lumen pair code                      # 生成本机配对码（默认 10 分钟）
lumen pair join http://host:7787 --code 772395 [--base-url http://本机:7787]
lumen device list [--json] [--all]
lumen device revoke dev_xxx --yes
```

`pair join` 会在本机登记对端设备并保存共享密钥；`--base-url` 用于告诉对端怎么回连你（默认按 `--host/--port` 或 `LUMEN_PORT` 推断）。

## 待确认与裁决（Approvals）

系统里有两类「等你点头」的动作：**工具审批**（回合里要执行危险工具）和**插件页面动作**（页面上点了会改机器的按钮）。它们共用一张表和**一个裁决入口**。

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/api/approvals/inbox?source=tool\|page` | 待确认收件箱：两类合起来，`detail` 已脱敏（密钥/令牌 → `••••`）并截 200 字符；`source` 只返回对应来源（非法值 400），响应里的 `counts` 跟着过滤走；**只读**（不顺手清过期项） |
| `POST` | `/api/approvals/resolve` | 唯一裁决入口，按 `id` 前缀分流（`pa_` → 页面动作，其余 → 工具审批）；页面动作带 `scope=always` → 400，且不消费令牌 |
| `POST` | `/api/approvals/resolve-batch` | 批量裁决：逐条复用同一段逻辑，固定 200，单条失败只进 `results[].code`（详见「批量裁决」一节） |
| ~~`GET`~~ | ~~`/api/approvals`~~ | **0.56.0 已删除**，现在回 404；请用 `GET /api/approvals/inbox` |
| `POST` | `/api/approvals/{id}` | 工具审批裁决（旧端点，保留；内部走同一段逻辑） |
| `POST` | `/api/plugins/{id}/pages/{name}/actions/{tool}/confirm` | 页面动作确认（旧端点，保留） |
| `POST` | `/api/plugins/page-actions/{id}/cancel` | 页面动作取消（旧端点，保留） |

收件箱响应：

```json
{
  "counts": { "tool": 1, "page": 0 },
  "items": [{
    "source": "tool",
    "id": "18b2e4a0f9c3475f8c6d5c2a1b0e9f8d",
    "title": "工具审批：shell",
    "subject": "shell",
    "sessionId": "s_…",
    "sessionTitle": "看看磁盘",
    "createdAt": "2026-12-01T01:20:11.004Z",
    "expiresAt": "2026-12-01T01:30:11.004Z",
    "remainingMs": 597042,
    "detail": "{\"cmd\":\"df -h\"}",
    "resolve": {
      "allow": { "method": "POST", "path": "/api/approvals/resolve", "body": { "id": "18b2…", "decision": "allow" } },
      "deny":  { "method": "POST", "path": "/api/approvals/resolve", "body": { "id": "18b2…", "decision": "deny" } }
    }
  }]
}
```

裁决请求：

```jsonc
POST /api/approvals/resolve
{ "id": "pa_915b…", "decision": "allow", "scope": "once" }   // scope 可选：once（默认）| always（只对工具审批有意义；页面动作带 always → 400）
```

收件箱条目的 `source` 决定「能画哪些按钮」：`"tool"` 可以给「始终允许」，`"page"` 不行——页面动作的令牌一次性、且没有回合上下文，`always` 落不到任何可复用的授权上（带上就是 400）。所以 `source:"page"` 的 `resolve.allow.body` 里也不带 `scope`，缺省即 `once`；前端按 `source` 判断即可，不需要额外的布尔字段。

| 状态 | 响应 | 什么时候 |
| --- | --- | --- |
| 200 | `{"id","source":"tool|page","decision":"allow|deny","state":"resolved"}` | 正常裁决 |
| 400 | `{"error":"未知的 decision：maybe（可选 allow / deny）","code":"bad_request"}` | `decision` 不是 allow/deny |
| 400 | `{"error":"页面动作的令牌是一次性的，不能 scope=always；请改用 scope=once（页面动作没有回合上下文，always 落不到任何可复用的授权上）","code":"bad_request"}` | 页面动作（`pa_`）带 `scope=always`（allow/deny 都一样）；**校验在取令牌之前，令牌不会被消费**，随后可用 `once` 正常裁决 |
| 404 | `{"error":"待确认 … 不存在或已处理（一次性令牌可能已经用掉了）","code":"not_found"}` | id 不存在、已裁决、或被动停止收走 |
| 410 | `{"error":"这条待确认已经过期，请让发起方重试","code":"gone"}` | 过期（页面动作 TTL 120 秒；工具审批默认 600 秒，`LUMEN_APPROVAL_TTL_SECS` 可改） |

**过期语义**：过期项不再出现在收件箱里，但后端留 5 分钟「墓碑」（最多 512 条），好让裁决回 410 而不是 404——「过期」和「没这条」对用户是两件事。页面动作的 `scope=always` 是**强校验**：单条与批量入口都回 400，并在取令牌之前就拒掉，所以一次误请求不会吃掉用户的待确认动作；理由不是「实现麻烦」，而是页面动作没有回合上下文，`always` 落不到任何可复用的授权上。

**待确认的三个状态码别混**：`400` 是旧的页面动作 confirm 的「这个号压根没发过」（含被容量挤掉的旧令牌），`410` 是它自己的「发过但已经不能用了」（过期，或已裁决——allow / deny / 错配消耗都写在库里的 `resolved_at` 上，所以**重启后依然是 410**），`404` 是统一入口与 cancel 的「没有这个号 / 已经处理过」（统一入口对已裁决沿用 404 口径）。前端统一口径：`400`/`410` 都当「这条失效了」处理——**唯一的例外**是统一入口那条「页面动作的令牌是一次性的，不能 scope=always」的 400：它只否定了这次请求的 `scope`，令牌还在，用户改点「允许执行」（`once`）照样能成，所以别把行从列表里删掉，按 `error` 文案区分即可。

## 出网与代理（Network）

所有出网请求共用一个客户端，配置存在 `settings.network`。

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/api/network` | 当前生效的代理状态：`{proxy,noProxy,connectTimeoutSecs,description,usesProxy,envProxy,defaultProbeUrl}` |
| `POST` | `/api/network/test` | 用当前客户端真发一次请求，验证链路。body `{url?}`，默认 `https://api.minimax.io/v1/models` |

`POST /api/network/test` 响应：

```json
{
  "ok": true,
  "status": 401,
  "latencyMs": 612,
  "url": "https://api.minimax.io/v1/models",
  "description": "代理 http://127.0.0.1:7890",
  "usesProxy": true,
  "detail": "链路已通（上游返回鉴权失败，属正常：只验证连通性）"
}
```

失败时 `ok: false`、`status: 0`，并带 `error`（`连接超时：…` / `连不上：…` / `请求未发出：…`）。401/403 归为「链路已通」，因为它只验证网络，不验证密钥。

```bash
# 临时切到本机 Clash，换成内网直连名单
curl -X PATCH http://127.0.0.1:7787/api/settings -H 'content-type: application/json' \
  -d '{"network":{"proxy":"http://127.0.0.1:7890","noProxy":"localhost,127.0.0.1,*.internal"}}'

# 真发一次请求看通不通
curl -X POST http://127.0.0.1:7787/api/network/test -H 'content-type: application/json' -d '{}'
```

```ts
export interface NetworkSettings {
  proxy?: string | null;
  noProxy?: string | null;
  connectTimeoutSecs?: number | null;
}
export interface NetworkStatus {
  proxy: string; noProxy: string; connectTimeoutSecs: number;
  description: string; usesProxy: boolean; envProxy: string | null; defaultProbeUrl: string;
}
export interface NetworkProbe {
  ok: boolean; status: number; latencyMs: number; url: string;
  description: string; usesProxy: boolean; detail?: string; error?: string;
}
```

## 会话定时任务（Session Schedules）

让某个会话按固定间隔自动跑一段提示词（「每 10 分钟看一眼构建队列」）。存的是**秒数**不是
cron：cron 要额外解释时区、`*/N` 与「错过的那几轮补不补」，而这批任务的间隔是刻意的
「每隔多久看一眼」，秒数一列就能答完。路由实现见
`crates/lumen-api/src/routes/schedules.rs`，规则（校验、`nextRunAt` 算法、到期挑选）全在
`lumen-store/src/session_schedules.rs`，CLI `lumen schedule` 走同一套，所以同一句话在三个
入口逐字一致。

**挂 `/api/session-schedules` 而不是 `/api/schedules`**：后者已被 0.94.0 的编排计划占用
（`teams.rs` 的 GET/POST/PATCH，语义是「到点跑 workflow」，要 `rootSessionId` + `workflowId`
+ `cron`）。axum 的 matchit 不允许同一路径同一方法挂两个 handler，会直接 panic，所以两条
资源必须分开；表名 `session_schedules` 与路径同名。

| 方法和路径 | 用途 | 请求 / 查询 | 成功 | 业务错误 |
| --- | --- | --- | --- | --- |
| `GET /api/session-schedules` | 列出定时任务 | `?session=<会话 id>`（空串 = 不过滤） | `{items: Schedule[], count}` | — |
| `POST /api/session-schedules` | 新建 | `{sessionId, name, prompt, everySecs, enabled?}` | 201 `Schedule` | 400 `bad_request`：`everySecs` 越界 / `name` 空 / `prompt` 空或过长；404 `not_found`：`sessionId` 不存在 |
| `GET /api/session-schedules/{id}` | 单条 | — | `Schedule` | 404 `not_found` |
| `PATCH /api/session-schedules/{id}` | 局部更新（只传要改的字段） | `{name?, prompt?, everySecs?, enabled?}` | `Schedule` | 400 `bad_request`；404 `not_found` |
| `DELETE /api/session-schedules/{id}` | 删除 | — | **204**（无响应体） | 404 `not_found` |
| `POST /api/session-schedules/{id}/run` | **只置到期**，不同步执行 | — | `{due: true, schedule}` | 400 `bad_request`：任务已禁用；404 `not_found` |
| `POST /api/session-schedules/{id}/resume` | 恢复被**自动暂停**的任务（0.102.0）：`enabled = true` + 清空 `pausedReason`，**不动** `nextRunAt`；0.104.0 起同时写下 `recoveredAt = now`（「恢复的时刻」，见「恢复后的对比」） | — | `Schedule`（更新后） | 404 `not_found` |
| `GET /api/session-schedules/{id}/runs` | 最近 N 轮运行历史（0.99.0）；0.104.0 起每项还带 `verdict` / `baselineRuns` / `baselineOk`（恢复后第一次对比的结论与它的基线） | `?limit=1..200`（缺省 20） | `{count, items: ScheduleRun[]}` | 400 `bad_request`：`limit` 不是 1–200 的整数（`limit 必须是 1–200 的整数`）；404 `not_found` |
| `GET /api/session-schedules/{id}/rescue` | **抢救建议**（0.103.0）：为什么被暂停、下一步改什么、草稿提示词。**只读**，不改任务、不恢复。0.105.0 起多带 `previousPrompts`（被替换掉的旧提示词，最新在前、最多 5 条、不含当前这一版） | — | `{schedule, pausedReason, runs, diagnosis, suggestions, draftPrompt, alreadyHasClause, previousPrompts}` | 404 `not_found`（未知 id） |
| `GET /api/session-schedules/{id}/attempts` | **恢复尝试时间线**（0.105.0）：只含带 `verdict` 的行（= 每次恢复后的第一轮）+ 一句纯算出来的趋势建议。0.106.0 起每项带 `promptIndex`（这次恢复用的是第几版提示词），并固定附带 `versions[]`（每一版提示词的战绩）。**只读** | `?limit=1..50`（缺省 10，只截 `items`） | `{items: RecoveryAttempt[], trend: RecoveryTrend, versions: PromptVersion[]}` | 400 `bad_request`：`limit` 不是 1–50 的整数（`limit 必须是 1–50 的整数`）；404 `not_found` |
| `GET /api/session-schedules/insights` | **跨任务停因透视**（0.108.0）：按 `stopReason` 把所有任务在窗口内的轮次归堆，回答「另外几条任务是不是也卡在同一个地方」。**只读**，没有 `limit` | `?days=1..365`（缺省 30） | `{days, since, runs, tasks, byStopReason: StopReasonBucket[], targets: InsightTarget[], advice: string[], capacity: CapacityFollowup | null}` | 400 `bad_request`：`days` 不是 1–365 的整数（`days 必须是 1–365 的整数`）；**没有 404**（这条路径没有 `id`） |

`Schedule`（`SchedulePatch` 是同一形状去掉 `id` / `sessionId` / 时间戳，全部可选）：

| 字段 | 类型 | 必填 | 默认 | 说明 |
| --- | --- | --- | --- | --- |
| `id` | string | — | — | `sched_` + 32 hex |
| `sessionId` | string | POST 是 | — | 归属会话；建任务时会话必须存在 |
| `name` | string | POST 是 | — | 去首尾空白后 1..=80 字符；空 → `name 不能为空` |
| `prompt` | string | POST 是 | — | 去首尾空白后 1..=8000 字符；空 → `prompt 不能为空` |
| `everySecs` | 整数 | POST 是 | — | **60..=2592000**（1 分钟 .. 30 天），越界 400 `everySecs 必须在 60 到 2592000 之间（秒）`，不裁剪 |
| `enabled` | boolean | 否 | `true` | 禁用中的任务不会被领走，也不能手动置到期。手工 PATCH `enabled`（true 或 false）会清空 `pausedReason`——「我主动关的」与「系统替我关的」必须能区分 |
| `pausedReason` | string \| null | — | null | 自动暂停的原因（0.102.0），例如 `连续 5 轮没有产出`；**只用于展示**，不参与调度判定。只由调度器经 `pause_session_schedule` 写入，手工 PATCH / `resume` 后是 `null` |
| `recoveredAt` | string \| null | — | null | 「恢复的时刻」（0.104.0）。`POST …/resume` 写 now，恢复后的**第一轮运行被记下来之后**清回 `null`。它不是审计字段而是开关：非 `null` = 「下一轮要做对比」。**不影响 `nextRunAt`**——恢复不是重置周期 |
| `nextRunAt` | string | — | `now + everySecs` | RFC3339 毫秒；只在「改 `everySecs`」或「`enabled` false→true」时从 now 重算 |
| `lastRunAt` | string \| null | — | null | 最近一次**真正执行**的时刻 |
| `lastError` | string \| null | — | null | 最近一轮的失败摘要；成功一轮清回 null |
| `runs` | 整数 | — | 0 | 真正跑过的轮数；`/run` **不增** |
| `createdAt` / `updatedAt` | string | — | — | RFC3339 毫秒 |

三条时间表规则（都是「用户以为的默认」而不是实现方便）：

1. **创建不立刻跑**。`nextRunAt = now + everySecs`。若创建即到期，「每分钟」的配方会在保存
   瞬间凭空打一发，用户会当成 bug；
2. **改字不重置节奏**。只改 `name` / `prompt` 时 `nextRunAt` 原样不动——否则改个错字就把
   下一次触发推后一整个周期；
3. **禁用保留截止时刻，重新启用才从 now 重算**。禁用期间「欠下」的轮次不会补跑（补跑
   一串只会把队列灌满），重新启用等于「从现在开始，隔 `everySecs` 再来」。

`/run` 的语义值得单说：它**不执行**，只把 `nextRunAt` 拉到 `now` 并回 `{due: true}`，
`runs` / `lastRunAt` 都不动。真正那一轮由服务端调度器的下一次 tick（≤30 秒）领走。理由有
两条：一轮对话几十秒到几分钟，塞进 HTTP 请求必然撞超时，重试还会把同一件事做两遍；更重要的是
「手动触发」若自己跑执行逻辑，就和定时触发成了两条代码路径，早晚在 `runs` 怎么涨、
`lastError` 谁写上分叉。CLI 的 `lumen schedule run <id>` 与它同语义。

错误文案（store 一处产出，HTTP 的 `error` 与 CLI 的 `✗ …` 都是这一句）：

| 触发条件 | `code` | `error` |
| --- | --- | --- |
| `everySecs` 不在 60..=2592000 | `bad_request` | `everySecs 必须在 60 到 2592000 之间（秒）` |
| `name` 去空白后为空 | `bad_request` | `name 不能为空` |
| `name` 超 80 字符 | `bad_request` | `name 最多 80 个字符（当前 N 个）` |
| `prompt` 去空白后为空 | `bad_request` | `prompt 不能为空` |
| `prompt` 超 8000 字符 | `bad_request` | `prompt 最多 8000 个字符（当前 N 个）` |
| `sessionId` 为空 | `bad_request` | `sessionId 不能为空` |
| `sessionId` 指向的会话不存在 | `not_found` | `会话 <id> 不存在` |
| `id` 不存在（GET/PATCH/DELETE/run/resume） | `not_found` | `定时任务 <id> 不存在` |
| 对禁用任务 `POST …/run` | `bad_request` | `定时任务「<name>」已禁用，先启用再手动触发` |

## 自动暂停与恢复（0.102.0）

连续几轮没有产出时，调度器会替用户把任务停下来：迁移 v23 给 `session_schedules` 加了
`paused_reason TEXT`，`pause_session_schedule(id, reason)` 一条 `UPDATE` 同时写
`enabled = 0` 与原因。**没有 `POST …/pause` 路由**：暂停是调度器的判断（人想停就是「停用」，
走已有的 PATCH），把它做成公共端点只会让「手滑暂停」和「系统保护」混在同一个动作里。

```sql
-- 自动暂停
UPDATE session_schedules SET enabled = 0, paused_reason = ?2, updated_at = ?3 WHERE id = ?1;
-- 恢复（人工点「开始」与自动暂停后恢复是同一条路径）
UPDATE session_schedules SET enabled = 1, paused_reason = NULL, updated_at = ?2 WHERE id = ?1;
```

`POST /api/session-schedules/{id}/resume` 返回更新后的整行，未知 id → 404。它**不改
`nextRunAt`**：自动暂停往往发生在一串失败之后，`nextRunAt` 早已过去，恢复后的下一个 tick
就会领走它——这正是用户点「开始」时期待的「马上跑一轮」；还没到点则保持原节奏，点一下按钮
不会重置周期。

`pausedReason` 只有两种来源：调度器写入（展示原因），以及任何一次人工写 `enabled` / `resume`
把它清回 `null`。列表、详情与 openapi 的 `Schedule` 都带这个键（可空），客户端按 `=== null`
判断「不是系统停的」。

## 最近一次结果

0.97.0（迁移 v20）给定时任务加了「上一次跑出什么」，两个字段落在 `Schedule` 里（与
`lastError` 同一形状，camelCase、可空、**永远出现在响应里**）：

| 字段 | 类型 | 默认 | 说明 |
| --- | --- | --- | --- |
| `lastMessageId` | string \| null | null | 最近一次**成功**一轮产出的消息 id；失败轮不覆盖 |
| `lastSummary` | string \| null | null | 最近一次**成功**一轮的一句话摘要；失败轮保留上一次成功的值 |

三条语义（服务端一处保证，HTTP / CLI `--json` / 页面读的都是这两列）：

1. **只在成功时覆盖**。写入用 `COALESCE(新值, 旧值)`，失败轮不带产出，于是保留上一次
   成功的值——失败行能同时显示「上次跑出来的东西」与「这次为什么失败」；
2. **`lastError` 的写法相反**：成功一轮清回 `null`，失败一轮覆盖成这次的摘要。所以一条
   失败行可以**同时**有 `lastError`（这次为什么失败）与上一次成功的 `lastSummary`——这
   正是要的效果；只有从没成功过的任务三者才都是 `null`；
3. **`runs` 不变**：成功、失败都加一；`POST …/run` 仍然只置到期，不增计数、不写这两列。

序列化不 skip 空值，所以「从没成功过」是 `null` 而不是缺键，客户端按 `=== null` 判断即可：

```json
{
  "id": "sched_0123456789abcdef0123456789abcdef",
  "sessionId": "ses_0123456789abcdef0123456789abcdef",
  "name": "早上总结",
  "everySecs": 600,
  "enabled": true,
  "lastRunAt": "2026-12-05T01:00:00.000Z",
  "nextRunAt": "2026-12-05T01:10:00.000Z",
  "lastError": "provider 502：upstream timeout",
  "lastMessageId": "msg_0123456789abcdef0123456789abcdef",
  "lastSummary": "昨天的构建结论：3 个队列全绿",
  "runs": 42,
  "pausedReason": null,
  "recoveredAt": null,
  "createdAt": "2026-12-01T01:00:00.000Z",
  "updatedAt": "2026-12-05T01:00:00.000Z"
}
```

新建任务的响应里这两个键就是 `null`：

```json
{ "lastMessageId": null, "lastSummary": null, "lastError": null, "runs": 0 }
```

老库（schema ≤ v19）升级后自动跑 v20，历史行两列都是 `null`（不回填）——「升级前跑过的
那几轮没记产出」是事实，编一个空串反而会让页面显示成「跑过但没内容」。

## 运行历史

0.99.0（迁移 v21）给每个任务留一份「最近 N 轮」的记录：新表 `session_schedule_runs`，
**一行一轮**。`runs` 计数与 `lastSummary` / `lastError` 都是单值，翻不回「上一轮」——
「最近 30 轮里几次空产出」这类问题只有逐轮行答得出来。0.100.0（迁移 v22）又给每行补了
`steps` / `stopReason`：光有 `outcome` 说不清一个 `empty` 是怎么来的。

```sql
CREATE TABLE IF NOT EXISTS session_schedule_runs (
  id TEXT PRIMARY KEY,
  schedule_id TEXT NOT NULL,
  ran_at TEXT NOT NULL,
  outcome TEXT NOT NULL CHECK (outcome IN ('ok','empty','failed')),
  message_id TEXT,
  error TEXT
);
CREATE INDEX IF NOT EXISTS idx_session_schedule_runs_by_schedule
  ON session_schedule_runs (schedule_id, ran_at DESC);
```

0.100.0（迁移 v22）再加两列，记录「跑了几步」与「停在哪」：

```sql
ALTER TABLE session_schedule_runs ADD COLUMN steps INTEGER NOT NULL DEFAULT 0;
ALTER TABLE session_schedule_runs ADD COLUMN stop_reason TEXT;
```

`steps` 是 `i64`（SQLite `INTEGER`），旧行默认 0 表示「升级前没记录」。
`stop_reason` **没有 CHECK 约束**：它是诊断标签，不是状态机；写入侧（调度器）保证取值
集合 `text | tools | max_steps | empty | canceled | error`，将来多一个标签不需要迁移。

**没有外键**：任务删掉之后历史多留一会儿更好排障，清理由 `DELETE
/api/session-schedules/{id}` 顺手做（同一个事务里先删任务行、再删它的历史）。

**每任务只留最新 50 条**（`SCHEDULE_RUNS_PER_TASK`）。剪枝跟着写入走，一条 SQL：

```sql
DELETE FROM session_schedule_runs WHERE schedule_id = ?1 AND id NOT IN
  (SELECT id FROM session_schedule_runs WHERE schedule_id = ?1
   ORDER BY ran_at DESC, id DESC LIMIT 50);
```

`GET /api/session-schedules/{id}/runs?limit=20` 返回 `{ "count": n, "items": [ … ] }`，
按 `ranAt` 降序、`id` 兜底（最新在前）。`count` 是**本次返回的条数**，不是历史总数——
历史被 50 条上限剪过，报「总数」会让人以为能翻页。

`limit` 缺省 20，显式值必须是 1–200 的整数：`0` / `201` / `-1` / `abc` / `1.5` / 空串
一律 400 `bad_request`，消息固定为 `limit 必须是 1–200 的整数`，**不静默 clamp**。
任务不存在 → 404 `not_found`（`定时任务 {id} 不存在`），不是空数组：删掉的任务再查历史
回 `{count:0,items:[]}` 会被误读成「任务还在，只是最近没跑过」。`limit` 的 400 排在
404 之前——请求本身不合法时，先谈它是怎么写的。

`ScheduleRun`：

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `id` | string | `srun_` + 32 hex |
| `scheduleId` | string | 归属任务 |
| `ranAt` | string | 这一轮的 RFC3339 毫秒时刻；排序键，字典序即时间序 |
| `outcome` | string | `ok` \| `empty` \| `failed`（小写字面量，库里有 CHECK 兜着） |
| `messageId` | string \| null | 这一轮产出的 assistant 消息 id；`empty` / `failed` 是 null |
| `error` | string \| null | 这一轮的报错摘要；`ok` / `empty` 是 null |
| `steps` | number | 这一轮执行了多少步（0.100.0）。旧库升级来的行是 `0`，表示没记录 |
| `stopReason` | string \| null | 这一轮为什么停下（0.100.0）；旧行 / 老调用方是 `null` |
| `verdict` | string \| null | 恢复后第一轮的对比结论（0.104.0）：`better` \| `same` \| `worse`。**只在「有 `recoveredAt` 的那一轮」有值**，其余轮次（含所有旧行）是 `null`；不做长期对比 |
| `baselineRuns` | number \| null | 这一轮拿来对比的基线：恢复**之前**该任务跑过多少轮（0.104.0）。没有对比时 `null`。不含这一轮自己 |
| `baselineOk` | number \| null | 基线里有多少轮 `ok`（0.104.0）。与 `verdict` 一起存，「better」才可复核 |

`stopReason` 的取值（由调度器写，库列不校验）：

| 值 | 含义 | 通常对应的 `outcome` |
| --- | --- | --- |
| `text` | 正常说完，有可展示的文本 | `ok` |
| `tools` | 只调了工具就停，这一轮没有话说 | `empty` |
| `max_steps` | 撞上步数上限 | `empty` |
| `empty` | 跑完但产出为空 | `empty` |
| `canceled` | 被用户/上层取消 | `empty` |
| `error` | 这一轮报错 | `failed` |

`empty` 只说得清「结局」，说不清「成因」：只调工具就停 / 撞上步数上限 / 被取消，
三者修法完全不同（改提示词 / 调大上限 / 不用修），所以要 `stopReason` 一起看。

三种结果各一条（同一任务的真实响应，最新在前）：

```json
{
  "count": 3,
  "items": [
    {
      "id": "srun_9f8e7d6c5b4a39281706f5e4d3c2b1a0",
      "scheduleId": "sched_0123456789abcdef0123456789abcdef",
      "ranAt": "2026-12-05T02:02:00.000Z",
      "outcome": "failed",
      "messageId": null,
      "error": "provider 502：upstream timeout",
      "steps": 1,
      "stopReason": "error",
      "verdict": "worse",
      "baselineRuns": 3,
      "baselineOk": 2
    },
    {
      "id": "srun_1a2b3c4d5e6f708192a3b4c5d6e7f809",
      "scheduleId": "sched_0123456789abcdef0123456789abcdef",
      "ranAt": "2026-12-05T02:01:00.000Z",
      "outcome": "empty",
      "messageId": null,
      "error": null,
      "steps": 3,
      "stopReason": "tools",
      "verdict": null,
      "baselineRuns": null,
      "baselineOk": null
    },
    {
      "id": "srun_00112233445566778899aabbccddeeff",
      "scheduleId": "sched_0123456789abcdef0123456789abcdef",
      "ranAt": "2026-12-05T02:00:00.000Z",
      "outcome": "ok",
      "messageId": "msg_0123456789abcdef0123456789abcdef",
      "error": null,
      "steps": 4,
      "stopReason": "text",
      "verdict": null,
      "baselineRuns": null,
      "baselineOk": null
    }
  ]
}
```

`empty` 与 `failed` 必须分开：`empty` 是「跑完了、没报错、但没有可展示的产出」，它不该
把任务标红；但连续多次 `empty` 说明提示词该改了——这正是 `lastError`（只看最后一轮）
答不出来的问题。`ok` 那条的 `messageId` 与任务行上的 `lastMessageId` 是同一条（后者只在
成功轮更新），所以「这一轮到底产出了什么」可以从历史里直接点进去。

命令行同一份数据：`lumen schedule runs <id> [--limit N] [--json]`（`--limit` 缺省 10、1–200，越界退 2；id 不存在退 1 并打 `定时任务 <id> 不存在`；`--json` 的 `items` 字段与上表逐个同名，`null` 的三个键原样保留）。

## 恢复后的对比（0.104.0）

到 0.103.0 为止，库里知道「下次什么时候跑」「这一轮为什么停」「最近 5 轮什么结局」，但拼
不出用户真正会问的那句话：

> 我改了提示词、点了恢复——到底有没有变好？

缺的不是数据，是**分界点**：历史里分不清哪一轮是改动之前的、哪一轮是改动之后的，所有轮次
混成一条曲线，只能凭感觉。迁移 v24 加四列：

```sql
ALTER TABLE session_schedules ADD COLUMN recovered_at TEXT;
ALTER TABLE session_schedule_runs ADD COLUMN verdict TEXT;
ALTER TABLE session_schedule_runs ADD COLUMN baseline_runs INTEGER;
ALTER TABLE session_schedule_runs ADD COLUMN baseline_ok INTEGER;
```

四列都**可空、都不回填**：没有对比就是「没比过」（`NULL`），不是「比平了」（`same`）。

### 恢复的时刻是个开关

`SessionSchedule.recovered_at`（`recoveredAt`）由 `POST …/resume` 写成 `now`，然后在
**恢复后的第一轮被记下来时**清回 `NULL`。所以：

- 非 `null` ⇒ 「下一轮才是对比的对象」。这正是「改完提示词恢复之后」能回答的前提；
- `resume` **照旧不动 `nextRunAt`**。两个字段分工不同：`nextRunAt` 说「下次什么时候跑」，
  `recoveredAt` 说「改动发生在什么时候」。恢复不是重置周期，这条规则没有被这一版改动。

清空和写历史在**同一个 `Immediate` 事务**里（`record_session_schedule_run`）。分成两次写，
中间崩一次就会让同一个恢复时刻标出两条「恢复后第一次」——一次对比错位比没有对比更糟。

失败路径同样要清：`mark_session_schedule_run`（以及它转调的
`record_session_schedule_result`）在写聚合列的同一个 `UPDATE` 里清掉 `recovered_at`。
不清的话，一次失败之后，「下一次成功」会被当成恢复后第一轮——用户看到的是一个记错时间的
对比。

### 结论怎么算

对比只做一次，尺子是 **`ok` 占比**：基线是 `baselineOk / baselineRuns`，这一轮是 `1/1`
（`ok`）或 `0/1`（`empty` / `failed`）。交叉相乘比较，不引入浮点：

```text
this_ok × baseline_runs  >  baseline_ok  →  better
this_ok × baseline_runs ==  baseline_ok  →  same
this_ok × baseline_runs  <  baseline_ok  →  worse
```

`baseline_runs` 为 0（恢复前一轮都没跑过）按 1 算：`ok` → `better`（从无到有），否则
`same`（本来就没产出过，谈不上变差）。

写侧（`RunVerdict::as_str`）只有三个字面量 `better` / `same` / `worse`；库列**没有 CHECK**
——和 `stop_reason` 同一个理由：它是结论标签，不是状态机。读侧（`ScheduleRun.verdict`）也
**不收成枚举**：历史是只读证据，遇到不认识的标签应当原样带出来，而不是让整次查询失败。

### 两条边界（写死在实现与测试里）

1. **`verdict` 只在「有 `recovered_at` 的那一轮」写**，之后所有轮次都是 `NULL`——**不做
   长期对比**。长期对比需要在某处记住基线，还会让「值不值得跑」随历史漂移；这里只回答一次
   「改动生效后的第一轮，比改动之前好还是差」。
2. **恢复后第一轮就是 `failed`，`verdict` 照样写**（`worse` 或 `same`）。缺了它，用户会
   把「没有对比」读成「没改好也没改坏」——那恰好是最需要结论的时刻。

`empty` 与 `failed` 在这一把尺子上同权（都不是产出），与「连续空产出」体检的口径一致：
「变好了没有」问的是产不产出，不是报没报错。所以「改完之后不再报错但依然没产出」是
`same`，不是 `better`。

### 一次真实对比

恢复前跑了 3 轮（2 轮 `ok`），改完提示词、`POST …/resume`，第一轮 `failed`：

```json
{
  "id": "srun_5e6f708192a3b4c5d6e7f8091a2b3c4d",
  "scheduleId": "sched_0123456789abcdef0123456789abcdef",
  "ranAt": "2026-12-05T03:10:00.000Z",
  "outcome": "failed",
  "messageId": null,
  "error": "provider 502：upstream timeout",
  "steps": 1,
  "stopReason": "error",
  "verdict": "worse",
  "baselineRuns": 3,
  "baselineOk": 2
}
```

客户端的读法：`GET …/runs` 里**最近一条带 `verdict` 的历史**就是「改动生效后的那一轮」，
不需要自己去找分界点；同一响应里的任务行 `recoveredAt` 已经是 `null`（开关用掉了）。
`baselineRuns` / `baselineOk` 一起返回，是因为「better」单独出现没法复核：三轮回两轮 `ok`
与三轮回零轮，同一个 `better` 的分量完全不同。

命令行同一份数据：`lumen schedule runs <id> --json` 的 `items` 与上表逐个同名，
`verdict` / `baselineRuns` / `baselineOk` 的 `null` 原样保留。

## 抢救建议（0.103.0）

自动暂停只回答了「它停了」，没回答「为什么、下一步改什么、改成什么样」。0.101.0 起历史里
有 `steps` / `stopReason`，这些数据本来就在库里，缺的是一个把它们拼成人话的入口：
`GET /api/session-schedules/{id}/rescue`。

**这个端点是只读的**。它不改 `enabled`、不动 `nextRunAt`、不写库、不调模型——恢复是
`POST …/resume` 的事，这里只负责「看建议」。所以没被暂停的任务也返回 200（见下），
**不是 409**：409 会把「我想看看该改什么」变成一次失败的请求。

```json
{
  "schedule": { "id": "sched_…", "enabled": false, "pausedReason": "连续 5 轮没有产出（最近一次停在撞到步数上限），已自动暂停；…", "…": "整行 Schedule" },
  "pausedReason": "连续 5 轮没有产出（最近一次停在撞到步数上限），已自动暂停；…",
  "runs": [
    { "ranAt": "2026-12-05T02:04:00.000Z", "outcome": "empty", "steps": 8, "stopReason": "max_steps", "summary": null, "error": null }
  ],
  "diagnosis": {
    "headline": "最近 5 轮都没有产出，最近一次停在撞到步数上限",
    "detail": "5 轮里有 4 轮停在撞到步数上限，任务每次都在用完步数后才收尾——多半是提示词让它反复确认/反复查同一件事。",
    "stopReasons": [{ "reason": "max_steps", "label": "撞到步数上限", "count": 4 }]
  },
  "suggestions": [
    "在设置里把 `max_turn_steps` 从 8 调到 12（设置 → 通用 → 回合上限）",
    "给提示词加一句收敛条件，例如「如果今天没有新的提交，只回一句『今天没有新提交』就结束」"
  ],
  "draftPrompt": "…原提示词…\n\n收敛条件：如果这次没有新内容可总结，只回复一句「这次没有新内容」，不要重复执行工具。",
  "alreadyHasClause": false
}
```

各字段的规则（都能在 `crates/lumen-api/tests/schedule_rescue.rs` 里逐条查到）：

| 字段 | 规则 |
| --- | --- |
| `schedule` | 整行 `Schedule`，与单条接口同一形状；`pausedReason` 从这里也读得到（顶层那个是方便客户端不用穿透） |
| `pausedReason` | 复制自 `schedule.pausedReason`，可空 |
| `runs` | **固定最近 5 条**（`list_schedule_runs(id, 5)`），最新在前。每项只有 `ranAt` / `outcome` / `steps` / `stopReason` / `summary` / `error` 六个键——`summary` **恒为 null**：库里只存逐轮的 `messageId`，没有逐轮摘要，留这个键是为了形状稳定，不表示「这一轮没话说」 |
| `diagnosis.stopReasons` | 按 `stopReason` 分组计数；`null` / 空串归 `unknown`（label `没记录停因`）；`outcome = "failed"` 优先归 `error`（label `出错`），**即使 `stopReason` 是 null 也不算 unknown**——失败是结局，停因只是标签。排序：`count` 降序 → 同 count 按 label 升序 |
| `diagnosis.headline` | 最近 5 条里没有 `ok` → `最近 {n} 轮都没有产出，最近一次停在{最近一条的停因 label}`；有 `ok` → `最近 {n} 轮里有 {k} 轮正常`（说明不是连续）；`pausedReason` 为 null → `这个任务没有被自动暂停` |
| `diagnosis.detail` | 复述最大那组（`{n} 轮里有 {count} 轮停在{label}`）+ 一句按停因的成因解读；没有历史时是 `还没有运行历史：等它跑过一轮之后再看这里。` |
| `suggestions` | 每个停因一条，顺序跟着 `stopReasons`；`max_steps` 的数字来自 `settings.max_turn_steps`（`从 X 到 X+4`），设置读不到就只说动作、不给数字；**恒定最后一条**是 `把触发间隔调大（现在是 N 秒），连续跑空通常是触发太勤` |
| `draftPrompt` | 只追加、不覆盖：原文末尾接 `\n\n收敛条件：…`。原文任一位置已含 `收敛条件` → `alreadyHasClause: true` 且 `draftPrompt` **原样返回**，不重复追加 |
| `alreadyHasClause` | 原文是否已含 `收敛条件`；草稿写回任务（`PATCH prompt`）后再取就是 `true` |
| `previousPrompts` | 0.105.0：被**替换掉**的旧提示词，`{prompt, replacedAt}`，最新在前、最多 5 条，**不含当前这一版**。没有历史是空数组（不是 `null`）；`A → B → A` 这种来回改会让某个旧版本与当前文案逐字相同，读侧显式过滤掉那些条目（否则「上一版」是个点回退也看不出变化的东西）。每任务库内最多留 20 条，读侧取 20 再截 5——先筛 5 可能只剩两条，白白丢掉更早的版本 |

停因 → 建议的一句话对照：

| `stopReason` | 建议 | 理由 |
| --- | --- | --- |
| `max_steps` | 调高 `max_turn_steps`（`从 X 到 X+4`） | 每轮都在用完步数后才收尾，说明它在原地打转 |
| `tools` | 让它动手前先判断「有没有新内容」，否则只回一句结束语 | 调了工具却没留下结论 |
| `empty` | 明确要求产出格式（例如「用 3 条要点回答，没有就直说没有」） | 跑完了但没有可展示的文本 |
| `error` / `failed` | 先处理 `schedules.failing` 里那条错误，再恢复 | 失败不是空产出，改提示词治不了 |
| `canceled` | 确认是不是有人在手动打断 | 人为取消不该算进「任务不行」 |
| 其它 / `unknown` | 补一条停因记录（0.100.0 之后才写 `stopReason`） | 旧行只能从 `outcome` 推断 |

`suggestions` 里的括号数字只在读得到设置时出现：编一个「从 8 到 12」比不给更糟，所以
`app_settings()` 失败时这条退化成「把 `max_turn_steps` 调高」，整个端点仍是 200——建议缺一个
数字不值得 500。

**停因中文化是 api 侧的第二份表。** `lumen-agent/src/scheduler.rs` 的 `stop_reason_zh` 是
调度器写 `paused_reason` 用的常量函数（`max_steps` → `撞到步数上限` 等六条 + 兜底），api 侧
这张表与它逐字同表，改动时两处一起改。没有抽公共 crate：调度器那侧是常量函数、api 侧只用于
展示，为它建一个 crate 会让 agent 反过来依赖 api 的展示层，而两份 6 行 `match` 的共同点只
是文案。

**未知 id → 404** `not_found`（`定时任务 {id} 不存在`），与单条接口同一句。404 排在读历史
之前：不存在的任务没有「最近几轮」可诊断，回一份空诊断只会让客户端以为任务还在。

**schema 从简**：0.103.0 时这个 op 的 200 只声明 `object`（字段说明留在这页），因为它是给人读
的诊断视图，逐字段 schema 会把「建议」这种自由文本硬塞进类型系统。0.105.0 只把
`previousPrompts` 的条目形状（`SchedulePrompt`）和「最多 5 条」写进 schema——它是客户端要
逐条渲染、并且要回填到 `PATCH prompt` 的东西，形状必须能对账；其余字段仍然只在这页说明。

## 提示词历史与恢复尝试时间线（0.105.0）

0.104.0 能把「改完提示词恢复之后有没有变好」算成一个结论（`verdict`）。但用户拿到
`worse` 之后的下一个问题，库里答不出来：

> 那我改之前写的是什么呢？

`session_schedules.prompt` 只有一个格子，`PATCH` 一落地上一版就永久消失了——「先回退
上一版提示词再试」这句建议于是变成了一句空话。0.105.0 补两件东西：**旧文案**（迁移 v25）
与**串成时间线的尝试**（读侧，不加列）。

### 旧文案单独一张表（迁移 v25）

```sql
CREATE TABLE IF NOT EXISTS session_schedule_prompts (
  id TEXT PRIMARY KEY,
  schedule_id TEXT NOT NULL,
  prompt TEXT NOT NULL,
  replaced_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_session_schedule_prompts_by_schedule
  ON session_schedule_prompts (schedule_id, replaced_at DESC);
```

- **只存被替换掉的那一版**。当前文案永远在 `session_schedules.prompt` 上，所以「历史里
  不含当前提示词」是结构性的，不是过滤出来的（读侧仍然显式过滤一次，见下）。
- `replaced_at` 是它**不再是当前提示词**的时刻，定长 UTC RFC3339——字典序即时间序。
- 为什么不是给任务表加 `prev_prompt`、`prev_prompt_2`：回退要的是一**叠**版本，列数一旦
  写死，想多留一版就得再来一次迁移。上限交给写侧剪枝（每任务 20 条）——上限是策略，不是
  结构。
- 没有外键，和 `session_schedule_runs` 同一个理由：`PRAGMA foreign_keys` 默认是关的，
  忘了打开就等于没有约束，却让人以为有。清理由 `delete_session_schedule` 在**同一个事务**
  里做（先删任务行，再删 runs 与 prompts）。

写侧只在**文案真的变了**的时候写历史：`PATCH` 里的 `prompt` 若 `trim()` 后与当前文案相同，
什么都不记。否则前端每点一次保存都会塞进一条读起来一模一样的「历史」，「上一版」立刻失去
意义。插入与剪枝同一条 SQL 事务：

```sql
DELETE FROM session_schedule_prompts WHERE schedule_id = ?1 AND id NOT IN
  (SELECT id FROM session_schedule_prompts WHERE schedule_id = ?1
   ORDER BY replaced_at DESC, id DESC LIMIT 20);
```

读接口只有一个：`list_schedule_prompts(id, limit)`（`limit` clamp 1–20，`replaced_at` 降序、
`id` 兜底），对外就是 `/rescue` 里的 `previousPrompts`——最多 5 条，面板摆得下的上限。

### `/attempts`：把「恢复后的第一轮」串起来

数据不用加列：`session_schedule_runs` 里 **`verdict IS NOT NULL`** 的行，正好就是「每一次
恢复后的第一轮」（0.104.0 只在这一轮写结论）。所以时间线是一条过滤，不是一张新表。

0.106.0 起再往前接一段：每条恢复尝试都能对到**当时用的是哪一版提示词**，因为
`session_schedule_prompts` 里那几行 `(prompt, replaced_at)` 本身就是一条时间轴，不需要新表、
不需要迁移（`schema.rs` 这一版没动）。

```text
GET /api/session-schedules/{id}/attempts?limit=10
```

```json
{
  "items": [
    {
      "ranAt": "2026-12-05T02:12:00.000Z",
      "verdict": "worse",
      "baselineRuns": 3,
      "baselineOk": 2,
      "stopReason": "error",
      "steps": 0,
      "outcome": "failed",
      "promptIndex": 2
    },
    {
      "ranAt": "2026-12-05T02:04:00.000Z",
      "verdict": "worse",
      "baselineRuns": 2,
      "baselineOk": 2,
      "stopReason": "tools",
      "steps": 3,
      "outcome": "empty",
      "promptIndex": 2
    }
  ],
  "trend": {
    "attempts": 2,
    "improving": 0,
    "regressing": 2,
    "stuck": 0,
    "latest": { "ranAt": "2026-12-05T02:12:00.000Z", "verdict": "worse", "promptIndex": 2, "…": "…" },
    "advice": "这一版改了 2 轮都没变好，但第 1 版曾经变好过：先回到那一版，再换个角度重写"
  },
  "versions": [
    {
      "index": 0,
      "preview": "把昨天的构建结论整理成三行",
      "prompt": "把昨天的构建结论整理成三行",
      "since": null,
      "replacedAt": "2026-12-05T01:58:00.000Z",
      "attempts": 1,
      "better": 1,
      "same": 0,
      "worse": 0,
      "diff": [],
      "diffTruncated": false
    },
    {
      "index": 1,
      "preview": "把昨天的构建结论整理成三行，失败的用例单独列",
      "prompt": "把昨天的构建结论整理成三行，失败的用例单独列",
      "since": "2026-12-05T01:58:00.000Z",
      "replacedAt": "2026-12-05T02:00:00.000Z",
      "attempts": 0,
      "better": 0,
      "same": 0,
      "worse": 0,
      "diff": [
        { "kind": "removed", "text": "把昨天的构建结论整理成三行" },
        { "kind": "added", "text": "把昨天的构建结论整理成三行，失败的用例单独列" }
      ],
      "diffTruncated": false
    },
    {
      "index": 2,
      "preview": "把昨天的构建结论整理成三行，失败的用例单独列并给复现命令",
      "prompt": "把昨天的构建结论整理成三行，失败的用例单独列并给复现命令",
      "since": "2026-12-05T02:00:00.000Z",
      "replacedAt": null,
      "attempts": 2,
      "better": 0,
      "same": 0,
      "worse": 2,
      "diff": [
        { "kind": "removed", "text": "把昨天的构建结论整理成三行，失败的用例单独列" },
        { "kind": "added", "text": "把昨天的构建结论整理成三行，失败的用例单独列并给复现命令" }
      ],
      "diffTruncated": false
    }
  ]
}
```

`PromptVersion` 的字段：

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `index` | 整数 | 版本号，**0 起、由旧到新**；最后一版就是任务当前的 `prompt` |
| `preview` | string | 提示词第一行、空白压平、按 **char** 截 60（多出的补 `…`）；空提示词是 `（空）` |
| `prompt` | string | 这一版的全文（历史表里存的是被替换掉的那一份） |
| `since` | string \| null | 这版从什么时候开始生效；**最早那一版是 `null`**（不知道它之前是什么） |
| `replacedAt` | string \| null | 这版什么时候被换掉；**当前那版是 `null`** |
| `attempts` / `better` / `same` / `worse` | 整数 | 这一版的战绩：落在它身上的恢复尝试条数与各结局条数 |
| `diff` | `[{ "kind": "added" \| "removed", "text": string }]` | 这一版**相对上一版**的行级差异：只含变化行（`removed` = 上一版有、这版没有；`added` = 这版新增），顺序固定**先 `removed` 后 `added`**，最多 **40** 条。行按 `\n` 切、保留空行，比较前每行 `trimEnd`（纯尾随空格不算改动）。**最早那一版恒为 `[]`**——它没有「上一版」，编一段「全是新加的」会让人以为前面还删过一整版 |
| `diffTruncated` | 布尔 | `diff` 是否被截断：`true` 表示变化的行超过 40 条，只给了前 40 条（截掉的是尾部，即靠后的 `added`）。`false` 且 `diff` 为空 = 与上一版逐行相同 |

**版本归属怎么算**（`promptIndex` 的来历）：历史每行的含义是「`prompt` 这版在 `replaced_at`
被换成了下一版」。所以一次发生在 `R` 的恢复，用的是**历史里第一行 `replaced_at > R` 的
`prompt`**；如果 `R` 晚于所有替换时刻（没有这样的一行），用的就是**当前的 `prompt`**。
一条提示词历史都没有（从没改过）时，所有尝试都落在 `index = 0` 的那唯一一版上。

- `items` 与 `trend` **同源**（同一张表、同一条过滤），按 `ranAt` 降序、`id` 兜底；`limit`
  缺省 10、`clamp(1,50)`，显式值不是 1–50 的整数 → 400 `limit 必须是 1–50 的整数`，
  **400 排在 404 之前**。`limit` 只决定 `items` 看到几条，不影响判读。
- `versions` **永远给全量**（从最早那一版到当前的 `prompt`，条数 = 历史行数 + 1），不受
  `limit` 影响，也不受「这一刻有多少次恢复」影响：没恢复过的版本照样出现，四个计数为 0。
- `trend` 是**纯计算**（`recovery_trend(id)` 读最近 20 条，不落库、不缓存）：`attempts` 是
  窗口内条数，`improving` / `regressing` / `stuck` 是窗口内各结局的**累计数**，`latest` 是
  最新那一条（没有尝试时 `null`）。
- `advice` 的判断只看**最新两条**（时间倒序的 `[0]`、`[1]`），外加一条「回得去吗」：
  - 都不存在 → `""`；只有一条 → `""`（一条说明「改过一次」，谈不上趋势）；
  - 两条都 `worse` → `连续两次更差：改的方向可能错了，先回退上一版提示词再试`；
  - 最新一条 `better` → `""`；
  - 其余（`same`、或 `better` 后面接坏）时，再看一眼 `versions`：**当前那一版**
    `attempts >= 2 && better == 0`，且历史上有某一版 `better >= 1` → `这一版改了 2 轮都没
    变好，但第 N 版曾经变好过：先回到那一版，再换个角度重写`（`N` 是 `index + 1`，即人读的
    序号）；没有这样的回头路就仍是下面的老文案：
    `改了两轮还是没变好：先看看最近那一轮停在哪个原因，别再改提示词了`。
- 没有任何恢复尝试是 **200 + 空 `items`**（`trend.latest = null`、`advice` 为空串、`versions`
  仍按提示词历史给出），未知 id 才是 404——空数组会被读成「任务还在，只是没恢复过」，404
  说的是「任务没了」。
- `promptIndex` 是 `null` 只会在一种情况下出现：那条恢复尝试算不出归属（当前实现里
  `recovery_report` 一定会填，`null` 是给「以后从别处读出来的行」留的诚实值）。

**为什么每版的战绩不能用「被 `limit` 截断的那一批」算**：`limit` 是**翻页参数**，
它描述的是「这次想看几条」，不是「一共发生过几次」。如果 `versions[i].attempts/better/…`
只统计 `items` 里那几条，同一个版本在 `limit=1`、`limit=10`、`limit=50` 下会给出三套不同的
战绩，用户越翻页数字越变——那是把**分页**当成了**事实**。所以 `versions` 的战绩按
`recovery_attempts(id, RECOVERY_ATTEMPTS_LIMIT_MAX)`（= 全部能取到的尝试，上限 50 条）重算一遍，
`limit` 只截 `items`（给眼睛看的明细）与 `trend`（本来就有自己的 20 条窗口口径）。一句话：
**明细可以截，战绩不能截**。

**为什么这个字段值得存在**：0.104.0 只说「恢复后更好了/更差了」，0.105.0 补上「改之前的提示词
还在不在」；但「改了两轮没变好」到底该继续改还是**回退**，取决于**哪一版真的变好过**。没有
`promptIndex` 时用户只能自己拿 `ranAt` 去和 `previousPrompts` 的 `replacedAt` 对时间，多改几次就
对不上了。

**为什么 `advice` 只看最新两条，而不是「连续几次没变好」**：连续计数会把
`better → worse → better` 判成「中间断了一次，所以没事」，可用户此刻手里的是最新那条
`worse`；也会把 `same → same → same` 与 `worse → same` 混成同一个数字。判读要回答的是
**「此刻该不该再改提示词」**，不是历史统计——所以计数照实累（`regressing` 数的是窗口内
所有 `worse`），决定的只有最新两条。


## 跨任务停因透视（0.108.0）

前面几节都是**一条任务**的历史：`/runs` 说它跑过什么，`/attempts` 说我改提示词到底有没有
用，`/rescue` 说它为什么被暂停。这条端点换一个问题：**「我另外几条任务是不是也在同一个
地方反复失败」**。同一个地方反复撞，改的通常是环境或容量（步数上限、provider 鉴权、收敛
条件），不是某一条任务的措辞——所以这里按**停因**聚合，而不是按时间排列。

```
GET /api/session-schedules/insights?days=30
Authorization: Bearer <token>
```

响应：

```json
{
  "days": 30,
  "since": "2026-11-06T00:00:00Z",
  "runs": 42,
  "tasks": 5,
  "byStopReason": [
    { "reason": "max_steps", "label": "撞到步数上限", "runs": 12, "ok": 0, "empty": 0, "failed": 12,
      "better": 1, "same": 3, "worse": 6, "advice": "这类停因多半是结构问题：先把 max_turn_steps 调高，再谈提示词" },
    { "reason": "empty", "label": "没有产出", "runs": 9, "ok": 0, "empty": 9, "failed": 0,
      "better": 1, "same": 1, "worse": 0, "advice": "" },
    { "reason": null, "label": "没记录（0.100.0 之前）", "runs": 4, "ok": 3, "empty": 1, "failed": 0,
      "better": 0, "same": 0, "worse": 0, "advice": "" }
  ],
  "targets": [
    { "scheduleId": "ss_7f3a", "name": "每日构建摘要", "runs": 8, "failed": 5, "empty": 3,
      "lastLabel": "撞到步数上限", "enabled": true, "lastMessageId": "msg_9c1e04" },
    { "scheduleId": "ss_91c2", "name": "依赖升级巡检", "runs": 4, "failed": 4, "empty": 0,
      "lastLabel": "撞到步数上限", "enabled": true, "lastMessageId": "msg_7ab205" }
  ],
  "advice": [
    "「撞到步数上限」这类停因恢复后更容易变差：先停手，别在提示词上继续加字",
    "近一半的轮次撞在步数上限：这是容量问题，不是措辞问题",
    "空产出居多：提示词里缺「没有新内容就只回一句」的收敛条件"
  ],
  "capacity": {
    "changedAt": "2026-12-05T02:10:41.318Z",
    "field": "maxTurnSteps",
    "fromValue": 20,
    "toValue": 30,
    "runs": 5,
    "stillMaxSteps": 3,
    "verdict": "no-effect",
    "noEffectStreak": 2,
    "advice": "连续两次调高上限都没用（12 → 20，再 20 → 30）：步数不是瓶颈，去看这几条任务的工具调用为什么没收敛"
  }
}
```

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `days` | 整数 | **实际生效**的窗口天数（`clamp(1,365)` 之后的值，不是调用方传的原值） |
| `since` | string | 窗口起点的 UTC 时刻：`YYYY-MM-DDT00:00:00Z` |
| `runs` | 整数 | 窗口内总轮数 = 各桶 `runs` 之和 |
| `tasks` | 整数 | 窗口内有过轮次的任务数（`COUNT(DISTINCT schedule_id)`） |
| `byStopReason` | 数组 | 按 `runs` 降序、`reason` 升序；**`reason: null` 的桶一定在**（见下） |
| `targets` | `InsightTarget[]` | **0.109.0**：该动手的具体任务。只针对 `max_steps`、只含启用中的任务，按该停因轮数降序、名字升序，最多 5 条；**空数组是正常结果**（见下） |
| `advice` | `string[]` | 全局结论，0–3 条；没命中任何规则时是一条「没有明显集中的停因：继续按单条任务的时间线看」 |
| `capacity` | `CapacityFollowup` / null | **0.110.0**：「提高步数上限之后到底有没有用」。`null` = **从未记录过容量变更**（还没动手），与「改了没管用」是两件事（见下） |

**`targets`：把百分比落回到具体任务（0.109.0）**。`byStopReason` 只说「撞到步数上限占
41%」，读的人没法动手；`targets` 回答「是哪几条」。每项：

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `scheduleId` | string | 任务 id，可直接拼 `/api/session-schedules/{id}` 看它的时间线 |
| `name` | string | 任务名 |
| `runs` | 整数 | 这条任务在窗口内 **`max_steps`** 的轮数（只数这些轮），至少 2 |
| `failed` / `empty` | 整数 | 其中 `outcome = failed` / `empty` 的轮数 |
| `lastLabel` | string | 该停因最后一次出现时的中文标签；当前恒为「撞到步数上限」 |
| `enabled` | boolean | 是否仍启用（名单只含 `true`，字段保留供前端直接渲染） |
| `lastMessageId` | string / null | **0.111.0**：窗口内**最近一轮** `max_steps` 的 `message_id`。界面靠它给出「去看那一轮」的入口；`null` = 那几轮都没记 id（旧数据），不是「没有轮次」 |

选择规则（实现见 `aggregate_insight_targets`，也是文档里写死的契约）：

1. **只针对 `max_steps`**。它是唯一「改容量就能解决、与措辞无关」的停因；`empty` /
   `error` / `null` 指向提示词或环境，列名单只会诱导用户去改错东西。
2. 窗口内该停因轮数 **≥ 2**（`INSIGHT_TARGET_MIN_RUNS`）：一次是偶发，两次才算「反复」。
3. **只看 `enabled = 1` 的任务**：已停用的任务不在「该动手」名单里。
4. 按该停因轮数**降序**、名字**升序**，最多 **5** 条（`INSIGHT_TARGET_MAX`）。

`targets: []` 是正常结果——没有集中的容量问题，不是错误，也不是「统计失败」。

**`capacity`：改完到底有没有用（0.110.0）**。`targets` 只说了「该调 `maxTurnSteps`」，
调完就没有下文了——用户改完 12 → 20，第二天仍不知道这步是不是白做的。`capacity` 回答这个
后续问题。每项：

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `changedAt` | string | 最近一次容量变更的 UTC 时刻（RFC3339 毫秒），也是「变更前 / 变更后」的分界线 |
| `field` | string | 被改的容量字段；目前只有 `maxTurnSteps` |
| `fromValue` | 整数 / null | 改之前的值；`null` = 当时库里还没有这个值（首次显式设置） |
| `toValue` | 整数 | 改之后的值 |
| `runs` | 整数 | 变更之后、**变更前曾撞过 `max_steps` 的那批任务**的轮数总数 |
| `stillMaxSteps` | 整数 | 上述轮次里仍以 `max_steps` 结束的条数 |
| `verdict` | string | `pending` / `worked` / `no-effect` 三值之一（见下） |
| `noEffectStreak` | 整数 | **0.111.0**：从最近一次往旧数，连续几次容量改动的结论是 `no-effect`。中间夹一次 `worked` 或 `pending` 就断（见下） |
| `advice` | string / null | **0.111.0**：只在 `noEffectStreak >= 2` 时有值；否则是 `null` 而不是空串（「还没到这个份上」与「有话说但内容为空」是两件事） |

`verdict` 三态，判定规则写死在这里（实现是 store 的 `capacity_followup`）：

| 值 | 条件 | 读法 |
| --- | --- | --- |
| `pending` | `runs == 0` | 变更之后这批任务还没跑过。**是「不知道」，不是「没用」**——刚改完就来看，本来就不该有数据 |
| `worked` | `runs > 0` 且 `stillMaxSteps == 0` | 原本撞线的那批任务一轮都没再撞线 |
| `no-effect` | `runs > 0` 且 `stillMaxSteps > 0` | 仍然撞线；至少一轮 `max_steps` 就足以说明上限还不是瓶颈 |

**为什么只数「变更前撞过线」的任务**：改的是全局上限，但只有原本撞在 `max_steps` 上的任务
能验证这个假设。把从没撞过线的任务算进来，`worked` 会被稀释成必然——它们本来就不会撞，几
轮 `ok` 是白送的，于是任何一次修改都会「有效」。取这批任务用的是
`stop_reason = 'max_steps' AND ran_at < changedAt`，只数它们在 `ran_at > changedAt` 的轮次。

**回访窗口的上界是「下一次改动」（0.111.0）**。上面这套判定不只给最近一次改动算，还要给
历史每一次改动算（`noEffectStreak` 就是这么数出来的）。历史改动 `c_i` 的窗口是
`[c_i.at, c_{i+1}.at)`，只有最新那次才以 `now` 收口：

- **上界取 `now` 会把「第一次没用」误判成「用了之后有效」**。假设 12 → 20 白改了，
  一天后又改成 20 → 30 才有用；如果两次都用 `now` 收口，第一次的窗口会把第二次之后的
  那些「不再撞线」的轮次也算进去，于是 `c_1` 从 `no-effect` 变成 `worked`。连续两次都没用
  这件事就永远显示不出来——每次后面的成功都会倒回去给前一次平反。
- 窗口被下一次改动截断之后，每次改动只为自己那段区间负责，读数才和「当时那步是不是白做
  的」对得上。
- 顺带把未来时间戳挡在外面：`ran_at` 落在 `now` 之后的行（时钟偏了、脚本写错了）不属于
  任何窗口，不会被当成证据。

**`noEffectStreak` 与 `advice`（0.111.0）**。`verdict` 只说「最近这次有没有用」，但真的
该问的是「是不是已经连着白改好几次了」。规则：

- 从最近一次改动往旧数，**窗口内结论是 `no-effect` 就 +1**，遇到 `worked` 或 `pending`
  立即停。`pending` 也断：没跑过既不能证明有用，也不能证明没用，把它续成「又失败了一次」
  等于无中生有。
- 最多回看最近 **20** 次容量改动（`CAPACITY_STREAK_SCAN`）。每条改动一次聚合查询，上限
  20 次，开销与任务数无关——不按任务展开，所以 `insights` 里那 N 条任务不会乘进来。
- `advice` 只在 `noEffectStreak >= 2` 时出现，文案里带**那两次**改动的 `N → M`
  （`连续两次调高上限都没用（12 → 20，再 20 → 30）：步数不是瓶颈，去看这几条任务的工具
  调用为什么没收敛`）。带数字是为了能复核：只写结论，读的人不知道该回退哪一次。
- 一次 `no-effect` 说明不了什么（临时加了个大任务、碰上长文件都会撞线），所以 `streak = 1`
  时 `advice` 是 `null`。

**历史与当前共用一套判定**：三态规则只实现一次（store 的私有 `capacity_verdict`），
`capacity_followup`（最近一次）与 streak（每一次）都调它。两份规则一定会漂，漂了就会出现
「`verdict` 说 `worked`、`noEffectStreak` 却把同一次也算成 `no-effect`」这种自相矛盾的回执。

**`capacity` 不受 `days` 约束**：`days` 是「最近这段时间卡在哪」的窗口，而这里的主语是
**一次具体的改动**。夹进 30 天窗口的话，一次 40 天前的改动会突然变成 `pending`（窗口里
正好没有那批任务的轮次），读的人会以为记录丢了。

**记录从哪来**：`PATCH /api/settings` 里 `maxTurnSteps` 的**值真的变了**才写一行
`capacity_changes`（相当于 `(field, fromValue, toValue, at)`）；值没变的 PATCH 不写。
写失败只打 `warn`，设置照常保存——记录是旁路。**为什么单独一张表而不是塞进 settings**：
`settings` 存的是「现在是什么」，一次覆盖就把「原来是 12」抹掉了；而被问的是「什么时候、
从几改成几」，历史不能被下一次修改覆盖（第二次调高会盖掉第一次的证据）。

**时间窗**：`ran_at >= since` 的 UTC 当天零点起算，含当天，口径与 `/api/skills/usage` 一致
（往前 `days - 1` 天那天起）。SQL 里比的是 `YYYY-MM-DD` 这个**日期前缀**而不是
`…T00:00:00.000Z`：`ran_at` 是定长毫秒 RFC3339，`YYYY-MM-DD` 是它严格的前缀，前缀比较
正好等于「这一天及以后」，而带上毫秒的边界串在字典序上比同一刻的另一写法小，会把恰好落在
`00:00:00.000` 的那一轮漏掉。回执里的 `since` 才补成 `…T00:00:00Z` 给人看。

**`days` 的 400**：空串 / 非数字 / 小数 / `0` / `366` / `-1` 一律 400，固定文案
`days 必须是 1–365 的整数`，**不静默 clamp**——窗口会改变结论（30 天和 365 天看到的
「主要停因」可以完全不同），悄悄改成 30 天等于替调用方回答了一个他没问的问题。这条路径
没有 `id`，所以**不存在 404**。

**每个桶的字段**：

| 字段 | 说明 |
| --- | --- |
| `reason` | 库里的原始停因：`text` / `tools` / `max_steps` / `empty` / `canceled` / `error`，或 `null` |
| `label` | 中文（与 `/rescue` 同一张表，实现是 `lumen_store::stop_reason_label`，0.108.0 从 api 侧挪进 store，避免第三份拷贝） |
| `runs` / `ok` / `empty` / `failed` | 这一桶的轮数，以及按 `outcome` 拆开的三个计数 |
| `better` / `same` / `worse` | **只统计 `verdict` 非空的行**（`verdict` 只写在「恢复后第一轮」） |
| `advice` | 针对这一桶的一句话；**没有就空串**（不硬凑） |

**为什么 NULL 桶必须出现**：`stop_reason IS NULL` 是 0.100.0 之前的行——那时候这张表
根本没有这一列。它不是「未知标签」（那是脏数据），而是「数据比行为少」。把它丢掉会有两个
后果：`runs` 会和「各桶之和」对不上（读的人会怀疑统计坏了），以及**那批历史会从视野里
消失**——而它恰恰是最需要被看见的一段：界面必须显示出「少在哪」，否则读的人会以为那段
时间真的没跑过。所以它固定存在、标签固定 `没记录（0.100.0 之前）`，排序时垫在所有具体
停因之后（同轮数时 `Some < None`）。

**为什么 `better/same/worse` 只算 `verdict` 非空的行**：绝大多数轮次 `verdict` 是 `NULL`
（只在「恢复后第一轮」写），把它们当 `same` 会把「没比过」算成「比过而且一样」，
`worse > better` 这类结论整个偏掉。不认识的 `verdict` 标签同样**不计数**：读侧不认识它，
就不能替它宣称任何一种结局（`runs` 仍然算，总数不能因为读侧不认识就少算）。

**顶部 `advice` 的四条规则**（按顺序，最多取 3 条，都不命中给兜底句）：

1. 某停因 `worse > better` 且 `runs >= 3` → `「<label>」这类停因恢复后更容易变差：先停手，别在提示词上继续加字`；
2. `max_steps` 占全部 `runs` 的 ≥ 40% → `近一半的轮次撞在步数上限：这是容量问题，不是措辞问题`；
3. `empty`（outcome）占 ≥ 40% → `空产出居多：提示词里缺「没有新内容就只回一句」的收敛条件`；
4. `failed` 占 ≥ 40% → `失败居多：先看错误文本与 provider 鉴权，别改提示词`。

占比用整数比较（`part * 100 >= total * 40`），不引入浮点：结论要能被复述成「近一半」，
小数点在两次复述之间会漂。3 轮是「一次比较 + 一次复现 + 一次反证」的下限，少于 3 轮
不谈趋势。

**桶级 `advice`** 优先级（同样要求该桶 `runs >= 3`，否则一律空串）：`max_steps` →（先调
`max_turn_steps`，结构问题）；NULL 桶 →（先升级到 0.100.0 之后再按成因看）；`worse > better` →（回退上一版）；`failed ≥ 40%` →
（看错误文本与鉴权）；`empty ≥ 40%` →（补收敛条件）；其余空串。

**实现要点**：常数条 SQL（0.109.0 起两条，同一窗口 `since`）。第一条
`GROUP BY stop_reason, outcome, verdict`（外加一个 `COUNT(DISTINCT schedule_id)` 子查询数
任务）给桶；第二条 `JOIN session_schedules` 后 `GROUP BY schedule_id, stop_reason, outcome`
给 `targets`，并在 SQL 里就筛掉 `stop_reason != 'max_steps'` 与 `enabled != 1`。两条都在
Rust 里归堆——**不是**「先列任务再逐任务查历史」的 N+1。聚合逻辑是纯函数
`aggregate_insights(days, since, tasks, &rows)` 与 `aggregate_insight_targets(&rows)`，单测
直接喂行数据，不必起库。

**空窗口**：没有任务、或窗口内一轮都没跑过 → 仍是 **200**，`runs: 0`、`tasks: 0`、
`byStopReason: []`、`targets: []`，`advice` 是一条兜底句。空窗口不是错误：它是「这段时间真的没跑」，
必须和「接口坏了」分得开。

## 技能库（Skills）

技能是**磁盘上的提示词流程**，不是数据库记录：`<data_dir>/skills/<name>/SKILL.md`。
目录名即身份（`^[a-z0-9][a-z0-9_-]{0,63}$`），正文上限 256 KiB，写入走
「同目录 `.tmp` → `rename`」的原子替换。

提示词侧只注入「名字 + 一行描述」到每轮的 `<runtime_state>`（按 name 升序、最多 12 条），
全文由 `skill_read` 按需取——**增删技能不会改动 system 前缀**，缓存照旧命中。

| 方法 | 路径 | 用途 |
|---|---|---|
| GET | `/api/skills?query=&enabledOnly=` | `{items: SkillSummary[], root}`；顺带 `ensure` 出根目录。每项带 `descriptionChars`（描述 `trim` 后的字符数）与 `thinDescription`（该数 < 12；两者由同一次 `trim` 算出，见「技能描述体检」） |
| GET | `/api/skills/{name}` | `{summary, frontmatter, body}` |
| PUT | `/api/skills/{name}` | 新建或覆盖：`{description?, body, enabled?, allowedTools?}` |
| PATCH | `/api/skills/{name}` | 只改启用位：`{enabled: bool}`，正文与其它 frontmatter 键原样保留 |
| DELETE | `/api/skills/{name}` | 递归删目录 |
| GET | `/api/skills/search?q=&limit=` | 按内容检索（倒排索引，见下「技能检索索引」）；`q` 必填 |
| GET | `/api/skills/index` | 索引规模体检：`docs` / `tokens` / `postings` / 丢弃数 / 本次重读篇数 |
| GET | `/api/skills/usage?days=7&thinOnly=1&limit=20&offset=0` | 使用台账：按 UTC 天累加的 `picked` / `searched` / `read`（见下「技能使用台账」）；`days` 缺省 7，非 1–365 整数 → 400；`thinOnly` 只看描述短的缺口（缺省 0），非 1/0/true/false → 400（空值视作 0）；`limit` / `offset` 翻页名单（缺省 20，`thinOnly=1` 时 50；`limit` 限 1–200、`offset` ≥0，越界一律 400） |

冷技能（库里有、但最近 N 天一次都没被看见）的判据只有一份实现：`lumen_store::idle_skills` —— 0.92.0
从 `doctor.rs` 下沉到 store 的**纯函数**（吃「技能库全量」与「露过面的名字」两份现成数据）。医生
`skills.idle` 与 CLI 的 `lumen skill idle [--days N] [--json]` 调的是同一个函数，所以终端与体检不会给出
两份名单；CLI 的 `--json` 是 `{days, since, idle:[{name, description}], total}`，细节见
`docs/features/skills.md` 的「冷技能：`lumen skill idle` 与 `skills.idle`」。

```ts
interface SkillSummary {
  name: string;
  description: string;
  descriptionChars: number; // description.trim().chars().count()，一个汉字算 1（0.88.0）
  thinDescription: boolean; // descriptionChars < 12；与上面同一个 trim 结果
  enabled: boolean;
  bytes: number;
  updatedAt: string;   // 文件 mtime 的 RFC3339；取不到时退回读取时刻
  path: string;        // SKILL.md 的绝对路径
  warnings: string[];  // frontmatter 名不一致、enabled 写法不认识等软问题
}
interface Skill {
  summary: SkillSummary;
  frontmatter: Record<string, string>;
  body: string;        // 去掉 frontmatter 的正文
}
```

`PUT` 的 body 里 `description` 缺省时由后端按正文首行回落；`allowedTools` 写进
frontmatter 的 `allowed-tools`（逗号分隔，留空表示不限制）。值统一加双引号并转义，
所以描述里带冒号、中文引号都不会破坏下一次解析。

```bash
curl -sS -X PUT http://127.0.0.1:7787/api/skills/release-notes \
  -H 'content-type: application/json' \
  -d '{"description":"按提交历史整理发版说明","body":"## 何时用\n准备发版时。","allowedTools":"fs_read, shell"}'
curl -sS http://127.0.0.1:7787/api/skills | jq '.items[] | {name, enabled, bytes}'
```

错误口径与其它接口一致：名字非法或正文超限 → 400（文案带实际大小与规则），
技能不存在 → 404（`没有技能「x」`），坏了但能读的条目在列表里带 `warnings`。

### 技能检索索引

`skill_search` 工具与 HTTP 共用同一份进程内倒排索引（按技能库根目录缓存）：中文按
「单字 + 相邻双字」切词、查询侧 AND、名字/说明命中加权。两条只读路由把它暴露给
`/skills` 页与外部脚本：

| 方法 | 路径 | 用途 |
|---|---|---|
| GET | `/api/skills/search?q=&limit=` | 按内容检索；`q` 必填，`limit` 缺省 10、夹到 1–50 |
| GET | `/api/skills/index` | 索引规模：篇数 / 词表 / 倒排项 / 上限丢弃数 / 本次重读篇数 |

```ts
interface SkillSearchResponse {
  query: string;     // 原样 trim 后的查询串
  total: number;     // 命中的技能总数（不受 limit 影响）
  scanned: number;   // 索引比对过的篇数（不是命中数）
  refreshed: number; // 本次因 (name, bytes, updatedAt) 指纹变化而重读的篇数；0 = 全命中缓存
  partial: boolean;  // total > hits.length
  hits: Array<{
    name: string;
    description: string;
    enabled: boolean;
    score: number;   // 命中 token 分 + 稀有词/字段加权；只用于排序
    lines: string[]; // 正文命中行（最多 3 条、每条截到 160 字符）；只在名字/说明命中的技能为空数组
  }>;
}

interface SkillIndexStats {
  docs: number;          // 已索引的技能篇数（单库上限 2000）
  tokens: number;        // 词表大小（上限 10 万）
  postings: number;      // 倒排项总数（上限 200 万）
  droppedDocs: number;   // 因篇数上限而未收录的技能数（当前实现恒为 0，不单独计数）
  droppedTokens: number; // 因词表/倒排项上限而未收录的 token 数
  refreshed: number;     // 本次 refresh 重读的篇数（0 = 目录没变）
}
```

`droppedDocs` 现在恒为 0：超过 2000 篇的技能直接不进索引，不额外记数；要判「有没有被截」看
`docs == 2000`。`droppedTokens` 是会真实增长的——词表或倒排项撞上限时，新词/新 posting
进不来，数量记在这里。

参数与错误：

- `q` 必填。缺失或 trim 后为空 → `400`（`code: bad_request`，文案「q 不能为空」）。
  **没有「空 q 返回全部」**：不做检索就该用 `GET /api/skills`。
- `limit` 缺省 `10`，`clamp(1, 50)`：`0 → 1`、`999 → 50`；不是整数 → `400`。
- 排序：`score` 降序，同分按 name 升序。每个命中 token 计 1 分，稀有词（≤3 篇）计 2 分，
  命中落在名字/说明里再 +3。中文查询「构建流程」不会命中「构建脚本」——AND 语义下
  `建脚` 这个词不存在，整条查询 0 命中。
- `GET /api/skills/index` 每次请求都先按指纹 `refresh` 再取 `stats`，所以数字是**当前**的：
  进程刚起、或先改了磁盘上的 `SKILL.md` 再查，都能看到真实规模，不是上次搜索留下的快照。

**为什么不套技能白名单**：会话 `meta.skills` 与预设的 `skills` 白名单是「这一轮给模型看什么」
的提示词策略，不是检索边界。HTTP 没有会话上下文（页面搜索框、外部脚本都可能不带 session），
所以这里**搜的是整个库**；命中里带 `enabled`，页面自己决定是否置灰。工具侧 `skill_search`
才按当前会话的白名单过滤，所以同一条查询在两边的 `total` 可以不同——两边 `scanned`
（索引比对过的篇数）则一致。

**路由顺序**：`/api/skills/search`、`/api/skills/index` 与 `/api/skills/usage` 必须注册在 `/api/skills/{name}` **之前**，
否则 `search` / `index` 会被当成技能名吃掉（`GET /api/skills/search` 变成 `没有技能「search」` 的 404）。
它们和 `/api/skills/drafts` 一样是静态段，新增同类子路径时插在同一位置。

**刷新代价**：索引按 `(name, bytes, updatedAt)` 指纹判断，目录没变就纯查表——不做 fs watcher，
不改文件就永远不重读正文。所以 `refreshed` 可以直接当成「这次请求读了几篇 `SKILL.md`」：
0 表示全命中缓存，大于 0 表示刚有技能被新增/改动/删除（删除本身不计入重读篇数）。

```bash
curl -sS 'http://127.0.0.1:7787/api/skills/search?q=%E6%9E%84%E5%BB%BA%E6%B5%81%E7%A8%8B&limit=5' \
  | jq '{query, total, scanned, refreshed, partial, hits: [.hits[] | {name, score, lines}]}'
curl -sS http://127.0.0.1:7787/api/skills/index | jq '{docs, tokens, postings, refreshed}'
```

### 技能使用台账

「这个技能到底有没有被用上」不该靠感觉。`skill_usage_daily` 表按 **UTC 天 + 技能名** 记四列
计数（`picked` / `searched` / `read`，0.89.0 起加 `blocked`），`GET /api/skills/usage` 是它唯一的
读出窗口（只读）。

| 方法 | 路径 | 用途 |
|---|---|---|
| GET | `/api/skills/usage?days=&thinOnly=&limit=&offset=` | `{days, thinOnly, since, items[], gaps[], totals, matched, hasMore, limit, offset}`；`days` 缺省 7；`thinOnly` 缺省 0（只筛 `gaps[]` 并把页长缺省放到 50 条，`totals` 与 `items` 全量不变）；`limit` 缺省 20（`thinOnly=1` 时 50）、限 1–200；`offset` 缺省 0、≥0 |

```ts
interface SkillUsageRow {
  skill: string;    // 技能名，规则与目录名一致：^[a-z0-9][a-z0-9_-]{0,63}$
  picked: number;   // 被提示词挑中（进了 <runtime_state> 的技能清单）
  searched: number; // 出现在 skill_search 的检索结果里
  read: number;     // skill_read 成功读到正文
  blocked: number;  // 被白名单挡掉：本该凭话题进 12 个槽位，却不在白名单里（0.89.0）
  unread: number;   // 派生列：max(picked - read, 0)，被挑中却没读过多少次（blocked 不参与）
  lastAt: string;   // 该技能在本窗口内最后一次计数的 UTC RFC3339（毫秒）
  firstSeenAt: string | null;  // 首见（第一次被提示词装配看见）UTC RFC3339；null = 没登记
}
interface SkillUsageGap {
  skill: string;
  picked: number;
  read: number;
  gap: number;      // picked - read，恒 > 0（等于对应行的 unread）
  kind: "newcomer" | "stale";  // 首见在窗口内（或没登记）= newcomer，否则 stale
  thinDescription: boolean;  // 描述短于 12 字符（与 SkillSummary.thinDescription 同口径）
}
interface SkillUsageSummary {
  days: number;   // 实际生效的窗口天数（1–365）
  thinOnly: boolean;  // 本次响应是否只筛了薄缺口；回显入参，每个响应都带
  since: string;  // 窗口起点 UTC 日期 YYYY-MM-DD（含当天）
  items: SkillUsageRow[];  // 已跨天聚合；按 picked+searched+read 降序，同分按 skill 升序
  gaps: SkillUsageGap[];   // 这一页名单：gap>0，按 gap 降序、同 gap 时描述薄的在前、再按 skill 升序；长度 = min(limit, matched - offset)
  totals: {
    picked: number;
    searched: number;
    read: number;
    blocked: number;    // 各行 blocked 之和（与 items 同一次扫描算出）
    skills: number;  // 窗口里出现过的不同技能数（= items.length），不是行数
    gaps: number;    // gap>0 的技能总数，不受 gaps 数组 20 条上限影响
    newcomers: number;  // 其中 kind=="newcomer" 的个数（同样全量，恒 ≤ gaps）
    thinGaps: number;   // 其中 thinDescription 为真的个数（同样全量，恒 ≤ gaps）
  };
  // 0.86.0：分页元信息，每个成功响应都带（不只是翻了页的）
  matched: number;    // 该视图下 gaps 的总条数：不筛时 = totals.gaps，thinOnly=1 时 = totals.thinGaps
  hasMore: boolean;   // offset + gaps.length < matched；最后一页为 false
  limit: number;      // 本次生效的页长（缺省 20，thinOnly=1 时 50）
  offset: number;     // 本次生效的起点（缺省 0）
}
```

**被白名单挡掉（0.89.0）**。`items[].blocked` 与 `totals.blocked` 记的是另一件事：这一轮有多少个
技能**本该凭话题进 12 个槽位、却因为会话/预设的白名单（`meta.skills`）而没进候选清单**。

- **白名单为空时恒 0**。空 = 不限（`session_skills` 对空数组同样返回 `None`）：没有白名单就没有
  「挡掉」这种状态，服务端一个都不记。凭空记数会让这一列退化成「这一轮挑了几个」的同义词，
  与它要回答的问题（白名单是不是紧得过分）无关。
- **它不算 `picked`，也不进 `unread` / `gaps`**。被挡掉的技能模型**根本没看见**：记进 `picked`
  会把「挑中没读」的缺口算到白名单头上，复盘名单跟着变脏。两列分开，才能对比
  `blocked / (blocked + picked)`——这个比例高，说明白名单在替话题挑技能，而不是在补一刀。
- **`blocked` 不与 `picked` 相加超过 12**。槽位一共 12 个，被挡掉的技能原本只占空着的位置，
  所以计数截到「`12 - picked`」；否则白名单外的高分技能会把同一批槽位重数一遍。
- 写入点只有一个：`render_skills` 挑完成员后，与 `Picked` **同一批一次** `bump_skill_usage`
  （分两次写会留下「picked 写了、blocked 没写」的半截台账）。

**复盘：被挑中却没读过**。`unread` / `gaps` / `totals.gaps` 都不入库、也不是新列：它们由已经聚合好的
`items` 在读窗口时现算（`max(picked - read, 0)`），所以窗口口径只有一份，不会出现「主表说读了 3 次、
复盘说没读」这种自相矛盾。`read` 大于 `picked`（只可能来自被直改的库）按 `0` 算，不出现负数。
`gaps` 数组**最多 20 条**（`SKILL_USAGE_GAPS_MAX`），而 `totals.gaps` 数的是**全部** `gap > 0` 的技能：
「有几个技能被冷落」和「先看哪 20 个」是两个问题。空台账时 `gaps` 是 `[]` 而不是 `null`。

**描述太短：复盘里的一个已知原因（0.84.0）**。`gaps[].thinDescription` 用的是和
`GET /api/skills` 完全相同的那把尺子（`crate::skills::thin_description`：`trim()` 后按**字符数** < 12），
只是这里把结论挂到了缺口上：清单里只有「起草文档」四个字，模型没有足够信息判断该不该用它，
漏读就不奇怪——这是**可解释**的漏读，和「一直没人提它」是两回事。

- **服务端算，不是客户端拿 `description` 自己量**：判据由 `SkillStore::list()` 一次性读出
  （`list()` 只解析 frontmatter，0.83.0 起顺手算好这个布尔），不是每条 gap 回读一次正文——
  `items` 在长窗口里可能上千行，`gaps` 最多 20 条，两者代价差一个数量级。
- **读不到技能库按「未知 = 不薄」**：目录不存在、`list()` 失败都只记一条 `warn`，接口仍然 `200`，
  所有技能判 `false`。这是加分信息，判不出来时不能反过来断言描述有问题。
  只有台账、没有技能文件的孤立技能名同样落在 `false`。
- **同 `gap` 时薄的排前面**：排序是 `gap` 降序 → `thinDescription` 为真在前 → `skill` 升序。
  薄只是**多一个已知原因**，不是新的一档，所以它不能盖过 `gap` 大小：`gap` 更大的（即便描述很全）
  仍然排在前面。
- **`totals.thinGaps` 是全量口径**：和 `totals.gaps` / `totals.newcomers` 一样在**截断之前**算，
  不受 `gaps` 数组 20 条上限影响。想回答「有多少个冷落是改说明就能解决的」就看它；
  `gaps[]` 里那 20 条只够告诉你先改哪几篇。

**只看薄缺口：`thinOnly`（0.85.0）**。上面两件事叠起来会留一个洞：排序先看 `gap` 大小，
「薄、但缺口小」的技能整批排在 20 条截断之外；页面每组只画 3 颗 chip，于是「有 12 个薄缺口」
在页面上看起来像 3 个。`?thinOnly=1` 把 `gaps[]` 换成**只含 `thinDescription` 为真**的名单：

- **只换名单，不换账**：`gaps[]` 仍是同一顺序，但上限放到 **50 条**（`SKILL_USAGE_THIN_GAPS_MAX`）——
  筛选后的名单本身就窄，再卡 20 条会让「薄缺口有 30 个」的新库永远看不全，那正是这个开关要解决的问题；
  `totals` **不受筛选影响**——`totals.gaps` / `newcomers` / `thinGaps` 都是**全量**计数，
  和筛选、截断都无关。分母不能跟着视图走：否则点一下开关，「一共 37 个缺口」变成「一共 4 个」，
  用户的第一反应是数据丢了，而不是「这是筛选后的数」。
- **`items` 也不筛**：它是台账本体，筛了就和 `totals.picked/searched/read`、和 `lumen skill usage`
  的表格对不上；「哪些技能被挑中过」和「先看哪几篇说明」是两个问题。
- **`thinOnly` 每次回显**：响应里恒带 `"thinOnly": true|false`。筛与不筛的 `totals` 一模一样，
  只看 `gaps[]` 很难分辨「没有薄缺口」和「参数被服务端忽略了」——回显让客户端能确认。
- **取值严格**：`1` / `true`（大小写不敏感）为真，`0` / `false` / **空串** / 缺省为假，
  其它（`yes`、`2`）一律 `400`，文案是「thinOnly 只能是 1 / 0 / true / false（空值视为不筛选）」。
  空串按缺省处理是因为页面把未勾选的开关拼成 `?thinOnly=` 很常见，回 400 会被当成接口坏了。不做「非 0 即真」：布尔开关最典型的 bug
  就是页面传 `yes`、服务端当 `true`，于是「筛了」和「没筛」的响应长得一样，谁也没发现。

**名单翻页：`limit` / `offset`（0.86.0）**。薄视图把上限放到 50 条，可「薄缺口有 75 个」的库照样看不全，
而再往上抬上限只是把问题往后推一格。`?limit=2&offset=2` 才是答案：`gaps[]` 变成**排序后的一段**。

- **`limit` 缺省随视图变**：不传时用当前视图的缺省页长——`thinOnly=0` 是 20（`SKILL_USAGE_GAPS_MAX`），
  `thinOnly=1` 是 50（`SKILL_USAGE_THIN_GAPS_MAX`）。这两个数就是 0.81–0.85 的「数组上限」，
  所以**不传分页的响应与 0.85.0 逐字节相同**（客户端不改也不会发现多了参数）。反过来，
  若缺省固定成 20，`thinOnly=1` 就会在用户什么都没要求的情况下悄悄从 50 缩回 20。
- **显式值严格**：`limit` 必须是 **1–200** 的整数，否则 400「limit 必须是 1–200 的整数」；
  `offset` 必须是 **≥0** 的整数，否则 400「offset 必须是 ≥0 的整数」。负数、小数、非数字、
  **空串**一律 400——空串在这里不能当缺省：`?limit=&offset=` 是「页面把没填的输入框拼进来了」，
  静默当 0 会让用户以为翻页成功，实际看到的是第一页。服务端**不 clamp**：`limit=201` 是 400
  而不是「帮你压到 200」，越界的请求参数只有报错才能被发现。
- **`offset` 超过 `matched` 不是错误**：回 `gaps: []`、`hasMore: false`，`matched` 照旧告诉你一共几条，
  客户端据此退到最后一页。翻页竞态（两次请求之间台账变了、名单变短）不该让页面崩成 400。
- **`matched` 是「该视图的总条数」**：不筛时等于 `totals.gaps`，`thinOnly=1` 时等于 `totals.thinGaps`。
  它和 `totals` 一样是**筛选后、分页前**的口径——想知道「一共有多少条」看它，别去数 `gaps[]`。
- **`hasMore` 由服务端算**：`offset + gaps.length < matched`。客户端自己拿 `matched` 减也行，
  但边界（最后一页恰好装满）算错一次就会多请求一页空数据，所以让它随响应一起回来。
- **`limit` / `offset` 每次回显**：和 `thinOnly` 一样，每个成功响应恒带四个字段
  （`matched` / `hasMore` / `limit` / `offset`），不传分页时也带（回显缺省值）。
- **一次扫描，一份排序**：`Store::skill_usage_page` 与旧的 `Store::skill_usage_filtered` 共用内部
  `skill_usage_window`——先把全量数完（`totals`），再在**同一份排好序的 vec** 上切
  `offset..offset+limit`。两个入口各算一次的话，次键（`thinDescription`、`skill`）上很容易分叉。

**newcomer 的判定口径**。同一个缺口数字，处置完全不同：新技能只是还没轮到，老技能一直被绕开才是问题。
所以 `gaps[]` 每条带 `kind`，`totals.newcomers` 数其中 `newcomer` 的个数（全量，不受 20 条截断影响）：

| `first_seen_at` | `kind` | 含义 |
|---|---|---|
| 日期前缀 `>= since` | `newcomer` | 窗口内才第一次进候选清单，「还没轮到它」 |
| 早于 `since` | `stale` | 窗口之前就在清单里了，「一直没被读过」 |
| 没有登记（`firstSeenAt: null`） | `newcomer` | 还没进过候选清单；老库升级上来的技能也落在这里 |

三个细节：

- **只比日期前缀**：`since`（`YYYY-MM-DD`）与 `first_seen_at`（UTC RFC3339）都是 UTC，取前 10 个字节做
  字符串比较，不解析时间、不换算时区——「哪天」不该被运行时区影响。首见当天算窗口内。
- **没有登记按 newcomer 算**：v17 之前就在库里的技能没有首见记录，把它们当成 stale 等于凭空断言
  「它被跳过很久了」（那是猜测，不是观测）。判成 newcomer 只会在升级后多报几条「新来的」，
  等它们下一次被提示词挑中、写进 `skill_registry` 之后就自然收敛。**这是一次性的、方向已知的偏差**，
  写在这里而不是藏起来。
- **`first_seen_at` 永不更新**：只在没有行时写入，之后每次装配只刷新 `last_seen_at`。否则「首见」
  会跟着最后一次装配走，`stale` 永远判不出来。

三个计数的**精确触发点**（都由程序写，见下「为什么没有写入口」）：

- `picked`：本轮提示词组装时这个技能被挑进 `<runtime_state>` 的技能清单（按 name 升序、最多 12 条
  的那段）。被白名单过滤掉的、因为满了没进的，都不算。
- `searched`：`skill_search` 返回的命中里出现这个技能。**命中即计**，不看模型后续读没读；
  同一轮检索多次就计多次。
- `read`：`skill_read` **成功**读到正文之后才计。名字不存在、读失败、被白名单挡下的都不计。

**同日累加**：主键是 `(day, skill)`，写入用 `ON CONFLICT DO UPDATE ... picked = picked + excluded.picked`
那种累加式 upsert——同一天同一技能 bump 两次，计数是 2 不是 1。这里**不能**用 `REPLACE INTO`：
它会先删行再插，等于把当天已有的数清零（这正是这个接口最容易写错的一处）。

**窗口是 UTC 天**：`day` 存 `YYYY-MM-DD`（UTC），过滤条件就是 `WHERE day >= ?1`，`since = 今天 - (days - 1)`。
所以 `days=1` 只含「今天（UTC）」，`days=7` 含今天与前 6 天。跨时区的用户会看到窗口在本地时间的
早上八点（东八区）左右翻页——这是刻意的：台账服务端聚合，必须有一个不含时区歧义的基准。

`days` 缺省 `7`；非整数（`abc`、`1.5`）或越界（`0`、`999`）一律 `400`，文案统一是
「days 必须是 1–365 的整数」，**不静默 clamp**——接口层要把笔误说出来；store 侧的
`1..=365` 夹取只是兜底，防止绕过 HTTP 的调用方传进离谱窗口。

**为什么没有写入口**：台账是**旁路观测**，写它的是程序自己（提示词组装、检索、`skill_read` 成功
这三个点），不是用户。开一个 `POST /api/skills/usage` 只会让人为刷数，且每个调用方都要重新
回答「bump 的语义是什么」。所以只有读接口；需要造数据验证曲线时，直接对 SQLite 写
`skill_usage_daily` 即可（`day`/`skill` 为主键，见上）。

```bash
curl -sS 'http://127.0.0.1:7787/api/skills/usage?days=7' | jq '{days, since, totals, gaps, top: .items[:3]}'
# 只看「改说明就能解决」的那批缺口：gaps 变短，totals 一个字都不变
curl -sS 'http://127.0.0.1:7787/api/skills/usage?days=7&thinOnly=1' | jq '{thinOnly, gaps, totals}'
# 0.86.0：薄缺口 75 个时翻到第 4 页；matched 恒 75，hasMore 到最后一页才 false
curl -sS 'http://127.0.0.1:7787/api/skills/usage?days=7&thinOnly=1&limit=20&offset=60' | jq '{matched, hasMore, limit, offset, gaps: [.gaps[].skill]}'
```

### 候选技能（draft）

模型只能把经验写成**候选**（`<data_dir>/skill-drafts/<name>.md`，与 `skills/` 平级），
采纳与丢弃只由人触发：候选不进 `GET /api/skills`、不进 `<runtime_state>`，模型侧也没有
`skill_promote` / `skill_discard` 工具。名字规则、256 KiB 上限与技能一致，候选最多 200 个。

| 方法 | 路径 | 用途 |
|---|---|---|
| GET | `/api/skills/drafts?bucket=` | `{count, items: DraftSummary[]}`，按 `proposedAt` 降序、同名升序；`bucket` 是过滤后的条数。每项带 `descriptionChars` 与 `thinDescription`（草稿允许空描述，此时是 `0 字` + `true`） |
| POST | `/api/skills/drafts` | `{name, description?, body, sourceSession?, proposedBy?}` → `DraftSummary`；`description` 可以空（半成品也值得先落下来，列表里标 `thinDescription`），同名候选覆盖、同名真技能 409 |
| POST | `/api/skills/drafts/purge` | `{olderThanDays, dryRun?}` → `PurgeReport`；批量清沉睡候选（只给人用） |
| GET | `/api/skills/drafts/{name}` | `{ ...DraftSummary, body }`；名字非法 400、不存在 404 |
| POST | `/api/skills/drafts/{name}/promote` | `{overwrite?: bool}` → `{skill: Skill, promoted: true}`；同名技能已存在且未带 `overwrite` 时 409 |
| DELETE | `/api/skills/drafts/{name}` | `{deleted: true, name}`（丢弃候选） |

```ts
interface DraftSummary {
  name: string;
  description: string;
  descriptionChars: number; // 与 SkillSummary.descriptionChars 同一口径；空描述是 0
  thinDescription: boolean; // descriptionChars < 12
  proposedBy: string;      // session:s_xxx / agent / api（POST 缺省记 api）
  proposedAt: string;      // UTC RFC3339（毫秒）
  sourceSession: string | null;
  bytes: number;
  updatedAt: string;       // frontmatter 的 updated-at；缺失时回退文件 mtime
  ageDays: number;         // 距今天数（由 updatedAt 算，向下取整，最小 0）
  bucket: "fresh" | "stale" | "sleeping";  // ageDays < 7 / 7–29 / >= 30
  warnings: string[];
}

interface PurgeReport {
  matched: number;   // 命中条数（dryRun 下也是这个数）
  deleted: number;   // 真删掉的条数；dryRun 恒为 0，删失败的不计入
  names: string[];   // 命中名单，按 updatedAt 升序（最久没动的在前），最多 200 个
}
```

候选文件的 frontmatter 是扁平 `key: value`：`name`、`description`、`proposed-by`、
`proposed-at`、`updated-at`、可选 `source-session`。`proposed-at` 记「谁什么时候提的」，
`updated-at` 记「最后一次动过」——写入候选时会刷新，分档与清理都按它算。采纳时 `promote_draft` 把 description 用候选的、
正文原样落成 `SKILL.md`，并把 `proposed-by` / `proposed-at` / `source-session` 写进
技能 frontmatter 作溯源，然后删掉候选文件。

**分档与清理**：

- `GET /api/skills/drafts?bucket=fresh|stale|sleeping` 按「多久没动」过滤（大小写不敏感），
  `count` 是过滤后的条数；缺省返回全部。其它值 → `400`（`bucket 只能是 fresh / stale / sleeping`）。
- `POST /api/skills/drafts/purge` 一次清掉沉睡候选。`olderThanDays` 必填且必须是 `1–3650`
  的整数（缺省、非数字、非整数、越界都 `400`，不会悄悄用默认值）；**闭区间**：`ageDays >= olderThanDays`
  命中，所以 `30` 就是「30 天前及更久没动过」。按 `updatedAt` 算，不看 `proposedAt`。
- `dryRun: true` 只算不删：`matched` / `names` 照常给，`deleted` 恒为 0。
- 单个文件删失败不中断整批：`deleted` 只算真删掉的，剩下的留在盘上等下一次。

**路由顺序**：drafts 的静态子路径（`drafts` 本身与 `drafts/purge`）注册在 `/api/skills/{name}`
与 `/api/skills/drafts/{name}` 之前，否则 `{name}` 会把 `drafts` / `purge` 当成名字吃掉。
新增静态子路径时插在同一位置。

```bash
# 模型（或任何客户端）提候选
curl -sS -X POST http://127.0.0.1:7787/api/skills/drafts \
  -H 'content-type: application/json' \
  -d '{"name":"release-notes","description":"按提交历史整理发版说明","body":"## 何时用\n准备发版时。","proposedBy":"session:s_demo"}'
# 人看候选并采纳（也可以只看沉睡的）
curl -sS 'http://127.0.0.1:7787/api/skills/drafts?bucket=sleeping' | jq '.items[] | {name, ageDays}'
# 先空跑看一眼要删什么，再真删
curl -sS -X POST http://127.0.0.1:7787/api/skills/drafts/purge \
  -H 'content-type: application/json' -d '{"olderThanDays":30,"dryRun":true}'
curl -sS -X POST http://127.0.0.1:7787/api/skills/drafts/purge \
  -H 'content-type: application/json' -d '{"olderThanDays":30}'
curl -sS -X POST http://127.0.0.1:7787/api/skills/drafts/release-notes/promote \
  -H 'content-type: application/json' -d '{"overwrite":false}'
```

错误口径：名字非法 → 400；候选超过 200 个或正文超 256 KiB → 400；候选不存在 → 404；
同名真技能存在（写候选或采纳且不带 `overwrite`）→ 409，`code` 为 `conflict`；
`bucket` 不认识或 `olderThanDays` 不在 `1–3650` → 400。
