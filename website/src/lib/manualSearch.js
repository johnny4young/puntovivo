/** Accent-insensitive AND search; no network, index download or locale fallback. */
export function normalizeSearch(value) {
  return value.normalize('NFD').replace(/\p{M}/gu, '').toLowerCase().trim();
}

export function matchesSearch(text, query) {
  const haystack = normalizeSearch(text);
  return normalizeSearch(query)
    .split(/\s+/)
    .every(term => haystack.includes(term));
}

const STOPWORDS = new Set([
  'el',
  'la',
  'los',
  'las',
  'un',
  'una',
  'de',
  'del',
  'en',
  'al',
  'y',
  'o',
  'mi',
  'su',
  'se',
  'me',
  'que',
  'como',
  'para',
  'por',
  'con',
  'the',
  'a',
  'an',
  'of',
  'to',
  'my',
  'i',
  'in',
  'for',
  'how',
  'do',
  'on',
]);

/**
 * Forgiving docs query matcher: ignores filler stopwords when content words
 * exist and allows simple 1st/3rd-person Spanish verb inflection (`olvide` -> `olvido`).
 */
export function matchesDocsQuery(text, query) {
  const normalizedQuery = normalizeSearch(query);
  if (!normalizedQuery) return true;
  const haystack = normalizeSearch(text);
  const rawTerms = normalizedQuery.split(/\s+/).filter(Boolean);
  const contentTerms = rawTerms.filter(t => !STOPWORDS.has(t));
  const terms = contentTerms.length > 0 ? contentTerms : rawTerms;

  return terms.every(term => {
    if (haystack.includes(term)) return true;
    // Allow a different final vowel on 5+ letter words (olvide <-> olvido/olvida), but only
    // as a whole word, so the bare stem never matches inside unrelated words.
    if (term.length >= 5 && /[aeio]$/.test(term)) {
      return inflectionPattern(term.slice(0, -1)).test(haystack);
    }
    return false;
  });
}

function inflectionPattern(stem) {
  const escaped = stem.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  return new RegExp(`(?<![\\p{L}\\p{N}])${escaped}[aeiou]s?(?![\\p{L}\\p{N}])`, 'u');
}
