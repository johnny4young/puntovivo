/**
 * Pure helpers to classify Ollama model references and hosts without network I/O.
 *
 * Ollama serves cloud-hosted models (`:cloud`, `:<tag>-cloud`) through the same
 * local API as on-device models. Puntovivo treats the `ollama` provider as local
 * and zero-external-cost, so both server and web share these rules.
 *
 * @module ollama-model
 */

const DEFAULT_REGISTRY_PREFIXES = ['registry.ollama.ai/', 'ollama.com/', 'library/'] as const;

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

function stripDigest(component: string): string {
  const atIdx = component.indexOf('@');
  return atIdx === -1 ? component : component.slice(0, atIdx);
}

/**
 * Returns true when an Ollama model reference explicitly targets a cloud tag
 * (`:cloud` or `:<variant>-cloud`), accounting for registry host:port prefixes,
 * `@<digest>` suffixes, and trailing `:local` source markers.
 */
export function isOllamaCloudModelName(modelId: string): boolean {
  const normalized = modelId.trim().toLowerCase();
  if (normalized.length === 0) return false;

  let { component } = splitLastSegment(normalized);
  component = stripDigest(component);

  if (component.endsWith(':local')) {
    const withoutLocal = component.slice(0, -':local'.length);
    if (withoutLocal.includes(':')) {
      component = withoutLocal;
    }
  }

  const colonIdx = component.lastIndexOf(':');
  if (colonIdx === -1) return false;

  const tag = component.slice(colonIdx + 1);
  return tag === 'cloud' || tag.endsWith('-cloud');
}

/**
 * Canonicalizes an Ollama model reference so aliases from `/api/tags` compare
 * consistently against user-supplied model ids.
 */
export function canonicalOllamaModelName(modelId: string): string {
  const normalized = modelId.trim().toLowerCase();
  if (normalized.length === 0) return '';

  const { prefix, component: rawComponent } = splitLastSegment(normalized);
  let component = stripDigest(rawComponent);
  if (component.endsWith(':local') && component.length > ':local'.length) {
    component = component.slice(0, -':local'.length);
  }

  let full = `${prefix}${component}`;
  for (const registryPrefix of DEFAULT_REGISTRY_PREFIXES) {
    if (full.startsWith(registryPrefix)) {
      full = full.slice(registryPrefix.length);
    }
  }

  const { component: finalComponent } = splitLastSegment(full);
  if (finalComponent.length > 0 && !finalComponent.includes(':')) {
    return `${full}:latest`;
  }
  return full;
}

type UrlConstructor = new (input: string) => { readonly hostname: string };

/**
 * Returns true when a base URL points at `ollama.com` or any of its subdomains,
 * including trailing-dot FQDNs (e.g. `https://ollama.com.`).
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
  const host = parsed.hostname.toLowerCase().replace(/\.+$/, '');
  return host === 'ollama.com' || host.endsWith('.ollama.com');
}
