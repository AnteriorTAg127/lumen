//! 嵌入客户端（C 线实现）。设计见 `docs/features/memory-knowledge.md`。

use std::sync::OnceLock;
use std::time::Duration;

use futures_util::{stream, StreamExt, TryStreamExt};
use lumen_core::models::knowledge::{local_embed, LOCAL_DIMS};
use lumen_core::models::{Provider, ProviderKind};
use lumen_core::{tokens, Error, Result};
use reqwest::{Client, Url};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};

use crate::util::{apply_headers, default_base_url, ensure_ok, trim_base};

const BATCH_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_BATCH_SIZE: usize = 32;
const MAX_BATCH_TOKENS: u32 = 8_000;
const MAX_DIMENSIONS: usize = 4096;
// 32 × 4096 个 JSON 浮点数，留出文本表示及协议字段的余量。
const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;
const MAX_GEMINI_JSON_BYTES: usize = MAX_JSON_BYTES / MAX_BATCH_SIZE;
const GEMINI_CONCURRENCY: usize = 4;

// 保留按值接收 Provider 的公共契约。
#[allow(clippy::large_enum_variant)]
pub enum EmbedTarget {
    Local,
    Remote { provider: Provider, model: String },
}

/// 默认调用使用对称语义空间；检索调用可显式选择查询/语料任务。
#[derive(Clone, Copy, Default)]
pub enum EmbedPurpose {
    #[default]
    Similarity,
    Query,
    Passage,
}

impl EmbedPurpose {
    fn gemini_task(self) -> &'static str {
        match self {
            Self::Similarity => "SEMANTIC_SIMILARITY",
            Self::Query => "RETRIEVAL_QUERY",
            Self::Passage => "RETRIEVAL_DOCUMENT",
        }
    }
}

/// 结果与输入一一对应。远程返回自然维度；任一输入失败时不返回部分结果。
pub async fn embed(target: EmbedTarget, texts: &[String]) -> Result<Vec<Vec<f32>>> {
    embed_with_options(target, texts, EmbedPurpose::default(), None).await
}

/// `dimensions` 仅用于远程：OpenAI 校验自然维度，Gemini 同时发送输出维度。
/// 输入分片及查询/索引各自的更短截止时间由调用方负责。
pub async fn embed_with_options(
    target: EmbedTarget,
    texts: &[String],
    purpose: EmbedPurpose,
    dimensions: Option<usize>,
) -> Result<Vec<Vec<f32>>> {
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    if texts.len() > MAX_BATCH_SIZE {
        return Err(Error::bad_request("嵌入批次最多 32 条文本"));
    }
    let token_count = texts.iter().try_fold(0u32, |total, text| {
        let total = total.saturating_add(tokens::estimate_tokens(text));
        (total <= MAX_BATCH_TOKENS).then_some(total)
    });
    if token_count.is_none() {
        return Err(Error::bad_request("嵌入批次最多 8000 估算 token"));
    }

    let EmbedTarget::Remote { provider, model } = target else {
        return Ok(texts
            .iter()
            .map(|text| local_embed(text, LOCAL_DIMS))
            .collect());
    };
    if !provider.enabled {
        return Err(Error::config("远程嵌入提供商未启用"));
    }
    if dimensions.is_some_and(|n| !(1..=MAX_DIMENSIONS).contains(&n)) {
        return Err(Error::config("远程嵌入维度应在 1–4096 之间"));
    }
    let model = model.trim();
    if model.is_empty() {
        return Err(Error::config("未指定远程嵌入模型"));
    }
    let model = if provider.kind == ProviderKind::Gemini {
        let model = model.strip_prefix("models/").unwrap_or(model);
        if model.is_empty()
            || !model
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        {
            return Err(Error::config("Gemini 嵌入模型 ID 无效"));
        }
        model
    } else {
        model
    };
    let url = endpoint(&provider, model)?;
    remote_batch(
        &provider,
        url,
        model,
        texts,
        purpose,
        dimensions,
        BATCH_TIMEOUT,
    )
    .await
}

