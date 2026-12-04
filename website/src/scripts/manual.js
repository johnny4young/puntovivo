import { matchesDocsQuery } from '../lib/manualSearch.js';

// 1. Legacy single-page `/docs#<id>` bookmark forwarding.
const legacyMapEl = document.querySelector('[data-docs-legacy-hashes]');
if (legacyMapEl && location.hash.length > 1) {
  try {
    const legacyMap = JSON.parse(legacyMapEl.textContent ?? '{}');
    const target = legacyMap[location.hash.slice(1)];
    if (typeof target === 'string' && target.startsWith('/')) {
      location.replace(target);
    }
  } catch {
    /* ignore malformed JSON */
  }
}

// 2. Collapse mobile sidebar drawer by default on narrow viewports.
const sidebarDetails = document.querySelector('[data-docs-sidebar]');
if (sidebarDetails instanceof HTMLDetailsElement) {
  const narrow = matchMedia('(max-width: 960px)');
  if (narrow.matches) sidebarDetails.open = false;
  // The summary toggle only exists on narrow viewports, so widening must reopen the nav.
  narrow.addEventListener('change', event => {
    if (!event.matches) sidebarDetails.open = true;
  });
}

// 3. Global search on the Docs Hub (`/docs`).
const globalForm = document.querySelector('[data-docs-global-search]');
const indexEl = document.querySelector('[data-docs-index]');
if (globalForm instanceof HTMLFormElement && indexEl) {
  const input = globalForm.querySelector('input');
  const clearBtn = globalForm.querySelector('[data-docs-search-clear]');
  const status = globalForm.querySelector('[data-docs-search-status]');
  const resultsBox = document.querySelector('[data-docs-search-results]');
  const emptyEl = document.querySelector('[data-docs-search-empty]');

  let entries = [];
  try {
    entries = JSON.parse(indexEl.textContent ?? '[]');
  } catch {
    entries = [];
  }

  function renderGlobalResults() {
    const query = input.value.trim();
    clearBtn.hidden = query.length === 0;
    resultsBox.textContent = '';

    if (!query) {
      resultsBox.hidden = true;
      emptyEl.hidden = true;
      status.textContent = '';
      return;
    }

    const matched = entries.filter(entry => matchesDocsQuery(entry.text, query));
    status.textContent =
      matched.length === 1
        ? status.dataset.templateOne
        : status.dataset.template.replace('{count}', String(matched.length));

    if (matched.length === 0) {
      resultsBox.hidden = true;
      emptyEl.hidden = false;
      return;
    }

    emptyEl.hidden = true;
    const list = document.createElement('ul');
    list.className = 'docs-search-list';

    for (const item of matched) {
      const li = document.createElement('li');
      const link = document.createElement('a');
      link.className = 'docs-search-hit';
      link.href = item.href;

      const meta = document.createElement('div');
      meta.className = 'docs-search-hit-meta';
      const pill = document.createElement('span');
      pill.className = 'docs-pill';
      pill.textContent = item.kindLabel;
      const section = document.createElement('span');
      section.textContent = item.section;
      meta.append(pill, section);

      const title = document.createElement('strong');
      title.textContent = item.title;

      const excerpt = document.createElement('p');
      excerpt.textContent = item.excerpt;

      link.append(meta, title, excerpt);
      li.append(link);
      list.append(li);
    }

    resultsBox.append(list);
    resultsBox.hidden = false;
  }

  globalForm.hidden = false;
  globalForm.addEventListener('submit', event => event.preventDefault());
  globalForm.addEventListener('input', renderGlobalResults);
  globalForm.addEventListener('reset', () => {
    input.value = '';
    renderGlobalResults();
    input.focus();
  });
  for (const chip of globalForm.querySelectorAll('[data-docs-query-chip]')) {
    chip.addEventListener('click', () => {
      input.value = chip.getAttribute('data-docs-query-chip') ?? '';
      renderGlobalResults();
      input.focus();
    });
  }
}

