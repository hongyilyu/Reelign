# Optional subtitle sources

Reelign starts with local discovery only. Opening a video or scanning a folder does not contact a service. To search online for one video, configure the services you want, restart Reelign and select **Search sources**. You can use Plex alone, either subtitle provider alone or a combination. Local files and embedded tracks remain available when a server fails.

## Configure access

Use the directory containing `reelign.sqlite`. On Linux this is `$XDG_DATA_HOME/reelign`, normally `~/.local/share/reelign`. On macOS use `~/Library/Application Support/reelign`. Keep the directory private. Create the following files with a private editor and owner-only permissions (mode `0600`). Each key or token goes on a single line. These files contain plaintext credentials. Keep them out of logs, command lines, version control and shared folders. Reelign refuses symlinks and files owned by another user or accessible to the group or others.

| File | Contents |
| --- | --- |
| `sources.json` | Only the settings for the services you choose |
| `opensubtitles.key` | [OpenSubtitles API key](https://ai.opensubtitles.com/api-docs) |
| `subdl.key` | [SubDL API key](https://subdl.com/api-doc/) |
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

Replace the example host, directories and numeric Plex library section IDs. Set `local` to the resolved path of the mounted folder. Library scans resolve folder aliases before matching paths. Use an HTTPS server origin with a trusted certificate. Plain HTTP is allowed only on `127.0.0.1` and `[::1]`. Leave passwords and tokens out of the URL. Omit any service you don't use. To disable all network discovery, remove the settings file and restart.

For the single-video screen, use up to 12 lowercase two-letter language codes or `zh-cn` and `zh-tw` for Chinese variants. Provider support varies. Language labels are search hints. Verify the script and dialogue in the preview. The Plex selection can be checked without a language list.

## Library checks

Leave `library` off for local-only queue processing. Set it to `true` to include configured services in **all queued checks**, including checks resumed on restart. A large batch can use many provider requests. Test one mapped video first. **Recheck** includes already completed editions. Use **Cancel all** before changing settings, then restart Reelign.

The library searches for the languages picked in the app. Each Chinese variant uses its own code. The bilingual target searches both variants and still requires evidence of a bilingual file. Plex selection checks apply only inside mapped folders. Direct providers cover all roots. A missing season, missing episode in a season folder or conflicting identity blocks an online check without sending a guessed title. Local candidates remain inspectable.

**Check again** on a title that couldn't be checked repeats the local checks and retries failed lookups. Successful downloads and empty responses for the same edition, targets, settings and unchanged files survive worker restarts during retries. A positive Plex listing leaves the check blocked only when a target for that language still lacks usable text. A listing-only retry checks Plex again and retains completed provider searches. A new check after adding a local file can pick it up. Reconnect missing files before rescanning. The catalog retains preview text, source attribution and partial search results in local SQLite. It stores no service credentials or temporary search links. Forgetting the folder removes these records.

## What the search does

- **Plex** reads the mapped section and checks the exact file, media version and part against full item metadata. Verify the displayed title, year or episode, edition name when available and part ID on one file first. An ambiguous path or conflicting episode is a failed check. Reelign never uses the returned server path as a local destination.
- **OpenSubtitles** receives a title, language, media type and, when known, year or season and episode. The title comes from the mapped Plex item, the catalog title or the video filename. The [OpenSubtitles API](https://blog.opensubtitles.com/opensubtitles/how-to-build-a-movie-subtitle-finder-cli-with-python-and-the-opensubtitles-api) uses a file ID to request a temporary download URL. Reelign uses the API key without signing in to a user account.
- **SubDL** receives the same lookup fields. Its [search API](https://subdl.com/api-doc/) takes the API key in the query. Reelign downloads a ZIP without the key and reads a single matching text file in memory. It skips full-season packs and rejects ambiguous archives.

Reelign requests at most one download per enabled provider and language in a search. These requests can consume quota. No video, audio, subtitle text or directory path is uploaded to a subtitle provider. The client ignores system proxies and refuses redirects. Each response and expanded subtitle is limited to 4 MiB. A comparison allows up to 16 MiB of successful downloads in addition to the local input budget.

Inspect a result to check its original timestamps and text. A matching local subtitle keeps its path and gains the provider attribution. **Retry sources** keeps successful results, including completed searches with no match. If audio decoding fails, retry in the same comparison to reuse downloaded text. After resolving duplicate items or selections on the Plex server, retry to refresh the match. An unavailable service, expired stream, rate limit or malformed response leaves the affected search incomplete. Reelign shows a rate limit’s retry time in GMT. It pauses requests to that service in the current worker or single-video session for up to 24 hours. An individual blocked check also retains the retry time across worker restarts. After correcting credentials or mapping settings, restart Reelign. In single-video mode closing the comparison discards its downloads.

## Plex search and selection

[Plex on-demand search](https://support.plex.tv/articles/subtitle-search/) supports movies and episodes on Plex Media Server 1.13.8.5395 or later. Supported clients include Plex Web, Apple TV, Android, iOS and Roku. Plex can send search information to OpenSubtitles. Its on-demand downloads belong to the connected user and can disappear when the selection changes.

| Operation | What Reelign can use |
| --- | --- |
| Read a selected subtitle | For an embedded track, mark its stream in the local comparison. For an exposed SRT, ASS or SSA sidecar, request the [Plex stream](https://developer.plex.tv/pms/) with `autoAdjustSubtitle=0` to obtain original timing. Access and availability depend on the server. |
| List on-demand offers | Set `plex.search` to `true` and supply languages. For a mapped item, Reelign requests a count per two-letter language. A listing contributes no subtitle text or timing evidence. |
| Add or select an offer | Reelign does neither. Installing an offer may change the user's selected subtitle. Try a direct provider to obtain text for analysis. |

The [server API reference](https://developer.plex.tv/pms/) gives no reliable read-only method to obtain original text from an unselected offer. [Python PlexAPI](https://python-plexapi.readthedocs.io/en/stable/_modules/plexapi/video.html#Video.searchSubtitles) and [Nuvio's client tests, section 8](https://github.com/current/nuvio-native/blob/main/docs/pms-api.md) distinguish a language-only search GET from an installation PUT. Reelign sends only GET requests to Plex and discards temporary search keys. This behavior has been tested against local service doubles. Live compatibility, including retrieval of a selected on-demand subtitle, remains unverified.
