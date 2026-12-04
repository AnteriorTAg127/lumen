/** 技能页：左边磁盘清单，右边编辑器（新建草稿或已有技能）。 */
import { Check, CircleAlert, Filter, Plus, Search, Wand2, X } from 'lucide-react';
import { useCallback, useEffect, useRef, useState } from 'react';
import { Modal } from '../../components/Modal';
import { api } from '../../lib/api';
import type { Json, Session, SkillDetail, SkillSummary, SkillUsageGap, SkillUsageRow, SkillUsageSummary } from '../../lib/types';
import { SkillDrafts } from './SkillDrafts';
import { SkillEditor } from './SkillEditor';
import { SkillSearch } from './SkillSearch';
import {
  EMPTY_DRAFT, SKILL_TEMPLATES, seedFrom, sizeText, skillError, updatedText, type SkillDraft, type SkillTemplate,
} from './skillMeta';
import './skills.css';

interface Notice { message: string; error?: boolean }

/**
 * 台账窗口的三档：后端收 1–365，界面只给这三颗——再细就不是「看一眼」而是报表了。
 *
 * 文案里的「N 天」一律跟着**回包的 `days`**（`usage.days`）走，不另有第二份字符串：
 * 一旦某处写死「7 天」，切到 30 天时那行字就会和表格标题互相打脸。
 */
const USAGE_DAY_STEPS = [1, 7, 30] as const;
/** 缺省档（后端缺省也是 7）：URL 没写 `usageDays`、或写了个非法值时落在这里。 */
const USAGE_DAYS = 7;

/**
 * 「加进会话白名单」浮层的上限（0.93.0）：最多列 20 个会话。
 *
 * 这个浮层问的是「放进哪个」，答案永远是最近动过的那几个。再多就不是挑选而是检索了，
 * 而这里刻意没有搜索框（真要在几十个会话里找，去会话列表页更快）。
 */
const WHITELIST_SESSIONS_MAX = 20;

/**
 * 浮层顶上那句说明。三件事一次说完：加进去会发生什么（下一轮进提示词）、
 * 空白是什么意思（不限）、以及为什么这事值得手动点一下（显式收窄）。
 *
 * 写在这里而不是 JSX 里：e2e 要逐字对这句话，字符串只留一处。
 */
const WHITELIST_NOTE = '加进白名单后，下一轮对话它会出现在提示词里；空白的白名单等于不限，所以这是显式收窄。';

/**
 * 读 `session.meta.skills`。
 *
 * `meta` 是 `Json`（对象、数组、null 都可能），所以这里不能直接 `meta.skills`：
 * 拿到一个数组或字符串时点 `.skills` 在旧浏览器是 undefined、在新的是 undefined 也一样，
 * 但 `Array.isArray` 这一道是必须的——后端允许 `meta` 被别的东西写坏（500 都有人为它写过）。
 * 名字只认非空字符串：`skills: [""]` 这种脏值不该让「已在白名单」说谎。
 */
function whitelistOfSession(meta: Json | undefined): string[] {
  if (!meta || typeof meta !== 'object' || Array.isArray(meta)) return [];
  const raw = (meta as Record<string, Json>).skills;
  if (!Array.isArray(raw)) return [];
  return raw.filter((name): name is string => typeof name === 'string' && name.trim().length > 0);
}

/**
 * 并集，不是替换（0.93.0 最容易错的一行）。
 *
 * `PATCH /api/sessions/{id}` 收的 `skills` 是**整个数组**：直接传 `[name]` 会把这个会话
 * 既有的白名单一次性抹掉（它本来可能是 5 条）。「加一条」必须先把旧的全带上，
 * 去重之后再整份交回去——否则用户点一下「加进会话」，另外四条技能就从那个会话里消失了，
 * 而且是静默消失（PATCH 成功、toast 还说「已加进」）。
 */
function withWhitelisted(name: string, skills: readonly string[]): string[] {
  return [...new Set([...skills, name])];
}

/** `updatedAt` 排序用的时间戳：解析不出来的排到最后（不用 `NaN` 参与比较，否则顺序随实现漂）。 */
function updatedStamp(session: Session): number {
  const value = Date.parse(session.updatedAt);
  return Number.isFinite(value) ? value : 0;
}

/**
 * 台账窗口记在 URL 上：`?usageDays=30`。
 *
 * 为什么用 URL 而不是 localStorage：
 * - 这一档是**这一次查看**的口径，不是永久偏好。刷新要跟手（同一个地址刷出来还是 30 天），
 *   但「我今天想看 30 天」不该变成「我这台机器以后都按 30 天算」——后者会在某天有人发现
 *   台账数字对不上时找不到原因（口径被一个星期前的自己改过，而界面上没有任何痕迹）。
 * - URL 是可以被看见、被贴出去的：同一个链接在别人浏览器里是同一份数字，也才**断言得了**
 *   （e2e 只能验能观察的东西）。localStorage 里的偏好对截图和联调都是隐形的。
 * - 分享/收藏/重放演练都只是一条地址；localStorage 还要求同源同浏览器，跨设备直接失效。
 *
 * 非法值（`2`、`abc`、空串）一律回落 7：不认得的档位没有对应的按钮可点亮，
 * 装作接受了它只会让「当前是哪一档」在 URL 和 chip 之间说不一致。
 */
function readUsageDays(): number {
  const raw = new URLSearchParams(window.location.search).get('usageDays');
  const parsed = raw === null ? Number.NaN : Number(raw);
  return (USAGE_DAY_STEPS as readonly number[]).includes(parsed) ? parsed : USAGE_DAYS;
}

/**
 * 写回 URL：`replaceState` 而不是 `pushState`——切档只是换口径，不是换页面，
 * 后退键不该在几档之间来回跳（那会让「后退」看起来像坏掉了）。
 *
 * 只改 `usageDays`、别的查询参数原样带走：`?demo=1` 这类模式开关必须活过切档，
 * 否则点一下 30 天就从演示数据掉回真实例，屏幕上那张表凭空换了内容。
 */
function writeUsageDays(days: number): void {
  const url = new URL(window.location.href);
  url.searchParams.set('usageDays', String(days));
  window.history.replaceState(window.history.state, '', `${url.pathname}${url.search}${url.hash}`);
}

/**
 * 「只看没被用过的」（0.91.0）也记在 URL 上：`?idleOnly=1`。
 *
 * 和 `usageDays` 同一套理由（见上）：这是**这一次查看**的口径，不是永久偏好；
 * 而且只有写进地址栏，e2e 和截图才验得了「开关真的生效了」。
 *
 * 只认 `1`：`0` / `true` / 空串 / 拼错的值一律当**关**。反过来的写法（「不等于 0 就算开」）
 * 会把一个手抖的地址变成「清单被筛成空的、而屏幕上没有任何东西解释为什么」。
 *
 * 两个参数互不覆盖：各自 `URLSearchParams` 读写、其余参数原样带走，所以
 * `?usageDays=30&idleOnly=1&demo=1` 这种组合可以同时成立、也经得起切档。
 */
function readIdleOnly(): boolean {
  return new URLSearchParams(window.location.search).get('idleOnly') === '1';
}

function writeIdleOnly(on: boolean): void {
  const url = new URL(window.location.href);
  if (on) url.searchParams.set('idleOnly', '1');
  else url.searchParams.delete('idleOnly');
  window.history.replaceState(window.history.state, '', `${url.pathname}${url.search}${url.hash}`);
}

/**
 * 深链（0.92.0）：`?skill=<name>&focus=description` 是「这条技能没被用过 → 去修它的描述」那条地址。
 *
 * 为什么非要一条地址：诊断在页面这一头（左栏的冷标记、台账里没人用的那几行），能修的地方在另一头
 * （右栏编辑器里的描述框）。中间那三步——选中、等详情、把光标放进描述框——只靠人手重复，
 * 既不能贴给别人，也没法被断言。带 `focus` 的地址把这三步压成一次点击。
 *
 * `focus` 只认 `description`：别的值一律当「没要求焦点」。看不懂的指令照做才是编造。
 */
function readSkillParam(): string | undefined {
  const raw = new URLSearchParams(window.location.search).get('skill');
  return raw && raw.trim() ? raw.trim() : undefined;
}

function readFocusDescription(): boolean {
  return new URLSearchParams(window.location.search).get('focus') === 'description';
}

/**
 * 深链地址：`skill` + `focus=description`，**其余查询参数原样带走**（`?demo=1`、`?usageDays=30`、
 * `?idleOnly=1`）。理由和 `writeUsageDays` 一样：一次「去修」不该顺手把演示模式或台账口径改掉——
 * 那样点进去看到的会是一条不存在的技能，或者一块换了口径的账。
 */
function skillFixHref(name: string): string {
  const url = new URL(window.location.href);
  url.searchParams.set('skill', name);
  url.searchParams.set('focus', 'description');
  return `${url.pathname}${url.search}${url.hash}`;
}

/** 每股最多摊几个名字：两组各 3 个，合计 6 —— 再多就把这一条变成报表，点进左栏看。 */
const REVIEW_GROUP_MAX = 3;
/**
 * 薄视图一页取几颗：「只看描述短」开启时整条名单按页取，按钮点一次往后翻一页。
 *
 * 为什么筛选态不再按每组 8 颗收口：薄缺口本来就是块状的——同一个（写坏了的）描述风格一次
 * 污染好几条，而组内只摊 8 颗、剩下的收成一行「还有 N 条」，第 9 颗之后永远轮不到人看。
 * 0.86.0 起那行字变成按钮：只要服务端说还有（`hasMore`），就继续往后取，一页页翻完。
 * 为什么是 50：和后端薄视图的缺省页大小同一个数，按钮上的「再取 50」与实际发出的
 * `limit=50` 逐字对得上——文案不许比请求更慷慨。
 */
const REVIEW_PAGE = 50;

