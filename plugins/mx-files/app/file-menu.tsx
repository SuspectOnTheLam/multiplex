import type { ReactNode } from "react";
import { toast } from "sonner";
import {
  experimental_copyToClipboard as copyToClipboard,
  experimental_useActiveComposer as useActiveComposer,
  useBbNavigate,
} from "@get-bb/plugin-sdk/app";
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuTrigger,
} from "@/components/ui/context-menu";
import {
  ActionMenuItem,
  ActionMenuSeparator,
} from "@/components/ui/action-menu-items";

export interface FileMenuTarget {
  environmentId: string;
  root: string;
  path: string;
  directory: boolean;
}

export function absolutePath(root: string, path: string): string {
  const windows = /^[A-Za-z]:[\\/]|^\\\\/u.test(root);
  const separator = windows ? "\\" : "/";
  const base = root.replace(windows ? /[\\/]+$/u : /\/+$/u, "");
  if (path === "") return /^(?:[A-Za-z]:)?$/u.test(base) ? root : base;
  return `${base}${separator}${windows ? path.replace(/\//gu, "\\") : path}`;
}

export function baseName(path: string): string {
  const slash = path.lastIndexOf("/");
  return slash === -1 ? path : path.slice(slash + 1);
}

export function useFileActions() {
  const navigate = useBbNavigate();
  const composer = useActiveComposer();
  return {
    open(environmentId: string, path: string, line?: number, column?: number) {
      const opened = navigate.experimental_openFilePreview({
        target: { kind: "workspace", environmentId, path },
        location:
          line === undefined
            ? null
            : { kind: "line", line, column: column ?? null },
      });
      if (!opened) toast.error(`Could not open ${path}.`);
    },
    openExternally(environmentId: string, path: string) {
      const opened = navigate.experimental_openFileExternally({
        target: { kind: "workspace", environmentId, path },
        location: null,
      });
      if (!opened) toast.error(`Could not open ${path} in your editor.`);
    },
    canMention: composer !== null,
    mention(path: string, directory: boolean) {
      if (composer === null) return;
      try {
        composer.insert(
          [
            {
              kind: "path",
              path,
              source: "workspace",
              entryKind: directory ? "directory" : "file",
              label: baseName(path),
              from: 0,
              to: 0,
            },
            " ",
          ],
          { at: "end" },
        );
        composer.focus();
      } catch (error) {
        toast.error(
          error instanceof Error
            ? error.message
            : "Could not add it to the chat.",
        );
      }
    },
    async copy(text: string) {
      if (!(await copyToClipboard({ text }))) toast.error("Could not copy.");
    },
  };
}

export function FileContextMenu({
  target,
  onToggle,
  children,
}: {
  target: FileMenuTarget;
  onToggle?: () => void;
  children: ReactNode;
}) {
  const actions = useFileActions();
  const { environmentId, root, path, directory } = target;
  return (
    <ContextMenu>
      <ContextMenuTrigger asChild>{children}</ContextMenuTrigger>
      <ContextMenuContent aria-label={`${baseName(path)} actions`}>
        {directory ? (
          onToggle === undefined ? null : (
            <ActionMenuItem
              surface="context"
              icon="FolderOpen"
              onSelect={onToggle}
            >
              Expand or collapse
            </ActionMenuItem>
          )
        ) : (
          <>
            <ActionMenuItem
              surface="context"
              icon="File"
              onSelect={() => actions.open(environmentId, path)}
            >
              Open
            </ActionMenuItem>
            <ActionMenuItem
              surface="context"
              icon="ExternalLink"
              onSelect={() => actions.openExternally(environmentId, path)}
            >
              Open in editor
            </ActionMenuItem>
          </>
        )}
        <ActionMenuItem
          surface="context"
          icon="MessageSquarePlus"
          disabled={!actions.canMention}
          onSelect={() => actions.mention(path, directory)}
        >
          Add to chat
        </ActionMenuItem>
        <ActionMenuSeparator surface="context" />
        <ActionMenuItem
          surface="context"
          icon="Copy"
          onSelect={() => void actions.copy(path)}
        >
          Copy relative path
        </ActionMenuItem>
        <ActionMenuItem
          surface="context"
          icon="Copy"
          onSelect={() => void actions.copy(absolutePath(root, path))}
        >
          Copy path
        </ActionMenuItem>
      </ContextMenuContent>
    </ContextMenu>
  );
}
