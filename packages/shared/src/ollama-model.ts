/** Pure helpers to classify Ollama model references and hosts without network I/O. */

function splitLastSegment(normalized: string): { prefix: string; component: string } {
  const slashIdx = normalized.lastIndexOf('/');
  if (slashIdx === -1) {
    return { prefix: '', component: normalized };
  }
  return {
    prefix: normalized.slice(0, slashIdx + 1),
    component: normalized.slice(slashIdx + 1),
  };
}

function isCloudTag(tag: string): boolean {
  return tag === 'cloud' || tag.endsWith('-cloud');
}

function isOllamaDomain(hostname: string): boolean {
  const host = hostname.toLowerCase().replace(/\.+$/, '');
  return ['ollama.com', 'ollama.ai'].some(domain => host === domain || host.endsWith(`.${domain}`));
}

function isCloudRegistryHost(firstSegment: string): boolean {
  const colonIdx = firstSegment.lastIndexOf(':');
  const host = colonIdx === -1 ? firstSegment : firstSegment.slice(0, colonIdx);
  // `registry.ollama.ai/` is the default prefix of locally pulled models.
  return isOllamaDomain(host) && host.replace(/\.+$/, '') !== 'registry.ollama.ai';
}

/**
 * Returns true when an Ollama model reference targets a cloud registry or cloud tag
 * (`:cloud`, `:<variant>-cloud`), checking raw and `@`-delimited tag segments.
 */
export function isOllamaCloudModelName(modelId: string): boolean {
  const normalized = modelId.trim().toLowerCase().replace(/\/+$/, '');
  if (normalized.length === 0) return false;

  const firstSlash = normalized.indexOf('/');
  if (firstSlash !== -1 && isCloudRegistryHost(normalized.slice(0, firstSlash))) {
    return true;
  }

  const { component } = splitLastSegment(normalized);
  if (component.length === 0) return false;

  const firstAt = component.indexOf('@');
  if (firstAt !== -1 && isCloudTag(component.slice(firstAt + 1))) {
    return true;
  }

  const parts = component.split(':');
  for (let i = 1; i < parts.length; i += 1) {
    const part = parts[i]!;
    if (isCloudTag(part)) return true;
    const atIdx = part.indexOf('@');
    if (atIdx !== -1) {
      if (isCloudTag(part.slice(0, atIdx)) || isCloudTag(part.slice(atIdx + 1))) {
        return true;
      }
    }
  }

  return false;
}

/**
 * Canonicalizes lossless Ollama default local prefixes (`registry.ollama.ai/`,
 * `library/`) and implicit `:latest` without stripping `@` or `:local` suffixes.
 */
export function canonicalOllamaModelName(modelId: string): string {
  let full = modelId.trim().toLowerCase();
  if (full.length === 0) return '';

  if (full.startsWith('registry.ollama.ai/')) {
    full = full.slice('registry.ollama.ai/'.length);
  }
  if (full.startsWith('library/') && !full.slice('library/'.length).includes('/')) {
    full = full.slice('library/'.length);
  }

  const { component } = splitLastSegment(full);
  if (component.length > 0 && !component.includes(':') && !component.includes('@')) {
    return `${full}:latest`;
  }
  return full;
}

type UrlConstructor = new (input: string) => { readonly hostname: string };

/**
 * Returns true when a base URL points at `ollama.com`, `ollama.ai`, or any
 * subdomain, including trailing-dot FQDNs (e.g. `https://ollama.com.`).
 */
export function isOllamaCloudHost(baseUrl: string): boolean {
  const UrlCtor = (globalThis as { URL?: UrlConstructor }).URL;
  if (!UrlCtor) return false;
  let parsed: { readonly hostname: string };
  try {
    parsed = new UrlCtor(baseUrl);
  } catch {
    return false;
  }
  return isOllamaDomain(parsed.hostname);
}
