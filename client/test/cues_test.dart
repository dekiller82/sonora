import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart' hide RepeatMode;
import 'package:sonora/src/rust/api/app.dart';
import 'package:sonora/src/rust/frb_generated.dart';
import 'package:sonora/state.dart';
import 'package:sonora/theme.dart';
import 'package:sonora/widgets/cues.dart';
import 'package:sonora/widgets/player.dart';

final _asked = <String>[];

class _Core implements RustLibApi {
  @override
  void crateApiAppSeek({required int ms}) => _asked.add('seek $ms');
  @override
  void crateApiAppSetPlaying({required bool on_}) => _asked.add('play $on_');
  @override
  void crateApiAppLoopBetween({required int startMs, required int endMs}) => _asked.add('loop $startMs $endMs');
  @override
  void crateApiAppLeaveLoop() => _asked.add('leave');
  @override
  void crateApiAppPrepareCues({String? key}) => _asked.add('prepare $key');
  @override
  dynamic noSuchMethod(Invocation i) => throw UnimplementedError('${i.memberName}');
}

const _serato = CueSetView(from: 'Serato', cues: [
  CueView(slot: 0, startMs: 30000, name: 'Intro', color: 0xcc0000),
  CueView(slot: 2, startMs: 90000, name: '', color: 0xcccc00),
  CueView(slot: 8, startMs: 120000, endMs: 125517, name: 'Roll', color: 0x27aae1),
]);
const _traktor = CueSetView(from: 'Traktor', cues: [CueView(slot: 0, startMs: 61000, name: 'Drop', color: 0x2f8fff)]);

SongView _song(List<CueSetView> cues) => SongView(key: 'k', title: 'Song', artist: 'Artist', album: 'Album', albumKey: 'a', albumArtist: 'Artist', artistKey: 'b', trackNo: 1, discNo: 1, year: 2020, genre: '', durationMs: 240000, codec: 'flac', sampleRate: 44100, bitDepth: 16, bitrate: 900, lossless: true, art: '', servers: const [], added: 0, downloaded: false, available: true, spoken: false, chapters: const [], cues: cues);
PlayerView _player(List<CueSetView> cues, {(int, int)? loop, int at = 60000}) => PlayerView(playing: false, loading: false, song: _song(cues), uid: 1, index: 0, queueLen: 1, queueRev: 1, positionMs: at, durationMs: 240000, shuffle: false, repeat: RepeatMode.off, volume: .6, fileRate: 44100, outputRate: 44100, speed: 1, levelled: false, remote: false, small: 0, loopStartMs: loop?.$1, loopEndMs: loop?.$2);

Future<void> _show(WidgetTester t, Widget child, {Size size = const Size(1280, 720)}) async {
  t.view.devicePixelRatio = 1;
  t.view.physicalSize = size;
  addTearDown(t.view.reset);
  addTearDown(() {
    store.player.value = null;
    cuesOpen.value = false;
    cueProgram.value = '';
  });
  await t.pumpWidget(MaterialApp(theme: sonoraTheme(), home: Scaffold(body: child)));
  await t.pumpAndSettle();
  _asked.clear();
}

