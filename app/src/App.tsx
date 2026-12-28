import { getVersion } from "@tauri-apps/api/app";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { ask, open } from "@tauri-apps/plugin-dialog";
import { useCallback, useEffect, useRef, useState } from "react";
import { invoke, count, type Job, type ManifestResult } from "./api";
import Composer, { type ComposerHandle } from "./Composer";
import Transfer from "./Transfer";

const isActive = (j: Job) => j.state === "running" || j.state === "queued";

export default function App() {
  const [jobs, setJobs] = useState<Job[]>([]);
  const [lost, setLost] = useState(false);
  const [whenDone, setWhenDone] = useState("nothing");
  const [menu, setMenu] = useState<boolean | null>(null);
  const [check, setCheck] = useState<{ file: string; result?: ManifestResult; error?: string } | null>(null);
  const [dragging, setDragging] = useState<"from" | "to" | null>(null);
  const [version, setVersion] = useState("");
  const composer = useRef<ComposerHandle>(null);
  const live = useRef<Job[]>([]);
  live.current = jobs;

  const refresh = useCallback(async () => {
    try {
      setJobs(await invoke<Job[]>("jobs"));
      setLost(false);
    } catch {
      setLost(true);
    }
  }, []);

  useEffect(() => {
    let stop = false;
    const loop = async () => {
      await refresh();
      if (!stop) setTimeout(loop, live.current.some(isActive) ? 200 : 1000);
    };
    void loop();
    void invoke<boolean>("explorer_menu", { enable: null }).then(setMenu).catch(() => setMenu(null));
    void getVersion().then(setVersion).catch(() => {});
    void invoke<string[]>("startup_paths").then((p) => composer.current?.add("from", p));
    const offs = [
      listen<string[]>("paths", (e) => composer.current?.add("from", e.payload)),
      getCurrentWebview().onDragDropEvent((e) => {
        const p = e.payload;
        if (p.type === "leave") return setDragging(null);
        const at = document.elementFromPoint(p.position.x / devicePixelRatio, p.position.y / devicePixelRatio);
        const side = at?.closest("[data-drop='to']") ? "to" : "from";
        if (p.type === "drop") {
          setDragging(null);
          composer.current?.add(side, p.paths);
        } else setDragging(side);
      }),
      getCurrentWindow().onCloseRequested(async (e) => {
        if (!live.current.some(isActive)) return;
        const yes = await ask("Files are still being copied. You can continue the job the next time you open Slipstream.", {
          title: "Close Slipstream?", kind: "warning", okLabel: "Stop and close", cancelLabel: "Keep copying",
        });
        if (!yes) e.preventDefault();
        else for (const j of live.current.filter((j) => j.state === "running")) await invoke("job_action", { id: j.id, action: "pause" });
      }),
    ];
    return () => { stop = true; offs.forEach((o) => void o.then((f) => f())); };
  }, [refresh]);

  const act = async (id: number, action: string) => { await invoke("job_action", { id, action }); await refresh(); };

  const checkFile = async () => {
    const file = await open({ title: "Choose a checksum file", filters: [{ name: "Checksum files", extensions: ["xxh3", "blake3", "sha256", "sha1", "md5", "crc32"] }] });
    if (!file) return;
    setCheck({ file });
    try { setCheck({ file, result: await invoke<ManifestResult>("verify_manifest", { path: file }) }); }
    catch (e) { setCheck({ file, error: String(e) }); }
  };

  const active = jobs.filter(isActive);
  const past = jobs.filter((j) => !isActive(j)).reverse();

  return (
    <div className="shell">
      <Composer ref={composer} dragging={dragging} onStarted={refresh} />
      <main className="transfers">
        <header className="bar">
          <h1>Transfers</h1>
          {active.length > 0 && (
            <label className="inline">When finished
              <select value={whenDone} onChange={(e) => { setWhenDone(e.target.value); void invoke("set_when_done", { action: e.target.value }); }}>
                <option value="nothing">do nothing</option>
                <option value="sleep">put the PC to sleep</option>
                <option value="shutdown">shut down the PC</option>
              </select>
            </label>
          )}
        </header>
        {lost && <p className="notice bad" role="alert">Lost contact with the copy service. Restart Slipstream. Interrupted jobs can be continued.</p>}

        {jobs.length === 0 && (
          <div className="empty">
            <p>Nothing has been copied yet.</p>
            <p>Drop files into From, choose where they go, then start.</p>
          </div>
        )}
        {active.map((j) => <Transfer key={j.id} job={j} act={act} onEdit={(s) => composer.current?.load(s)} />)}
        {past.length > 0 && <h2>Earlier</h2>}
        {past.map((j) => <Transfer key={j.id} job={j} act={act} onEdit={(s) => composer.current?.load(s)} />)}

        <footer className="tools">
          <button className="quiet" onClick={checkFile}>Check files against a checksum file</button>
          {menu !== null && (
            <label className="tick">
              <input type="checkbox" checked={menu} onChange={async (e) => setMenu(await invoke<boolean>("explorer_menu", { enable: e.target.checked }))} />
              Show “Copy with Slipstream” when I right-click files
            </label>
          )}
          {version && <small className="version">Version {version}</small>}
        </footer>
        {check && (
          <div className="notice" role="status">
            <strong>{check.file.split("\\").pop()}</strong>
            {!check.result && !check.error && <p>Checking files…</p>}
            {check.error && <p className="bad">{check.error}</p>}
            {check.result && (
              <>
                <p>{count(check.result.ok, "file")} match, {check.result.changed.length} changed, {check.result.missing.length} missing, {check.result.unreadable.length} unreadable</p>
                {check.result.ok === 0 && check.result.missing.length > 0 && <p>No files found. Put the checksum file in the folder the files were copied to, then check again.</p>}
                <ul className="lines">
                  {check.result.changed.slice(0, 100).map((f) => <li key={"c" + f}>Changed: {f}</li>)}
                  {check.result.missing.slice(0, 100).map((f) => <li key={"m" + f}>Missing: {f}</li>)}
                  {check.result.unreadable.slice(0, 100).map((f) => <li key={"u" + f}>{f}</li>)}
                </ul>
              </>
            )}
            <button className="quiet" onClick={() => setCheck(null)}>Close</button>
          </div>
        )}
      </main>
    </div>
  );
}
