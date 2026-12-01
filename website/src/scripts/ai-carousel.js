// Co-pilot scenario rotation.
//
// All three scenarios are rendered into the HTML; this only moves which one is
// visible. Auto-advances every 9 s (pausing independently on hover, focus, or
// for 14 s after manual selection). Uses dots.length for modulo so all panels
// across every slot wrap cleanly through the 3 scenarios.

const AUTO_MS = 9000;
const PAUSE_MS = 14000;

const root = document.querySelector('[data-ai-carousel]');

if (root) {
  const panels = [...root.querySelectorAll('[data-scenario-index]')];
  const dots = [...root.querySelectorAll('[data-scenario-dot]')];
  const count = dots.length;
  let active = 0;
  let autoTimer = null;
  let resumeTimer = null;
  let hovered = false;
  let focused = false;
  const reduced = window.matchMedia?.('(prefers-reduced-motion: reduce)');

  function show(index) {
    if (!count) return;
    active = ((index % count) + count) % count;
    for (const panel of panels) {
      panel.hidden = Number(panel.getAttribute('data-scenario-index')) !== active;
    }
    dots.forEach((dot, i) => {
      const selected = i === active;
      dot.classList.toggle('on', selected);
      dot.setAttribute('aria-pressed', selected ? 'true' : 'false');
    });
  }

  function startAuto() {
    if (!count || reduced?.matches || hovered || focused || resumeTimer) return;
    stopAuto();
    autoTimer = setInterval(() => show((active + 1) % count), AUTO_MS);
  }

  function stopAuto() {
    if (autoTimer) clearInterval(autoTimer);
    autoTimer = null;
  }

  function pauseAndScheduleResume() {
    stopAuto();
    if (resumeTimer) clearTimeout(resumeTimer);
    if (!reduced?.matches) {
      resumeTimer = setTimeout(() => {
        resumeTimer = null;
        startAuto();
      }, PAUSE_MS);
    }
  }

  dots.forEach((dot, index) => {
    dot.addEventListener('click', () => {
      show(index);
      pauseAndScheduleResume();
    });

    dot.addEventListener('keydown', event => {
      let next = null;
      if (event.key === 'ArrowRight') next = (index + 1) % count;
      else if (event.key === 'ArrowLeft') next = (index - 1 + count) % count;
      else if (event.key === 'Home') next = 0;
      else if (event.key === 'End') next = count - 1;
      if (next === null) return;
      event.preventDefault();
      show(next);
      dots[next]?.focus();
      pauseAndScheduleResume();
    });
  });

  const hero = root.querySelector('.ai-hero');
  if (hero) {
    hero.addEventListener('mouseenter', () => {
      hovered = true;
      stopAuto();
    });
    hero.addEventListener('mouseleave', () => {
      hovered = false;
      startAuto();
    });
    hero.addEventListener('focusin', () => {
      focused = true;
      stopAuto();
    });
    hero.addEventListener('focusout', event => {
      if (hero.contains(event.relatedTarget)) return;
      focused = false;
      startAuto();
    });
  }

  show(0);
  if (!reduced?.matches) startAuto();
}
