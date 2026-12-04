import assert from 'node:assert/strict';
import { readFileSync, existsSync } from 'node:fs';
import test from 'node:test';
import { matchesDocsQuery, matchesSearch, normalizeSearch } from './manualSearch.js';
import { DOCS_RELEASE_TAG, LEGACY_HASH_MAP, SEARCH_SYNONYMS, toInlineJson } from './docsConstants.js';
import { ROUTES } from './routeMeta.js';

const locales = Object.fromEntries(
  ['es', 'en'].map(lang => [
    lang,
    JSON.parse(readFileSync(new URL(`../content/manual/${lang}.json`, import.meta.url), 'utf8')),
  ])
);

const GUIDE_SLUGS = ['empezar', 'operacion', 'rentabilidad', 'administracion'];
const VERTICAL_SLUGS = [
  'tienda',
  'ferreteria',
  'restaurante',
  'comida-rapida',
  'mayorista',
  'carniceria',
  'drogueria',
];

function shape(value) {
  if (Array.isArray(value)) return value.map(shape);
  if (value && typeof value === 'object')
    return Object.fromEntries(
      Object.keys(value)
        .sort()
        .map(key => [key, shape(value[key])])
    );
  return typeof value;
}

test('manual hub has full EN/ES structural parity across guides, verticals, and FAQs', () => {
  assert.deepEqual(shape(locales.en), shape(locales.es));

  for (const [lang, manual] of Object.entries(locales)) {
    const other = locales[lang === 'es' ? 'en' : 'es'];
    assert.ok(manual.ui.searchResults.includes('{count}'));
    for (const key of ['copyLink', 'copiedLink', 'copyFailedLink']) {
      assert.ok(manual.ui[key]?.length > 5, `${lang}: ui.${key} missing`);
    }
    assert.equal(manual.quickStart.length, 4);
    assert.ok(manual.popularQueries.length >= 4);
    assert.equal(manual.urgentLinks.length, 4);
    assert.equal(manual.rolePaths.length, 3);
    for (const item of manual.urgentLinks) {
      assert.ok(ROUTES.includes(item.route), `${lang}: urgent link route ${item.route} missing`);
    }
    for (const card of manual.rolePaths) {
      for (const link of card.links) {
        assert.ok(ROUTES.includes(link.route), `${lang}: role link route ${link.route} missing`);
      }
    }

    assert.deepEqual(
      manual.guides.map(g => g.slug),
      GUIDE_SLUGS
    );
    for (const guide of manual.guides) {
      assert.ok(ROUTES.includes(guide.route), `${lang}: route ${guide.route} missing in ROUTES`);
      assert.notEqual(
        guide.title,
        other.guides.find(g => g.slug === guide.slug).title
      );
      for (const task of guide.tasks) {
        assert.ok(task.steps.length >= 5, `${lang} ${task.id} needs operational steps`);
        assert.ok(existsSync(new URL(`../../../${task.source}`, import.meta.url)), task.source);
        assert.ok(task.check.length > 40, `${lang} ${task.id} needs explicit limits`);
        if (task.screenshot) {
          assert.ok(
            existsSync(new URL(`../../public${task.screenshot.src}`, import.meta.url)),
            `${lang} ${task.id} missing screenshot ${task.screenshot.src}`
          );
        }
        for (const rel of task.related) {
          assert.ok(ROUTES.includes(rel.route), `${task.id} links to unknown route ${rel.route}`);
        }
      }
    }

    assert.deepEqual(
      manual.verticals.map(v => v.slug),
      VERTICAL_SLUGS
    );
    for (const vertical of manual.verticals) {
      assert.ok(ROUTES.includes(vertical.route), `${lang}: route ${vertical.route} missing`);
      assert.ok(vertical.setupSteps.length >= 4, `${lang} ${vertical.slug} needs setup steps`);
      assert.ok(vertical.workflows.length >= 2, `${lang} ${vertical.slug} needs daily workflows`);
      assert.ok(vertical.faqs.length >= 4, `${lang} ${vertical.slug} needs vertical FAQs`);
      assert.ok(existsSync(new URL(`../../../${vertical.source}`, import.meta.url)), vertical.source);
      assert.notEqual(
        vertical.title,
        other.verticals.find(v => v.slug === vertical.slug).title
      );
    }

    const allFaqs = manual.faqGroups.flatMap(g => g.items);
    assert.ok(allFaqs.some(f => f.id === 'forgot-admin-password'), `${lang}: missing admin recovery FAQ`);
    assert.ok(allFaqs.some(f => f.id === 'how-payment-profitability'), `${lang}: missing profitability FAQ`);
    assert.ok(allFaqs.some(f => f.id === 'configure-commissions'), `${lang}: missing commissions FAQ`);
    assert.ok(allFaqs.some(f => f.id === 'how-to-update'), `${lang}: missing update FAQ`);
    for (const faq of allFaqs) {
      if (faq.link) {
        assert.ok(ROUTES.includes(faq.link.route), `${faq.id} links to unknown route ${faq.link.route}`);
      }
    }
  }
});

