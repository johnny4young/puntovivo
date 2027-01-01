//! tRPC v11 plain-JSON HTTP router with Strangler Fig routing table and
//! transparent mixed-batch splitting between Rust and upstream Fastify.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode, header};
use axum::response::IntoResponse;
use http_body_util::{BodyExt, LengthLimitError};
use pv_db::customer_catalogs::CustomerCatalogKind;
use serde_json::{Map, Value};

use crate::AppState;
use crate::context::{
    RequestContext, build_request_context_and_csrf, confine_to_paired_site, require_tenant,
};
use crate::error::{TrpcCode, TrpcError, wrap_success};
use crate::procedures::{self, ProcedureKind, ProcedureOutcome};

const MAX_TRPC_RAW_PATH_LEN: usize = 1024;
const MAX_TRPC_BATCH_SIZE: usize = 64;

fn is_valid_procedure_path(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= 128
        && !segment.starts_with('.')
        && !segment.ends_with('.')
        && !segment.contains("..")
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_')
}

/// Procedures implemented natively in Rust.
pub const NATIVE_PROCEDURES: &[(&str, ProcedureKind)] = &[
    ("health.check", ProcedureKind::Query),
    ("auth.login", ProcedureKind::Mutation),
    ("auth.me", ProcedureKind::Query),
    ("auth.refresh", ProcedureKind::Mutation),
    ("auth.logout", ProcedureKind::Mutation),
    ("auth.switchableCashiers", ProcedureKind::Query),
    ("auth.switchStaff", ProcedureKind::Mutation),
    ("auth.changePassword", ProcedureKind::Mutation),
    ("auth.registerDevice", ProcedureKind::Mutation),
    ("auth.recoveryCodeStatus", ProcedureKind::Query),
    ("auth.updateAccountRecoveryPolicy", ProcedureKind::Mutation),
    ("auth.acknowledgeEmergencyRecovery", ProcedureKind::Mutation),
    ("auth.generateRecoveryCode", ProcedureKind::Mutation),
    ("auth.confirmRecoveryCodes", ProcedureKind::Mutation),
    ("auth.recoverWithCode", ProcedureKind::Mutation),
    ("auth.setupStatus", ProcedureKind::Query),
    ("auth.completeSetup", ProcedureKind::Mutation),
    ("sites.list", ProcedureKind::Query),
    ("sites.create", ProcedureKind::Mutation),
    ("sites.update", ProcedureKind::Mutation),
    ("sites.listLocationAssignments", ProcedureKind::Query),
    ("sites.replaceLocationAssignments", ProcedureKind::Mutation),
    ("sites.delete", ProcedureKind::Mutation),
    ("sequentials.list", ProcedureKind::Query),
    ("sequentials.upsert", ProcedureKind::Mutation),
    ("sequentials.delete", ProcedureKind::Mutation),
    ("modules.getEffective", ProcedureKind::Query),
    ("modules.list", ProcedureKind::Query),
    ("modules.setActive", ProcedureKind::Mutation),
    ("modules.applyPreset", ProcedureKind::Mutation),
    ("tenantLocale.get", ProcedureKind::Query),
    ("tenantLocale.listCountries", ProcedureKind::Query),
    ("tenantLocale.listCurrencies", ProcedureKind::Query),
    ("tenantLocale.update", ProcedureKind::Mutation),
    ("users.list", ProcedureKind::Query),
    ("users.create", ProcedureKind::Mutation),
    ("users.update", ProcedureKind::Mutation),
    ("users.resetPassword", ProcedureKind::Mutation),
    ("users.setStaffPin", ProcedureKind::Mutation),
    ("cashSessions.getActive", ProcedureKind::Query),
    ("cashSessions.listRecent", ProcedureKind::Query),
    ("cashSessions.report", ProcedureKind::Query),
    ("cashSessions.movements", ProcedureKind::Query),
    ("cashSessions.pendingChecks", ProcedureKind::Query),
    ("cashSessions.registerAssignments", ProcedureKind::Query),
    ("cashSessions.open", ProcedureKind::Mutation),
    ("cashSessions.close", ProcedureKind::Mutation),
    ("cashSessions.recordMovement", ProcedureKind::Mutation),
    ("cashSessions.myPace", ProcedureKind::Query),
    ("cashSessions.mySigner", ProcedureKind::Query),
    ("cashSessions.myShiftSummary", ProcedureKind::Query),
    ("cashSessions.pace", ProcedureKind::Query),
    ("cashSessions.dayCloseSummary", ProcedureKind::Query),
    ("cashSessions.pendingHandoffs", ProcedureKind::Query),
    ("cashSessions.startHandoff", ProcedureKind::Mutation),
    ("cashSessions.receiveHandoff", ProcedureKind::Mutation),
    ("cashSessions.explainDifference", ProcedureKind::Mutation),
    (
        "cashSessions.submitCashierClosingNote",
        ProcedureKind::Mutation,
    ),
    ("categories.list", ProcedureKind::Query),
    ("categories.getById", ProcedureKind::Query),
    ("categories.tree", ProcedureKind::Query),
    ("categories.create", ProcedureKind::Mutation),
    ("categories.update", ProcedureKind::Mutation),
    ("categories.delete", ProcedureKind::Mutation),
    ("products.list", ProcedureKind::Query),
    ("products.getById", ProcedureKind::Query),
    ("products.search", ProcedureKind::Query),
    ("products.lookupByBarcode", ProcedureKind::Query),
    ("products.create", ProcedureKind::Mutation),
    ("products.update", ProcedureKind::Mutation),
    ("products.delete", ProcedureKind::Mutation),
    ("products.categoryCounts", ProcedureKind::Query),
    ("products.topSelling", ProcedureKind::Query),
    ("products.getVariantMatrix", ProcedureKind::Query),
    ("products.getBundleComponents", ProcedureKind::Query),
    ("products.createVariantMatrix", ProcedureKind::Mutation),
    ("products.setBundleComponents", ProcedureKind::Mutation),
    ("customers.list", ProcedureKind::Query),
    ("customers.getById", ProcedureKind::Query),
    ("customers.search", ProcedureKind::Query),
    ("customers.create", ProcedureKind::Mutation),
    ("customers.update", ProcedureKind::Mutation),
    ("customerLedger.list", ProcedureKind::Query),
    ("customerLedger.getBalance", ProcedureKind::Query),
    ("customerLedger.addPayment", ProcedureKind::Mutation),
    ("customerLedger.addTillPayment", ProcedureKind::Mutation),
    ("customerLedger.addAdjustment", ProcedureKind::Mutation),
    ("quotations.create", ProcedureKind::Mutation),
    ("quotations.list", ProcedureKind::Query),
    ("quotations.getById", ProcedureKind::Query),
    ("quotations.updateStatus", ProcedureKind::Mutation),
    ("quotations.delete", ProcedureKind::Mutation),
    ("quickKeys.list", ProcedureKind::Query),
    ("quickKeys.set", ProcedureKind::Mutation),
    ("quickKeys.reorder", ProcedureKind::Mutation),
    ("quickKeys.remove", ProcedureKind::Mutation),
    ("quickKeys.importLocal", ProcedureKind::Mutation),
    ("cashCloseSettings.get", ProcedureKind::Query),
    ("cashCloseSettings.update", ProcedureKind::Mutation),
    ("sales.list", ProcedureKind::Query),
    ("sales.getById", ProcedureKind::Query),
    ("sales.create", ProcedureKind::Mutation),
    ("sales.update", ProcedureKind::Mutation),
    ("sales.void", ProcedureKind::Mutation),
    ("sales.summary", ProcedureKind::Query),
    ("sales.findByReceipt", ProcedureKind::Query),
    ("sales.quotePromotions", ProcedureKind::Query),
    ("sales.listDrafts", ProcedureKind::Query),
    ("sales.electronicInvoiceAvailability", ProcedureKind::Query),
    ("sales.returnableToday", ProcedureKind::Query),
    ("sales.getForReprint", ProcedureKind::Mutation),
    ("sales.carryOver", ProcedureKind::Mutation),
    ("sales.changeTable", ProcedureKind::Mutation),
    ("sales.splitDraft", ProcedureKind::Mutation),
    ("sales.previewDiscard", ProcedureKind::Query),
    ("sales.resume", ProcedureKind::Mutation),
    ("sales.suspend", ProcedureKind::Mutation),
    ("sales.discardDraft", ProcedureKind::Mutation),
    ("sales.completeDraft", ProcedureKind::Mutation),
    ("sales.previewReturn", ProcedureKind::Query),
    ("sales.returnSale", ProcedureKind::Mutation),
    ("companies.getCurrent", ProcedureKind::Query),
    ("companies.getPricingSettings", ProcedureKind::Query),
    ("companies.acknowledgeSetup", ProcedureKind::Mutation),
    ("companies.upsert", ProcedureKind::Mutation),
    ("companies.setLogo", ProcedureKind::Mutation),
    ("companies.updatePriceIncludesTax", ProcedureKind::Mutation),
    ("companies.updateTelemetryOptIn", ProcedureKind::Mutation),
    ("discountSettings.get", ProcedureKind::Query),
    ("discountSettings.update", ProcedureKind::Mutation),
    ("surfaces.list", ProcedureKind::Query),
    ("whatsNew.listUnseen", ProcedureKind::Query),
    ("whatsNew.markSeen", ProcedureKind::Mutation),
    ("whatsNew.publish", ProcedureKind::Mutation),
    ("kds.list", ProcedureKind::Query),
    ("kds.markReady", ProcedureKind::Mutation),
    ("kds.recall", ProcedureKind::Mutation),
    ("kds.transitionLine", ProcedureKind::Mutation),
    ("kds.resend", ProcedureKind::Mutation),
    ("kds.stations", ProcedureKind::Query),
    ("kds.routingTargets", ProcedureKind::Query),
    ("kds.saveStation", ProcedureKind::Mutation),
    ("kds.saveRoutingRule", ProcedureKind::Mutation),
    ("kds.removeRoutingRule", ProcedureKind::Mutation),
    ("restaurantModifiers.list", ProcedureKind::Query),
    ("restaurantModifiers.save", ProcedureKind::Mutation),
    ("restaurantModifiers.groups", ProcedureKind::Query),
    ("restaurantModifiers.productGroups", ProcedureKind::Query),
    ("restaurantModifiers.saveGroup", ProcedureKind::Mutation),
    ("restaurantModifiers.getBomComponents", ProcedureKind::Query),
    ("restaurantServices.getTableState", ProcedureKind::Query),
    (
        "restaurantServices.setBillRequested",
        ProcedureKind::Mutation,
    ),
    (
        "restaurantServices.setPendingRound",
        ProcedureKind::Mutation,
    ),
    ("restaurantServices.getPrecheck", ProcedureKind::Query),
    ("restaurantServices.printPrecheck", ProcedureKind::Mutation),
    ("restaurantServices.openCheck", ProcedureKind::Mutation),
    ("restaurantServices.addRound", ProcedureKind::Mutation),
    ("restaurantServices.splitEqual", ProcedureKind::Mutation),
    (
        "restaurantServices.splitSharedLine",
        ProcedureKind::Mutation,
    ),
    ("restaurantServices.regroupChecks", ProcedureKind::Mutation),
    ("restaurantSettings.get", ProcedureKind::Query),
    ("restaurantSettings.update", ProcedureKind::Mutation),
    ("restaurantTables.list", ProcedureKind::Query),
    ("restaurantTables.listWithDraftStatus", ProcedureKind::Query),
    ("restaurantTables.listSummary", ProcedureKind::Query),
    ("restaurantTables.getById", ProcedureKind::Query),
    ("restaurantTables.create", ProcedureKind::Mutation),
    ("restaurantTables.update", ProcedureKind::Mutation),
    ("restaurantTables.archive", ProcedureKind::Mutation),
    ("productSerials.receive", ProcedureKind::Mutation),
    ("productSerials.list", ProcedureKind::Query),
    ("productSerials.hasTrackedProducts", ProcedureKind::Query),
    ("productSerials.lookup", ProcedureKind::Query),
    ("transferDestinations.list", ProcedureKind::Query),
    ("transferDestinations.set", ProcedureKind::Mutation),
    ("transferDestinations.reorder", ProcedureKind::Mutation),
    ("transferDestinations.remove", ProcedureKind::Mutation),
    ("transferDestinations.forCharge", ProcedureKind::Query),
    ("dataRetention.get", ProcedureKind::Query),
    ("dataRetention.preview", ProcedureKind::Query),
    ("dataRetention.update", ProcedureKind::Mutation),
    ("dataRetention.runNow", ProcedureKind::Mutation),
    ("fiscalNumbering.list", ProcedureKind::Query),
    ("fiscalNumbering.usage", ProcedureKind::Query),
    ("fiscalNumbering.create", ProcedureKind::Mutation),
    ("fiscalNumbering.activate", ProcedureKind::Mutation),
    ("fiscalNumbering.retire", ProcedureKind::Mutation),
    ("fiscalNumbering.remove", ProcedureKind::Mutation),
    ("deliveryOrders.list", ProcedureKind::Query),
    ("deliveryOrders.counts", ProcedureKind::Query),
    ("deliveryOrders.get", ProcedureKind::Query),
    ("deliveryOrders.saleOptions", ProcedureKind::Query),
    ("deliveryOrders.create", ProcedureKind::Mutation),
    ("deliveryOrders.createFromSale", ProcedureKind::Mutation),
    ("deliveryOrders.advance", ProcedureKind::Mutation),
    ("reservations.list", ProcedureKind::Query),
    ("reservations.get", ProcedureKind::Query),
    ("reservations.create", ProcedureKind::Mutation),
    ("reservations.update", ProcedureKind::Mutation),
    ("reservations.advance", ProcedureKind::Mutation),
    ("employeeShifts.current", ProcedureKind::Query),
    ("employeeShifts.clockIn", ProcedureKind::Mutation),
    ("employeeShifts.clockOut", ProcedureKind::Mutation),
    ("employeeShifts.breaks.current", ProcedureKind::Query),
    ("employeeShifts.breaks.start", ProcedureKind::Mutation),
    ("employeeShifts.breaks.end", ProcedureKind::Mutation),
    ("employeeShifts.schedule.context", ProcedureKind::Query),
    ("employeeShifts.schedule.list", ProcedureKind::Query),
    ("employeeShifts.schedule.create", ProcedureKind::Mutation),
    ("employeeShifts.schedule.update", ProcedureKind::Mutation),
    ("employeeShifts.schedule.cancel", ProcedureKind::Mutation),
    ("employeeShifts.attendance.list", ProcedureKind::Query),
    ("employeeShifts.attendance.export", ProcedureKind::Query),
    (
        "employeeShifts.attendance.planActual.list",
        ProcedureKind::Query,
    ),
    (
        "employeeShifts.attendance.planActual.candidates",
        ProcedureKind::Query,
    ),
    (
        "employeeShifts.attendance.planActual.record",
        ProcedureKind::Mutation,
    ),
    ("employeeShifts.attendance.costs", ProcedureKind::Query),
    (
        "employeeShifts.attendance.corrections.list",
        ProcedureKind::Query,
    ),
    (
        "employeeShifts.attendance.corrections.create",
        ProcedureKind::Mutation,
    ),
    ("authority.status", ProcedureKind::Query),
    ("authority.createPairingCode", ProcedureKind::Mutation),
    ("authority.consumePairingCode", ProcedureKind::Mutation),
    ("authority.revokeDevice", ProcedureKind::Mutation),
    ("paymentSettings.getAll", ProcedureKind::Query),
    ("paymentSettings.updateRail", ProcedureKind::Mutation),
    ("companion.snapshot", ProcedureKind::Query),
    ("customers.exportPersonalData", ProcedureKind::Mutation),
    (
        "customers.previewPersonalDataDisposition",
        ProcedureKind::Query,
    ),
    ("customers.disposePersonalData", ProcedureKind::Mutation),
    ("customers.delete", ProcedureKind::Mutation),
    ("logos.list", ProcedureKind::Query),
    ("logos.create", ProcedureKind::Mutation),
    ("logos.update", ProcedureKind::Mutation),
    ("logos.delete", ProcedureKind::Mutation),
    ("observability.reportWebVital", ProcedureKind::Mutation),
    ("observability.recentWebVitals", ProcedureKind::Query),
    (
        "observability.reportTaskMeasurement",
        ProcedureKind::Mutation,
    ),
    ("observability.recentTaskMeasurements", ProcedureKind::Query),
    ("providers.list", ProcedureKind::Query),
    ("providers.getById", ProcedureKind::Query),
    ("providers.search", ProcedureKind::Query),
    ("providers.create", ProcedureKind::Mutation),
    ("providers.update", ProcedureKind::Mutation),
    ("providers.delete", ProcedureKind::Mutation),
    ("providers.listCategoryAssignments", ProcedureKind::Query),
    (
        "providers.replaceCategoryAssignments",
        ProcedureKind::Mutation,
    ),
    ("purchases.list", ProcedureKind::Query),
    ("purchases.getById", ProcedureKind::Query),
    ("purchases.create", ProcedureKind::Mutation),
    ("purchases.createFromOrder", ProcedureKind::Mutation),
    ("purchases.returnPurchase", ProcedureKind::Mutation),
    ("purchases.void", ProcedureKind::Mutation),
    ("purchases.getDocument", ProcedureKind::Query),
    ("purchases.setDocument", ProcedureKind::Mutation),
    ("purchases.attachDocument", ProcedureKind::Mutation),
    ("orders.list", ProcedureKind::Query),
    ("orders.getById", ProcedureKind::Query),
    ("orders.create", ProcedureKind::Mutation),
    ("orders.submitDraft", ProcedureKind::Mutation),
    ("orders.void", ProcedureKind::Mutation),
    ("providerPayables.overview", ProcedureKind::Query),
    ("providerPayables.availablePurchases", ProcedureKind::Query),
    ("providerPayables.createInvoice", ProcedureKind::Mutation),
    (
        "providerPayables.createOpeningBalance",
        ProcedureKind::Mutation,
    ),
    ("providerPayables.recordPayment", ProcedureKind::Mutation),
    ("providerPayables.recordCredit", ProcedureKind::Mutation),
    ("vatRates.list", ProcedureKind::Query),
    ("vatRates.getById", ProcedureKind::Query),
    ("vatRates.create", ProcedureKind::Mutation),
    ("vatRates.update", ProcedureKind::Mutation),
    ("vatRates.delete", ProcedureKind::Mutation),
    ("vatRates.search", ProcedureKind::Query),
    ("units.list", ProcedureKind::Query),
    ("units.getById", ProcedureKind::Query),
    ("units.create", ProcedureKind::Mutation),
    ("units.update", ProcedureKind::Mutation),
    ("units.delete", ProcedureKind::Mutation),
    ("units.search", ProcedureKind::Query),
    ("locations.list", ProcedureKind::Query),
    ("locations.getById", ProcedureKind::Query),
    ("locations.create", ProcedureKind::Mutation),
    ("locations.update", ProcedureKind::Mutation),
    ("locations.delete", ProcedureKind::Mutation),
    ("locations.search", ProcedureKind::Query),
    ("dashboard.summary", ProcedureKind::Query),
    ("inventory.listStock", ProcedureKind::Query),
    ("inventory.listMovements", ProcedureKind::Query),
    ("inventory.getMovement", ProcedureKind::Query),
    ("inventory.productStock", ProcedureKind::Query),
    ("inventory.listBalancesBySite", ProcedureKind::Query),
    ("inventory.listEntries", ProcedureKind::Query),
    ("inventory.adjustStock", ProcedureKind::Mutation),
    ("inventory.createMovement", ProcedureKind::Mutation),
    ("inventory.recordEntry", ProcedureKind::Mutation),
    ("inventory.listCountSessions", ProcedureKind::Query),
    ("inventory.getCountSession", ProcedureKind::Query),
    ("inventory.listCountableProducts", ProcedureKind::Query),
    (
        "inventory.listReplenishmentSuggestions",
        ProcedureKind::Query,
    ),
    ("inventory.resolveMovementSource", ProcedureKind::Query),
    ("inventory.createCountSession", ProcedureKind::Mutation),
    ("inventory.saveCountSession", ProcedureKind::Mutation),
    ("inventory.submitCountSession", ProcedureKind::Mutation),
    ("inventory.approveCountSession", ProcedureKind::Mutation),
    ("inventory.rejectCountSession", ProcedureKind::Mutation),
    ("transfers.destinations", ProcedureKind::Query),
    ("transfers.list", ProcedureKind::Query),
    ("transfers.getById", ProcedureKind::Query),
    ("transfers.create", ProcedureKind::Mutation),
    ("transfers.receive", ProcedureKind::Mutation),
    ("transfers.void", ProcedureKind::Mutation),
    ("reports.cash.reconciliation", ProcedureKind::Query),
    ("reports.receivables.negativeBalances", ProcedureKind::Query),
    ("reports.dayClose.preview", ProcedureKind::Query),
    ("reports.dayClose.checklist", ProcedureKind::Query),
    ("reports.dayClose.signoff", ProcedureKind::Query),
    ("reports.dayClose.signoffMetadata", ProcedureKind::Query),
    ("reports.dayClose.signOff", ProcedureKind::Mutation),
    ("reports.fiscal.listIntents", ProcedureKind::Query),
    ("reports.fiscal.list", ProcedureKind::Query),
    ("reports.fiscal.getXml", ProcedureKind::Query),
    ("reports.fiscal.getByCufe", ProcedureKind::Query),
    ("reports.fiscal.retryDocument", ProcedureKind::Mutation),
    ("reports.fiscal.retryIntent", ProcedureKind::Mutation),
    ("reports.diagnostics.preview", ProcedureKind::Query),
    ("reports.diagnostics.export", ProcedureKind::Query),
    ("reports.accounting.settings", ProcedureKind::Query),
    ("reports.accounting.updateAccounts", ProcedureKind::Mutation),
    ("reports.accounting.rememberSite", ProcedureKind::Mutation),
    ("reports.accounting.vouchers", ProcedureKind::Query),
    ("reports.profit.margin", ProcedureKind::Query),
    ("auditLogs.verifyChain", ProcedureKind::Query),
    ("auditLogs.list", ProcedureKind::Query),
    ("auditLogs.sensitiveSummary", ProcedureKind::Query),
    ("promotions.expiryForLots", ProcedureKind::Query),
    ("promotions.list", ProcedureKind::Query),
    ("promotions.create", ProcedureKind::Mutation),
    ("promotions.update", ProcedureKind::Mutation),
    ("promotions.transition", ProcedureKind::Mutation),
    (
        "promotions.activateExpirySuggestion",
        ProcedureKind::Mutation,
    ),
    ("passwordPolicy.get", ProcedureKind::Query),
    ("passwordPolicy.update", ProcedureKind::Mutation),
    ("registerZones.set", ProcedureKind::Mutation),
    ("loyalty.forCustomer", ProcedureKind::Query),
    ("loyalty.settings", ProcedureKind::Query),
    ("loyalty.updateSettings", ProcedureKind::Mutation),
    ("loyalty.adjust", ProcedureKind::Mutation),
    ("identificationTypes.list", ProcedureKind::Query),
    ("identificationTypes.getById", ProcedureKind::Query),
    ("identificationTypes.create", ProcedureKind::Mutation),
    ("identificationTypes.update", ProcedureKind::Mutation),
    ("identificationTypes.delete", ProcedureKind::Mutation),
    ("identificationTypes.search", ProcedureKind::Query),
    ("personTypes.list", ProcedureKind::Query),
    ("personTypes.getById", ProcedureKind::Query),
    ("personTypes.create", ProcedureKind::Mutation),
    ("personTypes.update", ProcedureKind::Mutation),
    ("personTypes.delete", ProcedureKind::Mutation),
    ("personTypes.search", ProcedureKind::Query),
    ("regimeTypes.list", ProcedureKind::Query),
    ("regimeTypes.getById", ProcedureKind::Query),
    ("regimeTypes.create", ProcedureKind::Mutation),
    ("regimeTypes.update", ProcedureKind::Mutation),
    ("regimeTypes.delete", ProcedureKind::Mutation),
    ("regimeTypes.search", ProcedureKind::Query),
    ("clientTypes.list", ProcedureKind::Query),
    ("clientTypes.getById", ProcedureKind::Query),
    ("clientTypes.create", ProcedureKind::Mutation),
    ("clientTypes.update", ProcedureKind::Mutation),
    ("clientTypes.delete", ProcedureKind::Mutation),
    ("clientTypes.search", ProcedureKind::Query),
    ("commercialActivities.list", ProcedureKind::Query),
    ("commercialActivities.getById", ProcedureKind::Query),
    ("commercialActivities.create", ProcedureKind::Mutation),
    ("commercialActivities.update", ProcedureKind::Mutation),
    ("commercialActivities.delete", ProcedureKind::Mutation),
    ("commercialActivities.search", ProcedureKind::Query),
    ("countries.list", ProcedureKind::Query),
    ("countries.getById", ProcedureKind::Query),
    ("countries.create", ProcedureKind::Mutation),
    ("countries.update", ProcedureKind::Mutation),
    ("countries.delete", ProcedureKind::Mutation),
    ("countries.search", ProcedureKind::Query),
    ("departments.list", ProcedureKind::Query),
    ("departments.getById", ProcedureKind::Query),
    ("departments.create", ProcedureKind::Mutation),
    ("departments.update", ProcedureKind::Mutation),
    ("departments.delete", ProcedureKind::Mutation),
    ("departments.search", ProcedureKind::Query),
    ("cities.list", ProcedureKind::Query),
    ("cities.getById", ProcedureKind::Query),
    ("cities.create", ProcedureKind::Mutation),
    ("cities.update", ProcedureKind::Mutation),
    ("cities.delete", ProcedureKind::Mutation),
    ("cities.search", ProcedureKind::Query),
    ("registerIncidents.report", ProcedureKind::Mutation),
    ("registerIncidents.productStock", ProcedureKind::Query),
    ("registerIncidents.latestToday", ProcedureKind::Query),
    ("registerIncidents.listOpen", ProcedureKind::Query),
    ("registerIncidents.resolve", ProcedureKind::Mutation),
    ("lossPrevention.getSettings", ProcedureKind::Query),
    ("lossPrevention.evaluateCheckout", ProcedureKind::Query),
    ("lossPrevention.evaluateShiftAction", ProcedureKind::Query),
    ("lossPrevention.listAlerts", ProcedureKind::Query),
    ("lossPrevention.acknowledgeAlert", ProcedureKind::Mutation),
    ("lossPrevention.updateSettings", ProcedureKind::Mutation),
    ("receiptTemplates.list", ProcedureKind::Query),
    ("receiptTemplates.getById", ProcedureKind::Query),
    ("receiptTemplates.create", ProcedureKind::Mutation),
    ("receiptTemplates.update", ProcedureKind::Mutation),
    ("receiptTemplates.delete", ProcedureKind::Mutation),
    ("receiptTemplates.setDefault", ProcedureKind::Mutation),
    ("receiptTemplates.duplicate", ProcedureKind::Mutation),
    (
        "receiptTemplates.variableAvailability",
        ProcedureKind::Query,
    ),
    ("receiptTemplates.renderPreview", ProcedureKind::Query),
    ("setupReadiness.get", ProcedureKind::Query),
    ("setupReadiness.vertical", ProcedureKind::Query),
    ("setupReadiness.checkout", ProcedureKind::Query),
    ("setupReadiness.firstSale", ProcedureKind::Query),
    ("managerApprovals.availableApprovers", ProcedureKind::Query),
    ("managerApprovals.mine", ProcedureKind::Query),
    ("managerApprovals.queue", ProcedureKind::Query),
    ("managerApprovals.request", ProcedureKind::Mutation),
    ("managerApprovals.decideWithPin", ProcedureKind::Mutation),
    ("managerApprovals.cancel", ProcedureKind::Mutation),
    ("inventoryLots.receive", ProcedureKind::Mutation),
    (
        "inventoryLots.adjustUntouchedUnitCost",
        ProcedureKind::Mutation,
    ),
    ("inventoryLots.list", ProcedureKind::Query),
    ("inventoryLots.expiring", ProcedureKind::Query),
    ("inventoryLots.suggestDiscount", ProcedureKind::Mutation),
    ("inventoryLots.dismissSuggestion", ProcedureKind::Mutation),
    ("inventoryLots.activeSuggestions", ProcedureKind::Query),
    ("inventoryTransformations.listRecipes", ProcedureKind::Query),
    ("inventoryTransformations.getRecipe", ProcedureKind::Query),
    (
        "inventoryTransformations.createRecipe",
        ProcedureKind::Mutation,
    ),
    (
        "inventoryTransformations.updateRecipe",
        ProcedureKind::Mutation,
    ),
    ("inventoryTransformations.list", ProcedureKind::Query),
    ("inventoryTransformations.getById", ProcedureKind::Query),
    ("inventoryTransformations.execute", ProcedureKind::Mutation),
    ("inventoryTransformations.void", ProcedureKind::Mutation),
    ("operations.needsAttention", ProcedureKind::Query),
    ("operations.today", ProcedureKind::Query),
    ("operations.dayCurve", ProcedureKind::Query),
    ("operations.morningRecap", ProcedureKind::Query),
    ("operations.alertsOverview", ProcedureKind::Query),
    ("workforce.assignments", ProcedureKind::Query),
    ("workforce.contracts.context", ProcedureKind::Query),
    ("workforce.contracts.list", ProcedureKind::Query),
    ("workforce.contracts.get", ProcedureKind::Query),
    ("workforce.contracts.events", ProcedureKind::Query),
    ("workforce.contracts.create", ProcedureKind::Mutation),
    ("workforce.contracts.end", ProcedureKind::Mutation),
    ("workforce.contracts.replace", ProcedureKind::Mutation),
    ("workforce.contracts.void", ProcedureKind::Mutation),
    ("workforce.timeOff.employees", ProcedureKind::Query),
    ("workforce.timeOff.list", ProcedureKind::Query),
    ("workforce.timeOff.get", ProcedureKind::Query),
    ("workforce.timeOff.events", ProcedureKind::Query),
    ("workforce.timeOff.create", ProcedureKind::Mutation),
    ("workforce.timeOff.advance", ProcedureKind::Mutation),
    ("workforce.availability.employees", ProcedureKind::Query),
    ("workforce.availability.list", ProcedureKind::Query),
    ("workforce.availability.get", ProcedureKind::Query),
    ("workforce.availability.events", ProcedureKind::Query),
    ("workforce.availability.create", ProcedureKind::Mutation),
    ("workforce.availability.replace", ProcedureKind::Mutation),
    ("workforce.availability.void", ProcedureKind::Mutation),
    ("workforce.shiftSwaps.myShifts", ProcedureKind::Query),
    ("workforce.shiftSwaps.candidates", ProcedureKind::Query),
    ("workforce.shiftSwaps.mine", ProcedureKind::Query),
    ("workforce.shiftSwaps.events", ProcedureKind::Query),
    ("workforce.shiftSwaps.managerInbox", ProcedureKind::Query),
    ("workforce.shiftSwaps.create", ProcedureKind::Mutation),
    ("workforce.shiftSwaps.respond", ProcedureKind::Mutation),
    ("workforce.shiftSwaps.decide", ProcedureKind::Mutation),
    ("workforce.schedulePlans.employees", ProcedureKind::Query),
    ("workforce.schedulePlans.list", ProcedureKind::Query),
    ("workforce.schedulePlans.get", ProcedureKind::Query),
    ("workforce.schedulePlans.create", ProcedureKind::Mutation),
    (
        "workforce.schedulePlans.regenerate",
        ProcedureKind::Mutation,
    ),
    ("workforce.schedulePlans.discard", ProcedureKind::Mutation),
    ("workforce.schedulePlans.publish", ProcedureKind::Mutation),
    ("workforce.payroll.policy.status", ProcedureKind::Query),
    (
        "workforce.payroll.policy.setAnnualOverride",
        ProcedureKind::Mutation,
    ),
    ("workforce.payroll.profiles.list", ProcedureKind::Query),
    ("workforce.payroll.profiles.get", ProcedureKind::Query),
    ("workforce.payroll.profiles.events", ProcedureKind::Query),
    ("workforce.payroll.profiles.create", ProcedureKind::Mutation),
    ("workforce.payroll.profiles.end", ProcedureKind::Mutation),
    (
        "workforce.payroll.profiles.replace",
        ProcedureKind::Mutation,
    ),
    ("workforce.payroll.profiles.void", ProcedureKind::Mutation),
    ("workforce.payroll.periods.list", ProcedureKind::Query),
    ("workforce.payroll.periods.get", ProcedureKind::Query),
    ("workforce.payroll.periods.create", ProcedureKind::Mutation),
    ("workforce.payroll.periods.close", ProcedureKind::Mutation),
    ("workforce.payroll.runs.list", ProcedureKind::Query),
    ("workforce.payroll.runs.get", ProcedureKind::Query),
    ("workforce.payroll.runs.revision", ProcedureKind::Query),
    ("workforce.payroll.runs.preparation", ProcedureKind::Query),
    ("workforce.payroll.runs.create", ProcedureKind::Mutation),
    (
        "workforce.payroll.runs.recalculate",
        ProcedureKind::Mutation,
    ),
    ("workforce.payroll.runs.review", ProcedureKind::Mutation),
    ("workforce.payroll.runs.approve", ProcedureKind::Mutation),
    ("operations.acknowledgeAlert", ProcedureKind::Mutation),
    ("operations.retryAlertDelivery", ProcedureKind::Mutation),
    ("ownerPush.status", ProcedureKind::Query),
    ("ownerPush.subscribe", ProcedureKind::Mutation),
    ("ownerPush.unsubscribe", ProcedureKind::Mutation),
    ("events.getContract", ProcedureKind::Query),
    ("events.listSubscriptions", ProcedureKind::Query),
    ("events.createSubscription", ProcedureKind::Mutation),
    ("events.disableSubscription", ProcedureKind::Mutation),
    ("events.revokeSubscription", ProcedureKind::Mutation),
    ("events.listDeliveries", ProcedureKind::Query),
    ("events.retryDelivery", ProcedureKind::Mutation),
    ("events.peekOutbox", ProcedureKind::Query),
    ("sync.getContract", ProcedureKind::Query),
    ("sync.status", ProcedureKind::Query),
    ("sync.pull", ProcedureKind::Query),
    ("sync.listQueue", ProcedureKind::Query),
    ("sync.addToQueue", ProcedureKind::Mutation),
    ("sync.removeFromQueue", ProcedureKind::Mutation),
    ("sync.listConflicts", ProcedureKind::Query),
    ("sync.resolve", ProcedureKind::Mutation),
    ("sync.push", ProcedureKind::Mutation),
    ("sync.peekOutbox", ProcedureKind::Query),
    ("sync.retry", ProcedureKind::Mutation),
    ("peripherals.list", ProcedureKind::Query),
    ("peripherals.activeForSite", ProcedureKind::Query),
    ("peripherals.renderReceiptHtml", ProcedureKind::Query),
    ("peripherals.renderReceiptShare", ProcedureKind::Query),
    ("peripherals.buildReceiptBytes", ProcedureKind::Query),
    ("peripherals.buildDrawerKickBytes", ProcedureKind::Mutation),
    ("peripherals.peekHardwareOutbox", ProcedureKind::Query),
    ("peripherals.register", ProcedureKind::Mutation),
    ("peripherals.update", ProcedureKind::Mutation),
    ("peripherals.setActive", ProcedureKind::Mutation),
    ("peripherals.test", ProcedureKind::Mutation),
    ("peripherals.remove", ProcedureKind::Mutation),
    ("peripherals.printReceipt", ProcedureKind::Mutation),
    ("peripherals.kickCashDrawer", ProcedureKind::Mutation),
    ("peripherals.retryHardwareOutbox", ProcedureKind::Mutation),
    ("fiscalSettings.getByCountry", ProcedureKind::Query),
    ("fiscalSettings.getActiveCaf", ProcedureKind::Query),
    ("fiscalSettings.updateCo", ProcedureKind::Mutation),
    ("fiscalSettings.updateMx", ProcedureKind::Mutation),
    ("fiscalSettings.updateCl", ProcedureKind::Mutation),
    ("fiscalSettings.checkDianClock", ProcedureKind::Mutation),
    ("products.embeddingHealth", ProcedureKind::Query),
    ("products.semanticSearch", ProcedureKind::Query),
    ("products.regenerateEmbeddings", ProcedureKind::Mutation),
    ("products.suggestCategory", ProcedureKind::Mutation),
    ("upload.uploadInvoice", ProcedureKind::Mutation),
    ("externalOrders.connectors", ProcedureKind::Query),
    ("externalOrders.createConnector", ProcedureKind::Mutation),
    ("externalOrders.updateConnector", ProcedureKind::Mutation),
    ("externalOrders.list", ProcedureKind::Query),
    ("externalOrders.get", ProcedureKind::Query),
    ("externalOrders.quote", ProcedureKind::Query),
    ("externalOrders.receive", ProcedureKind::Mutation),
    ("externalOrders.accept", ProcedureKind::Mutation),
    ("externalOrders.reject", ProcedureKind::Mutation),
    (
        "externalOrders.resolveCancellation",
        ProcedureKind::Mutation,
    ),
    ("payments.getContract", ProcedureKind::Query),
    ("payments.peekOutbox", ProcedureKind::Query),
    ("payments.retryOutbox", ProcedureKind::Mutation),
    ("payments.markSettled", ProcedureKind::Mutation),
    ("payments.reconciliation", ProcedureKind::Query),
    ("payments.methodBreakdown", ProcedureKind::Query),
    ("payments.listProposals", ProcedureKind::Query),
    ("payments.reviewProposal", ProcedureKind::Mutation),
    ("payments.pendingTransfers", ProcedureKind::Query),
    ("payments.transferReconciliation", ProcedureKind::Query),
    ("payments.registerManualDeposit", ProcedureKind::Mutation),
    (
        "payments.resolveTransferReconciliation",
        ProcedureKind::Mutation,
    ),
    ("payments.startPresentation", ProcedureKind::Mutation),
    ("payments.presentation", ProcedureKind::Query),
    ("payments.openPresentations", ProcedureKind::Query),
    ("payments.closePresentation", ProcedureKind::Mutation),
    ("payments.linkPresentation", ProcedureKind::Mutation),
    ("payments.startWalletCharge", ProcedureKind::Mutation),
    ("payments.walletChargeStatus", ProcedureKind::Query),
    ("payments.cancelWalletCharge", ProcedureKind::Mutation),
    ("pharmacy.context", ProcedureKind::Query),
    ("pharmacy.checkoutRequirements", ProcedureKind::Query),
    ("pharmacy.genericAlternatives", ProcedureKind::Query),
    ("pharmacy.listAuthorizations", ProcedureKind::Query),
    ("pharmacy.createAuthorization", ProcedureKind::Mutation),
    ("pharmacy.revokeAuthorization", ProcedureKind::Mutation),
    ("pharmacy.listEvidence", ProcedureKind::Query),
    ("pharmacy.recordEvidence", ProcedureKind::Mutation),
    ("pharmacy.approveEvidence", ProcedureKind::Mutation),
    ("pharmacy.revokeEvidence", ProcedureKind::Mutation),
    ("pharmacy.listRecalls", ProcedureKind::Query),
    ("pharmacy.getRecall", ProcedureKind::Query),
    ("pharmacy.affectedSales", ProcedureKind::Query),
    ("pharmacy.createRecall", ProcedureKind::Mutation),
    ("pharmacy.closeRecall", ProcedureKind::Mutation),
    ("pharmacy.transitionLot", ProcedureKind::Mutation),
    ("pharmacy.destroyLot", ProcedureKind::Mutation),
    ("pharmacy.fractionateLot", ProcedureKind::Mutation),
    ("pharmacy.listFractionations", ProcedureKind::Query),
    ("pharmacy.recordEnvironmentalLog", ProcedureKind::Mutation),
    ("pharmacy.listEnvironmentalLogs", ProcedureKind::Query),
    ("pharmacy.getEnvironmentalReport", ProcedureKind::Query),
    ("pharmacy.importInvimaCatalog", ProcedureKind::Mutation),
    ("pharmacy.searchInvimaCatalog", ProcedureKind::Query),
    ("pharmacy.listFneAuthorizations", ProcedureKind::Query),
    ("pharmacy.createFneAuthorization", ProcedureKind::Mutation),
    ("pharmacy.revokeFneAuthorization", ProcedureKind::Mutation),
    ("pharmacy.getFneMonthlyReport", ProcedureKind::Query),
    ("pharmacy.listCustomerAllergies", ProcedureKind::Query),
    ("pharmacy.addCustomerAllergy", ProcedureKind::Mutation),
    ("pharmacy.removeCustomerAllergy", ProcedureKind::Mutation),
    ("launchMigration.previewProducts", ProcedureKind::Mutation),
    ("launchMigration.importProducts", ProcedureKind::Mutation),
    ("launchMigration.previewCustomers", ProcedureKind::Mutation),
    ("launchMigration.importCustomers", ProcedureKind::Mutation),
    ("launchMigration.previewProviders", ProcedureKind::Mutation),
    ("launchMigration.importProviders", ProcedureKind::Mutation),
    (
        "launchMigration.previewCustomerBalances",
        ProcedureKind::Mutation,
    ),
    (
        "launchMigration.importCustomerBalances",
        ProcedureKind::Mutation,
    ),
    (
        "launchMigration.previewOpeningCash",
        ProcedureKind::Mutation,
    ),
    ("launchMigration.importOpeningCash", ProcedureKind::Mutation),
    (
        "launchMigration.previewFiscalProfiles",
        ProcedureKind::Mutation,
    ),
    (
        "launchMigration.importFiscalProfiles",
        ProcedureKind::Mutation,
    ),
    ("ai.settings.voiceAvailability", ProcedureKind::Query),
    ("ai.settings.get", ProcedureKind::Query),
    ("ai.settings.update", ProcedureKind::Mutation),
    ("ai.copilot.setResponseMode", ProcedureKind::Mutation),
    ("ai.copilot.chat", ProcedureKind::Mutation),
    ("ai.anomalies.list", ProcedureKind::Query),
    ("ai.anomalies.snooze", ProcedureKind::Mutation),
    ("ai.invoiceOcr.extract", ProcedureKind::Mutation),
    ("ai.invoiceOcr.confirm", ProcedureKind::Mutation),
    ("ai.usage", ProcedureKind::Query),
    ("ai.usageByBreakdown", ProcedureKind::Query),
    ("ai.extractInvoiceLines", ProcedureKind::Mutation),
    ("ai.matchInvoiceLines", ProcedureKind::Mutation),
    ("ai.transcribeAudio", ProcedureKind::Mutation),
    ("ai.parseCartCommand", ProcedureKind::Mutation),
    ("ai.completeTest", ProcedureKind::Mutation),
    ("ai.reconcileBudgetHold", ProcedureKind::Mutation),
];

