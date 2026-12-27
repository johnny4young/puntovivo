/** CUDS (SHA-384) helper for DIAN DSE (05) and NADS (95): tax 01 only, NumSNO before NitABS. */

import { sha384Hex, type FiscalEnvironment } from './cufe.js';

export interface CudsInput {
  /** Full document number with prefix (e.g. "SEDS984000001"). */
  documentNumber: string;
  /** ISO date (YYYY-MM-DD) in Colombia timezone. */
  issueDate: string;
  /** ISO time with offset (HH:mm:ss-05:00). */
  issueTime: string;
  /** Net subtotal before tax (ValDS). */
  subtotal: number;
  /** IVA (tax code '01') amount (ValImp). */
  ivaAmount: number;
  /** Payable total (ValTot). */
  totalAmount: number;
  /** Non-obligated supplier ID number (NumSNO), digits/chars without DV. */
  supplierIdNumber: string;
  /** Acquirer (tenant) NIT (NitABS), digits only without DV. */
  acquirerNit: string;
  /** Acquirer's DIAN software PIN. */
  softwarePin: string;
  environment: FiscalEnvironment;
}

function formatCudsAmount(value: number): string {
  if (!Number.isFinite(value)) return '0.00';
  return value.toFixed(2);
}

/** Compose the canonical Annex DS v1.1 CUDS preimage string. */
export function composeCudsInput(input: CudsInput): string {
  return (
    input.documentNumber +
    input.issueDate +
    input.issueTime +
    formatCudsAmount(input.subtotal) +
    '01' +
    formatCudsAmount(input.ivaAmount) +
    formatCudsAmount(input.totalAmount) +
    input.supplierIdNumber +
    input.acquirerNit +
    input.softwarePin +
    input.environment
  );
}

/** Compute the 96-character lowercase hex SHA-384 CUDS digest. */
export function computeCuds(input: CudsInput): string {
  return sha384Hex(composeCudsInput(input));
}
