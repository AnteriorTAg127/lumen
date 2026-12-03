/**
 * 技能检索面板：正文级全文检索（索引在服务端，中文按单字 + 双字），点一条命中就打开右侧详情。
 *
 * 三个和页面其余部分共享的约定：
 * - 详情不是这里自己画的：`onOpen` 直接落到 SkillsPage 的「选中技能」，编辑/保存/删除一条都不少；
 * - 失败不弹窗：索引体检只是底栏数字，拉不到就整行不渲染；检索请求失败在面板里给一行说明；
 * - 高亮只认「查询里真实出现的子串」：后端命中可能是 token 命中（例如双字），
 *   整行染色会把不存在的词也点亮，所以这里按查询切词再在命中行里找区间。
 */
import { Search, X } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { api } from '../../lib/api';
import type { SkillIndexStats, SkillSearchResult } from '../../lib/types';
import { skillError } from './skillMeta';

interface SkillSearchProps {
  /** 打开右侧已有的技能详情（复用页面现有的选中逻辑）。 */
  onOpen: (name: string) => void;
}

/** 高亮时切查询词用的分隔符：空白 + 中英文标点，命中行里不会出现这些字符。 */
/** 一条命中最多展示几行正文：再多就把卡片撑爆了。 */
const MAX_HIT_LINES = 3;

