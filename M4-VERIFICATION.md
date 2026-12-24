# Assisted saving on Linux

The desktop can prepare a clear result and leave playable tracks alone. Writing a new file requires explicit review. Only the test build evaluates unattended saves. These checks use the combined timing engine, catalog and discovery code. Independent timing labels, write verification on SMB and NFS and live Plex compatibility remain unverified.

## Reproduce the isolated tests

```sh
cargo test --locked -p reelign-app --lib publication -- --nocapture
cargo build --locked -p reelign-ui
REELIGN_BIN="$PWD/target/debug/reelign" cargo test --locked -p reelign-app --lib -- --ignored
```

The [publication suite](crates/reelign-app/src/catalog/publication/tests.rs) uses private temporary directories and SQLite catalogs. Run it as a regular user on a filesystem with extended attributes and exclusive rename support. It tests stale generations, same-length edits with restored modification times, disconnection, read-only permissions, conflicting targets, concurrent file creation, stage corruption, restart, backup, replacement and undo. A Plex double fails the first request. After restart it rejects changes to the server, section, item, media, part and lookup metadata. Retrying only the verified item leaves the output inode and modification time unchanged.

The [worker regression](crates/reelign-app/src/services/tests/library.rs) also needs FFmpeg, Python 3 and eSpeak NG. It changes a subtitle, forces audio decoding to fail, then makes a second lookup fail. The old preview remains visible through these failures. The changed inventory stamp and the old selection cannot authorize a save. After a complete retry and restart, the speech-only estimate shifts lines 1–24 and 36 by −1500 ms and lines 25–35 by −2300 ms. Only a reviewed local export is allowed. All 72 endpoints match the expected times. A separate recovery test abandons an intent before staging and verifies that recovering it leaves no file.

## Synthetic timing and save decisions

The [synthetic evaluation](crates/reelign-app/src/catalog/publication/tests/evaluation.rs) runs a fresh holdout of six titles chosen after fixing the rule and replays the original six titles separately. All thirteen variants of a title stay together. The pilot requires verified edition and target facts, completed searches, equivalent candidate timelines and text, at least 24 lines, and one observed speech interval per line with both edges within 100 ms of the proposed times. It rejects section estimates. After stress testing the speech-only rule, the pilot also requires the same correction class against a synthetic guide and at most 100 ms error at each guide boundary. The guide is the authored timeline for unchanged tracks and the authored timeline plus 17 ms for retiming. The speech intervals come from the perturbed 10 ms mask used for fitting. The fixtures supply identity, target and search facts. These tests exercise the decision rule and writer. It cannot measure real-world precision.

Each title has four eligible writes. They cover an unchanged separate track, a uniform delay, a speed change and equivalent duplicate candidates. The other variants cover a playable track, two different scene edits, a wrong episode, a wrong language, sparse dialogue, a repeated pattern, conflicting proposals and an incomplete search. A save on an ineligible case or any saved boundary more than 100 ms from ground truth counts as incorrect. The test parses the installed SRT, compares its text and both edges of every cue to ground truth, then undoes it.

| Measured outcome | Fresh holdout | Original replay |
| --- | --- | --- |
| Eligible automatic coverage | 24 of 24 | 24 of 24 |
| Incorrect automatic saves | 0 of 24 | 0 of 24 |
| Left playable tracks alone | 6 of 78 | 6 of 78 |
| Sent to review | 48 of 78 (61.5%) | 48 of 78 (61.5%) |
| Absolute error over 2,592 saved boundaries per set | Median 1 ms, p95 10 ms, maximum 10 ms | Median 2 ms, p95 11 ms, maximum 12 ms |

### Additional Linux timing experiments

Two one-time diagnostics used synthetic masks without writing any files. With the integrated engine, speech alone would have admitted 73 of 144 edits across a long silence and 38 of 144 short edits. One 120 ms short edit would have left a 110 ms error. The earlier engine admitted 103 and 38 respectively. These are potential decisions on deliberately adversarial data.

A separate set of eight titles tested the guide requirement against 64 clean and 432 edited inputs, including 1–3 and 4–6 line changes and cuts across silence. The ideal guide selected 40 of 64 eligible inputs (62.5%) and none of the 432 edits. It sent 456 of 496 to review, including all 24 speed changes across silence. Across 4,320 selected boundaries the median error was 10 ms, p95 was 11 ms and the maximum was 12 ms. These are timing predictions with a truth-derived guide. No automatic files were saved in either diagnostic. The in-repository regression exercises the guide veto with four close speech fits.

## Desktop and recovery checks

