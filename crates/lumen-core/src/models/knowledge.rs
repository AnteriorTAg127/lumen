//! 知识库与语义记忆的领域模型。

use serde::{Deserialize, Serialize};

macro_rules! text_enum {
    ($name:ident { $($variant:ident => $value:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($variant),+ }

        impl $name {
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $value),+ }
            }

            pub fn parse(s: &str) -> Option<Self> {
                match s { $($value => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

text_enum!(DocumentStatus {
    Pending => "pending", Parsing => "parsing", Embedding => "embedding",
    Ready => "ready", Degraded => "degraded", Failed => "failed", Deleted => "deleted",
});
text_enum!(DocumentSource {
    Upload => "upload", WorkspaceFile => "workspace_file", PastedText => "pasted_text", WebPage => "web_page",
});
text_enum!(DocumentFormat { Md => "md", Txt => "txt", Pdf => "pdf", Docx => "docx" });
text_enum!(KnowledgeJobKind { Ingest => "ingest", Reindex => "reindex" });
text_enum!(KnowledgeJobStatus {
    Queued => "queued", Running => "running", Done => "done", Failed => "failed", Canceled => "canceled",
});
text_enum!(MemoryLinkKind {
    Related => "related", Supports => "supports", Supersedes => "supersedes", Duplicate => "duplicate",
});
text_enum!(LinkOrigin { Manual => "manual", Auto => "auto" });
text_enum!(RetrievalScope { Global => "global", Session => "session", Project => "project" });
text_enum!(RetrievalMethod { Keyword => "keyword", Vector => "vector", Hybrid => "hybrid" });

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Document {
    pub id: String,
    /// `None` 表示实例级文档。
    pub session_id: Option<String>,
    pub name: String,
    pub format: DocumentFormat,
    pub source: DocumentSource,
    pub size_bytes: u64,
    pub content_hash: String,
    pub parser_version: String,
    pub status: DocumentStatus,
    pub total_chunks: u32,
    pub indexed_chunks: u32,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewDocument {
    pub session_id: Option<String>,
    pub name: String,
    pub format: DocumentFormat,
    pub source: DocumentSource,
    pub size_bytes: u64,
    pub content_hash: String,
    pub parser_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Chunk {
    pub id: String,
    pub document_id: String,
    pub ordinal: u32,
    pub text: String,
    pub token_estimate: u32,
    pub page: Option<u32>,
    pub heading_path: Option<Vec<String>>,
    pub paragraph_start: u32,
    pub paragraph_end: u32,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewChunk {
    pub ordinal: u32,
    pub text: String,
    pub token_estimate: u32,
    pub page: Option<u32>,
    pub heading_path: Option<Vec<String>>,
    pub paragraph_start: u32,
    pub paragraph_end: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeJob {
    pub id: String,
    pub document_id: Option<String>,
    pub kind: KnowledgeJobKind,
    pub status: KnowledgeJobStatus,
    pub target_space: String,
    pub attempts: u32,
    pub available_at: String,
    pub progress_done: u32,
    pub progress_total: Option<u32>,
    pub cursor: Option<String>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryLink {
    pub id: String,
    pub from_memory_id: String,
    pub to_memory_id: String,
    pub kind: MemoryLinkKind,
    pub origin: LinkOrigin,
    pub weight: f64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct KnowledgeFilter {
    pub session_id: Option<String>,
    pub include_global: bool,
    pub document_id: Option<String>,
    pub status: Option<DocumentStatus>,
    pub source: Option<DocumentSource>,
    pub limit: usize,
    pub offset: usize,
}

impl Default for KnowledgeFilter {
    fn default() -> Self {
        Self {
            session_id: None,
            include_global: true,
            document_id: None,
            status: None,
            source: None,
            limit: 50,
            offset: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct QueryEmbedding {
    pub space_key: String,
    pub vector: Vec<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RetrievalFilter {
    /// `None` 表示全局与显式列出的会话；项目必须显式指定。
    pub scope: Option<RetrievalScope>,
    pub session_ids: Vec<String>,
    pub project_ref: Option<String>,
    /// `None` 表示所有可见文档；显式空列表匹配零个文档。
    pub document_ids: Option<Vec<String>>,
    pub limit: usize,
    pub min_score: f64,
    pub include_keyword: bool,
    pub include_vector: bool,
    /// 服务端已计算的远程查询向量，不从外部 DTO 反序列化。
    #[serde(skip)]
    pub query_embedding: Option<QueryEmbedding>,
}

impl Default for RetrievalFilter {
    fn default() -> Self {
        Self {
            scope: None,
            session_ids: vec![],
            project_ref: None,
            document_ids: None,
            limit: 10,
            min_score: 0.0,
            include_keyword: true,
            include_vector: true,
            query_embedding: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetrievedChunk {
    pub chunk: Chunk,
    pub score: f64,
    pub method: RetrievalMethod,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Citation {
    pub key: String,
    pub document_id: String,
    pub chunk_id: String,
    pub document_name: String,
    pub page: Option<u32>,
    pub paragraph_start: u32,
    pub paragraph_end: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentHit {
    pub citation: Citation,
    pub snippet: String,
    pub score: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentCounts {
    pub total: u64,
    pub total_chunks: u64,
    pub indexed_chunks: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddingStatus {
    pub total_vectors: u64,
    pub total_bytes: u64,
    pub spaces: Vec<EmbeddingSpaceStats>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddingSpaceStats {
    pub space_key: String,
    pub dims: u16,
    pub count: u64,
    pub bytes: u64,
}

pub const LOCAL_SPACE: &str = "local-ngram-768";
pub const LOCAL_DIMS: usize = 768;

/// 确定性离线字形空间；在此共享实现，避免给 llm 增加 store 依赖。
/// 空输入/抵消后的零范数返回零向量，存储层会拒收。
pub fn local_embed(text: &str, dims: usize) -> Vec<f32> {
    let mut bins = vec![0.0_f64; dims];
    if dims == 0 {
        return Vec::new();
    }
    let is_separator = |c: char| {
        c.is_whitespace()
            || c.is_ascii_punctuation()
            || matches!(
                c,
                '，' | '。'
                    | '、'
                    | '；'
                    | '：'
                    | '！'
                    | '？'
                    | '（'
                    | '）'
                    | '【'
                    | '】'
                    | '《'
                    | '》'
                    | '「'
                    | '」'
                    | '『'
                    | '』'
                    | '“'
                    | '”'
                    | '‘'
                    | '’'
                    | '…'
                    | '—'
            )
    };
    let mut add = |gram: &[char], weight: f64| {
        let mut h = 14_695_981_039_346_656_037_u64;
        for c in gram {
            for byte in c.encode_utf8(&mut [0; 4]).bytes() {
                h = (h ^ u64::from(byte)).wrapping_mul(1_099_511_628_211);
            }
        }
        let bucket = ((h & 0x7fff_ffff_ffff_ffff) % dims as u64) as usize;
        bins[bucket] += if h >> 63 == 0 { weight } else { -weight };
    };
    for word in text.split(is_separator).filter(|word| !word.is_empty()) {
        let chars: Vec<_> = word.chars().map(|c| c.to_ascii_lowercase()).collect();
        if chars.len() == 1 {
            add(&chars, 1.0);
        } else {
            for (n, weight) in [(2, 1.0), (3, 2.0)] {
                for gram in chars.windows(n) {
                    add(gram, weight);
                }
            }
        }
    }
    let norm = bins.iter().map(|v| v * v).sum::<f64>().sqrt();
    bins.into_iter()
        .map(|v| if norm > 0.0 { (v / norm) as f32 } else { 0.0 })
        .collect()
}
