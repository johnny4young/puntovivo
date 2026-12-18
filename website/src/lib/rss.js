// Build-time RSS 2.0 generator from the repository's root CHANGELOG.md.
// Kept pure (with an explicit filesystem reader) so node --test can cover
// valid release-please entries, XML escaping, RFC 822 dates, and fail-closed
// rejection of empty or malformed changelogs.

import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { SITE_ORIGIN } from './routeMeta.js';
import { REPO_URL } from './release.js';

export const RSS_FEED_URL = `${SITE_ORIGIN}/rss.xml`;
export const RSS_CHANNEL_TITLE = 'Puntovivo Releases';
export const RSS_CHANNEL_LINK = `${SITE_ORIGIN}/releases/`;
export const RSS_CHANNEL_DESCRIPTION =
  'Notas de versión y cambios recientes de Puntovivo, POS local-first y open source para el comercio en Colombia y LatAm.';

const DEFAULT_MAX_ITEMS = 30;

// Matches release-please headings:
//   ## [1.22.1](https://github.com/...) (2026-12-16)
//   ## 1.22.1 (2026-12-16)
// and keep-a-changelog headings:
//   ## [0.13.0] - 2026-04-11
const RELEASE_HEADING_RE =
  /^##\s+(?:\[v?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)\](?:\(([^)]+)\))?|v?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?))\s*(?:\((\d{4}-\d{2}-\d{2})\)|-\s*(\d{4}-\d{2}-\d{2}))\s*$/;

/** Escape XML special characters for safe element text and attribute values. */
export function escapeXml(value) {
  return String(value ?? '')
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&apos;');
}

/** Convert an ISO calendar date (YYYY-MM-DD) to an RFC 822 UTC date string. */
export function toRfc822Date(isoDate) {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(String(isoDate ?? '').trim());
  if (!match) {
    throw new Error(`rss: invalid ISO date "${isoDate}"`);
  }
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const date = new Date(Date.UTC(year, month - 1, day, 0, 0, 0));
  if (
    Number.isNaN(date.getTime()) ||
    date.getUTCFullYear() !== year ||
    date.getUTCMonth() !== month - 1 ||
    date.getUTCDate() !== day
  ) {
    throw new Error(`rss: non-existent calendar date "${isoDate}"`);
  }
  return date.toUTCString();
}

/** Strip noisy markdown link syntax from release bullets for plain-text RSS descriptions. */
export function cleanChangelogBody(rawBody) {
  return String(rawBody ?? '')
    .replace(/\r\n/g, '\n')
    .replace(/\s*\(\[[0-9a-f]{7,40}\]\(https?:\/\/[^)]+\)\)/gi, '')
    .replace(/\[([^\]]+)\]\((https?:\/\/[^)]+)\)/g, '$1')
    .replace(/\*\*([^*]+)\*\*/g, '$1')
    .replace(/^###\s+(.+)$/gm, '$1:')
    .replace(/^\*\s+/gm, '• ')
    .replace(/\n{3,}/g, '\n\n')
    .trim();
}

/**
 * Parse release entries from CHANGELOG.md markdown.
 * Fails closed by throwing when zero valid releases are found.
 */
export function parseChangelog(markdown, { maxItems = DEFAULT_MAX_ITEMS } = {}) {
  const text = String(markdown ?? '').replace(/\r\n/g, '\n');
  const lines = text.split('\n');
  const entries = [];
  let current = null;

  const flush = () => {
    if (!current) return;
    const summary = cleanChangelogBody(current.lines.join('\n'));
    entries.push({
      version: current.version,
      date: current.date,
      pubDate: toRfc822Date(current.date),
      link: `${REPO_URL}/releases/tag/v${current.version}`,
      compareUrl: current.compareUrl || null,
      description: summary || `Puntovivo v${current.version}`,
    });
    current = null;
  };

  for (const line of lines) {
    if (line.startsWith('## ')) {
      flush();
      const match = RELEASE_HEADING_RE.exec(line.trim());
      if (match) {
        const version = match[1] || match[3];
        const compareUrl = match[2] || null;
        const date = match[4] || match[5];
        current = { version, compareUrl, date, lines: [] };
      }
      continue;
    }
    if (current) {
      current.lines.push(line);
    }
  }
  flush();

  if (entries.length === 0) {
    throw new Error('rss: parsed 0 release entries from CHANGELOG.md');
  }

  return Number.isInteger(maxItems) && maxItems > 0 ? entries.slice(0, maxItems) : entries;
}

/** Build a complete RSS 2.0 XML document from CHANGELOG.md markdown. */
export function buildRssXml(markdown, options = {}) {
  const items = parseChangelog(markdown, options);
  const lastBuildDate = items[0].pubDate;

  const itemXml = items
    .map(item =>
      [
        '    <item>',
        `      <title>${escapeXml(`Puntovivo v${item.version}`)}</title>`,
        `      <link>${escapeXml(item.link)}</link>`,
        `      <guid isPermaLink="true">${escapeXml(item.link)}</guid>`,
        `      <pubDate>${escapeXml(item.pubDate)}</pubDate>`,
        `      <description>${escapeXml(item.description)}</description>`,
        '    </item>',
      ].join('\n')
    )
    .join('\n');

  return [
    '<?xml version="1.0" encoding="UTF-8"?>',
    '<rss version="2.0" xmlns:atom="http://www.w3.org/2005/Atom">',
    '  <channel>',
    `    <title>${escapeXml(RSS_CHANNEL_TITLE)}</title>`,
    `    <link>${escapeXml(RSS_CHANNEL_LINK)}</link>`,
    `    <description>${escapeXml(RSS_CHANNEL_DESCRIPTION)}</description>`,
    '    <language>es</language>',
    `    <atom:link rel="self" href="${escapeXml(RSS_FEED_URL)}" type="application/rss+xml" />`,
    `    <lastBuildDate>${escapeXml(lastBuildDate)}</lastBuildDate>`,
    itemXml,
    '  </channel>',
    '</rss>',
    '',
  ].join('\n');
}

/** Read the repository root CHANGELOG.md from either website/ or repo root cwd. */
export function readChangelog(cwd = process.cwd()) {
  const candidates = [
    path.resolve(cwd, '../CHANGELOG.md'),
    path.resolve(cwd, 'CHANGELOG.md'),
  ];
  const found = candidates.find(candidate => existsSync(candidate));
  if (!found) {
    throw new Error(`rss: CHANGELOG.md not found (checked ${candidates.join(', ')})`);
  }
  return readFileSync(found, 'utf8');
}
