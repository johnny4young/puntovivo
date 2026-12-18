import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  RSS_FEED_URL,
  buildRssXml,
  escapeXml,
  parseChangelog,
  readChangelog,
  toRfc822Date,
} from './rss.js';
import {
  WAITLIST_PRODUCT,
  WAITLIST_SOURCE,
  buildWaitlistPayload,
  getTurnstileSiteKey,
} from './waitlist.js';

const website = fileURLToPath(new URL('../../', import.meta.url));
const RFC822_UTC_RE = /^[A-Z][a-z]{2}, \d{2} [A-Z][a-z]{2} \d{4} 00:00:00 GMT$/;

test('RSS parser handles both linked and plain release-please headings and escapes XML', () => {
  const sample = [
    '# Changelog',
    '',
    '## [1.22.1](https://github.com/johnny4young/puntovivo/compare/v1.22.0...v1.22.1) (2026-12-16)',
    '',
    '### Correcciones',
    '',
    '* **fiscal:** emit <Invoice> & "totals" \'safe\' ([1e73ce4](https://github.com/johnny4young/puntovivo/commit/1e73ce4))',
    '',
    '## 1.22.0 (2026-12-15)',
    '',
    '* **pos:** faster checkout',
  ].join('\n');

  const items = parseChangelog(sample);
  assert.equal(items.length, 2);
  assert.equal(items[0].version, '1.22.1');
  assert.equal(items[0].pubDate, 'Wed, 16 Dec 2026 00:00:00 GMT');
  assert.equal(items[1].version, '1.22.0');
  assert.equal(items[1].pubDate, 'Tue, 15 Dec 2026 00:00:00 GMT');

  const xml = buildRssXml(sample);
  assert.ok(xml.startsWith('<?xml version="1.0" encoding="UTF-8"?>'));
  assert.match(xml, /<rss version="2\.0" xmlns:atom="http:\/\/www\.w3\.org\/2005\/Atom">/);
  assert.ok(
    xml.includes(`<atom:link rel="self" href="${RSS_FEED_URL}" type="application/rss+xml" />`),
    'RSS feed must declare its atom:link self URL'
  );
  // Descriptions are HTML that readers decode once, so text is escaped twice.
  assert.ok(xml.includes('&lt;h3&gt;Correcciones&lt;/h3&gt;&lt;ul&gt;&lt;li&gt;fiscal:'));
  assert.ok(xml.includes('&amp;lt;Invoice&amp;gt; &amp;amp; &amp;quot;totals&amp;quot;'));
  assert.doesNotMatch(xml, /<Invoice>|[^;]&lt;Invoice&gt;/);
  assert.doesNotMatch(xml, /1e73ce4/);
});

test('RSS parser fails closed on empty or unparseable changelogs and rejects invalid dates', () => {
  for (const empty of [
    '',
    '   \n\n',
    '# Changelog\n\nNo releases yet.\n',
    '## [2026-04-22]\n* note\n',
  ]) {
    assert.throws(() => parseChangelog(empty), /0 release entries/);
    assert.throws(() => buildRssXml(empty), /0 release entries/);
  }
  assert.throws(() => toRfc822Date('2026-02-31'), /non-existent calendar date/);
  assert.throws(() => toRfc822Date('not-a-date'), /invalid ISO date/);
  assert.equal(escapeXml(`a&b<c>d"e'f`), 'a&amp;b&lt;c&gt;d&quot;e&apos;f');
  assert.equal(escapeXml('a\u0000b\u001Fc\u000Bd\te\nf\uFFFE'), 'abcd\te\nf');
});

test('RSS parser rejects a version heading it cannot parse instead of dropping it', () => {
  const renamed =
    '## [puntovivo-v2.0.0](https://x.test) (2026-12-20)\n* a\n\n## 1.22.0 (2026-12-15)\n* b\n';
  assert.throws(() => parseChangelog(renamed), /unrecognized release heading/);
  const undated = '## 1.22.0 (2026-12-15)\n* b\n\n## [2026-04-22]\n* legacy note\n';
  assert.equal(parseChangelog(undated).length, 1);
});

