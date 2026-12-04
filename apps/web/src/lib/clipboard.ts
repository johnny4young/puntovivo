/**
 * Copy text to the clipboard and report whether it landed.
 *
 * Uses the async Clipboard API when the page has it. Browsers only expose
 * it in secure contexts, so the web app opened over plain HTTP on a store
 * LAN IP has no `navigator.clipboard`; there, or when the async write is
 * rejected, it falls back to the deprecated `document.execCommand('copy')`.
 */
export async function copyText(text: string): Promise<boolean> {
  if (typeof navigator.clipboard?.writeText === 'function') {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      // Denied or unavailable: try the legacy path before giving up.
    }
  }
  return copyWithExecCommand(text);
}

function copyWithExecCommand(text: string): boolean {
  if (typeof document.execCommand !== 'function') return false;
  const previousFocus =
    document.activeElement instanceof HTMLElement ? document.activeElement : null;
  // Inside an open modal, a node outside the dialog may be inert or lose
  // focus to the trap, so the textarea goes next to the dialog content.
  const host = previousFocus?.closest<HTMLElement>('[role="dialog"]') ?? document.body;
  const textarea = document.createElement('textarea');
  textarea.value = text;
  textarea.setAttribute('readonly', '');
  textarea.setAttribute('aria-hidden', 'true');
  textarea.style.position = 'fixed';
  textarea.style.top = '0';
  textarea.style.left = '0';
  textarea.style.opacity = '0';
  textarea.style.pointerEvents = 'none';
  // Below 16px, iOS Safari zooms the page when the field takes focus.
  textarea.style.fontSize = '16px';
  host.appendChild(textarea);
  try {
    textarea.focus({ preventScroll: true });
    textarea.select();
    textarea.setSelectionRange(0, text.length);
    return document.execCommand('copy');
  } catch {
    return false;
  } finally {
    textarea.remove();
    previousFocus?.focus({ preventScroll: true });
  }
}
