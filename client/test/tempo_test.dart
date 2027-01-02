import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:sonora/pages/browse.dart';
import 'package:sonora/src/rust/api/app.dart';
import 'package:sonora/src/rust/api/downloads.dart' show KeptPlaylist;
import 'package:sonora/src/rust/api/smart.dart' show SmartPlaylistInfo;
import 'package:sonora/src/rust/frb_generated.dart';
import 'package:sonora/state.dart';
import 'package:sonora/theme.dart';
import 'package:sonora/widgets/tempo.dart';

SongView _song(String title, double? bpm, String? key) => SongView(
  key: title, title: title, artist: 'Odd Meridian', album: 'Parallax', albumKey: 'a', albumArtist: 'Odd Meridian', artistKey: 'o', trackNo: 1, discNo: 1, year: 2020, genre: 'Drum & Bass', durationMs: 1000,
  codec: 'flac', sampleRate: 44100, bitDepth: 16, bitrate: 900, lossless: true, art: '', servers: const ['s'], added: 1, downloaded: false, available: true, spoken: false, chapters: const [], bpm: bpm, musicalKey: key,
);

final _songs = [_song('Redshift', 174, '10A'), _song('Bare', null, null), _song('Parallax', 172, '2B'), _song('Afterimage', 174, '9A'), _song('Hollow', 176.4, null), _song('Vector', null, '2A')];

/// Remembers what the picker asks for.
class _Core implements RustLibApi {
  LibraryFilter? asked;
  @override
  Future<List<SongView>> crateApiAppSongs({required LibraryFilter filter}) async {
    if (filter.tempo != null) asked = filter;
    return filter.audiobooks ? [] : _songs;
  }

  @override
  Future<Map<String, Picture>> crateApiAppArtistPictures() async => {};
  @override
  List<String> crateApiAppDownloading() => [];
  @override
  bool crateApiDownloadsDownloadsWait() => false;
  @override
  List<String> crateApiDownloadsServersToSaveFrom() => [];
  @override
  List<KeptPlaylist> crateApiDownloadsKeptPlaylists() => [];
  @override
  Future<List<PlaylistInfo>> crateApiAppPlaylists() async => [];
  @override
  Future<List<SmartPlaylistInfo>> crateApiSmartSmartPlaylists() async => [];
  @override
  Future<Map<String, Progress>> crateApiAppProgress() async => {};
  @override
  Future<Map<String, int>> crateApiAppLiked() async => {};
  @override
  Future<List<MixView>> crateApiAppMixes() async => [];
  @override
  dynamic noSuchMethod(Invocation i) => throw UnimplementedError('${i.memberName}');
}

void main() {
  final core = _Core();
  setUpAll(() => RustLib.initMock(api: core));

  test('songs without a tag come last in both directions', () {
    List<String> sorted({required bool byKey, required bool backward}) => [for (final s in sortByTempo(_songs, byKey: byKey, backward: backward)) s.title];
    expect(sorted(byKey: false, backward: false), ['Parallax', 'Afterimage', 'Redshift', 'Hollow', 'Vector', 'Bare']);
    expect(sorted(byKey: false, backward: true), ['Hollow', 'Afterimage', 'Redshift', 'Parallax', 'Vector', 'Bare']);
    expect(sorted(byKey: true, backward: false), ['Vector', 'Parallax', 'Afterimage', 'Redshift', 'Hollow', 'Bare']);
    expect(sorted(byKey: true, backward: true), ['Redshift', 'Afterimage', 'Parallax', 'Vector', 'Hollow', 'Bare']);
  });

  test('keys have the names that musicians use', () {
    expect({for (final k in ['8A', '8B', '1A', '1B', '4A', '12A', '12B']) k: keyName(k)}, {'8A': 'A minor', '8B': 'C major', '1A': 'A♭ minor', '1B': 'B major', '4A': 'F minor', '12A': 'D♭ minor', '12B': 'E major'});
    expect(allKeys.length, 24);
  });

  for (final (name, size) in [('phone', const Size(360, 740)), ('desktop', const Size(1280, 900))]) {
    testWidgets('the library can be narrowed and sorted by tempo and key on a $name', (t) async {
      t.view.devicePixelRatio = 1;
      t.view.physicalSize = size;
      t.platformDispatcher.textScaleFactorTestValue = 1.3;
      addTearDown(t.view.reset);
      addTearDown(t.platformDispatcher.clearAllTestValues);
      store.tempo = const TempoFilter();
      core.asked = null;
      await t.runAsync(store.reload);
      await t.pumpWidget(MaterialApp(theme: sonoraTheme(), home: const Scaffold(body: LibraryView())));
      await t.ensureVisible(find.text('Songs'));
      await t.tap(find.text('Songs'));
      await t.pumpAndSettle();
      await t.tap(find.byIcon(Icons.swap_vert_rounded));
      await t.pumpAndSettle();
      await t.tap(find.text('BPM'));
      await t.pumpAndSettle();
      double y(String text) => t.getTopLeft(find.text(text)).dy;
      expect(y('Parallax'), lessThan(y('Redshift')));
      expect(y('Hollow'), lessThan(y('Bare')));

      await t.ensureVisible(find.text('BPM and key'));
      await t.pumpAndSettle();
      await t.tap(find.text('BPM and key'));
      await t.pumpAndSettle();
      final key = find.descendant(of: find.byType(TempoPicker), matching: find.text('9A'));
      await t.ensureVisible(key);
      await t.tap(key);
      await t.pumpAndSettle();
      await t.ensureVisible(find.text('Keys that mix well too'));
      await t.tap(find.text('Keys that mix well too'));
      await t.pumpAndSettle();
      expect(core.asked!.tempo, isNotNull);
      expect(core.asked!.tempo!.keys, ['9A']);
      expect(core.asked!.tempo!.nearKeys, isTrue);
      expect(core.asked!.tempo!.from, isNull);
      expect(find.text('9A +'), findsNWidgets(2));
      await t.ensureVisible(find.text('Clear'));
      await t.tap(find.text('Clear'));
      await t.tap(find.text('Done'));
      await t.pumpAndSettle();
      expect(find.byType(TempoPicker), findsNothing);
      expect(find.text('BPM and key'), findsOneWidget);
    });
  }
}
