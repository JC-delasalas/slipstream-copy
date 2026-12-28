import { ask, open } from "@tauri-apps/plugin-dialog";
import { forwardRef, useEffect, useImperativeHandle, useState } from "react";
import { baseName, blankSpec, count, invoke, size, type PathInfo, type Preview, type SavedJob, type Spec, type Volume } from "./api";

export interface ComposerHandle { add(side: "from" | "to", paths: string[]): void; load(s: Spec): void }

const kinds: Record<Volume["kind"], string> = { nvme: "NVMe SSD", ssd: "SSD", hardDisk: "Hard disk", network: "Network", other: "Removable" };
const verbs = { copy: "Copy", move: "Move", mirror: "Mirror" } as const;
const about = {
  copy: "Originals stay where they are.",
  move: "Originals are deleted once their copies are safe.",
  mirror: "The destination ends up identical to the source folder.",
};

const list = (s: string) => s.split(/[,;\n]/).map((x) => x.trim()).filter(Boolean);
const num = (s: string) => { const n = parseFloat(s); return s.trim() && Number.isFinite(n) && n >= 0 ? n : null; };
const MB = 1048576;

interface Props { dragging: "from" | "to" | null; onStarted: () => void }

export default forwardRef<ComposerHandle, Props>(function Composer({ dragging, onStarted }, ref) {
  const [spec, setSpec] = useState<Spec>(blankSpec);
  const [info, setInfo] = useState<Record<string, PathInfo>>({});
  const [preview, setPreview] = useState<Preview | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [saved, setSaved] = useState<SavedJob[]>([]);
  const [naming, setNaming] = useState<string | null>(null);
  // Free text is kept as typed, so a half-typed pattern is not rewritten under the cursor.
  const [inc, setInc] = useState("");
  const [exc, setExc] = useState("");

  const patch = (p: Partial<Spec>) => { setSpec((s) => ({ ...s, ...p })); setPreview(null); setError(""); };
  const filter = (p: Partial<Spec["filters"]>) => patch({ filters: { ...spec.filters, ...p } });

  const add = (side: "from" | "to", paths: string[]) => {
    if (!paths.length) return;
    const key = side === "from" ? "sources" : "destinations";
    setSpec((s) => ({ ...s, [key]: [...new Set([...s[key], ...paths])] }));
    setPreview(null);
    setError("");
  };
  const load = (s: Spec) => {
    setSpec({ ...blankSpec, ...s, filters: { ...blankSpec.filters, ...s.filters } });
    setInc(s.filters.include.join(", "));
    setExc(s.filters.exclude.join(", "));
    setPreview(null);
    setError("");
  };
  useImperativeHandle(ref, () => ({ add, load }));

  useEffect(() => { void invoke<SavedJob[]>("load_saved").then(setSaved).catch(() => setSaved([])); }, []);

  const paths = [...spec.sources, ...spec.destinations];
  useEffect(() => {
    for (const p of paths) if (!info[p]) void invoke<PathInfo>("path_info", { path: p }).then((i) => setInfo((m) => ({ ...m, [p]: i }))).catch(() => {});
  }, [paths.join("|")]); // eslint-disable-line

  const pick = async (side: "from" | "to", directory: boolean) => {
    const r = await open({ directory, multiple: side === "from" || directory, title: side === "from" ? "What to copy" : "Where to copy it" });
    if (r) add(side, Array.isArray(r) ? r : [r]);
  };
  const drop = (side: "sources" | "destinations", p: string) => patch({ [side]: spec[side].filter((x) => x !== p) });

  const look = async (): Promise<Preview | null> => {
    setBusy(true);
    setError("");
    try {
      const p = await invoke<Preview>("preview_job", { spec });
      setPreview(p);
      return p;
    } catch (e) { setError(String(e)); return null; }
    finally { setBusy(false); }
  };

  const begin = async () => {
    // Mirror can remove files, so it is always previewed, and removals are confirmed.
    if (spec.operation === "mirror") {
      const p = preview ?? (await look());
      if (!p) return;
      if (p.removed.length) {
        const n = p.removed.length >= 500 ? "At least 500 items" : count(p.removed.length, "item");
        const how = spec.removal === "permanent" ? "will be deleted permanently from" : "will be moved to the .slip-removed folder in";
        const ok = await ask(`${n} not found in the source ${how} the destination.`, {
          title: "Remove extra files?", kind: "warning", okLabel: "Mirror", cancelLabel: "Cancel",
        });
        if (!ok) return;
      }
    }
    try {
      await invoke("enqueue", { spec });
      load(blankSpec);
      onStarted();
    } catch (e) { setError(String(e)); }
  };

  const store = async (next: SavedJob[]) => { setSaved(next); await invoke("store_saved", { saved: next }).catch((e) => setError(String(e))); };
  const ready = spec.sources.length > 0 && spec.destinations.length > 0;

  const zone = (side: "from" | "to") => {
    const key = side === "from" ? "sources" as const : "destinations" as const;
    return (
      <section className={`zone ${side} ${dragging === side ? "over" : ""}`} data-drop={side} aria-label={side === "from" ? "From" : "To"}>
        <div className="zone-head">
          <h2>{side === "from" ? "From" : "To"}</h2>
          <span>
            {side === "from" && <button className="quiet" onClick={() => pick(side, false)}>Add files</button>}
            <button className="quiet" onClick={() => pick(side, true)}>Add folder</button>
          </span>
        </div>
        {spec[key].length === 0 && <p className="hint">{side === "from" ? "Drop files or folders here" : "Drop a folder here. Add more than one to write them all at once."}</p>}
        <ul>
          {spec[key].map((p) => (
            <li key={p} title={p}>
              <span className="path"><b>{baseName(p)}</b><small>{p}</small></span>
              {info[p]?.volume && <span className="drive">{kinds[info[p].volume.kind]}</span>}
              <button className="x" aria-label={`Remove ${p}`} onClick={() => drop(key, p)}>×</button>
            </li>
          ))}
        </ul>
      </section>
    );
  };

  return (
    <aside className="composer">
      {saved.length > 0 && (
        <label className="inline saved">Saved jobs
          <select value="" onChange={(e) => { const j = saved[+e.target.value]; if (j) load(j.spec); }}>
            <option value="" disabled>Choose one</option>
            {saved.map((j, i) => <option key={j.name} value={i}>{j.name}</option>)}
          </select>
        </label>
      )}
      {zone("from")}
      {zone("to")}

      <fieldset className="ops">
        <legend className="sr">Operation</legend>
        {(["copy", "move", "mirror"] as const).map((o) => (
          <label key={o} className={spec.operation === o ? "on" : ""}>
            <input type="radio" name="op" checked={spec.operation === o} onChange={() => patch({ operation: o })} />{verbs[o]}
          </label>
        ))}
      </fieldset>
      <p className="hint">{about[spec.operation]}</p>

      <div className="grid">
        <label>If a file exists
          <select value={spec.conflict} onChange={(e) => patch({ conflict: e.target.value as Spec["conflict"] })}>
            <option value="update">Replace changed</option>
            <option value="newer">Replace older</option>
            <option value="overwrite">Always replace</option>
            <option value="skip">Skip it</option>
            {spec.operation !== "mirror" && <option value="keepBoth">Keep both</option>}
          </select>
        </label>
        <label>Check copies
          <select value={spec.verify} onChange={(e) => patch({ verify: e.target.value as Spec["verify"] })}>
            <option value="destination">Yes, read back</option>
            <option value="both">Yes, both sides</option>
            <option value="off">No (fastest)</option>
          </select>
        </label>
      </div>

      <details>
        <summary>More options</summary>
        <div className="grid">
          <label>Only these<input value={inc} placeholder="*.jpg, *.raw" onChange={(e) => { setInc(e.target.value); filter({ include: list(e.target.value) }); }} /></label>
          <label>Leave out<input value={exc} placeholder="node_modules, *.tmp" onChange={(e) => { setExc(e.target.value); filter({ exclude: list(e.target.value) }); }} /></label>
          <label>Larger than (MB)<input type="number" min="0" value={spec.filters.minSize === null ? "" : spec.filters.minSize / MB} onChange={(e) => { const n = num(e.target.value); filter({ minSize: n === null ? null : Math.round(n * MB) }); }} /></label>
          <label>Changed in the last (days)<input type="number" min="0" value={spec.filters.newerThanDays ?? ""} onChange={(e) => filter({ newerThanDays: num(e.target.value) })} /></label>
          <label>Speed limit (MB/s)<input type="number" min="0" value={spec.speedLimit === null ? "" : spec.speedLimit / MB} onChange={(e) => { const n = num(e.target.value); patch({ speedLimit: n ? Math.round(n * MB) : null }); }} /></label>
          <label>Checksum type
            <select value={spec.hash} onChange={(e) => patch({ hash: e.target.value })}>
              <option value="xxh3">XXH3 (fastest)</option><option value="blake3">BLAKE3</option><option value="sha256">SHA-256</option>
              <option value="sha1">SHA-1</option><option value="md5">MD5</option><option value="crc32">CRC32</option>
            </select>
          </label>
          <label>Drives
            <select value={spec.driveMode} onChange={(e) => patch({ driveMode: e.target.value as Spec["driveMode"] })}>
              <option value="auto">Detect</option><option value="parallel">Solid state</option>
              <option value="hardDisk">Hard disk</option><option value="sameHardDisk">One hard disk</option>
            </select>
          </label>
          {spec.operation === "mirror" && (
            <label>Extra files
              <select value={spec.removal} onChange={(e) => patch({ removal: e.target.value as Spec["removal"] })}>
                <option value="archive">Set aside</option><option value="permanent">Delete</option>
              </select>
            </label>
          )}
        </div>
        {spec.operation !== "mirror" && <label className="tick"><input type="checkbox" checked={spec.contentsOnly} onChange={(e) => patch({ contentsOnly: e.target.checked })} />Copy what’s inside folders, not the folders themselves</label>}
        <label className="tick"><input type="checkbox" checked={spec.permissions} onChange={(e) => patch({ permissions: e.target.checked })} />Copy access permissions</label>
        <label className="tick"><input type="checkbox" checked={spec.checksums} onChange={(e) => patch({ checksums: e.target.checked })} />Keep checksums even when not checking copies</label>
        <label className="tick"><input type="checkbox" checked={spec.smbCompression} onChange={(e) => patch({ smbCompression: e.target.checked })} />Compress network traffic if the server can</label>
      </details>

      <div className="result" aria-live="polite">
        {error && <p className="bad">{error}</p>}
        {preview && (
          <>
            <p><b>{size(preview.bytes)}</b> to write: {preview.newFiles.toLocaleString()} new, {preview.replaced.toLocaleString()} replaced, {preview.skipped.toLocaleString()} already there</p>
            {preview.shortOfSpace.map(([d, n]) => <p key={d} className="bad">{d} is {size(n)} short of space</p>)}
            {preview.problems.length > 0 && <Lines title={`${count(preview.problems.length, "problem")} found`} items={preview.problems} />}
            {preview.removed.length > 0 && <Lines title={`${count(preview.removed.length, "extra item")} to remove`} items={preview.removed} />}
          </>
        )}
      </div>

      <div className="go">
        <button className="primary" disabled={!ready || busy} onClick={begin}>{verbs[spec.operation]} files</button>
        <button disabled={!ready || busy} onClick={look}>{busy ? "Looking…" : "Preview"}</button>
        {naming === null
          ? <button className="quiet" disabled={!ready} onClick={() => setNaming(baseName(spec.sources[0] ?? ""))}>Save job</button>
          : (
            <form className="name" onSubmit={(e) => { e.preventDefault(); const name = naming.trim(); if (!name) return; void store([...saved.filter((j) => j.name !== name), { name, spec }]); setNaming(null); }}>
              <input autoFocus aria-label="Name for this job" value={naming} onChange={(e) => setNaming(e.target.value)} onKeyDown={(e) => e.key === "Escape" && setNaming(null)} />
              <button>Save</button>
            </form>
          )}
      </div>
    </aside>
  );
});

export function Lines({ title, items }: { title: string; items: string[] }) {
  return (
    <details className="more">
      <summary>{title}</summary>
      <ul className="lines">{items.slice(0, 200).map((x, i) => <li key={i}>{x}</li>)}</ul>
    </details>
  );
}
