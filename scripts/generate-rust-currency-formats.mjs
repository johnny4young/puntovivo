#!/usr/bin/env node
/**
 * Writes the currency formats the Rust port prints, read from this Node's Intl so both
 * servers print the same money. Usage: node scripts/generate-rust-currency-formats.mjs
 */
import { writeFileSync } from 'node:fs';

const OUTPUT = new URL('../rust/crates/pv-db/src/currency_formats.json', import.meta.url);
// The currencies in packages/server/src/db/catalog-seed.ts.
const CURRENCIES = 'COP USD MXN ARS CLP PEN VES UYU PYG BOB CRC PAB GTQ HNL NIO DOP CUP BRL'.split(
  ' '
);
const SAMPLES = [0, 1.25, 1234.5, 12345.5, 123456.5, 1234567.5, 123456789.25];

const letters = [...'abcdefghijklmnopqrstuvwxyz'];
const pairs = letters.flatMap(a => letters.map(b => a + b));
const languages = [...pairs, ...pairs.flatMap(pair => letters.map(c => pair + c))];
const scripts = 'Adlm Arab Beng Cyrl Deva Guru Hans Hant Latn Mtei Olck Telu Tfng Vaii'.split(' ');
const regions = [
  ...pairs.map(pair => pair.toUpperCase()),
  ...Array.from({ length: 1000 }, (_, code) => String(code).padStart(3, '0')),
];

const formatter = (locale, currency) =>
  new Intl.NumberFormat(locale, {
    style: 'currency',
    currency,
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  });

/** Splits Intl's own parts so the affixes keep every space and direction mark. */
function describe(locale, currency) {
  const format = formatter(locale, currency);
  const numeric = new Set(['integer', 'group', 'decimal', 'fraction']);
  const read = value => {
    const parts = format.formatToParts(value);
    const from = parts.findIndex(part => numeric.has(part.type));
    const to = parts.findLastIndex(part => numeric.has(part.type));
    const text = list => list.map(part => part.value).join('');
    return { parts, before: text(parts.slice(0, from)), after: text(parts.slice(to + 1)) };
  };
  const positive = read(123456789.25);
  const negative = read(-123456789.25);
  const groups = positive.parts.filter(part => part.type === 'integer').map(p => [...p.value]);
  const style = {
    zero: format.formatToParts(0).find(part => part.type === 'integer').value,
    group: positive.parts.find(part => part.type === 'group')?.value ?? '',
    decimal: positive.parts.find(part => part.type === 'decimal').value,
    minGroup:
      1 +
      [1234.5, 12345.5].filter(value => !read(value).parts.some(part => part.type === 'group'))
        .length,
    sizes: [groups.at(-1).length, groups.at(-2).length],
  };
  const cell = `${positive.before}#${positive.after}`;
  const minus = `${negative.before}#${negative.after}`;
  for (const value of SAMPLES.flatMap(sample => [sample, -sample || 0])) {
    if (print(style, value < 0 ? minus : cell, value) !== format.format(value)) {
      throw new Error(`${locale} ${currency}: cannot describe ${format.format(value)}`);
    }
  }
  return { style, cell: minus === `-${cell}` ? cell : `${cell}|${minus}` };
}

function print({ zero, group, decimal, minGroup, sizes: [last, rest] }, pattern, value) {
  const [int, fraction] = Math.abs(value).toFixed(2).split('.');
  let digits = int;
  if (group && int.length >= last + minGroup) {
    const head = int.slice(0, -last).replace(new RegExp(`\\B(?=(\\d{${rest}})+$)`, 'g'), '_');
    digits = `${head}_${int.slice(-last)}`;
  }
  const local = text =>
    text.replace(/\d/g, d => String.fromCodePoint(zero.codePointAt(0) + Number(d)));
  return pattern.replace(
    '#',
    () => local(digits).replaceAll('_', group) + decimal + local(fraction)
  );
}

const styles = new Map();
const own = new Set();
const resolved = new Map();
for (const language of languages) {
  if (Intl.NumberFormat.supportedLocalesOf(language).length === 0) continue;
  for (const subtag of [null, ...scripts, ...regions]) {
    const tag = subtag ? `${language}-${subtag}` : language;
    const locale = new Intl.NumberFormat(tag).resolvedOptions().locale;
    resolved.set(tag, locale);
    if (own.has(locale)) continue;
    own.add(locale);
    const cells = CURRENCIES.map(currency => describe(locale, currency));
    const [{ style }] = cells;
    if (cells.some(other => JSON.stringify(other.style) !== JSON.stringify(style))) {
      throw new Error(`${locale}: separators depend on the currency`);
    }
    const entry = { ...style, cells: cells.map(({ cell }) => cell) };
    const key = JSON.stringify(entry);
    if (!styles.has(key)) styles.set(key, { locales: [], ...entry });
    styles.get(key).locales.push(locale);
  }
}

// CLDR renames some languages and regions (iw is he, 840 is US). A few depend on the pair.
const languageAliases = {};
const regionAliases = {};
const tagAliases = {};
for (const language of languages) {
  const locale = resolved.get(language);
  if (locale && locale !== language) languageAliases[language] = locale;
}
for (const region of regions) {
  const current = new Intl.Locale(`en-${region}`).region;
  if (current !== region) regionAliases[region] = current;
}
const lookUp = tag => {
  if (own.has(tag)) return tag;
  const [language, subtag] = tag.split('-');
  const renamed = languageAliases[language] ?? language;
  if (!subtag) return renamed;
  const base = renamed.replace(/-[A-Z]{2}$/, '');
  const full = `${base}-${regionAliases[subtag] ?? subtag}`;
  return own.has(full) ? full : base;
};
for (const [tag, locale] of resolved) {
  if (lookUp(tag) !== locale) tagAliases[tag] = locale;
}
if (!own.has('es-CO') || !own.has('en-US')) throw new Error('Intl has no usable locale data');

const rows = [...styles.values()].map(({ locales, cells, ...style }) =>
  JSON.stringify({ locales: locales.join(' '), ...style, cells })
);
const json = `{
"icu": ${JSON.stringify(process.versions.icu)},
"currencies": ${JSON.stringify(CURRENCIES)},
"languageAliases": ${JSON.stringify(languageAliases)},
"regionAliases": ${JSON.stringify(regionAliases)},
"tagAliases": ${JSON.stringify(tagAliases)},
"styles": [
${rows.join(',\n')}
]
}
`;
// Spaces and direction marks stay visible in review.
const escaped = json.replace(/[\p{Z}\p{Cf}]/gu, char =>
  char === ' ' ? char : `\\u${char.charCodeAt(0).toString(16).padStart(4, '0')}`
);
writeFileSync(OUTPUT, escaped);
console.log(`${own.size} locales, ${styles.size} styles`);
