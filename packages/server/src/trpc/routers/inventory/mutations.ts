/**
 * Thin tRPC adapters for inventory stock mutations.
 *
 * Transactional orchestration lives in `application/inventory/`; this module
 * owns only role/input middleware.
 *
 * @module trpc/routers/inventory/mutations
 */
import {
  approveInventoryCount,
  adjustInventoryStock,
  cancelInventoryCount,
  createInventoryCount,
  createInventoryMovement,
  recordInventoryEntry,
  rejectInventoryCount,
  saveInventoryCount,
  submitInventoryCount,
} from '../../../application/inventory/index.js';
import { asCriticalCommandContext } from '../../middleware/commandEnvelope.js';
import { criticalCommandManagerOrAdminProcedure } from '../../middleware/criticalCommand.js';
import { managerOrAdminProcedure } from '../../middleware/roles.js';
import {
  adjustStockInput,
  approveInventoryCountInput,
  cancelInventoryCountInput,
  createInventoryCountInput,
  createMovementInput,
  recordEntryInput,
  rejectInventoryCountInput,
  saveInventoryCountInput,
  submitInventoryCountInput,
} from '../../schemas/inventory.js';

export const inventoryMutationProcedures = {
  createCountSession: criticalCommandManagerOrAdminProcedure
    .input(createInventoryCountInput)
    .mutation(({ ctx, input }) => createInventoryCount(asCriticalCommandContext(ctx), input)),

  saveCountSession: criticalCommandManagerOrAdminProcedure
    .input(saveInventoryCountInput)
    .mutation(({ ctx, input }) => saveInventoryCount(asCriticalCommandContext(ctx), input)),

  submitCountSession: criticalCommandManagerOrAdminProcedure
    .input(submitInventoryCountInput)
    .mutation(({ ctx, input }) => submitInventoryCount(asCriticalCommandContext(ctx), input)),

  approveCountSession: criticalCommandManagerOrAdminProcedure
    .input(approveInventoryCountInput)
    .mutation(({ ctx, input }) => approveInventoryCount(asCriticalCommandContext(ctx), input)),

  rejectCountSession: criticalCommandManagerOrAdminProcedure
    .input(rejectInventoryCountInput)
    .mutation(({ ctx, input }) => rejectInventoryCount(asCriticalCommandContext(ctx), input)),

  cancelCountSession: criticalCommandManagerOrAdminProcedure
    .input(cancelInventoryCountInput)
    .mutation(({ ctx, input }) => cancelInventoryCount(asCriticalCommandContext(ctx), input)),

  recordEntry: managerOrAdminProcedure
    .input(recordEntryInput)
    .mutation(({ ctx, input }) => recordInventoryEntry({ ...ctx, user: ctx.user! }, input)),

  createMovement: criticalCommandManagerOrAdminProcedure
    .input(createMovementInput)
    .mutation(({ ctx, input }) => createInventoryMovement(asCriticalCommandContext(ctx), input)),

  adjustStock: criticalCommandManagerOrAdminProcedure
    .input(adjustStockInput)
    .mutation(({ ctx, input }) => adjustInventoryStock(asCriticalCommandContext(ctx), input)),
};