void main() {
  setUpAll(() async {
    RustLib.initMock(api: _Core());
    await (FontLoader('Figtree')..addFont(File('fonts/Figtree.ttf').readAsBytes().then(ByteData.sublistView))).load();
  });

  testWidgets('pads jump on the press, and loops go on and off', (t) async {
    store.player.value = _player(const [_serato]);
    await _show(t, const CuePads());
    final g = await t.startGesture(t.getCenter(find.text('Intro')));
    expect(_asked, ['seek 30000', 'play true', 'prepare k'], reason: 'before the finger is up');
    await g.up();
    _asked.clear();
    await t.tap(find.text('L1'));
    expect(_asked, ['loop 120000 125517', 'play true', 'prepare k']);
    store.player.value = _player(const [_serato], loop: (120000, 125517));
    await t.pumpAndSettle();
    _asked.clear();
    await t.tap(find.text('Roll'));
    expect(_asked, ['leave']);
    await t.pumpWidget(const SizedBox());
    expect(_asked.last, 'prepare null', reason: 'the memory is free again');
  });

  testWidgets('a song with cues from two programs lets one choose', (t) async {
    store.player.value = _player(const [_serato, _traktor]);
    await _show(t, const CuePads());
    expect(find.text('Drop'), findsNothing);
    await t.tap(find.text('Traktor'));
    await t.pumpAndSettle();
    expect(find.text('Drop'), findsOneWidget);
    expect(find.text('Intro'), findsNothing);
  });

  testWidgets('the number keys trigger pads, but not while typing', (t) async {
    store.player.value = _player(const [_serato]);
    bool key(KeyEvent e) => handleKey(e, onSearch: () {});
    HardwareKeyboard.instance.addHandler(key);
    addTearDown(() => HardwareKeyboard.instance.removeHandler(key));
    final focus = FocusNode();
    addTearDown(focus.dispose);
    await _show(t, TextField(focusNode: focus));
    await t.sendKeyEvent(LogicalKeyboardKey.digit3);
    expect(_asked.first, 'seek 90000');
    _asked.clear();
    await t.sendKeyEvent(LogicalKeyboardKey.digit2);
    expect(_asked, isEmpty, reason: 'there is no second cue');
    await t.sendKeyDownEvent(LogicalKeyboardKey.shift);
    await t.sendKeyEvent(LogicalKeyboardKey.digit1);
    await t.sendKeyUpEvent(LogicalKeyboardKey.shift);
    expect(_asked.first, 'loop 120000 125517');
    _asked.clear();
    focus.requestFocus();
    await t.pumpAndSettle();
    await t.sendKeyEvent(LogicalKeyboardKey.digit1);
    expect(_asked, isEmpty);
  });

  testWidgets('the button is only there with cues, and the window can be moved', (t) async {
    store.player.value = _player(const []);
    final both = Stack(children: [Align(alignment: Alignment.bottomCenter, child: PlayerBar(panel: null, onPanel: (_) {})), const Positioned.fill(child: CueWindow())]);
    await _show(t, both);
    expect(find.byTooltip('Hotcues'), findsNothing);
    store.player.value = _player(const [_serato]);
    await t.pumpAndSettle();
    await t.tap(find.byTooltip('Hotcues'));
    await t.pumpAndSettle();
    final before = t.getRect(find.byType(CuePads));
    expect(before.bottom, lessThan(720 - Sizes.playerBar));
    await t.dragFrom(t.getCenter(find.text('Hotcues')), const Offset(-300, -100));
    await t.pumpAndSettle();
    expect(before.left - t.getRect(find.byType(CuePads)).left, 300);
    await t.tap(find.byTooltip('Close'));
    await t.pumpAndSettle();
    expect(find.byType(CuePads), findsNothing);
  }, semanticsEnabled: false, variant: TargetPlatformVariant.only(TargetPlatform.windows));

  testWidgets('the player bar still fits with the extra button', (t) async {
    store.player.value = _player(const [_serato]);
    await _show(t, const SizedBox());
    for (var width = Sizes.phoneWidth; width <= 1920; width += 40) {
      t.view.physicalSize = Size(width, 200);
      await t.pumpWidget(MaterialApp(theme: sonoraTheme(), home: Scaffold(body: PlayerBar(panel: null, onPanel: (_) {}))));
      await t.pumpAndSettle();
      expect(t.takeException(), isNull, reason: '$width');
    }
  }, semanticsEnabled: false, variant: TargetPlatformVariant.only(TargetPlatform.windows));

  test('the shown position stays inside a loop between two updates', () {
    store.player.value = _player(const [_serato], loop: (120000, 120345), at: 120400);
    addTearDown(() => store.player.value = null);
    expect(store.positionNow(), 120055);
  });
}
