import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type DragEvent,
  type ReactNode,
} from "react";
import { toast } from "sonner";
import {
  experimental_useSidebarThreads as useSidebarThreads,
  experimental_useThreadStorageFiles as useThreadStorageFiles,
  useBbNavigate,
  useRpc,
  useSdk,
  type ExperimentalThreadTabProps,
} from "@get-bb/plugin-sdk/app";
import { Icon } from "@/components/ui/icon";
import { cn } from "@/lib/utils";
import type { DirectoryEntry, filesRpcContract } from "../../contract.js";
import { absolutePath, FileContextMenu } from "../file-menu.js";
import { Note } from "../tree/FilesPanel.js";
import { errorText, useFilesVersion, useWorkspace } from "../workspace.js";
import {
  ARTIFACTS_DIR,
  artifactKind,
  bytesToBase64,
  KIND_ICONS,
  KIND_LABELS,
  planImport,
} from "./model.js";

const SECTION_LABEL_CLASS = "px-1 text-2xs font-medium text-muted-foreground";
const OUTLINE_BUTTON_CLASS =
  "inline-flex h-6 shrink-0 items-center gap-1.5 rounded-md border border-input px-2 text-xs text-foreground outline-none hover:bg-state-hover focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-40";

export function ArtifactsPanel({
  threadId,
  environment,
}: ExperimentalThreadTabProps) {
  const { threads } = useSidebarThreads();
  const chats = useMemo(() => {
    const list = threads.filter(
      (thread) =>
        thread.id === threadId ||
        (environment !== null &&
          thread.environment?.id === environment.id &&
          !thread.isHidden),
    );
    return [...list].sort((left, right) => left.createdAt - right.createdAt);
  }, [environment, threadId, threads]);
  const listedChats = chats.some((chat) => chat.id === threadId)
    ? chats
    : [{ id: threadId, displayTitle: "This chat" }, ...chats];
  return (
    <div
      data-mx-files-artifacts
      className="flex h-full min-h-0 flex-col gap-3 overflow-y-auto bg-sidebar px-2 py-2 text-sm"
    >
      {environment === null ? null : (
        <WorkspaceArtifacts environmentId={environment.id} />
      )}
      {listedChats.map((chat) => (
        <ChatArtifacts
          key={chat.id}
          threadId={chat.id}
          title={chat.displayTitle}
        />
      ))}
    </div>
  );
}

function Card({
  name,
  detail,
  onOpen,
}: {
  name: string;
  detail: string;
  onOpen(): void;
}) {
  const kind = artifactKind(name);
  return (
    <button
      type="button"
      title={name}
      className="flex min-w-0 flex-col gap-1.5 rounded-md border border-border-hairline bg-background p-2 text-left outline-none hover:bg-state-hover focus-visible:ring-2 focus-visible:ring-ring"
      onClick={onOpen}
    >
      <Icon
        name={KIND_ICONS[kind]}
        aria-hidden="true"
        className="size-4 text-muted-foreground"
      />
      <span className="truncate text-xs text-foreground">{name}</span>
      <span className="sr-only">{`, ${KIND_LABELS[kind]}, ${detail}`}</span>
      <span
        aria-hidden="true"
        className="truncate text-2xs text-muted-foreground"
      >
        {detail}
      </span>
    </button>
  );
}

function Grid({ children }: { children: ReactNode }) {
  return <div className="grid grid-cols-2 gap-1.5">{children}</div>;
}

function ChatArtifacts({
  threadId,
  title,
}: {
  threadId: string;
  title: string;
}) {
  const state = useThreadStorageFiles(threadId);
  const navigate = useBbNavigate();
  if (state.status !== "ready" || state.files.length === 0) return null;
  return (
    <section aria-label={`Saved by ${title}`} className="flex flex-col gap-1.5">
      <h3 className={SECTION_LABEL_CLASS}>
        Saved by <span className="text-foreground">{title}</span>
      </h3>
      <Grid>
        {state.files.map((file) => (
          <Card
            key={file.path}
            name={file.name}
            detail={file.path === file.name ? "Chat storage" : file.path}
            onOpen={() => {
              navigate.experimental_openFilePreview({
                target: { kind: "thread-storage", threadId, path: file.path },
                location: null,
              });
            }}
          />
        ))}
      </Grid>
    </section>
  );
}

