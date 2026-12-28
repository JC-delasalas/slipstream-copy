import { save } from "@tauri-apps/plugin-dialog";
import { useEffect, useRef, useState } from "react";
import { baseName, count, duration, invoke, size, type Job, type Spec } from "./api";
import { Lines } from "./Composer";

const doing = { copy: "Copying", move: "Moving", mirror: "Mirroring" };
const did = { copy: "Copied", move: "Moved", mirror: "Mirrored" };

function title(j: Job): string {
  const [first] = j.spec.sources;
  const what = j.spec.sources.length === 1 ? baseName(first ?? "") : count(j.spec.sources.length, "item");
  const where = j.spec.destinations.length === 1 ? baseName(j.spec.destinations[0] ?? "") : count(j.spec.destinations.length, "place");
  const verb = j.state === "running" ? doing[j.spec.operation] : j.state === "done" ? did[j.spec.operation]
    : { copy: "Copy", move: "Move", mirror: "Mirror" }[j.spec.operation];
  return `${verb} ${what} to ${where}`;
}

interface Point { at: number; rate: number }

/** Speed, sampled against how far the job has got. */
function useRate(j: Job) {
  const mem = useRef({ t: 0, copied: 0, checked: 0, rate: 0, work: 0, points: [] as Point[] });
  const [, bump] = useState(0);
  const s = j.snapshot;
  useEffect(() => {
    if (!s || j.state !== "running") return;
    const m = mem.current;
    const copied = s.bytesDone - s.bytesResumed;
    const dt = (s.elapsedMs - m.t) / 1000;
    if (dt < 0.15) return;
    if (m.t > 0 && !s.paused) {
      // A failed attempt is taken back from the totals, so changes can be negative.
      const now = Math.max(0, copied - m.copied) / dt;
      const all = Math.max(0, copied - m.copied + s.verifyDone - m.checked) / dt;
      const k = 1 - Math.exp(-dt / 1.2);
      m.rate = m.rate ? m.rate + (now - m.rate) * k : now;
      m.work = m.work ? m.work + (all - m.work) * k : all;
      const last = m.points[m.points.length - 1];
      if (s.bytesDone > (last?.at ?? -1)) m.points.push({ at: s.bytesDone, rate: m.rate });
      if (m.points.length > 800) m.points = m.points.filter((_, i) => i % 2 === 1);
    }
    Object.assign(m, { t: s.elapsedMs, copied, checked: s.verifyDone });
    bump((n) => n + 1);
  }, [s?.elapsedMs, j.state]); // eslint-disable-line
  return mem.current;
}

/** The progress bar is the speed graph: it fills from the left, as high as the copy was fast. */
function Stream({ job, points }: { job: Job; points: Point[] }) {
  const s = job.snapshot!;
  const W = 1000, H = 100;
  const total = Math.max(1, s.bytesTotal);
  const pct = s.bytesTotal ? (s.bytesDone / total) * 100 : 0;
  const top = Math.max(1, ...points.map((p) => p.rate)) * 1.15;
  const xy = points.map((p) => `${((p.at / total) * W).toFixed(1)},${(H - (p.rate / top) * H).toFixed(1)}`);
  const end = (s.bytesDone / total) * W;
  const lastY = xy.length ? xy[xy.length - 1]!.split(",")[1] : H;
  const firstY = xy.length ? xy[0]!.split(",")[1] : H;
  const checked = s.verifyTotal ? (s.verifyDone / s.verifyTotal) * 100 : 0;
  return (
    <div className={`stream ${s.paused || s.waiting ? "still" : ""}`} role="progressbar" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(pct)} aria-label="Copied">
      <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" aria-hidden>
        <rect className="reach" x="0" y="0" width={end} height={H} />
        {xy.length > 0 && <path className="flow" d={`M0,${H} L0,${firstY} L${xy.join(" L")} L${end},${lastY} L${end},${H} Z`} />}
      </svg>
      {s.verifyTotal > 0 && <div className="checked" style={{ width: `${checked}%` }} />}
    </div>
  );
}

interface Props { job: Job; act: (id: number, action: string) => Promise<void>; onEdit: (s: Spec) => void }