// Ids a `route#hash` link can land on, per locale: task articles and FAQ groups/items.
function anchorIds(manual) {
  const ids = new Map();
  for (const guide of manual.guides) ids.set(guide.route, new Set(guide.tasks.map(t => t.id)));
  ids.set(
    '/docs/faq',
    new Set(manual.faqGroups.flatMap(g => [g.id, ...g.items.map(item => item.id)]))
  );
  return ids;
}

function linkPairs(value, found = []) {
  if (Array.isArray(value)) value.forEach(item => linkPairs(item, found));
  else if (value && typeof value === 'object') {
    if (typeof value.route === 'string' && value.hash) found.push([value.route, value.hash]);
    Object.values(value).forEach(item => linkPairs(item, found));
  }
  return found;
}

test('cross-page route#hash links, legacy bookmarks and search synonyms point at real ids', () => {
  for (const [lang, manual] of Object.entries(locales)) {
    const ids = anchorIds(manual);
    const pairs = linkPairs(manual);
    assert.ok(pairs.length > 20, `${lang}: expected link pairs to validate`);
    for (const [route, hash] of pairs) {
      assert.ok(ids.get(route)?.has(hash), `${lang}: ${route}#${hash} has no matching id`);
    }
    for (const [legacy, target] of Object.entries(LEGACY_HASH_MAP)) {
      const [route, hash] = target.split('#');
      assert.ok(ROUTES.includes(route), `legacy ${legacy} -> unknown route ${route}`);
      if (hash) assert.ok(ids.get(route)?.has(hash), `${lang}: legacy ${legacy} -> ${target} missing`);
    }
    const everyId = new Set([...ids.values()].flatMap(set => [...set]));
    for (const key of Object.keys(SEARCH_SYNONYMS)) {
      assert.ok(everyId.has(key), `${lang}: search synonym key ${key} matches no task or FAQ id`);
    }
  }
});

test('SERP descriptions and the hub version card follow the documented release tag', () => {
  const meta = readFileSync(new URL('./routeMeta.js', import.meta.url), 'utf8');
  for (const tag of new Set(meta.match(/\bv\d+\.\d+\.\d+\b/g) ?? [])) {
    assert.equal(tag, DOCS_RELEASE_TAG, `routeMeta.js mentions ${tag}`);
  }
  for (const [lang, manual] of Object.entries(locales)) {
    assert.ok(manual.ui.version.includes(DOCS_RELEASE_TAG), `${lang}: ui.version lacks the release tag`);
  }
});

test('inline JSON for script tags cannot close the tag or open a comment', () => {
  const out = toInlineJson({ text: 'a </script><!-- b' });
  assert.ok(!out.includes('<'));
  assert.equal(JSON.parse(out).text, 'a </script><!-- b');
});

test('manual search handles accents, multiple terms, whitespace and literal punctuation', () => {
  assert.equal(normalizeSearch('  Configuración  '), 'configuracion');
  assert.ok(matchesSearch('Configuración de impresión y caja', 'CAJA impresion'));
  assert.ok(matchesSearch('Café y ferretería', 'cafe ferreteria'));
  assert.ok(matchesSearch('Open register', ' \t '));
  assert.ok(!matchesSearch('Open register', 'register backup'));
  assert.ok(matchesSearch('ESC/POS (TCP)', '(TCP)'));
  assert.ok(!matchesSearch('Open register', '<script>'));
});

test('forgiving docs search matches 1st-person Spanish phrasing and ignores stopwords', () => {
  const adminRecovery = 'Recuperar la contraseña de un administrador que olvidó su clave';
  assert.ok(matchesDocsQuery(adminRecovery, 'olvidé la clave'));
  assert.ok(matchesDocsQuery(adminRecovery, 'olvidé mi contraseña'));
  assert.ok(matchesDocsQuery('Recover a forgotten administrator password', 'forgot my password'));
  assert.ok(!matchesDocsQuery(adminRecovery, 'zzzznoexiste'));
});

test('docs search inflection only matches a whole word, never the stem inside another word', () => {
  assert.ok(matchesDocsQuery('Cerrar las ventas del día', 'vento'));
  assert.ok(!matchesDocsQuery('Programar un evento', 'venta'));
  assert.ok(!matchesDocsQuery('Ventilación del local', 'venta'));
  assert.ok(matchesDocsQuery('Total (cajo)', '(caja'));
});
