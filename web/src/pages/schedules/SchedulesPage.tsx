/**
 * 定时任务页：一张列表 + 一条新建表单，没有弹窗。
 *
 * 这一页刻意只做「排期」这一件事。`POST /api/session-schedules/{id}/run` 在后端
 * 只把 `nextRunAt` 拉到当下，真正的执行交给服务端 tick——所以按钮叫「立即执行」
 * （上一轮失败的行叫「重试」，接口同一个），但成功后的文案是「已排入下一轮 · 15 秒内」：
 * 说成「已执行」会让用户盯着 `runs` 不动，以为坏了。重试**不擦** `lastError`：
 * 错误是上一轮执行的结论，只有服务端下一次真正跑完才能改写它。
 *
 * 0.102.0：`pausedReason` 非空表示这一行是被**调度器**按停的（连续 5 轮没产出），
 * 和人按的「停用」是两件事，所以状态文案分开写（「已自动暂停」vs「禁用」）、行下补一条
 * 原因块、操作列把「启用」换成「恢复运行」（走 `POST …/resume`，把原因一起清掉）。
 * 原因块与红字可以同时存在：止损说的是「一直没产出」，红字说的是「最近那次出错」。
 *
 * 0.103.0：「恢复运行」只把人送回队里，没解释也没改提示词——同一条任务往往下一轮又停在同一处。
 * 所以暂停行多一个「看看怎么办」：一个只读的救急浮层（`GET …/{id}/rescue`），说清停因分布、
 * 最近 5 轮，并给一份**可编辑**的提示词草稿。「用这份提示词恢复」是两次既有调用拼起来的
 * （`PATCH …/{id}` 改提示词 + `POST …/{id}/resume` 恢复），不是新端点：第一步失败就停，
 * 第二步失败则保住第一步的结果并**留住草稿**——丢掉草稿等于让人重写一遍。
 *
 * 0.105.0：「恢复过几次、每次结果如何」单独成一条行内时间线（`GET …/{id}/attempts`）。
 * 圆点由旧到新、最多 8 个，`title` 写清「跟恢复前几轮比」；趋势说在变差时右侧给
 * 「回退上一版提示词」——`rescue.previousPrompts[0]` 是上一版，确认后仍然是两次既有调用
 * （`PATCH` 写回旧提示词 + `POST …/resume` 恢复），任一步失败就停在原地并说清卡在哪一步。
 *
 * 0.106.0：时间线下面再挂一张**版本表**（`versions` 字段）。圆点答「哪几次变好了」，
 * 版本表答「当时用的是第几版、哪一版真的赢过」：一行一版，`v1` 起（`index` 是后端口径）、
 * 中间预览、右侧战绩，变好过的行标绿、最新一次恢复用的那版左侧一条竖条。
 * 变好过且不是当前版的行尾给「回到这一版」——它复用 0.105.0 那个回退浮层，但旧提示词取
 * **这一版的 `prompt`**，不再走 `rescue().previousPrompts[0]`：用户点的就是「第几版」，
 * 回退成「上一版」是另一件事。只有一版的任务整块不渲染（`versionRows` 为空）。
 */
import { CalendarClock, ChevronRight, CircleAlert, CirclePause, Diff, History, LifeBuoy, Play, Plus, Power, RefreshCw, RotateCcw, Trash2, X } from 'lucide-react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { api } from '../../lib/api';
import type { InsightTarget, NewSessionSchedule, PromptVersion, RecoveryAttempt, RecoveryAttemptsPage, ScheduleInsights, ScheduleRescue, ScheduleRun, ScheduleRunOutcome, ScheduleRunVerdict, ScheduleStopReason, Session, SessionSchedule, StopReasonBucket } from '../../lib/types';
import './schedules.css';

/**
 * 间隔候选：从「一分钟」到「一天」，覆盖「看一眼」到一个工作节律。
 * 后端收 60–2592000 秒，这里不放开手填，是因为常用值就这几个——
 * 真要 47 分钟，`lumen schedule add` 比一个数字框更好用。
 */
const EVERY_CHOICES = [60, 300, 600, 1800, 3600, 21600, 86400] as const;
const DEFAULT_EVERY = 600;

/** 列表空态就一句话：告诉人「这里现在是空的，以及空着的时候该做什么」。 */
const EMPTY_NOTE = '还没有定时任务。新建一条，让 Lumen 按节奏自己干活。';

const pad = (value: number) => String(value).padStart(2, '0');

/**
 * 时间显示口径（本页专用）：今天只给 `HH:mm`，跨天补上 `MM-DD`。
 *
 * 不复用插件设置页那个 `formatTime`（它打印完整本地时间戳，一行能占掉半个表格），
 * 也不复用 `format.time`（它不区分今天）：列表里最常看的就是「今天几点」，
 * 每条都带日期反而看不到重点。
 */
function formatTime(value: string) {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return '—';
  const now = new Date();
  const sameDay = date.getFullYear() === now.getFullYear()
    && date.getMonth() === now.getMonth()
    && date.getDate() === now.getDate();
  const clock = `${pad(date.getHours())}:${pad(date.getMinutes())}`;
  return sameDay ? clock : `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${clock}`;
}

/** 「每 N 分钟 / 小时 / 天」：只说人话，不显示秒数。 */
function everyLabel(secs: number) {
  if (secs % 86400 === 0) return secs === 86400 ? '每天' : `每 ${secs / 86400} 天`;
  if (secs % 3600 === 0) return secs === 3600 ? '每小时' : `每 ${secs / 3600} 小时`;
  if (secs % 60 === 0) return secs === 60 ? '每分钟' : `每 ${secs / 60} 分钟`;
  return `每 ${secs} 秒`;
}

/** 排序与后端一致：`next_run_at ASC, id ASC`——马上要跑的在前。 */
const sortSchedules = (items: SessionSchedule[]) =>
  [...items].sort((left, right) => left.nextRunAt.localeCompare(right.nextRunAt) || left.id.localeCompare(right.id));

function errorText(cause: unknown) {
  return cause instanceof Error ? cause.message : String(cause);
}

/** 排期中的行在本地亮 8 秒：「已排入下一轮」是这一页最需要说清的一句话。 */
const PENDING_MS = 8000;

/** 运行历史一屏 10 条：再多也没人看，只会把一行撑成一页。 */
const RUNS_LIMIT = 10;

/** 恢复结论一页 10 条：`trend` 的计数是全量，这里只截圆点要画的那几条。 */
const ATTEMPTS_LIMIT = 10;
/**
 * 一版差异最多画多少行（0.107.0）。和后端同一个口径：超了就在尾行说
 * 「只显示前 40 行变化」——一版重写整段提示词时行数可能上百，全画会把列表撑成文档。
 */
const DIFF_LINE_LIMIT = 40;

/**
 * 「提高一档」的幅度与封顶（0.109.0）。
 *
 * 一档 4 步：8 → 12 是人能判断的一小步，一次翻倍会把「还撞不撞」这件事一次改过头。
 * 32 是这张卡的天花板——再往上撞的多半不是步数，而是提示词没给收敛条件，
 * 那时候该做的是拆任务，不是继续给预算（按钮到顶就变说法，不给「再加一档」）。
 * 这两个数与后端收的范围（1–32）同一口径，别单独放大。
 */
const STEP_RAISE_BY = 4;
const STEP_LIMIT_MAX = 32;

/** 目标行的高亮时长：够人看一眼「哦是这一行」，又不至于让页面一直闪。 */
const ROW_FLASH_MS = 1500;

/** 行内时间线最多 8 个圆点：再多就把「最近几次在怎么变」压成一条噪音。 */
const ATTEMPT_DOTS_MAX = 8;

/** 结局的界面文案。三种结局各自有话说：成功 / 空产出（跑完了但没东西）/ 失败。 */
const RUN_LABEL: Record<ScheduleRunOutcome, string> = { ok: '成功', empty: '空产出', failed: '失败' };

/**
 * 停因的界面文案。映射只在这里写一份，JSX 只查表——以后再补一种停因，
 * 改的是类型和这张表，不是散落在行里的三元表达式。
 *
 * 文案都带「做了什么」而不是「状态名」：`tools` 说「只调了工具」比说「tools」有用。
 */
const STOP_REASON_TEXT: Record<ScheduleStopReason, string> = {
  text: '正常回答',
  tools: '只调了工具',
  max_steps: '撞到步数上限',
  empty: '没产出',
  canceled: '被取消',
  error: '出错',
};

/** `max_steps` 是唯一「不是失败、但需要人去改配置」的停因：行上给一句话指向两个出口。 */
const MAX_STEPS_HINT = '步数用完前没给出回答：把 max_turn_steps 调高，或让提示词更明确地要求先总结';

/**
 * 「恢复之后这一轮变好了没有」的界面文案。
 *
 * 说的是**跟恢复前比**，不是这一轮本身好不好——所以措辞里带「了」/「一样」这种比较语感，
 * 不要写成「成功」「失败」：那是旁边那个结局 chip 的活，两个维度混成一个就会自相矛盾
 *（`empty` 那轮也可能 `better`：恢复前更糟）。
 */
const VERDICT_LABEL: Record<ScheduleRunVerdict, string> = {
  better: '变好了',
  same: '还是一样',
  worse: '更差了',
};

/**
 * 跨任务透视的三档时间窗（0.108.0）。**只活在组件状态里**：切档不写 URL、不落 localStorage——
 * 它不是「页面在哪」，而是「这次我想看多长」；刷新回 30 天是对的，带参数分享反而会串味。
 */
const INSIGHTS_DAYS = [7, 30, 90] as const;
const INSIGHTS_DEFAULT_DAYS = 30;

/**
 * 一个桶的结果小字：「正常 N · 没产出 N」常驻，「失败 / 恢复后 更好 / 一样 / 更差」四项为 0 就不写。
 *
 * 为什么不一律写全：0 是默认态，五个 0 会把真正有信号的数字（更差 3）淹掉——
 * 这张卡是给人扫的，不是给机器对齐的。
 */
function insightMixText(bucket: StopReasonBucket) {
  const parts = [`正常 ${bucket.ok}`, `没产出 ${bucket.empty}`];
  if (bucket.failed > 0) parts.push(`失败 ${bucket.failed}`);
  const verdicts = [
    bucket.better > 0 ? `更好 ${bucket.better}` : '',
    bucket.same > 0 ? `一样 ${bucket.same}` : '',
    bucket.worse > 0 ? `更差 ${bucket.worse}` : '',
  ].filter(Boolean);
  if (verdicts.length > 0) parts.push(`恢复后 ${verdicts.join(' / ')}`);
  return parts.join(' · ');
}

/**
 * 「该动手」名单一行的小字：「N 轮 · 失败 X · 没产出 Y」，**为 0 的段不写**。
 *
 * 省掉 0 是为了让人一眼扫到真数字：名单上多半是「2 轮 · 没产出 2」这种形状，
 * 后面跟一句「失败 0」只会把真正要看的数字埋掉。`N 轮` 永远写——它既是排序依据，
 * 也是这条任务凭什么进名单的理由。
 */
function targetMixText(target: InsightTarget) {
  const parts = [`${target.runs} 轮`];
  if (target.failed > 0) parts.push(`失败 ${target.failed}`);
  if (target.empty > 0) parts.push(`没产出 ${target.empty}`);
  return parts.join(' · ');
}

/**
 * 时间线的取点口径：**由旧到新**排好，只留最近 8 个，更早的那些交给末尾一个「…」。
 *
 * 排序在客户端做，是因为 `attempts.items` 与 `runs` 同一口径（`ranAt` 倒序，最新在前）：
 * 后端给事实的顺序，界面负责「从左到右由旧到新」这个读法。
 */
function attemptDots(items: RecoveryAttempt[]) {
  const ordered = [...items].sort((left, right) => left.ranAt.localeCompare(right.ranAt));
  return { shown: ordered.slice(-ATTEMPT_DOTS_MAX), hidden: Math.max(ordered.length - ATTEMPT_DOTS_MAX, 0) };
}

/**
 * 一版提示词在界面上的称呼：0 起是后端口径，用户看到的是 **v1**。
 *
 * 抽成函数只为一件事：`v1` 和「第 1 版」出现在两个地方（版本行的标签、圆点的 `title`），
 * 差一位的话「圆点上写的第 3 版」和「版本行里的 v3」就指向两版了。
 */
const versionLabel = (index: number) => `v${index + 1}`;
const versionOrdinal = (index: number) => `第 ${index + 1} 版`;

