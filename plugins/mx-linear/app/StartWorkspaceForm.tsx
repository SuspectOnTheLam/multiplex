import { useState, type FormEvent } from "react";
import {
  experimental_useSidebarThreads as useSidebarThreads,
  useBbContext,
  useBbNavigate,
  useSettings,
} from "@get-bb/plugin-sdk/app";
import { Button } from "@/components/ui/button";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";
import { useLinearMutation } from "./queries.js";

export function branchSlug(title: string): string {
  return title
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/gu, "-")
    .replace(/-{2,}/gu, "-")
    .replace(/^-+|-+$/gu, "")
    .slice(0, 48)
    .replace(/-+$/u, "");
}

function useDefaultProjectId(projectIds: readonly string[]): string {
  const settings = useSettings();
  const context = useBbContext();
  const configured = settings.values?.defaultProject;
  if (typeof configured === "string" && projectIds.includes(configured)) {
    return configured;
  }
  if (context.projectId !== null && projectIds.includes(context.projectId)) {
    return context.projectId;
  }
  return projectIds[0] ?? "";
}

export function StartWorkspaceForm({
  identifier,
  workspaceTitle,
  initialPrompt,
  onCancel,
}: {
  identifier: string;
  workspaceTitle: string;
  initialPrompt: string;
  onCancel(): void;
}) {
  const { projects, status } = useSidebarThreads();
  const navigate = useBbNavigate();
  const start = useLinearMutation("startWorkspace");
  const projectIds = projects.map((project) => project.id);
  const fallbackProject = useDefaultProjectId(projectIds);
  const [chosenProject, setChosenProject] = useState<string | null>(null);
  const projectId =
    chosenProject !== null && projectIds.includes(chosenProject)
      ? chosenProject
      : fallbackProject;
  const [prompt, setPrompt] = useState(initialPrompt);
  const [error, setError] = useState<string | null>(null);

  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (projectId === "" || start.isPending) return;
    setError(null);
    start.mutate({ issueId: identifier, projectId, prompt }).then(
      ({ threadId }) => navigate.toThread(threadId),
      (failure: unknown) =>
        setError(failure instanceof Error ? failure.message : String(failure)),
    );
  };

  return (
    <form
      aria-label={`Start a workspace for ${identifier}`}
      className="flex flex-col gap-3 rounded-md border border-border p-3"
      onSubmit={submit}
    >
      <div className="flex flex-col gap-1">
        <span className="text-xs font-medium text-muted-foreground">
          Project
        </span>
        {projects.length === 0 ? (
          <p className="text-xs text-muted-foreground">
            {status === "loading"
              ? "Loading projects…"
              : "Add a project first; workspaces start inside a project."}
          </p>
        ) : (
          <Select value={projectId} onValueChange={setChosenProject}>
            <SelectTrigger aria-label="Project" className="h-8 w-full text-sm">
              <SelectValue placeholder="Choose a project" />
            </SelectTrigger>
            <SelectContent>
              {projects.map((project) => (
                <SelectItem key={project.id} value={project.id}>
                  {project.name}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        )}
      </div>
      <label className="flex flex-col gap-1">
        <span className="text-xs font-medium text-muted-foreground">
          First message
        </span>
        <Textarea
          value={prompt}
          onChange={(event) => setPrompt(event.target.value)}
          rows={8}
          className="text-sm"
        />
      </label>
      <p className="text-xs text-muted-foreground">
        The branch name starts with{" "}
        <code className="font-mono text-foreground">
          {branchSlug(workspaceTitle)}
        </code>
        , so Linear can match it to {identifier}.
      </p>
      {error !== null ? (
        <p role="alert" className="text-xs text-destructive-text">
          {error}
        </p>
      ) : null}
      <div className="flex items-center justify-end gap-2">
        <Button type="button" size="sm" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button
          type="submit"
          size="sm"
          disabled={projectId === "" || prompt.trim() === "" || start.isPending}
        >
          {start.isPending ? "Starting…" : "Start workspace"}
        </Button>
      </div>
    </form>
  );
}
