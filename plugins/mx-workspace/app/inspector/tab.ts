export const WORKSPACE_TAB_ID = "workspace";

export const WORKSPACE_TAB_REFERENCE = {
  id: WORKSPACE_TAB_ID,
  context: { kind: "thread" },
  availability: "fixed",
} as const;
