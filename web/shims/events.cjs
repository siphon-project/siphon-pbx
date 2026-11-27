// A few lines of our own in place of the `events` package, which JsSIP (3.13.9) pulls in for its
// EventEmitter. JsSIP reads it through `require('events').EventEmitter` and uses only on, once,
// removeListener, listeners and emit; the rest of Node's surface is here so the application code that
// subscribes to a UA or a session can use the names it expects. vite.config.ts aliases `events` to this
// file, so the package is never bundled (see docs/supply-chain.md).
"use strict";

class EventEmitter {
  constructor() {
    this._listeners = new Map();
  }

  on(name, listener) {
    const list = this._listeners.get(name) || [];
    list.push({ listener, once: false });
    this._listeners.set(name, list);
    return this;
  }

  addListener(name, listener) {
    return this.on(name, listener);
  }

  once(name, listener) {
    const list = this._listeners.get(name) || [];
    list.push({ listener, once: true });
    this._listeners.set(name, list);
    return this;
  }

  removeListener(name, listener) {
    const list = this._listeners.get(name);
    if (!list) {
      return this;
    }
    const index = list.findIndex((entry) => entry.listener === listener);
    if (index !== -1) {
      list.splice(index, 1);
    }
    if (list.length === 0) {
      this._listeners.delete(name);
    }
    return this;
  }

  off(name, listener) {
    return this.removeListener(name, listener);
  }

  removeAllListeners(name) {
    if (name === undefined) {
      this._listeners.clear();
    } else {
      this._listeners.delete(name);
    }
    return this;
  }

  listeners(name) {
    return (this._listeners.get(name) || []).map((entry) => entry.listener);
  }

  listenerCount(name) {
    return (this._listeners.get(name) || []).length;
  }

  // Node's emitter throws on an `error` event nobody listens to; JsSIP never emits one, and an emitter
  // that threw inside a SIP transaction would take the transaction down with it, so this does not.
  emit(name, ...args) {
    const list = this._listeners.get(name);
    if (!list || list.length === 0) {
      return false;
    }
    for (const entry of [...list]) {
      if (entry.once) {
        this.removeListener(name, entry.listener);
      }
      entry.listener.apply(this, args);
    }
    return true;
  }
}

module.exports = { EventEmitter };
