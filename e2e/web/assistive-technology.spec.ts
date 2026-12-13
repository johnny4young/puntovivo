import path from 'node:path';
import { mkdir, writeFile } from 'node:fs/promises';
import { expect, test, type Locator, type Page, type TestInfo } from '@playwright/test';
import { attachClientIssueTracker, expectNoClientIssues, login, loginAs } from './support/app';
import { seedSaleScenario } from './support/db';
import { addProductToCartViaKeyboard, expectSearchInputFocused } from './support/sales-keyboard';

const MOBILE_VIEWPORT = { width: 390, height: 844 };
const ADAPTIVE_VIEWPORT = { width: 1280, height: 800 };

function formatCop(amount: number) {
  return new Intl.NumberFormat('en-US', {
    style: 'currency',
    currency: 'COP',
    minimumFractionDigits: 0,
    maximumFractionDigits: 0,
  }).format(amount);
}

async function captureAuditEvidence(page: Page, target: Locator, name: string) {
  const auditDir = process.env.PUNTOVIVO_AUDIT_DIR;
  if (!auditDir) return;
  await mkdir(auditDir, { recursive: true });
  await writeFile(path.join(auditDir, `${name}.aria.yml`), await target.ariaSnapshot());
  await page.screenshot({ path: path.join(auditDir, `${name}.png`) });
}

async function hasIsolatedAncestor(locator: Locator): Promise<boolean> {
  return locator.evaluate(element => {
    let current: HTMLElement | null = element as HTMLElement;
    while (current && current !== document.body) {
      if (current.inert && current.getAttribute('aria-hidden') === 'true') return true;
      current = current.parentElement;
    }
    return false;
  });
}

