// Pure helpers for the Colombia pilot, managed cloud & DIAN waitlist signup form.
// Reuses the shared email check from leads.js so both forms share one validator.

import { isValidEmail } from './leads.js';

export { isValidEmail };

export const WAITLIST_ENDPOINT = 'https://updates.johnny4young.dev/api/subscribe';
export const WAITLIST_PRODUCT = 'puntovivo';
export const WAITLIST_SOURCE = 'waitlist';
export const TURNSTILE_SCRIPT_URL =
  'https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit';

/** Return the configured Turnstile site key, or an empty string when unset. */
export function getTurnstileSiteKey(env) {
  const raw = env?.PUBLIC_TURNSTILE_SITE_KEY;
  return typeof raw === 'string' ? raw.trim() : '';
}

/** Build the JSON payload accepted by updates.johnny4young.dev/api/subscribe. */
export function buildWaitlistPayload({ email, lang, crossPromo, turnstileToken }) {
  return {
    email: String(email ?? '').trim(),
    product: WAITLIST_PRODUCT,
    lang: lang === 'en' ? 'en' : 'es',
    crossPromo: Boolean(crossPromo),
    source: WAITLIST_SOURCE,
    turnstileToken: String(turnstileToken ?? '').trim(),
  };
}
