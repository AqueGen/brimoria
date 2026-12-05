import { useId, useState, type MouseEvent } from "react";
import { serviceName } from "./automationText";
import { SettingHelp } from "./SettingHelp";
import { t } from "../i18n";
import { MAX_POSITION, orderError, positionKey, type Edit, type OrderController, type OrderView } from "../state/accountOrder";
import type { AccountView, Service } from "../state/types";

const name = (account: AccountView) => account.provider?.alias ?? account.email;
const valid = (value: string) => /^\d+$/.test(value) && Number(value) >= 1 && Number(value) <= MAX_POSITION;

function useEdit(order: OrderController) {
  const [error, setError] = useState<unknown>();
  const [busy, setBusy] = useState(false);
  const change = async (edit: Edit, trigger?: MouseEvent<HTMLButtonElement>) => {
    if (busy) return;
    const button = trigger?.currentTarget;
    setBusy(true);
    setError(undefined);
    try { return await order.update(edit); }
    catch (error) { setError(error); }
    finally {
      setBusy(false);
      if (button) requestAnimationFrame(() => { if (document.activeElement === document.body && button.isConnected) button.focus(); });
    }
  };
  return { change, busy, error: error ? orderError(error) : null };
}

export function ProviderOrdering({ order }: { order: OrderController }) {
  const { change, busy, error } = useEdit(order);
  const [undo, setUndo] = useState<number>();
  return <section className="settings-card">
    <div className="setting-row form-row order-provider">
      <div className="setting-label">
        <span>{t("ui.firstProvider")}</span>
        <SettingHelp label={t("ui.firstProvider")} text={t("order.helpProviders")} defaultValue={t("order.defaultProviders")}
          currentValue={serviceName(order.view.providers[0])}
          onReset={order.view.providers[0] === "claude" ? () => {
            void change({ op: "resetProviders" }).then(view => { if (view) setUndo(view.revision); });
          } : undefined} disabled={busy} />
        {error && <small role="alert" className="err">{error}</small>}
      </div>
      <div className="segmented" role="group" aria-label={t("ui.firstProvider")}>
        {(["claude", "codex"] as const).map(service => <button key={service} className="btn small"
          aria-pressed={order.view.providers[0] === service} disabled={busy} onClick={async event => {
            if (order.view.providers[0] !== service) {
              const next = await change({ op: "swapProviders" }, event);
              if (next) setUndo(next.revision);
            }
          }}>{serviceName(service)}</button>)}
      </div>
    </div>
    {undo === order.view.revision && <div className="settings-toast"><span role="status">{t("setting.saved")}</span>
      <button className="btn small" disabled={busy} onClick={async event => {
        if (await change({ op: "swapProviders" }, event)) setUndo(undefined);
      }}>{t("ui.undo")}</button>
      <button type="button" className="btn small" aria-label={t("app.dismiss")} onClick={() => setUndo(undefined)}>×</button>
    </div>}
  </section>;
}

export function AccountOrderReset({ order, service }: { order: OrderController; service: Service }) {
  const { change, busy, error } = useEdit(order);
  return <div className="setting-row order-reset">
    <span role="alert">{error}</span>
    <SettingHelp label={t("order.title")} text={t("order.helpAccounts")} defaultValue={t("order.defaultAccounts")} />
    <button className="btn small" aria-disabled={busy} onClick={event => void change({ op: "resetAccounts", service }, event)}>{t("order.resetAccounts")}</button>
  </div>;
}

export function enrollmentPosition(value: string, order: OrderView | undefined) {
  return order && valid(value) ? { position: Number(value), revision: order.revision } : undefined;
}

export function EnrollmentPosition({ value, setValue, order, service, accounts }: {
  value: string; setValue: (value: string) => void; order: OrderView; service: Service; accounts: AccountView[];
}) {
  const description = useId();
  const position = enrollmentPosition(value, order);
  const id = position && order[service][String(position.position)];
  const occupant = id && accounts.find(a => positionKey(a) === id);
  return <div className="setting-row enrollment-position">
    <label>{t("order.enrollment")}<input type="number" min={1} max={MAX_POSITION} value={value}
      placeholder={t("order.append")} aria-invalid={!!value && !position} aria-describedby={description}
      onChange={event => setValue(event.target.value)} /></label>
    <SettingHelp label={t("order.enrollment")} text={t("order.helpEnrollment")} defaultValue={t("order.append")} />
    <small id={description} className="quiet" role="status">{position &&
      (id ? t("order.occupied", { account: occupant ? name(occupant) : t("details.unknown"), n: position.position })
        : t("order.free", { n: position.position }))}</small>
  </div>;
}
