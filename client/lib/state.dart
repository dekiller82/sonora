import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:path_provider/path_provider.dart';

import 'layout.dart';
import 'media_session.dart' show setSpeakerLock;
import 'src/rust/api/app.dart' as core;
import 'src/rust/api/app.dart';
import 'src/rust/api/downloads.dart' as keep;
import 'src/rust/api/downloads.dart' show KeptPlaylist;
import 'src/rust/api/smart.dart' as rules;
import 'src/rust/api/smart.dart' show SmartPlaylistInfo;
import 'widgets/tempo.dart' show TempoFilter;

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
  /// Playlists that fill themselves.
  List<SmartPlaylistInfo> smart = [];

  /// What was in each of them when it was last opened.
  final smartSongs = <String, List<String>>{};
  List<MixView> mixes = [];
  DateTime _mixed = DateTime(0);
  String _reached = '';
  List<DeviceView> devices = [];
  List<SpeakerView> speakers = [];
  SpeakerView? get speaker => speakers.where((s) => s.active).firstOrNull;
  Map<String, int> liked = {};

  /// The person's other devices.
  List<DeviceView> get others => [for (final d in devices) if (!d.thisDevice) d];

  /// The device whose player is shown and controlled here, unless it is this one.
  DeviceView? get controlled => devices.where((d) => d.controlled).firstOrNull;

  /// Another device that plays while nothing plays here.
  DeviceView? get playingElsewhere => (player.value?.playing ?? false) || (player.value?.device ?? '').isNotEmpty ? null : others.where((d) => d.playing).firstOrNull;

  /// Where audiobook files stopped.
  Map<String, Progress> progress = {};
  Set<String> downloading = {};

  /// Downloads are left, and they wait for Wi-Fi.
  bool downloadsWait = false;

  /// Playlists that stay downloaded.
  List<KeptPlaylist> kept = [];

  /// Servers that let this person save songs as files.
  Set<String> savable = {};
  KeptPlaylist? keeps(String server, String id) => kept.where((k) => k.server == server && k.id == id).firstOrNull;
  Map<String, SongView> byKey = {};
  Map<String, Album> albumByKey = {};

  // Filters for the whole combined library.
  Set<String> onServers = {};
  bool losslessOnly = false;
  bool downloadedOnly = false;
  bool audiobooks = false;
  TempoFilter tempo = const TempoFilter();

  /// Some song has a BPM or key tag, so sorting and filtering by them makes sense.
  bool hasTempo = false;

  final player = ValueNotifier<PlayerView?>(null);

  /// When [player] last arrived, for showing a smooth position between updates.
  final playerAge = Stopwatch()..start();
  final queue = ValueNotifier<List<QueueItem>>([]);
  int _queueRev = -1;
  int _load = 0;

  Future<void> open() async {
    final dir = Platform.environment['SONORA_DATA'] ?? '${(await getApplicationSupportDirectory()).path}/sonora';
    await Directory(dir).create(recursive: true);
    await layout.open(dir);
    await core.openApp(
      dir: dir,
      deviceName: Platform.isAndroid ? await _phoneName() : Platform.localHostname,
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
        case AppEvent.sent:
          playingFrom = '';
          notifyListeners();
        case AppEvent.devices:
          devices = core.devices();
          speakers = core.speakers();
          setSpeakerLock(speaker != null);
          notifyListeners();
      }
    });
    core.playerStates().listen((p) async {
      playerAge.reset();
      final rev = p.queueRev.toInt();
      if (p.device != (player.value?.device ?? '')) playingFrom = '';
      player.value = p;
      if (rev != _queueRev) {
        _queueRev = rev;
        queue.value = await core.queue();
      }
    });
    servers = core.servers();
    await reload();
  }

  /// The name that Android shows for this phone, so that two phones can be told apart.
  static Future<String> _phoneName() async {
    try {
      final name = await const MethodChannel('sonora/network').invokeMethod<String>('deviceName');
      return name == null || name.trim().isEmpty ? 'Phone' : name.trim();
    } on Exception {
      return 'Phone';
    }
  }

  LibraryFilter filter({String text = ''}) => LibraryFilter(
    text: text,
    servers: onServers.toList(),
    losslessOnly: losslessOnly,
    downloadedOnly: downloadedOnly,
    audiobooks: audiobooks,
    unavailable: false,
    tempo: !_byTempo
        ? null
        : TempoRange(
            from: tempo.from <= TempoFilter.lowest ? null : tempo.from,
            to: tempo.to >= TempoFilter.highest ? null : tempo.to,
            halfDouble: tempo.halfDouble,
            noBpm: tempo.noBpm,
            keys: tempo.keys.toList(),
            nearKeys: tempo.nearKeys,
            noKey: tempo.noKey,
          ),
  );

  /// Audiobooks have no tempo.
  bool get _byTempo => tempo.on && !audiobooks;

  bool get filtered => onServers.isNotEmpty || losslessOnly || downloadedOnly || _byTempo;

  void setFilter(VoidCallback change) {
    change();
    reload();
  }

  Future<void> reload() async {
    final load = ++_load;
    onServers.removeWhere((id) => !servers.any((s) => s.id == id));
    // Rows from a playlist or the queue may be hidden by the filter, so keep every song by key.
    final all = await core.songs(filter: _everything(false));
    final list = !filtered && !audiobooks ? [for (final s in all) if (s.available) s] : await core.songs(filter: filter());
    final books = await core.songs(filter: _everything(true));
    final pictures = await core.artistPictures();
    if (load != _load) return; // a newer reload is running
    songs = list;
    hasTempo = all.any((s) => s.bpm != null || s.musicalKey != null);
    byKey = {for (final s in all.followedBy(books)) s.key: s};
    downloading = core.downloading().toSet();
    downloadsWait = keep.downloadsWait();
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
    unawaited(_mix());
  }

  /// Mixes follow what was played, so they are made again now and then.
  Future<void> _mix() async {
    final now = DateTime.now();
    final reached = [for (final s in servers) if (!s.away) s.id].join(' ');
    if (reached != _reached) {
      _reached = reached;
      _mixed = DateTime(0); // the mixes have other songs to choose from now
    }
    if (songs.isEmpty || now.difference(_mixed).inMinutes < 30 && now.day == _mixed.day && mixes.isNotEmpty) return;
    _mixed = now;
    mixes = await core.mixes();
    notifyListeners();
  }

  LibraryFilter _everything(bool books) =>
      LibraryFilter(text: '', servers: const [], losslessOnly: false, downloadedOnly: false, audiobooks: books, unavailable: true);

  Future<void> _reloadUserData() async {
    playlists = await core.playlists();
    smart = await rules.smartPlaylists();
    kept = keep.keptPlaylists();
    savable = keep.serversToSaveFrom().toSet();
    progress = await core.progress();
    liked = {for (final e in (await core.liked()).entries) e.key: e.value.toInt()};
    notifyListeners();
  }

  /// Milliseconds left of a started file, or null when it has not been started.
  int? left(SongView s) {
    final p = progress[s.key];
    return p == null ? null : (s.durationMs - p.positionMs).clamp(0, s.durationMs);
  }

  /// The file of a book to continue with.
  int resumeIndex(List<SongView> files) {
    var best = 0, at = 0;
    for (final (i, s) in files.indexed) {
      final p = progress[s.key];
      if (p != null && p.at > at) (best, at) = (i, p.at);
    }
    final done = files.isNotEmpty && (left(files[best]) ?? 1 << 30) < 10000;
    return done && best + 1 < files.length ? best + 1 : best;
  }

  /// Started books, the last one first.
  List<Album> get startedBooks {
    int last(Album a) => a.songs.fold(0, (m, s) => (progress[s.key]?.at ?? 0) > m ? progress[s.key]!.at : m);
    return [for (final a in albums) if (a.first.spoken && last(a) > 0 && (a.songs.last.key != a.songs[resumeIndex(a.songs)].key || (left(a.songs.last) ?? 1 << 30) > 10000)) a]..sort((a, b) => last(b).compareTo(last(a)));
  }

  List<SongView> get likedSongs {
    final keys = liked.keys.where(byKey.containsKey).toList()..sort((a, b) => liked[b]!.compareTo(liked[a]!));
    return [for (final k in keys) byKey[k]!];
  }

  /// The newest answer, because the queue keeps songs as they were when they were added.
  bool canPlay(SongView s) => byKey[s.key]?.available ?? s.available;

  /// Tells why a greyed out song does not play.
  String whyNot(SongView s) {
    final names = s.servers.map(serverName).where((n) => n.isNotEmpty).join(', ');
    return '“${s.title}” can be played again when ${names.isEmpty ? 'its server' : names} can be reached.';
  }

  String serverName(String id) => servers.where((s) => s.id == id).firstOrNull?.name ?? '';

  /// Name of the album or playlist that plays, for the top of the player.
  String playingFrom = '';

  /// The playlist that fills itself and plays now, with its name.
  (String, String)? _playingSmart;

  /// Whether it is being played. Then it must not change under the listener.
  bool playsSmart(String id) => _playingSmart == (id, playingFrom) && (smartSongs[id]?.contains(player.value?.song?.key) ?? false);

  /// Fills a smart playlist again, which happens when it is opened. [changed] says that its rules are new.
  Future<void> fillSmart(String id, {bool changed = false}) async {
    bool keep() => !changed && playsSmart(id);
    final r = smart.where((p) => p.id == id).firstOrNull?.rules;
    if (r == null || keep()) return;
    final keys = await rules.fillSmart(rules: r, fresh: true);
    if (keep()) return; // it started while the servers were asked
    smartSongs[id] = keys;
    notifyListeners();
  }

  /// [smart] is the id of a playlist that fills itself.
  void playSongs(List<SongView> list, {int index = 0, bool shuffle = false, String from = '', String? smart}) {
    if (list.isEmpty) return;
    playingFrom = from;
    _playingSmart = smart == null ? null : (smart, from);
    if (list.first.spoken) {
      if (index == 0 && !shuffle) index = resumeIndex(list);
      shuffle = false;
    }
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
