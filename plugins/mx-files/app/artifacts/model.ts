export const ARTIFACTS_DIR = ".multiplex/artifacts";
export const IMPORT_MAX_BYTES = 20 * 1024 * 1024;
export const IMPORT_MAX_FILES = 20;

export type ArtifactKind =
  | "image"
  | "document"
  | "web"
  | "data"
  | "code"
  | "other";

const EXTENSIONS: Record<Exclude<ArtifactKind, "other">, readonly string[]> = {
  image: ["png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "ico", "avif"],
  document: ["md", "mdx", "txt", "pdf", "rtf", "doc", "docx"],
  web: ["html", "htm"],
  data: [
    "csv",
    "tsv",
    "json",
    "jsonl",
    "yaml",
    "yml",
    "xml",
    "xlsx",
    "sqlite",
    "db",
  ],
  code: [
    "ts",
    "tsx",
    "js",
    "jsx",
    "mjs",
    "cjs",
    "py",
    "rb",
    "go",
    "rs",
    "java",
    "kt",
    "swift",
    "c",
    "h",
    "cpp",
    "cs",
    "php",
    "sh",
    "sql",
    "css",
    "scss",
  ],
};

export const KIND_ICONS: Record<ArtifactKind, string> = {
  image: "FileAttachment",
  document: "FileText",
  web: "Globe",
  data: "ChartColumn",
  code: "Code",
  other: "File",
};

export const KIND_LABELS: Record<ArtifactKind, string> = {
  image: "Image",
  document: "Document",
  web: "Web page",
  data: "Data",
  code: "Code",
  other: "File",
};

export function extensionOf(name: string): string {
  const dot = name.lastIndexOf(".");
  return dot <= 0 ? "" : name.slice(dot + 1).toLowerCase();
}

export function artifactKind(name: string): ArtifactKind {
  const extension = extensionOf(name);
  for (const [kind, extensions] of Object.entries(EXTENSIONS) as [
    ArtifactKind,
    readonly string[],
  ][]) {
    if (extensions.includes(extension)) return kind;
  }
  return "other";
}

export function safeFileName(name: string): string {
  const printable = Array.from(name)
    .filter((char) => char.charCodeAt(0) >= 32)
    .join("");
  const cleaned = printable.replace(/[/\\]/g, "-").replace(/^\.+/, "").trim();
  return cleaned.length === 0 ? "file" : cleaned.slice(0, 200);
}

export function uniqueFileName(
  name: string,
  taken: ReadonlySet<string>,
): string {
  const safe = safeFileName(name);
  if (!taken.has(safe)) return safe;
  const dot = safe.lastIndexOf(".");
  const stem = dot <= 0 ? safe : safe.slice(0, dot);
  const extension = dot <= 0 ? "" : safe.slice(dot);
  for (let index = 2; ; index += 1) {
    const candidate = `${stem} (${index})${extension}`;
    if (!taken.has(candidate)) return candidate;
  }
}

export function bytesToBase64(bytes: Uint8Array): string {
  let binary = "";
  const chunk = 0x8000;
  for (let index = 0; index < bytes.length; index += chunk) {
    binary += String.fromCharCode(...bytes.subarray(index, index + chunk));
  }
  return btoa(binary);
}

export interface ImportPlan {
  accepted: { file: File; name: string }[];
  skipped: { name: string; reason: string }[];
}

export function planImport(
  files: readonly File[],
  taken: ReadonlySet<string>,
): ImportPlan {
  const names = new Set(taken);
  const plan: ImportPlan = { accepted: [], skipped: [] };
  for (const file of files) {
    if (plan.accepted.length >= IMPORT_MAX_FILES) {
      plan.skipped.push({
        name: file.name,
        reason: `only ${IMPORT_MAX_FILES} files at a time`,
      });
    } else if (file.size > IMPORT_MAX_BYTES) {
      plan.skipped.push({ name: file.name, reason: "larger than 20 MB" });
    } else {
      const name = uniqueFileName(file.name, names);
      names.add(name);
      plan.accepted.push({ file, name });
    }
  }
  return plan;
}
