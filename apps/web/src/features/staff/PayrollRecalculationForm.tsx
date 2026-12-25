import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Modal, ModalButton } from '@/components/form-controls/Modal';
import { Button } from '@/components/ui';
import { trpc } from '@/lib/trpc';
import { translateServerError } from '@/lib/translateServerError';
import {
  parsePayrollMoney,
  payrollHoursToSeconds,
  type PayrollManualConcept,
  type PayrollPreparationEmployee,
  type PayrollRun,
  type PayrollSettlementInput,
} from './payrollTypes';

type ReviewChoice = 'review_required' | 'applies' | 'does_not_apply';
interface ConceptDraft {
  key: string;
  category: PayrollManualConcept['category'];
  code: string;
  label: string;
  amount: string;
  reason: string;
}
interface EmployeeDraft {
  selected: boolean;
  payrollDays: string;
  workedHours: string;
  employeeClassification: PayrollSettlementInput['employeeClassification'];
  holidayCalendarReviewed: boolean;
  employeeRestDayReviewed: boolean;
  contributionExemption: ReviewChoice;
  contributionBaseAmount: string;
  transportAssistance: ReviewChoice;
  transportDays: string;
  withholdingStatus: 'review_required' | 'complete';
  withholdingAmount: string;
  benefitsReviewed: boolean;
  reviewReason: string;
  concepts: ConceptDraft[];
}
/** Day counts stay unset until typed, so a refetched preparation can still update the proposal. */
type StoredDraft = Omit<EmployeeDraft, 'payrollDays' | 'transportDays'> & {
  payrollDays: string | null;
  transportDays: string | null;
  /** The proposal these values were reviewed against. */
  proposal: string;
};
function conceptDraft(): ConceptDraft {
  return {
    key: crypto.randomUUID(),
    category: 'earning',
    code: '',
    label: '',
    amount: '',
    reason: '',
  };
}

function proposalKey({ payBasis, derivedWorkedSeconds, payableDays }: PayrollPreparationEmployee) {
  return [
    payBasis,
    derivedWorkedSeconds,
    payableDays?.maxPayrollDays,
    payableDays?.proposedTransportDays,
  ].join('/');
}

function initialDraft(run: PayrollRun, proposal: string): StoredDraft {
  const adjustment = run.kind === 'adjustment';
  return {
    selected: true,
    payrollDays: adjustment ? '0' : null,
    workedHours: adjustment ? '0' : '',
    employeeClassification: adjustment ? 'private_cst' : 'review_required',
    holidayCalendarReviewed: adjustment,
    employeeRestDayReviewed: adjustment,
    contributionExemption: adjustment ? 'does_not_apply' : 'review_required',
    contributionBaseAmount: adjustment ? '0' : '',
    transportAssistance: adjustment ? 'does_not_apply' : 'review_required',
    transportDays: null,
    proposal,
    withholdingStatus: adjustment ? 'complete' : 'review_required',
    withholdingAmount: adjustment ? '0' : '',
    benefitsReviewed: adjustment,
    reviewReason: '',
    concepts: adjustment ? [conceptDraft()] : [],
  };
}

/** A changed proposal clears the amounts typed for the previous one, so they are reviewed again. */
function currentDraft(
  run: PayrollRun,
  employee: PayrollPreparationEmployee,
  stored: StoredDraft | undefined
): StoredDraft {
  const proposal = proposalKey(employee);
  if (!stored) return initialDraft(run, proposal);
  if (stored.proposal === proposal) return stored;
  return {
    ...stored,
    proposal,
    payrollDays: stored.payrollDays && '',
    transportDays: stored.transportDays && '',
    contributionBaseAmount: '',
    withholdingAmount: '',
  };
}

function wholeDays(value: string): number | null {
  return /^\d+$/.test(value.trim()) ? Number(value) : null;
}