#[derive(Debug, Clone)]
pub struct RouteTable {
    owned: HashMap<String, ProcedureKind>,
}

impl RouteTable {
    pub fn wave1(disabled: &HashSet<String>) -> Self {
        let mut owned = HashMap::new();
        for &(path, kind) in NATIVE_PROCEDURES {
            if !disabled.contains(path) {
                owned.insert(path.to_string(), kind);
            }
        }
        Self { owned }
    }

    pub fn kind_of(&self, path: &str) -> Option<ProcedureKind> {
        self.owned.get(path).copied()
    }
}

pub async fn handle_trpc(
    State(state): State<AppState>,
    Path(raw_paths): Path<String>,
    req: Request<Body>,
) -> Response<Body> {
    let peer_addr = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0);
    if raw_paths.len() > MAX_TRPC_RAW_PATH_LEN {
        return json_response(
            StatusCode::BAD_REQUEST,
            TrpcError::new(
                TrpcCode::BadRequest,
                "Procedure path exceeds maximum length",
            )
            .to_wire_json(None),
            Vec::new(),
            None,
        );
    }

    let paths: Vec<String> = raw_paths
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();

    if paths.is_empty() {
        return json_response(
            StatusCode::NOT_FOUND,
            TrpcError::new(TrpcCode::NotFound, "No procedure specified").to_wire_json(None),
            Vec::new(),
            None,
        );
    }

    if paths.len() > MAX_TRPC_BATCH_SIZE || !paths.iter().all(|p| is_valid_procedure_path(p)) {
        return json_response(
            StatusCode::BAD_REQUEST,
            TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid tRPC procedure path or batch size",
            )
            .to_wire_json(None),
            Vec::new(),
            None,
        );
    }

    let rust_count = paths
        .iter()
        .filter(|p| state.routes.kind_of(p).is_some())
        .count();

    // Fast path: 100% Fastify-owned request -> zero-copy streaming reverse proxy.
    if rust_count == 0 {
        return match state.proxy {
            Some(ref proxy) => proxy.forward_raw(req).await,
            None => json_response(
                StatusCode::NOT_FOUND,
                TrpcError::new(
                    TrpcCode::NotFound,
                    format!("No procedure found on path \"{}\"", paths.join(",")),
                )
                .to_wire_json(paths.first().map(String::as_str)),
                Vec::new(),
                None,
            ),
        };
    }

    let (parts, body) = req.into_parts();
    let method = parts.method;
    let headers = parts.headers;
    let path_and_query = parts
        .uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/api/trpc");
    let query_str = parts.uri.query().unwrap_or("");
    let query_params: HashMap<String, String> = url::form_urlencoded::parse(query_str.as_bytes())
        .into_owned()
        .collect();
    let is_batch = query_params.get("batch").is_some_and(|v| v == "1") || paths.len() > 1;

    if method != Method::GET && method != Method::POST {
        let err = TrpcError::new(
            TrpcCode::MethodNotSupported,
            format!("Unsupported HTTP method {method}"),
        );
        let wire = err.to_wire_json(paths.first().map(String::as_str));
        let body_json = if is_batch {
            Value::Array(vec![wire; paths.len()])
        } else {
            wire
        };
        return json_response(err.code.http_status(), body_json, Vec::new(), None);
    }

    // Parse inputs from query string (GET) or JSON body (POST).
    let inputs = match extract_inputs(&method, &query_params, body, is_batch, paths.len()).await {
        Ok(v) => v,
        Err(err) => {
            let wire = err.to_wire_json(paths.first().map(String::as_str));
            let body_json = if is_batch {
                Value::Array(vec![wire])
            } else {
                wire
            };
            return json_response(err.code.http_status(), body_json, Vec::new(), None);
        }
    };

    // Build authenticated request context and enforce CSRF boundary.
    let db = state.db.clone();
    let jwt_secret = state.config.jwt_secret.clone();
    let authority_mode = state.config.authority_mode.clone();
    let force_secure = state.config.force_secure_cookies;
    let headers_for_ctx = headers.clone();
    let method_for_csrf = method.clone();
    let pq_for_csrf = path_and_query.to_string();

    let ctx_and_csrf = tokio::task::spawn_blocking(move || {
        build_request_context_and_csrf(
            &db,
            &jwt_secret,
            &authority_mode,
            force_secure,
            &headers_for_ctx,
            peer_addr,
            &method_for_csrf,
            &pq_for_csrf,
        )
    })
    .await;

    let (ctx, initial_csrf_cookie) = match ctx_and_csrf {
        Ok(Ok(pair)) => pair,
        Ok(Err(err)) => {
            let wire = err.to_wire_json(paths.first().map(String::as_str));
            return json_response(err.code.http_status(), wire, Vec::new(), None);
        }
        Err(e) => {
            let err = TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}"));
            return json_response(
                err.code.http_status(),
                err.to_wire_json(None),
                Vec::new(),
                None,
            );
        }
    };

    let mut response_cookies: Vec<HeaderValue> = Vec::new();
    let mut response_retry_after: Option<HeaderValue> = None;
    let mut response_cache_control: Option<HeaderValue> = None;
    if let Some(c) = initial_csrf_cookie
        && let Ok(hv) = HeaderValue::from_str(&c)
    {
        response_cookies.push(hv);
    }

    let mut results: Vec<Option<(Value, StatusCode)>> = vec![None; paths.len()];
    let mut fastify_indices: Vec<usize> = Vec::new();

    for (idx, proc_path) in paths.iter().enumerate() {
        let Some(kind) = state.routes.kind_of(proc_path) else {
            fastify_indices.push(idx);
            continue;
        };

        // allowMethodOverride: POST may invoke both queries and mutations;
        // GET may only invoke queries (never mutations).
        if method == Method::GET && kind == ProcedureKind::Mutation {
            let err = TrpcError::new(
                TrpcCode::MethodNotSupported,
                format!("Unsupported GET-request to mutation procedure at path \"{proc_path}\""),
            );
            results[idx] = Some((err.to_wire_json(Some(proc_path)), err.code.http_status()));
            continue;
        }

        let input = inputs.get(idx).cloned().flatten();
        let is_command = ctx.command_envelope_header.is_some();
        let is_setup_no_store = matches!(
            proc_path.as_str(),
            "auth.setupStatus" | "auth.completeSetup"
        );
        if is_setup_no_store {
            response_cache_control = Some(HeaderValue::from_static("no-store"));
        }
        match dispatch_rust_procedure(&state, &ctx, proc_path, input).await {
            ProcedureOutcome::Handled(Ok(out)) => {
                response_cookies.extend(out.set_cookies);
                results[idx] = Some((wrap_success(out.data), StatusCode::OK));
            }
            ProcedureOutcome::Handled(Err(err)) => {
                let err = if is_command { err.for_command() } else { err };
                results[idx] = Some((err.to_wire_json(Some(proc_path)), err.code.http_status()));
            }
            ProcedureOutcome::HandledError { error, set_cookies } => {
                response_cookies.extend(set_cookies);
                results[idx] = Some((
                    error.to_wire_json(Some(proc_path)),
                    error.code.http_status(),
                ));
            }
            ProcedureOutcome::FallbackToFastify => {
                fastify_indices.push(idx);
            }
        }
    }

    // Forward any Fastify-owned (or dynamically delegated) slice of the batch.
    if !fastify_indices.is_empty() {
        let sub_paths: Vec<String> = fastify_indices.iter().map(|&i| paths[i].clone()).collect();
        let sub_inputs: Vec<Option<Value>> = fastify_indices
            .iter()
            .map(|&i| inputs.get(i).cloned().flatten())
            .collect();

        match state.proxy {
            Some(ref proxy) => {
                match proxy
                    .forward_trpc_subbatch(
                        &method,
                        &sub_paths,
                        &sub_inputs,
                        &headers,
                        &ctx.client_ip,
                        is_batch,
                    )
                    .await
                {
                    Ok(forwarded) => {
                        if response_retry_after.is_none() {
                            response_retry_after = forwarded.retry_after;
                        }
                        if let Some(cc) = forwarded.cache_control {
                            let keep_no_store = response_cache_control
                                .as_ref()
                                .is_some_and(|cur| cur == "no-store");
                            if !keep_no_store {
                                response_cache_control = Some(cc);
                            }
                        }
                        // Prepend Fastify sub-batch cookies so Rust-owned auth
                        // session/CSRF cookies (e.g. auth.login/refresh) stay authoritative.
                        let mut merged_cookies = forwarded.set_cookies;
                        merged_cookies.extend(response_cookies);
                        response_cookies = merged_cookies;
                        for (pos, &orig_idx) in fastify_indices.iter().enumerate() {
                            let val = forwarded.items.get(pos).cloned().unwrap_or_else(|| {
                                TrpcError::new(
                                    TrpcCode::InternalServerError,
                                    "Missing upstream batch item",
                                )
                                .to_wire_json(Some(&paths[orig_idx]))
                            });
                            let item_status = extract_item_status(&val, forwarded.status);
                            results[orig_idx] = Some((val, item_status));
                        }
                    }
                    Err(err) => {
                        for &orig_idx in &fastify_indices {
                            results[orig_idx] = Some((
                                err.to_wire_json(Some(&paths[orig_idx])),
                                err.code.http_status(),
                            ));
                        }
                    }
                }
            }
            None => {
                for &orig_idx in &fastify_indices {
                    let err = TrpcError::new(
                        TrpcCode::NotFound,
                        format!("No procedure found on path \"{}\"", paths[orig_idx]),
                    );
                    results[orig_idx] = Some((
                        err.to_wire_json(Some(&paths[orig_idx])),
                        err.code.http_status(),
                    ));
                }
            }
        }
    }

    let finalized: Vec<(Value, StatusCode)> = results
        .into_iter()
        .enumerate()
        .map(|(i, opt)| {
            opt.unwrap_or_else(|| {
                let err = TrpcError::new(TrpcCode::InternalServerError, "Unresolved procedure");
                (err.to_wire_json(Some(&paths[i])), err.code.http_status())
            })
        })
        .collect();

    let status = resolve_batch_http_status(&finalized);
    let body_value = if is_batch {
        Value::Array(finalized.into_iter().map(|(v, _)| v).collect())
    } else {
        finalized
            .into_iter()
            .next()
            .map(|(v, _)| v)
            .unwrap_or(Value::Null)
    };

    let mut resp = json_response(status, body_value, response_cookies, response_retry_after);
    if let Some(cc) = response_cache_control {
        resp.headers_mut().insert(header::CACHE_CONTROL, cc);
    }
    resp
}

