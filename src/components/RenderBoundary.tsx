import { Component, useState, type ReactNode } from "react";
import { t } from "../i18n";

function RecoveryScreen({ detail, onBack }: { detail: string; onBack: () => void }) {
  const [copy, setCopy] = useState<"copied" | "copyFailed">();
  const copyDetails = async () => {
    try {
      await navigator.clipboard.writeText(detail);
      setCopy("copied");
    } catch { setCopy("copyFailed"); }
  };
  return <main className="render-recovery">
    <section className="render-card">
      <div role="alert">
        <h1>{t("crash.title")}</h1>
        <p>{detail}</p>
      </div>
      <div className="strip">
        <button className="btn pri" onClick={onBack}>{t("crash.accounts")}</button>
        <button className="btn" onClick={() => void copyDetails()}>{t("crash.copy")}</button>
      </div>
      {copy && <p role="status">{t(copy === "copied" ? "crash.copied" : "crash.copyFailed")}</p>}
    </section>
  </main>;
}

function FixtureError(): never {
  throw new Error("Simulated render failure");
}

export class RenderBoundary extends Component<{ children: ReactNode; onBack?: () => void; fixtureError?: boolean }, {
  detail: string | null; retried: boolean;
}> {
  state: { detail: string | null; retried: boolean } = { detail: null, retried: false };

  static getDerivedStateFromError(error: unknown) {
    return { detail: error instanceof Error && error.message ? error.message : t("crash.unknown") };
  }

  render() {
    if (this.state.detail) return <RecoveryScreen detail={this.state.detail} onBack={() => {
      this.props.onBack?.();
      this.setState({ detail: null, retried: true });
    }} />;
    if (this.props.fixtureError && !this.state.retried) return <FixtureError />;
    return this.props.children;
  }
}
