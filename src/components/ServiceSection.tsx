import type { ReactNode } from "react";
import { t, tn } from "../i18n";

export function ServiceSection({
  name,
  letter,
  accent,
  actions,
  count,
  active,
  activeFirst,
  children,
}: {
  name: string;
  letter: string;
  accent: string;
  actions?: ReactNode;
  count: number;
  active?: string;
  activeFirst?: boolean;
  children: ReactNode;
}) {
  return (
    <section className="service">
      <header className="svc">
        <span className="logo" style={{ background: accent }}>
          {letter}
        </span>
        <h2>{name}</h2>
        <span className="service-count" title={[tn("ui.accounts", count), active && t("ui.usingAccount", { account: active }), activeFirst && t("ui.activeFirst")].filter(Boolean).join(" · ")}>{tn("ui.accounts", count)}
          {active && <span className="service-active" title={t("ui.usingAccount", { account: active })}> · {t("ui.usingAccount", { account: active })}</span>}
          {activeFirst && <span className="service-order"> · {t("ui.activeFirst")}</span>}
        </span>
        {actions}
      </header>
      {children}
    </section>
  );
}
