import { useEffect, useRef, useState } from "react";
import Icon from "./Icon";

export interface MenuItem {
  label: string;
  hint?: string;
  disabled?: boolean;
  onSelect: () => void;
}

export default function Menu({
  label,
  items,
}: {
  label: string;
  items: MenuItem[];
}) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (!open) return;
    const on_pointer = (event: Event) => {
      if (!root.current?.contains(event.target as Node)) setOpen(false);
    };
    const on_key = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      setOpen(false);
      trigger.current?.focus();
    };
    document.addEventListener("mousedown", on_pointer);
    document.addEventListener("keydown", on_key);
    return () => {
      document.removeEventListener("mousedown", on_pointer);
      document.removeEventListener("keydown", on_key);
    };
  }, [open]);

  return (
    <div ref={root} className="relative">
      <button
        ref={trigger}
        type="button"
        aria-expanded={open}
        onClick={() => setOpen((prev) => !prev)}
        className="btn"
      >
        {label}
        <Icon name="chevron" />
      </button>
      {open && (
        <div className="absolute right-0 z-30 mt-1 w-64 rounded-lg border bg-white p-1 shadow-lg">
          {items.map((item) => (
            <button
              key={item.label}
              type="button"
              disabled={item.disabled}
              onClick={() => {
                setOpen(false);
                item.onSelect();
              }}
              className="block w-full rounded-md px-3 py-2 text-left text-sm enabled:hover:bg-gray-100 disabled:opacity-50"
            >
              <span className="block text-gray-900">{item.label}</span>
              {item.hint && (
                <span className="block text-xs text-gray-600">{item.hint}</span>
              )}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
