import { randomUUID } from 'node:crypto';
import { mkdir } from 'node:fs/promises';
import path from 'node:path';
import Database from 'better-sqlite3';
import { expect, test, type Page } from '@playwright/test';
import {
  attachClientIssueTracker,
  ensureLanguage,
  expectNoClientIssues,
  login,
} from './support/app';
import { seedSurfaceGateScenario } from './support/db';

function openDb() {
  const db = new Database(path.join(process.cwd(), 'packages/server/data/local.db'));
  db.pragma('busy_timeout = 5000');
  return db;
}

async function capture(page: Page, name: string) {
  if (!process.env.PUNTOVIVO_AUDIT_DIR) return;
  await mkdir(process.env.PUNTOVIVO_AUDIT_DIR, { recursive: true });
  await page.screenshot({
    path: path.join(process.env.PUNTOVIVO_AUDIT_DIR, `${name}.png`),
    fullPage: true,
    animations: 'disabled',
  });
}

function seedPharmacy(seed: string) {
  const scenario = seedSurfaceGateScenario(seed, {});
  const db = openDb();
  const now = new Date().toISOString();
  const suffix = randomUUID().slice(0, 6);
  const unitId = `u-alg-${suffix}`;
  const customer = { id: `cust-alg-${suffix}`, name: `Paciente Alergia ${suffix}` };
  const medicines = [
    { key: 'amoxicillin', name: 'Amoxicilina 500 mg', ingredient: 'Amoxicilina' },
    { key: 'aspirin', name: 'Cardioaspirina 100 mg', ingredient: 'Ácido acetilsalicílico' },
    { key: 'iron', name: 'Sulfato ferroso 300 mg', ingredient: 'Sulfato ferroso' },
  ].map(medicine => ({
    ...medicine,
    id: `p-alg-${medicine.key}-${suffix}`,
    name: `${medicine.name} ${suffix}`,
    sku: `ALG-${medicine.key.toUpperCase()}-${suffix}`,
  }));
  try {
    db.transaction(() => {
      db.prepare('update tenants set settings = ?, updated_at = ? where id = ?').run(
        JSON.stringify({ businessType: 'pharmacy', modules: { pharmacy: true } }),
        now,
        scenario.tenantId
      );
      db.prepare(
        `insert into units (id, tenant_id, name, abbreviation, dimension, standard_code,
          reference_factor, is_active, created_at, updated_at)
         values (?, ?, 'Unidad', 'UND', 'count', 'H87', 1, 1, ?, ?)`
      ).run(unitId, scenario.tenantId, now, now);
      for (const medicine of medicines) {
        db.prepare(
          `insert into products (id, tenant_id, name, sku, price, price2, price3, cost,
            initial_cost, tracks_stock, tracks_lots, tracks_serials, is_active, created_at, updated_at)
           values (?, ?, ?, ?, 9000, 9000, 9000, 4000, 4000, 1, 1, 0, 1, ?, ?)`
        ).run(medicine.id, scenario.tenantId, medicine.name, medicine.sku, now, now);
        db.prepare(
          `insert into unit_x_product (id, product_id, unit_id, equivalence, price, is_base,
            created_at, updated_at) values (?, ?, ?, 1, 9000, 1, ?, ?)`
        ).run(`uxp-${medicine.id}`, medicine.id, unitId, now, now);
        db.prepare(
          `insert into pharmacy_product_profiles (product_id, tenant_id, active_ingredient,
            generic_name, concentration, dosage_form, administration_route, presentation,
            doses_per_pack, sanitary_registration, sanitary_registration_normalized,
            registration_expires_at, classification, requires_cold_chain, created_at, updated_at)
           values (?, ?, ?, ?, '1', 'Tableta', 'Oral', 'Caja x 10 tabletas', 10, ?, ?,
            '2029-12-31', 'otc', 0, ?, ?)`
        ).run(
          medicine.id,
          scenario.tenantId,
          medicine.ingredient,
          medicine.ingredient,
          `INVIMA ${medicine.sku}`,
          `INVIMA ${medicine.sku}`.toUpperCase(),
          now,
          now
        );
        db.prepare(
          `insert into inventory_lots (id, tenant_id, site_id, product_id, lot_number, expires_at,
            on_hand, unit_cost, carrying_value_cents, valuation_quantity, status, received_at,
            created_at, updated_at)
           values (?, ?, ?, ?, ?, '2028-12-31', 5, 4000, 2000000, 5, 'active', ?, ?, ?)`
        ).run(
          `lot-${medicine.id}`,
          scenario.tenantId,
          scenario.site.id,
          medicine.id,
          `L-${medicine.sku}`,
          now,
          now,
          now
        );
        db.prepare(
          `insert into inventory_balances (id, tenant_id, site_id, product_id, on_hand,
            created_at, updated_at) values (?, ?, ?, ?, 5, ?, ?)`
        ).run(`bal-${medicine.id}`, scenario.tenantId, scenario.site.id, medicine.id, now, now);
      }
      db.prepare(
        `insert into customers (id, tenant_id, name, tax_id, is_active, privacy_status,
          created_at, updated_at) values (?, ?, ?, '1020304050', 1, 'active', ?, ?)`
      ).run(customer.id, scenario.tenantId, customer.name, now, now);
    })();
  } finally {
    db.close();
  }
  return { ...scenario, customer, medicines };
}

