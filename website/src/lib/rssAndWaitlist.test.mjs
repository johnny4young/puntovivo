import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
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
  assert.ok(xml.includes('&lt;Invoice&gt; &amp; &quot;totals&quot; &apos;safe&apos;'));
  assert.doesNotMatch(xml, /<Invoice>/);
  assert.doesNotMatch(xml, /1e73ce4/);
});

test('RSS parser fails closed on empty or unparseable changelogs and rejects invalid dates', () => {
  for (const empty of ['', '   \n\n', '# Changelog\n\nNo releases yet.\n', '## [2026-04-22]\n* note\n']) {
    assert.throws(() => parseChangelog(empty), /0 release entries/);
    assert.throws(() => buildRssXml(empty), /0 release entries/);
  }
  assert.throws(() => toRfc822Date('2026-02-31'), /non-existent calendar date/);
  assert.throws(() => toRfc822Date('not-a-date'), /invalid ISO date/);
  assert.equal(escapeXml(`a&b<c>d"e'f`), 'a&amp;b&lt;c&gt;d&quot;e&apos;f');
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
