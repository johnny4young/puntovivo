import { describe, expect, it } from 'vitest';
import { hasNonzeroManualEarning, resolveOvertimeReview } from './overtime-review.js';

describe('overtime review resolution', () => {
  it('detecta solo devengos manuales con monto mayor a cero', () => {
    expect(hasNonzeroManualEarning([])).toBe(false);
    expect(hasNonzeroManualEarning([{ category: 'earning', amount: 0 }])).toBe(false);
    expect(hasNonzeroManualEarning([{ category: 'deduction', amount: 170_000 }])).toBe(false);
    expect(hasNonzeroManualEarning([{ category: 'employer_contribution', amount: 170_000 }])).toBe(
      false
    );
    expect(hasNonzeroManualEarning([{ category: 'earning', amount: 170_000 }])).toBe(true);
  });

  it('devuelve not_required sin bloquear cuando la revision no es obligatoria', () => {
    expect(
      resolveOvertimeReview({
        required: false,
        input: undefined,
        manualConcepts: [],
        reviewedByUserId: 'admin-1',
        reviewedAt: '2026-08-31T12:00:00.000Z',
      })
    ).toEqual({
      blocked: false,
      snapshot: { status: 'not_required' },
    });
  });

  it('bloquea y persiste review_required sin responsable cuando falta resolucion valida', () => {
    for (const input of [
      undefined,
      { status: 'review_required' as const },
      { status: 'not_required' as const },
      { status: 'manual_concept_added' as const },
    ]) {
      expect(
        resolveOvertimeReview({
          required: true,
          input,
          manualConcepts: [{ category: 'deduction', amount: 50_000 }],
          reviewedByUserId: 'admin-1',
          reviewedAt: '2026-08-31T12:00:00.000Z',
        })
      ).toEqual({
        blocked: true,
        snapshot: { status: 'review_required' },
      });
    }
  });

  it('resuelve y sella actor y fecha con manual_concept_added y devengo positivo', () => {
    expect(
      resolveOvertimeReview({
        required: true,
        input: { status: 'manual_concept_added' },
        manualConcepts: [{ category: 'earning', amount: 170_000 }],
        reviewedByUserId: 'admin-1',
        reviewedAt: '2026-08-31T12:00:00.000Z',
      })
    ).toEqual({
      blocked: false,
      snapshot: {
        status: 'manual_concept_added',
        reviewedByUserId: 'admin-1',
        reviewedAt: '2026-08-31T12:00:00.000Z',
      },
    });
  });

  it('resuelve y sella actor, fecha y motivo con not_applicable', () => {
    expect(
      resolveOvertimeReview({
        required: true,
        input: {
          status: 'not_applicable',
          reason: 'Empleado de direccion y confianza sin recargo aplicable',
        },
        manualConcepts: [],
        reviewedByUserId: 'admin-1',
        reviewedAt: '2026-08-31T12:00:00.000Z',
      })
    ).toEqual({
      blocked: false,
      snapshot: {
        status: 'not_applicable',
        reason: 'Empleado de direccion y confianza sin recargo aplicable',
        reviewedByUserId: 'admin-1',
        reviewedAt: '2026-08-31T12:00:00.000Z',
      },
    });
  });
});
