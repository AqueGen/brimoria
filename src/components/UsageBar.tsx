export function barLevel(percent: number, blocked: boolean) {
  if (blocked || percent >= 90) return "crit";
  if (percent >= 70) return "warn";
  return "ok";
}

export function UsageBar({ percent, blocked, threshold }: { percent: number; blocked: boolean; threshold?: number }) {
  const width = Math.max(0, Math.min(100, percent));
  return (
    <span className="bar">
      <i data-fill className={barLevel(percent, blocked)} style={{ width: `${width}%` }} />
      {threshold !== undefined && <b className="quota-tick" style={{ left: `${threshold}%` }} />}
    </span>
  );
}
