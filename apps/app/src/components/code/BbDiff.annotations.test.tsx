// @vitest-environment jsdom
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type {
  ExperimentalDiffAnnotationSource,
  ExperimentalDiffLineActionInput,
  ExperimentalDiffLineAnnotation,
  ExperimentalDiffLineAnnotationProps,
  ExperimentalDiffLineAnnotationsInput,
} from "@get-bb/plugin-sdk";
import { parseGitDiffFiles } from "@bb/shared-ui/git-diff/parsing";
import { resetAllCrashedPluginSlotsForTest } from "@/components/plugin/PluginSlotMount";
import {
  removePluginSlotRegistrations,
  setPluginSlotRegistrations,
} from "@/lib/plugin-slots";
import { makePluginRegistrationSet } from "@/test/fixtures/plugins";
import BbDiff from "./BbDiff";
import { toDiffLineActionInput } from "./diff-line-annotations";

interface DrawnAnnotation {
  side: "deletions" | "additions";
  lineNumber: number;
  metadata: unknown;
}

interface RenderedOptions {
  enableGutterUtility: boolean;
  enableLineSelection: boolean;
  onGutterUtilityClick?: (range: {
    start: number;
    end: number;
    side?: "deletions" | "additions";
  }) => void;
}

const pierre = vi.hoisted(() => ({
  lastOptions: null as RenderedOptions | null,
  lastAnnotations: [] as DrawnAnnotation[],
  renderAnnotation: null as ((annotation: DrawnAnnotation) => unknown) | null,
}));

vi.mock("@pierre/diffs/react", async () => {
  const React = await import("react");
  return {
    FileDiff: ({
      options,
      lineAnnotations,
      renderAnnotation,
    }: {
      options: RenderedOptions;
      lineAnnotations?: DrawnAnnotation[];
      renderAnnotation?: (annotation: DrawnAnnotation) => ReactNode;
    }) => {
      pierre.lastOptions = options;
      pierre.lastAnnotations = lineAnnotations ?? [];
      pierre.renderAnnotation = renderAnnotation ?? null;
      return React.createElement(
        "div",
        { "data-testid": "pierre-file-diff" },
        (lineAnnotations ?? []).map((annotation, index) =>
          React.createElement(
            "div",
            { key: index, "data-testid": "annotation-row" },
            renderAnnotation?.(annotation),
          ),
        ),
      );
    },
  };
});

const PATCH = [
  "diff --git a/src/app.ts b/src/app.ts",
  "--- a/src/app.ts",
  "+++ b/src/app.ts",
  "@@ -1,3 +1,3 @@",
  " const a = 1;",
  "-const b = 2;",
  "+const b = 3;",
  " const c = 4;",
  "",
].join("\n");

const SOURCE: ExperimentalDiffAnnotationSource = {
  environmentId: "env-1",
  threadId: "thr-1",
  target: { kind: "uncommitted" },
};

function fixture() {
  const file = parseGitDiffFiles(PATCH)[0];
  if (file === undefined) throw new Error("fixture patch did not parse");
  return file;
}

function Note({ annotation, input }: ExperimentalDiffLineAnnotationProps) {
  return (
    <p data-testid="note">
      {`${input.environmentId}:${input.path}:${annotation.side}${annotation.lineNumber}:${String(annotation.data)}`}
    </p>
  );
}

const NOTES: readonly ExperimentalDiffLineAnnotation[] = [
  { id: "a", side: "new", lineNumber: 2, data: "looks off" },
  { id: "b", side: "old", lineNumber: 2, data: "was fine" },
  { id: "bad", side: "new", lineNumber: 0 },
];

afterEach(() => {
  cleanup();
  removePluginSlotRegistrations("review");
  resetAllCrashedPluginSlotsForTest();
  pierre.lastOptions = null;
  pierre.lastAnnotations = [];
  pierre.renderAnnotation = null;
});

