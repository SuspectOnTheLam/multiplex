/** Minimal GitHub OAuth client (web application flow). Uses the global fetch so tests can intercept it. */
import { ApiError } from "../lib/errors";

export const GITHUB_AUTHORIZE_URL = "https://github.com/login/oauth/authorize";
export const GITHUB_TOKEN_URL = "https://github.com/login/oauth/access_token";
export const GITHUB_USER_URL = "https://api.github.com/user";
export const GITHUB_EMAILS_URL = "https://api.github.com/user/emails";
export const GITHUB_SCOPES = "read:user user:email";

export interface GitHubUser {
  id: number;
  login: string;
  name: string | null;
  avatarUrl: string | null;
  /** The primary verified email (needs `user:email`); null when GitHub has none or refused. */
  email?: string | null;
}

const upstream = (message: string) => new ApiError(502, "GITHUB_FAILED", message);

export async function exchangeGitHubCode(
  env: { GITHUB_CLIENT_ID: string; GITHUB_CLIENT_SECRET: string },
  code: string,
  redirectUri: string,
): Promise<string> {
  let res: Response;
  try {
    res = await fetch(GITHUB_TOKEN_URL, {
      method: "POST",
      headers: { Accept: "application/json", "User-Agent": "multiplex-api" },
      body: new URLSearchParams({
        client_id: env.GITHUB_CLIENT_ID,
        client_secret: env.GITHUB_CLIENT_SECRET,
        code,
        redirect_uri: redirectUri,
      }),
    });
  } catch {
    throw upstream("Could not reach GitHub.");
  }
  if (!res.ok) throw upstream(`GitHub token exchange failed (HTTP ${res.status}).`);
  const body = (await res.json().catch(() => null)) as Record<string, unknown> | null;
  if (!body || typeof body.access_token !== "string") {
    const err = body && typeof body.error === "string" ? body.error : "no access token";
    throw new ApiError(400, "GITHUB_DENIED", `GitHub rejected the authorization code (${err}).`);
  }
  return body.access_token;
}

export async function fetchGitHubUser(accessToken: string): Promise<GitHubUser> {
  let res: Response;
  try {
    res = await fetch(GITHUB_USER_URL, {
      headers: {
        Accept: "application/vnd.github+json",
        Authorization: `Bearer ${accessToken}`,
        "User-Agent": "multiplex-api",
        "X-GitHub-Api-Version": "2022-11-28",
      },
    });
  } catch {
    throw upstream("Could not reach GitHub.");
  }
  if (!res.ok) throw upstream(`GitHub user lookup failed (HTTP ${res.status}).`);
  const u = (await res.json().catch(() => null)) as Record<string, unknown> | null;
  if (!u || typeof u.id !== "number" || !Number.isSafeInteger(u.id) || typeof u.login !== "string") {
    throw upstream("GitHub returned an unexpected user payload.");
  }
  return {
    id: u.id,
    login: u.login,
    name: typeof u.name === "string" ? u.name : null,
    avatarUrl: typeof u.avatar_url === "string" ? u.avatar_url : null,
  };
}

/**
 * The account's primary verified email, or null. Best effort: sign-in never fails because the
 * email list is unavailable (the scope was declined, GitHub hiccuped).
 */
export async function fetchGitHubPrimaryEmail(accessToken: string): Promise<string | null> {
  try {
    const res = await fetch(GITHUB_EMAILS_URL, {
      headers: {
        Accept: "application/vnd.github+json",
        Authorization: `Bearer ${accessToken}`,
        "User-Agent": "multiplex-api",
        "X-GitHub-Api-Version": "2022-11-28",
      },
    });
    if (!res.ok) return null;
    const list = (await res.json().catch(() => null)) as unknown;
    if (!Array.isArray(list)) return null;
    for (const e of list) {
      if (!e || typeof e !== "object") continue;
      const r = e as Record<string, unknown>;
      if (r.primary === true && r.verified === true && typeof r.email === "string" && r.email.length <= 320) return r.email;
    }
    return null;
  } catch {
    return null;
  }
}
