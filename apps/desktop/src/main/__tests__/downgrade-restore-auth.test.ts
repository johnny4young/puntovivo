import { strict as assert } from 'node:assert';
import { describe, it } from 'node:test';
import { authorizeDowngradeRestore } from '../downgrade-restore-auth.ts';

describe('authorizeDowngradeRestore', () => {
  it('refuses without prompting when the OS offers no sign-in', async () => {
    let prompted = false;
    const result = await authorizeDowngradeRestore(
      {
        isSupported: async () => false,
        verify: async () => {
          prompted = true;
          return { verified: true };
        },
      },
      'restore'
    );
    assert.equal(result, 'unavailable');
    assert.equal(prompted, false);
  });

  it('follows the OS verdict when sign-in is available', async () => {
    const provider = (verified: boolean) => ({
      isSupported: async () => true,
      verify: async () =>
        verified
          ? ({ verified: true } as const)
          : ({ verified: false, errorCode: 'AUTH_OS_AUTH_CANCELLED' } as const),
    });
    assert.equal(await authorizeDowngradeRestore(provider(true), 'restore'), 'verified');
    assert.equal(await authorizeDowngradeRestore(provider(false), 'restore'), 'denied');
  });
});
