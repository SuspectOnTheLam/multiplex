export interface TerminalSessionView {
  id: string;
  title: string;
  status: string;
  exitCode: number | null;
  createdAt: number;
}

export function latestSession(
  sessions: readonly TerminalSessionView[],
  title: string,
): TerminalSessionView | null {
  return sessions
    .filter((session) => session.title === title)
    .reduce<TerminalSessionView | null>(
      (latest, session) =>
        latest === null || session.createdAt > latest.createdAt
          ? session
          : latest,
      null,
    );
}

export function isLive(session: TerminalSessionView | null): boolean {
  return (
    session !== null &&
    (session.status === "running" || session.status === "starting")
  );
}

export function sessionLabel(session: TerminalSessionView): string {
  if (isLive(session)) return "Running";
  if (session.exitCode === null) return "Stopped";
  return session.exitCode === 0
    ? "Exited"
    : `Exited with code ${session.exitCode}`;
}