const QUERY_SPLIT = /[\s，。、；：！？（）【】《》“”‘’"'`~!@#$%^&*()_+\-=\[\]{}\\|;:,.<>/?]+/u;

interface HighlightPart { text: string; hit: boolean }

/** 把命中行切成「普通 / 高亮」段：只标查询里真实出现过的子串，大小写不敏感。 */
function highlightParts(text: string, query: string): HighlightPart[] {
  const terms = [...new Set(query.split(QUERY_SPLIT).map(term => term.trim()).filter(Boolean))]
    // 长词先找，避免「构建」把「构建流程」切碎。
    .sort((a, b) => b.length - a.length);
  if (terms.length === 0) return [{ text, hit: false }];
  const lower = text.toLowerCase();
  const ranges: Array<[number, number]> = [];
  for (const term of terms) {
    const needle = term.toLowerCase();
    let at = lower.indexOf(needle);
    while (at >= 0) {
      ranges.push([at, at + needle.length]);
      at = lower.indexOf(needle, at + needle.length);
    }
  }
  if (ranges.length === 0) return [{ text, hit: false }];
  ranges.sort((a, b) => a[0] - b[0] || b[1] - a[1]);
  const merged: Array<[number, number]> = [];
  for (const [from, to] of ranges) {
    const last = merged[merged.length - 1];
    if (last && from <= last[1]) last[1] = Math.max(last[1], to);
    else merged.push([from, to]);
  }
  const parts: HighlightPart[] = [];
  let cursor = 0;
  for (const [from, to] of merged) {
    if (from > cursor) parts.push({ text: text.slice(cursor, from), hit: false });
    parts.push({ text: text.slice(from, to), hit: true });
    cursor = to;
  }
  if (cursor < text.length) parts.push({ text: text.slice(cursor), hit: false });
  return parts;
}

export function SkillSearch({ onOpen }: SkillSearchProps): JSX.Element {
  const [query, setQuery] = useState('');
  // 真正发出去的词：输入停下 250ms 才更新，回车立刻更新。
  const [term, setTerm] = useState('');
  const [result, setResult] = useState<SkillSearchResult>();
  const [loading, setLoading] = useState(false);
  const [failure, setFailure] = useState('');
  const [stats, setStats] = useState<SkillIndexStats>();
  const inputRef = useRef<HTMLInputElement>(null);
  const requestId = useRef(0);

  // 索引体检：打开面板拉一次；失败就整行不渲染（接口可能还没落地，不该打断检索）。
  useEffect(() => {
    let live = true;
    api.skillIndex()
      .then(next => { if (live) setStats(next); })
      .catch(() => { /* 底栏只是体检数字，没有也不影响检索 */ });
    return () => { live = false; };
  }, []);

  // 防抖：输入停下 250ms 再查；清空时立刻回到 idle，不发请求。
  useEffect(() => {
    const trimmed = query.trim();
    if (!trimmed) { setTerm(''); return; }
    const timer = window.setTimeout(() => setTerm(trimmed), 250);
    return () => window.clearTimeout(timer);
  }, [query]);

  useEffect(() => {
    if (!term) {
      requestId.current += 1;
      setResult(undefined);
      setFailure('');
      setLoading(false);
      return;
    }
    const id = requestId.current + 1;
    requestId.current = id;
    setLoading(true);
    setFailure('');
    api.searchSkills(term, 10)
      .then(next => { if (id === requestId.current) setResult(next); })
      .catch(reason => {
        if (id !== requestId.current) return;
        setResult(undefined);
        setFailure(skillError(reason));
      })
      .finally(() => { if (id === requestId.current) setLoading(false); });
  }, [term]);

  const trimmed = query.trim();
  const hits = result?.hits ?? [];
  const showResults = trimmed.length > 0 && hits.length > 0;
  const showNone = trimmed.length > 0 && !loading && !failure && result !== undefined && hits.length === 0;
  const summary = result
    ? `${result.total} 个命中 · 扫了 ${result.scanned} 篇 · 索引重读 ${result.refreshed} 篇${result.partial ? `（只显示前 ${result.hits.length} 个）` : ''}`
    : '';

  return <section className="skills-search-panel" aria-label="技能检索">
    <div className="skills-search-panel-head">
      <h2><Search size={14} aria-hidden="true"/> 检索</h2>
      <p>按名字、说明和正文一起查；中文按字与双字切，多个词要同时命中。</p>
    </div>

    <div className="skills-search-field">
      <Search size={15} aria-hidden="true"/>
      <input
        ref={inputRef}
        data-skill-search
        value={query}
        placeholder="搜技能名、说明或正文…"
        aria-label="检索技能"
        autoComplete="off"
        spellCheck={false}
        onChange={event => setQuery(event.target.value)}
        onKeyDown={event => {
          if (event.key !== 'Enter') return;
          event.preventDefault();
          // 回车立即搜：不等防抖，也不允许空查询打扰后端（后端会回 400）。
          setTerm(query.trim());
        }}
      />
      {query && <button type="button" className="skills-icon-button" aria-label="清空检索" onClick={() => {
        setQuery('');
        setTerm('');
        inputRef.current?.focus();
      }}><X size={13}/></button>}
    </div>

    {!trimmed && <p className="skills-search-empty" data-skill-search-empty="idle">输入关键词开始搜索</p>}

    {trimmed.length > 0 && failure && <p className="skills-search-note" data-skill-search-error>{failure}</p>}

    {trimmed.length > 0 && !failure && loading && !showResults && <p className="skills-search-note" data-skill-search-loading>正在检索…</p>}

    {showResults && <>
      <p className="skills-search-summary" data-skill-search-summary>{summary}</p>
      <div className="skills-search-results" data-skill-search-results>
        {hits.map(hit => <button
          key={hit.name}
          type="button"
          className="skills-search-hit"
          data-skill-search-hit={hit.name}
          onClick={() => onOpen(hit.name)}
        >
          <span className="skills-search-hit-head">
            <b>{hit.name}</b>
            {!hit.enabled && <span className="skills-search-off">已停用</span>}
            <span className="skills-search-score" title="命中分">{hit.score}</span>
          </span>
          <span className="skills-search-hit-desc" title={hit.description}>{hit.description || '（没有描述）'}</span>
          {hit.lines.length > 0 && <span className="skills-search-lines">
            {hit.lines.slice(0, MAX_HIT_LINES).map((line, index) => <span className="skills-search-line" key={index}>
              {highlightParts(line, result?.query ?? '').map((part, at) => part.hit
                ? <mark key={at}>{part.text}</mark>
                : <span key={at}>{part.text}</span>)}
            </span>)}
          </span>}
        </button>)}
      </div>
    </>}

    {showNone && <p className="skills-search-empty" data-skill-search-empty="none">没有匹配「{result?.query ?? trimmed}」的技能</p>}

    {stats && <footer className="skills-search-stats" data-skill-index-stats>
      索引 {stats.docs} 篇 · {stats.tokens} 词 · {stats.postings} 倒排项
    </footer>}
  </section>;
}
