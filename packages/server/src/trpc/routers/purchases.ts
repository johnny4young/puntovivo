/**
 * Purchases tRPC Router.
 *
 * the purchase business logic (create / receive-from-order /
 * return / void + the OCR draft helper, resolvers, and read model) was
 * extracted into the `application/purchases/` use-case layer during the
 * megafile decomposition (mirroring `application/sales/`). This router is now
 * thin: it keeps the `list` read inline and delegates each mutation to its
 * use-case, adapting the tRPC context to the minimal `PurchaseContext`.
 *
 * @module trpc/routers/purchases
 */
import { and, desc, eq, gte, inArray, isNotNull, isNull, lte, not, sql } from 'drizzle-orm';
import { router } from '../init.js';
import { managerOrAdminProcedure } from '../middleware/roles.js';
import {
  criticalCommandAdminProcedure,
  criticalCommandManagerOrAdminProcedure,
} from '../middleware/criticalCommand.js';
import { asCriticalCommandContext } from '../middleware/commandEnvelope.js';
import { roundMoney } from '../../lib/money.js';
import {
  fiscalDocuments,
  fiscalEmissionIntents,
  orders,
  providers,
  purchaseReturns,
  purchases,
  sites,
  users,
} from '../../db/schema.js';
import {
  attachPurchaseDocumentInput,
  createPurchaseFromOrderInput,
  createPurchaseInput,
  getPurchaseDocumentInput,
  getPurchaseInput,
  listPurchasesInput,
  parseSupplierXmlInput,
  purchaseSupportDocumentInput,
  returnPurchaseInput,
  setPurchaseDocumentInput,
  voidPurchaseInput,
} from '../schemas/purchases.js';
import {
  attachPurchaseDocument,
  createPurchase,
  createPurchaseFromOrder,
  emitSupportDocument,
  getPurchaseDocument,
  getPurchaseFiscalSummaryMap,
  getPurchaseRecord,
  getSupplierXml,
  parseSupplierXmlForTenant,
  querySupportDocumentStatus,
  refreshSupportDocumentStatus,
  returnPurchase,
  setPurchaseDocument,
  voidPurchase,
  type CriticalPurchaseContext,
} from '../../application/purchases/index.js';

