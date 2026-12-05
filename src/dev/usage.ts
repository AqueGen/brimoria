const kinds = (seed: number) => {
  const input = 20_000 * seed, cacheWrite = 90_000 * seed, output = 30_000 * seed;
  return { total: input + cacheWrite + output, input, cacheWrite, cacheRead: 4_000_000 * seed, output, reasoning: 0 };
};

export function fixtureUsage(args?: Record<string, unknown>) {
  const service = args?.service === "claude" ? "claude" : "codex";
  const keys = service === "claude" ? ["8c960858-ea16-4f84-abf9-a44ba472a989", "10000000-0000-4000-8000-000000000001"] : ["bb92fd32-8e94-4955-90ee-c2ec1b72394b", "175f55d4-17ec-43b1-ac70-ad55b76c50cb"];
  const filter = (args?.accounts as string[] | null | undefined) ?? [...keys, "untracked", "unknown"];
  const count = args?.range === "day" ? 24 : args?.range === "month" ? 30 : 7;
  const step = args?.range === "day" ? 3600 : 86_400;
  const end = Math.floor(Date.now() / 1000 / step) * step;
  const sum = (a: ReturnType<typeof kinds>, b: ReturnType<typeof kinds>) =>
    Object.fromEntries(Object.keys(a).map(k => [k, a[k as keyof typeof a] + b[k as keyof typeof b]])) as typeof a;
  const buckets = Array.from({ length: count }, (_, i) => ({
    start: end - (count - 1 - i) * step,
    perAccount: Object.fromEntries([...keys, "untracked", "unknown"].filter(k => filter.includes(k)).map((k, n) => [k, kinds(1 + ((i * 3 + n * 5) % 7))])),
  }));
  const totals: Record<string, ReturnType<typeof kinds>> = {};
  for (const bucket of buckets) for (const [k, v] of Object.entries(bucket.perAccount)) totals[k] = totals[k] ? sum(totals[k], v) : v;
  const paths = ["C:\\projects\\brimoria", "C:\\projects\\notes", "C:\\projects\\site"];
  const all = paths.map((path, i) => ({ path, label: path.split("\\").pop()!, total: 9_000_000 / (i + 1) }));
  return {
    buckets, projects: args?.project ? all.filter(p => p.path === args.project) : all, otherTotal: 400_000, totals,
    progress: { done: 12, total: 12, bytes: 0, running: false, indexed: true }, folderFound: true, folder: "~/.claude/projects",
  };
}

const windowFiveHour = { band: "fiveHour", scope: null };

export function fixtureHistories(args?: Record<string, unknown>) {
  const ids = (args?.ids as string[] | undefined) ?? [];
  const until = Math.floor(Date.now() / 1000);
  const span = args?.range === "month" ? 30 * 86_400 : args?.range === "week" ? 7 * 86_400 : 86_400;
  const from = until - span;
  return ids.map((id, n) => {
    if (n === ids.length - 2 && ids.length > 2) return [id, { Err: "unavailable" }];
    const details = Array.from({ length: 24 }, (_, i) => ({
      at: from + (i + 1) * span / 25, kind: "point", used: Math.min(100, (10 + n * 17 + i * (3 + n)) % 100), cycle: 0,
    }));
    return [id, { Ok: {
      from, until, window: windowFiveHour, windows: [windowFiveHour, { band: "weekly", scope: null }], details,
      latest: [until, details[details.length - 1].used], forecast: { status: "uncertain" }, switchThreshold: 90, partial: false,
    } }];
  });
}

export function fixtureHistory(args?: Record<string, unknown>) {
  const entry = fixtureHistories({ ...args, ids: ["a"] })[0][1] as { Ok: { from: number; until: number; details: { at: number }[] } & Record<string, unknown> };
  const { from, until } = entry.Ok;
  const recent = until - 20 * 3600;
  const details = entry.Ok.details.filter(detail => detail.at >= recent);
  const events = [
    { at: until - 15 * 3600, kind: "incoming" }, { at: until - 6 * 3600, kind: "outgoing" },
    { at: until - 11 * 3600, kind: "gap", through: until - 9 * 3600 },
  ];
  return { ...entry.Ok, from, details: [...details, ...events].sort((a, b) => a.at - b.at), partial: true };
}

export function fixtureSwitches(service: "claude" | "codex", ids: string[]) {
  const now = Math.floor(Date.now() / 1000);
  const flap = Math.floor(now / 60) * 60 - 3 * 3600;
  const records = ids.length < 2 ? [] : [
    { at: flap + 50, id: "s3", service, account: ids[1], target: ids[0], reason: "named" },
    { at: flap + 30, id: "s3b", service, account: ids[0], target: ids[1], reason: "named" },
    { at: flap + 10, id: "s3a", service, account: ids[1], target: ids[0], reason: "named" },
    { at: now - 9 * 3600, id: "s2", service, account: ids[0], target: ids[1], reason: "automatic", trigger: { window: "5h", used: 91.4, threshold: 90 } },
    { at: now - 40 * 3600, id: "s1", service, account: ids[1], target: ids[0], reason: "named" },
  ];
  return [now, { records, next: null }];
}
