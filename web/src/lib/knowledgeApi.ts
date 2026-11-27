import { ApiError, del, get, post } from './api';
import type { Deleted, MemoryItem } from './types';
import type {
  DocumentChunks, DocumentStatus, DocumentUpload, KnowledgeDocument, KnowledgeJob,
  KnowledgeStats, MemoryLink, MemoryLinkInput, MemoryNeighbor, MemoryVisibility, RetrievedChunk,
} from './types.knowledge';

type DocumentListQuery = { sessionId?: string; status?: Exclude<DocumentStatus, 'deleted'>; limit?: number; offset?: number };
type SearchQuery = { q: string; sessionId?: string; topK?: number; documentIds?: string[] };

function query(params: Record<string, string | number | undefined>) {
  const search = new URLSearchParams();
  for (const [name, value] of Object.entries(params)) {
    if (value !== undefined) search.set(name, String(value));
  }
  return search.size ? `?${search}` : '';
}
const documentPath = (id: string) => `/documents/${encodeURIComponent(id)}`;
const memoryPath = (id: string) => `/memory/${encodeURIComponent(id)}`;

async function upload(input: DocumentUpload, signal?: AbortSignal): Promise<KnowledgeDocument> {
  const data = new FormData();
  if (input.file) data.append('file', input.file);
  else {
    data.append('title', input.title);
    data.append('text', input.text);
  }
  const { sessionId, format, sourceUrl, keepContent } = input;
  for (const [name, value] of Object.entries({ sessionId, format, sourceUrl, keepContent })) {
    if (value !== undefined) data.append(name, String(value));
  }
  const headers = new Headers({ Accept: 'application/json' });
  let token: string | undefined;
  try { token = localStorage.getItem('lumen_token')?.trim(); } catch { /* Storage can be unavailable. */ }
  if (token) headers.set('Authorization', `Bearer ${token}`);
  // The browser supplies Content-Type with the multipart boundary.
  const response = await fetch('/api/documents', { method: 'POST', body: data, headers, signal });
  const isJson = response.headers.get('content-type')?.includes('application/json');
  if (response.ok) {
    if (!isJson) throw new Error('API 未返回 JSON');
    return response.json() as Promise<KnowledgeDocument>;
  }
  const raw = (await response.text()).trim();
  const fallback = raw && !raw.startsWith('<') ? raw.slice(0, 1200) : `上传失败（HTTP ${response.status}）`;
  let error: { error?: unknown; code?: unknown; detail?: unknown } | null = null;
  if (isJson) {
    try { error = JSON.parse(raw); } catch { /* Keep the raw response as a fallback. */ }
  }
  throw new ApiError(response.status,
    typeof error?.error === 'string' ? error.error : fallback,
    typeof error?.code === 'string' ? error.code : undefined,
    typeof error?.detail === 'string' || error?.detail === null ? error.detail : undefined,
  );
}

export const knowledgeApi = {
  upload,
  documents: (filters: DocumentListQuery, signal?: AbortSignal) =>
    get<KnowledgeDocument[]>(`/documents${query(filters)}`, signal),
  document: (id: string, sessionId?: string, signal?: AbortSignal) =>
    get<KnowledgeDocument>(`${documentPath(id)}${query({ sessionId })}`, signal),
  deleteDocument: (id: string, sessionId?: string) =>
    del<Deleted>(`${documentPath(id)}${query({ sessionId })}`),
  chunks: (id: string, sessionId: string | undefined, from: number, limit: number, signal?: AbortSignal) =>
    get<DocumentChunks>(`${documentPath(id)}/chunks${query({ sessionId, from, limit })}`, signal),
  search: ({ documentIds, ...filters }: SearchQuery, signal?: AbortSignal) =>
    get<RetrievedChunk[]>(`/knowledge/search${query({ ...filters, documentIds: documentIds?.join(',') })}`, signal),
  stats: (signal?: AbortSignal) => get<KnowledgeStats>('/knowledge/stats', signal),
  embedPending: () => post<{ embedded: number }>('/knowledge/embed-pending', { limit: 200 }),
  cleanup: () => post<KnowledgeJob>('/knowledge/cleanup'),
  memories: (signal?: AbortSignal) => get<MemoryItem[]>('/memory?limit=50', signal),
  links: (id: string, { sessionId, projectRef }: MemoryVisibility, signal?: AbortSignal) =>
    get<MemoryLink[]>(`${memoryPath(id)}/links${query({ sessionId, projectRef })}`, signal),
  neighbors: (id: string, { sessionId, projectRef }: MemoryVisibility, signal?: AbortSignal) =>
    get<MemoryNeighbor[]>(`${memoryPath(id)}/neighbors${query({ sessionId, projectRef, depth: 2 })}`, signal),
  createLink: (input: MemoryLinkInput, { sessionId, projectRef }: MemoryVisibility) =>
    post<MemoryLink>(`/memory/links${query({ sessionId, projectRef })}`, input),
  deleteLink: (id: string, { sessionId, projectRef }: MemoryVisibility) =>
    del<Deleted>(`/memory/links/${encodeURIComponent(id)}${query({ sessionId, projectRef })}`),
};
