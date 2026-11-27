import type { ApprovalMode, IsoUtc } from './types';

interface RootRecord { id: string; rootSessionId: string; createdAt: IsoUtc; updatedAt: IsoUtc }
export interface Workflow extends RootRecord { name: string; source: string; revision: number }
export interface Schedule extends RootRecord {
  workflowId: string; cron: string; timezone: string; input: unknown;
  nextAt: IsoUtc; paused: boolean; revision: number;
}
export interface TeamSettings {
  maxParallel: number; defaultMaxRounds: number; defaultBudgetUsd: number;
  requireReport: boolean; allowWriteTools: boolean;
}
export type CreateSchedule = Pick<Schedule, 'rootSessionId' | 'workflowId' | 'cron' | 'timezone' | 'nextAt'> & { input?: unknown };
export interface CreateRun {
  rootSessionId?: string; workflowId: string; input?: unknown; workspaceDir?: string;
  maxRounds?: number; budgetMicrousd?: number; providerId?: string; modelId?: string;
  personaId?: string; allowedTools?: string[]; approvalMode?: 'read_only';
}
export type RunStatus = 'queued' | 'running' | 'completed' | 'blocked' | 'failed' | 'cancelled';
type RunSpec =
  | { kind: 'workflow'; source: string; workflowRevision: number; input: unknown }
  | { kind: 'teammate'; prompt: string; opts: Record<string, unknown> }
  | { kind: 'goal'; objective: string; acceptance: Record<string, unknown>[] };
export interface Run extends RootRecord {
  workflowId: string | null; scheduleId: string | null; scheduledAt: IsoUtc | null;
  kind: RunSpec['kind']; status: RunStatus; workspaceDir: string; spec: RunSpec;
  result: unknown; reasonCode: string | null; round: number; maxRounds: number;
  budgetMicrousd: number; spentMicrousd: number; reservedMicrousd: number;
}
export interface RunEvent { runId: string; seq: number; kind: string; payload: unknown; createdAt: IsoUtc; updatedAt: IsoUtc }
export interface RunDetail {
  run: Run;
  tasks: Record<'total' | 'pending' | 'inProgress' | 'completed' | 'blocked' | 'failed' | 'cancelled', number>;
  budget: Pick<Run, 'budgetMicrousd' | 'spentMicrousd' | 'reservedMicrousd'> & { runId: string; availableMicrousd: number };
  events: RunEvent[];
}
export interface TeamMessage extends Omit<RunEvent, 'kind' | 'payload'> {
  senderId: string | null; recipientId: string | null; clientMessageId: string; text: string; deliveredAt: IsoUtc | null;
}
export type TaskStatus = 'pending' | 'in_progress' | 'completed' | 'blocked' | 'failed' | 'cancelled';
export interface TeamTask extends RootRecord {
  title: string; description: string; owner: string | null; status: TaskStatus;
  writeScopes: string[]; blockedBy: string[]; blockReason: string | null; revision: number;
}
export type TaskAction = { action: 'claim'; owner: string }
  | { action: 'block'; blockReason: string }
  | { action: 'edit'; title?: string; description?: string; blockedBy?: string[]; writeScopes?: string[] }
  | { action: 'release' | 'complete' | 'unblock' | 'fail' | 'cancel' };
export type TaskPatch = { rootSessionId?: string; expectedRevision: number } & TaskAction;
export type TaskDependency = Omit<RootRecord, 'id'> & { taskId: string; blockedBy: string };
export interface ScopeConflict { taskId: string; scope: string; otherTaskId?: string; otherScope?: string }
export interface Teammate extends RootRecord {
  runId: string; parentId: string | null; sessionId: string; name: string; description: string;
  status: 'running' | 'inactive' | 'failed'; providerId: string; modelId: string;
  allowedTools: string[]; approvalMode: ApprovalMode;
}
export type RunFrame =
  | { type: 'runStarted' | 'runFinished'; runEvent: RunEvent }
  | { type: 'sessionUpdated'; session: { id: string; title: string; meta: { runEvent?: RunEvent; event?: { type?: string } } | null } }
  | { type: 'turnFinished'; error: string | null }
  | { type: 'error'; message: string };