function WorkspaceArtifacts({ environmentId }: { environmentId: string }) {
  const workspace = useWorkspace(environmentId);
  const version = useFilesVersion(environmentId, workspace);
  const rpc = useRpc<typeof filesRpcContract>();
  const sdk = useSdk();
  const navigate = useBbNavigate();
  const picker = useRef<HTMLInputElement>(null);
  const [entries, setEntries] = useState<DirectoryEntry[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [tick, setTick] = useState(0);
  const [importing, setImporting] = useState(false);
  const [dragging, setDragging] = useState(false);
  const ready = workspace.status === "ready";

  useEffect(() => {
    if (!ready) return;
    let cancelled = false;
    rpc
      .call("listDirectory", { environmentId, path: ARTIFACTS_DIR })
      .then((result) => {
        if (cancelled) return;
        setEntries(result.entries.filter((entry) => !entry.directory));
        setError(null);
      })
      .catch((reason: unknown) => {
        if (!cancelled) setError(errorText(reason));
      });
    return () => {
      cancelled = true;
    };
  }, [environmentId, ready, rpc, tick, version]);

  if (workspace.status === "archived") {
    return (
      <Note>
        This workspace is archived, so files in its folder are gone. Files its
        chats saved are listed below.
      </Note>
    );
  }
  if (workspace.status !== "ready") return null;
  const { hostId, root } = workspace;

  const importFiles = async (files: readonly File[]) => {
    if (files.length === 0) return;
    const plan = planImport(
      files,
      new Set((entries ?? []).map((entry) => entry.name)),
    );
    setImporting(true);
    let added = 0;
    try {
      for (const { file, name } of plan.accepted) {
        const content = bytesToBase64(new Uint8Array(await file.arrayBuffer()));
        await sdk.files.write({
          hostId,
          rootPath: root,
          path: absolutePath(root, `${ARTIFACTS_DIR}/${name}`),
          content,
          contentEncoding: "base64",
          createParents: true,
        });
        added += 1;
      }
    } catch (reason) {
      toast.error(`Could not import: ${errorText(reason)}`);
    } finally {
      setImporting(false);
      setTick((value) => value + 1);
    }
    if (added > 0)
      toast.success(
        added === 1 ? "Imported 1 file." : `Imported ${added} files.`,
      );
    for (const skipped of plan.skipped)
      toast.error(`Skipped ${skipped.name}: ${skipped.reason}.`);
  };

  const onDrop = (event: DragEvent<HTMLElement>) => {
    event.preventDefault();
    setDragging(false);
    void importFiles(Array.from(event.dataTransfer.files));
  };

  return (
    <section
      aria-label="Workspace artifacts"
      data-mx-files-artifacts-drop
      className={cn(
        "flex flex-col gap-1.5 rounded-md p-1",
        dragging && "bg-state-hover ring-2 ring-ring",
      )}
      onDragOver={(event) => {
        if (!event.dataTransfer.types.includes("Files")) return;
        event.preventDefault();
        setDragging(true);
      }}
      onDragLeave={() => setDragging(false)}
      onDrop={onDrop}
    >
      <div className="flex items-center gap-2">
        <h3 className={SECTION_LABEL_CLASS}>
          In the workspace{" "}
          <code className="font-mono text-subtle-foreground">
            {ARTIFACTS_DIR}
          </code>
        </h3>
        <span className="flex-1" />
        <button
          type="button"
          className={OUTLINE_BUTTON_CLASS}
          disabled={importing}
          onClick={() => picker.current?.click()}
        >
          <Icon name="Plus" aria-hidden="true" className="size-3.5" />
          {importing ? "Importing…" : "Import"}
        </button>
        <input
          ref={picker}
          type="file"
          multiple
          hidden
          aria-label="Import files"
          onChange={(event) => {
            const files = Array.from(event.target.files ?? []);
            event.target.value = "";
            void importFiles(files);
          }}
        />
      </div>
      {error !== null ? (
        <p className="px-1 text-xs text-destructive-text">{error}</p>
      ) : entries === null ? null : entries.length === 0 ? (
        <p className="px-1 text-xs leading-relaxed text-muted-foreground">
          Nothing here yet. Drop files here or use Import to add them; agents
          can save files to this folder too.
        </p>
      ) : (
        <Grid>
          {entries.map((entry) => {
            const path = `${ARTIFACTS_DIR}/${entry.name}`;
            return (
              <FileContextMenu
                key={entry.name}
                target={{ environmentId, root, path, directory: false }}
              >
                <span className="contents">
                  <Card
                    name={entry.name}
                    detail="Workspace"
                    onOpen={() => {
                      navigate.experimental_openFilePreview({
                        target: { kind: "workspace", environmentId, path },
                        location: null,
                      });
                    }}
                  />
                </span>
              </FileContextMenu>
            );
          })}
        </Grid>
      )}
    </section>
  );
}
