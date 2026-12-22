const library_changed_event = "idam:library-changed";

/** Tell the sidebar that smart lists or pending counts may be stale */
export function notify_library_changed(): void {
  window.dispatchEvent(new Event(library_changed_event));
}

export function on_library_changed(handler: () => void): () => void {
  window.addEventListener(library_changed_event, handler);
  return () => window.removeEventListener(library_changed_event, handler);
}
