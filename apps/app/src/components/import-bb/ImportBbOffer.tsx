import { BRAND } from "@bb/config/brand";
import { formatServerDataSize } from "@bb/domain";
import type {
  MultiplexImportBbResult,
  MultiplexImportBbStatus,
} from "@bb/server-contract";
import { Button } from "@bb/shared-ui/button";
import { cn } from "@bb/shared-ui/lib/utils";
import {
  SettingsSection,
  SettingsWithControl,
} from "@bb/shared-ui/settings-section";
import {
  importBbNeedsOverwrite,
  shouldOfferImportBb,
  useImportBb,
  useImportBbStatus,
} from "./import-bb-queries";

const BB = BRAND.upstream.productName;
export const IMPORT_BB_TITLE = `Import from ${BB}`;

export function describeImportBbOffer(status: MultiplexImportBbStatus): string {
  const source =
    status.bbDataDir === null
      ? `${BB}'s data folder`
      : `${status.bbDataDir}, ${formatServerDataSize(status.sizeBytes)}`;
  return `Copy your projects, threads, settings and installed plugins from ${BB} (${source}) into ${BRAND.productName}. ${BB}'s own data stays as it is.`;
}

export function describeImportBbResult(
  result: MultiplexImportBbResult,
): string {
  if (!result.ok) {
    return result.error ?? `Couldn't import data from ${BB}.`;
  }
  return result.restartRequired === true
    ? `Imported from ${BB}. Quit ${BRAND.productName} and open it again to finish.`
    : `Imported from ${BB}.`;
}

interface ImportBbOfferViewProps {
  status: MultiplexImportBbStatus;
  result: MultiplexImportBbResult | null;
  pending: boolean;
  onImport: (overwrite: boolean) => void;
}

function ImportBbAction({
  result,
  pending,
  onImport,
}: Omit<ImportBbOfferViewProps, "status">) {
  if (result?.ok === true) {
    return null;
  }
  const overwrite = result !== null && importBbNeedsOverwrite(result);
  return (
    <Button
      type="button"
      variant="outline"
      size="sm"
      disabled={pending}
      onClick={() => onImport(overwrite)}
    >
      {pending
        ? "Importing…"
        : overwrite
          ? `Replace with ${BB}'s data`
          : "Import"}
    </Button>
  );
}

export function ImportBbOnboardingCard(props: ImportBbOfferViewProps) {
  return (
    <section
      aria-label={IMPORT_BB_TITLE}
      data-testid="import-bb-offer"
      className="flex items-start gap-3 rounded-lg border border-border bg-card px-3 py-3"
    >
      <div className="min-w-0 flex-1 space-y-1">
        <p className="text-sm font-medium">{IMPORT_BB_TITLE}</p>
        <p className="text-xs text-muted-foreground">
          {describeImportBbOffer(props.status)}
        </p>
        {props.result === null ? null : (
          <p
            role="status"
            className={cn(
              "text-xs",
              props.result.ok ? "text-foreground" : "text-destructive",
            )}
          >
            {describeImportBbResult(props.result)}
          </p>
        )}
      </div>
      <ImportBbAction {...props} />
    </section>
  );
}

export function ImportBbSettingsContent(props: ImportBbOfferViewProps) {
  return (
    <SettingsSection title="Data">
      <SettingsWithControl
        controlPlacement="trailing"
        label={IMPORT_BB_TITLE}
        {...(props.result?.ok === true ? { labelBadge: "Imported" } : {})}
        description={
          props.result === null
            ? describeImportBbOffer(props.status)
            : describeImportBbResult(props.result)
        }
      >
        <ImportBbAction {...props} />
      </SettingsWithControl>
    </SettingsSection>
  );
}

function useImportBbOffer() {
  const statusQuery = useImportBbStatus();
  const importBb = useImportBb();
  const result = importBb.data ?? null;
  const status =
    shouldOfferImportBb(statusQuery.data) || result !== null
      ? (statusQuery.data ?? null)
      : null;
  return {
    status,
    result,
    pending: importBb.isPending,
    onImport: (overwrite: boolean) =>
      importBb.mutate(overwrite ? { overwrite: true } : {}, {
        onSettled: () => {
          void statusQuery.refetch();
        },
      }),
  };
}

export function ImportBbOnboardingOffer() {
  const { status, ...rest } = useImportBbOffer();
  return status === null ? null : (
    <ImportBbOnboardingCard status={status} {...rest} />
  );
}

export function ImportBbSettingsSection() {
  const { status, ...rest } = useImportBbOffer();
  return status === null ? null : (
    <ImportBbSettingsContent status={status} {...rest} />
  );
}
