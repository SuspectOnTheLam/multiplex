import { env } from "cloudflare:workers";
import { describe, expect, it } from "vitest";
import { base64UrlDecode, base64UrlEncode, utf8 } from "../src/lib/crypto";
import { JwtError, jwkThumbprint, publicJwks, signAccessToken, verifyAccessToken } from "../src/lib/jwt";
import { api } from "./helpers";

const ENV = { JWT_PRIVATE_JWK: env.JWT_PRIVATE_JWK, PUBLIC_ORIGIN: env.PUBLIC_ORIGIN };

async function otherKeyJwk(): Promise<string> {
  const pair = (await crypto.subtle.generateKey({ name: "Ed25519" }, true, ["sign", "verify"])) as CryptoKeyPair;
  const jwk = (await crypto.subtle.exportKey("jwk", pair.privateKey)) as JsonWebKey;
  return JSON.stringify({ kty: jwk.kty, crv: jwk.crv, x: jwk.x, d: jwk.d });
}

function tamper(token: string, mutate: (claims: any) => void): string {
  const [h, p, s] = token.split(".");
  const claims = JSON.parse(new TextDecoder().decode(base64UrlDecode(p!)));
  mutate(claims);
  return `${h}.${base64UrlEncode(utf8(JSON.stringify(claims)))}.${s}`;
}

const reason = async (p: Promise<unknown>) => {
  try {
    await p;
    return "ok";
  } catch (e) {
    return e instanceof JwtError ? e.reason : `unexpected: ${String(e)}`;
  }
};

describe("EdDSA access tokens", () => {
  it("signs and verifies with the published key", async () => {
    const { token, claims } = await signAccessToken(ENV, { sub: "u1", sid: "s1" });
    const header = JSON.parse(new TextDecoder().decode(base64UrlDecode(token.split(".")[0]!)));
    expect(header.alg).toBe("EdDSA");
    expect(header.typ).toBe("JWT");
    const jwks = await publicJwks(ENV);
    expect(jwks.keys).toHaveLength(1);
    expect(header.kid).toBe(jwks.keys[0]!.kid);
    // kid defaults to the RFC 7638 thumbprint.
    expect(jwks.keys[0]!.kid).toBe(await jwkThumbprint(jwks.keys[0]!));
    expect(jwks.keys[0]).not.toHaveProperty("d");
    expect(await verifyAccessToken(ENV, token)).toEqual(claims);
  });

  it("is verifiable by a third party with only the JWKS (WebCrypto)", async () => {
    const { token } = await signAccessToken(ENV, { sub: "u1", sid: "s1" });
    const res = await api("/.well-known/jwks.json");
    expect(res.status).toBe(200);
    expect(res.headers.get("cache-control")).toContain("max-age");
    const { keys } = await res.json<{ keys: JsonWebKey[] }>();
    const key = await crypto.subtle.importKey("jwk", keys[0]!, { name: "Ed25519" }, false, ["verify"]);
    const [h, p, s] = token.split(".");
    expect(await crypto.subtle.verify({ name: "Ed25519" }, key, base64UrlDecode(s!), utf8(`${h}.${p}`))).toBe(true);
  });

  it("rejects tampered, expired, future, foreign and malformed tokens", async () => {
    const now = Date.now();
    const { token } = await signAccessToken(ENV, { sub: "u1", sid: "s1", now });
    expect(await reason(verifyAccessToken(ENV, tamper(token, (c) => (c.sub = "u2"))))).toBe("signature");
    expect(await reason(verifyAccessToken(ENV, token, now + 16 * 60 * 1000))).toBe("expired");
    const future = await signAccessToken(ENV, { sub: "u1", sid: "s1", now: now + 10 * 60 * 1000 });
    expect(await reason(verifyAccessToken(ENV, future.token, now))).toBe("claims");
    expect(await reason(verifyAccessToken({ ...ENV, PUBLIC_ORIGIN: "https://evil.example" }, token))).toBe("claims");
    const foreign = await signAccessToken({ ...ENV, JWT_PRIVATE_JWK: await otherKeyJwk() }, { sub: "u1", sid: "s1" });
    expect(await reason(verifyAccessToken(ENV, foreign.token))).toBe("signature");
    expect(await reason(verifyAccessToken(ENV, "a.b"))).toBe("malformed");
    expect(await reason(verifyAccessToken(ENV, "!!.!!.!!"))).toBe("malformed");
    // alg confusion: "none" is refused.
    const [, p] = token.split(".");
    const none = `${base64UrlEncode(utf8(JSON.stringify({ alg: "none", typ: "JWT" })))}.${p}.`;
    expect(await reason(verifyAccessToken(ENV, none))).toBe("malformed");
  });

  it("accepts retired keys listed in JWT_PREVIOUS_PUBLIC_JWKS (rotation)", async () => {
    const oldPrivate = await otherKeyJwk();
    const old = await signAccessToken({ ...ENV, JWT_PRIVATE_JWK: oldPrivate }, { sub: "u1", sid: "s1" });
    const { d: _d, ...oldPublic } = JSON.parse(oldPrivate);
    const rotated = { ...ENV, JWT_PREVIOUS_PUBLIC_JWKS: JSON.stringify([oldPublic]) };
    expect((await verifyAccessToken(rotated, old.token)).sub).toBe("u1");
    expect((await publicJwks(rotated)).keys).toHaveLength(2);
    expect(await reason(verifyAccessToken(ENV, old.token))).toBe("signature");
  });

  it("refuses a misconfigured key", async () => {
    expect(await reason(signAccessToken({ ...ENV, JWT_PRIVATE_JWK: "{}" }, { sub: "u", sid: "s" }))).toBe("config");
    const { d: _d, ...pub } = JSON.parse(env.JWT_PRIVATE_JWK);
    expect(await reason(signAccessToken({ ...ENV, JWT_PRIVATE_JWK: JSON.stringify(pub) }, { sub: "u", sid: "s" }))).toBe("config");
  });

  it("device routes reject bad tokens with typed errors", async () => {
    const res = await api("/v1/me", { headers: { Authorization: "Bearer not.a.token" } });
    expect(res.status).toBe(401);
    expect((await res.json<any>()).error.code).toBe("INVALID_TOKEN");
    const expired = await signAccessToken(ENV, { sub: "u1", sid: "s1", now: Date.now() - 20 * 60 * 1000 });
    const res2 = await api("/v1/me", { headers: { Authorization: `Bearer ${expired.token}` } });
    expect((await res2.json<any>()).error.code).toBe("TOKEN_EXPIRED");
    // Valid signature but no such device session.
    const ghost = await signAccessToken(ENV, { sub: "u1", sid: "s1" });
    const res3 = await api("/v1/me", { headers: { Authorization: `Bearer ${ghost.token}` } });
    expect((await res3.json<any>()).error.code).toBe("SESSION_REVOKED");
  });
});
