// A-36 — per-route SEO metadata, now per locale.
//
// The React build prerendered Spanish only, so the English copy existed just as
// a client-side toggle and no crawler ever saw it. Astro emits a real HTML file
// per locale, which means English finally needs its own titles, descriptions,
// canonical URLs and hreflang pairing — that is what this table now carries.
//
// Kept in src/ (not a build script) so the node --test glob covers it: the test
// pins that every built route has an entry in every locale and that titles and
// descriptions stay unique, the regression that silently re-flattens SEO.

import { DEFAULT_LANG, SUPPORTED_LANGS } from '../i18n/config.js';

/** Canonical origin of the deployed site (Cloudflare Pages, custom domain). */
export const SITE_ORIGIN = 'https://puntovivo.app';

/** Every route the site builds, in both locales. */
export const ROUTES = [
  '/',
  '/sobre',
  '/docs',
  '/docs/empezar',
  '/docs/operacion',
  '/docs/rentabilidad',
  '/docs/administracion',
  '/docs/verticales',
  '/docs/verticales/tienda',
  '/docs/verticales/ferreteria',
  '/docs/verticales/restaurante',
  '/docs/verticales/comida-rapida',
  '/docs/verticales/mayorista',
  '/docs/verticales/carniceria',
  '/docs/verticales/drogueria',
  '/docs/faq',
  '/roadmap',
  '/contacto',
  '/atajos',
  '/migracion',
  '/seguridad',
  '/estado',
  '/releases',
];

/**
 * One entry per route per locale. `title` ≤ ~70 chars, `description` ≤ ~170
 * chars, in that locale's own voice — not a machine translation of the other.
 */
