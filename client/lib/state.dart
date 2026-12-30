import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:path_provider/path_provider.dart';

import 'src/rust/api/app.dart' as core;
import 'src/rust/api/app.dart';

class Album {
  Album(this.key, this.songs);
  final String key;
  final List<SongView> songs;
  SongView get first => songs.first;
  String get title => first.album;
  String get artist => first.albumArtist;
  SongView get cover => songs.firstWhere((s) => s.art.isNotEmpty, orElse: () => first);
  int get added => songs.fold(0, (m, s) => s.added > m ? s.added : m);
  int get year => songs.fold(0, (m, s) => s.year > m ? s.year : m);
}

class Artist {
  Artist(this.key, this.name, this.albums, this.picture);
  final String key;
  final String name;
  final List<Album> albums;
  final Picture? picture;
}

extension SongPicture on SongView {
  Picture? get picture => art.isEmpty ? null : Picture(server: this.servers.first, art: art);
}

/// What the interface shows. The core owns the data, and this class mirrors it.
class Store extends ChangeNotifier {
  List<ServerView> servers = [];
  List<SongView> songs = [];
  List<Album> albums = [];
  List<Artist> artists = [];
  List<PlaylistInfo> playlists = [];
  List<DeviceView> devices = [];
  Map<String, int> liked = {};
  Set<String> downloading = {};
  Map<String, SongView> byKey = {};
  Map<String, Album> albumByKey = {};

  // Filters for the whole combined library.
  Set<String> onServers = {};
  bool losslessOnly = false;
  bool downloadedOnly = false;
  bool audiobooks = false;

  final player = ValueNotifier<PlayerView?>(null);

  /// When [player] last arrived, for showing a smooth position between updates.
  final playerAge = Stopwatch()..start();
  final queue = ValueNotifier<List<QueueItem>>([]);
  int _queueRev = -1;
  int _load = 0;

  Future<void> open() async {
    final dir = Platform.environment['SONORA_DATA'] ?? '${(await getApplicationSupportDirectory()).path}/sonora';
    await Directory(dir).create(recursive: true);
    await core.openApp(
      dir: dir,
      deviceName: Platform.isAndroid ? 'Phone' : Platform.localHostname,
      deviceKind: Platform.isAndroid ? 'phone' : 'desktop',
    );
    core.events().listen((e) {
      switch (e) {
        case AppEvent.library_ || AppEvent.downloads:
          reload();
        case AppEvent.userData:
          _reloadUserData();
        case AppEvent.servers:
          servers = core.servers();
          notifyListeners();
        case AppEvent.devices:
          devices = core.devices();
          notifyListeners();
      }
    });
    core.playerStates().listen((p) async {
      playerAge.reset();
      final rev = p.queueRev.toInt();
      player.value = p;
      if (rev != _queueRev) {
        _queueRev = rev;
        queue.value = await core.queue();
      }
    });
    servers = core.servers();
    await reload();
  }

  LibraryFilter filter({String text = ''}) => LibraryFilter(
    text: text,
    servers: onServers.toList(),
    losslessOnly: losslessOnly,
    downloadedOnly: downloadedOnly,
    audiobooks: audiobooks,
  );

  bool get filtered => onServers.isNotEmpty || losslessOnly || downloadedOnly;

  void setFilter(VoidCallback change) {
    change();
    reload();
  }

  Future<void> reload() async {
    final load = ++_load;
    onServers.removeWhere((id) => !servers.any((s) => s.id == id));
    final list = await core.songs(filter: filter());
    // Rows from a playlist or the queue may be hidden by the filter, so keep every song by key.
    final all = !filtered && !audiobooks ? list : await core.songs(filter: _everything(false));
    final books = await core.songs(filter: _everything(true));
    final pictures = await core.artistPictures();
    if (load != _load) return; // a newer reload is running
    songs = list;
    byKey = {for (final s in all.followedBy(books)) s.key: s};
    downloading = core.downloading().toSet();
    final groups = <String, List<SongView>>{};
    for (final s in songs) {
      (groups[s.albumKey] ??= []).add(s);
    }
    int order(SongView a, SongView b) {
      final d = (a.discNo < 1 ? 1 : a.discNo).compareTo(b.discNo < 1 ? 1 : b.discNo);
      return d != 0 ? d : a.trackNo.compareTo(b.trackNo);
    }

    albums = [for (final g in groups.entries) Album(g.key, g.value..sort(order))];
    albums.sort((a, b) => a.title.toLowerCase().compareTo(b.title.toLowerCase()));
    albumByKey = {for (final a in albums) a.key: a};
    final byArtist = <String, List<Album>>{};
    for (final a in albums) {
      (byArtist[a.first.artistKey] ??= []).add(a);
    }
    artists = [for (final g in byArtist.entries) Artist(g.key, g.value.first.artist, g.value..sort((a, b) => b.year.compareTo(a.year)), pictures[g.key])];
    artists.sort((a, b) => a.name.toLowerCase().compareTo(b.name.toLowerCase()));
    await _reloadUserData();
  }

  LibraryFilter _everything(bool books) =>
      LibraryFilter(text: '', servers: const [], losslessOnly: false, downloadedOnly: false, audiobooks: books);

  Future<void> _reloadUserData() async {
    playlists = await core.playlists();
    liked = {for (final e in (await core.liked()).entries) e.key: e.value.toInt()};
    notifyListeners();
  }

  List<SongView> get likedSongs {
    final keys = liked.keys.where(byKey.containsKey).toList()..sort((a, b) => liked[b]!.compareTo(liked[a]!));
    return [for (final k in keys) byKey[k]!];
  }

  String serverName(String id) => servers.where((s) => s.id == id).firstOrNull?.name ?? '';

  /// Name of the album or playlist that plays, for the top of the player.
  String playingFrom = '';

  void playSongs(List<SongView> list, {int index = 0, bool shuffle = false, String from = ''}) {
    if (list.isEmpty) return;
    playingFrom = from;
    if (shuffle) core.setShuffle(on_: true);
    core.play(keys: [for (final s in list) s.key], index: shuffle ? DateTime.now().microsecond % list.length : index);
  }

  Future<void> toggleLike(SongView s) async {
    final on = !liked.containsKey(s.key);
    final before = Map.of(liked);
    on ? liked[s.key] = DateTime.now().millisecondsSinceEpoch : liked.remove(s.key);
    notifyListeners(); // show it at once, and undo it if the server refuses
    try {
      await core.setLiked(key: s.key, on_: on);
    } catch (_) {
      liked = before;
      notifyListeners();
      rethrow;
    }
  }

  /// Position now, between two updates from the player.
  int positionNow() {
    final p = player.value;
    if (p == null) return 0;
    final ahead = p.playing && !p.loading ? playerAge.elapsedMilliseconds.clamp(0, 1000) : 0;
    return (p.positionMs + ahead).clamp(0, p.durationMs);
  }
}

final store = Store();
