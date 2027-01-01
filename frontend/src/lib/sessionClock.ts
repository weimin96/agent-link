/** One deadline calculation for the toolbar, workspace and invitation timer. */
export function remainingSeconds(expiresAt: string | null | undefined, nowMs: number): number | null {
  if (!expiresAt) return null;
  const deadline = Date.parse(expiresAt);
  return Number.isFinite(deadline) ? Math.max(0, Math.floor((deadline - nowMs) / 1000)) : null;
}

/** Elapsed time from the core-published connection instant, not the renewable grant deadline. */
export function connectionDuration(connectedAt: string | undefined, nowMs: number): string {
  const start = connectedAt ? Date.parse(connectedAt) : NaN;
  if (!Number.isFinite(start)) return '待核实';
  const seconds = Math.max(0, Math.floor((nowMs - start) / 1000));
  return [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60].map(value => String(value).padStart(2, '0')).join(':');
}
