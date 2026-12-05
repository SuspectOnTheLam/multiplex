#!/usr/bin/env node
/**
 * Generates an Ed25519 keypair for multiplex-api access tokens.
 *
 *   node scripts/gen-keys.ts                 # print the private JWK (secret) and public JWK
 *   node scripts/gen-keys.ts --dev-vars      # also write/replace JWT_PRIVATE_JWK in cloud/.dev.vars
 *
 * Then: npx wrangler secret put JWT_PRIVATE_JWK   (paste the private JWK line)
 * Rotation: move the old *public* JWK into the JWT_PREVIOUS_PUBLIC_JWKS secret (a JSON array)
 * for at least 15 minutes (the access-token lifetime) after switching JWT_PRIVATE_JWK.
 */
import { webcrypto } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const subtle = webcrypto.subtle;

function b64url(bytes: ArrayBuffer): string {
  return Buffer.from(bytes).toString("base64url");
}

async function main(): Promise<void> {
  const pair = (await subtle.generateKey({ name: "Ed25519" }, true, ["sign", "verify"])) as unknown as webcrypto.CryptoKeyPair;
  const priv = await subtle.exportKey("jwk", pair.privateKey);
  if (priv.kty !== "OKP" || priv.crv !== "Ed25519" || !priv.x || !priv.d) throw new Error("unexpected key export");

  // kid = RFC 7638 thumbprint, matching the Worker's default.
  const canonical = `{"crv":"Ed25519","kty":"OKP","x":"${priv.x}"}`;
  const kid = b64url(await subtle.digest("SHA-256", new TextEncoder().encode(canonical)));

  const privateJwk = JSON.stringify({ kty: "OKP", crv: "Ed25519", x: priv.x, d: priv.d, kid });
  const publicJwk = JSON.stringify({ kty: "OKP", crv: "Ed25519", x: priv.x, kid, alg: "EdDSA", use: "sig" });

  console.log("# JWT_PRIVATE_JWK (secret — `npx wrangler secret put JWT_PRIVATE_JWK`):");
  console.log(privateJwk);
  console.log("\n# Public JWK (served at /.well-known/jwks.json; keep for JWT_PREVIOUS_PUBLIC_JWKS when rotating):");
  console.log(publicJwk);

  if (process.argv.includes("--dev-vars")) {
    const file = join(dirname(fileURLToPath(import.meta.url)), "..", ".dev.vars");
    const lines = existsSync(file) ? readFileSync(file, "utf8").split("\n").filter((l) => l && !l.startsWith("JWT_PRIVATE_JWK=")) : [];
    lines.push(`JWT_PRIVATE_JWK='${privateJwk}'`);
    writeFileSync(file, lines.join("\n") + "\n", { mode: 0o600 });
    console.log(`\nWrote JWT_PRIVATE_JWK to ${file}`);
  }
}

main().catch((e: unknown) => {
  console.error(e);
  process.exit(1);
});