export default function Transfer({ job, act, onEdit }: Props) {
  const m = useRate(job);
  const [note, setNote] = useState("");
  const s = job.snapshot;
  const running = job.state === "running";
  const left = s ? s.bytesTotal + s.verifyTotal - s.bytesDone - s.verifyDone : 0;

  const report = async (sums: boolean) => {
    const ext = sums ? job.spec.hash : "html";
    const path = await save({
      title: sums ? "Save checksums" : "Save report", defaultPath: sums ? `${job.spec.destinations[0]!.replace(/[\\/]+$/, "")}\\checksums.${ext}` : "Copy report.html",
      filters: sums ? [{ name: "Checksum file", extensions: [ext] }] : [{ name: "Web page", extensions: ["html"] }, { name: "Spreadsheet", extensions: ["csv"] }, { name: "JSON", extensions: ["json"] }],
    });
    if (!path) return;
    try { await invoke("export_report", { id: job.id, path }); setNote(`Saved to ${path}`); }
    catch (e) { setNote(String(e)); }
  };

  const status = (() => {
    if (job.state === "queued") return "Waiting for another job on the same drive";
    if (job.state === "interrupted") return "Slipstream closed before this finished. Continue to pick up where it stopped.";
    if (!s) return job.error ?? "";
    if (running) {
      if (s.waiting) return "The drive or network share has gone. Waiting for it to come back.";
      if (s.paused) return `Paused at ${size(s.bytesDone)} of ${size(s.bytesTotal)}`;
      const eta = !s.scanning && m.work > 0 ? `, ${duration(left / m.work)} left` : "";
      return `${size(s.bytesDone)} of ${size(s.bytesTotal)}${s.scanning ? " so far" : ""}${eta}`;
    }
    const secs = s.elapsedMs / 1000;
    const speed = secs > 0.5 ? ` at ${size(s.bytesDone / secs)}/s` : "";
    const bits = [`${count(s.filesDone, "file")}, ${size(s.bytesDone)} in ${duration(secs)}${speed}`];
    if (s.filesSkipped) bits.push(`${s.filesSkipped.toLocaleString()} already there`);
    if (s.filesFailed) bits.push(`${s.filesFailed.toLocaleString()} failed`);
    if (job.state === "done" && job.spec.verify !== "off" && s.filesDone) bits.push("all copies match");
    if (job.state === "stopped") bits.push("stopped early");
    return bits.join(", ");
  })();

  const file = s?.active[0];
  return (
    <article className={`transfer ${job.state}`}>
      <div className="row">
        <h3 title={`${job.spec.sources.join("\n")}\n\nto ${job.spec.destinations.join("\n")}`}>{title(job)}</h3>
        {running && s && <output className="speed">{s.paused || s.waiting ? "0 MB" : size(m.rate)}<small>/s</small></output>}
      </div>
      {running && s && <Stream job={job} points={m.points} />}
      <div className="row under">
        <p className={`status ${!s && job.error ? "bad" : ""}`}>{status}{running && s && s.verifyTotal > 0 && !s.waiting && <span className="key">{size(s.verifyDone)} checked</span>}</p>
        {running && s && <p className="files">{(s.filesDone + s.filesSkipped + s.filesFailed).toLocaleString()} of {s.filesTotal.toLocaleString()} files</p>}
      </div>
      {running && file && <p className="now" title={file.name}>{file.verifying ? "Checking" : "Copying"} {file.name}</p>}
      {job.error && s && <p className="bad">{job.error}</p>}
      {s && s.bytesResumed > 0 && <p className="now">{size(s.bytesResumed)} was already there from last time</p>}
      {job.problems.length > 0 && <Lines title={`Show ${count(job.problems.length, "problem")}`} items={job.problems.map((p) => `${p.path}: ${p.message}`)} />}
      <div className="acts">
        {running && s && <button onClick={() => act(job.id, s.paused ? "resume" : "pause")}>{s.paused ? "Resume" : "Pause"}</button>}
        {(running || job.state === "queued") && <button onClick={() => act(job.id, "stop")}>{running ? "Stop" : "Cancel"}</button>}
        {running && (
          <label className="inline">Limit
            <select value={job.spec.speedLimit ?? 0} onChange={(e) => void invoke("set_limit", { id: job.id, limit: +e.target.value || null })}>
              <option value={0}>none</option>
              {[...new Set([10, 25, 50, 100, 250, ...(job.spec.speedLimit ? [job.spec.speedLimit / 1048576] : [])])].sort((a, b) => a - b)
                .map((n) => <option key={n} value={n * 1048576}>{Math.round(n)} MB/s</option>)}
            </select>
          </label>
        )}
        {(job.state === "stopped" || job.state === "interrupted") && <button className="primary" onClick={() => act(job.id, "again")}>Continue</button>}
        {job.state === "problems" && <button className="primary" onClick={() => act(job.id, "again")}>Try again</button>}
        {job.state === "done" && <button onClick={() => act(job.id, "again")}>Run again</button>}
        {!running && job.state !== "queued" && <button className="quiet" onClick={() => onEdit(job.spec)}>Edit as new</button>}
        {job.hasReport && <button className="quiet" onClick={() => report(false)}>Save report</button>}
        {job.hasReport && (job.spec.verify !== "off" || job.spec.checksums) && <button className="quiet" onClick={() => report(true)}>Save checksums</button>}
        {!running && job.state !== "queued" && <button className="quiet" onClick={() => act(job.id, "remove")}>Clear</button>}
      </div>
      {note && <p className="now" role="status">{note}</p>}
    </article>
  );
}
