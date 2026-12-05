import { useCallback, useEffect, useState } from "react";
import { call, listen } from "./tauri";

interface Ready {
  version: string;
}
type CheckResult = "ready" | "current" | "failed" | "unconfigured" | "skipped";

export interface UpdateHandle {
  version: string | null;
  installing: boolean;
  install: () => Promise<void>;
  configured: boolean | null;
  checking: boolean;
  result: CheckResult | null;
  check: () => Promise<void>;
}

export function useUpdate(): UpdateHandle {
  const [version, setVersion] = useState<string | null>(null);
  const [installing, setInstalling] = useState(false);
  const [configured, setConfigured] = useState<boolean | null>(null);
  const [checking, setChecking] = useState(false);
  const [result, setResult] = useState<CheckResult | null>(null);

  useEffect(() => {
    let live = true;
    let unlisten: (() => void) | undefined;
    listen<Ready>("update-ready", (s) => setVersion(s.version)).then((off) => {
      if (!live) return off();
      unlisten = off;
      return call<Ready | null>("get_update_state").then(s => { if (live && s) setVersion(s.version); });
    }).catch(() => {});
    call<boolean>("update_is_configured").then(value => {
      if (live && typeof value === "boolean") setConfigured(value);
    }).catch(() => { if (live) setConfigured(false); });
    return () => {
      live = false;
      unlisten?.();
    };
  }, []);

  const install = useCallback(async () => {
    setInstalling(true);
    try {
      await call("install_update");
    } catch (e) {
      setInstalling(false);
      throw e;
    }
  }, []);

  const check = useCallback(async () => {
    setChecking(true);
    setResult(null);
    try {
      const status = await call<CheckResult>("check_for_update");
      if (status === "ready") {
        const state = await call<Ready | null>("get_update_state");
        if (state) setVersion(state.version);
      }
      setResult(status);
    } catch { setResult("failed"); }
    finally { setChecking(false); }
  }, []);

  return { version, installing, install, configured, checking, result, check };
}
