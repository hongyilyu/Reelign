# Reelign

*Subtitles that fit your cut.*

**MVP plan for macOS and Linux** · [Decisions](DECISIONS.md) · [Engineering plan](DESIGN.md) · [Glossary](GLOSSARY.md)

Reelign is a desktop application in development for finding and synchronizing existing subtitles across a movie and TV library.

## Run Reelign

Use stable Rust with Cargo and a native build toolchain. Install FFmpeg with both `ffmpeg` and `ffprobe` on your PATH. The desktop targets macOS and Linux. On Linux, use a Wayland or X11 session with a working desktop file picker.

```sh
cargo run --locked -p reelign-ui
```

### Sync subtitles to a video

1. Select **Choose video** or pass a local movie or episode path to the executable. Reelign looks beside it and in nearby `Subs` and `Subtitles` folders for matching SRT, ASS and SSA files. Both discovery modes skip hidden sidecars, including metadata files created by macOS. For movies, use the video basename followed by language and role tags, as in `Film.en.sdh.srt`. This keeps sequels such as `Film 2.en.srt` separate. Reelign also checks embedded SubRip, MOV text, WebVTT, ASS and SSA tracks. It needs no library setup or synchronized SRT.
2. If there is one audio track and subtitles were found, analysis starts immediately. For multiple tracks, use **Next track** to select the dialogue, then **Check subtitles**. Use **Choose subtitles** when nothing matched, or **Add subtitles** to compare other releases with the same video.
3. For SRT, select **Inspect** for a reliable match, **Review timing** for estimated section shifts or **Adjust timing** to set a delay yourself. A positive shift displays lines later. A negative shift displays them earlier.
4. Check the proposed times and select **Save synced copy** or **Save reviewed copy**. Choose a new filename. Reelign preserves SRT text and line breaks and refuses to overwrite files. Nothing is saved automatically.

ASS and SSA tracks are read-only. Local scripts can use UTF-8, or UTF-16 with a byte order mark. Inspect the original dialogue with its styling tags and line escapes. Zero-duration events and lines containing only formatting or whitespace are skipped during analysis. Reelign keeps the script intact and does not render timed effects or export styled tracks as SRT.

### Search optional sources

[Configure OpenSubtitles, SubDL or Plex](SOURCES.md) to enable **Search sources** for a video. **Retry sources** keeps successful results and retries failed lookups. Use **F6** to search or retry when the corresponding button is available. Use **Alt+Up** and **Alt+Down** to scroll the source summary. Plex can identify the exact edition and the connected user's selected track. Optional Plex on-demand listings show how many offers exist. Only retrieved text can be compared. All services are off by default.

### When a single correction fails

A different edit can require different delays in different scenes. If there is no embedded timing guide, Reelign can use **Detected speech** to suggest a shift for one sustained change and a return to the original delay. Check the first and last lines of the section against the video before choosing **Save reviewed copy**. A short exchange, background noise or two plausible boundaries can leave the timing uncertain.

For embedded text, Reelign first checks the track against speech and applies any measured correction to its timestamps. It can then use those times to suggest section shifts for another track. Blu-ray PGS image timestamps can also provide estimates for review. Reelign cannot read the words in these images or verify their timing against the dialogue. If the speed differs and every start and end matches after scaling, the preview shows a multiplier such as ×1.041667. The adjustment buttons shift the lines after scaling. Conflicting estimates leave the adjustment to you. **Next section** jumps to each change. Use the one-second and 50 ms controls to adjust the displayed range. **Reset** restores that range's original estimate. If the final line extends past the video, the preview indicates that its end will be shortened to the video runtime.

When Reelign cannot identify the section shifts, **Adjust timing** applies a manual shift to the whole file. Try another file if different sections need different changes. A conflicting episode number blocks correction. Timing alone cannot confirm episode identity or translation quality. The app analyzes speech locally without transcription or translation. Music and sound effects can make speech detection unreliable. Even a good match can miss an isolated line or a brief edit. Check the timing on both sides of scene changes before saving.

The automatic speech comparison covers shifts up to two minutes in either direction and one playback speed adjustment of up to 5%. It needs at least nine distinct dialogue intervals spanning 20 seconds. It checks short stretches throughout the video for matching speech starts. When the evidence is weak or a scene changes timing, the app asks you to review it. Use numbered SRT entries with comma-separated milliseconds, for example `00:00:05,200 --> 00:00:07,772`. The limits are 4 MiB per subtitle and 16 MiB of successfully parsed subtitles per batch. Video size does not count toward either limit. Decoding stops after 12 hours of audio. An audio or embedded subtitle read times out after 90 seconds without data.

Use Tab and Shift+Tab to move between files, Enter to inspect, arrow or page keys to scroll and Escape to return or cancel analysis.

