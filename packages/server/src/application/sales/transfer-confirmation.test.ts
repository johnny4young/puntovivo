import { describe, expect, it } from 'vitest';

import {
  canTransition,
  isTransferAwaitingConfirmation,
  isTransferConfirmed,
  isTransferSuperseded,
  resolveInitialTransferState,
  transferConfirmationColumns,
} from './transfer-confirmation.js';

describe('transfer confirmation lifecycle', () => {
  it('treats a NULL (historical) transfer as received and superseded-never', () => {
    expect(isTransferConfirmed(null)).toBe(true);
    expect(isTransferConfirmed(undefined)).toBe(true);
    expect(isTransferSuperseded(null)).toBe(false);
    expect(isTransferAwaitingConfirmation(null)).toBe(false);
  });

  it('keeps reported, pending and unreconciled transfers out of received', () => {
    for (const status of ['pending', 'customer_reported', 'needs_reconciliation'] as const) {
      expect(isTransferConfirmed(status)).toBe(false);
      expect(isTransferSuperseded(status)).toBe(false);
      expect(isTransferAwaitingConfirmation(status)).toBe(true);
    }
  });

  it('counts only the effective confirmations as received', () => {
    expect(isTransferConfirmed('manual_confirmed')).toBe(true);
    expect(isTransferConfirmed('provider_confirmed')).toBe(true);
  });

  it('treats rejected and cancelled as superseded', () => {
    for (const status of ['rejected', 'cancelled'] as const) {
      expect(isTransferSuperseded(status)).toBe(true);
      expect(isTransferConfirmed(status)).toBe(false);
      expect(isTransferAwaitingConfirmation(status)).toBe(false);
    }
  });

  it('forbids the transitions the owner called out', () => {
    // Reported money cannot be cancelled as if it never left the customer.
    expect(canTransition('customer_reported', 'cancelled')).toMatchObject({ allowed: false });
    // A confirmation never becomes a rejection through a normal mutation.
    expect(canTransition('manual_confirmed', 'rejected')).toMatchObject({
      allowed: false,
      reason: 'terminal',
    });
    expect(canTransition('provider_confirmed', 'rejected')).toMatchObject({ allowed: false });
    // Late authentic verdicts reopen into reconciliation, never straight to
    // confirmed.
    expect(canTransition('rejected', 'manual_confirmed')).toMatchObject({ allowed: false });
    expect(canTransition('rejected', 'provider_confirmed')).toMatchObject({ allowed: false });
    expect(canTransition('rejected', 'needs_reconciliation')).toMatchObject({ allowed: true });
    expect(canTransition('cancelled', 'needs_reconciliation')).toMatchObject({ allowed: true });
    // Historical rows have no outgoing transition.
    expect(canTransition(null, 'manual_confirmed')).toMatchObject({ allowed: false });
  });

  it('allows the documented happy paths', () => {
    expect(canTransition('pending', 'customer_reported').allowed).toBe(true);
    expect(canTransition('pending', 'manual_confirmed').allowed).toBe(true);
    expect(canTransition('pending', 'provider_confirmed').allowed).toBe(true);
    expect(canTransition('needs_reconciliation', 'provider_confirmed').allowed).toBe(true);
    expect(canTransition('customer_reported', 'provider_confirmed').allowed).toBe(true);
  });

  it('never writes a new transfer without a state', () => {
    const withReference = resolveInitialTransferState({
      method: 'transfer',
      reference: 'NQU-8899',
    });
    // Preserves today's behaviour: the cashier already verified and typed it.
    expect(withReference).toMatchObject({
      confirmationStatus: 'manual_confirmed',
      confirmationSource: 'operator',
      isConfirmedAtCreation: true,
    });

    const withoutReference = resolveInitialTransferState({ method: 'transfer', reference: '  ' });
    expect(withoutReference).toMatchObject({
      confirmationStatus: 'pending',
      confirmationSource: null,
      isConfirmedAtCreation: false,
    });

    // The lifecycle is transfer-only.
    for (const method of ['cash', 'card', 'credit', 'loyalty', 'store_credit', 'other']) {
      expect(resolveInitialTransferState({ method, reference: 'X' }).confirmationStatus).toBeNull();
    }
  });

  it('stamps actor and time only for an effective confirmation', () => {
    const confirmed = transferConfirmationColumns({
      method: 'transfer',
      reference: 'NQU-1',
      actorId: 'user-1',
      now: '2026-11-22T10:00:00.000Z',
    });
    expect(confirmed).toEqual({
      confirmationStatus: 'manual_confirmed',
      confirmationSource: 'operator',
      confirmedBy: 'user-1',
      confirmedAt: '2026-11-22T10:00:00.000Z',
    });

    const pending = transferConfirmationColumns({
      method: 'transfer',
      reference: null,
      actorId: 'user-1',
      now: '2026-11-22T10:00:00.000Z',
    });
    expect(pending.confirmedBy).toBeNull();
    expect(pending.confirmedAt).toBeNull();

    const byProvider = transferConfirmationColumns({
      method: 'transfer',
      reference: 'nequi_123',
      providerConfirmed: true,
      actorId: 'user-1',
      now: '2026-11-22T10:00:00.000Z',
    });
    expect(byProvider).toEqual({
      confirmationStatus: 'provider_confirmed',
      confirmationSource: 'provider_api',
      confirmedBy: null,
      confirmedAt: '2026-11-22T10:00:00.000Z',
    });

    const cash = transferConfirmationColumns({
      method: 'cash',
      reference: null,
      actorId: 'user-1',
      now: '2026-11-22T10:00:00.000Z',
    });
    expect(cash.confirmationStatus).toBeNull();
    expect(cash.confirmedBy).toBeNull();
  });
});
