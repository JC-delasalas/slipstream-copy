# Slipstream

A fast file copier for Windows, written in Rust. There is a desktop app (`Slipstream.exe`) and a command-line tool (`slip.exe`), and both use the same copy engine.

![Slipstream copying 5,121 files at 332 MB/s, with the speed graph filling in as the copy goes](docs/screenshot.png)

It is an original program. The feature list was drawn up from the public documentation and visible behaviour of TeraCopy and FastCopy. It contains none of their code and does not touch their licensing.

## Install

For 64-bit Windows 10 and 11. Get both downloads from the [latest release](../../releases/latest).

- **Installer:** run `Slipstream_0.9.0_x64-setup.exe`. It installs for the current user, so no administrator is needed. If Microsoft's WebView2 runtime is missing, setup downloads it; Windows 11 already has it.
- **Portable:** unzip `Slipstream_0.9.0_x64-portable.zip` and run `Slipstream.exe`. Keep the files together.

The programs are not code-signed yet, so Windows SmartScreen may say it does not recognise the app. To check that a download is intact, compare it with `SHA256SUMS.txt`:

```powershell
Get-FileHash .\Slipstream_0.9.0_x64-setup.exe
```

Running a newer installer upgrades in place and keeps saved jobs. Remove Slipstream from Windows Settings, under Installed apps. That also removes its right-click entry.

`slip.exe` is installed to `%LOCALAPPDATA%\Slipstream`, which is not on the PATH. Slipstream has no accounts, tracking or update check.

## What it does

| Feature | Elsewhere |
|---|---|
| Copy to several destinations from a single read | TeraCopy Pro |
| Skip lists, size and date filters | TeraCopy Pro |
| Saved jobs | TeraCopy Pro |
| HTML, CSV and JSON reports | TeraCopy Pro (HTML, CSV) |
| Read both sides back from the drive to check a copy (`--verify=both`) | Similar to FastCopy Pro's Perfect Verify |
| Resume partway through a large file, even after a crash | |
| Settings chosen for the type of each drive | |
| Jobs on separate drives run together, jobs sharing a drive wait | |
| Mirror moves removed files to `.slip-removed` instead of deleting them | |
| Pause, live speed limit, retries, waiting for a lost drive or share | |
| Checksum files: xxh3, blake3, sha256, sha1, md5, crc32 | |

A file being copied is named `.slip-partial` and takes its real name only when it is complete, so an unfinished copy never looks finished. Move checks each copy before deleting the original.

## Command line

```powershell
slip copy D:\Photos E:\Backup --verify
slip copy D:\Photos E:\Backup --also-to \\nas\photos --verify --report report.html
slip move D:\Old E:\Archive
slip mirror D:\Work \\nas\work --exclude node_modules --dry-run
slip check E:\Backup\photos.sha256
slip drive D:\
```

`slip copy --help` lists every option. Exit codes: 0 all good, 1 some files failed, 2 the job could not start, 130 stopped.

Paths in a checksum file are relative to the folder the checksum file is in, so keep it beside the copied files.

## Speed

Seconds until the data was on the drive, median of 3 runs. Lower is better. Laptop with an i5-12450H, NVMe drive C:, SATA SSD D:, Windows Defender on.

| Test | Slipstream | Slipstream, checked | robocopy /MT | robocopy /J | TeraCopy |
|---|---|---|---|---|---|
| 2 large files, 6.4 GB, C: to C: | **6.5** | | 16.2 | 9.3 | 19.7 |
| 2 large files, 6.4 GB, C: to D: | 28.9 | 43.4 | 29.4 | 29.0 | 30.5 |
| 5,121 mixed files, 4.2 GB, C: to D: | **9.5** | | 11.5 | 15.2 | 13.4 |
| 20,000 small files, 348 MB, C: to D: | 4.5 | 8.9 | **3.7** | | 18.8 |
| 2 large files over a network share* | **14.1** | | 22.6 | 15.2 | |
| 20,000 small files over a network share* | **27.6** | | 40.0 | 93.3 | |

\* The share was on the same PC, so this measures file-sharing overhead, not a real network.

How to read these:

- Individual runs varied a lot. One Slipstream run of the C: to D: large test took 85 s against a median of 29 s, probably because the SATA drive slows down after long writes. Treat small gaps as ties.
- C: to D: with large files is a tie. The drive is the limit there.
- robocopy /MT is about 20% faster for many tiny files between local drives.
- FastCopy was not installed, so it was not measured.

## Not tested, not included

Built but never run on real hardware or in real conditions:

- Hard disks. Their mode was only tested by forcing it on an SSD.
- A real network, SMB compression, and reconnecting after a drive or share disappears.
- ReFS block cloning.
- Sleep or shut down when finished. Off by default.
- Windows 10, and Windows on ARM. All testing was on one Windows 11 PC.

Not included: copying files another program has locked open (shadow copies), automatic updates.

## Build

Needs Rust 1.101 with the `x86_64-pc-windows-gnu` target, w64devkit, and Node.

```powershell
cd app; npm install; npm run build; cd ..
cargo build --release -p slip
cargo build --release -p slipstream-app --features custom-protocol
cargo test --workspace
```

If linking fails on `-lgcc_eh`, add an empty `libgcc_eh.a` to w64devkit's gcc library folder. If it fails on long paths, set `CARGO_TARGET_DIR` to a short one.

### Test

```powershell
cargo test --workspace
cd app; npx playwright test; cd ..
.\scripts\test-installer.ps1 -Setup .\release\Slipstream_0.9.0_x64-setup.exe
```

Playwright opens the real program and copies real files. Close Slipstream first. Set `SLIPSTREAM_EXE` to test an installed copy.

### Release

Set the same version in `Cargo.toml`, `app/package.json` and `app/src-tauri/tauri.conf.json`, then run `node scripts/release.mjs`. It writes the installer, the portable zip and their checksums to `release`, and stops if a program contains the builder's user name. Put the release text in `docs/release-notes`.

### Layout

| Folder | Contents |
|---|---|
| `crates/engine` | The copy engine, its tests, and the benchmark (`examples/bench.rs`) |
| `crates/cli` | `slip` |
| `app` | The desktop app: Tauri 2, React, TypeScript |
| `scripts` | Release build, licence list and installer test |

## Licence

MIT. The libraries it uses are listed in `THIRD-PARTY-LICENSES.txt`, installed with the app.
