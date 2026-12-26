# Anque Video Converter

**English** | [简体中文](README.zh-CN.md) | [日本語](README.ja.md)

A Windows desktop app that batch-converts videos to multiple output formats. Version 1.1.2 is the current native **Rust + egui** release: multiple codecs, containers and an **Output template** picker with **H.264/AVC + AAC + MP4** as the default, frame-exact trim, target-size encoding, ordered merge, subtitles, interface scaling and Explorer integration, plus a native headless CLI and a standard Windows installer. The product and repository are named **Anque Video Converter** / `anque-video-converter`.

![Anque Video Converter, light theme](docs/screenshot-light-en.png)

## Headless command line (CLI)

The same `anque_video_converter.exe` now has a native, windowless CLI for all transcode work. `anque_video_converter.exe -h` prints help without creating a window; `formats`, `encoders`, `probe`, `subtitles`, `estimate`, `run` and the stateful `session` REPL cover inspection, every built-in task kind, per-file trim/subtitles, loudness, target size, ordered merge, progress, pause/resume/stop and exit codes. Plain double-click, no-argument launch and bare file paths still open the GUI as before. See [docs/CLI.md](docs/CLI.md) for the full reference.

```powershell
.\anque_video_converter.exe run "D:\clips\episode.mp4" --out "D:\out"
.\anque_video_converter.exe --help
```

## What it does

- **Two clear lists: Pending queue and Completed.** Add files, add a folder, drag files/folders/`list.txt` onto the window, or pass paths on the command line. New tasks wait in **Pending queue** with a neutral ring and the word **Pending** — nothing is called done before it has run. **Start Conversion** submits only that pending queue: finished files move to **Completed** with a green check and stay there as history, so pressing Start again never re-encodes them and you can add the next batch without clearing anything. Rows are compact (46 px pitch) so a dozen tasks fit in the default window, and an empty list yields its space to the full one.
- **Honest states, separate jobs.** Waiting = Pending (待转换), running = amber percentage, ETA and progress bar, success = green ✓ Completed (已完成) in the Completed list. A failure leaves the pending queue too and lands in Completed as a red ⚠ Failed row; right-click → **Retry conversion** moves only that failed task back to Pending. Clear Queue clears only pending tasks; Clear completed forgets only history. Neither touches files on disk.
- **Output settings in one column; the top red card is the Output template picker.** The card shows the current template as one plain phrase, e.g. **`H.264 MP4 👍`**: H.264 is the video codec and MP4 is the container, with no arrow between them — a template is one output choice, not “H.264 converted into MP4”. Recommended pairings end with a colored 👍 after the container. Click the label card to open the built-in templates grouped **H.264, H.265, AV1, VP9, Apple ProRes**. Each row shows only `codec container`; audio codec, bitrate and depth are fixed by the template and cannot be changed, so they are not displayed. A template decides video codec + container + audio codec; encoder, visual quality/ProRes profile, resolution, naming, concurrency and destination remain independent controls. The 10 built-ins: H.264 MP4, H.264 MKV (AAC); H.265 MP4, H.265 MKV (AAC); AV1 MP4, AV1 MKV (AAC), AV1 WebM (Opus); VP9 WebM, VP9 MKV (Opus); Apple ProRes MOV (PCM 24-bit). **Only H.264 MP4, H.265 MP4, AV1 MP4 and VP9 MKV carry 👍**; a selected recommended template shows the same mark on the red card, and the other six have none. WebM is never paired with AAC. **H.266/VVC is deliberately not offered in this round.** Your chosen template is remembered across launches. When the red card opens on the template saved last time, a small cream **Last used** tag sits right after its title; it clears as soon as you choose a different template this session. A fresh or old config that merely falls back to H.264 MP4 carries no tag.
- **Honest encoder detection, scoped to the chosen codec.** H.264 and H.265 try NVIDIA NVENC, AMD AMF, Intel QSV, then CPU libx264 / libx265; AV1 keeps NVENC / AMF / QSV / SVT-AV1 / libaom; VP9 uses CPU libvpx-vp9; ProRes uses CPU prores_ks. Every codec is test-run automatically at launch in the background, beginning with the restored template's codec, one encoder at a time; all verdicts are cached for the session, so switching templates reuses them, and a codec whose turn has not come yet jumps to the front of the queue, waiting at most for the one already in flight. Unavailable rows are greyed out and the first working backend is auto-selected. The H.264 software row `CPU (libx264)` carries a quiet `low speed` hint after its name, since pure CPU encoding is slower than the hardware rows above it. A compact **Re-detect** button at the right of the Acceleration heading asks for a fresh real trial run whenever you want — handy after installing or updating a GPU driver. The heading says “Checking encoders…” while the current codec is being trial-run. Your current encoder stays selected if it passes again; otherwise the first working one in preference order takes over once the pass finishes. Re-detect starts a fresh background pass over every codec, current one first, so later template switches use those new verdicts too.
- **Three lossy quality tiers; real profiles for ProRes.** High / Medium / Low change only the current video encoder's quality control, with Medium still the default. The fixed AAC/Opus audio bitrate follows the tier in the background at 192 / 128 / 96 kbps, but it is not an editable audio setting and is no longer displayed in the interface. With ProRes the quality slot becomes a 3×2 grid of **Proxy / LT / 422 / 422 HQ (default) / 4444 / 4444 XQ**. The 422 family is 10-bit 4:2:2; the 4444 family produces 12-bit 4:4:4 on the bundled FFmpeg 9.1, as verified by decoding real output. The sidebar shows a short summary of the active quality control, and the full actual command line remains in the log.
- **Output resolution presets.** Source keeps the frame untouched. 4K, 1080P, and 720P only scale down, preserve the aspect ratio, and keep dimensions even; they never upscale a smaller source.
- **Parallel conversion.** One to sixteen files at a time. Each running file gets its own percentage, smooth time estimate, and progress bar.
- **Immediate pause, same-process resume.** Pause freezes the live FFmpeg encoder processes for the whole batch in place and shows **Paused** at once. Resume unfreezes those same processes from the progress shown, with no rollback or re-encoding — including clips only a few seconds long. Frozen encoders still occupy memory and file handles. Unfinished progress lives only while the app stays open: Stop, closing the app, a crash or power loss discards it, while published files stay. Stop takes effect immediately without a confirmation dialog, including while paused; closing the window still asks first.
- **A batch ruler.** The footer shows overall progress, the parameters latched at Start, the elapsed time, and a large time-left readout. Press **Stop** to end the batch immediately.
- **Inline diagnosis and a separate log window.** A failed file becomes a red row in the Completed list; click **Failed** to expand its ffmpeg error in place, and the header's log button shows an error dot. **Show log** opens a separate native window with timestamped entries. Drag to select any text and press Ctrl+C to copy just that selection, or use **Copy all logs** for the whole log. Closing the window never stops the batch or discards history.
- **Workspace conveniences.** In the pending queue: Ctrl/Shift multi-select, Ctrl+A, Delete, arrow/Home/End navigation, right-click actions and double-click to reveal a source. In Completed: click **Completed** on a successful row (or right-click → **Show output file**) to reveal the output in Explorer, expand a failure to read its error, or retry a failed row from its context menu.
- **Three languages, two themes.** 简体中文 / 日本語 / English and a warm dark theme with a light alternative. Both follow the saved choice; language follows Windows on first launch.
- **Visible version, one-click upgrade.** The title bar always shows the current version. A static version manifest is read in the background at launch; when a newer release exists, an amber “Update v… available” pill appears. Click it to download the release installer and verify its size and SHA-256; the installer updates the app and restarts it, and the new version shows the upgrade result with release notes in the active language. If the download or launch fails, the current version stays in place and you can retry.

