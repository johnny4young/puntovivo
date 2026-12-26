// fiscal proof section of the sale receipt ( slice 29).

import i18next from 'i18next';
import type { TFunction } from 'i18next';
import type { FiscalDocumentStatus } from '@/components/fiscal/FiscalStatusBadge';
import { fiscalIdentifierLabelKey } from '@/features/fiscal/identifierLabel';
import { escapeHtml } from './escape';
import type { ReceiptFiscalDocument } from './types';

function isPlaceholderCufe(cufe: string | null | undefined): boolean {
  if (!cufe) return true;
  return cufe.startsWith('pending-');
}

/**
 * Mirrors `qr-builder.ts::QR_ELIGIBLE_STATUSES`. The CUFE is rendered in
 * full ONLY when the document is in a status the provider has acknowledged
 * (`accepted` or `sent`) AND the cufe is no longer the placeholder. Other
 * statuses (`pending` / `contingency` / `rejected`) render the status copy
 * after the CUFE label so the receipt never claims acceptance based on a
 * placeholder string.
 */
const CUFE_ELIGIBLE_STATUSES: ReadonlySet<FiscalDocumentStatus> = new Set(['accepted', 'sent']);

function normalizeFiscalCountryCode(countryCode: string): string {
  return countryCode.toUpperCase();
}

function getFiscalAuthorityLabel(t: TFunction, countryCode: string): string {
  const normalized = normalizeFiscalCountryCode(countryCode);
  return t(`receipts:fiscal.authority.${normalized}`, {
    defaultValue: normalized,
  });
}

/**
 * Render the fiscal proof block(s) for a receipt.
 *
 * Always prints document number + kind + status copy. Conditionally
 * prints the full CUFE (only when status='accepted' AND the cufe is
 * not the `pending-<nanoid>` placeholder; otherwise prints `(<status
 * label>)`). Conditionally prints a QR PNG (only when `qrPayload`
 * is non-null — the server's `buildFiscalQrPayload` already gates
 * on status + placeholder).
 *
 * The QR PNG is generated via dynamic-imported `qrcode` so the
 * library never lands in the main app bundle — only loaded when
 * a fiscal sale is actually being printed.
 *
 * Status copy is the SINGLE SOURCE OF TRUTH for the fiscal section.
 * The receipt never infers "Aceptado" from CUFE presence — a
 * contingency document always says "Contingencia" prominently.
 */
export async function buildFiscalSection(docs: ReceiptFiscalDocument[]): Promise<string> {
  if (!docs.length) return '';

  // `receipts` + `fiscal` are lazy namespaces; ensure they are
  // loaded before `getFixedT` reads them so a receipt printed from a screen
  // that never mounted them (e.g. straight after a sale) renders real copy
  // instead of raw keys.
  await i18next.loadNamespaces(['receipts', 'fiscal']);
  const t = i18next.getFixedT(null, ['receipts', 'fiscal']);

  // Lazy-load qrcode only when we need at least one QR.
  const someNeedsQr = docs.some(d => d.maturity === 'certified' && d.qrPayload != null);
  let toDataURL: ((text: string, options?: object) => Promise<string>) | null = null;
  if (someNeedsQr) {
    const qrcodeMod = await import('qrcode');
    toDataURL = qrcodeMod.toDataURL;
  }

  const blocks: string[] = [];
  for (const doc of docs) {
    const statusLabel = t(`fiscal:status.${doc.status}`);
    const kindLabel = t(`fiscal:kind.${doc.kind}`, { defaultValue: doc.kind });
    const sourceLabel = t(`receipts:fiscal.source.${doc.source}`);
    const authorityLabel = getFiscalAuthorityLabel(t, doc.countryCode);
    const isCertified = doc.maturity === 'certified';
    const hasFinalIdentifier = !isPlaceholderCufe(doc.cufe);
    const showIdentifier =
      hasFinalIdentifier && (!isCertified || CUFE_ELIGIBLE_STATUSES.has(doc.status));
    const identifierLabel = isCertified
      ? t(fiscalIdentifierLabelKey(doc.countryCode, doc.kind, doc.contingencyType))
      : t('receipts:fiscal.localIdentifierLabel');
    const identifierText = showIdentifier ? doc.cufe : `(${statusLabel})`;
    const maturityLabel = isCertified ? null : t(`fiscal:maturity.${doc.maturity}`);
    const nonCertifiedNotice = isCertified
      ? null
      : t(`receipts:fiscal.nonCertifiedNotice.${doc.maturity}`, {
          authority: authorityLabel,
        });

    let qrImg = '';
    if (isCertified && doc.qrPayload && toDataURL) {
      try {
        const dataUrl = await toDataURL(doc.qrPayload, {
          errorCorrectionLevel: 'M',
          margin: 1,
          scale: 6,
        });
        qrImg = `<img class="receipt-fiscal-qr" src="${dataUrl}" alt="${escapeHtml(
          t('receipts:fiscal.qrCaption', { authority: authorityLabel })
        )}" />`;
      } catch {
        // Encoding failure must NEVER block the print. Fall back to no QR;
        // the status copy + document number stay rendered.
        qrImg = '';
      }
    }

    blocks.push(`
      <section class="receipt-fiscal">
        <div class="section-label">${escapeHtml(t('receipts:fiscal.sectionTitle'))}</div>
        <div class="meta-grid">
          <div class="meta-row">
            <span class="muted">${escapeHtml(t('receipts:fiscal.kindLabel'))}</span>
            <span>${escapeHtml(kindLabel)}</span>
          </div>
          <div class="meta-row">
            <span class="muted">${escapeHtml(t('receipts:fiscal.documentNumber'))}</span>
            <span>${escapeHtml(doc.documentNumber)}</span>
          </div>
          <div class="meta-row">
            <span class="muted">${escapeHtml(t('receipts:fiscal.statusLabel'))}</span>
            <span class="receipt-fiscal-status">${escapeHtml(statusLabel)}</span>
          </div>
          ${
            maturityLabel
              ? `<div class="meta-row receipt-fiscal-maturity-row">
            <span class="muted">${escapeHtml(t('receipts:fiscal.maturityLabel'))}</span>
            <span>${escapeHtml(maturityLabel)}</span>
          </div>`
              : ''
          }
          ${
            doc.resolution
              ? `<div class="meta-row receipt-fiscal-resolution-row">
            <span class="muted">${escapeHtml(t('receipts:fiscal.resolution'))}</span>
            <span>${escapeHtml(doc.resolution)}</span>
          </div>`
              : ''
          }
          ${
            doc.creditDueDate
              ? `<div class="meta-row receipt-fiscal-due-date-row">
            <span class="muted">${escapeHtml(t('receipts:fiscal.dueDate'))}</span>
            <span>${escapeHtml(doc.creditDueDate)}</span>
          </div>`
              : ''
          }
          <div class="meta-row receipt-fiscal-cufe-row">
            <span class="muted">${escapeHtml(identifierLabel)}</span>
            <span class="receipt-fiscal-cufe">${escapeHtml(identifierText)}</span>
          </div>
          <div class="meta-row receipt-fiscal-source-row">
            <span class="muted">${escapeHtml(t('receipts:fiscal.sourceLabel'))}</span>
            <span>${escapeHtml(sourceLabel)}</span>
          </div>
        </div>
        ${
          nonCertifiedNotice
            ? `<p class="receipt-fiscal-notice">${escapeHtml(nonCertifiedNotice)}</p>`
            : ''
        }
        ${qrImg}
      </section>
    `);
  }

  return blocks.join('\n');
}
