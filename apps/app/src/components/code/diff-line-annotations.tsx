import {
  useCallback,
  useLayoutEffect,
  useMemo,
  useState,
  type ComponentType,
  type ReactNode,
} from "react";
import type { DiffLineAnnotation, SelectedLineRange } from "@pierre/diffs";
import type {
  ExperimentalDiffAnnotationSource,
  ExperimentalDiffLineActionInput,
  ExperimentalDiffLineAnnotation,
  ExperimentalDiffLineAnnotationsInput,
} from "@get-bb/plugin-sdk";
import { PluginSlotMount } from "@/components/plugin/PluginSlotMount";
import {
  usePluginSlotKind,
  type PluginDiffLineAnnotationsSlot,
} from "@/lib/plugin-slots";

const DIFF_LINE_ANNOTATIONS_SLOT_KIND = "diffLineAnnotations";
const EMPTY_ANNOTATIONS: readonly ExperimentalDiffLineAnnotation[] = [];
const EMPTY_SLOTS: readonly PluginDiffLineAnnotationsSlot[] = [];

export interface DiffLineAnnotationMetadata {
  slot: PluginDiffLineAnnotationsSlot;
  annotation: ExperimentalDiffLineAnnotation;
}

export interface DiffLineMenuAction {
  key: string;
  pluginId: string;
  icon: string | null;
  label: string;
  run(range: SelectedLineRange, selectedText: string): void;
}

export interface DiffLineAnnotationsState {
  collectors: ReactNode;
  lineAnnotations: DiffLineAnnotation<DiffLineAnnotationMetadata>[];
  renderAnnotation: (
    annotation: DiffLineAnnotation<DiffLineAnnotationMetadata>,
  ) => ReactNode;
  lineActions: readonly DiffLineMenuAction[];
}

type CollectorProps = {
  input: ExperimentalDiffLineAnnotationsInput;
  onAnnotations: (
    key: string,
    annotations: readonly ExperimentalDiffLineAnnotation[],
  ) => void;
};

export function diffLineAnnotationSlotKey(
  slot: PluginDiffLineAnnotationsSlot,
): string {
  return `${slot.pluginId}/${slot.id}/${slot.generation}`;
}

const collectorsBySlot = new WeakMap<
  PluginDiffLineAnnotationsSlot,
  ComponentType<CollectorProps>
>();

function collectorFor(
  slot: PluginDiffLineAnnotationsSlot,
): ComponentType<CollectorProps> {
  const existing = collectorsBySlot.get(slot);
  if (existing !== undefined) return existing;
  const key = diffLineAnnotationSlotKey(slot);
  const useAnnotations = slot.useAnnotations;
  const Collector =
    useAnnotations === undefined
      ? function EmptyAnnotationsCollector() {
          return null;
        }
      : function AnnotationsCollector({
          input,
          onAnnotations,
        }: CollectorProps) {
          const annotations = useAnnotations(input);
          useLayoutEffect(
            () => onAnnotations(key, annotations),
            [annotations, onAnnotations],
          );
          useLayoutEffect(
            () => () => onAnnotations(key, EMPTY_ANNOTATIONS),
            [onAnnotations],
          );
          return null;
        };
  collectorsBySlot.set(slot, Collector);
  return Collector;
}

function isDrawableAnnotation(
  annotation: ExperimentalDiffLineAnnotation,
): boolean {
  return (
    (annotation.side === "old" || annotation.side === "new") &&
    Number.isSafeInteger(annotation.lineNumber) &&
    annotation.lineNumber >= 1 &&
    typeof annotation.id === "string"
  );
}

export function toDiffLineActionInput(
  input: ExperimentalDiffLineAnnotationsInput,
  range: SelectedLineRange,
  selectedText: string,
): ExperimentalDiffLineActionInput {
  return {
    ...input,
    side: range.side === "deletions" ? "old" : "new",
    lineNumber: Math.min(range.start, range.end),
    endLineNumber: Math.max(range.start, range.end),
    selectedText,
  };
}

