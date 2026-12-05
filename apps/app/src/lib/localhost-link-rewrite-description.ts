import { rewriteLocalhostLinkHref } from "@bb/client-core";
import { BRAND } from "@bb/config/brand";

const EXAMPLE_HREF = "http://localhost:3000/";

export function localhostLinkRewriteDescription(
  currentHostname: string | undefined,
): string | null {
  if (currentHostname === undefined) {
    return null;
  }

  const rewrittenHref = rewriteLocalhostLinkHref({
    currentHostname,
    enabled: true,
    href: EXAMPLE_HREF,
  });
  if (rewrittenHref === EXAMPLE_HREF) {
    return null;
  }

  return `When enabled, localhost URLs are rewritten to use the same host or IP address you use to open ${BRAND.productName}. For example: ${EXAMPLE_HREF} → ${rewrittenHref}`;
}
