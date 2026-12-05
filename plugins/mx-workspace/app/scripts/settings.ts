export type RunMode = "concurrent" | "nonconcurrent";

export interface WorkspaceScripts {
  run: string | null;
  runMode: RunMode;
  setup: string | null;
}

export const MULTIPLEX_SETTINGS_FILE = ".multiplex/settings.toml";

export const SETTINGS_FILES = [
  MULTIPLEX_SETTINGS_FILE,
  ".conductor/settings.toml",
  "conductor.json",
] as const;

export type SettingsFile = (typeof SETTINGS_FILES)[number];

export const BB_SETUP_SCRIPT = ".bb-env-setup.sh";

export function emptyScripts(): WorkspaceScripts {
  return { run: null, runMode: "nonconcurrent", setup: null };
}

function unquoteTomlString(raw: string): string | null {
  const value = raw.trim();
  if (value.startsWith('"""') || value.startsWith("'''")) return null;
  if (value.startsWith('"')) {
    let end = 1;
    while (end < value.length && value[end] !== '"') {
      end += value[end] === "\\" ? 2 : 1;
    }
    if (end >= value.length) return null;
    try {
      const parsed: unknown = JSON.parse(value.slice(0, end + 1));
      return typeof parsed === "string" ? parsed : null;
    } catch {
      return null;
    }
  }
  if (value.startsWith("'")) {
    const end = value.indexOf("'", 1);
    return end === -1 ? null : value.slice(1, end);
  }
  return null;
}

export function parseSettingsToml(text: string): WorkspaceScripts {
  const scripts = emptyScripts();
  let section = "";
  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (line === "" || line.startsWith("#")) continue;
    const header = /^\[([^\]]+)\]$/.exec(line);
    if (header !== null) {
      section = header[1]?.trim() ?? "";
      continue;
    }
    const assignment = /^([A-Za-z0-9_.-]+)\s*=\s*(.+)$/.exec(line);
    if (assignment === null) continue;
    const key =
      section === "" ? (assignment[1] ?? "") : `${section}.${assignment[1]}`;
    const value = unquoteTomlString(assignment[2] ?? "");
    if (value === null) continue;
    if (key === "scripts.run") scripts.run = value.trim() || null;
    if (key === "scripts.setup") scripts.setup = value.trim() || null;
    if (key === "scripts.runMode" && value === "concurrent") {
      scripts.runMode = "concurrent";
    }
  }
  return scripts;
}

export function parseSettingsJson(text: string): WorkspaceScripts {
  const scripts = emptyScripts();
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch {
    return scripts;
  }
  if (typeof parsed !== "object" || parsed === null) return scripts;
  const section: unknown = Reflect.get(parsed, "scripts");
  if (typeof section !== "object" || section === null) return scripts;
  const run: unknown = Reflect.get(section, "run");
  const setup: unknown = Reflect.get(section, "setup");
  const runMode: unknown = Reflect.get(section, "runMode");
  if (typeof run === "string" && run.trim() !== "") scripts.run = run.trim();
  if (typeof setup === "string" && setup.trim() !== "") {
    scripts.setup = setup.trim();
  }
  if (runMode === "concurrent") scripts.runMode = "concurrent";
  return scripts;
}

export function parseSettingsFile(
  file: SettingsFile,
  text: string,
): WorkspaceScripts {
  return file.endsWith(".json")
    ? parseSettingsJson(text)
    : parseSettingsToml(text);
}

export interface ResolvedScripts extends WorkspaceScripts {
  runSource: SettingsFile | null;
  setupSource: SettingsFile | null;
}

export function mergeSettingsFiles(
  files: readonly { file: SettingsFile; scripts: WorkspaceScripts }[],
): ResolvedScripts {
  const resolved: ResolvedScripts = {
    ...emptyScripts(),
    runSource: null,
    setupSource: null,
  };
  for (const file of SETTINGS_FILES) {
    const entry = files.find((candidate) => candidate.file === file);
    if (entry === undefined) continue;
    if (resolved.run === null && entry.scripts.run !== null) {
      resolved.run = entry.scripts.run;
      resolved.runMode = entry.scripts.runMode;
      resolved.runSource = file;
    }
    if (resolved.setup === null && entry.scripts.setup !== null) {
      resolved.setup = entry.scripts.setup;
      resolved.setupSource = file;
    }
  }
  return resolved;
}
