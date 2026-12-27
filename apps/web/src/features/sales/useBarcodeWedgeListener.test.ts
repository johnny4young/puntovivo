import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { renderHook } from '@testing-library/react';
import {
  DEFAULT_WEDGE_CONFIG,
  deriveScannerConfig,
  useBarcodeWedgeListener,
  type UseBarcodeWedgeListenerOptions,
  type WedgeConfig,
} from './useBarcodeWedgeListener';

/**
 * useBarcodeWedgeListener tests.
 *
 * Drives the document-level keydown listener through a controllable
 * clock and asserts that fast bursts emit `onScan` while manual
 * typing (gap > interCharGapMs) is suppressed. ProductSearchDialog /
 * PaymentModal flags are exercised explicitly so SalesPage's modal
 * cross-talk never lands a scan.
 */

let mockTime = 1_000;
function advance(ms: number) {
  mockTime += ms;
}
const now = () => mockTime;

function fireKey(key: string) {
  document.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true }));
}

function buildOptions(
  overrides?: Partial<UseBarcodeWedgeListenerOptions>
): UseBarcodeWedgeListenerOptions {
  return {
    config: { ...DEFAULT_WEDGE_CONFIG },
    onScan: vi.fn(),
    isProductSearchOpen: false,
    isPaymentModalOpen: false,
    now,
    ...overrides,
  };
}

describe('useBarcodeWedgeListener', () => {
  beforeEach(() => {
    mockTime = 1_000;
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('emits onScan when a 13-char burst arrives within gap and ends with Enter', () => {
    const onScan = vi.fn();
    renderHook(() => useBarcodeWedgeListener(buildOptions({ onScan })));

    const code = '7702049000031';
    for (const char of code) {
      advance(5);
      fireKey(char);
    }
    advance(5);
    fireKey('Enter');

    expect(onScan).toHaveBeenCalledTimes(1);
    expect(onScan).toHaveBeenCalledWith('7702049000031');
  });

  it('rejects manual typing when every inter-key gap exceeds interCharGapMs', () => {
    const onScan = vi.fn();
    renderHook(() => useBarcodeWedgeListener(buildOptions({ onScan })));

    // Manual typist: 200ms between every keystroke. Each new
    // keystroke's gap > 30ms threshold so the buffer resets every
    // time, never accumulating beyond a single character.
    for (const char of '7702049000031') {
      advance(200);
      fireKey(char);
    }
    fireKey('Enter');

    expect(onScan).not.toHaveBeenCalled();
  });

  it('drops a buffer shorter than config.minLength on Enter', () => {
    const onScan = vi.fn();
    const config: WedgeConfig = { ...DEFAULT_WEDGE_CONFIG, minLength: 10 };
    renderHook(() => useBarcodeWedgeListener(buildOptions({ onScan, config })));

    for (const char of '12345') {
      advance(5);
      fireKey(char);
    }
    fireKey('Enter');

    expect(onScan).not.toHaveBeenCalled();
  });

  it('suppresses every emission while ProductSearchDialog is open', () => {
    const onScan = vi.fn();
    renderHook(() => useBarcodeWedgeListener(buildOptions({ onScan, isProductSearchOpen: true })));

    for (const char of '7702049000031') {
      advance(5);
      fireKey(char);
    }
    fireKey('Enter');

    expect(onScan).not.toHaveBeenCalled();
  });

  it('suppresses every emission while any modal dialog is over the register', () => {
    const onScan = vi.fn();
    const dialog = document.createElement('div');
    dialog.setAttribute('role', 'dialog');
    dialog.setAttribute('aria-modal', 'true');
    document.body.appendChild(dialog);
    renderHook(() => useBarcodeWedgeListener(buildOptions({ onScan })));

    for (const char of '7702049000031') {
      advance(5);
      fireKey(char);
    }
    fireKey('Enter');
    dialog.remove();

    expect(onScan).not.toHaveBeenCalled();
  });

  it('honors the tab end-of-scan mode', () => {
    const onScan = vi.fn();
    const config: WedgeConfig = { ...DEFAULT_WEDGE_CONFIG, endOfScan: 'tab' };
    renderHook(() => useBarcodeWedgeListener(buildOptions({ onScan, config })));

    for (const char of '7702049000031') {
      advance(5);
      fireKey(char);
    }
    fireKey('Tab');

    expect(onScan).toHaveBeenCalledWith('7702049000031');
  });

  it('strips a configured prefix and suffix before emitting', () => {
    const onScan = vi.fn();
    const config: WedgeConfig = {
      ...DEFAULT_WEDGE_CONFIG,
      prefix: '*',
      suffix: '#',
    };
    renderHook(() => useBarcodeWedgeListener(buildOptions({ onScan, config })));

    // Suffix '#' triggers an early flush, no Enter needed.
    for (const char of '*7702049000031#') {
      advance(5);
      fireKey(char);
    }

    expect(onScan).toHaveBeenCalledWith('7702049000031');
  });

  it('emits nothing when an editable element is the keydown target', () => {
    const onScan = vi.fn();
    renderHook(() => useBarcodeWedgeListener(buildOptions({ onScan })));

    // Dispatch a keydown whose target is a real <input>; the hook
    // bails because isEditableShortcutTarget returns true.
    const input = document.createElement('input');
    document.body.appendChild(input);
    input.focus();
    input.dispatchEvent(new KeyboardEvent('keydown', { key: '7', bubbles: true }));
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));

    expect(onScan).not.toHaveBeenCalled();
    document.body.removeChild(input);
  });

  describe('scannerInputRef whitelist', () => {
    it('processes a scan whose target is the whitelisted scanner input', () => {
      const onScan = vi.fn();
      const scannerInput = document.createElement('input');
      document.body.appendChild(scannerInput);
      const scannerInputRef = { current: scannerInput };
      renderHook(() => useBarcodeWedgeListener(buildOptions({ onScan, scannerInputRef })));

      scannerInput.focus();
      const code = '7702049000031';
      for (const char of code) {
        advance(5);
        scannerInput.dispatchEvent(new KeyboardEvent('keydown', { key: char, bubbles: true }));
      }
      advance(5);
      scannerInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));

      expect(onScan).toHaveBeenCalledWith('7702049000031');
      document.body.removeChild(scannerInput);
    });

    it('clears the scanner input value after a successful scan flush', () => {
      const onScan = vi.fn();
      const scannerInput = document.createElement('input');
      document.body.appendChild(scannerInput);
      const scannerInputRef = { current: scannerInput };
      renderHook(() => useBarcodeWedgeListener(buildOptions({ onScan, scannerInputRef })));

      // Simulate the native typing side-effect a wedge would produce
      // alongside the keydown events.
      scannerInput.focus();
      scannerInput.value = '7702049000031';
      for (const char of '7702049000031') {
        advance(5);
        scannerInput.dispatchEvent(new KeyboardEvent('keydown', { key: char, bubbles: true }));
      }
      advance(5);
      scannerInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));

      expect(onScan).toHaveBeenCalledTimes(1);
      expect(scannerInput.value).toBe('');
      document.body.removeChild(scannerInput);
    });

    it('still bails for editable targets that are not the whitelisted input', () => {
      const onScan = vi.fn();
      const scannerInput = document.createElement('input');
      const otherInput = document.createElement('input');
      document.body.appendChild(scannerInput);
      document.body.appendChild(otherInput);
      const scannerInputRef = { current: scannerInput };
      renderHook(() => useBarcodeWedgeListener(buildOptions({ onScan, scannerInputRef })));

      otherInput.focus();
      for (const char of '7702049000031') {
        advance(5);
        otherInput.dispatchEvent(new KeyboardEvent('keydown', { key: char, bubbles: true }));
      }
      otherInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));

      expect(onScan).not.toHaveBeenCalled();
      document.body.removeChild(scannerInput);
      document.body.removeChild(otherInput);
    });

    it('does not interpret slow manual typing on the whitelisted input as a scan', () => {
      const onScan = vi.fn();
      const scannerInput = document.createElement('input');
      document.body.appendChild(scannerInput);
      const scannerInputRef = { current: scannerInput };
      renderHook(() => useBarcodeWedgeListener(buildOptions({ onScan, scannerInputRef })));

      scannerInput.focus();
      // 200ms gaps between keystrokes — well above the 30ms threshold,
      // so the buffer resets after every key and never accumulates
      // enough chars to satisfy minLength on the trailing Enter.
      for (const char of '7702049000031') {
        advance(200);
        scannerInput.dispatchEvent(new KeyboardEvent('keydown', { key: char, bubbles: true }));
      }
      scannerInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));

      expect(onScan).not.toHaveBeenCalled();
      document.body.removeChild(scannerInput);
    });
  });
});

