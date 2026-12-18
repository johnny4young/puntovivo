import { buildRssXml, readChangelog } from '../lib/rss.js';

export const prerender = true;

export function GET() {
  const xml = buildRssXml(readChangelog());
  return new Response(xml, {
    headers: { 'Content-Type': 'application/rss+xml; charset=utf-8' },
  });
}
