import { afterEach, describe, expect, it } from 'vitest';
import { restoreClipboard, stubClipboard } from '@/test/clipboard';
import { copyText } from './clipboard';

describe('copyText', () => {
  afterEach(() => {
    restoreClipboard();
    document.body.replaceChildren();
  });

  it('uses the async Clipboard API in a secure context', async () => {
    const { writeText, execCommand } = stubClipboard({ asyncApi: 'resolve', legacyCopy: true });

    await expect(copyText('hola')).resolves.toBe(true);

    expect(writeText).toHaveBeenCalledWith('hola');
    expect(execCommand).not.toHaveBeenCalled();
  });

  it('falls back to execCommand when the Clipboard API is missing', async () => {
    const { legacyCopied } = stubClipboard({ asyncApi: 'missing', legacyCopy: true });
    const button = document.createElement('button');
    document.body.appendChild(button);
    button.focus();

    await expect(copyText('<xml/>')).resolves.toBe(true);

    expect(legacyCopied).toEqual(['<xml/>']);
    expect(document.querySelector('textarea')).toBeNull();
    expect(document.activeElement).toBe(button);
  });

  it('falls back to execCommand when the async write is rejected', async () => {
    const { writeText, legacyCopied } = stubClipboard({ asyncApi: 'reject', legacyCopy: true });

    await expect(copyText('ABCD-1234')).resolves.toBe(true);

    expect(writeText).toHaveBeenCalledWith('ABCD-1234');
    expect(legacyCopied).toEqual(['ABCD-1234']);
  });

  it('places the fallback textarea inside the open dialog', async () => {
    const { execCommand } = stubClipboard({ asyncApi: 'missing', legacyCopy: true });
    const dialog = document.createElement('div');
    dialog.setAttribute('role', 'dialog');
    const button = document.createElement('button');
    dialog.appendChild(button);
    document.body.appendChild(dialog);
    button.focus();
    let host: Element | null = null;
    let fontSize = '';
    execCommand.mockImplementation(() => {
      const active = document.activeElement as HTMLElement | null;
      host = active?.parentElement ?? null;
      fontSize = active?.style.fontSize ?? '';
      return true;
    });

    await expect(copyText('code')).resolves.toBe(true);

    expect(host).toBe(dialog);
    // A smaller focused field makes iOS Safari zoom the page.
    expect(fontSize).toBe('16px');
  });

  it('reports failure when both paths fail', async () => {
    stubClipboard({ asyncApi: 'reject', legacyCopy: false });

    await expect(copyText('nope')).resolves.toBe(false);
    expect(document.querySelector('textarea')).toBeNull();
  });

  it('reports failure when execCommand throws or does not exist', async () => {
    const { execCommand } = stubClipboard({ asyncApi: 'missing', legacyCopy: true });
    execCommand.mockImplementation(() => {
      throw new Error('unsupported');
    });
    await expect(copyText('nope')).resolves.toBe(false);

    restoreClipboard();
    await expect(copyText('nope')).resolves.toBe(false);
  });
});
