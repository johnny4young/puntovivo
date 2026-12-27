import { afterEach, describe, expect, it, vi } from 'vitest';
import { act, renderHook } from '@testing-library/react';
import { useCalendarToday } from '../useCalendarToday';

describe('useCalendarToday', () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('avanza el día calendario al cruzar la medianoche de la zona horaria del negocio', () => {
    vi.useFakeTimers();
    // 23:59:30 en America/Bogota (UTC-5) del 25 de septiembre de 2026
    vi.setSystemTime(new Date('2026-09-26T04:59:30.000Z'));

    const { result } = renderHook(() => useCalendarToday('America/Bogota'));
    expect(result.current).toBe('2026-09-25');

    act(() => {
      vi.advanceTimersByTime(60_000);
    });
    expect(result.current).toBe('2026-09-26');
  });

  it('se actualiza al regresar de una pestaña oculta tras la medianoche', () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-09-26T04:59:30.000Z'));
    let hidden = true;
    vi.spyOn(document, 'hidden', 'get').mockImplementation(() => hidden);

    const { result } = renderHook(() => useCalendarToday('America/Bogota'));
    expect(result.current).toBe('2026-09-25');

    act(() => {
      vi.advanceTimersByTime(60_000);
    });
    expect(result.current).toBe('2026-09-25');

    hidden = false;
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'));
    });
    expect(result.current).toBe('2026-09-26');
  });

  it('recalcula inmediatamente cuando cambia la zona horaria', () => {
    vi.useFakeTimers();
    // 2026-09-26T01:30:00Z es 2026-09-25 en America/Bogota y 2026-09-26 en UTC
    vi.setSystemTime(new Date('2026-09-26T01:30:00.000Z'));

    const { result, rerender } = renderHook(({ tz }) => useCalendarToday(tz), {
      initialProps: { tz: 'America/Bogota' },
    });
    expect(result.current).toBe('2026-09-25');

    rerender({ tz: 'UTC' });
    expect(result.current).toBe('2026-09-26');
  });

  it('no provoca re-renders redundantes en ticks del mismo día ni al enfocar la ventana', () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-09-25T15:00:00.000Z'));

    let renderCount = 0;
    const { result } = renderHook(() => {
      renderCount += 1;
      return useCalendarToday('America/Bogota');
    });

    expect(result.current).toBe('2026-09-25');
    expect(renderCount).toBe(1);

    act(() => {
      vi.advanceTimersByTime(60_000 * 5);
      window.dispatchEvent(new Event('focus'));
      document.dispatchEvent(new Event('visibilitychange'));
    });

    expect(result.current).toBe('2026-09-25');
    expect(renderCount).toBe(1);
  });

  it('usa la hora actual al cambiar de zona horaria tras varias horas en el mismo día local', () => {
    vi.useFakeTimers();
    // 10:00 en America/Bogota (2026-09-25 en Bogota y en UTC)
    vi.setSystemTime(new Date('2026-09-25T15:00:00.000Z'));

    let renderCount = 0;
    const { result, rerender } = renderHook(
      ({ tz }) => {
        renderCount += 1;
        return useCalendarToday(tz);
      },
      { initialProps: { tz: 'America/Bogota' } }
    );
    expect(result.current).toBe('2026-09-25');
    expect(renderCount).toBe(1);

    // 10 horas después: 20:00 en America/Bogota (aún 2026-09-25) pero 01:00 del 2026-09-26 en UTC
    act(() => {
      vi.advanceTimersByTime(10 * 60 * 60 * 1000);
    });
    expect(result.current).toBe('2026-09-25');
    expect(renderCount).toBe(1);

    rerender({ tz: 'UTC' });
    expect(result.current).toBe('2026-09-26');
  });

  it('comparte un único temporizador entre instancias y no cambia en re-renders mientras la pestaña está oculta', () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-09-26T04:59:30.000Z'));
    let hidden = true;
    vi.spyOn(document, 'hidden', 'get').mockImplementation(() => hidden);
    const setIntervalSpy = vi.spyOn(window, 'setInterval');
    const clearIntervalSpy = vi.spyOn(window, 'clearInterval');

    const first = renderHook(() => useCalendarToday('America/Bogota'));
    const second = renderHook(() => useCalendarToday('America/Bogota'));

    expect(setIntervalSpy).toHaveBeenCalledTimes(1);
    expect(first.result.current).toBe('2026-09-25');
    expect(second.result.current).toBe('2026-09-25');

    // Cross midnight while tab is hidden; an unrelated rerender must keep the stored snapshot
    act(() => {
      vi.advanceTimersByTime(60_000);
    });
    first.rerender();
    expect(first.result.current).toBe('2026-09-25');
    expect(second.result.current).toBe('2026-09-25');

    // Becoming visible updates both subscribers together
    hidden = false;
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'));
    });
    expect(first.result.current).toBe('2026-09-26');
    expect(second.result.current).toBe('2026-09-26');

    first.unmount();
    expect(clearIntervalSpy).not.toHaveBeenCalled();
    second.unmount();
    expect(clearIntervalSpy).toHaveBeenCalledTimes(1);
  });
});
