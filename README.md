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

1. Select **Choose video** or pass a local movie or episode path to the executable. Reelign looks beside it and in nearby `Subs` and `Subtitles` folders for matching SRTs. It also checks embedded SubRip, MOV text and WebVTT tracks. It needs no library setup or synchronized SRT.
2. If there is one audio track and subtitles were found, analysis starts immediately. For multiple tracks, use **Next track** to select the dialogue, then **Check subtitles**. Use **Choose SRTs** when nothing matched, or **Add SRTs** to compare other releases with the same video.
3. Select **Inspect** for a reliable match, **Review timing** for estimated section shifts or **Adjust timing** to set a delay yourself. A positive shift displays lines later. A negative shift displays them earlier.
4. Check the proposed times and select **Save synced copy** or **Save reviewed copy**. Choose a new filename. Reelign preserves SRT text and line breaks and refuses to overwrite files. Nothing is saved automatically.

### When a single correction fails

A different edit can require different delays in different scenes. If there is no embedded timing guide, Reelign can use **Detected speech** to suggest a shift for one sustained change and a return to the original delay. Check the first and last lines of the section against the video before choosing **Save reviewed copy**. A short exchange, background noise or two plausible boundaries can leave the timing uncertain.

For embedded text, Reelign first checks the track against speech and applies any measured correction to its timestamps. It can then use those times to suggest section shifts for another track. Blu-ray PGS image timestamps can also provide estimates for review. Reelign cannot read the words in these images or verify their timing against the dialogue. If the speed differs and every start and end matches after scaling, the preview shows a multiplier such as ×1.041667. The adjustment buttons shift the lines after scaling. Conflicting estimates leave the adjustment to you. **Next section** jumps to each change. Use the one-second and 50 ms controls to adjust the displayed range. **Reset** restores that range's original estimate. If the final line extends past the video, the preview indicates that its end will be shortened to the video runtime.

When Reelign cannot identify the section shifts, **Adjust timing** applies a manual shift to the whole file. Try another file if different sections need different changes. A conflicting episode number blocks correction. Timing alone cannot confirm episode identity or translation quality. The app analyzes speech locally without transcription or translation. Music and sound effects can make speech detection unreliable. Even a good match can miss an isolated line or a brief edit. Check the timing on both sides of scene changes before saving.

The automatic speech comparison covers shifts up to two minutes in either direction and one playback speed adjustment of up to 5%. It needs at least nine distinct dialogue intervals spanning 20 seconds. It checks short stretches throughout the video for matching speech starts. When the evidence is weak or a scene changes timing, the app asks you to review it. Use numbered SRT entries with comma-separated milliseconds, for example `00:00:05,200 --> 00:00:07,772`. The limits are 4 MiB per SRT and 16 MiB of successfully parsed SRTs per batch. Video size does not count toward either limit. Decoding stops after 12 hours of audio. An audio or embedded subtitle read times out after 90 seconds without data.

Use Tab and Shift+Tab to move between files, Enter to inspect, arrow or page keys to scroll and Escape to return or cancel analysis.

### Remember folders

Select **Library** to add a local folder or mounted share. Library-wide scans, online subtitle search, automatic saving and Plex integration are planned. Forgetting a folder removes only its catalog entry. The app stores these entries in SQLite at `$XDG_DATA_HOME/reelign/reelign.sqlite` on Linux (by default `~/.local/share/reelign/reelign.sqlite`) or `~/Library/Application Support/reelign/reelign.sqlite` on macOS.

### Development checks

The [speech tests](crates/reelign-align/tests/speech.rs) cover timing recovery, ambiguity, silence and cuts. The optional [video test](crates/reelign-app/src/video/tests.rs) requires Python 3, eSpeak NG and FFmpeg. It generates spoken video in a temporary folder, evaluates exported SRT times against the inserted audio samples, and checks a delayed second audio stream and an embedded SRT. It supplies no synchronized subtitle. Run it with the following command.

```sh
cargo test --locked -p reelign-app --lib video::tests::generated_dialogue -- --ignored --nocapture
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

Run `cargo run --locked -p reelign-ui -- queue:work --stop-when-empty` to check the SQLite queue without opening a window. The queue has no media jobs yet.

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

The initial provider plan starts with [OpenSubtitles.com](https://ai.opensubtitles.com/api-docs), followed by [SubDL](https://subdl.com/api-doc). Users choose which sources to enable and supply any required account access. Reelign prefers local candidates and respects download limits. An unavailable service never prevents local checks. Online searches send only the lookup fields needed by that service. Video and audio stay on the local network.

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
