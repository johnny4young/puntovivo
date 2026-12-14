/**
 * Receivables reports sub-router (`reports.receivables.*`). Read-only and
 * manager + admin gated, like the customer ledger it reads.
 *
 * @module trpc/routers/reports/receivables
 */

import { router } from '../../init.js';
import { managerOrAdminProcedure } from '../../middleware/roles.js';
import { assertNotPairedDeviceForTenantWideAction } from '../../middleware/tenantSite.js';
import { negativeBalancesInput } from '../../schemas/reports.js';
import { listNegativeCustomerBalances } from '../../../services/reports/negative-balances.js';

export const receivablesReportsRouter = router({
  negativeBalances: managerOrAdminProcedure.input(negativeBalancesInput).query(({ ctx, input }) => {
    assertNotPairedDeviceForTenantWideAction(ctx);
    return listNegativeCustomerBalances(ctx.db, ctx.tenantId, input.limit);
  }),
});

export type ReceivablesReportsRouter = typeof receivablesReportsRouter;
