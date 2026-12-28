// Canned backend for `npm run dev` in a plain browser. Never part of a build.
import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { blankSpec, type Job, type Snapshot } from "./api";

export function install() {
  mockWindows("main");
  const GB = 1024 ** 3;
  let done = 0, checked = 0, paused = false, t = 0;
  const snap = (o: Partial<Snapshot> = {}): Snapshot => ({
    paused, scanning: false, waiting: false, filesTotal: 4812, filesDone: Math.floor((done / (18 * GB)) * 4812), filesSkipped: 0, filesFailed: 0,
    bytesTotal: 18 * GB, bytesDone: done, bytesResumed: 0, verifyTotal: 18 * GB, verifyDone: checked, elapsedMs: t,
    active: [{ name: "2026/Batanes/A7C04213.ARW", done: 1, size: 2, verifying: false }], ...o,
  });
  setInterval(() => {
    if (paused) return;
    t += 200;
    done = Math.min(18 * GB, done + (380 + 120 * Math.sin(t / 2600) + 90 * Math.sin(t / 700)) * 2 ** 20 * 0.6);
    checked = Math.max(0, done - 1.6 * GB);
  }, 200);
  const spec = { ...blankSpec, sources: ["D:\\Photos"], destinations: ["E:\\Backup"] };
  const jobs = (): Job[] => [
    { id: 1, state: "done", spec, snapshot: snap({ filesDone: 20114, bytesDone: 41 * GB, elapsedMs: 97000, filesSkipped: 312 }), tuning: null, finishedAt: "", error: null, problems: [], hasReport: true },
    { id: 2, state: "problems", spec: { ...spec, sources: ["C:\\Users\\sam\\Documents"], destinations: ["\\\\nas\\home"] }, snapshot: snap({ filesDone: 812, bytesDone: 2 * GB, elapsedMs: 31000, filesFailed: 2 }), tuning: null, finishedAt: "", error: null, problems: [{ path: "Outlook/archive.pst", message: "The process cannot access the file because it is being used by another process. (os error 32)" }, { path: "taxes/2025.xlsx", message: "Access is denied. (os error 5)" }], hasReport: true },
    { id: 3, state: "running", spec, snapshot: snap(), tuning: "", finishedAt: null, error: null, problems: [], hasReport: false },
    { id: 4, state: "queued", spec: { ...spec, operation: "mirror", sources: ["D:\\Projects"], destinations: ["E:\\Projects", "F:\\Projects"] }, snapshot: null, tuning: null, finishedAt: null, error: null, problems: [], hasReport: false },
  ];
  mockIPC((cmd, args) => {
    const a = args as Record<string, string>;
    switch (cmd) {
      case "jobs": return jobs();
      case "job_action": paused = a.action === "pause"; return null;
      case "load_saved": return [{ name: "Nightly photos", spec }];
      case "startup_paths": return ["D:\\Photos\\2026", "C:\\Users\\sam\\Documents\\a-rather-long-file-name-for-a-document.docx"];
      case "path_info": return { path: a.path, isDir: true, exists: true, volume: { kind: a.path?.startsWith("D") ? "nvme" : "ssd", fileSystem: "NTFS" } };
      case "preview_job": return { newFiles: 1204, replaced: 3, skipped: 88, bytes: 4.2 * GB, removed: ["old/a.txt"], problems: [], shortOfSpace: [] };
      case "explorer_menu": return false;
      case "plugin:dialog|open": return ["E:\\Backup"];
      default: return null;
    }
  });
}