/**
 * 复盘条里的一颗名字：`name(gap)`，点了走和左栏同一个 `select`。
 *
 * 为什么 `gap` 只放在 chip 上、不放进标题：标题里已经有整组的全量个数
 * （`totals.newcomers` / `totals.gaps - totals.newcomers`），名字只是「先看哪几个」。
 *
 * 描述太短（后端 `thinDescription`）的那几条：文案不改（`name(gap)` 仍是 chip 的身份，
 * e2e 与「左栏同一技能」的对照都靠它），只在后面挂一个小后缀。后缀是「已知原因」，
 * 不是第二条统计：个数就藏在组标题右侧那句提示里，chip 上不再重复数字。
 */
function reviewChip(gap: SkillUsageGap, onPick: (name: string) => void): JSX.Element {
  const thin = gap.thinDescription === true;
  return <button key={gap.skill} type="button" className="skill-review-chip"
    data-skill-gap={gap.skill}
    // 只有薄的才有这个属性：e2e 用它数「渲染出来的薄 chip」，没有属性的就是普通的。
    data-skill-gap-thin={thin ? '1' : undefined}
    title={thin
      ? `挑中 ${gap.picked} · 读 ${gap.read} · 描述太短，改一句话可能就有人读了`
      : `挑中 ${gap.picked} · 读 ${gap.read}`}
    onClick={() => onPick(gap.skill)}>
    {gap.skill}({gap.gap})
    {thin && <span className="skill-review-thin-mark">描述短</span>}
  </button>;
}

/**
 * 把新取的一页并进当前薄视图：**追加**，不是替换。
 *
 * 替换会把第 1 页的 50 颗直接抹掉（屏幕上正读着的名字凭空消失），
 * 而「取下一页」的语义是「在已有的后面再添几条」——所以 `gaps` 拼起来、
 * 按技能名去重（服务端分页边界如果因为并发写入漂了，宁可少一颗也不重复渲染同一颗）。
 *
 * 分页三件套（`matched` / `hasMore` / `limit` / `offset`）一律取**新那一页的回显**：
 * 它们描述的是「服务端视角下这一屏还能翻多远」，旧的 `offset` 已经过期了。
 * 反过来 `totals` / `items` / `since` 保留旧的：契约里它们不随分页变，翻页途中
 * 标题上的分母与左栏的标注也不该跳——真变了说明那一屏已经不可信，那种情况要整份重取。
 */
function mergeUsagePage(current: SkillUsageSummary, next: SkillUsageSummary): SkillUsageSummary {
  const seen = new Set(current.gaps.map(gap => gap.skill));
  return {
    ...next,
    gaps: [...current.gaps, ...next.gaps.filter(gap => !seen.has(gap.skill))],
    totals: current.totals,
    items: current.items,
    since: current.since,
  };
}

/**
 * 清单里那行小字：有用过就报三个计数，完全没用过就直说。
 *
 * 没被用过的技能在后端 items 里不出现，所以「查不到」= 没被用上，
 * 不显示「挑中 0 · 检索 0 · 读 0」那种看着像有数据的写法。
 *
 * 「挡掉」只在这一行真的被挡过（`blocked > 0`）时才追加：它是**少数行**才有的事，
 * 每行都挂一句「挡掉 0」会把这条本来就窄的小字推成两截（窄屏只能省略号截掉后半段，
 * 等于白写）。旧后端没有 `blocked` 字段 → 按 0 处理，整段不出现，与「从没挡过」同形。
 *
 * 前缀的「N 天」取**这一份数据的 `days`**（服务端回显的窗口），不是选中的档位：
 * 切档那一两秒里表格还是上一档的账，把它标成「30 天」就是拿 7 天的数字冒充 30 天的结论；
 * 回包一到 `usage.days` 就变了，这行字跟着变，没有任何一处写死。
 */
function usageText(usage: SkillUsageSummary, row: SkillUsageRow | undefined): string {
  if (!row) return `${usage.days} 天：没被用上`;
  const blocked = row.blocked ?? 0;
  return `${usage.days} 天：挑中 ${row.picked} · 检索 ${row.searched} · 读 ${row.read}`
    + (blocked > 0 ? ` · 挡掉 ${blocked}` : '');
}

