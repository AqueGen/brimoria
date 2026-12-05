import { useEffect, useRef, useState } from "react";
import { errorMessage, t } from "../i18n";
import { call, listen } from "../state/tauri";
import type { Service } from "../state/types";
import { orderError, type Placement } from "../state/accountOrder";

interface Done {
  ok: boolean;
  key?: string;
  error?: string;
}

const ANSI_RE = /\x1b\[[0-9;]*m/g;
const URL_RE = /https?:\/\/[^\s"'<>]+/;
const CODE_RE = /\b[A-Z0-9]{4,}-[A-Z0-9]{4,}\b/;

function copy(text: string) {
  navigator.clipboard?.writeText(text).catch(() => {});
}

export function LoginPanel({
  service = "codex",
  masked = false,
  placement,
  enrollmentOnly = false,
  onClose,
  onAdded,
  onError,
}: {
  service?: Service;
  masked?: boolean;
  placement?: Placement;
  enrollmentOnly?: boolean;
  onClose: () => void;
  onAdded: (key: string) => void;
  onError: (message: string) => void;
}) {
  const [lines, setLines] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [details, setDetails] = useState(false);
  const [phase, setPhase] = useState("waiting_for_browser");
  const [claudeUrl, setClaudeUrl] = useState<string>();
  const [needsCode, setNeedsCode] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [feedback, setFeedback] = useState<{ text: string; error?: boolean }>();
  const codeInput = useRef<HTMLInputElement>(null);
  const [cancelling, setCancelling] = useState(false);
  const started = useRef(false);

  useEffect(() => {
    let live = true;
    const offs: (() => void)[] = [];
    const track = (p: Promise<() => void>) =>
      p.then((off) => {
        if (live) offs.push(off);
        else off();
      });
    Promise.all([
      track(listen<{service: Service; phase: string}>("login-progress", e => {if (e.service === service) setPhase(e.phase);})),
      ...(service === "claude" ? [track(listen<{ kind: "browser"; url: string } | { kind: "code" } | { kind: "rejected" }>("claude-login-prompt", prompt => {
        if (prompt.kind === "browser") setClaudeUrl(prompt.url);
        else if (prompt.kind === "code") setNeedsCode(true);
        else setFeedback({ text: t("login.claudeCodeRejected"), error: true });
      }))] : []),
      track(
        listen<{ line: string }>("login-output", (e) =>
          setLines((l) => [...l, e.line.replace(ANSI_RE, "")]),
        ),
      ),
      track(
        listen<Done>("login-done", (d) => {
          if (d.ok) onAdded(d.key ?? "account");
          else setError(d.error === "login.claudeTimeout" ? t("login.claudeTimeout")
            : d.error ? (d.error.startsWith("order.") ? orderError(d.error) : errorMessage(d.error)) : t("login.failed"));
        }),
      ),
    ])
      .then(() => {
        if (!live || started.current) return;
        started.current = true;
        const enrollment = { ...(placement && { placement }), ...(enrollmentOnly && { enrollmentOnly }) };
        return service === "codex" ? (placement || enrollmentOnly ? call("start_codex_login", enrollment) : call("start_codex_login"))
          : call("start_account_login", {service, alias:null, ...enrollment});
      })
      .catch((e) => {
        if (!live) return;
        onClose();
        onError(String(e));
      });
    return () => {
      live = false;
      offs.forEach((off) => off());
    };
  }, [onAdded, onClose, onError, service, placement, enrollmentOnly]);

  const text = lines.join("\n");
  const url = text.match(URL_RE)?.[0].replace(/[.,)]+$/, "");
  const code = text.match(CODE_RE)?.[0];
  const latest = [...lines].reverse().find((l) => l.trim() && !URL_RE.test(l) && !(code && l.includes(code)))?.trim();
  const status = latest === "Starting device code sign-in" ? t("login.starting")
    : !latest || latest === "Waiting for sign-in..." ? t("login.waiting") : latest;
  const claudeStatus = phase === "verifying" ? t("login.verifying")
    : claudeUrl ? t("login.browser") : needsCode ? t("login.claudeNoLink") : t("login.waitingForLink");

  const openBrowser = async () => {
    setFeedback(undefined);
    try { await call("open_claude_login_url"); }
    catch { setFeedback({ text: t("login.claudeOpenFailed"), error: true }); }
  };
  const copyLink = async () => {
    if (!claudeUrl) return;
    try {
      await navigator.clipboard.writeText(claudeUrl);
      setFeedback({ text: t("login.linkCopied") });
    } catch { setFeedback({ text: t("login.linkCopyFailed"), error: true }); }
  };
  const submitCode = async () => {
    const input = codeInput.current;
    if (!input || submitting) return;
    const code = input.value.trim();
    input.value = "";
    setSubmitting(true);
    setFeedback(undefined);
    try {
      await call("submit_claude_login_code", { code });
      setFeedback(current => current?.error ? current : { text: t("login.claudeCodeSent") });
    } catch (e) {
      setFeedback({ text: t(e === "login.invalidClaudeCode" ? "login.invalidClaudeCode" : "login.claudeInputUnavailable"), error: true });
      input.focus();
    } finally { setSubmitting(false); }
  };

  const cancel = async () => {
    setCancelling(true);
    try {await call("cancel_account_login"); onClose();}
    catch (e) {onError(String(e));}
    finally {setCancelling(false);}
  };

  return (
    <div className="login-panel">
      <h3>{t(service === "claude" ? "login.claudeTitle" : "login.title")}</h3>
      {service === "claude" && claudeUrl && !error && phase !== "verifying" && <>
        <code className="claude-login-url mono" title={claudeUrl}>{claudeUrl}</code>
        <div className="panel-actions">
          <button className="btn pri" onClick={() => void openBrowser()}>{t("login.openBrowser")}</button>
          <button className="btn" onClick={() => void copyLink()}>{t("login.copyLink")}</button>
        </div>
      </>}
      {service === "claude" && needsCode && !error && phase !== "verifying" && <form className="claude-login-code" onSubmit={event => { event.preventDefault(); void submitCode(); }}>
        <label>{t("login.pasteClaudeCode")}
          <input ref={codeInput} type="password" autoComplete="off" maxLength={2048} required readOnly={submitting} />
        </label>
        <button className="btn" disabled={submitting}>{t("login.submitClaudeCode")}</button>
      </form>}
      {service === "codex" && url && (
        <div className="kv">
          <span className="k">{t("login.open")}</span>
          <code className="mono">{url}</code>
          <button className="btn small" onClick={() => copy(url)}>
            {t("login.copy")}
          </button>
        </div>
      )}
      {service === "codex" && code && (
        <div className="kv">
          <span className="k">{t("login.code")}</span>
          <code className="mono code">{code}</code>
          <button className="btn small" onClick={() => copy(code)}>
            {t("login.copy")}
          </button>
        </div>
      )}
      {!error && (service !== "claude" || claudeStatus) && <p className="quiet status" role="status">{service === "claude" ? claudeStatus : masked ? t("login.waiting") : status}</p>}
      {details && !masked && <pre className="log mono">{text}</pre>}
      {feedback && <p className={feedback.error ? "err" : "quiet"} role={feedback.error ? "alert" : "status"}>{feedback.text}</p>}
      {error && <p className="err" role="alert">{masked && service !== "claude" ? t("login.failed") : error}</p>}
      <div className="panel-actions">
        {service === "codex" && <button className="btn small" onClick={() => setDetails((d) => !d)}>
          {details ? t("login.hide") : t("login.show")}
        </button>}
        {error ? (
          <button className="btn" onClick={onClose}>
            {t("login.close")}
          </button>
        ) : (
          <button className="btn" disabled={cancelling} onClick={() => void cancel()}>
            {t("login.cancel")}
          </button>
        )}
      </div>
    </div>
  );
}
