# Reelign

*Subtitles that fit your cut.*

**MVP plan for macOS and Linux** · [Decisions](DECISIONS.md) · [Engineering plan](DESIGN.md) · [Glossary](GLOSSARY.md)

Reelign is a desktop application in development for finding and synchronizing existing subtitles across a movie and TV library.

## Download Reelign

GitHub builds each new version. Open the newest [successful build](../../actions/workflows/build.yml?query=is%3Asuccess) marked `master` or with a version such as `v0.2.0`, and download the file for your computer under **Artifacts**. You need a GitHub account for the download, and GitHub deletes the files after 90 days.

Reelign needs [FFmpeg](https://ffmpeg.org/) to read videos. The Linux builds need an x86-64 processor with AVX2. Intel has included it since 2013 and AMD since 2015, except in some low-cost models.

### Arch Linux

This also installs FFmpeg and everything else that Reelign needs. If pacman asks for a Vulkan driver, choose the one for your graphics card.

```sh
sudo pacman -U reelign-*-x86_64.pkg.tar.zst
```

To build the package yourself, clone the repository and run `makepkg -sif` in `packaging/arch`.

### Other Linux distributions

The AppImage needs Ubuntu 24.04, Debian 13, Fedora 40 or anything newer. Install FFmpeg with your package manager. Then allow the file to run and start it.

```sh
chmod +x Reelign-*-x86_64.AppImage
./Reelign-*-x86_64.AppImage
```

If it reports a problem with FUSE, add `--appimage-extract-and-run`.

### macOS

The app needs a Mac with Apple silicon and macOS 13.3 or later.

1. Install FFmpeg with [Homebrew](https://brew.sh/) by running `brew install ffmpeg`.
2. Open the `.dmg` file and drag Reelign to **Applications**.
3. Open Reelign. macOS refuses, because Apple hasn't checked the app. Close the message, but don't select **Move to Trash**.
4. In **System Settings**, go to **Privacy & Security**, scroll down to **Security** and select **Open Anyway**. macOS asks for this again after each new download.

## Run Reelign

To build Reelign yourself, use stable Rust with Cargo and a native build toolchain, including CMake, a C++ compiler and Clang for the speech recognition library. Install FFmpeg with both `ffmpeg` and `ffprobe` on your PATH. The desktop targets macOS and Linux. On Linux, use a Wayland or X11 session with a working desktop file picker.

```sh
cargo run --locked -p reelign-ui
```

### Sync subtitles to a video

1. Select **Choose video** or pass a local movie or episode path to the executable. Reelign looks beside it and in nearby `Subs` and `Subtitles` folders for matching SRT, ASS and SSA files. Both discovery modes skip hidden sidecars, including metadata files created by macOS. For movies, use the video basename followed by language and role tags, as in `Film.en.sdh.srt`, `Film.双语.srt` or `Film.简体&英文.srt`. Release details and common group names can follow too, as in `Film.1080p.BluRay.srt` or `Film.YYeTs.srt`. Reelign recognizes a group by a capital inside the word or from a short list. Any other word, a year, a number or `Part2` could belong to another film, so `Film.Returns.srt` and `Film 2.en.srt` stay separate. If the folder has two videos whose names fit, the longer name gets the file. Reelign also checks embedded SubRip, MOV text, WebVTT, ASS and SSA tracks. It needs no library setup or synchronized SRT.
2. If there is one audio track and subtitles were found, analysis starts immediately. For multiple tracks, use **Next track** to select the dialogue, then **Check subtitles**. Use **Choose subtitles** when nothing matched, or **Add subtitles** to compare other releases with the same video.
3. For SRT, select **Inspect** for a reliable match, **Review timing** for estimated section shifts or **Adjust timing** to set a delay yourself. A positive shift displays lines later. A negative shift displays them earlier.
4. Check the proposed times and select **Save synced copy** or **Save reviewed copy**. Choose a new filename. Reelign preserves SRT text and line breaks and refuses to overwrite files. Nothing is saved automatically.

Subtitle files can use UTF-8, UTF-16 with a byte order mark, or the older Chinese encodings GBK and Big5. If Reelign cannot tell which one a file uses, it says so instead of showing wrong characters. Saved copies use UTF-8.

ASS and SSA tracks are read-only. Inspect the original dialogue with its styling tags and line escapes. Zero-duration events and lines containing only formatting or whitespace are skipped during analysis. Reelign keeps the script intact and does not render timed effects or export styled tracks as SRT.

### Search optional sources

[Configure OpenSubtitles, SubDL or Plex](SOURCES.md) to enable **Search sources** for a video. **Retry sources** keeps successful results and retries failed lookups. Use **F6** to search or retry when the corresponding button is available. Use **Alt+Up** and **Alt+Down** to scroll the source summary. Plex can identify the exact edition and the connected user's selected track. Optional Plex on-demand listings show how many offers exist. Only retrieved text can be compared. All services are off by default.

### What the comparison can and can’t do

Reelign listens for voices with a small detector that is part of the app. It needs no download and no account, and it doesn’t recognize words. It then looks for the times at which the lines start and stop with the voices. It finds a delay of up to five minutes in either direction, the usual playback speeds of films, and cuts that make different parts of a file early or late by different amounts.

It proposes new times only if the speech confirms them from start to end: in the first tenth of the lines, in the last tenth and in every fifth in between. If no line would move by more than 0.7 seconds, the file counts as in sync and keeps its times. If the speech doesn’t confirm the times, the timing stays unclear. This is common for videos with fewer than about a hundred lines, for films in which people hardly ever pause, and for scenes with loud music near the start or the end. If the subtitles have a scene that the video lacks, most of its lines only flash by. A cut that affects fewer lines than a tenth of the file can go unnoticed. To be sure, watch a scene near the start and one near the end.

If the speech gives no answer, an embedded track can still help. Reelign compares embedded text with the speech first and then uses its times to suggest section shifts for another track. Blu-ray PGS image timestamps can also provide estimates for review. Reelign cannot read the words in these images or verify their timing against the dialogue. If the speed differs and every start and end matches after scaling, the preview shows a multiplier such as ×1.041667. The adjustment buttons shift the lines after scaling. Conflicting estimates leave the adjustment to you. **Next section** jumps to each change. Use the one-second and 50 ms controls to adjust the displayed range. **Reset** restores that range's original estimate. If the final line extends past the video, the preview indicates that its end will be shortened to the video runtime.

Without such a track, **Adjust timing** applies a manual shift to the whole file. Try another file if different sections need different changes. A conflicting episode number blocks correction. Timing alone cannot confirm episode identity or translation quality.

Use numbered SRT entries with comma-separated milliseconds, for example `00:00:05,200 --> 00:00:07,772`. The limits are 4 MiB per subtitle and 16 MiB of successfully parsed subtitles per batch. Video size does not count toward either limit. Decoding stops after 12 hours of audio. An audio or embedded subtitle read times out after 90 seconds without data.

Use Tab and Shift+Tab to move between files, Enter to inspect, arrow or page keys to scroll and Escape to return or cancel analysis.

### Browse a library

1. Select **Choose folders** and pick one or more local folders or mounted shares. You can also pass a directory to the executable. Reelign scans subfolders and skips symlinks, hidden entries, common system and disc-layout folders, and videos named `sample`. Add, remove or rescan folders in **Settings**.
2. Reelign says how many TV shows, film series and films it found and which languages it will look for. English is the default. Use **Change languages** to pick others. **Chinese + English** requests one bilingual file. **Simplified or bilingual** prefers Simplified Chinese. It takes a bilingual file that already plays, or one that can be fixed if no Simplified file can. Changing languages later resets every check and keeps previously inspected lines available. Then select **Check**.
3. The **Map** shows every title. Each square is an episode, grouped by season. Each bar is a film. Gray needs nothing. Solid blue needs a decision. A blue outline has no subtitles or couldn't be checked. Point at a mark to see its name. Large sections fold away rows that need nothing. Use **Find a title** or **Ctrl+F** (**⌘F** on macOS) to search.
4. The **Summary** lists the same results by kind of problem, with one action for each. Select a line to see its titles. The two views share the open title.
5. Select **Some don’t need subtitles** to tick shows, film series, films or single episodes, such as films in your own language. Reelign neither checks them nor asks about them, and they no longer count. You can do this before the first check. Clear a tick to bring a title back. With the keyboard, **Tab** moves between rows, **Right** and **Left** between single episodes and films, and **Space** ticks. **Escape** clears only the search.
6. Select **Start** to go through the decisions one at a time, or select any title. The panel compares the speech in the video with the original and proposed subtitle times. **Up** and **Down** move between decisions, **Left** and **Right** between all titles. **Escape** closes the panel.

#### How titles are grouped

- **TV shows** group by season and episode. Seasons can span folders. A tag like `S2025E03` names a year-numbered season. An episode marked `E03` without a season hint appears under **No season number**, separate from specials and season one. A bare leading number counts as an episode only directly inside a season folder. Unnumbered files and numbered extras in its subfolders appear under **No episode number**. The same episode in two folders counts once and lists both files. Two shows with identical names and no year or other distinguishing information can still be grouped together. An id such as `{tvdb-1234}` does not tell them apart, but a year does.
- **Film series** need evidence. Films belong together if they share a folder named like a series, such as `Tin Harbour Trilogy`, or if their titles follow on from each other, as in `Lantern Street 2`. A `Collection` folder counts only if it holds the film it is named after or if every title starts with its name, since collections also gather a director's films. A series whose titles have nothing in common stays separate without a folder. Select the name of a series, then **Not a series**, to list its films separately.
- **Films** without a year group as copies of one title only within one folder, since names such as `trailer` often repeat.

Episodes of a season with the same local problem count as one decision, because they usually come from one release. Each episode still gets the shift measured for it. Films are always decided one at a time, including those in a series.

**Pause** stops unfinished checks until you choose **Resume** or check those titles again. Quitting without pausing lets the app resume automatically on the next launch. An interrupted edition starts again. Completed editions remain available offline.

Open **Settings** with **Ctrl+,** on Linux or **⌘,** on macOS. Under **Checking**, type how many videos to check at a time and choose **Save** or press Enter. Escape discards the edit. Reelign remembers the count locally and uses it for the next batch. To change an active batch, save the new count, then choose **Pause** and **Resume**.

The default is one video at a time. Checks run on this computer. More simultaneous checks use more CPU and memory and can increase network traffic when reading from a mounted share. Optional library searches still run one at a time. If Laravel’s queue cannot represent a count, Settings explains why and keeps your previous choice.

A failed scan leaves the previous catalog intact. If a successful rescan cannot find a file, its mark becomes a dashed outline and it no longer counts. This also applies if a previously detected subtitle disappears, even before the first check. If a video changes size or modification time, Reelign protects any saved check the same way. With no saved results, audio information or cues, a rescan picks up the change automatically. This covers a copy that finishes after the first scan. Stored cues remain inspectable and unavailable editions stay out of progress and new checks. Restore the original files and rescan to reconnect. After intentionally deleting or replacing files, reconnect any other offline shares in the folder and rescan first. Then open **Settings** and select **Remove from the library** below that folder. This discards entries and checks except those with a pending save, saved copy or undo history for a current copy. Verify interrupted operations and undo saved copies before removing those entries. Rescan to import replacements.

When selecting nested folders together, the parent covers its subfolders. Reelign rejects a new folder that overlaps a saved one. A stalled mount can delay folder changes. You can still cancel checks during a scan.

Library checks use the default audio stream. By default they check only nearby files and embedded tracks. To include [configured sources](SOURCES.md), open **Settings**, choose OpenSubtitles or SubDL and paste a key for each new provider. Enable **Search online during library checks** and save. This also checks configured Plex folders. Start with one title to limit requests. Pause the check and wait for the worker to finish before changing sources. Save your changes, then resume. You can still change saving preferences during a check. Folder scans stay local. **No subtitles** means a completed search found no matching subtitle. Reelign then asks whether you need any. File and stream tags are hints, so check the language before saving. A file without a language in its name, such as `Show.S01E01.YYeTs.srt`, counts for the language its text is clearly in. If the text is too short or too mixed to tell, it counts for one of the languages you picked, and you may have to read its lines before you fix it. A file that already plays in time is left alone either way, although a player may not show its language. Checking never writes subtitles.

For Chinese, Reelign goes by the text of a file. A name or an online label in the wrong form of Chinese does not matter. A file named in another language only counts if it is bilingual. The characters tell Simplified from Traditional, and a file with an English line for most Chinese ones counts as bilingual. If you ask for Simplified and there is only a Traditional file, the title says so. Select **Leave as is** to accept it until the next check. If that file is late or players cannot use it yet, the title says that too. Reelign never converts one form into another. If a text is too short or too mixed to tell, the title needs a look. Copies saved by an earlier version stay as they are. Undo one to be asked about that title again.

A subtitle file that Reelign cannot read, or an online search that fails, affects only the languages it could have supplied. If nothing else was found for a language, it **couldn’t be checked**, and the title says why. Your other languages keep their results, and you can save their fixes. After repairing a file, use **Check again**. After a failed search, use **Retry online**. Until then the title keeps mentioning that search. If the video itself is unreadable, its audio cannot be decoded or its files changed during the check, the whole title **couldn’t be checked**.

Reelign stores folder paths, check requests, results, preview text, the words recognized for AI timing and OpenAI’s answers about them in SQLite at `$XDG_DATA_HOME/reelign/reelign.sqlite` on Linux (by default `~/.local/share/reelign/reelign.sqlite`) or `~/Library/Application Support/reelign/reelign.sqlite` on macOS. **Remove** forgets a folder's catalog and undo records and leaves its files in place, including any hidden backups. Verify interrupted saves first. If the original folder or a required backup is permanently gone, an unverified copy may prevent removal of one edition. **Remove** discards the history for the entire folder. Adding it again skips marked copies and leaves their names occupied.

### Fix a title

If a track already plays alongside the video and appears to fit, Reelign leaves it alone. This includes embedded tracks and ASS or SSA files next to the video. A playable track can still belong to the wrong edition. Check the dialogue and timing before watching. A download still needs a file on disk. An SRT in GBK, Big5 or UTF-16 needs a UTF-8 copy even if it fits, because [Plex recommends UTF-8](https://support.plex.tv/articles/200471133-adding-local-subtitles-to-your-media/) and may show the wrong characters otherwise. Reelign cannot save styled scripts, so one in GBK or Big5 asks for a look. **Prepare a single clear match automatically** in Settings opens the decision when only one clear fix remains and no search for that language failed. You still approve saves. A cut that affects only a few lines can go unnoticed, so check a scene before you watch.

1. Read what is wrong and compare the picture with the lines below it. For downloads, check the source, language and edition individually, unless AI timing compared their words with the film. **Copy** keeps the original SRT timing and text. **Fix** saves a corrected copy. If parts of a file are off by different amounts, the panel says so, and the fix moves each part to where it is spoken. **Fix all** does the same for each episode of the season listed in the panel, or for each title on a line of the summary.
2. If the result sounds slightly off, select **Adjust** and move the subtitles with the buttons or by dragging the dark bars. The adjustment is added to the proposed shift of each file being saved.
3. If several files fit, pick one. If the subtitles were made for a different cut, check the lines around each cut before saving the copy. **Open video** lets you adjust a local file manually.
4. If a title has no subtitles, say whether you need them. **No** settles it for good, for that language only if you picked several. **Yes** keeps it on the list. Put a file next to the video and select **Check again**, or choose **Search online** after configuring [online sources](SOURCES.md). For a group of episodes, **Check again** and **Not needed** apply to the group. **Search online** searches once for the displayed episode, file and language, even with online library checks off. Review the result here to copy it, fix it or leave it alone. To change your mind, open the title and select **I do need subtitles**, **I don’t need subtitles** or, after a yes, **Not needed**.
5. **Leave as is** settles a decision until the title is checked again. **Undo** takes back the last answer, including every file saved with it, until you give another one.

The default destination is a new file next to the video, such as `Film.en.srt`. If another file has that name, for example your own late subtitle, the copy goes next to it as `Film.reelign.en.srt`. The panel names the place before you save. In **Settings**, you can choose a local export or keep an alternate such as `Film.reelign.en.srt` beside the source subtitle. Downloads use the video folder for alternates. The two names stay distinct even in the same folder. The replacement preference puts replacement first when you review a managed copy in **See every line**. It never replaces a file from the summary or the decision panel.

Reelign never changes, renames or replaces your own files. If the second name is taken too, another video could claim the names or the folder is read-only, the copy goes to the app's `exports` folder and keeps the video's name. The same happens if the file system lacks safe installation or the folder changed after the check, but Reelign may only notice that while saving. It then says so afterwards. For example, both `Film.mkv` and `Subs/Film.mp4` could use `Subs/Film.en.srt`. For a destination in `Subs` or `Subtitles`, Reelign needs to check the folder above it. If that folder lies outside the library, Reelign exports locally. Section estimates can only be exported locally after review. **Show** opens the folder after such a save.

**Files and details** lists every file of a title with its evidence. **See every line** shows the complete subtitle file with original and proposed times and offers saves for one language at a time. **Replace the saved copy** asks you to confirm the destination. Reelign verifies that the previous copy is its own and unchanged, then backs it up before replacing it. Undo restores that version even if the replacement has been removed outside Reelign. After an interruption, reconnect the original folder and select **Check what was saved** before undoing either version. This never approves a new copy.

During a folder scan you can still pause checks. Saves and undo become available when the scan finishes.

The library can save checked local and downloaded SRT files. Embedded tracks and ASS/SSA are read-only. A track that is late, in a separate folder or in GBK or Big5 still needs a look. A name that doesn’t identify the title, a missing season or conflicting languages in a name, as in `Film.en-ja.srt`, can prevent a save. Chinese targets share the Plex suffix `.zh.srt`, so the second copy gets the name `Film.reelign.zh.srt`. The app creates copies with private permissions (`0600` on Linux). A player running under a separate account may need read access.

**Refresh the exact Plex item after saving** is a separate opt-in. Enable it before saving a checked, mapped item. Only a verified library copy qualifies. A save never waits for Plex. The requests follow in the background, one after another. If Plex does not answer, Reelign asks again by itself, at most an hour later, and also after a restart. To ask at once, open **Files and details** and choose **Retry Plex refresh**. Every attempt checks the match and saved file again without writing another copy. A successful request does not confirm that Plex has indexed or selected the track. [Isolated tests](M4-VERIFICATION.md) cover this workflow. Live server compatibility and unattended saving remain unverified.

### Let AI time what a check can’t

A check compares the voices in the video with the subtitle times. This settles most films and episodes. Where it can’t, for example in very talkative or very short videos, AI timing can compare words instead. It is off by default. The single-video screen never uses it.

1. Get an [OpenAI API key](https://platform.openai.com/api-keys) with credit. A ChatGPT subscription doesn’t include API use.
2. Open **Settings**. Under **AI timing**, turn on **Try AI when a check can’t fix the timing** and select **Paste key**.
3. Select **Save**. Reelign downloads a 574 MB speech model once. It then starts on every title marked **timing unclear** or **different cut**, without another click.

A film can take from several minutes to more than an hour, depending on its length and your computer. Checks go first: no film starts while a check is waiting. **Pause** stops AI timing too. If you pause or quit while Reelign recognizes the speech of a film, it starts that film again later. Recognized speech and usable answers are kept, so another subtitle, another language or a retry doesn’t repeat them. **Check again** asks OpenAI only about what has changed, so the same files get the same result. To get new answers, open a title that AI timing has settled and select **Ask AI again**. This checks the title again and costs about as much as the first time. If you have saved the fix, undo it first. After **Search online** the link only appears if library checks search online too, because the check would otherwise lose the download.

To work on several films at once, change the number under **AI timing**. Each film needs about 2 GB of memory. A higher number applies at once. After you lower it, films in progress still finish.

AI timing tries the files in order until one fits.

- **A fix is ready.** The summary lists it under **can be fixed with AI timing**, with the usual **Fix** and **Fix all**. **Fix all** includes downloads here, because their words were compared with the film. A file whose language or kind of Chinese is a guess is listed under **need a closer look** instead, so you see its lines first. Nothing is saved until you click.
- **The file already fits.** The title needs nothing, or offers a copy with the original times. If the text leaves open which kind of Chinese it is, you still take a look.
- **It fits, but can’t be saved.** The file name gives conflicting languages, as in `Show.S01E01.en-ja.srt`. The title says so.
- **Nothing fits.** The title says that no good subtitle was found, or names another kind of Chinese that you have.
- **AI timing can’t go on.** For a refused key, missing credit, a lost connection or a failed download, the library shows the reason once. Fix the problem and select **Try again**. This resumes every waiting title. Films on a drive that is not connected wait until it is back, and then carry on by themselves.

AI timing only moves lines. It never changes, translates or adds text. It accepts a file if at least half of the lines match words in the film and at least 60% of those matches agree with the lines around them. A few lines can still be off, so check a scene before you watch. If a stretch has too few reliable matches, for example because of songs, poor sound or a cut just before the end, it moves with the lines around it. A cut hidden there can go unnoticed, and those lines can be off by the size of that cut. Styled scripts, forced tracks, files for another episode and titles with an unclear name stay with you.

[What leaves your computer](SOURCES.md#ai-timing) lists exactly what OpenAI receives.

### Development checks

In a new checkout on Linux, run `dev/warm-build` first. The first run on a computer compiles the dependencies and keeps them in `~/.cache/reelign-builds`, which takes about 3 GB. After that, every other checkout gets a copy within seconds. Its tests, Clippy and development builds compile only Reelign itself, but a release build still compiles everything. After a change to `Cargo.lock`, a `Cargo.toml` or the Rust version, the next run compiles the dependencies again. The script also removes stored builds that nobody used for two weeks.

The [speech tests](crates/reelign-align/tests/speech.rs) cover delays, speeds, cuts, silence and dialogue that repeats. The optional [video test](crates/reelign-app/src/video/tests.rs) requires Python 3, eSpeak NG and FFmpeg. It generates spoken video, which stays in the target folder for the next run, evaluates exported SRT times against the inserted audio samples, and checks a delayed second audio stream and an embedded SRT. It supplies no synchronized subtitle. The same command tests styled embedded tracks and retries against local service doubles with temporary video and catalog files.

```sh
cargo build --locked -p reelign-ui
REELIGN_BIN="$PWD/target/debug/reelign" cargo test --locked -p reelign-app -p reelign-ui --lib -- --ignored --nocapture --skip ai::trial
```

The workspace tests also cover the separate [subtitle-to-subtitle comparison](crates/reelign-align/tests/ground_truth.rs). Independent editions still need separate evaluation.

```sh
cargo test --locked --workspace
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
```

GitHub runs `cargo test --locked --workspace` for every pull request and every change to `master`. The other checks run only on your computer.

To check on Linux that the tests notice a broken rule, list rules in a file as [break-rules.py](dev/break-rules.py) describes and run `python3 dev/break-rules.py RULES`.
It breaks one rule at a time in temporary copies and names the test that caught it, or reports that the normal tests missed it.
Add `--ignored` to try the ignored tests on the rules that were missed, and `--skip TEST` for each one that cannot run on your computer.

To click through the app, use the development build, `target/debug/reelign`. The slow parts, speech recognition and the comparison of times, are optimized in it too. It has two settings for tests that a release build doesn't have:

- `REELIGN_OPENAI_URL=http://127.0.0.1:PORT` sends the questions of AI timing to a stand-in on this computer.
- `REELIGN_SPEECH=FOLDER` keeps recognized speech in that folder. Another test library with the same films then has it within seconds instead of minutes. After any change to the recognition, its models or its dependencies, the app listens again. Leave it unset when you test recognition itself, pausing or quitting, and for one short film in every final app check.

The optional [AI timing trial](crates/reelign-app/src/ai/trial.rs) runs speech recognition, matching and placement on real films and compares the result with times found independently. It needs the speech model, an OpenAI key and your own films. Its first lines describe the folder.

```sh
cargo build --locked --release -p reelign-ui
REELIGN_TRIAL=/path/to/trial REELIGN_BIN="$PWD/target/release/reelign" cargo test --locked --release -p reelign-app -p reelign-ui --lib ai::trial -- --ignored --nocapture
```

To compare the five synthetic subtitle-only tracks with [FFsubsync](https://github.com/smacke/ffsubsync) and [ALASS](https://github.com/kaegi/alass), install `ffsubsync` and `alass-cli` on your PATH and run the optional test below. The [benchmark](crates/reelign-app/tests/baselines.rs) uses temporary SRT files and reports median, 95th-percentile and maximum error across all 144 entry boundaries per track. Neither tool is needed to run Reelign.

```sh
cargo test --locked -p reelign-app -p reelign-ui --test baselines -- --ignored --nocapture
```

The [Linux source tests](crates/reelign-app/src/services/tests/library.rs) use the same executable, two temporary media folders and loopback service doubles to check retries, stale results, preview access and saved downloads. The [Linux library test](crates/reelign-app/src/tests/library.rs) creates temporary media and an isolated catalog. It checks 30 episodes, three duplicate editions, two targets, cancellation, a killed worker, offline cue inspection and invalidation after a subtitle changes. It needs FFmpeg and the desktop executable.

```sh
cargo build --locked -p reelign-ui
REELIGN_BIN="$PWD/target/debug/reelign" cargo test --locked -p reelign-app -p reelign-ui --lib interrupted_worker -- --ignored
REELIGN_BIN="$PWD/target/debug/reelign" cargo test --locked -p reelign-app -p reelign-ui --lib supervised_worker -- --ignored
```

To click through the real app on Linux without a screen, use [dev/drive.py](dev/drive.py). It opens the app on a virtual display with a copy of your videos and its own settings, so your library stays untouched. Each command returns once the window has come to rest. Its first lines list the commands and what to install.

```sh
dev/drive.py start demo --media /path/to/videos
```

The desktop starts its own worker. To process pending checks in the current catalog without opening a window, run `cargo run --locked -p reelign-ui -- queue:work --stop-when-empty` while the desktop is closed. Checks that wait for a missing drive only go on once the desktop has seen it again. This manual command defaults to one check. Add `--concurrency COUNT` to specify a different count.

### Release a version

GitHub builds the downloads only for a new version.

1. Change `version` in `Cargo.toml` and run `cargo check` so that `Cargo.lock` follows. To try the build before merging, run `gh workflow run build.yml --ref BRANCH`.
2. Merge both into `master`. This starts a build. Pushing a tag such as `v0.2.0` starts one too, but the files are always named after `Cargo.toml`.
3. Check that the build passed. If GitHub had no Mac, run `gh run rerun RUN_ID --failed`. If something needs a fix, merge it and run `gh workflow run build.yml --ref master`.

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

Reelign checks [OpenSubtitles.com](https://ai.opensubtitles.com/api-docs) before [SubDL](https://subdl.com/api-doc/) when both are enabled. Users choose which sources to enable and supply any required account access. Reelign prefers local candidates and respects download limits. An unavailable service never prevents local checks. Online searches send only the lookup fields needed by that service. Video and audio stay on the local network. If you turn on [AI timing](#let-ai-time-what-a-check-cant), OpenAI receives the recognized words and subtitle text.

## Library and review

- **The map** shows every title by show and season, film series, or single film. It answers where the problems are.
- **The summary** lists the same decisions by kind and offers one action for each. It answers what to do about them.
- **The panel** shows the speech in the selected audio track, the original and proposed times, and the lines around them. Accept, adjust, choose another file, leave it, or check again. There is no player.

## Assisted decisions

| Evidence | Action |
| --- | --- |
| A sidecar or embedded track available to the player already fits | Mark it in sync and leave it alone |
| A track in a separate folder or download fits without correction | Save it unchanged if the destination is safe |
| One candidate has a reliable correction across the whole edition | Save a retimed copy and record how to undo it |
| Candidates disagree, evidence is sparse, or an edit is ambiguous | Show the alternatives and the reason for review |
| The timing stays uncertain and AI timing is on | Match the lines to the recognized words. Propose the first file that fits, or report that no good subtitle was found |
| All enabled searches finished and found no suitable track | Mark the target missing and offer another search |
| A source failed and the search is inconclusive | Offer a retry and retain any useful candidates |

Safety takes priority over preference. Reject a wrong episode regardless of format. The app never silently replaces an existing user file. If two targets map to the same destination, the copies get distinct names.

## Scope and delivery

| Milestone | What must work before moving on |
| --- | --- |
| 1. Prove alignment | Compare one or more local SRTs with the selected video’s dialogue. Recover shifts and drift, leave aligned files untouched, send suspected mismatches or cuts to review and let the user save a corrected copy. |
| 2. Browse a real library | Scan mounted folders, navigate shows and movies, select targets, run persistent jobs, inspect cues, and resume after quitting. |
| 3. Expand discovery | Expand embedded format support, read local ASS/SSA, add configurable online search and connect Plex directly. A failed Plex import still leaves the folder workflow usable. |
| 4. Enable assisted saving | Validate automatic decisions on held-out media, protect originals, verify writes on mounted shares, support undo and refresh the affected Plex item when enabled. |

The MVP aligns deterministically. Optional [AI timing](#let-ai-time-what-a-check-cant) takes over only where that finds no answer. The MVP excludes playback, translation, new subtitle text, optical character recognition, plugins and additional media servers. The [engineering plan](DESIGN.md) gives the implementation and acceptance tests.