async fn dispatch_rust_procedure(
    state: &AppState,
    ctx: &RequestContext,
    path: &str,
    input: Option<Value>,
) -> ProcedureOutcome {
    // Same order as `tenantProcedure`: settle identity before reading the input.
    if path != "health.check"
        && path != "observability.reportWebVital"
        && path != "externalOrders.receive"
        && !path.starts_with("auth.")
        && let Err(err) = require_tenant(&state.db, ctx, path, None)
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    let input = if ctx.paired_site_id.is_some() && ctx.tenant_id.is_some() {
        let db = state.db.clone();
        let ctx_clone = ctx.clone();
        let path_owned = path.to_string();
        match tokio::task::spawn_blocking(move || {
            confine_to_paired_site(&db, &ctx_clone, &path_owned, input)
        })
        .await
        {
            Ok(Ok(filtered)) => filtered,
            Ok(Err(err)) => return ProcedureOutcome::Handled(Err(err)),
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::InternalServerError,
                    format!("task join: {e}"),
                )));
            }
        }
    } else {
        input
    };
    match path {
        "health.check" => procedures::health::trpc_health_check(),
        "auth.login" => procedures::auth::login(state, ctx, input).await,
        "auth.me" => procedures::auth::me(state, ctx).await,
        "auth.refresh" => procedures::auth::refresh(state, ctx).await,
        "auth.logout" => procedures::auth::logout(state, ctx).await,
        "auth.switchableCashiers" => procedures::auth::switchable_cashiers(state, ctx).await,
        "auth.switchStaff" => procedures::auth::switch_staff(state, ctx, input).await,
        "auth.changePassword" => procedures::auth::change_password(state, ctx, input).await,
        "auth.registerDevice" => procedures::auth::register_device(state, ctx, input).await,
        "auth.recoveryCodeStatus" => {
            procedures::auth_recovery::recovery_code_status(state, ctx).await
        }
        "auth.updateAccountRecoveryPolicy" => {
            procedures::auth_recovery::update_account_recovery_policy(state, ctx, input).await
        }
        "auth.acknowledgeEmergencyRecovery" => {
            procedures::auth_recovery::acknowledge_emergency_recovery(state, ctx, input).await
        }
        "auth.generateRecoveryCode" => {
            procedures::auth_recovery::generate_recovery_code(state, ctx, input).await
        }
        "auth.confirmRecoveryCodes" => {
            procedures::auth_recovery::confirm_recovery_codes(state, ctx).await
        }
        "auth.recoverWithCode" => {
            procedures::auth_recovery::recover_with_code(state, ctx, input).await
        }
        "auth.setupStatus" => procedures::auth::setup_status(state, ctx).await,
        "auth.completeSetup" => procedures::auth::complete_setup(state, ctx, input).await,
        "sites.list" => procedures::bootstrap::sites_list(state, ctx, input).await,
        "sites.create" => procedures::sites::create(state, ctx, input).await,
        "sites.update" => procedures::sites::update(state, ctx, input).await,
        "sites.listLocationAssignments" => {
            procedures::sites::list_location_assignments(state, ctx, input).await
        }
        "sites.replaceLocationAssignments" => {
            procedures::sites::replace_location_assignments(state, ctx, input).await
        }
        "sites.delete" => procedures::sites::delete(state, ctx, input).await,
        "sequentials.list" => procedures::sequentials::list(state, ctx, input).await,
        "sequentials.upsert" => procedures::sequentials::upsert(state, ctx, input).await,
        "sequentials.delete" => procedures::sequentials::delete(state, ctx, input).await,
        "modules.getEffective" => procedures::bootstrap::modules_get_effective(state, ctx).await,
        "modules.list" => procedures::modules::list(state, ctx).await,
        "modules.setActive" => procedures::modules::set_active(state, ctx, input).await,
        "modules.applyPreset" => procedures::modules::apply_preset(state, ctx, input).await,
        "tenantLocale.get" => procedures::locale::get(state, ctx).await,
        "tenantLocale.listCountries" => procedures::locale::countries(state, ctx).await,
        "tenantLocale.listCurrencies" => procedures::locale::currencies(state, ctx).await,
        "tenantLocale.update" => procedures::locale::update(state, ctx, input).await,
        "users.list" => procedures::users::list(state, ctx, input).await,
        "users.create" => procedures::users::create(state, ctx, input).await,
        "users.update" => procedures::users::update(state, ctx, input).await,
        "users.resetPassword" => procedures::users::reset_password(state, ctx, input).await,
        "users.setStaffPin" => procedures::users::set_staff_pin(state, ctx, input).await,
        "cashSessions.getActive" => procedures::cash_sessions::get_active(state, ctx, input).await,
        "cashSessions.listRecent" => procedures::cash_sessions::list_recent(state, ctx).await,
        "cashSessions.report" => procedures::cash_sessions::report(state, ctx, input).await,
        "cashSessions.movements" => procedures::cash_sessions::movements(state, ctx, input).await,
        "cashSessions.pendingChecks" => {
            procedures::cash_sessions::pending_checks(state, ctx, input).await
        }
        "cashSessions.registerAssignments" => {
            procedures::cash_sessions::register_assignments(state, ctx).await
        }
        "cashSessions.open" => procedures::cash_sessions::open(state, ctx, input).await,
        "cashSessions.close" => procedures::cash_sessions::close(state, ctx, input).await,
        "cashSessions.recordMovement" => {
            procedures::cash_sessions::record_movement(state, ctx, input).await
        }
        "cashSessions.myPace" => {
            procedures::cash_session_controls::my_pace(state, ctx, input).await
        }
        "cashSessions.mySigner" => procedures::cash_session_controls::my_signer(state, ctx).await,
        "cashSessions.myShiftSummary" => {
            procedures::cash_session_controls::my_shift_summary(state, ctx, input).await
        }
        "cashSessions.pace" => procedures::cash_session_controls::pace(state, ctx).await,
        "cashSessions.dayCloseSummary" => {
            procedures::cash_session_controls::day_close_summary(state, ctx, input).await
        }
        "cashSessions.pendingHandoffs" => {
            procedures::cash_session_controls::pending_handoffs(state, ctx).await
        }
        "cashSessions.startHandoff" => {
            procedures::cash_session_controls::start_handoff(state, ctx, input).await
        }
        "cashSessions.receiveHandoff" => {
            procedures::cash_session_controls::receive_handoff(state, ctx, input).await
        }
        "cashSessions.explainDifference" => {
            procedures::cash_session_controls::explain_difference(state, ctx, input).await
        }
        "cashSessions.submitCashierClosingNote" => {
            procedures::cash_session_controls::submit_cashier_closing_note(state, ctx, input).await
        }
        "categories.list" => procedures::catalog::categories_list(state, ctx, input).await,
        "categories.getById" => procedures::catalog::categories_get_by_id(state, ctx, input).await,
        "categories.tree" => procedures::catalog::categories_tree(state, ctx).await,
        "categories.create" => procedures::catalog::categories_create(state, ctx, input).await,
        "categories.update" => procedures::catalog::categories_update(state, ctx, input).await,
        "categories.delete" => procedures::catalog::categories_delete(state, ctx, input).await,
        "products.list" => procedures::products::list(state, ctx, input).await,
        "products.getById" => procedures::products::get_by_id(state, ctx, input).await,
        "products.search" => procedures::products::search(state, ctx, input).await,
        "products.lookupByBarcode" => {
            procedures::products::lookup_by_barcode(state, ctx, input).await
        }
        "products.create" => procedures::products::create(state, ctx, input).await,
        "products.update" => procedures::products::update(state, ctx, input).await,
        "products.delete" => procedures::products::delete(state, ctx, input).await,
        "products.categoryCounts" => {
            procedures::catalog::products_category_counts(state, ctx).await
        }
        "products.topSelling" => procedures::catalog::products_top_selling(state, ctx, input).await,
        "products.getVariantMatrix" => {
            procedures::products::get_variant_matrix_handler(state, ctx, input).await
        }
        "products.getBundleComponents" => {
            procedures::products::get_bundle_components_handler(state, ctx, input).await
        }
        "products.createVariantMatrix" => {
            procedures::products::create_variant_matrix_handler(state, ctx, input).await
        }
        "products.setBundleComponents" => {
            procedures::products::set_bundle_components_handler(state, ctx, input).await
        }
        "customers.list" => procedures::customers::list(state, ctx, input).await,
        "customers.getById" => procedures::customers::get_by_id(state, ctx, input).await,
        "customers.search" => procedures::customers::search(state, ctx, input).await,
        "customers.create" => procedures::customers::create(state, ctx, input).await,
        "customers.update" => procedures::customers::update(state, ctx, input).await,
        "customerLedger.list" => procedures::customer_ledger::list(state, ctx, input).await,
        "customerLedger.getBalance" => {
            procedures::customer_ledger::get_balance(state, ctx, input).await
        }
        "customerLedger.addPayment" => {
            procedures::customer_ledger::add_payment(state, ctx, input).await
        }
        "customerLedger.addTillPayment" => {
            procedures::customer_ledger::add_till_payment(state, ctx, input).await
        }
        "customerLedger.addAdjustment" => {
            procedures::customer_ledger::add_adjustment(state, ctx, input).await
        }
        "quotations.create" => procedures::quotations::create(state, ctx, input).await,
        "quotations.list" => procedures::quotations::list(state, ctx, input).await,
        "quotations.getById" => procedures::quotations::get_by_id(state, ctx, input).await,
        "quotations.updateStatus" => procedures::quotations::update_status(state, ctx, input).await,
        "quotations.delete" => procedures::quotations::delete(state, ctx, input).await,
        "quickKeys.list" => procedures::catalog::quick_keys_list(state, ctx, input).await,
        "quickKeys.set" => procedures::catalog::quick_keys_set(state, ctx, input).await,
        "quickKeys.reorder" => procedures::catalog::quick_keys_reorder(state, ctx, input).await,
        "quickKeys.remove" => procedures::catalog::quick_keys_remove(state, ctx, input).await,
        "quickKeys.importLocal" => {
            procedures::catalog::quick_keys_import_local(state, ctx, input).await
        }
        "cashCloseSettings.get" => procedures::catalog::cash_close_settings_get(state, ctx).await,
        "cashCloseSettings.update" => {
            procedures::catalog::cash_close_settings_update(state, ctx, input).await
        }
        "sales.list" => procedures::sales::list(state, ctx, input).await,
        "sales.getById" => procedures::sales::get_by_id(state, ctx, input).await,
        "sales.create" => procedures::sales::create(state, ctx, input).await,
        "sales.update" => procedures::sales::sales_update(state, ctx, input).await,
        "sales.void" => procedures::sales::void_sale(state, ctx, input).await,
        "sales.summary" => procedures::sales::summary(state, ctx).await,
        "sales.findByReceipt" => procedures::sales::find_by_receipt(state, ctx, input).await,
        "sales.quotePromotions" => procedures::sales::quote_promotions(state, ctx, input).await,
        "sales.listDrafts" => procedures::sales::sales_list_drafts(state, ctx, input).await,
        "sales.electronicInvoiceAvailability" => {
            procedures::sales::sales_electronic_invoice_availability(state, ctx).await
        }
        "sales.returnableToday" => procedures::sales_drafts::returnable_today(state, ctx).await,
        "sales.getForReprint" => procedures::sales_drafts::get_for_reprint(state, ctx, input).await,
        "sales.carryOver" => procedures::sales_drafts::carry_over(state, ctx, input).await,
        "sales.changeTable" => procedures::sales_drafts::change_table(state, ctx, input).await,
        "sales.splitDraft" => procedures::sales_drafts::split_draft(state, ctx, input).await,
        "sales.previewDiscard" => {
            procedures::sales_drafts::preview_discard(state, ctx, input).await
        }
        "sales.resume" => procedures::sales_drafts::resume(state, ctx, input).await,
        "sales.suspend" => procedures::sales_drafts::suspend(state, ctx, input).await,
        "sales.discardDraft" => procedures::sales_drafts::discard_draft(state, ctx, input).await,
        "sales.completeDraft" => procedures::sales_drafts::complete_draft(state, ctx, input).await,
        "sales.previewReturn" => procedures::sales_returns::preview_return(state, ctx, input).await,
        "sales.returnSale" => procedures::sales_returns::return_sale(state, ctx, input).await,
        "companies.getCurrent" => procedures::companies::companies_get_current(state, ctx).await,
        "companies.getPricingSettings" => {
            procedures::companies::companies_get_pricing_settings(state, ctx).await
        }
        "companies.acknowledgeSetup" => {
            procedures::companies::companies_acknowledge_setup(state, ctx).await
        }
        "companies.upsert" => procedures::companies::companies_upsert(state, ctx, input).await,
        "companies.setLogo" => procedures::companies::companies_set_logo(state, ctx, input).await,
        "companies.updatePriceIncludesTax" => {
            procedures::companies::companies_update_price_includes_tax(state, ctx, input).await
        }
        "companies.updateTelemetryOptIn" => {
            procedures::companies::companies_update_telemetry_opt_in(state, ctx, input).await
        }
        "discountSettings.get" => procedures::companies::discount_settings_get(state, ctx).await,
        "discountSettings.update" => {
            procedures::companies::discount_settings_update(state, ctx, input).await
        }
        "surfaces.list" => procedures::surfaces::list(state, ctx).await,
        "whatsNew.listUnseen" => procedures::whats_new::list_unseen(state, ctx).await,
        "whatsNew.markSeen" => procedures::whats_new::mark_seen(state, ctx, input).await,
        "whatsNew.publish" => procedures::whats_new::publish(state, ctx, input).await,
        "kds.list" => procedures::kds::list(state, ctx, input).await,
        "kds.markReady" => procedures::kds::mark_ready(state, ctx, input).await,
        "kds.recall" => procedures::kds::recall(state, ctx, input).await,
        "kds.transitionLine" => procedures::kds::transition_line(state, ctx, input).await,
        "kds.resend" => procedures::kds::resend(state, ctx, input).await,
        "kds.stations" => procedures::kds::stations(state, ctx, input).await,
        "kds.routingTargets" => procedures::kds::routing_targets(state, ctx, input).await,
        "kds.saveStation" => procedures::kds::save_station(state, ctx, input).await,
        "kds.saveRoutingRule" => procedures::kds::save_routing_rule(state, ctx, input).await,
        "kds.removeRoutingRule" => procedures::kds::remove_routing_rule(state, ctx, input).await,
        "restaurantModifiers.list" => {
            procedures::restaurant_modifiers::list(state, ctx, input).await
        }
        "restaurantModifiers.save" => {
            procedures::restaurant_modifiers::save(state, ctx, input).await
        }
        "restaurantModifiers.groups" => {
            procedures::restaurant_modifiers::groups(state, ctx, input).await
        }
        "restaurantModifiers.productGroups" => {
            procedures::restaurant_modifiers::product_groups(state, ctx, input).await
        }
        "restaurantModifiers.saveGroup" => {
            procedures::restaurant_modifiers::save_group(state, ctx, input).await
        }
        "restaurantModifiers.getBomComponents" => {
            procedures::restaurant_modifiers::get_bom_components(state, ctx, input).await
        }
        "restaurantServices.getTableState" => {
            procedures::restaurant_services::get_table_state_handler(state, ctx, input).await
        }
        "restaurantServices.setBillRequested" => {
            procedures::restaurant_services::set_bill_requested(state, ctx, input).await
        }
        "restaurantServices.setPendingRound" => {
            procedures::restaurant_services::set_pending_round(state, ctx, input).await
        }
        "restaurantServices.getPrecheck" => {
            procedures::restaurant_services::get_precheck(state, ctx, input).await
        }
        "restaurantServices.printPrecheck" => {
            procedures::restaurant_services::print_precheck(state, ctx, input).await
        }
        "restaurantServices.openCheck" => {
            procedures::restaurant_services::open_check(state, ctx, input).await
        }
        "restaurantServices.addRound" => {
            procedures::restaurant_services::add_round(state, ctx, input).await
        }
        "restaurantServices.splitEqual" => {
            procedures::restaurant_services::split_equal(state, ctx, input).await
        }
        "restaurantServices.splitSharedLine" => {
            procedures::restaurant_services::split_shared_line(state, ctx, input).await
        }
        "restaurantServices.regroupChecks" => {
            procedures::restaurant_services::regroup_checks(state, ctx, input).await
        }
        "restaurantSettings.get" => procedures::restaurant_settings::get(state, ctx).await,
        "restaurantSettings.update" => {
            procedures::restaurant_settings::update(state, ctx, input).await
        }
        "restaurantTables.list" => procedures::restaurant_tables::list(state, ctx, input).await,
        "restaurantTables.listWithDraftStatus" => {
            procedures::restaurant_tables::list_with_draft_status(state, ctx, input).await
        }
        "restaurantTables.listSummary" => {
            procedures::restaurant_tables::list_summary(state, ctx, input).await
        }
        "restaurantTables.getById" => {
            procedures::restaurant_tables::get_by_id(state, ctx, input).await
        }
        "restaurantTables.create" => procedures::restaurant_tables::create(state, ctx, input).await,
        "restaurantTables.update" => procedures::restaurant_tables::update(state, ctx, input).await,
        "restaurantTables.archive" => {
            procedures::restaurant_tables::archive(state, ctx, input).await
        }
        "productSerials.receive" => procedures::product_serials::receive(state, ctx, input).await,
        "productSerials.list" => procedures::product_serials::list(state, ctx, input).await,
        "productSerials.hasTrackedProducts" => {
            procedures::product_serials::has_tracked_products(state, ctx).await
        }
        "productSerials.lookup" => procedures::product_serials::lookup(state, ctx, input).await,
        "transferDestinations.list" => {
            procedures::transfer_destinations::list(state, ctx, input).await
        }
        "transferDestinations.set" => {
            procedures::transfer_destinations::set(state, ctx, input).await
        }
        "transferDestinations.reorder" => {
            procedures::transfer_destinations::reorder(state, ctx, input).await
        }
        "transferDestinations.remove" => {
            procedures::transfer_destinations::remove(state, ctx, input).await
        }
        "transferDestinations.forCharge" => {
            procedures::transfer_destinations::for_charge(state, ctx, input).await
        }
        "dataRetention.get" => procedures::data_retention::get(state, ctx).await,
        "dataRetention.preview" => procedures::data_retention::preview(state, ctx).await,
        "dataRetention.update" => procedures::data_retention::update(state, ctx, input).await,
        "dataRetention.runNow" => procedures::data_retention::run_now(state, ctx).await,
        "fiscalNumbering.list" => procedures::fiscal_numbering::list(state, ctx, input).await,
        "fiscalNumbering.usage" => procedures::fiscal_numbering::usage(state, ctx, input).await,
        "fiscalNumbering.create" => procedures::fiscal_numbering::create(state, ctx, input).await,
        "fiscalNumbering.activate" => {
            procedures::fiscal_numbering::activate(state, ctx, input).await
        }
        "fiscalNumbering.retire" => procedures::fiscal_numbering::retire(state, ctx, input).await,
        "fiscalNumbering.remove" => procedures::fiscal_numbering::remove(state, ctx, input).await,
        "deliveryOrders.list" => procedures::delivery_orders::list(state, ctx, input).await,
        "deliveryOrders.counts" => procedures::delivery_orders::counts(state, ctx, input).await,
        "deliveryOrders.get" => procedures::delivery_orders::get(state, ctx, input).await,
        "deliveryOrders.saleOptions" => {
            procedures::delivery_orders::sale_options(state, ctx, input).await
        }
        "deliveryOrders.create" => procedures::delivery_orders::create(state, ctx, input).await,
        "deliveryOrders.createFromSale" => {
            procedures::delivery_orders::create_from_sale(state, ctx, input).await
        }
        "deliveryOrders.advance" => procedures::delivery_orders::advance(state, ctx, input).await,
        "reservations.list" => procedures::reservations::list(state, ctx, input).await,
        "reservations.get" => procedures::reservations::get(state, ctx, input).await,
        "reservations.create" => procedures::reservations::create(state, ctx, input).await,
        "reservations.update" => procedures::reservations::update(state, ctx, input).await,
        "reservations.advance" => procedures::reservations::advance(state, ctx, input).await,
        "employeeShifts.current" => procedures::employee_shifts::current(state, ctx).await,
        "employeeShifts.clockIn" => procedures::employee_shifts::clock_in(state, ctx, input).await,
        "employeeShifts.clockOut" => {
            procedures::employee_shifts::clock_out(state, ctx, input).await
        }
        "employeeShifts.breaks.current" => {
            procedures::employee_shifts::breaks_current(state, ctx).await
        }
        "employeeShifts.breaks.start" => {
            procedures::employee_shifts::breaks_start(state, ctx, input).await
        }
        "employeeShifts.breaks.end" => {
            procedures::employee_shifts::breaks_end(state, ctx, input).await
        }
        "employeeShifts.schedule.context" => {
            procedures::employee_schedules::context(state, ctx).await
        }
        "employeeShifts.schedule.list" => {
            procedures::employee_schedules::list(state, ctx, input).await
        }
        "employeeShifts.schedule.create" => {
            procedures::employee_schedules::create(state, ctx, input).await
        }
        "employeeShifts.schedule.update" => {
            procedures::employee_schedules::update(state, ctx, input).await
        }
        "employeeShifts.schedule.cancel" => {
            procedures::employee_schedules::cancel(state, ctx, input).await
        }
        "employeeShifts.attendance.list" => {
            procedures::employee_attendance::list(state, ctx, input).await
        }
        "employeeShifts.attendance.export" => {
            procedures::employee_attendance::export(state, ctx, input).await
        }
        "employeeShifts.attendance.planActual.list" => {
            procedures::employee_attendance::plan_actual_list(state, ctx, input).await
        }
        "employeeShifts.attendance.planActual.candidates" => {
            procedures::employee_attendance::plan_actual_candidates(state, ctx, input).await
        }
        "employeeShifts.attendance.planActual.record" => {
            procedures::employee_attendance::plan_actual_record(state, ctx, input).await
        }
        "employeeShifts.attendance.costs" => {
            procedures::employee_attendance::costs(state, ctx, input).await
        }
        "employeeShifts.attendance.corrections.list" => {
            procedures::employee_attendance::corrections_list(state, ctx, input).await
        }
        "employeeShifts.attendance.corrections.create" => {
            procedures::employee_attendance::corrections_create(state, ctx, input).await
        }
        "authority.status" => procedures::authority::status(state, ctx).await,
        "authority.createPairingCode" => {
            procedures::authority::create_pairing_code(state, ctx, input).await
        }
        "authority.consumePairingCode" => {
            procedures::authority::consume_pairing_code(state, ctx, input).await
        }
        "authority.revokeDevice" => procedures::authority::revoke_device(state, ctx, input).await,
        "paymentSettings.getAll" => procedures::payment_settings::get_all(state, ctx).await,
        "paymentSettings.updateRail" => {
            procedures::payment_settings::update_rail(state, ctx, input).await
        }
        "companion.snapshot" => procedures::companion::snapshot(state, ctx, input).await,
        "customers.exportPersonalData" => {
            procedures::customers::export_personal_data(state, ctx, input).await
        }
        "customers.previewPersonalDataDisposition" => {
            procedures::customers::preview_personal_data_disposition(state, ctx, input).await
        }
        "customers.disposePersonalData" => {
            procedures::customers::dispose_personal_data(state, ctx, input).await
        }
        "customers.delete" => procedures::customers::delete_customer(state, ctx, input).await,
        "inventoryLots.receive" => procedures::inventory_lots::receive(state, ctx, input).await,
        "inventoryLots.adjustUntouchedUnitCost" => {
            procedures::inventory_lots::adjust_untouched_unit_cost(state, ctx, input).await
        }
        "inventoryLots.list" => procedures::inventory_lots::list(state, ctx, input).await,
        "inventoryLots.expiring" => procedures::inventory_lots::expiring(state, ctx, input).await,
        "inventoryLots.suggestDiscount" => {
            procedures::inventory_lots::suggest_discount(state, ctx, input).await
        }
        "inventoryLots.dismissSuggestion" => {
            procedures::inventory_lots::dismiss(state, ctx, input).await
        }
        "inventoryLots.activeSuggestions" => {
            procedures::inventory_lots::active_suggestions(state, ctx, input).await
        }
        "inventoryTransformations.listRecipes" => {
            procedures::inventory_transformations::list_recipes(state, ctx, input).await
        }
        "inventoryTransformations.getRecipe" => {
            procedures::inventory_transformations::get_recipe(state, ctx, input).await
        }
        "inventoryTransformations.createRecipe" => {
            procedures::inventory_transformations::create_recipe(state, ctx, input).await
        }
        "inventoryTransformations.updateRecipe" => {
            procedures::inventory_transformations::update_recipe(state, ctx, input).await
        }
        "inventoryTransformations.list" => {
            procedures::inventory_transformations::list(state, ctx, input).await
        }
        "inventoryTransformations.getById" => {
            procedures::inventory_transformations::get_by_id(state, ctx, input).await
        }
        "inventoryTransformations.execute" => {
            procedures::inventory_transformations::execute(state, ctx, input).await
        }
        "inventoryTransformations.void" => {
            procedures::inventory_transformations::void_transformation(state, ctx, input).await
        }
        "operations.needsAttention" => procedures::operations::needs_attention(state, ctx).await,
        "operations.today" => procedures::operations::today(state, ctx).await,
        "operations.dayCurve" => procedures::operations::day_curve(state, ctx, input).await,
        "operations.morningRecap" => procedures::operations::morning_recap(state, ctx).await,
        "operations.alertsOverview" => procedures::operations::alerts_overview(state, ctx).await,
        "operations.acknowledgeAlert" => {
            procedures::operations::acknowledge_alert(state, ctx, input).await
        }
        "operations.retryAlertDelivery" => {
            procedures::operations::retry_alert_delivery(state, ctx, input).await
        }
        "logos.list" => procedures::logos::list(state, ctx, input).await,
        "logos.create" => procedures::logos::create(state, ctx, input).await,
        "logos.update" => procedures::logos::update(state, ctx, input).await,
        "logos.delete" => procedures::logos::delete(state, ctx, input).await,
        "observability.reportWebVital" => {
            procedures::observability::report_web_vital_handler(state, ctx, input).await
        }
        "observability.recentWebVitals" => {
            procedures::observability::recent_web_vitals_handler(state, ctx, input).await
        }
        "observability.reportTaskMeasurement" => {
            procedures::observability::report_task_measurement_handler(state, ctx, input).await
        }
        "observability.recentTaskMeasurements" => {
            procedures::observability::recent_task_measurements_handler(state, ctx, input).await
        }
        "providers.list" => procedures::providers::providers_list(state, ctx, input).await,
        "providers.getById" => procedures::providers::providers_get_by_id(state, ctx, input).await,
        "providers.search" => procedures::providers::providers_search(state, ctx, input).await,
        "providers.create" => procedures::providers::providers_create(state, ctx, input).await,
        "providers.update" => procedures::providers::providers_update(state, ctx, input).await,
        "providers.delete" => procedures::providers::providers_delete(state, ctx, input).await,
        "providers.listCategoryAssignments" => {
            procedures::providers::providers_list_category_assignments(state, ctx, input).await
        }
        "providers.replaceCategoryAssignments" => {
            procedures::providers::providers_replace_category_assignments(state, ctx, input).await
        }
        "purchases.list" => procedures::purchasing::purchases_list(state, ctx, input).await,
        "purchases.getById" => procedures::purchasing::purchases_get_by_id(state, ctx, input).await,
        "purchases.create" => procedures::purchasing::purchases_create(state, ctx, input).await,
        "purchases.createFromOrder" => {
            procedures::purchasing::purchases_create_from_order(state, ctx, input).await
        }
        "purchases.returnPurchase" => {
            procedures::purchasing::purchases_return_purchase(state, ctx, input).await
        }
        "purchases.void" => procedures::purchasing::purchases_void(state, ctx, input).await,
        "purchases.getDocument" => {
            procedures::purchasing::purchases_get_document(state, ctx, input).await
        }
        "purchases.setDocument" => {
            procedures::purchasing::purchases_set_document(state, ctx, input).await
        }
        "purchases.attachDocument" => {
            procedures::purchasing::purchases_attach_document(state, ctx, input).await
        }
        "orders.list" => procedures::purchasing::orders_list(state, ctx, input).await,
        "orders.getById" => procedures::purchasing::orders_get_by_id(state, ctx, input).await,
        "orders.create" => procedures::purchasing::orders_create(state, ctx, input).await,
        "orders.submitDraft" => {
            procedures::purchasing::orders_submit_draft(state, ctx, input).await
        }
        "orders.void" => procedures::purchasing::orders_void(state, ctx, input).await,
        "providerPayables.overview" => {
            procedures::provider_payables::overview(state, ctx, input).await
        }
        "providerPayables.availablePurchases" => {
            procedures::provider_payables::available_purchases(state, ctx, input).await
        }
        "providerPayables.createInvoice" => {
            procedures::provider_payables::create_invoice(state, ctx, input).await
        }
        "providerPayables.createOpeningBalance" => {
            procedures::provider_payables::create_opening_balance(state, ctx, input).await
        }
        "providerPayables.recordPayment" => {
            procedures::provider_payables::record_payment(state, ctx, input).await
        }
        "providerPayables.recordCredit" => {
            procedures::provider_payables::record_credit(state, ctx, input).await
        }
        "vatRates.list" => procedures::reference::vat_rates_list(state, ctx, input).await,
        "vatRates.getById" => procedures::reference::vat_rates_get_by_id(state, ctx, input).await,
        "vatRates.create" => procedures::reference::vat_rates_create(state, ctx, input).await,
        "vatRates.update" => procedures::reference::vat_rates_update(state, ctx, input).await,
        "vatRates.delete" => procedures::reference::vat_rates_delete(state, ctx, input).await,
        "vatRates.search" => procedures::reference::vat_rates_search(state, ctx, input).await,
        "units.list" => procedures::reference::units_list(state, ctx, input).await,
        "units.getById" => procedures::reference::units_get_by_id(state, ctx, input).await,
        "units.create" => procedures::reference::units_create(state, ctx, input).await,
        "units.update" => procedures::reference::units_update(state, ctx, input).await,
        "units.delete" => procedures::reference::units_delete(state, ctx, input).await,
        "units.search" => procedures::reference::units_search(state, ctx, input).await,
        "locations.list" => procedures::reference::locations_list(state, ctx, input).await,
        "locations.getById" => procedures::reference::locations_get_by_id(state, ctx, input).await,
        "locations.create" => procedures::reference::locations_create(state, ctx, input).await,
        "locations.update" => procedures::reference::locations_update(state, ctx, input).await,
        "locations.delete" => procedures::reference::locations_delete(state, ctx, input).await,
        "locations.search" => procedures::reference::locations_search(state, ctx, input).await,
        "dashboard.summary" => procedures::dashboard::dashboard_summary(state, ctx).await,
        "inventory.listStock" => {
            procedures::inventory::inventory_list_stock(state, ctx, input).await
        }
        "inventory.listMovements" => {
            procedures::inventory::inventory_list_movements(state, ctx, input).await
        }
        "inventory.getMovement" => {
            procedures::inventory::inventory_get_movement(state, ctx, input).await
        }
        "inventory.productStock" => {
            procedures::inventory::inventory_product_stock(state, ctx, input).await
        }
        "inventory.listBalancesBySite" => {
            procedures::inventory::inventory_list_balances_by_site(state, ctx, input).await
        }
        "inventory.listEntries" => {
            procedures::inventory::inventory_list_entries(state, ctx, input).await
        }
        "inventory.adjustStock" => {
            procedures::inventory::inventory_adjust_stock(state, ctx, input).await
        }
        "inventory.createMovement" => {
            procedures::inventory::inventory_create_movement(state, ctx, input).await
        }
        "inventory.listCountSessions" => {
            procedures::inventory_counts::list_count_sessions_handler(state, ctx, input).await
        }
        "inventory.getCountSession" => {
            procedures::inventory_counts::get_count_session_handler(state, ctx, input).await
        }
        "inventory.listCountableProducts" => {
            procedures::inventory_counts::list_countable_products_handler(state, ctx, input).await
        }
        "inventory.listReplenishmentSuggestions" => {
            procedures::inventory_counts::list_replenishment_suggestions_handler(state, ctx, input)
                .await
        }
        "inventory.resolveMovementSource" => {
            procedures::inventory_counts::resolve_movement_source_handler(state, ctx, input).await
        }
        "inventory.createCountSession" => {
            procedures::inventory_counts::create_count_session_handler(state, ctx, input).await
        }
        "inventory.saveCountSession" => {
            procedures::inventory_counts::save_count_session_handler(state, ctx, input).await
        }
        "inventory.submitCountSession" => {
            procedures::inventory_counts::submit_count_session_handler(state, ctx, input).await
        }
        "inventory.approveCountSession" => {
            procedures::inventory_counts::approve_count_session_handler(state, ctx, input).await
        }
        "inventory.rejectCountSession" => {
            procedures::inventory_counts::reject_count_session_handler(state, ctx, input).await
        }
        "inventory.recordEntry" => {
            procedures::inventory::inventory_record_entry(state, ctx, input).await
        }
        "transfers.destinations" => procedures::transfers::destinations(state, ctx).await,
        "transfers.list" => procedures::transfers::list(state, ctx, input).await,
        "transfers.getById" => procedures::transfers::get_by_id(state, ctx, input).await,
        "transfers.create" => procedures::transfers::create(state, ctx, input).await,
        "transfers.receive" => procedures::transfers::receive(state, ctx, input).await,
        "transfers.void" => procedures::transfers::void_transfer(state, ctx, input).await,
        "reports.cash.reconciliation" => {
            procedures::reports::cash_reconciliation(state, ctx, input).await
        }
        "reports.receivables.negativeBalances" => {
            procedures::reports::receivables_negative_balances(state, ctx, input).await
        }
        "reports.dayClose.preview" => {
            procedures::reports_day_close::preview(state, ctx, input).await
        }
        "reports.dayClose.checklist" => {
            procedures::reports::day_close_checklist(state, ctx, input).await
        }
        "reports.dayClose.signoff" => {
            procedures::reports::day_close_signoff(state, ctx, input).await
        }
        "reports.dayClose.signoffMetadata" => {
            procedures::reports::day_close_signoff_metadata(state, ctx, input).await
        }
        "reports.dayClose.signOff" => {
            procedures::reports_day_close::sign_off(state, ctx, input).await
        }
        "reports.fiscal.listIntents" => {
            procedures::reports::fiscal_list_intents(state, ctx, input).await
        }
        "reports.fiscal.list" => procedures::reports::fiscal_list(state, ctx, input).await,
        "reports.fiscal.getXml" => procedures::reports_fiscal::get_xml(state, ctx, input).await,
        "reports.fiscal.getByCufe" => {
            procedures::reports_fiscal::get_by_cufe(state, ctx, input).await
        }
        "reports.fiscal.retryDocument" => {
            procedures::reports_fiscal::retry_document(state, ctx, input).await
        }
        "reports.fiscal.retryIntent" => {
            procedures::reports_fiscal::retry_intent(state, ctx, input).await
        }
        "reports.diagnostics.preview" => {
            procedures::reports_diagnostics::preview(state, ctx, input).await
        }
        "reports.diagnostics.export" => {
            procedures::reports_diagnostics::export(state, ctx, input).await
        }
        "reports.accounting.settings" => procedures::reports_accounting::settings(state, ctx).await,
        "reports.accounting.updateAccounts" => {
            procedures::reports_accounting::update_accounts(state, ctx, input).await
        }
        "reports.accounting.rememberSite" => {
            procedures::reports_accounting::remember_site(state, ctx, input).await
        }
        "reports.accounting.vouchers" => {
            procedures::reports_accounting::vouchers(state, ctx, input).await
        }
        "reports.profit.margin" => procedures::reports_profit::margin(state, ctx, input).await,
        "auditLogs.verifyChain" => procedures::audit_logs::verify_chain(state, ctx).await,
        "auditLogs.list" => procedures::audit_logs::list(state, ctx, input).await,
        "auditLogs.sensitiveSummary" => {
            procedures::audit_logs::sensitive_summary(state, ctx, input).await
        }
        "promotions.expiryForLots" => {
            procedures::promotions::expiry_for_lots(state, ctx, input).await
        }
        "promotions.list" => procedures::promotions::list(state, ctx, input).await,
        "promotions.create" => procedures::promotions::create(state, ctx, input).await,
        "promotions.update" => procedures::promotions::update(state, ctx, input).await,
        "promotions.transition" => procedures::promotions::transition(state, ctx, input).await,
        "promotions.activateExpirySuggestion" => {
            procedures::promotions::activate_expiry_suggestion(state, ctx, input).await
        }
        "passwordPolicy.get" => procedures::password_policy::get(state, ctx).await,
        "passwordPolicy.update" => procedures::password_policy::update(state, ctx, input).await,
        "registerZones.set" => procedures::register_zones::set(state, ctx, input).await,
        "loyalty.forCustomer" => procedures::loyalty::for_customer(state, ctx, input).await,
        "loyalty.settings" => procedures::loyalty::settings(state, ctx).await,
        "loyalty.updateSettings" => procedures::loyalty::update_settings(state, ctx, input).await,
        "loyalty.adjust" => procedures::loyalty::adjust(state, ctx, input).await,
        "countries.list" => procedures::geography::countries_list(state, ctx, input).await,
        "countries.getById" => procedures::geography::countries_get_by_id(state, ctx, input).await,
        "countries.create" => procedures::geography::countries_create(state, ctx, input).await,
        "countries.update" => procedures::geography::countries_update(state, ctx, input).await,
        "countries.delete" => procedures::geography::countries_delete(state, ctx, input).await,
        "countries.search" => procedures::geography::countries_search(state, ctx, input).await,
        "departments.list" => procedures::geography::departments_list(state, ctx, input).await,
        "departments.getById" => {
            procedures::geography::departments_get_by_id(state, ctx, input).await
        }
        "departments.create" => procedures::geography::departments_create(state, ctx, input).await,
        "departments.update" => procedures::geography::departments_update(state, ctx, input).await,
        "departments.delete" => procedures::geography::departments_delete(state, ctx, input).await,
        "departments.search" => procedures::geography::departments_search(state, ctx, input).await,
        "cities.list" => procedures::geography::cities_list(state, ctx, input).await,
        "cities.getById" => procedures::geography::cities_get_by_id(state, ctx, input).await,
        "cities.create" => procedures::geography::cities_create(state, ctx, input).await,
        "cities.update" => procedures::geography::cities_update(state, ctx, input).await,
        "cities.delete" => procedures::geography::cities_delete(state, ctx, input).await,
        "cities.search" => procedures::geography::cities_search(state, ctx, input).await,
        "registerIncidents.report" => {
            procedures::register_incidents::report(state, ctx, input).await
        }
        "registerIncidents.productStock" => {
            procedures::register_incidents::product_stock(state, ctx, input).await
        }
        "registerIncidents.latestToday" => {
            procedures::register_incidents::latest_today(state, ctx).await
        }
        "registerIncidents.listOpen" => {
            procedures::register_incidents::list_open(state, ctx, input).await
        }
        "registerIncidents.resolve" => {
            procedures::register_incidents::resolve(state, ctx, input).await
        }
        "lossPrevention.getSettings" => procedures::loss_prevention::get_settings(state, ctx).await,
        "lossPrevention.evaluateCheckout" => {
            procedures::loss_prevention::evaluate_checkout(state, ctx, input).await
        }
        "lossPrevention.evaluateShiftAction" => {
            procedures::loss_prevention::evaluate_shift_action(state, ctx, input).await
        }
        "lossPrevention.listAlerts" => {
            procedures::loss_prevention::list_alerts(state, ctx, input).await
        }
        "lossPrevention.acknowledgeAlert" => {
            procedures::loss_prevention::acknowledge_alert(state, ctx, input).await
        }
        "lossPrevention.updateSettings" => {
            procedures::loss_prevention::update_settings(state, ctx, input).await
        }
        "receiptTemplates.list" => procedures::receipt_templates::list(state, ctx, input).await,
        "receiptTemplates.getById" => {
            procedures::receipt_templates::get_by_id(state, ctx, input).await
        }
        "receiptTemplates.create" => procedures::receipt_templates::create(state, ctx, input).await,
        "receiptTemplates.update" => procedures::receipt_templates::update(state, ctx, input).await,
        "receiptTemplates.delete" => procedures::receipt_templates::delete(state, ctx, input).await,
        "receiptTemplates.setDefault" => {
            procedures::receipt_templates::set_default(state, ctx, input).await
        }
        "receiptTemplates.duplicate" => {
            procedures::receipt_templates::duplicate(state, ctx, input).await
        }
        "receiptTemplates.variableAvailability" => {
            procedures::receipt_templates::variable_availability(state, ctx).await
        }
        "receiptTemplates.renderPreview" => {
            procedures::receipt_templates::render_preview(state, ctx, input).await
        }
        "setupReadiness.get" => procedures::setup_readiness::get(state, ctx).await,
        "setupReadiness.vertical" => procedures::setup_readiness::vertical(state, ctx).await,
        "setupReadiness.checkout" => procedures::setup_readiness::checkout(state, ctx, input).await,
        "setupReadiness.firstSale" => {
            procedures::setup_readiness::first_sale(state, ctx, input).await
        }
        "managerApprovals.availableApprovers" => {
            procedures::manager_approvals::available_approvers(state, ctx, input).await
        }
        "managerApprovals.mine" => procedures::manager_approvals::mine(state, ctx, input).await,
        "managerApprovals.queue" => procedures::manager_approvals::queue(state, ctx, input).await,
        "managerApprovals.request" => {
            procedures::manager_approvals::request(state, ctx, input).await
        }
        "managerApprovals.decideWithPin" => {
            procedures::manager_approvals::decide_with_pin(state, ctx, input).await
        }
        "managerApprovals.cancel" => procedures::manager_approvals::cancel(state, ctx, input).await,
        "workforce.assignments" => {
            procedures::workforce_contracts::assignments(state, ctx, input).await
        }
        "workforce.contracts.context" => procedures::workforce_contracts::context(state, ctx).await,
        "workforce.contracts.list" => {
            procedures::workforce_contracts::list(state, ctx, input).await
        }
        "workforce.contracts.get" => procedures::workforce_contracts::get(state, ctx, input).await,
        "workforce.contracts.events" => {
            procedures::workforce_contracts::events(state, ctx, input).await
        }
        "workforce.contracts.create" => {
            procedures::workforce_contracts::create(state, ctx, input).await
        }
        "workforce.contracts.end" => procedures::workforce_contracts::end(state, ctx, input).await,
        "workforce.contracts.replace" => {
            procedures::workforce_contracts::replace(state, ctx, input).await
        }
        "workforce.contracts.void" => {
            procedures::workforce_contracts::void_contract(state, ctx, input).await
        }
        "workforce.timeOff.employees" => {
            procedures::workforce_time_off::employees(state, ctx, input).await
        }
        "workforce.timeOff.list" => procedures::workforce_time_off::list(state, ctx, input).await,
        "workforce.timeOff.get" => procedures::workforce_time_off::get(state, ctx, input).await,
        "workforce.timeOff.events" => {
            procedures::workforce_time_off::events(state, ctx, input).await
        }
        "workforce.timeOff.create" => {
            procedures::workforce_time_off::create(state, ctx, input).await
        }
        "workforce.timeOff.advance" => {
            procedures::workforce_time_off::advance(state, ctx, input).await
        }
        "workforce.availability.employees" => {
            procedures::workforce_availability::employees(state, ctx, input).await
        }
        "workforce.availability.list" => {
            procedures::workforce_availability::list(state, ctx, input).await
        }
        "workforce.availability.get" => {
            procedures::workforce_availability::get(state, ctx, input).await
        }
        "workforce.availability.events" => {
            procedures::workforce_availability::events(state, ctx, input).await
        }
        "workforce.availability.create" => {
            procedures::workforce_availability::create(state, ctx, input).await
        }
        "workforce.availability.replace" => {
            procedures::workforce_availability::replace(state, ctx, input).await
        }
        "workforce.availability.void" => {
            procedures::workforce_availability::void_availability(state, ctx, input).await
        }
        "workforce.shiftSwaps.myShifts" => {
            procedures::workforce_shift_swaps::my_shifts(state, ctx, input).await
        }
        "workforce.shiftSwaps.candidates" => {
            procedures::workforce_shift_swaps::candidates(state, ctx, input).await
        }
        "workforce.shiftSwaps.mine" => {
            procedures::workforce_shift_swaps::mine(state, ctx, input).await
        }
        "workforce.shiftSwaps.events" => {
            procedures::workforce_shift_swaps::events(state, ctx, input).await
        }
        "workforce.shiftSwaps.managerInbox" => {
            procedures::workforce_shift_swaps::manager_inbox(state, ctx, input).await
        }
        "workforce.shiftSwaps.create" => {
            procedures::workforce_shift_swaps::create(state, ctx, input).await
        }
        "workforce.shiftSwaps.respond" => {
            procedures::workforce_shift_swaps::respond(state, ctx, input).await
        }
        "workforce.shiftSwaps.decide" => {
            procedures::workforce_shift_swaps::decide(state, ctx, input).await
        }
        "workforce.schedulePlans.employees" => {
            procedures::workforce_schedule_plans::employees(state, ctx, input).await
        }
        "workforce.schedulePlans.list" => {
            procedures::workforce_schedule_plans::list(state, ctx, input).await
        }
        "workforce.schedulePlans.get" => {
            procedures::workforce_schedule_plans::get(state, ctx, input).await
        }
        "workforce.schedulePlans.create" => {
            procedures::workforce_schedule_plans::create(state, ctx, input).await
        }
        "workforce.schedulePlans.regenerate" => {
            procedures::workforce_schedule_plans::regenerate(state, ctx, input).await
        }
        "workforce.schedulePlans.discard" => {
            procedures::workforce_schedule_plans::discard(state, ctx, input).await
        }
        "workforce.schedulePlans.publish" => {
            procedures::workforce_schedule_plans::publish(state, ctx, input).await
        }
        "workforce.payroll.policy.status" => {
            procedures::workforce_payroll::policy_status(state, ctx).await
        }
        "workforce.payroll.policy.setAnnualOverride" => {
            procedures::workforce_payroll::policy_set_annual_override(state, ctx, input).await
        }
        "workforce.payroll.profiles.list" => {
            procedures::workforce_payroll::profiles_list(state, ctx, input).await
        }
        "workforce.payroll.profiles.get" => {
            procedures::workforce_payroll::profiles_get(state, ctx, input).await
        }
        "workforce.payroll.profiles.events" => {
            procedures::workforce_payroll::profiles_events(state, ctx, input).await
        }
        "workforce.payroll.profiles.create" => {
            procedures::workforce_payroll::profiles_create(state, ctx, input).await
        }
        "workforce.payroll.profiles.end" => {
            procedures::workforce_payroll::profiles_end(state, ctx, input).await
        }
        "workforce.payroll.profiles.replace" => {
            procedures::workforce_payroll::profiles_replace(state, ctx, input).await
        }
        "workforce.payroll.profiles.void" => {
            procedures::workforce_payroll::profiles_void(state, ctx, input).await
        }
        "workforce.payroll.periods.list" => {
            procedures::workforce_payroll::periods_list(state, ctx, input).await
        }
        "workforce.payroll.periods.get" => {
            procedures::workforce_payroll::periods_get(state, ctx, input).await
        }
        "workforce.payroll.periods.create" => {
            procedures::workforce_payroll::periods_create(state, ctx, input).await
        }
        "workforce.payroll.periods.close" => {
            procedures::workforce_payroll::periods_close(state, ctx, input).await
        }
        "workforce.payroll.runs.list" => {
            procedures::workforce_payroll::runs_list(state, ctx, input).await
        }
        "workforce.payroll.runs.get" => {
            procedures::workforce_payroll::runs_get(state, ctx, input).await
        }
        "workforce.payroll.runs.revision" => {
            procedures::workforce_payroll::runs_revision(state, ctx, input).await
        }
        "workforce.payroll.runs.preparation" => {
            procedures::workforce_payroll::runs_preparation(state, ctx, input).await
        }
        "workforce.payroll.runs.create" => {
            procedures::workforce_payroll::runs_create(state, ctx, input).await
        }
        "workforce.payroll.runs.recalculate" => {
            procedures::workforce_payroll::runs_recalculate(state, ctx, input).await
        }
        "workforce.payroll.runs.review" => {
            procedures::workforce_payroll::runs_review(state, ctx, input).await
        }
        "workforce.payroll.runs.approve" => {
            procedures::workforce_payroll::runs_approve(state, ctx, input).await
        }
        "ownerPush.status" => procedures::owner_push::status(state, ctx, input).await,
        "ownerPush.subscribe" => procedures::owner_push::subscribe(state, ctx, input).await,
        "ownerPush.unsubscribe" => procedures::owner_push::unsubscribe(state, ctx, input).await,
        "events.getContract" => procedures::events::get_contract(state, ctx).await,
        "events.listSubscriptions" => procedures::events::list_subscriptions(state, ctx).await,
        "events.createSubscription" => {
            procedures::events::create_subscription(state, ctx, input).await
        }
        "events.disableSubscription" => {
            procedures::events::disable_subscription(state, ctx, input).await
        }
        "events.revokeSubscription" => {
            procedures::events::revoke_subscription(state, ctx, input).await
        }
        "events.listDeliveries" => procedures::events::list_deliveries(state, ctx, input).await,
        "events.retryDelivery" => procedures::events::retry_delivery(state, ctx, input).await,
        "events.peekOutbox" => procedures::events::peek_outbox(state, ctx, input).await,
        "sync.getContract" => procedures::sync::get_contract(state, ctx).await,
        "sync.status" => procedures::sync::status(state, ctx).await,
        "sync.pull" => procedures::sync::pull(state, ctx, input).await,
        "sync.listQueue" => procedures::sync::list_queue(state, ctx, input).await,
        "sync.addToQueue" => procedures::sync::add_to_queue(state, ctx, input).await,
        "sync.removeFromQueue" => procedures::sync::remove_from_queue(state, ctx, input).await,
        "sync.listConflicts" => procedures::sync::list_conflicts(state, ctx, input).await,
        "sync.resolve" => procedures::sync::resolve(state, ctx, input).await,
        "sync.push" => procedures::sync::push(state, ctx, input).await,
        "sync.peekOutbox" => procedures::sync::peek_outbox(state, ctx, input).await,
        "sync.retry" => procedures::sync::retry(state, ctx, input).await,
        "peripherals.list" => procedures::peripherals::list(state, ctx, input).await,
        "peripherals.activeForSite" => {
            procedures::peripherals::active_for_site(state, ctx, input).await
        }
        "peripherals.renderReceiptHtml" => {
            procedures::peripherals::render_receipt_html(state, ctx, input).await
        }
        "peripherals.renderReceiptShare" => {
            procedures::peripherals::render_receipt_share(state, ctx, input).await
        }
        "peripherals.buildReceiptBytes" => {
            procedures::peripherals::build_receipt_bytes(state, ctx, input).await
        }
        "peripherals.buildDrawerKickBytes" => {
            procedures::peripherals::build_drawer_kick_bytes(state, ctx, input).await
        }
        "peripherals.peekHardwareOutbox" => {
            procedures::peripherals::peek_hardware_outbox_proc(state, ctx, input).await
        }
        "peripherals.register" => procedures::peripherals::register(state, ctx, input).await,
        "peripherals.update" => procedures::peripherals::update(state, ctx, input).await,
        "peripherals.setActive" => procedures::peripherals::set_active(state, ctx, input).await,
        "peripherals.test" => procedures::peripherals::test(state, ctx, input).await,
        "peripherals.remove" => procedures::peripherals::remove(state, ctx, input).await,
        "peripherals.printReceipt" => {
            procedures::peripherals::print_receipt(state, ctx, input).await
        }
        "peripherals.kickCashDrawer" => {
            procedures::peripherals::kick_cash_drawer(state, ctx, input).await
        }
        "peripherals.retryHardwareOutbox" => {
            procedures::peripherals::retry_hardware_outbox_proc(state, ctx, input).await
        }
        "fiscalSettings.getByCountry" => {
            procedures::fiscal_settings::get_by_country(state, ctx, input)
        }
        "fiscalSettings.getActiveCaf" => {
            procedures::fiscal_settings::get_active_caf(state, ctx, input)
        }
        "fiscalSettings.updateCo" => procedures::fiscal_settings::update_co(state, ctx, input),
        "fiscalSettings.updateMx" => procedures::fiscal_settings::update_mx(state, ctx, input),
        "fiscalSettings.updateCl" => procedures::fiscal_settings::update_cl(state, ctx, input),
        "fiscalSettings.checkDianClock" => {
            procedures::fiscal_settings::check_dian_clock(state, ctx).await
        }
        "products.embeddingHealth" => procedures::product_semantic::embedding_health(state, ctx),
        "products.semanticSearch" => {
            procedures::product_semantic::semantic_search(state, ctx, input).await
        }
        "products.regenerateEmbeddings" => {
            procedures::product_semantic::regenerate_embeddings(state, ctx).await
        }
        "products.suggestCategory" => {
            procedures::product_semantic::suggest_category(state, ctx, input).await
        }
        "upload.uploadInvoice" => procedures::upload::upload_invoice(state, ctx, input),
        "externalOrders.connectors" => {
            procedures::external_orders::connectors(state, ctx, input).await
        }
        "externalOrders.createConnector" => {
            procedures::external_orders::create_connector(state, ctx, input).await
        }
        "externalOrders.updateConnector" => {
            procedures::external_orders::update_connector(state, ctx, input).await
        }
        "externalOrders.list" => procedures::external_orders::list(state, ctx, input).await,
        "externalOrders.get" => procedures::external_orders::get(state, ctx, input).await,
        "externalOrders.quote" => procedures::external_orders::quote(state, ctx, input).await,
        "externalOrders.receive" => procedures::external_orders::receive(state, ctx, input).await,
        "externalOrders.accept" => procedures::external_orders::accept(state, ctx, input).await,
        "externalOrders.reject" => procedures::external_orders::reject(state, ctx, input).await,
        "externalOrders.resolveCancellation" => {
            procedures::external_orders::resolve_cancellation(state, ctx, input).await
        }
        "payments.getContract" => procedures::payments::get_contract(state, ctx).await,
        "payments.peekOutbox" => procedures::payments::peek_outbox(state, ctx, input).await,
        "payments.retryOutbox" => procedures::payments::retry_outbox(state, ctx, input).await,
        "payments.markSettled" => procedures::payments::mark_settled(state, ctx, input).await,
        "payments.reconciliation" => procedures::payments::reconciliation(state, ctx, input).await,
        "payments.methodBreakdown" => {
            procedures::payments::method_breakdown(state, ctx, input).await
        }
        "payments.listProposals" => procedures::payments::list_proposals(state, ctx, input).await,
        "payments.reviewProposal" => procedures::payments::review_proposal(state, ctx, input).await,
        "payments.pendingTransfers" => {
            procedures::payments::pending_transfers(state, ctx, input).await
        }
        "payments.transferReconciliation" => {
            procedures::payments::transfer_reconciliation(state, ctx, input).await
        }
        "payments.registerManualDeposit" => {
            procedures::payments::register_manual_deposit(state, ctx, input).await
        }
        "payments.resolveTransferReconciliation" => {
            procedures::payments::resolve_transfer_reconciliation(state, ctx, input).await
        }
        "payments.startPresentation" => {
            procedures::payments::start_presentation(state, ctx, input).await
        }
        "payments.presentation" => procedures::payments::presentation(state, ctx, input).await,
        "payments.openPresentations" => {
            procedures::payments::open_presentations(state, ctx, input).await
        }
        "payments.closePresentation" => {
            procedures::payments::close_presentation(state, ctx, input).await
        }
        "payments.linkPresentation" => {
            procedures::payments::link_presentation(state, ctx, input).await
        }
        "payments.startWalletCharge" => {
            procedures::payments::start_wallet_charge_proc(state, ctx, input).await
        }
        "payments.walletChargeStatus" => {
            procedures::payments::wallet_charge_status(state, ctx, input).await
        }
        "payments.cancelWalletCharge" => {
            procedures::payments::cancel_wallet_charge_proc(state, ctx, input).await
        }
        "pharmacy.context" => procedures::pharmacy::context(state, ctx).await,
        "pharmacy.checkoutRequirements" => {
            procedures::pharmacy::checkout_requirements(state, ctx, input).await
        }
        "pharmacy.genericAlternatives" => {
            procedures::pharmacy::generic_alternatives(state, ctx, input).await
        }
        "pharmacy.listAuthorizations" => {
            procedures::pharmacy::list_authorizations(state, ctx, input).await
        }
        "pharmacy.createAuthorization" => {
            procedures::pharmacy::create_authorization(state, ctx, input).await
        }
        "pharmacy.revokeAuthorization" => {
            procedures::pharmacy::revoke_authorization(state, ctx, input).await
        }
        "pharmacy.listEvidence" => procedures::pharmacy::list_evidence(state, ctx, input).await,
        "pharmacy.recordEvidence" => procedures::pharmacy::record_evidence(state, ctx, input).await,
        "pharmacy.approveEvidence" => {
            procedures::pharmacy::approve_evidence(state, ctx, input).await
        }
        "pharmacy.revokeEvidence" => procedures::pharmacy::revoke_evidence(state, ctx, input).await,
        "pharmacy.listRecalls" => procedures::pharmacy::list_recalls(state, ctx, input).await,
        "pharmacy.getRecall" => procedures::pharmacy::get_recall(state, ctx, input).await,
        "pharmacy.affectedSales" => procedures::pharmacy::affected_sales(state, ctx, input).await,
        "pharmacy.createRecall" => procedures::pharmacy::create_recall(state, ctx, input).await,
        "pharmacy.closeRecall" => procedures::pharmacy::close_recall(state, ctx, input).await,
        "pharmacy.transitionLot" => procedures::pharmacy::transition_lot(state, ctx, input).await,
        "pharmacy.destroyLot" => procedures::pharmacy::destroy_lot(state, ctx, input).await,
        "pharmacy.fractionateLot" => procedures::pharmacy::fractionate_lot(state, ctx, input).await,
        "pharmacy.listFractionations" => {
            procedures::pharmacy::list_fractionations(state, ctx, input).await
        }
        "pharmacy.recordEnvironmentalLog" => {
            procedures::pharmacy::record_environmental_log(state, ctx, input).await
        }
        "pharmacy.listEnvironmentalLogs" => {
            procedures::pharmacy::list_environmental_logs(state, ctx, input).await
        }
        "pharmacy.getEnvironmentalReport" => {
            procedures::pharmacy::get_environmental_report(state, ctx, input).await
        }
        "pharmacy.importInvimaCatalog" => {
            procedures::pharmacy::import_invima_catalog(state, ctx, input).await
        }
        "pharmacy.searchInvimaCatalog" => {
            procedures::pharmacy::search_invima_catalog(state, ctx, input).await
        }
        "pharmacy.listFneAuthorizations" => {
            procedures::pharmacy::list_fne_authorizations(state, ctx, input).await
        }
        "pharmacy.createFneAuthorization" => {
            procedures::pharmacy::create_fne_authorization(state, ctx, input).await
        }
        "pharmacy.revokeFneAuthorization" => {
            procedures::pharmacy::revoke_fne_authorization(state, ctx, input).await
        }
        "pharmacy.getFneMonthlyReport" => {
            procedures::pharmacy::get_fne_monthly_report(state, ctx, input).await
        }
        "pharmacy.listCustomerAllergies" => {
            procedures::pharmacy::list_customer_allergies(state, ctx, input).await
        }
        "pharmacy.addCustomerAllergy" => {
            procedures::pharmacy::add_customer_allergy(state, ctx, input).await
        }
        "pharmacy.removeCustomerAllergy" => {
            procedures::pharmacy::remove_customer_allergy(state, ctx, input).await
        }
        "launchMigration.previewProducts" => {
            procedures::launch_migration::preview_products(state, ctx, input).await
        }
        "launchMigration.importProducts" => {
            procedures::launch_migration::import_products(state, ctx, input).await
        }
        "launchMigration.previewCustomers" => {
            procedures::launch_migration::preview_customers(state, ctx, input).await
        }
        "launchMigration.importCustomers" => {
            procedures::launch_migration::import_customers(state, ctx, input).await
        }
        "launchMigration.previewProviders" => {
            procedures::launch_migration::preview_providers(state, ctx, input).await
        }
        "launchMigration.importProviders" => {
            procedures::launch_migration::import_providers(state, ctx, input).await
        }
        "launchMigration.previewCustomerBalances" => {
            procedures::launch_migration::preview_customer_balances(state, ctx, input).await
        }
        "launchMigration.importCustomerBalances" => {
            procedures::launch_migration::import_customer_balances(state, ctx, input).await
        }
        "launchMigration.previewOpeningCash" => {
            procedures::launch_migration::preview_opening_cash(state, ctx, input).await
        }
        "launchMigration.importOpeningCash" => {
            procedures::launch_migration::import_opening_cash(state, ctx, input).await
        }
        "launchMigration.previewFiscalProfiles" => {
            procedures::launch_migration::preview_fiscal_profiles(state, ctx, input).await
        }
        "launchMigration.importFiscalProfiles" => {
            procedures::launch_migration::import_fiscal_profiles(state, ctx, input).await
        }
        "ai.settings.voiceAvailability" => {
            procedures::ai::settings_voice_availability(state, ctx).await
        }
        "ai.settings.get" => procedures::ai::settings_get(state, ctx).await,
        "ai.settings.update" => procedures::ai::settings_update(state, ctx, input).await,
        "ai.copilot.setResponseMode" => {
            procedures::ai::copilot_set_response_mode(state, ctx, input).await
        }
        "ai.copilot.chat" => procedures::ai::copilot_chat(state, ctx, input).await,
        "ai.anomalies.list" => procedures::ai::anomalies_list(state, ctx, input).await,
        "ai.anomalies.snooze" => procedures::ai::anomalies_snooze(state, ctx, input).await,
        "ai.invoiceOcr.extract" => procedures::ai::invoice_ocr_extract(state, ctx, input).await,
        "ai.invoiceOcr.confirm" => procedures::ai::invoice_ocr_confirm(state, ctx, input).await,
        "ai.usage" => procedures::ai::usage(state, ctx, input).await,
        "ai.usageByBreakdown" => procedures::ai::usage_by_breakdown(state, ctx, input).await,
        "ai.extractInvoiceLines" => procedures::ai::extract_invoice_lines(state, ctx, input).await,
        "ai.matchInvoiceLines" => procedures::ai::match_invoice_lines(state, ctx, input).await,
        "ai.transcribeAudio" => procedures::ai::transcribe_audio(state, ctx, input).await,
        "ai.parseCartCommand" => procedures::ai::parse_cart_command(state, ctx, input).await,
        "ai.completeTest" => procedures::ai::complete_test(state, ctx).await,
        "ai.reconcileBudgetHold" => procedures::ai::reconcile_budget_hold(state, ctx, input).await,
        _ => {
            if let Some((router, operation)) = path.split_once('.')
                && let Some(kind) = CustomerCatalogKind::from_router(router)
            {
                return procedures::customer_catalogs::dispatch(
                    state, ctx, kind, operation, path, input,
                )
                .await;
            }
            ProcedureOutcome::FallbackToFastify
        }
    }
}

