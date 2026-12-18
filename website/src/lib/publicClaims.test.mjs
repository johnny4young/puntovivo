import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import test from 'node:test';

import { canonicalCombo, SITE_SHORTCUTS } from './shortcutClaims.js';

const here = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(here, '../../..');
const locales = Object.fromEntries(
  ['en', 'es'].map(lang => [
    lang,
    JSON.parse(readFileSync(path.join(here, '..', 'i18n', `${lang}.json`), 'utf8')),
  ])
);

test('migration copy uses the same batch limit as the shipped import contract', () => {
  const schema = readFileSync(
    path.join(repoRoot, 'packages/server/src/trpc/schemas/launchMigration.ts'),
    'utf8'
  );
  const match = schema.match(/MAX_PRODUCT_IMPORT_ROWS = ([\d_]+);/);
  assert.ok(match, 'could not read the product import row limit');
  // Accept the localized thousands separator: 2,000 (en) or 2.000 (es).
  const limit = match[1].replace(/_/g, '').replace(/(\d)(?=(\d{3})+$)/g, '$1[.,]?');

  for (const [lang, locale] of Object.entries(locales)) {
    const copy = JSON.stringify(locale.migracion);
    assert.match(locale.migracion.badgeTime, new RegExp(limit), `${lang} hides the real limit`);
    assert.match(copy, new RegExp(`up to ${limit}|hasta ${limit}`, 'i'));
    assert.doesNotMatch(
      copy,
      /30 (?:to|a) 90|no downtime|sin downtime|50[.,]000 lines|50[.,]000 líneas/i
    );
    assert.equal(locale.migracion.mapping.length, 5);
    const profiles = locale.migracion.mapping.map(item => item.from).join(' ');
    assert.match(profiles, /Loyverse/i);
    assert.match(profiles, /Alegra/i);
    assert.match(profiles, /Siigo/i);
    assert.match(profiles, /World Office/i);
    assert.match(JSON.stringify(locale.migracion), /confirm|confirma/i);
    assert.match(
      locale.migracion.compatDesc,
      /generic mapper|mapeo genérico/i,
      `${lang} must expose the fail-closed fallback`
    );
  }
});

