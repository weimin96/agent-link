(() => {
  let preference = 'system';
  // Same stable persisted preference key as src/lib/theme.ts.
  try { preference = localStorage.getItem('devbridge.theme') || 'system'; } catch { /* browser storage unavailable */ }
  const dark = preference === 'dark' || (preference !== 'light' && matchMedia('(prefers-color-scheme: dark)').matches);
  document.documentElement.dataset.theme = dark ? 'dark' : 'light';
  document.documentElement.classList.toggle('dark', dark);
})();
