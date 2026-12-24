# Reelign decisions

[Product plan](README.md) · [Engineering plan](DESIGN.md) · [Glossary](GLOSSARY.md)

**Reelign** combines *reel* and *align* and is pronounced “re-align”. The project directory and Rust package prefix use lowercase `reelign`.

## Agreed MVP

| Decision | Reason |
| --- | --- |
| Build a general-purpose subtitle library manager suitable for public sharing. | The motivating case is a Plex library on a NAS, but the workflow should work for other libraries and languages. |
| Start with folders accessible through the operating system, including SMB and NFS mounts. | Users can select their existing media without moving it or installing software on the NAS. |
| Use Rust and GPUI on macOS and Linux. Bootstrap the backend with Laravel Rust. | Native library browsing and persistent background work can share a desktop application. Laravel supplies services, jobs, queues, events and database setup. Web routing is unnecessary. |
| Keep the catalog, work queue and cached evidence in local SQLite storage and local files. | The desktop can resume a run without rescanning the NAS or requiring a separate database or queue server. |
| Integrate Plex directly behind a small internal interface. | This covers the first real workflow and keeps Plex specifics out of the engine. A second integration can guide future extraction. |
| Discover local files, embedded text, available Plex subtitles and user-enabled online sources. | A Plex search result may be temporary. A missing or inaccessible Plex track must leave other sources usable. |
| Allow one or more configurable targets, including bilingual tracks. | Simplified Chinese and Chinese–English bilingual subtitles are the motivating choices. They can be alternatives or separate requested outputs. |
| Align multiple candidates before choosing a winner. | Release labels, picture resolution and filenames cannot prove that dialogue follows the same timeline. |
| Use deterministic timing analysis and keep the alignment engine independent. | Constant delays, progressive drift and edits across releases need reproducible tests. Cache evidence once per edition and selected audio track. |
| Ship a small voice detector with the app and accept a file only if every part of it follows the speech. | Real films have music and noise, and in a thousand lines something always looks odd. Judging parts instead of single lines settles most real files without AI and still refuses other episodes and hidden cuts. |
| Fall back to AI only where that analysis finds no timing, and only if the user turns it on. | The alternative is to review the file by hand, which nobody wants to do. Speech becomes text on the user’s computer. A language model only says which phrase each subtitle line belongs to. Ordinary code turns those matches into times and decides whether to accept them. |
| Use assisted saving. | Save high-confidence results automatically, preserve originals and support undo. Show ambiguous cases and their evidence for human review. |
| Open to the library as a map of titles, with a summary of the same decisions. | Users need to see where the problems are and settle them without browsing folders. A season usually shares one release and one fix. Films do not, even within a series. |
| Organize movies and shows as a library with series, seasons, episodes and individual inspection. | Users need progress counts, exceptions and cue-level evidence without playing media inside the app. |
| Produce persistent, Plex-compatible subtitle files next to the video when safe. | Playback stays in the user's player. Corrections remain usable independently of Plex Auto-Sync. |
| Prove alignment first, then add the library, integrations and automatic saving. | A benchmark can expose false matches before they affect a whole library. |

## Deferred

- **Plugins and other servers.** Plex is the only server in the MVP. Revisit a public Rust interface when adding Jellyfin or another real integration. Recompiling to add an integration is acceptable. A runtime plugin loader is unnecessary.
- **More AI.** The MVP works without AI. It uses AI only to recognize speech and to match lines to the words. Signing in with ChatGPT, other models, translation and generating new subtitles are outside the current scope. Transcripts are evidence for timing and are never saved as subtitles.
- **Playback.** Inspection uses text, timestamps and timing evidence. The desktop app does not need a player.

## To validate before release

- Verify whether the connected Plex account can retrieve a selected on-demand subtitle from a real server. The folder workflow must pass with Plex disconnected.
- Confirm provider access, limits and language metadata. OpenSubtitles and SubDL are the proposed starting points. No provider is mandatory.
- Calibrate automatic acceptance on representative editions and test safe writes, restart and undo on mounted shares. Avoid promising an accuracy percentage before measurement.
- Choose the project license and distributable dependencies before publishing. The benchmark tools are candidates for comparison, with no commitment to bundle them.
