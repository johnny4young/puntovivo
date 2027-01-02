import { act, renderHook } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { useSingleFlightSubmit } from '../useSingleFlightSubmit';

describe('useSingleFlightSubmit', () => {
  it('bloquea envíos concurrentes en la misma ventana mientras la primera promesa sigue pendiente', async () => {
    let resolveFirst!: (value: string) => void;
    const submit = vi.fn(
      () =>
        new Promise<string>(resolve => {
          resolveFirst = resolve;
        })
    );

    const { result } = renderHook(() => useSingleFlightSubmit(true, submit));

    let firstPromise!: Promise<string | undefined>;
    let secondResult: string | undefined = 'no-ejecutado';
    await act(async () => {
      firstPromise = result.current();
      secondResult = await result.current();
    });

    expect(submit).toHaveBeenCalledTimes(1);
    expect(secondResult).toBeUndefined();

    resolveFirst('ok');
    await expect(firstPromise).resolves.toBe('ok');
  });

  it('declina inmediatamente cuando canSubmit es falso', async () => {
    const submit = vi.fn().mockResolvedValue('guardado');
    const { result } = renderHook(() => useSingleFlightSubmit(false, submit));

    const outcome = await result.current();

    expect(outcome).toBeUndefined();
    expect(submit).not.toHaveBeenCalled();
  });

  it('libera el candado después de un rechazo para permitir reintentar el envío', async () => {
    const submit = vi
      .fn<() => Promise<string>>()
      .mockRejectedValueOnce(new Error('fallo de red'))
      .mockResolvedValueOnce('reintento-ok');

    const { result } = renderHook(() => useSingleFlightSubmit(true, submit));

    await expect(result.current()).rejects.toThrow('fallo de red');
    await expect(result.current()).resolves.toBe('reintento-ok');
    expect(submit).toHaveBeenCalledTimes(2);
  });
});
