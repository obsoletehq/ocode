/** Numbers and times as section 4 of docs/DESIGN.md writes them. */

/** `48s`, `1m 12s`, `1h 04m`. */
export function formatElapsed(ms: number): string {
  const seconds = Math.max(0, Math.floor(ms / 1000));
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m ${String(seconds % 60).padStart(2, "0")}s`;
  return `${Math.floor(minutes / 60)}h ${String(minutes % 60).padStart(2, "0")}m`;
}

const oneDecimal = new Intl.NumberFormat("en", { maximumFractionDigits: 1 });

/** `840`, `7K`, `41.2K`, `156K`, `1.2M`. */
export function formatTokens(tokens: number): string {
  if (tokens < 1000) return String(tokens);
  if (tokens < 999_950) return `${oneDecimal.format(tokens / 1000)}K`;
  return `${oneDecimal.format(tokens / 1_000_000)}M`;
}

export function formatMoney(usd: number): string {
  return new Intl.NumberFormat("en", { style: "currency", currency: "USD" }).format(usd);
}

/** Short age for a session row: `now`, `5m`, `3h`, `2d`, then a date. */
export function formatAge(then: number, now: number): string {
  const minutes = Math.floor((now - then) / 60_000);
  if (minutes < 1) return "now";
  if (minutes < 60) return `${minutes}m`;
  if (minutes < 24 * 60) return `${Math.floor(minutes / 60)}h`;
  if (minutes < 7 * 24 * 60) return `${Math.floor(minutes / (24 * 60))}d`;
  return new Intl.DateTimeFormat("en", { day: "numeric", month: "short" }).format(then);
}
