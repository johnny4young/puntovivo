/** live launch-import journeys, persistence proof, and visual evidence. */
import path from 'node:path';
import { mkdir, readFile } from 'node:fs/promises';
import { expect, test, type Page } from '@playwright/test';

import { attendanceDate } from '../shared/attendance-date.js';
import { openInventoryView } from '../shared/inventory-views.js';
import {
  attachClientIssueTracker,
  ensureLanguage,
  expectNoClientIssues,
  login,
  loginAs,
  resetSession,
} from './support/app.js';
import {
  getProductPriceTiers,
  seedCashierWithoutSession,
  seedFiscalProfileScenario,
} from './support/db.js';

function escapeRegExp(value: string) {
  return value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

async function switchToSite(page: Page, targetSiteName: string) {
  const header = page.locator('header');
  const targetButton = header.getByRole('button', {
    name: new RegExp(`^${escapeRegExp(targetSiteName)}$`),
  });
  if ((await targetButton.count()) > 0) return;
  await header
    .getByRole('button', { name: /Main Site|Branch Site|E2E Branch Site/i })
    .first()
    .click();
  await page.getByRole('option', { name: targetSiteName }).click();
  await expect(targetButton).toBeVisible();
}

async function captureEvidence(page: Page, name: string) {
  const auditDir = process.env.PUNTOVIVO_AUDIT_DIR;
  if (!auditDir) return;
  await mkdir(auditDir, { recursive: true });
  await page.screenshot({
    animations: 'disabled',
    fullPage: true,
    path: path.join(auditDir, `${name}.png`),
  });
}

async function chooseRealData(page: Page, spanish = false) {
  await page
    .getByRole('radio', {
      name: spanish ? /Datos reales del negocio/ : /Real business data/,
    })
    .click();
  await expect(page.getByTestId('data-import-rollback-guidance')).toContainText(
    spanish ? 'Cree un punto de restauración' : 'Create a restore point'
  );
}

async function confirmRealData(page: Page, spanish = false) {
  await page
    .getByLabel(
      spanish
        ? /Confirmo que este archivo contiene datos reales del negocio/
        : /I confirm that this file contains real business data/
    )
    .check();
}

test.describe('launch data import', () => {
  test('Spanish admin imports a Windows CSV with three price levels from the Products page', async ({
    page,
  }, testInfo) => {
    const tracker = attachClientIssueTracker(page);
    const suffix = `${testInfo.parallelIndex}-${Date.now()}`;
    const skus = ['A', 'B', 'C'].map(letter => `E2E-MONICA-${letter}-${suffix}`);
    await loginAs(page, 'admin', { spanish: true });
    await page.goto('/products');
    await page.getByRole('link', { name: 'Importar productos' }).click();
    await expect(page).toHaveURL(/\/data-import$/);
    await chooseRealData(page, true);

    // Windows-1252 bytes, as a Windows POS export writes them (latin1 covers ó and ñ).
    await page.locator('#data-import-file').setInputFiles({
      name: 'inventario-monica.csv',
      mimeType: 'text/csv',
      buffer: Buffer.from(
        [
          'Código;Nombre del producto;Costo;Precio 1;Precio 2;Precio 3',
          `${skus[0]};Piña en almíbar ${suffix};2.100;3.000;2.800;2.650,50`,
          `${skus[1]};Jabón de baño ${suffix};1.000;1.500;1.400;1.300`,
          `${skus[2]};Azúcar 1 kg ${suffix};3.200;4.100;0;0`,
        ].join('\r\n'),
        'latin1'
      ),
    });
    await expect(page.getByLabel('Formato de origen')).toHaveValue('monica-inventory-es-v1');
    await expect(page.getByTestId('data-import-mapping-summary')).toContainText(
      '6 columnas reconocidas'
    );
    await expect(page.getByTestId('data-import-mapping-warnings')).toHaveCount(0);
    await expect(page.getByLabel(/^SKU/)).toHaveValue('Código');
    await expect(page.getByLabel(/^Precio de venta/)).toHaveValue('Precio 1');
    await expect(page.getByLabel(/^Precio 2/)).toHaveValue('Precio 2');
    await expect(page.getByLabel(/^Precio 3/)).toHaveValue('Precio 3');
    await page.getByRole('button', { name: 'Validar y previsualizar' }).click();
    await expect(page.getByTestId('data-import-summary-ready')).toContainText('3');
    await expect(page.getByTestId('data-import-preview-row-2')).toContainText('Piña en almíbar');
    await expect(page.getByTestId('data-import-preview-row-2')).toContainText('2650.5');

    await confirmRealData(page, true);
    await page.getByRole('button', { name: 'Importar 3 filas listas' }).click();
    await expect(page.getByTestId('data-import-report')).toContainText('Productos creados: 3.');

    expect(getProductPriceTiers(skus[0]!)).toEqual({
      name: `Piña en almíbar ${suffix}`,
      cost: 2100,
      price: 3000,
      price2: 2800,
      price3: 2650.5,
    });
    expect(getProductPriceTiers(skus[2]!)).toMatchObject({ price: 4100, price2: 0, price3: 0 });
    await expectNoClientIssues(tracker);
  });

  test('admin previews, imports, downloads a report, and sees catalog stock', async ({
    page,
  }, testInfo) => {
    const tracker = attachClientIssueTracker(page);
    const suffix = `${testInfo.parallelIndex}-${Date.now()}`;
    const productName = `E2E Launch Coffee ${suffix}`;
    const productSku = `E2E-LAUNCH-${suffix}`;

    await loginAs(page, 'admin');
    await page.goto('/data-import');
    await expect(
      page.getByTestId('data-import-page').getByRole('heading', { name: 'Import data', level: 1 })
    ).toBeVisible();
    await chooseRealData(page);

    await page.locator('#data-import-file').setInputFiles({
      name: 'launch-products.csv',
      mimeType: 'text/csv',
      buffer: Buffer.from(
        [
          'Name,SKU,Price,Cost,Opening stock,Minimum stock,Tax rate',
          `${productName},${productSku},12500,8000,7,2,19`,
          `Repeated product,${productSku.toLocaleLowerCase()},10000,6000,0,0,0`,
          'Missing SKU,,1000,500,0,0,0',
        ].join('\n')
      ),
    });

    await expect(page.getByText('launch-products.csv')).toBeVisible();
    await expect(page.getByLabel(/Product name/)).toHaveValue('Name');
    await expect(page.getByLabel(/Opening stock/)).toHaveValue('Opening stock');
    await page.getByRole('button', { name: 'Validate and preview' }).click();

    await expect(page.getByTestId('data-import-summary-ready')).toContainText('1');
    await expect(page.getByTestId('data-import-summary-duplicates')).toContainText('1');
    await expect(page.getByTestId('data-import-summary-invalid')).toContainText('1');
    await expect(page.getByTestId('data-import-preview-row-3')).toContainText(
      'SKU is repeated in this file'
    );
    await captureEvidence(page, 'eng-123a-import-preview-en');

    await confirmRealData(page);
    await page.getByRole('button', { name: 'Import 1 ready row' }).click();
    const report = page.getByTestId('data-import-report');
    await expect(report).toContainText('Import complete');
    await expect(report).toContainText('Products created: 1. Opening stock records: 1.');
    await expect(page.getByRole('button', { name: 'Import completed' })).toBeDisabled();
    await expect(page.getByTestId('data-import-report-stockInitialized')).toContainText('1');
    await expect(page.getByTestId('data-import-report-rollback')).toContainText(
      'restore the encrypted backup'
    );
    await captureEvidence(page, 'eng-123a-import-report-en');

    const downloadPromise = page.waitForEvent('download');
    await report.getByRole('button', { name: 'Download report' }).click();
    const download = await downloadPromise;
    expect(download.suggestedFilename()).toMatch(/^puntovivo-launch-import-.+\.csv$/);
    const downloadPath = await download.path();
    expect(downloadPath).not.toBeNull();
    const reportCsv = await readFile(downloadPath!, 'utf8');
    expect(reportCsv).toContain(productSku);
    expect(reportCsv).toContain('Imported');
    expect(reportCsv).toContain('Skipped');
    expect(reportCsv).toContain('Invalid');

    await page.goto('/products');
    await page.getByPlaceholder('Search products...').fill(productName);
    await expect(page.getByText(productName, { exact: true })).toBeVisible({ timeout: 15_000 });

    await page.goto('/inventory');
    await openInventoryView(page, 'stock');
    await page.getByPlaceholder('Search stock by product...').fill(productName);
    const stockRow = page.locator('tr', { hasText: productSku }).first();
    await expect(stockRow).toBeVisible({ timeout: 15_000 });
    await expect(stockRow.getByText('7', { exact: true }).first()).toBeVisible();
    await expectNoClientIssues(tracker);
  });

  test('service imports stay sellable and never enter inventory procurement', async ({
    page,
  }, testInfo) => {
    const tracker = attachClientIssueTracker(page);
    const suffix = `${testInfo.parallelIndex}-${Date.now()}`;
    const serviceName = `E2E Installation Service ${suffix}`;
    const serviceSku = `E2E-SERVICE-${suffix}`;

    await loginAs(page, 'admin');
    await page.goto('/data-import');
    await chooseRealData(page);
    await page.locator('#data-import-file').setInputFiles({
      name: 'launch-services.csv',
      mimeType: 'text/csv',
      buffer: Buffer.from(
        [
          'Product name,SKU,Sale price,Opening stock,Tracks inventory',
          `${serviceName},${serviceSku},45000,0,No`,
          `Invalid stocked service ${suffix},${serviceSku}-STOCK,50000,2,No`,
        ].join('\n')
      ),
    });

    await expect(page.getByLabel('Tracks inventory')).toHaveValue('Tracks inventory');
    await page.getByRole('button', { name: 'Validate and preview' }).click();
    await expect(page.getByTestId('data-import-summary-ready')).toContainText('1');
    await expect(page.getByTestId('data-import-summary-invalid')).toContainText('1');
    await expect(page.getByTestId('data-import-preview-row-2')).toContainText('No');
    await expect(page.getByTestId('data-import-preview-row-3')).toContainText(
      'A service item cannot carry opening stock'
    );
    await captureEvidence(page, 'post-212-service-import-preview-en');

    await confirmRealData(page);
    await page.getByRole('button', { name: 'Import 1 ready row' }).click();
    await expect(page.getByTestId('data-import-report')).toContainText('Products created: 1');

    // General catalog search must keep the service available.
    await page.goto('/products');
    await page.getByPlaceholder('Search products...').fill(serviceSku);
    await expect(page.locator('tr', { hasText: serviceSku }).first()).toBeVisible({
      timeout: 15_000,
    });

    // Inventory picker opts into the server-side tracksStock filter.
    await page.goto('/inventory');
    await page.getByRole('button', { name: 'New Entry' }).click();
    const inventoryDialog = page.getByRole('dialog', {
      name: /Select Product for Entry/i,
    });
    await inventoryDialog.getByPlaceholder('Search by SKU, name, or barcode').fill(serviceSku);
    await expect(
      inventoryDialog.getByText('No products matched the current filters.')
    ).toBeVisible();
    await inventoryDialog.getByRole('button', { name: 'Cancel' }).click();

    // Purchase and order pickers use the same filter, preventing a draft that
    // could only fail later during goods receipt.
    for (const route of ['/purchases', '/orders'] as const) {
      await page.goto(route);
      await page.getByRole('button', { name: 'Add Product' }).first().click();
      const procurementDialog = page.getByRole('dialog', { name: /Add Product to/i });
      await procurementDialog.getByPlaceholder('Search by SKU, name, or barcode').fill(serviceSku);
      await expect(
        procurementDialog.getByText('No products matched the current filters.')
      ).toBeVisible();
      await procurementDialog.getByRole('button', { name: 'Cancel' }).click();
    }

    // POS search deliberately omits the filter because services are sellable.
    await page.goto('/sales');
    const salesSearch = page.locator('#sales-product-search-input');
    await salesSearch.fill(serviceSku);
    await page.keyboard.press('F5');
    const salesDialog = page.getByRole('dialog', { name: 'Add product' });
    const serviceRow = salesDialog.getByTestId(`product-search-row-${serviceSku}`);
    await expect(serviceRow).toBeVisible({ timeout: 15_000 });
    await expect(serviceRow.getByText('Service', { exact: true })).toBeVisible();
    await expectNoClientIssues(tracker);
  });

  test('admin opts products into lot tracking and imports only zero-stock tracked rows', async ({
    page,
  }, testInfo) => {
    const tracker = attachClientIssueTracker(page);
    const suffix = `${testInfo.parallelIndex}-${Date.now()}`;
    const productName = `E2E Lot Tracked ${suffix}`;
    const productSku = `E2E-LOT-${suffix}`;
    const importedName = `E2E Imported Lot ${suffix}`;
    const importedSku = `E2E-LOT-IMPORT-${suffix}`;

    await loginAs(page, 'admin');
    await page.goto('/products');
    await page.getByRole('button', { name: 'Add Product' }).click();

    const productDialog = page.getByRole('dialog', { name: 'Create Product' });
    await expect(productDialog).toBeVisible();
    await productDialog.locator('#product-name').fill(productName);
    await productDialog.locator('#product-sku').fill(productSku);
    await productDialog.getByRole('button', { name: 'Advanced settings' }).click();

    const stock = productDialog.getByRole('spinbutton', { name: 'Stock', exact: true });
    await expect(stock).toBeEditable();
    await productDialog.getByRole('checkbox', { name: 'Track lots and expiry' }).check();
    await expect(stock).toHaveAttribute('readonly');
    await expect(productDialog.getByText('Read-only while lot tracking is enabled.')).toBeVisible();
    await captureEvidence(page, 'eng-110a-product-lot-opt-in-en');

    await productDialog.getByRole('tab', { name: 'Units' }).click();
    await productDialog.getByRole('button', { name: 'Add unit' }).click();
    await productDialog
      .getByRole('tabpanel', { name: 'Units' })
      .locator('select')
      .selectOption({ index: 1 });
    await productDialog.getByRole('checkbox', { name: 'Base unit' }).check();
    await productDialog.getByRole('button', { name: 'Create Product' }).click();
    await expect(productDialog).toBeHidden({ timeout: 15_000 });

    await page.getByPlaceholder('Search products...').fill(productName);
    const createdRow = page.locator('tbody tr').filter({ hasText: productName }).first();
    await expect(createdRow).toBeVisible({ timeout: 15_000 });
    await createdRow.getByRole('button', { name: 'View details' }).click();
    const details = page.getByTestId('product-details-drawer');
    await expect(details).toContainText('Lot tracking');
    await expect(details).toContainText('Enabled');

    await ensureLanguage(page, 'es');
    await page.getByPlaceholder('Buscar productos...').fill(productName);
    const spanishRow = page.locator('tbody tr').filter({ hasText: productName }).first();
    await expect(spanishRow).toBeVisible({ timeout: 15_000 });
    await spanishRow.getByRole('button', { name: 'Ver detalle' }).click();
    const spanishDetails = page.getByTestId('product-details-drawer');
    await expect(spanishDetails).toContainText('Seguimiento de lotes');
    await expect(spanishDetails).toContainText('Activo');
    await spanishDetails.getByRole('button', { name: 'Editar producto' }).click();

    const spanishDialog = page.getByRole('dialog', { name: 'Editar producto' });
    const spanishLotToggle = spanishDialog.getByRole('checkbox', {
      name: 'Controlar lotes y vencimientos',
    });
    await expect(spanishLotToggle).toBeChecked();
    await expect(
      spanishDialog.getByRole('spinbutton', { name: 'Stock', exact: true })
    ).toHaveAttribute('readonly');
    await spanishLotToggle.scrollIntoViewIfNeeded();
    await captureEvidence(page, 'eng-110a-product-lot-roundtrip-es');
    await spanishDialog.getByRole('button', { name: 'Cancelar' }).click();

    await page.goto('/inventory');
    await page.getByRole('button', { name: 'Nueva entrada' }).click();
    const productSearch = page.getByRole('dialog', {
      name: /Seleccionar producto para la entrada/,
    });
    await productSearch
      .getByPlaceholder('Buscar por SKU, nombre o código de barras')
      .fill(productName);
    await productSearch.locator('tbody tr').filter({ hasText: productName }).click();
    await productSearch.getByRole('button', { name: 'Registrar entrada' }).click();

    const lotReceipt = page.getByRole('dialog', { name: 'Recibir lote de inventario' });
    await expect(lotReceipt).toBeVisible();
    await lotReceipt.getByLabel('Número de lote').fill(`LOTE-${suffix}`);
    await lotReceipt.getByLabel('Fecha de vencimiento (opcional)').fill('2027-12-31');
    await lotReceipt.getByLabel('Cantidad recibida').fill('6');
    await lotReceipt.getByLabel('Costo por unidad base').fill('7000');
    await captureEvidence(page, 'eng-110a-lot-receipt-es');
    await lotReceipt.getByRole('button', { name: 'Guardar entrada' }).click();
    await expect(lotReceipt).toBeHidden({ timeout: 15_000 });
    await expect(page.getByText('Lote recibido')).toBeVisible();

    await page.goto('/products');
    await page.getByPlaceholder('Buscar productos...').fill(productName);
    const stockedRow = page.locator('tbody tr').filter({ hasText: productName }).first();
    await expect(stockedRow).toBeVisible({ timeout: 15_000 });
    await stockedRow.getByRole('button', { name: 'Ver detalle' }).click();
    const stockValue = page
      .getByTestId('product-details-fields')
      .locator('dt', { hasText: /^Stock$/ })
      .locator('xpath=following-sibling::dd');
    await expect(stockValue).toHaveText('6');

    await page.goto('/data-import');
    await chooseRealData(page, true);
    await page.locator('#data-import-file').setInputFiles({
      name: 'productos-con-lotes.csv',
      mimeType: 'text/csv',
      buffer: Buffer.from(
        [
          'Nombre del producto;SKU;Precio de venta;Costo;Stock de apertura;Stock mínimo;Tasa de impuesto;Controlar lotes y vencimientos',
          `${importedName};${importedSku};12000;7000;0;1;19;sí`,
          `Lote con stock inválido ${suffix};E2E-LOT-STOCK-${suffix};9000;5000;2;0;0;sí`,
          `Lote con bandera inválida ${suffix};E2E-LOT-BOOL-${suffix};9000;5000;0;0;0;quizás`,
        ].join('\n')
      ),
    });

    await expect(page.getByLabel('Controlar lotes y vencimientos')).toHaveValue(
      'Controlar lotes y vencimientos'
    );
    await page.getByRole('button', { name: 'Validar y previsualizar' }).click();
    await expect(page.getByTestId('data-import-summary-ready')).toContainText('1');
    await expect(page.getByTestId('data-import-summary-invalid')).toContainText('2');
    await expect(page.getByTestId('data-import-preview-row-3')).toContainText(
      'El stock de apertura debe estar en cero cuando controla lotes'
    );
    await expect(page.getByTestId('data-import-preview-row-4')).toContainText(
      'Use sí/no, verdadero/falso o 1/0'
    );
    await captureEvidence(page, 'eng-110a-import-lot-validation-es');

    await confirmRealData(page, true);
    await page.getByRole('button', { name: 'Importar 1 fila lista' }).click();
    await expect(page.getByTestId('data-import-report')).toContainText('Importación completada');

    await page.goto('/products');
    await page.getByPlaceholder('Buscar productos...').fill(importedName);
    const importedRow = page.locator('tbody tr').filter({ hasText: importedName }).first();
    await expect(importedRow).toBeVisible({ timeout: 15_000 });
    await importedRow.getByRole('button', { name: 'Ver detalle' }).click();
    await expect(page.getByTestId('product-details-drawer')).toContainText('Seguimiento de lotes');
    await expect(page.getByTestId('product-details-drawer')).toContainText('Activo');
    await expectNoClientIssues(tracker);
  });

  test('Spanish admin previews and imports a localized launch template', async ({
    page,
  }, testInfo) => {
    const tracker = attachClientIssueTracker(page);
    const suffix = `${testInfo.parallelIndex}-${Date.now()}`;
    const productSku = `E2E-LANZAMIENTO-${suffix}`;
    await loginAs(page, 'admin', { spanish: true });
    await page.goto('/data-import');

    await expect(
      page
        .getByTestId('data-import-page')
        .getByRole('heading', { name: 'Importar datos', level: 1 })
    ).toBeVisible();
    await expect(
      page.getByRole('heading', { name: 'Elija cómo se usará este archivo' })
    ).toBeVisible();
    await expect(page.getByRole('button', { name: /^Productos e inventario/ })).toBeDisabled();
    await chooseRealData(page, true);
    await captureEvidence(page, 'eng-123c-real-mode-rollback-es');
    await expect(page.getByRole('button', { name: 'Descargar plantilla' })).toBeVisible();

    await page.locator('#data-import-file').setInputFiles({
      name: 'productos-lanzamiento.csv',
      mimeType: 'text/csv',
      buffer: Buffer.from(
        [
          'Nombre del producto;SKU;Precio de venta;Costo;Stock de apertura;Stock mínimo;Tasa de impuesto',
          `Café importado ${suffix};${productSku};1.234,50;800,25;2;1;19`,
        ].join('\n')
      ),
    });
    await expect(page.getByLabel(/Nombre del producto/)).toHaveValue('Nombre del producto');
    await expect(page.getByLabel(/Stock de apertura/)).toHaveValue('Stock de apertura');
    await page.getByRole('button', { name: 'Validar y previsualizar' }).click();

    await expect(page.getByTestId('data-import-summary-ready')).toContainText('1');
    await expect(page.getByTestId('data-import-preview-row-2')).toContainText('1234.5');
    await captureEvidence(page, 'eng-123a-import-preview-es');

    await confirmRealData(page, true);
    await page.getByRole('button', { name: 'Importar 1 fila lista' }).click();
    const report = page.getByTestId('data-import-report');
    await expect(report).toContainText('Importación completada');
    await expect(report).toContainText('Productos creados: 1. Registros de stock de apertura: 1.');
    await expect(page.getByTestId('data-import-report-rollback')).toContainText(
      'restaure el respaldo cifrado'
    );
    await expect(page.getByRole('button', { name: 'Importación completada' })).toBeDisabled();
    await captureEvidence(page, 'eng-123a-import-report-es');
    await expectNoClientIssues(tracker);
  });

  test('admin imports customers with row-level validation and verifies persistence', async ({
    page,
  }, testInfo) => {
    const tracker = attachClientIssueTracker(page);
    const suffix = `${testInfo.parallelIndex}-${Date.now()}`;
    const customerName = `E2E Launch Customer ${suffix}`;
    const customerTaxId = `E2E-CUSTOMER-${suffix}`;

    await loginAs(page, 'admin');
    await page.goto('/data-import');
    await chooseRealData(page);
    await page.getByRole('button', { name: /^Customers/ }).click();
    await expect(page.getByTestId('data-import-customers-workflow')).toBeVisible();

    await page.locator('#data-import-file').setInputFiles({
      name: 'launch-customers.csv',
      mimeType: 'text/csv',
      buffer: Buffer.from(
        [
          'Customer name,Tax ID,Email,Phone,City',
          `${customerName},${customerTaxId},customer-${suffix}@example.com,+57 300 000 0000,Bogotá`,
          `Repeated customer,${customerTaxId},duplicate-${suffix}@example.com,,`,
          ',,broken-email,,',
        ].join('\n')
      ),
    });

    await expect(page.getByLabel(/^Name/)).toHaveValue('Customer name');
    await page.getByRole('button', { name: 'Validate and preview' }).click();
    await expect(page.getByTestId('data-import-summary-ready')).toContainText('1');
    await expect(page.getByTestId('data-import-summary-duplicates')).toContainText('1');
    await expect(page.getByTestId('data-import-summary-invalid')).toContainText('1');
    await expect(page.getByTestId('data-import-preview-row-3')).toContainText(
      'Tax ID is repeated in this file'
    );
    await captureEvidence(page, 'eng-123b-customers-preview-en');

    await confirmRealData(page);
    await page.getByRole('button', { name: 'Import 1 ready row' }).click();
    const report = page.getByTestId('data-import-report');
    await expect(report).toContainText('Customers created: 1.');
    await captureEvidence(page, 'eng-123b-customers-report-en');

    await page.goto('/customers');
    await page.getByPlaceholder('Search customers...').fill(customerName);
    await expect(page.getByText(customerName, { exact: true })).toBeVisible({ timeout: 15_000 });
    await expectNoClientIssues(tracker);
  });

  test('Spanish admin validates a city code and imports a supplier', async ({ page }, testInfo) => {
    const tracker = attachClientIssueTracker(page);
    const suffix = `${testInfo.parallelIndex}-${Date.now()}`;
    const providerName = `Proveedor E2E ${suffix}`;

    await loginAs(page, 'admin', { spanish: true });
    await page.goto('/data-import');
    await chooseRealData(page, true);
    await page.getByRole('button', { name: /^Proveedores/ }).click();
    await expect(page.getByTestId('data-import-providers-workflow')).toBeVisible();

    await page.locator('#data-import-file').setInputFiles({
      name: 'proveedores-lanzamiento.csv',
      mimeType: 'text/csv',
      buffer: Buffer.from(
        [
          'Nombre del proveedor;NIT;Correo electrónico;Nombre de contacto;Código de ciudad',
          `${providerName};E2E-PROVIDER-${suffix};proveedor-${suffix}@ejemplo.com;Contacto E2E;`,
          `Proveedor con ciudad desconocida ${suffix};E2E-PROVIDER-CITY-${suffix};ciudad-${suffix}@ejemplo.com;Contacto E2E;UNKNOWN-E2E`,
        ].join('\n')
      ),
    });

    await expect(page.locator('#data-import-map-name')).toHaveValue('Nombre del proveedor');
    await expect(page.getByLabel(/Código de ciudad/)).toHaveValue('Código de ciudad');
    await page.getByRole('button', { name: 'Validar y previsualizar' }).click();
    await expect(page.getByTestId('data-import-summary-ready')).toContainText('1');
    await expect(page.getByTestId('data-import-summary-invalid')).toContainText('1');
    await expect(page.getByTestId('data-import-preview-row-2')).toContainText('E2E-PROVIDER');
    await expect(page.getByTestId('data-import-preview-row-3')).toContainText(
      'El código de ciudad no existe en este negocio'
    );
    await captureEvidence(page, 'eng-123b-providers-preview-es');

    await confirmRealData(page, true);
    await page.getByRole('button', { name: 'Importar 1 fila lista' }).click();
    await expect(page.getByTestId('data-import-report')).toContainText('Proveedores creados: 1.');
    await captureEvidence(page, 'eng-123b-providers-report-es');

    await page.goto('/providers');
    await page.getByPlaceholder('Buscar proveedores...').fill(providerName);
    await expect(page.getByText(providerName, { exact: true })).toBeVisible({ timeout: 15_000 });
    await expectNoClientIssues(tracker);
  });

  test('admin imports a customer opening receivable and verifies the ledger round trip', async ({
    page,
  }, testInfo) => {
    const tracker = attachClientIssueTracker(page);
    const suffix = `${testInfo.parallelIndex}-${Date.now()}`;
    const customerName = `E2E Receivable Customer ${suffix}`;
    const customerTaxId = `E2E-RECEIVABLE-${suffix}`;
    const customerEmail = `receivable-${suffix}@example.com`;
    const receivableCsv = [
      'Tax ID,Email,Opening balance,Note',
      `${customerTaxId},${customerEmail},5432.10,Legacy receivable`,
      `UNKNOWN-${suffix},,100,Must stay invalid`,
    ].join('\n');

    await loginAs(page, 'admin');
    await page.goto('/data-import');
    await chooseRealData(page);
    await page.getByRole('button', { name: /^Customers/ }).click();
    await page.locator('#data-import-file').setInputFiles({
      name: 'receivable-customer.csv',
      mimeType: 'text/csv',
      buffer: Buffer.from(
        `Customer name,Tax ID,Email\n${customerName},${customerTaxId},${customerEmail}`
      ),
    });
    await page.getByRole('button', { name: 'Validate and preview' }).click();
    await expect(page.getByTestId('data-import-summary-ready')).toContainText('1');
    await confirmRealData(page);
    await page.getByRole('button', { name: 'Import 1 ready row' }).click();
    await expect(page.getByTestId('data-import-report')).toContainText('Customers created: 1.');
    await page.getByRole('button', { name: /Dismiss 1 customer imported/ }).click();

    await page.getByRole('button', { name: /^Customer receivables/ }).click();
    await expect(page.getByTestId('data-import-customerBalances-workflow')).toBeVisible();
    await page.locator('#data-import-file').setInputFiles({
      name: 'opening-receivables.csv',
      mimeType: 'text/csv',
      buffer: Buffer.from(receivableCsv),
    });

    await expect(page.getByLabel(/Opening receivable/)).toHaveValue('Opening balance');
    await expect(page.getByLabel(/Tax ID/)).toHaveValue('Tax ID');
    await page.getByRole('button', { name: 'Validate and preview' }).click();
    await expect(page.getByTestId('data-import-summary-ready')).toContainText('1');
    await expect(page.getByTestId('data-import-summary-invalid')).toContainText('1');
    await expect(page.getByTestId('data-import-preview-row-2')).toContainText(customerName);
    await expect(page.getByTestId('data-import-preview-row-3')).toContainText(
      'No active customer matches this identity'
    );
    await captureEvidence(page, 'eng-123d-customer-receivables-preview-en');

    await confirmRealData(page);
    await page.getByRole('button', { name: 'Import 1 ready row' }).click();
    await expect(page.getByTestId('data-import-report')).toContainText(
      '1 opening receivable recorded.'
    );
    await expect(page.getByTestId('data-import-report-imported')).toContainText('1');
    await captureEvidence(page, 'eng-123d-customer-receivables-report-en');

    await page.goto('/customers');
    await page.getByPlaceholder('Search customers...').fill(customerName);
    const customerRow = page.locator('tr', { hasText: customerName }).first();
    await expect(customerRow).toBeVisible({ timeout: 15_000 });
    await customerRow.getByRole('button', { name: 'View account' }).click();
    await expect(page.getByRole('heading', { name: 'Account statement' })).toBeVisible();
    await expect(page.getByTestId('ledger-metric-balance')).toContainText(/5[,.]432/);
    const ledgerTable = page.getByTestId('ledger-rows-table');
    await expect(ledgerTable).toContainText('Adjustment');
    await expect(ledgerTable).toContainText('Legacy receivable');
    await captureEvidence(page, 'eng-123d-customer-ledger-roundtrip-en');

    await ensureLanguage(page, 'es');
    await page.goto('/data-import');
    await expect(
      page
        .getByTestId('data-import-page')
        .getByRole('heading', { name: 'Importar datos', level: 1 })
    ).toBeVisible();
    await chooseRealData(page, true);
    await page.getByRole('button', { name: /^Cartera inicial de clientes/ }).click();
    await page.locator('#data-import-file').setInputFiles({
      name: 'saldos-iniciales.csv',
      mimeType: 'text/csv',
      buffer: Buffer.from(receivableCsv),
    });
    await page.getByRole('button', { name: 'Validar y previsualizar' }).click();
    await expect(page.getByTestId('data-import-summary-duplicates')).toContainText('1');
    await expect(page.getByTestId('data-import-preview-row-2')).toContainText(
      'Este cliente ya tiene movimientos en su estado de cuenta'
    );
    await expect(page.getByTestId('data-import-preview-row-3')).toContainText(
      'Ningún cliente activo coincide con esta identidad'
    );
    await captureEvidence(page, 'eng-123d-customer-receivables-duplicate-es');
    await expectNoClientIssues(tracker);
  });

  test('admin imports reconciled opening cash and a cashier opens that register', async ({
    page,
  }, testInfo) => {
    const tracker = attachClientIssueTracker(page);
    const suffix = `${testInfo.parallelIndex}-${Date.now()}`;
    const scenario = seedCashierWithoutSession(`opening-cash-${suffix}`);
    const targetSite = scenario.sites[0]!;
    const registerName = `E2E Launch Cash ${suffix}`;

    await login(page, {
      email: scenario.admin.email,
      password: scenario.admin.password,
      defaultPath: '/dashboard',
    });
    await page.goto('/data-import');
    await chooseRealData(page);
    await page.getByRole('button', { name: /^Register opening cash/ }).click();
    await expect(page.getByTestId('data-import-openingCash-workflow')).toBeVisible();
    await page.locator('#data-import-file').setInputFiles({
      name: 'opening-cash.csv',
      mimeType: 'text/csv',
      buffer: Buffer.from(
        [
          'Site name,Register name,Opening cash,Denomination counts',
          `${targetSite.name},${registerName},120000,50000:2|20000:1`,
          `${targetSite.name},${registerName.toLocaleLowerCase()},120000,50000:2|20000:1`,
          `Unknown Site ${suffix},Unknown register,20000,20000:1`,
        ].join('\n')
      ),
    });

    await expect(page.getByLabel(/Site name/)).toHaveValue('Site name');
    await expect(page.getByLabel(/Denomination counts/)).toHaveValue('Denomination counts');
    await page.getByRole('button', { name: 'Validate and preview' }).click();
    await expect(page.getByTestId('data-import-summary-ready')).toContainText('1');
    await expect(page.getByTestId('data-import-summary-duplicates')).toContainText('1');
    await expect(page.getByTestId('data-import-summary-invalid')).toContainText('1');
    await expect(page.getByTestId('data-import-preview-row-3')).toContainText(
      'repeated in the file'
    );
    await expect(page.getByTestId('data-import-preview-row-4')).toContainText('No active site');
    await captureEvidence(page, 'eng-123e-opening-cash-preview-en');

    await confirmRealData(page);
    await page.getByRole('button', { name: 'Import 1 ready row' }).click();
    await expect(page.getByTestId('data-import-report')).toContainText(
      '1 reconciled register template imported.'
    );
    await captureEvidence(page, 'eng-123e-opening-cash-report-en');

    await resetSession(page);
    await login(page, {
      email: scenario.cashier.email,
      password: scenario.cashier.password,
      defaultPath: '/sales',
    });
    await page.goto('/sales');
    await switchToSite(page, targetSite.name);
    const assignmentSection = page.getByTestId('checkout-register');
    await assignmentSection.locator('button[aria-haspopup="listbox"]').click();
    await page.getByRole('option', { name: registerName }).click();
    await page.getByRole('button', { name: 'Open cash session' }).first().click();

    const openDialog = page
      .locator('[role="dialog"]')
      .filter({ has: page.getByRole('heading', { name: 'Open cash session' }) })
      .last();
    await expect(openDialog.locator('#cash-session-register')).toHaveValue(registerName);
    await expect(openDialog.locator('#cash-session-opening-float')).toHaveText(/120[.,]000/);
    await expect(openDialog.locator('#cash-session-count-0')).toHaveValue('2');
    await expect(openDialog.locator('#cash-session-count-1')).toHaveValue('1');
    await expect(openDialog.getByRole('button', { name: 'Open session' })).toBeEnabled();
    await captureEvidence(page, 'eng-123e-opening-cash-cashier-roundtrip-en');
    await openDialog.getByRole('button', { name: 'Open session' }).click();
    await expect(openDialog).toBeHidden({ timeout: 15_000 });
    await expect(page.getByText(registerName, { exact: true })).toBeVisible();
    await expectNoClientIssues(tracker);
  });

  test('admin imports a disabled fiscal profile and reviews the canonical company settings', async ({
    page,
  }, testInfo) => {
    const tracker = attachClientIssueTracker(page);
    const suffix = `${testInfo.parallelIndex}-${Date.now()}`;
    const scenario = seedFiscalProfileScenario(`fiscal-profile-${suffix}`);
    // A range starts with the Colombian day, which is behind UTC every evening.
    const now = new Date();
    const validFrom = attendanceDate(now, 'America/Bogota');
    const validUntil = attendanceDate(now, 'America/Bogota', 300);
    const fiscalCsv = [
      'Country code,Tax ID,Regime or activity code,Issue location,Numbering resolution,Resolution date,Numbering prefix,Range from,Range to,Valid from,Valid until,Fiscal environment',
      `CO,900123456-8,,,18764000001234,${validFrom},SETT,1,5000,${validFrom},${validUntil},habilitacion`,
      'MX,XEXX010101000,601,01000,,,,,,,,sandbox',
    ].join('\n');

    await login(page, {
      email: scenario.admin.email,
      password: scenario.admin.password,
      defaultPath: '/company',
    });
    await ensureLanguage(page, 'en');
    await page.goto('/data-import');
    await chooseRealData(page);
    await page.getByRole('button', { name: /^Fiscal profile/ }).click();
    await expect(page.getByTestId('data-import-fiscalProfiles-workflow')).toBeVisible();
    await page.locator('#data-import-file').setInputFiles({
      name: 'fiscal-profile.csv',
      mimeType: 'text/csv',
      buffer: Buffer.from(fiscalCsv),
    });

    await expect(page.getByLabel(/^Country code/)).toHaveValue('Country code');
    await expect(page.getByLabel(/^Issuer tax identifier/)).toHaveValue('Tax ID');
    await expect(page.getByLabel(/^Regime or activity code/)).toHaveValue(
      'Regime or activity code'
    );
    await page.getByRole('button', { name: 'Validate and preview' }).click();
    await expect(page.getByTestId('data-import-summary-ready')).toContainText('1');
    await expect(page.getByTestId('data-import-summary-invalid')).toContainText('1');
    await expect(page.getByTestId('data-import-fiscal-activation-boundary')).toContainText(
      'stay disabled'
    );
    const invalidMxRow = page.getByTestId('data-import-preview-row-3');
    await expect(invalidMxRow).toContainText('601');
    await expect(invalidMxRow).toContainText('does not match the business country');
    await expect(invalidMxRow).not.toContainText('Required value is missing');
    await captureEvidence(page, 'eng-123f-fiscal-profile-preview-en');

    await confirmRealData(page);
    await page.getByRole('button', { name: 'Import 1 ready row' }).click();
    const report = page.getByTestId('data-import-report');
    await expect(report).toContainText('1 fiscal profile imported and left disabled for review.');
    await expect(page.getByTestId('data-import-fiscal-activation-required')).toContainText(
      'Activation is still required'
    );
    await captureEvidence(page, 'eng-123f-fiscal-profile-report-en');

    await page.getByRole('link', { name: /Review fiscal profile/ }).click();
    await expect(page).toHaveURL(/\/company\?tab=fiscal$/);
    await expect(page.getByRole('heading', { name: 'Colombia — DIAN' })).toBeVisible();
    await expect(page.locator('#fiscal-co-nit')).toHaveValue('900123456-8');
    // The range columns land in the numbering table, not in the issuer form.
    await expect(page.locator('#fiscal-co-resolution')).toHaveCount(0);
    const numbering = page.getByTestId('fiscal-co-numbering');
    await expect(numbering).toContainText('SETT 1–5000');
    await expect(numbering).toContainText('Active');
    await expect(page.locator('#fiscal-co-environment')).toHaveValue('habilitacion');
    await expect(page.getByRole('checkbox', { name: 'Enable DIAN issuing' })).not.toBeChecked();
    await captureEvidence(page, 'eng-123f-fiscal-profile-company-roundtrip-en');

    await ensureLanguage(page, 'es');
    await page.goto('/data-import');
    await chooseRealData(page, true);
    await page.getByRole('button', { name: /^Perfil fiscal/ }).click();
    await page.locator('#data-import-file').setInputFiles({
      name: 'perfil-fiscal.csv',
      mimeType: 'text/csv',
      buffer: Buffer.from(fiscalCsv),
    });
    await page.getByRole('button', { name: 'Validar y previsualizar' }).click();
    await expect(page.getByTestId('data-import-summary-duplicates')).toContainText('1');
    await expect(page.getByTestId('data-import-preview-row-2')).toContainText(
      'Este perfil de emisor ya está configurado'
    );
    await captureEvidence(page, 'eng-123f-fiscal-profile-duplicate-es');
    await expectNoClientIssues(tracker);
  });

  test('demo mode validates fixture rows without exposing a commit path', async ({
    page,
  }, testInfo) => {
    const tracker = attachClientIssueTracker(page);
    const suffix = `${testInfo.parallelIndex}-${Date.now()}`;
    const fixtureSku = `E2E-DEMO-${suffix}`;

    await loginAs(page, 'admin');
    await page.goto('/data-import');
    await expect(page.locator('#data-import-file')).toHaveCount(0);
    await expect(page.getByRole('button', { name: /^Products and stock/ })).toBeDisabled();

    const demoMode = page.getByRole('radio', { name: /Demo data/ });
    const realMode = page.getByRole('radio', { name: /Real business data/ });
    await demoMode.focus();
    await page.keyboard.press('ArrowRight');
    await expect(realMode).toBeChecked();
    await page.keyboard.press('ArrowLeft');
    await expect(demoMode).toBeChecked();
    await expect(page.getByTestId('data-import-demo-boundary')).toContainText(
      'Preview-only boundary'
    );
    const sourceFixture = await readFile(
      path.join(
        process.cwd(),
        'apps/web/src/features/data-import/fixtures/alegra-inventory-es-v1.csv'
      )
    );
    await page.locator('#data-import-file').setInputFiles({
      name: 'alegra-inventory-es-v1.csv',
      mimeType: 'text/csv',
      buffer: Buffer.from(sourceFixture.toString('utf8').replace('ALG-001', fixtureSku)),
    });
    await expect(page.getByLabel('Source format')).toHaveValue('alegra-inventory-es-v1');
    await expect(page.getByText('Tested header profile detected')).toBeVisible();
    await expect(page.getByLabel('Unit of measure')).toHaveValue('Unidad de medida');
    await expect(page.getByLabel('Tax name')).toHaveValue('Nombre impuesto');
    await page.getByRole('button', { name: 'Validate and preview' }).click();

    await expect(page.getByTestId('data-import-summary-ready')).toContainText('1');
    await expect(page.getByTestId('data-import-demo-preview-only')).toContainText(
      'no row can be saved'
    );
    await expect(page.getByRole('button', { name: /Import 1 ready row/ })).toHaveCount(0);
    await captureEvidence(page, 'eng-123c-demo-preview-en');

    await page.goto('/products');
    await page.getByPlaceholder('Search products...').fill(fixtureSku);
    await expect(page.getByText(fixtureSku, { exact: true })).toHaveCount(0);
    await expectNoClientIssues(tracker);
  });

  test('el administrador guarda un formato personalizado, lo autodetecta, lo renombra y lo elimina', async ({
    page,
  }, testInfo) => {
    const tracker = attachClientIssueTracker(page);
    const runTag = `${testInfo.parallelIndex}-${Date.now()}`;
    const formatName = `Tienda centro ${runTag}`;
    const renamedFormatName = `Tienda centro v2 ${runTag}`;
    const customHeader = `Precio mayorista ${runTag}`;
    const headersLine = `Artículo;Ref interna;Precio público;${customHeader}`;

    await loginAs(page, 'admin', { spanish: true });
    await page.goto('/data-import');
    await chooseRealData(page, true);

    await page.locator('#data-import-file').setInputFiles({
      name: `custom-a-${runTag}.csv`,
      mimeType: 'text/csv',
      buffer: Buffer.from(
        [headersLine, `Café origen ${runTag};SKU-SAV-${runTag};18500,50;16000,00`].join('\r\n'),
        'utf8'
      ),
    });

    await expect(page.getByTestId('data-import-mapping-warnings')).toContainText(
      'No reconocimos el formato del archivo'
    );
    await page.getByLabel(/^Nombre del producto/).selectOption('Artículo');
    await page.getByLabel(/^SKU/).selectOption('Ref interna');
    await page.getByLabel(/^Precio de venta/).selectOption('Precio público');
    await page.getByLabel(/^Precio 2/).selectOption(customHeader);
    await page.getByLabel('Formato numérico').selectOption('comma');

    await page.getByRole('button', { name: 'Guardar como formato' }).click();
    const saveDialog = page.getByRole('dialog');
    await saveDialog.getByLabel('Nombre del formato').fill(formatName);
    await saveDialog.getByRole('button', { name: 'Guardar formato' }).click();
    await expect(saveDialog).toHaveCount(0);
    await expect(page.getByLabel('Formato de origen')).toContainText(formatName);

    // Start over and upload a second CSV with the same headers -> auto-detect saved format
    await page.getByRole('button', { name: 'Comenzar de nuevo' }).click();
    await page.locator('#data-import-file').setInputFiles({
      name: `custom-b-${runTag}.csv`,
      mimeType: 'text/csv',
      buffer: Buffer.from(
        [headersLine, `Té herbal ${runTag};SKU-SAV2-${runTag};9200,50;8100,00`].join('\r\n'),
        'utf8'
      ),
    });

    await expect(page.getByText('Formato guardado detectado')).toBeVisible();
    await expect(page.getByTestId('data-import-mapping-summary')).toContainText(
      '4 columnas reconocidas'
    );
    await expect(page.getByLabel('Formato numérico')).toHaveValue('comma');
    await page.getByRole('button', { name: 'Validar y previsualizar' }).click();
    await expect(page.getByTestId('data-import-summary-ready')).toContainText('1');
    await expect(page.getByTestId('data-import-preview-row-2')).toContainText('9200.5');

    // Open Saved formats tab, rename, verify persistence across reload, then delete
    await page.getByTestId('data-import-tab-formats').click();
    const formatsPanel = page.getByTestId('saved-import-formats-panel');
    await expect(formatsPanel).toContainText(formatName);
    const formatItem = formatsPanel.locator('li', { hasText: formatName }).first();
    await formatItem.getByRole('button', { name: 'Renombrar' }).click();
    const renameDialog = page.getByRole('dialog');
    await renameDialog.getByLabel('Nombre del formato').fill(renamedFormatName);
    await renameDialog.getByRole('button', { name: 'Guardar' }).click();
    await expect(renameDialog).toHaveCount(0);
    await expect(formatsPanel).toContainText(renamedFormatName);

    await page.reload();
    await page.getByTestId('data-import-tab-formats').click();
    await expect(page.getByTestId('saved-import-formats-panel')).toContainText(renamedFormatName);

    const renamedItem = page
      .getByTestId('saved-import-formats-panel')
      .locator('li', { hasText: renamedFormatName })
      .first();
    await renamedItem.getByRole('button', { name: 'Eliminar' }).click();
    const deleteDialog = page.getByRole('dialog');
    await deleteDialog.getByRole('button', { name: 'Eliminar' }).click();
    await expect(deleteDialog).toHaveCount(0);
    await expect(page.getByTestId('saved-import-formats-panel')).not.toContainText(
      renamedFormatName
    );
    await expectNoClientIssues(tracker);
  });
});
