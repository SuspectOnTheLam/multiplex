# multiplex-api (cloud/)

The Cloudflare backend for Multiplex: one Worker, `multiplex-api`, served at `https://api.multiplex.build`.
It implements [docs/protocols.md §4](../docs/protocols.md) for milestone 1: GitHub sign-in for the desktop
app, device tokens, metadata sync, the uplink WebSocket, the remote-control relay, and the cloud-workspace
skeleton.

| Piece | Where |
|---|---|
| Route table (every route + its access policy, asserted at startup) | `src/routes.ts`, `src/app.ts` |
| Auth: PKCE desktop flow, GitHub OAuth, token exchange, refresh rotation, signout | `src/routes/auth.ts`, `src/routes/github.ts` |
| EdDSA (Ed25519) JWTs via WebCrypto, JWKS | `src/lib/jwt.ts` |
| Sync push/pull | `src/routes/sync.ts` |
| `UserHub` DO: uplink (hello/welcome/subscribe/event/ack/ping, bounded log, fan-out) | `src/do/user-hub.ts` |
| `RelayHost` DO: opaque frame relay, ≤ 8 connections, 1 MiB frames | `src/do/relay-host.ts` |
| `Workspace` / `Session` DOs (skeleton), `WorkspaceContainer` | `src/do/*.ts`, `container/` |
| D1 schema | `migrations/0001_init.sql` |
| Model catalog (static JSON) | `catalog/models.json` |

## Routes

| Method | Path | Access |
|---|---|---|
| GET | `/v1/health` | public |
| GET | `/.well-known/jwks.json` | public |
| GET | `/v1/models` | public (cacheable, ETag) |
| POST | `/api/telemetry/v1/batch` | public; bb telemetry wire format v1 → Analytics Engine `multiplex_telemetry` (binding `TELEMETRY`); 202, no IPs stored, 30 batches/min per install id (`TELEMETRY_RATE_LIMITER`) |
| GET | `/marketplace/v2/multiplex-official.json` | public (ETag); R2 `marketplace/v2/multiplex-official.json`, else the repo snapshot `catalog/multiplex-official.json` (the bundled `mx-*` plugins) |
| GET | `/api/desktop/v1/releases/download/:tag/:file` | public; bb's desktop feed shape (`desktop-latest`/`desktop-nightly`; `desktop-version*.json`, `latest*.yml`); R2 `desktop/releases/<tag>/<file>`, else a "no update" feed (version 0.0.0) |
| GET | `/v1/auth/desktop/start?challenge&state&device` | public → 302 GitHub |
| GET | `/v1/auth/github/callback` | public → 302 `multiplex://auth/callback?code&state` |
| POST | `/v1/auth/token` `{code, verifier}` | public |
| POST | `/v1/auth/refresh` `{refreshToken}` | public |
| POST | `/v1/auth/signout` | device (`user`) |
| GET | `/v1/me` | device (`user`) |
| POST | `/v1/sync/push`, GET `/v1/sync/pull` | device (`sync`) |
| GET | `/v1/uplink` (WebSocket) | device (`sync`) via `Authorization: Bearer` on the upgrade, then hello |
| GET | `/v1/relay/host?deviceId=`, `/v1/relay/connect?host=` (WebSocket) | device (`relay`) |
| DELETE | `/v1/devices/:id` · GET `/v1/export` | device (`user`) (M3) |
| POST | `/v1/orgs` · PATCH/DELETE `/v1/orgs/:id` · GET `/v1/orgs/:id/members` · POST `/v1/orgs/:id/invites` · PATCH/DELETE `/v1/orgs/:id/members/:userId` · POST `/v1/invites/:token/accept` | device (`user`) (M3; roles per protocols §5.9) |
| GET | `/i/:token` (invite page, HTML) | public (M3) |
| POST | `/v1/shares` | device (`user`) (M3) |
| GET | `/v1/shares/:id` · `/s/:id` (share page, HTML) | public (M3) |
| POST | `/v1/cloud/workspaces`, GET `/v1/cloud/workspaces/:id` | device (`cloud`); 501 unless `CLOUD_WORKSPACES=on` |
| GET | `/v1/cloud/sessions/:id/connect` (WebSocket) | per-workspace secret (container connect-back) |
| GET/PATCH | `/v1/orgs/:id/settings` (managed settings, prompts) | device (`user`): members read, owners/admins write (M4) |
| GET/POST · PATCH/DELETE | `/v1/orgs/:id/{mcp-servers,snippets,templates}` · `…/:sid` (GET `/templates/:tid` includes the HTML) | device (`user`): members read, owners/admins write; personal orgs 409 (M4) |
| POST/GET | `/v1/artifacts` · GET/PATCH/DELETE `/v1/artifacts/:id` · GET/POST `/v1/artifacts/:id/versions` | device (`user`): owner writes, viewers read (M4) |
| GET | `/v1/artifacts/:id/content?version=` · `/v1/artifacts/:id/comments` | public for `public` artifacts, else device (`user`) viewers (M4) |
| POST · PATCH | `/v1/artifacts/:id/comments` · `…/comments/:cid {resolved}` | device (`user`) viewers; resolve: owner or author (M4) |
| GET | `/a/:id`, `/a/:id/v/:version` (published HTML, sandbox CSP) | public, `public` artifacts only (M4) |

