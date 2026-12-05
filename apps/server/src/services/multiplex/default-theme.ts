import { BRAND } from "@bb/config/brand";
import {
  getStoredFaviconColor,
  setStoredAppearance,
  type DbConnection,
} from "@bb/db";

export function selectDefaultThemeForNewInstall(args: {
  db: DbConnection;
  databaseExisted: boolean;
}): boolean {
  if (args.databaseExisted) return false;
  setStoredAppearance(args.db, {
    themeId: BRAND.defaultThemeId,
    faviconColor: getStoredFaviconColor(args.db),
  });
  return true;
}
