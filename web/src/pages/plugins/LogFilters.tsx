/**
 * 日志筛选器的共用件：级别 / 时间窗 / 搜索框（含清空）。
 *
 * 两个用户（`/logs` 聚合页、插件详情页的日志卡）**看起来**同构，实际有三处真实差异，
 * 这里一律用 props 保留、不擅自统一——统一就是改行为，也是改 e2e 钉住的 DOM：
 *
 * 1. 级别：聚合页是 5 个 chip（`全部级别 / ≥ debug / ≥ info / ≥ warn / 仅 error`）；
 *    插件卡是 `<select>`（同档位，但 `error` 那档文案是 `error`，且每项后缀「（n）」计数）。
 *    → `LogLevelChips` / `LogLevelSelect` 各一份实现，档位与文案由调用点传 `options`。
 * 2. 时间窗：聚合页 4 个 chip（`1 小时 / 24 小时 / 7 天 / 全部`，「小 → 大 → 全部」）；
 *    插件卡 4 个 chip（`全部时间 / 近 1 小时 / 近 24 小时 / 近 7 天`，「全部 → 小 → 大」，
 *    每个带 `title`、`aria-pressed`，且整组包在 `.plugin-logs-time-chips` 里）。
 *    → `LogRangeChips` 只负责渲染，顺序/文案/`title`/分组全由调用点给。
 * 3. 位置：聚合页三件套连成一排（`.logs-filters` 内：搜索 → 级别 → 分隔线 → 时间）；
 *    插件卡的搜索框在 `.plugin-logs-sessions` **外面**，级别下拉与时间 chip 之间还夹着
 *    「会话范围」两个 chip。所以这里既导出复合件 `LogFilters`（聚合页用），也导出三个零件
 *    （插件卡按原顺序自己拼）——DOM 结构一个节点都不增不减。
 *
 * 防抖仍由页面持有：`useLogSearchDebounce` 只是把两页原来各自那段 250ms `useEffect` 搬到
 * 一处，依赖与语义一字不差。`search` 是**已提交**的词（进 URL 的那个），`draft` 是输入框里
 * 当下这串字；回车直接提交、清空不等防抖（清空是明确动作，等 250ms 会让人以为没生效）。
 */
import { Search, X } from 'lucide-react';
import { useEffect } from 'react';
import type { CSSProperties, ReactNode } from 'react';
import type { PluginLogLevel } from '../../lib/types';

/** 级别取值：`all` 不筛，其余都是**阈值**（「≥ 该级别」）。 */
export type LogLevelChoice = 'all' | PluginLogLevel;

/** 时间窗键：`all` 不设下界。中文文案两页各自不同，键名两页一致。 */
export type LogTimeRange = 'all' | '1h' | '24h' | '7d';

/** 搜索框防抖：250ms。够快（打字停顿即出结果）又够慢（不会一个字一次请求）。 */
export const SEARCH_DEBOUNCE = 250;

/** 时间窗 → 小时数；`null` 表示不设下界（「全部」）。 */
export const LOG_RANGE_HOURS: Record<LogTimeRange, number | null> = {
  '1h': 1,
  '24h': 24,
  '7d': 24 * 7,
  all: null,
};

/** 时间窗 → 接口的 `since`（RFC3339 UTC 毫秒串）；「全部」不传。 */
export function logSince(range: LogTimeRange): string | undefined {
  const hours = LOG_RANGE_HOURS[range];
  // `toISOString()` 就是 `2026-11-30T02:52:32.880Z` 这种定长 UTC 毫秒串，后端要的正是它。
  return hours ? new Date(Date.now() - hours * 3_600_000).toISOString() : undefined;
}

/**
 * 250ms 防抖：`draft` 停下来才把它 trim 后提交成 `committed`。
 *
 * 与两页原来各自的 effect 完全同语义：`next === committed` 就不再定时（免得空转一轮请求）；
 * 输入变化会清掉上一个计时器。搬进搜索框之后，父组件仍持有 `draft` 与 `committed` 两个值
 * （popstate 复原、清空筛选都能直接把两个值一起设掉），组件只决定「什么时候提交」。
 */
function useSearchDebounce(
  draft: string,
  committed: string,
  onCommit: (next: string) => void,
): void {
  useEffect(() => {
    const next = draft.trim();
    if (next === committed) return;
    const timer = window.setTimeout(() => onCommit(next), SEARCH_DEBOUNCE);
    return () => window.clearTimeout(timer);
  }, [committed, draft, onCommit]);
}

/** chip / option 的公共形状：`key` 是取值，`label` 是可见文案，`title` 是悬停说明（可选）。 */
export type LogFilterOption<K extends string> = {
  key: K;
  label: string;
  title?: string;
};

type Common = {
  /** 只置灰、不做别的（现在两页都不传，留给「正在写回 URL」这类时刻）。 */
  disabled?: boolean;
};

// ---------------------------------------------------------------- 搜索框

