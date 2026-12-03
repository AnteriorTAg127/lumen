/**
 * 候选技能（draft）面板：模型在任务里用 `skill_draft` 沉淀的经验草稿，等人 review。
 *
 * 这里的四个动作（查看 / 采纳 / 丢弃 / 批量清理）全都只在人这边发生——模型没有采纳工具，
 * 所以这块面板是草稿进入技能清单的唯一闸门：采纳会真的把草稿落成 SKILL.md。
 *
 * 候选有 200 条上限，光靠逐条丢弃会让死草稿把位置占满：所以按「多久没动」分了三档
 * （新鲜 / 陈旧 / 沉睡），并把「清理 N 天没动的」当成一个先预览、再确认的批量动作。
 */
import { ArrowUpRight, CircleAlert, Eraser, FileText, Moon, Trash2 } from 'lucide-react';
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Modal } from '../../components/Modal';
import { ApiError, api } from '../../lib/api';
import type { DraftBucket, SkillDetail, SkillDraftDetail, SkillDraftSummary } from '../../lib/types';
import { sizeText, skillError, updatedText } from './skillMeta';

interface Props {
  /** 外部想强制重读时递增（例如别处新建了候选）。 */
  reloadKey?: number;
  notify: (message: string, error?: boolean) => void;
  /** 采纳成功：父级把新技能塞进清单 / 计数，并保持「已选中」的一致。 */
  onPromoted: (skill: SkillDetail) => void;
}

/** 确认浮层的三种情形：采纳撞上同名技能、丢弃草稿、批量清理。 */
type Confirming =
  | { kind: 'overwrite'; name: string }
  | { kind: 'delete'; name: string }
  | { kind: 'purge'; matched: number; names: string[] };

/** 筛选值：`all` 之外直接复用后端的分档名，前端不再自己算「几天算陈旧」。 */
type BucketFilter = 'all' | DraftBucket;

/** 批量清理的口径：30 天没动（与 `sleeping` 档同一条边界）。 */
const PURGE_DAYS = 30;

const BUCKETS: { key: BucketFilter; label: string }[] = [
  { key: 'all', label: '全部' },
  { key: 'fresh', label: '新鲜' },
  { key: 'stale', label: '陈旧' },
  { key: 'sleeping', label: '沉睡' },
];

/**
 * 提议者标签：`session:<id>` 是模型在会话里沉淀的，界面上说「来自会话 」就够了，
 * 别把机器 id 直接糊到人脸上；其它来源（导入、手写）原样显示。
 */
function proposerText(by: string): string {
  const value = (by || '').trim();
  if (!value) return '来源未知';
  if (value.startsWith('session:')) return '来自会话';
  if (value.startsWith('agent:')) return `来自 ${value.slice(6) || '智能体'}`;
  return value;
}

/** 「来自会话 · 12-02 18:40」——时间按本地时区渲染（proposedAt 是 UTC）。 */
function proposedText(item: SkillDraftSummary): string {
  return `${proposerText(item.proposedBy)} · ${updatedText(item.proposedAt)}`;
}

