# Reelign

*Subtitles that fit your cut.*

**MVP plan for macOS and Linux** · [Decisions](DECISIONS.md) · [Engineering plan](DESIGN.md) · [Glossary](GLOSSARY.md)

Reelign is a desktop application in development for finding and synchronizing existing subtitles across a movie and TV library.

## Run the skeleton

The GPUI window can add, remember and forget readable folders, including mounted shares. Forgetting a folder removes only its catalog entry. Scanning, subtitle discovery, Plex and export are still planned.

Use stable Rust with Cargo and a native build toolchain. The desktop targets macOS and Linux. On Linux, use a Wayland or X11 session with a working desktop file picker.

```sh
cargo run --locked -p reelign-ui
```

The app boots Laravel Rust in the background and migrates a local SQLite database on startup. The database lives at `$XDG_DATA_HOME/reelign/reelign.sqlite` on Linux (by default `~/.local/share/reelign/reelign.sqlite`) or `~/Library/Application Support/reelign/reelign.sqlite` on macOS. The folder list works without a server, a worker or Plex credentials.

### Development checks

The [alignment fixtures](crates/reelign-align/tests/ground_truth.rs) run without a display or media files. The baseline compares already paired intervals and recovers exact constant offsets. It flags inconsistent timing for review. The first milestone below still requires real candidate matching, drift recovery and accuracy benchmarks.

```sh
cargo test --locked -p reelign-align -p reelign-core
cargo test --locked --workspace
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
```

Run `cargo run --locked -p reelign-ui -- queue:work --stop-when-empty` to check the SQLite queue without opening a window. The skeleton creates the queue tables. It does not dispatch media jobs yet.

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
| 1. Prove alignment | Compare multiple local SRT candidates for the same edition. Recover known shifts and drift, leave an aligned file untouched, and send a wrong episode or uncertain cut to review. |
| 2. Browse a real library | Scan mounted folders, navigate shows and movies, select targets, run persistent jobs, inspect cues, and resume after quitting. |
| 3. Expand discovery | Read embedded text and local ASS/SSA, add configurable online search and connect Plex directly. A failed Plex import still leaves the folder workflow usable. |
| 4. Enable assisted saving | Validate automatic decisions on held-out media, protect originals, verify writes on mounted shares, support undo and refresh the affected Plex item when enabled. |

The MVP uses deterministic alignment throughout. It excludes playback, AI, transcription, translation, optical character recognition, plugins and additional media servers. The [engineering plan](DESIGN.md) gives the implementation and acceptance tests.
