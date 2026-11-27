const numberFormat = new Intl.NumberFormat('zh-CN');
export const number = (n?: number) => n === undefined ? '—' : numberFormat.format(n);
export const percent = (n?: number) => n === undefined ? '—' : `${(n * 100).toFixed(1)}%`;
export const money = (n?: number) => n === undefined ? '—' : `$${n.toFixed(n < 0.1 ? 4 : 2)}`;
export const time = (date: string) => new Date(date).toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit', hour12: false });
export const localDay = (date: Date) => `${date.getFullYear()}-${date.getMonth() + 1}-${date.getDate()}`;
export const formatUsdFromMicrousd = (value?: number | null, digits = 2) => value == null ? '—' : `$${(value / 1_000_000).toFixed(digits)}`;
export const formatTokens = (value?: number | null) => number(value ?? undefined);
export const formatMs = (value?: number | null) => value == null ? '—' : value < 1000 ? `${number(value)} ms` : `${(value / 1000).toFixed(2)} s`;
