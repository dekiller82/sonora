import 'dart:io';

import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart' hide RepeatMode;
import 'package:sonora/pages/collection.dart';
import 'package:sonora/pages/smart.dart';
import 'package:sonora/src/rust/api/app.dart';
import 'package:sonora/src/rust/api/smart.dart';
import 'package:sonora/src/rust/frb_generated.dart';
import 'package:sonora/state.dart';
import 'package:sonora/theme.dart';
import 'package:sonora/widgets/common.dart';

SongView _song(String k) => SongView(
  key: k, title: 'Song $k', artist: 'Mira', album: 'Copper', albumKey: 'a', albumArtist: 'Mira', artistKey: 'm', trackNo: 1, discNo: 1, year: 0, genre: 'Jazz',
  durationMs: 200000, codec: 'flac', sampleRate: 44100, bitDepth: 16, bitrate: 0, lossless: true, art: '', servers: const ['s'], added: 0,
  downloaded: false, available: true, spoken: false, chapters: const [],
);

PlayerView _player(SongView s) => PlayerView(
  playing: true, loading: false, song: s, uid: 1, index: 0, queueLen: 1, queueRev: 0, positionMs: 0, durationMs: 200000, shuffle: false, repeat: RepeatMode.off,
  volume: 1, fileRate: 44100, outputRate: 44100, speed: 1, levelled: false, remote: false, small: 0, device: '',
);

const _rules = SmartRules(liked: true, genres: ['Jazz'], played: SmartAge(days: 90, longer: true), sort: SmartSort.title, backward: false, limit: 50);

class _Core implements RustLibApi {
  List<String> match = ['a', 'b'];
  List<String> servers = ['s'];
  SmartRules? asked;
  (String, String?, String?, SmartRules?)? saved;
  (String, List<String>)? made;
  @override
  Future<List<String>> crateApiSmartFillSmart({required SmartRules rules, required bool fresh}) async {
    asked = rules;
    return match;
  }

  @override
  List<String> crateApiSmartSmartServers() => servers;
  @override
  Future<List<String>> crateApiSmartGenres() async => ['Jazz', 'Metal', 'Soul'];
  @override
  Future<List<SmartPlaylistInfo>> crateApiSmartSmartPlaylists() async => store.smart;
  @override
  Future<void> crateApiSmartSaveSmart({required String server, String? id, String? name, SmartRules? rules}) async => saved = (server, id, name, rules);
  @override
  Future<void> crateApiAppCreatePlaylist({required String name, required List<String> keys}) async => made = (name, keys);
  @override
  void crateApiAppPlay({required List<String> keys, required int index, int? atMs}) => store.player.value = _player(store.byKey[keys[index]]!);
  @override
  dynamic noSuchMethod(Invocation i) => throw UnimplementedError('${i.memberName}');
}

