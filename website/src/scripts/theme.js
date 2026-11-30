const THEME_STORAGE_KEY = 'pv-theme';

function isDark() {
  return document.documentElement.classList.contains('dark');
}

function reflect() {
  const dark = isDark();
  document.documentElement.dataset.tone = dark ? 'dark' : 'light';
  for (const el of document.querySelectorAll('[data-theme-icon]')) {
    const showsFor = el.getAttribute('data-theme-icon');
    el.hidden = showsFor === 'dark' ? !dark : dark;
  }
}

function toggle() {
  const dark = document.documentElement.classList.toggle('dark');
  try {
    localStorage.setItem(THEME_STORAGE_KEY, dark ? 'dark' : 'light');
  } catch {
    /* ignore storage quota or privacy-mode failures */
  }
  reflect();
}

reflect();
for (const button of document.querySelectorAll('[data-theme-toggle]')) {
  button.addEventListener('click', toggle);
}