export const ROUTE_META = {
  es: {
    '/': {
      title: 'Puntovivo · POS offline para el comercio colombiano',
      description:
        'Caja, inventario y compras en una app de escritorio que no depende de internet. Cierre ciego, multi-sede, open source. En desarrollo activo.',
    },
    '/sobre': {
      title: 'Sobre Puntovivo · un POS honesto, en construcción',
      description:
        'Qué hace hoy, qué no hace todavía y por qué se construye en abierto. Sin clientes inventados ni promesas fiscales sin sello.',
    },
    '/docs': {
      title: 'Manual de usuario de Puntovivo · guías, verticales y FAQ',
      description:
        'Documentación oficial de Puntovivo v1.21.0: empiece su primer negocio, domine caja e inventario, mida rentabilidad y explore guías por vertical.',
    },
    '/docs/empezar': {
      title: 'Primeros pasos en Puntovivo · cree su primer negocio',
      description:
        'Instale Puntovivo, cree su negocio y cuenta propietaria, complete la configuración guiada, elija su perfil operativo y cree sus primeros productos.',
    },
    '/docs/operacion': {
      title: 'Operación diaria · caja, ventas, inventario y compras',
      description:
        'Paso a paso para abrir y cerrar caja en cierre ciego, cobrar con pagos mixtos, gestionar devoluciones, transferir existencias y comprar a proveedores.',
    },
    '/docs/rentabilidad': {
      title: 'Cierre del día, rentabilidad por medio de pago y comisiones',
      description:
        'Consulte ganancias por Efectivo, Tarjeta y Transferencia (Nequi, Bancolombia), filtre por producto, exporte CSV y configure comisiones en v1.21.0.',
    },
    '/docs/administracion': {
      title: 'Equipo, clave de administrador, impresoras y respaldos',
      description:
        'Cree usuarios y PIN de cajero, recupere la contraseña de administrador sin perder datos, configure impresoras térmicas y proteja respaldos cifrados.',
    },
    '/docs/verticales': {
      title: 'Guías por tipo de negocio · 7 verticales de Puntovivo',
      description:
        'Compare los siete perfiles de Puntovivo: tienda, ferretería, restaurante, comida rápida, mayorista, carnicería y droguería, con sus acciones clave.',
    },
    '/docs/verticales/tienda': {
      title: 'Puntovivo para tienda y minimarket · guía operativa',
      description:
        'Mostrador rápido con lector de código de barras, ventas suspendidas, empaques por unidad, redondeo de efectivo y cierre ciego diario.',
    },
    '/docs/verticales/ferreteria': {
      title: 'Puntovivo para ferretería · cotizaciones, corte y series',
      description:
        'Cotizaciones de obra convertibles a venta, corte a medida con fracciones, unidades equivalentes, herramientas serializadas y entregas en obra.',
    },
    '/docs/verticales/restaurante': {
      title: 'Puntovivo para restaurante · mesas, KDS y cuentas',
      description:
        'POS Táctil, mapa de mesas por zonas, rondas a cocina KDS, Mesero Móvil, modificadores obligatorios, propinas y división de cuentas.',
    },
    '/docs/verticales/comida-rapida': {
      title: 'Puntovivo para comida rápida y cafetería · POS y KDS',
      description:
        'Mostrador táctil conectado a cocina o barra KDS, modificadores de bebidas y combos, pagos divididos y control de comisiones de datáfono.',
    },
    '/docs/verticales/mayorista': {
      title: 'Puntovivo para mayorista y distribuidor · precios y sedes',
      description:
        'Cotizaciones B2B, tres niveles de precio por producto, ventas por caja o bulto, transferencias entre bodegas y exportación contable.',
    },
    '/docs/verticales/carniceria': {
      title: 'Puntovivo para carnicería · peso, GS1 y lotes frescos',
      description:
        'POS Táctil con unidades de masa, etiquetas GS1 de peso y precio, trazabilidad por lote con vencimiento y recetas de transformación.',
    },
    '/docs/verticales/drogueria': {
      title: 'Puntovivo para droguería y farmacia · lotes FEFO y fórmulas',
      description:
        'Rotación FEFO por vencimiento, sugerencias de genérico, alertas de alergias y duplicidad, evidencia de fórmula y bloqueo de controlados.',
    },
    '/docs/faq': {
      title: 'Preguntas frecuentes de Puntovivo · clave, caja y reportes',
      description:
        'Respuestas prácticas: olvidé la clave de administrador, ganancias por medio de pago, comisiones, actualizaciones a v1.21.0, impresoras y respaldos.',
    },
    '/roadmap': {
      title: 'Roadmap público de Puntovivo · evidencia y trabajo real',
      description:
        'Evidencia pendiente antes de un piloto, issues realizables y exploración sin fechas inventadas. Un tablero público, no una promesa de entrega.',
    },
    '/contacto': {
      title: 'Contacto · habla con el proyecto Puntovivo',
      description:
        'Preguntas, demos y propuestas: GitHub Issues, Discussions o correo directo. Respuesta de una persona, no de un bot.',
    },
    '/atajos': {
      title: 'Atajos de teclado de Puntovivo · vende sin soltar el teclado',
      description:
        'F1 cobra, F2 efectivo exacto, Alt+P busca. La chuleta completa de atajos del POS para cajeros que no usan mouse.',
    },
    '/migracion': {
      title: 'Importar un catálogo CSV o Excel a Puntovivo',
      description:
        'Prepara, mapea y revisa un archivo CSV o Excel de hasta 500 filas antes de guardar productos y stock inicial. Plantilla genérica incluida.',
    },
    '/seguridad': {
      title: 'Seguridad de Puntovivo · controles que viven en el código',
      description:
        'Base de datos cifrada, interfaz aislada, auditoría de lo sensible y actualizaciones que no confían de más. Cada afirmación corresponde a código abierto verificable.',
    },
    '/estado': {
      title: 'Estado de Puntovivo · qué está construido y qué falta',
      description:
        'La foto honesta del proyecto: caja, inventario, impuestos y precios ya funcionan; la certificación DIAN, la firma Windows y el piloto observado siguen pendientes.',
    },
    '/releases': {
      title: 'Versiones de Puntovivo · historial de cambios',
      description:
        'Cada versión publicada con sus notas de cambios, directo desde GitHub. El historial completo del POS open source para el comercio de LatAm.',
    },
  },
  en: {
    '/': {
      title: 'Puntovivo · offline-first POS for Colombian retail',
      description:
        'Register, inventory and purchasing in a desktop app that does not depend on the internet. Blind close, multi-site, open source. In active development.',
    },
    '/sobre': {
      title: 'About Puntovivo · an honest POS, still being built',
      description:
        'What it does today, what it does not do yet, and why it is built in the open. No invented customers and no unstamped fiscal promises.',
    },
    '/docs': {
      title: 'Puntovivo user manual · guides, verticals & FAQs',
      description:
        'Official Puntovivo v1.21.0 documentation: launch your first business, run cash and stock, track payment-method profit, and browse vertical playbooks.',
    },
    '/docs/empezar': {
      title: 'Getting started with Puntovivo · launch your first business',
      description:
        'Install Puntovivo, create your business and owner account, complete guided setup, choose a vertical profile, and build your first product catalog.',
    },
    '/docs/operacion': {
      title: 'Daily operations · cash register, sales, stock & orders',
      description:
        'Step-by-step workflows for opening and blind-closing cash, split-tender checkout, returns, inter-site stock transfers, and supplier purchases.',
    },
    '/docs/rentabilidad': {
      title: 'Day close, payment-method profitability & commissions',
      description:
        'View profit by Cash, Card, and Transfer accounts, filter products in one click, export CSV reports, and set card commissions in Puntovivo v1.21.0.',
    },
    '/docs/administracion': {
      title: 'Team, admin password recovery, printers & backups',
      description:
        'Manage roles and staff PINs, recover a forgotten admin password without losing data, configure thermal printers, and run encrypted backups.',
    },
    '/docs/verticales': {
      title: 'Guides by business type · 7 Puntovivo verticals',
      description:
        'Compare all seven Puntovivo profiles—store, hardware, restaurant, quick service, wholesale, butcher shop, and pharmacy—with real workflows.',
    },
    '/docs/verticales/tienda': {
      title: 'Puntovivo for stores & minimarkets · counter playbook',
      description:
        'Barcode-first checkout, parked carts, pack-to-unit conversions, cash rounding, transfer reconciliation, and daily blind cash close.',
    },
    '/docs/verticales/ferreteria': {
      title: 'Puntovivo for hardware stores · quotes, cuts & serials',
      description:
        'Project quotes convertible into sales, fractional cut-to-measure units, serialized power tool warranties, services, and job-site deliveries.',
    },
    '/docs/verticales/restaurante': {
      title: 'Puntovivo for restaurants · tables, KDS & split checks',
      description:
        'POS Touch, dining-room floor map, KDS kitchen routing, Mobile Waiter, required modifiers, courses, tips, and per-diner check splitting.',
    },
    '/docs/verticales/comida-rapida': {
      title: 'Puntovivo for quick service & cafés · touch POS & KDS',
      description:
        'Fast touch counter wired to KDS stations, drink and combo modifiers, split tenders, and card-terminal fee tracking without table overhead.',
    },
    '/docs/verticales/mayorista': {
      title: 'Puntovivo for wholesale & distributors · tiers & sites',
      description:
        'B2B quotations, three price tiers per product, case and pallet units, multi-warehouse stock transfers, customer credit, and accounting exports.',
    },
    '/docs/verticales/carniceria': {
      title: 'Puntovivo for butcher shops · weight, GS1 & fresh lots',
      description:
        'POS Touch with mass units, GS1 weight/price scale barcode decoding, perishable lot expiration tracking, and cut transformation recipes.',
    },
    '/docs/verticales/drogueria': {
      title: 'Puntovivo for pharmacies · FEFO lots & prescriptions',
      description:
        'FEFO expiration cues, generic savings suggestions, allergy and duplicate-ingredient alerts, prescription evidence, and blocked controlled drugs.',
    },
    '/docs/faq': {
      title: 'Puntovivo FAQs · admin password, profit & printing',
      description:
        'Practical answers on forgotten admin passwords, payment-method profit, commissions, upgrading to v1.21.0, thermal printers, and encrypted backups.',
    },
    '/roadmap': {
      title: 'Puntovivo public roadmap · evidence and tracked work',
      description:
        'Evidence required before a pilot, feasible GitHub issues and exploration without invented dates. A public board, not a delivery promise.',
    },
    '/contacto': {
      title: 'Contact · talk to the Puntovivo project',
      description:
        'Questions, demos and proposals: GitHub Issues, Discussions or a direct email. An answer written by a person, not by a bot.',
    },
    '/atajos': {
      title: 'Puntovivo keyboard shortcuts · sell without the mouse',
      description:
        'F1 charges, F2 exact cash, Alt+P searches. The complete POS shortcut cheat sheet for cashiers who never reach for a mouse.',
    },
    '/migracion': {
      title: 'Import a CSV or Excel catalog into Puntovivo',
      description:
        'Prepare, map and review a CSV or Excel file with up to 500 rows before saving products and opening stock. Generic template included.',
    },
    '/seguridad': {
      title: 'Puntovivo security · controls that live in the code',
      description:
        'Encrypted database, sandboxed interface, auditing of sensitive actions and updates that never over-trust. Every claim maps to verifiable open source code.',
    },
    '/estado': {
      title: 'Puntovivo status · what is built and what is missing',
      description:
        'The honest picture: register, inventory, taxes and pricing already work; DIAN certification, Windows signing and an observed pilot remain pending.',
    },
    '/releases': {
      title: 'Puntovivo releases · the change history',
      description:
        'Every published release with its change notes, straight from GitHub. The full history of the open source POS for LatAm retail.',
    },
  },
};

