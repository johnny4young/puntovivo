/**
 * Visual & responsive layout contracts that axe-core does not catch:
 * - Narrow-tall till viewport (`1024x900`) compiles and activates the `till:` shell.
 * - KPI tile labels never clip horizontally at desktop `1440x900`.
 * - `.pv-check .ic` icons remain flex-centered (no Tailwind `.block` display override).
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

  test('renders KPI tile labels without horizontal clipping and keeps checklist icons flex-centered at 1440x900', async ({
    page,
  }) => {
    const tracker = attachClientIssueTracker(page);
    await page.setViewportSize({ width: 1440, height: 900 });
    await loginAs(page, 'admin');
    await ensureLanguage(page, 'es');

    for (const route of [
      '/company?tab=data',
      '/profitability',
      '/negative-balances',
      '/inventory',
    ]) {
      await page.goto(route);
      await page.waitForSelector('.pv-kpi', { timeout: 15_000 });
      const clippedLabels = await page.evaluate(() => {
        const clipped: string[] = [];
        for (const el of document.querySelectorAll('.pv-kpi .lbl')) {
          const rect = el.getBoundingClientRect();
          if (rect.width === 0 || rect.height === 0) continue;
          if (el.scrollWidth > el.clientWidth + 1) {
            clipped.push(
              `${(el.textContent || '').trim()} (scroll=${el.scrollWidth} > client=${el.clientWidth})`
            );
          }
        }
        return clipped;
      });
      expect(clippedLabels, `KPI labels clipped on ${route}`).toEqual([]);
    }

    await page.goto('/operations?tab=support');
    await page.waitForSelector('.pv-check .ic', { timeout: 15_000 });
    const misalignedIcons = await page.evaluate(() => {
      const bad: string[] = [];
      for (const el of document.querySelectorAll('.pv-check .ic')) {
        const display = getComputedStyle(el).display;
        if (display !== 'inline-flex' && display !== 'flex') {
          bad.push(`${el.className} display=${display}`);
        }
      }
      return bad;
    });
    expect(misalignedIcons, '.pv-check .ic must stay flex-centered').toEqual([]);
    await expectNoClientIssues(tracker);
  });
});
