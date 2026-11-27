// A few lines of our own in place of the `debug` package, which JsSIP (3.13.9) pulls in for its logger.
// JsSIP calls it both ways, `require('debug')(namespace)` and `require('debug').default(namespace)`, then
// replaces the returned function's `log` with a console method of its own, so this returns a function with
// `enabled` and a settable `log`. Output is off unless `localStorage.debug` names JsSIP (for example
// `JsSIP:*`, or `*`), which is the one switch `debug` had in a browser. vite.config.ts aliases `debug` to
// this file, so the package (hijacked in the September 2025 npm compromise) is never bundled; see
// docs/supply-chain.md.
"use strict";

function wanted(namespace) {
  let setting = "";
  try {
    setting = globalThis.localStorage.getItem("debug") || "";
  } catch {
    // No storage (a private window, a worker): logging stays off.
  }
  return setting
    .split(/[\s,]+/)
    .filter(Boolean)
    .some((pattern) => {
      if (pattern === "*") {
        return true;
      }
      if (pattern.endsWith("*")) {
        return namespace.startsWith(pattern.slice(0, -1));
      }
      return namespace === pattern;
    });
}

function createDebug(namespace) {
  const enabled = wanted(namespace);
  const logger = (...args) => {
    if (logger.enabled) {
      logger.log(namespace, ...args);
    }
  };
  logger.namespace = namespace;
  logger.enabled = enabled;
  logger.log = (...args) => console.log(...args);
  return logger;
}

// `JsSIP.debug.enable('JsSIP:*')` is how an application turns the logging on; it takes effect for loggers
// created afterwards, as in the package it replaces.
createDebug.enable = (namespaces) => {
  try {
    globalThis.localStorage.setItem("debug", namespaces);
  } catch {
    // No storage: nothing to switch.
  }
};
createDebug.disable = () => {
  try {
    globalThis.localStorage.removeItem("debug");
  } catch {
    // No storage: nothing to switch.
  }
};

module.exports = createDebug;
module.exports.default = createDebug;