test('AI privacy and embedding copy exposes the actual provider boundary', () => {
  for (const locale of Object.values(locales)) {
    const faq = locale.aiFaq.items.map(item => item.a).join(' ');
    assert.match(faq, /customer names|nombres de .*clientes/i);
    assert.match(faq, /invoice image|imagen de la factura/i);
    assert.match(faq, /OpenAI.*Ollama/i);
    assert.match(faq, /results only|solo resultados/i);
    assert.match(faq, /estimate|estimaci/i);
    assert.match(faq, /provider invoices and quotas|facturas y cuotas del proveedor/i);
    assert.match(faq, /unknown|desconocid/i);
    assert.doesNotMatch(faq, /#179/);
    assert.doesNotMatch(faq, /hard audit|auditoría estricta|never leaves|nunca sale/i);
    assert.doesNotMatch(
      locale.ai.desc,
      /capabilities share .*usage audit|capacidades comparten .*auditoría de uso/i
    );
    assert.match(locale.ai.cards.semanticDesc, /ordinary text search|búsqueda de texto normal/i);
    assert.doesNotMatch(locale.ai.cards.semanticDesc, /every sync|al sincronizar/i);
  }
});

test('roadmap separates tracked issues from undated exploration', () => {
  for (const locale of Object.values(locales)) {
    const roadmap = locale.roadmap;
    const copy = JSON.stringify(roadmap);
    const trackedIssues = [...roadmap.columns.now.items, ...roadmap.columns.next.items]
      .map(item => item.issue)
      .filter(Boolean);
    // Nothing is pinned to an issue right now. A pinned number is a claim
    // that goes stale silently — #178 sat under "Proof needed" for weeks
    // after it was closed — so an entry here must be re-checked by hand.
    assert.deepEqual(trackedIssues, []);
    assert.equal(roadmap.columns.next.items.length, 0);
    assert.match(
      roadmap.shipped.map(item => item.t).join(' '),
      /encrypted recovery.*three operating systems|recuperación cifrada.*tres sistemas operativos/i
    );
    assert.match(roadmap.shipped.map(item => item.t).join(' '), /AI usage accounting|uso de IA/i);
    assert.doesNotMatch(copy, /6 weeks|6 semanas|next quarter|próximo trimestre/i);
    assert.match(
      `${roadmap.columns.later.kicker} ${roadmap.columns.later.desc}`,
      /no commitment|sin compromiso/i
    );
  }
});

test('receipt sharing copy preserves the manual WhatsApp handoff boundary', () => {
  for (const locale of Object.values(locales)) {
    const copy = JSON.stringify({ modules: locale.modules, faq: locale.faq });
    assert.match(copy, /WhatsApp/i);
    assert.match(copy, /local PNG|PNG local/i);
    assert.match(copy, /operator.*send manually|operador.*envíe manualmente/i);
    assert.doesNotMatch(copy, /sent automatically|enviado automáticamente|WhatsApp API/i);
  }
});

test('the user manual does not imply a general public API or custom roles', () => {
  for (const lang of ['es', 'en']) {
    const manual = readFileSync(path.join(here, `../content/manual/${lang}.json`), 'utf8');
    assert.doesNotMatch(manual, /public (REST )?API|API (REST )?pública/i);
    assert.doesNotMatch(
      manual.replace(
        /no general custom-role editor|no hay un editor general de roles personalizados/gi,
        ''
      ),
      /custom.roles?|roles personalizados/i
    );
  }
});

test('every published shortcut is one the product actually binds', () => {
  const registry = readFileSync(path.join(repoRoot, 'apps/web/src/lib/shortcuts.ts'), 'utf8');
  // The registry entries are plain object literals: `id: '…'` followed by
  // `keys: ['…']`. Parsing that pair is enough to compare claims.
  const shipped = new Map();
  const entry = /id:\s*'([^']+)',\s*\n\s*keys:\s*\[([^\]]*)\]/g;
  let match = entry.exec(registry);
  while (match) {
    const combos = match[2]
      .split(',')
      .map(part => part.trim().replace(/^'|'$/g, ''))
      .filter(Boolean);
    shipped.set(match[1], combos);
    match = entry.exec(registry);
  }
  assert.ok(shipped.size >= 10, `expected a populated registry, parsed ${shipped.size}`);

  for (const claim of SITE_SHORTCUTS) {
    const combos = shipped.get(claim.id);
    assert.ok(combos, `site publishes ${claim.id}, which the product does not bind`);
    assert.ok(
      combos.includes(canonicalCombo(claim.keys)),
      `site publishes ${canonicalCombo(claim.keys)} for ${claim.id}; product binds ${combos.join(', ')}`
    );
  }

  // Every published action label must resolve in both locales.
  for (const locale of Object.values(locales)) {
    for (const claim of SITE_SHORTCUTS) {
      assert.ok(
        locale.atajos.actions[claim.actionId],
        `missing atajos.actions.${claim.actionId} label`
      );
    }
  }
});

test('the macOS requirement matches the artifact that actually ships', () => {
  const builder = readFileSync(path.join(repoRoot, 'apps/desktop/electron-builder.yml'), 'utf8');
  const minimum = /minimumSystemVersion:\s*'?([0-9.]+)'?/.exec(builder);
  assert.ok(minimum, 'electron-builder no longer declares a macOS floor');
  const [major] = minimum[1].split('.');

  for (const locale of Object.values(locales)) {
    const copy = JSON.stringify(locale);
    // Never promise a floor below the one the artifact enforces.
    assert.doesNotMatch(copy, /macOS 1[0-4]\+/);
    assert.ok(
      copy.includes(`macOS ${major}`),
      `site should name the shipped macOS floor (${major})`
    );
    // The only mac artifact is Apple Silicon; saying so keeps an Intel
    // owner from downloading something that cannot run.
    assert.match(copy, /Apple Silicon/);
  }
});

