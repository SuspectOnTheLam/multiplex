import { countThreads, listPublicProjects } from "@bb/db";
import {
  publicApiRoutes,
  typedRoutes,
  type PublicApiSchema,
} from "@bb/server-contract";
import type { Hono } from "hono";
import { ApiError } from "../errors.js";
import { isMachineRequest } from "../request-access.js";
import {
  readBbImportStatus,
  resolveBbImportSourceDir,
  stageBbImport,
} from "../services/multiplex/import-bb.js";
import type { AppDeps } from "../types.js";

// Multiplex-only routes (/api/v1/multiplex/*). Kept in their own file so
// upstream merges of the bb routes never conflict with them.

// Every database has the built-in "personal" project, so only threads and
// projects the person added count as data an import would replace.
function hasExistingData(deps: Pick<AppDeps, "db">): boolean {
  return (
    listPublicProjects(deps.db).length > 0 ||
    countThreads(deps.db, { includeArchived: true, includeHidden: true })
      .total > 0
  );
}

export function registerMultiplexRoutes(
  app: Hono,
  deps: Pick<AppDeps, "config" | "db">,
): void {
  const { get, post } = typedRoutes<PublicApiSchema>(app, {
    onValidationError: (message) =>
      new ApiError(400, "invalid_request", message),
  });
  const routes = publicApiRoutes.multiplex;
  const paths = () => ({
    dataDir: deps.config.dataDir,
    sourceDir: resolveBbImportSourceDir({ env: process.env }),
  });

  get(routes.importBbStatus, async (context) =>
    context.json(await readBbImportStatus(paths())),
  );

  post(routes.importBb, async (context, body) => {
    if (isMachineRequest(context)) {
      throw new ApiError(
        403,
        "forbidden",
        "Machine credentials cannot import bb data on the server's computer",
      );
    }
    return context.json(
      await stageBbImport({
        ...paths(),
        overwrite: body.overwrite === true,
        hasExistingData: () => hasExistingData(deps),
        now: Date.now(),
      }),
    );
  });
}