test('readChangelog prefers the working directory over its parent', () => {
  const parent = mkdtempSync(path.join(os.tmpdir(), 'puntovivo-rss-'));
  try {
    const repo = path.join(parent, 'repo');
    mkdirSync(path.join(repo, 'website'), { recursive: true });
    writeFileSync(path.join(parent, 'CHANGELOG.md'), 'outside');
    writeFileSync(path.join(repo, 'CHANGELOG.md'), 'inside');
    assert.equal(readChangelog(repo), 'inside');
    assert.equal(readChangelog(path.join(repo, 'website')), 'inside');
  } finally {
    rmSync(parent, { recursive: true, force: true });
  }
});

test('RSS generator parses the repository CHANGELOG.md into valid RSS 2.0 XML', () => {
  const markdown = readChangelog(website);
  const items = parseChangelog(markdown);
  assert.ok(items.length > 0);
  for (const item of items) {
    assert.match(item.pubDate, RFC822_UTC_RE);
  }
  const xml = buildRssXml(markdown);
  assert.ok(xml.includes(`<title>Puntovivo v${items[0].version}</title>`));
  // The feed is Spanish, so its channel title is the es page's alternate-link title.
  const es = JSON.parse(readFileSync(path.join(website, 'src/i18n/es.json'), 'utf8'));
  assert.ok(xml.includes(`<title>${es.footer.rssTitle}</title>`));
  assert.ok(xml.includes(`<pubDate>${items[0].pubDate}</pubDate>`));
});

test('waitlist helpers normalize site key and payload contract', () => {
  assert.equal(getTurnstileSiteKey({}), '');
  assert.equal(getTurnstileSiteKey({ PUBLIC_TURNSTILE_SITE_KEY: '  ' }), '');
  assert.equal(getTurnstileSiteKey({ PUBLIC_TURNSTILE_SITE_KEY: ' 0x4key ' }), '0x4key');

  assert.deepEqual(
    buildWaitlistPayload({
      email: '  duena@tienda.co  ',
      lang: 'es',
      crossPromo: true,
      turnstileToken: ' tok-123 ',
    }),
    {
      email: 'duena@tienda.co',
      product: WAITLIST_PRODUCT,
      lang: 'es',
      crossPromo: true,
      source: WAITLIST_SOURCE,
      turnstileToken: 'tok-123',
    }
  );
  assert.equal(
    buildWaitlistPayload({ email: 'a@b.co', lang: 'en', crossPromo: false, turnstileToken: 't' })
      .lang,
    'en'
  );
  assert.equal(
    buildWaitlistPayload({ email: 'a@b.co', lang: 'fr', crossPromo: 0, turnstileToken: '' }).lang,
    'es'
  );
});

test('WaitlistForm source uses zero left accent bars', () => {
  const source = readFileSync(path.join(website, 'src/components/WaitlistForm.astro'), 'utf8');
  assert.doesNotMatch(source, /border-left\b|border-inline-start\b/i);
  assert.doesNotMatch(source, /box-shadow\s*:\s*inset/i);
});

test('WaitlistForm placeholder stays readable and the inactive notice is one message', () => {
  const source = readFileSync(path.join(website, 'src/components/WaitlistForm.astro'), 'utf8');
  assert.match(source, /\.pv-waitlist-input::placeholder\s*\{\s*color:\s*var\(--fg3\)/);
  for (const lang of ['es', 'en']) {
    const locale = JSON.parse(readFileSync(path.join(website, `src/i18n/${lang}.json`), 'utf8'));
    assert.equal(
      locale.waitlist.unconfigured.split('{{rss}}').length,
      2,
      `${lang} needs one {{rss}}`
    );
    assert.equal(locale.waitlist.unconfiguredPrefix, undefined);
  }
});
