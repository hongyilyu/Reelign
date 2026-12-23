# Reelign engineering plan

[Product scope](README.md) · [Decisions](DECISIONS.md) · [Glossary](GLOSSARY.md)

## Desktop runtime

Ship one Rust desktop application. [GPUI](https://github.com/zed-industries/gpui) runs the macOS or Linux interface on the main thread. Bootstrap `laravel-rust` on a background Tokio runtime with `Application::boot()` and use [application scopes](https://laravel.com/rust/docs/main/context) for commands. The app needs no HTTP listener, web routes or separate service installation.

| Part | Responsibility |
| --- | --- |
| GPUI | Browse the library, display persisted results, edit preferences and send typed commands |
| Laravel Rust | Bootstrap services, run migrations, coordinate checks, manage retries and publish changes after commit |
| Alignment crate | Accept time intervals and settings, return timing maps, scores and review reasons. Keep it independent of GPUI, Laravel, Plex and the filesystem. |
| Integrations | Read files, run FFprobe and FFmpeg, call Plex and query the selected subtitle websites |

Use [SQLite](https://laravel.com/rust/docs/main/database) on the desktop's local disk for the catalog, results and [database queue](https://laravel.com/rust/docs/main/queues). Keep temporary downloads and reference data local too. Start a managed worker using the same executable in `queue:work` mode. Send commands from the UI to the application over a typed channel. Across processes, persist progress in SQLite and have the application read changes while a run is active. An in-memory event alone cannot update another process.

The Cargo workspace has four crates. Each row can depend on the rows above it.

| Crate | Current responsibility |
| --- | --- |
| [reelign-align](crates/reelign-align/src/lib.rs) | Compare subtitles with speech activity or dialogue intervals, map candidate timestamps and explain when a timing map is unsafe. No external dependencies. |
| [reelign-core](crates/reelign-core/src/lib.rs) | Parse SRT, ASS and SSA cues, describe library roots and derive item status from current checks. |
| [reelign-app](crates/reelign-app/src/lib.rs) | Probe video, detect speech, read subtitles, export SRT, search [optional services](crates/reelign-app/src/services/mod.rs), rank comparisons, boot Laravel, apply [migrations](crates/reelign-app/database/migrations), handle [catalog commands](crates/reelign-app/src/catalog.rs) and expose worker mode. |
| [reelign-ui](crates/reelign-ui/src/main.rs) | Start the `reelign` executable, show the library as a [map](crates/reelign-ui/src/library/map.rs) or [summary](crates/reelign-ui/src/library/summary.rs), take [decisions](crates/reelign-ui/src/library/panel.rs), inspect stored cues and save manual corrections for a single video. |

### Local library

The desktop sends typed commands to one background runtime. Adding or rescanning a folder collects video paths and local subtitle metadata on a separate task so progress reads and cancellation continue during directory traversal. A successful scan reconciles the folder in one SQLite transaction. Failure leaves the previous snapshot intact. Unix paths stay binary in SQLite. Compare live device and inode pairs for directory aliases, including nested mounts. Prefer the saved path when aliases compete. Reject a scan if two previously inventoried directories become aliases. A local file lock serializes folder changes across windows. Mark a missing video unavailable. Protect the edition the same way if a previously catalogued subtitle disappears, even before the first check. Accept a new video fingerprint on rescan only when the edition has no stored results, audio information or previews. Otherwise mark the changed video unavailable. Keep its evidence and exclude it from active counts. Restore it on a matching rescan. Discard unavailable records only on explicit confirmation.

The catalog groups editions by normalized title and optional season and episode numbers. A seasonless episode remains distinct from season zero. Only infer an episode from a bare leading number directly inside a season folder. Store the enclosing season even if a file has no identifiable episode number. Show these files in their own row under TV shows. Group undated movies within each directory to avoid merging identically named extras across films. Use filename, sibling titles and season or release folders to resolve conflicting names. Group disputed titles within their folder for navigation and keep their individual files separate. A file fingerprint includes the paths, lengths and modification times of the video and matching sidecars. Rescan to detect changes to completed work. A worker checks the catalogued video identity, compares the exact candidate list it fingerprints at claim time and verifies the inputs again before committing. An unreadable candidate with unchanged inputs keeps its stored cues while the edition reports the latest error. This metadata check cannot detect every edit that preserves file metadata.

The desktop starts one `queue:work --stop-when-empty --concurrency COUNT` process and polls the catalog while work is active. The supervisor holds `launch.lock` from before launch until it stops the worker’s process group and records any interrupted claims. Manual workers take this lock themselves. Every worker also holds `worker.lock` so another launch cannot rebuild the queue if a worker outlives its desktop. Migration 8 adds a positive integer preference with a default of one. Settings validates the count against Laravel’s positive `u16` argument before saving. The managed worker checks its launch count in the same SQLite snapshot that selects queued generations. If it has changed, a fresh launch takes the batch. A running batch keeps its count. Quitting stops the desktop’s own worker process group and leaves interrupted work eligible to run again.

Local probes and decoders can overlap while the worker serializes optional searches to respect provider cooldowns. After waiting, a check verifies its claim before searching. Waiting has a separate 40-minute budget so it cannot exhaust the 40 minutes allowed for active work. If admission times out, the worker returns a still-current check to the queue without sending a request.

The worker rebuilds its Laravel media queue from unfinished edition records on startup. A job can claim and finish only its own edition generation. The supervisor attributes a worker crash to that process’s active claims. If a worker exits with an error before claiming a video, the supervisor keeps the launch lock for one retry. It checks that the same requests are pending and reads the saved count again. A second failure blocks only the matching generations. If lock access fails, report blocked requests and leave existing claims to their owner. A change to the stored check version invalidates results on startup. Canceling, rescanning changed inputs or changing targets invalidates old claims. Changing targets clears target verdicts but keeps saved cues. Explicit cancellation survives restart until the user resumes.

One job probes the video and compares candidates once across the selected targets. It commits target results and cue previews together. A failed operation blocks the edition and keeps available evidence for inspection. The desktop reads previews on demand. Library checks use the default audio track and treat language tags as hints. Store validated review previews from the single-video comparison alongside the original cue times. Only explicit review can request a separate publication from the checked preview.

Each target gets one [verdict](crates/reelign-app/src/catalog/verdict.rs) from the candidates with the closest language tag. It is in sync if the player can already use a track that follows the speech. It is a fix if exactly one local SRT fits after one change to the whole file. Files that would produce the same times and text count as one. Anything else needs a closer look, with the reason recorded. A file without a language in its name stands for one requested language that no labeled file covers and that its writing allows. Each result records the files it judged but authorizes nothing. The snapshot offers a selection for it only while its check is current, and only an explicit request can save it. Migration 9 stores speech activity for the picture beside each decision. Check version 4 invalidates earlier results, since they lack verdicts, and keeps their previews.

The desktop derives its rows and decisions from the snapshot in one [model](crates/reelign-ui/src/library/shelf.rs). Episodes of one season share a decision if they need the same target, destination and kind of change, with shifts within 300 ms of the first. Each save still uses the measurement of its own file. A batch of saves runs in order and reports how many failed without undoing the others. An answer to leave a result as it is belongs to one check generation. A new check asks again. Whether a video needs subtitles is the user’s call, not a result, so that answer stays with the edition across checks. It holds a yes or no per language, or that the video needs nothing. A view derives from it and the requested languages which videos to skip. The worker, the counts and the questions all leave those out, while a check requested earlier stays in place for when the user changes their mind. A rescan reopens a title whose saved copy was deleted outside the app.

[Film series](crates/reelign-app/src/catalog/series.rs) come from paths and titles on every snapshot, without a lookup or stored state. The name identifies a series, wherever its films are stored. A folder counts if it is called a trilogy or saga, if it is called a collection and one title contains its name, or if every title does. Titles count if they add a number or a subtitle after a dash or colon, or if two later films extend the same two words. A missed series only lists its films separately, so the rules prefer that to a wrong group. Reelign stores only the names the user split up.

### Optional subtitle sources

Folder scans stay local. The single-video screen searches configured services on request. Queue workers use the active targets only when [library discovery is enabled](SOURCES.md). Plex selection and on-demand search have separate controls. A Plex listing has no usable cue text. It blocks only an unmet target for the listed language. A selected image track supplies no text.

A blocked check stores successful downloads and the outcomes of individual searches locally. A retry reuses them only for unchanged inputs, targets and settings. The settings revision records file metadata for the configuration and credentials. Credentials and temporary search links stay out of SQLite. A change in catalog identity invalidates prior evidence and outstanding worker claims. A changed Plex identity invalidates provider matches. A retry preserves manual adjustments on unchanged downloaded cues.

### Single-video comparison

The desktop runs each batch on the background runtime without a queue job. FFprobe lists the audio streams of a local video. FFmpeg decodes the selected stream once as mono 8 kHz PCM with timestamps relative to playback time zero. The [decoder](crates/reelign-app/src/video.rs) streams 10 ms frames to WebRTC voice activity detection and keeps only speech activity counts and onset times for matching. Dropping the analysis stops the subprocess and cancels subsequent subtitle checks.

The [speech matcher](crates/reelign-align/src/speech.rs) groups nearby or overlapping subtitle intervals and compares speech occupancy and speech starts. It searches offsets within two minutes and speed changes within 5%, including common frame-rate conversions. On long tracks it also estimates speed from the difference in local delays near each end. The matcher refines competing rates and checks for alternate positions again at the fitted speed. Alternating regions are reserved for validation. Validation uses the original subtitle starts, including lines grouped together for the initial search. Simultaneous lines share a start. A line break inside uninterrupted speech needs no second onset. The tolerance is three times the median absolute timing error, bounded between 180 and 400 ms. Each sliding window of six needs at least four distinct matching speech starts. Two consecutive unsupported lines require review. If two constant delays separated by a cut of at least 300 ms reduce the squared timing error by over 25%, the app withholds the single correction. An isolated start in a long silence can distinguish these models. The matcher checks both proposed delays for a unique unused onset there and scores the same onset under both models. This check can send noisy tracks and loose translations to review. Weak or competing matches, conflicting season and episode tags, and changes that erase an entry or overlap go to review. A malformed SRT has its own file error.

[Local discovery](crates/reelign-app/src/discovery.rs) matches the filename or series and episode in the video directory and immediate subtitle folders. It skips saved copies and unrelated episodes. Supported embedded text streams are compared as separate candidates. FFmpeg copies SubRip, ASS and SSA packets to preserve literal dialogue and script styles. It converts MOV text and WebVTT to SRT. ASS and SSA are read-only. A decoded text guide uses the start times mapped through its accepted speech fit. An unverified text track cannot guide another track. A single bounded packet pass collects timestamps from all non-forced PGS streams for manual review. Each stream pairs its own image and clear packets. No OCR runs. With a complete sequence of image and clear packets, the app can suggest a speed correction if the interval comparison matches every original start and end within 3 ms. This remains a reviewed export.

When the speech comparison returns review, the [section matcher](crates/reelign-align/src/sections.rs) can use an independent embedded track to suggest delays within 30 seconds of the subtitle times. It searches for distinctive clusters of start-time differences, refines each boundary between shifts, then checks the resulting sections again. Guides may disagree by one line at a transition and up to 300 ms in each shift. A larger spread, differing speeds or a different number of sections leaves the user a manual whole-file shift. The original verdict remains review. Conflicting episode numbers never get a timing edit. The review writer checks all proposed times and uses the same mapping as the preview, including the visible final-line trim. New overlaps block a reviewed export. If the proposed shifts separate previously overlapping lines, the inspector flags the first affected line for review.

When there is no guide and a single speech correction fails validation, the [speech section matcher](crates/reelign-align/src/speech/local.rs) estimates the dominant delay from alternating distinct starts, then uses the unmatched starts in that sample to look for one sustained change. Each delay needs at least three distinct matches in the fitting sample and three in the reserved sample. Matching proceeds in speech order, with a 60 ms tolerance. An isolated tie can lie inside a section but cannot decide a transition. A return to the established delay can start on the final line. The preview preserves durations and requires explicit review. Unclear boundaries, new overlaps, out-of-range times, or a second changed region leave the manual controls available.

The inspector maps every original entry and retains its text. Only a user action can [save a correction](crates/reelign-app/src/export.rs). The writer stages a new UTF-8 SRT in the chosen directory and installs it without replacing an existing path. The controlled timing benchmarks use the subtitle comparator directly. The app also retains a file-based comparison API for callers with an existing reference. A video with a supported embedded text track works without an external SRT.

## Plex first

Construct one `PlexClient` directly when configured. Keep a small internal Rust interface around the operations the workflow actually calls.

| Operation | Contract |
| --- | --- |
| Resolve edition | Match a mapped file to a specific Plex media part and return identifiers plus title or episode metadata |
| Read selected subtitle | Return the connected user's selected text track when retrievable, with its original timing and provenance |
| Refresh item | Request a refresh of the affected item after a verified write if the user enabled refresh |

Keep authentication, path translation and Plex response types inside this module. Never trust a remote path as a write destination. An ambiguous mapping requires review. Only the startup code chooses the concrete client. Use a test double for failures. Revisit a public interface when adding a second server.

[Plex on-demand subtitles](https://support.plex.tv/articles/subtitle-search/) can disappear when selection changes. Try the authorized [stream endpoint](https://developer.plex.tv/pms/) with `autoAdjustSubtitle=0` when Plex exposes a suitable stream. Verify this on a real server before promising retrieval. A missing stream falls back to other sources. Never edit Plex's database or depend on Plex Auto-Sync.

## Data and job boundaries

- A library root contains discovered editions. A movie or episode groups its editions. A series groups seasons and episodes. Match IDs and mapped paths before filename hints. Flag ambiguous identities.
- A check belongs to one edition, chosen audio track and target. Record the file fingerprint, candidate identities, preference revision, algorithm version, evidence, outcome and any publication separately. Treat an old result as stale when a relevant input changes.
- Scan once, then queue work per edition. Discover candidates and build the reference independently. Reuse the reference across candidates and targets. Rank only after the configured searches settle or report a failure. A retry reuses successful work.
- Derive progress from current checks. For an item, active work takes precedence, followed by blocked work, then unfinished work. Otherwise the item is checked. Count each item once per group even when it has several editions or targets. Ignore stale completions from earlier runs.
- Let the user choose how many videos to check at once, starting with one. A queued or checking episode can also be searching, probing or ranking. A disconnected mount pauses affected work and preserves the catalog. Retry when the same mount returns.

### Example run

1. `ScanLibrary` finds a file. `InspectMedia` reads its streams with FFprobe and identifies the edition.
2. `DiscoverLocalSubtitles`, `FetchPlexSubtitles` and `SearchOnlineSubtitles` gather candidates from enabled sources. `BuildReference` reuses a suitable track or extracts speech activity once for the selected audio.
3. `AlignCandidates` fits each candidate independently. `RankCandidates` compares the results for each target. `VerifyAlignment` checks the proposed winner on reserved windows and records a decision.
4. A reliable result or a reviewer's explicit choice can dispatch `ExportSubtitle`. A review request pauses only the affected target. If the existing track already fits, no export is needed.

These are logical steps. The worker can combine short steps into one job. Commit each durable outcome before notifying the UI through Laravel events and the desktop channel.

## Alignment and selection

1. **Filter and deduplicate.** Compare movie IDs, year, season and episode, release details, language, script and track role. Reject known mismatches and partial forced tracks for a full-dialogue target. Retain source provenance when contents repeat.
2. **Build the reference.** Derive speech intervals from the selected audio track. If an independently verified dialogue track is available, it can provide additional timing evidence. Measure performance on music and sound effects, which can resemble speech. Withhold automatic corrections when this signal is unreliable. Cache by edition fingerprint, audio stream and extractor settings.
3. **Find the simplest good fit.** Keep unchanged timing as a baseline. Correlate occupied intervals to find a constant offset. Test plausible playback speeds with `video_time = scale × subtitle_time + offset`. A frame-rate tag alone never justifies a speed change.
4. **Check local agreement.** Estimate residual offsets in overlapping dialogue-rich windows. Allow a new segment only for a sustained change with strong evidence on both sides. Penalize extra splits. Flag unmatched dialogue, cues spanning a cut, time reversals and out-of-range results. Preserve cue text, order, intended overlaps and styling. Refer unsupported timed effects for review.
5. **Validate independently.** Reserve dialogue windows across the beginning, middle and end for validation. Compare the corrected fit with unchanged timing. Record coverage, worst local error, competing alignments, unexplained gaps and the margin over distinct alternatives. Reject needless edits and expose weak regions in the inspector.
6. **Decide per target.** Require strong identity, adequate evidence and a safe timeline before automatic use. Apply preference order among reliable candidates, then prefer the best verified fit and fewer edits. Use stable tie-breaking for equivalent results. Distinct plausible matches with materially different timing require review. Timing alone cannot establish translation quality.

Benchmark against [FFsubsync](https://github.com/smacke/ffsubsync) and [ALASS](https://github.com/kaegi/alass) before selecting an implementation to distribute. The [ALASS core manifest](https://github.com/kaegi/alass/blob/master/alass-core/Cargo.toml) declares GPL-3.0. Keep it a comparison tool until the project's distribution license is decided.

## Safe output

Use [Plex-compatible names](https://support.plex.tv/articles/200471133-adding-local-subtitles-to-your-media/) such as `Movie (2025).zh.srt`. Preserve ASS styling when retiming ASS. Choose the destination from the verified local edition. Recheck the mount, source revision and destination before committing. Stage on the same share, validate the staged subtitle, install without clobbering another file and verify the stored result. If the share cannot guarantee safe installation, retain a local export for review.

Record the intended path and content digest before writing. After an interruption, reconcile with the actual file before retrying. Recognize app outputs on later scans so they cannot trigger a second correction. Undo removes only an unchanged app-created output. Back up a previous app-managed version before an approved replacement. A failed Plex refresh retries independently of the write.

### Current publication protocol

The worker compares input revisions before and after analysis. The revision covers the video and sidecar metadata, sidecar content, the root and destination directory identities and Linux mount IDs. It does not hash the whole video. Only a completed check with a consistent catalog identity can bind a revision to a preview. A retried search can leave older previews visible even after the inventory changed. Migration 7 adds the separate revision. Earlier previews lack that revision and require a recheck.

The inspector receives a selection bound to one edition, generation and candidate. Only a current local SRT can be saved. The writer checks the configured target, reopens the source, compares each original cue to the checked preview and validates every time and text block in the rendered copy. Section estimates require explicit local export. Embedded streams, display names from remote downloads and styled scripts cannot supply local paths for a save.

The [publication journal](crates/reelign-app/src/catalog/publication.rs) commits a destination, SHA-256 digest, source, input revision, target, proposal and generation before staging. Library writers and rescans share the folder lock. The writer opens the destination directory, exclusively creates a hidden file there and marks it with a random extended attribute. It records the staged file identity before installing it. A SQLite write transaction fences generation changes during the final input check, exclusive rename and readback.

Recovery verifies the filesystem ID, inode, modification time, unique ownership mark, link count and bytes. A remount can change the mount ID and invalidate a check without invalidating the original file. Some filesystems derive their ID from the device number. On Linux a zero filesystem ID falls back to the device number. If that ID changes or the folder or file inode no longer matches, recovery stops. It can recognize an installed copy, discard a verified stage or restore a backup. It cannot finish installing an abandoned proposal. Undo moves the verified file to a hidden name and verifies it again before removal. An approved replacement retains the old version under a separate hidden name. The local export path has the same ownership and verification requirements. Removing unavailable editions keeps entries with interrupted operations or copies that can still be undone. Forgetting a folder explicitly drops undo history, but an interrupted operation blocks that action.

Plex discovery remains read-only. Only an opted-in test double can request an item refresh after a verified library write. The adapter checks the original server, section, item, media, part and title metadata. A retry verifies the video and saved copy again without publishing another file.

## Release checks

| Fixture or failure | Required result |
| --- | --- |
| Known-good track, uniform delay, progressive drift and two different cuts | Compare against known cue times. Report median and 95th-percentile absolute errors plus worst local error. No changes to a correct original. |
| Wrong episode, repeated intro, sparse dialogue, competing cuts or wrong language | No unsafe automatic publication on the regression set. Track review rate separately so sending everything to review cannot pass. |
| Thirty episodes, duplicate editions, two targets, cancellation and restart | Group counts reconcile. Stale jobs cannot publish or inflate progress. Unfinished work resumes. |
| Plex unavailable, provider throttled or a selected subtitle has expired | Keep local results, distinguish unavailable from missing, and retry only affected work. |
| Lost mount, read-only share, conflicting name, crash during save or manual edit before undo | No damaged originals, duplicate writes, deletion of edited files or false success. |

Use synthetic timing changes for precise ground truth and separate, manually verified real editions for calibration and final evaluation. Keep every variant of a title in the same test or calibration set. Freeze thresholds before the final evaluation. Report incorrect automatic saves and the fraction of eligible items saved automatically. Require successful automatic recovery on the clean offset and drift fixtures. Keep unvalidated correction classes review-only.
