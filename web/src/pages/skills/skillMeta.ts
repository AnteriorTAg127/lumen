/** 技能页共用的小工具：名字校验、字节/时间格式化、模板清单与草稿形状。 */
import { Bug, GitPullRequest, Megaphone } from 'lucide-react';
import { ApiError } from '../../lib/api';
import type { SkillDetail } from '../../lib/types';

/** 编辑器里的草稿：`body` 不含 frontmatter，`allowedTools` 是逗号分隔的白名单。 */
export interface SkillDraft { name: string; description: string; allowedTools: string; body: string }

export interface SkillTemplate {
  name: string; title: string; hint: string;
  description: string; allowedTools: string; body: string;
  icon: typeof Megaphone;
}

/** 后端 `SkillStore` 的同一条规则：小写字母数字开头，只允许 `a-z0-9_-`，1–64 字符。 */
export const SKILL_NAME_RE = /^[a-z0-9][a-z0-9_-]*$/;
export const SKILL_NAME_MAX = 64;
/** 正文上限，与后端一致（256 KiB）。 */
export const BODY_LIMIT = 256 * 1024;
export const BODY_LIMIT_LABEL = `${BODY_LIMIT / 1024} KiB`;

const encoder = new TextEncoder();
export const byteLength = (text: string): number => encoder.encode(text).length;

/** 名字校验：返回中文原因，合法时返回 undefined。 */
export function validateSkillName(name: string): string | undefined {
  const value = name.trim();
  if (!value) return '请填写技能名（目录名）';
  if (value.length > SKILL_NAME_MAX) return `最多 ${SKILL_NAME_MAX} 个字符，当前 ${value.length} 个`;
  if (!/^[a-z0-9]/.test(value)) return '必须以小写字母或数字开头';
  if (!SKILL_NAME_RE.test(value)) return '只能用小写字母、数字、连字符和下划线';
  return undefined;
}

const stamp = new Intl.DateTimeFormat('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', hour12: false });
export const updatedText = (iso: string): string => {
  const value = Date.parse(iso);
  return Number.isFinite(value) ? stamp.format(new Date(value)) : '—';
};

export const sizeText = (bytes: number): string => bytes < 1024
  ? `${bytes} B`
  : bytes < 1024 ** 2 ? `${(bytes / 1024).toFixed(1)} KB` : `${(bytes / 1024 ** 2).toFixed(1)} MB`;

/** 正文用量：`12.3 KiB / 256 KiB`。 */
export const usageText = (bytes: number): string => `${(bytes / 1024).toFixed(1)} KiB / ${BODY_LIMIT_LABEL}`;

export const EMPTY_DRAFT: SkillDraft = { name: '', description: '', allowedTools: '', body: '' };

/** 磁盘上的技能 → 草稿：description 优先取 frontmatter，缺失时退回摘要里的回落值。 */
export function toDraft(detail: SkillDetail): SkillDraft {
  return {
    name: detail.summary.name,
    description: detail.frontmatter.description ?? detail.summary.description,
    allowedTools: detail.frontmatter['allowed-tools'] ?? '',
    body: detail.body,
  };
}

export const sameDraft = (left: SkillDraft, right: SkillDraft): boolean =>
  left.name === right.name && left.description === right.description
  && left.allowedTools === right.allowedTools && left.body === right.body;

export const seedFrom = (template: SkillTemplate): SkillDraft => ({
  name: template.name,
  description: template.description,
  allowedTools: template.allowedTools,
  body: template.body,
});

/** 与知识库页同一套口径：优先展示后端 message，网络层错误单独给网络提示。 */
export const skillError = (error: unknown): string => error instanceof ApiError ? error.message
  : error instanceof TypeError ? '网络请求失败，请检查连接后重试。'
    : error instanceof Error ? error.message : '请求失败，请重试。';

/** 空态里的三个起手模板：名字就是目录名，所以直接用英文短名。 */
export const SKILL_TEMPLATES: readonly SkillTemplate[] = [
  {
    name: 'release-notes',
    title: '发版说明',
    hint: '按提交历史整理成用户能读懂的更新日志',
    description: '按提交历史整理发版说明，按新增/修复/破坏性变更归类。',
    allowedTools: 'fs_read, shell',
    icon: Megaphone,
    body: `# 发版说明

## 输入
- 版本号：\`vX.Y.Z\`
- 区间：上一个 tag 到当前 HEAD

## 步骤
1. 用 \`git log --oneline <last-tag>..HEAD\` 读提交，按 \`feat\` / \`fix\` / \`chore\` / \`docs\` 归类。
2. 面向用户的改动写进「新增」「修复」；纯内部重构最多留一句。
3. 破坏性变更单独放进「升级注意」，并给出迁移动作。
4. 末尾补「已知问题」，没有就写「无」。

## 输出
- 每条一行，动词开头，不超过 60 字。
- 不贴 commit hash，不提内部工单号。
- 版本号与日期放在标题行。`,
  },
  {
    name: 'bug-triage',
    title: '缺陷分诊',
    hint: '把一句抱怨收敛成可复现、可分级的工单',
    description: '把缺陷报告收敛成可复现的工单：复现路径、影响面、优先级。',
    allowedTools: 'fs_read',
    icon: Bug,
    body: `# 缺陷分诊

## 目标
把「某某坏了」变成一张能直接开工的工单。

## 步骤
1. 复述现象：一句话说清「谁在什么操作下看到什么」。
2. 复现：给出最少步骤；条件不足就明确列出缺什么（版本、数据、开关）。
3. 定位初判：贴可疑文件与函数，说明依据；没有依据就写「待验证」。
4. 影响面：受影响的用户、数据、是否有绕过手段。
5. 分级：P0 线上不可用 / P1 主流程受损 / P2 局部异常 / P3 体验问题。
6. 下一步：一条最小修复动作，一条验证方式。

## 约束
- 不猜根因：拿不准的写成待验证假设。
- 不把多个问题塞进一张工单。`,
  },
  {
    name: 'refactor-plan',
    title: '重构计划',
    hint: '把一次重构拆成每步都能编译的小步',
    description: '把一次重构拆成可回滚的小步，并给出每步的验收方式。',
    allowedTools: 'fs_read, shell',
    icon: GitPullRequest,
    body: `# 重构计划

## 目标
行为不变，结构变好；每一步结束都能编译、能跑测试。

## 步骤
1. 现状：列出要动的模块、行数、被谁调用。
2. 目标：说出重构后的形状（接口、职责边界），一句话即可。
3. 边界：明确这次不改的行为，写成「不做」清单。
4. 拆步：每步一次提交，顺序为「先加新路径 → 切换调用方 → 删旧路径」。
5. 验收：每步给出可执行的检查（测试名、命令、快照）。
6. 回滚：指明回滚点与回滚后仍成立的不变量。

## 输出
- 用编号步骤，每步标注影响文件与预计风险。
- 不给笼统的「优化代码」，每条都要能落地。`,
  },
];