describe('deriveScannerConfig', () => {
  it('keeps the compatibility defaults when no scanner is configured', () => {
    expect(deriveScannerConfig(undefined)).toEqual(DEFAULT_WEDGE_CONFIG);
  });

  it('keeps GS1 semantics out of the renderer while preserving valid HID cadence', () => {
    const config = deriveScannerConfig([
      {
        kind: 'scanner',
        driver: 'wedge',
        config: {
          minLength: 8,
          interCharGapMs: 45,
          gs1Scheme: 'co',
          gs1Prefixes: { weight: ['21'], price: ['20'] },
        },
      },
    ]);

    expect(config).toEqual({
      minLength: 8,
      maxLength: 32,
      interCharGapMs: 45,
      endOfScan: 'enter',
    });
    expect(config).not.toHaveProperty('gs1Scheme');
    expect(config).not.toHaveProperty('gs1Prefixes');
  });

  it('falls back safely when a legacy capture row contains invalid runtime values', () => {
    expect(
      deriveScannerConfig([
        {
          kind: 'scanner',
          driver: 'wedge',
          config: {
            minLength: 40,
            maxLength: 10,
            interCharGapMs: -1,
            endOfScan: 'space',
            prefix: 7,
          },
        },
      ])
    ).toEqual(DEFAULT_WEDGE_CONFIG);
  });

  it('times the burst by the keystrokes, so a slow render does not drop the first digit', () => {
    const onScan = vi.fn();
    const options = buildOptions({ onScan });
    delete options.now;
    renderHook(() => useBarcodeWedgeListener(options));
    // Handling the first key took 80 ms; the scanner still sent every key 5 ms apart.
    let handledAt = 500;
    vi.spyOn(performance, 'now').mockImplementation(() => (handledAt += 80));

    [...'7702049000031'.split(''), 'Enter'].forEach((key, index) => {
      const event = new KeyboardEvent('keydown', { key, bubbles: true });
      Object.defineProperty(event, 'timeStamp', { value: 1_000 + index * 5 });
      document.dispatchEvent(event);
    });

    expect(onScan).toHaveBeenCalledExactlyOnceWith('7702049000031');
  });
});
