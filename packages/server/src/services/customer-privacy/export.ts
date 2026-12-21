/**
 * Allowlist-only customer personal-data export.
 *
 * The document intentionally excludes tenant configuration, employee
 * identities, sync metadata, provider payloads, secrets, claim tokens and
 * internal retry state. Every included record is either the customer profile
 * itself or is directly linked to that customer through a tenant-scoped
 * parent query.
 */
import { and, asc, eq } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import {
  auditLogs,
  customerLedgerEntries,
  customers,
  deliveryOrders,
  fiscalDocumentItems,
  fiscalDocumentItemTaxComponents,
  fiscalDocuments,
  loyaltyAccounts,
  loyaltyMovements,
  paymentOutbox,
  pharmacyCustomerAllergies,
  pharmacyDispensations,
  pharmacyPrescriptionEvidence,
  products,
  quotationItems,
  quotationItemTaxComponents,
  quotations,
  saleItems,
  saleItemPromotions,
  saleItemTaxComponents,
  saleExchanges,
  salePayments,
  saleReturnItems,
  saleReturnItemTaxComponents,
  saleReturnPaymentAllocations,
  saleReturns,
  sales,
  storeCreditAccounts,
  storeCreditMovements,
} from '../../db/schema.js';

export const CUSTOMER_PERSONAL_DATA_SCHEMA = 'puntovivo.customer-personal-data';
export const CUSTOMER_PERSONAL_DATA_SCHEMA_VERSION = 5;

function readNumber(value: Record<string, unknown> | null, key: string): number | null {
  const candidate = value?.[key];
  return typeof candidate === 'number' && Number.isFinite(candidate) ? candidate : null;
}

function readNullableString(value: Record<string, unknown> | null, key: string): string | null {
  const candidate = value?.[key];
  return typeof candidate === 'string' ? candidate : null;
}

