import { useState, type FormEvent } from "react";
import { UrlLink } from "@get-bb/plugin-sdk/app";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import {
  SettingsList,
  SettingsListItem,
  SettingsListMessage,
} from "@/components/ui/settings-section";
import {
  LINEAR_API_KEY_SETTINGS_URL,
  type ConnectionStatus,
} from "../contract.js";
import { useLinearMutation, useLinearStatus } from "./queries.js";

type Notice = { tone: "muted" | "error"; text: string } | null;

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function KeyForm({
  label,
  onConnected,
}: {
  label: string;
  onConnected(status: ConnectionStatus): void;
}) {
  const connect = useLinearMutation("connect");
  const [apiKey, setApiKey] = useState("");
  const [error, setError] = useState<string | null>(null);
  const submit = (event: FormEvent) => {
    event.preventDefault();
    const trimmed = apiKey.trim();
    if (trimmed.length === 0 || connect.isPending) return;
    setError(null);
    connect.mutate({ apiKey: trimmed }).then(
      (status) => {
        setApiKey("");
        onConnected(status);
      },
      (failure: unknown) => setError(errorText(failure)),
    );
  };
  return (
    <form className="flex flex-col gap-2" onSubmit={submit}>
      <div className="flex items-center gap-2">
        <Input
          type="password"
          value={apiKey}
          onChange={(event) => setApiKey(event.target.value)}
          placeholder="lin_api_…"
          aria-label="Linear API key"
          spellCheck={false}
          className="h-8 min-w-0 flex-1 text-sm"
        />
        <Button
          type="submit"
          size="sm"
          disabled={apiKey.trim().length === 0 || connect.isPending}
        >
          {connect.isPending ? "Checking…" : label}
        </Button>
      </div>
      <p className="text-xs text-muted-foreground">
        Create a personal API key under{" "}
        <UrlLink
          href={LINEAR_API_KEY_SETTINGS_URL}
          className="text-foreground underline underline-offset-2"
        >
          Linear settings, Security &amp; access
        </UrlLink>
        . The key stays on this machine, in a file only your user account can
        read inside the plugin&apos;s data folder.
      </p>
      {error !== null ? (
        <p role="alert" className="text-xs text-destructive-text">
          {error}
        </p>
      ) : null}
    </form>
  );
}

export function LinearSettingsSection() {
  const { status, isLoading, error } = useLinearStatus();
  const test = useLinearMutation("test");
  const disconnect = useLinearMutation("disconnect");
  const [notice, setNotice] = useState<Notice>(null);
  const busy = test.isPending || disconnect.isPending;

  const runTest = () => {
    setNotice(null);
    test.mutate(null).then(
      (next) =>
        setNotice(
          next.state === "connected"
            ? { tone: "muted", text: "Linear accepted the key." }
            : { tone: "error", text: next.error ?? "Linear refused the key." },
        ),
      (failure: unknown) =>
        setNotice({ tone: "error", text: errorText(failure) }),
    );
  };
  const runDisconnect = () => {
    setNotice(null);
    disconnect.mutate(null).then(
      () => setNotice({ tone: "muted", text: "The API key was removed." }),
      (failure: unknown) =>
        setNotice({ tone: "error", text: errorText(failure) }),
    );
  };

  if (status === null) {
    return (
      <SettingsList>
        <SettingsListMessage tone={error === null ? "muted" : "error"}>
          {error ??
            (isLoading ? "Checking Linear…" : "Linear status is unavailable.")}
        </SettingsListMessage>
      </SettingsList>
    );
  }

  const actions = (
    <div className="flex items-center gap-2">
      <Button
        type="button"
        size="sm"
        variant="outline"
        disabled={busy}
        onClick={runTest}
      >
        {test.isPending ? "Testing…" : "Test connection"}
      </Button>
      <Button
        type="button"
        size="sm"
        variant="outline"
        disabled={busy}
        onClick={runDisconnect}
      >
        Remove key
      </Button>
    </div>
  );

  return (
    <div className="flex flex-col gap-3">
      <SettingsList>
        {status.state === "connected" ? (
          <SettingsListItem
            title={`Connected as ${status.viewer?.name ?? "a Linear user"}`}
            meta={[
              status.viewer?.email ?? null,
              status.organization?.name ?? null,
            ]}
            control={actions}
          />
        ) : null}
        {status.state === "error" ? (
          <SettingsListItem
            title="The stored key does not work"
            description={
              <div className="flex flex-col gap-2">
                <p>{status.error ?? "Linear refused the key."}</p>
                <KeyForm
                  label="Replace key"
                  onConnected={() => setNotice(null)}
                />
              </div>
            }
            control={actions}
          />
        ) : null}
        {status.state === "disconnected" ? (
          <SettingsListItem
            title="Not connected"
            description={
              <div className="flex flex-col gap-2">
                <p>
                  Paste a personal API key to browse your issues, mention them
                  in chats and start workspaces from them.
                </p>
                <KeyForm
                  label="Connect"
                  onConnected={(next) =>
                    setNotice({
                      tone: "muted",
                      text: `Connected as ${next.viewer?.name ?? "a Linear user"}.`,
                    })
                  }
                />
              </div>
            }
          />
        ) : null}
      </SettingsList>
      {notice !== null ? (
        <p
          role={notice.tone === "error" ? "alert" : "status"}
          className={
            notice.tone === "error"
              ? "text-xs text-destructive-text"
              : "text-xs text-muted-foreground"
          }
        >
          {notice.text}
        </p>
      ) : null}
    </div>
  );
}
