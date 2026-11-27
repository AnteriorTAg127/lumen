use std::{
    io::Read,
    path::{Path, PathBuf},
};

use lumen_core::{
    ids,
    models::knowledge::{Document, DocumentFormat, DocumentSource, NewChunk, NewDocument},
    models::KnowledgeSettings,
    tokens, Error, Result,
};
use lumen_store::knowledge::{parse_document_units, split_chunks};

use super::{digest::sha256, KnowledgeService};

pub enum BytesOrPath {
    Bytes(Vec<u8>),
    /// 调用方须先完成路径授权；文件内容会被复制，不直接在原路径上索引。
    Path(PathBuf),
}

pub struct IngestInput {
    pub session_id: Option<String>,
    pub title: String,
    pub format: DocumentFormat,
    pub bytes_or_path: BytesOrPath,
    /// 仅标记网页来源；服务不访问 URL，现有表也不存储 URL。
    pub source_url: Option<String>,
    pub keep_content: bool,
}

const BYTE_LIMIT: u64 = 64 * 1024 * 1024;

impl KnowledgeService {
    pub async fn ingest(&self, input: IngestInput) -> Result<Document> {
        let settings = self.store.app_settings().await?.knowledge;
        if !settings.enabled {
            return Err(Error::conflict("文档知识库未启用"));
        }
        let title = input.title.trim().to_owned();
        if title.is_empty() || title.chars().count() > 255 {
            return Err(Error::bad_request("文档标题须为 1–255 字"));
        }
        let source = if input.source_url.is_some() {
            DocumentSource::WebPage
        } else if matches!(&input.bytes_or_path, BytesOrPath::Path(_)) {
            DocumentSource::WorkspaceFile
        } else {
            DocumentSource::Upload
        };
        let suffix = if input.keep_content { "keep" } else { "tmp" };
        let key = format!("{}.{}", ids::new_id(), suffix);
        let path = self.originals.join(&key);
        let format = input.format;
        let write_path = path.clone();
        let (size_bytes, content_hash, inline) = tokio::task::spawn_blocking(move || {
            let limit = settings.max_document_bytes.min(BYTE_LIMIT);
            let bytes = match input.bytes_or_path {
                BytesOrPath::Bytes(bytes) => bytes,
                BytesOrPath::Path(source) => read_bounded(&source, limit)?,
            };
            if bytes.is_empty() || bytes.len() as u64 > limit {
                return Err(Error::bad_request("文档为空或字节数超过限制"));
            }
            let inline = matches!(format, DocumentFormat::Txt | DocumentFormat::Md)
                && std::str::from_utf8(&bytes)
                    .is_ok_and(|text| text.chars().take(2000).count() < 2000);
            write_original(&write_path, &bytes)?;
            Ok::<_, Error>((bytes.len() as u64, sha256(&bytes), inline))
        })
        .await
        .map_err(|_| Error::internal("保存文档原件任务异常结束"))??;
        let _dispatch = self.dispatch.lock().await;
        let inserted = self
            .store
            .insert_document_and_enqueue(
                NewDocument {
                    session_id: input.session_id,
                    name: title,
                    format,
                    source,
                    size_bytes,
                    content_hash,
                    parser_version: format!(
                        "lumen-c-v1-{}-{}-{}",
                        format.as_str(),
                        settings.chunk_chars,
                        settings.chunk_overlap
                    ),
                },
                Some(&key),
            )
            .await;
        let (doc, deduplicated) = match inserted {
            Ok(value) => value,
            Err(error) => {
                self.remove_original(path).await;
                return Err(error);
            }
        };
        if deduplicated {
            self.remove_original(path).await;
        }
        // 只认领本次入库任务；绝不抢跑无关队列或处于退避的重试。
        let job = if inline {
            self.claim_ingest(&doc.id).await?
        } else {
            None
        };
        drop(_dispatch);
        if let Some(job) = job {
            self.run_job(job).await?;
            return self.store.get_document(&doc.id).await;
        }
        self.wake.notify_one();
        Ok(doc)
    }

    pub(super) async fn remove_original(&self, path: PathBuf) {
        match tokio::task::spawn_blocking(move || std::fs::remove_file(path)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) if err.kind() == std::io::ErrorKind::NotFound => {}
            _ => tracing::warn!("删除知识库原件失败"),
        }
    }
}

