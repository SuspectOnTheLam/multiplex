import {
  PluginCliError,
  cliCommand,
  defineCli,
  type BbPluginApi,
} from "@get-bb/plugin-sdk";
import {
  deriveConnectBaseUrl,
  mobilePairingPayload,
  type MobilePairingPayload,
} from "@bb/connect-client";
import {
  AccountUnavailableError,
  type AccountClient,
} from "bb-plugin-bb-account/src/client.js";
import { accountErrorCode } from "bb-plugin-bb-account/src/schemas.js";
import type { HostedConnectApi } from "./hosted.js";
import type { ShareHostResolver } from "./hosts.js";
import { MachineCodeError } from "./machine-code.js";
import type { RemoteAccessSwitch } from "./rpc.js";
import { parseSharePort } from "./shares.js";
import type { ConnectTunnel } from "./tunnel.js";
import type { ConnectStatus, ShareListing } from "./types.js";

const DESCRIPTION = [
  "Remote access via multiplex.build — this Multiplex becomes reachable at https://<handle>.api.multiplex.build.",
  "Share HTTP ports from any enrolled host (owner session only).",
  "",
  "  1. Sign this Multiplex in to your Multiplex account:",
  "       multiplex account login",
  "     (or paste a dashboard code: multiplex connect --code <code>, which also turns",
  "     remote access back on)",
  "  2. Remote access starts on its own and stays up while Multiplex is running.",
  "",
  "`multiplex connect off` turns remote access off and keeps the account signed in;",
  "`multiplex connect on` turns it back on; `multiplex account logout` forgets the pairing.",
].join("\n");

const HOST_OPTION = {
  type: "string",
  placeholder: "name-or-id",
  description: "Enrolled host to act on; defaults to the thread's host",
} as const;

const JSON_OPTION = {
  type: "boolean",
  description: "Emit machine-readable JSON",
} as const;

const PAIR_ERROR_TEXT: Record<string, string> = {
  invalid_code:
    "that code is invalid or has expired — get a new one from the multiplex.build dashboard",
  expired_code:
    "that code has expired — get a new one from the multiplex.build dashboard",
  already_used:
    "that code was already used — get a new one from the multiplex.build dashboard",
  network:
    "couldn't reach multiplex.build — check the connection and try again",
  not_available:
    "remote access isn't available on multiplex.build yet — everything else works without it",
  unauthorized:
    "multiplex.build rejected the new pairing — get a new code from the multiplex.build dashboard and try again",
  profile_unavailable:
    "this Multiplex saved the pairing, but multiplex.build didn't return your account yet — Multiplex keeps retrying, and remote access starts once it does (see `multiplex account status`)",
  superseded:
    "another sign-in or a sign-out replaced this one — run `multiplex account status` to see which account this Multiplex uses",
};

function shareLine(share: ShareListing): string {
  const address =
    share.url === ""
      ? `unavailable: ${share.unavailableReason ?? "unknown reason"}`
      : share.url;
  return `${share.hostName} (${share.hostId})  ${share.port}  ${address}`;
}

function formatStatus(status: ConnectStatus): string {
  if (!status.paired) {
    return "Not signed in to a Multiplex account\nRun `multiplex account status` to see why, or `multiplex account login` to sign in; remote access starts once the account is ready.";
  }
  if (!status.enabled) {
    return `${status.handle}  ${status.url}  off\nRemote access is off. Run \`multiplex connect on\` to turn it back on.`;
  }
  const lines = [`${status.handle}  ${status.url}  ${status.state}`];
  if (status.lastError !== null && status.state !== "connected") {
    lines.push(`  last error: ${status.lastError}`);
  }
  if (status.shares.length > 0) {
    lines.push("  shares:");
    for (const share of status.shares) {
      lines.push(`    ${shareLine(share)}`);
    }
  }
  return lines.join("\n");
}

function asJson(value: unknown): string {
  return `${JSON.stringify(value, null, 2)}\n`;
}

function notPairedError(): PluginCliError {
  return new PluginCliError(
    "this Multiplex isn't signed in to a Multiplex account — run `multiplex account login`",
    { code: "not_paired" },
  );
}

function pairError(error: unknown): PluginCliError {
  if (error instanceof AccountUnavailableError) {
    return new PluginCliError(
      "the Multiplex account plugin isn't running — enable it in Settings → Plugins, then try again",
      { code: "account_unavailable" },
    );
  }
  const code = accountErrorCode(error);
  return new PluginCliError(PAIR_ERROR_TEXT[code] ?? code, { code });
}

function machineCodeError(
  error: MachineCodeError,
  dashboardUrl: string,
): PluginCliError {
  switch (error.code) {
    case "not_paired":
      return notPairedError();
    case "machine_limit":
      return new PluginCliError(
        `this account has reached its connect machine limit — revoke a device you no longer use at ${dashboardUrl}, then try again`,
        { code: "machine_limit" },
      );
    case "network":
      return new PluginCliError(
        "could not reach the connect service to mint a machine code — check the connection and try again",
        { code: "network" },
      );
  }
}

