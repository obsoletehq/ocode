// Runs before the first paint. External because the content security policy refuses inline scripts.
(function () {
  var prefs = {};
  try {
    prefs = JSON.parse(localStorage.getItem("ocode.prefs") || "{}") || {};
  } catch {
    prefs = {};
  }
  var root = document.documentElement;
  var light = prefs.theme === "light" || (prefs.theme !== "dark" && matchMedia("(prefers-color-scheme: light)").matches);
  root.dataset.theme = light ? "light" : "dark";
  if (prefs.textSize === "small" || prefs.textSize === "large") root.dataset.text = prefs.textSize;
})();
