import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen, waitFor, within } from '@/test/utils';

const mocks = vi.hoisted(() => ({
  input: null as unknown,
  historyInput: null as unknown,
  exportInput: null as unknown,
  refetch: vi.fn(),
  exportRefetch: vi.fn(),
  invalidate: vi.fn(),
  usersInvalidate: vi.fn(),
  payrollPrepInvalidate: vi.fn(),
  correctionMutate: vi.fn(),
  closeShiftMutate: vi.fn(),
  closeShiftOptions: null as {
    onSuccess?: (result: { requiresCorrection: boolean }) => void;
    onError?: (error: unknown) => void;
  } | null,
  closeShiftMutation: { isPending: false, error: null as unknown },
  currentUser: { id: 'manager-1', role: 'manager' as const, email: 'manager@example.com' },
  buildCsv: vi.fn(() => '\uFEFFcsv-data'),
  buildWorkbook: vi.fn(async () => new Uint8Array([1, 2, 3])),
  downloadFile: vi.fn(),
  toastSuccess: vi.fn(),
  toastWarning: vi.fn(),
  toastError: vi.fn(),
  correctionMutation: { isPending: false },
  historyQuery: {
    data: [] as Array<{
      id: string;
      version: number;
      clockedInAt: string;
      clockedOutAt: string;
      breaks: Array<{ id: string; startedAt: string; endedAt: string }>;
      reason: string;
      createdByUserId: string;
      createdByName: string;
      createdAt: string;
    }>,
    isPending: false,
    error: null as Error | null,
  },
  query: {
    data: undefined as
      | undefined
      | {
          timeZone: string;
          generatedAt: string;
          overtimePolicy: {
            supported: boolean;
            countryCode: string;
            calculationFromDate: string;
            calculationToDate: string;
            profiles: Array<{
              id: string;
              effectiveFrom: string | null;
              weeklyRegularSeconds: number;
              dailyRegularSeconds: number | null;
            }>;
            limitations: string[];
            sourceUrls: string[];
          };
          page: number;
          perPage: number;
          total: number;
          rows: Array<{
            id: string;
            userId: string;
            userName: string;
            userRole: 'cashier';
            siteId: string;
            siteName: string;
            clockedInAt: string;
            clockedOutAt: string | null;
            status: 'active' | 'closed';
            elapsedSeconds: number;
            breakSeconds: number;
            workedSeconds: number;
            overtime: null | {
              regularSeconds: number;
              overtimeSeconds: number;
              premiums: Array<{
                code:
                  | 'co_day_overtime'
                  | 'co_night_overtime'
                  | 'mx_double_overtime'
                  | 'mx_triple_overtime'
                  | 'cl_overtime'
                  | 'pe_first_two_overtime'
                  | 'pe_additional_overtime'
                  | 'ar_ordinary_overtime'
                  | 'ar_rest_day_overtime';
                multiplier: number;
                seconds: number;
              }>;
              policyIds: string[];
            };
            breaks: Array<{
              id: string;
              employeeShiftId: string;
              startedAt: string;
              endedAt: string | null;
            }>;
            original: {
              clockedInAt: string;
              clockedOutAt: string | null;
              breaks: Array<{
                id: string;
                employeeShiftId: string;
                startedAt: string;
                endedAt: string | null;
              }>;
            };
            correction: null | {
              id: string;
              version: number;
              reason: string;
              createdByUserId: string;
              createdByName: string;
              createdAt: string;
            };
            hasOpenCashSession: boolean;
            earliestLegalCloseAt: string | null;
          }>;
        },
    isPending: false,
    isFetching: false,
    error: null as Error | null,
  },
}));

vi.mock('@/features/auth/AuthProvider', () => ({
  useAuth: () => ({ user: mocks.currentUser }),
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      employeeShifts: { attendance: { list: { invalidate: mocks.invalidate } } },
      users: { list: { invalidate: mocks.usersInvalidate } },
      workforce: {
        payroll: { runs: { preparation: { invalidate: mocks.payrollPrepInvalidate } } },
      },
    }),
    employeeShifts: {
      attendance: {
        list: {
          useQuery: (input: unknown) => {
            mocks.input = input;
            return { ...mocks.query, refetch: mocks.refetch };
          },
        },
        export: {
          useQuery: (input: unknown) => {
            mocks.exportInput = input;
            return { refetch: mocks.exportRefetch };
          },
        },
        corrections: {
          list: {
            useQuery: (input: unknown) => {
              mocks.historyInput = input;
              return mocks.historyQuery;
            },
          },
        },
      },
    },
  },
}));

