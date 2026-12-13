import { describe, expect, it } from 'vitest';
import { visibleActionsForRole } from './commandPaletteActions';

const ids = (modules: Parameters<typeof visibleActionsForRole>[1]) =>
  visibleActionsForRole('cashier', modules).map(action => action.id);

describe('visibleActionsForRole', () => {
  it('offers the mobile waiter only with every module the sidebar requires', () => {
    expect(ids({ 'mobile-waiter': true, 'dine-in': true })).toContain('navigate.mobileWaiter');
    expect(ids({ 'mobile-waiter': true })).not.toContain('navigate.mobileWaiter');
    expect(ids({ 'dine-in': true })).not.toContain('navigate.mobileWaiter');
  });

  it('holds module-gated actions back until the module list has loaded', () => {
    const pending = visibleActionsForRole(
      'cashier',
      { 'mobile-waiter': true, 'dine-in': true, kds: true },
      false
    ).map(action => action.id);

    expect(pending).not.toContain('navigate.mobileWaiter');
    expect(pending).not.toContain('navigate.kds');
    expect(pending).toContain('command.logout');
  });

  it('shows nothing without a role', () => {
    expect(visibleActionsForRole(undefined)).toEqual([]);
  });
});