// 4. Instant filter on `/docs/faq`.
const faqFilterForm = document.querySelector('[data-faq-filter]');
if (faqFilterForm instanceof HTMLFormElement) {
  const input = faqFilterForm.querySelector('input');
  const clearBtn = faqFilterForm.querySelector('[data-faq-filter-clear]');
  const status = faqFilterForm.querySelector('[data-faq-filter-status]');
  const emptyEl = document.querySelector('[data-faq-filter-empty]');
  const groups = [...document.querySelectorAll('[data-docs-accordion]')];
  const indexed = groups.map(group => ({
    group,
    items: [...group.querySelectorAll('[data-faq-item]')].map(el => ({
      el,
      text: el.textContent ?? '',
    })),
  }));

  const tocItems = new Map(
    [...document.querySelectorAll('.docs-toc a[href^="#"]')].map(link => [
      link.getAttribute('href').slice(1),
      link.closest('li'),
    ])
  );
  const openedByFilter = new Set();

  function updateFaqFilter() {
    const query = input.value.trim();
    clearBtn.hidden = query.length === 0;
    let total = 0;

    for (const { group, items } of indexed) {
      let groupVisible = 0;
      for (const { el, text } of items) {
        const hit = !query || matchesDocsQuery(text, query);
        el.hidden = !hit;
        if (hit) {
          groupVisible += 1;
          total += 1;
          if (query && !el.open) {
            el.open = true;
            openedByFilter.add(el);
          }
        } else if (openedByFilter.delete(el)) {
          el.open = false;
        }
      }
      group.hidden = groupVisible === 0;
      if (group.id) {
        const tocItem = tocItems.get(group.id);
        if (tocItem) tocItem.hidden = group.hidden;
      }
    }

    if (!query) {
      for (const el of openedByFilter) el.open = false;
      openedByFilter.clear();
      status.textContent = '';
      emptyEl.hidden = true;
      return;
    }

    status.textContent =
      total === 1
        ? status.dataset.templateOne
        : status.dataset.template.replace('{count}', String(total));
    emptyEl.hidden = total > 0;
  }

  faqFilterForm.hidden = false;
  faqFilterForm.addEventListener('submit', event => event.preventDefault());
  faqFilterForm.addEventListener('input', updateFaqFilter);
  faqFilterForm.addEventListener('reset', () => {
    input.value = '';
    for (const { items } of indexed) {
      for (const { el } of items) el.open = false;
    }
    updateFaqFilter();
    input.focus();
  });
}

// 5. Accessible Expand all / Collapse all synced with `<details>` toggles.
function syncAccordionButton(accordion) {
  const button = accordion.querySelector('[data-accordion-toggle]');
  if (!button) return;
  const items = [...accordion.querySelectorAll('details[data-faq-item]:not([hidden])')];
  const allOpen = items.length > 0 && items.every(d => d.open);
  button.setAttribute('aria-expanded', String(allOpen));
}

document.addEventListener('click', event => {
  const button = event.target instanceof Element ? event.target.closest('[data-accordion-toggle]') : null;
  if (!button) return;
  const accordion = button.closest('[data-docs-accordion]');
  if (!accordion) return;
  const expand = button.getAttribute('aria-expanded') !== 'true';
  for (const details of accordion.querySelectorAll('details[data-faq-item]:not([hidden])')) {
    details.open = expand;
  }
  syncAccordionButton(accordion);
});

document.addEventListener(
  'toggle',
  event => {
    const target = event.target;
    if (!(target instanceof HTMLDetailsElement) || !target.matches('[data-faq-item]')) return;
    const accordion = target.closest('[data-docs-accordion]');
    if (accordion) syncAccordionButton(accordion);
  },
  { capture: true }
);

// 6. Open targeted `<details>` item when arriving via URL hash.
function openHashTarget() {
  if (location.hash.length <= 1) return;
  const target = document.getElementById(location.hash.slice(1));
  if (target instanceof HTMLDetailsElement) {
    target.hidden = false;
    target.open = true;
    const group = target.closest('[data-docs-accordion]');
    if (group) group.hidden = false;
    target.scrollIntoView({ block: 'start' });
  }
}
window.addEventListener('hashchange', openHashTarget);
openHashTarget();

