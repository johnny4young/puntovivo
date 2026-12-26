import * as fc from 'fast-check';
import { describe, expect, it } from 'vitest';
import { clipIntervalToWindow, measureAttendanceForWindow } from './attendance-window.js';

const HOUR = 3_600;
const MINUTE = 60;

describe('recorte de intervalos de asistencia por ventana', () => {
  it('conserva duraciones completas sin recorte cuando el turno cabe en la ventana', () => {
    const result = measureAttendanceForWindow({
      clockedInAt: '2026-07-14T13:00:00.000Z',
      clockedOutAt: '2026-07-14T22:00:00.000Z',
      breaks: [{ startedAt: '2026-07-14T17:00:00.000Z', endedAt: '2026-07-14T17:30:00.000Z' }],
      windowStart: '2026-07-13T05:00:00.000Z',
      windowEnd: '2026-07-20T05:00:00.000Z',
      observedAt: '2026-07-20T05:00:00.000Z',
    });

    expect(result).toMatchObject({
      clipped: false,
      elapsedSeconds: 9 * HOUR,
      breakSeconds: 30 * MINUTE,
      workedSeconds: 8.5 * HOUR,
      totalElapsedSeconds: 9 * HOUR,
      totalBreakSeconds: 30 * MINUTE,
      totalWorkedSeconds: 8.5 * HOUR,
    });
  });

  it('divide un turno nocturno que cruza el límite de semana en 2h y 6h', () => {
    const shift = {
      clockedInAt: '2026-07-20T03:00:00.000Z',
      clockedOutAt: '2026-07-20T11:00:00.000Z',
      breaks: [],
      observedAt: '2026-07-27T05:00:00.000Z',
    };
    const week1 = measureAttendanceForWindow({
      ...shift,
      windowStart: '2026-07-13T05:00:00.000Z',
      windowEnd: '2026-07-20T05:00:00.000Z',
    });
    const week2 = measureAttendanceForWindow({
      ...shift,
      windowStart: '2026-07-20T05:00:00.000Z',
      windowEnd: '2026-07-27T05:00:00.000Z',
    });

    expect(week1).toMatchObject({
      clipped: true,
      elapsedSeconds: 2 * HOUR,
      breakSeconds: 0,
      workedSeconds: 2 * HOUR,
      totalWorkedSeconds: 8 * HOUR,
    });
    expect(week2).toMatchObject({
      clipped: true,
      elapsedSeconds: 6 * HOUR,
      breakSeconds: 0,
      workedSeconds: 6 * HOUR,
      totalWorkedSeconds: 8 * HOUR,
    });
  });

  it('recorta ambos extremos de un turno multidía a una ventana diaria', () => {
    const result = measureAttendanceForWindow({
      clockedInAt: '2026-07-14T20:00:00.000Z',
      clockedOutAt: '2026-07-16T08:00:00.000Z',
      breaks: [],
      windowStart: '2026-07-15T00:00:00.000Z',
      windowEnd: '2026-07-16T00:00:00.000Z',
      observedAt: '2026-07-17T00:00:00.000Z',
    });

    expect(result).toMatchObject({
      clipped: true,
      elapsedSeconds: 24 * HOUR,
      workedSeconds: 24 * HOUR,
      totalWorkedSeconds: 36 * HOUR,
    });
  });

  it('divide una pausa que cruza el límite y omite pausas fuera de la ventana', () => {
    const crossingBreak = {
      clockedInAt: '2026-07-16T03:00:00.000Z',
      clockedOutAt: '2026-07-16T11:00:00.000Z',
      breaks: [
        { startedAt: '2026-07-16T04:30:00.000Z', endedAt: '2026-07-16T05:30:00.000Z' },
        { startedAt: '2026-07-16T08:00:00.000Z', endedAt: '2026-07-16T08:30:00.000Z' },
      ],
      observedAt: '2026-08-01T05:00:00.000Z',
    };
    const firstHalf = measureAttendanceForWindow({
      ...crossingBreak,
      windowStart: '2026-07-01T05:00:00.000Z',
      windowEnd: '2026-07-16T05:00:00.000Z',
    });
    const secondHalf = measureAttendanceForWindow({
      ...crossingBreak,
      windowStart: '2026-07-16T05:00:00.000Z',
      windowEnd: '2026-08-01T05:00:00.000Z',
    });

    expect(firstHalf).toMatchObject({
      elapsedSeconds: 2 * HOUR,
      breakSeconds: 30 * MINUTE,
      workedSeconds: 90 * MINUTE,
      totalBreakSeconds: 90 * MINUTE,
      totalWorkedSeconds: 6.5 * HOUR,
    });
    expect(secondHalf).toMatchObject({
      elapsedSeconds: 6 * HOUR,
      breakSeconds: 60 * MINUTE,
      workedSeconds: 5 * HOUR,
    });
  });

  it('retorna trabajo cero cuando el único solape con la ventana ocurre durante una pausa', () => {
    const result = measureAttendanceForWindow({
      clockedInAt: '2026-07-15T22:00:00.000Z',
      clockedOutAt: '2026-07-16T01:00:00.000Z',
      breaks: [{ startedAt: '2026-07-15T23:30:00.000Z', endedAt: '2026-07-16T01:00:00.000Z' }],
      windowStart: '2026-07-16T00:00:00.000Z',
      windowEnd: '2026-07-17T00:00:00.000Z',
      observedAt: '2026-07-17T00:00:00.000Z',
    });

    expect(result).toMatchObject({
      clipped: true,
      elapsedSeconds: HOUR,
      breakSeconds: HOUR,
      workedSeconds: 0,
      totalWorkedSeconds: 90 * MINUTE,
    });
  });

  it('fusiona pausas superpuestas sin restarlas dos veces', () => {
    const result = clipIntervalToWindow({
      startedAt: '2026-07-14T08:00:00.000Z',
      endedAt: '2026-07-14T16:00:00.000Z',
      breaks: [
        { startedAt: '2026-07-14T12:00:00.000Z', endedAt: '2026-07-14T13:00:00.000Z' },
        { startedAt: '2026-07-14T12:30:00.000Z', endedAt: '2026-07-14T13:30:00.000Z' },
      ],
      windowStart: '2026-07-14T00:00:00.000Z',
      windowEnd: '2026-07-15T00:00:00.000Z',
    });

    expect(result).toMatchObject({
      elapsedSeconds: 8 * HOUR,
      breakSeconds: 90 * MINUTE,
      workedSeconds: 6.5 * HOUR,
    });
  });

  it('topa turnos activos y pausas abiertas al mínimo entre observedAt y el fin de la ventana', () => {
    const beforeEnd = measureAttendanceForWindow({
      clockedInAt: '2026-07-19T22:00:00.000Z',
      clockedOutAt: null,
      breaks: [{ startedAt: '2026-07-19T23:00:00.000Z', endedAt: null }],
      windowStart: '2026-07-13T00:00:00.000Z',
      windowEnd: '2026-07-20T00:00:00.000Z',
      observedAt: '2026-07-19T23:30:00.000Z',
    });
    expect(beforeEnd).toMatchObject({
      clipped: false,
      elapsedSeconds: 90 * MINUTE,
      breakSeconds: 30 * MINUTE,
      workedSeconds: HOUR,
      totalWorkedSeconds: HOUR,
    });

    const afterEnd = measureAttendanceForWindow({
      clockedInAt: '2026-07-19T22:00:00.000Z',
      clockedOutAt: null,
      breaks: [{ startedAt: '2026-07-19T23:00:00.000Z', endedAt: null }],
      windowStart: '2026-07-13T00:00:00.000Z',
      windowEnd: '2026-07-20T00:00:00.000Z',
      observedAt: '2026-07-25T10:00:00.000Z',
    });
    expect(afterEnd).toMatchObject({
      clipped: true,
      elapsedSeconds: 2 * HOUR,
      breakSeconds: HOUR,
      workedSeconds: HOUR,
      totalWorkedSeconds: HOUR,
      totalElapsedSeconds: (5 * 24 + 12) * HOUR,
    });
  });

  it('calcula horas reales exactas en días de cambio de horario DST', () => {
    const springForward = clipIntervalToWindow({
      startedAt: '2026-03-08T05:00:00.000Z',
      endedAt: '2026-03-09T04:00:00.000Z',
      breaks: [],
      windowStart: '2026-03-08T05:00:00.000Z',
      windowEnd: '2026-03-09T04:00:00.000Z',
    });
    const fallBack = clipIntervalToWindow({
      startedAt: '2026-11-01T04:00:00.000Z',
      endedAt: '2026-11-02T05:00:00.000Z',
      breaks: [],
      windowStart: '2026-11-01T04:00:00.000Z',
      windowEnd: '2026-11-02T05:00:00.000Z',
    });

    expect(springForward.workedSeconds).toBe(23 * HOUR);
    expect(fallBack.workedSeconds).toBe(25 * HOUR);
  });

  it('trunca fracciones de segundo con Math.floor de forma consistente', () => {
    const result = clipIntervalToWindow({
      startedAt: '2026-07-14T08:00:00.400Z',
      endedAt: '2026-07-14T08:00:10.900Z',
      breaks: [{ startedAt: '2026-07-14T08:00:02.100Z', endedAt: '2026-07-14T08:00:04.900Z' }],
      windowStart: '2026-07-14T08:00:00.000Z',
      windowEnd: '2026-07-14T09:00:00.000Z',
    });

    expect(result).toMatchObject({
      elapsedMs: 10_500,
      breakMs: 2_800,
      workedMs: 7_700,
      elapsedSeconds: 10,
      breakSeconds: 2,
      workedSeconds: 7,
    });
  });

  it('conserva aditividad exacta en particiones contiguas arbitrarias con marcas en segundos enteros', async () => {
    const base = Date.parse('2026-07-01T00:00:00.000Z');
    await fc.assert(
      fc.property(
        fc.integer({ min: 0, max: 3 * 86_400 }),
        fc.integer({ min: 1, max: 5 * 86_400 }),
        fc.array(
          fc.tuple(fc.integer({ min: 0, max: 5 * 86_400 }), fc.integer({ min: 1, max: 4 * HOUR })),
          { maxLength: 5 }
        ),
        fc.array(fc.integer({ min: 3_600, max: 2 * 86_400 }), { minLength: 1, maxLength: 6 }),
        (offsetSec, durationSec, rawBreaks, stepSeconds) => {
          const startMs = base + offsetSec * 1_000;
          const endMs = startMs + durationSec * 1_000;
          const breaks = rawBreaks.map(([bOffset, bLen]) => {
            const bStart = startMs + (bOffset % durationSec) * 1_000;
            const bEnd = Math.min(endMs, bStart + bLen * 1_000);
            return {
              startedAt: new Date(bStart).toISOString(),
              endedAt: new Date(bEnd).toISOString(),
            };
          });

          const total = measureAttendanceForWindow({
            clockedInAt: new Date(startMs).toISOString(),
            clockedOutAt: new Date(endMs).toISOString(),
            breaks,
            windowStart: new Date(startMs).toISOString(),
            windowEnd: new Date(endMs).toISOString(),
            observedAt: new Date(endMs).toISOString(),
          });

          const boundaries: number[] = [base];
          let cursor = base;
          let idx = 0;
          while (cursor < endMs + 86_400_000) {
            cursor += stepSeconds[idx % stepSeconds.length]! * 1_000;
            boundaries.push(cursor);
            idx += 1;
          }

          let sumElapsed = 0;
          let sumBreak = 0;
          let sumWorked = 0;
          for (let i = 0; i < boundaries.length - 1; i += 1) {
            const part = measureAttendanceForWindow({
              clockedInAt: new Date(startMs).toISOString(),
              clockedOutAt: new Date(endMs).toISOString(),
              breaks,
              windowStart: new Date(boundaries[i]!).toISOString(),
              windowEnd: new Date(boundaries[i + 1]!).toISOString(),
              observedAt: new Date(endMs).toISOString(),
            });
            expect(part.elapsedSeconds - part.breakSeconds).toBe(part.workedSeconds);
            sumElapsed += part.elapsedSeconds;
            sumBreak += part.breakSeconds;
            sumWorked += part.workedSeconds;
          }

          expect(sumElapsed).toBe(total.totalElapsedSeconds);
          expect(sumBreak).toBe(total.totalBreakSeconds);
          expect(sumWorked).toBe(total.totalWorkedSeconds);
        }
      ),
      { numRuns: 150 }
    );
  });
});