export function SkillsPage(): JSX.Element {
  const [items, setItems] = useState<SkillSummary[]>([]);
  const [totals, setTotals] = useState({ total: 0, enabled: 0 });
  const [knownNames, setKnownNames] = useState<string[]>([]);
  const [root, setRoot] = useState('');
  const [query, setQuery] = useState('');
  const [enabledOnly, setEnabledOnly] = useState(false);
  const [loading, setLoading] = useState(true);
  const [reloadKey, setReloadKey] = useState(0);
  // 编辑器按 key 重挂载才会重读 detail；候选采纳会换掉同一技能的正文，
  // 只 setDetail 不动 key 的话，编辑器里留着的还是采纳前的旧基线（保存就写回去了）。
  const [detailEpoch, setDetailEpoch] = useState(0);
  // 深链（0.92.0）：`?skill=<name>` 从**首屏**就选中它，不等清单回来。否则第一帧会先画出空态、
  // 再跳到目标，而且清单被搜索/「只看启用」挡住时，兜底会把它顶成第一项（见下面那段 effect）。
  const [selected, setSelected] = useState<string | undefined>(readSkillParam);
  const [detail, setDetail] = useState<SkillDetail>();
  const [detailLoading, setDetailLoading] = useState(false);
  // 「没有这个技能」（0.92.0）：深链里的名字在技能库里查不到时记住它。右栏要靠这个名字说一句
  // 「地址写错了」，而不是回落到「没有匹配的技能」——后者听起来像筛选结果，会把用户引向清空搜索。
  const [missing, setMissing] = useState<string>();
  // 详情的读取要等清单先回来一次：知道名字在不在，才不会为一个不存在的名字发一次注定 404 的请求
  // （404 在浏览器控制台里是**错误**，于是「地址写错了」会以「页面坏了」的样子出现）。
  const [namesReady, setNamesReady] = useState(false);
  const [creating, setCreating] = useState(false);
  const [seed, setSeed] = useState<SkillDraft>();
  const [toggling, setToggling] = useState(false);
  const [pendingDelete, setPendingDelete] = useState<string>();
  const [deleting, setDeleting] = useState(false);
  const [toast, setToast] = useState<Notice>();
  const [usage, setUsage] = useState<SkillUsageSummary>();
  // 台账窗口档位（1 / 7 / 30）：初值从 URL 读，切档写回 URL 再重拉（写法见 `readUsageDays`）。
  const [usageDays, setUsageDays] = useState<number>(readUsageDays);
  // 切档期间：旧数据留在屏幕上、三颗 chip 一起 disabled；失败时旧数据仍留着，旁边补一行原因。
  const [usageLoading, setUsageLoading] = useState(false);
  const [usageError, setUsageError] = useState<string>();
  // 左栏「只看没被用过的」（0.91.0）：初值从 URL 读，拨一下写回 URL（写法见 `readIdleOnly`）。
  // 它只过滤左栏清单，不动台账表与复盘条——那两块答的是「用过的账怎么记的」，不是「谁还没轮到」。
  const [idleOnly, setIdleOnly] = useState<boolean>(readIdleOnly);
  // 薄视图（复盘条上「只看描述短」开启时渲染的那份）：懒加载一页就缓存，
  // 来回切开关不重复请求，也不会在响应回来之前把整块闪成空的。
  const [thinOnly, setThinOnly] = useState(false);
  const [usageThin, setUsageThin] = useState<SkillUsageSummary>();
  // 翻页的三态：正在取（按钮 disabled）、取失败了（按钮恢复 + 一行原因）、以及「关筛选后作废在飞请求」
  // 用的 epoch（`thinEpoch`）——`setState` 是异步的，光看 `thinOnly` 判不出来这是不是上一轮的回包。
  const [usagePaging, setUsagePaging] = useState(false);
  const [usagePageError, setUsagePageError] = useState<string>();
  const thinRequest = useRef<Promise<void>>();
  const thinEpoch = useRef(0);
  // 台账那次 effect 里要读「薄视图开没开」，但不能把 `thinOnly` 塞进依赖（否则拨一下开关就重拉全量）。
  // 用 ref 转手：状态仍是唯一真相，effect 读到的是最近一次渲染提交后的值。
  const thinOnlyRef = useRef(false);
  // 深链的目标名字：「这条地址指向谁」的唯一真相。「落到第一项」那条兜底靠它豁免，
  // 右栏的缺失判定也靠它——名字变了才算换了一条地址。
  const deepSkill = useRef<string | undefined>(readSkillParam());
  // 焦点只送一次（0.92.0）：记住已经送过的名字，`<name>` 或 `focus` 变了才允许再送。
  // 用 ref 而不是 state：送完不该再触发渲染（多一轮渲染正是「光标被拽回描述框」的成因）。
  const focusedSkill = useRef<string | undefined>(undefined);
  // 描述框的 DOM 从编辑器转手过来：`SkillEditor` 只管把 ref 挂到 input 上，
  // 「什么时候该抢焦点」这件事留在页面这一层，因为它才认识地址里的名字。
  const descInput = useRef<HTMLInputElement>(null);
  // 深链要求把焦点放进描述框时，目标名字在这里；`focus` 不是 `description` 就一直是 undefined。
  const [focusTarget, setFocusTarget] = useState<string | undefined>(() => (readFocusDescription() ? readSkillParam() : undefined));
  // 已知名字的镜像 + 清单那次请求失败没失败：详情 effect 只在这个 effect 之后才能判「有没有这个技能」。
  const namesRef = useRef<string[]>([]);
  const namesFailed = useRef(false);
  const toastTimer = useRef<number>();

  // ---- 加进会话白名单（0.93.0）----------------------------------------------
  // 浮层对着**一条技能**：目标是技能名，不是会话——因为入口挂在技能那一行上
  // （左栏冷技能行、台账里没人用的行），点的是「这条技能想进谁家」。
  const [whitelistTarget, setWhitelistTarget] = useState<string>();
  // `undefined` = 还在读（浮层里显示「正在读会话…」）；`[]` = 读到了、一条都没有。
  // 这两种状态必须分开：都画成空列表的话，一个 200ms 的等待会先说「还没有会话」再说实话。
  const [whitelistSessions, setWhitelistSessions] = useState<Session[]>();
  const [whitelistError, setWhitelistError] = useState<string>();
  // 正在写的那条会话 id（灰掉整张列表，但不关浮层）：`undefined` = 没在写。
  const [whitelistBusy, setWhitelistBusy] = useState<string>();
  // 打开时把触发那颗按钮记下来。存 DOM 节点而不是技能名：同一条技能在左栏和台账里
  // 各有一颗入口，按名字找回去会把焦点丢进另一块屏（而用户刚点的是这一颗）。
  const whitelistTrigger = useRef<HTMLButtonElement | null>(null);
  const whitelistOpen = whitelistTarget !== undefined;
  // 上一帧开着没有：用来区分「刚关掉」和「一直是关的」（后者不该在挂载时抢任何焦点）。
  const whitelistWasOpen = useRef(false);
  // 在飞请求的 epoch：连点两条技能时，先发的那次回包不该盖住后发的那份清单。
  const whitelistRequest = useRef(0);

  const notify = useCallback((message: string, error?: boolean) => {
    setToast({ message, error });
    window.clearTimeout(toastTimer.current);
    toastTimer.current = window.setTimeout(() => setToast(undefined), error ? 9000 : 5000);
  }, []);
  useEffect(() => () => window.clearTimeout(toastTimer.current), []);

  /**
   * 关掉浮层时把焦点还给开着它的那颗按钮（0.93.0）。
   *
   * 为什么是 ref + effect，而不是 `requestAnimationFrame`：0.92.0 在这个页面上踩过一次——
   * rAF 那一帧跑在 effect **之后**，两个「还焦点」的时机各赢一次，光标最后落在一个
   * 已经卸掉的节点上（= 焦点掉到 body，Tab 键要从页头重新走）。这里只在「上一帧开着、
   * 这一帧关了」这个**明确的状态切换**上还一次焦点，依赖不变就不跑，结构上抢不起来。
   *
   * `isConnected` 那道：台账/左栏都会因为保存或重新加载而重排，触发按钮有可能已经不在了
   * （比如刚把技能加进唯一一个会话、所在行被下一次渲染换掉）。对着一个脱钩节点 `focus()`
   * 什么也不会发生，但会让人误以为「还焦点」成功过——所以先问一句，问过就不管了。
   */
  useEffect(() => {
    if (whitelistWasOpen.current && !whitelistOpen) {
      const trigger = whitelistTrigger.current;
      whitelistTrigger.current = null;
      if (trigger?.isConnected) trigger.focus({ preventScroll: true });
    }
    whitelistWasOpen.current = whitelistOpen;
  }, [whitelistOpen]);

  /**
   * Escape 收起浮层。
   *
   * capture 阶段收、并且 `preventDefault` + `stopPropagation`：页面别处（编辑器、搜索框）
   * 也听 Escape，让同一下按键既关浮层又清搜索框，用户会以为自己按了两下。
   */
  useEffect(() => {
    if (!whitelistOpen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      event.preventDefault();
      event.stopPropagation();
      setWhitelistTarget(undefined);
    };
    document.addEventListener('keydown', onKeyDown, true);
    return () => document.removeEventListener('keydown', onKeyDown, true);
  }, [whitelistOpen]);

  // 全量清单：顶部的总数/启用数，以及新建时的重名检查，都不受搜索与筛选影响。
  useEffect(() => {
    let live = true;
    api.listSkills().then(result => {
      if (!live) return;
      setTotals({ total: result.items.length, enabled: result.items.filter(item => item.enabled).length });
      setKnownNames(result.items.map(item => item.name));
      namesRef.current = result.items.map(item => item.name);
      setRoot(result.root);
    }).catch(reason => {
      if (!live) return;
      // 清单失败 = 「技能库到底有什么」这件事没有答案：把 `namesFailed` 立起来，
      // 详情才好**跳过**「名字不在库里」那条判定，直接去读（读失败会自己报原因），
      // 而不是把一个可能存在的技能说成「没有这个技能」。
      namesFailed.current = true;
      notify(skillError(reason), true);
    }).finally(() => { if (live) setNamesReady(true); });
    return () => { live = false; };
  }, [reloadKey, notify]);

  // 过滤后的清单：query / enabledOnly 走服务端参数，输入停顿 220ms 再发。
  useEffect(() => {
    let live = true;
    const timer = window.setTimeout(() => {
      setLoading(true);
      api.listSkills({ query: query.trim() || undefined, enabledOnly })
        .then(result => { if (live) setItems(result.items); })
        .catch(reason => { if (live) notify(skillError(reason), true); })
        .finally(() => { if (live) setLoading(false); });
    }, query.trim() ? 220 : 0);
    return () => { live = false; window.clearTimeout(timer); };
  }, [query, enabledOnly, reloadKey, notify]);

  // 使用台账：跟着 `usageDays`（1 / 7 / 30）走，切档就重拉一次。
  // 失败静默到「一行小字」而不是 toast：拿不到就当这几行没有——不挡列表、不弹窗，
  // 旧后端返回 404 也不该让页面变残。
  //
  // 切档期间**不清空** `usage`：屏幕上留着上一档的账，等新回包整份换掉。先抹成空表，
  // 用户会以为「这 30 天什么都没发生」，而实际只是还在路上；失败时也保留旧数据——
  // 退回上一档的账比一张空表更接近真相，旁边那行 `.skills-usage-error` 说明「这一档没取到」。
  useEffect(() => {
    let live = true;
    setUsageLoading(true);
    setUsageError(undefined);
    // 换窗口 = 之前翻页攒出来的薄视图整摞作废：它的 `offset` 是按上一档的名单累积的，
    // 30 天的第 51 条和 7 天的第 51 条不是同一条——拿旧前缀续新窗口，翻出来的是一锅杂拌。
    const epoch = thinEpoch.current + 1;
    thinEpoch.current = epoch;
    setUsageThin(undefined);
    setUsagePaging(false);
    setUsagePageError(undefined);
    // `offset: 0` 显式发出去：第一页就是「从头取」，请求 URL 里看得见，翻页前后两趟也直接可比。
    api.skillUsage({ days: usageDays, thinOnly: false, offset: 0 })
      .then(result => {
        if (!live) return;
        setUsage(result);
        // 薄视图开着就顺手重取它的第 1 页（窗口变了，缓存的薄名单也过期了）。
        if (!thinOnlyRef.current) return;
        return api.skillUsage({ days: usageDays, thinOnly: true, limit: REVIEW_PAGE, offset: 0 })
          .then(thin => { if (live && epoch === thinEpoch.current) setUsageThin(thin); });
      })
      .catch(reason => { if (live) setUsageError(skillError(reason)); })
      .finally(() => { if (live) setUsageLoading(false); });
    return () => { live = false; };
  }, [usageDays]);

  // 薄视图开关的 ref 镜像：只在提交后同步，effect 里读到的一定是当前这一档的状态。
  useEffect(() => { thinOnlyRef.current = thinOnly; }, [thinOnly]);

  /** 切档：先写 URL 再改状态——地址栏与 chip 在同一个事件里一起变，没有「先亮按钮后改地址」的空窗。 */
  function switchUsageDays(next: number): void {
    if (next === usageDays) return;
    writeUsageDays(next);
    setUsageDays(next);
  }

  /**
   * 「只看没被用过的」开关：同样先写 URL 再改状态（关掉时把参数**删掉**而不是写成 0，
   * 免得地址栏里留一句「idleOnly=0」让人以为它是个有意义的口径）。
   */
  function toggleIdleOnly(): void {
    const next = !idleOnly;
    writeIdleOnly(next);
    setIdleOnly(next);
  }

  /**
   * 复盘条的「只看描述短」开关。
   *
   * 为什么要多拉一次而不是前端筛 `usage.gaps`：复盘名单被 20 条截断，
   * 薄缺口恰恰容易落在截断之外（gap 小的那些）。前端筛只能看到「已经在手里的几颗」，
   * 于是这个开关就退化成一个没用的高亮；只有把 `thinOnly=1` 交给服务端，
   * 才是「先筛薄条、再截断」，第 4 颗之后那些薄缺口才第一次出现在页面上。
   *
   * 关闭时切回已有的全量 `usage`：全量那份一直在内存里（初始那次请求拿的），
   * 没有理由为了「回到不看筛选」再拉一趟。
   *
   * 分页（0.86.0）：薄视图现在是**有状态的一摞页**（`usageThin.gaps` = 已经翻到的那几页拼起来的）。
   * 关筛选时把这一摞连同「正在取 / 取失败」一起清掉——理由见下面那段注释。
   */
  async function toggleThinOnly(): Promise<void> {
    if (thinOnly) {
      // 关筛选 = 回到「只取一次的全量视图」。薄视图那份是分页攒出来的，留着它只会让下次
      // 「只看描述短」从一个不再是第一页的 offset 接着翻（按钮上写着「还有 N 条」，N 却是上一轮
      // 剩下的），也可能把上一轮翻到一半的失败状态带回来。所以连 epoch 一起作废：
      // 在飞的那一页回包时 epoch 已经变了，直接丢掉，不会在关掉以后又把旧页写回去。
      thinEpoch.current += 1;
      setThinOnly(false);
      setUsageThin(undefined);
      setUsagePaging(false);
      setUsagePageError(undefined);
      return;
    }
    setThinOnly(true);
    if (usageThin || thinRequest.current) return;
    const epoch = thinEpoch.current;
    thinRequest.current = api.skillUsage({ days: usageDays, thinOnly: true, limit: REVIEW_PAGE, offset: 0 })
      .then(result => { if (epoch === thinEpoch.current) setUsageThin(result); })
      .catch(reason => {
        // 拉不到薄视图就把开关拨回去：宁可回到全量，也不留一个「亮着但没有数据」的按钮。
        if (epoch !== thinEpoch.current) return;
        setThinOnly(false);
        notify(skillError(reason), true);
      })
      .finally(() => { thinRequest.current = undefined; });
  }

  /**
   * 「还有 N 条 · 再取 50」：把下一页拼到已经渲染的那几颗后面。
   *
   * `offset` 取**已加载条数**（`usageThin.gaps.length`），不是「已渲染条数」：
   * 筛选态下两块名单都全量渲染了，两个数此时相等；但用 `gaps.length` 更稳——它只依赖
   * 「服务端给过我几条」，不依赖渲染逻辑（哪天再给某组加个收口语，翻页也不会跳条）。
   *
   * 失败不清空：已渲染的 50 颗留在原地，只把按钮恢复可点、旁边补一行原因。
   * 「取下一页失败」是**增量的失败**，不是「这一屏作废」——把看得见的东西撤掉，
   * 等于用一次网络抖动惩罚用户已经读到的内容。
   */
  async function loadMoreGaps(): Promise<void> {
    const current = usageThin;
    if (!current || usagePaging) return;
    const epoch = thinEpoch.current;
    setUsagePaging(true);
    setUsagePageError(undefined);
    try {
      const next = await api.skillUsage({
        days: usageDays, thinOnly: true, limit: REVIEW_PAGE, offset: current.gaps.length,
      });
      if (epoch !== thinEpoch.current) return;
      setUsageThin(previous => previous ? mergeUsagePage(previous, next) : next);
    } catch (reason) {
      if (epoch === thinEpoch.current) setUsagePageError(skillError(reason));
    } finally {
      if (epoch === thinEpoch.current) setUsagePaging(false);
    }
  }

  // 当前选中被筛掉或删掉时，落到列表第一项。
  //
  // 深链目标例外（0.92.0）：它被搜索框或「只看启用」挡住时也要留着。右栏答的是「地址里点名的这条」，
  // 左栏清单只是一个筛过的视图——把维修对象悄悄换成别的技能，是这个页面最不该做的事。
  useEffect(() => {
    if (creating) return;
    if (selected && (items.some(item => item.name === selected) || selected === deepSkill.current)) return;
    setSelected(items[0]?.name);
  }, [items, creating, selected]);

  // 详情按需读取：清单里只有摘要，正文和 frontmatter 要看 SKILL.md 全文。
  //
  // 三件事按顺序发生（0.92.0）：
  // 1. 先等清单回来一次（`namesReady`）——清单是「技能库里有什么」的唯一权威；
  // 2. 深链点名的技能不在库里，就**不发请求**、直接给「没有这个技能」：发出去只会换回一条 404，
  //    而 404 在浏览器控制台里是一条错误，于是「地址写错了」会以「页面坏了」的样子出现；
  // 3. 其余情况照旧读详请。名字匹配只对深链目标做——自己刚保存/采纳出来的技能还没进
  //    `namesRef`（清单要等 `reloadKey` 才重拉），拿旧清单去判会把它误判成缺失。
  useEffect(() => {
    if (creating || !selected) {
      setDetail(undefined);
      setMissing(undefined);
      setDetailLoading(false);
      return;
    }
    if (!namesReady) {
      // 右栏这时该显示骨架而不是空态：名字已经有了，只是还不知道它在不在库里。
      setDetailLoading(true);
      return;
    }
    if (!namesFailed.current && deepSkill.current === selected && !namesRef.current.includes(selected)) {
      setDetail(undefined);
      setMissing(selected);
      setDetailLoading(false);
      return;
    }
    let live = true;
    setDetailLoading(true);
    api.readSkill(selected)
      .then(result => { if (live) { setDetail(result); setMissing(undefined); } })
      .catch(reason => {
        if (!live) return;
        setDetail(undefined);
        setMissing(selected);
        notify(skillError(reason), true);
      })
      .finally(() => { if (live) setDetailLoading(false); });
    return () => { live = false; };
  }, [selected, creating, namesReady, notify]);

  /**
   * 深链的焦点（0.92.0）：详情真的挂上来之后再送，而且**只送一次**。
   *
   * 为什么是 effect + ref，不是 `requestAnimationFrame`：详情/弹窗卸载时会「还焦点」给别处，
   * rAF 的那一帧抢不过它——用户会看到光标落进描述框、随即被拽走（这个坑已经踩过一次）。
   * effect 在提交之后按依赖重跑，`focusedSkill` 记住送过的名字，于是「点完别处又被拽回」在结构上
   * 不可能发生：依赖没变，它就不再跑。
   *
   * 什么时候允许再送：`focusTarget` 换成**另一个名字**（从另一条冷技能点进来）。同一个名字就一直是
   * 「送过了」——同一条地址刷新、保存后重读详情，都不该二次抢焦点。
   *
   * `block: 'center'` 而不是 `start`：描述框在长表单的中段，滚到顶端会被页头/提示条压住，
   * 只看得到半行；居中之后「补一句什么时候该用」这句话和光标在同一屏里。
   */
  useEffect(() => {
    if (!focusTarget) return;
    if (!detail || detail.summary.name !== focusTarget) return;
    if (focusedSkill.current === focusTarget) return;
    focusedSkill.current = focusTarget;
    const input = descInput.current;
    if (!input) return;
    // 先聚焦再滚动：`focus()` 默认会把元素滚进视口（那一滚是 `nearest`，位置不可控），
    // 用 `preventScroll` 压住它，位置只由下面这次的 `center` 决定。
    input.focus({ preventScroll: true });
    input.scrollIntoView({ block: 'center' });
  }, [focusTarget, detail]);

  function startCreate(template?: SkillTemplate): void {
    setCreating(true);
    setSelected(undefined);
    setDetail(undefined);
    setSeed(template ? seedFrom(template) : { ...EMPTY_DRAFT });
  }

  function select(name: string): void {
    setCreating(false);
    setSeed(undefined);
    setSelected(name);
    // 换了对象，「没有这个技能」那句话就该收回：它还挂在上一轮地址上。
    setMissing(undefined);
    // SkillEditor 只在挂载时读一次 detail（key 是「名字:重读轮次」）。换技能时若把上一条详情
    // 留着，它会先被 key 重挂载成「新名字 + 上一条正文」，等新详情回来 key 又没变、也不重挂，
    // 于是右侧一直停在上一条的正文上。先摘掉旧详情，让下面的详情请求把新的挂回来。
    if (name !== selected) {
      setDetail(undefined);
      setDetailLoading(true);
    }
  }

  /**
   * 「去修这条技能」（0.92.0）：把地址换成深链，再在同一个事件里把选中与焦点目标改过去。
   *
   * 有两份地址，为什么两份都要动：
   * - 地址栏：可复制、可贴给别人、可按后退键回到「诊断」那张视图。用 `pushState` 而不是
   *   `replaceState`——这是一次「去哪儿」，不是「同一个视图换个口径」（那种才用 replace，见 `writeUsageDays`）。
   * - 状态：`<a href>` 的同页点击已经被 `preventDefault` 接住，靠 React 状态换选中；
   *   地址栏那一份只是给「复制链接 / 中键新开」用的，两者必须一致，否则刷新一下看到的又是另一条技能。
   *
   * `deepSkill` 也一起改：它决定右栏「没有这个技能」的判定，以及左栏那条兜底要不要豁免这次选中。
   */
  function openFix(name: string): void {
    deepSkill.current = name;
    window.history.pushState(window.history.state, '', skillFixHref(name));
    setFocusTarget(name);
    select(name);
  }

  /**
   * 打开「把这个技能加进会话白名单」浮层（0.93.0）。
   *
   * 会话清单**每次打开都重读**：刚在别处新建的会话、刚被谁加过白名单的会话，
   * 都只在服务端是新的。缓存一份「上次的会话列表」会让「已在白名单」这句话直接说谎，
   * 而这句话正是这个浮层存在的理由（不然人点下去才发现没变化）。
   *
   * 取清单失败**不关浮层**：浮层已经开着，用户要的是「为什么没得选」。原因写在浮层里，
   * 关掉只剩一个什么都没发生的页面——还得再点两次回到刚才的位置。
   */
  async function openWhitelist(name: string, trigger: HTMLButtonElement | null): Promise<void> {
    whitelistTrigger.current = trigger;
    const epoch = whitelistRequest.current + 1;
    whitelistRequest.current = epoch;
    setWhitelistTarget(name);
    setWhitelistSessions(undefined);
    setWhitelistError(undefined);
    try {
      const list = await api.sessions();
      if (whitelistRequest.current !== epoch) return;
      setWhitelistSessions(list);
    } catch (reason) {
      if (whitelistRequest.current !== epoch) return;
      setWhitelistSessions([]);
      setWhitelistError(skillError(reason));
    }
  }

  /**
   * 把这条技能写进某个会话的白名单（0.93.0）。
   *
   * 两份清单一起合：交回去的 `skills` 是**并集**（见 `withWhitelisted`），
   * 手头这份会话列表也按回包换掉——于是再打开浮层时「已在白名单」立刻是这句话，
   * 不用为了看见自己的动作再刷一次页面（不刷也无所谓：`openWhitelist` 每次都会重读）。
   *
   * 成功就关浮层（并还焦点）；失败留在原地，把原因写进浮层——人刚点的按钮还在那儿，
   * 可以立刻换一个会话再试，或者看清是哪一条不合法。
   */
  async function addToWhitelist(session: Session, name: string): Promise<void> {
    if (whitelistBusy !== undefined) return;
    setWhitelistBusy(session.id);
    setWhitelistError(undefined);
    try {
      const merged = withWhitelisted(name, whitelistOfSession(session.meta));
      const updated = await api.updateSession(session.id, { skills: merged });
      setWhitelistSessions(current => (current ?? []).map(item => (item.id === updated.id ? updated : item)));
      const title = updated.title || session.title;
      setWhitelistTarget(undefined);
      notify(`已加进「${title}」：下一轮对话它就会出现在提示词里`);
    } catch (reason) {
      setWhitelistError(skillError(reason));
    } finally {
      setWhitelistBusy(undefined);
    }
  }

  async function toggle(enabled: boolean): Promise<void> {
    if (!detail) return;
    const name = detail.summary.name;
    setToggling(true);
    try {
      const result = await api.toggleSkill(name, enabled);
      setDetail(result.skill);
      setItems(current => current.map(item => item.name === name ? result.skill.summary : item));
      setTotals(current => ({ ...current, enabled: current.enabled + (enabled ? 1 : -1) }));
      notify(result.notice);
      if (enabledOnly && !enabled) setReloadKey(key => key + 1);
    } catch (reason) {
      notify(skillError(reason), true);
    } finally {
      setToggling(false);
    }
  }

  async function remove(name: string): Promise<void> {
    setDeleting(true);
    try {
      const result = await api.deleteSkill(name);
      setPendingDelete(undefined);
      setDetail(undefined);
      setSelected(undefined);
      setCreating(false);
      setItems(current => current.filter(item => item.name !== name));
      notify(`已删除技能「${result.deleted}」。`);
      setReloadKey(key => key + 1);
    } catch (reason) {
      notify(skillError(reason), true);
    } finally {
      setDeleting(false);
    }
  }

  function saved(next: SkillDetail, notice: string): void {
    setSeed(undefined);
    setCreating(false);
    setSelected(next.summary.name);
    setDetail(next);
    setItems(current => [next.summary, ...current.filter(item => item.name !== next.summary.name)]);
    notify(notice);
    setReloadKey(key => key + 1);
  }

  /**
   * 候选被采纳：技能清单要立刻看见它（不然人点完「采纳」还得刷新一下才信）。
   * toast 由候选面板负责，这里只做清单/计数的合并，再触发一次全量重读对齐总数。
   */
  function promoted(next: SkillDetail): void {
    const name = next.summary.name;
    setCreating(false);
    setSeed(undefined);
    setSelected(name);
    setDetail(next);
    setDetailEpoch(value => value + 1);
    setItems(current => [...current.filter(item => item.name !== name), next.summary]);
    setKnownNames(current => current.includes(name) ? current : [...current, name]);
    setReloadKey(key => key + 1);
  }

  const filtered = query.trim().length > 0 || enabledOnly;
  /**
   * 顶栏那条「N 个描述太短」的数字（0.87.0）：只数**当前清单里** `thinDescription === true` 的条目。
   *
   * 为什么不在这里数字符：判据（`description` trim 后 < 12）只有后端一份（`THIN_DESCRIPTION_CHARS`），
   * 前端再数一遍就成了第二套口径——同一颗技能完全可能「条目上有标记、顶栏不认它」。
   * 不另发请求：清单就是唯一数据源，`items` 已经在手上，多拉一次只会多一个会漂的数字。
   *
   * 空库/筛成空时不渲染（见下面 `items.length > 0` 那道门）：「描述都够长」是个**结论**，
   * 一条技能都没有时它无从得出——「没有技能」不等于「每条描述都合格」，那种时候应该什么都不说。
   */
  const thinCount = items.filter(item => item.thinDescription === true).length;
  const beforeSaved = creating ? `new:${seed?.name ?? 'blank'}` : selected;
  // 台账 items 只含用过的技能：查不到就是「没被用上」，不是数据缺失。
  const usageRows = new Map((usage?.items ?? []).map(row => [row.skill, row]));
  /**
   * 冷技能（0.91.0）：**「名字不在 `usage.items` 里」**，不是「某几个计数为 0」。
   *
   * 为什么不能用计数判：`skill_usage` 只给有过事件的技能出行——「四项全 0」的那一行
   * 在后端根本不存在（没有事件就没有行，没有行就没有 0 可读）。按 `row.picked === 0 && …`
   * 去筛，筛的是一份空集合，永远挑不出任何人；而「查不到」才是「一次都没发生」的正解，
   * 也是 `usageText` 里那句「N 天：没被用上」一直在用的同一个判据（同一件事只有一把尺子）。
   *
   * 为什么 `usage === undefined` 时**一律不判**：这时不是「没用过」，是「还不知道」——
   * 台账在路上、或者这一档取失败了。把这两种状态画成同一个标记，首屏那几百毫秒里每一条技能
   * 都会挂着「没被用过」然后再撤掉，而失败时更糟：那标记会以一个**结论**的样子永远留着。
   * 所以 `idleNames` 在拿不到台账时是空集，标记与开关数字跟着一起消失（见下面的 `idleKnown`）。
   */
  const idleKnown = usage !== undefined;
  const idleNames = idleKnown
    ? new Set(items.filter(item => !usageRows.has(item.name)).map(item => item.name))
    : new Set<string>();
  const idleCount = idleNames.size;
  /**
   * 编辑器里那句冷提示（0.92.0）：这条技能是不是「冷」的。
   *
   * 两个来源，一个是结论、一个是处境：
   * - 台账说这个窗口里它一次都没被挑中/检索/读到。判据和左栏冷标记同一个（`!usageRows.has(name)`），
   *   但**不**用 `idleNames`：那个集合是从当前清单筛出来的，而描述框里的这条技能完全可能是被搜索
   *   或「只看启用」挡在清单外的那一条——提示该跟着右栏走，不跟着左栏的筛选走。
   * - 从 `?focus=description` 点进来、这一趟却没拿到台账（旧后端 / 请求失败）：此刻「不知道用没用过」，
   *   但用户的动作已经说明他是冲着「没被用过」来的。按冷处理比什么都不说有用——而且不能撒谎：
   *   文案里那句「最近 7 天」只在窗口 ≥ 7 天时成立，所以 1 天档一律不说（`idleWindow`）。
   */
  const idleWindow = usageDays >= USAGE_DAYS;
  const idleHint = detail !== undefined
    && ((idleKnown && idleWindow && !usageRows.has(detail.summary.name))
      || (!idleKnown && focusTarget === detail.summary.name));
  /**
   * 过滤只在「台账到手」时生效：`usage` 还没回来时 `usageRows` 是空的，
   * 若照着它筛，每一条都会被判成冷 → 开关按下去等于「全部照显示」，
   * 一个写着「只看没被用过的」却在列全部的清单比不筛更坏。
   */
  const idleActive = idleOnly && idleKnown;
  const visibleItems = idleActive ? items.filter(item => idleNames.has(item.name)) : items;
  const idleLabel = !idleKnown ? '只看没被用过的'
    : idleCount === 0 ? '没有没被用过的技能'
      : `只看没被用过的 ${idleCount} 个`;
  // 悬停说明把判据一次说完：四个动作 + 窗口。旧后端没有 `blocked` 也照样成立（那就是 0）。
  const idleTitle = !idleKnown || usage === undefined
    ? '台账还没回来，先不判「用没用过」'
    : idleCount === 0
      ? `最近 ${usage.days} 天里每条技能都至少被用过一次`
      : `${idleCount} 个技能在最近 ${usage.days} 天里没被挑中、没被检索、也没被读过（点一下只看这些）`;
  /**
   * 「挡掉」的合计（0.89.0）：只用来决定那句解释要不要出现。
   *
   * 旧后端没有 `totals.blocked`（`undefined`）→ 按 0 处理：整列显示 `—`、解释不出现，
   * 页面看起来和「这个窗口确实一次都没挡过」一模一样——这是刻意的，
   * 因为「没这个字段」时前端**不知道**有没有挡过，唯一诚实的显示就是不宣称任何数字。
   */
  const blockedTotal = usage?.totals.blocked ?? 0;
  /**
   * 浮层里要列的会话（0.93.0）：按 `updatedAt` 降序取前 20。
   *
   * 为什么是「最近动过的」：这个浮层问的是「加进哪个会话」，答案几乎总是刚聊过的那一个；
   * 按创建时间或名字排，等于让人在一张越用越长的表里找自己刚刚待过的地方。
   * 同刻的按 id 兜底排序：`Array#sort` 稳定，但服务端两批回包之间没有稳定顺序可依赖，
   * 定死一条副键，断言与截图才不会每次微调。
   */
  const whitelistList = (whitelistSessions ?? [])
    .slice()
    .sort((left, right) => updatedStamp(right) - updatedStamp(left) || left.id.localeCompare(right.id))
    .slice(0, WHITELIST_SESSIONS_MAX);
  // 复盘分两组：新来的（窗口内首次被看见，还没轮到读）与一直被跳过的（窗口之前就在、一直跳过）。
  // 组内沿用 gaps 原序（gap 降序）只取前三个；某组空就不渲染那一组，两组都空整块不渲染。
  // `kind` 缺失（旧后端）时按 stale 兜底：newcomer 分组宁可不显示，也不把老技能谎报成新来的。
  // 薄视图：服务端 `thinOnly=1` 的响应优先。它还在路上时先退化成「全量名单里看得见的薄条」，
  // 这样切换的瞬间块里已经有薄 chips，不会闪成空块（缓存回来后换成服务端那份，
  // 被 20 条截断挡住的那几颗只有服务端筛得出来——兜底不等于能力）。
  const thinFallback = usage
    ? { ...usage, gaps: usage.gaps.filter(gap => gap.thinDescription === true), thinOnly: true }
    : undefined;
  const view = thinOnly ? usageThin ?? thinFallback : usage;
  const gapList = view?.gaps ?? [];
  // 全量态仍是每组 3 颗（关闭筛选后一字不差）；筛选态不再收口：已经翻到的每一颗都渲染出来，
  // 没翻到的交给下面那颗「还有 N 条 · 再取 50」。`offset` 也就等于这里渲染的条数，
  // 不会出现「按钮说还有 10 条、点了却取回已经渲染过的那几颗」。
  const groupMax = thinOnly ? Number.POSITIVE_INFINITY : REVIEW_GROUP_MAX;
  const newcomerGaps = gapList.filter(gap => gap.kind === 'newcomer');
  const staleGaps = gapList.filter(gap => gap.kind !== 'newcomer');
  // 真正渲染出来的那几颗（每组前三个）：组标题右侧的「N 条描述短」数的是**这一批**，
  // 不是全量（`totals.thinGaps`）——标题里的条数必须和底下看得见的 chips 对得上，
  // 否则会出现「写着 3 条描述短、组里一颗标记都没有」的错位。
  const shownNewcomers = newcomerGaps.slice(0, groupMax);
  const shownStale = staleGaps.slice(0, groupMax);
  // 「还有 N 条」：N = 服务端回显的这一屏总数（`matched`）− 已经加载到手的颗数。
  // 不拿 `totals` 减：totals 是全量分母（筛选态下它照样数着非薄条），减出来会把
  // 「被筛掉的那些」也算成「还有」，点一下却只添几颗。`matched` 才是「这一屏一共几条」。
  // 只在**服务端那一页已经到手**（`usageThin`）之后才给按钮：退化成 `thinFallback` 的那几帧里
  // `hasMore` 是从全量视图借来的，手里却没有 `usageThin`、`offset` 也无从算起——点了等于没点，
  // 还会把按钮卡在「正在取…」。旧后端没有这四个字段（`undefined`）→ 按钮不出现，
  // 也不谎报「没有了」。
  const reviewMatched = view?.matched ?? gapList.length;
  const reviewRemaining = Math.max(reviewMatched - gapList.length, 0);
  const reviewHasMore = thinOnly && usageThin !== undefined && usageThin.hasMore === true;
  const thinShown = (list: SkillUsageGap[]): number => list.filter(gap => gap.thinDescription === true).length;
  const thinNewcomers = thinShown(shownNewcomers);
  const thinStale = thinShown(shownStale);
  // 标题里的个数取 totals（不受 gaps 20 条上限影响）：`newcomers` 是 newcomer 全量，
  // stale 的全量 = gaps - newcomers。旧后端这两个字段缺失时按 0 / 全部 stale 处理。
  const newcomerTotal = usage?.totals.newcomers ?? 0;
  const staleTotal = usage ? Math.max(usage.totals.gaps - newcomerTotal, 0) : 0;

  return <div className="section-page skills-page">
    <div className="page-inner skills-shell">
      <header className="page-intro">
        <div>
          <span className="hero-kicker"><Wand2 size={13} aria-hidden="true"/> 技能</span>
          <h1>技能</h1>
          <p>技能是磁盘上的提示词流程：清单每轮注入上下文，全文按需读取，所以增删技能不会击穿缓存。</p>
        </div>
        <div className="skills-counts">
          <span><b>{totals.total}</b> 个技能</span>
          <span><b>{totals.enabled}</b> 启用</span>
        </div>
      </header>

      {/* 检索是整页的入口：命中直接落到右侧详情（和左栏点一条走同一个 select）。 */}
      <SkillSearch onOpen={select}/>

      <SkillDrafts reloadKey={reloadKey} notify={notify} onPromoted={promoted}/>

      {/* 复盘：被挑中却没读过 = 漏斗里唯一「有损」的那段。数据是上面那一次 skillUsage(7)；
          点名字走和左栏同一套 select（技能已被删掉时 select 会落回列表第一项）。
          分两组摆：同一个「没读」数字，处置完全不同——「新来的」只要再等一轮（自动进入装配后
          通常当轮就被读），「一直被跳过的」才是要人判断的（技能描述写得不够、或者该停用）。

          「只看描述短」开启时块还在，只是名单换成薄视图（第二次请求，`thinOnly=1`）：
          20 条截断会把薄缺口挡在外面，所以在服务端筛；筛选态下一页 50 颗全部摊开，
          还有剩下的就收成一颗「还有 N 条 · 再取 50」按钮，点一次往后翻一页（0.86.0）。
          `thinOnly` 为真时块不跟着 `gaps.length` 消失——「没有薄缺口」本身
          是个结论，得让用户看见，而不是让整块凭空不见。 */}
      {usage && (usage.gaps.length > 0 || thinOnly) && <div className="skill-review" data-skill-review data-skill-gaps={usage.totals.gaps}>
        <div className="skill-review-head">
          {/* 分母永远取全量那份（`usage`，也就是 `view.totals`——契约不允许 totals 随筛选变），
              所以开关来回拨的时候这行数字不该跳。 */}
          <span className="skill-review-lead">最近 {usage.days} 天：{usage.totals.gaps} 个技能被挑中却没读过</span>
          {/* 只筛「先看哪几颗」：按钮上的条数是**当前视图**里的条数，不是 `totals.thinGaps`
              全量——标题数字必须和背后那份名单对得上，否则「写着 5 条」点开只有 2 颗。 */}
          <button type="button" className="skill-review-filter" data-skill-review-thin="1"
            aria-pressed={thinOnly}
            title={thinOnly ? '回到全部缺口（每组 3 颗）' : '只列描述太短的缺口（一页 50 颗，可翻页）'}
            onClick={() => { void toggleThinOnly(); }}>
            只看描述短{thinOnly ? ` · ${reviewMatched} 条` : ''}
          </button>
        </div>
        {/* 筛选开启但一条薄缺口都没有：整块留着，组内给一行结论（否则会看成「筛选把数据弄丢了」）。 */}
        {thinOnly && gapList.length === 0 && <span className="skill-review-empty-thin">没有描述太短的缺口</span>}
        {newcomerGaps.length > 0 && <div className="skill-review-group" data-skill-gap-group="newcomer">
          <span className="skill-review-group-title">
            新来的 {newcomerTotal} 个（还没轮到）
            {/* 提示贴在标题右侧、只在该组这一批里真有薄条时才出现：数的是下面看得见的
                `thinNewcomers`（渲染条数），不是全量 `totals.thinGaps` —— 标题数字必须和
                chips 对得上，否则「写着 3 条描述短、组里一颗标记都没有」就成了假线索。 */}
            {/* 筛选开启时整排都是薄的，这句提示没有信息量，撤掉；关闭时恢复原样。 */}
            {!thinOnly && thinNewcomers > 0 && <span className="skill-review-thin-hint">{thinNewcomers} 条描述短</span>}
          </span>
          <span className="skill-review-gaps">
            {shownNewcomers.map(gap => reviewChip(gap, select))}
          </span>
        </div>}
        {staleGaps.length > 0 && <div className="skill-review-group" data-skill-gap-group="stale">
          <span className="skill-review-group-title">
            一直被跳过的 {staleTotal} 个
            {!thinOnly && thinStale > 0 && <span className="skill-review-thin-hint">{thinStale} 条描述短</span>}
          </span>
          <span className="skill-review-gaps">
            {shownStale.map(gap => reviewChip(gap, select))}
          </span>
        </div>}
        {/* 翻页：服务端说还有（`hasMore`）才出现。按钮文案里的 N 是**没取到的条数**
            （`matched - 已加载`），后半截「再取 50」是这次真要发的 `limit`——
            两者都对得上，才不会出现「写着还有 10 条、点一下多出 40 颗」。
            取失败时按钮旁边补一行原因、按钮本身恢复可点：已渲染的那几颗一颗不动。 */}
        {(reviewHasMore || usagePageError) && <div className="skill-review-more-row">
          {reviewHasMore && <button type="button" className="skill-review-more" data-skill-review-more
            disabled={usagePaging}
            title={usagePaging ? '正在取下一页' : `从第 ${gapList.length + 1} 条开始再取 ${REVIEW_PAGE} 颗`}
            onClick={() => { void loadMoreGaps(); }}>
            {usagePaging ? '正在取…' : `还有 ${reviewRemaining} 条 · 再取 ${REVIEW_PAGE}`}
          </button>}
          {usagePageError && <span className="skill-review-more-error">没取到下一页：{usagePageError}</span>}
        </div>}
      </div>}

      {/* 使用台账表（0.89.0 起多一列「挡掉」）：同一个窗口的 items 摊成表，左栏那行小字是
          「这条技能有没有被用上」的一行摘要，这张表回答的是「这几天的账到底怎么记的」——
          五列并排才看得出「挑中 / 检索 / 读 / 挡掉」是四段不同的漏斗口。
          只在 items 非空时渲染：空台账给一张只剩表头的表，看着像加载失败。
          「挡掉」0 显示 `—` 而不是 `0`：一整列 0 会把这列变成背景噪声（每一行都在说「没有」），
          而 `—` 是「此处无值」，扫一眼就知道该看哪几行。旧后端没有 `blocked` 时同样落到 `—`。 */}
      {usage && usage.items.length > 0 && <section className="skills-usage" data-skill-usage-ledger
        data-skill-usage-blocked-total={blockedTotal}>
        <div className="skills-usage-head">
          <span className="skills-usage-title">最近 {usage.days} 天用过的 {usage.items.length} 个技能</span>
          <span className="skills-usage-note">按挑中 + 检索 + 读 降序</span>
          {/* 时间窗三档：卡片标题行的右侧。`data-active` 与 `aria-pressed` 都写——
              前者给 e2e / 样式一个死不掉的钩子，后者是屏幕阅读器读得出的「当前选中」。
              切档期间整组 disabled：这一秒的点击只会再压一次同样的窗口，
              而「点了没反应」比「按钮灰着」更像坏了。 */}
          <div className="skills-usage-days" role="group" aria-label="台账时间窗">
            {USAGE_DAY_STEPS.map(step => {
              const active = step === usageDays;
              return <button key={step} type="button"
                className={`skills-chip skills-usage-day${active ? ' is-on' : ''}`}
                data-skill-usage-days={step}
                data-active={active ? 'true' : 'false'}
                aria-pressed={active}
                disabled={usageLoading}
                title={active ? `台账正按最近 ${step} 天统计` : `改按最近 ${step} 天统计（从头取第 1 页）`}
                onClick={() => switchUsageDays(step)}>
                {step} 天
              </button>;
            })}
          </div>
        </div>
        {/* 切档失败：旧数据不动，就在标题行下面补一行原因——不然 chip 亮着 30 天、
            表格还是 7 天的账，中间没有任何字解释这件事。 */}
        {usageError && <span className="skills-usage-error" data-skill-usage-error>{usageError}</span>}
        <div className="skills-usage-table-wrap" tabIndex={0} aria-label="技能使用台账">
          <table className="skills-usage-table">
            <thead><tr>
              <th scope="col">技能</th>
              <th scope="col">挑中</th>
              <th scope="col">检索</th>
              <th scope="col">读</th>
              {/* 这一列的表头带属性：e2e 靠它确认「新列真的在表头里」，而不是只在某个角落写了「挡掉」。 */}
              <th scope="col" data-skill-usage-blocked={blockedTotal}
                title="被会话或预设的技能白名单挡下、没进提示词的次数">挡掉</th>
            </tr></thead>
            <tbody>{usage.items.map(row => {
              const blocked = row.blocked ?? 0;
              // 台账里的「没人用」（0.92.0）：被挑中 0 次、被读过 0 次——这一行之所以在表里，
              // 可能只是被检索到过（`searched > 0`）。它和左栏的冷标记是两种视图下的同一件事，
              // 所以入口给同一条深链：从账上看见「没人用」，下一步就该落在描述框里。
              const unpicked = row.picked === 0 && row.read === 0;
              return <tr key={row.skill} data-skill-usage-row={row.skill}>
                <td className="skills-usage-skill">
                  <span title={row.skill}>{row.skill}</span>
                {unpicked && <div className="skills-usage-actions">
                  <a className="skills-usage-fix" data-skill-idle-fix={row.skill} href={skillFixHref(row.skill)}
                    target="_self" title={`打开 ${row.skill}，把光标放到描述框`}
                    onClick={event => { event.preventDefault(); openFix(row.skill); }}>去补描述</a>
                  {/* 第二颗动作（0.93.0）：「补描述」治的是「模型不知道怎么用」，
                      「加进会话…」治的是另一种冷——它明明有用，只是那个会话的白名单没放它进来。
                      两个毛病长在同一行上，出路却不同，所以并排摆、不藏在菜单里。 */}
                  <button type="button" className="skills-usage-fix skills-usage-whitelist"
                    data-skill-whitelist-add={row.skill}
                    aria-label={`把技能 ${row.skill} 加进某个会话的白名单`}
                    title={`选一个会话，把 ${row.skill} 加进它的技能白名单`}
                    onClick={event => { void openWhitelist(row.skill, event.currentTarget); }}>加进会话…</button>
                </div>}
                </td>
                <td>{row.picked}</td>
                <td>{row.searched}</td>
                <td>{row.read}</td>
                {/* 数字进属性、`—` 进文本：断言既要能读人看见的那个字，也要能和接口对账。 */}
                <td className={`skills-usage-blocked${blocked > 0 ? ' is-hit' : ''}`}
                  data-skill-usage-row-blocked={blocked}
                  title={blocked > 0 ? `被白名单挡掉 ${blocked} 次` : `这 ${usage.days} 天没被白名单挡过`}>
                  {blocked > 0 ? blocked : '—'}
                </td>
              </tr>;
            })}</tbody>
          </table>
        </div>
        {/* 解释只在真有挡掉时出现：`totals.blocked` 为 0（或旧后端没有这个字段）时，
            这句话解释的是一个不存在的列，白占一行字。 */}
        {blockedTotal > 0 && <span className="skills-usage-blocked-hint" data-skill-usage-blocked-hint>
          挡掉 = 被会话或预设的技能白名单过滤，没进提示词；白名单为空时不会挡
        </span>}
      </section>}

      {/* 首屏就失败时台账卡根本不存在（没 items 不渲染），上面那行错误就没有落处：
          单独再说一遍——否则页面看起来和「这一档一次都没用过」一模一样。 */}
      {!usage && usageError && <span className="skills-usage-error" data-skill-usage-error>{usageError}</span>}

      <div className="skills-layout">
        <aside className="skills-list" aria-label="技能清单">
          <div className="skills-list-head">
            <label className="skills-search">
              <Search size={14} aria-hidden="true"/>
              <input value={query} placeholder="搜索名字或描述" aria-label="搜索技能" onChange={event => setQuery(event.target.value)}/>
              {query && <button type="button" className="skills-icon-button" aria-label="清除搜索" onClick={() => setQuery('')}><X size={13}/></button>}
            </label>
            <div className="skills-list-bar">
              <button type="button" className={enabledOnly ? 'skills-chip is-on' : 'skills-chip'} aria-pressed={enabledOnly} onClick={() => setEnabledOnly(value => !value)}>
                <Filter size={12} aria-hidden="true"/> 只看启用
              </button>
              <button type="button" className="skills-button is-primary" onClick={() => startCreate()}>
                <Plus size={14} aria-hidden="true"/> 新建技能
              </button>
            </div>
            {/* 描述太短的页级统计（0.87.0）：与条目上那行小字、复盘条里的薄 chip **同一把尺子**
                （后端 `thinDescription`，前端只数布尔、不数字符）。只在清单加载完成且非空时出现：
                空库/筛成空时说「描述都够长」是把「没有技能」谎报成「都很合格」。
                文案是「结论 + 括注」两截：结论在 `strong` 里，括注只说判据（12 字）与后果，
                不重复数字——数字只有 `strong` 里那一处，和 `data-skills-thin-summary` 逐字对得上。 */}
            {!loading && items.length > 0 && <span className="skills-thin-summary" data-skills-thin-summary={thinCount}>
              {thinCount === 0
                ? <><strong>描述都够长</strong><span className="skills-thin-summary-hint">（12 字以上，模型更容易判断何时该用）</span></>
                : <><strong>{thinCount} 个描述太短</strong><span className="skills-thin-summary-hint">（不到 12 字，模型难判断何时该用）</span></>}
            </span>}
            {root && <p className="skills-root" title={root}>{root}</p>}
          </div>

          {/* 冷技能开关（0.91.0）：**只过滤下面这份清单**。台账表与复盘条讲的是「用过的账怎么记的」，
              这枚开关讲的是「还有谁一次都没轮到」——两件事不该互相影响，所以开关只在 `.skills-items`
              这一处生效（切档、翻页、薄筛的行为与条数一律不变）。
              N 取**当前清单**里的冷条数（跟着搜索 / 只看启用一起变）：按钮上的数字必须和点下去真能
              看到的条数一致，否则「写着 3 个」点开只剩 1 条就成了假线索。
              `usage === undefined`（还没回来、或这一档取失败）时不给数字、也不许点：
              此刻的 N 是「不知道」，写成 0 就是替后端宣称「每条都被用过」。 */}
          <div className="skills-idle-row">
            <button type="button" className={`skills-chip skills-idle-toggle${idleOnly ? ' is-on' : ''}`}
              data-skills-idle-only="1"
              data-skills-idle-count={idleKnown ? idleCount : undefined}
              aria-pressed={idleOnly}
              disabled={!idleKnown || idleCount === 0}
              title={idleTitle}
              onClick={toggleIdleOnly}>
              {idleLabel}
            </button>
          </div>

          <div className="skills-items">
            {loading && items.length === 0 && [0, 1, 2].map(index => <span key={index} className="skills-item is-ghost" aria-hidden="true"/>
            )}
            {visibleItems.map(item => {
              // 冷 = 名字不在台账 items 里（判据见上面 `idleNames` 那段）。台账没到手时
              // `idleNames` 是空集 → 这里恒为 false，绝不会把「还不知道」画成「没用过」。
              const idle = idleNames.has(item.name);
              // 外面这层壳只为一件事存在（0.92.0）：`<a>` 不能放进 `<button>` 里（无效嵌套，
              // 点击也会被 button 吞掉）。壳负责排布与窄屏的 `flex: 0 0 auto`，
              // button 保持原样——它仍是「选中这条」的那一颗，结构和 e2e 里的 `.skills-item` 断言都不动。
              return <div key={item.name} className="skills-item-shell">
                <button type="button" className={`skills-item${item.name === beforeSaved ? ' is-active' : ''}`}
                  // 只有冷的才有这个属性：没有它的就是「有过事件」，e2e 靠「有没有属性」而不是「值等不等于 0」验。
                  data-skill-idle={idle ? '1' : undefined}
                  aria-pressed={item.name === beforeSaved} onClick={() => select(item.name)}>
                  <span className="skills-item-head">
                    <span className="skills-dot" data-on={item.enabled} title={item.enabled ? '已启用' : '已停用'}/>
                    <b>{item.name}</b>
                    {/* 冷标记挂在名字后面而不是单占一行：它是这条技能的一个属性，不是又一条台账。
                        `title` 把判据说全（四项全 0 + 窗口）——「没被用过」四个字单看容易被读成
                        「刚建出来」，而实际建了三个月也可能一次都没轮到。 */}
                    {idle && usage && <span className="skills-item-idle"
                      title={`当前 ${usage.days} 天内：没被挑中、没被检索、没被读过`}>没被用过</span>}
                  </span>
                  <span className="skills-item-desc">{item.description || '（没有描述）'}</span>
                  {/* 描述太短（判据在后端 `thinDescription`）：这一行只把布尔翻成一句人话。
                      插在描述与台账之间，台账那行的位置与结构保持不变（e2e 有断言依赖）。 */}
                  {item.thinDescription === true && <span className="skills-item-thin" data-skill-thin={item.name}>描述太短，模型难判断何时该用</span>}
                  {/* 台账还没回来时整行不渲染：不占位，列表高度就不会先撑开再跳。 */}
                  {usage && <span className="skills-item-usage" data-skill-usage={usageRows.has(item.name) ? 'used' : 'unused'}>
                    {usageText(usage, usageRows.get(item.name))}
                  </span>}
                  <span className="skills-item-foot"><span>{sizeText(item.bytes)}</span><span>{updatedText(item.updatedAt)}</span></span>
                </button>
                {/* 「诊断 → 修」的那一步（0.92.0）：冷标记说「它没被用过」，这颗把「没被用过」变成
                    「光标已经在描述框里」。为什么是 `<a href>` 而不是 button：地址可复制、可中键新开、
                    也顺手满足了「进得去同一个深链」这件事；同页点击由 `openFix` 接住（不整页重载），
                    于是又能保留左栏的筛选与台账口径。 */}
                {idle && <div className="skills-item-actions">
                  <a className="skills-item-fix" data-skill-idle-fix={item.name} href={skillFixHref(item.name)}
                    target="_self" title={`打开 ${item.name}，把光标放到描述框`}
                    onClick={event => { event.preventDefault(); openFix(item.name); }}>去补描述</a>
                  {/* 「加进会话…」贴着「去补描述」（0.93.0）：冷技能的两种病，一颗治描述、
                      一颗治白名单。同一行里并排，才看得出这是两条出路而不是两步。 */}
                  <button type="button" className="skills-item-fix skills-item-whitelist"
                    data-skill-whitelist-add={item.name}
                    aria-label={`把技能 ${item.name} 加进某个会话的白名单`}
                    title={`选一个会话，把 ${item.name} 加进它的技能白名单`}
                    onClick={event => { void openWhitelist(item.name, event.currentTarget); }}>加进会话…</button>
                </div>}

              </div>;
            })}
            {!loading && items.length === 0 && <p className="skills-list-empty">{filtered ? '没有匹配的技能。' : '还没有技能，右边挑个模板起手。'}</p>}
            {/* 开着开关却一条冷的都没有：清单是空的，但空的原因不是「搜不到」。
                这句话只在**清单本身非空**时说——一条技能都没有时说「当前窗口内没有没被用过的技能」，
                既绕又假（这个窗口里连技能都没有）。 */}
            {!loading && items.length > 0 && visibleItems.length === 0 && (idleActive && idleCount === 0
              ? <p className="skills-idle-empty" data-skills-idle-empty="1">当前窗口内没有没被用过的技能</p>
              : <p className="skills-list-empty">没有匹配的技能。</p>)}
          </div>
        </aside>

        <div className="skills-main">
          {creating && <SkillEditor key={beforeSaved} mode="new" seed={seed ?? EMPTY_DRAFT} existingNames={knownNames} toggling={false}
            notify={notify} onSaved={saved} onToggle={() => undefined} onDelete={() => undefined}/>}

          {!creating && detail && <SkillEditor key={`${beforeSaved}:${detailEpoch}`} mode="existing" detail={detail} existingNames={knownNames} toggling={toggling}
            idleHint={idleHint} descriptionInputRef={descInput}
            notify={notify} onSaved={saved} onToggle={enabled => void toggle(enabled)} onDelete={() => setPendingDelete(detail.summary.name)}/>}

          {!creating && !detail && detailLoading && <div className="skills-loading" aria-live="polite">
            <span className="skills-item is-ghost" aria-hidden="true"/>
            <span className="skills-item is-ghost" aria-hidden="true"/>
            <p>正在读取 SKILL.md…</p>
          </div>}

          {/* 「没有这个技能」（0.92.0）：地址点名的名字在库里查不到。说这句话，而不是复用下面那句
              「没有匹配的技能」——后者把用户引向「清空搜索框」，可他手里的是一条写错的地址。 */}
          {!creating && !detail && !detailLoading && missing !== undefined && missing === selected && <div className="skills-empty" data-skill-missing={missing}>
            <span className="skills-empty-icon"><CircleAlert size={22} aria-hidden="true"/></span>
            <h2>没有这个技能</h2>
            <p>地址里的 <code>{missing}</code> 不在这个实例的技能库里：可能被改名或删掉了。左边点一条，或者新建一个。</p>
          </div>}

          {!creating && !detail && !detailLoading && !(missing !== undefined && missing === selected) && <div className="skills-empty">
            <span className="skills-empty-icon"><Wand2 size={22} aria-hidden="true"/></span>
            <h2>{totals.total === 0 ? '还没有技能' : '没有匹配的技能'}</h2>
            <p>{totals.total === 0 ? '技能就是磁盘上的一个 SKILL.md：先挑一个模板改，或者从空白开始。' : '换个关键词，或者关掉「只看启用」。'}</p>
            {totals.total === 0 && <div className="skills-templates">
              {SKILL_TEMPLATES.map(template => {
                const Icon = template.icon;
                return <button key={template.name} type="button" className="skills-template" onClick={() => startCreate(template)}>
                  <span className="skills-template-icon"><Icon size={15} aria-hidden="true"/></span>
                  <b>{template.title}</b>
                  <code>{template.name}</code>
                  <small>{template.hint}</small>
                </button>;
              })}
              <button type="button" className="skills-template" onClick={() => startCreate()}>
                <span className="skills-template-icon"><Plus size={15} aria-hidden="true"/></span>
                <b>空白技能</b>
                <code>custom</code>
                <small>自己写名字和正文</small>
              </button>
            </div>}
          </div>}
        </div>
      </div>
    </div>

    {pendingDelete && <Modal title="删除技能" className="skills-dialog" explicit onClose={() => setPendingDelete(undefined)} onEnter={() => void remove(pendingDelete)}>
      <p className="skills-dialog-text">会删掉 <code>{pendingDelete}</code> 的整个目录（SKILL.md 和它带的附件），不能撤销。</p>
      <div className="modal-actions">
        <button type="button" className="skills-button" data-focus onClick={() => setPendingDelete(undefined)}>取消</button>
        <button type="button" className="skills-button is-danger" disabled={deleting} onClick={() => void remove(pendingDelete)}>
          {deleting ? '正在删除…' : '确认删除'}
        </button>
      </div>
    </Modal>}

    {/* 加进会话白名单（0.93.0）。为什么不用 `<Modal>`：那是一张「标题 + 默认动作」的对话框，
        而这里要的是贴着触发点的一小块面板——标题由 `aria-label` 一句说完就够了；
        更实际的理由是 `Modal` 那套「Enter = 默认动作」在这里没有合适的默认
        （「加进哪个会话」不该由浏览器替人猜，猜错就是往错的会话里塞白名单）。 */}
    {whitelistTarget !== undefined && <div className="skill-whitelist-layer"
      onMouseDown={event => { if (event.target === event.currentTarget) setWhitelistTarget(undefined); }}>
      <div className="skill-whitelist" role="dialog" aria-modal="true"
        aria-label="把这个技能加进会话白名单" data-skill-whitelist={whitelistTarget}>
        <div className="skill-whitelist-head">
          <span className="skill-whitelist-lead">把 <code>{whitelistTarget}</code> 加进会话白名单</span>
          <button type="button" className="skills-icon-button" aria-label="关闭"
            onClick={() => setWhitelistTarget(undefined)}><X size={13}/></button>
        </div>
        {/* 这句说明是「显式收窄」这句话本身：不说清「空白 = 不限」，人就不会明白
            为什么加一条会让另外那些技能消失（白名单是**收窄**，不是追加权限）。 */}
        <p className="skill-whitelist-note">{WHITELIST_NOTE}</p>
        {whitelistSessions === undefined && <span className="skill-whitelist-loading" role="status">正在读会话…</span>}
        {/* 失败一行红字、浮层不关：人刚点的那个会话按钮还在原地，可以立刻改点另一个。 */}
        {whitelistError && <span className="skill-whitelist-error" data-skill-whitelist-error role="alert">{whitelistError}</span>}
        {/* 一条会话都没有：给一句话 + 去哪儿建，**不渲染空列表**（一张空白的框看着像加载失败）。
            取清单失败时这句不说——那时「没有会话」不是事实，只是没读到。 */}
        {whitelistSessions !== undefined && !whitelistError && whitelistList.length === 0 && <div className="skill-whitelist-empty" data-skill-whitelist-empty="1">
          <b>还没有会话</b>
          <span>白名单挂在会话上：先去 <a href="/">聊天页</a> 开一个会话，再回来把它加进去。</span>
        </div>}
        {whitelistList.length > 0 && <div className="skill-whitelist-list">
          {whitelistList.map(session => {
            const already = whitelistOfSession(session.meta).includes(whitelistTarget);
            const title = session.title || '未命名会话';
            return <button key={session.id} type="button"
              className={`skill-whitelist-session${already ? ' is-has' : ''}`}
              data-skill-whitelist-session={session.id}
              data-skill-whitelist-has={already ? '1' : undefined}
              // 已在白名单的那行 disabled：再点一次是空操作，而「点下去什么都没变」
              // 比「灰着的、旁边写着已在白名单」更像坏了。
              disabled={already || whitelistBusy !== undefined}
              aria-label={already
                ? `会话 ${title} 的技能白名单里已经有 ${whitelistTarget}`
                : `把技能 ${whitelistTarget} 加进会话 ${title} 的白名单`}
              title={already ? `「${title}」的白名单里已经有 ${whitelistTarget}` : `把 ${whitelistTarget} 加进「${title}」`}
              onClick={() => { void addToWhitelist(session, whitelistTarget); }}>
              <span className="skill-whitelist-title">{title}</span>
              {already
                ? <span className="skill-whitelist-has">已在白名单</span>
                : <span className="skill-whitelist-add">{whitelistBusy === session.id ? '正在加…' : '加进'}</span>}
            </button>;
          })}
        </div>}
        <div className="skill-whitelist-foot">
          <button type="button" className="skills-button" onClick={() => setWhitelistTarget(undefined)}>取消</button>
        </div>
      </div>
    </div>}

    {toast && <div className="skills-toast" data-error={toast.error === true} role="status">
      {toast.error ? <CircleAlert size={14} aria-hidden="true"/> : <Check size={14} aria-hidden="true"/>}
      <span>{toast.message}</span>
      <button type="button" className="icon-button" aria-label="关闭提示" onClick={() => setToast(undefined)}><X size={13}/></button>
    </div>}
  </div>;
}