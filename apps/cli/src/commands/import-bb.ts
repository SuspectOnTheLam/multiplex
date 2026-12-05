import type { Command } from "commander";
import { BRAND } from "@bb/config/brand";
import type {
  MultiplexImportBbResult,
  MultiplexImportBbStatus,
} from "@bb/server-contract";
import { action } from "../action.js";
import { createCliApiClient } from "../client.js";
import { outputJson, reportCommandResult } from "../command-result.js";

interface ImportBbOptions {
  json?: boolean;
  overwrite?: boolean;
  status?: boolean;
}

function formatBytes(bytes: number): string {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value.toFixed(unit === 0 ? 0 : 1)} ${units[unit]}`;
}

async function readErrorMessage(response: Response): Promise<string> {
  const text = await response.text().catch(() => "");
  try {
    const body = JSON.parse(text) as { error?: { message?: string } };
    if (typeof body.error?.message === "string") return body.error.message;
  } catch {
    // Not JSON; fall through.
  }
  return text.length > 0
    ? text
    : `The ${BRAND.productName} server answered ${String(response.status)}.`;
}

export function describeImportBbStatus(
  status: MultiplexImportBbStatus,
): string {
  if (status.pendingRestart === true) {
    return `bb data is copied and waiting: restart ${BRAND.productName} to finish importing.`;
  }
  if (!status.available) {
    return status.bbDataDir === null
      ? "No bb data directory was found on this computer."
      : `${status.bbDataDir} has no bb server data to import.`;
  }
  const already = status.alreadyImported
    ? " It was imported before; pass --overwrite to import it again."
    : "";
  return `bb data at ${status.bbDataDir ?? "?"} (${formatBytes(status.sizeBytes)}) can be imported.${already}`;
}

export function describeImportBbResult(
  result: MultiplexImportBbResult,
): string[] {
  if (!result.ok) {
    return [];
  }
  const lines = [
    `Copied ${String(result.copied.length)} item${result.copied.length === 1 ? "" : "s"} from bb; bb's data was not changed.`,
  ];
  if (result.skipped.length > 0) {
    lines.push(`Left out: ${result.skipped.join(", ")}`);
  }
  lines.push(
    `Restart ${BRAND.productName} to finish importing. ${BRAND.productName} connect and ${BRAND.productName} account stay off until you run \`${BRAND.cliName} server allow-connect\`.`,
  );
  return lines;
}

export function registerImportBbCommand(
  program: Command,
  getUrl: () => string,
): void {
  program
    .command("import-bb")
    .description(
      `Copy your bb data (~/.bb: database, settings, installed plugins) into ${BRAND.productName}. bb's data is never changed.`,
    )
    .option(
      "--overwrite",
      `Replace ${BRAND.productName} data that already exists, or an earlier import (the replaced data is kept)`,
    )
    .option("--status", "Only show whether bb data can be imported")
    .option("--json", "Print machine-readable JSON output")
    .action(
      action(async (opts: ImportBbOptions) => {
        const client = createCliApiClient(getUrl());
        if (opts.status === true) {
          const response = await client.multiplex["import-bb"].$get();
          if (!response.ok) throw new Error(await readErrorMessage(response));
          const status = await response.json();
          if (outputJson(opts, status)) return;
          console.log(describeImportBbStatus(status));
          return;
        }
        const response = await client.multiplex["import-bb"].$post({
          json: { overwrite: opts.overwrite === true },
        });
        if (!response.ok) throw new Error(await readErrorMessage(response));
        const result: MultiplexImportBbResult = await response.json();
        reportCommandResult(opts, result, {
          text: describeImportBbResult(result),
          failure: result.ok
            ? null
            : {
                code: "import_bb_failed",
                hint: null,
                message: result.error ?? "Could not import bb data.",
              },
        });
      }),
    );
}