export function useDiffLineAnnotations({
  path,
  source,
}: {
  path: string;
  source: ExperimentalDiffAnnotationSource | undefined;
}): DiffLineAnnotationsState {
  const registered = usePluginSlotKind("diffLineAnnotations");
  const slots = source === undefined ? EMPTY_SLOTS : registered;
  const environmentId = source?.environmentId ?? null;
  const threadId = source?.threadId ?? null;
  const target = source?.target ?? null;
  const input = useMemo<ExperimentalDiffLineAnnotationsInput>(
    () => ({ environmentId, threadId, target, path }),
    [environmentId, threadId, target, path],
  );
  const [annotationsBySlot, setAnnotationsBySlot] = useState<
    ReadonlyMap<string, readonly ExperimentalDiffLineAnnotation[]>
  >(() => new Map());
  const onAnnotations = useCallback(
    (key: string, annotations: readonly ExperimentalDiffLineAnnotation[]) => {
      setAnnotationsBySlot((current) => {
        const previous = current.get(key) ?? EMPTY_ANNOTATIONS;
        if (previous === annotations) return current;
        if (previous.length === 0 && annotations.length === 0) return current;
        const next = new Map(current);
        if (annotations.length === 0) next.delete(key);
        else next.set(key, annotations);
        return next;
      });
    },
    [],
  );

  const collectors = slots.map((slot) => {
    const Collector = collectorFor(slot);
    return (
      <PluginSlotMount
        key={diffLineAnnotationSlotKey(slot)}
        pluginId={slot.pluginId}
        slotKind={DIFF_LINE_ANNOTATIONS_SLOT_KIND}
        slotId={slot.id}
        instanceId={`useAnnotations:${path}`}
        crashFallback={null}
        wrapRoot={false}
      >
        <Collector input={input} onAnnotations={onAnnotations} />
      </PluginSlotMount>
    );
  });

  const lineAnnotations = useMemo(() => {
    const drawn: DiffLineAnnotation<DiffLineAnnotationMetadata>[] = [];
    for (const slot of slots) {
      const annotations = annotationsBySlot.get(
        diffLineAnnotationSlotKey(slot),
      );
      if (annotations === undefined) continue;
      for (const annotation of annotations) {
        if (!isDrawableAnnotation(annotation)) continue;
        drawn.push({
          side: annotation.side === "old" ? "deletions" : "additions",
          lineNumber: annotation.lineNumber,
          metadata: { slot, annotation },
        });
      }
    }
    return drawn;
  }, [annotationsBySlot, slots]);

  const renderAnnotation = useCallback(
    (drawn: DiffLineAnnotation<DiffLineAnnotationMetadata>) => {
      const { slot, annotation } = drawn.metadata;
      const AnnotationComponent = slot.component;
      return (
        <PluginSlotMount
          pluginId={slot.pluginId}
          slotKind={DIFF_LINE_ANNOTATIONS_SLOT_KIND}
          slotId={slot.id}
          instanceId={`${path}:${annotation.id}`}
          crashFallback={null}
        >
          <AnnotationComponent annotation={annotation} input={input} />
        </PluginSlotMount>
      );
    },
    [input, path],
  );

  const lineActions = useMemo(
    () =>
      slots.flatMap((slot): DiffLineMenuAction[] => {
        const lineAction = slot.lineAction;
        if (lineAction === undefined) return [];
        return [
          {
            key: `diff-line-action:${diffLineAnnotationSlotKey(slot)}`,
            pluginId: slot.pluginId,
            icon: lineAction.icon ?? null,
            label: lineAction.label,
            run: (range, selectedText) =>
              lineAction.onSelect(
                toDiffLineActionInput(input, range, selectedText),
              ),
          },
        ];
      }),
    [input, slots],
  );

  return { collectors, lineAnnotations, renderAnnotation, lineActions };
}
