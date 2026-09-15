// A QR code drawn as SVG from its modules, inside the quiet zone, with edges kept crisp so modules do not blur
// into each other at a fractional scale.

import { darkModulesPath, type QrCode, QUIET_ZONE } from "../qr";

export function QrCodeImage({ code, label }: { code: QrCode; label: string }) {
  const side = code.modules.length + 2 * QUIET_ZONE;
  return (
    <svg className="qr-code" viewBox={`0 0 ${side} ${side}`} role="img" aria-label={label} shapeRendering="crispEdges">
      <rect className="qr-light" width={side} height={side} />
      <path className="qr-dark" d={darkModulesPath(code.modules)} />
    </svg>
  );
}
