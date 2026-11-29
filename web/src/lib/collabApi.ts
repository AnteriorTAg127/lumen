// 协作与远程的 API 封装：本地 /api 走 api.ts 的 Bearer 封装，
// 跨机的 /api/pair/claim 用绝对 URL 直接 fetch（对端不认本地令牌）。
import { ApiError, costRequest, del, get, patch, post } from './api';
import type {
  DeviceEvent, DeviceInput, DeviceList, DeviceScope, DeviceSelf, DeviceUpdate, PairingClaim,
  ConflictPruneResult, PairingGrant, PairingTicket, PushResult, RemoteToolsInfo, RemoteToolsUpdate,
  SyncBundle, SyncConflict, SyncConflictStats, SyncExportResult, SyncImportInput, SyncImportResult,
  SyncInfo,
} from './types.collab';

const segment = encodeURIComponent;

function qs(params: Record<string, string | number | boolean | undefined>) {
  const search = new URLSearchParams();
  for (const [name, value] of Object.entries(params)) {
    if (value !== undefined) search.set(name, String(value));
  }
  return search.size ? `?${search}` : '';
}

function readToken() {
  try { return localStorage.getItem('lumen_token')?.trim(); } catch { return undefined; }
}

async function downloadBundle(id: string): Promise<Blob> {
  const headers = new Headers();
  const token = readToken();
  if (token) headers.set('Authorization', `Bearer ${token}`);
  const response = await fetch(`/api/sync/bundles/${segment(id)}/download`, { headers });
  if (!response.ok) {
    let message = `下载失败（HTTP ${response.status}）`;
    try {
      const parsed = await response.json() as { error?: string };
      if (parsed.error) message = parsed.error;
    } catch { /* 保留默认文案 */ }
    throw new ApiError(response.status, message);
  }
  return response.blob();
}

/// 跨机配对：对方可能在另一个端口/主机，必须用绝对 URL，且不带本地令牌。
async function claim(base: string, payload: PairingClaim): Promise<PairingGrant> {
  const root = base.trim().replace(/\/+$/, '');
  if (!/^https?:\/\//i.test(root)) throw new ApiError(0, '对方地址需要以 http:// 或 https:// 开头');
  let response: Response;
  try {
    response = await fetch(`${root}/api/pair/claim`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
      body: JSON.stringify(payload),
    });
  } catch {
    throw new ApiError(0, `连不上 ${root}：请确认对端服务已启动，且浏览器能直连该地址`);
  }
  const raw = (await response.text()).trim();
  let parsed: unknown = null;
  if (raw) {
    try { parsed = JSON.parse(raw) as unknown; } catch { parsed = null; }
  }
  if (!response.ok) {
    const message = (parsed as { error?: unknown } | null)?.error;
    throw new ApiError(response.status, typeof message === 'string' ? message : `配对失败（HTTP ${response.status}）`);
  }
  if (!parsed || typeof parsed !== 'object') throw new ApiError(response.status, '对端返回的内容无法解析');
  return parsed as PairingGrant;
}

