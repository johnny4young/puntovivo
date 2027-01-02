import { describe, expect, it } from 'vitest';
import { isColombiaHoliday } from './colombia-holidays.js';
import { addCalendarDays } from './timezone.js';

function holidaysOf(year: number): string[] {
  const dates: string[] = [];
  for (let date = `${year}-01-01`; date <= `${year}-12-31`; date = addCalendarDays(date, 1)) {
    if (isColombiaHoliday(date)) dates.push(date.slice(5));
  }
  return dates;
}

describe('festivos nacionales de Colombia', () => {
  it('2025: sin el de Chiquinquirá, y con dos festivos en el mismo lunes', () => {
    // San Pedro y el Sagrado Corazón coincidieron el 30 de junio.
    expect(holidaysOf(2025).join(' ')).toBe(
      '01-01 01-06 03-24 04-17 04-18 05-01 06-02 06-23 06-30 07-20 08-07 08-18 10-13 11-03 11-17 12-08 12-25'
    );
  });

  it('2026: diecinueve, con el lunes 13 de julio que agregó la Ley 2578', () => {
    expect(holidaysOf(2026).join(' ')).toBe(
      '01-01 01-12 03-23 04-02 04-03 05-01 05-18 06-08 06-15 06-29 07-13 07-20 08-07 08-17 10-12 11-02 11-16 12-08 12-25'
    );
  });

  it('2027: diecinueve, según el calendario publicado', () => {
    expect(holidaysOf(2027).join(' ')).toBe(
      '01-01 01-11 03-22 03-25 03-26 05-01 05-10 05-31 06-07 07-05 07-12 07-20 08-07 08-16 10-18 11-01 11-15 12-08 12-25'
    );
  });

  it('un festivo trasladable que cae en domingo pasa al lunes y el domingo no cuenta', () => {
    expect(isColombiaHoliday('2028-03-19')).toBe(false);
    expect(isColombiaHoliday('2028-03-20')).toBe(true);
  });
});
