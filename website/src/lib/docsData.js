import es from '../content/manual/es.json';
import en from '../content/manual/en.json';
import { localizedHref } from './paths.js';
import { SEARCH_SYNONYMS } from './docsConstants.js';

export {
  DOCS_RELEASE_TAG,
  LEGACY_HASH_MAP,
  toInlineJson,
} from './docsConstants.js';

export const MANUALS = { es, en };

export function getManual(lang) {
  return lang === 'en' ? en : es;
}

/** Ordered vertical slugs shared by ES and EN static routes. */
export const VERTICAL_SLUGS = es.verticals.map(v => v.slug);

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