test.describe('assistive-technology sweep', () => {
  test('admin mobile workspace dialog isolates the page and exposes one labelled modal', async ({
    page,
  }) => {
    const tracker = attachClientIssueTracker(page);
    await page.setViewportSize(MOBILE_VIEWPORT);
    await loginAs(page, 'admin', { spanish: true });
    await page.goto('/company');

    const opener = page.getByRole('button', { name: 'Abrir navegación' });
    await opener.click();
    const dialog = page.getByRole('dialog', {
      name: 'Navegación por tareas y herramientas',
    });
    await expect(dialog).toBeVisible();
    await expect(dialog.getByRole('link', { name: 'Configurar el negocio' })).toBeVisible();
    const moreTools = dialog.getByRole('button', { name: /Más herramientas/ });
    await expect(moreTools).toHaveAttribute('aria-expanded', 'false');
    await moreTools.click();
    await expect(
      dialog.getByRole('radiogroup', { name: 'Elija un grupo de herramientas' })
    ).toBeVisible();
    await expect(dialog.getByRole('radio', { name: 'Administrar negocio' })).toBeChecked();
    const main = page.locator('main');
    expect(await hasIsolatedAncestor(main)).toBe(true);
    await expect
      .poll(() => dialog.evaluate(element => element.contains(document.activeElement)))
      .toBe(true);

    const sell = dialog.getByRole('radio', { name: 'Vender' });
    await sell.focus();
    await sell.press('ArrowRight');
    await expect(dialog.getByRole('radio', { name: 'Hoy y cierres' })).toBeChecked();

    await captureAuditEvidence(page, dialog, 'admin-mobile-workspace-dialog-es');
    await page.keyboard.press('Escape');
    await expect(dialog).toBeHidden();
    await expect(opener).toBeFocused();
    expect(await hasIsolatedAncestor(main)).toBe(false);
    await expectNoClientIssues(tracker);
  });

  test('cashier payment drawer exposes concise live regions and matching mobile focus order', async ({
    page,
  }, testInfo: TestInfo) => {
    const tracker = attachClientIssueTracker(page);
    await page.setViewportSize(MOBILE_VIEWPORT);
    const scenario = seedSaleScenario(`assistive-payment-${testInfo.parallelIndex}-${Date.now()}`);
    await login(page, {
      email: scenario.cashier.email,
      password: scenario.cashier.password,
      defaultPath: '/sales',
    });
    await addProductToCartViaKeyboard(page, scenario.product.sku);
    await page.keyboard.press('F1');

    const dialog = page.getByRole('dialog', { name: 'Charge Sale' });
    await expect(dialog).toBeVisible();
    await expect(dialog.getByRole('status', { name: 'Sale total' })).toContainText(
      formatCop(12_500)
    );
    await expect(dialog.getByRole('group', { name: 'Payment method' })).toBeVisible();
    await expect(dialog.getByRole('combobox', { name: 'Payment method' })).toHaveCount(0);
    await expect(dialog.getByTestId('sale-payment-method-select')).toBeHidden();
    await expect(page.locator('#root')).toHaveAttribute('aria-hidden', 'true');
    expect(await page.locator('#root').evaluate(element => (element as HTMLElement).inert)).toBe(
      true
    );

    const cancel = dialog.getByRole('button', { name: 'Back' });
    const confirm = dialog.getByRole('button', { name: 'Confirm Sale' });
    const [cancelBox, confirmBox] = await Promise.all([
      cancel.boundingBox(),
      confirm.boundingBox(),
    ]);
    expect(cancelBox).not.toBeNull();
    expect(confirmBox).not.toBeNull();
    // Side by side in the pinned footer, with Confirm as the trailing action.
    expect(cancelBox!.x).toBeLessThan(confirmBox!.x);

    await captureAuditEvidence(page, dialog, 'cashier-mobile-payment-drawer-en');
    await page.keyboard.press('Escape');
    await expect(dialog).toBeHidden();
    await expectSearchInputFocused(page);
    await expect(page.locator('#root')).not.toHaveAttribute('aria-hidden');
    expect(await page.locator('#root').evaluate(element => (element as HTMLElement).inert)).toBe(
      false
    );
    await expectNoClientIssues(tracker);
  });

  test('reduced motion opens checkout without running shared transitions', async ({
    page,
  }, testInfo: TestInfo) => {
    // Hold the real split-chunk request so reduced-motion coverage includes
    // the loading state instead of passing only when the module is cached.
    let releaseTenderChunk = () => {};
    const tenderChunkGate = new Promise<void>(resolve => {
      releaseTenderChunk = resolve;
    });
    const tenderChunkUrl = /\/SalePaymentSingleTenderSection\.tsx(?:\?|$)/;
    await page.route(tenderChunkUrl, async route => {
      await tenderChunkGate;
      await route.continue();
    });
    try {
      const tracker = attachClientIssueTracker(page);
      await page.setViewportSize(ADAPTIVE_VIEWPORT);
      await page.emulateMedia({ reducedMotion: 'reduce' });
      const scenario = seedSaleScenario(`assistive-motion-${testInfo.parallelIndex}-${Date.now()}`);
      await login(page, {
        email: scenario.cashier.email,
        password: scenario.cashier.password,
        defaultPath: '/sales',
      });
      await addProductToCartViaKeyboard(page, scenario.product.sku);
      await page.keyboard.press('F1');

      const dialog = page.getByRole('dialog', { name: 'Charge Sale' });
      const drawer = page.getByTestId('sale-payment-drawer');
      await expect(dialog).toBeVisible();
      // Other lazy sections can be loading too; the held one owns the amount field.
      await expect(
        drawer
          .getByRole('status')
          .filter({ hasText: /^Loading\.\.\.$/ })
          .first()
      ).toBeVisible();
      await expect(drawer.getByLabel('Amount received')).toHaveCount(0);
      expect(
        await page.evaluate(() => matchMedia('(prefers-reduced-motion: reduce)').matches)
      ).toBe(true);
      expect(
        await drawer.evaluate(element =>
          element
            .getAnimations({ subtree: true })
            .filter(animation => animation.playState === 'running')
            .map(animation => ({
              name:
                animation instanceof CSSAnimation
                  ? animation.animationName
                  : animation instanceof CSSTransition
                    ? animation.transitionProperty
                    : animation.id,
              target:
                (animation.effect as KeyframeEffect | null)?.target instanceof Element
                  ? ((animation.effect as KeyframeEffect).target as Element).outerHTML
                  : null,
              timing: animation.effect?.getComputedTiming(),
            }))
        )
      ).toEqual([]);
      await expect
        .poll(() => dialog.evaluate(element => element.contains(document.activeElement)))
        .toBe(true);

      await page.keyboard.press('Escape');
      await expect(dialog).toBeHidden();
      await expectSearchInputFocused(page);
      await expectNoClientIssues(tracker);
    } finally {
      releaseTenderChunk();
      await page.unrouteAll({ behavior: 'wait' });
    }
  });

  test('forced colors preserve checkout boundaries and keyboard focus', async ({
    page,
  }, testInfo: TestInfo) => {
    const tracker = attachClientIssueTracker(page);
    await page.setViewportSize(ADAPTIVE_VIEWPORT);
    await page.emulateMedia({ forcedColors: 'active' });
    const scenario = seedSaleScenario(`assistive-contrast-${testInfo.parallelIndex}-${Date.now()}`);
    await login(page, {
      email: scenario.cashier.email,
      password: scenario.cashier.password,
      defaultPath: '/sales',
    });
    await addProductToCartViaKeyboard(page, scenario.product.sku);
    await page.keyboard.press('F1');

    const dialog = page.getByRole('dialog', { name: 'Charge Sale' });
    const confirm = dialog.getByRole('button', { name: 'Confirm Sale' });
    await expect(dialog).toBeVisible();
    expect(await page.evaluate(() => matchMedia('(forced-colors: active)').matches)).toBe(true);
    await expect(confirm).toBeEnabled();
    await confirm.focus();
    await expect(confirm).toBeFocused();
    const contract = await confirm.evaluate(element => {
      const style = getComputedStyle(element);
      return {
        forcedColorAdjust: style.forcedColorAdjust,
        borderStyle: style.borderStyle,
        borderWidth: style.borderWidth,
        focusVisible: element.matches(':focus-visible'),
      };
    });
    expect(contract.forcedColorAdjust).toBe('auto');
    expect(contract.borderStyle).toBe('solid');
    expect(parseFloat(contract.borderWidth)).toBeGreaterThanOrEqual(1);
    expect(contract.focusVisible).toBe(true);
    expect(
      await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth + 1)
    ).toBe(true);

    await captureAuditEvidence(page, dialog, 'cashier-forced-colors-payment-drawer-en');
    await page.keyboard.press('Escape');
    await expect(dialog).toBeHidden();
    await expectSearchInputFocused(page);
    await expectNoClientIssues(tracker);
  });
});
