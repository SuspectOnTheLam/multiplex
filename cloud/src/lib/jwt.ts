/**
 * EdDSA (Ed25519) JWT access tokens via WebCrypto (protocols.md §4, Auth step 4).
 *
 * Claims: sub, sid (device session), kind "device", scope (space-separated), iat, exp, jti,
 * plus iss (PUBLIC_ORIGIN) and aud ("multiplex-api").
 */
import { base64UrlDecode, base64UrlEncode, sha256, utf8 } from "./crypto";
import { uuidv7 } from "./ids";

export const ACCESS_TOKEN_TTL_SECONDS = 15 * 60;
export const JWT_AUDIENCE = "multiplex-api";
export const DEVICE_SCOPES = ["user", "sync", "relay", "cloud"] as const;
export type Scope = (typeof DEVICE_SCOPES)[number];
const CLOCK_SKEW_SECONDS = 60;

export interface AccessClaims {
  iss: string;
  aud: string;
  sub: string;
  sid: string;
  kind: "device";
  scope: string;
  iat: number;
  exp: number;
  jti: string;
}

export interface PublicJwk {
  kty: "OKP";
  crv: "Ed25519";
  x: string;
  kid: string;
  alg: "EdDSA";
  use: "sig";
}

interface Keyring {
  kid: string;
  signKey: CryptoKey;
  /** kid → verify key, including retired keys. */
  verifyKeys: Map<string, CryptoKey>;
  jwks: { keys: PublicJwk[] };
}

export class JwtError extends Error {
  constructor(
    readonly reason: "malformed" | "signature" | "expired" | "claims" | "config",
    message: string,
  ) {
    super(message);
    this.name = "JwtError";
  }
}

/** RFC 7638 thumbprint for an OKP key: SHA-256 over {"crv","kty","x"} in lexicographic order. */
export async function jwkThumbprint(jwk: { crv: string; kty: string; x: string }): Promise<string> {
  const canonical = `{"crv":"${jwk.crv}","kty":"${jwk.kty}","x":"${jwk.x}"}`;
  return base64UrlEncode(await sha256(canonical));
}

function parseOkp(raw: unknown, what: string): { kty: "OKP"; crv: "Ed25519"; x: string; d?: string; kid?: string } {
  const k = raw as Record<string, unknown>;
  if (!k || typeof k !== "object" || k.kty !== "OKP" || k.crv !== "Ed25519" || typeof k.x !== "string") {
    throw new JwtError("config", `${what} must be an Ed25519 OKP JWK`);
  }
  return {
    kty: "OKP",
    crv: "Ed25519",
    x: k.x,
    d: typeof k.d === "string" ? k.d : undefined,
    kid: typeof k.kid === "string" ? k.kid : undefined,
  };
}

async function importPublic(x: string): Promise<CryptoKey> {
  return crypto.subtle.importKey("jwk", { kty: "OKP", crv: "Ed25519", x }, { name: "Ed25519" }, false, ["verify"]);
}

const keyringCache = new Map<string, Promise<Keyring>>();

async function buildKeyring(privateJwk: string, previous: string | undefined): Promise<Keyring> {
  let parsed: unknown;
  try {
    parsed = JSON.parse(privateJwk);
  } catch {
    throw new JwtError("config", "JWT_PRIVATE_JWK is not valid JSON");
  }
  const priv = parseOkp(parsed, "JWT_PRIVATE_JWK");
  if (!priv.d) throw new JwtError("config", "JWT_PRIVATE_JWK has no private part (d)");
  const kid = priv.kid ?? (await jwkThumbprint(priv));
  const signKey = await crypto.subtle.importKey(
    "jwk",
    { kty: "OKP", crv: "Ed25519", x: priv.x, d: priv.d },
    { name: "Ed25519" },
    false,
    ["sign"],
  );
  const verifyKeys = new Map<string, CryptoKey>([[kid, await importPublic(priv.x)]]);
  const keys: PublicJwk[] = [{ kty: "OKP", crv: "Ed25519", x: priv.x, kid, alg: "EdDSA", use: "sig" }];

  if (previous && previous.trim()) {
    let list: unknown;
    try {
      list = JSON.parse(previous);
    } catch {
      throw new JwtError("config", "JWT_PREVIOUS_PUBLIC_JWKS is not valid JSON");
    }
    if (!Array.isArray(list)) throw new JwtError("config", "JWT_PREVIOUS_PUBLIC_JWKS must be a JSON array");
    for (const item of list) {
      const pub = parseOkp(item, "JWT_PREVIOUS_PUBLIC_JWKS entry");
      const pkid = pub.kid ?? (await jwkThumbprint(pub));
      if (verifyKeys.has(pkid)) continue;
      verifyKeys.set(pkid, await importPublic(pub.x));
      keys.push({ kty: "OKP", crv: "Ed25519", x: pub.x, kid: pkid, alg: "EdDSA", use: "sig" });
    }
  }
  return { kid, signKey, verifyKeys, jwks: { keys } };
}

