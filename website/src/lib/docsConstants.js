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
  'admin-recovery':
    'clave contrasena password olvide recupere recuperar acceso reset cli consola emergencia touch id windows hello biometria huella',
  'attendance-corrections':
    'asistencia turno correccion corregir marcacion entrada salida pausa horas extra traslape cruce autocorreccion auditoria attendance shift correction overlap',
  'forgot-admin-password':
    'clave contrasena password olvide recupere recuperar acceso reset cli consola emergencia touch id windows hello biometria huella',
  'password-policy':
    'politica contrasena clave caducidad vencimiento sin friccion recomendada estricta controles',
  'password-policy-how':
    'politica contrasena clave caducidad vencimiento sin friccion recomendada estricta controles',
  'cash-handoff':
    'relevo entrega turno entregar recibir caja conteo ciego cambio cajero suspendidas handoff',
  'cash-handoff-how':
    'relevo entrega turno entregar recibir caja conteo ciego cambio cajero suspendidas handoff',
  'phone-pos-quick-keys':
    'celular telefono movil camara escaner lector codigo barras teclas rapidas un toque valor',
  'phone-camera-pos':
    'celular telefono movil camara escaner lector codigo barras linterna android iphone',
  'promotions-combos':
    'promocion promociones 2x1 3x2 nxm descuento horario combo kit ancheta retornable gondola etiqueta balanza gs1',
  'owner-companion':
    'companion celular dueno gerente aprobacion aprobar descuento margen pin push notificaciones resumen matutino buenos dias',
  'owner-companion-how':
    'companion celular dueno gerente aprobacion aprobar descuento margen pin push notificaciones resumen matutino',
  'dian-numbering':
    'dian resolucion rango numeracion consecutivo prefijo vencimiento factura electronica ubl xades soap',
  sales: 'cobrar fiar credito abono abonar cuenta cliente f9 novedad qr transferencia whatsapp',
  returns: 'devolucion devoluciones recibo f9 novedad cambio reembolso anular aprobacion',
  purchasing:
    'compra compras proveedor orden imprimir remision factura adjuntar foto consolidar pagar cotizacion whatsapp copiar',
  products: 'producto importar pegar celdas excel google sheets csv empaque bascula gs1',
  'customer-abono-register': 'abono abonar fiado fiar credito cartera deuda cuenta cliente caja',
  'paste-excel-import': 'pegar celdas portapapeles excel google sheets libreoffice csv importar',
  'payment-profitability':
    'ganancia utilidad nequi bancolombia daviplata transferencia tarjeta efectivo',
  'profitability-report': 'ganancia utilidad margen csv reporte productos nequi bancolombia',
  'negative-balances': 'saldo negativo favor anticipo abono devolucion anulacion cartera credito',
  'overdue-receivables':
    'cartera vencida mora plazo dias credito fiado cobrar deudor abono whatsapp recordatorio overdue receivables',
  'commissions-managers': 'datafono comision comisiones porcentaje gerente tarjeta',
  'how-payment-profitability':
    'ganancia utilidad nequi bancolombia daviplata transferencia tarjeta efectivo',
  'configure-commissions': 'datafono comision comisiones porcentaje gerente tarjeta',
  printing: 'impresora termica usb tcp ticket recibo factura',
  'printer-not-printing': 'impresora termica usb tcp ticket recibo factura',
  'sync-change-failed':
    'sincronizacion sincronizar cola pendiente fallo error reintentar sync retry',
};
