import {
  act,
  createElement,
  type ReactElement,
  type ReactNode,
} from "react";
import { createRoot, type Root } from "react-dom/client";

// Enable React 18 act() warnings/behavior under vitest + happy-dom
(
  globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }
).IS_REACT_ACT_ENVIRONMENT = true;

export async function mount(
  ui: ReactElement
): Promise<{ el: HTMLDivElement; root: Root; unmount: () => Promise<void> }> {
  const el = document.createElement("div");
  document.body.appendChild(el);
  const root = createRoot(el);
  await act(async () => {
    root.render(ui);
  });
  return {
    el,
    root,
    unmount: async () => {
      await act(async () => {
        root.unmount();
      });
      el.remove();
    },
  };
}

export async function flush(): Promise<void> {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });
}

// Loose createElement wrapper for tests that pass concrete component props
export function h(
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  type: any,
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  props?: any,
  ...children: ReactNode[]
): ReactElement {
  return createElement(type, props, ...children);
}
