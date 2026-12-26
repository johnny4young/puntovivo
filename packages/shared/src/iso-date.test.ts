import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { isStrictIsoInstant, parseStrictIsoInstant } from './iso-date.ts';

describe('parseo estricto de fechas e instantes ISO-8601', () => {
  it('acepta fechas calendario válidas y las ancla a medianoche UTC', () => {
    assert.equal(parseStrictIsoInstant('2026-08-15'), Date.UTC(2026, 7, 15, 0, 0, 0));
    assert.equal(parseStrictIsoInstant('2024-02-29'), Date.UTC(2024, 1, 29, 0, 0, 0));
    assert.equal(parseStrictIsoInstant('2000-02-29'), Date.UTC(2000, 1, 29, 0, 0, 0));
    assert.equal(isStrictIsoInstant('2026-12-31'), true);
  });

  it('rechaza fechas imposibles que Date.parse desplaza silenciosamente al mes siguiente', () => {
    const impossibleDates = [
      '2026-02-29',
      '1900-02-29',
      '2026-02-30',
      '2026-04-31',
      '2026-06-31',
      '2026-09-31',
      '2026-11-31',
      '2026-00-10',
      '2026-13-01',
      '2026-01-00',
      '2026-01-32',
      '2026-02-30T10:00:00Z',
    ];

    for (const value of impossibleDates) {
      assert.equal(parseStrictIsoInstant(value), null, `debió rechazar ${value}`);
      assert.equal(isStrictIsoInstant(value), false, `isStrictIsoInstant debió rechazar ${value}`);
    }
  });

  it('acepta marcas de tiempo con o sin zona horaria y ancla las sin zona a UTC', () => {
    assert.equal(
      parseStrictIsoInstant('2026-08-15T14:30'),
      Date.UTC(2026, 7, 15, 14, 30, 0)
    );
    assert.equal(
      parseStrictIsoInstant('2026-08-15T14:30:45.123Z'),
      Date.UTC(2026, 7, 15, 14, 30, 45, 123)
    );
    assert.equal(
      parseStrictIsoInstant('2026-08-15T09:30:00-05:00'),
      Date.UTC(2026, 7, 15, 14, 30, 0)
    );
  });

  it('rechaza horas fuera de rango, segundos intercalares y formatos malformados', () => {
    const invalidTimestamps = [
      '',
      '2026/08/15',
      '15-08-2026',
      '2026-08-15 10:00:00',
      '2026-08-15T24:00:00Z',
      '2026-08-15T12:60:00Z',
      '2026-08-15T12:00:60Z',
      '2026-08-15T12:00:00+99:99',
      '2026-08-15T12:00:00Z trailing',
    ];

    for (const value of invalidTimestamps) {
      assert.equal(parseStrictIsoInstant(value), null, `debió rechazar ${value}`);
    }
  });
});