export function SkillDrafts({ reloadKey = 0, notify, onPromoted }: Props): JSX.Element {
  const [items, setItems] = useState<SkillDraftSummary[]>([]);
  const [count, setCount] = useState(0);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string>();
  const [version, setVersion] = useState(0);
  const [bucket, setBucket] = useState<BucketFilter>('all');
  const [view, setView] = useState<{ name: string; detail?: SkillDraftDetail }>();
  const [viewLoading, setViewLoading] = useState(false);
  const [confirming, setConfirming] = useState<Confirming>();
  const [busy, setBusy] = useState<string>();
  const [purging, setPurging] = useState(false);

  const reload = useCallback(() => setVersion(value => value + 1), []);

  useEffect(() => {
    let live = true;
    setLoading(true);
    setError(undefined);
    // 一次全量拉取：四个 chip 的计数都从这一份算，切换分档只在前端过滤（不再为每档发一次请求）。
    api.skillDrafts()
      .then(result => {
        if (!live) return;
        setItems(result.items);
        setCount(result.count);
      })
      .catch((reason: unknown) => { if (live) setError(skillError(reason)); })
      .finally(() => { if (live) setLoading(false); });
    return () => { live = false; };
  }, [version, reloadKey]);

  // 「查看」是只读浮层：按需拉全文，没拉到之前给一句「正在读取」而不是空白。
  useEffect(() => {
    if (!view || view.detail) return;
    let live = true;
    setViewLoading(true);
    api.skillDraft(view.name)
      .then(detail => { if (live) setView(current => (current && current.name === detail.name ? { ...current, detail } : current)); })
      .catch((reason: unknown) => {
        if (!live) return;
        setView(undefined);
        notify(skillError(reason), true);
      })
      .finally(() => { if (live) setViewLoading(false); });
    return () => { live = false; };
  }, [view, notify]);

  /** 四个 chip 的计数：全部 = 列表长度，其余按每条自带的 `bucket` 累加。 */
  const counts = useMemo(() => {
    const result: Record<BucketFilter, number> = { all: items.length, fresh: 0, stale: 0, sleeping: 0 };
    for (const item of items) {
      if (item.bucket === 'fresh' || item.bucket === 'stale' || item.bucket === 'sleeping') result[item.bucket] += 1;
    }
    return result;
  }, [items]);

  const visible = bucket === 'all' ? items : items.filter(item => item.bucket === bucket);

  async function promote(name: string, overwrite = false): Promise<void> {
    setBusy(name);
    try {
      const result = await api.promoteSkillDraft(name, overwrite);
      setConfirming(undefined);
      setView(undefined);
      // 采纳后候选少一条、技能多一条：本地刷新候选，技能清单交给父级。
      setItems(current => current.filter(item => item.name !== name));
      setCount(current => Math.max(0, current - 1));
      reload();
      onPromoted(result.skill);
      notify(`已采纳为技能 ${name}`);
    } catch (reason) {
      // 409 是「同名技能已存在」这一种可修复的失败：问一句要不要覆盖，别把错误甩给人。
      if (reason instanceof ApiError && reason.status === 409) setConfirming({ kind: 'overwrite', name });
      else notify(skillError(reason), true);
    } finally {
      setBusy(undefined);
    }
  }

  async function discard(name: string): Promise<void> {
    setBusy(name);
    try {
      await api.deleteSkillDraft(name);
      setConfirming(undefined);
      if (view?.name === name) setView(undefined);
      setItems(current => current.filter(item => item.name !== name));
      setCount(current => Math.max(0, current - 1));
      reload();
      notify(`已丢弃候选技能 ${name}`);
    } catch (reason) {
      notify(skillError(reason), true);
    } finally {
      setBusy(undefined);
    }
  }

  /**
   * 批量清理的第一步：`dryRun` 只问「会删哪些」，一条都不动。
   *
   * 命中 0 条就直接说「没有 N 天没动的候选」——先预览的意义就是不让人对着空确认框点两次；
   * 命中若干条才开浮层，把名字（前 5 个）摊开给人看。
   */
  async function previewPurge(): Promise<void> {
    setPurging(true);
    try {
      const report = await api.purgeSkillDrafts(PURGE_DAYS, true);
      if (report.matched === 0) {
        notify(`没有 ${PURGE_DAYS} 天没动的候选`);
        return;
      }
      setConfirming({ kind: 'purge', matched: report.matched, names: report.names });
    } catch (reason) {
      notify(skillError(reason), true);
    } finally {
      setPurging(false);
    }
  }

  /** 第二步：确认之后才真删（`dryRun: false`），删完重拉列表让四个计数一起归位。 */
  async function purge(): Promise<void> {
    setPurging(true);
    try {
      const report = await api.purgeSkillDrafts(PURGE_DAYS, false);
      setConfirming(undefined);
      reload();
      notify(`已清理 ${report.deleted} 个候选`);
    } catch (reason) {
      notify(skillError(reason), true);
    } finally {
      setPurging(false);
    }
  }

  return <section className="skill-drafts" data-skill-drafts aria-label="候选技能">
    <header className="skill-drafts-head">
      <div className="skill-drafts-title">
        <span className="skill-drafts-icon"><FileText size={15} aria-hidden="true"/></span>
        <div>
          <h2>候选技能 <span className="skill-drafts-badge" data-draft-count={count} title={`${count} 条候选`}>{count}</span></h2>
          <p>模型沉淀的草稿，采纳后才进入技能清单</p>
        </div>
      </div>
      <div className="skill-drafts-buckets" role="group" aria-label="按沉睡程度筛选候选">
        {BUCKETS.map(meta => <button key={meta.key} type="button"
          className={`skill-draft-bucket${bucket === meta.key ? ' is-active' : ''}`}
          data-draft-bucket={meta.key}
          aria-pressed={bucket === meta.key}
          onClick={() => setBucket(meta.key)}>
          {meta.label}
          <span className="skill-draft-bucket-count" data-draft-bucket-count={meta.key}>{counts[meta.key]}</span>
        </button>)}
      </div>
    </header>

    {error && <div className="skill-drafts-error" data-draft-error>
      <CircleAlert size={14} aria-hidden="true"/>
      <span>{error}</span>
      <button type="button" className="skills-button" data-draft-retry onClick={reload}>重试</button>
    </div>}

    {!error && loading && items.length === 0 && <div className="skill-drafts-loading" aria-live="polite">
      <span className="skills-item is-ghost" aria-hidden="true"/>
      <p>正在读取候选技能…</p>
    </div>}

    {!error && !loading && items.length === 0 && <p className="skill-drafts-empty" data-drafts-empty="all">
      还没有候选技能——模型可以在任务里用 <code>skill_draft</code> 沉淀经验
    </p>}

    {/* 「这一档没有」和「一条候选都没有」是两件事：分档为空时别让人以为草稿全丢了。 */}
    {!error && !loading && items.length > 0 && visible.length === 0 && <p className="skill-drafts-empty" data-drafts-empty={bucket}>
      这一档没有候选——{counts.all} 条草稿都在别的档，切回「全部」看
    </p>}

    {visible.length > 0 && <ul className="skill-drafts-list">
      {visible.map(item => {
        const working = busy === item.name;
        const sleeping = item.bucket === 'sleeping';
        return <li key={item.name} className={`skill-drafts-row${sleeping ? ' is-sleeping' : ''}`}
          data-draft-name={item.name} data-draft-bucket-of={item.bucket}>
          <div className="skill-drafts-main">
            <div className="skill-drafts-row-head">
              <b>{item.name}</b>
              {/* 沉睡不只用颜色标：带「沉睡」两个字，色觉不同的人也能读出来。 */}
              {sleeping && <span className="skill-draft-sleeping" title={`${item.ageDays} 天没动：可以考虑清理`}>
                <Moon size={11} aria-hidden="true"/> 沉睡
              </span>}
              {item.warnings.length > 0 && <span className="skill-drafts-warn" title={item.warnings.join('\n')}>
                <CircleAlert size={12} aria-hidden="true"/> {item.warnings.length} 个提示
              </span>}
            </div>
            <p className="skill-drafts-desc">{item.description || '（这条草稿没有写说明）'}</p>
            <div className="skill-drafts-meta">
              <span className="skill-draft-age" data-draft-age={item.ageDays}>{item.ageDays} 天没动</span>
              <span title={item.proposedBy}>{proposedText(item)}</span>
              <span>{sizeText(item.bytes)}</span>
              {/* 会话 id 是排查用的线索，加个前缀免得被人当成乱码；完整的 id 留在 title 里。 */}
              {item.sourceSession && <span className="skill-drafts-session" title={`来源会话 ${item.sourceSession}`}>
                会话 {item.sourceSession.length > 10 ? `${item.sourceSession.slice(0, 10)}…` : item.sourceSession}
              </span>}
            </div>
          </div>
          <div className="skill-drafts-actions">
            <button type="button" className="skills-button" data-draft-open={item.name} disabled={working} onClick={() => setView({ name: item.name })}>
              <FileText size={13} aria-hidden="true"/> 查看
            </button>
            <button type="button" className="skills-button is-primary" data-draft-promote={item.name} disabled={working} onClick={() => void promote(item.name)}>
              <ArrowUpRight size={13} aria-hidden="true"/> {working ? '采纳中…' : '采纳'}
            </button>
            <button type="button" className="skills-button is-danger" data-draft-discard={item.name} disabled={working} onClick={() => setConfirming({ kind: 'delete', name: item.name })}>
              <Trash2 size={13} aria-hidden="true"/> 丢弃
            </button>
          </div>
        </li>;
      })}
    </ul>}

    {items.length > 0 && <div className="skill-drafts-foot">
      <button type="button" className="skills-button skill-drafts-purge" data-drafts-purge={PURGE_DAYS}
        disabled={purging} onClick={() => void previewPurge()}>
        <Eraser size={13} aria-hidden="true"/> 清理 {PURGE_DAYS} 天没动的候选
      </button>
      <span className="skill-drafts-hint">先看要删哪些，确认后才真的删</span>
    </div>}

    {view && <Modal title={`候选技能 · ${view.name}`} className="skills-dialog skill-drafts-view" explicit onClose={() => setView(undefined)}>
      <div className="skill-drafts-view-body" data-draft-view={view.name}>
        {view.detail
          // 只读、不渲染：这里要的是「模型到底写了什么」的原文，不是排版效果。
          ? <pre className="skill-drafts-source">{view.detail.body}</pre>
          : <p className="skill-drafts-hint">{viewLoading ? '正在读取草稿全文…' : '草稿还没读出来。'}</p>}
      </div>
      <div className="modal-actions">
        <button type="button" className="skills-button" data-focus data-draft-view-close onClick={() => setView(undefined)}>关闭</button>
      </div>
    </Modal>}

    {confirming?.kind === 'overwrite' && <Modal title="技能已存在" className="skills-dialog" explicit
      onClose={() => setConfirming(undefined)} onEnter={() => void promote(confirming.name, true)}>
      <p className="skills-dialog-text">技能已存在，要用草稿覆盖它吗？</p>
      <p className="skill-drafts-hint"><code>{confirming.name}</code> 已有的 SKILL.md 会被这条草稿整份替换。</p>
      <div className="modal-actions">
        <button type="button" className="skills-button" data-focus onClick={() => setConfirming(undefined)}>取消</button>
        <button type="button" className="skills-button is-danger" data-draft-overwrite disabled={busy === confirming.name} onClick={() => void promote(confirming.name, true)}>
          {busy === confirming.name ? '正在覆盖…' : '覆盖采纳'}
        </button>
      </div>
    </Modal>}

    {confirming?.kind === 'delete' && <Modal title="丢弃候选" className="skills-dialog" explicit
      onClose={() => setConfirming(undefined)} onEnter={() => void discard(confirming.name)}>
      <p className="skills-dialog-text">要丢弃 <code>{confirming.name}</code> 这条草稿吗？丢弃后不能撤销。</p>
      <div className="modal-actions">
        <button type="button" className="skills-button" data-focus onClick={() => setConfirming(undefined)}>取消</button>
        <button type="button" className="skills-button is-danger" data-draft-discard-confirm disabled={busy === confirming.name} onClick={() => void discard(confirming.name)}>
          {busy === confirming.name ? '正在丢弃…' : '确认丢弃'}
        </button>
      </div>
    </Modal>}

    {confirming?.kind === 'purge' && <Modal title={`清理 ${PURGE_DAYS} 天没动的候选`} className="skills-dialog" explicit
      onClose={() => setConfirming(undefined)} onEnter={() => void purge()}>
      <p className="skills-dialog-text">要清掉 <b>{confirming.matched}</b> 条 {PURGE_DAYS} 天没动的候选吗？删除后不能撤销。</p>
      {/* 名字只列前 5 个：这是「确认要删的是哪一类」，不是让人逐条核对 200 行。 */}
      <ul className="skill-drafts-purge-names" data-drafts-purge-names>
        {confirming.names.slice(0, 5).map(name => <li key={name}><code>{name}</code></li>)}
        {confirming.names.length > 5 && <li className="skill-drafts-purge-more">等 {confirming.matched} 个</li>}
      </ul>
      <div className="modal-actions">
        <button type="button" className="skills-button" data-focus onClick={() => setConfirming(undefined)}>取消</button>
        <button type="button" className="skills-button is-danger" data-drafts-purge-confirm disabled={purging} onClick={() => void purge()}>
          {purging ? '正在清理…' : `清理 ${confirming.matched} 个`}
        </button>
      </div>
    </Modal>}

  </section>;
}
