/**
 * slice B — Playwright a11y smoke for the top user-facing
 * routes. Each test logs in with the role that owns the route, waits
 * for a canonical heading to confirm the page settled, and runs
 * axe-core on the WCAG 2 A + AA ruleset with a serious-floor — the
 * same contract as the component-test helper in
 * `apps/web/src/test/a11y.ts`. The `ClientIssueTracker` from the
 * shared e2e support layer enforces the existing zero-console-error
 * invariant on top.
 *
 * The catalogue includes the five operational module-gated surfaces
 * (`/touch`, `/kds`, `/customer-display`, `/m`, `/delivery`): the e2e
 * baseline now force-enables their modules (`ensureModulesEnabled` in
 * `e2e/shared/baseline.ts`) so axe can reach each surface. The
 * keyboard-only `/sales` end-to-end is automated separately; the manual
 * VoiceOver / NVDA screen-reader sweep remains external evidence.
 */
import { expect, test, type Page } from '@playwright/test';
import {
  attachClientIssueTracker,
  expectNoClientIssues,
  loginAs,
  resetSession,
  type UserKey,
} from './support/app';
import { runAxeOnPage } from './support/a11y';

interface A11yRoute {
  label: string;
  path: string;
  role: UserKey | 'anon';
  /**
   * A locator that resolves once the page has settled enough for axe
   * to scan a representative DOM. Usually a heading or a primary
   * action button. The locator is awaited with a 15 s timeout before
   * the scan runs.
   */
  settled: (
    page: Page
  ) => ReturnType<Page['locator']> | ReturnType<Page['getByRole']> | ReturnType<Page['getByText']>;
}