export function buildCustomerPersonalDataExport(
  db: DatabaseInstance,
  tenantId: string,
  customerId: string,
  generatedAt = new Date().toISOString()
) {
  const subject = db
    .select({
      id: customers.id,
      name: customers.name,
      email: customers.email,
      phone: customers.phone,
      address: customers.address,
      city: customers.city,
      state: customers.state,
      postalCode: customers.postalCode,
      country: customers.country,
      taxId: customers.taxId,
      identificationTypeId: customers.identificationTypeId,
      personTypeId: customers.personTypeId,
      regimeTypeId: customers.regimeTypeId,
      clientTypeId: customers.clientTypeId,
      commercialActivityId: customers.commercialActivityId,
      notes: customers.notes,
      creditLimit: customers.creditLimit,
      creditLimitCurrencyCode: customers.creditLimitCurrencyCode,
      isActive: customers.isActive,
      createdAt: customers.createdAt,
      updatedAt: customers.updatedAt,
    })
    .from(customers)
    .where(
      and(
        eq(customers.tenantId, tenantId),
        eq(customers.id, customerId),
        eq(customers.privacyStatus, 'active')
      )
    )
    .get();

  if (!subject) {
    return null;
  }

  const pharmacyAllergyRecords = db
    .select({
      id: pharmacyCustomerAllergies.id,
      activeIngredient: pharmacyCustomerAllergies.activeIngredient,
      severity: pharmacyCustomerAllergies.severity,
      notes: pharmacyCustomerAllergies.notes,
      createdAt: pharmacyCustomerAllergies.createdAt,
      updatedAt: pharmacyCustomerAllergies.updatedAt,
    })
    .from(pharmacyCustomerAllergies)
    .where(
      and(
        eq(pharmacyCustomerAllergies.tenantId, tenantId),
        eq(pharmacyCustomerAllergies.customerId, customerId)
      )
    )
    .orderBy(asc(pharmacyCustomerAllergies.createdAt), asc(pharmacyCustomerAllergies.id))
    .all();

  const pharmacyEvidenceRecords = db
    .select({
      id: pharmacyPrescriptionEvidence.id,
      productId: pharmacyPrescriptionEvidence.productId,
      productName: products.name,
      countryCode: pharmacyPrescriptionEvidence.countryCode,
      policyVersion: pharmacyPrescriptionEvidence.policyVersion,
      authorizedQuantity: pharmacyPrescriptionEvidence.authorizedQuantity,
      dispensedQuantity: pharmacyPrescriptionEvidence.dispensedQuantity,
      validFrom: pharmacyPrescriptionEvidence.validFrom,
      expiresAt: pharmacyPrescriptionEvidence.expiresAt,
      status: pharmacyPrescriptionEvidence.status,
      createdAt: pharmacyPrescriptionEvidence.createdAt,
      updatedAt: pharmacyPrescriptionEvidence.updatedAt,
    })
    .from(pharmacyPrescriptionEvidence)
    .innerJoin(
      products,
      and(eq(products.id, pharmacyPrescriptionEvidence.productId), eq(products.tenantId, tenantId))
    )
    .where(
      and(
        eq(pharmacyPrescriptionEvidence.tenantId, tenantId),
        eq(pharmacyPrescriptionEvidence.customerId, customerId)
      )
    )
    .orderBy(asc(pharmacyPrescriptionEvidence.createdAt), asc(pharmacyPrescriptionEvidence.id))
    .all();

  const pharmacyDispensationRecords = db
    .select({
      id: pharmacyDispensations.id,
      saleId: pharmacyDispensations.saleId,
      saleItemId: pharmacyDispensations.saleItemId,
      productId: pharmacyDispensations.productId,
      productName: products.name,
      evidenceId: pharmacyDispensations.evidenceId,
      classification: pharmacyDispensations.classification,
      policyVersion: pharmacyDispensations.policyVersion,
      quantity: pharmacyDispensations.quantity,
      businessDate: pharmacyDispensations.businessDate,
      createdAt: pharmacyDispensations.createdAt,
    })
    .from(pharmacyDispensations)
    .innerJoin(
      products,
      and(eq(products.id, pharmacyDispensations.productId), eq(products.tenantId, tenantId))
    )
    .where(
      and(
        eq(pharmacyDispensations.tenantId, tenantId),
        eq(pharmacyDispensations.customerId, customerId)
      )
    )
    .orderBy(asc(pharmacyDispensations.createdAt), asc(pharmacyDispensations.id))
    .all();

  const salesRecords = db
    .select({
      id: sales.id,
      saleNumber: sales.saleNumber,
      subtotal: sales.subtotal,
      taxAmount: sales.taxAmount,
      discountAmount: sales.discountAmount,
      tipAmount: sales.tipAmount,
      serviceChargeAmount: sales.serviceChargeAmount,
      total: sales.total,
      currencyCode: sales.currencyCode,
      exchangeRateAtSale: sales.exchangeRateAtSale,
      settleCurrencyCode: sales.settleCurrencyCode,
      paymentMethod: sales.paymentMethod,
      paymentStatus: sales.paymentStatus,
      status: sales.status,
      customerNameSnapshot: sales.customerNameSnapshot,
      customerTaxIdSnapshot: sales.customerTaxIdSnapshot,
      notes: sales.notes,
      checkoutStartedAt: sales.checkoutStartedAt,
      checkoutCompletedAt: sales.checkoutCompletedAt,
      createdAt: sales.createdAt,
      updatedAt: sales.updatedAt,
    })
    .from(sales)
    .where(and(eq(sales.tenantId, tenantId), eq(sales.customerId, customerId)))
    .orderBy(asc(sales.createdAt), asc(sales.id))
    .all();

  const saleItemRecords = db
    .select({
      id: saleItems.id,
      saleId: saleItems.saleId,
      productId: saleItems.productId,
      productName: products.name,
      productSku: products.sku,
      quantity: saleItems.quantity,
      unitPrice: saleItems.unitPrice,
      unitId: saleItems.unitId,
      unitEquivalence: saleItems.unitEquivalence,
      manualDiscountRate: saleItems.manualDiscountRate,
      discount: saleItems.discount,
      taxRate: saleItems.taxRate,
      taxAmount: saleItems.taxAmount,
      total: saleItems.total,
      currencyCode: saleItems.currencyCode,
      exchangeRateAtSale: saleItems.exchangeRateAtSale,
      settleCurrencyCode: saleItems.settleCurrencyCode,
      notes: saleItems.notes,
    })
    .from(saleItems)
    .innerJoin(sales, and(eq(saleItems.saleId, sales.id), eq(sales.tenantId, tenantId)))
    .leftJoin(products, and(eq(saleItems.productId, products.id), eq(products.tenantId, tenantId)))
    .where(eq(sales.customerId, customerId))
    .orderBy(asc(sales.createdAt), asc(saleItems.id))
    .all();

  const saleItemPromotionRecords = db
    .select({
      id: saleItemPromotions.id,
      saleItemId: saleItemPromotions.saleItemId,
      promotionId: saleItemPromotions.promotionId,
      promotionVersion: saleItemPromotions.promotionVersion,
      nameSnapshot: saleItemPromotions.nameSnapshot,
      discountPct: saleItemPromotions.discountPct,
      discountAmount: saleItemPromotions.discountAmount,
      priority: saleItemPromotions.priority,
      combinable: saleItemPromotions.combinable,
      position: saleItemPromotions.position,
      source: saleItemPromotions.source,
      sourceLotId: saleItemPromotions.sourceLotId,
      createdAt: saleItemPromotions.createdAt,
    })
    .from(saleItemPromotions)
    .innerJoin(saleItems, eq(saleItemPromotions.saleItemId, saleItems.id))
    .innerJoin(sales, and(eq(saleItems.saleId, sales.id), eq(sales.tenantId, tenantId)))
    .where(and(eq(saleItemPromotions.tenantId, tenantId), eq(sales.customerId, customerId)))
    .orderBy(
      asc(sales.createdAt),
      asc(saleItemPromotions.saleItemId),
      asc(saleItemPromotions.position)
    )
    .all();

  const salePaymentRecords = db
    .select({
      id: salePayments.id,
      saleId: salePayments.saleId,
      method: salePayments.method,
      amount: salePayments.amount,
      loyaltyPoints: salePayments.loyaltyPoints,
      reference: salePayments.reference,
      createdAt: salePayments.createdAt,
    })
    .from(salePayments)
    .innerJoin(sales, and(eq(salePayments.saleId, sales.id), eq(sales.tenantId, tenantId)))
    .where(and(eq(salePayments.tenantId, tenantId), eq(sales.customerId, customerId)))
    .orderBy(asc(salePayments.createdAt), asc(salePayments.id))
    .all();

  const paymentProviderRecords = db
    .select({
      id: paymentOutbox.id,
      salePaymentId: paymentOutbox.salePaymentId,
      railId: paymentOutbox.railId,
      kind: paymentOutbox.kind,
      status: paymentOutbox.status,
      amount: paymentOutbox.amount,
      currencyCode: paymentOutbox.currencyCode,
      reference: paymentOutbox.reference,
      providerTransactionId: paymentOutbox.providerTransactionId,
      createdAt: paymentOutbox.createdAt,
      updatedAt: paymentOutbox.updatedAt,
    })
    .from(paymentOutbox)
    .innerJoin(
      salePayments,
      and(eq(paymentOutbox.salePaymentId, salePayments.id), eq(salePayments.tenantId, tenantId))
    )
    .innerJoin(sales, and(eq(salePayments.saleId, sales.id), eq(sales.tenantId, tenantId)))
    .where(and(eq(paymentOutbox.tenantId, tenantId), eq(sales.customerId, customerId)))
    .orderBy(asc(paymentOutbox.createdAt), asc(paymentOutbox.id))
    .all();

  const saleReturnRecords = db
    .select({
      id: saleReturns.id,
      saleId: saleReturns.saleId,
      destination: saleReturns.destination,
      subtotal: saleReturns.subtotal,
      tipAmount: saleReturns.tipAmount,
      serviceChargeAmount: saleReturns.serviceChargeAmount,
      discountAmount: saleReturns.discountAmount,
      taxAmount: saleReturns.taxAmount,
      refundAmount: saleReturns.refundAmount,
      currencyCode: saleReturns.currencyCode,
      reason: saleReturns.reason,
      createdAt: saleReturns.createdAt,
      updatedAt: saleReturns.updatedAt,
    })
    .from(saleReturns)
    .innerJoin(sales, and(eq(saleReturns.saleId, sales.id), eq(sales.tenantId, tenantId)))
    .where(and(eq(saleReturns.tenantId, tenantId), eq(sales.customerId, customerId)))
    .orderBy(asc(saleReturns.createdAt), asc(saleReturns.id))
    .all();

  const saleReturnItemRecords = db
    .select({
      id: saleReturnItems.id,
      saleReturnId: saleReturnItems.saleReturnId,
      saleItemId: saleReturnItems.saleItemId,
      productId: saleReturnItems.productId,
      productNameSnapshot: saleReturnItems.productNameSnapshot,
      productSkuSnapshot: saleReturnItems.productSkuSnapshot,
      quantity: saleReturnItems.quantity,
      unitPrice: saleReturnItems.unitPrice,
      discountRate: saleReturnItems.discountRate,
      taxKind: saleReturnItems.taxKind,
      taxRate: saleReturnItems.taxRate,
      subtotal: saleReturnItems.subtotal,
      discountAmount: saleReturnItems.discountAmount,
      taxAmount: saleReturnItems.taxAmount,
      total: saleReturnItems.total,
      currencyCode: saleReturnItems.currencyCode,
      createdAt: saleReturnItems.createdAt,
    })
    .from(saleReturnItems)
    .innerJoin(
      saleReturns,
      and(eq(saleReturnItems.saleReturnId, saleReturns.id), eq(saleReturns.tenantId, tenantId))
    )
    .innerJoin(sales, and(eq(saleReturns.saleId, sales.id), eq(sales.tenantId, tenantId)))
    .where(and(eq(saleReturnItems.tenantId, tenantId), eq(sales.customerId, customerId)))
    .orderBy(asc(saleReturns.createdAt), asc(saleReturnItems.id))
    .all();

  const saleReturnItemTaxComponentRecords = db
    .select({
      saleReturnItemId: saleReturnItemTaxComponents.saleReturnItemId,
      componentKey: saleReturnItemTaxComponents.componentKey,
      taxKind: saleReturnItemTaxComponents.taxKind,
      taxRate: saleReturnItemTaxComponents.taxRate,
      taxableAmount: saleReturnItemTaxComponents.taxableAmount,
      taxAmount: saleReturnItemTaxComponents.taxAmount,
      position: saleReturnItemTaxComponents.position,
    })
    .from(saleReturnItemTaxComponents)
    .innerJoin(
      saleReturnItems,
      and(
        eq(saleReturnItemTaxComponents.saleReturnItemId, saleReturnItems.id),
        eq(saleReturnItems.tenantId, tenantId)
      )
    )
    .innerJoin(
      saleReturns,
      and(eq(saleReturnItems.saleReturnId, saleReturns.id), eq(saleReturns.tenantId, tenantId))
    )
    .innerJoin(sales, and(eq(saleReturns.saleId, sales.id), eq(sales.tenantId, tenantId)))
    .where(
      and(eq(saleReturnItemTaxComponents.tenantId, tenantId), eq(sales.customerId, customerId))
    )
    .orderBy(
      asc(saleReturnItemTaxComponents.saleReturnItemId),
      asc(saleReturnItemTaxComponents.position)
    )
    .all();

  const saleReturnPaymentRecords = db
    .select({
      id: saleReturnPaymentAllocations.id,
      saleReturnId: saleReturnPaymentAllocations.saleReturnId,
      salePaymentId: saleReturnPaymentAllocations.salePaymentId,
      originalMethod: saleReturnPaymentAllocations.originalMethod,
      destination: saleReturnPaymentAllocations.destination,
      amount: saleReturnPaymentAllocations.amount,
      loyaltyPoints: saleReturnPaymentAllocations.loyaltyPoints,
      externalReference: saleReturnPaymentAllocations.externalReference,
      createdAt: saleReturnPaymentAllocations.createdAt,
    })
    .from(saleReturnPaymentAllocations)
    .innerJoin(
      saleReturns,
      and(
        eq(saleReturnPaymentAllocations.saleReturnId, saleReturns.id),
        eq(saleReturns.tenantId, tenantId)
      )
    )
    .innerJoin(sales, and(eq(saleReturns.saleId, sales.id), eq(sales.tenantId, tenantId)))
    .where(
      and(eq(saleReturnPaymentAllocations.tenantId, tenantId), eq(sales.customerId, customerId))
    )
    .orderBy(asc(saleReturns.createdAt), asc(saleReturnPaymentAllocations.id))
    .all();

  const saleExchangeRecords = db
    .select({
      id: saleExchanges.id,
      saleReturnId: saleExchanges.saleReturnId,
      replacementSaleId: saleExchanges.replacementSaleId,
      createdAt: saleExchanges.createdAt,
    })
    .from(saleExchanges)
    .innerJoin(
      saleReturns,
      and(eq(saleExchanges.saleReturnId, saleReturns.id), eq(saleReturns.tenantId, tenantId))
    )
    .innerJoin(sales, and(eq(saleReturns.saleId, sales.id), eq(sales.tenantId, tenantId)))
    .where(and(eq(saleExchanges.tenantId, tenantId), eq(sales.customerId, customerId)))
    .orderBy(asc(saleExchanges.createdAt), asc(saleExchanges.id))
    .all();

  const storeCreditAccountRecords = db
    .select({
      id: storeCreditAccounts.id,
      currencyCode: storeCreditAccounts.currencyCode,
      balance: storeCreditAccounts.balance,
      createdAt: storeCreditAccounts.createdAt,
      updatedAt: storeCreditAccounts.updatedAt,
    })
    .from(storeCreditAccounts)
    .where(
      and(
        eq(storeCreditAccounts.tenantId, tenantId),
        eq(storeCreditAccounts.customerId, customerId)
      )
    )
    .orderBy(asc(storeCreditAccounts.currencyCode), asc(storeCreditAccounts.id))
    .all();

  const storeCreditMovementRecords = db
    .select({
      id: storeCreditMovements.id,
      accountId: storeCreditMovements.accountId,
      saleReturnId: storeCreditMovements.saleReturnId,
      saleId: storeCreditMovements.saleId,
      salePaymentId: storeCreditMovements.salePaymentId,
      sourceMovementId: storeCreditMovements.sourceMovementId,
      kind: storeCreditMovements.kind,
      amount: storeCreditMovements.amount,
      balanceAfter: storeCreditMovements.balanceAfter,
      currencyCode: storeCreditMovements.currencyCode,
      note: storeCreditMovements.note,
      createdAt: storeCreditMovements.createdAt,
    })
    .from(storeCreditMovements)
    .where(
      and(
        eq(storeCreditMovements.tenantId, tenantId),
        eq(storeCreditMovements.customerId, customerId)
      )
    )
    .orderBy(asc(storeCreditMovements.createdAt), asc(storeCreditMovements.id))
    .all();

  const loyaltyAccountRecords = db
    .select({
      id: loyaltyAccounts.id,
      points: loyaltyAccounts.points,
      createdAt: loyaltyAccounts.createdAt,
      updatedAt: loyaltyAccounts.updatedAt,
    })
    .from(loyaltyAccounts)
    .where(and(eq(loyaltyAccounts.tenantId, tenantId), eq(loyaltyAccounts.customerId, customerId)))
    .orderBy(asc(loyaltyAccounts.id))
    .all();

  const loyaltyMovementRecords = db
    .select({
      id: loyaltyMovements.id,
      accountId: loyaltyMovements.accountId,
      saleId: loyaltyMovements.saleId,
      saleReturnId: loyaltyMovements.saleReturnId,
      salePaymentId: loyaltyMovements.salePaymentId,
      sourceMovementId: loyaltyMovements.sourceMovementId,
      kind: loyaltyMovements.kind,
      points: loyaltyMovements.points,
      rateAtEarn: loyaltyMovements.rateAtEarn,
      valuePerPoint: loyaltyMovements.valuePerPoint,
      moneyAmount: loyaltyMovements.moneyAmount,
      currencyCode: loyaltyMovements.currencyCode,
      note: loyaltyMovements.note,
      createdAt: loyaltyMovements.createdAt,
    })
    .from(loyaltyMovements)
    .innerJoin(
      loyaltyAccounts,
      and(
        eq(loyaltyMovements.accountId, loyaltyAccounts.id),
        eq(loyaltyAccounts.tenantId, tenantId)
      )
    )
    .where(and(eq(loyaltyMovements.tenantId, tenantId), eq(loyaltyAccounts.customerId, customerId)))
    .orderBy(asc(loyaltyMovements.createdAt), asc(loyaltyMovements.id))
    .all();

  const quotationRecords = db
    .select({
      id: quotations.id,
      quotationNumber: quotations.quotationNumber,
      status: quotations.status,
      subtotal: quotations.subtotal,
      taxAmount: quotations.taxAmount,
      discountAmount: quotations.discountAmount,
      total: quotations.total,
      currencyCode: quotations.currencyCode,
      exchangeRateAtSale: quotations.exchangeRateAtSale,
      settleCurrencyCode: quotations.settleCurrencyCode,
      validUntil: quotations.validUntil,
      notes: quotations.notes,
      createdAt: quotations.createdAt,
      updatedAt: quotations.updatedAt,
    })
    .from(quotations)
    .where(and(eq(quotations.tenantId, tenantId), eq(quotations.customerId, customerId)))
    .orderBy(asc(quotations.createdAt), asc(quotations.id))
    .all();

  const quotationItemRecords = db
    .select({
      id: quotationItems.id,
      quotationId: quotationItems.quotationId,
      productId: quotationItems.productId,
      productName: products.name,
      productSku: products.sku,
      quantity: quotationItems.quantity,
      unitPrice: quotationItems.unitPrice,
      discount: quotationItems.discount,
      taxRate: quotationItems.taxRate,
      taxKind: quotationItems.taxKind,
      taxAmount: quotationItems.taxAmount,
      total: quotationItems.total,
      currencyCode: quotationItems.currencyCode,
      exchangeRateAtSale: quotationItems.exchangeRateAtSale,
      settleCurrencyCode: quotationItems.settleCurrencyCode,
      createdAt: quotationItems.createdAt,
    })
    .from(quotationItems)
    .innerJoin(
      quotations,
      and(eq(quotationItems.quotationId, quotations.id), eq(quotations.tenantId, tenantId))
    )
    .leftJoin(
      products,
      and(eq(quotationItems.productId, products.id), eq(products.tenantId, tenantId))
    )
    .where(eq(quotations.customerId, customerId))
    .orderBy(asc(quotations.createdAt), asc(quotationItems.id))
    .all();

  const ledgerRecords = db
    .select({
      id: customerLedgerEntries.id,
      occurredAt: customerLedgerEntries.occurredAt,
      kind: customerLedgerEntries.kind,
      amount: customerLedgerEntries.amount,
      referenceSaleId: customerLedgerEntries.referenceSaleId,
      note: customerLedgerEntries.note,
      createdAt: customerLedgerEntries.createdAt,
    })
    .from(customerLedgerEntries)
    .where(
      and(
        eq(customerLedgerEntries.tenantId, tenantId),
        eq(customerLedgerEntries.customerId, customerId)
      )
    )
    .orderBy(asc(customerLedgerEntries.occurredAt), asc(customerLedgerEntries.id))
    .all();

  const deliveryRecords = db
    .select({
      id: deliveryOrders.id,
      customerName: deliveryOrders.customerName,
      customerPhone: deliveryOrders.customerPhone,
      address: deliveryOrders.address,
      addressNotes: deliveryOrders.addressNotes,
      status: deliveryOrders.status,
      totalAmount: deliveryOrders.totalAmount,
      itemsSnapshot: deliveryOrders.itemsSnapshot,
      saleId: deliveryOrders.saleId,
      acceptedAt: deliveryOrders.acceptedAt,
      preparingAt: deliveryOrders.preparingAt,
      dispatchedAt: deliveryOrders.dispatchedAt,
      deliveredAt: deliveryOrders.deliveredAt,
      cancelledAt: deliveryOrders.cancelledAt,
      createdAt: deliveryOrders.createdAt,
      updatedAt: deliveryOrders.updatedAt,
    })
    .from(deliveryOrders)
    .where(and(eq(deliveryOrders.tenantId, tenantId), eq(deliveryOrders.customerId, customerId)))
    .orderBy(asc(deliveryOrders.acceptedAt), asc(deliveryOrders.id))
    .all();

  const fiscalDocumentRecords = db
    .select({
      id: fiscalDocuments.id,
      source: fiscalDocuments.source,
      sourceId: fiscalDocuments.sourceId,
      kind: fiscalDocuments.kind,
      documentNumber: fiscalDocuments.documentNumber,
      cufe: fiscalDocuments.cufe,
      hashKind: fiscalDocuments.hashKind,
      status: fiscalDocuments.status,
      buyerTaxId: fiscalDocuments.buyerTaxId,
      buyerCountryCode: fiscalDocuments.buyerCountryCode,
      buyerTaxIdTypeCode: fiscalDocuments.buyerTaxIdTypeCode,
      buyerName: fiscalDocuments.buyerName,
      buyerEmail: fiscalDocuments.buyerEmail,
      buyerAddress: fiscalDocuments.buyerAddress,
      buyerCity: fiscalDocuments.buyerCity,
      buyerDepartment: fiscalDocuments.buyerDepartment,
      buyerCountry: fiscalDocuments.buyerCountry,
      subtotal: fiscalDocuments.subtotal,
      taxAmount: fiscalDocuments.taxAmount,
      discountAmount: fiscalDocuments.discountAmount,
      totalAmount: fiscalDocuments.totalAmount,
      currencyCode: fiscalDocuments.currencyCode,
      localeCode: fiscalDocuments.localeCode,
      originalCufe: fiscalDocuments.originalCufe,
      reasonCode: fiscalDocuments.reasonCode,
      emittedAt: fiscalDocuments.emittedAt,
      updatedAt: fiscalDocuments.updatedAt,
    })
    .from(fiscalDocuments)
    .where(and(eq(fiscalDocuments.tenantId, tenantId), eq(fiscalDocuments.customerId, customerId)))
    .orderBy(asc(fiscalDocuments.emittedAt), asc(fiscalDocuments.id))
    .all();

  const fiscalItemRecords = db
    .select({
      id: fiscalDocumentItems.id,
      fiscalDocumentId: fiscalDocumentItems.fiscalDocumentId,
      lineNumber: fiscalDocumentItems.lineNumber,
      productId: fiscalDocumentItems.productId,
      productName: fiscalDocumentItems.productName,
      productSku: fiscalDocumentItems.productSku,
      unitMeasureCode: fiscalDocumentItems.unitMeasureCode,
      quantity: fiscalDocumentItems.quantity,
      unitPrice: fiscalDocumentItems.unitPrice,
      discountAmount: fiscalDocumentItems.discountAmount,
      taxRate: fiscalDocumentItems.taxRate,
      taxAmount: fiscalDocumentItems.taxAmount,
      taxCategoryCode: fiscalDocumentItems.taxCategoryCode,
      lineTotal: fiscalDocumentItems.lineTotal,
    })
    .from(fiscalDocumentItems)
    .innerJoin(
      fiscalDocuments,
      and(
        eq(fiscalDocumentItems.fiscalDocumentId, fiscalDocuments.id),
        eq(fiscalDocuments.tenantId, tenantId)
      )
    )
    .where(eq(fiscalDocuments.customerId, customerId))
    .orderBy(asc(fiscalDocuments.emittedAt), asc(fiscalDocumentItems.lineNumber))
    .all();

  const saleItemTaxComponentRecords = db
    .select({
      saleItemId: saleItemTaxComponents.saleItemId,
      componentKey: saleItemTaxComponents.componentKey,
      taxKind: saleItemTaxComponents.taxKind,
      taxRate: saleItemTaxComponents.taxRate,
      taxableAmount: saleItemTaxComponents.taxableAmount,
      taxAmount: saleItemTaxComponents.taxAmount,
      position: saleItemTaxComponents.position,
    })
    .from(saleItemTaxComponents)
    .innerJoin(saleItems, eq(saleItemTaxComponents.saleItemId, saleItems.id))
    .innerJoin(
      sales,
      and(
        eq(saleItems.saleId, sales.id),
        eq(sales.tenantId, tenantId),
        eq(sales.customerId, customerId)
      )
    )
    .where(eq(saleItemTaxComponents.tenantId, tenantId))
    .orderBy(asc(saleItemTaxComponents.saleItemId), asc(saleItemTaxComponents.position))
    .all();

  const quotationItemTaxComponentRecords = db
    .select({
      quotationItemId: quotationItemTaxComponents.quotationItemId,
      componentKey: quotationItemTaxComponents.componentKey,
      taxKind: quotationItemTaxComponents.taxKind,
      taxRate: quotationItemTaxComponents.taxRate,
      taxableAmount: quotationItemTaxComponents.taxableAmount,
      taxAmount: quotationItemTaxComponents.taxAmount,
      position: quotationItemTaxComponents.position,
    })
    .from(quotationItemTaxComponents)
    .innerJoin(quotationItems, eq(quotationItemTaxComponents.quotationItemId, quotationItems.id))
    .innerJoin(
      quotations,
      and(
        eq(quotationItems.quotationId, quotations.id),
        eq(quotations.tenantId, tenantId),
        eq(quotations.customerId, customerId)
      )
    )
    .where(eq(quotationItemTaxComponents.tenantId, tenantId))
    .orderBy(
      asc(quotationItemTaxComponents.quotationItemId),
      asc(quotationItemTaxComponents.position)
    )
    .all();

  const fiscalItemTaxComponentRecords = db
    .select({
      fiscalDocumentItemId: fiscalDocumentItemTaxComponents.fiscalDocumentItemId,
      componentKey: fiscalDocumentItemTaxComponents.componentKey,
      taxKind: fiscalDocumentItemTaxComponents.taxKind,
      taxCategoryCode: fiscalDocumentItemTaxComponents.taxCategoryCode,
      taxRate: fiscalDocumentItemTaxComponents.taxRate,
      taxableAmount: fiscalDocumentItemTaxComponents.taxableAmount,
      taxAmount: fiscalDocumentItemTaxComponents.taxAmount,
      position: fiscalDocumentItemTaxComponents.position,
    })
    .from(fiscalDocumentItemTaxComponents)
    .innerJoin(
      fiscalDocumentItems,
      eq(fiscalDocumentItemTaxComponents.fiscalDocumentItemId, fiscalDocumentItems.id)
    )
    .innerJoin(
      fiscalDocuments,
      and(
        eq(fiscalDocumentItems.fiscalDocumentId, fiscalDocuments.id),
        eq(fiscalDocuments.tenantId, tenantId),
        eq(fiscalDocuments.customerId, customerId)
      )
    )
    .where(eq(fiscalDocumentItemTaxComponents.tenantId, tenantId))
    .orderBy(
      asc(fiscalDocumentItemTaxComponents.fiscalDocumentItemId),
      asc(fiscalDocumentItemTaxComponents.position)
    )
    .all();

  const auditRecords = db
    .select({
      action: auditLogs.action,
      before: auditLogs.before,
      after: auditLogs.after,
      metadata: auditLogs.metadata,
      createdAt: auditLogs.createdAt,
    })
    .from(auditLogs)
    .where(
      and(
        eq(auditLogs.tenantId, tenantId),
        eq(auditLogs.resourceType, 'customer'),
        eq(auditLogs.resourceId, customerId)
      )
    )
    .orderBy(asc(auditLogs.createdAt), asc(auditLogs.id))
    .all()
    .map(record => ({
      action: record.action,
      createdAt: record.createdAt,
      details: {
        creditLimitBefore: readNumber(record.before, 'creditLimit'),
        creditLimitAfter: readNumber(record.after, 'creditLimit'),
        customerNameAtEvent: readNullableString(record.metadata, 'customerName'),
        customerEmailAtEvent: readNullableString(record.metadata, 'customerEmail'),
      },
    }));

  return {
    schema: CUSTOMER_PERSONAL_DATA_SCHEMA,
    schemaVersion: CUSTOMER_PERSONAL_DATA_SCHEMA_VERSION,
    generatedAt,
    subject,
    records: {
      pharmacyCustomerAllergies: pharmacyAllergyRecords,
      pharmacyPrescriptionEvidence: pharmacyEvidenceRecords,
      pharmacyDispensations: pharmacyDispensationRecords,
      sales: salesRecords,
      saleItems: saleItemRecords,
      saleItemPromotions: saleItemPromotionRecords,
      saleItemTaxComponents: saleItemTaxComponentRecords,
      salePayments: salePaymentRecords,
      paymentProviderTransactions: paymentProviderRecords,
      saleReturns: saleReturnRecords,
      saleReturnItems: saleReturnItemRecords,
      saleReturnItemTaxComponents: saleReturnItemTaxComponentRecords,
      saleReturnPaymentAllocations: saleReturnPaymentRecords,
      saleExchanges: saleExchangeRecords,
      storeCreditAccounts: storeCreditAccountRecords,
      storeCreditMovements: storeCreditMovementRecords,
      loyaltyAccounts: loyaltyAccountRecords,
      loyaltyMovements: loyaltyMovementRecords,
      quotations: quotationRecords,
      quotationItems: quotationItemRecords,
      quotationItemTaxComponents: quotationItemTaxComponentRecords,
      ledgerEntries: ledgerRecords,
      deliveryOrders: deliveryRecords,
      fiscalDocuments: fiscalDocumentRecords,
      fiscalDocumentItems: fiscalItemRecords,
      fiscalDocumentItemTaxComponents: fiscalItemTaxComponentRecords,
      customerAuditEvents: auditRecords,
    },
  };
}

export type CustomerPersonalDataExport = NonNullable<
  ReturnType<typeof buildCustomerPersonalDataExport>
>;

export function getCustomerPersonalDataRecordCounts(document: CustomerPersonalDataExport) {
  return Object.fromEntries(
    Object.entries(document.records).map(([section, records]) => [section, records.length])
  );
}
