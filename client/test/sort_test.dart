import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:sonora/pages/browse.dart';
import 'package:sonora/src/rust/api/app.dart';
import 'package:sonora/state.dart';
import 'package:sonora/theme.dart';

SongView _song(String album, String artist, int added) => SongView(
  key: album, title: album, artist: artist, album: album, albumKey: album, albumArtist: artist, artistKey: artist, trackNo: 1, discNo: 1, year: 2020, genre: '', durationMs: 1000,
  codec: 'flac', sampleRate: 44100, bitDepth: 16, bitrate: 900, lossless: true, art: '', servers: const ['s'], added: added, downloaded: false, available: true, spoken: false, chapters: const [],
);

void main() {
  setUp(() {
    store.albums = [for (final (t, a, n) in [('Beta', 'Zoe', 3), ('alpha', 'Yan', 1), ('Gamma', 'Xia', 2)]) Album(t, [_song(t, a, n)])];
    store.playlists = [for (final (n, at) in [('Delta', 2), ('Aardvark', 1)]) PlaylistInfo(id: n, server: 's', name: n, owner: 'Me', mine: true, sharing: 0, updated: at, songs: const [])];
  });

  for (final (name, size, compact) in [('phone', const Size(320, 640), false), ('desktop', const Size(1200, 900), true)]) {
    testWidgets('the library shows and changes its order on a $name', (t) async {
      t.view.devicePixelRatio = 1;
      t.view.physicalSize = size;
      t.platformDispatcher.textScaleFactorTestValue = 1.3;
      addTearDown(t.view.reset);
      addTearDown(t.platformDispatcher.clearAllTestValues);
      await t.pumpWidget(MaterialApp(theme: sonoraTheme(), home: Scaffold(body: Align(alignment: Alignment.topLeft, child: SizedBox(width: 300, child: LibraryView(compact: compact))))));

      List<String> shown() {
        final at = {for (final n in ['Delta', 'Aardvark', 'Beta', 'alpha', 'Gamma']) n: t.getTopLeft(find.text(n, skipOffstage: false)).dy};
        return at.keys.toList()..sort((a, b) => at[a]!.compareTo(at[b]!));
      }

      Future<void> pick(String text) async {
        await t.tap(find.byIcon(Icons.swap_vert_rounded));
        await t.pumpAndSettle();
        await t.ensureVisible(find.text(text));
        await t.tap(find.text(text));
        await t.pumpAndSettle();
      }

      void says(String text) => expect(find.text(text, findRichText: true), findsOneWidget);

      says('Recently added • Newest first');
      expect(shown(), ['Delta', 'Aardvark', 'Beta', 'Gamma', 'alpha']);
      await pick('Alphabetical');
      says('Alphabetical • A to Z');
      expect(shown(), ['Aardvark', 'alpha', 'Beta', 'Delta', 'Gamma']);
      await pick('Z to A');
      says('Alphabetical • Z to A');
      expect(shown(), ['Gamma', 'Delta', 'Beta', 'alpha', 'Aardvark']);
      await pick('Creator');
      says('Creator • A to Z');
      expect(shown(), ['Aardvark', 'Delta', 'Gamma', 'alpha', 'Beta']);
      await pick('Recently added');
    });
  }
}
