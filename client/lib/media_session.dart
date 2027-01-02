import 'dart:async';
import 'dart:io';
import 'dart:math' show pow;

import 'package:audio_service/audio_service.dart';
import 'package:audio_session/audio_session.dart' as focus;
import 'package:flutter/services.dart';
import 'package:path_provider/path_provider.dart';

import 'podcast_state.dart';
import 'src/rust/api/app.dart' as core;
import 'src/rust/api/app.dart' show PlayerView, SongView;
import 'src/rust/api/podcasts.dart' show EpisodeView;
import 'state.dart';

/// Lock screen, notification, headset buttons and Android Auto.
Future<void> startMediaSession() async {
  if (Platform.isAndroid) {
    const MethodChannel('sonora/network').setMethodCallHandler((c) async => core.setMetered(on_: c.arguments == true));
  }
  final handler = await AudioService.init(
    builder: SonoraHandler.new,
    config: const AudioServiceConfig(
      androidNotificationChannelId: 'app.sonora.playback',
      androidNotificationChannelName: 'Playback',
      androidNotificationIcon: 'mipmap/ic_launcher_foreground',
      androidNotificationOngoing: true,
      androidStopForegroundOnPause: true,
    ),
  );
  await handler.start();
}

class SonoraHandler extends BaseAudioHandler with SeekHandler {
  late final focus.AudioSession _session;
  String _dir = '';
  bool _playing = false;
  bool _resume = false;

  Future<void> start() async {
    _dir = '${(await getApplicationSupportDirectory()).path}/sonora/cache';
    _session = await focus.AudioSession.instance;
    await _session.configure(const focus.AudioSessionConfiguration.music());
    _session.becomingNoisyEventStream.listen((_) => core.setPlayingHere(on_: false));
    _session.interruptionEventStream.listen((e) {
      if (e.type == focus.AudioInterruptionType.duck) return; // Android lowers the volume itself
      if (e.begin) {
        _resume = _playing;
        core.setPlayingHere(on_: false);
      } else if (_resume) {
        core.setPlayingHere(on_: true);
      }
    });
    store.player.addListener(_changed);
    store.addListener(() => _roots.forEach(_refresh));
    podcasts.addListener(() => _shows.keys.forEach(_refresh));
  }

  static final _shows = <String, (String, List<EpisodeView> Function())>{
    'episodes:going': ('Continue listening', () => podcasts.going),
    'episodes:new': ('New episodes', () => podcasts.fresh),
    'episodes:saved': ('Your Episodes', () => podcasts.saved),
    'episodes:downloaded': ('Downloaded episodes', () => podcasts.downloaded),
  };
  static const _roots = [AudioService.browsableRootId, 'playlists', 'albums', 'downloads'];
  void _refresh(String id) => subscribeToChildren(id);

  void _changed() {
    final PlayerView? p = store.player.value;
    if (p == null) return;
    // Another device that is controlled from here makes its own sound.
    final here = p.playing && p.device.isEmpty;
    if (here && !_playing) _session.setActive(true);
    _playing = here;
    // The volume buttons of the phone then change the volume there.
    final AndroidPlaybackInfo info = p.device.isEmpty
        ? LocalAndroidPlaybackInfo()
        : RemoteAndroidPlaybackInfo(volumeControlType: AndroidVolumeControlType.absolute, maxVolume: _steps, volume: _step(p.volume));
    if (Platform.isAndroid && androidPlaybackInfo.valueOrNull != info) androidPlaybackInfo.add(info);
    final s = p.song;
    if (s != null && mediaItem.value?.id != s.key) mediaItem.add(_item(s));
    playbackState.add(
      PlaybackState(
        // A guest of someone else's session can only silence this phone.
        controls: [if (!store.guest) MediaControl.skipToPrevious, p.playing ? MediaControl.pause : MediaControl.play, if (!store.guest) MediaControl.skipToNext],
        systemActions: {if (!store.guest) MediaAction.seek},
        androidCompactActionIndices: store.guest ? const [0] : const [0, 1, 2],
        processingState: s == null ? AudioProcessingState.idle : (p.loading ? AudioProcessingState.loading : AudioProcessingState.ready),
        playing: p.playing,
        updatePosition: Duration(milliseconds: p.positionMs),
      ),
    );
  }