test('no page advertises a key combination the product does not bind', () => {
  const surfaces = ['pages-content/Landing.astro', 'components/AISection.astro']
    .map(file => readFileSync(path.join(here, '..', file), 'utf8'))
    .join('\n');
  // The hero used to promise Alt+K for the palette (it is Mod+K), Alt+C for
  // charging (it focuses the quantity field), plus Alt+N and Alt+M, which do
  // not exist at all. Any Alt/⌥ badge on these surfaces must name a real one.
  const advertised = [
    ...surfaces.matchAll(/pv-key[^>]*>(?:Alt|⌥)<\/span>\s*<span class="pv-key"[^>]*>([A-Z0-9?])</g),
  ].map(m => `Alt+${m[1]}`);
  const shipped = new Set(SITE_SHORTCUTS.map(claim => canonicalCombo(claim.keys)));
  for (const combo of advertised) {
    assert.ok(shipped.has(combo), `hero advertises ${combo}, which the product does not bind`);
  }
});

test('every Discussions link points at the canonical repository channel', () => {
  const sources = ['pages-content/Contacto.astro', 'lib/routeMeta.js']
    .map(file => readFileSync(path.join(here, '..', file), 'utf8'))
    .join('\n');
  // GitHub Discussions was enabled on the repository on 2026-08-21, so the
  // channel is live again. The claim to pin now is the URL: every link must
  // derive from REPO_URL/discussions — a typo'd or hardcoded variant would
  // 404 just like the disabled channel used to.
  assert.match(sources, /REPO_URL\}\/discussions/);
  assert.doesNotMatch(
    sources,
    /github\.com\/(?!johnny4young\/puntovivo\/discussions)[^\s"'`]*\/discussions/i
  );
  // The visible copy offers the channel in both locales.
  assert.match(JSON.stringify(locales), /GitHub Discussions/);
});

test('the built-modules claims map to real code in the repository', () => {
  const read = rel => readFileSync(path.join(repoRoot, rel), 'utf8');

  // Flexible tax model: the shared split carries the pricing-mode seam
  // and the schema knows the INC kind.
  const taxSplit = read('packages/shared/src/tax-split.ts');
  assert.match(taxSplit, /priceIncludesTax/);
  const schemaBase = read('packages/server/src/db/schema/base.ts');
  assert.match(schemaBase, /taxKindEnum\s*=\s*\[[^\]]*'inc'/);

  // Price levels: the shared resolver and the customer column exist.
  const priceTier = read('packages/shared/src/price-tier.ts');
  assert.match(priceTier, /resolveTierUnitPrice/);
  assert.match(read('packages/server/src/db/schema/customers.ts'), /price_tier/);

  // Service items: products carry the no-inventory flag.
  assert.match(read('packages/server/src/db/schema/products.ts'), /tracks_stock/);

  // Units + GS1: the catalog carries UN/ECE codes and the wedge
  // listener understands GS1 schemes.
  assert.match(read('packages/server/src/db/schema/catalogs.ts'), /standard_code/);
  assert.match(read('apps/web/src/features/sales/useBarcodeWedgeListener.ts'), /gs1/i);
});

test('pharmacy copy distinguishes prescription controls from blocked controlled medicines', () => {
  for (const [lang, locale] of Object.entries(locales)) {
    const pharmacy = locale.modules.items.find(item => /Pharmacy|Farmacia/.test(item.h));
    assert.ok(pharmacy, `${lang} needs the pharmacy module`);
    const copy = pharmacy.bullets.join(' ');
    assert.match(copy, /prescription|prescripción/i);
    assert.match(
      copy,
      /controlled medicines remain blocked|medicamentos controlados siguen bloqueados/i
    );
    assert.match(copy, /not .*certification|no .*certificación/i);
    assert.doesNotMatch(copy, /per controlled sale|por venta controlada/i);
  }
});

test('Spanish lot receiving copy names inventory reception, not a customer receipt', () => {
  const pharmacy = locales.es.modules.items.find(item => /Farmacia/.test(item.h));
  const receiving = pharmacy.bullets.find(bullet => /identidad de lote/.test(bullet));
  assert.match(receiving, /recepción/i);
  assert.doesNotMatch(receiving, /recibo/i);
});

test('gallery copy explains screenshot language and optional semantic search', () => {
  for (const locale of Object.values(locales)) {
    assert.match(locale.shots.note, /Spanish|español/);
    assert.match(locale.shots.items.catalogo.desc, /optional|opcional/i);
    assert.match(locale.shots.items.catalogo.desc, /configured|configurado/i);
  }
});

