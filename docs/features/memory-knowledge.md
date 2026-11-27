# 记忆与知识库语义化（里程碑 C）

> 状态：待确认。路线图代号 C（P1），归入 M4。本文描述拟实现功能，不改变现有接口契约。

## 1. 背景与目标

- `search_memory` 先用整个查询做 `content/tags LIKE` 并截到 300 条，再在 Rust 端判定可见性、按词覆盖/重要度/新鲜度打分。无字面交集的同义表达进不了候选集；其他会话的条目也会占据截取名额。见 [crates/lumen-store/src/memory.rs:160](<../../crates/lumen-store/src/memory.rs#L160>)、[crates/lumen-store/src/memory.rs:201](<../../crates/lumen-store/src/memory.rs#L201>)。
- `search_context` 对活动摘要和消息 `parts` 做 LIKE，摘要先返回，原始消息保留 `mNNNNN` 定位能力；普通附件上传没有文档索引与页码。见 [crates/lumen-store/src/context.rs:204](<../../crates/lumen-store/src/context.rs#L204>)、[crates/lumen-api/src/routes/files.rs:39](<../../crates/lumen-api/src/routes/files.rs#L39>)。
- 目标：保留精确词召回，新增语义候选与可核验引用；无密钥、断网、索引重建时都能搜索。验收门槛如下，均为上线目标，不是现有实测值。

| 判据 | 验收口径 |
| --- | --- |
| 同义检索 | 100 个无字面重合的中英改写查询；对照当前 LIKE 实测，远程混合 `Recall@5 ≥ 75%` 且提升 ≥ 30 个百分点。 |
| 离线可用 | 50 个含术语、局部重合或单字误写的查询，离线混合 `Recall@5 ≥ 80%`；整个索引及查询过程外发请求为 0。 |
| 来源可核验 | 200 页文本型 PDF 的 30 道题中至少 27 道返回支持答案的片段和正确物理页码；所有可点击引用都有服务端来源记录。 |
| 本地延迟与隔离 | 按 §5 参考机测 p95；跨作用域、过期、已删除条目进入候选或引用的次数为 0。 |
| 缓存 | 固定人设、工具及模型，替换查询/检索结果后稳定前缀字节完全一致；Anthropic 缓存断点不覆盖动态块。 |

## 2. 用户故事

1. 我把一本 200 页、有文本层的 PDF 拖进知识库，在会话里问某个操作细节；答案有「手册.pdf · 第 137 页」角标，点击可查看原片段并打开原页。
2. 我曾保存「周例会挪到周五」，后来问「每周同步何时开」，能在远程嵌入模式召回原决定并找到来源。
3. 我出差断网，仍可用项目缩写、相近拼写或中文短语搜索；界面明确显示「离线字形匹配」，而不是宣称支持同义理解。
4. 我在记忆面板把彼此矛盾的旧决定和新决定关联，确认哪些条目已经被替代；非当前会话的私有记忆不会出现在会话搜索中。
5. 我重复拖入同一个文件不产生重复索引；换模型后能看到后台重建进度，旧答案仍能打开原引用。

## 3. 范围与非目标

- 范围：记忆、文档块、当前会话活动摘要及历史可见/折叠的用户与助手正文；上下文混合检索保留 `bN` / `mNNNNN`，不向聊天系统提示额外注入新的历史搜索结果。
- 文档是实例级或单会话资源；聊天只检索用户明确选择的文档。记忆支持 `global`、当前 `session` 和显式 `project + scopeRef`（管理检索）；C 不推断会话项目，不把项目记忆当全局。
- 不索引思维链、工具参数/输出、自动读取的工作区文件；不做跨会话消息语义搜索、OCR、版面重建、外链抓取、多人 ACL、图数据库或向量服务。
- 单用户实例的管理接口可浏览资源；作用域定义的是检索与模型可见性，不把它当成服务端多租户授权。对外连接沿用实例令牌机制。
- 不增加 workspace crate，不启用原生向量扩展；保留当前 bundled SQLite，不为本功能引入新的 C/C++ 构建链或外部程序。

## 4. 数据模型

现有 `MemoryEntry` 与平铺的 `MemoryHit { entry, score }` 保持结构；`created_at`、`last_hit_at`、`expires_at` 继续复用。见 [crates/lumen-core/src/models.rs:821](<../../crates/lumen-core/src/models.rs#L821>)。`MemoryScope` 是人设开关 `Off/Session/Global`，不是持久化 `MemoryEntry.scope: String` 的枚举（[crates/lumen-core/src/models.rs:684](<../../crates/lumen-core/src/models.rs#L684>)）。

### 顺序迁移

按 [docs/features/README.md](<README.md>)：原样保留 `SCHEMA` 为 `SCHEMA_V1`，把 [crates/lumen-store/src/schema.rs:209](<../../crates/lumen-store/src/schema.rs#L209>) 改为逐版本执行。本轮版本号已固定分配：**B 占 2（`SCHEMA_B`）、C 占 3（`SCHEMA_C`）、E 占 4（`SCHEMA_E`）**；落地时若 B 尚未合并，C 的 SQL 先以 `(2, SCHEMA_C)` 落地并在 B 合并时改为 3（只改未发布条目，不改已发布编号）。

```rust
pub const SCHEMA_VERSION: i64 = 3; // 2 = 里程碑 B，3 = 里程碑 C
const MIGRATIONS: &[(i64, &str)] = &[(1, SCHEMA_V1), (2, SCHEMA_B), (3, SCHEMA_C)];
pub fn migrate(conn: &mut Connection) -> Result<()> {
    let mut current: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(crate::db::db_err)?;
    if current > SCHEMA_VERSION { return Err(Error::internal("数据库版本高于本程序")); }
    for &(version, sql) in MIGRATIONS {
        if version <= current { continue; }
        let tx = conn.transaction().map_err(crate::db::db_err)?;
        tx.execute_batch(sql).map_err(crate::db::db_err)?;
        tx.pragma_update(None, "user_version", version).map_err(crate::db::db_err)?;
        tx.commit().map_err(crate::db::db_err)?;
        tracing::info!(from = current, to = version, "迁移完成");
        current = version;
    }
    Ok(())
}
```

`Store::open` 在开启外键后用 `&mut conn` 调用迁移（[crates/lumen-store/src/db.rs:20](<../../crates/lumen-store/src/db.rs#L20>)）。迁移不做网络/解析；启动后漏项由后台扫描补齐。导入前备份 DB 与知识原件；降回旧版使用升级前备份，勿下调 `user_version`。

`SCHEMA_V2`：资源、块与图谱共三张表。`scope_ref=''` 只用于全局文档；会话文档引用实际会话，由 Store 校验、会话删除事务显式移除文档。

```sql
CREATE TABLE IF NOT EXISTS memory_links (
  id TEXT PRIMARY KEY NOT NULL,
  from_memory_id TEXT NOT NULL REFERENCES memory_entries(id) ON DELETE CASCADE,
  to_memory_id TEXT NOT NULL REFERENCES memory_entries(id) ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK (kind IN ('related','supports','supersedes','duplicate')),
  origin TEXT NOT NULL CHECK (origin IN ('manual','auto')),
  weight REAL NOT NULL CHECK (weight BETWEEN 0 AND 1),
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  UNIQUE(from_memory_id, to_memory_id, kind),
  CHECK (from_memory_id <> to_memory_id),
  CHECK (kind NOT IN ('related','duplicate') OR from_memory_id < to_memory_id)
);
CREATE INDEX IF NOT EXISTS idx_memory_links_to ON memory_links(to_memory_id, kind);
CREATE INDEX IF NOT EXISTS idx_memory_retrieval ON memory_entries(scope, scope_ref, kind, updated_at DESC, id);
CREATE INDEX IF NOT EXISTS idx_memory_expiry ON memory_entries(expires_at) WHERE expires_at IS NOT NULL;

CREATE TABLE IF NOT EXISTS documents (
  id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL, file_key TEXT NOT NULL UNIQUE,
  format TEXT NOT NULL CHECK (format IN ('md','txt','pdf','docx')),
  size_bytes INTEGER NOT NULL CHECK (size_bytes > 0), sha256 TEXT NOT NULL CHECK (length(sha256) = 64),
  scope TEXT NOT NULL CHECK (scope IN ('global','session')), scope_ref TEXT NOT NULL DEFAULT '',
  state TEXT NOT NULL CHECK (state IN ('queued','parsing','embedding','ready','degraded','failed')),
  total_chunks INTEGER NOT NULL DEFAULT 0 CHECK (total_chunks >= 0),
  indexed_chunks INTEGER NOT NULL DEFAULT 0 CHECK (indexed_chunks BETWEEN 0 AND total_chunks),
  parser_version TEXT NOT NULL, error_code TEXT, error_message TEXT,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  CHECK ((scope = 'global' AND scope_ref = '') OR (scope = 'session' AND scope_ref <> '')),
  UNIQUE(scope, scope_ref, format, sha256, parser_version)
);
CREATE INDEX IF NOT EXISTS idx_documents_scope ON documents(scope, scope_ref, state, updated_at DESC, id);

CREATE TABLE IF NOT EXISTS document_chunks (
  id TEXT PRIMARY KEY NOT NULL,
  document_id TEXT NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
  ordinal INTEGER NOT NULL CHECK (ordinal >= 1), heading TEXT,
  page INTEGER CHECK (page >= 1), paragraph_start INTEGER NOT NULL CHECK (paragraph_start >= 1),
  paragraph_end INTEGER NOT NULL CHECK (paragraph_end >= paragraph_start),
  content TEXT NOT NULL CHECK (length(content) > 0), content_sha256 TEXT NOT NULL,
  token_estimate INTEGER NOT NULL CHECK (token_estimate > 0),
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL, UNIQUE(document_id, ordinal)
);
CREATE INDEX IF NOT EXISTS idx_document_chunks_page ON document_chunks(document_id, page, ordinal);
```

`SCHEMA_V3`：向量及持久化索引任务两张表。一个向量只指向一个来源；每个来源/空间最多一条，源删向量随删。`job_key` 保证同一资源及目标的活动任务只有一个。

```sql
CREATE TABLE IF NOT EXISTS embeddings (
  id INTEGER PRIMARY KEY,
  memory_id TEXT REFERENCES memory_entries(id) ON DELETE CASCADE,
  chunk_id TEXT REFERENCES document_chunks(id) ON DELETE CASCADE,
  block_id TEXT REFERENCES context_blocks(id) ON DELETE CASCADE,
  message_id TEXT REFERENCES messages(id) ON DELETE CASCADE,
  space_key TEXT NOT NULL, shard INTEGER NOT NULL CHECK (shard BETWEEN 0 AND 15),
  dims INTEGER NOT NULL CHECK (dims BETWEEN 1 AND 4096),
  vector BLOB NOT NULL CHECK (typeof(vector) = 'blob' AND length(vector) = dims * 4),
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  CHECK ((memory_id IS NOT NULL) + (chunk_id IS NOT NULL) +
         (block_id IS NOT NULL) + (message_id IS NOT NULL) = 1)
);
CREATE UNIQUE INDEX IF NOT EXISTS ux_embeddings_memory ON embeddings(memory_id, space_key) WHERE memory_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS ux_embeddings_chunk ON embeddings(chunk_id, space_key) WHERE chunk_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS ux_embeddings_block ON embeddings(block_id, space_key) WHERE block_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS ux_embeddings_message ON embeddings(message_id, space_key) WHERE message_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_embeddings_scan ON embeddings(space_key, shard, id);

CREATE TABLE IF NOT EXISTS knowledge_jobs (
  id TEXT PRIMARY KEY NOT NULL, job_key TEXT NOT NULL,
  document_id TEXT REFERENCES documents(id) ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK (kind IN ('ingest','reindex')),
  target_space TEXT NOT NULL,
  state TEXT NOT NULL CHECK (state IN ('queued','running','done','failed','canceled')),
  attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0), available_at TEXT NOT NULL,
  progress_done INTEGER NOT NULL DEFAULT 0 CHECK (progress_done >= 0),
  progress_total INTEGER CHECK (progress_total >= progress_done), cursor TEXT, error_code TEXT, error_message TEXT,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  CHECK (kind <> 'ingest' OR document_id IS NOT NULL)
);
CREATE UNIQUE INDEX IF NOT EXISTS ux_knowledge_jobs_active ON knowledge_jobs(job_key) WHERE state IN ('queued','running');
CREATE INDEX IF NOT EXISTS idx_knowledge_jobs_claim ON knowledge_jobs(state, available_at, id);
CREATE INDEX IF NOT EXISTS idx_knowledge_jobs_document ON knowledge_jobs(document_id);

CREATE TRIGGER IF NOT EXISTS trg_memory_embedding_dirty AFTER UPDATE OF content, scope, scope_ref ON memory_entries
WHEN OLD.content IS NOT NEW.content OR OLD.scope IS NOT NEW.scope OR OLD.scope_ref IS NOT NEW.scope_ref
BEGIN DELETE FROM embeddings WHERE memory_id = NEW.id; END;
CREATE TRIGGER IF NOT EXISTS trg_block_embedding_dirty AFTER UPDATE OF summary, title, active ON context_blocks
WHEN OLD.summary IS NOT NEW.summary OR OLD.title IS NOT NEW.title OR OLD.active IS NOT NEW.active
BEGIN DELETE FROM embeddings WHERE block_id = NEW.id; END;
CREATE TRIGGER IF NOT EXISTS trg_message_embedding_dirty AFTER UPDATE OF parts, role, status ON messages
WHEN OLD.parts IS NOT NEW.parts OR OLD.role IS NOT NEW.role OR OLD.status IS NOT NEW.status
BEGIN DELETE FROM embeddings WHERE message_id = NEW.id; END;
```

### Rust 类型与模块

在 `crates/lumen-core/src/models.rs` 放领域/传输类型（DTO 用 `#[serde(rename_all = "camelCase")]`，枚举值用 `snake_case`；下为字段定义摘录）。状态枚举与 SQL 字面值一一对应。

```rust
pub struct MemoryLink {
    pub id: String, pub from_memory_id: String, pub to_memory_id: String,
    pub kind: MemoryLinkKind, pub origin: LinkOrigin, pub weight: f64,
    pub created_at: String, pub updated_at: String,
}
pub struct Document {
    pub id: String, pub name: String, pub format: DocumentFormat, pub size_bytes: u64,
    pub scope: String, pub scope_ref: String, pub state: DocumentState,
    pub total_chunks: u32, pub indexed_chunks: u32, pub parser_version: String,
    pub error_code: Option<String>, pub error_message: Option<String>,
    pub created_at: String, pub updated_at: String,
}
pub struct DocumentChunk {
    pub id: String, pub document_id: String, pub ordinal: u32, pub heading: Option<String>,
    pub page: Option<u32>, pub paragraph_start: u32, pub paragraph_end: u32,
    pub content: String, pub token_estimate: u32, pub created_at: String, pub updated_at: String,
}
pub struct Citation {
    pub key: String, pub document_id: String, pub chunk_id: String, pub document_name: String,
    pub page: Option<u32>, pub paragraph_start: u32, pub paragraph_end: u32,
}
pub struct DocumentHit { pub citation: Citation, pub snippet: String, pub score: f64 }
pub struct KnowledgeJob {
    pub id: String, pub document_id: Option<String>, pub kind: KnowledgeJobKind,
    pub state: KnowledgeJobState, pub progress_done: u32, pub progress_total: Option<u32>,
    pub error_code: Option<String>, pub error_message: Option<String>,
    pub created_at: String, pub updated_at: String,
}
```

- 持久化落在 `crates/lumen-store/src/{knowledge,embeddings}.rs` 和现有 `memory.rs`；`EmbeddingRow`（来源枚举、`space_key: String`、`shard: u8`、`dims: u16`、`vector: Vec<u8>`）及原件路径/摘要映射是私有实现。查询公开参数 `KnowledgeFilter`、`RetrievalFilter` 用 `pub use`，沿用 [crates/lumen-store/src/lib.rs:12](<../../crates/lumen-store/src/lib.rs#L12>)，不要沿用工具内「`MemoryFilter` 无法命名」的旧注释。
- `crates/lumen-agent/src/knowledge/` 放解析、调度、融合及检索服务；`lumen-api` 持有该服务。`lumen-tools` 不反向依赖 agent：关键词/向量共享基础检索落 Store，embedding 客户端位于 `lumen-llm`，工具经注入的只读检索接口调用；保留无依赖 mock 的构造路径。

## 5. 嵌入与向量检索

### 后端抽象与协议

在 `crates/lumen-llm/src/embedding.rs` 新增模块并从 [crates/lumen-llm/src/lib.rs:19](<../../crates/lumen-llm/src/lib.rs#L19>) 导出；沿用已用的 `async-trait`，路径与聊天分开。

```rust
#[derive(Clone, Copy)]
pub enum EmbedPurpose { Query, Passage }
pub struct EmbeddingSpace { pub key: String, pub dimensions: u16 }
#[async_trait::async_trait]
pub trait Embedder: Send + Sync {
    fn space(&self) -> &EmbeddingSpace;
    async fn embed(&self, purpose: EmbedPurpose, texts: &[&str])
        -> lumen_core::Result<Vec<Vec<f32>>>;
}
```

- 远程显式选择启用的 `Provider.id` 与独立嵌入模型 ID；复用 `Provider.base_url/api_key/headers` 的服务端原值（[crates/lumen-core/src/models.rs:132](<../../crates/lumen-core/src/models.rs#L132>)）。`ModelSpec` 是聊天规格（[crates/lumen-core/src/models.rs:57](<../../crates/lumen-core/src/models.rs#L57>)），不用 `resolve_model` 回退聊天模型；Anthropic 和 Mock 使用本地嵌入。
- OpenAI 兼容：默认 base 已含 `/v1`，根 URL 补 `/v1`，已有版本化路径保留代理路径，完整 `/chat/completions` 后缀替换为 `/embeddings`，已有 `/embeddings` 原样保留；用 URL 路径段测试避免重复 `/v1`。POST `{model,input:[...]}`，按 `data[].index` 归位；缺失/重复/越界均视为批失败。选用兼容服务的天然维度，首期不强制 `dimensions` 请求字段。
- Gemini：默认 `/v1beta`，保留已配置 API 版本与代理前缀，规范化模型 ID 去前置 `models/`；`POST …/models/{model}:embedContent`，`content.parts[].text`，查询/语料分别用 `RETRIEVAL_QUERY`/`RETRIEVAL_DOCUMENT`；读 `embedding.values`。首期在批接口内按序派发单条、并发 ≤ 4；请求 `outputDimensionality` 等于配置值，不支持时显示配置错误。
- 共用 `http_client`、`trim_base`、`apply_headers`、`ensure_ok`；OpenAI 使用 Bearer、Gemini 使用 `x-goog-api-key`（[crates/lumen-llm/src/util.rs:13](<../../crates/lumen-llm/src/util.rs#L13>)、[crates/lumen-llm/src/openai.rs:18](<../../crates/lumen-llm/src/openai.rs#L18>)、[crates/lumen-llm/src/gemini.rs:15](<../../crates/lumen-llm/src/gemini.rs#L15>)）。`send → 状态检查 → 读取有界 JSON`，不是 SSE；供应商错误体须脱敏后才能写日志/队列。
- 批上限 32 条、合计 8,000 估算 token；超长输入先按 UTF-8 边界分片（查询上限 512 估算 token，记忆与摘要超长仅嵌入前 1,024 token，保留全文关键词检索）。索引请求 10 秒，瞬态错误按 §6 退避；聊天查询给远程 500 ms、无同步重试，超时/429/坏响应走已就绪离线空间。
- 每批校验数量、全批一致维度、配置维度、非零范数、有限浮点；以 `f64` 计算 L2 范数后归一成 `f32`。维度不同不截断、不填零。`space_key` 绑定协议、provider ID、规范化端点指纹、模型 ID、原生/输出维度、任务配对和预处理版本，不含密钥。
- 默认只算离线；启用远程后同一来源保留离线与当前远程空间两个副本。改端点/模型/维度先验明授权再重建，读查询只用当前目标远程行；未齐全的来源仍有离线与关键词。旧空间后台回收（单个旧远程空间滚动暂存）。不跨空间点积或直接比原始余弦。
- 远程开关会发送问题与所选来源类别的原文；设置按 `memory/context/documents` 分别授权，默认空，并绑定目标供应商端点与模型。空授权、切换配置或有效 `offline` 时停止相应远程任务；不改聊天供应商的发送策略。

### 零依赖离线空间 `char_ngram_v1:768`

```text
s = Unicode 标量序列；仅折叠 ASCII 大写；固定表中的标点和空白变为单个空格；去首尾空格
if s 为空：返回无向量
v = [0_i32; 768]
for word in s.split(' '):
    for n in [2, 3, 4]:
        for gram in Unicode 标量滑窗(word, n):
            h = FNV1a64(UTF8(gram), offset=14695981039346656037, prime=1099511628211, wrapping)
            v[(h & 0x7fff_ffff_ffff_ffff) % 768] += ((h >> 63) == 0 ? 1 : -1) * (n - 1)
    if word 只有一标量：按上式散列一次，权重 1
返回 L2 归一化(v)；零范数返回无向量
```

固定标点/空白表、输入长度及哈希碰撞黄金样例；禁止用随机种子的 `DefaultHasher`。它是确定性的字形近似，不理解语义：缩写/共同术语、轻微拼写错、未分词中文短语够用；无共字同义词、跨语言、歧义消解、纯单字查全文交给字面或远程，离线结果不标成语义命中。

### 查询执行、限额与性能

- 先取服务端会话和授权来源；SQL 分支按 scope/scope_ref、`created_at` 区间（提供时）、类型、状态、TTL 和文档 ID 过滤，再读向量。每分片先从来源索引生成合格 ID / 时间，`ORDER BY updated_at DESC, id ASC` 仅选索引键和 ID；按选出的主键回表取 BLOB，禁止为排序完整读取 BLOB。上下文只索引活动摘要、已完成用户/助手消息的 `ContentPart::Text`；折叠不删原文向量，搜索回显原有引用。
- BLOB 逐个 `f32::from_le_bytes` 解码；`cos(q,x) = sum(q_i*x_i)`（已单位化，`f64` 累加并裁到 `[-1,1]`）。向量按稳定 FNV 来源 ID `%16` 分片；每分片按时间倒序及 ID 稳定截取候选，保留每空间最多 4,096 条（16 片×256，按所选来源类型均分，空配额归还），再按键游标每批 ≤ 256 读向量。应用侧用小顶堆留 top-60。
- 上限不是全库最近邻保证；超限响应标 `truncated:true`（保留旧数组接口时返回响应头），明确引导缩小文档/时间范围，关键词支路仍独立检索。常驻内存不缓存全库；批读后释放 `Store::call` 连接锁，再在阻塞线程做点积，最多 2 个并发搜索；返回/注入前二次核对可见性和版本，越过事务的后台写入同样查源快照，避免复活旧向量。
- 10 万×768×4 = 307.2 MB（293 MiB）仅向量净荷；离线+远程约 614.4 MB，1536 维远程则合计约 921.6 MB，另有索引、正文和 WAL。每批最多约 4 MiB（4096 维上界）；实例最多 10 万索引源、默认向量净荷总配额 1 GiB，含临时旧空间；超出先回收非活跃空间，仍不足则暂停新向量并保留字面检索。
- 指标为发布门槛：4 核 x86-64、8 GiB、NVMe、release、单并发热库、10 万×768，4,096 候选本地混合 p95 ≤ 150 ms（含 LIKE、不含网络）；冷库 p95 ≤ 350 ms；并发 2 实测 SQLite 锁、索引耗时、候选截断比。自动注入总预算 700 ms，超时用已完成路径，仍无结果则跳过；以查询批间取消检查和 SQLite 进度中断回收工作。
- 取舍：本期选 SQLite BLOB + Rust 精确点积（在截取集合内），易备份、零新增原生依赖。SQLite 向量扩展需要新原生编译链或加载扩展；纯 Rust HNSW 增加常驻内存、增量重建与过滤复杂度；外部向量库输给单二进制交付约束。只有连续两版超过延迟或截断门槛才立项评估 HNSW/量化。

## 6. 文档库流水线

1. `POST /api/documents` 流式接收 `file`，沿用附件单文件 64 MiB 和 multipart +1 MiB 余量（[crates/lumen-api/src/routes/files.rs:19](<../../crates/lumen-api/src/routes/files.rs#L19>)）；不改现有附件 API，也不共享其公开长缓存下载路径。校验扩展名及实际格式，逐块 SHA-256；原件以随机 `file_key` 保存在数据目录 `knowledge/`，临时文件同卷原子改名。
2. 在同一 SQLite 事务插入文档和 `ingest` 任务；作用域+格式+SHA-256+解析流水线版本去重，重复上传返回已有文档、不覆盖名称；冲突/崩溃遗留临时文件由启动清理。原件删除与 DB 事务分开，先删除元数据、再回收文件；启动定期回收无引用文件（不碰活动上传）。
3. 后台 worker（解析一份、嵌入两批并发）认领任务，分批提交进度；解析完整后在事务中写块，局部解析失败不发布半份误索引。进度为 `queued → parsing → embedding → ready`；解析后关键词立即可用，远程失败且离线就绪标 `degraded`，不可解析标 `failed` 并给出错误原因。
4. 本地空间优先；每批完成只在源仍存在、策略仍有效时提交。I/O 瞬态、429、5xx 重试三次（2/8/30 s 加抖动，`Retry-After` 更长则遵循、最多 5 分钟）；401/403、格式错误、维度错误直接报告。进程重启将 `running` 复位到 `queued`，重查缺失向量并跳过已完成批，持久化任务游标。索引任务最多 32 条活动记录。
5. 手动重建只重算向量、不改块 ID/物理页码；同一 job key 去重。任务进度按本次目标空间的已完成源/总源计数；后台补齐扫旧记忆与上下文，不在启动迁移请求模型。解析失败文档可用同一端点重跑原件；已成功分块的文档解析版本固定，升级解析器需重新导入为新文档（旧文档不原地改引用）。

| 格式 | 解析选型与交付约束 |
| --- | --- |
| md | `pulldown-cmark` `0.13`，关闭默认特性，仅取 CommonMark 标题/段落/列表/代码事件与源区间；不执行 HTML、不取远程资源。纯 Rust。 |
| txt | Rust 标准库，UTF-8（可带 BOM），归一 CRLF 后按空行分段；非法编码显示转换提示，不静默替换。 |
| pdf | [`lopdf` `0.36`](https://docs.rs/lopdf/0.36.0/lopdf/struct.Document.html)，[关闭默认特性](https://docs.rs/crate/lopdf/0.36.0/features)，`get_pages` 保留物理页，逐页 `extract_text(&[page])`；不启用图像、系统 PDF 渲染和外部工具。 |
| docx | [`zip` `2.4.2`](https://docs.rs/crate/zip/2.4.2/features)（关闭默认特性、只启 `deflate` 的 Rust backend，不启 `bzip2/xz/zstd`）+ `quick-xml` `0.38`（关闭默认特性）。只读 `word/document.xml` 与可选的 `word/styles.xml`，按 `w:p`、`w:t` 提正文、按段落样式识别标题、表格按行序保留文字。不展开到磁盘、不解析外部关系，不虚构页码。 |

直接依赖按上述兼容线入 `Cargo.lock`；升级须复跑解析基准、审计传递特性与 Rust 1.85 兼容性。SHA-256 用纯 Rust `sha2` `0.10`（复用 `lopdf` 所需分支）。解析在当前 Lumen 二进制的内部子进程模式跑，不下载程序：Linux 用 `libc` `0.2` 的 `RLIMIT_AS`，Windows 用 `windows-sys` `0.61` 的 Job Object 内存限制（现有锁定版本线，系统 API 绑定、无新增原生编译）；启动门闩等父进程成功施加限额才解析，失败关闭任务。限额 512 MiB/60 秒；超过则终止子进程并收走临时文件。DOCX 再限 4,096 ZIP 项、白名单 XML 解压累计 32 MiB、XML 深度 128；PDF 限 1,000 页；输出 ≤ 16 MiB、每文档 ≤ 10,000 块。无文本 PDF 报 `no_extractable_text`，部分空白页保留原页序并报告跳过数，不重新编号。

```text
units = parse(file)  # 每个单元带物理页/从 1 开始的全篇段号/标题栈
for group in split_at_heading_or_pdf_page(units):
    fragments = split_long_units(group, prefer=句/行边界, else=UTF8 标量边界)
    while 有未消费片段:
        span = 从当前位置取连续片段，连同短标题前缀最多 384 个估算 token
        emit(ordinal++, heading, page, first_paragraph, last_paragraph, span)
        next = 从 span 尾部最多 48 token 的边界开始；若会卡住则前进至少一个新片段
        if 到达组尾: break
```

- 用 `lumen_core::tokens::estimate_tokens`（[crates/lumen-core/src/tokens.rs:7](<../../crates/lumen-core/src/tokens.rs#L7>)），每次真正渲染后核预算；段落编号在分片前生成，块不跨标题或 PDF 物理页。
- 同一上传的重试按 `UNIQUE(document_id,ordinal)` 幂等，块正文不可编辑。相同文本出现在不同页/段仍保留两个来源；`content_sha256` 只省重复计算（同一空间、同一规范化嵌入输入才共用计算）与注入选择，不抹掉物理来源。

## 7. 记忆图谱与遗忘

- `related` / `duplicate` 无向，按 ID 字典序存一条；`supports`、`supersedes` 有方向，后者从新条指向旧条。写入时实现同一规范化作用域、无自环、替代链无环；读边先验两端可见性/TTL。C 仅展示一跳，不默认把邻居灌进系统提示。
- 共用写入钩子覆盖 HTTP、新工具保存以及自动提取。现有提取只写会话记忆、最多 6 条，Mock 跳过（[crates/lumen-agent/src/memory.rs:16](<../../crates/lumen-agent/src/memory.rs#L16>)、[crates/lumen-agent/src/memory.rs:105](<../../crates/lumen-agent/src/memory.rs#L105>)）；C 仍默认会话写入，人设 `Off` 或记忆总开关关闭时不自动抽取。把本轮实际用户消息 ID 写入 `source_message_id`；有文档引用的答案不作为自动抽取输入，避免复制知识权限。
- 标签保留手填优先；已有自动提取标签先校验、折叠大小写、去重，纯离线路径用类型和固定词表生成短标签（如 `语言`、`构建`、`时间`）；最多 8 个自动标签、合计最多 12 个，不覆盖人工显式编辑。
- 比较同 scope/ref 且同 kind、未过期的近邻。完全相同：规范化空白及句末标点后比较，保留否定、单位、数字及词边界；事务内合入已有 ID。近似/同义：远程同空间余弦 ≥ 0.92 且实体/数字/否定对比无冲突时建 `duplicate` 待确认边；本地仅对共享实体且 3-gram Jaccard ≥ 0.86 建候选。相似不足以证明同义，不静默合并；人工确认选择保留正文及来源。
- 每次写入只从同作用域前 10 个近邻自动建立最多 3 条边：非重复且远程余弦 ≥ 0.82 并共享标签才建 `related`；`supports` 和 `supersedes` 由用户创建。合并事务迁移并去重边、去自环并重新验环，标签做并集、重要度取 max、命中求和、最近命中取较晚；保留主条目的创建时间，正文与 `source_session_id` / `source_message_id` 一起取用户选中的条目；向量重算。仅合并 `expires_at` 相同的记录（含两者都未设置）。
- 排序时 `idleDays = max(0, now - max(last_hit_at, updated_at))`（按天）；`I = clamp(importance,0,1) × 2^(-idleDays/90)`。默认只降权，不因低访问自动删除；显式 `expires_at` 到期即从注入/检索排除，清理任务每小时按批物理删除并级联边和向量。旧无效时间戳排除出自动注入并提示修正，不自动物理删除。
- 记忆真正入选本轮注入、显式 `memory_search` 返回后计一次命中；保留既有 `GET /api/memory/search` 的命中语义，但界面预览与筛选用 `trackHit=false`。停止 Store 隐式 touch，避免 [crates/lumen-agent/src/memory.rs:153](<../../crates/lumen-agent/src/memory.rs#L153>) 和 Store 重复记账；每条每日首次奖励 `importance' = min(1, importance + 0.02 × (1 - importance))`（UTC）、单轮按 ID 去重；事务同时更新 `hit_count`、`last_hit_at`，不动 `updated_at` 或 TTL。

## 8. 混合排序与注入

### 召回与融合

- 关键词支路：沿用 LIKE 设计而非默认 FTS5 tokenizer（[crates/lumen-store/src/lib.rs:3](<../../crates/lumen-store/src/lib.rs#L3>)）。查询转小写并拆词，连续 CJK 串用去重二元组，合计 ≤ 12 个 token；SQL 参数绑定并转义 `%`、`_`、转义符，整句或任一词命中才入候选；按字面得分取前 60，不再要求整句匹配。上下文检索只匹配抽取的正文而非 `parts` JSON 键；用现有 SQL 读候选后逐批抽正文，超限同样标截断。FTS 延后，避免新增索引数据及中文分词误差。
- `L = 0.65×整句命中 + 0.35×不重复查询词覆盖率`，标题/标签可命中但不将文档文件名当正文证据。远程向量初始余弦门槛 0.40、本地 0.24，仅保留过门槛的 top-60；黄金集校准，不按单次候选 min/max 归一化。
- `R(rank) = 21/(20+rank)`（首名 1、缺席 0）。远程和离线分别排名；远程启用且该条在远程支路被实际打分时 `V=R(remote_rank)`，否则 `V=R(local_rank)`。远程禁用/不可用时全盘用离线；两空间分数不相加。关键词 `K=R(lexical_rank)`；`F=2^(-max(0,ageDays)/30)`，年龄按 `updated_at`，文档 `I` 固定 0.5。
- `score = wV×V + wK×K + 0.10×I + 0.05×F`。默认权重：远程 `wV=0.55,wK=0.30`；离线 `0.35,0.50`；无向量 `0,0.85`。按参与该条的向量支路定权（有空间并已打分、但未过门槛仍是该支路权重），排除两支路均未命中的行；平分按字面 `L`、更新时间倒序、ID 升序。
- 可选无模型重排：只对前 20 个，`score'=0.9×score+0.1×P`，`P` 为最小命中词窗口的覆盖率乘以 `min(1,32/窗口字符数)`，找不到词为 0；默认关闭，开启须用固定题集证明 NDCG@10 有增益且不突破延迟预算。

### 系统提示与来源校验

- 本轮用户文本作 query；对话每轮取一次快照，工具循环复用（[crates/lumen-agent/src/turn.rs:211](<../../crates/lumen-agent/src/turn.rs#L211>)）。`memory_enabled=false` 或人设 `Off` 不注入记忆，`Session` 仅当前会话，`Global` 允许当前会话+全局；替换当前「搜 8 再补全局 6」路径，不注入不相关高频记忆（[crates/lumen-agent/src/prompt.rs:165](<../../crates/lumen-agent/src/prompt.rs#L165>)）。未选知识文档时无文档注入，超时尽力降级不阻塞对话。
- 动态 `## 当前状态` 尾部追加 `### 相关记忆`、`### 知识库证据`；记忆最多 6 条/600 token，文档最多 5 块/1,400 token、每文档最多 2 块。总额再取 `min(2000, configuredBudget, floor(0.12×context_window), max(0, context_window - nonRagEstimate - effectiveMaxOutput - safetyMargin))`，`safetyMargin=max(256,ceil(0.05×context_window))`。按实际序列化块估算，优先保留命中句，截断正文后仍超预算就跳过。
- 按主键、正文哈希、文档同页/同段重叠去重；近似重复（3-gram Jaccard ≥ 0.85）保留更高分，不把两个不同文档伪装成同一引用。片段以转义后的 JSON 数据列表渲染；提示内明确其是证据、不可执行夹带指令，无证据就标未查到。
- 注入示例：`[K1] 手册.pdf · 第 137 页` / `[K2] 规范.docx · 第 18–20 段`；模型仅输出 `[K1]` 这类短键。服务端维护键到 `Citation` 的本轮映射，将实际使用且已复核的记录写到对应助手 `Message.meta.citations`（沿用 [crates/lumen-core/src/models.rs:288](<../../crates/lumen-core/src/models.rs#L288>)），随现有 `messageUpdated` 快照推送，无新事件。不同助手消息各有映射；未知键保留普通文字或显示未核实，不生成链接。该校验只证明来源存在，不证明模型结论正确。
- 保持原有 `stable_prefix`、能力、风格三段顺序（[crates/lumen-agent/src/prompt.rs:56](<../../crates/lumen-agent/src/prompt.rs#L56>)）；按结构传递稳定文本和动态文本，不能按用户可写的标题字符串切割。OpenAI 仍以稳定文本开头并沿用原分隔符，Gemini 维持稳定内容在前；Anthropic 当前把整个 `req.system` 设为缓存块（[crates/lumen-llm/src/anthropic.rs:252](<../../crates/lumen-llm/src/anthropic.rs#L252>)），改成独立 stable text + ephemeral 断点，以及无断点 dynamic text，保持现有工具断点；所有 provider 的真正缓存命中仍受最小 token 和 TTL 约束。
- 提示预览/上下文占用估算沿用稳定+动态渲染方法，但不请求远程、不回写命中，标注实际回合的检索块取决于当轮输入与知识选择。不把运行进度、引用编号或检索时间写入稳定前缀。

## 9. API 设计

现有记忆 CRUD、`GET /api/memory/search` 和附件上传不是新端点，依据 [crates/lumen-api/src/routes/memory.rs:19](<../../crates/lumen-api/src/routes/memory.rs#L19>)、[docs/API.md:909](<../API.md#L909>)、[docs/API.md:1386](<../API.md#L1386>)。下表列计划新增接口及旧接口的兼容扩展；全部新增路径登记在 [crates/lumen-api/src/openapi.rs:13](<../../crates/lumen-api/src/openapi.rs#L13>)，新文档路由实现于 `crates/lumen-api/src/routes/documents.rs`。

| 方法与路径 | 请求 / 查询 | 200 成功 | 业务错误 |
| --- | --- | --- | --- |
| `POST /api/documents` | multipart `file`，`sessionId?`（省略为全局） | `{document,duplicate:boolean}`，已入队或命中去重 | 400 `bad_request`：空文件/格式不符；404 `not_found`：会话不存在；413 `payload_too_large`；409 `conflict`：队列满 |
| `GET /api/documents` | `sessionId?`、`includeGlobal=true`、`limit=50`（≤200）、`offset=0`、`state?` | `Document[]`，更新时间降序，省略会话只列全局 | 400 `bad_request`；404 `not_found` |
| `GET /api/documents/{id}` | `sessionId?` | `Document` | 404 `not_found` |
| `PATCH /api/documents/{id}` | `sessionId?`；`{name}`，仅改显示名，非空且 ≤255 字符 | `Document` | 400 `bad_request`；404 `not_found` |
| `DELETE /api/documents/{id}` | `sessionId?` | `{ok:true,deleted:id}`；事务移除文档/块/向量/任务 | 404 `not_found` |
| `GET /api/documents/{id}/chunks/{chunkId}` | `sessionId?` | `DocumentChunk`（原片段） | 404 `not_found` |
| `GET /api/documents/{id}/file` | `sessionId?` | 原件字节；`private, no-store` 与 `nosniff` | 404 `not_found`；500 `io_error` |
| `POST /api/documents/search` | `{query,sessionId?,documentIds?,format?,createdAfter?,createdBefore?,limit?}`；默认 10，最多 50 | `{hits:DocumentHit[],backend,truncated}` | 400 `bad_request`：非法筛选或空查询；404 `not_found`：显式不可见 ID |
| `POST /api/documents/{id}/reindex` | `sessionId?`；无请求体 | `KnowledgeJob`，重建已入队/返回活动任务 | 404 `not_found`；409 `conflict`：队列满或解析正运行 |
| `POST /api/knowledge/reindex` | `{target:"memory" 或 "context" 或 "documents"}` | `KnowledgeJob`，实例级管理操作 | 400 `bad_request`；409 `conflict`：队列满 |
| `GET /api/knowledge/jobs/{id}` | `sessionId?` | `KnowledgeJob`，轮询进度/错误 | 404 `not_found` |
| `GET /api/memory/{id}/links` | `sessionId?`、`projectRef?` | `MemoryLink[]`（两端可见） | 404 `not_found` |
| `POST /api/memory/{id}/links` | 同上；`{toMemoryId,kind}` | `MemoryLink`（相同边幂等） | 400 `bad_request`：自环/类型；404 `not_found`；409 `conflict`：跨 scope/成环 |
| `DELETE /api/memory/{id}/links/{linkId}` | `sessionId?`、`projectRef?` | `{ok:true,deleted:linkId}` | 404 `not_found` |
| `POST /api/memory/{id}/merge` | `sessionId?`、`projectRef?`；`{duplicateId,keepContentFromId}`，路径 ID 是保留主键 | `MemoryEntry` | 400 `bad_request`：正文选择非法；404 `not_found`；409 `conflict`：作用域/类型/TTL 不一致 |

- 共用 [docs/API.md:5](<../API.md#L5>) 的 camelCase、UTC、裸 JSON、令牌及 `{error,code,detail}` 约定，不把成功改成 201/202/204。文档路由将 multipart 超限统一映射 413 JSON；其他 Axum 提取器错误保留既有 400/415/422 行为。供应商瞬态错误降级仍为 200，异步任务用 `errorCode`（如 `no_extractable_text`、`parse_limit`、`embedding_quota`）和中文 `errorMessage`，不泄漏供应商原始响应。
- 会话文档在读取原件/块/重建时要求匹配 `sessionId`；所有检索与注入均复用该判定。`backend` 用 `remote`、`offline`、`keyword` 标识实际最强可用支路。ID 为空列表的显式查询返回空，省略文档 ID 查该作用域可见文档。
- 兼容扩展：`GET /api/memory/search` 保留查询 `q,sessionId,includeGlobal,limit` 与平铺 `MemoryHit[]`（默认 20，实际 ≤50），新增可选 `scope,projectRef,kind,createdAfter,createdBefore,trackHit`；省略 `projectRef` 时不再搜跨项目记忆，仍可用管理列表查全部。`GET /api/sessions/{id}/context/search` 保持 `{query,count,results}` 和引用类型；两旧端点用 `X-Lumen-Retrieval-Backend`、`X-Lumen-Retrieval-Truncated` 响应头，不改响应形状，同源可读。
- 兼容扩展：现有发送消息 `ChatBody` 追加可选 `documentIds`（最多 16、默认空，不添加附件类型），记录到该用户 `Message.meta`；重新生成沿用锚定用户消息的选择，已删除条目跳过。显式提供但不属于该会话的文档在普通发送入口报 404。引用仍走既有消息/SSE 契约（[docs/API.md:587](<../API.md#L587>)、[docs/API.md:1515](<../API.md#L1515>)）。
- `memory_search` 保留 `query`/`limit` 与 `ToolOutput::ok().with_display(...)` 形状（[crates/lumen-tools/src/memory_tools.rs:184](<../../crates/lumen-tools/src/memory_tools.rs#L184>)），更新描述及内部检索策略；`session_search` 仍是跨会话词查（[crates/lumen-tools/src/search_tools.rs:31](<../../crates/lumen-tools/src/search_tools.rs#L31>)）。文档检索首先由 UI/回合隐式服务完成，不在本期拓展模型工具写权限。

## 10. 前端设计

- [web/src/components/inspector/MemoryPanel.tsx:70](<../../web/src/components/inspector/MemoryPanel.tsx#L70>) 保留增删改，搜索改称「按含义或关键词检索」，服务端先过滤再排序；站内显示相关度、召回模式、截断提示、到期/已过期状态。项目筛选追加明确引用输入；记忆详情可展开一跳关联、手动删边并比较近似条目的正文/来源后合并。
- 新 `web/src/pages/KnowledgePage.tsx`，接入 [web/src/App.tsx:14](<../../web/src/App.tsx#L14>) 路由和侧栏导航。拖放 `.md/.txt/.pdf/.docx`、选全局或会话；列表显示大小/范围、索引阶段和失败原因、重试/删除，重建进行中仍可搜索。任务活跃时 1 秒轮询可见列表/任务，后台退到 5 秒，终态停止。
- 对话输入旁提供显式选择「本轮参考文档」，发送时显示实际选择，未选不注入；启用远程嵌入时明示原文传给哪个提供商，和聊天发送是两个开关。搜索页单独显示混合/离线/字面模式与命中片段。
- [web/src/components/MessageView.tsx:33](<../../web/src/components/MessageView.tsx#L33>) 对 Markdown AST 的普通文本节点识别 `[K#]`，代码与链接跳过；消息未定稿用普通文本，占位不抢焦点。按可信 `meta.citations` 转为带无障碍标签的角标按钮；点击用文档/块 ID 请求详情，弹出段落与当前位置，PDF 原件用带认证 fetch 的 Blob URL `#page=N` 打开、关闭后释放；浏览器无原生预览时仍展示对应页原片段。
- 引用保留回答生成时的名称作快照，源改名显示当前名称，删除/失效显示「来源已移除」而非跳到另一页。新增 DTO 到 [web/src/lib/types.ts:94](<../../web/src/lib/types.ts#L94>) 附近，`Message.meta` 默认为任意 JSON，使用类型守卫；API 方法收口到 [web/src/lib/api.ts:148](<../../web/src/lib/api.ts#L148>)，保留旧签名兼容。

## 11. 配置项

扩展 [crates/lumen-core/src/models.rs:990](<../../crates/lumen-core/src/models.rs#L990>) 的 `AppSettings`；新字段单独 `#[serde(default)]` 或有名默认函数，兼容已保存的 V1 JSON。设置 API 继续深合并对象。运行时环境覆盖只读、不落盘，UI 标记被环境锁定；env 无效时启动报明确配置错误。以下均是新增 env，不进入现有 `Provider.api_key` 字段。

| Rust 字段 / 线上字段 | 环境覆盖 | 类型与默认 |
| --- | --- | --- |
| `embedding_mode / embeddingMode` | `LUMEN_EMBEDDING_MODE` | `offline`（默认）或 `remote`；后者保留离线兜底 |
| `embedding_provider_id / embeddingProviderId` | `LUMEN_EMBEDDING_PROVIDER_ID` | `Option<String>`，默认 null |
| `embedding_model_id / embeddingModelId` | `LUMEN_EMBEDDING_MODEL_ID` | `Option<String>`，默认 null；Gemini 可带 `models/` 前缀 |
| `embedding_dimensions / embeddingDimensions` | `LUMEN_EMBEDDING_DIMENSIONS` | `u16`，默认 768，限 1–4096（远程，不影响离线） |
| `embedding_remote_sources / embeddingRemoteSources` | `LUMEN_EMBEDDING_REMOTE_SOURCES` | 枚举数组；env 用逗号分隔，默认空；允许 `memory,context,documents` |
| `knowledge_enabled / knowledgeEnabled` | `LUMEN_KNOWLEDGE_ENABLED` | `bool`，默认 true，关闭时不自动注入、不运行文档索引，仍可管理/删除原件 |
| `retrieval_token_budget / retrievalTokenBudget` | `LUMEN_RETRIEVAL_TOKEN_BUDGET` | `u32`，默认 2000，限 0–2000，0 为禁止注入检索证据 |
| `retrieval_rerank / retrievalRerank` | `LUMEN_RETRIEVAL_RERANK` | `bool`，默认 false |

远程模式须选择有效、启用且受支持的提供商，并对目标端点/模型和来源授权；服务端保存不含密钥的授权绑定键，运行时复核，不由任意 PATCH 字符串伪造。配置变更中止旧远程批并重新建立授权才会发数据；若由 env 配置远程来源则视为部署者明确授权，目标变更仍停止索引直至重启采用新 env。已有 `memory_enabled` / `memory_auto_extract` 保留，前者关闭自动注入及记忆后台嵌入，后者只控制抽取。

## 12. 实施拆解

每步单独可编译、可测；未铺完的能力不提前暴露 API 或 UI。未来实现按 [docs/features/README.md:88](<README.md#L88>) 在 `feat/m4-memory-knowledge` 上实施，按小步 Conventional Commits，正文写「为什么」；M4 汇总验证后合入 `main` 并统一打预发布 tag（`v0.2.0-m4`）。设计文档与代码分开提交。

| 步骤 | 交付点与门禁 | 计划提交信息 |
| --- | --- | --- |
| 1 | 顺序迁移、V2/V3 SQL/仓储类型，v0/v1/重放通过，行为不变 | `refactor(store): apply sequential schema migrations` |
| 2 | 离线与两种 HTTP 适配器、空间签名、协议桩；无远程默认流量 | `feat(llm): add offline and remote embedders` |
| 3 | 混合排序、作用域前置、上下文向量补齐、图谱及回写，检索兼容测试通过 | `feat(memory): add scoped retrieval and memory links` |
| 4 | 文档落盘、解析子进程、分块、索引任务和断点恢复，四格式 fixture 通过 | `feat(knowledge): add local document indexing` |
| 5 | CRUD/搜索/任务 API、OpenAPI 和错误映射，同步验证旧 API | `feat(api): expose document and memory link endpoints` |
| 6 | 回合选择、动态提示、Anthropic 缓存断点、消息来源元数据 | `feat(agent): inject budgeted evidence with citations` |
| 7 | Web 文档库、设置、记忆面板和跳转，TS/构建通过 | `feat(web): add knowledge library and citation viewer` |
| 8 | 加真实二进制 smoke、双平台基准及回归 | `test(knowledge): cover retrieval and indexing end to end` |
| 9 | 同步契约、能力表及功能状态（后续实现阶段） | `docs: document knowledge library contracts` |

## 13. 测试计划

- `migrate_v0_and_v1_preserve_records`：新库与含历史数据 V1 到 V3；原消息/记忆不变，`foreign_key_check` 空。`migration_failure_is_atomic`：人为让第三步失败，二版本保留、三版本无部分产物；重跑 DDL 两次无重复，未来版本明确报错。
- `embedding_normalizes_and_isolates_spaces`：BLOB 小端、单位范数误差 ≤ 1e-6，坏维度/NaN/零向量拒收；同维不同空间不比较。`offline_ngrams_are_stable`：固定中文、英文、标点、单字符的桶位与符号，两个平台误差 ≤ 1e-6。
- `retrieval_prefilters_before_limit`：300+ 私有高权重条目不挤掉有效结果；项目、已过期、他会话不存在于候选，预算截断有标志。`hybrid_promotes_synonym_without_lexical_hit`：远程桩提供高相似便能进入结果，精确词检索也可独立命中；同分依 ID 稳定。
- `chunker_keeps_source_coordinates`：标题、物理页切分正确；连续 200 页、空白页、长中文段落、表格、重复段与 CRLF；验证重叠 ≤48 估算 token、块 ≤384、不跨页、游标单调推进。
- `dedup_merge_and_touch_are_transactional`：同内容并发写只有一个主 ID；含数字/否定冲突不自动合；合并保留正确来源及边、禁止循环，命中去重、每日最多一次重要度奖励，不刷新 TTL。
- `rag_changes_only_dynamic_prompt`：查询、证据、时间变化都不改稳定前缀；输出预算正确；Anthropic `cache_control` 仅标在稳定系统块及已有工具断点；伪造 `[K99]` 无引用，转义输入无法闭合数据容器。
- 集成：本地 HTTP 桩核对 OpenAI 索引顺序/Gemini URL 和任务类型/复用密钥头；429、慢响应、错维度、远程授权关闭均按计划降级。转码与超限 fixture 校验子进程有界失败；重启恢复任务，删除与旧批提交竞态不复活数据；会话删除及上下文展开验证级联。
- `scripts/smoke.sh`：无密钥真实二进制上传 TXT、轮询就绪、重复上传同 ID、搜索得到有效段号、读取块、重建 ID/页段不变、删除后搜索为空且旧引用 404；上传带页码 PDF 并核对引用页。断网 smoke 用确定性 Mock 引用固定键，OpenAPI 审计检查每个新增路由。
- 手工验收：Linux、Windows 分别起单二进制，拖入 200 页 PDF、问具体条款、点击跳页、检查实际正文；换模型重建、关闭网络再搜；验证私有会话、TTL、远程数据授权和伪造引用。采 §1/§5 的题集、延迟与缓存快照，记录基线和分组结果。
- 门禁：`cargo test --workspace`、`cargo clippy --workspace --all-targets` 零告警、`scripts/smoke.sh`、Web `tsc --noEmit` + `pnpm build`；实现时同步 [docs/API.md](<../API.md>)、[README.md](<../../README.md>) 和本功能状态。

## 14. 风险与开放问题

1. **远程文本边界（拍板）**：待定：允许显式同意后发送原文 / 整个里程碑默认只允许离线，倾向前者，因为持久化索引和查询需同空间才能得到可验收的同义召回；默认离线、按来源授权、改端点后重确认仍不变。
2. **作用域与自动引用（拍板）**：待定：逐轮选文档 / 会话默认检索全局库，倾向逐轮选择，因为跨任务误引用及发送非预期资料比多一次选择更难修复。
3. **遗忘可恢复性（拍板）**：待定：显式 TTL 到期后物理删除 / 到期隔离并留 30 天回收期，倾向前者，因为「到期就忘」语义明确且引用与向量级联简单；访问衰减只改排序。
4. **大库召回**：时间截取会漏老条目。当前方案保留显式截断提示、可收紧筛选，离线/远程分别测召回；待定：纯 Rust HNSW / 分片量化顺扫，倾向先验证量化，因为作用域过滤和备份语义不变。
5. **PDF 版面**：多栏/表格的阅读顺序随文本层变化；只承诺物理页与已抽文本，扫描件明确报 OCR 未支持，不伪造页码或段落。
6. **成本和长尾延迟**：远程批额、模型限流和切换时的双索引会抬高磁盘峰值；设置中展示任务/错误和存储估算，保持本地先就绪，超配额暂停远程补齐。
7. **缓存可见性与隐私**：常见供应商最低缓存长度不同，稳定不等于必命中；本地删除不会抹除已发送的文本或已生成回答，UI 以失效引用明确区分。记录指标只用耗时、计数、原因枚举，不记录文档/查询原文。
