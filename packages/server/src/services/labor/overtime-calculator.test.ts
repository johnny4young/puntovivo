import { describe, expect, it } from 'vitest';
import {
  calculateOvertime,
  classifyAttendanceInWindow,
  type OvertimeShiftInput,
} from './overtime-calculator.js';
import type { OvertimeCountry } from './overtime-policy.js';

const HOUR = 3_600;

function shift(
  id: string,
  startedAt: string,
  endedAt: string,
  breaks: OvertimeShiftInput['breaks'] = []
): OvertimeShiftInput {
  return { id, userId: 'employee-1', startedAt, endedAt, breaks };
}

function calculate(countryCode: OvertimeCountry, shifts: OvertimeShiftInput[], timeZone = 'UTC') {
  return calculateOvertime({ countryCode, timeZone, firstDayOfWeek: 1, shifts });
}

describe('overtime calculator', () => {
  it('returns no allocations when there is no attendance evidence', () => {
    expect(calculate('CO', [])).toEqual(new Map());
  });

  it('subtracts breaks and classifies Colombia weekly overtime without double counting', () => {
    const shifts = Array.from({ length: 5 }, (_, day) =>
      shift(
        `shift-${day}`,
        `2026-07-${String(20 + day).padStart(2, '0')}T08:00:00.000Z`,
        `2026-07-${String(20 + day).padStart(2, '0')}T17:00:00.000Z`,
        [
          {
            startedAt: `2026-07-${String(20 + day).padStart(2, '0')}T12:00:00.000Z`,
            endedAt: `2026-07-${String(20 + day).padStart(2, '0')}T12:30:00.000Z`,
          },
        ]
      )
    );
    const result = calculate('CO', shifts);

    expect(result.get('shift-4')).toMatchObject({
      regularSeconds: 8 * HOUR,
      overtimeSeconds: 30 * 60,
      premiums: [{ code: 'co_day_overtime', multiplier: 1.25, seconds: 30 * 60 }],
    });
    expect([...result.values()].reduce((sum, item) => sum + item.regularSeconds, 0)).toBe(
      42 * HOUR
    );
  });

  it('splits Colombia overtime at the effective 19:00 night boundary', () => {
    const result = calculate('CO', [
      shift('day', '2026-07-20T00:00:00.000Z', '2026-07-21T18:00:00.000Z'),
      shift('overtime', '2026-07-21T18:00:00.000Z', '2026-07-21T20:00:00.000Z'),
    ]).get('overtime');

    expect(result?.premiums).toEqual([
      { code: 'co_day_overtime', multiplier: 1.25, seconds: HOUR },
      { code: 'co_night_overtime', multiplier: 1.75, seconds: HOUR },
    ]);
  });

  it('allocates Mexico weekly overtime to double and triple tiers', () => {
    const result = calculate(
      'MX',
      Array.from({ length: 6 }, (_, day) =>
        shift(
          `shift-${day}`,
          `2026-07-${String(20 + day).padStart(2, '0')}T08:00:00.000Z`,
          `2026-07-${String(20 + day).padStart(2, '0')}T18:00:00.000Z`
        )
      )
    );
    const totals = [...result.values()].reduce(
      (summary, allocation) => {
        summary.regular += allocation.regularSeconds;
        summary.overtime += allocation.overtimeSeconds;
        for (const premium of allocation.premiums) {
          summary.premiums[premium.code] = (summary.premiums[premium.code] ?? 0) + premium.seconds;
        }
        return summary;
      },
      { regular: 0, overtime: 0, premiums: {} as Record<string, number> }
    );

    expect(totals).toEqual({
      regular: 48 * HOUR,
      overtime: 12 * HOUR,
      premiums: {
        mx_double_overtime: 9 * HOUR,
        mx_triple_overtime: 3 * HOUR,
      },
    });
  });

  it('allocates Peru daily overtime after eight hours to 25 and 35 percent tiers', () => {
    const result = calculate('PE', [
      shift('long-day', '2026-07-20T08:00:00.000Z', '2026-07-20T20:00:00.000Z'),
    ]).get('long-day');

    expect(result).toEqual({
      regularSeconds: 8 * HOUR,
      overtimeSeconds: 4 * HOUR,
      premiums: [
        { code: 'pe_first_two_overtime', multiplier: 1.25, seconds: 2 * HOUR },
        { code: 'pe_additional_overtime', multiplier: 1.35, seconds: 2 * HOUR },
      ],
      policyIds: ['PE-48H'],
    });
  });

  it('uses Chile weekly-only threshold and preserves cross-midnight elapsed time', () => {
    const result = calculate('CL', [
      shift('week', '2026-07-20T08:00:00.000Z', '2026-07-22T03:00:00.000Z'),
    ]).get('week');

    expect(result).toMatchObject({ regularSeconds: 42 * HOUR, overtimeSeconds: HOUR });
  });

  it('classifies Argentina Saturday afternoon overtime at the rest-day rate', () => {
    const regularWeek = Array.from({ length: 5 }, (_, day) =>
      shift(
        `weekday-${day}`,
        `2026-07-${String(20 + day).padStart(2, '0')}T08:00:00.000Z`,
        `2026-07-${String(20 + day).padStart(2, '0')}T17:00:00.000Z`
      )
    );
    const result = calculate('AR', [
      ...regularWeek,
      shift('saturday-regular', '2026-07-25T09:00:00.000Z', '2026-07-25T12:00:00.000Z'),
      shift('saturday-overtime', '2026-07-25T12:00:00.000Z', '2026-07-25T15:00:00.000Z'),
    ]).get('saturday-overtime');

    expect(result?.premiums).toEqual([
      { code: 'ar_ordinary_overtime', multiplier: 1.5, seconds: HOUR },
      { code: 'ar_rest_day_overtime', multiplier: 2, seconds: 2 * HOUR },
    ]);
  });

  it('merges overlapping breaks defensively instead of subtracting them twice', () => {
    const result = calculate('PE', [
      shift('breaks', '2026-07-20T08:00:00.000Z', '2026-07-20T18:00:00.000Z', [
        { startedAt: '2026-07-20T12:00:00.000Z', endedAt: '2026-07-20T13:00:00.000Z' },
        { startedAt: '2026-07-20T12:30:00.000Z', endedAt: '2026-07-20T13:30:00.000Z' },
      ]),
    ]).get('breaks');

    expect(result).toMatchObject({ regularSeconds: 8 * HOUR, overtimeSeconds: 30 * 60 });
  });

  it('resets daily thresholds at midnight in the tenant timezone', () => {
    const result = calculate(
      'PE',
      [shift('local-midnight', '2026-07-22T03:00:00.000Z', '2026-07-22T13:00:00.000Z')],
      'America/Bogota'
    ).get('local-midnight');

    expect(result).toMatchObject({ regularSeconds: 10 * HOUR, overtimeSeconds: 0 });
  });
});

