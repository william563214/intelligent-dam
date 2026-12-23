/**
 * Ask before acting. The dialog plugin replaces `window.confirm` with an async
 * version, so `if (!window.confirm(...))` never stops anything: always `await` this.
 */
export async function ask(message: string): Promise<boolean> {
  return await window.confirm(message);
}