async fn remote_batch(
    provider: &Provider,
    url: Url,
    model: &str,
    texts: &[String],
    purpose: EmbedPurpose,
    dimensions: Option<usize>,
    timeout: Duration,
) -> Result<Vec<Vec<f32>>> {
    tokio::time::timeout(timeout, async {
        let vectors = match provider.kind {
            ProviderKind::OpenAi => openai(provider, url, model, texts).await?,
            ProviderKind::Gemini => {
                gemini(provider, url, model, texts, purpose, dimensions).await?
            }
            _ => unreachable!("endpoint rejects unsupported providers"),
        };
        normalize_batch(vectors, dimensions)
    })
    .await
    .map_err(|_| Error::provider("嵌入批次超时"))?
}

fn endpoint(provider: &Provider, model: &str) -> Result<Url> {
    if !matches!(provider.kind, ProviderKind::OpenAi | ProviderKind::Gemini) {
        return Err(Error::config("此提供商不支持远程嵌入，请选择本地嵌入"));
    }
    let base = if provider.base_url.trim().is_empty() {
        default_base_url(provider.kind).to_owned()
    } else {
        trim_base(&provider.base_url)
    };
    let invalid = || Error::config("远程嵌入端点 URL 无效");
    let mut url = Url::parse(&base).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid());
    }
    url.set_fragment(None);
    let trimmed = url.path().trim_end_matches('/');
    let path: Vec<_> = trimmed
        .strip_prefix('/')
        .unwrap_or(trimmed)
        .split('/')
        .collect();
    let (remove, add_version) = match provider.kind {
        ProviderKind::OpenAi if path.ends_with(&["embeddings"]) => (0, None),
        ProviderKind::OpenAi if path.ends_with(&["chat", "completions"]) => (2, None),
        ProviderKind::OpenAi => (0, trimmed.is_empty().then_some("v1")),
        ProviderKind::Gemini => (
            0,
            (!path.iter().any(|s| is_api_version(s))).then_some("v1beta"),
        ),
        _ => unreachable!("unsupported provider checked above"),
    };
    let has_embeddings = path.ends_with(&["embeddings"]);
    // `trim_base` 处理常见情形；含查询串的 URL 则需在路径上清理尾部斜线。
    if trimmed.len() != url.path().len() && url.path() != "/" {
        let trimmed = trimmed.to_owned();
        url.set_path(&trimmed);
    }
    let mut segments = url.path_segments_mut().map_err(|_| invalid())?;
    segments.pop_if_empty();
    for _ in 0..remove {
        segments.pop();
    }
    if let Some(version) = add_version {
        segments.push(version);
    }
    match provider.kind {
        ProviderKind::OpenAi if !has_embeddings => {
            segments.push("embeddings");
        }
        ProviderKind::Gemini => {
            segments
                .push("models")
                .push(&format!("{model}:embedContent"));
        }
        _ => {}
    }
    drop(segments);
    Ok(url)
}

fn is_api_version(segment: &str) -> bool {
    let Some(number) = segment.strip_prefix('v') else {
        return false;
    };
    let tail = number.trim_start_matches(|c: char| c.is_ascii_digit());
    number.len() > tail.len()
        && (tail.is_empty()
            || ["alpha", "beta"].iter().any(|prefix| {
                tail.strip_prefix(prefix)
                    .is_some_and(|suffix| suffix.bytes().all(|b| b.is_ascii_digit()))
            }))
}