The generated spoken-video and 30-episode worker checks use the [development commands](README.md#development-checks). Before integration a manual GPUI smoke test on a private Xvfb display used the generated late SRT under `Subs`. The inspector showed −2700 ms. The reviewed copy began at 5,000 ms and undo left the source byte-identical. A generated speed-change fixture in a read-only folder produced a local export. Its 72 cue boundaries stayed within 1 ms of the authored times. Undo removed the export. With two configured languages, the inspector required a target selection. After an edit to a reviewed copy, undo refused to remove it and showed a verification failure.

On the combined desktop, the same private display setup showed **Detected speech** for the 36-line example. Only **Export locally** was offered. No output existed before **Confirm local export**. The resulting file matched all 72 expected times and preserved all 36 text blocks. Undo removed the export, and the original video and subtitle were byte-identical to their inputs. A disposable reconstruction of a migration 6 catalog with the old preview format retained the 36 cues after migration 7. A new check was needed before export.

On a private Linux display, Tab and Return opened review, cancelled it, confirmed a second attempt and undid the copy. Escape returned to the edition. A local test hook held the scan at directory enumeration. Undo and replacement confirmation stayed disabled. **Cancel all** paused a queued check while the scan remained blocked. Undo worked again after the scan finished. The publication suite also checks that an interrupted replacement protects the previous record until verification, and that a shift or speed change mapping a cue below zero remains inspection-only.

The combined backend passed five private process-kill checks around staging, installation, backup, replacement and undo. A separate manual Linux bind mount in a private namespace changed the mount ID on a local fixture. A stale selection could not save and Undo could still verify the original file. The repeatable test `mount_ids_fence_new_writes_but_do_not_prevent_owned_file_recovery` changes stored identifiers. Two further manual runs injected Linux error 95 at the ownership marker or the no-replace rename. Each produced a local export that Undo could remove. The suite also removes a saved file and recreates it, tests cleanup with a missing video, and changes the proposed bytes after an offline Undo and reconnect.

## Earlier read-only media sample

Before integration six held-out title folders supplied three TV clips and three movie clips. The sample used a fixed hash order, one file per folder, and no tuning. The reader ran in a separate namespace with both NFS inputs mounted read-only. It copied up to 80 MiB per video plus MP4 index data to private storage. The worker had access only to local files. No live catalog, credentials, providers or Plex server were involved.

The local clips lasted about 15 to 112 seconds. The worker checked the default audio and embedded tracks for an English target. Four checks requested review, one found no match and one was blocked. The nine previews contained 109 cues. No save intents were recorded. The blocked clip advertised an embedded SubRip track but had no subtitle packets in either the copied prefix or the remuxed clip. This does not establish a defect in the full track. The test excluded external sidecars.

The sample has no independent alignment labels. It measures how the worker handled the clips. It cannot establish full-edition timing error, eligible coverage, incorrect automatic saves or safety of network writes. The private sample and test catalogs were discarded after verification.

## Download and timing checks

The Linux workflow tests use generated dialogue and loopback services. The direct-provider test retains a successful search across a partial failure and compares the saved SRT with the authored cues. On a private Linux display the desktop saved a corrected 72-line download, retried an item refresh after a simulated 503 and restart without rewriting the file, then installed a second unchanged download with a backup. Undo restored the first file exactly. A separate keyboard check enabled preparation, saved an alternate and sent no refresh.

The [one-time search test](crates/reelign-app/src/services/tests/manual.rs) uses `Show/Season 02/E04.mp4` with online library checks off. It verifies the episode query, rejects outdated selections, pauses and restarts, retries a simulated outage and keeps the English download through a French search. It verifies every saved cue against the generated source, undoes the copy and checks that a regular check stays offline.

The worker test `isolated_line_edits_stay_visible_in_the_library_even_when_the_global_fit_is_good` uses the same spoken video and local subtitle location for all cases. With and without a 1,500 ms global delay, moving one cue by 120 ms produced a timing review. The clean controls remained playable or received a −1,500 ms proposal. Ambiguous editions could not authorize a save. In **Open video** the clean delay offered a synced copy. The edited case opened review at line 28. A separate library test confirmed a local export of the disputed download, preserving the displayed timing without changing the video folder or contacting Plex for a refresh. The excerpt test covers first and last lines.

Additional desktop checks inserted a 600 ms pause inside a distant line or joined two distant speech intervals. With or without the global delay, the same 120 ms edit still required review. Clean split controls retained their original results. Clean merged controls required review because two cues shared speech. The default tests cover edits at the edges and the 100 ms threshold. A speech detector or guide that shares the subtitle’s timing error can still miss an edit. When the test shifted both speech evidence and text together, the worker missed an authored error of 110–120 ms. All eight playable controls with unknown identity and all eight with known identity looked in sync. Unknown identity still prevented a new copy. The synthetic evaluation requires a guide marked independent even for leaving a track alone. That fixture assumption supplies no independent labels for real media. The earlier coverage figures do not authorize unattended writes.

## Limits

The reviewed writer preserves SRT text and styling. ASS and SSA stay inspection-only. The destination must support exclusive creation, extended attributes, directory sync and no-replace rename. Local exports are private to the app user. Verify read access for any separate player account. A changed filesystem ID or inode blocks recovery, including when device numbers change on a filesystem that uses a device-derived ID. The private bind mount and read-only permission tests cannot establish SMB or NFS write behavior. The desktop makes no unattended saves. Live refresh is available by opt-in and has only been tested with loopback servers.
