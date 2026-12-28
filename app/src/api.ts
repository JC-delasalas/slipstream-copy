import { invoke as tauriInvoke } from "@tauri-apps/api/core";

export type Operation = "copy" | "move" | "mirror";
export type Conflict = "update" | "newer" | "overwrite" | "skip" | "keepBoth";
export type Verify = "off" | "destination" | "both";

export interface Spec {
  operation: Operation;
  sources: string[];
  destinations: string[];
  contentsOnly: boolean;
  conflict: Conflict;
  verify: Verify;
  hash: string;
  filters: {
    include: string[]; exclude: string[];
    minSize: number | null; maxSize: number | null;
    newerThanDays: number | null; olderThanDays: number | null;
  };
  removal: "archive" | "permanent";
  permissions: boolean;
  checksums: boolean;
  speedLimit: number | null;
  smbCompression: boolean;
  driveMode: "auto" | "hardDisk" | "sameHardDisk" | "parallel";
}

export interface Volume { kind: "nvme" | "ssd" | "hardDisk" | "network" | "other"; fileSystem: string }
export interface PathInfo { path: string; isDir: boolean; exists: boolean; volume: Volume | null }

export interface Snapshot {
  paused: boolean; scanning: boolean; waiting: boolean;
  filesTotal: number; filesDone: number; filesSkipped: number; filesFailed: number;
  bytesTotal: number; bytesDone: number; bytesResumed: number;
  verifyTotal: number; verifyDone: number; elapsedMs: number;
  active: { name: string; done: number; size: number; verifying: boolean }[];
}

export type JobState = "queued" | "running" | "done" | "problems" | "stopped" | "interrupted";
export interface Job {
  id: number; state: JobState; spec: Spec; snapshot: Snapshot | null; tuning: string | null;
  finishedAt: string | null; error: string | null;
  problems: { path: string; message: string }[]; hasReport: boolean;
}

export interface Preview {
  newFiles: number; replaced: number; skipped: number; bytes: number;
  removed: string[]; problems: string[]; shortOfSpace: [string, number][];
}
export interface ManifestResult { ok: number; changed: string[]; missing: string[]; unreadable: string[] }
export interface SavedJob { name: string; spec: Spec }

export const invoke = <T>(cmd: string, args?: Record<string, unknown>) => tauriInvoke<T>(cmd, args);

export const blankSpec: Spec = {
  operation: "copy", sources: [], destinations: [], contentsOnly: false, conflict: "update",
  verify: "destination", hash: "xxh3",
  filters: { include: [], exclude: [], minSize: null, maxSize: null, newerThanDays: null, olderThanDays: null },
  removal: "archive", permissions: false, checksums: false, speedLimit: null, smbCompression: false, driveMode: "auto",
};

export function size(n: number): string {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < 4) { n /= 1024; i++; }
  return `${i === 0 || n >= 100 ? Math.round(n) : n.toFixed(1)} ${units[i]}`;
}
export function duration(sec: number): string {
  const s = Math.max(0, Math.round(sec));
  if (s < 60) return `${s} s`;
  if (s < 3600) return `${Math.floor(s / 60)} min ${s % 60} s`;
  return `${Math.floor(s / 3600)} h ${Math.floor((s % 3600) / 60)} min`;
}
export const count = (n: number, one: string, many = one + "s") => `${n.toLocaleString()} ${n === 1 ? one : many}`;
export const baseName = (p: string) => p.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || p;
