import 'dart:async';

import 'package:flutter/gestures.dart';
import 'package:material_ui/material_ui.dart';

import '../history.dart';
import '../pages/collection.dart';
import '../pages/artist.dart';
import '../pages/podcasts.dart';
import '../src/rust/api/app.dart' as core;
import '../src/rust/api/app.dart' show MixView, Picture, SongView;
import '../src/rust/api/downloads.dart' show downloadsWait;
import '../state.dart';
import '../theme.dart';
import 'artwork.dart';
import 'save_files.dart';
import 'tempo.dart';

String time(int ms) {
  final s = ms ~/ 1000, h = s ~/ 3600, m = s ~/ 60 % 60;
  final sec = (s % 60).toString().padLeft(2, '0');
  return h > 0 ? '$h:${m.toString().padLeft(2, '0')}:$sec' : '$m:$sec';
}

String longTime(int ms) {
  final m = (ms / 60000).round();
  return m >= 60 ? '${m ~/ 60} hr ${m % 60} min' : '$m min';
}

String count(int n, String one) => n == 1 ? '1 $one' : '$n ${one}s';

/// For example "FLAC 24-bit / 96 kHz" or "MP3 320 kbps".
String quality(SongView s) {
  final khz = s.sampleRate / 1000;
  final rate = '${khz == khz.roundToDouble() ? khz.toInt() : khz.toStringAsFixed(1)} kHz';
  final name = s.codec.toUpperCase();
  if (s.lossless) return s.bitDepth > 0 ? '$name ${s.bitDepth}-bit / $rate' : '$name $rate';
  return s.bitrate > 0 ? '$name ${s.bitrate} kbps' : name;
}

bool isPhone(BuildContext context) => MediaQuery.sizeOf(context).width < Sizes.phoneWidth;

/// For dialogs that cover the whole window.
final rootNavigator = GlobalKey<NavigatorState>();
final messenger = GlobalKey<ScaffoldMessengerState>();
void say(String text) => messenger.currentState
  ?..hideCurrentSnackBar()
  ..showSnackBar(SnackBar(content: Text(text), duration: const Duration(seconds: 3)));

/// Downloads songs, and says so when that has to wait.
Future<void> download(List<String> keys) async {
  await core.download(keys: keys);
  if (downloadsWait()) say('Downloads start on Wi-Fi. Settings can allow mobile data.');
}

Future<void> removeDownloads(List<String> keys) async {
  final stay = await core.removeDownloads(keys: keys);
  if (stay > 0) say('${count(stay, 'song')} ${stay == 1 ? 'stays' : 'stay'} on this device for a downloaded playlist');
}

/// Runs something that can fail and shows why when it does.
Future<bool> attempt(Future<void> Function() run, {String? done}) async {
  try {
    await run();
    if (done != null) say(done);
    return true;
  } catch (e) {
    say(errorText(e));
    return false;
  }
}

String errorText(Object e) {
  final s = e.toString();
  final m = RegExp(r'AnyhowException\((.*)\)', dotAll: true).firstMatch(s);
  return (m?.group(1) ?? s).split('\n').first;
}

/// The navigator of the main panel, so that lists and players can open pages in it.
final pages = GlobalKey<NavigatorState>();

/// Closes the full screen player before a page opens under it.
VoidCallback? closePlayer;

void openPage(Widget page) {
  closePlayer?.call();
  history.open(page);
}

Route<void> pageRoute(Widget page) => PageRouteBuilder(
  transitionDuration: Motion.pageIn,
  reverseTransitionDuration: Motion.pageOut,
  pageBuilder: (_, _, _) => page,
  transitionsBuilder: (_, a, _, child) {
    final c = CurvedAnimation(parent: a, curve: Motion.enter, reverseCurve: Motion.exit);
    return FadeTransition(
      opacity: c,
      child: SlideTransition(position: Tween(begin: const Offset(0, .02), end: Offset.zero).animate(c), child: child),
    );
  },
);

/// Shrinks a little while pressed and grows a little under the pointer.
class Pressable extends StatefulWidget {
  const Pressable({super.key, required this.child, required this.onTap, this.label, this.hoverScale = 1.04});
  final Widget child;
  final VoidCallback? onTap;
  final String? label;
  final double hoverScale;
  @override
  State<Pressable> createState() => _PressableState();
}

