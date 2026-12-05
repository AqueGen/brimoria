const paths = {
  accounts: "M4 20v-2a4 4 0 0 1 4-4h8a4 4 0 0 1 4 4v2M16 7a4 4 0 1 1-8 0 4 4 0 0 1 8 0Z",
  resets: "M3 8a3 3 0 0 1 0 6v4h18v-4a3 3 0 0 1 0-6V5H3v3Zm10-3v13",
  history: "M3 12a9 9 0 1 0 3-7M3 4v8h8m1-5v5l4 2",
  usage: "M4 20h16M7 20v-7m5 7V5m5 15v-10",
  settings: "M4 6h16M4 12h16M4 18h16M8 4v4m8 2v4m-6 2v4",
  refresh: "M20 11a8 8 0 1 0-2.3 5.7M20 4v7h-7",
  plus: "M12 5v14M5 12h14",
  down: "m6 9 6 6 6-6",
  back: "m15 6-6 6 6 6",
  more: "M5 12h.01M12 12h.01M19 12h.01",
  grip: "M9 5h.01M15 5h.01M9 12h.01M15 12h.01M9 19h.01M15 19h.01",
  check: "m5 12 5 5 9-10",
  alert: "M12 3l10 18H2zM12 10v5m0 3h.01",
  lock: "M5 11h14v10H5zM8 11V7a4 4 0 0 1 8 0v4",
  close: "m6 6 12 12M18 6 6 18",
};

export function Icon({ name }: { name: keyof typeof paths }) {
  return <svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"
    fill="none" stroke="currentColor" strokeWidth={name === "more" || name === "grip" ? 3 : 1.8} strokeLinecap="round" strokeLinejoin="round">
    <path d={paths[name]} />
  </svg>;
}
