import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { t } from "../i18n";
import type { Service } from "../state/types";

const maxHeight = 320;

export function SettingHelp({ label, text, defaultValue, currentValue, switching, onReset, disabled }: {
  label: string;
  text: string;
  defaultValue: string;
  currentValue?: string;
  switching?: Service | "both";
  onReset?: () => void;
  disabled?: boolean;
}) {
  const id = useId();
  const button = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const suppressFocus = useRef(false);
  const [open, setOpen] = useState(false);
  const [pinned, setPinned] = useState(false);

  const cancelTimer = () => clearTimeout(timer.current);
  const close = () => { cancelTimer(); setOpen(false); setPinned(false); };
  const show = () => {
    document.dispatchEvent(new CustomEvent("brimoria-setting-help", { detail: id }));
    setOpen(true);
  };

  useEffect(() => {
    const other = (event: Event) => { if ((event as CustomEvent).detail !== id) close(); };
    document.addEventListener("brimoria-setting-help", other);
    return () => { cancelTimer(); document.removeEventListener("brimoria-setting-help", other); };
  }, [id]);

  useLayoutEffect(() => {
    if (!open) return;
    const position = () => {
      const anchor = button.current?.getBoundingClientRect();
      const box = panel.current;
      if (!anchor || !box) return;
      const gap = 6;
      const below = window.innerHeight - anchor.bottom - gap * 2;
      const above = anchor.top - gap * 2;
      const height = Math.min(box.scrollHeight, maxHeight);
      const down = below >= height || below >= above;
      const shown = Math.max(80, Math.min(height, down ? below : above));
      box.style.maxHeight = `${shown}px`;
      box.style.left = `${Math.max(gap, Math.min(window.innerWidth - box.offsetWidth - gap, anchor.left - 12))}px`;
      box.style.top = `${down ? anchor.bottom + gap : anchor.top - shown - gap}px`;
    };
    const outside = (event: PointerEvent) => {
      const target = event.target as Node;
      if (!button.current?.contains(target) && !panel.current?.contains(target)) close();
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      event.stopPropagation();
      suppressFocus.current = true;
      button.current?.focus();
      suppressFocus.current = false;
      close();
    };
    position();
    document.addEventListener("pointerdown", outside);
    document.addEventListener("keydown", escape, true);
    window.addEventListener("resize", position);
    window.addEventListener("scroll", position, true);
    return () => {
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("keydown", escape, true);
      window.removeEventListener("resize", position);
      window.removeEventListener("scroll", position, true);
    };
  }, [open]);

  const about = t("help.about", { setting: label });
  return <span className="setting-help">
    <button ref={button} type="button" className="btn small setting-help-button" aria-label={about}
      aria-haspopup="dialog" aria-controls={open ? id : undefined} aria-describedby={open ? `${id}-description` : undefined} aria-expanded={open}
      onPointerEnter={() => { cancelTimer(); timer.current = setTimeout(show, 400); }}
      onPointerLeave={() => {
        cancelTimer();
        if (!pinned && document.activeElement !== button.current) timer.current = setTimeout(close, 180);
      }}
      onFocus={() => { if (!suppressFocus.current) show(); }}
      onBlur={event => { if (!pinned && !panel.current?.contains(event.relatedTarget)) close(); }}
      onKeyDown={event => {
        if (event.key === "Tab" && !event.shiftKey && open && onReset && !disabled) {
          event.preventDefault();
          panel.current?.querySelector("button")?.focus();
        }
      }}
      onClick={() => { if (pinned) close(); else { show(); setPinned(true); } }}>i</button>
    {open && createPortal(<div ref={panel} id={id} role="dialog" aria-labelledby={`${id}-title`} className="setting-popover"
      onPointerEnter={cancelTimer} onPointerLeave={() => { if (!pinned && !panel.current?.contains(document.activeElement)) close(); }}
      onBlur={event => { if (!panel.current?.contains(event.relatedTarget) && event.relatedTarget !== button.current) close(); }}>
      <h3 id={`${id}-title`}>{label}</h3>
      <div id={`${id}-description`}>
        <p><strong>{t("ui.what")}</strong>{text}</p>
        {switching && <p><strong>{t("ui.effect")}</strong>{(switching === "codex" || switching === "both") && t("help.codexSwitches")}
          {switching === "both" && " "}{(switching === "claude" || switching === "both") && t("help.claudeSwitches")}</p>}
        <p>{t("help.default", { value: defaultValue })}</p>
      </div>
      {onReset && <button type="button" className="btn small" disabled={disabled} onClick={() => { button.current?.focus(); close(); onReset(); }}>{t("setting.reset")}</button>}
      <footer><span>{t("ui.closeHelp")}</span>{currentValue != null && <span>{t("ui.currentValue", { value: currentValue })}</span>}</footer>
    </div>, button.current?.closest("dialog") ?? document.body)}
  </span>;
}
