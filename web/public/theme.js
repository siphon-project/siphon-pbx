// Sets the reader's theme on <html> before the page paints, so a reader who chose dark never sees a flash
// of light. A file of its own rather than an inline script, because the page's policy runs only scripts
// from its own origin. It must agree with src/theme.ts on the key and the values; theme.test.ts holds it.
//
// The server writes the brand's default theme onto <html> already, when the brand has one. A stored choice
// replaces it: light or dark as they are, and "system" by taking the attribute away, so a reader who picked
// System follows their system whatever the brand's default. With nothing stored the page keeps what the
// server wrote, which is the brand's default, or nothing (the system's) for a brand without one.
(function () {
  try {
    var choice = window.localStorage.getItem("siphon-pbx:theme");
    if (choice === "light" || choice === "dark") document.documentElement.setAttribute("data-theme", choice);
    else if (choice === "system") document.documentElement.removeAttribute("data-theme");
  } catch (error) {
    // Storage that cannot be read leaves what the server wrote: the brand's default, or the system's.
  }
})();