class _PressableState extends State<Pressable> {
  bool _down = false, _over = false, _focus = false;
  @override
  Widget build(BuildContext context) {
    final w = Semantics(
      button: true,
      label: widget.label,
      enabled: widget.onTap != null,
      child: FocusableActionDetector(
        enabled: widget.onTap != null,
        mouseCursor: widget.onTap == null ? MouseCursor.defer : SystemMouseCursors.click,
        onShowHoverHighlight: (v) => setState(() => _over = v),
        onShowFocusHighlight: (v) => setState(() => _focus = v),
        actions: {ActivateIntent: CallbackAction<ActivateIntent>(onInvoke: (_) => widget.onTap?.call())},
        child: GestureDetector(
          onTap: widget.onTap,
          onTapDown: (_) => setState(() => _down = true),
          onTapUp: (_) => setState(() => _down = false),
          onTapCancel: () => setState(() => _down = false),
          child: AnimatedScale(
            scale: _down ? .96 : (_over ? widget.hoverScale : 1),
            duration: _down ? Motion.press : Motion.hover,
            curve: Motion.standard,
            child: AnimatedOpacity(
              opacity: widget.onTap == null ? .3 : (_down ? .7 : 1),
              duration: Motion.press,
              child: DecoratedBox(
                position: DecorationPosition.foreground,
                decoration: ShapeDecoration(shape: StadiumBorder(side: _focus ? const BorderSide(color: C.text, width: 2) : BorderSide.none)),
                child: widget.child,
              ),
            ),
          ),
        ),
      ),
    );
    return widget.label == null ? w : Tooltip(message: widget.label!, excludeFromSemantics: true, child: w);
  }
}

class PlayButton extends StatelessWidget {
  const PlayButton({super.key, required this.playing, required this.onTap, this.size = 56, this.color = C.accent, this.iconColor = C.onAccent});
  final bool playing;
  final VoidCallback? onTap;
  final double size;
  final Color color;
  final Color iconColor;
  @override
  Widget build(BuildContext context) => Pressable(
    onTap: onTap,
    label: playing ? 'Pause' : 'Play',
    child: Container(
      width: size,
      height: size,
      decoration: BoxDecoration(color: color, shape: BoxShape.circle),
      child: Icon(playing ? Icons.pause_rounded : Icons.play_arrow_rounded, color: iconColor, size: size * .6),
    ),
  );
}

/// Pill for filters. The active one is filled.
class FilterPill extends StatelessWidget {
  const FilterPill(this.label, {super.key, required this.on, required this.onTap});
  final String label;
  final bool on;
  final VoidCallback onTap;
  @override
  Widget build(BuildContext context) => Semantics(
    selected: on,
    child: Pressable(
      onTap: onTap,
      hoverScale: 1.02,
      child: AnimatedContainer(
        duration: Motion.hover,
        height: 32,
        padding: const EdgeInsets.symmetric(horizontal: 12),
        alignment: Alignment.center,
        decoration: BoxDecoration(color: on ? C.accent : C.raisedHover, borderRadius: BorderRadius.circular(16)),
        child: Text(label, style: TextStyle(color: on ? C.onAccent : C.text, fontSize: 14, fontWeight: FontWeight.w500)),
      ),
    ),
  );
}

/// Three bars that move while a song plays.
class PlayingBars extends StatefulWidget {
  const PlayingBars({super.key, required this.moving, this.size = 14});
  final bool moving;
  final double size;
  @override
  State<PlayingBars> createState() => _PlayingBarsState();
}

class _PlayingBarsState extends State<PlayingBars> {
  // Ten steps a second look lively and cost far less than every frame.
  late final _step = ValueNotifier<double>(0);
  Timer? _timer;
  void _sync() => widget.moving && !MediaQuery.disableAnimationsOf(context) && TickerMode.valuesOf(context).enabled ? _timer ??= Timer.periodic(const Duration(milliseconds: 100), (_) => _step.value = (_step.value + .1) % 1) : _stop();
  void _stop() {
    _timer?.cancel();
    _timer = null;
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _sync();
  }

  @override
  void didUpdateWidget(PlayingBars old) {
    super.didUpdateWidget(old);
    _sync();
  }