async fn extract_inputs(
    method: &Method,
    query_params: &HashMap<String, String>,
    body: Body,
    is_batch: bool,
    count: usize,
) -> Result<Vec<Option<Value>>, TrpcError> {
    let raw_value: Option<Value> = if *method == Method::GET {
        match query_params.get("input") {
            Some(raw) if !raw.is_empty() => Some(serde_json::from_str(raw).map_err(|_| {
                TrpcError::new(
                    TrpcCode::ParseError,
                    "Unable to parse input query parameter",
                )
            })?),
            _ => None,
        }
    } else {
        let collected = body
            .collect()
            .await
            .map_err(|err| {
                if err.into_inner().is::<LengthLimitError>() {
                    crate::edge::body_too_large()
                } else {
                    TrpcError::new(TrpcCode::BadRequest, "Failed reading request body")
                }
            })?
            .to_bytes();
        if collected.is_empty() {
            None
        } else {
            Some(serde_json::from_slice(&collected).map_err(|_| {
                TrpcError::new(TrpcCode::ParseError, "Unable to parse JSON request body")
            })?)
        }
    };

    if is_batch {
        let map: Map<String, Value> = match raw_value {
            None => Map::new(),
            Some(Value::Object(m)) => m,
            Some(_) => {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Batch input must be a JSON object keyed by procedure index",
                ));
            }
        };
        Ok((0..count)
            .map(|i| map.get(&i.to_string()).cloned())
            .collect())
    } else {
        Ok(vec![raw_value])
    }
}