Errors are always `{"error": {"code": "...", "message": "..."}}`. No CORS except on the JWKS, the model catalog and `GET /v1/shares/:id`.

## Development

Requires Node ≥ 22.18 (runs the TypeScript key script directly). Docker is **not** needed: containers are
disabled for `wrangler dev` and tests (`dev.enable_containers: false`).

```sh
cd cloud
npm install
npm run typecheck   # tsc (worker + tests, and scripts)
npm test            # vitest in workerd via @cloudflare/vitest-plugin (miniflare)
npm run test:container  # container/supervisor.sh against local git repos and a fake mx-agent (POSIX sh)
npm run dry-run     # wrangler deploy --dry-run --outdir dist --containers-rollout=none
npm run check       # all of the above
```

Local `wrangler dev`:

```sh
node scripts/gen-keys.ts --dev-vars          # writes JWT_PRIVATE_JWK to cloud/.dev.vars (gitignored)
printf 'GITHUB_CLIENT_ID=...\nGITHUB_CLIENT_SECRET=...\n' >> .dev.vars
npx wrangler d1 migrations apply multiplex --local
npx wrangler dev --var PUBLIC_ORIGIN:http://localhost:8787
```

(For local GitHub sign-in, use a separate OAuth app whose callback is `http://localhost:8787/v1/auth/github/callback`.)

End to end with the real daemon (M3: orgs, invites, export, shares, and remote-control pairing with the
CLI reference client through the relay), all local (`wrangler dev --local`, temp dirs, emulated GitHub):

```sh
cargo build -p mxd && node scripts/e2e-remote.ts    # MX_DAEMON_BIN overrides the multiplexd path
```

### Catalog plugins (`plugins-dist` branch)

The `multiplex-official` entries install from the `plugins-dist` branch of this repository, not from
`main`: bb installs a git plugin with `npm install --omit=dev` in the plugin folder, and the monorepo copies
of `plugins/mx-*` depend on `workspace:*` packages that npm cannot resolve. Before deploying a catalog change,
publish install-ready copies from the repository root:

```sh
node cloud/scripts/prepare-catalog-plugins.ts /tmp/mx-plugins-dist   # runs pnpm check:plugin-forks --keep
# commit /tmp/mx-plugins-dist/plugins/* as the tree of the plugins-dist branch, push it, then deploy
```

Each copy is what a fork of the plugin would be (registry components written into the folder, published
packages only), with `@get-bb/plugin-sdk` moved to `dependencies` at the plugin's `engines.bbPluginSdk` range
(app code imports `defineRpcContract` from it). Checked against shipped bb 0.51.0: both plugins install from a
git checkout of such a branch and run.

`@cloudflare/vitest-pool-workers` has been renamed upstream to `@cloudflare/vitest-plugin`; this project uses
the new name. Tests mock GitHub by intercepting the Worker's global `fetch`, and generate a throwaway signing
key per run (`vitest.config.ts`); no private key is committed.

## One-time production setup

Done on 2026-12-02 (D1 `multiplex` 75df764d…, R2 `multiplex-blobs`, Queue `multiplex-jobs`, all three secrets, deployed with `--containers-rollout=none`). Kept here for re-creating the environment. Run from `cloud/`, logged in with `npx wrangler login`. Secrets come from the macOS Keychain (`multiplex.github-oauth`, `multiplex.jwt`); pipe them in, never paste.

1. **D1** — create the database and put its id into `wrangler.jsonc`
   (`d1_databases[0].database_id`):
   ```sh
   npx wrangler d1 create multiplex
   npx wrangler d1 migrations apply multiplex --remote
   ```
2. **R2** — `npx wrangler r2 bucket create multiplex-blobs`
3. **Queue** — `npx wrangler queues create multiplex-jobs`
4. **GitHub OAuth app** (GitHub → Settings → Developer settings → OAuth Apps → New):
   - Homepage URL: `https://multiplex.build`
   - Authorization callback URL: `https://api.multiplex.build/v1/auth/github/callback`
   - Scopes are requested at runtime: `read:user user:email`.
5. **Secrets**:
   ```sh
   npx wrangler secret put GITHUB_CLIENT_ID
   npx wrangler secret put GITHUB_CLIENT_SECRET
   node scripts/gen-keys.ts                     # prints the private JWK and public JWK
   npx wrangler secret put JWT_PRIVATE_JWK      # paste the private JWK (one line of JSON)
   ```
6. **Domain** — `api.multiplex.build` is declared as a custom domain in `wrangler.jsonc`
   (the `multiplex.build` zone already exists on the account); `wrangler deploy` attaches it.
7. **Containers** (only when enabling cloud workspaces) — needs Docker locally for `wrangler deploy` to build
   `container/Dockerfile` (build context: the repo root). Until then deploy with `--containers-rollout=none`.
8. Deploy: `npx wrangler deploy` (or `--containers-rollout=none`).

