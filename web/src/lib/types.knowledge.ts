import type { IsoUtc, MemoryItem } from './types';

// Wire contract: docs/API.md, 知识库 API.
export type DocumentStatus = 'pending' | 'parsing' | 'embedding' | 'ready' | 'degraded' | 'failed' | 'deleted';
export type DocumentFormat = 'md' | 'txt' | 'pdf' | 'docx';
export interface KnowledgeDocument {
  id: string;
  sessionId: string | null;
  name: string;
  format: DocumentFormat;
  source: 'upload' | 'workspace_file' | 'pasted_text' | 'web_page';
  sizeBytes: number;
  contentHash: string;
  parserVersion: string;
  status: DocumentStatus;
  totalChunks: number;
  indexedChunks: number;
  errorCode: string | null;
  errorMessage: string | null;
  createdAt: IsoUtc;
  updatedAt: IsoUtc;
}
export type DocumentUpload = ({ file: File; text?: never; title?: never } | { text: string; title: string; file?: never }) & {
  sessionId?: string;
  format?: DocumentFormat;
  sourceUrl?: string;
  keepContent?: boolean;
};
export interface Chunk {
  id: string;
  documentId: string;
  ordinal: number;
  text: string;
  tokenEstimate: number;
  page: number | null;
  headingPath: string[] | null;
  paragraphStart: number;
  paragraphEnd: number;
  createdAt: IsoUtc;
  updatedAt: IsoUtc;
}
export interface DocumentChunks {
  documentId: string;
  documentTitle: string;
  from: number;
  nextFrom: number | null;
  chunks: Chunk[];
}
export interface RetrievedChunk {
  chunk: Chunk;
  score: number;
  method: 'keyword' | 'vector' | 'hybrid';
}
export interface KnowledgeStats {
  documentCount: number;
  chunkCount: number;
  embeddingCount: number;
  queueLength: number;
  embeddingDimensions: Record<string, number>;
  documentStatuses: Record<string, number>;
  jobStatuses: Record<string, number>;
}
export interface KnowledgeJob {
  id: string;
  documentId: string | null;
  kind: 'ingest' | 'reindex';
  status: 'queued' | 'running' | 'done' | 'failed' | 'canceled';
  targetSpace: string;
  attempts: number;
  availableAt: IsoUtc;
  progressDone: number;
  progressTotal: number | null;
  cursor: string | null;
  errorCode: string | null;
  errorMessage: string | null;
  createdAt: IsoUtc;
  updatedAt: IsoUtc;
}
export type MemoryLinkKind = 'related' | 'supports' | 'supersedes' | 'duplicate';
export interface MemoryLinkInput { fromMemoryId: string; toMemoryId: string; kind: MemoryLinkKind }
export interface MemoryLink extends MemoryLinkInput {
  id: string;
  origin: 'manual' | 'auto';
  weight: number;
  createdAt: IsoUtc;
  updatedAt: IsoUtc;
}
export interface MemoryNeighbor { memory: MemoryItem; depth: number; via: MemoryLink }
export interface MemoryVisibility { sessionId?: string; projectRef?: string }