/** Open Graph locale tag per language. */
const OG_LOCALE = { es: 'es_CO', en: 'en_US' };

/** Escape the few characters that would break out of an HTML attribute. */
export function escapeHtml(value) {
  return String(value)
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;');
}

/**
 * Site-relative path for a route in a locale. The default language sits at the
 * root (`/sobre`); every other locale is prefixed (`/en/sobre`). This is a
 * canonical path — it never carries the deploy `base` prefix.
 */
export function localizedPath(lang, route) {
  const prefix = lang === DEFAULT_LANG ? '' : `/${lang}`;
  if (route === '/') return prefix === '' ? '/' : `${prefix}/`;
  return `${prefix}${route}`;
}

/**
 * Canonical URL for a route. The deploy `base` path is a hosting artifact
 * (GitHub Pages project prefix) — canonical URLs always live at the domain
 * root, with a trailing slash so they match the emitted directory files.
 */
export function canonicalUrl(lang, route) {
  const path = localizedPath(lang, route);
  return path === '/' ? `${SITE_ORIGIN}/` : `${SITE_ORIGIN}${path.replace(/\/$/, '')}/`;
}

/**
 * The hreflang cluster for one route: every locale plus x-default pointing at
 * the default language. This is what tells search engines the two pages are
 * translations of each other rather than duplicates.
 */
