// Builds the second listener (hear) for this computer and puts it where the
// app's bundle takes it from (src-tauri/binaries, see tauri.hear.conf.json).
// Run before `tauri build`: node scripts/build-hear.mjs
// On a Mac it's built for both kinds of processor, as the app is.
import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = dirname(dirname(fileURLToPath(import.meta.url)));
const hear = join(root, "hear");
const binaries = join(root, "src-tauri", "binaries");
const target = resolve(hear, process.env.CARGO_TARGET_DIR ?? "target");
const run = (cmd, args, opts = {}) => execFileSync(cmd, args, { stdio: "inherit", cwd: hear, ...opts });

const exe = process.platform === "win32" ? ".exe" : "";
const to = (triple) => join(binaries, `platter-hear-${triple}${exe}`);
mkdirSync(binaries, { recursive: true });

if (process.platform === "darwin") {
  const both = ["aarch64-apple-darwin", "x86_64-apple-darwin"];
  for (const triple of both) {
    run("cargo", ["build", "--locked", "--release", "--features", "metal", "--target", triple]);
    copyFileSync(join(target, triple, "release", "platter-hear"), to(triple));
  }
  run("lipo", ["-create", "-output", to("universal-apple-darwin"), ...both.map(to)]);
} else {
  const triple = execFileSync("rustc", ["--print", "host-tuple"], { encoding: "utf8" }).trim();
  // Without --target the path stays short enough for Windows' shader build.
  run("cargo", ["build", "--locked", "--release", "--features", "vulkan"]);
  copyFileSync(join(target, "release", `platter-hear${exe}`), to(triple));
}
