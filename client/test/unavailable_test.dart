import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:sonora/src/rust/api/app.dart';
import 'package:sonora/theme.dart';
import 'package:sonora/widgets/common.dart';

SongView _song({required bool available}) => SongView(
  key: 'k', title: 'Wire', artist: 'Mira', album: 'Copper', albumKey: 'a', albumArtist: 'Mira', artistKey: 'm', trackNo: 1, discNo: 1, year: 0, genre: '',
  durationMs: 1000, codec: 'flac', sampleRate: 44100, bitDepth: 16, bitrate: 0, lossless: true, art: '', servers: const ['s'], added: 0,
  downloaded: false, available: available, spoken: false, chapters: const [],
);

void main() {
  testWidgets('a song that cannot be reached is grey, and tells why instead of playing', (t) async {
    var played = 0;
    Future<void> tap(bool available) async {
      await t.pumpWidget(MaterialApp(scaffoldMessengerKey: messenger, theme: sonoraTheme(), home: Scaffold(body: SongRow(song: _song(available: available), onPlay: () => played++))));
      await t.tap(find.text('Wire'));
      await t.pump(const Duration(milliseconds: 500));
    }

    t.view.devicePixelRatio = 1;
    t.view.physicalSize = const Size(400, 800); // a phone, where one tap plays
    addTearDown(t.view.reset);
    await tap(true);
    expect(played, 1);
    await tap(false);
    expect(played, 1);
    expect(find.textContaining('can be played again when'), findsOneWidget);
    expect(find.byWidgetPredicate((w) => w is Opacity && w.opacity == .4), findsOneWidget);
  });
}