  @override
  void dispose() {
    _stop();
    _step.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => RepaintBoundary(child: CustomPaint(size: Size.square(widget.size), painter: _Bars(_step)));
}

class _Bars extends CustomPainter {
  _Bars(this.t) : super(repaint: t);
  final ValueNotifier<double> t;
  @override
  void paint(Canvas canvas, Size size) {
    final w = size.width / 5;
    for (var i = 0; i < 3; i++) {
      final phase = (t.value * (i == 1 ? 2 : 1) + i * .33) % 1;
      final h = size.height * (.3 + .7 * (phase < .5 ? phase * 2 : 2 - phase * 2));
      canvas.drawRect(Rect.fromLTWH(i * w * 2, size.height - h, w, h), Paint()..color = C.accent);
    }
  }

  @override
  bool shouldRepaint(_Bars old) => false;
}

class LikeButton extends StatelessWidget {
  const LikeButton(this.song, {super.key, this.size = 24, this.hideWhenOff = false});
  final SongView song;
  final double size;
  final bool hideWhenOff;
  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: store,
    builder: (_, _) {
      final on = store.liked.containsKey(song.key), list = isEpisode(song) ? 'Your Episodes' : 'Liked Songs';
      if (!on && hideWhenOff) return const SizedBox(width: 40);
      return IconButton(
        iconSize: size,
        tooltip: on ? 'Remove from $list' : 'Add to $list',
        onPressed: () => attempt(() => store.toggleLike(song), done: on ? 'Removed from $list' : 'Added to $list'),
        icon: AnimatedSwitcher(
          duration: Motion.waveIn,
          transitionBuilder: (c, a) => ScaleTransition(scale: CurvedAnimation(parent: a, curve: Curves.easeOutBack), child: c),
          child: Icon(on ? Icons.check_circle : Icons.add_circle_outline, key: ValueKey(on), color: on ? C.accent : C.dim),
        ),
      );
    },
  );
}

typedef _Action = (IconData, String, VoidCallback);

/// Menu for songs: at the pointer on desktop, from the bottom on phones. [folder] names the songs when they are not an album.
void songMenu(BuildContext context, List<SongView> songs, {Offset? at, String? folder, List<(IconData, String, VoidCallback)> extra = const []}) {
  if (songs.isEmpty && extra.isEmpty) return;
  final one = songs.length == 1 ? songs.first : null;
  final gone = !songs.any((s) => s.available);
  if (gone && extra.isEmpty) return say(store.whyNot(songs.first));
  songs = [for (final s in songs) if (s.available) s];
  final keys = [for (final s in songs) s.key];
  final down = songs.every((s) => s.downloaded);
  final actions = <_Action>[
    if (!gone) ...[
      (Icons.playlist_play_rounded, 'Play next', () { core.enqueue(keys: keys, next: true); say('Plays next'); }),
      (Icons.queue_music_rounded, 'Add to queue', () { core.enqueue(keys: keys, next: false); say('Added to queue'); }),
      if (!songs.any(isEpisode)) (Icons.add_rounded, 'Add to playlist', () => playlistPicker(keys)),
      if (one != null)
        store.liked.containsKey(one.key)
            ? (Icons.check_circle, 'Remove from ${isEpisode(one) ? 'Your Episodes' : 'Liked Songs'}', () => attempt(() => store.toggleLike(one)))
            : (Icons.add_circle_outline, 'Add to ${isEpisode(one) ? 'Your Episodes' : 'Liked Songs'}', () => attempt(() => store.toggleLike(one))),
      if (down)
        (Icons.delete_outline_rounded, 'Remove download', () => removeDownloads(keys))
      else
        (Icons.arrow_circle_down_rounded, 'Download', () => download(keys)),
      if (songs.any((s) => s.servers.any(store.savable.contains)))
        (Icons.save_alt_rounded, one != null ? 'Save as file' : 'Save as files', () => saveFiles(keys, folder: folder)),
      if (one == null || !one.spoken) (Icons.radio_rounded, 'Start radio', () => openRadio(one?.title ?? songs.first.album, songs)),
      if (one != null && tempoText(one).isNotEmpty) (Icons.speed_rounded, 'Mix by BPM and key', () => openTempoMix(one)),
      if (one != null && isEpisode(one))
        (Icons.podcasts_rounded, 'Go to podcast', () => openAlbum(one.albumKey))
      else if (one != null) ...[
        (Icons.album_outlined, 'Go to album', () => openAlbum(one.albumKey)),
        (Icons.person_outline_rounded, 'Go to artist', () => openPage(ArtistPage(one.artistKey))),
      ],
    ],
    ...extra,
  ];
  if (isPhone(context)) {
    showModalBottomSheet<void>(
      context: context,
      isScrollControlled: true,
      useRootNavigator: true,
      builder: (sheet) => SafeArea(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            if (one != null)
              ListTile(
                leading: Cover(one.picture, size: 48),
                title: Text(one.title, maxLines: 1, overflow: TextOverflow.ellipsis),
                subtitle: Text('${one.artist}\n${isEpisode(one) ? longTime(one.durationMs) : quality(one)}${store.servers.length > 1 ? ' on ${one.servers.map(store.serverName).join(', ')}' : ''}', style: const TextStyle(color: C.dim)),
                isThreeLine: true,
              ),
            for (final (icon, text, run) in actions)
              ListTile(leading: Icon(icon), title: Text(text), onTap: () { Navigator.pop(sheet); run(); }),
          ],
        ),
      ),
    );
    return;
  }
  final box = Overlay.of(context, rootOverlay: true).context.findRenderObject()! as RenderBox;
  final p = at ?? (context.findRenderObject()! as RenderBox).localToGlobal(Offset.zero);
  showMenu<VoidCallback>(
    context: context,
    useRootNavigator: true,
    position: RelativeRect.fromRect(p & Size.zero, Offset.zero & box.size),
    items: [
      for (final (icon, text, run) in actions)
        PopupMenuItem(value: run, height: 40, child: Row(children: [Icon(icon, size: 18), const SizedBox(width: 12), Text(text)])),
    ],
  ).then((run) => run?.call());
}

