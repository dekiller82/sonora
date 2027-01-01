import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:sonora/pages/browse.dart';
import 'package:sonora/src/rust/api/app.dart';
import 'package:sonora/src/rust/api/downloads.dart' show KeptPlaylist;
import 'package:sonora/src/rust/frb_generated.dart';
import 'package:sonora/state.dart';
import 'package:sonora/theme.dart';
import 'package:sonora/widgets/common.dart';
import 'package:sonora/widgets/tempo.dart';

SongView _file(String title, String album, String artist, {int no = 1, bool spoken = true, bool lossless = false}) => SongView(
  key: title, title: title, artist: artist, album: album, albumKey: album, albumArtist: artist, artistKey: artist, trackNo: no, discNo: 1, year: 2020, genre: '', durationMs: 1000,
  codec: 'mp3', sampleRate: 44100, bitDepth: 16, bitrate: 128, lossless: lossless, art: '', servers: const ['s'], added: 1, downloaded: false, available: true, spoken: spoken, chapters: const [],
);

final _music = [_file('Redshift', 'Parallax', 'Odd Meridian', spoken: false, lossless: true)];
final _books = [_file('Part 2', 'The Long Tide', 'Ada Marsh', no: 2), _file('Part 1', 'The Long Tide', 'Ada Marsh'), _file('Opening', 'A Quiet Harbour', 'Ben Holt')];

class _Core implements RustLibApi {
  final asked = <LibraryFilter>[];
  @override
  Future<List<SongView>> crateApiAppSongs({required LibraryFilter filter}) async {
    asked.add(filter);
    return [for (final s in filter.audiobooks ? _books : _music) if (!filter.losslessOnly || s.lossless) s];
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
  setUp(() {
    store
      ..audiobooks = false
      ..losslessOnly = false
      ..tempo = const TempoFilter();
    core.asked.clear();
  });

  Future<void> show(WidgetTester t, {required bool compact}) async {
    t.view.devicePixelRatio = 1;
    t.view.physicalSize = const Size(700, 900);
    addTearDown(t.view.reset);
    await t.runAsync(store.reload);
    await t.pumpWidget(MaterialApp(theme: sonoraTheme(), home: Scaffold(body: LibraryView(compact: compact))));
    await t.pumpAndSettle();
  }

  testWidgets('the sidebar lists audiobooks while the rest shows music', (t) async {
    await show(t, compact: true);
    expect(find.text('The Long Tide'), findsNothing);
    await t.tap(find.widgetWithText(FilterPill, 'Audiobooks'));
    await t.pumpAndSettle();
    expect(find.text('The Long Tide'), findsOneWidget);
    expect(find.text('Audiobook • Ben Holt'), findsOneWidget);
    expect(find.text('Parallax'), findsNothing);
    expect(store.audiobooks, isFalse);
    expect([for (final a in store.albums) a.title], ['Parallax']);
    expect([for (final s in store.albumByKey['The Long Tide']!.songs) s.title], ['Part 1', 'Part 2']);
    expect([for (final a in store.authors) a.name], ['Ada Marsh', 'Ben Holt']);

    await t.tap(find.widgetWithText(FilterPill, 'Audiobooks'));
    await t.pumpAndSettle();
    expect(find.text('Parallax'), findsOneWidget);
  });

  testWidgets('filters apply to audiobooks in the sidebar, but tempo does not', (t) async {
    store
      ..losslessOnly = true
      ..tempo = const TempoFilter(from: 120);
    await show(t, compact: true);
    await t.tap(find.widgetWithText(FilterPill, 'Audiobooks'));
    await t.pumpAndSettle();
    expect(find.text('Nothing matches these filters.'), findsOneWidget);
    expect(core.asked.where((f) => f.audiobooks && f.tempo != null), isEmpty);
    expect(core.asked.where((f) => !f.audiobooks && f.tempo != null), isNotEmpty);
  });

  testWidgets('a phone has one button for audiobooks', (t) async {
    await show(t, compact: false);
    expect(find.widgetWithText(FilterPill, 'Audiobooks'), findsOneWidget);
  });
}
