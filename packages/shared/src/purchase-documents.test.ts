import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  PURCHASE_DOCUMENT_MIME_EXTENSIONS,
  PURCHASE_DOCUMENT_MIME_TYPES,
  isPurchaseDocumentMimeType,
  purchaseDocumentExtensionForMime,
} from './purchase-documents.ts';

describe('validación de tipos MIME para documentos de compra', () => {
  it('acepta exactamente los tipos MIME permitidos y devuelve su extensión canónica', () => {
    for (const mime of PURCHASE_DOCUMENT_MIME_TYPES) {
      assert.equal(isPurchaseDocumentMimeType(mime), true);
      assert.equal(
        purchaseDocumentExtensionForMime(mime),
        PURCHASE_DOCUMENT_MIME_EXTENSIONS[mime]
      );
    }
  });

  it('falla cerrado ante tipos no permitidos, variantes con parámetros o formatos activos', () => {
    const rejected = [
      '',
      'image/svg+xml',
      'text/html',
      'application/javascript',
      'application/pdf; charset=utf-8',
      'APPLICATION/PDF',
      'image/gif',
    ];

    for (const mime of rejected) {
      assert.equal(isPurchaseDocumentMimeType(mime), false, `debió rechazar ${mime}`);
      assert.equal(purchaseDocumentExtensionForMime(mime), '', `debió devolver vacío para ${mime}`);
    }
  });
});