const a11yRoutes: readonly A11yRoute[] = [
  {
    label: 'Login',
    path: '/login',
    role: 'anon',
    settled: page => page.getByRole('button', { name: /Enter workspace|Entrar al espacio/i }),
  },
  {
    label: 'Dashboard (admin)',
    path: '/dashboard',
    role: 'admin',
    settled: page => page.getByText(/Sold today|Vendido hoy/i).first(),
  },
  {
    label: 'Sales (cashier)',
    path: '/sales',
    role: 'cashier',
    settled: page => page.getByRole('heading', { name: /Charge summary|Resumen de cobro/i }),
  },
  {
    label: 'Sales (admin)',
    path: '/sales',
    role: 'admin',
    settled: page => page.getByRole('heading', { name: /Charge summary|Resumen de cobro/i }),
  },
  {
    label: 'Inventory (admin)',
    path: '/inventory',
    role: 'admin',
    settled: page => page.getByRole('tab', { name: /Movements|Stock|Existencias/i }).first(),
  },
  {
    label: 'Customers (admin)',
    path: '/customers',
    role: 'admin',
    settled: page => page.getByRole('button', { name: /Add Customer|Agregar cliente/i }),
  },
  {
    label: 'Products (admin)',
    path: '/products',
    role: 'admin',
    settled: page => page.getByRole('button', { name: /Add Product|Agregar producto/i }),
  },
  {
    label: 'Purchases (admin)',
    path: '/purchases',
    role: 'admin',
    settled: page =>
      page.getByRole('tab', { name: /New purchase|Nueva compra|History|Historial/i }).first(),
  },
  {
    label: 'Orders (admin)',
    path: '/orders',
    role: 'admin',
    settled: page =>
      page.getByRole('button', { name: /Create order|Nueva orden|Add product/i }).first(),
  },
  {
    label: 'Supplier accounts (manager)',
    path: '/provider-payables',
    role: 'manager',
    settled: page =>
      page.getByRole('heading', { level: 1, name: /Supplier accounts|Cuentas de proveedores/i }),
  },
  {
    label: 'Quotations (admin)',
    path: '/quotations',
    role: 'admin',
    settled: page => page.getByRole('button', { name: /New quotation|Nueva cotización/i }),
  },
  {
    label: 'Promotions (admin)',
    path: '/promotions',
    role: 'admin',
    settled: page => page.getByRole('button', { name: /Create promotion|Crear promoción/i }),
  },
  {
    label: 'Company (admin)',
    path: '/company',
    role: 'admin',
    // The page renders its title as an `<h1>` with `company.title` —
    // this is stable across tabs / sub-cards. (The previous selector
    // looked for an `<h2>` "Logo Library" inside one specific card,
    // which no longer matches the post- tabbed layout.)
    settled: page =>
      page.getByRole('main').getByRole('heading', { level: 1, name: /^Company$|^Empresa$/i }),
  },
  {
    label: 'Data import (admin)',
    path: '/data-import',
    role: 'admin',
    settled: page =>
      page
        .getByRole('main')
        .getByRole('heading', { level: 1, name: /Import data|Importar datos/i }),
  },
  {
    label: 'Audit log (admin)',
    path: '/audit-logs',
    role: 'admin',
    settled: page => page.getByText(/Recent audit events|Eventos recientes/i),
  },
  {
    label: 'Day close (admin)',
    path: '/day-close',
    role: 'admin',
    settled: page => page.getByTestId('day-close-sales-section'),
  },
  {
    label: 'Operations (admin)',
    path: '/operations',
    role: 'admin',
    settled: page =>
      page
        .getByRole('heading', { name: /Needs attention|Qué necesita atención|System support/i })
        .first(),
  },
  {
    label: 'Profitability (admin)',
    path: '/profitability',
    role: 'admin',
    settled: page =>
      page.getByRole('heading', { level: 1, name: /Profitability|Rentabilidad/i }).first(),
  },
  {
    label: 'Negative balances (admin)',
    path: '/negative-balances',
    role: 'admin',
    settled: page => page.getByTestId('negative-balances-summary'),
  },
  {
    label: 'Receipt templates (admin)',
    path: '/receipt-templates',
    role: 'admin',
    settled: page =>
      page
        .getByRole('button', {
          name: /New template|Nueva plantilla|Create template|Crear plantilla/i,
        })
        .first(),
  },
  {
    label: 'Company — General (admin)',
    path: '/company?tab=general',
    role: 'admin',
    // The lazy discount card mounts last, so axe also covers pricing and cash close.
    settled: page =>
      page.getByText(/Radar preview updates on save|El radar se actualiza al guardar/i),
  },
  {
    label: 'Company — Fiscal (admin)',
    path: '/company?tab=fiscal',
    role: 'admin',
    settled: page => page.getByRole('region', { name: /Fiscal/i }),
  },
  {
    label: 'Company — Data & Sync (admin)',
    path: '/company?tab=data',
    role: 'admin',
    settled: page =>
      page.getByRole('heading', { name: /Sync center|Centro de sincronización/i }).first(),
  },
  {
    label: 'Company — Controls (admin)',
    path: '/company?tab=controls',
    role: 'admin',
    settled: page =>
      page.getByRole('heading', { name: /Password policy|Política de contraseñas/i }).first(),
  },
  {
    label: 'Company — AI (admin)',
    path: '/company?tab=ai',
    role: 'admin',
    settled: page =>
      page.getByRole('heading', { name: /AI settings|Configuración de IA/i }).first(),
  },
  // Module-gated surfaces. The e2e baseline force-enables
  // their modules (see `ensureModulesEnabled` in `e2e/shared/baseline.ts`)
  // so `SurfaceShellRoute` renders them instead of redirecting to
  // `/dashboard`. Admin reaches all of them (admin ∈ salesRoles and
  // managerOrAdminRoles). Each `settled` locator uses the surface root
  // `data-testid`, which is locale-agnostic and present across the
  // empty / loading / error states the retail seed produces.
  {
    label: 'Touch POS (admin)',
    path: '/touch',
    role: 'admin',
    settled: page => page.getByTestId('pos-touch-page'),
  },
  {
    label: 'Kitchen display (admin)',
    path: '/kds',
    role: 'admin',
    // The board now owns its empty state. Require one settled board rather
    // than matching both its container and the nested empty-state element.
    settled: page =>
      page.getByTestId('kds-board').filter({
        has: page.locator('[data-testid="kds-empty-state"], [data-testid="kds-order-card"]'),
      }),
  },
  {
    label: 'Customer display (admin)',
    path: '/customer-display',
    role: 'admin',
    settled: page => page.getByTestId('customer-display-shell'),
  },
  {
    label: 'Mobile waiter (admin)',
    path: '/m',
    role: 'admin',
    settled: page => page.getByTestId('voice-ordering-screen'),
  },
  {
    label: 'Delivery (admin)',
    path: '/delivery',
    role: 'admin',
    settled: page => page.getByTestId('delivery-page'),
  },
];

const darkModeA11yPaths = new Set([
  '/dashboard',
  '/sales',
  '/operations',
  '/profitability',
  '/negative-balances',
  '/company?tab=fiscal',
  '/company?tab=data',
  '/audit-logs',
]);

