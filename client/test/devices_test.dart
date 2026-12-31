import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart' hide RepeatMode;
import 'package:sonora/src/rust/api/app.dart';
import 'package:sonora/state.dart';
import 'package:sonora/theme.dart';
import 'package:sonora/widgets/player.dart';

const _song = SongView(key: 'k', title: 'Song', artist: 'Artist', album: 'Album', albumKey: 'a', albumArtist: 'Artist', artistKey: 'b', trackNo: 1, discNo: 1, year: 2020, genre: '', durationMs: 240000, codec: 'flac', sampleRate: 44100, bitDepth: 16, bitrate: 900, lossless: true, art: '', servers: [], added: 0, downloaded: false, available: true, spoken: false, chapters: []);
PlayerView _player({SongView? song, bool playing = false, String device = ''}) => PlayerView(playing: playing, loading: false, song: song, uid: 1, index: 0, queueLen: 1, queueRev: 1, positionMs: 60000, durationMs: 240000, shuffle: false, repeat: RepeatMode.off, volume: .6, fileRate: 44100, outputRate: 44100, speed: 1, levelled: false, remote: false, small: 0, device: device);
DeviceView _desk({bool playing = true, bool controlled = false}) => DeviceView(id: 'd', name: 'DESK', kind: 'desktop', thisDevice: false, controlled: controlled, controllable: true, playing: playing, title: 'Burning', artist: 'Artist');

void main() {
  tearDown(() {
    store.devices = [];
    store.player.value = null;
  });

  testWidgets('the strip tells where the music plays', (t) async {
    var opened = 0;
    Future<void> show(PlayerView p, List<DeviceView> devices) async {
      store.player.value = p;
      store.devices = devices;
      await t.pumpWidget(MaterialApp(key: UniqueKey(), theme: sonoraTheme(), home: Scaffold(body: DeviceStrip(height: DeviceStrip.phone, onTap: () => opened++))));
      await t.pumpAndSettle();
    }

    // Another device plays, also when nothing was ever played here.
    await show(_player(), [_desk()]);
    await t.tap(find.text('Playing on DESK: Burning'));
    expect(opened, 1);

    // It is controlled from here.
    await show(_player(song: _song, playing: true, device: 'DESK'), [_desk(controlled: true)]);
    expect(find.text('Playing on DESK'), findsOneWidget);

    // Music here, or silence everywhere, needs no strip.
    await show(_player(song: _song, playing: true), [_desk()]);
    expect(find.textContaining('Playing on'), findsNothing);
    await show(_player(song: _song), [_desk(playing: false)]);
    expect(find.textContaining('Playing on'), findsNothing);
  });

  testWidgets('the small player names the device that it controls', (t) async {
    store.player.value = _player(song: _song, playing: true, device: 'DESK');
    await t.pumpWidget(MaterialApp(theme: sonoraTheme(), home: Scaffold(body: MiniPlayer(p: store.player.value!, onOpen: () {}))));
    expect(find.text('Playing on DESK'), findsOneWidget);
    expect(find.text('Artist'), findsNothing);
  });
}