export type LogSearchBoxProps = Common & {
  /** 输入框里当下这串字（父组件持有）。 */
  value: string;
  onValue: (next: string) => void;
  /** 已提交的词（进 URL 的那个）；`value` 停下来 250ms 后由本组件提交成它。 */
  committed: string;
  /** 立即生效：回车提交当前值、清空提交空串（都不等防抖）。 */
  onSubmit: (next: string) => void;
  /** aria-label：两页各传自己的（e2e 用它对输入框定位）。 */
  label: string;
  placeholder: string;
  /** 追加到 `.plugins-search` 上的类名（插件卡要 `.plugin-logs-search` 收窄宽度）。 */
  className?: string;
  style?: CSSProperties;
};

/** 搜索框 + 清空按钮。`.plugins-search` / `.logs-clear` 的类名与 aria-label 一字不改。 */
export function LogSearchBox({
  value,
  onValue,
  committed,
  onSubmit,
  label,
  placeholder,
  className,
  style,
  disabled,
}: LogSearchBoxProps): JSX.Element {
  // 防抖在这里：`value` 停手 250ms → `onSubmit(trim 后的值)`；`value` 与 `committed`
  // 已经相等时（初始、popstate 复原、回车、清空）不再空转一轮请求。
  useSearchDebounce(value, committed, onSubmit);
  return (
    <div className={`plugins-search${className ? ` ${className}` : ''}`} style={style} role="search">
      <Search size={13} aria-hidden="true" />
      <input
        type="search"
        value={value}
        placeholder={placeholder}
        aria-label={label}
        disabled={disabled}
        onChange={event => onValue(event.target.value)}
        onKeyDown={event => {
          // 回车跳过防抖：明确要立刻看结果的人不该再等 250ms。
          if (event.key === 'Enter') onSubmit(value.trim());
        }}
      />
      {value ? (
        <button
          type="button"
          className="logs-clear"
          aria-label="清空搜索"
          title="清空搜索"
          disabled={disabled}
          onClick={() => {
            // 清空不走防抖：按钮是明确动作，等 250ms 会让人以为没生效。
            onValue('');
            onSubmit('');
          }}
        >
          <X size={12} />
        </button>
      ) : null}
    </div>
  );
}

// ---------------------------------------------------------------- 级别

export type LogLevelChipsProps = Common & {
  level: LogLevelChoice;
  onLevel: (next: LogLevelChoice) => void;
  /** 档位、文案、顺序由调用点给（两页文案不同：`仅 error` / `error`）。 */
  options: readonly LogFilterOption<LogLevelChoice>[];
  /** chip 的类名：聚合页 `.logs-chip`。 */
  chipClassName?: string;
  /** 是否输出 `aria-pressed`（插件卡那排 chip 现状有，聚合页没有——选择型不是开关型）。 */
  pressed?: boolean;
  /**
   * `data-active` 的写法，两页现状不同，照抄：
   * - `always`（聚合页）：恒输出，未选中是 `"false"`；
   * - `when-active`（插件卡）：只在选中时输出 `"true"`，未选中连属性都没有。
   */
  dataActive?: 'always' | 'when-active';
};

/** 级别 chip 一排（聚合页现状：5 档阈值，点当前档不取消，只切档）。 */
export function LogLevelChips({
  level,
  onLevel,
  options,
  chipClassName = 'logs-chip',
  pressed = false,
  dataActive = 'always',
  disabled,
}: LogLevelChipsProps): JSX.Element {
  return (
    <>
      {options.map(choice => {
        const active = level === choice.key;
        return (
          <button
            key={choice.key}
            type="button"
            className={chipClassName}
            title={choice.title}
            data-active={dataActive === 'always' ? active : active ? 'true' : undefined}
            aria-pressed={pressed ? active : undefined}
            disabled={disabled}
            onClick={() => onLevel(choice.key)}
          >
            {choice.label}
          </button>
        );
      })}
    </>
  );
}

export type LogLevelSelectProps = Common & {
  level: LogLevelChoice;
  onLevel: (next: LogLevelChoice) => void;
  options: readonly LogFilterOption<LogLevelChoice>[];
  /** `<select>` 的 aria-label（e2e 用它对下拉定位）。 */
  label: string;
  /** `<label>` 里的说明文字（插件卡现状：「级别」）。 */
  fieldLabel?: string;
  /** 每档后缀「（n）」的数字来源；不传就不缀（数字必须来自**全量** `levels`，不吃当前筛选）。 */
  count?: (key: LogLevelChoice) => number;
  /** `<label>` 外壳的类名，默认 `.plugin-logs-session-pick`。 */
  className?: string;
};

/** 级别下拉（插件卡现状：带每档计数的 `<select>`，不是 chip）。 */
export function LogLevelSelect({
  level,
  onLevel,
  options,
  label,
  fieldLabel,
  count,
  className = 'plugin-logs-session-pick',
  disabled,
}: LogLevelSelectProps): JSX.Element {
  return (
    <label className={className}>
      {fieldLabel ? <span>{fieldLabel}</span> : null}
      <select
        value={level}
        aria-label={label}
        disabled={disabled}
        onChange={event => onLevel(event.target.value as LogLevelChoice)}
      >
        {options.map(item => (
          <option key={item.key} value={item.key}>
            {item.label}
            {count ? `（${count(item.key)}）` : ''}
          </option>
        ))}
      </select>
    </label>
  );
}

