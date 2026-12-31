CREATE TABLE IF NOT EXISTS settings(k TEXT PRIMARY KEY, v TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS users(
  id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE COLLATE NOCASE, pass TEXT NOT NULL,
  admin INTEGER NOT NULL DEFAULT 0, all_libraries INTEGER NOT NULL DEFAULT 1,
  epoch INTEGER NOT NULL DEFAULT 1, created INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS sessions(
  token_hash TEXT PRIMARY KEY, user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  device TEXT NOT NULL, created INTEGER NOT NULL, seen INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS libraries(
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, path TEXT NOT NULL UNIQUE, kind TEXT NOT NULL DEFAULT 'music');
CREATE TABLE IF NOT EXISTS library_access(
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  library_id INTEGER NOT NULL REFERENCES libraries(id) ON DELETE CASCADE, PRIMARY KEY(user_id, library_id));
CREATE TABLE IF NOT EXISTS tracks(
  id TEXT PRIMARY KEY, library_id INTEGER NOT NULL REFERENCES libraries(id) ON DELETE CASCADE,
  relpath TEXT NOT NULL, size INTEGER NOT NULL, mtime INTEGER NOT NULL,
  title TEXT NOT NULL, artist TEXT NOT NULL, album TEXT NOT NULL, album_artist TEXT NOT NULL,
  track_no INTEGER NOT NULL, disc_no INTEGER NOT NULL, year INTEGER NOT NULL, genre TEXT NOT NULL,
  duration_ms INTEGER NOT NULL, codec TEXT NOT NULL, sample_rate INTEGER NOT NULL, bit_depth INTEGER NOT NULL,
  channels INTEGER NOT NULL, bitrate INTEGER NOT NULL, lossless INTEGER NOT NULL,
  gain REAL, album_gain REAL, peak REAL, chapters TEXT NOT NULL DEFAULT '[]', art TEXT NOT NULL,
  added INTEGER NOT NULL, missing INTEGER NOT NULL DEFAULT 0, rev INTEGER NOT NULL,
  UNIQUE(library_id, relpath));
CREATE INDEX IF NOT EXISTS tracks_rev ON tracks(rev);
CREATE INDEX IF NOT EXISTS tracks_moved ON tracks(library_id, size, mtime) WHERE missing=1;
CREATE INDEX IF NOT EXISTS tracks_artist ON tracks(album_artist);
-- From versions up to 0.1.0.
DROP TABLE IF EXISTS waveforms;
CREATE TABLE IF NOT EXISTS waves(
  track_id TEXT PRIMARY KEY REFERENCES tracks(id) ON DELETE CASCADE, mtime INTEGER NOT NULL, wave BLOB NOT NULL);
-- Hotcues that DJ programs wrote into the files. A song without a row has not been read yet.
CREATE TABLE IF NOT EXISTS cues(
  track_id TEXT PRIMARY KEY REFERENCES tracks(id) ON DELETE CASCADE, sets TEXT NOT NULL);
-- Libraries of DJ programs on the server's computer, and the hotcues in them.
CREATE TABLE IF NOT EXISTS collections(
  id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, program TEXT NOT NULL DEFAULT '',
  size INTEGER NOT NULL DEFAULT -1, mtime INTEGER NOT NULL DEFAULT -1, songs INTEGER NOT NULL DEFAULT 0,
  matched INTEGER NOT NULL DEFAULT 0, error TEXT NOT NULL DEFAULT '', at INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS collection_cues(
  track_id TEXT NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
  collection_id INTEGER NOT NULL REFERENCES collections(id) ON DELETE CASCADE,
  cues TEXT NOT NULL, PRIMARY KEY(track_id, collection_id)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS collection_cues_from ON collection_cues(collection_id);
CREATE TABLE IF NOT EXISTS likes(
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  track_id TEXT NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
  at INTEGER NOT NULL, PRIMARY KEY(user_id, track_id));
CREATE TABLE IF NOT EXISTS playlists(
  id TEXT PRIMARY KEY, user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  name TEXT NOT NULL, public INTEGER NOT NULL DEFAULT 0, updated INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS playlist_items(
  playlist_id TEXT NOT NULL REFERENCES playlists(id) ON DELETE CASCADE, pos INTEGER NOT NULL,
  track_id TEXT NOT NULL REFERENCES tracks(id) ON DELETE CASCADE, PRIMARY KEY(playlist_id, pos));
-- Songs in a playlist that only other servers have. Apps find them by this key.
CREATE TABLE IF NOT EXISTS playlist_elsewhere(
  playlist_id TEXT NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
  pos INTEGER NOT NULL,
  key TEXT NOT NULL,
  PRIMARY KEY(playlist_id,pos)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS plays(
  id TEXT NOT NULL, user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  track_id TEXT NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
  at INTEGER NOT NULL, ms INTEGER NOT NULL, device TEXT NOT NULL, PRIMARY KEY(user_id, id));
CREATE INDEX IF NOT EXISTS plays_user ON plays(user_id, at);
CREATE TABLE IF NOT EXISTS progress(
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  track_id TEXT NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
  position_ms INTEGER NOT NULL, at INTEGER NOT NULL, PRIMARY KEY(user_id, track_id));
-- What music databases on the internet know. An empty mbid means nothing was found.
CREATE TABLE IF NOT EXISTS lookups(
  kind TEXT NOT NULL, artist TEXT NOT NULL, album TEXT NOT NULL, mbid TEXT NOT NULL, artist_mbid TEXT NOT NULL,
  art TEXT NOT NULL, year INTEGER NOT NULL, genre TEXT NOT NULL, at INTEGER NOT NULL, PRIMARY KEY(kind, artist, album));
CREATE TABLE IF NOT EXISTS lyrics(
  track_id TEXT PRIMARY KEY REFERENCES tracks(id) ON DELETE CASCADE,
  mtime INTEGER NOT NULL, text TEXT NOT NULL, at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS podcasts(
  id TEXT PRIMARY KEY, url TEXT NOT NULL UNIQUE, title TEXT NOT NULL, author TEXT NOT NULL, description TEXT NOT NULL,
  link TEXT NOT NULL, image TEXT NOT NULL, art TEXT NOT NULL, categories TEXT NOT NULL, explicit INTEGER NOT NULL,
  etag TEXT NOT NULL DEFAULT '', modified TEXT NOT NULL DEFAULT '', checked INTEGER NOT NULL DEFAULT 0,
  error TEXT NOT NULL DEFAULT '', rev INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS episodes(
  id TEXT PRIMARY KEY, podcast_id TEXT NOT NULL REFERENCES podcasts(id) ON DELETE CASCADE,
  title TEXT NOT NULL, description TEXT NOT NULL, published INTEGER NOT NULL, duration_ms INTEGER NOT NULL,
  url TEXT NOT NULL, ext TEXT NOT NULL, season INTEGER NOT NULL, number INTEGER NOT NULL, kind TEXT NOT NULL,
  explicit INTEGER NOT NULL, gone INTEGER NOT NULL DEFAULT 0,
  size INTEGER NOT NULL DEFAULT 0, used INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS episodes_podcast ON episodes(podcast_id, published);
CREATE TABLE IF NOT EXISTS podcast_users(
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  podcast_id TEXT NOT NULL REFERENCES podcasts(id) ON DELETE CASCADE,
  followed INTEGER NOT NULL DEFAULT 0, opened INTEGER NOT NULL, PRIMARY KEY(user_id, podcast_id));
CREATE TABLE IF NOT EXISTS episode_likes(
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
  at INTEGER NOT NULL, PRIMARY KEY(user_id, episode_id));
CREATE TABLE IF NOT EXISTS episode_progress(
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
  position_ms INTEGER NOT NULL, at INTEGER NOT NULL, played INTEGER NOT NULL, PRIMARY KEY(user_id, episode_id));
CREATE TABLE IF NOT EXISTS episode_plays(
  id TEXT NOT NULL, user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
  at INTEGER NOT NULL, ms INTEGER NOT NULL, device TEXT NOT NULL, PRIMARY KEY(user_id, id));

-- What each app needs to find and enter this server from elsewhere.
CREATE TABLE IF NOT EXISTS doors(
  token_hash TEXT PRIMARY KEY REFERENCES sessions(token_hash) ON DELETE CASCADE,
  door TEXT NOT NULL
) WITHOUT ROWID;

-- One code per user, for when no signed-in device is near.
CREATE TABLE IF NOT EXISTS recovery(
  user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
  code_hash TEXT NOT NULL,
  door TEXT NOT NULL,
  made INTEGER NOT NULL,
  -- The device that made it. When that one is signed out, the code ends too.
  maker TEXT NOT NULL
);
CREATE TRIGGER IF NOT EXISTS recovery_ends AFTER DELETE ON sessions BEGIN
  DELETE FROM recovery WHERE maker=OLD.token_hash;
END;
