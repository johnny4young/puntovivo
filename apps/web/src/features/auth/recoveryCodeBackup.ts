import { formatRecoveryCodesFile } from '@puntovivo/shared/account-recovery';
import { downloadFile } from '@/services/export/exportService/filename';

export interface RecoveryBackupMeta {
  heading: string;
  email: string;
  date: string;
  note: string;
}

export const RECOVERY_CODES_FILENAME = 'puntovivo-recovery-codes.txt';

export function downloadRecoveryCodes(codes: readonly string[], meta: RecoveryBackupMeta): void {
  const content = formatRecoveryCodesFile({
    heading: meta.heading,
    codes,
    email: meta.email,
    date: meta.date,
    note: meta.note,
  });
  downloadFile(new Blob([content], { type: 'text/plain;charset=utf-8' }), RECOVERY_CODES_FILENAME);
}

function escapeHtml(text: string): string {
  return text
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&#39;');
}

const PRINT_STYLES = [
  'body { font-family: ui-sans-serif, system-ui, -apple-system, sans-serif; color: #111; margin: 24px; max-width: 420px; }',
  'h1 { font-size: 18px; margin: 0 0 8px; }',
  'p { font-size: 13px; color: #444; margin: 0 0 12px; line-height: 1.45; }',
  'ol { list-style: decimal; padding-left: 20px; margin: 16px 0; }',
  'li { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 15px; letter-spacing: 0.08em; padding: 6px 0; border-bottom: 1px solid #e5e7eb; }',
  '.meta { font-size: 12px; color: #555; margin-top: 16px; }',
].join('\n');

function buildEscapedPrintHtml(codes: readonly string[], meta: RecoveryBackupMeta): string {
  const items = codes.map(code => `<li>${escapeHtml(code)}</li>`).join('');
  const footer = [meta.email, meta.date].filter(Boolean).map(escapeHtml).join(' · ');
  return `<!doctype html><html><head><meta charset="utf-8"><meta name="referrer" content="no-referrer"><title>${escapeHtml(meta.heading)}</title><style>${PRINT_STYLES}</style></head><body><h1>${escapeHtml(meta.heading)}</h1><p>${escapeHtml(meta.note)}</p><ol>${items}</ol><p class="meta">${footer}</p></body></html>`;
}

/**
 * Prints recovery codes reliably across both Electron and web browsers:
 * - Authenticated Electron sessions use the native `printDocument` IPC bridge.
 * - Pre-session Electron setup and web browsers print via an isolated hidden
 *   iframe constructed strictly with DOM `textContent` so neither Electron's
 *   `setWindowOpenHandler` nor browser popup blockers can silently block it.
 */
export async function printRecoveryCodes(
  codes: readonly string[],
  meta: RecoveryBackupMeta,
  options: { useElectronBridge?: boolean } = {}
): Promise<boolean> {
  if (options.useElectronBridge && window.electron?.printDocument) {
    try {
      const result = await window.electron.printDocument(buildEscapedPrintHtml(codes, meta));
      if (result?.success !== false) return true;
    } catch {
      // Fall through to iframe print below.
    }
  }

  const iframe = document.createElement('iframe');
  iframe.setAttribute('aria-hidden', 'true');
  iframe.style.position = 'fixed';
  iframe.style.width = '0';
  iframe.style.height = '0';
  iframe.style.border = '0';
  iframe.style.visibility = 'hidden';
  document.body.appendChild(iframe);

  const frameWindow = iframe.contentWindow;
  const doc = iframe.contentDocument;
  if (!frameWindow || !doc) {
    iframe.remove();
    return false;
  }

  const cleanup = () => {
    window.clearTimeout(fallbackTimer);
    iframe.remove();
  };
  const fallbackTimer = window.setTimeout(cleanup, 30_000);

  try {
    doc.title = meta.heading;
    const style = doc.createElement('style');
    style.textContent = PRINT_STYLES;
    doc.head.appendChild(style);

    const heading = doc.createElement('h1');
    heading.textContent = meta.heading;
    doc.body.appendChild(heading);

    const note = doc.createElement('p');
    note.textContent = meta.note;
    doc.body.appendChild(note);

    const list = doc.createElement('ol');
    for (const code of codes) {
      const item = doc.createElement('li');
      item.textContent = code;
      list.appendChild(item);
    }
    doc.body.appendChild(list);

    const footer = doc.createElement('p');
    footer.className = 'meta';
    footer.textContent = [meta.email, meta.date].filter(Boolean).join(' · ');
    doc.body.appendChild(footer);

    frameWindow.addEventListener('afterprint', cleanup, { once: true });
    frameWindow.focus();
    frameWindow.print();
    return true;
  } catch {
    cleanup();
    return false;
  }
}
