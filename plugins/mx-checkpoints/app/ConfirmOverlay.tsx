import { useState } from "react";
import { toast } from "sonner";
import {
  useBbNavigate,
  useRpc,
  type PluginRpcClient,
} from "@get-bb/plugin-sdk/app";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { buttonVariants } from "@/components/ui/button";
import type { checkpointsRpcContract } from "../contract.js";
import {
  clearConfirm,
  useConfirmRequest,
  type ConfirmOperation,
} from "./confirm.js";

type Rpc = PluginRpcClient<typeof checkpointsRpcContract>;

async function perform(
  rpc: Rpc,
  operation: ConfirmOperation,
): Promise<string | null> {
  switch (operation.method) {
    case "restore":
      await rpc.call("restore", operation.input);
      return null;
    case "undoRestore":
      await rpc.call("undoRestore", operation.input);
      return null;
    case "rollbackChat":
      return (await rpc.call("rollbackChat", operation.input)).threadId;
    case "forkToWorkspace":
      return (await rpc.call("forkToWorkspace", operation.input)).threadId;
    case "spotlightStart":
      await rpc.call("spotlightStart", operation.input);
      return null;
    case "spotlightStop":
      await rpc.call("spotlightStop", operation.input);
      return null;
  }
}

export function ConfirmOverlay() {
  const request = useConfirmRequest();
  const rpc = useRpc<typeof checkpointsRpcContract>();
  const navigate = useBbNavigate();
  const [busy, setBusy] = useState(false);

  async function run() {
    if (request === null || busy) return;
    setBusy(true);
    try {
      const threadId = await perform(rpc, request.operation);
      clearConfirm();
      toast.success(request.success);
      if (threadId !== null) navigate.toThread(threadId);
    } catch (error) {
      toast.error(
        error instanceof Error ? error.message : "Something went wrong.",
      );
    } finally {
      setBusy(false);
    }
  }

  return (
    <AlertDialog
      open={request !== null}
      onOpenChange={(open) => {
        if (!open && !busy) clearConfirm();
      }}
    >
      <AlertDialogContent data-mx-checkpoints-confirm="">
        <AlertDialogHeader>
          <AlertDialogTitle>{request?.title ?? ""}</AlertDialogTitle>
          <AlertDialogDescription>
            {request?.description ?? ""}
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel disabled={busy}>Cancel</AlertDialogCancel>
          <AlertDialogAction
            disabled={busy}
            className={
              request?.destructive === true
                ? buttonVariants({ variant: "destructive" })
                : undefined
            }
            onClick={(event) => {
              event.preventDefault();
              void run();
            }}
          >
            {busy ? "Working…" : (request?.confirmLabel ?? "Continue")}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
