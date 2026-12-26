import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  CLOCK_SKEW_BACKWARD_GRACE_MS,
  DEFAULT_CLOCK_SKEW_STALENESS_MS,
  DEFAULT_CLOCK_SKEW_THRESHOLD_SECONDS,
  DEFAULT_CLOCK_SKEW_WARN_SECONDS,
  evaluateFiscalClockSkew,
} from './fiscal-clock-skew.ts';

describe('evaluación de desfase horario fiscal (DIAN)', () => {
  const baseMeasuredAt = '2026-08-15T12:00:00.000Z';
  const baseMeasuredMs = Date.parse(baseMeasuredAt);

  it('devuelve unknown sin bloquear cuando falta medición o los datos no son finitos', () => {
    assert.deepEqual(
      evaluateFiscalClockSkew({
        lastClockSkewMs: null,
        lastClockSkewMeasuredAt: baseMeasuredAt,
        nowMs: baseMeasuredMs,
      }),
      { state: 'unknown', stale: false }
    );

    assert.deepEqual(
      evaluateFiscalClockSkew({
        lastClockSkewMs: 120_000,
        lastClockSkewMeasuredAt: null,
        nowMs: baseMeasuredMs,
      }),
      { state: 'unknown', stale: false }
    );

    assert.deepEqual(
      evaluateFiscalClockSkew({
        lastClockSkewMs: Number.NaN,
        lastClockSkewMeasuredAt: baseMeasuredAt,
        nowMs: baseMeasuredMs,
      }),
      { state: 'unknown', stale: false }
    );

    assert.deepEqual(
      evaluateFiscalClockSkew({
        lastClockSkewMs: 5_000,
        lastClockSkewMeasuredAt: 'no-es-fecha',
        nowMs: baseMeasuredMs,
      }),
      { state: 'unknown', stale: false }
    );
  });

  it('clasifica límites exactos de ok, warn y blocked tanto para desfase positivo como negativo', () => {
    const warnMs = DEFAULT_CLOCK_SKEW_WARN_SECONDS * 1_000;
    const thresholdMs = DEFAULT_CLOCK_SKEW_THRESHOLD_SECONDS * 1_000;

    assert.deepEqual(
      evaluateFiscalClockSkew({
        lastClockSkewMs: warnMs,
        lastClockSkewMeasuredAt: baseMeasuredAt,
        nowMs: baseMeasuredMs + 10_000,
      }),
      { state: 'ok', stale: false, absSkewMs: warnMs }
    );

    assert.deepEqual(
      evaluateFiscalClockSkew({
        lastClockSkewMs: -(warnMs + 1),
        lastClockSkewMeasuredAt: baseMeasuredAt,
        nowMs: baseMeasuredMs + 10_000,
      }),
      { state: 'warn', stale: false, absSkewMs: warnMs + 1 }
    );

    assert.deepEqual(
      evaluateFiscalClockSkew({
        lastClockSkewMs: thresholdMs,
        lastClockSkewMeasuredAt: baseMeasuredAt,
        nowMs: baseMeasuredMs + 10_000,
      }),
      { state: 'warn', stale: false, absSkewMs: thresholdMs }
    );

    assert.deepEqual(
      evaluateFiscalClockSkew({
        lastClockSkewMs: -(thresholdMs + 1),
        lastClockSkewMeasuredAt: baseMeasuredAt,
        nowMs: baseMeasuredMs + 10_000,
      }),
      {
        state: 'blocked',
        stale: false,
        reason: 'skew_exceeded',
        absSkewMs: thresholdMs + 1,
      }
    );
  });

  it('bloquea por salto atrás del reloj solo cuando retrocede más allá del margen de gracia', () => {
    const insideGrace = baseMeasuredMs - CLOCK_SKEW_BACKWARD_GRACE_MS;
    assert.equal(
      evaluateFiscalClockSkew({
        lastClockSkewMs: 0,
        lastClockSkewMeasuredAt: baseMeasuredAt,
        nowMs: insideGrace,
      }).state,
      'ok'
    );

    assert.deepEqual(
      evaluateFiscalClockSkew({
        lastClockSkewMs: 0,
        lastClockSkewMeasuredAt: baseMeasuredAt,
        nowMs: baseMeasuredMs - CLOCK_SKEW_BACKWARD_GRACE_MS - 1,
      }),
      {
        state: 'blocked',
        stale: true,
        reason: 'clock_jumped_backward',
        absSkewMs: 0,
      }
    );
  });

  it('no trata como salto atrás corregir un reloj adelantado hacia la hora real de la DIAN', () => {
    // El equipo estaba 10 minutos adelantado (+600_000 ms) y luego se corrigió a la hora DIAN.
    const dianTimeMs = baseMeasuredMs - 600_000;
    const evaluation = evaluateFiscalClockSkew({
      lastClockSkewMs: 600_000,
      lastClockSkewMeasuredAt: baseMeasuredAt,
      nowMs: dianTimeMs,
    });

    assert.equal(evaluation.reason, 'skew_exceeded');
    assert.equal(evaluation.stale, false);
  });

  it('conserva la severidad cuando la medición vence por antigüedad y acota warnSeconds al umbral', () => {
    const staleNow = baseMeasuredMs + DEFAULT_CLOCK_SKEW_STALENESS_MS + 1;
    const staleWarn = evaluateFiscalClockSkew({
      lastClockSkewMs: 90_000,
      lastClockSkewMeasuredAt: baseMeasuredAt,
      nowMs: staleNow,
    });
    assert.deepEqual(staleWarn, { state: 'warn', stale: true, absSkewMs: 90_000 });

    const clampedWarn = evaluateFiscalClockSkew({
      lastClockSkewMs: 45_000,
      lastClockSkewMeasuredAt: baseMeasuredAt,
      thresholdSeconds: 60,
      warnSeconds: 120,
      nowMs: baseMeasuredMs,
    });
    assert.deepEqual(clampedWarn, { state: 'ok', stale: false, absSkewMs: 45_000 });
  });
});
