// Builds everything that gets published, into release/. Run from the project folder: node scripts/release.mjs
import { execFileSync, execSync } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { homedir, userInfo } from "node:os";
import { basename, join, resolve } from "node:path";

const root = resolve("."), app = join(root, "app"), tauri = join(app, "src-tauri"), out = join(root, "release");
const { version } = JSON.parse(readFileSync(join(tauri, "tauri.conf.json"), "utf8"));
const cargoVersion = /^version = "(.+)"/m.exec(readFileSync("Cargo.toml", "utf8"))[1];
if (version !== cargoVersion) throw new Error(`Versions differ: tauri.conf.json ${version}, Cargo.toml ${cargoVersion}`);

// Compilers record source paths in the program. These would give away the builder's user name.
const remap = [[homedir(), "home"], [root, "slipstream"], [process.env.RUSTUP_HOME, "rustup"], [process.env.CARGO_HOME, "cargo"]].filter(([p]) => p);
const env = { ...process.env, CARGO_ENCODED_RUSTFLAGS: remap.map(([p, n]) => `--remap-path-prefix=${resolve(p)}=${n}`).join("\x1f") };
const run = (cmd, cwd = root) => execSync(cmd, { cwd, env, stdio: "inherit" });
const target = process.env.CARGO_TARGET_DIR ?? join(root, "target");

mkdirSync(join(tauri, "bundle"), { recursive: true });
run("cargo build --release -p slip --locked");
copyFileSync(join(target, "release/slip.exe"), join(tauri, "bundle/slip.exe"));
run("node scripts/licenses.mjs app/src-tauri/bundle/THIRD-PARTY-LICENSES.txt");
rmSync(join(target, "release/bundle/nsis"), { recursive: true, force: true });
run("npx tauri build --bundles nsis --config src-tauri/tauri.release.conf.json", app);

const setup = readdirSync(join(target, "release/bundle/nsis")).filter((f) => f.endsWith("-setup.exe"));
if (setup.length !== 1) throw new Error(`Expected one installer, found ${setup.length}`);

const exes = [join(target, "release/Slipstream.exe"), join(target, "release/slip.exe")];
const name = userInfo().username.toLowerCase();
for (const f of exes) {
  const b = readFileSync(f), hit = [b.toString("latin1"), b.toString("utf16le"), b.subarray(1).toString("utf16le")].some((t) => t.toLowerCase().includes(`\\${name}`) || t.toLowerCase().includes(`/${name}`));
  if (hit) throw new Error(`${basename(f)} contains the user name of whoever built it`);
}

rmSync(out, { recursive: true, force: true });
const dir = join(out, "Slipstream");
mkdirSync(dir, { recursive: true });
for (const f of [...exes, join(target, "release/WebView2Loader.dll"), join(tauri, "bundle/THIRD-PARTY-LICENSES.txt")]) copyFileSync(f, join(dir, basename(f)));
copyFileSync("LICENSE", join(dir, "LICENSE.txt"));
copyFileSync("README.md", join(dir, "README.md"));
const zip = `Slipstream_${version}_x64-portable.zip`;
execFileSync("powershell", ["-NoProfile", "-Command", `Compress-Archive -Path '${dir}' -DestinationPath '${join(out, zip)}'`], { stdio: "inherit" });
rmSync(dir, { recursive: true });
copyFileSync(join(target, "release/bundle/nsis", setup[0]), join(out, setup[0]));
writeFileSync(join(out, "SHA256SUMS.txt"), [setup[0], zip].map((f) => `${createHash("sha256").update(readFileSync(join(out, f))).digest("hex")} *${f}\n`).join(""));
console.log(readFileSync(join(out, "SHA256SUMS.txt"), "utf8"));