fn extract_item_status(val: &Value, fallback: StatusCode) -> StatusCode {
    if val.get("result").is_some() {
        return StatusCode::OK;
    }
    if let Some(code) = val
        .get("error")
        .and_then(|e| e.get("data"))
        .and_then(|d| d.get("httpStatus"))
        .and_then(Value::as_u64)
        && let Ok(sc) = StatusCode::from_u16(code as u16)
    {
        return sc;
    }
    fallback
}

fn resolve_batch_http_status(items: &[(Value, StatusCode)]) -> StatusCode {
    if items.len() == 1 {
        return items[0].1;
    }
    let first = items[0].1;
    if items.iter().all(|(_, s)| *s == first) {
        first
    } else {
        StatusCode::MULTI_STATUS
    }
}

fn json_response(
    status: StatusCode,
    value: Value,
    set_cookies: Vec<HeaderValue>,
    retry_after: Option<HeaderValue>,
) -> Response<Body> {
    let body = serde_json::to_vec(&value).unwrap_or_else(|_| b"{}".to_vec());
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8");
    if let Some(headers) = builder.headers_mut() {
        if let Some(ra) = retry_after {
            headers.insert(header::RETRY_AFTER, ra);
        }
        // Keep the last Set-Cookie per cookie name so session cookies minted
        // by auth.login/refresh supersede any pre-auth cookie from the hook.
        let mut deduped: Vec<(Option<String>, HeaderValue)> = Vec::new();
        for cookie in set_cookies {
            let name = cookie
                .to_str()
                .ok()
                .and_then(|s| s.split(';').next())
                .and_then(|pair| pair.split_once('='))
                .map(|(k, _)| k.trim().to_string());
            if let Some(ref k) = name
                && let Some(pos) = deduped
                    .iter()
                    .position(|(existing, _)| existing.as_deref() == Some(k.as_str()))
            {
                deduped[pos] = (name, cookie);
                continue;
            }
            deduped.push((name, cookie));
        }
        for (_, cookie) in deduped {
            headers.append(header::SET_COOKIE, cookie);
        }
    }
    builder
        .body(Body::from(body))
        .expect("json response builds")
}

/// Fallback handler for all non-tRPC routes (`/api/realtime/*`,
/// `/api/reports/day-close/artifacts/*`, etc.) forwarded transparently to Fastify.
pub async fn proxy_fallback(State(state): State<AppState>, req: Request<Body>) -> Response<Body> {
    match state.proxy {
        Some(ref proxy) => proxy.forward_raw(req).await,
        None => (StatusCode::NOT_FOUND, "Not Found").into_response(),
    }
}

#[allow(dead_code)]
fn _assert_headers_send(_: &HeaderMap) {}