### Browse a library

1. Select **Library**, then **Add folders**. Select one or more local folders or mounted shares together. You can add more later in **Folders**. You can also pass a directory to the executable. Reelign scans subfolders and skips symlinks, hidden entries, common system and disc-layout folders, and videos named `sample`. Open **Folders** to rescan after adding or changing files.
2. Open **Movies** to see each movie and its editions. Open **TV shows** to browse a series by season and episode. Filenames such as `Film (2025) Extended.mp4` and `Harbor.S02E03.1080p.mkv` give Reelign grouping hints. Seasons can span folders. Movies without a year group as editions only within one folder, since names such as `trailer` often repeat. A tag like `S2025E03` names a year-numbered season. An episode marked `E03` without a season hint appears under **No season number**, separate from specials and season one. A bare leading number counts as an episode only directly inside a season folder. Unnumbered files and numbered extras in its subfolders appear separately under **TV shows** → **No episode number**. The same episode in two folders counts once and lists both files as editions. If a folder and a filename disagree about the show, check the paths marked **Verify identity**. Two shows with identical names and no year or other distinguishing information can still be grouped together.
3. Open **Targets** to select one or more tracks, then **Apply targets**. English is the default. **Chinese + English** requests one bilingual file. **Simplified or bilingual** prefers a Simplified Chinese tag with a bilingual fallback. Changing the selection resets library checks and keeps previously inspected cue data available.
4. Select **Check remaining** at the library, series, season, movie or episode level. Select **Review**, **Missing** or **Blocked** to list affected titles. Select the filter again to clear it. **Retry blocked** retries failed reads. **Recheck** includes completed editions in the current selection and picks up new sidecars. Rescan after replacing a video or reconnecting a changed mount. Previous evidence stays available during retries. Only completed items count toward the **Review** and **Missing** filters.
5. Open an edition and select **Inspect** to see the stored subtitle text and original and proposed times. **Next candidate** cycles through files and streams. **Open video** opens the single-video workflow for adjustments and explicit export. Timing estimates based on section shifts still need human review.

**Cancel all** stops unfinished checks until you choose **Resume** or check those items again. Quitting without canceling lets the app resume automatically on the next launch. An interrupted edition starts again. Completed editions remain available offline.

Open **Settings** from the launch screen or library with **Ctrl+,** on Linux or **⌘,** on macOS. Type a positive whole number under **Videos checked at a time** and choose **Save** or press Enter. Escape discards the edit. Reelign remembers the count locally and uses it for the next batch. To change an active batch, save the new count, then choose **Cancel all** and **Resume**.

The default is one video at a time. Checks run on this computer. More simultaneous checks use more CPU and memory and can increase network traffic when reading from a mounted share. Optional library searches still run one at a time. If Laravel’s queue cannot represent a count, Settings explains why and keeps your previous choice.

A failed scan leaves the previous catalog intact. If a successful rescan cannot find a file, its entry becomes **Unavailable**. This also applies if a previously detected subtitle disappears, even before the first check. If a video changes size or modification time, Reelign protects any saved check by marking the edition unavailable. With no saved results, audio information or cues, a rescan picks up the change automatically. This covers a copy that finishes after the first scan. Stored cues remain inspectable and unavailable editions stay out of progress and new checks. Restore the original files and rescan to reconnect. After intentionally deleting or replacing files, reconnect any other offline shares in the folder and rescan first. Then open **Folders** and confirm **Remove unavailable** for that folder. This discards entries and checks except those with a pending save, saved copy or undo history for a current copy. Verify interrupted operations and undo saved copies before removing those entries. Rescan to import replacements.

When selecting nested folders together, the parent covers its subfolders. Reelign rejects a new folder that overlaps a saved one. A stalled mount can delay folder changes. You can still cancel checks during a scan.

Library checks use the default audio stream. By default they check only nearby files and embedded tracks. To include [configured sources](SOURCES.md) in queued checks, set `"library": true` in `sources.json`. Folder scans stay local. An incomplete search is **Blocked**. You can inspect available cues offline and use **Retry blocked** to retry failed sources. **Missing** means a completed search found no matching subtitle. File and stream tags are hints, so every match needs review. Checking never writes subtitles automatically.

Reelign stores folder paths, check requests, results and preview text in SQLite at `$XDG_DATA_HOME/reelign/reelign.sqlite` on Linux (by default `~/.local/share/reelign/reelign.sqlite`) or `~/Library/Application Support/reelign/reelign.sqlite` on macOS. **Forget** removes that folder's catalog and undo records and leaves its files in place, including any hidden backups. Verify interrupted saves first. If the original folder or a required backup is permanently gone, an unverified copy may prevent removal of one edition. **Forget** discards the history for the entire folder. Adding it again skips marked copies and leaves their names occupied.

