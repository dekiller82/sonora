import 'dart:io';
import 'dart:ui' show PointerDeviceKind;

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart' hide RepeatMode;
import 'package:sonora/pages/collection.dart';
import 'package:sonora/src/rust/api/app.dart';
import 'package:sonora/src/rust/frb_generated.dart';
import 'package:sonora/state.dart';
import 'package:sonora/theme.dart';
import 'package:sonora/widgets/chapters.dart';
import 'package:sonora/widgets/player.dart';
import 'package:sonora/widgets/spoken.dart';
import 'package:sonora/widgets/waveform.dart';

const _chapters = [ChapterView(startMs: 0, title: 'Opener'), ChapterView(startMs: 60000, title: 'Mira Voss – A rather long name for a track in the middle'), ChapterView(startMs: 120000, title: 'Closer')];

SongView _song(String key, {bool spoken = false}) => SongView(key: key, title: 'Mix $key', artist: 'Artist', album: 'Album', albumKey: 'a', albumArtist: 'Artist', artistKey: 'b', trackNo: 1, discNo: 1, year: 2020, genre: '', durationMs: 4000000, codec: 'flac', sampleRate: 44100, bitDepth: 16, bitrate: 900, lossless: true, art: '', servers: const ['s'], added: 0, downloaded: false, available: true, spoken: spoken, chapters: _chapters);
PlayerView _player(int at) => PlayerView(playing: false, loading: false, song: _song('1'), uid: 1, index: 0, queueLen: 1, queueRev: 1, positionMs: at, durationMs: 4000000, shuffle: false, repeat: RepeatMode.off, volume: .6, fileRate: 44100, outputRate: 44100, speed: 1, levelled: false, remote: false, small: 0, device: '');

int? _sought, _playedAt;

class _Core implements RustLibApi {
  @override
  void crateApiAppSeek({required int ms}) => _sought = ms;
  @override
  void crateApiAppSetPlaying({required bool on_}) {}
  @override
  void crateApiAppPlay({required List<String> keys, required int index, int? atMs}) => _playedAt = atMs;
  @override
  Future<Uint8List> crateApiAppWaveform({required String key}) async => Uint8List(1000);
  @override
  Future<String> crateApiAppLyrics({required String key}) async => '';
  @override
  dynamic noSuchMethod(Invocation i) => throw UnimplementedError('${i.memberName}');
}

Future<void> _show(WidgetTester t, Size size, Widget child) async {
  t.view.devicePixelRatio = 1;
  t.view.physicalSize = size;
  addTearDown(t.view.reset);
  addTearDown(() => store.player.value = null);
  _sought = _playedAt = null;
  await t.pumpWidget(MaterialApp(theme: sonoraTheme(), home: Scaffold(body: child)));
  await t.pumpAndSettle();
}

void main() {
  setUpAll(() async {
    RustLib.initMock(api: _Core());
    await (FontLoader('Figtree')..addFont(File('fonts/Figtree.ttf').readAsBytes().then(ByteData.sublistView))).load();
  });
  final desktop = TargetPlatformVariant.only(TargetPlatform.windows), phone = TargetPlatformVariant.only(TargetPlatform.android);

  test('jumps between chapters', () {
    const late = [ChapterView(startMs: 5000, title: 'First'), ChapterView(startMs: 60000, title: 'Second')];
    expect([for (final ms in [0, 5000, 59000, 59980]) chapterAt(late, ms)], [-1, 0, 0, 1]);
    expect([for (final ms in [0, 5000, 60000]) nextChapter(late, ms)], [5000, 60000, null]);
    expect(previousChapter(late, 0), null);
    expect(previousChapter(late, 6000), 5000);
    expect(previousChapter(late, 61000), 5000, reason: 'just begun');
    expect(previousChapter(late, 70000), 60000);
    expect(nextChapter(const [], 0), null);
  });

  testWidgets('the player bar shows the track of a mix and jumps to others', (t) async {
    store.player.value = _player(70000);
    await _show(t, const Size(1440, 900), Align(alignment: Alignment.bottomCenter, child: PlayerBar(panel: null, onPanel: (_) {})));
    expect(find.textContaining('2/3  Mira Voss'), findsOneWidget);
    await t.tap(find.byTooltip('Next track'));
    expect(_sought, 120000);
    await t.tap(find.byTooltip('Previous track'));
    expect(_sought, 60000);

    await t.tap(find.textContaining('2/3  Mira Voss'));
    await t.pumpAndSettle();
    await t.tap(find.text('Closer'));
    expect(_sought, 120000);
  }, semanticsEnabled: false, variant: desktop);

  testWidgets('the waveform names the track under the pointer', (t) async {
    store.player.value = _player(0);
    await _show(t, const Size(1000, 200), const Center(child: WaveformSeekBar()));
    final mouse = await t.createGesture(kind: PointerDeviceKind.mouse);
    await mouse.addPointer(location: Offset.zero);
    addTearDown(mouse.removePointer);
    await mouse.moveTo(t.getCenter(find.byType(WaveformSeekBar)));
    await t.pump();
    expect(find.text('33:20  Closer'), findsOneWidget);
    await mouse.moveTo(Offset.zero);
    await t.pump();
    expect(find.textContaining('Closer'), findsNothing);
  }, semanticsEnabled: false, variant: desktop);

  testWidgets('the bar with a mix fits in every desktop window', (t) async {
    store.player.value = _player(70000);
    for (var width = Sizes.phoneWidth; width <= 1920; width += 60) {
      await _show(t, Size(width, 200), PlayerBar(panel: null, onPanel: (_) {}));
      expect(t.takeException(), isNull, reason: '$width');
    }
  }, semanticsEnabled: false, variant: desktop);

  for (final size in const [Size(360, 640), Size(412, 915)]) {
    testWidgets('the phone player shows the tracks of a mix, $size', (t) async {
      store.player.value = _player(70000);
      store.queue.value = [QueueItem(uid: 1, song: _song('1'))];
      await _show(t, size, FullPlayer(onClose: () {}, onDrag: (_) {}, onDragEnd: (_) {}));
      await t.tap(find.byTooltip('Next track'));
      expect(_sought, 120000);
      await t.tap(find.textContaining('2/3  Mira Voss'));
      await t.pumpAndSettle();
      expect(find.text('Tracklist'), findsOneWidget);
      await t.tap(find.text('Opener'));
      expect(_sought, 0);
    }, semanticsEnabled: false, variant: phone);
  }

  testWidgets('an album lists the tracks of its mixes', (t) async {
    addTearDown(() => store.byKey = {});
    store.byKey = {'1': _song('1')};
    await _show(t, const Size(1200, 1200), const CollectionPage.album('a', key: ValueKey(1)));
    expect(find.text('3 tracks in this file'), findsOneWidget);
    await t.tap(find.text('Closer'));
    expect(_playedAt, 120000);

    // Several mixes start closed, or the album would be hard to look through.
    store.byKey = {'1': _song('1'), '2': _song('2')};
    await _show(t, const Size(1200, 1200), const CollectionPage.album('a', key: ValueKey(2)));
    expect(find.byType(ChapterList), findsNothing);
    await t.tap(find.text('3 tracks in this file').first);
    await t.pumpAndSettle();
    expect(find.byType(ChapterList), findsOneWidget);
  }, semanticsEnabled: false, variant: desktop);
}
