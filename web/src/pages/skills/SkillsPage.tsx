/** 技能页：左边磁盘清单，右边编辑器（新建草稿或已有技能）。 */
import { Check, CircleAlert, Filter, Plus, Search, Wand2, X } from 'lucide-react';
import { useCallback, useEffect, useRef, useState } from 'react';
import { Modal } from '../../components/Modal';
import { api } from '../../lib/api';
import type { SkillDetail, SkillSummary, SkillUsageGap, SkillUsageRow, SkillUsageSummary } from '../../lib/types';
import { SkillDrafts } from './SkillDrafts';
import { SkillEditor } from './SkillEditor';
import { SkillSearch } from './SkillSearch';
import {
  EMPTY_DRAFT, SKILL_TEMPLATES, seedFrom, sizeText, skillError, updatedText, type SkillDraft, type SkillTemplate,
} from './skillMeta';
import './skills.css';

interface Notice { message: string; error?: boolean }

/** 台账窗口：后端缺省也是 7，文案里的「7 天」跟着请求的 days 走，不另写死。 */
const USAGE_DAYS = 7;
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
  const [selected, setSelected] = useState<string>();
  const [detail, setDetail] = useState<SkillDetail>();
  const [detailLoading, setDetailLoading] = useState(false);
  const [creating, setCreating] = useState(false);
  const [seed, setSeed] = useState<SkillDraft>();
  const [toggling, setToggling] = useState(false);
  const [pendingDelete, setPendingDelete] = useState<string>();
  const [deleting, setDeleting] = useState(false);
  const [toast, setToast] = useState<Notice>();
  const [usage, setUsage] = useState<SkillUsageSummary>();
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
  const toastTimer = useRef<number>();

  const notify = useCallback((message: string, error?: boolean) => {
    setToast({ message, error });
    window.clearTimeout(toastTimer.current);
    toastTimer.current = window.setTimeout(() => setToast(undefined), error ? 9000 : 5000);
  }, []);
  useEffect(() => () => window.clearTimeout(toastTimer.current), []);

  // 全量清单：顶部的总数/启用数，以及新建时的重名检查，都不受搜索与筛选影响。
  useEffect(() => {
    let live = true;
    api.listSkills().then(result => {
      if (!live) return;
      setTotals({ total: result.items.length, enabled: result.items.filter(item => item.enabled).length });
      setKnownNames(result.items.map(item => item.name));
      setRoot(result.root);
    }).catch(reason => { if (live) notify(skillError(reason), true); });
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

  // 使用台账：只在页面挂载时拉一次（它只是个标注，不跟着搜索/刷新反复请求）。
  // 失败静默：拿不到就当没有这行——不 toast、不挡列表，旧后端返回 404 也不该让页面变残。
  useEffect(() => {
    let live = true;
    api.skillUsage(USAGE_DAYS)
      .then(result => { if (live) setUsage(result); })
      .catch(() => { /* 台账是锦上添花，失败就继续不显示 */ });
    return () => { live = false; };
  }, []);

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
    thinRequest.current = api.skillUsage({ days: USAGE_DAYS, thinOnly: true, limit: REVIEW_PAGE, offset: 0 })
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
        days: USAGE_DAYS, thinOnly: true, limit: REVIEW_PAGE, offset: current.gaps.length,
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
  useEffect(() => {
    if (creating) return;
    if (selected && items.some(item => item.name === selected)) return;
    setSelected(items[0]?.name);
  }, [items, creating, selected]);

  // 详情按需读取：清单里只有摘要，正文和 frontmatter 要看 SKILL.md 全文。
  useEffect(() => {
    if (creating || !selected) { setDetail(undefined); return; }
    let live = true;
    setDetailLoading(true);
    api.readSkill(selected)
      .then(result => { if (live) setDetail(result); })
      .catch(reason => { if (live) { setDetail(undefined); notify(skillError(reason), true); } })
      .finally(() => { if (live) setDetailLoading(false); });
    return () => { live = false; };
  }, [selected, creating, notify]);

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
    // SkillEditor 只在挂载时读一次 detail（key 是「名字:重读轮次」）。换技能时若把上一条详情
    // 留着，它会先被 key 重挂载成「新名字 + 上一条正文」，等新详情回来 key 又没变、也不重挂，
    // 于是右侧一直停在上一条的正文上。先摘掉旧详情，让下面的详情请求把新的挂回来。
    if (name !== selected) {
      setDetail(undefined);
      setDetailLoading(true);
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
   * 「挡掉」的合计（0.89.0）：只用来决定那句解释要不要出现。
   *
   * 旧后端没有 `totals.blocked`（`undefined`）→ 按 0 处理：整列显示 `—`、解释不出现，
   * 页面看起来和「这个窗口确实一次都没挡过」一模一样——这是刻意的，
   * 因为「没这个字段」时前端**不知道**有没有挡过，唯一诚实的显示就是不宣称任何数字。
   */
  const blockedTotal = usage?.totals.blocked ?? 0;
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
        </div>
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
              return <tr key={row.skill} data-skill-usage-row={row.skill}>
                <td className="skills-usage-skill"><span title={row.skill}>{row.skill}</span></td>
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

          <div className="skills-items">
            {loading && items.length === 0 && [0, 1, 2].map(index => <span key={index} className="skills-item is-ghost" aria-hidden="true"/>
            )}
            {items.map(item => <button key={item.name} type="button" className={`skills-item${item.name === beforeSaved ? ' is-active' : ''}`} aria-pressed={item.name === beforeSaved} onClick={() => select(item.name)}>
              <span className="skills-item-head">
                <span className="skills-dot" data-on={item.enabled} title={item.enabled ? '已启用' : '已停用'}/>
                <b>{item.name}</b>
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
            </button>)}
            {!loading && items.length === 0 && <p className="skills-list-empty">{filtered ? '没有匹配的技能。' : '还没有技能，右边挑个模板起手。'}</p>}
          </div>
        </aside>

        <div className="skills-main">
          {creating && <SkillEditor key={beforeSaved} mode="new" seed={seed ?? EMPTY_DRAFT} existingNames={knownNames} toggling={false}
            notify={notify} onSaved={saved} onToggle={() => undefined} onDelete={() => undefined}/>}

          {!creating && detail && <SkillEditor key={`${beforeSaved}:${detailEpoch}`} mode="existing" detail={detail} existingNames={knownNames} toggling={toggling}
            notify={notify} onSaved={saved} onToggle={enabled => void toggle(enabled)} onDelete={() => setPendingDelete(detail.summary.name)}/>}

          {!creating && !detail && detailLoading && <div className="skills-loading" aria-live="polite">
            <span className="skills-item is-ghost" aria-hidden="true"/>
            <span className="skills-item is-ghost" aria-hidden="true"/>
            <p>正在读取 SKILL.md…</p>
          </div>}

          {!creating && !detail && !detailLoading && <div className="skills-empty">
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

    {toast && <div className="skills-toast" data-error={toast.error === true} role="status">
      {toast.error ? <CircleAlert size={14} aria-hidden="true"/> : <Check size={14} aria-hidden="true"/>}
      <span>{toast.message}</span>
      <button type="button" className="icon-button" aria-label="关闭提示" onClick={() => setToast(undefined)}><X size={13}/></button>
    </div>}
  </div>;
}