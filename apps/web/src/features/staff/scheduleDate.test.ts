import { describe, expect, it } from 'vitest';
import {
  addCalendarDays,
  calendarDateAt,
  formatShiftTime,
  quincenaRange,
  startOfWeek,
  stepQuincena,
  wallFieldsAt,
} from './scheduleDate';

describe('schedule calendar helpers', () => {
  it('builds locale-independent calendar weeks', () => {
    expect(startOfWeek('2026-07-15', 1)).toBe('2026-07-13');
    expect(startOfWeek('2026-07-15', 0)).toBe('2026-07-12');
    expect(addCalendarDays('2026-12-29', 4)).toBe('2027-01-02');
  });

  it('formats instants in the tenant timezone rather than the browser timezone', () => {
    expect(calendarDateAt(new Date('2026-07-21T02:00:00.000Z'), 'America/Bogota')).toBe(
      '2026-07-20'
    );
    expect(wallFieldsAt('2026-07-20T13:30:00.000Z', 'America/Bogota')).toEqual({
      date: '2026-07-20',
      time: '08:30',
    });
  });

  it('formats shift times in the requested locale and timezone', () => {
    expect(formatShiftTime('2026-07-15T14:30:00.000Z', 'America/Bogota', 'en-US')).toBe('09:30 AM');
  });

  it('calcula rangos quincenales calendario para meses de 28, 29, 30 y 31 días y cambio de año', () => {
    expect(quincenaRange('2026-07-01')).toEqual({ fromDate: '2026-07-01', toDate: '2026-07-16' });
    expect(quincenaRange('2026-07-15')).toEqual({ fromDate: '2026-07-01', toDate: '2026-07-16' });
    expect(quincenaRange('2026-07-16')).toEqual({ fromDate: '2026-07-16', toDate: '2026-08-01' });
    expect(quincenaRange('2026-04-20')).toEqual({ fromDate: '2026-04-16', toDate: '2026-05-01' });
    expect(quincenaRange('2026-02-20')).toEqual({ fromDate: '2026-02-16', toDate: '2026-03-01' });
    expect(quincenaRange('2028-02-29')).toEqual({ fromDate: '2028-02-16', toDate: '2028-03-01' });
    expect(quincenaRange('2026-12-20')).toEqual({ fromDate: '2026-12-16', toDate: '2027-01-01' });
  });

  it('avanza y retrocede quincenas cruzando límites de mes, febrero bisiesto y cambio de año', () => {
    expect(stepQuincena('2026-07-01', 1)).toEqual({ fromDate: '2026-07-16', toDate: '2026-08-01' });
    expect(stepQuincena('2026-07-16', 1)).toEqual({ fromDate: '2026-08-01', toDate: '2026-08-16' });
    expect(stepQuincena('2026-07-16', -1)).toEqual({
      fromDate: '2026-07-01',
      toDate: '2026-07-16',
    });
    expect(stepQuincena('2026-07-01', -1)).toEqual({
      fromDate: '2026-06-16',
      toDate: '2026-07-01',
    });
    expect(stepQuincena('2026-03-01', -1)).toEqual({
      fromDate: '2026-02-16',
      toDate: '2026-03-01',
    });
    expect(stepQuincena('2028-03-01', -1)).toEqual({
      fromDate: '2028-02-16',
      toDate: '2028-03-01',
    });
    expect(stepQuincena('2026-12-16', 1)).toEqual({ fromDate: '2027-01-01', toDate: '2027-01-16' });
    expect(stepQuincena('2027-01-01', -1)).toEqual({
      fromDate: '2026-12-16',
      toDate: '2027-01-01',
    });
  });
});
