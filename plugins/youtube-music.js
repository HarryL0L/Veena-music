// YouTube Music search brick.
//
// Finds songs, albums and playlists through YouTube Music's web API and
// labels them with the `youtube` kind. Playing them needs an audio-link
// brick for `youtube`, such as youtube-audio.js.

export const meta = {
  id: "youtube-music",
  name: "YouTube Music",
  version: "0.4.1",
  api: 1,
  kinds: ["youtube"],
  domains: ["youtube.com"],
  // Listed before other search results.
  priority: 5,
};

const BASE = veena.config.baseUrl ?? "https://music.youtube.com";
/** Used only if the current version can't be read from the site. */
const FALLBACK_CLIENT_VERSION = "1.20251110.01.00";
/** Search filter: songs only. */
const SONGS_FILTER = "EgWKAQIIAWoKEAkQBRAKEAMQBA%3D%3D";
/** Search filters: artists only, albums only. */
const ARTISTS_FILTER = "EgWKAQIgAWoKEAMQBBAJEAoQBQ%3D%3D";
const ALBUMS_FILTER = "EgWKAQIYAWoMEA4QChADEAQQCRAF";
const SESSION_CACHE_SECONDS = 6 * 3600;

export async function search(query) {
  const terms = query.trim();
  if (!terms) return [];
  const filter = veena.config.searchParams ?? SONGS_FILTER;
  let tracks = await searchWith(terms, filter);
  // In some regions the songs-only filter finds nothing; search everything.
  if (tracks.length === 0 && filter) {
    veena.log("no songs found; searching without the songs filter");
    tracks = await searchWith(terms, undefined);
  }
  return tracks;
}

async function searchWith(terms, params) {
  const data = await api("search", { query: terms, ...(params ? { params } : {}) });
  const tracks = collectTracks(data);
  if (tracks.length === 0) {
    if (!hasNoResultsMessage(data)) throw new Error(`could not read search results (${describe(data)})`);
    veena.log(`no results: ${messageText(data) ?? describe(data)}`);
  }
  return tracks;
}

/** What YouTube Music suggests while `query` is being typed, best first. */
export async function suggest(query) {
  const input = query?.trim();
  if (!input) return [];
  const data = await api("music/get_search_suggestions", { input });
  const found = [];
  walk(data, (node) => {
    const row = node.searchSuggestionRenderer ?? node.historySuggestionRenderer;
    if (!row) return;
    const text =
      row.navigationEndpoint?.searchEndpoint?.query ??
      row.suggestion?.runs?.map((r) => r.text).join("");
    if (text && !found.includes(text)) found.push(text);
  });
  return found.slice(0, 10);
}

/** An album (`MPREb_...`) or playlist (`PL...`, `OLAK5uy_...`, `VL...`). */
export async function playlist(id) {
  const browseId = /^(PL|OLAK|RD|LL)/.test(id) ? `VL${id}` : id;
  const data = await api("browse", { browseId });
  const tracks = collectTracks(data);
  if (tracks.length === 0) throw new Error(`could not read playlist ${id} (${describe(data)})`);
  return tracks;
}

/**
 * An artist's songs, most popular first: the artist's page, or all their
 * songs when the page links to the full list. Falls back to a song search
 * for the name, keeping only songs by them.
 */
export async function artist(name) {
  const wanted = name?.trim();
  if (!wanted) return [];
  const page = await findPage(wanted, ARTISTS_FILTER, "MUSIC_PAGE_TYPE_ARTIST", (title) => same(title, wanted));
  let tracks = [];
  let data;
  if (page) {
    data = await api("browse", { browseId: page });
    const all = songsListOf(data);
    if (all) {
      try {
        tracks = await playlist(all);
      } catch (e) {
        veena.log(`full song list unavailable: ${e}`);
      }
    }
    if (tracks.length === 0) tracks = collectTracks(data);
  }
  if (tracks.length === 0) {
    veena.log(`no songs on the artist page for ${wanted}; searching songs`);
    tracks = (await searchOrNothing(wanted)).filter((t) => splitArtists(t.artist).some((a) => same(a, wanted)));
  }
  // In some regions the page lists only videos; they play as songs too.
  if (tracks.length < 5 && data) {
    const seen = new Set(tracks.map((t) => t.id));
    for (const video of videosOf(data, wanted)) {
      if (!seen.has(video.id)) {
        seen.add(video.id);
        tracks.push(video);
      }
    }
  }
  return tracks;
}

/** A fallback search: a failure just means nothing more to show. */
async function searchOrNothing(terms) {
  try {
    return await search(terms);
  } catch (e) {
    veena.log(`fallback search failed: ${e}`);
    return [];
  }
}

