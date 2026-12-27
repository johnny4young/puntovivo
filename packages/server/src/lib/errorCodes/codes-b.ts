/**
 * Server error-code registry — part B ( split).
 *
 * Domains sync-resolve … optimistic-concurrency. Merged with part A in
 * `registry.ts`. Leaf module.
 *
 * @module lib/errorCodes/codes-b
 */
export const SERVER_ERROR_CODES_B = {
  /** Unsupported company timezone; an administrator must correct or clear the override. */
  TENANT_TIMEZONE_INVALID: 'TENANT_TIMEZONE_INVALID',
  // ---  sync resolve TOCTOU close-out ---
  /**
   * `sync.resolve` refused a `local_wins` or `merged` resolution because the
   * local record no longer exists at the moment the transaction opens. The
   * caller should either delete the queued change or pick `remote_wins`.
   * Detected inside the transaction so the conflict row stays `pending` and
   * the queue is unchanged on this throw.
   */
  SYNC_LOCAL_RECORD_MISSING: 'SYNC_LOCAL_RECORD_MISSING',
  /** Remote audit rows remain blocked until per-device chains can be joined safely. */
  SYNC_REMOTE_APPLY_BLOCKED: 'SYNC_REMOTE_APPLY_BLOCKED',

  // ---  device registry + command envelope ---
  /**
   * The `x-device-id` header is missing, malformed, or names a device row
   * that does not exist for the active tenant (or has been deactivated).
   * The renderer must call `auth.registerDevice` to obtain a fresh id and
   * persist it (Electron userData file or browser localStorage) before
   * retrying the critical mutation.
   */
  DEVICE_NOT_REGISTERED: 'DEVICE_NOT_REGISTERED',
  DEVICE_PAIRED_SITE_MISMATCH: 'DEVICE_PAIRED_SITE_MISMATCH',
  DEVICE_SITE_AUTHORIZATION_REQUIRED: 'DEVICE_SITE_AUTHORIZATION_REQUIRED',
  SITE_HAS_PAIRED_DEVICES: 'SITE_HAS_PAIRED_DEVICES',
  SITE_HEADER_REQUIRED: 'SITE_HEADER_REQUIRED',
  SITE_INVALID: 'SITE_INVALID',
  // ---  Authority Node pairing + health ---
  AUTHORITY_SITE_NOT_FOUND: 'AUTHORITY_SITE_NOT_FOUND',
  AUTHORITY_PAIRING_CODE_INVALID: 'AUTHORITY_PAIRING_CODE_INVALID',
  AUTHORITY_PAIRING_CODE_EXPIRED: 'AUTHORITY_PAIRING_CODE_EXPIRED',
  AUTHORITY_PAIRING_CODE_USED: 'AUTHORITY_PAIRING_CODE_USED',
  AUTHORITY_DEVICE_NOT_REVOKABLE: 'AUTHORITY_DEVICE_NOT_REVOKABLE',
  /**
   * pairing-code generator exhausted its allocation retries
   * without finding a unique value. `services/devices/authority/pairing.ts`
   * picks a random 8-character code (formatted as XXXX-XXXX), and a saturated
   * keyspace under heavy onboarding load could cause this. `details` carries
   * `{ tenantId, siteId, attempts }`.
   */
  DEVICE_PAIRING_CODE_ALLOCATION_EXHAUSTED: 'DEVICE_PAIRING_CODE_ALLOCATION_EXHAUSTED',
  /**
   * A procedure decorated with `criticalCommandProcedure` (per ADR-0002)
   * received an empty or malformed Command Envelope header. Renderers
   * must mint `operationId`, `idempotencyKey`, and `clientCreatedAt`
   * before invoking critical mutations.
   */
  MISSING_COMMAND_ENVELOPE: 'MISSING_COMMAND_ENVELOPE',
  /**
   * The same `idempotencyKey` was replayed against the same procedure
   * with a different canonical input hash. The cached result is intact;
   * the caller must mint a new key for the new payload or resend the
   * original payload that produced the cached result. `details` carries
   * `{ providedHash, storedHash, operationKind }`.
   */
  IDEMPOTENCY_KEY_CONFLICT: 'IDEMPOTENCY_KEY_CONFLICT',
  /**
   * The same `idempotencyKey` + canonical input was retried while the
   * original critical command is still running. The caller should wait
   * for the first request to finish instead of executing the command
   * again.
   */
  COMMAND_IN_PROGRESS: 'COMMAND_IN_PROGRESS',
  /**
   * SQLite could not acquire the local writer lock for a critical command.
   * The command did not obtain a durable reservation, or its reservation was
   * left reclaimable; the renderer should retry the same logical intent with
   * the same envelope instead of exposing the native SQLite error.
   */
  COMMAND_DATABASE_BUSY: 'COMMAND_DATABASE_BUSY',

  // ---  AI foundation ---
  /**
   * AI features are turned off at the tenant level
   * (`tenants.settings.ai.enabled === false`). The renderer should gray
   * out AI-driven UI surfaces; the server short-circuits before any
   * provider call so no audit-log row is written.
   */
  AI_DISABLED: 'AI_DISABLED',
  /**
   * The current month's AI spend is at or above the tenant's
   * `monthlyBudgetUsd`. Pre-checked before each call. Caller should
   * raise the budget, wait for next month, or disable the feature.
   */
  AI_BUDGET_EXCEEDED: 'AI_BUDGET_EXCEEDED',
  /** Admin attempted to save an AI model id that has been retired by its provider. */
  AI_MODEL_RETIRED: 'AI_MODEL_RETIRED',
  /** Admin attempted to save an AI model id not in the selected provider's allowlist. */
  AI_MODEL_UNKNOWN: 'AI_MODEL_UNKNOWN',
  /** Ollama cloud model or cloud host refused because Ollama is local-only. */
  AI_OLLAMA_CLOUD_MODEL_REFUSED: 'AI_OLLAMA_CLOUD_MODEL_REFUSED',
  /**
   * Another remote AI call for the tenant is still in flight. Admission is
   * one call at a time per tenant; the caller can retry in a moment. Not a
   * spend or billing problem.
   */
  AI_BUDGET_BUSY: 'AI_BUDGET_BUSY',
  /**
   * the active site has already consumed the per-site
   * monthly quota for an AI feature (e.g. 800 Co-pilot questions or
   * 200 OCR invoices). Pre-checked BEFORE the provider call so a
   * blocked request never produces an audit row. The error `details`
   * carry `{ feature, used, limit, resetsAt }` so the client toast can
   * render "800/800 — renews on YYYY-MM-01" without a follow-up
   * round-trip. Errored prior calls (provider 5xx, etc.) do NOT
   * consume quota — only successful audit rows count.
   */
  AI_QUOTA_EXCEEDED: 'AI_QUOTA_EXCEEDED',
  /**
   * The configured provider is unreachable, unconfigured (no env-var
   * key), or returned an error. Wraps the original SDK / network
   * error in `details.cause`.
   */
  AI_PROVIDER_ERROR: 'AI_PROVIDER_ERROR',
  /**
   * The conversational analytics co-pilot rejected generated SQL before
   * execution. Only single-statement SELECT/WITH queries over the bounded
   * analytics snapshot are allowed.
   */
  AI_COPILOT_SQL_REJECTED: 'AI_COPILOT_SQL_REJECTED',
  /**
   * The co-pilot analytics snapshot would exceed its server-side row caps.
   * The caller must provide a narrower date/site context before retrying.
   */
  AI_COPILOT_QUERY_LIMIT_EXCEEDED: 'AI_COPILOT_QUERY_LIMIT_EXCEEDED',

  // ---  AI Wave 2 vision slice ---
  /**
   * The tenant's configured AI provider does not implement a vision
   * model (e.g. Ollama stub). The caller should switch providers or
   * disable the surface that triggered the OCR call.
   */
  AI_VISION_NOT_AVAILABLE: 'AI_VISION_NOT_AVAILABLE',
  /**
   * The vision model returned a response that did not match the
   * required invoice schema. The renderer should let the operator
   * retry with a clearer photo or transcribe the invoice manually.
   * `details.cause` carries the raw error message for diagnostics.
   */
  AI_VISION_PARSE_FAILED: 'AI_VISION_PARSE_FAILED',
  /**
   * The uploaded invoice image exceeds the per-call byte budget
   * (`INVOICE_OCR_MAX_BYTES`, 10 MB raw after base64 decode). The
   * renderer should re-encode or downscale before retrying.
   */
  AI_VISION_IMAGE_TOO_LARGE: 'AI_VISION_IMAGE_TOO_LARGE',
  /** PDF bytes could not be parsed safely before the paid OCR request. */
  AI_VISION_PDF_INVALID: 'AI_VISION_PDF_INVALID',
  /** Synchronous Textract supports exactly one PDF page per invoice. */
  AI_VISION_PDF_PAGE_LIMIT: 'AI_VISION_PDF_PAGE_LIMIT',
  /**
   * The active site used for invoice OCR is not an active site of this
   * tenant (it was deactivated or does not belong to it). Re-checked under
   * the budget writer lock before a paid Textract call.
   */
  AI_INVOICE_OCR_SITE_NOT_FOUND: 'AI_INVOICE_OCR_SITE_NOT_FOUND',

  // ---  slice 1 — voice / Whisper transcription ---
  /**
   * The tenant's configured AI provider does not implement a
   * transcription model (Anthropic + Ollama today). The caller should
   * switch providers or disable the surface that triggered the
   * transcription call.
   */
  AI_VOICE_NOT_AVAILABLE: 'AI_VOICE_NOT_AVAILABLE',
  /**
   * The transcription model returned an empty / malformed response.
   * The renderer should let the operator re-record. `details.cause`
   * carries the raw error message for diagnostics.
   */
  AI_VOICE_PARSE_FAILED: 'AI_VOICE_PARSE_FAILED',
  /**
   * The uploaded audio payload exceeds the per-call byte budget
   * (`VOICE_TRANSCRIBE_MAX_BYTES`, 10 MB raw after base64 decode).
   * The renderer should trim the recording before retrying.
   */
  AI_VOICE_AUDIO_TOO_LARGE: 'AI_VOICE_AUDIO_TOO_LARGE',
  /**
   * slice 3 — the cart-command parser couldn't extract any
   * actions from the transcript (either empty input or the cashier
   * said something that wasn't an "agregar producto" command). The
   * common path returns `mode='unrecognized'` instead so the modal
   * can render the reason inline; this code only fires when the
   * server explicitly throws (empty/oversize transcript guard).
   */
  AI_VOICE_COMMAND_UNRECOGNIZED: 'AI_VOICE_COMMAND_UNRECOGNIZED',

  // --- module activation kernel ---
  /**
   * The caller hit a procedure that requires a tenant module that
   * is currently deactivated. Distinct from a role-based FORBIDDEN
   * so the renderer can show a "feature not available for your
   * plan" toast instead of an authentication / authorization toast.
   *
   * Cause carries `{ moduleId: ModuleId }`.
   */
  MODULE_NOT_ACTIVATED: 'MODULE_NOT_ACTIVATED',
  /** The route is reserved but this version does not ship its operational workflow. */
  MODULE_NOT_AVAILABLE: 'MODULE_NOT_AVAILABLE',
  /**
   * Caller passed an unknown module id to `modules.setActive`.
   * Indicates a stale client; the input list is enforced via Zod
   * refine against the manifest.
   */
  MODULE_UNKNOWN: 'MODULE_UNKNOWN',
  /**
   * Pack Chile DTE 1.0. The orchestrator tried to emit a
   * fiscal document for a CL tenant but no active CAF (Código de
   * Autorización de Folios) exists for the resolved (tenantId, tipoDte).
   * The operator must register a CAF from the SII portal before any
   * emission of that document type can proceed.
   *
   * Cause carries `{ tenantId, tipoDte }`.
   */
  CAF_NOT_AVAILABLE: 'CAF_NOT_AVAILABLE',
  /**
   * Pack Chile DTE 1.0. The active CAF's folio cursor has
   * exceeded `folio_hasta`; the allocator atomically flipped the row
   * to `status='exhausted'`. The operator must register the next CAF
   * range from the SII portal. SII forbids reusing exhausted folios.
   *
   * Cause carries `{ tenantId, tipoDte, cafId, folioHasta }`.
   */
  CAF_EXHAUSTED: 'CAF_EXHAUSTED',
  /**
   * slice 2 — payment provider credential settings. The admin
   * tried to save a credential map for a rail but included a field key
   * that the rail does not declare in
   * `services/payments/manifest.ts::CREDENTIAL_FIELDS_BY_RAIL`. Tirado
   * por `paymentSettings.updateRail` antes de cualquier persistencia
   * para evitar que campos no declarados aterricen en el blob de
   * settings.
   *
   * Cause carries `{ railId, unknownKey }`.
   */
  PAYMENT_CREDENTIAL_UNKNOWN_FIELD: 'PAYMENT_CREDENTIAL_UNKNOWN_FIELD',
  /**
   * reconciliation matcher could not find any provider
   * statement row matching a POS tender. Carries
   * `{ tenantId, salePaymentId, reference }`. Surfaced from the
   * server-side worker logs and (via translateServerError) the
   * Operations Center mismatch tooltips once  ships the
   * retry UI.
   */
  PAYMENT_RECONCILIATION_NO_MATCH: 'PAYMENT_RECONCILIATION_NO_MATCH',
  /**
   * reconciliation matcher found multiple plausible matches
   * for the same statement row and the AI tie-break path was either
   * disabled, over-budget, or returned a non-decisive answer. Carries
   * `{ tenantId, statementReference, candidates }`. The worker keeps
   * the mismatch surfaced for operator review.
   */
  PAYMENT_RECONCILIATION_AMBIGUOUS: 'PAYMENT_RECONCILIATION_AMBIGUOUS',
  /**
   * AI tie-break call failed (provider unavailable, budget
   * exceeded, module off) AND the matcher had to degrade to a
   * deterministic suggestion. Operator-visible warning; not a fatal
   * error. Carries `{ tenantId, reason }` where reason is one of
   * `'ai-disabled' | 'ai-budget-exceeded' | 'ai-provider-error'`.
   */
  PAYMENT_RECONCILIATION_AI_DEGRADED: 'PAYMENT_RECONCILIATION_AI_DEGRADED',
  /**
   * admin tried to act on a `payment_outbox` row that does
   * not exist for the active tenant. The lookup is tenant-scoped so a
   * cross-tenant attempt collapses to NOT_FOUND (not FORBIDDEN) — never
   * leak existence across tenants. Mirrors `HARDWARE_OUTBOX_NOT_FOUND`.
   *
   * Cause carries `{ tenantId, outboxId }`.
   */
  PAYMENT_OUTBOX_NOT_FOUND: 'PAYMENT_OUTBOX_NOT_FOUND',
  /**
   * admin tried to retry a `payment_outbox` row that is in
   * a terminal status the matcher should not undo via a retry gesture
   * (today this is just `settled`; the operator can still use
   * mark-settled to reverse-confirm if needed). Cause carries
   * `{ outboxId, currentStatus }` for the UI hint.
   */
  PAYMENT_OUTBOX_NOT_RETRIABLE: 'PAYMENT_OUTBOX_NOT_RETRIABLE',
  PAYMENT_PROPOSAL_NOT_FOUND: 'PAYMENT_PROPOSAL_NOT_FOUND',
  PAYMENT_PROPOSAL_NOT_PENDING: 'PAYMENT_PROPOSAL_NOT_PENDING',
  PAYMENT_PROPOSAL_STALE: 'PAYMENT_PROPOSAL_STALE',
  /** Static QR presentation lookups are tenant-scoped; a foreign id reads as missing. */
  PAYMENT_PRESENTATION_NOT_FOUND: 'PAYMENT_PRESENTATION_NOT_FOUND',
  /** The presentation was already linked to a sale or closed by an admin. */
  PAYMENT_PRESENTATION_UNAVAILABLE: 'PAYMENT_PRESENTATION_UNAVAILABLE',
  PAYMENT_PRESENTATION_OTHER_SITE: 'PAYMENT_PRESENTATION_OTHER_SITE',
  PAYMENT_PRESENTATION_AMOUNT_MISMATCH: 'PAYMENT_PRESENTATION_AMOUNT_MISMATCH',
  PAYMENT_PRESENTATION_TENDER_INVALID: 'PAYMENT_PRESENTATION_TENDER_INVALID',
  PAYMENT_PRESENTATION_LINKED: 'PAYMENT_PRESENTATION_LINKED',
  /**
   * admin tried to act on a `restaurant_tables` row that
   * does not exist for the active tenant. The lookup is tenant-scoped
   * so a cross-tenant attempt collapses to NOT_FOUND (not FORBIDDEN) —
   * never leak existence across tenants. Mirrors the
   * `PAYMENT_OUTBOX_NOT_FOUND` pattern.
   */
  RESTAURANT_MODIFIER_UNAVAILABLE: 'RESTAURANT_MODIFIER_UNAVAILABLE',
  RESTAURANT_MODIFIER_APPROVAL_REQUIRED: 'RESTAURANT_MODIFIER_APPROVAL_REQUIRED',
  RESTAURANT_MODIFIER_CHANGED: 'RESTAURANT_MODIFIER_CHANGED',
  RESTAURANT_MODIFIER_LIMIT_REACHED: 'RESTAURANT_MODIFIER_LIMIT_REACHED',
  RESTAURANT_MODIFIER_NAME_DUPLICATE: 'RESTAURANT_MODIFIER_NAME_DUPLICATE',
  RESTAURANT_MODIFIER_GROUP_INVALID: 'RESTAURANT_MODIFIER_GROUP_INVALID',
  RESTAURANT_MODIFIER_GROUP_LIMIT_REACHED: 'RESTAURANT_MODIFIER_GROUP_LIMIT_REACHED',
  RESTAURANT_MODIFIER_GROUP_NAME_DUPLICATE: 'RESTAURANT_MODIFIER_GROUP_NAME_DUPLICATE',
  RESTAURANT_MODIFIER_GROUP_SELECTION_INVALID: 'RESTAURANT_MODIFIER_GROUP_SELECTION_INVALID',
  RESTAURANT_MODIFIER_GROUP_PRODUCT_UNAVAILABLE: 'RESTAURANT_MODIFIER_GROUP_PRODUCT_UNAVAILABLE',
  RESTAURANT_TABLE_NOT_FOUND: 'RESTAURANT_TABLE_NOT_FOUND',
  /**
   * partial-unique conflict on `(tenant_id, site_id, name)`
   * among active `restaurant_tables` rows. Archived rows are excluded
   * from the unique index so the same display name can be re-created
   * after archiving the original. Cause carries `{ siteId, name }`.
   */
  RESTAURANT_TABLE_NAME_DUPLICATE: 'RESTAURANT_TABLE_NAME_DUPLICATE',
  /** A site reached the bounded active table catalog exposed operationally. */
  RESTAURANT_TABLE_LIMIT_REACHED: 'RESTAURANT_TABLE_LIMIT_REACHED',
  /** An open service or legacy draft references the table, so archival would hide live work. */
  RESTAURANT_TABLE_HAS_OPEN_SERVICE: 'RESTAURANT_TABLE_HAS_OPEN_SERVICE',
  /** Disabling dine-in would hide an open service or table-linked draft from operational UI. */
  RESTAURANT_MODULE_HAS_OPEN_WORK: 'RESTAURANT_MODULE_HAS_OPEN_WORK',
  /** A second check attempted to redefine the party size of an open visit. */
  RESTAURANT_SERVICE_GUEST_COUNT_CONFLICT: 'RESTAURANT_SERVICE_GUEST_COUNT_CONFLICT',
  /** Persisted restaurant service/check rows contradict their sale lifecycle. */
  RESTAURANT_SERVICE_STATE_INVALID: 'RESTAURANT_SERVICE_STATE_INVALID',
  /** Party size is greater than the configured capacity of the selected table. */
  RESTAURANT_SERVICE_CAPACITY_EXCEEDED: 'RESTAURANT_SERVICE_CAPACITY_EXCEEDED',
  /** Per-line operational metadata does not cover the sale cart exactly once. */
  RESTAURANT_SERVICE_LINES_INVALID: 'RESTAURANT_SERVICE_LINES_INVALID',
  /** A line references a diner outside the submitted restaurant service. */
  RESTAURANT_SERVICE_DINER_INVALID: 'RESTAURANT_SERVICE_DINER_INVALID',
  /** A normalized restaurant check cannot be detached into free-text mode. */
  RESTAURANT_SERVICE_TABLE_REQUIRED: 'RESTAURANT_SERVICE_TABLE_REQUIRED',
  /** The bounded open-service projection reached a check, line, round or modifier ceiling. */
  RESTAURANT_SERVICE_LIMIT_REACHED: 'RESTAURANT_SERVICE_LIMIT_REACHED',
  /** Moving/splitting would invent a cross-table diner allocation. */
  RESTAURANT_SERVICE_PARTY_REASSIGNMENT_REQUIRED: 'RESTAURANT_SERVICE_PARTY_REASSIGNMENT_REQUIRED',
  /** A table marker needs an open service, and the table has none. */
  RESTAURANT_SERVICE_NOT_OPEN: 'RESTAURANT_SERVICE_NOT_OPEN',
  /** A check of the table is resumed on a register, so its lines cannot move. */
  RESTAURANT_SPLIT_CHECK_IN_USE: 'RESTAURANT_SPLIT_CHECK_IN_USE',
  /** The regroup plan no longer matches the table's open checks and lines. */
  RESTAURANT_SPLIT_STALE: 'RESTAURANT_SPLIT_STALE',
  /** Splitting by diner needs lines from at least two diners. */
  RESTAURANT_SPLIT_SINGLE_DINER: 'RESTAURANT_SPLIT_SINGLE_DINER',
  /** Lines cannot move between checks priced at different tiers or billed to different customers. */
  RESTAURANT_SPLIT_TERMS_DIFFER: 'RESTAURANT_SPLIT_TERMS_DIFFER',

  // --- kitchen display ---
  /**
   * `kds_orders` row not found for the (tenant, id) pair.
   * Mirrors the cross-tenant collapse contract: a card from another
   * tenant returns NOT_FOUND with this code so existence never leaks.
   * Also raised by `markReady` / `recall` when the row has already
   * been deleted by a racing `discardDraft` or `voidSale`.
   */
  KDS_ORDER_NOT_FOUND: 'KDS_ORDER_NOT_FOUND',
  /**
   * `kds.recall` was called on a row whose status is not
   * `ready`. Cause carries the actual `currentStatus` so the UI can
   * render the right toast.
   */
  KDS_ORDER_NOT_READY: 'KDS_ORDER_NOT_READY',
  KDS_SNAPSHOT_INVALID: 'KDS_SNAPSHOT_INVALID',
  KDS_CONFIGURATION_INVALID: 'KDS_CONFIGURATION_INVALID',
  KDS_STATION_IN_USE: 'KDS_STATION_IN_USE',
  KDS_LINE_NOT_FOUND: 'KDS_LINE_NOT_FOUND',
  KDS_LINE_STATE_INVALID: 'KDS_LINE_STATE_INVALID',
  KDS_ORDER_LIMIT_EXCEEDED: 'KDS_ORDER_LIMIT_EXCEEDED',

  // --- credit sales domain ---
  /**
   * `completeSale` refused the credit-sale payload because the projected
   * balance (`currentBalance + grandTotal`) would exceed the customer's
   * configured `creditLimit`. `details` carries
   * `{ creditLimit, currentBalance, projectedBalance, attemptedAmount }`
   * so the cashier UI can render a precise "Cupo superado por $X" toast
   * and offer the admin-override checkbox without an extra round-trip.
   * The override path bypasses this throw entirely.
   */
  CREDIT_LIMIT_EXCEEDED: 'CREDIT_LIMIT_EXCEEDED',
  /**
   * `completeSale` received `paymentMethod === 'credit'` without a
   * `customerId`. Credit sales are per-customer by definition; the
   * UI's payment-method tile is gated to hide the credit choice when
   * no customer is attached, so this code is a server-side guard
   * against drift / direct API consumers.
   */
  CREDIT_SALE_CUSTOMER_REQUIRED: 'CREDIT_SALE_CUSTOMER_REQUIRED',
  /**
   * A non-admin caller set `creditOverride: true` on `sales.create`.
   * Only admins can bypass the cupo limit; the router rejects manager
   * and cashier callers at the input layer before the sale tx runs.
   */
  CREDIT_OVERRIDE_FORBIDDEN: 'CREDIT_OVERRIDE_FORBIDDEN',
  /**
   * A caller without credit-lending authority attempted to complete a
   * sale with `paymentMethod === 'credit'`. Managers and admins can lend
   * credit; cashiers need the follow-up approval queue before they can
   * request an admin co-sign in-app.
   */
  CREDIT_SALE_FORBIDDEN: 'CREDIT_SALE_FORBIDDEN',
  /**
   * refund of a sale that included a credit tender (split
   * cash + credit, "apartado") is not yet supported because reversing
   * a partial-credit sale requires reversing both the cash session
   * movement and the customer-ledger entry, with operator-facing copy
   * for partial reversals. The dedicated flow lives behind a future
   * ticket; until it lands, `returnSale` blocks the refund with this
   * code so an operator cannot leave a half-reversed sale in the DB.
   */
  REFUND_PARTIAL_CREDIT_NOT_SUPPORTED: 'REFUND_PARTIAL_CREDIT_NOT_SUPPORTED',
  /**
   * `recordCreditSaleLedger` refused a non-positive /
   * non-finite credit amount. The completeSale resolver already
   * rounds + validates earlier, so this surfaces as a defensive
   * guard against a caller that bypasses the application service.
   * `details` carries `{ creditAmount, customerId }`.
   */
  CREDIT_LEDGER_INVALID_AMOUNT: 'CREDIT_LEDGER_INVALID_AMOUNT',
  CUSTOMER_LEDGER_INVALID_AMOUNT: 'CUSTOMER_LEDGER_INVALID_AMOUNT',
  /** A payment taken at the register is larger than the customer's debt. */
  CUSTOMER_TILL_PAYMENT_EXCEEDS_BALANCE: 'CUSTOMER_TILL_PAYMENT_EXCEEDS_BALANCE',

  // --- inventory transformations ---
  TRANSFORMATION_RECIPE_NOT_FOUND: 'TRANSFORMATION_RECIPE_NOT_FOUND',
  TRANSFORMATION_RECIPE_INACTIVE: 'TRANSFORMATION_RECIPE_INACTIVE',
  TRANSFORMATION_RECIPE_STALE_VERSION: 'TRANSFORMATION_RECIPE_STALE_VERSION',
  TRANSFORMATION_RECIPE_DUPLICATE_PRODUCT: 'TRANSFORMATION_RECIPE_DUPLICATE_PRODUCT',
  TRANSFORMATION_RECIPE_NAME_DUPLICATE: 'TRANSFORMATION_RECIPE_NAME_DUPLICATE',
  TRANSFORMATION_SITE_NOT_FOUND: 'TRANSFORMATION_SITE_NOT_FOUND',
  TRANSFORMATION_PRODUCT_NOT_FOUND: 'TRANSFORMATION_PRODUCT_NOT_FOUND',
  TRANSFORMATION_INPUT_MISMATCH: 'TRANSFORMATION_INPUT_MISMATCH',
  TRANSFORMATION_OUTPUT_MISMATCH: 'TRANSFORMATION_OUTPUT_MISMATCH',
  TRANSFORMATION_LOT_REQUIRED: 'TRANSFORMATION_LOT_REQUIRED',
  TRANSFORMATION_LOT_NOT_ALLOWED: 'TRANSFORMATION_LOT_NOT_ALLOWED',
  TRANSFORMATION_LOT_NOT_VENDABLE: 'TRANSFORMATION_LOT_NOT_VENDABLE',
  TRANSFORMATION_SERIAL_UNSUPPORTED: 'TRANSFORMATION_SERIAL_UNSUPPORTED',
  TRANSFORMATION_PHARMACY_UNSUPPORTED: 'TRANSFORMATION_PHARMACY_UNSUPPORTED',
  TRANSFORMATION_INSUFFICIENT_STOCK: 'TRANSFORMATION_INSUFFICIENT_STOCK',
  TRANSFORMATION_NOT_FOUND: 'TRANSFORMATION_NOT_FOUND',
  TRANSFORMATION_NOT_COMPLETED: 'TRANSFORMATION_NOT_COMPLETED',
  TRANSFORMATION_OUTPUT_CONSUMED: 'TRANSFORMATION_OUTPUT_CONSUMED',
  TRANSFORMATION_INPUT_CHANGED: 'TRANSFORMATION_INPUT_CHANGED',
  TRANSFORMATION_COST_CHANGED: 'TRANSFORMATION_COST_CHANGED',
  TRANSFORMATION_COST_OUT_OF_RANGE: 'TRANSFORMATION_COST_OUT_OF_RANGE',
  TRANSFORMATION_OUTPUT_LOT_EXISTS: 'TRANSFORMATION_OUTPUT_LOT_EXISTS',
  TRANSFORMATION_WASTE_EXCEEDS_INPUT: 'TRANSFORMATION_WASTE_EXCEEDS_INPUT',

  // ---  optimistic concurrency ---
  /**
   * a catalog `*.update` mutation (products / customers /
   * providers / categories / tenant locale) received a `version` that no
   * longer matches the stored row, meaning another tab or operator already
   * saved an edit. The write is rejected instead of silently clobbering the
   * other change; the renderer reloads the row (now carrying the new
   * version) before letting the operator retry. Guards the *live-edit*
   * layer — distinct from ADR-0004's sync-layer auto-LWW reconciliation.
   * `details` carries `{ entity, suppliedVersion }`. The renderer reloads the
   * row to fetch the current version instead of doing an extra server read in
   * the failed UPDATE path.
   */
  STALE_VERSION: 'STALE_VERSION',

  // --- site quick keys ---
  QUICK_KEY_PRODUCT_INVALID: 'QUICK_KEY_PRODUCT_INVALID',
  QUICK_KEY_UNIT_INVALID: 'QUICK_KEY_UNIT_INVALID',
  QUICK_KEY_DUPLICATE: 'QUICK_KEY_DUPLICATE',
  QUICK_KEY_LIMIT_REACHED: 'QUICK_KEY_LIMIT_REACHED',
  QUICK_KEY_NOT_FOUND: 'QUICK_KEY_NOT_FOUND',
  QUICK_KEY_ORDER_INVALID: 'QUICK_KEY_ORDER_INVALID',

  // --- site transfer destinations ---
  TRANSFER_DESTINATION_ACCOUNT_INVALID: 'TRANSFER_DESTINATION_ACCOUNT_INVALID',
  TRANSFER_DESTINATION_BANK_REQUIRED: 'TRANSFER_DESTINATION_BANK_REQUIRED',
  TRANSFER_DESTINATION_QR_INVALID: 'TRANSFER_DESTINATION_QR_INVALID',
  TRANSFER_DESTINATION_DUPLICATE: 'TRANSFER_DESTINATION_DUPLICATE',
  TRANSFER_DESTINATION_LIMIT_REACHED: 'TRANSFER_DESTINATION_LIMIT_REACHED',
  TRANSFER_DESTINATION_NOT_FOUND: 'TRANSFER_DESTINATION_NOT_FOUND',
  TRANSFER_DESTINATION_ORDER_INVALID: 'TRANSFER_DESTINATION_ORDER_INVALID',
  TRANSFER_RECONCILIATION_INVALID_STATE: 'TRANSFER_RECONCILIATION_INVALID_STATE',
  TRANSFER_RESOLUTION_IDEMPOTENCY_CONFLICT: 'TRANSFER_RESOLUTION_IDEMPOTENCY_CONFLICT',

  // --- register handoff and guided close ---
  CASH_HANDOFF_NOT_FOUND: 'CASH_HANDOFF_NOT_FOUND',
  CASH_HANDOFF_NOT_PENDING: 'CASH_HANDOFF_NOT_PENDING',
  CASH_HANDOFF_SAME_CASHIER: 'CASH_HANDOFF_SAME_CASHIER',
  CASH_HANDOFF_RECIPIENT_INVALID: 'CASH_HANDOFF_RECIPIENT_INVALID',
  CASH_HANDOFF_RECIPIENT_MISMATCH: 'CASH_HANDOFF_RECIPIENT_MISMATCH',
  CASH_HANDOFF_PIN_REQUIRED: 'CASH_HANDOFF_PIN_REQUIRED',
  CASH_HANDOFF_PIN_INVALID: 'CASH_HANDOFF_PIN_INVALID',
  CASH_DIFFERENCE_NOT_EXPLAINABLE: 'CASH_DIFFERENCE_NOT_EXPLAINABLE',
  CASHIER_CLOSING_NOTE_NOT_ALLOWED: 'CASHIER_CLOSING_NOTE_NOT_ALLOWED',
  CASHIER_CLOSING_NOTE_ALREADY_RECORDED: 'CASHIER_CLOSING_NOTE_ALREADY_RECORDED',
  CASHIER_CLOSING_NOTE_WINDOW_EXPIRED: 'CASHIER_CLOSING_NOTE_WINDOW_EXPIRED',
  SALE_CARRY_OVER_INVALID: 'SALE_CARRY_OVER_INVALID',
  PURCHASE_VOID_PAYABLE_LINKED: 'PURCHASE_VOID_PAYABLE_LINKED',
  PURCHASE_PROVIDER_IS_ELECTRONIC_INVOICER: 'PURCHASE_PROVIDER_IS_ELECTRONIC_INVOICER',
  PURCHASE_PROVIDER_TAX_ID_INVALID: 'PURCHASE_PROVIDER_TAX_ID_INVALID',
  PURCHASE_PROVIDER_ADDRESS_INCOMPLETE: 'PURCHASE_PROVIDER_ADDRESS_INCOMPLETE',
  PURCHASE_DSE_UNSUPPORTED_COUNTRY: 'PURCHASE_DSE_UNSUPPORTED_COUNTRY',
  PURCHASE_DSE_IMMUTABLE: 'PURCHASE_DSE_IMMUTABLE',
  PURCHASE_XML_INVALID: 'PURCHASE_XML_INVALID',
  PURCHASE_SUPPLIER_CUFE_DUPLICATE: 'PURCHASE_SUPPLIER_CUFE_DUPLICATE',
  VAT_RATE_NAME_DUPLICATE: 'VAT_RATE_NAME_DUPLICATE',
  /** A manager read profitability while the tenant has not opted managers in. */
  PROFIT_REPORT_FORBIDDEN: 'PROFIT_REPORT_FORBIDDEN',
} as const;
