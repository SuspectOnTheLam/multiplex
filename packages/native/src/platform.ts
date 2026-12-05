export const NATIVE_ADDON_BASENAME = "mx-bb-native";

export const NATIVE_TRIPLES = [
  "darwin-arm64",
  "darwin-x64",
  "linux-x64-gnu",
  "linux-arm64-gnu",
  "linux-x64-musl",
  "linux-arm64-musl",
  "win32-x64-msvc",
  "win32-arm64-msvc",
] as const;

export type NativeTriple = (typeof NATIVE_TRIPLES)[number];

interface ProcessReportHeader {
  header?: { glibcVersionRuntime?: string };
}

function isMuslLinux(): boolean {
  const report = process.report?.getReport() as ProcessReportHeader | undefined;
  return report?.header?.glibcVersionRuntime === undefined;
}

export function resolveNativeTriple(
  platform: NodeJS.Platform = process.platform,
  arch: string = process.arch,
  isMusl: () => boolean = isMuslLinux,
): NativeTriple | null {
  const key =
    platform === "linux"
      ? `${platform}-${arch}-${isMusl() ? "musl" : "gnu"}`
      : platform === "win32"
        ? `${platform}-${arch}-msvc`
        : `${platform}-${arch}`;
  return (NATIVE_TRIPLES as readonly string[]).includes(key)
    ? (key as NativeTriple)
    : null;
}

export function nativeAddonFileName(triple: NativeTriple): string {
  return `${NATIVE_ADDON_BASENAME}.${triple}.node`;
}