/**
 * 一个圆点的 `title`：「12-05 09:12 · 更好了 · 和恢复前 5 轮比（0 轮正常）」。
 *
 * 与运行历史里那个 verdict chip 的 `title` 措辞**有意不同**：那边是「恢复后这一轮」的
 * 一段话，这里是同一件事压成一行（时间 → 结论 → 依据），鼠标扫过也就看完了。
 * `baselineRuns === 0` 时说「没有可比的基线」，不写「和恢复前 0 轮比」。
 *
 * 0.106.0 起末尾补一句「第 N 版提示词」（只有服务端知道的那几轮才补）：
 * 时间线要能回答「这一颗圆点当时用的是哪一版」，而这正是版本块存在的理由。
 * `promptIndex` 缺省 / `null` ⇒ 一个字都不加，绝不猜。
 */
function attemptTitle(attempt: RecoveryAttempt) {
  const compare = attempt.baselineRuns > 0
    ? `和恢复前 ${attempt.baselineRuns} 轮比${attempt.baselineOk >= 0 ? `（${attempt.baselineOk} 轮正常）` : ''}`
    : '没有可比的基线';
  const index = typeof attempt.promptIndex === 'number' ? attempt.promptIndex : null;
  const version = index === null ? '' : ` · ${versionOrdinal(index)}提示词`;
  return `${formatRunTime(attempt.ranAt)} · ${VERDICT_LABEL[attempt.verdict]} · ${compare}${version}`;
}

/**
 * 恢复后第一次运行的对比结论；其余行一律 `null`（不渲染任何东西）。
 *
 * 三条「不显示」的口径都在这里收口，别散到 JSX 里：
 * - `verdict` 缺省 / `null` / 表里没有的取值 ⇒ `null`：没量过就别装作量过；
 * - `baselineRuns` 缺省 / `null` / `0` ⇒ `title` 里不写「和恢复前的 N 轮比」那半句
 *   （写「和恢复前的 0 轮比」比不写还糟）；
 * - `baselineOk` 缺省 / `null` ⇒ 只留轮数，不编「其中 M 轮正常」。
 */
function verdictOf(runRow: ScheduleRun): { tone: ScheduleRunVerdict; text: string; title: string } | null {
  const tone = runRow.verdict ?? null;
  if (!tone) return null;
  const text = VERDICT_LABEL[tone];
  // 服务端以后加了新档位而前端还没跟上的那种情况：宁可不说，也不把枚举值当人话显示。
  if (!text) return null;
  const runs = typeof runRow.baselineRuns === 'number' && runRow.baselineRuns > 0 ? runRow.baselineRuns : null;
  const ok = typeof runRow.baselineOk === 'number' && runRow.baselineOk >= 0 ? runRow.baselineOk : null;
  const compare = runs === null
    ? ''
    : ok === null ? `和恢复前的 ${runs} 轮比` : `和恢复前的 ${runs} 轮比：其中 ${ok} 轮正常`;
  return {
    tone,
    text,
    title: compare ? `${compare}。恢复后这一轮：${text}` : `恢复后的第一次运行：${text}`,
  };
}

/**
 * 运行历史的时间恒为 `MM-DD HH:mm`，不像「下次」那样今天省略日期：
 * 历史是往回翻的，几天前的记录和十分钟前的并排，「今天」这个词反而会骗人。
 */