/** The videos in an artist page's carousels. */
function videosOf(data, artistName) {
  const videos = [];
  walk(data, (node) => {
    const item = node.musicTwoRowItemRenderer;
    const videoId = item?.navigationEndpoint?.watchEndpoint?.videoId;
    if (!videoId) return;
    const title = item.title?.runs?.map((r) => r.text).join("");
    if (!title) return;
    const thumbnails = find(item.thumbnailRenderer, (n) => Array.isArray(n.thumbnails))?.thumbnails ?? [];
    videos.push({ id: videoId, title, artist: artistName, artwork: largeArtwork(thumbnails.at(-1)?.url, videoId) });
  });
  return videos;
}

/**
 * The songs of an album, in order. `artist` narrows the search when two
 * albums share a name. Album rows leave out the artist and cover, so those
 * come from the album itself.
 */
export async function album(title, artistName) {
  const wanted = title?.trim();
  if (!wanted) return [];
  const terms = artistName ? `${wanted} ${artistName}` : wanted;
  const page = await findPage(terms, ALBUMS_FILTER, "MUSIC_PAGE_TYPE_ALBUM", (t) => same(t, wanted));
  let tracks = [];
  if (page) {
    const data = await api("browse", { browseId: page });
    const cover = largeArtwork(
      find(headerOf(data), (n) => Array.isArray(n.thumbnails))?.thumbnails?.at(-1)?.url,
    );
    tracks = collectTracks(data).map((t) => ({
      ...t,
      artist: t.artist && !/^\d/.test(t.artist) ? t.artist : artistName ?? t.artist,
      album: t.album ?? wanted,
      artwork: cover ?? t.artwork,
    }));
  }
  if (tracks.length === 0) {
    veena.log(`no album page for ${wanted}; searching songs`);
    tracks = (await searchOrNothing(terms)).filter((t) => t.album && same(t.album, wanted));
  }
  return tracks;
}

/**
 * The browse id of the best artist or album result: the first whose name
 * matches, else the first. Tries the filtered search, then a plain one.
 */
async function findPage(terms, filter, pageType, matches) {
  for (const params of [filter, undefined]) {
    const data = await api("search", { query: terms, ...(params ? { params } : {}) });
    const pages = [];
    walk(data, (node) => {
      const row = node.musicResponsiveListItemRenderer ?? node.musicCardShelfRenderer;
      if (!row) return;
      const browse = find(row.navigationEndpoint ?? row.title, (n) => n.browseEndpoint)?.browseEndpoint;
      if (!browse || pageTypeOf(browse) !== pageType) return;
      const name =
        row.flexColumns?.[0]?.musicResponsiveListItemFlexColumnRenderer?.text?.runs?.map((r) => r.text).join("") ??
        row.title?.runs?.map((r) => r.text).join("");
      pages.push({ id: browse.browseId, name: name ?? "" });
    });
    const best = pages.find((p) => matches(p.name)) ?? (params ? pages[0] : undefined);
    if (best) return best.id;
  }
  return undefined;
}

/** The "See all" playlist of an artist page's songs shelf, if any. */
function songsListOf(data) {
  let id;
  walk(data, (node) => {
    const shelf = node.musicShelfRenderer;
    if (id || !shelf) return;
    const browse =
      shelf.bottomEndpoint?.browseEndpoint ??
      find(shelf.title, (n) => n.browseEndpoint)?.browseEndpoint;
    if (browse?.browseId?.startsWith("VL")) id = browse.browseId;
  });
  return id;
}

function headerOf(data) {
  return find(data, (n) => n.musicResponsiveHeaderRenderer || n.musicDetailHeaderRenderer || n.musicImmersiveHeaderRenderer);
}

function pageTypeOf(browse) {
  return browse.browseEndpointContextSupportedConfigs?.browseEndpointContextMusicConfig?.pageType;
}

/** Names compared loosely: case, accents and punctuation ignored. */
function same(a, b) {
  const plain = (s) => (s ?? "").normalize("NFKD").replace(/[\u0300-\u036f]/g, "").toLowerCase().replace(/[^\p{L}\p{N}]+/gu, "");
  return plain(a) !== "" && plain(a) === plain(b);
}

function splitArtists(artist) {
  return (artist ?? "").split(/,\s*|\s+&\s+/);
}

/**
 * Songs to play after `track`: YouTube Music's radio for it, the same list
 * its "Up next" shows. The app filters and orders them by the listener's
 * own taste.
 */
