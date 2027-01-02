import 'dart:async';
import 'dart:io';

import 'package:file_selector_platform_interface/file_selector_platform_interface.dart';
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

SongView _song(int i) => SongView(
  key: 'k$i', title: 'Song $i', artist: 'Mira', album: 'Copper', albumKey: 'a', albumArtist: 'Mira', artistKey: 'm', trackNo: i, discNo: 1, year: 0, genre: '',
  durationMs: 200000, codec: 'flac', sampleRate: 44100, bitDepth: 16, bitrate: 0, lossless: true, art: '', servers: const ['s'], added: 0,
  downloaded: false, available: true, spoken: false, chapters: const [],
);

class _Core implements RustLibApi {
  String? folder;
  final calls = <(String, bool)>[];
  Completer<void> next = Completer();
  bool stopped = false;
  @override
  bool crateApiDownloadsDownloadsWait() => false;
  @override
  Future<List<SaveName>> crateApiDownloadsSaveNames({required List<String> keys, String? folder}) async {
    this.folder = folder;
    return [for (final k in keys) SaveName(key: k, name: '$folder/$k.flac')];
  }

  @override
  Future<void> crateApiDownloadsSaveSong({required String key, required String to, required bool replace}) {
    calls.add((to, replace));
    return (next = Completer()).future;
  }

  @override
  SaveProgress crateApiDownloadsSaveProgress() => const SaveProgress(received: 14200000, total: 31800000);
  @override
  void crateApiDownloadsStopSaving() {
    stopped = true;
    next.completeError('AnyhowException(Stopped.)');
  }

  @override
  dynamic noSuchMethod(Invocation i) => throw UnimplementedError('${i.memberName}');
}

class _Folders extends FileSelectorPlatform {
  _Folders(this.path);
  final String path;
  @override
  Future<String?> getDirectoryPath({String? initialDirectory, String? confirmButtonText}) async => path;
}

void main() {
  final core = _Core();
  final dir = Directory.systemTemp.createTempSync('sonora-save');
  setUpAll(() async {
    RustLib.initMock(api: core);
    FileSelectorPlatform.instance = _Folders(dir.path);
    await (FontLoader('Figtree')..addFont(File('fonts/Figtree.ttf').readAsBytes().then(ByteData.sublistView))).load();
  });
  tearDownAll(() => dir.deleteSync(recursive: true));

  testWidgets('a playlist can be saved as files', (t) async {
    t.view.devicePixelRatio = 1;
    t.view.physicalSize = const Size(1100, 700);
    addTearDown(t.view.reset);
    final songs = [_song(1), _song(2), _song(3)];
    store.byKey = {for (final s in songs) s.key: s};
    store.playlists = [PlaylistInfo(id: 'p', server: 's', name: 'Road trip', owner: 'eren', mine: true, sharing: 0, updated: 0, songs: [for (final s in songs) s.key])];
    File('${dir.path}/Road trip/k1.flac').createSync(recursive: true);

    Future<void> open() async {
      await t.pumpWidget(MaterialApp(debugShowCheckedModeBanner: false, navigatorKey: rootNavigator, scaffoldMessengerKey: messenger, theme: sonoraTheme(), home: Scaffold(body: CollectionPage.playlist('p', key: UniqueKey()))));
      await t.pump(const Duration(seconds: 1));
      await t.tap(find.byTooltip('More options').first);
      await t.pumpAndSettle();
    }

    // The files are looked for on the real disk.
    Future<void> settle() async {
      for (var i = 0; i < 5; i++) {
        await t.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 20)));
        await t.pump(const Duration(milliseconds: 300));
      }
    }

    store.savable = {};
    await open();
    expect(find.text('Save as files'), findsNothing);
    await t.tapAt(const Offset(5, 5));
    await t.pumpAndSettle();

    store.savable = {'s'};
    await open();
    await t.tap(find.text('Save as files'));
    await settle();
    expect(core.folder, 'Road trip');
    expect(core.calls, isEmpty);
    expect(find.text('This file exists already'), findsOneWidget);
    await t.tap(find.text('Skip'));
    await settle();
    expect(core.calls, [('${dir.path}/Road trip/k2.flac', false)]);
    expect(find.text('Saving file 1 of 2'), findsOneWidget);
    expect(find.text('14 MB of 32 MB'), findsOneWidget);

    core.next.completeError('AnyhowException(The server cannot be reached.)');
    await settle();
    core.next.complete();
    await settle();
    expect(find.text('1 file saved, 1 failed'), findsOneWidget);
    expect(find.textContaining('The server cannot be reached.'), findsOneWidget);
    await t.tap(find.text('Close'));
    await t.pumpAndSettle();

    core.calls.clear();
    await open();
    await t.tap(find.text('Save as files'));
    await settle();
    await t.tap(find.text('Replace'));
    await settle();
    expect(core.calls.single.$2, isTrue);
    await t.tap(find.text('Cancel'));
    await settle();
    expect(core.stopped, isTrue);
    expect(find.text('0 files saved, 3 left out'), findsOneWidget);
  });
}
