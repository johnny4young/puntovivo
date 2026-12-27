/**
 * Fiscal document orchestrator.
 *
 * The model never re-queries buyer or line data after emission: an emitted
 * document freezes its buyer + line snapshot (Resolución DIAN 165/2023 CUFE
 * rule). Both active paths — outbox (`enqueueFiscalEmission`) and durable
 * intents (`materializeFiscalEmissionIntent`) — advance the consecutive inside
 * one write transaction guarded by `FISCAL_SEQUENTIAL_NOT_ADVANCED`.
 *
 * @module services/fiscal/orchestrator
 */
export type { EmitFiscalDocumentResult } from './orchestrator/types.js';
export { enqueueFiscalEmission } from './orchestrator/enqueue.js';
export { safelyEmitFiscalDocument } from './orchestrator/safely.js';
export {
  buildPurchaseFiscalIntentInTx,
  findSaleFiscalIntentId,
  insertFiscalIntentInTransaction,
  loadPurchaseFiscalPreconditions,
  materializeFiscalEmissionIntent,
  materializeNextFiscalEmissionIntent,
  prepareSaleFiscalIntent,
  findClockSkewBlockedIntentProvider,
  rearmClockSkewBlockedIntents,
  rearmConfigurationBlockedIntents,
  refreshBlockedIntentIssuerContract,
  sweepStaleFiscalIntentClaims,
} from './orchestrator/intents.js';
export type {
  BuildPurchaseFiscalIntentArgs,
  FiscalEmissionIntentPayloadV1,
  PreparedSaleFiscalIntent,
  PrepareSaleFiscalIntentArgs,
  PurchaseFiscalPreconditions,
  PurchaseSellerSnapshot,
} from './orchestrator/intents.js';