export async function related(track) {
  if (!track?.id) return [];
  const data = await api("next", {
    videoId: track.id,
    playlistId: `RDAMVM${track.id}`,
    isAudioOnly: true,
    params: "wAEB",
  });
  const tracks = [];
  const seen = new Set([track.id]);
  walk(data, (node) => {
    const row = node.playlistPanelVideoRenderer;
    if (!row) return;
    const song = parsePanelRow(row);
    if (song && !seen.has(song.id)) {
      seen.add(song.id);
      tracks.push(song);
    }
  });
  if (tracks.length === 0) veena.log(`no radio for ${track.id} (${describe(data)})`);
  return tracks;
}

/** A row of the "Up next" list: title, then "Artist • Album • Year". */
function parsePanelRow(row) {
  const videoId = row.videoId ?? row.navigationEndpoint?.watchEndpoint?.videoId;
  const title = row.title?.runs?.map((r) => r.text).join("");
  if (!videoId || !title) return null;
  const runs = row.longBylineText?.runs ?? row.shortBylineText?.runs ?? [];
  const artists = [];
  let album;
  for (const run of runs) {
    const text = run.text?.trim();
    if (!text || text === "•" || text === "&" || text === ",") continue;
    const page = run.navigationEndpoint?.browseEndpoint?.browseEndpointContextSupportedConfigs
      ?.browseEndpointContextMusicConfig?.pageType;
    if (page === "MUSIC_PAGE_TYPE_ALBUM") album = text;
    else if (page === "MUSIC_PAGE_TYPE_ARTIST" || page === "MUSIC_PAGE_TYPE_USER_CHANNEL") artists.push(text);
  }
  if (artists.length === 0 && runs[0]?.text) artists.push(runs[0].text.trim());
  const length = row.lengthText?.runs?.[0]?.text;
  const thumbnails = row.thumbnail?.thumbnails ?? [];
  return {
    id: videoId,
    title,
    artist: artists.join(", ") || undefined,
    album,
    durationMs: length && /^\d{1,2}(:\d{2}){1,2}$/.test(length) ? toSeconds(length) * 1000 : undefined,
    artwork: largeArtwork(thumbnails.at(-1)?.url, videoId),
  };
}

// ---------------------------------------------------------------- API

async function api(endpoint, body) {
  const session = await getSession();
  const res = await veena.http.fetch(`${BASE}/youtubei/v1/${endpoint}?prettyPrint=false`, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      Origin: "https://music.youtube.com",
      Referer: "https://music.youtube.com/",
      "X-Goog-Visitor-Id": session.visitorData ?? "",
      "X-YouTube-Client-Name": "67",
      "X-YouTube-Client-Version": session.clientVersion,
    },
    body: JSON.stringify({
      context: {
        client: {
          clientName: "WEB_REMIX",
          clientVersion: session.clientVersion,
          hl: veena.config.language ?? "en",
          gl: veena.config.region ?? "US",
          visitorData: session.visitorData,
        },
      },
      ...body,
    }),
  });
  if (!res.ok) throw new Error(`${endpoint} request failed with status ${res.status}`);
  return res.json();
}

/** Client version and visitor id, read from the site and cached. */
async function getSession() {
  const cached = veena.cache.get("session");
  if (cached) return JSON.parse(cached);

  let session = { clientVersion: veena.config.clientVersion ?? FALLBACK_CLIENT_VERSION };
  try {
    const res = await veena.http.fetch(`${BASE}/`, {
      // Skips the cookie consent page shown in some regions.
      headers: { Cookie: "SOCS=CAI", "Accept-Language": "en" },
    });
    const version = /"INNERTUBE_CLIENT_VERSION":"([^"]+)"/.exec(res.text);
    const visitor = /"VISITOR_DATA":"([^"]+)"/.exec(res.text);
    if (version && !veena.config.clientVersion) session.clientVersion = version[1];
    if (visitor) session.visitorData = visitor[1];
  } catch (e) {
    veena.log(`using fallback client version: ${e}`);
  }
  // Without a visitor id (offline, or an unexpected page), try again soon
  // rather than going on without one for hours.
  veena.cache.set("session", JSON.stringify(session), session.visitorData ? SESSION_CACHE_SECONDS : 60);
  return session;
}

// ---------------------------------------------------------------- Parsing
//
// Rather than following one exact path through the response, which changes
// often, find every song row anywhere in it.

function collectTracks(data) {
  const tracks = [];
  const seen = new Set();
  walk(data, (node) => {
    const row = node.musicResponsiveListItemRenderer;
    if (!row) return;
    const track = parseRow(row);
    if (track && !seen.has(track.id)) {
      seen.add(track.id);
      tracks.push(track);
    }
  });
  return tracks;
}