### Save a reviewed library result

1. Open a checked edition and select **Inspect**. Compare the source, language, text and proposed times. Use **Next candidate** to compare alternatives. A playable track with no proposed change needs no copy. A track in a separate subtitle folder can be copied unchanged.
2. Choose the subtitle language when prompted. Select **Review save**, check the displayed destination and confirm with **Save reviewed copy**. During a folder scan you can still cancel checks. Save, Verify and Undo become available when the scan finishes. For estimated section shifts, review each change and choose **Export locally**. A previously displayed result can stay available after a failed check. Recheck the edition successfully before saving.
3. Check the publication status and destination separately from the check result. **Local export only** means the copy is in the app's `exports` folder. Choose **Export locally** if another file occupies the desired name. A read-only folder or unsupported install can also cause a local export.
4. Select **Undo** to remove an unchanged app-created copy. **Review replacement** lets you back up and replace a previous app-managed copy for the same target. Undo restores that version even if the replacement has been removed outside Reelign. After interruption, reconnect the original folder and select **Verify** before undoing either version. Verification never approves a new copy.

The library can save checked local SRT candidates. Embedded tracks, online downloads and ASS/SSA remain available for inspection. An ambiguous edition, missing season or conflicting language tag can prevent a save. Chinese targets share the Plex suffix `.zh.srt`. Use **Export locally** for another version if that name is already taken. Use **Open video** to investigate those results. The app creates library copies and exports with private permissions (`0600` on Linux). A player running under a separate account may need read access. Automatic decisions and item refresh have only been exercised with [isolated fixtures](M4-VERIFICATION.md). The desktop does not request a Plex refresh yet.

### Development checks

The [speech tests](crates/reelign-align/tests/speech.rs) cover timing recovery, ambiguity, silence and cuts. The optional [video test](crates/reelign-app/src/video/tests.rs) requires Python 3, eSpeak NG and FFmpeg. It generates spoken video in a temporary folder, evaluates exported SRT times against the inserted audio samples, and checks a delayed second audio stream and an embedded SRT. It supplies no synchronized subtitle. The same command tests styled embedded tracks and retries against local service doubles with temporary video and catalog files.

```sh
cargo build --locked -p reelign-ui
REELIGN_BIN="$PWD/target/debug/reelign" cargo test --locked -p reelign-app --lib -- --ignored --nocapture
```

The workspace tests also cover the separate [subtitle-to-subtitle comparison](crates/reelign-align/tests/accuracy.rs). Independent editions still need separate evaluation.

```sh
cargo test --locked -p reelign-align --test accuracy -- --nocapture
cargo test --locked --workspace
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
```