export function saveBlob(blob: Blob, name: string) {
  const url = URL.createObjectURL(blob);
  const link = document.createElement('a');
  link.href = url;
  link.download = name.replace(/[\\/:*?"<>|]/g, '_');
  document.body.append(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1500);
}

const K = [
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

const rotr = (value: number, bits: number) => ((value >>> bits) | (value << (32 - bits))) >>> 0;

/// 自带的 sha256（不依赖 crypto.subtle，局域网 http 访问也能用）。
export function sha256Hex(text: string): string {
  const data = new TextEncoder().encode(text);
  const length = data.length;
  const total = Math.ceil((length + 9) / 64) * 64;
  const block = new Uint8Array(total);
  block.set(data);
  block[length] = 0x80;
  const view = new DataView(block.buffer);
  const bits = length * 8;
  view.setUint32(total - 8, Math.floor(bits / 0x1_0000_0000));
  view.setUint32(total - 4, bits >>> 0);
  const hash = new Uint32Array([0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19]);
  const w = new Uint32Array(64);
  for (let offset = 0; offset < total; offset += 64) {
    for (let i = 0; i < 16; i += 1) w[i] = view.getUint32(offset + i * 4);
    for (let i = 16; i < 64; i += 1) {
      const x = w[i - 15];
      const y = w[i - 2];
      w[i] = (w[i - 16] + (rotr(x, 7) ^ rotr(x, 18) ^ (x >>> 3)) + w[i - 7] + (rotr(y, 17) ^ rotr(y, 19) ^ (y >>> 10))) >>> 0;
    }
    let a = hash[0]!; let b = hash[1]!; let c = hash[2]!; let d = hash[3]!;
    let e = hash[4]!; let f = hash[5]!; let g = hash[6]!; let h = hash[7]!;
    for (let i = 0; i < 64; i += 1) {
      const t1 = (h + (rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25)) + ((e & f) ^ (~e & g)) + K[i]! + w[i]!) >>> 0;
      const t2 = ((rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22)) + ((a & b) ^ (a & c) ^ (b & c))) >>> 0;
      h = g; g = f; f = e; e = (d + t1) >>> 0; d = c; c = b; b = a; a = (t1 + t2) >>> 0;
    }
    hash[0] = hash[0]! + a; hash[1] = hash[1]! + b; hash[2] = hash[2]! + c; hash[3] = hash[3]! + d;
    hash[4] = hash[4]! + e; hash[5] = hash[5]! + f; hash[6] = hash[6]! + g; hash[7] = hash[7]! + h;
  }
  return Array.from(hash, value => value.toString(16).padStart(8, '0')).join('');
}

/// 48 位十六进制共享密钥：配对时协商，用来给同步包签名。
export function newSyncKey(): string {
  const bytes = new Uint8Array(24);
  crypto.getRandomValues(bytes);
  return Array.from(bytes, value => value.toString(16).padStart(2, '0')).join('');
}

export const collabApi = {
  devices(includeRevoked = true, signal?: AbortSignal) {
    return get<DeviceList>(`/devices${qs({ includeRevoked: includeRevoked || undefined })}`, signal);
  },
  self(signal?: AbortSignal) {
    return get<DeviceSelf>('/devices/self', signal);
  },
  createDevice(input: DeviceInput) {
    return post<{ device: DeviceList['devices'][number] }>('/devices', input);
  },
  updateDevice(id: string, input: DeviceUpdate) {
    return patch<{ device: DeviceList['devices'][number] }>(`/devices/${segment(id)}`, input);
  },
  deleteDevice(id: string) {
    return del<{ ok: boolean; id: string }>(`/devices/${segment(id)}`);
  },
  revokeDevice(id: string) {
    return post<{ device: DeviceList['devices'][number] }>(`/devices/${segment(id)}/revoke`);
  },
  events(deviceId?: string, limit = 20, signal?: AbortSignal) {
    return get<DeviceEvent[]>(`/device-events${qs({ deviceId, limit })}`, signal);
  },
  pairingCode(ttlSecs = 600) {
    return post<PairingTicket>('/pair/codes', { ttlSecs });
  },
  syncInfo(signal?: AbortSignal) {
    return get<SyncInfo>('/sync/info', signal);
  },
  exportBundle(sessionId: string, peerId?: string) {
    return post<SyncExportResult>('/sync/export', { sessionId, peerId });
  },
  importBundle(input: SyncImportInput) {
    return post<SyncImportResult>('/sync/import', input);
  },
  bundles(sessionId?: string, limit = 10, signal?: AbortSignal) {
    return get<SyncBundle[]>(`/sync/bundles${qs({ sessionId, limit })}`, signal);
  },
  downloadBundle,
  push(bundleId: string, deviceId: string) {
    return post<PushResult>('/sync/push', { bundleId, deviceId });
  },
  conflicts(sessionId?: string, pendingOnly = true, signal?: AbortSignal) {
    return get<SyncConflict[]>(`/sync/conflicts${qs({ sessionId, pendingOnly })}`, signal);
  },
  conflictStats(signal?: AbortSignal) {
    return get<SyncConflictStats>('/sync/conflicts/stats', signal);
  },
  pruneConflicts(olderThanDays = 30, dryRun = false) {
    return post<ConflictPruneResult>('/sync/conflicts/prune', { olderThanDays, dryRun });
  },
  async resolveConflict(id: string, resolution: 'local' | 'remote' | 'dismissed') {
    try {
      return await post<SyncConflict>(`/sync/conflicts/${segment(id)}/resolve`, { resolution });
    } catch (cause) {
      // 当前后端只接受 local / remote / merged；「忽略」退化为保留两边（merged）。
      if (resolution === 'dismissed' && cause instanceof ApiError && cause.status === 400) {
        return await post<SyncConflict>(`/sync/conflicts/${segment(id)}/resolve`, { resolution: 'merged' });
      }
      throw cause;
    }
  },
  remoteTools(signal?: AbortSignal) {
    return get<RemoteToolsInfo>('/remote/tools', signal);
  },
  setRemoteTools(id: string, tools: string[]) {
    // api.ts 没有单独的 put 导出，这里复用它的通用请求器。
    return costRequest<RemoteToolsUpdate>('PUT', `/devices/${segment(id)}/remote-tools`, { tools });
  },
  claim,
  scopes: ['sync', 'remote_tools'] as DeviceScope[],
};
