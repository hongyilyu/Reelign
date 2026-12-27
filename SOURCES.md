# Optional subtitle sources

Reelign starts with local discovery only. Opening a video or scanning a folder does not contact a service. To search online for one video, configure the services you want and select **Search sources**. You can use Plex alone, either subtitle provider alone or a combination. Local files and embedded tracks remain available when a server fails.

## Configure access

In **Settings**, enable OpenSubtitles or SubDL and use **Paste key** to add or change its key. Choose **Save** to apply the changes. Reelign shows whether a key is saved and leaves it on disk when you turn off the provider. Clear your clipboard after pasting. Existing language and Plex settings stay in place. Configure Plex paths and the server token in the files below. You can also configure the providers there.

Use the directory containing `reelign.sqlite`. On Linux this is `$XDG_DATA_HOME/reelign`, normally `~/.local/share/reelign`. On macOS use `~/Library/Application Support/reelign`. Keep the directory private. Create the following files with a private editor and owner-only permissions (mode `0600`). Each key or token goes on a single line. These files contain plaintext credentials. Keep them out of logs, command lines, version control and shared folders. Reelign refuses symlinks and files owned by another user or accessible to the group or others.

| File | Contents |
| --- | --- |
| `sources.json` | Enabled services, library search, languages and optional Plex mappings |
| `workflow.json` | Optional `destination` (`beside_video`, `alternate`, `replace` or `export`), the switches `prepare`, `refresh` and `ai`, which default to off, and `ai_films`, the number of films timed at once |
| `opensubtitles.key` | [OpenSubtitles API key](https://ai.opensubtitles.com/api-docs) |
| `subdl.key` | [SubDL API key](https://subdl.com/api-doc/) |
| `openai.key` | [OpenAI API key](https://platform.openai.com/api-keys) for [AI timing](#ai-timing) |
| `plex.token` | [Plex token](https://support.plex.tv/articles/204059436-finding-an-authentication-token-x-plex-token/) for the user whose selection you want to check |

For example, this configuration enables both providers and reads the selected Plex subtitle. It leaves Plex on-demand search off.

```json
{
  "library": false,
  "languages": ["en", "zh-tw"],
  "opensubtitles": true,
  "subdl": true,
  "plex": {
    "url": "https://plex.example.org:32400",
    "search": false,
    "mappings": [
      {"local": "/mnt/TV", "server": "/media/TV", "section": 7, "kind": "episode"},
      {"local": "/mnt/Films", "server": "/media/Films", "section": 4, "kind": "movie"}
    ]
  }
}
```

Replace the example host, directories and numeric Plex library section IDs. Set `local` to the resolved path of the mounted folder. Library scans resolve folder aliases before matching paths. Use an HTTPS server origin with a trusted certificate. Plain HTTP is allowed only on `127.0.0.1` and `[::1]`. Leave passwords and tokens out of the URL. Omit any service you don't use. To disable all network discovery, remove the settings file and restart. [AI timing](#ai-timing) has its own switch in `workflow.json`.

On the single-video screen, **Search sources** uses the languages in `sources.json` if supplied. Otherwise it uses the library languages, or English if you haven't picked any. Use up to 12 lowercase two-letter codes or `zh-cn` and `zh-tw` for Chinese variants. The library’s **Search online** button uses the language of that particular request. Provider support varies. Language labels are search hints. Verify the script and dialogue in the preview. The Plex selection can be checked without a language list.

## Library checks

Leave `library` off to keep ordinary checks local. Turn it on to include configured services in regular checks, including checks resumed on restart. A large batch can use many provider requests. Test one mapped video first. **Check again** includes completed titles. Pause the check and wait for the worker to finish before changing sources. Save your changes, then resume. Restart after editing files by hand. Changing service settings affects new searches and retries. You can still save text from a completed check if the files, target and edition are unchanged. A malformed `sources.json` leaves saving preferences available. If Reelign cannot read `workflow.json`, fix the file and reopen Settings before saving a subtitle. [AI timing](#ai-timing) has its own switch and sends text to OpenAI while it is on, even with `library` off.

For a missing track, or if only another form of Chinese was found, **Search online** starts one library check for that video and language. It uses the catalog title, season and episode, including information from folders, and leaves your search preference unchanged. A fresh search checks the requested language and the current Plex selection again. Earlier downloads for other targets can stay in the comparison if the edition, settings and files still match. Pause and resume keep the request. A changed source configuration stops it. A failed search affects only that language, and subtitles that another source found can be used. Use **Retry online** to repeat it with your current settings or **Check again** to return to regular checks. With online library checks off, **Check again** does not repeat the search and drops downloads you have not saved, so the language stays unchecked. A completed one-time search offers the same review, save and undo actions as any library check.

The library searches for the languages picked in the app. Each Chinese variant uses its own code. The bilingual target searches both variants and still requires evidence of a bilingual file. Plex selection checks apply only inside mapped folders. Direct providers cover all roots. A missing season, missing episode in a season folder or conflicting identity blocks an online check without sending a guessed title. Local candidates remain inspectable.

**Check again** repeats local checks and retries failed lookups when online library checks are enabled. During retries, successful downloads for the same edition, targets, settings and unchanged files survive worker restarts. So do empty responses in the language that failed. If a new search names a file from the last check again, Reelign reads the stored text and does not download it a second time, even after you changed languages, settings or nearby files. The Plex match and selection are read again each time. For Chinese, the text of a download decides. When any other downloaded filename conflicts with the provider’s language tag, for example `Film.pt.BR.srt` or `fr-CA.srt` labeled English, you can inspect the text but cannot save it from the library. A bare word like `It.srt` could be a title. Reelign relies on the provider label in that case. A role suffix can make the same word look like a language code. For example, Reelign treats `It.SDH.srt` as Italian and limits it to inspection if labeled English. Check the dialogue before saving. Other candidates remain usable. A positive Plex listing leaves a language unchecked only while nothing was found for it. A listing-only retry checks Plex again and retains completed provider searches. A new check after adding a local file can pick it up. Reconnect missing files before rescanning. The catalog retains preview text, source attribution and partial search results in local SQLite. It stores no service credentials or temporary search links. Forgetting the folder removes these records.

## What the search does

- **Plex** reads the mapped section and checks the exact file, media version and part against full item metadata. Verify the displayed title, year or episode, edition name when available and part ID on one file first. An ambiguous path or conflicting episode is a failed check. Reelign never uses the returned server path as a local destination.
- **OpenSubtitles** receives a title, language, media type and, when known, year or season and episode. The title comes from the mapped Plex item, the catalog title or the video filename. The [OpenSubtitles API](https://blog.opensubtitles.com/opensubtitles/how-to-build-a-movie-subtitle-finder-cli-with-python-and-the-opensubtitles-api) uses a file ID to request a temporary download URL. Reelign uses the API key without signing in to a user account.
- **SubDL** receives the same lookup fields. Its [search API](https://subdl.com/api-doc/) takes the API key in the query. Reelign downloads a ZIP without the key and reads a single matching text file in memory. It skips full-season packs and rejects ambiguous archives.

Reelign requests at most one download per enabled provider and language in a search. These requests can consume quota. No video, audio, subtitle text or directory path is uploaded to a subtitle provider. OpenAI is not one of them. [AI timing](#ai-timing) lists what it receives. For these searches and for OpenAI, the client ignores system proxies and refuses redirects. Each response and expanded subtitle is limited to 4 MiB. A comparison allows up to 16 MiB of successful downloads in addition to the local input budget.

Inspect a result to check its original timestamps and text. An equivalent local subtitle with the same language keeps its path and gains the provider attribution. A shifted embedded track cannot replace a writable download. **Retry sources** keeps successful results, including completed searches with no match. If audio decoding fails, retry in the same comparison to reuse downloaded text. After resolving duplicate items or selections on the Plex server, retry to refresh the match. An unavailable service, expired stream, rate limit or malformed response leaves the affected search incomplete. Reelign shows a rate limit’s retry time in GMT. It pauses requests to that service in the current worker or single-video session for up to 24 hours. If a service does not answer for two titles in a row, a library check goes on without it and tries again after a few titles, at the latest after a minute. The titles in between say that the service is unavailable, and you can retry them. **Search online**, **Retry online**, **Retry sources** and checks of up to ten titles always ask the service. Once the daily OpenSubtitles downloads are used up, it pauses only downloads there, until midnight UTC, and keeps searching. A failed search also retains the retry time across worker restarts. Restart after changing keys or mappings outside Settings. In single-video mode closing the comparison discards its downloads.

## AI timing

[AI timing](README.md#let-ai-time-what-a-check-cant) uses two services. Both stay unused until you turn it on.

- **OpenAI** receives the words recognized in the film, the lines of a subtitle that a check could not time, and their numbers and times. Requests go to `https://api.openai.com/v1/responses` for the model `gpt-6-luna`. OpenAI never receives the audio, the video, the title, a file name or a path. To find out whether OpenAI answers your key, Reelign first sends a fixed example with one phrase and one line. It does so once per launch if titles are waiting, after you change the key and after you select **Try again**. While AI timing is stopped, for whatever reason, a new launch does not ask on its own.
- **Hugging Face** serves the speech model from a fixed revision. Reelign verifies the published SHA-256 checksum before it installs the file. An interrupted download continues later. Hugging Face redirects it to its own storage, so this download follows redirects and has no 4 MiB limit. The model stays in the `models` folder beside the database.

Speech recognition runs on your computer. The recognized words and OpenAI’s usable answers stay in the local catalog until you remove the folder from the library. The answers only hold line and phrase numbers.

Reelign asks OpenAI not to store the answers. OpenAI can still keep requests and answers for up to 30 days [to detect abuse](https://developers.openai.com/api/docs/guides/your-data). It does not train on API data unless you allow that in your OpenAI account. Your key pays for each request. A subtitle for a feature film usually costs one to four US cents. To limit your spending, create the key in an OpenAI project with a budget.

You can replace the key during a check. To remove it, turn off AI timing and delete `openai.key`.

## Plex search and selection

[Plex on-demand search](https://support.plex.tv/articles/subtitle-search/) supports movies and episodes on Plex Media Server 1.13.8.5395 or later. Supported clients include Plex Web, Apple TV, Android, iOS and Roku. Plex can send search information to OpenSubtitles. Its on-demand downloads belong to the connected user and can disappear when the selection changes.

| Operation | What Reelign can use |
| --- | --- |
| Read a selected subtitle | For an embedded track, mark its stream in the local comparison. For an exposed SRT, ASS or SSA sidecar, request the [Plex stream](https://developer.plex.tv/pms/) with `autoAdjustSubtitle=0` to obtain original timing. Access and availability depend on the server. |
| List on-demand offers | Set `plex.search` to `true` and supply languages. For a mapped item, Reelign requests a count per two-letter language. A listing contributes no subtitle text or timing evidence. |
| Add or select an offer | Reelign does neither. Installing an offer may change the user's selected subtitle. Try a direct provider to obtain text for analysis. |

The [server API reference](https://developer.plex.tv/pms/) gives no reliable read-only method to obtain original text from an unselected offer. [Python PlexAPI](https://python-plexapi.readthedocs.io/en/stable/_modules/plexapi/video.html#Video.searchSubtitles) and [Nuvio's client tests, section 8](https://github.com/current/nuvio-native/blob/main/docs/pms-api.md) distinguish a language-only search GET from an installation PUT. Discovery uses only GET requests and discards temporary search keys. Reelign never selects or adds a search offer. This behavior has been tested against local service doubles. Live compatibility, including retrieval of a selected on-demand subtitle, remains unverified.

## Refresh after saving

Enable **Refresh the exact Plex item after saving** separately from library search. The check must have resolved an exact Plex match. After verifying the installed library copy, Reelign checks the mapping, server, section, title or episode, media and part again. If the metadata omits the section, Reelign also checks the section listing. It requests `PUT /library/metadata/{ratingKey}/refresh` for that one item. Local exports do not request refreshes. The token must allow item refresh and the server must be able to read the file.

If the request is pending after a failure or restart, check the mapping, credentials and file, then choose **Retry Plex refresh** in **Files and details**. A lost response can mean the server already received the request. Retry may repeat the request. It never saves the subtitle again. These checks use local server doubles. Live refresh and player pickup remain unverified.

## What comes with the app

Checks find voices with [Silero VAD](https://github.com/snakers4/silero-vad) 6.2, in the [format of whisper.cpp](https://huggingface.co/ggml-org/whisper-vad). The [model file](crates/reelign-app/models/ggml-silero-v6.2.0.bin) (885 KB, SHA-256 `2aa269b785eeb53a82983a20501ddf7c1d9c48e33ab63a41391ac6c9f7fb6987`) is part of the executable. It runs on your computer, and a check never sends or stores the sound.

> MIT License
>
> Copyright (c) 2020-present Silero Team
>
> Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:
>
> The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
