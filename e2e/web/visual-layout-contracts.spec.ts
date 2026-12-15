/**
 * Layout contract axe-core does not catch: the narrow-tall till viewport
 * (`1024x900`) compiles and activates the `till:` shell.
 */
import { expect, test } from '@playwright/test';
import {
  attachClientIssueTracker,
  ensureLanguage,
  expectNoClientIssues,
  loginAs,
} from './support/app';

test.describe('visual layout contracts', () => {
  test('activates the compact till shell at 1024x900 with shortcut strip visible and zero overflow', async ({
    page,
  }) => {
    const tracker = attachClientIssueTracker(page);
    await page.setViewportSize({ width: 1024, height: 900 });
    await loginAs(page, 'admin');
    await ensureLanguage(page, 'es');
    await page.goto('/sales');

    await expect(page.locator('#sales-product-search-input')).toBeVisible({ timeout: 15_000 });

    const metrics = await page.evaluate(() => {
      const overflowX = document.documentElement.scrollWidth - document.documentElement.clientWidth;
      const strip = document.querySelector('.sales-shortcut-strip');
      const stripRect = strip?.getBoundingClientRect();
      const shell = document.querySelector('.sales-pos-shell');
      const shellRect = shell?.getBoundingClientRect();
      const tillHiddenEls = [...document.querySelectorAll('.till\\:hidden')];
      const hiddenActive =
        tillHiddenEls.length === 0 ||
        tillHiddenEls.some(el => getComputedStyle(el).display === 'none');
      return {
        overflowX,
        stripVisibleInViewport: Boolean(
          stripRect && stripRect.height > 0 && stripRect.bottom <= window.innerHeight + 2
        ),
        shellPresent: Boolean(shellRect && shellRect.height > 0),
        hiddenActive,
      };
    });

    expect(metrics.overflowX).toBeLessThanOrEqual(1);
    expect(metrics.shellPresent).toBe(true);
    expect(metrics.hiddenActive).toBe(true);
    expect(metrics.stripVisibleInViewport).toBe(true);
    await expectNoClientIssues(tracker);
  });
});