function parseRow(row) {
  const videoId =
    row.playlistItemData?.videoId ??
    find(row.overlay, (n) => n.watchEndpoint?.videoId)?.watchEndpoint.videoId ??
    find(row.flexColumns, (n) => n.watchEndpoint?.videoId)?.watchEndpoint.videoId;
  if (!videoId) return null;

  const columns = (row.flexColumns ?? []).map(
    (c) => c.musicResponsiveListItemFlexColumnRenderer?.text?.runs ?? [],
  );
  const title = columns[0]?.map((r) => r.text).join("") || null;
  if (!title) return null;

  const details = columns.slice(1).flat();
  // Podcast episodes appear when searching without the songs filter.
  const kind = details[0]?.text?.trim();
  if (kind === "Episode" || kind === "Podcast") return null;
  const fixed = (row.fixedColumns ?? []).flatMap(
    (c) => c.musicResponsiveListItemFixedColumnRenderer?.text?.runs ?? [],
  );
  const artists = [];
  let album;
  let duration;
  for (const run of [...details, ...fixed]) {
    const text = run.text?.trim();
    if (!text || text === "•" || text === "&" || text === ",") continue;
    const page = run.navigationEndpoint?.browseEndpoint?.browseEndpointContextSupportedConfigs
      ?.browseEndpointContextMusicConfig?.pageType;
    if (page === "MUSIC_PAGE_TYPE_ARTIST" || page === "MUSIC_PAGE_TYPE_USER_CHANNEL") artists.push(text);
    else if (page === "MUSIC_PAGE_TYPE_ALBUM") album = text;
    else if (/^\d{1,2}(:\d{2}){1,2}$/.test(text)) duration = text;
  }
  // Rows without links: the first plain detail is usually the artist.
  if (artists.length === 0) {
    const plain = details.map((r) => r.text?.trim()).find((t) => t && t !== "•" && !/^\d/.test(t) && t !== "Song");
    if (plain) artists.push(plain);
  }

  const thumbnails =
    find(row.thumbnail, (n) => Array.isArray(n.thumbnails))?.thumbnails ?? [];
  return {
    id: videoId,
    title,
    artist: artists.join(", ") || undefined,
    album,
    durationMs: duration ? toSeconds(duration) * 1000 : undefined,
    artwork: largeArtwork(thumbnails.at(-1)?.url, videoId),
  };
}

/**
 * The same picture at a size that looks sharp on a phone's full player.
 * Search gives small ones (about 120 px for song covers).
 */
function largeArtwork(url, videoId) {
  if (!url) return undefined;
  const size = veena.config.artworkSize ?? 800;
  // Google's image server takes the size in the address: `=w120-h120-...`.
  if (/googleusercontent\.com|ggpht\.com/.test(url)) {
    if (/=w\d+-h\d+/.test(url)) return url.replace(/=w\d+-h\d+/, `=w${size}-h${size}`);
    if (/=s\d+/.test(url)) return url.replace(/=s\d+/, `=s${size}`);
    return url;
  }
  // Video thumbnails: the 1280x720 version.
  if (/i\.ytimg\.com\/vi\//.test(url)) return `https://i.ytimg.com/vi/${videoId}/hq720.jpg`;
  return url;
}

/** The text of the first message YouTube shows instead of results. */
function messageText(data) {
  const message = find(data, (n) => n.messageRenderer)?.messageRenderer;
  const runs = find(message, (n) => Array.isArray(n.runs))?.runs;
  return runs?.map((r) => r.text).join("");
}

function hasNoResultsMessage(data) {
  return find(data, (n) => n.itemSectionRenderer || n.messageRenderer) !== undefined;
}

// ---------------------------------------------------------------- Helpers

/** Call `visit` on every object in a JSON tree. */
function walk(node, visit) {
  if (Array.isArray(node)) {
    for (const item of node) walk(item, visit);
  } else if (node && typeof node === "object") {
    visit(node);
    for (const key in node) walk(node[key], visit);
  }
}

/** First object in a JSON tree matching `test`. */
function find(node, test) {
  let found;
  walk(node, (n) => {
    if (found === undefined && test(n)) found = n;
  });
  return found;
}

function toSeconds(clock) {
  return clock.split(":").reduce((total, part) => total * 60 + Number(part), 0);
}

/** A short outline of a response, to help diagnose layout changes. */
function describe(data) {
  if (!data || typeof data !== "object") return String(data);
  const error = data.error?.message;
  if (error) return `error: ${error}`;
  return `keys: ${Object.keys(data).slice(0, 8).join(", ")}`;
}
