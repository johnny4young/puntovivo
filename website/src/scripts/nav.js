// Mobile navigation drawer toggle for viewports <= 880px.

const toggle = document.querySelector('[data-nav-toggle]');
const drawer = document.querySelector('[data-nav-drawer]');

if (toggle && drawer) {
  const header = toggle.closest('header');
  const openIcon = toggle.querySelector('[data-nav-icon="open"]');
  const closeIcon = toggle.querySelector('[data-nav-icon="close"]');
  const openLabel = toggle.getAttribute('data-open-label') || 'Open menu';
  const closeLabel = toggle.getAttribute('data-close-label') || 'Close menu';

  function setOpen(next) {
    drawer.hidden = !next;
    toggle.setAttribute('aria-expanded', next ? 'true' : 'false');
    toggle.setAttribute('aria-label', next ? closeLabel : openLabel);
    if (openIcon) openIcon.hidden = next;
    if (closeIcon) closeIcon.hidden = !next;
  }

  toggle.addEventListener('click', () => {
    setOpen(drawer.hidden);
  });

  drawer.addEventListener('click', event => {
    if (event.target.closest('a')) setOpen(false);
  });

  document.addEventListener('click', event => {
    if (!drawer.hidden && header && !header.contains(event.target)) {
      setOpen(false);
    }
  });

  document.addEventListener('keydown', event => {
    if (event.key === 'Escape' && !drawer.hidden) {
      setOpen(false);
      toggle.focus();
    }
  });

  const mq = window.matchMedia?.('(min-width: 881px)');
  mq?.addEventListener?.('change', event => {
    if (event.matches && !drawer.hidden) setOpen(false);
  });
}
