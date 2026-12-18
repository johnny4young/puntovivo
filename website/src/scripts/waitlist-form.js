// Client behaviour for the compact Colombia pilot & managed cloud waitlist form.
// Privacy-first: Cloudflare Turnstile is never loaded on page load — it loads
// lazily on first user interaction with the form and only when a site key was
// configured at build time.

import {
  TURNSTILE_SCRIPT_URL,
  WAITLIST_ENDPOINT,
  buildWaitlistPayload,
  isValidEmail,
} from '../lib/waitlist.js';

let turnstileScriptPromise = null;

function loadTurnstileScript() {
  if (window.turnstile && typeof window.turnstile.render === 'function') {
    return Promise.resolve(window.turnstile);
  }
  if (turnstileScriptPromise) return turnstileScriptPromise;

  turnstileScriptPromise = new Promise((resolve, reject) => {
    const script = document.createElement('script');
    script.src = TURNSTILE_SCRIPT_URL;
    script.async = true;
    script.defer = true;
    script.addEventListener(
      'load',
      () => {
        if (window.turnstile && typeof window.turnstile.render === 'function') {
          resolve(window.turnstile);
        } else {
          turnstileScriptPromise = null;
          reject(new Error('turnstile unavailable'));
        }
      },
      { once: true }
    );
    script.addEventListener(
      'error',
      () => {
        // Drop the dead tag so a retry injects a fresh one instead of waiting on it.
        script.remove();
        turnstileScriptPromise = null;
        reject(new Error('turnstile load failed'));
      },
      { once: true }
    );
    document.head.appendChild(script);
  });

  return turnstileScriptPromise;
}

const TOKEN_WAIT_MS = 10_000;
const REQUEST_TIMEOUT_MS = 15_000;

