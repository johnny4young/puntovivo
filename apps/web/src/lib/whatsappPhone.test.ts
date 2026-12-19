import { describe, expect, it } from 'vitest';
import { toWhatsAppNumber } from './whatsappPhone';

describe('toWhatsAppNumber', () => {
  it.each([
    ['3105551001', 'CO', '573105551001'],
    ['601 555 1234', 'CO', '576015551234'],
    ['+57 322 555 4102', 'CO', '573225554102'],
    ['573225554102', 'CO', '573225554102'],
    ['(310) 555-1001', 'US', '13105551001'],
    ['912345678', 'CL', '56912345678'],
    ['0991234567', 'EC', '593991234567'],
    ['0057 310 555 1001', 'MX', '573105551001'],
  ])('dials %s for a %s store as %s', (phone, country, expected) => {
    expect(toWhatsAppNumber(phone, country)).toBe(expected);
  });

  it.each([
    [null, 'CO'],
    ['12345', 'CO'],
    ['31055510', 'CO'],
    ['1155551234', 'AR'],
    ['3105551001', 'ZZ'],
  ])('refuses %s for a %s store', (phone, country) => {
    expect(toWhatsAppNumber(phone, country)).toBeNull();
  });
});