## Requirements

- Windows 10 or 11 (x86_64).
- No separate ffmpeg install is needed with the packaged release: ffmpeg is embedded inside `anque_video_converter.exe`.
- Hardware acceleration needs a GPU and driver that ffmpeg can drive. H.264/H.265 NVENC, AMF and QSV normally work on more machines than AV1 hardware encoding, which still needs recent hardware (for example RTX 40 series, RX 7000 series or Intel Arc). VP9 and ProRes use CPU software encoders only in this round; ProRes is an intra-frame mastering codec with very large files, intended for editing and finishing. Each codec has CPU backends when hardware is unavailable (libx264, libx265, libaom and so on, depending on the ffmpeg build).

ffmpeg is resolved in this order: `ffmpeg\ffmpeg.exe` beside the app → the embedded copy → the development vendor folder → `ffmpeg.exe` on `PATH`. The embedded copy is unpacked once under `%LOCALAPPDATA%\anque-video-converter\runtime\`.

## Output and safety

The destination defaults to `%USERPROFILE%\Videos`; type or choose another folder in **Save to**, and the choice is remembered. Originals are never renamed, changed, or deleted.

**File name** in Output settings offers two modes. The extension follows the chosen template: `.mp4`, `.mkv`, `.webm` or `.mov`. Original name keeps the source main name and swaps only the extension — no codec tag is inserted (`ep.mp4` → `ep.mp4`, `ep.mkv` → `ep.mp4` for the default H.264 MP4; `ep.mkv` → `ep.mov` for ProRes MOV). Random suffix keeps the template extension too. The table below uses the default `.mp4` as its example.

| Mode | Output name |
| --- | --- |
| Original name | `<name>.mp4` |
| 4-letter random suffix | `<name>-abcd.mp4` (each letter independently random, never digits or symbols) |
| Original name already taken | `<name> (2).mp4`, then `(3)`, … |
| Random suffix already taken | Draw four fresh letters again; never overwrite and never turn it into `(2)` |

- **Same-folder protection.** If the output folder is the same folder as the source of any unfinished task in the queue (pending, running or paused — completed history does not count), the whole batch is forced to the 4-letter random suffix mode. Original name is greyed out and cannot be clicked; hover it to see why. Moving the output folder elsewhere, or finishing/removing those queued tasks, makes Original name selectable again, but the selection does **not** switch back by itself — click Original name if you want it. Folder comparison on Windows ignores letter case, slash direction and a trailing separator.
- Every encode is written to a neutral private `<final>.part` work file first (`.av1part` in 1.0.4). Private video segments live in the hidden work folder; stream-copy assembly writes `<final><template extension>.part`, and only a complete encode is published to its final name. Publishing never replaces an existing file.
- **Post-encode integrity checks are optional and off by default.** Turn on **Verify finished files completely** in Settings (the gear button) to fully decode the finished output and count every video frame and audio sample for completeness. This is stricter, but adds substantial waiting time on long videos. With the default off, only those full-decode count passes are skipped: metadata and first-frame colour probes before encoding, automatic HDR→SDR mapping, FFmpeg failure detection, non-empty-output checks, target-size caps, final first-frame colour checks, and private staging with non-overwriting atomic publishing still run. Turning it on restores the strict count checks. The saved choice applies to every conversion entry point; the CLI only reads it.
- A failure or **Stop** removes the partial file. Canceled and not-yet-started items stay in the pending queue with the neutral **Pending** mark; failed attempts move to Completed as **Failed** (the error is kept there for inspection and retry). Successful rows in Completed are never submitted again by Start.
- Settings are applied as a snapshot when **Start** is pressed. Changing encoder, quality, or resolution during a batch is allowed and is labelled **Next batch**; the running batch keeps its original parameters. The output folder planned for a new batch is latched when it starts; editing the destination mid-run applies to files added afterwards.
- Media settings are chosen by the output template. The default is H.264/AVC video + AAC audio (still High 192, Medium 128, Low 96 kbps internally; audio quality is not shown in the interface) in faststart MP4; see above for the rest. Audio is encoded once per file (AAC to private M4A, Opus to Ogg, PCM to WAV) and only stream-copied at assembly. Video-only sources skip the audio pass for every template. MP4/MOV get faststart; MKV/WebM do not. Existing settings are still read from `%APPDATA%\anque_video_converter.json`; new keys `output_template` and `prores_profile` are additive, and old configs without a template key fall back to H.264 MP4. A valid saved `output_template` is restored and tagged **Last used** on the card until you choose differently in the current session; a missing, corrupt or unknown value is only a fallback and carries no tag.

## Version and updates

The current release is shown beside the wordmark in the title bar (for example `v1.0.4`) and again beside **Output settings**. At launch the app reads a static version manifest in the background. When it offers a higher semantic version, an amber **Update v1.0.5 available** pill appears next to the version. Clicking it shows download percentage, installing and restarting states; the relaunched version then presents **Update installed**, the version transition, and the release notes for your language. A failure opens a result dialog with the technical detail and a retry action.

- **A static JSON file, not the GitHub API.** The default feed is `https://raw.githubusercontent.com/tiny-andr/anque-video-converter/main/update.json`, a plain file in this repository served by a static CDN — no REST/GraphQL API calls, API rate limits, tokens or account. See [DEVELOPMENT.md](DEVELOPMENT.md) for the schema, publishing checklist and self-hosted mirrors. Set `ANQUE_UPDATE_URL` at runtime to point at another feed, or `ANQUE_UPDATE_MANIFEST_URL` when compiling a custom default.
- **Verified before it is handed to the installer.** The manifest's `downloads.windows-x86_64` entry names this release's installer (`AnqueVideoConverter-v<version>-win-x64.exe`; the `version` field itself stays plain `x.y.z`) and pins its byte size and SHA-256. The download streams into `%LOCALAPPDATA%\anque-video-converter\updates\<version>\`; byte count, SHA-256 and the `MZ` header must match the manifest, the asset name must follow the release naming rule exactly, and the URL must end in that same name. Before anything runs, the staged file's length and SHA-256 are checked again. The app then starts the verified Inno Setup installer with `/SILENT /NORESTART /WAITPID=<app pid> /RELAUNCH=1` and exits through its normal window-close path. Setup waits for that process to end before updating the installed files, then relaunches the new version with a one-time hand-off report; the new version shows **Update installed** and the release notes. A later launch removes the spent installer from `updates\` once Setup has released it, and a normal relaunch does not replay the dialog. The app never renames or overwrites its own exe.
- **Never interrupts an encode.** Clicking upgrade during a batch asks you to finish or stop it first; a new conversion cannot start while an update is being installed. Transport must be HTTPS (plain HTTP loopback is allowed only for local tests); every redirect is re-checked and cannot downgrade to insecure HTTP.
- **Per-user install and privacy.** The installer upgrades the current user's own installation (`%LOCALAPPDATA%\Programs\Anque Video Converter`) and leaves settings and user data alone. If the installer cannot be started or the running app does not exit in time, the update stops and the current version stays usable. Update requests carry only a generic `User-Agent`; no settings, filenames, device identifiers, uploads, telemetry, accounts or paid features are involved.

## Keyboard and mouse

| Action | How |
| --- | --- |
| Add videos | **Add Files**, drag and drop, or pass files/folders on the command line |
| Add a folder tree | **Add Folder**, or drop a folder |
| Load a list | **Load list.txt** or drop a `.txt` (one path per line, relative paths and `#` comments supported) |
| Change output template | Click the oxidized-red label card at the top of the sidebar; or Tab to it and press Enter/Space, use arrow keys to move the highlight, Enter/Space to choose, Escape/Tab or a click outside to close |
| Re-detect acceleration encoders | Click **Re-detect** at the right of the Acceleration heading, or focus it and press Enter/Space. While the current codec's real trial encodes run, the button is replaced by “Checking encoders…” |
| Select pending rows | Click a row in Pending queue; Ctrl+click to toggle; Shift+click for a range; Ctrl+A selects all pending rows |
| Move / remove pending | Arrow keys, Home/End; Delete removes selected pending rows when idle; Space toggles the focused row. Completed rows are history and are not multi-selected |
| Pending row actions | Right-click for Remove from queue / Show in folder / Copy path / Clear Queue / Open output folder |
| Completed row actions | Right-click a finished row for Show output file (success) or Retry conversion (failure), Show in folder, Copy path, Remove from completed, Clear completed, Open output folder |
| Reveal output | Click green **Completed** on a row in the Completed list, double-click it, or right-click → **Show output file** |
| Read an error | Click red **Failed** on a Completed row to expand or collapse its ffmpeg error in place |
| Retry a failure | Right-click the red **Failed** row → **Retry conversion**; it returns to Pending queue as Pending |

