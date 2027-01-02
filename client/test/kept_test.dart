import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:sonora/pages/collection.dart';
import 'package:sonora/src/rust/api/app.dart';
import 'package:sonora/src/rust/api/downloads.dart';
import 'package:sonora/src/rust/frb_generated.dart';
import 'package:sonora/state.dart';
import 'package:sonora/theme.dart';
import 'package:sonora/widgets/common.dart';

SongView _song(int i, {bool downloaded = false}) => SongView(
  key: 'k$i', title: 'Song $i', artist: 'Mira', album: 'Copper', albumKey: 'a', albumArtist: 'Mira', artistKey: 'm', trackNo: i, discNo: 1, year: 0, genre: '',
  durationMs: 200000, codec: 'flac', sampleRate: 44100, bitDepth: 16, bitrate: 0, lossless: true, art: '', servers: const ['s'], added: 0,
  downloaded: downloaded, available: true, spoken: false, chapters: const [],
);

class _Core implements RustLibApi {
  KeptPlaylist? kept;
  bool waits = false;
  @override
  Future<void> crateApiDownloadsKeepPlaylist({required KeptPlaylist playlist}) async => kept = playlist;
  @override
  Future<void> crateApiDownloadsStopKeeping({required String server, required String id}) async => kept = null;
  @override
  bool crateApiDownloadsDownloadsWait() => waits;
  @override
  dynamic noSuchMethod(Invocation i) => throw UnimplementedError('${i.memberName}');
}

void main() {
  final core = _Core();
  setUpAll(() async {
    RustLib.initMock(api: core);
    await (FontLoader('Figtree')..addFont(File('fonts/Figtree.ttf').readAsBytes().then(ByteData.sublistView))).load();
  });

  testWidgets('a playlist can stay downloaded', (t) async {
    t.view.devicePixelRatio = 1;
    t.view.physicalSize = const Size(400, 800);
    addTearDown(t.view.reset);
    Future<void> show(List<SongView> songs, {Set<String> downloading = const {}, bool waits = false}) async {
      store.byKey = {for (final s in songs) s.key: s};
      store.downloading = downloading;
      store.downloadsWait = core.waits = waits;
      store.playlists = [PlaylistInfo(id: 'p', server: 's', name: 'Road trip', owner: 'eren', mine: true, sharing: 0, updated: 0, songs: [for (final s in songs) s.key])];
      store.kept = [?core.kept];
      await t.pumpWidget(MaterialApp(debugShowCheckedModeBanner: false, scaffoldMessengerKey: messenger, theme: sonoraTheme(), home: Scaffold(body: CollectionPage.playlist('p', key: UniqueKey()))));
      await t.pump(const Duration(seconds: 1));
    }

    await show([_song(1), _song(2)]);
    await t.tap(find.byTooltip('Download'));
    await t.pumpAndSettle();
    expect((core.kept?.server, core.kept?.id), ('s', 'p'));
    expect(find.textContaining('New songs come by themselves'), findsOneWidget);

    await show([_song(1, downloaded: true), _song(2)], downloading: {'k2'}, waits: true);
    expect(find.byTooltip('Waiting for Wi-Fi. Tap to cancel'), findsOneWidget);
    await show([_song(1, downloaded: true), _song(2)], downloading: {'k2'});
    expect(find.byType(CircularProgressIndicator), findsOneWidget);

    // It asks before the songs go.
    await show([_song(1, downloaded: true), _song(2, downloaded: true)]);
    await t.tap(find.byTooltip('Stays downloaded. Tap to stop'));
    await t.pumpAndSettle();
    expect(core.kept, isNotNull);
    await t.tap(find.text('Remove'));
    await t.pumpAndSettle();
    expect(core.kept, isNull);
  });
}