// 聊天使用的共享客户端会跟随重定向；嵌入授权绑定原端点，307/308
// 等重定向不得把正文或自定义凭据转发出去。单独共享一个连接池。
fn embedding_client() -> Result<&'static Client> {
    static CLIENT: OnceLock<std::result::Result<Client, reqwest::Error>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .user_agent(format!("Lumen/{}", env!("CARGO_PKG_VERSION")))
                .connect_timeout(Duration::from_secs(20))
                .pool_idle_timeout(Duration::from_secs(90))
                .tcp_nodelay(true)
                .redirect(reqwest::redirect::Policy::none())
                .build()
        })
        .as_ref()
        .map_err(|_| Error::internal("创建嵌入 HTTP 客户端失败"))
}

async fn post<T: DeserializeOwned>(provider: &Provider, url: Url, body: &Value) -> Result<T> {
    let max_bytes = match provider.kind {
        ProviderKind::Gemini => MAX_GEMINI_JSON_BYTES,
        _ => MAX_JSON_BYTES,
    };
    let mut request = embedding_client()?.post(url).json(body);
    if let Some(key) = provider
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        request = match provider.kind {
            ProviderKind::OpenAi => request.bearer_auth(key),
            ProviderKind::Gemini => request.header("x-goog-api-key", key),
            _ => unreachable!(),
        };
    }
    let mut response = apply_headers(request, provider).send().await.map_err(|e| {
        if e.is_timeout() {
            Error::provider("嵌入请求超时")
        } else {
            Error::provider("嵌入 HTTP 请求失败")
        }
    })?;
    // ensure_ok 在失败时无界地读正文，且其错误可能包含供应商回显的原文或密钥。
    // 错误路径只保留可诊断的状态码，不读取任何失败体。
    let status = response.status();
    if !status.is_success() {
        return Err(Error::provider(format!(
            "嵌入请求返回 HTTP {}",
            status.as_u16()
        )));
    }
    response = ensure_ok(response, "嵌入服务").await?;
    if response
        .content_length()
        .is_some_and(|n| n > max_bytes as u64)
    {
        return Err(Error::provider("嵌入响应超过大小上限"));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| Error::provider("读取嵌入响应失败"))?
    {
        if chunk.len() > max_bytes - bytes.len() {
            return Err(Error::provider("嵌入响应超过大小上限"));
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| Error::provider("嵌入响应 JSON 或向量格式无效"))
}

#[derive(Deserialize)]
struct OpenAiResponse {
    data: Vec<OpenAiItem>,
}

#[derive(Deserialize)]
struct OpenAiItem {
    index: usize,
    embedding: Vec<f32>,
}

async fn openai(
    provider: &Provider,
    url: Url,
    model: &str,
    texts: &[String],
) -> Result<Vec<Vec<f32>>> {
    let response: OpenAiResponse =
        post(provider, url, &json!({"model": model, "input": texts})).await?;
    if response.data.len() != texts.len() {
        return Err(Error::provider("嵌入响应向量数量与输入不一致"));
    }
    let mut ordered = vec![None; texts.len()];
    for item in response.data {
        let slot = ordered
            .get_mut(item.index)
            .ok_or_else(|| Error::provider("嵌入响应 index 越界"))?;
        if slot.is_some() {
            return Err(Error::provider("嵌入响应 index 重复"));
        }
        *slot = Some(item.embedding);
    }
    ordered
        .into_iter()
        .map(|v| v.ok_or_else(|| Error::provider("嵌入响应缺少 index")))
        .collect()
}

#[derive(Deserialize)]
struct GeminiResponse {
    embedding: GeminiEmbedding,
}

#[derive(Deserialize)]
struct GeminiEmbedding {
    values: Vec<f32>,
}

async fn gemini(
    provider: &Provider,
    url: Url,
    model: &str,
    texts: &[String],
    purpose: EmbedPurpose,
    dimensions: Option<usize>,
) -> Result<Vec<Vec<f32>>> {
    let model = format!("models/{model}");
    stream::iter(texts.iter().map(|text| {
        let url = url.clone();
        let model = &model;
        async move {
            let mut body = json!({
                "model": model,
                "content": {"parts": [{"text": text}]},
                "taskType": purpose.gemini_task(),
            });
            if let Some(dimensions) = dimensions {
                body["outputDimensionality"] = json!(dimensions);
            }
            let response: GeminiResponse = post(provider, url, &body).await?;
            Ok(response.embedding.values)
        }
    }))
    .buffered(GEMINI_CONCURRENCY)
    .try_collect()
    .await
}