/// Episodes play like songs, and have the id of their show in place of an album.
bool isEpisode(SongView s) => s.key.startsWith('ep-');

void openAlbum(String key) => openPage(key.startsWith('show-') ? ShowPage(key) : CollectionPage.album(key));

Future<String?> askName(String title, {String value = '', String label = 'Name', String action = 'Save', bool secret = false}) {
  final text = TextEditingController(text: value);
  return showDialog<String>(
    context: rootNavigator.currentContext!,
    builder: (c) => AlertDialog(
      title: Text(title),
      content: TextField(controller: text, autofocus: true, obscureText: secret, decoration: InputDecoration(labelText: label), onSubmitted: (v) => Navigator.pop(c, v)),
      actions: [
        TextButton(onPressed: () => Navigator.pop(c), child: const Text('Cancel')),
        FilledButton(onPressed: () => Navigator.pop(c, text.text), child: Text(action)),
      ],
    ),
  ).then((v) => v == null || v.trim().isEmpty ? null : v.trim());
}

void playlistPicker(List<String> keys) {
  showDialog<void>(
    context: rootNavigator.currentContext!,
    builder: (c) => SimpleDialog(
      title: const Text('Add to playlist'),
      children: [
        ListTile(
          leading: const Icon(Icons.add_rounded),
          title: const Text('New playlist'),
          onTap: () async {
            Navigator.pop(c);
            final name = await askName('New playlist');
            if (name != null) await attempt(() => core.createPlaylist(name: name, keys: keys), done: 'Added to $name');
          },
        ),
        for (final p in store.playlists.where((p) => p.mine || p.sharing == 2))
          ListTile(
            leading: const Icon(Icons.queue_music_rounded),
            title: Text(p.name),
            subtitle: store.servers.length > 1 ? Text(store.serverName(p.server)) : null,
            onTap: () {
              Navigator.pop(c);
              attempt(() => core.savePlaylist(server: p.server, id: p.id, keys: [...p.songs, ...keys]), done: 'Added to ${p.name}');
            },
          ),
      ],
    ),
  );
}

