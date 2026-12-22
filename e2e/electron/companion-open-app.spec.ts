/**
 * The companion's "open app" link is a plain anchor to `/`, so it reloads the
 * window on the packaged origin's root instead of `/index.html`. The desktop
 * bridge must keep trusting the renderer there, or only a full quit recovers it.
 */
import { COMPANION_E2E_MANAGER_EMAIL } from '../shared/baseline.js';
import { attachClientIssueTracker, expectNoClientIssues } from '../web/support/app.js';
import { electronTest as test, expect } from './fixtures.js';
import { requestRoute, signIn } from './support/journey.js';

test('the desktop bridge survives the companion link back to the app', async ({ page }) => {
  const tracker = attachClientIssueTracker(page);
  await signIn(page, COMPANION_E2E_MANAGER_EMAIL);
  await requestRoute(page, '/c/?view=more');

  await Promise.all([
    page.waitForEvent('load'),
    page.getByTestId('companion-open-app').click({ timeout: 30_000 }),
  ]);
  await expect(page.locator('header')).toBeVisible({ timeout: 30_000 });

  const bridge = await page.evaluate(async () => ({
    pathname: window.location.pathname,
    runtime: window.electron!.runtime!.getConfigSync(),
    scale: await window.electron!.getScaleStatus!(),
  }));
  expect(bridge.pathname).not.toBe('/index.html');
  expect(bridge.runtime).toMatchObject({ authorityMode: 'device_local' });
  expect(bridge.scale).toEqual({ configured: false });
  await expectNoClientIssues(tracker);
});
