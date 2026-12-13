/**
 * The `refund` operator journey, run against the desktop app.
 *
 * A manager creates and charges one product, explicitly selects every remaining
 * line in the normalized return composer, then performs the direct refund the
 * role is authorized to execute. The journey proves that the ticket stays in
 * history as refunded, aggregate stock returns visibly, and an admin can reload
 * the immutable audit event with the manager and return intent intact.
 *
 * @module e2e/electron/refund
 */

import { electronTest as test, expect } from './fixtures.js';
import type { Page } from '@playwright/test';
import { attachClientIssueTracker, expectNoClientIssues } from '../web/support/app.js';
import { E2E_USERS } from '../shared/baseline.js';
import {
  addProductToCart,
  chargeExactCash,
  createProduct,
  dismissVisibleToasts,
  goToRoute,
  openCashSession,
  pinPrimarySite,
  signIn,
  signOut,
} from './support/journey.js';

const PRODUCT_NAME = 'E2E Refund Product';
const PRODUCT_SKU = 'E2E-REFUND';
const OPENING_STOCK = '3';

async function openLatestSale(page: Page): Promise<string> {
  await page.getByTestId('sales-open-history').click();
  const history = page.getByTestId('sales-history-drawer');
  await expect(history).toBeVisible({ timeout: 15_000 });
  const latestRow = history.locator('tbody tr').first();
  await expect(latestRow).toBeVisible({ timeout: 15_000 });
  const saleNumber = (await latestRow.locator('td').first().innerText()).trim();
  await latestRow.getByRole('button', { name: new RegExp(`View ${saleNumber}`) }).click();
  await expect(page.getByRole('heading', { name: `Sale ${saleNumber}` })).toBeVisible({
    timeout: 15_000,
  });
  return saleNumber;
}

async function expectRefundAudit(
  page: Page,
  managerName: string,
  saleNumber: string
): Promise<void> {
  await goToRoute(page, '/audit-logs');
  await page.getByLabel(/action/i).selectOption('sale.return');
  const row = page.locator('tbody tr').filter({ hasText: saleNumber }).first();
  await expect(row).toBeVisible({ timeout: 15_000 });
  await expect(row).toContainText(managerName);
  await expect(row).toContainText(/sale refunded/i);
}

test.describe('refund on the desktop app', () => {
  test('manager refunds a sale and preserves restored stock plus immutable audit evidence', async ({
    page,
  }) => {
    const tracker = attachClientIssueTracker(page);
    const manager = E2E_USERS.find(user => user.role === 'manager');
    const admin = E2E_USERS.find(user => user.role === 'admin');
    expect(Boolean(manager && admin), 'baseline seeds a manager and an admin').toBe(true);

    await signIn(page, manager!.email);
    await pinPrimarySite(page);
    await goToRoute(page, '/products');
    await createProduct(page, {
      name: PRODUCT_NAME,
      sku: PRODUCT_SKU,
      stock: OPENING_STOCK,
      price: '4321',
    });

    await goToRoute(page, '/sales');
    await openCashSession(page, 'E2E Refund Register');
    await dismissVisibleToasts(page);
    await addProductToCart(page, PRODUCT_SKU);
    await chargeExactCash(page);
    await dismissVisibleToasts(page);

    const saleNumber = await openLatestSale(page);
    const details = page.getByRole('dialog', { name: `Sale ${saleNumber}` });
    await details.getByRole('button', { name: /refund sale|devolver venta/i }).click();

    const refund = page.getByRole('dialog', {
      name: /process a return|procesar una devolución/i,
    });
    await expect(refund).toBeVisible({ timeout: 15_000 });
    await expect(refund.getByText(PRODUCT_NAME)).toBeVisible();
    await expect(
      refund.getByRole('checkbox', { name: new RegExp(PRODUCT_NAME) })
    ).not.toBeChecked();
    await expect(
      refund.getByRole('button', { name: /request approval|solicitar aprobación/i })
    ).toHaveCount(0);
    await refund
      .getByRole('button', { name: /select all remaining|seleccionar todo lo restante/i })
      .click();
    await expect(refund.getByRole('checkbox', { name: new RegExp(PRODUCT_NAME) })).toBeChecked();
    await refund.getByRole('button', { name: /wrong item|artículo incorrecto/i }).click();
    const confirm = refund.getByRole('button', {
      name: /confirm return|confirmar devolución/i,
    });
    await expect(confirm).toBeEnabled();
    await confirm.click();
    await expect(refund).toBeHidden({ timeout: 15_000 });

    // Sale details stays open after a return so an exchange can start from it.
    // Closing it goes back to the history drawer, whose invalidated payment
    // badge is the completion signal; the success toast is transient.
    await details
      .getByRole('button', { name: /^(close|cerrar)$/i })
      .first()
      .click();
    await expect(details).toBeHidden();
    const history = page.getByTestId('sales-history-drawer');
    await expect(history).toBeVisible();
    await history
      .getByPlaceholder(/search by sale number|buscar por número de venta/i)
      .fill(saleNumber);
    const refundedRow = history.locator('tbody tr').filter({ hasText: saleNumber }).first();
    await expect(refundedRow).toContainText(/refunded|reembolsada/i, { timeout: 15_000 });

    await goToRoute(page, '/products');
    const productRow = page.locator('tbody tr').filter({ hasText: PRODUCT_SKU }).first();
    await expect(productRow).toBeVisible({ timeout: 15_000 });
    await expect(productRow.getByText(OPENING_STOCK, { exact: true })).toBeVisible();

    await signOut(page);
    await signIn(page, admin!.email);
    await expectRefundAudit(page, manager!.name, saleNumber);

    await page.reload();
    await expect(
      page.getByRole('button', { name: `Open user menu for ${admin!.name}` })
    ).toBeVisible({ timeout: 30_000 });
    await expectRefundAudit(page, manager!.name, saleNumber);

    await expectNoClientIssues(tracker);
  });
});
