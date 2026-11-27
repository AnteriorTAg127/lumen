import { useState } from 'react';
import { ApiError } from '../../lib/api';
import { costApi } from '../../lib/costApi';
import type { PromptReleaseView, PromptTemplateMeta } from '../../lib/types.cost';
import { Modal } from '../Modal';
import { SettingsNotice, useSettingsAction } from '../settings/common';

export function PromptRelease({ name, versions, current, onSaved, onReload }: {
  name: string; versions: PromptTemplateMeta[]; current?: PromptReleaseView;
  onSaved: (release: PromptReleaseView) => void; onReload: () => void;
}) {
  const enabled = versions.filter(version => version.enabled);
  const [stable, setStable] = useState(current?.stableVersion || 0);
  const [canary, setCanary] = useState(current?.canaryVersion ?? 0);
  const [percent, setPercent] = useState(String(current?.canaryVersion ? current.canaryPercent : 10));
  const [previous, setPrevious] = useState(0);
  const [confirm, setConfirm] = useState(false);
  const [conflict, setConflict] = useState(false);
  const action = useSettingsAction();
  const rollbackChoices = enabled.filter(version => version.version !== current?.stableVersion);
  const save = (rollback: boolean) => action.run(async () => {
    const stableVersion = rollback ? previous : stable;
    const canaryVersion = rollback ? null : canary || null;
    const canaryPercent = canaryVersion === null ? 0 : Number(percent);
    if (!enabled.some(version => version.version === stableVersion)) throw Error('请选择已启用的稳定版本。');
    if (canaryVersion !== null && (canaryVersion === stableVersion || !enabled.some(version => version.version === canaryVersion))) throw Error('请选择与稳定版不同的已启用灰度版本。');
    if (canaryVersion !== null && (percent.trim() === '' || !Number.isInteger(canaryPercent) || canaryPercent < 0 || canaryPercent > 100)) throw Error('灰度比例须为 0–100 的整数。');
    try {
      const saved = await costApi.release(name, { stableVersion, canaryVersion, canaryPercent, expectedRevision: current?.revision ?? 0 });
      setConfirm(false);
      onSaved(saved);
      return rollback ? '已回滚并清空灰度' : '发布配置已保存';
    } catch (error) {
      if (error instanceof ApiError && error.status === 409) {
        setConflict(true);
        setConfirm(false);
        throw Error(`发布配置已变更，请刷新版本和发布状态后再提交。${error.message}`);
      }
      throw error;
    }
  });
  const close = () => { if (!action.busy) { setConfirm(false); action.clear(); } };
  return <section className="page-card settings-form">
    <h2>发布与回滚</h2>
    <p className="settings-help">{current?.stableVersion ? `当前发布：稳定版 v${current.stableVersion}，${current.canaryVersion ? `灰度 v${current.canaryVersion}（${current.canaryPercent}%）` : '无灰度'} · 修订 ${current.revision}` : '尚未发布。请先启用至少一个版本，再配置稳定版。'}</p>
    <p className="settings-help">跟随发布的会话由服务端稳定分桶；固定版本的绑定不参与灰度。</p>
    <form className="settings-fields" onSubmit={event => { event.preventDefault(); void save(false); }}>
      <fieldset className="settings-fields" disabled={action.busy || conflict || !enabled.length}>
        <div className="settings-columns">
          <label className="field">稳定版本<select required value={stable || ''} onChange={event => {
            const next = Number(event.target.value);
            setStable(next);
            if (next === canary) setCanary(0);
          }}><option value="">选择已启用版本</option>{enabled.map(version => <option key={version.version} value={version.version}>v{version.version}</option>)}</select></label>
          <label className="field">灰度版本<select value={canary || ''} onChange={event => setCanary(Number(event.target.value))}>
            <option value="">不启用灰度</option>{enabled.filter(version => version.version !== stable).map(version => <option key={version.version} value={version.version}>v{version.version}</option>)}
          </select></label>
          {!!canary && <label className="field">灰度比例（%）<input type="number" required min={0} max={100} step={1} value={percent} onChange={event => setPercent(event.target.value)}/></label>}
        </div>
        <button className="button primary" disabled={!stable}>{action.busy ? '正在保存…' : '保存发布配置'}</button>
      </fieldset>
    </form>
    {!!current?.stableVersion && <div className="settings-fields">
      <label className="field">回滚到已验证的版本<select disabled={action.busy || conflict || !rollbackChoices.length} value={previous || ''} onChange={event => setPrevious(Number(event.target.value))}>
        <option value="">选择版本</option>{rollbackChoices.map(version => <option key={version.version} value={version.version}>v{version.version}</option>)}
      </select></label>
      <button className="button secondary" type="button" disabled={!previous || !rollbackChoices.some(version => version.version === previous) || action.busy || conflict} onClick={() => { action.clear(); setConfirm(true); }}>回滚并清空灰度</button>
    </div>}
    {!confirm && <SettingsNotice notice={action.notice}/>}
    {conflict && <div className="settings-toolbar"><button className="button secondary" type="button" onClick={onReload}>刷新发布状态</button></div>}
    {confirm && <Modal title="确认回滚 Prompt 发布" onClose={close}>
      <p className="settings-modal-copy">将「{name}」的稳定版本切换到 v{previous}，并清空灰度版本和比例。固定版本的绑定与进行中的回合不受影响。</p>
      <SettingsNotice notice={action.notice}/>
      <div className="form-actions"><button data-focus className="button secondary" type="button" disabled={action.busy} onClick={close}>取消</button>
        <button className="button primary" type="button" disabled={action.busy} onClick={() => void save(true)}>{action.busy ? '正在回滚…' : '确认回滚'}</button></div>
    </Modal>}
  </section>;
}