vi.mock('@/services/export/exportService', () => ({
  buildSemanticFilename: (spec: { name: string; date: string }, extension: string) =>
    `${spec.name}-${spec.date}.${extension}`,
  downloadFile: mocks.downloadFile,
  mimeTypeForExtension: (extension: string) =>
    extension === 'csv'
      ? 'text/csv;charset=utf-8'
      : 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',
}));

vi.mock('./attendanceExport', () => ({
  buildAttendancePayrollCsv: mocks.buildCsv,
  buildAttendanceAccountingWorkbook: mocks.buildWorkbook,
}));

vi.mock('@/lib/useCriticalMutation', () => ({
  useCriticalMutation: (
    path: string,
    options?: {
      onSuccess?: (result: { requiresCorrection: boolean }) => void;
      onError?: (error: unknown) => void;
    }
  ) => {
    if (path === 'employeeShifts.closeForEmployee') {
      mocks.closeShiftOptions = options ?? null;
      return {
        mutate: mocks.closeShiftMutate,
        isPending: mocks.closeShiftMutation.isPending,
        error: mocks.closeShiftMutation.error,
        reset: vi.fn(),
      };
    }
    return {
      mutate: mocks.correctionMutate,
      isPending: mocks.correctionMutation.isPending,
      error: null,
      reset: vi.fn(),
    };
  },
}));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({
    success: mocks.toastSuccess,
    warning: mocks.toastWarning,
    error: mocks.toastError,
  }),
}));

import { TeamAttendancePanel } from './TeamAttendancePanel';

function attendanceResult(): NonNullable<typeof mocks.query.data> {
  return {
    timeZone: 'America/Bogota',
    generatedAt: '2026-07-14T22:00:00.000Z',
    overtimePolicy: {
      supported: true,
      countryCode: 'CO',
      calculationFromDate: '2026-07-13',
      calculationToDate: '2026-07-20',
      profiles: [
        {
          id: 'CO-2025-44H-NIGHT-19',
          effectiveFrom: '2025-12-25',
          weeklyRegularSeconds: 44 * 60 * 60,
          dailyRegularSeconds: 9 * 60 * 60,
        },
      ],
      limitations: ['contracted_schedule', 'holiday_calendar'],
      sourceUrls: ['https://example.test/official'],
    },
    page: 1,
    perPage: 10,
    total: 11,
    rows: [
      {
        id: 'shift-1',
        userId: 'cashier-1',
        userName: 'Ana Torres',
        userRole: 'cashier' as const,
        siteId: 'site-1',
        siteName: 'Sede Centro',
        clockedInAt: '2026-07-14T13:00:00.000Z',
        clockedOutAt: '2026-07-14T22:00:00.000Z',
        status: 'closed' as const,
        elapsedSeconds: 32_400,
        breakSeconds: 1_800,
        workedSeconds: 30_600,
        overtime: {
          regularSeconds: 27_000,
          overtimeSeconds: 3_600,
          premiums: [
            {
              code: 'co_day_overtime' as const,
              multiplier: 1.25,
              seconds: 3_600,
            },
          ],
          policyIds: ['CO-2025-44H-NIGHT-19'],
        },
        breaks: [
          {
            id: 'break-1',
            employeeShiftId: 'shift-1',
            startedAt: '2026-07-14T17:00:00.000Z',
            endedAt: '2026-07-14T17:30:00.000Z',
          },
        ],
        original: {
          clockedInAt: '2026-07-14T13:00:00.000Z',
          clockedOutAt: '2026-07-14T22:00:00.000Z',
          breaks: [
            {
              id: 'break-1',
              employeeShiftId: 'shift-1',
              startedAt: '2026-07-14T17:00:00.000Z',
              endedAt: '2026-07-14T17:30:00.000Z',
            },
          ],
        },
        correction: null,
        hasOpenCashSession: false,
        earliestLegalCloseAt: null,
      },
    ],
  };
}