  /// The slider follows the cube root of the volume, and so do the buttons.
  static const _steps = 20;
  static int _step(double volume) => (pow(volume.clamp(0, 1), 1 / 3) * _steps).round();

  @override
  Future<void> androidSetRemoteVolume(int volumeIndex) async {
    if ((store.player.value?.device ?? '').isEmpty) return;
    core.setVolume(volume: pow(volumeIndex.clamp(0, _steps) / _steps, 3).toDouble());
  }

  @override
  Future<void> androidAdjustRemoteVolume(AndroidVolumeDirection direction) =>
      androidSetRemoteVolume(_step(store.player.value?.volume ?? 1) + direction.index);

  MediaItem _item(SongView s, {String? parent}) {
    final art = File('$_dir/${s.art}-640');
    return MediaItem(
      id: parent == null ? s.key : '$parent\n${s.key}',
      title: s.title,
      artist: s.artist,
      album: s.album,
      duration: Duration(milliseconds: s.durationMs),
      artUri: s.art.isNotEmpty && art.existsSync() ? art.uri : null,
    );
  }

  static MediaItem _folder(String id, String title, [String? subtitle]) => MediaItem(id: id, title: title, displaySubtitle: subtitle, playable: false);

  List<SongView> _songsOf(String id) {
    if (_shows[id] case (_, final episodes)) return [for (final e in episodes()) e.song];
    if (id == 'liked') return store.likedSongs;
    if (id == 'downloads') return [for (final s in store.byKey.values) if (s.downloaded) s];
    if (id.startsWith('playlist:')) {
      final p = store.playlists.where((p) => p.id == id.substring(9)).firstOrNull;
      return [for (final k in p?.songs ?? const <String>[]) ?store.byKey[k]];
    }
    if (id.startsWith('album:')) return store.albumByKey[id.substring(6)]?.songs ?? [];
    return [];
  }

  /// The folders that Android Auto shows.
  @override
  Future<List<MediaItem>> getChildren(String parentMediaId, [Map<String, dynamic>? options]) async => switch (parentMediaId) {
    AudioService.browsableRootId => [_folder('liked', 'Liked Songs'), _folder('playlists', 'Playlists'), _folder('albums', 'Albums'), if (podcasts.all.isNotEmpty) _folder('podcasts', 'Podcasts'), _folder('downloads', 'Downloaded')],
    AudioService.recentRootId => [if (store.player.value?.song != null) _item(store.player.value!.song!)],
    'playlists' => [for (final p in store.playlists) _folder('playlist:${p.id}', p.name)],
    'podcasts' => [for (final MapEntry(:key, value: (name, _)) in _shows.entries) _folder(key, name)],
    'albums' => [for (final a in store.albums) _folder('album:${a.key}', a.title, a.artist)],
    _ => [for (final s in _songsOf(parentMediaId)) if (s.available) _item(s, parent: parentMediaId)],
  };

  @override
  Future<void> playFromMediaId(String mediaId, [Map<String, dynamic>? extras]) async {
    final cut = mediaId.indexOf('\n');
    final list = cut < 0 ? [?store.byKey[mediaId]] : _songsOf(mediaId.substring(0, cut));
    final key = mediaId.substring(cut + 1);
    final i = list.indexWhere((s) => s.key == key);
    store.playSongs(list, index: i < 0 ? 0 : i);
  }

  @override
  Future<void> playFromSearch(String query, [Map<String, dynamic>? extras]) async {
    final found = query.trim().isEmpty ? store.likedSongs : await core.songs(filter: store.filter(text: query));
    store.playSongs(found, shuffle: query.trim().isEmpty, from: query);
  }

  @override
  Future<void> play() async => core.setPlaying(on_: true);
  @override
  Future<void> pause() async => core.setPlaying(on_: false);
  @override
  Future<void> stop() async {
    core.setPlaying(on_: false);
    await super.stop();
  }

  @override
  Future<void> skipToNext() async => core.nextSong();
  @override
  Future<void> skipToPrevious() async => core.previousSong();
  @override
  Future<void> seek(Duration position) async => core.seek(ms: position.inMilliseconds);
}

var _locked = false;

/// Android switches Wi-Fi off to save power, but a speaker reads the music from this phone.
void setSpeakerLock(bool on) {
  if (!Platform.isAndroid || on == _locked) return;
  _locked = on;
  unawaited(const MethodChannel('sonora/speakers').invokeMethod<void>('lock', on));
}
