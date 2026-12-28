// Collects the licence text of every library that ends up inside the programs.
import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
const cargo = (...a) => execFileSync("cargo", a, { encoding: "utf8", maxBuffer: 1 << 28 });
const target = "x86_64-pc-windows-gnu";
const used = new Set(cargo("tree", "--workspace", "-e", "normal", "--target", target, "--prefix", "none", "-f", "{p}").split("\n").map((l) => l.split(" ").slice(0, 2).join(" ").replace(" v", " ")).filter(Boolean));
const pk = JSON.parse(cargo("metadata", "--format-version", "1", "--filter-platform", target)).packages.filter((p) => p.source && used.has(`${p.name} ${p.version}`)).map((p) => ({ id: `${p.name} ${p.version}`, license: p.license ?? "see text", dir: dirname(p.manifest_path), url: p.repository }));
for (const n of ["react", "react-dom", "scheduler", "@tauri-apps/api", "@tauri-apps/plugin-dialog"]) {
  const dir = join("app/node_modules", n), j = JSON.parse(readFileSync(join(dir, "package.json"), "utf8"));
  pk.push({ id: `${n} ${j.version}`, license: j.license, dir, url: j.repository?.url });
}
const texts = new Map(), bare = [];
for (const p of pk) {
  const files = existsSync(p.dir) ? readdirSync(p.dir).filter((f) => /^(licen[sc]e|copying|notice|unlicense)/i.test(f) && /(\.(md|txt)|^[^.]*|-(mit|apache.*|bsd.*))$/i.test(f)) : [];
  let any = false;
  for (const f of files) try { const t = readFileSync(join(p.dir, f), "utf8").replace(/\r/g, "").trim(); if (t) { any = true; texts.set(t, [...(texts.get(t) ?? []), p.id]); } } catch {}
  if (!any) bare.push(p);
}
const rule = "\n\n" + "=".repeat(78) + "\n\n";
writeFileSync(process.argv[2], ["Slipstream contains the open-source libraries listed here, each under its own licence.\nIt also contains the Rust standard library (MIT or Apache-2.0), the mingw-w64 runtime\n(public domain and permissive licences) and Microsoft's WebView2 loader (BSD-3-Clause).\n\n" + pk.map((p) => `${p.id}  (${p.license})`).sort().join("\n"),
  ...[...texts].map(([t, ids]) => `Used by: ${ids.join(", ")}\n\n${t}`),
  "These libraries ship no licence file of their own. Their stated licence and home page:\n\n" + bare.map((p) => `${p.id}: ${p.license}, ${p.url ?? ""}`).join("\n")].join(rule) + "\n");
console.log(`${pk.length} libraries, ${texts.size} licence texts, ${bare.length} without a file; licences: ${[...new Set(pk.map((p) => p.license))].join(" | ")}`);