for (const form of document.querySelectorAll('[data-waitlist-form]')) {
  const siteKey = (form.getAttribute('data-turnstile-site-key') || '').trim();
  const lang = form.getAttribute('data-lang') === 'en' ? 'en' : 'es';
  const rssHref = form.getAttribute('data-rss-href') || '/rss.xml';
  const endpoint = form.getAttribute('data-endpoint') || WAITLIST_ENDPOINT;

  const emailInput = form.querySelector('input[name="email"]');
  const crossPromoInput = form.querySelector('input[name="crossPromo"]');
  const submitButton = form.querySelector('button[type="submit"]');
  const submitLabel = form.querySelector('[data-waitlist-submit-label]');
  const turnstileHost = form.querySelector('[data-waitlist-turnstile]');
  const statusEl = form.querySelector('[data-waitlist-status]');

  const msg = {
    submit: form.getAttribute('data-label-submit') || '',
    submitting: form.getAttribute('data-label-submitting') || '',
    invalidEmail: form.getAttribute('data-msg-invalid-email') || '',
    missingCaptcha: form.getAttribute('data-msg-missing-captcha') || '',
    success: form.getAttribute('data-msg-success') || '',
    alreadySubscribed: form.getAttribute('data-msg-already-subscribed') || '',
    error: form.getAttribute('data-msg-error') || '',
    unconfigured: form.getAttribute('data-msg-unconfigured') || '',
    rssLabel: form.getAttribute('data-msg-rss-label') || 'RSS',
  };

  let widgetId = null;
  let turnstileToken = '';
  let turnstileFailed = false;
  let turnstileMountPromise = null;
  let tokenWaiters = [];
  let inFlight = false;
  let emailTouched = false;

  function setStatus(state, text) {
    if (!statusEl) return;
    statusEl.replaceChildren();
    statusEl.dataset.state = state;
    if (text) statusEl.textContent = text;
  }

  function showUnconfiguredNote() {
    if (!statusEl) return;
    const [before, after = ''] = msg.unconfigured.split('{{rss}}');
    const link = document.createElement('a');
    link.href = rssHref;
    link.textContent = msg.rssLabel;
    statusEl.replaceChildren(before, link, after);
    statusEl.dataset.state = 'info';
  }

  function setSubmitting(busy) {
    form.setAttribute('aria-busy', busy ? 'true' : 'false');
    if (submitButton) submitButton.disabled = busy;
    if (submitLabel) submitLabel.textContent = busy ? msg.submitting : msg.submit;
  }

  function settleTokenWaiters() {
    for (const resolve of tokenWaiters) resolve(turnstileToken);
    tokenWaiters = [];
  }

  // The widget issues its token asynchronously after render, so a submit that
  // races the first challenge waits briefly instead of reporting it missing.
  function waitForToken() {
    if (turnstileToken || turnstileFailed || widgetId === null) {
      return Promise.resolve(turnstileToken);
    }
    return new Promise(resolve => {
      tokenWaiters.push(resolve);
      setTimeout(() => resolve(turnstileToken), TOKEN_WAIT_MS);
    });
  }

  function mountTurnstile() {
    if (!siteKey || !turnstileHost) return Promise.resolve(null);
    if (turnstileMountPromise) return turnstileMountPromise;

    turnstileFailed = false;
    turnstileHost.hidden = false;
    turnstileMountPromise = loadTurnstileScript()
      .then(turnstile => {
        if (widgetId !== null) return widgetId;
        const theme = document.documentElement.classList.contains('dark') ? 'dark' : 'light';
        widgetId = turnstile.render(turnstileHost, {
          sitekey: siteKey,
          theme,
          language: lang,
          callback(token) {
            turnstileToken = token || '';
            turnstileFailed = false;
            settleTokenWaiters();
            if (
              statusEl?.dataset.state === 'error' &&
              statusEl.textContent === msg.missingCaptcha
            ) {
              setStatus('idle', '');
            }
          },
          'expired-callback'() {
            turnstileToken = '';
          },
          'error-callback'() {
            turnstileToken = '';
            turnstileFailed = true;
            settleTokenWaiters();
          },
        });
        return widgetId;
      })
      .catch(() => {
        // A blocked or failed script leaves nothing to complete: hide the empty slot.
        turnstileFailed = true;
        turnstileHost.hidden = true;
        turnstileMountPromise = null;
        return null;
      });

    return turnstileMountPromise;
  }

  function resetTurnstile() {
    turnstileToken = '';
    if (widgetId !== null && window.turnstile && typeof window.turnstile.reset === 'function') {
      try {
        window.turnstile.reset(widgetId);
      } catch {
        /* ignore reset errors on detached widgets */
      }
    }
  }

  if (siteKey) {
    const onFirstInteraction = () => {
      void mountTurnstile();
    };
    form.addEventListener('focusin', onFirstInteraction, { once: true });
    form.addEventListener('pointerdown', onFirstInteraction, { once: true });
  }

  if (emailInput) {
    emailInput.addEventListener('input', () => {
      emailTouched = true;
      if (emailInput.getAttribute('aria-invalid') === 'true' && isValidEmail(emailInput.value)) {
        emailInput.setAttribute('aria-invalid', 'false');
        if (statusEl?.dataset.state === 'error') setStatus('idle', '');
      }
    });

    emailInput.addEventListener('blur', () => {
      if (!emailTouched || !emailInput.value.trim()) return;
      const valid = isValidEmail(emailInput.value);
      emailInput.setAttribute('aria-invalid', valid ? 'false' : 'true');
      if (!valid) setStatus('error', msg.invalidEmail);
    });
  }

  form.addEventListener('submit', async event => {
    event.preventDefault();
    if (inFlight) return;

    if (!siteKey) {
      showUnconfiguredNote();
      return;
    }

    const email = String(emailInput?.value || '').trim();
    if (!isValidEmail(email)) {
      emailInput?.setAttribute('aria-invalid', 'true');
      setStatus('error', msg.invalidEmail);
      emailInput?.focus();
      return;
    }
    emailInput?.setAttribute('aria-invalid', 'false');

    inFlight = true;
    setSubmitting(true);
    setStatus('idle', '');
    try {
      await mountTurnstile();
      const token = await waitForToken();
      if (!token) {
        setStatus('error', turnstileFailed ? msg.error : msg.missingCaptcha);
        return;
      }

      const payload = buildWaitlistPayload({
        email,
        lang,
        crossPromo: Boolean(crossPromoInput?.checked),
        turnstileToken: token,
      });
      const response = await fetch(endpoint, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
        body: JSON.stringify(payload),
        signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
      });

      // Tokens are single-use, so every answer from the endpoint needs a fresh one.
      resetTurnstile();
      if (response.ok) {
        form.reset();
        emailTouched = false;
        setStatus('success', msg.success);
      } else if (response.status === 409) {
        setStatus('info', msg.alreadySubscribed);
      } else {
        setStatus('error', msg.error);
      }
    } catch {
      resetTurnstile();
      setStatus('error', msg.error);
    } finally {
      inFlight = false;
      setSubmitting(false);
    }
  });

  // Submit stays disabled in the static HTML so no native post runs without this handler.
  if (submitButton) submitButton.disabled = false;
}