fn write_original(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let parent = path
        .parent()
        .ok_or_else(|| Error::internal("原件存储路径无效"))?;
    std::fs::create_dir_all(parent)?;
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = written {
        let _ = std::fs::remove_file(path);
        return Err(error.into());
    }
    Ok(())
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    if !std::fs::metadata(path)?.is_file() {
        return Err(Error::bad_request("文档路径须指向普通文件"));
    }
    let file = std::fs::File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::bad_request("文档路径须指向普通文件"));
    }
    let mut result = Vec::new();
    file.take(limit + 1).read_to_end(&mut result)?;
    if result.len() as u64 > limit {
        return Err(Error::bad_request("文档字节数超过限制"));
    }
    Ok(result)
}

pub(super) fn parse_and_chunk(
    doc: &Document,
    path: &Path,
    settings: &KnowledgeSettings,
) -> Result<Vec<NewChunk>> {
    let bytes = read_bounded(path, BYTE_LIMIT)?;
    if sha256(&bytes) != doc.content_hash {
        return Err(Error::conflict("文档原件校验失败"));
    }
    let units = parse_document_units(doc.format, &bytes)?;
    // 复用解析器的页与标题边界；按配置先切分超长段，再用 Store 校验 token 上限。
    // 按入库时的分片版本解析，避免重试期间配置变化导致同版本分片漂移。
    let version = doc
        .parser_version
        .strip_prefix("lumen-c-v1-")
        .and_then(|v| v.split_once('-'))
        .and_then(|(_, limits)| limits.split_once('-'))
        .and_then(|(size, overlap)| {
            Some((size.parse::<u32>().ok()?, overlap.parse::<u32>().ok()?))
        });
    let (target, overlap) = version.unwrap_or((settings.chunk_chars, settings.chunk_overlap));
    let target = target.clamp(32, 1300) as usize;
    let overlap = (overlap as usize).min(target / 2);
    let mut out = Vec::new();
    let mut output_bytes = 0;
    for group in units.chunk_by(|a, b| a.page == b.page && a.heading_path == b.heading_path) {
        let mut body = String::new();
        let mut ranges = Vec::new();
        for unit in group {
            let text = unit.text.trim();
            if text.is_empty() {
                continue;
            }
            if !body.is_empty() {
                body.push_str("\n\n");
            }
            let start = body.len();
            body.push_str(text);
            ranges.push((start, body.len(), unit.paragraph));
        }
        let mut start = 0;
        while start < body.len() {
            let mut end = body[start..]
                .char_indices()
                .nth(target)
                .map_or(body.len(), |(n, _)| start + n);
            // 先匹配段落或句界，避免将短段截在半句。
            if end < body.len() {
                if let Some((i, ch)) = body[start..end].char_indices().rev().find(|(i, ch)| {
                    *i >= (end - start) / 2
                        && matches!(ch, '\n' | '。' | '！' | '？' | '.' | '!' | '?')
                }) {
                    end = start + i + ch.len_utf8();
                }
            }
            let piece = body[start..end].trim();
            if !piece.is_empty() {
                let piece_end = end - (body[start..end].len() - body[start..end].trim_end().len());
                let first = ranges.partition_point(|&(_, hi, _)| hi <= start);
                let last = ranges.partition_point(|&(lo, _, _)| lo < piece_end) - 1;
                let unit = lumen_store::knowledge::ChunkUnit {
                    text: piece.to_owned(),
                    page: group[0].page,
                    heading_path: group[0].heading_path.clone(),
                    paragraph: ranges[first].2,
                };
                for mut chunk in split_chunks(&[unit])? {
                    chunk.ordinal = out.len() as u32 + 1;
                    chunk.paragraph_end = ranges[last].2;
                    output_bytes += chunk.text.len()
                        + chunk
                            .heading_path
                            .iter()
                            .flatten()
                            .map(String::len)
                            .sum::<usize>();
                    if out.len() >= 10000 || output_bytes > 16 * 1024 * 1024 {
                        return Err(Error::bad_request("文档分片超过数量或文本上限"));
                    }
                    out.push(chunk);
                }
            }
            if end == body.len() {
                break;
            }
            let next = if overlap == 0 {
                end
            } else {
                body[start..end]
                    .char_indices()
                    .rev()
                    .nth(overlap - 1)
                    .map_or(start, |(n, _)| start + n)
            };
            start = if next > start { next } else { end };
        }
    }
    if out.is_empty() {
        return Err(Error::bad_request("文档没有可提取的正文"));
    }
    debug_assert!(out
        .iter()
        .all(|chunk| tokens::estimate_tokens(&chunk.text) <= 384));
    Ok(out)
}
