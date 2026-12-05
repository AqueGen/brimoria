import { useRef, useState } from "react";

export function useMutation() {
  const lock = useRef(false);
  const [pending, setPending] = useState<string | null>(null);

  const run = async (id: string, action: () => Promise<void>) => {
    if (lock.current) return;
    lock.current = true;
    setPending(id);
    try {
      await action();
    } finally {
      lock.current = false;
      setPending(null);
    }
  };

  return { pending, run };
}

export type Mutation = ReturnType<typeof useMutation>;
