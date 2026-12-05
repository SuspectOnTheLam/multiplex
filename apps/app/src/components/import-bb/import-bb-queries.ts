import { useMutation, useQuery } from "@tanstack/react-query";
import type {
  MultiplexImportBbRequest,
  MultiplexImportBbResult,
  MultiplexImportBbStatus,
} from "@bb/server-contract";
import { request, requestOptions } from "@/lib/api";
import { apiClient } from "@/lib/api-server";
import { BRAND } from "@bb/config/brand";

export const IMPORT_BB_STATUS_QUERY_KEY = ["multiplex", "import-bb"] as const;

export function fetchImportBbStatus(
  signal?: AbortSignal,
): Promise<MultiplexImportBbStatus> {
  return request<MultiplexImportBbStatus>(
    apiClient.multiplex["import-bb"].$get(undefined, requestOptions(signal)),
  );
}

export function postImportBb(
  body: MultiplexImportBbRequest,
): Promise<MultiplexImportBbResult> {
  return request<MultiplexImportBbResult>(
    apiClient.multiplex["import-bb"].$post({ json: body }),
  );
}

export function shouldOfferImportBb(
  status: MultiplexImportBbStatus | undefined,
): status is MultiplexImportBbStatus {
  return status !== undefined && status.available && !status.alreadyImported;
}

export function importBbNeedsOverwrite(
  result: MultiplexImportBbResult,
): boolean {
  return !result.ok && /\boverwrite\b/u.test(result.error ?? "");
}

export function useImportBbStatus({
  enabled = true,
}: { enabled?: boolean } = {}) {
  return useQuery({
    queryKey: IMPORT_BB_STATUS_QUERY_KEY,
    queryFn: ({ signal }) => fetchImportBbStatus(signal),
    enabled,
    retry: false,
    staleTime: 60_000,
  });
}

export function useImportBb() {
  return useMutation({
    meta: {
      errorMessage: `Couldn't import data from ${BRAND.upstream.productName}.`,
    },
    mutationFn: (body: MultiplexImportBbRequest) => postImportBb(body),
  });
}
