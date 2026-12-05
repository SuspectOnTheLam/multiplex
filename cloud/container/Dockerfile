# WorkspaceContainer image: mx-agent (the Bun-compiled Claude Agent SDK sidecar from ../../sidecar)
# running in "cloud" mode under a small supervisor. Build context is the repo root
# (wrangler.jsonc: image_build_context ".."), so paths below are repo-relative.
#
# The supervisor runs `mx-agent cloud` (sidecar/src/cloud, protocols.md §6.6): it connects back to the
# Session DO at $MX_CONNECT_URL with the per-workspace secret, claims messages from the inbox and
# streams events and display items. The supervisor restarts it on failure.
#
# mx-agent is a `bun build --compile` binary without node_modules, so the SDK can't find Claude Code
# by itself: sidecar/scripts/build.ts copies the SDK's native Linux CLI (the optional dependency
# @anthropic-ai/claude-agent-sdk-linux-<arch> that `bun install` picks for the build platform) next
# to it, and both land in /usr/local/bin, where resolveClaudePath looks (the supervisor refuses to
# start without it, exit 66).
#
# Not wired yet (protocols.md §6.4.9 "Limits"):
# - Anthropic credentials (an org API key): the agent can't call the model until they are.
# - Git credentials: clones run with GIT_TERMINAL_PROMPT=0 and no credential helper, so private
#   repositories fail to clone (exit 75) and nothing can be pushed.
# Not verified: this image has never been built (no Docker here) or run.
#
# Secret handling (see supervisor.sh): the container starts as root so the agent user cannot read
# the original environment (which holds MX_WORKSPACE_SECRET) from /proc/1/environ. The supervisor
# moves the secret into a file, unsets it and drops to the `agent` user with setpriv (util-linux)
# before cloning or starting mx-agent, which receives only MX_WORKSPACE_SECRET_FILE.

FROM oven/bun:1.4 AS build
WORKDIR /src/sidecar
COPY sidecar/package.json sidecar/bun.lock ./
RUN bun install --frozen-lockfile
COPY sidecar/tsconfig.json ./
COPY sidecar/src ./src
COPY sidecar/scripts ./scripts
# dist/mx-agent plus dist/claude (the SDK's native CLI for this platform). --skip-verify: the check
# boots the binary, which needs nothing here, but keeps the image build independent of it.
RUN bun run scripts/build.ts --skip-verify && test -x dist/claude

FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates git openssh-client tini util-linux \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --create-home --uid 1000 agent \
 && mkdir -p /workspace && chown agent:agent /workspace
COPY --from=build /src/sidecar/dist/mx-agent /usr/local/bin/mx-agent
COPY --from=build /src/sidecar/dist/claude /usr/local/bin/claude
COPY cloud/container/supervisor.sh /usr/local/bin/mx-supervisor
RUN chmod 0755 /usr/local/bin/mx-agent /usr/local/bin/claude /usr/local/bin/mx-supervisor
WORKDIR /workspace
ENV MX_AGENT_MODE=cloud MX_AGENT_USER=agent
# -g: signals reach the whole process group (supervisor, mx-agent and its tools).
ENTRYPOINT ["/usr/bin/tini", "-g", "--", "/usr/local/bin/mx-supervisor"]
