import { randomUUID } from 'node:crypto';
import { mkdir } from 'node:fs/promises';
import path from 'node:path';
import { expect, test, type Page } from '@playwright/test';
import {
  attachClientIssueTracker,
  ensureLanguage,
  expectNoClientIssues,
  login,
} from './support/app';
import { openDb, seedSurfaceGateScenario } from './support/db';

async function capture(page: Page, name: string) {
  if (!process.env.PUNTOVIVO_AUDIT_DIR) return;
  await mkdir(process.env.PUNTOVIVO_AUDIT_DIR, { recursive: true });
  await page.screenshot({
    path: path.join(process.env.PUNTOVIVO_AUDIT_DIR, `${name}.png`),
    fullPage: true,
    animations: 'disabled',
  });
}

function seedCatalog(seed: string) {
  const scenario = seedSurfaceGateScenario(seed, {});
  const suffix = randomUUID().slice(0, 6);
  const now = new Date().toISOString();
  const exempt = { id: `vat-0-${suffix}`, name: `IVA 0% ${suffix}`, rate: 0 };
  const general = { id: `vat-19-${suffix}`, name: `IVA 19% ${suffix}`, rate: 19 };
  const phone = { id: `p-phone-${suffix}`, sku: `TEL-${suffix}`, name: `Celular ${suffix}` };
  const rice = { id: `p-rice-${suffix}`, sku: `ARR-${suffix}`, name: `Arroz ${suffix}` };
  const db = openDb();
  try {
    db.transaction(() => {
      for (const rate of [exempt, general]) {
        db.prepare(
          `insert into vat_rates (id, tenant_id, name, rate, kind, is_active, created_at, updated_at)
           values (?, ?, ?, ?, 'iva', 1, ?, ?)`
        ).run(rate.id, scenario.tenantId, rate.name, rate.rate, now, now);
      }
      for (const product of [phone, rice]) {
        db.prepare(
          `insert into products (id, tenant_id, name, sku, price, tax_rate, tax_kind, vat_rate_id,
            is_active, created_at, updated_at)
           values (?, ?, ?, ?, 1190000, 0, 'iva', ?, 1, ?, ?)`
        ).run(product.id, scenario.tenantId, product.name, product.sku, exempt.id, now, now);
      }
    }).immediate();
  } finally {
    db.close();
  }
  return { ...scenario, exempt, general, phone, rice };
}

function readProductTax(id: string) {
  const db = openDb();
  try {
    return db
      .prepare('select vat_rate_id as rateId, tax_rate as rate, price from products where id = ?')
      .get(id);
  } finally {
    db.close();
  }
}

test('shows what a rate change does and moves only the chosen products', async ({ page }, info) => {
  const scenario = seedCatalog(`vat-products-${info.parallelIndex}-${Date.now()}`);
  const { exempt, general, phone, rice } = scenario;
  const tracker = attachClientIssueTracker(page);
  await page.setViewportSize({ width: 1280, height: 900 });
  await login(page, { ...scenario.admin, defaultPath: '/company' });
  await ensureLanguage(page, 'es');

  await page.goto('/vat-rates', { waitUntil: 'domcontentloaded' });
  await page.getByPlaceholder('Buscar tarifas de IVA...').fill(exempt.name);
  const row = page.locator('tbody tr').filter({ hasText: exempt.name });
  await expect(row).toHaveCount(1);

  // Editing the rate would drag every product along, so the form says it first.
  await row.getByRole('button', { name: 'Editar', exact: true }).click();
  const editDialog = page.getByRole('dialog', { name: 'Editar tarifa de IVA' });
  await expect(editDialog.getByTestId('vat-rate-products-notice')).toBeHidden();
  await editDialog.getByLabel('Porcentaje', { exact: true }).fill('19');
  const notice = editDialog.getByTestId('vat-rate-products-notice');
  await expect(notice).toContainText('2 productos usan esta tarifa. No cambian por sí solos');
  await expect(notice.getByLabel('Cambiar también los 2 productos al 19%')).not.toBeChecked();
  await capture(page, 'vat-rate-edit-notice');
  await editDialog.getByRole('button', { name: 'Cancelar' }).click();
  await page.getByRole('button', { name: 'Descartar cambios' }).click();
  await expect(page.getByRole('dialog')).toHaveCount(0);

  await row.getByRole('button', { name: 'Cambiar productos de tarifa' }).click();
  const moveDialog = page.getByRole('dialog', { name: `Cambiar productos de ${exempt.name}` });
  await moveDialog.getByLabel('Nueva tarifa').selectOption(general.id);
  const phoneRow = moveDialog.getByTestId(`vat-rate-impact-${phone.sku}`);
  // Prices include the tax: the customer still pays 1 190 000 and the shop keeps 1 000 000.
  await expect(phoneRow).toContainText('0% → 19%');
  await expect(phoneRow).toContainText(/1[.,]000[.,]000/);
  await expect(phoneRow).toContainText(/1[.,]416[.,]100/);
  await moveDialog.getByLabel(`Seleccionar ${phone.name}`).check();
  await capture(page, 'vat-rate-move-products');
  await moveDialog.getByRole('button', { name: 'Cambiar 1 producto', exact: true }).click();
  await expect(moveDialog).toBeHidden();
  await expect(page.getByText('1 producto cambió de tarifa')).toBeVisible();

  expect(readProductTax(phone.id)).toEqual({ rateId: general.id, rate: 19, price: 1_190_000 });
  expect(readProductTax(rice.id)).toEqual({ rateId: exempt.id, rate: 0, price: 1_190_000 });
  await expectNoClientIssues(tracker);
});