fn normalize_batch(mut vectors: Vec<Vec<f32>>, dimensions: Option<usize>) -> Result<Vec<Vec<f32>>> {
    let Some(first) = vectors.first() else {
        return Ok(vectors);
    };
    let len = first.len();
    if !(1..=MAX_DIMENSIONS).contains(&len) {
        return Err(Error::provider("嵌入响应维度超出 1–4096"));
    }
    if dimensions.is_some_and(|expected| len != expected) {
        return Err(Error::config("远程响应维度与配置不一致"));
    }
    for vector in &mut vectors {
        if vector.len() != len {
            return Err(Error::provider("嵌入响应批内向量维度不一致"));
        }
        let norm = vector
            .iter()
            .map(|&f| f64::from(f).powi(2))
            .sum::<f64>()
            .sqrt();
        if !norm.is_finite() || norm == 0.0 {
            return Err(Error::provider("嵌入响应向量为零或含非有限值"));
        }
        for f in vector {
            *f = (f64::from(*f) / norm) as f32;
        }
    }
    Ok(vectors)
}

#[cfg(test)]
mod tests {
    use std::future::Future;

    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn provider(kind: ProviderKind, base: &str) -> Provider {
        Provider {
            id: "test".into(),
            name: "test".into(),
            kind,
            base_url: base.into(),
            api_key: Some("stub-api-secret".into()),
            headers: [("X-Proxy-Token".into(), "stub-header-secret".into())].into(),
            enabled: true,
            models: vec![],
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    fn remote(kind: ProviderKind, base: &str, model: &str) -> EmbedTarget {
        EmbedTarget::Remote {
            provider: provider(kind, base),
            model: model.into(),
        }
    }

    async fn stub<F, Fut>(calls: usize, respond: F) -> (String, tokio::task::JoinHandle<()>)
    where
        F: Fn(String, Value) -> Fut + Clone + Send + 'static,
        Fut: Future<Output = String> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let mut handlers = tokio::task::JoinSet::new();
            for _ in 0..calls {
                let (mut socket, _) = listener.accept().await.unwrap();
                let respond = respond.clone();
                handlers.spawn(async move {
                    let mut raw = Vec::new();
                    let mut buf = [0; 1024];
                    let (headers, input) = loop {
                        let n = socket.read(&mut buf).await.unwrap();
                        assert!(n > 0, "incomplete stub request");
                        raw.extend_from_slice(&buf[..n]);
                        if let Some(i) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            let headers =
                                std::str::from_utf8(&raw[..i]).unwrap().to_ascii_lowercase();
                            let len = headers
                                .lines()
                                .find_map(|line| {
                                    line.strip_prefix("content-length:")?
                                        .trim()
                                        .parse::<usize>()
                                        .ok()
                                })
                                .unwrap();
                            if raw.len() >= i + 4 + len {
                                break (
                                    headers,
                                    serde_json::from_slice(&raw[i + 4..i + 4 + len]).unwrap(),
                                );
                            }
                        }
                    };
                    socket
                        .write_all(respond(headers, input).await.as_bytes())
                        .await
                        .unwrap();
                });
            }
            while let Some(result) = handlers.join_next().await {
                result.unwrap();
            }
        });
        (base, task)
    }

    fn http(status: &str, body: &str) -> String {
        format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
    }

    #[test]
    fn normalizes_embedding_endpoints_without_duplicating_versions() {
        for (kind, base, expected) in [
            (
                ProviderKind::OpenAi,
                "",
                "https://api.openai.com/v1/embeddings",
            ),
            (
                ProviderKind::OpenAi,
                "https://host/?x=1#frag",
                "https://host/v1/embeddings?x=1",
            ),
            (
                ProviderKind::OpenAi,
                "https://host/proxy/v2/",
                "https://host/proxy/v2/embeddings",
            ),
            (
                ProviderKind::OpenAi,
                "https://host/proxy/v1/chat/completions/?x=1",
                "https://host/proxy/v1/embeddings?x=1",
            ),
            (
                ProviderKind::OpenAi,
                "https://host/proxy/v1/embeddings",
                "https://host/proxy/v1/embeddings",
            ),
            (
                ProviderKind::Gemini,
                "",
                "https://generativelanguage.googleapis.com/v1beta/models/example:embedContent",
            ),
            (
                ProviderKind::Gemini,
                "https://host/custom/v1alpha2/?x=1",
                "https://host/custom/v1alpha2/models/example:embedContent?x=1",
            ),
            (
                ProviderKind::Gemini,
                "https://host/custom",
                "https://host/custom/v1beta/models/example:embedContent",
            ),
        ] {
            assert_eq!(
                endpoint(&provider(kind, base), "example").unwrap().as_str(),
                expected
            );
        }
    }

    #[tokio::test]
    async fn openai_http_reorders_and_normalizes_native_vectors() {
        let (base, task) = stub(1, |headers, input| async move {
            assert!(headers.starts_with("post /proxy/v1/embeddings?x=1 http/1.1"));
            assert!(headers.contains("authorization: bearer stub-api-secret"));
            assert!(headers.contains("x-proxy-token: stub-header-secret"));
            assert_eq!(input, json!({"model":"embed-model","input":["甲","乙"]}));
            http(
                "200 OK",
                r#"{"data":[{"index":1,"embedding":[0,-2]},{"index":0,"embedding":[3,4]}]}"#,
            )
        })
        .await;
        let target = remote(
            ProviderKind::OpenAi,
            &format!("{base}/proxy/v1/chat/completions?x=1"),
            "embed-model",
        );
        let vectors = embed(target, &["甲".into(), "乙".into()]).await.unwrap();
        assert_eq!(vectors, vec![vec![0.6, 0.8], vec![0.0, -1.0]]);
        task.await.unwrap();
    }

    #[tokio::test]
    async fn openai_http_rejects_entire_malformed_batch() {
        for body in [
            r#"{"data":[{"index":0,"embedding":[1]}]}"#,
            r#"{"data":[{"index":0,"embedding":[1]},{"index":0,"embedding":[2]}]}"#,
            r#"{"data":[{"index":0,"embedding":[1]},{"index":2,"embedding":[2]}]}"#,
            r#"{"data":[{"index":0,"embedding":[1]},{"embedding":[2]}]}"#,
            r#"{"data":[{"index":0,"embedding":[1]},{"index":1,"embedding":[2,3]}]}"#,
            r#"{"data":[{"index":0,"embedding":[1]},{"index":1,"embedding":[0]}]}"#,
            r#"{"data":[{"index":0,"embedding":[1]},{"index":1,"embedding":[1e40]}]}"#,
        ] {
            let (base, task) = stub(1, move |_, _| async move { http("200 OK", body) }).await;
            assert!(embed(
                remote(ProviderKind::OpenAi, &base, "e"),
                &["a".into(), "b".into()]
            )
            .await
            .is_err());
            task.await.unwrap();
        }
    }

    #[tokio::test]
    async fn gemini_http_uses_explicit_task_and_dimension_and_preserves_order() {
        let (base, task) = stub(2, |headers, input| async move {
            assert!(headers.starts_with("post /relay/v1alpha/models/embed-01:embedcontent http/1.1"));
            assert!(headers.contains("x-goog-api-key: stub-api-secret"));
            assert!(headers.contains("x-proxy-token: stub-header-secret"));
            let text = input["content"]["parts"][0]["text"].as_str().unwrap();
            assert_eq!(input, json!({"model":"models/embed-01","content":{"parts":[{"text":text}]},"taskType":"RETRIEVAL_QUERY","outputDimensionality":2}));
            let body = if text == "first" {
                tokio::time::sleep(Duration::from_millis(40)).await;
                r#"{"embedding":{"values":[2,0]}}"#
            } else {
                assert_eq!(text, "second");
                r#"{"embedding":{"values":[0,-3]}}"#
            };
            http("200 OK", body)
        }).await;
        let target = remote(
            ProviderKind::Gemini,
            &format!("{base}/relay/v1alpha"),
            "models/embed-01",
        );
        let vectors = embed_with_options(
            target,
            &["first".into(), "second".into()],
            EmbedPurpose::Query,
            Some(2),
        )
        .await
        .unwrap();
        assert_eq!(vectors, vec![vec![1.0, 0.0], vec![0.0, -1.0]]);
        task.await.unwrap();
    }

    #[tokio::test]
    async fn gemini_http_default_uses_native_dimension_and_batch_failure_is_redacted() {
        let (base, task) = stub(2, |_, input| async move {
            assert_eq!(input["taskType"], "SEMANTIC_SIMILARITY");
            assert!(input.get("outputDimensionality").is_none());
            if input["content"]["parts"][0]["text"] == "private-source" {
                http(
                    "429 Too Many Requests",
                    r#"{"error":{"message":"private-source stub-api-secret stub-header-secret"}}"#,
                )
            } else {
                http("200 OK", r#"{"embedding":{"values":[1,0,0]}}"#)
            }
        })
        .await;
        let err = embed(
            remote(ProviderKind::Gemini, &base, "embed"),
            &["ok".into(), "private-source".into()],
        )
        .await
        .unwrap_err();
        assert_eq!(err.to_string(), "模型提供商错误: 嵌入请求返回 HTTP 429");
        task.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_redirects_and_oversized_http_responses() {
        let (base, task) = stub(1, |_, _| async {
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: /next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()
        }).await;
        let err = embed(remote(ProviderKind::OpenAi, &base, "e"), &["x".into()])
            .await
            .unwrap_err();
        assert!(err.to_string().contains("HTTP 307"));
        task.await.unwrap();

        let (base, task) = stub(1, |_, _| async {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                MAX_JSON_BYTES + 1
            )
        })
        .await;
        let err = embed(remote(ProviderKind::OpenAi, &base, "e"), &["x".into()])
            .await
            .unwrap_err();
        assert!(err.to_string().contains("大小上限"));
        task.await.unwrap();
    }

    #[tokio::test]
    async fn batch_deadline_cancels_slow_http_response() {
        let (base, task) = stub(1, |_, _| async { std::future::pending::<String>().await }).await;
        let provider = provider(ProviderKind::OpenAi, &base);
        let err = remote_batch(
            &provider,
            endpoint(&provider, "e").unwrap(),
            "e",
            &["slow".into()],
            EmbedPurpose::Similarity,
            None,
            Duration::from_millis(50),
        )
        .await
        .unwrap_err();
        assert_eq!(err.to_string(), "模型提供商错误: 嵌入批次超时");
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
    }

    #[tokio::test]
    async fn local_uses_shared_algorithm_and_batch_limits_apply() {
        let input = ["甲".into(), "".into()];
        let vectors = embed(EmbedTarget::Local, &input).await.unwrap();
        assert_eq!(
            vectors,
            input
                .iter()
                .map(|text| local_embed(text, LOCAL_DIMS))
                .collect::<Vec<_>>()
        );
        assert!(embed(EmbedTarget::Local, &[]).await.unwrap().is_empty());
        assert!(embed(EmbedTarget::Local, &vec!["甲".into(); 33])
            .await
            .is_err());
        assert!(embed(EmbedTarget::Local, &["甲".repeat(8_000)])
            .await
            .is_err());
    }
}