function formatRunTime(value: string) {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return '—';
  return `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

/**
 * 一行的运行历史本地态。
 *
 * `count` 与 `items` 分开放，是因为它们的寿命不一样：收起时 `items` 要扔掉（不留隐藏数据），
 * 而 `count` 是按钮上那个数字，留着才不用为了显示「运行历史 6」再拉一次。
 * `count` 是**总数**、`items` 只是这一页，两者不等时列表尾巴要自己说差多少。
 */
type RunsState = { count?: number; items?: ScheduleRun[]; loading?: boolean; error?: string };

/**
 * 一行的恢复结论。**没有 `error` 字段**：拉不到就当作「这条任务没有恢复记录」，
 * 整块时间线不出现——它是行上的补充说明，不值得为它挂一条红字把列表弄乱。
 * 真有服务端问题，旁边的运行历史与救急浮层会把错误说出来。
 */
type AttemptsState = { page?: RecoveryAttemptsPage };

/**
 * 「回退上一版」浮层的本地态。只在拿到 `previousPrompts[0]` 之后才存在，
 * 所以没有 `loading`：取不到就走 toast（`没有更早的提示词可回退`），不弹一个空对话框。
 * `prompt` 是**旧提示词的全文**，`pre` 里原样显示（最多 240px 高可滚）。
 *
 * 0.106.0 起同一个浮层还服务版本块里那颗「回到这一版」：`label` 是浮层标题与 toast 里的
 * 那半句（默认「上一版提示词」，指定版本时是「第 1 版提示词」）。`prompt` 从版本行直接拿，
 * 不再走 `previousPrompts[0]`——那个永远是「上一版」，回退到第 1 版时会拿错。
 */
type RollbackState = {
  id: string;
  name: string;
  prompt: string;
  label?: string;
  busy?: boolean;
  error?: string;
};

/**
 * 筛选档位。`failing` 的口径与后端体检一致：`lastError` 非空**且** `enabled`——
 * 已停用的任务用户已经关了它，不该继续出现在「一直在失败」里吓人。
 */
type ScheduleFilter = 'all' | 'failing';

const isFailing = (item: SessionSchedule) => !!item.lastError && item.enabled;

/**
 * 救急浮层里「最近几轮」的上限：与后端一致（最多 5 条）。
 * 再多就不是救急而是排查报告，人只想知道「刚才那几轮死在哪」。
 */
const RESCUE_RUNS_LIMIT = 5;

/** 草稿末尾那句「收敛条件」的前缀：判断「已经写过」和后端 `alreadyHasClause` 同一条口径。 */
const RESCUE_CLAUSE_PREFIX = '收敛条件：';

/**
 * 救急浮层的本地态。一次只开一条，所以不用按 id 存（与 `runHistory` 那种「每行一份」不同）。
 *
 * `draft` 与 `data.draftPrompt` 分开：`data` 是服务端给的快照（重试时整个换掉），
 * `draft` 是人的编辑中态——恢复失败时草稿必须原地留着，所以它不能跟着快照走。
 */
type RescueState = {
  id: string;
  name: string;
  loading: boolean;
  loadError?: string;
  data?: ScheduleRescue;
  draft: string;
  busy?: boolean;
  actionError?: string;
};

/**
 * 「提高一档」浮层（0.109.0）的本地态。
 *
 * `next` 在**点开的那一刻**就定下来（`min(当前 + 4, 32)`）：浮层里的「现在 8 步 → 12 步」
 * 与确认按钮写的是同一个数，不在这里再算一次——两处各算一遍，迟早有一处改动漏掉。
 * `busy` / `error` 都留在这个快照里：写失败时浮层必须原地留着并显示原因，
 * 静默关掉等于让人以为改成功了。
 */
type RaiseState = { next: number; busy?: boolean; error?: string };

/** 从地址栏读初始档位：刷新后筛选不能丢，`?demo=1` 这类既有参数也不该被覆盖。 */
const filterFromLocation = (): ScheduleFilter => {
  if (typeof window === 'undefined') return 'all';
  return new URLSearchParams(window.location.search).get('filter') === 'failing' ? 'failing' : 'all';
};

export function SchedulesPage({ onNotice }: { onNotice?: (text: string) => void }) {
  const [sessions, setSessions] = useState<Session[]>([]);
  const [items, setItems] = useState<SessionSchedule[]>([]);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState('');
  const [reloadKey, setReloadKey] = useState(0);
  const [pending, setPending] = useState<Record<string, true>>({});
  /** 刚点过「重试」的行：亮 8 秒 + `data-schedule-retried="1"`，等下一次拉列表时清掉。 */
  const [retried, setRetried] = useState<Record<string, true>>({});
  const [filter, setFilter] = useState<ScheduleFilter>(filterFromLocation);
  const [busy, setBusy] = useState<Record<string, true>>({});
  /** 每行的「恢复运行」失败原因：失败时行保持原样（仍显示已自动暂停），错误留在行下。 */
  const [resumeError, setResumeError] = useState<Record<string, string>>({});
  /** 救急浮层：`null` 就是关着（浮层关掉后连快照一起丢，不留隐藏数据）。 */
  const [rescue, setRescue] = useState<RescueState | null>(null);
  /** 打开浮层的那个按钮：关掉时焦点要还给它（Esc / 「取消」之后不该掉回页面顶部）。 */
  const rescueTrigger = useRef<HTMLElement | null>(null);
  const rescueDialog = useRef<HTMLDivElement | null>(null);
  const [creating, setCreating] = useState(false);
  const [formError, setFormError] = useState('');
  const [sessionId, setSessionId] = useState('');
  const [name, setName] = useState('');
  const [prompt, setPrompt] = useState('');
  const [everySecs, setEverySecs] = useState<number>(DEFAULT_EVERY);
  const [startDisabled, setStartDisabled] = useState(false);
  /** 结果块展开态：纯本页状态，收起时整块不留占位（没有结果就什么都不渲染）。 */
  const [openResults, setOpenResults] = useState<Record<string, true>>({});
  /** 运行历史的展开态与数据（收起时数据跟着卸载，见 `toggleRuns`）。 */
  const [openRuns, setOpenRuns] = useState<Record<string, true>>({});
  const [runHistory, setRunHistory] = useState<Record<string, RunsState>>({});
  /** 每行的恢复结论（时间线）：随列表一起拉，按 id 存，拉不到就是没有。 */
  const [attempts, setAttempts] = useState<Record<string, AttemptsState>>({});
  /** 「回退上一版提示词」浮层：`null` 就是关着（关掉后连旧提示词一起丢）。 */
  const [rollback, setRollback] = useState<RollbackState | null>(null);
  /**
   * 版本差异的展开态（0.107.0）：**按版本号**记（`Set<number>`），另外钉住它属于哪条任务。
   *
   * 钉主人不是为了稳妥，是因为「第 2 版」只是某一行的下标：换了任务之后同号的第 2 版
   * 根本不是同一段文字，不钉主人，下一条任务就会莫名其妙地展开着一段它没点过的差异。
   * `schedule === ''` 表示当前没有任何展开的差异块。
   */
  const [openDiffs, setOpenDiffs] = useState<{ schedule: string; versions: Set<number> }>({ schedule: '', versions: new Set() });
  const rollbackDialog = useRef<HTMLDivElement | null>(null);
  const timers = useRef<number[]>([]);
  /**
   * 跨任务透视（0.108.0）：窗口天数 + 那份汇总。
   *
   * 三档只活在本地，切档重新请求（不缓存旧数字：结论过期比没有更糟）；
   * `insightsState` 与列表的错误分开——这张卡读不到只是少一段结论，
   * 不该把整页打成红字（列表读不到才是致命的，见下面的主 effect）。
   */
  const [insightsDays, setInsightsDays] = useState<number>(INSIGHTS_DEFAULT_DAYS);
  const [insights, setInsights] = useState<ScheduleInsights | null>(null);
  const [insightsState, setInsightsState] = useState<{ loading: boolean; error: string }>({ loading: true, error: '' });
  /**
   * 全局步数上限（0.109.0）：`null` 是**没读到**，不是 0。
   *
   * 读不到（还在路上 / 请求失败）时那张卡的按钮整块不画，只留任务名单——「现在 0 步 → 4 步」
   * 比没有按钮更糟：它把一个假现状摆在一个要动真配置的人面前。
   */
  const [steps, setSteps] = useState<number | null>(null);
  const [stepsError, setStepsError] = useState('');
  /** 「提高一档」浮层：`null` 就是关着（关掉后 busy/error 一起丢，不留隐藏数据）。 */
  const [raise, setRaise] = useState<RaiseState | null>(null);
  const raiseDialog = useRef<HTMLDivElement | null>(null);
  /** 刚被名单点过的行：亮 1.5 秒（`data-row-flash="1"`），让「跳到哪一行」有个落点。 */
  const [flashId, setFlashId] = useState('');

  const notify = useCallback((text: string) => { onNotice?.(text); }, [onNotice]);

  /**
   * 把所有行的恢复结论一次性拉回来。
   *
   * 为什么不按行懒加载（像运行历史那样）：时间线是**行首的结论**，要一眼看见「这条恢复过
   * 几次、在变差」才有意义；点开才去取，等于把最重要的判断藏进一次点击里。所以它跟列表
   * 一起并发拉，`allSettled` 保证一条失败不影响别的行。
   *
   * 失败静默：没有时间线比挂一条红字更符合「补充说明」的身份（见 `AttemptsState`）。
   */
  const loadAttempts = useCallback(async (rows: SessionSchedule[]) => {
    if (!rows.length) { setAttempts({}); return; }
    const settled = await Promise.allSettled(rows.map(row => api.scheduleAttempts(row.id, ATTEMPTS_LIMIT)));
    const next: Record<string, AttemptsState> = {};
    settled.forEach((result, index) => {
      if (result.status === 'fulfilled') next[rows[index].id] = { page: result.value };
    });
    setAttempts(next);
  }, []);

  const toggleResult = useCallback((id: string) => {
    setOpenResults(current => {
      const next = { ...current };
      if (next[id]) delete next[id]; else next[id] = true;
      return next;
    });
  }, []);

  /** 运行历史：只拉展开过的那几行，按 id 存，行与行互不影响。 */
  const loadRuns = useCallback(async (id: string) => {
    setRunHistory(current => ({ ...current, [id]: { ...current[id], loading: true, error: '' } }));
    try {
      const page = await api.scheduleRuns(id, RUNS_LIMIT);
      setRunHistory(current => ({ ...current, [id]: { count: page.count, items: page.items } }));
    } catch (cause) {
      setRunHistory(current => ({ ...current, [id]: { ...current[id], loading: false, error: errorText(cause) } }));
    }
  }, []);

  /**
   * 展开才去取、收起就卸载（连数据一起扔）：运行历史的唯一价值是「现在长什么样」，
   * 留一份旧数据在 DOM 里比重新拉一次更糟。行与行之间互不影响，因为状态是按 id 存的。
   */
  const toggleRuns = useCallback((id: string) => {
    const open = openRuns[id] === true;
    setOpenRuns(current => {
      const next = { ...current };
      if (open) delete next[id]; else next[id] = true;
      return next;
    });
    if (!open) { void loadRuns(id); return; }
    // 收起：只留按钮上的那个数字，列表数据整块丢掉（下次展开重新取）。
    setRunHistory(current => (current[id] ? { ...current, [id]: { count: current[id].count } } : current));
  }, [openRuns, loadRuns]);

  useEffect(() => {
    const registered = timers.current;
    return () => { for (const timer of registered) window.clearTimeout(timer); };
  }, []);

  /** 浏览器前进/后退时把档位同步回地址栏；「重试」本身只写 replaceState，不产生历史条目。 */
  useEffect(() => {
    const sync = () => setFilter(filterFromLocation());
    window.addEventListener('popstate', sync);
    return () => window.removeEventListener('popstate', sync);
  }, []);

  useEffect(() => {
    let alive = true;
    setLoading(true);
    // 时间线是列表的派生事实：换一批行就先清掉旧的，免得刷新后还挂着上一批的圆点。
    setAttempts({});
    Promise.allSettled([api.sessions(), api.sessionSchedules()]).then(([sessionResult, scheduleResult]) => {
      if (!alive) return;
      if (sessionResult.status === 'fulfilled') {
        const rows = sessionResult.value.filter(session => session.status !== 'archived');
        setSessions(rows);
        setSessionId(current => current || rows[0]?.id || '');
      } else setSessions([]);
      if (scheduleResult.status === 'fulfilled') {
        const rows = sortSchedules(scheduleResult.value.items);
        setItems(rows);
        setLoadError('');
        // 时间线跟着列表一起拉（并发、互不影响），失败静默见 `loadAttempts`。
        if (alive) void loadAttempts(rows);
      } else {
        // 会话表读不到不算致命（下拉会空着并提示），但任务列表读不到必须让人看见。
        setLoadError(errorText(scheduleResult.reason));
      }
    }).finally(() => { if (alive) setLoading(false); });
    return () => { alive = false; };
  }, [reloadKey, loadAttempts]);

  /**
   * 跨任务透视跟着档位走：**切档就重新请求**，不拿旧窗口的数字顶着（那是两个问题）。
   *
   * 与列表分开请求、也分开记错误：这张卡是「结论」，列表是「事实」——结论读不到就说读不到，
   * 别把下面的任务行一起打成红字。`reloadKey` 一起跟：恢复/重试/删除之后，
   * 结论必须跟着事实变（读的是同一批运行记录，不快照）。
   */
  useEffect(() => {
    let alive = true;
    setInsightsState({ loading: true, error: '' });
    api.scheduleInsights(insightsDays).then(page => {
      if (!alive) return;
      setInsights(page);
      setInsightsState({ loading: false, error: '' });
    }).catch(cause => {
      if (!alive) return;
      setInsightsState({ loading: false, error: errorText(cause) });
    });
    return () => { alive = false; };
  }, [insightsDays, reloadKey]);

  /**
   * 全局步数上限跟着列表一起拉（`reloadKey`）：它是**执行侧事实**，不是这张卡的统计，
   * 所以单独一个请求、单独记错误——读不到只是少一个按钮，不该把透视卡或整页打成红字。
   *
   * 失败时 `steps` 留在 `null`（渲染层据此不画按钮），原因存下来只为排查；
   * 绝不把 0 当兜底值往下传。
   */
  useEffect(() => {
    let alive = true;
    api.settings().then(next => {
      if (!alive) return;
      setSteps(next.maxTurnSteps);
      setStepsError('');
    }).catch(cause => {
      if (!alive) return;
      setSteps(null);
      setStepsError(errorText(cause));
    });
    return () => { alive = false; };
  }, [reloadKey]);

  /**
   * 浮层打开时把焦点移进去、Esc 关掉。
   *
   * 用 `setRaise(current => ...)` 读 busy 而不是把 `raise` 放进依赖：依赖里带 `raise`
   * 会在每次 `busy` 翻转时重挂监听，焦点也跟着重设一遍。正在写（busy）时不关——
   * 关掉就看不见结果了，那是「静默关闭」的另一种写法。
   */
  const raiseOpen = raise !== null;
  useEffect(() => {
    if (!raiseOpen) return;
    const focusTimer = window.setTimeout(() => raiseDialog.current?.focus(), 0);
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      setRaise(current => (current && !current.busy ? null : current));
    };
    document.addEventListener('keydown', onKey);
    return () => { window.clearTimeout(focusTimer); document.removeEventListener('keydown', onKey); };
  }, [raiseOpen]);

  /** 打开「提高一档」：`next` 在这一刻定死（封顶 32），浮层正文与确认按钮都读它。 */
  const openRaise = useCallback(() => {
    if (steps === null) return;
    setRaise({ next: Math.min(steps + STEP_RAISE_BY, STEP_LIMIT_MAX) });
  }, [steps]);

  /**
   * 确认提高一档：写 `maxTurnSteps` → toast → **重拉 insights 与任务列表**。
   *
   * 为什么写完要重拉：上限是执行侧参数，改完之后那张卡的结论（撞上限还剩几轮）
   * 与每条任务的时间线都可能变——留着旧数字比空窗更糟（结论过期等于说错话）。
   * 失败不关浮层：错误留在原地，人还能重试或取消；静默关掉是最坏的一种「成功错觉」。
   */
  const confirmRaise = useCallback(async () => {
    const pendingRaise = raise;
    if (!pendingRaise || pendingRaise.busy) return;
    setRaise({ ...pendingRaise, busy: true, error: '' });
    try {
      const saved = await api.updateSettings({ maxTurnSteps: pendingRaise.next });
      setSteps(saved.maxTurnSteps);
      setRaise(null);
      notify(`步数上限已改为 ${saved.maxTurnSteps}`);
      setReloadKey(key => key + 1);
    } catch (cause) {
      setRaise({ ...pendingRaise, busy: false, error: errorText(cause) });
    }
  }, [raise, notify]);

  /**
   * 名单点名：滚到下面那一行并亮 `ROW_FLASH_MS`。
   *
   * 高亮状态按 id 记（不是直接改 DOM）：列表随时会重拉，class 交给 React 重画才不会丢。
   * 列表里没有这一行（任务刚被删 / 被筛选掉）时不报错——滚不动就只留下高亮状态。
   */
  const flashRow = useCallback((id: string) => {
    const row = document.querySelector(`[data-schedule-row="${id}"]`);
    if (row instanceof HTMLElement) row.scrollIntoView({ behavior: 'smooth', block: 'center', inline: 'nearest' });
    setFlashId(id);
    const timer = window.setTimeout(() => setFlashId(current => (current === id ? '' : current)), ROW_FLASH_MS);
    timers.current.push(timer);
  }, []);

  const titleOf = useMemo(() => {
    const map = new Map(sessions.map(session => [session.id, session.title || session.id]));
    return (id: string) => map.get(id) ?? id;
  }, [sessions]);

  /** 8 秒后重拉一次：让「已排入下一轮」回到真实的 `nextRunAt`（tick 已经把它领走或推后）。 */
  const scheduleRefresh = useCallback(() => {
    const timer = window.setTimeout(() => {
      setPending({});
      setRetried({});
      setReloadKey(key => key + 1);
    }, PENDING_MS);
    timers.current.push(timer);
  }, []);

  /**
   * 切档：只过滤，不清空列表（数据一直在 `items` 里）；档位写进 URL 但不新增历史条目，
   * `?demo=1` 等既有参数原样保留，刷新后仍是同一档。
   */
  const chooseFilter = (next: ScheduleFilter) => {
    setFilter(next);
    const url = new URL(window.location.href);
    if (next === 'failing') url.searchParams.set('filter', 'failing');
    else url.searchParams.delete('filter');
    window.history.replaceState(window.history.state, '', `${url.pathname}${url.search}${url.hash}`);
  };

  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (creating) return;
    if (!sessionId) { setFormError('先选一个会话：提示词要送进去，得有个去处。'); return; }
    if (!name.trim()) { setFormError('给这条任务起个名字，列表里才认得出。'); return; }
    if (!prompt.trim()) { setFormError('提示词不能为空。'); return; }
    const input: NewSessionSchedule = {
      sessionId, name: name.trim(), prompt: prompt.trim(), everySecs, enabled: !startDisabled,
    };
    setCreating(true); setFormError('');
    try {
      const created = await api.createSessionSchedule(input);
      setItems(current => sortSchedules([created, ...current.filter(item => item.id !== created.id)]));
      setName(''); setPrompt(''); setStartDisabled(false);
      notify(`已新建「${created.name}」· ${everyLabel(created.everySecs)}`);
    } catch (cause) { setFormError(errorText(cause)); }
    finally { setCreating(false); }
  };

  const run = async (item: SessionSchedule) => {
    if (busy[item.id]) return;
    // 带 lastError 的行按钮叫「重试」，接口不变——仍然只把 nextRunAt 拉到当下。
    const retry = !!item.lastError;
    setBusy(current => ({ ...current, [item.id]: true }));
    try {
      const result = await api.runSessionSchedule(item.id);
      // 重试**不清** lastError：错误是上一轮执行的结论，前端不能替服务端把证据擦掉。
      setItems(current => sortSchedules(current.map(row => row.id === item.id ? result.schedule : row)));
      setPending(current => ({ ...current, [item.id]: true }));
      if (retry) setRetried(current => ({ ...current, [item.id]: true }));
      notify(retry
        ? `「${item.name}」已排入下一轮 · 15 秒内重试`
        : `「${item.name}」已排入下一轮 · 15 秒内执行`);
      scheduleRefresh();
    } catch (cause) { notify(`排期失败：${errorText(cause)}`); }
    finally { setBusy(current => { const next = { ...current }; delete next[item.id]; return next; }); }
  };

  const toggle = async (item: SessionSchedule) => {
    if (busy[item.id]) return;
    setBusy(current => ({ ...current, [item.id]: true }));
    try {
      const next = await api.patchSessionSchedule(item.id, { enabled: !item.enabled });
      setItems(current => sortSchedules(current.map(row => row.id === item.id ? next : row)));
      notify(next.enabled ? `「${next.name}」已启用` : `「${next.name}」已停用`);
    } catch (cause) { notify(errorText(cause)); }
    finally { setBusy(current => { const copy = { ...current }; delete copy[item.id]; return copy; }); }
  };

  /**
   * 恢复被系统自动暂停的任务。
   *
   * 和 `toggle` 分两条路：人按停的用 PATCH 开回来，系统按停的必须走 `resume` 把
   * `pausedReason` 一起清掉——否则状态会变「启用」而行下还挂着「已自动暂停」。
   * 失败时**不动这一行**（原因块留着，人能再点一次），错误就地显示在行下。
   */
  const resume = async (item: SessionSchedule) => {
    if (busy[item.id]) return;
    setBusy(current => ({ ...current, [item.id]: true }));
    setResumeError(current => { const next = { ...current }; delete next[item.id]; return next; });
    try {
      const next = await api.resumeSchedule(item.id);
      setItems(current => sortSchedules(current.map(row => row.id === item.id ? next : row)));
      // 文案替人把下一步说清：恢复只是把任务放回队列，提示词没改的话下一轮还是空产出。
      notify(`已恢复「${next.name}」：下一轮 tick 就会跑，先确认提示词已改`);
    } catch (cause) {
      setResumeError(current => ({ ...current, [item.id]: errorText(cause) }));
    } finally {
      setBusy(current => { const copy = { ...current }; delete copy[item.id]; return copy; });
    }
  };

  /* ------------------------------------------------------------- 救急浮层 */
  /**
   * 关浮层。`restoreFocus` 默认 true：Esc、关闭钮、「取消」都走它，焦点回到「看看怎么办」上——
   * 键盘用户按掉一层，不应该被扔回页面顶部重新找位置。
   * 恢复成功那一路传 false：那个按钮随着行变成「启用」已经卸载，聚焦它会静默失败。
   */
  const closeRescue = useCallback((restoreFocus = true) => {
    setRescue(null);
    if (restoreFocus) rescueTrigger.current?.focus();
  }, []);

  /**
   * 取救急包。打开与「重试」共用：先立骨架（`loading`）再取，重试会把草稿按服务端重新算一份
   * ——人还没改过草稿时才允许重试（草稿一旦改过，重试按钮就不该出现，见 JSX）。
   */
  const loadRescue = useCallback(async (item: SessionSchedule) => {
    setRescue({ id: item.id, name: item.name, loading: true, draft: item.prompt });
    try {
      const data = await api.scheduleRescue(item.id);
      setRescue(current => (current && current.id === item.id
        ? { ...current, loading: false, data, draft: data.draftPrompt }
        : current));
    } catch (cause) {
      setRescue(current => (current && current.id === item.id
        ? { ...current, loading: false, loadError: errorText(cause) }
        : current));
    }
  }, []);

  const openRescue = (item: SessionSchedule, trigger: HTMLElement | null) => {
    rescueTrigger.current = trigger;
    void loadRescue(item);
  };

  /** 草稿是本地态：每敲一个字都不落库，落库只发生在「用这份提示词恢复」那一下。 */
  const editDraft = (value: string) => {
    setRescue(current => (current ? { ...current, draft: value, actionError: '' } : current));
  };

  /** 恢复成功后统一收尾：更新这一行、清掉行下的错误、关浮层。 */
  const finishRescue = (id: string, next: SessionSchedule, text: string) => {
    setItems(current => sortSchedules(current.map(row => row.id === id ? next : row)));
    setResumeError(current => { const copy = { ...current }; delete copy[id]; return copy; });
    notify(text);
    closeRescue(false);
  };

  /**
   * 只恢复：与行上的「恢复运行」同一个动词（同一条文案），只是从浮层里按——
   * 人已经看过诊断，决定「提示词先不改，先把它放回队列」。
   */
  const rescueOnly = async () => {
    if (!rescue || rescue.busy) return;
    const { id } = rescue;
    setRescue(current => (current ? { ...current, busy: true, actionError: '' } : current));
    try {
      const next = await api.resumeSchedule(id);
      finishRescue(id, next, `已恢复「${next.name}」：下一轮 tick 就会跑，先确认提示词已改`);
    } catch (cause) {
      setRescue(current => (current ? { ...current, busy: false, actionError: `恢复失败：${errorText(cause)}` } : current));
    }
  };

  /**
   * 用草稿恢复 = 两次调用：先 `PATCH …/{id}` 改提示词，再 `POST …/{id}/resume` 恢复。
   *
   * 分成两次是为了让失败可解释：第一步失败说明**提示词没改成**，这一行不该被动，
   * 直接停（恢复一个没改过的提示词，下一轮只会停在同一处）；第二步失败说明提示词已经落库，
   * 那就把第一半的结果留住、草稿留在输入框里、错误显示在浮层里——重来一次不用重写。
   * 顺序也不能反：先恢复再 PATCH，中间那一刻任务会带着旧提示词被 tick 领走。
   */
  const rescueApply = async () => {
    if (!rescue || rescue.busy || !rescue.data) return;
    const { id, draft } = rescue;
    const prompt = draft.trim();
    if (!prompt) {
      setRescue(current => (current ? { ...current, actionError: '草稿是空的：提示词要送进会话，不能一个字都不写。' } : current));
      return;
    }
    setRescue(current => (current ? { ...current, busy: true, actionError: '' } : current));
    try {
      const patched = await api.patchSessionSchedule(id, { prompt });
      setItems(current => sortSchedules(current.map(row => row.id === id ? patched : row)));
    } catch (cause) {
      setRescue(current => (current ? { ...current, busy: false, actionError: `提示词没改成，这一行没有动：${errorText(cause)}` } : current));
      return;
    }
    try {
      const next = await api.resumeSchedule(id);
      finishRescue(id, next, `已恢复「${next.name}」，提示词已更新`);
    } catch (cause) {
      setRescue(current => (current ? {
        ...current,
        busy: false,
        // 说清「哪一半成功了」：提示词已保存，别让人以为白写了；草稿一个字都不丢。
        actionError: `提示词已保存，但恢复失败：${errorText(cause)}。草稿没有丢，再按一次「只恢复」即可。`,
      } : current));
    }
  };

  /** 浮层打开时把焦点送进对话框（Tab 从这里开始走，不会先摸到背后的列表）。 */
  const rescueId = rescue?.id ?? '';
  useEffect(() => {
    if (!rescueId) return;
    rescueDialog.current?.focus();
  }, [rescueId]);

  /**
   * Esc 关浮层。挂在 `document` 上而不是对话框上：焦点可能停在 textarea 里，
   * 气泡到 body 之前不能被别的处理器先吃掉。`stopPropagation` 是为了只关这一层。
   */
  const rescueOpen = rescue !== null;
  useEffect(() => {
    if (!rescueOpen) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      event.stopPropagation();
      closeRescue();
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [rescueOpen, closeRescue]);

  /* ------------------------------------------------- 回退上一版提示词 */
  /**
   * 点「回退上一版提示词」：**先取再确认**。
   *
   * `rescue.previousPrompts` 只有这一刻才需要，平时不占内存；它同时也是「有没有更早的版本」
   * 的唯一事实来源——空数组就走 toast 并停下，不弹一个空浮层（让人对着一片空白点「确认」最糟）。
   * `previousPrompts[0]` 是上一版：后端按换掉的时间倒序给，并已滤掉与当前相同的那条。
   */
  const openRollback = async (item: SessionSchedule) => {
    if (busy[item.id]) return;
    try {
      const data = await api.scheduleRescue(item.id);
      const previous = (data.previousPrompts ?? [])[0];
      if (!previous) { notify('没有更早的提示词可回退'); return; }
      setRollback({ id: item.id, name: item.name, prompt: previous.prompt });
    } catch (cause) {
      notify(`读取上一版提示词失败：${errorText(cause)}`);
    }
  };

  /**
   * 点版本行里的「回到这一版」：**不再请求 `/rescue`**。
   *
   * 版本行自己就带着那一版的全文（`PromptVersion.prompt`），而 `previousPrompts[0]`
   * 永远是「上一版」——回退到 v1 时拿它会把 v2 的提示词写进去，回退按钮就骗了人。
   * 所以这条路径只是把同一个浮层打开、`prompt` 换成那一版，后面的确认/取消/错误提示
   * 与「回退上一版」完全共用（`confirmRollback` / `closeRollback`）。
   */
  const openVersionRollback = (item: SessionSchedule, version: PromptVersion) => {
    if (busy[item.id]) return;
    if (!version.prompt.trim()) { notify('这一版没有可回退的提示词全文'); return; }
    setRollback({
      id: item.id,
      name: item.name,
      prompt: version.prompt,
      label: `${versionOrdinal(version.index)}提示词`,
    });
  };

  /**
   * 「看改了什么」/ 再点一次收起（0.107.0）。
   *
   * 带上 `item.id`：第一次点在**另一条任务**的版本行上时先把旧的清空，不把上一条任务
   * 留下的展开态搬过来；同一条任务里则可以同时开着好几版（对照着看更有用）。
   */
  const toggleVersionDiff = (id: string, index: number) => {
    setOpenDiffs(current => {
      if (current.schedule !== id) return { schedule: id, versions: new Set([index]) };
      const versions = new Set(current.versions);
      if (versions.has(index)) versions.delete(index); else versions.add(index);
      return { schedule: id, versions };
    });
  };

  /**
   * 确认回退：`PATCH` 写回旧提示词 → `POST …/resume` 恢复 → 刷新列表。
   *
   * 两步分开、失败就停（与救急浮层的「用这份提示词恢复」同一套路数）：
   * - 第一步失败 = 提示词没改成，这一行完全没动，错误留在浮层里，改天再点；
   * - 第二步失败 = 提示词已经回退，**必须说清**（否则人会以为白回退了），
   *   并给出下一步：「再点一次「恢复运行」即可」——不用重来一遍回退。
   * 成功后刷新列表：下一轮 tick 会写新的 verdict，时间线要跟着服务端走。
   */
  const confirmRollback = async () => {
    if (!rollback || rollback.busy) return;
    const { id, name, prompt, label } = rollback;
    const target = label ?? '上一版提示词';
    setRollback(current => (current ? { ...current, busy: true, error: '' } : current));
    try {
      await api.patchSessionSchedule(id, { prompt });
    } catch (cause) {
      setRollback(current => (current
        ? { ...current, busy: false, error: `提示词没改成，这一行没有动：${errorText(cause)}` }
        : current));
      return;
    }
    try {
      await api.resumeSchedule(id);
    } catch (cause) {
      setRollback(current => (current ? {
        ...current,
        busy: false,
        error: `提示词已回退，但恢复失败：${errorText(cause)}。再点一次「恢复运行」即可。`,
      } : current));
      return;
    }
    setRollback(null);
    notify(`已回退到${target}并恢复「${name}」：下一轮会给出新的对比`);
    setReloadKey(key => key + 1);
  };

  /**
   * 浮层打开时把焦点送进去；Esc 关掉。与救急浮层同一套（挂在 `document` 上而不是对话框上：
   * 焦点可能停在按钮里，气泡到 body 之前不能被别的处理器先吃掉）。
   */
  const rollbackOpen = rollback !== null;
  useEffect(() => {
    if (!rollbackOpen) return;
    rollbackDialog.current?.focus();
  }, [rollbackOpen]);
  useEffect(() => {
    if (!rollbackOpen) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      event.stopPropagation();
      setRollback(null);
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [rollbackOpen]);

  const remove = async (item: SessionSchedule) => {
    // 二次确认就用浏览器自带的：这一页没有自己的弹窗系统，为此造一个不值。
    if (!window.confirm(`删除定时任务「${item.name}」？删除后这个会话不会再被它叫醒。`)) return;
    if (busy[item.id]) return;
    setBusy(current => ({ ...current, [item.id]: true }));
    try {
      await api.deleteSessionSchedule(item.id);
      setItems(current => current.filter(row => row.id !== item.id));
      notify(`已删除「${item.name}」`);
    } catch (cause) { notify(errorText(cause)); }
    finally { setBusy(current => { const copy = { ...current }; delete copy[item.id]; return copy; }); }
  };

  const empty = !loading && !loadError && items.length === 0;
  // 计数全部从 `items` 现算：停用 / 删除 / 重试之后立刻跟着变，不等下一次拉列表。
  const failingCount = items.filter(isFailing).length;
  const visible = filter === 'failing' ? items.filter(isFailing) : items;
  const noFailing = !loading && !loadError && items.length > 0 && filter === 'failing' && failingCount === 0;
  /**
   * 展开态跟着「当前这一批行」走（0.107.0）：换筛选、新建/删掉任务之后同一批行换了，
   * 就该把展开的差异收掉——版本号是**每行自己的下标**，留着会让另一条任务的同号版本
   * 莫名其妙地展开。比的是 id 的**集合**：只是运行时间变了导致换顺序，不算换了一批。
   */
  const visibleKey = useMemo(() => visible.map(item => item.id).sort().join(','), [visible]);
  const lastVisibleKey = useRef(visibleKey);
  useEffect(() => {
    if (lastVisibleKey.current === visibleKey) return;
    lastVisibleKey.current = visibleKey;
    setOpenDiffs(current => (current.schedule === '' && current.versions.size === 0 ? current : { schedule: '', versions: new Set() }));
  }, [visibleKey]);

  /**
   * 透视卡的三种形态各管各的：读不到 → 一句红字（不当整页错误）；`runs === 0` → 空态
   *（不画空表：一张全是 0 的统计只会让人怀疑自己看错）；其余才有桶可铺。
   */
  const insightsRuns = insights?.runs ?? 0;
  const insightsBuckets = insights?.byStopReason ?? [];
  const insightsTargets = insights?.targets ?? [];
  const insightsAdvice = insights?.advice ?? [];
  const insightsBlank = !insightsState.loading && !insightsState.error && insightsRuns === 0;
  /**
   * 上一次「提高上限」的回访（0.110.0）：`null` = 没有可回看的变更，那一块整个不画。
   *
   * `verdict` 是后端算好的，这里**不重算**：口径（只看变更前撞过上限的那批任务在变更之后
   * 的轮次）多一份实现就多一种吵架方式。界面只负责把三个数（变更前后、轮次、还撞几次）
   * 说成人话。
   */
  const insightsCapacity = insights?.capacity ?? null;
  /** 小字：`8 步 → 12 步 · 11-28 09:12`。旧记录没有 `fromValue` 时只写「→ 12 步」，不编一个 0。 */
  const capacityMeta = insightsCapacity
    ? `${insightsCapacity.fromValue === null ? '—' : insightsCapacity.fromValue} 步 → ${insightsCapacity.toValue} 步`
      + ` · ${formatRunTime(insightsCapacity.changedAt)}`
    : '';
  /**
   * 判定口径的说明，挂在 `title` 上（三种形态共用一句）。
   *
   * 时间用 `formatRunTime` 的手工拼接而不是 `toLocaleString` 的默认格式：后者随浏览器 /
   * 系统 locale 变（`2026/12/5 19:02`、`12/5/26, 7:02 PM`…），同一份数据在不同机器上
   * 截的图都对不上。原始 ISO 原样留在 `title` 里，要跟服务端对时间轴时看那个。
   */
  const capacityTitle = insightsCapacity
    ? `判定口径：只看变更前撞过上限的那批任务，在变更之后又跑了多少轮；`
      + `变更发生在 ${insightsCapacity.changedAt}`
    : '';
  /**
   * 「连续两次调高都没用」（0.111.0）：判定在后端，这里只决定**说哪句话**。
   *
   * `noEffectStreak >= 2` 时后端已经把结论落在 `advice` 里，界面**原样**显示——同一件事
   * 前端再拼一套，用户看到的就是两个脑子。只有后端没给文案（老服务 / 字段空）才用
   * `连续 N 次调高都没用` 兜一句，别让这一行空成一根横线。
   * 只认 `noEffectStreak`：`verdict === 'no-effect'` 是「这一次没用」，连续两次才是「不是瓶颈」。
   */
  const capacityStreak = insightsCapacity?.noEffectStreak ?? 0;
  const capacityStreakText = capacityStreak >= 2
    ? (insightsCapacity?.advice ?? `连续 ${capacityStreak} 次调高都没用`)
    : '';
  /**
   * 「看那一轮」的落点（0.111.0）。
   *
   * `InsightTarget` 只给 `scheduleId`，而聊天页的锚点是 `?session=<会话 id>&message=<消息 id>`
   * （与下面任务行的 `data-schedule-result-link` 同一种形状），会话 id 只在这页的任务列表里
   * （`SessionSchedule.sessionId`）。
   * 两种情况都**不给链接**：后端说那条消息已不在窗口里（`lastMessageId === null`），
   * 或者这条任务刚被删掉、列表里找不到会话 id——猜一个会话 id 拼出来的链接只会落到别处，
   * 那比没有链接更难看。
   */
  const openRunHref = (target: InsightTarget): string | null => {
    if (!target.lastMessageId) return null;
    const sessionId = items.find(item => item.id === target.scheduleId)?.sessionId;
    if (!sessionId) return null;
    return `/?session=${encodeURIComponent(sessionId)}&message=${encodeURIComponent(target.lastMessageId)}`;
  };

  return <section className="schedules-page" data-schedules-page>
    <div className="page-inner schedules-inner">
      <header className="schedules-hero">
        <div className="schedules-heading">
          <span className="schedules-kicker"><CalendarClock size={14} aria-hidden="true"/> 会话节奏</span>
          <h1>定时任务</h1>
          <p>按固定间隔，把一段提示词送进指定会话；服务端每分钟检查，最多同时跑两条。</p>
        </div>
      </header>

      {/*
        跨任务透视（0.108.0）：放在页头和新建表单之间——先给结论（这些任务整体死在哪），
        再给动作（下面的每一行）。**只读**：这张卡一个操作都不带，结论归用户，
        恢复 / 重试 / 改提示词那些动作仍然留在任务行里，免得同一句话有两处入口。
      */}
      <section
        className="schedules-insights"
        data-schedules-insights
        data-insights-days={insightsDays}
        aria-busy={insightsState.loading ? 'true' : 'false'}
      >
        <header className="schedules-insights-head">
          <h2 className="schedules-insights-title">
            <History size={14} aria-hidden="true"/>
            近 {insightsDays} 天 · 跨任务透视
          </h2>
          <div className="schedules-insights-window" role="group" aria-label="透视时间窗">
            {INSIGHTS_DAYS.map(span => (
              <button
                key={span}
                type="button"
                className="schedules-insights-day"
                data-insights-days={span}
                aria-pressed={insightsDays === span}
                onClick={() => setInsightsDays(span)}
              >{span} 天</button>
            ))}
          </div>
        </header>

        {insightsState.error
          ? <p className="schedules-insights-error">读不到透视数据：{insightsState.error}</p>
          : insightsBlank
            ? <p className="schedules-insights-blank" data-insights-empty>这段时间没有定时任务跑过</p>
            : insights === null
              ? <p className="schedules-insights-loading">正在汇总…</p>
              : <>
                <div className="schedules-insights-totals">
                  <p className="schedules-insights-total"><b data-insights-runs>{insights.runs}</b><span>轮次</span></p>
                  <p className="schedules-insights-total"><b data-insights-tasks>{insights.tasks}</b><span>条任务跑过</span></p>
                  <p className="schedules-insights-since">窗口自 {formatTime(insights.since)} 起</p>
                </div>
                <div className="schedules-insights-buckets">
                  {insightsBuckets.map(bucket => {
                    // 「恢复后更差」是这张卡唯一的颜色：它等于「改提示词治不好」，
                    // 其他桶（包括 max_steps）一视同仁，不上色。
                    const regressing = bucket.worse > bucket.better;
                    return <div
                      key={bucket.reason ?? 'none'}
                      className="schedules-insights-bucket"
                      data-insights-bucket={bucket.reason ?? 'none'}
                      data-insights-regressing={regressing ? '1' : undefined}
                    >
                      <div className="schedules-insights-bucket-head">
                        <span className="schedules-insights-label">{bucket.label}</span>
                        <span className="schedules-insights-runs"><b>{bucket.runs}</b> 轮</span>
                      </div>
                      <div className="schedules-insights-bar" aria-hidden="true">
                        <i className="schedules-insights-bar-ok" data-insights-bar="ok" style={{ flexGrow: bucket.ok, flexBasis: 0 }}/>
                        <i className="schedules-insights-bar-empty" data-insights-bar="empty" style={{ flexGrow: bucket.empty, flexBasis: 0 }}/>
                        <i className="schedules-insights-bar-failed" data-insights-bar="failed" style={{ flexGrow: bucket.failed, flexBasis: 0 }}/>
                      </div>
                      <p className="schedules-insights-mix">{insightMixText(bucket)}</p>
                      {bucket.advice && <p className="schedules-insights-advice">{bucket.advice}</p>}
                    </div>;
                  })}
                </div>
                {/* 「该动手的是容量，不是措辞」（0.109.0）：把上面那堆百分比落回到**具体任务**上。
                    只在名单非空时渲染——空名单是正常结果（没有集中的容量问题），
                    摆一块空表反而像坏了。这块**是这页唯一的写操作入口**：提高一档改的是
                    全局 `max_turn_steps`，所以按钮前必须把当前值写出来，浮层里再说清生效边界。 */}
                {insightsTargets.length > 0 && <div className="schedules-insights-targets" data-insights-targets>
                  <p className="schedules-insights-targets-title">该动手的是容量，不是措辞</p>
                  <p className="schedules-insights-targets-note">
                    下面这几条近 {insightsDays} 天反复撞到步数上限，改提示词不会让它们变好
                  </p>
                  <div className="schedules-insights-target-list">
                    {insightsTargets.map(target => {
                      const openHref = openRunHref(target);
                      return <div
                        key={target.scheduleId}
                        className="schedules-insights-target"
                        data-insights-target={target.scheduleId}
                        // 用 div + role=button 而不是 button：整行是可点的「跳转 + 高亮」，
                        // 但它旁边没有可提交的表单语义，做成真 button 反而要跟样式里的
                        // `button` 默认态打架（这一页的按钮都带 `.button`）。
                        role="button"
                        tabIndex={0}
                        title={`跳到「${target.name}」并亮一下那一行`}
                        onClick={() => flashRow(target.scheduleId)}
                        onKeyDown={event => {
                          // 链接自己按 Enter 会冒泡到这里：那是「去看那一轮」，不是「亮这一行」。
                          if (event.target !== event.currentTarget) return;
                          if (event.key !== 'Enter' && event.key !== ' ') return;
                          event.preventDefault();
                          flashRow(target.scheduleId);
                        }}
                      >
                        <span className="schedules-insights-target-name">{target.name}</span>
                        <span className="schedules-insights-target-side">
                          <span className="schedules-insights-target-meta">{targetMixText(target)}</span>
                          {/* 「看那一轮」（0.111.0）：这一行右边只放一个能跳走的出口。
                              `lastMessageId` 为空时整条不画——后端说那条消息不在了，
                              指向空锚点的链接比没有链接更糟。`stopPropagation` 是必要的：
                              点它是要离开这页，不是让这页滚到某一行（那才是 `flashRow`）。 */}
                          {openHref && <a
                            className="schedules-insights-target-open"
                            data-target-open-run={target.scheduleId}
                            href={openHref}
                            target="_blank"
                            rel="noopener"
                            title="打开那一轮对话，看它把步数花在哪些工具上"
                            onClick={event => event.stopPropagation()}
                          >看那一轮</a>}
                        </span>
                      </div>;
                    })}
                  </div>
                  {/* 读不到上限时**不画**这一行（连数字都不给）：拿 0 当兜底会把人引到「提到 4 步」。 */}
                  {steps !== null && <div className="schedules-insights-raise">
                    <span className="schedules-insights-raise-now">
                      当前上限 <b data-insights-steps>{steps}</b> 步
                    </span>
                    <button
                      type="button"
                      className="button secondary schedules-insights-raise-button"
                      data-insights-raise-steps=""
                      disabled={steps >= STEP_LIMIT_MAX}
                      onClick={openRaise}
                    >{steps >= STEP_LIMIT_MAX ? `上限已是 ${STEP_LIMIT_MAX}` : `把上限提到 ${Math.min(steps + STEP_RAISE_BY, STEP_LIMIT_MAX)}`}</button>
                  </div>}
                </div>}
                {/* 上一次「提高上限」到底有没有用（0.110.0）：名单说的是「该动手」，
                    这块说的是「上次动手之后发生了没有」。三态各一句，数字全部来自服务端
                    （`runs` / `stillMaxSteps`），界面不自己推结论——`pending` 是刚改完的
                    正确状态（那一刻还没跑过），不能写成「没解决问题」，也不能写成「好了」。
                    `capacity` 为空就整块不画：没有变更记录时摆一块「暂无」是纯噪音。 */}
                {insightsCapacity && <div
                  className="schedules-insights-capacity"
                  data-insights-capacity={insightsCapacity.verdict}
                  title={capacityTitle}
                >
                  {/* 连续两次调高都没用（0.111.0）：这句话压在最上面，因为它是这一块的**结论**，
                      底下那行三态只是「这一次跑成什么样」。文案用后端 `advice` 原样，
                      前端只在它缺省时兜一句「连续 N 次调高都没用」——判定在后端，别在这儿重算。 */}
                  {capacityStreakText && <p
                    className="schedules-insights-capacity-streak"
                    data-capacity-streak={capacityStreak}
                    title="连续两次调高步数上限都没起作用：这一轮的问题不在步数上"
                  >
                    <CircleAlert size={13} aria-hidden="true"/>
                    <span>{capacityStreakText}</span>
                  </p>}
                  <p className="schedules-insights-capacity-line">
                    {insightsCapacity.verdict === 'pending' && <span
                      className="schedules-insights-capacity-verdict schedules-insights-capacity-pending"
                      data-capacity-verdict="pending"
                      title={capacityTitle}
                    >改完还没跑过：等这几条任务下一轮再说</span>}
                    {insightsCapacity.verdict === 'worked' && <span
                      className="schedules-insights-capacity-verdict schedules-insights-capacity-worked"
                      data-capacity-verdict="worked"
                      title={capacityTitle}
                    >提高上限之后没再撞过（{insightsCapacity.runs} 轮）</span>}
                    {insightsCapacity.verdict === 'no-effect' && <span
                      className="schedules-insights-capacity-verdict schedules-insights-capacity-no-effect"
                      data-capacity-verdict="no-effect"
                      title={capacityTitle}
                    >提高上限之后仍然撞了 {insightsCapacity.stillMaxSteps} 次（共 {insightsCapacity.runs} 轮）</span>}
                  </p>
                  <p className="schedules-insights-capacity-meta" title={insightsCapacity.changedAt}>{capacityMeta}</p>
                  {insightsCapacity.verdict === 'worked' && <p className="schedules-insights-capacity-note">
                    这批任务的容量问题解决了
                  </p>}
                  {/* 结论归用户，所以这里不下命令，只把话头递过去：还在撞上限时，
                      「步数不够」已经不是最可能的诊断了，得看那几步花在哪儿。 */}
                  {insightsCapacity.verdict === 'no-effect' && <p
                    className="schedules-insights-capacity-advice"
                    data-capacity-advice
                  >问题多半不在步数：看这几条任务最近用掉那么多步在干什么——是不是工具调用没收敛</p>}
                </div>}
                {insightsAdvice.length > 0 && <ul className="schedules-insights-advice-list" data-insights-advice>
                  {insightsAdvice.map(line => <li key={line}>{line}</li>)}
                </ul>}
              </>
        }
      </section>

      <form className="schedules-create" data-schedule-create onSubmit={submit}>
        <label className="field schedules-field-session">会话
          <select
            aria-label="目标会话"
            value={sessionId}
            disabled={!sessions.length}
            onChange={event => setSessionId(event.target.value)}
          >
            {sessions.length === 0
              ? <option value="">没有可用会话</option>
              : sessions.map(session => <option key={session.id} value={session.id}>{session.title || session.id}</option>)}
          </select>
        </label>
        <label className="field schedules-field-name">名称
          <input
            aria-label="任务名称"
            value={name}
            maxLength={80}
            placeholder="晨间摘要"
            onChange={event => setName(event.target.value)}
          />
        </label>
        <label className="field schedules-field-prompt">提示词
          <textarea
            aria-label="提示词"
            value={prompt}
            rows={2}
            placeholder="用三句话总结最近的进展，并列出今天最值得做的一件事。"
            onChange={event => setPrompt(event.target.value)}
          />
        </label>
        <label className="field schedules-field-every">间隔
          <select aria-label="间隔" value={everySecs} onChange={event => setEverySecs(Number(event.target.value))}>
            {EVERY_CHOICES.map(secs => <option key={secs} value={secs}>{everyLabel(secs)}</option>)}
          </select>
        </label>
        <label className="schedules-flag">
          <input type="checkbox" checked={startDisabled} onChange={event => setStartDisabled(event.target.checked)}/>
          <span>先禁用</span>
        </label>
        <button className="button primary schedules-submit" type="submit" disabled={creating || !sessions.length}>
          <Plus size={15} aria-hidden="true"/>{creating ? '正在新建…' : '新建'}
        </button>
        {!sessions.length && <p className="schedules-hint">还没有会话，先去新建一个对话，再回来排节奏。</p>}
        {formError && <p className="schedules-form-error" role="alert">{formError}</p>}
      </form>

      {loadError && <div className="schedules-error" id="schedules-load-error" role="alert">
        <CircleAlert size={15} aria-hidden="true"/>
        <span>读取定时任务失败：{loadError}</span>
        <button type="button" className="button secondary" onClick={() => setReloadKey(key => key + 1)}>
          <RefreshCw size={14} aria-hidden="true"/> 重试
        </button>
      </div>}

      {loading && !items.length && <p className="schedules-loading" role="status">正在读取定时任务…</p>}

      {/* 筛选条在「新建」和列表之间：切档只过滤，不动数据，也不清空表格。 */}
      {!loadError && <div className="schedules-filters" role="group" aria-label="筛选定时任务">
        <button
          type="button"
          className="schedules-filter"
          data-schedules-filter="all"
          aria-pressed={filter === 'all'}
          onClick={() => chooseFilter('all')}
        >全部 <b>{items.length}</b></button>
        <button
          type="button"
          className="schedules-filter"
          data-schedules-filter="failing"
          aria-pressed={filter === 'failing'}
          title="上一轮失败、且仍在启用的任务；已停用的不算"
          onClick={() => chooseFilter('failing')}
        >一直在失败 <b>{failingCount}</b></button>
      </div>}

      {empty && <div className="schedules-empty" data-schedules-empty="none">
        <span className="schedules-empty-icon"><CalendarClock size={18} aria-hidden="true"/></span>
        <div><strong>这里还没有节奏</strong><p>{EMPTY_NOTE}</p></div>
      </div>}

      {noFailing && <div className="schedules-empty" data-schedules-empty="failing">
        <span className="schedules-empty-icon"><CalendarClock size={18} aria-hidden="true"/></span>
        <div><strong>都在正常跑</strong><p>没有「上一轮失败、并且还开着」的任务。切回「全部」看排期。</p></div>
      </div>}

      {visible.length > 0 && <div className="schedules-panel">
        <div className="schedules-head" aria-hidden="true">
          <span>名称</span><span>节奏</span><span>下次</span><span>上次 / 次数</span><span>状态</span><span className="schedules-head-actions">操作</span>
        </div>
        <ol className="schedules-list">
          {visible.map(item => {
            const isPending = pending[item.id] === true;
            const running = busy[item.id] === true;
            const retry = !!item.lastError;
            // 原因非空 = 系统按停的（调度器连续 5 轮没产出）：状态、操作列、行下原因块都跟着变。
            const pausedReasonText = (item.pausedReason ?? '').trim();
            const paused = pausedReasonText.length > 0;
            // 刚被「恢复运行」救回来、但恢复后的第一轮还没跑：这不是状态（状态是「启用」），
            // 只是「对比还没出来」的一句预告。真后端跑完第一轮就把 recoveredAt 清回 null。
            const recovered = !!item.recoveredAt;
            // 空串/全空白等于「没有结果」：不渲染，绝不显示「暂无结果」占位。
            const summary = (item.lastSummary ?? '').trim();
            const resultOpen = openResults[item.id] === true;
            // 正在重试或刚点过重试：这行显示的是上一轮的结论，淡出提示别当成这一轮。
            const resultStale = retried[item.id] === true || (running && retry);
            const runsOpen = openRuns[item.id] === true;
            const history = runHistory[item.id];
            const runsLoading = runsOpen && history?.loading === true;
            const runsError = runsOpen ? history?.error ?? '' : '';
            const runsTotal = history?.count;
            const runRows = history?.items ?? [];
            // count 是总数、items 只是最近一页：差出来的那些必须写出来，不能悄悄吞掉。
            const olderRuns = runsTotal === undefined ? 0 : Math.max(runsTotal - runRows.length, 0);
            // 恢复时间线：只有 `trend.attempts >= 2` 才画——恢复过一次谈不上趋势，
            // 圆点只有一个、建议也只是复述那一次，属于噪声。拉不到（失败静默）同样不画。
            const attemptPage = attempts[item.id]?.page;
            const trend = attemptPage?.trend;
            const timeline = trend && trend.attempts >= 2 ? attemptDots(attemptPage.items) : null;
            // 版本块（0.106.0）：从没改过提示词的任务只有一版，「哪一版变好过」无从谈起，
            // 所以 `versions.length >= 2` 才画——它挂在时间线里，摘要那种只有 1 次恢复的行
            //（`timeline === null`）本来就整块不渲染。
            const versions = attemptPage?.versions ?? [];
            const versionRows = timeline && versions.length >= 2 ? versions : [];
            // 「现在用的是第几版」= **最新一次尝试**用的那一版（不是版本链的最后一版）：
            // 回退过之后两者就不一样了，用户问的是「我刚才跑的那次用的第几版」。
            const latestIndex = trend?.latest && typeof trend.latest.promptIndex === 'number'
              ? trend.latest.promptIndex
              : null;
            // 「回退上一版」只在**后端说在变差**时给：regressing 有票，或建议原文里明说了「回退」。
            // 判断依据放在后端（`advice` 是它给的结论），前端不另造一套「算不算变差」的标准。
            const canRollback = !!trend && (trend.regressing > 0 || (trend.advice ?? '').includes('回退'));
            // 「该动手」名单点过来的那一行要亮一下（0.109.0）：`data-row-flash` 只活 1.5 秒，
            // 与 8 秒的 `data-schedule-retried` 分开——一个是「我刚点了它」，一个是「它刚排上队」。
            const flashing = flashId === item.id;
            return <li
              className={flashing ? 'schedules-row schedules-row-flash' : 'schedules-row'}
              key={item.id}
              data-schedule-card=""
              data-schedule-row={item.id}
              data-row-flash={flashing ? '1' : undefined}
              data-enabled={item.enabled ? 'true' : 'false'}
              data-schedule-retried={retried[item.id] ? '1' : undefined}
            >
              <div className="schedules-cell schedules-cell-name">
                <strong>{item.name}</strong>
                <small title={item.sessionId}>{titleOf(item.sessionId)}</small>
                {item.lastError && <p className="schedules-row-error" data-schedule-error title={item.lastError}>{item.lastError}</p>}
                {summary && <div
                  className="schedules-result"
                  data-schedule-result={resultOpen ? 'open' : 'preview'}
                  aria-busy={resultStale ? 'true' : undefined}
                  role="button"
                  tabIndex={0}
                  aria-expanded={resultOpen}
                  title={summary}
                  onClick={() => toggleResult(item.id)}
                  onKeyDown={event => {
                    if (event.target !== event.currentTarget) return;
                    if (event.key !== 'Enter' && event.key !== ' ') return;
                    event.preventDefault();
                    toggleResult(item.id);
                  }}
                >
                  <span className="schedules-result-text">最近结果：{summary}</span>
                  {resultOpen && item.lastMessageId && <a
                    className="schedules-result-link"
                    data-schedule-result-link=""
                    href={`/?session=${encodeURIComponent(item.sessionId)}&message=${encodeURIComponent(item.lastMessageId)}`}
                    title="跳到那条消息"
                    onClick={event => event.stopPropagation()}
                  >到对话里看这条</a>}
                </div>}
                {/* 运行历史：懒加载——没展开过就不发请求，展开才取最近 10 轮。 */}
                <button
                  type="button"
                  className="schedules-runs-toggle"
                  data-schedule-runs-toggle=""
                  data-state={runsOpen ? 'open' : 'closed'}
                  aria-expanded={runsOpen}
                  aria-controls={`schedule-runs-${item.id}`}
                  title="最近几轮都跑成了什么样（展开时才去取）"
                  onClick={() => toggleRuns(item.id)}
                >
                  <ChevronRight className="schedules-runs-caret" size={12} aria-hidden="true"/>
                  <History size={12} aria-hidden="true"/>
                  {runsLoading
                    ? '正在取…'
                    : <>运行历史{runsTotal !== undefined && <> <b data-schedule-runs-count="">{runsTotal}</b></>}</>}
                </button>
              </div>
              <div className="schedules-cell" data-label="节奏">
                <span className="schedules-every">{everyLabel(item.everySecs)}</span>
              </div>
              <div className="schedules-cell" data-label="下次">
                <span
                  className="schedules-next"
                  data-schedule-next={isPending ? 'pending' : 'scheduled'}
                  title={isPending ? '服务端下一轮 tick 会领走它' : `排定于 ${new Date(item.nextRunAt).toLocaleString('zh-CN', { hour12: false })}`}
                >{isPending ? '已排入下一轮 · 15 秒内' : formatTime(item.nextRunAt)}</span>
              </div>
              <div className="schedules-cell" data-label="上次 / 次数">
                <span className="schedules-last">
                  {item.lastRunAt ? formatTime(item.lastRunAt) : '还没跑过'} · {item.runs} 次
                </span>
              </div>
              <div className="schedules-cell" data-label="状态">
                {/* 三态：系统按停的「已自动暂停」不复用「禁用」——一个是调度器按的，一个是人按的。 */}
                <div className="schedules-status">
                  <span className={`schedules-chip ${paused ? 'is-paused' : item.enabled ? 'is-on' : 'is-off'}`}
                    data-schedule-state={paused ? 'paused' : item.enabled ? 'on' : 'off'}
                  >{paused ? '已自动暂停' : item.enabled ? '启用' : '禁用'}</span>
                  {/* 恢复之后、第一轮还没跑：状态旁一行小字。**不做成 chip**——它不是状态，
                      是「下一轮会给出对比」的预告（chip 的位置留给真状态，多一个会让人以为是第四态）。 */}
                  {recovered && <small
                    className="schedules-recovered"
                    data-schedule-recovered=""
                    title={`恢复于 ${new Date(item.recoveredAt as string).toLocaleString('zh-CN', { hour12: false })}：恢复后的第一轮跑完会在这里给出「变好了没有」`}
                  >刚恢复，下一轮会给出对比</small>}
                </div>
              </div>
              <div className="schedules-cell schedules-actions">
                <button
                  type="button"
                  className="button secondary schedules-action"
                  data-schedule-run=""
                  disabled={running}
                  // 「只是排期」写在 title 里：按钮不提「跑完」，因为这一下确实不会跑完。
                  title={retry
                    ? '重试只把它排入下一轮：服务端下一轮 tick（15 秒内）才会真正执行，上次的错误留作证据'
                    : '只置到期：服务端下一轮 tick（15 秒内）才会真正执行'}
                  onClick={() => void run(item)}
                >{retry
                  ? <RefreshCw size={13} aria-hidden="true"/>
                  : <Play size={13} aria-hidden="true"/>} {retry ? '重试' : '立即执行'}</button>
                {/* 系统按停的行没有「启用/停用」：已经停了，人能做的是「恢复运行」（连带清原因）。 */}
                {paused ? <>
                  <button
                    type="button"
                    className="button secondary schedules-action is-resume"
                    data-schedule-resume=""
                    disabled={running}
                    title="清掉「已自动暂停」并放回队列：下一轮 tick 就会跑（先确认提示词已改）"
                    onClick={() => void resume(item)}
                  ><RotateCcw size={13} aria-hidden="true"/> 恢复运行</button>
                  {/* 只解释、不改东西：为什么被停、最近几轮停在哪，附一份可改的草稿。
                      排在「恢复运行」旁边而不是替掉它——想直接恢复的人不用多点一层。 */}
                  <button
                    type="button"
                    className="button secondary schedules-action is-rescue"
                    data-schedule-rescue=""
                    title="看它为什么被自动暂停：停因分布、最近 5 轮，还有一份改好的提示词草稿"
                    onClick={event => openRescue(item, event.currentTarget)}
                  ><LifeBuoy size={13} aria-hidden="true"/> 看看怎么办</button>
                </> : <button
                  type="button"
                  className="button secondary schedules-action"
                  data-schedule-toggle=""
                  disabled={running}
                  onClick={() => void toggle(item)}
                ><Power size={13} aria-hidden="true"/> {item.enabled ? '停用' : '启用'}</button>}
                <button
                  type="button"
                  className="button secondary schedules-action is-danger"
                  data-schedule-delete=""
                  disabled={running}
                  onClick={() => void remove(item)}
                ><Trash2 size={13} aria-hidden="true"/> 删除</button>
              </div>
              {/* 系统按停的原因：整行下方一条，图标 + 全文（两行 clamp，`title` 始终是全文）。
                  与上面的红字并存是有意的：红字说「最近那次出错」，这条说「连续几轮没产出，止损了」。 */}
              {paused && <div
                className="schedules-paused"
                data-schedule-paused=""
                role="note"
                title={pausedReasonText}
              >
                <CirclePause className="schedules-paused-icon" size={13} aria-hidden="true"/>
                <span className="schedules-paused-text">{pausedReasonText}</span>
              </div>}
              {resumeError[item.id] && <p className="schedules-resume-error" data-schedule-resume-error="" role="alert">
                恢复失败：{resumeError[item.id]}
              </p>}
              {/* 恢复后的结果：由旧到新一排圆点（最多 8 个，更多在末尾用一个「…」交代），
                  外加后端给的那一句建议——**原样显示**，前端不再拼一句（两处口径会漂）。
                  整块跨列，和原因块/展开区同一套排版。 */}
              {trend && timeline && <div
                className="schedules-attempts"
                data-schedule-attempts=""
                data-schedule-attempts-count={trend.attempts}
                data-attempts-regressing={trend.regressing}
              >
                <div className="schedules-attempts-main">
                  <span className="schedules-attempts-head">恢复后的结果</span>
                  <ol className="schedules-attempts-dots" aria-label={`「${item.name}」恢复后的结果（由旧到新）`}>
                    {timeline.shown.map(attempt => <li key={attempt.ranAt}>
                      <i
                        className="schedules-attempt-dot"
                        data-attempt-verdict={attempt.verdict}
                        data-attempt-at={attempt.ranAt}
                        title={attemptTitle(attempt)}
                        role="img"
                        aria-label={attemptTitle(attempt)}
                      />
                    </li>)}
                    {/* 超过 8 个只画最近 8 个：更早的那些压成一个「…」，别把一行撑成两行。 */}
                    {timeline.hidden > 0 && <li className="schedules-attempts-gap" aria-hidden="true" title={`还有 ${timeline.hidden} 次更早的恢复没有画出来`}>…</li>}
                  </ol>
                  <span className="schedules-attempts-fill" />
                  {canRollback && <button
                    type="button"
                    className="schedules-rollback"
                    data-schedule-rollback=""
                    onClick={() => void openRollback(item)}
                    title="把提示词换回上一版，然后恢复运行"
                  >
                    <RotateCcw size={12} aria-hidden="true"/>
                    回退上一版提示词
                  </button>}
                </div>
                {trend.advice.trim() && <p
                  className="schedules-advice"
                  data-schedule-advice=""
                  data-advice-tone={trend.regressing > 0 ? 'bad' : 'warn'}
                >{trend.advice}</p>}
                {/* 提示词版本（0.106.0）：圆点说「哪几次变好了」，这块说「用的是哪一版」。
                    一版的任务不画（`versionRows` 为空）；只读——唯一的动作是「回到这一版」，
                    它复用上面那个回退浮层，`prompt` 取这一版的全文。 */}
                {versionRows.length > 0 && <div
                  className="schedules-versions"
                  data-schedule-versions=""
                  data-schedule-versions-count={versionRows.length}
                  aria-label={`「${item.name}」用过的提示词版本（由旧到新）`}
                >
                  {versionRows.map(version => {
                    // 用户不该看到 v0：下标 0 起是后端口径，界面上从 v1 数。
                    const current = latestIndex === version.index;
                    const good = version.better > 0;
                    // 「回到这一版」只给**真的变好过、且不是我现在用的那版**：
                    // 回到当前版是空操作，回到从没赢过的版是把已知的坑再踩一遍。
                    const back = good && !current;
                    const tally = version.attempts === 0
                      ? '没用它跑过'
                      : `${version.attempts} 次 · ${version.better} 好`
                        + `${version.same > 0 ? ` ${version.same} 一样` : ''} ${version.worse} 差`;
                    // 差异（0.107.0）：`diff` 空有两种，别用一句话糊过去——
                    // `index === 0` 是「没有上一版可对比」（最早那版），
                    // 否则才是「与上一版相同」（回退出来的那版多半就是这种）。
                    const first = version.index === 0;
                    const diff = Array.isArray(version.diff) ? version.diff : [];
                    const diffOpen = openDiffs.schedule === item.id && openDiffs.versions.has(version.index);
                    return <div
                      className="schedules-version"
                      key={version.index}
                      data-schedule-version={version.index}
                      data-schedule-version-good={good ? '1' : undefined}
                      data-schedule-version-current={current ? '1' : undefined}
                      data-schedule-version-unused={version.attempts === 0 ? '1' : undefined}
                      title={current ? `${versionLabel(version.index)} · 最新一次恢复用的就是这一版` : undefined}
                    >
                      <span className="schedules-version-tag">{versionLabel(version.index)}</span>
                      <span
                        className="schedules-version-preview"
                        title={version.prompt}
                      >{version.preview}</span>
                      <span className="schedules-version-tally">{tally}</span>
                      {first
                        ? <span
                          className="schedules-version-same"
                          data-version-diff-none="first"
                          title="这是最早的一版：它没有上一版可以对比"
                        >没有上一版可对比</span>
                        : diff.length === 0
                          ? <span
                            className="schedules-version-same"
                            data-version-diff-none="same"
                            title="这一版和上一版的文字一模一样（多半是回退到某一版写回去的）"
                          >与上一版相同</span>
                          : <button
                            type="button"
                            className="schedules-version-diff-toggle"
                            data-version-diff-toggle=""
                            aria-expanded={diffOpen}
                            aria-controls={`schedule-version-diff-${item.id}-${version.index}`}
                            onClick={() => toggleVersionDiff(item.id, version.index)}
                            title={`看${versionLabel(version.index)}相对${versionOrdinal(version.index - 1)}改了哪几句`}
                          >
                            <Diff size={12} aria-hidden="true"/>
                            看改了什么
                          </button>}
                      {back && <button
                        type="button"
                        className="schedules-version-back"
                        data-schedule-version-back=""
                        onClick={() => openVersionRollback(item, version)}
                        title={`把提示词换成${versionOrdinal(version.index)}，然后恢复运行`}
                      >
                        <RotateCcw size={12} aria-hidden="true"/>
                        回到这一版
                      </button>}
                      {/* 差异正文：一行一条，`+`/`−` 在前。整块跨列挂在版本行下面，
                          最多 200px 就自己滚——提示词里常有长 URL，靠 `anywhere` 在格子里断掉。 */}
                      {diffOpen && <div
                        className="schedules-version-diff"
                        id={`schedule-version-diff-${item.id}-${version.index}`}
                        data-version-diff={version.index}
                        role="group"
                        aria-label={`${versionLabel(version.index)} 相对${versionOrdinal(version.index - 1)}的改动`}
                      >
                        {diff.map((line, lineIndex) => <div
                          className="schedules-version-diff-line"
                          key={`${line.kind}-${lineIndex}`}
                          data-diff-line={line.kind}
                        >
                          <span className="schedules-version-diff-sign" aria-hidden="true">{line.kind === 'added' ? '+' : '−'}</span>
                          <span className="schedules-version-diff-text">{line.text}</span>
                        </div>)}
                        {version.diffTruncated && <p className="schedules-version-diff-truncated" data-version-diff-truncated="">
                          只显示前 {DIFF_LINE_LIMIT} 行变化
                        </p>}
                      </div>}
                    </div>;
                  })}
                </div>}
              </div>}
              {/* 展开区整块跨列；收起时这里什么都不渲染（不是 display:none，那会留着数据）。 */}
              {runsOpen && <div
                className="schedules-runs"
                id={`schedule-runs-${item.id}`}
                data-schedule-runs=""
                role="group"
                aria-label={`「${item.name}」的运行历史`}
              >
                {runsError && <div className="schedules-runs-error" data-schedule-runs-error="" role="alert">
                  <span>读取运行历史失败：{runsError}</span>
                  <button type="button" className="schedules-runs-retry" onClick={() => void loadRuns(item.id)}>重试</button>
                </div>}
                {!runsError && runsLoading && <p className="schedules-runs-note" role="status">正在取…</p>}
                {/* 列表空但 count > 0（服务端只回了 count）也走「尾巴补白」，不假装没跑过。 */}
                {!runsError && !runsLoading && runRows.length === 0 && olderRuns === 0 && <div className="schedules-runs-empty" data-schedule-runs-empty="">
                  还没有跑过
                </div>}
                {!runsError && (runRows.length > 0 || olderRuns > 0) && <ul className="schedules-runs-list">
                  {runRows.map(runRow => {
                    // 停因查表；null / 旧数据没有这个字段时只显示步数——`0 步` 本身也有信息，
                    // 用「未知」盖掉反而把可用的信息换成了噪音。
                    const stopText = runRow.stopReason ? STOP_REASON_TEXT[runRow.stopReason] : undefined;
                    // 恢复后第一轮那条有对比结论，其余行是 null：没有就不渲染（不补「还是一样」）。
                    const verdict = verdictOf(runRow);
                    return <li
                      className="schedules-run"
                      key={runRow.id}
                      data-schedule-run={runRow.outcome}
                    >
                      {/* 结论先说「比恢复前好了没有」，再看这一轮本身跑成什么样：这一行的
                          存在意义就是回答「恢复到底有没有用」。 */}
                      {verdict && <span
                        className="schedules-run-verdict"
                        data-run-verdict={verdict.tone}
                        title={verdict.title}
                      >{verdict.text}</span>}
                      <span className="schedules-run-time">{formatRunTime(runRow.ranAt)}</span>
                      <span
                        className="schedules-run-chip"
                        data-run-outcome={runRow.outcome}
                      >{RUN_LABEL[runRow.outcome]}</span>
                      {/* 跑了几步、停在哪：紧跟结局 chip，先看结局再看形状。 */}
                      <span
                        className="schedule-run-shape"
                        data-run-shape={stopText ? runRow.stopReason : 'steps'}
                        title={runRow.stopReason === 'max_steps' ? MAX_STEPS_HINT : undefined}
                      >{stopText ? `${runRow.steps} 步 · ${stopText}` : `${runRow.steps} 步`}</span>
                      {runRow.outcome === 'ok' && runRow.messageId && <a
                        className="schedules-run-link"
                        data-schedule-run-link=""
                        href={`/?session=${encodeURIComponent(item.sessionId)}&message=${encodeURIComponent(runRow.messageId)}`}
                        title="跳到那条消息"
                      >看这条</a>}
                      {runRow.outcome === 'failed' && runRow.error && <p
                        className="schedules-run-error"
                        title={runRow.error}
                      >{runRow.error}</p>}
                    </li>;
                  })}
                  {olderRuns > 0 && <li className="schedules-runs-more" data-schedule-runs-more="">
                    另有 {olderRuns} 轮更早的记录（最多显示 {RUNS_LIMIT} 条）
                  </li>}
                </ul>}
              </div>}
            </li>;
          })}
        </ol>
      </div>}
    </div>

    {/* 救急浮层走 portal：`position: fixed` 一旦遇上祖先的 `transform`（页面入场动画就是）
        就会变成相对那个祖先定位，浮层会跟着列表滚走。挂到 body 上最省事，也顺手躲开了
        列表的 `overflow` 裁剪。 */}
    {rescue && createPortal(<div className="schedules-rescue-overlay">
      <div
        className="schedules-rescue"
        role="dialog"
        aria-modal="true"
        aria-labelledby="schedule-rescue-title"
        data-schedule-rescue-dialog=""
        tabIndex={-1}
        ref={rescueDialog}
      >
        <header className="schedules-rescue-head">
          <h2 id="schedule-rescue-title">救急：{rescue.name}</h2>
          <button
            type="button"
            className="schedules-rescue-close"
            data-rescue-close=""
            aria-label="关闭救急浮层"
            title="关闭（Esc）"
            onClick={() => closeRescue()}
          ><X size={15} aria-hidden="true"/></button>
        </header>

        <div className="schedules-rescue-body">
          {rescue.loading && <div className="schedules-rescue-loading" data-rescue-loading="" role="status">
            <RefreshCw size={13} aria-hidden="true"/> 正在读最近的运行记录…
          </div>}

          {!rescue.loading && rescue.loadError && <div className="schedules-rescue-error" data-rescue-error="" role="alert">
            <span>读取救急信息失败：{rescue.loadError}</span>
            <button
              type="button"
              className="schedules-runs-retry"
              data-rescue-retry=""
              onClick={() => { const row = items.find(entry => entry.id === rescue.id); if (row) void loadRescue(row); }}
            >重试</button>
          </div>}

          {rescue.data && (() => {
            const data = rescue.data;
            const shownRuns = data.runs.slice(0, RESCUE_RUNS_LIMIT);
            // 人可能手动删掉那行「收敛条件」：说一句，别等他恢复完才发现草稿里没有它。
            const clauseMissing = !data.alreadyHasClause && !rescue.draft.includes(RESCUE_CLAUSE_PREFIX);
            return <>
              <p className="schedules-rescue-headline" data-rescue-headline="">{data.diagnosis.headline}</p>
              <p className="schedules-rescue-detail" data-rescue-detail="">{data.diagnosis.detail}</p>

              {data.diagnosis.stopReasons.length > 0 && <section className="schedules-rescue-block">
                <h3>停在哪儿</h3>
                <ul className="schedules-rescue-reasons" data-rescue-reasons="">
                  {data.diagnosis.stopReasons.map(entry => <li key={entry.reason} data-rescue-reason={entry.reason}>
                    <span className="schedules-rescue-reason-label">{entry.label}</span>
                    <span className="schedules-rescue-reason-count"> × {entry.count}</span>
                  </li>)}
                </ul>
              </section>}

              <section className="schedules-rescue-block">
                <h3>最近 {shownRuns.length} 轮</h3>
                {shownRuns.length === 0
                  ? <p className="schedules-rescue-note" data-rescue-runs-empty="">还没有跑过：没有可对照的记录。</p>
                  : <ol className="schedules-rescue-runs" data-rescue-runs="">
                    {shownRuns.map((run, index) => <li key={`${run.ranAt}-${index}`} data-rescue-run={run.outcome}>
                      <span className="schedules-rescue-run-time">{formatRunTime(run.ranAt)}</span>
                      <span className="schedules-rescue-run-chip" data-run-outcome={run.outcome}>{RUN_LABEL[run.outcome]}</span>
                      <span className="schedules-rescue-run-shape">
                        {run.stopReason ? `${run.steps} 步 · ${STOP_REASON_TEXT[run.stopReason]}` : `${run.steps} 步`}
                      </span>
                      {/* 失败看错误、跑成了看摘要；两者都没有就留一个「—」，不用空行假装有内容。 */}
                      <span
                        className="schedules-rescue-run-note"
                        title={run.error || run.summary || ''}
                      >{run.error || run.summary || '—'}</span>
                    </li>)}
                  </ol>}
              </section>

              {data.suggestions.length > 0 && <section className="schedules-rescue-block">
                <h3>可以试试</h3>
                {/* 纯文本渲染：建议里会出现反引号（`max_turn_steps`），那是给人看的写法，
                    渲染成 Markdown 会把一句话拆成代码块 + 段落。 */}
                <ul className="schedules-rescue-suggestions" data-rescue-suggestions="">
                  {data.suggestions.map((text, index) => <li key={index}>{text}</li>)}
                </ul>
              </section>}

              <label className="field schedules-rescue-draft-field">
                <span className="schedules-rescue-draft-title">提示词草稿</span>
                {data.alreadyHasClause && <span className="schedules-rescue-clause" data-rescue-clause-note="">
                  已有收敛条件，草稿未再追加
                </span>}
                <textarea
                  aria-label="提示词草稿"
                  data-rescue-draft=""
                  rows={6}
                  value={rescue.draft}
                  spellCheck={false}
                  onChange={event => editDraft(event.target.value)}
                />
                {clauseMissing && <span className="schedules-rescue-clause is-warn" data-rescue-clause-missing="">
                  草稿里已经没有「收敛条件」了：恢复后下一轮可能还停在同一处。
                </span>}
              </label>
            </>;
          })()}

          {rescue.actionError && <p className="schedules-rescue-error is-action" data-rescue-error="" role="alert">
            {rescue.actionError}
          </p>}
        </div>

        <footer className="schedules-rescue-actions">
          <button
            type="button"
            className="button primary"
            data-rescue-apply=""
            disabled={rescue.busy || !rescue.data}
            title="先改提示词，再恢复：下一轮才不会停在同一处"
            onClick={() => void rescueApply()}
          ><LifeBuoy size={13} aria-hidden="true"/> 用这份提示词恢复</button>
          <button
            type="button"
            className="button secondary"
            data-rescue-only=""
            disabled={rescue.busy || !rescue.data}
            title="不动提示词，只把它放回队列"
            onClick={() => void rescueOnly()}
          ><RotateCcw size={13} aria-hidden="true"/> 只恢复</button>
          <button
            type="button"
            className="button secondary"
            data-rescue-cancel=""
            onClick={() => closeRescue()}
          >取消</button>
        </footer>
      </div>
    </div>, document.body)}

    {/* 「回退上一版」浮层：只做**一件事**——把旧提示词全文摆出来让人确认。
        没有「只改不恢复」的第二个按钮：这一版先要的是「回到能跑的状态」，
        少了哪一步都容易把人留在半路（要单改，救急浮层里已经有那条路）。 */}
    {rollback && createPortal(<div className="schedules-rescue-overlay schedules-rollback-overlay">
      <div
        className="schedules-rescue schedules-rollback-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="schedule-rollback-title"
        data-schedule-rollback-dialog=""
        tabIndex={-1}
        ref={rollbackDialog}
      >
        <header className="schedules-rescue-head">
          <h2 id="schedule-rollback-title">回退{rollback.label ?? '上一版提示词'}：{rollback.name}</h2>
          <button
            type="button"
            className="schedules-rescue-close"
            data-schedule-rollback-close=""
            aria-label="关闭回退浮层"
            onClick={() => setRollback(null)}
          ><X size={15} aria-hidden="true"/></button>
        </header>

        <div className="schedules-rescue-body">
          <p className="schedules-rescue-detail">
            {/* 指定版本那条路（「回到这一版」）与「上一版」共用这个浮层，正文跟着 `label` 换一句：
                「上一版」说更早，「第 1 版」就不能再说「更早」。 */}
            {rollback.label
              ? `这是${rollback.label}的全文（不是上一版）。确认后先把它写回这条任务，再恢复运行——两步分开，哪一步卡住都会说清楚。`
              : '这是更早的那一版提示词（全文）。确认后先把它写回这条任务，再恢复运行——两步分开，哪一步卡住都会说清楚。'}
          </p>
          {/* 全文原样给，不截断、不折叠：确认前必须能读完；`pre` 最多 240px 高，超出就滚。 */}
          <pre className="schedules-rollback-prompt" data-schedule-rollback-prompt="">{rollback.prompt}</pre>
          {rollback.error && <p className="schedules-rescue-error is-action" data-schedule-rollback-error="" role="alert">
            {rollback.error}
          </p>}
        </div>

        <footer className="schedules-rescue-actions">
          <button
            type="button"
            className="button primary"
            data-schedule-rollback-confirm=""
            disabled={rollback.busy}
            onClick={() => void confirmRollback()}
          ><RotateCcw size={13} aria-hidden="true"/> {rollback.busy ? '正在回退…' : '回退并恢复运行'}</button>
          <button
            type="button"
            className="button secondary"
            data-schedule-rollback-cancel=""
            onClick={() => setRollback(null)}
          >取消</button>
        </footer>
      </div>
    </div>, document.body)}

    {/* 「提高一档」浮层（0.109.0）：只做一件事——把**全局**单回合步数上限往上挪一档。
        写的是所有会话的默认，所以正文必须先说清生效边界（下一轮生效、正在跑的那一轮不变），
        再让人点确认：这是这一页唯一会影响「别的会话」的操作，含糊一句就会有人以为只改了这条任务。 */}
    {raise && steps !== null && createPortal(<div className="schedules-rescue-overlay schedules-raise-overlay">
      <div
        className="schedules-rescue schedules-raise-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="schedule-raise-title"
        data-raise-steps-dialog=""
        tabIndex={-1}
        ref={raiseDialog}
      >
        <header className="schedules-rescue-head">
          <h2 id="schedule-raise-title">把单回合步数上限提高一档</h2>
          <button
            type="button"
            className="schedules-rescue-close"
            data-raise-steps-close=""
            aria-label="关闭步数上限浮层"
            title="关闭（Esc）"
            onClick={() => { if (!raise.busy) setRaise(null); }}
          ><X size={15} aria-hidden="true"/></button>
        </header>

        <div className="schedules-rescue-body">
          {/* 一行就把「从几到几」说完：两个数字之间用箭头，别让人在两段小字里自己拼。 */}
          <p className="schedules-rescue-detail" data-raise-steps-change="">{`现在 ${steps} 步 → ${raise.next} 步`}</p>
          <p className="schedules-rescue-detail">所有会话的下一轮都生效；已经在跑的那一轮不变。</p>
          {raise.error && <p className="schedules-rescue-error is-action" data-raise-steps-error="" role="alert">
            {raise.error}
          </p>}
        </div>

        <footer className="schedules-rescue-actions">
          <button
            type="button"
            className="button primary"
            data-raise-steps-confirm=""
            disabled={raise.busy}
            onClick={() => void confirmRaise()}
          >{raise.busy ? '正在保存…' : `确认提到 ${raise.next} 步`}</button>
          <button
            type="button"
            className="button secondary"
            data-raise-steps-cancel=""
            onClick={() => setRaise(null)}
          >取消</button>
        </footer>
      </div>
    </div>, document.body)}
  </section>;
}