// ---------------------------------------------------------------- 时间窗

export type LogRangeChipsProps = Common & {
  range: LogTimeRange;
  onRange: (next: LogTimeRange) => void;
  /** 顺序、文案、`title` 由调用点给（两页顺序与文案都不同）。 */
  options: readonly LogFilterOption<LogTimeRange>[];
  /** chip 的类名：聚合页 `.logs-chip`，插件卡 `.plugin-logs-chip`。 */
  chipClassName?: string;
  /** 给了就用自己的 `<div role="group">` 包一层（插件卡 `.plugin-logs-time-chips`）。 */
  groupClassName?: string;
  groupLabel?: string;
  /** 是否输出 `aria-pressed`（同 `LogLevelChips`）。 */
  pressed?: boolean;
  /** `data-active` 的写法（同 `LogLevelChips`；插件卡用 `when-active`）。 */
  dataActive?: 'always' | 'when-active';
};

/** 时间窗 chip（可自成一组，也可以是父容器里的平级兄弟）。 */
export function LogRangeChips({
  range,
  onRange,
  options,
  chipClassName = 'logs-chip',
  groupClassName,
  groupLabel,
  pressed = false,
  dataActive = 'always',
  disabled,
}: LogRangeChipsProps): JSX.Element {
  const chips = options.map(row => {
    const active = range === row.key;
    return (
      <button
        key={row.key}
        type="button"
        className={chipClassName}
        title={row.title}
        data-active={dataActive === 'always' ? active : active ? 'true' : undefined}
        aria-pressed={pressed ? active : undefined}
        disabled={disabled}
        onClick={() => onRange(row.key)}
      >
        {row.label}
      </button>
    );
  });
  if (!groupClassName) return <>{chips}</>;
  return (
    <div className={groupClassName} role="group" aria-label={groupLabel}>
      {chips}
    </div>
  );
}

// ---------------------------------------------------------------- 复合件（聚合页）

export type LogFiltersProps = Common & {
  level: LogLevelChoice;
  onLevel: (next: LogLevelChoice) => void;
  levelOptions: readonly LogFilterOption<LogLevelChoice>[];
  range: LogTimeRange;
  onRange: (next: LogTimeRange) => void;
  rangeOptions: readonly LogFilterOption<LogTimeRange>[];
  /** 已提交的搜索词（`?q=` / `?logSearch=` 里那个）。 */
  search: string;
  onSearch: (next: string) => void;
  /** 输入框里正在打的字（父组件持有）。 */
  draft: string;
  onDraft: (next: string) => void;
  /** aria-label 文案，两页各传自己的。 */
  searchLabel: string;
  searchPlaceholder: string;
  /** 追加到 `.plugins-search` 的类名（可选）。 */
  searchClassName?: string;
  /** 搜索框行内样式（聚合页现状是 `width: 190`）。 */
  searchStyle?: CSSProperties;
  /** 外层容器类名，默认 `.logs-filters`。 */
  className?: string;
  /** 外层 `role="group"` 的 aria-label，默认「日志筛选」。 */
  groupLabel?: string;
  /** 级别与时间之间那条 `.logs-chip-sep` 分隔线（聚合页现状有，插件卡没有）。 */
  separator?: boolean;
  /** 右侧附加控件（留给下一轮的导出按钮）。 */
  extra?: ReactNode;
};

/**
 * 聚合页那一排：搜索 → 级别 chip →（分隔线）→ 时间 chip。
 *
 * 插件卡不用它：那边搜索框在 `.plugin-logs-sessions` 外面、级别下拉与时间 chip 之间还夹着
 * 「会话范围」chip，套进来就得动 DOM 顺序（见文件头第 3 条）。
 */
export function LogFilters({
  level,
  onLevel,
  levelOptions,
  range,
  onRange,
  rangeOptions,
  search,
  onSearch,
  draft,
  onDraft,
  searchLabel,
  searchPlaceholder,
  searchClassName,
  searchStyle,
  className = 'logs-filters',
  groupLabel = '日志筛选',
  separator = true,
  extra,
  disabled,
}: LogFiltersProps): JSX.Element {
  return (
    <div className={className} role="group" aria-label={groupLabel}>
      <LogSearchBox
        className={searchClassName}
        style={searchStyle}
        value={draft}
        onValue={onDraft}
        committed={search}
        onSubmit={onSearch}
        label={searchLabel}
        placeholder={searchPlaceholder}
        disabled={disabled}
      />
      <LogLevelChips
        level={level}
        onLevel={onLevel}
        options={levelOptions}
        disabled={disabled}
      />
      {separator ? <span className="logs-chip-sep" aria-hidden="true" /> : null}
      <LogRangeChips
        range={range}
        onRange={onRange}
        options={rangeOptions}
        disabled={disabled}
      />
      {extra ? <span className="log-filters-extra">{extra}</span> : null}
    </div>
  );
}