/** Days typed above the server's limit, with the limit and the field that exceeds it. */
function daysAboveLimit(
  employee: PayrollPreparationEmployee,
  draft: EmployeeDraft
): { field: 'payrollDaysAboveMax' | 'transportDaysAboveMax'; max: number } | null {
  if (!employee.payableDays) return null;
  const { maxPayrollDays, maxTransportDays } = employee.payableDays;
  const monthly = employee.payBasis === 'monthly';
  if (monthly && (wholeDays(draft.payrollDays) ?? 0) > maxPayrollDays)
    return { field: 'payrollDaysAboveMax', max: maxPayrollDays };
  const transportDays = wholeDays(monthly ? draft.payrollDays : draft.transportDays) ?? 0;
  if (draft.transportAssistance === 'applies' && transportDays > maxTransportDays)
    return { field: 'transportDaysAboveMax', max: maxTransportDays };
  return null;
}

/** Whether other runs of the month already took days this employee would otherwise have. */
function daysAlreadySettled(employee: PayrollPreparationEmployee, draft: EmployeeDraft): boolean {
  if (!employee.payableDays) return false;
  const { periodDays, maxPayrollDays, maxTransportDays } = employee.payableDays;
  const monthly = employee.payBasis === 'monthly';
  return (
    (monthly && maxPayrollDays < periodDays) ||
    ((!monthly || draft.transportAssistance === 'applies') && maxTransportDays < periodDays)
  );
}

function buildSettlement(
  employee: PayrollPreparationEmployee,
  draft: EmployeeDraft
): PayrollSettlementInput | null {
  if (employee.payBasis === null || employee.configurationBlockers.length > 0) return null;
  const monthly = employee.payBasis === 'monthly';
  const payrollDays = monthly ? wholeDays(draft.payrollDays) : null;
  const reviewsTransportDays = !monthly && draft.transportAssistance === 'applies';
  const transportAssistanceDays = reviewsTransportDays ? wholeDays(draft.transportDays) : null;
  const ordinaryWorkedSeconds = monthly
    ? null
    : (employee.derivedWorkedSeconds ?? payrollHoursToSeconds(draft.workedHours));
  const contributionBaseAmount = draft.contributionBaseAmount.trim()
    ? parsePayrollMoney(draft.contributionBaseAmount)
    : null;
  const withholdingAmount = draft.withholdingAmount.trim()
    ? parsePayrollMoney(draft.withholdingAmount)
    : null;
  const concepts: PayrollManualConcept[] = [];
  for (const concept of draft.concepts) {
    const amount = parsePayrollMoney(concept.amount);
    if (
      amount === null ||
      !/^[a-z][a-z0-9_]{0,49}$/.test(concept.code.trim()) ||
      !concept.label.trim() ||
      concept.reason.trim().length < 10
    )
      return null;
    concepts.push({
      category: concept.category,
      code: concept.code.trim(),
      label: concept.label.trim(),
      amount,
      reason: concept.reason.trim(),
    });
  }
  if (
    (monthly && (payrollDays === null || payrollDays < 0 || payrollDays > 30)) ||
    (!monthly && ordinaryWorkedSeconds === null) ||
    (reviewsTransportDays && transportAssistanceDays === null) ||
    contributionBaseAmount === null ||
    draft.employeeClassification === 'review_required' ||
    draft.contributionExemption === 'review_required' ||
    draft.transportAssistance === 'review_required' ||
    !draft.holidayCalendarReviewed ||
    !draft.employeeRestDayReviewed ||
    !draft.benefitsReviewed ||
    draft.reviewReason.trim().length < 10 ||
    (draft.withholdingStatus === 'complete' && withholdingAmount === null)
  )
    return null;
  return {
    userId: employee.userId,
    payrollDays,
    ordinaryWorkedSeconds,
    employeeClassification: draft.employeeClassification,
    holidayCalendarReviewed: draft.holidayCalendarReviewed,
    employeeRestDayReviewed: draft.employeeRestDayReviewed,
    contributionExemption: draft.contributionExemption,
    contributionBaseAmount,
    transportAssistance: draft.transportAssistance,
    transportAssistanceDays,
    withholding:
      draft.withholdingStatus === 'complete'
        ? {
            status: 'complete',
            amount: withholdingAmount!,
            reason: draft.reviewReason.trim(),
          }
        : { status: 'review_required' },
    benefitsReviewed: draft.benefitsReviewed,
    reviewReason: draft.reviewReason.trim(),
    manualConcepts: concepts,
  };
}

