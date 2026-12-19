/**
 * Country calling code and national number lengths for the store countries
 * whose local numbers can be dialed unambiguously. Argentina is left out: its
 * mobiles need an extra 9 after the country code.
 */
const NATIONAL_NUMBERING: Readonly<Record<string, { code: string; lengths: number[] }>> = {
  CL: { code: '56', lengths: [9] },
  CO: { code: '57', lengths: [10] },
  EC: { code: '593', lengths: [9] },
  MX: { code: '52', lengths: [10] },
  PA: { code: '507', lengths: [7, 8] },
  PE: { code: '51', lengths: [8, 9] },
  PY: { code: '595', lengths: [9] },
  US: { code: '1', lengths: [10] },
  UY: { code: '598', lengths: [8] },
  VE: { code: '58', lengths: [10] },
};

const E164_DIGITS = /^[1-9]\d{7,14}$/;

/**
 * The digits wa.me needs (E.164 without the plus), or null when the stored
 * phone cannot be placed in a country: a wrong guess would send the message
 * to a stranger.
 */
export function toWhatsAppNumber(phone: string | null, countryCode: string): string | null {
  const raw = phone?.trim() ?? '';
  if (!raw) return null;
  const digits = raw.replace(/\D/g, '');
  if (raw.startsWith('+') || digits.startsWith('00')) {
    const international = digits.replace(/^00/, '');
    return E164_DIGITS.test(international) ? international : null;
  }
  const numbering = NATIONAL_NUMBERING[countryCode];
  if (!numbering) return null;
  const national = digits.replace(/^0/, '');
  if (numbering.lengths.includes(national.length)) return `${numbering.code}${national}`;
  const withoutCode = digits.slice(numbering.code.length);
  if (digits.startsWith(numbering.code) && numbering.lengths.includes(withoutCode.length)) {
    return digits;
  }
  return null;
}
