import { describe, expect, it } from 'vitest';

import { matchAllergy } from '../application/pharmacy/allergy-match.js';

describe('matchAllergy', () => {
  it.each([
    ['Amoxicilina trihidrato', 'Amoxicilina'],
    ['Diclofenaco sódico', 'Diclofenaco potásico'],
    ['Amoxicilina + Ácido clavulánico', 'Amoxicilina'],
    ['Amoxicilina', 'Amoxicilina + Ácido clavulánico'],
    ['Acetaminofén', 'Paracetamol'],
    ['Paracetamol', 'ACETAMINOFEN'],
    ['Dipirona sódica', 'Metamizol'],
    ['Ácido acetilsalicílico', 'Aspirina'],
    ['Aspirina', 'Ácido acetilsalicílico'],
    ['Penicilina G benzatínica', 'Penicilina'],
  ])('reads %s and an allergy to %s as the same substance', (medicine, allergy) => {
    expect(matchAllergy(medicine, allergy)).toBe('ingredient');
  });

  it.each([
    ['Amoxicilina', 'Penicilina'],
    ['Ampicilina', 'penicilinas'],
    ['Dicloxacilina sódica', 'Alergia a la penicilina'],
    ['Bencilpenicilina benzatínica', 'Penicilina'],
    ['Cefalexina', 'Cefalosporinas'],
    ['Amoxicilina', 'Cefalexina'],
    ['Trimetoprim + Sulfametoxazol', 'Sulfas'],
    ['Sulfadiazina de plata', 'Sulfa'],
    ['Ibuprofeno', 'AINEs'],
    ['Naproxeno sódico', 'Ibuprofeno'],
    ['Ácido mefenámico', 'Aspirina'],
  ])('reads %s and an allergy to %s as a related family', (medicine, allergy) => {
    expect(matchAllergy(medicine, allergy)).toBe('family');
  });

  it.each([
    ['Sulfato ferroso', 'Sulfa'],
    ['Sulfato de magnesio', 'Sulfas'],
    ['Acetaminofén', 'AINEs'],
    ['Acetaminofén', 'Ibuprofeno'],
    ['Azitromicina', 'Penicilina'],
    ['Ácido fólico', 'Ácido acetilsalicílico'],
    ['Loratadina', 'Amoxicilina + Ácido clavulánico'],
    [null, 'Penicilina'],
    ['', 'Penicilina'],
  ])('stays silent for %s and an allergy to %s', (medicine, allergy) => {
    expect(matchAllergy(medicine, allergy)).toBeNull();
  });
});