/** Explicit review form; no statutory choice or amount is silently inferred by the UI. */
export function PayrollRecalculationForm({
  run,
  saving,
  error,
  onClose,
  onSubmit,
}: {
  run: PayrollRun;
  saving: boolean;
  error: string | null;
  onClose: () => void;
  onSubmit: (
    employees: PayrollSettlementInput[],
    authorityToken: string,
    policyAcknowledged: boolean,
    reason: string
  ) => Promise<void>;
}) {
  const { t } = useTranslation(['payroll', 'errors', 'workforceErrors']);
  const preparation = trpc.workforce.payroll.runs.preparation.useQuery(
    { runId: run.id },
    { gcTime: 0, staleTime: 0 }
  );
  const eligible = preparation.data?.employees ?? [];
  const [drafts, setDrafts] = useState<Record<string, StoredDraft>>({});
  const [policyAcknowledged, setPolicyAcknowledged] = useState(false);
  const [reason, setReason] = useState('');
  const [validationError, setValidationError] = useState<string | null>(null);
  const loading = preparation.isPending;
  const failure = preparation.error;
  const attendanceBlocked = eligible.some(employee => employee.attendanceBlockers.length > 0);
  const preparationStale =
    preparation.data !== undefined && preparation.data.runVersion !== run.version;

  function draftFor(employee: PayrollPreparationEmployee): EmployeeDraft {
    const stored = currentDraft(run, employee, drafts[employee.userId]);
    const { maxPayrollDays, proposedTransportDays } = employee.payableDays ?? {};
    return {
      ...stored,
      payrollDays: stored.payrollDays ?? String(maxPayrollDays ?? ''),
      transportDays: stored.transportDays ?? String(proposedTransportDays ?? ''),
    };
  }
  function update(employee: PayrollPreparationEmployee, change: Partial<EmployeeDraft>) {
    setDrafts(previous => ({
      ...previous,
      [employee.userId]: { ...currentDraft(run, employee, previous[employee.userId]), ...change },
    }));
  }
  function submit() {
    const selected = eligible.filter(employee => draftFor(employee).selected);
    for (const employee of selected) {
      const above = daysAboveLimit(employee, draftFor(employee));
      if (above) {
        setValidationError(
          t(`runs.recalculate.${above.field}`, {
            employee: employee.userName ?? t('runs.recalculate.unknownEmployee'),
            max: above.max,
          })
        );
        return;
      }
    }
    const rows = selected.map(employee => buildSettlement(employee, draftFor(employee)));
    if (
      !policyAcknowledged ||
      !preparation.data?.ready ||
      attendanceBlocked ||
      preparationStale ||
      reason.trim().length < 10 ||
      selected.length === 0 ||
      rows.some(row => row === null)
    ) {
      setValidationError(t('runs.recalculate.validation'));
      return;
    }
    setValidationError(null);
    void onSubmit(
      rows as PayrollSettlementInput[],
      preparation.data.authorityToken,
      policyAcknowledged,
      reason.trim()
    );
  }

  return (
    <Modal
      isOpen
      title={t('runs.recalculate.title')}
      size="xl"
      onClose={onClose}
      closeOnBackdrop={!saving}
      closeOnEsc={!saving}
      showCloseButton={!saving}
      footer={
        <>
          <ModalButton disabled={saving} onClick={onClose}>
            {t('actions.cancel')}
          </ModalButton>
          <ModalButton
            disabled={
              saving ||
              loading ||
              !!failure ||
              !preparation.data?.ready ||
              attendanceBlocked ||
              preparationStale
            }
            onClick={submit}
          >
            {t(saving ? 'actions.saving' : 'runs.actions.recalculate')}
          </ModalButton>
        </>
      }
    >
      <div className="space-y-4">
        <div className="rounded-lg border border-warning-300 bg-warning-50 p-4 text-sm text-warning-900">
          <p className="font-semibold">{t('runs.recalculate.noticeTitle')}</p>
          <p className="mt-1">
            {t(
              run.kind === 'adjustment'
                ? 'runs.recalculate.adjustmentNotice'
                : 'runs.recalculate.notice'
            )}
          </p>
        </div>
        {loading && <p role="status">{t('actions.loading')}</p>}
        {failure && (
          <p role="alert" className="text-danger-700">
            {translateServerError(failure, t, t('runs.loadError'))}
          </p>
        )}
        {preparation.data && !preparation.data.ready && (
          <p role="alert" className="text-warning-700">
            {t('runs.recalculate.preparationBlocked')}
          </p>
        )}
        {preparationStale && (
          <p role="alert" className="text-warning-700">
            {t('runs.recalculate.preparationStale')}
          </p>
        )}
        {!loading && !failure && eligible.length === 0 && (
          <p role="alert">{t('runs.recalculate.noEligible')}</p>
        )}
        {eligible.map(employee => {
          const draft = draftFor(employee);
          const monthly = employee.payBasis === 'monthly';
          const configured = employee.configurationBlockers.length === 0;
          const attendanceHoursAreAuthoritative =
            !monthly && employee.derivedWorkedSeconds !== null;
          return (
            <article key={employee.userId} className="space-y-4 rounded-xl border border-line p-4">
              <label className="flex items-start gap-3">
                <input
                  type="checkbox"
                  checked={draft.selected}
                  disabled={saving || run.kind === 'regular' || !configured}
                  onChange={event => update(employee, { selected: event.target.checked })}
                />
                <span>
                  <span className="block font-semibold">
                    {employee.userName ?? t('runs.recalculate.unknownEmployee')}
                  </span>
                  <span className="block text-xs text-secondary-500">
                    {employee.siteName ?? t('runs.recalculate.unknownSite')}
                    {employee.payBasis && (
                      <> · {t(`runs.recalculate.basis.${employee.payBasis}`)}</>
                    )}
                  </span>
                  {(employee.userActive === false || employee.siteActive === false) && (
                    <span className="block text-xs text-warning-700">
                      {t('runs.recalculate.historicalInactive')}
                    </span>
                  )}
                </span>
              </label>
              {!configured && (
                <div role="alert" className="text-sm text-danger-700">
                  <p>{t('runs.recalculate.employeeConfigurationBlocked')}</p>
                  <ul className="mt-1 list-disc pl-5">
                    {employee.configurationBlockers.map(blocker => (
                      <li key={blocker}>
                        {t(`runs.recalculate.configurationBlockers.${blocker}`)}
                      </li>
                    ))}
                  </ul>
                </div>
              )}
              {employee.attendanceBlockers.length > 0 && (
                <div role="alert" className="text-sm text-danger-700">
                  <p>{t('runs.recalculate.attendanceBlocked')}</p>
                  <ul className="mt-1 list-disc pl-5">
                    {employee.attendanceBlockers.map(blocker => (
                      <li key={blocker}>{t(`runs.blockerLabels.${blocker}`)}</li>
                    ))}
                  </ul>
                </div>
              )}
              {employee.payBasis === 'hourly' && employee.derivedWorkedSeconds !== null && (
                <p className="text-sm text-secondary-600">
                  {t('runs.recalculate.derivedWorkedHours', {
                    hours: employee.derivedWorkedSeconds / 3600,
                  })}
                </p>
              )}
              {daysAlreadySettled(employee, draft) && (
                <p role="alert" className="text-sm text-warning-700">
                  {t('runs.recalculate.daysAlreadySettled')}
                </p>
              )}
              {draft.selected && configured && (
                <div className="grid gap-4 sm:grid-cols-2 lg:grid-cols-3">
                  <label className="block">
                    <span className="label">
                      {monthly
                        ? t('runs.recalculate.payrollDays', {
                            max: employee.payableDays?.maxPayrollDays ?? 30,
                          })
                        : t('runs.recalculate.workedHours')}
                    </span>
                    <input
                      className="input mt-1"
                      inputMode="decimal"
                      value={
                        monthly
                          ? draft.payrollDays
                          : attendanceHoursAreAuthoritative
                            ? String(employee.derivedWorkedSeconds! / 3600)
                            : draft.workedHours
                      }
                      disabled={saving || attendanceHoursAreAuthoritative}
                      onChange={event =>
                        update(
                          employee,
                          monthly
                            ? { payrollDays: event.target.value }
                            : { workedHours: event.target.value }
                        )
                      }
                    />
                  </label>
                  <label className="block">
                    <span className="label">{t('runs.recalculate.classification')}</span>
                    <select
                      className="input mt-1"
                      value={draft.employeeClassification}
                      disabled={saving}
                      onChange={event =>
                        update(employee, {
                          employeeClassification: event.target
                            .value as EmployeeDraft['employeeClassification'],
                        })
                      }
                    >
                      {(['review_required', 'private_cst', 'unsupported'] as const).map(value => (
                        <option key={value} value={value}>
                          {t(`runs.recalculate.classifications.${value}`)}
                        </option>
                      ))}
                    </select>
                  </label>
                  <ReviewSelect
                    label={t('runs.recalculate.contributionExemption')}
                    value={draft.contributionExemption}
                    disabled={saving}
                    onChange={value => update(employee, { contributionExemption: value })}
                    t={t}
                  />
                  <label className="block">
                    <span className="label">{t('runs.recalculate.contributionBase')}</span>
                    <input
                      className="input mt-1"
                      inputMode="decimal"
                      value={draft.contributionBaseAmount}
                      disabled={saving}
                      onChange={event =>
                        update(employee, {
                          contributionBaseAmount: event.target.value,
                        })
                      }
                    />
                  </label>
                  <ReviewSelect
                    label={t('runs.recalculate.transportAssistance')}
                    value={draft.transportAssistance}
                    disabled={saving}
                    onChange={value => update(employee, { transportAssistance: value })}
                    t={t}
                  />
                  {!monthly && draft.transportAssistance === 'applies' && (
                    <label className="block">
                      <span className="label">
                        {t('runs.recalculate.transportDays', {
                          max: employee.payableDays?.maxTransportDays ?? 30,
                        })}
                      </span>
                      <input
                        className="input mt-1"
                        inputMode="numeric"
                        value={draft.transportDays}
                        disabled={saving}
                        onChange={event => update(employee, { transportDays: event.target.value })}
                      />
                    </label>
                  )}
                  <label className="block">
                    <span className="label">{t('runs.recalculate.withholding')}</span>
                    <select
                      className="input mt-1"
                      value={draft.withholdingStatus}
                      disabled={saving}
                      onChange={event =>
                        update(employee, {
                          withholdingStatus: event.target
                            .value as EmployeeDraft['withholdingStatus'],
                        })
                      }
                    >
                      <option value="review_required">
                        {t('runs.recalculate.reviewRequired')}
                      </option>
                      <option value="complete">{t('runs.recalculate.reviewComplete')}</option>
                    </select>
                  </label>
                  {draft.withholdingStatus === 'complete' && (
                    <label className="block">
                      <span className="label">{t('runs.recalculate.withholdingAmount')}</span>
                      <input
                        className="input mt-1"
                        inputMode="decimal"
                        value={draft.withholdingAmount}
                        disabled={saving}
                        onChange={event =>
                          update(employee, {
                            withholdingAmount: event.target.value,
                          })
                        }
                      />
                    </label>
                  )}
                  {(
                    [
                      ['holidayCalendarReviewed', 'runs.recalculate.holidayReviewed'],
                      ['employeeRestDayReviewed', 'runs.recalculate.restDayReviewed'],
                      ['benefitsReviewed', 'runs.recalculate.benefitsReviewed'],
                    ] as const
                  ).map(([field, label]) => (
                    <label key={field} className="flex items-center gap-2 text-sm">
                      <input
                        type="checkbox"
                        checked={draft[field]}
                        disabled={saving}
                        onChange={event =>
                          update(employee, {
                            [field]: event.target.checked,
                          })
                        }
                      />
                      {t(label)}
                    </label>
                  ))}
                  <label className="block sm:col-span-2 lg:col-span-3">
                    <span className="label">{t('runs.recalculate.reviewReason')}</span>
                    <textarea
                      className="input mt-1 min-h-20"
                      maxLength={500}
                      value={draft.reviewReason}
                      disabled={saving}
                      onChange={event =>
                        update(employee, {
                          reviewReason: event.target.value,
                        })
                      }
                    />
                  </label>
                  <div className="space-y-3 sm:col-span-2 lg:col-span-3">
                    <div className="flex items-center justify-between gap-3">
                      <h4 className="font-medium">{t('runs.recalculate.manualConcepts')}</h4>
                      <Button
                        variant="outline"
                        size="compact"
                        disabled={saving || draft.concepts.length >= 100}
                        onClick={() =>
                          update(employee, {
                            concepts: [...draft.concepts, conceptDraft()],
                          })
                        }
                      >
                        {t('runs.recalculate.addConcept')}
                      </Button>
                    </div>
                    {draft.concepts.map(concept => (
                      <ConceptFields
                        key={concept.key}
                        concept={concept}
                        disabled={saving}
                        onChange={next =>
                          update(employee, {
                            concepts: draft.concepts.map(item =>
                              item.key === concept.key ? next : item
                            ),
                          })
                        }
                        onRemove={() =>
                          update(employee, {
                            concepts: draft.concepts.filter(item => item.key !== concept.key),
                          })
                        }
                      />
                    ))}
                  </div>
                </div>
              )}
            </article>
          );
        })}
        <label className="flex items-start gap-2 text-sm">
          <input
            type="checkbox"
            checked={policyAcknowledged}
            disabled={saving}
            onChange={event => setPolicyAcknowledged(event.target.checked)}
          />
          {t('runs.recalculate.policyAcknowledged')}
        </label>
        <label className="block">
          <span className="label">{t('fields.reason')}</span>
          <textarea
            className="input mt-1 min-h-24"
            maxLength={500}
            value={reason}
            disabled={saving}
            onChange={event => setReason(event.target.value)}
          />
        </label>
        {(validationError || error) && (
          <p role="alert" className="text-danger-700">
            {validationError ?? error}
          </p>
        )}
      </div>
    </Modal>
  );
}