/// One song in a list. Phones play on tap, desktops on double click, as people expect there.
class SongRow extends StatefulWidget {
  const SongRow({super.key, required this.song, required this.onPlay, this.number, this.showCover = true, this.showAlbum = false, this.showTempo = false, this.menu = const []});
  final SongView song;
  final VoidCallback onPlay;
  final int? number;
  final bool showCover;
  final bool showAlbum;

  /// Also on phones, where there is no column for it.
  final bool showTempo;
  final List<(IconData, String, VoidCallback)> menu;
  @override
  State<SongRow> createState() => _SongRowState();
}

class _SongRowState extends State<SongRow> {
  bool _over = false;

  @override
  Widget build(BuildContext context) {
    final s = widget.song, phone = isPhone(context);
    const dim = TextStyle(color: C.dim, fontSize: 14);
    return ValueListenableBuilder(
      valueListenable: store.player,
      builder: (context, p, _) {
        final current = p?.song?.key == s.key;
        final playing = current && p!.playing;
        final can = store.canPlay(s);
        void start() => can ? widget.onPlay() : say(store.whyNot(s));
        void play() => current ? core.setPlaying(on_: !playing) : start();
        Widget row(bool wide) => Row(
          children: [
            if (widget.number != null)
              SizedBox(
                width: 36,
                child: Center(
                  child: _over && !phone && can
                      ? IconButton(
                          padding: EdgeInsets.zero,
                          constraints: const BoxConstraints(),
                          iconSize: 20,
                          color: C.text,
                          tooltip: playing ? 'Pause' : 'Play ${s.title}',
                          onPressed: play,
                          icon: Icon(playing ? Icons.pause_rounded : Icons.play_arrow_rounded),
                        )
                      : playing
                      ? const PlayingBars(moving: true)
                      : Text('${widget.number}', style: TextStyle(color: current ? C.accent : C.dim, fontSize: 16)),
                ),
              ),
            if (widget.showCover) ...[Cover(s.picture, size: phone ? 48 : 40), const SizedBox(width: 12)] else const SizedBox(width: 8),
            Expanded(
              flex: 5,
              child: Column(
                mainAxisAlignment: MainAxisAlignment.center,
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(s.title, maxLines: 1, overflow: TextOverflow.ellipsis, style: TextStyle(fontSize: 16, color: current ? C.accent : C.text)),
                  const SizedBox(height: 2),
                  Row(
                    children: [
                      if (s.downloaded) const Padding(padding: EdgeInsets.only(right: 4), child: Icon(Icons.arrow_circle_down_rounded, size: 14, color: C.accent, semanticLabel: 'Downloaded'))
                      else if (store.downloading.contains(s.key)) Padding(padding: const EdgeInsets.only(right: 4), child: Icon(store.downloadsWait ? Icons.schedule_rounded : Icons.downloading_rounded, size: 14, color: C.dim, semanticLabel: store.downloadsWait ? 'Waiting for Wi-Fi' : 'Downloading')),
                      if (s.lossless && s.bitDepth > 16)
                        Container(
                          margin: const EdgeInsets.only(right: 6),
                          padding: const EdgeInsets.symmetric(horizontal: 4),
                          decoration: BoxDecoration(color: C.raisedHover, borderRadius: BorderRadius.circular(2)),
                          child: const Text('HI-RES', style: TextStyle(fontSize: 9, fontWeight: FontWeight.w700, color: C.dim)),
                        ),
                      Flexible(child: Text(phone && widget.showTempo ? tempoAndArtist(s) : s.artist, maxLines: 1, overflow: TextOverflow.ellipsis, style: dim.copyWith(fontSize: phone ? 13 : 14))),
                    ],
                  ),
                ],
              ),
            ),
            if (widget.showAlbum && !phone)
              Expanded(
                flex: 4,
                child: Align(
                  alignment: Alignment.centerLeft,
                  child: MouseRegion(
                    cursor: SystemMouseCursors.click,
                    child: GestureDetector(
                      onTap: () => openAlbum(s.albumKey),
                      child: Text(s.album, maxLines: 1, overflow: TextOverflow.ellipsis, style: dim),
                    ),
                  ),
                ),
              ),
            if (!phone) ...[
              if (store.hasTempo && !s.spoken && !isEpisode(s) && wide)
                SizedBox(
                  width: MediaQuery.textScalerOf(context).scale(88),
                  child: Semantics(
                    label: tempoText(s),
                    excludeSemantics: true,
                    child: Row(children: [SizedBox(width: MediaQuery.textScalerOf(context).scale(40), child: Text(s.bpm == null ? '' : '${s.bpm!.round()}', textAlign: TextAlign.right, style: dim)), const SizedBox(width: 12), Expanded(child: Text(s.musicalKey ?? '', maxLines: 1, softWrap: false, style: dim))]),
                  ),
                ),
              if (_over) LikeButton(s, size: 18) else LikeButton(s, size: 18, hideWhenOff: true),
              SizedBox(width: 60, child: Text(time(s.durationMs), textAlign: TextAlign.right, style: dim.copyWith(fontFeatures: const [FontFeature.tabularFigures()]))),
            ],
            Builder(
              builder: (c) => Opacity(
                opacity: phone || _over ? 1 : 0,
                child: IconButton(
                  tooltip: 'More options for ${s.title}',
                  icon: Icon(phone ? Icons.more_vert_rounded : Icons.more_horiz_rounded, size: 20),
                  onPressed: () => songMenu(c, [s], extra: widget.menu),
                ),
              ),
            ),
          ],
        );
        final content = phone || !store.hasTempo ? row(false) : LayoutBuilder(builder: (_, box) => row(box.maxWidth > 560));
        final body = MouseRegion(
          onEnter: (_) => setState(() => _over = true),
          onExit: (_) => setState(() => _over = false),
          child: GestureDetector(
            behavior: HitTestBehavior.opaque,
            onTap: phone ? play : null,
            onDoubleTap: phone ? null : start,
            onLongPress: phone ? () => songMenu(context, [s], extra: widget.menu) : null,
            onSecondaryTapUp: (d) => songMenu(context, [s], at: d.globalPosition, extra: widget.menu),
            supportedDevices: const {PointerDeviceKind.touch, PointerDeviceKind.mouse, PointerDeviceKind.stylus, PointerDeviceKind.trackpad},
            child: Container(
              height: phone ? 64 : 56,
              padding: EdgeInsets.only(left: phone ? 16 : 8),
              decoration: BoxDecoration(color: _over && !phone ? Colors.white.withValues(alpha: .1) : null, borderRadius: BorderRadius.circular(4)),
              child: can ? content : Semantics(enabled: false, hint: 'Not available now', child: Opacity(opacity: .4, child: content)),
            ),
          ),
        );
        if (!phone || !can) return body;
        return Dismissible(
          key: ValueKey('swipe ${s.key} ${widget.number}'),
          direction: DismissDirection.startToEnd,
          confirmDismiss: (_) async {
            core.enqueue(keys: [s.key], next: false);
            say('Added to queue');
            return false;
          },
          background: Container(color: C.accent, alignment: Alignment.centerLeft, padding: const EdgeInsets.only(left: 24), child: const Icon(Icons.queue_music_rounded, color: C.onAccent)),
          child: body,
        );
      },
    );
  }
}

