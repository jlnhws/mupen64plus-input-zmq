(function () {
  function pref() {
    return window.matchMedia &&
           window.matchMedia("(prefers-color-scheme: light)").matches
      ? "light" : "dark";
  }
  var stored = null;
  try { stored = localStorage.getItem("theme"); } catch (e) {}
  // ?theme=light|dark overrides everything (handy for testing / sharing).
  var urlTheme = null;
  try {
    var u = new URLSearchParams(location.search).get("theme");
    if (u === "light" || u === "dark") urlTheme = u;
  } catch (e) {}
  var theme = urlTheme ||
    ((stored === "light" || stored === "dark") ? stored : pref());
  document.documentElement.dataset.theme = theme;
  // If the user hasn't overridden, follow live system changes too.
  if (!stored && window.matchMedia) {
    var mq = window.matchMedia("(prefers-color-scheme: light)");
    var onMq = function () {
      var s = null;
      try { s = localStorage.getItem("theme"); } catch (e) {}
      if (!s) {
        document.documentElement.dataset.theme = pref();
        if (typeof window.onThemeChange === "function") window.onThemeChange();
      }
    };
    if (mq.addEventListener) mq.addEventListener("change", onMq);
    else if (mq.addListener) mq.addListener(onMq);
  }
})();
