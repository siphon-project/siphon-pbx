import { describe, expect, it, vi } from "vitest";
import debugSource from "../../shims/debug.cjs?raw";
import eventsSource from "../../shims/events.cjs?raw";

// The two files vite.config.ts puts in the place of JsSIP's `debug` and `events`. They are CommonJS, as JsSIP
// reads them, so each is run here the way a module loader runs one, and what is tested is its
// `module.exports`: a bundler's interop would hide whether `require('debug').default` really exists.
function moduleExports(source: string): unknown {
  const module = { exports: {} as unknown };
  new Function("module", "exports", source)(module, module.exports);
  return module.exports;
}
const eventsShim = moduleExports(eventsSource);
const debugShim = moduleExports(debugSource);
interface Emitter {
  on(name: string, listener: (...args: never[]) => void): this;
  once(name: string, listener: (...args: never[]) => void): this;
  removeListener(name: string, listener: (...args: never[]) => void): this;
  removeAllListeners(name?: string): this;
  listeners(name: string): unknown[];
  listenerCount(name: string): number;
  emit(name: string, ...args: unknown[]): boolean;
}
const { EventEmitter } = eventsShim as { EventEmitter: new () => Emitter };

interface Logger {
  (...args: unknown[]): void;
  log: (...args: unknown[]) => void;
}
type CreateDebug = ((namespace: string) => Logger) & { default: (namespace: string) => Logger };
const createDebug = debugShim as CreateDebug;

describe("the events shim", () => {
  it("delivers to listeners in order and says whether anyone heard", () => {
    const emitter = new EventEmitter();
    const heard: number[] = [];
    emitter.on("progress", ((value: number) => heard.push(value)) as never);
    emitter.on("progress", ((value: number) => heard.push(value * 10)) as never);
    expect(emitter.emit("progress", 2)).toBe(true);
    expect(heard).toEqual([2, 20]);
    expect(emitter.emit("nobody-listens")).toBe(false);
  });

  it("runs a once listener once and leaves the others", () => {
    const emitter = new EventEmitter();
    const once = vi.fn();
    const always = vi.fn();
    emitter.once("ended", once);
    emitter.on("ended", always);
    emitter.emit("ended");
    emitter.emit("ended");
    expect(once).toHaveBeenCalledTimes(1);
    expect(always).toHaveBeenCalledTimes(2);
  });

  it("removes one listener, and counts what is left, which is what JsSIP asks before it answers a request", () => {
    const emitter = new EventEmitter();
    const first = vi.fn();
    const second = vi.fn();
    emitter.on("newRTCSession", first);
    emitter.on("newRTCSession", second);
    expect(emitter.listeners("newRTCSession")).toHaveLength(2);
    emitter.removeListener("newRTCSession", first);
    expect(emitter.listeners("newRTCSession")).toEqual([second]);
    expect(emitter.listenerCount("newRTCSession")).toBe(1);
    emitter.removeAllListeners("newRTCSession");
    expect(emitter.listeners("newRTCSession")).toEqual([]);
  });

  it("lets a listener remove itself while the event is being delivered", () => {
    const emitter = new EventEmitter();
    const later = vi.fn();
    const remover = () => emitter.removeListener("tick", remover);
    emitter.on("tick", remover);
    emitter.on("tick", later);
    emitter.emit("tick");
    emitter.emit("tick");
    expect(later).toHaveBeenCalledTimes(2);
  });

  it("is a base class JsSIP's own classes can extend and call `on` through", () => {
    class Session extends (EventEmitter as new () => Emitter) {
      end() {
        this.emit("ended", "bye");
      }
    }
    const session = new Session();
    const cause = vi.fn();
    expect(session.on("ended", cause)).toBe(session);
    session.end();
    expect(cause).toHaveBeenCalledWith("bye");
  });
});

describe("the debug shim", () => {
  it("is callable both ways JsSIP calls it", () => {
    expect(typeof createDebug("JsSIP")).toBe("function");
    expect(typeof createDebug.default("JsSIP:UA")).toBe("function");
  });

  it("is silent unless localStorage.debug names the namespace, and speaks when it does", () => {
    const store = new Map<string, string>();
    vi.stubGlobal("localStorage", {
      getItem: (name: string) => store.get(name) ?? null,
      setItem: (name: string, value: string) => store.set(name, value),
      removeItem: (name: string) => store.delete(name),
    });
    try {
      const lines: unknown[][] = [];
      const quiet = createDebug("JsSIP:UA");
      quiet.log = (...args: unknown[]) => lines.push(args);
      quiet("not shown");
      expect(lines).toEqual([]);

      store.set("debug", "JsSIP:*");
      const loud = createDebug("JsSIP:UA");
      loud.log = (...args: unknown[]) => lines.push(args);
      loud("shown");
      expect(lines).toEqual([["JsSIP:UA", "shown"]]);
      // The positive control above is what makes this mean something: a namespace the pattern does not
      // cover stays off while the one it does is on.
      const other = createDebug("Other:thing");
      other.log = (...args: unknown[]) => lines.push(args);
      other("not shown either");
      expect(lines).toHaveLength(1);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("works with no storage at all, as in a worker or a private window", () => {
    vi.stubGlobal("localStorage", undefined);
    try {
      expect(() => createDebug("JsSIP")("quiet")).not.toThrow();
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