/// Cover with a title, for shelves and grids.
class CoverCard extends StatefulWidget {
  const CoverCard({super.key, this.cover, this.art, required this.title, required this.subtitle, required this.onOpen, required this.onPlay, this.round = false});
  final Picture? cover;

  /// Shown instead of [cover].
  final Widget? art;
  final String title;
  final String subtitle;
  final VoidCallback onOpen;
  final VoidCallback onPlay;
  final bool round;
  @override
  State<CoverCard> createState() => _CoverCardState();
}

class _CoverCardState extends State<CoverCard> {
  bool _over = false;
  @override
  Widget build(BuildContext context) {
    final phone = isPhone(context);
    return Semantics(
      button: true,
      label: '${widget.title}, ${widget.subtitle}',
      child: InkWell(
        borderRadius: BorderRadius.circular(6),
        hoverColor: Colors.transparent,
        onHover: (v) => setState(() => _over = v),
        onTap: widget.onOpen,
        child: AnimatedContainer(
          duration: Motion.cardHover,
          padding: EdgeInsets.all(phone ? 0 : 12),
          decoration: BoxDecoration(color: _over ? C.raised : C.raised.withValues(alpha: 0), borderRadius: BorderRadius.circular(6)),
          child: ExcludeSemantics(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Expanded(
                  child: AspectRatio(
                    aspectRatio: 1,
                    child: Stack(
                      children: [
                        Positioned.fill(child: widget.art ?? Cover(widget.cover, radius: 6, round: widget.round, icon: widget.round ? Icons.person_rounded : Icons.album_rounded)),
                        if (!phone)
                          AnimatedPositioned(
                            duration: Motion.cardHover,
                            curve: Curves.easeOut,
                            right: 8,
                            bottom: _over ? 8 : 0,
                            child: AnimatedOpacity(
                              opacity: _over ? 1 : 0,
                              duration: Motion.cardHover,
                              child: DecoratedBox(
                                decoration: const BoxDecoration(shape: BoxShape.circle, boxShadow: [BoxShadow(color: Color(0x4d000000), offset: Offset(0, 8), blurRadius: 8)]),
                                child: PlayButton(size: 48, playing: false, onTap: widget.onPlay),
                              ),
                            ),
                          ),
                      ],
                    ),
                  ),
                ),
                const SizedBox(height: 8),
                Text(widget.title, maxLines: 1, overflow: TextOverflow.ellipsis, style: TextStyle(fontSize: phone ? 13 : 16, fontWeight: FontWeight.w500)),
                const SizedBox(height: 2),
                Text(widget.subtitle, maxLines: 1, overflow: TextOverflow.ellipsis, style: TextStyle(fontSize: phone ? 12 : 14, color: C.dim)),
              ],
            ),
          ),
        ),
      ),
    );
  }
}

