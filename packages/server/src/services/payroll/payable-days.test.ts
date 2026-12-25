import { describe, expect, it } from 'vitest';
import { addCalendarDays } from '../reports/day-window.js';
import {
  availablePayrollDays,
  commercialDays,
  payrollDaysFromConcepts,
  type PriorPayrollDays,
} from './payable-days.js';

function available(
  activeFrom: string,
  activeUntil: string,
  priors: PriorPayrollDays[] = [],
  hiredOn?: string
): number {
  return availablePayrollDays(
    { activeFrom, activeUntil },
    priors,
    new Set(hiredOn === undefined ? [] : [hiredOn])
  );
}

function prior(fromDate: string, untilDate: string, days: number): PriorPayrollDays {
  return { fromDate, untilDate, days };
}

/** Consecutive periods of `size` days (or quincenas) covering one calendar month. */
function split(year: number, month: number, size: number | 'quincena'): Array<[string, string]> {
  const start = `${year}-${String(month).padStart(2, '0')}-01`;
  const end = `${addCalendarDays(start, 31).slice(0, 7)}-01`;
  if (size === 'quincena') {
    const cut = addCalendarDays(start, 15);
    return [
      [start, cut],
      [cut, end],
    ];
  }
  const periods: Array<[string, string]> = [];
  for (let from = start; from < end;) {
    const next = addCalendarDays(from, size);
    const until = next < end ? next : end;
    periods.push([from, until]);
    from = until;
  }
  return periods;
}

const months = [2026, 2027, 2028].flatMap(year =>
  Array.from({ length: 12 }, (_, index) => [year, index + 1] as const)
);

describe('días pagables de la pre-nómina', () => {
  it.each(months)('reparte exactamente 30 días en %i-%i con cualquier corte', (year, month) => {
    for (const size of [1, 7, 'quincena', 31] as const) {
      const settled: PriorPayrollDays[] = [];
      let total = 0;
      for (const [from, until] of split(year, month, size)) {
        const days = available(from, until, settled);
        expect(days).toBe(commercialDays(from, until));
        settled.push(prior(from, until, days));
        total += days;
      }
      expect(total).toBe(30);
    }
  });

  it.each([
    ['2026-08-01', '2026-08-16', 15],
    ['2026-08-16', '2026-09-01', 15],
    ['2026-02-01', '2026-02-16', 15],
    ['2026-02-16', '2026-03-01', 15],
    ['2026-08-10', '2026-08-16', 6],
    ['2026-08-10', '2026-09-01', 21],
    ['2026-08-15', '2026-08-25', 10],
    ['2026-08-31', '2026-09-07', 6],
    ['2026-02-23', '2026-03-02', 9],
    ['2026-08-31', '2026-09-01', 0],
    ['2026-01-31', '2026-03-03', 30],
    ['2026-02-10', '2026-03-13', 30],
  ])('cuenta la ventana %s a %s como %i días', (from, until, days) => {
    expect(available(from, until)).toBe(days);
  });

  it('reconoce el día 31 a quien ingresa ese día', () => {
    const hired = '2026-08-31';
    expect(available(hired, '2026-09-01', [], hired)).toBe(1);
    expect(available(hired, '2026-09-07', [], hired)).toBe(7);
    expect(available(hired, '2026-09-16', [], hired)).toBe(16);
    expect(available('2026-09-16', '2026-10-01', [prior(hired, '2026-09-16', 16)], hired)).toBe(15);
  });

  it('no reconoce el día 31 a quien ya trabajaba, aunque un corte anterior empiece ese día', () => {
    const july = prior('2026-07-31', '2026-08-31', 30);
    const renewed = available('2026-08-31', '2026-09-16', [july]);
    const rest = available('2026-09-16', '2026-10-01', [
      july,
      prior('2026-08-31', '2026-09-16', renewed),
    ]);
    expect([renewed, rest]).toEqual([15, 15]);
  });

  it('conserva los días de cada semana de un ingreso en día 31 en cualquier orden', () => {
    const hired = '2026-08-31';
    const weeks = [0, 7, 14, 21, 28].map(
      offset => [addCalendarDays(hired, offset), addCalendarDays(hired, offset + 7)] as const
    );
    for (const order of [
      [0, 1, 2, 3, 4],
      [4, 3, 2, 1, 0],
      [2, 0, 4, 1, 3],
    ]) {
      const settled: PriorPayrollDays[] = [];
      for (const index of order) {
        const [from, until] = weeks[index]!;
        const own = available(from, until, [], hired);
        expect(available(from, until, settled, hired)).toBe(own);
        settled.push(prior(from, until, own));
      }
    }
  });

  it('no recorta una semana porque la anterior cruzó el fin de mes', () => {
    const crossing = prior('2026-07-27', '2026-08-03', 6);
    expect(available('2026-08-03', '2026-08-10', [crossing])).toBe(7);
    expect(available('2026-07-20', '2026-07-27', [crossing])).toBe(7);
  });

  it('deja en cero la segunda quincena si la primera ya pagó el mes completo', () => {
    expect(available('2026-08-16', '2026-09-01', [prior('2026-08-01', '2026-08-16', 30)])).toBe(0);
  });

  it('carga una sola vez el exceso de una corrida inflada que cruza dos meses', () => {
    const inflated = prior('2026-07-27', '2026-08-10', 30);
    // July keeps its 4 days and August takes 9 of its own plus the 17 in excess.
    expect(available('2026-07-01', '2026-07-31', [inflated])).toBe(26);
    expect(available('2026-07-13', '2026-07-27', [inflated])).toBe(14);
    expect(available('2026-08-10', '2026-09-01', [inflated])).toBe(4);
  });

  it('lee los días pagados, incluso en líneas de transporte antiguas sin cantidad', () => {
    const salary = (unit: 'days' | 'seconds', quantity: number) => ({
      code: 'base_salary',
      unit,
      quantity,
    });
    const transport = (quantity: number | null) => ({
      code: 'transport_assistance',
      unit: quantity === null ? ('amount' as const) : ('days' as const),
      quantity,
    });
    expect(payrollDaysFromConcepts([salary('days', 15)])).toEqual({
      salaryDays: 15,
      transportDays: 0,
    });
    expect(payrollDaysFromConcepts([salary('days', 15), transport(null)])).toEqual({
      salaryDays: 15,
      transportDays: 15,
    });
    expect(payrollDaysFromConcepts([salary('seconds', 28_800), transport(null)])).toEqual({
      salaryDays: 0,
      transportDays: 30,
    });
    expect(payrollDaysFromConcepts([salary('seconds', 28_800), transport(4)])).toEqual({
      salaryDays: 0,
      transportDays: 4,
    });
  });
});
