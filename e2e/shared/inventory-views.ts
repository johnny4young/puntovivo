import { expect, type Page } from '@playwright/test';

/** Inventory groups its views: the group tab comes first, then the view tab inside it. */
const VIEW_GROUPS = {
  stock: 'stock',
  balances: 'stock',
  movements: 'movements',
  entries: 'movements',
  transformations: 'movements',
  controls: 'controlsExpiry',
  expiry: 'controlsExpiry',
} as const;

const VIEW_NAMES = {
  stock: /^(Stock Query|Consulta de stock)$/,
  balances: /^(By Site|Por sede)$/,
  movements: /^(Movements|Movimientos)$/,
  entries: /^(Initial Inventory|Inventario inicial)$/,
  transformations: /^(Transformations|Transformaciones)$/,
  controls: /^(Counts & Restock|Conteos y reposición)$/,
  expiry: /^(Expiry|Vencimientos)$/,
} as const;

export async function openInventoryView(page: Page, view: keyof typeof VIEW_GROUPS) {
  await page.getByTestId(`inventory-group-${VIEW_GROUPS[view]}`).click();
  const tab = page.getByTestId('inventory-subtabs').getByRole('tab', { name: VIEW_NAMES[view] });
  await tab.click();
  await expect(tab).toHaveAttribute('aria-selected', 'true');
}
