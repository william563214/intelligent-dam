/** Tauri unlisten callback */
export type UnlistenFn = () => void;

/**
 * Store a listen() result, or call it immediately when the effect already unmounted.
 * Prevents leaking listeners when `.then` resolves after cleanup.
 */
export function settle_listen_promise(
  cancelled: boolean,
  unlisten: UnlistenFn | undefined,
  store: (fn: UnlistenFn) => void
): void {
  if (!unlisten) return;
  if (cancelled) {
    unlisten();
    return;
  }
  store(unlisten);
}
