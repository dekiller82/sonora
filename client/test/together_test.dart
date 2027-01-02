import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart' hide RepeatMode;
import 'package:sonora/src/rust/api/app.dart';
import 'package:sonora/src/rust/api/together.dart';
import 'package:sonora/src/rust/frb_generated.dart';
import 'package:sonora/state.dart';
import 'package:sonora/theme.dart';
import 'package:sonora/widgets/common.dart';
import 'package:sonora/widgets/player.dart';
import 'package:sonora/widgets/together.dart';

const _song = SongView(key: 'k', title: 'Song', artist: 'Artist', album: 'Album', albumKey: 'a', albumArtist: 'Artist', artistKey: 'b', trackNo: 1, discNo: 1, year: 2020, genre: '', durationMs: 240000, codec: 'flac', sampleRate: 44100, bitDepth: 16, bitrate: 900, lossless: true, art: '', servers: ['s'], added: 0, downloaded: false, available: true, spoken: false, chapters: []);
const _player = PlayerView(playing: true, loading: false, song: _song, uid: 1, index: 0, queueLen: 1, queueRev: 1, positionMs: 60000, durationMs: 240000, shuffle: false, repeat: RepeatMode.off, volume: .6, fileRate: 44100, outputRate: 44100, speed: 1, levelled: false, remote: false, small: 0, device: '');
const _guest = TogetherView(server: 's', hosting: false, host: 'eren', people: [PersonView(id: 0, name: 'kim', joined: true)], waiting: '', held: false);

/// Remembers what was asked for.
class _Core implements RustLibApi {
  final asked = <String>[];
  @override
  Future<void> crateApiTogetherStartTogether({required String server}) async => asked.add('start $server');
  @override
  Future<void> crateApiTogetherInvitePerson({required String name}) async => asked.add('invite $name');
  @override
  Future<void> crateApiTogetherRemovePerson({required int id}) async => asked.add('remove $id');
  @override
  Future<void> crateApiTogetherAcceptInvitation({required String server, required String session}) async => asked.add('accept $session');
  @override
  Future<void> crateApiTogetherDeclineInvitation({required String server, required String session}) async => asked.add('decline $session');
  @override
  Future<void> crateApiTogetherStopTogether() async => asked.add('stop');
  @override
  void crateApiAppSetPlaying({required bool on_}) => asked.add('playing $on_');
  @override
  dynamic noSuchMethod(Invocation i) => throw UnimplementedError('${i.memberName}');
}

void main() {
  final core = _Core();
  setUpAll(() => RustLib.initMock(api: core));
  setUp(() {
    core.asked.clear();
    store.player.value = _player;
    store.servers = [const ServerView(id: 's', name: 'Home', address: '', username: 'eren', problem: '', tracks: 1, away: false, awayOffered: false, elsewhere: false)];
  });
  tearDown(() {
    store.player.value = null;
    store.together = null;
    store.invitations = [];
    store.togetherServers = {};
    store.servers = [];
  });

  Future<void> show(WidgetTester t, Widget child, {Size size = const Size(360, 740)}) async {
    t.view.devicePixelRatio = 1;
    t.view.physicalSize = size;
    t.platformDispatcher.textScaleFactorTestValue = 1.3;
    addTearDown(t.view.reset);
    addTearDown(t.platformDispatcher.clearAllTestValues);
    await t.pumpWidget(MaterialApp(key: UniqueKey(), navigatorKey: rootNavigator, theme: sonoraTheme(), home: Scaffold(body: child)));
    await t.pumpAndSettle();
  }

  testWidgets('nothing is offered where no server has it', (t) async {
    await show(t, const TogetherSection());
    expect(find.byType(ListTile), findsNothing);
  });

  testWidgets('a host starts, invites and removes', (t) async {
    store.togetherServers = {'s'};
    await show(t, const SingleChildScrollView(child: TogetherSection()));
    await t.tap(find.text('Listen together'));
    await t.pumpAndSettle();
    expect(core.asked, ['start s']);

    store.together = const TogetherView(server: 's', hosting: true, host: 'eren', people: [PersonView(id: 2, name: 'sam', joined: true), PersonView(id: 3, name: 'kim', joined: false)], waiting: '', held: false);
    await show(t, const SingleChildScrollView(child: TogetherSection()));
    expect(togetherLine(), 'Listening with sam');
    await t.tap(find.text('Invite someone'));
    await t.pumpAndSettle();
    await t.enterText(find.byType(TextField), 'lee');
    await t.tap(find.text('Invite'));
    await t.pumpAndSettle();
    await t.tap(find.byTooltip('Remove sam'));
    await t.tap(find.byTooltip('Take back the invitation'));
    await t.tap(find.text('Stop listening together'));
    await t.pumpAndSettle();
    expect(core.asked.skip(1), ['invite lee', 'remove 2', 'remove 3', 'stop']);
  });

  testWidgets('an invitation waits for an answer', (t) async {
    store.invitations = [const InvitationView(server: 's', session: 'x', from: 'eren')];
    await show(t, Column(children: [DeviceStrip(height: DeviceStrip.phone, onTap: () {}), const TogetherSection()]));
    expect(find.text('eren invites you to listen together'), findsNWidgets(2));
    await t.tap(find.text('Decline'));
    await t.tap(find.text('Join'));
    await t.pumpAndSettle();
    expect(core.asked, ['decline x', 'accept x']);
  });

  testWidgets('a guest can leave and silence this device, and nothing else', (t) async {
    store.together = _guest;
    await show(t, Column(children: [DeviceStrip(height: DeviceStrip.phone, onTap: () {}), const TogetherSection(), const TransportButtons(_player, large: true)]));
    expect(find.text('Listening with eren'), findsNWidgets(2));
    expect(find.textContaining('Also here: kim'), findsOneWidget);
    for (final name in ['Previous', 'Next', 'Shuffle is off', 'Repeat is off']) {
      expect(t.widget<IconButton>(find.ancestor(of: find.byTooltip(name), matching: find.byType(IconButton))).onPressed, isNull, reason: name);
    }
    await t.tap(find.byType(PlayButton));
    await t.tap(find.text('Leave'));
    await t.pumpAndSettle();
    expect(core.asked, ['playing false', 'stop']);

    store.playSongs([_song]); // would fail in this test if it reached the player
    store.together = const TogetherView(server: 's', hosting: false, host: 'eren', people: [], waiting: 'You do not have access to the song that eren plays. The next one may work.', held: false);
    await show(t, const TogetherSection());
    expect(find.textContaining('do not have access'), findsOneWidget);
  });
}
