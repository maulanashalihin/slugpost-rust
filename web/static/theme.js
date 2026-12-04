// Sync theme init: runs pre-paint (no defer) so the first paint already
// matches. Storage key wins; otherwise OS prefers-color-scheme.
// Single source of truth for the whole app (post pages share it):
// localStorage key "slugpost-theme" + `dark` class on <html>.
// "fondasi-theme" is boilerplate legacy: read once as fallback, then forgotten.
// Plain file (committed, not bundled) so it stays tiny + synchronous.
// CSP-safe: external file, no inline script needed.
(function () {
  var key = "slugpost-theme";
  function stored(k) {
    try {
      var v = localStorage.getItem(k);
      return v === "dark" || v === "light" ? v : null;
    } catch (e) {
      return null;
    }
  }
  var mode = stored(key) || stored("fondasi-theme");
  if (mode) {
    try {
      localStorage.setItem(key, mode);
    } catch (e) {}
  } else {
    mode = window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
  }
  if (mode === "dark") {
    document.documentElement.classList.add("dark");
  } else {
    document.documentElement.classList.remove("dark");
  }
  try {
    document.documentElement.style.colorScheme = mode;
  } catch (e) {}
  window.__slugpostTheme = {
    toggle: function () {
      var dark = !document.documentElement.classList.contains("dark");
      // Cross-fade backgrounds/borders/text (see input.css .theme-anim).
      // Skipped for reduced-motion users.
      try {
        if (window.matchMedia("(prefers-reduced-motion: no-preference)").matches) {
          var el = document.documentElement;
          el.classList.add("theme-anim");
          clearTimeout(window.__themeAnimT);
          window.__themeAnimT = setTimeout(function () {
            el.classList.remove("theme-anim");
          }, 300);
        }
      } catch (e) {}
      document.documentElement.classList.toggle("dark", dark);
      try {
        document.documentElement.style.colorScheme = dark ? "dark" : "light";
        localStorage.setItem(key, dark ? "dark" : "light");
      } catch (e) {}
      return dark;
    },
  };
})();
