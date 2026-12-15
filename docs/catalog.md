# Trakt catalog and source discovery

Trakt is the only provider for new metadata. The source resolver runs on the
desktop engine worker, not inside Trakt or a separate HTTP service. Account sync starts only after sign-in.
The Home screen requests its shelves when the catalog is enabled.

## Optional account sync

Build with the public `KADR_TRAKT_CLIENT_ID` for your [Trakt application](https://developer.trakt.tv/docs/create-an-app).
Kadr opens the system browser and uses [Authorization Code with PKCE](https://developer.trakt.tv/docs/pkce).
Each sign-in has its own verifier and state. Only the access and refresh tokens
are kept in Secret Service on Linux or Keychain on macOS, scoped to the Kadr
profile. An unavailable or locked vault can prevent sign-in.

* **Development** — register `http://127.0.0.1:47831/trakt/callback` exactly.
  Kadr listens on loopback only during sign-in, for at most ten minutes.
* **Production** — host [trakt-callback.html](trakt-callback.html) as a static
  page on an HTTPS domain you control. Disable query logging and analytics.
  Set `KADR_TRAKT_REDIRECT_URI` at build time to its exact registered URL,
  without query parameters or a fragment. After approval, copy the full URL
  from the browser and choose **Paste link** in Kadr. Kadr reads the clipboard
  only on this explicit action. Do not share the link.

Open Settings → Catalog → Trakt, enable the online catalog, select **Connect account**
and choose **Sign in and merge** or **Import only**. Approve access in the browser. The first option uploads confirmed
local plays, measured resume positions and watchlist entries. Simply opening a
file does not count as a play. Import only leaves old local plays off the server.
Choose **Send plays to Trakt** later to queue the remaining local plays for
the current account with their original dates. This action is available when
there are plays that have neither synced nor been queued. Kadr recovers old
movie and episode completions from a known Trakt ID and a completion flag or
at least 80% measured by Kadr or mpv. It skips unlinked files and VLC launches.

Home loads **Recommended for you** independently of the history import.
Home shows up to four rows by default. Filter by movie or show, or choose
**See all** to open the full cached selection.
Local watched marks hide titles from the selection even before upload.
Kadr caches the two lists per account and keeps the previous results during
temporary outages.

Settings lets you control history, playback progress, live scrobbling,
watchlist, ratings and recommendations separately for this desktop profile.
Disabling a category suspends its queued writes and remote imports. Re-enabling
it requests a fresh snapshot. With live scrobbling off, progress sync still uses
Trakt's pause endpoint, and history sync submits completed plays with their dates.
Disable both history and progress to keep all playback activity local.

Right-click a started title, including the Continue Watching banner, and choose
**Drop title** to remove it from the home shelf. **Undo** restores the title.
Kadr keeps your local position and watch history. For a connected account,
history sync updates Trakt’s dropped shows, and progress sync removes a dropped
movie’s paused playback entry. Starting the title again restores it.

History shows individual plays in pages of 100. Deleting one entry removes
only that play, using its history ID. Removing the watched mark on a detail page
or card asks for confirmation before removing every play of the selected targets.

Disconnect keeps the current history and progress available offline. Signing
in with a different Trakt UUID switches history, progress, watchlist, queue and
cached recommendations. Local favorites and downloaded files stay in the profile.

The [Trakt API](https://trakt.docs.apiary.io/reference/sync) is checked at sign-in,
startup, manually and every five minutes. Activity timestamps select changed
collections. Newer playback measurements win. A remote percentage is converted
to seconds using the supplied episode or movie runtime. A title without a valid
runtime cannot supply a reliable resume position. Pending manual changes take
precedence over incoming snapshots. Undoing a watched mark removes all plays
of that movie or episode. Clearing playback data in Settings is a local operation.

Kadr and external mpv use measured progress. VLC has no reliable position here.
A stop at 80% or later is provisionally watched. Trakt's response determines the
final action. Older offline completions are uploaded with their original time.
Unavailable personalized shelves are omitted. Account limits can delay writes
and the server may restrict individual features. See
[Trakt account limits](https://forums.trakt.tv/t/updating-trakt-limits-for-2026/101592).
Choose **Rate** on a movie or show to set a score from 1 to 10 or remove
your score. Kadr stores personal scores locally. While connected, it queues
changes and imports Trakt ratings for the active account. **Sign in and merge**
also queues existing local ratings. Pending edits take priority during import.

A recommendation’s context menu offers **Not interested**. Kadr hides the
title immediately for this account and queues the dismissal for Trakt.
The bookmark on a title controls the watchlist. Use **More actions** to add
the title to your local library independently.

## Metadata

Release candidates embed the public application Client ID from
`KADR_TRAKT_CLIENT_ID` at build time. For a local build, pass the same variable to
Cargo. The app sends this ID as `trakt-api-key` only to `https://api.trakt.tv`,
without OAuth for public metadata. The ID stays out of URLs, diagnostics and the user profile. The
catalog switch in «Каталог и источники» controls access. A build without an
ID still supports manual playback, the local library and Popcorn lookup
for stored cards with IMDb IDs when the catalog and BitTorrent are enabled.
[Release and local build setup](distribution.md#trakt-в-релизных-и-локальных-сборках).

Search and browse include movies and TV shows, not general video uploads.
Home keeps trending movies and shows below Continue watching, Next episodes
and personal recommendations. Each empty shelf is omitted. Movie and show catalogs
request paginated trending or popular feeds, with `genres` and `years`
applied by Trakt. The fixed ranking endpoints do not document title, release
date or rating sort direction; kadr does not approximate those by sorting
loaded cards. Genre options come from `/genres/{movies|shows}`. Pagination
uses the provider's headers when available, not the number of visible cards.
Metadata retains the original title when Trakt provides it.
Posters and wide artwork come from approved Trakt image hosts without API
headers. Kadr stores catalog metadata and accepted raster image bytes in
`app-cache` under the platform cache root (`~/.cache/kadr/app-cache` by default on
Linux). Previously downloaded artwork is moved into the new directory on
upgrade. Home shelves, catalog pages, genres, search results and details can be
shown from disk while their requests run in the background. A failed refresh
leaves the cached results visible. The torrent payload cache has its own directory
and quota.
Cast and related titles come from the public people and related endpoints.
They load in the background after opening a title and use a daily disk cache.
Detail ratings are labelled by service. IMDb, Trakt and Rotten Tomatoes appear
in the main row. Other available ratings are in **More**. A cancellable, optional
`/{movies|shows}/{id}/ratings?extended=all` request to Trakt supplies external
scores (including IMDb and TMDB) when available with the embedded Client ID.
Missing data or a failure of this optional request does not replace the Trakt
score or fail the details. Each score keeps its source's scale. Details load
numbered episodes for shows, including specials
when the provider supplies season zero. Partial season data is not passed off
as a complete episode list.

New provider IDs use `trakt:movie:<id>` and `trakt:show:<id>`. Archive and
TVmaze are no longer contacted for search, details, posters or file discovery.
Existing local snapshots, progress and linked sources are retained; do not
match old and new records by similar titles. An explicitly reopened saved
HTTP source can still contact its original host.

```rust,ignore
use kadr_catalog::{CancellationToken, Client, Options};
let client = Client::with_settings(Options::default(), None, Some(public_client_id))?;
let cancel = CancellationToken::new();
let shelves = client.browse(&cancel).await?;
let cards = client.search("Sherlock", &cancel).await?;
if let Some(card) = cards.first() {
    let media = client.details(&card.id, &cancel).await?;
}
```

Trakt receives explicit search terms or selected title IDs plus normal connection
metadata. Requests use fixed HTTPS origins, bounded JSON bodies and timeouts.
Cancellation drops in-flight metadata work; rate limits and auth failures are
reported rather than silently retried. Descriptions are bounded text, not HTML.

«Каталог и источники» credits Trakt: “kadr uses Trakt but is not endorsed or certified by
Trakt.” Review the [API use policy](https://developer.trakt.tv/docs/api-use-policy),
[Production access requirements](https://developer.trakt.tv/docs/create-an-app),
and [image cache requirements](https://developer.trakt.tv/docs/images) before
distribution. Success with a development ID does not imply Production approval.
Metadata and imagery do not confer playback or distribution rights.

## Validation

```sh
cargo test --locked -p kadr-catalog
```

The ordinary tests use fixtures and localhost HTTP, not a personal token.
For the opt-in live test, export the public application ID as `KADR_TRAKT_CLIENT_ID`:

```sh
cargo test --locked -p kadr-catalog live_catalog -- --ignored --nocapture
```

## Card-scoped source resolution

The desktop's Popcorn lookup uses the IMDb ID of the current film or series
and, for series, the selected season and episode. It requires the catalog
switch and BitTorrent consent. The manual source dialog also accepts an HTTP(S)
link, magnet or `.torrent` independently of a provider result.

The general engine resolver described below also supports explicit provider
configuration for engine clients. Its separate, off-by-default `auto_discover`
preference allows card-scoped lookup subject to global and provider permissions.
Lookup can return source offers without starting playback.

- `kadr-core::sources` validates locators and holds the query, normalized offer,
  match score and deterministic ranking. A known ID conflict is not resolved
  by a similar title. Torrent aliases use info hashes when known; HTTP uses
  normalized resource identity (the query remains significant). Aggregation
  preserves provider origins. Ranking never starts playback.
- `kadr-engine::resolver` runs enabled, compatible providers concurrently
  (up to four), with a deadline per provider. A timeout or login failure does
  not remove other providers' rows. Local providers project the selected or
  previously linked HTTP, magnet or `.torrent` input for this exact target.
  They never probe the network or open a file during discovery.
- The worker reuses fresh per-provider SQLite results; **Refresh** bypasses
  them. A force refresh or target change invalidates in-flight results before
  they can be written to the cache. [Storage](storage.md) describes limits.
- GPUI receives cumulative snapshots tagged with the target and cancellation
  stamp, plus stable, opaque selection handles. Re-ranking cannot silently
  redirect a click to a different release. On explicit selection the existing
  HTTP/torrent preparation and player session paths take over.
- **Watch** is an explicit request for playback. Without a prepared source, the
  desktop waits for the final snapshot of the film or selected episode. Auto
  selection considers exact matches, user preferences, known positive seeds
  for torrents, and verified Commons offers for HTTP. The worker rechecks the
  target, preferences and handle before preparation, then checks torrent file
  ambiguity before launch. Other results remain available for manual selection.

### Optional indexes: Popcorn and YTS

The general resolver's shared Popcorn/YTS opt-in is off by default. With the
catalog and BitTorrent enabled, a general movie lookup sends its IMDb ID to two
independent indexes. The desktop uses the Popcorn-only route for both movies
and episodes. Anime films and numbered
anime episodes follow the same movie/series division, not a third hostname.
No shelf crawl or lookup without an IMDb ID. Requests on card open or episode
selection require the separate automatic-search permission.

| Index | Mirrors, in order | Request |
|---|---|---|
| Popcorn | `fusme.link`, `jfper.link`, `uxert.link`, `yrkde.link` | `/movie/{imdb_id}/torrents` or `/show/{imdb_id}`, with `contentLocale=ru&locale=ru`. Match the selected season and episode in the latter response. |
| YTS (movies only) | `yts.lt`, `yts.gg` | `/api/v2/movie_details.json?imdb_id=…`. Only a matching movie record with a valid BTIH is usable. A YTS mirror may redirect once to the identical HTTPS path/query on `yts.pw`. No generic redirects. |

Each index tries its next mirror only for network errors, timeouts or HTTP
5xx, under one overall deadline. A valid empty list or 404, access denial,
rate limit, or invalid data do not trigger mirror hopping. Failure of one
index does not discard the other's rows. For a season pack a provider filename
must identify one video in the actual torrent before selection.
These third-party indexes have no availability or freshness guarantee; their
results are not necessarily from RuTracker. A valid response is not evidence of
distribution rights, working peers or independently verified seed counts.

Popcorn supplies magnet links; YTS supplies hashes, not trusted download URLs.
The client does not open the upstream topic or follow the `source` URL.
The app cache keeps normalized Popcorn release metadata per film or episode.
Cached releases contain the hash and approved public trackers.
Raw responses and upstream magnet URIs stay in memory. Opening the source picker
can display cached offers while Popcorn refreshes them. Automatic release
selection waits for current Popcorn results. Explicit refresh goes straight
to the provider. The desktop can also store a selected torrent and its exact file
for future playback. The torrent engine asks peers for metadata and validates it
on selection. A seasonal pack with ambiguous file matches opens the normal
file chooser. A metadata timeout and an API search failure have separate
statuses. The catalog proxy applies to the API request. BitTorrent uses its
own transport.

The explicit command-boundary acceptance uses an isolated *Big Buck Bunny*
card with the film's real IMDb ID, the public API and metadata-only peer
discovery. It does not start a player or request the film payload:

```sh
cargo test --locked -p kadr-catalog --test indexes_live -- --ignored --nocapture --test-threads=1
cargo test --locked -p kadr-engine tests::popcorn::live_engine_bbb_metadata_only -- --ignored --exact --nocapture --test-threads=1
```

The first command checks movie results from YTS and numbered live-action and
anime episodes from Popcorn without requesting peer metadata. The second also
checks the selected movie's torrent metadata.

### Optional Torznab

The [Torznab specification](https://torznab.github.io/spec-1.3-draft/torznab/Specification-v1.3.html)
defines `caps`, movie/TV/free-text queries and RSS enclosures; a semantic API
error can have HTTP status 200. Endpoint settings use an explicit API URL
and, if needed, a provider-specific `KADR_TORZNAB_…` environment variable
**name**. Set its value in the environment of the running desktop client.
Use HTTPS (loopback HTTP is also accepted). Engine clients supply indexers
through source preferences. There are no preconfigured endpoints or
mandatory companion services. The catalog and BitTorrent permissions must
both be enabled.

On a cache miss the adapter reads capabilities, then requests one bounded
page using supported search parameters. It rejects DTDs, oversized responses
and cross-origin enclosures. Discovery does not download metainfo. Selecting
an enclosure authorizes a same-origin fetch. When multiple configured API
instances share an origin Kadr sends an instance's key only to its own API
path; other download paths on that host must work anonymously. The engine
validates metainfo and checks the advertised hash, if supplied, before offering
video files. The cache contains sanitized descriptors, not the key or metainfo
bytes. If only a magnet is available, only its hash identity is retained.
Private releases may therefore need a same-origin `.torrent` enclosure.
An enclosure is not a durable library link: after restart, select it again
unless you saved a permanent copy.

### Built-in open films: Wikimedia Commons

This is a file provider, not an alternative Trakt catalog or a demo list of
video URLs. **Find sources** on a supported movie resolves its reviewed Commons
file through the public [MediaWiki Action API](https://www.mediawiki.org/wiki/API:Main_page).
Kadr queries current `videoinfo` metadata, including rights and progressive
renditions. If the work, file identity, rights, or playable rendition no
longer qualifies, it does not offer an old hardcoded download. No API key,
account, tracker, BitTorrent, or companion server is required. Unknown
titles, episodes, and catalog grids do not trigger Commons requests.

| Movie | Reviewed file and rights (unchanged complete film, credits retained) |
| --- | --- |
| *Big Buck Bunny* (2008), `tt1254207` | [Big Buck Bunny 4K.webm](https://commons.wikimedia.org/wiki/File:Big_Buck_Bunny_4K.webm), Blender Foundation, [CC BY 3.0](https://creativecommons.org/licenses/by/3.0/); see the [project's attribution instructions](https://peach.blender.org/about/). |
| *Elephants Dream* (2006), `tt0807840` | [Elephants Dream.ogv](https://commons.wikimedia.org/wiki/File:Elephants_Dream.ogv), Blender Foundation / Netherlands Media Art Institute, [CC BY-SA 2.5](https://creativecommons.org/licenses/by-sa/2.5/) for this Commons file. |

The result row includes the applicable credit, file page, and license link;
no film bytes ship with Kadr. [Commons reuse guidance](https://commons.wikimedia.org/wiki/Commons:Reusing_content_outside_Wikimedia)
allows linking/downloading subject to file-specific rights. Do not infer
permission from a Wikimedia domain, filename, or search hit alone. Kadr follows
[API etiquette](https://www.mediawiki.org/wiki/API:Etiquette): identifying
User-Agent, bounded read-only request, cache and no bulk downloads or automatic
rate-limit retries. The public service has no availability guarantee. The
catalog permission and the independent Commons toggle control discovery;
playback is a separate user action. The toggle is on for fresh installations
and off when upgrading an existing database; upgrading does not opt a user
into a new network service.

### Adding a built-in provider

1. Document the data source, rights, supported movie/episode identities and
   credential boundary. For works requiring credit, populate `MediaSource.license`
   with the attribution and license evidence presented to the user.
2. Implement the provider's protocol separately from playback. Map bounded,
   validated results to `MediaSource`; use an existing `Locator` kind. No
   player calls, torrent sessions, catalog-wide polling, or dynamic plugins.
3. Implement `SourceProvider` in `kadr-engine`: stable instance ID, display
   name, `supports`, offline `validate` and `accepts`, per-provider timeout,
   cancellable `search`. `accepts` reauthorizes both network and cached
   locators; do not grant permission to a local path from a network result.
4. Register it in `Worker::registry` behind explicit network/settings gates.
   The generic `SourceResolver` does not change. Only introduce a different
   playback handoff if none of the existing locator kinds has the right
   semantics.
5. Test valid/empty/error/cancelled replies, exact media scope, reauthorization
   and cache behavior using fixtures. Keep any live acceptance test opt-in.

### Other video APIs considered (not contacted)

| Documented API | Catalog and rights | Desktop suitability and limits |
| --- | --- | --- |
| [Internet Archive Search](https://archive.org/help/aboutsearch.htm) and [Metadata](https://archive.org/developers/md-read.html) | Feature films and archival video; no reliable Trakt episode mapping. [Rights vary by item](https://help.archive.org/help/movies-and-videos-a-basic-guide/); an uploader's label alone is insufficient. | Public reads need no key or backend. Established APIs, no availability guarantee; identify the client and respect [bot limits](https://archive.org/developers/bots.html) and 429. |
| [Library of Congress JSON API](https://www.loc.gov/apis/json-and-yaml/) | Historical film and newsreels, not a modern TV catalog. Check [rights and restrictions](https://loc.gov/legal/understanding-copyright) on individual resources. | Public, documented, no key. A desktop adapter could follow item resources; throttle, handle rate limiting and availability of the digitized file. |

These catalogs are technically accessible without a server, but neither the
metadata license nor a title match proves the right to distribute a particular
video. They are not implicit fallbacks. Trakt remains the metadata catalog.

## RuTracker release discovery

RuTracker is a separate source provider, not a metadata catalog or a rights
authority. When the catalog, BitTorrent and RuTracker are enabled, explicitly
opening a movie card can send its title to `rutracker.org` before **Find sources**.
Shelves and series cards do not trigger this lookup. Other providers are not
contacted by this prefetch; result metadata is parsed on the device.
No periodic indexing or requests go through a kadr server. If the initial
search does not confirm the target, the adapter can try alternative titles
already on the card and additional result pages (at most four distinct titles,
two pages per title and six search requests overall per search pass).
It does not open each topic to check it. **Sources** separates plausible
manual choices (for example, a matching name without a confirmed production
year) from suitable sources. A possible match is never an automatic **Watch**
recommendation, regardless of its seeds. Known conflicting movie years or
episode scopes are excluded. A season pack still requires checking the video file.

An explicit zero from the tracker can be cached. Topics that were found but
all filtered are reported separately and do not create a negative cache entry.
An unreadable page or login prompt is not treated as a successful empty search.
Quality, size and seeds reflect available source
data, not independent verification. Use only content you have rights to.

The card prefetch reads at most three topic pages, prioritizing confirmed matches
and then seed counts, with a shared time limit. Only the original post's torrent
attachment can supply a magnet. The URI is kept in memory, not in SQLite, UI
events or logs. Watch/Sources can join pending work instead of searching again.
The speculative job cannot access the credential vault, prompt for login, download
metainfo or contact peers. Leaving the card cancels it. After explicit selection,
kadr uses the prefetched URI, or checks the selected topic if needed. A readable
topic with no magnet can fall back to an authenticated `.torrent` download.
Forbidden/unreadable pages are not evidence of a missing magnet. An actual login
requirement can prompt on explicit search or selection.
Login goes only to RuTracker, not to Trakt or any kadr service.
Passwords are stored in the system vault, not in SQLite.
The login session and authenticated metainfo are in memory; reopening an entry
resolves the topic again and verifies its info hash before reusing the saved
file selection. The app does not attempt to bypass CAPTCHA.

To probe the public search page without credentials, use
`cargo test --locked -p kadr-catalog --test rutracker_live anonymous_search -- --ignored --nocapture`.
This reports whether the tracker returned offers for *Big Buck Bunny* or a
login prompt; the latter does not verify authenticated search or playback.
To check an explicitly chosen topic separately, set `KADR_RUTRACKER_TEST_TOPIC`
to its numeric ID and run `cargo test --locked -p kadr-catalog --test rutracker_live topic_attachment_status -- --ignored --nocapture`.
This probe reports whether the topic was accessible; it does not print the URI,
download a torrent or start a peer session.

### Catalog proxy

The optional **Network → Proxy** setting covers HTTP(S) requests to RuTracker
(search, sign-in, magnet lookup and `.torrent` download), Wikimedia Commons metadata, Popcorn API, Torznab APIs, Trakt and allowed
poster hosts. Enter an `http://`, `https://`, `socks5://` (local DNS) or
`socks5h://` (proxy DNS) endpoint without credentials. Saving applies it to
new operations and discards the previous RuTracker session. A configured
proxy never falls back to a direct request; TLS verification and destination
restrictions still apply. Use a proxy you trust. An empty field restores the
default transports. BitTorrent, manual HTTP(S) media, loopback playback and
external players do not use this setting.
