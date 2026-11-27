import { ArrowUpRight, Code2, Layers3, ScanLine } from 'lucide-react';
const suggestions = [
  { label: '拆解一个问题', description: '把想法整理成行动清单', prompt: '帮我把一个模糊的项目想法拆解成行动清单。', icon: Layers3, color: 'violet' },
  { label: '写一段代码', description: '从一段带解释的示例开始', prompt: '请用 TypeScript 写一个代码示例，并解释设计思路。', icon: Code2, color: 'cyan' },
  { label: '探索工具调用', description: '看看工具如何执行和审批', prompt: '演示一次项目文件工具调用和审批。', icon: ScanLine, color: 'indigo' },
];
export function Welcome({ onPrompt }: { onPrompt: (prompt: string) => void }) {
  return <div className="welcome">
    <div className="hero-art" aria-hidden="true"><svg viewBox="0 0 176 108" fill="none">
      <path d="M140 38c-4 22-27 43-53 43-22 0-37-16-37-35 0-24 21-40 43-37 27 3 51 10 47 29Z" fill="var(--hero-tint)"/>
      <circle cx="117" cy="27" r="11" fill="var(--hero-tint-alt)"/>
      <ellipse cx="87" cy="90" rx="30" ry="7" fill="var(--hero-tint)" opacity=".65"/>
      <g stroke="var(--hero-line)" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round">
        <path d="M86 89c6-20 10-37 8-54m-6 46c-6-11-18-19-26-22m31 9c6-9 12-14 21-18"/>
        <path d="M94 45c-8-6-10-17-2-24 7 6 9 16 2 24Zm-11 26c-11 2-26-5-31-16 14-2 27 3 31 16Zm15-9c1-11 13-20 25-17-4 11-13 18-25 17Z"/>
      </g>
      <path d="M53 33v7m-3.5-3.5h7m79 16v7m-3.5-3.5h7" stroke="var(--hero-trace)" strokeWidth="1.2" strokeLinecap="round"/>
      <circle cx="41" cy="65" r="2" fill="var(--hero-trace)"/>
    </svg></div>
    <span className="hero-kicker welcome-kicker">Lumen · 本地工作台</span>
    <h1>今天想做点什么？</h1>
    <p>理清一个想法，写点东西，或继续手头的任务。</p>
    <div className="suggestions">{suggestions.map(({ label, description, prompt, icon: Icon, color }) => <button className="suggestion" key={label} onClick={() => onPrompt(prompt)}><span className={`feature-icon ${color}`}><Icon size={17}/></span><ArrowUpRight size={14} className="suggestion-arrow"/><strong>{label}</strong><small>{description}</small></button>)}</div>
    <div className="welcome-hint"><kbd>⌘ / Ctrl</kbd><kbd>↵</kbd><span>发送</span><i/> <kbd>Esc</kbd><span>停止生成</span></div>
  </div>;
}