function ReviewSelect({
  label,
  value,
  disabled,
  onChange,
  t,
}: {
  label: string;
  value: ReviewChoice;
  disabled: boolean;
  onChange: (value: ReviewChoice) => void;
  t: (key: string) => string;
}) {
  return (
    <label className="block">
      <span className="label">{label}</span>
      <select
        className="input mt-1"
        value={value}
        disabled={disabled}
        onChange={event => onChange(event.target.value as ReviewChoice)}
      >
        {(['review_required', 'applies', 'does_not_apply'] as const).map(option => (
          <option key={option} value={option}>
            {t(`runs.recalculate.reviewChoices.${option}`)}
          </option>
        ))}
      </select>
    </label>
  );
}

function ConceptFields({
  concept,
  disabled,
  onChange,
  onRemove,
}: {
  concept: ConceptDraft;
  disabled: boolean;
  onChange: (concept: ConceptDraft) => void;
  onRemove: () => void;
}) {
  const { t } = useTranslation('payroll');
  return (
    <div className="grid gap-3 rounded-lg border border-line p-3 sm:grid-cols-2 lg:grid-cols-5">
      <label className="block">
        <span className="label">{t('runs.recalculate.conceptCategory')}</span>
        <select
          className="input mt-1"
          value={concept.category}
          disabled={disabled}
          onChange={event =>
            onChange({ ...concept, category: event.target.value as ConceptDraft['category'] })
          }
        >
          {(['earning', 'deduction', 'employer_contribution'] as const).map(value => (
            <option key={value} value={value}>
              {t(`runs.recalculate.categories.${value}`)}
            </option>
          ))}
        </select>
      </label>
      {(['code', 'label', 'amount'] as const).map(field => (
        <label className="block" key={field}>
          <span className="label">
            {t(`runs.recalculate.concept${field[0]!.toUpperCase()}${field.slice(1)}`)}
          </span>
          <input
            className="input mt-1"
            value={concept[field]}
            disabled={disabled}
            onChange={event => onChange({ ...concept, [field]: event.target.value })}
          />
        </label>
      ))}
      <Button variant="danger" size="compact" disabled={disabled} onClick={onRemove}>
        {t('runs.recalculate.removeConcept')}
      </Button>
      <label className="block sm:col-span-2 lg:col-span-5">
        <span className="label">{t('runs.recalculate.conceptReason')}</span>
        <textarea
          className="input mt-1 min-h-16"
          maxLength={500}
          value={concept.reason}
          disabled={disabled}
          onChange={event => onChange({ ...concept, reason: event.target.value })}
        />
      </label>
    </div>
  );
}