test('the security page claims map to real controls', () => {
  const read = rel => readFileSync(path.join(repoRoot, rel), 'utf8');

  // Sandboxed renderer is pinned in the window config.
  assert.match(read('apps/desktop/src/main/window-config.ts'), /sandbox:\s*true/);
  // Desktop DB encryption: the main process always provisions a key.
  const desktopMain = read('apps/desktop/src/main/index.ts');
  assert.match(desktopMain, /createEncryptionSetup|PUNTOVIVO_DB_KEY|encryption/i);
  // Revealing the backup key is an audited action.
  assert.match(read('packages/server/src/db/schema/base.ts'), /backup\.encryption_key_reveal/);
  // The update chain refuses silent installs without a verifiable
  // signature (install-policy module from the update-chain band).
  assert.match(
    read('apps/desktop/src/main/auto-updater/install-policy.ts'),
    /autoInstallOnAppQuit|silent/i
  );
  // Tenant isolation guards exist as shared middleware, not ad-hoc.
  assert.match(read('packages/server/src/trpc/middleware/roles.ts'), /createRoleGuard/);
  assert.match(read('packages/server/src/trpc/middleware/tenantSite.ts'), /ensureTenantSite/);
  // The reporting channels the page names are concrete in the doc.
  const securityDoc = read('docs/SECURITY.md');
  assert.ok(securityDoc.length > 500);
  assert.match(securityDoc, /Report a vulnerability/);
  assert.match(securityDoc, /asesordeprogramacion@gmail\.com/);
});

test('Spanish website and manual copy stay in neutral Latin American usted register', () => {
  const esLocale = JSON.stringify(locales.es);
  const esManual = readFileSync(path.join(here, '../content/manual/es.json'), 'utf8');
  // Letter-aware boundaries: \b is ASCII-only and never matches after a final accent.
  const disallowed =
    /(?<!\p{L})(tú|tu|tus|tienes|puedes|quieres|necesitas|envías|importas|tenés|podés|querés|sos|elegí|seleccioná|agregá|avísame|avísanos|escríbenos|contáctanos|únete)(?!\p{L})/iu;

  assert.doesNotMatch(esLocale, disallowed, 'es.json must use neutral LATAM usted register');
  assert.doesNotMatch(esManual, disallowed, 'manual/es.json must use neutral LATAM usted register');
});

