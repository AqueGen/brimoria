import { t } from "../i18n";
import { useState } from "react";
import { EnrollmentPosition, enrollmentPosition } from "./Ordering";
import type { AccountView, Service } from "../state/types";
import type { OrderView, Placement } from "../state/accountOrder";

export type AddKind = "save" | "login" | "import";

const ITEMS = ["login", "save", "import"] as const;

export function AddActions({ onPick, primary = false, service = "codex", order, accounts = [], dialog = false }: {
  onPick: (kind: AddKind, placement?: Placement) => void; primary?: boolean; service?: Service; order?: OrderView; accounts?: AccountView[]; dialog?: boolean;
}) {
  const [position, setPosition] = useState("");
  const placement = enrollmentPosition(position, order);
  return (
    <div className={dialog ? "add-actions dialog-actions" : "add-actions"}>
      {ITEMS.map((kind, n) => (
        <button key={kind} className={`btn${primary && n === 0 && !dialog ? " pri" : ""}`} disabled={kind !== "import" && !!position && !placement}
          onClick={() => onPick(kind, kind === "import" ? undefined : placement)}>
          {dialog ? <><span>{t(kind === "login" ? "ui.addBrowser" : kind === "save" ? "ui.addCurrent" : "legacy.title")}</span>
            <small>{t(kind === "login" ? "ui.addBrowserHelp" : kind === "save" ? "ui.addCurrentHelp" : "ui.addImportHelp")}</small></> :
            kind === "import" ? t("legacy.title") : service === "claude" ? t(kind === "login" ? "add.claudeLogin" : "add.claudeSave") : t(`add.${kind}`)}
        </button>
      ))}
      {order && (dialog ? <details className="enrollment-disclosure"><summary>{t("order.enrollment")}</summary>
        <p className="quiet">{t("ui.enrollmentHint")}</p>
        <EnrollmentPosition value={position} setValue={setPosition} order={order} service={service} accounts={accounts} />
      </details> : <EnrollmentPosition value={position} setValue={setPosition} order={order} service={service} accounts={accounts} />)}
    </div>
  );
}
