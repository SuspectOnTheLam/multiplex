const ANSI_PATTERN =
  /\u001b\[[0-?]*[ -/]*[@-~]|\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\)|\u001b[@-Z\\-_]/g;
const LOCAL_URL_PATTERN =
  /\bhttps?:\/\/(?:localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1?\])(?::(\d{2,5}))?(?:\/[^\s"'`)<>]*)?/gi;

export function decodeChunks(chunks: readonly { dataBase64: string }[]): string {
  const decoder = new TextDecoder();
  let text = "";
  for (const chunk of chunks) {
    const bytes = Uint8Array.from(atob(chunk.dataBase64), (char) =>
      char.charCodeAt(0),
    );
    text += decoder.decode(bytes, { stream: true });
  }
  return text + decoder.decode();
}

export function stripAnsi(text: string): string {
  return text.replace(ANSI_PATTERN, "");
}

export function tailLines(text: string, limit: number): string[] {
  const lines = stripAnsi(text)
    .split(/\r?\n/)
    .map((line) => {
      const carriage = line.lastIndexOf("\r");
      return carriage === -1 ? line : line.slice(carriage + 1);
    });
  while (lines.length > 0 && lines.at(-1)?.trim() === "") lines.pop();
  return lines.slice(-limit);
}

export interface LocalUrl {
  url: string;
  port: number;
}

export function detectLocalUrls(text: string): LocalUrl[] {
  const found = new Map<number, LocalUrl>();
  for (const match of stripAnsi(text).matchAll(LOCAL_URL_PATTERN)) {
    const raw = match[0].replace(/[.,;:]+$/, "");
    const explicit = match[1] === undefined ? null : Number(match[1]);
    const port =
      explicit ?? (raw.toLowerCase().startsWith("https") ? 443 : 80);
    if (port < 1 || port > 65535 || found.has(port)) continue;
    found.set(port, {
      url: raw.replace(/\/\/(?:0\.0\.0\.0|\[::\])/, "//localhost"),
      port,
    });
  }
  return [...found.values()].sort((left, right) => left.port - right.port);
}