async function addToCart(page: Page, sku: string) {
  await page
    .getByRole('button', { name: /^Buscar$/i })
    .first()
    .click();
  const dialog = page.getByRole('dialog');
  await dialog.getByPlaceholder(/SKU/i).fill(sku);
  await dialog.getByTestId(`product-search-row-${sku}`).click();
  await dialog.getByRole('button', { name: /agregar al carrito/i }).click();
  await expect(dialog).toBeHidden();
}

test('warns at the register about an allergy recorded by family or by a common name', async ({
  page,
}, info) => {
  const scenario = seedPharmacy(`allergy-family-${info.parallelIndex}-${Date.now()}`);
  const [amoxicillin, aspirin, iron] = scenario.medicines;
  const tracker = attachClientIssueTracker(page);
  await page.setViewportSize({ width: 1280, height: 900 });
  await login(page, { ...scenario.admin, defaultPath: '/company' });
  await ensureLanguage(page, 'es');

  await page.goto('/inventory?view=pharmacy', { waitUntil: 'domcontentloaded' });
  await page.locator('#pharmacy-tab-fne').click();
  const panel = page.getByTestId('pharmacy-fne-panel');
  await page.getByTestId('pharmacy-allergy-customer-search').fill(scenario.customer.name);
  await expect(
    page.getByTestId('pharmacy-allergy-customer').locator(`option[value="${scenario.customer.id}"]`)
  ).toHaveCount(1);
  await page.getByTestId('pharmacy-allergy-customer').selectOption(scenario.customer.id);
  await expect(panel).toContainText('tres familias frecuentes');
  for (const allergy of ['Penicilinas', 'Aspirina', 'Sulfas']) {
    await page.getByTestId('pharmacy-allergy-ingredient').fill(allergy);
    await page.getByTestId('pharmacy-allergy-add').click();
    await expect(panel.getByRole('listitem').filter({ hasText: allergy })).toBeVisible();
  }
  await capture(page, 'allergies-1-patient-record');

  await page.goto('/sales', { waitUntil: 'domcontentloaded' });
  for (const { sku } of [amoxicillin!, aspirin!, iron!]) await addToCart(page, sku);
  await page.getByRole('combobox', { name: /producto/i }).fill(`@${scenario.customer.name}`);
  await page
    .getByRole('option', { name: new RegExp(scenario.customer.name, 'i') })
    .first()
    .click();

  const alerts = page.getByTestId('pharmacy-allergy-alert');
  await expect(alerts.filter({ hasText: 'Posible alergia' })).toContainText(amoxicillin!.name);
  await expect(alerts.filter({ hasText: 'Alerta de alergia' })).toContainText(aspirin!.name);
  // "Sulfas" must not match iron sulfate, which is a salt and not a sulfonamide.
  await expect(alerts.filter({ hasText: iron!.name })).toHaveCount(0);
  await expect(alerts).toHaveCount(2);
  await capture(page, 'allergies-2-register');
  await page.setViewportSize({ width: 390, height: 844 });
  await capture(page, 'allergies-3-register-phone');
  await expectNoClientIssues(tracker);
});