describe('classifyAttendanceInWindow', () => {
  it('clasifica siete turnos nocturnos 18:00-04:00 en Colombia con ordinarias, extras, nocturnas y dominicales', () => {
    const shifts = [
      shift('s1', '2026-08-03T23:00:00.000Z', '2026-08-04T09:00:00.000Z'),
      shift('s2', '2026-08-04T23:00:00.000Z', '2026-08-05T09:00:00.000Z'),
      shift('s3', '2026-08-05T23:00:00.000Z', '2026-08-06T09:00:00.000Z'),
      shift('s4', '2026-08-06T23:00:00.000Z', '2026-08-07T09:00:00.000Z'),
      shift('s5', '2026-08-07T23:00:00.000Z', '2026-08-08T09:00:00.000Z'),
      shift('s6', '2026-08-08T23:00:00.000Z', '2026-08-09T09:00:00.000Z'),
      shift('s7', '2026-08-09T23:00:00.000Z', '2026-08-10T09:00:00.000Z'),
    ];
    const result = classifyAttendanceInWindow({
      countryCode: 'CO',
      timeZone: 'America/Bogota',
      firstDayOfWeek: 1,
      windowFrom: '2026-08-01T05:00:00.000Z',
      windowUntil: '2026-09-01T05:00:00.000Z',
      shifts,
    });

    expect(result).toEqual({
      regularSeconds: 46 * HOUR,
      overtimeSeconds: 24 * HOUR,
      dayOvertimeSeconds: 2 * HOUR,
      nightOvertimeSeconds: 22 * HOUR,
      ordinaryNightSeconds: 41 * HOUR,
      sundaySeconds: 10 * HOUR,
      holidaySeconds: 10 * HOUR,
      policyIds: ['CO-2026-42H'],
    });
  });

  it('suma solo regularMs a ordinaryNightSeconds en un segmento nocturno mixto con extra', () => {
    // 5 turnos de 8h (40h) lunes-viernes + 1h diurna y 3h nocturnas (20:00-23:00 CO) el sabado:
    // quedan 1h ordinaria nocturna y 2h extra nocturna en el mismo segmento nocturno.
    const shifts = [
      shift('mon', '2026-08-03T13:00:00.000Z', '2026-08-03T21:00:00.000Z'), // 8h
      shift('tue', '2026-08-04T13:00:00.000Z', '2026-08-04T21:00:00.000Z'), // 8h
      shift('wed', '2026-08-05T13:00:00.000Z', '2026-08-05T21:00:00.000Z'), // 8h
      shift('thu', '2026-08-06T13:00:00.000Z', '2026-08-06T21:00:00.000Z'), // 8h
      shift('fri', '2026-08-07T13:00:00.000Z', '2026-08-07T21:00:00.000Z'), // 8h (40h)
      shift('sat-day', '2026-08-08T13:00:00.000Z', '2026-08-08T14:00:00.000Z'), // 1h (41h)
      shift('sat-night', '2026-08-09T01:00:00.000Z', '2026-08-09T04:00:00.000Z'), // 20:00-23:00 CO (3h)
    ];
    const result = classifyAttendanceInWindow({
      countryCode: 'CO',
      timeZone: 'America/Bogota',
      firstDayOfWeek: 1,
      windowFrom: '2026-08-01T05:00:00.000Z',
      windowUntil: '2026-09-01T05:00:00.000Z',
      shifts,
    });

    expect(result).toEqual({
      regularSeconds: 42 * HOUR,
      overtimeSeconds: 2 * HOUR,
      dayOvertimeSeconds: 0,
      nightOvertimeSeconds: 2 * HOUR,
      ordinaryNightSeconds: 1 * HOUR,
      sundaySeconds: 0,
      holidaySeconds: 8 * HOUR,
      policyIds: ['CO-2026-42H'],
    });
  });

  it('detecta horas nocturnas ordinarias aun cuando overtimeSeconds es cero', () => {
    const shifts = [3, 4, 5, 6, 7].map(day =>
      shift(
        `night-${day}`,
        `2026-08-0${day + 1}T01:00:00.000Z`,
        `2026-08-0${day + 1}T09:00:00.000Z`
      )
    );
    const result = classifyAttendanceInWindow({
      countryCode: 'CO',
      timeZone: 'America/Bogota',
      firstDayOfWeek: 1,
      windowFrom: '2026-08-01T05:00:00.000Z',
      windowUntil: '2026-09-01T05:00:00.000Z',
      shifts,
    });

    expect(result).toEqual({
      regularSeconds: 40 * HOUR,
      overtimeSeconds: 0,
      dayOvertimeSeconds: 0,
      nightOvertimeSeconds: 0,
      ordinaryNightSeconds: 40 * HOUR,
      sundaySeconds: 0,
      holidaySeconds: 8 * HOUR,
      policyIds: ['CO-2026-42H'],
    });
  });

  it('reporta sundaySeconds en turno dominical diurno sin marcar extras ni nocturnas', () => {
    const result = classifyAttendanceInWindow({
      countryCode: 'CO',
      timeZone: 'America/Bogota',
      firstDayOfWeek: 1,
      windowFrom: '2026-08-01T05:00:00.000Z',
      windowUntil: '2026-09-01T05:00:00.000Z',
      shifts: [shift('sun', '2026-08-09T13:00:00.000Z', '2026-08-09T21:00:00.000Z')],
    });

    expect(result).toEqual({
      regularSeconds: 8 * HOUR,
      overtimeSeconds: 0,
      dayOvertimeSeconds: 0,
      nightOvertimeSeconds: 0,
      ordinaryNightSeconds: 0,
      sundaySeconds: 8 * HOUR,
      holidaySeconds: 0,
      policyIds: ['CO-2026-42H'],
    });
  });

  describe('horas en festivo', () => {
    const classify = (from: string, to: string, countryCode: 'CO' | 'MX' = 'CO') =>
      classifyAttendanceInWindow({
        countryCode,
        timeZone: 'America/Bogota',
        firstDayOfWeek: 1,
        windowFrom: '2024-01-01T05:00:00.000Z',
        windowUntil: '2028-01-01T05:00:00.000Z',
        shifts: [shift('shift', from, to)],
      });

    it('reporta un turno diurno en festivo entre semana, que no trae extras ni nocturnas', () => {
      // Viernes 7 de agosto de 2026, Batalla de Boyacá, 08:00-16:00.
      expect(classify('2026-08-07T13:00:00.000Z', '2026-08-07T21:00:00.000Z')).toMatchObject({
        regularSeconds: 8 * HOUR,
        overtimeSeconds: 0,
        ordinaryNightSeconds: 0,
        sundaySeconds: 0,
        holidaySeconds: 8 * HOUR,
      });
    });

    it('separa a medianoche un turno que pasa de domingo a lunes festivo', () => {
      // Domingo 11 de octubre de 2026 a las 22:00 hasta el lunes festivo a las 04:00.
      expect(classify('2026-10-12T03:00:00.000Z', '2026-10-12T09:00:00.000Z')).toMatchObject({
        sundaySeconds: 2 * HOUR,
        holidaySeconds: 4 * HOUR,
      });
    });

    it('cuenta una sola vez un festivo que cae en domingo', () => {
      // Domingo 8 de diciembre de 2024, Inmaculada Concepción.
      expect(classify('2024-12-08T13:00:00.000Z', '2024-12-08T21:00:00.000Z')).toMatchObject({
        sundaySeconds: 8 * HOUR,
        holidaySeconds: 0,
      });
    });

    it('no aplica el calendario de Colombia a otro país', () => {
      expect(
        classify('2026-08-07T13:00:00.000Z', '2026-08-07T21:00:00.000Z', 'MX').holidaySeconds
      ).toBe(0);
    });
  });

  it('usa el contexto previo de la semana laboral cuando el periodo inicia en sabado', () => {
    // 40h lunes-viernes 27-31 jul (fuera de ventana) + 8h sabado 1 ago (en ventana):
    // 2h ordinarias + 6h extra diurna en ventana.
    const shifts = [27, 28, 29, 30, 31].map(day =>
      shift(`jul-${day}`, `2026-07-${day}T13:00:00.000Z`, `2026-07-${day}T21:00:00.000Z`)
    );
    shifts.push(shift('aug-01', '2026-08-01T13:00:00.000Z', '2026-08-01T21:00:00.000Z'));

    const result = classifyAttendanceInWindow({
      countryCode: 'CO',
      timeZone: 'America/Bogota',
      firstDayOfWeek: 1,
      windowFrom: '2026-08-01T05:00:00.000Z',
      windowUntil: '2026-09-01T05:00:00.000Z',
      shifts,
    });

    expect(result).toEqual({
      regularSeconds: 2 * HOUR,
      overtimeSeconds: 6 * HOUR,
      dayOvertimeSeconds: 6 * HOUR,
      nightOvertimeSeconds: 0,
      ordinaryNightSeconds: 0,
      sundaySeconds: 0,
      holidaySeconds: 0,
      policyIds: ['CO-2026-42H'],
    });
  });

  it('iguala el redondeo por turno de calculateOvertime con marcas de milisegundos', () => {
    const shifts = [
      shift('ms-1', '2026-08-03T13:00:00.200Z', '2026-08-03T13:00:01.900Z'),
      shift('ms-2', '2026-08-04T13:00:00.100Z', '2026-08-04T13:00:01.800Z'),
    ];
    const fromCalculate = calculateOvertime({
      countryCode: 'CO',
      timeZone: 'America/Bogota',
      firstDayOfWeek: 1,
      shifts,
    });
    const expectedRegular = [...fromCalculate.values()].reduce(
      (sum, item) => sum + item.regularSeconds,
      0
    );
    const result = classifyAttendanceInWindow({
      countryCode: 'CO',
      timeZone: 'America/Bogota',
      firstDayOfWeek: 1,
      windowFrom: '2026-08-01T05:00:00.000Z',
      windowUntil: '2026-09-01T05:00:00.000Z',
      shifts,
    });

    expect(result.regularSeconds).toBe(expectedRegular);
    expect(result.regularSeconds).toBe(2);
  });
});
