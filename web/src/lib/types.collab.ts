// 协作与远程页面的 wire DTO：/api/devices、/api/pair、/api/sync、/api/remote。
import type { Json } from './types';

export type DeviceRole = 'self' | 'peer';
export type DeviceScope = 'sync' | 'remote_tools' | 'admin';
export type DeviceAction = 'pair' | 'sync_export' | 'sync_import' | 'tool_call' | 'revoke';
export type DeviceEventDirection = 'in' | 'out';
export type DeviceEventStatus = 'ok' | 'denied' | 'error';

export interface DeviceMeta {
  remoteTools?: string[];
  syncKey?: string;
  [key: string]: unknown;
}

export interface Device {
  id: string;
  name: string;
  platform: string;
  role: DeviceRole;
  secretHash: string;
  scopes: DeviceScope[];
  baseUrl: string;
  lastSeenAt: string | null;
  revokedAt: string | null;
  meta: DeviceMeta;
  createdAt: string;
  updatedAt: string;
}

export interface DeviceList {
  devices: Device[];
  platform: string;
  pendingConflicts: number;
}

export interface DeviceSelf {
  device: Device;
  platform: string;
  serverUrl: string;
}

export interface DeviceInput {
  id?: string;
  name: string;
  platform?: string;
  baseUrl?: string;
  syncKey?: string;
  scopes?: DeviceScope[];
}

export interface DeviceUpdate {
  name?: string;
  scopes?: DeviceScope[];
  baseUrl?: string;
  meta?: DeviceMeta;
}

export interface DeviceEvent {
  id: string;
  deviceId: string;
  direction: DeviceEventDirection;
  action: DeviceAction;
  target: string;
  status: DeviceEventStatus;
  detail?: string;
  durationMs?: number;
  /** 旧字段名，后端当前返回 detail。 */
  message?: string;
  bytes?: number;
  createdAt: string;
}

export interface PairingTicket {
  code: string;
  expiresAt: string;
  ttlSecs: number;
}

export interface PairingPeer {
  id: string;
  name: string;
  platform: string;
  scopes: DeviceScope[];
  baseUrl?: string;
}

export interface PairingGrant {
  deviceId: string;
  scopes: DeviceScope[];
  peer: PairingPeer;
  pairedAt: string;
}

export interface PairingClaim {
  code: string;
  name: string;
  platform: string;
  secretHash: string;
  baseUrl: string;
  syncKey: string;
  scopes: DeviceScope[];
}

export interface SyncInfo {
  schema: number;
  device: { deviceId: string; name: string; platform: string; version: string };
  secretFingerprint: string;
  peers: number;
  pendingConflicts: number;
}

export interface SyncExportResult {
  bundleId: string;
  sessionId: string;
  bytes: number;
  sha256: string;
  path: string;
  createdAt: string;
}

export interface SyncSource {
  deviceId: string;
  name: string;
  platform: string;
  version: string;
}

export interface SyncImportResult {
  sessionId: string;
  created: boolean;
  messages: number;
  skipped: number;
  blocks: number;
  memories: number;
  conflicts: number;
  source: SyncSource;
}

export interface SyncImportInput {
  bundleBase64: string;
  mergeInto?: string;
  titleSuffix?: string;
}

export type SyncBundleDirection = 'export' | 'import';
export type SyncBundleStatus = 'ready' | 'applied' | 'failed';

export interface SyncBundle {
  id: string;
  sessionId: string;
  direction: SyncBundleDirection;
  peerId: string | null;
  bytes: number;
  sha256: string;
  status: SyncBundleStatus;
  message: string;
  createdAt: string;
}

export type ConflictResolution = 'pending' | 'local' | 'remote' | 'merged' | 'dismissed';
export type ConflictEntity = 'message' | 'block' | 'document' | 'session';

export interface SyncConflict {
  id: string;
  sessionId: string;
  entity: ConflictEntity;
  entityId: string;
  local: Json;
  remote: Json;
  resolution: ConflictResolution;
  createdAt: string;
  resolvedAt: string | null;
}

export interface RemoteToolsInfo {
  defaults: string[];
  available: string[];
  note: string;
}

export interface RemoteToolsUpdate {
  device: Device;
  remoteTools: string[];
}

export interface PushResult {
  ok: boolean;
  remote: Json;
}