/**
 * Secure packaged-renderer protocol.
 *
 * ES modules cannot be loaded from file:// in Chromium because every file URL
 * has an opaque origin. The packaged UI therefore runs from a standard,
 * privileged Puntovivo origin while the handler resolves assets exclusively
 * inside resources/dist.
 */

import { basename, isAbsolute, relative, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import type { CustomScheme } from 'electron';

export const PACKAGED_RENDERER_SCHEME = 'puntovivo-app';
export const PACKAGED_RENDERER_HOST = 'app';
export const PACKAGED_RENDERER_ORIGIN = `${PACKAGED_RENDERER_SCHEME}://${PACKAGED_RENDERER_HOST}`;
export const PACKAGED_RENDERER_ENTRY_URL = `${PACKAGED_RENDERER_ORIGIN}/index.html`;
/** Root links from the web app load the same document as the entry URL. */
const PACKAGED_ENTRY_DOCUMENT_PATHS: ReadonlySet<string> = new Set(['/', '/index.html']);
const CUSTOMER_DISPLAY_ACCESS_ID =
  /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i;

export function isCustomerDisplayAccessId(value: unknown): value is string {
  return typeof value === 'string' && CUSTOMER_DISPLAY_ACCESS_ID.test(value);
}

/** Resolve the internal Customer Display route for dev and packaged renderers. */
export function resolveCustomerDisplayRendererUrl(input: {
  isDev: boolean;
  webDevServerUrl: string;
  accessId: string;
}): string {
  if (!isCustomerDisplayAccessId(input.accessId)) {
    throw new Error('Customer Display pairing is invalid');
  }
  if (input.isDev) {
    const target = new URL('/customer-display', input.webDevServerUrl);
    target.searchParams.set('access', input.accessId);
    return target.toString();
  }
  return `${PACKAGED_RENDERER_ENTRY_URL}#/customer-display?access=${encodeURIComponent(input.accessId)}`;
}

interface SchemeRegistrar {
  registerSchemesAsPrivileged: (customSchemes: CustomScheme[]) => void;
}

interface ProtocolHandlerRegistrar {
  handle: (scheme: string, handler: (request: Request) => Promise<Response> | Response) => void;
}

interface RendererProtocolNet {
  fetch: (input: string) => Promise<Response>;
}

export function registerPackagedRendererScheme(protocol: SchemeRegistrar): void {
  protocol.registerSchemesAsPrivileged([
    {
      scheme: PACKAGED_RENDERER_SCHEME,
      privileges: {
        standard: true,
        secure: true,
        supportFetchAPI: true,
        corsEnabled: true,
        // Chromium skips V8's code cache for custom schemes unless asked, so
        // every launch would recompile the same renderer bundle.
        codeCache: true,
      },
    },
  ]);
}

export function isPackagedRendererUrl(value: string): boolean {
  try {
    const url = new URL(value);
    return (
      url.protocol === `${PACKAGED_RENDERER_SCHEME}:` && url.hostname === PACKAGED_RENDERER_HOST
    );
  } catch {
    return false;
  }
}

/** True only for URLs that load the app document; navigation and IPC trust both rely on it. */
export function isPackagedEntryDocumentUrl(value: string): boolean {
  if (!isPackagedRendererUrl(value)) return false;
  const url = new URL(value);
  return (
    url.port === '' &&
    url.username === '' &&
    url.password === '' &&
    PACKAGED_ENTRY_DOCUMENT_PATHS.has(url.pathname)
  );
}

export function resolvePackagedRendererPath(
  rendererRoot: string,
  requestUrl: string
): string | null {
  if (!isPackagedRendererUrl(requestUrl)) return null;

  let pathname: string;
  try {
    pathname = decodeURIComponent(new URL(requestUrl).pathname);
  } catch {
    return null;
  }

  const requestedPath = PACKAGED_ENTRY_DOCUMENT_PATHS.has(pathname)
    ? 'index.html'
    : pathname.replace(/^\/+/, '');
  const root = resolve(rendererRoot);
  const candidate = resolve(root, requestedPath);
  const relativePath = relative(root, candidate);
  if (relativePath.startsWith('..') || isAbsolute(relativePath)) return null;
  return candidate;
}

/**
 * The web build carries a static-host fallback CSP in a meta tag. Packaged
 * Electron responses receive a stricter runtime-aware CSP header instead, and
 * browsers enforce both policies when the meta tag remains. Remove only that
 * known meta tag so an ephemeral embedded API port is governed by the header
 * generated in the main process rather than blocked by the static port 8090.
 */
export function stripStaticMetaCsp(html: string): string {
  return html.replace(/<meta\s+http-equiv=(["'])Content-Security-Policy\1[\s\S]*?\/>/i, '');
}

export function installPackagedRendererProtocol(args: {
  protocol: ProtocolHandlerRegistrar;
  net: RendererProtocolNet;
  rendererRoot: string;
}): void {
  args.protocol.handle(PACKAGED_RENDERER_SCHEME, async request => {
    const assetPath = resolvePackagedRendererPath(args.rendererRoot, request.url);
    if (!assetPath) return new Response('Not found', { status: 404 });
    const response = await args.net.fetch(pathToFileURL(assetPath).toString());
    if (basename(assetPath).toLowerCase() !== 'index.html') {
      return response;
    }

    const headers = new Headers(response.headers);
    headers.delete('content-length');
    return new Response(stripStaticMetaCsp(await response.text()), {
      status: response.status,
      statusText: response.statusText,
      headers,
    });
  });
}
