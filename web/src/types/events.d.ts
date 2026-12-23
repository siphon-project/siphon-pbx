// Types for the `events` package, which jssip bundles as its EventEmitter. From 3.14 jssip declares its
// classes as `EventEmitter<EventMap>` (for example `UA extends EventEmitter<UAEventMap>`), a generic only
// @types/node provides. This app runs in the browser and does not take @types/node for one class, so the
// generic is declared here, covering the methods the browser phone calls. An event map entry is the tuple
// of that event's listener arguments; with no map, any name and any arguments are accepted.
declare module 'events' {
  type DefaultEventMap = [never];
  type EventMap<T> = Record<keyof T, unknown[]> | DefaultEventMap;
  type EventName<K, T> = T extends DefaultEventMap ? string | symbol : K | keyof T;
  type Listener<K, T> = T extends DefaultEventMap
    ? (...args: any[]) => void
    : K extends keyof T
      ? T[K] extends unknown[]
        ? (...args: T[K]) => void
        : never
      : never;
  type Arguments<K, T> = T extends DefaultEventMap ? any[] : K extends keyof T ? T[K] : never;

  export class EventEmitter<T extends EventMap<T> = DefaultEventMap> {
    on<K>(eventName: EventName<K, T>, listener: Listener<K, T>): this;
    addListener<K>(eventName: EventName<K, T>, listener: Listener<K, T>): this;
    once<K>(eventName: EventName<K, T>, listener: Listener<K, T>): this;
    off<K>(eventName: EventName<K, T>, listener: Listener<K, T>): this;
    removeListener<K>(eventName: EventName<K, T>, listener: Listener<K, T>): this;
    removeAllListeners(eventName?: EventName<unknown, T>): this;
    emit<K>(eventName: EventName<K, T>, ...args: Arguments<K, T>): boolean;
    listenerCount<K>(eventName: EventName<K, T>): number;
    setMaxListeners(count: number): this;
  }
}
