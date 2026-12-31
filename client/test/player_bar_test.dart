import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart' hide RepeatMode;
import 'package:sonora/src/rust/api/app.dart';
import 'package:sonora/state.dart';
import 'package:sonora/theme.dart';
import 'package:sonora/widgets/common.dart';
import 'package:sonora/widgets/player.dart';
import 'package:sonora/widgets/waveform.dart';

const _song = SongView(key: 'k', title: 'Song', artist: 'Artist', album: 'Album', albumKey: 'a', albumArtist: 'Artist', artistKey: 'b', trackNo: 1, discNo: 1, year: 2020, genre: '', durationMs: 240000, codec: 'flac', sampleRate: 44100, bitDepth: 16, bitrate: 900, lossless: true, art: '', servers: [], added: 0, downloaded: false, available: true, spoken: false, chapters: []);
const _player = PlayerView(playing: false, loading: false, song: _song, uid: 1, index: 0, queueLen: 1, queueRev: 1, positionMs: 60000, durationMs: 240000, shuffle: false, repeat: RepeatMode.off, volume: .6, fileRate: 44100, outputRate: 44100, speed: 1, levelled: false, remote: false, small: 0, device: '');

void main() {
  // The stand-in font of the tests is so wide that the times would wrap.
  setUpAll(() => (FontLoader('Figtree')..addFont(File('fonts/Figtree.ttf').readAsBytes().then(ByteData.sublistView))).load());

  testWidgets('the player bar has even gaps and room above the waveform', (t) async {
    t.view.devicePixelRatio = 1;
    t.view.physicalSize = const Size(1920, 200);
    addTearDown(t.view.reset);
    store.player.value = _player;
    addTearDown(() => store.player.value = null);
    await t.pumpWidget(MaterialApp(theme: sonoraTheme(), home: Scaffold(body: PlayerBar(panel: null, onPanel: (_) {}))));
    await t.pumpAndSettle();

    Rect icon(IconData i) => t.getRect(find.byIcon(i));
    final gap = icon(Icons.lyrics_outlined).left - icon(Icons.bedtime_outlined).right;
    expect(icon(Icons.bedtime_outlined).left - t.getRect(find.text(signalPath(_player))).right, gap);
    expect(icon(Icons.slideshow_rounded).left - icon(Icons.lyrics_outlined).right, gap);

    final wave = t.getRect(find.byType(WaveformSeekBar));
    expect(wave.top - t.getRect(find.byType(PlayButton)).bottom, greaterThanOrEqualTo(8));
    expect(wave.bottom, lessThanOrEqualTo(Sizes.playerBar - 6));
  }, semanticsEnabled: false, variant: TargetPlatformVariant.only(TargetPlatform.windows));

  testWidgets('the player bar fits in every desktop window', (t) async {
    t.view.devicePixelRatio = 1;
    addTearDown(t.view.reset);
    addTearDown(() => store.player.value = null);
    store.player.value = _player;
    for (var width = Sizes.phoneWidth; width <= 1920; width += 20) {
      t.view.physicalSize = Size(width, 200);
      await t.pumpWidget(MaterialApp(theme: sonoraTheme(), home: Scaffold(body: PlayerBar(panel: null, onPanel: (_) {}))));
      await t.pumpAndSettle();
      expect(t.takeException(), isNull, reason: '$width');
      expect(t.getRect(find.byType(Slider)).right, lessThan(width - 15), reason: '$width');
    }
  }, semanticsEnabled: false, variant: TargetPlatformVariant.only(TargetPlatform.windows));
}
