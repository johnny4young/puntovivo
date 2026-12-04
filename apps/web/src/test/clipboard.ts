import { vi } from 'vitest';

export interface ClipboardStubOptions {
  /** Async Clipboard API: works, is denied, or is absent (insecure context). */
  asyncApi: 'resolve' | 'reject' | 'missing';
  /** Whether the legacy `document.execCommand('copy')` reports success. */
  legacyCopy: boolean;
}

/** Stubs both clipboard paths used by `copyText`; call after `userEvent.setup()`. */
export function stubClipboard({ asyncApi, legacyCopy }: ClipboardStubOptions) {
  const writeText = vi.fn((_text: string) =>
    asyncApi === 'resolve' ? Promise.resolve() : Promise.reject(new Error('denied'))
  );
  const legacyCopied: string[] = [];
  const execCommand = vi.fn((command: string) => {
    const active = document.activeElement;
    if (command !== 'copy' || !legacyCopy || !(active instanceof HTMLTextAreaElement)) {
      return false;
    }
    legacyCopied.push(active.value);
    return true;
  });
  Object.defineProperty(navigator, 'clipboard', {
    configurable: true,
    value: asyncApi === 'missing' ? undefined : { writeText },
  });
  Object.defineProperty(document, 'execCommand', { configurable: true, value: execCommand });
  return { writeText, execCommand, legacyCopied };
}

export function restoreClipboard(): void {
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: undefined });
  Reflect.deleteProperty(document, 'execCommand');
}
