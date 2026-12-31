import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart' hide RepeatMode;
import 'package:sonora/main.dart';
import 'package:sonora/src/rust/api/app.dart';
import 'package:sonora/src/rust/frb_generated.dart';
import 'package:sonora/state.dart';
import 'package:sonora/widgets/lyrics.dart';
import 'package:sonora/widgets/player.dart';

const _song = SongView(key: 'k', title: 'Song', artist: 'Artist', album: 'Album', albumKey: 'a', albumArtist: 'Artist', artistKey: 'b', trackNo: 1, discNo: 1, year: 2020, genre: '', durationMs: 240000, codec: 'flac', sampleRate: 44100, bitDepth: 16, bitrate: 900, lossless: true, art: '', servers: ['s'], added: 0, downloaded: false, available: true, spoken: false, chapters: []);
const _player = PlayerView(playing: false, loading: false, song: _song, uid: 1, index: 0, queueLen: 1, queueRev: 1, positionMs: 60000, durationMs: 240000, shuffle: false, repeat: RepeatMode.off, volume: .6, fileRate: 44100, outputRate: 44100, speed: 1, levelled: false, remote: false, small: 0, device: '');

class _Core implements RustLibApi {
  @override
  Future<String> crateApiAppLyrics({required String key}) async => [for (var i = 0; i < 30; i++) 'Line $i'].join('\n');
  @override
  Future<void> crateApiAppFindSpeakers() async {}
  @override
  bool crateApiAppControllable() => true;
  @override
  dynamic noSuchMethod(Invocation i) => throw UnimplementedError('${i.memberName}');
}

const _gestureBar = 24.0;

Future<void> _start(WidgetTester t, Size size) async {
  t.view.devicePixelRatio = 1;
  t.view.physicalSize = size;
  t.view.padding = const FakeViewPadding(top: 32, bottom: _gestureBar);
  t.view.viewPadding = const FakeViewPadding(top: 32, bottom: _gestureBar);
  addTearDown(t.view.reset);
  store.servers = const [ServerView(id: 's', name: 'Home', address: '', username: 'me', problem: '', elsewhere: false, awayOffered: false, away: false, tracks: 1)];
  store.songs = const [_song];
  store.player.value = _player;
  store.queue.value = const [QueueItem(uid: 1, song: _song)];
  await t.pumpWidget(const SonoraApp());
  await t.pumpAndSettle();
}

Future<void> _openPlayer(WidgetTester t) async {
  await t.tap(find.byType(MiniPlayer));
  await t.pumpAndSettle();
}

void main() {
  setUpAll(() async {
    RustLib.initMock(api: _Core());
    await (FontLoader('Figtree')..addFont(File('fonts/Figtree.ttf').readAsBytes().then(ByteData.sublistView))).load();
  });

  for (final size in const [Size(360, 640), Size(412, 915)]) {
    testWidgets('the lyrics card can be tapped and swiped clear of the home gesture, $size', (t) async {
      await _start(t, size);
      await _openPlayer(t);
      final card = t.getRect(find.byType(LyricsCard)), end = size.height - _gestureBar;
      expect(end - card.top, greaterThanOrEqualTo(64));
      expect(t.getRect(find.byTooltip('Queue')).bottom, lessThanOrEqualTo(card.top));

      // A swipe that starts on the card, well above the bottom edge.
      await t.flingFrom(Offset(size.width / 2, card.top + 16), Offset(0, -size.height / 3), 1500);
      await t.pumpAndSettle();
      expect(t.getRect(find.byType(LyricsCard)).top, lessThan(size.height / 2));
      await t.flingFrom(Offset(size.width / 2, size.height / 2), Offset(0, size.height / 3), 1500);
      await t.pumpAndSettle();

      // The page also moves when the swipe starts on the controls.
      final before = t.getRect(find.byType(LyricsCard)).top;
      await t.fling(find.byType(TransportButtons), Offset(0, -size.height / 3), 1500);
      await t.pumpAndSettle();
      expect(t.getRect(find.byType(LyricsCard)).top, lessThan(before - 100));
      await t.flingFrom(Offset(size.width / 2, size.height / 2), Offset(0, size.height / 3), 1500);
      await t.pumpAndSettle();

      await t.tapAt(t.getTopLeft(find.byType(LyricsCard)) + const Offset(80, 24));
      await t.pumpAndSettle();
      expect(find.byType(LyricsView), findsOneWidget);
    }, semanticsEnabled: false, variant: TargetPlatformVariant.only(TargetPlatform.android));
  }

  testWidgets('the keyboard stays away when a sheet closes after a search', (t) async {
    await _start(t, const Size(412, 915));
    await t.tap(find.text('Search'));
    await t.pumpAndSettle();
    for (final sheet in ['Lyrics', 'Queue', 'Devices']) {
      await t.showKeyboard(find.byType(TextField));
      expect(t.testTextInput.isVisible, isTrue);
      t.testTextInput.hide(); // the back gesture hides the keyboard, the field stays active
      await _openPlayer(t);
      await t.tap(find.descendant(of: find.byType(FullPlayer), matching: find.byTooltip(sheet)).first);
      await t.pumpAndSettle();
      expect(find.byType(BottomSheet), findsOneWidget);
      await t.binding.handlePopRoute();
      await t.pumpAndSettle();
      expect(find.byType(BottomSheet), findsNothing);
      expect(t.testTextInput.isVisible, isFalse, reason: sheet);
      await t.binding.handlePopRoute();
      await t.pumpAndSettle();
      expect(find.byType(FullPlayer), findsNothing);
    }
  }, semanticsEnabled: false, variant: TargetPlatformVariant.only(TargetPlatform.android));
}