test('notebook cutover and audited-movement invariant match the persisted movement tables without overclaiming documents', () => {
  const read = rel => readFileSync(path.join(repoRoot, rel), 'utf8');
  const extractTableBlock = (source, tableName) => {
    const start = source.indexOf(`'${tableName}'`);
    assert.notEqual(start, -1, `missing sqliteTable('${tableName}')`);
    const end = source.indexOf('\n);', start);
    assert.notEqual(end, -1, `unclosed sqliteTable('${tableName}')`);
    return source.slice(start, end);
  };

  for (const [rel, tableName, actorRequired] of [
    ['packages/server/src/db/schema/inventory/core.ts', 'inventory_movements', true],
    ['packages/server/src/db/schema/sales.ts', 'cash_movements', true],
    ['packages/server/src/db/schema/types.ts', 'customer_ledger_entries', false],
  ]) {
    const source = read(rel);
    assert.match(source, new RegExp(`sqliteTable\\(\\s*'${tableName}'`));
    const block = extractTableBlock(source, tableName);
    assert.match(block, /text\('created_by'\)/, `${tableName} must persist created_by`);
    assert.match(
      block,
      /text\('created_at'\)\s*\.notNull\(\)/,
      `${tableName}.created_at must be NOT NULL`
    );
    if (actorRequired) {
      assert.match(
        block,
        /text\('created_by'\)\s*\.notNull\(\)/,
        `${tableName}.created_by must be NOT NULL`
      );
    }
  }

  // The ledger column is nullable, so the actor guarantee lives in the application writers.
  const serverSrc = path.join(repoRoot, 'packages/server/src');
  const ledgerWriters = [];
  const walk = dir => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        if (entry.name !== 'node_modules' && entry.name !== '__tests__') walk(full);
      } else if (/\.ts$/.test(entry.name) && !/\.test\.ts$/.test(entry.name)) {
        const source = readFileSync(full, 'utf8');
        let at = source.indexOf('insert(customerLedgerEntries)');
        while (at !== -1) {
          const end = source.indexOf('.run()', at);
          assert.notEqual(end, -1, `${full}: ledger insert without .run()`);
          ledgerWriters.push([path.relative(repoRoot, full), source.slice(at, end)]);
          at = source.indexOf('insert(customerLedgerEntries)', end);
        }
      }
    }
  };
  walk(serverSrc);
  assert.ok(
    ledgerWriters.length >= 7,
    'expected every customer_ledger_entries writer to be scanned'
  );
  for (const [file, insertBlock] of ledgerWriters) {
    assert.match(
      insertBlock,
      /createdBy:\s*(?!null\b|undefined\b)\S/,
      `${file} must set createdBy`
    );
    assert.doesNotMatch(
      insertBlock,
      /createdBy:[^,\n]*\?\?/,
      `${file} must not default a missing actor`
    );
  }
  const creditLedgerHelper = read(
    'packages/server/src/application/sales/recordCreditSaleLedger.ts'
  );
  assert.match(
    creditLedgerHelper,
    /\n\s*createdBy: string;/,
    'credit ledger helper must require createdBy'
  );

  assert.match(
    read('packages/server/src/application/launch-migration/products.ts'),
    /recordInventoryEntryForImport/
  );
  const customerBalancesHandler = read(
    'packages/server/src/application/launch-migration/customer-balances.ts'
  );
  assert.match(customerBalancesHandler, /importOpeningCustomerBalance/);
  assert.match(customerBalancesHandler, /identity_required/);
  assert.match(
    read('packages/server/src/application/cash-sessions/openCashSession.ts'),
    /openingCountDenominations/
  );

  const importSourcePanel = read('apps/web/src/features/data-import/ImportSourcePanel.tsx');
  const supportsClipboardPaste = /<textarea\b/.test(importSourcePanel);

  const expectedInvariantByLang = {
    es: /movimiento registrado y auditado/i,
    en: /recorded, audited movement/i,
  };
  const expectedCustomerMatchByLang = {
    es: /documento.*correo/i,
    en: /tax ID.*email/i,
  };

  for (const [lang, locale] of Object.entries(locales)) {
    assert.equal(locale.migracion.notebookCards.length, 3, `${lang} needs 3 cutover cards`);
    const receivableCard = locale.migracion.notebookCards.find(card => card.icon === 'users');
    assert.ok(receivableCard, `${lang} needs a receivable cutover card (icon users)`);
    assert.match(
      receivableCard.body,
      expectedCustomerMatchByLang[lang],
      `${lang} receivable cutover card must state customer matching by tax ID/document or email`
    );
    assert.match(
      receivableCard.example,
      /NIT\s+\d+/,
      `${lang} receivable cutover example must include a tax ID so it passes CustomerBalanceImportWorkflow`
    );

    const invariant = `${locale.migracion.invariantTitle} ${locale.migracion.invariantBody}`;
    const expectedRegex = expectedInvariantByLang[lang];
    assert.ok(expectedRegex, `unexpected locale ${lang}`);
    assert.match(invariant, expectedRegex, `${lang} must state the audited-movement invariant`);

    const securityCopy = JSON.stringify(locale.seguridad.pillars);
    assert.match(
      securityCopy,
      expectedRegex,
      `${lang} security pillars must include the audited-movement invariant`
    );
    assert.ok(
      securityCopy.includes(locale.migracion.invariantTitle),
      `${lang} security pillar must repeat migracion.invariantTitle verbatim`
    );

    const allAddedCopy = JSON.stringify({
      sources: locale.migracion.sources,
      desc: locale.migracion.notebookDesc,
      cards: locale.migracion.notebookCards,
      invariantTitle: locale.migracion.invariantTitle,
      invariantBody: locale.migracion.invariantBody,
      securityPillars: locale.seguridad.pillars,
    });
    if (!supportsClipboardPaste) {
      assert.doesNotMatch(
        allAddedCopy,
        /paste cells|pasted cells|pegue las celdas|celdas pegadas/i,
        `${lang} must not advertise spreadsheet cell paste when ImportSourcePanel lacks a paste textarea`
      );
    }
    assert.doesNotMatch(
      allAddedCopy,
      /without a document|sin un documento/i,
      `${lang} must not claim manual adjustments require a commercial document`
    );
  }
});
