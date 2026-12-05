import { useLayoutEffect, useRef, type ReactNode } from "react";

export function SurfaceDialog({ label, children, onDismiss }: { label: string; children: ReactNode; onDismiss?: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    const element = dialog.current!;
    const previous = document.activeElement;
    if (typeof element.showModal === "function") element.showModal();
    else element.setAttribute("open", "");
    element.querySelector<HTMLElement>("[data-initial-focus]")?.focus();
    return () => {
      if (element.open && typeof element.close === "function") element.close();
      if (previous instanceof HTMLElement && previous.isConnected) previous.focus();
    };
  }, []);
  return <dialog ref={dialog} className="surface-dialog" aria-modal="true" aria-label={label}
    onCancel={event => { event.preventDefault(); onDismiss?.(); }}
    onClick={event => {
      if (event.target !== event.currentTarget) return;
      const { top, left, bottom, right } = event.currentTarget.getBoundingClientRect();
      if (event.clientX < left || event.clientX > right || event.clientY < top || event.clientY > bottom) onDismiss?.();
    }}>{children}</dialog>;
}
