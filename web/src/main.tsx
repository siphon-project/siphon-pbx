import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "@xyflow/react/dist/base.css";
import "./styles/app.css";
import "./styles/editor.css";
import { App } from "./App";
import { browserLanguages, resolveLocale, setLocale } from "./i18n";

// Speak the browser's language from the first paint; the session, once read, may choose another.
setLocale(resolveLocale({ browser: browserLanguages() }));

const root = document.getElementById("root");
if (root) {
  createRoot(root).render(
    <StrictMode>
      <App />
    </StrictMode>,
  );
}
