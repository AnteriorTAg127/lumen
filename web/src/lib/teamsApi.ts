import { api, ApiError, get, patch, post, TurnInterruptedError } from './api';
import { readSse } from './sse';
import type { Session } from './types';
import type {
  CreateRun, CreateSchedule, Run, RunDetail, RunEvent, RunFrame, RunStatus, Schedule,
  ScopeConflict, TaskDependency, TaskPatch, Teammate, TeamMessage, TeamSettings, TeamTask, Workflow,
} from './types.teams';

const runPath = (id: string) => `/teams/runs/${encodeURIComponent(id)}`;
const taskPath = (id: string) => `/teams/tasks/${encodeURIComponent(id)}`;
const workflowPath = (id: string) => `/workflows/${encodeURIComponent(id)}`;
const query = (root: string) => `?${new URLSearchParams({ root })}`;
const list = async <T>(path: string, signal?: AbortSignal) => (await api.mode()) === 'mock' ? [] : get<T[]>(path, signal);

async function start(id: string, consume: (frame: RunFrame) => void, signal?: AbortSignal) {
  const headers = new Headers({ Accept: 'text/event-stream' });
  let token: string | undefined;
  try { token = localStorage.getItem('lumen_token')?.trim(); } catch { /* Storage may be unavailable. */ }
  if (token) headers.set('Authorization', `Bearer ${token}`);
  // The shared JSON helpers do not expose raw responses; POST SSE has no request body.
  const response = await fetch(`/api${runPath(id)}/start`, { method: 'POST', headers, signal });
  if (!response.ok) {
    const error = await response.json().catch(() => null) as { error?: string; code?: string; detail?: string } | null;
    throw new ApiError(response.status, error?.error ?? `请求失败（HTTP ${response.status}）`, error?.code, error?.detail);
  }
  if (!response.headers.get('content-type')?.startsWith('text/event-stream')) throw new Error('API 未返回 SSE 响应');
  let finished = false;
  let streamError: string | null = null;
  try {
    await readSse(response, data => {
      // readSse yields the JSON payload; `type` is the camelCase equivalent of the SSE event name.
      const frame = JSON.parse(data) as RunFrame;
      if (frame.type === 'error') streamError = frame.message;
      if (frame.type === 'turnFinished') { finished = true; streamError ||= frame.error; return true; }
      consume(frame);
    });
  } catch (cause) {
    if (!signal?.aborted && cause instanceof TypeError) throw new TurnInterruptedError();
    throw cause;
  }
  if (!finished) throw new TurnInterruptedError();
  if (streamError) throw new Error(streamError);
}

export const teamsApi = {
  settings: async (signal?: AbortSignal) => (await api.mode()) === 'mock' ? undefined : (await get<{ teams?: TeamSettings }>('/settings', signal)).teams,
  createRoot: (title: string, workspaceDir: string) => post<Session>('/teams/roots', { title, workspaceDir }),
  workflows: (root: string, signal?: AbortSignal) => list<Workflow>(`/workflows${query(root)}`, signal),
  createWorkflow: (input: Pick<Workflow, 'rootSessionId' | 'name' | 'source'>) => post<Workflow>('/workflows', input),
  updateWorkflow: (id: string, input: Pick<Workflow, 'rootSessionId' | 'name' | 'source'> & { expectedRevision: number }) => patch<Workflow>(workflowPath(id), input),
  schedules: (root: string, signal?: AbortSignal) => list<Schedule>(`/schedules${query(root)}`, signal),
  createSchedule: (input: CreateSchedule) => post<Schedule>('/schedules', input),
  updateSchedule: (schedule: Schedule) => patch<Schedule>('/schedules', schedule),
  runs: (root: string, status?: RunStatus, signal?: AbortSignal) => list<Run>(`/teams/runs${query(root)}${status ? `&status=${status}` : ''}`, signal),
  createRun: (input: CreateRun) => post<Run>('/teams/runs', input),
  detail: (id: string, signal?: AbortSignal) => get<RunDetail>(runPath(id), signal),
  events: (id: string, after: number, signal?: AbortSignal) => get<{ events: RunEvent[]; mailbox: TeamMessage[] }>(`${runPath(id)}/events?after=${after}`, signal),
  start,
  cancel: (id: string) => post<{ ok: true }>(`${runPath(id)}/cancel`),
  tasks: (root: string, signal?: AbortSignal) => list<TeamTask>(`/teams/tasks${query(root)}`, signal),
  createTask: (rootSessionId: string, title: string) => post<TeamTask>('/teams/tasks', { rootSessionId, title }),
  updateTask: (id: string, input: TaskPatch) => patch<TeamTask>(taskPath(id), input),
  dependencies: (root: string, id: string, signal?: AbortSignal) => get<TaskDependency[]>(`${taskPath(id)}/dependencies${query(root)}`, signal),
  addDependency: (rootSessionId: string, id: string, blockedBy: string, expectedRevision: number) => post<TeamTask>(`${taskPath(id)}/dependencies`, { rootSessionId, blockedBy, expectedRevision }),
  conflicts: (root: string, signal?: AbortSignal) => list<ScopeConflict>(`/teams/tasks/conflicts${query(root)}`, signal),
  teammates: (root: string, signal?: AbortSignal) => list<Teammate>(`/teammates${query(root)}`, signal),
};