CoverCard mixCard(MixView m) {
  final songs = [for (final k in m.songs) ?store.byKey[k]];
  return CoverCard(
    art: Stack(
      fit: StackFit.expand,
      children: [
        Mosaic(songs, radius: 6),
        // The name on the picture tells mixes apart when their covers look alike.
        Align(
          alignment: Alignment.bottomLeft,
          child: Container(
            margin: const EdgeInsets.only(bottom: 12),
            padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 4),
            color: C.accent,
            child: Text(m.title, maxLines: 1, overflow: TextOverflow.ellipsis, style: const TextStyle(color: C.onAccent, fontWeight: FontWeight.w800, fontSize: 14)),
          ),
        ),
      ],
    ),
    title: m.title,
    subtitle: m.about,
    onOpen: () => openPage(CollectionPage.mix(m)),
    onPlay: () => store.playSongs(songs, from: m.title),
  );
}

/// Opens songs like the given ones.
Future<void> openRadio(String name, List<SongView> seeds) => attempt(() async {
  final keys = await core.similar(keys: [for (final s in seeds) s.key], count: 50);
  if (keys.isEmpty) return say('There are no similar songs in your library yet.');
  openPage(CollectionPage.mix(MixView(id: 'radio', title: '$name radio', about: 'Songs that go well together', songs: [if (seeds.length == 1) seeds.first.key, ...keys])));
});

/// Opens songs at the tempo of this one, each in a key that fits the one before.
Future<void> openTempoMix(SongView s) => attempt(() async {
  final keys = await core.tempoMix(key: s.key, count: 50);
  if (keys.isEmpty) return say('No other song in your library fits its BPM and key.');
  openPage(CollectionPage.mix(MixView(id: 'tempo', title: '${s.title} mix', about: '${tempoText(s)}, in keys that fit', songs: keys)));
});

CoverCard albumCard(Album a) => CoverCard(
  cover: a.cover.picture,
  title: a.title,
  subtitle: a.year > 0 ? '${a.year} • ${a.artist}' : a.artist,
  onOpen: () => openAlbum(a.key),
  onPlay: () => store.playSongs(a.songs, from: a.title),
);

CoverCard artistCard(Artist a) => CoverCard(
  cover: a.picture ?? a.albums.first.cover.picture,
  title: a.name,
  subtitle: 'Artist',
  round: true,
  onOpen: () => openPage(ArtistPage(a.key)),
  onPlay: () => store.playSongs([for (final x in a.albums) ...x.songs], from: a.name),
);

Future<void> _questions = Future.value();

/// Shows questions that come up by themselves one after another, never on top of each other.
Future<void> inTurn(Future<void> Function() ask) => _questions = _questions.then((_) => ask()).catchError((_) {});