describe("BbDiff line annotations", () => {
  it("draws a plugin's annotations under their lines with the diff's source", async () => {
    const inputs: ExperimentalDiffLineAnnotationsInput[] = [];
    setPluginSlotRegistrations(
      "review",
      makePluginRegistrationSet({
        diffLineAnnotations: [
          {
            id: "comments",
            useAnnotations: (input) => {
              inputs.push(input);
              return NOTES;
            },
            component: Note,
          },
        ],
      }),
    );
    render(
      <BbDiff
        file={fixture()}
        view="unified"
        overflow="scroll"
        showLineNumbers
        fullFileContents={null}
        annotationSource={SOURCE}
      />,
    );
    await waitFor(() => expect(screen.getAllByTestId("note")).toHaveLength(2));
    expect(
      screen.getAllByTestId("note").map((note) => note.textContent),
    ).toEqual([
      "env-1:src/app.ts:new2:looks off",
      "env-1:src/app.ts:old2:was fine",
    ]);
    expect(
      pierre.lastAnnotations.map(({ side, lineNumber }) => ({
        side,
        lineNumber,
      })),
    ).toEqual([
      { side: "additions", lineNumber: 2 },
      { side: "deletions", lineNumber: 2 },
    ]);
    expect(inputs.at(-1)).toEqual({ ...SOURCE, path: "src/app.ts" });
  });

  it("draws nothing for a diff whose caller passes no source", async () => {
    const useAnnotations = vi.fn(() => NOTES);
    setPluginSlotRegistrations(
      "review",
      makePluginRegistrationSet({
        diffLineAnnotations: [
          { id: "comments", useAnnotations, component: Note },
        ],
      }),
    );
    render(
      <BbDiff
        file={fixture()}
        view="unified"
        overflow="scroll"
        showLineNumbers
        fullFileContents={null}
      />,
    );
    await screen.findByTestId("pierre-file-diff");
    expect(useAnnotations).not.toHaveBeenCalled();
    expect(screen.queryByTestId("note")).toBeNull();
    expect(pierre.lastOptions?.enableGutterUtility).toBe(false);
  });

  it("turns on the gutter + for a line action even outside a thread", async () => {
    setPluginSlotRegistrations(
      "review",
      makePluginRegistrationSet({
        diffLineAnnotations: [
          {
            id: "comments",
            component: Note,
            lineAction: { label: "Add comment", onSelect: () => {} },
          },
        ],
      }),
    );
    render(
      <BbDiff
        file={fixture()}
        view="unified"
        overflow="scroll"
        showLineNumbers
        fullFileContents={null}
        annotationSource={SOURCE}
      />,
    );
    await screen.findByTestId("pierre-file-diff");
    expect(pierre.lastOptions?.enableGutterUtility).toBe(true);
    expect(pierre.lastOptions?.enableLineSelection).toBe(true);
  });

  it("keeps other plugins' annotations when one plugin's hook throws", async () => {
    setPluginSlotRegistrations(
      "review",
      makePluginRegistrationSet({
        diffLineAnnotations: [
          {
            id: "broken",
            useAnnotations: () => {
              throw new Error("annotations crashed");
            },
            component: Note,
          },
          { id: "comments", useAnnotations: () => NOTES, component: Note },
        ],
      }),
    );
    vi.spyOn(console, "error").mockImplementation(() => {});
    render(
      <BbDiff
        file={fixture()}
        view="unified"
        overflow="scroll"
        showLineNumbers
        fullFileContents={null}
        annotationSource={SOURCE}
      />,
    );
    await waitFor(() => expect(screen.getAllByTestId("note")).toHaveLength(2));
  });
});

describe("BbDiff line actions", () => {
  it("offers a plugin's line action from the gutter + and hands it the picked lines", async () => {
    const picked: ExperimentalDiffLineActionInput[] = [];
    setPluginSlotRegistrations(
      "review",
      makePluginRegistrationSet({
        diffLineAnnotations: [
          {
            id: "comments",
            component: Note,
            lineAction: {
              label: "Add comment",
              onSelect: (input) => picked.push(input),
            },
          },
        ],
      }),
    );
    render(
      <BbDiff
        file={fixture()}
        view="unified"
        overflow="scroll"
        showLineNumbers
        fullFileContents={null}
        annotationSource={SOURCE}
      />,
    );
    await screen.findByTestId("pierre-file-diff");
    act(() => {
      pierre.lastOptions?.onGutterUtilityClick?.({
        start: 2,
        end: 2,
        side: "additions",
      });
    });
    expect(screen.queryByRole("button", { name: "Add to chat" })).toBeNull();
    fireEvent.click(await screen.findByRole("button", { name: "Add comment" }));
    expect(picked).toHaveLength(1);
    expect(picked[0]).toMatchObject({
      ...SOURCE,
      path: "src/app.ts",
      side: "new",
      lineNumber: 2,
      endLineNumber: 2,
    });
    expect(picked[0]?.selectedText).toContain("const b = 3;");
  });
});

describe("toDiffLineActionInput", () => {
  it("orders the picked range and names its side", () => {
    const input: ExperimentalDiffLineActionInput = toDiffLineActionInput(
      { ...SOURCE, path: "src/app.ts" },
      { start: 7, end: 3, side: "deletions" },
      "picked",
    );
    expect(input).toEqual({
      ...SOURCE,
      path: "src/app.ts",
      side: "old",
      lineNumber: 3,
      endLineNumber: 7,
      selectedText: "picked",
    });
  });
});
