import { spawn } from "node:child_process";
import { copyFile, mkdir, rename, rm } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";

const packageRoot = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  "..",
);
const workspaceRoot = path.resolve(packageRoot, "..", "..");
const manifestPath = path.join(workspaceRoot, "native", "Cargo.toml");
const crateName = "mx-bb-native";
const libStem = "mx_bb_native";
const addonBasename = "mx-bb-native";

const RUST_TO_NODE_TRIPLE = {
  "aarch64-apple-darwin": "darwin-arm64",
  "x86_64-apple-darwin": "darwin-x64",
  "x86_64-unknown-linux-gnu": "linux-x64-gnu",
  "aarch64-unknown-linux-gnu": "linux-arm64-gnu",
  "x86_64-unknown-linux-musl": "linux-x64-musl",
  "aarch64-unknown-linux-musl": "linux-arm64-musl",
  "x86_64-pc-windows-msvc": "win32-x64-msvc",
  "aarch64-pc-windows-msvc": "win32-arm64-msvc",
};

const { values: args } = parseArgs({
  options: {
    target: { type: "string" },
    debug: { type: "boolean", default: false },
    required: { type: "boolean", default: false },
  },
});

const env = process.env;
const target = args.target ?? env.MX_NATIVE_TARGET ?? undefined;
const required = args.required || env.MX_NATIVE_REQUIRE_BUILD === "1";
const profile = args.debug ? "debug" : "release";

function warn(message) {
  process.stderr.write(`@multiplex/native: warning: ${message}\n`);
}

function info(message) {
  process.stdout.write(`@multiplex/native: ${message}\n`);
}

function run(command, commandArgs, { capture = false } = {}) {
  return new Promise((resolve, reject) => {
    const child = spawn(command, commandArgs, {
      cwd: workspaceRoot,
      env,
      stdio: capture ? ["ignore", "pipe", "inherit"] : "inherit",
      shell: false,
    });
    const chunks = [];
    if (capture) {
      child.stdout.on("data", (chunk) => chunks.push(chunk));
    }
    child.once("error", reject);
    child.once("close", (code) => {
      if (code === 0) {
        resolve(Buffer.concat(chunks).toString("utf8"));
      } else {
        reject(
          new Error(`${command} ${commandArgs.join(" ")} exited with ${code}`),
        );
      }
    });
  });
}

function skip(message) {
  if (required) {
    throw new Error(message);
  }
  warn(`${message}; skipping the native addon (the JS fallback stays in use)`);
  process.exit(0);
}

function libraryFileName(rustTarget) {
  if (rustTarget.includes("-apple-darwin")) return `lib${libStem}.dylib`;
  if (rustTarget.includes("-windows-")) return `${libStem}.dll`;
  return `lib${libStem}.so`;
}

if (env.MX_NATIVE_SKIP_BUILD === "1") {
  info("MX_NATIVE_SKIP_BUILD=1; skipping the native addon build");
  process.exit(0);
}

let rustcInfo;
try {
  await run("cargo", ["--version"], { capture: true });
  rustcInfo = await run("rustc", ["-vV"], { capture: true });
} catch (error) {
  skip(
    `cargo/rustc not available (${error instanceof Error ? error.message : String(error)})`,
  );
}

const hostTarget = /^host:\s*(\S+)/m.exec(rustcInfo)?.[1];
const rustTarget = target ?? hostTarget;
const nodeTriple =
  rustTarget === undefined ? undefined : RUST_TO_NODE_TRIPLE[rustTarget];
if (nodeTriple === undefined) {
  skip(`no Node triple for Rust target ${rustTarget ?? "(unknown)"}`);
}

const cargoArgs = ["build", "--manifest-path", manifestPath, "-p", crateName];
if (profile === "release") cargoArgs.push("--release");
if (target !== undefined) cargoArgs.push("--target", target);

async function buildAndCopy() {
info(`cargo ${cargoArgs.join(" ")}`);
await run("cargo", cargoArgs);

const metadata = JSON.parse(
  await run(
    "cargo",
    [
      "metadata",
      "--format-version",
      "1",
      "--no-deps",
      "--manifest-path",
      manifestPath,
    ],
    { capture: true },
  ),
);
const outputDir = path.join(
  metadata.target_directory,
  ...(target === undefined ? [] : [target]),
  profile,
);
const source = path.join(outputDir, libraryFileName(rustTarget));
const prebuildsDir = path.join(packageRoot, "prebuilds");
const destination = path.join(
  prebuildsDir,
  `${addonBasename}.${nodeTriple}.node`,
);
const staging = `${destination}.${process.pid}.tmp`;

await mkdir(prebuildsDir, { recursive: true });
await copyFile(source, staging);
await rm(destination, { force: true });
await rename(staging, destination);
info(
  `${path.relative(workspaceRoot, destination)} (${rustTarget}, ${profile})`,
);
}

try {
  await buildAndCopy();
} catch (error) {
  skip(
    `native addon build failed (${error instanceof Error ? error.message : String(error)})`,
  );
}
