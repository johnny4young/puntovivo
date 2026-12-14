/** A till of a business with several sites enters only after it is paired with one. */

import { mkdir } from 'node:fs/promises';
import path from 'node:path';
import Database from 'better-sqlite3';
import { expect, test, type Page } from '@playwright/test';
import { ensureLanguage, login } from './support/app';
import { seedIsolatedSaleScenario } from './support/db';

const COPY = {
  es: {
    enter: 'Entrar al espacio de trabajo',
    code: 'Código de emparejamiento',
    refused: 'Escriba el código de emparejamiento de su sede.',
    unpaired: 'Sin emparejar',
  },
  en: {
    enter: 'Enter workspace',
    code: 'Pairing code',
    refused: 'Enter the pairing code for your site.',
    unpaired: 'Not paired',
  },
} as const;

async function captureEvidence(page: Page, name: string) {
  const auditDir = process.env.PUNTOVIVO_AUDIT_DIR;
  if (!auditDir) return;
  await mkdir(auditDir, { recursive: true });
  await page.screenshot({ animations: 'disabled', path: path.join(auditDir, `${name}.png`) });
}

function withDatabase<T>(run: (db: Database.Database) => T): T {
  const db = new Database(path.resolve(process.cwd(), 'packages/server/data/local.db'), {
    timeout: 15_000,
  });
  try {
    return run(db);
  } finally {
    db.close();
  }
}

for (const language of ['es', 'en'] as const) {
  test(`a cashier pairs the till with a one-time code (${language})`, async ({
    browser,
  }, testInfo) => {
    const copy = COPY[language];
    const scenario = seedIsolatedSaleScenario(
      `pairing-${language}-${testInfo.parallelIndex}-${Date.now()}`
    );
    const oldTillId = `e2e_till_${language}_${Date.now()}`;
    withDatabase(db => {
      const now = new Date().toISOString();
      db.prepare(
        `insert into sites (id, tenant_id, company_id, name, is_active, created_at, updated_at)
         select id || '_north', tenant_id, company_id, 'Norte', 1, ?, ? from sites where id = ?`
      ).run(now, now, scenario.sites[0]!.id);
      db.prepare(
        `insert into devices (id, tenant_id, kind, name, registered_by_user_id, authority_role, is_active, last_seen_at, created_at, updated_at)
         values (?, ?, 'hub_client', 'Caja 1', ?, 'hub_client', 1, ?, ?, ?)`
      ).run(oldTillId, scenario.tenantId, scenario.admin.id, now, now, now);
    });

    const adminPage = await (await browser.newContext()).newPage();
    await login(adminPage, { ...scenario.admin, defaultPath: '/company' });
    await ensureLanguage(adminPage, language);
    await adminPage.goto('/operations?tab=authority');
    await expect(adminPage.getByText(copy.unpaired, { exact: true })).toHaveCount(1);
    const created = adminPage.waitForResponse(
      response => response.url().includes('authority.createPairingCode') && response.ok()
    );
    const siteId = scenario.sites[0]!.id;
    await adminPage.locator('select').first().selectOption(siteId);
    await adminPage.getByTestId('authority-create-pairing-code').click();
    await created;
    const codeText = adminPage.getByText(/^[A-Z0-9]{4}-[A-Z0-9]{4}$/).first();
    const code = (await codeText.textContent())!;
    await adminPage.getByText(copy.unpaired, { exact: true }).scrollIntoViewIfNeeded();
    await captureEvidence(adminPage, `pairing-panel-${language}`);

    const context = await browser.newContext();
    await context.addInitScript(
      value => window.localStorage.setItem('puntovivo-language-preference', value),
      language
    );
    const till = await context.newPage();
    // The packaged client registers as a hub client; the browser build cannot.
    await till.route('**/auth.registerDevice**', route =>
      route.continue({
        postData: route.request().postData()!.replace('"kind":"web"', '"kind":"hub_client"'),
      })
    );
    await till.goto('/login');
    await till.locator('#email').fill(scenario.cashier.email);
    await till.locator('#password').fill(scenario.cashier.password);
    await expect(till.getByLabel(copy.code)).toHaveCount(0);
    const enter = till.getByRole('button', { name: copy.enter });
    await enter.click();
    await expect(till.getByRole('alert')).toContainText(copy.refused);
    await captureEvidence(till, `pairing-login-${language}`);

    await till.getByLabel(copy.code).fill('AAAA-AAAA');
    await enter.click();
    await expect(till.getByRole('alert')).not.toContainText(copy.refused);
    await expect(till).toHaveURL(/\/login/);

    await till.getByLabel(copy.code).fill(code.toLowerCase());
    await enter.click();
    await expect(till).toHaveURL(/\/sales/);
    const paired = withDatabase(db =>
      db
        .prepare(
          `select paired_site_id as siteId from devices
           where tenant_id = ? and kind = 'hub_client' and id <> ?`
        )
        .all(scenario.tenantId, oldTillId)
    );
    expect(paired).toEqual([{ siteId }]);
  });
}