beforeEach(() => {
  mocks.refetch.mockReset();
  mocks.exportRefetch.mockReset();
  mocks.invalidate.mockReset();
  mocks.usersInvalidate.mockReset();
  mocks.payrollPrepInvalidate.mockReset();
  mocks.correctionMutate.mockReset();
  mocks.closeShiftMutate.mockReset();
  mocks.closeShiftOptions = null;
  mocks.closeShiftMutation = { isPending: false, error: null };
  mocks.currentUser = { id: 'manager-1', role: 'manager', email: 'manager@example.com' };
  mocks.toastSuccess.mockReset();
  mocks.toastWarning.mockReset();
  mocks.toastError.mockReset();
  mocks.buildCsv.mockClear();
  mocks.buildWorkbook.mockClear();
  mocks.downloadFile.mockReset();
  mocks.toastSuccess.mockReset();
  mocks.input = null;
  mocks.exportInput = null;
  mocks.historyInput = null;
  mocks.query.data = attendanceResult();
  mocks.query.isPending = false;
  mocks.query.isFetching = false;
  mocks.query.error = null;
  mocks.exportRefetch.mockImplementation(async () => ({ data: attendanceResult() }));
  mocks.historyQuery.data = [];
  mocks.historyQuery.isPending = false;
  mocks.historyQuery.error = null;
});