export function alternateLinks(route) {
  const links = SUPPORTED_LANGS.map(lang => ({ hreflang: lang, href: canonicalUrl(lang, route) }));
  links.push({ hreflang: 'x-default', href: canonicalUrl(DEFAULT_LANG, route) });
  return links;
}

/**
 * The <head> block for one route in one locale: title, description, canonical,
 * hreflang alternates, and the Open Graph / Twitter pair — the tags WhatsApp
 * and social scrapers read, which is how this market shares links.
 */
export function headTagsFor(lang, route) {
  const meta = ROUTE_META[lang]?.[route];
  if (!meta) {
    throw new Error(`routeMeta: no entry for route "${route}" in locale "${lang}".`);
  }
  const title = escapeHtml(meta.title);
  const description = escapeHtml(meta.description);
  const canonical = canonicalUrl(lang, route);
  return [
    `<title>${title}</title>`,
    `<meta name="description" content="${description}" />`,
    `<link rel="canonical" href="${canonical}" />`,
    ...alternateLinks(route).map(
      a => `<link rel="alternate" hreflang="${a.hreflang}" href="${a.href}" />`
    ),
    `<meta property="og:type" content="website" />`,
    `<meta property="og:site_name" content="Puntovivo" />`,
    `<meta property="og:title" content="${title}" />`,
    `<meta property="og:description" content="${description}" />`,
    `<meta property="og:url" content="${canonical}" />`,
    `<meta property="og:locale" content="${OG_LOCALE[lang] ?? OG_LOCALE[DEFAULT_LANG]}" />`,
    `<meta property="og:image" content="${SITE_ORIGIN}/og.png" />`,
    `<meta property="og:image:width" content="1200" />`,
    `<meta property="og:image:height" content="630" />`,
    `<meta name="twitter:card" content="summary_large_image" />`,
    `<meta name="twitter:image" content="${SITE_ORIGIN}/og.png" />`,
    `<meta name="twitter:title" content="${title}" />`,
    `<meta name="twitter:description" content="${description}" />`,
  ].join('\n    ');
}

/** sitemap.xml body — every route in every locale, cross-linked by hreflang. */
export function sitemapXml(routes = ROUTES, langs = SUPPORTED_LANGS) {
  const urls = [];
  for (const route of routes) {
    for (const lang of langs) {
      const alternates = alternateLinks(route)
        .map(a => `    <xhtml:link rel="alternate" hreflang="${a.hreflang}" href="${a.href}"/>`)
        .join('\n');
      urls.push(`  <url>\n    <loc>${canonicalUrl(lang, route)}</loc>\n${alternates}\n  </url>`);
    }
  }
  return `<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9" xmlns:xhtml="http://www.w3.org/1999/xhtml">\n${urls.join('\n')}\n</urlset>\n`;
}

/** robots.txt body — allow everything, point at the sitemap. */
export function robotsTxt() {
  return `User-agent: *\nAllow: /\n\nSitemap: ${SITE_ORIGIN}/sitemap.xml\n`;
}