To compare the five synthetic subtitle-only tracks with [FFsubsync](https://github.com/smacke/ffsubsync) and [ALASS](https://github.com/kaegi/alass), install `ffsubsync` and `alass-cli` on your PATH and run the optional test below. The [benchmark](crates/reelign-app/tests/baselines.rs) uses temporary SRT files and reports median, 95th-percentile and maximum error across all 144 entry boundaries per track. Neither tool is needed to run Reelign.

```sh
cargo test --locked -p reelign-app --test baselines -- --ignored --nocapture
```

The [Linux source tests](crates/reelign-app/src/services/tests/library.rs) use the same executable, two temporary media folders and a loopback Plex double to check retries, stale results and read-only previews. The [Linux library test](crates/reelign-app/src/tests/library.rs) creates temporary media and an isolated catalog. It checks 30 episodes, three duplicate editions, two targets, cancellation, a killed worker, offline cue inspection and invalidation after a subtitle changes. It needs FFmpeg and the desktop executable.

```sh
cargo build --locked -p reelign-ui
REELIGN_BIN="$PWD/target/debug/reelign" cargo test --locked -p reelign-app --lib interrupted_worker -- --ignored
REELIGN_BIN="$PWD/target/debug/reelign" cargo test --locked -p reelign-app --lib supervised_worker -- --ignored
```

The desktop starts its own worker. To process pending checks in the current catalog without opening a window, run `cargo run --locked -p reelign-ui -- queue:work --stop-when-empty` while the desktop is closed. This manual command defaults to one check. Add `--concurrency COUNT` to specify a different count.

## What Reelign will do

Pick a folder of movies or TV shows and choose the subtitles you want. Reelign compares multiple candidates against the dialogue in each video, saves reliable matches alongside the video and collects uncertain cases for review. The original video, embedded tracks and downloaded source subtitles stay intact.

Two releases of a movie can have different opening logos, playback speeds or cuts. A subtitle labeled “1080p” may fit a 4K edition better than one labeled “4K”. Reelign checks timing across the actual edition before choosing a candidate.

## Planned first run

1. **Add a folder.** Choose a local directory or an SMB or NFS share already mounted by the operating system. The app checks whether the folder is readable and writable. A read-only folder still supports analysis and export to another location.
2. **Optionally connect Plex.** Match the server's library path to a mounted folder. For example, Plex may call the same folder `/media/TV` that a Mac sees at `/Volumes/TV`. Verify one mapping before using it across the library. Folder scans work independently.
3. **Choose subtitle targets.** Pick one or more languages, writing systems or bilingual combinations. Choose a preferred audio track when several are present. Settings apply to the library with overrides per title or edition.
4. **Choose where to look.** Search beside the video, in nearby `Subs` and `Subtitles` folders, in additional user-selected folders and in embedded text tracks. If connected, try the user's selected Plex subtitle. Online search is optional.
5. **Run a check.** Select the whole library, a series, a season, a movie or an episode. Work continues in the background while the library remains usable. Reopening the app resumes unfinished work.

### One preferred track or several

| Desired result | Configuration |
| --- | --- |
| Simplified Chinese or Chinese–English bilingual, whichever fits best | One target with two acceptable choices |
| Prefer Simplified Chinese, accept bilingual as a fallback | One target with ranked choices |
| Keep both a Simplified Chinese track and a bilingual track | Two independent targets |

These are examples. The app has no fixed language pair. A bilingual track contains both languages in the same file. Existing text is preserved. If the script or bilingual content cannot be established reliably, the app asks for review. It never generates missing dialogue.

### Online sources

Reelign checks [OpenSubtitles.com](https://ai.opensubtitles.com/api-docs) before [SubDL](https://subdl.com/api-doc/) when both are enabled. Users choose which sources to enable and supply any required account access. Reelign prefers local candidates and respects download limits. An unavailable service never prevents local checks. Online searches send only the lookup fields needed by that service. Video and audio stay on the local network.

## Library and review

- **Movies** open to the movie's editions and subtitle results.
- **TV shows** open to seasons, then episodes. Each level shows progress and lets the user filter to exceptions or check the remaining items.
- **Individual inspection** shows the selected audio track, candidate sources, language evidence, proposed timing changes and original versus corrected cue times and text. Jump to the least certain section or a suspected cut. Accept, choose another candidate, skip, or retry. There is no player.

### How to read progress

For a show with 30 episodes, the same run could look like this at three points.

| Stage | Waiting | Checking | Checked | Blocked | Checked items needing review |
| --- | ---: | ---: | ---: | ---: | ---: |
| First group underway | 20 | 10 | 0 | 0 | 0 |
| Partway through | 12 | 3 | 14 | 1 | 2 |
| Checks finished | 0 | 0 | 30 | 0 | 3 |

The first four counts always add up to the number of distinct episodes. **Checked** means every requested check has a current result. The result might be a good match, a review request or no matching subtitle. **Blocked** means an input or operation failed, such as a disconnected share. A missing subtitle and a failed search are different outcomes.

Review and missing counts are filters on results. Saving has its own status, so a read-only destination cannot appear as a successful save. Select the review count on a series to see the affected episodes across seasons.

## Assisted decisions

| Evidence | Action |
| --- | --- |
| A sidecar or embedded track available to the player already fits | Mark it in sync and leave it alone |
| A track in a separate folder or download fits without correction | Save it unchanged if the destination is safe |
| One candidate has a reliable correction across the whole edition | Save a retimed copy and record how to undo it |
| Candidates disagree, evidence is sparse, or an edit is ambiguous | Show the alternatives and the reason for review |
| All enabled searches finished and found no suitable track | Mark the target missing and offer another search |
| A source failed and the search is inconclusive | Offer a retry and retain any useful candidates |

Safety takes priority over preference. Reject a wrong episode regardless of format. The app never silently replaces an existing user file. If two targets map to the same destination, the user chooses distinct names or a separate export folder.

## Scope and delivery

| Milestone | What must work before moving on |
| --- | --- |
| 1. Prove alignment | Compare one or more local SRTs with the selected video’s dialogue. Recover shifts and drift, leave aligned files untouched, send suspected mismatches or cuts to review and let the user save a corrected copy. |
| 2. Browse a real library | Scan mounted folders, navigate shows and movies, select targets, run persistent jobs, inspect cues, and resume after quitting. |
| 3. Expand discovery | Expand embedded format support, read local ASS/SSA, add configurable online search and connect Plex directly. A failed Plex import still leaves the folder workflow usable. |
| 4. Enable assisted saving | Validate automatic decisions on held-out media, protect originals, verify writes on mounted shares, support undo and refresh the affected Plex item when enabled. |

The MVP uses deterministic alignment throughout. It excludes playback, AI, transcription, translation, optical character recognition, plugins and additional media servers. The [engineering plan](DESIGN.md) gives the implementation and acceptance tests.
