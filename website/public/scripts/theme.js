// Synchronously resolves the stored or OS color scheme before first paint so
// dark mode never flashes light. Served from public/ to satisfy script-src 'self'.
(function () {
  var pref = 'system';
  try {
    var stored = window.localStorage.getItem('janusly:theme');
    if (stored === 'light' || stored === 'dark' || stored === 'system') {
      pref = stored;
    }
  } catch (_err) {
    pref = 'system';
  }
  var dark =
    pref === 'dark' ||
    (pref === 'system' &&
      typeof window.matchMedia === 'function' &&
      window.matchMedia('(prefers-color-scheme: dark)').matches);
  document.documentElement.dataset.theme = dark ? 'dark' : 'light';
})();
