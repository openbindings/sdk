type Events = {
  addAbortListener(
    signal: AbortSignal,
    callback: (event?: Event) => void,
  ): Disposable;
  getEventListeners?(signal: AbortSignal, name: string): readonly object[];
};
type Recovery = {
  observers: Map<() => void, () => void>;
  end: () => void;
};
const recovery = new WeakMap<AbortSignal, Recovery>();

function flush(group?: Recovery) {
  if (group) for (const notify of group.observers.keys()) notify();
}

// A synthetic event consumes Node's protected one-shot listeners. Restore
// them together after dispatch. A single temporary listener covers the gap,
// even if an earlier listener suppressed ordinary abort events.
function cover(
  signal: AbortSignal,
  events: Events,
  notify: () => void,
  restore: () => void,
) {
  let group = recovery.get(signal);
  if (!group) {
    const marker = () => {};
    let listener: Disposable | undefined;
    const end = () => {
      recovery.delete(signal);
      try {
        listener?.[Symbol.dispose]();
      } catch {}
      try {
        signal.removeEventListener("abort", marker);
      } catch {}
    };
    const active: Recovery = { observers: new Map(), end };
    recovery.set(signal, active);
    group = active;
    queueMicrotask(() => {
      if (recovery.get(signal) !== active) return;
      end();
      if (signal.aborted) flush(active);
      else for (const arm of active.observers.values()) arm();
    });
    // Node can visit new listeners in the same dispatch. Reusing the same
    // Event in another dispatch is safe while we are at the tail. When
    // another observer is also appending, yield to the queued restoration.
    function arm(previous?: Event) {
      if (recovery.get(signal) !== active) return;
      try {
        listener = events.addAbortListener(signal, (event) => {
          if (recovery.get(signal) !== active) return;
          if (signal.aborted) {
            flush(active);
            return;
          }
          if (
            event &&
            (event !== previous ||
              events.getEventListeners?.(signal, "abort").at(-1) === marker)
          )
            arm(event);
        });
      } catch {
        // The direct listeners remain active.
      }
    }
    try {
      signal.addEventListener("abort", marker);
    } catch {}
    arm();
  }
  group.observers.set(notify, restore);
}

function uncover(signal: AbortSignal, notify: () => void) {
  const group = recovery.get(signal);
  if (group?.observers.delete(notify) && !group.observers.size) group.end();
}

/** @internal Preserve caller listener order. Also listen on a dependent signal
 * when available, so another listener stopping propagation cannot hide abort. */
export function observeAbort(
  external: AbortSignal,
  onAbort: () => void,
): () => void {
  let notice: AbortSignal | undefined;
  try {
    if (typeof AbortSignal !== "undefined")
      notice = AbortSignal.any?.([external]);
  } catch {
    // A host can accept a signal for events without supporting composition.
  }
  let delivered = false;
  let detached = false;

  function notify(): void {
    if (detached || delivered) return;
    // An event dispatched by user code cannot change the signal's state.
    if (!external.aborted) return;
    delivered = true;
    onAbort();
  }
  // Without composition, keep a synchronous notice even if an earlier
  // listener uses stopImmediatePropagation while this carrier is pending.
  // Node's protected listener has explicit disposal. Node's Request, unlike
  // a browser's, may only register an ordinary listener on the source.
  let protectedListener: Disposable | undefined;
  if (!notice) {
    try {
      const node = (
        globalThis as {
          process?: {
            versions?: { node?: string };
            getBuiltinModule?(name: string): Events;
          };
        }
      ).process;
      if (node?.versions?.node) {
        const events = node.getBuiltinModule?.("node:events");
        if (events?.addAbortListener) {
          const arm = (): void => {
            if (detached || delivered) return;
            try {
              protectedListener = events.addAbortListener(external, () => {
                if (detached || delivered) return;
                if (external.aborted) {
                  // Earlier observers may be waiting for their replacement
                  // when a real abort happens inside synthetic dispatch.
                  flush(recovery.get(external));
                  notify();
                } else cover(external, events, notify, arm);
              });
            } catch {
              // Ordinary direct listeners remain active.
            }
          };
          arm();
        }
      } else if (typeof Request === "function") {
        // Fetch creates a dependent signal. No request is sent.
        notice = new Request("about:blank", { signal: external }).signal;
      }
    } catch {
      // A host can lack the builtin module or a usable Request constructor.
    }
  }
  const detach = (): void => {
    if (detached) return;
    detached = true;
    if (protectedListener) uncover(external, notify);
    // Failure removing a host listener cannot take away an answer or
    // prevent the caller from disposing its other resources.
    try {
      if (protectedListener) protectedListener[Symbol.dispose]();
    } catch {
      // A host disposal hook can fail independently of listener cleanup.
    }
    try {
      external.removeEventListener("abort", notify);
    } catch {
      // An overridden listener may throw. Later events have no effect.
    }
    try {
      notice?.removeEventListener("abort", notify);
    } catch {
      // The dependent signal can have a nonstandard host too.
    }
  };
  try {
    notice?.addEventListener("abort", notify, { once: true });
    external.addEventListener("abort", notify);
    if (external.aborted) notify();
  } catch (error) {
    detach();
    throw error;
  }
  return detach;
}