export interface KeyEnv {
  JWT_PRIVATE_JWK: string;
  JWT_PREVIOUS_PUBLIC_JWKS?: string;
}

export function getKeyring(env: KeyEnv): Promise<Keyring> {
  if (!env.JWT_PRIVATE_JWK) return Promise.reject(new JwtError("config", "JWT_PRIVATE_JWK is not set"));
  const cacheKey = `${env.JWT_PRIVATE_JWK}\u0000${env.JWT_PREVIOUS_PUBLIC_JWKS ?? ""}`;
  let p = keyringCache.get(cacheKey);
  if (!p) {
    p = buildKeyring(env.JWT_PRIVATE_JWK, env.JWT_PREVIOUS_PUBLIC_JWKS);
    p.catch(() => keyringCache.delete(cacheKey));
    keyringCache.set(cacheKey, p);
  }
  return p;
}

export async function publicJwks(env: KeyEnv): Promise<{ keys: PublicJwk[] }> {
  return (await getKeyring(env)).jwks;
}

const b64json = (v: unknown) => base64UrlEncode(utf8(JSON.stringify(v)));

export async function signAccessToken(
  env: KeyEnv & { PUBLIC_ORIGIN: string },
  input: { sub: string; sid: string; scopes?: readonly string[]; now?: number; ttlSeconds?: number },
): Promise<{ token: string; claims: AccessClaims }> {
  const ring = await getKeyring(env);
  const iat = Math.floor((input.now ?? Date.now()) / 1000);
  const claims: AccessClaims = {
    iss: env.PUBLIC_ORIGIN,
    aud: JWT_AUDIENCE,
    sub: input.sub,
    sid: input.sid,
    kind: "device",
    scope: (input.scopes ?? DEVICE_SCOPES).join(" "),
    iat,
    exp: iat + (input.ttlSeconds ?? ACCESS_TOKEN_TTL_SECONDS),
    jti: uuidv7(),
  };
  const signingInput = `${b64json({ alg: "EdDSA", typ: "JWT", kid: ring.kid })}.${b64json(claims)}`;
  const sig = await crypto.subtle.sign({ name: "Ed25519" }, ring.signKey, utf8(signingInput));
  return { token: `${signingInput}.${base64UrlEncode(sig)}`, claims };
}

/** Verifies signature, alg, kid, iss, aud, kind, iat and exp. Throws JwtError. */
export async function verifyAccessToken(
  env: KeyEnv & { PUBLIC_ORIGIN: string },
  token: string,
  now: number = Date.now(),
): Promise<AccessClaims> {
  if (typeof token !== "string" || token.length > 4096) throw new JwtError("malformed", "Token is malformed.");
  const parts = token.split(".");
  if (parts.length !== 3) throw new JwtError("malformed", "Token is malformed.");
  const [h, p, s] = parts as [string, string, string];
  let header: Record<string, unknown>;
  let payload: Record<string, unknown>;
  let sig: Uint8Array;
  try {
    header = JSON.parse(new TextDecoder().decode(base64UrlDecode(h)));
    payload = JSON.parse(new TextDecoder().decode(base64UrlDecode(p)));
    sig = base64UrlDecode(s);
  } catch {
    throw new JwtError("malformed", "Token is malformed.");
  }
  if (header.alg !== "EdDSA" || (header.typ !== undefined && header.typ !== "JWT")) {
    throw new JwtError("malformed", "Unsupported token algorithm.");
  }
  const ring = await getKeyring(env);
  const key = typeof header.kid === "string" ? ring.verifyKeys.get(header.kid) : undefined;
  if (!key) throw new JwtError("signature", "Unknown signing key.");
  const ok = await crypto.subtle.verify({ name: "Ed25519" }, key, sig, utf8(`${h}.${p}`));
  if (!ok) throw new JwtError("signature", "Invalid token signature.");

  const nowS = Math.floor(now / 1000);
  const c = payload as Partial<AccessClaims>;
  if (
    typeof c.sub !== "string" ||
    typeof c.sid !== "string" ||
    typeof c.jti !== "string" ||
    typeof c.scope !== "string" ||
    typeof c.iat !== "number" ||
    typeof c.exp !== "number"
  ) {
    throw new JwtError("claims", "Token is missing required claims.");
  }
  if (c.iss !== env.PUBLIC_ORIGIN || c.aud !== JWT_AUDIENCE) throw new JwtError("claims", "Token issuer or audience mismatch.");
  if (c.kind !== "device") throw new JwtError("claims", "Token kind is not accepted here.");
  if (c.iat > nowS + CLOCK_SKEW_SECONDS) throw new JwtError("claims", "Token issued in the future.");
  if (c.exp <= nowS) throw new JwtError("expired", "Token has expired.");
  return c as AccessClaims;
}

export function hasScope(claims: AccessClaims, scope: string): boolean {
  return claims.scope.split(" ").includes(scope);
}
