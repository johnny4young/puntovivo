// Docs constants kept free of JSON imports so node:test can load them directly.
export const DOCS_RELEASE_TAG = 'v1.21.0';

/** JSON for an inline `<script type="application/json">`: `<` is escaped so copy can never close the tag. */
export function toInlineJson(value) {
  return JSON.stringify(value).replace(/</g, '\\u003c');
}

/** Legacy single-page `/docs#<id>` targets mapped to their new multi-page destination. */
export const LEGACY_HASH_MAP = {
  start: '/docs/empezar#start',
  setup: '/docs/empezar#setup',
  profiles: '/docs/empezar#profiles',
  products: '/docs/empezar#products',
  inventory: '/docs/operacion#inventory',
  purchasing: '/docs/operacion#purchasing',
  cash: '/docs/operacion#cash',
  sales: '/docs/operacion#sales',
  returns: '/docs/operacion#returns',
  users: '/docs/administracion#users',
  printing: '/docs/administracion#printing',
  backup: '/docs/administracion#backup',
  optional: '/docs/administracion#optional',
  faq: '/docs/faq',
};

export const SEARCH_SYNONYMS = {
  'admin-recovery': 'clave contrasena password olvide recupere recuperar acceso reset',
  'forgot-admin-password': 'clave contrasena password olvide recupere recuperar acceso reset',
  'password-policy':
    'politica contrasena clave caducidad vencimiento sin friccion recomendada estricta controles',
  'password-policy-how':
    'politica contrasena clave caducidad vencimiento sin friccion recomendada estricta controles',
  'payment-profitability':
    'ganancia utilidad nequi bancolombia daviplata transferencia tarjeta efectivo',
  'profitability-report': 'ganancia utilidad margen csv reporte productos nequi bancolombia',
  'commissions-managers': 'datafono comision comisiones porcentaje gerente tarjeta',
  'how-payment-profitability':
    'ganancia utilidad nequi bancolombia daviplata transferencia tarjeta efectivo',
  'configure-commissions': 'datafono comision comisiones porcentaje gerente tarjeta',
  printing: 'impresora termica usb tcp ticket recibo factura',
  'printer-not-printing': 'impresora termica usb tcp ticket recibo factura',
};