function formatMachineCode(payload: MobilePairingPayload): string {
  const minutes = Math.max(
    0,
    Math.round((payload.expiresAt - Date.now()) / 60_000),
  );
  return [
    `Code:       ${payload.code}`,
    `Server:     ${payload.serverUrl}`,
    `Apex:       ${payload.apex}`,
    `Expires:    ${new Date(payload.expiresAt).toISOString()} (in about ${minutes} min)`,
    "",
    "Enter the code in the mobile app when it asks to pair over Multiplex connect (or",
    "scan the QR code from Settings → Mobile → Add mobile device). The phone",
    "enrolls as a connect machine on this account — it appears in the multiplex.build",
    "dashboard's machine list, where you can revoke it. The code works once.",
  ].join("\n");
}

export function registerConnectCli(args: {
  bb: Pick<BbPluginApi, "cli">;
  tunnel: ConnectTunnel;
  account: AccountClient;
  hosted: HostedConnectApi;
  hostResolver: ShareHostResolver;
  remoteAccess: RemoteAccessSwitch;
}): void {
  const { bb, tunnel, account, hosted, hostResolver, remoteAccess } = args;
  bb.cli.register(
    defineCli({
      name: "connect",
      summary:
        "Expose this Multiplex at https://<handle>.api.multiplex.build once it is signed in to your Multiplex account",
      description: DESCRIPTION,
      root: cliCommand({
        summary:
          "Sign in with a dashboard code (multiplex account login --code) and turn remote access on",
        options: {
          code: {
            type: "string",
            placeholder: "code",
            description:
              "One-time pairing code from the multiplex.build dashboard; signs this Multiplex in to your Multiplex account",
          },
          server: {
            type: "string",
            placeholder: "url",
            description:
              "Server URL the dashboard printed, https://<handle>.api.multiplex.build or https://<handle>.vibecodethis.site; only its apex origin is used",
          },
          "base-url": {
            type: "string",
            placeholder: "url",
            description:
              "multiplex.build origin: https://api.multiplex.build or https://vibecodethis.site (development builds also accept http://bb.localhost:<port>)",
          },
          json: JSON_OPTION,
        },
        constraints: [
          { kind: "requires", option: "server", needs: ["code"] },
          { kind: "requires", option: "base-url", needs: ["code"] },
        ],
        run: async (input) => {
          const code = input.options.code;
          if (code === undefined) {
            return { exitCode: 0, stdout: input.help };
          }
          const server = input.options.server;
          const baseUrl =
            input.options["base-url"] ??
            (server === undefined ? null : deriveConnectBaseUrl(server));
          let status: ConnectStatus;
          try {
            status = await tunnel.signIn(
              async () =>
                (await account.redeemCode({ code: code.trim(), baseUrl }))
                  .account,
            );
          } catch (error) {
            const failure = pairError(error);
            if (failure.code === "profile_unavailable") {
              await remoteAccess.set(true);
            }
            throw failure;
          }
          if (!status.enabled) status = await remoteAccess.set(true);
          if (input.options.json) {
            return { exitCode: 0, stdout: asJson(status) };
          }
          return {
            exitCode: 0,
            stdout:
              `Paired as ${status.handle} — reachable at ${status.url}\n` +
              "This Multiplex is signed in to your Multiplex account (see `multiplex account status`); the server holds the tunnel while Multiplex is running.\n",
          };
        },
      }),
      commands: {
        status: cliCommand({
          summary: "Show remote-access status",
          options: { json: JSON_OPTION },
          run: async (input) => {
            const status = await tunnel.refreshStatus();
            return {
              exitCode: 0,
              stdout: input.options.json
                ? asJson(status)
                : `${formatStatus(status)}\n`,
            };
          },
        }),
        off: cliCommand({
          summary: "Turn remote access off and stay signed in",
          description:
            "Closes the tunnel until `multiplex connect on`. This Multiplex stays signed in to your Multiplex account; `multiplex account logout` forgets the pairing.",
          options: { json: JSON_OPTION },
          run: async (input) => {
            const status = await remoteAccess.set(false);
            return {
              exitCode: 0,
              stdout: input.options.json
                ? asJson(status)
                : "Remote access is off. This Multiplex stays signed in to your Multiplex account; run `multiplex connect on` to turn it back on, or `multiplex account logout` to forget the pairing.\n",
            };
          },
        }),
        on: cliCommand({
          summary: "Turn remote access back on",
          options: { json: JSON_OPTION },
          run: async (input) => {
            const status = await remoteAccess.set(true);
            if (input.options.json) {
              return { exitCode: 0, stdout: asJson(status) };
            }
            return {
              exitCode: 0,
              stdout: status.paired
                ? `Remote access is on — reachable at ${status.url}\n`
                : "Remote access is on. Run `multiplex account login` to sign in; the tunnel starts once you do.\n",
            };
          },
        }),
        expose: cliCommand({
          summary: "Share an HTTP port from an enrolled host",
          positionals: [
            {
              name: "port",
              description: "TCP port to share, 1-65535",
              required: true,
            },
          ],
          options: { host: HOST_OPTION, json: JSON_OPTION },
          run: async (input, ctx) => {
            if (!tunnel.status().paired) throw notPairedError();
            const targetHost = await hostResolver.resolve(
              ctx,
              input.options.host,
            );
            const listing = await tunnel.expose(
              parseSharePort(input.positionals.port),
              targetHost,
            );
            if (input.options.json) {
              return { exitCode: 0, stdout: asJson(listing) };
            }
            return {
              exitCode: 0,
              stdout: `${listing.url}\n`,
            };
          },
        }),
        unexpose: cliCommand({
          summary: "Stop sharing an HTTP port from a host",
          positionals: [
            {
              name: "port",
              description: "TCP port to stop sharing",
              required: true,
            },
          ],
          options: { host: HOST_OPTION, json: JSON_OPTION },
          run: async (input, ctx) => {
            const targetHost =
              input.options.host ?? (await hostResolver.resolveId(ctx));
            const result = await tunnel.unexpose(
              parseSharePort(input.positionals.port),
              targetHost,
            );
            if (input.options.json) {
              return { exitCode: 0, stdout: asJson(result) };
            }
            if (!result.removed) {
              return {
                exitCode: 0,
                stdout: `Port ${result.port} was not shared on ${result.hostName} (${result.hostId}) (idempotent).\n`,
              };
            }
            return {
              exitCode: 0,
              stdout: `Stopped sharing port ${result.port} on ${result.hostName} (${result.hostId})\n`,
            };
          },
        }),
        "unexpose-all": cliCommand({
          summary: "Stop sharing all HTTP ports on a machine",
          options: {
            host: {
              type: "string",
              placeholder: "id",
              description: "Machine ID; defaults to the thread's host",
            },
            json: JSON_OPTION,
          },
          run: async (input, ctx) => {
            const hostId =
              input.options.host ?? (await hostResolver.resolveId(ctx));
            const result = await tunnel.unexposeAll(hostId);
            return {
              exitCode: 0,
              stdout: input.options.json
                ? asJson(result)
                : `Stopped sharing ${result.removed} ports on ${hostId}\n`,
            };
          },
        }),
        shares: cliCommand({
          summary: "List shared ports and their public URLs",
          suggestFor: ["list", "ls", "ports"],
          options: { host: HOST_OPTION, json: JSON_OPTION },
          run: async (input, ctx) => {
            const targetHost = await hostResolver.resolve(
              ctx,
              input.options.host,
            );
            const shares = await tunnel.listShares(targetHost.id);
            if (input.options.json) {
              return {
                exitCode: 0,
                stdout: asJson({ host: targetHost, shares }),
              };
            }
            if (shares.length === 0) {
              return { exitCode: 0, stdout: "No shared ports\n" };
            }
            const lines = shares.map(shareLine);
            return { exitCode: 0, stdout: `${lines.join("\n")}\n` };
          },
        }),
        servers: cliCommand({
          summary: "List every Multiplex server on this account",
          options: { json: JSON_OPTION },
          run: async (input) => {
            const identity = tunnel.getIdentity();
            if (identity === null) throw notPairedError();
            const result = await hosted.listAccountServers(identity);
            if (input.options.json) {
              return { exitCode: 0, stdout: asJson(result) };
            }
            if (result.servers.length === 0) {
              return { exitCode: 0, stdout: "No servers on this account\n" };
            }
            const handleWidth = Math.max(
              "HANDLE".length,
              ...result.servers.map((server) => server.handle.length),
            );
            const nameWidth = Math.max(
              "NAME".length,
              ...result.servers.map((server) => server.name.length),
            );
            const urlWidth = Math.max(
              "URL".length,
              ...result.servers.map((server) => server.url.length),
            );
            const lines = [
              `${"HANDLE".padEnd(handleWidth)}  ${"NAME".padEnd(nameWidth)}  ${"URL".padEnd(urlWidth)}  LIVE  SELF`,
              ...result.servers.map((server) => {
                const live = server.live ? "yes" : "no";
                const self = server.handle === result.selfHandle ? "*" : "";
                return `${server.handle.padEnd(handleWidth)}  ${server.name.padEnd(nameWidth)}  ${server.url.padEnd(urlWidth)}  ${live.padEnd(4)}  ${self}`;
              }),
            ];
            return { exitCode: 0, stdout: `${lines.join("\n")}\n` };
          },
        }),
        "machine-code": cliCommand({
          summary:
            "Mint a one-time code that enrolls the mobile app as a connect machine",
          options: { json: JSON_OPTION },
          run: async (input) => {
            if (tunnel.getIdentity() === null) throw notPairedError();
            let payload: MobilePairingPayload;
            try {
              payload = mobilePairingPayload(
                await hosted.createMachineCode(AbortSignal.timeout(10_000)),
              );
            } catch (error) {
              if (error instanceof MachineCodeError) {
                throw machineCodeError(error, tunnel.status().dashboardUrl);
              }
              throw error;
            }
            if (input.options.json) {
              return { exitCode: 0, stdout: asJson(payload) };
            }
            return { exitCode: 0, stdout: `${formatMachineCode(payload)}\n` };
          },
        }),
      },
    }),
  );
}
