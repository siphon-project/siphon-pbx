// Sets the reader's theme on <html> before the page paints, so a reader who chose dark never sees a flash
// of light. A file of its own rather than an inline script, because the page's policy runs only scripts
// from its own origin. It must agree with src/theme.ts on the key and the values; theme.test.ts holds it.
(function () {
  try {
    var choice = window.localStorage.getItem("siphon-pbx:theme");
    if (choice === "light" || choice === "dark") document.documentElement.setAttribute("data-theme", choice);
  } catch (error) {
    // Storage that cannot be read leaves the system's choice, which is what no attribute means.
  }
})();