### Key rotation

Generate a new key, move the *old public* JWK into the `JWT_PREVIOUS_PUBLIC_JWKS` secret (a JSON array), set the
new `JWT_PRIVATE_JWK`, and remove the old public key after 15 minutes (the access-token lifetime). Both keys are
published on `/.well-known/jwks.json` meanwhile.

### Feature flags (vars)

- `CLOUD_WORKSPACES=on` enables `/v1/cloud/*` (otherwise 501 `NOT_ENABLED`).
- `CLOUD_CONTAINERS=on` makes a new cloud workspace start its `WorkspaceContainer` (needs the container image).

### Container (`container/`)

`supervisor.sh` (the image entrypoint under tini, started as root) moves `MX_WORKSPACE_SECRET` into a 0600 file,
unsets it, drops to the `agent` user and re-executes itself, so neither the supervisor's environment nor
mx-agent's contains the secret. mx-agent gets only `MX_WORKSPACE_SECRET_FILE`, a fresh 0600 file per start; it
must read and delete it and keep the secret out of every subprocess environment. The checkout always ends on
`MX_BRANCH` (the remote branch if it exists, otherwise created from the default branch); clone or checkout
failures exit non-zero (75), invalid branch names 65, missing env 64, an exhausted restart budget 70. A clean
mx-agent exit (0) stops the supervisor.

## Behaviour notes (beyond the protocol text)

- **Org admin (M4)**: every write publishes `{kind: "org.settings" | "org.mcp" | "org.snippets" |
  "org.templates", orgId}` to each member's uplink `team` topic through `OrgHub`; members' daemons refetch.
  At most 200 snippets, servers and templates per org (409 `LIMIT_REACHED`); templates ≤ 512 KiB (413) in R2
  `templates/<id>.html`.
- **Published artifacts (M4)**: versions in R2 `artifacts/<id>/<n>.html` with their sha256 in D1, ≤ 2 MiB each
  (413), the newest 50 kept. `/a/:id` serves public ones with the sandbox CSP, `nosniff`,
  `Cache-Control: private, max-age=60`, `Referrer-Policy: no-referrer`, an `ETag` and no cookies; everything else
  is 404 `ARTIFACT_NOT_FOUND` to anyone who can't see it.

- **Device id** = the device session id (`sid` claim). `POST /v1/auth/token` and `/v1/auth/refresh` return it as
  `deviceId`; `/v1/relay/host?deviceId=` must equal it; phones find hosts in `GET /v1/me` → `devices`.
- **Token response**: `{accessToken, refreshToken, expiresIn: 900, tokenType: "Bearer", user, deviceId}`.
  JWT claims add `iss` (`https://api.multiplex.build`) and `aud` (`multiplex-api`); `scope` is
  `"user sync relay cloud"`.
- **Revocation is immediate**: device-token routes check the device session on each request. Refresh-token reuse,
  signout, or a concurrent double refresh revokes the session and closes every socket opened with it: its uplink
  sockets (4403), its own relay host socket (4401, its clients get 1012), and its relay *client* connections to
  any of the user's other hosts (4401; that host gets `{type:"close",conn}`).
- **Socket token lifetime**: uplink and relay sockets are authorized by their access token only until it expires
  (+30 s grace). Before that, send `{type:"auth", token:"<fresh access JWT of the same device session>"}` → server
  answers `{type:"authed", exp}`; otherwise the socket is closed with 4401 "access token expired". A re-auth
  with another device session's or user's token, an invalid token or a revoked session closes it with 4401.
- **Auth error codes**: `INVALID_GRANT` (code exchange), `INVALID_REFRESH_TOKEN`, `REFRESH_TOKEN_REUSED`,
  `SESSION_REVOKED`, `TOKEN_EXPIRED`, `INVALID_TOKEN`, `INSUFFICIENT_SCOPE`.
- **Sync**: every push that changes something gets exactly one new server revision; pull pages never split a
  push. Push also returns `conflicts: [{entity, id, revision}]` (the server's newer revision) for rejected
  changes; pulled changes carry `serverRevision`. Limits: 200 changes per push, 16 KiB per `data`, pull
  `limit` ≤ 1000 (default 500).
- **Uplink**: `welcome` also carries `offset` (log head). `subscribe.after` is an uplink **offset** (the last
  `welcome.offset`/`event.offset` processed, persisted by the client), never a sync revision. Extra server frames:
  `subscribed` (after replay), `gap` (`after` is older than the retained log or ahead of it, or a sync fan-out
  was lost: repair with `/v1/sync/pull`), `error`. A sync event whose revision skips one (lost fan-out) is
  preceded by a live `gap`, and any later resume from before it gets a `gap`.
  Topics: `sync` (accepted pushes: `{revision, deviceId, sessionId, changes, partial?}`) and `relay`
  (`{deviceId, online, ts}` when a host connects or leaves). Clients must send hello within 10 s.
- **Relay**: clients send `{dataB64}` (the DO stamps `conn`), receive `{type:"open",conn}` first. Close codes:
  1009 frame too large, 1012 host gone, 4409 host replaced, 4401 revoked.
