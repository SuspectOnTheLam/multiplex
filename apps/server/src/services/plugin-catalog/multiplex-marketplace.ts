import { BRAND } from "@bb/config/brand";
import type { MarketplaceManifestV2 } from "./marketplace-manifest.js";

export const MULTIPLEX_MARKETPLACE_NAME = "multiplex-official";

export const MULTIPLEX_MARKETPLACE_URL = `${BRAND.apiBaseUrl}/marketplace/v2/${MULTIPLEX_MARKETPLACE_NAME}.json`;

export const BUNDLED_MULTIPLEX_MARKETPLACE: MarketplaceManifestV2 = {
  schemaVersion: 2,
  name: MULTIPLEX_MARKETPLACE_NAME,
  displayName: `${BRAND.productName} Official`,
  description: `Plugins published by the ${BRAND.productName} team.`,
  plugins: [],
};
