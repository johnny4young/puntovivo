/** Pure resolution rule for overtime and ordinary-night pre-payroll review. */
import type { PayrollConceptCategory, PayrollSettlementReviewSnapshot } from '../../db/schema.js';
import type { PayrollEmployeeSettlementInput } from '../../trpc/schemas/payroll.js';

export type PayrollOvertimeReviewSnapshot = NonNullable<
  PayrollSettlementReviewSnapshot['overtimeReview']
>;

export interface ResolveOvertimeReviewInput {
  required: boolean;
  input: PayrollEmployeeSettlementInput['overtimeReview'];
  manualConcepts: readonly { category: PayrollConceptCategory; amount: number }[];
  reviewedByUserId: string;
  reviewedAt: string;
}

export interface ResolveOvertimeReviewResult {
  blocked: boolean;
  snapshot: PayrollOvertimeReviewSnapshot;
}

export function hasNonzeroManualEarning(
  manualConcepts: readonly { category: PayrollConceptCategory; amount: number }[]
): boolean {
  return manualConcepts.some(concept => concept.category === 'earning' && concept.amount > 0);
}

/**
 * Resolve overtime/night review without stamping actor metadata on blocked submissions.
 */
export function resolveOvertimeReview({
  required,
  input,
  manualConcepts,
  reviewedByUserId,
  reviewedAt,
}: ResolveOvertimeReviewInput): ResolveOvertimeReviewResult {
  if (!required) {
    return { blocked: false, snapshot: { status: 'not_required' } };
  }
  if (input?.status === 'not_applicable') {
    return {
      blocked: false,
      snapshot: {
        status: 'not_applicable',
        reason: input.reason,
        reviewedByUserId,
        reviewedAt,
      },
    };
  }
  if (input?.status === 'manual_concept_added' && hasNonzeroManualEarning(manualConcepts)) {
    return {
      blocked: false,
      snapshot: {
        status: 'manual_concept_added',
        reviewedByUserId,
        reviewedAt,
      },
    };
  }
  return { blocked: true, snapshot: { status: 'review_required' } };
}
