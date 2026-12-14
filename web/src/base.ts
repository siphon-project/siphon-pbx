// Where the app is served from. A deployment behind a proxy that gives it a path (`/pbx/`) has the server write
// that path into the page as its `<base>`, so `document.baseURI` is the one place it is read from. Everything
// the app writes as a root path (`/api/v1/...`, `/flows/3`) is put under it here, and a path read back from the
// address bar has it taken off, so the pages and the router still see root paths. With no base, `/`, both are
// the identity.

/** The path of `baseURI`, ending in `/`: `/pbx/` for `https://example.com/pbx/`, `/` for a page at the root. */
export function baseOf(baseURI: string): string {
  let path: string;
  try {
    path = new URL(baseURI, "http://base.invalid").pathname;
  } catch {
    return "/";
  }
  return path.endsWith("/") ? path : `${path}/`;
}

/** The base of this page: `/` where there is no document (a test, a worker). */
export function currentBase(): string {
  return typeof document === "undefined" ? "/" : baseOf(document.baseURI);
}

/** `path` (`/api/v1/status`, `/flows/3?x=1`) under `base`. An address that is not a root path is left alone. */
export function appUrl(path: string, base: string = currentBase()): string {
  if (!path.startsWith("/") || path.startsWith("//")) return path;
  return base === "/" ? path : `${base}${path.slice(1)}`;
}

/** `pathname` as the app routes it: the base taken off, so `/pbx/flows/3` under `/pbx/` is `/flows/3`. */
export function appPath(pathname: string, base: string = currentBase()): string {
  if (base === "/") return pathname;
  if (pathname === base.slice(0, -1)) return "/";
  return pathname.startsWith(base) ? `/${pathname.slice(base.length)}` : pathname;
}