void main() {
  final core = _Core();
  setUpAll(() async {
    RustLib.initMock(api: core);
    await (FontLoader('Figtree')..addFont(File('fonts/Figtree.ttf').readAsBytes().then(ByteData.sublistView))).load();
  });

  Future<void> show(WidgetTester t, Widget page, {Size size = const Size(1000, 900)}) async {
    t.view.devicePixelRatio = 1;
    t.view.physicalSize = size;
    addTearDown(t.view.reset);
    await t.pumpWidget(MaterialApp(debugShowCheckedModeBanner: false, navigatorKey: rootNavigator, scaffoldMessengerKey: messenger, theme: sonoraTheme(), home: Scaffold(body: page)));
    await t.pump(const Duration(seconds: 1));
  }

  Future<void> open(WidgetTester t) => show(t, CollectionPage.smart('p', key: UniqueKey()));

  testWidgets('a smart playlist fills itself when it opens, and not while it plays', (t) async {
    store.byKey = {for (final k in ['a', 'b', 'c']) k: _song(k)};
    store.smart = [const SmartPlaylistInfo(id: 'p', server: 's', name: 'Forgotten', updated: 1, rules: _rules)];
    await open(t);
    expect(find.text('Smart playlist • Liked • Jazz • Not played in the last 3 months'), findsOneWidget);
    expect((find.text('Song a').evaluate().length, find.text('Song c').evaluate().length), (1, 0));

    core.match = ['c'];
    await open(t);
    expect((find.text('Song a').evaluate().length, find.text('Song c').evaluate().length), (0, 1));

    await t.tap(find.bySemanticsLabel('Play').first);
    await t.pump();
    core.match = ['a'];
    await open(t);
    expect(find.text('Song c'), findsOneWidget, reason: 'it plays');
    // New rules count at once.
    await t.runAsync(() => store.fillSmart('p', changed: true));
    await t.pump();
    expect(find.text('Song a'), findsOneWidget);

    // It becomes a normal playlist, and its songs have no button to take them out.
    await t.tap(find.byTooltip('More options'));
    await t.pumpAndSettle();
    await t.tap(find.text('Save as a normal playlist'));
    await t.pumpAndSettle();
    await t.tap(find.text('Save'));
    await t.pumpAndSettle();
    expect((core.made!.$1, core.made!.$2.single), ('Forgotten', 'a'));
    await t.tap(find.text('Song a'), buttons: kSecondaryButton);
    await t.pumpAndSettle();
    expect(find.text('Go to album'), findsOneWidget);
    expect(find.text('Remove from this playlist'), findsNothing);
    store.player.value = null;
  });

  testWidgets('an empty one and one from a newer app can still be deleted', (t) async {
    core.match = [];
    store.smart = [const SmartPlaylistInfo(id: 'p', server: 's', name: 'Forgotten', updated: 1, rules: _rules)];
    await open(t);
    expect(find.text('No songs match these rules now.'), findsOneWidget);
    await t.tap(find.byTooltip('More options'));
    await t.pumpAndSettle();
    expect(find.text('Delete smart playlist'), findsOneWidget);
    expect(find.text('Save as a normal playlist'), findsNothing);
    await t.tapAt(Offset.zero);
    await t.pumpAndSettle();

    store.smart = [const SmartPlaylistInfo(id: 'p', server: 's', name: 'Forgotten', updated: 1)];
    await open(t);
    expect(find.textContaining('Update the app'), findsOneWidget);
    expect(find.byTooltip('Edit rules'), findsNothing);
  });

  for (final size in const [Size(1000, 900), Size(360, 740)]) {
    testWidgets('rules are made in the editor at ${size.width.round()} px', (t) async {
      core.match = ['a', 'b'];
      await show(t, const SizedBox(), size: size);
      newSmart();
      await t.pumpAndSettle();
      await t.pump(const Duration(milliseconds: 300));
      expect(find.text('2 songs now'), findsOneWidget);
      await t.enterText(find.widgetWithText(TextField, 'Name'), 'Old jazz');
      await t.tap(find.text('Liked').last);
      await t.tap(find.text('Any genre'));
      await t.pumpAndSettle();
      await t.tap(find.text('Jazz'));
      await t.tap(find.text('Done'));
      await t.pumpAndSettle();
      await t.enterText(find.widgetWithText(TextField, 'To'), '1979');
      await t.ensureVisible(find.text('Last played'));
      await t.pumpAndSettle();
      await t.tap(find.text('Any time').last);
      await t.pumpAndSettle();
      await t.tap(find.text('Not in the last').last);
      await t.pumpAndSettle();
      await t.tap(find.text('Save'));
      await t.pumpAndSettle();
      final (server, id, name, r) = core.saved!;
      expect((server, id, name), ('s', null, 'Old jazz'));
      expect((r!.liked, r.genres.single, r.yearFrom, r.yearTo, r.added, r.played, r.sort, r.limit), (true, 'Jazz', null, 1979, null, const SmartAge(days: 90, longer: true), SmartSort.added, 100));
      expect(find.byType(SmartEditor), findsNothing);
      expect(t.takeException(), isNull);
      await t.pump(const Duration(seconds: 4));
    });
  }

  testWidgets('with an old server it says what to do', (t) async {
    core.servers = [];
    await show(t, const SizedBox());
    newSmart();
    await t.pump();
    expect(find.textContaining('Update your server'), findsOneWidget);
    core.servers = ['s'];
    await t.pump(const Duration(seconds: 4));
  });
}
