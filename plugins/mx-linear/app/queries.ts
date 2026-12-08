import {
  experimental_useRpcMutation as useRpcMutation,
  experimental_useRpcQuery as useRpcQuery,
} from "@get-bb/plugin-sdk/app";
import {
  linearRpcContract,
  type ConnectionStatus,
  type IssueScope,
  type IssueSummary,
  type ThreadLink,
} from "../contract.js";

export function useLinearStatus(): {
  status: ConnectionStatus | null;
  isLoading: boolean;
  error: string | null;
} {
  const query = useRpcQuery({
    contract: linearRpcContract,
    method: "status",
    input: null,
  });
  return {
    status: query.data ?? null,
    isLoading: query.isLoading,
    error: query.error?.message ?? null,
  };
}

export function useIssueList(args: {
  scope: IssueScope;
  query: string;
  enabled: boolean;
}): {
  issues: readonly IssueSummary[];
  isLoading: boolean;
  isFetching: boolean;
  error: string | null;
  refetch(): Promise<void>;
} {
  const text = args.query.trim();
  const query = useRpcQuery({
    contract: linearRpcContract,
    method: "issues",
    input:
      text.length > 0
        ? { scope: args.scope, query: text }
        : { scope: args.scope },
    enabled: args.enabled,
  });
  return {
    issues: query.data?.issues ?? [],
    isLoading: query.isLoading,
    isFetching: query.isFetching,
    error: query.error?.message ?? null,
    refetch: query.refetch,
  };
}

export function useIssueDetail(id: string | null) {
  return useRpcQuery({
    contract: linearRpcContract,
    method: "issue",
    input: { id: id ?? "" },
    enabled: id !== null,
  });
}

export function useThreadIssue(
  threadId: string,
  enabled = true,
): ThreadLink | null {
  const query = useRpcQuery({
    contract: linearRpcContract,
    method: "threadIssue",
    input: { threadId },
    enabled,
  });
  return query.data?.link ?? null;
}

export function useIssueLinks(
  enabled: boolean,
): Readonly<Record<string, readonly string[]>> {
  const query = useRpcQuery({
    contract: linearRpcContract,
    method: "links",
    input: null,
    enabled,
  });
  return query.data?.links ?? {};
}

export function useLinearMutation<
  Method extends
    | "connect"
    | "test"
    | "disconnect"
    | "startWorkspace"
    | "linkThread"
    | "unlinkThread"
    | "linkBack",
>(method: Method) {
  return useRpcMutation({ contract: linearRpcContract, method });
}