export const purchasesRouter = router({
  list: managerOrAdminProcedure.input(listPurchasesInput).query(async ({ ctx, input }) => {
    const { page, perPage, providerId, status, fiscalStatus, fromDate, toDate } = input;
    const offset = (page - 1) * perPage;
    const conditions = [eq(purchases.tenantId, ctx.tenantId)];
    if (ctx.pairedSiteId) conditions.push(eq(purchases.siteId, ctx.pairedSiteId));

    if (providerId) conditions.push(eq(purchases.providerId, providerId));
    if (status) conditions.push(eq(purchases.status, status));
    if (fromDate) conditions.push(gte(purchases.createdAt, fromDate));
    if (toDate) conditions.push(lte(purchases.createdAt, toDate));
    if (fiscalStatus === 'xml_received') {
      conditions.push(isNotNull(purchases.supplierCufe));
    } else if (fiscalStatus === 'dse_accepted') {
      conditions.push(
        sql`EXISTS (SELECT 1 FROM ${fiscalDocuments} fd WHERE fd.tenant_id = ${ctx.tenantId} AND fd.purchase_id = ${purchases.id} AND fd.kind = 'DSE' AND fd.status = 'accepted')`
      );
    } else if (fiscalStatus === 'dse_rejected') {
      conditions.push(
        sql`EXISTS (SELECT 1 FROM ${fiscalDocuments} fd WHERE fd.tenant_id = ${ctx.tenantId} AND fd.purchase_id = ${purchases.id} AND fd.kind = 'DSE' AND fd.status = 'rejected')`
      );
    } else if (fiscalStatus === 'dse_pending') {
      conditions.push(
        sql`(EXISTS (SELECT 1 FROM ${fiscalDocuments} fd WHERE fd.tenant_id = ${ctx.tenantId} AND fd.purchase_id = ${purchases.id} AND fd.kind = 'DSE' AND fd.status IN ('pending', 'sent', 'contingency', 'notified_correction', 'partial_send')) OR EXISTS (SELECT 1 FROM ${fiscalEmissionIntents} fi WHERE fi.tenant_id = ${ctx.tenantId} AND fi.purchase_id = ${purchases.id} AND fi.kind = 'DSE' AND fi.status != 'materialized'))`
      );
    } else if (fiscalStatus === 'none') {
      conditions.push(
        isNull(purchases.supplierCufe),
        not(
          sql`EXISTS (SELECT 1 FROM ${fiscalDocuments} fd WHERE fd.tenant_id = ${ctx.tenantId} AND fd.purchase_id = ${purchases.id} AND fd.kind = 'DSE')`
        ),
        not(
          sql`EXISTS (SELECT 1 FROM ${fiscalEmissionIntents} fi WHERE fi.tenant_id = ${ctx.tenantId} AND fi.purchase_id = ${purchases.id} AND fi.kind = 'DSE')`
        )
      );
    }

    const where = and(...conditions);

    const [items, countResult] = await Promise.all([
      ctx.db
        .select({
          id: purchases.id,
          tenantId: purchases.tenantId,
          purchaseNumber: purchases.purchaseNumber,
          providerId: purchases.providerId,
          providerName: providers.name,
          providerIsElectronicInvoicer: providers.isElectronicInvoicer,
          orderId: purchases.orderId,
          sourceOrderNumber: orders.orderNumber,
          siteId: purchases.siteId,
          siteName: sites.name,
          status: purchases.status,
          subtotal: purchases.subtotal,
          total: purchases.total,
          notes: purchases.notes,
          supplierCufe: purchases.supplierCufe,
          createdBy: purchases.createdBy,
          syncStatus: purchases.syncStatus,
          syncVersion: purchases.syncVersion,
          createdAt: purchases.createdAt,
          updatedAt: purchases.updatedAt,
        })
        .from(purchases)
        .innerJoin(
          providers,
          and(eq(purchases.providerId, providers.id), eq(providers.tenantId, ctx.tenantId))
        )
        .leftJoin(orders, and(eq(purchases.orderId, orders.id), eq(orders.tenantId, ctx.tenantId)))
        .innerJoin(sites, and(eq(purchases.siteId, sites.id), eq(sites.tenantId, ctx.tenantId)))
        .where(where)
        .orderBy(desc(purchases.createdAt))
        .limit(perPage)
        .offset(offset)
        .all(),
      ctx.db
        .select({ count: sql<number>`count(*)` })
        .from(purchases)
        .where(where)
        .get(),
    ]);

    const purchaseIds = items.map(item => item.id);
    const returnRows = purchaseIds.length
      ? await ctx.db
          .select({
            purchaseId: purchaseReturns.purchaseId,
            returnAmount: purchaseReturns.returnAmount,
            reason: purchaseReturns.reason,
            createdByName: users.name,
            createdAt: purchaseReturns.createdAt,
          })
          .from(purchaseReturns)
          .leftJoin(
            users,
            and(eq(purchaseReturns.createdBy, users.id), eq(users.tenantId, ctx.tenantId))
          )
          .where(
            and(
              eq(purchaseReturns.tenantId, ctx.tenantId),
              inArray(purchaseReturns.purchaseId, purchaseIds)
            )
          )
          .orderBy(desc(purchaseReturns.createdAt))
          .all()
      : [];

    const returnSummaryByPurchaseId = new Map<
      string,
      {
        returnedAmount: number;
        returnedAt: string | null;
        latestReturnReason: string | null;
        latestReturnCreatedByName: string | null;
        returnCount: number;
      }
    >();

    for (const returnRow of returnRows) {
      const currentSummary = returnSummaryByPurchaseId.get(returnRow.purchaseId);
      if (currentSummary) {
        currentSummary.returnedAmount = roundMoney(
          currentSummary.returnedAmount + returnRow.returnAmount
        );
        currentSummary.returnCount += 1;
        continue;
      }

      returnSummaryByPurchaseId.set(returnRow.purchaseId, {
        returnedAmount: returnRow.returnAmount,
        returnedAt: returnRow.createdAt,
        latestReturnReason: returnRow.reason ?? null,
        latestReturnCreatedByName: returnRow.createdByName ?? null,
        returnCount: 1,
      });
    }

    const totalItems = countResult?.count ?? 0;
    const fiscalSummaryByPurchaseId = getPurchaseFiscalSummaryMap(
      ctx.db,
      ctx.tenantId,
      items.map(item => ({
        id: item.id,
        supplierCufe: item.supplierCufe ?? null,
        providerIsElectronicInvoicer: item.providerIsElectronicInvoicer ?? null,
      }))
    );

    return {
      items: items.map(item => ({
        ...item,
        fiscalSummary: fiscalSummaryByPurchaseId.get(item.id)!,
        returnedAmount: returnSummaryByPurchaseId.get(item.id)?.returnedAmount ?? 0,
        returnedAt: returnSummaryByPurchaseId.get(item.id)?.returnedAt ?? null,
        latestReturnReason: returnSummaryByPurchaseId.get(item.id)?.latestReturnReason ?? null,
        latestReturnCreatedByName:
          returnSummaryByPurchaseId.get(item.id)?.latestReturnCreatedByName ?? null,
        returnCount: returnSummaryByPurchaseId.get(item.id)?.returnCount ?? 0,
      })),
      page,
      perPage,
      totalItems,
      totalPages: Math.ceil(totalItems / perPage),
    };
  }),

  getById: managerOrAdminProcedure.input(getPurchaseInput).query(async ({ ctx, input }) => {
    return getPurchaseRecord(ctx.db, ctx.tenantId, input.id);
  }),

  setDocument: managerOrAdminProcedure
    .input(setPurchaseDocumentInput)
    .mutation(async ({ ctx, input }) => {
      return setPurchaseDocument({ db: ctx.db, tenantId: ctx.tenantId, user: ctx.user! }, input);
    }),

  attachDocument: managerOrAdminProcedure
    .input(attachPurchaseDocumentInput)
    .mutation(async ({ ctx, input }) => {
      return attachPurchaseDocument({ db: ctx.db, tenantId: ctx.tenantId, user: ctx.user! }, input);
    }),

  getDocument: managerOrAdminProcedure
    .input(getPurchaseDocumentInput)
    .query(async ({ ctx, input }) => {
      return getPurchaseDocument({ db: ctx.db, tenantId: ctx.tenantId, user: ctx.user! }, input);
    }),

  emitSupportDocument: criticalCommandManagerOrAdminProcedure
    .input(purchaseSupportDocumentInput)
    .mutation(async ({ ctx, input }) => {
      const critical = asCriticalCommandContext(ctx);
      const purchaseCtx: CriticalPurchaseContext = {
        db: critical.db,
        tenantId: critical.tenantId,
        siteId: critical.siteId,
        user: { id: critical.user.id, role: critical.user.role },
        envelope: critical.envelope,
        deviceId: critical.deviceId,
        completeInTransaction: critical.completeInTransaction,
      };
      return emitSupportDocument(purchaseCtx, input);
    }),

  querySupportDocumentStatus: managerOrAdminProcedure
    .input(purchaseSupportDocumentInput)
    .query(async ({ ctx, input }) => {
      return querySupportDocumentStatus(
        { db: ctx.db, tenantId: ctx.tenantId, siteId: ctx.siteId, user: ctx.user! },
        input
      );
    }),

  refreshSupportDocumentStatus: managerOrAdminProcedure
    .input(purchaseSupportDocumentInput)
    .mutation(async ({ ctx, input }) => {
      return refreshSupportDocumentStatus(
        { db: ctx.db, tenantId: ctx.tenantId, siteId: ctx.siteId, user: ctx.user! },
        input
      );
    }),

  parseSupplierXml: managerOrAdminProcedure
    .input(parseSupplierXmlInput)
    .mutation(async ({ ctx, input }) => {
      return parseSupplierXmlForTenant(ctx.db, ctx.tenantId, input.xml);
    }),

  getSupplierXml: managerOrAdminProcedure
    .input(purchaseSupportDocumentInput)
    .query(async ({ ctx, input }) => {
      return getSupplierXml(
        { db: ctx.db, tenantId: ctx.tenantId, siteId: ctx.siteId, user: ctx.user! },
        input
      );
    }),

  create: criticalCommandManagerOrAdminProcedure
    .input(createPurchaseInput)
    .mutation(async ({ ctx, input }) => {
      const critical = asCriticalCommandContext(ctx);
      const purchaseCtx: CriticalPurchaseContext = {
        db: critical.db,
        tenantId: critical.tenantId,
        siteId: critical.siteId,
        user: { id: critical.user.id, role: critical.user.role },
        envelope: critical.envelope,
        deviceId: critical.deviceId,
        completeInTransaction: critical.completeInTransaction,
      };
      return createPurchase(purchaseCtx, input);
    }),

  createFromOrder: criticalCommandManagerOrAdminProcedure
    .input(createPurchaseFromOrderInput)
    .mutation(async ({ ctx, input }) => {
      const critical = asCriticalCommandContext(ctx);
      const purchaseCtx: CriticalPurchaseContext = {
        db: critical.db,
        tenantId: critical.tenantId,
        siteId: critical.siteId,
        user: { id: critical.user.id, role: critical.user.role },
        envelope: critical.envelope,
        deviceId: critical.deviceId,
        completeInTransaction: critical.completeInTransaction,
      };
      return createPurchaseFromOrder(purchaseCtx, input);
    }),

  returnPurchase: criticalCommandManagerOrAdminProcedure
    .input(returnPurchaseInput)
    .mutation(async ({ ctx, input }) => {
      const critical = asCriticalCommandContext(ctx);
      const purchaseCtx: CriticalPurchaseContext = {
        db: critical.db,
        tenantId: critical.tenantId,
        siteId: critical.siteId,
        user: { id: critical.user.id, role: critical.user.role },
        envelope: critical.envelope,
        deviceId: critical.deviceId,
        completeInTransaction: critical.completeInTransaction,
      };
      return returnPurchase(purchaseCtx, input);
    }),

  void: criticalCommandAdminProcedure.input(voidPurchaseInput).mutation(async ({ ctx, input }) => {
    const critical = asCriticalCommandContext(ctx);
    const purchaseCtx: CriticalPurchaseContext = {
      db: critical.db,
      tenantId: critical.tenantId,
      siteId: critical.siteId,
      user: { id: critical.user.id, role: critical.user.role },
      envelope: critical.envelope,
      deviceId: critical.deviceId,
      completeInTransaction: critical.completeInTransaction,
    };
    return voidPurchase(purchaseCtx, input);
  }),
});
