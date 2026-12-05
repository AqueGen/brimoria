import { useEffect, useState } from "react";
import { call, listen } from "./tauri";
import type { Snapshot } from "./types";

export function useSnapshot(): Snapshot {
  const [snapshot, setSnapshot] = useState<Snapshot>({ accounts: [], takenAt: 0 });

  useEffect(() => {
    let live = true;
    let unlisten: (() => void) | undefined;
    call<Snapshot>("get_snapshot")
      .then((s) => live && setSnapshot(s))
      .catch(() => {});
    listen<Snapshot>("snapshot", setSnapshot).then((off) => {
      if (live) unlisten = off;
      else off();
    });
    return () => {
      live = false;
      unlisten?.();
    };
  }, []);

  return snapshot;
}