/** 55 profitable products and 3 sold below cost, all in one sale of today. */
function seedLosses(seed: string) {
  const scenario = seedSurfaceGateScenario(seed, {});
  const db = openDb();
  const now = new Date().toISOString();
  const suffix = randomUUID().slice(0, 6);
  const sessionId = `cs-loss-${suffix}`;
  const saleId = `sale-loss-${suffix}`;
  const products = [
    ...Array.from({ length: 55 }, (_, index) => ({ name: 'Ganancia', cost: 4_000 - index })),
    ...[12_000, 15_000, 20_000].map(cost => ({ name: 'Pérdida', cost })),
  ].map((product, index) => ({
    ...product,
    id: `p-loss-${suffix}-${index}`,
    sku: `LOSS-${suffix}-${index}`,
    name: `${product.name} ${String(index + 1).padStart(2, '0')}`,
  }));
  const total = products.length * 10_000;
  try {
    db.transaction(() => {
      db.prepare(
        `insert into cash_sessions (id, tenant_id, site_id, cashier_id, register_name,
          opening_float, opening_count_denominations, expected_balance)
         values (?, ?, ?, ?, 'E2E pérdidas', 0, '{}', ?)`
      ).run(sessionId, scenario.tenantId, scenario.site.id, scenario.admin.id, total);
      db.prepare(
        `insert into sales (id, tenant_id, sale_number, subtotal, tax_amount, discount_amount,
          total, payment_method, payment_status, status, cash_session_id, created_by,
          created_at, updated_at)
         values (?, ?, ?, ?, 0, 0, ?, 'cash', 'paid', 'completed', ?, ?, ?, ?)`
      ).run(
        saleId,
        scenario.tenantId,
        `LOSS-${suffix}`,
        total,
        total,
        sessionId,
        scenario.admin.id,
        now,
        now
      );
      for (const product of products) {
        db.prepare(
          `insert into products (id, tenant_id, name, sku, price, price2, price3, cost,
            initial_cost, is_active, created_at, updated_at)
           values (?, ?, ?, ?, 10000, 10000, 10000, ?, ?, 1, ?, ?)`
        ).run(
          product.id,
          scenario.tenantId,
          product.name,
          product.sku,
          product.cost,
          product.cost,
          now,
          now
        );
        db.prepare(
          `insert into sale_items (id, sale_id, product_id, product_name_snapshot,
            product_sku_snapshot, quantity, unit_price, cost_at_sale, total)
           values (?, ?, ?, ?, ?, 1, 10000, ?, 10000)`
        ).run(`si-${product.id}`, saleId, product.id, product.name, product.sku, product.cost);
      }
      db.prepare(
        `insert into sale_payments (id, tenant_id, sale_id, method, amount, created_at)
         values (?, ?, ?, 'cash', ?, ?)`
      ).run(`pay-${saleId}`, scenario.tenantId, saleId, total, now);
    })();
  } finally {
    db.close();
  }
  return scenario;
}

test('shows the products sold at a loss that the profit ranking leaves out', async ({
  page,
}, info) => {
  const scenario = seedLosses(`losses-${info.parallelIndex}-${Date.now()}`);
  const tracker = attachClientIssueTracker(page);
  await page.setViewportSize({ width: 1280, height: 900 });
  await login(page, { ...scenario.admin, defaultPath: '/company' });
  await ensureLanguage(page, 'es');
  await page.goto('/profitability', { waitUntil: 'domcontentloaded' });

  const lossRows = page.getByRole('cell', { name: /^Pérdida/ });
  await expect(page.getByTestId('margin-products-range')).toHaveText(
    'Los 50 que más ganan, de 58 productos vendidos.'
  );
  await expect(lossRows).toHaveCount(0);
  await capture(page, 'profitability-1-top-products');

  const onlyLosses = page.getByTestId('margin-only-losses');
  await expect(onlyLosses).toHaveText('A pérdida (3)');
  await onlyLosses.click();
  await expect(onlyLosses).toHaveAttribute('aria-pressed', 'true');
  // Worst first: the products cost 20,000, 15,000 and 12,000 and sold for 10,000.
  await expect(lossRows).toHaveText([/^Pérdida 58/, /^Pérdida 57/, /^Pérdida 56/]);
  await capture(page, 'profitability-2-only-losses');
  await page.setViewportSize({ width: 390, height: 844 });
  await capture(page, 'profitability-3-only-losses-phone');
  await expectNoClientIssues(tracker);
});