async function assertGlyphTileContrast(page: Page): Promise<void> {
  const failures = await page.evaluate(() => {
    const canvas = document.createElement('canvas');
    canvas.width = 1;
    canvas.height = 1;
    const ctx = canvas.getContext('2d', { willReadFrequently: true });
    const parseColor = (cssColor: string) => {
      if (!ctx || !cssColor || cssColor === 'transparent') return { r: 0, g: 0, b: 0, a: 0 };
      ctx.clearRect(0, 0, 1, 1);
      ctx.fillStyle = 'rgba(0,0,0,0)';
      ctx.fillStyle = cssColor;
      ctx.fillRect(0, 0, 1, 1);
      const d = ctx.getImageData(0, 0, 1, 1).data;
      return { r: d[0]!, g: d[1]!, b: d[2]!, a: d[3]! / 255 };
    };
    const composite = (
      fg: { r: number; g: number; b: number; a: number },
      bg: { r: number; g: number; b: number; a: number }
    ) => ({
      r: fg.r * fg.a + bg.r * (1 - fg.a),
      g: fg.g * fg.a + bg.g * (1 - fg.a),
      b: fg.b * fg.a + bg.b * (1 - fg.a),
      a: 1,
    });
    const relLum = (c: { r: number; g: number; b: number }) => {
      const toLin = (v: number) => {
        const s = v / 255;
        return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
      };
      return 0.2126 * toLin(c.r) + 0.7152 * toLin(c.g) + 0.0722 * toLin(c.b);
    };
    const effectiveBg = (el: Element) => {
      const stack: Array<{ r: number; g: number; b: number; a: number }> = [];
      let cur: Element | null = el;
      while (cur) {
        const bg = parseColor(getComputedStyle(cur).backgroundColor);
        if (bg.a > 0) stack.push(bg);
        cur = cur.parentElement;
      }
      let out = document.documentElement.classList.contains('dark')
        ? { r: 20, g: 26, b: 38, a: 1 }
        : { r: 245, g: 247, b: 250, a: 1 };
      for (let i = stack.length - 1; i >= 0; i -= 1) {
        out = composite(stack[i]!, out);
      }
      return out;
    };

    const issues: string[] = [];
    for (const el of document.querySelectorAll('.pv-gt, .glyph-tile')) {
      const rect = el.getBoundingClientRect();
      if (rect.width < 8 || rect.height < 8) continue;
      const st = getComputedStyle(el);
      if (st.display === 'none' || st.visibility === 'hidden' || parseFloat(st.opacity) < 0.2) {
        continue;
      }
      const bg = effectiveBg(el);
      const fg = composite(parseColor(st.color), bg);
      const l1 = relLum(fg);
      const l2 = relLum(bg);
      const ratio = (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
      // WCAG 2.1 non-text graphical object contrast floor is 3.0:1.
      if (ratio < 2.95) {
        issues.push(
          `${el.className} contrast=${ratio.toFixed(2)}:1 (fg=${st.color}, bg=${st.backgroundColor})`
        );
      }
    }
    return issues;
  });
  expect(failures, 'icon glyph tiles must meet WCAG 3:1 non-text contrast').toEqual([]);
}

test.describe('a11y smoke (WCAG 2 AA, serious-floor)', () => {
  for (const route of a11yRoutes) {
    test(`${route.label} has no serious axe violations`, async ({ page }) => {
      const tracker = attachClientIssueTracker(page);

      if (route.role === 'anon') {
        await resetSession(page);
        await page.goto(route.path);
      } else {
        await loginAs(page, route.role);
        if (!page.url().endsWith(route.path)) {
          await page.goto(route.path);
        }
      }

      await expect(route.settled(page)).toBeVisible({ timeout: 15_000 });

      await runAxeOnPage(page);

      await expectNoClientIssues(tracker);
    });
  }
});

test.describe('a11y smoke — dark mode (WCAG 2 AA + icon tile contrast)', () => {
  for (const route of a11yRoutes.filter(
    entry => entry.role === 'admin' && darkModeA11yPaths.has(entry.path)
  )) {
    test(`${route.label} has no serious dark-mode axe or icon-tile contrast violations`, async ({
      page,
    }) => {
      const tracker = attachClientIssueTracker(page);

      await loginAs(page, 'admin');
      await page.evaluate(() => {
        window.localStorage.setItem('puntovivo-theme-preference', 'dark');
        document.documentElement.classList.add('dark');
        document.documentElement.style.colorScheme = 'dark';
      });
      await page.goto(route.path);

      await expect(route.settled(page)).toBeVisible({ timeout: 15_000 });
      await expect
        .poll(() => page.evaluate(() => document.documentElement.classList.contains('dark')))
        .toBe(true);

      await runAxeOnPage(page);
      await assertGlyphTileContrast(page);
      await expectNoClientIssues(tracker);
    });
  }
});
