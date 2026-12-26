/** -123b — Admin-only launch-migration workbench transport. */
import {
  commitLaunchCustomerBalanceImport,
  commitLaunchCustomerImport,
  commitLaunchProductImport,
  commitLaunchProviderImport,
  commitLaunchOpeningCashImport,
  previewLaunchCustomerBalanceImport,
  previewLaunchCustomerImport,
  previewLaunchProductImport,
  previewLaunchProviderImport,
  previewLaunchOpeningCashImport,
  commitLaunchFiscalProfileImport,
  createProductImportFormat,
  deleteProductImportFormat,
  listProductImportFormats,
  previewLaunchFiscalProfileImport,
  updateProductImportFormat,
} from '../../application/launch-migration/index.js';
import { router } from '../init.js';
import { adminProcedure } from '../middleware/roles.js';
import {
  commitLaunchCustomerBalanceImportInput,
  commitLaunchCustomerImportInput,
  commitLaunchProductImportInput,
  commitLaunchProviderImportInput,
  commitLaunchOpeningCashImportInput,
  previewLaunchCustomerBalanceImportInput,
  previewLaunchCustomerImportInput,
  previewLaunchProductImportInput,
  previewLaunchProviderImportInput,
  previewLaunchOpeningCashImportInput,
  commitLaunchFiscalProfileImportInput,
  createProductImportFormatInput,
  deleteProductImportFormatInput,
  previewLaunchFiscalProfileImportInput,
  updateProductImportFormatInput,
} from '../schemas/launchMigration.js';

export const launchMigrationRouter = router({
  previewProducts: adminProcedure
    .input(previewLaunchProductImportInput)
    .mutation(({ ctx, input }) => previewLaunchProductImport({ ...ctx, user: ctx.user! }, input)),
  importProducts: adminProcedure
    .input(commitLaunchProductImportInput)
    .mutation(({ ctx, input }) => commitLaunchProductImport({ ...ctx, user: ctx.user! }, input)),
  previewCustomers: adminProcedure
    .input(previewLaunchCustomerImportInput)
    .mutation(({ ctx, input }) => previewLaunchCustomerImport({ ...ctx, user: ctx.user! }, input)),
  importCustomers: adminProcedure
    .input(commitLaunchCustomerImportInput)
    .mutation(({ ctx, input }) => commitLaunchCustomerImport({ ...ctx, user: ctx.user! }, input)),
  previewProviders: adminProcedure
    .input(previewLaunchProviderImportInput)
    .mutation(({ ctx, input }) => previewLaunchProviderImport({ ...ctx, user: ctx.user! }, input)),
  importProviders: adminProcedure
    .input(commitLaunchProviderImportInput)
    .mutation(({ ctx, input }) => commitLaunchProviderImport({ ...ctx, user: ctx.user! }, input)),
  previewCustomerBalances: adminProcedure
    .input(previewLaunchCustomerBalanceImportInput)
    .mutation(({ ctx, input }) =>
      previewLaunchCustomerBalanceImport({ ...ctx, user: ctx.user! }, input)
    ),
  importCustomerBalances: adminProcedure
    .input(commitLaunchCustomerBalanceImportInput)
    .mutation(({ ctx, input }) =>
      commitLaunchCustomerBalanceImport({ ...ctx, user: ctx.user! }, input)
    ),
  previewOpeningCash: adminProcedure
    .input(previewLaunchOpeningCashImportInput)
    .mutation(({ ctx, input }) =>
      previewLaunchOpeningCashImport({ ...ctx, user: ctx.user! }, input)
    ),
  importOpeningCash: adminProcedure
    .input(commitLaunchOpeningCashImportInput)
    .mutation(({ ctx, input }) =>
      commitLaunchOpeningCashImport({ ...ctx, user: ctx.user! }, input)
    ),
  previewFiscalProfiles: adminProcedure
    .input(previewLaunchFiscalProfileImportInput)
    .mutation(({ ctx, input }) =>
      previewLaunchFiscalProfileImport({ ...ctx, user: ctx.user! }, input)
    ),
  importFiscalProfiles: adminProcedure
    .input(commitLaunchFiscalProfileImportInput)
    .mutation(({ ctx, input }) =>
      commitLaunchFiscalProfileImport({ ...ctx, user: ctx.user! }, input)
    ),
  listProductImportFormats: adminProcedure.query(({ ctx }) =>
    listProductImportFormats({ ...ctx, user: ctx.user! })
  ),
  createProductImportFormat: adminProcedure
    .input(createProductImportFormatInput)
    .mutation(({ ctx, input }) => createProductImportFormat({ ...ctx, user: ctx.user! }, input)),
  updateProductImportFormat: adminProcedure
    .input(updateProductImportFormatInput)
    .mutation(({ ctx, input }) => updateProductImportFormat({ ...ctx, user: ctx.user! }, input)),
  deleteProductImportFormat: adminProcedure
    .input(deleteProductImportFormatInput)
    .mutation(({ ctx, input }) => deleteProductImportFormat({ ...ctx, user: ctx.user! }, input)),
});