describe('TeamAttendancePanel', () => {
  it('shows worked time and explicit break evidence in the tenant timezone', async () => {
    const user = userEvent.setup();
    render(
      <TeamAttendancePanel fromDate="2026-07-13" toDate="2026-07-20" siteId="site-1" enabled />
    );

    expect(mocks.input).toEqual({
      fromDate: '2026-07-13',
      toDate: '2026-07-20',
      siteId: 'site-1',
      page: 1,
      perPage: 10,
    });
    const card = screen.getByTestId('attendance-shift-shift-1');
    expect(card).toHaveTextContent('Ana Torres');
    expect(card).toHaveTextContent('Sede Centro');
    expect(card).toHaveTextContent('8h 30m');
    expect(card).toHaveTextContent('30m');
    expect(card).toHaveTextContent('7h 30m');
    expect(card).toHaveTextContent('Day overtime · 1h · 1.25×');
    expect(screen.getByTestId('overtime-policy')).toHaveTextContent(
      '44 regular hours per week · effective Dec 25, 2025 · CO-2025-44H-NIGHT-19'
    );
    await user.click(within(card).getByText('Break detail (1)'));
    expect(card).toHaveTextContent(/12:00 PM.*12:30 PM/);
  });

  it('paginates the weekly attendance query', async () => {
    const user = userEvent.setup();
    render(<TeamAttendancePanel fromDate="2026-07-13" toDate="2026-07-20" siteId="" enabled />);

    await user.click(screen.getByRole('button', { name: 'Next attendance page' }));

    expect(mocks.input).toEqual({
      fromDate: '2026-07-13',
      toDate: '2026-07-20',
      page: 2,
      perPage: 10,
    });
  });

  it('anchors an active break duration to the server report snapshot', () => {
    const active: NonNullable<typeof mocks.query.data> = attendanceResult();
    active.generatedAt = '2026-07-14T17:30:00.000Z';
    active.rows[0] = {
      ...active.rows[0]!,
      clockedOutAt: null,
      status: 'active',
      elapsedSeconds: 16_200,
      breakSeconds: 1_800,
      workedSeconds: 14_400,
      breaks: [{ ...active.rows[0]!.breaks[0]!, endedAt: null }],
    };
    mocks.query.data = active;
    render(<TeamAttendancePanel fromDate="2026-07-13" toDate="2026-07-20" siteId="" enabled />);

    const card = screen.getByTestId('attendance-shift-shift-1');
    fireEvent.click(within(card).getByText('Break detail (1)'));

    expect(within(card).getByRole('listitem')).toHaveTextContent('30m');
  });

  it('renders an explicit empty state', () => {
    mocks.query.data = { ...attendanceResult(), total: 0, rows: [] };
    render(<TeamAttendancePanel fromDate="2026-07-13" toDate="2026-07-20" siteId="" enabled />);

    expect(screen.getByText('No attendance in this week')).toBeInTheDocument();
  });

  it('keeps worked evidence visible when the tenant country is unsupported', () => {
    const unsupported = attendanceResult();
    unsupported.overtimePolicy = {
      supported: false,
      countryCode: 'US',
      calculationFromDate: '2026-07-12',
      calculationToDate: '2026-07-19',
      profiles: [],
      limitations: [],
      sourceUrls: [],
    };
    unsupported.rows[0]!.overtime = null;
    mocks.query.data = unsupported;

    render(<TeamAttendancePanel fromDate="2026-07-13" toDate="2026-07-20" siteId="" enabled />);

    expect(screen.getByTestId('overtime-policy')).toHaveTextContent(
      'Overtime is not classified for US'
    );
    expect(screen.getByTestId('attendance-shift-shift-1')).toHaveTextContent('Not classified');
  });

  it('shows every policy profile when the labor week crosses an effective date', () => {
    const transition = attendanceResult();
    transition.overtimePolicy.profiles.unshift({
      id: 'CO-2025-44H',
      effectiveFrom: '2025-07-15',
      weeklyRegularSeconds: 44 * 60 * 60,
      dailyRegularSeconds: 9 * 60 * 60,
    });
    mocks.query.data = transition;

    render(<TeamAttendancePanel fromDate="2026-07-13" toDate="2026-07-20" siteId="" enabled />);

    const policy = screen.getByTestId('overtime-policy');
    expect(policy).toHaveTextContent('CO-2025-44H');
    expect(policy).toHaveTextContent('CO-2025-44H-NIGHT-19');
  });

  it('authors a complete correction snapshot from the effective attendance card', async () => {
    const user = userEvent.setup();
    render(<TeamAttendancePanel fromDate="2026-07-13" toDate="2026-07-20" siteId="" enabled />);

    await user.click(screen.getByRole('button', { name: 'Correct attendance' }));
    const dialog = screen.getByRole('dialog');
    expect(dialog).toHaveTextContent('Original clock and break evidence is never overwritten.');
    expect(within(dialog).getByLabelText('Start time')).toHaveValue('08:00');
    expect(within(dialog).getByLabelText('Break start time')).toHaveValue('12:00');

    await user.type(
      within(dialog).getByLabelText('Correction reason'),
      'Verified against the signed register log.'
    );
    await user.click(within(dialog).getByRole('button', { name: 'Save correction' }));

    expect(mocks.correctionMutate).toHaveBeenCalledWith({
      employeeShiftId: 'shift-1',
      expectedVersion: 0,
      startDate: '2026-07-14',
      startTime: '08:00',
      endDate: '2026-07-14',
      endTime: '17:00',
      breaks: [
        {
          id: 'break-1',
          startDate: '2026-07-14',
          startTime: '12:00',
          endDate: '2026-07-14',
          endTime: '12:30',
        },
      ],
      reason: 'Verified against the signed register log.',
    });
  });

  it('shows corrected provenance and loads the append-only history', async () => {
    const user = userEvent.setup();
    const corrected = attendanceResult();
    corrected.rows[0]!.correction = {
      id: 'correction-1',
      version: 2,
      reason: 'Second review aligned the signed attendance note.',
      createdByUserId: 'manager-1',
      createdByName: 'María López',
      createdAt: '2026-07-15T14:00:00.000Z',
    };
    corrected.rows[0]!.clockedInAt = '2026-07-14T13:15:00.000Z';
    mocks.query.data = corrected;
    mocks.historyQuery.data = [
      {
        id: 'correction-2',
        version: 2,
        clockedInAt: '2026-07-14T13:15:00.000Z',
        clockedOutAt: '2026-07-14T22:00:00.000Z',
        breaks: [],
        reason: 'Second review aligned the signed attendance note.',
        createdByUserId: 'manager-1',
        createdByName: 'María López',
        createdAt: '2026-07-15T14:00:00.000Z',
      },
    ];

    render(<TeamAttendancePanel fromDate="2026-07-13" toDate="2026-07-20" siteId="" enabled />);

    const card = screen.getByTestId('attendance-shift-shift-1');
    expect(card).toHaveTextContent('Corrected · v2');
    expect(card).toHaveTextContent('Second review aligned the signed attendance note.');
    await user.click(within(card).getByRole('button', { name: 'View correction history' }));

    expect(mocks.historyInput).toEqual({ employeeShiftId: 'shift-1' });
    expect(card).toHaveTextContent('Version 2 · María López');
  });

  it('downloads complete-range payroll CSV and accounting XLSX handoffs', async () => {
    const user = userEvent.setup();
    render(
      <TeamAttendancePanel fromDate="2026-07-13" toDate="2026-07-20" siteId="site-1" enabled />
    );

    expect(screen.getByTestId('attendance-export-notice')).toHaveTextContent(
      'not only the visible page'
    );
    expect(mocks.exportInput).toEqual({
      fromDate: '2026-07-13',
      toDate: '2026-07-20',
      siteId: 'site-1',
    });

    await user.click(screen.getByRole('button', { name: 'Payroll CSV' }));
    await waitFor(() => expect(mocks.buildCsv).toHaveBeenCalledTimes(1));
    expect(mocks.downloadFile).toHaveBeenLastCalledWith(
      expect.any(Blob),
      'payroll-attendance-2026-07-13-2026-07-20.csv'
    );

    await user.click(screen.getByRole('button', { name: 'Accounting XLSX' }));
    await waitFor(() => expect(mocks.buildWorkbook).toHaveBeenCalledTimes(1));
    expect(mocks.downloadFile).toHaveBeenLastCalledWith(
      expect.any(Blob),
      'accounting-attendance-handoff-2026-07-13-2026-07-20.xlsx'
    );
    expect(mocks.exportRefetch).toHaveBeenCalledTimes(2);
  });

  it('permite cerrar administrativamente un turno activo de otro empleado y oculta el boton en el turno propio', async () => {
    const user = userEvent.setup();
    const data = attendanceResult();
    data.rows = [
      {
        ...data.rows[0]!,
        id: 'shift-active-other',
        userId: 'cashier-1',
        userName: 'Ana Torres',
        clockedInAt: '2026-07-10T13:00:00.000Z',
        clockedOutAt: null,
        status: 'active',
        breaks: [
          {
            id: 'break-late',
            employeeShiftId: 'shift-active-other',
            startedAt: '2026-07-11T18:30:00.000Z',
            endedAt: '2026-07-11T19:00:00.000Z',
          },
        ],
        hasOpenCashSession: false,
        earliestLegalCloseAt: '2026-07-11T19:00:00.000Z',
      },
      {
        ...data.rows[0]!,
        id: 'shift-active-self',
        userId: 'manager-1',
        userName: 'María López',
        clockedOutAt: null,
        status: 'active',
        hasOpenCashSession: false,
        earliestLegalCloseAt: '2026-07-14T13:00:00.001Z',
      },
    ];
    mocks.query.data = data;

    render(<TeamAttendancePanel fromDate="2026-07-10" toDate="2026-07-15" siteId="" enabled />);

    const selfCard = screen.getByTestId('attendance-shift-shift-active-self');
    expect(within(selfCard).queryByRole('button', { name: 'Close shift' })).not.toBeInTheDocument();

    const otherCard = screen.getByTestId('attendance-shift-shift-active-other');
    await user.click(within(otherCard).getByRole('button', { name: 'Close shift' }));

    const dialog = await screen.findByRole('dialog');
    // Prellenado con earliestLegalCloseAt (+30 h -> 2026-07-11 14:00 America/Bogota)
    expect(within(dialog).getByLabelText('End date')).toHaveValue('2026-07-11');
    expect(within(dialog).getByLabelText('End time')).toHaveValue('14:00');
    await user.type(
      within(dialog).getByLabelText('Reason for closing'),
      'Employee forgot to clock out after completing shift.'
    );
    await user.click(within(dialog).getByRole('button', { name: 'Close shift' }));

    expect(mocks.closeShiftMutate).toHaveBeenCalledWith({
      employeeShiftId: 'shift-active-other',
      endDate: '2026-07-11',
      endTime: '14:00',
      reason: 'Employee forgot to clock out after completing shift.',
    });

    await act(async () => {
      await mocks.closeShiftOptions?.onSuccess?.({ requiresCorrection: true });
    });
    expect(mocks.toastWarning).toHaveBeenCalled();
    expect(mocks.invalidate).toHaveBeenCalled();
    expect(mocks.usersInvalidate).toHaveBeenCalled();
    expect(mocks.payrollPrepInvalidate).toHaveBeenCalled();
  });

  it('bloquea el envio en el modal si el empleado tiene caja abierta', async () => {
    const user = userEvent.setup();
    const data = attendanceResult();
    data.rows = [
      {
        ...data.rows[0]!,
        id: 'shift-cash-open',
        userId: 'cashier-2',
        userName: 'Luis Pérez',
        clockedOutAt: null,
        status: 'active',
        hasOpenCashSession: true,
        earliestLegalCloseAt: '2026-07-14T13:00:00.001Z',
      },
    ];
    mocks.query.data = data;

    render(<TeamAttendancePanel fromDate="2026-07-13" toDate="2026-07-20" siteId="" enabled />);
    const card = screen.getByTestId('attendance-shift-shift-cash-open');
    await user.click(within(card).getByRole('button', { name: 'Close shift' }));

    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByRole('alert')).toHaveTextContent(/open register/i);
    expect(within(dialog).getByRole('button', { name: 'Close shift' })).toBeDisabled();
  });
});
