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
| [reelign-align](crates/reelign-align/src/lib.rs) | Compare paired timing intervals with a constant-offset baseline. No external dependencies. |
| [reelign-core](crates/reelign-core/src/lib.rs) | Describe library roots and derive item status from current checks. |
| [reelign-app](crates/reelign-app/src/lib.rs) | Boot Laravel, apply [migrations](crates/reelign-app/database/migrations), handle [catalog commands](crates/reelign-app/src/catalog.rs) and expose worker mode. |
| [reelign-ui](crates/reelign-ui/src/main.rs) | Start the `reelign` executable and display the [library folders](crates/reelign-ui/src/library.rs). |

The desktop currently sends one catalog command at a time and displays the returned folder list. The worker entry point uses the same database. Managed workers and progress polling will follow when the first media jobs exist.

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
- Limit simultaneous reads per mount. Begin conservatively with one audio extraction per share. A queued or checking episode can also be searching, probing or ranking. A disconnected mount pauses affected work and preserves the catalog. Retry when the same mount returns.

### Example run

1. `ScanLibrary` finds a file. `InspectMedia` reads its streams with FFprobe and identifies the edition.
2. `DiscoverLocalSubtitles`, `FetchPlexSubtitles` and `SearchOnlineSubtitles` gather candidates from enabled sources. `BuildReference` reuses a suitable track or extracts speech activity once for the selected audio.
3. `AlignCandidates` fits each candidate independently. `RankCandidates` compares the results for each target. `VerifyAlignment` checks the proposed winner on reserved windows and records a decision.
4. A reliable result or a reviewer's explicit choice can dispatch `ExportSubtitle`. A review request pauses only the affected target. If the existing track already fits, no export is needed.

These are logical steps. The worker can combine short steps into one job. Commit each durable outcome before notifying the UI through Laravel events and the desktop channel.

## Alignment and selection

1. **Filter and deduplicate.** Compare movie IDs, year, season and episode, release details, language, script and track role. Reject known mismatches and partial forced tracks for a full-dialogue target. Retain source provenance when contents repeat.
2. **Build the reference.** Prefer a reliable full-dialogue subtitle that follows the selected audio, even in another language. Otherwise extract mono audio with FFmpeg, preserve its timeline origin and estimate speech intervals using fixed signal-processing rules for energy in the speech band, pauses and changes in the spectrum. Measure performance on music and sound effects, which can resemble speech. Withhold automatic corrections when this signal is unreliable. Cache by edition fingerprint, audio stream and extractor settings.
3. **Find the simplest good fit.** Keep unchanged timing as a baseline. Correlate occupied intervals to find a constant offset. Test plausible playback speeds with `video_time = scale × subtitle_time + offset`. A frame-rate tag alone never justifies a speed change.
4. **Check local agreement.** Estimate residual offsets in overlapping dialogue-rich windows. Allow a new segment only for a sustained change with strong evidence on both sides. Penalize extra splits. Flag unmatched dialogue, cues spanning a cut, time reversals and out-of-range results. Preserve cue text, order, intended overlaps and styling. Refer unsupported timed effects for review.
5. **Validate independently.** Reserve dialogue windows across the beginning, middle and end for validation. Compare the corrected fit with unchanged timing. Record coverage, worst local error, competing alignments, unexplained gaps and the margin over distinct alternatives. Reject needless edits and expose weak regions in the inspector.
6. **Decide per target.** Require strong identity, adequate evidence and a safe timeline before automatic use. Apply preference order among reliable candidates, then prefer the best verified fit and fewer edits. Use stable tie-breaking for equivalent results. Distinct plausible matches with materially different timing require review. Timing alone cannot establish translation quality.

Benchmark against [FFsubsync](https://github.com/smacke/ffsubsync) and [ALASS](https://github.com/kaegi/alass) before selecting an implementation to distribute. The [ALASS core manifest](https://github.com/kaegi/alass/blob/master/alass-core/Cargo.toml) declares GPL-3.0. Keep it a comparison tool until the project's distribution license is decided.

## Safe output

Use [Plex-compatible names](https://support.plex.tv/articles/200471133-adding-local-subtitles-to-your-media/) such as `Movie (2025).zh.srt`. Preserve ASS styling when retiming ASS. Choose the destination from the verified local edition. Recheck the mount, source revision and destination before committing. Stage on the same share, validate the staged subtitle, install without clobbering another file and verify the stored result. If the share cannot guarantee safe installation, retain a local export for review.

Record the intended path and content digest before writing. After an interruption, reconcile with the actual file before retrying. Recognize app outputs on later scans so they cannot trigger a second correction. Undo removes only an unchanged app-created output. Back up a previous app-managed version before an approved replacement. A failed Plex refresh retries independently of the write.

## Release checks

| Fixture or failure | Required result |
| --- | --- |
| Known-good track, uniform delay, progressive drift and two different cuts | Compare against known cue times. Report median and 95th-percentile absolute errors plus worst local error. No changes to a correct original. |
| Wrong episode, repeated intro, sparse dialogue, competing cuts or wrong language | No unsafe automatic publication on the regression set. Track review rate separately so sending everything to review cannot pass. |
| Thirty episodes, duplicate editions, two targets, cancellation and restart | Group counts reconcile. Stale jobs cannot publish or inflate progress. Unfinished work resumes. |
| Plex unavailable, provider throttled or a selected subtitle has expired | Keep local results, distinguish unavailable from missing, and retry only affected work. |
| Lost mount, read-only share, conflicting name, crash during save or manual edit before undo | No damaged originals, duplicate writes, deletion of edited files or false success. |

Use synthetic timing changes for precise ground truth and separate, manually verified real editions for calibration and final evaluation. Keep every variant of a title in the same test or calibration set. Freeze thresholds before the final evaluation. Report incorrect automatic saves and the fraction of eligible items saved automatically. Require successful automatic recovery on the clean offset and drift fixtures. Keep unvalidated correction classes review-only.