## Build from source

Prerequisites: a recent Rust toolchain (stable, 1.85+; developed with 1.100), the MSVC C++ build tools, Python 3 only for the ffmpeg fetch helper, and Inno Setup 6 for `build.bat` to produce the Windows installer.

```bat
python vendor\fetch_ffmpeg.py
cargo run --release --features bundled
```

- `--features bundled` embeds `vendor\ffmpeg\ffmpeg.exe` into the executable. The fetch script downloads a pinned release and verifies its SHA-256.
- `cargo run` (debug) or `cargo build --release` without the feature builds a smaller app that uses the verified vendor binary during development, or an ffmpeg beside the exe / on `PATH`.
- `build.bat` fetches ffmpeg, builds with `bundled`, and builds the Windows installer `dist\AnqueVideoConverter-v<version>-win-x64.exe` with Inno Setup 6 (`dist\` contains only the installer; per-user install, Start Menu shortcut, optional desktop shortcut and uninstaller).
- `cargo test --offline` runs the unit and integration tests (core parameters, naming, progress parsing, settings, i18n, the no-overwrite publish path, and the updater's static manifest naming, streaming download, verification, installer hand-off, stale-staging cleanup and result report).

See [DEVELOPMENT.md](DEVELOPMENT.md) for the Rust module map, design notes, and verification details.

## More screenshots

All captures show the packaged release build in its start state.

| Dark | Light |
| --- | --- |
| ![Dark, Chinese](docs/screenshot-dark-zh.png) | ![Light, Chinese](docs/screenshot-light-zh.png) |
| ![Dark, Japanese](docs/screenshot-dark-ja.png) | ![Light, Japanese](docs/screenshot-light-ja.png) |
| ![Dark, English](docs/screenshot-dark-en.png) | ![Light, English](docs/screenshot-light-en.png) |

## License

[MIT](LICENSE). The bundled ffmpeg is **GPLv3** (© the FFmpeg developers) and is embedded in packaged builds; its license and build information are staged beside the executable by `build.bat`.