// 7. Native `<dialog>` screenshot lightbox with Safari `closedby` fallback.
const lightbox = document.querySelector('[data-docs-lightbox]');
if (lightbox instanceof HTMLDialogElement) {
  const stageEl = lightbox.querySelector('[data-lightbox-stage]');
  const captionEl = lightbox.querySelector('[data-lightbox-caption-el]');
  const originalLink = lightbox.querySelector('[data-lightbox-open-original]');
  let imgEl = null;

  document.addEventListener('click', event => {
    const trigger =
      event.target instanceof Element ? event.target.closest('[data-docs-lightbox-trigger]') : null;
    if (!trigger) return;
    // Allow modified clicks (open in new tab) to behave like native links.
    if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || event.button !== 0) {
      return;
    }
    event.preventDefault();
    const src = trigger.getAttribute('data-lightbox-src') ?? '';
    const alt = trigger.getAttribute('data-lightbox-alt') ?? '';
    const caption = trigger.getAttribute('data-lightbox-caption') ?? alt;
    const width = trigger.getAttribute('data-lightbox-width');
    const height = trigger.getAttribute('data-lightbox-height');
    if (stageEl) {
      if (!imgEl) {
        imgEl = document.createElement('img');
        imgEl.decoding = 'async';
        stageEl.append(imgEl);
      }
      imgEl.removeAttribute('src');
      imgEl.alt = alt;
      for (const [name, value] of [['width', width], ['height', height]]) {
        if (value) imgEl.setAttribute(name, value);
        else imgEl.removeAttribute(name);
      }
      imgEl.src = src;
    }
    if (captionEl) captionEl.textContent = caption;
    if (originalLink instanceof HTMLAnchorElement) originalLink.href = src;
    lightbox.showModal();
  });

  if (!('closedBy' in HTMLDialogElement.prototype)) {
    const isOutside = e => {
      const r = lightbox.getBoundingClientRect();
      return e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom;
    };
    let pressedOutside = false;
    lightbox.addEventListener('pointerdown', e => {
      pressedOutside = isOutside(e);
    });
    lightbox.addEventListener('pointerup', e => {
      if (pressedOutside && isOutside(e)) lightbox.close();
    });
  }
}

// 8. Preserve in-page section hash across ES/EN language links.
const languageLinks = document.querySelectorAll('[data-lang-switch], [data-manual-language]');
const languagePaths = new Map(
  [...languageLinks].map(link => [link, (link.getAttribute('href') ?? '').split('#')[0]])
);
function syncLanguageHashes() {
  const id = location.hash.slice(1);
  const valid = id && Boolean(document.getElementById(id));
  const suffix = valid ? `#${id}` : '';
  for (const [link, path] of languagePaths) {
    link.setAttribute('href', `${path}${suffix}`);
  }
}
window.addEventListener('hashchange', syncLanguageHashes);
syncLanguageHashes();

// 9. Copy direct section link (`#`) for easy WhatsApp/email sharing.
const copyTimers = new WeakMap();
document.addEventListener('click', async event => {
  const btn = event.target instanceof Element ? event.target.closest('[data-copy-anchor]') : null;
  if (!(btn instanceof HTMLButtonElement)) return;
  const id = btn.getAttribute('data-copy-anchor');
  if (!id) return;
  const url = `${location.origin}${location.pathname}#${id}`;
  history.replaceState(null, '', `#${id}`);
  syncLanguageHashes();
  let copied = false;
  try {
    await navigator.clipboard.writeText(url);
    copied = true;
  } catch {
    /* clipboard missing or denied: the hash is already updated, show the failed state */
  }
  const restoreTitle = btn.getAttribute('data-copy-label') ?? '#';
  const flashTitle = copied
    ? (btn.getAttribute('data-copied-label') ?? 'Copied')
    : (btn.getAttribute('data-copy-failed-label') ?? 'Copy failed');
  clearTimeout(copyTimers.get(btn));
  btn.dataset.copied = copied ? 'true' : 'failed';
  btn.textContent = copied ? '✓' : '!';
  btn.setAttribute('title', flashTitle);
  copyTimers.set(
    btn,
    setTimeout(() => {
      delete btn.dataset.copied;
      btn.textContent = '#';
      btn.setAttribute('title', restoreTitle);
    }, 1800)
  );
});

// 10. Highlight current section in the right-hand "On this page" TOC.
const tocLinks = [...document.querySelectorAll('.docs-toc a[href^="#"]')];
if (tocLinks.length > 0 && 'IntersectionObserver' in window) {
  const sections = tocLinks
    .map(link => ({ link, el: document.getElementById(link.getAttribute('href').slice(1)) }))
    .filter(item => item.el);
  const setActive = id => {
    for (const { link, el } of sections) {
      link.classList.toggle('is-active', el.id === id);
    }
  };
  const observer = new IntersectionObserver(
    entries => {
      const visible = entries
        .filter(e => e.isIntersecting)
        .sort((a, b) => a.boundingClientRect.top - b.boundingClientRect.top);
      if (visible[0]) setActive(visible[0].target.id);
    },
    { rootMargin: '-96px 0px -65% 0px', threshold: 0 }
  );
  for (const { el } of sections) observer.observe(el);
}
