import es from '../content/manual/es.json';
import en from '../content/manual/en.json';
import { localizedHref } from './paths.js';

export const DOCS_RELEASE_TAG = 'v1.21.0';

export const MANUALS = { es, en };

export function getManual(lang) {
  return lang === 'en' ? en : es;
}

/** Ordered vertical slugs shared by ES and EN static routes. */
export const VERTICAL_SLUGS = es.verticals.map(v => v.slug);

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

/**
 * Full ordered reading sequence for Previous / Next pagination across the docs hub.
 */
export function getReadingSequence(manual) {
  return [
    ...manual.guides.map(g => ({ route: g.route, title: g.shortTitle })),
    { route: '/docs/verticales', title: manual.verticalsPage.kicker },
    ...manual.verticals.map(v => ({ route: v.route, title: v.title })),
    { route: '/docs/faq', title: manual.faqPage.kicker },
  ];
}

export function getPrevNext(manual, currentRoute) {
  const seq = getReadingSequence(manual);
  const idx = seq.findIndex(item => item.route === currentRoute);
  if (idx === -1) return { prev: null, next: null };
  return {
    prev: idx > 0 ? seq[idx - 1] : null,
    next: idx < seq.length - 1 ? seq[idx + 1] : null,
  };
}

const SEARCH_SYNONYMS = {
  'admin-recovery': 'clave contrasena password olvide recupere recuperar acceso reset',
  'forgot-admin-password': 'clave contrasena password olvide recupere recuperar acceso reset',
  'payment-profitability': 'ganancia utilidad nequi bancolombia daviplata transferencia tarjeta efectivo',
  'profitability-report': 'ganancia utilidad margen csv reporte productos nequi bancolombia',
  'commissions-managers': 'datafono comision comisiones porcentaje gerente tarjeta',
  'how-payment-profitability': 'ganancia utilidad nequi bancolombia daviplata transferencia tarjeta efectivo',
  'configure-commissions': 'datafono comision comisiones porcentaje gerente tarjeta',
  printing: 'impresora termica usb tcp ticket recibo factura',
  'printer-not-printing': 'impresora termica usb tcp ticket recibo factura',
};

/**
 * Flatten all guides, tasks, verticals, workflows, and FAQs into a static client search index.
 */
export function buildSearchIndex(manual, base, lang) {
  const items = [];
  const toHref = (route, hash = '') => {
    const url = localizedHref(base, lang, route);
    return hash ? `${url}#${hash}` : url;
  };

  for (const guide of manual.guides) {
    for (const task of guide.tasks) {
      items.push({
        kind: 'guide',
        kindLabel: manual.ui.kindLabels.guide,
        section: guide.shortTitle,
        title: task.title,
        excerpt: task.intro,
        href: toHref(guide.route, task.id),
        text: [
          guide.title,
          task.title,
          task.where,
          task.intro,
          ...task.steps,
          task.check,
          SEARCH_SYNONYMS[task.id] ?? '',
        ].join(' '),
      });
    }
  }

  for (const vertical of manual.verticals) {
    items.push({
      kind: 'vertical',
      kindLabel: manual.ui.kindLabels.vertical,
      section: vertical.title,
      title: vertical.title,
      excerpt: vertical.shortSummary,
      href: toHref(vertical.route),
      text: [
        vertical.title,
        vertical.shortSummary,
        vertical.intro,
        vertical.focus,
        ...vertical.setupSteps,
        ...vertical.workflows.flatMap(w => [w.title, ...w.steps]),
        ...vertical.faqs.flatMap(f => [f.q, f.a]),
      ].join(' '),
    });
  }

  for (const group of manual.faqGroups) {
    for (const item of group.items) {
      items.push({
        kind: 'faq',
        kindLabel: manual.ui.kindLabels.faq,
        section: group.title,
        title: item.q,
        excerpt: item.a,
        href: toHref('/docs/faq', item.id),
        text: [
          group.title,
          item.q,
          item.a,
          ...(item.steps ?? []),
          item.note ?? '',
          SEARCH_SYNONYMS[item.id] ?? '',
        ].join(' '),
      });
    }
  }

  return items;
}
